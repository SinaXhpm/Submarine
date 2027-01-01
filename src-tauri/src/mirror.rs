//! One-way live mirror, with a two-way initial reconciliation.
//!
//! Steady-state the mirror is unidirectional: a debounced local FS watcher
//! pushes every change up to a matching directory on the SSH server, and
//! we never read remote events back. SFTP has no push channel, so a fully
//! bidirectional live sync would mean polling — slow, racy, and
//! conflict-prone — which is why we don't.
//!
//! The *initial* sync is two-way though: we walk both sides and let the
//! newer mtime win per file (missing-on-other-side counts as new). This
//! is what the user actually wants on "start mirror" — they have a folder
//! with some files locally and some files on the server, and the answer
//! "merge them" matches expectation. After this one-shot reconciliation
//! the watcher takes over and the rest of the session is push-only.
//!
//! Lifecycle of a single mirror:
//!
//!   1. `dry_run` walks both trees and reports what *would* move in either
//!      direction. The UI uses this for the "N files to upload, M files to
//!      download — continue?" confirmation step. No FS state changes.
//!
//!   2. `start` performs the initial two-way sync (newer mtime wins) then
//!      attaches a debounced FS watcher and processes its events through a
//!      worker, files side by side. Each event reduces to a single action — Upload
//!      if the path still exists locally, Delete if it vanished — because
//!      the debouncer collapses bursts and the actual operation we want
//!      depends only on the *current* state of the path.
//!
//!   3. `stop` fires the oneshot signal and the worker tears down cleanly,
//!      awaiting any in-flight upload to finish before returning. A worker
//!      that takes longer than `STOP_WAIT` is cut off where it stands.
//!
//! An FTP server's tab mirrors the same way, through its file access
//! (ftp_sftp.rs, `Files::Ftp`). Where the server's listings give file times
//! only to the minute and in its own time zone (LIST), each file both sides
//! have is asked about on its own (MDTM, exact and in UTC) before it is
//! compared; a server that gives no exact times at all isn't mirrored (lib.rs).
//!
//! A mirror can also copy one way only (`direction`): from the server to this
//! device, which never writes to the server and only runs once (nothing on
//! the server tells us of changes), or from this device to the server, which
//! never writes here. Any other mirror can run once too: the first sync and
//! no watcher after it. With patterns that pick its files (`Filter`), that
//! is a backup of a server's folder to a disk here.
//!
//! Deletes go to a `.submarine-trash/` directory on the remote by default
//! (rename instead of remove), so a fat-fingered local `rm -rf` doesn't
//! nuke the remote copy (`Trash`). The user can flip `soft_delete = false`
//! per mirror if they actually want hard deletes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::stream::{FuturesUnordered, StreamExt};
use notify_debouncer_mini::notify::RecursiveMode;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::file_watch::{looks_whole, stamp_of, Stamp, QUIET};
use crate::ssh_manager::ClientHandler;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct MirrorSpec {
    /// Absolute local directory. Watcher binds here and walks it for
    /// initial sync.
    pub local: String,
    /// Absolute remote directory. All local paths are translated against
    /// this prefix when computing the remote path.
    pub remote: String,
    /// When true (default), remote deletes go to `<remote>/.submarine-trash/`
    /// via rename instead of `remove_file`. Single point of recovery if the
    /// user accidentally `rm`'s something locally.
    #[serde(default = "default_true")]
    pub soft_delete: bool,
    /// Patterns for what is left out ("Skip these", see `Filter`); a hit
    /// skips upload / delete propagation.
    #[serde(default)]
    pub excludes: Vec<String>,
    /// Patterns a file has to match to be mirrored ("Only these", see
    /// `Filter`); none means every file.
    #[serde(default)]
    pub includes: Vec<String>,
    /// Which way files go: "both" (the default, what every mirror did
    /// before: the first sync copies both ways, then the live mirror
    /// pushes), "download" (from the server to this device only, and only
    /// once) or "upload" (from this device to the server only). One way,
    /// the side it copies from wins every difference, so
    /// `conflict_resolution` is for "both" only.
    #[serde(default = "default_direction")]
    pub direction: String,
    /// How to resolve initial-sync conflicts (file exists on both sides
    /// with different content). Values:
    ///   - "local"  → local content overwrites remote (default; matches
    ///                rsync's source-wins convention and the live watcher's
    ///                push-only direction)
    ///   - "remote" → remote content overwrites local
    ///   - "newer"  → file with the later mtime wins
    /// Files missing on one side are always copied across (no conflict).
    #[serde(default = "default_conflict")]
    pub conflict_resolution: String,
}

fn default_true() -> bool { true }
fn default_conflict() -> String { "local".to_string() }
fn default_direction() -> String { "both".to_string() }

#[derive(Debug, Clone, Serialize)]
pub struct MirrorStatus {
    pub id: String,
    pub session_id: String,
    /// The local folder as the mirror was asked for: the page knows a mirror
    /// by this and `remote`. The worker uses the resolved one.
    pub local: String,
    pub remote: String,
    /// The spec's `direction`, for the arrow on the mirror's card.
    pub direction: String,
    /// "starting" | "scanning" | "initial-sync" | "watching" | "done" | "error" | "stopped"
    pub state: String,
    /// Pending FS events queued for the worker.
    pub queue_depth: u32,
    pub uploaded: u32,
    /// Only incremented during the initial reconciliation; the watcher
    /// phase is push-only so it stays at the initial-sync value afterwards.
    pub downloaded: u32,
    pub deleted: u32,
    /// Files visited so far during the scan/compare phase. Lets the UI
    /// show "Scanning… (N files checked)" instead of an opaque spinner
    /// on big trees where compare_files can take a while.
    pub scanned: u32,
    /// Total transfers the initial sync will do (uploads + downloads).
    /// 0 until the scan completes.
    pub transfer_total: u32,
    /// Transfers finished so far during the initial sync — uploaded +
    /// downloaded combined. Lets the UI render a progress bar.
    pub transfer_done: u32,
    /// Copies and deletes that failed (the log says why).
    pub failed: u32,
    /// Names the first sync left alone: another one differs from each only
    /// in letter case (see CaseClashes; the log names them).
    pub case_skipped: u32,
    /// A run that ends after the first sync ("done"), with no watcher.
    pub once: bool,
    /// Wall-clock time (ms since epoch) of the most recent successful action.
    pub last_event_ms: u128,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DryRunEntry {
    pub path: String,
    pub size: u64,
    /// "upload-new" | "upload-modified" | "download-new" | "download-modified"
    pub action: String,
    /// For a download, the file here as the scan found it; `None`: there was none.
    #[serde(skip)]
    here: Option<Stamp>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DryRunReport {
    pub entries: Vec<DryRunEntry>,
    pub total_bytes: u64,
    /// Names left alone, as in `MirrorStatus::case_skipped`.
    pub case_clashes: Vec<String>,
    /// What stays on the server though the mirror would take it: names this
    /// device can't store, and what is behind a link here.
    pub left_there: Vec<String>,
    /// What couldn't be looked at: the server's folders that won't list, and
    /// files that couldn't be compared.
    pub unseen: Vec<String>,
}

pub struct ActiveMirror {
    pub status: Arc<Mutex<MirrorStatus>>,
    pub stop_tx: Mutex<Option<oneshot::Sender<()>>>,
    /// Ends the worker where it stands, for one that doesn't stop when told.
    pub abort_tx: Mutex<Option<oneshot::Sender<()>>>,
    pub join: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

pub type MirrorMap = Arc<Mutex<HashMap<String, ActiveMirror>>>;

// ---------------------------------------------------------------------------
// IDs + helpers
// ---------------------------------------------------------------------------

fn next_mirror_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("mir-{}-{}", ms, n)
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// What a file being moved is called until it is whole. Stop, or a lost
/// connection, can leave one behind, on either side. It is never the user's
/// file: it doesn't move, and the next start clears it away.
const MIRROR_TEMP: &str = ".submarine-tmp";

/// Which way a mirror copies (`MirrorSpec::direction`).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Direction {
    Both,
    /// From the server to this device only.
    Download,
    /// From this device to the server only.
    Upload,
}

impl Direction {
    fn of(spec: &MirrorSpec) -> Result<Direction, String> {
        match spec.direction.as_str() {
            "" | "both" => Ok(Direction::Both),
            "download" => Ok(Direction::Download),
            "upload" => Ok(Direction::Upload),
            // A newer version's, maybe: better not run than run both ways.
            other => Err(format!("Unknown mirror direction: {}", other)),
        }
    }

    /// Which side wins a file both have, with different content. One way, it
    /// is the side the mirror copies from.
    fn conflict_mode(self, spec: &MirrorSpec) -> &str {
        match self {
            Direction::Both => &spec.conflict_resolution,
            Direction::Download => "remote",
            Direction::Upload => "local",
        }
    }

    /// Whether a move of the scan (its `action`) goes this way.
    fn moves(self, action: &str) -> bool {
        match self {
            Direction::Both => true,
            Direction::Download => action.starts_with("download-"),
            Direction::Upload => action.starts_with("upload-"),
        }
    }

    /// Whether the mirror writes to the server.
    fn writes_there(self) -> bool {
        self != Direction::Download
    }

    /// Whether the mirror writes on this device.
    fn writes_here(self) -> bool {
        self != Direction::Upload
    }

    /// What a real run tidies: only on the sides it writes to.
    fn tidy(self) -> Tidy {
        Tidy { here: self.writes_here(), there: self.writes_there() }
    }
}

/// What a scan tidies on its way, on each side: the leftovers of a copy that
/// was cut off (`MIRROR_TEMP`), and the times of a file both sides have the
/// same (see `compare_files`). A preview tidies nothing.
#[derive(Debug, Clone, Copy, Default)]
struct Tidy {
    /// On this device.
    here: bool,
    /// On the server.
    there: bool,
}

/// Which files a mirror takes: those its "Only these" patterns name (every
/// file when there are none), less those its "Skip these" patterns or the
/// built-in skips name. Paths are relative to the mirror's top folder, with
/// `/` between names.
///
/// A pattern with `*` or `?` is a glob: `*` stands for any part of a name,
/// `?` for one character of it, and `**` for any number of folders. Without a
/// `/`, it is matched against each name in the path (`*.sql` is a .sql file at
/// any depth); with one, against the path from the top folder
/// (`backups/**/*.sql`). A `/` at the end names folders only. A folder a
/// pattern names comes with everything in it.
///
/// A pattern without `*` or `?` is matched anywhere in the path ("/" + the
/// path, and a folder's ends with "/"). That is how skips always worked, so a
/// mirror saved before there were globs still skips all it skipped then. But
/// one that ends in "/" names folders by their whole name, as the app's help
/// says (`cache/`, "folders only"): `log/` is a folder named log, and no
/// longer `blog/` and `catalog/` too.
#[derive(Default)]
struct Filter {
    only: Vec<Pattern>,
    skip: Vec<Pattern>,
}

enum Pattern {
    Word(String),
    Glob { re: regex::Regex, anchored: bool, folders_only: bool },
}

impl Pattern {
    fn new(text: &str) -> Result<Option<Pattern>, String> {
        let p = text.trim().replace('\\', "/");
        if p.is_empty() {
            return Ok(None);
        }
        if !p.contains(['*', '?']) {
            // A word that ends in "/" is a folder's whole name: it starts
            // where a name does.
            let p = if p.ends_with('/') && !p.starts_with('/') { format!("/{p}") } else { p };
            return Ok(Some(Pattern::Word(p)));
        }
        let folders_only = p.ends_with('/');
        let body = p.trim_end_matches('/');
        let anchored = body.contains('/');
        let re = regex::Regex::new(&glob_regex(body.trim_start_matches('/')))
            .map_err(|e| format!("Pattern {:?}: {}", text.trim(), e))?;
        Ok(Some(Pattern::Glob { re, anchored, folders_only }))
    }

    /// Whether the pattern names `rel` or a folder it is in.
    fn hits(&self, rel: &str, is_dir: bool) -> bool {
        match self {
            Pattern::Word(word) => {
                let path = if is_dir { format!("/{}/", rel) } else { format!("/{}", rel) };
                path.contains(word.as_str())
            }
            Pattern::Glob { re, anchored, folders_only } => {
                let names: Vec<&str> = rel.split('/').collect();
                let mut end = 0;
                for (k, name) in names.iter().enumerate() {
                    end += name.len() + usize::from(k > 0);
                    let folder = k + 1 < names.len() || is_dir;
                    if *folders_only && !folder {
                        continue;
                    }
                    if re.is_match(if *anchored { &rel[..end] } else { name }) {
                        return true;
                    }
                }
                false
            }
        }
    }
}

/// A glob (see `Filter`) as a regex for a whole name or path.
fn glob_regex(glob: &str) -> String {
    let mut re = String::from("^");
    let mut rest = glob;
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("**") {
            let starts_a_name = rest.len() == glob.len() || glob[..glob.len() - rest.len()].ends_with('/');
            if starts_a_name && after.starts_with('/') {
                // `**/`: no folder, or any number of them.
                re.push_str("(?:.*/)?");
                rest = &after[1..];
            } else {
                re.push_str(".*");
                rest = after;
            }
            continue;
        }
        match c {
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            _ => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
        rest = &rest[c.len_utf8()..];
    }
    re.push('$');
    re
}

impl Filter {
    fn new(spec: &MirrorSpec) -> Result<Filter, String> {
        let list = |texts: &[String]| -> Result<Vec<Pattern>, String> {
            let mut out = Vec::new();
            for text in texts {
                out.extend(Pattern::new(text)?);
            }
            Ok(out)
        };
        Ok(Filter { only: list(&spec.includes)?, skip: list(&spec.excludes)? })
    }

    /// Whether `rel` is left out (a folder: with all that is in it), by a
    /// built-in skip or by "Skip these".
    fn skips(&self, rel: &str, is_dir: bool) -> bool {
        builtin_skip(rel)
            || (is_dir && builtin_skip(&format!("{}/", rel)))
            || self.skip.iter().any(|p| p.hits(rel, is_dir))
    }

    /// Whether "Only these" takes `rel` (a folder: all that is in it), or
    /// there are none.
    fn keeps(&self, rel: &str, is_dir: bool) -> bool {
        self.only.is_empty() || self.only.iter().any(|p| p.hits(rel, is_dir))
    }

    /// Whether the mirror takes `rel`: kept and not skipped.
    fn takes(&self, rel: &str, is_dir: bool) -> bool {
        self.keeps(rel, is_dir) && !self.skips(rel, is_dir)
    }
}

/// The skips every mirror has: version control, packages, and the files that
/// editors, unfinished downloads and cut copies leave behind.
fn builtin_skip(path: &str) -> bool {
    const FOLDERS: &[&str] = &[".git", "node_modules"];
    const FILES: &[&str] = &[".DS_Store", "Thumbs.db"];
    const ENDINGS: &[&str] = &[".swp", ".swo", ".tmp", ".part", ".crdownload", MIRROR_TEMP];
    // Every name on the path: a file in a folder named `build.tmp` is left out
    // with the folder, as the scan leaves it out. Whole names for the rest:
    // `project.git` is a repository to copy, not a `.git` folder. (A folder is
    // asked about with a "/" after it, or comes with what is in it.)
    let mut names = path.split('/').peekable();
    while let Some(name) = names.next() {
        let is_folder = names.peek().is_some();
        if (is_folder && FOLDERS.contains(&name)) || FILES.contains(&name) || ENDINGS.iter().any(|e| name.ends_with(e)) {
            return true;
        }
    }
    false
}

/// Translate a local path under `local_root` into the corresponding remote
/// path under `remote_root`. POSIX-style ('/') separators on the remote
/// regardless of host platform.
fn local_to_remote(local: &Path, local_root: &Path, remote_root: &str) -> Option<String> {
    let rel = local.strip_prefix(local_root).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let trimmed = remote_root.trim_end_matches('/');
    Some(if rel_str.is_empty() {
        trimmed.to_string()
    } else {
        format!("{}/{}", trimmed, rel_str)
    })
}

// ---------------------------------------------------------------------------
// Status + log emission
// ---------------------------------------------------------------------------

async fn emit_update(app: &AppHandle, status: &MirrorStatus) {
    let _ = app.emit(&format!("mirror-update-{}", status.session_id), status.clone());
}

#[derive(Debug, Clone, Serialize)]
struct MirrorLogEntry<'a> {
    mirror_id: &'a str,
    ts_ms: u128,
    level: &'a str,
    event: &'a str,
    path: Option<String>,
    message: Option<String>,
}

fn emit_log(
    app: &AppHandle,
    session_id: &str,
    mirror_id: &str,
    level: &str,
    event: &str,
    path: Option<String>,
    message: Option<String>,
) {
    let entry = MirrorLogEntry { mirror_id, ts_ms: now_ms(), level, event, path, message };
    let _ = app.emit(&format!("mirror-log-{}", session_id), entry);
}

async fn set_state(app: &AppHandle, status: &Arc<Mutex<MirrorStatus>>, new: &str, err: Option<String>) {
    let snapshot = {
        let mut s = status.lock().await;
        s.state = new.into();
        if let Some(e) = err { s.error = Some(e); }
        s.clone()
    };
    emit_update(app, &snapshot).await;
}

// ---------------------------------------------------------------------------
// SFTP helpers
// ---------------------------------------------------------------------------

/// Open a dedicated SFTP session on the SSH handle. Each mirror gets its
/// own subsystem channel so it doesn't contend with the file browser or
/// another mirror task on a shared one.
///
/// A server without SFTP gets file access over shell commands (`true`).
async fn open_sftp(handle: &Arc<RwLock<russh::client::Handle<ClientHandler>>>) -> Result<(SftpSession, bool), String> {
    crate::open_sftp(handle).await.map_err(|e| format!("sftp init: {}", e))
}

/// Where a mirror's file access comes from.
#[derive(Clone)]
pub enum Files {
    /// An SFTP session of its own on the tab's SSH connection.
    Ssh(Arc<RwLock<russh::client::Handle<ClientHandler>>>),
    /// An FTP tab's file access, shared with the tab (it keeps to the
    /// server's limit on connections). `exact`: its listings give exact
    /// times (MLSD); otherwise each file is asked about (see the module).
    /// `at_once`: how many files may move at once, as for a folder transfer
    /// (`ftp_sftp::Live::transfers_at_once`).
    Ftp { sftp: Arc<SftpSession>, exact: bool, at_once: usize },
}

impl Files {
    /// Also returns how many of the server's folders to look into at a time. Over
    /// FTP and shell commands (a server without SFTP) one request waits for the
    /// other anyway, and has a time limit. An FTP tab's own requests would wait
    /// with them.
    async fn open(&self) -> Result<(Arc<SftpSession>, usize), String> {
        match self {
            Files::Ssh(handle) => {
                let (sftp, over_shell) = open_sftp(handle).await?;
                Ok((Arc::new(sftp), if over_shell { 1 } else { FOLDERS_AT_ONCE }))
            }
            Files::Ftp { sftp, .. } => Ok((Arc::clone(sftp), 1)),
        }
    }

    /// The listing's times can't be compared as they are.
    fn coarse_times(&self) -> bool {
        matches!(self, Files::Ftp { exact: false, .. })
    }

    /// How many files the first sync moves at once. Over FTP each needs a
    /// connection of its own, and one that finds none free fails: with four
    /// at once, a server that allows three connections turned half of a first
    /// sync down.
    fn at_once(&self) -> usize {
        match self {
            Files::Ssh(_) => 4,
            Files::Ftp { at_once, .. } => (*at_once).max(1),
        }
    }

    /// How many files that changed go at once while the mirror watches. That
    /// can be at any time, also while a folder transfer has its share of an FTP
    /// server's few connections. With one here, the tab keeps one to list a
    /// folder or to rename with.
    fn at_once_watching(&self) -> usize {
        match self {
            Files::Ssh(_) => self.at_once(),
            Files::Ftp { .. } => 1,
        }
    }
}

/// How many of the server's folders a mirror looks into at a time. One by one,
/// each takes four round trips: 500 folders at 50 ms took 100 seconds, at every
/// start and preview.
const FOLDERS_AT_ONCE: usize = 16;

/// Equivalent of `mkdir -p` over SFTP.
async fn sftp_mkdir_p(sftp: &SftpSession, path: &str) -> Result<(), String> {
    // From `path` up to the first one that is there. Nearly always that is
    // `path`: every upload comes through here, and a round trip per level of
    // the path, per file, is most of what a small file costs. And a server need
    // not show the levels above a login's own folder.
    let mut missing = Vec::new();
    let mut at = path.trim_end_matches('/');
    while !at.is_empty() && answered(sftp.metadata(at).await)?.is_none() {
        missing.push(at);
        at = at.rsplit_once('/').map_or("", |(above, _)| above.trim_end_matches('/'));
    }
    for folder in missing.into_iter().rev() {
        sftp_mkdir(sftp, folder).await.map_err(|e| format!("mkdir {}: {}", folder, e))?;
    }
    Ok(())
}

/// Makes one folder. One that turns out to be there after all counts as made:
/// the first sync runs several transfers at a time, and another one may have
/// made it just now. The refusal itself can't tell us (OpenSSH says a bare
/// "Failure" for a directory that exists, not "already exists"), so look again:
/// what counts is that it is there now.
async fn sftp_mkdir(sftp: &SftpSession, path: &str) -> Result<(), SftpError> {
    match sftp.create_dir(path).await {
        Err(e) if no_answer(&e) || sftp.metadata(path).await.is_err() => Err(e),
        _ => Ok(()),
    }
}

/// The attributes that give a copy the local file's times and nothing else.
/// A SETSTAT carrying only these (ACMODTIME) can't touch the size; what some
/// SFTP servers truncated a file on was every attribute sent back. Both times
/// go: with one of them alone the other would be sent as 0.
fn times_of(meta: &std::fs::Metadata) -> Option<FileAttributes> {
    let secs = |t: std::io::Result<std::time::SystemTime>| {
        t.ok()?.duration_since(UNIX_EPOCH).ok().and_then(|d| u32::try_from(d.as_secs()).ok())
    };
    let mtime = secs(meta.modified())?;
    Some(FileAttributes { atime: Some(secs(meta.accessed()).unwrap_or(mtime)), mtime: Some(mtime), ..FileAttributes::empty() })
}

/// Stream a file to SFTP in 64 KiB chunks. The copy gets the local file's
/// times (`times_of`), set on the temporary file before it is renamed in:
/// with the upload's own time, every later start found "same size, other
/// time" and downloaded the copy to hash it (compare_files). A server that
/// refuses the times leaves the copy with its own, as before.
///
/// Atomic write: we stream into `<remote>.submarine-tmp`, then rename onto
/// the real destination on success. Without this a mid-write SSH channel
/// drop (VPN handoff, laptop sleep, TCP RST) would leave the destination
/// truncated because TRUNCATE zeroed it at open time, and any consumer on
/// the server would read a partial file until the next watcher event
/// corrects it. The sibling `sftp_download_file` uses the same pattern.
///
/// The copy takes the place of the file that is there, so it takes over its
/// permissions and its owner (`taken_over`): a script stays runnable, and a
/// file only its owner may read stays one. Where the server has a link, the link
/// stays, and the file it leads to is the one replaced. `is_new`: the scan found
/// no file there, so there's nothing to ask about (`RemoteTree::is_new`).
async fn sftp_upload_file(
    sftp: &SftpSession,
    uploads: &Uploads,
    local: &Path,
    remote: &str,
    is_new: bool,
) -> Result<Sent, String> {
    if let Some(parent) = std::path::Path::new(remote).parent() {
        let pstr = parent.to_string_lossy().replace('\\', "/");
        if !pstr.is_empty() && pstr != "/" {
            sftp_mkdir_p(sftp, &pstr).await?;
        }
    }
    {
        let _turn = uploads.beside_others(remote).await;
        let there = if is_new { None } else { answered(sftp.symlink_metadata(remote).await)? };
        if there.as_ref().map(FileAttributes::file_type) != Some(FileType::Symlink) {
            return put_in_place(sftp, local, remote, there.as_ref()).await;
        }
    }
    if stands_for_a_link(sftp, local, remote).await? {
        return Ok(Sent::LinkKept);
    }
    if let Some((path, told)) = behind_link(sftp, remote).await? {
        let _turn = uploads.alone(&path).await;
        if let Some(there) = file_behind(sftp, remote, &path, told).await? {
            return put_in_place(sftp, local, &path, Some(&there)).await;
        }
    }
    // It leads to no file, or nobody can tell where: it is replaced itself.
    let _turn = uploads.beside_others(remote).await;
    put_in_place(sftp, local, remote, None).await
}

/// What became of an upload.
#[derive(Debug, PartialEq)]
enum Sent {
    Yes,
    /// The server has a link there, and the file here only stands for one.
    LinkKept,
}

/// What the log says of a `Sent::LinkKept`.
const LINK_KEPT: &str = "The server has a link here. The file on this device only holds a link's text, \
                         as Git writes it where it can't make a link, so both were left alone.";

/// Whose turn it is among a mirror's uploads. They go side by side, but not two
/// that write into one temporary file, a bit of each.
///
/// To one path that is easily seen, without case, which the server may ignore:
/// `A.txt` and `a.txt` are one file there. An upload through a link could meet
/// another at the file the link leads to, and between the old file and the new
/// one the link seems to lead nowhere. So a link's goes alone among all that
/// write to a file of that name. The name, as more than one path can lead to a
/// file: its folder may be a link.
#[derive(Default)]
struct Uploads(std::sync::Mutex<HashMap<String, std::sync::Weak<tokio::sync::RwLock<()>>>>);

impl Uploads {
    /// The turn of an upload to `path` itself. The path goes first: who waits
    /// for one that has it must not hold the name.
    async fn beside_others(&self, path: &str) -> (tokio::sync::OwnedRwLockWriteGuard<()>, tokio::sync::OwnedRwLockReadGuard<()>) {
        let to_path = self.turn(fold_case(path)).write_owned().await;
        (to_path, self.to_name_of(path).read_owned().await)
    }

    /// The turn of an upload through a link, to `path`.
    async fn alone(&self, path: &str) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.to_name_of(path).write_owned().await
    }

    /// The uploads that write to the name `path` ends in. (No path is taken for
    /// a name: each has a `/`.)
    fn to_name_of(&self, path: &str) -> Arc<tokio::sync::RwLock<()>> {
        self.turn(fold_case(path.rsplit('/').next().unwrap_or(path)))
    }

    fn turn(&self, to: String) -> Arc<tokio::sync::RwLock<()>> {
        let mut turns = self.0.lock().unwrap_or_else(|e| e.into_inner());
        turns.retain(|_, turn| turn.strong_count() > 0);
        let turn = turns.get(&to).and_then(std::sync::Weak::upgrade).unwrap_or_default();
        turns.insert(to, Arc::downgrade(&turn));
        turn
    }
}

/// Whether the file here only stands for the link the server has at `link`:
/// where Git can't make one (on Windows, mostly), it writes a small file with
/// the link's text. Sent as any other, that text took the place of the link, or
/// of all that the file it leads to had in it.
///
/// A text other than the server's is that of a link which leads elsewhere now,
/// when it reads as a path from there: one line that starts with `../`, or with
/// the name of something beside the link, on either side. (Where it leads may
/// not be here: the mirror can leave it out.)
async fn stands_for_a_link(sftp: &SftpSession, local: &Path, link: &str) -> Result<bool, String> {
    const LONGEST: u64 = 4096;
    if !tokio::fs::metadata(local).await.is_ok_and(|m| (1..=LONGEST).contains(&m.len())) {
        return Ok(false);
    }
    let Ok(text) = tokio::fs::read_to_string(local).await else { return Ok(false) };
    if text.contains(['\n', '\r', '\0']) {
        return Ok(false);
    }
    let link_text = answered(sftp.read_link(link).await)?;
    if link_text.as_deref() == Some(text.as_str()) {
        return Ok(true);
    }
    if text.contains('\\') {
        return Ok(false);
    }
    let own = link.rsplit('/').next().unwrap_or(link);
    let name = match text.split('/').next().unwrap_or_default() {
        "" => return Ok(link_text.is_some_and(|text| text.starts_with('/'))),
        "." | ".." => return Ok(true),
        name if fold_case(name) == fold_case(own) => return Ok(false),
        name => name,
    };
    // Not `C:`, which is a place of its own on Windows.
    if crate::is_safe_dir_entry_name(name) {
        if let Some(folder) = local.parent() {
            if tokio::fs::symlink_metadata(folder.join(name)).await.is_ok() {
                return Ok(true);
            }
        }
    }
    // By the folder's list: the text may be a password and no name at all, and
    // a server may write down each path it is asked about.
    let folder = link.strip_suffix(own).map_or("/", |folder| if folder.len() > 1 { folder.trim_end_matches('/') } else { "/" });
    let beside = answered(crate::sftp_listing::read_dir(sftp, folder).await)?;
    Ok(beside.is_some_and(|mut entries| entries.any(|entry| entry.file_name() == name)))
}

/// Where a link on the server leads in the end (there may be nothing), and
/// whether the server itself went all the way. `None`: it can't be told for
/// certain.
async fn behind_link(sftp: &SftpSession, link: &str) -> Result<Option<(String, bool)>, String> {
    // OpenSSH goes all the way. Over FTP, where files go over the shell, and on
    // some other servers the path stays the link's own.
    let mut path = answered(sftp.canonicalize(link).await)?.unwrap_or_else(|| link.to_string());
    for step in 0..=16 {
        match sftp.symlink_metadata(path.as_str()).await {
            Err(e) if is_no_such_file(&e) => return Ok(Some((path, step == 0))),
            answer => match answered(answer)? {
                Some(attrs) if attrs.file_type() == FileType::Symlink => {}
                Some(_) => return Ok(Some((path, step == 0))),
                None => return Ok(None),
            },
        }
        match one_link_on(sftp, &path).await? {
            Some(next) => path = next,
            None => return Ok(None),
        }
    }
    Ok(None)
}

/// Where the link at `path` leads, by its text.
async fn one_link_on(sftp: &SftpSession, path: &str) -> Result<Option<String>, String> {
    let Some(text) = answered(sftp.read_link(path).await)? else { return Ok(None) };
    // A server on Windows writes other paths than it takes.
    if text.is_empty() || text.contains('\\') || !path.starts_with('/') {
        return Ok(None);
    }
    let up = |path: &str| path[..path.rfind('/').unwrap_or(0)].to_string();
    let mut at = if text.starts_with('/') { String::new() } else { up(path) };
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." if at.is_empty() => {}
            ".." => {
                // Up from a folder that is itself a link isn't where its path
                // says.
                let folder = answered(sftp.symlink_metadata(at.as_str()).await)?;
                if folder.map(|attrs| attrs.file_type()) != Some(FileType::Dir) {
                    return Ok(None);
                }
                at = up(&at);
            }
            name => {
                at.push('/');
                at.push_str(name);
            }
        }
    }
    Ok(Some(at))
}

/// The file at `path`, where the link at `link` leads (`behind_link`), if there
/// is one. `told`: it was the server that said so. Else, followed by the link's
/// text, it must be the file the server itself finds there: a login that is kept
/// in its folder may see other paths than the link was made with.
async fn file_behind(sftp: &SftpSession, link: &str, path: &str, told: bool) -> Result<Option<FileAttributes>, String> {
    let there = answered(sftp.symlink_metadata(path).await)?.filter(|attrs| attrs.file_type() == FileType::File);
    let Some(there) = there else { return Ok(None) };
    if told {
        return Ok(Some(there));
    }
    let found = answered(sftp.metadata(link).await)?;
    // (An FTP server may tell the time of the one and not of the other.)
    let same = |found: FileAttributes| found.size == there.size && (found.mtime == there.mtime || found.mtime.is_none() || there.mtime.is_none());
    Ok(found.is_some_and(same).then_some(there))
}

/// Writes `local` to `remote`, over the file that is `there`.
async fn put_in_place(sftp: &SftpSession, local: &Path, remote: &str, there: Option<&FileAttributes>) -> Result<Sent, String> {
    let kept = there.map_or_else(FileAttributes::empty, taken_over);
    let tmp = temp_of(remote);
    let local_meta = tokio::fs::metadata(local).await.ok();
    // Made with the permissions it will have, so that its content is never
    // readable by more people than it will be.
    let created = FileAttributes { permissions: kept.permissions, ..FileAttributes::empty() };
    sftp_stream_file(sftp, local, &tmp, created).await?;
    dress_copy(sftp, &tmp, local_meta.as_ref().and_then(times_of), &kept).await;
    // Rename over the destination. On POSIX SFTP servers `sftp.rename` errors
    // if the destination already exists, so we unlink the previous copy first.
    // The lost-atomicity window here (destination missing between remove and
    // rename) is microseconds and only affects readers that catch us mid-swap;
    // partial-write corruption we just prevented is a far worse failure mode.
    let _ = sftp.remove_file(remote).await;
    if let Err(e) = sftp.rename(&tmp, remote).await {
        // The old file wouldn't go (its folder may be another user's): then the
        // new one doesn't stay beside it. Without the old one it is all there is.
        if sftp.symlink_metadata(remote).await.is_ok() {
            let _ = sftp.remove_file(&tmp).await;
        }
        return Err(format!("sftp rename {} -> {}: {}", tmp, remote, e));
    }
    Ok(Sent::Yes)
}

/// The file an upload to `remote` is written to first.
fn temp_of(remote: &str) -> String {
    format!("{remote}{MIRROR_TEMP}")
}

/// What a copy takes over from the file it replaces: its owner, and its
/// permissions when the server tells them (an FTP server may not, which reads
/// as none at all). Nothing from what isn't a file.
fn taken_over(there: &FileAttributes) -> FileAttributes {
    if there.file_type() != FileType::File {
        return FileAttributes::empty();
    }
    let mode = there.permissions.map(|p| p & 0o7777).filter(|&m| m != 0);
    FileAttributes { permissions: mode, uid: there.uid, gid: there.gid, ..FileAttributes::empty() }
}

/// Gives a copy the local file's `times`, and the permissions and the owner of
/// the file whose place it takes (`taken_over`). In one request; when that is
/// refused each on its own, as one refusal would cost the others: only root may
/// give a file away, and an FTP server may know neither owners nor permissions.
/// (The permissions are set although the copy was made with them: the server's
/// umask went over those.)
async fn dress_copy(sftp: &SftpSession, copy: &str, times: Option<FileAttributes>, kept: &FileAttributes) {
    let (mode, uid, gid) = (kept.permissions, kept.uid, kept.gid);
    let owner = uid.or(gid);
    let times = times.unwrap_or_else(FileAttributes::empty);
    if times.mtime.is_none() && mode.is_none() && owner.is_none() {
        return;
    }
    let all = FileAttributes { permissions: mode, uid, gid, ..times.clone() };
    if sftp.set_metadata(copy, all).await.is_ok() {
        return;
    }
    if owner.is_some() {
        let _ = sftp.set_metadata(copy, FileAttributes { uid, gid, ..FileAttributes::empty() }).await;
    }
    if mode.is_some() {
        let _ = sftp.set_metadata(copy, FileAttributes { permissions: mode, ..FileAttributes::empty() }).await;
    }
    if times.mtime.is_some() {
        let _ = sftp.set_metadata(copy, times).await;
    }
}

/// Stream `local` into a new remote file `tmp`, created with `attrs` (none,
/// or just the permissions), for the caller to rename into place. A partial
/// file is removed again on an error.
async fn sftp_stream_file(sftp: &SftpSession, local: &Path, tmp: &str, attrs: FileAttributes) -> Result<(), String> {
    let mut f = tokio::fs::File::open(local).await
        .map_err(|e| format!("can't read {}: {}", crate::display_path(local), e))?;
    // A refusal names the folder: the temporary file is ours, the folder is
    // what someone can do something about.
    let folder = Path::new(tmp).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let write_result: Result<(), String> = async {
        let mut handle = sftp.open_with_flags_and_attributes(
            tmp,
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE,
            attrs,
        ).await.map_err(|e| format!("can't write in {}: {}", folder, sftp_reason(&e)))?;

        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f.read(&mut buf).await.map_err(|e| format!("can't read {}: {}", crate::display_path(local), e))?;
            if n == 0 { break; }
            handle.write_all(&buf[..n]).await.map_err(|e| format!("the upload broke off: {}", e))?;
        }
        // Flush + close errors are real (bytes may not have landed) — propagate.
        handle.flush().await.map_err(|e| format!("the upload broke off: {}", e))?;
        handle.shutdown().await.map_err(|e| format!("the upload broke off: {}", e))?;
        Ok(())
    }.await;
    if let Err(e) = write_result {
        // Best-effort cleanup of the partial tmp before returning the error
        // so we don't leave `<name>.submarine-tmp` littering the remote root.
        let _ = sftp.remove_file(tmp).await;
        return Err(e);
    }
    Ok(())
}

/// Why a download didn't take the place of the file here.
const EDITED_HERE: &str = "This file was made or changed on this device after the mirror had looked at it, \
so the server's copy wasn't put over it.";

/// Stream a remote file down into a local path. Mirror image of
/// `sftp_upload_file`: chunked read so big files don't sit in RAM, parent
/// directory created on demand. After a successful pull we stamp the
/// local file's mtime to match the remote's so the next dry-run doesn't
/// see the local copy as "newer" (it was just created — wall-clock now —
/// even though its contents are exactly the remote's older bytes).
/// `most`: the bytes after which it is stopped (`crate::most_bytes`).
/// `was`: the file here as the scan found it. One that was made or edited since
/// stays (`EDITED_HERE`): a first sync can take hours, and its downloads wrote
/// over what was saved here meanwhile.
async fn sftp_download_file(
    sftp: &SftpSession,
    remote: &str,
    local: &Path,
    remote_mtime_secs: Option<u64>,
    most: u64,
    was: Option<Stamp>,
) -> Result<(), String> {
    let edited = || async { tokio::fs::metadata(local).await.is_ok_and(|now| Some(stamp_of(&now)) != was) };
    if edited().await {
        return Err(EDITED_HERE.into());
    }
    // The root passed the path policy; what the server has under it hasn't: a
    // mirror of the home folder and a remote `.config/autostart`, say.
    crate::check_incoming_path(local)?;
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent).await
            .map_err(|e| format!("local mkdir {:?}: {}", parent, e))?;
    }
    // Atomic write: stream into `<local>.submarine-tmp` first, then rename
    // into place. If the process / network / disk dies mid-download, the
    // user is left with the previous good file (if any) PLUS a stray
    // .submarine-tmp they can spot and remove — instead of a truncated
    // copy stamped with the remote's mtime, which the next dry-run would
    // believe is fully synced. Rename is atomic on the same FS volume on
    // Windows, Linux, and macOS.
    let mut tmp = local.as_os_str().to_owned();
    tmp.push(".submarine-tmp");
    let tmp_path = std::path::PathBuf::from(tmp);

    let mut handle = sftp.open(remote).await
        .map_err(|e| format!("sftp open {}: {}", remote, e))?;
    let mut f = tokio::fs::File::create(&tmp_path).await
        .map_err(|e| format!("local create {:?}: {}", tmp_path, e))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut got = 0u64;
    loop {
        let n = match handle.read(&mut buf).await {
            Ok(n) => n,
            Err(e) => {
                // As for a write below: the part file goes, so a download
                // that fails doesn't leave one behind on every run.
                drop(f);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(format!("sftp read: {}", e));
            }
        };
        if n == 0 { break; }
        got += n as u64;
        if got > most {
            drop(f);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(crate::PAST_ITS_SIZE.to_string());
        }
        if let Err(e) = f.write_all(&buf[..n]).await {
            // Best-effort: drop the partial tmp file so it doesn't linger.
            drop(f);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(format!("local write: {}", e));
        }
    }
    // Propagate flush errors. Earlier this silently swallowed them with
    // `.ok()`, which combined with the next-line set_file_mtime call
    // produced a partial file stamped with the remote mtime — invisible
    // to dry-run because size matched roughly and mtime matched exactly.
    if let Err(e) = f.flush().await {
        drop(f);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(format!("local flush: {}", e));
    }
    drop(f);
    if edited().await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(EDITED_HERE.into());
    }
    if let Err(e) = tokio::fs::rename(&tmp_path, local).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(format!("local rename {:?} -> {:?}: {}", tmp_path, local, e));
    }
    if let Some(secs) = remote_mtime_secs {
        let ft = filetime::FileTime::from_unix_time(secs as i64, 0);
        let _ = filetime::set_file_mtime(local, ft);
    }
    Ok(())
}

/// Where soft deletes go: `.submarine-trash` in the mirror's folder on the
/// server. Cheaper than a full delete, and lets the user recover from a bad
/// local action without server-side support.
#[derive(Default)]
struct Trash {
    /// What is deleted now goes with this.
    go: Option<Go>,
    /// The folders that went there in this batch, as far as the server let them.
    /// All that was in them had its turn, so the server isn't asked about it.
    whole: HashSet<String>,
}

/// Whether something was moved to the trash, or why the server refused. With an
/// error it is no use to try anything else.
type Moved = Result<Result<(), String>, String>;

/// What was deleted in one go. It has one folder in the trash, named after the
/// time, and keeps its path in there, so that a project can be moved back as it
/// was. Each file had a folder of its own there, with nothing but its name: of a
/// hundred `index.html`, nobody could tell where they belonged.
struct Go {
    /// That folder, on the server.
    folder: String,
    /// When something was last moved there.
    last: Instant,
    /// What was, by the path it had. Without case, which a server may ignore.
    moved: HashSet<String>,
    /// The folders made in there for it, by their path in there.
    made: HashSet<String>,
}

impl Go {
    async fn new(sftp: &SftpSession, root: &str) -> Result<Go, String> {
        let trash = format!("{root}/.submarine-trash");
        sftp_mkdir_p(sftp, &trash).await?;
        let time = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let (mut folder, mut n) = (format!("{trash}/{time}"), 1);
        while let Err(e) = sftp.create_dir(&folder).await {
            // There may be one of this second: another mirror's, or the last one.
            n += 1;
            if n > 100 || sftp.metadata(&folder).await.is_err() {
                return Err(format!("mkdir {}: {}", folder, sftp_reason(&e)));
            }
            folder = format!("{trash}/{time}-{n}");
        }
        // For this login only, where the server can do that. A file could have
        // been in a folder that nobody else may open, and of a website it could be
        // the one that shouldn't have been online.
        let private = FileAttributes { permissions: Some(0o700), ..FileAttributes::empty() };
        let _ = sftp.set_metadata(&folder, private).await;
        Ok(Go { folder, last: Instant::now(), moved: HashSet::new(), made: HashSet::new() })
    }

    /// Whether `rel` was moved there before, or a folder it was in. Not every
    /// server refuses to move one file over another.
    fn has(&self, rel: &str) -> bool {
        path_to(&fold_case(rel)).any(|path| self.moved.contains(path))
    }

    /// Moves `rel` there from `root`: a file, or a folder with all that is in it.
    async fn put(&mut self, sftp: &SftpSession, root: &str, rel: &str) -> Moved {
        let not_moved = |what: String, e: SftpError| {
            let why = format!("{}: {}", what, sftp_reason(&e));
            if no_answer(&e) { Err(why) } else { Ok(Err(why)) }
        };
        for (end, _) in rel.match_indices('/') {
            let folder = &rel[..end];
            if !self.made.contains(folder) {
                let there = format!("{}/{folder}", self.folder);
                if let Err(e) = sftp_mkdir(sftp, &there).await {
                    return not_moved(format!("mkdir {there}"), e);
                }
                self.made.insert(folder.to_string());
            }
        }
        let to = format!("{}/{rel}", self.folder);
        if let Err(e) = sftp.rename(format!("{root}/{rel}"), &to).await {
            return not_moved(format!("move to {to}"), e);
        }
        self.moved.insert(fold_case(rel));
        self.last = Instant::now();
        Ok(Ok(()))
    }

    /// Whether it is this folder that couldn't take `rel`: the place in it is taken
    /// (the server may read two names as one where `has` doesn't), or somebody
    /// emptied the trash.
    async fn is_unfit(&self, sftp: &SftpSession, rel: &str) -> bool {
        let to = format!("{}/{rel}", self.folder);
        let folder = to.rsplit_once('/').map_or("", |(folder, _)| folder);
        matches!(answered(sftp.symlink_metadata(&to).await), Ok(Some(_))) || matches!(answered(sftp.metadata(folder).await), Ok(None))
    }
}

impl Trash {
    /// Deletes this far apart aren't one go.
    const APART: Duration = Duration::from_secs(10);
    /// So many refusals in one folder, and the rest of it isn't tried: it will be
    /// somebody else's, too.
    const REFUSED: usize = 20;

    fn next_batch(&mut self) {
        self.whole.clear();
        if self.go.as_ref().is_some_and(|go| go.last.elapsed() > Self::APART) {
            self.go = None;
        }
    }

    /// Moves `rel` there from `root`, a folder (`is_dir`) with all that is in it.
    /// Returns where it is now.
    async fn take(&mut self, sftp: &SftpSession, root: &str, rel: &str, is_dir: bool) -> Result<String, String> {
        let mut left = vec![(rel.to_string(), is_dir, 0)];
        let (mut emptied, mut refused) = (Vec::new(), Vec::new());
        let (mut entries, mut path_bytes) = (0usize, 0usize);
        while let Some((rel, is_dir, depth)) = left.pop() {
            // Part of a folder may be there already: a big delete comes in several
            // batches. Then the rest follows, one by one.
            let in_part = is_dir && self.go.as_ref().is_some_and(|go| go.made.contains(&rel));
            if !in_part {
                match self.take_one(sftp, root, &rel).await? {
                    Ok(()) => continue,
                    // It can't go whole: a Windows server moves no folder that a
                    // program has something open in. The rest of it can.
                    Err(_) if is_dir => {}
                    Err(why) => {
                        refused.push(why);
                        if refused.len() == Self::REFUSED {
                            return Err(refused.swap_remove(0));
                        }
                        continue;
                    }
                }
            }
            if let Some(why) = walk_refused(depth, entries, path_bytes) {
                return Err(why);
            }
            let folder = format!("{root}/{rel}");
            let rest = crate::sftp_listing::read_dir(sftp, &folder).await.map_err(|e| format!("list {}: {}", folder, sftp_reason(&e)))?;
            for entry in rest.filter(|entry| crate::sftp_listing::is_plain_name(&entry.file_name())) {
                let path = format!("{rel}/{}", entry.file_name());
                entries = entries.saturating_add(1);
                path_bytes = path_bytes.saturating_add(path.len());
                left.push((path, entry.file_type().is_dir(), depth + 1));
            }
            emptied.push(folder);
        }
        for folder in emptied.iter().rev() {
            if let Err(e) = sftp.remove_dir(folder).await {
                refused.push(format!("rmdir {}: {}", folder, sftp_reason(&e)));
            }
        }
        if is_dir {
            self.whole.insert(rel.to_string());
        }
        if !refused.is_empty() {
            return Err(refused.swap_remove(0));
        }
        let place = self.go.as_ref().map(|go| go.folder.as_str()).unwrap_or_default();
        Ok(place.strip_prefix(root).unwrap_or(place).trim_start_matches('/').to_string())
    }

    async fn take_one(&mut self, sftp: &SftpSession, root: &str, rel: &str) -> Moved {
        if self.go.as_ref().is_some_and(|go| go.has(rel)) {
            self.go = None;
        }
        let mut fresh = false;
        loop {
            let go = match &mut self.go {
                Some(go) => go,
                none => {
                    fresh = true;
                    none.insert(Go::new(sftp, root).await?)
                }
            };
            let moved = go.put(sftp, root, rel).await?;
            if moved.is_ok() || fresh || !go.is_unfit(sftp, rel).await {
                return Ok(moved);
            }
            self.go = None;
        }
    }
}

/// `rel` and the folders it is in.
fn path_to(rel: &str) -> impl Iterator<Item = &str> {
    rel.match_indices('/').map(|(end, _)| &rel[..end]).chain([rel])
}

/// The first thing in a server folder the mirror doesn't copy, by its path
/// below the mirror's root: what the filter skips or "Only these" leaves out,
/// a link or an entry of no type, or a folder that won't list (or is too big
/// to look through). A soft delete moves a folder into the trash whole, so
/// only a folder that is all the mirror's.
async fn not_copied_inside(sftp: &SftpSession, remote_root: &str, folder: &str, filter: &Filter, at_once: usize) -> Option<String> {
    let prefix = format!("{}/", remote_root.trim_end_matches('/'));
    let rel_of = |path: &str| path.strip_prefix(&prefix).unwrap_or(path).to_string();
    let mut entries = 0usize;
    let mut path_bytes = 0usize;
    let list = |dir: String, depth| async move { (crate::sftp_listing::read_dir(sftp, &dir).await, dir, depth) };
    let mut walk = crate::sftp_listing::Walk::new(folder, at_once, list);
    while let Some((read, dir, depth)) = walk.next().await {
        if walk_refused(depth, entries, path_bytes).is_some() {
            return Some(rel_of(&dir));
        }
        let Ok(read) = read else {
            return Some(rel_of(&dir));
        };
        for entry in read {
            entries = entries.saturating_add(1);
            let name = entry.file_name();
            if name == "." || name == ".." { continue; }
            let path = format!("{}/{}", dir.trim_end_matches('/'), name);
            let rel = rel_of(&path);
            // A name this device can't store never got here.
            if !crate::is_safe_dir_entry_name(&name) { return Some(rel); }
            let kind = entry.file_type();
            if kind.is_dir() && !filter.skips(&rel, true) {
                path_bytes = path_bytes.saturating_add(path.len());
                walk.add(path, depth + 1);
            } else if !(kind.is_file() && filter.takes(&rel, false)) {
                return Some(rel);
            }
        }
    }
    None
}

/// What the server said, once. OpenSSH's message is the status's own name,
/// so the error's "code: message" reads "Permission denied: Permission
/// denied".
fn sftp_reason(e: &SftpError) -> String {
    match e {
        SftpError::Status(s) if !s.error_message.trim().is_empty() => s.error_message.trim().to_string(),
        _ => e.to_string(),
    }
}

fn is_status(e: &SftpError, code: StatusCode) -> bool {
    matches!(e, SftpError::Status(status) if status.status_code == code)
}

/// The server answered that the path is not there.
pub(crate) fn is_no_such_file(e: &SftpError) -> bool {
    is_status(e, StatusCode::NoSuchFile)
}

/// No answer came: the connection is gone or stuck, or (over FTP) every one is
/// busy. That says nothing about what was asked.
fn no_answer(e: &SftpError) -> bool {
    match e {
        SftpError::Status(status) => matches!(status.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost),
        SftpError::Limited(_) => false,
        _ => true,
    }
}

/// The server's answer, or `None` for a no: it isn't there, or the server won't
/// or can't say. An error when no answer came. Taken for a no as well, that had
/// a link or a newer file on the server written over.
fn answered<T>(answer: Result<T, SftpError>) -> Result<Option<T>, String> {
    match answer {
        Ok(said) => Ok(Some(said)),
        Err(e) if no_answer(&e) => Err(format!("The server didn't answer: {}", sftp_reason(&e))),
        Err(_) => Ok(None),
    }
}

/// Remove a remote path for good. A file or a link is unlinked. A directory
/// goes with RMDIR, which only takes an empty one: whatever the mirror did
/// not put there (excluded files, files from somewhere else) is never deleted
/// along with it, and the directory then stays, with a line in the log.
async fn sftp_hard_delete(sftp: &SftpSession, target: &str) -> Result<(), String> {
    let refused = match sftp.remove_file(target).await {
        Ok(()) => return Ok(()),
        Err(e) if is_no_such_file(&e) => return Ok(()),
        Err(e) => e,
    };
    // REMOVE was refused. The answer doesn't say whether that is because the
    // path is a directory (OpenSSH on Linux says a bare "Failure" for one),
    // so ask what is there, without following a link.
    match sftp.symlink_metadata(target).await {
        Err(e) if is_no_such_file(&e) => Ok(()),
        Ok(meta) if meta.file_type() == FileType::Dir => match sftp.remove_dir(target).await {
            Ok(()) => Ok(()),
            Err(e) if is_no_such_file(&e) => Ok(()),
            // "Failure" is how a server says "not empty".
            Err(e) if is_status(&e, StatusCode::Failure) => {
                Err(format!("rmdir {}: {}. A directory is only removed once it is empty.", target, e))
            }
            Err(e) => Err(format!("rmdir {}: {}", target, e)),
        },
        _ => Err(format!("rm {}: {}", target, refused)),
    }
}

/// The order a batch of changed paths is handled in when deletes are for
/// good: deepest first. A directory deleted together with what was in it
/// arrives as one path per entry, in no particular order, and the directory
/// can only be removed after its entries.
fn deepest_first(paths: &mut [PathBuf]) {
    paths.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
}

// ---------------------------------------------------------------------------
// Content comparison
// ---------------------------------------------------------------------------
//
// rsync's default "quick check" treats two files as equal when both their
// size and mtime match. That's wrong in the strict sense — a file edited
// in-place that preserves its size and gets `touch -m`-ed back to the old
// mtime would slip through — but it's correct in every practical scenario
// and cheap. For the cases where the quick check *can't* decide (same
// size, different mtimes) we fall back to a full SHA-256 of both sides
// so we don't get fooled by a server with skewed clocks or an editor
// that touches mtime without changing content.
//
// Different sizes always mean different content; we don't bother hashing.
// "Newer wins" is then a stable rule for picking the direction of the
// transfer.

enum CompareResult {
    Identical,
    LocalNewer,
    RemoteNewer,
}

/// Why two files couldn't be compared.
struct Uncompared {
    why: String,
    /// The server gave no answer (`no_answer`).
    unheard: bool,
}

/// Something on this device was in the way.
impl From<String> for Uncompared {
    fn from(why: String) -> Uncompared {
        Uncompared { why, unheard: false }
    }
}

async fn local_sha256(path: &Path) -> Result<[u8; 32], String> {
    let mut f = tokio::fs::File::open(path).await
        .map_err(|e| format!("local open {:?}: {}", path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await.map_err(|e| format!("local read: {}", e))?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

async fn sftp_sha256(sftp: &SftpSession, remote: &str) -> Result<[u8; 32], Uncompared> {
    let mut h = sftp.open(remote).await
        .map_err(|e| Uncompared { why: format!("sftp open {}: {}", remote, e), unheard: no_answer(&e) })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = h.read(&mut buf).await.map_err(|e| {
            let said = e.get_ref().and_then(|e| e.downcast_ref::<SftpError>());
            Uncompared { unheard: said.is_none_or(no_answer), why: format!("sftp read: {}", e) }
        })?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// The side whose file was changed last, by the times of the two.
fn changed_last(local_meta: &std::fs::Metadata, remote_attr: &FileAttributes) -> CompareResult {
    match times_of_both(local_meta, remote_attr) {
        (here, there) if here >= there => CompareResult::LocalNewer,
        _ => CompareResult::RemoteNewer,
    }
}

/// When the two were changed, in seconds: the one here, and the server's.
fn times_of_both(local_meta: &std::fs::Metadata, remote_attr: &FileAttributes) -> (u64, u64) {
    let here = local_meta.modified().ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs()).unwrap_or(0);
    (here, remote_attr.mtime.map(u64::from).unwrap_or(0))
}

/// What the sizes and times of two files tell. `None`: they have one size and
/// two times, so it takes a look at what is in them.
fn by_size_and_time(local_meta: &std::fs::Metadata, remote_attr: &FileAttributes) -> Option<CompareResult> {
    if local_meta.len() != remote_attr.size.unwrap_or(0) {
        return Some(changed_last(local_meta, remote_attr));
    }
    // Same size, same mtime → call it equal. Empty files we also call equal
    // because the hash is degenerate and would just confirm what we know.
    let (here, there) = times_of_both(local_meta, remote_attr);
    (here == there).then_some(CompareResult::Identical)
}

/// `tidy`: when the hashes say "the same" across two times, one copy gets
/// the other's time, so the next start needn't hash it again (a copy uploaded
/// before uploads set them): the server's copy gets this one's, or, when the
/// server is not to be written to, this one gets the server's. Only in a real
/// run: a dry run or a scan changes nothing.
async fn compare_files(
    sftp: &SftpSession,
    local: &Path,
    remote: &str,
    local_meta: &std::fs::Metadata,
    remote_attr: &FileAttributes,
    tidy: Tidy,
) -> Result<CompareResult, Uncompared> {
    if let Some(told) = by_size_and_time(local_meta, remote_attr) {
        return Ok(told);
    }
    // Same size, different mtime — the only ambiguous bucket. Hash both
    // sides and trust the digests. If they actually match, the difference
    // was clock drift / a metadata-only touch and there's nothing to move.
    let lh = local_sha256(local).await?;
    let rh = sftp_sha256(sftp, remote).await?;
    if lh == rh {
        if tidy.there {
            if let Some(times) = times_of(local_meta) {
                let _ = sftp.set_metadata(remote, times).await;
            }
        } else if tidy.here {
            if let Some(secs) = remote_attr.mtime {
                let _ = filetime::set_file_mtime(local, filetime::FileTime::from_unix_time(i64::from(secs), 0));
            }
        }
        return Ok(CompareResult::Identical);
    }
    Ok(changed_last(local_meta, remote_attr))
}

// ---------------------------------------------------------------------------
// Dry-run: walk both trees and report what to move
// ---------------------------------------------------------------------------

pub async fn dry_run(
    files: Files,
    spec: MirrorSpec,
) -> Result<DryRunReport, String> {
    let local_root = PathBuf::from(&spec.local);
    if !local_root.is_dir() {
        return Err(format!("local path not a directory: {}", spec.local));
    }
    let direction = Direction::of(&spec)?;
    let filter = Filter::new(&spec)?;
    let (sftp, folders_at_once) = files.open().await?;

    let mut entries = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut seen = HashSet::new();
    // walk_remote goes first and only takes down what the server has.
    // walk_local then does the bulk of the work: for every local file it
    // decides upload-* / download-* / skip via compare_files (size,
    // mtime, hash-on-tie). remote_only fills in the gap — files that exist
    // on the server but not in `seen`, i.e. truly remote-only paths. This
    // split avoids hashing each ambiguous file twice.
    let mut scanned = 0u32;
    let folds = folds_case(&local_root);
    let mut tree = RemoteTree { coarse_times: files.coarse_times(), folders_at_once, links_here: LinksHere::new(folds), ..RemoteTree::default() };
    walk_remote(&sftp, &spec.remote, &spec.remote, &filter,
                &mut tree, &mut scanned, &mut HashSet::new(), Tidy::default()).await?;
    needs_server_folder(direction, &tree, &spec.remote)?;
    tree.case = CaseClashes::of_server(direction.writes_here() && folds, &tree.found);
    walk_local(&local_root, &local_root, &spec.remote, &filter, &sftp,
               direction.conflict_mode(&spec), &mut tree,
               &mut entries, &mut total_bytes, &mut seen, &mut scanned, &mut Vec::new(), Tidy::default()).await?;
    remote_only(&tree, &filter, &seen, &mut entries, &mut total_bytes);
    one_way(direction, &mut entries, &mut total_bytes);
    without_older_copies(&sftp, &local_root, &spec.remote, &mut tree, &seen, &mut entries, &mut total_bytes).await;
    let left_there = if direction.writes_here() { tree.left_there() } else { Vec::new() };
    let unseen = tree.unlisted.iter().chain(&tree.unanswered).map(|(rel, _)| shown_as(rel, &spec.remote)).collect();
    Ok(DryRunReport { entries, total_bytes, case_clashes: tree.case.shown(), left_there, unseen })
}

/// How a path below a mirror's top folder is named to the user; the top folder
/// itself, "", by its path on the server.
fn shown_as(rel: &str, remote_root: &str) -> String {
    if rel.is_empty() { remote_root.to_string() } else { rel.to_string() }
}

/// A copy from the server alone needs the server's folder: without it (a
/// mistyped path, or one that won't list) the copy would end "done" with
/// nothing copied.
fn needs_server_folder(direction: Direction, tree: &RemoteTree, remote: &str) -> Result<(), String> {
    if direction != Direction::Download {
        return Ok(());
    }
    if tree.no_root {
        return Err(format!("The server has no folder {}.", remote));
    }
    match tree.unlisted.iter().find(|(rel, _)| rel.is_empty()) {
        Some((_, why)) => Err(format!("Couldn't list the server folder {}: {}", remote, why)),
        None => Ok(()),
    }
}

/// Leaves the moves of a scan that go the mirror's way, and their size.
fn one_way(direction: Direction, moves: &mut Vec<DryRunEntry>, total: &mut u64) {
    if direction == Direction::Both {
        return;
    }
    moves.retain(|e| direction.moves(&e.action));
    *total = moves.iter().fold(0u64, |sum, e| sum.saturating_add(e.size));
}

/// A mirror's folder on the server, by the path it was given and by the one the
/// server has for it: a link in it may lead to either.
struct ServerRoot {
    given: String,
    real: String,
}

impl ServerRoot {
    async fn of(sftp: &SftpSession, given: &str) -> ServerRoot {
        let real = sftp.canonicalize(given).await.unwrap_or_else(|_| given.to_string());
        ServerRoot { given: given.to_string(), real }
    }

    /// `path` on the server by its path below that folder, if it is in it.
    fn below(&self, path: &str) -> Option<String> {
        let below = |root: &str| Some(path.strip_prefix(root.trim_end_matches('/'))?.strip_prefix('/')?.to_string());
        below(&self.real).or_else(|| below(&self.given))
    }
}

/// Whether the file the server's link at `link` leads to is mirrored itself, and
/// has a copy of its own here.
async fn leads_to_a_mirrored_file(sftp: &SftpSession, server_root: &ServerRoot, local_root: &Path, tree: &RemoteTree, link: &str) -> bool {
    let Ok(Some((path, _))) = behind_link(sftp, link).await else { return false };
    let Some(rel) = server_root.below(&path).filter(|rel| tree.found.contains_key(rel)) else { return false };
    let here = local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    tokio::fs::symlink_metadata(here).await.is_ok_and(|meta| meta.is_file())
}

/// Where the server has a link to a file that is mirrored too, the two files
/// here are one file there (as are those of two links to one file). Each was
/// sent when it differed: the older one over the newer, and at the next start
/// the newer one over that again. So of those that are one file there, only the
/// one changed last goes up. The others stay as they are, and one that says
/// something else goes into `tree.older`, for the log.
async fn without_older_copies(
    sftp: &SftpSession,
    local_root: &Path,
    remote_root: &str,
    tree: &mut RemoteTree,
    seen: &HashSet<String>,
    moves: &mut Vec<DryRunEntry>,
    total: &mut u64,
) {
    let goes_up: HashSet<String> = moves.iter().filter(|e| e.action == "upload-modified").map(|e| e.path.clone()).collect();
    // The walk of the server took each link down with the size of the file it
    // leads to: only those of a size that is written over have to be followed.
    let size_there = |rel: &str| tree.found.get(rel).and_then(|attr| attr.size);
    let sizes: HashSet<u64> = goes_up.iter().filter_map(|rel| size_there(rel)).collect();
    let followed = |rel: &&String| {
        seen.contains(*rel) && !tree.kept_links.contains(*rel) && size_there(rel).is_some_and(|size| sizes.contains(&size))
    };
    let links: Vec<String> = tree.links.iter().filter(followed).cloned().collect();
    if links.is_empty() {
        return;
    }
    let mut left = links.into_iter();
    let mut asked = FuturesUnordered::new();
    // What isn't sent after all.
    let mut stays: HashSet<String> = HashSet::new();
    // Each file on the server, with the links to it.
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    loop {
        while asked.len() < 16 {
            let Some(link) = left.next() else { break };
            asked.push(async move {
                let at = format!("{}/{}", remote_root.trim_end_matches('/'), link);
                let file = match behind_link(sftp, &at).await {
                    Ok(Some((path, told))) => file_behind(sftp, &at, &path, told).await.map(|there| there.map(|_| path)),
                    Ok(None) => Ok(None),
                    Err(why) => Err(why),
                };
                (link, file)
            });
        }
        let Some((link, file)) = asked.next().await else { break };
        match file {
            Ok(Some(path)) => files.entry(path).or_default().push(link),
            // An upload replaces such a link itself, and nothing else.
            Ok(None) => {}
            Err(why) if goes_up.contains(&link) => {
                stays.insert(link.clone());
                tree.unanswered.push((link, why));
            }
            Err(_) => {}
        }
    }
    let server_root = ServerRoot::of(sftp, remote_root).await;
    let here = |rel: &str| local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    for (path, mut names) in files {
        names.extend(server_root.below(&path).filter(|rel| seen.contains(rel) && !tree.links.contains(rel)));
        // The one changed last, and of two as new the one the server has
        // already, then the file itself rather than a link to it.
        let mut copies = Vec::new();
        for rel in names {
            let changed = tokio::fs::metadata(here(&rel)).await.ok().and_then(|m| m.modified().ok());
            copies.push((changed, !goes_up.contains(&rel), !tree.links.contains(&rel), rel));
        }
        copies.sort();
        let Some((.., newest)) = copies.pop() else { continue };
        for (.., rel) in copies {
            if !goes_up.contains(&rel) {
                continue;
            }
            if !same_content(&here(&rel), &here(&newest)).await {
                tree.older.push((rel.clone(), newest.clone()));
            }
            stays.insert(rel);
        }
    }
    if !stays.is_empty() {
        moves.retain(|e| !stays.contains(&e.path));
        *total = moves.iter().fold(0u64, |sum, e| sum.saturating_add(e.size));
    }
}

/// Whether two files here say the same.
async fn same_content(a: &Path, b: &Path) -> bool {
    let size = |path: &Path| std::fs::metadata(path).map(|m| m.len()).ok();
    if size(a) != size(b) {
        return false;
    }
    match (local_sha256(a).await, local_sha256(b).await) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The folders the first sync makes, as (on the server, here): those one
/// side has and the other doesn't, on the sides the mirror writes to, when
/// the filter takes all that is in them. A folder with files it takes comes
/// with its first file anyway; an empty one only this way.
fn folders_to_make<'a>(
    direction: Direction,
    filter: &Filter,
    local_dirs: &'a [String],
    remote_dirs: &'a HashSet<String>,
) -> (Vec<&'a String>, Vec<&'a String>) {
    let local_set: HashSet<&String> = local_dirs.iter().collect();
    let up = local_dirs
        .iter()
        .filter(|rel| direction.writes_there() && !remote_dirs.contains(*rel) && filter.keeps(rel, true))
        .collect();
    let mut down: Vec<&String> = remote_dirs
        .iter()
        .filter(|rel| direction.writes_here() && !local_set.contains(rel) && filter.keeps(rel, true))
        .collect();
    down.sort();
    (up, down)
}

// ---------------------------------------------------------------------------
// Shell config sync: one-shot, push-only (local -> remote), no watcher
// ---------------------------------------------------------------------------
//
// "Push my shell config to this server" is deliberately NOT a mirror: there
// is no watcher, no MirrorMap entry, nothing to stop. The user clicks a
// button, sees what would change, and pushes. Nothing is ever half-written in
// place: a file is written next to its place and renamed in. One that is
// there already keeps its permissions and is moved to
// `~/.submarine-trash/shell-<time>/` first; a link on the server is left
// alone. The checks on the pairs themselves are in lib.rs
// (`shell_sync_targets`).

/// A pair as typed in Settings: a local file or folder, and where it goes on
/// the server, relative to the home folder there.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ShellSyncPair {
    pub local: String,
    pub remote: String,
}

/// A pair that passed the checks.
#[derive(Debug)]
pub struct ShellSyncTarget {
    /// The local file or folder, resolved.
    pub local: PathBuf,
    /// Where it goes, relative to the home folder on the server. "" is the
    /// home folder itself, which only a folder's contents can go to.
    pub rel: String,
}

/// More files than this in one push is a pair that points at the wrong
/// folder (the whole home folder, say), not a shell config.
const SHELL_SYNC_MAX_FILES: usize = 5000;
/// Larger files aren't read for Windows line endings or a private key.
const SHELL_SYNC_READ_MAX: u64 = 1024 * 1024;

// What a push never reads, sends or writes into, wherever it is: a git
// checkout's history, and where keys, tokens, credentials and command history
// live. Names are compared without case. A folder pair skips them; a pair that
// is one, or would write into one on the server, is refused. Each shows in the
// preview with why.

/// Folders, by name.
const SHELL_SYNC_PRIVATE_DIRS: &[&str] = &[
    ".ssh", ".gnupg", ".password-store", ".pki", ".aws", ".azure", ".kube", ".docker",
];
/// Folders that hold secrets below a particular parent: `parent/name`.
const SHELL_SYNC_PRIVATE_SUBDIRS: &[(&str, &str)] = &[
    (".config", "gcloud"), (".config", "gh"), (".config", "hub"), (".config", "rclone"),
    ("share", "keyrings"),
];
/// Credential and token files, by name (`.env.*` as well).
const SHELL_SYNC_CREDENTIAL_FILES: &[&str] = &[
    ".netrc", "_netrc", ".git-credentials", ".npmrc", ".pypirc", ".pgpass", ".my.cnf",
    ".env", ".xauthority", ".iceauthority",
];
/// Key files, by extension (and `id_*` without `.pub`).
const SHELL_SYNC_KEY_EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "ppk", "kdbx", "jks", "keystore", "gpg",
];
/// Command history, by name.
const SHELL_SYNC_HISTORY_FILES: &[&str] = &[
    ".bash_history", ".zsh_history", ".sh_history", ".history", "fish_history",
    ".python_history", ".node_repl_history", ".mysql_history", ".psql_history",
    ".sqlite_history", ".lesshst", ".viminfo",
];

#[derive(Debug, Clone, Serialize)]
pub struct ShellSyncEntry {
    /// The local file.
    pub local: String,
    /// Where it goes on the server, as `~/…`.
    pub remote: String,
    pub size: u64,
    /// What a push does with it: "new", "update", or "server-newer" (the copy
    /// on the server changed after this one; it's replaced all the same,
    /// after its backup). Or what it leaves alone: "skip-private" (see
    /// `reason`; for a folder, all of it), "skip-link" (a link on the server),
    /// "skip-folder" (a folder where the file would go), "skip-other"
    /// (anything else that isn't a plain file).
    pub action: String,
    /// Why "skip-private": "git history", "keys or credentials", "command
    /// history" or "contains a private key".
    pub reason: Option<String>,
    /// A text file with Windows line endings, which a shell on the server
    /// reads as part of each command.
    pub crlf: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShellSyncReport {
    /// The home folder on the server that `~` stands for.
    pub home: String,
    pub entries: Vec<ShellSyncEntry>,
    /// What a push sends.
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShellSyncFailure {
    /// As `~/…`.
    pub remote: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShellSyncPushReport {
    pub pushed: usize,
    pub bytes: u64,
    pub failed: Vec<ShellSyncFailure>,
    /// Where the files it replaced went, as `~/…`, when it replaced any.
    pub backup: Option<String>,
}

/// A file found by a scan, with what a push needs.
struct ShellSyncItem {
    local: PathBuf,
    /// The full path on the server.
    remote: String,
    /// The same, below the home folder.
    rel: String,
    /// What's there now (not following a link), if anything.
    existing: Option<FileAttributes>,
    entry: ShellSyncEntry,
}

/// The remote side of a pair, relative to the home folder on the server:
/// `.zshrc`, `~/.zshrc` and `~/.config/fish` all work, and `~` or nothing is
/// the home folder itself. A path from `/` is refused rather than quietly put
/// under the home folder, and so is `..`, which would climb out of it. A
/// backslash counts as a `/`.
pub fn shell_sync_remote_rel(typed: &str) -> Result<String, String> {
    let t = typed.trim().replace('\\', "/");
    let rest = if t == "~" { "" } else { t.strip_prefix("~/").unwrap_or(&t) };
    if rest.starts_with('/') {
        return Err("give the place on the server relative to its home folder, like .zshrc or ~/.zshrc".into());
    }
    if rest.starts_with('~') {
        return Err("~user isn't supported: give the place relative to the home folder".into());
    }
    let mut parts = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err("`..` isn't allowed: everything stays inside the home folder".into()),
            s => parts.push(s),
        }
    }
    Ok(parts.join("/"))
}

/// `rel` below `base` on the server.
fn shell_sync_join(base: &str, rel: &str) -> String {
    let base = base.trim_end_matches('/');
    if rel.is_empty() {
        if base.is_empty() { "/".into() } else { base.into() }
    } else {
        format!("{}/{}", base, rel)
    }
}

/// `rel` as the user reads it: `~/…`.
fn shell_sync_display(rel: &str) -> String {
    if rel.is_empty() { "~".into() } else { format!("~/{}", rel) }
}

fn shell_sync_pushes(action: &str) -> bool {
    matches!(action, "new" | "update" | "server-newer")
}

/// Why a push leaves this path alone, by its names: a local path in full, or
/// a place below the home folder on the server.
fn shell_sync_private(segments: &[String]) -> Option<&'static str> {
    let segs: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    for (i, s) in segs.iter().enumerate() {
        if s == ".git" {
            return Some("git history");
        }
        if SHELL_SYNC_PRIVATE_DIRS.contains(&s.as_str())
            || (i > 0 && SHELL_SYNC_PRIVATE_SUBDIRS.iter().any(|(p, n)| segs[i - 1] == *p && s == n))
        {
            return Some("keys or credentials");
        }
    }
    let name = segs.last()?;
    if SHELL_SYNC_HISTORY_FILES.contains(&name.as_str()) {
        return Some("command history");
    }
    let key_ext = name.rsplit_once('.').is_some_and(|(_, ext)| SHELL_SYNC_KEY_EXTENSIONS.contains(&ext));
    if SHELL_SYNC_CREDENTIAL_FILES.contains(&name.as_str())
        || name.starts_with(".env.")
        || (name.starts_with("id_") && !name.ends_with(".pub"))
        || key_ext
    {
        return Some("keys or credentials");
    }
    None
}

/// `shell_sync_private` for a local path.
fn shell_sync_private_path(path: &Path) -> Option<&'static str> {
    let segs: Vec<String> = path.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    shell_sync_private(&segs)
}

/// `shell_sync_private` for a place below the home folder on the server; the
/// backup folder is off limits there too.
fn shell_sync_private_rel(rel: &str) -> Option<&'static str> {
    let segs: Vec<String> = rel.split('/').filter(|s| !s.is_empty()).map(String::from).collect();
    if segs.first().is_some_and(|s| s.eq_ignore_ascii_case(".submarine-trash")) {
        return Some("backups");
    }
    shell_sync_private(&segs)
}

/// What a walk of a pair's local folder finds.
enum ShellSyncFound {
    /// A file, with its path below the folder (`a/b`).
    File(PathBuf, String),
    /// A file or folder a push leaves alone, and why. A folder isn't walked.
    Private(PathBuf, String, &'static str),
}

/// Every file below a local folder. Links, sockets and the like are left out,
/// as in a mirror.
fn shell_sync_local_files(root: &Path, dir: &Path, out: &mut Vec<ShellSyncFound>, files: &mut usize) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {}", crate::display_path(dir), e))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("{}: {}", crate::display_path(dir), e))?;
        // file_type() doesn't follow a link, so a linked folder isn't walked.
        let ft = entry.file_type().map_err(|e| format!("{}: {}", crate::display_path(&entry.path()), e))?;
        if !ft.is_dir() && !ft.is_file() {
            continue;
        }
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        if let Some(why) = shell_sync_private_path(&path) {
            out.push(ShellSyncFound::Private(path, rel, why));
        } else if ft.is_dir() {
            shell_sync_local_files(root, &path, out, files)?;
        } else {
            out.push(ShellSyncFound::File(path, rel));
            *files += 1;
            if *files > SHELL_SYNC_MAX_FILES {
                return Err(format!(
                    "More than {} files in {}: pick the folders to push more narrowly",
                    SHELL_SYNC_MAX_FILES,
                    crate::display_path(root)
                ));
            }
        }
    }
    Ok(())
}

/// What a file's content says: Windows line endings (in a text file, one
/// without NUL bytes, so that a binary file in a theme folder doesn't count),
/// and a private key anywhere in it.
async fn shell_sync_inspect(path: &Path, size: u64) -> (bool, bool) {
    if size > SHELL_SYNC_READ_MAX {
        return (false, false);
    }
    let Ok(bytes) = tokio::fs::read(path).await else {
        return (false, false);
    };
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    let crlf = !bytes.contains(&0) && has(b"\r\n");
    let private_key = has(b"PRIVATE KEY-----") || bytes.starts_with(b"PuTTY-User-Key-File-");
    (crlf, private_key)
}

/// The permissions a new file gets: the local file's, where there are any
/// to copy.
#[cfg(unix)]
fn shell_sync_local_mode(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn shell_sync_local_mode(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

/// What a push of these pairs would do, file by file, without changing
/// anything. The home folder is the SFTP server's own starting folder, not
/// something the caller says. A file that two pairs would push is listed
/// once, for the first of them.
async fn shell_sync_scan(sftp: &SftpSession, targets: &[ShellSyncTarget]) -> Result<(String, Vec<ShellSyncItem>), String> {
    let home = sftp.canonicalize(".").await
        .map_err(|e| format!("Couldn't find the home folder on the server: {}", e))?;
    let mut items: Vec<ShellSyncItem> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    let below = |base: &str, sub: &str| if base.is_empty() { sub.to_string() } else { format!("{}/{}", base, sub) };
    // Left alone: listed, never read or sent.
    let private = |local: &Path, rel: &str, why: &str| ShellSyncItem {
        entry: ShellSyncEntry {
            local: crate::display_path(local),
            remote: shell_sync_display(rel),
            size: 0,
            action: "skip-private".into(),
            reason: Some(why.into()),
            crlf: false,
        },
        local: local.to_path_buf(),
        remote: shell_sync_join(&home, rel),
        rel: rel.to_string(),
        existing: None,
    };
    for t in targets {
        if let Some(why) = shell_sync_private_path(&t.local).or_else(|| shell_sync_private_rel(&t.rel)) {
            items.push(private(&t.local, &t.rel, why));
            continue;
        }
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        if t.local.is_dir() {
            let root = t.local.clone();
            let found = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                shell_sync_local_files(&root, &root, &mut out, &mut 0).map(|_| out)
            })
            .await
            .map_err(|e| format!("local walk: {}", e))??;
            for f in found {
                match f {
                    ShellSyncFound::File(path, sub) => files.push((path, below(&t.rel, &sub))),
                    ShellSyncFound::Private(path, sub, why) => items.push(private(&path, &below(&t.rel, &sub), why)),
                }
            }
        } else {
            files.push((t.local.clone(), t.rel.clone()));
        }
        for (local, rel) in files {
            if !taken.insert(rel.clone()) {
                continue;
            }
            if taken.len() > SHELL_SYNC_MAX_FILES {
                return Err(format!("More than {} files: pick the folders to push more narrowly", SHELL_SYNC_MAX_FILES));
            }
            if let Some(why) = shell_sync_private_rel(&rel) {
                items.push(private(&local, &rel, why));
                continue;
            }
            let meta = tokio::fs::metadata(&local).await
                .map_err(|e| format!("{}: {}", crate::display_path(&local), e))?;
            let (crlf, private_key) = shell_sync_inspect(&local, meta.len()).await;
            if private_key {
                items.push(private(&local, &rel, "contains a private key"));
                continue;
            }
            let remote = shell_sync_join(&home, &rel);
            let existing = sftp.symlink_metadata(&remote).await.ok();
            let action = match &existing {
                None => "new",
                Some(a) if a.is_symlink() => "skip-link",
                Some(a) if a.is_dir() => "skip-folder",
                Some(a) if a.permissions.is_some() && !a.is_regular() => "skip-other",
                Some(a) => match compare_files(sftp, &local, &remote, &meta, a, Tidy::default()).await.map_err(|e| e.why)? {
                    CompareResult::Identical => continue,
                    CompareResult::LocalNewer => "update",
                    CompareResult::RemoteNewer => "server-newer",
                },
            };
            items.push(ShellSyncItem {
                entry: ShellSyncEntry {
                    local: crate::display_path(&local),
                    remote: shell_sync_display(&rel),
                    size: meta.len(),
                    action: action.into(),
                    reason: None,
                    crlf: crlf && shell_sync_pushes(action),
                },
                local,
                remote,
                rel,
                existing,
            });
        }
    }
    Ok((home, items))
}

/// Push one file. It's written next to its place with the permissions it's
/// going to have (the replaced copy's, or the local file's for a new one), so
/// its content is never readable by more people than it will be. A file that
/// is there is moved to `backup_root` before the new one is renamed in, and
/// moved back if that fails. `kept_backup` is set when a copy stays in the
/// backup folder: replaced, or not moved back.
async fn shell_sync_put(sftp: &SftpSession, item: &ShellSyncItem, backup_root: &str, kept_backup: &mut bool) -> Result<(), String> {
    if let Some(parent) = Path::new(&item.remote).parent() {
        let pstr = parent.to_string_lossy().replace('\\', "/");
        if !pstr.is_empty() && pstr != "/" {
            sftp_mkdir_p(sftp, &pstr).await?;
        }
    }
    let mode = match &item.existing {
        Some(a) => a.permissions.map(|p| p & 0o7777),
        None => {
            let meta = tokio::fs::metadata(&item.local).await
                .map_err(|e| format!("{}: {}", crate::display_path(&item.local), e))?;
            shell_sync_local_mode(&meta)
        }
    };
    let tmp = format!("{}.submarine-tmp", item.remote);
    let attrs = FileAttributes { permissions: mode, ..FileAttributes::empty() };
    sftp_stream_file(sftp, &item.local, &tmp, attrs).await?;
    // Creating it went through the server's umask: set the exact mode.
    if let Some(m) = mode {
        let attrs = FileAttributes { permissions: Some(m), ..FileAttributes::empty() };
        if let Err(e) = sftp.set_metadata(tmp.as_str(), attrs).await {
            let _ = sftp.remove_file(tmp.as_str()).await;
            return Err(format!("couldn't give it the permissions {:o}: {}", m, sftp_reason(&e)));
        }
    }
    if item.existing.is_none() {
        // Refused if something turned up there since the scan, which is then
        // left as it is.
        if let Err(e) = sftp.rename(tmp.as_str(), item.remote.as_str()).await {
            let _ = sftp.remove_file(tmp.as_str()).await;
            return Err(sftp_reason(&e));
        }
        return Ok(());
    }
    let backup = shell_sync_join(backup_root, &item.rel);
    if let Some(parent) = Path::new(&backup).parent() {
        let pstr = parent.to_string_lossy().replace('\\', "/");
        if let Err(e) = sftp_mkdir_p(sftp, &pstr).await {
            let _ = sftp.remove_file(tmp.as_str()).await;
            return Err(format!("couldn't make the backup folder: {}", e));
        }
    }
    if let Err(e) = sftp.rename(item.remote.as_str(), backup.as_str()).await {
        let _ = sftp.remove_file(tmp.as_str()).await;
        return Err(format!("couldn't move the old copy aside: {}", sftp_reason(&e)));
    }
    if let Err(e) = sftp.rename(tmp.as_str(), item.remote.as_str()).await {
        let restored = sftp.rename(backup.as_str(), item.remote.as_str()).await.is_ok();
        let _ = sftp.remove_file(tmp.as_str()).await;
        if restored {
            return Err(sftp_reason(&e));
        }
        *kept_backup = true;
        return Err(format!("{}; the old copy is in the backup folder", sftp_reason(&e)));
    }
    *kept_backup = true;
    Ok(())
}

/// Preview-only: what `shell_sync_push` would do, with nothing transferred.
pub async fn shell_sync_preview(
    handle: Arc<RwLock<russh::client::Handle<ClientHandler>>>,
    targets: Vec<ShellSyncTarget>,
) -> Result<ShellSyncReport, String> {
    let (sftp, _) = open_sftp(&handle).await?;
    let (home, items) = shell_sync_scan(&sftp, &targets).await?;
    let total_bytes = items.iter()
        .filter(|i| shell_sync_pushes(&i.entry.action))
        .map(|i| i.entry.size)
        .sum();
    Ok(ShellSyncReport { home, entries: items.into_iter().map(|i| i.entry).collect(), total_bytes })
}

/// Scans again, then pushes every file that needs it. A file that fails is
/// reported and the rest still go.
pub async fn shell_sync_push(
    handle: Arc<RwLock<russh::client::Handle<ClientHandler>>>,
    targets: Vec<ShellSyncTarget>,
) -> Result<ShellSyncPushReport, String> {
    use chrono::{Datelike, Timelike};
    let (sftp, _) = open_sftp(&handle).await?;
    let (home, items) = shell_sync_scan(&sftp, &targets).await?;
    let now = chrono::Local::now();
    let backup_rel = format!(
        ".submarine-trash/shell-{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(), now.month(), now.day(), now.hour(), now.minute(), now.second()
    );
    let backup_root = shell_sync_join(&home, &backup_rel);
    let mut report = ShellSyncPushReport { pushed: 0, bytes: 0, failed: Vec::new(), backup: None };
    let mut kept_backup = false;
    for item in items.iter().filter(|i| shell_sync_pushes(&i.entry.action)) {
        match shell_sync_put(&sftp, item, &backup_root, &mut kept_backup).await {
            Ok(()) => {
                report.pushed += 1;
                report.bytes += item.entry.size;
            }
            Err(error) => report.failed.push(ShellSyncFailure { remote: item.entry.remote.clone(), error }),
        }
    }
    if kept_backup {
        report.backup = Some(shell_sync_display(&backup_rel));
    }
    Ok(report)
}


/// Recursive walk over the LOCAL tree. For each file we ask compare_files
/// whether the remote copy is missing / equal / newer / older, then pick a
/// direction using the mirror's `conflict_resolution` setting. Every
/// visited rel path goes into `seen` so remote_only can identify which
/// remote files weren't covered here and need a download-new entry.
/// `scanned` increments once per file visited (for progress UI). Files the
/// filter doesn't take are left out, and folders it skips with all in them.
///
/// An explicit stack, as in walk_remote: a recursive `async fn` polls one more
/// frame per level, and a deep enough tree overflows the worker's stack. The
/// tree is the user's own, so nothing here caps its size.
async fn walk_local(
    root: &Path,
    dir: &Path,
    remote_root: &str,
    filter: &Filter,
    sftp: &SftpSession,
    conflict_mode: &str,
    tree: &mut RemoteTree,
    out: &mut Vec<DryRunEntry>,
    total: &mut u64,
    seen: &mut HashSet<String>,
    scanned: &mut u32,
    dirs: &mut Vec<String>,
    tidy: Tidy,
) -> Result<(), String> {
    // With each folder, whether the walk of the server saw into it.
    let mut stack = vec![(dir.to_path_buf(), tree.hides(""))];
    // Where this device's file goes up in any case, the upload can ask again.
    let local_wins = !matches!(conflict_mode, "remote" | "newer");
    // How many files in a row the server gave no answer about. After a few it
    // counts as gone: each question can take ten seconds to fail.
    let mut unheard = 0;
    const UNHEARD_AT_MOST: u32 = 5;
    // Only asked for when a link takes it.
    let server_root = tokio::sync::OnceCell::new();
    while let Some((dir, hidden)) = stack.pop() {
        let mut rd = tokio::fs::read_dir(&dir).await.map_err(|e| format!("read_dir {:?}: {}", dir, e))?;
        while let Some(entry) = rd.next_entry().await.map_err(|e| format!("dir iter: {}", e))? {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if tidy.here && rel.ends_with(MIRROR_TEMP) {
                let _ = tokio::fs::remove_file(&path).await;
                continue;
            }
            // Before the filter: a file it leaves out here would still take
            // a download of the server's name in another case.
            if tree.case.meets_local(&rel) { continue; }
            // What a skip names as a file it names as a folder too, so this
            // goes before the look at what it is.
            if filter.skips(&rel, false) { continue; }
            let meta = match entry.metadata().await { Ok(m) => m, Err(_) => continue };
            if meta.is_dir() {
                // A folder pattern names it with its "/" (`node_modules/`).
                if filter.skips(&rel, true) { continue; }
                let hidden = hidden || tree.hides(&rel);
                dirs.push(rel);
                stack.push((path, hidden));
                continue;
            }
            if !meta.is_file() {
                // A link or a junction (or a socket, a pipe): not followed.
                tree.links_here.add(&rel);
                continue;
            }
            if !filter.keeps(&rel, false) { continue; }
            *scanned = scanned.saturating_add(1);
            let remote_path = match local_to_remote(&path, root, remote_root) {
                Some(r) => r, None => continue,
            };
            seen.insert(rel.clone());
            let size = meta.len();
            let is_link = tree.links.contains(&rel);
            let stands_in = if is_link { stands_for_a_link(sftp, &path, &remote_path).await } else { Ok(false) };
            if stands_in == Ok(true) {
                // Neither takes the other's place.
                tree.kept_links.insert(rel);
                continue;
            }
            // The listing answers for most files, in no time. The server is
            // asked about those it can't speak for.
            let answer = match tree.found.get(&rel) {
                Some(attr) if RemoteTree::describes_a_file(attr) && !tree.coarse_times => Ok(Some(attr.clone())),
                None if !hidden && !tree.hides(&rel) => Ok(None),
                _ => match sftp.metadata(&remote_path).await {
                    Ok(attr) => Ok(Some(attr)),
                    Err(e) if is_no_such_file(&e) => Ok(None),
                    // It won't say, or didn't: that isn't "not there".
                    Err(e) => Err(Uncompared { why: sftp_reason(&e), unheard: no_answer(&e) }),
                },
            };
            let compared = match (stands_in, answer) {
                (Err(why), _) => Err(Uncompared { why, unheard: true }),
                (_, Err(e)) => Err(e),
                (_, Ok(None)) => Ok(None),
                (_, Ok(Some(attr))) => {
                    // The file a link leads to may be mirrored itself, and have its
                    // time from the copy of that one. Given this one's, the two would
                    // change it in turn, and be read from end to end at every start.
                    let of_another = is_link && tidy.there && by_size_and_time(&meta, &attr).is_none() && {
                        let server_root = server_root.get_or_init(|| ServerRoot::of(sftp, remote_root)).await;
                        leads_to_a_mirrored_file(sftp, server_root, root, tree, &remote_path).await
                    };
                    let tidy = if of_another { Tidy::default() } else { tidy };
                    compare_files(sftp, &path, &remote_path, &meta, &attr, tidy).await.map(Some)
                }
            };
            unheard = if matches!(&compared, Err(e) if e.unheard) { unheard + 1 } else { 0 };
            let action = match compared {
                // Missing on the other side is never a conflict — copy across.
                Ok(None) => "upload-new",
                Ok(Some(CompareResult::Identical)) => continue,
                // Same-content cases that *do* differ — pick a side per mode.
                Ok(Some(_)) if local_wins => "upload-modified",
                Ok(Some(CompareResult::LocalNewer)) if conflict_mode == "newer" => "upload-modified",
                Ok(Some(_)) => "download-modified",
                Err(e) if unheard >= UNHEARD_AT_MOST => {
                    return Err(format!("{UNHEARD_AT_MOST} files in a row couldn't be compared with the server's. The last one, {rel}: {}", e.why));
                }
                Err(_) if local_wins => "upload-modified",
                // Either one may be the newer: both stay.
                Err(e) => {
                    tree.unanswered.push((rel, e.why));
                    continue;
                }
            };
            // Asked of the file itself, as the download does: on Windows a
            // folder's listing can be behind, and every one would look edited.
            let here = if action == "download-modified" { tokio::fs::metadata(&path).await.ok().map(|now| stamp_of(&now)) } else { None };
            out.push(DryRunEntry { path: rel, size, action: action.into(), here });
            *total = total.saturating_add(size);
        }
    }
    Ok(())
}

/// Caps on the walk of a remote tree, against a broken or hostile server: a
/// tree without end is refused rather than held in memory. Its depth goes by
/// the folder download's cap. What the walk keeps is paths, so they have a cap
/// of their own: in a deep folder each file costs far more than its name.
const WALK_MAX_ENTRIES: usize = 1_000_000;
const WALK_MAX_PATH_BYTES: usize = 256 * 1024 * 1024;

/// Why the remote walk can't go on, if it can't.
fn walk_refused(depth: usize, entries: usize, path_bytes: usize) -> Option<String> {
    if depth > crate::DOWNLOAD_DIR_MAX_DEPTH {
        Some(format!("the server's folders nest deeper than {} levels", crate::DOWNLOAD_DIR_MAX_DEPTH))
    } else if entries > WALK_MAX_ENTRIES || path_bytes > WALK_MAX_PATH_BYTES {
        Some(format!("the server's folder has more than {} entries", WALK_MAX_ENTRIES))
    } else {
        None
    }
}

/// What the server has under a mirror's root, from walk_remote. A folder's
/// listing already holds the size and time of each file in it, so walk_local
/// looks files up here: asking the server about each, one after the other, took
/// a round trip per file before anything moved (5,000 files at 100 ms: 8
/// minutes), for the preview as well.
#[derive(Default)]
struct RemoteTree {
    /// Everything found, by its path below the root, as its folder listed it.
    found: BTreeMap<String, FileAttributes>,
    /// The listings' times are to the minute (an FTP server's LIST): a file
    /// both sides have is asked about before it is compared.
    coarse_times: bool,
    /// How many folders the walk looks into at a time.
    folders_at_once: usize,
    /// What may be there though the walk didn't look: a folder that wouldn't
    /// list (the root as ""), and the trash, which it leaves out.
    unread: HashSet<String>,
    /// The folders that wouldn't list, other than for not being there, with
    /// the server's reason. What is in them isn't copied, which a run says.
    unlisted: Vec<(String, String)>,
    /// The server has no folder at the root.
    no_root: bool,
    /// Names that would land on one file here.
    case: CaseClashes,
    /// What the filter takes under a name this device can't store (`a:b` on
    /// Windows). Left out, and told where the mirror writes here.
    unstorable: Vec<String>,
    links_here: LinksHere,
    /// The links on the server, wherever they lead. One that leads to a file is
    /// in `found` too, with that file's size and time.
    links: HashSet<String>,
    /// Those a file here only stands for (`stands_for_a_link`).
    kept_links: BTreeSet<String>,
    /// The files here that couldn't be compared with the server's, and why.
    unanswered: Vec<(String, String)>,
    /// The files here that are an older copy of what another one is on the
    /// server too, with that one (`without_older_copies`).
    older: Vec<(String, String)>,
}

/// The links (and junctions) a mirror has come across on this device, by their
/// path below its top folder. It doesn't follow them, and leaves alone what is
/// at or below one, on both sides: a download there would go through the link,
/// over files the mirror never looked at, and a link that is deleted doesn't
/// mean the server's folder of that name should be.
#[derive(Default)]
struct LinksHere {
    /// The mirror's folder takes names that differ only in case for one. What a
    /// link is in may be spelled another way by the time the link goes.
    folds: bool,
    /// Each by the name that folder knows it by (`key`), as it is spelled.
    at: HashMap<String, String>,
}

impl LinksHere {
    fn new(folds: bool) -> LinksHere {
        LinksHere { folds, at: HashMap::new() }
    }

    fn key(&self, rel: &str) -> String {
        if self.folds { fold_case(rel) } else { rel.to_string() }
    }

    fn add(&mut self, rel: &str) {
        self.at.insert(self.key(rel), rel.to_string());
    }

    /// Whether `rel` is one of them, or below one.
    fn cover(&self, rel: &str) -> bool {
        !self.at.is_empty() && path_to(&self.key(rel)).any(|path| self.at.contains_key(path))
    }

    /// Whether the watcher leaves the change at `rel` alone. What it is now is
    /// looked at: a link that came after the scan counts, and a file or folder
    /// that took a link's place is the mirror's again.
    async fn leave_alone(&mut self, local_root: &Path, rel: &str) -> bool {
        let here = |path: &str| local_root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
        for path in path_to(rel) {
            if tokio::fs::symlink_metadata(here(path)).await.is_ok_and(|m| m.file_type().is_symlink()) {
                self.add(path);
                return true;
            }
        }
        if !self.cover(rel) {
            return false;
        }
        if tokio::fs::symlink_metadata(here(rel)).await.is_ok() {
            let key = self.key(rel);
            for path in path_to(&key) {
                self.at.remove(path);
            }
            return false;
        }
        // The link went, or what was behind it.
        true
    }
}

/// Names that differ only in letter case, for a local folder that takes them
/// for one name (as Windows and macOS do): the server's `A.txt` and `a.txt`
/// would be copied onto one file here, and the next scan would find that file
/// changed and copy it over the server's `A.txt`. A local `readme.md` and the
/// server's `README.md` meet the same way. So where the mirror writes here,
/// such names are left alone, with all that is below them, and the mirror
/// says which.
#[derive(Default)]
struct CaseClashes {
    /// The mirror writes here, into a folder that doesn't tell case apart.
    on: bool,
    /// The server's paths by their folded form, as walk_remote found them.
    remote: HashMap<String, String>,
    /// The folded paths where names clash.
    at: HashSet<String>,
    /// Those names, as each side spells them.
    names: BTreeSet<String>,
}

/// A path as a folder that doesn't tell case apart reads it.
fn fold_case(rel: &str) -> String {
    rel.to_lowercase()
}

impl CaseClashes {
    /// The clashes among the server's names, when `on`.
    fn of_server(on: bool, found: &BTreeMap<String, FileAttributes>) -> CaseClashes {
        let mut clashes = CaseClashes { on, ..CaseClashes::default() };
        if !on {
            return clashes;
        }
        for rel in found.keys() {
            let key = fold_case(rel);
            match clashes.remote.get(&key) {
                Some(other) if other != rel => {
                    let other = other.clone();
                    clashes.add(key, [other, rel.clone()]);
                }
                Some(_) => {}
                None => {
                    clashes.remote.insert(key, rel.clone());
                }
            }
        }
        clashes
    }

    fn add(&mut self, key: String, names: [String; 2]) {
        self.at.insert(key);
        self.names.extend(names);
    }

    /// Whether `rel`, as either side spells it, is at or below a clash.
    fn hits(&self, rel: &str) -> bool {
        if self.at.is_empty() {
            return false;
        }
        let key = fold_case(rel);
        let hit = key.match_indices('/').map(|(i, _)| &key[..i]).chain([key.as_str()]).any(|k| self.at.contains(k));
        hit
    }

    /// Whether a local entry is left alone: it is at or below a clash, or the
    /// server spells its name in another case (then the server's is left too).
    fn meets_local(&mut self, rel: &str) -> bool {
        if !self.on {
            return false;
        }
        if self.hits(rel) {
            return true;
        }
        let key = fold_case(rel);
        match self.remote.get(&key) {
            Some(theirs) if theirs != rel => {
                let theirs = theirs.clone();
                self.add(key, [theirs, rel.to_string()]);
                true
            }
            _ => false,
        }
    }

    /// The clashing names to tell about: what is below one goes with it.
    fn shown(&self) -> Vec<String> {
        self.names
            .iter()
            .filter(|name| {
                let key = fold_case(name);
                !key.match_indices('/').any(|(i, _)| self.at.contains(&key[..i]))
            })
            .cloned()
            .collect()
    }
}

/// Whether a local folder takes names that differ only in letter case for one
/// name: Windows and macOS as they come, a phone's shared storage, a FAT
/// drive. Asked by the folder's own name with its letters in the other case;
/// a name with no letters to turn leaves it to the system's usual answer.
pub(crate) fn folds_case(root: &Path) -> bool {
    let usual = cfg!(any(windows, target_os = "macos", target_os = "ios", target_os = "android"));
    let (Some(parent), Some(name)) = (root.parent(), root.file_name().and_then(|n| n.to_str())) else {
        return usual;
    };
    let turned: String = name
        .chars()
        .map(|c| if c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() })
        .collect();
    if turned == name {
        return usual;
    }
    match (std::fs::metadata(root), std::fs::metadata(parent.join(&turned))) {
        (Ok(this), Ok(that)) => same_entry(&this, &that),
        (Ok(_), Err(_)) => false,
        _ => usual,
    }
}

#[cfg(unix)]
fn same_entry(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// Two folders whose names differ only in case, side by side, need a folder
/// with case told apart switched on: too rare on Windows to ask about.
#[cfg(not(unix))]
fn same_entry(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    true
}

impl RemoteTree {
    /// Whether a listing's entry says all compare_files needs. READDIR
    /// describes a link and not what it leads to, and a server may leave out
    /// what it likes.
    fn describes_a_file(attr: &FileAttributes) -> bool {
        attr.file_type().is_file() && attr.size.is_some() && attr.mtime.is_some()
    }

    /// Whether what is at or below `rel` may be there though `found` doesn't
    /// have it: a link may lead to a folder, and an entry with no type may be
    /// one. A file has nothing below it.
    fn hides(&self, rel: &str) -> bool {
        self.unread.contains(rel)
            || self.found.get(rel).is_some_and(|attr| !matches!(attr.file_type(), FileType::Dir | FileType::File))
    }

    /// Whether the walk could see `rel`: not finding it means that nothing is
    /// there.
    fn saw(&self, rel: &str) -> bool {
        !self.hides("") && !path_to(rel).any(|path| self.hides(path))
    }

    /// Whether an upload of the scan goes where the server has no file. A link
    /// that leads nowhere is replaced as well, and nobody asks again where it
    /// leads: by its turn the file it was made for may have come up in this run,
    /// and an older copy would be written over that one.
    fn is_new(&self, upload: &DryRunEntry) -> bool {
        upload.action == "upload-new" && (self.saw(&upload.path) || self.links.contains(&upload.path))
    }

    /// The links on this device the server has something at or below.
    fn links_in_the_way(&self) -> Vec<String> {
        let has = |link: &str| {
            let below = format!("{link}/");
            self.found.contains_key(link) || self.found.range(below.clone()..).next().is_some_and(|(path, _)| path.starts_with(&below))
        };
        let mut links: Vec<String> = self.links_here.at.values().filter(|link| has(link)).cloned().collect();
        links.sort();
        links
    }

    /// What stays on the server though the mirror would take it.
    fn left_there(&self) -> Vec<String> {
        let mut left = self.unstorable.clone();
        left.extend(self.links_in_the_way());
        left.sort();
        left
    }
}

fn path_in(remote_dir: &str, name: &str) -> String {
    format!("{}/{}", remote_dir.trim_end_matches('/'), name)
}

/// What is in a server's folder, and what the links in it lead to, by their place
/// in the list. What the listing leaves open is asked at once, side by side: one
/// after the other, each took a round trip.
async fn look_into(
    sftp: &SftpSession,
    remote_dir: &str,
    prefix: &str,
    filter: &Filter,
    tidy: Tidy,
) -> Result<(Vec<(String, FileAttributes)>, HashMap<usize, FileAttributes>), SftpError> {
    let read = crate::sftp_listing::read_dir(sftp, remote_dir).await?;
    let mut items: Vec<(String, FileAttributes)> = read.map(|entry| (entry.file_name(), entry.metadata())).collect();
    // Not about what walk_remote leaves out anyway.
    let matters = |name: &str| {
        let path = path_in(remote_dir, name);
        let rel = path.strip_prefix(prefix).unwrap_or(path.as_str());
        crate::is_safe_dir_entry_name(name)
            && !rel.starts_with(".submarine-trash")
            && !(tidy.there && rel.ends_with(MIRROR_TEMP))
            && !filter.skips(rel, false)
    };
    let untold: Vec<usize> = (0..items.len()).filter(|&i| items[i].1.permissions.is_none() && matters(&items[i].0)).collect();
    let paths = untold.iter().map(|&i| path_in(remote_dir, &items[i].0)).collect();
    for (i, answer) in untold.into_iter().zip(crate::sftp_listing::ask_each(sftp, paths, false).await) {
        if let Ok(attr) = answer {
            items[i].1 = attr;
        }
    }
    // A link whose name the filter wouldn't take as a file is no download
    // either way, so it isn't asked about at all.
    let wanted_link = |(name, attr): &(String, FileAttributes)| {
        attr.file_type() == FileType::Symlink && matters(name) && {
            let path = path_in(remote_dir, name);
            filter.keeps(path.strip_prefix(prefix).unwrap_or(path.as_str()), false)
        }
    };
    let links: Vec<usize> = (0..items.len()).filter(|&i| wanted_link(&items[i])).collect();
    let paths = links.iter().map(|&i| path_in(remote_dir, &items[i].0)).collect();
    let answers = crate::sftp_listing::ask_each(sftp, paths, true).await;
    let leads_to = links.into_iter().zip(answers).filter_map(|(i, answer)| Some((i, answer.ok()?))).collect();
    Ok((items, leads_to))
}

/// Walk over the remote tree via SFTP, into `tree`. It goes first, so that
/// walk_local can look files up in it.
///
/// A missing remote root is treated as "nothing to do" rather than an
/// error — the user may legitimately be mirroring into a fresh remote
/// path that the upload pass will create. We hard-skip `.submarine-trash`
/// so the soft-delete archive never gets dragged back into the local
/// tree. What the filter skips is left out (a folder with all in it), and
/// plain files it doesn't take. An entry listed without a type is asked about;
/// one the server won't tell the type of stays in, as it may be a folder with
/// files the filter takes (see `RemoteTree::hides`); remote_only leaves it
/// out. A link counts as the file it leads to, and as unread when it leads to
/// anything else.
///
/// No recursion: boxed, it moves the future to the heap but not the polling.
/// Every wake goes through one frame per level, so a server that lists one more
/// folder in every folder overflows the worker's stack, which kills the whole
/// app.
async fn walk_remote(
    sftp: &SftpSession,
    remote_root: &str,
    remote_dir: &str,
    filter: &Filter,
    tree: &mut RemoteTree,
    scanned: &mut u32,
    dirs: &mut HashSet<String>,
    tidy: Tidy,
) -> Result<(), String> {
    let trimmed_root = remote_root.trim_end_matches('/').to_string();
    let prefix = format!("{}/", trimmed_root);
    let mut entries = 0usize;
    let mut path_bytes = 0usize;
    let below = prefix.as_str();
    let look = |dir: String, depth| async move { (look_into(sftp, &dir, below, filter, tidy).await, dir, depth) };
    let mut walk = crate::sftp_listing::Walk::new(remote_dir, tree.folders_at_once, look);
    while let Some((seen, remote_dir, depth)) = walk.next().await {
        if let Some(why) = walk_refused(depth, entries, path_bytes) {
            return Err(why);
        }
        let (items, mut leads_to) = match seen {
            Ok(seen) => seen,
            // Too big or too slow, the user hears about. A folder that can't
            // be listed is left out, as one that isn't there. Unless the
            // server said just that, walk_local still asks about its files.
            Err(e @ SftpError::Limited(_)) => return Err(format!("{}: {}", remote_dir, e)),
            Err(e) => {
                let rel = remote_dir.strip_prefix(&prefix).unwrap_or("").to_string();
                if !is_no_such_file(&e) {
                    tree.unread.insert(rel.clone());
                    tree.unlisted.push((rel, sftp_reason(&e)));
                } else if rel.is_empty() {
                    tree.no_root = true;
                }
                continue;
            }
        };
        entries = entries.saturating_add(items.len());
        let path_of = |name: &str| path_in(&remote_dir, name);
        for (i, (name, mut attr)) in items.into_iter().enumerate() {
            // Skip any entry whose name isn't a single plain component. A hostile
            // SFTP server can return `../../x` or `..\x`; that rel path later feeds
            // local_root.join(...) in the transfer pool and would escape the mirror
            // root (zip-slip → arbitrary local write). See is_safe_dir_entry_name.
            // Ordinary names this device can't store are left out with them, and
            // kept to be told: a copy without them isn't a whole one.
            if !crate::is_safe_dir_entry_name(&name) {
                let is_dir = attr.file_type().is_dir();
                let rel = match remote_dir.strip_prefix(&prefix).unwrap_or("") {
                    "" => name.clone(),
                    dir => format!("{dir}/{name}"),
                };
                if name != "." && name != ".." && !filter.skips(&rel, is_dir) && (is_dir || filter.keeps(&rel, false)) {
                    path_bytes = path_bytes.saturating_add(rel.len());
                    tree.unstorable.push(rel);
                }
                continue;
            }
            let remote_path = path_of(&name);
            let rel = remote_path.strip_prefix(&prefix)
                .unwrap_or(remote_path.as_str())
                .to_string();
            if rel.starts_with(".submarine-trash") {
                tree.unread.insert(rel);
                continue;
            }
            if tidy.there && rel.ends_with(MIRROR_TEMP) {
                let _ = sftp.remove_file(remote_path.as_str()).await;
                continue;
            }
            if filter.skips(&rel, false) { continue; }
            if attr.file_type().is_file() && !filter.keeps(&rel, false) { continue; }
            path_bytes = path_bytes.saturating_add(rel.len());
            // A listing tells about a link, not about what it leads to, so the
            // server is asked. A link to a folder is no file to download: the
            // server would open the folder and every read of it fail, leaving
            // a part file behind, run after run. It is left where it is and
            // hides what is below it, as a folder that won't list does. The
            // file a link leads to is compared by its own size and time, not
            // by the link's, which differ from them and would send it again
            // every run.
            if attr.file_type() == FileType::Symlink {
                tree.links.insert(rel.clone());
                match leads_to.remove(&i) {
                    Some(to) if to.file_type() == FileType::File => attr = to,
                    // A folder, something special, a link to nothing, or one
                    // the server won't follow: left alone, not copied, and
                    // hiding what is below it in case it leads to a folder.
                    _ => {
                        tree.unread.insert(rel);
                        continue;
                    }
                }
            }
            let is_dir = attr.file_type().is_dir();
            tree.found.insert(rel.clone(), attr);

            if is_dir {
                if filter.skips(&rel, true) { continue; }
                dirs.insert(rel);
                path_bytes = path_bytes.saturating_add(remote_path.len());
                walk.add(remote_path, depth + 1);
                continue;
            }
            *scanned = scanned.saturating_add(1);
        }
    }
    tree.unlisted.sort();
    tree.unstorable.sort();
    Ok(())
}

/// The files only the server has: walk_local already decided the fate of the
/// others (`seen`), and what is left becomes a download-new entry, if the
/// filter takes it, no other name differs from it only in case, and no link
/// on this device stands in its place or above it.
fn remote_only(tree: &RemoteTree, filter: &Filter, seen: &HashSet<String>, out: &mut Vec<DryRunEntry>, total: &mut u64) {
    for (rel, attr) in &tree.found {
        if attr.file_type().is_dir() || seen.contains(rel) || !filter.keeps(rel, false) || tree.case.hits(rel) || tree.links_here.cover(rel) {
            continue;
        }
        let size = attr.size.unwrap_or(0);
        out.push(DryRunEntry { path: rel.clone(), size, action: "download-new".into(), here: None });
        *total = total.saturating_add(size);
    }
}

// ---------------------------------------------------------------------------
// Public entry — start_mirror
// ---------------------------------------------------------------------------

/// Starts a mirror: the first sync, then the watcher, or with `once` the
/// first sync alone (it ends as "done"). `spec.local` is the resolved folder
/// the mirror works in, `asked_local` the one it was asked for (its status
/// carries that one).
pub async fn start(
    app: AppHandle,
    session_id: String,
    files: Files,
    map: MirrorMap,
    spec: MirrorSpec,
    asked_local: String,
    once: bool,
) -> Result<String, String> {
    let id = next_mirror_id();
    let local_root = PathBuf::from(&spec.local);
    if !local_root.is_dir() {
        return Err(format!("local path not a directory: {}", spec.local));
    }
    // Here rather than in the worker: a pattern that won't do is told at once.
    Filter::new(&spec)?;
    if Direction::of(&spec)? == Direction::Download && !once {
        return Err("A mirror from the server to this device runs once: nothing tells it about changes on the server.".into());
    }
    // One worker per pair: two would race on the same files and temp names,
    // and Stop would stop only one of them.
    for m in map.lock().await.values() {
        let s = m.status.lock().await;
        if s.session_id == session_id && s.local == asked_local && s.remote == spec.remote {
            return Err("This mirror is already running. Stop it first.".into());
        }
    }

    let status = MirrorStatus {
        id: id.clone(),
        session_id: session_id.clone(),
        local: asked_local,
        remote: spec.remote.clone(),
        direction: spec.direction.clone(),
        state: "starting".into(),
        queue_depth: 0,
        uploaded: 0,
        downloaded: 0,
        deleted: 0,
        scanned: 0,
        transfer_total: 0,
        transfer_done: 0,
        failed: 0,
        case_skipped: 0,
        once,
        last_event_ms: now_ms(),
        error: None,
    };
    let status_arc = Arc::new(Mutex::new(status.clone()));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (abort_tx, abort_rx) = oneshot::channel::<()>();

    emit_update(&app, &status).await;
    emit_log(&app, &session_id, &id, "info", "start",
             Some(spec.local.clone()),
             Some(format!("Mirror starting → {}", spec.remote)));

    let app_t = app.clone();
    let session_t = session_id.clone();
    let status_t = Arc::clone(&status_arc);
    let map_t = Arc::clone(&map);
    let id_t = id.clone();
    let spec_t = spec.clone();
    let join = tauri::async_runtime::spawn(async move {
        let run = run_mirror(app_t.clone(), session_t.clone(), id_t.clone(), files,
                             spec_t, Arc::clone(&status_t), stop_rx, once);
        // A worker cut off by `stop` ends like one that stopped: the card and
        // the map entry go the same way. `Ok` alone: a sender dropped unused
        // is no signal.
        let res = tokio::select! {
            res = run => res,
            Ok(()) = abort_rx => Ok(()),
        };
        match res {
            Ok(()) => {
                // A run once that got to its end said so ("done").
                let done = status_t.lock().await.state == "done";
                if !done {
                    set_state(&app_t, &status_t, "stopped", None).await;
                    emit_log(&app_t, &session_t, &id_t, "info", "stopped", None, None);
                }
            }
            Err(e) => {
                emit_log(&app_t, &session_t, &id_t, "error", "fatal", None, Some(e.clone()));
                set_state(&app_t, &status_t, "error", Some(e)).await;
            }
        }
        map_t.lock().await.remove(&id_t);
    });

    map.lock().await.insert(id.clone(), ActiveMirror {
        status: Arc::clone(&status_arc),
        stop_tx: Mutex::new(Some(stop_tx)),
        abort_tx: Mutex::new(Some(abort_tx)),
        join: Mutex::new(Some(join)),
    });
    Ok(id)
}

/// How long a worker gets to stop by itself. It hears the signal at its next
/// step, and a step can be an upload to a server that stopped answering, while
/// Stop, Disconnect and Lock all wait here.
const STOP_WAIT: Duration = Duration::from_secs(2);

pub async fn stop(map: &MirrorMap, id: &str) -> Result<(), String> {
    stop_within(map, id, STOP_WAIT).await
}

async fn stop_within(map: &MirrorMap, id: &str, wait: Duration) -> Result<(), String> {
    // Snapshot the per-mirror handles under the outer map lock so we can
    // release the map and then await the stop / join without holding
    // multiple locks across the .await points.
    let (stop_tx, abort_tx, join) = {
        let guard = map.lock().await;
        let m = guard.get(id).ok_or_else(|| format!("no mirror {}", id))?;
        let stop_tx = m.stop_tx.lock().await.take();
        let abort_tx = m.abort_tx.lock().await.take();
        let join = m.join.lock().await.take();
        (stop_tx, abort_tx, join)
    };
    if let Some(tx) = stop_tx { let _ = tx.send(()); }
    if let Some(mut j) = join {
        if tokio::time::timeout(wait, &mut j).await.is_err() {
            if let Some(tx) = abort_tx { let _ = tx.send(()); }
            let _ = j.await;
        }
    }
    Ok(())
}

pub async fn list(map: &MirrorMap, session_id: Option<&str>) -> Vec<MirrorStatus> {
    let map = map.lock().await;
    let mut out = Vec::new();
    for m in map.values() {
        let s = m.status.lock().await;
        if let Some(sid) = session_id { if s.session_id != sid { continue; } }
        out.push(s.clone());
    }
    out
}

/// Every mirror, whatever its session, all at once: the profile closes
/// (teardown_profile), and a reload has no tab left to stop them.
pub async fn stop_all(map: &MirrorMap) {
    let ids: Vec<String> = map.lock().await.keys().cloned().collect();
    let mut stopping = tokio::task::JoinSet::new();
    for id in ids {
        let map = Arc::clone(map);
        stopping.spawn(async move {
            let _ = stop(&map, &id).await;
        });
    }
    while stopping.join_next().await.is_some() {}
}

pub async fn stop_all_for_session(map: &MirrorMap, session_id: &str) {
    let candidates: Vec<(String, Arc<Mutex<MirrorStatus>>)> = {
        let map = map.lock().await;
        map.iter().map(|(id, m)| (id.clone(), Arc::clone(&m.status))).collect()
    };
    let mut ids = Vec::new();
    for (id, s) in candidates {
        if s.lock().await.session_id == session_id { ids.push(id); }
    }
    for id in ids { let _ = stop(map, &id).await; }
}

// ---------------------------------------------------------------------------
// Worker: initial sync + watcher
// ---------------------------------------------------------------------------

/// `work` to its end, or `None` as soon as the stop signal comes.
async fn unless_stopped<T>(
    stop_rx: &mut oneshot::Receiver<()>,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = stop_rx => None,
        done = work => Some(done),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_mirror(
    app: AppHandle,
    session_id: String,
    mirror_id: String,
    files: Files,
    spec: MirrorSpec,
    status: Arc<Mutex<MirrorStatus>>,
    mut stop_rx: oneshot::Receiver<()>,
    once: bool,
) -> Result<(), String> {
    let local_root = PathBuf::from(&spec.local);
    let direction = Direction::of(&spec)?;
    let filter = Filter::new(&spec)?;
    // Shared so the parallel transfer pool can hold references concurrently.
    // SftpSession is internally async-safe — concurrent ops multiplex over
    // request IDs on the same channel.
    let (sftp, folders_at_once) = files.open().await?;
    let uploads = Arc::new(Uploads::default());
    let coarse_times = files.coarse_times();

    // --- Scan phase: walk both sides, decide what moves where -----------------
    // Separate from initial-sync state so a big tree doesn't look hung while
    // compare_files chews through SFTP metadata + hash compares.
    set_state(&app, &status, "scanning", None).await;
    emit_log(&app, &session_id, &mirror_id, "info", "scan-start",
             Some(spec.local.clone()), None);
    let mut work = Vec::new();
    let mut total = 0u64;
    let mut seen = HashSet::new();
    let mut scanned = 0u32;
    let mut local_dirs = Vec::new();
    let mut remote_dirs = HashSet::new();
    // The files here as the first sync finds them: it can take hours, and the
    // watcher only starts after it (see `changed_since`).
    let mut known = HashMap::new();
    if !once {
        match unless_stopped(&mut stop_rx, local_files(&local_root, &filter)).await {
            Some(files) => known = files,
            None => return Ok(()),
        }
    }
    let folds = folds_case(&local_root);
    let mut tree = RemoteTree { coarse_times, folders_at_once, links_here: LinksHere::new(folds), ..RemoteTree::default() };
    let mut unlisted = Vec::new();
    // A big tree over a slow link takes hours, and Stop, Disconnect and Lock
    // all wait for this worker.
    let scan = async {
        walk_remote(&*sftp, &spec.remote, &spec.remote, &filter,
                    &mut tree, &mut scanned, &mut remote_dirs, direction.tidy()).await?;
        needs_server_folder(direction, &tree, &spec.remote)?;
        unlisted = std::mem::take(&mut tree.unlisted);
        tree.case = CaseClashes::of_server(direction.writes_here() && folds, &tree.found);
        walk_local(&local_root, &local_root, &spec.remote, &filter,
                   &*sftp, direction.conflict_mode(&spec), &mut tree,
                   &mut work, &mut total, &mut seen, &mut scanned, &mut local_dirs, direction.tidy()).await?;
        remote_only(&tree, &filter, &seen, &mut work, &mut total);
        one_way(direction, &mut work, &mut total);
        without_older_copies(&sftp, &local_root, &spec.remote, &mut tree, &seen, &mut work, &mut total).await;
        Ok::<(), String>(())
    };
    match unless_stopped(&mut stop_rx, scan).await {
        Some(scanned_all) => scanned_all?,
        None => return Ok(()),
    }
    // What a run leaves alone is told: the log names some and counts the rest.
    let tell = |event: &str, left: Vec<(String, String)>| {
        const NAMED: usize = 50;
        let more = left.len().saturating_sub(NAMED);
        for (rel, why) in left.into_iter().take(NAMED) {
            emit_log(&app, &session_id, &mirror_id, "warn", event, Some(rel), Some(why));
        }
        if more > 0 {
            emit_log(&app, &session_id, &mirror_id, "warn", event, None, Some(format!("{} more like these", more)));
        }
    };
    // Names that would land on one file here (the card counts them).
    let clashes = tree.case.shown();
    let clash = "Another name here or on the server differs from this one only in letter case, \
                 and this folder takes them for one. Left alone: rename one of them to mirror it.";
    tell("case-clash", clashes.iter().map(|name| (name.clone(), clash.to_string())).collect());
    remote_dirs.retain(|rel| !tree.case.hits(rel) && !tree.links_here.cover(rel));
    tell("link-kept", std::mem::take(&mut tree.kept_links).into_iter().map(|rel| (rel, LINK_KEPT.to_string())).collect());
    let older = std::mem::take(&mut tree.older).into_iter().map(|(rel, newer)| {
        let why = format!("On the server this is the same file as {newer}, through a link there, and {newer} was changed later here. \
                           So this older one wasn't sent.");
        (rel, why)
    });
    tell("older-copy", older.collect());
    // What can't be stored here isn't copied: each one counts as failed, as do
    // a file that couldn't be compared and a folder that wouldn't list, below.
    let unstorable = if direction.writes_here() { std::mem::take(&mut tree.unstorable) } else { Vec::new() };
    let unanswered = std::mem::take(&mut tree.unanswered);
    let not_done = unlisted.len() + unstorable.len() + unanswered.len();
    let cant_store = "This device can't store that name, so it wasn't copied. Rename it on the server to mirror it.";
    tell("cant-store", unstorable.into_iter().map(|rel| (rel, cant_store.to_string())).collect());
    let not_compared = |(rel, why)| (rel, format!("Couldn't compare it with what the server has, so both were left alone: {why}"));
    tell("compare-fail", unanswered.into_iter().map(not_compared).collect());
    if direction.writes_here() {
        for link in tree.links_in_the_way() {
            emit_log(&app, &session_id, &mirror_id, "warn", "local-link", Some(link),
                     Some("This is a link on this device, which a mirror doesn't follow: what the server has there stays there.".into()));
        }
    }
    // What is in a server folder that wouldn't list isn't copied: each one
    // counts as failed, so a run once doesn't end "0 failed" without it.
    for (rel, why) in &unlisted {
        emit_log(&app, &session_id, &mirror_id, "warn", "list-fail", Some(shown_as(rel, &spec.remote)),
                 Some(format!("Couldn't list this server folder, so it was left out: {}", why)));
    }
    if not_done > 0 {
        let mut s = status.lock().await;
        s.failed = s.failed.saturating_add(not_done.try_into().unwrap_or(u32::MAX));
    }
    // Folders, empty ones too, end up on both sides: one with files would
    // come with its first file anyway, an empty one only this way (the
    // watcher does the same for a folder made while it runs).
    let (up, down) = folders_to_make(direction, &filter, &local_dirs, &remote_dirs);
    for rel in up {
        let local_path = local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let Some(remote) = local_to_remote(&local_path, &local_root, &spec.remote) else { continue };
        if let Err(e) = sftp_mkdir_p(&sftp, &remote).await {
            emit_log(&app, &session_id, &mirror_id, "warn", "mkdir-fail", Some(rel.clone()), Some(e));
        }
    }
    for rel in down {
        let local_path = local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        // By the same rules as a file (sftp_download_file).
        let made = match crate::check_incoming_path(&local_path) {
            Ok(()) => tokio::fs::create_dir_all(&local_path).await.map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        if let Err(e) = made {
            emit_log(&app, &session_id, &mirror_id, "warn", "mkdir-fail", Some(rel.clone()), Some(e));
        }
    }
    {
        let mut s = status.lock().await;
        s.scanned = scanned;
        s.case_skipped = clashes.len() as u32;
        s.transfer_total = work.len() as u32;
        s.transfer_done = 0;
    }
    emit_update(&app, &status.lock().await.clone()).await;
    emit_log(&app, &session_id, &mirror_id, "info", "scan-done", None,
             Some(format!("scanned {} files, {} to transfer ({} bytes)",
                          scanned, work.len(), total)));

    // --- Transfer phase: parallel pool of N workers sharing one SFTP channel.
    // Big speedup on high-latency links because while one transfer is waiting
    // on packet round-trips, the others can be writing/reading.
    if !work.is_empty() {
        set_state(&app, &status, "initial-sync", None).await;
        let mut set: JoinSet<(DryRunEntry, Result<Sent, String>, bool)> = JoinSet::new();
        let mut iter = work.into_iter();

        let spawn_one = |js: &mut JoinSet<_>, entry: DryRunEntry| {
            let is_download = entry.action.starts_with("download-");
            let is_new = tree.is_new(&entry);
            let (sftp, uploads) = (Arc::clone(&sftp), Arc::clone(&uploads));
            let local_root = local_root.clone();
            let remote_root = spec.remote.clone();
            js.spawn(async move {
                let local_path = local_root.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                let remote_path = match local_to_remote(&local_path, &local_root, &remote_root) {
                    Some(r) => r,
                    None => return (entry, Err("path mapping failed".into()), is_download),
                };
                let res = if is_download {
                    let there = sftp.metadata(remote_path.as_str()).await.ok();
                    let mtime = there.as_ref().and_then(|a| a.mtime).map(u64::from);
                    let most = there.and_then(|a| a.size).map_or(crate::DOWNLOAD_DIR_MAX_BYTES, crate::most_bytes);
                    sftp_download_file(&sftp, &remote_path, &local_path, mtime, most, entry.here).await.map(|()| Sent::Yes)
                } else {
                    sftp_upload_file(&sftp, &uploads, &local_path, &remote_path, is_new).await
                };
                (entry, res, is_download)
            });
        };

        // Prime the pool.
        for _ in 0..files.at_once() {
            if let Some(e) = iter.next() { spawn_one(&mut set, e); } else { break; }
        }

        while !set.is_empty() {
            // Race the stop signal against the next transfer finishing.
            // On stop we abort the whole pool; tokio drops in-flight tasks
            // cleanly and we exit before re-entering the watcher phase.
            let joined = tokio::select! {
                _ = &mut stop_rx => { set.shutdown().await; return Ok(()); }
                j = set.join_next() => j,
            };
            let Some(joined) = joined else { break };
            let (entry, res, is_download) = match joined {
                Ok(t) => t,
                Err(je) => {
                    // A panicked / cancelled worker — log it so the UI
                    // counters and the user can see that the slot was
                    // wasted, otherwise the pool would silently chew
                    // through the worklist with the success bar lying.
                    // `transfer_done` advances so the progress bar still
                    // hits 100% when the queue drains.
                    {
                        let mut s = status.lock().await;
                        s.transfer_done = s.transfer_done.saturating_add(1);
                        s.failed = s.failed.saturating_add(1);
                    }
                    emit_update(&app, &status.lock().await.clone()).await;
                    emit_log(&app, &session_id, &mirror_id, "error",
                             "worker-crash", None,
                             Some(format!("Mirror worker panicked / was cancelled: {}", je)));
                    if let Some(e) = iter.next() { spawn_one(&mut set, e); }
                    continue;
                }
            };
            match res {
                Ok(Sent::LinkKept) => {
                    {
                        let mut s = status.lock().await;
                        s.transfer_done = s.transfer_done.saturating_add(1);
                    }
                    emit_update(&app, &status.lock().await.clone()).await;
                    emit_log(&app, &session_id, &mirror_id, "warn", "link-kept", Some(entry.path.clone()), Some(LINK_KEPT.into()));
                }
                Ok(Sent::Yes) => {
                    // What the mirror itself put here is no edit.
                    if is_download && !once {
                        let path = local_root.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                        if let Ok(meta) = tokio::fs::metadata(&path).await {
                            known.insert(entry.path.clone(), stamp_of(&meta));
                        }
                    }
                    {
                        let mut s = status.lock().await;
                        if is_download {
                            s.downloaded = s.downloaded.saturating_add(1);
                        } else {
                            s.uploaded = s.uploaded.saturating_add(1);
                        }
                        s.transfer_done = s.transfer_done.saturating_add(1);
                        s.last_event_ms = now_ms();
                    }
                    emit_update(&app, &status.lock().await.clone()).await;
                    emit_log(&app, &session_id, &mirror_id, "info",
                             if is_download { "download" } else { "upload" },
                             Some(entry.path.clone()),
                             Some(format!("{} ({} bytes)", entry.action, entry.size)));
                }
                Err(e) => {
                    // A mirror that goes on to watch sends it after this sync:
                    // it isn't as `known` has it (see `not_sent`). It counts
                    // as failed only when that fails too.
                    let later = !once && (!is_download || e == EDITED_HERE);
                    if later && !is_download {
                        known.remove(&entry.path);
                    }
                    {
                        let mut s = status.lock().await;
                        s.transfer_done = s.transfer_done.saturating_add(1);
                        if !later {
                            s.failed = s.failed.saturating_add(1);
                        }
                    }
                    emit_update(&app, &status.lock().await.clone()).await;
                    emit_log(&app, &session_id, &mirror_id, if later { "warn" } else { "error" },
                             if is_download { "download-fail" } else { "upload-fail" },
                             Some(entry.path.clone()),
                             Some(if later { format!("{e} (this device's file is sent after the first sync)") } else { e }));
                }
            }
            // Refill the slot the finished task vacated.
            if let Some(e) = iter.next() { spawn_one(&mut set, e); }
        }
    }

    if once {
        let summary = {
            let s = status.lock().await;
            format!("{} downloaded, {} uploaded, {} failed", s.downloaded, s.uploaded, s.failed)
        };
        set_state(&app, &status, "done", None).await;
        emit_log(&app, &session_id, &mirror_id, "info", "done", None, Some(summary));
        return Ok(());
    }

    // --- Watcher phase ---
    set_state(&app, &status, "watching", None).await;

    // notify-debouncer-mini uses std::sync::mpsc. Bridge into a tokio
    // channel so the async loop can `select!` cleanly with stop_rx.
    let (raw_tx, raw_rx) = std::sync::mpsc::channel();
    let (tok_tx, mut tok_rx) = tokio::sync::mpsc::channel::<Vec<PathBuf>>(256);
    let (mut debouncer, notes) = crate::file_watch::debouncer_with_notes(QUIET, move |changed| {
        let _ = raw_tx.send(changed);
    })
    .map_err(|e| format!("debouncer init: {}", e))?;
    debouncer.watcher()
        .watch(&local_root, RecursiveMode::Recursive)
        .map_err(|e| format!("watch {:?}: {}", local_root, e))?;
    // Forward loop runs on the blocking pool; std::mpsc::recv blocks. Keep
    // the JoinHandle so we can await it on the way out — without this the
    // task was abandoned, racing with the next mirror's spawn_blocking and
    // (more importantly) keeping the watcher OS handle alive for the brief
    // window between debouncer-drop and OS-cleanup.
    let session_for_forward = session_id.clone();
    let mirror_for_forward = mirror_id.clone();
    let app_for_forward = app.clone();
    let forward_join = tokio::task::spawn_blocking(move || {
        while let Ok(res) = raw_rx.recv() {
            match res {
                Ok(paths) => {
                    if tok_tx.blocking_send(paths).is_err() { break; }
                }
                Err(e) => {
                    emit_log(&app_for_forward, &session_for_forward, &mirror_for_forward,
                             "warn", "watch-error", None, Some(format!("{}", e)));
                }
            }
        }
    });

    // Local helper to tear the watcher + forwarder down deterministically:
    // dropping `debouncer` closes its raw_tx, which makes `raw_rx.recv()`
    // return Err in the forwarder, which exits the loop. We then await the
    // JoinHandle so the blocking task is fully done before we return.
    async fn shutdown(
        debouncer: notify_debouncer_mini::Debouncer<crate::file_watch::ChangeWatcher>,
        forward_join: tokio::task::JoinHandle<()>,
    ) {
        drop(debouncer);
        let _ = forward_join.await;
    }

    // Entries of directories that were new to the server (see process_event),
    // waiting for their turn. They are taken a few at a time, so that a big
    // directory moved into the mirror doesn't keep Stop or the watcher's
    // own events waiting until all of it is sent.
    let mut backlog: std::collections::VecDeque<PathBuf> = std::collections::VecDeque::new();
    let mut held = Held::default();
    let mut turns = Turns::default();
    let mut links = std::mem::take(&mut tree.links_here);
    // What the server had is of no more use, and can be much.
    drop(tree);
    let watched = Watched {
        app: Some(&app),
        session_id: &session_id,
        mirror_id: &mirror_id,
        local_root: &local_root,
        spec: &spec,
        filter: &filter,
        sftp: &sftp,
        uploads: &uploads,
        status: &status,
        at_once: files.at_once_watching(),
        folders_at_once,
        notes: &notes,
        folds_at: if folds { tokio::fs::canonicalize(&local_root).await.ok() } else { None },
        trash: Mutex::default(),
    };
    // What was made or edited here during the first sync, after it had passed:
    // no watcher saw that, and it stayed unsent until the next edit.
    match unless_stopped(&mut stop_rx, watched.not_sent(&known)).await {
        Some(paths) => backlog.extend(paths),
        None => {
            shutdown(debouncer, forward_join).await;
            return Ok(());
        }
    }

    loop {
        if std::mem::take(&mut held.look) {
            turns.look = Some(Instant::now() + Held::AGAIN);
        }
        let next_look = held.next_look();
        let others_wait = !backlog.is_empty() || next_look.is_some_and(|at| at <= Instant::now());
        tokio::select! {
            biased;
            _ = &mut stop_rx => {
                shutdown(debouncer, forward_join).await;
                return Ok(());
            }
            maybe = tok_rx.recv(), if turns.watcher_next(others_wait) => {
                let paths = match maybe {
                    Some(p) => all_brought(p, &mut tok_rx),
                    None => {
                        // Forwarder side hung up (debouncer dropped on its
                        // own?). Treat the same as stop and tear down.
                        shutdown(debouncer, forward_join).await;
                        return Ok(());
                    }
                };
                let paths = watched.in_order(paths).await;
                turns.watcher_brought(paths.len());
                let came = paths.len() as u32;
                watched.note(|s| s.queue_depth = s.queue_depth.saturating_add(came)).await;
                match watched.batch(&mut links, &mut known, &mut held, paths).await {
                    Ok(found) => backlog.extend(found),
                    Err(e) => {
                        shutdown(debouncer, forward_join).await;
                        return Err(e);
                    }
                }
            }
            _ = std::future::ready(()), if !backlog.is_empty() => {
                turns.last_was_watchers = false;
                let paths = backlog.drain(..backlog.len().min(Turns::AT_ONCE)).collect();
                match watched.batch(&mut links, &mut known, &mut held, paths).await {
                    Ok(found) => backlog.extend(found),
                    Err(e) => {
                        shutdown(debouncer, forward_join).await;
                        return Err(e);
                    }
                }
            }
            _ = tokio::time::sleep_until(turns.look.unwrap_or_else(Instant::now)), if turns.look.is_some() => {
                turns.look = None;
                turns.last_was_watchers = false;
                match unless_stopped(&mut stop_rx, watched.not_sent(&known)).await {
                    Some(paths) => backlog.extend(paths),
                    None => {
                        shutdown(debouncer, forward_join).await;
                        return Ok(());
                    }
                }
            }
            _ = tokio::time::sleep_until(next_look.unwrap_or_else(Instant::now)), if next_look.is_some() => {
                turns.last_was_watchers = false;
                let paths = watched.look_again(&mut held, Instant::now()).await;
                match watched.batch(&mut links, &mut known, &mut held, paths).await {
                    Ok(found) => backlog.extend(found),
                    Err(e) => {
                        shutdown(debouncer, forward_join).await;
                        return Err(e);
                    }
                }
            }
        }
    }
}

/// What a mirror that watches does next: the changes the watcher brings, or
/// what waits behind them, which is the backlog, the files that are held back
/// and a second look at all of them.
#[derive(Default)]
struct Turns {
    /// When the files here are looked at again.
    look: Option<Instant>,
    /// The watcher had the last turn.
    last_was_watchers: bool,
}

impl Turns {
    /// The system holds the changes it reports in a buffer of a fixed size, and
    /// what doesn't fit is lost without a word. After a batch this big, a while
    /// later, the files here are looked at again. Smaller batches don't put
    /// that off: a log in the folder changes every second.
    const BURST: usize = 100;
    const A_WHILE: Duration = Duration::from_secs(3);
    /// How many files get one turn when it isn't the watcher's.
    const AT_ONCE: usize = 16;

    fn watcher_brought(&mut self, paths: usize) {
        self.last_was_watchers = true;
        if paths >= Self::BURST {
            self.look = Some(Instant::now() + Self::A_WHILE);
        }
    }

    /// Whether the watcher's next changes go first. Not twice in a row while
    /// something else waits (`others`, or a look that is due): with a file that
    /// changes faster than it is sent, that would wait for good.
    fn watcher_next(&self, others: bool) -> bool {
        let look_due = self.look.is_some_and(|at| at <= Instant::now());
        !(self.last_was_watchers && (others || look_due))
    }
}

/// Files that changed but don't look whole yet. Each is looked at again until it
/// does, and counts as waiting. A film was sent two or three times while a program
/// still wrote it, and a copy that Windows was making was said to have failed.
///
/// And files that couldn't be sent. The connection may have broken off, or an FTP
/// server had none to spare: each gets one more try, or it would stay unsent
/// until the next edit.
#[derive(Default)]
struct Held {
    waiting: BTreeMap<PathBuf, Hold>,
    /// Those that waited long enough, for `batch`: they are sent as they are.
    /// True: they failed before, so this is the last try.
    let_go: HashMap<PathBuf, bool>,
    /// A folder couldn't be made on the server. The watcher names one that was
    /// moved here once, so what is in it is looked for a while later.
    look: bool,
}

struct Hold {
    since: Instant,
    /// What the file was at the last look.
    was: Stamp,
    /// When the next one is due.
    look: Instant,
    /// It couldn't be sent.
    failed: bool,
}

impl Held {
    /// How long a file that couldn't be sent waits for its other try.
    const AGAIN: Duration = Duration::from_secs(10);

    /// How long a file of `size` waits at the most. One that never rests goes as it
    /// is, but the bigger it is, the less often: a second for each MB is about the
    /// time it takes to send.
    fn patience(size: u64) -> Duration {
        Duration::from_secs(10 + size / (1024 * 1024))
    }

    fn next_look(&self) -> Option<Instant> {
        self.waiting.values().map(|hold| hold.look).min()
    }
}

/// What the watcher has brought by now, each path once: `first`, and what is in
/// the queue behind it. A file that changes faster than it is sent had many
/// places there, and with an upload for each, what was saved after it waited for
/// all of them.
fn all_brought(first: Vec<PathBuf>, queue: &mut tokio::sync::mpsc::Receiver<Vec<PathBuf>>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = first;
    paths.retain(|path| seen.insert(path.clone()));
    while paths.len() < Turns::BURST {
        let Ok(more) = queue.try_recv() else { break };
        paths.extend(more.into_iter().filter(|path| seen.insert(path.clone())));
    }
    paths
}

/// Why a mirror stops when the folder it mirrors goes away.
const LOCAL_ROOT_GONE: &str = "The local folder is gone (deleted, renamed, or on a drive or share \
that went away). The mirror stopped, and nothing more is deleted on the server. Start it again once \
the folder is back.";

/// Whether the folder being mirrored is still there. When it isn't (it was
/// renamed or deleted, its drive was unplugged, its share unmounted), every
/// path in it reads as "not found", and that is not the user deleting those
/// files one by one.
async fn local_root_present(local_root: &Path) -> bool {
    tokio::fs::metadata(local_root).await.map(|m| m.is_dir()).unwrap_or(false)
}

/// The files under `root` a mirror takes, by their path below it. Links are
/// left out, and a folder that can't be read has none.
async fn local_files(root: &Path, filter: &Filter) -> HashMap<String, Stamp> {
    let mut found = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = rd.next_entry().await {
            // Not followed: a link is neither.
            let Ok(kind) = entry.file_type().await else { continue };
            let path = entry.path();
            let rel = path.strip_prefix(root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            if rel.is_empty() || filter.skips(&rel, kind.is_dir()) {
                continue;
            }
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() && filter.keeps(&rel, false) {
                if let Ok(meta) = entry.metadata().await {
                    found.insert(rel, stamp_of(&meta));
                }
            }
        }
    }
    found
}

/// The files that are new or not as they were. Not the ones that are gone:
/// deleting on the server is for what the watcher sees being deleted.
fn changed_since(before: &HashMap<String, Stamp>, now: &HashMap<String, Stamp>) -> Vec<String> {
    let mut changed: Vec<String> = now.iter().filter(|(rel, stamp)| before.get(*rel) != Some(stamp)).map(|(rel, _)| rel.clone()).collect();
    changed.sort();
    changed
}

/// What is in a local directory: its files and directories (`true`), not its
/// links (the first sync leaves links out too, and a link can lead back to where
/// it is). A directory that can't be read has no entries.
async fn dir_entries(dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut found = Vec::new();
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return found };
    while let Ok(Some(entry)) = rd.next_entry().await {
        match entry.file_type().await {
            Ok(kind) if kind.is_dir() || kind.is_file() => found.push((entry.path(), kind.is_dir())),
            _ => {}
        }
    }
    found
}

/// Whether a path that is gone here goes on the server too, by what the
/// server has there (`is_dir`; `None`: a link, an entry of no type, or no
/// answer). Only what the mirror takes: what it skips, or what "Only these"
/// doesn't take, was never its to copy, so it isn't its to delete. Not knowing
/// which it is, it goes by the narrower "Only these" and the wider skips.
fn may_delete(filter: &Filter, rel: &str, is_dir: Option<bool>) -> bool {
    match is_dir {
        Some(is_dir) => filter.takes(rel, is_dir),
        None => filter.keeps(rel, false) && !filter.skips(rel, true),
    }
}

/// A file that changed here, for the server.
struct ToSend {
    path: PathBuf,
    rel: String,
    remote: String,
    /// What it was when it was found.
    stamp: Stamp,
    /// If it can't be sent now, it has failed (see `Held`).
    last: bool,
}

/// What the watcher phase of a mirror works with.
struct Watched<'a> {
    /// Hears what happens. A test has none.
    app: Option<&'a AppHandle>,
    session_id: &'a str,
    mirror_id: &'a str,
    local_root: &'a Path,
    spec: &'a MirrorSpec,
    filter: &'a Filter,
    sftp: &'a SftpSession,
    uploads: &'a Uploads,
    status: &'a Mutex<MirrorStatus>,
    /// How many files go at a time (`Files::at_once`).
    at_once: usize,
    /// How many of the server's folders are looked into (`Files::open`).
    folders_at_once: usize,
    notes: &'a crate::file_watch::Notes,
    /// The local folder as the system spells it, where names that differ only
    /// in case are one name.
    folds_at: Option<PathBuf>,
    trash: Mutex<Trash>,
}

/// What a batch has learnt about names that changed only in case, so that it
/// asks for each thing once: with a folder come all the files in it.
#[derive(Default)]
struct Spellings {
    /// Folders here, as the disk spells them. `None`: not there.
    here: HashMap<PathBuf, Option<PathBuf>>,
    /// What is in the server's folders. `None`: it wouldn't list that one.
    there: HashMap<String, Option<HashMap<String, FileType>>>,
    /// What had to keep its old name there.
    stuck: HashSet<String>,
}

impl Spellings {
    /// `path` as it is spelled on the disk. What is gone goes by the folder it
    /// was in: with that one's case changed as well, the server doesn't know the
    /// file by its old path any more, and kept it.
    async fn on_disk(&mut self, path: &Path) -> Option<PathBuf> {
        let missing = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
        match tokio::fs::canonicalize(path).await {
            Err(e) if missing(&e) => {}
            found => return found.ok(),
        }
        for folder in path.ancestors().skip(1) {
            if !self.here.contains_key(folder) {
                let real = match tokio::fs::canonicalize(folder).await {
                    Ok(real) => Some(real),
                    Err(e) if missing(&e) => None,
                    Err(_) => return None,
                };
                self.here.insert(folder.to_path_buf(), real);
            }
            if let Some(Some(real)) = self.here.get(folder) {
                return Some(real.join(path.strip_prefix(folder).ok()?));
            }
        }
        None
    }
}

impl Watched<'_> {
    /// A local path by its path below the mirror's folder ("" for any other).
    fn rel_of(&self, path: &Path) -> String {
        path.strip_prefix(self.local_root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default()
    }

    /// The server's path for `rel`.
    fn there(&self, rel: &str) -> String {
        let root = self.spec.remote.trim_end_matches('/');
        if rel.is_empty() && !root.is_empty() { root.to_string() } else { format!("{root}/{rel}") }
    }

    fn log(&self, level: &str, event: &str, path: Option<String>, message: Option<String>) {
        if let Some(app) = self.app {
            emit_log(app, self.session_id, self.mirror_id, level, event, path, message);
        }
    }

    /// Changes the status, and shows it.
    async fn note(&self, change: impl FnOnce(&mut MirrorStatus)) {
        let now = {
            let mut s = self.status.lock().await;
            change(&mut s);
            s.clone()
        };
        if let Some(app) = self.app {
            emit_update(app, &now).await;
        }
    }

    /// So many paths are waiting no more.
    async fn fewer_wait(&self, paths: u32) {
        self.note(|s| s.queue_depth = s.queue_depth.saturating_sub(paths)).await;
    }

    /// The files here that aren't as they were when the mirror last had them
    /// (`known`), now counted as waiting. Not those the watcher is yet to tell
    /// of: such a file may be half written.
    async fn not_sent(&self, known: &HashMap<String, Stamp>) -> Vec<PathBuf> {
        let now = local_files(self.local_root, self.filter).await;
        let paths: Vec<PathBuf> = changed_since(known, &now)
            .into_iter()
            .map(|rel| self.local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
            .filter(|path| !self.notes.untold.has(path))
            .collect();
        self.count_as_changed(&paths);
        if !paths.is_empty() {
            self.note(|s| s.queue_depth = s.queue_depth.saturating_add(paths.len() as u32)).await;
        }
        paths
    }

    /// These changed, but the watcher didn't say it of them.
    fn count_as_changed(&self, paths: &[PathBuf]) {
        paths.iter().for_each(|path| {
            self.notes.unchanged.take(path);
        });
    }

    /// What the watcher brought, in the order to handle it (`batch`): the folders
    /// that are here, the files, which go side by side, and then what is gone. So
    /// a file that was renamed is there by its new name before the old one goes.
    ///
    /// But that comes first when something here has the same name but for its case.
    /// To a server that ignores case the two are one file: it was sent by the new
    /// name, and then deleted by the old one.
    ///
    /// A folder that goes to the trash takes what was in it along, so it comes
    /// before that. One that is deleted for good has to be empty, and comes after.
    async fn in_order(&self, paths: Vec<PathBuf>) -> Vec<PathBuf> {
        // What the mirror skips comes in thousands (node_modules).
        let (skipped, mut paths): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| self.filter.skips(&self.rel_of(path), false));
        if self.spec.soft_delete {
            paths.sort();
        } else {
            deepest_first(&mut paths);
        }
        let (mut gone, mut folders, mut files) = (Vec::new(), Vec::new(), Vec::new());
        for path in paths {
            match tokio::fs::metadata(&path).await {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(path),
                Ok(meta) if meta.is_dir() => folders.push(path),
                _ => files.push(path),
            }
        }
        let name = |path: &PathBuf| fold_case(&self.rel_of(path));
        let mut here = HashSet::new();
        for path in folders.iter().chain(&files) {
            here.extend(path_to(&name(path)).map(String::from));
        }
        let (renamed, gone): (Vec<_>, Vec<_>) = gone.into_iter().partition(|path| here.contains(&name(path)));
        [renamed, folders, files, gone, skipped].concat()
    }

    /// Handles `paths`, in their order. Files that come one after the other go
    /// side by side: a branch switch that touches 500 files took the round
    /// trips of each in a row. Anything else, a folder or a path that is gone,
    /// waits for what came before it. What was sent goes into `known`, and isn't
    /// sent again until it changes, however often it is named.
    ///
    /// A file that may not be whole yet goes into `held`, and one that couldn't be
    /// sent, once.
    ///
    /// Returns more paths to handle, and errors, as `process_event` does.
    async fn batch(
        &self,
        links: &mut LinksHere,
        known: &mut HashMap<String, Stamp>,
        held: &mut Held,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<PathBuf>, String> {
        self.trash.lock().await.next_batch();
        // What the mirror skips comes in thousands (node_modules), and each of
        // them waited for the uploads before it.
        let named = paths.len();
        let mut changed: Vec<(PathBuf, bool)> = paths
            .into_iter()
            .map(|path| {
                let arrived = self.notes.arrivals.take(&path);
                (path, arrived)
            })
            .filter(|(path, _)| {
                let rel = self.rel_of(path);
                !rel.is_empty() && !self.filter.skips(&rel, false)
            })
            .collect();
        let skipped = (named - changed.len()) as u32;
        if skipped > 0 {
            self.fewer_wait(skipped).await;
        }
        if self.folds_at.is_some() {
            // A folder before what is in it, which is found under its new name then.
            let mut order: Vec<usize> = (0..changed.len()).collect();
            order.sort_by_cached_key(|&i| changed[i].0.components().count());
            let mut seen = Spellings::default();
            for i in order {
                let path = std::mem::take(&mut changed[i].0);
                changed[i].0 = self.as_spelled(known, &mut seen, path).await;
            }
        }
        let mut let_go = std::mem::take(&mut held.let_go);
        let mut in_batch: HashSet<PathBuf> = changed.iter().map(|(path, _)| path.clone()).collect();
        let mut more = Vec::new();
        let mut going = FuturesUnordered::new();
        // Their names, without case: a server may ignore it, and two uploads
        // under one name would write into one file.
        let mut names = HashSet::new();
        for (path, arrived) in changed {
            let name = fold_case(&self.rel_of(&path));
            while going.len() >= self.at_once || names.contains(&name) {
                let Some(sent) = going.next().await else { break };
                self.sent(sent, &mut names, known, held).await;
            }
            // Before anything of it is read: what happens to it from here on
            // counts as a new change.
            if !self.notes.unchanged.add(&path) {
                in_batch.remove(&path);
                self.fewer_wait(1).await;
                continue;
            }
            if let Some(mut file) = self.file_to_send(links, &path).await {
                if let Some(last) = let_go.remove(&path) {
                    file.last = last;
                } else {
                    // One that is held already has been counted.
                    if held.waiting.contains_key(&path) {
                        self.fewer_wait(1).await;
                    }
                    if !looks_whole(&path, &file.stamp, None).await {
                        self.notes.unchanged.take(&path);
                        let now = Instant::now();
                        held.waiting.entry(path).or_insert(Hold { since: now, was: file.stamp, look: now + QUIET, failed: false });
                        continue;
                    }
                    held.waiting.remove(&path);
                }
                names.insert(name);
                going.push(self.send(file));
                continue;
            }
            self.notes.unchanged.take(&path);
            while let Some(sent) = going.next().await {
                self.sent(sent, &mut names, known, held).await;
            }
            let mut found = self.process_event(links, known, held, &path, arrived).await?;
            self.count_as_changed(&found);
            // An entry that is in this batch itself gets its turn here, but for
            // a folder that has to be looked into only since, and for a path that
            // had its turn, and came to be a file only then.
            found.retain(|entry| !in_batch.contains(entry) || self.notes.arrivals.has(entry) || *entry == path);
            self.note(|s| s.queue_depth = s.queue_depth.saturating_sub(1).saturating_add(found.len() as u32)).await;
            more.extend(found);
        }
        while let Some(sent) = going.next().await {
            self.sent(sent, &mut names, known, held).await;
        }
        Ok(more)
    }

    /// Looks again at the files in `held` that are due. Returns those to send now,
    /// a few at a time: they are whole, or have waited long enough.
    async fn look_again(&self, held: &mut Held, now: Instant) -> Vec<PathBuf> {
        let due: Vec<PathBuf> = held.waiting.iter().filter(|(_, hold)| hold.look <= now).map(|(path, _)| path.clone()).collect();
        let mut ready = Vec::new();
        for path in due {
            if ready.len() == Turns::AT_ONCE {
                break;
            }
            let Some(hold) = held.waiting.get_mut(&path) else { continue };
            match tokio::fs::metadata(&path).await {
                Ok(meta) if meta.is_file() => {
                    let stamp = stamp_of(&meta);
                    // (What the watcher is yet to tell of has just changed.)
                    let whole = !self.notes.untold.has(&path) && looks_whole(&path, &stamp, Some(&hold.was)).await;
                    if !whole && now.duration_since(hold.since) < Held::patience(stamp.0) {
                        (hold.was, hold.look) = (stamp, now + QUIET);
                        continue;
                    }
                    ready.push(path.clone());
                }
                // `batch` says why there is no looking at it.
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => ready.push(path.clone()),
                // It is gone, or a folder now. The watcher tells of that.
                _ => self.fewer_wait(1).await,
            }
            let failed = hold.failed;
            held.waiting.remove(&path);
            if ready.last() == Some(&path) {
                held.let_go.insert(path, failed);
            }
        }
        ready
    }

    /// `path` as it is spelled on the disk. In a folder that takes names which
    /// differ only in case for one, a file that went from `Readme.md` to
    /// `README.md` is found by both names. It was sent under both, and the next
    /// start left the two alone, as names this folder can't tell apart. So first
    /// the server's name follows.
    async fn as_spelled(&self, known: &mut HashMap<String, Stamp>, seen: &mut Spellings, path: PathBuf) -> PathBuf {
        let Some(root) = &self.folds_at else { return path };
        let was = self.rel_of(&path);
        // What the mirror skips comes in thousands (node_modules).
        if was.is_empty() || self.filter.skips(&was, false) {
            return path;
        }
        let Some(real) = seen.on_disk(&path).await else { return path };
        let Ok(now) = real.strip_prefix(root) else { return path };
        let now = now.to_string_lossy().replace('\\', "/");
        if was == now || fold_case(&was) != fold_case(&now) {
            return path;
        }
        self.follow_case(known, seen, &was, &now).await;
        let path = self.local_root.join(now.replace('/', std::path::MAIN_SEPARATOR_STR));
        // The change was noted by the other name.
        self.notes.unchanged.take(&path);
        path
    }

    /// Gives what the server has at `was` the name `now`, which differs from it
    /// only in case, from the top folder down.
    async fn follow_case(&self, known: &mut HashMap<String, Stamp>, seen: &mut Spellings, was: &str, now: &str) {
        let (was, now): (Vec<&str>, Vec<&str>) = (was.split('/').collect(), now.split('/').collect());
        for i in 0..was.len().min(now.len()) {
            if was[i] == now[i] {
                continue;
            }
            // The folders above it have their new names by now.
            let folder = now[..i].join("/");
            let below = |name: &str| [&now[..i], &[name]].concat().join("/");
            let (old, new) = (below(was[i]), below(now[i]));
            if seen.stuck.contains(&old) {
                return;
            }
            // By their folder's list: asked for one name, a server that ignores
            // case itself has both.
            if !seen.there.contains_key(&folder) {
                let listed = crate::sftp_listing::read_dir(self.sftp, &self.there(&folder)).await;
                let names = listed.ok().map(|entries| entries.map(|entry| (entry.file_name(), entry.file_type())).collect());
                seen.there.insert(folder.clone(), names);
            }
            let Some(Some(names)) = seen.there.get_mut(&folder) else { return };
            let Some(kind) = names.remove(was[i]) else { continue };
            if names.contains_key(now[i]) {
                // Sent under its new name already: the old one is gone here.
                self.gone(known, old).await;
                continue;
            }
            let is_dir = match kind {
                FileType::Dir => Some(true),
                FileType::File => Some(false),
                _ => None,
            };
            if !may_delete(self.filter, &old, is_dir) {
                seen.stuck.insert(old);
                return;
            }
            if let Err(why) = self.rename_there(&old, &new).await {
                self.log("warn", "rename-fail", Some(new), Some(why));
                seen.stuck.insert(old);
                return;
            }
            names.insert(now[i].to_string(), kind);
            // By this name there was another folder until now, or none.
            let new_below = format!("{new}/");
            seen.there.retain(|folder, _| *folder != new && !folder.starts_with(&new_below));
            let old_below = format!("{old}/");
            let moved: Vec<String> = known.keys().filter(|rel| **rel == old || rel.starts_with(&old_below)).cloned().collect();
            for rel in moved {
                if let Some(stamp) = known.remove(&rel) {
                    known.insert(format!("{new}{}", &rel[old.len()..]), stamp);
                }
            }
            self.log("info", "rename", Some(new), Some(format!("was {old}")));
        }
    }

    /// Renames `old` to `new` on the server; only their case differs. An error
    /// says by which name the server has it then.
    async fn rename_there(&self, old: &str, new: &str) -> Result<(), String> {
        let (from, to) = (self.there(old), self.there(new));
        let Err(refused) = self.sftp.rename(&from, &to).await else { return Ok(()) };
        // To a server that ignores case the new name is taken, by the file
        // itself: so by way of another name. Not that of an unfinished copy
        // (`MIRROR_TEMP`): with the way back barred too, it stays there, and the
        // next start is to find it.
        let by_way_of = format!("{new}.submarine-rename");
        let between = self.there(&by_way_of);
        let mut left_as = old;
        let mut why = sftp_reason(&refused);
        if self.sftp.rename(&from, &between).await.is_ok() {
            let Err(refused) = self.sftp.rename(&between, &to).await else { return Ok(()) };
            why = sftp_reason(&refused);
            if self.sftp.rename(&between, &from).await.is_err() {
                left_as = &by_way_of;
            }
        }
        Err(format!("The server has it as {left_as}: {why}"))
    }

    /// `path`, if it is a file the mirror takes.
    async fn file_to_send(&self, links: &mut LinksHere, path: &Path) -> Option<ToSend> {
        let rel = self.rel_of(path);
        if rel.is_empty() || !self.filter.takes(&rel, false) || links.leave_alone(self.local_root, &rel).await {
            return None;
        }
        let remote = local_to_remote(path, self.local_root, &self.spec.remote)?;
        let meta = tokio::fs::metadata(path).await.ok().filter(|m| m.is_file())?;
        Some(ToSend { path: path.to_path_buf(), rel, remote, stamp: stamp_of(&meta), last: false })
    }

    /// Sends one file; also returns whether that went well (it did, too, when
    /// there was nothing to send).
    async fn send(&self, file: ToSend) -> (ToSend, bool) {
        // The debounced FS event tells us the user JUST touched this file.
        // Any prior mtime guard here silently dropped edits under two very
        // common conditions:
        //   1. Client clock behind the server: local mtime <= remote mtime
        //      for content the user actually just changed, so the upload
        //      was skipped with no log entry and no counter bump — the
        //      user sees state=watching and thinks it's synced.
        //   2. Editors that preserve mtime (cp -p, IDE refactor tools):
        //      body changes but mtime stays equal, tripping the `<=`
        //      branch again.
        // Trust the watcher's event and just upload — sftp_upload_file
        // itself is a no-op on the byte level (TRUNCATE + write) so this
        // is cheap when the file truly didn't change.
        let sent = sftp_upload_file(self.sftp, self.uploads, &file.path, &file.remote, false).await;
        let went = sent.is_ok();
        match sent {
            Ok(Sent::LinkKept) => self.log("warn", "link-kept", Some(file.rel.clone()), Some(LINK_KEPT.into())),
            Ok(Sent::Yes) => {
                self.note(|s| {
                    s.uploaded = s.uploaded.saturating_add(1);
                    s.last_event_ms = now_ms();
                })
                .await;
                self.log("info", "upload", Some(file.rel.clone()), Some(format!("{} bytes", file.stamp.0)));
            }
            Err(e) if file.last => {
                self.note(|s| s.failed = s.failed.saturating_add(1)).await;
                self.log("error", "upload-fail", Some(file.rel.clone()), Some(e));
            }
            Err(e) => {
                let again = format!("{e} (one more try in {} seconds)", Held::AGAIN.as_secs());
                self.log("warn", "upload-fail", Some(file.rel.clone()), Some(again));
            }
        }
        (file, went)
    }

    /// One of a batch's files is done. What was sent is known now; what wasn't
    /// goes into `held` for its last try, and after that waits to be named again.
    async fn sent(
        &self,
        (file, went): (ToSend, bool),
        names: &mut HashSet<String>,
        known: &mut HashMap<String, Stamp>,
        held: &mut Held,
    ) {
        names.remove(&fold_case(&file.rel));
        if went {
            known.insert(file.rel, file.stamp);
        } else {
            self.notes.unchanged.take(&file.path);
            if !file.last {
                // So it still waits.
                let now = Instant::now();
                held.waiting.insert(file.path, Hold { since: now, was: file.stamp, look: now + Held::AGAIN, failed: true });
                return;
            }
        }
        self.fewer_wait(1).await;
    }

    /// Apply a single debounced FS event. Because the debouncer collapses
    /// bursts, we only care about the *current* state of the path: still
    /// present → upload (overwrites), gone → delete on remote.
    ///
    /// `arrived`: it was made, or moved there (see `Notes`).
    ///
    /// Returns more paths to handle the same way: the entries of a directory
    /// that was new to the server, or came to stand where another one was, or
    /// `path` itself when it is a file now. An error means the mirror can't go
    /// on (the folder it mirrors is gone, see `local_root_present`).
    async fn process_event(
        &self,
        links: &mut LinksHere,
        known: &mut HashMap<String, Stamp>,
        held: &mut Held,
        path: &Path,
        arrived: bool,
    ) -> Result<Vec<PathBuf>, String> {
        let Watched { local_root, spec, filter, sftp, .. } = *self;
        // Skips — apply BEFORE we look at metadata so we don't even stat
        // huge dirs like node_modules.
        let rel = self.rel_of(path);
        if rel.is_empty() || filter.skips(&rel, false) { return Ok(Vec::new()); }
        // Links are left out, as in the first sync, with what is behind them.
        if links.leave_alone(local_root, &rel).await { return Ok(Vec::new()); }
        let remote = match local_to_remote(path, local_root, &spec.remote) { Some(r) => r, None => return Ok(Vec::new()) };

        match tokio::fs::metadata(path).await {
            Ok(meta) if meta.is_dir() => {
                // The patterns name a directory with its "/" (`node_modules/`).
                if filter.skips(&rel, true) { return Ok(Vec::new()); }
                // On the server already: nothing to do, as a change inside it
                // comes with a path of its own. But a folder that was moved here
                // comes alone, and what is in it need not be what was in the one
                // that stood here before (a new build, say). Or a file in it was
                // saved at once, which made it there with that file only.
                let there = sftp.metadata(&remote).await.is_ok();
                if there && !arrived { return Ok(Vec::new()); }
                // Made there only when "Only these" takes all of it, as in the
                // first sync. The files in it it takes make it there anyway.
                if !there && filter.keeps(&rel, true) {
                    if let Err(e) = sftp_mkdir_p(sftp, &remote).await {
                        held.look = true;
                        let again = format!("{e} (what is in it is sent in {} seconds)", Held::AGAIN.as_secs());
                        self.log("warn", "mkdir-fail", Some(rel), Some(again));
                        return Ok(Vec::new());
                    }
                }
                // New to the server. A directory that was moved or renamed into
                // place is named by the watcher once, with nothing about what is
                // in it (and one that fills up right after it was made can be
                // ahead of the watcher), so its entries get their turn next.
                let mut entries = Vec::new();
                for (entry, is_dir) in dir_entries(path).await {
                    let rel = self.rel_of(&entry);
                    if rel.is_empty() || filter.skips(&rel, false) { continue; }
                    // A file the watcher is yet to tell of may be half written.
                    // (Of a folder it may only say that something in it changed.)
                    if !is_dir && self.notes.untold.has(&entry) { continue; }
                    if there {
                        // Not what is as the mirror last had it, and its folders
                        // are looked into the same way.
                        let Ok(meta) = tokio::fs::metadata(&entry).await else { continue };
                        if meta.is_dir() {
                            self.notes.arrivals.add(&entry);
                        } else if known.get(&rel) == Some(&stamp_of(&meta)) {
                            continue;
                        }
                    }
                    entries.push(entry);
                }
                return Ok(entries);
            }
            // It came to be a file only since `batch` looked, which sends those.
            Ok(meta) if meta.is_file() && filter.keeps(&rel, false) => return Ok(vec![path.to_path_buf()]),
            Ok(_) => { /* a file "Only these" doesn't take, something special — skip */ }
            Err(ref e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Local path is gone → remove on remote (or soft-delete). ONLY
                // NotFound counts as "deleted"; every other io::ErrorKind is a
                // transient / environmental failure (Windows Defender share-lock
                // during atomic-save, OneDrive/Dropbox placeholder briefly
                // unhydrated, network-drive blip, EACCES from a rootful docker
                // remapping ownership) and would trigger a real remote delete
                // if we lumped them together — an unrecoverable hard-rm when
                // spec.soft_delete=false.
                //
                // And only while the mirrored folder itself is there: without
                // it, everything in it reads as gone (see local_root_present).
                if !local_root_present(local_root).await {
                    return Err(LOCAL_ROOT_GONE.into());
                }
                self.gone(known, rel).await;
            }
            Err(e) => {
                // Non-NotFound metadata error — log and skip. The next watcher
                // event (retry after the AV lock releases, placeholder hydrates,
                // network mount recovers) will re-attempt without turning a
                // transient failure into a destructive remote delete.
                self.log("warn", "stat-fail", Some(rel), Some(e.to_string()));
            }
        }
        Ok(Vec::new())
    }

    /// Deletes on the server what is gone here, or moves it to the trash there.
    async fn gone(&self, known: &mut HashMap<String, Stamp>, rel: String) {
        let Watched { spec, filter, sftp, .. } = *self;
        let remote = self.there(&rel);
        known.remove(&rel);
        let mut trash = self.trash.lock().await;
        if path_to(&rel).any(|path| trash.whole.contains(path)) { return; }
        // What it was went with it. What the server has there says whether the
        // mirror takes it: a pattern may name folders only.
        let is_dir = match sftp.symlink_metadata(&remote).await {
            Ok(attr) => match attr.file_type() {
                FileType::Dir => Some(true),
                FileType::File => Some(false),
                _ => None,
            },
            // Nothing there to delete.
            Err(e) if is_no_such_file(&e) => return,
            // It may be a folder that holds what this mirror doesn't copy, and
            // the trash takes it whole. (A delete for good finds out by itself.)
            Err(e) if spec.soft_delete && no_answer(&e) => {
                self.note(|s| s.failed = s.failed.saturating_add(1)).await;
                self.log("warn", "delete-fail", Some(rel), Some(format!("The server didn't answer: {}", sftp_reason(&e))));
                return;
            }
            Err(_) => None,
        };
        if is_dir != Some(false) {
            let below = format!("{rel}/");
            known.retain(|file, _| !file.starts_with(&below));
        }
        if !may_delete(filter, &rel, is_dir) { return; }
        let is_dir = is_dir == Some(true);
        let res = if spec.soft_delete {
            // A folder goes whole, so only one that is all the mirror's: what it
            // doesn't copy stays where it is, as with deletes for good (RMDIR
            // takes an empty folder only). Its files the mirror copied come with
            // paths of their own when they were deleted here too.
            let other = if is_dir { not_copied_inside(sftp, &spec.remote, &remote, filter, self.folders_at_once).await } else { None };
            match other {
                Some(other) => Err(format!("Kept on the server: it holds {}, which this mirror doesn't copy.", other)),
                None => trash.take(sftp, spec.remote.trim_end_matches('/'), &rel, is_dir).await.map(|place| Some(format!("to {}", place))),
            }
        } else {
            sftp_hard_delete(sftp, &remote).await.map(|()| None)
        };
        match res {
            Ok(place) => {
                self.note(|s| {
                    s.deleted = s.deleted.saturating_add(1);
                    s.last_event_ms = now_ms();
                })
                .await;
                self.log("info", if spec.soft_delete { "soft-delete" } else { "delete" }, Some(rel), place);
            }
            Err(e) => {
                self.note(|s| s.failed = s.failed.saturating_add(1)).await;
                self.log("warn", "delete-fail", Some(rel), Some(e));
            }
        }
    }
}

#[cfg(test)]
mod first_sync_tests {
    use super::*;

    /// The first sync has passed a file when it is edited: nothing watches yet.
    #[tokio::test]
    async fn edits_made_during_the_first_sync_are_found_after_it() {
        let root = std::env::temp_dir().join(format!("submarine-mirror-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("node_modules")).unwrap();
        for (name, text) in [("same.txt", "a"), ("sub/edited.txt", "old"), ("gone.txt", "x"), ("node_modules/skip.js", "1")] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let filter = Filter { only: Vec::new(), skip: vec![Pattern::new("node_modules/").unwrap().unwrap()] };
        let mut known = local_files(&root, &filter).await;
        assert_eq!(known.len(), 3, "{known:?}");
        std::fs::write(root.join("sub/edited.txt"), "a longer one").unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        std::fs::write(root.join("node_modules/skip.js"), "changed").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        // One the sync itself brought is no edit.
        std::fs::write(root.join("fetched.txt"), "from the server").unwrap();
        known.insert("fetched.txt".into(), stamp_of(&std::fs::metadata(root.join("fetched.txt")).unwrap()));
        assert_eq!(changed_since(&known, &local_files(&root, &filter).await), ["new.txt", "sub/edited.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh_sftp::protocol::{Attrs, Status};
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex as StdMutex;

    /// What a path is on the test server.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Node {
        Dir,
        File,
        /// A symbolic link; `links` says where it points.
        Link,
    }
    use Node::*;

    /// The time of everything on the test server. Files are all empty.
    const SERVER_TIME: u32 = 1_000_000_000;

    fn attrs_of(node: Node) -> FileAttributes {
        let mode = match node {
            Dir => 0o040755,
            File => 0o100644,
            Link => 0o120777,
        };
        FileAttributes { permissions: Some(mode), size: Some(0), mtime: Some(SERVER_TIME), ..Default::default() }
    }

    /// A server that answers the way OpenSSH on Linux does. MKDIR of a
    /// directory that is there, REMOVE of a directory and RMDIR of one that
    /// is not empty all get a bare "Failure".
    struct Server {
        tree: Arc<StdMutex<BTreeMap<String, Node>>>,
        links: HashMap<String, String>,
        /// REMOVE of these is refused with "Permission denied".
        remove_denied: HashSet<String>,
        /// Listing these is refused with "Permission denied".
        list_denied: Arc<StdMutex<HashSet<String>>>,
        /// Every request, as "OP path", with " refused" added when it was.
        log: Arc<StdMutex<Vec<String>>>,
        /// The folders open for listing, and whether they have been sent.
        listing: HashMap<String, bool>,
        /// The most that were open and not sent yet at one time.
        most_listing: Arc<AtomicUsize>,
    }

    fn ok(id: u32) -> Status {
        Status { id, status_code: StatusCode::Ok, error_message: "Ok".into(), language_tag: "en-US".into() }
    }

    impl Server {
        fn node(&self, path: &str) -> Option<Node> {
            self.tree.lock().unwrap().get(path).copied()
        }

        fn answer<T>(&self, op: &str, path: &str, result: Result<T, StatusCode>) -> Result<T, StatusCode> {
            let refused = if result.is_err() { " refused" } else { "" };
            self.log.lock().unwrap().push(format!("{} {}{}", op, path, refused));
            result
        }

        fn attrs(&self, id: u32, path: &str, follow: bool) -> Result<Attrs, StatusCode> {
            let mut node = self.node(path);
            if follow && node == Some(Link) {
                node = self.links.get(path).and_then(|target| self.node(target));
            }
            Ok(Attrs { id, attrs: attrs_of(node.ok_or(StatusCode::NoSuchFile)?) })
        }
    }

    impl russh_sftp::server::Handler for Server {
        type Error = StatusCode;

        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.answer("STAT", &path, self.attrs(id, &path, true))
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.answer("LSTAT", &path, self.attrs(id, &path, false))
        }

        async fn opendir(&mut self, id: u32, path: String) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            if self.node(&path) != Some(Dir) {
                return Err(StatusCode::NoSuchFile);
            }
            if self.list_denied.lock().unwrap().contains(&path) {
                return Err(StatusCode::PermissionDenied);
            }
            self.listing.insert(path.clone(), false);
            self.most_listing.fetch_max(self.listing.values().filter(|sent| !**sent).count(), Ordering::SeqCst);
            Ok(russh_sftp::protocol::Handle { id, handle: path })
        }

        async fn readdir(&mut self, id: u32, handle: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            let sent = self.listing.get_mut(&handle).ok_or(StatusCode::Failure)?;
            if *sent {
                return Err(StatusCode::Eof);
            }
            *sent = true;
            let below = format!("{}/", handle);
            let files = self.tree.lock().unwrap().iter().filter_map(|(path, node)| {
                let name = path.strip_prefix(&below).filter(|name| !name.contains('/'))?;
                Some(russh_sftp::protocol::File::new(name, attrs_of(*node)))
            }).collect();
            Ok(russh_sftp::protocol::Name { id, files })
        }

        async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
            self.listing.remove(&handle);
            Ok(ok(id))
        }

        async fn mkdir(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, StatusCode> {
            let parent = path.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
            let result = if !parent.is_empty() && self.node(parent) != Some(Dir) {
                Err(StatusCode::NoSuchFile)
            } else if self.node(&path).is_some() {
                Err(StatusCode::Failure)
            } else {
                self.tree.lock().unwrap().insert(path.clone(), Dir);
                Ok(ok(id))
            };
            self.answer("MKDIR", &path, result)
        }

        async fn remove(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
            let result = match self.node(&path) {
                _ if self.remove_denied.contains(&path) => Err(StatusCode::PermissionDenied),
                Some(Dir) => Err(StatusCode::Failure),
                Some(_) => {
                    self.tree.lock().unwrap().remove(&path);
                    Ok(ok(id))
                }
                None => Err(StatusCode::NoSuchFile),
            };
            self.answer("REMOVE", &path, result)
        }

        async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
            let below = format!("{}/", path);
            let has_entries = self.tree.lock().unwrap().keys().any(|key| key.starts_with(&below));
            let result = match self.node(&path) {
                Some(Dir) if has_entries => Err(StatusCode::Failure),
                Some(Dir) => {
                    self.tree.lock().unwrap().remove(&path);
                    Ok(ok(id))
                }
                // "Not a directory" comes back as "No such file" too.
                Some(_) | None => Err(StatusCode::NoSuchFile),
            };
            self.answer("RMDIR", &path, result)
        }

        // For reading only: a file here has nothing in it.
        async fn open(
            &mut self,
            id: u32,
            filename: String,
            _pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            let result = match self.node(&filename) {
                Some(File) => Ok(russh_sftp::protocol::Handle { id, handle: filename.clone() }),
                Some(_) => Err(StatusCode::Failure),
                None => Err(StatusCode::NoSuchFile),
            };
            self.answer("OPEN", &filename, result)
        }

        async fn read(&mut self, _id: u32, _handle: String, _offset: u64, _len: u32) -> Result<russh_sftp::protocol::Data, StatusCode> {
            Err(StatusCode::Eof)
        }

        // The times a file is given; the tree keeps its own.
        async fn setstat(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, StatusCode> {
            let result = if self.node(&path).is_some() { Ok(ok(id)) } else { Err(StatusCode::NoSuchFile) };
            self.answer("SETSTAT", &path, result)
        }
    }

    /// A server over `entries` (path, what it is) with `links` (link, what
    /// it points to), and a client connected to it.
    struct Lab {
        sftp: SftpSession,
        tree: Arc<StdMutex<BTreeMap<String, Node>>>,
        log: Arc<StdMutex<Vec<String>>>,
        list_denied: Arc<StdMutex<HashSet<String>>>,
        most_listing: Arc<AtomicUsize>,
    }

    impl Lab {
        async fn new(entries: &[(&str, Node)], links: &[(&str, &str)], remove_denied: &[&str]) -> Lab {
            let tree = Arc::new(StdMutex::new(
                entries.iter().map(|(path, node)| (path.to_string(), *node)).collect::<BTreeMap<_, _>>(),
            ));
            let log = Arc::new(StdMutex::new(Vec::new()));
            let list_denied = Arc::new(StdMutex::new(HashSet::new()));
            let most_listing = Arc::new(AtomicUsize::new(0));
            let (client, server) = tokio::io::duplex(64 * 1024);
            let handler = Server {
                tree: Arc::clone(&tree),
                links: links.iter().map(|(from, to)| (from.to_string(), to.to_string())).collect(),
                remove_denied: remove_denied.iter().map(|path| path.to_string()).collect(),
                list_denied: Arc::clone(&list_denied),
                log: Arc::clone(&log),
                listing: HashMap::new(),
                most_listing: Arc::clone(&most_listing),
            };
            russh_sftp::server::run(server, handler).await;
            let sftp = SftpSession::new(client).await.unwrap();
            Lab { sftp, tree, log, list_denied, most_listing }
        }

        fn left(&self) -> Vec<String> {
            self.tree.lock().unwrap().keys().cloned().collect()
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// What was asked about one path at a time.
        fn stats(&self) -> Vec<String> {
            self.log().into_iter().filter(|line| line.starts_with("STAT ")).collect()
        }
    }

    #[tokio::test]
    async fn transfers_that_need_the_same_new_folder_all_get_it() {
        let lab = Lab::new(&[("/srv", Dir)], &[], &[]).await;
        // The first sync runs its transfers several at a time. Each one asks
        // whether its folders are there and makes the missing ones, so two
        // can both find "/srv/site" missing and both try to make it.
        let made = tokio::join!(
            sftp_mkdir_p(&lab.sftp, "/srv/site/a"),
            sftp_mkdir_p(&lab.sftp, "/srv/site/b"),
            sftp_mkdir_p(&lab.sftp, "/srv/site/a/deep"),
            sftp_mkdir_p(&lab.sftp, "/srv/site"),
        );
        assert_eq!(made, (Ok(()), Ok(()), Ok(()), Ok(())));
        assert_eq!(lab.left(), ["/srv", "/srv/site", "/srv/site/a", "/srv/site/a/deep", "/srv/site/b"]);
        // The race did happen here: the server refused a MKDIR for a folder
        // another transfer had just made.
        assert!(lab.log().iter().any(|line| line == "MKDIR /srv/site refused"), "{:?}", lab.log());
    }

    // Each upload comes through here, once per level of the path as it was:
    // at 100 ms and depth 5, half a second a file before anything moved.
    #[tokio::test]
    async fn a_folder_that_is_there_takes_one_question() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/a", Dir), ("/srv/a/b", Dir), ("/srv/a/b/c", Dir)], &[], &[]).await;
        sftp_mkdir_p(&lab.sftp, "/srv/a/b/c").await.unwrap();
        assert_eq!(lab.stats(), ["STAT /srv/a/b/c"]);
    }

    // From the top down, every level was asked for, and a server that doesn't show
    // the ones above the login's own folder ended it there.
    #[tokio::test]
    async fn new_folders_are_made_from_the_one_above_them_that_is_there() {
        let lab = Lab::new(&[("/srv/www", Dir), ("/srv/www/a", Dir)], &[], &[]).await;
        sftp_mkdir_p(&lab.sftp, "/srv/www/a/b/c/").await.unwrap();
        assert_eq!(lab.log(), ["STAT /srv/www/a/b/c refused", "STAT /srv/www/a/b refused", "STAT /srv/www/a", "MKDIR /srv/www/a/b", "MKDIR /srv/www/a/b/c"]);
        assert_eq!(lab.left(), ["/srv/www", "/srv/www/a", "/srv/www/a/b", "/srv/www/a/b/c"]);

        // No answer isn't a no, and four minutes for each level is long.
        let disk = Disk::default();
        disk.silent.lock().unwrap().insert("/srv/new/sub".into());
        let why = sftp_mkdir_p(&disk.connect().await, "/srv/new/sub").await.unwrap_err();
        assert!(why.starts_with("The server didn't answer: "), "{why}");
        assert!(disk.folders.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_folder_that_cannot_be_made_is_still_an_error() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/file", File)], &[], &[]).await;
        let err = sftp_mkdir_p(&lab.sftp, "/srv/file/sub/deeper").await.unwrap_err();
        assert!(err.starts_with("mkdir /srv/file/sub:"), "{}", err);
        assert_eq!(lab.left(), ["/srv", "/srv/file"]);
    }

    #[tokio::test]
    async fn a_hard_delete_takes_a_file_a_link_and_an_empty_folder() {
        let lab = Lab::new(
            &[("/srv", Dir), ("/srv/f.txt", File), ("/srv/empty", Dir), ("/srv/kept", Dir), ("/srv/kept/x", File), ("/srv/link", Link)],
            &[("/srv/link", "/srv/kept")],
            &[],
        )
        .await;
        for target in ["/srv/f.txt", "/srv/empty", "/srv/link", "/srv/never-there"] {
            assert_eq!(sftp_hard_delete(&lab.sftp, target).await, Ok(()), "{}", target);
        }
        // The link went, not the folder it pointed to.
        assert_eq!(lab.left(), ["/srv", "/srv/kept", "/srv/kept/x"]);
    }

    #[tokio::test]
    async fn a_folder_that_still_has_something_in_it_stays() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/site", Dir), ("/srv/site/theirs.txt", File)], &[], &[]).await;
        let err = sftp_hard_delete(&lab.sftp, "/srv/site").await.unwrap_err();
        assert!(err.starts_with("rmdir /srv/site:"), "{}", err);
        assert_eq!(lab.left(), ["/srv", "/srv/site", "/srv/site/theirs.txt"]);
        // Nothing in it was asked about, let alone removed.
        assert!(lab.log().iter().all(|line| !line.contains("theirs")), "{:?}", lab.log());
    }

    #[tokio::test]
    async fn a_file_the_server_will_not_remove_is_reported_as_that() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/locked.txt", File)], &[], &["/srv/locked.txt"]).await;
        let err = sftp_hard_delete(&lab.sftp, "/srv/locked.txt").await.unwrap_err();
        assert!(err.starts_with("rm /srv/locked.txt:") && err.contains("Permission denied"), "{}", err);
        assert_eq!(lab.left(), ["/srv", "/srv/locked.txt"]);
        // A file is not tried as a folder.
        assert!(lab.log().iter().all(|line| !line.starts_with("RMDIR")), "{:?}", lab.log());
    }

    #[tokio::test]
    async fn a_mirrored_folder_that_is_gone_is_told_apart_from_deleted_files() {
        let dir = std::env::temp_dir().join(format!("submarine-mirror-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("file.txt"), b"x").unwrap();
        assert!(local_root_present(&dir).await);
        // A file in it going away doesn't make the folder gone.
        std::fs::remove_file(dir.join("file.txt")).unwrap();
        assert!(local_root_present(&dir).await);
        // A file where the folder was is no folder to mirror.
        assert!(!local_root_present(&dir.join("sub").join("missing")).await);
        std::fs::write(dir.join("plain"), b"x").unwrap();
        assert!(!local_root_present(&dir.join("plain")).await);
        // Renamed away: gone, under the name the mirror knows.
        let moved = dir.with_extension("moved");
        let _ = std::fs::remove_dir_all(&moved);
        std::fs::rename(&dir, &moved).unwrap();
        assert!(!local_root_present(&dir).await);
        let _ = std::fs::remove_dir_all(&moved);
    }

    #[tokio::test]
    async fn the_entries_of_a_folder_leave_its_links_out() {
        let dir = std::env::temp_dir().join(format!("submarine-mirror-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("f.txt"), b"x").unwrap();
        // A link back to the folder it is in: followed, it would never end.
        // (A junction on Windows, which needs no special rights to make.)
        let link = dir.join("loop");
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&dir, &link);
        #[cfg(windows)]
        let _ = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(&link).arg(&dir).output();
        assert!(std::fs::symlink_metadata(&link).is_ok(), "the link for this test could not be made");

        let mut names: Vec<String> =
            dir_entries(&dir).await.iter().map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["f.txt", "sub"]);
        assert!(dir_entries(&dir.join("not-there")).await.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_deleted_folder_goes_once_what_was_in_it_is_handled_first() {
        // One path per deleted entry, in the order they happened to arrive.
        let mut batch: Vec<PathBuf> =
            ["gone", "gone/inner/b.txt", "keep/new.txt", "gone/a.txt", "gone/inner"].iter().map(PathBuf::from).collect();
        deepest_first(&mut batch);
        let order: Vec<String> = batch.iter().map(|path| path.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(order, ["gone/inner/b.txt", "keep/new.txt", "gone/a.txt", "gone/inner", "gone"]);

        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/gone", Dir),
                ("/srv/gone/a.txt", File),
                ("/srv/gone/inner", Dir),
                ("/srv/gone/inner/b.txt", File),
                ("/srv/keep", Dir),
            ],
            &[],
            &[],
        )
        .await;
        for rel in order.iter().filter(|rel| rel.starts_with("gone")) {
            assert_eq!(sftp_hard_delete(&lab.sftp, &format!("/srv/{}", rel)).await, Ok(()), "{}", rel);
        }
        assert_eq!(lab.left(), ["/srv", "/srv/keep"]);
    }

    #[test]
    fn shell_sync_remote_rel_takes_a_place_below_the_home_folder() {
        assert_eq!(shell_sync_remote_rel(".zshrc").unwrap(), ".zshrc");
        assert_eq!(shell_sync_remote_rel("~/.zshrc").unwrap(), ".zshrc");
        assert_eq!(shell_sync_remote_rel(" ~/.config//fish/ ").unwrap(), ".config/fish");
        assert_eq!(shell_sync_remote_rel("./.config/./nvim").unwrap(), ".config/nvim");
        assert_eq!(shell_sync_remote_rel(".config\\nvim").unwrap(), ".config/nvim");
        // The home folder itself.
        assert_eq!(shell_sync_remote_rel("~").unwrap(), "");
        assert_eq!(shell_sync_remote_rel("~/").unwrap(), "");
        assert_eq!(shell_sync_remote_rel("").unwrap(), "");
    }

    #[test]
    fn shell_sync_remote_rel_refuses_to_leave_the_home_folder() {
        for typed in ["/etc/profile", "~//etc/x", "\\etc\\x", "../.zshrc", "~/../x", ".config/../../x", "~root/.zshrc"] {
            assert!(shell_sync_remote_rel(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn shell_sync_join_puts_a_path_below_the_home_folder() {
        assert_eq!(shell_sync_join("/home/alice", ".zshrc"), "/home/alice/.zshrc");
        assert_eq!(shell_sync_join("/home/alice/", ".zshrc"), "/home/alice/.zshrc");
        assert_eq!(shell_sync_join("/home/alice", ""), "/home/alice");
        // An account that only has SFTP may start in "/".
        assert_eq!(shell_sync_join("/", ".zshrc"), "/.zshrc");
        assert_eq!(shell_sync_join("/", ""), "/");
    }

    #[test]
    fn shell_sync_local_files_lists_files_and_leaves_private_ones_alone() {
        let root = std::env::temp_dir().join(format!("sub-shellsync-{}", now_ms()));
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::create_dir_all(root.join(".git").join("objects")).unwrap();
        std::fs::write(root.join("top"), b"1").unwrap();
        std::fs::write(root.join("a").join("b").join("deep"), b"2").unwrap();
        std::fs::write(root.join(".git").join("objects").join("x"), b"3").unwrap();
        std::fs::write(root.join("a").join(".zsh_history"), b"4").unwrap();
        let mut out = Vec::new();
        shell_sync_local_files(&root, &root, &mut out, &mut 0).unwrap();
        let mut seen: Vec<String> = out.into_iter().map(|f| match f {
            ShellSyncFound::File(_, rel) => rel,
            ShellSyncFound::Private(_, rel, why) => format!("{rel} ({why})"),
        }).collect();
        seen.sort();
        // The .git folder is one entry, not walked.
        assert_eq!(seen, [".git (git history)", "a/.zsh_history (command history)", "a/b/deep", "top"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn shell_sync_private_knows_keys_credentials_and_history() {
        let p = |path: &str| shell_sync_private(&path.split('/').map(String::from).collect::<Vec<_>>());
        for (path, why) in [
            ("home/u/.ssh/config", "keys or credentials"),
            ("home/u/.SSH/id_rsa", "keys or credentials"),
            ("dotfiles/.git/HEAD", "git history"),
            ("home/u/.gnupg/pubring.kbx", "keys or credentials"),
            ("home/u/.aws/credentials", "keys or credentials"),
            ("home/u/.config/gh/hosts.yml", "keys or credentials"),
            ("home/u/.local/share/keyrings/login.keyring", "keys or credentials"),
            ("keys/id_ed25519", "keys or credentials"),
            ("certs/server.pem", "keys or credentials"),
            ("home/u/.netrc", "keys or credentials"),
            ("app/.env.local", "keys or credentials"),
            ("home/u/.zsh_history", "command history"),
            ("home/u/.local/share/fish/fish_history", "command history"),
        ] {
            assert_eq!(p(path), Some(why), "{path}");
        }
        for path in ["home/u/.zshrc", "home/u/.config/nvim/init.lua", "keys/id_ed25519.pub", "home/u/.config/fish/config.fish", "home/u/.gitconfig"] {
            assert_eq!(p(path), None, "{path}");
        }
        // On the server: nothing into .ssh (authorized_keys), nor the backups.
        assert_eq!(shell_sync_private_rel(".ssh/authorized_keys"), Some("keys or credentials"));
        assert_eq!(shell_sync_private_rel(".submarine-trash/shell-1/.zshrc"), Some("backups"));
        assert_eq!(shell_sync_private_rel(".config/fish/config.fish"), None);
    }

    #[tokio::test]
    async fn shell_sync_inspect_finds_crlf_and_private_keys() {
        let dir = std::env::temp_dir().join(format!("sub-shellsync-i-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let check = |name: &str, body: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            (path, body.len() as u64)
        };
        let (unix, n) = check("unix", b"alias ll='ls -l'\nexport A=1\n");
        assert_eq!(shell_sync_inspect(&unix, n).await, (false, false));
        let (dos, n) = check("dos", b"alias ll='ls -l'\r\nexport A=1\r\n");
        assert_eq!(shell_sync_inspect(&dos, n).await, (true, false));
        let (binary, n) = check("binary", b"\x00\x01\r\n\x02");
        assert_eq!(shell_sync_inspect(&binary, n).await, (false, false));
        let (key, n) = check("rc", b"export X=1\n-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n");
        assert_eq!(shell_sync_inspect(&key, n).await, (false, true));
        let (ppk, n) = check("k", b"PuTTY-User-Key-File-3: ssh-ed25519\n");
        assert_eq!(shell_sync_inspect(&ppk, n).await, (false, true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A server with one more folder in every folder, for ever.
    #[derive(Default)]
    struct Endless {
        open: HashMap<String, bool>,
        next: u32,
    }

    impl russh_sftp::server::Handler for Endless {
        type Error = StatusCode;

        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }

        async fn opendir(&mut self, id: u32, _path: String) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            self.next += 1;
            let handle = format!("h{}", self.next);
            self.open.insert(handle.clone(), false);
            Ok(russh_sftp::protocol::Handle { id, handle })
        }

        async fn readdir(&mut self, id: u32, handle: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            let sent = self.open.get_mut(&handle).ok_or(StatusCode::Failure)?;
            if *sent {
                return Err(StatusCode::Eof);
            }
            *sent = true;
            let attrs = FileAttributes { permissions: Some(0o040755), ..Default::default() };
            Ok(russh_sftp::protocol::Name { id, files: vec![russh_sftp::protocol::File::new("d", attrs)] })
        }

        async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
            self.open.remove(&handle);
            Ok(ok(id))
        }

        async fn mkdir(&mut self, id: u32, _path: String, _attrs: FileAttributes) -> Result<Status, StatusCode> {
            Ok(ok(id))
        }

        async fn stat(&mut self, id: u32, _path: String) -> Result<Attrs, StatusCode> {
            Ok(Attrs { id, attrs: attrs_of(Dir) })
        }
    }

    // Followed by recursion, this tree overflowed the worker's stack and took
    // the whole app with it.
    #[tokio::test]
    async fn a_tree_without_end_is_refused_not_followed() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(server, Endless::default()).await;
        let sftp = SftpSession::new(client).await.unwrap();
        let (mut tree, mut scanned, mut dirs) = (RemoteTree::default(), 0, HashSet::new());
        let filter = Filter::default();
        let walk = walk_remote(&sftp, "/srv", "/srv", &filter, &mut tree, &mut scanned, &mut dirs, Tidy::default());
        let err = tokio::time::timeout(Duration::from_secs(30), walk).await.expect("the walk ended").unwrap_err();
        let too_deep = format!("the server's folders nest deeper than {} levels", crate::DOWNLOAD_DIR_MAX_DEPTH);
        assert_eq!(err, too_deep);
        assert_eq!(dirs.len(), crate::DOWNLOAD_DIR_MAX_DEPTH + 1);
        // Nor into the trash, where it goes in parts: this server moves nothing.
        let mut trash = Trash::default();
        let take = trash.take(&sftp, "/srv", "d", true);
        let err = tokio::time::timeout(Duration::from_secs(30), take).await.expect("it ended").unwrap_err();
        assert_eq!(err, too_deep);
    }

    #[test]
    fn a_remote_walk_ends_on_any_of_its_limits() {
        assert!(walk_refused(crate::DOWNLOAD_DIR_MAX_DEPTH, WALK_MAX_ENTRIES, WALK_MAX_PATH_BYTES).is_none());
        assert!(walk_refused(crate::DOWNLOAD_DIR_MAX_DEPTH + 1, 0, 0).is_some());
        assert!(walk_refused(0, WALK_MAX_ENTRIES + 1, 0).is_some());
        assert!(walk_refused(0, 0, WALK_MAX_PATH_BYTES + 1).is_some());
    }

    #[tokio::test]
    async fn the_local_walk_finds_the_whole_tree() {
        let root = std::env::temp_dir().join(format!("sub-mirror-walk-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::write(root.join("top.txt"), b"1").unwrap();
        std::fs::write(root.join("a/b/deep.txt"), b"22").unwrap();
        std::fs::write(root.join("node_modules/x/skip.txt"), b"3").unwrap();
        let lab = Lab::new(&[("/srv", Dir)], &[], &[]).await;
        let (mut out, mut total, mut seen, mut scanned, mut dirs) = (Vec::new(), 0, HashSet::new(), 0, Vec::new());
        walk_local(&root, &root, "/srv", &Filter::default(), &lab.sftp, "local", &mut RemoteTree::default(), &mut out, &mut total, &mut seen, &mut scanned, &mut dirs, Tidy::default())
            .await
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let mut found: Vec<(String, u64, String)> = out.into_iter().map(|e| (e.path, e.size, e.action)).collect();
        found.sort();
        let new = |path: &str, size: u64| (path.to_string(), size, "upload-new".to_string());
        assert_eq!(found, [new("a/b/deep.txt", 2), new("top.txt", 1)]);
        dirs.sort();
        assert_eq!(dirs, ["a", "a/b", "empty"]);
        assert_eq!((total, scanned, seen.len()), (3, 2, 2));
    }

    /// What both walks would move, as the preview (`settle` false) or a real
    /// start sees it.
    async fn scan(lab: &Lab, root: &Path, settle: bool) -> Vec<(String, String)> {
        scan_of(lab, root, "/srv", settle).await
    }

    async fn scan_of(lab: &Lab, root: &Path, remote: &str, settle: bool) -> Vec<(String, String)> {
        let spec = spec_with(&[], &[], "both");
        scan_spec(lab, root, remote, &spec, Tidy { here: settle, there: settle }).await
    }

    /// A mirror of /srv with these patterns, this way.
    fn spec_with(includes: &[&str], excludes: &[&str], direction: &str) -> MirrorSpec {
        let list = |patterns: &[&str]| patterns.iter().map(|p| p.to_string()).collect();
        MirrorSpec {
            local: String::new(),
            remote: "/srv".into(),
            soft_delete: true,
            excludes: list(excludes),
            includes: list(includes),
            direction: direction.into(),
            conflict_resolution: "local".into(),
        }
    }

    /// What both walks would move for `spec`, as a run of it does.
    async fn scan_spec(lab: &Lab, root: &Path, remote: &str, spec: &MirrorSpec, tidy: Tidy) -> Vec<(String, String)> {
        let (filter, direction) = (Filter::new(spec).unwrap(), Direction::of(spec).unwrap());
        let (mut out, mut total, mut seen, mut scanned, mut tree) = (Vec::new(), 0, HashSet::new(), 0, RemoteTree::default());
        walk_remote(&lab.sftp, remote, remote, &filter, &mut tree, &mut scanned, &mut HashSet::new(), tidy)
            .await
            .unwrap();
        walk_local(root, root, remote, &filter, &lab.sftp, direction.conflict_mode(spec), &mut tree, &mut out, &mut total, &mut seen, &mut scanned, &mut Vec::new(), tidy)
            .await
            .unwrap();
        remote_only(&tree, &filter, &seen, &mut out, &mut total);
        one_way(direction, &mut out, &mut total);
        without_older_copies(&lab.sftp, root, remote, &mut tree, &seen, &mut out, &mut total).await;
        let mut found: Vec<(String, String)> = out.into_iter().map(|e| (e.path, e.action)).collect();
        found.sort();
        found
    }

    /// A folder for a test, removed by the test.
    fn scan_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("sub-mirror-{}-{}-{}", name, std::process::id(), now_ms()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A local file that compares as the same as the test server's copy.
    fn as_on_the_server(root: &Path, rel: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        filetime::set_file_mtime(&path, filetime::FileTime::from_unix_time(SERVER_TIME as i64, 0)).unwrap();
    }

    fn moved(path: &str, action: &str) -> (String, String) {
        (path.to_string(), action.to_string())
    }

    /// A link to the folder `to` at `at`: a junction on Windows, which needs
    /// no special rights there.
    fn link_folder(at: &Path, to: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd").args(["/D", "/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        }
    }

    // The mirror doesn't look behind a link here, so it doesn't know what is
    // there: the server's copies went over it all the same, as "new".
    #[tokio::test]
    async fn what_is_behind_a_link_here_stays_on_the_server() {
        let (root, elsewhere) = (scan_root("linkhere"), scan_root("elsewhere"));
        std::fs::write(elsewhere.join("x.txt"), "mine, edited").unwrap();
        link_folder(&root.join("uploads"), &elsewhere);
        link_folder(&root.join("only-here"), &elsewhere);
        let lab = Lab::new(
            &[("/srv", Dir), ("/srv/uploads", Dir), ("/srv/uploads/x.txt", File), ("/srv/uploads/new", Dir), ("/srv/uploads2.txt", File)],
            &[],
            &[],
        )
        .await;
        assert_eq!(scan(&lab, &root, false).await, [moved("uploads2.txt", "download-new")]);

        // And it's said, for a link the server has something behind.
        let mut tree = RemoteTree::default();
        let (filter, mut dirs) = (Filter::default(), HashSet::new());
        walk_remote(&lab.sftp, "/srv", "/srv", &filter, &mut tree, &mut 0, &mut dirs, Tidy::default()).await.unwrap();
        walk_local(&root, &root, "/srv", &filter, &lab.sftp, "local", &mut tree, &mut Vec::new(), &mut 0, &mut HashSet::new(), &mut 0, &mut Vec::new(), Tidy::default())
            .await
            .unwrap();
        assert_eq!(tree.left_there(), ["uploads"]);
        dirs.retain(|rel| !tree.links_here.cover(rel));
        assert!(dirs.is_empty(), "no folder is made through a link: {dirs:?}");
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(std::fs::read_to_string(elsewhere.join("x.txt")).unwrap(), "mine, edited");
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }

    #[tokio::test]
    async fn the_watcher_leaves_links_alone_also_when_they_go() {
        let (root, elsewhere) = (scan_root("watchlink"), scan_root("watched"));
        std::fs::write(elsewhere.join("x.txt"), "x").unwrap();
        link_folder(&root.join("uploads"), &elsewhere);
        let mut links = LinksHere::default();
        assert!(links.leave_alone(&root, "uploads").await, "a link that came while it watches");
        assert!(links.leave_alone(&root, "uploads/x.txt").await, "what is behind it");
        assert!(!links.leave_alone(&root, "uploads2.txt").await);
        // Deleted here: the server's folder of that name was never its copy.
        #[cfg(windows)]
        std::fs::remove_dir(root.join("uploads")).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(root.join("uploads")).unwrap();
        assert!(links.leave_alone(&root, "uploads").await, "the link went");
        assert!(links.leave_alone(&root, "uploads/x.txt").await);
        // A real folder in its place is the mirror's, and so is its end.
        std::fs::create_dir(root.join("uploads")).unwrap();
        assert!(!links.leave_alone(&root, "uploads").await);
        std::fs::remove_dir(root.join("uploads")).unwrap();
        assert!(!links.leave_alone(&root, "uploads").await);
        // Its folder can change its case before it goes, where that makes no other
        // folder of it.
        let mut links = LinksHere::new(folds_case(&root));
        std::fs::create_dir(root.join("Docs")).unwrap();
        link_folder(&root.join("Docs").join("uploads"), &elsewhere);
        assert!(links.leave_alone(&root, "Docs/uploads/x.txt").await);
        std::fs::rename(root.join("Docs"), root.join("docs")).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(root.join("docs/uploads")).unwrap();
        #[cfg(unix)]
        std::fs::remove_file(root.join("docs/uploads")).unwrap();
        assert_eq!(links.leave_alone(&root, "docs/uploads").await, links.folds);
        assert!(!links.leave_alone(&root, "docs").await);
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }

    #[test]
    fn a_link_here_is_known_by_any_case_its_folder_doesnt_tell_apart() {
        for folds in [false, true] {
            let mut links = LinksHere::new(folds);
            links.add("Docs/Link");
            assert!(links.cover("Docs/Link") && links.cover("Docs/Link/x.txt"));
            assert_eq!((links.cover("docs/link"), links.cover("docs/Link/x.txt")), (folds, folds));
            assert!(!links.cover("Docs") && !links.cover("Docs/Linked"));
        }
    }

    // Skipped without a word, they made a copy that lacks files read "Already
    // in sync". A folder with one in it isn't all copied either.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_name_this_device_cant_store_is_told() {
        let entries = [
            ("/srv", Dir),
            ("/srv/db", Dir),
            ("/srv/db/dump_03:00.sql", File),
            ("/srv/db/ok.sql", File),
            ("/srv/db/note:1.txt", File),
            ("/srv/aux", Dir),
            ("/srv/aux/in.sql", File),
        ];
        let lab = Lab::new(&entries, &[], &[]).await;
        let filter = Filter::new(&spec_with(&["*.sql"], &[], "both")).unwrap();
        let mut tree = RemoteTree::default();
        walk_remote(&lab.sftp, "/srv", "/srv", &filter, &mut tree, &mut 0, &mut HashSet::new(), Tidy::default()).await.unwrap();
        // A folder may hold files the patterns take; the note isn't one.
        assert_eq!(tree.left_there(), ["aux", "db/dump_03:00.sql"]);
        assert!(tree.found.contains_key("db/ok.sql") && !tree.found.keys().any(|rel| rel.contains(':')));
        assert_eq!(not_copied_inside(&lab.sftp, "/srv", "/srv/db", &Filter::default(), 1).await, Some("db/dump_03:00.sql".into()));
    }

    /// A file on `Disk`.
    #[derive(Clone, Debug, PartialEq, Default)]
    struct Kept {
        mode: u32,
        uid: u32,
        data: Vec<u8>,
        /// Where it leads, for a link.
        to: Option<String>,
    }

    /// A server that keeps files, for uploads. Its login is uid 1000 with a
    /// umask of 022, or root, the only one that may give files away.
    #[derive(Default, Clone)]
    struct Disk {
        files: Arc<StdMutex<BTreeMap<String, Kept>>>,
        /// The folders that were made (others are known by what is in them).
        folders: Arc<StdMutex<BTreeSet<String>>>,
        /// The time each file was given; 1970 without.
        times: Arc<StdMutex<HashMap<String, u32>>>,
        /// What it gives no answer about, as when each connection is busy.
        silent: Arc<StdMutex<HashSet<String>>>,
        /// What it doesn't let the login remove or move, nor a folder it is in. A
        /// Windows server does so with a file that a program has open.
        locked: HashSet<String>,
        /// What wasn't moved for that.
        kept: Arc<StdMutex<Vec<String>>>,
        /// Where the path of a link starts, for a login that is kept in its own
        /// folder: the link was made with other paths than the login sees.
        jail: String,
        /// Names that differ only in case are one to it.
        ignores_case: bool,
        /// A file that is read has no end.
        endless: bool,
        listing: HashMap<String, bool>,
        root: bool,
        /// The mode each new file was asked for.
        #[allow(clippy::type_complexity)]
        made: Arc<StdMutex<Vec<(String, Option<u32>)>>>,
        /// The files open now, and the most that were at one time.
        open: usize,
        most_open: Arc<AtomicUsize>,
        /// Its REALPATH doesn't look at links, as over FTP.
        plain: bool,
        /// The folders it was asked to list, and the files to read.
        lists: Arc<StdMutex<Vec<String>>>,
        reads: Arc<StdMutex<Vec<String>>>,
        /// What it lets nothing be renamed to.
        barred: Arc<StdMutex<HashSet<String>>>,
        /// It moves one file over another.
        overwrites: bool,
        /// What was renamed, by its old name.
        moves: Arc<StdMutex<Vec<String>>>,
        /// The modes its folders were given.
        modes: Arc<StdMutex<BTreeMap<String, u32>>>,
    }

    impl Disk {
        /// `path` without a link in it; `last`: nor one at its end.
        fn real(&self, path: &str, last: bool) -> String {
            let files = self.files.lock().unwrap();
            let mut at = String::new();
            let mut left: std::collections::VecDeque<String> = path.split('/').map(String::from).collect();
            for _ in 0..100 {
                let Some(part) = left.pop_front() else { break };
                match part.as_str() {
                    "" | "." => {}
                    ".." => at.truncate(at.rfind('/').unwrap_or(0)),
                    name => {
                        let next = format!("{at}/{name}");
                        match files.get(&next).and_then(|f| f.to.as_deref()) {
                            Some(to) if last || !left.is_empty() => {
                                if to.starts_with('/') {
                                    at = self.jail.clone();
                                }
                                to.split('/').rev().for_each(|part| left.push_front(part.into()));
                            }
                            _ => at = next,
                        }
                    }
                }
            }
            at
        }

        /// Unless the folder that `path` is to be in isn't there.
        fn parent_of(&self, id: u32, path: &str) -> Result<(), StatusCode> {
            let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
            self.attrs(id, parent, true).map(|_| ())
        }

        /// Unless it is silent about `path`.
        fn asked(&self, path: &str) -> Result<(), StatusCode> {
            if self.silent.lock().unwrap().contains(path) { Err(StatusCode::NoConnection) } else { Ok(()) }
        }

        fn attrs(&self, id: u32, path: &str, follow: bool) -> Result<Attrs, StatusCode> {
            let path = self.real(path, follow);
            let files = self.files.lock().unwrap();
            let below = format!("{path}/");
            let Some(file) = files.get(&path) else {
                let is_dir = path == "/srv" || self.folders.lock().unwrap().contains(&path) || files.keys().any(|k| k.starts_with(&below));
                return if is_dir { Ok(Attrs { id, attrs: attrs_of(Dir) }) } else { Err(StatusCode::NoSuchFile) };
            };
            let kind = if file.to.is_some() { 0o120000 } else { 0o100000 };
            let mtime = self.times.lock().unwrap().get(&path).copied().unwrap_or(0);
            let attrs = FileAttributes {
                permissions: Some(kind | file.mode),
                uid: Some(file.uid),
                gid: Some(file.uid),
                size: Some(file.data.len() as u64),
                mtime: Some(mtime),
                ..Default::default()
            };
            Ok(Attrs { id, attrs })
        }

        /// A connection to it.
        async fn connect(&self) -> SftpSession {
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, self.clone()).await;
            SftpSession::new(client).await.unwrap()
        }

        fn put(&self, path: &str, text: &str, time: u32) {
            self.files.lock().unwrap().insert(path.into(), Kept { mode: 0o640, uid: 1000, data: text.into(), to: None });
            self.times.lock().unwrap().insert(path.into(), time);
        }

        fn link(&self, path: &str, to: &str) {
            self.files.lock().unwrap().insert(path.into(), link_to(to));
        }

        /// Files in /srv with their own path for a text, and the folders they are in.
        fn stock(&self, names: &[&str]) {
            for name in names {
                self.put(&format!("/srv/{name}"), name, 100);
                self.folders.lock().unwrap().extend(path_to(name).filter(|folder| folder != name).map(|folder| format!("/srv/{folder}")));
            }
        }

        /// What is in the mirror's trash, as `1: path = text`: the first of its folders, the
        /// second, and so on.
        fn trash(&self) -> Vec<String> {
            let lines: Vec<String> = self.holds().iter().filter_map(|line| Some(line.strip_prefix("/srv/.submarine-trash/")?.to_string())).collect();
            let gos: BTreeSet<&str> = lines.iter().filter_map(|line| Some(line.split_once('/')?.0)).collect();
            let number = |go: &str| gos.iter().position(|name| *name == go).unwrap() + 1;
            let mut lines: Vec<String> = lines.iter().filter_map(|line| line.split_once('/')).map(|(go, rest)| format!("{}: {rest}", number(go))).collect();
            lines.sort();
            lines
        }

        /// What it holds but for the trash.
        fn holds_else(&self) -> Vec<String> {
            self.holds().into_iter().filter(|line| !line.starts_with("/srv/.submarine-trash/")).collect()
        }

        /// All of it, a line for each: `path = text`, or `path -> link`.
        fn holds(&self) -> Vec<String> {
            let line = |(path, file): (&String, &Kept)| match &file.to {
                Some(to) => format!("{path} -> {to}"),
                None => format!("{path} = {}", String::from_utf8_lossy(&file.data)),
            };
            self.files.lock().unwrap().iter().map(line).collect()
        }
    }

    impl russh_sftp::server::Handler for Disk {
        type Error = StatusCode;

        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }
        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.asked(&path)?;
            self.attrs(id, &path, true)
        }
        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.asked(&path)?;
            self.attrs(id, &path, false)
        }
        async fn realpath(&mut self, id: u32, path: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            let to = if self.plain { path } else { self.real(&path, true) };
            Ok(russh_sftp::protocol::Name { id, files: vec![russh_sftp::protocol::File::dummy(to)] })
        }
        async fn readlink(&mut self, id: u32, path: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            let path = self.real(&path, false);
            let to = self.files.lock().unwrap().get(&path).and_then(|f| f.to.clone()).ok_or(StatusCode::Failure)?;
            Ok(russh_sftp::protocol::Name { id, files: vec![russh_sftp::protocol::File::dummy(to)] })
        }
        async fn opendir(&mut self, id: u32, path: String) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            if !self.attrs(id, &path, true)?.attrs.is_dir() {
                return Err(StatusCode::NoSuchFile);
            }
            self.lists.lock().unwrap().push(path.clone());
            let handle = format!("list {}", self.real(&path, true));
            self.listing.insert(handle.clone(), false);
            Ok(russh_sftp::protocol::Handle { id, handle })
        }
        async fn readdir(&mut self, id: u32, handle: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            if self.listing.insert(handle.clone(), true) != Some(false) {
                return Err(StatusCode::Eof);
            }
            let below = format!("{}/", handle.strip_prefix("list ").unwrap_or_default());
            let names: BTreeSet<String> = {
                let (files, folders) = (self.files.lock().unwrap(), self.folders.lock().unwrap());
                files.keys().chain(folders.iter()).filter_map(|path| path.strip_prefix(&below)?.split('/').next().map(String::from)).collect()
            };
            let entry = |name: String| Some(russh_sftp::protocol::File::new(name.clone(), self.attrs(id, &format!("{below}{name}"), false).ok()?.attrs));
            Ok(russh_sftp::protocol::Name { id, files: names.into_iter().filter_map(entry).collect() })
        }
        async fn mkdir(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, StatusCode> {
            self.asked(&path)?;
            if self.attrs(id, &path, true).is_ok() {
                return Err(StatusCode::Failure);
            }
            self.parent_of(id, &path)?;
            self.folders.lock().unwrap().insert(self.real(&path, true));
            Ok(ok(id))
        }
        async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
            let path = self.real(&path, false);
            let below = format!("{path}/");
            let (files, mut folders) = (self.files.lock().unwrap(), self.folders.lock().unwrap());
            if files.keys().chain(folders.iter()).any(|path| path.starts_with(&below)) {
                return Err(StatusCode::Failure);
            }
            if folders.remove(&path) { Ok(ok(id)) } else { Err(StatusCode::NoSuchFile) }
        }
        async fn open(&mut self, id: u32, filename: String, flags: OpenFlags, attrs: FileAttributes) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            let filename = self.real(&filename, true);
            if !flags.contains(OpenFlags::WRITE) {
                if !self.endless && !self.files.lock().unwrap().contains_key(&filename) {
                    return Err(StatusCode::NoSuchFile);
                }
                self.reads.lock().unwrap().push(filename.clone());
                return Ok(russh_sftp::protocol::Handle { id, handle: format!("read {filename}") });
            }
            let mode = attrs.permissions.map(|p| p & 0o7777);
            self.made.lock().unwrap().push((filename.clone(), mode));
            let uid = if self.root { 0 } else { 1000 };
            self.files.lock().unwrap().insert(filename.clone(), Kept { mode: mode.unwrap_or(0o666) & !0o022, uid, ..Default::default() });
            self.open += 1;
            self.most_open.fetch_max(self.open, Ordering::SeqCst);
            Ok(russh_sftp::protocol::Handle { id, handle: filename })
        }
        async fn write(&mut self, id: u32, handle: String, _offset: u64, data: Vec<u8>) -> Result<Status, StatusCode> {
            self.files.lock().unwrap().get_mut(&handle).ok_or(StatusCode::Failure)?.data.extend(data);
            Ok(ok(id))
        }
        async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
            if handle.starts_with('/') {
                self.open = self.open.saturating_sub(1);
            }
            Ok(ok(id))
        }
        async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<russh_sftp::protocol::Data, StatusCode> {
            let len = len.min(32 * 1024) as usize;
            if self.endless {
                return Ok(russh_sftp::protocol::Data { id, data: vec![b'x'; len] });
            }
            let files = self.files.lock().unwrap();
            let file = files.get(handle.strip_prefix("read ").unwrap_or_default()).ok_or(StatusCode::Failure)?;
            let data: Vec<u8> = file.data.iter().skip(offset as usize).take(len).copied().collect();
            if data.is_empty() { Err(StatusCode::Eof) } else { Ok(russh_sftp::protocol::Data { id, data }) }
        }
        async fn setstat(&mut self, id: u32, path: String, attrs: FileAttributes) -> Result<Status, StatusCode> {
            let path = self.real(&path, true);
            if let (true, Some(mode)) = (self.folders.lock().unwrap().contains(&path), attrs.permissions) {
                self.modes.lock().unwrap().insert(path, mode);
                return Ok(ok(id));
            }
            let mut files = self.files.lock().unwrap();
            let file = files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
            if attrs.uid.is_some_and(|uid| uid != file.uid) && !self.root {
                return Err(StatusCode::PermissionDenied);
            }
            file.uid = attrs.uid.unwrap_or(file.uid);
            file.mode = attrs.permissions.map_or(file.mode, |p| p & 0o7777);
            if let Some(time) = attrs.mtime {
                self.times.lock().unwrap().insert(path, time);
            }
            Ok(ok(id))
        }
        async fn remove(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
            let path = self.real(&path, false);
            if self.locked.contains(&path) {
                return Err(StatusCode::PermissionDenied);
            }
            self.times.lock().unwrap().remove(&path);
            self.files.lock().unwrap().remove(&path).map(|_| ok(id)).ok_or(StatusCode::NoSuchFile)
        }
        // A file, or a folder with all that is in it.
        async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, StatusCode> {
            let (old, new) = (self.real(&old, false), self.real(&new, false));
            self.asked(&old)?;
            let is_at = |path: &str, at: &str| path == at || path.starts_with(&format!("{at}/"));
            if self.locked.iter().any(|path| is_at(path, &old)) {
                self.kept.lock().unwrap().push(old);
                return Err(StatusCode::PermissionDenied);
            }
            self.parent_of(id, &new)?;
            let as_read = |path: &str| if self.ignores_case { path.to_lowercase() } else { path.to_string() };
            let (mut files, mut folders, mut times) = (self.files.lock().unwrap(), self.folders.lock().unwrap(), self.times.lock().unwrap());
            let taken = files.keys().chain(folders.iter()).any(|path| is_at(&as_read(path), &as_read(&new)));
            let over = self.overwrites && files.contains_key(&new);
            if taken && !over || self.barred.lock().unwrap().contains(&new) {
                return Err(StatusCode::Failure);
            }
            let to = |path: &str| format!("{new}{}", &path[old.len()..]);
            let moved: Vec<String> = files.keys().filter(|path| is_at(path, &old)).cloned().collect();
            let made: Vec<String> = folders.iter().filter(|path| is_at(path, &old)).cloned().collect();
            if moved.is_empty() && made.is_empty() {
                return Err(StatusCode::NoSuchFile);
            }
            for path in moved {
                let file = files.remove(&path).unwrap();
                files.insert(to(&path), file);
                if let Some(time) = times.remove(&path) {
                    times.insert(to(&path), time);
                }
            }
            for path in made {
                folders.remove(&path);
                folders.insert(to(&path));
            }
            self.moves.lock().unwrap().push(old);
            Ok(ok(id))
        }
    }

    /// A file here, last changed at `time`.
    fn write_at(path: &Path, text: &str, time: u32) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(time.into(), 0)).unwrap();
    }

    /// The scan of a mirror's start, as `run_mirror` does it. `asks`: the server's
    /// lists don't tell exact times.
    async fn scan_on(sftp: &SftpSession, root: &Path, conflict: &str, asks: bool) -> Result<(Vec<DryRunEntry>, RemoteTree), String> {
        let spec = MirrorSpec { conflict_resolution: conflict.into(), ..spec_with(&[], &[], "both") };
        let (filter, direction) = (Filter::new(&spec).unwrap(), Direction::of(&spec).unwrap());
        let (mut work, mut total, mut seen, mut scanned) = (Vec::new(), 0, HashSet::new(), 0);
        let mut tree = RemoteTree { coarse_times: asks, folders_at_once: 4, ..RemoteTree::default() };
        walk_remote(sftp, "/srv", "/srv", &filter, &mut tree, &mut scanned, &mut HashSet::new(), direction.tidy()).await?;
        walk_local(root, root, "/srv", &filter, sftp, direction.conflict_mode(&spec), &mut tree, &mut work, &mut total, &mut seen, &mut scanned, &mut Vec::new(), direction.tidy()).await?;
        remote_only(&tree, &filter, &seen, &mut work, &mut total);
        without_older_copies(sftp, root, "/srv", &mut tree, &seen, &mut work, &mut total).await;
        Ok((work, tree))
    }

    /// A mirror's start: the scan, then its moves side by side. Returns the moves,
    /// each with its error, and what the scan knows.
    async fn start_on(sftp: &SftpSession, root: &Path, conflict: &str, asks: bool) -> Result<(Vec<String>, RemoteTree), String> {
        let (work, tree) = scan_on(sftp, root, conflict, asks).await?;
        let (uploads, tree_now) = (Uploads::default(), &tree);
        let moves = work.iter().map(|e| {
            let (here, there) = (root.join(&e.path), format!("/srv/{}", e.path));
            let (uploads, is_new) = (&uploads, tree_now.is_new(e));
            async move {
                let done = if e.action.starts_with("upload-") {
                    sftp_upload_file(sftp, uploads, &here, &there, is_new).await.map(|_| ())
                } else {
                    let time = sftp.metadata(there.as_str()).await.ok().and_then(|a| a.mtime).map(u64::from);
                    sftp_download_file(sftp, &there, &here, time, u64::MAX, e.here).await
                };
                match done {
                    Ok(()) => format!("{} {}", e.action, e.path),
                    Err(why) => format!("{} {}: {why}", e.action, e.path),
                }
            }
        });
        let mut done = futures::future::join_all(moves).await;
        done.sort();
        Ok((done, tree))
    }

    // An edited file and a link to it are one file on the server. The first start
    // after the edit sent the link's old copy over it, the next one sent the new
    // one again, and so on.
    #[tokio::test]
    async fn of_a_file_and_a_link_to_it_the_older_copy_is_never_sent() {
        for plain in [false, true] {
            let root = scan_root("flip");
            let disk = Disk { plain, ..Disk::default() };
            disk.put("/srv/v2.conf", "one", 100);
            disk.link("/srv/now.conf", "v2.conf");
            disk.link("/srv/sub/deep.conf", "../v2.conf");
            disk.put("/srv/other.conf", "one", 100);
            let sftp = disk.connect().await;
            let start = || start_on(&sftp, &root, "local", false);
            let (moves, _) = start().await.unwrap();
            assert_eq!(moves.len(), 4, "each comes here: {moves:?}");
            let on_the_server = |text: &str| {
                ["/srv/now.conf -> v2.conf", "/srv/other.conf = one", "/srv/sub/deep.conf -> ../v2.conf", &format!("/srv/v2.conf = {text}")].map(String::from)
            };
            assert_eq!(disk.holds(), on_the_server("one"));

            // The file is edited, then a link's copy, then the file again.
            for (time, edited, others) in [(200, "v2.conf", ["now.conf", "sub/deep.conf"]), (300, "now.conf", ["sub/deep.conf", "v2.conf"]), (400, "v2.conf", ["now.conf", "sub/deep.conf"])] {
                let text = format!("edited at {time}");
                write_at(&root.join(edited), &text, time);
                for started in 0..3 {
                    let (moves, tree) = start().await.unwrap();
                    let expected = if started == 0 { vec![format!("upload-modified {edited}")] } else { Vec::new() };
                    assert_eq!(moves, expected, "start {started} after {edited}, plain: {plain}");
                    assert_eq!(disk.holds(), on_the_server(&text), "start {started} after {edited}, plain: {plain}");
                    // The first of them may still find some as they are there.
                    let others: Vec<(String, String)> = others.iter().map(|rel| (rel.to_string(), edited.to_string())).collect();
                    let mut older = tree.older;
                    older.sort();
                    assert!(older == others || started == 0 && older.iter().all(|told| others.contains(told)), "{older:?}");
                }
            }
            // An older copy with the same text is nothing to tell of.
            write_at(&root.join("now.conf"), "edited at 400", 50);
            write_at(&root.join("sub/deep.conf"), "edited at 400", 50);
            let (moves, tree) = start().await.unwrap();
            assert!(moves.is_empty() && tree.older.is_empty(), "{moves:?} {:?}", tree.older);
            // Nor does it take turns with the file over the time there.
            assert_eq!(disk.times.lock().unwrap()["/srv/v2.conf"], 400);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    // The link led nowhere when the start looked at it. By its turn the file it was
    // made for had come up, and the older copy was written over that one.
    #[tokio::test]
    async fn an_older_copy_finds_no_way_through_a_link_that_led_nowhere() {
        for (plain, first) in [(false, "v2.conf"), (true, "v2.conf"), (false, "now.conf"), (true, "now.conf")] {
            let root = scan_root("deadlink");
            let disk = Disk { plain, ..Disk::default() };
            disk.link("/srv/now.conf", "v2.conf");
            write_at(&root.join("now.conf"), "older", 100);
            write_at(&root.join("v2.conf"), "newer", 200);
            let sftp = disk.connect().await;
            let (mut work, tree) = scan_on(&sftp, &root, "local", false).await.unwrap();
            assert_eq!(work.len(), 2);
            work.sort_by_key(|e| e.path != first);
            for e in &work {
                let (here, there) = (root.join(&e.path), format!("/srv/{}", e.path));
                assert_eq!(sftp_upload_file(&sftp, &Uploads::default(), &here, &there, tree.is_new(e)).await, Ok(Sent::Yes));
            }
            assert_eq!(disk.holds(), ["/srv/now.conf = older", "/srv/v2.conf = newer"], "{first} first, plain: {plain}");
            let (moves, tree) = start_on(&sftp, &root, "local", false).await.unwrap();
            assert!(moves.is_empty() && tree.older.is_empty(), "{moves:?}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    // It got no time of its own from here, so that it doesn't take turns with a
    // copy of the file itself. Without such a copy it was read at every start.
    #[tokio::test]
    async fn a_file_behind_a_link_is_read_once() {
        for plain in [false, true] {
            let root = scan_root("behindtime");
            let disk = Disk { plain, ..Disk::default() };
            disk.put("/etc/app.conf", "same", 100);
            disk.link("/srv/app.conf", "/etc/app.conf");
            // Beside the link, but not here.
            disk.put("/srv/v1.conf", "same", 100);
            disk.link("/srv/now.conf", "v1.conf");
            write_at(&root.join("app.conf"), "same", 300);
            write_at(&root.join("now.conf"), "same", 300);
            let (sftp, before) = (disk.connect().await, disk.holds());
            for started in 0..3 {
                let (moves, _) = scan_on(&sftp, &root, "local", false).await.unwrap();
                assert_eq!(moves.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["v1.conf"]);
                let mut reads = disk.reads.lock().unwrap().clone();
                reads.sort();
                assert_eq!(reads, ["/etc/app.conf", "/srv/v1.conf"], "after start {started}, plain: {plain}");
            }
            assert_eq!(*disk.times.lock().unwrap(), HashMap::from(["/etc/app.conf", "/srv/v1.conf"].map(|path| (path.to_string(), 300))));
            assert_eq!(disk.holds(), before);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    // Two links to a file outside the mirror are one file as well.
    #[tokio::test]
    async fn of_two_links_to_one_file_the_older_copy_is_never_sent() {
        let root = scan_root("twolinks");
        let disk = Disk::default();
        disk.put("/etc/app.conf", "one", 100);
        disk.link("/srv/a.conf", "/etc/app.conf");
        disk.link("/srv/b.conf", "/etc/app.conf");
        let sftp = disk.connect().await;
        write_at(&root.join("a.conf"), "of today", 300);
        write_at(&root.join("b.conf"), "of yesterday", 200);
        for _ in 0..3 {
            let (_, tree) = start_on(&sftp, &root, "local", false).await.unwrap();
            assert_eq!(disk.files.lock().unwrap()["/etc/app.conf"].data, b"of today");
            assert_eq!(tree.older, [("b.conf".to_string(), "a.conf".to_string())]);
        }
        // Where the newer one wins, the older copy here is brought up to date.
        start_on(&sftp, &root, "newer", false).await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join("b.conf")).unwrap(), "of today");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Over FTP every file is asked about, and with each connection busy the
    // questions fail. The files counted as not there and were written over.
    #[tokio::test]
    async fn no_answer_is_not_nothing_there() {
        let root = scan_root("silent");
        let disk = Disk::default();
        for name in ["a", "b", "c"] {
            disk.put(&format!("/srv/{name}"), "newer there", 200);
            write_at(&root.join(name), "older", 100);
        }
        disk.put("/srv/d", "older there", 100);
        write_at(&root.join("d"), "newer", 200);
        let sftp = disk.connect().await;
        disk.silent.lock().unwrap().extend(["/srv/a", "/srv/b", "/srv/c"].map(String::from));
        let before = disk.holds();
        for conflict in ["newer", "remote"] {
            let (moves, mut tree) = start_on(&sftp, &root, conflict, true).await.unwrap();
            assert!(!moves.iter().any(|m| !m.ends_with(" d")), "{conflict}: {moves:?}");
            tree.unanswered.sort();
            assert_eq!(tree.unanswered.iter().map(|(rel, _)| rel.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
            assert_eq!(std::fs::read_to_string(root.join("a")).unwrap(), "older");
        }
        assert_eq!(disk.holds()[..3], before[..3]);
        // Where this device's files go up in any case, each upload asks again.
        let (moves, tree) = start_on(&sftp, &root, "local", true).await.unwrap();
        assert!(tree.unanswered.is_empty());
        assert_eq!(moves.iter().filter(|m| m.contains("didn't answer")).count(), 3, "{moves:?}");
        assert_eq!(disk.holds()[..3], before[..3]);

        // A server that says nothing at all isn't asked about every file.
        for i in 0..30 {
            disk.put(&format!("/srv/x{i}"), "there", 100);
            write_at(&root.join(format!("x{i}")), "here", 200);
            disk.silent.lock().unwrap().insert(format!("/srv/x{i}"));
        }
        let err = start_on(&sftp, &root, "newer", true).await.err().unwrap();
        assert!(err.starts_with("5 files in a row couldn't be compared with the server's. The last one, x"), "{err}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A link or a file with permissions of its own became a new file like any
    // other when the question about it failed.
    #[tokio::test]
    async fn an_upload_without_an_answer_changes_nothing() {
        let root = scan_root("unheard");
        write_at(&root.join("f"), "new", 100);
        let disk = Disk { plain: true, ..Disk::default() };
        disk.put("/srv/real", "old", 50);
        disk.link("/srv/link", "real");
        let (sftp, before) = (disk.connect().await, disk.holds());
        for (silent, to) in [("/srv/real", "/srv/real"), ("/srv/link", "/srv/link"), ("/srv/real", "/srv/link")] {
            *disk.silent.lock().unwrap() = HashSet::from([silent.to_string()]);
            let sent = sftp_upload_file(&sftp, &Uploads::default(), &root.join("f"), to, false).await;
            assert!(sent.as_ref().is_err_and(|e| e.starts_with("The server didn't answer: ")), "{to}: {sent:?}");
            assert_eq!(disk.holds(), before);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The path a link was made with can be another file's for a login that is kept
    // in its own folder. One of the same size was written over.
    #[tokio::test]
    async fn a_link_s_text_can_lead_to_another_file_of_the_same_size() {
        let root = scan_root("jail");
        write_at(&root.join("f"), "new", 100);
        let disk = Disk { plain: true, jail: "/home/web".into(), ..Disk::default() };
        disk.put("/home/web/data/x.conf", "its", 50);
        disk.put("/data/x.conf", "own", 60);
        disk.link("/srv/x.conf", "/data/x.conf");
        let sftp = disk.connect().await;
        sftp_upload_file(&sftp, &Uploads::default(), &root.join("f"), "/srv/x.conf", false).await.unwrap();
        assert_eq!(disk.holds(), ["/data/x.conf = own", "/home/web/data/x.conf = its", "/srv/x.conf = new"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // In a folder of another user's the old file can't be removed: each try left
    // its new copy beside it.
    #[tokio::test]
    async fn a_file_that_cant_be_replaced_gets_no_copy_beside_it() {
        let root = scan_root("locked");
        write_at(&root.join("f"), "new", 100);
        let disk = Disk { locked: HashSet::from(["/srv/theirs".to_string()]), ..Disk::default() };
        disk.put("/srv/theirs", "old", 50);
        let sftp = disk.connect().await;
        assert!(sftp_upload_file(&sftp, &Uploads::default(), &root.join("f"), "/srv/theirs", false).await.is_err());
        assert_eq!(disk.holds(), ["/srv/theirs = old"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The two have one temporary file on a server that ignores case.
    #[tokio::test]
    async fn names_that_differ_only_in_case_are_not_written_at_once() {
        let root = scan_root("cases");
        std::fs::write(root.join("f"), "1".repeat(600 * 1024)).unwrap();
        let disk = Disk::default();
        let (sftp, uploads, local) = (disk.connect().await, Uploads::default(), root.join("f"));
        let sent = tokio::join!(
            sftp_upload_file(&sftp, &uploads, &local, "/srv/A.txt", true),
            sftp_upload_file(&sftp, &uploads, &local, "/srv/a.txt", false),
            sftp_upload_file(&sftp, &uploads, &local, "/srv/a.TXT", true)
        );
        assert_eq!(sent, (Ok(Sent::Yes), Ok(Sent::Yes), Ok(Sent::Yes)));
        assert_eq!(disk.most_open.load(Ordering::SeqCst), 1);
        // In another folder it is another file, and doesn't wait.
        let _turn = uploads.beside_others("/srv/x/a.txt").await;
        let other = sftp_upload_file(&sftp, &uploads, &local, "/srv/y/a.txt", true);
        assert_eq!(tokio::time::timeout(Duration::from_secs(30), other).await, Ok(Ok(Sent::Yes)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A copy used to be a new file like any other: a script lost its "x", and
    // a file only its owner could read became readable by everyone.
    #[tokio::test]
    async fn an_upload_takes_over_the_mode_and_the_owner_of_what_it_replaces() {
        let root = scan_root("modes");
        let local = root.join("f");
        std::fs::write(&local, "new").unwrap();
        let file = |mode, uid| Kept { mode, uid, data: b"old".to_vec(), to: None };
        for (as_root, plain) in [(false, false), (true, false), (false, true)] {
            let files = Arc::new(StdMutex::new(BTreeMap::from([
                ("/srv/deploy.sh".to_string(), file(0o755, 1000)),
                ("/srv/.env".to_string(), file(0o600, 1000)),
                ("/srv/page.php".to_string(), file(0o664, 33)),
                ("/srv/real.conf".to_string(), file(0o640, 1000)),
                ("/srv/link.conf".to_string(), Kept { mode: 0o777, uid: 1000, to: Some("/srv/real.conf".into()), ..Default::default() }),
                ("/srv/unknown".to_string(), file(0, 1000)),
            ])));
            let made = Arc::new(StdMutex::new(Vec::new()));
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), root: as_root, made: Arc::clone(&made), plain, ..Disk::default() }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let uploads = Uploads::default();
            for name in ["deploy.sh", ".env", "page.php", "link.conf", "unknown"] {
                sftp_upload_file(&sftp, &uploads, &local, &format!("/srv/{name}"), false).await.unwrap();
            }
            sftp_upload_file(&sftp, &uploads, &local, "/srv/new.txt", true).await.unwrap();

            let files = files.lock().unwrap();
            let now = |name: &str| files.get(&format!("/srv/{name}")).map(|f| (f.mode, f.uid, f.data.as_slice())).unwrap();
            let me = if as_root { 0 } else { 1000 };
            assert_eq!(now("deploy.sh"), (0o755, 1000, &b"new"[..]), "root: {as_root}");
            assert_eq!(now(".env"), (0o600, 1000, &b"new"[..]));
            // Only root may give a file away; the mode is kept all the same.
            assert_eq!(now("page.php"), (0o664, if as_root { 33 } else { 1000 }, &b"new"[..]));
            // A link stays one, and the file it leads to is the one written.
            assert_eq!(files["/srv/link.conf"].to.as_deref(), Some("/srv/real.conf"));
            assert_eq!(now("real.conf"), (0o640, 1000, &b"new"[..]));
            // No mode told (FTP): the server's own for a new file, not none at all.
            assert_eq!(now("unknown").0, 0o644);
            assert_eq!(now("new.txt"), (0o644, me, &b"new"[..]));
            assert!(!files.keys().any(|name| name.ends_with(MIRROR_TEMP)), "{:?}", files.keys());
            // Never open to more people while it's written.
            assert!(made.lock().unwrap().contains(&("/srv/.env.submarine-tmp".to_string(), Some(0o600))));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A link on `Disk`, whose permissions are everyone's, as on a real one.
    fn link_to(to: &str) -> Kept {
        Kept { mode: 0o777, uid: 1000, to: Some(to.into()), ..Default::default() }
    }

    // Over FTP, and where files go over the shell, the server's REALPATH leaves a
    // link as it is, so it was the link that was replaced: by a file with the
    // link's own permissions, which everyone could write to.
    #[tokio::test]
    async fn a_link_is_followed_only_as_far_as_that_is_certain() {
        let root = scan_root("follow");
        let local = root.join("f");
        std::fs::write(&local, "new").unwrap();
        let file = |text: &str| Kept { mode: 0o640, uid: 1000, data: text.into(), to: None };
        for plain in [false, true] {
            let files = Arc::new(StdMutex::new(BTreeMap::from([
                ("/srv/shared/a.conf".to_string(), file("theirs")),
                ("/srv/app/a.conf".to_string(), link_to("../shared/./a.conf")),
                ("/srv/app/again.conf".to_string(), link_to("/srv/app/a.conf")),
                // The way up from here isn't where the path says: /srv/c.conf is
                // another file than the one the link leads to.
                ("/srv/now".to_string(), link_to("releases/5")),
                ("/srv/releases/5/c.conf".to_string(), link_to("../c.conf")),
                ("/srv/releases/c.conf".to_string(), file("theirs")),
                ("/srv/c.conf".to_string(), file("another")),
                // These lead to no file.
                ("/srv/round".to_string(), link_to("round")),
                ("/srv/nowhere".to_string(), link_to("gone/x")),
                ("/srv/folder".to_string(), link_to("releases/5")),
            ])));
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), plain, ..Disk::default() }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let uploads = Uploads::default();
            let now = |path: &str| files.lock().unwrap().get(path).cloned().unwrap();
            for to in ["/srv/app/a.conf", "/srv/app/again.conf"] {
                files.lock().unwrap().insert("/srv/shared/a.conf".into(), file("theirs"));
                assert_eq!(sftp_upload_file(&sftp, &uploads, &local, to, false).await, Ok(Sent::Yes));
                assert_eq!(now("/srv/shared/a.conf"), file("new"), "{to}, plain: {plain}");
                assert!(now("/srv/app/a.conf").to.is_some() && now("/srv/app/again.conf").to.is_some());
            }

            sftp_upload_file(&sftp, &uploads, &local, "/srv/now/c.conf", false).await.unwrap();
            assert_eq!(now("/srv/c.conf"), file("another"), "never a file the link doesn't lead to");
            if plain {
                // Where it leads isn't known, so the link is replaced, by a file
                // with the permissions of any new one.
                assert_eq!(now("/srv/releases/c.conf"), file("theirs"));
                assert_eq!(now("/srv/releases/5/c.conf"), Kept { mode: 0o644, ..file("new") });
            } else {
                assert_eq!(now("/srv/releases/c.conf"), file("new"));
                assert_eq!(now("/srv/releases/5/c.conf"), link_to("../c.conf"));
            }

            for to in ["/srv/round", "/srv/nowhere", "/srv/folder"] {
                sftp_upload_file(&sftp, &uploads, &local, to, false).await.unwrap();
                assert_eq!(now(to), Kept { mode: 0o644, ..file("new") }, "{to}, plain: {plain}");
            }
            assert_eq!(now("/srv/now").to.as_deref(), Some("releases/5"));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Git on Windows checks a link out as a small file with the link's text. The
    // mirror put that in the link's place, or into the file the link leads to.
    #[tokio::test]
    async fn a_file_that_stands_for_a_link_is_not_sent_in_its_place() {
        let root = scan_root("standin");
        std::fs::create_dir_all(root.join("releases/2")).unwrap();
        let write = |name: &str, text: &str| {
            std::fs::write(root.join(name), text).unwrap();
            root.join(name)
        };
        write("v2.conf", "two");
        let files = Arc::new(StdMutex::new(BTreeMap::from([
            ("/srv/v1.conf".to_string(), Kept { mode: 0o640, data: b"one".to_vec(), ..Default::default() }),
            ("/srv/site.conf".to_string(), link_to("v1.conf")),
            ("/srv/now".to_string(), link_to("releases/1")),
            ("/srv/outside".to_string(), link_to("/etc/outside.conf")),
            ("/srv/releases/1/x".to_string(), Kept::default()),
            ("/srv/build/3/x".to_string(), Kept::default()),
        ])));
        let (client, server) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(server, Disk { files: Arc::clone(&files), ..Disk::default() }).await;
        let sftp = SftpSession::new(client).await.unwrap();
        let (uploads, before) = (Uploads::default(), files.lock().unwrap().clone());
        // The link's own text, or that of one that leads elsewhere now: to what
        // is here, only on the server, or somewhere else altogether.
        for (name, text) in [
            ("site.conf", "v1.conf"),
            ("site.conf", "v2.conf"),
            ("now", "releases/1"),
            ("now", "releases/2"),
            ("outside", "/etc/outside.conf"),
            ("now", "releases/77"),
            ("now", "build/3"),
            ("site.conf", "build/3/x"),
            ("site.conf", "../shared/site.conf"),
            ("site.conf", "./sites/a.conf"),
            ("outside", "/etc/other.conf"),
        ] {
            let sent = sftp_upload_file(&sftp, &uploads, &write(name, text), &format!("/srv/{name}"), false).await;
            assert_eq!(sent, Ok(Sent::LinkKept), "{name}: {text}");
        }
        assert_eq!(*files.lock().unwrap(), before);

        // Any other file is sent, whatever it says: one that only names itself, or
        // nothing that is there, one with a line of its own, and one where the
        // server has no link.
        for (name, text) in [
            ("site.conf", "site.conf"),
            ("site.conf", "v2.conf\n"),
            ("site.conf", ""),
            ("site.conf", "port 80"),
            ("site.conf", "nowhere/a.conf"),
            ("site.conf", "/etc/other.conf"),
            ("site.conf", "C:\\v2.conf"),
            ("plain", "v2.conf"),
        ] {
            let sent = sftp_upload_file(&sftp, &uploads, &write(name, text), &format!("/srv/{name}"), false).await;
            assert_eq!(sent, Ok(Sent::Yes), "{name}: {text}");
            let written = if name == "plain" { "/srv/plain" } else { "/srv/v1.conf" };
            assert_eq!(files.lock().unwrap()[written].data, text.as_bytes());
        }
        assert_eq!(files.lock().unwrap()["/srv/site.conf"], link_to("v1.conf"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Nor is it replaced by what the link leads to, which Git would take for an
    // edit of the link.
    #[tokio::test]
    async fn a_start_leaves_a_link_and_the_file_that_stands_for_it_alone() {
        let root = scan_root("standstill");
        let disk = Disk::default();
        disk.put("/srv/releases/1/x", "theirs", 100);
        disk.put("/srv/v1.conf", "one", 100);
        disk.link("/srv/now", "releases/1");
        disk.link("/srv/site.conf", "v1.conf");
        write_at(&root.join("releases/1/x"), "theirs", 100);
        write_at(&root.join("v1.conf"), "one", 100);
        write_at(&root.join("now"), "releases/1", 300);
        write_at(&root.join("site.conf"), "v1.conf", 50);
        let (sftp, before) = (disk.connect().await, disk.holds());
        for conflict in ["local", "newer", "remote"] {
            let (moves, tree) = start_on(&sftp, &root, conflict, false).await.unwrap();
            assert!(moves.is_empty(), "{conflict}: {moves:?}");
            assert_eq!(tree.kept_links.iter().collect::<Vec<_>>(), ["now", "site.conf"]);
        }
        assert_eq!(disk.holds(), before);
        assert_eq!(std::fs::read_to_string(root.join("site.conf")).unwrap(), "v1.conf");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Over real connections, with FTP's own way to tell of links.
    #[tokio::test]
    async fn over_ftp_a_link_stays_and_no_file_becomes_everyones() {
        let root = scan_root("ftplink");
        let local = root.join("f");
        std::fs::write(&local, "new").unwrap();
        for mlst in [None, crate::ftp_test_server::MISSING] {
            let server = crate::ftp_test_server::FtpServer::new(false, mlst, &[("/site/real.conf", "old")]);
            server.link("/site/link.conf", "real.conf");
            server.link("/site/lost.conf", "gone.conf");
            let sftp = crate::ftp_sftp::tests::access(&server).await;
            let uploads = Uploads::default();
            for name in ["link.conf", "lost.conf", "new.conf"] {
                assert_eq!(sftp_upload_file(&sftp, &uploads, &local, &format!("/site/{name}"), false).await, Ok(Sent::Yes));
            }
            assert_eq!(
                server.disk(),
                ["/site/link.conf -> real.conf", "/site/lost.conf = new", "/site/new.conf = new", "/site/real.conf = new"]
            );
            assert_eq!(server.asked("SITE CHMOD 777"), 0);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn status() -> Mutex<MirrorStatus> {
        Mutex::new(MirrorStatus {
            id: "m".into(),
            session_id: "s".into(),
            local: String::new(),
            remote: String::new(),
            direction: "both".into(),
            state: "watching".into(),
            queue_depth: 0,
            uploaded: 0,
            downloaded: 0,
            deleted: 0,
            scanned: 0,
            transfer_total: 0,
            transfer_done: 0,
            failed: 0,
            case_skipped: 0,
            once: false,
            last_event_ms: 0,
            error: None,
        })
    }

    // Five hundred files a branch switch touched went one after the other,
    // each with its own round trips.
    #[tokio::test]
    async fn files_that_changed_together_are_sent_side_by_side() {
        let root = scan_root("together");
        let names: Vec<String> = (0..12).map(|i| format!("f{i:02}.txt")).collect();
        for name in &names {
            std::fs::write(root.join(name), format!("the text of {name}")).unwrap();
        }
        let spec = MirrorSpec { soft_delete: false, ..spec_with(&[], &["*.log"], "both") };
        let filter = Filter::new(&spec).unwrap();
        for at_once in [1, 4] {
            let files = Arc::new(StdMutex::new(BTreeMap::from([("/srv/gone.txt".to_string(), Kept::default())])));
            let most_open = Arc::new(AtomicUsize::new(0));
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), most_open: Arc::clone(&most_open), ..Disk::default() }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let status = status();
            let watched = Watched {
                app: None,
                session_id: "s",
                mirror_id: "m",
                local_root: &root,
                spec: &spec,
                filter: &filter,
                sftp: &sftp,
                uploads: &Uploads::default(),
                status: &status,
                at_once,
                folders_at_once: 1,
                notes: &Default::default(),
                folds_at: None,
                trash: Default::default(),
            };
            let mut known = HashMap::new();
            // All of them are missing from what the mirror knows, and wait.
            let mut paths = watched.not_sent(&known).await;
            assert_eq!(paths.len(), 12);
            paths.insert(6, root.join("gone.txt"));
            watched.note(|s| s.queue_depth += 1).await;
            // The same one twice. The second time there is nothing new to it.
            paths.push(root.join("f11.txt"));
            watched.note(|s| s.queue_depth += 1).await;
            // What the mirror skips, in between, holds nothing up.
            for i in (0..=paths.len()).rev() {
                paths.insert(i, root.join(format!("{i}.log")));
                watched.note(|s| s.queue_depth += 1).await;
            }
            let more = watched.batch(&mut LinksHere::default(), &mut known, &mut Held::default(), paths).await.unwrap();
            assert!(more.is_empty(), "{more:?}");

            let most = most_open.load(Ordering::SeqCst);
            assert!(if at_once == 1 { most == 1 } else { (2..=4).contains(&most) }, "{most} open at a time, of {at_once}");
            {
                let files = files.lock().unwrap();
                assert_eq!(files.len(), 12, "{:?}", files.keys());
                for name in &names {
                    assert_eq!(files[&format!("/srv/{name}")].data, format!("the text of {name}").into_bytes());
                }
            }
            let s = status.lock().await.clone();
            assert_eq!((s.uploaded, s.deleted, s.failed, s.queue_depth), (12, 1, 0, 0));
            assert!(watched.not_sent(&known).await.is_empty(), "all of it is on the server");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // On the server one is a link to the other. Sent side by side, both were
    // written into one temporary file, a bit of each. The mirror's folder is
    // reached through a link too, so the path of the one is no way to know it
    // from that of the other.
    #[tokio::test]
    async fn a_file_and_a_link_to_it_are_not_written_at_once() {
        let root = scan_root("linked");
        let (one, two) = ("1".repeat(600 * 1024), "2".repeat(500 * 1024));
        std::fs::write(root.join("real"), &one).unwrap();
        std::fs::write(root.join("link"), &two).unwrap();
        for _ in 0..5 {
            let files = Arc::new(StdMutex::new(BTreeMap::from([
                ("/srv".to_string(), link_to("/data")),
                ("/data/real".to_string(), Kept { mode: 0o640, ..Default::default() }),
                ("/data/link".to_string(), link_to("real")),
            ])));
            let most_open = Arc::new(AtomicUsize::new(0));
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), most_open: Arc::clone(&most_open), ..Disk::default() }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let (real, link, uploads) = (root.join("real"), root.join("link"), Uploads::default());
            let sent = tokio::join!(
                sftp_upload_file(&sftp, &uploads, &real, "/srv/real", false),
                sftp_upload_file(&sftp, &uploads, &link, "/srv/link", false)
            );
            assert_eq!(sent, (Ok(Sent::Yes), Ok(Sent::Yes)));
            assert_eq!(most_open.load(Ordering::SeqCst), 1, "one after the other");
            let files = files.lock().unwrap();
            let now = &files["/data/real"];
            assert!(now.data == one.as_bytes() || now.data == two.as_bytes(), "{} bytes of a mix", now.data.len());
            assert_eq!(now.mode, 0o640);
            assert_eq!(files["/data/link"], link_to("real"));
            assert_eq!(files.len(), 3, "{:?}", files.keys());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // An upload removes the old file before it renames the new one in. A link
    // to it was looked at in between, seemed to lead nowhere, and became a file.
    #[tokio::test]
    async fn a_link_waits_for_the_upload_of_the_file_it_leads_to() {
        let root = scan_root("waits");
        let local = root.join("f");
        std::fs::write(&local, "new").unwrap();
        for plain in [false, true] {
            let files = Arc::new(StdMutex::new(BTreeMap::from([("/srv/link".to_string(), link_to("real"))])));
            let (client, server) = tokio::io::duplex(64 * 1024);
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), plain, ..Disk::default() }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            let uploads = Uploads::default();
            let other = uploads.to_name_of("/another/way/to/REAL");
            let writing = other.read().await;
            let sending = sftp_upload_file(&sftp, &uploads, &local, "/srv/link", false);
            tokio::pin!(sending);
            assert!(tokio::time::timeout(Duration::from_millis(200), &mut sending).await.is_err());
            // Nothing else waits for that one.
            sftp_upload_file(&sftp, &uploads, &local, "/srv/other", false).await.unwrap();
            files.lock().unwrap().insert("/srv/real".into(), Kept { mode: 0o640, ..Default::default() });
            drop(writing);
            assert_eq!(sending.await, Ok(Sent::Yes));
            let files = files.lock().unwrap();
            assert_eq!((files["/srv/real"].mode, files["/srv/real"].data.as_slice()), (0o640, &b"new"[..]));
            assert_eq!(files["/srv/link"], link_to("real"));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Where the scan couldn't look, a file counts as new too.
    #[test]
    fn a_file_is_only_new_where_the_scan_could_look() {
        let mut tree = RemoteTree::default();
        tree.unread.insert("now".into());
        assert!(tree.saw("a.txt") && tree.saw("nowhere/a.txt"));
        assert!(!tree.saw("now") && !tree.saw("now/a.txt") && !tree.saw("now/deep/a.txt"));
        tree.unread.insert(String::new());
        assert!(!tree.saw("a.txt"));
    }

    // A log in the folder changes all the time. What a burst left to do, and the
    // look for what the watcher missed, came after its next change, and the next.
    #[tokio::test(start_paused = true)]
    async fn a_file_that_never_rests_keeps_nothing_else_waiting() {
        let mut turns = Turns::default();
        assert!(turns.watcher_next(true) && turns.watcher_next(false));
        turns.watcher_brought(1);
        assert!(turns.watcher_next(false), "nothing else waits");
        assert!(!turns.watcher_next(true), "the backlog's turn");
        turns.last_was_watchers = false;
        assert!(turns.watcher_next(true), "and the watcher's again");
        assert!(turns.look.is_none(), "a change or two is no burst");

        turns.watcher_brought(Turns::BURST);
        let due = turns.look.unwrap();
        for _ in 0..4 {
            assert!(turns.watcher_next(false));
            tokio::time::sleep(Duration::from_millis(900)).await;
            turns.watcher_brought(1);
        }
        assert_eq!(turns.look, Some(due), "small changes don't put it off");
        assert!(!turns.watcher_next(false), "it is due");
    }

    // An FTP server allows a few connections, and a folder transfer takes some.
    #[tokio::test]
    async fn over_ftp_a_mirror_that_watches_sends_one_file_at_a_time() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(server, Disk::default()).await;
        let sftp = Arc::new(SftpSession::new(client).await.unwrap());
        let files = Files::Ftp { sftp, exact: true, at_once: 2 };
        assert_eq!((files.at_once(), files.at_once_watching(), files.open().await.unwrap().1), (2, 1, 1));
    }

    // The system's watcher drops what doesn't fit its buffer and says nothing.
    #[tokio::test]
    async fn a_second_look_finds_what_the_watcher_missed() {
        let root = scan_root("missed");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for name in ["a.txt", "sub/b.txt", "sub/c.txt"] {
            std::fs::write(root.join(name), "1").unwrap();
        }
        let files = Arc::new(StdMutex::new(BTreeMap::from([("/srv/a.txt".to_string(), Kept::default())])));
        let (client, server) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(server, Disk { files: Arc::clone(&files), ..Disk::default() }).await;
        let sftp = SftpSession::new(client).await.unwrap();
        let (spec, filter, status) = (MirrorSpec { remote: "/srv".into(), soft_delete: false, ..Default::default() }, Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        let mut known = local_files(&root, &filter).await;
        assert!(watched.not_sent(&known).await.is_empty());
        std::fs::write(root.join("sub/c.txt"), "changed").unwrap();
        assert_eq!(watched.not_sent(&known).await, [root.join("sub").join("c.txt")]);

        // Deleted, then back as it was: the server's copy went with the first.
        let was = std::fs::metadata(root.join("a.txt")).unwrap().modified().unwrap();
        std::fs::remove_file(root.join("a.txt")).unwrap();
        watched.batch(&mut LinksHere::default(), &mut known, &mut Held::default(), vec![root.join("a.txt")]).await.unwrap();
        assert!(files.lock().unwrap().is_empty());
        std::fs::write(root.join("a.txt"), "1").unwrap();
        filetime::set_file_mtime(root.join("a.txt"), was.into()).unwrap();
        assert!(watched.not_sent(&known).await.contains(&root.join("a.txt")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// What the watcher brought, and all that comes of it.
    async fn handle(watched: &Watched<'_>, known: &mut HashMap<String, Stamp>, names: &[&str]) {
        let mut left: Vec<PathBuf> = names.iter().map(|name| watched.local_root.join(name)).collect();
        for _ in 0..20 {
            if left.is_empty() {
                return;
            }
            left = watched.batch(&mut LinksHere::default(), known, &mut Held::default(), left).await.unwrap();
        }
        panic!("no end to it: {left:?}");
    }

    // The watcher names a folder that is moved into place once. One of that name
    // was on the server, so nothing in it was sent: a new build, say.
    #[tokio::test]
    async fn a_folder_moved_into_the_place_of_another_is_sent() {
        let root = scan_root("swapped");
        let disk = Disk::default();
        for (name, text) in [("dist/index.html", "old"), ("dist/assets/app.js", "old"), ("dist/assets/same.js", "same"), ("dist/gone.html", "old")] {
            disk.put(&format!("/srv/{name}"), text, 100);
            write_at(&root.join(name), text, 100);
        }
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &["*.map"], "both"), Filter::new(&spec_with(&[], &["*.map"], "both")).unwrap(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let mut known = local_files(&root, &filter).await;
        for (name, text) in [("new/index.html", "new"), ("new/assets/app.js", "new"), ("new/assets/app.js.map", "new"), ("new/fonts/deep/a.woff", "new")] {
            write_at(&root.join(name), text, 200);
        }
        write_at(&root.join("new/assets/same.js"), "same", 100);
        std::fs::create_dir_all(root.join("new/empty")).unwrap();
        std::fs::remove_dir_all(root.join("dist")).unwrap();
        std::fs::rename(root.join("new"), root.join("dist")).unwrap();
        let (before, uploaded) = (disk.holds(), || async { status.lock().await.uploaded });

        // A folder in which something changed isn't looked through.
        handle(&watched, &mut known, &["dist"]).await;
        assert_eq!(disk.holds(), before);
        // Moved here, it is, with the folders in it: also one that was named too,
        // and handled before.
        notes.arrivals.add(&root.join("dist"));
        handle(&watched, &mut known, &["dist/assets", "dist"]).await;
        assert_eq!(
            disk.holds(),
            [
                "/srv/dist/assets/app.js = new",
                "/srv/dist/assets/same.js = same",
                "/srv/dist/fonts/deep/a.woff = new",
                // The mirror was never told that this one went.
                "/srv/dist/gone.html = old",
                "/srv/dist/index.html = new",
            ]
        );
        assert!(disk.folders.lock().unwrap().contains("/srv/dist/empty"));
        assert_eq!(uploaded().await, 3, "not what the server has already");
        assert_eq!(status.lock().await.queue_depth, 0);
        assert!(watched.not_sent(&known).await.is_empty());

        // Renamed, and a file in it saved at once: that one made the folder there,
        // and the others were taken for sent.
        std::fs::rename(root.join("dist"), root.join("site")).unwrap();
        write_at(&root.join("site/index.html"), "saved", 300);
        notes.arrivals.add(&root.join("site"));
        handle(&watched, &mut known, &["site/index.html", "site"]).await;
        let there: Vec<String> = disk.holds().into_iter().filter(|line| line.starts_with("/srv/site/")).collect();
        assert_eq!(there, ["/srv/site/assets/app.js = new", "/srv/site/assets/same.js = same", "/srv/site/fonts/deep/a.woff = new", "/srv/site/index.html = saved"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // While a big file was on its way, what the watcher told of it meanwhile waited
    // in the queue, and each word was another upload of all of it.
    #[tokio::test]
    async fn a_file_that_is_named_again_is_sent_again_only_if_it_changed() {
        let root = scan_root("again");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let mut known = HashMap::new();
        let counts = || async { let s = status.lock().await; (s.uploaded, s.failed) };
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        write_at(&a, "one", 100);
        handle(&watched, &mut known, &["a.txt", "a.txt"]).await;
        handle(&watched, &mut known, &["a.txt"]).await;
        assert_eq!(counts().await, (1, 0));
        // It changed. Its size and its time don't say so: some programs keep them.
        write_at(&a, "two", 100);
        notes.unchanged.take(&a);
        handle(&watched, &mut known, &["a.txt"]).await;
        assert_eq!((disk.holds(), counts().await), (vec!["/srv/a.txt = two".to_string()], (2, 0)));

        // It changes while it is sent, which may be past that place in it.
        write_at(&a, "three", 100);
        notes.unchanged.take(&a);
        let before = disk.made.lock().unwrap().len();
        let change = async {
            while disk.made.lock().unwrap().len() == before {
                tokio::task::yield_now().await;
            }
            assert!(notes.unchanged.take(&a), "noted before it was read");
        };
        tokio::join!(handle(&watched, &mut known, &["a.txt"]), change);
        handle(&watched, &mut known, &["a.txt", "a.txt"]).await;
        assert_eq!(counts().await, (4, 0));

        // One that didn't get there is tried again when it is next named, which
        // is in place of its other try.
        let (mut links, mut held) = (LinksHere::default(), Held::default());
        disk.barred.lock().unwrap().insert("/srv/b.txt".into());
        write_at(&b, "b", 100);
        for (barred, uploaded, waits) in [(true, 4, 1), (false, 5, 0)] {
            if !barred {
                disk.barred.lock().unwrap().clear();
            }
            watched.note(|s| s.queue_depth += 1).await;
            watched.batch(&mut links, &mut known, &mut held, vec![b.clone()]).await.unwrap();
            assert_eq!((counts().await, status.lock().await.queue_depth, held.waiting.len()), ((uploaded, 0), waits, waits as usize));
        }
        assert_eq!(disk.holds(), ["/srv/a.txt = three", "/srv/b.txt = b"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The watcher says nothing of what is in a folder that is moved into place. A
    // file in the old one had been sent, and was named once more behind that.
    #[tokio::test]
    async fn a_file_that_was_sent_is_sent_again_with_another_folder() {
        for named in [["dist/a.txt", "dist"], ["dist", "dist/a.txt"]] {
            let root = scan_root("replaced");
            let disk = Disk::default();
            let sftp = disk.connect().await;
            let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
            let notes = crate::file_watch::Notes::default();
            let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
            let mut known = HashMap::new();
            write_at(&root.join("dist/a.txt"), "old", 100);
            handle(&watched, &mut known, &["dist/a.txt"]).await;
            assert_eq!(disk.holds(), ["/srv/dist/a.txt = old"]);

            std::fs::rename(root.join("dist"), root.join("was")).unwrap();
            write_at(&root.join("new/a.txt"), "new", 200);
            std::fs::rename(root.join("new"), root.join("dist")).unwrap();
            notes.arrivals.add(&root.join("dist"));
            handle(&watched, &mut known, &named).await;
            assert_eq!(disk.holds(), ["/srv/dist/a.txt = new"], "{named:?}");
            assert_eq!(status.lock().await.uploaded, 2, "{named:?}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    // With a folder that was copied here came the big file in it, half written.
    #[tokio::test]
    async fn a_file_the_watcher_is_yet_to_tell_of_is_left_to_it() {
        let root = scan_root("untold");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let mut known = HashMap::new();
        for name in ["pics/a.jpg", "pics/film.mp4", "pics/sub/b.jpg"] {
            write_at(&root.join(name), "1", 100);
        }
        let film = root.join("pics").join("film.mp4");
        notes.untold.add(&film);
        // A folder is looked through all the same: the word on it may only be that
        // something in it changed.
        notes.untold.add(&root.join("pics").join("sub"));
        notes.arrivals.add(&root.join("pics"));
        handle(&watched, &mut known, &["pics"]).await;
        assert_eq!(disk.holds(), ["/srv/pics/a.jpg = 1", "/srv/pics/sub/b.jpg = 1"]);
        assert!(watched.not_sent(&known).await.is_empty());

        notes.untold.take(&film);
        assert_eq!(watched.not_sent(&known).await, [film]);
        handle(&watched, &mut known, &["pics/film.mp4"]).await;
        assert_eq!(disk.holds().len(), 3);
        assert_eq!(status.lock().await.uploaded, 3);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A film was sent two or three times while a program still wrote it: Windows
    // reports little more than the start and the end of that.
    #[tokio::test]
    async fn a_big_file_is_sent_when_nobody_writes_to_it_any_more() {
        let root = scan_root("whole");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let (mut links, mut known, mut held) = (LinksHere::default(), HashMap::new(), Held::default());
        let named = |paths: u32| watched.note(move |s| s.queue_depth += paths);
        let counts = || async { let s = status.lock().await; (s.uploaded, s.failed, s.queue_depth) };
        let sizes = || disk.files.lock().unwrap().iter().map(|(path, file)| (path.clone(), file.data.len() >> 20)).collect::<Vec<_>>();
        let film = root.join("film.mp4");
        // Its time tells nothing: this computer's clock is long before it.
        const LATER: u32 = 4_000_000_000;
        let write = |mb: usize, time: u32| write_at(&film, &"x".repeat(mb << 20), time);

        write(1, LATER);
        write_at(&root.join("small.txt"), "s", LATER);
        named(2).await;
        let start = Instant::now();
        let more = watched.batch(&mut links, &mut known, &mut held, vec![film.clone(), root.join("small.txt")]).await.unwrap();
        assert!(more.is_empty(), "{more:?}");
        assert_eq!((sizes(), counts().await), (vec![("/srv/small.txt".into(), 0)], (1, 0, 1)));
        // Named again it is still one file that waits, and no longer than before.
        let since = held.waiting[&film].since;
        named(1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
        assert_eq!((held.waiting[&film].since, counts().await), (since, (1, 0, 1)));

        assert!(watched.look_again(&mut held, start).await.is_empty(), "not due yet");
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        write(2, LATER);
        assert!(watched.look_again(&mut held, at(500)).await.is_empty(), "it has grown");
        notes.untold.add(&film);
        assert!(watched.look_again(&mut held, at(1000)).await.is_empty(), "and something is reported of it");
        notes.untold.take(&film);
        assert!(watched.look_again(&mut held, at(1400)).await.is_empty(), "not due yet");
        let ready = watched.look_again(&mut held, at(1500)).await;
        assert_eq!(ready, [film.clone()]);
        assert!(held.next_look().is_none());
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!((sizes()[0].clone(), counts().await), (("/srv/film.mp4".into(), 2), (2, 0, 0)));
        assert!(watched.not_sent(&known).await.is_empty());

        // One that never rests goes as it is, the later the bigger it is.
        write(3, LATER + 1);
        notes.unchanged.take(&film);
        named(1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
        let start = Instant::now();
        for (second, goes) in [(1, false), (5, false), (11, false), (13, true)] {
            write(3, LATER + 1 + second);
            let ready = watched.look_again(&mut held, start + Duration::from_secs(second.into())).await;
            assert_eq!(!ready.is_empty(), goes, "after {second} seconds");
        }
        watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
        assert_eq!((sizes()[0].1, counts().await), (3, (3, 0, 0)));

        // Its own time says that it rests: it goes at once, also from where it waits.
        for before in [false, true] {
            if before {
                write(1, LATER);
                notes.unchanged.take(&film);
                named(1).await;
                watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
                assert_eq!((held.waiting.len(), counts().await), (1, (4, 0, 1)));
            }
            write(4, 200);
            notes.unchanged.take(&film);
            named(1).await;
            watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
            assert_eq!((held.waiting.len(), sizes()[0].1, counts().await), (0, 4, (if before { 5 } else { 4 }, 0, 0)));
        }

        // The watcher tells what becomes of one that is gone, or a folder now.
        for folder in [false, true] {
            write(1, LATER);
            notes.unchanged.take(&film);
            named(1).await;
            watched.batch(&mut links, &mut known, &mut held, vec![film.clone()]).await.unwrap();
            assert_eq!((held.waiting.len(), counts().await), (1, (5, 0, 1)));
            std::fs::remove_file(&film).unwrap();
            if folder {
                std::fs::create_dir(&film).unwrap();
            }
            assert!(watched.look_again(&mut held, Instant::now() + QUIET).await.is_empty());
            assert_eq!((held.waiting.len(), sizes()[0].1, counts().await), (0, 4, (5, 0, 0)));
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Many of them at once don't keep the watcher's own changes waiting.
    #[tokio::test]
    async fn files_that_waited_together_go_a_few_at_a_time() {
        let root = scan_root("few");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        let mut held = Held::default();
        let start = Instant::now();
        for i in 0..40 {
            let path = root.join(format!("f{i:02}.bin"));
            write_at(&path, "1", 100);
            let was = stamp_of(&std::fs::metadata(&path).unwrap());
            held.waiting.insert(path, Hold { since: start, was, look: start, failed: false });
        }
        let mut turns = Vec::new();
        while held.next_look().is_some() {
            turns.push(watched.look_again(&mut held, start).await.len());
        }
        assert_eq!(turns, [16, 16, 8]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Nobody can read a copy that Windows makes until it is done. It was said to have
    // failed, and was sent right after that.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_file_that_another_program_locks_is_sent_when_it_is_free() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = scan_root("in-use");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let (mut links, mut known, mut held) = (LinksHere::default(), HashMap::new(), Held::default());
        let counts = || async { let s = status.lock().await; (s.uploaded, s.failed, s.queue_depth) };
        let copy = root.join("copy.bin");
        write_at(&copy, "one", 100);
        let lock = || std::fs::OpenOptions::new().write(true).share_mode(0).open(&copy).unwrap();

        let locked = lock();
        watched.note(|s| s.queue_depth += 1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![copy.clone()]).await.unwrap();
        let start = Instant::now();
        assert!(watched.look_again(&mut held, start + Duration::from_secs(5)).await.is_empty());
        assert_eq!((disk.holds().len(), counts().await), (0, (0, 0, 1)));
        drop(locked);
        let ready = watched.look_again(&mut held, start + Duration::from_secs(6)).await;
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!((disk.holds(), counts().await), (vec!["/srv/copy.bin = one".to_string()], (1, 0, 0)));

        // It stays locked: that is told, and it goes when it is named again.
        let locked = lock();
        notes.unchanged.take(&copy);
        watched.note(|s| s.queue_depth += 1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![copy.clone()]).await.unwrap();
        let ready = watched.look_again(&mut held, Instant::now() + Duration::from_secs(10)).await;
        assert_eq!(ready, [copy.clone()]);
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!(counts().await, (1, 0, 1), "one more try");
        let ready = watched.look_again(&mut held, Instant::now() + Held::AGAIN).await;
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!(counts().await, (1, 1, 0));
        drop(locked);
        watched.note(|s| s.queue_depth += 1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![copy.clone()]).await.unwrap();
        assert_eq!(counts().await, (2, 1, 0));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // It stayed unsent until the next edit, however short the trouble was.
    #[tokio::test]
    async fn a_file_that_could_not_be_sent_gets_one_more_try() {
        let root = scan_root("once-more");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let (mut links, mut known, mut held) = (LinksHere::default(), HashMap::new(), Held::default());
        let counts = || async { let s = status.lock().await; (s.uploaded, s.failed, s.queue_depth) };
        let (small, film) = (root.join("a.txt"), root.join("film.mp4"));
        write_at(&small, "one", 100);
        // Its time is yet to come: it may not be whole, and waits for that first.
        write_at(&film, &"x".repeat(1 << 20), 4_000_000_000);
        disk.silent.lock().unwrap().extend(["/srv/a.txt".to_string(), "/srv/film.mp4".into()]);

        watched.note(|s| s.queue_depth += 2).await;
        watched.batch(&mut links, &mut known, &mut held, vec![small.clone(), film.clone()]).await.unwrap();
        let start = Instant::now();
        let ready = watched.look_again(&mut held, start + QUIET).await;
        assert_eq!(ready, [film.clone()]);
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!((disk.holds().len(), counts().await), (0, (0, 0, 2)));
        assert!(watched.look_again(&mut held, start + Duration::from_secs(9)).await.is_empty());
        // Named again meanwhile it goes at once, and is still counted once.
        watched.note(|s| s.queue_depth += 1).await;
        watched.batch(&mut links, &mut known, &mut held, vec![small.clone()]).await.unwrap();
        assert_eq!(counts().await, (0, 0, 2));

        // One of them can be sent by then. Of the other it is told that it failed.
        disk.silent.lock().unwrap().remove("/srv/film.mp4");
        let ready = watched.look_again(&mut held, Instant::now() + Held::AGAIN).await;
        assert_eq!(ready, [small, film]);
        watched.batch(&mut links, &mut known, &mut held, ready).await.unwrap();
        assert_eq!((disk.holds().len(), counts().await), (1, (1, 1, 0)));
        assert!(held.next_look().is_none() && held.let_go.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Saved by way of another file, it was missing for a moment.
    #[tokio::test]
    async fn a_file_that_is_back_since_gets_another_turn() {
        let root = scan_root("back");
        let disk = Disk::default();
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        let mut known = HashMap::new();
        let (first, back) = (root.join("first.bin"), root.join("back.txt"));
        write_at(&first, &"x".repeat(1 << 20), 100);
        watched.note(|s| s.queue_depth += 2).await;
        // What isn't there waits for the upload before it, and comes meanwhile.
        let come = async {
            while disk.made.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            write_at(&back, "back", 100);
        };
        let mut links = LinksHere::default();
        let mut held = Held::default();
        let (more, ()) = tokio::join!(watched.batch(&mut links, &mut known, &mut held, vec![first, back.clone()]), come);
        assert_eq!(more, Ok(vec![back]));
        assert_eq!(status.lock().await.queue_depth, 1);
        handle(&watched, &mut known, &["back.txt"]).await;
        assert_eq!(disk.holds()[0], "/srv/back.txt = back");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // What was saved while a log went up waited behind each word on the log.
    #[tokio::test]
    async fn what_came_during_an_upload_is_taken_together() {
        let (tx, mut queue) = tokio::sync::mpsc::channel(256);
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        for _ in 0..200 {
            tx.send(paths(&["log"])).await.unwrap();
        }
        tx.send(paths(&["log", "mine.txt"])).await.unwrap();
        assert_eq!(all_brought(paths(&["log", "log"]), &mut queue), paths(&["log", "mine.txt"]));
        assert!(queue.try_recv().is_err());

        // Not without end, as the rest of the work has its turn too. All of it comes.
        for i in 0..250 {
            tx.send(vec![PathBuf::from(format!("f{i}"))]).await.unwrap();
        }
        drop(tx);
        let mut sizes = Vec::new();
        while let Some(first) = queue.recv().await {
            sizes.push(all_brought(first, &mut queue).len());
        }
        assert_eq!(sizes, [100, 100, 50]);
    }

    // On Windows and macOS a file is found by its old name too when only its case
    // changed. It was sent under both, and the next start left the two alone.
    #[tokio::test]
    async fn a_name_that_changed_only_in_case_changes_on_the_server() {
        let probe = scan_root("Respelled");
        let folds = folds_case(&probe);
        std::fs::remove_dir_all(&probe).unwrap();
        if !folds {
            return;
        }
        for (ignores_case, together) in [(false, true), (true, true), (false, false)] {
            let root = scan_root("respelled");
            let disk = Disk { ignores_case, ..Disk::default() };
            for name in ["Readme.md", "Docs/Guide/a.txt", "Docs/b.txt", "Docs/c.txt", "Docs/gone.txt", "Docs/uploads/theirs"] {
                disk.put(&format!("/srv/{name}"), "1", 100);
            }
            for name in ["Readme.md", "Docs/Guide/a.txt", "Docs/b.txt", "Docs/c.txt", "Docs/gone.txt"] {
                write_at(&root.join(name), "1", 100);
            }
            let sftp = disk.connect().await;
            let (spec, status) = (MirrorSpec { soft_delete: false, ..spec_with(&[], &["uploads/"], "both") }, status());
            let filter = Filter::new(&spec).unwrap();
            let folds_at = Some(std::fs::canonicalize(&root).unwrap());
            let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at, trash: Default::default() };
            let mut known = local_files(&root, &filter).await;
            std::fs::rename(root.join("Readme.md"), root.join("README.md")).unwrap();
            if together {
                handle(&watched, &mut known, &["Readme.md", "README.md"]).await;
                assert_eq!(status.lock().await.deleted, 0);
                // A folder, by the names of what is in it too, and of a file that was
                // deleted before: the server knew that one by its new path only, and
                // it was kept. It is asked once what is there, not for each of them.
                std::fs::remove_file(root.join("Docs/gone.txt")).unwrap();
                std::fs::rename(root.join("Docs"), root.join("docs")).unwrap();
                disk.lists.lock().unwrap().clear();
                handle(&watched, &mut known, &["Docs/gone.txt", "Docs/b.txt", "Docs/c.txt", "docs", "Docs"]).await;
                let docs = |b: &str, c: &str| {
                    let mut lines = ["README.md", "docs/Guide/a.txt", b, c, "docs/uploads/theirs"].map(|name| format!("/srv/{name} = 1"));
                    lines.sort();
                    lines
                };
                assert_eq!(disk.holds(), docs("docs/b.txt", "docs/c.txt"), "ignores case: {ignores_case}");
                assert_eq!(status.lock().await.deleted, 1);
                assert_eq!(*disk.lists.lock().unwrap(), ["/srv"]);
                // Nor for each file in a folder that is renamed itself.
                disk.lists.lock().unwrap().clear();
                std::fs::rename(root.join("docs/b.txt"), root.join("docs/B.txt")).unwrap();
                std::fs::rename(root.join("docs/c.txt"), root.join("docs/C.txt")).unwrap();
                handle(&watched, &mut known, &["docs/b.txt", "docs/B.txt", "docs/c.txt", "docs/C.txt"]).await;
                assert_eq!(disk.holds(), docs("docs/B.txt", "docs/C.txt"), "ignores case: {ignores_case}");
                assert_eq!(*disk.lists.lock().unwrap(), ["/srv/docs"]);
                // What the mirror skips isn't looked at.
                write_at(&root.join("docs/uploads/mine"), "1", 100);
                let skipped = root.join("Docs/uploads/mine");
                assert_eq!(watched.as_spelled(&mut known, &mut Spellings::default(), skipped.clone()).await, skipped);
                assert_eq!(disk.lists.lock().unwrap().len(), 1);
            } else {
                // The new name first, and it is sent: then the old one goes.
                handle(&watched, &mut known, &["README.md"]).await;
                assert!(disk.holds().contains(&"/srv/Readme.md = 1".to_string()));
                handle(&watched, &mut known, &["Readme.md"]).await;
                assert_eq!(disk.holds()[0], "/srv/Docs/Guide/a.txt = 1");
                assert_eq!(disk.holds().last().unwrap(), "/srv/README.md = 1");
                assert_eq!(disk.holds().len(), 6, "{:?}", disk.holds());
            }
            assert_eq!(status.lock().await.failed, 0);
            assert!(watched.not_sent(&known).await.is_empty(), "{known:?}");
            assert!(!known.contains_key("Readme.md"));
            // It was sent by its new name, and then it changed by the old one.
            write_at(&root.join("Readme.md"), "2", 200);
            handle(&watched, &mut known, &["Readme.md"]).await;
            assert_eq!(disk.holds().iter().filter(|line| line.to_lowercase().contains("readme")).collect::<Vec<_>>(), ["/srv/README.md = 2"]);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    // A folder and a file in it, both renamed, come in any order. The file was
    // looked for in a folder the server didn't have yet by that name.
    #[tokio::test]
    async fn a_folder_changes_its_case_before_what_is_in_it() {
        let root = scan_root("inorder");
        if folds_case(&root) {
            let disk = Disk::default();
            disk.put("/srv/Docs/Readme.md", "1", 100);
            write_at(&root.join("Docs/Readme.md"), "1", 100);
            let sftp = disk.connect().await;
            let (spec, status) = (spec_with(&[], &[], "both"), status());
            let filter = Filter::new(&spec).unwrap();
            let folds_at = Some(std::fs::canonicalize(&root).unwrap());
            let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at, trash: Default::default() };
            let mut known = local_files(&root, &filter).await;
            std::fs::rename(root.join("Docs"), root.join("docs")).unwrap();
            std::fs::rename(root.join("docs/Readme.md"), root.join("docs/README.md")).unwrap();
            handle(&watched, &mut known, &["docs/README.md", "docs/Readme.md", "docs", "Docs"]).await;
            assert_eq!(disk.holds(), ["/srv/docs/README.md = 1"]);
            assert_eq!(known.keys().collect::<Vec<_>>(), ["docs/README.md"]);

            // One the server won't rename is tried once, not for each file in it.
            std::fs::rename(root.join("docs"), root.join("DOCS")).unwrap();
            disk.barred.lock().unwrap().insert("/srv/DOCS".into());
            let mut seen = Spellings::default();
            for path in ["docs/README.md", "docs/x.txt", "docs"] {
                watched.as_spelled(&mut known, &mut seen, root.join(path)).await;
                disk.barred.lock().unwrap().clear();
            }
            assert_eq!(disk.holds(), ["/srv/docs/README.md = 1"]);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The way through another name ended halfway. That name was the one of an
    // unfinished copy, which the next start clears away.
    #[tokio::test]
    async fn a_file_that_is_stuck_between_two_names_is_found_again() {
        let root = scan_root("halfway");
        let disk = Disk { ignores_case: true, ..Disk::default() };
        disk.put("/srv/Readme.md", "1", 100);
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        let bar = |path: &str| disk.barred.lock().unwrap().insert(path.into());
        bar("/srv/README.md");
        let why = watched.rename_there("Readme.md", "README.md").await.unwrap_err();
        assert!(why.starts_with("The server has it as Readme.md: "), "{why}");
        assert_eq!(disk.holds(), ["/srv/Readme.md = 1"]);
        bar("/srv/Readme.md");
        let why = watched.rename_there("Readme.md", "README.md").await.unwrap_err();
        assert!(why.starts_with("The server has it as README.md.submarine-rename: "), "{why}");
        let (moves, _) = start_on(&sftp, &root, "local", false).await.unwrap();
        assert_eq!(moves, ["download-new README.md.submarine-rename"]);
        assert_eq!(disk.holds(), ["/srv/README.md.submarine-rename = 1"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn a_download_without_end_is_stopped_and_leaves_nothing() {
        let root = scan_root("endless-file");
        let sftp = Disk { endless: true, ..Disk::default() }.connect().await;
        let here = root.join("a.txt");
        let download = sftp_download_file(&sftp, "/srv/a.txt", &here, None, 300 * 1024, None);
        let ended = tokio::time::timeout(Duration::from_secs(30), download).await.expect("stopped by itself");
        assert_eq!(ended.unwrap_err(), crate::PAST_ITS_SIZE);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "no part of it is left");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A first sync can take hours, and what was saved here meanwhile was lost
    // when the file's turn came.
    #[tokio::test]
    async fn a_download_leaves_what_was_edited_here_since_the_scan() {
        let root = scan_root("edited-since");
        let disk = Disk::default();
        for name in ["both", "same", "new", "gone"] {
            disk.put(&format!("/srv/{name}"), "theirs", 200);
        }
        for name in ["both", "same", "gone"] {
            write_at(&root.join(name), "old", 100);
        }
        let sftp = disk.connect().await;
        let (work, _) = scan_on(&sftp, &root, "newer", false).await.unwrap();
        assert_eq!(work.len(), 4);
        write_at(&root.join("both"), "mine, just now", 300);
        write_at(&root.join("new"), "mine too", 300);
        std::fs::remove_file(root.join("gone")).unwrap();
        for entry in work {
            let done = sftp_download_file(&sftp, &format!("/srv/{}", entry.path), &root.join(&entry.path), Some(200), u64::MAX, entry.here).await;
            let edited = ["both", "new"].contains(&entry.path.as_str());
            assert_eq!(done, if edited { Err(EDITED_HERE.to_string()) } else { Ok(()) }, "{}", entry.path);
        }
        let holds = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
        assert_eq!(["both", "new", "same", "gone"].map(holds), ["mine, just now", "mine too", "theirs", "theirs"]);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 4, "no part file is left");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A folder that is moved here is named once, and the server may not answer
    // just then: nothing in it was ever sent.
    #[tokio::test]
    async fn a_folder_that_couldnt_be_made_is_looked_into_later() {
        let root = scan_root("no-folder");
        write_at(&root.join("dist/index.html"), "new", 100);
        let disk = Disk::default();
        disk.folders.lock().unwrap().insert("/srv".into());
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let notes = crate::file_watch::Notes::default();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &notes, folds_at: None, trash: Default::default() };
        let (mut known, mut held) = (HashMap::new(), Held::default());
        notes.arrivals.add(&root.join("dist"));
        disk.silent.lock().unwrap().insert("/srv/dist".into());
        let more = watched.batch(&mut LinksHere::default(), &mut known, &mut held, vec![root.join("dist")]).await.unwrap();
        assert!(more.is_empty() && disk.holds().is_empty() && held.look);

        disk.silent.lock().unwrap().clear();
        let paths = watched.not_sent(&known).await;
        assert_eq!(paths, [root.join("dist").join("index.html")]);
        watched.batch(&mut LinksHere::default(), &mut known, &mut held, paths).await.unwrap();
        assert_eq!(disk.holds(), ["/srv/dist/index.html = new"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Without an answer it was taken for no folder, and moved with what the
    // mirror doesn't copy.
    #[tokio::test]
    async fn what_the_server_says_nothing_of_isnt_moved_to_the_trash() {
        let root = scan_root("unknown-gone");
        let disk = Disk::default();
        disk.stock(&["q/1", "q/uploads/theirs"]);
        let sftp = disk.connect().await;
        let (spec, status) = (spec_with(&[], &["uploads/"], "both"), status());
        let filter = Filter::new(&spec).unwrap();
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        disk.silent.lock().unwrap().insert("/srv/q".into());
        bring(&watched, &["q"]).await;
        assert_eq!((disk.trash(), disk.holds_else().len(), status.lock().await.failed), (Vec::new(), 2, 1));
        assert!(!disk.folders.lock().unwrap().iter().any(|path| path.contains("trash")), "nothing was tried");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // One round trip per file, in a row, before anything moved. A folder's
    // listing has them all; a link is the one thing it can't speak for.
    #[tokio::test]
    async fn a_scan_asks_the_server_only_about_links() {
        let root = scan_root("links");
        for rel in ["a.txt", "sub/b.txt", "sub/deep/c.txt", "link.txt"] {
            as_on_the_server(&root, rel);
        }
        std::fs::write(root.join("mine.txt"), b"1").unwrap();
        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/a.txt", File),
                ("/srv/sub", Dir),
                ("/srv/sub/b.txt", File),
                ("/srv/sub/deep", Dir),
                ("/srv/sub/deep/c.txt", File),
                ("/srv/link.txt", Link),
                ("/srv/theirs.txt", File),
            ],
            &[("/srv/link.txt", "/srv/a.txt")],
            &[],
        )
        .await;
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [moved("mine.txt", "upload-new"), moved("theirs.txt", "download-new")]);
        assert_eq!(lab.stats(), ["STAT /srv/link.txt"]);
    }

    // Through a link to a folder on the server there are files the walk
    // doesn't see: not asked about, they would all look new and go up again.
    #[tokio::test]
    async fn what_is_behind_a_link_on_the_server_is_asked_about() {
        let root = scan_root("behind");
        as_on_the_server(&root, "data/x.txt");
        as_on_the_server(&root, "data/deeper/y.txt");
        std::fs::write(root.join("data/mine.txt"), b"1").unwrap();
        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/data", Link),
                ("/srv/data/x.txt", File),
                ("/srv/data/deeper", Dir),
                ("/srv/data/deeper/y.txt", File),
            ],
            &[],
            &[],
        )
        .await;
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        // The link itself is left where it is: a link the server won't follow
        // is no file to download, and the folder it stands for is already here.
        assert_eq!(found, [moved("data/mine.txt", "upload-new")]);
    }

    // A link to a folder: downloading it would open the folder, fail at the
    // first read and leave a part file behind, over and over.
    #[tokio::test]
    async fn a_link_to_a_folder_on_the_server_is_not_a_file_to_download() {
        let lab = Lab::new(
            &[("/srv", Dir), ("/srv/releases", Dir), ("/srv/releases/x.txt", File), ("/srv/current", Link)],
            &[("/srv/current", "/srv/releases")],
            &[],
        )
        .await;
        let mut tree = RemoteTree::default();
        walk_remote(&lab.sftp, "/srv", "/srv", &Filter::default(), &mut tree, &mut 0, &mut HashSet::new(), Tidy::default())
            .await
            .unwrap();
        // The folder it stands for is there to mirror; the link is not a file.
        assert_eq!(tree.found.keys().collect::<Vec<_>>(), ["releases", "releases/x.txt"]);
        // It hides what is below it, so local copies there are asked about one
        // by one instead of taken for files only this device has.
        assert!(tree.hides("current"));
        assert_eq!(lab.stats(), ["STAT /srv/current"]);
    }

    // The file a link leads to is compared by that file's size and time; the
    // link's own say nothing, and sent it again on every run.
    #[tokio::test]
    async fn a_link_to_a_file_on_the_server_is_the_file_it_leads_to() {
        let root = scan_root("filelink");
        as_on_the_server(&root, "now.log");
        let lab = Lab::new(
            &[("/srv", Dir), ("/srv/2026.log", File), ("/srv/now.log", Link)],
            &[("/srv/now.log", "/srv/2026.log")],
            &[],
        )
        .await;
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [moved("2026.log", "download-new")]);
        // Asked about once, by the walk of the server, not again by the local
        // one: the listing can't speak for a link, the answer can.
        assert_eq!(lab.stats(), ["STAT /srv/now.log"]);
    }

    // It may hold copies a look at each one still finds, and calling those new
    // would overwrite them.
    #[tokio::test]
    async fn a_folder_that_will_not_list_is_compared_file_by_file() {
        let root = scan_root("closed");
        as_on_the_server(&root, "closed/x.txt");
        let lab = Lab::new(&[("/srv", Dir), ("/srv/closed", Dir), ("/srv/closed/x.txt", File)], &[], &[]).await;
        lab.list_denied.lock().unwrap().insert("/srv/closed".to_string());
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(lab.stats(), ["STAT /srv/closed/x.txt"]);
    }

    #[tokio::test]
    async fn a_root_that_will_not_list_is_compared_file_by_file_too() {
        let root = scan_root("closedroot");
        as_on_the_server(&root, "x.txt");
        let lab = Lab::new(&[("/srv", Dir), ("/srv/x.txt", File)], &[], &[]).await;
        lab.list_denied.lock().unwrap().insert("/srv".to_string());
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert!(found.is_empty(), "{found:?}");
    }

    // A mirror into a new folder: all of it goes up, and nothing needs asking.
    #[tokio::test]
    async fn a_remote_folder_that_is_not_there_takes_no_questions() {
        let root = scan_root("fresh");
        std::fs::write(root.join("a.txt"), b"1").unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/b.txt"), b"2").unwrap();
        let lab = Lab::new(&[("/srv", Dir)], &[], &[]).await;
        let found = scan_of(&lab, &root, "/srv/fresh", false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [moved("a.txt", "upload-new"), moved("sub/b.txt", "upload-new")]);
        assert!(lab.stats().is_empty(), "{:?}", lab.stats());
    }

    async fn remote_tree(lab: &Lab, remote: &str) -> RemoteTree {
        let mut tree = RemoteTree::default();
        walk_remote(&lab.sftp, remote, remote, &Filter::default(), &mut tree, &mut 0, &mut HashSet::new(), Tidy::default())
            .await
            .unwrap();
        tree
    }

    // A run once ended "done, 0 failed" without them.
    #[tokio::test]
    async fn folders_that_will_not_list_are_told_and_a_download_needs_its_folder() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/closed", Dir), ("/srv/closed/x.txt", File), ("/srv/open.txt", File)], &[], &[]).await;
        lab.list_denied.lock().unwrap().insert("/srv/closed".to_string());
        let tree = remote_tree(&lab, "/srv").await;
        let unlisted: Vec<&str> = tree.unlisted.iter().map(|(rel, _)| rel.as_str()).collect();
        assert_eq!(unlisted, ["closed"]);
        assert!(!tree.no_root);
        assert_eq!(needs_server_folder(Direction::Download, &tree, "/srv"), Ok(()));
        // The root itself.
        lab.list_denied.lock().unwrap().insert("/srv".to_string());
        let tree = remote_tree(&lab, "/srv").await;
        let err = needs_server_folder(Direction::Download, &tree, "/srv").unwrap_err();
        assert!(err.starts_with("Couldn't list the server folder /srv: "), "{err}");
        assert_eq!(needs_server_folder(Direction::Both, &tree, "/srv"), Ok(()));
        // A mistyped path: fine for a mirror that makes it.
        let tree = remote_tree(&lab, "/srv/typo").await;
        assert!(tree.no_root && tree.unlisted.is_empty());
        assert_eq!(needs_server_folder(Direction::Download, &tree, "/srv/typo"), Err("The server has no folder /srv/typo.".to_string()));
        assert_eq!(needs_server_folder(Direction::Upload, &tree, "/srv/typo"), Ok(()));
    }

    // One after the other, 460 folders took half a minute before anything moved,
    // with the server on the same computer.
    #[tokio::test]
    async fn folders_are_looked_into_side_by_side() {
        let mut entries = vec![("/srv".to_string(), Dir)];
        for i in 0..40 {
            let folder = format!("/srv/{}{i:02}", "in/".repeat(i % 4));
            entries.extend([(folder.clone(), Dir), (format!("{folder}/a.txt"), File), (format!("{folder}/deep"), Dir), (format!("{folder}/deep/b.txt"), File)]);
        }
        entries.extend(["/srv/in", "/srv/in/in", "/srv/in/in/in"].map(|folder| (folder.to_string(), Dir)));
        entries.push(("/srv/in/link".into(), Link));
        entries.extend(["/srv/in/in/no\0name", "/srv/in/no\0other"].map(|file| (file.to_string(), File)));
        let entries: Vec<(&str, Node)> = entries.iter().map(|(path, node)| (path.as_str(), *node)).collect();
        let filter = Filter::new(&spec_with(&[], &["08/", "a.txt"], "both")).unwrap();
        let mut found = Vec::new();
        for (folders_at_once, most) in [(0, 1..=1), (1, 1..=1), (4, 2..=4), (16, 5..=16)] {
            let lab = Lab::new(&entries, &[("/srv/in/link", "/srv/00/a.txt")], &[]).await;
            lab.list_denied.lock().unwrap().extend(["/srv/in/09", "/srv/04/deep", "/srv/in/in/in/03"].map(String::from));
            let mut tree = RemoteTree { folders_at_once, ..RemoteTree::default() };
            let (mut scanned, mut dirs) = (0, HashSet::new());
            walk_remote(&lab.sftp, "/srv", "/srv", &filter, &mut tree, &mut scanned, &mut dirs, Tidy::default()).await.unwrap();
            let (dirs, unread, links) = (BTreeSet::from_iter(dirs), BTreeSet::from_iter(tree.unread), BTreeSet::from_iter(tree.links));
            found.push(format!("{:?} {:?} {:?} {scanned} {dirs:?} {unread:?} {links:?}", tree.found, tree.unlisted, tree.unstorable));
            assert_eq!(tree.unlisted.iter().map(|(rel, _)| rel.as_str()).collect::<Vec<_>>(), ["04/deep", "in/09", "in/in/in/03"]);
            // Forty files b.txt less those in four folders, and the link.
            assert_eq!((tree.unstorable, scanned), (["in/in/no\0name", "in/no\0other"].map(String::from).to_vec(), 37));
            let listed = lab.most_listing.swap(0, Ordering::SeqCst);
            assert!(most.contains(&listed), "{folders_at_once}: {listed}");
            // The look through a folder that is to be deleted.
            lab.list_denied.lock().unwrap().clear();
            let all = Filter::default();
            assert_eq!(not_copied_inside(&lab.sftp, "/srv", "/srv/in/in/in", &all, folders_at_once).await, None);
            assert_eq!(not_copied_inside(&lab.sftp, "/srv", "/srv", &all, folders_at_once).await.as_deref(), Some("in/link"));
            let listed = lab.most_listing.load(Ordering::SeqCst);
            assert!(most.contains(&listed), "{folders_at_once}: {listed}");
        }
        assert!(found.iter().all(|same| *same == found[0]), "{found:#?}");
    }

    // A soft delete moved a folder whole, with what the mirror skips in it.
    #[tokio::test]
    async fn a_folder_is_the_mirrors_only_when_all_in_it_is() {
        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/site", Dir),
                ("/srv/site/index.html", File),
                ("/srv/site/css", Dir),
                ("/srv/site/css/a.css", File),
                ("/srv/site/uploads", Dir),
                ("/srv/site/uploads/x.png", File),
                ("/srv/linked", Dir),
                ("/srv/linked/to", Link),
            ],
            &[("/srv/linked/to", "/srv/site/index.html")],
            &[],
        )
        .await;
        async fn inside(lab: &Lab, excludes: &[&str], includes: &[&str], folder: &str) -> Option<String> {
            let filter = Filter::new(&spec_with(includes, excludes, "both")).unwrap();
            not_copied_inside(&lab.sftp, "/srv", folder, &filter, 1).await
        }
        assert_eq!(inside(&lab, &[], &[], "/srv/site").await, None);
        assert_eq!(inside(&lab, &["uploads/"], &[], "/srv/site").await.as_deref(), Some("site/uploads"));
        assert_eq!(inside(&lab, &["*.css"], &[], "/srv/site").await.as_deref(), Some("site/css/a.css"));
        assert_eq!(inside(&lab, &[], &["*.html", "*.css"], "/srv/site").await.as_deref(), Some("site/uploads/x.png"));
        assert_eq!(inside(&lab, &["uploads/"], &[], "/srv/site/css").await, None);
        // A link, which the mirror never copies.
        assert_eq!(inside(&lab, &[], &[], "/srv/linked").await.as_deref(), Some("linked/to"));
        // A folder in it that won't list may hold anything.
        lab.list_denied.lock().unwrap().insert("/srv/site/css".to_string());
        assert_eq!(inside(&lab, &[], &[], "/srv/site").await.as_deref(), Some("site/css"));
    }

    /// Handles these names as when the watcher brings them, all in one batch.
    async fn bring(watched: &Watched<'_>, names: &[&str]) {
        let paths = watched.in_order(names.iter().map(|name| watched.local_root.join(name)).collect()).await;
        assert_eq!(watched.batch(&mut LinksHere::default(), &mut HashMap::new(), &mut Held::default(), paths).await, Ok(Vec::new()));
    }

    // Each deleted file had a folder of its own in the trash, with nothing but its
    // name: of a hundred `index.html`, nobody could tell where they belonged. And
    // each took some fourteen round trips, one after the other.
    #[tokio::test]
    async fn what_is_deleted_keeps_its_place_in_the_trash() {
        let root = scan_root("trashed");
        let disk = Disk::default();
        disk.stock(&["site/index.html", "site/blog/index.html", "site/blog/2024/index.html", "notes/index.html", "notes/kept.txt", "top.txt"]);
        write_at(&root.join("notes/kept.txt"), "notes/kept.txt", 100);
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        // What goes with its folder isn't asked about.
        disk.silent.lock().unwrap().extend(["/srv/site/index.html", "/srv/site/blog", "/srv/site/blog/2024/index.html"].map(String::from));
        bring(&watched, &["site/blog/2024/index.html", "top.txt", "site/blog", "site/index.html", "site", "notes/index.html"]).await;
        assert_eq!(
            disk.trash(),
            [
                "1: notes/index.html = notes/index.html",
                "1: site/blog/2024/index.html = site/blog/2024/index.html",
                "1: site/blog/index.html = site/blog/index.html",
                "1: site/index.html = site/index.html",
                "1: top.txt = top.txt",
            ]
        );
        assert_eq!(disk.holds_else(), ["/srv/notes/kept.txt = notes/kept.txt"]);
        assert_eq!(*disk.moves.lock().unwrap(), ["/srv/notes/index.html", "/srv/site", "/srv/top.txt"]);
        let s = status.lock().await.clone();
        assert_eq!((s.deleted, s.failed), (3, 0));
        // Its folder there is for this login only.
        let modes = disk.modes.lock().unwrap().clone();
        assert_eq!(modes.values().collect::<Vec<_>>(), [&0o700]);
        let name = modes.keys().next().unwrap().strip_prefix("/srv/.submarine-trash/").unwrap();
        assert!(chrono::NaiveDateTime::parse_from_str(name, "%Y%m%d-%H%M%S").is_ok(), "{name}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Some of the files are told of before their folder is.
    #[tokio::test]
    async fn a_delete_that_comes_in_parts_is_whole_in_the_trash() {
        let root = scan_root("parts");
        let disk = Disk::default();
        let all = ["p/a/1", "p/a/2", "p/a/b/3", "p/a/theirs", "p/c/4", "p/c/d/5", "p/e/f/6"];
        disk.stock(&all);
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &["uploads/"], "both"), Filter::new(&spec_with(&[], &["uploads/"], "both")).unwrap(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        bring(&watched, &["p/a/1", "p/a/b/3"]).await;
        bring(&watched, &["p/a/b", "p/a/2", "p/a", "p/c/4", "p"]).await;
        let whole: Vec<String> = all.iter().map(|name| format!("1: {name} = {name}")).collect();
        assert_eq!((disk.trash(), disk.holds_else()), (whole.clone(), Vec::new()));
        assert!(!disk.folders.lock().unwrap().iter().any(|folder| folder.starts_with("/srv/p")), "{:?}", disk.folders);
        // What was untouched there still goes in one move.
        let mut moves = disk.moves.lock().unwrap().clone();
        moves.sort();
        assert_eq!(moves, ["/srv/p/a/1", "/srv/p/a/2", "/srv/p/a/b/3", "/srv/p/a/theirs", "/srv/p/c", "/srv/p/e"]);
        assert_eq!(status.lock().await.failed, 0);

        // A folder with something in it that the mirror doesn't copy stays with that.
        disk.stock(&["q/1", "q/uploads/theirs", "q/r/2"]);
        bring(&watched, &["q/1", "q/r/2", "q/r", "q"]).await;
        assert_eq!(disk.trash(), [whole, vec!["1: q/1 = q/1".into(), "1: q/r/2 = q/r/2".into()]].concat());
        assert_eq!(disk.holds_else(), ["/srv/q/uploads/theirs = q/uploads/theirs"]);
        assert_eq!(status.lock().await.failed, 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Then nothing of it went, or an empty folder stayed behind.
    #[tokio::test]
    async fn a_folder_that_the_server_wont_move_goes_in_parts() {
        let root = scan_root("open");
        let locked = (1..=30).map(|i| format!("/srv/theirs/{i:02}")).chain(["/srv/p/a/open".into(), "/srv/s/4".into()]).collect();
        let disk = Disk { locked, ..Disk::default() };
        let names = ["p/1", "p/a/2", "p/a/b/3", "p/a/open", "p/c/d/4", "q/5"];
        disk.stock(&names);
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        bring(&watched, &["p", "p/1", "p/a", "p/a/2", "p/a/b", "p/a/b/3", "p/a/open", "p/c", "p/c/d", "p/c/d/4", "q", "q/5"]).await;
        assert_eq!(disk.holds_else(), ["/srv/p/a/open = p/a/open"]);
        let rest: Vec<String> = names.iter().filter(|name| **name != "p/a/open").map(|name| format!("1: {name} = {name}")).collect();
        assert_eq!(disk.trash(), rest);
        let folders = |disk: &Disk| disk.folders.lock().unwrap().iter().filter(|path| !path.contains("trash")).cloned().collect::<Vec<_>>();
        assert_eq!(folders(&disk), ["/srv/p", "/srv/p/a"]);
        // What can be moved whole is, and nothing is tried twice.
        let mut moves = std::mem::take(&mut *disk.moves.lock().unwrap());
        moves.sort();
        assert_eq!(moves, ["/srv/p/1", "/srv/p/a/2", "/srv/p/a/b", "/srv/p/c", "/srv/q"]);
        assert_eq!(std::mem::take(&mut *disk.kept.lock().unwrap()), ["/srv/p", "/srv/p/a", "/srv/p/a/open"]);
        let s = status.lock().await.clone();
        assert_eq!((s.deleted, s.failed), (1, 1));

        // With one refusal after the other it leaves the rest of a folder. What has
        // a path of its own has its turn.
        disk.stock(&(0..=30).map(|i| format!("theirs/{i:02}")).collect::<Vec<_>>().iter().map(String::as_str).collect::<Vec<_>>());
        bring(&watched, &["theirs", "theirs/00", "theirs/01"]).await;
        assert_eq!(disk.kept.lock().unwrap().len(), 1 + Trash::REFUSED + 1);
        assert_eq!(std::mem::take(&mut *disk.moves.lock().unwrap()), ["/srv/theirs/00"]);
        let s = status.lock().await.clone();
        assert_eq!((s.deleted, s.failed), (2, 3));

        // Without an answer it ends there.
        disk.stock(&["s/1", "s/2", "s/3", "s/4"]);
        disk.silent.lock().unwrap().insert("/srv/s/2".into());
        bring(&watched, &["s"]).await;
        assert_eq!(*disk.moves.lock().unwrap(), ["/srv/s/3"]);
        assert_eq!(status.lock().await.failed, 4);
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Made anew, and deleted again.
    #[tokio::test]
    async fn nothing_in_the_trash_is_written_over() {
        for overwrites in [false, true] {
            let root = scan_root("twice");
            let disk = Disk { overwrites, ..Disk::default() };
            let sftp = disk.connect().await;
            let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
            let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
            let steps: [(&str, &str, &[&str]); 7] = [
                ("a.txt", "one", &["a.txt"]),
                ("a.txt", "two", &["a.txt"]),
                // The same to a server that ignores case.
                ("A.txt", "three", &["A.txt"]),
                // A folder that goes whole, and then a file that was in it.
                ("b/c.txt", "four", &["b", "b/c.txt"]),
                ("b/c.txt", "five", &["b/c.txt"]),
                // A file where a folder was.
                ("b/d.txt", "six", &["b/d.txt", "b"]),
                ("b", "seven", &["b"]),
            ];
            for (name, text, gone) in steps {
                disk.stock(&[name]);
                disk.put(&format!("/srv/{name}"), text, 100);
                bring(&watched, gone).await;
            }
            assert_eq!(
                disk.trash(),
                ["1: a.txt = one", "2: a.txt = two", "3: A.txt = three", "3: b/c.txt = four", "4: b/c.txt = five", "4: b/d.txt = six", "5: b = seven"],
                "{overwrites}"
            );
            assert_eq!((disk.holds_else(), status.lock().await.failed), (Vec::new(), 0));
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[tokio::test]
    async fn a_delete_much_later_has_a_folder_of_its_own_in_the_trash() {
        let root = scan_root("later");
        let disk = Disk { locked: HashSet::from(["/srv/a/locked".to_string()]), ..Disk::default() };
        disk.stock(&["a/1", "a/2", "a/3", "a/4", "a/locked"]);
        let sftp = disk.connect().await;
        let (spec, filter, status) = (spec_with(&[], &[], "both"), Filter::default(), status());
        let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
        bring(&watched, &["a/1"]).await;
        watched.trash.lock().await.go.as_mut().unwrap().last -= Trash::APART;
        bring(&watched, &["a/2"]).await;
        assert_eq!(disk.trash(), ["1: a/1 = a/1", "2: a/2 = a/2"]);
        // Somebody empties the trash right after that.
        disk.files.lock().unwrap().retain(|path, _| !path.contains("trash"));
        disk.folders.lock().unwrap().retain(|path| !path.contains("trash"));
        bring(&watched, &["a/3"]).await;
        assert_eq!((disk.trash(), status.lock().await.failed), (vec!["1: a/3 = a/3".to_string()], 0));
        // One that the server doesn't let go is no reason for another folder.
        disk.stock(&["a/5"]);
        bring(&watched, &["a/2", "a/locked", "a/5"]).await;
        assert_eq!((disk.trash(), status.lock().await.failed), (vec!["1: a/3 = a/3".to_string(), "1: a/5 = a/5".into()], 1));
        let gos = |path: &&String| path.starts_with("/srv/.submarine-trash/") && path.matches('/').count() == 3;
        assert_eq!(disk.folders.lock().unwrap().iter().filter(gos).count(), 1);
        // Where nothing can be moved there, the file stays.
        watched.trash.lock().await.go = None;
        disk.silent.lock().unwrap().insert("/srv/.submarine-trash".into());
        bring(&watched, &["a/4"]).await;
        assert_eq!((disk.holds_else(), status.lock().await.failed), (vec!["/srv/a/4 = a/4".to_string(), "/srv/a/locked = a/locked".into()], 2));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A renamed file was missing on a website while it was sent by its new name.
    #[tokio::test]
    async fn what_is_gone_goes_after_what_is_here() {
        let root = scan_root("order");
        for name in ["a.txt", "new/b.txt", "\u{df}/c.txt", "node_modules/x.js"] {
            write_at(&root.join(name), "1", 100);
        }
        // Two names that differ only in case, also to Windows, which takes others
        // for one. (macOS takes these for one too: then neither is gone.)
        let (old, new) = ("\u{1e9e}", "\u{df}/c.txt");
        let two = !root.join(old).exists();
        let names = ["new/b.txt", "old/b/c.txt", "a.txt", "node_modules/x.js", old, "old", "new", "z.txt", "old/b", new];
        for (soft_delete, expected) in [
            (true, [old, "new", "a.txt", "new/b.txt", new, "old", "old/b", "old/b/c.txt", "z.txt", "node_modules/x.js"]),
            (false, [old, "new", "new/b.txt", new, "a.txt", "old/b/c.txt", "old/b", "old", "z.txt", "node_modules/x.js"]),
        ] {
            if !two {
                break;
            }
            let spec = MirrorSpec { soft_delete, ..spec_with(&[], &["node_modules/"], "both") };
            let (filter, status, sftp) = (Filter::new(&spec).unwrap(), status(), Disk::default().connect().await);
            let watched = Watched { app: None, session_id: "s", mirror_id: "m", local_root: &root, spec: &spec, filter: &filter, sftp: &sftp, uploads: &Uploads::default(), status: &status, at_once: 4, folders_at_once: 4, notes: &Default::default(), folds_at: None, trash: Default::default() };
            let ordered = watched.in_order(names.iter().map(|name| root.join(name)).collect()).await;
            assert_eq!(ordered.iter().map(|path| watched.rel_of(path)).collect::<Vec<_>>(), expected);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    // The walk of the server leaves the trash out: a local folder of that name
    // is still compared with what is there.
    #[tokio::test]
    async fn what_the_remote_walk_leaves_out_is_still_compared() {
        let root = scan_root("trash");
        as_on_the_server(&root, ".submarine-trash/1/old.txt");
        let lab = Lab::new(&[("/srv", Dir), ("/srv/.submarine-trash", Dir), ("/srv/.submarine-trash/1", Dir), ("/srv/.submarine-trash/1/old.txt", File)], &[], &[]).await;
        let found = scan(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_listing_speaks_for_a_plain_file_with_a_size_and_a_time() {
        let plain = FileAttributes { permissions: Some(0o100644), size: Some(1), mtime: Some(2), ..Default::default() };
        assert!(RemoteTree::describes_a_file(&plain));
        let without = |change: fn(&mut FileAttributes)| {
            let mut attr = plain.clone();
            change(&mut attr);
            RemoteTree::describes_a_file(&attr)
        };
        assert!(!without(|a| a.size = None));
        assert!(!without(|a| a.mtime = None));
        assert!(!without(|a| a.permissions = None), "a server that sends no type");
        assert!(!without(|a| a.permissions = Some(0o120777)), "a link");
        assert!(!without(|a| a.permissions = Some(0o040755)), "a folder");
    }

    // What a local folder may meet on the server without the walk having seen
    // what is in it.
    #[test]
    fn what_a_remote_entry_may_hide() {
        let mut tree = RemoteTree::default();
        let with_mode = |mode| FileAttributes { permissions: mode, ..Default::default() };
        tree.found.insert("dir".into(), with_mode(Some(0o040755)));
        tree.found.insert("file".into(), with_mode(Some(0o100644)));
        tree.found.insert("link".into(), with_mode(Some(0o120777)));
        tree.found.insert("untyped".into(), with_mode(None));
        tree.unread.insert("closed".into());
        for rel in ["link", "untyped", "closed"] {
            assert!(tree.hides(rel), "{rel}");
        }
        for rel in ["dir", "file", "not-there"] {
            assert!(!tree.hides(rel), "{rel}");
        }
    }

    // Stop can cut a transfer in two. What that leaves must not come back as a
    // file of the user's, on either side, and a real start clears it away.
    #[tokio::test]
    async fn what_a_cut_transfer_left_never_moves_and_is_cleared_away() {
        assert!(Filter::default().skips("a/b.txt.submarine-tmp", false));
        let root = std::env::temp_dir().join(format!("sub-mirror-left-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("mine.txt"), b"1").unwrap();
        let cut_down = root.join("cut.txt.submarine-tmp");
        std::fs::write(&cut_down, b"part").unwrap();
        let cut_up = "/srv/up.txt.submarine-tmp";
        let lab = Lab::new(&[("/srv", Dir), ("/srv/theirs.txt", File), (cut_up, File)], &[], &[]).await;
        let moved = [
            ("mine.txt".to_string(), "upload-new".to_string()),
            ("theirs.txt".to_string(), "download-new".to_string()),
        ];
        // A preview changes nothing.
        assert_eq!(scan(&lab, &root, false).await, moved);
        assert!(cut_down.exists());
        assert!(lab.left().iter().any(|path| path == cut_up));
        assert_eq!(scan(&lab, &root, true).await, moved);
        let gone = !cut_down.exists();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(gone, "the local leftover");
        assert_eq!(lab.left(), ["/srv", "/srv/theirs.txt"]);
    }

    #[tokio::test]
    async fn a_scan_hears_the_stop_signal() {
        let (tx, mut rx) = oneshot::channel();
        tx.send(()).unwrap();
        assert_eq!(unless_stopped(&mut rx, std::future::pending::<u32>()).await, None);
        let (_tx, mut rx) = oneshot::channel::<()>();
        assert_eq!(unless_stopped(&mut rx, async { 7 }).await, Some(7));
    }

    /// A mirror whose worker is `work`, in the map as `start` would put it.
    async fn running(work: impl std::future::Future<Output = ()> + Send + 'static) -> (MirrorMap, oneshot::Receiver<()>, oneshot::Receiver<()>) {
        let (stop_tx, stop_rx) = oneshot::channel();
        let (abort_tx, abort_rx) = oneshot::channel();
        let map: MirrorMap = Arc::new(Mutex::new(HashMap::new()));
        let status = MirrorStatus {
            id: "m".into(),
            session_id: "s".into(),
            local: String::new(),
            remote: String::new(),
            direction: "both".into(),
            state: "scanning".into(),
            queue_depth: 0,
            uploaded: 0,
            downloaded: 0,
            deleted: 0,
            scanned: 0,
            transfer_total: 0,
            transfer_done: 0,
            failed: 0,
            case_skipped: 0,
            once: false,
            last_event_ms: 0,
            error: None,
        };
        map.lock().await.insert("m".into(), ActiveMirror {
            status: Arc::new(Mutex::new(status)),
            stop_tx: Mutex::new(Some(stop_tx)),
            abort_tx: Mutex::new(Some(abort_tx)),
            join: Mutex::new(Some(tauri::async_runtime::spawn(work))),
        });
        (map, stop_rx, abort_rx)
    }

    // A worker stuck on a server that stopped answering must not hold up Stop,
    // Disconnect or Lock: it is cut off once its time is up.
    #[tokio::test]
    async fn a_worker_that_does_not_stop_is_cut_off() {
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let (map, _stop_rx, abort_rx) = running(async move {
            let _ = done_rx.await;
        })
        .await;
        // What `start` does with the signal: here it ends the "worker".
        tokio::spawn(async move {
            if abort_rx.await.is_ok() {
                let _ = done_tx.send(());
            }
        });
        let stopped = stop_within(&map, "m", Duration::from_millis(50));
        tokio::time::timeout(Duration::from_secs(10), stopped).await.expect("didn't hang").unwrap();
    }

    #[tokio::test]
    async fn a_worker_that_stops_in_time_is_left_to_finish() {
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let (map, stop_rx, mut abort_rx) = running(async move {
            let _ = done_rx.await;
        })
        .await;
        tokio::spawn(async move {
            if stop_rx.await.is_ok() {
                let _ = done_tx.send(());
            }
        });
        stop_within(&map, "m", Duration::from_secs(10)).await.unwrap();
        assert!(matches!(abort_rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)), "never told to abort");
    }

    #[tokio::test]
    async fn a_mirror_does_not_write_where_the_path_policy_says_no() {
        let lab = Lab::new(&[("/srv", Dir), ("/srv/x.desktop", File)], &[], &[]).await;
        let root = std::env::temp_dir().join(format!("sub-mirror-policy-{}", std::process::id()));
        let local = root.join(".config").join("autostart").join("x.desktop");
        let err = sftp_download_file(&lab.sftp, "/srv/x.desktop", &local, None, u64::MAX, None).await.unwrap_err();
        assert!(err.contains("auto-run"), "{}", err);
        assert!(!root.exists());
    }

    fn hits(pattern: &str, rel: &str, is_dir: bool) -> bool {
        Pattern::new(pattern).unwrap().unwrap().hits(rel, is_dir)
    }

    #[test]
    fn a_glob_names_a_name_anywhere_or_a_path_from_the_top() {
        // Without a "/": any name in the path.
        assert!(hits("*.sql", "db.sql", false));
        assert!(hits("*.sql", "a/b/db.sql", false));
        assert!(!hits("*.sql", "db.sql.gz", false));
        assert!(!hits("*.sql", "db.sqlx", false));
        // A folder it names comes with all that is in it.
        assert!(hits("cache*", "app/cache-1/x.txt", false));
        // `?` is one character of a name.
        assert!(hits("v?.txt", "v1.txt", false));
        assert!(!hits("v?.txt", "v10.txt", false));
        assert!(!hits("a?b", "a/b", false));
        // With a "/": the path from the top folder. A "/" in front changes nothing.
        assert!(hits("backups/*.sql", "backups/a.sql", false));
        assert!(!hits("backups/*.sql", "old/backups/a.sql", false));
        assert!(!hits("backups/*.sql", "backups/x/a.sql", false));
        assert!(hits("/backups/*.sql", "backups/a.sql", false));
        assert!(hits("backups/*", "backups/x/a.sql", false), "a folder it names");
        // `**` is any number of folders, none too.
        assert!(hits("backups/**/*.sql", "backups/a.sql", false));
        assert!(hits("backups/**/*.sql", "backups/x/y/a.sql", false));
        assert!(!hits("backups/**/*.sql", "other/x/a.sql", false));
        assert!(hits("**/logs/*", "logs/a", false));
        assert!(hits("**/logs/*", "srv/app/logs/a", false));
        assert!(!hits("**/logs/*", "srv/app/mylogs/a", false));
        assert!(hits("src/**.rs", "src/a/b.rs", false));
        assert!(!hits("src/**.rs", "lib/a.rs", false));
        // A "/" at the end: folders only.
        assert!(hits("tmp*/", "tmp1", true));
        assert!(hits("tmp*/", "tmp1/a.txt", false));
        assert!(!hits("tmp*/", "tmp1", false));
        // Other characters are themselves, and a "\" is a "/".
        assert!(hits("a+b (1)*.txt", "a+b (1) copy.txt", false));
        assert!(!hits("a.b*", "axb", false));
        assert!(hits("backups\\*.sql", "backups/a.sql", false));
    }

    #[test]
    fn a_pattern_without_wildcards_is_found_anywhere_in_the_path() {
        assert!(hits("secret", "a/my-secret.txt", false));
        assert!(hits("build/", "build", true));
        assert!(hits("build/", "src/build/x.o", false));
        assert!(!hits("build/", "build", false), "a file of that name");
        assert!(hits("/build/", "build/x.o", false));
        assert!(!hits("/build/", "mybuild/x.o", false));
        // With a "/" at the end: a folder's whole name, as "/build/" is.
        assert!(!hits("build/", "mybuild/x.o", false));
        assert!(!hits("log/", "blog", true));
        assert!(!hits("log/", "a/catalog/x", false));
        assert!(hits("log/", "a/log", true));
        assert!(hits("log/", "a/log/b/x", false));
        assert!(hits("src/log/", "x/src/log/y", false));
        assert!(!hits("src/log/", "mysrc/log/y", false));
        // Without one: anywhere, as before.
        assert!(hits("log", "blog", true));
        assert!(hits("log", "app.log", false));
        assert!(Pattern::new("  ").unwrap().is_none());
    }

    #[test]
    fn every_mirror_skips_version_control_packages_and_leftovers() {
        let filter = Filter::default();
        for (rel, is_dir) in [
            (".git", true),
            ("a/.git/config", false),
            ("node_modules", true),
            ("web/node_modules/x/y.js", false),
            ("a/.DS_Store", false),
            ("Thumbs.db", false),
            ("x.swp", false),
            ("big.iso.part", false),
            ("big.iso.crdownload", false),
            ("a.txt.submarine-tmp", false),
            // In a folder left out by its ending, as the watcher asks.
            ("build.tmp/a.txt", false),
            ("x/dl.part/sub/b.bin", false),
        ] {
            assert!(filter.skips(rel, is_dir), "{rel}");
        }
        for (rel, is_dir) in [
            (".gitignore", false),
            (".github", true),
            ("my_node_modules.txt", false),
            ("notes.txt", false),
            // Bare repositories: a backup of a folder of them copied nothing.
            ("project.git", true),
            ("project.git/HEAD", false),
            ("repos/project.git/objects/ab/cdef", false),
            ("my_node_modules/a.js", false),
        ] {
            assert!(!filter.skips(rel, is_dir), "{rel}");
        }
        // No "Only these": every file.
        assert!(filter.keeps("any/thing.txt", false));
    }

    // A mirror saved before there were globs keeps skipping all it skipped,
    // but for a word that ends in "/": that names a folder's whole name now.
    #[test]
    fn what_a_skip_left_out_before_it_still_leaves_out() {
        // The skips as they were; a folder was also asked about with its "/".
        fn before(rel: &str, is_dir: bool, pattern: &str) -> bool {
            let one = |rel: &str| {
                let p = pattern.trim();
                builtin_skip(rel)
                    || (!p.is_empty()
                        && match p.strip_prefix("*.") {
                            Some(ext) => rel.ends_with(&format!(".{}", ext)),
                            None => rel.contains(p),
                        })
            };
            one(rel) || (is_dir && one(&format!("{}/", rel)))
        }
        let patterns = ["*.log", "*.tar.gz", "*.d/", "secret", ".env", "build/", "/build", "logs/old", " cache ", "x", ""];
        let paths = [
            ("app.log", false),
            ("var/app.log", false),
            ("var/app.log.1", false),
            ("a/b.tar.gz", false),
            ("my-secret.txt", false),
            ("secrets", true),
            ("app/.env", false),
            ("app/.env.local", false),
            ("build", true),
            ("src/build", true),
            ("build/x.o", false),
            ("mybuild", true),
            ("src/build.rs", false),
            ("logs/old", true),
            ("logs/old/1.txt", false),
            ("logs/older.txt", false),
            ("conf.d", true),
            ("etc/conf.d", true),
            ("etc/conf.d/x", false),
            ("cache", true),
            ("deep/cache/x", false),
            ("x", false),
            ("y/x", true),
            ("notes.txt", false),
            (".git", true),
            ("node_modules", true),
            ("a.swp", false),
        ];
        // Whether a word that ends in "/" finds a whole name in `rel`.
        let whole = |rel: &str, pattern: &str| {
            let p = pattern.trim();
            !p.ends_with('/') || p.starts_with('/') || p.contains(['*', '?']) || format!("/{rel}/").contains(&format!("/{p}"))
        };
        let (mut skipped, mut changed) = (0, Vec::new());
        for pattern in patterns {
            let filter = Filter::new(&spec_with(&[], &[pattern], "both")).unwrap();
            for (rel, is_dir) in paths {
                if before(rel, is_dir, pattern) {
                    skipped += 1;
                    if whole(rel, pattern) || Filter::default().skips(rel, is_dir) {
                        assert!(filter.skips(rel, is_dir), "{pattern:?} {rel}");
                    } else {
                        assert!(!filter.skips(rel, is_dir), "{pattern:?} {rel}");
                        changed.push(format!("{pattern} {rel}"));
                    }
                }
            }
        }
        assert!(skipped > 40, "{skipped}");
        assert_eq!(changed, ["build/ mybuild"], "the one change among these");
    }

    #[test]
    fn a_direction_is_read_and_one_not_known_is_refused() {
        let of = |direction: &str| Direction::of(&spec_with(&[], &[], direction));
        assert_eq!(of("both"), Ok(Direction::Both));
        assert_eq!(of(""), Ok(Direction::Both));
        assert_eq!(of("download"), Ok(Direction::Download));
        assert_eq!(of("upload"), Ok(Direction::Upload));
        assert!(of("sideways").is_err());
        // A mirror saved before there were directions copies both ways.
        let saved: MirrorSpec = serde_json::from_str(r#"{"local":"/a","remote":"/b","excludes":["*.log"]}"#).unwrap();
        assert_eq!((saved.direction.as_str(), saved.includes.len()), ("both", 0));
        let spec = MirrorSpec { conflict_resolution: "newer".into(), ..spec_with(&[], &[], "both") };
        assert_eq!(Direction::Both.conflict_mode(&spec), "newer");
        assert_eq!(Direction::Download.conflict_mode(&spec), "remote");
        assert_eq!(Direction::Upload.conflict_mode(&spec), "local");
    }

    #[test]
    fn one_way_leaves_the_moves_that_go_that_way() {
        let entry = |path: &str, size: u64, action: &str| DryRunEntry { path: path.into(), size, action: action.into(), here: None };
        let after = |direction| {
            let mut moves = vec![
                entry("a", 1, "upload-new"),
                entry("b", 10, "download-modified"),
                entry("c", 100, "download-new"),
                entry("d", 1000, "upload-modified"),
            ];
            let mut total = 1111;
            one_way(direction, &mut moves, &mut total);
            (moves.into_iter().map(|e| e.path).collect::<String>(), total)
        };
        assert_eq!(after(Direction::Both), ("abcd".to_string(), 1111));
        assert_eq!(after(Direction::Download), ("bc".to_string(), 110));
        assert_eq!(after(Direction::Upload), ("ad".to_string(), 1001));
    }

    // A backup of a server folder's .sql files less an old one, and the same
    // mirror the other ways.
    #[tokio::test]
    async fn a_scan_takes_what_the_patterns_name_the_mirror_s_way() {
        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/db", Dir),
                ("/srv/db/same.sql", File),
                ("/srv/db/theirs.sql", File),
                ("/srv/db/both.sql", File),
                ("/srv/db/old", Dir),
                ("/srv/db/old/skipped.sql", File),
                ("/srv/readme.md", File),
                ("/srv/link", Link),
            ],
            &[("/srv/link", "/srv/db")],
            &[],
        )
        .await;
        for (direction, expected) in [
            ("both", vec![moved("db/both.sql", "upload-modified"), moved("db/mine.sql", "upload-new"), moved("db/theirs.sql", "download-new")]),
            ("download", vec![moved("db/both.sql", "download-modified"), moved("db/theirs.sql", "download-new")]),
            ("upload", vec![moved("db/both.sql", "upload-modified"), moved("db/mine.sql", "upload-new")]),
        ] {
            let root = scan_root("only");
            as_on_the_server(&root, "db/same.sql");
            std::fs::write(root.join("db/mine.sql"), b"1").unwrap();
            // Bigger and newer here: the side the mirror copies from wins.
            std::fs::write(root.join("db/both.sql"), b"22").unwrap();
            std::fs::write(root.join("notes.txt"), b"1").unwrap();
            std::fs::create_dir_all(root.join("db/old")).unwrap();
            std::fs::write(root.join("db/old/mine.sql"), b"1").unwrap();
            let spec = spec_with(&["*.sql"], &["old/"], direction);
            let found = scan_spec(&lab, &root, "/srv", &spec, Tidy::default()).await;
            std::fs::remove_dir_all(&root).unwrap();
            assert_eq!(found, expected, "{direction}");
        }
        // Not even the link "Only these" doesn't take was asked about.
        assert!(lab.stats().is_empty(), "{:?}", lab.stats());
    }

    // The same content with two times: a run gives the copy on the side it
    // writes to the other's time, so it isn't hashed again; a preview neither.
    #[tokio::test]
    async fn the_same_file_gets_one_time_only_where_a_run_writes() {
        for (direction, tidy, there, here) in [
            ("both", Tidy::default(), false, false),
            ("both", Direction::Both.tidy(), true, false),
            ("upload", Direction::Upload.tidy(), true, false),
            ("download", Direction::Download.tidy(), false, true),
        ] {
            let root = scan_root("times");
            // Empty, as on the server, but from now and not then.
            std::fs::write(root.join("same.txt"), b"").unwrap();
            let lab = Lab::new(&[("/srv", Dir), ("/srv/same.txt", File)], &[], &[]).await;
            let found = scan_spec(&lab, &root, "/srv", &spec_with(&[], &[], direction), tidy).await;
            let time = filetime::FileTime::from_last_modification_time(&std::fs::metadata(root.join("same.txt")).unwrap());
            std::fs::remove_dir_all(&root).unwrap();
            let log = lab.log();
            assert!(found.is_empty(), "{direction}: {found:?}");
            assert!(log.iter().any(|line| line == "OPEN /srv/same.txt"), "{direction}: hashed {log:?}");
            assert_eq!(log.iter().any(|line| line == "SETSTAT /srv/same.txt"), there, "{direction}: {log:?}");
            assert_eq!(time.unix_seconds() == i64::from(SERVER_TIME), here, "{direction}");
        }
    }

    // What a cut copy left goes only where the run writes.
    #[tokio::test]
    async fn a_one_way_run_clears_leftovers_only_where_it_writes() {
        for (direction, here, there) in [("download", true, false), ("upload", false, true)] {
            let root = scan_root("cut");
            let cut_down = root.join("cut.txt.submarine-tmp");
            std::fs::write(&cut_down, b"part").unwrap();
            let cut_up = "/srv/up.txt.submarine-tmp";
            let lab = Lab::new(&[("/srv", Dir), (cut_up, File)], &[], &[]).await;
            let spec = spec_with(&[], &[], direction);
            let found = scan_spec(&lab, &root, "/srv", &spec, Direction::of(&spec).unwrap().tidy()).await;
            let cleared_here = !cut_down.exists();
            std::fs::remove_dir_all(&root).unwrap();
            assert!(found.is_empty(), "{direction}: {found:?}");
            assert_eq!(cleared_here, here, "{direction}: here");
            assert_eq!(!lab.left().iter().any(|path| path == cut_up), there, "{direction}: there");
        }
    }

    #[test]
    fn the_first_sync_makes_folders_where_it_writes_and_of_what_it_takes() {
        let local: Vec<String> = ["only-here", "only-here/deep", "both", "sql-dumps"].map(String::from).to_vec();
        let remote: HashSet<String> = ["only-there", "both", "sql-there"].map(String::from).into_iter().collect();
        let make = |direction: &str, includes: &[&str]| {
            let spec = spec_with(includes, &[], direction);
            let (up, down) = folders_to_make(Direction::of(&spec).unwrap(), &Filter::new(&spec).unwrap(), &local, &remote);
            (up.into_iter().map(String::as_str).collect::<Vec<_>>(), down.into_iter().map(String::as_str).collect::<Vec<_>>())
        };
        assert_eq!(make("both", &[]), (vec!["only-here", "only-here/deep", "sql-dumps"], vec!["only-there", "sql-there"]));
        assert_eq!(make("download", &[]), (vec![], vec!["only-there", "sql-there"]));
        assert_eq!(make("upload", &[]), (vec!["only-here", "only-here/deep", "sql-dumps"], vec![]));
        assert_eq!(make("both", &["sql*/"]), (vec!["sql-dumps"], vec!["sql-there"]));
        // The files a pattern takes come with their folders; no empty ones.
        assert_eq!(make("both", &["*.sql"]), (vec![], vec![]));
    }

    #[test]
    fn a_path_gone_here_goes_there_only_when_the_mirror_takes_it() {
        let none = Filter::default();
        assert!(may_delete(&none, "a.txt", Some(false)));
        assert!(may_delete(&none, "src", Some(true)));
        // A packages folder was never copied, so it is never deleted (it was,
        // as its name has no "/").
        assert!(!may_delete(&none, "node_modules", Some(true)));
        assert!(!may_delete(&none, "web/node_modules", None));
        assert!(may_delete(&none, "link", None));
        let sql = Filter::new(&spec_with(&["*.sql"], &["tmp*/"], "both")).unwrap();
        assert!(may_delete(&sql, "db/a.sql", Some(false)));
        assert!(!may_delete(&sql, "db", Some(true)), "a folder that may hold other files");
        assert!(!may_delete(&sql, "notes.txt", Some(false)));
        assert!(!may_delete(&sql, "tmp1", Some(true)));
        assert!(!may_delete(&sql, "tmp1/a.sql", Some(false)));
        // Not knowing what it is: taken as a file, and not skipped as a folder.
        assert!(may_delete(&sql, "x.sql", None));
        assert!(!may_delete(&sql, "tmp2.sql", None));
    }

    /// What a scan both ways would move, with names compared without letter
    /// case (`on`) as on Windows or macOS, and the names it left alone.
    async fn scan_case(lab: &Lab, root: &Path, on: bool) -> (Vec<(String, String)>, Vec<String>) {
        let filter = Filter::default();
        let (mut out, mut total, mut seen, mut scanned, mut tree) = (Vec::new(), 0, HashSet::new(), 0, RemoteTree::default());
        walk_remote(&lab.sftp, "/srv", "/srv", &filter, &mut tree, &mut scanned, &mut HashSet::new(), Tidy::default())
            .await
            .unwrap();
        tree.case = CaseClashes::of_server(on, &tree.found);
        walk_local(root, root, "/srv", &filter, &lab.sftp, "local", &mut tree, &mut out, &mut total, &mut seen, &mut scanned, &mut Vec::new(), Tidy::default())
            .await
            .unwrap();
        remote_only(&tree, &filter, &seen, &mut out, &mut total);
        let mut found: Vec<(String, String)> = out.into_iter().map(|e| (e.path, e.action)).collect();
        found.sort();
        (found, tree.case.shown())
    }

    // The server's A.txt and a.txt were copied onto one file here, and the
    // next scan copied that file over the server's A.txt.
    #[tokio::test]
    async fn names_that_differ_only_in_case_are_left_alone_where_case_is_one() {
        let lab = Lab::new(
            &[
                ("/srv", Dir),
                ("/srv/A.txt", File),
                ("/srv/a.txt", File),
                ("/srv/Docs", Dir),
                ("/srv/Docs/x.txt", File),
                ("/srv/docs", Dir),
                ("/srv/docs/x.txt", File),
                ("/srv/docs/y.txt", File),
                ("/srv/README.md", File),
                ("/srv/same.txt", File),
                ("/srv/new.txt", File),
            ],
            &[],
            &[],
        )
        .await;
        let root = scan_root("case");
        // Here in another case than on the server.
        std::fs::write(root.join("readme.md"), b"mine").unwrap();
        as_on_the_server(&root, "same.txt");
        std::fs::write(root.join("mine.txt"), b"1").unwrap();
        let (found, shown) = scan_case(&lab, &root, true).await;
        assert_eq!(found, [moved("mine.txt", "upload-new"), moved("new.txt", "download-new")]);
        // What is below a clashing folder goes with it, unnamed.
        assert_eq!(shown, ["A.txt", "Docs", "README.md", "a.txt", "docs", "readme.md"]);
        // Where case is told apart, each name is a file of its own.
        let (found, shown) = scan_case(&lab, &root, false).await;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found,
            [
                moved("A.txt", "download-new"),
                moved("Docs/x.txt", "download-new"),
                moved("README.md", "download-new"),
                moved("a.txt", "download-new"),
                moved("docs/x.txt", "download-new"),
                moved("docs/y.txt", "download-new"),
                moved("mine.txt", "upload-new"),
                moved("new.txt", "download-new"),
                moved("readme.md", "upload-new"),
            ]
        );
        assert!(shown.is_empty());
    }

    #[test]
    fn a_folder_says_whether_it_tells_case_apart() {
        let root = scan_root("Case");
        let folds = folds_case(&root);
        std::fs::remove_dir_all(&root).unwrap();
        // Windows and macOS as they come; Linux tells case apart.
        if cfg!(any(windows, target_os = "macos")) {
            assert!(folds);
        } else if cfg!(target_os = "linux") {
            assert!(!folds);
        }
    }
}

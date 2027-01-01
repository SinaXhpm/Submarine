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
//!      attaches a debounced FS watcher and processes events one at a time
//!      through a worker. Each event reduces to a single action — Upload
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
//! nuke the remote copy. The user can flip `soft_delete = false` per
//! mirror if they actually want hard deletes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode, DebouncedEventKind};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, Mutex, RwLock};
use tokio::task::JoinSet;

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
/// mirror saved before there were globs still skips all it skipped then.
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

/// The skips every mirror has: version control, packages, and the files
/// editors and cut copies leave behind.
fn builtin_skip(path: &str) -> bool {
    const FOLDERS: &[&str] = &[".git", "node_modules"];
    const FILES: &[&str] = &[".DS_Store", "Thumbs.db"];
    const ENDINGS: &[&str] = &[".swp", ".swo", ".tmp", ".part", MIRROR_TEMP];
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
async fn open_sftp(handle: &Arc<RwLock<russh::client::Handle<ClientHandler>>>) -> Result<SftpSession, String> {
    // A server without SFTP gets file access over shell commands.
    crate::open_sftp(handle).await.map(|(sftp, _)| sftp).map_err(|e| format!("sftp init: {}", e))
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
    async fn open(&self) -> Result<Arc<SftpSession>, String> {
        match self {
            Files::Ssh(handle) => Ok(Arc::new(open_sftp(handle).await?)),
            Files::Ftp { sftp, .. } => Ok(Arc::clone(sftp)),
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
}

/// Equivalent of `mkdir -p` over SFTP. Walks the path components and
/// creates each missing intermediate directory. A directory that turns out
/// to be there after all counts as success, since two mirror tasks may race
/// to create the same parent.
async fn sftp_mkdir_p(sftp: &SftpSession, path: &str) -> Result<(), String> {
    // Nearly always it is there: every upload comes through here, and a round
    // trip per level of the path, per file, is most of what a small file costs.
    if sftp.metadata(path).await.is_ok() {
        return Ok(());
    }
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').filter(|p| !p.is_empty()).collect();
    let mut cur = String::from("/");
    for p in parts {
        if cur != "/" { cur.push('/'); }
        cur.push_str(p);
        // Stat first so we don't churn through CREATE errors on every level.
        if sftp.metadata(&cur).await.is_ok() { continue; }
        if let Err(e) = sftp.create_dir(&cur).await {
            // Refused: the first sync runs several transfers at a time, and
            // another one may have made this directory since the stat above.
            // The answer itself can't tell us (OpenSSH says a bare "Failure"
            // for a directory that exists, not "already exists"), so look
            // again: what counts is that it is there now.
            if sftp.metadata(&cur).await.is_err() {
                return Err(format!("mkdir {}: {}", cur, e));
            }
        }
    }
    Ok(())
}

async fn sftp_remote_mtime(sftp: &SftpSession, path: &str) -> Option<u64> {
    let attr: FileAttributes = sftp.metadata(path).await.ok()?;
    // russh-sftp exposes mtime as Option<u32> seconds since epoch.
    attr.mtime.map(|t| t as u64)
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
/// permissions and its owner (`Replaced`): a script stays runnable, and a file
/// only its owner may read stays one. `is_new`: the scan found nothing there,
/// so there's nothing to ask about.
async fn sftp_upload_file(sftp: &SftpSession, local: &Path, remote: &str, is_new: bool) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(remote).parent() {
        let pstr = parent.to_string_lossy().replace('\\', "/");
        if !pstr.is_empty() && pstr != "/" {
            sftp_mkdir_p(sftp, &pstr).await?;
        }
    }
    let there = if is_new { None } else { Replaced::at(sftp, remote).await };
    let remote = there.as_ref().map_or(remote, |r| r.path.as_str());
    let tmp = format!("{}.submarine-tmp", remote);
    let local_meta = tokio::fs::metadata(local).await.ok();
    // Made with the permissions it will have, so that its content is never
    // readable by more people than it will be.
    let created = FileAttributes { permissions: there.as_ref().and_then(|r| r.mode), ..FileAttributes::empty() };
    sftp_stream_file(sftp, local, &tmp, created).await?;
    dress_copy(sftp, &tmp, local_meta.as_ref().and_then(times_of), there.as_ref()).await;
    // Rename over the destination. On POSIX SFTP servers `sftp.rename` errors
    // if the destination already exists, so we unlink the previous copy first.
    // The lost-atomicity window here (destination missing between remove and
    // rename) is microseconds and only affects readers that catch us mid-swap;
    // partial-write corruption we just prevented is a far worse failure mode.
    let _ = sftp.remove_file(remote).await;
    sftp.rename(&tmp, remote).await
        .map_err(|e| format!("sftp rename {} -> {}: {}", tmp, remote, e))?;
    Ok(())
}

/// The file an upload takes the place of.
struct Replaced {
    /// Where it is: for a link, the file it leads to. The link stays.
    path: String,
    /// Its permissions, when the server tells (an FTP server may not, which
    /// reads as none at all).
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
}

impl Replaced {
    /// What is at `remote`; `None`: nothing, or nothing a file can replace.
    async fn at(sftp: &SftpSession, remote: &str) -> Option<Replaced> {
        let mut path = remote.to_string();
        let mut attrs = sftp.symlink_metadata(remote).await.ok()?;
        if attrs.file_type() == FileType::Symlink {
            path = sftp.canonicalize(remote).await.ok()?;
            attrs = sftp.metadata(path.as_str()).await.ok()?;
        }
        if attrs.file_type() != FileType::File {
            return None;
        }
        let mode = attrs.permissions.map(|p| p & 0o7777).filter(|&m| m != 0);
        Some(Replaced { path, mode, uid: attrs.uid, gid: attrs.gid })
    }
}

/// Gives a copy the local file's `times`, and the permissions and the owner of
/// the file whose place it takes. In one request; when that is refused each on
/// its own, as one refusal would cost the others: only root may give a file
/// away, and an FTP server may know neither owners nor permissions. (The
/// permissions are set although the copy was made with them: the server's
/// umask went over those.)
async fn dress_copy(sftp: &SftpSession, copy: &str, times: Option<FileAttributes>, there: Option<&Replaced>) {
    let mode = there.and_then(|r| r.mode);
    let owner = there.map(|r| (r.uid, r.gid)).filter(|o| *o != (None, None));
    let times = times.unwrap_or_else(FileAttributes::empty);
    if times.mtime.is_none() && mode.is_none() && owner.is_none() {
        return;
    }
    let (uid, gid) = owner.unwrap_or_default();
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

/// Stream a remote file down into a local path. Mirror image of
/// `sftp_upload_file`: chunked read so big files don't sit in RAM, parent
/// directory created on demand. After a successful pull we stamp the
/// local file's mtime to match the remote's so the next dry-run doesn't
/// see the local copy as "newer" (it was just created — wall-clock now —
/// even though its contents are exactly the remote's older bytes).
async fn sftp_download_file(
    sftp: &SftpSession,
    remote: &str,
    local: &Path,
    remote_mtime_secs: Option<u64>,
) -> Result<(), String> {
    // The root passed the path policy; what the server has under it hasn't: a
    // mirror of the home folder and a remote `.config/autostart`, say.
    crate::check_local_path_policy(local.to_path_buf())?;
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

/// Move a remote path into `<remote_root>/.submarine-trash/<timestamp>/`
/// preserving the relative layout. Cheaper than a full delete and lets the
/// user recover from a bad local action without server-side support.
async fn sftp_soft_delete(sftp: &SftpSession, remote_root: &str, target: &str) -> Result<(), String> {
    let trash_root = format!("{}/.submarine-trash/{}", remote_root.trim_end_matches('/'), now_ms());
    sftp_mkdir_p(sftp, &trash_root).await?;
    let leaf = std::path::Path::new(target)
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".into());
    let dest = format!("{}/{}", trash_root, leaf);
    sftp.rename(target, &dest).await.map_err(|e| format!("sftp soft-delete {}: {}", target, e))?;
    Ok(())
}

/// The first thing in a server folder the mirror doesn't copy, by its path
/// below the mirror's root: what the filter skips or "Only these" leaves out,
/// a link or an entry of no type, or a folder that won't list (or is too big
/// to look through). A soft delete moves a folder into the trash whole, so
/// only a folder that is all the mirror's.
async fn not_copied_inside(sftp: &SftpSession, remote_root: &str, folder: &str, filter: &Filter) -> Option<String> {
    let prefix = format!("{}/", remote_root.trim_end_matches('/'));
    let rel_of = |path: &str| path.strip_prefix(&prefix).unwrap_or(path).to_string();
    let mut entries = 0usize;
    let mut path_bytes = 0usize;
    let mut stack = vec![(folder.to_string(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if walk_refused(depth, entries, path_bytes).is_some() {
            return Some(rel_of(&dir));
        }
        let Ok(read) = crate::sftp_listing::read_dir(sftp, &dir).await else {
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
                stack.push((path, depth + 1));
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
fn is_no_such_file(e: &SftpError) -> bool {
    is_status(e, StatusCode::NoSuchFile)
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

async fn sftp_sha256(sftp: &SftpSession, remote: &str) -> Result<[u8; 32], String> {
    let mut h = sftp.open(remote).await
        .map_err(|e| format!("sftp open {}: {}", remote, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = h.read(&mut buf).await.map_err(|e| format!("sftp read: {}", e))?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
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
) -> Result<CompareResult, String> {
    let local_size = local_meta.len();
    let remote_size = remote_attr.size.unwrap_or(0);
    let local_secs = local_meta.modified().ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs()).unwrap_or(0);
    let remote_secs = remote_attr.mtime.map(|t| t as u64).unwrap_or(0);

    if local_size != remote_size {
        return Ok(if local_secs >= remote_secs { CompareResult::LocalNewer }
                  else { CompareResult::RemoteNewer });
    }
    // Same size, same mtime → call it equal. Empty files we also call equal
    // because the hash is degenerate and would just confirm what we know.
    if local_secs == remote_secs {
        return Ok(CompareResult::Identical);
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
    Ok(if local_secs >= remote_secs { CompareResult::LocalNewer }
       else { CompareResult::RemoteNewer })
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
    let sftp = files.open().await?;

    let mut entries = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut seen = HashMap::new();
    // walk_remote goes first and only takes down what the server has.
    // walk_local then does the bulk of the work: for every local file it
    // decides upload-* / download-* / skip via compare_files (size,
    // mtime, hash-on-tie). remote_only fills in the gap — files that exist
    // on the server but not in `seen`, i.e. truly remote-only paths. This
    // split avoids hashing each ambiguous file twice.
    let mut scanned = 0u32;
    let mut tree = RemoteTree { coarse_times: files.coarse_times(), ..RemoteTree::default() };
    walk_remote(&sftp, &spec.remote, &spec.remote, &filter,
                &mut tree, &mut scanned, &mut HashSet::new(), Tidy::default()).await?;
    needs_server_folder(direction, &tree, &spec.remote)?;
    tree.case = CaseClashes::of_server(direction.writes_here() && folds_case(&local_root), &tree.found);
    walk_local(&local_root, &local_root, &spec.remote, &filter, &sftp,
               direction.conflict_mode(&spec), &mut tree,
               &mut entries, &mut total_bytes, &mut seen, &mut scanned, &mut Vec::new(), Tidy::default()).await?;
    remote_only(&tree, &filter, &seen, &mut entries, &mut total_bytes);
    one_way(direction, &mut entries, &mut total_bytes);
    let left_there = if direction.writes_here() { tree.left_there() } else { Vec::new() };
    Ok(DryRunReport { entries, total_bytes, case_clashes: tree.case.shown(), left_there })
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
                Some(a) => match compare_files(sftp, &local, &remote, &meta, a, Tidy::default()).await? {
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
    let sftp = open_sftp(&handle).await?;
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
    let sftp = open_sftp(&handle).await?;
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
/// remote files weren't covered here and need a download-new entry, with the
/// file's time and size then, for changed_during.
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
    seen: &mut HashMap<String, Option<Stamp>>,
    scanned: &mut u32,
    dirs: &mut Vec<String>,
    tidy: Tidy,
) -> Result<(), String> {
    // With each folder, whether the walk of the server saw into it.
    let mut stack = vec![(dir.to_path_buf(), tree.hides(""))];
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
                tree.links_here.0.insert(rel);
                continue;
            }
            if !filter.keeps(&rel, false) { continue; }
            *scanned = scanned.saturating_add(1);
            let remote_path = match local_to_remote(&path, root, remote_root) {
                Some(r) => r, None => continue,
            };
            seen.insert(rel.clone(), stamp(&meta));
            let size = meta.len();
            // The listing answers for most files, in no time. The server is
            // asked about those it can't speak for.
            let remote_attr = match tree.found.get(&rel) {
                Some(attr) if RemoteTree::describes_a_file(attr) && !tree.coarse_times => Some(attr.clone()),
                None if !hidden && !tree.hides(&rel) => None,
                _ => sftp.metadata(&remote_path).await.ok(),
            };
            let action = match remote_attr {
                // Missing on the other side is never a conflict — copy across.
                None => "upload-new",
                Some(attr) => {
                    let cmp = compare_files(sftp, &path, &remote_path, &meta, &attr, tidy).await?;
                    match cmp {
                        CompareResult::Identical => continue,
                        // Same-content cases that *do* differ — pick a side per mode.
                        CompareResult::LocalNewer | CompareResult::RemoteNewer => {
                            let local_wins = match conflict_mode {
                                "remote" => false,
                                "newer"  => matches!(cmp, CompareResult::LocalNewer),
                                _        => true,  // "local" or unknown → safe default
                            };
                            if local_wins { "upload-modified" } else { "download-modified" }
                        }
                    }
                }
            };
            out.push(DryRunEntry { path: rel, size, action: action.into() });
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
}

/// The links (and junctions) a mirror has come across on this device, by their
/// path below its top folder. It doesn't follow them, and leaves alone what is
/// at or below one, on both sides: a download there would go through the link,
/// over files the mirror never looked at, and a link that is deleted doesn't
/// mean the server's folder of that name should be.
#[derive(Default)]
struct LinksHere(HashSet<String>);

impl LinksHere {
    /// `rel` and the folders it is in.
    fn path_to(rel: &str) -> impl Iterator<Item = &str> {
        rel.match_indices('/').map(|(end, _)| &rel[..end]).chain([rel])
    }

    /// Whether `rel` is one of them, or below one.
    fn cover(&self, rel: &str) -> bool {
        !self.0.is_empty() && Self::path_to(rel).any(|path| self.0.contains(path))
    }

    /// Whether the watcher leaves the change at `rel` alone. What it is now is
    /// looked at: a link that came after the scan counts, and a file or folder
    /// that took a link's place is the mirror's again.
    async fn leave_alone(&mut self, local_root: &Path, rel: &str) -> bool {
        let here = |path: &str| local_root.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
        for path in Self::path_to(rel) {
            if tokio::fs::symlink_metadata(here(path)).await.is_ok_and(|m| m.file_type().is_symlink()) {
                self.0.insert(path.to_string());
                return true;
            }
        }
        if !self.cover(rel) {
            return false;
        }
        if tokio::fs::symlink_metadata(here(rel)).await.is_ok() {
            for path in Self::path_to(rel) {
                self.0.remove(path);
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

    /// The links on this device the server has something at or below.
    fn links_in_the_way(&self) -> Vec<String> {
        let has = |link: &str| {
            let below = format!("{link}/");
            self.found.contains_key(link) || self.found.range(below.clone()..).next().is_some_and(|(path, _)| path.starts_with(&below))
        };
        let mut links: Vec<String> = self.links_here.0.iter().filter(|link| has(link)).cloned().collect();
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

/// Walk over the remote tree via SFTP, into `tree`. It goes first, so that
/// walk_local can look files up in it.
///
/// A missing remote root is treated as "nothing to do" rather than an
/// error — the user may legitimately be mirroring into a fresh remote
/// path that the upload pass will create. We hard-skip `.submarine-trash`
/// so the soft-delete archive never gets dragged back into the local
/// tree. What the filter skips is left out (a folder with all in it), and
/// plain files it doesn't take. An entry of no type stays in, as it may be a
/// folder with files the filter takes (see `RemoteTree::hides`); remote_only
/// leaves it out. A link counts as the file it leads to, and as unread when it
/// leads to anything else.
///
/// An explicit stack of (folder, depth), as in sftp_download_dir. Boxed
/// recursion moves the future to the heap but not the polling: every wake goes
/// through one frame per level, so a server that lists one more folder in every
/// folder overflows the worker's stack, which kills the whole app.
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
    let mut stack = vec![(remote_dir.to_string(), 0usize)];
    while let Some((remote_dir, depth)) = stack.pop() {
        if let Some(why) = walk_refused(depth, entries, path_bytes) {
            return Err(why);
        }
        let read = match crate::sftp_listing::read_dir(sftp, &remote_dir).await {
            Ok(r) => r,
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
        let items: Vec<_> = read.collect();
        entries = entries.saturating_add(items.len());
        for entry in items {
            let name = entry.file_name();
            // Skip any entry whose name isn't a single plain component. A hostile
            // SFTP server can return `../../x` or `..\x`; that rel path later feeds
            // local_root.join(...) in the transfer pool and would escape the mirror
            // root (zip-slip → arbitrary local write). See is_safe_dir_entry_name.
            // Ordinary names this device can't store are left out with them, and
            // kept to be told: a copy without them isn't a whole one.
            if !crate::is_safe_dir_entry_name(&name) {
                let is_dir = entry.file_type().is_dir();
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
            let remote_path = format!("{}/{}", remote_dir.trim_end_matches('/'), name);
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
            if entry.file_type().is_file() && !filter.keeps(&rel, false) { continue; }
            path_bytes = path_bytes.saturating_add(rel.len());
            // A listing tells about a link, not about what it leads to, so the
            // server is asked. A link to a folder is no file to download: the
            // server would open the folder and every read of it fail, leaving
            // a part file behind, run after run. It is left where it is and
            // hides what is below it, as a folder that won't list does. The
            // file a link leads to is compared by its own size and time, not
            // by the link's, which differ from them and would send it again
            // every run.
            let mut attr = entry.metadata();
            if attr.file_type() == FileType::Symlink {
                // A link whose name the filter wouldn't take as a file is no
                // download either way, so it isn't asked about at all.
                let to = if filter.keeps(&rel, false) {
                    sftp.metadata(remote_path.as_str()).await.ok()
                } else {
                    None
                };
                match to {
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
            tree.found.insert(rel.clone(), attr);

            if entry.file_type().is_dir() {
                if filter.skips(&rel, true) { continue; }
                dirs.insert(rel);
                path_bytes = path_bytes.saturating_add(remote_path.len());
                stack.push((remote_path, depth + 1));
                continue;
            }
            *scanned = scanned.saturating_add(1);
        }
    }
    Ok(())
}

/// The files only the server has: walk_local already decided the fate of the
/// others (`seen`), and what is left becomes a download-new entry, if the
/// filter takes it, no other name differs from it only in case, and no link
/// on this device stands in its place or above it.
fn remote_only(tree: &RemoteTree, filter: &Filter, seen: &HashMap<String, Option<Stamp>>, out: &mut Vec<DryRunEntry>, total: &mut u64) {
    for (rel, attr) in &tree.found {
        if attr.file_type().is_dir() || seen.contains_key(rel) || !filter.keeps(rel, false) || tree.case.hits(rel) || tree.links_here.cover(rel) {
            continue;
        }
        let size = attr.size.unwrap_or(0);
        out.push(DryRunEntry { path: rel.clone(), size, action: "download-new".into() });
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
    let sftp = files.open().await?;
    let coarse_times = files.coarse_times();

    // --- Scan phase: walk both sides, decide what moves where -----------------
    // Separate from initial-sync state so a big tree doesn't look hung while
    // compare_files chews through SFTP metadata + hash compares.
    set_state(&app, &status, "scanning", None).await;
    // The files the first sync writes here, as each was written.
    let mut downloaded: HashMap<String, Stamp> = HashMap::new();
    emit_log(&app, &session_id, &mirror_id, "info", "scan-start",
             Some(spec.local.clone()), None);
    let mut work = Vec::new();
    let mut total = 0u64;
    let mut seen = HashMap::new();
    let mut scanned = 0u32;
    let mut local_dirs = Vec::new();
    let mut remote_dirs = HashSet::new();
    let mut tree = RemoteTree { coarse_times, ..RemoteTree::default() };
    let mut unlisted = Vec::new();
    // A big tree over a slow link takes hours, and Stop, Disconnect and Lock
    // all wait for this worker.
    let scan = async {
        walk_remote(&*sftp, &spec.remote, &spec.remote, &filter,
                    &mut tree, &mut scanned, &mut remote_dirs, direction.tidy()).await?;
        needs_server_folder(direction, &tree, &spec.remote)?;
        unlisted = std::mem::take(&mut tree.unlisted);
        tree.case = CaseClashes::of_server(direction.writes_here() && folds_case(&local_root), &tree.found);
        walk_local(&local_root, &local_root, &spec.remote, &filter,
                   &*sftp, direction.conflict_mode(&spec), &mut tree,
                   &mut work, &mut total, &mut seen, &mut scanned, &mut local_dirs, direction.tidy()).await?;
        remote_only(&tree, &filter, &seen, &mut work, &mut total);
        one_way(direction, &mut work, &mut total);
        Ok::<(), String>(())
    };
    match unless_stopped(&mut stop_rx, scan).await {
        Some(scanned_all) => scanned_all?,
        None => return Ok(()),
    }
    // Names that would land on one file here are left alone, and told: the
    // log names some, the card counts all.
    let clashes = tree.case.shown();
    const CLASHES_LOGGED: usize = 50;
    for name in clashes.iter().take(CLASHES_LOGGED) {
        emit_log(&app, &session_id, &mirror_id, "warn", "case-clash", Some(name.clone()),
                 Some("Another name here or on the server differs from this one only in letter case, \
                       and this folder takes them for one. Left alone: rename one of them to mirror it.".into()));
    }
    if clashes.len() > CLASHES_LOGGED {
        emit_log(&app, &session_id, &mirror_id, "warn", "case-clash", None,
                 Some(format!("{} more names like these are left alone", clashes.len() - CLASHES_LOGGED)));
    }
    remote_dirs.retain(|rel| !tree.case.hits(rel) && !tree.links_here.cover(rel));
    // What can't be stored here isn't copied: each one counts as failed, as
    // it does in a folder that wouldn't list, below.
    let unstorable = if direction.writes_here() { std::mem::take(&mut tree.unstorable) } else { Vec::new() };
    const NAMES_LOGGED: usize = 50;
    for rel in unstorable.iter().take(NAMES_LOGGED) {
        emit_log(&app, &session_id, &mirror_id, "warn", "cant-store", Some(rel.clone()),
                 Some("This device can't store that name, so it wasn't copied. Rename it on the server to mirror it.".into()));
    }
    if unstorable.len() > NAMES_LOGGED {
        emit_log(&app, &session_id, &mirror_id, "warn", "cant-store", None,
                 Some(format!("{} more names like these weren't copied", unstorable.len() - NAMES_LOGGED)));
    }
    if direction.writes_here() {
        for link in tree.links_in_the_way() {
            emit_log(&app, &session_id, &mirror_id, "warn", "local-link", Some(link),
                     Some("This is a link on this device, which a mirror doesn't follow: what the server has there stays there.".into()));
        }
    }
    // What is in a server folder that wouldn't list isn't copied: each one
    // counts as failed, so a run once doesn't end "0 failed" without it.
    for (rel, why) in &unlisted {
        let shown = if rel.is_empty() { spec.remote.clone() } else { rel.clone() };
        emit_log(&app, &session_id, &mirror_id, "warn", "list-fail", Some(shown),
                 Some(format!("Couldn't list this server folder, so it was left out: {}", why)));
    }
    if !unlisted.is_empty() || !unstorable.is_empty() {
        let mut s = status.lock().await;
        s.failed = s.failed.saturating_add((unlisted.len() + unstorable.len()).try_into().unwrap_or(u32::MAX));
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
        if let Err(e) = tokio::fs::create_dir_all(&local_path).await {
            emit_log(&app, &session_id, &mirror_id, "warn", "mkdir-fail", Some(rel.clone()), Some(e.to_string()));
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
        let mut set: JoinSet<(DryRunEntry, Result<(), String>, bool)> = JoinSet::new();
        let mut iter = work.into_iter();

        let spawn_one = |js: &mut JoinSet<_>, entry: DryRunEntry| {
            let is_download = entry.action.starts_with("download-");
            let sftp = Arc::clone(&sftp);
            let local_root = local_root.clone();
            let remote_root = spec.remote.clone();
            js.spawn(async move {
                let local_path = local_root.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                let remote_path = match local_to_remote(&local_path, &local_root, &remote_root) {
                    Some(r) => r,
                    None => return (entry, Err("path mapping failed".into()), is_download),
                };
                let res = if is_download {
                    let mt = sftp_remote_mtime(&*sftp, &remote_path).await;
                    sftp_download_file(&*sftp, &remote_path, &local_path, mt).await
                } else {
                    sftp_upload_file(&sftp, &local_path, &remote_path, entry.action == "upload-new").await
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
                Ok(_) => {
                    if is_download {
                        let local_path = local_root.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
                        if let Some(wrote) = tokio::fs::metadata(&local_path).await.ok().as_ref().and_then(stamp) {
                            downloaded.insert(entry.path.clone(), wrote);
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
                    {
                        let mut s = status.lock().await;
                        s.transfer_done = s.transfer_done.saturating_add(1);
                        s.failed = s.failed.saturating_add(1);
                    }
                    emit_update(&app, &status.lock().await.clone()).await;
                    emit_log(&app, &session_id, &mirror_id, "error",
                             if is_download { "download-fail" } else { "upload-fail" },
                             Some(entry.path.clone()), Some(e));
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
    let catch_up = tok_tx.clone();
    let mut debouncer = new_debouncer(Duration::from_millis(500), raw_tx)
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
                Ok(events) => {
                    let mut paths = Vec::with_capacity(events.len());
                    for ev in events {
                        if matches!(ev.kind, DebouncedEventKind::Any | DebouncedEventKind::AnyContinuous) {
                            paths.push(ev.path);
                        }
                    }
                    if !paths.is_empty() {
                        if tok_tx.blocking_send(paths).is_err() { break; }
                    }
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
        debouncer: notify_debouncer_mini::Debouncer<notify::RecommendedWatcher>,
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
    const BACKLOG_AT_ONCE: usize = 16;
    let mut links = std::mem::take(&mut tree.links_here);
    // What changed here while the first sync ran goes now, as the watcher's
    // own events do: it is watching from here on, and wasn't then. A big
    // folder takes a while to go through, and Stop doesn't wait for it.
    let missed = match unless_stopped(&mut stop_rx, changed_during(&local_root, &filter, &tree.case, &seen, &downloaded)).await {
        Some(missed) => missed,
        None => {
            shutdown(debouncer, forward_join).await;
            return Ok(());
        }
    };
    if !missed.is_empty() {
        emit_log(&app, &session_id, &mirror_id, "info", "catch-up", None,
                 Some(format!("{} changed here during the first sync", missed.len())));
        let _ = catch_up.send(missed).await;
    }
    drop(catch_up);

    loop {
        tokio::select! {
            biased;
            _ = &mut stop_rx => {
                shutdown(debouncer, forward_join).await;
                return Ok(());
            }
            maybe = tok_rx.recv() => {
                let mut paths = match maybe {
                    Some(p) => p,
                    None => {
                        // Forwarder side hung up (debouncer dropped on its
                        // own?). Treat the same as stop and tear down.
                        shutdown(debouncer, forward_join).await;
                        return Ok(());
                    }
                };
                if !spec.soft_delete {
                    deepest_first(&mut paths);
                }
                {
                    let mut s = status.lock().await;
                    s.queue_depth = s.queue_depth.saturating_add(paths.len() as u32);
                }
                emit_update(&app, &status.lock().await.clone()).await;
                // An entry that is in this batch itself gets its turn here.
                let in_batch: HashSet<PathBuf> = paths.iter().cloned().collect();
                for path in paths {
                    let mut found = match process_event(&app, &session_id, &mirror_id, &local_root, &spec, &filter,
                                                        &sftp, &status, &mut links, &path).await {
                        Ok(found) => found,
                        Err(e) => {
                            shutdown(debouncer, forward_join).await;
                            return Err(e);
                        }
                    };
                    found.retain(|entry| !in_batch.contains(entry));
                    {
                        let mut s = status.lock().await;
                        s.queue_depth = s.queue_depth.saturating_sub(1).saturating_add(found.len() as u32);
                    }
                    backlog.extend(found);
                    emit_update(&app, &status.lock().await.clone()).await;
                }
            }
            _ = std::future::ready(()), if !backlog.is_empty() => {
                for _ in 0..BACKLOG_AT_ONCE {
                    let Some(path) = backlog.pop_front() else { break };
                    let found = match process_event(&app, &session_id, &mirror_id, &local_root, &spec, &filter,
                                                    &sftp, &status, &mut links, &path).await {
                        Ok(found) => found,
                        Err(e) => {
                            shutdown(debouncer, forward_join).await;
                            return Err(e);
                        }
                    };
                    {
                        let mut s = status.lock().await;
                        s.queue_depth = s.queue_depth.saturating_sub(1).saturating_add(found.len() as u32);
                    }
                    backlog.extend(found);
                    emit_update(&app, &status.lock().await.clone()).await;
                }
            }
        }
    }
}

/// A local file as the first sync saw or wrote it: its time and size. An
/// edit changes one or the other (an editor that puts the time back mostly
/// still changes the size).
type Stamp = (SystemTime, u64);

fn stamp(meta: &std::fs::Metadata) -> Option<Stamp> {
    meta.modified().ok().map(|at| (at, meta.len()))
}

/// What changed on this device while a mirror's first sync ran, for the
/// watcher, which was started only after it, to take as it takes its own
/// events. A file edited then stayed as the server had it until its next
/// change, or the next start, while the card said "watching".
///
/// It goes by what the scan found (`seen`), not by the clock: a file that
/// differs from how the scan found it changed, a file the scan didn't find is
/// new (a copy may keep an old time), and a file it found that is gone was
/// deleted. What the sync itself wrote here (`downloaded`) is no change while
/// it stays as written. What the scan leaves alone, it leaves alone: the
/// patterns' skips, names that clash in case, and links, which it doesn't
/// follow.
async fn changed_during(
    local_root: &Path,
    filter: &Filter,
    case: &CaseClashes,
    seen: &HashMap<String, Option<Stamp>>,
    downloaded: &HashMap<String, Stamp>,
) -> Vec<PathBuf> {
    let mut changed = Vec::new();
    let mut here = HashSet::new();
    let mut dirs = vec![local_root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let Some(rel) = path.strip_prefix(local_root).ok().map(|p| p.to_string_lossy().replace('\\', "/")) else { continue };
            // In the scan's order (walk_local).
            if case.hits(&rel) || filter.skips(&rel, false) {
                continue;
            }
            let Ok(kind) = entry.file_type().await else { continue };
            if kind.is_dir() {
                if !filter.skips(&rel, true) {
                    dirs.push(path);
                }
                continue;
            }
            if !kind.is_file() || !filter.keeps(&rel, false) {
                continue;
            }
            let now = entry.metadata().await.ok().as_ref().and_then(stamp);
            let differs = match (downloaded.get(&rel), seen.get(&rel)) {
                (Some(wrote), _) => now.is_some_and(|now| now != *wrote),
                (None, Some(found)) => now.is_some_and(|now| found.is_some_and(|found| found != now)),
                (None, None) => true,
            };
            if differs {
                changed.push(path);
            }
            here.insert(rel);
        }
    }
    let gone = seen.keys().filter(|rel| !here.contains(*rel));
    changed.extend(gone.map(|rel| local_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))));
    changed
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

/// What is in a local directory: its files and directories, not its links
/// (the first sync leaves links out too, and a link can lead back to where
/// it is). A directory that can't be read has no entries.
async fn dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return found };
    while let Ok(Some(entry)) = rd.next_entry().await {
        match entry.file_type().await {
            Ok(kind) if kind.is_dir() || kind.is_file() => found.push(entry.path()),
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

/// Apply a single debounced FS event. Because the debouncer collapses
/// bursts, we only care about the *current* state of the path: still
/// present → upload (overwrites), gone → delete on remote.
///
/// Returns more paths to handle the same way: the entries of a directory
/// that was new to the server. An error means the mirror can't go on (the
/// folder it mirrors is gone, see `local_root_present`).
#[allow(clippy::too_many_arguments)]
async fn process_event(
    app: &AppHandle,
    session_id: &str,
    mirror_id: &str,
    local_root: &Path,
    spec: &MirrorSpec,
    filter: &Filter,
    sftp: &SftpSession,
    status: &Arc<Mutex<MirrorStatus>>,
    links: &mut LinksHere,
    path: &Path,
) -> Result<Vec<PathBuf>, String> {
    // Skips — apply BEFORE we look at metadata so we don't even stat
    // huge dirs like node_modules.
    let rel = path.strip_prefix(local_root).map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if rel.is_empty() || filter.skips(&rel, false) { return Ok(Vec::new()); }
    // Links are left out, as in the first sync, with what is behind them.
    if links.leave_alone(local_root, &rel).await { return Ok(Vec::new()); }
    let remote = match local_to_remote(path, local_root, &spec.remote) { Some(r) => r, None => return Ok(Vec::new()) };

    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.is_dir() => {
            // The patterns name a directory with its "/" (`node_modules/`).
            if filter.skips(&rel, true) { return Ok(Vec::new()); }
            // On the server already: nothing to do. A change inside it comes
            // with a path of its own.
            if sftp.metadata(&remote).await.is_ok() { return Ok(Vec::new()); }
            // Made there only when "Only these" takes all of it, as in the
            // first sync. The files in it it takes make it there anyway.
            if filter.keeps(&rel, true) {
                if let Err(e) = sftp_mkdir_p(sftp, &remote).await {
                    emit_log(app, session_id, mirror_id, "warn", "mkdir-fail",
                             Some(rel), Some(e));
                    return Ok(Vec::new());
                }
            }
            // New to the server. A directory that was moved or renamed into
            // place is named by the watcher once, with nothing about what is
            // in it (and one that fills up right after it was made can be
            // ahead of the watcher), so its entries get their turn next.
            let mut entries = dir_entries(path).await;
            entries.retain(|entry| {
                let rel = entry.strip_prefix(local_root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                !rel.is_empty() && !filter.skips(&rel, false)
            });
            return Ok(entries);
        }
        Ok(meta) if meta.is_file() && filter.keeps(&rel, false) => {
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
            match sftp_upload_file(sftp, path, &remote, false).await {
                Ok(_) => {
                    {
                        let mut s = status.lock().await;
                        s.uploaded = s.uploaded.saturating_add(1);
                        s.last_event_ms = now_ms();
                    }
                    emit_log(app, session_id, mirror_id, "info", "upload",
                             Some(rel), Some(format!("{} bytes", meta.len())));
                }
                Err(e) => {
                    {
                        let mut s = status.lock().await;
                        s.failed = s.failed.saturating_add(1);
                    }
                    emit_log(app, session_id, mirror_id, "error", "upload-fail", Some(rel), Some(e));
                }
            }
        }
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
            // What it was went with it. What the server has there says
            // whether the mirror takes it: a pattern may name folders only.
            let is_dir = match sftp.symlink_metadata(&remote).await {
                Ok(attr) => match attr.file_type() {
                    FileType::Dir => Some(true),
                    FileType::File => Some(false),
                    _ => None,
                },
                // Nothing there to delete.
                Err(e) if is_no_such_file(&e) => return Ok(Vec::new()),
                Err(_) => None,
            };
            if !may_delete(filter, &rel, is_dir) { return Ok(Vec::new()); }
            let res = if spec.soft_delete {
                // A folder goes whole, so only one that is all the mirror's:
                // what it doesn't copy stays where it is, as with deletes for
                // good (RMDIR takes an empty folder only). Its files the
                // mirror copied come with paths of their own when they were
                // deleted here too.
                match is_dir {
                    Some(true) => match not_copied_inside(sftp, &spec.remote, &remote, filter).await {
                        Some(other) => Err(format!("Kept on the server: it holds {}, which this mirror doesn't copy.", other)),
                        None => sftp_soft_delete(sftp, &spec.remote, &remote).await,
                    },
                    _ => sftp_soft_delete(sftp, &spec.remote, &remote).await,
                }
            } else {
                sftp_hard_delete(sftp, &remote).await
            };
            match res {
                Ok(_) => {
                    {
                        let mut s = status.lock().await;
                        s.deleted = s.deleted.saturating_add(1);
                        s.last_event_ms = now_ms();
                    }
                    emit_log(app, session_id, mirror_id, "info",
                             if spec.soft_delete { "soft-delete" } else { "delete" },
                             Some(rel), None);
                }
                Err(e) => {
                    {
                        let mut s = status.lock().await;
                        s.failed = s.failed.saturating_add(1);
                    }
                    emit_log(app, session_id, mirror_id, "warn", "delete-fail", Some(rel), Some(e));
                }
            }
        }
        Err(e) => {
            // Non-NotFound metadata error — log and skip. The next watcher
            // event (retry after the AV lock releases, placeholder hydrates,
            // network mount recovers) will re-attempt without turning a
            // transient failure into a destructive remote delete.
            emit_log(app, session_id, mirror_id, "warn", "stat-fail",
                     Some(rel), Some(e.to_string()));
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh_sftp::protocol::{Attrs, Status};
    use std::collections::BTreeMap;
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
    }

    impl Lab {
        async fn new(entries: &[(&str, Node)], links: &[(&str, &str)], remove_denied: &[&str]) -> Lab {
            let tree = Arc::new(StdMutex::new(
                entries.iter().map(|(path, node)| (path.to_string(), *node)).collect::<BTreeMap<_, _>>(),
            ));
            let log = Arc::new(StdMutex::new(Vec::new()));
            let list_denied = Arc::new(StdMutex::new(HashSet::new()));
            let (client, server) = tokio::io::duplex(64 * 1024);
            let handler = Server {
                tree: Arc::clone(&tree),
                links: links.iter().map(|(from, to)| (from.to_string(), to.to_string())).collect(),
                remove_denied: remove_denied.iter().map(|path| path.to_string()).collect(),
                list_denied: Arc::clone(&list_denied),
                log: Arc::clone(&log),
                listing: HashMap::new(),
            };
            russh_sftp::server::run(server, handler).await;
            let sftp = SftpSession::new(client).await.unwrap();
            Lab { sftp, tree, log, list_denied }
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
            dir_entries(&dir).await.iter().map(|path| path.file_name().unwrap().to_string_lossy().into_owned()).collect();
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

    // Made, edited, copied in and deleted here while the first sync ran: each
    // is the watcher's then. What is as the scan found it (however new: the
    // e2e makes its files just before the start), what the sync wrote itself,
    // and what the scan leaves alone isn't.
    #[tokio::test]
    async fn what_changed_during_the_first_sync_is_found() {
        let root = std::env::temp_dir().join(format!("sub-catchup-{}", now_ms()));
        std::fs::create_dir_all(root.join("sub").join("node_modules")).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        let file = |rel: &str, body: &str, at: Option<SystemTime>| {
            let path = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            std::fs::write(&path, body).unwrap();
            if let Some(at) = at {
                std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
            }
        };
        let stamp_of = |rel: &str| stamp(&std::fs::metadata(root.join(rel)).unwrap()).unwrap();
        // As the scan found them: from long ago, and from just before it.
        file("kept", "kept", Some(old));
        file("fresh", "fresh", None);
        file("sub/edited", "v1", Some(old));
        file("deleted", "deleted", Some(old));
        let seen: HashMap<String, Option<Stamp>> =
            ["kept", "fresh", "sub/edited", "deleted"].into_iter().map(|rel| (rel.to_string(), Some(stamp_of(rel)))).collect();
        // While it ran: what it wrote here, and what the user did.
        file("pulled", "pulled", None);
        file("pulled-then-edited", "pulled", None);
        let downloaded: HashMap<String, Stamp> =
            ["pulled", "pulled-then-edited"].into_iter().map(|rel| (rel.to_string(), stamp_of(rel))).collect();
        file("pulled-then-edited", "pulled, then edited", None);
        file("sub/edited", "v2", None);
        file("sub/new", "new", None);
        file("copied", "copied", Some(old));
        file("sub/node_modules/x", "x", None);
        file("Clash", "clash", None);
        std::fs::remove_file(root.join("deleted")).unwrap();
        let server: BTreeMap<String, FileAttributes> =
            ["Clash", "clash"].into_iter().map(|rel| (rel.to_string(), FileAttributes::empty())).collect();
        let case = CaseClashes::of_server(true, &server);
        let filter = Filter::new(&spec_with(&[], &[], "both")).unwrap();
        let mut found: Vec<String> = changed_during(&root, &filter, &case, &seen, &downloaded)
            .await
            .into_iter()
            .map(|p| p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        found.sort();
        assert_eq!(found, ["copied", "deleted", "pulled-then-edited", "sub/edited", "sub/new"]);
        std::fs::remove_dir_all(&root).unwrap();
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
        assert_eq!(err, format!("the server's folders nest deeper than {} levels", crate::DOWNLOAD_DIR_MAX_DEPTH));
        assert_eq!(dirs.len(), crate::DOWNLOAD_DIR_MAX_DEPTH + 1);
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
        let (mut out, mut total, mut seen, mut scanned, mut dirs) = (Vec::new(), 0, HashMap::new(), 0, Vec::new());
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
        let (mut out, mut total, mut seen, mut scanned, mut tree) = (Vec::new(), 0, HashMap::new(), 0, RemoteTree::default());
        walk_remote(&lab.sftp, remote, remote, &filter, &mut tree, &mut scanned, &mut HashSet::new(), tidy)
            .await
            .unwrap();
        walk_local(root, root, remote, &filter, &lab.sftp, direction.conflict_mode(spec), &mut tree, &mut out, &mut total, &mut seen, &mut scanned, &mut Vec::new(), tidy)
            .await
            .unwrap();
        remote_only(&tree, &filter, &seen, &mut out, &mut total);
        one_way(direction, &mut out, &mut total);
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
        walk_local(&root, &root, "/srv", &filter, &lab.sftp, "local", &mut tree, &mut Vec::new(), &mut 0, &mut HashMap::new(), &mut 0, &mut Vec::new(), Tidy::default())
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
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&elsewhere).unwrap();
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
        assert_eq!(not_copied_inside(&lab.sftp, "/srv", "/srv/db", &Filter::default()).await, Some("db/dump_03:00.sql".into()));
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
    struct Disk {
        files: Arc<StdMutex<BTreeMap<String, Kept>>>,
        root: bool,
        /// The mode each new file was asked for.
        #[allow(clippy::type_complexity)]
        made: Arc<StdMutex<Vec<(String, Option<u32>)>>>,
    }

    impl Disk {
        fn attrs(&self, id: u32, path: &str, follow: bool) -> Result<Attrs, StatusCode> {
            let files = self.files.lock().unwrap();
            if path == "/srv" {
                return Ok(Attrs { id, attrs: attrs_of(Dir) });
            }
            let mut file = files.get(path).ok_or(StatusCode::NoSuchFile)?;
            if let (true, Some(to)) = (follow, &file.to) {
                file = files.get(to).ok_or(StatusCode::NoSuchFile)?;
            }
            let kind = if file.to.is_some() { 0o120000 } else { 0o100000 };
            let attrs = FileAttributes { permissions: Some(kind | file.mode), uid: Some(file.uid), gid: Some(file.uid), size: Some(file.data.len() as u64), ..Default::default() };
            Ok(Attrs { id, attrs })
        }
    }

    impl russh_sftp::server::Handler for Disk {
        type Error = StatusCode;

        fn unimplemented(&self) -> StatusCode {
            StatusCode::OpUnsupported
        }
        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.attrs(id, &path, true)
        }
        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
            self.attrs(id, &path, false)
        }
        async fn realpath(&mut self, id: u32, path: String) -> Result<russh_sftp::protocol::Name, StatusCode> {
            let to = self.files.lock().unwrap().get(&path).and_then(|f| f.to.clone()).unwrap_or(path);
            Ok(russh_sftp::protocol::Name { id, files: vec![russh_sftp::protocol::File::dummy(to)] })
        }
        async fn open(&mut self, id: u32, filename: String, _flags: OpenFlags, attrs: FileAttributes) -> Result<russh_sftp::protocol::Handle, StatusCode> {
            let mode = attrs.permissions.map(|p| p & 0o7777);
            self.made.lock().unwrap().push((filename.clone(), mode));
            let uid = if self.root { 0 } else { 1000 };
            self.files.lock().unwrap().insert(filename.clone(), Kept { mode: mode.unwrap_or(0o666) & !0o022, uid, ..Default::default() });
            Ok(russh_sftp::protocol::Handle { id, handle: filename })
        }
        async fn write(&mut self, id: u32, handle: String, _offset: u64, data: Vec<u8>) -> Result<Status, StatusCode> {
            self.files.lock().unwrap().get_mut(&handle).ok_or(StatusCode::Failure)?.data.extend(data);
            Ok(ok(id))
        }
        async fn close(&mut self, id: u32, _handle: String) -> Result<Status, StatusCode> {
            Ok(ok(id))
        }
        async fn setstat(&mut self, id: u32, path: String, attrs: FileAttributes) -> Result<Status, StatusCode> {
            let mut files = self.files.lock().unwrap();
            let file = files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
            if attrs.uid.is_some_and(|uid| uid != file.uid) && !self.root {
                return Err(StatusCode::PermissionDenied);
            }
            file.uid = attrs.uid.unwrap_or(file.uid);
            file.mode = attrs.permissions.map_or(file.mode, |p| p & 0o7777);
            Ok(ok(id))
        }
        async fn remove(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
            self.files.lock().unwrap().remove(&path).map(|_| ok(id)).ok_or(StatusCode::NoSuchFile)
        }
        async fn rename(&mut self, id: u32, old: String, new: String) -> Result<Status, StatusCode> {
            let mut files = self.files.lock().unwrap();
            if files.contains_key(&new) {
                return Err(StatusCode::Failure);
            }
            let file = files.remove(&old).ok_or(StatusCode::NoSuchFile)?;
            files.insert(new, file);
            Ok(ok(id))
        }
    }

    // A copy used to be a new file like any other: a script lost its "x", and
    // a file only its owner could read became readable by everyone.
    #[tokio::test]
    async fn an_upload_takes_over_the_mode_and_the_owner_of_what_it_replaces() {
        let root = scan_root("modes");
        let local = root.join("f");
        std::fs::write(&local, "new").unwrap();
        let file = |mode, uid| Kept { mode, uid, data: b"old".to_vec(), to: None };
        for as_root in [false, true] {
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
            russh_sftp::server::run(server, Disk { files: Arc::clone(&files), root: as_root, made: Arc::clone(&made) }).await;
            let sftp = SftpSession::new(client).await.unwrap();
            for name in ["deploy.sh", ".env", "page.php", "link.conf", "unknown"] {
                sftp_upload_file(&sftp, &local, &format!("/srv/{name}"), false).await.unwrap();
            }
            sftp_upload_file(&sftp, &local, "/srv/new.txt", true).await.unwrap();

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
            not_copied_inside(&lab.sftp, "/srv", folder, &filter).await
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
        let err = sftp_download_file(&lab.sftp, "/srv/x.desktop", &local, None).await.unwrap_err();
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

    // A mirror saved before there were globs keeps skipping all it skipped.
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
        let mut skipped = 0;
        for pattern in patterns {
            let filter = Filter::new(&spec_with(&[], &[pattern], "both")).unwrap();
            for (rel, is_dir) in paths {
                if before(rel, is_dir, pattern) {
                    skipped += 1;
                    assert!(filter.skips(rel, is_dir), "{pattern:?} {rel}");
                }
            }
        }
        assert!(skipped > 40, "{skipped}");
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
        let entry = |path: &str, size: u64, action: &str| DryRunEntry { path: path.into(), size, action: action.into() };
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
        let (mut out, mut total, mut seen, mut scanned, mut tree) = (Vec::new(), 0, HashMap::new(), 0, RemoteTree::default());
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

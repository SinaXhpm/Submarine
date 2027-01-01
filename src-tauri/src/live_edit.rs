//! The copies of remote files that are open in an editor here (live edit): how
//! a save gets to the server, and what becomes of the edits that never did.
//!
//! A copy sits in the app's temp folder, which is wiped when its tab
//! disconnects, when the profile closes and when the app does. An upload that
//! failed (the connection dropped, no permission, a full disk there) leaves the
//! only copy of what the user typed in that folder, so whatever wipes it, and
//! whatever writes a copy anew, calls `keep_unsent` first: it puts such edits
//! in a folder that stays. By then the tab is often gone, or the whole app is on
//! its way out, so what became of them is `News` the page asks for.
//!
//! The editor knows nothing of all this. It may save long after the tab is
//! gone, to a copy that couldn't be wiped because it has it open (Word and
//! Excel, on Windows) or to one it makes again (VS Code). So this looks after
//! every copy until the app closes, and leaves a list of them for a later start
//! (`keep_left_behind`).

use crate::file_watch::{looks_whole, stamp_of, QUIET};
use crate::ssh_manager::LiveEditEnd;
use notify_debouncer_mini::{DebouncedEvent, DebouncedEventKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::future::Future;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub type Hash = [u8; 32];

/// What a copy can hold without an edit in it that would be lost.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Safe {
    /// What the server holds as far as this device knows: what was fetched,
    /// then what was uploaded last. `None`: an upload broke off, which may have
    /// left the server's file empty or cut short.
    on_server: Option<Hash>,
    /// What was kept elsewhere since then, so that it isn't kept twice.
    kept: Option<Hash>,
}

/// Every copy this run made. None is taken off, not even a wiped one: see the
/// top of this file.
static COPIES: LazyLock<Mutex<HashMap<PathBuf, Safe>>> = LazyLock::new(Default::default);

fn copies() -> MutexGuard<'static, HashMap<PathBuf, Safe>> {
    COPIES.lock().unwrap_or_else(|e| e.into_inner())
}

fn change(copy: &Path, how: impl FnOnce(&mut Safe)) {
    let mut copies = copies();
    how(copies.entry(copy.to_path_buf()).or_default());
    if let Some(root) = root_of(copy) {
        write_list(root, &copies);
    }
}

pub fn hash(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

/// The server holds this content of `copy`: just fetched, or just uploaded.
fn synced(copy: &Path, hash: Hash) {
    change(copy, |safe| *safe = Safe { on_server: Some(hash), kept: None });
}

/// An upload of `copy` empties the server's file first. Until it is through,
/// what the server holds isn't known, and all there is in the copy counts as
/// not uploaded.
pub fn cut_short(copy: &Path) {
    change(copy, |safe| safe.on_server = None);
}

fn is_on_server(copy: &Path, hash: Hash) -> bool {
    copies().get(copy).is_some_and(|safe| safe.on_server == Some(hash))
}

/// Whose turn it is to work with a copy.
#[derive(Default)]
struct Turn {
    lock: Arc<tokio::sync::Mutex<()>>,
    /// `uploads_in` waited in vain for whoever has it now.
    waited: bool,
}

fn turns() -> MutexGuard<'static, HashMap<PathBuf, Turn>> {
    static TURNS: LazyLock<Mutex<HashMap<PathBuf, Turn>>> = LazyLock::new(Default::default);
    TURNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until nobody else works with `copy`. An upload reads it and writes the
/// server's file; opening the file again reads that and writes the copy. Side by
/// side, each would get the half the other has done so far.
pub async fn turn(copy: &Path) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = Arc::clone(&turns().entry(copy.to_path_buf()).or_default().lock);
    let turn = lock.lock_owned().await;
    turns().entry(copy.to_path_buf()).or_default().waited = false;
    turn
}

/// How long a tab, the profile or the app waits with closing for `uploads_in`.
pub const LAST_UPLOADS: Duration = Duration::from_secs(3);

/// Waits for the uploads of copies in `dir` that are under way, but no longer than
/// `limit`. One that is cut off leaves the server's file empty or half there, and
/// one that isn't through yet counts as an edit the server never got. An upload
/// that took longer once isn't waited for again: whatever closes many tabs waits
/// for all of them first, and then each tab would wait once more.
pub async fn uploads_in(dir: &Path, limit: Duration) {
    let mut waiting: Vec<_> =
        turns().iter().filter(|(copy, turn)| copy.starts_with(dir) && !turn.waited).map(|(copy, turn)| (copy.clone(), Arc::clone(&turn.lock))).collect();
    let all = async {
        while let Some((_, lock)) = waiting.last() {
            drop(lock.lock().await);
            waiting.pop();
        }
    };
    let _ = tokio::time::timeout(limit, all).await;
    for (copy, lock) in waiting {
        if lock.try_lock().is_err() {
            turns().entry(copy).or_default().waited = true;
        }
    }
}

/// Ends the `watchers` (`SshState::live_edits`) of every tab, as all of them
/// close, and waits for the uploads under way of the copies in `root`. In this
/// order: a save that was still waiting for its turn would start another upload,
/// which the end of the app cuts off. Returns the sessions they were of.
pub async fn end_all(watchers: &tokio::sync::Mutex<HashMap<String, oneshot::Sender<LiveEditEnd>>>, root: &Path) -> HashSet<String> {
    let sessions = watchers.lock().await.drain().map(|(key, _)| crate::ssh_manager::live_edit_session(&key).to_string()).collect();
    uploads_in(root, LAST_UPLOADS).await;
    sessions
}

/// The last copy of a file that is opened again, to write the new one over it.
/// `None`: there is none.
pub fn open_to_replace(copy: &Path) -> std::io::Result<Option<std::fs::File>> {
    match OpenOptions::new().write(true).open(copy) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Another program has the file open and lets nobody else write to it, as Word
/// and Excel do on Windows, or read it, as Windows itself does while it copies one.
pub fn in_use(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_USER_MAPPED_FILE.
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

/// Why the last copy can't make room for a new one, for the user.
pub fn cannot_replace(copy: &Path, e: &std::io::Error) -> String {
    if in_use(e) {
        let name = copy.file_name().unwrap_or_default().to_string_lossy();
        format!("{name} is still open in another program on this computer. Close it there, then open it again.")
    } else {
        format!("Failed to write temporary file: {e}")
    }
}

/// Writes `content`, just fetched, in the place of the last copy. Edits in that
/// one that never reached the server are put in `to` first, or nothing is
/// written. It reads and writes files, so not for an async thread.
pub fn replace(copy: &Path, content: &[u8], to: Option<&Path>) -> (Kept, Result<(), String>) {
    // Held from here on, so that no program can shut it out half-way (Windows).
    let mut last = match open_to_replace(copy) {
        Ok(last) => last,
        Err(e) => return (Kept::default(), Err(cannot_replace(copy, &e))),
    };
    let kept = keep_unsent(copy, to);
    if !kept.failed.is_empty() {
        let why = kept.failed.join("; ");
        return (
            Kept::default(),
            Err(format!("Earlier changes to this file were not uploaded, and they can't be kept elsewhere, so it wasn't opened again: {why}")),
        );
    }
    if let Some(Err(e)) = last.as_ref().map(|file| file.set_len(0)) {
        return (kept, Err(cannot_replace(copy, &e)));
    }
    let written = match &mut last {
        Some(file) => file.write_all(content),
        None => std::fs::write(copy, content),
    };
    drop(last);
    if let Err(e) = written {
        // Half a file would count as an edit.
        let _ = std::fs::remove_file(copy);
        return (kept, Err(cannot_replace(copy, &e)));
    }
    synced(copy, hash(content));
    (kept, Ok(()))
}

/// How an upload went.
pub enum Upload {
    Done,
    Failed(String),
    /// The tab isn't connected. It may be again by the next save.
    NotConnected,
    /// The tab is connected to something else than when the file was opened.
    Elsewhere,
}

/// Whether `events`, from the folder a copy is in, say that the copy was saved,
/// and not a swap or backup file its editor keeps beside it. One that is still
/// being written is reported all the while too, and once more when that is over:
/// only then is all of it there.
pub fn is_saved(events: &[DebouncedEvent], copy_name: &OsStr) -> bool {
    events.iter().any(|event| matches!(event.kind, DebouncedEventKind::Any) && event.path.file_name() == Some(copy_name))
}

/// How long a copy may go without a save before its watcher ends. It is the
/// idleness that counts, not the time since the file was opened: a save after
/// that time was neither uploaded nor reported.
const IDLE_LIMIT: Duration = Duration::from_secs(12 * 60 * 60);

/// Uploads each save of `copy`, `name` to the user, until it is told to end:
/// by a word in `end` (the file was opened again, and the copy is another
/// watcher's) or by its closing (the tab or the profile closed, which wipes the
/// copy and keeps the edits in it). `saves` comes from `watcher`, `tell` is for
/// the user: a save that is on the server, or that one isn't or won't be.
pub async fn watch<W, F: Future<Output = Upload>>(
    copy: &Path,
    name: &str,
    watcher: W,
    mut saves: mpsc::Receiver<()>,
    mut end: oneshot::Receiver<LiveEditEnd>,
    upload: impl Fn(Vec<u8>) -> F,
    tell: impl Fn(Result<String, String>),
) {
    let idle = loop {
        // In this order: once told to end there is nothing more to do here,
        // whatever else is waiting.
        tokio::select! {
            biased;
            _ = &mut end => return,
            save = saves.recv() => {
                if save.is_none() {
                    break false;
                }
            }
            () = tokio::time::sleep(IDLE_LIMIT) => break true,
        }
        let _turn = tokio::select! {
            biased;
            _ = &mut end => return,
            turn = turn(copy) => turn,
        };
        tokio::select! {
            biased;
            _ = &mut end => return,
            () = until_whole(copy) => {}
        }
        let (content, hash) = match read(copy).await {
            Ok(read) => read,
            // Its editor took it away. What it puts there next is a save too.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                tell(Err(format!("{name} wasn't uploaded, because it can't be read: {e}. Save it again to try once more.")));
                continue;
            }
        };
        // Not every write is a change (an editor that only touches the file).
        if is_on_server(copy, hash) {
            continue;
        }
        let why = match upload(content).await {
            Upload::Done => {
                synced(copy, hash);
                tell(Ok(format!("Auto-synced {name}")));
                continue;
            }
            // The tab closed meanwhile. What closed it keeps the edit and tells
            // where, and there is nothing left here to save again.
            _ if ended(&mut end) => return,
            Upload::Failed(e) => format!("{name} wasn't uploaded: {e}. Save it again to try once more."),
            Upload::NotConnected => format!("{name} wasn't uploaded, because its tab isn't connected. Connect the tab, then save the file again."),
            Upload::Elsewhere => {
                let at = crate::display_path(copy);
                format!("{name} wasn't uploaded, because its tab is connected to another server now, or as another user, than when the file was opened. The changed file is on this computer: {at}")
            }
        };
        tell(Err(why));
    };
    // The copy goes, so that the server's content isn't left lying around in the
    // temp folder once editing is done. Unless it holds edits that were never
    // uploaded: those stay, and the user is told. Errors don't matter here: on
    // Windows the editor may still have the file open, and it is looked after.
    drop(watcher);
    let _turn = turn(copy).await;
    // The file opened again just now: the copy isn't this watcher's any more.
    if ended(&mut end) {
        return;
    }
    let has = match read(copy).await {
        Ok((_, hash)) => (!is_on_server(copy, hash)).then_some("has"),
        Err(e) => (e.kind() != ErrorKind::NotFound).then_some("may have"),
    };
    if let Some(has) = has {
        let at = crate::display_path(copy);
        tell(Err(format!("{name} {has} changes that were not uploaded. The copy on this computer was kept: {at}")));
        return;
    }
    if idle {
        let hours = IDLE_LIMIT.as_secs() / 3600;
        tell(Err(format!("{name} wasn't saved for {hours} hours, so from now on changes to it aren't uploaded. Open the file again to go on.")));
    }
    let _ = std::fs::remove_file(copy);
    if let Some(dir) = copy.parent() {
        let _ = std::fs::remove_dir(dir); // the file's own folder, if now empty
    }
}

/// Waits for the end of a save that still goes on, or while the copy can't be read:
/// half a file was uploaded, or the user told that none was. But no longer than ten
/// seconds, as a program may keep the copy to itself.
async fn until_whole(copy: &Path) {
    let mut was = None;
    for _ in 0..20 {
        let Ok(meta) = tokio::fs::metadata(copy).await else { return };
        let now = stamp_of(&meta);
        if looks_whole(copy, &now, was.as_ref()).await {
            return;
        }
        was = Some(now);
        tokio::time::sleep(QUIET).await;
    }
}

/// Whether a watcher was told to end, in either way. If so, `end` can't be
/// waited for any more.
fn ended(end: &mut oneshot::Receiver<LiveEditEnd>) -> bool {
    !matches!(end.try_recv(), Err(oneshot::error::TryRecvError::Empty))
}

/// What is in `copy` and its hash. Up to 50 MB, so not on an async thread.
async fn read(copy: &Path) -> std::io::Result<(Vec<u8>, Hash)> {
    let copy = copy.to_path_buf();
    let reading = tokio::task::spawn_blocking(move || {
        let content = std::fs::read(copy)?;
        let hash = hash(&content);
        Ok((content, hash))
    });
    reading.await.unwrap_or_else(|e| Err(std::io::Error::other(e)))
}

/// What became of the edits `keep_unsent` found.
#[derive(Debug, Default)]
pub struct Kept {
    /// Where they are now.
    pub at: Vec<PathBuf>,
    /// The copies that couldn't be read or put there, and why. They are still
    /// where they were, so the caller leaves that folder as it is.
    pub failed: Vec<String>,
}

impl Kept {
    pub fn add(&mut self, more: Kept) {
        self.at.extend(more.at);
        self.failed.extend(more.failed);
    }
}

/// Before `dir` is wiped or a copy in it is written anew: every copy in it
/// that holds edits the server never got is put in `to`, each in a folder of
/// its own under its own name. One that fails doesn't cost the others theirs.
/// It reads and writes files, so not for an async thread.
pub fn keep_unsent(dir: &Path, to: Option<&Path>) -> Kept {
    // One at a time: a tab that closes is wiped twice, and each would keep the
    // same edits.
    static KEEPING: Mutex<()> = Mutex::new(());
    let _keeping = KEEPING.lock().unwrap_or_else(|e| e.into_inner());
    let here = copies().iter().filter(|(copy, _)| copy.starts_with(dir)).map(|(copy, safe)| (copy.clone(), *safe)).collect();
    let (kept, now) = keep(here, to);
    for (copy, hash) in now {
        change(&copy, |safe| safe.kept = Some(hash));
    }
    kept
}

/// Also returns which copies now have what in `to`.
fn keep(copies: Vec<(PathBuf, Safe)>, to: Option<&Path>) -> (Kept, Vec<(PathBuf, Hash)>) {
    let (mut kept, mut now) = (Kept::default(), Vec::new());
    for (copy, safe) in copies {
        let found = match std::fs::read(&copy) {
            Ok(content) => {
                let hash = hash(&content);
                if [safe.on_server, safe.kept].contains(&Some(hash)) {
                    continue;
                }
                match to {
                    Some(to) => put_in(to, &copy, &content)
                        .map(|at| (at, hash))
                        .map_err(|e| format!("can't be kept in {}: {e}", crate::display_path(to))),
                    None => Err("there is no folder to keep it in".to_string()),
                }
            }
            // One that is gone has nothing to keep: it was wiped, or its editor
            // removed it. One that is only locked is a failure.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => Err(format!("can't be read: {e}")),
        };
        match found {
            Ok((at, hash)) => {
                kept.at.push(at);
                now.push((copy, hash));
            }
            Err(why) => kept.failed.push(format!("{}: {why}", crate::display_path(&copy))),
        }
    }
    (kept, now)
}

/// The folder in the temp root that a session's copies are in is named this and
/// the session; each copy has a folder of its own in that.
pub const SESSION_DIR: &str = "sftp_";

/// The temp root `copy` is in.
fn root_of(copy: &Path) -> Option<&Path> {
    let session = copy.parent()?.parent()?;
    session.file_name()?.to_str()?.starts_with(SESSION_DIR).then(|| session.parent())?
}

/// In a temp root: the copies in it, and what is safe of each. A crash leaves
/// them all behind, and the end of the app those that a program still has open
/// (Windows).
const LIST: &str = "copies.json";

/// Copies by their path in the root, with `/` on every system.
type List = BTreeMap<String, Safe>;

fn write_list(root: &Path, copies: &HashMap<PathBuf, Safe>) {
    let mut list = List::new();
    for (copy, safe) in copies {
        if let Ok(inside) = copy.strip_prefix(root) {
            list.insert(inside.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/"), *safe);
        }
    }
    // In one step, as the app may end at any moment. A list that can't be
    // written costs nothing now. (Nor does this make a root that is gone.)
    let new = root.join("copies.json.new");
    if let Ok(text) = serde_json::to_vec(&list) {
        let _ = std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, root.join(LIST)));
    }
}

/// An earlier run left a list in this root, so it is one of a version that
/// also locks its root (`TEMP_ROOT_LOCK`).
pub fn has_list(root: &Path) -> bool {
    root.join(LIST).is_file()
}

/// For a root with neither a list nor a lock in it. The end of the app takes its
/// root away, and an editor that still has a copy open makes it again when the
/// user saves (VS Code does). Whatever is in there now was saved since, and
/// nobody uploaded it: this lists it for `keep_left_behind`.
pub fn list_made_again(root: &Path) {
    let inside = |dir: &Path, file: bool| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let wanted = entries.filter(|entry| entry.file_type().is_ok_and(|kind| if file { kind.is_file() } else { kind.is_dir() }));
        wanted.map(|entry| entry.path()).collect()
    };
    let sessions = inside(root, false).into_iter().filter(|dir| {
        dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with(SESSION_DIR))
    });
    let copies: HashMap<PathBuf, Safe> = sessions
        .flat_map(|session| inside(&session, false))
        .flat_map(|dir| inside(&dir, true))
        .map(|copy| (copy, Safe::default()))
        .collect();
    if !copies.is_empty() {
        write_list(root, &copies);
    }
}

/// `keep_unsent` for a temp root that an earlier run left behind.
pub fn keep_left_behind(root: &Path, to: Option<&Path>) -> Kept {
    let list: List = std::fs::read(root.join(LIST)).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default();
    // Nothing outside the root, whatever the list says.
    let inside = |name: &str| !name.is_empty() && Path::new(name).components().all(|part| matches!(part, Component::Normal(_)));
    let mut copies: HashMap<PathBuf, Safe> =
        list.into_iter().filter(|(name, _)| inside(name)).map(|(name, safe)| (root.join(name), safe)).collect();
    let (kept, now) = keep(copies.iter().map(|(copy, safe)| (copy.clone(), *safe)).collect(), to);
    if !now.is_empty() {
        for (copy, hash) in now {
            copies.entry(copy).or_default().kept = Some(hash);
        }
        write_list(root, &copies);
    }
    kept
}

/// Deletes a folder of copies. What a program has open and won't let go of
/// stays (Windows), and all the rest goes.
pub fn wipe(dir: &Path) {
    // It stops at the first file it can't delete.
    if std::fs::remove_dir_all(dir).is_ok() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            wipe(&entry.path());
        } else {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// `wipe` for a whole temp root. The list stays with what does: the program that
/// has a copy open can still save to it, and a later start looks.
pub fn wipe_root(root: &Path) {
    let list = std::fs::read(root.join(LIST));
    wipe(root);
    if let Ok(list) = list {
        let _ = std::fs::write(root.join(LIST), list);
    }
}

/// What the page has yet to tell the user about such edits.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct News {
    /// Where the ones that were kept are.
    kept: Vec<String>,
    /// The ones that couldn't be, and why.
    failed: Vec<String>,
}

impl News {
    fn is_empty(&self) -> bool {
        self.kept.is_empty() && self.failed.is_empty()
    }

    fn add(&mut self, more: News) {
        self.kept.extend(more.kept);
        self.failed.extend(more.failed);
    }
}

static NEWS: LazyLock<Mutex<News>> = LazyLock::new(Default::default);

fn news() -> MutexGuard<'static, News> {
    NEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Something for the page to tell. False: there is nothing in it.
pub fn add_news(kept: Kept) -> bool {
    let more = News { kept: kept.at.iter().map(|p| crate::display_path(p)).collect(), failed: kept.failed };
    let any = !more.is_empty();
    news().add(more);
    any
}

/// In the folder such edits are kept in: what nobody was told yet when the app
/// closed.
const UNTOLD: &str = "not-told.json";

/// What wasn't told yet, in this run and at the end of the last one. Each is
/// given once.
pub fn take_news(dir: Option<&Path>) -> News {
    let mut all = dir.map(untold_in).unwrap_or_default();
    if !all.is_empty() {
        let _ = std::fs::remove_file(dir.unwrap_or(Path::new("")).join(UNTOLD));
    }
    all.add(std::mem::take(&mut *news()));
    all
}

/// The app closes: what isn't told yet waits in `dir` for the next start.
pub fn leave_news(dir: &Path) {
    let ours = std::mem::take(&mut *news());
    if ours.is_empty() {
        return;
    }
    // Another copy of the app may have left some.
    let mut all = untold_in(dir);
    all.add(ours);
    if let Ok(text) = serde_json::to_vec(&all) {
        let _ = make_private(dir).and_then(|()| std::fs::write(dir.join(UNTOLD), text));
    }
}

fn untold_in(dir: &Path) -> News {
    std::fs::read(dir.join(UNTOLD)).ok().and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

/// Writes `content` to a new folder in `to`, under the copy's own name, so it
/// opens in the same program. Only for this user, as the temp folder is.
fn put_in(to: &Path, copy: &Path, content: &[u8]) -> std::io::Result<PathBuf> {
    let name = copy.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    make_private(to)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    for n in 0..1000 {
        let dir = to.join(if n == 0 { now.to_string() } else { format!("{now}-{n}") });
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        let path = dir.join(name);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(content)?;
        file.sync_all()?;
        return Ok(path);
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

fn make_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("submarine-live-edit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let copy = dir.join(name);
        std::fs::write(&copy, data).unwrap();
        synced(&copy, hash(data));
        copy
    }

    fn kept_all(dir: &Path, to: Option<&Path>) -> Vec<PathBuf> {
        let kept = keep_unsent(dir, to);
        assert!(kept.failed.is_empty(), "{kept:?}");
        kept.at
    }

    #[test]
    fn edits_the_server_never_got_are_kept_and_the_rest_is_not() {
        let base = temp_dir("kept");
        let (session, other, to) = (base.join("sftp_1"), base.join("sftp_10"), base.join("unsent"));
        let edited = open(&session.join("a"), "app.conf", b"old");
        let sent = open(&session.join("b"), "sent.txt", b"old");
        open(&session.join("c"), "untouched.txt", b"as it was");
        let gone = open(&session.join("d"), "gone.txt", b"x");
        let elsewhere = open(&other.join("a"), "app.conf", b"old");
        std::fs::write(&edited, b"an hour of work").unwrap();
        std::fs::write(&sent, b"new").unwrap();
        synced(&sent, hash(b"new"));
        std::fs::remove_file(&gone).unwrap();
        std::fs::write(&elsewhere, b"another tab's").unwrap();

        let kept = kept_all(&session, Some(&to));
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].starts_with(&to) && kept[0].ends_with("app.conf"), "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"an hour of work");
        // Once: a second wipe has nothing left to keep.
        assert!(kept_all(&session, Some(&to)).is_empty());
        // Another tab's copy (its folder's name only starts the same) stays its own.
        assert_eq!(kept_all(&other, Some(&to)).len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    // Closing a tab wipes its copies twice: from the tab's close and from the
    // end of its view.
    #[test]
    fn two_that_keep_at_once_keep_an_edit_once() {
        let base = temp_dir("twice");
        let (dir, to) = (base.join("s"), base.join("to"));
        for n in 0..20 {
            std::fs::write(open(&dir.join(n.to_string()), "a.txt", b"old"), format!("edit {n}")).unwrap();
        }
        let kept: usize = std::thread::scope(|s| {
            let both: Vec<_> = (0..2).map(|_| s.spawn(|| kept_all(&dir, Some(&to)).len())).collect();
            both.into_iter().map(|one| one.join().unwrap()).sum()
        });
        assert_eq!(kept, 20);
        let _ = std::fs::remove_dir_all(&base);
    }

    // The upload emptied the server's file and broke off. With the edit undone,
    // the copy is what the server last had whole, and all there is of it.
    #[test]
    fn after_an_upload_that_broke_off_the_old_text_counts_as_not_uploaded() {
        let base = temp_dir("cut-short");
        let (dir, to) = (base.join("s"), base.join("to"));
        let copy = open(&dir, "app.conf", b"as it was");
        cut_short(&copy);
        let kept = kept_all(&dir, Some(&to));
        assert_eq!(kept.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [b"as it was"]);

        let copy = open(&dir, "app.conf", b"as it was");
        cut_short(&copy);
        synced(&copy, hash(b"as it was"));
        assert!(kept_all(&dir, Some(&to)).is_empty(), "the next one went through");
        // What is kept already isn't kept again for that.
        std::fs::write(&copy, b"new").unwrap();
        assert_eq!(kept_all(&dir, Some(&to)).len(), 1);
        cut_short(&copy);
        assert!(kept_all(&dir, Some(&to)).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn two_files_of_one_name_kept_at_once_stay_apart() {
        let base = temp_dir("apart");
        for (k, text) in [("a", "one"), ("b", "two")] {
            let copy = open(&base.join("s").join(k), "index.php", b"old");
            std::fs::write(copy, text).unwrap();
        }
        let mut found: Vec<String> =
            kept_all(&base.join("s"), Some(&base.join("to"))).iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
        found.sort();
        assert_eq!(found, ["one", "two"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_edit_that_cannot_be_kept_is_an_error_and_is_tried_again() {
        let base = temp_dir("blocked");
        let copy = open(&base.join("s"), "a.txt", b"old");
        std::fs::write(&copy, b"new").unwrap();
        assert_eq!(keep_unsent(&base.join("s"), None).failed.len(), 1);
        // A file where the folder should be.
        let blocked = base.join("to");
        std::fs::write(&blocked, b"").unwrap();
        assert_eq!(keep_unsent(&base.join("s"), Some(&blocked)).failed.len(), 1);
        std::fs::remove_file(&blocked).unwrap();
        assert_eq!(kept_all(&base.join("s"), Some(&blocked)).len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    // The first one that couldn't be read used to leave the others where they
    // were, in a folder that is deleted a day later.
    #[test]
    fn one_copy_that_cannot_be_read_does_not_cost_the_others_theirs() {
        let base = temp_dir("one-locked");
        let dir = base.join("s");
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(open(&dir.join(name), name, b"old"), b"new").unwrap();
        }
        // A folder in its place is as unreadable as a locked file.
        let locked = dir.join("b.txt").join("b.txt");
        std::fs::remove_file(&locked).unwrap();
        std::fs::create_dir(&locked).unwrap();
        let kept = keep_unsent(&dir, Some(&base.join("to")));
        assert_eq!((kept.at.len(), kept.failed.len()), (2, 1), "{kept:?}");
        assert!(kept.failed[0].contains("b.txt"), "{kept:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // The tab is gone by the time its edits are kept, and at the app's exit so
    // is the page: it hears of them at the next start.
    #[test]
    fn what_nobody_was_told_is_told_at_the_next_start() {
        let base = temp_dir("news");
        let to = base.join("unsent-edits");
        assert!(!add_news(Kept::default()));
        let _ = take_news(None);
        leave_news(&to);
        assert!(!to.exists(), "nothing to leave");

        let kept = |name: &str| Kept { at: vec![to.join(name)], failed: vec![format!("{name}: locked")] };
        let news = |names: &[&str]| News {
            kept: names.iter().map(|n| crate::display_path(&to.join(n))).collect(),
            failed: names.iter().map(|n| format!("{n}: locked")).collect(),
        };
        assert!(add_news(kept("one")));
        leave_news(&to);
        assert_eq!(take_news(None), News::default());
        // The next run closes too before anyone asked, and then one asks.
        assert!(add_news(kept("two")));
        leave_news(&to);
        assert!(add_news(kept("three")));
        assert_eq!(take_news(Some(&to)), news(&["one", "two", "three"]));
        assert_eq!(take_news(Some(&to)), News::default(), "told once");
        let _ = std::fs::remove_dir_all(&base);
    }

    // The editor doesn't know that the tab is gone. A copy it has open can't be
    // wiped on Windows, and one that was wiped it may make again.
    #[test]
    fn a_save_long_after_the_tab_is_gone_is_kept_when_the_app_closes() {
        let base = temp_dir("after-the-tab");
        let (root, to) = (base.join("root"), base.join("unsent"));
        let session = root.join("sftp_session-1");
        let copy = open(&session.join("a"), "plan.docx", b"old");
        assert!(kept_all(&session, Some(&to)).is_empty(), "the tab closes, and there is nothing to keep");

        std::fs::write(&copy, b"an hour later").unwrap();
        let kept = kept_all(&root, Some(&to));
        assert_eq!(kept.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [b"an hour later"]);
        assert!(kept_all(&root, Some(&to)).is_empty(), "once");

        wipe(&session);
        assert!(!session.exists());
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, b"two hours later").unwrap();
        assert_eq!(kept_all(&root, Some(&to)).len(), 1);
        std::fs::write(&copy, b"old").unwrap();
        assert!(kept_all(&root, Some(&to)).is_empty(), "the server has this");
        let _ = std::fs::remove_dir_all(&base);
    }

    // The user may have dealt with what was kept, and deleted it.
    #[test]
    fn the_same_edit_after_the_file_was_opened_again_is_kept_again() {
        let base = temp_dir("again");
        let (dir, to) = (base.join("s"), base.join("to"));
        let copy = open(&dir, "a.txt", b"old");
        for _ in 0..2 {
            std::fs::write(&copy, b"new").unwrap();
            assert_eq!(kept_all(&dir, Some(&to)).len(), 1);
            assert!(kept_all(&dir, Some(&to)).is_empty());
            assert!(replace(&copy, b"old", Some(&to)).1.is_ok());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_file_opened_again_takes_the_place_of_its_last_copy() {
        let base = temp_dir("replace");
        let to = base.join("to");
        let copy = base.join("a.conf");
        let put = |content: &[u8], to: Option<&Path>| replace(&copy, content, to);
        let (kept, done) = put(b"a long first version", Some(&to));
        assert!(kept.at.is_empty() && done.is_ok());
        let (kept, done) = put(b"short", Some(&to));
        assert!(kept.at.is_empty() && done.is_ok(), "nothing was edited");
        assert_eq!(std::fs::read(&copy).unwrap(), b"short", "nothing of the last one is left");

        std::fs::write(&copy, b"edited").unwrap();
        let (kept, done) = put(b"newer", None);
        assert!(kept.at.is_empty() && done.unwrap_err().contains("a.conf"));
        assert_eq!(std::fs::read(&copy).unwrap(), b"edited", "it can't be kept, so it stays where it is");
        let (kept, done) = put(b"newer", Some(&to));
        assert!(done.is_ok());
        assert_eq!(std::fs::read(&kept.at[0]).unwrap(), b"edited");
        assert_eq!(std::fs::read(&copy).unwrap(), b"newer");
        assert!(kept_all(&copy, Some(&to)).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    // Word and Excel let others read a file they have open, not write it.
    #[cfg(windows)]
    fn as_word_opens_it(copy: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        OpenOptions::new().read(true).write(true).share_mode(FILE_SHARE_READ).open(copy).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_that_a_program_holds_on_to_stays_as_it_is_until_it_lets_go() {
        let base = temp_dir("held");
        let (root, to) = (base.join("root"), base.join("to"));
        let session = root.join("sftp_session-1");
        let copy = open(&session.join("a"), "plan.docx", b"old");
        let other = open(&session.join("b"), "secret.env", b"KEY=1");
        assert!(open_to_replace(&base.join("none")).unwrap().is_none());
        assert!(open_to_replace(&copy).unwrap().is_some());

        let mut word = as_word_opens_it(&copy);
        assert!(in_use(&open_to_replace(&copy).unwrap_err()));
        let (kept, done) = replace(&copy, b"newer", Some(&to));
        let why = done.unwrap_err();
        assert!(kept.at.is_empty() && why.starts_with("plan.docx is still open in another program"), "{why}");

        // The tab closes. All that can go goes.
        assert!(kept_all(&session, Some(&to)).is_empty());
        wipe(&session);
        assert!(copy.exists() && !other.exists());
        // Word saves: here in place.
        word.write_all(b"new").unwrap();
        // The app closes, and Word is still there.
        assert_eq!(kept_all(&root, Some(&to)).len(), 1);
        wipe_root(&root);
        assert!(copy.exists() && has_list(&root));
        word.write_all(b" and newer").unwrap();
        drop(word);
        // The next start.
        let kept = keep_left_behind(&root, Some(&to));
        assert_eq!(kept.at.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [b"new and newer"]);
        wipe_root(&root);
        assert!(!root.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_later_start_finds_the_edits_a_crash_left_behind() {
        let base = temp_dir("crash");
        let (root, to) = (base.join("root"), base.join("to"));
        let session = root.join("sftp_session-1");
        assert!(!has_list(&root));
        open(&session.join("a"), "untouched.txt", b"as it was");
        let edited = open(&session.join("b"), "app.conf", b"old");
        std::fs::write(&edited, b"an hour of work").unwrap();
        // The upload was under way: the server's file may be empty.
        cut_short(&open(&session.join("c"), "half.txt", b"new"));
        assert!(has_list(&root));

        let texts = |kept: &Kept| {
            let mut texts: Vec<_> = kept.at.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect();
            texts.sort();
            texts
        };
        assert_eq!(keep_left_behind(&root, None).failed.len(), 2, "nowhere to put them: they are still there");
        assert_eq!(texts(&keep_left_behind(&root, Some(&to))), ["an hour of work", "new"]);
        assert_eq!(texts(&keep_left_behind(&root, Some(&to))), [""; 0], "once");
        std::fs::write(&edited, b"and another").unwrap();
        assert_eq!(texts(&keep_left_behind(&root, Some(&to))), ["and another"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    // The editor saves an hour after the app has closed, and makes the folders
    // for that again.
    #[test]
    fn what_was_saved_after_the_end_of_the_app_is_kept_at_the_next_start() {
        let base = temp_dir("made-again");
        let (root, to) = (base.join("root"), base.join("to"));
        let copy = root.join("sftp_session-1").join("0123456789abcdef").join("app.conf");
        let drag = root.join("drag_session-1").join("0123456789abcdef").join("dragged.txt");
        for file in [&copy, &drag] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "an hour later").unwrap();
        }
        let texts = |kept: Kept| kept.at.iter().map(|p| std::fs::read_to_string(p).unwrap()).collect::<Vec<_>>();
        assert!(keep_left_behind(&root, Some(&to)).at.is_empty(), "nothing says what is an edit");
        list_made_again(&root);
        assert_eq!(texts(keep_left_behind(&root, Some(&to))), ["an hour later"]);
        assert!(has_list(&root) && texts(keep_left_behind(&root, Some(&to))).is_empty(), "once");
        std::fs::write(&copy, "two hours later").unwrap();
        assert_eq!(texts(keep_left_behind(&root, Some(&to))), ["two hours later"]);

        list_made_again(&base.join("none"));
        std::fs::create_dir_all(base.join("empty").join("sftp_session-1")).unwrap();
        list_made_again(&base.join("empty"));
        assert!(!has_list(&base.join("empty")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_list_reaches_nothing_outside_its_root() {
        let base = temp_dir("list");
        let root = base.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(base.join("secret.txt"), b"mine").unwrap();
        let outside = base.join("secret.txt").to_string_lossy().replace('\\', "\\\\");
        for name in ["../secret.txt", "x/../../secret.txt", outside.as_str(), ""] {
            let safe = r#"{"on_server":null,"kept":null}"#;
            std::fs::write(root.join(LIST), format!(r#"{{"{name}":{safe}}}"#)).unwrap();
            let kept = keep_left_behind(&root, Some(&base.join("to")));
            assert!(kept.at.is_empty() && kept.failed.is_empty(), "{name}: {kept:?}");
        }
        std::fs::write(root.join(LIST), "not a list").unwrap();
        assert!(keep_left_behind(&root, None).failed.is_empty());
        assert!(!base.join("to").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A watcher at work on a copy. Each upload is announced with what it
    /// sends, and ends when the test says how.
    struct Editing {
        saves: mpsc::Sender<()>,
        end: oneshot::Sender<LiveEditEnd>,
        uploads: mpsc::UnboundedReceiver<String>,
        ends: mpsc::UnboundedSender<Upload>,
        told: Arc<Mutex<Vec<Result<String, String>>>>,
        watching: tokio::task::JoinHandle<()>,
    }

    impl Editing {
        fn of(copy: &Path) -> Editing {
            let (saves, saved) = mpsc::channel(8);
            let (end, ended) = oneshot::channel();
            let (started, uploads) = mpsc::unbounded_channel();
            let (ends, how) = mpsc::unbounded_channel();
            let how = Arc::new(tokio::sync::Mutex::new(how));
            let told: Arc<Mutex<Vec<_>>> = Arc::default();
            let (copy, tell) = (copy.to_path_buf(), Arc::clone(&told));
            let watching = tokio::spawn(async move {
                let upload = |content: Vec<u8>| {
                    let how = Arc::clone(&how);
                    started.send(String::from_utf8(content).unwrap()).unwrap();
                    async move { how.lock().await.recv().await.unwrap() }
                };
                watch(&copy, "a.txt", (), saved, ended, upload, |word| tell.lock().unwrap().push(word)).await
            });
            Editing { saves, end, uploads, ends, told, watching }
        }

        async fn save(&self, copy: &Path, content: &str) {
            std::fs::write(copy, content).unwrap();
            self.saves.send(()).await.unwrap();
        }

        /// The upload that starts, if one does.
        async fn upload(&mut self) -> Option<String> {
            tokio::time::timeout(Duration::from_millis(300), self.uploads.recv()).await.ok().flatten()
        }

        /// What the user was told, once the watcher has ended.
        async fn told(self) -> Vec<Result<String, String>> {
            drop(self.end);
            tokio::time::timeout(Duration::from_secs(20), self.watching).await.expect("it ends").unwrap();
            std::mem::take(&mut self.told.lock().unwrap())
        }
    }

    // The file opened again during an upload read the half that was there, and
    // the watcher put that half back over the whole file.
    #[tokio::test]
    async fn opening_a_file_again_and_uploading_its_last_save_take_turns() {
        let base = temp_dir("turns");
        let to = base.join("to");
        for n in 0..12 {
            let copy = open(&base.join(n.to_string()), "a.txt", b"one");
            let mut editing = Editing::of(&copy);
            editing.save(&copy, "two").await;
            assert_eq!(editing.upload().await.as_deref(), Some("two"));
            let soon = |copy| tokio::time::timeout(Duration::from_millis(if n == 0 { 200 } else { 5 }), turn(copy));
            assert!(soon(&copy).await.is_err(), "the server has half of it");
            assert!(editing.ends.send(Upload::Done).is_ok());
            let opening = tokio::time::timeout(Duration::from_secs(20), turn(&copy)).await.unwrap();

            // Saved while the file is fetched. The new copy takes its place, and
            // this watcher, told only now, touches neither.
            editing.save(&copy, "three").await;
            if n == 0 {
                assert_eq!(editing.upload().await, None);
            }
            let (kept, done) = replace(&copy, b"two", Some(&to));
            assert!(done.is_ok());
            assert_eq!(std::fs::read(&kept.at[0]).unwrap(), b"three");
            editing.end.send(LiveEditEnd::Replaced).unwrap();
            drop(opening);
            tokio::time::timeout(Duration::from_secs(20), editing.watching).await.unwrap().unwrap();
            assert_eq!(editing.uploads.recv().await, None);
            assert_eq!(std::fs::read(&copy).unwrap(), b"two");
            assert_eq!(*editing.told.lock().unwrap(), [Ok("Auto-synced a.txt".to_string())]);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn every_save_is_uploaded_and_a_save_of_the_same_is_not() {
        let base = temp_dir("saves");
        let copy = open(&base.join("s"), "a.txt", b"one");
        let mut editing = Editing::of(&copy);
        editing.save(&copy, "one").await;
        assert_eq!(editing.upload().await, None, "only touched");
        // The server's file is empty after this, so the old text is news to it.
        editing.save(&copy, "two").await;
        assert_eq!(editing.upload().await.as_deref(), Some("two"));
        cut_short(&copy);
        editing.ends.send(Upload::Failed("the disk is full".into())).ok().unwrap();
        editing.save(&copy, "one").await;
        assert_eq!(editing.upload().await.as_deref(), Some("one"));
        editing.ends.send(Upload::Done).ok().unwrap();
        // An editor that takes the file away before it puts a new one there.
        std::fs::remove_file(&copy).unwrap();
        editing.saves.send(()).await.unwrap();
        assert_eq!(editing.upload().await, None);
        editing.save(&copy, "three").await;
        assert_eq!(editing.upload().await.as_deref(), Some("three"));
        editing.ends.send(Upload::Done).ok().unwrap();
        // One that comes with the end of the tab is left to `keep_unsent`.
        let synced = Ok("Auto-synced a.txt".to_string());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let failed = Err("a.txt wasn't uploaded: the disk is full. Save it again to try once more.".to_string());
        assert_eq!(editing.told().await, [failed, synced.clone(), synced]);
        assert_eq!(std::fs::read(&copy).unwrap(), b"three", "what closed the tab wipes it");
        let _ = std::fs::remove_dir_all(&base);
    }

    // Half a picture went up, and the rest with the next word on it.
    #[tokio::test]
    async fn a_save_that_still_goes_on_is_uploaded_when_it_is_over() {
        let base = temp_dir("going-on");
        let copy = open(&base.join("s"), "a.txt", b"one");
        let mut editing = Editing::of(&copy);
        // Its time says nothing: this computer's clock is long before it.
        let write = |mb: usize| {
            std::fs::write(&copy, "x".repeat(mb << 20)).unwrap();
            filetime::set_file_mtime(&copy, filetime::FileTime::from_unix_time(4_000_000_000, 0)).unwrap();
        };
        write(1);
        editing.saves.send(()).await.unwrap();
        for mb in 2..=4 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            write(mb);
        }
        // Not only when it has waited long enough.
        let went = tokio::time::timeout(Duration::from_secs(7), editing.uploads.recv()).await.expect("it is over").unwrap();
        assert_eq!(went.len() >> 20, 4);
        editing.ends.send(Upload::Done).ok().unwrap();
        assert_eq!(editing.upload().await.map(|text| text.len()), None);

        // The tab closes before it is over: what closes it keeps the copy.
        write(5);
        editing.saves.send(()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(editing.end);
        tokio::time::timeout(Duration::from_secs(20), editing.watching).await.expect("it ends").unwrap();
        assert!(editing.uploads.recv().await.is_none());
        assert_eq!(*editing.told.lock().unwrap(), [Ok("Auto-synced a.txt".to_string())]);
        let _ = std::fs::remove_dir_all(&base);
    }

    // That it wasn't uploaded was told of a save that only took its time.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_copy_nobody_can_read_yet_is_uploaded_when_its_program_lets_go() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = temp_dir("not-yet");
        let copy = open(&base.join("s"), "a.txt", b"one");
        let mut editing = Editing::of(&copy);
        let mut saving = OpenOptions::new().write(true).share_mode(0).open(&copy).unwrap();
        editing.saves.send(()).await.unwrap();
        assert_eq!(editing.upload().await, None);
        saving.write_all(b"two, and more").unwrap();
        drop(saving);
        let went = tokio::time::timeout(Duration::from_secs(20), editing.uploads.recv()).await.unwrap();
        assert_eq!(went.as_deref(), Some("two, and more"));
        editing.ends.send(Upload::Done).ok().unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(editing.told().await, [Ok("Auto-synced a.txt".to_string())]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn a_copy_that_a_program_keeps_to_itself_is_told_after_ten_seconds() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = temp_dir("to-itself");
        let copy = open(&base.join("s"), "a.txt", b"one");
        let editing = Editing::of(&copy);
        let program = OpenOptions::new().write(true).share_mode(0).open(&copy).unwrap();
        let start = tokio::time::Instant::now();
        editing.saves.send(()).await.unwrap();
        while editing.told.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!((10..12).contains(&start.elapsed().as_secs()), "{:?}", start.elapsed());
        let told = editing.told().await;
        assert!(matches!(&told[..], [Err(why)] if why.contains("can't be read")), "{told:?}");
        drop(program);
        let _ = std::fs::remove_dir_all(&base);
    }

    // The computer slept, and the file was saved before the tab had connected
    // again. That used to be the end of the uploads, without a word later on.
    #[tokio::test]
    async fn a_save_while_the_tab_is_not_connected_is_told_and_the_next_one_goes_up() {
        let base = temp_dir("not-connected");
        let copy = open(&base.join("s"), "a.txt", b"one");
        let mut editing = Editing::of(&copy);
        for (text, how) in [("two", Upload::NotConnected), ("three", Upload::Elsewhere), ("four", Upload::Done)] {
            editing.save(&copy, text).await;
            assert_eq!(editing.upload().await.as_deref(), Some(text));
            editing.ends.send(how).ok().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let told = editing.told().await;
        assert_eq!(told.len(), 3, "{told:?}");
        assert!(told[0].as_ref().unwrap_err().contains("isn't connected"), "{told:?}");
        assert!(told[1].as_ref().unwrap_err().contains(&crate::display_path(&copy)), "{told:?}");
        assert!(told[2].is_ok(), "{told:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // The user was told to save the file again, from a tab that was gone, and
    // then where the edit is.
    #[tokio::test]
    async fn an_upload_the_closing_of_its_tab_cut_off_is_not_told_twice() {
        let base = temp_dir("told-once");
        for (n, how) in [Upload::Failed("the connection was lost".into()), Upload::NotConnected].into_iter().enumerate() {
            let session = base.join(n.to_string());
            let copy = open(&session, "a.txt", b"one");
            let mut editing = Editing::of(&copy);
            editing.save(&copy, "two").await;
            assert!(editing.upload().await.is_some());
            drop(editing.end);
            editing.ends.send(how).ok().unwrap();
            tokio::time::timeout(Duration::from_secs(20), editing.watching).await.expect("it ends").unwrap();
            assert!(editing.told.lock().unwrap().is_empty());
            assert_eq!(kept_all(&session, Some(&base.join("to"))).len(), 1, "this tells of it");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // Its watcher ends, whatever the reason, with something in the copy that
    // isn't on the server, or with a copy that can't be read just now.
    #[tokio::test]
    async fn a_copy_stays_when_its_watcher_ends_with_edits_in_it() {
        let base = temp_dir("ends");
        for (n, says) in ["has changes", "may have changes"].iter().enumerate() {
            let copy = open(&base.join(n.to_string()), "a.txt", b"one");
            let editing = Editing::of(&copy);
            std::fs::remove_file(&copy).unwrap();
            match n {
                0 => std::fs::write(&copy, "two").unwrap(),
                // As unreadable as a locked file.
                _ => std::fs::create_dir(&copy).unwrap(),
            }
            drop(editing.saves);
            tokio::time::timeout(Duration::from_secs(20), editing.watching).await.unwrap().unwrap();
            let told = editing.told.lock().unwrap().clone();
            assert!(matches!(&told[..], [Err(why)] if why.contains(says) && why.contains(&crate::display_path(&copy))), "{told:?}");
            assert!(copy.exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // Closing right after a save cut the upload off, or called the edit lost
    // that was just arriving.
    #[tokio::test]
    async fn closing_waits_for_the_uploads_under_way_but_not_for_ever() {
        let base = temp_dir("last-uploads");
        let (session, to) = (base.join("s"), base.join("to"));
        let copy = open(&session, "a.txt", b"one");
        let mut editing = Editing::of(&copy);
        editing.save(&copy, "two").await;
        assert!(editing.upload().await.is_some());

        let short = Duration::from_millis(50);
        let asked = std::time::Instant::now();
        uploads_in(&base.join("another"), Duration::from_secs(20)).await;
        assert!(asked.elapsed() < Duration::from_secs(10), "another tab's");
        let ends = editing.ends.clone();
        let through = async move {
            tokio::time::sleep(short).await;
            ends.send(Upload::Done).ok().unwrap();
        };
        tokio::join!(uploads_in(&session, Duration::from_secs(20)), through);
        assert!(kept_all(&session, Some(&to)).is_empty(), "the server has it");

        editing.save(&copy, "three").await;
        assert!(editing.upload().await.is_some());
        uploads_in(&session, short).await;
        assert_eq!(editing.told.lock().unwrap().len(), 1, "it's still going");
        let _ = std::fs::remove_dir_all(&base);
    }

    // On a network that is gone each tab waited for its own uploads, and a page
    // that was reloaded with a few of them open gave up before the profile was
    // closed: its key stayed in memory.
    #[tokio::test]
    async fn an_upload_waited_for_in_vain_is_not_waited_for_again() {
        let base = temp_dir("in-vain");
        let sessions = ["sftp_1", "sftp_2", "sftp_3"].map(|name| base.join(name));
        let copies = sessions.clone().map(|session| open(&session.join("a"), "a.txt", b"one"));
        let mut hang = Vec::new();
        for copy in &copies[..2] {
            hang.push(turn(copy).await);
        }
        let started = std::time::Instant::now();
        uploads_in(&base, Duration::from_millis(300)).await;
        assert!(started.elapsed() >= Duration::from_millis(300));
        for session in &sessions {
            uploads_in(session, Duration::from_secs(60)).await;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "one wait for all of them");

        // The next upload of the same file is another one.
        hang.clear();
        for copy in [&copies[0], &copies[2]] {
            let _next = turn(copy).await;
            let asked = std::time::Instant::now();
            uploads_in(&base, Duration::from_millis(100)).await;
            assert!(asked.elapsed() >= Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // One tab's upload was through and its next one began while another tab's was
    // still waited for. The end of the app cut that one off.
    #[tokio::test]
    async fn no_upload_starts_once_everything_closes() {
        let base = temp_dir("end-all");
        let (root, to) = (base.join("root"), base.join("to"));
        let (mut watchers, mut tabs) = (HashMap::new(), Vec::new());
        for session in ["session-1", "session-2"] {
            let copy = open(&root.join(format!("sftp_{session}")).join("a"), "a.txt", b"one");
            let mut editing = Editing::of(&copy);
            editing.save(&copy, "two").await;
            assert_eq!(editing.upload().await.as_deref(), Some("two"));
            // Saved again while that is on its way.
            editing.save(&copy, "three").await;
            watchers.insert(crate::ssh_manager::live_edit_key(session, "me web", "/a.txt"), editing.end);
            tabs.push((editing.uploads, editing.ends, editing.watching));
        }
        let watchers = tokio::sync::Mutex::new(watchers);
        let through = async {
            for (n, (_, ends, _)) in tabs.iter().enumerate() {
                tokio::time::sleep(Duration::from_millis(100 + 400 * n as u64)).await;
                ends.send(Upload::Done).ok().unwrap();
            }
        };
        let (sessions, ()) = tokio::join!(end_all(&watchers, &root), through);
        assert_eq!(sessions, HashSet::from(["session-1", "session-2"].map(String::from)));
        assert!(watchers.lock().await.is_empty());
        for (mut uploads, _ends, watching) in tabs {
            tokio::time::timeout(Duration::from_secs(20), watching).await.expect("it ends").unwrap();
            assert_eq!(uploads.recv().await, None, "the last save goes nowhere");
        }
        let kept = kept_all(&root, Some(&to));
        assert_eq!(kept.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [b"three", b"three"], "but it is kept");
        let _ = std::fs::remove_dir_all(&base);
    }

    // A program that writes the copy in place, bit by bit.
    #[test]
    fn a_save_counts_once_it_is_all_there() {
        let dir = temp_dir("slow-save");
        let copy = dir.join("big.csv");
        std::fs::write(&copy, "").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut watching = crate::file_watch::debouncer(Duration::from_millis(300), tx).unwrap();
        watching.watcher().watch(&dir, notify::RecursiveMode::NonRecursive).unwrap();
        let writer = std::thread::spawn({
            let copy = copy.clone();
            move || {
                for _ in 0..30 {
                    let mut file = OpenOptions::new().append(true).open(&copy).unwrap();
                    file.write_all(&[b'x'; 1000]).unwrap();
                    drop(file);
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        });
        let mut found = Vec::new();
        while let Ok(events) = rx.recv_timeout(Duration::from_secs(3)) {
            if is_saved(&events.unwrap(), OsStr::new("big.csv")) {
                found.push(std::fs::metadata(&copy).unwrap().len());
            }
        }
        writer.join().unwrap();
        // (One more if this computer was busy with something else meanwhile.)
        assert!(found.last() == Some(&30_000) && found.len() <= 2, "{found:?}");
        drop(watching);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_watcher_ends_after_twelve_hours_without_a_save_and_takes_the_copy_with_it() {
        let base = temp_dir("idle");
        let hours = |n: u64| tokio::time::sleep(Duration::from_secs(n * 3600));
        let copy = open(&base.join("s"), "a.txt", b"one");
        let editing = Editing::of(&copy);
        hours(11).await;
        // Any write counts, also one that changes nothing.
        editing.save(&copy, "one").await;
        hours(11).await;
        assert!(!editing.watching.is_finished() && copy.exists());
        hours(2).await;
        editing.watching.await.unwrap();
        assert!(!copy.parent().unwrap().exists());
        let told = editing.told.lock().unwrap().clone();
        assert!(matches!(&told[..], [Err(why)] if why.contains("for 12 hours")), "{told:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

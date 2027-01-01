//! A folder watched for changes: a mirror's, and the one a live edit's copy is in.
//!
//! On Linux the system also reports files and folders that were only opened,
//! and the debouncer passes those on like any other, as it keeps nothing of an
//! event but its path. A mirror opens what it uploads, so one edit made it
//! upload the file again and again, and a look through its folders came back
//! as a change to each of them. So they are dropped here, before the debouncer.

use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind, RenameMode};
use notify::{Config, Event, EventHandler, RecommendedWatcher, RecursiveMode, Watcher, WatcherKind};
use notify_debouncer_mini::{new_debouncer_opt, DebounceEventHandler, DebounceEventResult, DebouncedEvent, DebouncedEventKind, Debouncer};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// A file that nobody has written to for this long is likely to be whole.
pub const QUIET: Duration = Duration::from_millis(500);

/// A file's size and time, by which an edit of it shows.
pub type Stamp = (u64, Option<SystemTime>);

pub fn stamp_of(meta: &std::fs::Metadata) -> Stamp {
    (meta.len(), meta.modified().ok())
}

/// Whether the file at `path`, which is like `now` and `was` like that `QUIET` ago
/// (if it was looked at then), is likely to be whole.
///
/// It isn't always when the system is quiet about it. Of a file that a program
/// writes bit by bit, Windows reports little more than the start and the end, and
/// one that Windows itself copies can't even be read until it is done.
pub async fn looks_whole(path: &Path, now: &Stamp, was: Option<&Stamp>) -> bool {
    // A smaller one goes as it is: there is little to lose.
    const BIG: u64 = 1024 * 1024;
    // By its own time, mostly. On a share that comes from another computer's clock.
    let rested = was == Some(now) || now.1.and_then(|time| time.elapsed().ok()).is_some_and(|ago| ago >= QUIET);
    if now.0 >= BIG && !rested {
        return false;
    }
    !(cfg!(windows) && tokio::fs::File::open(path).await.is_err_and(|e| crate::live_edit::in_use(&e)))
}

/// Nothing was changed: something was opened or read. (Closed after writing
/// isn't that: it is the last word on a file that was written to.)
fn only_looked_at(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Access(access) if !matches!(access, AccessKind::Close(AccessMode::Write)))
}

/// Some of the paths in a watched folder.
#[derive(Clone, Default)]
pub struct Paths(Arc<Mutex<HashSet<PathBuf>>>);

impl Paths {
    /// Returns whether it wasn't one yet.
    pub fn add(&self, path: &Path) -> bool {
        self.paths().insert(path.to_path_buf())
    }

    pub fn has(&self, path: &Path) -> bool {
        self.paths().contains(path)
    }

    /// Whether `path` is one, and from now on it isn't.
    pub fn take(&self, path: &Path) -> bool {
        self.paths().remove(path)
    }

    fn paths(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What is noted of a change in a mirror's folder as soon as the system reports
/// it. The debouncer keeps nothing of it but the path, and passes that on later.
#[derive(Clone, Default)]
pub struct Notes {
    /// The paths that something was made at, or moved to, until each is taken. A
    /// folder that is moved into place is named once, without a word on what is in
    /// it, and what the debouncer passes on reads the same when only a file in a
    /// folder changed.
    pub arrivals: Paths,
    /// The paths that changed and that the mirror is yet to be told of.
    pub untold: Paths,
    /// The files that haven't changed since they were added, which the mirror does
    /// before it reads one to send it. While a big file is on its way the
    /// debouncer names it again and again, and each time it was sent once more.
    pub unchanged: Paths,
}

impl Notes {
    fn changed(&self, path: &Path, arrived: bool) {
        self.unchanged.take(path);
        self.untold.add(path);
        if arrived {
            self.arrivals.add(path);
        }
    }
}

/// The paths that don't stop changing, and since when each is kept waiting.
///
/// A file that was copied here, downloaded or packed was sent again and again as
/// it grew, all but the last time for nothing. So a file has to be quiet first.
/// But a log never is: it goes every ten seconds.
#[derive(Default)]
struct Patience(HashMap<PathBuf, Instant>);

impl Patience {
    const LIMIT: Duration = Duration::from_secs(10);

    /// The paths whose turn it is. No other is lost: the debouncer names one that
    /// was still changing (`AnyContinuous`) again.
    fn ready(&mut self, events: Vec<DebouncedEvent>, now: Instant) -> Vec<PathBuf> {
        let mut ready = Vec::with_capacity(events.len());
        for DebouncedEvent { path, kind } in events {
            if kind == DebouncedEventKind::AnyContinuous {
                let since = self.0.entry(path.clone()).or_insert(now);
                if now.duration_since(*since) < Self::LIMIT {
                    continue;
                }
                *since = now;
            } else {
                self.0.remove(&path);
            }
            ready.push(path);
        }
        ready
    }
}

/// Something was made there, or moved there.
fn arrived(kind: &EventKind) -> bool {
    match kind {
        EventKind::Create(_) => true,
        // Which end of the move it is, macOS doesn't say.
        EventKind::Modify(ModifyKind::Name(end)) => *end != RenameMode::From,
        _ => false,
    }
}

thread_local! {
    /// Where the watcher being made on this thread notes what changes: the
    /// debouncer makes it itself, and has nothing to pass on to it.
    static NOTED: RefCell<Option<Notes>> = const { RefCell::new(None) };
}

/// The folders watched whose path has a link in it, as the system reports them
/// and as they were asked for. macOS names what changed by the path without
/// links (`/private/tmp/site` for `/tmp/site`): nobody knew it by that name, and
/// a mirror of such a folder sent nothing after its first sync.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<(PathBuf, PathBuf)>>>);

impl Asked {
    fn folders(&self) -> MutexGuard<'_, Vec<(PathBuf, PathBuf)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, real: PathBuf, asked: &Path) {
        if real != asked {
            self.folders().push((real, asked.to_path_buf()));
        }
    }

    fn remove(&self, asked: &Path) {
        self.folders().retain(|(_, a)| a != asked);
    }

    /// `path` by the name its folder was asked for with.
    fn rename(&self, path: &mut PathBuf) {
        for (real, asked) in self.folders().iter() {
            if let Ok(rest) = path.strip_prefix(real) {
                *path = if rest.as_os_str().is_empty() { asked.clone() } else { asked.join(rest) };
                return;
            }
        }
    }
}

/// The system's own watcher, without what changes nothing.
pub struct ChangeWatcher {
    watcher: RecommendedWatcher,
    asked: Asked,
}

impl Watcher for ChangeWatcher {
    fn new<F: EventHandler>(mut handler: F, config: Config) -> notify::Result<Self> {
        let notes = NOTED.with_borrow(Clone::clone);
        let asked = Asked::default();
        let named = asked.clone();
        let changes = move |mut event: notify::Result<Event>| {
            if let Ok(event) = &mut event {
                if only_looked_at(&event.kind) {
                    return;
                }
                event.paths.iter_mut().for_each(|path| named.rename(path));
                if let Some(notes) = &notes {
                    event.paths.iter().for_each(|path| notes.changed(path, arrived(&event.kind)));
                }
            }
            handler.handle_event(event);
        };
        RecommendedWatcher::new(changes, config).map(|watcher| ChangeWatcher { watcher, asked })
    }

    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        if cfg!(target_os = "macos") {
            if let Ok(real) = path.canonicalize() {
                self.asked.add(real, path);
            }
        }
        self.watcher.watch(path, mode)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.asked.remove(path);
        self.watcher.unwatch(path)
    }

    fn configure(&mut self, option: Config) -> notify::Result<bool> {
        self.watcher.configure(option)
    }

    fn kind() -> WatcherKind {
        RecommendedWatcher::kind()
    }
}

/// A watcher whose `handler` hears which paths changed, once they have been
/// quiet for `quiet` (or every `quiet` while they aren't).
pub fn debouncer(quiet: Duration, handler: impl DebounceEventHandler) -> notify::Result<Debouncer<ChangeWatcher>> {
    new_debouncer_opt(notify_debouncer_mini::Config::default().with_timeout(quiet), handler)
}

/// The same for a mirror, with its `Notes`. `handler` hears of a path that isn't
/// quiet only when it has waited long enough (`Patience`). Each path noted
/// comes to it, later.
pub fn debouncer_with_notes(
    quiet: Duration,
    mut handler: impl FnMut(notify::Result<Vec<PathBuf>>) + Send + 'static,
) -> notify::Result<(Debouncer<ChangeWatcher>, Notes)> {
    let notes = Notes::default();
    let untold = notes.untold.clone();
    let mut patience = Patience::default();
    let tell = move |events: DebounceEventResult| {
        let paths = events.map(|events| patience.ready(events, Instant::now()));
        if let Ok(paths) = &paths {
            if paths.is_empty() {
                return;
            }
            paths.iter().for_each(|path| {
                untold.take(path);
            });
        }
        handler(paths);
    };
    NOTED.set(Some(notes.clone()));
    let made = debouncer(quiet, tell);
    NOTED.set(None);
    Ok((made?, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::mpsc::Receiver;

    /// The paths that changed, in the order they were told, until it has been
    /// quiet for a while.
    fn told(rx: &Receiver<notify::Result<Vec<PathBuf>>>) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        while let Ok(more) = rx.recv_timeout(Duration::from_millis(1500)) {
            paths.extend(more.unwrap());
        }
        paths
    }

    /// Their names.
    fn changed(rx: &Receiver<notify::Result<Vec<PathBuf>>>) -> BTreeSet<String> {
        told(rx).iter().filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned())).collect()
    }

    // macOS reports the path without links. The other tests here show it there:
    // its temporary folder is behind one.
    #[test]
    fn a_change_has_the_name_its_folder_was_asked_for_with() {
        let asked = Asked::default();
        asked.add("/private/tmp/site".into(), Path::new("/tmp/site"));
        asked.add("/srv/www".into(), Path::new("/srv/www"));
        let named = |path: &str| {
            let mut path = PathBuf::from(path);
            asked.rename(&mut path);
            path
        };
        assert_eq!(named("/private/tmp/site/css/a.css"), Path::new("/tmp/site/css/a.css"));
        // The folder itself, with nothing put after it.
        assert_eq!(named("/private/tmp/site").as_os_str(), "/tmp/site");
        for other in ["/private/tmp/site2/a", "/srv/www/a", "/tmp/site/a"] {
            assert_eq!(named(other), Path::new(other));
        }
        asked.remove(Path::new("/tmp/site"));
        assert_eq!(named("/private/tmp/site/a"), Path::new("/private/tmp/site/a"));
    }

    // What a mirror does with a file that changed, and the look it takes at its
    // folders after a burst, are no changes themselves.
    #[test]
    fn looking_at_files_and_folders_is_no_change() {
        let root = std::env::temp_dir().join(format!("submarine-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for i in 0..5 {
            let dir = root.join(format!("d{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.txt"), "1").unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut watching, _) = debouncer_with_notes(Duration::from_millis(100), move |paths| tx.send(paths).unwrap()).unwrap();
        watching.watcher().watch(&root, RecursiveMode::Recursive).unwrap();
        let look = || {
            for i in 0..5 {
                let dir = root.join(format!("d{i}"));
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
                assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"1");
            }
        };
        // What was made just before may still be told: macOS is late with it,
        // and Windows says that a folder has changed when it is next opened.
        look();
        changed(&rx);

        look();
        assert_eq!(changed(&rx), BTreeSet::new());

        std::fs::write(root.join("d3").join("a.txt"), "2").unwrap();
        std::fs::write(root.join("d4").join("new.txt"), "").unwrap();
        std::fs::remove_file(root.join("d1").join("a.txt")).unwrap();
        let names = changed(&rx);
        assert!(names.contains("a.txt") && names.contains("new.txt"), "{names:?}");
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_that_is_moved_into_place_has_arrived() {
        let root = std::env::temp_dir().join(format!("submarine-arrive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["dist", "new"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("a.txt"), dir).unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut watching, notes) = debouncer_with_notes(Duration::from_millis(100), move |paths| tx.send(paths).unwrap()).unwrap();
        let arrivals = notes.arrivals;
        watching.watcher().watch(&root, RecursiveMode::Recursive).unwrap();
        changed(&rx);
        let dist = root.join("dist");
        arrivals.take(&dist);

        // Something changed in it. (macOS may still tell how the folder was made.)
        std::fs::write(dist.join("a.txt"), "2").unwrap();
        assert!(changed(&rx).contains("a.txt"));
        assert!(cfg!(target_os = "macos") || !arrivals.has(&dist));

        std::fs::rename(&dist, root.join("old")).unwrap();
        std::fs::rename(root.join("new"), &dist).unwrap();
        assert!(changed(&rx).contains("dist"));
        assert!(arrivals.take(&dist) && !arrivals.has(&dist));
        std::fs::create_dir(root.join("made")).unwrap();
        assert!(changed(&rx).contains("made") && arrivals.take(&root.join("made")));
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_was_added_as_unchanged_is_so_until_it_changes() {
        let root = std::env::temp_dir().join(format!("submarine-unchanged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (a, b) = (root.join("a.txt"), root.join("b.txt"));
        for path in [&a, &b] {
            std::fs::write(path, "1").unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut watching, notes) = debouncer_with_notes(Duration::from_millis(100), move |paths| tx.send(paths).unwrap()).unwrap();
        watching.watcher().watch(&root, RecursiveMode::Recursive).unwrap();
        changed(&rx);
        for path in [&a, &b] {
            assert!(notes.unchanged.add(path) && !notes.unchanged.add(path));
        }

        std::fs::write(&a, "2").unwrap();
        assert!(changed(&rx).contains("a.txt"));
        assert!(!notes.unchanged.has(&a) && notes.unchanged.has(&b));
        // Whoever was to hear of it has.
        assert!(!notes.untold.has(&a));
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    // It was sent again and again as it grew, all but the last time for nothing.
    #[test]
    fn a_file_that_grows_is_told_of_once_it_is_quiet() {
        let root = std::env::temp_dir().join(format!("submarine-growing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let grown = root.join("big.zip");
        let size = { let grown = grown.clone(); move || std::fs::metadata(&grown).map_or(0, |meta| meta.len()) };
        let (mut watching, notes) = debouncer_with_notes(Duration::from_millis(300), {
            let grown = grown.clone();
            move |paths| tx.send((paths.unwrap().contains(&grown), size())).unwrap()
        })
        .unwrap();
        watching.watcher().watch(&root, RecursiveMode::Recursive).unwrap();
        for _ in 0..30 {
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&grown).unwrap();
            std::io::Write::write_all(&mut file, &[b'x'; 1000]).unwrap();
            drop(file);
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(notes.untold.has(&grown));
        let mut sizes = Vec::new();
        while let Ok((it, size)) = rx.recv_timeout(Duration::from_secs(3)) {
            sizes.extend(it.then_some(size));
        }
        // (One more if this computer was busy with something else meanwhile.)
        assert!(sizes.last() == Some(&30_000) && sizes.len() <= 2, "{sizes:?}");
        assert!(!notes.untold.has(&grown));
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    // A log would wait for good.
    #[test]
    fn a_file_that_is_never_quiet_is_told_of_now_and_then() {
        let start = Instant::now();
        let mut patience = Patience::default();
        let mut told_at = |names: &[&str], kind: DebouncedEventKind, seconds: std::ops::Range<u64>| -> Vec<(u64, String)> {
            seconds
                .flat_map(|s| {
                    let events = names.iter().map(|name| DebouncedEvent::new(name.into(), kind)).collect();
                    let ready = patience.ready(events, start + Duration::from_secs(s));
                    ready.into_iter().map(move |path| (s, path.to_string_lossy().into_owned()))
                })
                .collect()
        };
        let still = DebouncedEventKind::AnyContinuous;
        assert_eq!(told_at(&["log"], still, 0..35), [(10, "log".into()), (20, "log".into()), (30, "log".into())]);
        // At once when it is quiet, and from there it starts again.
        assert_eq!(told_at(&["log", "new"], DebouncedEventKind::Any, 35..36), [(35, "log".into()), (35, "new".into())]);
        assert_eq!(told_at(&["log"], still, 36..50), [(46, "log".into())]);
    }
}

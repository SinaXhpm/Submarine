//! Session logs (#397): a terminal's output written to a file while the session
//! runs, so a dropped connection keeps what came before it. Settings → Terminal
//! has this device's default (what to log, the folder, the file name, append or
//! overwrite), and a server can have its own choice. SSH shells, terminals in a
//! container and telnet log the same way.
//!
//! The terminal's pump hands each piece of output to [`SessionLog::write`] as it
//! comes, before anything is cut down for the screen, so output the screen
//! skipped under a flood is still logged. The file is written on a thread of its
//! own: a log folder that is slow to answer (a network or cloud drive) must not
//! hold up the pump, which keeps the whole connection going (russh's channel
//! backpressure). If the thread falls behind, what doesn't fit its queue isn't
//! logged, and the log says how much.
//!
//! Two kinds of log:
//!   - [`Mode::All`]: the output as it came, escape sequences and all, for a
//!     replay with `cat` in a terminal.
//!   - [`Mode::Text`]: the text only, for reading: escape sequences and control
//!     characters are left out, a carriage return or a backspace moves back on
//!     the line, so what was typed over is written once.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The file name used when Settings has none: the server's name, then the date
/// and time the session opened.
pub const DEFAULT_FILE_NAME: &str = "&S &Y-&M-&D &T.log";

/// Pieces of output the log thread may have waiting (each up to an SSH packet,
/// 32 KiB): at most a few MB held while the file is slow.
const QUEUE: usize = 256;

/// A text log writes a line once it ends. A line still open (a prompt) is
/// written after this long without output.
const OPEN_LINE_WAIT: Duration = Duration::from_secs(1);

/// A line longer than this is written in parts (a screen redrawn without line
/// breaks would otherwise grow without end).
const MAX_LINE: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// The text only.
    Text,
    /// Everything, as it came.
    All,
}

/// What the page asks for when it opens a terminal (util/sessionLog.ts). `None`
/// from the page, or mode `off`, logs nothing.
#[derive(serde::Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Request {
    /// "text", "all" or "off".
    pub mode: String,
    /// Where the logs go; empty is [`default_folder`].
    pub folder: String,
    /// The file name, with `&` codes (see [`file_name`]); empty is
    /// [`DEFAULT_FILE_NAME`].
    pub file_name: String,
    /// Add to a log that exists rather than start it again.
    pub append: bool,
    /// The server's name in this profile, for `&S`.
    pub server_name: String,
    /// The server in this profile, for `&H` and `&P`; 0 for none (a quick
    /// connect).
    pub server_id: i32,
}

/// Where a log goes and how, worked out from a [`Request`].
#[derive(Clone, Debug)]
pub struct Target {
    pub mode: Mode,
    pub path: PathBuf,
    pub append: bool,
    /// The line written first, so sessions appended to one file stay apart.
    pub header: String,
}

/// What the log thread tells about the file.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// The log is being written to this file.
    Opened(PathBuf),
    /// The file couldn't be opened or written; the log stopped.
    Failed(String),
}

/// The folder logs go to when Settings names none: "Submarine logs" in the
/// user's Documents (or home folder).
pub fn default_folder() -> Option<PathBuf> {
    let dirs = directories::UserDirs::new()?;
    let base = dirs.document_dir().unwrap_or_else(|| dirs.home_dir()).to_path_buf();
    Some(base.join("Submarine logs"))
}

/// Works out where and how to log, or `None` for no log. `host` and `port` are
/// the server's, empty and 0 when unknown.
pub fn target(req: &Request, host: &str, port: u16, now: chrono::DateTime<chrono::Local>) -> Result<Option<Target>, String> {
    let mode = match req.mode.as_str() {
        "text" => Mode::Text,
        "all" => Mode::All,
        _ => return Ok(None),
    };
    let folder = match req.folder.trim() {
        "" => default_folder().ok_or("There's no Documents folder for the session log. Choose a folder in Settings.")?,
        f => PathBuf::from(f),
    };
    if !folder.is_absolute() {
        return Err(format!("The session log folder isn't a full path: {}", folder.display()));
    }
    let pattern = match req.file_name.trim() {
        "" => DEFAULT_FILE_NAME,
        p => p,
    };
    let name = if req.server_name.trim().is_empty() { host } else { req.server_name.trim() };
    let path = folder.join(file_name(pattern, name, host, port, now));
    let header = format!(
        "=== Submarine session log: {}, {} ===\n",
        if name.is_empty() { "terminal" } else { name },
        now.format("%Y-%m-%d %H:%M:%S")
    );
    Ok(Some(Target { mode, path, append: req.append, header }))
}

/// The log's file name from a pattern with PuTTY's codes: `&S` the server's
/// name, `&H` its host, `&P` its port, `&Y` `&M` `&D` the date, `&T` the time
/// (hhmmss) and `&&` an `&`. Another `&` stays as it is. Slashes in the pattern
/// make folders under the log folder; what a code puts in never does (a server
/// name comes from a shared profile too), and `..` is left out.
pub fn file_name(pattern: &str, server: &str, host: &str, port: u16, now: chrono::DateTime<chrono::Local>) -> PathBuf {
    use chrono::{Datelike, Timelike};
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        let value = match chars.peek() {
            Some('S') => safe_part(server),
            Some('H') => safe_part(host),
            Some('P') => if port == 0 { String::new() } else { port.to_string() },
            Some('Y') => format!("{:04}", now.year()),
            Some('M') => format!("{:02}", now.month()),
            Some('D') => format!("{:02}", now.day()),
            Some('T') => format!("{:02}{:02}{:02}", now.hour(), now.minute(), now.second()),
            Some('&') => "&".to_string(),
            _ => {
                out.push('&');
                continue;
            }
        };
        chars.next();
        out.push_str(&value);
    }
    let mut path = PathBuf::new();
    for part in out.split(['/', '\\']) {
        let part = safe_part(part);
        if !part.is_empty() && part != "." && part != ".." {
            path.push(part);
        }
    }
    if path.as_os_str().is_empty() {
        path.push("session.log");
    }
    path
}

/// A piece of a file name: no characters Windows forbids in one, no slashes,
/// no control characters, no spaces or dots at the end (Windows drops those).
fn safe_part(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    cleaned.trim().trim_end_matches(['.', ' ']).to_string()
}

/// A piece of output, after `skipped` bytes that didn't fit the queue. One
/// message for both: a note sent on its own could take the queue's last place
/// and push out the output after it.
struct Msg {
    skipped: usize,
    data: Vec<u8>,
}

/// A terminal's log, held by its pump. Dropping it ends the log: the thread
/// writes what it still has and closes the file.
pub struct SessionLog {
    tx: SyncSender<Msg>,
    skipped: usize,
    /// What was skipped at the end, for the thread once the log is dropped.
    left: Arc<AtomicUsize>,
}

impl SessionLog {
    /// Starts the log thread, which opens the file and tells `report` how that
    /// went, and later whether a write failed.
    pub fn start(target: Target, report: impl Fn(Event) + Send + 'static) -> SessionLog {
        Self::start_with(target, QUEUE, report).0
    }

    fn start_with(target: Target, queue: usize, report: impl Fn(Event) + Send + 'static) -> (SessionLog, Option<std::thread::JoinHandle<()>>) {
        let (tx, rx) = mpsc::sync_channel(queue);
        let left = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&left);
        let thread = std::thread::Builder::new().name("session-log".into()).spawn(move || run(target, rx, seen, report));
        if let Err(e) = &thread {
            // `rx` went with the closure: writes then do nothing.
            eprintln!("SESSION_LOG: no thread for the log: {e}");
        }
        (SessionLog { tx, skipped: 0, left }, thread.ok())
    }

    /// Logs a piece of output. Never waits: what the thread has no room for
    /// is counted, and the log says how much once there's room again.
    pub fn write(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        match self.tx.try_send(Msg { skipped: self.skipped, data: data.to_vec() }) {
            Ok(()) => self.skipped = 0,
            Err(TrySendError::Full(_)) => self.skipped += data.len(),
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

impl Drop for SessionLog {
    fn drop(&mut self) {
        // Not a send: that could wait for a slow folder, in the pump. The thread
        // reads it after the last message, when the channel says it's closed.
        self.left.store(self.skipped, Ordering::SeqCst);
    }
}

/// The files the running logs write to, and whether each adds to its file. A
/// log takes another name while another log of this app writes its file,
/// unless both add to it: two terminals of one server opened in the same
/// second get one name from the default pattern, and the second would empty
/// the first one's log and write over it.
static WRITING: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

/// The file a running log writes to. Dropping it frees the name.
struct Writing(PathBuf);

impl Writing {
    /// The log's own name, or "name (2).log" and so on while another log
    /// writes that file.
    fn claim(path: &Path, append: bool) -> Writing {
        let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut chosen = path.to_path_buf();
        let mut n = 2;
        while writing.iter().any(|(p, a)| *p == chosen && !(append && *a)) {
            chosen = numbered(path, n);
            n += 1;
        }
        writing.push((chosen.clone(), append));
        Writing(chosen)
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        let mut writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        // Logs share a file only when all of them add to it, so any entry
        // for it will do.
        if let Some(i) = writing.iter().position(|(p, _)| *p == self.0) {
            writing.swap_remove(i);
        }
    }
}

/// `name.log` as `name (n).log`.
fn numbered(path: &Path, n: usize) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(ext) => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        None => format!("{stem} ({n})"),
    };
    path.with_file_name(name)
}

fn open(path: &Path, append: bool) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.create(true);
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    options.open(path)
}

fn skipped_note(bytes: usize) -> String {
    let size = if bytes >= 1 << 20 { format!("{:.1} MB", bytes as f64 / (1 << 20) as f64) } else { format!("{} KB", (bytes >> 10).max(1)) };
    format!("\n=== {size} of output not logged: the log file was too slow ===\n")
}

fn run(target: Target, rx: Receiver<Msg>, left: Arc<AtomicUsize>, report: impl Fn(Event)) {
    // Held while the log runs.
    let writing = Writing::claim(&target.path, target.append);
    let path = &writing.0;
    let shown = path.display().to_string();
    let mut file = match open(path, target.append) {
        Ok(f) => f,
        Err(e) => {
            report(Event::Failed(format!("Couldn't open the session log {shown}: {e}")));
            return;
        }
    };
    report(Event::Opened(path.clone()));
    let mut text = TextLog::default();
    let mut out: Vec<u8> = target.header.clone().into_bytes();
    loop {
        let wait = if target.mode == Mode::Text && text.has_open_line() { OPEN_LINE_WAIT } else { Duration::from_secs(3600) };
        let end = match rx.recv_timeout(wait) {
            Ok(Msg { skipped, data }) => {
                if skipped > 0 {
                    text.end_open_line(&mut out);
                    out.extend_from_slice(skipped_note(skipped).as_bytes());
                }
                match target.mode {
                    Mode::All => out.extend_from_slice(&data),
                    Mode::Text => text.feed(&data, &mut out),
                }
                false
            }
            Err(RecvTimeoutError::Timeout) => {
                text.end_open_line(&mut out);
                false
            }
            Err(RecvTimeoutError::Disconnected) => {
                text.end_open_line(&mut out);
                let skipped = left.load(Ordering::SeqCst);
                if skipped > 0 {
                    out.extend_from_slice(skipped_note(skipped).as_bytes());
                }
                true
            }
        };
        if !out.is_empty() {
            if let Err(e) = file.write_all(&out) {
                report(Event::Failed(format!("Couldn't write the session log {shown}: {e}")));
                return;
            }
            out.clear();
        }
        if end {
            return;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Ground,
    /// After an ESC.
    Esc,
    /// After an ESC and one or more intermediate bytes (`ESC ( B`).
    EscMid,
    /// Inside a CSI sequence.
    Csi,
    /// Inside a string: OSC (window title, links), DCS, SOS, PM, APC.
    Str,
    /// An ESC inside a string: `ESC \` ends it.
    StrEsc,
}

/// [`Mode::Text`]'s filter: what a terminal would print, as lines. It works on
/// a stream, so its state stays between calls.
#[derive(Default)]
struct TextLog {
    state: State,
    /// The line so far, and where the next character goes on it.
    line: Vec<char>,
    cursor: usize,
    /// The bytes of a character split across reads.
    utf8: Vec<u8>,
    /// The parameter and intermediate bytes of the CSI sequence being read,
    /// up to [`CSI_MAX`].
    csi: Vec<u8>,
    /// What the log file already holds of this line, written while it waited
    /// for its end. Those characters can't be taken back, so an edit of them
    /// is written as the line again, below the copy the file has.
    logged: Vec<char>,
}

/// A CSI sequence this long or longer is none of the ones that change the line.
const CSI_MAX: usize = 16;

impl TextLog {
    /// Whether the line holds anything the log file doesn't have yet, written
    /// or edited since the last time it was written out.
    fn has_open_line(&self) -> bool {
        self.line.len() != self.logged.len() || !self.line.starts_with(&self.logged)
    }

    fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for &b in data {
            self.byte(b, out);
        }
    }

    fn byte(&mut self, b: u8, out: &mut Vec<u8>) {
        const ESC: u8 = 0x1b;
        // CAN and SUB end any sequence.
        let cancel = b == 0x18 || b == 0x1a;
        match self.state {
            State::Ground => self.ground(b, out),
            State::Esc => {
                self.csi.clear();
                self.state = match b {
                    b'[' => State::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => State::Str,
                    0x20..=0x2f => State::EscMid,
                    ESC => State::Esc,
                    _ => State::Ground,
                }
            }
            State::EscMid => {
                if !(0x20..=0x2f).contains(&b) {
                    self.state = if b == ESC { State::Esc } else { State::Ground };
                }
            }
            State::Csi => {
                if (0x40..=0x7e).contains(&b) {
                    self.state = State::Ground;
                    self.csi(b);
                } else if cancel {
                    self.state = State::Ground;
                } else if b == ESC {
                    self.state = State::Esc;
                } else if (0x20..=0x3f).contains(&b) && self.csi.len() < CSI_MAX {
                    self.csi.push(b);
                }
            }
            State::Str => {
                if b == 0x07 || cancel {
                    self.state = State::Ground;
                } else if b == ESC {
                    self.state = State::StrEsc;
                }
            }
            // `ESC \` ends the string; any other ESC starts a new sequence.
            State::StrEsc => {
                self.state = State::Esc;
                self.byte(b, out);
            }
        }
    }

    fn ground(&mut self, b: u8, out: &mut Vec<u8>) {
        if b < 0x80 && !self.utf8.is_empty() {
            self.utf8.clear();
            self.put('\u{fffd}', out);
        }
        match b {
            0x1b => self.state = State::Esc,
            b'\n' => self.end_line(out),
            b'\r' => self.cursor = 0,
            0x08 => self.cursor = self.cursor.saturating_sub(1),
            b'\t' => self.put('\t', out),
            0x00..=0x1f | 0x7f => {}
            0x20..=0x7e => self.put(b as char, out),
            _ => self.utf8_byte(b, out),
        }
    }

    fn utf8_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        let lead = |b: u8| match b {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 0,
        };
        let continuation = (0x80..=0xbf).contains(&b);
        if self.utf8.is_empty() || !continuation {
            if !self.utf8.is_empty() {
                // A new character before the last one ended.
                self.utf8.clear();
                self.put('\u{fffd}', out);
            }
            if lead(b) == 0 {
                self.put('\u{fffd}', out);
                return;
            }
        }
        self.utf8.push(b);
        if self.utf8.len() == lead(self.utf8[0]) {
            let c = std::str::from_utf8(&self.utf8).ok().and_then(|s| s.chars().next()).unwrap_or('\u{fffd}');
            self.utf8.clear();
            self.put(c, out);
        }
    }

    /// The CSI sequences that change the line as a terminal shows it: erases
    /// (`K`, `X`), deletes (`P`), inserts (`@`) and moves on the line (`C`,
    /// `D`, `G`). A shell uses them to edit what was typed and to redraw a
    /// command recalled over a longer one. Others (colors, modes, the screen)
    /// change nothing here, nor do ones with a private marker (`?`), an
    /// intermediate byte or more than one number.
    fn csi(&mut self, fin: u8) {
        if self.csi.len() >= CSI_MAX || !self.csi.iter().all(u8::is_ascii_digit) {
            return;
        }
        // No number is 0, as is one too big to read; a count of 0 is 1.
        let n = std::str::from_utf8(&self.csi).ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(0).min(MAX_LINE);
        let count = n.max(1);
        let len = self.line.len();
        let end = (self.cursor + count).min(len);
        match fin {
            b'K' => match n {
                0 => self.line.truncate(self.cursor),
                1 => self.line[..(self.cursor + 1).min(len)].fill(' '),
                2 => self.line.fill(' '),
                _ => {}
            },
            b'X' if self.cursor < end => self.line[self.cursor..end].fill(' '),
            b'P' if self.cursor < end => {
                self.line.drain(self.cursor..end);
            }
            b'@' if self.cursor < len => {
                self.line.splice(self.cursor..self.cursor, std::iter::repeat_n(' ', count));
                // What moves past the end is lost, as at a screen's edge.
                self.line.truncate(MAX_LINE - 1);
            }
            b'C' => self.cursor = (self.cursor + count).min(MAX_LINE - 1),
            b'D' => self.cursor = self.cursor.saturating_sub(count),
            b'G' => self.cursor = (count - 1).min(MAX_LINE - 1),
            _ => {}
        }
    }

    fn put(&mut self, c: char, out: &mut Vec<u8>) {
        if self.cursor < self.line.len() {
            self.line[self.cursor] = c;
        } else {
            // After a move past the end (`CSI C`, `CSI G`): spaces up to here.
            self.line.resize(self.cursor, ' ');
            self.line.push(c);
        }
        self.cursor += 1;
        if self.line.len() >= MAX_LINE {
            // A line this long is cut here; the rest starts a new one.
            self.end_open_line(out);
            self.start_line();
        }
    }

    /// A line break: the line is written without the spaces at its end.
    fn end_line(&mut self, out: &mut Vec<u8>) {
        self.write_rest(out, true);
        out.push(b'\n');
        self.start_line();
    }

    /// Writes the line so far without ending it (a prompt waiting for input,
    /// or the log ending): what comes next goes after it. The line stays as it
    /// is, so what the file has of it can still be edited.
    fn end_open_line(&mut self, out: &mut Vec<u8>) {
        self.write_rest(out, false);
    }

    /// Writes what the file doesn't have of the line yet. An edit of what it
    /// already has can't be taken back, so the copy it has is ended with a
    /// line break and the line written again from its start.
    fn write_rest(&mut self, out: &mut Vec<u8>, ending: bool) {
        if !self.line.starts_with(&self.logged) {
            out.push(b'\n');
            self.logged.clear();
        }
        let rest: String = self.line[self.logged.len()..].iter().collect();
        let rest = if ending { rest.trim_end_matches([' ', '\t']) } else { &rest };
        out.extend_from_slice(rest.as_bytes());
        self.logged.clone_from(&self.line);
    }

    fn start_line(&mut self) {
        self.line.clear();
        self.logged.clear();
        self.cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at() -> chrono::DateTime<chrono::Local> {
        chrono::Local.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap()
    }

    fn text(chunks: &[&[u8]]) -> String {
        let mut log = TextLog::default();
        let mut out = Vec::new();
        for c in chunks {
            log.feed(c, &mut out);
        }
        log.end_open_line(&mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn file_names_take_puttys_codes() {
        let name = |p: &str| file_name(p, "web 1", "10.0.0.5", 2222, at()).display().to_string();
        assert_eq!(name(DEFAULT_FILE_NAME), "web 1 2026-03-04 050607.log");
        assert_eq!(name("&H_&P-&Y&M&D.txt"), "10.0.0.5_2222-20260304.txt");
        assert_eq!(name("a&&b &x &"), "a&b &x &");
        assert_eq!(file_name("&H-&P.log", "s", "", 0, at()).display().to_string(), "-.log");
    }

    #[test]
    fn a_code_never_makes_a_folder_and_dot_dot_is_left_out() {
        let p = file_name("&S.log", "../../evil\\x:y", "h", 22, at());
        assert_eq!(p.components().count(), 1);
        assert_eq!(p.display().to_string(), ".._.._evil_x_y.log");
        let p = file_name("../logs/./&S/&Y.log", "srv", "h", 22, at());
        assert_eq!(p, PathBuf::from("logs").join("srv").join("2026.log"));
        assert_eq!(file_name("", "s", "h", 22, at()), PathBuf::from("session.log"));
        assert_eq!(file_name("&S", "..", "h", 22, at()), PathBuf::from("session.log"));
    }

    #[test]
    fn target_reads_the_request() {
        let req = |mode: &str, folder: &str| Request { mode: mode.into(), folder: folder.into(), server_name: "db".into(), ..Default::default() };
        assert!(target(&req("off", ""), "h", 22, at()).unwrap().is_none());
        assert!(target(&req("", ""), "h", 22, at()).unwrap().is_none());
        assert!(target(&req("text", "relative/dir"), "h", 22, at()).is_err());
        let dir = std::env::temp_dir();
        let t = target(&req("all", dir.to_str().unwrap()), "h", 22, at()).unwrap().unwrap();
        assert_eq!(t.mode, Mode::All);
        assert_eq!(t.path, dir.join("db 2026-03-04 050607.log"));
        assert!(!t.append);
        assert_eq!(t.header, "=== Submarine session log: db, 2026-03-04 05:06:07 ===\n");
        // No name: the host.
        let t = target(&Request { mode: "text".into(), folder: dir.to_str().unwrap().into(), ..Default::default() }, "h1", 22, at()).unwrap().unwrap();
        assert!(t.header.contains(": h1,"));
    }

    #[test]
    fn text_leaves_out_escape_sequences() {
        assert_eq!(text(&[b"\x1b[1;31mred\x1b[0m plain\r\n"]), "red plain\n");
        // A window title (OSC, ended by BEL or ST), a charset switch, a DCS.
        assert_eq!(text(&[b"\x1b]0;user@host: ~\x07a\x1b]2;t\x1b\\b\x1b(Bc\x1bPq#0;1\x1b\\d\n"]), "abcd\n");
        // Split across reads.
        assert_eq!(text(&[b"x\x1b", b"[3", b"2m", b"y\x1b]0;ti", b"tle\x1b", b"\\z\n"]), "xyz\n");
        // Other control characters go; tabs stay.
        assert_eq!(text(&[b"a\x07\x00b\tc\x7f\n"]), "ab\tc\n");
    }

    #[test]
    fn text_writes_what_was_typed_over_once() {
        // A progress line redrawn after a carriage return.
        assert_eq!(text(&[b"10%\r50%\r100%\r\n"]), "100%\n");
        // A typed character rubbed out: backspace, space, backspace.
        assert_eq!(text(&[b"$ lsx\x08 \x08\r\n"]), "$ ls\n");
        assert_eq!(text(&[b"abc\rX\n"]), "Xbc\n");
    }

    #[test]
    fn a_line_the_file_already_has_is_written_again_once_it_changes() {
        // The wait writes a line that hasn't ended (a prompt, a command half
        // typed). Those characters are in the file; a later edit of them can't
        // take them back, so the line comes again below the copy it has.
        let mut log = TextLog::default();
        let mut out = Vec::new();
        log.feed(b"$ sl", &mut out);
        assert!(log.has_open_line());
        log.end_open_line(&mut out);
        assert!(!log.has_open_line(), "nothing to write while the line is unchanged");
        log.feed(b"\x08\x08ls", &mut out);
        assert!(log.has_open_line());
        log.feed(b"\r\n", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "$ sl\n$ ls\n");
        // A progress line redrawn after the wait wrote it.
        let mut log = TextLog::default();
        let mut out = Vec::new();
        log.feed(b"10%\r", &mut out);
        log.end_open_line(&mut out);
        log.feed(b"100%\r\n", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "10%\n100%\n");
    }

    #[test]
    fn a_note_in_between_leaves_what_the_file_has_of_the_line_alone() {
        // A note about output that wasn't logged takes the end of the file.
        // The line it interrupted is in there once, as far as it got; the rest
        // of it follows below the note, rather than being written again.
        let mut log = TextLog::default();
        let mut out = Vec::new();
        log.feed(b"$ ls", &mut out);
        log.end_open_line(&mut out);
        out.extend_from_slice(b"\n=== note ===\n");
        log.feed(b" -la\n", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "$ ls\n=== note ===\n -la\n");
    }

    #[test]
    fn a_line_the_file_has_is_only_added_to_while_it_grows() {
        let mut log = TextLog::default();
        let mut out = Vec::new();
        for chunk in [&b"$ "[..], b"ls", b" -la"] {
            log.feed(chunk, &mut out);
            log.end_open_line(&mut out);
        }
        log.feed(b"\r\n", &mut out);
        // The spaces at the end of a line go, those inside it stay.
        log.feed(b"one two  \n", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "$ ls -la\none two\n");
    }

    #[test]
    fn text_follows_erases_and_moves_on_the_line() {
        // A command recalled over a longer one: the rest is erased.
        assert_eq!(text(&[b"$ ls -la\r$ pwd\x1b[K\r\n"]), "$ pwd\n");
        assert_eq!(text(&[b"$ lsx\x08\x1b[K\r\n"]), "$ ls\n");
        // Erased up to the cursor, all of it, some characters.
        assert_eq!(text(&[b"abcdef\x08\x08\x1b[1K\n"]), "     f\n");
        assert_eq!(text(&[b"abc\x1b[2K\rxy\n"]), "xy\n");
        assert_eq!(text(&[b"abcdef\r\x1b[2X\n"]), "  cdef\n");
        // A character deleted, one put in, mid-line.
        assert_eq!(text(&[b"$ lxs\x08\x08\x1b[P\r\n"]), "$ ls\n");
        assert_eq!(text(&[b"$ ls\x08\x1b[@a\r\n"]), "$ las\n");
        // Moves on the line, past its end too.
        assert_eq!(text(&[b"a\x1b[3Cb\n"]), "a   b\n");
        assert_eq!(text(&[b"abc\x1b[2Dx\n"]), "axc\n");
        assert_eq!(text(&[b"abc\x1b[Gx\x1b[5Gy\n"]), "xbc y\n");
        // Split across reads.
        assert_eq!(text(&[b"$ ls -la\r$ pwd\x1b", b"[", b"K\n"]), "$ pwd\n");
        // Colors, private modes and the like change nothing.
        assert_eq!(text(&[b"ab\x1b[?1Kc\x1b[1;31mK\x1b[2 q\n"]), "abcK\n");
    }

    #[test]
    fn huge_counts_stay_within_a_line() {
        let mut log = TextLog::default();
        let mut out = Vec::new();
        log.feed(b"ab\r", &mut out);
        for _ in 0..100 {
            log.feed(b"\x1b[16384@\x1b[99999C", &mut out);
        }
        assert!(log.line.len() < MAX_LINE && log.cursor < MAX_LINE);
        // Too long to be one of the sequences: left out.
        log.feed(b"\r\x1b[99999999999999999999Cz", &mut out);
        assert_eq!(log.line[0], 'z');
    }

    #[test]
    fn text_keeps_utf8_split_across_reads() {
        let s = "héllo → 日本\n".as_bytes();
        assert_eq!(text(&[&s[..2], &s[2..9], &s[9..]]), "héllo → 日本\n");
        assert_eq!(text(&[b"a\xffb\xe2\x86c\n"]), "a\u{fffd}b\u{fffd}c\n");
    }

    #[test]
    fn a_long_line_is_written_in_parts() {
        let long = vec![b'x'; MAX_LINE + 10];
        let mut log = TextLog::default();
        let mut out = Vec::new();
        log.feed(&long, &mut out);
        assert_eq!(out.len(), MAX_LINE);
        assert_eq!(log.line.len(), 10);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sub-session-log-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn run_log(target: Target, chunks: &[&[u8]]) -> Vec<Event> {
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&events);
        let (mut log, thread) = SessionLog::start_with(target, QUEUE, move |e| seen.lock().unwrap().push(e));
        for c in chunks {
            log.write(c);
        }
        drop(log);
        thread.unwrap().join().unwrap();
        let out = std::mem::take(&mut *events.lock().unwrap());
        out
    }

    #[test]
    fn the_log_thread_writes_appends_and_overwrites() {
        let dir = temp_dir("write");
        let path = dir.join("sub").join("s.log");
        let t = |mode, append| Target { mode, path: path.clone(), append, header: "=== h ===\n".into() };
        let events = run_log(t(Mode::All, false), &[b"\x1b[31mone\r\n", b"two"]);
        assert_eq!(events, vec![Event::Opened(path.clone())]);
        assert_eq!(fs::read(&path).unwrap(), b"=== h ===\n\x1b[31mone\r\ntwo");
        run_log(t(Mode::Text, true), &[b"\x1b[31mthree\r\n", b"$ "]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "=== h ===\n\x1b[31mone\r\ntwo=== h ===\nthree\n$ ");
        run_log(t(Mode::Text, false), &[b"four\n"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "=== h ===\nfour\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_started_again_takes_another_name_while_one_writes_it() {
        let dir = temp_dir("taken");
        let path = dir.join("s.log");
        let a = Writing::claim(&path, false);
        let b = Writing::claim(&path, false);
        assert_eq!(a.0, path);
        assert_eq!(b.0, dir.join("s (2).log"));
        // Adding to a file another log starts again: another name too.
        let c = Writing::claim(&path, true);
        assert_eq!(c.0, dir.join("s (3).log"));
        drop(a);
        // Logs that add to one file share it.
        let d = Writing::claim(&path, true);
        let e = Writing::claim(&path, true);
        assert_eq!((d.0.clone(), e.0.clone()), (path.clone(), path.clone()));
        assert_eq!(Writing::claim(&path, false).0, dir.join("s (4).log"));
        drop((b, c, d, e));
        // Once none writes it, a log starts the file again under its own name.
        assert_eq!(Writing::claim(&path, false).0, path);
        assert_eq!(numbered(Path::new("logs/session"), 2), Path::new("logs/session (2)"));
    }

    #[test]
    fn two_logs_of_one_name_at_once_keep_their_own_files() {
        let dir = temp_dir("twice");
        let path = dir.join("s.log");
        let t = || Target { mode: Mode::Text, path: path.clone(), append: false, header: String::new() };
        let (tx, rx) = mpsc::channel();
        let tx2 = tx.clone();
        let (mut one, first) = SessionLog::start_with(t(), QUEUE, move |e| tx.send(e).unwrap());
        // The first has its file before the second starts.
        let opened_first = rx.recv().unwrap();
        let (mut two, second) = SessionLog::start_with(t(), QUEUE, move |e| tx2.send(e).unwrap());
        let opened_second = rx.recv().unwrap();
        assert_eq!(opened_first, Event::Opened(path.clone()));
        assert_eq!(opened_second, Event::Opened(dir.join("s (2).log")));
        one.write(b"one\n");
        two.write(b"two\n");
        drop((one, two));
        first.unwrap().join().unwrap();
        second.unwrap().join().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(dir.join("s (2).log")).unwrap(), "two\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_that_cant_open_says_so_and_takes_writes_quietly() {
        let dir = temp_dir("fail");
        fs::create_dir_all(&dir).unwrap();
        // A file where the log's folder would be.
        let blocker = dir.join("taken");
        fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("s.log");
        let events = run_log(Target { mode: Mode::Text, path, append: false, header: String::new() }, &[b"lost\n"]);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::Failed(m) if m.starts_with("Couldn't open the session log")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Fills a one-place queue until the piece written last doesn't fit, and
    /// says how much was given to it. Not a fixed number of pieces: the thread
    /// kept up with all of them at times, or took the last one.
    fn write_too_much(log: &mut SessionLog) -> usize {
        let piece = vec![b'a'; 2048];
        let mut given = 0;
        while given < 2000 * piece.len() || log.skipped == 0 {
            log.write(&piece);
            given += piece.len();
            assert!(given < 1 << 30, "the thread took everything, or is gone");
        }
        given
    }

    #[test]
    fn what_doesnt_fit_the_queue_is_counted_in_the_log() {
        let dir = temp_dir("skip");
        let path = dir.join("s.log");
        let target = Target { mode: Mode::Text, path: path.clone(), append: false, header: String::new() };
        let (mut log, thread) = SessionLog::start_with(target, 1, |_| {});
        let given = write_too_much(&mut log);
        // Once the thread has caught up, the next piece goes in after the note.
        std::thread::sleep(Duration::from_millis(300));
        log.write(b"\nend\n");
        drop(log);
        thread.unwrap().join().unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.ends_with("of output not logged: the log file was too slow ===\n\nend\n"), "{}", &written[written.len().saturating_sub(200)..]);
        assert!(written.len() < given);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_was_skipped_last_is_counted_when_the_session_ends() {
        let dir = temp_dir("skiplast");
        let path = dir.join("s.log");
        let target = Target { mode: Mode::All, path: path.clone(), append: false, header: String::new() };
        let (mut log, thread) = SessionLog::start_with(target, 1, |_| {});
        write_too_much(&mut log);
        drop(log);
        thread.unwrap().join().unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.ends_with("of output not logged: the log file was too slow ===\n"), "{}", &written[written.len().saturating_sub(200)..]);
        let _ = fs::remove_dir_all(&dir);
    }
}

//! `submarine --connect "my server"` (#513): opens a saved server from a
//! terminal, a shortcut or a script. A copy of Submarine that runs already
//! opens it and this one ends; else this one starts and opens it.
//!
//! Only the name goes from one to the other, over a pipe or socket that only
//! this user can open (gateway/ipc.rs). It gets past nothing: it waits until a
//! profile is open and the lock screen is gone, and then the page opens the
//! server as a click on it does, with the same questions.

// A phone has no command line; there only `take_open_requests` is asked.
#![cfg_attr(mobile, allow(dead_code))]

use crate::gateway::ipc;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const ARGUMENT: &str = "--connect";
/// Tells the page that a name waits (`take_open_requests`).
const EVENT: &str = "open-request";
/// The longest name taken, in bytes, and the longest line it can come in.
const MAX_NAME: usize = 1024;
const MAX_LINE: u64 = 8 * 1024;
/// How long either side waits for the other.
const PATIENCE: Duration = Duration::from_secs(5);
/// How often a copy that isn't the one listening tries to be.
const RETRY: Duration = Duration::from_secs(10);
/// The most names that wait, and for how long: a server doesn't open hours
/// later, when the profile is unlocked for something else.
const MOST: usize = 16;
const KEPT: Duration = Duration::from_secs(10 * 60);
const TAKEN: &[u8] = b"ok\n";

/// The names that wait for the page, oldest first.
#[derive(Default)]
struct Waiting(Vec<(String, Instant)>);

impl Waiting {
    fn keep(&mut self, name: String, now: Instant) {
        // Asked for twice while it waits: opened once.
        self.0.retain(|(n, _)| *n != name);
        self.0.push((name, now));
        let over = self.0.len().saturating_sub(MOST);
        self.0.drain(..over);
    }

    fn take(&mut self, now: Instant) -> Vec<String> {
        std::mem::take(&mut self.0).into_iter().filter(|(_, at)| now.saturating_duration_since(*at) < KEPT).map(|(name, _)| name).collect()
    }
}

static WAITING: StdMutex<Waiting> = StdMutex::new(Waiting(Vec::new()));

fn keep(name: String) {
    if let Ok(mut w) = WAITING.lock() {
        w.keep(name, Instant::now());
    }
}

/// A name a server can have: something in it, on one line, not endless.
fn usable(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)).then(|| name.to_string())
}

/// The name asked for: `--connect name` or `--connect=name`.
fn asked(args: impl IntoIterator<Item = OsString>) -> Option<String> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg.to_string_lossy();
        if arg == ARGUMENT {
            return usable(&args.next()?.to_string_lossy());
        }
        if let Some(name) = arg.strip_prefix(ARGUMENT).and_then(|rest| rest.strip_prefix('=')) {
            return usable(name);
        }
    }
    None
}

/// Whether a copy that runs already took the server this one was started
/// for: then this one has nothing left to do. If none did, the name waits
/// here for this copy's own page.
pub fn handed_over() -> bool {
    let Some(name) = asked(std::env::args_os().skip(1)) else { return false };
    let told = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .is_ok_and(|runtime| runtime.block_on(async { tokio::time::timeout(PATIENCE, tell(&name)).await.unwrap_or(false) }));
    if !told {
        keep(name);
    }
    told
}

async fn tell(name: &str) -> bool {
    let Ok(endpoint) = ipc::open_endpoint() else { return false };
    let Ok(stream) = ipc::connect(&endpoint).await else { return false };
    // Windows lets only the program in use bring a window forward. That is
    // this one, just started: it passes the right on.
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
        // Safety: takes a number and touches no memory of ours.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
    say(stream, name).await
}

/// This side of the talk: the name, then whether it was taken.
async fn say<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, name: &str) -> bool {
    let line = format!("{}\n", json!({ "connect": name }));
    if stream.write_all(line.as_bytes()).await.is_err() || stream.flush().await.is_err() {
        return false;
    }
    let mut answer = Vec::new();
    BufReader::new(stream.take(MAX_LINE)).read_until(b'\n', &mut answer).await.is_ok() && answer == TAKEN
}

/// The running copy's side: the name in the first line, if it is one.
async fn hear<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut line = Vec::new();
    BufReader::new(stream.take(MAX_LINE)).read_until(b'\n', &mut line).await.ok()?;
    let asked: Value = serde_json::from_slice(line.strip_suffix(b"\n")?).ok()?;
    usable(asked.get("connect")?.as_str()?)
}

/// Says it was taken, and waits for the other side to have read that: closing
/// first could take the answer away from it.
async fn answer<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) {
    if stream.write_all(TAKEN).await.is_ok() && stream.flush().await.is_ok() {
        let _ = stream.read(&mut [0u8; 1]).await;
    }
}

/// Listens for copies started with a server's name, for as long as the app
/// runs. One copy listens; another tries again until that one has closed.
pub fn listen(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(endpoint) = ipc::open_endpoint() else { return };
        let mut listener = loop {
            match ipc::Listener::open(&endpoint) {
                Ok(listener) => break listener,
                Err(_) => tokio::time::sleep(RETRY).await,
            }
        };
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                tokio::time::sleep(RETRY).await;
                continue;
            };
            // One at a time: each is over in a moment, or cut off.
            let Ok(Some(name)) = tokio::time::timeout(PATIENCE, hear(&mut stream)).await else { continue };
            keep(name);
            let _ = tokio::time::timeout(PATIENCE, answer(&mut stream)).await;
            let _ = crate::detach::detach_focus(app.clone(), crate::detach::MAIN.into()).await;
            let _ = app.emit_to(crate::detach::MAIN, EVENT, ());
        }
    });
}

/// The names of the servers to open, each given out once. Asked by the page
/// when a profile is open and the lock screen isn't up.
#[tauri::command]
pub fn take_open_requests() -> Vec<String> {
    WAITING.lock().map(|mut w| w.take(Instant::now())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(args: &[&str]) -> Option<String> {
        asked(args.iter().map(OsString::from))
    }

    #[test]
    fn the_name_is_read_from_the_arguments() {
        assert_eq!(from(&["--connect", "my server"]).as_deref(), Some("my server"));
        assert_eq!(from(&["--connect=my server"]).as_deref(), Some("my server"));
        assert_eq!(from(&["--other", "x", "--connect", " Büro "]).as_deref(), Some("Büro"));
        assert_eq!(from(&["--connect", "--odd-name"]).as_deref(), Some("--odd-name"));
        // Without a name, or with something that is none, the app just starts.
        let long = "x".repeat(MAX_NAME + 1);
        for args in [&[][..], &["mcp"], &["my server"], &["--connect"], &["--connect", "  "], &["--connect="], &["--connected", "a"], &["--connect", "a\nb"], &["--connect", &long]] {
            assert_eq!(from(args), None, "{args:?}");
        }
    }

    #[test]
    fn names_wait_in_order_once_each_and_not_for_ever() {
        let start = Instant::now();
        let mut w = Waiting::default();
        for name in ["a", "b", "a"] {
            w.keep(name.into(), start);
        }
        assert_eq!(w.take(start), ["b", "a"]);
        assert!(w.take(start).is_empty());

        w.keep("old".into(), start);
        w.keep("new".into(), start + KEPT);
        assert_eq!(w.take(start + KEPT), ["new"]);

        for n in 0..MOST + 3 {
            w.keep(n.to_string(), start);
        }
        let kept = w.take(start);
        assert_eq!((kept.len(), kept[0].as_str()), (MOST, "3"));
    }

    #[tokio::test]
    async fn one_copy_tells_the_other() {
        let (here, mut there) = tokio::io::duplex(256);
        let telling = tokio::spawn(async move { say(here, "Büro \"2\"").await });
        assert_eq!(hear(&mut there).await.as_deref(), Some("Büro \"2\""));
        answer(&mut there).await;
        assert!(telling.await.unwrap());
    }

    #[tokio::test]
    async fn an_answer_that_isnt_one_counts_as_none() {
        for wrong in [&b""[..], b"ok", b"no\n"] {
            let (here, mut there) = tokio::io::duplex(256);
            let telling = tokio::spawn(async move { say(here, "a").await });
            assert!(hear(&mut there).await.is_some());
            there.write_all(wrong).await.unwrap();
            drop(there);
            assert!(!telling.await.unwrap(), "{wrong:?}");
        }
    }

    #[tokio::test]
    async fn what_isnt_a_name_isnt_taken() {
        let long = format!("{{\"connect\":\"{}\"}}\n", "x".repeat(MAX_LINE as usize));
        for line in ["", "\n", "hello\n", "{}\n", "{\"connect\":1}\n", "{\"connect\":\" \"}\n", "{\"connect\":\"a\\nb\"}\n", "{\"connect\":\"cut off", long.as_str()] {
            let mut from = std::io::Cursor::new(line.as_bytes().to_vec());
            assert_eq!(hear(&mut from).await, None, "{}", &line[..line.len().min(40)]);
        }
    }

    /// Over the system's own pipe or socket, under a name of the test's.
    #[tokio::test]
    async fn a_name_crosses_the_pipe() {
        let endpoint = ipc::test_endpoint("open-request");
        assert!(ipc::connect(&endpoint).await.is_err());
        let mut listener = ipc::Listener::open(&endpoint).unwrap();
        let running = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let name = hear(&mut stream).await;
            answer(&mut stream).await;
            name
        });
        let stream = ipc::connect(&endpoint).await.unwrap();
        assert!(say(stream, "web 1").await);
        assert_eq!(running.await.unwrap().as_deref(), Some("web 1"));
    }
}

//! One step's tool calls: each goes through the gate, waits
//! for the user when the gate asks, runs, and is answered, in order. Every
//! call gets a result, one that was skipped, denied or stopped too: every API
//! needs an answer to each call before the next request.

use super::ask;
use super::canon::Block;
use super::exec::{self, Facts, Stream};
use super::files::{self, Fs, Stamp};
use super::gate::{self, Call, Ctx, Decision, How, Level};
use super::tools::{self, Tool};
use super::workspace::{self, WsTool};
use super::{shape, shared, with_store_at, AiEvent};
use crate::ssh_manager::{LastHeard, SshState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;

/// What a card and the chat keep of a result: 64 KiB of each.
const KEEP: usize = 64 * 1024;

/// The stamp of a file the chat hasn't read as it is now: no file matches
/// it, so a change there reads the file first.
pub const UNREAD: Stamp = Stamp { size: i64::MAX as u64, mtime: None, sha256: None };

/// A write or edit, shown as a diff before it is approved.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Preview {
    /// `None` for a new file.
    pub old: Option<String>,
    pub new: String,
}

/// One call as the chat shows it, live and after a reload.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CallRecord {
    /// This card's own id: the chat keys its cards by it, and the user's
    /// answer reaches the call that waits by it. The server's id where that
    /// one is free, one of ours where it isn't.
    pub id: String,
    /// The id the server gave the call, where the card's had to differ: the
    /// result goes back under the server's own, which is what it matches on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<String>,
    pub tool: String,
    pub input: Value,
    /// The path the call acted on, resolved on the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The command that ran, when the user changed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// How it was let through: read_only, approved, edited, always, auto, full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how: Option<String>,
    /// done, failed, denied, refused, skipped, stopped, interrupted.
    pub state: String,
    pub summary: String,
    /// What the model got.
    pub result: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub out: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub err: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub red: Option<String>,
    /// The level the call was decided at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// In a chat with several servers: the server the call was for (its
    /// uuid), when it named one of the chat's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

/// The user's answer to a card.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Answer {
    Allow {
        #[serde(default)]
        always: bool,
    },
    Deny {
        #[serde(default)]
        note: Option<String>,
    },
    Edit {
        command: String,
    },
    /// The answer to a question card (`ask_user`), in the user's own words.
    Reply {
        text: String,
    },
}

/// The server side of a run: the session it may act through, and what the
/// gate needs to know.
pub struct Server {
    pub uuid: String,
    pub session_id: Option<String>,
    pub chat_id: i64,
    pub generation: u64,
    pub facts: Option<Facts>,
    conn: Option<Conn>,
    /// An FTP tab instead (no `conn` then): files only.
    ftp: Option<FtpReach>,
    fs: Option<Fs>,
    /// `Line::gone`, for the whole run.
    gone: Arc<AtomicBool>,
    stamps: HashMap<String, Stamp>,
    written: Vec<String>,
    /// In a chat with several servers: this server is one of them. Its facts
    /// are kept with it, and the files the chat read or wrote on it are kept
    /// under its uuid (`scoped`).
    member: bool,
}

#[derive(Clone)]
pub struct Conn {
    key: String,
    pub handle: crate::SessionHandleArc,
    /// When its server was last heard from, on any channel.
    heard: LastHeard,
    /// `session_generation` of the connection and of the session, when the
    /// run took the connection.
    generations: (u64, u64),
}

/// The session's connection for the assistant: the tab's dedicated SFTP
/// connection when it has one (its own budget of channels), else the main
/// one. Never `::fwd`, never a terminal's own login.
pub async fn connection(app: &tauri::AppHandle, session_id: &str) -> Option<Conn> {
    let ssh = app.state::<SshState>();
    let (key, handle) = {
        let conns = ssh.connections.lock().await;
        let dedicated = format!("{session_id}::sftp");
        match conns.get(&dedicated) {
            Some(h) => (dedicated, h.clone()),
            None => (session_id.to_string(), conns.get(session_id)?.clone()),
        }
    };
    let heard = ssh.heard.lock().await.get(&key).cloned().unwrap_or_default();
    let g = ssh.session_generation.lock().await;
    let generations = (g.get(&key).copied().unwrap_or(0), g.get(session_id).copied().unwrap_or(0));
    Some(Conn { key, handle, heard, generations })
}

impl Conn {
    /// The connection is still the one that was taken for `session_id`: the
    /// session wasn't closed, or connected anew, since.
    pub fn alive(&self, app: &tauri::AppHandle, session_id: &str) -> bool {
        let ssh = app.state::<SshState>();
        // Never wait on these locks here: a busy lock means nothing changed
        // that this batch must know about; the next one asks again.
        let same = match ssh.session_generation.try_lock() {
            Ok(g) => g.get(&self.key).copied().unwrap_or(0) == self.generations.0 && g.get(session_id).copied().unwrap_or(0) == self.generations.1,
            Err(_) => true,
        };
        let there = match ssh.connections.try_lock() {
            Ok(m) => m.contains_key(&self.key),
            Err(_) => true,
        };
        same && there
    }
}

impl Conn {
    /// The first look at the server, for a new chat. `None`: it gave none (no
    /// channel, the connection lost); the first tool call looks again.
    pub async fn probe(&self, app: &tauri::AppHandle, session_id: &str) -> Option<Facts> {
        let (_keep, never) = tokio::sync::watch::channel(false);
        let line = Line { app: app.clone(), session_id: session_id.to_string(), through: Through::Ssh(self.clone()), gone: Arc::default() };
        line.or_lost(exec::probe(&self.handle, never)).await.ok()
    }
}

/// A session's SSH connection, as a command that runs on it sees it.
pub struct OnConn<'a> {
    pub app: &'a tauri::AppHandle,
    pub session_id: &'a str,
    pub conn: &'a Conn,
}

impl exec::Link for OnConn<'_> {
    fn alive(&self) -> bool {
        self.conn.alive(self.app, self.session_id)
    }

    fn heard_since(&self, t: u64) -> bool {
        self.conn.heard.heard_since(t)
    }
}

/// An FTP tab's file access for the assistant (ftp_sftp.rs), shared with the
/// tab: the file tools work through it, and nothing runs commands.
#[derive(Clone)]
pub struct FtpReach {
    sftp: std::sync::Arc<russh_sftp::client::SftpSession>,
    /// The tab's connect that made it (`ftp_sftp::Live::generation`).
    generation: u64,
    pub user: String,
    pub home: String,
}

/// The FTP tab's file access, when `session_id` is an FTP tab that is connected.
pub async fn ftp_reach(app: &tauri::AppHandle, session_id: &str) -> Option<FtpReach> {
    let ssh = app.state::<SshState>();
    let map = ssh.ftp_sessions.lock().await;
    let live = map.get(session_id)?;
    Some(FtpReach {
        sftp: std::sync::Arc::clone(&live.sftp),
        generation: live.generation,
        user: live.info.user.clone(),
        home: live.info.home.clone(),
    })
}

impl FtpReach {
    /// Still the tab's connection: not closed or connected anew since.
    pub fn alive(&self, app: &tauri::AppHandle, session_id: &str) -> bool {
        let ssh = app.state::<SshState>();
        // As for SSH: a busy lock means nothing changed that this must know.
        let same = match ssh.ftp_sessions.try_lock() {
            Ok(m) => m.get(session_id).is_some_and(|l| l.generation == self.generation),
            Err(_) => true,
        };
        same
    }

    pub fn fs(&self) -> Fs {
        Fs::shared(std::sync::Arc::clone(&self.sftp))
    }

    pub fn facts(&self) -> Facts {
        super::exec::ftp_facts(&self.user, &self.home)
    }
}

/// What a call reaches its server through.
#[derive(Clone)]
pub enum Through {
    Ssh(Conn),
    Ftp(FtpReach),
    /// Nothing is connected: the call finds that out by itself.
    Nothing,
}

/// The connection a file call waits on. SFTP gives each request four minutes,
/// and a call makes several: on a connection that is gone, or a server that
/// stopped answering, the answer of the assistant hung that long.
#[derive(Clone)]
pub struct Line {
    pub app: tauri::AppHandle,
    pub session_id: String,
    pub through: Through,
    /// A call was given up on here: the next one asks first (`there`).
    pub gone: Arc<AtomicBool>,
}

impl Line {
    fn alive(&self) -> bool {
        match &self.through {
            Through::Ssh(c) => c.alive(&self.app, &self.session_id),
            Through::Ftp(f) => f.alive(&self.app, &self.session_id),
            Through::Nothing => true,
        }
    }

    /// Ends when the connection is lost.
    async fn lost(&self) {
        match &self.through {
            Through::Ssh(conn) => exec::lost(&conn.handle, &OnConn { app: &self.app, session_id: &self.session_id, conn }).await,
            // The tab's own FTP client has short limits; what it can't tell
            // is that the tab was closed or connected anew.
            Through::Ftp(_) => {
                while self.alive() {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            Through::Nothing => std::future::pending().await,
        }
        self.gone.store(true, Ordering::SeqCst);
    }

    /// What `f` gives, or `exec::LOST` when the connection is lost first.
    pub async fn or_lost<T>(&self, f: impl Future<Output = Result<T, String>>) -> Result<T, String> {
        first(f, self.lost()).await
    }

    /// Before a call: the connection is still the one the run started on, and
    /// when an earlier call was given up on, the server answers again. Without
    /// this the model's next try would wait as long as the last.
    async fn there(&self) -> Result<(), String> {
        if !self.alive() {
            return Err(exec::LOST.into());
        }
        if self.gone.load(Ordering::SeqCst) {
            if let Through::Ssh(c) = &self.through {
                if !exec::answers(&c.handle, Duration::from_secs(5)).await {
                    return Err(exec::LOST.into());
                }
            }
            self.gone.store(false, Ordering::SeqCst);
        }
        Ok(())
    }
}

async fn first<T>(f: impl Future<Output = Result<T, String>>, lost: impl Future<Output = ()>) -> Result<T, String> {
    tokio::select! {
        biased;
        v = f => v,
        _ = lost => Err(exec::LOST.into()),
    }
}

/// What a refused command says on an FTP server.
pub const NO_COMMANDS: &str = "This is an FTP server: it runs no commands. Only the file tools work here.";

/// A file's key in the chat's file states: its path, or in a chat with several
/// servers the server's uuid and a line break before it. A path never holds a
/// line break (`tools::check_path`), so no path passes for another server's.
pub fn scoped(member_of: Option<&str>, path: &str) -> String {
    match member_of {
        Some(uuid) => format!("{uuid}\n{path}"),
        None => path.to_string(),
    }
}

impl Server {
    pub async fn new(app: &tauri::AppHandle, uuid: String, session_id: Option<String>, chat_id: i64, generation: u64, facts: Option<Facts>) -> Result<Server, String> {
        Self::open(app, uuid, session_id, chat_id, generation, facts, false).await
    }

    /// One server of a chat with several.
    pub async fn member(app: &tauri::AppHandle, uuid: String, session_id: Option<String>, chat_id: i64, generation: u64, facts: Option<Facts>) -> Result<Server, String> {
        Self::open(app, uuid, session_id, chat_id, generation, facts, true).await
    }

    async fn open(app: &tauri::AppHandle, uuid: String, session_id: Option<String>, chat_id: i64, generation: u64, facts: Option<Facts>, member: bool) -> Result<Server, String> {
        let (all, written_all) = with_store_at(generation, move |s| s.file_states(chat_id)).await?;
        // A member's own files only, under their plain paths.
        let (stamps, written) = if member {
            let prefix = scoped(Some(&uuid), "");
            let stamps = all.into_iter().filter_map(|(k, v)| k.strip_prefix(&prefix).map(|p| (p.to_string(), v))).collect();
            let written = written_all.iter().filter_map(|k| k.strip_prefix(&prefix).map(str::to_string)).collect();
            (stamps, written)
        } else {
            // The workspace's files are kept apart (`Workspace`).
            let ws = |k: &String| k.starts_with(workspace::KEY_PREFIX);
            (all.into_iter().filter(|(k, _)| !ws(k)).collect(), written_all.into_iter().filter(|k| !ws(k)).collect())
        };
        let conn = match &session_id {
            Some(sid) => connection(app, sid).await,
            None => None,
        };
        let ftp = match (&conn, &session_id) {
            (None, Some(sid)) => ftp_reach(app, sid).await,
            _ => None,
        };
        Ok(Server { uuid, session_id, chat_id, generation, facts, conn, ftp, fs: None, gone: Arc::default(), stamps, written, member })
    }

    /// The key a file of this server has in the chat's file states.
    fn key(&self, path: &str) -> String {
        scoped(self.member.then_some(self.uuid.as_str()), path)
    }

    fn line(&self, app: &tauri::AppHandle) -> Line {
        let through = match (&self.conn, &self.ftp) {
            (Some(c), _) => Through::Ssh(c.clone()),
            (None, Some(f)) => Through::Ftp(f.clone()),
            (None, None) => Through::Nothing,
        };
        Line { app: app.clone(), session_id: self.session_id.clone().unwrap_or_default(), through, gone: self.gone.clone() }
    }

    /// Before a call (`Line::there`). What an earlier one left unanswered on
    /// the file session isn't waited for again.
    async fn there(&mut self, line: &Line, stop: &tokio::sync::watch::Receiver<bool>) -> Result<(), String> {
        if self.gone.load(Ordering::SeqCst) {
            self.fs = None;
        }
        or_stop(stop, line.there()).await.unwrap_or_else(|| Err(STOPPED.into()))
    }

    pub fn connected(&self) -> bool {
        self.conn.is_some() || self.ftp.is_some()
    }

    /// The chat's server is an FTP tab: files only.
    pub fn is_ftp(&self) -> bool {
        self.ftp.is_some()
    }

    async fn facts(&mut self, line: &Line, stop: &tokio::sync::watch::Receiver<bool>) -> Result<Facts, String> {
        if let Some(f) = &self.facts {
            return Ok(f.clone());
        }
        if let Some(f) = &self.ftp {
            let facts = f.facts();
            self.facts = Some(facts.clone());
            return Ok(facts);
        }
        let c = self.conn.as_ref().ok_or(gate::NOT_CONNECTED)?;
        let f = line.or_lost(exec::probe(&c.handle, stop.clone())).await?;
        // A probe Stop cut short found nothing to keep (it would read as a
        // server without a POSIX shell).
        if *stop.borrow() {
            return Err(STOPPED.into());
        }
        let (chat_id, fj) = (self.chat_id, serde_json::to_string(&f).unwrap_or_default());
        if self.member {
            let uuid = self.uuid.clone();
            let _ = with_store_at(self.generation, move |s| s.set_member_facts(chat_id, &uuid, &fj)).await;
        } else {
            let _ = with_store_at(self.generation, move |s| s.set_chat_facts(chat_id, &fj)).await;
        }
        self.facts = Some(f.clone());
        Ok(f)
    }

    async fn fs(&mut self) -> Result<&Fs, String> {
        // A session whose server side hangs on an open (a pipe, a device)
        // answers nothing more: the next call gets a new one.
        if self.fs.as_ref().is_some_and(Fs::stuck) {
            self.fs = None;
        }
        if self.fs.is_none() {
            if let Some(f) = &self.ftp {
                self.fs = Some(f.fs());
            } else {
                let c = self.conn.as_ref().ok_or(gate::NOT_CONNECTED)?;
                self.fs = Some(Fs::open(&c.handle).await?);
            }
        }
        self.fs.as_ref().ok_or_else(|| gate::NOT_CONNECTED.to_string())
    }

    /// The home folder for paths: the probe's, else SFTP's starting folder.
    async fn home(&mut self, line: &Line, stop: &tokio::sync::watch::Receiver<bool>) -> Result<String, String> {
        let f = self.facts(line, stop).await?;
        if !f.home.is_empty() {
            return Ok(f.home);
        }
        or_stop(stop, line.or_lost(async { self.fs().await?.home().await })).await.unwrap_or_else(|| Err(STOPPED.into()))
    }
}

/// Everything one step needs.
pub struct Step<'a> {
    pub app: &'a tauri::AppHandle,
    pub run_id: u64,
    pub stop: tokio::sync::watch::Receiver<bool>,
    pub emit: &'a (dyn Fn(AiEvent) + Send + Sync),
}

fn record(id: &str, tool: &str, input: &Value) -> CallRecord {
    CallRecord { id: id.into(), tool: tool.into(), input: input.clone(), state: "pending".into(), ..Default::default() }
}

/// A call that won't run, answered with why.
pub fn unanswered(id: &str, tool: &str, input: &Value, why: &str) -> CallRecord {
    unrun(record(id, tool, input), "refused", why)
}

/// Answers a call without running it.
fn unrun(mut r: CallRecord, state: &str, why: &str) -> CallRecord {
    r.state = state.into();
    r.summary = why.into();
    r.result = why.into();
    r
}

fn how_name(how: How) -> &'static str {
    match how {
        How::ReadOnly => "read_only",
        How::Always => "always",
        How::Auto => "auto",
        How::Full => "full",
    }
}

/// What `f` gives, or `None` when the user stops the run first: a file call
/// waits on the server, which may take minutes to answer. Stop wins when
/// both are there.
async fn or_stop<T>(stop: &tokio::sync::watch::Receiver<bool>, f: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        _ = exec::stopped(stop) => None,
        v = f => Some(v),
    }
}

/// Waits for the user's answer to a card, or for Stop.
async fn wait_answer(run_id: u64, call_id: &str, stop: &tokio::sync::watch::Receiver<bool>) -> Option<Answer> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if let Ok(mut w) = shared().waiters.lock() {
        w.insert((run_id, call_id.to_string()), tx);
    }
    let answer = or_stop(stop, rx).await.and_then(Result::ok);
    if let Ok(mut w) = shared().waiters.lock() {
        w.remove(&(run_id, call_id.to_string()));
    }
    answer
}

pub const STOPPED: &str = "stopped by the user before this ran";
/// A server call in a chat that has no server (its workspace folder only).
const NO_SERVER: &str = "this chat has no server; only the workspace tools that list, read and write files in the folder on the user's computer work here";
const MAX_SESSIONS_HELP: &str = "The server refused another session on this connection (its MaxSessions limit). Close a terminal of this tab, or turn on Dedicated session for files.";
pub const SKIPPED: &str = "skipped: the user denied an earlier call in this step";
pub const REPEATED_ID: &str = "not run: another call in this step had the same id";
/// A question card was answered as if it were an approval card, or the other
/// way round: only the page sends these, so it means a mix-up there.
const ONLY_REPLY: &str = "not run: a question is answered in words";
pub const NOT_A_QUESTION: &str = "not run: this call isn't a question";

/// What becomes of a step's next call before the gate sees it.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Stopped,
    Skipped,
    /// The same id twice in one step: the second never runs, so an answer
    /// meant for the first call's card can't reach it. (A later step may use
    /// the id again — see `free_id`.)
    Repeated,
    Run,
}

/// A card id of this call's own, out of the id the server gave it. Two cards
/// of a chat can't share one: the page keys its cards by it and an answer
/// finds the call that waits by it, which is why a repeated id is refused.
/// But a server is free to number its calls per message — an
/// OpenAI-compatible one that answers with "call_1" again in the next step
/// isn't repeating itself, and refusing every step's first call got the run
/// nowhere. So an id taken by an earlier step's call becomes a free one here,
/// and the server's own goes back with the result (`CallRecord::wire`).
fn free_id(ids: &HashSet<String>, wire: &str) -> String {
    if !ids.contains(wire) {
        return wire.to_string();
    }
    // Only letters, digits, `_` and `-`: the form every provider takes.
    (2u32..)
        .map(|n| format!("{wire}-{n}"))
        .find(|c| !ids.contains(c))
        .unwrap_or_else(|| wire.to_string())
}

/// `ids`: the run's call ids so far; this call's goes in whatever happens
/// to it.
fn next(ids: &mut HashSet<String>, id: &str, stop_now: bool, skip_rest: bool) -> Next {
    let first = ids.insert(id.to_string());
    if stop_now {
        Next::Stopped
    } else if skip_rest {
        Next::Skipped
    } else if !first {
        Next::Repeated
    } else {
        Next::Run
    }
}

/// The servers a run's calls act on: the chat's one, or the ones of a chat
/// with several, where each call names its server.
pub struct Crew {
    servers: Vec<Server>,
    multi: bool,
    /// A chat with several servers: each one's handle (s1, s2, …) and its
    /// place in `servers`.
    handles: Vec<(String, usize)>,
    /// The handles of servers taken out of the chat.
    gone: Vec<String>,
    /// The ids of the calls this run was given. A call whose id comes again
    /// never runs: an answer to a card could otherwise reach another call
    /// than the one it showed.
    ids: HashSet<String>,
    /// The folder on this computer the chat may use, for a chat whose tools
    /// have the workspace ones.
    workspace: Option<Workspace>,
}

impl Crew {
    pub fn one(server: Server) -> Crew {
        Crew { servers: vec![server], multi: false, handles: Vec::new(), gone: Vec::new(), ids: HashSet::new(), workspace: None }
    }

    /// A chat with no server: only its workspace folder (`set_workspace`).
    pub fn local() -> Crew {
        Crew { servers: Vec::new(), multi: false, handles: Vec::new(), gone: Vec::new(), ids: HashSet::new(), workspace: None }
    }

    pub fn set_workspace(&mut self, w: Workspace) {
        self.workspace = Some(w);
    }

    /// The servers of a chat with several, by handle, and the handles of
    /// those taken out of it.
    pub fn many(members: Vec<(String, Server)>, gone: Vec<String>) -> Crew {
        let mut servers = Vec::new();
        let mut handles = Vec::new();
        for (h, s) in members {
            handles.push((h.to_ascii_lowercase(), servers.len()));
            servers.push(s);
        }
        Crew { servers, multi: true, handles, gone: gone.into_iter().map(|h| h.to_ascii_lowercase()).collect(), ids: HashSet::new(), workspace: None }
    }

    /// Which server a call is for, and its input as its tool takes it. In a
    /// chat with several servers the call must name one of them: an unknown
    /// name is never taken for another server.
    fn pick(&self, input: &Value) -> (Result<usize, String>, Value) {
        if !self.multi {
            if self.servers.is_empty() {
                return (Err(NO_SERVER.to_string()), input.clone());
            }
            return (Ok(0), input.clone());
        }
        pick_server(&self.handles, &self.gone, input)
    }
}

/// `Crew::pick` for a chat with several servers: the server a call names, by
/// its handle, and the call's input without it.
fn pick_server(handles: &[(String, usize)], gone: &[String], input: &Value) -> (Result<usize, String>, Value) {
    let (named, rest) = tools::split_server(input);
    let list = handles.iter().map(|(h, _)| h.as_str()).collect::<Vec<_>>().join(", ");
    let list = if list.is_empty() { "none".to_string() } else { list };
    let which = match named {
        None if handles.is_empty() => Err("this chat has no servers now; write commands for the user in ```sh blocks instead".to_string()),
        None => Err(format!("name the server: `server` is one of this chat's servers ({list})")),
        Some(h) => {
            let h = h.to_ascii_lowercase();
            let shown = shape::one_line(shape::cut(&h, 40));
            match handles.iter().find(|(x, _)| *x == h) {
                Some((_, i)) => Ok(*i),
                None if gone.contains(&h) => Err(format!("{shown} is no longer in this chat; its servers now: {list}")),
                None => Err(format!("this chat has no server {shown}; its servers: {list}")),
            }
        }
    };
    (which, rest)
}

/// Runs one step's calls in order, each on its server. Returns each call's
/// record, in the calls' order.
pub async fn run_calls(step: &Step<'_>, crew: &mut Crew, calls: &[(String, String, Value)]) -> Vec<CallRecord> {
    let mut out = Vec::new();
    let mut skip_rest = false;
    // Per server: each one's limit is its own.
    let mut told_max_sessions: HashSet<usize> = HashSet::new();
    // The ids this step's calls came with. The same one twice is the one case
    // a card id of our own is not minted for: that second call is refused, as
    // an answer meant for the first one's card would otherwise reach it.
    let mut step_ids: HashSet<String> = HashSet::new();
    for (wire, name, input) in calls {
        let twice = !step_ids.insert(wire.clone());
        let id = if twice { wire.clone() } else { free_id(&crew.ids, wire) };
        // Where the card's id had to differ, the result still goes back under
        // the server's own.
        let from_server = (id != *wire).then(|| wire.clone());
        let id = id.as_str();
        if ask::is_tool(name) {
            let mut r = ask_call(step, &mut crew.ids, id, input, &mut skip_rest).await;
            r.wire = from_server;
            (step.emit)(AiEvent::ToolResult { call_id: r.id.clone(), record: r.clone() });
            out.push(r);
            continue;
        }
        if workspace::is_tool(name) {
            let mut r = ws_call(step, crew, id, name, input, &mut skip_rest).await;
            r.wire = from_server;
            (step.emit)(AiEvent::ToolResult { call_id: r.id.clone(), record: r.clone() });
            out.push(r);
            continue;
        }
        let (which, rest) = crew.pick(input);
        // A call that named no server of the chat keeps what it asked for, on its card.
        let mut base = record(id, name, if which.is_ok() { &rest } else { input });
        base.wire = from_server;
        if crew.multi {
            base.server = which.as_ref().ok().map(|i| crew.servers[*i].uuid.clone());
        }
        // Read first: borrowed in the match, the flag would stay locked
        // across its awaits.
        let stop_now = *step.stop.borrow();
        let card = |r: &CallRecord| {
            (step.emit)(AiEvent::ToolCall {
                call_id: r.id.clone(),
                tool: r.tool.clone(),
                input: r.input.clone(),
                needs: "none".into(),
                reason: None,
                red: None,
                path: None,
                preview: None,
                server: r.server.clone(),
            })
        };
        let r = match (next(&mut crew.ids, id, stop_now, skip_rest), which) {
            (Next::Stopped, _) => unrun(base, "stopped", STOPPED),
            (Next::Skipped, _) => unrun(base, "skipped", SKIPPED),
            (Next::Repeated, Ok(i)) => {
                card(&base);
                log_action(&crew.servers[i], unrun(base, "failed", REPEATED_ID), None).await
            }
            (Next::Repeated, Err(_)) => {
                card(&base);
                unrun(base, "failed", REPEATED_ID)
            }
            // No server of the chat: nothing to log it on, nothing touched.
            (Next::Run, Err(why)) => {
                card(&base);
                unrun(base, "failed", &why)
            }
            (Next::Run, Ok(i)) => {
                let server = &mut crew.servers[i];
                let mut undo = None;
                let r = one(step, server, base, &mut undo).await;
                let r = log_action(server, r, undo).await;
                if r.state == "denied" {
                    skip_rest = true;
                }
                // A refused channel (a command, the probe, SFTP) means the
                // server's MaxSessions limit: the chat says what helps, once.
                if r.result == exec::MAX_SESSIONS && told_max_sessions.insert(i) {
                    let text = MAX_SESSIONS_HELP.to_string();
                    (step.emit)(AiEvent::Notice { kind: "max_sessions".into(), text: text.clone() });
                    let chat_id = server.chat_id;
                    let _ = with_store_at(server.generation, move |s| s.add_note(chat_id, "max_sessions", &text)).await;
                }
                r
            }
        };
        (step.emit)(AiEvent::ToolResult { call_id: r.id.clone(), record: r.clone() });
        out.push(r);
    }
    out
}

/// The result blocks for the model, in order. None carries Tag characters:
/// a path the server resolved or an error text it sent may hold them.
pub fn results(records: &[CallRecord]) -> Vec<Block> {
    records
        .iter()
        // Under the id the server gave the call, which is what it matches the
        // result on; the card's own id differs where that one was taken.
        .map(|r| Block::ToolResult {
            id: r.wire.clone().unwrap_or_else(|| r.id.clone()),
            text: shape::strip_tags(&r.result),
            is_error: r.state != "done",
        })
        .collect()
}

/// The chat's question for the user: its card waits for an answer, which
/// becomes the call's result. Nothing on a server or on this computer is
/// touched, so there is no level, no gate and no log entry.
async fn ask_call(step: &Step<'_>, ids: &mut HashSet<String>, id: &str, input: &Value, skip_rest: &mut bool) -> CallRecord {
    let base = record(id, ask::NAME, input);
    let stop_now = *step.stop.borrow();
    let card = |r: &CallRecord, needs: &str| {
        (step.emit)(AiEvent::ToolCall { call_id: r.id.clone(), tool: r.tool.clone(), input: r.input.clone(), needs: needs.into(), reason: None, red: None, path: None, preview: None, server: None });
    };
    match next(ids, id, stop_now, *skip_rest) {
        Next::Stopped => unrun(base, "stopped", STOPPED),
        Next::Skipped => unrun(base, "skipped", SKIPPED),
        Next::Repeated => {
            card(&base, "none");
            unrun(base, "failed", REPEATED_ID)
        }
        Next::Run => {
            let q = match ask::parse(input) {
                Ok(q) => q,
                Err(e) => {
                    card(&base, "none");
                    return unrun(base, "failed", &e);
                }
            };
            // The card carries the cleaned question, and keeps it: after a
            // reload the question and the answer come from the record.
            let mut r = base;
            r.input = ask::card_input(&q);
            card(&r, "question");
            match wait_answer(step.run_id, &r.id, &step.stop).await {
                None => unrun(r, "stopped", STOPPED),
                Some(Answer::Reply { text }) => {
                    let text = ask::answer_text(&text);
                    if text.is_empty() {
                        return unrun(r, "denied", ask::SKIPPED);
                    }
                    r.state = "done".into();
                    r.summary = shape::one_line(shape::cut(&text, 200));
                    r.result = text;
                    r
                }
                // Answered with nothing: the rest of the step is skipped too,
                // as it is after a denied call. The model asked first for a
                // reason.
                Some(Answer::Deny { .. }) => {
                    *skip_rest = true;
                    unrun(r, "denied", ask::SKIPPED)
                }
                Some(Answer::Allow { .. }) | Some(Answer::Edit { .. }) => unrun(r, "failed", ONLY_REPLY),
            }
        }
    }
}

async fn one(step: &Step<'_>, server: &mut Server, mut r: CallRecord, undo: &mut Option<Undo>) -> CallRecord {
    let emit = step.emit;
    let call_event = |r: &CallRecord, needs: &str, reason: Option<String>, red: Option<String>| {
        emit(AiEvent::ToolCall { call_id: r.id.clone(), tool: r.tool.clone(), input: r.input.clone(), needs: needs.into(), reason, red, path: r.path.clone(), preview: r.preview.clone(), server: r.server.clone() });
    };
    // Answered without running, its card shown first.
    let not_run = |r: CallRecord, state: &str, why: &str| {
        call_event(&r, "none", None, None);
        unrun(r, state, why)
    };
    let tool = match tools::parse(&r.tool, &r.input) {
        Ok(t) => t,
        Err(e) => return not_run(r, "failed", &e),
    };
    // Not connected, or Suggest: refused before anything touches the server.
    let level = match level_now(server).await {
        Ok(l) => l,
        Err(e) => return not_run(r, "failed", &e),
    };
    r.level = Some(level.as_str().to_string());
    if !server.connected() || level == Level::Suggest {
        let why = if !server.connected() { gate::NOT_CONNECTED } else { gate::SUGGEST_ONLY };
        return not_run(r, "refused", why);
    }
    // An FTP server runs no commands: refused here, before anyone is asked to
    // approve one that couldn't run.
    if server.is_ftp() && matches!(tool, Tool::Run { .. }) {
        return not_run(r, "refused", NO_COMMANDS);
    }
    let line = server.line(step.app);
    match server.there(&line, &step.stop).await {
        Ok(()) => {}
        Err(_) if *step.stop.borrow() => return not_run(r, "stopped", STOPPED),
        Err(e) => return not_run(r, "failed", &e),
    }
    let facts = match server.facts(&line, &step.stop).await {
        Ok(f) => f,
        Err(_) if *step.stop.borrow() => return not_run(r, "stopped", STOPPED),
        Err(e) => return not_run(r, "failed", &e),
    };
    let home = match server.home(&line, &step.stop).await {
        Ok(h) => h,
        Err(_) if *step.stop.borrow() => return not_run(r, "stopped", STOPPED),
        Err(e) => return not_run(r, "failed", &e),
    };
    let always = always_list(server).await;
    // File tools act on the resolved path, which the card shows. The gate
    // checks the path as written too: a login file may be a link into a
    // dotfiles folder, a secret a link to an innocent name.
    let mut exists = false;
    let mut as_written = String::new();
    if let Some(p) = tool.path() {
        let abs = tools::absolute(p, &home);
        as_written = tools::lexical(p, &home);
        let resolved = or_stop(&step.stop, line.or_lost(async { server.fs().await?.resolve(&abs).await })).await;
        match resolved {
            None => return not_run(r, "stopped", STOPPED),
            Some(Ok(res)) => {
                r.path = Some(res.path);
                exists = res.exists;
            }
            Some(Err(e)) => return not_run(r, "failed", &e),
        }
    }
    let path = r.path.clone().unwrap_or_default();

    // A write or an edit: check it can be done, and work out the new content
    // for the diff, before anyone is asked.
    let mut planned: Option<(Vec<u8>, Option<Vec<u8>>)> = None;
    if let Tool::Write { .. } | Tool::Edit { .. } = &tool {
        match or_stop(&step.stop, line.or_lost(plan_change(server, &tool, &path, exists))).await {
            None => return not_run(r, "stopped", STOPPED),
            Some(Ok((new, old))) => {
                // Both sides are at most 1 MiB (plan_change): the card always
                // shows what will be written.
                r.preview = Some(Preview { old: old.as_ref().map(|o| String::from_utf8_lossy(o).into_owned()), new: String::from_utf8_lossy(&new).into_owned() });
                planned = Some((new, old));
            }
            Some(Err(e)) => return not_run(r, "failed", &e),
        }
    }

    // The level again, as it is now: the user may have changed it (or ended
    // Full access) while the server was asked about the path.
    let level = match level_now(server).await {
        Ok(l) => l,
        Err(e) => return not_run(r, "failed", &e),
    };
    r.level = Some(level.as_str().to_string());
    if level == Level::Suggest {
        return not_run(r, "refused", gate::SUGGEST_ONLY);
    }
    let written = server.written.clone();
    let ctx = Ctx { connected: true, posix: facts.posix, linux: facts.linux, home: &home, written: &written, always_run: &always, files_only: facts.files_only || server.is_ftp() };
    let homes = home_forms(&home, &facts);
    let paths = if as_written.is_empty() || as_written == path { vec![path.as_str()] } else { vec![path.as_str(), as_written.as_str()] };
    let decision = decide_strictest(level, &tool, &paths, &homes, ctx);
    let mut command_override: Option<String> = None;
    let how = match decision {
        Decision::Refuse(why) => {
            call_event(&r, "none", None, None);
            return unrun(r, "refused", &why);
        }
        Decision::Allow(how) => {
            call_event(&r, "none", None, None);
            if *step.stop.borrow() {
                return unrun(r, "stopped", STOPPED);
            }
            how_name(how).to_string()
        }
        Decision::Ask { reason, red } => {
            r.red = red.clone();
            call_event(&r, "approval", Some(reason), red.clone());
            let (add, edit) = match wait_answer(step.run_id, &r.id, &step.stop).await {
                None => return unrun(r, "stopped", STOPPED),
                Some(Answer::Deny { note }) => {
                    // The user's own words, as a message of theirs: without
                    // what can't be seen in them.
                    let note = note.map(|n| shape::strip_tags(&n).trim().to_string()).filter(|n| !n.is_empty());
                    let why = match &note {
                        Some(n) => format!("denied by the user: {}", shape::cut(n, 2000)),
                        None => "denied by the user".to_string(),
                    };
                    return unrun(r, "denied", &why);
                }
                Some(Answer::Allow { always }) => (always, None),
                Some(Answer::Edit { command }) => (false, Some(command)),
                Some(Answer::Reply { .. }) => return unrun(r, "failed", NOT_A_QUESTION),
            };
            // The level may have changed while the card waited.
            let now = match level_now(server).await {
                Ok(l) => l,
                Err(e) => return unrun(r, "failed", &e),
            };
            let add = match after_yes(level, now, add, red.is_some()) {
                Ok(add) => add,
                Err(why) => {
                    r.level = Some(now.as_str().to_string());
                    return unrun(r, "refused", why);
                }
            };
            match edit {
                Some(command) => {
                    let Tool::Run { .. } = &tool else {
                        return unrun(r, "failed", "only a command can be changed");
                    };
                    if command.trim().is_empty() || command.len() > 64 * 1024 || command.contains('\0') {
                        return unrun(r, "failed", "the changed command was empty or not valid");
                    }
                    command_override = Some(command);
                    "edited".to_string()
                }
                None => {
                    if add {
                        if let Tool::Run { command, .. } = &tool {
                            add_always(server, command).await;
                        }
                    }
                    "approved".to_string()
                }
            }
        }
    };
    // The user was asked, and may have taken a while to answer.
    let asked = matches!(how.as_str(), "approved" | "edited");
    r.how = Some(how.clone());
    r.command = command_override.clone();
    emit(AiEvent::ToolRunning { call_id: r.id.clone(), how: how.clone(), command: command_override.clone() });

    let r = match tool {
        Tool::Run { command, timeout } => {
            let command = command_override.unwrap_or(command);
            run_command(step, server, r, &command, timeout, facts.posix.then_some(facts.shell.as_str()), &homes).await
        }
        Tool::List { .. } => {
            let listed = or_stop(
                &step.stop,
                line.or_lost(async {
                    let fs = server.fs().await?;
                    if asked {
                        unmoved(fs, &path).await?;
                    }
                    fs.list(&path).await
                }),
            )
            .await;
            match listed {
                None => unrun(r, "stopped", STOPPED),
                Some(Ok(text)) => {
                    r.state = "done".into();
                    r.summary = text.lines().next().unwrap_or("").to_string();
                    r.result = text;
                    r
                }
                Some(Err(e)) => unrun(r, "failed", &e),
            }
        }
        Tool::Read { start_line, max_lines, .. } => {
            let read = or_stop(
                &step.stop,
                line.or_lost(async {
                    let fs = server.fs().await?;
                    if asked {
                        unmoved(fs, &path).await?;
                    }
                    fs.read_lines(&path, start_line, max_lines).await
                }),
            )
            .await;
            match read {
                None => unrun(r, "stopped", STOPPED),
                Some(Ok((text, stamp))) => {
                    r.state = "done".into();
                    r.summary = text.lines().next().unwrap_or("").to_string();
                    r.result = text;
                    remember(server, &path, stamp, false).await;
                    r
                }
                Some(Err(e)) => unrun(r, "failed", &e),
            }
        }
        Tool::Write { .. } | Tool::Edit { .. } => {
            let (new, old) = planned.unwrap_or_default();
            let target = Target { path: &path, as_written: &as_written, existed: exists };
            let (r, u) = apply_change(server, &line, r, target, new, old, &step.stop).await;
            *undo = u;
            r
        }
    };
    r
}

/// The workspace side of a run: the folder on this computer the chat may use
/// (`None` when the user took it away), and what the chat saw of each file
/// it read or wrote there, by workspace path.
pub struct Workspace {
    folder: Option<String>,
    chat_id: i64,
    generation: u64,
    stamps: HashMap<String, Stamp>,
}

impl Workspace {
    pub async fn load(chat_id: i64, generation: u64) -> Result<Workspace, String> {
        let (folder, (all, _)) = with_store_at(generation, move |s| Ok((s.meta(&format!("workspace:{chat_id}"))?, s.file_states(chat_id)?))).await?;
        let stamps = all.into_iter().filter_map(|(k, v)| k.strip_prefix(workspace::KEY_PREFIX).map(|p| (p.to_string(), v))).collect();
        Ok(Workspace { folder, chat_id, generation, stamps })
    }

    async fn remember(&mut self, rel: &str, stamp: Stamp, written: bool) {
        self.stamps.insert(rel.to_string(), stamp.clone());
        let (chat_id, key) = (self.chat_id, format!("{}{rel}", workspace::KEY_PREFIX));
        let _ = with_store_at(self.generation, move |s| s.set_file_state(chat_id, &key, &stamp, written)).await;
    }
}

/// Runs a local file call off the async threads: a folder on a slow or
/// network drive can take a while to answer.
async fn local<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|_| Err("the call on the user's computer stopped unexpectedly".into()))
}

/// How strict a level is, from the strictest.
fn strictness(l: Level) -> u8 {
    match l {
        Level::Suggest => 0,
        Level::AskAll => 1,
        Level::Ask => 2,
        Level::Auto => 3,
        Level::Full => 4,
    }
}

/// The level a workspace call is decided at, and the server (by place) whose
/// level that is, where its activity row goes. A copy names its server; a
/// call in the workspace alone goes by the strictest level among the chat's
/// servers (the one server of a chat about one). A chat with no server has
/// no level and no activity log: there listing and reading run by
/// themselves (a file that may hold secrets asks), and every write asks, as
/// at Ask.
async fn ws_level(servers: &[Server], at: Option<usize>) -> Result<(Option<usize>, Level), String> {
    if let Some(i) = at {
        return Ok((Some(i), level_now(&servers[i]).await?));
    }
    if servers.is_empty() {
        return Ok((None, Level::Ask));
    }
    let mut best: Option<(usize, Level)> = None;
    for (i, s) in servers.iter().enumerate() {
        let l = level_now(s).await?;
        best = match best {
            Some((_, b)) if strictness(b) <= strictness(l) => best,
            _ => Some((i, l)),
        };
    }
    Ok(best.map(|(i, l)| (Some(i), l)).unwrap_or((None, Level::Ask)))
}

/// The gate's answer for a path in the workspace: its rules for a home
/// folder's files apply there (`workspace::GATE_HOME`), and Windows' Startup
/// folder runs its files at login.
fn local_decision(level: Level, base: &str, rel: &str, write: bool) -> Decision {
    let path = workspace::gate_path(base, rel);
    let ctx = Ctx { connected: true, posix: true, linux: false, home: workspace::GATE_HOME, written: &[], always_run: &[], files_only: true };
    let tool = if write { Tool::Write { path: path.clone(), content: String::new() } } else { Tool::Read { path: path.clone(), start_line: 1, max_lines: 1 } };
    let d = decide_strictest(level, &tool, &[path.as_str()], &[workspace::GATE_HOME], ctx);
    if write && workspace::runs_at_login(&path) && d == Decision::Allow(How::Auto) {
        return Decision::Ask { reason: "This file runs at login".into(), red: None };
    }
    d
}

fn stricter(a: Decision, b: Decision) -> Decision {
    if rank(&b) > rank(&a) {
        b
    } else {
        a
    }
}

/// What a denied card says to the model.
fn denied(note: Option<String>) -> String {
    // The user's own words, as a message of theirs: without what can't be
    // seen in them.
    let note = note.map(|n| shape::strip_tags(&n).trim().to_string()).filter(|n| !n.is_empty());
    match &note {
        Some(n) => format!("denied by the user: {}", shape::cut(n, 2000)),
        None => "denied by the user".to_string(),
    }
}

/// One workspace call of a step, from its card to its activity row.
async fn ws_call(step: &Step<'_>, crew: &mut Crew, id: &str, name: &str, input: &Value, skip_rest: &mut bool) -> CallRecord {
    let copy = name == workspace::FETCH || name == workspace::SEND;
    // A copy names its server like any server call; the rest act on this
    // computer only.
    let (which, rest) = if copy {
        let (w, rest) = crew.pick(input);
        (w.map(Some), rest)
    } else {
        (Ok(None), input.clone())
    };
    let mut base = record(id, name, if which.is_ok() { &rest } else { input });
    if crew.multi {
        base.server = which.as_ref().ok().copied().flatten().map(|i| crew.servers[i].uuid.clone());
    }
    let stop_now = *step.stop.borrow();
    let card = |r: &CallRecord| {
        (step.emit)(AiEvent::ToolCall {
            call_id: r.id.clone(),
            tool: r.tool.clone(),
            input: r.input.clone(),
            needs: "none".into(),
            reason: None,
            red: None,
            path: None,
            preview: None,
            server: r.server.clone(),
        })
    };
    match (next(&mut crew.ids, id, stop_now, *skip_rest), which) {
        (Next::Stopped, _) => unrun(base, "stopped", STOPPED),
        (Next::Skipped, _) => unrun(base, "skipped", SKIPPED),
        (Next::Repeated, _) => {
            card(&base);
            unrun(base, "failed", REPEATED_ID)
        }
        (Next::Run, Err(why)) => {
            card(&base);
            unrun(base, "failed", &why)
        }
        (Next::Run, Ok(at)) => {
            let mut undo = None;
            let (r, log_on) = ws_one(step, &mut crew.servers, &mut crew.workspace, at, base, &mut undo).await;
            let r = match log_on {
                Some(i) => log_action(&crew.servers[i], r, undo).await,
                None => r,
            };
            if r.state == "denied" {
                *skip_rest = true;
            }
            r
        }
    }
}

/// A server path of a copy, as the server resolved it.
struct Remote {
    at: usize,
    path: String,
    as_written: String,
    exists: bool,
    size: u64,
    home: String,
    facts: Facts,
}

async fn ws_one(step: &Step<'_>, servers: &mut [Server], ws: &mut Option<Workspace>, at: Option<usize>, mut r: CallRecord, undo: &mut Option<Undo>) -> (CallRecord, Option<usize>) {
    let emit = step.emit;
    let call_event = |r: &CallRecord, needs: &str, reason: Option<String>, red: Option<String>| {
        emit(AiEvent::ToolCall { call_id: r.id.clone(), tool: r.tool.clone(), input: r.input.clone(), needs: needs.into(), reason, red, path: r.path.clone(), preview: r.preview.clone(), server: r.server.clone() });
    };
    let not_run = |r: CallRecord, state: &str, why: &str| {
        call_event(&r, "none", None, None);
        unrun(r, state, why)
    };
    let tool = match workspace::parse(&r.tool, &r.input) {
        Ok(t) => t,
        Err(e) => return (not_run(r, "failed", &e), None),
    };
    let (log_on, level) = match ws_level(servers, at).await {
        Ok(x) => x,
        Err(e) => return (not_run(r, "failed", &e), None),
    };
    r.level = Some(level.as_str().to_string());
    if level == Level::Suggest {
        return (not_run(r, "refused", gate::SUGGEST_ONLY), log_on);
    }
    let Some(w) = ws.as_mut() else { return (not_run(r, "refused", workspace::NONE_SHARED), log_on) };
    let Some(folder) = w.folder.clone() else { return (not_run(r, "refused", workspace::NONE_SHARED), log_on) };
    // With the folder, where it sits in the user's home folder, for the gate.
    let (root, base) = match local({
        let f = folder.clone();
        move || Ok((workspace::Root::open(&f)?, workspace::place_in_home(&f, crate::ssh_config::home_dir().as_deref())))
    })
    .await
    {
        Ok((root, base)) => (std::sync::Arc::new(root), base),
        Err(e) => return (not_run(r, "failed", &e), log_on),
    };
    let shown = |rel: &str| workspace::shown(&folder, rel);

    // The server side of a copy: its path resolved, as the file tools do it.
    let mut remote: Option<Remote> = None;
    if let (WsTool::Fetch { from: p, .. } | WsTool::Send { to: p, .. }, Some(i)) = (&tool, at) {
        let server = &mut servers[i];
        if !server.connected() {
            return (not_run(r, "refused", gate::NOT_CONNECTED), log_on);
        }
        let line = server.line(step.app);
        match server.there(&line, &step.stop).await {
            Ok(()) => {}
            Err(_) if *step.stop.borrow() => return (not_run(r, "stopped", STOPPED), log_on),
            Err(e) => return (not_run(r, "failed", &e), log_on),
        }
        let facts = match server.facts(&line, &step.stop).await {
            Ok(f) => f,
            Err(_) if *step.stop.borrow() => return (not_run(r, "stopped", STOPPED), log_on),
            Err(e) => return (not_run(r, "failed", &e), log_on),
        };
        let home = match server.home(&line, &step.stop).await {
            Ok(h) => h,
            Err(_) if *step.stop.borrow() => return (not_run(r, "stopped", STOPPED), log_on),
            Err(e) => return (not_run(r, "failed", &e), log_on),
        };
        let abs = tools::absolute(p, &home);
        let as_written = tools::lexical(p, &home);
        let found = or_stop(
            &step.stop,
            line.or_lost(async {
                let fs = server.fs().await?;
                let res = fs.resolve(&abs).await?;
                // What is there must be a regular file (a link, a folder or a
                // device is refused), and a copy from the server needs one.
                let st = if res.exists { fs.stat(&res.path).await? } else { None };
                Ok::<_, String>((res, st))
            }),
        )
        .await;
        let (res, st) = match found {
            None => return (not_run(r, "stopped", STOPPED), log_on),
            Some(Err(e)) => return (not_run(r, "failed", &e), log_on),
            Some(Ok(x)) => x,
        };
        remote = Some(Remote { at: i, path: res.path, as_written, exists: st.is_some(), size: st.map(|s| s.size).unwrap_or(0), home, facts });
    }

    // What the call needs before anyone is asked: the paths checked, a
    // write's diff, a copy's sizes and what it would replace.
    let mut planned_new: Option<Vec<u8>> = None;
    let mut expect = workspace::Expect::Any;
    let mut existed = false;
    let pre = match &tool {
        WsTool::List { rel } | WsTool::Read { rel, .. } => {
            r.path = Some(shown(rel));
            Ok(())
        }
        WsTool::Write { rel, content } => {
            r.path = Some(shown(rel));
            let seen = w.stamps.get(rel).cloned();
            let (root2, rel2) = (root.clone(), rel.clone());
            let cur = local(move || {
                let spot = root2.locate(&rel2)?;
                if spot.is_dir {
                    return Err("that is a folder".to_string());
                }
                if !spot.exists {
                    return Ok(None);
                }
                let seen = seen.ok_or("read the file first")?;
                let (cur, _) = root2.read_all(&rel2, files::MAX_EDIT).map_err(|e| if e.contains("more than") { "the file is larger than 1 MiB; it can't be replaced with workspace_write".to_string() } else { e })?;
                if seen.sha256.as_deref() != Some(files::sha256(&cur).as_str()) {
                    return Err("the file changed since you read it; read it again".to_string());
                }
                Ok(Some(cur))
            })
            .await;
            match cur {
                Err(e) => Err(e),
                Ok(old) => {
                    let new = content.clone().into_bytes();
                    // The model saw a private key as this marker; written
                    // back, it would stand where the real key was.
                    let marker = shape::KEY_REMOVED.as_bytes();
                    let count = |b: &[u8]| b.windows(marker.len()).filter(|x| *x == marker).count();
                    if count(&new) > old.as_deref().map_or(0, count) {
                        Err(format!("the new content holds \"{}\", the text that stands in for a private key when a file is read; leave that part out, or ask the user to change it", shape::KEY_REMOVED))
                    } else {
                        existed = old.is_some();
                        expect = match &old {
                            Some(o) => workspace::Expect::Seen(files::sha256(o)),
                            None => workspace::Expect::New,
                        };
                        r.preview = Some(Preview { old: old.as_ref().map(|o| String::from_utf8_lossy(o).into_owned()), new: content.clone() });
                        planned_new = Some(new);
                        Ok(())
                    }
                }
            }
        }
        WsTool::Fetch { to, replace, .. } => {
            r.path = Some(shown(to));
            let rm = remote.as_ref().expect("a copy has its server side");
            let (root2, to2, replace) = (root.clone(), to.clone(), *replace);
            if !rm.exists {
                Err("no such file on the server".to_string())
            } else {
                match local(move || root2.locate(&to2)).await {
                    Err(e) => Err(e),
                    Ok(spot) if spot.is_dir => Err("that workspace path is a folder; give the file's name too".to_string()),
                    Ok(spot) if spot.exists && !replace => Err("a file is already at that path in the workspace; set replace to true to replace it, or pick another name".to_string()),
                    Ok(spot) => {
                        existed = spot.exists;
                        expect = if spot.exists { workspace::Expect::Any } else { workspace::Expect::New };
                        Ok(())
                    }
                }
            }
        }
        WsTool::Send { from, replace, .. } => {
            let rm = remote.as_ref().expect("a copy has its server side");
            r.path = Some(rm.path.clone());
            let (root2, from2) = (root.clone(), from.clone());
            if rm.exists && !replace {
                Err("a file is already at that path on the server; set replace to true to replace it, or pick another name".to_string())
            } else {
                existed = rm.exists;
                local(move || root2.file_size(&from2)).await.map(|_| ())
            }
        }
    };
    if let Err(e) = pre {
        return (not_run(r, "failed", &e), log_on);
    }

    // The level again, as it is now, then the gate: each side of a copy by
    // its own rules, and the stricter answer counts.
    let level = match ws_level(servers, at).await {
        Ok((_, l)) => l,
        Err(e) => return (not_run(r, "failed", &e), log_on),
    };
    r.level = Some(level.as_str().to_string());
    if level == Level::Suggest {
        return (not_run(r, "refused", gate::SUGGEST_ONLY), log_on);
    }
    let remote_decision = |write: bool| -> Option<Decision> {
        let rm = remote.as_ref()?;
        let server = &servers[rm.at];
        let written = server.written.clone();
        let always: Vec<String> = Vec::new();
        let ctx = Ctx { connected: true, posix: rm.facts.posix, linux: rm.facts.linux, home: &rm.home, written: &written, always_run: &always, files_only: rm.facts.files_only || server.is_ftp() };
        let homes = home_forms(&rm.home, &rm.facts);
        let paths = if rm.as_written.is_empty() || rm.as_written == rm.path { vec![rm.path.as_str()] } else { vec![rm.path.as_str(), rm.as_written.as_str()] };
        let t = if write { Tool::Write { path: rm.path.clone(), content: String::new() } } else { Tool::Read { path: rm.path.clone(), start_line: 1, max_lines: 1 } };
        Some(decide_strictest(level, &t, &paths, &homes, ctx))
    };
    let decision = match &tool {
        WsTool::List { .. } => {
            let ctx = Ctx { connected: true, posix: true, linux: false, home: workspace::GATE_HOME, written: &[], always_run: &[], files_only: true };
            gate::decide(level, &Call::List, &ctx)
        }
        WsTool::Read { rel, .. } => local_decision(level, &base, rel, false),
        WsTool::Write { rel, .. } => local_decision(level, &base, rel, true),
        WsTool::Fetch { to, .. } => stricter(remote_decision(false).unwrap_or_else(|| Decision::Refuse(gate::NOT_CONNECTED.into())), local_decision(level, &base, to, true)),
        WsTool::Send { from, .. } => stricter(local_decision(level, &base, from, false), remote_decision(true).unwrap_or_else(|| Decision::Refuse(gate::NOT_CONNECTED.into()))),
    };
    let how = match decision {
        Decision::Refuse(why) => {
            call_event(&r, "none", None, None);
            return (unrun(r, "refused", &why), log_on);
        }
        Decision::Allow(how) => {
            call_event(&r, "none", None, None);
            if *step.stop.borrow() {
                return (unrun(r, "stopped", STOPPED), log_on);
            }
            how_name(how).to_string()
        }
        Decision::Ask { reason, red } => {
            r.red = red.clone();
            call_event(&r, "approval", Some(reason), red.clone());
            match wait_answer(step.run_id, &r.id, &step.stop).await {
                None => return (unrun(r, "stopped", STOPPED), log_on),
                Some(Answer::Deny { note }) => return (unrun(r, "denied", &denied(note)), log_on),
                Some(Answer::Edit { .. }) => return (unrun(r, "failed", "only a command can be changed"), log_on),
                Some(Answer::Reply { .. }) => return (unrun(r, "failed", NOT_A_QUESTION), log_on),
                Some(Answer::Allow { .. }) => {}
            }
            // The level may have changed while the card waited.
            let now = match ws_level(servers, at).await {
                Ok((_, l)) => l,
                Err(e) => return (unrun(r, "failed", &e), log_on),
            };
            if let Err(why) = after_yes(level, now, false, red.is_some()) {
                r.level = Some(now.as_str().to_string());
                return (unrun(r, "refused", why), log_on);
            }
            "approved".to_string()
        }
    };
    let asked = how == "approved";
    r.how = Some(how.clone());
    emit(AiEvent::ToolRunning { call_id: r.id.clone(), how, command: None });

    let r = match tool {
        WsTool::List { rel } => {
            let (root2, shown2) = (root.clone(), shown(&rel));
            match local(move || root2.list(&rel, &shown2)).await {
                Ok(text) => {
                    r.state = "done".into();
                    r.summary = text.lines().next().unwrap_or("").to_string();
                    r.result = text;
                    r
                }
                Err(e) => unrun(r, "failed", &e),
            }
        }
        WsTool::Read { rel, start_line, max_lines } => {
            let (root2, rel2, shown2) = (root.clone(), rel.clone(), shown(&rel));
            match local(move || root2.read_lines(&rel2, &shown2, start_line, max_lines)).await {
                Ok((text, stamp)) => {
                    w.remember(&rel, stamp, false).await;
                    r.state = "done".into();
                    r.summary = text.lines().next().unwrap_or("").to_string();
                    r.result = text;
                    r
                }
                Err(e) => unrun(r, "failed", &e),
            }
        }
        WsTool::Write { rel, .. } => {
            let new = planned_new.unwrap_or_default();
            let size = shape::thousands(new.len() as u64);
            let (root2, rel2, expect2) = (root.clone(), rel.clone(), expect.clone());
            match local(move || root2.write(&rel2, &new, &expect2)).await {
                Ok(stamp) => {
                    w.remember(&rel, stamp, true).await;
                    let at = shown(&rel);
                    r.state = "done".into();
                    r.summary = if existed { format!("Wrote {size} bytes to {at}") } else { format!("Created {at} ({size} bytes)") };
                    r.result = format!("Wrote {size} bytes to {}", shape::one_line(&at));
                    r
                }
                Err(e) => unrun(r, "failed", &e),
            }
        }
        WsTool::Fetch { to, .. } => {
            let rm = remote.take().expect("a copy has its server side");
            let server = &mut servers[rm.at];
            let line = server.line(step.app);
            let mut prog = Progress::new(emit, &r.id);
            let copied = match or_stop(&step.stop, line.or_lost(server.fs())).await {
                None => Err(CopyEnd::Stopped),
                Some(Err(e)) => Err(CopyEnd::Failed(e)),
                Some(Ok(fs)) => fetch(&step.stop, &line, fs, &rm.path, root.clone(), &to, expect.clone(), asked, &mut prog).await,
            };
            match copied {
                Err(CopyEnd::Stopped) => unrun(r, "stopped", STOPPED_COPYING),
                Err(CopyEnd::Failed(e)) => unrun(r, "failed", &e),
                Ok((stamp, bytes)) => {
                    w.remember(&to, stamp, true).await;
                    let size = files::human(bytes).trim().to_string();
                    let at = shown(&to);
                    r.state = "done".into();
                    r.summary = format!("Copied {size} from {} to {at}", rm.path);
                    r.result = format!("Copied {size} from {} on the server to {} in the workspace{}", shape::one_line(&rm.path), shape::one_line(&at), if existed { ", replacing the file there" } else { "" });
                    r
                }
            }
        }
        WsTool::Send { from, .. } => {
            let rm = remote.take().expect("a copy has its server side");
            let server = &mut servers[rm.at];
            let line = server.line(step.app);
            // What it replaces, kept for Undo when it is at most 1 MiB.
            let old = if rm.exists && rm.size <= files::MAX_EDIT {
                match or_stop(&step.stop, line.or_lost(async { server.fs().await?.read_small(&rm.path).await })).await {
                    None => return (unrun(r, "stopped", STOPPED), log_on),
                    Some(Ok((d, _))) => Some(d),
                    Some(Err(e)) if e == exec::LOST => return (unrun(r, "failed", &e), log_on),
                    Some(Err(_)) => None,
                }
            } else {
                None
            };
            let mut prog = Progress::new(emit, &r.id);
            let copied = match or_stop(&step.stop, line.or_lost(server.fs())).await {
                None => Err(CopyEnd::Stopped),
                Some(Err(e)) => Err(CopyEnd::Failed(e)),
                Some(Ok(fs)) => send(&step.stop, &line, fs, root.clone(), &from, &rm.path, rm.exists, asked, &mut prog).await,
            };
            match copied {
                Err(CopyEnd::Stopped) => unrun(r, "stopped", STOPPED_COPYING),
                Err(CopyEnd::Failed(e)) => unrun(r, "failed", &e),
                Ok((stamp, bytes)) => {
                    let after_sha = stamp.sha256.clone().unwrap_or_default();
                    remember(server, &rm.path, stamp, true).await;
                    if !rm.as_written.is_empty() && rm.as_written != rm.path {
                        remember_unread(server, std::slice::from_ref(&rm.as_written)).await;
                    }
                    // A new file can be undone (removed); a replaced one only
                    // when its old content was kept.
                    *undo = if !rm.exists || old.is_some() { Some(Undo { path: rm.path.clone(), before: old, after_sha }) } else { None };
                    let size = files::human(bytes).trim().to_string();
                    let from_shown = shown(&from);
                    r.state = "done".into();
                    r.summary = format!("Copied {size} from {from_shown} to {}", rm.path);
                    r.result = format!("Copied {size} from {} in the workspace to {} on the server{}", shape::one_line(&from_shown), shape::one_line(&rm.path), if rm.exists { ", replacing the file there" } else { "" });
                    r
                }
            }
        }
    };
    (r, log_on)
}

/// How long a copy waits for one piece to move before it gives up: a copy
/// has no time limit, but one where nothing moves has stalled.
const STALL: Duration = Duration::from_secs(120);
const STOPPED_COPYING: &str = "stopped by the user while copying; the file at the target was left as it was";

/// How a streamed copy ended without finishing.
enum CopyEnd {
    Stopped,
    Failed(String),
}

impl CopyEnd {
    /// With the connection gone: nothing can be tidied up on the server.
    fn lost(&self) -> bool {
        matches!(self, CopyEnd::Failed(e) if e.starts_with(exec::LOST))
    }
}

/// One step of a copy, which Stop ends at once, a lost connection when it is
/// seen, and a stall after `STALL`.
async fn piece<T>(stop: &tokio::sync::watch::Receiver<bool>, line: &Line, f: impl Future<Output = Result<T, String>>) -> Result<T, CopyEnd> {
    match or_stop(stop, tokio::time::timeout(STALL, line.or_lost(f))).await {
        None => Err(CopyEnd::Stopped),
        Some(Err(_)) => Err(CopyEnd::Failed("the copy stalled: nothing moved for two minutes".into())),
        Some(Ok(Err(e))) => Err(CopyEnd::Failed(e)),
        Some(Ok(Ok(v))) => Ok(v),
    }
}

/// A copy's progress, on its card and in the AI terminal: at most once a
/// second.
struct Progress<'a> {
    emit: &'a (dyn Fn(AiEvent) + Send + Sync),
    id: String,
    total: u64,
    done: u64,
    last: std::time::Instant,
}

impl<'a> Progress<'a> {
    fn new(emit: &'a (dyn Fn(AiEvent) + Send + Sync), id: &str) -> Progress<'a> {
        Progress { emit, id: id.to_string(), total: 0, done: 0, last: std::time::Instant::now() }
    }

    fn add(&mut self, n: usize) {
        self.done += n as u64;
        if self.last.elapsed() >= Duration::from_secs(1) {
            self.last = std::time::Instant::now();
            let text = format!("{} of {}\n", files::human(self.done).trim(), files::human(self.total).trim());
            (self.emit)(AiEvent::ToolOutput { call_id: self.id.clone(), stream: "out".into(), text });
        }
    }
}

/// Copies the server file `from` (resolved) into the workspace at `to`, in
/// pieces: into a new file beside the target, which takes its place only
/// when the whole file is there (`Root::finish`). On Stop or a failure the
/// new file goes. `moved`: the folders on the way are resolved once more
/// first (the user took a while to answer). The file's stamp, and how many
/// bytes came.
#[allow(clippy::too_many_arguments)]
async fn fetch(
    stop: &tokio::sync::watch::Receiver<bool>,
    line: &Line,
    fs: &Fs,
    from: &str,
    root: std::sync::Arc<workspace::Root>,
    to: &str,
    expect: workspace::Expect,
    moved: bool,
    prog: &mut Progress<'_>,
) -> Result<(Stamp, u64), CopyEnd> {
    use sha2::Digest;
    use tokio::io::AsyncWriteExt;
    if moved {
        piece(stop, line, unmoved(fs, from)).await?;
    }
    let (mut src, total) = piece(stop, line, fs.open_read(from)).await?;
    prog.total = total;
    let begun = local({
        let (root, to) = (root.clone(), to.to_string());
        move || root.begin(&to, &expect)
    })
    .await;
    let (pending, file) = match begun {
        Ok(x) => x,
        Err(e) => {
            let _ = tokio::time::timeout(Duration::from_secs(10), fs.close(&mut src)).await;
            return Err(CopyEnd::Failed(e));
        }
    };
    let mut out = tokio::fs::File::from_std(file);
    let mut hash = sha2::Sha256::new();
    let mut buf = vec![0u8; workspace::PIECE];
    let mut bytes = 0u64;
    let copied = async {
        loop {
            let n = piece(stop, line, fs.read_piece(&mut src, &mut buf)).await?;
            if n == 0 {
                break;
            }
            piece(stop, line, async { out.write_all(&buf[..n]).await.map_err(|e| workspace::io_why(&e)) }).await?;
            hash.update(&buf[..n]);
            bytes += n as u64;
            prog.add(n);
        }
        piece(stop, line, async { out.flush().await.map_err(|e| workspace::io_why(&e)) }).await
    }
    .await;
    if !copied.as_ref().is_err_and(CopyEnd::lost) {
        let _ = tokio::time::timeout(Duration::from_secs(10), fs.close(&mut src)).await;
    }
    if let Err(end) = copied {
        drop(out);
        let _ = local(move || {
            pending.abort();
            Ok(())
        })
        .await;
        return Err(end);
    }
    let file = out.into_std().await;
    let sha = hex::encode(hash.finalize());
    let stamp = local(move || root.finish(pending, file, sha)).await.map_err(CopyEnd::Failed)?;
    Ok((stamp, bytes))
}

/// Copies the workspace file `from` to the server at `to` (resolved), in
/// pieces from the open local file: into a new file beside the target,
/// which takes its place only when the whole file is there
/// (`Fs::put_in_place`); until then a file it replaces stays whole. On Stop
/// or a failure the new file is removed, if the server still answers.
/// `existed`: a file was at `to` when the call was checked. The new file's
/// stamp, and how many bytes went.
#[allow(clippy::too_many_arguments)]
async fn send(
    stop: &tokio::sync::watch::Receiver<bool>,
    line: &Line,
    fs: &Fs,
    root: std::sync::Arc<workspace::Root>,
    from: &str,
    to: &str,
    existed: bool,
    moved: bool,
    prog: &mut Progress<'_>,
) -> Result<(Stamp, u64), CopyEnd> {
    use sha2::Digest;
    use tokio::io::AsyncReadExt;
    let (file, total) = local({
        let from = from.to_string();
        move || root.open_read(&from)
    })
    .await
    .map_err(CopyEnd::Failed)?;
    prog.total = total;
    if moved {
        piece(stop, line, unmoved(fs, to)).await?;
    }
    let mut src = tokio::fs::File::from_std(file);
    let mode = if existed { piece(stop, line, async { Ok(fs.mode(to).await) }).await? } else { None };
    let (tmp, mut dst) = piece(stop, line, fs.create_beside(to)).await?;
    let mut hash = sha2::Sha256::new();
    let mut buf = vec![0u8; workspace::PIECE];
    let mut bytes = 0u64;
    let copied = async {
        loop {
            let n = piece(stop, line, async { src.read(&mut buf).await.map_err(|e| workspace::io_why(&e)) }).await?;
            if n == 0 {
                break;
            }
            piece(stop, line, fs.write_piece(&mut dst, &buf[..n])).await?;
            hash.update(&buf[..n]);
            bytes += n as u64;
            prog.add(n);
        }
        piece(stop, line, fs.close(&mut dst)).await?;
        // The last look before it takes the target's place.
        piece(stop, line, async {
            unmoved(fs, to).await?;
            match (fs.stat(to).await?, existed) {
                (Some(_), false) => Err(files::APPEARED.to_string()),
                (None, true) => Err("the file on the server is gone; list its folder again".to_string()),
                _ => Ok(()),
            }
        })
        .await
    }
    .await;
    let placed = match copied {
        // Stop doesn't cut this short: it is a few requests, and half of them
        // would leave the target gone.
        Ok(()) => line.or_lost(fs.put_in_place(&tmp, to, existed, mode)).await.map_err(|e| CopyEnd::Failed(if e == exec::LOST { format!("{e}. The copy was whole, but whether it took its place at the target isn't known") } else { e })),
        Err(end) => Err(end),
    };
    if let Err(end) = placed {
        if end.lost() {
            return Err(end);
        }
        let quick = Duration::from_secs(10);
        let _ = tokio::time::timeout(quick, fs.close(&mut dst)).await;
        let _ = tokio::time::timeout(quick, fs.remove(&tmp)).await;
        return Err(end);
    }
    let st = line.or_lost(fs.stat(to)).await.ok().flatten();
    let stamp = Stamp { size: st.as_ref().map_or(bytes, |s| s.size), mtime: st.and_then(|s| s.mtime), sha256: Some(hex::encode(hash.finalize())) };
    Ok((stamp, bytes))
}

/// After the user's yes to a card decided at `decided`, with the server at
/// `now`: refused when it went to Suggest meanwhile (Suggest takes the
/// server back, even from a waiting card); otherwise whether "Always run"
/// adds the command. The list grows only at Ask, then and now, and never by
/// a red card: at Ask every command, every command asks, listed or not.
fn after_yes(decided: Level, now: Level, always: bool, red: bool) -> Result<bool, &'static str> {
    if now == Level::Suggest {
        return Err(gate::SUGGEST_ONLY);
    }
    Ok(always && !red && decided == Level::Ask && now == Level::Ask)
}

/// The home folder's forms for the gate: as the probe reported it, and with
/// its links resolved (`cd -P`) when that is another path.
pub fn home_forms<'a>(home: &'a str, facts: &'a Facts) -> Vec<&'a str> {
    let real = facts.real_home.as_str();
    if real.is_empty() || real.trim_end_matches('/') == home.trim_end_matches('/') {
        vec![home]
    } else {
        vec![home, real]
    }
}

/// How strict a decision is: a refusal, then a red card, a card, then what
/// lets a call through, from the least to the most.
fn rank(d: &Decision) -> u8 {
    match d {
        Decision::Allow(How::ReadOnly) => 0,
        Decision::Allow(How::Always) => 1,
        Decision::Allow(How::Auto) => 2,
        Decision::Allow(_) => 3,
        Decision::Ask { red: None, .. } => 4,
        Decision::Ask { red: Some(_), .. } => 5,
        Decision::Refuse(_) => 6,
    }
}

/// The gate's answer for every form of the call's path (resolved, and as
/// written) and of the home folder (as reported, and resolved), and the
/// strictest of them: a rule on a login file or a secret holds whichever
/// way the path, or the home folder, reaches it. A file's path counts in
/// lower case too: where the file system ignores case (macOS), ~/.ZSHRC is
/// ~/.zshrc. Where two are as strict, the first counts: the resolved path,
/// the reported home.
pub fn decide_strictest(level: Level, tool: &Tool, paths: &[&str], homes: &[&str], ctx: Ctx) -> Decision {
    let mut out: Option<Decision> = None;
    let mut take = |d: Decision| {
        out = match out.take() {
            Some(cur) if rank(&cur) >= rank(&d) => Some(cur),
            _ => Some(d),
        };
    };
    for &home in homes {
        match tool {
            Tool::Run { command, .. } => take(gate::decide(level, &Call::Run { command }, &Ctx { home, ..ctx })),
            Tool::List { .. } => take(gate::decide(level, &Call::List, &Ctx { home, ..ctx })),
            Tool::Read { .. } | Tool::Write { .. } | Tool::Edit { .. } => {
                for &path in paths {
                    let (lower_path, lower_home) = (path.to_ascii_lowercase(), home.to_ascii_lowercase());
                    for (p, h) in [(path, home), (lower_path.as_str(), lower_home.as_str())] {
                        let call = if let Tool::Read { .. } = tool { Call::Read { path: p } } else { Call::Write { path: p } };
                        take(gate::decide(level, &call, &Ctx { home: h, ..ctx }));
                    }
                }
            }
        }
    }
    out.unwrap_or_else(|| Decision::Refuse("there was no path to check".into()))
}

/// What Undo needs: the content before the write (`None`: the assistant
/// created the file), and the SHA-256 of what it wrote, so Undo can tell
/// whether the file changed since.
pub struct Undo {
    pub path: String,
    pub before: Option<Vec<u8>>,
    pub after_sha: String,
}

/// The new content of a write or an edit, and the file's current content
/// (`None` for a new file), after the staleness check.
async fn plan_change(server: &mut Server, tool: &Tool, path: &str, exists: bool) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let seen = server.stamps.get(path).cloned();
    let fs = server.fs().await?;
    plan_change_on(fs, seen.as_ref(), tool, path, exists).await
}

/// `plan_change` on a file access of its own, for the agent gateway too:
/// `seen` is the file's stamp when it was read, if it was.
pub async fn plan_change_on(fs: &Fs, seen: Option<&Stamp>, tool: &Tool, path: &str, exists: bool) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let old = if exists {
        let seen = seen.ok_or("read the file first")?;
        let (cur, now) = fs.read_small(path).await?;
        if !files::same(seen, &now, Some(&cur)) {
            return Err("the file changed since you read it; read it again".into());
        }
        Some(cur)
    } else {
        if let Tool::Edit { .. } = tool {
            return Err("no such file or folder".into());
        }
        None
    };
    let new = match tool {
        Tool::Write { content, .. } => content.clone().into_bytes(),
        Tool::Edit { old_text, new_text, .. } => {
            let cur = String::from_utf8(old.clone().unwrap_or_default()).map_err(|_| "the file isn't valid UTF-8 text; change it with run_command instead".to_string())?;
            edited(&cur, old_text, new_text)?.into_bytes()
        }
        _ => return Err("not a change".into()),
    };
    if new.len() > tools::MAX_WRITE {
        return Err("the new content is larger than 1 MiB".into());
    }
    // The model saw a private key as this marker; written back, it would
    // stand where the real key was.
    let marker = shape::KEY_REMOVED.as_bytes();
    let count = |b: &[u8]| b.windows(marker.len()).filter(|w| *w == marker).count();
    if count(&new) > old.as_deref().map_or(0, count) {
        return Err(format!(
            "the new content holds \"{}\", the text that stands in for a private key when a file is read; writing it would put that text where the key was. Leave that part of the file out, or ask the user to change it",
            shape::KEY_REMOVED
        ));
    }
    Ok((new, old))
}

/// The file after an edit: old_text is looked for in the file as the model
/// read it (`files::replace_once`), never in what a read left out.
fn edited(cur: &str, old_text: &str, new_text: &str) -> Result<String, String> {
    files::replace_once(cur, old_text, new_text)
}

/// The file a write or an edit acts on.
struct Target<'a> {
    /// Resolved: what is written, and what the card shows.
    path: &'a str,
    /// As the model gave it, made absolute: the same file under another name
    /// when a link leads to it.
    as_written: &'a str,
    /// A file was there when the call was checked.
    existed: bool,
}

const STOPPED_WRITING: &str = "stopped by the user while writing";
/// The path resolves to another place than when the call was checked.
const MOVED: &str = "that path leads somewhere else now than when it was checked (a folder on the way changed); read the folder again";

/// `path` still leads where it did when the call was checked: the folders
/// on the way are resolved once more.
pub async fn unmoved(fs: &Fs, path: &str) -> Result<(), String> {
    if fs.resolve(path).await?.path != path {
        return Err(MOVED.to_string());
    }
    Ok(())
}

/// How `checked_write` ended.
#[derive(Debug)]
pub enum Wrote {
    /// Written: the file's stamp now.
    Done(Stamp),
    /// Nothing was written: a check said no ("failed"), or Stop came first
    /// ("stopped").
    NotRun { state: &'static str, why: String },
    /// The write failed. `after_sha` is `None` when the file is as it was,
    /// so nothing was written; otherwise the file may hold part of the
    /// write, and it is the SHA-256 of what is there now (empty when that
    /// couldn't be read).
    Failed { state: &'static str, why: String, after_sha: Option<String> },
}

/// Writes `new` to `path` (resolved) after the last checks: the approval may
/// have taken a while. `existed`: a file was there when the call was
/// checked. `old` and `seen`: the content the change was planned on, and the
/// file's stamp when it was read. A link, a folder or a device there now is
/// refused (`Fs::stat`). The assistant and the agent gateway both write
/// through here.
#[allow(clippy::too_many_arguments)]
pub async fn checked_write(line: &Line, fs: &Fs, path: &str, existed: bool, old: Option<&[u8]>, seen: Option<&Stamp>, new: &[u8], stop: &tokio::sync::watch::Receiver<bool>) -> Wrote {
    let checks = async {
        // The folders on the way are resolved once more. Were one of them
        // swapped for a link while the card waited, the write would land
        // where the card and the checks never looked. SFTP has no way to
        // open a file under a folder it has already resolved, so this makes
        // the time for such a swap short; it can't make it nothing.
        unmoved(fs, path).await?;
        match (fs.stat(path).await?, existed) {
            (Some(_), false) => return Err(files::APPEARED.to_string()),
            (None, true) => return Err("the file is gone; read the folder again".to_string()),
            _ => {}
        }
        if let (Some(old), Some(seen)) = (old, seen) {
            let (cur, now) = fs.read_small(path).await?;
            if !files::same(seen, &now, Some(&cur)) || cur != old {
                return Err("the file changed since you read it; read it again".to_string());
            }
        }
        Ok(())
    };
    match or_stop(stop, line.or_lost(checks)).await {
        None => return Wrote::NotRun { state: "stopped", why: STOPPED.into() },
        Some(Err(e)) => return Wrote::NotRun { state: "failed", why: e },
        Some(Ok(())) => {}
    }
    // Stop pressed during those checks: nothing is written.
    if *stop.borrow() {
        return Wrote::NotRun { state: "stopped", why: STOPPED.into() };
    }
    match or_stop(stop, line.or_lost(fs.write(path, new, !existed))).await.unwrap_or_else(|| Err(STOPPED_WRITING.into())) {
        Ok(stamp) => Wrote::Done(stamp),
        Err(e) => {
            // An open the server never answered may still be carried out
            // there, and one for writing empties the file when it is: what
            // the file holds now says nothing. After Stop, or with the
            // connection lost, the server isn't asked again either: what is
            // there is unknown.
            let now = if *stop.borrow() || e == files::STUCK || e == exec::LOST {
                Err(STOPPED_WRITING.to_string())
            } else {
                or_stop(stop, line.or_lost(content_now(fs, path))).await.unwrap_or_else(|| Err(STOPPED_WRITING.into()))
            };
            match after_failed_write(old, &now) {
                None => Wrote::Failed { state: "failed", why: e, after_sha: None },
                Some(after_sha) => {
                    let state = if *stop.borrow() { "stopped" } else { "failed" };
                    Wrote::Failed { state, why: format!("{e}; the file may be partly written"), after_sha: Some(after_sha) }
                }
            }
        }
    }
}

async fn apply_change(
    server: &mut Server,
    line: &Line,
    mut r: CallRecord,
    target: Target<'_>,
    new: Vec<u8>,
    old: Option<Vec<u8>>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> (CallRecord, Option<Undo>) {
    let Target { path, as_written, existed } = target;
    let seen = server.stamps.get(path).cloned();
    let wrote = match or_stop(stop, line.or_lost(server.fs())).await {
        None => return (unrun(r, "stopped", STOPPED), None),
        Some(Err(e)) => return (unrun(r, "failed", &e), None),
        Some(Ok(fs)) => checked_write(line, fs, path, existed, old.as_deref(), seen.as_ref(), &new, stop).await,
    };
    // The path as written names the same file: it counts as the assistant's
    // under that name too.
    let other_name: Vec<String> = if as_written.is_empty() || as_written == path { Vec::new() } else { vec![as_written.to_string()] };
    match wrote {
        Wrote::NotRun { state, why } => (unrun(r, state, &why), None),
        Wrote::Done(stamp) => {
            let after_sha = stamp.sha256.clone().unwrap_or_default();
            remember(server, path, stamp, true).await;
            remember_unread(server, &other_name).await;
            r.state = "done".into();
            let size = shape::thousands(new.len() as u64);
            r.summary = if existed { format!("Wrote {size} bytes to {path}") } else { format!("Created {path} ({size} bytes)") };
            r.result = format!("Wrote {size} bytes to {}", shape::one_line(path));
            (r, Some(Undo { path: path.to_string(), before: old, after_sha }))
        }
        // When the file is as it was, nothing was written: there is no
        // Undo, and the chat's stamp stays.
        Wrote::Failed { state, why, after_sha: None } => (unrun(r, state, &why), None),
        // Otherwise it may hold part of the write: what Undo needs is kept,
        // with the hash of what is there now, so Undo asks only when it
        // changes again. The file counts as the assistant's (running it
        // asks), and a stamp no file can match means it is read again before
        // another change.
        Wrote::Failed { state, why, after_sha: Some(after_sha) } => {
            remember(server, path, UNREAD, true).await;
            remember_unread(server, &other_name).await;
            let undo = Undo { path: path.to_string(), before: old, after_sha };
            (unrun(r, state, &why), Some(undo))
        }
    }
}

/// What is at `path` now: `None` when there is no file.
async fn content_now(fs: &Fs, path: &str) -> Result<Option<Vec<u8>>, String> {
    match fs.stat(path).await? {
        None => Ok(None),
        Some(_) => fs.read_small(path).await.map(|(data, _)| Some(data)),
    }
}

/// After a write that failed: `None` when the file is as it was (`old`;
/// `None` for no file), so nothing was written; else the SHA-256 of what is
/// there now, empty when that couldn't be read.
fn after_failed_write(old: Option<&[u8]>, now: &Result<Option<Vec<u8>>, String>) -> Option<String> {
    match (old, now) {
        (Some(old), Ok(Some(cur))) if cur == old => None,
        (None, Ok(None)) => None,
        (_, Ok(Some(cur))) => Some(files::sha256(cur)),
        _ => Some(String::new()),
    }
}

async fn remember(server: &mut Server, path: &str, stamp: Stamp, written: bool) {
    server.stamps.insert(path.to_string(), stamp.clone());
    if written && !server.written.iter().any(|w| w == path) {
        server.written.push(path.to_string());
    }
    let (chat_id, p) = (server.chat_id, server.key(path));
    let _ = with_store_at(server.generation, move |s| s.set_file_state(chat_id, &p, &stamp, written)).await;
}

/// What every shell writes to (`2>/dev/null`, the terminal): never a file
/// the assistant wrote.
fn device(p: &str) -> bool {
    matches!(
        p,
        "/dev/null" | "/dev/zero" | "/dev/full" | "/dev/random" | "/dev/urandom" | "/dev/tty" | "/dev/console" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr"
    ) || p.starts_with("/dev/fd/")
        || p.starts_with("/dev/pts/")
}

/// The files a command writes, made absolute against each form of the home
/// folder (relative paths start there), the shell's own devices left out.
pub fn command_writes(command: &str, homes: &[&str]) -> Vec<String> {
    let mut seen = HashSet::new();
    homes.iter().flat_map(|h| gate::written_by(command, h)).filter(|p| !device(p) && seen.insert(p.clone())).collect()
}

/// Files the chat wrote without reading them as they are now: what a
/// command writes, a written file's other name. They count as the
/// assistant's (running one asks), with a stamp no file matches (a change
/// there reads the file first). In memory and in the store, in one go.
async fn remember_unread(server: &mut Server, paths: &[String]) {
    let mut fresh = HashSet::new();
    let paths: Vec<String> = paths.iter().filter(|p| fresh.insert(p.as_str())).cloned().collect();
    if paths.is_empty() {
        return;
    }
    let mut known: HashSet<String> = server.written.iter().cloned().collect();
    for p in &paths {
        server.stamps.insert(p.clone(), UNREAD);
        if known.insert(p.clone()) {
            server.written.push(p.clone());
        }
    }
    let chat_id = server.chat_id;
    let paths: Vec<String> = paths.iter().map(|p| server.key(p)).collect();
    let _ = with_store_at(server.generation, move |s| {
        for p in &paths {
            s.set_file_state(chat_id, p, &UNREAD, true)?;
        }
        Ok(())
    })
    .await;
}

async fn run_command(step: &Step<'_>, server: &mut Server, mut r: CallRecord, command: &str, timeout: u64, shell: Option<&str>, homes: &[&str]) -> CallRecord {
    if server.is_ftp() {
        return unrun(r, "refused", NO_COMMANDS);
    }
    let Some(conn) = server.conn.as_ref() else {
        return unrun(r, "refused", gate::NOT_CONNECTED);
    };
    let id = r.id.clone();
    let emit = step.emit;
    let sid = server.session_id.clone().unwrap_or_default();
    let outcome = exec::run(
        &conn.handle,
        command,
        shell,
        Duration::from_secs(timeout),
        step.stop.clone(),
        OnConn { app: step.app, session_id: &sid, conn },
        |stream, text| emit(AiEvent::ToolOutput { call_id: id.clone(), stream: if stream == Stream::Out { "out".into() } else { "err".into() }, text }),
    )
    .await;
    if matches!(&outcome, Ok(o) if o.ended == exec::Ended::Lost) || matches!(&outcome, Err(e) if e == exec::LOST) {
        server.gone.store(true, Ordering::SeqCst);
    }
    match outcome {
        Ok(o) => {
            // What it writes is the assistant's from now on, whether it ran
            // to its end or not: running it later asks, as for a file tool.
            remember_unread(server, &command_writes(command, homes)).await;
            // A command that ran and failed is still a normal result for the
            // model: it reads the exit code and the output.
            r.state = o.state().into();
            r.exit = o.status;
            r.summary = o.summary();
            r.result = o.for_model();
            r.out = String::from_utf8_lossy(&o.stdout.ui).into_owned();
            r.err = String::from_utf8_lossy(&o.stderr.ui).into_owned();
            if command != r.input.get("command").and_then(Value::as_str).unwrap_or("") {
                r.result = format!("The user changed the command to: {}\n{}", shape::strip_tags(command), r.result);
            }
            r
        }
        // Stopped before it started is no failure of the command's.
        Err(e) => unrun(r, if *step.stop.borrow() { "stopped" } else { "failed" }, &e),
    }
}

async fn level_now(server: &Server) -> Result<Level, String> {
    let uuid = server.uuid.clone();
    let sid = server.session_id.clone();
    let stored = with_store_at(server.generation, {
        let uuid = uuid.clone();
        move |s| s.level(&uuid)
    })
    .await?;
    Ok(super::effective_level(stored, &uuid, sid.as_deref(), server.generation))
}

async fn always_list(server: &Server) -> Vec<String> {
    let uuid = server.uuid.clone();
    with_store_at(server.generation, move |s| s.always(&uuid)).await.unwrap_or_default()
}

async fn add_always(server: &Server, command: &str) {
    let (uuid, c) = (server.uuid.clone(), command.to_string());
    let _ = with_store_at(server.generation, move |s| s.add_always(&uuid, &c)).await;
}

/// The activity log: every call that ran, how it was let through, at which
/// level. A write's row carries what Undo needs, and the card gets its id.
async fn log_action(server: &Server, mut r: CallRecord, undo: Option<Undo>) -> CallRecord {
    if matches!(r.state.as_str(), "skipped" | "stopped") && r.how.is_none() {
        return r;
    }
    let summary = match (&r.command, r.input.get("command").and_then(Value::as_str), &r.path) {
        (Some(c), _, _) => c.clone(),
        (None, Some(c), _) => c.to_string(),
        (None, None, Some(p)) => p.clone(),
        _ => String::new(),
    };
    let entry = super::store::ActionEntry {
        chat_id: server.chat_id,
        server_uuid: server.uuid.clone(),
        tool: r.tool.clone(),
        summary: shape::cut(&summary, 2000).to_string(),
        decision: match (&r.how, r.state.as_str()) {
            (Some(how), "done") => how.clone(),
            _ => r.state.clone(),
        },
        level: r.level.clone().unwrap_or_default(),
        exit_code: r.exit,
    };
    let has_undo = undo.is_some();
    if let Ok(id) = with_store_at(server.generation, move |s| log_entry(s, &entry, undo.as_ref())).await {
        if has_undo {
            r.action_id = Some(id);
        }
    }
    r
}

/// Logs a call. A row with what Undo needs reaches the file at once, not at
/// the end of the step: a crash or a kill meanwhile would leave a change on
/// the server with no record and no Undo.
fn log_entry(s: &mut super::store::Store, entry: &super::store::ActionEntry, undo: Option<&Undo>) -> Result<i64, String> {
    let id = s.log_action(entry, undo)?;
    if undo.is_some() {
        let _ = s.save();
    }
    Ok(id)
}

/// The chat keeps at most 64 KiB of each text, the long texts of a call's
/// input too, and a diff only when both its sides fit in that.
pub fn trimmed(mut r: CallRecord) -> CallRecord {
    for s in [&mut r.result, &mut r.out, &mut r.err] {
        if s.len() > KEEP {
            *s = shape::cut(s, KEEP).to_string();
        }
    }
    // The card shows a call's command and path, never what a write or an
    // edit sends; the model's copy keeps all of it.
    if let Some(input) = r.input.as_object_mut() {
        for k in ["content", "old_text", "new_text", "INVALID_JSON"] {
            if let Some(Value::String(s)) = input.get_mut(k) {
                if s.len() > KEEP {
                    *s = shape::cut(s, KEEP).to_string();
                }
            }
        }
    }
    if r.preview.as_ref().is_some_and(|p| p.new.len() > KEEP || p.old.as_ref().is_some_and(|o| o.len() > KEEP)) {
        r.preview = None;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::store::{file_for, ActionEntry, ChatSettings, Store};

    /// A file call the server never answers ends with the connection, with what
    /// the model is to do; one that has its answer keeps it.
    #[tokio::test]
    async fn a_file_call_ends_when_the_connection_is_lost() {
        let never = std::future::pending::<Result<(), String>>;
        let soon = || tokio::time::sleep(Duration::from_millis(50));
        let lost = tokio::time::timeout(Duration::from_secs(5), first(never(), soon())).await.expect("it ended");
        assert_eq!(lost.unwrap_err(), exec::LOST);
        assert_eq!(first(async { Ok(7) }, async {}).await, Ok(7));
        // A write cut off by it may have reached the file: nothing is known.
        assert_eq!(after_failed_write(Some(b"old"), &Err(exec::LOST.into())), Some(String::new()));
        assert!(CopyEnd::Failed(format!("{}. More", exec::LOST)).lost() && !CopyEnd::Failed("the copy stalled".into()).lost() && !CopyEnd::Stopped.lost());
    }

    #[test]
    fn a_call_in_a_chat_with_several_servers_goes_only_to_the_server_it_names() {
        let handles = vec![("s1".to_string(), 0), ("s3".to_string(), 1)];
        let gone = vec!["s2".to_string()];
        let call = serde_json::json!({"server": "S3", "command": "df -h"});
        let (which, rest) = pick_server(&handles, &gone, &call);
        assert_eq!(which, Ok(1), "by its handle, any case");
        assert_eq!(rest, serde_json::json!({"command": "df -h"}), "the tool gets its own input");
        // Never taken for another server.
        let (which, _) = pick_server(&handles, &gone, &serde_json::json!({"server": "s2", "command": "x"}));
        assert!(which.unwrap_err().contains("no longer in this chat"));
        let (which, _) = pick_server(&handles, &gone, &serde_json::json!({"server": "web", "command": "x"}));
        assert!(which.unwrap_err().contains("its servers: s1, s3"));
        let (which, _) = pick_server(&handles, &gone, &serde_json::json!({"command": "x"}));
        assert!(which.unwrap_err().contains("name the server"));
        let (which, _) = pick_server(&handles, &gone, &serde_json::json!({"server": 1, "command": "x"}));
        assert!(which.is_err(), "not a string: no server");
        let (which, _) = pick_server(&[], &gone, &serde_json::json!({"server": "s1"}));
        assert!(which.unwrap_err().contains("its servers: none"));
        // A name the model made up is shown on one line.
        let (which, _) = pick_server(&handles, &[], &serde_json::json!({"server": "a\nb"}));
        assert!(!which.unwrap_err().contains('\n'));
    }

    #[test]
    fn a_members_files_are_kept_under_its_uuid() {
        assert_eq!(scoped(None, "/etc/a"), "/etc/a");
        assert_eq!(scoped(Some("u1"), "/etc/a"), "u1\n/etc/a");
        assert_eq!(scoped(Some("u1"), ""), "u1\n");
    }

    #[test]
    fn a_change_with_its_undo_copy_reaches_the_file_at_once() {
        let mut s = Store::for_tests();
        let vault = s.vault().to_path_buf();
        let entry = ActionEntry {
            chat_id: 0,
            server_uuid: "u".into(),
            tool: "write_file".into(),
            summary: "/etc/a".into(),
            decision: "approved".into(),
            level: "ask".into(),
            exit_code: None,
        };
        log_entry(&mut s, &entry, None).unwrap();
        assert!(!file_for(&vault).exists(), "a call without an Undo copy waits for the step's save");
        let undo = Undo { path: "/etc/a".into(), before: Some(b"old".to_vec()), after_sha: "x".into() };
        let id = log_entry(&mut s, &entry, Some(&undo)).unwrap();
        let (saved, _) = Store::open(&vault, &[7u8; 32], &[1u8; 16], 2).unwrap();
        assert_eq!(saved.undo_entry(id).unwrap().before.as_deref(), Some(&b"old"[..]));
    }

    #[test]
    fn a_failed_write_keeps_an_undo_only_when_the_file_changed() {
        let old = Some(&b"old"[..]);
        assert_eq!(after_failed_write(old, &Ok(Some(b"old".to_vec()))), None, "nothing was written");
        assert_eq!(after_failed_write(None, &Ok(None)), None, "nothing was created");
        assert_eq!(after_failed_write(old, &Ok(Some(b"ne".to_vec()))), Some(files::sha256(b"ne")), "part of it: Undo asks only if it changes again");
        assert_eq!(after_failed_write(None, &Ok(Some(Vec::new()))), Some(files::sha256(b"")), "an empty file was created");
        assert_eq!(after_failed_write(old, &Ok(None)), Some(String::new()), "gone: Undo asks");
        assert_eq!(after_failed_write(old, &Err("lost".into())), Some(String::new()), "unknown: Undo asks");
        assert_eq!(after_failed_write(None, &Err("lost".into())), Some(String::new()));
    }

    #[test]
    fn an_edit_that_hidden_characters_would_move_is_refused() {
        // The model saw "port 80" twice, and is told so. Made unique, the one
        // with a hidden character inside it is refused, the other changed.
        let tagged = "port 8\u{E0030}0 a\nport 80 b\n";
        assert!(edited(tagged, "port 80", "port 81").unwrap_err().contains("2 times"));
        assert!(edited(tagged, "port 80 a", "port 81 a").unwrap_err().contains("hidden characters"));
        assert_eq!(edited(tagged, "port 80 b", "port 81 b").unwrap(), "port 8\u{E0030}0 a\nport 81 b\n");
        assert!(edited("x\u{E0041}y\n", "xy", "z").unwrap_err().contains("hidden characters"), "seen, but not in the file");
        assert!(edited("x\u{E0041}y\n", "x\u{E0041}y", "z").unwrap_err().contains("doesn't appear"), "never seen by the model");
        // Away from them, an edit works as usual.
        assert_eq!(edited("a\u{E0041}\nport 80\n", "port 80", "port 81").unwrap(), "a\u{E0041}\nport 81\n");
        assert_eq!(edited("port 80\n", "port 80", "port 81").unwrap(), "port 81\n");
        assert!(edited("port 80\nport 80\n", "port 80", "port 81").unwrap_err().contains("2 times"));
    }

    #[test]
    fn results_for_the_model_carry_no_tag_characters() {
        let r = CallRecord { id: "c".into(), state: "done".into(), result: "/srv/a\u{E0049}\u{E0047}b · 2 entries".into(), ..Default::default() };
        let failed = CallRecord { id: "d".into(), state: "failed".into(), result: "denied\u{E007F}".into(), ..Default::default() };
        assert_eq!(
            results(&[r, failed]),
            vec![
                Block::ToolResult { id: "c".into(), text: "/srv/ab · 2 entries".into(), is_error: false },
                Block::ToolResult { id: "d".into(), text: "denied".into(), is_error: true },
            ]
        );
    }

    #[test]
    fn the_chat_keeps_the_start_of_a_long_input() {
        let long = "x".repeat(KEEP + 10);
        let r = CallRecord {
            input: serde_json::json!({"path": "/etc/a", "content": long, "old_text": long, "new_text": "short", "INVALID_JSON": long, "command": long}),
            ..Default::default()
        };
        let t = trimmed(r);
        for k in ["content", "old_text", "INVALID_JSON"] {
            assert_eq!(t.input[k].as_str().map(str::len), Some(KEEP), "{k}");
        }
        assert_eq!((t.input["path"].as_str(), t.input["new_text"].as_str()), (Some("/etc/a"), Some("short")));
        assert_eq!(t.input["command"].as_str().map(str::len), Some(KEEP + 10), "the card shows the command");
    }

    fn ctx(written: &[String]) -> Ctx<'_> {
        Ctx { connected: true, posix: true, linux: true, home: "/home/u", written, always_run: &[], files_only: false }
    }

    fn write(path: &str) -> Tool {
        Tool::Write { path: path.into(), content: String::new() }
    }

    fn command(text: &str) -> Tool {
        Tool::Run { command: text.into(), timeout: 60 }
    }

    fn asks(d: &Decision) -> bool {
        matches!(d, Decision::Ask { .. })
    }

    #[test]
    fn the_strictest_decision_wins() {
        let ask = |red: Option<&str>| Decision::Ask { reason: "r".into(), red: red.map(str::to_string) };
        let order = [
            Decision::Allow(How::ReadOnly),
            Decision::Allow(How::Always),
            Decision::Allow(How::Auto),
            Decision::Allow(How::Full),
            ask(None),
            ask(Some("removal: rm -rf")),
            Decision::Refuse("no".into()),
        ];
        for w in order.windows(2) {
            assert!(rank(&w[0]) < rank(&w[1]), "{:?} before {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn a_rule_holds_for_the_path_as_written_and_as_resolved() {
        // ~/.bashrc as a link into a dotfiles folder (stow): the realpath
        // names no login file, the path as written does.
        let d = decide_strictest(Level::Auto, &write("~/.bashrc"), &["/home/u/dotfiles/bash/.bashrc", "/home/u/.bashrc"], &["/home/u"], ctx(&[]));
        assert!(asks(&d), "{d:?}");
        // RHEL: /etc/rc.local is a link to /etc/rc.d/rc.local.
        let root = Ctx { home: "/root", ..ctx(&[]) };
        let d = decide_strictest(Level::Auto, &write("/etc/rc.local"), &["/etc/rc.d/rc.local", "/etc/rc.local"], &["/root"], root);
        assert!(asks(&d), "{d:?}");
        // A secret read through a link with a plain name asks at Ask.
        let read = Tool::Read { path: "~/.env".into(), start_line: 1, max_lines: 10 };
        let d = decide_strictest(Level::Ask, &read, &["/srv/app/shared/env", "/home/u/.env"], &["/home/u"], ctx(&[]));
        assert!(matches!(d, Decision::Ask { red: None, .. }), "{d:?}");
        // FreeBSD (/home a link to /usr/home): the home folder's rules hold
        // for its resolved form, even for a path given in that form.
        let homes = ["/home/u", "/usr/home/u"];
        let d = decide_strictest(Level::Auto, &write("/usr/home/u/.profile"), &["/usr/home/u/.profile"], &homes, ctx(&[]));
        assert!(asks(&d), "{d:?}");
        // macOS ignores letter case: ~/.ZSHRC is ~/.zshrc.
        let mac = Ctx { home: "/Users/u", ..ctx(&[]) };
        let d = decide_strictest(Level::Auto, &write("~/.ZSHRC"), &["/Users/u/.ZSHRC"], &["/Users/u"], mac);
        assert!(asks(&d), "{d:?}");
        // A plain file still goes through at Auto.
        let d = decide_strictest(Level::Auto, &write("/srv/app/x.conf"), &["/srv/app/x.conf"], &homes, ctx(&[]));
        assert_eq!(d, Decision::Allow(How::Auto));
    }

    #[test]
    fn a_file_written_under_two_names_is_the_assistants_under_both() {
        // macOS: write_file /tmp/x.sh lands on /private/tmp/x.sh; both names
        // are on the list.
        let both = ["/private/tmp/x.sh".to_string(), "/tmp/x.sh".to_string()];
        let d = decide_strictest(Level::Auto, &command("bash /tmp/x.sh"), &[], &["/Users/u"], Ctx { home: "/Users/u", ..ctx(&both) });
        assert!(matches!(d, Decision::Ask { red: Some(_), .. }), "{d:?}");
        // FreeBSD: a file recorded as resolved, run by a relative name from
        // the home folder, which is that file in the resolved home.
        let real = ["/usr/home/u/x.sh".to_string()];
        let d = decide_strictest(Level::Auto, &command("./x.sh"), &[], &["/home/u", "/usr/home/u"], ctx(&real));
        assert!(matches!(d, Decision::Ask { red: Some(_), .. }), "{d:?}");
    }

    #[test]
    fn a_continued_chat_still_asks_before_running_what_the_old_one_wrote() {
        let mut s = Store::for_tests();
        let old = s.create_chat("a", Some(("u", "web")), "sys", &Value::Null, &ChatSettings::default()).unwrap();
        let new = s.create_chat("a (continued)", Some(("u", "web")), "sys", &Value::Null, &ChatSettings::default()).unwrap();
        s.set_file_state(old, "/home/u/deploy.sh", &Stamp { size: 3, mtime: Some(1), sha256: None }, true).unwrap();
        s.copy_written(old, new).unwrap();
        let (_, written) = s.file_states(new).unwrap();
        for c in ["bash /home/u/deploy.sh", "./deploy.sh"] {
            let d = decide_strictest(Level::Auto, &command(c), &[], &["/home/u"], ctx(&written));
            assert!(matches!(d, Decision::Ask { red: Some(_), .. }), "{c}: {d:?}");
        }
    }

    #[test]
    fn a_yes_after_suggest_is_refused_and_always_run_grows_only_at_ask() {
        assert_eq!(after_yes(Level::Ask, Level::Suggest, true, false), Err(gate::SUGGEST_ONLY));
        assert_eq!(after_yes(Level::Auto, Level::Suggest, false, true), Err(gate::SUGGEST_ONLY));
        assert_eq!(after_yes(Level::Ask, Level::Ask, true, false), Ok(true));
        assert_eq!(after_yes(Level::Ask, Level::Ask, false, false), Ok(false));
        assert_eq!(after_yes(Level::Ask, Level::Ask, true, true), Ok(false), "never a red card's command");
        assert_eq!(after_yes(Level::AskAll, Level::AskAll, true, false), Ok(false), "every command asks there");
        assert_eq!(after_yes(Level::Ask, Level::AskAll, true, false), Ok(false));
        assert_eq!(after_yes(Level::AskAll, Level::Ask, true, false), Ok(false));
        assert_eq!(after_yes(Level::Auto, Level::Ask, true, false), Ok(false));
    }

    #[tokio::test]
    async fn stop_ends_a_wait_on_the_server() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        assert_eq!(or_stop(&rx, async { 5 }).await, Some(5));
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(true);
        });
        assert_eq!(or_stop(&rx, std::future::pending::<u8>()).await, None, "a server that never answers");
        assert_eq!(or_stop(&rx, async { 5 }).await, None, "Stop wins when both are there");
    }

    #[test]
    fn a_card_id_already_in_the_run_is_never_given_out_twice() {
        let mut ids = HashSet::new();
        assert_eq!(next(&mut ids, "x", false, false), Next::Run);
        assert_eq!(next(&mut ids, "x", false, false), Next::Repeated, "the same card id twice");
        assert_eq!(next(&mut ids, "y", false, true), Next::Skipped);
        assert_eq!(next(&mut ids, "y", false, false), Next::Repeated, "a skipped call's id counts too");
        assert_eq!(next(&mut ids, "z", true, false), Next::Stopped);
        assert_eq!(next(&mut ids, "", false, false), Next::Run);
        assert_eq!(next(&mut ids, "", false, false), Next::Repeated);
        // A call whose id an earlier step used gets one of its own instead, so
        // a server that numbers its calls per message is not refused.
        assert_eq!(free_id(&ids, "new"), "new");
        assert_eq!(free_id(&ids, "x"), "x-2");
        ids.insert("x-2".into());
        assert_eq!(free_id(&ids, "x"), "x-3");
    }

    /// The card id and the id the server gave can differ; the result goes back
    /// under the server's own.
    #[test]
    fn a_result_names_the_call_as_the_server_does() {
        let r = |id: &str, wire: Option<&str>| CallRecord {
            id: id.into(),
            wire: wire.map(str::to_string),
            state: "done".into(),
            result: "ok".into(),
            ..Default::default()
        };
        let ids: Vec<String> = results(&[r("call_1", None), r("call_1-2", Some("call_1"))])
            .iter()
            .map(|b| match b {
                Block::ToolResult { id, .. } => id.clone(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(ids, ["call_1", "call_1"]);
    }

    #[test]
    fn the_home_folder_and_what_a_command_writes() {
        let facts = |real: &str| Facts { real_home: real.into(), ..Default::default() };
        assert_eq!(home_forms("/home/u", &facts("")), ["/home/u"]);
        assert_eq!(home_forms("/home/u", &facts("/home/u/")), ["/home/u"]);
        assert_eq!(home_forms("/home/u", &facts("/usr/home/u")), ["/home/u", "/usr/home/u"]);
        // Under both forms of the home folder, each once; what every shell
        // writes to isn't a file.
        let w = command_writes("printf x > deploy.sh 2>/dev/null; echo y | tee -a /tmp/log >/dev/stderr", &["/home/u", "/usr/home/u"]);
        for p in ["/home/u/deploy.sh", "/usr/home/u/deploy.sh", "/tmp/log"] {
            assert_eq!(w.iter().filter(|x| *x == p).count(), 1, "{p} in {w:?}");
        }
        assert!(!w.iter().any(|x| x.starts_with("/dev/")), "{w:?}");
        for p in ["/dev/null", "/dev/stderr", "/dev/fd/2", "/dev/pts/0"] {
            assert!(device(p), "{p}");
        }
        assert!(!device("/dev/shm/x.sh") && !device("/dev/sdb"), "files and disks are kept");
    }
}

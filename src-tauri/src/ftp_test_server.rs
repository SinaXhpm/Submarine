//! An FTP server for the tests: a small disk in memory, reached over real
//! connections on this machine. The disk can ignore upper and lower case in
//! names, as Windows' does (IIS), or tell them apart, and the server can have
//! links, MLST or only LIST, word a missing file its own way, and hang up.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// A server with MLST that says of a missing file what ProFTPD does ("PATH"
/// stands for the path).
pub(crate) const MISSING: Option<&str> = Some("'PATH' cannot be listed");

pub(crate) struct FtpServer {
    ignores_case: bool,
    /// What MLST says of a missing file; None: the server has no MLST.
    mlst: Option<&'static str>,
    /// Everything there is but the links; None is a folder.
    files: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    /// The links, with where they lead.
    links: Mutex<BTreeMap<String, String>>,
    commands: Mutex<Vec<String>>,
    /// The command at which the next connection to send it is closed.
    hang_up_at: Mutex<Option<&'static str>>,
    /// How many connections are turned away after that.
    turn_away: AtomicUsize,
    /// Changes when every connection is closed.
    hang_up: tokio::sync::watch::Sender<()>,
}

fn parent(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((dir, _)) => dir,
    }
}

impl FtpServer {
    /// A server with these files, and the folders they are in.
    pub fn new(ignores_case: bool, mlst: Option<&'static str>, files: &[(&str, &str)]) -> Arc<FtpServer> {
        let mut all = BTreeMap::from([("/".to_string(), None)]);
        for (path, text) in files {
            all.insert(parent(path).to_string(), None);
            all.insert(path.to_string(), Some(text.as_bytes().to_vec()));
        }
        Arc::new(FtpServer {
            ignores_case,
            mlst,
            files: Mutex::new(all),
            links: Mutex::default(),
            commands: Mutex::default(),
            hang_up_at: Mutex::default(),
            turn_away: AtomicUsize::new(0),
            hang_up: Default::default(),
        })
    }

    /// Makes a link, to a path or to a name in its own folder.
    pub fn link(&self, path: &str, to: &str) {
        self.links.lock().unwrap().insert(path.to_string(), to.to_string());
    }

    /// The files, each as "path = text", and the links, as "path -> to", in the
    /// order of their names.
    pub fn disk(&self) -> Vec<String> {
        let files = self.files.lock().unwrap();
        let mut all: Vec<String> =
            files.iter().filter_map(|(path, data)| Some(format!("{path} = {}", String::from_utf8_lossy(data.as_ref()?)))).collect();
        let links = self.links.lock().unwrap();
        if !links.is_empty() {
            all.extend(links.iter().map(|(path, to)| format!("{path} -> {to}")));
            all.sort();
        }
        all
    }

    /// How many commands began with `start`.
    pub fn asked(&self, start: &str) -> usize {
        self.commands.lock().unwrap().iter().filter(|c| c.starts_with(start)).count()
    }

    /// Closes the next connection that sends `command`, instead of answering, and
    /// turns away as many new ones after it.
    pub fn hang_up_at(&self, command: &'static str, turn_away: usize) {
        *self.hang_up_at.lock().unwrap() = Some(command);
        // Counted once the connection has been closed (`serve`).
        self.turn_away.store(turn_away, Ordering::SeqCst);
    }

    /// Closes every connection there is, as a restart does.
    pub async fn hang_up(&self) {
        self.hang_up.send_replace(());
        // Until the other end has heard of it.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    /// Takes connections from now on; returns the port.
    pub async fn serve(self: &Arc<Self>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Arc::clone(self);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let hung_up = server.hang_up_at.lock().unwrap().is_none();
                if hung_up && server.turn_away.load(Ordering::SeqCst) > 0 {
                    server.turn_away.fetch_sub(1, Ordering::SeqCst);
                    let _ = socket.write_all(b"421 Too many connections.\r\n").await;
                    continue;
                }
                let server = Arc::clone(&server);
                let mut hang_up = server.hang_up.subscribe();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = server.talk(socket) => {}
                        _ = hang_up.changed() => {}
                    }
                });
            }
        });
        port
    }

    /// The name the disk has for `path`, or for where the link there leads.
    fn find(&self, path: &str) -> Option<String> {
        let path = &self.behind(path);
        let files = self.files.lock().unwrap();
        let same = |k: &&String| *k == path || (self.ignores_case && k.to_lowercase() == path.to_lowercase());
        files.keys().find(same).cloned()
    }

    fn behind(&self, path: &str) -> String {
        match self.links.lock().unwrap().get(path) {
            Some(to) if to.starts_with('/') => to.clone(),
            Some(to) => format!("{}/{to}", parent(path).trim_end_matches('/')),
            None => path.to_string(),
        }
    }

    /// The links in a folder, by name.
    fn links_in(&self, dir: &str) -> Vec<(String, String)> {
        let links = self.links.lock().unwrap();
        let of_dir = links.iter().filter(|(path, _)| parent(path) == dir);
        of_dir.map(|(path, to)| (path.rsplit('/').next().unwrap_or_default().to_string(), to.clone())).collect()
    }

    fn is_dir(&self, path: &str) -> bool {
        self.find(path).is_some_and(|p| self.files.lock().unwrap()[&p].is_none())
    }

    fn data(&self, path: &str) -> Option<Vec<u8>> {
        let path = self.find(path)?;
        self.files.lock().unwrap()[&path].clone()
    }

    /// The names in a folder, with the data of those that are files.
    fn inside(&self, dir: &str) -> Vec<(String, Option<Vec<u8>>)> {
        let Some(dir) = self.find(dir) else { return Vec::new() };
        let files = self.files.lock().unwrap();
        let of_dir = files.iter().filter(|(path, _)| *path != "/" && parent(path) == dir);
        of_dir.map(|(path, data)| (path.rsplit('/').next().unwrap_or_default().to_string(), data.clone())).collect()
    }

    fn put(&self, path: &str, data: Vec<u8>) {
        // Written over under the name it has.
        let path = self.find(path).unwrap_or_else(|| self.behind(path));
        self.files.lock().unwrap().insert(path, Some(data));
    }

    /// As most servers rename: what has the new name is replaced.
    fn rename(&self, from: &str, to: &str) {
        let Some(from) = self.find(from) else { return };
        let replaced = self.find(to).filter(|p| *p != from);
        let mut files = self.files.lock().unwrap();
        if let Some(replaced) = replaced {
            files.remove(&replaced);
        }
        let below = format!("{from}/");
        let moved: Vec<String> = files.keys().filter(|k| **k == from || k.starts_with(&below)).cloned().collect();
        for path in moved {
            let data = files.remove(&path).unwrap();
            files.insert(format!("{to}{}", &path[from.len()..]), data);
        }
    }

    /// One control connection.
    async fn talk(&self, socket: TcpStream) -> std::io::Result<()> {
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 Ready\r\n").await?;
        let (mut dir, mut from) = ("/".to_string(), String::new());
        let mut passive: Option<TcpListener> = None;
        while let Some(line) = lines.next_line().await? {
            self.commands.lock().unwrap().push(line.clone());
            if self.hang_up_at.lock().unwrap().take_if(|c| line.starts_with(*c)).is_some() {
                return Ok(());
            }
            let (command, path) = line.split_once(' ').unwrap_or((&line, ""));
            let missing = "550 No such file or directory".to_string();
            let answer = match command {
                "USER" => "331 Password?".into(),
                "PASS" => "230 Welcome".into(),
                "FEAT" if self.mlst.is_some() => "211-Features:\r\n SIZE\r\n MDTM\r\n EPSV\r\n MLST type*;size*;\r\n211 End".into(),
                "FEAT" => "211-Features:\r\n SIZE\r\n MDTM\r\n EPSV\r\n211 End".into(),
                "OPTS" | "TYPE" | "NOOP" => "200 Fine".into(),
                "PWD" => "257 \"/\"".into(),
                "CWD" if self.is_dir(path) => {
                    dir = path.to_string();
                    "250 There".into()
                }
                "SIZE" => self.data(path).map_or(missing, |d| format!("213 {}", d.len())),
                // 1,700,000,000 seconds after 1970, for every file.
                "MDTM" => self.data(path).map_or(missing, |_| "213 20231114221320".into()),
                "DELE" => {
                    let went = self.links.lock().unwrap().remove(path).is_some()
                        || self.data(path).is_some_and(|_| self.find(path).is_some_and(|p| self.files.lock().unwrap().remove(&p).is_some()));
                    if went { "250 Gone".into() } else { missing }
                }
                "MLST" => match (self.mlst, self.find(path)) {
                    (None, _) => "500 Unknown command".into(),
                    (Some(_), _) if self.links.lock().unwrap().contains_key(path) => {
                        format!("250-Listing\r\n type=OS.unix=slink:{}; {path}\r\n250 End", self.links.lock().unwrap()[path])
                    }
                    (Some(words), None) => format!("550 {}", words.replace("PATH", path)),
                    (Some(_), Some(found)) => format!("250-Listing\r\n {} {path}\r\n250 End", facts(&self.data(&found))),
                },
                "EPSV" => {
                    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
                    let port = listener.local_addr()?.port();
                    passive = Some(listener);
                    format!("229 Ready (|||{port}|)")
                }
                "LIST" | "MLSD" if self.is_dir(if command == "MLSD" { path } else { &dir }) => {
                    let entries = self.inside(if command == "MLSD" { path } else { &dir });
                    let line = |(name, data): &(String, Option<Vec<u8>>)| match (command, data) {
                        ("MLSD", _) => format!("{} {name}\r\n", facts(data)),
                        (_, Some(data)) => format!("-rw-r--r-- 1 ftp ftp {} Nov 13 10:05 {name}\r\n", data.len()),
                        (_, None) => format!("drwxr-xr-x 1 ftp ftp 0 Nov 13 10:05 {name}\r\n"),
                    };
                    let link = |(name, to): &(String, String)| match command {
                        "MLSD" => format!("type=OS.unix=slink:{to}; {name}\r\n"),
                        _ => format!("lrwxrwxrwx 1 ftp ftp 9 Nov 13 10:05 {name} -> {to}\r\n"),
                    };
                    let links = self.links_in(if command == "MLSD" { path } else { &dir });
                    let text: String = entries.iter().map(line).chain(links.iter().map(link)).collect();
                    if let Some(listener) = passive.take() {
                        write.write_all(b"150 Coming\r\n").await?;
                        listener.accept().await?.0.write_all(text.as_bytes()).await?;
                    }
                    "226 Done".into()
                }
                "STOR" => {
                    let mut data = Vec::new();
                    if let Some(listener) = passive.take() {
                        write.write_all(b"150 Go on\r\n").await?;
                        listener.accept().await?.0.read_to_end(&mut data).await?;
                    }
                    self.put(path, data);
                    "226 Done".into()
                }
                "RNFR" if self.find(path).is_some() => {
                    from = path.to_string();
                    "350 To what?".into()
                }
                "RNTO" => {
                    self.rename(&from, path);
                    "250 Renamed".into()
                }
                "CWD" | "LIST" | "MLSD" | "RNFR" => missing,
                _ => "502 Not here".into(),
            };
            write.write_all(format!("{answer}\r\n").as_bytes()).await?;
        }
        Ok(())
    }
}

/// MLST's fields for a file or a folder.
fn facts(data: &Option<Vec<u8>>) -> String {
    match data {
        Some(data) => format!("type=file;size={};", data.len()),
        None => "type=dir;".to_string(),
    }
}

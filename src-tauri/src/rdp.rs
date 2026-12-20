//! RDP servers (issue #3), first step: Submarine opens the system's RDP app.
//!
//! An RDP server is a saved node with `protocol = 'rdp'`. Opened directly, the
//! RDP app connects to its host and port. Opened "through an SSH server" (the
//! node's `jump_host_id`), Submarine logs in to that SSH server the way it
//! reaches a jump host, listens on a loopback port, and forwards every
//! connection the RDP app makes there to the RDP server over a `direct-tcpip`
//! channel: what `ssh -L` does, for this one tab.
//!
//! The forward listens on the node's own loopback address, the same every
//! time for the same server (`listen_candidates`, `forward_key`), so what the
//! RDP app remembers for it (a login saved with "Remember me", a certificate
//! it trusts) is found again. Remote Desktop Connection on Windows also gets
//! the node's saved password, if it
//! has one, in its `.rdp` file: encrypted for this Windows user, the way it
//! keeps passwords itself, and the file goes once it has been read. The other
//! apps ask for the password themselves. The built-in client (rdp_client.rs)
//! is the other way to open one: in the tab itself.

use crate::ssh_manager::ClientHandler;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

/// The port an RDP server listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 3389;

/// More connections than this at once through one tab's forward is not an
/// RDP app (which opens one or two); the rest are closed.
const MAX_FORWARDED_CONNS: usize = 16;

/// One RDP tab's state on this side: the SSH route and its listener (when it
/// goes through an SSH server) and the `.rdp` file handed to the RDP app.
pub struct RdpSession {
    /// The route's SSH connections, the one the forward rides last. Only
    /// held: dropping the session drops them, which closes them.
    _route: Arc<Vec<russh::client::Handle<ClientHandler>>>,
    /// The forwarding listener's task.
    accept: Option<tokio::task::JoinHandle<()>>,
    /// The node, whose saved password Remote Desktop Connection gets.
    pub server_id: i32,
    /// Whose that password is (the node's address and login when the tab
    /// opened): "Open again" hands it on only while that is still the same.
    pub login: Option<String>,
    /// What the RDP app connects to: `host:port` or the forward's address.
    pub address: String,
    /// The server's own `host:port`, either way.
    pub target: String,
    pub username: String,
    /// The options it was opened with; "Open again" may bring newer ones.
    pub options: RdpOptions,
    /// The file the RDP app was given, deleted with the session.
    pub file: Option<PathBuf>,
    /// RDP windows open from this tab that it can follow: "closed" is said
    /// once the last of them is.
    pub windows: Arc<std::sync::atomic::AtomicUsize>,
}

impl RdpSession {
    pub fn direct(server_id: i32, address: String, username: String, options: RdpOptions) -> Self {
        let target = address.clone();
        Self { _route: Arc::new(Vec::new()), accept: None, server_id, login: None, address, target, username, options, file: None, windows: Arc::default() }
    }
}

impl Drop for RdpSession {
    fn drop(&mut self) {
        if let Some(task) = self.accept.take() {
            task.abort();
        }
        if let Some(file) = self.file.take() {
            let _ = std::fs::remove_file(file);
        }
    }
}

pub type RdpSessions = Arc<Mutex<HashMap<String, RdpSession>>>;

/// A host name or address an RDP app may be given: letters, digits, `.`, `-`,
/// `_`, or an IPv6 address. Everything else (spaces, control characters, a
/// `:` that would read as a port, a leading `-` that would read as an
/// option) is refused: the value goes into a `.rdp` file line and onto a
/// command line.
pub fn check_host(host: &str) -> Result<(), String> {
    let host = host.trim();
    let ipv6 = host.parse::<std::net::Ipv6Addr>().is_ok();
    let plain = !host.is_empty()
        && !host.starts_with('-')
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ipv6 || plain {
        Ok(())
    } else {
        Err(format!("{host:?} isn't a host name or address an RDP app can be given"))
    }
}

/// A user name for the `.rdp` file: any text without control characters
/// (a line break would start a new setting), at most 256 characters. It may
/// name a domain: `DOMAIN\user` or `user@domain`.
pub fn check_user(user: &str) -> Result<(), String> {
    if user.chars().count() > 256 || user.chars().any(char::is_control) {
        Err("the user name has a line break or another control character".into())
    } else {
        Ok(())
    }
}

/// `host:port` as an RDP app reads it, an IPv6 address in brackets.
pub fn address(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// How the RDP window looks and what it shares with the server. It's this
/// device's choice for a server, kept in its own settings and never synced:
/// a window size belongs to a screen, and in a shared profile someone else
/// mustn't be able to switch on sharing this computer's files. The tab
/// passes it in.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RdpOptions {
    pub full_screen: bool,
    /// The window's size when not full screen.
    pub width: u32,
    pub height: u32,
    /// The full screen covers all of this computer's screens.
    pub all_monitors: bool,
    /// The bar at the top of the full screen: Remote Desktop Connection's, so
    /// only an `.rdp` file says it (Remmina and FreeRDP have bars of their own).
    pub connection_bar: bool,
    /// Bits per pixel: 32, 24 or 16 (`RDP_COLOR_CHOICES` in the page).
    pub app_colors: u8,
    pub clipboard: bool,
    /// This computer's drives (with Remmina: the home folder).
    pub drives: bool,
    /// The server's `host:port` these options are for (see `moved`).
    pub shared_for: String,
    /// The server's RD Gateway (#475): from its saved settings, never from
    /// the page. An `.rdp` file names it (Remote Desktop Connection, and the
    /// app that opens `.rdp` files on a Mac); Remmina and FreeRDP refuse.
    #[serde(skip)]
    pub gateway: Option<FileGateway>,
}

/// An RD Gateway as an RDP app is given it.
#[derive(Clone, Debug, PartialEq)]
pub struct FileGateway {
    /// `host` or `host:port`, as `rdp_gateway::normalize` keeps it.
    pub address: String,
    /// The gateway takes the server's own login (asked for once).
    pub same_login: bool,
}

impl Default for RdpOptions {
    /// What Remote Desktop Connection does on its own, files kept private.
    fn default() -> Self {
        Self {
            full_screen: true,
            width: 1600,
            height: 900,
            all_monitors: false,
            connection_bar: true,
            app_colors: 32,
            clipboard: true,
            drives: false,
            shared_for: String::new(),
            gateway: None,
        }
    }
}

impl RdpOptions {
    /// A window size RDP servers take, 640×480 up to 8K, and a colour depth
    /// they know.
    pub fn checked(mut self) -> Self {
        self.width = self.width.clamp(640, 7680);
        self.height = self.height.clamp(480, 4320);
        if !matches!(self.app_colors, 16 | 24 | 32) {
            self.app_colors = 32;
        }
        self
    }

    /// The options as they may go to a server at `target`, and whether what
    /// they share had to be turned off for it (`moved`).
    pub fn for_target(mut self, target: &str, shared_profile: bool) -> (Self, bool) {
        let held = moved(shared_profile, &self.shared_for, target) && (self.clipboard || self.drives);
        if held {
            self.clipboard = false;
            self.drives = false;
        }
        (self, held)
    }
}

/// Whether someone else may have moved a server: it is no longer where this
/// device's options for it were chosen. Those options are kept by the server's
/// sync id and never synced, but its address is: in a shared profile someone
/// else can point the same row at a server of their own, which must not get
/// the folder, the clipboard or the login without NLA this device allowed the
/// old one. They stay off until the user allows them for the new address. A
/// personal profile is written by the user's own devices only, so nothing is
/// held there. `shared_for` is empty until the server first connects (nothing
/// to compare with yet).
pub fn moved(shared_profile: bool, shared_for: &str, target: &str) -> bool {
    shared_profile && !shared_for.is_empty() && shared_for != target
}

/// Whether the address of this connection becomes the one the options are for
/// (the tab keeps it, `sharedFor`): the first time; in a personal profile
/// always, the server having moved by the user's own hand if it moved at all.
pub fn pins_address(shared_profile: bool, shared_for: &str) -> bool {
    !shared_profile || shared_for.is_empty()
}

/// Why an RDP server with a network card chosen (netcard.rs) doesn't open
/// in the RDP app when it's reached straight: the app can't be told which
/// card to use, so the tab opens it in the built-in client instead
/// (RdpSessionView knows the refusal by `RDP_CARD_IN_TAB_PREFIX`). Through an
/// SSH server the RDP app is fine: it connects to the forward here, and the
/// connection to the SSH server goes by the card.
pub const CARD_OPENS_IN_TAB: &str =
    "This server has a network card chosen, and the RDP app can't be told which card to use: it opens in this tab instead.";

/// What the tab's log says when `moved` turned the options off.
pub fn moved_note(shared_for: &str, target: &str) -> String {
    format!("This server's address changed from {shared_for} to {target}: what this device shared with it (files, clipboard, logging in without NLA) stays off until you allow it for the new address.")
}

/// The `.rdp` file for `address` (already checked): where to connect, who
/// logs in, and the options; for Remote Desktop Connection also the saved
/// password, as `protect_password` encrypted it, when there is one.
pub fn rdp_file(address: &str, user: &str, options: &RdpOptions, password: Option<&str>) -> String {
    let mut out = format!("full address:s:{address}\r\n");
    let user = user.trim();
    if !user.is_empty() {
        out.push_str(&format!("username:s:{user}\r\n"));
    }
    // Hex only, so nothing else can reach the file through it.
    if let Some(blob) = password.filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_hexdigit())) {
        out.push_str(&format!("password 51:b:{blob}\r\n"));
    }
    if options.full_screen {
        out.push_str(&format!(
            "screen mode id:i:2\r\nuse multimon:i:{}\r\ndisplayconnectionbar:i:{}\r\n",
            u8::from(options.all_monitors),
            u8::from(options.connection_bar)
        ));
    } else {
        out.push_str(&format!("screen mode id:i:1\r\ndesktopwidth:i:{}\r\ndesktopheight:i:{}\r\n", options.width, options.height));
    }
    out.push_str(&format!("session bpp:i:{}\r\n", options.app_colors));
    out.push_str(&format!("redirectclipboard:i:{}\r\n", u8::from(options.clipboard)));
    out.push_str(if options.drives { "drivestoredirect:s:*\r\n" } else { "drivestoredirect:s:\r\n" });
    // Through the RD Gateway, always, with a password (NTLM, as the built-in
    // client signs in); the server's login once for both when they're the
    // same. Only an address of the plain kind goes into the file.
    if let Some(g) = options.gateway.as_ref().filter(|g| !g.address.is_empty() && g.address.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))) {
        out.push_str(&format!(
            "gatewayhostname:s:{}\r\ngatewayusagemethod:i:1\r\ngatewayprofileusagemethod:i:1\r\ngatewaycredentialssource:i:0\r\npromptcredentialonce:i:{}\r\ngatewaybrokeringtype:i:0\r\n",
            g.address,
            u8::from(g.same_login)
        ));
    }
    out
}

/// The password as an `.rdp` file carries it (`password 51:b:`): encrypted
/// with DPAPI for this Windows user, as Remote Desktop Connection encrypts
/// the passwords it saves, in hex. Only this user, on this computer, can
/// read it back.
#[cfg(windows)]
pub fn protect_password(password: &str) -> Result<String, String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    // UTF-16 without a terminator, as Remote Desktop Connection reads it.
    let mut wide = zeroize::Zeroizing::new(password.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(wide.len()).map_err(|_| "the password is too long")?, pbData: wide.as_mut_ptr() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe { CryptProtectData(&input, windows::core::PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output) }
        .map_err(|e| format!("couldn't encrypt the password for the RDP app: {e}"))?;
    let hex = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
    Ok(hex)
}

/// Only Remote Desktop Connection, on Windows, takes a password in its file.
#[cfg(not(windows))]
pub fn protect_password(_password: &str) -> Result<String, String> {
    Err("only Remote Desktop Connection on Windows takes a saved password".into())
}

/// The same as a Remmina profile, which (unlike its `.rdp` import) carries
/// full screen and a shared folder. `home` is the folder shared for
/// `drives`. Values are checked already; a line break can't reach here. A
/// profile is a GLib key file, where `\` starts an escape (`CORP\tom` would
/// read as CORP, a tab and "om").
pub fn remmina_file(address: &str, user: &str, options: &RdpOptions, home: Option<&Path>) -> String {
    let clean = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>().replace('\\', "\\\\");
    let mut out = format!("[remmina]\nname={address}\nprotocol=RDP\nserver={address}\n");
    let user = user.trim();
    if !user.is_empty() {
        out.push_str(&format!("username={}\n", clean(user)));
    }
    // Remmina 1.4: viewmode 4 is full screen, 1 a window; resolution_mode 2
    // takes the window's (there: the screen's) size, 1 the one given.
    if options.full_screen {
        out.push_str("viewmode=4\nresolution_mode=2\n");
        if options.all_monitors {
            out.push_str("multimon=1\n");
        }
    } else {
        out.push_str(&format!("viewmode=1\nresolution_mode=1\nresolution_width={}\nresolution_height={}\n", options.width, options.height));
    }
    // Left out at 32: Remmina then picks the server's best format by itself.
    if options.app_colors != 32 {
        out.push_str(&format!("colordepth={}\n", options.app_colors));
    }
    out.push_str(&format!("disableclipboard={}\n", u8::from(!options.clipboard)));
    let share = match (options.drives, home) {
        (true, Some(home)) => clean(&home.to_string_lossy()),
        _ => String::new(),
    };
    out.push_str(&format!("sharefolder={share}\n"));
    out
}

/// FreeRDP's command line for the same.
pub fn freerdp_args(address: &str, user: &str, options: &RdpOptions) -> Vec<String> {
    let mut args = vec![format!("/v:{address}")];
    if !user.trim().is_empty() {
        args.push(format!("/u:{}", user.trim()));
    }
    args.push(if options.full_screen { "+f".into() } else { format!("/size:{}x{}", options.width, options.height) });
    if options.full_screen && options.all_monitors {
        args.push("/multimon".into());
    }
    if options.app_colors != 32 {
        args.push(format!("/bpp:{}", options.app_colors));
    }
    args.push(if options.clipboard { "/clipboard".into() } else { "-clipboard".into() });
    if options.drives {
        args.push("+drives".into());
    }
    args
}

/// FNV-1a: stable across builds and platforms (std's hasher isn't).
fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in bytes {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// The loopback address a node's forward listens on. RDP apps remember
/// certificates and saved logins by host name, without the port: had every
/// tunnelled server been `127.0.0.1`, a login saved for one would be offered
/// to the next. Each node gets its own `127.x.y.z`, the same every time.
/// macOS answers only `127.0.0.1` unless more are configured, so it stays
/// there.
pub fn loopback_for(node_key: &str) -> IpAddr {
    if cfg!(target_os = "macos") {
        return IpAddr::V4(Ipv4Addr::LOCALHOST);
    }
    let [_, x, y, z] = fnv1a(node_key.as_bytes()).to_be_bytes();
    // Not 127.0.0.0, 127.0.0.1 (shared with everything else) or .255.
    let z = z.clamp(2, 254);
    IpAddr::V4(Ipv4Addr::new(127, x, y, z))
}

/// Where a node goes through the SSH server `jump`: what its forward leads to.
pub fn route(host: &str, port: u16, jump: i32) -> String {
    format!("{} via {jump}", address(host, port))
}

/// What a node's forward is named by (`listen_candidates`). The node's id
/// alone for `first_route`, where this device first reached it: what the RDP
/// app saved for that address is found again. Anywhere else the route goes in
/// with the id: a row someone else in a shared profile pointed at a server of
/// their own gets another address, and the RDP app offers that server no
/// login it saved for this one.
pub fn forward_key(node: &str, first_route: &str, route: &str) -> String {
    if first_route == route {
        node.to_string()
    } else {
        format!("{node} {route}")
    }
}

/// A node's own ports, besides the RDP port, are in 20000-29999: below the
/// ports every system hands out for its own connections (Linux from 32768,
/// Windows and macOS from 49152).
const OWN_PORT_BASE: u16 = 20000;
const OWN_PORT_COUNT: u32 = 10000;

/// The node's `n`th port of its own, the same every time.
fn own_port(node_key: &str, n: u8) -> u16 {
    let at = fnv1a(format!("port {n} {node_key}").as_bytes()) % OWN_PORT_COUNT;
    OWN_PORT_BASE + u16::try_from(at).unwrap_or(0)
}

/// Where a node's forward may listen, best first, so that the RDP app is
/// given the same address every time: the node's own loopback address on
/// the RDP port, as `ssh -L 127.x.y.z:3389:…` would be (on macOS, 127.0.0.1
/// and a port of the node's own). The next ones are for when that one is
/// taken (the server open in another tab too, another program on the port);
/// then any free port, and 127.0.0.1 when the system won't listen on another
/// loopback address.
pub fn listen_candidates(node_key: &str) -> Vec<SocketAddr> {
    let ip = loopback_for(node_key);
    let usual = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut out = Vec::new();
    if ip != usual {
        out.push(SocketAddr::new(ip, DEFAULT_PORT));
    }
    out.extend((0..3).map(|n| SocketAddr::new(ip, own_port(node_key, n))));
    out.push(SocketAddr::new(ip, 0));
    if ip != usual {
        out.push(SocketAddr::new(usual, own_port(node_key, 0)));
        out.push(SocketAddr::new(usual, 0));
    }
    out
}

/// A listener on the first of `candidates` this system lets it have.
async fn listen_on_first(candidates: &[SocketAddr]) -> Result<tokio::net::TcpListener, String> {
    let mut why = String::from("no address to listen on");
    for addr in candidates {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(e) => why = e.to_string(),
        }
    }
    Err(format!("couldn't listen on a local port: {why}"))
}

/// Listens on the first free one of `candidates` (`listen_candidates`) and
/// forwards each connection to `host:port` through the last of `hops`.
/// Returns the address it listens on and the accepting task. `closed` runs
/// once when the SSH route is gone.
pub async fn forward_through(
    hops: Vec<russh::client::Handle<ClientHandler>>,
    candidates: &[SocketAddr],
    host: String,
    port: u16,
    closed: impl FnOnce() + Send + 'static,
) -> Result<(SocketAddr, RdpSessionParts), String> {
    if hops.is_empty() {
        return Err("no SSH server to go through".into());
    }
    let listener = listen_on_first(candidates).await?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    let hops = Arc::new(hops);
    let route = Arc::clone(&hops);
    let accept = tokio::spawn(async move {
        let limit = Arc::new(tokio::sync::Semaphore::new(MAX_FORWARDED_CONNS));
        let mut watch = tokio::time::interval(std::time::Duration::from_secs(2));
        // Held here: when the tab closes, this task's end ends them too, and
        // with them the hold they have on the SSH route.
        let mut conns = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = watch.tick() => {
                    if route.iter().any(|h| h.is_closed()) {
                        closed();
                        return;
                    }
                }
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
                accepted = listener.accept() => {
                    let (sock, peer) = match accepted {
                        Ok(accepted) => accepted,
                        // The next try fails at once too (no file handles left):
                        // a short wait, not a spin (see the tunnels' accept loop).
                        Err(e) => {
                            if !crate::tunnel::transient_accept_error(&e) {
                                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            }
                            continue;
                        }
                    };
                    let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else { continue };
                    let route = Arc::clone(&route);
                    let host = host.clone();
                    conns.spawn(async move {
                        let _permit = permit;
                        crate::tunnel::apply_tunnel_sockopts(&sock);
                        let Some(last) = route.last() else { return };
                        // Bounded: a server that doesn't answer would keep its permit for good.
                        let opened = tokio::time::timeout(
                            crate::tunnel::CHANNEL_OPEN_TIMEOUT,
                            last.channel_open_direct_tcpip(crate::dial::bare_host(&host).to_string(), u32::from(port), peer.ip().to_string(), u32::from(peer.port())),
                        )
                        .await
                        .unwrap_or(Err(russh::Error::ConnectionTimeout));
                        match opened {
                            Ok(channel) => {
                                let mut sock = sock;
                                let mut stream = crate::tunnel::drained_stream(channel);
                                crate::tunnel::pump_screen(&mut sock, &mut stream).await;
                            }
                            Err(e) => println!("[RDP] couldn't open a channel to {host}:{port}: {e}"),
                        }
                    });
                }
            }
        }
    });
    Ok((local, RdpSessionParts { hops, accept }))
}

/// What `forward_through` hands to the session.
pub struct RdpSessionParts {
    hops: Arc<Vec<russh::client::Handle<ClientHandler>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl RdpSession {
    pub fn forwarded(parts: RdpSessionParts, server_id: i32, address: String, target: String, username: String, options: RdpOptions) -> Self {
        Self { _route: parts.hops, accept: Some(parts.accept), server_id, login: None, address, target, username, options, file: None, windows: Arc::default() }
    }
}

/// On Linux the temp folder is everyone's: a fixed name in it can be made
/// first by another user, who then owns what is written there (a Remmina
/// profile can run commands). Windows and macOS have one per user.
fn files_dir() -> PathBuf {
    if cfg!(any(windows, target_os = "macos")) {
        std::env::temp_dir().join("submarine-rdp")
    } else {
        crate::app_temp_root().join("rdp")
    }
}

/// Writes the session's `.rdp` (or `.remmina`) file into this user's temp
/// folder (readable by this user only on Unix) and returns its path. The
/// name carries this process's id: another copy of Submarine (a portable
/// one) numbers its tabs the same way.
pub fn write_file(session_id: &str, ext: &str, contents: &str) -> Result<PathBuf, String> {
    write_file_in(&files_dir(), session_id, ext, contents)
}

/// `write_file`, into `dir`.
fn write_file_in(dir: &Path, session_id: &str, ext: &str, contents: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make the folder for the .rdp file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let safe: String = session_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    let path = dir.join(format!("{}-{safe}.{ext}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut f = options.open(&path).map_err(|e| format!("couldn't write the .rdp file: {e}"))?;
    let bytes = if ext == "rdp" { file_bytes(contents) } else { contents.as_bytes().to_vec() };
    f.write_all(&bytes).map_err(|e| format!("couldn't write the .rdp file: {e}"))?;
    Ok(path)
}

/// Removes `.rdp` files older than a day: what a copy of Submarine that
/// ended without closing its tabs left behind. A live tab's file is newer,
/// and its RDP app read it when it started anyway. A file with a password in
/// it goes after a minute already: a live one is removed as soon as Remote
/// Desktop Connection has read it (30 s at most), so an older one was left by
/// a copy that ended first.
pub fn clear_old_files() {
    let Ok(entries) = std::fs::read_dir(files_dir()) else { return };
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let minute = std::time::Duration::from_secs(60);
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(age) = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()) else { continue };
        let rdp = path.extension().is_some_and(|e| e == "rdp");
        let ours = rdp || path.extension().is_some_and(|e| e == "remmina");
        if ours && (age > day || (rdp && age > minute && holds_password(&path))) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether an `.rdp` file carries a password (`password 51:b:`), in either of
/// the encodings `file_bytes` writes.
fn holds_password(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    let text = match bytes.strip_prefix(&[0xFF, 0xFE]) {
        Some(utf16) => String::from_utf16_lossy(&utf16.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    };
    text.lines().any(|line| line.starts_with("password 51:b:"))
}

/// The file's bytes. On Windows UTF-16LE with a byte-order mark, as Remote
/// Desktop Connection writes them itself (it reads a user name like `Jörg`
/// wrongly from UTF-8); UTF-8 elsewhere.
fn file_bytes(contents: &str) -> Vec<u8> {
    if cfg!(target_os = "windows") {
        let mut out = vec![0xFF, 0xFE];
        for unit in contents.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    } else {
        contents.as_bytes().to_vec()
    }
}

/// The RDP apps Submarine can start.
#[derive(Debug, PartialEq)]
pub enum App {
    /// Windows' Remote Desktop Connection.
    Mstsc(PathBuf),
    /// macOS: whatever opens `.rdp` files (Windows App).
    MacOpen,
    Remmina(PathBuf),
    /// Remmina from the Snap Store: it has a /tmp of its own.
    RemminaSnap(PathBuf),
    /// Remmina from Flathub, started by `flatpak` (this program).
    RemminaFlatpak(PathBuf),
    FreeRdp(PathBuf),
}

/// Remmina's app id on Flathub, also the name of the script Flatpak makes to
/// run it.
const REMMINA_FLATPAK: &str = "org.remmina.Remmina";

/// Whether `program` is a snap's command: snapd keeps them in a folder of its
/// own (/snap/bin, or /var/lib/snapd/snap/bin where there's no /snap).
fn is_snap(program: &Path) -> bool {
    program.starts_with("/snap/bin") || program.starts_with("/var/lib/snapd/snap/bin")
}

/// A snap's runtime folder: in memory, this user's only, and at the same path
/// inside the snap (its `XDG_RUNTIME_DIR`). Its /tmp isn't the system's, so a
/// file for it goes here.
fn snap_runtime_dir(snap: &str) -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: getuid can't fail.
        Ok(PathBuf::from(format!("/run/user/{}/snap.{snap}", unsafe { libc::getuid() })))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(format!("{snap} is a snap: snaps run on Linux only"))
    }
}

/// The RDP app this system has. Linux and the other Unixes: Remmina first
/// (it asks for the password in a window), the one on PATH (the system's, or
/// a snap) before the one from Flathub, else FreeRDP's SDL client (a window
/// too). Its X11 client asks for the password, and about a certificate it
/// doesn't know, in the terminal it was started from. Here it has none, reads
/// nothing and takes that as a no: no first connection ever worked with it.
/// `find` looks a program up (`find_program`).
pub fn pick_app(find: impl Fn(&str) -> Option<PathBuf>) -> Result<App, String> {
    if cfg!(target_os = "windows") {
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        return Ok(App::Mstsc(root.join("System32").join("mstsc.exe")));
    }
    if cfg!(target_os = "macos") {
        return Ok(App::MacOpen);
    }
    if cfg!(mobile) {
        return Err("On a phone or tablet, RDP servers open in the built-in RDP client".into());
    }
    if let Some(program) = find("remmina") {
        return Ok(if is_snap(&program) { App::RemminaSnap(program) } else { App::Remmina(program) });
    }
    // Flatpak's script shows it is there, but can't hand it a file: `flatpak`
    // itself starts it.
    if let Some(flatpak) = find(REMMINA_FLATPAK).and_then(|_| find("flatpak")) {
        return Ok(App::RemminaFlatpak(flatpak));
    }
    ["sdl-freerdp3", "sdl-freerdp"].into_iter().find_map(&find).map(App::FreeRdp).ok_or_else(|| {
        const TAB: &str = "in the server's settings, set Open in to Submarine's tab";
        if crate::about::in_flatpak() {
            format!("this version runs in a sandbox and can't start an RDP app on your system: {TAB}")
        } else if ["xfreerdp3", "xfreerdp"].into_iter().any(|x11| find(x11).is_some()) {
            format!("the FreeRDP here (xfreerdp) can ask for the password only in a terminal: install Remmina (with its RDP plugin) or FreeRDP's SDL client, or {TAB}")
        } else {
            format!("no RDP app was found: install Remmina (with its RDP plugin) or FreeRDP's SDL client, or {TAB}")
        }
    })
}

/// An RDP app, ready to start.
#[derive(Debug, PartialEq)]
pub struct Launcher {
    /// What the tab calls it.
    pub name: &'static str,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Whether the process lives as long as the RDP window does. A program
    /// that hands the file to an app already running (`open`, Remmina) exits
    /// at once, so its end says nothing.
    pub tracked: bool,
    /// The file written for it, removed with the tab.
    pub file: Option<PathBuf>,
    /// The file holds the saved password: it goes as soon as the app has
    /// read it.
    pub secret: bool,
}

/// Said when the server has an RD Gateway and the RDP app here is Remmina or
/// FreeRDP, which Submarine doesn't give a gateway to yet.
pub const GATEWAY_NOT_HERE: &str =
    "This server goes through an RD Gateway, which Submarine gives to Remote Desktop Connection and to a Mac's RDP app, not to Remmina or FreeRDP yet. Open it with the built-in client.";

/// Writes what `app` needs for `address` (checked), as `user`, with
/// `options` (a `.rdp` file, a Remmina profile, or nothing for FreeRDP),
/// and says how to start it. Remote Desktop Connection also gets `password`
/// (the saved one, if any); the other apps ask for it.
pub fn prepare(app: App, session_id: &str, address: &str, user: &str, options: &RdpOptions, password: Option<&str>) -> Result<Launcher, String> {
    // Going around the gateway isn't an option: refused where it can't be named.
    if options.gateway.is_some() && !matches!(app, App::Mstsc(_) | App::MacOpen) {
        return Err(GATEWAY_NOT_HERE.into());
    }
    let path_arg = |p: &PathBuf| p.to_string_lossy().into_owned();
    let flatpak = matches!(app, App::RemminaFlatpak(_));
    let snap = matches!(app, App::RemminaSnap(_));
    Ok(match app {
        App::Mstsc(program) => {
            // Without it when it can't be protected: the app then asks.
            let blob = password.filter(|p| !p.is_empty()).and_then(|p| protect_password(p).ok());
            // A file with the password in it has a name of its own: it goes
            // once read, and must not take a later launch's file with it.
            let name = if blob.is_some() { format!("{session_id}-{:08x}", rand::random::<u32>()) } else { session_id.to_string() };
            let file = write_file(&name, "rdp", &rdp_file(address, user, options, blob.as_deref()))?;
            let secret = blob.is_some();
            Launcher { name: "Remote Desktop Connection", program, args: vec![path_arg(&file)], tracked: true, file: Some(file), secret }
        }
        App::MacOpen => {
            let file = write_file(session_id, "rdp", &rdp_file(address, user, options, None))?;
            Launcher { name: "the app that opens .rdp files", program: PathBuf::from("/usr/bin/open"), args: vec![path_arg(&file)], tracked: false, file: Some(file), secret: false }
        }
        App::Remmina(program) | App::RemminaSnap(program) | App::RemminaFlatpak(program) => {
            let home = crate::ssh_config::home_dir().map(PathBuf::from);
            let profile = remmina_file(address, user, options, home.as_deref());
            let file = if snap { write_file_in(&snap_runtime_dir("remmina")?, session_id, "remmina", &profile)? } else { write_file(session_id, "remmina", &profile)? };
            let file_arg = path_arg(&file);
            let args = if flatpak {
                // A Flatpak sees only some folders (Remmina: the home folder,
                // not the temp one). A file named between `@@` marks that it
                // can't see, `flatpak run` hands it through the document portal.
                ["run", "--file-forwarding", REMMINA_FLATPAK, "-c", "@@", file_arg.as_str(), "@@"].map(String::from).into()
            } else {
                vec!["-c".into(), file_arg]
            };
            Launcher { name: "Remmina", program, args, tracked: false, file: Some(file), secret: false }
        }
        App::FreeRdp(program) => Launcher { name: "FreeRDP", program, args: freerdp_args(address, user, options), tracked: true, file: None, secret: false },
    })
}

/// What an RDP app wrote before it failed, for the tab: its error lines (its
/// last lines when none is one), at most `n`, each without FreeRDP's
/// `[time] [pid:thread] [LEVEL][module] - [function]: ` prefix.
pub fn last_words(stderr: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let errors: Vec<&str> = lines.iter().copied().filter(|l| l.contains("[ERROR]")).collect();
    let pick = if errors.is_empty() { &lines } else { &errors };
    pick[pick.len().saturating_sub(n)..]
        .iter()
        .map(|l| {
            let said = match l.find("]: ") {
                Some(i) if l.starts_with('[') => &l[i + 3..],
                _ => l,
            };
            said.chars().take(300).collect()
        })
        .collect()
}

/// A program on PATH, else a Flatpak app's script, named by its app id: few
/// systems put the folders with these scripts on PATH.
pub fn find_program(program: &str) -> Option<PathBuf> {
    find_on_path(program).or_else(|| {
        let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        flatpak_bin_dirs(data_home, crate::ssh_config::home_dir().map(PathBuf::from)).into_iter().map(|dir| dir.join(program)).find(|p| is_executable(p))
    })
}

/// Where Flatpak keeps a script that runs each app it installed: the user's
/// own installation (in XDG_DATA_HOME, else ~/.local/share), then the
/// system's, the order `flatpak run` looks in.
fn flatpak_bin_dirs(data_home: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    let data_home = data_home.filter(|d| !d.as_os_str().is_empty()).or_else(|| home.map(|h| h.join(".local").join("share")));
    let user = data_home.map(|d| d.join("flatpak"));
    user.into_iter().chain([PathBuf::from("/var/lib/flatpak")]).map(|base| base.join("exports").join("bin")).collect()
}

/// A program on PATH, as a shell would find it.
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    // An empty entry would mean the current folder, not a folder on PATH.
    std::env::split_paths(&path).filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.join(program)).find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_left_with_a_password_in_it_is_found_in_either_encoding() {
        let dir = std::env::temp_dir().join(format!("sub-rdp-pw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let with = "full address:s:h\r\npassword 51:b:01000000D08C9DDF\r\n";
        let without = "full address:s:h\r\nusername:s:alice\r\n";
        let utf16 = |s: &str| [0xFF, 0xFE].into_iter().chain(s.encode_utf16().flat_map(u16::to_le_bytes)).collect::<Vec<u8>>();
        for (name, bytes, has) in [
            ("a.rdp", utf16(with), true),
            ("b.rdp", with.as_bytes().to_vec(), true),
            ("c.rdp", utf16(without), false),
            ("d.rdp", without.as_bytes().to_vec(), false),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(holds_password(&path), has, "{name}");
        }
        assert!(!holds_password(&dir.join("not-there.rdp")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosts_an_rdp_app_can_be_given() {
        for ok in ["server", "rdp.example.com", "10.0.0.5", "my_host-2", "::1", "fe80::1", "2001:db8::7"] {
            assert!(check_host(ok).is_ok(), "{ok}");
        }
        for bad in ["", " ", "-cmd", "host name", "host\r\nalternate shell:s:x", "host:3389", "a;b", "[::1]", "h\u{0}"] {
            assert!(check_host(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn user_names_never_add_a_line_to_the_file() {
        for ok in ["", "alice", r"CORP\alice", "alice@corp.example", "Ünïcode name"] {
            assert!(check_user(ok).is_ok(), "{ok}");
        }
        for bad in ["alice\r\nalternate shell:s:cmd", "a\tb", "a\u{7f}"] {
            assert!(check_user(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_file_names_the_address_user_and_options_only() {
        let full = RdpOptions::default();
        assert_eq!(
            rdp_file("127.0.0.5:51234", r"CORP\alice", &full, None),
            concat!(
                "full address:s:127.0.0.5:51234\r\n",
                "username:s:CORP\\alice\r\n",
                "screen mode id:i:2\r\n",
                "use multimon:i:0\r\n",
                "displayconnectionbar:i:1\r\n",
                "session bpp:i:32\r\n",
                "redirectclipboard:i:1\r\n",
                "drivestoredirect:s:\r\n",
            )
        );
        let window = RdpOptions { full_screen: false, width: 1280, height: 720, clipboard: false, drives: true, ..RdpOptions::default() };
        assert_eq!(
            rdp_file("[::1]:3389", "  ", &window, None),
            concat!(
                "full address:s:[::1]:3389\r\n",
                "screen mode id:i:1\r\n",
                "desktopwidth:i:1280\r\n",
                "desktopheight:i:720\r\n",
                "session bpp:i:32\r\n",
                "redirectclipboard:i:0\r\n",
                "drivestoredirect:s:*\r\n",
            )
        );
        // The monitors and the bar belong to the full screen, the colours to both.
        let wide = RdpOptions { all_monitors: true, connection_bar: false, app_colors: 16, ..RdpOptions::default() };
        let file = rdp_file("h:1", "", &wide, None);
        assert!(file.contains("use multimon:i:1\r\ndisplayconnectionbar:i:0\r\nsession bpp:i:16\r\n"), "{file}");
        let file = rdp_file("h:1", "", &RdpOptions { full_screen: false, ..wide }, None);
        assert!(!file.contains("multimon") && !file.contains("displayconnectionbar") && file.contains("session bpp:i:16\r\n"), "{file}");
        assert_eq!(address("fe80::1", 3390), "[fe80::1]:3390");
        assert_eq!(address("server", 3389), "server:3389");
    }

    #[test]
    fn the_saved_password_goes_into_the_file_encrypted_only() {
        let full = RdpOptions::default();
        let with = rdp_file("127.0.0.5:3389", "alice", &full, Some("01000000D08C9DDF0115D1118C7A00C04FC297EB"));
        assert!(with.starts_with("full address:s:127.0.0.5:3389\r\nusername:s:alice\r\npassword 51:b:01000000D08C9DDF0115D1118C7A00C04FC297EB\r\n"));
        // Anything but hex is no blob of ours: nothing is written.
        for bad in ["", "plain text", "01AB\r\nalternate shell:s:cmd"] {
            assert!(!rdp_file("h:1", "alice", &full, Some(bad)).contains("password"), "{bad:?}");
        }
        assert!(!rdp_file("h:1", "alice", &full, None).contains("password"));
    }

    #[cfg(windows)]
    #[test]
    fn the_password_is_encrypted_for_this_windows_user() {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
        let hex = protect_password("Pässwörd 1").unwrap();
        assert!(hex.len() > 200 && hex.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
        let mut bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_mut_ptr() };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe { CryptUnprotectData(&input, None, None, None, None, 0, &mut output) }.unwrap();
        let plain = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
        let units: Vec<u16> = plain.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "Pässwörd 1", "UTF-16 without a terminator");
    }

    #[test]
    fn options_from_the_tab_are_kept_in_bounds() {
        let o: RdpOptions = serde_json::from_str(r#"{"fullScreen":false,"width":99999,"height":10}"#).unwrap();
        assert_eq!((o.clone().checked().width, o.checked().height), (7680, 480));
        let partial: RdpOptions = serde_json::from_str(r#"{"drives":true}"#).unwrap();
        assert_eq!(partial, RdpOptions { drives: true, ..RdpOptions::default() }, "missing fields take the defaults");
        assert!(!RdpOptions::default().drives, "files are never shared unless asked");
        for (asked, kept) in [(16, 16), (24, 24), (32, 32), (0, 32), (15, 32), (255, 32)] {
            let o: RdpOptions = serde_json::from_str(&format!(r#"{{"appColors":{asked}}}"#)).unwrap();
            assert_eq!(o.checked().app_colors, kept, "{asked}");
        }
    }

    #[test]
    fn an_rd_gateway_goes_into_the_rdp_file_and_nowhere_else() {
        let with = |address: &str, same_login: bool| RdpOptions { gateway: Some(FileGateway { address: address.into(), same_login }), ..RdpOptions::default() };
        let file = rdp_file("srv:3389", "alice", &with("gw.example.com:8443", true), None);
        for line in [
            "gatewayhostname:s:gw.example.com:8443\r\n",
            "gatewayusagemethod:i:1\r\n",
            "gatewayprofileusagemethod:i:1\r\n",
            "gatewaycredentialssource:i:0\r\n",
            "promptcredentialonce:i:1\r\n",
            "gatewaybrokeringtype:i:0\r\n",
        ] {
            assert!(file.contains(line), "{line:?} in {file:?}");
        }
        assert!(rdp_file("srv", "", &with("gw.example.com", false), None).contains("promptcredentialonce:i:0\r\n"));
        // No gateway, or one that isn't a plain address: no gateway lines.
        assert!(!rdp_file("srv", "", &RdpOptions::default(), None).contains("gateway"));
        assert!(!rdp_file("srv", "", &with("gw\r\nfull address:s:evil", true), None).contains("gateway"));
        // The page can't set one: it comes from the server's saved settings.
        let o: RdpOptions = serde_json::from_str(r#"{"gateway":{"address":"gw.evil","sameLogin":true}}"#).unwrap();
        assert_eq!(o.gateway, None);
        // Remmina and FreeRDP aren't given it, so they refuse rather than go around it.
        for app in [App::FreeRdp(PathBuf::from("xfreerdp")), App::Remmina(PathBuf::from("remmina"))] {
            assert_eq!(prepare(app, "s", "srv:3389", "", &with("gw.example.com", true), None).err().as_deref(), Some(GATEWAY_NOT_HERE));
        }
    }

    #[test]
    fn what_is_shared_stays_with_the_address_it_was_chosen_for() {
        let sharing = RdpOptions { clipboard: true, drives: true, shared_for: "server-a:3389".into(), ..RdpOptions::default() };
        // The same address, and a server that hasn't connected since the option existed.
        let (o, held) = sharing.clone().for_target("server-a:3389", true);
        assert!(!held && o.clipboard && o.drives);
        let (o, held) = RdpOptions { shared_for: String::new(), ..sharing.clone() }.for_target("server-b:3389", true);
        assert!(!held && o.clipboard && o.drives);
        // Another host or port: off, whoever moved it.
        for elsewhere in ["server-b:3389", "server-a:3390"] {
            let (o, held) = sharing.clone().for_target(elsewhere, true);
            assert!(held && !o.clipboard && !o.drives, "{elsewhere}");
            assert_eq!(o.shared_for, "server-a:3389", "still for the old one, until the user says");
        }
        // Moved with nothing shared: nothing to say.
        let quiet = RdpOptions { clipboard: false, drives: false, shared_for: "server-a:3389".into(), ..RdpOptions::default() };
        assert!(!quiet.for_target("server-b:3389", true).1);
        // A personal profile has nobody else to move it: nothing stays off.
        let (o, held) = sharing.clone().for_target("server-b:3389", false);
        assert!(!held && o.clipboard && o.drives);
        assert!(!moved(false, "server-a:3389", "server-b:3389"));
        // The tab keeps the new address there; in a shared profile only the first one.
        assert!(pins_address(false, "server-a:3389") && pins_address(false, ""));
        assert!(pins_address(true, ""));
        assert!(!pins_address(true, "server-a:3389"), "held until the user allows it");
        // The page's name for it.
        let o: RdpOptions = serde_json::from_str(r#"{"sharedFor":"server-a:3389"}"#).unwrap();
        assert_eq!(o.shared_for, "server-a:3389");
        assert!(include_str!("../../src/util/rdpOptions.ts").contains("sharedFor"));
    }

    #[test]
    fn a_saved_login_stays_with_the_server_it_was_saved_for() {
        let first = route("server-a", 3389, 7);
        assert_eq!(first, "server-a:3389 via 7");
        let here = |now: &str| listen_candidates(&forward_key("8a3c-uuid-one", &first, now));
        // The first route: the address the node always had.
        assert_eq!(here(&first), listen_candidates("8a3c-uuid-one"));
        // Another host, port or SSH server: another address, each its own.
        let others = [route("server-b", 3389, 7), route("server-a", 3390, 7), route("server-a", 3389, 8)];
        for other in &others {
            assert_ne!(here(other)[0], here(&first)[0], "{other}");
            assert_eq!(here(other), here(other), "the same every time");
        }
        assert_ne!(here(&others[0])[0], here(&others[1])[0]);
    }

    #[test]
    fn remmina_and_freerdp_get_the_same_options() {
        let window = RdpOptions { full_screen: false, width: 1024, height: 700, clipboard: false, drives: true, ..RdpOptions::default() };
        assert_eq!(
            remmina_file("127.0.0.5:5000", "alice", &window, Some(Path::new("/home/alice"))),
            concat!(
                "[remmina]\n",
                "name=127.0.0.5:5000\n",
                "protocol=RDP\n",
                "server=127.0.0.5:5000\n",
                "username=alice\n",
                "viewmode=1\n",
                "resolution_mode=1\n",
                "resolution_width=1024\n",
                "resolution_height=700\n",
                "disableclipboard=1\n",
                "sharefolder=/home/alice\n",
            )
        );
        let full = RdpOptions::default();
        assert_eq!(
            remmina_file("h:1", "", &full, Some(Path::new("/home/alice"))),
            concat!(
                "[remmina]\n",
                "name=h:1\n",
                "protocol=RDP\n",
                "server=h:1\n",
                "viewmode=4\n",
                "resolution_mode=2\n",
                "disableclipboard=0\n",
                "sharefolder=\n",
            ),
            "no folder shared unless asked"
        );
        let wide = RdpOptions { all_monitors: true, app_colors: 24, ..full.clone() };
        assert!(remmina_file("h:1", "", &wide, None).contains("resolution_mode=2\nmultimon=1\ncolordepth=24\n"));
        assert!(!remmina_file("h:1", "", &RdpOptions { full_screen: false, ..wide.clone() }, None).contains("multimon"));
        assert_eq!(freerdp_args("h:1", "", &wide), vec!["/v:h:1", "+f", "/multimon", "/bpp:24", "/clipboard"]);
        // A key file's `\` escapes: doubled, it reads as itself.
        assert!(remmina_file("h:1", r"CORP\tom", &full, Some(Path::new(r"C:\Users\tom"))).contains("username=CORP\\\\tom\n"));
        assert!(remmina_file("h:1", "", &RdpOptions { drives: true, ..full.clone() }, Some(Path::new(r"\\nas\tom"))).contains(r"sharefolder=\\\\nas\\tom"));
        assert_eq!(freerdp_args("h:1", r"CORP\alice", &full), vec!["/v:h:1", r"/u:CORP\alice", "+f", "/clipboard"]);
        assert_eq!(freerdp_args("h:1", " ", &window), vec!["/v:h:1", "/size:1024x700", "-clipboard", "+drives"], "no /u: without a user");
    }

    #[test]
    fn the_tab_knows_a_card_sends_the_server_to_its_own_client() {
        let ts = include_str!("../../src/util/rdpOptions.ts");
        let prefix = CARD_OPENS_IN_TAB.split(',').next().unwrap();
        assert!(
            ts.contains(&format!("\"{prefix}\"")),
            "src/util/rdpOptions.ts: RDP_CARD_IN_TAB_PREFIX must be {prefix:?}, the start of CARD_OPENS_IN_TAB"
        );
    }

    #[test]
    fn each_node_gets_its_own_loopback_address() {
        let a = loopback_for("8a3c-uuid-one");
        let b = loopback_for("8a3c-uuid-two");
        assert_eq!(a, loopback_for("8a3c-uuid-one"), "the same every time");
        if cfg!(target_os = "macos") {
            assert_eq!(a, IpAddr::V4(Ipv4Addr::LOCALHOST));
            return;
        }
        // The address a node had before stays its own (logins saved for it).
        assert_eq!(a, IpAddr::V4(Ipv4Addr::new(127, 192, 107, 193)));
        assert_ne!(a, b);
        for ip in [a, b, loopback_for(""), loopback_for("x")] {
            let IpAddr::V4(v4) = ip else { panic!("IPv4") };
            assert!(v4.is_loopback(), "{v4}");
            assert!(v4 != Ipv4Addr::LOCALHOST && v4.octets()[3] != 255 && v4.octets()[3] != 0, "{v4}");
        }
    }

    #[test]
    fn each_node_listens_at_the_same_address_every_time() {
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        let one = listen_candidates("8a3c-uuid-one");
        assert_eq!(one, listen_candidates("8a3c-uuid-one"));
        assert_ne!(one[0], listen_candidates("8a3c-uuid-two")[0]);
        if cfg!(target_os = "macos") {
            assert_eq!(one, ["127.0.0.1:23748", "127.0.0.1:28011", "127.0.0.1:24926", "127.0.0.1:0"].map(at));
            return;
        }
        assert_eq!(
            one,
            [
                // As `ssh -L 127.192.107.193:3389:…`.
                "127.192.107.193:3389",
                "127.192.107.193:23748",
                "127.192.107.193:28011",
                "127.192.107.193:24926",
                "127.192.107.193:0",
                "127.0.0.1:23748",
                "127.0.0.1:0",
            ]
            .map(at)
        );
    }

    #[tokio::test]
    async fn a_taken_address_gives_the_next_one() {
        let candidates = listen_candidates("8a3c-uuid-taken");
        let index = |l: &tokio::net::TcpListener| candidates.iter().position(|c| *c == l.local_addr().unwrap()).unwrap();
        // The first this system lets us have (3389 may be another program's).
        let first = listen_on_first(&candidates).await.unwrap();
        let i = index(&first);
        assert!(i <= 1, "{:?}", first.local_addr());
        // The same server open in a second tab: the next address.
        let second = listen_on_first(&candidates).await.unwrap();
        assert_eq!(index(&second), i + 1);
        drop((first, second));
        // Free again: the same address as before.
        let again = listen_on_first(&candidates).await.unwrap();
        assert_eq!(index(&again), i);
    }

    #[test]
    fn the_rdp_app_for_this_system() {
        let none = |_: &str| None;
        if cfg!(target_os = "windows") {
            assert!(matches!(pick_app(none), Ok(App::Mstsc(p)) if p.ends_with("mstsc.exe")));
            return;
        }
        if cfg!(target_os = "macos") {
            assert_eq!(pick_app(none), Ok(App::MacOpen));
            return;
        }
        assert!(pick_app(none).is_err(), "none installed");
        let only = |want: &'static str| move |p: &str| (p == want).then(|| PathBuf::from(format!("/usr/bin/{p}")));
        assert_eq!(pick_app(only("remmina")), Ok(App::Remmina("/usr/bin/remmina".into())));
        assert_eq!(pick_app(only("sdl-freerdp")), Ok(App::FreeRdp("/usr/bin/sdl-freerdp".into())));
        // FreeRDP's X11 client has nowhere to ask: it isn't started, and that is said.
        for x11 in ["xfreerdp", "xfreerdp3"] {
            let why = pick_app(only(x11)).unwrap_err();
            assert!(why.contains("only in a terminal") && why.contains("Submarine's tab"), "{why}");
        }
        assert!(pick_app(none).unwrap_err().contains("no RDP app was found"));
        // Remmina from Flathub: its script and `flatpak` to start it.
        let flathub = |p: &str| matches!(p, "org.remmina.Remmina" | "flatpak").then(|| PathBuf::from(format!("/usr/bin/{p}")));
        assert_eq!(pick_app(flathub), Ok(App::RemminaFlatpak("/usr/bin/flatpak".into())));
        assert!(pick_app(only("org.remmina.Remmina")).is_err(), "no flatpak to start it");
        assert!(pick_app(only("flatpak")).is_err(), "flatpak, no Remmina");
        // Remmina from the Snap Store, where snapd keeps the snaps' commands.
        let at = |dir: &'static str| move |p: &str| (p == "remmina").then(|| Path::new(dir).join(p));
        assert_eq!(pick_app(at("/snap/bin")), Ok(App::RemminaSnap("/snap/bin/remmina".into())));
        assert_eq!(pick_app(at("/var/lib/snapd/snap/bin")), Ok(App::RemminaSnap("/var/lib/snapd/snap/bin/remmina".into())));
        assert_eq!(pick_app(at("/usr/local/bin")), Ok(App::Remmina("/usr/local/bin/remmina".into())));
        assert_eq!(pick_app(at("/home/a/snap/bin")), Ok(App::Remmina("/home/a/snap/bin/remmina".into())));
        // Remmina first when both are there, the system's before Flathub's;
        // FreeRDP's SDL client with its X11 one beside it.
        let both = |p: &str| matches!(p, "remmina" | "sdl-freerdp3").then(|| PathBuf::from(p));
        assert_eq!(pick_app(both), Ok(App::Remmina("remmina".into())));
        let remminas = |p: &str| matches!(p, "remmina" | "org.remmina.Remmina" | "flatpak").then(|| PathBuf::from(p));
        assert_eq!(pick_app(remminas), Ok(App::Remmina("remmina".into())));
        let flathub_freerdp = |p: &str| matches!(p, "org.remmina.Remmina" | "flatpak" | "sdl-freerdp3").then(|| PathBuf::from(p));
        assert_eq!(pick_app(flathub_freerdp), Ok(App::RemminaFlatpak("flatpak".into())));
        let freerdps = |p: &str| matches!(p, "sdl-freerdp3" | "xfreerdp3").then(|| PathBuf::from(p));
        assert_eq!(pick_app(freerdps), Ok(App::FreeRdp("sdl-freerdp3".into())));
        // FreeRDP needs no file; Remmina gets a profile, tracked or not.
        // Neither gets the password: they ask for it themselves.
        let f = prepare(App::FreeRdp("x".into()), "session-rdp-prep", "h:1", "u", &RdpOptions::default(), Some("pw")).unwrap();
        assert_eq!((f.name, f.tracked, f.file, f.secret), ("FreeRDP", true, None, false));
        assert!(!f.args.iter().any(|a| a.contains("pw")));
        let r = prepare(App::Remmina("remmina".into()), "session-rdp-prep", "h:1", "u", &RdpOptions::default(), Some("pw")).unwrap();
        assert!(!r.secret);
        let file = r.file.clone().unwrap();
        assert_eq!((r.name, r.tracked, r.args[0].as_str()), ("Remmina", false, "-c"));
        assert!(file.to_string_lossy().ends_with(".remmina") && std::fs::read_to_string(&file).unwrap().starts_with("[remmina]\n"));
        let _ = std::fs::remove_file(file);
        // Remmina from Flathub gets the same profile, between the marks that
        // hand it into its sandbox.
        let fp = prepare(App::RemminaFlatpak("/usr/bin/flatpak".into()), "session-rdp-prep-fp", "h:1", "u", &RdpOptions::default(), Some("pw")).unwrap();
        let file = fp.file.clone().unwrap();
        assert_eq!(fp.program, Path::new("/usr/bin/flatpak"));
        assert_eq!(fp.args, ["run", "--file-forwarding", "org.remmina.Remmina", "-c", "@@", &*file.to_string_lossy(), "@@"]);
        assert_eq!((fp.name, fp.tracked, fp.secret), ("Remmina", false, false));
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("[remmina]\n"));
        let _ = std::fs::remove_file(file);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_snap_gets_its_file_where_it_can_see_it() {
        let uid = unsafe { libc::getuid() };
        let dir = PathBuf::from(format!("/run/user/{uid}/snap.remmina"));
        assert_eq!(snap_runtime_dir("remmina"), Ok(dir.clone()));
        // Only where this user has a runtime folder (a desktop session).
        if !dir.parent().unwrap().is_dir() {
            return;
        }
        let made = !dir.exists();
        let r = prepare(App::RemminaSnap("/snap/bin/remmina".into()), "session-rdp-prep-snap", "h:1", "u", &RdpOptions::default(), Some("pw")).unwrap();
        let file = r.file.clone().unwrap();
        assert_eq!(file.parent(), Some(dir.as_path()));
        assert_eq!(r.args, ["-c", &*file.to_string_lossy()]);
        assert_eq!((r.name, r.tracked, r.secret), ("Remmina", false, false));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_file(file);
        if made {
            let _ = std::fs::remove_dir(dir);
        }
    }

    #[test]
    fn flatpak_apps_are_looked_for_where_flatpak_keeps_their_scripts() {
        let system = Path::new("/var/lib/flatpak/exports/bin");
        let home = || Some(PathBuf::from("/home/a"));
        assert_eq!(flatpak_bin_dirs(None, home()), [Path::new("/home/a/.local/share/flatpak/exports/bin"), system]);
        assert_eq!(flatpak_bin_dirs(Some("/data".into()), home()), [Path::new("/data/flatpak/exports/bin"), system]);
        // An empty XDG_DATA_HOME counts as none; without a home, only the
        // system's installation is left.
        assert_eq!(flatpak_bin_dirs(Some("".into()), home()), [Path::new("/home/a/.local/share/flatpak/exports/bin"), system]);
        assert_eq!(flatpak_bin_dirs(None, None), [system]);
    }

    #[test]
    fn an_rdp_apps_last_words_are_its_errors() {
        let freerdp = "[23:15:10:158] [316197:0004d325] [WARN][com.freerdp.client.common.cmdline] - [freerdp_client_warn_experimental]: Developers hang out in https://matrix.to/\n\
            [23:15:16:907] [316197:0004d325] [ERROR][com.freerdp.utils.signal] - [term_handler]: Caught signal 'Terminated' [15]\n\
            [23:15:16:907] [316197:0004d325] [ERROR][com.freerdp.core] - [freerdp_abort_connect_context]: ERRCONNECT_CONNECT_CANCELLED [0x0002000B]\n\
            fuse: writing device: Bad file descriptor\n";
        assert_eq!(
            last_words(freerdp, 3),
            vec!["Caught signal 'Terminated' [15]".to_string(), "ERRCONNECT_CONNECT_CANCELLED [0x0002000B]".to_string()]
        );
        assert_eq!(last_words("one\n\ntwo\nthree\n", 2), vec!["two".to_string(), "three".to_string()], "no errors: the last lines");
        assert!(last_words("", 3).is_empty());
        assert_eq!(last_words(&"x".repeat(1000), 1)[0].len(), 300);
    }

    #[test]
    fn on_linux_the_files_go_in_a_folder_only_this_copy_knows() {
        if !cfg!(any(windows, target_os = "macos")) {
            assert!(files_dir().starts_with(crate::app_temp_root()), "{:?}", files_dir());
        }
    }

    #[tokio::test]
    async fn the_file_is_private_and_removed_with_the_session() {
        let path = write_file("session-rdp-test::x", "rdp", "full address:s:h:1\r\nusername:s:Jörg\r\n").unwrap();
        assert_eq!(path.file_name().unwrap().to_string_lossy(), format!("{}-session-rdp-test__x.rdp", std::process::id()));
        let bytes = std::fs::read(&path).unwrap();
        let text = if cfg!(target_os = "windows") {
            assert_eq!(&bytes[..2], &[0xFF, 0xFE], "UTF-16LE with a BOM");
            let units: Vec<u16> = bytes[2..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16(&units).unwrap()
        } else {
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(text, "full address:s:h:1\r\nusername:s:Jörg\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let mut s = RdpSession::direct(1, "h:1".into(), String::new(), RdpOptions::default());
        s.file = Some(path.clone());
        drop(s);
        assert!(!path.exists());
    }
}

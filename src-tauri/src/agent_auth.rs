//! ssh-agent authentication (#2, #10).
//!
//! Looks for an ssh-agent running on this device and offers the keys it holds
//! during public-key authentication, with the agent producing every signature,
//! so private keys never leave it. That covers smartcards and hardware tokens
//! (PIV, OpenPGP, FIDO `sk-*` keys) and OpenSSH certificates held by the agent.
//!
//! Device-local only: nothing about the agent is stored in a profile or synced,
//! and the agent is only ever asked to sign this client's own login. Agent
//! forwarding is never requested, and agent channels a server tries to open are
//! refused (`ClientHandler::server_channel_open_agent_forward`).
//!
//! Which agent: `IdentityAgent` in `~/.ssh/config` when it applies to the host
//! (see `find_agent_for`), otherwise the first one found (`find_agent`). That
//! covers password managers' agents (1Password, Bitwarden): on Windows they
//! take the OpenSSH agent's pipe, elsewhere they're found at their sockets.
//!
//! A server can also be set to log in with the agent's keys (auth type
//! `agent`): then the agent is used whatever the device's setting says.
//!
//! The node's own credentials are tried exactly as before. The agent is used
//! only (a) where a passphrase or password would otherwise have to be asked
//! for, (b) after the node's own key was turned down, and (c) for a security
//! key the node or `~/.ssh/config` names, whose file can't sign. See the
//! callers in lib.rs. Monitoring uses it only for a node with no saved
//! password or key, and never offers a security key there (see monitor.rs).

use std::time::Duration;

use russh::client::{self, AuthResult};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::agent::AgentIdentity;
use russh::keys::{Algorithm, HashAlg, PublicKey};
use russh::{AgentAuthError, MethodKind, MethodSet, Signer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// How long an agent may take to answer while we look for one (connect and
/// list its keys). A missing agent fails at once; this only bounds a hung one.
const AGENT_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// How long one key offer may take, signature included. Generous: the agent
/// may be waiting for a PIN or a touch on a hardware key.
pub(crate) const AGENT_SIGN_TIMEOUT: Duration = Duration::from_secs(120);

/// Agent keys offered per connection. Each key the server turns down counts
/// against its `MaxAuthTries` (6 by default), so three leaves room for the
/// password prompt that may follow (up to three tries).
pub(crate) const AGENT_MAX_ATTEMPTS: usize = 3;

/// The same for a server set to log in with an ssh-agent's keys. Nothing else
/// is meant to follow there, so the tries are the keys', but for one: with
/// three, the fourth key of an agent was never offered, where `ssh` gets to it.
pub(crate) const AGENT_SERVER_ATTEMPTS: usize = 5;

type AgentConn = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

/// A FIDO security key. Its private key file holds only a handle: the device
/// itself signs, so such a key can be used through an agent and not from a file.
pub(crate) fn is_security_key(algorithm: &Algorithm) -> bool {
    matches!(algorithm, Algorithm::SkEd25519 | Algorithm::SkEcdsaSha2NistP256)
}

/// The agent, with a note at the moment it's asked to sign. An agent says nothing
/// while a security key waits for a touch or a PIN. Not earlier than this: a key
/// the server doesn't know gets no signature, so it asks for no touch.
struct NoteWhenAsked<'a, S, F> {
    agent: &'a mut S,
    note: F,
    asked: bool,
}

impl<S: Signer + Send, F: FnMut() + Send> Signer for NoteWhenAsked<'_, S, F> {
    type Error = S::Error;

    fn auth_sign(
        &mut self,
        key: &AgentIdentity,
        hash_alg: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        self.asked = true;
        (self.note)();
        self.agent.auth_sign(key, hash_alg, to_sign)
    }
}

/// A connected agent and the keys it holds, for one login.
pub(crate) struct AgentSession {
    client: AgentConn,
    identities: Vec<AgentIdentity>,
    /// Where the agent was found, for the connect log.
    pub(crate) source: &'static str,
    /// Wire blobs of the keys already offered on this connection, by any route
    /// (the node's own key file included), so none is offered twice.
    offered: Vec<Vec<u8>>,
    /// Tries used up so far on this connection, and how many there are.
    attempts: usize,
    budget: usize,
    /// Keys the agent lists that can't be read here (`list_identities`).
    pub(crate) unreadable: usize,
}

/// The keys the agent on `stream` lists, and how many more that can't be read
/// here (an Ed448 key in Pageant, say). russh gives up on the whole list at
/// the first of those, or at a comment in an old Windows code page, and the
/// agent then counted as one that holds no key at all. Each key is read by
/// russh on its own here.
async fn list_identities<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> Result<(Vec<AgentIdentity>, usize), russh::keys::Error> {
    use russh::keys::Error;
    const REQUEST_IDENTITIES: u8 = 11;
    const IDENTITIES_ANSWER: u8 = 12;
    /// As OpenSSH's own client: longer isn't an agent's answer.
    const MAX_ANSWER: u32 = 256 * 1024;
    fn text<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (len, after) = rest.split_first_chunk::<4>()?;
        let (text, after) = after.split_at_checked(u32::from_be_bytes(*len) as usize)?;
        *rest = after;
        Some(text)
    }
    stream.write_all(&[0, 0, 0, 1, REQUEST_IDENTITIES]).await?;
    stream.flush().await?;
    let len = stream.read_u32().await?;
    if len == 0 || len > MAX_ANSWER {
        return Err(Error::AgentProtocolError);
    }
    let mut answer = vec![0u8; len as usize];
    stream.read_exact(&mut answer).await?;
    let Some((&IDENTITIES_ANSWER, mut rest)) = answer.split_first() else { return Ok((Vec::new(), 0)) };
    let Some((_count, entries)) = rest.split_first_chunk::<4>() else { return Err(Error::AgentProtocolError) };
    rest = entries;
    let (mut found, mut unreadable) = (Vec::new(), 0);
    while !rest.is_empty() {
        let (Some(blob), Some(comment)) = (text(&mut rest), text(&mut rest)) else { return Err(Error::AgentProtocolError) };
        let comment = String::from_utf8_lossy(comment);
        let mut alone = vec![IDENTITIES_ANSWER, 0, 0, 0, 1];
        for part in [blob, comment.as_bytes()] {
            alone.extend((part.len() as u32).to_be_bytes());
            alone.extend(part);
        }
        let said = [&(alone.len() as u32).to_be_bytes()[..], &alone].concat();
        let canned = tokio::io::join(std::io::Cursor::new(said), tokio::io::sink());
        match AgentClient::connect(canned).request_identities().await {
            Ok(one) => found.extend(one),
            Err(_) => unreadable += 1,
        }
    }
    Ok((found, unreadable))
}

impl AgentSession {
    /// Wrap a connected agent and list its keys. `None` if it holds no key
    /// that can be used here or doesn't answer in time.
    async fn new(client: AgentConn, source: &'static str) -> Option<Self> {
        let mut stream = client.into_inner();
        match tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, list_identities(&mut stream)).await {
            Ok(Ok((identities, unreadable))) if !identities.is_empty() => Some(Self {
                client: AgentClient::connect(stream),
                identities,
                source,
                offered: Vec::new(),
                attempts: 0,
                budget: AGENT_MAX_ATTEMPTS,
                unreadable,
            }),
            answer => {
                let why = match answer {
                    Ok(Ok((_, 0))) => return None,
                    // Nobody there: a stream to Pageant opens all the same, and
                    // ends at the first question.
                    Ok(Err(russh::keys::Error::IO(e))) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
                    Ok(Ok((_, n))) => format!("lists {n} key(s), none of a kind that can be used here"),
                    Ok(Err(e)) => format!("couldn't be asked for its keys: {e}"),
                    Err(_) => "didn't say which keys it holds in time".to_string(),
                };
                eprintln!("[ssh-agent] {source} {why}");
                None
            }
        }
    }

    pub(crate) fn key_count(&self) -> usize {
        self.identities.len()
    }

    /// This login is meant to be done with the agent's keys (a server set to
    /// log in with them): more of them may be tried.
    pub(crate) fn for_an_agent_server(&mut self) {
        self.budget = AGENT_SERVER_ATTEMPTS;
    }

    /// Counts `tries` the server turned down before the agent's turn (key
    /// files from ~/.ssh/config), which its `MaxAuthTries` counts as well. The
    /// agent keeps one.
    pub(crate) fn count_tries(&mut self, tries: usize) {
        self.attempts = (self.attempts + tries).min(self.budget.saturating_sub(1)).max(self.attempts);
    }

    /// Record that `key` was offered already (as the node's own key file), so
    /// it isn't offered again through the agent.
    pub(crate) fn mark_offered(&mut self, key: &PublicKey) {
        if let Some(blob) = key_blob(key) {
            if !self.offered.contains(&blob) {
                self.offered.push(blob);
            }
        }
    }

    /// The server took a password before any key (`AuthenticationMethods
    /// password,publickey`): the keys it turned down then are offered again.
    /// What the server counts as tries stays counted.
    pub(crate) fn forget_offered(&mut self) {
        self.offered.clear();
    }

    /// Whether the agent holds `key` itself (see `is_copy_of`).
    pub(crate) fn holds(&self, key: &PublicKey) -> bool {
        self.identities.iter().any(|identity| is_copy_of(identity, key))
    }

    /// Whether `key` was offered on this connection already.
    pub(crate) fn was_offered(&self, key: &PublicKey) -> bool {
        key_blob(key).is_some_and(|blob| self.offered.contains(&blob))
    }

    /// The agent's keys not offered on this connection, security keys left
    /// out: after an `Offer::Unattended`, the ones the attempt budget kept back.
    pub(crate) fn untried_keys(&self) -> usize {
        self.identities
            .iter()
            .filter(|id| !is_security_key(&id.public_key().algorithm()))
            .filter(|id| identity_blob(id).is_some_and(|blob| !self.offered.contains(&blob)))
            .count()
    }
}

/// Look for an ssh-agent on this device that holds at least one key: an
/// `SSH_AUTH_SOCK` naming a named pipe first (gpg4win, KeeAgent and the like —
/// Windows' own OpenSSH client honours it too), then the Windows OpenSSH agent's
/// pipe (also where 1Password's and Bitwarden's agents listen), then Pageant.
/// The first that answers with a key is used.
#[cfg(windows)]
async fn find_agent() -> Option<AgentSession> {
    if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
        if is_pipe_path(&sock) {
            if let Some(agent) = named_pipe(sock.trim(), "the agent at SSH_AUTH_SOCK").await {
                return Some(agent);
            }
        }
    }
    if let Some(agent) = named_pipe(r"\\.\pipe\openssh-ssh-agent", "the Windows OpenSSH agent").await {
        return Some(agent);
    }
    let client = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_pageant())
        .await
        .ok()?
        .ok()?;
    AgentSession::new(client.dynamic(), "Pageant").await
}

#[cfg(windows)]
async fn named_pipe(path: &str, source: &'static str) -> Option<AgentSession> {
    // `connect_named_pipe` retries for as long as the pipe is busy: bound it.
    let client = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_named_pipe(path))
        .await
        .ok()?
        .ok()?;
    AgentSession::new(client.dynamic(), source).await
}

/// `\\.\pipe\<name>` (either slash direction). Anything else in
/// `SSH_AUTH_SOCK` on Windows — a Cygwin/MSYS socket emulation, say — isn't
/// something a native client can open.
#[cfg(windows)]
fn is_pipe_path(path: &str) -> bool {
    let p = path.trim().replace('/', "\\").to_ascii_lowercase();
    p.len() > r"\\.\pipe\".len() && p.starts_with(r"\\.\pipe\")
}

/// Look for an ssh-agent on this device that holds at least one key: the one
/// `SSH_AUTH_SOCK` points at, then the sockets password managers put their
/// agents at (`password_manager_sockets`). An app started from the Dock or a
/// desktop menu often has no `SSH_AUTH_SOCK` of the shell's, so 1Password's
/// agent wouldn't be found through it.
#[cfg(unix)]
async fn find_agent() -> Option<AgentSession> {
    if let Ok(Ok(client)) = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_env()).await {
        if let Some(agent) = AgentSession::new(client.dynamic(), "the agent at SSH_AUTH_SOCK").await {
            return Some(agent);
        }
    }
    let home = std::path::PathBuf::from(crate::ssh_config::home_dir()?);
    for (path, source) in password_manager_sockets(&home) {
        if !path.exists() {
            continue;
        }
        if let Ok(Ok(client)) = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_uds(&path)).await {
            if let Some(agent) = AgentSession::new(client.dynamic(), source).await {
                return Some(agent);
            }
        }
    }
    None
}

/// Where password managers' ssh-agents listen by default, under `home`. On
/// Windows they take the OpenSSH agent's pipe instead (see `find_agent`).
#[cfg(unix)]
fn password_manager_sockets(home: &std::path::Path) -> Vec<(std::path::PathBuf, &'static str)> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.push((home.join("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"), "1Password's SSH agent"));
    }
    out.push((home.join(".1password/agent.sock"), "1Password's SSH agent"));
    out.push((home.join(".bitwarden-ssh-agent.sock"), "Bitwarden's SSH agent"));
    // Bitwarden from an app store keeps it in the app's own folder.
    if cfg!(target_os = "macos") {
        out.push((home.join("Library/Containers/com.bitwarden.desktop/Data/.bitwarden-ssh-agent.sock"), "Bitwarden's SSH agent"));
    }
    if cfg!(target_os = "linux") {
        out.push((home.join("snap/bitwarden/current/.bitwarden-ssh-agent.sock"), "Bitwarden's SSH agent"));
        out.push((home.join(".var/app/com.bitwarden.desktop/data/.bitwarden-ssh-agent.sock"), "Bitwarden's SSH agent"));
    }
    out
}

#[cfg(not(any(unix, windows)))]
async fn find_agent() -> Option<AgentSession> {
    None
}

/// The source name for an agent `IdentityAgent` chose, in the connect log.
const IDENTITY_AGENT_SOURCE: &str = "the agent set by IdentityAgent";

/// The agent for a connection. If `IdentityAgent` in `~/.ssh/config` applies
/// (`setting`), it decides, as in OpenSSH: only that agent is used, or none.
/// Otherwise the usual lookup (`find_agent`). `log` explains when the config
/// ruled an agent out.
pub(crate) async fn find_agent_for(
    setting: Option<crate::ssh_config::IdentityAgent>,
    mut log: impl FnMut(String),
) -> Option<AgentSession> {
    use crate::ssh_config::IdentityAgent;
    match setting {
        None => find_agent().await,
        Some(IdentityAgent::Disabled) => {
            log("~/.ssh/config sets IdentityAgent none for this host, so no ssh-agent is used.".into());
            None
        }
        Some(IdentityAgent::Unusable(value, why)) => {
            log(format!(
                "IdentityAgent {value} in ~/.ssh/config can't be used ({why}), so no ssh-agent is used."
            ));
            None
        }
        Some(IdentityAgent::At(path)) => match agent_at(&path).await {
            Ok(agent) => Some(agent),
            Err(why) => {
                log(format!("The agent IdentityAgent in ~/.ssh/config names ({path}) {why}, so no ssh-agent is used."));
                None
            }
        },
    }
}

/// Connect to the agent at `path` and list its keys.
async fn agent_at(path: &str) -> Result<AgentSession, String> {
    let client = connect_at(path).await?;
    AgentSession::new(client, IDENTITY_AGENT_SOURCE)
        .await
        .ok_or_else(|| "holds no keys or didn't answer".to_string())
}

#[cfg(windows)]
async fn connect_at(path: &str) -> Result<AgentConn, String> {
    if !is_pipe_path(path) {
        return Err("isn't a named pipe (\\\\.\\pipe\\…)".into());
    }
    let client = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_named_pipe(path.trim()))
        .await
        .map_err(|_| "didn't answer".to_string())?
        .map_err(|e| format!("couldn't be opened ({e})"))?;
    Ok(client.dynamic())
}

#[cfg(unix)]
async fn connect_at(path: &str) -> Result<AgentConn, String> {
    let client = tokio::time::timeout(AGENT_LOOKUP_TIMEOUT, AgentClient::connect_uds(path))
        .await
        .map_err(|_| "didn't answer".to_string())?
        .map_err(|e| format!("couldn't be opened ({e})"))?;
    Ok(client.dynamic())
}

#[cfg(not(any(unix, windows)))]
async fn connect_at(_path: &str) -> Result<AgentConn, String> {
    Err("isn't supported on this platform".into())
}

/// The public half of a node's key file, without its passphrase: an
/// OpenSSH-format key keeps the public key in the clear (only the private part
/// is encrypted). `None` for formats that reveal it only once decrypted.
pub(crate) fn key_file_public_key(private_key: &str) -> Option<PublicKey> {
    let normalized = private_key.replace("\r\n", "\n");
    russh::keys::PrivateKey::from_openssh(normalized.trim())
        .ok()
        .map(|key| key.public_key().clone())
}

/// The public key in a security key's file: its private key file, which holds
/// only a handle, or its `.pub`. `None` for a file of any other key, or one
/// this reads no key from.
pub(crate) fn security_key_file(text: &str) -> Option<PublicKey> {
    key_file_public_key(text)
        .or_else(|| PublicKey::from_openssh(text.trim()).ok())
        .filter(|key| is_security_key(&key.algorithm()))
}

/// Which of the agent's keys to offer.
pub(crate) enum Offer<'a> {
    /// Only the agent's copy of this key: the node's own key, which the agent
    /// holds unlocked, so no passphrase has to be asked for, or a security key
    /// whose file can't sign.
    Only(&'a PublicKey),
    /// The keys not offered yet, within the tries there are per connection
    /// (`AGENT_MAX_ATTEMPTS`, `AGENT_SERVER_ATTEMPTS`).
    Rest,
    /// Like `Rest`, but without security keys: for a login nobody watches
    /// (monitoring), where the touch or PIN such a key waits for never comes.
    /// The agent may still ask to approve a plain key's use, as it would for
    /// any login.
    Unattended,
}

/// What came of offering agent keys.
pub(crate) enum AgentOutcome {
    /// A key was accepted: logged in.
    Authenticated,
    /// A key was accepted, but the server wants another factor; `remaining`
    /// are the methods it still offers.
    PartialSuccess { remaining: MethodSet },
    /// Keys were offered and none was accepted. The session is untouched, so
    /// other methods can still be tried on it.
    NotAccepted,
    /// The server would have taken the one key offered (`Offer::Only`), and
    /// the agent didn't sign with it. The session can go on here too.
    NotSigned,
    /// No key was left to offer: none matching, all offered already, or the
    /// connection's attempt budget used up.
    NothingToOffer,
}

/// Offer agent keys to the server one at a time. russh sends each as a probe
/// first and asks the agent to sign only once the server has said it would
/// accept that key, so a hardware key asks for a PIN or a touch only for the
/// key that's actually used.
///
/// A key the agent doesn't sign with (a declined confirmation, a stick that
/// isn't plugged in) isn't the end of the login: the next key is offered, as
/// `ssh` does, and other methods can follow. Except in a login nobody watches
/// (`Offer::Unattended`), where the next key would ask again.
///
/// An `Err` is FATAL for this session. Once the server has accepted a key,
/// russh's session task waits for the signature and drops every other message
/// until it arrives or the agent says no. If the agent does neither within
/// `AGENT_SIGN_TIMEOUT`, no other method can run on that session; the caller
/// must give up on it.
pub(crate) async fn offer_keys<H: client::Handler>(
    session: &mut client::Handle<H>,
    user: &str,
    agent: &mut AgentSession,
    which: Offer<'_>,
    mut log: impl FnMut(String) + Send,
) -> Result<AgentOutcome, russh::Error> {
    let only = matches!(which, Offer::Only(_));
    let unattended = matches!(which, Offer::Unattended);
    let mut not_signed = false;
    let (picked, skipped) = pick(&agent.identities, &agent.offered, &which, agent.budget.saturating_sub(agent.attempts));
    if picked.is_empty() {
        return Ok(AgentOutcome::NothingToOffer);
    }
    let rsa_hash = if picked
        .iter()
        .any(|&i| agent.identities[i].public_key().algorithm().is_rsa())
    {
        session.best_supported_rsa_hash().await?.flatten()
    } else {
        None
    };
    if !only {
        log(format!(
            "Trying {} key{} from {}…",
            picked.len(),
            if picked.len() == 1 { "" } else { "s" },
            agent.source
        ));
    }
    for i in picked {
        let identity = agent.identities[i].clone();
        if let Some(blob) = identity_blob(&identity) {
            agent.offered.push(blob);
        }
        agent.attempts += 1;
        let hash_alg = if identity.public_key().algorithm().is_rsa() { rsa_hash } else { None };
        let label = describe(&identity);
        let security_key = is_security_key(&identity.public_key().algorithm());
        let source = agent.source;
        let mut signer = NoteWhenAsked {
            agent: &mut agent.client,
            note: || {
                if security_key {
                    log(format!(
                        "Waiting for {} to sign with the {}: touch the key, or enter its PIN, if it asks.",
                        source, label
                    ));
                }
            },
            asked: false,
        };
        let attempt = match &identity {
            AgentIdentity::PublicKey { key, .. } => {
                tokio::time::timeout(
                    AGENT_SIGN_TIMEOUT,
                    session.authenticate_publickey_with(user, key.clone(), hash_alg, &mut signer),
                )
                .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                tokio::time::timeout(
                    AGENT_SIGN_TIMEOUT,
                    session.authenticate_certificate_with(user, certificate.clone(), hash_alg, &mut signer),
                )
                .await
            }
        };
        let signed = signer.asked;
        let result = match attempt {
            Err(_) => {
                log(format!(
                    "{} did not sign with the {} within {} s (waiting for a PIN or a touch?). This login stops here; connect again to retry.",
                    capitalized(agent.source),
                    label,
                    AGENT_SIGN_TIMEOUT.as_secs()
                ));
                return Err(russh::Error::Keys(russh::keys::Error::AgentFailure));
            }
            Ok(Err(AgentAuthError::Send(_))) => return Err(russh::Error::SendError),
            Ok(Err(AgentAuthError::Key(e))) if unattended => {
                log(format!("{} would not sign with the {} ({}).", capitalized(agent.source), label, e));
                return Err(russh::Error::Keys(e));
            }
            Ok(Err(AgentAuthError::Key(e))) => {
                log(format!(
                    "{} would not sign with the {} ({}), so this key is passed over. To use it, unlock the agent, insert the key or approve the request, then connect again.",
                    capitalized(agent.source),
                    label,
                    e
                ));
                if session.is_closed() {
                    return Err(russh::Error::Disconnect);
                }
                // The server saw no failed try: it was only asked about the key.
                agent.attempts -= 1;
                not_signed = true;
                continue;
            }
            Ok(Ok(result)) => result,
        };
        // russh also reports a dropped connection as a failure.
        if matches!(result, AuthResult::Failure { .. }) && session.is_closed() {
            return Err(russh::Error::Disconnect);
        }
        // Otherwise it looks as if the key was never tried: the next thing on
        // screen may be a password prompt.
        if security_key && signature_refused(signed, &result) {
            log(format!(
                "The server refused the signature from the {}. A security key may not have seen a touch or a PIN.",
                label
            ));
        }
        match interpret(result) {
            Some(AgentOutcome::Authenticated) => {
                log(format!("Logged in with the {} from {}.", label, agent.source));
                return Ok(AgentOutcome::Authenticated);
            }
            Some(AgentOutcome::PartialSuccess { remaining }) => {
                log(format!(
                    "The {} from {} was accepted; the server asks for another factor.",
                    label, agent.source
                ));
                return Ok(AgentOutcome::PartialSuccess { remaining });
            }
            Some(outcome) => return Ok(outcome),
            None => {}
        }
    }
    if !skipped.is_empty() {
        // A security key can't be saved on the node (its file can't sign), but
        // an IdentityFile that names it has it offered first.
        let security_keys = skipped
            .iter()
            .filter(|&&i| is_security_key(&agent.identities[i].public_key().algorithm()))
            .count();
        let mut how = String::new();
        if security_keys < skipped.len() {
            how.push_str(" Save the key for this server on the node to use it directly.");
        }
        if security_keys > 0 {
            how.push_str(" To have a security key tried first, name its file with IdentityFile in ~/.ssh/config.");
        }
        log(format!(
            "{} holds {} more key{} that {} not tried: the server limits failed attempts.{}",
            capitalized(agent.source),
            skipped.len(),
            if skipped.len() == 1 { "" } else { "s" },
            if skipped.len() == 1 { "was" } else { "were" },
            how
        ));
    }
    Ok(if only && not_signed { AgentOutcome::NotSigned } else { AgentOutcome::NotAccepted })
}

/// Whether the server turned a key down after asking for its signature: not a
/// key it never asked to sign (one it doesn't know), nor one it accepted with
/// another factor to follow, which russh reports as a failure too.
fn signature_refused(signed: bool, result: &AuthResult) -> bool {
    signed && matches!(result, AuthResult::Failure { partial_success: false, .. })
}

/// What the server's answer to one offered key means: an outcome to stop on,
/// or `None` to offer the next key.
fn interpret(result: AuthResult) -> Option<AgentOutcome> {
    match result {
        AuthResult::Success => Some(AgentOutcome::Authenticated),
        AuthResult::Failure { remaining_methods, partial_success: true } => {
            Some(AgentOutcome::PartialSuccess { remaining: remaining_methods })
        }
        // Public keys no longer offered: no point offering another.
        AuthResult::Failure { remaining_methods, .. } if !remaining_methods.contains(&MethodKind::PublicKey) => {
            Some(AgentOutcome::NotAccepted)
        }
        AuthResult::Failure { .. } => None,
    }
}

/// The identities to offer now (indices, in the agent's order) and the fresh
/// ones left out, for there being `room` for so many tries only.
fn pick(
    identities: &[AgentIdentity],
    offered: &[Vec<u8>],
    which: &Offer<'_>,
    room: usize,
) -> (Vec<usize>, Vec<usize>) {
    let fresh = |i: usize| identity_blob(&identities[i]).is_some_and(|blob| !offered.contains(&blob));
    match which {
        Offer::Only(wanted) => {
            let hit = (0..identities.len()).find(|&i| fresh(i) && is_copy_of(&identities[i], wanted));
            (hit.into_iter().collect(), Vec::new())
        }
        Offer::Rest | Offer::Unattended => {
            let unattended = matches!(which, Offer::Unattended);
            let mut fresh: Vec<usize> = (0..identities.len())
                .filter(|&i| fresh(i) && !(unattended && is_security_key(&identities[i].public_key().algorithm())))
                .collect();
            let skipped = fresh.split_off(room.min(fresh.len()));
            (fresh, skipped)
        }
    }
}

/// Whether `identity` is the agent's copy of `key`, whatever its comment. A
/// certificate for the key isn't.
fn is_copy_of(identity: &AgentIdentity, key: &PublicKey) -> bool {
    matches!(identity, AgentIdentity::PublicKey { key: held, .. } if held.key_data() == key.key_data())
}

/// `source` at the start of a sentence ("the agent at …" → "The agent at …").
pub(crate) fn capitalized(source: &str) -> String {
    let mut chars = source.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A key's wire blob. It carries no comment, so the same key matches however
/// each side labels it.
fn key_blob(key: &PublicKey) -> Option<Vec<u8>> {
    PublicKey::new(key.key_data().clone(), "").to_bytes().ok()
}

fn identity_blob(identity: &AgentIdentity) -> Option<Vec<u8>> {
    match identity {
        AgentIdentity::PublicKey { key, .. } => key_blob(key),
        AgentIdentity::Certificate { certificate, .. } => certificate.to_bytes().ok(),
    }
}

/// "ssh-ed25519 key "laptop" (SHA256:…)" for the connect log. The comment comes
/// from the agent, so control characters are dropped and it's kept short.
fn describe(identity: &AgentIdentity) -> String {
    let key = identity.public_key();
    let kind = if matches!(identity, AgentIdentity::Certificate { .. }) { "certificate" } else { "key" };
    let fingerprint = key.fingerprint(HashAlg::Sha256);
    let comment: String = identity
        .comment()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let comment = comment.trim();
    if comment.is_empty() {
        format!("{} {} {}", key.algorithm().as_str(), kind, fingerprint)
    } else {
        format!("{} {} \"{}\" ({})", key.algorithm().as_str(), kind, comment, fingerprint)
    }
}

/// The keys and the in-memory agent here are also used by monitor.rs's tests.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ssh_test_server::{self, TestClient, TestServer};
    use russh::keys::agent::server::{Agent, MessageType};
    use russh::keys::PrivateKey;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A throwaway Ed25519 key per seed.
    pub(crate) fn key(seed: u8) -> PrivateKey {
        use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
        PrivateKey::from(Ed25519Keypair::from(Ed25519PrivateKey::from_bytes(&[seed; 32])))
    }

    /// A made-up FIDO key per seed: an agent can hold and list it, but nothing
    /// can sign with it.
    pub(crate) fn security_key(seed: u8) -> PrivateKey {
        use russh::keys::ssh_key::private::{KeypairData, SkEd25519};
        use russh::keys::ssh_key::public;
        let public = public::SkEd25519::new(*key(seed).public_key().key_data().ed25519().unwrap(), "ssh:");
        let keypair = SkEd25519::new(public, 0x01, vec![seed; 16]).unwrap();
        PrivateKey::new(KeypairData::SkEd25519(keypair), "").unwrap()
    }

    /// russh's own agent server; `refuse_signing` makes it turn down that many
    /// signatures, like a declined confirmation or a removed card, and
    /// `never_sign` leaves every signature request unanswered, like an agent
    /// waiting on an approval nobody gives.
    #[derive(Clone)]
    struct TestAgent {
        refuse_signing: Arc<AtomicUsize>,
        never_sign: bool,
    }

    impl Agent for TestAgent {
        fn confirm_request(&self, msg: MessageType) -> impl std::future::Future<Output = bool> + Send {
            let sign = matches!(msg, MessageType::Sign);
            let refused = sign && self.refuse_signing.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
            let allowed = !refused;
            let hang = self.never_sign && sign;
            async move {
                if hang {
                    std::future::pending::<()>().await;
                }
                allowed
            }
        }
    }

    pub(crate) async fn agent_holding(keys: &[PrivateKey], refuse_signing: bool) -> AgentSession {
        agent_refusing(keys, if refuse_signing { usize::MAX } else { 0 }).await
    }

    /// An agent that turns down its first `times` signatures.
    async fn agent_refusing(keys: &[PrivateKey], times: usize) -> AgentSession {
        agent_with(keys, TestAgent { refuse_signing: Arc::new(AtomicUsize::new(times)), never_sign: false }).await
    }

    /// An agent that lists its keys and never answers a signature request.
    pub(crate) async fn agent_never_signing(keys: &[PrivateKey]) -> AgentSession {
        agent_with(keys, TestAgent { refuse_signing: Arc::default(), never_sign: true }).await
    }

    async fn agent_with(keys: &[PrivateKey], agent: TestAgent) -> AgentSession {
        let (client_end, server_end) = tokio::io::duplex(64 * 1024);
        let listener = futures::stream::iter(vec![Ok::<_, std::io::Error>(server_end)]);
        tokio::spawn(russh::keys::agent::server::serve(listener, agent));
        let mut client = AgentClient::connect(client_end);
        for k in keys {
            client.add_identity(k, &[]).await.expect("agent takes the key");
        }
        AgentSession::new(client.dynamic(), "the test agent").await.expect("agent lists keys")
    }

    /// An unauthenticated session to a server that accepts `accept` (and,
    /// with `second_factor`, then wants a password too), plus its count of
    /// public keys offered.
    async fn session_to(
        accept: Option<&PrivateKey>,
        second_factor: bool,
    ) -> (client::Handle<TestClient>, Arc<AtomicUsize>) {
        let server = TestServer::accepting_key(accept.map(|k| k.public_key().clone()), second_factor);
        let offers = Arc::clone(&server.pk_offers);
        let session = ssh_test_server::handshake(server, client::Config::default())
            .await
            .expect("handshake");
        (session, offers)
    }

    #[tokio::test]
    async fn a_key_the_server_accepts_logs_in() {
        let (a, b) = (key(1), key(2));
        let (mut session, offers) = session_to(Some(&b), false).await;
        let mut agent = agent_holding(&[a, b.clone()], false).await;
        // The agent lists its keys in no fixed order; offers stop at the accepted one.
        let accepted_at = agent
            .identities
            .iter()
            .position(|id| id.public_key().key_data() == b.public_key().key_data())
            .expect("the agent holds the key");
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert!(matches!(out, AgentOutcome::Authenticated));
        assert_eq!(offers.load(Ordering::SeqCst), accepted_at + 1, "keys turned down before it, none after");
    }

    #[tokio::test]
    async fn turned_down_keys_leave_the_session_usable() {
        let (mut session, _) = session_to(None, false).await;
        let mut agent = agent_holding(&[key(1), key(2)], false).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        // Nothing is left waiting: the same session still logs in by password.
        assert!(session.authenticate_password("u", "pw").await.unwrap().success());
    }

    /// Two sticks the server knows, the first asked for not plugged in: its
    /// refusal used to end every login, and the other one was never tried.
    #[tokio::test]
    async fn a_refused_signature_goes_on_to_the_next_key() {
        let server = TestServer::accepting_any_key();
        let offers = Arc::clone(&server.pk_offers);
        let mut session = ssh_test_server::handshake(server, client::Config::default()).await.expect("handshake");
        let mut agent = agent_refusing(&[key(1), key(2)], 1).await;
        let mut logged = Vec::new();
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |m| logged.push(m)).await.unwrap();
        assert!(matches!(out, AgentOutcome::Authenticated));
        assert_eq!(offers.load(Ordering::SeqCst), 2);
        assert!(logged.iter().any(|m| m.starts_with("The test agent would not sign") && m.contains("passed over")), "{logged:?}");
    }

    #[tokio::test]
    async fn a_refused_signature_leaves_the_session_usable() {
        let a = key(1);
        let (mut session, _) = session_to(Some(&a), false).await;
        let mut agent = agent_holding(std::slice::from_ref(&a), true).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        assert!(session.authenticate_password("u", "pw").await.unwrap().success(), "a password can follow");
        // The one key meant, unlocked in the agent: its file may still do.
        let (mut session, _) = session_to(Some(&a), false).await;
        let mut agent = agent_holding(std::slice::from_ref(&a), true).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Only(a.public_key()), |_| {}).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotSigned));
        // A login nobody watches stops at it.
        let (mut session, _) = session_to(Some(&a), false).await;
        let mut agent = agent_holding(&[a], true).await;
        let res = offer_keys(&mut session, "u", &mut agent, Offer::Unattended, |_| {}).await;
        assert!(matches!(res, Err(russh::Error::Keys(_))));
    }

    #[tokio::test]
    async fn an_agent_server_gets_more_tries_and_earlier_ones_count() {
        let keys: Vec<PrivateKey> = (1..=6).map(key).collect();
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&keys, false).await;
        agent.for_an_agent_server();
        let _ = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert_eq!(offers.load(Ordering::SeqCst), AGENT_SERVER_ATTEMPTS);
        // Two key files were turned down before: one try is left for the agent.
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&keys, false).await;
        agent.count_tries(2);
        let _ = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert_eq!(offers.load(Ordering::SeqCst), 1);
        // However many there were, it keeps one.
        let mut agent = agent_holding(&keys, false).await;
        agent.count_tries(9);
        assert_eq!(agent.budget - agent.attempts, 1);
    }

    /// Pageant holds an Ed448 key, and one whose comment was written in an old
    /// code page: the others still count, and the second does too.
    #[tokio::test]
    async fn a_key_that_cant_be_read_doesnt_hide_the_others() {
        let entry = |blob: &[u8], comment: &[u8]| {
            [&(blob.len() as u32).to_be_bytes()[..], blob, &(comment.len() as u32).to_be_bytes(), comment].concat()
        };
        let ed448 = entry(&entry(b"ssh-ed448", &[7u8; 57]), b"pageant");
        let (a, b) = (key(1), key(2));
        let readable = |k: &PrivateKey, comment: &[u8]| entry(&k.public_key().to_bytes().unwrap(), comment);
        let entries = [ed448, readable(&a, b"laptop"), readable(&b, b"B\xfcro")].concat();
        let answer = [&[12u8, 0, 0, 0, 3][..], &entries].concat();
        let (mut ours, mut theirs) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut asked = [0u8; 5];
            theirs.read_exact(&mut asked).await.unwrap();
            assert_eq!(asked, [0, 0, 0, 1, 11]);
            theirs.write_all(&(answer.len() as u32).to_be_bytes()).await.unwrap();
            theirs.write_all(&answer).await.unwrap();
        });
        let (found, unreadable) = list_identities(&mut ours).await.unwrap();
        assert_eq!(unreadable, 1);
        let held: Vec<_> = found.iter().map(|id| (id.public_key().key_data().clone(), id.comment().to_string())).collect();
        assert_eq!(held, [(a.public_key().key_data().clone(), "laptop".into()), (b.public_key().key_data().clone(), "B\u{fffd}ro".into())]);
    }

    /// An answer that ends in the middle of an entry, or says it's endless, is
    /// an error, not a panic or a wait.
    #[tokio::test]
    async fn a_broken_list_of_keys_is_an_error() {
        for answer in [&[0u8, 0, 0, 9, 12, 0, 0, 0, 1, 0, 0, 0, 40][..], &[0xff, 0xff, 0xff, 0xff], &[0, 0, 0, 0], &[0, 0, 0, 2, 12, 0]] {
            let mut stream = tokio::io::join(std::io::Cursor::new(answer.to_vec()), tokio::io::sink());
            assert!(list_identities(&mut stream).await.is_err(), "{answer:?}");
        }
        // "I have nothing to say" isn't one.
        let mut stream = tokio::io::join(std::io::Cursor::new(vec![0u8, 0, 0, 1, 5]), tokio::io::sink());
        assert_eq!(list_identities(&mut stream).await.unwrap().1, 0);
    }

    #[tokio::test]
    async fn offers_stop_at_the_attempt_budget() {
        let keys: Vec<PrivateKey> = (1..=5).map(key).collect();
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&keys, false).await;
        let mut logged = Vec::new();
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |m| logged.push(m)).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        assert_eq!(offers.load(Ordering::SeqCst), AGENT_MAX_ATTEMPTS);
        assert!(logged.iter().any(|m| m.contains("2 more keys")), "{logged:?}");
        assert!(logged.iter().any(|m| m.contains("Save the key") && !m.contains("IdentityFile")), "{logged:?}");
        // The budget is per connection: a later round offers nothing more.
        let again = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert!(matches!(again, AgentOutcome::NothingToOffer));
        assert_eq!(offers.load(Ordering::SeqCst), AGENT_MAX_ATTEMPTS);
    }

    // A security key left out can't be saved on the node: the way to reach it
    // is an IdentityFile naming it, which has it offered first.
    #[tokio::test]
    async fn security_keys_left_out_by_the_budget_are_pointed_to_identity_file() {
        let keys: Vec<PrivateKey> = (1..=4).map(security_key).collect();
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&keys, false).await;
        let mut logged = Vec::new();
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |m| logged.push(m)).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        assert_eq!(offers.load(Ordering::SeqCst), AGENT_MAX_ATTEMPTS);
        let hint = logged.iter().find(|m| m.contains("1 more key that was not tried")).expect("the hint");
        assert!(hint.contains("IdentityFile") && !hint.contains("Save the key"), "{hint}");
    }

    // An IdentityFile naming a security key gets the agent's copy offered. A
    // server that doesn't know the key asks for no signature, so nothing tries
    // to sign and the session goes on.
    #[tokio::test]
    async fn a_security_key_the_server_doesnt_know_is_offered_without_signing() {
        let (plain, sk) = (key(1), security_key(2));
        let (mut session, offers) = session_to(Some(&plain), false).await;
        let mut agent = agent_holding(&[plain, sk.clone()], false).await;
        assert!(agent.holds(sk.public_key()) && !agent.holds(key(3).public_key()));
        let mut logged = Vec::new();
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Only(sk.public_key()), |m| logged.push(m))
            .await
            .unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        assert_eq!(offers.load(Ordering::SeqCst), 1, "only the security key is offered");
        assert!(agent.was_offered(sk.public_key()));
        assert!(logged.iter().all(|m| !m.contains("touch")), "no signature was asked for: {logged:?}");
        // The agent's other keys still follow on the same session.
        let rest = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert!(matches!(rest, AgentOutcome::Authenticated));
    }

    #[tokio::test]
    async fn only_offers_the_nodes_own_key_whatever_its_comment() {
        let (a, b) = (key(1), key(2));
        let mut labelled = b.clone();
        labelled.set_comment("laptop");
        let (mut session, offers) = session_to(Some(&b), false).await;
        let mut agent = agent_holding(&[a, labelled], false).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Only(b.public_key()), |_| {})
            .await
            .unwrap();
        assert!(matches!(out, AgentOutcome::Authenticated));
        assert_eq!(offers.load(Ordering::SeqCst), 1, "only the matching key is offered");
    }

    #[tokio::test]
    async fn only_offers_nothing_when_the_agent_lacks_the_key() {
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&[key(1)], false).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Only(key(2).public_key()), |_| {})
            .await
            .unwrap();
        assert!(matches!(out, AgentOutcome::NothingToOffer));
        assert_eq!(offers.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_key_already_offered_is_not_offered_again() {
        let (a, b) = (key(1), key(2));
        let (mut session, offers) = session_to(None, false).await;
        let mut agent = agent_holding(&[a.clone(), b], false).await;
        agent.mark_offered(a.public_key());
        let _ = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        assert_eq!(offers.load(Ordering::SeqCst), 1, "the node's own key isn't offered twice");
    }

    fn identities(keys: &[PrivateKey]) -> Vec<AgentIdentity> {
        keys.iter().map(|k| AgentIdentity::from(k.public_key().clone())).collect()
    }

    // A login nobody watches leaves security keys out: the touch or PIN they
    // wait for never comes. The other keys keep the usual budget.
    #[test]
    fn unattended_offers_leave_security_keys_out() {
        let ids = identities(&[security_key(1), key(2), security_key(3), key(4), key(5), key(6)]);
        assert_eq!(pick(&ids, &[], &Offer::Unattended, 3), (vec![1, 3, 4], vec![5]));
        assert_eq!(pick(&ids, &[], &Offer::Rest, 3), (vec![0, 1, 2], vec![3, 4, 5]));
        // Within what's left of the connection's budget.
        assert_eq!(pick(&ids, &[], &Offer::Unattended, 1), (vec![1], vec![3, 4, 5]));
        assert_eq!(pick(&ids, &[], &Offer::Unattended, 0), (vec![], vec![1, 3, 4, 5]));
        // Only security keys: nothing to offer, and none counts as left out
        // by the budget.
        let only_security_keys = identities(&[security_key(1), security_key(2)]);
        assert_eq!(pick(&only_security_keys, &[], &Offer::Unattended, 3), (vec![], vec![]));
    }

    #[tokio::test]
    async fn an_unattended_login_never_offers_a_security_key() {
        let (sk, plain) = (security_key(1), key(2));
        // The server would take the security key, which can't sign here: had
        // it been offered, the login would have failed.
        let (mut session, offers) = session_to(Some(&sk), false).await;
        let mut agent = agent_holding(&[sk.clone(), plain], false).await;
        let mut logged = Vec::new();
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Unattended, |m| logged.push(m)).await.unwrap();
        assert!(matches!(out, AgentOutcome::NotAccepted));
        assert_eq!(offers.load(Ordering::SeqCst), 1, "only the plain key is offered");
        assert!(!agent.was_offered(sk.public_key()));
        assert!(logged.iter().all(|m| !m.contains("touch")), "{logged:?}");
    }

    #[tokio::test]
    async fn a_second_factor_can_follow_on_the_same_session() {
        let a = key(1);
        let (mut session, _) = session_to(Some(&a), true).await;
        let mut agent = agent_holding(&[a], false).await;
        let out = offer_keys(&mut session, "u", &mut agent, Offer::Rest, |_| {}).await.unwrap();
        // russh's own server (0.63) drops the partial-success flag for public
        // keys and only lists the methods left — here just a password — so the
        // answer reads as "public keys no longer offered". A real OpenSSH
        // server sets the flag; `interpret` handles both (see below).
        assert!(matches!(out, AgentOutcome::NotAccepted | AgentOutcome::PartialSuccess { .. }));
        // Either way nothing is left waiting: the password finishes the login.
        assert!(session.authenticate_password("u", "pw").await.unwrap().success());
    }

    fn failure(methods: &[MethodKind], partial_success: bool) -> AuthResult {
        AuthResult::Failure { remaining_methods: MethodSet::from(methods), partial_success }
    }

    #[test]
    fn a_partial_success_is_reported_with_the_methods_left() {
        match interpret(failure(&[MethodKind::Password], true)) {
            Some(AgentOutcome::PartialSuccess { remaining }) => {
                assert!(remaining.contains(&MethodKind::Password));
            }
            _ => panic!("expected a partial success"),
        }
    }

    #[test]
    fn the_next_key_is_offered_only_while_public_keys_are_still_taken() {
        assert!(interpret(failure(&[MethodKind::PublicKey, MethodKind::Password], false)).is_none());
        assert!(matches!(
            interpret(failure(&[MethodKind::Password], false)),
            Some(AgentOutcome::NotAccepted)
        ));
        assert!(matches!(interpret(AuthResult::Success), Some(AgentOutcome::Authenticated)));
    }

    // A key accepted with another factor to follow comes back as a failure
    // too: that isn't a refused signature.
    #[test]
    fn only_a_signed_key_turned_down_is_a_refused_signature() {
        assert!(signature_refused(true, &failure(&[MethodKind::PublicKey], false)));
        assert!(!signature_refused(true, &failure(&[MethodKind::Password], true)));
        assert!(!signature_refused(false, &failure(&[MethodKind::PublicKey], false)));
        assert!(!signature_refused(true, &AuthResult::Success));
    }

    #[test]
    fn an_encrypted_key_file_shows_its_public_key_without_the_passphrase() {
        let plain = key(9);
        let encrypted = plain.encrypt(&mut rand::rng(), "pw").expect("encrypt");
        let file = encrypted.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().to_string();
        let read = key_file_public_key(&file).expect("public key in the clear");
        assert_eq!(read.key_data(), plain.public_key().key_data());
        let crlf = file.replace('\n', "\r\n");
        assert_eq!(key_file_public_key(&crlf).unwrap().key_data(), plain.public_key().key_data());
    }

    #[test]
    fn a_non_openssh_key_file_shows_nothing() {
        assert!(key_file_public_key("-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----\n").is_none());
        assert!(key_file_public_key("").is_none());
    }

    #[test]
    fn a_security_key_is_known_by_its_private_key_file_or_its_pub() {
        let sk = security_key(5);
        let wanted = sk.public_key().key_data();
        let file = sk.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().to_string();
        assert_eq!(security_key_file(&file).unwrap().key_data(), wanted);
        // Encrypted: still known without the passphrase.
        let encrypted = sk.encrypt(&mut rand::rng(), "pw").expect("encrypt");
        let file = encrypted.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().to_string();
        assert_eq!(security_key_file(&file).unwrap().key_data(), wanted);
        let pub_file = format!("{}\r\n", sk.public_key().to_openssh().unwrap());
        assert_eq!(security_key_file(&pub_file).unwrap().key_data(), wanted);
        // Any other key isn't one.
        let plain = key(6);
        assert!(security_key_file(&plain.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap()).is_none());
        assert!(security_key_file(&plain.public_key().to_openssh().unwrap()).is_none());
        assert!(security_key_file("").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn only_named_pipes_count_as_an_agent_socket_on_windows() {
        assert!(is_pipe_path(r"\\.\pipe\openssh-ssh-agent"));
        assert!(is_pipe_path("//./pipe/gpg-agent"));
        assert!(!is_pipe_path(r"\\.\pipe\"));
        assert!(!is_pipe_path("/tmp/ssh-XXXX/agent.123"));
        assert!(!is_pipe_path(""));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn password_managers_agents_are_looked_for_where_each_install_keeps_them() {
        let found: Vec<_> = password_manager_sockets(std::path::Path::new("/h")).into_iter().map(|(p, s)| (p.to_string_lossy().into_owned(), s)).collect();
        assert_eq!(
            found,
            [
                ("/h/.1password/agent.sock".to_string(), "1Password's SSH agent"),
                ("/h/.bitwarden-ssh-agent.sock".to_string(), "Bitwarden's SSH agent"),
                ("/h/snap/bitwarden/current/.bitwarden-ssh-agent.sock".to_string(), "Bitwarden's SSH agent"),
                ("/h/.var/app/com.bitwarden.desktop/data/.bitwarden-ssh-agent.sock".to_string(), "Bitwarden's SSH agent"),
            ]
        );
    }
}

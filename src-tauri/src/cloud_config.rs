//! Self-hosting: which server cloud sync talks to, and how it gets there.
//!
//! `cloud::CLOUD_API_BASE` is the default server. A self-hosted one can be set
//! per device, together with an optional proxy, in
//! `<app_data>/cloud_config.json`. The file isn't synced and isn't part of any
//! profile: it belongs to this device. It is written owner-only, like the
//! sign-in token, because a proxy address can carry a password.
//!
//! A sign-in only counts on the server that issued it, and a profile only
//! syncs with the server it is linked to (see `cloud.rs` and `sync_now`), so
//! switching servers signs this device out and leaves every profile where it
//! was.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::Manager as _;

use crate::cloud::{self, CloudState, CLOUD_API_BASE, CLOUD_API_ROOT};
use crate::http_proxy;
use tokio_rustls::rustls;

pub const CONFIG_FILENAME: &str = "cloud_config.json";
/// Longest server or proxy address taken.
const ADDRESS_MAX: usize = 2048;
/// How long a request to the API may take. Uploads of large profiles can take
/// time, but a stuck connection mustn't hang the UI forever.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a connection may take to open: a server that is down fails fast
/// instead of using up the whole request timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the check before saving waits for the server.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// The operating system's proxy settings and the usual proxy environment
    /// variables (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, ...).
    #[default]
    System,
    /// No proxy.
    Direct,
    /// The proxy in `url`.
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub mode: ProxyMode,
    /// For `manual`: `http://`, `https://`, `socks5://` or `socks5h://`, with
    /// `user:password@` in front of the host when the proxy wants one. The two
    /// SOCKS ones are the same: the proxy looks the name up (http_proxy.rs).
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConfig {
    /// The server's address; empty for the default server.
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub proxy: ProxyConfig,
    /// For a self-hosted https server: the fingerprint ("SHA256:<base64>",
    /// as for FTPS and RDP servers) of the certificate the user accepted when
    /// no public certificate authority vouches for it. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cert: String,
}

impl CloudConfig {
    /// The base URL requests go to (no trailing slash).
    pub fn base(&self) -> String {
        if self.server.is_empty() {
            CLOUD_API_BASE.to_string()
        } else {
            self.server.clone()
        }
    }
}

/// `localhost`, or an IP literal for this machine.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Whether a base URL points at this machine.
pub fn base_is_loopback(base: &str) -> bool {
    reqwest::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .unwrap_or(false)
}

/// The host (and port) of a base URL, for messages.
pub fn host_of(base: &str) -> String {
    reqwest::Url::parse(base)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| match u.port() {
                    Some(p) => format!("{}:{}", h, p),
                    None => h.to_string(),
                })
        })
        .unwrap_or_else(|| base.to_string())
}

/// A server address as entered, checked and put in one form. `None` means
/// the default server (blank, or the default's own address).
///
/// HTTPS is required except for this machine: the password and the sign-in
/// token travel in these requests, so plain HTTP is only allowed for a server
/// that the traffic never leaves the machine to reach.
pub fn normalize_server(input: &str) -> Result<Option<String>, String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == CLOUD_API_BASE || trimmed == CLOUD_API_ROOT {
        return Ok(None);
    }
    if trimmed.len() > ADDRESS_MAX {
        return Err("[CLOUD] INVALID_SERVER_URL: too long".into());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("[CLOUD] INVALID_SERVER_URL: {}", e))?;
    let host = parsed.host_str().ok_or("[CLOUD] INVALID_SERVER_URL: missing host")?;
    match parsed.scheme() {
        "https" => {}
        "http" if is_loopback_host(host) => {}
        "http" => {
            return Err("[CLOUD] INSECURE_SERVER_URL: use https:// (plain http is only allowed for localhost)".into())
        }
        s => return Err(format!("[CLOUD] INVALID_SERVER_URL: unsupported scheme '{}'", s)),
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("[CLOUD] INVALID_SERVER_URL: remove the ?query / #fragment".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("[CLOUD] INVALID_SERVER_URL: credentials in the URL are not supported".into());
    }
    // Rebuilt from the parsed form (lower-cased host, etc.) so equal servers
    // compare equal; `Url` always renders a path, so its trailing '/' goes.
    let normalized = parsed.as_str().trim_end_matches('/').to_string();
    Ok(if normalized == CLOUD_API_BASE || normalized == CLOUD_API_ROOT { None } else { Some(normalized) })
}

/// A pinned certificate's fingerprint as given, checked against the server it
/// is for (`server` as `normalize_server` leaves it, empty for the default).
/// Only a self-hosted https server can have one: the default server's
/// certificate must be valid by the public certificate authorities, and plain
/// http has no certificate.
pub fn normalize_cert(server: &str, cert: &str) -> Result<String, String> {
    use base64::Engine as _;
    let cert = cert.trim();
    if cert.is_empty() {
        return Ok(String::new());
    }
    if !server.starts_with("https://") {
        return Err("[CLOUD] INVALID_CERT: a certificate can only be pinned for a self-hosted https server".into());
    }
    let is_sha256 = cert
        .strip_prefix("SHA256:")
        .and_then(|b| base64::engine::general_purpose::STANDARD_NO_PAD.decode(b).ok())
        .is_some_and(|d| d.len() == 32);
    if !is_sha256 {
        return Err("[CLOUD] INVALID_CERT: not a SHA256 certificate fingerprint".into());
    }
    Ok(cert.to_string())
}

/// The fingerprint of the certificate a connection refused, once one was.
pub type Refused = Arc<std::sync::Mutex<Option<String>>>;

/// Checks a self-hosted https server's certificate: valid by the public
/// certificate authorities for the server's name, as for any server, or else
/// exactly the certificate pinned for it. A pinned certificate is taken
/// whatever its name and dates say, the way an SSH host key is: it is that
/// certificate or nothing. The handshake's signatures are checked all the same,
/// so whoever answers holds the certificate's key.
#[derive(Debug)]
struct PinnedOrPublic {
    public: Arc<rustls::client::WebPkiServerVerifier>,
    provider: Arc<rustls::crypto::CryptoProvider>,
    /// Empty for none.
    pin: String,
    refused: Refused,
}

impl rustls::client::danger::ServerCertVerifier for PinnedOrPublic {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let public = match self.public.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Ok(verified) => return Ok(verified),
            Err(e) => e,
        };
        let fingerprint = crate::rdp_client::cert_fingerprint(end_entity.as_ref());
        if !self.pin.is_empty() && fingerprint == self.pin {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }
        if let Ok(mut slot) = self.refused.lock() {
            *slot = Some(fingerprint.clone());
        }
        Err(rustls::Error::General(if self.pin.is_empty() {
            format!("no public certificate authority vouches for the server's certificate ({public}); its fingerprint is {fingerprint}")
        } else {
            format!(
                "the server's certificate has changed: it is now {fingerprint}, not the one accepted for it. If that is expected, change the sync server setting and accept the new one"
            )
        }))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The TLS settings for a self-hosted https server: Mozilla's list of
/// certificate authorities (as reqwest's own), or the pinned certificate.
fn pinned_tls(pin: &str, refused: Refused) -> Result<rustls::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let public = rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
        .build()
        .map_err(|e| format!("[CLOUD] CLIENT: {e}"))?;
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("[CLOUD] CLIENT: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedOrPublic { public, provider, pin: pin.to_string(), refused }))
        .with_no_client_auth();
    // What reqwest asks for itself without HTTP/2.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// A proxy setting as entered, checked. Only `manual` keeps an address.
pub fn normalize_proxy(proxy: &ProxyConfig) -> Result<ProxyConfig, String> {
    if proxy.mode != ProxyMode::Manual {
        return Ok(ProxyConfig { mode: proxy.mode, ..ProxyConfig::default() });
    }
    let url = proxy.url.trim();
    if url.is_empty() {
        return Err("[CLOUD] INVALID_PROXY: enter the proxy's address".into());
    }
    if url.len() > ADDRESS_MAX {
        return Err("[CLOUD] INVALID_PROXY: too long".into());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("[CLOUD] INVALID_PROXY: {}", e))?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err(format!(
            "[CLOUD] INVALID_PROXY: unsupported scheme '{}' (use http, https, socks5 or socks5h)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("[CLOUD] INVALID_PROXY: missing host".into());
    }
    if !matches!(parsed.path(), "" | "/") || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("[CLOUD] INVALID_PROXY: give only scheme://host:port".into());
    }
    Ok(ProxyConfig {
        mode: ProxyMode::Manual,
        url: parsed.as_str().trim_end_matches('/').to_string(),
    })
}

/// The HTTP client for one server and proxy setting.
///
/// It never follows a redirect. reqwest would pass the sign-in token header
/// on to wherever one pointed (it only strips `Authorization` and cookies),
/// follow an https address to a plain-http one, and send a password body
/// again on a 307 or 308. A redirect comes back as an error that names where
/// it pointed (`cloud::decode_error`).
///
/// A server on this machine is reached directly, never through a proxy:
/// plain http is only allowed for it because the traffic stays on the
/// machine.
///
/// `cert` is the certificate pinned for a self-hosted https server (empty for
/// none): with one, that certificate is taken as well as any the public
/// certificate authorities vouch for.
pub fn build_client(base: &str, proxy: &ProxyConfig, timeout: Duration, cert: &str) -> Result<reqwest::Client, String> {
    let tls = if cert.is_empty() { None } else { Some(pinned_tls(cert, Refused::default())?) };
    client_with(base, proxy, timeout, tls)
}

/// `build_client` for the check before saving a self-hosted https server: the
/// certificate is checked the same way, and the fingerprint of one that is
/// refused is kept in the returned slot, for the user to look at.
pub fn build_checking_client(base: &str, proxy: &ProxyConfig, timeout: Duration, cert: &str) -> Result<(reqwest::Client, Refused), String> {
    let refused = Refused::default();
    let tls = if base.starts_with("https://") && base != CLOUD_API_BASE {
        Some(pinned_tls(cert, Arc::clone(&refused))?)
    } else {
        None
    };
    Ok((client_with(base, proxy, timeout, tls)?, refused))
}

fn client_with(base: &str, proxy: &ProxyConfig, timeout: Duration, tls: Option<rustls::ClientConfig>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(CONNECT_TIMEOUT)
        // Tauri builds set their own user agent for the WebView; this one lets
        // the API server tell app traffic from a random browser hit.
        .user_agent(concat!("submarine-app/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none());
    if base_is_loopback(base) || proxy.mode == ProxyMode::Direct {
        builder = builder.no_proxy();
    } else if proxy.mode == ProxyMode::Manual {
        let manual = http_proxy::by_name(&proxy.url).map_err(|e| format!("[CLOUD] INVALID_PROXY: {}", e))?;
        // Setting a proxy turns the system one off.
        builder = builder.proxy(manual);
    } else {
        builder = http_proxy::system(builder, base);
    }
    if let Some(tls) = tls {
        builder = builder.use_preconfigured_tls(tls);
    }
    builder.build().map_err(|e| format!("[CLOUD] CLIENT: {}", e))
}

fn config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|d| d.join(CONFIG_FILENAME))
        .map_err(|e| format!("[CLOUD] APP_DATA_DIR_NOT_FOUND: {}", e))
}

/// The saved settings, checked. A file that can't be read or doesn't check
/// out gives the default settings plus the reason, which the Cloud panel
/// shows: it is never silently swapped for another server.
pub fn load(app: &tauri::AppHandle) -> (CloudConfig, Option<String>) {
    let read = || -> Result<CloudConfig, String> {
        let bytes = match std::fs::read(config_path(app)?) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(CloudConfig::default()),
            Err(e) => return Err(e.to_string()),
        };
        let raw: CloudConfig = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let server = normalize_server(&raw.server)?.unwrap_or_default();
        Ok(CloudConfig {
            cert: normalize_cert(&server, &raw.cert)?,
            server,
            proxy: normalize_proxy(&raw.proxy)?,
        })
    };
    match read() {
        Ok(config) => (config, None),
        Err(e) => (
            CloudConfig::default(),
            Some(format!(
                "The saved sync server settings ({}) couldn't be used: {}. The default server is in use until they are saved again.",
                CONFIG_FILENAME, e
            )),
        ),
    }
}

/// Saves the settings: written to a temporary file next to the real one and
/// renamed over it, so a crash never leaves half a file. The default settings
/// leave no file at all.
pub fn save(app: &tauri::AppHandle, config: &CloudConfig) -> Result<(), String> {
    let path = config_path(app)?;
    if *config == CloudConfig::default() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("[CLOUD] CONFIG_REMOVE: {}", e)),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("[CLOUD] CONFIG_DIR_CREATE: {}", e))?;
    }
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| format!("[CLOUD] CONFIG_SERIALIZE: {}", e))?;
    let tmp = path.with_extension("json.tmp");
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("[CLOUD] CONFIG_WRITE: {}", e));
    }
    Ok(())
}

/// What the Cloud panel shows and edits.
#[derive(Serialize)]
pub struct CloudConfigView {
    /// The server in use.
    pub server: String,
    pub default_server: String,
    pub is_custom: bool,
    pub proxy: ProxyConfig,
    /// The certificate pinned for the server in use; empty for none.
    pub cert: String,
    /// Why the saved settings couldn't be used, when they couldn't.
    pub load_error: Option<String>,
}

#[tauri::command]
pub async fn cloud_get_config(state: tauri::State<'_, Arc<CloudState>>) -> Result<CloudConfigView, String> {
    Ok(state.config_view().await)
}

/// Saves the server and proxy settings, and the certificate the user accepted
/// for a self-hosted https server (`cloud_test_connection` shows it). Switching
/// to another server signs this device out first: the old sign-in is revoked
/// on the server that issued it (best effort, briefly), and no profile is
/// moved. A new certificate for the same server keeps the sign-in.
#[tauri::command]
pub async fn cloud_set_config(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<CloudState>>,
    server: String,
    proxy: ProxyConfig,
    cert: Option<String>,
) -> Result<CloudConfigView, String> {
    let server = normalize_server(&server)?.unwrap_or_default();
    let config = CloudConfig {
        cert: normalize_cert(&server, cert.as_deref().unwrap_or(""))?,
        server,
        proxy: normalize_proxy(&proxy)?,
    };
    if let Some(old) = state.switch_config(&app, config).await? {
        cloud::revoke(&old).await;
    }
    Ok(state.config_view().await)
}

/// Checks that a server answers, with the given proxy setting, before the
/// Cloud panel saves it: `GET <server>/health`, which no sign-in goes with.
/// Returns how long the answer took, in milliseconds.
///
/// A self-hosted https server whose certificate no public certificate
/// authority vouches for, and that isn't `cert`, fails with
/// `[CLOUD] UNTRUSTED_CERT: <fingerprint>` (no `cert` given) or
/// `[CLOUD] CERT_CHANGED: <fingerprint>`, for the user to compare and accept.
#[tauri::command]
pub async fn cloud_test_connection(server: String, proxy: ProxyConfig, cert: Option<String>) -> Result<u64, String> {
    let server = normalize_server(&server)?;
    let cert = normalize_cert(server.as_deref().unwrap_or(""), cert.as_deref().unwrap_or(""))?;
    let base = server.unwrap_or_else(|| CLOUD_API_BASE.to_string());
    let proxy = normalize_proxy(&proxy)?;
    let (client, refused) = build_checking_client(&base, &proxy, CHECK_TIMEOUT, &cert)?;
    let started = Instant::now();
    let resp = client.get(format!("{}/health", cloud::request_root(&base))).send().await.map_err(|e| {
        match refused.lock().ok().and_then(|mut slot| slot.take()) {
            Some(fingerprint) if cert.is_empty() => format!("[CLOUD] UNTRUSTED_CERT: {fingerprint}"),
            Some(fingerprint) => format!("[CLOUD] CERT_CHANGED: {fingerprint}"),
            None => format!("[CLOUD] NETWORK: {}", cloud::describe_send_error(&e)),
        }
    })?;
    if !resp.status().is_success() {
        return Err(cloud::decode_error(resp).await);
    }
    Ok(started.elapsed().as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn blank_and_default_mean_no_override() {
        assert_eq!(normalize_server("").unwrap(), None);
        assert_eq!(normalize_server("   ").unwrap(), None);
        assert_eq!(normalize_server(CLOUD_API_BASE).unwrap(), None);
        assert_eq!(normalize_server(&format!("{}/", CLOUD_API_BASE)).unwrap(), None);
        assert_eq!(normalize_server(&CLOUD_API_BASE.to_uppercase().replace("HTTPS", "https")).unwrap(), None);
        // Its API root, typed in, is the default server too.
        assert_eq!(normalize_server(CLOUD_API_ROOT).unwrap(), None);
        assert_eq!(normalize_server(&format!("{}/", CLOUD_API_ROOT)).unwrap(), None);
        assert_eq!(normalize_server("https://Submarine.SinaXhpm.com/api").unwrap(), None);
    }

    #[test]
    fn accepts_https_and_normalises() {
        assert_eq!(normalize_server(" https://Sync.Example.com/ ").unwrap().as_deref(), Some("https://sync.example.com"));
        assert_eq!(
            normalize_server("https://example.com:8443/submarine/").unwrap().as_deref(),
            Some("https://example.com:8443/submarine")
        );
    }

    #[test]
    fn http_only_for_loopback() {
        assert!(normalize_server("http://localhost:8080").unwrap().is_some());
        assert!(normalize_server("http://LOCALHOST:8080").unwrap().is_some());
        assert!(normalize_server("http://127.0.0.1:8080").unwrap().is_some());
        assert!(normalize_server("http://[::1]:8080").unwrap().is_some());
        for bad in ["http://192.168.1.10", "http://example.com", "http://0.0.0.0:8080", "http://[::ffff:127.0.0.1]:8080", "http://localhost.example.com"] {
            assert!(normalize_server(bad).is_err(), "{}", bad);
        }
    }

    #[test]
    fn rejects_junk() {
        assert!(normalize_server("example.com").is_err());
        assert!(normalize_server("ftp://example.com").is_err());
        assert!(normalize_server("https://example.com/?x=1").is_err());
        assert!(normalize_server("https://example.com/#x").is_err());
        assert!(normalize_server("https://user:pw@example.com").is_err());
        assert!(normalize_server(&format!("https://example.com/{}", "a".repeat(ADDRESS_MAX))).is_err());
    }

    #[test]
    fn proxy_settings() {
        let manual = |url: &str| ProxyConfig { mode: ProxyMode::Manual, url: url.into() };
        // Only manual keeps an address.
        let system = normalize_proxy(&ProxyConfig { mode: ProxyMode::System, url: "http://x:1".into() }).unwrap();
        assert_eq!(system, ProxyConfig::default());
        let p = normalize_proxy(&manual(" http://Proxy.Example:3128/ ")).unwrap();
        assert_eq!(p.url, "http://proxy.example:3128");
        for ok in ["https://p:443", "socks5://127.0.0.1:1080", "socks5h://user:pw@p:1080", "http://user:pw@p:8080"] {
            assert!(normalize_proxy(&manual(ok)).is_ok(), "{}", ok);
        }
        for bad in ["", "p:3128", "ftp://p:21", "http://p:3128/path", "http://p:3128/?q", "socks4://p:1080"] {
            assert!(normalize_proxy(&manual(bad)).is_err(), "{:?}", bad);
        }
    }

    #[test]
    fn config_file_format() {
        let c: CloudConfig = serde_json::from_str(r#"{"server":"https://s.example","proxy":{"mode":"manual","url":"socks5h://p:1080"}}"#).unwrap();
        assert_eq!(c.base(), "https://s.example");
        assert_eq!(c.proxy.mode, ProxyMode::Manual);
        // Missing fields are the defaults.
        let d: CloudConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(d, CloudConfig::default());
        assert_eq!(d.base(), CLOUD_API_BASE);
    }

    // One HTTP exchange on a listener: the request's first line, after
    // answering with `reply`.
    fn serve_once(listener: TcpListener, reply: &'static str) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let _ = s.write_all(reply.as_bytes());
            String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string()
        })
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    // A redirect isn't followed: the token header and body would go wherever
    // it points. The second server must never hear from the client.
    #[test]
    fn redirects_are_not_followed() {
        let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
        let elsewhere_addr = elsewhere.local_addr().unwrap();
        elsewhere.set_nonblocking(true).unwrap();
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", first.local_addr().unwrap());
        let reply: &'static str = Box::leak(
            format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{}/auth/login\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", elsewhere_addr)
                .into_boxed_str(),
        );
        let seen = serve_once(first, reply);
        let client = build_client(&base, &ProxyConfig::default(), Duration::from_secs(5), "").unwrap();
        let status = rt().block_on(async {
            client
                .post(format!("{}/auth/login", base))
                .header("X-Auth-Token", "secret-token")
                .body("{\"password\":\"pw\"}")
                .send()
                .await
                .unwrap()
                .status()
        });
        assert_eq!(status.as_u16(), 307);
        assert_eq!(seen.join().unwrap(), "POST /auth/login HTTP/1.1");
        std::thread::sleep(Duration::from_millis(200));
        assert!(elsewhere.accept().is_err(), "the redirect was followed");
    }

    // A manual proxy carries requests to other servers; a server on this
    // machine is reached directly even then.
    #[test]
    fn manual_proxy_is_used_but_not_for_loopback() {
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let seen = serve_once(proxy, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let cfg = ProxyConfig { mode: ProxyMode::Manual, url: proxy_url.clone() };
        let client = build_client("https://sync.example.invalid", &cfg, Duration::from_secs(5), "").unwrap();
        let _ = rt().block_on(async { client.get("https://sync.example.invalid/health").send().await });
        assert_eq!(seen.join().unwrap(), "CONNECT sync.example.invalid:443 HTTP/1.1");

        let local = TcpListener::bind("127.0.0.1:0").unwrap();
        let local_base = format!("http://{}", local.local_addr().unwrap());
        let reached = serve_once(local, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let client = build_client(&local_base, &cfg, Duration::from_secs(5), "").unwrap();
        let status = rt().block_on(async { client.get(format!("{}/health", local_base)).send().await.unwrap().status() });
        assert_eq!(status.as_u16(), 200);
        assert_eq!(reached.join().unwrap(), "GET /health HTTP/1.1");
    }

    // A SOCKS5 proxy is spoken to as one.
    #[test]
    fn socks5_proxy_is_used() {
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let cfg = ProxyConfig { mode: ProxyMode::Manual, url: format!("socks5h://{}", proxy.local_addr().unwrap()) };
        let greeting = std::thread::spawn(move || {
            let (mut s, _) = proxy.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = [0u8; 16];
            let n = s.read(&mut buf).unwrap_or(0);
            buf[..n].to_vec()
        });
        let client = build_client("https://sync.example.invalid", &cfg, Duration::from_secs(5), "").unwrap();
        let _ = rt().block_on(async { client.get("https://sync.example.invalid/health").send().await });
        let hello = greeting.join().unwrap();
        assert_eq!(hello.first(), Some(&5u8), "not a SOCKS5 greeting: {:?}", hello);
    }

    #[test]
    fn cert_pins() {
        let fp = format!("SHA256:{}", "A".repeat(43));
        assert_eq!(normalize_cert("https://sync.example.com", "").unwrap(), "");
        assert_eq!(normalize_cert("https://sync.example.com", &format!(" {fp} ")).unwrap(), fp);
        assert_eq!(normalize_cert("", "").unwrap(), "");
        // Only for a self-hosted https server.
        assert!(normalize_cert("", &fp).is_err(), "the default server");
        assert!(normalize_cert("http://127.0.0.1:8080", &fp).is_err(), "plain http");
        let (short, padded) = (format!("SHA256:{}", "A".repeat(42)), format!("SHA256:{}==", "A".repeat(43)));
        for bad in ["SHA256:", "SHA256:abc", "sha256:AAAA", "MD5:AAAA", short.as_str(), padded.as_str()] {
            assert!(normalize_cert("https://sync.example.com", bad).is_err(), "{bad}");
        }
        // Kept in the file only when there is one.
        let c = CloudConfig { server: "https://s.example".into(), proxy: ProxyConfig::default(), cert: fp.clone() };
        let back: CloudConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        let none = CloudConfig { cert: String::new(), ..c };
        assert!(!serde_json::to_string(&none).unwrap().contains("cert"));
    }

    // Two throwaway self-signed certificates (P-256, CN sync-test-a / -b, no
    // name for 127.0.0.1) and their keys, made for these tests only.
    const CERT_A: &str = "MIIBgzCCASmgAwIBAgIUDgD3qQn5Mzt888pJq0egASGahmUwCgYIKoZIzj0EAwIwFjEUMBIGA1UEAwwLc3luYy10ZXN0LWEwIBcNMjYxMjExMDAxNzMxWhgPMjEyNjExMTcwMDE3MzFaMBYxFDASBgNVBAMMC3N5bmMtdGVzdC1hMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEkWytVmYHFNZ9OK36vHry50p61JJ0Y76PqTKOz9bisQIFRAoEEv/fxt4fjXEqUUI//XvRwDe6N9GZOkbDa0oRPqNTMFEwHQYDVR0OBBYEFJzwQ8PQJipSDG96obYEXPYJFL4SMB8GA1UdIwQYMBaAFJzwQ8PQJipSDG96obYEXPYJFL4SMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSAAwRQIgVvBK7pePboUYnSOa60wQcAkdZNFFZ/MxVQp+V5Y7gfsCIQCiVaVP/TS9optcywLn9hwStF56ZgvOr/ci5JfdLJzLdA==";
    const KEY_A: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgfAnABkdSYQN3YPLIdsbvCYjEez8a+humKd4F/WPEeN6hRANCAASRbK1WZgcU1n04rfq8evLnSnrUknRjvo+pMo7P1uKxAgVECgQS/9/G3h+NcSpRQj/9e9HAN7o30Zk6RsNrShE+";
    const CERT_B: &str = "MIIBhDCCASmgAwIBAgIUS0oilSEAkh/F5odL+1bq/B74uocwCgYIKoZIzj0EAwIwFjEUMBIGA1UEAwwLc3luYy10ZXN0LWIwIBcNMjYxMjExMDAxNzMxWhgPMjEyNjExMTcwMDE3MzFaMBYxFDASBgNVBAMMC3N5bmMtdGVzdC1iMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEgdS39wu3vwi/njZky0fE9t7nrdWATSTd0UzfmYrEbg0Ua0GIoxWY4fUeiQEXxy+T5Rr8r19oNEPbMh1E17PqVaNTMFEwHQYDVR0OBBYEFP2TTLgUsBOHKF23M+YhyYQ/8suhMB8GA1UdIwQYMBaAFP2TTLgUsBOHKF23M+YhyYQ/8suhMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSQAwRgIhAKnbVoIYe5ryTCZIETTd01kF7xrNEYu3AY+E68xnYAJUAiEAiOtBboKM7S5f/bX23lLL2cH6018JnVDUR3Qj8G85W20=";
    const KEY_B: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQghNyKZXhYI2RiRRWUniYHfRN8bf0qNw6uETMP/KA+ZsyhRANCAASB1Lf3C7e/CL+eNmTLR8T23uet1YBNJN3RTN+ZisRuDRRrQYijFZjh9R6JARfHL5PlGvyvX2g0Q9syHUTXs+pV";

    fn der(b64: &str) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    // An https server on 127.0.0.1 with the certificate `cert` that answers
    // one request with 200: its base URL, and whether a request came.
    fn serve_tls_once(cert: &str, key: &str) -> (String, std::thread::JoinHandle<bool>) {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(der(cert))],
                rustls::pki_types::PrivateKeyDer::Pkcs8(der(key).into()),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            let mut buf = [0u8; 4096];
            match tls.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
                    let _ = tls.flush();
                    true
                }
                _ => false,
            }
        });
        (base, served)
    }

    // A certificate no public authority vouches for: refused, and its
    // fingerprint is what the check keeps for the user.
    #[test]
    fn unknown_certificate_is_refused_and_shown() {
        let (base, served) = serve_tls_once(CERT_A, KEY_A);
        let (client, refused) = build_checking_client(&base, &ProxyConfig::default(), Duration::from_secs(5), "").unwrap();
        let sent = rt().block_on(async { client.get(format!("{base}/health")).send().await });
        assert!(sent.is_err(), "an unknown certificate was taken");
        assert_eq!(refused.lock().unwrap().clone(), Some(crate::rdp_client::cert_fingerprint(&der(CERT_A))));
        assert!(!served.join().unwrap(), "a request went to a server whose certificate was refused");
        // The everyday client refuses it too.
        let (base, served) = serve_tls_once(CERT_A, KEY_A);
        let client = build_client(&base, &ProxyConfig::default(), Duration::from_secs(5), "").unwrap();
        assert!(rt().block_on(async { client.get(format!("{base}/health")).send().await }).is_err());
        assert!(!served.join().unwrap());
    }

    // The pinned certificate is taken, although its name isn't the address.
    #[test]
    fn pinned_certificate_is_taken() {
        let pin = crate::rdp_client::cert_fingerprint(&der(CERT_A));
        let (base, served) = serve_tls_once(CERT_A, KEY_A);
        let client = build_client(&base, &ProxyConfig::default(), Duration::from_secs(5), &pin).unwrap();
        let resp = rt().block_on(async { client.get(format!("{base}/health")).send().await.unwrap() });
        assert_eq!(resp.status().as_u16(), 200);
        assert!(served.join().unwrap());
        let (base, served) = serve_tls_once(CERT_A, KEY_A);
        let (client, refused) = build_checking_client(&base, &ProxyConfig::default(), Duration::from_secs(5), &pin).unwrap();
        assert_eq!(rt().block_on(async { client.get(format!("{base}/health")).send().await.unwrap().status().as_u16() }), 200);
        assert!(served.join().unwrap());
        assert_eq!(refused.lock().unwrap().clone(), None);
    }

    // Another certificate than the pinned one: refused, with the new one's
    // fingerprint in the error and kept for the check.
    #[test]
    fn changed_certificate_is_refused() {
        let pin = crate::rdp_client::cert_fingerprint(&der(CERT_A));
        let now = crate::rdp_client::cert_fingerprint(&der(CERT_B));
        let (base, served) = serve_tls_once(CERT_B, KEY_B);
        let client = build_client(&base, &ProxyConfig::default(), Duration::from_secs(5), &pin).unwrap();
        let err = rt().block_on(async { client.get(format!("{base}/health")).send().await }).unwrap_err();
        let msg = cloud::describe_send_error(&err);
        assert!(msg.contains("has changed") && msg.contains(&now), "{msg}");
        assert!(!served.join().unwrap());
        let (base, served) = serve_tls_once(CERT_B, KEY_B);
        let (client, refused) = build_checking_client(&base, &ProxyConfig::default(), Duration::from_secs(5), &pin).unwrap();
        assert!(rt().block_on(async { client.get(format!("{base}/health")).send().await }).is_err());
        assert_eq!(refused.lock().unwrap().clone(), Some(now));
        assert!(!served.join().unwrap());
    }
}

//! RD Gateway (#475): the built-in RDP client (rdp_client.rs) reaches a
//! server through Microsoft's Remote Desktop Gateway (MS-TSGU), over HTTPS.
//! The gateway's tunnel takes the place of the TCP connection; the RDP
//! server's own certificate and NLA login go on inside it as before.
//!
//! A server's gateway is `servers.rdp_gateway` ("host" or "host:port", 443
//! when left out), synced with the server like the rest of its route (and
//! held as a move in a shared profile, approvals.rs). Its login is
//! `servers.rdp_gateway_credential_id`, a saved login, or none for the
//! server's own. The login goes with NTLM only, like the RDP login, and is
//! tied to the gateway's TLS certificate, which Windows' gateway asks for
//! unless its administrator turned that off.
//!
//! The gateway's certificate: one this computer trusts is taken; any other is
//! pinned the way the RDP server's is (known_hosts, `CERT_KIND`). The check
//! inside IronRDP is synchronous, so the certificate is fetched first
//! (`probe`), asked about, and the real connection then takes exactly the one
//! the user accepted. The gateway's consent message (a notice the user must
//! accept) is asked about in the tab.
//!
//! Desktop only: the check of the certificate reads the system's trust store,
//! which IronRDP can't on Android and iOS.

/// known_hosts rows of a gateway's certificate, a kind of their own.
pub const CERT_KIND: &str = "rdp-gateway-certificate";
/// The port a gateway address without one has.
pub const DEFAULT_PORT: u16 = 443;

/// A gateway address as `servers.rdp_gateway` keeps it: None for none. An
/// `https://` in front and a `/` at the end, as copied from a browser, are
/// left out; any other path, a user name or a bad port is refused.
pub fn normalize(addr: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = addr.map(str::trim).filter(|a| !a.is_empty()) else {
        return Ok(None);
    };
    let lower = raw.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") { &raw["https://".len()..] } else { raw };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = split(rest)?;
    Ok(Some(if port == DEFAULT_PORT { bracketed(&host) } else { format!("{}:{port}", bracketed(&host)) }))
}

/// The host (an IPv6 address without its brackets) and port of a gateway
/// address.
pub fn split(addr: &str) -> Result<(String, u16), String> {
    let bad = || format!("{addr:?} isn't a gateway address: a host name or address, and a port if it isn't 443");
    let (host, port) = if let Some(inner) = addr.strip_prefix('[') {
        let (h, after) = inner.split_once(']').ok_or_else(bad)?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or_else(bad)?),
        };
        h.parse::<std::net::Ipv6Addr>().map_err(|_| bad())?;
        (h.to_string(), port)
    } else if addr.parse::<std::net::Ipv6Addr>().is_ok() {
        (addr.to_string(), None)
    } else {
        match addr.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (addr.to_string(), None),
        }
    };
    let port = match port {
        None => DEFAULT_PORT,
        Some(p) => p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(bad)?,
    };
    crate::rdp::check_host(&host).map_err(|_| bad())?;
    Ok((host, port))
}

/// The host as a URL or `host:port` takes it.
fn bracketed(host: &str) -> String {
    if host.contains(':') { format!("[{host}]") } else { host.to_string() }
}

#[cfg(desktop)]
pub use connect_part::*;

#[cfg(desktop)]
mod connect_part {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use ironrdp_mstsgu::{GwClient, GwConnectTarget, GwErrorKind, GwExtendedAuthentication, ONLY_BASIC, STEP_LOGIN, STEP_LOGIN_ASKED_FOR, STEP_NO_LOGIN_YET};
    use ironrdp_tls::{CertificateValidation, CertificateValidationCallback};
    use zeroize::Zeroizing;

    const DIAL_LIMIT: Duration = Duration::from_secs(15);
    /// The whole setup (HTTP login, tunnel, channel), consent prompt aside.
    const SETUP_LIMIT: Duration = Duration::from_secs(45);

    /// The login the gateway is given: `DOMAIN\user` or `user@domain` as typed.
    pub struct Login {
        pub user: String,
        pub password: Zeroizing<String>,
    }

    /// What the gateway's certificate is to this computer.
    pub enum CertCheck {
        /// A certificate authority this computer trusts vouches for it, for
        /// this name: which one (`issuer_of`).
        Trusted { issuer: String },
        /// It doesn't: the certificate (DER), and why not.
        Untrusted { der: Vec<u8>, reason: String },
    }

    /// A certificate the system didn't trust, and why, kept by the check.
    type Seen = Arc<Mutex<Option<(Vec<u8>, String)>>>;

    /// The gateway's certificate, fetched with a TLS handshake of its own
    /// that sends nothing else. Through the proxy of `HTTPS_PROXY`, if one is
    /// set, as the connection after it.
    pub async fn probe(host: &str, port: u16) -> Result<CertCheck, String> {
        let endpoint = format!("{}:{port}", super::bracketed(host));
        let tcp = match tokio::time::timeout(DIAL_LIMIT, ironrdp_mstsgu::dial_gateway(&endpoint)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(unreached_text(host, &e)),
            Err(_) => return Err(format!("The RD Gateway {} didn't answer within 15 seconds", super::bracketed(host))),
        };
        let seen: Seen = Arc::new(Mutex::new(None));
        let keep = Arc::clone(&seen);
        // Called only when the system's check failed: kept, and refused.
        let callback: CertificateValidationCallback = Arc::new(move |der: &[u8], _endpoint: &str, reason: &str| {
            if let Ok(mut k) = keep.lock() {
                *k = Some((der.to_vec(), reason.to_string()));
            }
            false
        });
        let shaken = tokio::time::timeout(DIAL_LIMIT, ironrdp_tls::upgrade_with_certificate_validation_callback(tcp, host, callback)).await;
        let untrusted = seen.lock().ok().and_then(|mut s| s.take());
        match (shaken, untrusted) {
            (Ok(Ok((_, certificate))), _) => Ok(CertCheck::Trusted { issuer: issuer_of(&certificate) }),
            (_, Some((der, reason))) => Ok(CertCheck::Untrusted { der, reason }),
            (Ok(Err(e)), None) => Err(format!("TLS with the RD Gateway failed: {e}")),
            (Err(_), None) => Err("The RD Gateway didn't finish TLS within 15 seconds".into()),
        }
    }

    /// Why there is no connection to the gateway: in the system's own words,
    /// where it has some, and whether it was at the proxy.
    pub(super) fn unreached_text(host: &str, e: &ironrdp_mstsgu::Error) -> String {
        let detail = e.report().to_string();
        let through = if failing_step(&detail) == Some("the proxy") { " through the proxy set in HTTPS_PROXY" } else { "" };
        let why = std::error::Error::source(e).map(|cause| cause.to_string()).unwrap_or(detail);
        format!("Couldn't reach the RD Gateway {}{through}: {why}", super::bracketed(host))
    }

    /// Who vouches for a certificate, for the tab's log: an antivirus or a
    /// firewall that opens HTTPS connections has its own name there. The text
    /// is the issuer's to choose, so it is kept short and on one line.
    fn issuer_of(certificate: &x509_cert::Certificate) -> String {
        let name = certificate.tbs_certificate().issuer().to_string();
        name.chars().map(|c| if c.is_control() { ' ' } else { c }).take(160).collect()
    }

    /// Opens the gateway's tunnel to `server:server_port`. `accepted` is the
    /// fingerprint (rdp_client::cert_fingerprint) of the certificate the user
    /// accepted, for a gateway this computer doesn't trust; `consent` is asked
    /// about the gateway's consent message (synchronously: IronRDP's call).
    pub async fn connect(
        host: &str,
        port: u16,
        login: &Login,
        server: &str,
        server_port: u16,
        accepted: Option<String>,
        consent: &mut (dyn FnMut(&str) -> bool + Send),
    ) -> Result<(GwClient, SocketAddr), String> {
        connect_within(SETUP_LIMIT, host, port, login, server, server_port, accepted, consent).await
    }

    /// `connect`, with at most `limit` for all of it but the consent prompt.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn connect_within(
        limit: Duration,
        host: &str,
        port: u16,
        login: &Login,
        server: &str,
        server_port: u16,
        accepted: Option<String>,
        consent: &mut (dyn FnMut(&str) -> bool + Send),
    ) -> Result<(GwClient, SocketAddr), String> {
        let target = GwConnectTarget {
            gw_endpoint: format!("{}:{port}", super::bracketed(host)),
            gw_user: login.user.clone(),
            gw_pass: login.password.to_string(),
            smart_card: None,
            server: server.to_string(),
        };
        let callback: CertificateValidationCallback =
            Arc::new(move |der: &[u8], _endpoint: &str, _reason: &str| accepted.as_deref() == Some(crate::rdp_client::cert_fingerprint(der).as_str()));
        // The time the user takes to read the gateway's message isn't the
        // gateway's: the limit moves by as much.
        let until = Mutex::new(Instant::now() + limit);
        let mut asked = |message: &str| {
            let shown = Instant::now();
            let yes = consent(message);
            if let Ok(mut until) = until.lock() {
                *until += shown.elapsed();
            }
            yes
        };
        let setup = GwClient::connect_with_port_certificate_validation_and_consent(
            &target,
            "Submarine",
            server_port,
            CertificateValidation::Strict,
            Some(callback),
            &mut asked,
        );
        let limit_now = || until.lock().map(|until| *until).unwrap_or_else(|_| Instant::now());
        // In a block: the setup holds on to the target, which is wiped below.
        let out = {
            tokio::pin!(setup);
            loop {
                match tokio::time::timeout_at(limit_now().into(), &mut setup).await {
                    Ok(Ok(v)) => break Ok(v),
                    Ok(Err(e)) => break Err(error_text(e.kind(), &e.report().to_string())),
                    Err(_) if Instant::now() < limit_now() => continue,
                    Err(_) => break Err(format!("The RD Gateway didn't set up the connection within {} seconds", limit.as_secs())),
                }
            }
        };
        // The copy in the target goes as the target does; this one now.
        drop(Zeroizing::new(target.gw_pass));
        out
    }

    /// An error of the gateway's, in words. `detail` is IronRDP's report (its
    /// context and causes), which never holds the password.
    pub fn error_text(kind: &GwErrorKind, detail: &str) -> String {
        match kind {
            GwErrorKind::HttpStatus(401 | 403) => "The RD Gateway refused the login (check the gateway login in the server's settings).".into(),
            GwErrorKind::HttpStatus(s) => format!("The RD Gateway answered HTTP {s}: {detail}"),
            GwErrorKind::GatewayCode(_) => format!("The RD Gateway refused the connection: {kind}."),
            GwErrorKind::ConsentDeclined => "The RD Gateway's message wasn't accepted, so the connection wasn't made.".into(),
            GwErrorKind::InvalidGwTarget => "The RD Gateway's address isn't valid.".into(),
            GwErrorKind::UnsupportedExtendedAuthentication(GwExtendedAuthentication::SmartCard)
            | GwErrorKind::UnsupportedExtendedAuthentication(GwExtendedAuthentication::PluggableAuthentication) => {
                "The RD Gateway asks for a smart card or another sign-in this client doesn't support.".into()
            }
            _ if detail.contains(ONLY_BASIC) => "The RD Gateway only takes the password as it is (HTTP Basic). Submarine doesn't send it that way: the login goes with NTLM, which keeps the password from the gateway. Turn on NTLM or Negotiate at the gateway.".into(),
            // The gateway ended the connection at the login instead of
            // answering it: what Windows' does with one that isn't tied to its
            // certificate (#475). Ours is, so something on the way shows the
            // two sides different certificates. Only the Security log says so.
            _ if detail.contains(STEP_LOGIN) => format!(
                "The RD Gateway closed the connection at the login. The login is tied to the gateway's certificate, so this happens when a proxy, a firewall or an antivirus on the way opens the HTTPS connection. The gateway's Security log says why (Event Viewer, Windows Logs, event 4625). ({detail})"
            ),
            // It ended earlier in the sign-in, so that is no verdict on the login.
            _ if detail.contains(STEP_NO_LOGIN_YET) || detail.contains(STEP_LOGIN_ASKED_FOR) => format!(
                "The connection to the RD Gateway was cut during the sign-in, before the login was sent. Something on the way may have done that: a firewall, a VPN, or security software on this computer. ({detail})"
            ),
            GwErrorKind::Connect | GwErrorKind::PacketEof => match failing_step(detail) {
                Some(step) => format!("The connection to the RD Gateway failed at {step}: {detail}"),
                None => format!("The connection to the RD Gateway failed: {detail}"),
            },
            _ => match failing_step(detail) {
                Some(step) => format!("RD Gateway, at {step}: {detail}"),
                None => format!("RD Gateway: {detail}"),
            },
        }
    }

    /// Why the gateway ended a session by itself, for the tab's log: the RDP
    /// client only sees its connection end. None when it gave no reason, or
    /// says it ended in good order (the server or this side closed it).
    pub fn ended_text(close_code: Option<u32>) -> Option<String> {
        let code = close_code?;
        // A Windows error as it is, or as an HRESULT (0x8007xxxx).
        match code & 0xFFFF {
            0x04CA => None,
            0x59F6 => Some("The RD Gateway ended the session: its time limit for one is up.".into()),
            _ => Some(format!("The RD Gateway ended the session: {}.", GwErrorKind::GatewayCode(code))),
        }
    }

    /// The step IronRDP's report names, in a few words, for a message that says
    /// how far the connection got. None when the report names no known step.
    fn failing_step(detail: &str) -> Option<&'static str> {
        const STEPS: &[(&str, &str)] = &[
            ("proxy", "the proxy"),
            ("tcp connect", "opening the connection"),
            ("tls connect", "the TLS handshake"),
            ("http/1 out handshake", "the start of the HTTP session"),
            ("rdg authentication rounds exceeded", "the sign-in"),
            ("websocket upgrade", "the WebSocket upgrade"),
            ("rdg out data", "the gateway's outgoing channel"),
            ("read rdg out seed", "the gateway's outgoing channel"),
            ("rdg in data", "the gateway's incoming channel"),
        ];
        STEPS.iter().find(|(context, _)| detail.contains(context)).map(|&(_, step)| step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gateway_address_is_kept_short_and_checked() {
        let ok = |a: &str| normalize(Some(a)).unwrap();
        assert_eq!(ok(" gw.example.com ").as_deref(), Some("gw.example.com"));
        assert_eq!(ok("gw.example.com:443").as_deref(), Some("gw.example.com"), "443 is left out");
        assert_eq!(ok("gw.example.com:8443").as_deref(), Some("gw.example.com:8443"));
        assert_eq!(ok("https://gw.example.com/").as_deref(), Some("gw.example.com"), "as copied from a browser");
        assert_eq!(ok("HTTPS://gw.example.com:4443").as_deref(), Some("gw.example.com:4443"));
        assert_eq!(ok("2001:db8::1").as_deref(), Some("[2001:db8::1]"));
        assert_eq!(ok("[2001:db8::1]:8443").as_deref(), Some("[2001:db8::1]:8443"));
        assert_eq!((ok(""), ok("  "), normalize(None).unwrap()), (None, None, None));
        for bad in ["gw.example.com/rpc", "user@gw.example.com", "gw.example.com:0", "gw.example.com:99999", "gw example.com", "-gw", "[2001:db8::1", "[gw.example.com]:443", "gw\r\n.example.com", "http://gw.example.com"] {
            assert!(normalize(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(split("gw.example.com").unwrap(), ("gw.example.com".to_string(), 443));
        assert_eq!(split("[2001:db8::1]:8443").unwrap(), ("2001:db8::1".to_string(), 8443));
    }

    #[cfg(desktop)]
    #[test]
    fn gateway_errors_say_what_happened_without_the_password() {
        use ironrdp_mstsgu::GwErrorKind;
        let said = |k: GwErrorKind| error_text(&k, "detail");
        assert!(said(GwErrorKind::HttpStatus(401)).contains("refused the login"));
        assert!(said(GwErrorKind::HttpStatus(403)).contains("refused the login"));
        assert!(said(GwErrorKind::HttpStatus(502)).contains("HTTP 502"));
        assert!(said(GwErrorKind::ConsentDeclined).contains("wasn't accepted"));
        assert!(said(GwErrorKind::GatewayCode(0x8007_59DA)).contains("0x800759da"));
        assert!(said(GwErrorKind::Connect).contains("failed: detail"));
        // The gateway ended the connection at the login (#475).
        let cut = |step: &str| error_text(&GwErrorKind::Custom, &format!("[{step}] custom, caused by: connection error, caused by: connection reset (os error 10054)"));
        let at_login = cut(ironrdp_mstsgu::STEP_LOGIN);
        assert!(at_login.starts_with("The RD Gateway closed the connection at the login."), "{at_login}");
        assert!(at_login.contains("event 4625") && at_login.contains("os error 10054"), "{at_login}");
        // Before the login was sent it isn't the gateway's answer to it.
        for step in [ironrdp_mstsgu::STEP_NO_LOGIN_YET, ironrdp_mstsgu::STEP_LOGIN_ASKED_FOR] {
            let before = cut(step);
            assert!(before.contains("before the login was sent") && before.contains("os error 10054"), "{before}");
        }
        assert_eq!(error_text(&GwErrorKind::Custom, "something else"), "RD Gateway: something else");
        // A session the gateway ended says why, when there is a why.
        assert_eq!(ended_text(None), None);
        assert_eq!(ended_text(Some(0x4CA)), None, "ended in good order");
        assert_eq!(ended_text(Some(0x8007_04CA)), None);
        assert!(ended_text(Some(0x59F6)).unwrap().contains("its time limit"));
        assert!(ended_text(Some(0x8007_59DF)).unwrap().contains("0x800759df (E_PROXY_ALREADYDISCONNECTED)"));
        // The step the connection got to is in the message.
        assert!(error_text(&GwErrorKind::Connect, "[tcp connect] custom").contains("failed at opening the connection"));
        assert!(error_text(&GwErrorKind::Custom, "[tls connect] custom").contains("at the TLS handshake"));
        assert!(error_text(&GwErrorKind::Connect, "[rdg authentication rounds exceeded] connection error").contains("failed at the sign-in"));
    }
}

/// A connection through a gateway from end to end (#475), against a mock on
/// 127.0.0.1 that signs a client in the way Windows' does unless its
/// administrator changed it: over TLS, with NTLM, and only when the login is
/// tied to its certificate. A login that isn't ends the connection, no answer.
#[cfg(all(test, desktop))]
mod transport_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use futures::{SinkExt as _, StreamExt as _};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;
    use tokio_rustls::{TlsAcceptor, rustls, server::TlsStream};
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::{Message, protocol::Role};
    use zeroize::Zeroizing;

    use super::{Login, connect, connect_within};

    /// A throwaway self-signed certificate (P-256, CN rdp-gateway-test) and its
    /// key, made for these tests only. A gateway's own is often one the
    /// computer doesn't trust either; the tests take it as an accepted one is.
    const CERT: &str = "MIIBnzCCAUSgAwIBAgIUfruSLACJjmwWzjqXBvICK2sK0dowCgYIKoZIzj0EAwIwGzEZMBcGA1UEAwwQcmRwLWdhdGV3YXktdGVzdDAgFw0yNjEyMTkxNDE2MzFaGA8yMTI2MTEyNTE0MTYzMVowGzEZMBcGA1UEAwwQcmRwLWdhdGV3YXktdGVzdDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABAk6baUJPv0qzdXjpSk89nnyUXff14xhGrUy62N2l/emVowghurerHjwusdqFe0c6E3kid9R2UZGPLliHhbiBkajZDBiMB0GA1UdDgQWBBSppnoFQ4CpBOUGgSmMZH3ranIRRDAfBgNVHSMEGDAWgBSppnoFQ4CpBOUGgSmMZH3ranIRRDAPBgNVHRMBAf8EBTADAQH/MA8GA1UdEQQIMAaHBH8AAAEwCgYIKoZIzj0EAwIDSQAwRgIhANaMmXODWQhf5Nbg5fX6SiusnguL81VaS9HubvmHTaGSAiEAjpApw/MdCixthGFBU0x4jiZI56f6VFrea/UhFXKaDVk=";
    const KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgTzGDJo4q2boA2PYWRXyKmcBS+xj31EZeUAu7yBbDAIWhRANCAAQJOm2lCT79Ks3V46UpPPZ58lF339eMYRq1Mutjdpf3plaMIIbq3qx48LrHahXtHOhN5InfUdlGRjy5Yh4W4gZG";
    /// What ties a login to CERT: the channel binding in NTLM's last message
    /// (MS-NLMP 2.2.2.1, MsvAvChannelBindings). Worked out apart from this
    /// code, and what Windows' own NTLM client sends for this certificate.
    const BINDING: [u8; 16] = [0xe7, 0xc6, 0x78, 0x5b, 0x40, 0xc3, 0x3f, 0xff, 0xe0, 0xb3, 0xef, 0x54, 0x62, 0x75, 0x00, 0xa7];
    /// NTLM's second message, the server's challenge: the example in MS-NLMP 4.2.4.3.
    const CHALLENGE: &str = "TlRMTVNTUAACAAAADAAMADgAAAAzgoriASNFZ4mrze8AAAAAAAAAACQAJABEAAAABgBwFwAAAA9TAGUAcgB2AGUAcgACAAwARABvAG0AYQBpAG4AAQAMAFMAZQByAHYAZQByAAAAAAA=";

    /// What the mock does with a client it has signed in.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum SignedIn {
        /// Takes the WebSocket upgrade, as newer Windows Servers do.
        WebSocket,
        /// Answers with a plain 200: the tunnel is then two HTTP requests, one each way.
        TwoRequests,
        /// Turns it down with a 403.
        Refused,
        /// Doesn't take its password: a 401 with the schemes again.
        WrongPassword,
    }

    /// What the mock does once the tunnel to the server is up. In every case
    /// it keeps what the client sends (`Seen::data`).
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        /// Sends back what it gets.
        Echoes,
        /// Pings the client (and sends a pong nobody asked for), then says "hello".
        Pings,
        /// Sends this many packets of 1,000 bytes at once.
        Floods(usize),
        /// Sends that many for each packet it gets, and reads nothing meanwhile.
        Outdoes(usize),
        /// Says "bye", then the gateway closes the channel with this code.
        Closed(u32),
        /// Sends back what it gets, behind a gateway with a notice to accept.
        Notices(&'static str),
    }

    /// Where the mock ends the connection instead of answering.
    #[derive(Clone, Copy, PartialEq)]
    enum Cut {
        Nowhere,
        /// At the request that asks to log in, as something on the way might.
        BeforeTheLogin,
        /// At the login, as if it were tied to another certificate: what a
        /// proxy that opens the HTTPS connection comes to.
        AtTheLogin,
    }

    /// What the mock saw.
    #[derive(Default)]
    struct Seen {
        /// The method and the `upgrade` header of each request.
        requests: Vec<(String, bool)>,
        /// For each login offered (NTLM's last message): the scheme it came
        /// with, and whether it was tied to CERT.
        logins: Vec<(String, bool)>,
        /// The server and port the tunnel was asked for.
        asked_for: Option<(String, u16)>,
        /// What came through the tunnel.
        data: Vec<u8>,
        /// The longest packet of data.
        longest: usize,
    }

    struct Gateway {
        port: u16,
        seen: Arc<Mutex<Seen>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Gateway {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    fn der(base64: &str) -> Vec<u8> {
        BASE64.decode(base64).unwrap()
    }

    /// Starts a mock gateway that offers the login `schemes`.
    async fn gateway(schemes: &'static [&'static str], then: SignedIn, server: Server) -> Gateway {
        cutting_gateway(schemes, then, server, Cut::Nowhere).await
    }

    async fn cutting_gateway(schemes: &'static [&'static str], then: SignedIn, server: Server, cut: Cut) -> Gateway {
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der(CERT).into()], rustls::pki_types::PrivateKeyDer::Pkcs8(der(KEY).into()))
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = Arc::clone(&seen);
        // The answers of a tunnel of two requests go from the one that comes in to the one that goes out.
        let (to_out, from_in) = mpsc::unbounded_channel::<Vec<u8>>();
        let from_in = Arc::new(tokio::sync::Mutex::new(from_in));
        let task = tokio::spawn(async move {
            let mut open = tokio::task::JoinSet::new();
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, seen) = (acceptor.clone(), Arc::clone(&shared));
                let (to_out, from_in) = (to_out.clone(), Arc::clone(&from_in));
                open.spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else { return };
                    let Some(method) = sign_in(&mut tls, schemes, cut, &seen).await else { return };
                    match then {
                        SignedIn::Refused => {
                            let _ = say(&mut tls, b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
                        }
                        SignedIn::WrongPassword => {
                            let _ = say(&mut tls, unauthorized(schemes).as_bytes()).await;
                            // It would take another login on this connection.
                            let _ = sign_in(&mut tls, schemes, cut, &seen).await;
                        }
                        SignedIn::WebSocket => {
                            let _ = say(&mut tls, b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").await;
                            over_websocket(tls, server, &seen).await;
                        }
                        SignedIn::TwoRequests if method == "rdg_out_data" => out_request(tls, &mut *from_in.lock().await).await,
                        SignedIn::TwoRequests => in_request(tls, server, &seen, to_out).await,
                    }
                });
            }
        });
        Gateway { port, seen, task }
    }

    /// A 401 that offers these schemes.
    fn unauthorized(schemes: &[&str]) -> String {
        let offers: String = schemes.iter().map(|s| format!("WWW-Authenticate: {s}\r\n")).collect();
        format!("HTTP/1.1 401 Unauthorized\r\n{offers}Content-Length: 0\r\n\r\n")
    }

    /// Signs the client on this connection in. Some(the method asked for, in
    /// small letters) once it is; None when its login isn't tied to CERT, or
    /// where `cut` says.
    async fn sign_in(tls: &mut TlsStream<TcpStream>, schemes: &[&str], cut: Cut, seen: &Mutex<Seen>) -> Option<String> {
        loop {
            let head = head(tls).await?;
            let method = head.split(' ').next().unwrap_or_default().to_ascii_lowercase();
            let header = |name: &str| head.lines().find_map(|l| l.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_string()));
            let offered = header("authorization").and_then(|v| {
                let (scheme, token) = v.split_once(' ')?;
                Some((scheme.to_string(), der(token)))
            });
            seen.lock().unwrap().requests.push((method.clone(), header("upgrade").is_some()));
            // This one signs in inside the tunnel (`answers`, kind 3).
            if header("authorization").as_deref() == Some("SSPI_NTLM") {
                return Some(method);
            }
            let answer = match offered {
                None => unauthorized(schemes),
                Some((scheme, _)) if scheme == "Basic" => {
                    seen.lock().unwrap().logins.push((scheme, false));
                    return Some(method);
                }
                Some((scheme, token)) => {
                    // NTLM's message, inside SPNEGO's when the scheme is Negotiate.
                    let at = token.windows(8).position(|w| w == b"NTLMSSP\0").expect("an NTLM message");
                    if token[at + 8] == 3 {
                        let tied = token.windows(16).any(|w| w == BINDING);
                        seen.lock().unwrap().logins.push((scheme, tied));
                        return (tied && cut != Cut::AtTheLogin).then_some(method);
                    }
                    if cut == Cut::BeforeTheLogin {
                        return None;
                    }
                    let challenge = if scheme == "Negotiate" { spnego(&der(CHALLENGE)) } else { der(CHALLENGE) };
                    unauthorized(&[&format!("{scheme} {}", BASE64.encode(challenge))])
                }
            };
            say(tls, answer.as_bytes()).await.ok()?;
        }
    }

    /// Writes it all, and has TLS send it: what it keeps back for a full
    /// socket would otherwise wait for the next write.
    async fn say(tls: &mut TlsStream<TcpStream>, bytes: &[u8]) -> std::io::Result<()> {
        tls.write_all(bytes).await?;
        tls.flush().await
    }

    /// One HTTP request's head, up to its blank line. None at the end of the connection.
    async fn head(tls: &mut TlsStream<TcpStream>) -> Option<String> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(tls.read_u8().await.ok()?);
        }
        Some(String::from_utf8(head).unwrap())
    }

    /// The challenge as SPNEGO answers with it: "go on", NTLM picked, the challenge.
    fn spnego(challenge: &[u8]) -> Vec<u8> {
        fn element(tag: u8, content: &[u8]) -> Vec<u8> {
            let length = u8::try_from(content.len()).unwrap();
            let mut out = if length < 0x80 { vec![tag, length] } else { vec![tag, 0x81, length] };
            out.extend_from_slice(content);
            out
        }
        let ntlm = [0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a];
        let fields = [
            element(0xa0, &element(0x0a, &[1])),
            element(0xa1, &element(0x06, &ntlm)),
            element(0xa2, &element(0x04, challenge)),
        ];
        element(0xa1, &element(0x30, &fields.concat()))
    }

    fn packet(kind: u16, body: &[u8]) -> Vec<u8> {
        let length = u32::try_from(8 + body.len()).unwrap();
        [&kind.to_le_bytes()[..], &[0, 0], &length.to_le_bytes(), body].concat()
    }

    fn data(bytes: &[u8]) -> Vec<u8> {
        packet(10, &[&u16::try_from(bytes.len()).unwrap().to_le_bytes()[..], bytes].concat())
    }

    /// What the gateway sends back for one packet of the client's.
    fn answers(got: &[u8], server: Server, seen: &Mutex<Seen>) -> Vec<Vec<u8>> {
        let mut seen = seen.lock().unwrap();
        match got[0] {
            // The handshake: no error, version 1.0, and the login the client is after.
            1 => vec![packet(2, &[0, 0, 0, 0, 1, 0, 0, 0, got[12], got[13]])],
            // A login inside the tunnel: the challenge for NTLM's first message, and an empty
            // answer to its last, or an error when that isn't tied to CERT.
            3 => {
                if got[14 + 8] == 1 {
                    let challenge = der(CHALLENGE);
                    let length = u16::try_from(challenge.len()).unwrap().to_le_bytes();
                    return vec![packet(3, &[&[0; 4][..], &length, &challenge].concat())];
                }
                let tied = got.windows(16).any(|w| w == BINDING);
                seen.logins.push(("SSPI_NTLM".to_string(), tied));
                vec![packet(3, &if tied { [0; 6] } else { [0x0C, 0x03, 0x09, 0x80, 0, 0] })]
            }
            // The tunnel, and the right to it.
            4 => match server {
                // The notice comes with it: field 0x10, its length, the text.
                Server::Notices(text) => {
                    let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                    let length = u16::try_from(text.len()).unwrap().to_le_bytes();
                    vec![packet(5, &[&[0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0], &length[..], &text].concat())]
                }
                _ => vec![packet(5, &[0; 10])],
            },
            6 => vec![packet(7, &[0; 8])],
            // The channel to a server: its port, then its name.
            8 => {
                let name: Vec<u16> = got[16..].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                seen.asked_for = Some((String::from_utf16(&name).unwrap().trim_end_matches('\0').to_string(), u16::from_le_bytes([got[10], got[11]])));
                let mut out = vec![packet(9, &[0; 8])];
                match server {
                    Server::Floods(packets) => out.extend((0..packets).map(|_| data(&[b'x'; 1000]))),
                    Server::Closed(code) => out.extend([data(b"bye"), packet(0x10, &code.to_le_bytes())]),
                    Server::Echoes | Server::Pings | Server::Outdoes(_) | Server::Notices(_) => {}
                }
                out
            }
            10 => {
                let bytes = &got[10..];
                assert_eq!(usize::from(u16::from_le_bytes([got[8], got[9]])), bytes.len(), "a packet says how much data it has");
                seen.data.extend_from_slice(bytes);
                seen.longest = seen.longest.max(bytes.len());
                match server {
                    Server::Echoes | Server::Notices(_) => vec![data(bytes)],
                    Server::Outdoes(packets) => (0..packets).map(|_| data(&[b'x'; 1000])).collect(),
                    _ => Vec::new(),
                }
            }
            // The client's answer to a closed channel.
            0x11 => Vec::new(),
            other => panic!("a packet of kind {other}"),
        }
    }

    async fn over_websocket(tls: TlsStream<TcpStream>, server: Server, seen: &Mutex<Seen>) {
        let mut socket = WebSocketStream::from_raw_socket(tls, Role::Server, None).await;
        while let Some(Ok(message)) = socket.next().await {
            let Message::Binary(got) = message else { continue };
            for answer in answers(&got, server, seen) {
                let _ = socket.send(Message::Binary(answer.into())).await;
            }
            if got[0] == 8 && server == Server::Pings {
                for message in [Message::Ping(vec![1].into()), Message::Pong(Vec::new().into()), Message::Binary(data(b"hello").into())] {
                    let _ = socket.send(message).await;
                }
            }
        }
    }

    /// A piece of a chunked body.
    fn chunk(bytes: &[u8]) -> Vec<u8> {
        [format!("{:x}\r\n", bytes.len()).as_bytes(), bytes, b"\r\n"].concat()
    }

    /// The request whose answer never ends: ten bytes of nothing, then the gateway's packets.
    async fn out_request(mut tls: TlsStream<TcpStream>, packets: &mut mpsc::UnboundedReceiver<Vec<u8>>) {
        let _ = say(&mut tls, b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").await;
        let _ = say(&mut tls, &chunk(&[0; 10])).await;
        while let Some(packet) = packets.recv().await {
            if say(&mut tls, &chunk(&packet)).await.is_err() {
                return;
            }
        }
    }

    /// The request whose body never ends: the client's packets.
    async fn in_request(mut tls: TlsStream<TcpStream>, server: Server, seen: &Mutex<Seen>, to_out: mpsc::UnboundedSender<Vec<u8>>) {
        let _ = say(&mut tls, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
        let Some(_) = head(&mut tls).await else { return };
        let mut body = Vec::new();
        loop {
            let mut size = Vec::new();
            while !size.ends_with(b"\r\n") {
                let Ok(byte) = tls.read_u8().await else { return };
                size.push(byte);
            }
            let size = usize::from_str_radix(std::str::from_utf8(&size).unwrap().trim(), 16).unwrap();
            let mut piece = vec![0; size + 2];
            if tls.read_exact(&mut piece).await.is_err() || size == 0 {
                return;
            }
            body.extend_from_slice(&piece[..size]);
            while body.len() >= 8 {
                let length = u32::from_le_bytes([body[4], body[5], body[6], body[7]]) as usize;
                if body.len() < length {
                    break;
                }
                let got: Vec<u8> = body.drain(..length).collect();
                for answer in answers(&got, server, seen) {
                    let _ = to_out.send(answer);
                }
            }
        }
    }

    /// Opens a tunnel through the mock the way the app does, its certificate accepted before.
    async fn open(gateway: &Gateway) -> Result<ironrdp_mstsgu::GwClient, String> {
        let login = Login { user: r"LAB\alice".into(), password: Zeroizing::new("gw-pass".into()) };
        let accepted = Some(crate::rdp_client::cert_fingerprint(&der(CERT)));
        let opening = async {
            connect("127.0.0.1", gateway.port, &login, "10.10.10.10", 3390, accepted, &mut |_| true).await.map(|(client, _)| client)
        };
        tokio::time::timeout(Duration::from_secs(20), opening).await.expect("the gateway answers at once")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_login_is_tied_to_the_gateways_certificate() {
        // Windows offers both schemes, and NTLM's own is taken: some gateways
        // that offer both can't read what Negotiate wraps it in. One that
        // offers Negotiate alone gets that.
        for (schemes, taken) in [(&["Negotiate", "NTLM"][..], "NTLM"), (&["NTLM"], "NTLM"), (&["Negotiate"], "Negotiate")] {
            let gateway = gateway(schemes, SignedIn::WebSocket, Server::Echoes).await;
            let mut tunnel = open(&gateway).await.unwrap_or_else(|e| panic!("{schemes:?}: {e}"));
            tunnel.write_all(b"hello").await.unwrap();
            let mut back = [0; 5];
            tunnel.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"hello");
            let seen = gateway.seen.lock().unwrap();
            assert_eq!(seen.logins, [(taken.to_string(), true)], "{schemes:?}: one login, tied to the certificate");
            assert_eq!(seen.asked_for, Some(("10.10.10.10".to_string(), 3390)));
            assert!(seen.requests.iter().all(|(method, upgrade)| method == "rdg_out_data" && *upgrade), "{:?}", seen.requests);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_gateway_without_websockets_gets_two_logins_tied_to_it() {
        let gateway = gateway(&["Negotiate", "NTLM"], SignedIn::TwoRequests, Server::Echoes).await;
        let mut tunnel = open(&gateway).await.unwrap();
        tunnel.write_all(b"hello").await.unwrap();
        let mut back = [0; 5];
        tunnel.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"hello");
        let seen = gateway.seen.lock().unwrap();
        let login = ("NTLM".to_string(), true);
        assert_eq!(seen.logins, [login.clone(), login], "one for each way, each on a connection of its own");
        assert!(seen.requests.iter().any(|(method, _)| method == "rdg_in_data"), "{:?}", seen.requests);
    }

    // The gateway picks it (MS-TSGU's extended authentication), and could
    // have picked it to get a login that is tied to nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_login_inside_the_tunnel_is_tied_to_the_gateway_too() {
        for then in [SignedIn::WebSocket, SignedIn::TwoRequests] {
            let gateway = gateway(&["SSPI_NTLM", "NTLM"], then, Server::Echoes).await;
            let mut tunnel = open(&gateway).await.unwrap_or_else(|e| panic!("{then:?}: {e}"));
            tunnel.write_all(b"hello").await.unwrap();
            let mut back = [0; 5];
            tunnel.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"hello");
            assert_eq!(gateway.seen.lock().unwrap().logins, [("SSPI_NTLM".to_string(), true)], "{then:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_certificate_is_looked_at_before_anything_is_asked() {
        let gateway = gateway(&["NTLM"], SignedIn::WebSocket, Server::Echoes).await;
        let super::CertCheck::Untrusted { der: shown, .. } = super::probe("127.0.0.1", gateway.port).await.unwrap() else {
            panic!("a throwaway certificate is trusted");
        };
        assert!(shown == der(CERT));
        assert!(gateway.seen.lock().unwrap().requests.is_empty());
        // Where nothing listens, the system says why.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let said = super::probe("127.0.0.1", closed).await.err().unwrap();
        assert!(said.starts_with("Couldn't reach the RD Gateway 127.0.0.1: ") && said.contains("os error"), "{said}");
    }

    #[test]
    fn the_proxy_is_read_as_other_programs_read_it() {
        let proxy = |value: &str| ironrdp_mstsgu::test_support::proxy_summary("gw.example.com", Some(value), None, None, None);
        for http in ["proxy.lan:3128", "http://proxy.lan:3128", " http://proxy.lan:3128/ ", "http://user:secret@proxy.lan:3128"] {
            assert_eq!(proxy(http).unwrap().as_deref(), Some("http://proxy.lan:3128"), "{http}");
        }
        assert_eq!(proxy("socks5h://proxy.lan").unwrap().as_deref(), Some("socks5h://proxy.lan:1080"));
        for none in ["", "  "] {
            assert_eq!(proxy(none).unwrap(), None);
        }
        assert!(proxy("ftp://proxy.lan").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_login_the_gateway_turns_down_is_offered_once() {
        for schemes in [&["Negotiate", "NTLM"][..], &["Negotiate"]] {
            for then in [SignedIn::Refused, SignedIn::WrongPassword] {
                let gateway = gateway(schemes, then, Server::Echoes).await;
                let Err(said) = open(&gateway).await else { panic!("the gateway turned it down") };
                assert!(said.contains("refused the login"), "{schemes:?}: {said}");
                assert_eq!(gateway.seen.lock().unwrap().logins.len(), 1, "a second try could lock the account");
            }
        }
    }

    // HTTP Basic is the password itself, for whoever answers for the gateway.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_password_is_never_sent_as_it_is() {
        let gateway = gateway(&["Basic realm=\"gw\""], SignedIn::WebSocket, Server::Echoes).await;
        let Err(said) = open(&gateway).await else { panic!("it signed in with Basic") };
        assert!(said.contains("HTTP Basic"), "{said}");
        let seen = gateway.seen.lock().unwrap();
        assert!(seen.logins.is_empty(), "{:?}", seen.logins);
        assert_eq!(seen.requests.len(), 1, "it isn't asked again");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cut_connection_says_how_far_the_sign_in_was() {
        for (cut, logins, says) in [(Cut::BeforeTheLogin, 0, "before the login was sent"), (Cut::AtTheLogin, 1, "closed the connection at the login")] {
            let gateway = cutting_gateway(&["Negotiate", "NTLM"], SignedIn::WebSocket, Server::Echoes, cut).await;
            let Err(said) = open(&gateway).await else { panic!("the connection was cut") };
            assert!(said.contains(says), "{said}");
            assert_eq!(gateway.seen.lock().unwrap().logins.len(), logins, "no second try");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_write_goes_through_in_pieces() {
        // A long paste or a file: the app copies into the tunnel 8 KB at a time.
        for then in [SignedIn::WebSocket, SignedIn::TwoRequests] {
            let gateway = gateway(&["NTLM"], then, Server::Echoes).await;
            let tunnel = open(&gateway).await.unwrap();
            let sent: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
            let (mut from, mut to) = tokio::io::split(tunnel);
            let mut back = Vec::with_capacity(sent.len());
            let both = async {
                tokio::join!(to.write_all(&sent), async {
                    while back.len() < sent.len() {
                        from.read_buf(&mut back).await?;
                    }
                    Ok::<_, std::io::Error>(())
                })
            };
            let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
            let there = gateway.seen.lock().unwrap().data.len();
            let Ok((wrote, read)) = ended else { panic!("{then:?}: it stands still, {there} bytes there and {} back", back.len()) };
            wrote.unwrap();
            read.unwrap();
            assert!(back == sent, "what comes back is what went in");
            let seen = gateway.seen.lock().unwrap();
            assert!(seen.data == sent && seen.longest <= 8192, "the longest packet had {} bytes", seen.longest);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_picture_goes_on_while_a_file_goes_up() {
        // A server that sends a lot, and reads nothing while it does (xrdp, for
        // one). The tunnel has to go on reading while it waits to send, or each
        // end waits for the other for good.
        const UP: usize = 3_000_000;
        const PACKETS: usize = 30;
        let gateway = gateway(&["NTLM"], SignedIn::WebSocket, Server::Outdoes(PACKETS)).await;
        let (mut from, mut to) = tokio::io::split(open(&gateway).await.unwrap());
        let down = UP.div_ceil(8192) * PACKETS * 1000;
        let file = vec![7; UP];
        let mut got = 0;
        let both = async {
            tokio::join!(to.write_all(&file), async {
                let mut screen = vec![0; 64 * 1024];
                while got < down {
                    got += from.read(&mut screen).await?;
                }
                Ok::<_, std::io::Error>(())
            })
        };
        let ended = tokio::time::timeout(Duration::from_secs(20), both).await;
        let there = gateway.seen.lock().unwrap().data.len();
        let Ok((wrote, read)) = ended else { panic!("it stands still: {there} of {UP} bytes went up, {got} of {down} came down") };
        wrote.unwrap();
        read.unwrap();
        assert_eq!((there, got), (UP, down));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_ping_is_no_data_of_the_servers() {
        let gateway = gateway(&["NTLM"], SignedIn::WebSocket, Server::Pings).await;
        let mut tunnel = open(&gateway).await.unwrap();
        let mut got = [0; 5];
        tokio::time::timeout(Duration::from_secs(10), tunnel.read_exact(&mut got)).await.expect("the data comes").unwrap();
        assert_eq!(&got, b"hello");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keys_go_out_while_the_screen_is_behind() {
        let gateway = gateway(&["NTLM"], SignedIn::WebSocket, Server::Floods(64)).await;
        let mut tunnel = open(&gateway).await.unwrap();
        // Nothing is read yet: the picture waits, a key doesn't.
        tokio::time::sleep(Duration::from_millis(300)).await;
        tunnel.write_all(b"key").await.unwrap();
        let arrived = async {
            while gateway.seen.lock().unwrap().data != b"key" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), arrived).await.expect("the key arrives while the screen waits");
        // And the picture is all there, in order, when it is read.
        let mut screen = vec![0; 64 * 1000];
        tokio::time::timeout(Duration::from_secs(10), tunnel.read_exact(&mut screen)).await.expect("the picture comes").unwrap();
        assert!(screen.iter().all(|b| *b == b'x'));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reading_the_gateways_notice_takes_none_of_its_time() {
        let login = Login { user: "alice".into(), password: Zeroizing::new("gw-pass".into()) };
        let accepted = || Some(crate::rdp_client::cert_fingerprint(&der(CERT)));
        let limit = Duration::from_secs(3);
        let gateway = gateway(&["NTLM"], SignedIn::WebSocket, Server::Notices("Authorized use only.")).await;
        let mut shown = Vec::new();
        // Longer than the whole limit. The app's own prompt waits like this too.
        let mut read_it = |text: &str| {
            shown.push(text.to_string());
            std::thread::sleep(limit + Duration::from_millis(200));
            true
        };
        let opened = connect_within(limit, "127.0.0.1", gateway.port, &login, "10.10.10.10", 3390, accepted(), &mut read_it).await;
        assert!(opened.is_ok(), "{:?}", opened.err());
        assert_eq!(shown, ["Authorized use only."]);
        let declined = connect("127.0.0.1", gateway.port, &login, "10.10.10.10", 3390, accepted(), &mut |_| false).await;
        assert!(declined.err().is_some_and(|said| said.contains("wasn't accepted")));
        // A gateway that says nothing at all still meets the limit.
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let nothing = connect_within(Duration::from_secs(1), "127.0.0.1", port, &login, "10.10.10.10", 3390, accepted(), &mut |_| true).await;
        assert!(nothing.err().is_some_and(|said| said.contains("within 1 seconds")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_the_gateway_ends_keeps_its_reason() {
        for then in [SignedIn::WebSocket, SignedIn::TwoRequests] {
            let gateway = gateway(&["NTLM"], then, Server::Closed(0x59F6)).await;
            let mut tunnel = open(&gateway).await.unwrap();
            let mut got = Vec::new();
            // What came before the end is still read.
            let end = tokio::time::timeout(Duration::from_secs(10), tunnel.read_to_end(&mut got)).await.expect("it ends");
            assert_eq!((got.as_slice(), end.unwrap_err().kind()), (&b"bye"[..], std::io::ErrorKind::UnexpectedEof));
            assert_eq!(tunnel.close_code(), Some(0x59F6));
        }
    }

    /// Which hash of the certificate ties a login to it, by how the certificate
    /// is signed: as Windows' own TLS answers for a certificate of each kind
    /// (its SECPKG_ATTR_ENDPOINT_BINDINGS, asked on Windows 11).
    #[test]
    fn the_binding_hashes_the_certificate_as_windows_does() {
        use sha2::{Digest as _, Sha256, Sha384, Sha512};
        let cert = der(CERT);
        let tied = |signed_with: &str| ironrdp_mstsgu::test_support::tls_server_end_point(&cert, signed_with);
        let with = |hash: &[u8]| Some([b"tls-server-end-point:".as_slice(), hash].concat());
        for sha256 in ["1.2.840.113549.1.1.5", "1.2.840.113549.1.1.11", "1.2.840.10045.4.3.2"] {
            assert_eq!(tied(sha256), with(&Sha256::digest(&cert)), "{sha256}");
        }
        assert_eq!(tied("1.2.840.113549.1.1.10"), with(&Sha256::digest(&cert)), "RSA-PSS, whatever hash it names");
        for sha384 in ["1.2.840.113549.1.1.12", "1.2.840.10045.4.3.3"] {
            assert_eq!(tied(sha384), with(&Sha384::digest(&cert)), "{sha384}");
        }
        assert_eq!(tied("1.2.840.113549.1.1.13"), with(&Sha512::digest(&cert)), "RSA with SHA-512");
        assert_eq!(tied("1.3.101.112"), None, "Ed25519 has no hash to take");
    }
}

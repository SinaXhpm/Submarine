//! RD Gateway (#475): the built-in RDP client (rdp_client.rs) reaches a
//! server through Microsoft's Remote Desktop Gateway (MS-TSGU), over HTTPS.
//! The gateway's tunnel takes the place of the TCP connection; the RDP
//! server's own certificate and NLA login go on inside it as before.
//!
//! A server's gateway is `servers.rdp_gateway` ("host" or "host:port", 443
//! when left out), synced with the server like the rest of its route (and
//! held as a move in a shared profile, approvals.rs). Its login is
//! `servers.rdp_gateway_credential_id`, a saved login, or none for the
//! server's own. The login goes with NTLM only, like the RDP login.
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
    use std::time::Duration;

    use ironrdp_mstsgu::{GwClient, GwConnectTarget, GwErrorKind, GwExtendedAuthentication};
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
        /// A certificate authority this computer trusts vouches for it, for this name.
        Trusted,
        /// It doesn't: the certificate (DER), and why not.
        Untrusted { der: Vec<u8>, reason: String },
    }

    /// A certificate the system didn't trust, and why, kept by the check.
    type Seen = Arc<Mutex<Option<(Vec<u8>, String)>>>;

    /// The gateway's certificate, fetched with a TLS handshake of its own
    /// that sends nothing else.
    pub async fn probe(host: &str, port: u16) -> Result<CertCheck, String> {
        let tcp = match tokio::time::timeout(DIAL_LIMIT, tokio::net::TcpStream::connect((host, port))).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(format!("Couldn't reach the RD Gateway {}: {e}", super::bracketed(host))),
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
            (Ok(Ok(_)), _) => Ok(CertCheck::Trusted),
            (_, Some((der, reason))) => Ok(CertCheck::Untrusted { der, reason }),
            (Ok(Err(e)), None) => Err(format!("TLS with the RD Gateway failed: {e}")),
            (Err(_), None) => Err("The RD Gateway didn't finish TLS within 15 seconds".into()),
        }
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
        let target = GwConnectTarget {
            gw_endpoint: format!("{}:{port}", super::bracketed(host)),
            gw_user: login.user.clone(),
            gw_pass: login.password.to_string(),
            smart_card: None,
            server: server.to_string(),
        };
        let callback: CertificateValidationCallback =
            Arc::new(move |der: &[u8], _endpoint: &str, _reason: &str| accepted.as_deref() == Some(crate::rdp_client::cert_fingerprint(der).as_str()));
        let setup = GwClient::connect_with_port_certificate_validation_and_consent(
            &target,
            "Submarine",
            server_port,
            CertificateValidation::Strict,
            Some(callback),
            consent,
        );
        let out = match tokio::time::timeout(SETUP_LIMIT, setup).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(error_text(e.kind(), &e.report().to_string())),
            Err(_) => Err("The RD Gateway didn't set up the connection within 45 seconds".into()),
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
            // The gateway (or something in front of it) dropped the sign-in
            // request itself (#475). Both transports were tried by then: such
            // an error is what sends the connection back for a plain HTTP try
            // (packet_io::open_gateway_transport). Where to look, on the gateway.
            _ if detail.contains("send rdg authentication request") => format!(
                "The RD Gateway closed the connection when asked to sign in, over its WebSocket transport and over plain HTTP both. A proxy or firewall in front of it may drop such requests. On the gateway, the HTTPERR log (C:\\Windows\\System32\\LogFiles\\HTTPERR) and the TerminalServices-Gateway log in Event Viewer say why. ({detail})"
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

    /// The step IronRDP's report names, in a few words, for a message that says
    /// how far the connection got. None when the report names no known step.
    fn failing_step(detail: &str) -> Option<&'static str> {
        const STEPS: &[(&str, &str)] = &[
            ("proxy", "the proxy"),
            ("tcp connect", "opening the connection"),
            ("tls connect", "the TLS handshake"),
            ("http/1 out handshake", "the start of the HTTP session"),
            ("send rdg authentication request", "the sign-in request"),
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
        // #475: the gateway closed the connection at the sign-in request, both ways.
        let reset = error_text(&GwErrorKind::Custom, "[send rdg authentication request] custom, caused by: connection error, caused by: connection reset (os error 10054)");
        assert!(reset.starts_with("The RD Gateway closed the connection when asked to sign in, over its WebSocket transport and over plain HTTP both."), "{reset}");
        assert!(reset.contains("HTTPERR") && reset.contains("os error 10054"), "{reset}");
        assert_eq!(error_text(&GwErrorKind::Custom, "something else"), "RD Gateway: something else");
        // The step the connection got to is in the message.
        assert!(error_text(&GwErrorKind::Connect, "[tcp connect] custom").contains("failed at opening the connection"));
        assert!(error_text(&GwErrorKind::Custom, "[tls connect] custom").contains("at the TLS handshake"));
        assert!(error_text(&GwErrorKind::Connect, "[rdg authentication rounds exceeded] connection error").contains("failed at the sign-in"));
    }
}

/// The transport of the gateway (#475): the fallback from its WebSocket
/// upgrade to the dual HTTP channels older clients use, against a mock gateway
/// on 127.0.0.1.
#[cfg(all(test, desktop))]
mod transport_tests {
    use std::io::{Read, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use ironrdp_mstsgu::GwConnectTarget;
    use ironrdp_mstsgu::test_support::GatewayTransport;
    use ironrdp_tls::{CertificateValidation, CertificateValidationCallback};
    use tokio_rustls::rustls;

    /// A throwaway self-signed certificate (P-256, CN rdp-gateway-test) and its
    /// key, made for these tests only. A gateway's own is often one the
    /// computer doesn't trust either; the callback takes it.
    const CERT: &str = "MIIBnzCCAUSgAwIBAgIUfruSLACJjmwWzjqXBvICK2sK0dowCgYIKoZIzj0EAwIwGzEZMBcGA1UEAwwQcmRwLWdhdGV3YXktdGVzdDAgFw0yNjEyMTkxNDE2MzFaGA8yMTI2MTEyNTE0MTYzMVowGzEZMBcGA1UEAwwQcmRwLWdhdGV3YXktdGVzdDBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABAk6baUJPv0qzdXjpSk89nnyUXff14xhGrUy62N2l/emVowghurerHjwusdqFe0c6E3kid9R2UZGPLliHhbiBkajZDBiMB0GA1UdDgQWBBSppnoFQ4CpBOUGgSmMZH3ranIRRDAfBgNVHSMEGDAWgBSppnoFQ4CpBOUGgSmMZH3ranIRRDAPBgNVHRMBAf8EBTADAQH/MA8GA1UdEQQIMAaHBH8AAAEwCgYIKoZIzj0EAwIDSQAwRgIhANaMmXODWQhf5Nbg5fX6SiusnguL81VaS9HubvmHTaGSAiEAjpApw/MdCixthGFBU0x4jiZI56f6VFrea/UhFXKaDVk=";
    const KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgTzGDJo4q2boA2PYWRXyKmcBS+xj31EZeUAu7yBbDAIWhRANCAAQJOm2lCT79Ks3V46UpPPZ58lF339eMYRq1Mutjdpf3plaMIIbq3qx48LrHahXtHOhN5InfUdlGRjy5Yh4W4gZG";

    fn der(b64: &str) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    /// What the mock gateway does with a request that asks for a WebSocket
    /// upgrade.
    #[derive(Clone, Copy, PartialEq)]
    enum OnUpgrade {
        /// Ends the connection without a word, as the gateway in #475 does.
        Silence,
        /// Answers it like every other request, with an empty 200.
        Accept,
        /// Turns it down with a 403 — a verdict, not a silence.
        Refuse,
    }

    /// A mock RD Gateway on 127.0.0.1 that answers every request with an empty
    /// 200, bar what `on_upgrade` says about a WebSocket upgrade. Returns its
    /// address, the switch that stops it, and the heads it read.
    fn serve_gateway(on_upgrade: OnUpgrade) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<Vec<String>>) {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![rustls::pki_types::CertificateDer::from(der(CERT))],
                    rustls::pki_types::PrivateKeyDer::Pkcs8(der(KEY).into()),
                )
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let served = std::thread::spawn(move || {
            let mut heads = Vec::new();
            // The answered connections are kept open: the client's channels
            // live on them.
            let mut open = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done.load(Ordering::Relaxed) && Instant::now() < deadline {
                let tcp = match listener.accept() {
                    Ok((tcp, _)) => tcp,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                tcp.set_nonblocking(false).unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let conn = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                let Some(head) = read_head(&mut tls) else { continue };
                let upgrade = head.contains("upgrade: websocket");
                heads.push(head);
                if upgrade && on_upgrade == OnUpgrade::Silence {
                    continue;
                }
                let answer: &[u8] = if upgrade && on_upgrade == OnUpgrade::Refuse {
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"
                } else {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
                };
                let _ = tls.write_all(answer);
                let _ = tls.flush();
                open.push(tls);
            }
            heads
        });
        (addr, stop, served)
    }

    /// One HTTP request head, up to its blank line, lowercased. None at the end
    /// of the connection.
    fn read_head(tls: &mut impl Read) -> Option<String> {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match tls.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return None,
            }
            if head.len() > 16 * 1024 {
                return None;
            }
        }
        Some(String::from_utf8_lossy(&head).to_ascii_lowercase())
    }

    /// The value of a header of a request head.
    fn header(head: &str, name: &str) -> String {
        head.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    /// Opens the gateway transport the way the app does, certificate callback
    /// and all, and stops the mock when it is through.
    fn connect(addr: &str, stop: &AtomicBool) -> Result<(), String> {
        let target = GwConnectTarget {
            gw_endpoint: addr.to_owned(),
            gw_user: "gw-user".to_owned(),
            gw_pass: "gw-pass".to_owned(),
            smart_card: None,
            server: "server.test".to_owned(),
        };
        // The mock's certificate is self-signed: taken, as an accepted one is.
        let callback: CertificateValidationCallback = Arc::new(|_der: &[u8], _endpoint: &str, _reason: &str| true);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let opened = rt.block_on(GatewayTransport::connect_tls(&target, CertificateValidation::Strict, Some(callback)));
        let out = opened.map(|_| ()).map_err(|e| e.report().to_string());
        stop.store(true, Ordering::Relaxed);
        // The listener is waiting on accept: a connection of no one's lets it see the switch.
        let _ = TcpStream::connect(addr);
        out
    }

    #[test]
    fn a_gateway_that_ends_the_websocket_attempt_is_asked_again_over_plain_http() {
        let (addr, stop, served) = serve_gateway(OnUpgrade::Silence);
        let opened = connect(&addr, &stop);
        let heads = served.join().unwrap();
        assert!(opened.is_ok(), "the transport didn't open: {opened:?}");
        assert_eq!(heads.len(), 3, "a WebSocket try, then the plain OUT and IN channels: {heads:?}");
        assert!(heads[0].starts_with("rdg_out_data /remotedesktopgateway/ "), "{:?}", heads[0]);
        assert!(heads[0].contains("upgrade: websocket"), "the first try asks for the upgrade");
        assert!(!heads[1].contains("upgrade:"), "the second try asks for none: {:?}", heads[1]);
        assert!(heads[1].starts_with("rdg_out_data /remotedesktopgateway/ "), "{:?}", heads[1]);
        assert!(heads[2].starts_with("rdg_in_data /remotedesktopgateway/ "), "{:?}", heads[2]);
        // The second try is a connection of its own: its two channels belong
        // together, and not to the first.
        let ids: Vec<String> = heads.iter().map(|head| header(head, "rdg-connection-id")).collect();
        assert_eq!(ids[1], ids[2], "the plain channels share one connection id");
        assert_ne!(ids[0], ids[1], "the second try has a connection id of its own");
        assert!(!ids[1].is_empty());
        // The password is in none of it (the mock never asked for a login).
        assert!(heads.iter().all(|head| !head.contains("gw-pass")), "{heads:?}");
    }

    #[test]
    fn a_gateway_that_answers_the_websocket_request_is_asked_only_once() {
        let (addr, stop, served) = serve_gateway(OnUpgrade::Accept);
        let opened = connect(&addr, &stop);
        let heads = served.join().unwrap();
        assert!(opened.is_ok(), "the transport didn't open: {opened:?}");
        assert_eq!(heads.len(), 2, "the OUT channel of the first try, then the IN channel: {heads:?}");
        assert!(heads[0].contains("upgrade: websocket"));
        assert!(heads[1].starts_with("rdg_in_data /remotedesktopgateway/ "), "{:?}", heads[1]);
        assert_eq!(header(&heads[0], "rdg-connection-id"), header(&heads[1], "rdg-connection-id"));
    }

    #[test]
    fn a_gateway_that_turns_the_login_down_is_asked_only_once() {
        let (addr, stop, served) = serve_gateway(OnUpgrade::Refuse);
        let opened = connect(&addr, &stop);
        let heads = served.join().unwrap();
        let report = opened.unwrap_err();
        assert!(report.contains("403"), "the verdict belongs in the message: {report}");
        // A gateway that gave a verdict gets no second try, so a login it
        // turned down is never offered to it twice.
        assert_eq!(heads.len(), 1, "the login goes out once: {heads:?}");
        assert!(heads[0].contains("upgrade: websocket"));
    }
}

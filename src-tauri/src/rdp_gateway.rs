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
            GwErrorKind::Connect | GwErrorKind::PacketEof => format!("The connection to the RD Gateway failed: {detail}"),
            // The gateway (or something in front of it) dropped the sign-in
            // request itself (#475): where to look, on the gateway.
            _ if detail.contains("send rdg authentication request") => format!(
                "The RD Gateway closed the connection when asked to sign in. A proxy or firewall in front of it may drop such requests. On the gateway, the HTTPERR log (C:\\Windows\\System32\\LogFiles\\HTTPERR) and the TerminalServices-Gateway log in Event Viewer say why. ({detail})"
            ),
            _ => format!("RD Gateway: {detail}"),
        }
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
        // #475: the gateway closed the connection at the sign-in request.
        let reset = error_text(&GwErrorKind::Custom, "[send rdg authentication request] custom, caused by: connection error, caused by: connection reset (os error 10054)");
        assert!(reset.starts_with("The RD Gateway closed the connection when asked to sign in."), "{reset}");
        assert!(reset.contains("HTTPERR") && reset.contains("os error 10054"), "{reset}");
        assert_eq!(error_text(&GwErrorKind::Custom, "something else"), "RD Gateway: something else");
    }
}

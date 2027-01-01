//! The proxy of the app's own requests (cloud sync, the AI assistant,
//! feedback, the check for updates), where reqwest doesn't do what the proxy
//! was set for, and says nothing about it:
//!
//! - With `socks5://` it looks the server's name up on this device, outside
//!   the proxy. Whoever answers DNS here learns where the connection goes, and
//!   can send it elsewhere (`by_name`).
//! - Windows can hold a proxy for each protocol, all in one text
//!   (`http=…;https=…;socks=…`, which some proxy programs set). reqwest can't
//!   read that one, and goes past it.
//! - macOS can have a SOCKS proxy and none for https. reqwest never looks.
//!
//! So `system` reads the last two itself. An automatic configuration script
//! (PAC) is read neither here nor there.

/// A proxy as it was entered, for reqwest. A SOCKS5 proxy gets the server's
/// name and looks it up over there, as with the one set for a server (dial.rs)
/// and in browsers: to reqwest that is `socks5h://`.
pub fn by_name(url: &str) -> Result<reqwest::Proxy, reqwest::Error> {
    match url.split_once("://") {
        Some((scheme, at)) if scheme.eq_ignore_ascii_case("socks5") => reqwest::Proxy::all(format!("socks5h://{at}")),
        _ => reqwest::Proxy::all(url),
    }
}

/// What the system has set for a request, where reqwest would miss it. Only
/// Windows and macOS have settings to read.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Way {
    Direct,
    Through(String),
}

/// The system's proxy for requests to `base`, an https address. (Plain http
/// only goes to this device or network, and never through a proxy.)
pub fn system(builder: reqwest::ClientBuilder, base: &str) -> reqwest::ClientBuilder {
    // The variables come before the settings, and reqwest reads them.
    let variables = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];
    if variables.iter().any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty())) {
        return builder;
    }
    let host = reqwest::Url::parse(base).ok().and_then(|u| u.host_str().map(str::to_string));
    follow(builder, host.and_then(|h| set_here(&h)))
}

/// Never an error: the app can't start without a client for its default
/// server. An address nobody can read is left to reqwest.
fn follow(builder: reqwest::ClientBuilder, way: Option<Way>) -> reqwest::ClientBuilder {
    match way {
        None => builder,
        Some(Way::Direct) => builder.no_proxy(),
        Some(Way::Through(url)) => match by_name(&url) {
            // Setting a proxy turns the system one off.
            Ok(p) => builder.proxy(p.no_proxy(reqwest::NoProxy::from_env())),
            Err(_) => builder,
        },
    }
}

#[cfg(windows)]
fn set_here(host: &str) -> Option<Way> {
    let set = windows_registry::CURRENT_USER.open("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings").ok()?;
    if set.get_u32("ProxyEnable").unwrap_or(0) == 0 {
        return None;
    }
    windows_way(&set.get_string("ProxyServer").ok()?, &set.get_string("ProxyOverride").unwrap_or_default(), host)
}

#[cfg(target_os = "macos")]
fn set_here(host: &str) -> Option<Way> {
    use system_configuration::core_foundation::array::CFArray;
    use system_configuration::core_foundation::base::{CFType, TCFType};
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesExceptionsList, kSCPropNetProxiesExcludeSimpleHostnames, kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesSOCKSEnable,
        kSCPropNetProxiesSOCKSPort, kSCPropNetProxiesSOCKSProxy,
    };

    let set = SCDynamicStoreBuilder::new("submarine").build()?.get_proxies()?;
    let number = |key: CFStringRef| set.find(key).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_i64());
    // SAFETY: names the system's own framework keeps, valid as long as the app runs.
    let (https, socks, address, port, plain_names, exceptions) = unsafe {
        (
            kSCPropNetProxiesHTTPSEnable,
            kSCPropNetProxiesSOCKSEnable,
            kSCPropNetProxiesSOCKSProxy,
            kSCPropNetProxiesSOCKSPort,
            kSCPropNetProxiesExcludeSimpleHostnames,
            kSCPropNetProxiesExceptionsList,
        )
    };
    // One for https comes first, here as in the system, and reqwest reads it.
    if number(https) == Some(1) || number(socks) != Some(1) {
        return None;
    }
    let address = set.find(address).and_then(|v| v.downcast::<CFString>())?.to_string();
    let mut without: Vec<String> = Vec::new();
    if let Some(list) = set.find(exceptions).and_then(|v| v.downcast::<CFArray>()) {
        for item in list.iter() {
            // SAFETY: an array the system made holds objects, and keeps them while it is there.
            let item = unsafe { CFType::wrap_under_get_rule(*item) };
            without.extend(item.downcast::<CFString>().map(|s| s.to_string()));
        }
    }
    if number(plain_names) == Some(1) {
        without.push("<local>".into());
    }
    macos_way(&address, number(port), &without, host)
}

/// Elsewhere there is only what reqwest reads: the variables.
#[cfg(not(any(windows, target_os = "macos")))]
fn set_here(_host: &str) -> Option<Way> {
    None
}

/// Windows' own text for its proxies: one address for everything, which
/// reqwest reads itself (`None`) unless it is a SOCKS one, or a list by
/// protocol. `without` are the hosts to reach without a proxy.
#[cfg(any(windows, test))]
fn windows_way(proxies: &str, without: &str, host: &str) -> Option<Way> {
    let list: Vec<(String, &str)> = proxies
        .split([';', ' '])
        .filter_map(|e| e.split_once('='))
        .map(|(protocol, address)| (protocol.trim().to_ascii_lowercase(), address.trim()))
        .filter(|(protocol, address)| ["http", "https", "ftp", "socks"].contains(&protocol.as_str()) && !address.is_empty())
        .collect();
    let of = |protocol: &str| list.iter().find(|(p, _)| p == protocol).map(|(_, address)| *address);
    let way = if list.is_empty() {
        let (scheme, _) = proxies.trim().split_once("://")?;
        if !["socks", "socks5"].contains(&scheme.to_ascii_lowercase().as_str()) {
            return None;
        }
        Way::Through(with_scheme(proxies.trim(), "socks5"))
    } else if let Some(address) = of("https") {
        Way::Through(with_scheme(address, "http"))
    } else if let Some(address) = of("socks") {
        Way::Through(with_scheme(address, "socks5"))
    } else {
        // One for plain http alone: https goes out directly, in Windows too.
        Way::Direct
    };
    Some(if excepted(without.split([';', ' ']), host) { Way::Direct } else { way })
}

/// The SOCKS proxy set in macOS, with the hosts to reach without it.
#[cfg(any(target_os = "macos", test))]
fn macos_way(address: &str, port: Option<i64>, without: &[String], host: &str) -> Option<Way> {
    let address = address.trim();
    if address.is_empty() {
        return None;
    }
    let address = if address.contains(':') && !address.starts_with('[') { format!("[{address}]") } else { address.to_string() };
    if excepted(without.iter().map(String::as_str), host) {
        return Some(Way::Direct);
    }
    Some(Way::Through(format!("socks5://{address}:{}", port.unwrap_or(1080))))
}

/// An address from a list, which may name its kind of proxy itself.
#[cfg(any(windows, test))]
fn with_scheme(address: &str, usual: &str) -> String {
    match address.split_once("://") {
        None => format!("{usual}://{address}"),
        Some((scheme, at)) if scheme.eq_ignore_ascii_case("socks") => format!("socks5://{at}"),
        Some(_) => address.to_string(),
    }
}

/// Whether the system reaches `host` without its proxy: the list has names and
/// addresses with `*` for a part, `<local>` for every name without a dot, and
/// on macOS networks (`169.254/16`).
#[cfg(any(windows, target_os = "macos", test))]
fn excepted<'a>(mut list: impl Iterator<Item = &'a str>, host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    list.any(|entry| {
        let entry = entry.trim();
        if entry.eq_ignore_ascii_case("<local>") {
            return !host.contains(['.', ':']);
        }
        let entry = entry.split_once("://").map_or(entry, |(_, at)| at);
        !entry.is_empty() && (crate::ssh_config::pattern_matches(entry, host) || in_network(entry, host).unwrap_or(false))
    })
}

/// `169.254/16` or `10.0.0.0/8`; `None` for anything else.
#[cfg(any(windows, target_os = "macos", test))]
fn in_network(network: &str, host: &str) -> Option<bool> {
    let (start, bits) = network.split_once('/')?;
    let ip: std::net::Ipv4Addr = host.parse().ok()?;
    let bits: u32 = bits.parse().ok().filter(|b| *b <= 32)?;
    let mut octets = [0u8; 4];
    for (i, part) in start.split('.').enumerate() {
        *octets.get_mut(i)? = part.parse().ok()?;
    }
    // A shift by all 32 bits isn't one: every address is in a network of 0.
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    Some(u32::from(ip) & mask == u32::from_be_bytes(octets) & mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn through(url: &str) -> Option<Way> {
        Some(Way::Through(url.into()))
    }

    #[test]
    fn a_windows_list_by_protocol_is_followed() {
        let way = |proxies: &str| windows_way(proxies, "", "api.example.com");
        for one_for_everything in ["127.0.0.1:8080", "http://127.0.0.1:8080", "proxy.lan", "http://user:a=b@proxy.lan:8080", ""] {
            assert_eq!(way(one_for_everything), None, "reqwest reads {one_for_everything:?}");
        }
        assert_eq!(way("http=127.0.0.1:8081;https=127.0.0.1:8080;ftp=127.0.0.1:8082;socks=127.0.0.1:1080"), through("http://127.0.0.1:8080"));
        assert_eq!(way("HTTP=a:1 HTTPS=b:2"), through("http://b:2"), "with spaces, in any case");
        assert_eq!(way("https=https://b:443"), through("https://b:443"));
        assert_eq!(way("http=127.0.0.1:8080;socks=127.0.0.1:1080"), through("socks5://127.0.0.1:1080"));
        for socks in ["socks=127.0.0.1:1080", "socks=socks5://127.0.0.1:1080", "socks=socks://127.0.0.1:1080", "socks://127.0.0.1:1080", "socks5://127.0.0.1:1080"] {
            assert_eq!(way(socks), through("socks5://127.0.0.1:1080"), "{socks}");
        }
        assert_eq!(way("socks=socks4a://old:1080"), through("socks4a://old:1080"));
        // Only plain http has one.
        assert_eq!(way("http=127.0.0.1:8080"), Some(Way::Direct));
        assert_eq!(way("http=127.0.0.1:8080;https="), Some(Way::Direct));
    }

    #[test]
    fn a_host_set_to_go_without_the_proxy_does() {
        let list = "localhost;127.*;10.*;192.168.*;*.example.com;https://direct.example.org;<local>";
        let way = |host: &str| windows_way("http=p:1;https=p:1", list, host);
        for direct in ["10.1.2.3", "192.168.7.7", "sync.example.com", "SYNC.Example.com", "direct.example.org", "nas"] {
            assert_eq!(way(direct), Some(Way::Direct), "{direct}");
        }
        for host in ["api.example.org", "example.com", "110.1.2.3", "8.8.8.8", "[2001:db8::1]"] {
            assert_eq!(way(host), through("http://p:1"), "{host}");
        }
    }

    #[test]
    fn a_socks_proxy_set_in_macos_is_used() {
        let without: Vec<String> = ["*.local", "169.254/16", "10.0.0.0/8", "0.0.0.0/33", "nonsense/8"].map(String::from).into();
        let way = |host: &str| macos_way("127.0.0.1", Some(1086), &without, host);
        for direct in ["nas.local", "169.254.9.9", "10.200.0.1"] {
            assert_eq!(way(direct), Some(Way::Direct), "{direct}");
        }
        for host in ["api.example.com", "169.253.0.1", "11.0.0.1", "nas"] {
            assert_eq!(way(host), through("socks5://127.0.0.1:1086"), "{host}");
        }
        assert_eq!(macos_way("::1", None, &[], "api.example.com"), through("socks5://[::1]:1080"));
        assert_eq!(macos_way(" ", Some(1080), &[], "api.example.com"), None);
        assert_eq!(in_network("0/0", "8.8.8.8"), Some(true), "every address");
    }

    /// Takes one connection as a SOCKS5 proxy, and says what it was asked for.
    async fn asked(proxy: TcpListener) -> Vec<u8> {
        let (mut c, _) = proxy.accept().await.unwrap();
        let mut hello = [0u8; 2];
        c.read_exact(&mut hello).await.unwrap();
        let mut ways = vec![0u8; hello[1] as usize];
        c.read_exact(&mut ways).await.unwrap();
        c.write_all(&[5, 0]).await.unwrap();
        let mut start = [0u8; 5];
        c.read_exact(&mut start).await.unwrap();
        // A name (3) has its length first, an IPv4 address (1) four bytes.
        let mut rest = vec![0u8; if start[3] == 3 { start[4] as usize } else { 3 }];
        c.read_exact(&mut rest).await.unwrap();
        // "Host unreachable".
        let _ = c.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        [&start[3..4], &rest].concat()
    }

    // The proxy looks the name up. Looked up here (it isn't there: `.invalid`
    // never is), the proxy wouldn't even be asked.
    #[tokio::test]
    async fn a_socks5_proxy_is_given_the_name_not_an_address() {
        let base = "https://api.example.invalid";
        let none = || reqwest::Client::builder().connect_timeout(Duration::from_secs(5));
        let ways: [(&str, Box<dyn Fn(String) -> reqwest::Client>); 3] = [
            ("the AI assistant", Box::new(|url| crate::ai::net::client(base, &crate::ai::net::Via::Proxy(url)).unwrap())),
            ("cloud sync", Box::new(|url| {
                let proxy = crate::cloud_config::ProxyConfig { mode: crate::cloud_config::ProxyMode::Manual, url };
                crate::cloud_config::build_client(base, &proxy, Duration::from_secs(5), "").unwrap()
            })),
            ("the system's", Box::new(move |url| follow(none(), Some(Way::Through(url))).build().unwrap())),
        ];
        for (whose, client) in ways {
            let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("socks5://{}", proxy.local_addr().unwrap());
            let seen = tokio::spawn(asked(proxy));
            let sent = client(url).get(base).send().await;
            assert!(sent.is_err(), "{whose}: the proxy refused");
            let seen = tokio::time::timeout(Duration::from_secs(5), seen).await.unwrap_or_else(|_| panic!("{whose}: the proxy wasn't asked")).unwrap();
            assert_eq!(seen, [&[3u8], &b"api.example.invalid"[..]].concat(), "{whose}");
        }
    }

    // As it comes from a Windows list.
    #[tokio::test]
    async fn a_proxy_the_system_has_for_https_carries_the_request() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let list = format!("http=127.0.0.1:1;https={};socks=127.0.0.1:1", proxy.local_addr().unwrap());
        let seen = tokio::spawn(async move {
            let (mut c, _) = proxy.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = c.read(&mut buf).await.unwrap();
            let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
            String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string()
        });
        let client = follow(reqwest::Client::builder(), windows_way(&list, "", "api.example.invalid")).build().unwrap();
        assert!(client.get("https://api.example.invalid/v1").send().await.is_err());
        let seen = tokio::time::timeout(Duration::from_secs(5), seen).await.expect("the proxy wasn't asked").unwrap();
        assert_eq!(seen, "CONNECT api.example.invalid:443 HTTP/1.1");
    }

    // The app builds its first client while it starts, whatever is set.
    #[test]
    fn an_address_nobody_can_read_is_no_error() {
        for url in ["http://", "quic://p:1", "http://a b", "socks5://"] {
            assert!(follow(reqwest::Client::builder(), Some(Way::Through(url.into()))).build().is_ok(), "{url}");
        }
    }
}

//! Opening a TCP connection to a name that stands for more than one address.
//!
//! A name can resolve to several addresses: `localhost` to `::1` and
//! `127.0.0.1`, a server with IPv6 and IPv4 to one of each, a name with
//! round-robin DNS to a few. `TcpStream::connect` tries them one after the
//! other and lets each run as long as the system does, which on Windows is
//! about 21 seconds: longer than every connect timeout of the app. So one
//! address that drops packets (an IPv6 route that leads nowhere, a server of
//! the round that is down) failed the whole connect, and the next address was
//! never tried. Windows also takes about 2 seconds to report a refused
//! connection (it sends the SYN again first), so a server that listens on
//! `127.0.0.1` only cost 2 seconds more when reached as `localhost`.
//!
//! Here the addresses are tried in the order the system sorts them, IPv6 and
//! IPv4 taking turns, and each attempt gets a quarter of a second before the
//! next one starts as well (RFC 8305, "Happy Eyeballs"). The first connection
//! that opens is used and the others are dropped; an attempt that fails starts
//! the next one at once. The caller's timeout still bounds the whole connect.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{lookup_host, TcpStream, ToSocketAddrs};
use tokio::task::JoinSet;

/// How long an attempt runs alone before the next address starts as well:
/// RFC 8305's recommended "Connection Attempt Delay".
const NEXT_AFTER: Duration = Duration::from_millis(250);

/// Connect to `addr` like `tokio::net::TcpStream::connect`, with every address
/// of the name in play (see the notes at the top).
pub async fn connect<A: ToSocketAddrs>(addr: A) -> io::Result<TcpStream> {
    let found: Vec<SocketAddr> = lookup_host(addr).await?.collect();
    race(in_turns(found), NEXT_AFTER, TcpStream::connect).await
}

/// Connect to `host` on `port` as [`connect`] does, leaving by `card` when
/// one is given (a server's network card, netcard.rs): only the addresses of
/// a family the card has are tried, and on Android the name is looked up on
/// the card's network.
pub async fn connect_via(host: &str, port: u16, card: Option<&crate::netcard::Found>) -> io::Result<TcpStream> {
    let host = bare_host(host);
    let Some(card) = card else { return connect((host, port)).await };
    let found = crate::netcard::lookup(card, host, port).await?;
    let found = crate::netcard::reachable(card, found)?;
    let card = card.clone();
    race(in_turns(found), NEXT_AFTER, move |a| {
        let card = card.clone();
        async move { crate::netcard::connect(a, &card).await }
    })
    .await
}

/// `host` as a lookup, a proxy and an SSH server take it: an IPv6 address
/// without the brackets it may have been typed with, as in a URL.
pub fn bare_host(host: &str) -> &str {
    let host = host.trim();
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(inside) if inside.contains(':') => inside,
        _ => host,
    }
}

/// The proxy a server row says to go through, SOCKS5 or HTTP (CONNECT).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    Socks5,
    Http,
}

impl Proxy {
    /// The row's proxy (`proxy_type`, `proxy_host`, `proxy_port`), when it
    /// has one. A proxy without a host is a mistake to report, not "no
    /// proxy". The ports when none is saved are the SSH connect's.
    pub fn of_row(kind: Option<&str>, host: Option<&str>, port: Option<i64>) -> Result<Option<Proxy>, String> {
        let kind = match kind.map(str::trim) {
            Some("socks5") => ProxyKind::Socks5,
            Some("http") => ProxyKind::Http,
            _ => return Ok(None),
        };
        let name = kind.name();
        let host = host.map(str::trim).unwrap_or_default();
        if host.is_empty() {
            return Err(format!("The {name} proxy has no host"));
        }
        crate::telnet::check_host(host).map_err(|e| format!("The {name} proxy: {e}"))?;
        let saved = port.and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0);
        let port = saved.unwrap_or(match kind {
            ProxyKind::Socks5 => 1080,
            ProxyKind::Http => 8080,
        });
        Ok(Some(Proxy { kind, host: host.to_string(), port }))
    }

    /// "the SOCKS5 proxy host:port".
    pub fn describe(&self) -> String {
        format!("the {} proxy {}", self.kind.name(), crate::telnet::address(&self.host, self.port))
    }
}

impl ProxyKind {
    /// The word a server row keeps for it (`proxy_type`).
    pub fn saved(self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "socks5",
            ProxyKind::Http => "http",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ProxyKind::Socks5 => "SOCKS5",
            ProxyKind::Http => "HTTP",
        }
    }
}

/// Why a connection through a proxy didn't come about: which end it was.
#[derive(Debug)]
pub enum ThroughError {
    /// The proxy itself wasn't reached.
    Proxy(io::Error),
    /// The proxy was, and didn't get on to the server.
    Server(String),
}

impl ThroughError {
    /// The failure in words, for a connection to `host:port` through `proxy`.
    pub fn describe(&self, proxy: &Proxy, host: &str, port: u16) -> String {
        let target = crate::telnet::address(host, port);
        match self {
            ThroughError::Proxy(e) => format!("Couldn't reach {}: {e}", proxy.describe()),
            ThroughError::Server(why) => format!("Couldn't reach {target} through {}: {why}", proxy.describe()),
        }
    }
}

/// A connection to `host:port` through `proxy`, which is reached as
/// [`connect_via`] reaches any host, by `card` when given. (Its name isn't
/// looked up with the blocking call of `Socks5Stream::connect`.) Reaching the
/// proxy and its way on to the server have `limit` each: a server that is
/// silent isn't the proxy's fault.
pub async fn through(
    proxy: &Proxy,
    host: &str,
    port: u16,
    card: Option<&crate::netcard::Found>,
    limit: Duration,
) -> Result<TcpStream, ThroughError> {
    let late = || format!("no answer within {} seconds", limit.as_secs());
    let mut tcp = match tokio::time::timeout(limit, connect_via(&proxy.host, proxy.port, card)).await {
        Ok(reached) => reached.map_err(ThroughError::Proxy)?,
        Err(_) => return Err(ThroughError::Proxy(io::Error::new(io::ErrorKind::TimedOut, late()))),
    };
    // Every packet at once: what goes through here is typed in, or a login.
    let _ = tcp.set_nodelay(true);
    let on = async {
        match proxy.kind {
            ProxyKind::Socks5 => tokio_socks::tcp::Socks5Stream::connect_with_socket(&mut tcp, (bare_host(host), port))
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            ProxyKind::Http => http_tunnel(&mut tcp, host, port).await,
        }
    };
    let answer = tokio::time::timeout(limit, on).await;
    match answer {
        Ok(Ok(())) => Ok(tcp),
        Ok(Err(why)) => Err(ThroughError::Server(why)),
        Err(_) => Err(ThroughError::Server(late())),
    }
}

/// Asks an HTTP proxy, on `io`, for a tunnel to `host:port` (CONNECT) and
/// reads its answer a byte at a time, up to the blank line. A server that
/// speaks first (SSH's banner, an FTP greeting) can come in the same packet
/// as the proxy's "200": a reader with a buffer takes it along and loses it,
/// and the connect then fails ("dropped mid-handshake").
pub async fn http_tunnel<S: AsyncRead + AsyncWrite + Unpin>(io: &mut S, host: &str, port: u16) -> Result<(), String> {
    if !crate::http_connect_host_ok(host) {
        return Err(format!("{host:?} can't be asked of an HTTP proxy"));
    }
    let target = crate::telnet::address(host, port);
    io.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
    let mut head: Vec<u8> = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    while !(head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n")) {
        if head.len() >= 8 * 1024 {
            return Err("the proxy's answer is too long".into());
        }
        if io.read(&mut byte).await.map_err(|e| e.to_string())? == 0 {
            return Err("the proxy closed the connection".into());
        }
        head.push(byte[0]);
    }
    let text = String::from_utf8_lossy(&head);
    let first = text.lines().next().unwrap_or_default().trim();
    let code = first.split_whitespace().nth(1).unwrap_or_default();
    if first.starts_with("HTTP/1.") && code.len() == 3 && code.starts_with('2') {
        Ok(())
    } else {
        let said: String = first.chars().filter(|c| !c.is_control()).take(120).collect();
        Err(format!("the proxy refused: {said}"))
    }
}

/// The addresses in the system's order, the two families taking turns,
/// starting with the family of the first (RFC 8305, section 4).
fn in_turns(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else { return addrs };
    let v6 = first.is_ipv6();
    let (lead, other): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv6() == v6);
    let (mut lead, mut other) = (lead.into_iter(), other.into_iter());
    let mut out = Vec::new();
    loop {
        match (lead.next(), other.next()) {
            (None, None) => return out,
            (a, b) => out.extend(a.into_iter().chain(b)),
        }
    }
}

/// Run `attempt` on `addrs` in order. The next address starts when an attempt
/// fails, or when `wait` has passed since one last started. The first success
/// wins, and dropping the set aborts the attempts still running (a dropped
/// connect closes its socket). With nothing left to try, the error of the
/// attempt that failed last, as `TcpStream::connect` gives.
async fn race<T, F, Fut>(addrs: Vec<SocketAddr>, wait: Duration, attempt: F) -> io::Result<T>
where
    T: Send + 'static,
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = io::Result<T>> + Send + 'static,
{
    let mut waiting = addrs.into_iter();
    let mut running = JoinSet::new();
    let mut last_err = None;
    loop {
        if running.is_empty() {
            match waiting.next() {
                Some(a) => {
                    running.spawn(attempt(a));
                }
                None => {
                    return Err(last_err.unwrap_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "could not resolve to any address")
                    }))
                }
            }
        }
        let more = !waiting.as_slice().is_empty();
        tokio::select! {
            done = running.join_next() => match done {
                Some(Ok(Ok(conn))) => return Ok(conn),
                Some(Ok(Err(e))) => {
                    last_err = Some(e);
                    if let Some(a) = waiting.next() {
                        running.spawn(attempt(a));
                    }
                }
                // An attempt that panicked: counted as failed.
                Some(Err(e)) => last_err = Some(io::Error::other(e)),
                None => {}
            },
            () = tokio::time::sleep(wait), if more => {
                if let Some(a) = waiting.next() {
                    running.spawn(attempt(a));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use tokio::time::Instant;

    fn v4(n: u8) -> SocketAddr {
        SocketAddr::from(([192, 0, 2, n], 22))
    }

    fn v6(n: u16) -> SocketAddr {
        SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, n], 22))
    }

    #[test]
    fn ipv6_and_ipv4_take_turns_from_the_first_ones_family() {
        assert_eq!(in_turns(vec![v6(1), v6(2), v4(1), v4(2)]), [v6(1), v4(1), v6(2), v4(2)]);
        assert_eq!(in_turns(vec![v4(1), v4(2), v4(3), v6(1)]), [v4(1), v6(1), v4(2), v4(3)]);
        assert_eq!(in_turns(vec![v4(2), v4(1)]), [v4(2), v4(1)]);
        assert_eq!(in_turns(Vec::new()), Vec::<SocketAddr>::new());
    }

    /// How a pretend address behaves: it answers or refuses after so many
    /// milliseconds, or never says anything.
    #[derive(Clone, Copy)]
    enum Net {
        Answers(u64),
        Refuses(u64),
        Silent,
    }

    type Attempt = Pin<Box<dyn Future<Output = io::Result<SocketAddr>> + Send>>;

    /// Runs the race over `net`; gives the result, when it came (ms), and
    /// which addresses started when (ms).
    async fn run(net: Vec<(SocketAddr, Net)>) -> (io::Result<SocketAddr>, u128, Vec<(SocketAddr, u128)>) {
        let t0 = Instant::now();
        let started = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&started);
        let table = net.clone();
        let attempt = move |a: SocketAddr| -> Attempt {
            log.lock().unwrap().push((a, t0.elapsed().as_millis()));
            let how = table.iter().find(|(x, _)| *x == a).map(|(_, n)| *n).unwrap();
            Box::pin(async move {
                match how {
                    Net::Answers(ms) => {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        Ok(a)
                    }
                    Net::Refuses(ms) => {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                        Err(io::Error::from(io::ErrorKind::ConnectionRefused))
                    }
                    Net::Silent => std::future::pending().await,
                }
            })
        };
        let addrs = net.iter().map(|(a, _)| *a).collect();
        let res = race(addrs, NEXT_AFTER, attempt).await;
        let at = t0.elapsed().as_millis();
        let started = started.lock().unwrap().clone();
        (res, at, started)
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_first_address_costs_a_quarter_of_a_second() {
        let (res, at, started) = run(vec![(v6(1), Net::Silent), (v4(1), Net::Answers(5))]).await;
        assert_eq!(res.unwrap(), v4(1));
        assert_eq!(at, 255);
        assert_eq!(started, [(v6(1), 0), (v4(1), 250)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_address_moves_on_at_once() {
        let (res, at, started) = run(vec![(v6(1), Net::Refuses(3)), (v4(1), Net::Answers(5))]).await;
        assert_eq!(res.unwrap(), v4(1));
        assert_eq!(at, 8);
        assert_eq!(started, [(v6(1), 0), (v4(1), 3)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_that_answers_in_time_is_the_only_one_tried() {
        let (res, at, started) = run(vec![(v6(1), Net::Answers(100)), (v4(1), Net::Answers(1))]).await;
        assert_eq!(res.unwrap(), v6(1));
        assert_eq!(at, 100);
        assert_eq!(started, [(v6(1), 0)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_attempt_keeps_running_and_can_still_win() {
        let net = vec![(v6(1), Net::Answers(300)), (v4(1), Net::Silent), (v6(2), Net::Answers(1))];
        let (res, at, started) = run(net).await;
        assert_eq!(res.unwrap(), v6(1));
        assert_eq!(at, 300);
        assert_eq!(started, [(v6(1), 0), (v4(1), 250)]);
    }

    #[tokio::test(start_paused = true)]
    async fn several_silent_addresses_start_a_quarter_second_apart() {
        let net = vec![(v4(1), Net::Silent), (v4(2), Net::Silent), (v4(3), Net::Answers(10))];
        let (res, at, started) = run(net).await;
        assert_eq!(res.unwrap(), v4(3));
        assert_eq!(at, 510);
        assert_eq!(started, [(v4(1), 0), (v4(2), 250), (v4(3), 500)]);
    }

    #[tokio::test(start_paused = true)]
    async fn when_every_address_fails_the_last_failure_is_told() {
        let (res, at, _) = run(vec![(v6(1), Net::Refuses(2)), (v4(1), Net::Refuses(1))]).await;
        assert_eq!(res.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(at, 3);
        let none = race(Vec::new(), NEXT_AFTER, |a| async move { Ok::<_, io::Error>(a) }).await;
        assert_eq!(none.unwrap_err().to_string(), "could not resolve to any address");
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_address_alone_waits_for_the_callers_timeout() {
        let t0 = Instant::now();
        let all = run(vec![(v4(1), Net::Silent)]);
        assert!(tokio::time::timeout(Duration::from_secs(15), all).await.is_err());
        assert_eq!(t0.elapsed(), Duration::from_secs(15));
    }

    #[tokio::test]
    async fn localhost_reaches_a_server_that_listens_on_ipv4_only() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let conn = tokio::time::timeout(Duration::from_secs(10), connect(("localhost", port))).await.unwrap().unwrap();
        assert_eq!(conn.peer_addr().unwrap(), SocketAddr::from(([127, 0, 0, 1], port)));
        let by_text = connect(format!("127.0.0.1:{port}")).await.unwrap();
        assert_eq!(by_text.peer_addr().unwrap().port(), port);
    }

    /// Through a network card, only the name's addresses of the card's
    /// families are tried: `localhost` is `::1` and `127.0.0.1`, and a card
    /// with only an IPv6 address finds no way to an IPv4-only server.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn through_a_card_only_its_families_are_tried() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let v4 = crate::netcard::test_card(&["127.0.0.2"]);
        let conn = tokio::time::timeout(Duration::from_secs(10), connect_via("localhost", port, Some(&v4))).await.unwrap().unwrap();
        assert_eq!(conn.peer_addr().unwrap(), SocketAddr::from(([127, 0, 0, 1], port)));
        let v6 = crate::netcard::test_card(&["2001:db8::1"]);
        let e = tokio::time::timeout(Duration::from_secs(10), connect_via("127.0.0.1", port, Some(&v6))).await.unwrap().unwrap_err();
        assert_eq!(e.to_string(), "the network card Test card has no IPv4 address, and the server has only IPv4 ones");
    }

    #[test]
    fn a_rows_proxy_is_read_as_the_ssh_connect_reads_it() {
        assert_eq!(Proxy::of_row(None, Some("p"), Some(1)), Ok(None));
        assert_eq!(Proxy::of_row(Some("none"), Some("p"), Some(1)), Ok(None));
        let socks = Proxy::of_row(Some("socks5"), Some(" proxy.lan "), None).unwrap().unwrap();
        assert_eq!(socks, Proxy { kind: ProxyKind::Socks5, host: "proxy.lan".into(), port: 1080 });
        assert_eq!(socks.describe(), "the SOCKS5 proxy proxy.lan:1080");
        let http = Proxy::of_row(Some("http"), Some("::1"), Some(3128)).unwrap().unwrap();
        assert_eq!((http.kind, http.port, http.describe().as_str()), (ProxyKind::Http, 3128, "the HTTP proxy [::1]:3128"));
        assert_eq!(Proxy::of_row(Some("http"), Some("p"), Some(0)).unwrap().unwrap().port, 8080);
        assert_eq!(Proxy::of_row(Some("http"), Some("p"), Some(70000)).unwrap().unwrap().port, 8080);
        assert_eq!(Proxy::of_row(Some("socks5"), Some("  "), Some(1080)), Err("The SOCKS5 proxy has no host".into()));
        assert!(Proxy::of_row(Some("socks5"), None, None).is_err());
        assert!(Proxy::of_row(Some("http"), Some("a b"), None).unwrap_err().starts_with("The HTTP proxy: "));
    }

    #[test]
    fn an_ipv6_address_is_dialled_without_its_brackets() {
        for (typed, bare) in [("[2001:db8::1]", "2001:db8::1"), (" [::1] ", "::1"), ("::1", "::1"), ("[fe80::1%12]", "fe80::1%12"), ("[name]", "[name]"), ("a.test", "a.test")] {
            assert_eq!(bare_host(typed), bare);
        }
        for typed in ["::1", "[::1]"] {
            assert_eq!(crate::telnet::address(typed, 22), "[::1]:22");
        }
    }

    #[tokio::test]
    async fn a_bracketed_address_is_reached() {
        let Ok(server) = tokio::net::TcpListener::bind("[::1]:0").await else { return }; // no IPv6 here
        let port = server.local_addr().unwrap().port();
        let conn = tokio::time::timeout(Duration::from_secs(10), connect_via("[::1]", port, None)).await.unwrap().unwrap();
        assert_eq!(conn.peer_addr().unwrap().port(), port);
    }

    /// A proxy on a port of its own that takes one connection and then does
    /// `then` with it.
    async fn proxy_that<F: Future<Output = ()> + Send + 'static>(kind: ProxyKind, then: impl FnOnce(TcpStream) -> F + Send + 'static) -> Proxy {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (conn, _) = server.accept().await.unwrap();
            then(conn).await;
        });
        Proxy { kind, host: "127.0.0.1".into(), port }
    }

    /// The far end is named when it is the one that failed, and the proxy when
    /// it is: a typo in the proxy's name used to read "could not resolve
    /// hostname <server>".
    #[tokio::test]
    async fn a_failure_names_the_end_it_is_at() {
        let limit = Duration::from_millis(300);
        let silent = proxy_that(ProxyKind::Socks5, |conn| async move {
            let _open = conn;
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;
        let e = through(&silent, "web.test", 22, None, limit).await.unwrap_err();
        assert_eq!(e.describe(&silent, "web.test", 22), format!("Couldn't reach web.test:22 through the SOCKS5 proxy 127.0.0.1:{}: no answer within 0 seconds", silent.port));

        let refusing = proxy_that(ProxyKind::Http, |mut conn| async move {
            let mut asked = [0u8; 256];
            let _ = conn.read(&mut asked).await;
            let _ = conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        })
        .await;
        let e = through(&refusing, "web.test", 22, None, Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(&e, ThroughError::Server(why) if why == "the proxy refused: HTTP/1.1 502 Bad Gateway"), "{e:?}");

        // Nobody listens there any more: the proxy's own failure.
        let gone = { let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(); l.local_addr().unwrap().port() };
        let gone = Proxy { kind: ProxyKind::Socks5, host: "127.0.0.1".into(), port: gone };
        let e = through(&gone, "web.test", 22, None, Duration::from_secs(10)).await.unwrap_err();
        assert!(matches!(e, ThroughError::Proxy(_)) && e.describe(&gone, "web.test", 22).starts_with("Couldn't reach the SOCKS5 proxy 127.0.0.1:"), "{e:?}");
    }

    /// SOCKS5 end to end: the proxy is asked for the server by name, and an
    /// IPv6 address goes as an address. What follows its answer is the server's.
    #[tokio::test]
    async fn a_socks5_proxy_is_asked_for_the_server() {
        for (host, asked_for) in [("web.test", [&[3u8, 8][..], b"web.test"].concat()), ("[::1]", [&[4u8][..], &std::net::Ipv6Addr::LOCALHOST.octets()].concat())] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let proxy = proxy_that(ProxyKind::Socks5, move |mut conn| async move {
                let mut hello = [0u8; 3];
                conn.read_exact(&mut hello).await.unwrap();
                conn.write_all(&[5, 0]).await.unwrap();
                let mut asked = vec![0u8; 64];
                let n = conn.read(&mut asked).await.unwrap();
                asked.truncate(n);
                let _ = tx.send(asked);
                conn.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                conn.write_all(b"SSH-2.0-x").await.unwrap();
            })
            .await;
            let mut conn = through(&proxy, host, 22, None, Duration::from_secs(10)).await.unwrap();
            let asked = rx.await.unwrap();
            assert_eq!(asked, [&[5u8, 1, 0][..], &asked_for, &[0, 22]].concat(), "{host}");
            let mut banner = [0u8; 9];
            conn.read_exact(&mut banner).await.unwrap();
            assert_eq!(&banner, b"SSH-2.0-x");
        }
    }

    /// A pretend HTTP proxy at the other end of a pipe: reads the CONNECT
    /// request, then sends `answer` in one write and hangs up. Gives what
    /// `http_tunnel` made of it, the request, and what was left to read.
    async fn http_proxy_says(answer: &'static [u8]) -> (Result<(), String>, String, Vec<u8>) {
        let (mut client, mut proxy) = tokio::io::duplex(4096);
        let side = tokio::spawn(async move {
            let mut asked = Vec::new();
            let mut b = [0u8; 1];
            while !asked.ends_with(b"\r\n\r\n") {
                if proxy.read(&mut b).await.unwrap() == 0 {
                    break;
                }
                asked.push(b[0]);
            }
            proxy.write_all(answer).await.unwrap();
            drop(proxy);
            String::from_utf8(asked).unwrap()
        });
        let res = http_tunnel(&mut client, "ssh.example", 22).await;
        let asked = side.await.unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        (res, asked, rest)
    }

    #[tokio::test]
    async fn the_banner_that_comes_with_the_proxys_answer_is_kept() {
        let (res, asked, rest) = http_proxy_says(b"HTTP/1.1 200 Connection established\r\nProxy-Agent: x\r\n\r\nSSH-2.0-OpenSSH_9.9\r\n").await;
        assert_eq!(res, Ok(()));
        assert_eq!(asked, "CONNECT ssh.example:22 HTTP/1.1\r\nHost: ssh.example:22\r\n\r\n");
        assert_eq!(rest, b"SSH-2.0-OpenSSH_9.9\r\n");
        // A proxy that ends its lines with LF only.
        let (res, _, rest) = http_proxy_says(b"HTTP/1.0 200 OK\n\nSSH-2.0-x\r\n").await;
        assert_eq!((res, rest), (Ok(()), b"SSH-2.0-x\r\n".to_vec()));
    }

    #[tokio::test]
    async fn an_http_proxy_that_refuses_or_hangs_up_is_told() {
        let (res, _, _) = http_proxy_says(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
        assert_eq!(res, Err("the proxy refused: HTTP/1.1 403 Forbidden".into()));
        let (res, _, _) = http_proxy_says(b"HTTP/1.1 200 OK\r\n").await;
        assert_eq!(res, Err("the proxy closed the connection".into()));
        let (res, _, _) = http_proxy_says(b"SSH-2.0-x\r\n\r\n").await;
        assert!(res.unwrap_err().starts_with("the proxy refused: SSH-2.0-x"));
        let (mut client, _proxy) = tokio::io::duplex(64);
        assert!(http_tunnel(&mut client, "a\r\nb", 22).await.unwrap_err().contains("can't be asked of an HTTP proxy"));
        // An IPv6 address goes in brackets.
        let (mut client, mut proxy) = tokio::io::duplex(4096);
        let side = tokio::spawn(async move {
            let mut asked = vec![0u8; 64];
            let n = proxy.read(&mut asked).await.unwrap();
            asked.truncate(n);
            String::from_utf8(asked).unwrap()
        });
        let _ = tokio::time::timeout(Duration::from_millis(200), http_tunnel(&mut client, "2001:db8::1", 22)).await;
        assert!(side.await.unwrap().starts_with("CONNECT [2001:db8::1]:22 HTTP/1.1\r\n"));
    }
}

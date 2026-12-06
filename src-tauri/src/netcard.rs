//! A server's network card: which of this device's network cards (Wi-Fi,
//! Ethernet, mobile data, a VPN's adapter) its connections leave by. It's the
//! user's choice for a server, kept on this device only (lib.rs,
//! `server_network_cards`), since a card belongs to one device. Without a
//! choice the system picks the way, as it does for any program.
//!
//! A choice names its card by what stays the same while the card is there:
//! the adapter's GUID on Windows; the interface's name on Linux, macOS and
//! iOS (`eth0`, `en0`); on Android the kind of network (Wi-Fi, mobile data),
//! since Android's interface names change from one connection to the next
//! (`rmnet_data0`, then `rmnet_data3`). The card is looked for again at every
//! connect. One that isn't there now (unplugged, turned off, not connected)
//! fails the connect: the user chose it, so nothing goes out another way.
//!
//! A socket is tied to the card before it connects:
//!   - Windows: `IP_UNICAST_IF` / `IPV6_UNICAST_IF` with the card's index, so
//!     the way out is looked for among the card's own routes only.
//!   - macOS, iOS: `IP_BOUND_IF` / `IPV6_BOUND_IF`, the same.
//!   - Linux: `SO_BINDTODEVICE`. Any program may since Linux 5.7; an older
//!     kernel refuses, and the connect fails saying so.
//!   - Android: `android_setsocknetwork` with the network's handle, Android's
//!     own way (its routing goes by the network a socket belongs to). The
//!     server's name is looked up on that network too.
//!
//! Only the addresses of a family the card has are tried: a card without an
//! IPv6 address can't reach an IPv6 one.

use std::io;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};
use tokio::net::{TcpSocket, TcpStream};

/// A server's choice as it's kept: the card's id (see the notes at the top)
/// and the name it had when chosen, which is shown while it isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

impl Choice {
    /// A choice as it may be kept: an id (at most 256 characters, no control
    /// characters), and a name of at most 256, the id when it has none.
    pub fn checked(self) -> Result<Self, String> {
        let id = self.id.trim().to_string();
        if id.is_empty() || id.chars().count() > 256 || id.chars().any(char::is_control) {
            return Err("That isn't a network card's id.".into());
        }
        let name: String = self.name.trim().chars().filter(|c| !c.is_control()).take(256).collect();
        let name = if name.is_empty() { id.clone() } else { name };
        Ok(Self { id, name })
    }
}

/// One of this device's network cards, as the server form lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Card {
    /// What a server's choice keeps (see the notes at the top).
    pub id: String,
    /// What the system calls it: "Wi-Fi", "Ethernet 2", "en0", "wlan0". On
    /// Android the kind of network ("Mobile data").
    pub name: String,
    /// More about it: the adapter's description on Windows, the interface on
    /// Android; often empty.
    pub detail: String,
    /// The kind of link, where the system tells it: "wifi", "ethernet",
    /// "cellular", "vpn", "bluetooth", "usb", or "" (the page words them).
    pub kind: &'static str,
    /// Its addresses, IPv4 first (link-local IPv6 ones left out).
    pub addresses: Vec<IpAddr>,
}

/// A card this device has now, with what ties a socket to it.
#[derive(Clone, Debug)]
pub struct Found {
    pub card: Card,
    how: How,
}

/// What ties a socket to a card, by system.
#[derive(Clone, Debug)]
enum How {
    /// The interface's IPv4 and IPv6 indexes (0: not on that family).
    #[cfg(windows)]
    UnicastIf { v4: u32, v6: u32 },
    /// The interface's index.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    BoundIf(u32),
    /// The interface's name.
    #[cfg(target_os = "linux")]
    Device(String),
    /// The network's handle (`Network.getNetworkHandle`).
    #[cfg(target_os = "android")]
    Network(u64),
}

impl Found {
    /// Whether the card has an address of IPv4 (or IPv6) to reach one with.
    fn has_family(&self, v6: bool) -> bool {
        self.card.addresses.iter().any(|a| a.is_ipv6() == v6)
    }

    /// The card as the connect log names it: "Wi-Fi (192.168.1.20)", on
    /// Android "Wi-Fi (wlan0, 192.168.1.20)".
    pub fn describe(&self) -> String {
        let mut about: Vec<String> = Vec::new();
        if cfg!(target_os = "android") && !self.card.detail.is_empty() {
            about.push(self.card.detail.clone());
        }
        if let Some(a) = self.card.addresses.first() {
            about.push(a.to_string());
        }
        if about.is_empty() {
            self.card.name.clone()
        } else {
            format!("{} ({})", self.card.name, about.join(", "))
        }
    }

    /// Ties `socket`, about to connect to an IPv6 address or an IPv4 one, to
    /// the card.
    fn tie(&self, socket: &TcpSocket, v6: bool) -> io::Result<()> {
        match &self.how {
            #[cfg(windows)]
            How::UnicastIf { v4, v6: index_v6 } => {
                use std::os::windows::io::AsRawSocket;
                tie_windows(socket.as_raw_socket(), v6, if v6 { *index_v6 } else { *v4 })
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            How::BoundIf(index) => {
                let sock = socket2::SockRef::from(socket);
                let index = std::num::NonZeroU32::new(*index);
                if v6 {
                    sock.bind_device_by_index_v6(index)
                } else {
                    sock.bind_device_by_index_v4(index)
                }
            }
            #[cfg(target_os = "linux")]
            How::Device(name) => {
                let _ = v6;
                socket2::SockRef::from(socket).bind_device(Some(name.as_bytes()))
            }
            #[cfg(target_os = "android")]
            How::Network(handle) => {
                use std::os::fd::AsRawFd;
                let _ = v6;
                // SAFETY: the socket is open for the length of the call.
                if unsafe { android::android_setsocknetwork(*handle, socket.as_raw_fd()) } == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            }
        }
    }
}

/// `IP_UNICAST_IF` takes the index in network byte order, `IPV6_UNICAST_IF`
/// in the host's.
#[cfg(windows)]
fn tie_windows(raw: std::os::windows::io::RawSocket, v6: bool, index: u32) -> io::Result<()> {
    use windows::Win32::Networking::WinSock::{setsockopt, WSAGetLastError, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IP_UNICAST_IF, SOCKET};
    if index == 0 {
        return Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "the card isn't on that IP version"));
    }
    let (level, name, value) = if v6 {
        (IPPROTO_IPV6.0, IPV6_UNICAST_IF, index.to_ne_bytes())
    } else {
        (IPPROTO_IP.0, IP_UNICAST_IF, index.to_be_bytes())
    };
    let Ok(raw) = usize::try_from(raw) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a socket"));
    };
    // SAFETY: the socket is open for the length of the call, and the value
    // is the DWORD the option takes.
    if unsafe { setsockopt(SOCKET(raw), level, name, Some(&value)) } == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
    }
}

/// The ones of `addrs` the card can reach (of a family it has an address
/// of), in their order. None of them: an error that says why.
pub fn reachable(card: &Found, addrs: Vec<SocketAddr>) -> io::Result<Vec<SocketAddr>> {
    if addrs.is_empty() {
        return Ok(addrs);
    }
    let kept: Vec<SocketAddr> = addrs.iter().copied().filter(|a| card.has_family(a.is_ipv6())).collect();
    if !kept.is_empty() {
        return Ok(kept);
    }
    let family = if addrs.iter().all(SocketAddr::is_ipv4) { "IPv4" } else { "IPv6" };
    Err(io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        format!("the network card {} has no {family} address, and the server has only {family} ones", card.card.name),
    ))
}

/// A connection to `addr` that leaves by `card`.
pub async fn connect(addr: SocketAddr, card: &Found) -> io::Result<TcpStream> {
    let socket = if addr.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    card.tie(&socket, addr.is_ipv6()).map_err(|e| tie_failed(e, &card.card.name))?;
    socket.connect(addr).await.map_err(connect_failed)
}

/// What a connect by a card that failed says. Windows answers "not valid in
/// its context" (WSAEADDRNOTAVAIL) when the card has no way to the address;
/// a VPN or proxy program that redirects the app's connections to a proxy on
/// this computer (on 127.0.0.1) gets the same answer, and is easy to miss.
fn connect_failed(e: io::Error) -> io::Error {
    const WSAEADDRNOTAVAIL: i32 = 10049;
    if cfg!(windows) && e.raw_os_error() == Some(WSAEADDRNOTAVAIL) {
        io::Error::new(
            e.kind(),
            format!("{e}. The card has no way to that address, or a VPN or proxy program on this computer redirects this app's connections to a proxy"),
        )
    } else {
        e
    }
}

/// What a refusal to tie a socket to a card says.
fn tie_failed(e: io::Error, name: &str) -> io::Error {
    let why = if cfg!(target_os = "linux") && e.kind() == io::ErrorKind::PermissionDenied {
        format!("this system doesn't let programs use one network card for a connection (Linux 5.7 or later does): {e}")
    } else {
        format!("couldn't use the network card {name}: {e}")
    };
    io::Error::new(e.kind(), why)
}

/// The addresses of `host` (a name or an address) on port `port`, for a
/// connection that leaves by `card`. On Android the name is looked up on
/// the card's network; elsewhere the system looks it up as for any program.
pub async fn lookup(card: &Found, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    #[cfg(target_os = "android")]
    {
        let How::Network(handle) = card.how;
        let host = host.to_string();
        tokio::task::spawn_blocking(move || android::lookup(handle, &host, port)).await.map_err(io::Error::other)?
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = card;
        Ok(tokio::net::lookup_host((host, port)).await?.collect())
    }
}

/// This device's network cards now: the ones that are up, with an address
/// (a link-local IPv6 one alone doesn't count), loopback left out.
pub async fn list() -> Result<Vec<Found>, String> {
    #[cfg(target_os = "android")]
    {
        android::list().await
    }
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(windows_list).await.map_err(|e| e.to_string())?
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
    {
        tokio::task::spawn_blocking(unix_list).await.map_err(|e| e.to_string())?
    }
    #[cfg(not(any(windows, target_os = "android", target_os = "linux", target_os = "macos", target_os = "ios")))]
    {
        Ok(Vec::new())
    }
}

/// The card `choice` names, as this device has it now (none: it isn't
/// there); an error when the cards can't be read.
pub async fn find(choice: &Choice) -> Result<Option<Found>, String> {
    Ok(list().await?.into_iter().find(|f| f.card.id == choice.id))
}

/// Why a card chosen for `whose` ("this server", "the jump host x") can't
/// be used: it isn't there now.
pub fn missing(name: &str, whose: &str) -> String {
    format!(
        "The network card {name} chosen for {whose} isn't connected on this device now. Connect it, or choose another card (or Automatic) in the settings of {whose}."
    )
}

/// The addresses a card lists: IPv4 ones, and IPv6 ones that aren't
/// link-local, IPv4 first; each once.
fn listed_addresses(addrs: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for a in addrs {
        let keep = match a {
            IpAddr::V4(v4) => !v4.is_loopback() && !v4.is_unspecified(),
            IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified() && !v6.is_unicast_link_local(),
        };
        if keep && !out.contains(&a) {
            out.push(a);
        }
    }
    out.sort_by_key(IpAddr::is_ipv6);
    out
}

/// What kind of link an interface is, by its name, where the name tells:
/// tunnels and VPNs everywhere, and on iOS Wi-Fi (`en0`), mobile data
/// (`pdp_ip0`) and the rest of `en*` (a USB adapter).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", target_os = "ios", test)), allow(dead_code))]
fn kind_by_name(name: &str, ios: bool) -> &'static str {
    let starts = |p: &[&str]| p.iter().any(|p| name.starts_with(p));
    if starts(&["utun", "ipsec", "ppp", "tun", "tap", "wg", "zt", "tailscale"]) {
        "vpn"
    } else if starts(&["pdp_ip", "wwan", "wwp"]) {
        "cellular"
    } else if ios && name == "en0" {
        "wifi"
    } else if ios && name.starts_with("en") {
        "ethernet"
    } else {
        ""
    }
}

// ---------------------------------------------------------------------------
// Windows: the adapters GetAdaptersAddresses lists.
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn windows_list() -> Result<Vec<Found>, String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD,
        IF_TYPE_IEEE80211, IF_TYPE_PPP, IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, IF_TYPE_WWANPP,
        IF_TYPE_WWANPP2, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::AF_UNSPEC;
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    const ERROR_NO_DATA: u32 = 232;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    // u64s: the list is read in place, and its structs want 8-byte alignment.
    let mut buf: Vec<u64> = Vec::new();
    let mut tries = 0;
    loop {
        buf.resize((size as usize).div_ceil(8), 0);
        // SAFETY: `buf` holds `size` bytes, as the call is told.
        let rc = unsafe {
            GetAdaptersAddresses(u32::from(AF_UNSPEC.0), flags, None, Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()), &mut size)
        };
        match rc {
            0 => break,
            ERROR_NO_DATA => return Ok(Vec::new()),
            // More adapters came meanwhile: `size` says how much is needed now.
            ERROR_BUFFER_OVERFLOW if tries < 4 => tries += 1,
            e => return Err(io::Error::from_raw_os_error(e as i32).to_string()),
        }
    }

    let mut out = Vec::new();
    let mut at = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !at.is_null() {
        // SAFETY: a node of the list the call wrote into `buf`, alive with it.
        let a = unsafe { &*at };
        at = a.Next;
        if a.IfType == IF_TYPE_SOFTWARE_LOOPBACK || a.OperStatus != IfOperStatusUp {
            continue;
        }
        let mut addrs = Vec::new();
        let mut u = a.FirstUnicastAddress;
        while !u.is_null() {
            // SAFETY: as above.
            let ua = unsafe { &*u };
            u = ua.Next;
            if let Some(ip) = windows_ip(ua.Address.lpSockaddr) {
                addrs.push(ip);
            }
        }
        let addresses = listed_addresses(addrs);
        if addresses.is_empty() {
            continue;
        }
        // SAFETY (the three): strings of the list, NUL-terminated, or null.
        let id = if a.AdapterName.is_null() { String::new() } else { unsafe { a.AdapterName.to_string() }.unwrap_or_default() };
        let name = wide(a.FriendlyName);
        let detail = wide(a.Description);
        if id.is_empty() {
            continue;
        }
        let kind = match a.IfType {
            IF_TYPE_IEEE80211 => "wifi",
            IF_TYPE_ETHERNET_CSMACD => "ethernet",
            IF_TYPE_WWANPP | IF_TYPE_WWANPP2 => "cellular",
            IF_TYPE_PPP | IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL => "vpn",
            _ => "",
        };
        // SAFETY: the union's two u32s (its length and the IPv4 index).
        let v4 = unsafe { a.Anonymous1.Anonymous.IfIndex };
        let name = if name.is_empty() { detail.clone() } else { name };
        out.push(Found {
            card: Card { id, name, detail, kind, addresses },
            how: How::UnicastIf { v4, v6: a.Ipv6IfIndex },
        });
    }
    Ok(out)
}

/// A UTF-16 string of the adapter list (null: empty).
#[cfg(windows)]
fn wide(s: windows::core::PWSTR) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: NUL-terminated, alive with the list.
    unsafe { s.to_string() }.unwrap_or_default()
}

/// The address in a SOCKADDR of the adapter list.
#[cfg(windows)]
fn windows_ip(sa: *const windows::Win32::Networking::WinSock::SOCKADDR) -> Option<IpAddr> {
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6};
    if sa.is_null() {
        return None;
    }
    // SAFETY: the family says which struct it is, and the list keeps it alive.
    unsafe {
        let family = (*sa).sa_family;
        if family == AF_INET {
            // In network byte order: the bytes as they lie are the address's.
            let sin = &*sa.cast::<SOCKADDR_IN>();
            Some(IpAddr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes()))
        } else if family == AF_INET6 {
            let sin6 = &*sa.cast::<SOCKADDR_IN6>();
            Some(IpAddr::from(sin6.sin6_addr.u.Byte))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Linux, macOS, iOS: the interfaces getifaddrs lists.
// ---------------------------------------------------------------------------

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
fn unix_list() -> Result<Vec<Found>, String> {
    use std::ffi::CStr;

    struct Iface {
        name: String,
        flags: u32,
        addrs: Vec<IpAddr>,
    }
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head`, freed below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // One entry an address: gathered by the interface's name, in the
    // system's order.
    let mut seen: Vec<Iface> = Vec::new();
    let mut at = head;
    while !at.is_null() {
        // SAFETY: a node of the list, alive until freeifaddrs.
        let ifa = unsafe { &*at };
        at = ifa.ifa_next;
        if ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: a NUL-terminated name.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
        let ip = sockaddr_ip(ifa.ifa_addr);
        let flags: u32 = ifa.ifa_flags;
        match seen.iter_mut().find(|i| i.name == name) {
            Some(i) => {
                i.flags |= flags;
                i.addrs.extend(ip);
            }
            None => seen.push(Iface { name, flags, addrs: ip.into_iter().collect() }),
        }
    }
    // SAFETY: the list getifaddrs gave, freed once.
    unsafe { libc::freeifaddrs(head) };

    let up = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
    let mut out = Vec::new();
    for i in seen {
        if i.flags & up != up || i.flags & (libc::IFF_LOOPBACK as u32) != 0 {
            continue;
        }
        let addresses = listed_addresses(i.addrs);
        if addresses.is_empty() {
            continue;
        }
        #[cfg(target_os = "linux")]
        let (kind, how) = (linux_kind(&i.name), How::Device(i.name.clone()));
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let (kind, how) = {
            let Ok(c_name) = std::ffi::CString::new(i.name.as_str()) else { continue };
            // SAFETY: a NUL-terminated name.
            let index = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
            if index == 0 {
                continue;
            }
            (kind_by_name(&i.name, cfg!(target_os = "ios")), How::BoundIf(index))
        };
        out.push(Found { card: Card { id: i.name.clone(), name: i.name, detail: String::new(), kind, addresses }, how });
    }
    Ok(out)
}

/// The address in a sockaddr (of getifaddrs' list, of a lookup's answer),
/// if it's IPv4 or IPv6.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", target_os = "android"))]
fn sockaddr_ip(sa: *const libc::sockaddr) -> Option<IpAddr> {
    if sa.is_null() {
        return None;
    }
    // SAFETY: the family says which struct it is, and the list keeps it alive.
    unsafe {
        match libc::c_int::from((*sa).sa_family) {
            libc::AF_INET => {
                let sin = &*sa.cast::<libc::sockaddr_in>();
                Some(IpAddr::from(sin.sin_addr.s_addr.to_ne_bytes()))
            }
            libc::AF_INET6 => {
                let sin6 = &*sa.cast::<libc::sockaddr_in6>();
                Some(IpAddr::from(sin6.sin6_addr.s6_addr))
            }
            _ => None,
        }
    }
}

/// What kind of link a Linux interface is: what /sys says (a wireless one,
/// a tun/tap, one with a device behind it), else its name.
#[cfg(target_os = "linux")]
fn linux_kind(name: &str) -> &'static str {
    let at = std::path::Path::new("/sys/class/net").join(name);
    if at.join("wireless").exists() || at.join("phy80211").exists() {
        "wifi"
    } else if at.join("tun_flags").exists() {
        "vpn"
    } else {
        match kind_by_name(name, false) {
            "" if at.join("device").exists() => "ethernet",
            kind => kind,
        }
    }
}

// ---------------------------------------------------------------------------
// Android: its networks, as ConnectivityManager has them (the app's plugin,
// SubmarinePlugin.kt `networks`, through android_bridge.rs).
// ---------------------------------------------------------------------------

/// One network as the plugin gives it.
#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub struct AndroidNet {
    /// `Network.getNetworkHandle()`.
    pub handle: i64,
    /// "wifi", "cellular", "ethernet", "vpn", "bluetooth", "usb" or "other".
    pub kind: String,
    /// The interface: wlan0, rmnet_data2, tun0.
    #[serde(default)]
    pub iface: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    /// It's said to reach the internet, and Android checked that it does.
    #[serde(default)]
    pub internet: bool,
    #[serde(default)]
    pub validated: bool,
    /// The network the system uses now.
    #[serde(default, rename = "default")]
    pub is_default: bool,
}

/// The kinds, in the order the form lists them, and their English names.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
const ANDROID_KINDS: [(&str, &str); 7] = [
    ("wifi", "Wi-Fi"),
    ("ethernet", "Ethernet"),
    ("cellular", "Mobile data"),
    ("vpn", "VPN"),
    ("usb", "USB"),
    ("bluetooth", "Bluetooth"),
    ("other", "Other network"),
];

/// Android's networks as cards with their handles: one a kind, the one that
/// serves best (checked by Android to reach the internet, then the one in use
/// now), in ANDROID_KINDS' order. A network without an address is left out,
/// and so is one that isn't for the internet: with mobile data off, a phone
/// still has a cellular network for calls (IMS), which is no way to a server.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn android_cards(nets: Vec<AndroidNet>) -> Vec<(Card, u64)> {
    let score = |n: &AndroidNet| (n.validated, n.is_default);
    let mut out = Vec::new();
    for (kind, label) in ANDROID_KINDS {
        let best = nets
            .iter()
            .filter(|n| n.internet)
            .filter(|n| n.kind == kind || (kind == "other" && !ANDROID_KINDS.iter().any(|(k, _)| *k == n.kind)))
            .filter_map(|n| {
                let addresses = listed_addresses(n.addresses.iter().filter_map(|a| a.parse::<IpAddr>().ok()));
                (!addresses.is_empty()).then_some((n, addresses))
            })
            .max_by_key(|(n, _)| score(n));
        if let Some((n, addresses)) = best {
            let card = Card { id: kind.to_string(), name: label.to_string(), detail: n.iface.clone(), kind, addresses };
            // A handle is an unsigned 64-bit value Java hands over as a long.
            out.push((card, n.handle as u64));
        }
    }
    out
}

#[cfg(target_os = "android")]
mod android {
    use super::{android_cards, AndroidNet, Found, How};
    use std::ffi::CString;
    use std::future::Future;
    use std::io;
    use std::net::SocketAddr;
    use std::os::raw::{c_char, c_int};
    use std::pin::Pin;
    use std::sync::OnceLock;

    #[link(name = "android")]
    extern "C" {
        // <android/multinetwork.h>, API 23. `net_handle_t` is a uint64_t.
        pub fn android_setsocknetwork(network: u64, fd: c_int) -> c_int;
        fn android_getaddrinfofornetwork(
            network: u64,
            node: *const c_char,
            service: *const c_char,
            hints: *const libc::addrinfo,
            res: *mut *mut libc::addrinfo,
        ) -> c_int;
    }

    type Networks = Pin<Box<dyn Future<Output = Result<Vec<AndroidNet>, String>> + Send>>;
    type Lister = Box<dyn Fn() -> Networks + Send + Sync>;
    static LISTER: OnceLock<Lister> = OnceLock::new();

    /// How the networks are asked for: through the app's plugin, which only
    /// android_bridge.rs reaches. Set once, when the plugin is ready.
    pub fn set_lister(f: Lister) {
        let _ = LISTER.set(f);
    }

    pub async fn list() -> Result<Vec<Found>, String> {
        let lister = LISTER.get().ok_or("The Android bridge isn't ready.")?;
        let nets = lister().await?;
        Ok(android_cards(nets).into_iter().map(|(card, handle)| Found { card, how: How::Network(handle) }).collect())
    }

    /// `host`'s addresses, looked up on the network `handle` (blocking).
    pub fn lookup(handle: u64, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let node = CString::new(host).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a host name has no NUL"))?;
        // SAFETY: all-zero is a valid addrinfo ("no hints" but those set).
        let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
        hints.ai_family = libc::AF_UNSPEC;
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut res: *mut libc::addrinfo = std::ptr::null_mut();
        // SAFETY: valid strings and hints; `res` is freed below.
        let rc = unsafe { android_getaddrinfofornetwork(handle, node.as_ptr(), std::ptr::null(), &hints, &mut res) };
        if rc != 0 {
            // SAFETY: gai_strerror gives a static string.
            let why = unsafe { std::ffi::CStr::from_ptr(libc::gai_strerror(rc)) }.to_string_lossy().into_owned();
            return Err(io::Error::other(format!("failed to lookup address information: {why}")));
        }
        let mut out = Vec::new();
        let mut at = res;
        while !at.is_null() {
            // SAFETY: a node of the list, alive until freeaddrinfo.
            let ai = unsafe { &*at };
            at = ai.ai_next;
            if let Some(ip) = super::sockaddr_ip(ai.ai_addr) {
                out.push(SocketAddr::new(ip, port));
            }
        }
        // SAFETY: the list the lookup gave, freed once.
        unsafe { libc::freeaddrinfo(res) };
        Ok(out)
    }
}

#[cfg(target_os = "android")]
pub use android::set_lister as set_android_lister;

/// A card with these addresses for tests, tied to the loopback interface
/// where a socket is tied by an index or a name.
#[cfg(test)]
pub(crate) fn test_card(addrs: &[&str]) -> Found {
    #[cfg(windows)]
    // The loopback pseudo-interface is index 1 on every Windows.
    let how = How::UnicastIf { v4: 1, v6: 1 };
    #[cfg(target_os = "linux")]
    let how = How::Device("lo".into());
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let how = {
        let lo = std::ffi::CString::new("lo0").unwrap();
        How::BoundIf(unsafe { libc::if_nametoindex(lo.as_ptr()) })
    };
    #[cfg(target_os = "android")]
    let how = How::Network(0);
    Found {
        card: Card {
            id: "test".into(),
            name: "Test card".into(),
            detail: String::new(),
            kind: "",
            addresses: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        },
        how,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(addrs: &[&str]) -> Found {
        test_card(addrs)
    }

    fn addrs(list: &[&str]) -> Vec<SocketAddr> {
        list.iter().map(|a| a.parse().unwrap()).collect()
    }

    #[test]
    fn a_choice_is_kept_as_an_id_and_a_name() {
        let c = Choice { id: " {6B8A-01} ".into(), name: " Wi-Fi\n2 ".into() }.checked().unwrap();
        assert_eq!(c, Choice { id: "{6B8A-01}".into(), name: "Wi-Fi2".into() });
        let no_name = Choice { id: "eth0".into(), name: " ".into() }.checked().unwrap();
        assert_eq!(no_name.name, "eth0", "a card without a name goes by its id");
        assert!(Choice { id: "  ".into(), name: "x".into() }.checked().is_err());
        assert!(Choice { id: "eth\u{0}0".into(), name: "x".into() }.checked().is_err());
        assert!(Choice { id: "e".repeat(257), name: "x".into() }.checked().is_err());
        assert_eq!(Choice { id: "e".into(), name: "n".repeat(300) }.checked().unwrap().name.len(), 256);
    }

    #[test]
    fn a_card_lists_ipv4_first_and_no_link_local_ipv6() {
        let got = listed_addresses(
            ["fe80::1", "2001:db8::5", "10.0.0.7", "127.0.0.1", "::1", "10.0.0.7", "169.254.3.4", "0.0.0.0"]
                .iter()
                .map(|a| a.parse::<IpAddr>().unwrap()),
        );
        let want: Vec<IpAddr> = ["10.0.0.7", "169.254.3.4", "2001:db8::5"].iter().map(|a| a.parse().unwrap()).collect();
        assert_eq!(got, want, "a link-local IPv4 address stays: a cable straight to a device has one");
    }

    #[test]
    fn only_the_families_the_card_has_are_tried() {
        let both = addrs(&["[2001:db8::1]:22", "192.0.2.1:22", "[2001:db8::2]:22", "192.0.2.2:22"]);
        assert_eq!(reachable(&card(&["10.0.0.7"]), both.clone()).unwrap(), addrs(&["192.0.2.1:22", "192.0.2.2:22"]));
        assert_eq!(reachable(&card(&["2001:db8::9"]), both.clone()).unwrap(), addrs(&["[2001:db8::1]:22", "[2001:db8::2]:22"]));
        assert_eq!(reachable(&card(&["10.0.0.7", "2001:db8::9"]), both.clone()).unwrap(), both);
        let e = reachable(&card(&["2001:db8::9"]), addrs(&["192.0.2.1:22"])).unwrap_err();
        assert_eq!(e.to_string(), "the network card Test card has no IPv4 address, and the server has only IPv4 ones");
        let e = reachable(&card(&["10.0.0.7"]), addrs(&["[2001:db8::1]:22"])).unwrap_err();
        assert_eq!(e.to_string(), "the network card Test card has no IPv6 address, and the server has only IPv6 ones");
        assert!(reachable(&card(&["10.0.0.7"]), Vec::new()).unwrap().is_empty(), "nothing found is the lookup's to tell");
    }

    #[test]
    fn windows_not_valid_in_its_context_says_what_it_can_mean() {
        let e = connect_failed(io::Error::from_raw_os_error(10049));
        let said = e.to_string();
        if cfg!(windows) {
            assert!(said.ends_with("redirects this app's connections to a proxy"), "{said}");
            assert_eq!(e.kind(), io::ErrorKind::AddrNotAvailable);
        } else {
            assert!(!said.contains("proxy"), "{said}");
        }
        let other = connect_failed(io::Error::from(io::ErrorKind::ConnectionRefused));
        assert_eq!(other.kind(), io::ErrorKind::ConnectionRefused);
        assert!(!other.to_string().contains("proxy"));
    }

    #[test]
    fn the_log_names_the_card_and_its_first_address() {
        assert_eq!(card(&["10.0.0.7", "2001:db8::9"]).describe(), "Test card (10.0.0.7)");
        assert_eq!(card(&[]).describe(), "Test card");
    }

    #[test]
    fn interface_names_that_tell_their_kind() {
        assert_eq!(kind_by_name("utun3", false), "vpn");
        assert_eq!(kind_by_name("wg0", false), "vpn");
        assert_eq!(kind_by_name("tailscale0", false), "vpn");
        assert_eq!(kind_by_name("pdp_ip0", true), "cellular");
        assert_eq!(kind_by_name("wwan0", false), "cellular");
        assert_eq!(kind_by_name("en0", true), "wifi");
        assert_eq!(kind_by_name("en2", true), "ethernet");
        assert_eq!(kind_by_name("en0", false), "", "on a Mac en0 may be either");
        assert_eq!(kind_by_name("bridge100", true), "");
    }

    fn net(handle: i64, kind: &str, iface: &str, addresses: &[&str], flags: (bool, bool, bool)) -> AndroidNet {
        AndroidNet {
            handle,
            kind: kind.into(),
            iface: iface.into(),
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
            internet: flags.0,
            validated: flags.1,
            is_default: flags.2,
        }
    }

    #[test]
    fn android_networks_are_one_card_a_kind_the_best_one() {
        let cards = android_cards(vec![
            net(11, "cellular", "rmnet_data2", &["10.20.30.40", "fe80::1%rmnet_data2"], (true, true, false)),
            net(12, "wifi", "wlan0", &["192.168.1.20"], (true, false, false)),
            net(13, "wifi", "wlan1", &["192.168.49.1"], (true, true, true)),
            net(14, "vpn", "tun0", &[], (true, true, false)),
            net(15, "satellite", "sat0", &["100.64.0.2"], (true, true, false)),
            net(i64::MIN, "ethernet", "eth0", &["fe80::2%eth0", "2001:db8::7"], (true, false, false)),
        ]);
        let got: Vec<(&str, &str, &str, u64)> = cards.iter().map(|(c, h)| (c.id.as_str(), c.name.as_str(), c.detail.as_str(), *h)).collect();
        assert_eq!(
            got,
            [
                ("wifi", "Wi-Fi", "wlan1", 13),
                ("ethernet", "Ethernet", "eth0", 1 << 63),
                ("cellular", "Mobile data", "rmnet_data2", 11),
                ("other", "Other network", "sat0", 15),
            ],
            "Wi-Fi checked by Android wins; a VPN without an address isn't listed; an unknown kind is Other"
        );
        assert_eq!(cards[2].0.addresses, vec!["10.20.30.40".parse::<IpAddr>().unwrap()], "a link-local address with its scope is left out");
        assert_eq!(cards[2].0.kind, "cellular");
    }

    #[test]
    fn android_networks_not_for_the_internet_are_no_cards() {
        // Mobile data off: the phone keeps its network for calls (IMS), with
        // an address but not for the internet.
        let ims = net(21, "cellular", "rmnet_data1", &["2001:db8::5"], (false, false, false));
        let wifi = net(22, "wifi", "wlan0", &["192.168.1.20"], (true, true, true));
        let ids = |cards: Vec<(Card, u64)>| cards.into_iter().map(|(c, h)| (c.id, h)).collect::<Vec<_>>();
        assert_eq!(ids(android_cards(vec![ims.clone(), wifi.clone()])), [("wifi".to_string(), 22)], "no Mobile data while it is off");
        // Mobile data on as well: that network is the card, not the one for calls.
        let data = net(23, "cellular", "rmnet_data2", &["10.20.30.40"], (true, false, false));
        assert_eq!(ids(android_cards(vec![ims, data, wifi])), [("wifi".to_string(), 22), ("cellular".to_string(), 23)]);
    }

    #[test]
    fn android_networks_come_from_the_plugin_as_json() {
        let nets: Vec<AndroidNet> = serde_json::from_str(
            r#"[{"handle": 433791696846, "kind": "wifi", "iface": "wlan0", "addresses": ["192.168.1.20"], "internet": true, "validated": true, "default": true},
                {"handle": 1, "kind": "vpn"}]"#,
        )
        .unwrap();
        assert_eq!(nets[0].handle, 433_791_696_846);
        assert!(nets[0].is_default && nets[0].validated && nets[0].internet);
        assert!(nets[1].iface.is_empty() && nets[1].addresses.is_empty() && !nets[1].is_default);
    }

    /// The card's addresses, its family and the loopback tie work together:
    /// a connection over loopback tied to the loopback interface goes through.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_connection_tied_to_the_loopback_interface_reaches_a_local_server() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = server.local_addr().unwrap();
        let lo = card(&["127.0.0.2"]);
        let conn = tokio::time::timeout(std::time::Duration::from_secs(10), connect(at, &lo)).await.unwrap().unwrap();
        assert_eq!(conn.peer_addr().unwrap(), at);
    }

    /// A socket tied to a card that can't reach the address doesn't get
    /// there some other way: one tied to a real card doesn't reach this
    /// computer's loopback address.
    #[cfg(any(windows, target_os = "linux"))]
    #[tokio::test]
    async fn a_connection_tied_to_another_card_doesnt_reach_loopback() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = server.local_addr().unwrap();
        let cards = list().await.unwrap();
        let Some(other) = cards.iter().find(|c| c.has_family(false)) else {
            eprintln!("no network card with IPv4 here: nothing to check");
            return;
        };
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), connect(at, other)).await;
        assert!(!matches!(got, Ok(Ok(_))), "tied to {}, the connection reached 127.0.0.1", other.describe());
    }

    /// Tied to a real card, a connection reaches a server on that card's own
    /// address (and so the tie itself is allowed: on Linux, without any
    /// privilege since 5.7). Linux only: on Windows and macOS a test that
    /// listens on a card's address makes the system firewall ask the user.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_connection_tied_to_a_card_reaches_a_server_on_its_address() {
        let cards = list().await.unwrap();
        let Some((card, ip)) = cards.iter().find_map(|c| c.card.addresses.iter().find(|a| a.is_ipv4()).map(|a| (c, *a))) else {
            eprintln!("no network card with IPv4 here: nothing to check");
            return;
        };
        let server = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let at = server.local_addr().unwrap();
        let conn = tokio::time::timeout(std::time::Duration::from_secs(10), connect(at, card)).await;
        assert!(matches!(conn, Ok(Ok(_))), "tied to {}: {conn:?}", card.describe());
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn the_cards_listed_are_up_with_an_address_and_never_loopback() {
        for f in list().await.unwrap() {
            assert!(!f.card.id.is_empty() && !f.card.name.is_empty(), "{f:?}");
            assert!(!f.card.addresses.is_empty(), "{f:?}");
            assert!(f.card.addresses.iter().all(|a| !a.is_loopback()), "{f:?}");
            if cfg!(windows) {
                assert!(f.card.id.starts_with('{') && f.card.id.ends_with('}'), "an adapter's GUID: {}", f.card.id);
            }
        }
    }

    #[tokio::test]
    async fn a_card_that_isnt_there_isnt_found() {
        assert!(find(&Choice { id: "no-such-card-here".into(), name: "Old USB adapter".into() }).await.unwrap().is_none());
        assert_eq!(
            missing("Old USB adapter", "the jump host bastion"),
            "The network card Old USB adapter chosen for the jump host bastion isn't connected on this device now. Connect it, or choose another card (or Automatic) in the settings of the jump host bastion."
        );
    }
}

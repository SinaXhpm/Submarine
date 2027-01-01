//! The sites of WinSCP and the servers of MTPuTTY, for the import (#509): read
//! where the two keep them on this computer, or from a pasted `WinSCP.ini`,
//! registry export or `mtputty.xml`.
//!
//! Both keep passwords in a form anyone with the file can undo, with a key
//! made from the user's and the server's name. They come in with the sites,
//! as FileZilla's do, after the page asks when the profile is shared. What
//! WinSCP's master password protects stays behind, and the server asks for
//! its password when connecting.

use super::{putty_unescape, strip_reg_dword, strip_reg_string, ImportedHost, ImportedProxy};
use std::collections::HashMap;

/// The most of a file that is read; thousands of sites are a few MiB.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// One site's settings, as the program wrote them.
type Values = HashMap<String, String>;

/// A name or a text as WinSCP and PuTTY write them: `%20` for a space, and a
/// byte order mark first when it isn't plain ASCII (WinSCP).
fn unescape(s: &str) -> String {
    let s = putty_unescape(s);
    s.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(s)
}

/// An address Submarine can take: no blank, no control character.
fn usable_host(host: &str) -> bool {
    !host.is_empty() && host.len() <= 253 && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Nothing that would end a line where a server reads the login.
fn one_line(s: &str) -> bool {
    !s.contains(['\r', '\n', '\0'])
}

// ── WinSCP ─────────────────────────────────────────────────────────────────

const WINSCP_REGISTRY: &str = "\\WinSCP 2\\Sessions\\";

/// The site a section header names: `[Sessions\name]` in an ini file,
/// `[HKEY_CURRENT_USER\Software\Martin Prikryl\WinSCP 2\Sessions\name]` in a
/// registry export.
fn winscp_section(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?;
    let name = match inner.strip_prefix("Sessions\\") {
        Some(name) => name,
        None => &inner[inner.find(WINSCP_REGISTRY)? + WINSCP_REGISTRY.len()..],
    };
    (!name.is_empty()).then_some(name)
}

/// Whether a pasted text is WinSCP's: its ini file, or an export of its
/// registry key.
pub(crate) fn is_winscp(text: &str) -> bool {
    text.lines().any(|l| winscp_section(l.trim()).is_some())
}

pub(crate) fn parse_winscp(text: &str) -> Result<Vec<ImportedHost>, String> {
    if text.len() > MAX_BYTES {
        return Err("WinSCP's sites are too big to read".into());
    }
    let mut sites: Vec<(String, Values)> = Vec::new();
    let mut in_site = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            let name = winscp_section(line);
            in_site = name.is_some();
            sites.extend(name.map(|n| (n.to_string(), Values::new())));
            continue;
        }
        let (true, Some((key, value)), Some((_, values))) = (in_site, line.split_once('='), sites.last_mut()) else { continue };
        let value = value.trim();
        // `"text"` and `dword:0000001f` in a registry export, as it is in an ini file.
        let value = strip_reg_string(value).or_else(|| strip_reg_dword(value).map(|n| n.to_string())).unwrap_or_else(|| value.to_string());
        values.insert(key.trim().trim_matches('"').to_string(), value);
    }
    winscp_hosts(&sites)
}

fn winscp_hosts(sites: &[(String, Values)]) -> Result<Vec<ImportedHost>, String> {
    let hosts: Vec<ImportedHost> = sites.iter().filter_map(|(name, values)| winscp_host(name, values)).collect();
    if hosts.is_empty() {
        return Err("WinSCP has no SFTP, SCP or FTP sites to import.".into());
    }
    Ok(hosts)
}

/// A site as a host. WinSCP writes only what differs from its defaults: SFTP
/// on port 22. SFTP and SCP sites become SSH servers, FTP ones FTP servers
/// with the encryption they had. WebDAV and S3 are left out.
fn winscp_host(name: &str, values: &Values) -> Option<ImportedHost> {
    let text = |key: &str| values.get(key).map(|v| unescape(v)).filter(|v| !v.trim().is_empty());
    let number = |key: &str, usual: u32| values.get(key).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(usual);
    let port = |key: &str| u16::try_from(number(key, 22)).ok().filter(|p| *p > 0).unwrap_or(22);
    // "Folder/Site". A workspace is a set of open tabs, not a site.
    let name = unescape(name);
    if name == "Default Settings" || number("IsWorkspace", 0) != 0 {
        return None;
    }
    let mut path: Vec<String> = name.split('/').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect();

    let (mut user, mut host) = (text("UserName").unwrap_or_default(), text("HostName")?);
    // `user@host`, as WinSCP reads it.
    if let Some((u, h)) = host.rsplit_once('@').map(|(u, h)| (u.to_string(), h.to_string())) {
        (user, host) = (u, h);
    }
    if !usable_host(&host) || !one_line(&user) {
        return None;
    }
    let protocol = match (number("FSProtocol", 1), number("Ftps", 0)) {
        (0..=2, _) => None,
        (5, 0) => Some("ftp"),
        (5, 1) => Some("ftps-implicit"),
        (5, _) => Some("ftps"),
        _ => return None,
    };
    let password = text("PasswordPlain")
        .or_else(|| winscp_password(values.get("Password")?, &format!("{user}{host}")))
        .filter(|p| !p.is_empty() && one_line(p));

    // The SSH server it goes through.
    let proxy_jump = (protocol.is_none() && number("Tunnel", 0) != 0).then(|| text("TunnelHostName")).flatten().map(|hop| {
        let user = text("TunnelUserName").filter(|_| !hop.contains('@')).map(|u| format!("{u}@")).unwrap_or_default();
        match port("TunnelPortNumber") {
            22 => format!("{user}{hop}"),
            p => format!("{user}{hop}:{p}"),
        }
    });
    let (mut proxy, mut proxy_left_out) = (None, None);
    let through = |kind: &str| {
        Some(ImportedProxy { kind: kind.into(), host: text("ProxyHost").unwrap_or_else(|| "proxy".into()), port: u16::try_from(number("ProxyPort", 80)).ok().filter(|p| *p > 0).unwrap_or(80) })
    };
    match values.get("ProxyMethod").map(|m| m.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "socks4") => proxy_left_out = Some("socks4".to_string()),
        Some("2" | "socks5") => proxy = through("socks5"),
        Some("3" | "http") => proxy = through("http"),
        Some("4" | "telnet") => proxy_left_out = Some("telnet".to_string()),
        Some("5" | "cmd") => proxy_left_out = Some("command".to_string()),
        _ => {}
    }
    Some(ImportedHost {
        host_alias: path.pop().unwrap_or_else(|| host.clone()),
        hostname: host,
        port: port("PortNumber"),
        user,
        identity_file: if protocol.is_none() { text("PublicKeyFile") } else { None },
        proxy_jump,
        protocol: protocol.map(str::to_string),
        password,
        folder: (!path.is_empty()).then_some(path),
        proxy,
        proxy_left_out,
        ..Default::default()
    })
}

/// A password as WinSCP keeps it (its Security.cpp): bytes in hex, each turned
/// around with one fixed number, a random stretch first to skip, and the
/// user's and the host's name (`key`) before the password. One its master
/// password protects is marked so, and isn't read.
fn winscp_password(hex: &str, key: &str) -> Option<String> {
    const MAGIC: u8 = 0xA3;
    const FLAG: u8 = 0xFF;
    let hex = hex.trim();
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = (0..hex.len()).step_by(2).filter_map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).map(|b| !(b ^ MAGIC));
    let first = bytes.next()?;
    let length = match first {
        FLAG => match bytes.next()? {
            0 => usize::from(bytes.next()?),
            2 => (usize::from(bytes.next()?) << 8) | usize::from(bytes.next()?),
            _ => return None,
        },
        // Before the flag, the length came first, and there was no key.
        short => usize::from(short),
    };
    let skip = usize::from(bytes.next()?);
    let plain: Vec<u8> = bytes.skip(skip).take(length).collect();
    if plain.len() < length {
        return None;
    }
    let plain = String::from_utf8(plain).ok()?;
    if first == FLAG { plain.strip_prefix(key).map(str::to_string) } else { Some(plain) }
}

// ── MTPuTTY ────────────────────────────────────────────────────────────────

/// Whether a pasted text is MTPuTTY's list (`mtputty.xml`, or its export).
pub(crate) fn is_mtputty(text: &str) -> bool {
    text.starts_with('<') && text.contains("<Node ") && text.contains("<ServerName")
}

/// MTPuTTY's servers. `putty` has PuTTY's own saved sessions by name, when
/// they can be read: a server of MTPuTTY's can leave its address, port, user
/// and key file to one of them. The XML may have no DTD (roxmltree's
/// default), so no entity can grow it or reach outside it.
pub(crate) fn parse_mtputty(text: &str, putty: &HashMap<String, Values>) -> Result<Vec<ImportedHost>, String> {
    if text.len() > MAX_BYTES {
        return Err("MTPuTTY's list is too big to read".into());
    }
    let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("This isn't MTPuTTY's list: {e}"))?;
    let mut hosts = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("Node") && n.attribute("Type") == Some("1")) {
        let field = |name: &str| node_text(node, name);
        let nothing = Values::new();
        let session = field("SavedSession").and_then(|s| putty.get(&s)).unwrap_or(&nothing);
        let saved = |key: &str| session.get(key).map(|v| unescape(v)).filter(|v| !v.trim().is_empty());

        let (server, login) = (field("ServerName"), field("UserName"));
        let Some(mut host) = server.clone().or_else(|| saved("HostName")) else { continue };
        let mut user = login.clone().or_else(|| saved("UserName")).unwrap_or_default();
        if let Some((u, h)) = host.rsplit_once('@').map(|(u, h)| (u.to_string(), h.to_string())) {
            if user.is_empty() {
                user = u;
            }
            host = h;
        }
        if !usable_host(&host) || !one_line(&user) {
            continue;
        }
        // The kind is in the command line MTPuTTY starts PuTTY with.
        let line = field("CLParams").unwrap_or_default();
        let asked = |flag: &str| line.split_whitespace().any(|w| w == flag);
        let kind = ["ssh", "telnet", "raw", "rlogin", "serial", "supdup"]
            .into_iter()
            .find(|k| asked(&format!("-{k}")))
            .map(str::to_string)
            .or_else(|| saved("Protocol"))
            .unwrap_or_else(|| "ssh".into());
        let (protocol, usual_port) = match kind.as_str() {
            "ssh" => (None, 22),
            "telnet" => (Some("telnet"), 23),
            _ => continue,
        };
        let port = |p: Option<String>| p.and_then(|p| p.trim().parse::<u16>().ok()).filter(|p| *p > 0);
        let password = field("Password")
            .and_then(|p| mtputty_password(&p, login.as_deref().unwrap_or(""), server.as_deref().unwrap_or("")))
            .filter(|p| !p.is_empty() && one_line(p));
        let mut folder: Vec<String> = node.ancestors().skip(1).filter(|a| a.has_tag_name("Node")).filter_map(|a| node_text(a, "DisplayName")).collect();
        folder.reverse();
        hosts.push(ImportedHost {
            host_alias: field("DisplayName").unwrap_or_else(|| host.clone()),
            hostname: host,
            port: port(field("Port")).or_else(|| port(saved("PortNumber"))).unwrap_or(usual_port),
            user,
            identity_file: if protocol.is_none() { saved("PublicKeyFile") } else { None },
            protocol: protocol.map(str::to_string),
            password,
            folder: (!folder.is_empty()).then_some(folder),
            ..Default::default()
        });
    }
    if hosts.is_empty() {
        return Err("MTPuTTY's list has no SSH or telnet servers to import.".into());
    }
    Ok(hosts)
}

fn node_text(node: roxmltree::Node, name: &str) -> Option<String> {
    node.children().find(|c| c.has_tag_name(name)).and_then(|c| c.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// A password's text: UTF-16 from MTPuTTY 1.7 on, UTF-8 before. UTF-16 has
/// zeros or other control bytes in it, or isn't UTF-8 at all.
#[cfg(any(windows, test))]
fn mtputty_text(plain: &[u8]) -> Option<String> {
    let wide = plain.len() % 2 == 0 && (plain.iter().any(|b| *b < 0x20) || std::str::from_utf8(plain).is_err());
    if wide {
        let units: Vec<u16> = plain.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16(&units).ok()
    } else {
        std::str::from_utf8(plain).ok().map(str::to_string)
    }
}

/// MTPuTTY's passwords are RC2 with a key from "1", the user's and the
/// server's name, made by Windows' own functions. So they are undone with the
/// same ones, and only on Windows: elsewhere the server asks.
#[cfg(windows)]
fn mtputty_password(encoded: &str, user: &str, server: &str) -> Option<String> {
    use base64::Engine as _;
    use windows::core::PCWSTR;
    use windows::Win32::Security::Cryptography::{
        CryptAcquireContextW, CryptCreateHash, CryptDecrypt, CryptDeriveKey, CryptDestroyHash, CryptDestroyKey, CryptHashData, CryptReleaseContext, CALG_RC2, CALG_SHA1,
        CRYPT_VERIFYCONTEXT, PROV_RSA_FULL,
    };
    let mut data = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    if data.is_empty() || data.len() % 8 != 0 {
        return None;
    }
    let seed = format!("1{}{}", user.trim(), server.trim());
    let mut len = data.len() as u32;
    // Safety: each handle is used only after the call that made it succeeded,
    // and released once; the buffer's length goes with it, and what comes out
    // is never longer than what went in.
    let ok = unsafe {
        let mut provider = 0usize;
        CryptAcquireContextW(&mut provider, PCWSTR::null(), PCWSTR::null(), PROV_RSA_FULL, CRYPT_VERIFYCONTEXT).ok()?;
        let mut hash = 0usize;
        let mut ok = CryptCreateHash(provider, CALG_SHA1, 0, 0, &mut hash).is_ok();
        if ok {
            let mut key = 0usize;
            ok = CryptHashData(hash, seed.as_bytes(), 0).is_ok() && CryptDeriveKey(provider, CALG_RC2, hash, 0, &mut key).is_ok();
            if ok {
                ok = CryptDecrypt(key, 0, true, 0, data.as_mut_ptr(), &mut len).is_ok();
                let _ = CryptDestroyKey(key);
            }
            let _ = CryptDestroyHash(hash);
        }
        let _ = CryptReleaseContext(provider, 0);
        ok
    };
    if !ok {
        return None;
    }
    data.truncate(len as usize);
    mtputty_text(&data)
}

#[cfg(not(windows))]
fn mtputty_password(_encoded: &str, _user: &str, _server: &str) -> Option<String> {
    None
}

// ── On this computer ───────────────────────────────────────────────────────

/// A lab build with `SUBMARINE_LAB_HOME` reads only below that folder, never
/// the tester's own lists (as `read_filezilla_sites`).
fn lab_home() -> Option<std::path::PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    std::env::var_os("SUBMARINE_LAB_HOME").filter(|h| !h.is_empty()).map(Into::into)
}

/// `%APPDATA%`, or the lab's folder.
fn app_data() -> Option<std::path::PathBuf> {
    lab_home().or_else(|| std::env::var_os("APPDATA").map(Into::into))
}

/// A file's text, `None` if it isn't there.
fn read_list(path: &std::path::Path, whose: &str) -> Result<Option<String>, String> {
    let Ok(meta) = std::fs::metadata(path) else { return Ok(None) };
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(format!("{whose} list is too big to read"));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{whose} list can't be read: {e}"))?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// WinSCP's sites on this computer: its `WinSCP.ini` in the user's settings
/// when it keeps one, else the registry.
#[tauri::command]
pub(crate) fn read_winscp_sites() -> Result<Vec<ImportedHost>, String> {
    if let Some(text) = app_data().map(|d| read_list(&d.join("WinSCP.ini"), "WinSCP's")).transpose()?.flatten() {
        if is_winscp(&text) {
            return parse_winscp(&text);
        }
    }
    let sites = saved_sessions("Software\\Martin Prikryl\\WinSCP 2\\Sessions", WINSCP_VALUES);
    if sites.is_empty() {
        return Err("No WinSCP sites on this computer. A portable WinSCP keeps them in its WinSCP.ini: open it, and paste it in the \"Paste an export\" tab.".into());
    }
    winscp_hosts(&sites)
}

/// MTPuTTY's servers on this computer.
#[tauri::command]
pub(crate) fn read_mtputty_servers() -> Result<Vec<ImportedHost>, String> {
    let text = app_data().map(|d| read_list(&d.join("TTYPlus").join("mtputty.xml"), "MTPuTTY's")).transpose()?.flatten();
    let Some(text) = text else {
        return Err("No MTPuTTY list on this computer. A portable MTPuTTY keeps it in its mtputty.xml: open it, and paste it in the \"Paste an export\" tab.".into());
    };
    parse_mtputty(&text, &putty_sessions())
}

/// PuTTY's saved sessions by name, for the servers of MTPuTTY's that use one.
pub(crate) fn putty_sessions() -> HashMap<String, Values> {
    saved_sessions("Software\\SimonTatham\\PuTTY\\Sessions", PUTTY_VALUES).into_iter().map(|(name, values)| (unescape(&name), values)).collect()
}

const PUTTY_VALUES: &[&str] = &["HostName", "PortNumber", "UserName", "Protocol", "PublicKeyFile"];
const WINSCP_VALUES: &[&str] = &[
    "HostName", "PortNumber", "UserName", "Password", "PasswordPlain", "FSProtocol", "Ftps", "PublicKeyFile", "IsWorkspace", "Tunnel", "TunnelHostName",
    "TunnelPortNumber", "TunnelUserName", "ProxyMethod", "ProxyHost", "ProxyPort",
];

/// The sessions under a key of this user's registry, each with the named
/// values it has.
#[cfg(windows)]
fn saved_sessions(path: &str, names: &[&str]) -> Vec<(String, Values)> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    const MOST: u32 = 20_000;
    if lab_home().is_some() {
        return Vec::new();
    }
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let path = wide(path);
    let mut key = HKEY::default();
    // Safety: opens a key for reading; closed below.
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), None, KEY_READ, &mut key) }.is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // As text: in bytes, and 32 KiB is more than any of these values.
    let mut buf = vec![0u16; 16 * 1024];
    for index in 0..MOST {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // Safety: the name buffer and its length in characters go together.
        if unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
            break;
        }
        let name = String::from_utf16_lossy(&name[..len as usize]);
        let sub = wide(&name);
        let mut values = Values::new();
        for value in names {
            let wanted = wide(value);
            let mut size = (buf.len() * 2) as u32;
            // Safety: the buffer and its size in bytes go together; the strings end in NUL.
            if unsafe { RegGetValueW(key, PCWSTR(sub.as_ptr()), PCWSTR(wanted.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) }.is_ok() {
                let chars = (size as usize / 2).min(buf.len());
                values.insert((*value).to_string(), String::from_utf16_lossy(&buf[..chars]).trim_end_matches('\0').to_string());
                continue;
            }
            let (mut number, mut size) = (0u32, 4u32);
            // Safety: a DWORD and its size.
            if unsafe { RegGetValueW(key, PCWSTR(sub.as_ptr()), PCWSTR(wanted.as_ptr()), RRF_RT_REG_DWORD, None, Some((&mut number as *mut u32).cast()), Some(&mut size)) }.is_ok() {
                values.insert((*value).to_string(), number.to_string());
            }
        }
        out.push((name, values));
    }
    // Safety: opened above.
    let _ = unsafe { RegCloseKey(key) };
    out
}

/// The two are Windows programs.
#[cfg(not(windows))]
fn saved_sessions(_path: &str, _names: &[&str]) -> Vec<(String, Values)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As WinSCP writes one: the flag, the kind, the length, how much to
    /// skip, that much of anything, then the key and the password.
    fn winscp_sealed(key: &str, password: &str, long: bool) -> String {
        let plain = format!("{key}{password}");
        let mut bytes = vec![0xFF];
        if long {
            bytes.extend([2, (plain.len() >> 8) as u8, plain.len() as u8]);
        } else {
            bytes.extend([0, plain.len() as u8]);
        }
        bytes.extend([3, 0x11, 0x22, 0x33]);
        bytes.extend(plain.bytes());
        bytes.extend([0x44; 5]);
        bytes.iter().map(|b| format!("{:02X}", !b ^ 0xA3)).collect()
    }

    fn by<'a>(hosts: &'a [ImportedHost], name: &str) -> &'a ImportedHost {
        hosts.iter().find(|h| h.host_alias == name).unwrap_or_else(|| panic!("{name} missing: {:?}", hosts.iter().map(|h| &h.host_alias).collect::<Vec<_>>()))
    }

    #[test]
    fn winscp_passwords() {
        let key = "deployweb.example";
        assert_eq!(winscp_password(&winscp_sealed(key, "s3cr3t", false), key).as_deref(), Some("s3cr3t"));
        let long = "x".repeat(300);
        assert_eq!(winscp_password(&winscp_sealed(key, &long, true), key).as_deref(), Some(long.as_str()));
        assert_eq!(winscp_password(&winscp_sealed(key, "pässwörd", false), key).as_deref(), Some("pässwörd"));
        // Another site's, one the master password protects (kind 1), cut short, not hex.
        assert_eq!(winscp_password(&winscp_sealed("rootother", "s3cr3t", false), key), None);
        assert_eq!(winscp_password(&[0xFFu8, 1, 9, 9].iter().map(|b| format!("{:02X}", !b ^ 0xA3)).collect::<String>(), key), None);
        assert_eq!(winscp_password(&winscp_sealed(key, "s3cr3t", false)[..40], key), None);
        for odd in ["", "A", "zz", "+F+F", "é1"] {
            assert_eq!(winscp_password(odd, key), None, "{odd}");
        }
    }

    #[test]
    fn a_winscp_ini() {
        let sealed = winscp_sealed("deployweb.example", "s3cr3t", false);
        let ini = format!(
            "[Configuration\\Interface]\r\nRandomSeedFile=x\r\n\
             [Sessions\\Default%20Settings]\r\nHostName=never\r\n\
             [Sessions\\Web%20host]\r\nHostName=web.example\r\nUserName=deploy\r\nPassword={sealed}\r\nPublicKeyFile=C:%5CUsers%5Cme%5Cmy%20key.ppk\r\n\
             [Sessions\\Clients/Acme/%EF%BB%BFB%C3%BCro]\r\nHostName=files.acme.test\r\nPortNumber=990\r\nUserName=me%40acme.test\r\nFSProtocol=5\r\nFtps=1\r\n\
             [Sessions\\Clients/Plain]\r\nHostName=old.test\r\nPortNumber=21\r\nFSProtocol=5\r\n\
             [Sessions\\Explicit]\r\nHostName=tls.test\r\nPortNumber=21\r\nFSProtocol=5\r\nFtps=3\r\n\
             [Sessions\\Inside]\r\nHostName=root@10.0.0.9\r\nPortNumber=2222\r\nTunnel=1\r\nTunnelHostName=jump.test\r\nTunnelUserName=hop\r\nTunnelPortNumber=2200\r\nProxyMethod=2\r\nProxyHost=px.test\r\nProxyPort=1080\r\n\
             [Sessions\\Dav]\r\nHostName=dav.test\r\nFSProtocol=6\r\n\
             [Sessions\\Bucket]\r\nHostName=s3.test\r\nFSProtocol=7\r\n\
             [Sessions\\Workspace/0000]\r\nHostName=tab.test\r\nIsWorkspace=1\r\n\
             [Sessions\\Bad]\r\nHostName=a%20b\r\n\
             [Configuration\\History]\r\nHostName=not.a.site\r\n"
        );
        let hosts = crate::parse_client_import(ini).unwrap();
        assert_eq!(hosts.len(), 5, "{:?}", hosts.iter().map(|h| &h.host_alias).collect::<Vec<_>>());
        let web = by(&hosts, "Web host");
        assert_eq!((web.hostname.as_str(), web.port, web.user.as_str(), web.password.as_deref()), ("web.example", 22, "deploy", Some("s3cr3t")));
        assert_eq!((web.protocol.as_deref(), web.identity_file.as_deref(), web.folder.as_ref()), (None, Some("C:\\Users\\me\\my key.ppk"), None));
        let explicit = by(&hosts, "Explicit");
        assert_eq!((explicit.protocol.as_deref(), explicit.port), (Some("ftps"), 21));
        let plain = by(&hosts, "Plain");
        assert_eq!((plain.protocol.as_deref(), plain.port, plain.folder.as_deref()), (Some("ftp"), 21, Some(&["Clients".to_string()][..])));
        let inside = by(&hosts, "Inside");
        assert_eq!((inside.user.as_str(), inside.hostname.as_str(), inside.port, inside.proxy_jump.as_deref()), ("root", "10.0.0.9", 2222, Some("hop@jump.test:2200")));
        assert_eq!(inside.proxy, Some(ImportedProxy { kind: "socks5".into(), host: "px.test".into(), port: 1080 }));
        let buro = hosts.iter().find(|h| h.hostname == "files.acme.test").unwrap();
        assert_eq!((buro.protocol.as_deref(), buro.port, buro.user.as_str()), (Some("ftps-implicit"), 990, "me@acme.test"));
        assert_eq!(buro.folder.as_deref(), Some(&["Clients".to_string(), "Acme".to_string()][..]));
    }

    #[test]
    fn a_winscp_registry_export() {
        let sealed = winscp_sealed("rootdb.test", "a\\b", false);
        let reg = format!(
            "Windows Registry Editor Version 5.00\r\n\r\n\
             [HKEY_CURRENT_USER\\Software\\Martin Prikryl\\WinSCP 2\\Sessions]\r\n\r\n\
             [HKEY_CURRENT_USER\\Software\\Martin Prikryl\\WinSCP 2\\Sessions\\My%20db]\r\n\"HostName\"=\"db.test\"\r\n\"UserName\"=\"root\"\r\n\"PortNumber\"=dword:000008ae\r\n\"Password\"=\"{sealed}\"\r\n\"ProxyMethod\"=dword:00000001\r\n"
        );
        let hosts = crate::parse_client_import(reg).unwrap();
        assert_eq!(hosts.len(), 1);
        let db = by(&hosts, "My db");
        assert_eq!((db.port, db.user.as_str(), db.password.as_deref(), db.proxy_left_out.as_deref()), (2222, "root", Some("a\\b"), Some("socks4")));
        // PuTTY's own export is still PuTTY's, and a list without sites says so.
        let putty = "Windows Registry Editor Version 5.00\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\box]\n\"HostName\"=\"1.2.3.4\"\n";
        assert!(!is_winscp(putty));
        assert_eq!(crate::parse_client_import(putty.into()).unwrap()[0].hostname, "1.2.3.4");
        assert!(crate::parse_client_import("[Sessions\\x]\nFSProtocol=7\nHostName=s3.test\n".into()).is_err());
    }

    const MTPUTTY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MTPutty version="1.7"><Servers><Putty>
  <Node Type="1"><SavedSession>Default Settings</SavedSession><DisplayName>TEST</DisplayName><ServerName>192.168.2.1</ServerName>
    <PuttyConType>4</PuttyConType><Port>0</Port><UserName>onadm</UserName><Password>R7eUjM9rncA=</Password><CLParams>192.168.2.1 -ssh -l onadm</CLParams></Node>
  <Node Type="0"><DisplayName>Office</DisplayName>
    <Node Type="0"><DisplayName>Racks</DisplayName>
      <Node Type="1"><SavedSession>Default Settings</SavedSession><DisplayName>Switch</DisplayName><ServerName>10.1.1.1</ServerName><Port>2323</Port><UserName></UserName><Password>!!</Password><CLParams>10.1.1.1 -telnet -P 2323</CLParams></Node>
    </Node>
    <Node Type="1"><SavedSession>my box</SavedSession><DisplayName>From PuTTY</DisplayName><ServerName></ServerName><Port>0</Port><UserName></UserName><CLParams>-load "my box"</CLParams></Node>
    <Node Type="1"><DisplayName>Console</DisplayName><ServerName>COM3</ServerName><CLParams>COM3 -serial</CLParams></Node>
    <Node Type="1"><SavedSession>gone</SavedSession><DisplayName>No address</DisplayName><ServerName></ServerName></Node>
  </Node>
</Putty></Servers></MTPutty>"#;

    #[test]
    fn mtputtys_servers() {
        let saved: Values = [("HostName", "me@box.test"), ("PortNumber", "2200"), ("Protocol", "ssh"), ("PublicKeyFile", "C:%5Ck.ppk")].map(|(k, v)| (k.to_string(), v.to_string())).into();
        assert!(is_mtputty(MTPUTTY));
        let hosts = parse_mtputty(MTPUTTY, &HashMap::from([("my box".to_string(), saved)])).unwrap();
        assert_eq!(hosts.iter().map(|h| h.host_alias.as_str()).collect::<Vec<_>>(), ["TEST", "Switch", "From PuTTY"]);
        let test = by(&hosts, "TEST");
        assert_eq!((test.hostname.as_str(), test.port, test.user.as_str(), test.protocol.as_deref(), test.folder.as_ref()), ("192.168.2.1", 22, "onadm", None, None));
        // The sample from the public description of the format: "123".
        assert_eq!(test.password.as_deref(), cfg!(windows).then_some("123"));
        let switch = by(&hosts, "Switch");
        assert_eq!((switch.protocol.as_deref(), switch.port, switch.password.as_deref()), (Some("telnet"), 2323, None));
        assert_eq!(switch.folder.as_deref(), Some(&["Office".to_string(), "Racks".to_string()][..]));
        let saved = by(&hosts, "From PuTTY");
        assert_eq!((saved.user.as_str(), saved.hostname.as_str(), saved.port, saved.identity_file.as_deref()), ("me", "box.test", 2200, Some("C:\\k.ppk")));
        assert!(parse_mtputty("<MTPutty><Servers/></MTPutty>", &HashMap::new()).is_err());
        assert!(parse_mtputty(r#"<!DOCTYPE x [<!ENTITY a "aaaa">]><MTPutty><Node Type="1"><ServerName>&a;</ServerName></Node></MTPutty>"#, &HashMap::new()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn mtputty_passwords() {
        assert_eq!(mtputty_password("R7eUjM9rncA=", "onadm", "192.168.2.1").as_deref(), Some("123"));
        // An empty one, another server's, and what isn't one.
        assert_eq!(mtputty_password("k6LrFZbnRFk=", "", "192.168.0.15").as_deref(), Some(""));
        assert_ne!(mtputty_password("R7eUjM9rncA=", "onadm", "192.168.2.2").as_deref(), Some("123"));
        for odd in ["", "!!", "YWJj"] {
            assert_eq!(mtputty_password(odd, "onadm", "192.168.2.1"), None, "{odd}");
        }
    }

    #[test]
    fn mtputty_texts_of_both_kinds() {
        let wide = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        for s in ["123", "пароль", "pä$$", "密码"] {
            assert_eq!(mtputty_text(&wide(s)).as_deref(), Some(s));
        }
        assert_eq!(mtputty_text(b"plain8").as_deref(), Some("plain8"));
        assert_eq!(mtputty_text("pässwd".as_bytes()).as_deref(), Some("pässwd"));
    }
}

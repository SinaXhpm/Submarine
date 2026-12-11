//! Import from Termius: the hosts of the Termius app on this computer, with
//! their logins, passwords, keys, groups (as folders) and proxies, read from
//! Termius's own data; and a CSV in Termius's import-template columns (csv.rs),
//! for a phone or when Termius is elsewhere.
//!
//! Termius has no export of its own. It keeps its data in its window's
//! IndexedDB (idb.rs on leveldb.rs), one database per kind (hosts,
//! ssh_configs, ssh_identities, keys, groups, ...), and seals each text field
//! with a key it keeps in the system's credential store (secret.rs). None of
//! that is documented: it is as people moving off Termius worked it out, and
//! Termius can change it in any version. So a part this can't read is left
//! out and said so, never guessed at. What is read stays in memory until the
//! user picks hosts to import; then it goes into the vault, nowhere else.
//!
//! A host refers to its settings (an `ssh_configs` row), which refer to an
//! identity (username, password, key); a group has settings too, and a host
//! takes from its groups, nearest first, whatever its own leave empty.

mod csv;
mod idb;
mod leveldb;
mod secret;

pub(crate) use csv::parse as parse_csv;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::{ImportedHost, ImportedKey, ImportedProxy};

type Row = Map<String, Value>;

/// The databases read (one object store each).
const TABLES: &[&str] = &["hosts", "groups", "ssh_configs", "ssh_identities", "ssh_config_identities", "keys", "proxies"];

const NOT_INSTALLED: &str = "Termius isn't on this computer: its data folder wasn't found.";
const NO_HOSTS: &str = "Termius on this computer has no hosts.";
const KEY_MISSING: &str =
    "Termius's key wasn't found on this computer, so its data can't be read. Open Termius once, then try again.";
const WRONG_KEY: &str =
    "The Termius key on this computer doesn't open its data. Open Termius once, then try again.";
const UNKNOWN_FORMAT: &str = "This Termius version keeps its data in a way Submarine can't read yet. A Termius CSV can be pasted under Paste instead.";

/// What reading Termius found.
#[derive(serde::Serialize)]
pub(crate) struct TermiusHosts {
    pub hosts: Vec<ImportedHost>,
    /// Hosts left out: their address couldn't be read.
    pub skipped: usize,
    /// Part of Termius's data couldn't be read (a damaged file, or one
    /// Termius was writing): a host may be missing.
    pub damaged: bool,
}

/// The hosts of the Termius app on this computer. Reading its key can show
/// the keychain's question on macOS, and waits for the answer.
pub(crate) fn read_installed() -> Result<TermiusHosts, String> {
    if cfg!(mobile) {
        return Err("Termius's own data is only read on a computer. Here, paste a Termius CSV under Paste.".into());
    }
    if cfg!(all(target_os = "macos", feature = "app-store")) {
        return Err("The Mac App Store version of Submarine can't read another app's data: Apple keeps apps apart there. Paste a Termius CSV under Paste instead.".into());
    }
    let mut found_folder = false;
    // A database that can't be read doesn't stop the search: another
    // install (the Store's, say) may have the hosts.
    let mut unreadable: Option<String> = None;
    for install in installs() {
        if !install.dir.is_dir() {
            continue;
        }
        found_folder = true;
        for dir in leveldb_dirs(&install.dir) {
            let databases = match idb::read_databases(&dir, TABLES) {
                Ok(d) => d,
                Err(e) => {
                    unreadable.get_or_insert(format!("Termius's data couldn't be read: {e}"));
                    continue;
                }
            };
            if databases.tables.get("hosts").is_none_or(Vec::is_empty) {
                continue;
            }
            let key = local_key(&install, &databases.tables)?;
            return build(databases, key.as_deref());
        }
    }
    Err(unreadable.unwrap_or_else(|| if found_folder { NO_HOSTS } else { NOT_INSTALLED }.into()))
}

/// A folder Termius may keep its data in, and the names its key may have in
/// the credential store there (secret.rs).
struct Install {
    dir: PathBuf,
    services: &'static [&'static str],
}

/// Where Termius keeps its data, most likely first. A lab build with
/// `SUBMARINE_LAB_HOME` reads only below that folder (as for ~/.ssh/config),
/// never the tester's own Termius.
fn installs() -> Vec<Install> {
    #[cfg(debug_assertions)]
    if let Some(lab) = lab_home() {
        return vec![Install { dir: lab.join("Termius"), services: &[] }];
    }
    #[allow(unused_mut)]
    let mut out = Vec::new();
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            out.push(Install { dir: PathBuf::from(appdata).join("Termius"), services: &["Termius"] });
        }
        // The Microsoft Store's Termius: Windows keeps a packaged app's
        // AppData in its package folder. Its key is in Credential Manager
        // all the same.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            if let Ok(entries) = std::fs::read_dir(PathBuf::from(local).join("Packages")) {
                let mut packages: Vec<PathBuf> = entries
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("termius"))
                    .map(|e| e.path().join("LocalCache").join("Roaming").join("Termius"))
                    .collect();
                packages.sort();
                out.extend(packages.into_iter().map(|dir| Install { dir, services: &["Termius"] }));
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) {
        out.push(Install { dir: home.join("Library/Application Support/Termius"), services: &["Termius", "Termius (MAS)"] });
        // The Mac App Store's Termius keeps it in its sandbox (com.termius.mac).
        if let Ok(entries) = std::fs::read_dir(home.join("Library/Containers")) {
            let mut containers: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("termius"))
                .map(|e| e.path().join("Data/Library/Application Support/Termius"))
                .collect();
            containers.sort();
            out.extend(containers.into_iter().map(|dir| Install { dir, services: &["Termius (MAS)", "Termius"] }));
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) {
        // The snap, the .deb or AppImage, and a Flatpak.
        out.push(Install { dir: home.join("snap/termius-app/current/.config/Termius"), services: &["termius-app", "Termius"] });
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        out.push(Install { dir: config.join("Termius"), services: &["termius-app", "Termius"] });
        out.push(Install { dir: home.join(".var/app/com.termius.Termius/config/Termius"), services: &["termius-app", "Termius"] });
    }
    out
}

#[cfg(debug_assertions)]
fn lab_home() -> Option<PathBuf> {
    std::env::var("SUBMARINE_LAB_HOME").ok().filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// The LevelDB folders of a data folder's IndexedDB: Termius's page is a
/// file:// one (`file__0`); any other origin, and Chromium's newer
/// per-bucket layout, are looked at after it.
fn leveldb_dirs(dir: &Path) -> Vec<PathBuf> {
    let indexed = dir.join("IndexedDB");
    let mut out = vec![indexed.join("file__0.indexeddb.leveldb")];
    if let Ok(entries) = std::fs::read_dir(&indexed) {
        let mut more: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "leveldb") && !out.contains(p))
            .collect();
        more.sort();
        out.extend(more);
    }
    if let Ok(entries) = std::fs::read_dir(dir.join("WebStorage")) {
        let mut buckets: Vec<PathBuf> = entries.flatten().map(|e| e.path().join("IndexedDB").join("indexeddb.leveldb")).collect();
        buckets.sort();
        out.extend(buckets);
    }
    out.retain(|p| p.join("CURRENT").is_file());
    out
}

/// The key that opens this profile's sealed fields, when it has any. Each
/// name Termius may use is tried until one opens a field (secret.rs).
fn local_key(install: &Install, tables: &HashMap<String, Vec<idb::Record>>) -> Result<Option<secret::LocalKey>, String> {
    let Some(sample) = first_sealed(tables) else {
        return Ok(None);
    };
    #[cfg(debug_assertions)]
    if let Some(lab) = lab_home() {
        let text = zeroize::Zeroizing::new(std::fs::read(lab.join("termius-local-key")).map_err(|_| KEY_MISSING.to_string())?);
        let key = secret::key_from_secret(&text).ok_or(KEY_MISSING)?;
        return match secret::open(&key, &sample) {
            Some(_) => Ok(Some(key)),
            None => Err(WRONG_KEY.into()),
        };
    }
    match secret::find_key(install.services, &sample)? {
        secret::Lookup::Found(key) => Ok(Some(key)),
        secret::Lookup::Missing => Err(KEY_MISSING.into()),
        secret::Lookup::WrongKey => Err(WRONG_KEY.into()),
    }
}

/// One sealed field of the profile, to try keys on.
fn first_sealed(tables: &HashMap<String, Vec<idb::Record>>) -> Option<Vec<u8>> {
    fn find(v: &Value) -> Option<Vec<u8>> {
        match v {
            Value::String(s) => secret::sealed(s),
            Value::Object(m) => m.values().find_map(find),
            Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    TABLES.iter().filter_map(|t| tables.get(*t)).flatten().find_map(|r| find(&r.value))
}

/// Termius's rows as hosts, their sealed fields opened with `key`.
fn build(databases: idb::Databases, key: Option<&[u8; 32]>) -> Result<TermiusHosts, String> {
    let mut tables: HashMap<String, Table> = HashMap::new();
    for (name, records) in databases.tables {
        let rows = records
            .into_iter()
            .filter_map(|record| {
                let mut value = record.value;
                open_fields(&mut value, key);
                let Value::Object(mut row) = value else { return None };
                adopt_record_key(&mut row, &record.key);
                Some(row)
            })
            .collect();
        tables.insert(name, Table::new(rows));
    }
    let empty = Table::new(Vec::new());
    let table = |name: &str| tables.get(name).unwrap_or(&empty);
    let (groups, configs, identities, keys, proxies) =
        (table("groups"), table("ssh_configs"), table("ssh_identities"), table("keys"), table("proxies"));

    // Newer Termius links settings to their identity in a table of its own.
    let mut identity_of: HashMap<*const Row, &Value> = HashMap::new();
    for link in &table("ssh_config_identities").rows {
        if let (Some(config), Some(identity)) = (configs.get(link.get("ssh_config")), link.get("identity")) {
            identity_of.insert(std::ptr::from_ref(config), identity);
        }
    }
    let identity_for = |config: &Row| -> Option<&Row> {
        identities
            .get(config.get("identity"))
            .or_else(|| identities.get(identity_of.get(&std::ptr::from_ref(config)).copied()))
    };

    let mut hosts = Vec::new();
    let mut skipped = 0;
    let mut sealed_otherwise = 0;
    for host in &table("hosts").rows {
        let address = text(host.get("address"));
        // Sealed some way this doesn't know: never taken for an address.
        if secret::looks_sealed_otherwise(&address) {
            sealed_otherwise += 1;
            skipped += 1;
            continue;
        }
        let Some(hostname) = clean_host(&address) else {
            skipped += 1;
            continue;
        };
        let chain = group_chain(groups, host);
        let own = configs.get(host.get("ssh_config"));
        // The host's settings, then its groups', nearest first.
        let settings: Vec<&Row> = own.into_iter().chain(chain.iter().filter_map(|g| configs.get(g.get("ssh_config")))).collect();
        let mut logins: Vec<&Row> = Vec::new();
        if let Some(identity) = own.and_then(&identity_for).or_else(|| identities.get(host.get("identity"))) {
            logins.push(identity);
        }
        logins.extend(chain.iter().filter_map(|g| configs.get(g.get("ssh_config"))).filter_map(&identity_for));

        let user = logins.iter().map(|l| text(l.get("username"))).find(|u| !u.is_empty()).and_then(|u| clean_line(&u)).unwrap_or_default();
        // A password as it was typed: spaces at its ends are part of it.
        let password = logins
            .iter()
            .filter_map(|l| l.get("password").and_then(Value::as_str))
            .find(|p| !p.is_empty())
            .and_then(clean_line);
        let key = logins.iter().find_map(|l| keys.get(l.get("ssh_key"))).and_then(key_from_row);
        let port = settings.iter().find_map(|c| port_of(c.get("port"))).unwrap_or(22);
        let (proxy, proxy_left_out) = settings
            .iter()
            .find_map(|c| proxies.get(c.get("proxycommand")))
            .map(|p| proxy_from(&text(p.get("type")), &text(p.get("hostname")), port_of(p.get("port"))))
            .unwrap_or((None, None));
        let label = text(host.get("label"));
        let folder: Vec<String> =
            chain.iter().rev().map(|g| text(g.get("label"))).filter_map(|l| clean_line(&l)).filter(|l| !l.is_empty()).collect();
        hosts.push(ImportedHost {
            host_alias: if label.is_empty() || clean_line(&label).is_none() { hostname.clone() } else { label },
            hostname,
            port,
            user,
            password,
            folder: (!folder.is_empty()).then_some(folder),
            key,
            proxy,
            proxy_left_out,
            ..Default::default()
        });
    }
    if hosts.is_empty() && sealed_otherwise > 0 {
        return Err(UNKNOWN_FORMAT.into());
    }
    let order = |h: &ImportedHost| {
        (h.folder.as_deref().unwrap_or_default().join("\u{1f}").to_lowercase(), h.host_alias.to_lowercase())
    };
    hosts.sort_by_cached_key(order);
    Ok(TermiusHosts { hosts, skipped, damaged: databases.damaged })
}

/// The rows of one of Termius's tables, found by `id` (the server's) or
/// `local_id` (this device's).
struct Table {
    rows: Vec<Row>,
    index: HashMap<String, usize>,
}

impl Table {
    /// Two rows for one id (generations LevelDB still holds under different
    /// keys) keep the newest, by `updated_at`.
    fn new(all: Vec<Row>) -> Table {
        let mut rows: Vec<Row> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for row in all {
            let ident = row
                .get("id")
                .and_then(id_text)
                .map(|i| format!("id:{i}"))
                .or_else(|| row.get("local_id").and_then(id_text).map(|i| format!("lid:{i}")));
            if let Some(ident) = ident {
                if let Some(&at) = seen.get(&ident) {
                    if text(row.get("updated_at")) >= text(rows[at].get("updated_at")) {
                        rows[at] = row;
                    }
                    continue;
                }
                seen.insert(ident, rows.len());
            }
            rows.push(row);
        }
        let mut index = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            if let Some(id) = row.get("id").and_then(id_text) {
                index.entry(format!("id:{id}")).or_insert(i);
            }
            if let Some(id) = row.get("local_id").and_then(id_text) {
                index.entry(format!("lid:{id}")).or_insert(i);
            }
        }
        Table { rows, index }
    }

    /// The row a reference names: `{id, local_id}`, or a bare id.
    fn get(&self, reference: Option<&Value>) -> Option<&Row> {
        let find = |kind: &str, v: Option<&Value>| -> Option<&Row> {
            let id = id_text(v?)?;
            self.index.get(&format!("{kind}:{id}")).map(|&i| &self.rows[i])
        };
        match reference? {
            Value::Object(o) => find("id", o.get("id")).or_else(|| find("lid", o.get("local_id"))),
            Value::Null => None,
            other => find("id", Some(other)).or_else(|| find("lid", Some(other))),
        }
    }
}

/// An id as text: a whole number or a string. `undefined` (null here), which
/// every row made while sync was off shares, names nothing.
fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => n.as_i64().map(|i| i.to_string()).or_else(|| n.as_u64().map(|u| u.to_string())),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// A row without a usable `id` loses it, and takes `local_id` from its
/// record key when it has none of its own.
fn adopt_record_key(row: &mut Row, key: &idb::RecordKey) {
    if row.get("id").and_then(id_text).is_none() {
        row.remove("id");
    }
    if row.get("local_id").and_then(id_text).is_none() {
        match key {
            idb::RecordKey::Number(n) if n.fract() == 0.0 && n.abs() < 9e15 => {
                row.insert("local_id".into(), Value::from(*n as i64));
            }
            idb::RecordKey::String(s) if !s.is_empty() => {
                row.insert("local_id".into(), Value::String(s.clone()));
            }
            _ => {
                row.remove("local_id");
            }
        }
    }
}

/// Opens every sealed string in place. One the key doesn't open becomes
/// null: it's left out, never shown sealed.
fn open_fields(value: &mut Value, key: Option<&[u8; 32]>) {
    match value {
        Value::String(s) => {
            if let Some(raw) = secret::sealed(s) {
                *value = match key.and_then(|k| secret::open(k, &raw)) {
                    Some(mut text) => Value::String(std::mem::take(&mut *text)),
                    None => Value::Null,
                };
            }
        }
        Value::Object(map) => map.values_mut().for_each(|v| open_fields(v, key)),
        Value::Array(items) => items.iter_mut().for_each(|v| open_fields(v, key)),
        _ => {}
    }
}

/// A field as trimmed text; a whole number as its digits.
fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.as_i64().map(|i| i.to_string()).unwrap_or_else(|| n.to_string()),
        _ => String::new(),
    }
}

fn port_of(v: Option<&Value>) -> Option<u16> {
    let n = match v? {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    u16::try_from(n).ok().filter(|p| *p > 0)
}

/// The group a host is in, then that group's parent and so on (a loop in the
/// parents stops it).
fn group_chain<'a>(groups: &'a Table, host: &Row) -> Vec<&'a Row> {
    let mut chain: Vec<&Row> = Vec::new();
    let mut next = groups.get(host.get("group"));
    while let Some(group) = next {
        if chain.len() >= 32 || chain.iter().any(|g| std::ptr::eq(*g, group)) {
            break;
        }
        chain.push(group);
        next = groups.get(group.get("parent_group"));
    }
    chain
}

/// A key row as a key to import. A key whose private half Termius doesn't
/// have (one in a Secure Enclave or a TPM) can't come along.
fn key_from_row(row: &Row) -> Option<ImportedKey> {
    let private = row.get("private_key").and_then(Value::as_str)?.trim();
    if private.is_empty() {
        return None;
    }
    let label = text(row.get("label"));
    Some(ImportedKey {
        name: if label.is_empty() || clean_line(&label).is_none() { "Termius key".into() } else { label },
        private_key: format!("{}\n", private.replace("\r\n", "\n")),
        public_key: text(row.get("public_key")),
        passphrase: row.get("passphrase").and_then(Value::as_str).filter(|p| !p.is_empty()).and_then(clean_line),
    })
}

/// An address to connect to: no spaces or control characters, a DNS name's
/// length at most. A whole number is an IPv4 address Termius kept packed
/// (3221226008 is 192.0.2.24): no DNS name is all digits.
pub(super) fn clean_host(raw: &str) -> Option<String> {
    let host = raw.trim();
    if host.is_empty() || host.len() > 253 || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if host.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(packed) = host.parse::<u32>() {
            return Some(std::net::Ipv4Addr::from(packed).to_string());
        }
    }
    Some(host.to_string())
}

/// A value that goes on one line (a name, a login, a password): none with a
/// line break or NUL, which could add a second command where it's typed.
pub(super) fn clean_line(raw: &str) -> Option<String> {
    (!raw.is_empty() && !raw.contains(['\r', '\n', '\0'])).then(|| raw.to_string())
}

/// A group path as folder names: "Clients/Acme" is Acme inside Clients.
pub(super) fn split_folder(raw: &str) -> Option<Vec<String>> {
    let names: Vec<String> = raw
        .split('/')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .filter_map(clean_line)
        .take(16)
        .collect();
    (!names.is_empty()).then_some(names)
}

/// A proxy as Submarine has them (SOCKS5 or HTTP), or the kind that can't
/// come along. Its login, if it had one, doesn't: Submarine's proxies have
/// none.
pub(super) fn proxy_from(kind: &str, host: &str, port: Option<u16>) -> (Option<ImportedProxy>, Option<String>) {
    let Some(host) = clean_host(host) else { return (None, None) };
    let kind = kind.trim().to_ascii_lowercase();
    let ours = if kind.starts_with("socks5") {
        Some("socks5")
    } else if kind == "http" || kind == "https" {
        Some("http")
    } else {
        None
    };
    match (ours, port) {
        (Some(ours), Some(port)) => (Some(ImportedProxy { kind: ours.into(), host, port }), None),
        _ => (None, Some(if kind.is_empty() { "proxy".into() } else { kind })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: [u8; 32] = [42; 32];

    fn seal(text: &str) -> Value {
        // A different nonce per value, as Termius uses.
        static NEXT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Value::String(secret::tests::seal(&KEY, &[n; 24], text.as_bytes()))
    }

    fn record(key: f64, value: Value) -> idb::Record {
        idb::Record { key: idb::RecordKey::Number(key), value }
    }

    fn databases(tables: Vec<(&str, Vec<idb::Record>)>) -> idb::Databases {
        idb::Databases { tables: tables.into_iter().map(|(n, r)| (n.to_string(), r)).collect(), damaged: false }
    }

    const PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";

    fn profile() -> idb::Databases {
        databases(vec![
            (
                "groups",
                vec![
                    record(1.0, json!({"id": 10, "local_id": 1, "label": seal("Clients"), "ssh_config": {"id": 100}})),
                    record(2.0, json!({"id": 11, "local_id": 2, "label": seal("Acme"), "parent_group": {"id": 10}, "ssh_config": {"id": 101}})),
                ],
            ),
            (
                "ssh_configs",
                vec![
                    // Clients: port 2200 and the ops login.
                    record(1.0, json!({"id": 100, "port": 2200, "identity": {"id": 200}})),
                    // Acme: a proxy; its login through the newer link table.
                    record(2.0, json!({"id": 101, "proxycommand": {"id": 400}})),
                    // web's own: nothing set (all from the groups).
                    record(3.0, json!({"id": 102, "port": null})),
                    // solo's own: port and a login with a key.
                    record(4.0, json!({"local_id": 4, "port": "2022", "identity": {"local_id": 7}})),
                ],
            ),
            ("ssh_config_identities", vec![record(1.0, json!({"ssh_config": {"id": 101}, "identity": {"id": 201}}))]),
            (
                "ssh_identities",
                vec![
                    record(1.0, json!({"id": 200, "username": seal("ops"), "password": seal(" sp ace ")})),
                    record(2.0, json!({"id": 201, "username": seal("acme"), "password": seal("")})),
                    record(7.0, json!({"id": null, "username": seal("root"), "ssh_key": {"id": 300}})),
                ],
            ),
            (
                "keys",
                vec![record(1.0, json!({"id": 300, "label": seal("deploy"), "private_key": seal(PRIVATE), "passphrase": seal("pp")}))],
            ),
            ("proxies", vec![record(1.0, json!({"id": 400, "type": seal("SOCKS5"), "hostname": seal("10.9.9.9"), "port": 1080}))]),
            (
                "hosts",
                vec![
                    record(1.0, json!({"id": 500, "label": seal("web"), "address": seal("web.acme.test"), "group": {"id": 11}, "ssh_config": {"id": 102}, "updated_at": "2026-01-01"})),
                    // An older generation of the same host: the newer one wins.
                    record(9.0, json!({"id": 500, "label": seal("web (old)"), "address": seal("old.acme.test"), "updated_at": "2025-01-01"})),
                    record(2.0, json!({"id": null, "label": seal(""), "address": seal("3221226008"), "ssh_config": {"local_id": 4}})),
                    // An address the key can't open (another key sealed it).
                    record(3.0, json!({"id": 502, "label": "lost", "address": Value::String(secret::tests::seal(&[1; 32], &[9; 24], b"x.test"))})),
                ],
            ),
        ])
    }

    #[test]
    fn hosts_take_settings_from_their_groups_and_links() {
        let read = build(profile(), Some(&KEY)).unwrap();
        assert_eq!(read.skipped, 1, "the host whose address can't be opened");
        let names: Vec<&str> = read.hosts.iter().map(|h| h.host_alias.as_str()).collect();
        assert_eq!(names, vec!["192.0.2.24", "web"], "outside any folder first, then by folder");

        let web = &read.hosts[1];
        assert_eq!(web.hostname, "web.acme.test", "the newest generation of the row");
        assert_eq!(web.folder.as_deref(), Some(&["Clients".to_string(), "Acme".to_string()][..]));
        assert_eq!(web.port, 2200, "from Clients");
        // Acme (nearer) has a login through the link table: its user wins;
        // its password is empty, so Clients' is used, spaces and all.
        assert_eq!(web.user, "acme");
        assert_eq!(web.password.as_deref(), Some(" sp ace "));
        let proxy = web.proxy.as_ref().expect("Acme's proxy");
        assert_eq!((proxy.kind.as_str(), proxy.host.as_str(), proxy.port), ("socks5", "10.9.9.9", 1080));
        assert!(web.key.is_none());

        let solo = &read.hosts[0];
        assert_eq!(solo.hostname, "192.0.2.24", "a packed IPv4 address");
        assert_eq!((solo.port, solo.user.as_str()), (2022, "root"));
        assert_eq!(solo.folder, None);
        let key = solo.key.as_ref().expect("the key, through a row made with sync off");
        assert_eq!((key.name.as_str(), key.passphrase.as_deref()), ("deploy", Some("pp")));
        assert_eq!(key.private_key, format!("{PRIVATE}\n"));
    }

    #[test]
    fn without_the_key_nothing_sealed_is_shown() {
        let read = build(profile(), Some(&[1; 32])).unwrap();
        // Only the host the other key sealed opens; nothing is shown sealed.
        assert_eq!(read.hosts.len(), 1);
        assert_eq!((read.hosts[0].hostname.as_str(), read.hosts[0].host_alias.as_str()), ("x.test", "lost"));
        assert_eq!(read.skipped, 2);
    }

    #[test]
    fn a_format_this_doesnt_know_is_said_not_guessed() {
        use base64::Engine as _;
        let foreign = base64::engine::general_purpose::STANDARD.encode([&[0x05, 0x01][..], &[7u8; 70]].concat());
        let db = databases(vec![("hosts", vec![record(1.0, json!({"id": 1, "label": "a", "address": foreign}))])]);
        assert_eq!(build(db, None).err().as_deref(), Some(UNKNOWN_FORMAT));
    }

    /// A real Chromium IndexedDB: headless Edge 158 wrote it in three runs
    /// on one profile, laid out as Termius keeps its data, with the text
    /// fields sealed under `FIXTURE_KEY`, plus about 5 MB of rows in a
    /// database the import doesn't read, so that LevelDB moved them into
    /// table files. The first run's rows are in one table; the second run's
    /// deletion and changes in a second; the third run's change in the log.
    /// Packed as (u16 name length, name, u32 size, bytes) per file, gzipped.
    const FIXTURE: &[u8] = include_bytes!("testdata/chromium-indexeddb.bin.gz");
    const FIXTURE_KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";

    fn unpack_fixture() -> PathBuf {
        use std::io::Read as _;
        let mut packed = Vec::new();
        flate2::read::GzDecoder::new(FIXTURE).read_to_end(&mut packed).unwrap();
        let dir = std::env::temp_dir().join(format!("submarine-termius-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = 0;
        while p < packed.len() {
            let n = u16::from_le_bytes([packed[p], packed[p + 1]]) as usize;
            let name = std::str::from_utf8(&packed[p + 2..p + 2 + n]).unwrap().to_string();
            p += 2 + n;
            let size = u32::from_le_bytes(packed[p..p + 4].try_into().unwrap()) as usize;
            p += 4;
            std::fs::write(dir.join(name), &packed[p..p + size]).unwrap();
            p += size;
        }
        dir
    }

    #[test]
    fn reads_termius_data_from_a_real_chromium_indexeddb() {
        let dir = unpack_fixture();
        let databases = idb::read_databases(&dir, TABLES).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert!(!databases.damaged);
        assert!(!databases.tables.contains_key("history_commands"), "only the databases asked for");
        let key = secret::key_from_secret(FIXTURE_KEY.as_bytes()).unwrap();
        let read = build(databases, Some(&key)).unwrap();
        assert_eq!((read.skipped, read.damaged), (0, false));
        let names: Vec<&str> = read.hosts.iter().map(|h| h.host_alias.as_str()).collect();
        // "to delete" was deleted in the second run (its value is in the
        // first table, the deletion in the second); "renamed later" was
        // renamed then.
        assert_eq!(names, vec!["192.0.2.24", "added in run 2", "renamed", "db", "web"]);
        let host = |name: &str| read.hosts.iter().find(|h| h.host_alias == name).unwrap();

        let packed = host("192.0.2.24");
        assert_eq!((packed.port, packed.user.as_str(), packed.folder.as_ref()), (2022, "root", None));
        let key = packed.key.as_ref().expect("the key, through an identity made with sync off");
        assert_eq!(key.name, "deploy key");
        assert!(key.private_key.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        assert!(key.private_key.ends_with("-----END OPENSSH PRIVATE KEY-----\n"));
        assert!(key.public_key.starts_with("ssh-ed25519 "));
        assert_eq!(key.passphrase, None);

        // The third run's change, in the log over the first table's value.
        let db = host("db");
        assert_eq!((db.hostname.as_str(), db.port, db.user.as_str()), ("10.0.0.8", 2200, "ops"));
        assert_eq!(db.password.as_deref(), Some("clients-pw"));
        assert_eq!(db.folder.as_deref(), Some(&["Clients".to_string()][..]));

        let web = host("web");
        assert_eq!((web.hostname.as_str(), web.port, web.user.as_str()), ("web.acme.test", 22, "acme"));
        assert_eq!(web.password.as_deref(), Some("clients-pw"), "Acme's login has no password: Clients' is used");
        assert_eq!(web.folder.as_deref(), Some(&["Clients".to_string(), "Acme".to_string()][..]));
        let proxy = web.proxy.as_ref().unwrap();
        assert_eq!((proxy.kind.as_str(), proxy.host.as_str(), proxy.port), ("socks5", "10.9.9.9", 1080));

        assert_eq!(host("renamed").hostname, "ren.test");
        assert_eq!(host("added in run 2").hostname, "new.test");
    }

    #[test]
    fn proxies_and_folders_and_hosts_are_cleaned() {
        assert_eq!(proxy_from("HTTP", "p.test", Some(3128)).0.unwrap().kind, "http");
        assert_eq!(proxy_from("socks4", "p.test", Some(1080)), (None, Some("socks4".into())));
        assert_eq!(proxy_from("socks5", "p.test", None).1.as_deref(), Some("socks5"), "no port: not guessed");
        assert_eq!(proxy_from("socks5", "", Some(1)), (None, None), "no proxy at all");
        assert_eq!(split_folder(" a / /b"), Some(vec!["a".into(), "b".into()]));
        assert_eq!(split_folder(" / "), None);
        assert_eq!(clean_host(" h.test "), Some("h.test".into()));
        assert_eq!(clean_host("a b"), None);
        assert_eq!(clean_host("99999999999"), Some("99999999999".into()), "too big to be an address: left as it is");
        assert_eq!(clean_line("a\nb"), None);
    }
}

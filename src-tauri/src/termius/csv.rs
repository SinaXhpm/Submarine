//! A host list as CSV: Termius's import template (Groups, Label, Tags,
//! Hostname/IP, Protocol, Port, Username, Password), which the tools people
//! move off Termius with write, with the columns some of them add (a key
//! file or the key itself, its passphrase, a proxy), and the like from other
//! apps. Columns are found by their names, in any order, any case.

use crate::{ImportedHost, ImportedKey};

use super::{clean_host, clean_line, proxy_from, split_folder};

/// The most of a pasted list that is read, and the most rows.
const MAX_TEXT: usize = 16 << 20;
const MAX_ROWS: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Column {
    Name,
    Host,
    Port,
    User,
    Password,
    Group,
    Protocol,
    KeyFile,
    Key,
    KeyName,
    Passphrase,
    ProxyType,
    ProxyHost,
    ProxyPort,
}

/// What a header names, by its letters and digits only ("Hostname/IP" is
/// `hostnameip`, "Key Passphrase" `keypassphrase`).
fn column(header: &str) -> Option<Column> {
    let name: String = header.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    Some(match name.as_str() {
        "label" | "name" | "title" | "alias" | "hostalias" | "displayname" => Column::Name,
        "hostnameip" | "hostname" | "host" | "address" | "ip" | "ipaddress" | "hostip" | "server" => Column::Host,
        "port" => Column::Port,
        "username" | "user" | "login" => Column::User,
        "password" | "pass" => Column::Password,
        "groups" | "group" | "folder" | "path" => Column::Group,
        "protocol" => Column::Protocol,
        "identityfile" | "keyfile" | "privatekeyfile" | "keypath" => Column::KeyFile,
        "key" | "privatekey" | "sshkey" => Column::Key,
        "keylabel" | "keyname" => Column::KeyName,
        "keypassphrase" | "passphrase" => Column::Passphrase,
        "proxytype" => Column::ProxyType,
        "proxyhost" => Column::ProxyHost,
        "proxyport" => Column::ProxyPort,
        _ => return None,
    })
}

/// The hosts in `text`, or `None` when it isn't a CSV with a host column
/// and at least one other column this knows.
pub(crate) fn parse(text: &str) -> Option<Result<Vec<ImportedHost>, String>> {
    let text = text.trim_start_matches('\u{feff}');
    if text.len() > MAX_TEXT {
        return Some(Err("The list is too big to read".into()));
    }
    // Excel's "sep=;" line names the separator; otherwise it's the one the
    // header line has most of (a comma, or a semicolon where the comma is a
    // decimal point, or a tab).
    let (separator, body) = match text.split_once('\n') {
        Some((first, rest)) if first.trim().to_ascii_lowercase().starts_with("sep=") => {
            (first.trim()[4..].chars().next()?, rest)
        }
        _ => {
            let header = text.lines().find(|l| !l.trim().is_empty())?;
            let count = |sep: char| outside_quotes(header).filter(|c| *c == sep).count();
            let (sep, n) = [',', ';', '\t'].into_iter().map(|s| (s, count(s))).max_by_key(|(_, n)| *n)?;
            if n == 0 {
                return None;
            }
            (sep, text)
        }
    };
    let mut rows = records(body, separator).into_iter().filter(|r| r.iter().any(|f| !f.trim().is_empty()));
    let header = rows.next()?;
    let mut columns: Vec<(Column, usize)> = Vec::new();
    for (i, h) in header.iter().enumerate() {
        if let Some(c) = column(h) {
            if !columns.iter().any(|(have, _)| *have == c) {
                columns.push((c, i));
            }
        }
    }
    if !columns.iter().any(|(c, _)| *c == Column::Host) || columns.len() < 2 {
        return None;
    }
    let mut out = Vec::new();
    for fields in rows.take(MAX_ROWS) {
        if let Some(host) = host_from(&Fields { fields: &fields, columns: &columns }) {
            out.push(host);
        }
    }
    if out.is_empty() {
        return Some(Err("The CSV has no SSH or telnet hosts to import: each needs a Hostname/IP.".into()));
    }
    Some(Ok(out))
}

/// One row's fields, by column.
struct Fields<'a> {
    fields: &'a [String],
    columns: &'a [(Column, usize)],
}

impl Fields<'_> {
    /// The column's field, or "" when the list has no such column.
    fn get(&self, c: Column) -> &str {
        self.columns
            .iter()
            .find(|(have, _)| *have == c)
            .and_then(|(_, i)| self.fields.get(*i))
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// One row as a host, or `None` for a row without a usable address or of a
/// kind Submarine doesn't connect to.
fn host_from(row: &Fields) -> Option<ImportedHost> {
    let get = |c: Column| row.get(c);
    let hostname = clean_host(get(Column::Host))?;
    let telnet = match get(Column::Protocol).trim().to_ascii_lowercase().as_str() {
        // Mosh starts over SSH; Submarine connects with SSH alone.
        "" | "ssh" | "sftp" | "mosh" => false,
        "telnet" => true,
        _ => return None,
    };
    let port = get(Column::Port).trim().parse::<u16>().ok().filter(|p| *p > 0).unwrap_or(if telnet { 23 } else { 22 });
    let name = get(Column::Name).trim();
    let name = if name.is_empty() { hostname.clone() } else { name.to_string() };
    let user = clean_line(get(Column::User).trim()).unwrap_or_default();
    let password = clean_line(get(Column::Password));
    let mut key = None;
    let mut identity_file = None;
    if !telnet {
        let key_text = get(Column::Key).trim();
        if key_text.starts_with("-----BEGIN") {
            let key_name = get(Column::KeyName).trim();
            key = Some(ImportedKey {
                name: if key_name.is_empty() { format!("{name} key") } else { key_name.to_string() },
                private_key: format!("{}\n", key_text.replace("\r\n", "\n").trim_end()),
                public_key: String::new(),
                passphrase: clean_line(get(Column::Passphrase)),
            });
        } else {
            identity_file = [get(Column::KeyFile), key_text]
                .into_iter()
                .map(str::trim)
                .find(|p| !p.is_empty() && clean_line(p).is_some())
                .map(str::to_string);
        }
    }
    // A key file's passphrase, when the list has one (termius-export's
    // KeyPassphrase).
    let identity_passphrase = identity_file.as_ref().and_then(|_| clean_line(get(Column::Passphrase)));
    let proxy_port = get(Column::ProxyPort).trim().parse::<u16>().ok();
    let (proxy, proxy_left_out) = proxy_from(get(Column::ProxyType), get(Column::ProxyHost), proxy_port);
    let folder = split_folder(get(Column::Group));
    Some(ImportedHost {
        host_alias: name,
        hostname,
        port,
        user,
        identity_file,
        identity_passphrase,
        protocol: telnet.then(|| "telnet".to_string()),
        password,
        folder,
        key,
        proxy,
        proxy_left_out,
        ..Default::default()
    })
}

/// The characters of a line that aren't inside quotes.
fn outside_quotes(line: &str) -> impl Iterator<Item = char> + '_ {
    let mut quoted = false;
    line.chars().filter(move |c| {
        if *c == '"' {
            quoted = !quoted;
            false
        } else {
            !quoted
        }
    })
}

/// RFC 4180 records: fields in double quotes may hold the separator, line
/// breaks and doubled quotes; a quote may follow spaces at a field's start.
fn records(text: &str, separator: char) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.trim().is_empty() {
            field.clear();
            quoted = true;
        } else if c == separator {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            out.push(std::mem::take(&mut row));
            if out.len() > MAX_ROWS {
                return out;
            }
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(text: &str) -> Vec<ImportedHost> {
        parse(text).expect("a host CSV").expect("hosts")
    }

    #[test]
    fn termius_template_rows() {
        let text = "Groups,Label,Tags,Hostname/IP,Protocol,Port,Username,Password\r\n\
                    Production/Web,web 1,\"prod,web\",10.0.0.5,ssh,2222,deploy,\"p,a\"\"ss\"\r\n\
                    ,,,db.example.com,,,,\r\n\
                    Lab,old switch,,192.168.1.2,telnet,,admin,\r\n\
                    Lab,serial,,ttyUSB0,serial,,,\r\n\
                    Lab,no address,,,ssh,22,root,\r\n";
        let h = hosts(text);
        assert_eq!(h.len(), 3, "the serial line and the row without an address are left out");
        assert_eq!(
            (h[0].host_alias.as_str(), h[0].hostname.as_str(), h[0].port, h[0].user.as_str(), h[0].password.as_deref()),
            ("web 1", "10.0.0.5", 2222, "deploy", Some("p,a\"ss"))
        );
        assert_eq!(h[0].folder.as_deref(), Some(&["Production".to_string(), "Web".to_string()][..]));
        assert_eq!((h[1].host_alias.as_str(), h[1].port, h[1].folder.as_ref()), ("db.example.com", 22, None));
        assert_eq!((h[2].protocol.as_deref(), h[2].port, h[2].user.as_str()), (Some("telnet"), 23, "admin"));
        assert_eq!(h[2].password, None);
    }

    #[test]
    fn export_tool_columns_keys_and_proxies() {
        // termius-export's hosts.csv: the template's columns and more.
        let text = "Groups,Label,Tags,Hostname,Protocol,Port,Username,Password,IdentityFile,KeyLabel,KeyPassphrase,ProxyType,ProxyHost,ProxyPort\n\
                    ,a,,a.example,ssh,22,u,,~/out/keys/deploy,deploy,secret,socks5,10.9.9.9,1080\n\
                    ,b,,b.example,ssh,22,u,,,,,socks4,10.9.9.9,1080\n";
        let h = hosts(text);
        assert_eq!(h[0].identity_file.as_deref(), Some("~/out/keys/deploy"));
        assert_eq!(h[0].identity_passphrase.as_deref(), Some("secret"));
        let proxy = h[0].proxy.as_ref().expect("a SOCKS5 proxy");
        assert_eq!((proxy.kind.as_str(), proxy.host.as_str(), proxy.port), ("socks5", "10.9.9.9", 1080));
        assert!(h[1].proxy.is_none());
        assert_eq!(h[1].proxy_left_out.as_deref(), Some("socks4"));
        // A key in the CSV itself, with a semicolon list (Excel in many languages).
        let text = "sep=;\nname;host;user;private key;passphrase\nk;k.example;root;\"-----BEGIN OPENSSH PRIVATE KEY-----\r\nAAAA\r\n-----END OPENSSH PRIVATE KEY-----\";pw\n";
        let h = hosts(text);
        let key = h[0].key.as_ref().expect("the key");
        assert_eq!(key.private_key, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n");
        assert_eq!((key.name.as_str(), key.passphrase.as_deref()), ("k key", Some("pw")));
        assert_eq!(h[0].identity_file, None);
    }

    #[test]
    fn other_text_is_not_taken_for_a_host_list() {
        assert!(parse("Host web\n  HostName 10.0.0.5\n").is_none());
        assert!(parse("just, some, words\nmore, words, here\n").is_none(), "no host column");
        assert!(parse("hostname\n10.0.0.5\n").is_none(), "one column is no list");
        assert!(parse("Label,Hostname/IP\nx,\n").unwrap().is_err(), "a list with no hosts says so");
    }

    #[test]
    fn values_with_line_breaks_or_spaces_are_cleaned() {
        let text = "Label,Hostname/IP,Username,Password\n\
                    a,bad host,u,\n\
                    b,b.example,\"u\nDELE x\",\"x\ny\"\n";
        let h = hosts(text);
        assert_eq!(h.len(), 1, "a host with a space is left out");
        assert_eq!((h[0].user.as_str(), h[0].password.as_deref()), ("", None), "line breaks are refused");
    }
}

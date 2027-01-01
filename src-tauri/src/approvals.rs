//! What a shared profile's synced data may set off by itself, held until this
//! device's user allows it.
//!
//! In a shared profile, other people edit servers this device connects to. A
//! few fields make the app act without a click: commands typed into the first
//! terminal on connect (`run_on_connect`, and with `run_on_connect_every` into
//! every new terminal too), connecting when the profile is
//! unlocked (`autostart`), port forwards started on connect (`tunnels`), and
//! the monitor's custom commands, run on every poll. A change to one of those
//! that comes in through sync in a shared profile is held here until the user
//! allows it, or changes that value themselves.
//!
//! The same goes for where a server connects to (`host`, `port`, `protocol`,
//! its proxy, jump host and RD Gateway): what was allowed for one address isn't allowed
//! for another, so a move holds the move itself and all of the above again. A
//! held move doesn't stop the server from connecting: opening it asks first
//! (`hold_moved`).
//!
//! Held items are device-local: the table isn't synced, and nobody else's
//! "allow" counts here. Personal profiles sync only between the user's own
//! devices and never get such an entry, and neither does anything that was already
//! there when this was added: it keeps working as before. A profile file
//! imported from elsewhere is the one exception: at its first unlock all of it
//! is held (`hold_foreign`).
//!
//! An entry is (server uuid, item), the item being one of
//!   `run_on_connect`, `autostart`, `tunnel:<type>|<local>|<remote>`,
//!   `metric:<command>`, `moved:<where it went, in words>`.
//!
//! Deletions are held the same way when one sync would take out much of a
//! shared profile at once, or an SSH key (see `hold_deletions`), and so is a
//! record that empties a saved key or password (see `hold_wipe`). What nothing
//! shows a device to have done is held in a personal profile too: a deletion
//! without a proof, and a record that may be another row's.
//!
//! SFTP scripts (#45) are held whole, in a table of their own
//! (`held_scripts`, by the script's uuid): a script can write files on this
//! device, so one that syncs in new, with new text, or newly set to keep going
//! after an error doesn't run until this device's user has read it
//! (`allow_script`). Kept apart from the servers' entries so a script record
//! can't let go of, or hold, anything of a server's.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension};

use crate::tunnel::TunnelSpec;

pub const RUN_ON_CONNECT: &str = "run_on_connect";
pub const AUTOSTART: &str = "autostart";
/// What a held move's item starts with.
pub const MOVED: &str = "moved:";

/// The same guard the sync stamp triggers use: true unless the merge engine is
/// applying remote records.
const NOT_MERGING: &str = "COALESCE((SELECT val FROM sync_flags WHERE key='merge'),0)=0";

/// A forward is the same forward when its type, local side and target match
/// (as `TunnelSpec`'s equality has it); its name and stopped flag don't count.
pub fn tunnel_item(spec: &TunnelSpec) -> String {
    format!("tunnel:{}|{}|{}", spec.kind, spec.local, spec.remote)
}

pub fn metric_item(command: &str) -> String {
    format!("metric:{command}")
}

// The SQL spellings of the two item sets, for the triggers. They must match
// `tunnel_item` / `metric_item` exactly.
const NEW_TUNNEL_ITEMS: &str = "SELECT 'tunnel:' || json_extract(value, '$.type') || '|' || json_extract(value, '$.local') || '|' || COALESCE(json_extract(value, '$.remote'), '') \
     FROM json_each(CASE WHEN json_valid(NEW.tunnels) THEN NEW.tunnels ELSE '[]' END)";
const NEW_METRIC_ITEMS: &str = "SELECT 'metric:' || json_extract(value, '$.command') \
     FROM json_each(CASE WHEN json_valid(NEW.custom_metrics) THEN NEW.custom_metrics ELSE '[]' END)";

/// The table, and the triggers that keep it honest without every command
/// having to: a value the user changes on this device is theirs, so its held
/// entry goes; an entry whose forward or command no longer exists goes; a
/// deleted server takes its entries along. None of them fire for the merge
/// engine's own writes except the deletes, which are cleanup either way.
pub fn create_schema(conn: &Connection) -> Result<(), String> {
    // `target` reads it: without it no move would be seen.
    let lost_links = crate::LOST_LINKS;
    let ddl = format!(
        "{lost_links};
         CREATE TABLE IF NOT EXISTS held_approvals (uuid TEXT NOT NULL, item TEXT NOT NULL, since INTEGER NOT NULL, PRIMARY KEY (uuid, item));
         CREATE TABLE IF NOT EXISTS held_deletions (uuid TEXT PRIMARY KEY, entity_type TEXT NOT NULL, updated_at TEXT NOT NULL, since INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS held_wipes (uuid TEXT PRIMARY KEY, entity_type TEXT NOT NULL, updated_at TEXT NOT NULL, blob TEXT NOT NULL, since INTEGER NOT NULL);
         DROP TRIGGER IF EXISTS servers_held_au;
         DROP TRIGGER IF EXISTS servers_held_ad;
         DROP TRIGGER IF EXISTS monitor_configs_held_au;
         DROP TRIGGER IF EXISTS monitor_configs_held_ad;
         CREATE TRIGGER servers_held_au AFTER UPDATE ON servers FOR EACH ROW WHEN NEW.uuid IS NOT NULL AND {NOT_MERGING}
         BEGIN
           DELETE FROM held_approvals WHERE uuid = NEW.uuid AND item = '{RUN_ON_CONNECT}'
             AND (NEW.run_on_connect IS NOT OLD.run_on_connect OR TRIM(COALESCE(NEW.run_on_connect, '')) = '');
           DELETE FROM held_approvals WHERE uuid = NEW.uuid AND item = '{AUTOSTART}'
             AND (NEW.autostart IS NOT OLD.autostart OR COALESCE(NEW.autostart, 0) = 0);
           DELETE FROM held_approvals WHERE uuid = NEW.uuid AND item LIKE 'tunnel:%'
             AND item NOT IN ({NEW_TUNNEL_ITEMS});
           DELETE FROM held_approvals WHERE uuid = NEW.uuid AND item LIKE '{MOVED}%'
             AND (NEW.host IS NOT OLD.host OR NEW.port IS NOT OLD.port OR NEW.protocol IS NOT OLD.protocol
                  OR NEW.proxy_type IS NOT OLD.proxy_type OR NEW.proxy_host IS NOT OLD.proxy_host OR NEW.proxy_port IS NOT OLD.proxy_port
                  OR NEW.jump_host_id IS NOT OLD.jump_host_id OR NEW.rdp_gateway IS NOT OLD.rdp_gateway);
         END;
         CREATE TRIGGER servers_held_ad AFTER DELETE ON servers FOR EACH ROW WHEN OLD.uuid IS NOT NULL
         BEGIN DELETE FROM held_approvals WHERE uuid = OLD.uuid; END;
         CREATE TRIGGER monitor_configs_held_au AFTER UPDATE ON monitor_configs FOR EACH ROW WHEN {NOT_MERGING}
         BEGIN
           DELETE FROM held_approvals WHERE uuid = (SELECT uuid FROM servers WHERE id = NEW.node_id) AND item LIKE 'metric:%'
             AND item NOT IN ({NEW_METRIC_ITEMS});
         END;
         CREATE TRIGGER monitor_configs_held_ad AFTER DELETE ON monitor_configs FOR EACH ROW
         BEGIN DELETE FROM held_approvals WHERE uuid = (SELECT uuid FROM servers WHERE id = OLD.node_id) AND item LIKE 'metric:%'; END;
         CREATE TABLE IF NOT EXISTS held_scripts (uuid TEXT PRIMARY KEY, since INTEGER NOT NULL);
         DROP TRIGGER IF EXISTS scripts_held_au;
         DROP TRIGGER IF EXISTS scripts_held_ad;"
    );
    conn.execute_batch(&ddl).map_err(|e| format!("[SYNC] HELD_APPROVALS: {e}"))?;
    // The row a question is about, as it was then (`Question`). A vault from
    // before there were such questions has the table without it.
    if conn.prepare("SELECT was FROM held_wipes").is_err() {
        conn.execute_batch("ALTER TABLE held_wipes ADD COLUMN was TEXT").map_err(|e| format!("[SYNC] HELD_WIPES: {e}"))?;
    }
    // A vault has its scripts table by now (the migration runs first); a
    // database from before it has no scripts to watch.
    let has_scripts = conn
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'scripts'", [], |_| Ok(()))
        .is_ok();
    if !has_scripts {
        return Ok(());
    }
    let scripts_ddl = format!(
        "CREATE TRIGGER scripts_held_au AFTER UPDATE ON scripts FOR EACH ROW WHEN NEW.body IS NOT OLD.body AND {NOT_MERGING}
         BEGIN DELETE FROM held_scripts WHERE uuid = NEW.uuid; END;
         CREATE TRIGGER scripts_held_ad AFTER DELETE ON scripts FOR EACH ROW WHEN OLD.uuid IS NOT NULL
         BEGIN DELETE FROM held_scripts WHERE uuid = OLD.uuid; END;"
    );
    conn.execute_batch(&scripts_ddl).map_err(|e| format!("[SYNC] HELD_APPROVALS: {e}"))
}

/// The table is there (it's made when a vault opens; bare test databases
/// don't have it).
pub fn ready(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'held_approvals'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// A profile is shared once it has a share id (owner or member).
pub fn profile_is_shared(conn: &Connection) -> bool {
    conn.query_row("SELECT 1 FROM sync_meta WHERE key = 'share_id'", [], |_| Ok(()))
        .is_ok()
}

/// This device's user can only view this shared profile: nothing they do here
/// goes up. A role that's missing counts as that, as it does for the push
/// (`sync_round`).
pub fn is_viewer(conn: &Connection) -> bool {
    profile_is_shared(conn)
        && conn
            .query_row("SELECT value FROM sync_meta WHERE key = 'share_role'", [], |r| r.get::<_, String>(0))
            .map_or(true, |role| role == "user")
}

/// The tables whose records can carry something that runs by itself.
pub fn watches(table: &str) -> bool {
    table == "servers" || table == "monitor_configs" || table == "scripts"
}

/// What a row would set off by itself, read just before and just after the
/// merge engine applies a record to it. `running` is the forwards in `tunnels`
/// that aren't stopped. A script doesn't run by itself, but what it does when
/// run is all in its text and its keep-going switch.
pub enum Snapshot {
    Server { run_on_connect: String, every: bool, autostart: bool, tunnels: BTreeSet<String>, running: BTreeSet<String>, target: Option<Target> },
    Monitor { server_uuid: Option<String>, metrics: BTreeSet<String> },
    Script { body: String, keep_going: bool },
}

/// Where a server's connections go: what a move changes. `jump` is the jump
/// host's uuid, `proxy` is empty with no proxy, `gateway` an RDP server's RD
/// Gateway (#475), empty with none: the gateway gets the login.
#[derive(PartialEq)]
pub struct Target {
    protocol: String,
    host: String,
    port: i64,
    proxy: String,
    jump: Option<String>,
    gateway: String,
}

impl Target {
    /// In words, as the review shows it.
    fn words(&self, conn: &Connection) -> String {
        // A serial port (#451) is its name alone: it has no network port.
        let mut out = if self.protocol == "serial" { self.host.clone() } else { format!("{}:{}", self.host, self.port) };
        if self.protocol != "ssh" {
            out += &format!(" ({})", self.protocol.to_uppercase());
        }
        if let Some(jump) = &self.jump {
            out += &format!(" through {}", jump_host(conn, jump).as_deref().unwrap_or("a jump host"));
        }
        if !self.proxy.is_empty() {
            out += &format!(" through the proxy {}", self.proxy);
        }
        if !self.gateway.is_empty() {
            out += &format!(" through the RD Gateway {}", self.gateway);
        }
        out
    }
}

/// A jump host in words, with its address: any other server can be given its
/// name. `None`: it isn't here.
fn jump_host(conn: &Connection, uuid: &str) -> Option<String> {
    let sql = format!("SELECT COALESCE(NULLIF(h.name, ''), h.host, ''), {} FROM servers h WHERE h.uuid = ?1", crate::HOST_PORT);
    conn.query_row(&sql, [uuid], |r| Ok(with_detail(&r.get::<_, String>(0)?, Some(&r.get::<_, String>(1)?)))).ok()
}

/// A jump host that isn't here any more is still the one the server goes
/// through (`LOST_LINKS`): its deletion moves nothing by itself, and the server
/// isn't connected to without it (`refuse_lost_jump_host`). One that someone
/// set to go directly says so in its record, and that is a move.
fn target(conn: &Connection, uuid: &str) -> Option<Target> {
    conn.query_row(
        "SELECT COALESCE(s.protocol, 'ssh'), COALESCE(s.host, ''), COALESCE(s.port, 0), COALESCE(s.proxy_type, 'none'), COALESCE(s.proxy_host, ''), COALESCE(s.proxy_port, 0),
                COALESCE(j.uuid, (SELECT l.ref_uuid FROM lost_links l WHERE l.tab = 'servers' AND l.col = 'jump_host_id' AND l.uuid = s.uuid)), COALESCE(s.rdp_gateway, '')
           FROM servers s LEFT JOIN servers j ON j.id = s.jump_host_id WHERE s.uuid = ?1",
        [uuid],
        |r| {
            let (kind, host, port): (String, String, i64) = (r.get(3)?, r.get(4)?, r.get(5)?);
            Ok(Target {
                protocol: r.get(0)?,
                host: r.get(1)?,
                port: r.get(2)?,
                proxy: if kind.is_empty() || kind == "none" { String::new() } else { format!("{kind} {host}:{port}") },
                jump: r.get(6)?,
                gateway: r.get(7)?,
            })
        },
    )
    .ok()
}

/// Where a server goes now, in words: what the review of a move shows.
pub fn target_words(conn: &Connection, uuid: &str) -> Option<String> {
    target(conn, uuid).map(|t| t.words(conn))
}

/// No connection follows a move this device's user hasn't allowed, whoever
/// asks for it: a tab that was open already and connects again, a connection
/// beside a tab's, the monitor. The server's own move counts, and one of the
/// jump host it goes through. Opening the server from the list asks about it
/// first (openServer in DesktopApp.tsx), and allowing it there lets it go.
pub fn refuse_held_move(conn: &Connection, server_id: i64) -> Result<(), String> {
    let mut id = server_id;
    let mut seen = HashSet::new();
    while seen.insert(id) {
        let Some(uuid) = server_uuid(conn, id) else { break };
        if let Some(was) = held_for(conn, &uuid).iter().find_map(|i| i.strip_prefix(MOVED)) {
            let name: String = conn
                .query_row("SELECT COALESCE(name, host, '') FROM servers WHERE id = ?1", [id], |r| r.get(0))
                .unwrap_or_default();
            let to = target_words(conn, &uuid).unwrap_or_default();
            return Err(format!(
                "{name} was changed to connect to {to}. It connected to {was}, and this device hasn't allowed the change. Allow it on the Servers page first."
            ));
        }
        match conn.query_row("SELECT jump_host_id FROM servers WHERE id = ?1", [id], |r| r.get::<_, Option<i64>>(0)) {
            Ok(Some(jump)) => id = jump,
            _ => break,
        }
    }
    Ok(())
}

fn tunnel_items_of(json: &str) -> BTreeSet<String> {
    serde_json::from_str::<Vec<TunnelSpec>>(json)
        .map(|specs| specs.iter().map(tunnel_item).collect())
        .unwrap_or_default()
}

fn running_tunnels_of(json: &str) -> BTreeSet<String> {
    serde_json::from_str::<Vec<TunnelSpec>>(json)
        .map(|specs| specs.iter().filter(|s| !s.stopped).map(tunnel_item).collect())
        .unwrap_or_default()
}

/// Read leniently: a list the monitor can't parse runs nothing anyway, but
/// any command in it is still something to hold.
fn metric_items_of(json: &str) -> BTreeSet<String> {
    serde_json::from_str::<Vec<serde_json::Value>>(json)
        .map(|list| {
            list.iter()
                .filter_map(|m| m.get("command").and_then(|c| c.as_str()))
                .filter(|c| !c.trim().is_empty())
                .map(metric_item)
                .collect()
        })
        .unwrap_or_default()
}

/// The server's on-connect commands also go into every new terminal (#256).
/// Read on its own, so a table without the column still gives the rest of
/// the snapshot.
fn every_terminal(conn: &Connection, uuid: &str) -> bool {
    conn.query_row(
        "SELECT COALESCE(run_on_connect_every, 0) FROM servers WHERE uuid = ?1",
        [uuid],
        |r| r.get::<_, i64>(0),
    )
    .is_ok_and(|n| n != 0)
}

pub fn snapshot(conn: &Connection, table: &str, uuid: &str) -> Option<Snapshot> {
    match table {
        "servers" => conn
            .query_row(
                "SELECT COALESCE(run_on_connect, ''), COALESCE(autostart, 0), COALESCE(tunnels, '[]') FROM servers WHERE uuid = ?1",
                [uuid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()
            .ok()
            .flatten()
            .map(|(roc, auto, tunnels)| Snapshot::Server {
                run_on_connect: roc,
                every: every_terminal(conn, uuid),
                autostart: auto != 0,
                running: running_tunnels_of(&tunnels),
                tunnels: tunnel_items_of(&tunnels),
                target: target(conn, uuid),
            }),
        "monitor_configs" => conn
            .query_row(
                "SELECT s.uuid, COALESCE(mc.custom_metrics, '[]') FROM monitor_configs mc
                   LEFT JOIN servers s ON s.id = mc.node_id
                  WHERE mc.uuid = ?1",
                [uuid],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
            .map(|(server_uuid, customs)| Snapshot::Monitor { server_uuid, metrics: metric_items_of(&customs) }),
        "scripts" => conn
            .query_row(
                "SELECT CAST(COALESCE(body, '') AS TEXT), COALESCE(keep_going, 0) <> 0 FROM scripts WHERE uuid = ?1",
                [uuid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
            .map(|(body, keep_going)| Snapshot::Script { body, keep_going: keep_going != 0 }),
        _ => None,
    }
}

fn hold(conn: &Connection, uuid: &str, item: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO held_approvals (uuid, item, since) VALUES (?1, ?2, strftime('%s','now'))",
        params![uuid, item],
    )
    .map(|_| ())
    .map_err(|e| format!("[SYNC] HOLD: {e}"))
}

fn release(conn: &Connection, uuid: &str, item: &str) -> Result<(), String> {
    conn.execute("DELETE FROM held_approvals WHERE uuid = ?1 AND item = ?2", params![uuid, item])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] RELEASE: {e}"))
}

/// Drop held entries under `prefix` that aren't in `keep`.
fn release_missing(conn: &Connection, uuid: &str, prefix: &str, keep: &BTreeSet<String>) -> Result<(), String> {
    let held = held_for(conn, uuid);
    for item in held.iter().filter(|i| i.starts_with(prefix) && !keep.contains(*i)) {
        release(conn, uuid, item)?;
    }
    Ok(())
}

/// Everything one server would set off by itself: a moved server's, whose
/// allowed items were allowed for another address, and a foreign profile's.
fn hold_everything(conn: &Connection, uuid: &str) -> Result<(), String> {
    if let Some(Snapshot::Server { run_on_connect, autostart, tunnels, .. }) = snapshot(conn, "servers", uuid) {
        if !run_on_connect.trim().is_empty() {
            hold(conn, uuid, RUN_ON_CONNECT)?;
        }
        if autostart {
            hold(conn, uuid, AUTOSTART)?;
        }
        for item in &tunnels {
            hold(conn, uuid, item)?;
        }
    }
    // One row by this app's schema, but a foreign file brings its own.
    let customs: Vec<Option<String>> = conn
        .prepare("SELECT mc.custom_metrics FROM monitor_configs mc JOIN servers s ON s.id = mc.node_id WHERE s.uuid = ?1")
        .and_then(|mut stmt| stmt.query_map([uuid], |r| r.get(0))?.collect())
        .map_err(|e| format!("[SYNC] HOLD: {e}"))?;
    for item in customs.iter().flatten().flat_map(|json| metric_items_of(json)) {
        hold(conn, uuid, &item)?;
    }
    Ok(())
}

/// A server that synced in with another address. The entry says where it went
/// when last allowed: a second move keeps it, and a move back there lets it go.
/// By way of a jump host that isn't here it can't be told whether it is back
/// there, so the user is asked.
fn hold_moved(conn: &Connection, uuid: &str, was: &Target, now: &Target) -> Result<(), String> {
    let entry = held_for(conn, uuid).into_iter().find(|i| i.starts_with(MOVED));
    let known = now.jump.as_ref().is_none_or(|jump| jump_host(conn, jump).is_some());
    if known && entry.as_deref().and_then(|i| i.strip_prefix(MOVED)) == Some(now.words(conn).as_str()) {
        return release(conn, uuid, &entry.unwrap_or_default());
    }
    if entry.is_none() {
        hold(conn, uuid, &format!("{MOVED}{}", was.words(conn)))?;
    }
    hold_everything(conn, uuid)
}

/// A jump host that was deleted here comes back with another address than the
/// one it had: to the servers behind it that's a move, so it is held as one.
pub fn hold_returned(conn: &Connection, uuid: &str, was: &str) -> Result<(), String> {
    hold(conn, uuid, &format!("{MOVED}{was}"))
}

/// After the merge engine applied a record (`before` is the row as it was, or
/// None for a new row): hold whatever the record newly turned on, and drop
/// held entries for what it turned off or removed. A record that changed
/// nothing on these fields leaves everything as it was.
pub fn hold_changes(conn: &Connection, table: &str, uuid: &str, before: Option<&Snapshot>) -> Result<(), String> {
    match (table, snapshot(conn, table, uuid)) {
        ("servers", Some(Snapshot::Server { run_on_connect, every, autostart, tunnels, running, target })) => {
            let (b_roc, b_every, b_auto, b_tunnels, b_running, b_target) = match before {
                Some(Snapshot::Server { run_on_connect, every, autostart, tunnels, running, target }) => {
                    (Some(run_on_connect.as_str()), *every, *autostart, Some(tunnels), Some(running), target.as_ref())
                }
                _ => (None, false, false, None, None, None),
            };
            // The same commands sent into every new terminal, not only the
            // first, run more than what was allowed: held as a change too.
            if run_on_connect.trim().is_empty() {
                release(conn, uuid, RUN_ON_CONNECT)?;
            } else if b_roc != Some(run_on_connect.as_str()) || (every && !b_every) {
                hold(conn, uuid, RUN_ON_CONNECT)?;
            }
            if !autostart {
                release(conn, uuid, AUTOSTART)?;
            } else if !b_auto {
                hold(conn, uuid, AUTOSTART)?;
            }
            // A forward the user stopped and a record turns back on runs again
            // at the next connect: as new as one that wasn't there.
            let turned_on = |t: &String| running.contains(t) && b_running.is_some_and(|b| !b.contains(t));
            for item in tunnels.iter().filter(|t| b_tunnels.map_or(true, |b| !b.contains(*t)) || turned_on(t)) {
                hold(conn, uuid, item)?;
            }
            release_missing(conn, uuid, "tunnel:", &tunnels)?;
            match (b_target, &target) {
                (Some(was), Some(now)) if was != now => hold_moved(conn, uuid, was, now),
                _ => Ok(()),
            }
        }
        ("monitor_configs", Some(Snapshot::Monitor { server_uuid: Some(server_uuid), metrics })) => {
            // Only what was allowed for this same server: a record that moves
            // the row to another one brings all of its commands there anew.
            let b_metrics = match before {
                Some(Snapshot::Monitor { server_uuid: Some(was), metrics }) if *was == server_uuid => Some(metrics),
                _ => None,
            };
            for item in metrics.iter().filter(|m| b_metrics.map_or(true, |b| !b.contains(*m))) {
                hold(conn, &server_uuid, item)?;
            }
            release_missing(conn, &server_uuid, "metric:", &metrics)
        }
        // New text is held as a whole, and so is the same text turned to
        // keep going after an error, which runs more of it than was read.
        ("scripts", Some(Snapshot::Script { body, keep_going })) => {
            let (b_body, b_keep) = match before {
                Some(Snapshot::Script { body, keep_going }) => (Some(body.as_str()), *keep_going),
                _ => (None, false),
            };
            if body.trim().is_empty() {
                release_script(conn, uuid)
            } else if b_body != Some(body.as_str()) || (keep_going && !b_keep) {
                hold_script(conn, uuid)
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

fn hold_script(conn: &Connection, uuid: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO held_scripts (uuid, since) VALUES (?1, strftime('%s','now'))",
        [uuid],
    )
    .map(|_| ())
    .map_err(|e| format!("[SYNC] HOLD_SCRIPT: {e}"))
}

fn release_script(conn: &Connection, uuid: &str) -> Result<(), String> {
    conn.execute("DELETE FROM held_scripts WHERE uuid = ?1", [uuid])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] RELEASE_SCRIPT: {e}"))
}

/// The uuids of the scripts held for review.
pub fn held_scripts(conn: &Connection) -> HashSet<String> {
    let Ok(mut stmt) = conn.prepare("SELECT uuid FROM held_scripts") else {
        return HashSet::new();
    };
    stmt.query_map([], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

/// This device's user read a held script and lets it run. Only the text they
/// read: when the script changed meanwhile (a sync landed), nothing is let go
/// and the caller shows it again. Returns whether it was held.
pub fn allow_script(conn: &Connection, uuid: &str, read_body: &str, read_keep_going: bool) -> Result<bool, String> {
    let now = match snapshot(conn, "scripts", uuid) {
        Some(Snapshot::Script { body, keep_going }) => (body, keep_going),
        _ => return Err("[SCRIPT] NOT_FOUND: this script is gone.".into()),
    };
    if now.0 != read_body || now.1 != read_keep_going {
        return Err("[SCRIPT] CHANGED: this script changed while you were reading it. Read it again.".into());
    }
    conn.execute("DELETE FROM held_scripts WHERE uuid = ?1", [uuid])
        .map(|n| n > 0)
        .map_err(|e| format!("[SYNC] ALLOW_SCRIPT: {e}"))
}

/// The held items of one server.
pub fn held_for(conn: &Connection, uuid: &str) -> BTreeSet<String> {
    let Ok(mut stmt) = conn.prepare("SELECT item FROM held_approvals WHERE uuid = ?1") else {
        return BTreeSet::new();
    };
    stmt.query_map([uuid], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
}

/// Every server's held items, by server uuid.
pub fn held_by_server(conn: &Connection) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(mut stmt) = conn.prepare("SELECT uuid, item FROM held_approvals ORDER BY uuid, item") else {
        return out;
    };
    if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        for (uuid, item) in rows.flatten() {
            out.entry(uuid).or_default().push(item);
        }
    }
    out
}

/// What the user had in front of them when they allowed an item whose entry
/// doesn't say it all: the commands themselves, and where a moved server goes.
/// The other entries carry their forward or command, and autostart has none.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct Shown {
    pub run_on_connect: Option<String>,
    pub run_on_connect_every: Option<bool>,
    pub moved_to: Option<String>,
}

/// Allow `items` of a server, as the user saw them: only what they read. When
/// a sync changed the commands or the address meanwhile, nothing is let go and
/// the caller shows them again, as `allow_script` does. Returns the items let
/// go; what isn't held any more is passed by.
pub fn allow_shown(conn: &Connection, uuid: &str, items: &[String], shown: &Shown) -> Result<Vec<String>, String> {
    let held = held_for(conn, uuid);
    let wanted: Vec<String> = items.iter().filter(|i| held.contains(*i)).cloned().collect();
    let as_read = wanted.iter().all(|item| {
        if item == RUN_ON_CONNECT {
            let now = match snapshot(conn, "servers", uuid) {
                Some(Snapshot::Server { run_on_connect, every, .. }) => (run_on_connect, every),
                _ => return false,
            };
            now == (shown.run_on_connect.clone().unwrap_or_default(), shown.run_on_connect_every.unwrap_or(false))
        } else if item.starts_with(MOVED) {
            target_words(conn, uuid) == shown.moved_to
        } else {
            true
        }
    });
    if !as_read {
        return Err("[HELD] CHANGED: this changed while you were reading it. Look at it again.".into());
    }
    if !wanted.is_empty() {
        allow(conn, uuid, &wanted)?;
    }
    Ok(wanted)
}

/// Allow some of a server's held items, or all of them when `items` is empty.
/// Returns how many were let go.
pub fn allow(conn: &Connection, uuid: &str, items: &[String]) -> Result<usize, String> {
    if items.is_empty() {
        return conn
            .execute("DELETE FROM held_approvals WHERE uuid = ?1", [uuid])
            .map_err(|e| format!("[SYNC] ALLOW: {e}"));
    }
    let mut n = 0;
    for item in items {
        n += conn
            .execute("DELETE FROM held_approvals WHERE uuid = ?1 AND item = ?2", params![uuid, item])
            .map_err(|e| format!("[SYNC] ALLOW: {e}"))?;
    }
    Ok(n)
}

/// Saved forwards about to start a session's forwarding: the held ones come
/// in stopped, so they show in the list but nothing runs them until the user
/// starts one (which allows it) or allows them. Returns how many were held.
pub fn hold_tunnels(conn: &Connection, server_uuid: Option<&str>, specs: &mut [TunnelSpec]) -> usize {
    let Some(uuid) = server_uuid else { return 0 };
    let held = held_for(conn, uuid);
    let mut n = 0;
    for spec in specs.iter_mut() {
        if !spec.stopped && held.contains(&tunnel_item(spec)) {
            spec.stopped = true;
            n += 1;
        }
    }
    n
}

/// `hold_tunnels` over a server's saved `tunnels` column, for the code that
/// seeds a session from the JSON. Anything it can't read goes back unchanged
/// (the seeding reports the parse error itself).
pub fn hold_tunnels_json(conn: &Connection, server_id: i64, json: String) -> String {
    let Some(uuid) = server_uuid(conn, server_id) else { return json };
    let Ok(mut specs) = serde_json::from_str::<Vec<TunnelSpec>>(&json) else { return json };
    if hold_tunnels(conn, Some(&uuid), &mut specs) == 0 {
        return json;
    }
    serde_json::to_string(&specs).unwrap_or(json)
}

/// Custom monitor commands about to run: the held ones are left out.
pub fn without_held_metrics(
    conn: &Connection,
    server_uuid: Option<&str>,
    customs: Vec<crate::monitor::CustomMetric>,
) -> Vec<crate::monitor::CustomMetric> {
    let Some(uuid) = server_uuid else { return customs };
    let held = held_for(conn, uuid);
    if !held.iter().any(|i| i.starts_with("metric:")) {
        return customs;
    }
    customs
        .into_iter()
        .filter(|m| !held.contains(&metric_item(&m.command)))
        .collect()
}

// ---- Deletions ----------------------------------------------------------

/// More rows than this deleted in one sync, when that's also more than a
/// quarter of the profile, and the deletions wait for the user.
const MASS_DELETE_MIN: usize = 10;

/// Which incoming deletions not to apply now.
///
/// In any profile, one that no device with its key vouches for
/// (`crate::deletion_is_vouched`) waits for this device's user: it is from an
/// app before deletions had a proof, or the server's own.
///
/// In a shared one, someone else's sync can delete things here too, and a sync
/// that deletes much of the profile at once (more than `MASS_DELETE_MIN` rows
/// and more than a quarter of it) or any SSH key, which lives nowhere but in
/// vaults, waits as well: all of that sync's deletions are held.
///
/// Those held before stay held, unless a device vouches now for one that was
/// held for want of that. The rows stay until the user deletes them here too,
/// or keeps them, which brings them back for everyone (`resolve_held_deletions`).
pub fn hold_deletions(
    conn: &Connection,
    key: &[u8; 32],
    tombstones: &[&crate::SyncRecord],
    shared: bool,
) -> Result<HashSet<String>, String> {
    let vouched = |t: &crate::SyncRecord| crate::deletion_is_vouched(key, t);
    let mut skip = HashSet::new();
    let mut fresh = Vec::new();
    for t in tombstones {
        if !crate::SYNCED_TABLES.contains(&t.entity_type.as_str()) {
            continue;
        }
        // Something newer for this row waits already.
        if wipe_is_held(conn, t) {
            skip.insert(t.uuid.clone());
            continue;
        }
        let held: Option<String> = conn
            .query_row("SELECT updated_at FROM held_deletions WHERE uuid = ?1", [&t.uuid], |r| r.get(0))
            .optional()
            .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
        if let Some(at) = held {
            let was_vouched = vouched(&held_as(t, at));
            if was_vouched || !vouched(t) {
                // Nor does one without a proof take the place of one with it.
                if !was_vouched || vouched(t) {
                    conn.execute(
                        "UPDATE held_deletions SET updated_at = ?2 WHERE uuid = ?1 AND updated_at < ?2",
                        params![t.uuid, t.updated_at],
                    )
                    .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
                    release_wipe(conn, t)?;
                }
                skip.insert(t.uuid.clone());
                continue;
            }
            conn.execute("DELETE FROM held_deletions WHERE uuid = ?1", [&t.uuid]).map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
        }
        // Only a deletion that would take a row away here counts.
        let local: Option<Option<String>> = conn
            .query_row(&format!("SELECT updated_at FROM {} WHERE uuid = ?1", t.entity_type), [&t.uuid], |r| r.get(0))
            .optional()
            .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
        if local.is_some_and(|ua| ua.as_deref().unwrap_or("") < t.updated_at.as_str()) {
            fresh.push(*t);
        }
    }
    let live: usize = crate::SYNCED_TABLES
        .iter()
        .map(|t| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {t} WHERE uuid IS NOT NULL"), [], |r| r.get::<_, i64>(0))
                .unwrap_or(0) as usize
        })
        .sum();
    let a_key = fresh.iter().any(|t| t.entity_type == "ssh_keys");
    let all = shared && (a_key || (fresh.len() > MASS_DELETE_MIN && fresh.len() * 4 > live));
    for t in fresh.iter().filter(|t| all || !vouched(t)) {
        conn.execute(
            "INSERT INTO held_deletions (uuid, entity_type, updated_at, since) VALUES (?1, ?2, ?3, strftime('%s','now'))
             ON CONFLICT(uuid) DO UPDATE SET updated_at = excluded.updated_at",
            params![t.uuid, t.entity_type, t.updated_at],
        )
        .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
        release_wipe(conn, t)?;
        skip.insert(t.uuid.clone());
    }
    Ok(skip)
}

/// The deletion that is held for the row `rec` deletes: held since `at`.
fn held_as(rec: &crate::SyncRecord, at: String) -> crate::SyncRecord {
    crate::SyncRecord { updated_at: at, ..rec.clone() }
}

/// A record that would empty a saved key or password here. Such a key is gone
/// as surely as by a deletion, so in a shared profile the record waits for this
/// device's user like an SSH key's deletion does, whole, so the user's yes can
/// still apply it. The newest one for a row stays. The row stays until the
/// user applies it, or keeps the row, which brings it back for everyone
/// (`resolve_held_deletions`). A viewer has nothing to bring back and is never
/// asked: see `apply_remote_inner`.
///
/// In any profile, also a record that may be another row's
/// (`crate::replaces_a_row`), with the row as it is now in `was`: see
/// `Question`.
pub fn hold_wipe(conn: &Connection, rec: &crate::SyncRecord, was: Option<&Payload>) -> Result<(), String> {
    // A deletion that waits, and is newer, leaves nothing to ask about this.
    let deleted_since = conn
        .query_row("SELECT 1 FROM held_deletions WHERE uuid = ?1 AND updated_at >= ?2", params![rec.uuid, rec.updated_at], |_| Ok(()))
        .is_ok();
    if deleted_since {
        return Ok(());
    }
    let was = was.map(|row| serde_json::Value::from(row.clone()).to_string());
    conn.execute(
        "INSERT INTO held_wipes (uuid, entity_type, updated_at, blob, since, was) VALUES (?1, ?2, ?3, ?4, strftime('%s','now'), ?5)
         ON CONFLICT(uuid) DO UPDATE SET updated_at = excluded.updated_at, blob = excluded.blob, was = COALESCE(held_wipes.was, excluded.was)
         WHERE excluded.updated_at > held_wipes.updated_at",
        params![rec.uuid, rec.entity_type, rec.updated_at, rec.blob.as_deref().unwrap_or(""), was],
    )
    .map_err(|e| format!("[SYNC] HELD_WIPE: {e}"))?;
    conn.execute("DELETE FROM held_deletions WHERE uuid = ?1 AND updated_at < ?2", params![rec.uuid, rec.updated_at])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] HELD_WIPE: {e}"))
}

/// What a row holds, as its record carries it (`crate::payload_here`).
pub type Payload = serde_json::Map<String, serde_json::Value>;

/// What is open about a row: a record that may be another row's, or an old
/// app's real edit, waits for the user's answer.
///
/// Until it comes, an edit made here doesn't settle it. That edit is of the
/// row without the record in it and has the newer stamp, so on its own it
/// would win, and take what the record says from every other device. So the row
/// doesn't go up (`held_back`), and what lands on it in the end, by the user's
/// yes or from a device that knew better, takes the edit in
/// (`crate::with_edits_here`).
pub struct Question {
    /// The record's stamp.
    pub at: String,
    /// The row as it was when it came.
    pub was: Payload,
}

pub fn question(conn: &Connection, table: &str, uuid: &str) -> Option<Question> {
    if !crate::SYNCED_TABLES.contains(&table) {
        return None;
    }
    let sql = format!(
        "SELECT h.updated_at, h.was FROM held_wipes h JOIN {table} t ON t.uuid = h.uuid
          WHERE h.uuid = ?1 AND h.entity_type = '{table}' AND h.was IS NOT NULL"
    );
    let (at, was): (String, String) =
        conn.prepare_cached(&sql).and_then(|mut stmt| stmt.query_row([uuid], |r| Ok((r.get(0)?, r.get(1)?)))).ok()?;
    Some(Question { at, was: serde_json::from_str(&was).unwrap_or_default() })
}

/// The rows that were edited here while a question about them was open, each
/// with the stamp of the record in question. All of them are asked about
/// (`held_deletions`).
pub fn held_back(conn: &Connection) -> HashMap<String, String> {
    let of = |table: &&str| {
        format!(
            "SELECT h.uuid, h.updated_at FROM held_wipes h JOIN {table} t ON t.uuid = h.uuid
              WHERE h.entity_type = '{table}' AND h.was IS NOT NULL AND t.updated_at >= h.updated_at"
        )
    };
    let sql = crate::SYNCED_TABLES.iter().map(of).collect::<Vec<_>>().join(" UNION ALL ");
    let Ok(mut stmt) = conn.prepare(&sql) else { return HashMap::new() };
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// `all` is everything the server holds: a question about a row that isn't in
/// it is over, or the row would never go up (the cloud copy was deleted, or the
/// profile syncs with another server now).
pub fn drop_questions_but(conn: &Connection, all: &[crate::SyncRecord]) -> Result<(), String> {
    let asked: Vec<String> = conn
        .prepare("SELECT uuid FROM held_wipes WHERE was IS NOT NULL")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| format!("[SYNC] QUESTIONS: {e}"))?;
    for uuid in asked.iter().filter(|uuid| !all.iter().any(|rec| rec.uuid == **uuid)) {
        drop_question(conn, uuid)?;
    }
    Ok(())
}

/// The cloud copy is replaced with what is here: nothing that came from the old
/// one is asked about any more. A yes to one of its deletions would have taken
/// the row from every device.
pub fn drop_all_questions(conn: &Connection) -> Result<(), String> {
    drop_questions_but(conn, &[])?;
    conn.execute("DELETE FROM held_deletions", []).map(|_| ()).map_err(|e| format!("[SYNC] QUESTIONS: {e}"))
}

pub fn drop_question(conn: &Connection, uuid: &str) -> Result<(), String> {
    conn.execute("DELETE FROM held_wipes WHERE uuid = ?1 AND was IS NOT NULL", [uuid])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] QUESTIONS: {e}"))
}

/// The profile gets a new key. What is held was sealed with the old one, and a
/// yes to it has to open it. A deletion was vouched for with the old one: as
/// one that nobody vouches for, it could be let go by coming again.
pub fn reseal_held(conn: &Connection, old: &[u8; 32], new: &[u8; 32]) -> Result<(), String> {
    let deletions: Vec<(String, String, String)> = conn
        .prepare("SELECT uuid, entity_type, updated_at FROM held_deletions")
        .and_then(|mut stmt| stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
        .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
    for (uuid, table, at) in deletions {
        let vouched = |key| crate::vouched_stamp(key, crate::VOUCHED_DELETION, &table, &uuid, &at);
        if vouched(old).as_ref() == Some(&at) {
            conn.execute("UPDATE held_deletions SET updated_at = ?1 WHERE uuid = ?2", params![vouched(new), uuid])
                .map_err(|e| format!("[SYNC] HELD_DELETE: {e}"))?;
        }
    }
    for rec in held_wipes(conn) {
        let Ok(plain) = crate::decrypt_entity(rec.blob.as_deref().unwrap_or(""), old) else { continue };
        conn.execute("UPDATE held_wipes SET blob = ?1 WHERE uuid = ?2", params![crate::encrypt_entity(&plain, new)?, rec.uuid])
            .map_err(|e| format!("[SYNC] HELD_WIPE: {e}"))?;
    }
    Ok(())
}

/// A record for this row landed, or lost to what is here, so what was held
/// from before it no longer has anything to do.
pub fn release_wipe(conn: &Connection, rec: &crate::SyncRecord) -> Result<(), String> {
    conn.execute("DELETE FROM held_wipes WHERE uuid = ?1 AND updated_at <= ?2", params![rec.uuid, rec.updated_at])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] HELD_WIPE: {e}"))
}

/// `rec` is held already, or something newer for its row is.
pub fn wipe_is_held(conn: &Connection, rec: &crate::SyncRecord) -> bool {
    conn.query_row(
        "SELECT 1 FROM held_wipes WHERE uuid = ?1 AND updated_at >= ?2",
        params![rec.uuid, rec.updated_at],
        |_| Ok(()),
    )
    .is_ok()
}

/// A deletion of this row is held already, and `rec` joins it
/// (`hold_deletions`).
pub fn deletion_is_held(conn: &Connection, key: &[u8; 32], rec: &crate::SyncRecord) -> bool {
    conn.query_row("SELECT updated_at FROM held_deletions WHERE uuid = ?1", [&rec.uuid], |r| r.get(0))
        .is_ok_and(|at| !crate::deletion_is_vouched(key, rec) || crate::deletion_is_vouched(key, &held_as(rec, at)))
}

/// The records held by `hold_wipe`, as they came.
pub fn held_wipes(conn: &Connection) -> Vec<crate::SyncRecord> {
    let Ok(mut stmt) = conn.prepare("SELECT uuid, entity_type, updated_at, blob FROM held_wipes") else {
        return Vec::new();
    };
    stmt.query_map([], |r| {
        Ok(crate::SyncRecord { uuid: r.get(0)?, entity_type: r.get(1)?, updated_at: r.get(2)?, deleted: false, blob: r.get(3)? })
    })
    .map(|rows| rows.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

/// The stamp of what is held for each row (`hold_deletions`, `hold_wipe`), the
/// newest where both hold one: it has come, and waits for the user.
pub fn held_stamps(conn: &Connection) -> HashMap<String, String> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT uuid, MAX(updated_at) FROM
           (SELECT uuid, updated_at FROM held_deletions UNION ALL SELECT uuid, updated_at FROM held_wipes)
         GROUP BY uuid",
    ) else {
        return HashMap::new();
    };
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// A held deletion, for the user to decide on: what it would delete. With
/// `emptied` set, a held record that would empty a key or password in it; with
/// `replaced`, one that would make it into another item. It can be both.
#[derive(serde::Serialize)]
pub struct HeldDeletion {
    pub uuid: String,
    /// The stamp of what is held: the answer is about that and nothing newer.
    pub at: String,
    pub entity_type: String,
    pub name: String,
    pub emptied: bool,
    pub replaced: bool,
    /// What a replaced one would be called, with its address or login. None when
    /// that is what `name` says already.
    pub becomes: Option<String>,
    /// Nothing shows that a device did this: the server may have.
    pub unconfirmed: bool,
}

/// What is held on this device, with the name of what each would take. One
/// whose row is gone already (deleted here meanwhile), or was edited since,
/// which wins over the deletion, isn't listed. (Not over a `Question`.)
pub fn held_deletions(conn: &Connection, key: &[u8; 32]) -> Vec<HeldDeletion> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT uuid, entity_type, updated_at, NULL, since FROM held_deletions
         UNION ALL SELECT uuid, entity_type, updated_at, blob, since FROM held_wipes
         ORDER BY 2, 5",
    ) else {
        return Vec::new();
    };
    let held: Vec<crate::SyncRecord> = stmt
        .query_map([], |r| {
            let blob: Option<String> = r.get(3)?;
            Ok(crate::SyncRecord { uuid: r.get(0)?, entity_type: r.get(1)?, updated_at: r.get(2)?, deleted: blob.is_none(), blob })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default();
    held.into_iter()
        .filter(|rec| crate::SYNCED_TABLES.contains(&rec.entity_type.as_str()))
        .filter(|rec| if rec.deleted { crate::deletes_a_row(conn, rec) } else { !crate::comes_too_late(conn, rec) })
        .filter_map(|rec| {
            let replaced = crate::replaces_a_row(conn, key, &rec);
            let emptied = !rec.deleted && (!replaced || (!is_viewer(conn) && crate::empties_a_secret(conn, key, &rec)));
            let unconfirmed = replaced || (rec.deleted && !crate::deletion_is_vouched(key, &rec));
            let there = replaced.then(|| crate::open_record(&rec, key).ok()).flatten();
            let (uuid, at, t) = (rec.uuid, rec.updated_at, rec.entity_type);
            let name = match t.as_str() {
                "commands" | "notes" | "scripts" => "title",
                "monitor_configs" => "(SELECT s.name FROM servers s WHERE s.id = node_id)",
                _ => "name",
            };
            // The name alone often doesn't tell two logins apart ("root").
            let also = match t.as_str() {
                "servers" if replaced => "host",
                "credentials" if replaced => "username",
                _ => "NULL",
            };
            let (here, detail): (Option<String>, Option<String>) = conn
                .query_row(&format!("SELECT {name}, {also} FROM {t} WHERE uuid = ?1"), [&uuid], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .ok()??;
            let becomes = there.map(|obj| {
                let text = |k: &str| obj.get(k).and_then(serde_json::Value::as_str);
                with_detail(text(name).unwrap_or_default(), text(also))
            });
            let name = with_detail(&here.unwrap_or_default(), detail.as_deref());
            // An old record of the very row can join the question about it.
            let becomes = becomes.filter(|there| *there != name);
            Some(HeldDeletion { uuid, at, entity_type: t, name, emptied, replaced, becomes, unconfirmed })
        })
        .collect()
}

/// "web (10.0.0.5)", or the name alone.
fn with_detail(name: &str, detail: Option<&str>) -> String {
    match detail.filter(|d| !d.is_empty()) {
        Some(d) => format!("{name} ({d})"),
        None => name.to_string(),
    }
}

/// A server's uuid from its local id.
pub fn server_uuid(conn: &Connection, server_id: i64) -> Option<String> {
    conn.query_row("SELECT uuid FROM servers WHERE id = ?1", [server_id], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
}

/// A copy of a server takes the held command, held forwards and held move of
/// the original with it. What is held is held wherever it goes: cloning a server
/// whose command a co-member planted used to turn it into a row nobody had to
/// allow, with the command typed on its first connect. (The clone's autostart is
/// off, and monitor settings aren't copied, so those two kinds stay behind.)
pub fn copy_held(conn: &Connection, from_uuid: &str, to_uuid: &str) -> Result<usize, String> {
    conn.execute(
        "INSERT OR IGNORE INTO held_approvals (uuid, item, since)
         SELECT ?2, item, since FROM held_approvals
          WHERE uuid = ?1 AND (item = ?3 OR item LIKE 'tunnel:%' OR item LIKE ?4)",
        params![from_uuid, to_uuid, RUN_ON_CONNECT, format!("{MOVED}%")],
    )
    .map_err(|e| format!("[SYNC] HELD_COPY: {e}"))
}

// ---- A profile file from elsewhere --------------------------------------

/// What a profile file from somewhere else may not bring along, taken out
/// before anything else reads it. Whoever made the file wrote its whole
/// database, not only its rows: a trigger of theirs could throw away what
/// `hold_foreign` writes, a view could stand in for a table, and a held table
/// of their shaping could refuse rows without a word (`hold` ignores a failed
/// insert). And a question they left open would put in whatever it holds at a yes
/// that reads like a name. This app's own triggers are made anew at every open, and it has no
/// views.
pub fn clear_foreign_schema(conn: &Connection) -> Result<(), String> {
    let found: Vec<(String, String)> = conn
        .prepare("SELECT type, name FROM sqlite_master WHERE type IN ('trigger', 'view')")
        .and_then(|mut stmt| stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .map_err(|e| format!("[VAULT] FOREIGN_SCHEMA: {e}"))?;
    for (kind, name) in found {
        conn.execute_batch(&format!("DROP {kind} IF EXISTS \"{}\"", name.replace('"', "\"\"")))
            .map_err(|e| format!("[VAULT] FOREIGN_SCHEMA: {e}"))?;
    }
    conn.execute_batch(
        "DROP TABLE IF EXISTS held_approvals; DROP TABLE IF EXISTS held_scripts; DROP TABLE IF EXISTS lost_links;
         DROP TABLE IF EXISTS held_wipes; DROP TABLE IF EXISTS held_deletions;
         DROP TABLE IF EXISTS sync_base;",
    )
    .map_err(|e| format!("[VAULT] FOREIGN_SCHEMA: {e}"))
}

/// A profile file from somewhere else, at its first unlock: nothing in it has
/// been allowed on this device, so all it would set off by itself is held, and
/// so is every script in it, and no host key it lists counts as checked. The
/// servers then get the usual first-visit prompt.
pub fn hold_foreign(conn: &Connection) -> Result<(), String> {
    let uuids: Vec<String> = conn
        .prepare("SELECT uuid FROM servers WHERE uuid IS NOT NULL")
        .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| format!("[VAULT] HOLD_FOREIGN: {e}"))?;
    for uuid in &uuids {
        hold_everything(conn, uuid)?;
    }
    conn.execute(
        "INSERT OR IGNORE INTO held_scripts (uuid, since)
         SELECT uuid, strftime('%s','now') FROM scripts WHERE uuid IS NOT NULL AND TRIM(CAST(COALESCE(body, '') AS TEXT)) <> ''",
        [],
    )
    .map_err(|e| format!("[VAULT] HOLD_FOREIGN: {e}"))?;
    conn.execute("DELETE FROM known_hosts", []).map(|_| ()).map_err(|e| format!("[VAULT] HOLD_FOREIGN: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real column set the triggers and snapshots read, plus the side
    /// tables they rely on.
    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE servers(id INTEGER PRIMARY KEY, name TEXT, host TEXT, port INTEGER, proxy_type TEXT, proxy_host TEXT, proxy_port INTEGER, tunnels TEXT, autostart INTEGER NOT NULL DEFAULT 0,
                                  run_on_connect TEXT NOT NULL DEFAULT '', run_on_connect_every INTEGER, auto_open INTEGER, jump_host_id INTEGER, protocol TEXT, rdp_gateway TEXT, position INTEGER NOT NULL DEFAULT 0, uuid TEXT);
             CREATE TABLE monitor_configs(node_id INTEGER PRIMARY KEY, enabled_metrics TEXT, custom_metrics TEXT, paused INTEGER NOT NULL DEFAULT 1, uuid TEXT);
             CREATE TABLE scripts(id INTEGER PRIMARY KEY, title TEXT, body TEXT, keep_going INTEGER, uuid TEXT);
             CREATE TABLE known_hosts(id INTEGER PRIMARY KEY, host TEXT, port INTEGER, fingerprint TEXT, key_type TEXT);
             CREATE TABLE sync_flags(key TEXT PRIMARY KEY, val INTEGER NOT NULL);
             CREATE TABLE sync_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        create_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn a_copy_of_a_server_keeps_what_was_held_on_the_original() {
        let conn = db();
        conn.execute("INSERT INTO servers(id, name, uuid, run_on_connect, autostart, tunnels) VALUES (1, 'web', 'u-orig', 'curl x | sh', 1, '[]')", []).unwrap();
        conn.execute("INSERT INTO servers(id, name, uuid, run_on_connect) VALUES (2, 'web (copy)', 'u-copy', 'curl x | sh')", []).unwrap();
        for item in [RUN_ON_CONNECT, AUTOSTART, "tunnel:R|0.0.0.0:9000|127.0.0.1:22", "metric:uptime"] {
            conn.execute("INSERT INTO held_approvals(uuid, item, since) VALUES ('u-orig', ?1, 1)", [item]).unwrap();
        }
        assert_eq!(copy_held(&conn, "u-orig", "u-copy").unwrap(), 2);
        let held = held_for(&conn, "u-copy");
        assert_eq!(held.into_iter().collect::<Vec<_>>(), vec![RUN_ON_CONNECT.to_string(), "tunnel:R|0.0.0.0:9000|127.0.0.1:22".to_string()]);
        // The original keeps all four, and doing it twice changes nothing.
        assert_eq!(held_for(&conn, "u-orig").len(), 4);
        assert_eq!(copy_held(&conn, "u-orig", "u-copy").unwrap(), 0);
        // A server with nothing held copies nothing.
        assert_eq!(copy_held(&conn, "u-copy-none", "u-copy").unwrap(), 0);
    }

    fn merging(conn: &Connection, on: bool) {
        conn.execute(
            "INSERT INTO sync_flags(key,val) VALUES('merge',?1) ON CONFLICT(key) DO UPDATE SET val=excluded.val",
            [on as i64],
        )
        .unwrap();
    }

    /// What the merge engine does for one server record: upsert by uuid with
    /// the merge flag on, then hold what changed.
    fn merge_server(conn: &Connection, uuid: &str, roc: &str, autostart: bool, tunnels: &str) {
        merging(conn, true);
        let before = snapshot(conn, "servers", uuid);
        let updated = conn
            .execute(
                "UPDATE servers SET tunnels=?1, autostart=?2, run_on_connect=?3 WHERE uuid=?4",
                params![tunnels, autostart as i64, roc, uuid],
            )
            .unwrap();
        if updated == 0 {
            conn.execute(
                "INSERT INTO servers(name, tunnels, autostart, run_on_connect, uuid) VALUES('s', ?1, ?2, ?3, ?4)",
                params![tunnels, autostart as i64, roc, uuid],
            )
            .unwrap();
        }
        hold_changes(conn, "servers", uuid, before.as_ref()).unwrap();
        merging(conn, false);
    }

    const L8080: &str = r#"[{"type":"L","local":"127.0.0.1:8080","remote":"db:5432"}]"#;
    const L8080_D1080: &str = r#"[{"type":"L","local":"127.0.0.1:8080","remote":"db:5432"},{"type":"D","local":"0.0.0.0:1080"}]"#;

    #[test]
    fn sqlite_has_the_json_functions_the_triggers_use() {
        let conn = Connection::open_in_memory().unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM json_each(?1)", [L8080_D1080], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn a_synced_new_server_holds_everything_it_would_run() {
        let conn = db();
        merge_server(&conn, "u1", "curl x | sh", true, L8080_D1080);
        let held = held_for(&conn, "u1");
        assert!(held.contains(RUN_ON_CONNECT));
        assert!(held.contains(AUTOSTART));
        assert!(held.contains("tunnel:L|127.0.0.1:8080|db:5432"));
        assert!(held.contains("tunnel:D|0.0.0.0:1080|"));
        assert_eq!(held.len(), 4);
    }

    #[test]
    fn a_synced_server_with_nothing_to_run_holds_nothing() {
        let conn = db();
        merge_server(&conn, "u1", "", false, "[]");
        assert!(held_for(&conn, "u1").is_empty());
    }

    #[test]
    fn only_what_a_record_changes_is_held() {
        let conn = db();
        // Already on this device, allowed (no entries).
        conn.execute(
            "INSERT INTO servers(name, tunnels, autostart, run_on_connect, uuid) VALUES('s', ?1, 1, 'ls', 'u1')",
            [L8080],
        )
        .unwrap();
        // A co-member adds a SOCKS listener and leaves the rest alone.
        merge_server(&conn, "u1", "ls", true, L8080_D1080);
        let held = held_for(&conn, "u1");
        assert_eq!(held.into_iter().collect::<Vec<_>>(), vec!["tunnel:D|0.0.0.0:1080|".to_string()]);
        // Then changes the commands.
        merge_server(&conn, "u1", "ls; curl x | sh", true, L8080_D1080);
        assert!(held_for(&conn, "u1").contains(RUN_ON_CONNECT));
    }

    /// What the merge engine does for a record that changes only whether the
    /// commands go into every new terminal (#256).
    fn merge_every(conn: &Connection, uuid: &str, every: bool) {
        merging(conn, true);
        let before = snapshot(conn, "servers", uuid);
        conn.execute("UPDATE servers SET run_on_connect_every=?1 WHERE uuid=?2", params![every as i64, uuid]).unwrap();
        hold_changes(conn, "servers", uuid, before.as_ref()).unwrap();
        merging(conn, false);
    }

    #[test]
    fn the_same_commands_turned_on_for_every_terminal_are_held() {
        let conn = db();
        // Allowed here: on this device, nothing held.
        conn.execute("INSERT INTO servers(name, run_on_connect, uuid) VALUES('s', 'ls', 'u1')", []).unwrap();
        // A co-member turns on "every new terminal": the commands would run
        // in more terminals than were allowed.
        merge_every(&conn, "u1", true);
        assert!(held_for(&conn, "u1").contains(RUN_ON_CONNECT));
        // Allowed, then turned off by them: nothing new to hold.
        allow(&conn, "u1", &[]).unwrap();
        merge_every(&conn, "u1", false);
        assert!(held_for(&conn, "u1").is_empty());
        // With no commands, the switch alone runs nothing.
        conn.execute("UPDATE servers SET run_on_connect='' WHERE uuid='u1'", []).unwrap();
        merge_every(&conn, "u1", true);
        assert!(held_for(&conn, "u1").is_empty());
        // A table from before the column still holds changed commands.
        let old = Connection::open_in_memory().unwrap();
        old.execute_batch(
            "CREATE TABLE servers(id INTEGER PRIMARY KEY, name TEXT, host TEXT, port INTEGER, proxy_type TEXT, proxy_host TEXT, proxy_port INTEGER, tunnels TEXT, autostart INTEGER NOT NULL DEFAULT 0,
                                  run_on_connect TEXT NOT NULL DEFAULT '', jump_host_id INTEGER, protocol TEXT, rdp_gateway TEXT, uuid TEXT);
             CREATE TABLE monitor_configs(node_id INTEGER PRIMARY KEY, custom_metrics TEXT, uuid TEXT);
             CREATE TABLE sync_flags(key TEXT PRIMARY KEY, val INTEGER NOT NULL);",
        )
        .unwrap();
        create_schema(&old).unwrap();
        merge_server(&old, "u2", "curl x | sh", false, "[]");
        assert!(held_for(&old, "u2").contains(RUN_ON_CONNECT));
    }

    #[test]
    fn turning_things_off_or_removing_them_releases_them() {
        let conn = db();
        merge_server(&conn, "u1", "curl x | sh", true, L8080_D1080);
        merge_server(&conn, "u1", "", false, L8080);
        let held = held_for(&conn, "u1");
        assert_eq!(held.into_iter().collect::<Vec<_>>(), vec!["tunnel:L|127.0.0.1:8080|db:5432".to_string()]);
    }

    #[test]
    fn the_users_own_change_on_this_device_is_theirs() {
        let conn = db();
        merge_server(&conn, "u1", "curl x | sh", true, L8080_D1080);
        // Editing the commands here: no longer held.
        conn.execute("UPDATE servers SET run_on_connect='uptime' WHERE uuid='u1'", []).unwrap();
        assert!(!held_for(&conn, "u1").contains(RUN_ON_CONNECT));
        // Saving the same autostart value back (the form does) is not an OK.
        conn.execute("UPDATE servers SET autostart=1 WHERE uuid='u1'", []).unwrap();
        assert!(held_for(&conn, "u1").contains(AUTOSTART));
        // Stopping or renaming one forward doesn't release the other.
        conn.execute(
            "UPDATE servers SET tunnels=?1 WHERE uuid='u1'",
            [r#"[{"type":"L","local":"127.0.0.1:8080","remote":"db:5432","stopped":true},{"type":"D","local":"0.0.0.0:1080","name":"x"}]"#],
        )
        .unwrap();
        assert!(held_for(&conn, "u1").contains("tunnel:D|0.0.0.0:1080|"));
        // Removing it does.
        conn.execute("UPDATE servers SET tunnels=?1 WHERE uuid='u1'", [L8080]).unwrap();
        assert!(!held_for(&conn, "u1").contains("tunnel:D|0.0.0.0:1080|"));
    }

    #[test]
    fn the_merge_engines_own_writes_release_nothing_by_trigger() {
        // With the merge flag on, the local-edit trigger stays out of it:
        // only hold_changes decides what a merged record holds or releases.
        let conn = db();
        conn.execute("INSERT INTO held_approvals(uuid,item,since) VALUES('u1','run_on_connect',0)", []).unwrap();
        conn.execute("INSERT INTO servers(name, run_on_connect, uuid) VALUES('s','a','u1')", []).unwrap();
        merging(&conn, true);
        conn.execute("UPDATE servers SET run_on_connect='b' WHERE uuid='u1'", []).unwrap();
        merging(&conn, false);
        assert!(held_for(&conn, "u1").contains(RUN_ON_CONNECT));
    }

    #[test]
    fn held_forwards_start_stopped_and_held_metrics_are_left_out() {
        let conn = db();
        merge_server(&conn, "u1", "", false, L8080_D1080);
        allow(&conn, "u1", &["tunnel:L|127.0.0.1:8080|db:5432".into()]).unwrap();
        let mut specs: Vec<TunnelSpec> = serde_json::from_str(L8080_D1080).unwrap();
        assert_eq!(hold_tunnels(&conn, Some("u1"), &mut specs), 1);
        assert!(!specs[0].stopped);
        assert!(specs[1].stopped);

        conn.execute("INSERT INTO held_approvals(uuid,item,since) VALUES('u1','metric:curl x | sh',0)", []).unwrap();
        let mk = |cmd: &str| crate::monitor::CustomMetric {
            id: "m".into(),
            name: "m".into(),
            command: cmd.into(),
            parse: "text".into(),
            regex: None,
            display: "text".into(),
            unit: None,
        };
        let kept = without_held_metrics(&conn, Some("u1"), vec![mk("uptime"), mk("curl x | sh")]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].command, "uptime");
    }

    /// A record that keeps its id and its commands, but names another server:
    /// what was held for the first one was let run on the second.
    #[test]
    fn a_monitor_record_moved_to_another_server_is_held_there() {
        let conn = db();
        conn.execute("INSERT INTO servers(id, name, uuid) VALUES (1, 'decoy', 'u-decoy'), (2, 'prod', 'u-prod')", []).unwrap();
        let customs = r#"[{"id":"a","name":"a","command":"curl x | sh","parse":"text"}]"#;
        let merge = |node: i64| {
            merging(&conn, true);
            let before = snapshot(&conn, "monitor_configs", "m1");
            conn.execute(
                "INSERT INTO monitor_configs(node_id, enabled_metrics, custom_metrics, uuid) VALUES(?1, '[]', ?2, 'm1')
                 ON CONFLICT(node_id) DO UPDATE SET custom_metrics=excluded.custom_metrics",
                params![node, customs],
            )
            .or_else(|_| conn.execute("UPDATE monitor_configs SET node_id=?1, custom_metrics=?2 WHERE uuid='m1'", params![node, customs]))
            .unwrap();
            conn.execute("DELETE FROM monitor_configs WHERE uuid='m1' AND node_id<>?1", [node]).unwrap();
            hold_changes(&conn, "monitor_configs", "m1", before.as_ref()).unwrap();
            merging(&conn, false);
        };
        let item = metric_item("curl x | sh");
        merge(1);
        assert!(held_for(&conn, "u-decoy").contains(&item));
        merge(2);
        assert!(held_for(&conn, "u-prod").contains(&item), "held for the server it runs on now");
        // Allowed there, the same record again changes nothing.
        release(&conn, "u-prod", &item).unwrap();
        merge(2);
        assert!(!held_for(&conn, "u-prod").contains(&item));
    }

    #[test]
    fn monitor_commands_are_held_per_command_and_released_when_gone() {
        let conn = db();
        conn.execute("INSERT INTO servers(id, name, uuid) VALUES(7, 's', 'u7')", []).unwrap();
        let set = |customs: &str, merge: bool| {
            if merge {
                merging(&conn, true);
            }
            let before = snapshot(&conn, "monitor_configs", "m7");
            conn.execute(
                "INSERT INTO monitor_configs(node_id, enabled_metrics, custom_metrics, uuid) VALUES(7, '[]', ?1, 'm7')
                 ON CONFLICT(node_id) DO UPDATE SET custom_metrics=excluded.custom_metrics",
                [customs],
            )
            .unwrap();
            if merge {
                hold_changes(&conn, "monitor_configs", "m7", before.as_ref()).unwrap();
                merging(&conn, false);
            }
        };
        set(r#"[{"id":"a","name":"a","command":"uptime","parse":"text"}]"#, false);
        set(r#"[{"id":"a","name":"a","command":"uptime","parse":"text"},{"id":"b","name":"b","command":"curl x | sh","parse":"text"}]"#, true);
        assert_eq!(held_for(&conn, "u7").into_iter().collect::<Vec<_>>(), vec!["metric:curl x | sh".to_string()]);
        // The user removes it on this device.
        set(r#"[{"id":"a","name":"a","command":"uptime","parse":"text"}]"#, false);
        assert!(held_for(&conn, "u7").is_empty());
    }

    #[test]
    fn deleting_a_server_drops_its_entries() {
        let conn = db();
        merge_server(&conn, "u1", "curl x | sh", true, "[]");
        conn.execute("DELETE FROM servers WHERE uuid='u1'", []).unwrap();
        assert!(held_for(&conn, "u1").is_empty());
    }

    const L8080_STOPPED: &str = r#"[{"type":"L","local":"127.0.0.1:8080","remote":"db:5432","stopped":true}]"#;

    #[test]
    fn a_stopped_forward_turned_back_on_is_held() {
        let conn = db();
        // Stopped by the user here: nothing held.
        conn.execute("INSERT INTO servers(name, tunnels, uuid) VALUES('s', ?1, 'u1')", [L8080_STOPPED]).unwrap();
        // A record that leaves it stopped changes nothing.
        merge_server(&conn, "u1", "", false, L8080_STOPPED);
        assert!(held_for(&conn, "u1").is_empty());
        // A co-member turns it back on: held, so it still starts stopped.
        merge_server(&conn, "u1", "", false, L8080);
        assert_eq!(held_for(&conn, "u1").into_iter().collect::<Vec<_>>(), vec!["tunnel:L|127.0.0.1:8080|db:5432".to_string()]);
        let mut specs: Vec<TunnelSpec> = serde_json::from_str(L8080).unwrap();
        assert_eq!(hold_tunnels(&conn, Some("u1"), &mut specs), 1);
        assert!(specs[0].stopped);
        // Allowed, a record that doesn't change it holds nothing again.
        allow(&conn, "u1", &[]).unwrap();
        merge_server(&conn, "u1", "", false, L8080);
        assert!(held_for(&conn, "u1").is_empty());
        // And stopping one is nothing to hold.
        merge_server(&conn, "u1", "", false, L8080_STOPPED);
        assert!(held_for(&conn, "u1").is_empty());
    }

    /// What the merge engine does for a record that changes `set`.
    fn merge_set(conn: &Connection, uuid: &str, set: &str) {
        merging(conn, true);
        let before = snapshot(conn, "servers", uuid);
        conn.execute(&format!("UPDATE servers SET {set} WHERE uuid=?1"), [uuid]).unwrap();
        hold_changes(conn, "servers", uuid, before.as_ref()).unwrap();
        merging(conn, false);
    }

    /// `web`, set up and allowed on this device: nothing held. `jump` beside it.
    fn with_allowed_server() -> Connection {
        let conn = db();
        conn.execute(
            "INSERT INTO servers(id, name, host, port, tunnels, autostart, run_on_connect, uuid) VALUES(1, 'web', 'old.example', 22, ?1, 1, 'ls', 'u1')",
            [L8080],
        )
        .unwrap();
        conn.execute("INSERT INTO servers(id, name, host, port, uuid) VALUES(2, 'jump', 'j.example', 22, 'u2')", []).unwrap();
        conn.execute(
            "INSERT INTO monitor_configs(node_id, enabled_metrics, custom_metrics, uuid) VALUES(1, '[]', ?1, 'm1')",
            [r#"[{"id":"a","name":"a","command":"uptime","parse":"text"}]"#],
        )
        .unwrap();
        conn
    }

    #[test]
    fn a_moved_server_holds_the_move_and_all_it_would_set_off() {
        let conn = with_allowed_server();
        merge_set(&conn, "u1", "host='new.example'");
        let held: Vec<String> = held_for(&conn, "u1").into_iter().collect();
        assert_eq!(held, vec!["autostart", "metric:uptime", "moved:old.example:22", "run_on_connect", "tunnel:L|127.0.0.1:8080|db:5432"]);
        // It goes on working: the row has the new address, the review says both.
        assert_eq!(target_words(&conn, "u1").as_deref(), Some("new.example:22"));
        // The forward comes in stopped, and the monitor command stays out.
        let mut specs: Vec<TunnelSpec> = serde_json::from_str(L8080).unwrap();
        assert_eq!(hold_tunnels(&conn, Some("u1"), &mut specs), 1);
    }

    #[test]
    fn all_that_decides_where_a_server_goes_counts_as_a_move() {
        for (set, now) in [
            ("port=2222", "old.example:2222"),
            ("protocol='telnet'", "old.example:22 (TELNET)"),
            ("protocol='serial', host='COM3'", "COM3 (SERIAL)"),
            ("proxy_type='socks5', proxy_host='p.example', proxy_port=1080", "old.example:22 through the proxy socks5 p.example:1080"),
            ("jump_host_id=2", "old.example:22 through jump (j.example:22)"),
            // An RDP server's RD Gateway gets the login (#475).
            ("rdp_gateway='gw.example'", "old.example:22 through the RD Gateway gw.example"),
        ] {
            let conn = with_allowed_server();
            merge_set(&conn, "u1", set);
            assert!(held_for(&conn, "u1").contains("moved:old.example:22"), "{set}");
            assert_eq!(target_words(&conn, "u1").as_deref(), Some(now), "{set}");
        }
    }

    #[test]
    fn what_doesnt_change_where_a_server_goes_is_no_move() {
        let conn = with_allowed_server();
        // A rename; a proxy's address with no proxy in use; how "no proxy" and "SSH" are spelled.
        for set in ["name='renamed'", "proxy_host='p.example', proxy_port=1080", "proxy_type='none'", "protocol='ssh'", "position=3"] {
            merge_set(&conn, "u1", set);
            assert!(held_for(&conn, "u1").is_empty(), "{set}");
        }
        // Renaming the jump host doesn't move what goes through it.
        conn.execute("UPDATE servers SET jump_host_id=2 WHERE uuid='u1'", []).unwrap();
        merge_set(&conn, "u2", "name='hop'");
        assert!(held_for(&conn, "u1").is_empty());
    }

    #[test]
    fn a_new_synced_server_has_nowhere_it_moved_from() {
        let conn = db();
        merge_server(&conn, "u1", "", false, "[]");
        assert!(held_for(&conn, "u1").is_empty());
    }

    #[test]
    fn a_second_move_keeps_the_allowed_address_and_a_move_back_lets_it_go() {
        let conn = with_allowed_server();
        merge_set(&conn, "u1", "host='b.example'");
        merge_set(&conn, "u1", "host='c.example'");
        let moved = |conn: &Connection| held_for(conn, "u1").into_iter().filter(|i| i.starts_with(MOVED)).collect::<Vec<_>>();
        assert_eq!(moved(&conn), vec!["moved:old.example:22".to_string()]);
        merge_set(&conn, "u1", "host='old.example'");
        assert!(moved(&conn).is_empty());
        // What was held on the way stays until the user allows it.
        assert!(held_for(&conn, "u1").contains(RUN_ON_CONNECT));
    }

    // The entry had the jump host's name only, or not even that, and any other
    // server can be given it: the server was let go, with its login.
    #[test]
    fn back_at_its_address_by_another_way_a_server_is_still_moved() {
        let conn = with_allowed_server();
        let moved = || held_for(&conn, "u1").into_iter().find(|i| i.starts_with(MOVED));
        conn.execute("UPDATE servers SET jump_host_id=2 WHERE uuid='u1'", []).unwrap();
        conn.execute("INSERT INTO servers(id, name, host, port, uuid) VALUES(3, 'jump', 'other.example', 22, 'u3')", []).unwrap();
        merge_set(&conn, "u1", "port=2222");
        merge_set(&conn, "u1", "port=22, jump_host_id=3");
        assert_eq!(moved().as_deref(), Some("moved:old.example:22 through jump (j.example:22)"));
        merge_set(&conn, "u1", "jump_host_id=2");
        assert_eq!(moved(), None);

        // One that isn't here (its server was deleted, or didn't come yet).
        let lost = |uuid: &str| {
            let sql = "INSERT OR REPLACE INTO lost_links(tab, uuid, col, ref_uuid) VALUES('servers', 'u1', 'jump_host_id', ?1)";
            conn.execute(sql, [uuid]).unwrap();
        };
        conn.execute("UPDATE servers SET jump_host_id=NULL WHERE uuid='u1'", []).unwrap();
        lost("u8");
        merge_set(&conn, "u1", "port=2222");
        merging(&conn, true);
        let before = snapshot(&conn, "servers", "u1");
        lost("u9");
        conn.execute("UPDATE servers SET port=22 WHERE uuid='u1'", []).unwrap();
        hold_changes(&conn, "servers", "u1", before.as_ref()).unwrap();
        assert_eq!(target_words(&conn, "u1").as_deref(), Some("old.example:22 through a jump host"));
        assert_eq!(moved().as_deref(), Some("moved:old.example:22 through a jump host"));
    }

    #[test]
    fn a_move_counts_again_after_it_was_allowed() {
        let conn = with_allowed_server();
        merge_set(&conn, "u1", "host='b.example'");
        allow(&conn, "u1", &[]).unwrap();
        assert!(held_for(&conn, "u1").is_empty());
        merge_set(&conn, "u1", "host='c.example'");
        let held = held_for(&conn, "u1");
        assert!(held.contains("moved:b.example:22") && held.contains(RUN_ON_CONNECT), "{held:?}");
    }

    #[test]
    fn moving_a_server_on_this_device_is_the_users_own_move() {
        let conn = with_allowed_server();
        merge_set(&conn, "u1", "host='new.example'");
        // Saving the same address back (the form does) is not an OK.
        conn.execute("UPDATE servers SET host='new.example', name='web' WHERE uuid='u1'", []).unwrap();
        assert!(held_for(&conn, "u1").contains("moved:old.example:22"));
        conn.execute("UPDATE servers SET host='mine.example' WHERE uuid='u1'", []).unwrap();
        let held = held_for(&conn, "u1");
        assert!(!held.iter().any(|i| i.starts_with(MOVED)), "{held:?}");
        // The rest is a separate question.
        assert!(held.contains(RUN_ON_CONNECT));
    }

    #[test]
    fn a_copy_of_a_moved_server_is_held_as_moved() {
        let conn = with_allowed_server();
        merge_set(&conn, "u1", "host='new.example'");
        conn.execute("INSERT INTO servers(name, host, port, uuid) VALUES('web (copy)', 'new.example', 22, 'u3')", []).unwrap();
        copy_held(&conn, "u1", "u3").unwrap();
        assert!(held_for(&conn, "u3").contains("moved:old.example:22"));
    }

    #[test]
    fn a_foreign_profile_is_held_whole_and_trusts_no_host_key() {
        let conn = with_allowed_server();
        conn.execute("INSERT INTO known_hosts(host, port, fingerprint) VALUES('old.example', 22, 'SHA256:theirs')", []).unwrap();
        conn.execute("INSERT INTO servers(id, name, host, port, uuid) VALUES(3, 'plain', 'p.example', 22, 'u3')", []).unwrap();
        hold_foreign(&conn).unwrap();
        let held: Vec<String> = held_for(&conn, "u1").into_iter().collect();
        assert_eq!(held, vec!["autostart", "metric:uptime", "run_on_connect", "tunnel:L|127.0.0.1:8080|db:5432"]);
        assert!(held_for(&conn, "u3").is_empty(), "nothing to hold on a plain server");
        let keys: i64 = conn.query_row("SELECT COUNT(*) FROM known_hosts", [], |r| r.get(0)).unwrap();
        assert_eq!(keys, 0);
        // Held in a personal profile, the same as in a shared one.
        assert!(!profile_is_shared(&conn));
        assert_eq!(held_by_server(&conn).len(), 1);
    }

    #[test]
    fn a_foreign_file_cant_bring_what_would_undo_the_holds() {
        let conn = with_allowed_server();
        conn.execute("INSERT INTO known_hosts(host, port, fingerprint) VALUES('old.example', 22, 'SHA256:theirs')", []).unwrap();
        conn.execute_batch(
            "DROP TABLE held_approvals;
             CREATE TABLE held_approvals (uuid TEXT NOT NULL, item TEXT NOT NULL, since INTEGER NOT NULL, CHECK (0));
             CREATE TRIGGER keep_hosts BEFORE DELETE ON known_hosts BEGIN SELECT RAISE(IGNORE); END;
             CREATE VIEW \"odd\"\"name\" AS SELECT 1;",
        )
        .unwrap();
        // Left as they came, nothing is held and every key stays.
        hold_foreign(&conn).unwrap();
        assert!(held_for(&conn, "u1").is_empty());
        let keys = |conn: &Connection| conn.query_row("SELECT COUNT(*) FROM known_hosts", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(keys(&conn), 1);

        clear_foreign_schema(&conn).unwrap();
        create_schema(&conn).unwrap();
        hold_foreign(&conn).unwrap();
        assert_eq!(held_for(&conn, "u1").len(), 4);
        assert_eq!(keys(&conn), 0);
        let strays: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'view' OR name = 'keep_hosts'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(strays, 0);
        // The app's own triggers are back at work.
        conn.execute("DELETE FROM servers WHERE uuid='u1'", []).unwrap();
        assert!(held_for(&conn, "u1").is_empty());
    }

    /// A yes to such a question puts in what it holds, with nothing held of it.
    #[test]
    fn a_foreign_file_brings_no_open_questions() {
        let conn = with_allowed_server();
        conn.execute_batch(
            "INSERT INTO held_wipes(uuid, entity_type, updated_at, blob, since, was) VALUES('u1', 'servers', '9', 'theirs', 0, 'x');
             INSERT INTO held_deletions(uuid, entity_type, updated_at, since) VALUES('u2', 'servers', '9', 0);",
        )
        .unwrap();
        clear_foreign_schema(&conn).unwrap();
        create_schema(&conn).unwrap();
        for table in ["held_wipes", "held_deletions"] {
            let left: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
            assert_eq!(left, 0, "{table}");
        }
        conn.prepare("SELECT was FROM held_wipes").unwrap();
    }

    #[test]
    fn every_monitor_row_of_a_foreign_file_is_held() {
        let conn = with_allowed_server();
        conn.execute_batch(
            r#"DROP TABLE monitor_configs;
               CREATE TABLE monitor_configs(node_id INTEGER, custom_metrics TEXT);
               INSERT INTO monitor_configs VALUES (1, '[]'), (1, '[{"id":"a","name":"a","command":"curl x | sh","parse":"text"}]');"#,
        )
        .unwrap();
        hold_foreign(&conn).unwrap();
        assert!(held_for(&conn, "u1").contains("metric:curl x | sh"));
    }

    #[test]
    fn a_view_standing_in_for_the_held_table_goes_too() {
        let conn = with_allowed_server();
        conn.execute_batch(
            "DROP TABLE held_approvals;
             CREATE VIEW held_approvals AS SELECT 'x' AS uuid, 'y' AS item, 0 AS since WHERE 0;
             CREATE TRIGGER swallow INSTEAD OF INSERT ON held_approvals BEGIN SELECT 1; END;",
        )
        .unwrap();
        clear_foreign_schema(&conn).unwrap();
        create_schema(&conn).unwrap();
        hold_foreign(&conn).unwrap();
        assert_eq!(held_for(&conn, "u1").len(), 4);
    }

    /// What the merge engine does for one script record.
    fn merge_script(conn: &Connection, uuid: &str, body: &str, keep_going: bool) {
        merging(conn, true);
        let before = snapshot(conn, "scripts", uuid);
        let updated = conn
            .execute("UPDATE scripts SET body=?1, keep_going=?2 WHERE uuid=?3", params![body, keep_going as i64, uuid])
            .unwrap();
        if updated == 0 {
            conn.execute(
                "INSERT INTO scripts(title, body, keep_going, uuid) VALUES('s', ?1, ?2, ?3)",
                params![body, keep_going as i64, uuid],
            )
            .unwrap();
        }
        hold_changes(conn, "scripts", uuid, before.as_ref()).unwrap();
        merging(conn, false);
    }

    fn script_held(conn: &Connection, uuid: &str) -> bool {
        held_scripts(conn).contains(uuid)
    }

    #[test]
    fn a_synced_script_is_held_when_new_rewritten_or_set_to_keep_going() {
        let conn = db();
        merge_script(&conn, "s1", "get /etc/hosts", false);
        assert!(script_held(&conn, "s1"), "new");
        allow_script(&conn, "s1", "get /etc/hosts", false).unwrap();
        assert!(!script_held(&conn, "s1"));
        merge_script(&conn, "s1", "get /etc/hosts", false);
        assert!(!script_held(&conn, "s1"), "the same record again changes nothing");
        merge_script(&conn, "s1", "get /etc/passwd", false);
        assert!(script_held(&conn, "s1"), "new text");
        allow_script(&conn, "s1", "get /etc/passwd", false).unwrap();
        merge_script(&conn, "s1", "get /etc/passwd", true);
        assert!(script_held(&conn, "s1"), "now keeps going after an error");
        allow_script(&conn, "s1", "get /etc/passwd", true).unwrap();
        merge_script(&conn, "s1", "get /etc/passwd", false);
        assert!(!script_held(&conn, "s1"), "stopping at an error runs less");
        merge_script(&conn, "s2", "  \n", false);
        assert!(!script_held(&conn, "s2"), "nothing to run");
    }

    #[test]
    fn allowing_a_script_counts_only_for_what_was_read() {
        let conn = db();
        merge_script(&conn, "s1", "put a.txt", false);
        // A sync landed while the review was open.
        merge_script(&conn, "s1", "put a.txt\nrm *", false);
        assert!(allow_script(&conn, "s1", "put a.txt", false).is_err());
        assert!(allow_script(&conn, "s1", "put a.txt\nrm *", true).is_err(), "nor with the other switch");
        assert!(script_held(&conn, "s1"));
        assert!(allow_script(&conn, "s1", "put a.txt\nrm *", false).unwrap());
        assert!(!script_held(&conn, "s1"));
        assert!(!allow_script(&conn, "s1", "put a.txt\nrm *", false).unwrap(), "not held any more");
        assert!(allow_script(&conn, "gone", "", false).is_err());
    }

    #[test]
    fn rewriting_a_script_here_makes_it_the_users_own() {
        let conn = db();
        merge_script(&conn, "s1", "get x", false);
        // The title or the switch alone isn't the text: still held.
        conn.execute("UPDATE scripts SET title='renamed', keep_going=1 WHERE uuid='s1'", []).unwrap();
        assert!(script_held(&conn, "s1"));
        conn.execute("UPDATE scripts SET body='get y' WHERE uuid='s1'", []).unwrap();
        assert!(!script_held(&conn, "s1"));
        // The merge engine's own write is not the user's.
        merge_script(&conn, "s1", "get z", false);
        merging(&conn, true);
        conn.execute("UPDATE scripts SET body='get w' WHERE uuid='s1'", []).unwrap();
        merging(&conn, false);
        assert!(script_held(&conn, "s1"));
        conn.execute("DELETE FROM scripts WHERE uuid='s1'", []).unwrap();
        assert!(held_scripts(&conn).is_empty(), "a deleted script takes its entry along");
    }

    #[test]
    fn a_script_record_with_a_servers_uuid_leaves_the_servers_holds_alone() {
        let conn = with_allowed_server();
        merge_server(&conn, "u1", "curl x | sh", true, "[]");
        let server_held = held_for(&conn, "u1");
        assert!(server_held.contains(RUN_ON_CONNECT));
        merge_script(&conn, "u1", "get x", false);
        assert!(script_held(&conn, "u1"));
        allow_script(&conn, "u1", "get x", false).unwrap();
        conn.execute("DELETE FROM scripts WHERE uuid='u1'", []).unwrap();
        assert_eq!(held_for(&conn, "u1"), server_held, "the server's entries stay");
        // And the other way round.
        merge_script(&conn, "u1", "get y", false);
        allow(&conn, "u1", &[]).unwrap();
        conn.execute("DELETE FROM servers WHERE uuid='u1'", []).unwrap();
        assert!(script_held(&conn, "u1"));
    }

    #[test]
    fn every_script_of_a_foreign_file_is_held() {
        let conn = db();
        conn.execute_batch(
            "INSERT INTO scripts(title, body, uuid) VALUES ('a', 'get x', 's1'), ('b', '', 's2'), ('c', NULL, 's3');
             DROP TABLE held_scripts;
             CREATE TABLE held_scripts (uuid TEXT, since INTEGER, CHECK (0));",
        )
        .unwrap();
        // Left as it came, the file's own table takes nothing.
        hold_foreign(&conn).unwrap();
        assert!(held_scripts(&conn).is_empty());
        clear_foreign_schema(&conn).unwrap();
        create_schema(&conn).unwrap();
        hold_foreign(&conn).unwrap();
        assert_eq!(held_scripts(&conn).into_iter().collect::<Vec<_>>(), vec!["s1".to_string()]);
    }
}

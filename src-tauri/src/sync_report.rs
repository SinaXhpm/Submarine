//! What a sync did, for the user to see: which rows went up and which came
//! down, by name, and whether a saved password or key was among it.
//!
//! Only names leave this module, for the app's own window. Nothing of it is
//! saved or sent.

use crate::approvals::Payload;
use crate::{EntitySpec, SyncRecord, ENTITIES};
use rusqlite::Connection;
use std::collections::HashMap;

/// The most rows listed by name; the counts go on past it.
const MAX_ITEMS: usize = 200;

#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct SyncItem {
    /// The synced table the row is in: "servers", "credentials", …
    pub kind: &'static str,
    /// Empty for a row that is gone.
    pub name: String,
    /// "added", "changed" or "deleted".
    pub what: &'static str,
    /// A saved password, key or passphrase came or changed with it.
    pub secret: bool,
}

/// Rows by name, and how many there were in all.
#[derive(serde::Serialize, Clone, Debug, Default, PartialEq)]
pub struct Items {
    pub count: usize,
    pub items: Vec<SyncItem>,
}

impl Items {
    fn push(&mut self, item: SyncItem) {
        self.count += 1;
        if self.items.len() < MAX_ITEMS {
            self.items.push(item);
        }
    }

    pub fn and(mut self, more: Items) -> Items {
        self.count += more.count;
        let room = MAX_ITEMS.saturating_sub(self.items.len());
        self.items.extend(more.items.into_iter().take(room));
        self
    }
}

fn spec_of(rec: &SyncRecord) -> Option<&'static EntitySpec> {
    ENTITIES.iter().find(|s| s.table == rec.entity_type)
}

fn name_of(conn: &Connection, table: &str, uuid: &str) -> String {
    let sql = match table {
        "commands" | "notes" | "scripts" => format!("SELECT title FROM {table} WHERE uuid = ?1"),
        // Its server's.
        "monitor_configs" => "SELECT s.name FROM monitor_configs m JOIN servers s ON s.id = m.node_id WHERE m.uuid = ?1".into(),
        _ => format!("SELECT name FROM {table} WHERE uuid = ?1"),
    };
    conn.query_row(&sql, [uuid], |r| r.get::<_, Option<String>>(0)).ok().flatten().unwrap_or_default()
}

/// Whether two contents of a row differ in something saved and secret. An empty
/// one and none are the same.
fn other_secret(table: &str, a: Option<&Payload>, b: Option<&Payload>) -> bool {
    let of = |p: Option<&Payload>, col: &str| {
        p.and_then(|p| p.get(col)).and_then(serde_json::Value::as_str).filter(|v| !v.trim().is_empty()).map(str::to_string)
    };
    crate::secret_cols(table).iter().any(|col| of(a, col) != of(b, col))
}

fn same_but_editor(a: &Payload, b: &Payload) -> bool {
    a.iter().filter(|(k, _)| *k != "edited_by").all(|(k, v)| b.get(k) == Some(v))
}

/// The rows in `records`, about to be sent. `server_has` is what the server is
/// known to hold: a row that isn't in it is new there.
pub fn sent(conn: &Connection, records: &[SyncRecord], server_has: &HashMap<String, String>) -> Items {
    let mut out = Items::default();
    for rec in records {
        let Some(spec) = spec_of(rec) else { continue };
        if rec.deleted {
            // The server never had it: nothing anyone would call a change.
            if server_has.contains_key(&rec.uuid) {
                out.push(SyncItem { kind: spec.table, name: String::new(), what: "deleted", secret: false });
            }
            continue;
        }
        let here = crate::payload_here(conn, spec, &rec.uuid);
        let was = crate::sync_base::of(conn, &rec.uuid).map(|(_, was)| was);
        let known = was.is_some() || server_has.contains_key(&rec.uuid);
        out.push(SyncItem {
            kind: spec.table,
            name: name_of(conn, spec.table, &rec.uuid),
            what: if known { "changed" } else { "added" },
            // Without what it was, what changed in it isn't known.
            secret: (was.is_some() || !known) && other_secret(spec.table, was.as_ref(), here.as_ref()),
        });
    }
    out
}

/// The rows an answer may change, as they are before the merge.
pub struct Before<'a> {
    rows: Vec<(&'a SyncRecord, &'static EntitySpec, Option<Payload>)>,
    deleted: Vec<(&'a SyncRecord, String)>,
}

/// `to_delete` are the deletions in `records` that will take a row with them.
pub fn before<'a>(conn: &Connection, records: &'a [SyncRecord], to_delete: &[&'a SyncRecord]) -> Before<'a> {
    let rows = records
        .iter()
        .filter(|r| !r.deleted && crate::sane_record(r))
        .filter_map(|r| Some((r, spec_of(r)?)))
        // Most of a full answer is what is here already.
        .filter(|(r, spec)| !matches!(crate::sync_base::stamp_of(conn, spec.table, &r.uuid), Ok(Some(at)) if at == r.updated_at))
        .map(|(r, spec)| (r, spec, crate::payload_here(conn, spec, &r.uuid)))
        .collect();
    let deleted = to_delete.iter().map(|r| (*r, name_of(conn, &r.entity_type, &r.uuid))).collect();
    Before { rows, deleted }
}

impl Before<'_> {
    /// What the merge did to them. Not a row that only took a stamp, was held
    /// for the user, or couldn't be read.
    pub fn received(self, conn: &Connection) -> Items {
        let mut out = Items::default();
        for (rec, spec, was) in self.rows {
            let Some(now) = crate::payload_here(conn, spec, &rec.uuid) else { continue };
            if was.as_ref().is_some_and(|was| same_but_editor(&now, was)) {
                continue;
            }
            out.push(SyncItem {
                kind: spec.table,
                name: name_of(conn, spec.table, &rec.uuid),
                what: if was.is_some() { "changed" } else { "added" },
                secret: other_secret(spec.table, was.as_ref(), Some(&now)),
            });
        }
        for (rec, name) in self.deleted {
            let Some(spec) = spec_of(rec) else { continue };
            if !matches!(crate::sync_base::stamp_of(conn, spec.table, &rec.uuid), Ok(None)) {
                continue;
            }
            out.push(SyncItem { kind: spec.table, name, what: "deleted", secret: false });
        }
        out
    }
}

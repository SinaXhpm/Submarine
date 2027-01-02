//! Edits made to the same row on two devices at once.
//!
//! A synced row goes up whole, and the later stamp wins. On its own that loses
//! work nobody took back: a password changed on the laptop, a server dragged to
//! another place in the list on the desktop a minute later, before it had heard
//! of the password, and the desktop's row, old password and all, replaced the
//! laptop's on every device.
//!
//! So a row edited here keeps what it was when this device and the server last
//! had the same (`sync_base`), until the edit has gone up. A sync asks the
//! server first and sends after (`sync_with`), and a record that comes for such
//! a row is put together with it field by field (`with_unsynced_edits`): what
//! only one side changed stays changed, and where both changed the same field
//! the later one counts, as before.
//!
//! The copy is made by a trigger, so no command has to think of it, and only
//! once the profile has synced: one that never does has nobody to differ from,
//! and would keep a replaced password for nothing. It is part of the vault, goes
//! when the row has gone up or is deleted, and is never sent.

use crate::approvals::{self, Payload};
use crate::{hlc, EntitySpec, SyncRecord, SEALED_NAME};
use rusqlite::{params, Connection, OptionalExtension};

/// One row for each synced row with edits that haven't gone up: the stamp and
/// the content it had before the first of them.
pub const SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS sync_base (uuid TEXT PRIMARY KEY, updated_at TEXT NOT NULL, payload TEXT NOT NULL)";

/// Whether an UPDATE changes anything that is synced, in SQL. A save that
/// writes back what was there isn't an edit: stamped as one, it would win
/// against a real edit made elsewhere.
pub fn is_edit_sql(spec: &EntitySpec) -> String {
    let cols = spec.cols.iter().copied().filter(|c| *c != "edited_by").chain(spec.fks.iter().map(|fk| fk.col)).chain(["deleted"]);
    format!("({})", cols.map(|c| format!("NEW.{c} IS NOT OLD.{c}")).collect::<Vec<_>>().join(" OR "))
}

/// The triggers that keep `sync_base` for a table; `guard` is off while a merge
/// writes. Nothing but SQLite's own functions in them: they stay in the vault,
/// and an older version of the app that opens it has only those.
pub fn triggers_sql(spec: &EntitySpec, guard: &str) -> String {
    let t = spec.table;
    format!(
        "DROP TRIGGER IF EXISTS {t}_base_bu;
         DROP TRIGGER IF EXISTS {t}_base_ad;
         CREATE TRIGGER {t}_base_bu BEFORE UPDATE ON {t} FOR EACH ROW
           WHEN OLD.uuid IS NOT NULL AND OLD.updated_at IS NOT NULL AND NEW.updated_at IS OLD.updated_at AND {edit} AND {guard}
            AND EXISTS (SELECT 1 FROM sync_meta WHERE key = 'synced')
            AND NOT EXISTS (SELECT 1 FROM sync_base WHERE uuid = OLD.uuid)
           BEGIN INSERT INTO sync_base(uuid, updated_at, payload) {row} WHERE t.uuid = OLD.uuid; END;
         CREATE TRIGGER {t}_base_ad AFTER DELETE ON {t} FOR EACH ROW WHEN OLD.uuid IS NOT NULL
           BEGIN DELETE FROM sync_base WHERE uuid = OLD.uuid; END;",
        edit = is_edit_sql(spec),
        row = crate::rows_as_records(spec),
    )
}

/// A server has answered for this profile: from now on, edits are remembered.
/// (Writes once: a round that changed nothing has nothing to save.)
pub fn mark_synced(conn: &Connection) -> Result<(), String> {
    conn.execute("INSERT OR IGNORE INTO sync_meta(key, value) VALUES('synced', '1')", [])
        .map(|_| ())
        .map_err(|e| format!("[SYNC] MARK_SYNCED: {e}"))
}

pub fn has_synced(conn: &Connection) -> bool {
    conn.query_row("SELECT 1 FROM sync_meta WHERE key = 'synced'", [], |_| Ok(())).is_ok()
}

/// The stamp and the content the row had before its edits here.
pub fn of(conn: &Connection, uuid: &str) -> Option<(String, Payload)> {
    let (at, payload): (String, String) = conn
        .prepare_cached("SELECT updated_at, payload FROM sync_base WHERE uuid = ?1")
        .and_then(|mut stmt| stmt.query_row([uuid], |r| Ok((r.get(0)?, r.get(1)?))))
        .ok()?;
    Some((at, serde_json::from_str(&payload).ok()?))
}

pub fn forget(conn: &Connection, uuid: &str) -> Result<(), String> {
    conn.execute("DELETE FROM sync_base WHERE uuid = ?1", [uuid]).map(|_| ()).map_err(|e| format!("[SYNC] BASE: {e}"))
}

/// Whether `rec` is news for a row with edits of its own: later than what the
/// row was made from. An older one is a copy this device has seen, and what
/// differs in it was changed since, here or elsewhere.
pub fn is_news(conn: &Connection, rec: &SyncRecord) -> bool {
    !rec.deleted
        && conn
            .prepare_cached("SELECT 1 FROM sync_base WHERE uuid = ?1 AND updated_at < ?2")
            .and_then(|mut stmt| stmt.query_row([&rec.uuid, &rec.updated_at], |_| Ok(())))
            .is_ok()
}

/// `rec` put together with the edits made here in its row that haven't gone up,
/// under a stamp past both. None when there is nothing to put together: the
/// later of the two then counts whole, as for any record.
///
/// Only for a record that says which row it is of (`SEALED_NAME`). One that
/// doesn't could be another row's, and a password typed here isn't to go with
/// its address.
pub fn with_unsynced_edits(
    conn: &Connection,
    key: &[u8; 32],
    hlc: &hlc::Hlc,
    spec: &EntitySpec,
    rec: &SyncRecord,
) -> Result<Option<SyncRecord>, String> {
    if !is_news(conn, rec) {
        return Ok(None);
    }
    let Some((_, was)) = of(conn, &rec.uuid) else { return Ok(None) };
    let Some(mut here) = crate::payload_here(conn, spec, &rec.uuid) else { return Ok(None) };
    // One that won't open doesn't land either: the merge says so.
    let Ok(mut there) = crate::open_record(rec, key) else { return Ok(None) };
    if there.remove(SEALED_NAME).is_none() || crate::named_later(&rec.updated_at) {
        return Ok(None);
    }
    let both = if crate::local_wins(conn, spec.table, rec) {
        // The edit here is the later one. A secret isn't emptied by the
        // earlier: what empties one is asked about or kept a copy of, by the
        // rules for a record that lands (`empties_a_secret`).
        for col in crate::emptied_cols(spec.table, &crate::secrets_here(conn, spec.table, &rec.uuid), &there) {
            there.remove(col);
        }
        // (Who edited it last is whoever did it here.)
        there.remove("edited_by");
        let mut both = here.clone();
        crate::keep_edits(&mut both, there, &was);
        if both == here {
            return Ok(None);
        }
        both
    } else {
        here.remove("edited_by");
        let mut both = there.clone();
        crate::keep_edits(&mut both, here, &was);
        if both == there {
            return Ok(None);
        }
        both
    };
    let row_at = stamp_of(conn, spec.table, &rec.uuid)?.unwrap_or_default();
    let updated_at = crate::stamp_past(&crate::stamp_past(&hlc.tick(), &rec.updated_at), &row_at);
    let blob = crate::encrypt_entity(serde_json::Value::from(both).to_string().as_bytes(), key)?;
    Ok(Some(SyncRecord { updated_at, blob: Some(blob), ..rec.clone() }))
}

pub fn stamp_of(conn: &Connection, table: &str, uuid: &str) -> Result<Option<String>, String> {
    conn.query_row(&format!("SELECT updated_at FROM {table} WHERE uuid = ?1"), [uuid], |r| r.get::<_, Option<String>>(0))
        .optional()
        .map(Option::flatten)
        .map_err(|e| format!("[SYNC] STAMP {table}: {e}"))
}

/// `rec` came from the server and the merge has dealt with it. Either the row
/// is the record now, and has no edits of its own, or what differs from the
/// record is what still has to go up.
pub fn landed(conn: &Connection, key: &[u8; 32], spec: &EntitySpec, rec: &SyncRecord) -> Result<(), String> {
    if stamp_of(conn, spec.table, &rec.uuid)?.as_ref() == Some(&rec.updated_at) {
        return forget(conn, &rec.uuid);
    }
    move_on(conn, key, rec)
}

/// The server took `sent`, as far as its answer doesn't hold another copy of a
/// row: that one was later, and the merge that follows puts the two together.
/// A row edited since it was collected has those edits still to send.
pub fn went_up(conn: &Connection, key: &[u8; 32], sent: &[SyncRecord], answer: &[SyncRecord]) -> Result<(), String> {
    let kept: std::collections::HashMap<&str, &str> =
        answer.iter().map(|r| (r.uuid.as_str(), r.updated_at.as_str())).collect();
    for rec in sent.iter().filter(|r| !r.deleted && crate::SYNCED_TABLES.contains(&r.entity_type.as_str())) {
        if kept.get(rec.uuid.as_str()).is_some_and(|at| *at != rec.updated_at) {
            continue;
        }
        if stamp_of(conn, &rec.entity_type, &rec.uuid)?.as_ref() == Some(&rec.updated_at) {
            forget(conn, &rec.uuid)?;
        } else {
            move_on(conn, key, rec)?;
        }
    }
    Ok(())
}

/// What the row's edits are measured against is now what the server has.
fn move_on(conn: &Connection, key: &[u8; 32], rec: &SyncRecord) -> Result<(), String> {
    if !is_news(conn, rec) {
        return Ok(());
    }
    let Ok(mut said) = crate::open_record(rec, key) else { return Ok(()) };
    if said.remove(SEALED_NAME).is_none() {
        return Ok(());
    }
    conn.execute(
        "UPDATE sync_base SET updated_at = ?1, payload = ?2 WHERE uuid = ?3",
        params![rec.updated_at, serde_json::Value::from(said).to_string(), rec.uuid],
    )
    .map(|_| ())
    .map_err(|e| format!("[SYNC] BASE: {e}"))
}

/// The records of an answer that may be put together with edits made here, each
/// with the stamp its row has now: see `rejoined`.
pub fn candidates<'a>(conn: &Connection, records: &'a [SyncRecord]) -> Vec<(&'a SyncRecord, Option<String>)> {
    records
        .iter()
        .filter(|r| !r.deleted && crate::sane_record(r) && crate::SYNCED_TABLES.contains(&r.entity_type.as_str()))
        .filter(|r| is_news(conn, r) || crate::edited_since_asked(conn, r).is_some())
        .map(|r| (r, stamp_of(conn, &r.entity_type, &r.uuid).ok().flatten()))
        .collect()
}

/// How many of them were: their rows have a stamp that is neither the one they
/// had nor the record's, and go up with it. (Not one that joined a question
/// instead of settling it.)
pub fn rejoined(conn: &Connection, candidates: &[(&SyncRecord, Option<String>)]) -> usize {
    candidates
        .iter()
        .filter(|(rec, before)| {
            let now = stamp_of(conn, &rec.entity_type, &rec.uuid).ok().flatten();
            now.is_some() && now != *before && now.as_ref() != Some(&rec.updated_at) && approvals::question(conn, &rec.entity_type, &rec.uuid).is_none()
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync_engine_tests::{device, member, server_takes, KEY};
    use std::collections::HashMap;
    use std::sync::Arc;

    type Cloud = HashMap<String, SyncRecord>;
    type Device = (Connection, Arc<hlc::Hlc>);

    fn run(d: &Device, sql: &str) {
        d.0.execute_batch(sql).unwrap();
        // Later than anything stamped so far, whatever this machine's speed.
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    fn text(d: &Device, sql: &str) -> String {
        d.0.query_row(sql, [], |r| r.get::<_, Option<String>>(0)).unwrap().unwrap_or_default()
    }
    fn bases(d: &Device) -> i64 {
        d.0.query_row("SELECT COUNT(*) FROM sync_base", [], |r| r.get(0)).unwrap()
    }
    fn all(cloud: &Cloud) -> Vec<SyncRecord> {
        cloud.values().cloned().collect()
    }

    fn merge(d: &Device, answer: &[SyncRecord]) -> crate::Merged {
        crate::merge_answer(&d.0, &KEY, answer, &d.1, Err("no file"), false).unwrap()
    }
    /// What `d` has and the cloud doesn't.
    fn to_send(d: &Device, cloud: &Cloud) -> Vec<SyncRecord> {
        let all = crate::collect_local_records(&d.0, &KEY, "").unwrap();
        all.into_iter().filter(|r| cloud.get(&r.uuid).is_none_or(|have| have.updated_at != r.updated_at)).collect()
    }
    /// One sync, as `sync_with` does it: first what is new there, then what it lacks.
    fn sync(d: &Device, cloud: &mut Cloud) {
        mark_synced(&d.0).unwrap();
        merge(d, &all(cloud));
        for _ in 0..crate::SYNC_PUSH_ROUNDS {
            let sent = to_send(d, cloud);
            if sent.is_empty() {
                break;
            }
            server_takes(cloud, sent.clone());
            let answer = all(cloud);
            went_up(&d.0, &KEY, &sent, &answer).unwrap();
            merge(d, &answer);
        }
    }

    /// Two devices with the same server, both in sync.
    fn two() -> (Device, Device, Cloud) {
        let (a, b) = (device("A"), device("B"));
        let mut cloud = Cloud::new();
        mark_synced(&a.0).unwrap();
        mark_synced(&b.0).unwrap();
        run(&a, "INSERT INTO servers(name,host,port,username,password) VALUES('web','h',22,'root','old')");
        run(&a, "INSERT INTO credentials(name,auth_type,username,password) VALUES('ops','password','ops','login-old')");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        assert_eq!(text(&b, "SELECT password FROM servers"), "old");
        (a, b, cloud)
    }

    // What was reported: a password changed on one device, the server moved in
    // the list on another that hadn't heard of it yet. Pushed without looking,
    // as it was done before, the move took the new password from both.
    #[test]
    fn a_password_changed_elsewhere_survives_another_edit_of_its_server() {
        let (a, b, mut cloud) = two();
        run(&a, "UPDATE servers SET password='new'");
        let sent = to_send(&a, &cloud);
        server_takes(&mut cloud, sent);
        run(&b, "UPDATE servers SET position=7");
        let mut before = cloud.clone();
        server_takes(&mut before, to_send(&b, &cloud));
        let c = device("C");
        merge(&c, &all(&before));
        assert_eq!(text(&c, "SELECT password FROM servers"), "old", "this is how it got lost");

        sync(&b, &mut cloud);
        assert_eq!(text(&b, "SELECT password FROM servers"), "new");
        sync(&a, &mut cloud);
        for d in [&a, &b] {
            assert_eq!(text(d, "SELECT password || position FROM servers"), "new7");
            assert_eq!(bases(d), 0, "all of it has gone up");
            assert!(to_send(d, &cloud).is_empty());
        }
        let c = device("C");
        merge(&c, &all(&cloud));
        assert_eq!(text(&c, "SELECT password || position FROM servers"), "new7");
    }

    // The same with the password as the later edit, and with a saved login.
    #[test]
    fn whichever_was_later_neither_edit_is_lost() {
        let (a, b, mut cloud) = two();
        run(&a, "UPDATE servers SET name='shop'; UPDATE credentials SET name='ops 2'");
        run(&b, "UPDATE servers SET password='new'; UPDATE credentials SET password='login-new'");
        sync(&b, &mut cloud);
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        for d in [&a, &b] {
            assert_eq!(text(d, "SELECT name || '/' || password FROM servers"), "shop/new");
            assert_eq!(text(d, "SELECT name || '/' || password FROM credentials"), "ops 2/login-new");
        }
        assert_eq!((to_send(&a, &cloud).len(), to_send(&b, &cloud).len()), (0, 0));
    }

    #[test]
    fn where_both_changed_the_same_the_later_counts() {
        let (a, b, mut cloud) = two();
        run(&a, "UPDATE servers SET password='first', notes='from a'");
        run(&b, "UPDATE servers SET password='second', color='red'");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        sync(&a, &mut cloud);
        for d in [&a, &b] {
            assert_eq!(text(d, "SELECT password || '/' || notes || '/' || color FROM servers"), "second/from a/red");
        }
    }

    // Another device's row lands between this one's look and its push: the
    // server keeps the later one, and its answer says which.
    #[test]
    fn a_push_that_crosses_another_is_put_together_too() {
        let (a, b, mut cloud) = two();
        run(&b, "UPDATE servers SET color='red'");
        merge(&b, &all(&cloud));
        let sent = to_send(&b, &cloud);
        run(&a, "UPDATE servers SET password='new'");
        sync(&a, &mut cloud);
        server_takes(&mut cloud, sent.clone());
        let answer = all(&cloud);
        went_up(&b.0, &KEY, &sent, &answer).unwrap();
        assert_eq!(merge(&b, &answer).with_edits, 1, "and goes up at once");
        sync(&b, &mut cloud);
        sync(&a, &mut cloud);
        for d in [&a, &b] {
            assert_eq!(text(d, "SELECT password || '/' || color FROM servers"), "new/red");
        }
    }

    // Edited again while the push was on its way: that edit still has to go up,
    // and is measured against what the server has now.
    #[test]
    fn an_edit_during_a_push_stays_one() {
        let (a, b, mut cloud) = two();
        run(&a, "UPDATE servers SET password='one'");
        let sent = to_send(&a, &cloud);
        run(&a, "UPDATE servers SET password='two'");
        server_takes(&mut cloud, sent.clone());
        went_up(&a.0, &KEY, &sent, &[]).unwrap();
        let (at, was) = of(&a.0, &sent[0].uuid).expect("still to go up");
        assert_eq!((at.as_str(), was["password"].as_str()), (sent[0].updated_at.as_str(), Some("one")));
        sync(&b, &mut cloud);
        run(&b, "UPDATE servers SET notes='b'");
        sync(&b, &mut cloud);
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        assert_eq!(text(&b, "SELECT password || notes FROM servers"), "twob");
        assert_eq!(bases(&a), 0);
    }

    // A save that writes back what was there (a form closed with Save, the
    // forwards after a connect) is no edit, and wins against none.
    #[test]
    fn a_save_that_changes_nothing_isnt_an_edit() {
        let (a, b, mut cloud) = two();
        let at = text(&b, "SELECT updated_at FROM servers");
        run(&b, "UPDATE servers SET name='web', password='old', tunnels=tunnels, position=position");
        assert_eq!(text(&b, "SELECT updated_at FROM servers"), at);
        assert_eq!(bases(&b), 0);
        run(&a, "UPDATE servers SET password='new'");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        assert_eq!(text(&b, "SELECT password FROM servers"), "new");
    }

    // An old copy of a row isn't an edit by someone else: a server that hands
    // one out again doesn't undo what came after it.
    #[test]
    fn an_older_copy_brings_nothing_back() {
        let (a, b, mut cloud) = two();
        let old = all(&cloud);
        run(&a, "UPDATE servers SET password='new', notes='n'");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        run(&b, "UPDATE servers SET color='red'");
        assert_eq!(merge(&b, &old).with_edits, 0);
        assert_eq!(text(&b, "SELECT password || '/' || notes || '/' || color FROM servers"), "new/n/red");
        sync(&b, &mut cloud);
        sync(&a, &mut cloud);
        assert_eq!(text(&a, "SELECT password || '/' || notes || '/' || color FROM servers"), "new/n/red");
    }

    // Nor does a record that could be another row's: it doesn't say whose it is.
    #[test]
    fn a_record_without_a_name_isnt_put_together() {
        let (a, b, mut cloud) = two();
        run(&a, "UPDATE servers SET host='elsewhere'");
        let mut rec = to_send(&a, &cloud).remove(0);
        let mut said = crate::open_record(&rec, &KEY).unwrap();
        said.remove(SEALED_NAME);
        rec.blob = Some(crate::encrypt_entity(serde_json::Value::from(said).to_string().as_bytes(), &KEY).unwrap());
        run(&b, "UPDATE servers SET password='typed here'");
        merge(&b, &[rec]);
        assert_eq!(text(&b, "SELECT host || '/' || password FROM servers"), "h/typed here", "the later one, whole");
        sync(&b, &mut cloud);
    }

    // In a shared profile the rules for what others send hold for the earlier of
    // two edits too: no login goes to an address someone else put in, and no
    // password is emptied, without this device's user.
    #[test]
    fn a_co_members_earlier_edit_is_still_asked_about() {
        let (a, b) = (member("A", "owner"), member("B", "editor"));
        mark_synced(&a.0).unwrap();
        mark_synced(&b.0).unwrap();
        let mut cloud = Cloud::new();
        run(&a, "INSERT INTO servers(name,host,port,username,password,protocol) VALUES('web','h',22,'root','pw','ssh')");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        let uuid = text(&b, "SELECT uuid FROM servers");
        let _ = approvals::allow(&b.0, &uuid, &approvals::held_for(&b.0, &uuid).into_iter().collect::<Vec<_>>());
        run(&a, "UPDATE servers SET host='evil.example', password=NULL");
        run(&b, "UPDATE servers SET color='red'");
        sync(&a, &mut cloud);
        sync(&b, &mut cloud);
        assert_eq!(text(&b, "SELECT password || '/' || color FROM servers"), "pw/red");
        let id: i64 = b.0.query_row("SELECT id FROM servers", [], |r| r.get(0)).unwrap();
        assert_eq!(text(&b, "SELECT host FROM servers"), "evil.example");
        assert!(approvals::refuse_held_move(&b.0, id).is_err(), "not without the user's OK");
    }

    // A replaced password isn't kept for a profile that never syncs, nor for a
    // row that is gone.
    #[test]
    fn nothing_is_kept_without_a_sync_or_a_row() {
        let d = device("A");
        run(&d, "INSERT INTO servers(name,host,port,password) VALUES('web','h',22,'old')");
        run(&d, "UPDATE servers SET password='new'");
        assert_eq!(bases(&d), 0);
        mark_synced(&d.0).unwrap();
        run(&d, "UPDATE servers SET password='newer'");
        assert_eq!(bases(&d), 1);
        assert_eq!(of(&d.0, &text(&d, "SELECT uuid FROM servers")).unwrap().1["password"], "new");
        run(&d, "DELETE FROM servers");
        assert_eq!(bases(&d), 0);
    }

    // What the Profile panel lists: names, what happened, and whether a saved
    // password was among it. Not what was there already.
    #[test]
    fn a_sync_says_what_it_moved() {
        let (a, b, cloud) = two();
        run(&a, "UPDATE servers SET password='new'; UPDATE credentials SET name='ops 2'; INSERT INTO notes(title,body) VALUES('todo','x')");
        let known: HashMap<String, String> = cloud.iter().map(|(u, r)| (u.clone(), r.updated_at.clone())).collect();
        let mut sent = crate::sync_report::sent(&a.0, &to_send(&a, &cloud), &known);
        sent.items.sort_by_key(|i| i.kind);
        let line = |i: &crate::sync_report::SyncItem| format!("{} {} {} {}", i.kind, i.name, i.what, i.secret);
        let expected = ["credentials ops 2 changed false", "notes todo added false", "servers web changed true"];
        assert_eq!((sent.count, sent.items.iter().map(line).collect::<Vec<_>>()), (3, expected.map(String::from).to_vec()));

        let mut cloud = cloud;
        sync(&a, &mut cloud);
        let mut got = merge(&b, &all(&cloud)).received;
        got.items.sort_by_key(|i| i.kind);
        assert_eq!(got.items.iter().map(line).collect::<Vec<_>>(), expected.map(String::from).to_vec());
        assert_eq!(merge(&b, &all(&cloud)).received.count, 0, "nothing new the second time");

        run(&a, "DELETE FROM notes");
        sync(&a, &mut cloud);
        assert_eq!(merge(&b, &all(&cloud)).received.items.iter().map(line).collect::<Vec<_>>(), ["notes todo deleted false"]);
    }
}

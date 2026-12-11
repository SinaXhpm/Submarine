//! Chromium's IndexedDB on LevelDB: which databases a folder holds, their
//! object stores, and the records in them, each value decoded from Blink's
//! and V8's serialization into JSON.
//!
//! Key layout: chromium's content/browser/indexed_db/docs/leveldb_coding_scheme.md
//! (indexed_db_leveldb_coding.cc). Values: Blink's SerializedScriptValue
//! envelope (idb_value_wrapping.cc, trailer_reader.h) around V8's
//! ValueSerializer format (v8/src/objects/value-serializer.cc).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};

use super::leveldb::{self, snappy_decompress, varint32, varint64};

/// `KeyPrefix(0, 0, 0)`: the global metadata.
const GLOBAL_PREFIX: [u8; 4] = [0, 0, 0, 0];
const DATABASE_NAME: u8 = 201;
const OBJECT_STORE_META: u8 = 50;
const STORE_NAME: u8 = 0;
const OBJECT_STORE_DATA: u64 = 1;
/// The most a value may decompress to (a Termius row is a few KB).
const MAX_VALUE: usize = 16 << 20;
/// How deep values may nest (Termius rows are two levels deep).
const MAX_DEPTH: u32 = 64;

/// A record's primary key.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RecordKey {
    Number(f64),
    String(String),
    Other,
}

impl RecordKey {
    /// IndexedDB's order: numbers, then strings; anything else last.
    fn order(&self, other: &RecordKey) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (RecordKey::Number(a), RecordKey::Number(b)) => a.total_cmp(b),
            (RecordKey::String(a), RecordKey::String(b)) => a.cmp(b),
            (RecordKey::Number(_), _) => Ordering::Less,
            (_, RecordKey::Number(_)) => Ordering::Greater,
            (RecordKey::String(_), _) => Ordering::Less,
            (_, RecordKey::String(_)) => Ordering::Greater,
            _ => Ordering::Equal,
        }
    }
}

pub(super) struct Record {
    pub key: RecordKey,
    pub value: Value,
}

pub(super) struct Databases {
    /// The records of each database asked for that exists, from its first
    /// object store.
    pub tables: HashMap<String, Vec<Record>>,
    /// Some data couldn't be read (a damaged block, a value in a form this
    /// reader doesn't know): the rest is here.
    pub damaged: bool,
}

/// The records of the databases called `names`, read from the LevelDB folder
/// of one origin's IndexedDB. Two passes over the files: the first finds the
/// databases' numbers, the second keeps only their entries, so a big
/// database that isn't asked for (a command history) costs no memory.
pub(super) fn read_databases(dir: &Path, names: &[&str]) -> Result<Databases, String> {
    let global = leveldb::read(dir, &|key| key.starts_with(&GLOBAL_PREFIX) && key.get(4) == Some(&DATABASE_NAME))?;
    let mut ids: HashMap<u64, String> = HashMap::new();
    for (key, value) in &global.entries {
        let Some((_origin, name)) = database_name_key(&key[5..]) else { continue };
        if !names.contains(&name.as_str()) || ids.values().any(|n| *n == name) {
            continue;
        }
        if let Some(id) = truncated_int(value).filter(|id| *id != 0) {
            ids.insert(id, name);
        }
    }
    let wanted: HashSet<u64> = ids.keys().copied().collect();
    let data = leveldb::read(dir, &|key| prefix(key).is_some_and(|p| wanted.contains(&p.database)))?;
    let mut damaged = global.damaged || data.damaged;

    // Each database's object stores by number, and the entries of each.
    let mut stores: HashMap<u64, Vec<(u64, String)>> = HashMap::new();
    let mut rows: HashMap<(u64, u64), Vec<Entry>> = HashMap::new();
    for (key, value) in &data.entries {
        let Some(p) = prefix(key) else { continue };
        let rest = &key[p.len..];
        if p.store == 0 && p.index == 0 {
            if rest.first() == Some(&OBJECT_STORE_META) {
                let mut q = 1;
                if let Some(store) = varint64(rest, &mut q) {
                    if rest.get(q) == Some(&STORE_NAME) && q + 1 == rest.len() {
                        stores.entry(p.database).or_default().push((store, utf16_be(value)));
                    }
                }
            }
        } else if p.store != 0 && p.index == OBJECT_STORE_DATA {
            rows.entry((p.database, p.store)).or_default().push((rest, value.as_slice()));
        }
    }

    let mut tables = HashMap::new();
    for (database, name) in ids {
        // Termius's databases hold one store each, not always named after
        // the database: take the first.
        let first = stores
            .get(&database)
            .and_then(|s| s.iter().map(|(id, _)| *id).min())
            .or_else(|| rows.keys().filter(|(db, _)| *db == database).map(|(_, store)| *store).min());
        let mut records = Vec::new();
        if let Some(store) = first {
            for (key, value) in rows.get(&(database, store)).map(Vec::as_slice).unwrap_or_default() {
                match record_value(value) {
                    Ok(value) => records.push(Record { key: record_key(key), value }),
                    Err(_) => damaged = true,
                }
            }
        }
        // In key order, as IndexedDB itself hands records out (LevelDB's
        // entries come here in no order): Termius's local ids, the order
        // things were made in.
        records.sort_by(|a, b| a.key.order(&b.key));
        tables.insert(name, records);
    }
    Ok(Databases { tables, damaged })
}

/// A record's key (after the prefix) and value, as LevelDB has them.
type Entry<'a> = (&'a [u8], &'a [u8]);

struct Prefix {
    database: u64,
    store: u64,
    index: u64,
    len: usize,
}

/// The `KeyPrefix` every key starts with: a byte with the three numbers'
/// lengths, then the numbers, little-endian.
fn prefix(key: &[u8]) -> Option<Prefix> {
    let first = *key.first()?;
    let db_len = ((first >> 5) & 7) as usize + 1;
    let store_len = ((first >> 2) & 7) as usize + 1;
    let index_len = (first & 3) as usize + 1;
    let len = 1 + db_len + store_len + index_len;
    let bytes = key.get(1..len)?;
    let le = |b: &[u8]| b.iter().rev().fold(0u64, |acc, &x| (acc << 8) | u64::from(x));
    Some(Prefix {
        database: le(&bytes[..db_len]),
        store: le(&bytes[db_len..db_len + store_len]),
        index: le(&bytes[db_len + store_len..]),
        len,
    })
}

/// A `DatabaseNameKey`'s origin and name (after the prefix and its type byte).
fn database_name_key(rest: &[u8]) -> Option<(String, String)> {
    let mut p = 0;
    let origin = string_with_length(rest, &mut p)?;
    let name = string_with_length(rest, &mut p)?;
    Some((origin, name))
}

/// `EncodeStringWithLength`: a varint count of UTF-16 units, then the units
/// big-endian.
fn string_with_length(data: &[u8], p: &mut usize) -> Option<String> {
    let units = varint64(data, p)? as usize;
    let end = p.checked_add(units.checked_mul(2)?)?;
    let s = utf16_be(data.get(*p..end)?);
    *p = end;
    Some(s)
}

fn utf16_be(data: &[u8]) -> String {
    let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
    String::from_utf16_lossy(&units)
}

/// `EncodeInt`: little-endian, as few bytes as it takes.
fn truncated_int(data: &[u8]) -> Option<u64> {
    if data.is_empty() || data.len() > 8 {
        return None;
    }
    Some(data.iter().rev().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

/// An encoded IDB key: a type byte, then the key (a number is a
/// little-endian double, a string a varint count of big-endian UTF-16 units).
fn record_key(data: &[u8]) -> RecordKey {
    match data.first() {
        Some(3) => data
            .get(1..9)
            .and_then(|b| b.try_into().ok())
            .map(|b| RecordKey::Number(f64::from_le_bytes(b)))
            .unwrap_or(RecordKey::Other),
        Some(1) => {
            let mut p = 1;
            string_with_length(data, &mut p).map(RecordKey::String).unwrap_or(RecordKey::Other)
        }
        _ => RecordKey::Other,
    }
}

/// A record's value: the object store's version number, then the
/// serialized value.
fn record_value(data: &[u8]) -> Result<Value, String> {
    let mut p = 0;
    varint64(data, &mut p).ok_or("no value version")?;
    serialized_value(&data[p..], 0)
}

/// Blink's envelope: `0xFF`, its version, the trailer offset from version 21
/// on, then V8's serialization. A large value is compressed with Snappy
/// (version 17 marks that, with a 2 after it) or kept in a separate file (a
/// 1 after it, which Termius's small rows never need).
fn serialized_value(data: &[u8], depth: u32) -> Result<Value, String> {
    if data.first() != Some(&0xff) {
        return Err("not a serialized value".into());
    }
    let mut p = 1;
    let version = varint32(data, &mut p).ok_or("bad Blink version")?;
    if version == 17 {
        match data.get(p) {
            Some(2) if depth == 0 => {
                let inner = snappy_decompress(&data[p + 1..], MAX_VALUE)?;
                return serialized_value(&inner, depth + 1);
            }
            Some(1) => return Err("the value is kept in a separate file".into()),
            _ => {}
        }
    }
    if version >= 21 {
        if data.get(p) != Some(&0xfe) {
            return Err("no Blink trailer offset".into());
        }
        p += 13;
    }
    V8::new(data.get(p..).ok_or("value cut short")?)?.value()
}

/// V8's ValueSerializer format, read into JSON. `undefined` becomes null; a
/// Date its time in ms; buffers, BigInts and regular expressions, which
/// Termius rows don't hold, null.
struct V8<'a> {
    data: &'a [u8],
    p: usize,
    version: u32,
    /// Objects by the number a back-reference (`^`) names them with; `None`
    /// while one is still being read (a reference to it would be a cycle).
    objects: Vec<Option<Value>>,
    depth: u32,
}

impl<'a> V8<'a> {
    fn new(data: &'a [u8]) -> Result<Self, String> {
        let mut v8 = V8 { data, p: 0, version: 0, objects: Vec::new(), depth: 0 };
        if v8.tag()? != 0xff {
            return Err("no V8 version".into());
        }
        v8.version = v8.varint()?;
        Ok(v8)
    }

    fn varint(&mut self) -> Result<u32, String> {
        varint32(self.data, &mut self.p).ok_or_else(|| "bad varint".into())
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.p.checked_add(n).ok_or("bad length")?;
        let out = self.data.get(self.p..end).ok_or("value cut short")?;
        self.p = end;
        Ok(out)
    }

    fn double(&mut self) -> Result<f64, String> {
        let b = self.bytes(8)?;
        Ok(f64::from_le_bytes(b.try_into().map_err(|_| "bad double")?))
    }

    /// The next tag, past padding and the old object-count check.
    fn tag(&mut self) -> Result<u8, String> {
        loop {
            let t = *self.data.get(self.p).ok_or("value cut short")?;
            self.p += 1;
            match t {
                0 => continue,
                b'?' => {
                    self.varint()?;
                }
                _ => return Ok(t),
            }
        }
    }

    fn peek_tag(&mut self) -> Result<u8, String> {
        let at = self.p;
        let t = self.tag();
        self.p = at;
        t
    }

    fn reserve(&mut self) -> usize {
        self.objects.push(None);
        self.objects.len() - 1
    }

    fn fill(&mut self, id: usize, value: &Value) {
        self.objects[id] = Some(value.clone());
    }

    fn value(&mut self) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("value nested too deep".into());
        }
        let v = self.value_inner();
        self.depth -= 1;
        v
    }

    fn value_inner(&mut self) -> Result<Value, String> {
        let tag = self.tag()?;
        Ok(match tag {
            b'_' | b'-' | b'0' => Value::Null,
            b'T' => Value::Bool(true),
            b'F' => Value::Bool(false),
            b'I' => {
                let z = self.varint()?;
                Value::from(i64::from((z >> 1) as i32 ^ -((z & 1) as i32)))
            }
            b'U' => Value::from(self.varint()?),
            b'N' => number(self.double()?),
            b'Z' => {
                self.bigint()?;
                Value::Null
            }
            b'"' => {
                let n = self.varint()? as usize;
                Value::String(self.bytes(n)?.iter().map(|&b| b as char).collect())
            }
            b'c' => {
                let n = self.varint()? as usize;
                let units: Vec<u16> = self.bytes(n)?.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                Value::String(String::from_utf16_lossy(&units))
            }
            b'S' => {
                let n = self.varint()? as usize;
                Value::String(String::from_utf8_lossy(self.bytes(n)?).into_owned())
            }
            b'^' => {
                let id = self.varint()? as usize;
                self.objects.get(id).cloned().flatten().unwrap_or(Value::Null)
            }
            b'o' => {
                let id = self.reserve();
                let mut map = Map::new();
                while self.peek_tag()? != b'{' {
                    let key = property_name(self.value()?);
                    let value = self.value()?;
                    if let Some(key) = key {
                        map.insert(key, value);
                    }
                }
                self.tag()?;
                self.varint()?;
                let v = Value::Object(map);
                self.fill(id, &v);
                v
            }
            b'A' => {
                let id = self.reserve();
                let len = self.varint()? as usize;
                // Each element takes a byte at least.
                if len > self.data.len() - self.p {
                    return Err("array longer than its data".into());
                }
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.value()?);
                }
                self.array_properties(b'$', &mut items)?;
                let v = Value::Array(items);
                self.fill(id, &v);
                v
            }
            b'a' => {
                let id = self.reserve();
                self.varint()?;
                let mut items = Vec::new();
                self.array_properties(b'@', &mut items)?;
                let v = Value::Array(items);
                self.fill(id, &v);
                v
            }
            b'D' => {
                let v = number(self.double()?);
                let id = self.reserve();
                self.fill(id, &v);
                v
            }
            b'y' | b'x' => {
                let v = Value::Bool(tag == b'y');
                let id = self.reserve();
                self.fill(id, &v);
                v
            }
            b'n' => {
                let v = number(self.double()?);
                let id = self.reserve();
                self.fill(id, &v);
                v
            }
            b'z' => {
                self.bigint()?;
                let id = self.reserve();
                self.fill(id, &Value::Null);
                Value::Null
            }
            b's' => {
                let v = self.value()?;
                let id = self.reserve();
                self.fill(id, &v);
                v
            }
            b'R' => {
                let pattern = self.value()?;
                self.varint()?;
                let id = self.reserve();
                self.fill(id, &pattern);
                pattern
            }
            b';' => {
                let id = self.reserve();
                let mut map = Map::new();
                while self.peek_tag()? != b':' {
                    let key = property_name(self.value()?);
                    let value = self.value()?;
                    if let Some(key) = key {
                        map.insert(key, value);
                    }
                }
                self.tag()?;
                self.varint()?;
                let v = Value::Object(map);
                self.fill(id, &v);
                v
            }
            b'\'' => {
                let id = self.reserve();
                let mut items = Vec::new();
                while self.peek_tag()? != b',' {
                    items.push(self.value()?);
                }
                self.tag()?;
                self.varint()?;
                let v = Value::Array(items);
                self.fill(id, &v);
                v
            }
            b'B' | b'~' => {
                let n = self.varint()? as usize;
                if tag == b'~' {
                    self.varint()?;
                }
                self.bytes(n)?;
                let id = self.reserve();
                self.fill(id, &Value::Null);
                // A view onto the buffer may follow (a typed array).
                if self.peek_tag()? == b'V' {
                    self.tag()?;
                    self.varint()?;
                    self.varint()?;
                    self.varint()?;
                    if self.version >= 14 {
                        self.varint()?;
                    }
                    let view = self.reserve();
                    self.fill(view, &Value::Null);
                }
                Value::Null
            }
            other => return Err(format!("unsupported value tag {other:#04x}")),
        })
    }

    /// The named properties after an array's elements, up to `end`, then the
    /// property count and the length. A number names an element: it's set,
    /// within reason for a sparse array.
    fn array_properties(&mut self, end: u8, items: &mut Vec<Value>) -> Result<(), String> {
        while self.peek_tag()? != end {
            let key = self.value()?;
            let value = self.value()?;
            if let Some(i) = key.as_u64().map(|i| i as usize).filter(|i| *i < 100_000) {
                if items.len() <= i {
                    items.resize(i + 1, Value::Null);
                }
                items[i] = value;
            }
        }
        self.tag()?;
        self.varint()?;
        self.varint()?;
        Ok(())
    }

    fn bigint(&mut self) -> Result<(), String> {
        let bitfield = self.varint()?;
        self.bytes((bitfield >> 1) as usize)?;
        Ok(())
    }
}

/// A property key as text: a string, or a whole number (an index).
fn property_name(key: Value) -> Option<String> {
    match key {
        Value::String(s) => Some(s),
        Value::Number(n) => Some(match n.as_i64() {
            Some(i) => i.to_string(),
            None => n.to_string(),
        }),
        _ => None,
    }
}

fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        Value::from(x as i64)
    } else {
        serde_json::Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A V8 value with Blink's version-21 envelope around it.
    fn wrap(v8: &[u8]) -> Vec<u8> {
        let mut out = vec![0xff, 21, 0xfe];
        out.extend([0u8; 12]);
        out.extend([0xff, 15]);
        out.extend_from_slice(v8);
        out
    }

    #[test]
    fn v8_objects_strings_and_numbers() {
        // {a: "x", "b": -3, c: 2.5, d: true, e: undefined, f: null, g: [1, "é"]}
        let mut v = vec![b'o'];
        v.extend([b'"', 1, b'a', b'"', 1, b'x']);
        v.extend([b'"', 1, b'b', b'I', 5]);
        v.extend([b'"', 1, b'c', b'N']);
        v.extend(2.5f64.to_le_bytes());
        v.extend([b'"', 1, b'd', b'T']);
        v.extend([b'"', 1, b'e', b'_']);
        v.extend([b'"', 1, b'f', b'0']);
        v.extend([b'"', 1, b'g', b'A', 2, b'I', 2, 0, b'c', 2, 0xe9, 0x00, b'$', 0, 2]);
        v.extend([b'{', 7]);
        assert_eq!(
            serialized_value(&wrap(&v), 0).unwrap(),
            json!({"a": "x", "b": -3, "c": 2.5, "d": true, "e": null, "f": null, "g": [1, "é"]})
        );
    }

    #[test]
    fn v8_back_references_dates_and_numeric_keys() {
        // {r: {id: 5}, s: <the same object>, t: Date(1000), 7: "seven"}
        let mut v = vec![b'o'];
        v.extend([b'"', 1, b'r', b'o', b'"', 2, b'i', b'd', b'U', 5, b'{', 1]);
        v.extend([b'"', 1, b's', b'^', 1]);
        v.extend([b'"', 1, b't', b'D']);
        v.extend(1000f64.to_le_bytes());
        v.extend([b'I', 14, b'"', 5]);
        v.extend(*b"seven");
        v.extend([b'{', 4]);
        assert_eq!(
            serialized_value(&wrap(&v), 0).unwrap(),
            json!({"r": {"id": 5}, "s": {"id": 5}, "t": 1000, "7": "seven"})
        );
    }

    #[test]
    fn values_compressed_with_snappy_unwrap() {
        // Blink 17 + 2: the real envelope, Snappy-compressed (here as one literal).
        let inner = wrap(&[b'"', 2, b'o', b'k']);
        let mut snappy = vec![inner.len() as u8, ((inner.len() - 1) as u8) << 2];
        snappy.extend(&inner);
        let mut outer = vec![0xff, 17, 2];
        outer.extend(snappy);
        assert_eq!(serialized_value(&outer, 0).unwrap(), json!("ok"));
        // Kept in a separate file: not read.
        assert!(serialized_value(&[0xff, 17, 1, 5, 0], 0).is_err());
    }

    #[test]
    fn bad_values_are_refused_not_panicked_on() {
        for bad in [
            vec![],
            vec![0xff],
            wrap(&[b'o', b'"', 9, b'a']),
            wrap(&[b'A', 200]),
            wrap(&[b'\\', 1]),
            wrap(&[b'c', 3, 0x41]),
        ] {
            assert!(serialized_value(&bad, 0).is_err(), "{bad:?}");
        }
        let deep = wrap(&[b'A', 1].repeat(200));
        assert!(serialized_value(&deep, 0).is_err(), "too deep");
    }

    #[test]
    fn records_sort_as_indexeddb_orders_keys() {
        let mut keys = vec![
            RecordKey::String("b".into()),
            RecordKey::Number(10.0),
            RecordKey::Other,
            RecordKey::Number(2.0),
            RecordKey::String("a".into()),
        ];
        keys.sort_by(|x, y| x.order(y));
        assert_eq!(
            keys,
            vec![
                RecordKey::Number(2.0),
                RecordKey::Number(10.0),
                RecordKey::String("a".into()),
                RecordKey::String("b".into()),
                RecordKey::Other,
            ]
        );
    }

    #[test]
    fn key_prefixes_and_record_keys() {
        // Database 1, store 2, index 1, each one byte.
        let p = prefix(&[0, 1, 2, 1, 3]).unwrap();
        assert_eq!((p.database, p.store, p.index, p.len), (1, 2, 1, 4));
        // A two-byte database number (0x0102).
        let p = prefix(&[1 << 5, 2, 1, 0, 0]).unwrap();
        assert_eq!((p.database, p.store, p.index), (0x0102, 0, 0));
        assert!(prefix(&[0, 1]).is_none());
        let mut number = vec![3];
        number.extend(145f64.to_le_bytes());
        assert_eq!(record_key(&number), RecordKey::Number(145.0));
        assert_eq!(record_key(&[1, 2, 0, b'h', 0, b'i']), RecordKey::String("hi".into()));
    }
}

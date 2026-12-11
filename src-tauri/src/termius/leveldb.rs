//! Reading a LevelDB folder, read only, as far as a Chromium IndexedDB needs:
//! Termius keeps its hosts in one (see mod.rs).
//!
//! The newest entry of a key wins, by sequence number, and a deletion hides
//! the older values. The MANIFEST says which table files and logs still make
//! up the database: tables a compaction left behind (they can hold values
//! deleted since) are not read. Nothing is written or locked, so the app that
//! owns the folder may be running. A record it is still writing (the torn end
//! of a log) is left out, as LevelDB itself does on its next start.
//!
//! Formats: leveldb's doc/log_format.md, doc/table_format.md and
//! db/version_edit.cc, db/write_batch.cc.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The most of one file that is read, and of all of them together. A Termius
/// database is a few MB.
const MAX_FILE: u64 = 256 << 20;
const MAX_TOTAL: u64 = 1 << 30;
/// The largest block a table may hold once decompressed (LevelDB writes
/// 4 KiB ones; a single big value makes one larger).
const MAX_BLOCK: usize = 64 << 20;

const LOG_BLOCK: usize = 32 * 1024;
const LOG_HEADER: usize = 7;
const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const FOOTER: usize = 48;
const BLOCK_TRAILER: usize = 5;

/// The live entries of a database, the ones `read`'s filter kept.
pub(super) struct Snapshot {
    pub entries: HashMap<Vec<u8>, Vec<u8>>,
    /// A block or record couldn't be read: what could be read is kept.
    pub damaged: bool,
}

/// The newest entry seen so far for a key: a value, or a deletion (`None`).
struct Newest {
    seq: u64,
    value: Option<Vec<u8>>,
}

enum Failure {
    /// A file the MANIFEST names is gone: a compaction ran between reading
    /// the MANIFEST and opening it. Reading again sees the new set.
    Moved(String),
    Fatal(String),
}

/// The live value of every key `keep` accepts.
pub(super) fn read(dir: &Path, keep: &dyn Fn(&[u8]) -> bool) -> Result<Snapshot, String> {
    let mut last = String::new();
    for _ in 0..3 {
        match read_once(dir, keep) {
            Ok(snapshot) => return Ok(snapshot),
            Err(Failure::Moved(e)) => last = e,
            Err(Failure::Fatal(e)) => return Err(e),
        }
    }
    Err(last)
}

fn read_once(dir: &Path, keep: &dyn Fn(&[u8]) -> bool) -> Result<Snapshot, Failure> {
    let files = live_files(dir)?;
    let mut newest: HashMap<Vec<u8>, Newest> = HashMap::new();
    let mut damaged = false;
    let mut total: u64 = 0;
    let mut put = |key: &[u8], seq: u64, value: Option<&[u8]>| {
        if !keep(key) {
            return;
        }
        match newest.get_mut(key) {
            Some(old) if old.seq >= seq => {}
            Some(old) => {
                old.seq = seq;
                old.value = value.map(<[u8]>::to_vec);
            }
            None => {
                newest.insert(key.to_vec(), Newest { seq, value: value.map(<[u8]>::to_vec) });
            }
        }
    };
    for path in &files.tables {
        let data = read_file(path, &mut total, true)?;
        if read_table(&data, &mut damaged, &mut |internal, value| {
            if let Some((key, seq, kind)) = split_internal_key(internal) {
                match kind {
                    1 => put(key, seq, Some(value)),
                    0 => put(key, seq, None),
                    _ => {}
                }
            }
        })
        .is_err()
        {
            damaged = true;
        }
    }
    for path in &files.logs {
        let data = read_file(path, &mut total, false)?;
        for record in log_records(&data, &mut damaged) {
            if apply_batch(&record, &mut put).is_none() {
                damaged = true;
            }
        }
    }
    let entries = newest
        .into_iter()
        .filter_map(|(key, n)| n.value.map(|value| (key, value)))
        .collect();
    Ok(Snapshot { entries, damaged })
}

/// A file's bytes. A table the MANIFEST names that is gone means a compaction
/// moved on; a missing log just has nothing in it any more.
fn read_file(path: &Path, total: &mut u64, table: bool) -> Result<Vec<u8>, Failure> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && table => {
            return Err(Failure::Moved(format!("{} is gone", path.display())));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Failure::Fatal(format!("{} can't be read: {e}", path.display()))),
    };
    if !meta.is_file() {
        return Err(Failure::Fatal(format!("{} isn't a file", path.display())));
    }
    *total += meta.len();
    if meta.len() > MAX_FILE || *total > MAX_TOTAL {
        return Err(Failure::Fatal("the database is too big to read".into()));
    }
    std::fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound if table => Failure::Moved(format!("{} is gone", path.display())),
        _ => Failure::Fatal(format!("{} can't be read: {e}", path.display())),
    })
}

struct Files {
    tables: Vec<PathBuf>,
    logs: Vec<PathBuf>,
}

/// The table files and logs that make up the database now, from the MANIFEST
/// that CURRENT names. A MANIFEST that can't be read leaves every table and
/// log in the folder: the newest sequence number still wins, only a value a
/// later compaction dropped could come back.
fn live_files(dir: &Path) -> Result<Files, Failure> {
    let current = std::fs::read_to_string(dir.join("CURRENT"))
        .map_err(|e| Failure::Fatal(format!("{} isn't a LevelDB folder: {e}", dir.display())))?;
    let manifest_name = current.trim();
    let listing: Vec<(u64, String)> = std::fs::read_dir(dir)
        .map_err(|e| Failure::Fatal(format!("{} can't be listed: {e}", dir.display())))?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let (number, ext) = name.split_once('.')?;
            let number = number.parse::<u64>().ok()?;
            matches!(ext, "ldb" | "sst" | "log").then(|| (number, name))
        })
        .collect();
    let manifest = (manifest_name.starts_with("MANIFEST-") && !manifest_name.contains(['/', '\\']))
        .then(|| std::fs::read(dir.join(manifest_name)).ok())
        .flatten()
        .and_then(|data| parse_manifest(&data));
    let mut files = Files { tables: Vec::new(), logs: Vec::new() };
    match manifest {
        Some(m) => {
            let mut numbers: Vec<u64> = m.tables.iter().copied().collect();
            numbers.sort_unstable();
            for number in numbers {
                let found = listing
                    .iter()
                    .find(|(n, name)| *n == number && (name.ends_with(".ldb") || name.ends_with(".sst")));
                match found {
                    Some((_, name)) => files.tables.push(dir.join(name)),
                    None => return Err(Failure::Moved(format!("table {number} is gone"))),
                }
            }
            let mut logs: Vec<&(u64, String)> = listing
                .iter()
                .filter(|(n, name)| {
                    name.ends_with(".log") && (*n >= m.log_number || (m.prev_log_number != 0 && *n == m.prev_log_number))
                })
                .collect();
            logs.sort_unstable();
            files.logs = logs.into_iter().map(|(_, name)| dir.join(name)).collect();
        }
        None => {
            let mut all = listing;
            all.sort_unstable();
            for (_, name) in all {
                if name.ends_with(".log") {
                    files.logs.push(dir.join(name));
                } else {
                    files.tables.push(dir.join(name));
                }
            }
        }
    }
    Ok(files)
}

struct Manifest {
    tables: HashSet<u64>,
    log_number: u64,
    prev_log_number: u64,
}

/// The MANIFEST's version edits, applied in order. `None` when one can't be
/// read: the file set it ends with would be a guess.
fn parse_manifest(data: &[u8]) -> Option<Manifest> {
    let mut damaged = false;
    let mut files: HashSet<(u32, u64)> = HashSet::new();
    let mut log_number = 0;
    let mut prev_log_number = 0;
    let mut any = false;
    for record in log_records(data, &mut damaged) {
        any = true;
        let mut p = 0;
        while p < record.len() {
            match varint32(&record, &mut p)? {
                1 => {
                    length_prefixed(&record, &mut p)?;
                }
                2 => log_number = varint64(&record, &mut p)?,
                3 | 4 => {
                    varint64(&record, &mut p)?;
                }
                5 => {
                    varint32(&record, &mut p)?;
                    length_prefixed(&record, &mut p)?;
                }
                6 => {
                    let level = varint32(&record, &mut p)?;
                    let number = varint64(&record, &mut p)?;
                    files.remove(&(level, number));
                }
                7 => {
                    let level = varint32(&record, &mut p)?;
                    let number = varint64(&record, &mut p)?;
                    varint64(&record, &mut p)?;
                    length_prefixed(&record, &mut p)?;
                    length_prefixed(&record, &mut p)?;
                    files.insert((level, number));
                }
                9 => prev_log_number = varint64(&record, &mut p)?,
                _ => return None,
            }
        }
    }
    (any && !damaged).then(|| Manifest {
        tables: files.into_iter().map(|(_, number)| number).collect(),
        log_number,
        prev_log_number,
    })
}

/// The records of a file in LevelDB's log format (a .log, or the MANIFEST).
/// A record with a bad checksum is dropped with the rest of its block, as
/// LevelDB's own reader does; one cut off at the end of the file is still
/// being written and is left out without counting as damage.
fn log_records(data: &[u8], damaged: &mut bool) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut pending: Option<Vec<u8>> = None;
    let mut block_start = 0;
    while block_start < data.len() {
        let block = &data[block_start..data.len().min(block_start + LOG_BLOCK)];
        let at_end = block_start + block.len() == data.len();
        let mut pos = 0;
        while pos + LOG_HEADER <= block.len() {
            let crc = u32::from_le_bytes([block[pos], block[pos + 1], block[pos + 2], block[pos + 3]]);
            let length = u16::from_le_bytes([block[pos + 4], block[pos + 5]]) as usize;
            let kind = block[pos + 6];
            if kind == 0 && length == 0 {
                // Zeroes: the rest of the block was never written.
                break;
            }
            let end = pos + LOG_HEADER + length;
            if end > block.len() {
                if !at_end {
                    *damaged = true;
                }
                pending = None;
                break;
            }
            let payload = &block[pos + LOG_HEADER..end];
            if unmask(crc) != crc32c(&[&[kind], payload]) {
                if !(at_end && end == block.len()) {
                    *damaged = true;
                }
                pending = None;
                break;
            }
            match kind {
                1 => {
                    if pending.take().is_some() {
                        *damaged = true;
                    }
                    out.push(payload.to_vec());
                }
                2 => {
                    if pending.replace(payload.to_vec()).is_some() {
                        *damaged = true;
                    }
                }
                3 => match pending.as_mut() {
                    Some(p) => p.extend_from_slice(payload),
                    None => *damaged = true,
                },
                4 => match pending.take() {
                    Some(mut p) => {
                        p.extend_from_slice(payload);
                        out.push(p);
                    }
                    None => *damaged = true,
                },
                _ => {
                    *damaged = true;
                    pending = None;
                    break;
                }
            }
            pos = end;
        }
        block_start += LOG_BLOCK;
    }
    out
}

/// Where an entry goes: its key, sequence number and value (`None`: a deletion).
type Put<'a> = dyn FnMut(&[u8], u64, Option<&[u8]>) + 'a;

/// One write batch from a log: its puts and deletions, numbered on from the
/// batch's sequence number. `None` when it's cut short.
fn apply_batch(record: &[u8], put: &mut Put<'_>) -> Option<()> {
    let header = record.get(..12)?;
    let seq = u64::from_le_bytes(header[..8].try_into().ok()?);
    let count = u32::from_le_bytes(header[8..12].try_into().ok()?);
    let mut p = 12;
    for i in 0..count {
        let kind = *record.get(p)?;
        p += 1;
        let key = length_prefixed(record, &mut p)?;
        match kind {
            1 => {
                let value = length_prefixed(record, &mut p)?;
                put(key, seq.wrapping_add(i as u64), Some(value));
            }
            0 => put(key, seq.wrapping_add(i as u64), None),
            _ => return None,
        }
    }
    Some(())
}

/// An internal key's user key, sequence number and kind (1 a value, 0 a
/// deletion).
fn split_internal_key(internal: &[u8]) -> Option<(&[u8], u64, u8)> {
    let split = internal.len().checked_sub(8)?;
    let tag = u64::from_le_bytes(internal[split..].try_into().ok()?);
    Some((&internal[..split], tag >> 8, (tag & 0xff) as u8))
}

/// Every entry of a table file, through its index block. A data block that
/// can't be read is skipped and counted as damage.
fn read_table(data: &[u8], damaged: &mut bool, sink: &mut dyn FnMut(&[u8], &[u8])) -> Result<(), String> {
    let footer_at = data.len().checked_sub(FOOTER).ok_or("too short for a table")?;
    let footer = &data[footer_at..];
    if u64::from_le_bytes(footer[40..48].try_into().map_err(|_| "bad footer")?) != TABLE_MAGIC {
        return Err("not a table file".into());
    }
    let mut p = 0;
    // The metaindex block (filters) isn't needed.
    varint64(footer, &mut p).ok_or("bad footer")?;
    varint64(footer, &mut p).ok_or("bad footer")?;
    let index_offset = varint64(footer, &mut p).ok_or("bad footer")?;
    let index_size = varint64(footer, &mut p).ok_or("bad footer")?;
    let index = read_block(data, index_offset, index_size)?;
    let mut handles = Vec::new();
    block_entries(&index, &mut |_, handle| {
        let mut q = 0;
        if let (Some(offset), Some(size)) = (varint64(handle, &mut q), varint64(handle, &mut q)) {
            handles.push((offset, size));
        }
    })?;
    for (offset, size) in handles {
        match read_block(data, offset, size) {
            Ok(block) => {
                if block_entries(&block, sink).is_err() {
                    *damaged = true;
                }
            }
            Err(_) => *damaged = true,
        }
    }
    Ok(())
}

/// A block's contents, checksum checked and decompressed.
fn read_block(data: &[u8], offset: u64, size: u64) -> Result<Vec<u8>, String> {
    let start = usize::try_from(offset).map_err(|_| "bad block handle")?;
    let size = usize::try_from(size).map_err(|_| "bad block handle")?;
    let end = start.checked_add(size).ok_or("bad block handle")?;
    let trailer_end = end.checked_add(BLOCK_TRAILER).ok_or("bad block handle")?;
    if trailer_end > data.len() {
        return Err("block past the end of the file".into());
    }
    let contents = &data[start..end];
    let kind = data[end];
    let crc = u32::from_le_bytes(data[end + 1..trailer_end].try_into().map_err(|_| "bad block")?);
    if unmask(crc) != crc32c(&[contents, &[kind]]) {
        return Err("block checksum mismatch".into());
    }
    match kind {
        0 => Ok(contents.to_vec()),
        1 => snappy_decompress(contents, MAX_BLOCK),
        2 => {
            let out = zstd::stream::decode_all(contents).map_err(|e| format!("zstd block: {e}"))?;
            if out.len() > MAX_BLOCK {
                return Err("block too large".into());
            }
            Ok(out)
        }
        other => Err(format!("unknown block compression {other}")),
    }
}

/// The key/value entries of a block, keys rebuilt from their shared prefixes.
fn block_entries(block: &[u8], sink: &mut dyn FnMut(&[u8], &[u8])) -> Result<(), String> {
    let n = block.len().checked_sub(4).ok_or("block too short")?;
    let restarts = u32::from_le_bytes(block[n..].try_into().map_err(|_| "bad block")?) as usize;
    let limit = restarts
        .checked_mul(4)
        .and_then(|r| n.checked_sub(r))
        .ok_or("bad restart count")?;
    let mut key: Vec<u8> = Vec::new();
    let mut p = 0;
    while p < limit {
        let shared = varint32(block, &mut p).ok_or("bad entry")? as usize;
        let unshared = varint32(block, &mut p).ok_or("bad entry")? as usize;
        let value_len = varint32(block, &mut p).ok_or("bad entry")? as usize;
        if shared > key.len() {
            return Err("bad shared key length".into());
        }
        let key_end = p.checked_add(unshared).ok_or("bad entry")?;
        let value_end = key_end.checked_add(value_len).ok_or("bad entry")?;
        if value_end > limit {
            return Err("entry past the end of the block".into());
        }
        key.truncate(shared);
        key.extend_from_slice(&block[p..key_end]);
        sink(&key, &block[key_end..value_end]);
        p = value_end;
    }
    Ok(())
}

/// Snappy's raw format (what LevelDB compresses a block with), at most `max`
/// bytes out.
pub(super) fn snappy_decompress(src: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let mut p = 0;
    let length = varint32(src, &mut p).ok_or("bad snappy length")? as usize;
    if length > max {
        return Err("snappy data too large".into());
    }
    let mut out: Vec<u8> = Vec::with_capacity(length);
    while p < src.len() {
        let tag = src[p];
        p += 1;
        let (len, offset) = match tag & 3 {
            0 => {
                let mut len = (tag >> 2) as usize;
                if len >= 60 {
                    let extra = len - 59;
                    let bytes = src.get(p..p + extra).ok_or("snappy literal cut short")?;
                    len = bytes.iter().rev().fold(0usize, |acc, &b| (acc << 8) | b as usize);
                    p += extra;
                }
                let len = len + 1;
                let literal = src.get(p..p.checked_add(len).ok_or("bad snappy literal")?).ok_or("snappy literal cut short")?;
                if out.len() + len > length {
                    return Err("snappy data longer than stated".into());
                }
                out.extend_from_slice(literal);
                p += len;
                continue;
            }
            1 => {
                let next = *src.get(p).ok_or("snappy copy cut short")? as usize;
                p += 1;
                (4 + ((tag >> 2) & 7) as usize, (((tag >> 5) as usize) << 8) | next)
            }
            2 => {
                let b = src.get(p..p + 2).ok_or("snappy copy cut short")?;
                p += 2;
                (1 + (tag >> 2) as usize, u16::from_le_bytes([b[0], b[1]]) as usize)
            }
            _ => {
                let b = src.get(p..p + 4).ok_or("snappy copy cut short")?;
                p += 4;
                (1 + (tag >> 2) as usize, u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            }
        };
        if offset == 0 || offset > out.len() {
            return Err("bad snappy copy offset".into());
        }
        if out.len() + len > length {
            return Err("snappy data longer than stated".into());
        }
        // Byte by byte: a copy may overlap what it writes (a run).
        let from = out.len() - offset;
        for i in 0..len {
            let b = out[from + i];
            out.push(b);
        }
    }
    if out.len() != length {
        return Err("snappy data shorter than stated".into());
    }
    Ok(out)
}

pub(super) fn varint64(data: &[u8], p: &mut usize) -> Option<u64> {
    let mut value: u64 = 0;
    for shift in (0..64).step_by(7) {
        let b = *data.get(*p)?;
        *p += 1;
        value |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

pub(super) fn varint32(data: &[u8], p: &mut usize) -> Option<u32> {
    let value = varint64(data, p)?;
    u32::try_from(value).ok()
}

fn length_prefixed<'a>(data: &'a [u8], p: &mut usize) -> Option<&'a [u8]> {
    let len = varint32(data, p)? as usize;
    let end = p.checked_add(len)?;
    let out = data.get(*p..end)?;
    *p = end;
    Some(out)
}

const fn crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82f6_3b78 } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32C: [u32; 256] = crc32c_table();

/// CRC-32C (Castagnoli) of the parts one after another.
fn crc32c(parts: &[&[u8]]) -> u32 {
    let mut c = !0u32;
    for part in parts {
        for &b in *part {
            c = CRC32C[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
        }
    }
    !c
}

/// LevelDB stores a checksum rotated and offset ("masked"), so that the
/// checksum of data that holds checksums isn't easy to forge by accident.
fn unmask(masked: u32) -> u32 {
    let rot = masked.wrapping_sub(0xa282_ead8);
    rot.rotate_left(15)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn mask(crc: u32) -> u32 {
        crc.rotate_right(15).wrapping_add(0xa282_ead8)
    }

    #[test]
    fn crc32c_matches_the_standard_check_value() {
        assert_eq!(crc32c(&[b"123456789"]), 0xe306_9283);
        assert_eq!(crc32c(&[b"1234", b"56789"]), 0xe306_9283);
        for crc in [0u32, 1, 0xdead_beef, u32::MAX] {
            assert_eq!(unmask(mask(crc)), crc);
        }
    }

    #[test]
    fn snappy_literals_copies_and_runs() {
        // "abcabcabca": literal "abc", then a 7-byte copy from 3 back (a run).
        let data = [10, 0b0000_1000, b'a', b'b', b'c', 0b0000_1101, 3];
        assert_eq!(snappy_decompress(&data, 100).unwrap(), b"abcabcabca");
        // A long literal with its length in one extra byte (tag 60 << 2).
        let mut long = vec![70, 60 << 2, 69];
        long.extend(std::iter::repeat_n(b'x', 70));
        assert_eq!(snappy_decompress(&long, 100).unwrap(), vec![b'x'; 70]);
        // Two-byte offset copy.
        let two = [6, 0b0000_1000, b'x', b'y', b'z', (2 << 2) | 2, 3, 0];
        assert_eq!(snappy_decompress(&two, 100).unwrap(), b"xyzxyz");
    }

    #[test]
    fn snappy_refuses_bad_input() {
        assert!(snappy_decompress(&[5, 0b0000_1101, 3], 100).is_err(), "copy before any output");
        assert!(snappy_decompress(&[3, 0b0000_1000, b'a'], 100).is_err(), "literal cut short");
        assert!(snappy_decompress(&[200, 1], 100).is_err(), "more than allowed");
        assert!(snappy_decompress(&[4, 0b0000_0100, b'a', b'b'], 100).is_err(), "shorter than stated");
        assert!(snappy_decompress(&[], 100).is_err());
    }

    /// A log record as LevelDB writes it.
    pub(crate) fn log_record(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = mask(crc32c(&[&[kind], payload])).to_le_bytes().to_vec();
        out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        out.push(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn log_records_join_fragments_and_skip_damage() {
        let mut data = log_record(1, b"one");
        data.extend(log_record(2, b"tw"));
        data.extend(log_record(3, b"o-"));
        data.extend(log_record(4, b"two"));
        let mut damaged = false;
        assert_eq!(log_records(&data, &mut damaged), vec![b"one".to_vec(), b"two-two".to_vec()]);
        assert!(!damaged);

        // A torn last record is still being written: left out, not damage.
        let mut torn = log_record(1, b"one");
        let mut cut = log_record(1, b"being written");
        cut.truncate(cut.len() - 4);
        torn.extend(cut);
        let mut damaged = false;
        assert_eq!(log_records(&torn, &mut damaged), vec![b"one".to_vec()]);
        assert!(!damaged);

        // A bad checksum in the middle is damage; the next block is read.
        let mut bad = log_record(1, b"one");
        bad[LOG_HEADER] ^= 1;
        bad.resize(LOG_BLOCK, 0);
        bad.extend(log_record(1, b"next block"));
        let mut damaged = false;
        assert_eq!(log_records(&bad, &mut damaged), vec![b"next block".to_vec()]);
        assert!(damaged);
    }

    fn put_varint(out: &mut Vec<u8>, mut x: u64) {
        while x >= 0x80 {
            out.push((x as u8) | 0x80);
            x >>= 7;
        }
        out.push(x as u8);
    }

    fn put_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
        put_varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    fn internal_key(key: &[u8], seq: u64, value: bool) -> Vec<u8> {
        let mut k = key.to_vec();
        k.extend(((seq << 8) | u64::from(value)).to_le_bytes());
        k
    }

    /// A table file as LevelDB lays one out (uncompressed): the entries in
    /// one data block, an empty metaindex, an index block, the footer.
    fn table(entries: &[(&[u8], u64, &[u8])]) -> Vec<u8> {
        fn block(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
            let mut b = Vec::new();
            for (k, v) in entries {
                put_varint(&mut b, 0);
                put_varint(&mut b, k.len() as u64);
                put_varint(&mut b, v.len() as u64);
                b.extend_from_slice(k);
                b.extend_from_slice(v);
            }
            b.extend(0u32.to_le_bytes());
            b.extend(1u32.to_le_bytes());
            b
        }
        fn write(out: &mut Vec<u8>, contents: &[u8]) -> (u64, u64) {
            let at = (out.len() as u64, contents.len() as u64);
            out.extend_from_slice(contents);
            out.push(0);
            out.extend(mask(crc32c(&[contents, &[0]])).to_le_bytes());
            at
        }
        let data: Vec<(Vec<u8>, Vec<u8>)> = entries.iter().map(|(k, seq, v)| (internal_key(k, *seq, true), v.to_vec())).collect();
        let mut out = Vec::new();
        let (data_at, data_size) = write(&mut out, &block(&data));
        let (meta_at, meta_size) = write(&mut out, &block(&[]));
        let mut handle = Vec::new();
        put_varint(&mut handle, data_at);
        put_varint(&mut handle, data_size);
        let (index_at, index_size) = write(&mut out, &block(&[(data.last().unwrap().0.clone(), handle)]));
        let mut footer = Vec::new();
        for x in [meta_at, meta_size, index_at, index_size] {
            put_varint(&mut footer, x);
        }
        footer.resize(40, 0);
        footer.extend(TABLE_MAGIC.to_le_bytes());
        out.extend(footer);
        out
    }

    /// A compaction wrote table 6 from table 3 and a deletion, dropping the
    /// deleted key; the app closed before table 3 was removed. Only what the
    /// MANIFEST names is read, so the deleted key stays deleted.
    #[test]
    fn tables_a_compaction_left_behind_are_not_read() {
        let dir = std::env::temp_dir().join(format!("submarine-leveldb-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("000003.ldb"), table(&[(b"gone", 1, b"old")])).unwrap();
        let live = table(&[(b"kept", 3, b"yes")]);
        let mut edit = Vec::new();
        put_varint(&mut edit, 2);
        put_varint(&mut edit, 9);
        put_varint(&mut edit, 7);
        put_varint(&mut edit, 1);
        put_varint(&mut edit, 6);
        put_varint(&mut edit, live.len() as u64);
        put_prefixed(&mut edit, &internal_key(b"kept", 3, true));
        put_prefixed(&mut edit, &internal_key(b"kept", 3, true));
        std::fs::write(dir.join("000006.ldb"), live).unwrap();
        std::fs::write(dir.join("CURRENT"), "MANIFEST-000002\n").unwrap();
        std::fs::write(dir.join("MANIFEST-000002"), log_record(1, &edit)).unwrap();
        let mut batch = 10u64.to_le_bytes().to_vec();
        batch.extend(1u32.to_le_bytes());
        batch.push(1);
        put_prefixed(&mut batch, b"fresh");
        put_prefixed(&mut batch, b"1");
        std::fs::write(dir.join("000009.log"), log_record(1, &batch)).unwrap();
        // An older log (before the MANIFEST's log number) is in the tables already.
        std::fs::write(dir.join("000004.log"), log_record(1, &{
            let mut b = 2u64.to_le_bytes().to_vec();
            b.extend(1u32.to_le_bytes());
            b.push(1);
            put_prefixed(&mut b, b"gone");
            put_prefixed(&mut b, b"older");
            b
        }))
        .unwrap();

        let read_all = || {
            let s = read(&dir, &|_| true).unwrap();
            let mut got: Vec<(String, String)> = s
                .entries
                .iter()
                .map(|(k, v)| (String::from_utf8_lossy(k).into_owned(), String::from_utf8_lossy(v).into_owned()))
                .collect();
            got.sort();
            got
        };
        assert_eq!(read_all(), vec![("fresh".into(), "1".into()), ("kept".into(), "yes".into())]);
        // Without a MANIFEST to go by, everything in the folder is read and
        // the deleted key comes back: why the MANIFEST is read.
        std::fs::write(dir.join("MANIFEST-000002"), b"garbage").unwrap();
        assert!(read_all().iter().any(|(k, _)| k == "gone"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn batches_number_their_entries_and_deletions_hide_values() {
        let mut batch = 7u64.to_le_bytes().to_vec();
        batch.extend(2u32.to_le_bytes());
        batch.extend([1, 1, b'k', 1, b'v']);
        batch.extend([0, 1, b'k']);
        let mut seen = Vec::new();
        apply_batch(&batch, &mut |k, seq, v| seen.push((k.to_vec(), seq, v.map(<[u8]>::to_vec)))).unwrap();
        assert_eq!(seen, vec![(b"k".to_vec(), 7, Some(b"v".to_vec())), (b"k".to_vec(), 8, None)]);
        assert!(apply_batch(&batch[..batch.len() - 1], &mut |_, _, _| {}).is_none(), "cut short");
    }
}

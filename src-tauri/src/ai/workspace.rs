//! The workspace folder: one folder on the user's own computer that a chat
//! may use, picked in the chat's options (desktop only). The assistant lists,
//! reads and writes files in it, and copies files between it and a server.
//!
//! Every path is relative to the folder and checked here, name by name: no
//! `..`, no absolute path, no drive, no link or junction on the way, no
//! device name, no alternate data stream, no name Windows would read as
//! another one. A write goes to a new file beside its target and is then
//! renamed over it: it never writes through a link or a hard link, and a
//! reader never sees half a file.

use super::files::{self, Stamp};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const LIST: &str = "workspace_list";
pub const READ: &str = "workspace_read";
pub const WRITE: &str = "workspace_write";
/// From a server into the workspace.
pub const FETCH: &str = "copy_to_workspace";
/// From the workspace to a server.
pub const SEND: &str = "copy_from_workspace";
pub const NAMES: [&str; 5] = [LIST, READ, WRITE, FETCH, SEND];

/// What a copy moves at a time, either way. A copy has no size limit: it is
/// streamed, and Stop ends it between two pieces.
pub const PIECE: usize = 256 * 1024;
const MAX_REL: usize = 1024;
const MAX_NAME: usize = 255;
const MAX_DEPTH: usize = 32;

/// The prefix of a workspace file's key in the chat's file states. A server
/// path starts with `/`, and a member's key with its uuid, so none of them
/// starts with this.
pub const KEY_PREFIX: &str = "workspace\n";

pub const NONE_SHARED: &str = "no folder on the user's computer is shared with this chat now; ask the user to pick one in the chat's options";
pub const LINKED: &str = "that path goes through a link or a junction; the workspace tools don't follow links";
pub const APPEARED: &str = "a file appeared at that path meanwhile; read it first";

pub fn is_tool(name: &str) -> bool {
    NAMES.contains(&name)
}

/// The chat's tool list has the workspace tools.
pub fn in_list(tools: &Value) -> bool {
    has(tools, LIST)
}

/// The chat's tool list has the tool `name`.
pub fn has(tools: &Value, name: &str) -> bool {
    tools.as_array().is_some_and(|l| l.iter().any(|t| t["name"] == name))
}

/// What kind of chat the workspace tools are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatKind {
    /// No server: listing, reading and writing only (a copy needs a server).
    Plain,
    /// One server.
    One,
    /// Several servers: the copy tools take `server`.
    Multi,
}

/// `tools` with each workspace tool the chat kind gets and the list lacks,
/// after the rest: a plain chat that gains servers gets the copy tools then.
/// A list that has them all stays as it is.
pub fn with_tools(tools: &Value, kind: ChatKind) -> Value {
    let mut list = tools.as_array().cloned().unwrap_or_default();
    for t in definitions(kind).as_array().cloned().unwrap_or_default() {
        if !has(tools, t["name"].as_str().unwrap_or("")) {
            list.push(t);
        }
    }
    Value::Array(list)
}

/// The workspace tools a kind of chat gets, in their neutral form (as
/// `tools::definitions`). Their order and wording never change for a chat
/// that has them.
pub fn definitions(kind: ChatKind) -> Value {
    let multi = kind == ChatKind::Multi;
    let mut all = json!([
        {"name": LIST,
         "description": "List a folder in the workspace: the folder on the user's own computer that the user shared with this chat. Paths in the workspace are relative to it, with / between folders; \".\" is the workspace itself. Use it to find files before reading them.",
         "input_schema": {"type": "object", "additionalProperties": false,
           "properties": {"path": {"type": "string", "description": "A folder in the workspace, relative to it; \".\" for the workspace itself."}},
           "required": ["path"]}},
        {"name": READ,
         "description": "Read lines of a text file in the workspace folder on the user's own computer. Read a file before you replace it with workspace_write.",
         "input_schema": {"type": "object", "additionalProperties": false,
           "properties": {
             "path": {"type": "string", "description": "Relative to the workspace."},
             "start_line": {"type": "integer", "description": "First line to read, from 1. Default 1."},
             "max_lines": {"type": "integer", "description": "Default 400, at most 2000."}},
           "required": ["path"]}},
        {"name": WRITE,
         "description": "Create a text file in the workspace folder on the user's own computer, or replace one you have read in this chat. Missing folders on the way are created. The user may have to approve it and sees a diff.",
         "input_schema": {"type": "object", "additionalProperties": false,
           "properties": {"path": {"type": "string", "description": "Relative to the workspace."}, "content": {"type": "string"}},
           "required": ["path", "content"]}},
        {"name": FETCH,
         "description": "Copy a file from the server into the workspace folder on the user's own computer: any kind and size of file. A file already at the workspace path is replaced only when replace is true. The user may have to approve it.",
         "input_schema": {"type": "object", "additionalProperties": false,
           "properties": {
             "from": {"type": "string", "description": "The file on the server: absolute, or relative to the home folder; ~ is the home folder."},
             "to": {"type": "string", "description": "Where it goes in the workspace, relative to it, file name included."},
             "replace": {"type": "boolean", "description": "Replace a file that is already there. Default false."}},
           "required": ["from", "to"]}},
        {"name": SEND,
         "description": "Copy a file from the workspace folder on the user's own computer to the server: any kind and size of file. A file already at the server path is replaced only when replace is true. The user may have to approve it.",
         "input_schema": {"type": "object", "additionalProperties": false,
           "properties": {
             "from": {"type": "string", "description": "The file in the workspace, relative to it."},
             "to": {"type": "string", "description": "Where it goes on the server, file name included: absolute, or relative to the home folder."},
             "replace": {"type": "boolean", "description": "Replace a file that is already there. Default false."}},
           "required": ["from", "to"]}}
    ]);
    if kind == ChatKind::Plain {
        if let Some(list) = all.as_array_mut() {
            list.retain(|t| t["name"] != FETCH && t["name"] != SEND);
        }
    }
    if multi {
        for t in all.as_array_mut().into_iter().flatten().filter(|t| t["name"] == FETCH || t["name"] == SEND) {
            if let Some(d) = t["description"].as_str() {
                t["description"] = Value::String(d.replace("the server", "the server given"));
            }
            let schema = &mut t["input_schema"];
            if let Some(props) = schema["properties"].as_object_mut() {
                props.insert(
                    "server".into(),
                    json!({"type": "string", "description": "The id of the server to copy to or from, as Submarine's list of this chat's servers gives it (s1, s2, …)."}),
                );
            }
            if let Some(req) = schema["required"].as_array_mut() {
                req.insert(0, Value::String("server".into()));
            }
        }
    }
    all
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListIn {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadIn {
    path: String,
    #[serde(default)]
    start_line: Option<i64>,
    #[serde(default)]
    max_lines: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteIn {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyIn {
    from: String,
    to: String,
    #[serde(default)]
    replace: bool,
}

/// A workspace call, checked. `rel` paths are normalised (`rel_path`); a
/// server path is checked as the file tools check theirs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsTool {
    List { rel: String },
    Read { rel: String, start_line: u64, max_lines: u64 },
    Write { rel: String, content: String },
    /// From the server (`from`) into the workspace (`to`).
    Fetch { from: String, to: String, replace: bool },
    /// From the workspace (`from`) to the server (`to`).
    Send { from: String, to: String, replace: bool },
}

/// Checks a workspace call's input. The error is what the model gets back.
pub fn parse(name: &str, input: &Value) -> Result<WsTool, String> {
    use super::tools::{check_path, DEFAULT_LINES, MAX_LINES, MAX_WRITE};
    if let Some(raw) = input.get("INVALID_JSON") {
        let raw = raw.as_str().unwrap_or("");
        return Err(format!("INVALID_JSON: the input wasn't valid JSON: {}", super::shape::cut(raw, 2000)));
    }
    let bad = |e: serde_json::Error| format!("invalid input for {name}: {e}");
    match name {
        LIST => {
            let i: ListIn = serde_json::from_value(input.clone()).map_err(bad)?;
            Ok(WsTool::List { rel: rel_path(&i.path, true)? })
        }
        READ => {
            let i: ReadIn = serde_json::from_value(input.clone()).map_err(bad)?;
            let start_line = match i.start_line {
                None => 1,
                Some(n) if n < 1 => return Err("start_line counts from 1".into()),
                Some(n) => n as u64,
            };
            let max_lines = match i.max_lines {
                None => DEFAULT_LINES,
                Some(n) if n < 1 => return Err("max_lines must be at least 1".into()),
                Some(n) => (n as u64).min(MAX_LINES),
            };
            Ok(WsTool::Read { rel: rel_path(&i.path, false)?, start_line, max_lines })
        }
        WRITE => {
            let i: WriteIn = serde_json::from_value(input.clone()).map_err(bad)?;
            if i.content.len() > MAX_WRITE {
                return Err("the content is larger than 1 MiB; for a bigger file, make it on the server and use copy_to_workspace".into());
            }
            Ok(WsTool::Write { rel: rel_path(&i.path, false)?, content: i.content })
        }
        FETCH => {
            let i: CopyIn = serde_json::from_value(input.clone()).map_err(bad)?;
            Ok(WsTool::Fetch { from: check_path(i.from)?, to: rel_path(&i.to, false)?, replace: i.replace })
        }
        SEND => {
            let i: CopyIn = serde_json::from_value(input.clone()).map_err(bad)?;
            Ok(WsTool::Send { from: rel_path(&i.from, false)?, to: check_path(i.to)?, replace: i.replace })
        }
        other => Err(format!("there is no tool named {}", super::shape::cut(other, 100))),
    }
}

/// Names Windows keeps for devices, whatever follows a dot: `nul.txt` opens
/// the device too.
const DEVICES: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];

fn device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    if DEVICES.contains(&base.as_str()) {
        return true;
    }
    // COM0-9 and LPT0-9, and the superscript digits Windows takes for them.
    let mut c = base.chars();
    let head: String = c.by_ref().take(3).collect();
    let rest: String = c.collect();
    (head == "com" || head == "lpt") && matches!(rest.as_str(), "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
}

/// A path in the workspace, as the model gave it, checked and normalised:
/// parts joined with `/`, `.` and empty parts left out. `""` is the workspace
/// itself, allowed only where `root_ok` (a listing). Refused: an absolute
/// path, a drive, `~`, `..`, a backslash, a colon (drives and alternate data
/// streams), control characters, the characters Windows refuses in names, a
/// name ending in a dot or a space (Windows drops those, so `a.` names `a`),
/// device names, and very long paths.
pub fn rel_path(path: &str, root_ok: bool) -> Result<String, String> {
    if path.len() > MAX_REL {
        return Err("the path is too long".into());
    }
    if path.chars().any(char::is_control) {
        return Err("the path contains a control character or a line break".into());
    }
    if path.contains('\\') {
        return Err("the path contains a backslash: write workspace paths with / between folders".into());
    }
    if path.starts_with('/') || path.starts_with('~') || path.contains(':') {
        return Err("workspace paths are relative to the workspace folder: no leading /, no ~ and no drive".into());
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err("`..` isn't allowed: paths stay inside the workspace folder".into()),
            _ => {}
        }
        if part.len() > MAX_NAME {
            return Err("a name in the path is too long".into());
        }
        if part.contains(['<', '>', '"', '|', '?', '*']) {
            return Err("a name in the path holds a character Windows doesn't allow in names (< > \" | ? *)".into());
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Err("a name in the path ends with a dot or a space, which Windows drops".into());
        }
        if device_name(part) {
            return Err("a name in the path is a device name (CON, NUL, COM1 and the like)".into());
        }
        parts.push(part);
    }
    if parts.len() > MAX_DEPTH {
        return Err("the path has too many folders".into());
    }
    if parts.is_empty() && !root_ok {
        return Err("give a file in the workspace, not the workspace itself".into());
    }
    Ok(parts.join("/"))
}

/// The folder a chat's workspace is, as it is now.
#[derive(Debug)]
pub struct Root {
    real: PathBuf,
}

/// What is at a path, taken as it is (no link followed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A file; on Windows a cloud file too (`cloud_tag`).
    File,
    /// A folder; on Windows a cloud folder too.
    Dir,
    /// A symbolic link, a junction, or any other reparse point.
    Link,
    Other,
}

/// Windows' cloud files: the reparse tags of the Cloud Files API,
/// IO_REPARSE_TAG_CLOUD (0x9000001A) and CLOUD_1 to CLOUD_F (0x9000101A to
/// 0x9000F01A), which OneDrive and the other sync clients built on that API
/// put on files and folders whose content may still be in the cloud. Their
/// content comes down when they are read; they never lead to another path.
/// No other tag counts: links and junctions lead elsewhere, and the older
/// IO_REPARSE_TAG_ONEDRIVE and FILE_PLACEHOLDER tags belong to Windows 8.1's
/// OneDrive, which current OneDrive doesn't make.
pub fn cloud_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

/// FILE_ATTRIBUTE_REPARSE_POINT and FILE_ATTRIBUTE_DIRECTORY.
const REPARSE: u32 = 0x400;
const DIRECTORY: u32 = 0x10;

/// A reparse point by its tag: a cloud file or folder counts as a plain one,
/// every other kind as a link.
fn by_tag(attrs: u32, tag: u32) -> Kind {
    if !cloud_tag(tag) {
        Kind::Link
    } else if attrs & DIRECTORY != 0 {
        Kind::Dir
    } else {
        Kind::File
    }
}

fn kind_of(m: &std::fs::Metadata) -> Kind {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Without its tag a reparse point is taken for a link (`kind_at`
        // reads the tag).
        if m.file_attributes() & REPARSE != 0 {
            return Kind::Link;
        }
    }
    let t = m.file_type();
    if t.is_symlink() {
        Kind::Link
    } else if t.is_dir() {
        Kind::Dir
    } else if t.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

/// What is at `path`, itself: no link followed, no cloud file fetched.
fn kind_at(path: &Path) -> std::io::Result<Kind> {
    let m = std::fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & REPARSE != 0 {
            let (attrs, tag) = win::tag_at(path)?;
            return Ok(by_tag(attrs, tag));
        }
    }
    Ok(kind_of(&m))
}

/// What an open file is, and whether it is a Windows cloud file.
fn kind_open(f: &std::fs::File) -> Result<(Kind, bool), String> {
    #[cfg(windows)]
    {
        let (attrs, tag) = win::tag_of(f).map_err(|e| io_why(&e))?;
        if attrs & REPARSE != 0 {
            return Ok((by_tag(attrs, tag), cloud_tag(tag)));
        }
    }
    let m = f.metadata().map_err(|e| io_why(&e))?;
    Ok((kind_of(&m), false))
}

/// The Windows calls the checks need: a reparse point's tag, and where an
/// open file really is.
#[cfg(windows)]
mod win {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, FindClose, FindFirstFileW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, FILE_ATTRIBUTE_TAG_INFO, FILE_NAME_NORMALIZED,
        WIN32_FIND_DATAW,
    };

    fn os(e: windows::core::Error) -> std::io::Error {
        std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
    }

    /// The attributes and reparse tag of what is at `path`, itself. A find
    /// neither follows a reparse point nor fetches a cloud file. (Names with
    /// `*` or `?` never get here: `rel_path` refuses them.)
    pub fn tag_at(path: &Path) -> std::io::Result<(u32, u32)> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut data = WIN32_FIND_DATAW::default();
        let h = unsafe { FindFirstFileW(PCWSTR(wide.as_ptr()), &mut data) }.map_err(os)?;
        let _ = unsafe { FindClose(h) };
        let tag = if data.dwFileAttributes & super::REPARSE != 0 { data.dwReserved0 } else { 0 };
        Ok((data.dwFileAttributes, tag))
    }

    /// The attributes and reparse tag of an open file.
    pub fn tag_of(f: &std::fs::File) -> std::io::Result<(u32, u32)> {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(f.as_raw_handle()),
                FileAttributeTagInfo,
                &mut info as *mut FILE_ATTRIBUTE_TAG_INFO as *mut core::ffi::c_void,
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        }
        .map_err(os)?;
        Ok((info.FileAttributes, info.ReparseTag))
    }

    /// Where an open file is, as the system names it (the `\\?\` form that
    /// `std::fs::canonicalize` gives too).
    pub fn final_path(f: &std::fs::File) -> std::io::Result<PathBuf> {
        let mut buf = vec![0u16; 1024];
        loop {
            let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
            if n == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if n < buf.len() {
                buf.truncate(n);
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
            buf.resize(n + 1, 0);
        }
    }
}

/// Why a local file call failed, in the words the model gets.
pub fn io_why(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "no such file or folder".into(),
        ErrorKind::PermissionDenied => "permission denied on the user's computer".into(),
        ErrorKind::AlreadyExists => APPEARED.into(),
        _ => format!("the user's computer said: \"{}\"", super::shape::one_line(super::shape::cut(&e.to_string(), 200)).replace('"', "'")),
    }
}

/// A path in the workspace, located: where it is on disk, and what is there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub path: PathBuf,
    pub exists: bool,
    pub is_dir: bool,
    /// The folders on the way that don't exist yet, outermost first.
    pub missing: Vec<PathBuf>,
}

/// A write under way: a new file beside its target, which `Root::finish`
/// renames over the target, or `abort` removes.
#[derive(Debug)]
pub struct Pending {
    rel: String,
    target: PathBuf,
    tmp: PathBuf,
    expect: Expect,
}

impl Pending {
    /// Takes the write back: the new file beside the target goes.
    pub fn abort(self) {
        let _ = std::fs::remove_file(&self.tmp);
    }

    #[cfg(test)]
    pub fn temp_path(&self) -> &Path {
        &self.tmp
    }
}

/// Why a short name is refused.
const SHORT_NAME: &str = "that is a short name Windows made up for a file or folder (like PROGRA~1): use its real name, as a listing shows it";

/// What is at `path` has another name than `part`: Windows also opens a file
/// by the short name it made up for it, and the rules for secret files go by
/// names (`ENV~1` is `.env`). Only a name with a `~` can be one.
fn other_name(path: &Path, part: &str) -> bool {
    if !cfg!(windows) || !part.contains('~') {
        return false;
    }
    // Not known counts as another one.
    std::fs::canonicalize(path)
        .ok()
        .and_then(|real| real.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .is_none_or(|real| real != part.to_lowercase())
}

impl Root {
    /// The folder at `folder` (as stored when the user picked it), resolved.
    pub fn open(folder: &str) -> Result<Root, String> {
        let real = std::fs::canonicalize(folder).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "the workspace folder isn't there any more; ask the user to pick it again".to_string(),
            _ => format!("the workspace folder can't be opened: {}", io_why(&e)),
        })?;
        if !real.is_dir() {
            return Err("the workspace folder isn't a folder any more; ask the user to pick it again".into());
        }
        Ok(Root { real })
    }

    /// Walks `rel` (normalised, `rel_path`) name by name from the folder,
    /// each taken as it is: a link or a junction anywhere on the way is
    /// refused, and so is a file where a folder should be, or anything that
    /// is neither a file nor a folder. A Windows cloud file or folder counts
    /// as a plain one. Where a name is missing, the rest doesn't exist yet.
    pub fn locate(&self, rel: &str) -> Result<Spot, String> {
        let mut cur = self.real.clone();
        let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Ok(Spot { path: cur, exists: true, is_dir: true, missing: Vec::new() });
        }
        for (i, part) in parts.iter().enumerate() {
            let next = cur.join(part);
            let last = i + 1 == parts.len();
            match kind_at(&next) {
                Ok(k) if k != Kind::Link && other_name(&next, part) => return Err(SHORT_NAME.into()),
                Ok(k) => match k {
                    Kind::Link => return Err(LINKED.into()),
                    Kind::Other => return Err("that is neither a file nor a folder".into()),
                    Kind::File if !last => return Err(format!("{} is a file, not a folder", super::shape::one_line(part))),
                    Kind::File => return self.inside(Spot { path: next, exists: true, is_dir: false, missing: Vec::new() }),
                    Kind::Dir if last => return self.inside(Spot { path: next, exists: true, is_dir: true, missing: Vec::new() }),
                    Kind::Dir => cur = next,
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let mut missing = Vec::new();
                    let mut p = cur.clone();
                    for name in &parts[i..parts.len() - 1] {
                        p = p.join(name);
                        missing.push(p.clone());
                    }
                    let spot = Spot { path: cur.join(parts[i..].join("/")), exists: false, is_dir: false, missing };
                    // The deepest folder that is there is checked as the rest.
                    return self.inside_dir(&cur).map(|()| spot);
                }
                Err(e) => return Err(io_why(&e)),
            }
        }
        unreachable!("the loop returns at the last name")
    }

    /// Checks once more, the system's way, that what was found is in the
    /// folder: its real path starts with the folder's. (Opening a cloud file
    /// for this fetches nothing: no data is read.)
    fn inside(&self, spot: Spot) -> Result<Spot, String> {
        let real = std::fs::canonicalize(&spot.path).map_err(|e| io_why(&e))?;
        if !real.starts_with(&self.real) {
            return Err(LINKED.into());
        }
        Ok(spot)
    }

    fn inside_dir(&self, dir: &Path) -> Result<(), String> {
        let real = std::fs::canonicalize(dir).map_err(|e| io_why(&e))?;
        if !real.starts_with(&self.real) {
            return Err(LINKED.into());
        }
        Ok(())
    }

    /// The folder's entries, folders first, as the model gets them. `shown`:
    /// the path as the card and the model see it.
    pub fn list(&self, rel: &str, shown: &str) -> Result<String, String> {
        let spot = self.locate(rel)?;
        if !spot.exists {
            return Err("no such file or folder".into());
        }
        if !spot.is_dir {
            return Err("that is a file, not a folder".into());
        }
        let mut entries: Vec<(bool, String, String)> = Vec::new();
        for entry in std::fs::read_dir(&spot.path).map_err(|e| io_why(&e))? {
            let entry = entry.map_err(|e| io_why(&e))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let (Ok(meta), Ok(kind)) = (std::fs::symlink_metadata(&path), kind_at(&path)) else { continue };
            let (label, is_dir) = match kind {
                Kind::Dir => ("dir ", true),
                Kind::File => ("file", false),
                Kind::Link => ("link", false),
                Kind::Other => ("othr", false),
            };
            let size = if is_dir { "-".to_string() } else { files::human(meta.len()) };
            let when = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| files::date(d.as_secs() as i64))
                .unwrap_or_else(|| "-".into());
            let one = super::shape::one_line(&name);
            entries.push((is_dir, one.clone(), format!("{label} {size:>8} {when} {one}{}", if is_dir { "/" } else { "" })));
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = entries.len();
        let lines: Vec<String> = entries.into_iter().take(files::MAX_ENTRIES).map(|e| e.2).collect();
        Ok(format!("{} · {total} entries (showing {})\n{}", super::shape::one_line(shown), lines.len(), lines.join("\n")))
    }

    /// Opens the file found at `spot` for reading, as it is: a link or a
    /// junction put there since is refused, never followed. A Windows cloud
    /// file is then opened again the normal way, so its content can come down
    /// (opened as itself it may not); that open follows whatever is at the
    /// path by then, so where the handle really is must still be in the
    /// folder, and it must still be a file.
    fn open_file(&self, spot: &Spot) -> Result<std::fs::File, String> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_OPEN_REPARSE_POINT: a reparse point is opened as
            // itself, never followed.
            o.custom_flags(0x0020_0000);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW);
        }
        let f = o.open(&spot.path).map_err(|e| io_why(&e))?;
        match kind_open(&f)? {
            (Kind::File, false) => Ok(f),
            (Kind::File, true) => {
                drop(f);
                self.open_cloud(spot)
            }
            (Kind::Link, _) => Err(LINKED.into()),
            (Kind::Dir, _) => Err("that is a folder".into()),
            (Kind::Other, _) => Err("not a regular file".into()),
        }
    }

    #[cfg(windows)]
    fn open_cloud(&self, spot: &Spot) -> Result<std::fs::File, String> {
        let g = std::fs::File::open(&spot.path).map_err(|e| io_why(&e))?;
        let real = win::final_path(&g).map_err(|e| io_why(&e))?;
        if !real.starts_with(&self.real) {
            return Err(LINKED.into());
        }
        match kind_open(&g)? {
            (Kind::File, _) => Ok(g),
            (Kind::Dir, _) => Err("that is a folder".into()),
            (Kind::Link, _) => Err(LINKED.into()),
            (Kind::Other, _) => Err("not a regular file".into()),
        }
    }

    #[cfg(not(windows))]
    fn open_cloud(&self, _spot: &Spot) -> Result<std::fs::File, String> {
        Err(LINKED.into())
    }

    /// Lines `start..start+max` of a text file, as `read_file` gives them
    /// (private keys masked), and the file's stamp.
    pub fn read_lines(&self, rel: &str, shown: &str, start: u64, max: u64) -> Result<(String, Stamp), String> {
        let spot = self.locate(rel)?;
        if !spot.exists {
            return Err("no such file or folder".into());
        }
        if spot.is_dir {
            return Err("that is a folder; list it with workspace_list".into());
        }
        let f = self.open_file(&spot)?;
        let size = f.metadata().map_err(|e| io_why(&e))?.len();
        let mtime = stamp_time(&f);
        let mut data = Vec::new();
        f.take(files::MAX_SCAN).read_to_end(&mut data).map_err(|e| io_why(&e))?;
        let whole = (data.len() as u64) >= size && (data.len() as u64) < files::MAX_SCAN;
        let text = files::page(&data, size, whole, shown, start, max, true)?;
        Ok((text, Stamp { size, mtime, sha256: whole.then(|| files::sha256(&data)) }))
    }

    /// The file at `rel` opened for a copy, read in pieces, with its size.
    pub fn open_read(&self, rel: &str) -> Result<(std::fs::File, u64), String> {
        let spot = self.locate(rel)?;
        if !spot.exists {
            return Err("no such file or folder".into());
        }
        if spot.is_dir {
            return Err("that is a folder".into());
        }
        let f = self.open_file(&spot)?;
        let size = f.metadata().map_err(|e| io_why(&e))?.len();
        Ok((f, size))
    }

    /// The size of the file at `rel`, which must be a regular file.
    pub fn file_size(&self, rel: &str) -> Result<u64, String> {
        self.open_read(rel).map(|(_, size)| size)
    }

    /// The whole file, at most `cap` bytes, with its stamp: the staleness
    /// check before a write, and diffs.
    pub fn read_all(&self, rel: &str, cap: u64) -> Result<(Vec<u8>, Stamp), String> {
        let (f, size) = self.open_read(rel)?;
        if size > cap {
            return Err(format!("the file is {}, more than the {} this reads", files::human(size).trim(), files::human(cap).trim()));
        }
        let mtime = stamp_time(&f);
        let mut data = Vec::new();
        f.take(cap + 1).read_to_end(&mut data).map_err(|e| io_why(&e))?;
        if data.len() as u64 > cap {
            return Err(format!("the file grew past the {} this reads", files::human(cap).trim()));
        }
        let stamp = Stamp { size: data.len() as u64, mtime, sha256: Some(files::sha256(&data)) };
        Ok((data, stamp))
    }

    /// Starts a write at `rel`: checks what is there against `expect` (the
    /// approval may have taken a while), makes the missing folders on the
    /// way, one by one, and a new file beside the target, where the data
    /// goes. `finish` puts it in the target's place; `Pending::abort` takes
    /// it back.
    pub fn begin(&self, rel: &str, expect: &Expect) -> Result<(Pending, std::fs::File), String> {
        let spot = self.locate(rel)?;
        if spot.is_dir {
            return Err("that is a folder".into());
        }
        match (expect, spot.exists) {
            (Expect::New, true) => return Err(APPEARED.into()),
            (Expect::Seen(_), false) => return Err("the file is gone; list the folder again".into()),
            (Expect::Seen(sha), true) => {
                let (cur, _) = self.read_all(rel, files::MAX_EDIT)?;
                if files::sha256(&cur) != *sha {
                    return Err("the file changed since you read it; read it again".into());
                }
            }
            _ => {}
        }
        for dir in &spot.missing {
            match std::fs::create_dir(dir) {
                Ok(()) => {}
                // Made meanwhile: it must be a real folder, not a link.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match kind_at(dir) {
                    Ok(Kind::Dir) => {}
                    Ok(Kind::Link) => return Err(LINKED.into()),
                    Ok(_) => return Err("a file is where a folder on the way should be".into()),
                    Err(e) => return Err(io_why(&e)),
                },
                Err(e) => return Err(io_why(&e)),
            }
        }
        let parent = spot.path.parent().ok_or("the path has no folder")?.to_path_buf();
        self.inside_dir(&parent)?;
        let name = spot.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = parent.join(format!(".{}.submarine-{}.tmp", name, super::prompt::new_tag()));
        // create_new: never opens what is there, a link included.
        let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| io_why(&e))?;
        Ok((Pending { rel: rel.to_string(), target: spot.path, tmp, expect: expect.clone() }, f))
    }

    /// Ends a write begun with `begin`: the new file is flushed to disk,
    /// the path is walked once more, and the new file is renamed over the
    /// target. A link that turned up there is replaced, never written
    /// through. `sha`: the SHA-256 of what was written. On any failure the
    /// new file goes.
    pub fn finish(&self, p: Pending, f: std::fs::File, sha: String) -> Result<Stamp, String> {
        let done = (|| {
            f.sync_all().map_err(|e| io_why(&e))?;
            let size = f.metadata().map_err(|e| io_why(&e))?.len();
            drop(f);
            let now = self.locate(&p.rel)?;
            match (&p.expect, now.exists, now.is_dir) {
                (_, _, true) => return Err("that is a folder".to_string()),
                (Expect::New, true, _) => return Err(APPEARED.to_string()),
                (Expect::Seen(_), false, _) => return Err("the file is gone; list the folder again".to_string()),
                _ if now.path != p.target => return Err(LINKED.to_string()),
                _ => {}
            }
            std::fs::rename(&p.tmp, &p.target).map_err(|e| io_why(&e))?;
            Ok(size)
        })();
        match done {
            Ok(size) => {
                let mtime = std::fs::symlink_metadata(&p.target).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as u32);
                Ok(Stamp { size, mtime, sha256: Some(sha) })
            }
            Err(e) => {
                p.abort();
                Err(e)
            }
        }
    }

    /// Writes `data` at `rel`, all at once (`begin`, then `finish`).
    pub fn write(&self, rel: &str, data: &[u8], expect: &Expect) -> Result<Stamp, String> {
        let (p, mut f) = self.begin(rel, expect)?;
        if let Err(e) = f.write_all(data) {
            drop(f);
            p.abort();
            return Err(io_why(&e));
        }
        self.finish(p, f, files::sha256(data))
    }
}

/// What a write expects at its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expect {
    /// Nothing: a new file.
    New,
    /// The file as the chat read it: its SHA-256.
    Seen(String),
    /// Anything (a copy with `replace`).
    Any,
}

fn stamp_time(f: &std::fs::File) -> Option<u32> {
    f.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as u32)
}

/// The home folder the gate is given for workspace paths: a stand-in, so
/// that its rules about files in a home folder (`.ssh`, `.bashrc`, `.config`,
/// `Library/LaunchAgents`) apply when the user shares their own home folder.
/// No path in the workspace can reach the system's folders.
pub const GATE_HOME: &str = "/home/workspace";

/// A workspace path as the gate sees it. `base`: where the shared folder sits
/// in the user's home folder (`place_in_home`), so that the home rules apply
/// whichever folder in it was shared: `.ssh` itself, or the Startup folder,
/// not only the whole home folder.
pub fn gate_path(base: &str, rel: &str) -> String {
    let mut p = GATE_HOME.to_string();
    for part in [base, rel] {
        if !part.is_empty() {
            p.push('/');
            p.push_str(part);
        }
    }
    p
}

/// Where `folder` (as `check_folder` keeps it) sits in the home folder
/// `home`, with `/` between names: "" for the home folder itself, and also
/// when it is outside it, or the home folder isn't known. Names are compared
/// as the system does: without case on Windows and macOS.
pub fn place_in_home(folder: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| !h.trim().is_empty()) else { return String::new() };
    let Ok(home) = std::fs::canonicalize(home) else { return String::new() };
    let names = |s: &str| -> Vec<String> {
        let split: Vec<&str> = if cfg!(windows) { s.split(['/', '\\']).collect() } else { s.split('/').collect() };
        split.into_iter().filter(|p| !p.is_empty()).map(str::to_string).collect()
    };
    let same = |a: &str, b: &str| if cfg!(any(windows, target_os = "macos")) { a.to_lowercase() == b.to_lowercase() } else { a == b };
    let (h, f) = (names(&display_form(&home)), names(folder));
    if f.len() < h.len() || !h.iter().zip(&f).all(|(a, b)| same(a, b)) {
        return String::new();
    }
    f[h.len()..].join("/")
}

/// A file a desktop runs at login, which the gate's server rules don't
/// know: Windows' Startup folder. `path`: the file under the home folder
/// (`gate_path`), so a shared Startup folder counts too.
pub fn runs_at_login(path: &str) -> bool {
    path.to_lowercase().contains("start menu/programs/startup/")
}

/// The folder's own name, for the note to the model and the cards: never the
/// whole path, which would tell the provider where it sits (and the user's
/// account name with it).
pub fn folder_name(folder: &str) -> String {
    let name = Path::new(folder).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let one = super::shape::one_line(&name).replace(['"', '[', ']'], "'");
    let cut = super::shape::cut(one.trim(), 80).to_string();
    if cut.is_empty() { "workspace".into() } else { cut }
}

/// A path in the workspace as the card and the model see it: under the
/// folder's own name.
pub fn shown(folder: &str, rel: &str) -> String {
    let name = folder_name(folder);
    if rel.is_empty() {
        name
    } else {
        format!("{name}/{rel}")
    }
}

/// Checks a folder the user picked: it must be there, be a folder (not a
/// whole drive or the file system's root), and is kept as its real path.
pub fn check_folder(path: &str) -> Result<String, String> {
    if path.trim().is_empty() {
        return Err("[AI] BAD_FOLDER: no folder given".into());
    }
    let p = Path::new(path);
    if !p.is_absolute() {
        return Err("[AI] BAD_FOLDER: the folder must be a full path".into());
    }
    let real = std::fs::canonicalize(p).map_err(|e| format!("[AI] BAD_FOLDER: {}", io_why(&e)))?;
    if !real.is_dir() {
        return Err("[AI] BAD_FOLDER: that isn't a folder".into());
    }
    if real.parent().is_none() {
        return Err("[AI] BAD_FOLDER: pick a folder, not a whole drive".into());
    }
    Ok(display_form(&real))
}

/// A real path in the form the user knows: Windows' `\\?\C:\x` is shown as
/// `C:\x` (and `\\?\UNC\host\share` as `\\host\share`).
fn display_form(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sub-ws-test-{tag}-{}", super::super::prompt::new_tag()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_tools_are_well_formed_and_take_server_only_for_copies_in_a_multi_chat() {
        let one = definitions(ChatKind::One);
        let names: Vec<&str> = one.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, NAMES);
        assert_eq!(one.to_string(), definitions(ChatKind::One).to_string(), "stable");
        for t in one.as_array().unwrap() {
            assert_eq!(t["input_schema"]["additionalProperties"], false);
            assert!(t["input_schema"]["properties"].get("server").is_none());
            assert!(t["description"].as_str().unwrap().contains("the user's own computer"), "{}", t["name"]);
        }
        let multi = definitions(ChatKind::Multi);
        for t in multi.as_array().unwrap() {
            let copy = t["name"] == FETCH || t["name"] == SEND;
            assert_eq!(t["input_schema"]["properties"].get("server").is_some(), copy, "{}", t["name"]);
            if copy {
                assert_eq!(t["input_schema"]["required"][0], "server");
            }
        }
        // A plain chat: no copies, as there is no server.
        let plain = definitions(ChatKind::Plain);
        let names: Vec<&str> = plain.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, [LIST, READ, WRITE]);
        // Added once, after the rest.
        let base = super::super::tools::definitions();
        let with = with_tools(&base, ChatKind::One);
        assert_eq!(with.as_array().unwrap().len(), base.as_array().unwrap().len() + 5);
        assert_eq!(with_tools(&with, ChatKind::One), with);
        assert!(in_list(&with) && !in_list(&base));
    }

    /// A plain chat's list (list, read, write) that later works with servers
    /// gets the two copy tools it lacks, in the form for several servers, and
    /// nothing twice.
    #[test]
    fn missing_workspace_tools_are_added_when_a_plain_chat_gains_servers() {
        let plain = with_tools(&Value::Null, ChatKind::Plain);
        assert_eq!(plain.as_array().unwrap().len(), 3);
        assert!(!has(&plain, FETCH));
        let mut grown = super::super::tools::multi_definitions();
        for t in plain.as_array().unwrap() {
            grown.as_array_mut().unwrap().push(t.clone());
        }
        let multi = with_tools(&grown, ChatKind::Multi);
        let names: Vec<&str> = multi.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names.iter().filter(|n| NAMES.contains(n)).count(), 5, "{names:?}");
        assert_eq!(names.iter().filter(|n| **n == LIST).count(), 1);
        let fetch = multi.as_array().unwrap().iter().find(|t| t["name"] == FETCH).unwrap();
        assert_eq!(fetch["input_schema"]["required"][0], "server");
        assert_eq!(with_tools(&multi, ChatKind::Multi), multi, "nothing more to add");
    }

    /// Only the Cloud Files API's tags pass for a plain file or folder; links,
    /// junctions and every other reparse point stay links.
    #[test]
    fn only_cloud_file_tags_count_as_plain_files() {
        // IO_REPARSE_TAG_CLOUD and CLOUD_1..CLOUD_F.
        assert!(cloud_tag(0x9000_001A));
        for n in 1..=0xFu32 {
            assert!(cloud_tag(0x9000_001A | (n << 12)), "CLOUD_{n:X}");
        }
        for tag in [
            0xA000_000C, // SYMLINK
            0xA000_0003, // MOUNT_POINT (junctions)
            0x8000_0021, // ONEDRIVE (Windows 8.1)
            0x8000_0015, // FILE_PLACEHOLDER (Windows 8.1)
            0x8000_001E, // STORAGE_SYNC (Azure File Sync)
            0xC000_0004, // HSM
            0x8000_001B, // APPEXECLINK
            0x8000_0023, // AF_UNIX
            0x9000_001B, // a neighbour of CLOUD
            0xA000_001A, // CLOUD's number with the name-surrogate bit
            0x9001_001A, // a bit outside the CLOUD_n field
            0,
        ] {
            assert!(!cloud_tag(tag), "{tag:#x}");
        }
        assert_eq!(by_tag(REPARSE, 0x9000_001A), Kind::File);
        assert_eq!(by_tag(REPARSE | DIRECTORY, 0x9000_301A), Kind::Dir);
        assert_eq!(by_tag(REPARSE | DIRECTORY, 0xA000_0003), Kind::Link);
        assert_eq!(by_tag(REPARSE, 0xA000_000C), Kind::Link);
    }

    /// A write that is taken back (Stop) leaves nothing: no new file beside
    /// the target, and the target as it was.
    #[test]
    fn a_write_taken_back_leaves_no_file() {
        let dir = temp("abort");
        let root = Root::open(dir.to_str().unwrap()).unwrap();
        std::fs::write(dir.join("keep.txt"), "old").unwrap();
        let (p, mut f) = root.begin("keep.txt", &Expect::Any).unwrap();
        f.write_all(b"half of a new").unwrap();
        let tmp = p.temp_path().to_path_buf();
        assert!(tmp.exists());
        drop(f);
        p.abort();
        assert!(!tmp.exists());
        assert_eq!(std::fs::read(dir.join("keep.txt")).unwrap(), b"old");
        // A finished one replaces the target, and leaves only it.
        let (p, mut f) = root.begin("keep.txt", &Expect::Any).unwrap();
        f.write_all(b"new").unwrap();
        root.finish(p, f, files::sha256(b"new")).unwrap();
        assert_eq!(std::fs::read(dir.join("keep.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // One whose target appeared meanwhile is refused, and cleaned up.
        let (p, f) = root.begin("late.txt", &Expect::New).unwrap();
        std::fs::write(dir.join("late.txt"), "someone else").unwrap();
        assert_eq!(root.finish(p, f, String::new()).unwrap_err(), APPEARED);
        assert_eq!(std::fs::read(dir.join("late.txt")).unwrap(), b"someone else");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn workspace_paths_stay_inside_the_folder() {
        assert_eq!(rel_path("a/b.txt", false).unwrap(), "a/b.txt");
        assert_eq!(rel_path("./a//b/./c", false).unwrap(), "a/b/c");
        assert_eq!(rel_path(".", true).unwrap(), "");
        assert_eq!(rel_path("", true).unwrap(), "");
        assert!(rel_path(".", false).is_err(), "a file, not the folder");
        assert_eq!(rel_path("notes/My file (2).md", false).unwrap(), "notes/My file (2).md");
        assert_eq!(rel_path("Start Menu/x.lnk", false).unwrap(), "Start Menu/x.lnk");
        for bad in [
            "../x",
            "a/../../x",
            "a/..",
            "/etc/passwd",
            "~/x",
            "C:/Windows/x",
            "C:x",
            "file.txt:secret",
            "a\\..\\x",
            "a\nb",
            "a\tb",
            "nul",
            "NUL.txt",
            "a/con",
            "com1.log",
            "LPT9",
            "com¹",
            "conout$",
            "a./b",
            "a /b",
            "dir/x.",
            "what?",
            "a*b",
            "a|b",
            "<x>",
        ] {
            assert!(rel_path(bad, false).is_err(), "{bad:?} should be refused");
        }
        assert!(rel_path(&"a/".repeat(40), false).is_err(), "too deep");
        assert!(rel_path(&"x".repeat(300), false).is_err(), "too long a name");
        // Names that only look like devices are fine.
        assert!(rel_path("console.log", false).is_ok());
        assert!(rel_path("com10", false).is_ok());
        assert!(rel_path("auxiliary/x", false).is_ok());
    }

    // Windows opens `.env` as `ENV~1` too, where the drive makes such names.
    #[cfg(windows)]
    #[test]
    fn a_short_name_windows_made_up_is_refused() {
        let dir = temp("short");
        let root = Root::open(dir.to_str().unwrap()).unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1").unwrap();
        std::fs::write(dir.join("notes~1.txt"), "mine").unwrap();
        assert!(root.locate("notes~1.txt").is_ok(), "a real name with a ~ in it");
        // Not every drive makes short names, but on each a junction is opened
        // by another name than its target's.
        std::fs::create_dir(dir.join("project files")).unwrap();
        let short = dir.join("PROJEC~9");
        assert!(make_dir_link(&short, &dir.join("project files")), "no junction could be made here");
        assert!(other_name(&short, "PROJEC~9"));
        assert!(other_name(&dir.join("gone~1"), "gone~1"), "one that can't be looked up");
        assert!(!other_name(&dir.join("notes~1.txt"), "NOTES~1.TXT"));
        if dir.join("ENV~1").exists() {
            assert_eq!(root.locate("ENV~1").err().as_deref(), Some(SHORT_NAME));
        }
        std::fs::remove_dir(&short).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locate_list_read_and_write_in_a_folder() {
        let dir = temp("rw");
        let root = Root::open(dir.to_str().unwrap()).unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), "one\ntwo\n").unwrap();
        let listed = root.list("", "ws").unwrap();
        assert!(listed.starts_with("ws · 1 entries"), "{listed}");
        assert!(listed.contains("dir ") && listed.contains("sub/"), "{listed}");
        assert!(root.list("sub/a.txt", "x").unwrap_err().contains("is a file"));
        let (text, stamp) = root.read_lines("sub/a.txt", "ws/sub/a.txt", 1, 400).unwrap();
        assert!(text.starts_with("ws/sub/a.txt · 8 bytes · lines 1–2 of 2"), "{text}");
        assert!(text.contains("two"));
        assert_eq!(stamp.sha256.as_deref(), Some(files::sha256(b"one\ntwo\n").as_str()));
        assert!(root.read_lines("sub", "x", 1, 400).unwrap_err().contains("folder"));
        assert!(root.read_lines("sub/a.txt/x", "x", 1, 400).unwrap_err().contains("is a file"));
        // A private key is masked, as on a server.
        std::fs::write(dir.join("k.pem"), "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n").unwrap();
        let (k, _) = root.read_lines("k.pem", "k.pem", 1, 400).unwrap();
        assert!(!k.contains("abc"), "{k}");

        // New file, with folders on the way made.
        let st = root.write("new/deep/b.txt", b"hello", &Expect::New).unwrap();
        assert_eq!(std::fs::read(dir.join("new/deep/b.txt")).unwrap(), b"hello");
        assert_eq!(st.size, 5);
        assert_eq!(root.write("new/deep/b.txt", b"again", &Expect::New).unwrap_err(), APPEARED);
        // Replacing needs the content the chat read.
        assert!(root.write("new/deep/b.txt", b"x", &Expect::Seen(files::sha256(b"other"))).unwrap_err().contains("changed since you read it"));
        root.write("new/deep/b.txt", b"replaced", &Expect::Seen(files::sha256(b"hello"))).unwrap();
        assert_eq!(std::fs::read(dir.join("new/deep/b.txt")).unwrap(), b"replaced");
        assert!(root.write("gone.txt", b"x", &Expect::Seen("00".into())).unwrap_err().contains("gone"));
        assert!(root.write("sub", b"x", &Expect::Any).unwrap_err().contains("folder"));
        // No temporary file is left behind.
        let left: Vec<String> = std::fs::read_dir(dir.join("new/deep")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["b.txt"]);
        // read_all keeps to its cap.
        assert_eq!(root.read_all("new/deep/b.txt", 100).unwrap().0, b"replaced");
        assert!(root.read_all("new/deep/b.txt", 3).unwrap_err().contains("more than"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A junction (Windows) or a symbolic link (elsewhere) inside the folder,
    /// pointing out of it: refused on the way and as the last name, for
    /// reads, listings and writes.
    #[test]
    fn links_and_junctions_are_never_followed() {
        let dir = temp("link");
        let outside = temp("outside");
        std::fs::write(outside.join("secret.txt"), "outside").unwrap();
        let root = Root::open(dir.to_str().unwrap()).unwrap();
        let made = make_dir_link(&dir.join("out"), &outside);
        if !made {
            eprintln!("no link could be made here; skipped");
            return;
        }
        assert_eq!(root.list("out", "x").unwrap_err(), LINKED);
        assert_eq!(root.read_lines("out/secret.txt", "x", 1, 10).unwrap_err(), LINKED);
        assert_eq!(root.write("out/new.txt", b"x", &Expect::New).unwrap_err(), LINKED);
        assert_eq!(root.write("out", b"x", &Expect::Any).unwrap_err(), LINKED);
        assert!(!outside.join("new.txt").exists());
        // The listing shows the link as one, without following it.
        let listed = root.list("", "x").unwrap();
        assert!(listed.contains("link") && listed.contains(" out"), "{listed}");
        std::fs::remove_dir(dir.join("out")).ok();
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[cfg(windows)]
    fn make_dir_link(at: &Path, to: &Path) -> bool {
        // A junction needs no privilege, unlike a symbolic link.
        std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().map(|o| o.status.success()).unwrap_or(false)
    }

    #[cfg(unix)]
    fn make_dir_link(at: &Path, to: &Path) -> bool {
        std::os::unix::fs::symlink(to, at).is_ok()
    }

    #[test]
    fn a_picked_folder_is_kept_as_its_real_path_and_a_drive_is_refused() {
        let dir = temp("pick");
        let kept = check_folder(dir.to_str().unwrap()).unwrap();
        assert!(!kept.starts_with(r"\\?\"), "{kept}");
        assert!(Root::open(&kept).is_ok());
        assert!(check_folder("relative/path").is_err());
        assert!(check_folder("").is_err());
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        assert!(check_folder(root).unwrap_err().contains("whole drive"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(Root::open(&kept).unwrap_err().contains("isn't there any more"));
        assert_eq!(folder_name(&kept), dir.file_name().unwrap().to_string_lossy());
        assert_eq!(shown("/x/My \"work\"", "a.txt"), "My 'work'/a.txt");
        assert_eq!(shown("/x/w", ""), "w");
    }

    #[test]
    fn workspace_inputs_are_checked() {
        assert_eq!(parse(LIST, &json!({"path": "."})).unwrap(), WsTool::List { rel: "".into() });
        assert_eq!(parse(READ, &json!({"path": "a.txt", "max_lines": 9000})).unwrap(), WsTool::Read { rel: "a.txt".into(), start_line: 1, max_lines: 2000 });
        assert!(parse(READ, &json!({"path": "../a.txt"})).is_err());
        assert!(parse(WRITE, &json!({"path": "a.txt", "content": "x".repeat(super::super::tools::MAX_WRITE + 1)})).is_err());
        assert_eq!(
            parse(FETCH, &json!({"from": "/var/log/syslog", "to": "logs/syslog"})).unwrap(),
            WsTool::Fetch { from: "/var/log/syslog".into(), to: "logs/syslog".into(), replace: false }
        );
        assert_eq!(
            parse(SEND, &json!({"from": "site/index.html", "to": "/srv/www/index.html", "replace": true})).unwrap(),
            WsTool::Send { from: "site/index.html".into(), to: "/srv/www/index.html".into(), replace: true }
        );
        // The server side is checked as the file tools check it.
        assert!(parse(FETCH, &json!({"from": "a\\b", "to": "x"})).unwrap_err().contains("backslash"));
        assert!(parse(SEND, &json!({"from": "C:/x", "to": "/tmp/x"})).is_err());
        assert!(parse(LIST, &json!({"path": ".", "server": "s1"})).unwrap_err().contains("unknown field"));
        assert!(parse("workspace_delete", &json!({})).is_err());
        assert_eq!(gate_path("", "a/b"), "/home/workspace/a/b");
        assert_eq!(gate_path("x/y", "a"), "/home/workspace/x/y/a");
        assert_eq!(gate_path("x", ""), "/home/workspace/x");
        assert!(runs_at_login(&gate_path("", "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/x.bat")));
        assert!(runs_at_login(&gate_path("AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup", "x.bat")));
        assert!(!runs_at_login(&gate_path("", "docs/startup.md")));
    }

    /// A folder inside the home folder is placed where it sits in it, so the
    /// home rules hold for a shared `.ssh` or Startup folder, not only for the
    /// whole home folder.
    #[test]
    fn a_shared_folder_is_placed_where_it_sits_in_the_home_folder() {
        let home = temp("home");
        let ssh = home.join(".ssh");
        let startup = home.join("AppData").join("Roaming").join("Microsoft").join("Windows").join("Start Menu").join("Programs").join("Startup");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::create_dir_all(&startup).unwrap();
        let other = temp("elsewhere");
        let home_s = home.to_string_lossy().into_owned();
        let kept = |p: &Path| check_folder(&p.to_string_lossy()).unwrap();

        assert_eq!(place_in_home(&kept(&ssh), Some(&home_s)), ".ssh");
        assert_eq!(gate_path(&place_in_home(&kept(&ssh), Some(&home_s)), "authorized_keys"), "/home/workspace/.ssh/authorized_keys");
        let s = place_in_home(&kept(&startup), Some(&home_s));
        assert_eq!(s, "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup");
        assert!(runs_at_login(&gate_path(&s, "run.bat")));
        assert_eq!(place_in_home(&kept(&home), Some(&home_s)), "");
        assert_eq!(place_in_home(&kept(&other), Some(&home_s)), "");
        assert_eq!(place_in_home(&kept(&ssh), None), "");
        // A sibling whose name starts with the home folder's is not inside it.
        let sib = PathBuf::from(format!("{home_s}-sibling"));
        std::fs::create_dir_all(&sib).unwrap();
        assert_eq!(place_in_home(&kept(&sib), Some(&home_s)), "");
        #[cfg(windows)]
        assert_eq!(place_in_home(&kept(&ssh), Some(&home_s.to_uppercase())), ".ssh");

        for d in [&home, &other, &sib] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

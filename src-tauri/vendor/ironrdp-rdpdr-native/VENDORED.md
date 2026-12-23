# ironrdp-rdpdr-native, vendored

A copy of [IronRDP](https://github.com/Devolutions/IronRDP)'s `crates/ironrdp-rdpdr-native` at commit
`62246b364a0282bab85087f658a81fe4207b6b31`, the one Submarine pins for its built-in RDP client. MIT OR
Apache-2.0, like the rest of IronRDP (`LICENSE-MIT`, `LICENSE-APACHE`).

## The changes

The first two are for one thing: a folder as the root.

1. `src/windows/handles.rs`, `volume_root_nt_path`: the Windows drive backend shares a whole logical volume
   only (`X:\`). It now also takes a folder on one (`X:\a\b`), named by plain names (no empty name, `.`,
   `..`, `/` or NUL), so that Submarine can share one folder with an RDP server. Below the root nothing
   changes: every path the server sends is checked and opened relative to the directory before it, without
   following a reparse point.
2. `src/windows/file.rs`, `set_information_inner`: the root itself is neither deleted nor renamed
   (`ACCESS_DENIED`). A volume root can't be anyway; a folder root could, once the server had emptied it.
3. `src/nix/backend.rs`, `create_drive` and `query_directory`: at most 512 file handles at once, 128 on macOS
   (`MAX_OPEN_FILES`); the next open is answered `UNSUCCESSFUL`, and the next listing finds nothing. Without a
   limit a server could use up the file handles of the whole process.
4. `src/nix/backend.rs`, `FILE_FS_VOLUME_INFORMATION`: the volume's serial number, made from its free blocks,
   no longer panics when they don't fit in 32 bits (a large free volume).
5. `src/nix/backend.rs`, `set_information`: a rename without `ReplaceIfExists` onto a name in use is answered
   `OBJECT_NAME_COLLISION` (it replaced that file); a delete removes a folder too (once empty,
   `DIRECTORY_NOT_EMPTY` before), never the shared folder itself (`ACCESS_DENIED`), and nothing when
   `DeletePending` is off.
6. `src/nix/backend.rs`, `make_query_dir_resp`: a link whose target is gone is listed as the link; the listing
   ended there.
7. `src/nix/backend.rs`, lock control: a request is answered `SUCCESS`, as FreeRDP does, without locking; it
   got no answer at all.
8. `src/nix/backend.rs`, `create_drive`: a file opens for the access the server asks for. An existing one
   (`FILE_OPEN`) used to open to read only, so nothing in it could be changed, and `FILE_OPEN_IF` always asked
   for writing, so a file this user may only read didn't open. `FILE_SUPERSEDE` replaces what was in the file
   (it was added to), `FILE_DELETE_ON_CLOSE` deletes (xrdp deletes that way), and a failure is told by its own
   status (`NO_SUCH_FILE`, `OBJECT_NAME_COLLISION`, `ACCESS_DENIED` …), which programs go by; all of them were
   `UNSUCCESSFUL`.
9. `src/nix/backend.rs`, `query_directory`: any pattern works (`*.txt`, `a?`, and `<`, `>`, `"`, which Windows
   puts in their place), not only one that ends in `*`; a file that goes while the folder is listed, or a name
   that isn't UTF-8, no longer ends the listing; "Date modified" is the time of the last change (it was that of
   the last read); all four forms of a listing are answered; a folder other than the root has `.` and `..`,
   first; and the folder's handle isn't left open in programs the app starts.
10. `src/nix/backend.rs`: a write writes all of it, a flush flushes (it was `NOT_SUPPORTED`; on a macOS network
    volume, which refuses the kind std asks for, with a plain `fsync`), and a handle goes on under the new name
    after a rename, so that deleting through it doesn't miss.
11. `src/nix/backend.rs`, `still_there`: a rename or a delete through a handle, and a listing that goes on, only
    go by the path the handle was opened by while that still leads to what the handle is open on. With the folders
    on the way renamed since, it could lead through a link out of the shared folder.
12. `src/windows/directory.rs`, `query_path`: a pattern may have `<`, `>` and `"` (see 9). They were refused, so
    `dir *.txt` on the server found nothing.

A folder can't be given a drive letter of its own instead (`subst`): Windows refuses to open such a letter
with `OBJ_DONT_REPARSE` (`STATUS_REPARSE_POINT_ENCOUNTERED`), which this backend uses for every open.

Not copied: the crate's tests and changelog. The workspace values its `Cargo.toml` inherited are written
out, and its IronRDP dependencies come from the same commit.

## Leaving it

Once an IronRDP release (or the commit Submarine moves to) can share a folder on Windows, delete this
folder and depend on `ironrdp-rdpdr-native` from IronRDP again.

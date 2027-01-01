# vnc-rs, vendored

A copy of [vnc-rs](https://github.com/HsuJv/vnc-rs) 0.6.0 as published on crates.io, the VNC client library
Submarine's VNC tab uses (`src/vnc_client.rs`). MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`).

## The changes

1. One request more: `X11Event::RefreshRect(Rect)` asks the server for a full (non-incremental) update of
   one part of the screen, clipped to it (`src/event.rs`, `src/client/connection.rs`, `input_message`). The
   library only asked for the whole screen, incrementally (`Refresh`) or not (`FullRefresh`). The VNC tab
   asks for an 8×8 corner every 2 seconds and times the answer, for its connection mark: a server must
   answer such a request at once, and the answer is a few hundred bytes.
2. A resize that timed out no longer stops all later ones for good (`src/client/resize.rs`, `observe`).
   After a timeout the library refuses to resize (`ResizeError::Uncertain`) until the outcome is known;
   it now counts the server's late answer to that request (reason "this client", nothing pending) as
   knowing it. Before, the session could never resize again. Tested in `resize.rs`
   (`the_late_answer_to_a_timed_out_resize_lets_the_next_one_go`).
3. The ZRLE decoder reads from a buffer of 16 KiB (`BufferedZlib` in `src/codec/zlib.rs`, used by
   `src/codec/zrle.rs`). It called the inflater for each pixel and each run length. A full 1920×1080 update of
   raw tiles took 108 ms instead of 182 (medians of 15, release build). Data left over after an update is an
   error, as leftover input was. Tested in `src/codec/zrle/tests.rs`.
4. A screen may have 4096×4096 pixels in all (`src/limits.rs`), so a 5K one or two 4K ones side by side open;
   the library stopped at 3840×2160. A larger one is an error that says so (`VncError::ScreenTooLarge`).
5. The two directions of the connection run at once (`src/client/connection.rs`,
   `async_connection_process_loop`). The library read nothing while it sent, so a long paste to a server that
   reads nothing while it sends its picture (x11vnc) stood still until the server gave up. Tested in
   `src/client/connection/tests.rs`.

Submarine doesn't offer TRLE: `src/codec/trle.rs` reads it as if it were ZRLE without the compression (a length
first, tiles of 64×64), which isn't what RFC 6143 says, so a server that chose it ended the session.

Not copied: the crate's `tests/` folder and examples (its `[[test]]` and dev-dependencies are left out of
`Cargo.toml`, which is written out by hand from the published one). The unit tests inside `src/` are kept.

## Leaving it

Once a vnc-rs release can ask for an update of a part of the screen, delete this folder and depend on
`vnc-rs` from crates.io again.

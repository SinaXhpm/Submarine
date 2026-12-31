//! A terminal on this computer for its life (#442), like a telnet or SSH terminal's pump: the pseudo console's
//! output → coalesced `terminal-output-{id}` events, paced by what the page has drawn (ssh_manager::Outflow); keys
//! and resizes → the console; then `terminal-closed-{id}`, with `shell_ended` when the shell ended rather than the
//! tab, and `exited` when its terminal may close with it (ssh_manager::left_by_exit). The console's pipes block, so a thread reads and a thread writes; a third one notices the shell's end and
//! closes the console, which is what ends its output.

use crate::local_term::Pty;
use crate::ssh_manager::{emit_terminal_batch, emit_terminal_closed, left_by_exit, page_end, Outflow, PageDrawn, PtySize, TerminalCommand};
use std::io::{Read, Write};
use std::sync::Arc;
use tauri::AppHandle;
use tokio::sync::{mpsc, oneshot, watch};

/// How long a closed console's shell gets to end before it is ended.
const END_GRACE_MS: u32 = 5000;

pub async fn run_pump(
    app: AppHandle,
    terminal_id: String,
    page: Arc<PageDrawn>,
    pty: Pty,
    mut log: Option<crate::session_log::SessionLog>,
    mut rx: mpsc::Receiver<TerminalCommand>,
    mut resize_rx: watch::Receiver<PtySize>,
) {
    let opened = std::time::Instant::now();
    let pty = Arc::new(pty);
    let (Some(mut reader), Some(mut writer)) = (pty.take_reader(), pty.take_writer()) else {
        emit_terminal_closed(&app, &terminal_id, serde_json::json!({ "shell_ended": true }));
        return;
    };
    // Output: chunks from a reading thread. A full queue stops it reading, so the shell waits for the page.
    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(32);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if chunk_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    // The shell's end: then the console is closed, and its last output and the end of it come through the reader.
    let (ended_tx, mut ended_rx) = oneshot::channel::<Option<u32>>();
    let watcher = Arc::clone(&pty);
    std::thread::spawn(move || {
        let code = watcher.wait(None);
        watcher.close();
        let _ = ended_tx.send(code);
    });
    // Keys: written by a thread of their own, in order. The queue has no
    // limit: the pipe to the console blocks while a program there doesn't
    // read what it's given, and waiting for it here would stop the output
    // below — which is what lets that program read on — so keys would have to
    // be dropped instead, and typing would go missing without a word.
    let (key_tx, mut key_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Some(keys) = key_rx.blocking_recv() {
            if writer.write_all(&keys).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    const FLUSH_CAP: usize = 256 * 1024;
    const FLUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(8);
    let park = || tokio::time::Instant::now() + std::time::Duration::from_secs(24 * 3600);
    let flush_timer = tokio::time::sleep_until(park());
    tokio::pin!(flush_timer);
    let mut out: Vec<u8> = Vec::new();
    // Numbers in control sequences are cut down, as in an SSH terminal (term_filter.rs).
    let mut limiter = crate::term_filter::CsiLimiter::default();
    let mut flow = Outflow::default();
    let mut flush = |b: &mut Vec<u8>| emit_terminal_batch(&app, &terminal_id, b);
    let mut exit_code: Option<u32> = None;
    // Whether the shell ended by itself, rather than the tab closing it.
    let shell_ended = loop {
        let was_empty = out.is_empty();
        tokio::select! {
            chunk = chunk_rx.recv() => match chunk {
                // The console's output is over: the shell ended (or the console was closed under it).
                None => break true,
                Some(text) => {
                    // The session log gets the text, before the filter (session_log.rs).
                    if let Some(log) = log.as_mut() {
                        log.write(&text);
                    }
                    let size = *resize_rx.borrow();
                    limiter.set_size(size.cols, size.rows);
                    limiter.filter(&text, &mut out);
                }
            },
            code = &mut ended_rx, if exit_code.is_none() => {
                // Its last output still comes; the reader's end ends the loop.
                exit_code = Some(code.ok().flatten().unwrap_or(0));
                continue;
            }
            cmd = rx.recv() => match cmd {
                Some(TerminalCommand::Data(keys)) => {
                    page.keys(&keys);
                    let _ = key_tx.send(keys);
                    continue;
                }
                // The tab closed its terminal.
                None => break false,
            },
            changed = resize_rx.changed() => {
                if changed.is_err() {
                    break false;
                }
                let size = *resize_rx.borrow();
                pty.resize(size.cols.min(u16::MAX as u32) as u16, size.rows.min(u16::MAX as u32) as u16);
                continue;
            }
            _ = &mut flush_timer => {
                let next = if flow.send(&mut out, &page, &mut flush) { park() } else { flow.wait_until() };
                flush_timer.as_mut().reset(next);
                continue;
            }
            // The page drew some, or keys were typed.
            _ = page.news.notified() => {
                if page.take_typed() {
                    flow.typed(&page);
                }
                if page.take_interrupt() {
                    flow.interrupted(&mut out, &page);
                }
                if flow.holds() {
                    let next = if flow.send(&mut out, &page, &mut flush) { park() } else { flow.wait_until() };
                    flush_timer.as_mut().reset(next);
                }
                continue;
            }
        }
        if out.len() >= FLUSH_CAP {
            let next = if flow.send(&mut out, &page, &mut flush) { park() } else { flow.wait_until() };
            flush_timer.as_mut().reset(next);
        } else if was_empty && !out.is_empty() {
            flush_timer.as_mut().reset(tokio::time::Instant::now() + FLUSH_WINDOW);
        }
    };
    flow.finish(&mut out, &page, &mut flush);
    page_end(&terminal_id, &page);
    drop(key_tx);
    if !shell_ended {
        // The tab closed it: the console goes, and with it the shell; one that hangs on is ended.
        let closing = Arc::clone(&pty);
        std::thread::spawn(move || {
            closing.close();
            if closing.wait(Some(END_GRACE_MS)).is_none() {
                closing.kill();
            }
        });
    }
    drop(chunk_rx);
    if page.superseded() {
        return;
    }
    if shell_ended {
        let lasted = opened.elapsed();
        let code = match exit_code {
            Some(code) => Some(code),
            None => tokio::task::spawn_blocking({
                let pty = Arc::clone(&pty);
                move || pty.wait(Some(2000))
            })
            .await
            .ok()
            .flatten(),
        };
        emit_terminal_closed(&app, &terminal_id, serde_json::json!({ "shell_ended": true, "exit_code": code, "exited": left_by_exit(code.is_some(), lasted) }));
    } else {
        emit_terminal_closed(&app, &terminal_id, serde_json::json!({}));
    }
}

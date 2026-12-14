//! Tabs in windows of their own (desktop): a server tab, or one terminal of
//! an SSH tab, moves out of its window into a new one, and back when that one
//! is closed. Its session goes with it, still connected: the view leaves one
//! window and the other takes it over (src/util/detach.ts).
//!
//! A move: the new window opens and loads first (`detach_open`), and asks for
//! its tab (`detach_take`, which waits). Only then does the view it comes from
//! stop, hand over its state as a package (JSON the page makes:
//! `detach_give`) and go, so the gap between the two is short. Meanwhile a
//! terminal's output waits (`terminal_hold`) and a screen's frames are
//! dropped (`screen_park`), so none of it goes to a window that's gone or
//! isn't listening yet.
//!
//! Back: the window hands its tab's package over (`detach_return`) and
//! closes; the window it goes to is told (`detach-returned`) and takes it
//! (`detach_take_back`). A window lost any other way (a reload, a crash) is
//! told of with `detach-window-closed`, so the tab it had can open again.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;

/// The main window's label (the one its config gets).
pub const MAIN: &str = "main";
/// The labels of the windows tabs move into: `detached-1`, `detached-2`, …
pub const LABEL_PREFIX: &str = "detached-";
/// How long a new window waits for its tab (`detach_take`).
const TAKE_WAIT: Duration = Duration::from_secs(30);
/// How long a package handed back waits to be taken.
const BACK_KEEP: Duration = Duration::from_secs(60);
/// Where the pointer holds a window a tab was dragged out into: in its title
/// bar, this far from its top left corner (logical pixels).
#[cfg(desktop)]
const GRAB: (f64, f64) = (120.0, 18.0);
/// A window opened from the menu or a key: this far down and right of the one
/// it leaves (logical pixels).
#[cfg(desktop)]
const STEP: f64 = 32.0;

/// The tabs on their way, by window.
#[derive(Default)]
pub struct Detach(Mutex<State>);

#[derive(Default)]
struct State {
    /// The last number a window or a package back was given.
    count: u64,
    /// New windows waiting for their tab (`detach_take`), by label.
    waiting: HashMap<String, oneshot::Sender<serde_json::Value>>,
    /// Packages handed back, by key: where they go, and the package.
    back: HashMap<String, (Back, serde_json::Value)>,
    /// Windows that have loaded their page: another load is a reload, and
    /// the tab they had is lost.
    loaded: HashSet<String>,
    /// Windows closing on purpose (their tab went back, or the app asked):
    /// not lost.
    closing: HashSet<String>,
}

/// What `detach-returned` tells: the package's key, the window it left, and
/// where it goes (as the page put it: the session, the terminal).
#[derive(Clone, serde::Serialize)]
pub struct Back {
    key: String,
    from: String,
    to: serde_json::Value,
}

impl Detach {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A window tabs move into.
fn is_detached(label: &str) -> bool {
    label.starts_with(LABEL_PREFIX)
}

/// Opens a window for a tab, titled `title`: under the mouse pointer when
/// `at_pointer` (a tab dragged out), else beside the window asking. Once it
/// has loaded it says so (`detach-ready` with its label) and waits for the
/// tab (`detach_give`). Its label.
#[tauri::command]
pub async fn detach_open(app: AppHandle, window: tauri::WebviewWindow, detach: tauri::State<'_, Detach>, title: String, at_pointer: bool) -> Result<String, String> {
    let label = {
        let mut state = detach.state();
        state.count += 1;
        format!("{LABEL_PREFIX}{}", state.count)
    };
    let title: String = title.chars().filter(|c| !c.is_control()).take(200).collect();
    open_window(&app, &window, &label, &title, at_pointer)?;
    Ok(label)
}

#[cfg(desktop)]
fn open_window(app: &AppHandle, from: &tauri::WebviewWindow, label: &str, title: &str, at_pointer: bool) -> Result<(), String> {
    // The main window's config, so the new one is made as it was (the same
    // WebView2 settings: a browser process takes one set).
    let mut config = app.config().app.windows.first().cloned().ok_or("There's no window to copy")?;
    config.label = label.to_string();
    config.title = title.to_string();
    config.center = false;
    config.x = None;
    config.y = None;
    config.visible = false;
    config.maximized = false;
    // As big as the window it leaves, unless that one fills the screen.
    if let (Ok(size), Ok(scale), Ok(false)) = (from.inner_size(), from.scale_factor(), from.is_maximized()) {
        let size = size.to_logical::<f64>(scale);
        config.width = size.width.max(config.min_width.unwrap_or(0.0));
        config.height = size.height.max(config.min_height.unwrap_or(0.0));
    }
    let window = tauri::WebviewWindowBuilder::from_config(app, &config).and_then(|b| b.build()).map_err(|e| e.to_string())?;
    if let Some(at) = placement(app, from, &window, at_pointer) {
        let _ = window.set_position(at);
    }
    window.show().map_err(|e| e.to_string())?;
    let _ = window.set_focus();
    Ok(())
}

#[cfg(mobile)]
fn open_window(_app: &AppHandle, _from: &tauri::WebviewWindow, _label: &str, _title: &str, _at_pointer: bool) -> Result<(), String> {
    Err("Tabs can't have windows of their own here".into())
}

/// Where a new window goes: its title bar under the pointer, or a step down
/// and right of the window it leaves; within the screen either way.
#[cfg(desktop)]
fn placement(app: &AppHandle, from: &tauri::WebviewWindow, window: &tauri::WebviewWindow, at_pointer: bool) -> Option<tauri::PhysicalPosition<i32>> {
    let size = window.outer_size().ok()?;
    let (x, y, monitor) = if at_pointer {
        let p = app.cursor_position().ok()?;
        let monitor = app.monitor_from_point(p.x, p.y).ok().flatten();
        let scale = monitor.as_ref().map_or(1.0, |m| m.scale_factor());
        (p.x - GRAB.0 * scale, p.y - GRAB.1 * scale, monitor)
    } else {
        let at = from.outer_position().ok()?;
        let scale = from.scale_factor().unwrap_or(1.0);
        (f64::from(at.x) + STEP * scale, f64::from(at.y) + STEP * scale, from.current_monitor().ok().flatten())
    };
    let (mut x, mut y) = (x.round() as i32, y.round() as i32);
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let right = area.position.x.saturating_add(area.size.width as i32);
        let bottom = area.position.y.saturating_add(area.size.height as i32);
        x = x.min(right - size.width as i32).max(area.position.x);
        y = y.min(bottom - size.height as i32).max(area.position.y);
    }
    Some(tauri::PhysicalPosition::new(x, y))
}

/// The tab for the window asking, once the window it leaves has handed it
/// over (`detach_give`). Says `detach-ready` first. Nothing when none came
/// within TAKE_WAIT, or the window wasn't opened for one.
#[tauri::command]
pub async fn detach_take(app: AppHandle, window: tauri::WebviewWindow, detach: tauri::State<'_, Detach>) -> Result<Option<serde_json::Value>, String> {
    let label = window.label().to_string();
    if !is_detached(&label) {
        return Ok(None);
    }
    let (tx, rx) = oneshot::channel();
    detach.state().waiting.insert(label.clone(), tx);
    let _ = app.emit("detach-ready", &label);
    let package = tokio::time::timeout(TAKE_WAIT, rx).await.ok().and_then(Result::ok);
    // Gone, whatever came: a package given after this is refused.
    detach.state().waiting.remove(&label);
    Ok(package)
}

/// Hands a tab over to the window opened for it, which waits (`detach_take`).
/// An error when it doesn't wait (any more): the tab stays where it is.
#[tauri::command]
pub async fn detach_give(detach: tauri::State<'_, Detach>, label: String, package: serde_json::Value) -> Result<(), String> {
    let waiting = detach.state().waiting.remove(&label);
    match waiting.map(|tx| tx.send(package)) {
        Some(Ok(())) => Ok(()),
        _ => Err("The new window isn't there any more".into()),
    }
}

/// A terminal is moving to another window: its output waits from here on,
/// behind what went already (`terminal-fence-{id}` marks the line, with the
/// number this gives), until `terminal_release`.
#[tauri::command]
pub async fn terminal_hold(app: AppHandle, terminal_id: String) -> Result<u64, String> {
    Ok(crate::ssh_manager::hold_terminal(&app, &terminal_id))
}

/// The terminal's view is listening again (in its new window, or its old one
/// after a move that broke off): what waited goes to it, in order. False when
/// nothing was held (any more).
#[tauri::command]
pub async fn terminal_release(app: AppHandle, terminal_id: String) -> Result<bool, String> {
    Ok(crate::ssh_manager::release_terminal(&app, &terminal_id))
}

/// The tab in the window asking goes back: `package` waits for the window it
/// goes to (`to`, as the page put it), which `detach-returned` tells; and
/// this window closes.
#[tauri::command]
pub async fn detach_return(app: AppHandle, window: tauri::WebviewWindow, detach: tauri::State<'_, Detach>, package: serde_json::Value, to: serde_json::Value) -> Result<(), String> {
    let from = window.label().to_string();
    if !is_detached(&from) {
        return Err("This window's tabs have nowhere to go back to".into());
    }
    let back = {
        let mut state = detach.state();
        state.count += 1;
        let back = Back { key: format!("back-{}", state.count), from: from.clone(), to };
        state.back.insert(back.key.clone(), (back.clone(), package));
        state.closing.insert(from);
        back
    };
    let _ = app.emit("detach-returned", &back);
    // Not taken by then (its session ended meanwhile, say): let go.
    let (app_later, key) = (app.clone(), back.key);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(BACK_KEEP).await;
        app_later.state::<Detach>().state().back.remove(&key);
    });
    window.destroy().map_err(|e| e.to_string())
}

/// A package `detach-returned` told of. Once.
#[tauri::command]
pub async fn detach_take_back(detach: tauri::State<'_, Detach>, key: String) -> Result<Option<serde_json::Value>, String> {
    Ok(detach.state().back.remove(&key).map(|(_, package)| package))
}

/// The packages handed back and not taken yet: one may have come while the
/// view it goes to was moving itself.
#[tauri::command]
pub async fn detach_backs(detach: tauri::State<'_, Detach>) -> Result<Vec<Back>, String> {
    Ok(detach.state().back.values().map(|(back, _)| back.clone()).collect())
}

/// Brings a window of this app to the front. False when it isn't there.
#[tauri::command]
pub async fn detach_focus(app: AppHandle, label: String) -> Result<bool, String> {
    if label != MAIN && !is_detached(&label) {
        return Ok(false);
    }
    let Some(window) = app.get_webview_window(&label) else {
        return Ok(false);
    };
    // A phone or tablet has no minimized windows (nor `unminimize`).
    #[cfg(desktop)]
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.show();
    let _ = window.set_focus();
    Ok(true)
}

/// Closes windows tabs moved into, without telling of them as lost: the ones
/// in `labels`, or all of them (the profile locks).
#[tauri::command]
pub async fn detach_close(app: AppHandle, detach: tauri::State<'_, Detach>, labels: Option<Vec<String>>) -> Result<(), String> {
    let windows: Vec<_> = app.webview_windows().into_iter().filter(|(label, _)| is_detached(label) && labels.as_ref().is_none_or(|l| l.contains(label))).collect();
    {
        let mut state = detach.state();
        for (label, _) in &windows {
            state.closing.insert(label.clone());
        }
    }
    for (_, window) in windows {
        let _ = window.destroy();
    }
    Ok(())
}

/// Whether the mouse pointer is over the window `label` (a tab's window
/// dragged back by its chip), and not over the window asking.
#[tauri::command]
pub async fn detach_pointer_over(app: AppHandle, window: tauri::WebviewWindow, label: String) -> Result<bool, String> {
    let Ok(p) = app.cursor_position() else { return Ok(false) };
    let Some(target) = app.get_webview_window(&label) else { return Ok(false) };
    let over = |w: &tauri::WebviewWindow| -> bool {
        let (Ok(at), Ok(size)) = (w.outer_position(), w.outer_size()) else { return false };
        let visible = w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false);
        visible
            && p.x >= f64::from(at.x)
            && p.y >= f64::from(at.y)
            && p.x < f64::from(at.x) + f64::from(size.width)
            && p.y < f64::from(at.y) + f64::from(size.height)
    };
    Ok(over(&target) && !over(&window))
}

/// A window started loading its page (`on_page_load`). For a window tabs
/// moved into, a second load is a reload: the tab it had is gone from it,
/// so it closes, and is told of as lost.
pub fn page_loading(webview: &tauri::Webview) {
    let label = webview.label().to_string();
    if !is_detached(&label) {
        return;
    }
    let app = webview.app_handle();
    let first = app.state::<Detach>().state().loaded.insert(label.clone());
    if !first {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
    }
}

/// The main window is starting over (a reload): the tabs in other windows
/// go with what it had open.
pub fn close_all(app: &AppHandle) {
    let windows: Vec<_> = app.webview_windows().into_iter().filter(|(label, _)| is_detached(label)).collect();
    {
        let detach = app.state::<Detach>();
        let mut state = detach.state();
        for (label, _) in &windows {
            state.closing.insert(label.clone());
        }
    }
    for (_, window) in windows {
        let _ = window.destroy();
    }
}

/// A window is gone. The main window takes the app with it (the windows
/// tabs moved into have nothing left to go back to). One tabs moved into
/// that didn't close on purpose is told of: `detach-window-closed` with its
/// label.
#[cfg(desktop)]
pub fn destroyed(app: &AppHandle, label: &str) {
    if label == MAIN {
        app.exit(0);
        return;
    }
    if !is_detached(label) {
        return;
    }
    let lost = {
        let detach = app.state::<Detach>();
        let mut state = detach.state();
        state.loaded.remove(label);
        state.waiting.remove(label);
        !state.closing.remove(label)
    };
    if lost {
        let _ = app.emit("detach-window-closed", label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_windows_tabs_move_into_count_as_such() {
        assert!(is_detached("detached-1"));
        assert!(is_detached(&format!("{LABEL_PREFIX}12")));
        assert!(!is_detached(MAIN));
        assert!(!is_detached("detached"));
    }
}

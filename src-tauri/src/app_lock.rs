//! The passcode: a profile left open asks for it once Submarine was minimized
//! for long, or wasn't used for long. Each of the two has a wait of its own,
//! and is off until the user turns it on for a profile, on one device; never
//! synced, exported or backed up.
//!
//! It isn't Lock: the profile stays open and its sessions stay connected, with
//! the vault's key still in memory. What it stops is somebody at the keyboard:
//! every window shows the lock screen (src/components/AppLock.tsx) until the
//! passcode, or the profile's password, is typed. The page draws it, but
//! whether it is up, and whether what was typed is right, is decided here.
//!
//! "Minimized" is every window of the app minimized or hidden, which this looks
//! at itself every `LOOK_EVERY`: a hidden page's timers are slowed down. On a
//! phone it's the app in the background, which the system tells. "Not used" is
//! no key, mouse or touch in any of the windows, which their pages tell
//! (`app_lock_used`). Time the computer slept counts for both (`Since`).
//!
//! What's kept of the passcode is a check value that needs the vault's key too
//! (`check_value`), so the file alone doesn't tell whether a guess is right.
//! The file also keeps that the lock screen is up, and the wrong tries so far:
//! closing the app and starting it again gets nobody around it when the
//! profile opens by itself (quick_unlock.rs, `AUTO_METHOD`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use rand::Rng;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};
use zeroize::Zeroizing;

use crate::{quick_unlock::ct_eq, DbState, SALT_LEN};

const FILE_VERSION: u8 = 1;
/// The shortest and longest wait that can be set: a minute, a week.
const MIN_WAIT_SECS: u64 = 60;
const MAX_WAIT_SECS: u64 = 7 * 24 * 60 * 60;
/// In characters.
const MIN_PASSCODE: usize = 4;
/// After this many wrong tries in a row the passcode isn't taken any more: it
/// can be short enough to guess. The profile's password still is.
const MAX_TRIES: u32 = 5;
/// How often this looks whether a wait has run out. On a phone that's only for
/// the time without use, which can take a moment longer.
const LOOK_EVERY: Duration = Duration::from_secs(if cfg!(desktop) { 1 } else { 5 });

/// What the page tells apart.
const WRONG: &str = "[APP_LOCK] WRONG";
/// The passcode isn't taken any more, only the profile's password.
const PASSWORD_ONLY: &str = "[APP_LOCK] PASSWORD_ONLY";
/// This change makes it weaker, so it takes the passcode or the password.
const NEEDS_PROOF: &str = "[APP_LOCK] NEEDS_PROOF";

/// Whether this system tells when a window is minimized. A Wayland desktop
/// doesn't, so the page says there that this can't work (`note_display`).
static MINIMIZE_TOLD: AtomicBool = AtomicBool::new(true);

/// What brings the lock screen up: so many seconds minimized, so many without
/// use. None: not for that.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waits {
    minimized_secs: Option<u64>,
    idle_secs: Option<u64>,
}

impl Waits {
    fn any(&self) -> bool {
        self.minimized_secs.is_some() || self.idle_secs.is_some()
    }

    fn check(&self) -> Result<(), String> {
        let fits = |secs: Option<u64>| secs.is_none_or(|s| (MIN_WAIT_SECS..=MAX_WAIT_SECS).contains(&s));
        if fits(self.minimized_secs) && fits(self.idle_secs) { Ok(()) } else { Err("[APP_LOCK] BAD_TIME".into()) }
    }

    /// One of them is longer than in `now`, or gone.
    fn weaker_than(&self, now: &Waits) -> bool {
        let later = |new: Option<u64>, old: Option<u64>| old.is_some_and(|old| new.is_none_or(|new| new > old));
        later(self.minimized_secs, now.minimized_secs) || later(self.idle_secs, now.idle_secs)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct LockFile {
    v: u8,
    /// The vault's salt when this was set up (hex): a vault replaced since
    /// (imported again) has another key, and the passcode can't be checked.
    vault_salt: String,
    waits: Waits,
    /// Only digits: a phone shows its number keys for it.
    digits: bool,
    /// The passcode's own salt and its check value (hex).
    salt: String,
    check: String,
    /// Wrong tries since the last right one.
    failed: u32,
    /// The lock screen is up.
    locked: bool,
}

/// A moment, on two clocks: the steady one stops while the computer sleeps
/// (macOS and Linux), and the other one can be set back.
#[derive(Clone, Copy)]
struct Since {
    steady: Instant,
    clock: SystemTime,
}

impl Since {
    fn now() -> Self {
        Self { steady: Instant::now(), clock: SystemTime::now() }
    }

    /// How long ago that was: the longer of the two.
    fn lasted(&self) -> Duration {
        self.steady.elapsed().max(self.clock.elapsed().unwrap_or_default())
    }
}

#[derive(Default)]
struct State {
    /// The open profile's name and what is set for it.
    profile: Option<String>,
    file: Option<LockFile>,
    /// Out of sight since then.
    away: Option<Since>,
    /// The last key, mouse or touch in any window.
    used: Option<Since>,
    /// Goes up whenever `profile` or `file` is another one, so a watch that no
    /// longer fits ends (`watch`).
    epoch: u64,
}

impl State {
    /// Brings the lock screen up if one of the waits has run out. True when it
    /// comes up now.
    fn due(&mut self) -> bool {
        let Some(file) = self.file.as_mut().filter(|f| !f.locked) else {
            self.away = None;
            return false;
        };
        let over = |since: Option<Since>, secs: Option<u64>| {
            since.zip(secs).is_some_and(|(since, secs)| since.lasted() >= Duration::from_secs(secs))
        };
        if !over(self.away, file.waits.minimized_secs) && !over(self.used, file.waits.idle_secs) {
            return false;
        }
        self.away = None;
        file.locked = true;
        true
    }

    /// What was seen of the windows just now. True when the lock screen comes
    /// up with it. Also as they come back into sight, so it doesn't matter
    /// whether anybody looked in between (the computer slept, the phone's
    /// system stopped the app).
    fn seen(&mut self, out_of_sight: bool) -> bool {
        if self.due() {
            return true;
        }
        if !out_of_sight {
            self.away = None;
        } else if self.away.is_none() && self.file.as_ref().is_some_and(|f| !f.locked) {
            self.away = Some(Since::now());
        }
        false
    }

    /// A key, the mouse or a touch just now. True when the lock screen comes up
    /// with it: the wait had run out, and nobody looked in between.
    fn in_use(&mut self) -> bool {
        if self.due() {
            return true;
        }
        self.used = Some(Since::now());
        false
    }

    /// It's the user: no lock screen, and both waits start over. True when that
    /// is something to keep and to tell.
    fn verified(&mut self) -> bool {
        self.away = None;
        self.used = Some(Since::now());
        let Some(file) = self.file.as_mut().filter(|f| f.locked || f.failed > 0) else { return false };
        file.locked = false;
        file.failed = 0;
        true
    }

    fn status(&self) -> Status {
        let file = self.file.as_ref();
        Status {
            on: file.is_some(),
            waits: file.map(|f| f.waits).unwrap_or_default(),
            digits: file.is_some_and(|f| f.digits),
            locked: file.is_some_and(|f| f.locked),
            password_only: file.is_some_and(|f| f.failed >= MAX_TRIES),
            minimize_told: MINIMIZE_TOLD.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
pub struct AppLock {
    state: Mutex<State>,
    /// One check at a time, so tries made at once still count one by one.
    checking: tokio::sync::Mutex<()>,
}

impl AppLock {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What the page knows of it. Also the payload of `app-lock`, told to every
/// window when it changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    on: bool,
    waits: Waits,
    digits: bool,
    locked: bool,
    password_only: bool,
    /// See `MINIMIZE_TOLD`.
    minimize_told: bool,
}

// ---------------------------------------------------------------------------
// The file.
// ---------------------------------------------------------------------------

fn file_for(app: &tauri::AppHandle, name: &str) -> Result<PathBuf, String> {
    crate::validate_profile_name(name)?;
    let dir = app.path().app_data_dir().map_err(|e| format!("[SYSTEM] APP_DATA_DIR_NOT_FOUND: {e}"))?;
    Ok(dir.join("app-lock").join(format!("{name}.json")))
}

fn read_file(path: &Path) -> Option<LockFile> {
    let file: LockFile = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (file.v == FILE_VERSION).then_some(file)
}

fn write_file(path: &Path, file: &LockFile) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("[FILE] WRITE_FAILED: {e}");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("[FILE] DIR_CREATION_FAILED: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(file).map_err(|e| e.to_string())?).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(failed)
}

/// Removes the file. One that isn't there is fine.
fn remove_file(path: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(path.with_extension("json.tmp"));
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("[FILE] REMOVE_FAILED: {e}")),
        _ => Ok(()),
    }
}

/// The profile is deleted.
pub fn forget(app: &tauri::AppHandle, name: &str) {
    let _ = file_for(app, name).and_then(|path| remove_file(&path));
}

/// Saves what is set now. Best effort: the lock screen goes by what is in
/// memory, the file is for the next start.
fn keep(app: &tauri::AppHandle, state: &State) {
    if let (Some(name), Some(file)) = (&state.profile, &state.file) {
        if let Err(e) = file_for(app, name).and_then(|path| write_file(&path, file)) {
            eprintln!("[BACKEND] the passcode lock's file wasn't saved: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// The passcode.
// ---------------------------------------------------------------------------

/// What is kept of a passcode: made slow to guess (Argon2id, like the
/// profile's password), then bound to the vault's key.
fn check_value(passcode: &str, salt: &[u8; SALT_LEN], key: &[u8; 32]) -> Result<[u8; 32], String> {
    let slow = Zeroizing::new(crate::derive_key(passcode, salt)?);
    let mut out = [0u8; 32];
    hkdf::Hkdf::<sha2::Sha256>::new(Some(slow.as_ref()), key)
        .expand(b"submarine passcode v1", &mut out)
        .map_err(|_| "[CRYPTO] HKDF".to_string())?;
    Ok(out)
}

fn is_passcode(file: &LockFile, typed: &str, key: &[u8; 32]) -> Result<bool, String> {
    let salt: [u8; SALT_LEN] = hex::decode(&file.salt).ok().and_then(|s| s.try_into().ok()).ok_or("[APP_LOCK] BAD_FILE")?;
    let check = hex::decode(&file.check).map_err(|_| "[APP_LOCK] BAD_FILE")?;
    Ok(ct_eq(&check_value(typed, &salt, key)?, &check))
}

/// The open profile's key and its vault's salt.
fn open_vault(app: &tauri::AppHandle) -> Result<(Zeroizing<[u8; 32]>, [u8; SALT_LEN]), String> {
    let db = app.state::<DbState>();
    let key = db.master_key.lock().map_err(|_| "[STATE] LOCK_FAILED_KEY")?.clone().ok_or("[STATE] LOCKED")?;
    let salt = (*db.salt.lock().map_err(|_| "[STATE] LOCK_FAILED_SALT")?).ok_or("[STATE] LOCKED")?;
    Ok((key, salt))
}

/// Whether `typed` is the passcode, or the profile's password. A wrong one
/// counts (and is kept) as long as the passcode is still taken; a right one
/// starts the count over.
async fn prove(app: &tauri::AppHandle, typed: Zeroizing<String>) -> Result<(), String> {
    let lock = app.state::<AppLock>();
    let _one = lock.checking.lock().await;
    let (epoch, file) = {
        let state = lock.state();
        (state.epoch, state.file.clone().ok_or("[APP_LOCK] OFF")?)
    };
    let (key, vault_salt) = open_vault(app)?;
    let passcode_taken = file.failed < MAX_TRIES;
    let right = tokio::task::spawn_blocking(move || -> Result<bool, String> {
        // A file that can't be read right still leaves the password.
        if passcode_taken && is_passcode(&file, &typed, &key).unwrap_or(false) {
            return Ok(true);
        }
        let derived = Zeroizing::new(crate::derive_key(&typed, &vault_salt)?);
        Ok(ct_eq(derived.as_ref(), key.as_ref()))
    })
    .await
    .map_err(|e| format!("[CRYPTO] KDF_JOIN: {e}"))??;

    let mut state = lock.state();
    // Another profile since, or turned off meanwhile.
    if state.epoch != epoch {
        return Err("[APP_LOCK] OFF".into());
    }
    let Some(file) = state.file.as_mut() else { return Err("[APP_LOCK] OFF".into()) };
    let before = file.failed;
    file.failed = if right { 0 } else { file.failed.saturating_add(1).min(MAX_TRIES) };
    let spent = file.failed >= MAX_TRIES;
    if file.failed != before {
        keep(app, &state);
    }
    match (right, spent) {
        (true, _) => Ok(()),
        (false, true) => Err(PASSWORD_ONLY.into()),
        (false, false) => Err(WRONG.into()),
    }
}

// ---------------------------------------------------------------------------
// What the page asks for.
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn app_lock_status(lock: tauri::State<'_, AppLock>) -> Result<Status, String> {
    Ok(lock.state().status())
}

/// Sets it for the open profile: `waits` as they are to be (none of them turns
/// it off), and `passcode` a new one (none keeps the one there is). A new
/// passcode, a longer wait and one turned off take `proof`, the passcode or
/// the profile's password: somebody who finds Submarine open can't quietly
/// take it away.
#[tauri::command]
pub async fn app_lock_set(app: tauri::AppHandle, lock: tauri::State<'_, AppLock>, waits: Waits, passcode: Option<String>, proof: Option<String>) -> Result<Status, String> {
    let passcode = passcode.map(Zeroizing::new);
    let proof = proof.map(Zeroizing::new);
    waits.check()?;
    if passcode.as_ref().is_some_and(|p| p.chars().count() < MIN_PASSCODE) {
        return Err("[APP_LOCK] TOO_SHORT".into());
    }
    let (epoch, weaker) = {
        let state = lock.state();
        (state.epoch, state.file.as_ref().is_some_and(|now| passcode.is_some() || waits.weaker_than(&now.waits)))
    };
    if weaker {
        prove(&app, proof.ok_or(NEEDS_PROOF)?).await?;
    }

    let (key, vault_salt) = open_vault(&app)?;
    let made = match passcode {
        Some(passcode) => {
            let mut salt = [0u8; SALT_LEN];
            rand::rng().fill_bytes(&mut salt);
            let digits = passcode.chars().all(|c| c.is_ascii_digit());
            let check = tokio::task::spawn_blocking(move || check_value(&passcode, &salt, &key))
                .await
                .map_err(|e| format!("[CRYPTO] KDF_JOIN: {e}"))??;
            Some((hex::encode(salt), hex::encode(check), digits))
        }
        None => None,
    };

    let status = {
        let mut state = lock.state();
        // The profile was locked, or another one opened, or this was set in
        // another window meanwhile.
        if state.epoch != epoch {
            return Err("[STATE] PROFILE_CHANGED".into());
        }
        let path = file_for(&app, state.profile.as_deref().ok_or("[STATE] NO_PROFILE_SELECTED")?)?;
        let file = match (made, &state.file) {
            _ if !waits.any() => None,
            (Some((salt, check, digits)), _) => {
                Some(LockFile { v: FILE_VERSION, vault_salt: hex::encode(vault_salt), waits, digits, salt, check, failed: 0, locked: false })
            }
            (None, Some(now)) => Some(LockFile { waits, ..now.clone() }),
            (None, None) => return Err("[APP_LOCK] NO_PASSCODE".into()),
        };
        // The file first: a lock that is gone at the next start, or back, would
        // be worse than a change that couldn't be made.
        match &file {
            Some(file) => write_file(&path, file)?,
            None => remove_file(&path)?,
        }
        state.file = file;
        state.away = None;
        state.used = Some(Since::now());
        state.epoch += 1;
        state.status()
    };
    watch(&app);
    let _ = app.emit("app-lock", &status);
    Ok(status)
}

/// A key, the mouse or a touch in a window, told every other second at most
/// (util/appLock.ts).
#[tauri::command]
pub async fn app_lock_used(app: tauri::AppHandle) -> Result<(), String> {
    change(&app, State::in_use);
    Ok(())
}

/// The lock screen's answer: the passcode, or the profile's password.
#[tauri::command]
pub async fn app_lock_unlock(app: tauri::AppHandle, lock: tauri::State<'_, AppLock>, typed: String) -> Result<(), String> {
    if !lock.state().status().locked {
        return Ok(());
    }
    let result = prove(&app, Zeroizing::new(typed)).await;
    if result.is_ok() {
        user_verified(&app);
    } else {
        // The other windows' lock screens say it too.
        let _ = app.emit("app-lock", &lock.state().status());
    }
    result
}

// ---------------------------------------------------------------------------
// What the rest of the app tells.
// ---------------------------------------------------------------------------

/// Which display this runs on, once, on the main thread (lib.rs, at setup).
#[cfg(target_os = "linux")]
pub fn note_display() {
    use gdk::prelude::DisplayExtManual as _;
    let wayland = gdk::Display::default().is_some_and(|display| display.backend().is_wayland());
    MINIMIZE_TOLD.store(!wayland, Ordering::Relaxed);
}

/// A profile has opened (`setup_master_db_inner`). Its lock screen comes back
/// if it was up when the app went, until whoever opened it says the user was
/// asked for something (`user_verified`).
pub fn profile_opened(app: &tauri::AppHandle, name: &str, vault_salt: &[u8; SALT_LEN]) {
    let file = file_for(app, name).ok().and_then(|path| read_file(&path)).filter(|f| f.vault_salt == hex::encode(vault_salt));
    replace(app, |epoch| State { profile: Some(name.to_string()), file, away: None, used: Some(Since::now()), epoch });
    watch(app);
}

/// The profile is closed. The file stays as it is.
pub fn profile_closed(app: &tauri::AppHandle) {
    replace(app, |epoch| State { epoch, ..State::default() });
}

/// Puts another state in place, given its epoch, and tells every window.
fn replace(app: &tauri::AppHandle, with: impl FnOnce(u64) -> State) {
    let lock = app.state::<AppLock>();
    let status = {
        let mut state = lock.state();
        *state = with(state.epoch + 1);
        state.status()
    };
    let _ = app.emit("app-lock", &status);
}

/// The user typed the passcode or the profile's password, or Windows Hello or
/// the fingerprint said it's them: no lock screen.
pub fn user_verified(app: &tauri::AppHandle) {
    change(app, State::verified);
}

/// The windows were seen, or the phone told (see `State::seen`).
pub fn seen(app: &tauri::AppHandle, out_of_sight: bool) {
    change(app, |state| state.seen(out_of_sight));
}

/// A window got the focus, so a wait that has just run out shows the lock
/// screen now, not at the next look.
#[cfg(desktop)]
pub fn window_focused(app: &tauri::AppHandle) {
    change(app, State::due);
}

/// Keeps the state and tells every window when `what` says it changed.
fn change(app: &tauri::AppHandle, what: impl FnOnce(&mut State) -> bool) {
    let lock = app.state::<AppLock>();
    let status = {
        let mut state = lock.state();
        if !what(&mut state) {
            return;
        }
        keep(app, &state);
        state.status()
    };
    let _ = app.emit("app-lock", &status);
}

/// Every window of the app is minimized or hidden. One that can't say counts
/// as in sight.
#[cfg(desktop)]
fn out_of_sight(app: &tauri::AppHandle) -> bool {
    let windows = app.webview_windows();
    !windows.is_empty() && windows.values().all(|w| w.is_minimized().unwrap_or(false) || !w.is_visible().unwrap_or(true))
}

/// Looks whether a wait has run out, for as long as what is set now stays set.
/// A phone's system tells when the app goes and comes back (lib.rs), so there
/// it's only for the time without use.
fn watch(app: &tauri::AppHandle) {
    let (epoch, waits) = {
        let lock = app.state::<AppLock>();
        let state = lock.state();
        let Some(file) = &state.file else { return };
        (state.epoch, file.waits)
    };
    let windows = cfg!(desktop) && waits.minimized_secs.is_some();
    if !windows && waits.idle_secs.is_none() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut every = tokio::time::interval(LOOK_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if app.state::<AppLock>().state().epoch != epoch {
                return;
            }
            #[cfg(desktop)]
            if windows {
                seen(&app, out_of_sight(&app));
                continue;
            }
            change(&app, State::due);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn file(minimized_secs: Option<u64>, idle_secs: Option<u64>) -> LockFile {
        let salt = [3u8; SALT_LEN];
        LockFile {
            v: FILE_VERSION,
            vault_salt: hex::encode([1u8; SALT_LEN]),
            waits: Waits { minimized_secs, idle_secs },
            digits: true,
            salt: hex::encode(salt),
            check: hex::encode(check_value("2468", &salt, &KEY).unwrap()),
            failed: 0,
            locked: false,
        }
    }

    fn state(minimized_secs: Option<u64>, idle_secs: Option<u64>) -> State {
        State { profile: Some("test".into()), file: Some(file(minimized_secs, idle_secs)), used: Some(Since::now()), ..State::default() }
    }

    /// That long ago.
    fn ago(secs: u64) -> Option<Since> {
        Some(Since { steady: Instant::now(), clock: SystemTime::now() - Duration::from_secs(secs) })
    }

    #[test]
    fn only_the_passcode_with_the_vaults_key_checks_out() {
        let f = file(Some(60), None);
        assert!(is_passcode(&f, "2468", &KEY).unwrap());
        assert!(!is_passcode(&f, "2469", &KEY).unwrap());
        assert!(!is_passcode(&f, "2468 ", &KEY).unwrap());
        // Another vault's key: the file alone tells nothing.
        assert!(!is_passcode(&f, "2468", &[8; 32]).unwrap());
    }

    #[test]
    fn it_locks_once_out_of_sight_long_enough() {
        let mut s = state(Some(600), None);
        assert!(!s.seen(true));
        assert!(s.away.is_some());
        s.away = ago(599);
        assert!(!s.seen(true));
        s.away = ago(600);
        assert!(s.seen(true));
        assert!(s.status().locked);
        // Told once.
        assert!(!s.seen(true));
        assert!(!s.seen(false));
        assert!(s.status().locked);
    }

    #[test]
    fn back_in_sight_in_time_starts_over() {
        let mut s = state(Some(600), None);
        s.away = ago(590);
        assert!(!s.seen(false));
        assert!(s.away.is_none());
        assert!(!s.seen(true));
        assert!(s.away.unwrap().lasted() < Duration::from_secs(60));
    }

    #[test]
    fn it_locks_once_not_used_long_enough() {
        let mut s = state(None, Some(600));
        s.used = ago(599);
        assert!(!s.seen(false));
        s.used = ago(600);
        assert!(s.seen(false));
        assert!(s.status().locked);
        assert!(!s.due());
    }

    #[test]
    fn use_in_time_starts_over_and_too_late_locks() {
        let mut s = state(None, Some(600));
        s.used = ago(590);
        assert!(!s.in_use());
        assert!(s.used.unwrap().lasted() < Duration::from_secs(60));
        // The computer slept: the first key after it isn't taken for use.
        s.used = ago(8 * 3600);
        assert!(s.in_use());
        assert!(s.status().locked);
    }

    #[test]
    fn each_wait_is_only_for_its_own() {
        let mut s = state(Some(600), None);
        s.used = ago(9999);
        assert!(!s.seen(false));
        assert!(!s.due());
        let mut s = state(None, Some(600));
        s.away = ago(9999);
        assert!(!s.seen(true));
        // With both, the first to run out locks.
        let mut s = state(Some(600), Some(1200));
        s.away = ago(700);
        s.used = ago(700);
        assert!(s.seen(true));
    }

    #[test]
    fn unlocked_both_waits_start_over() {
        let mut s = state(Some(600), Some(600));
        s.used = ago(700);
        assert!(s.due());
        s.file.as_mut().unwrap().failed = 2;
        assert!(s.verified());
        assert!(!s.status().locked);
        assert_eq!(s.file.as_ref().unwrap().failed, 0);
        assert!(!s.seen(false));
        assert!(!s.due());
        // Nothing to tell the second time.
        assert!(!s.verified());
    }

    #[test]
    fn nobody_looked_while_the_computer_slept() {
        // The next thing seen is the window back in sight: still long enough.
        let mut s = state(Some(600), None);
        s.away = ago(8 * 3600);
        assert!(s.seen(false));
        assert!(s.status().locked);
    }

    #[test]
    fn a_clock_set_back_does_not_hide_the_wait() {
        let since = Since { steady: Instant::now(), clock: SystemTime::now() + Duration::from_secs(3600) };
        std::thread::sleep(Duration::from_millis(20));
        assert!(since.lasted() >= Duration::from_millis(20));
        assert!(since.lasted() < Duration::from_secs(60));
    }

    #[test]
    fn nothing_happens_while_it_is_off() {
        let mut s = State { profile: Some("test".into()), ..State::default() };
        s.away = ago(9999);
        s.used = ago(9999);
        assert!(!s.seen(true));
        assert!(!s.in_use());
        assert!(s.away.is_none());
        let status = s.status();
        assert!(!status.on && !status.locked && !status.waits.any());
    }

    #[test]
    fn only_a_minute_to_a_week_can_be_set() {
        let waits = |minimized_secs, idle_secs| Waits { minimized_secs, idle_secs }.check();
        assert!(waits(None, None).is_ok());
        assert!(waits(Some(60), Some(7 * 24 * 3600)).is_ok());
        assert!(waits(Some(59), None).is_err());
        assert!(waits(Some(60), Some(59)).is_err());
        assert!(waits(None, Some(7 * 24 * 3600 + 1)).is_err());
    }

    #[test]
    fn longer_or_gone_is_weaker_and_shorter_or_added_is_not() {
        let waits = |minimized_secs, idle_secs| Waits { minimized_secs, idle_secs };
        let now = waits(Some(600), None);
        assert!(waits(Some(601), None).weaker_than(&now));
        assert!(waits(None, None).weaker_than(&now));
        // One can't be traded for the other.
        assert!(waits(None, Some(60)).weaker_than(&now));
        assert!(waits(Some(601), Some(60)).weaker_than(&now));
        assert!(!now.weaker_than(&now));
        assert!(!waits(Some(60), None).weaker_than(&now));
        assert!(!waits(Some(600), Some(3600)).weaker_than(&now));
    }

    #[test]
    fn the_file_keeps_the_lock_and_the_tries_and_no_passcode() {
        let dir = std::env::temp_dir().join(format!("submarine-app-lock-test-{}", std::process::id()));
        let path = dir.join("app-lock").join("test.json");
        write_file(&path, &LockFile { failed: 3, locked: true, ..file(Some(300), None) }).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("2468"));
        let back = read_file(&path).unwrap();
        assert_eq!((back.failed, back.locked, back.waits), (3, true, Waits { minimized_secs: Some(300), idle_secs: None }));
        assert!(!path.with_extension("json.tmp").exists());
        // One from a newer version isn't read as this one.
        std::fs::write(&path, text.replace("\"v\":1", "\"v\":2")).unwrap();
        assert!(read_file(&path).is_none());
        // Removed, and removing it again is fine.
        remove_file(&path).unwrap();
        assert!(!path.exists());
        remove_file(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn too_many_tries_leave_only_the_password() {
        let mut s = state(Some(60), None);
        s.file.as_mut().unwrap().failed = MAX_TRIES - 1;
        assert!(!s.status().password_only);
        s.file.as_mut().unwrap().failed = MAX_TRIES;
        assert!(s.status().password_only);
    }
}

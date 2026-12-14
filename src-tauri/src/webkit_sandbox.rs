//! Linux: turn WebKitGTK's bubblewrap sandbox ON for the web process.
//!
//! With the webkit2gtk-4.1 API that Tauri/wry use, the WebKit sandbox is
//! opt-in: `WebProcessPool::m_sandboxEnabled` defaults to false and wry never
//! calls `webkit_web_context_set_sandbox_enabled`. So the web process — which
//! renders server-controlled text (terminal output, file names, docker/info
//! output) — ran unconfined. `WEBKIT_FORCE_SANDBOX=1` is WebKit's own switch
//! for that API (read when the process pool initialises), so it is set here,
//! before the first webview exists.
//!
//! Only after checking that bubblewrap really works on this machine, though:
//! once the sandbox is on, WebKit spawns the web process through bwrap
//! unconditionally, and a missing or blocked bwrap (a distro without
//! bubblewrap, user namespaces disabled, a restrictive container) would leave
//! the window blank. In those cases the app runs exactly as before and the log
//! says why.
//!
//! The AppImage is left alone too (#447). Its bundled WebKit had every `/usr`
//! in its paths rewritten to `././` so it finds its helper processes inside the
//! image (the AppImage runs from `$APPDIR/usr`), and that rewrite hit the
//! bubblewrap and xdg-dbus-proxy paths as well: with the sandbox on it looks
//! for `$APPDIR/usr/bin/bwrap`, which the image doesn't have, and GLib aborts
//! the whole app. A working host bwrap doesn't help, so the probe can't tell.
//!
//! The module is plain std so its decision logic compiles and is unit-tested
//! on every platform; `configure()` is only called on Linux.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// WebKit resolves these with find_program() when WebKit itself is built,
/// so they are fixed absolute paths — /usr/bin on distro packages and on the
/// Ubuntu runner that builds our AppImage.
const BWRAP: &str = "/usr/bin/bwrap";
const DBUS_PROXY: &str = "/usr/bin/xdg-dbus-proxy";
/// Escape hatch if the sandbox ever misbehaves on some setup.
pub const OPT_OUT_VAR: &str = "SUBMARINE_DISABLE_WEBKIT_SANDBOX";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// The user already exported WebKit's own sandbox variables — leave them.
    RespectUser,
    /// `SUBMARINE_DISABLE_WEBKIT_SANDBOX` is set.
    OptedOut,
    /// Flatpak / Snap: WebKit chooses its own mechanism there; don't interfere.
    PackagedRuntime,
    /// The AppImage: its relocated WebKit can't find bubblewrap (see above).
    AppImage,
    /// bubblewrap works here — enable the sandbox.
    Enable,
    /// Can't sandbox on this machine; run as before and say why.
    Unavailable(String),
}

/// Pure decision, cheapest checks first. `probe` only runs when nothing
/// earlier decided, so an opted-out or packaged launch never spawns bwrap.
pub fn decide(
    user_set_webkit_var: bool,
    opted_out: bool,
    packaged_runtime: bool,
    appimage: bool,
    probe: impl FnOnce() -> Result<(), String>,
) -> Decision {
    if user_set_webkit_var {
        return Decision::RespectUser;
    }
    if opted_out {
        return Decision::OptedOut;
    }
    if packaged_runtime {
        return Decision::PackagedRuntime;
    }
    if appimage {
        return Decision::AppImage;
    }
    match probe() {
        Ok(()) => Decision::Enable,
        Err(why) => Decision::Unavailable(why),
    }
}

/// `1`, `yes`, `true`, anything non-empty — except the usual "off" spellings.
pub fn is_truthy(v: &str) -> bool {
    let v = v.trim().to_ascii_lowercase();
    !(v.is_empty() || v == "0" || v == "false" || v == "no" || v == "off")
}

/// Whether this executable runs from an AppImage: it lives in the folder the
/// image is mounted on, `APPDIR`. Set by the AppImage runtime, and by the
/// image's own AppRun hook when it runs from an extracted copy. The executable
/// is checked, not the variable alone: a program started from a shell that the
/// AppImage opened inherits `APPDIR` and uses its own WebKit.
pub fn runs_from_appimage(exe: &Path, appdir: Option<&Path>) -> bool {
    // has_root, not is_absolute: the same on Linux, and the tests run on Windows.
    appdir.is_some_and(|dir| dir.has_root() && exe.starts_with(dir))
}

/// Run a trivial command under bwrap with the same namespace flags WebKit
/// uses for the web process (pid/ipc/uts/net). Unprivileged bwrap adds the
/// user namespace itself, so this also fails where user namespaces are off.
pub fn probe_bwrap() -> Result<(), String> {
    for (path, package) in [(BWRAP, "bubblewrap"), (DBUS_PROXY, "xdg-dbus-proxy")] {
        if !Path::new(path).exists() {
            return Err(format!("{path} not found (install the '{package}' package)"));
        }
    }
    let mut child = Command::new(BWRAP)
        .args([
            "--unshare-uts", "--unshare-ipc", "--unshare-pid", "--unshare-net",
            "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
            "--die-with-parent", "--", "true",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {BWRAP}: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let mut msg = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut msg);
                }
                return Err(format!("bubblewrap test failed ({status}): {}", msg.trim()));
            }
            Ok(None) if started.elapsed() > PROBE_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("bubblewrap test timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("bubblewrap test: {e}")),
        }
    }
}

/// Must run before the Tauri builder creates the first webview.
pub fn configure() {
    let user_set_webkit_var = std::env::var_os("WEBKIT_FORCE_SANDBOX").is_some()
        || std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").is_some();
    let opted_out = std::env::var(OPT_OUT_VAR).map(|v| is_truthy(&v)).unwrap_or(false);
    let packaged_runtime =
        Path::new("/.flatpak-info").exists() || std::env::var_os("SNAP").is_some();
    // Both sides resolved: the hook's APPDIR comes from realpath, and
    // current_exe() is /proc/self/exe, so a symlinked folder still matches.
    let appdir = std::env::var_os("APPDIR")
        .filter(|v| !v.is_empty())
        .map(|v| Path::new(&v).canonicalize().unwrap_or_else(|_| v.into()));
    let appimage = std::env::current_exe()
        .is_ok_and(|exe| runs_from_appimage(&exe, appdir.as_deref()));

    match decide(user_set_webkit_var, opted_out, packaged_runtime, appimage, probe_bwrap) {
        Decision::Enable => {
            std::env::set_var("WEBKIT_FORCE_SANDBOX", "1");
            eprintln!("[webkit] web content sandbox: ON (bubblewrap)");
        }
        Decision::RespectUser => {
            eprintln!("[webkit] web content sandbox: left to the WEBKIT_* variables set in the environment");
        }
        Decision::OptedOut => {
            eprintln!("[webkit] web content sandbox: OFF ({OPT_OUT_VAR} is set)");
        }
        Decision::PackagedRuntime => {
            eprintln!("[webkit] web content sandbox: left to the Flatpak/Snap runtime");
        }
        Decision::AppImage => {
            eprintln!("[webkit] web content sandbox: OFF in the AppImage (its bundled WebKit can't start bubblewrap). The .deb, .rpm and Arch packages turn it on.");
        }
        Decision::Unavailable(why) => {
            eprintln!("[webkit] web content sandbox: OFF, {why}. The app works normally; install bubblewrap to enable it.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_probe() -> Result<(), String> {
        panic!("probe must not run when an earlier check already decided")
    }

    #[test]
    fn user_webkit_vars_win_over_everything() {
        assert_eq!(decide(true, true, true, true, no_probe), Decision::RespectUser);
    }

    #[test]
    fn opt_out_skips_the_probe() {
        assert_eq!(decide(false, true, false, false, no_probe), Decision::OptedOut);
        assert_eq!(decide(false, true, false, true, no_probe), Decision::OptedOut);
    }

    #[test]
    fn flatpak_or_snap_is_left_alone() {
        assert_eq!(decide(false, false, true, false, no_probe), Decision::PackagedRuntime);
    }

    /// #447: a working host bwrap must not turn it on in the AppImage.
    #[test]
    fn appimage_stays_off_without_probing() {
        assert_eq!(decide(false, false, false, true, no_probe), Decision::AppImage);
    }

    #[test]
    fn working_bwrap_enables_the_sandbox() {
        assert_eq!(decide(false, false, false, false, || Ok(())), Decision::Enable);
    }

    #[test]
    fn broken_bwrap_falls_back_with_the_reason() {
        assert_eq!(
            decide(false, false, false, false, || Err("bwrap missing".into())),
            Decision::Unavailable("bwrap missing".into())
        );
    }

    #[test]
    fn appimage_is_told_by_where_the_executable_lives() {
        let mount = Path::new("/tmp/.mount_SubmarXyZ12");
        // Mounted image, and an extracted copy run through its AppRun.
        assert!(runs_from_appimage(&mount.join("usr/bin/submarine"), Some(mount)));
        let extracted = Path::new("/home/u/squashfs-root");
        assert!(runs_from_appimage(&extracted.join("usr/bin/submarine"), Some(extracted)));
        // A distro package started from a shell the AppImage opened.
        assert!(!runs_from_appimage(Path::new("/usr/bin/submarine"), Some(mount)));
        // A sibling folder whose name only starts the same.
        assert!(!runs_from_appimage(Path::new("/tmp/.mount_SubmarXyZ123/usr/bin/submarine"), Some(mount)));
        assert!(!runs_from_appimage(&mount.join("usr/bin/submarine"), None));
        assert!(!runs_from_appimage(Path::new("usr/bin/submarine"), Some(Path::new("usr"))));
    }

    #[test]
    fn opt_out_values() {
        for v in ["1", "yes", "true", "on", " TRUE "] {
            assert!(is_truthy(v), "{v:?} should opt out");
        }
        for v in ["", "0", "false", "no", "off", " Off "] {
            assert!(!is_truthy(v), "{v:?} should not opt out");
        }
    }
}

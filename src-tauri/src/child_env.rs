//! The programs this app starts run as if the user had started them.
//!
//! On Linux the app sets rendering workarounds for its own WebKit at startup
//! (software GL, X11 instead of Wayland, WebKit's own switches; see `run`),
//! unless the user had set them. A program it starts would inherit them: the
//! browser a link opens in, the app a downloaded file opens in, a file
//! manager, a ProxyCommand, an RDP app. A browser started that way drew in
//! software and under XWayland for as long as it ran. They're taken out of
//! each program's environment here; the user's own settings stay. So is what
//! an AppImage's starter sets to run this app from its own files (appimage.rs):
//! the system's programs don't start with the image's older libraries.

use std::sync::OnceLock;

/// The variables this process set for itself at startup.
static OWN_RENDER_ENV: OnceLock<Vec<&'static str>> = OnceLock::new();

/// Records the variables `run` set (once, before anything is started).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn remember(names: Vec<&'static str>) {
    let _ = OWN_RENDER_ENV.set(names);
}

/// `cmd` without them. From an AppImage, it also starts in the folder the
/// image was started in: its starter works inside the image, which is gone
/// once this app has ended.
pub fn clean(cmd: &mut std::process::Command) -> &mut std::process::Command {
    for name in OWN_RENDER_ENV.get().into_iter().flatten() {
        cmd.env_remove(name);
    }
    if let Some(image) = crate::appimage::dir() {
        for (name, value) in crate::appimage::for_others(std::env::vars_os(), &image) {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
        if cmd.get_current_dir().is_none() {
            let started_in = std::env::var_os("OWD").map(std::path::PathBuf::from).filter(|d| d.is_dir());
            cmd.current_dir(started_in.unwrap_or_else(|| "/".into()));
        }
    }
    cmd
}

/// Opens a file or folder in the desktop's app for it: `open::that`, which on
/// Linux runs as below.
#[cfg(all(desktop, not(target_os = "linux")))]
pub fn open(path: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    open::that(path)
}

/// How long a launcher that was given a file may take to say that it can't:
/// `xdg-open` with no app for the type ends within a moment.
#[cfg(target_os = "linux")]
const SAYS_SO_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);

/// On Linux, as `open::that` does it, without this app's own variables: the
/// first launcher that starts decides. Its end isn't waited for, only a
/// failure it reports at once: on a desktop it doesn't know (Sway, Hyprland,
/// i3), `xdg-open` runs the app itself and ends with it. An edited remote
/// file's saves were uploaded only once the editor was closed there, or never.
#[cfg(target_os = "linux")]
pub fn open(path: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    launch(path, SAYS_SO_WITHIN)
}

/// The same without waiting at all, as `open::that_detached`: for a link.
#[cfg(target_os = "linux")]
pub fn open_detached(path: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    launch(path, std::time::Duration::ZERO)
}

/// Starts the launcher and leaves it: it gets a process group of its own (a
/// Ctrl+C to the terminal this app was started from doesn't reach it, nor the
/// editor it may run), and a thread takes its exit.
#[cfg(target_os = "linux")]
fn launch(path: impl AsRef<std::ffi::OsStr>, wait: std::time::Duration) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut last_err = None;
    for mut cmd in open::commands(path) {
        clean(&mut cmd).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        let until = std::time::Instant::now() + wait;
        while std::time::Instant::now() < until {
            match child.try_wait()? {
                Some(status) if status.success() => return Ok(()),
                Some(status) => {
                    return Err(std::io::Error::other(format!("{:?} failed: {status}", cmd.get_program())));
                }
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("no program to open it with")))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    // One test sets the process-wide list, so the checks share it.
    #[test]
    fn what_the_app_set_for_itself_is_left_out_and_the_rest_kept() {
        remember(vec!["GDK_BACKEND", "LIBGL_ALWAYS_SOFTWARE"]);
        let mut cmd = std::process::Command::new("true");
        cmd.env("KEEP_ME", "1");
        clean(&mut cmd);
        let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("GDK_BACKEND"), None)), "{envs:?}");
        assert!(envs.contains(&(OsStr::new("LIBGL_ALWAYS_SOFTWARE"), None)), "{envs:?}");
        assert!(envs.contains(&(OsStr::new("KEEP_ME"), Some(OsStr::new("1")))), "{envs:?}");
        assert!(!envs.iter().any(|(k, _)| *k == OsStr::new("WEBKIT_DISABLE_DMABUF_RENDERER")), "only what was recorded");

        // A launcher started for a file gets the same: a fake launcher writes
        // what it was given. Under WSL `open` tries powershell.exe first (the
        // Windows side) with the path encoded, so that one is a fake too, and
        // the file it writes says what it is to play: nothing real is opened.
        let dir = std::env::temp_dir().join(format!("child-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let fake_script = r#"#!/bin/sh
f="$CHILD_ENV_OUT"
env > "$f.part"
echo "$@" >> "$f.part"
echo "pgrp=$(cut -d' ' -f5 /proc/$$/stat) pid=$$" >> "$f.part"
mv "$f.part" "$f"
case "$f" in *editor.txt) exec sleep 30;; *no-app.txt) exit 3;; esac
"#;
        for name in ["xdg-open", "powershell.exe"] {
            let fake = dir.join(name);
            std::fs::write(&fake, fake_script).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (file_out, link_out) = (dir.join("file.txt"), dir.join("link.txt"));
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
        std::env::set_var("GDK_BACKEND", "x11");
        std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
        std::env::set_var("CHILD_ENV_OUT", &file_out);
        let opened = open("/tmp/some file.txt");
        // A launcher that is the app itself, for as long as the app runs, and
        // one that finds no app for the file.
        std::env::set_var("CHILD_ENV_OUT", dir.join("editor.txt"));
        let started = std::time::Instant::now();
        let edited = open("/tmp/editor.txt");
        let editor_took = started.elapsed();
        std::env::set_var("CHILD_ENV_OUT", dir.join("no-app.txt"));
        let refused = open("/tmp/no-app");
        // A link: not waited for, so its launcher's report is waited for here.
        std::env::set_var("CHILD_ENV_OUT", &link_out);
        let linked = open_detached("https://example.org/a-link");
        let mut link_seen = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(&link_out) {
                link_seen = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::env::set_var("PATH", path);
        for name in ["GDK_BACKEND", "LIBGL_ALWAYS_SOFTWARE", "CHILD_ENV_OUT"] {
            std::env::remove_var(name);
        }
        opened.unwrap();
        edited.unwrap();
        assert!(editor_took < std::time::Duration::from_secs(10), "the editor isn't waited for: {editor_took:?}");
        assert!(refused.unwrap_err().to_string().contains("failed"), "a launcher that can't says so");
        linked.unwrap();
        let file_seen = std::fs::read_to_string(&file_out).unwrap();
        let link_seen = link_seen.expect("the link's launcher ran");
        let _ = std::fs::remove_dir_all(&dir);
        let own_group = |seen: &str| {
            let last = seen.lines().last().unwrap_or("");
            let num = |key: &str| last.split_whitespace().find_map(|w| w.strip_prefix(key)).map(str::to_string);
            num("pgrp=").is_some() && num("pgrp=") == num("pid=")
        };
        for (what, seen) in [("file", &file_seen), ("link", &link_seen)] {
            // xdg-open gets it as its argument; the WSL launcher as OPEN_RS_TARGET.
            let target = if what == "file" { "some file.txt" } else { "example.org/a-link" };
            assert!(seen.contains(target), "{what}: {seen}");
            assert!(!seen.lines().any(|l| l.starts_with("GDK_BACKEND=") || l.starts_with("LIBGL_ALWAYS_SOFTWARE=")), "{what}: {seen}");
            assert!(seen.lines().any(|l| l.starts_with("PATH=")), "{what}: the rest of the environment is there");
        }
        assert!(own_group(&link_seen), "a link's launcher has a process group of its own: {link_seen}");
        assert!(own_group(&file_seen), "a file's launcher too: {file_seen}");
    }
}

//! The AppImage this program runs from, if it does (Linux).
//!
//! `APPIMAGE` and `APPDIR` in the environment don't say so by themselves: a
//! program started from a shell, an editor or an agent that is an AppImage
//! itself has that one's. So the executable is asked too, wherever it matters:
//! the WebKit sandbox, the file an agent starts, the portable mode, and the
//! environment of the programs this app starts.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Whether `exe` runs from the image mounted (or extracted) at `appdir`.
/// `APPDIR` is set by the AppImage runtime, and by the image's own AppRun hook
/// when it runs from an extracted copy.
pub fn runs_from(exe: &Path, appdir: Option<&Path>) -> bool {
    // has_root, not is_absolute: the same on Linux, and the tests run on Windows.
    appdir.is_some_and(|dir| dir.has_root() && exe.starts_with(dir))
}

/// The folder of the image this program runs from, as `APPDIR` spells it.
pub fn dir() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let dir = PathBuf::from(std::env::var_os("APPDIR").filter(|v| !v.is_empty())?);
    let exe = std::env::current_exe().ok()?;
    // Both sides resolved: the hook's APPDIR comes from realpath, and
    // current_exe() is /proc/self/exe, so a symlinked folder still matches.
    runs_from(&exe, Some(&dir.canonicalize().unwrap_or_else(|_| dir.clone()))).then_some(dir)
}

/// The image's own file, when this program runs from one.
pub fn file() -> Option<PathBuf> {
    dir()?;
    std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// What the image's starter (its runtime, AppRun and the GTK hook) sets
/// besides paths into the image.
const STARTERS_OWN: [&str; 6] = ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "GTK_THEME", "PYTHONDONTWRITEBYTECODE"];

/// What to change in this process's environment for a program outside the
/// image at `dir`: a new value, or None to take the variable out. The starter
/// points the loader, GTK, Python and the rest at the image's own files
/// (`LD_LIBRARY_PATH`, `GTK_PATH`, `PYTHONHOME`, `XDG_DATA_DIRS`, …), in front
/// of what was there. The system's programs then load libraries from the Ubuntu
/// the image was built on, older than they need, and don't start at all
/// (`gio`, Remmina), or run without their own modules.
pub fn for_others(vars: impl Iterator<Item = (OsString, OsString)>, dir: &Path) -> Vec<(OsString, Option<String>)> {
    let Some(dir) = dir.to_str().map(|d| d.trim_end_matches('/')).filter(|d| !d.is_empty()) else { return Vec::new() };
    let ours = |entry: &str| entry.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    vars.filter_map(|(name, value)| {
        if STARTERS_OWN.iter().any(|own| name == *own) {
            return Some((name, None));
        }
        let value = value.to_str()?;
        if !value.split(':').any(ours) {
            return None;
        }
        // Empty entries go too: the starter leaves one at the end where the
        // variable wasn't set before, and the loader reads it as the folder
        // the program runs in.
        let rest: Vec<&str> = value.split(':').filter(|e| !e.is_empty() && !ours(e)).collect();
        Some((name, (!rest.is_empty()).then(|| rest.join(":"))))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_appimage_is_told_by_where_the_executable_lives() {
        let mount = Path::new("/tmp/.mount_SubmarXyZ12");
        // Mounted image, and an extracted copy run through its AppRun.
        assert!(runs_from(&mount.join("usr/bin/submarine"), Some(mount)));
        let extracted = Path::new("/home/u/squashfs-root");
        assert!(runs_from(&extracted.join("usr/bin/submarine"), Some(extracted)));
        // A distro package started from a shell the AppImage opened.
        assert!(!runs_from(Path::new("/usr/bin/submarine"), Some(mount)));
        // A sibling folder whose name only starts the same.
        assert!(!runs_from(Path::new("/tmp/.mount_SubmarXyZ123/usr/bin/submarine"), Some(mount)));
        assert!(!runs_from(&mount.join("usr/bin/submarine"), None));
        assert!(!runs_from(Path::new("usr/bin/submarine"), Some(Path::new("usr"))));
        // This test program runs from none, whatever the variables say.
        assert_eq!((dir(), file()), (None, None));
    }

    // The environment the AppImage's starter makes, variable by variable as
    // its AppRun and GTK hook write them, and what a program outside gets.
    #[test]
    fn a_program_outside_gets_the_environment_from_before_the_image() {
        let d = "/tmp/.mount_SubmarXyZ12";
        let vars = [
            ("PATH", format!("{d}/usr/bin/:{d}/usr/sbin/:{d}/bin/:/home/u/bin:/usr/bin")),
            ("LD_LIBRARY_PATH", format!("{d}/usr/lib/:{d}/usr/lib/x86_64-linux-gnu/:{d}/lib64/:")),
            ("QT_PLUGIN_PATH", format!("{d}/usr/lib/qt5/plugins/:/opt/qt/plugins")),
            ("XDG_DATA_DIRS", format!("{d}/usr/share:/usr/share:{d}/usr/share/:/usr/local/share/:/usr/share/")),
            ("PYTHONHOME", format!("{d}/usr/")),
            ("PYTHONDONTWRITEBYTECODE", "1".into()),
            ("GTK_DATA_PREFIX", d.into()),
            ("GTK_THEME", "Adwaita:light".into()),
            ("GDK_PIXBUF_MODULE_FILE", format!("{d}//usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders.cache")),
            ("APPDIR", d.into()),
            ("APPIMAGE", "/home/u/Submarine.AppImage".into()),
            ("OWD", "/home/u".into()),
            ("HOME", "/home/u".into()),
            ("LANG", "C.UTF-8".into()),
            ("SSH_AUTH_SOCK", "/run/user/1000/agent".into()),
            ("ODD", "/opt/lib::/srv".into()),
            // A sibling mount's: another AppImage's, not this one's.
            ("OTHER", format!("{d}3/usr/lib")),
        ];
        let changes = for_others(vars.iter().map(|(k, v)| (k.into(), v.into())), Path::new(d));
        let get = |name: &str| changes.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_deref());
        assert_eq!(get("PATH"), Some(Some("/home/u/bin:/usr/bin")));
        assert_eq!(get("QT_PLUGIN_PATH"), Some(Some("/opt/qt/plugins")));
        assert_eq!(get("XDG_DATA_DIRS"), Some(Some("/usr/share:/usr/local/share/:/usr/share/")));
        for gone in ["LD_LIBRARY_PATH", "PYTHONHOME", "PYTHONDONTWRITEBYTECODE", "GTK_DATA_PREFIX", "GTK_THEME", "GDK_PIXBUF_MODULE_FILE", "APPDIR", "APPIMAGE", "OWD"] {
            assert_eq!(get(gone), Some(None), "{gone}");
        }
        for kept in ["HOME", "LANG", "SSH_AUTH_SOCK", "ODD", "OTHER"] {
            assert_eq!(get(kept), None, "{kept}");
        }
        assert!(for_others(vars.iter().map(|(k, v)| (k.into(), v.into())), Path::new("/")).is_empty());
    }
}

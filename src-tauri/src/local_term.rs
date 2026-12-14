//! Terminals on this computer (#442): PowerShell, Command Prompt and the WSL
//! distributions, found by themselves and opened in a Windows pseudo console
//! (ConPTY). Windows only: elsewhere none are found.
//!
//! The page names a shell by its id (`shells`), nothing more: the program and
//! its arguments are made here, from the system's own folders and the WSL
//! list in the registry, so a page can't have anything else run.
// Elsewhere only the list (empty) is used.
#![cfg_attr(not(windows), allow(dead_code))]

use serde::Serialize;

/// A shell on this computer, as the Servers page lists it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalShell {
    /// "pwsh", "powershell", "cmd", or "wsl:<distribution>".
    pub id: String,
    /// What the page shows: "PowerShell", "Windows PowerShell", "Command Prompt", or the distribution's name.
    pub name: String,
    /// "powershell", "cmd" or "wsl".
    pub kind: String,
    /// The WSL distribution `wsl.exe` opens by itself.
    pub default: bool,
    /// WSL 1 or 2.
    pub version: Option<u32>,
}

/// Whether `name` can be a WSL distribution's name, as `wsl --import` takes it: letters, digits, '.', '_' and '-',
/// starting with a letter or digit. Anything else from the registry is passed over, so a name can't add to the
/// command line or pass for one of wsl.exe's options.
pub fn valid_distribution(name: &str) -> bool {
    name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Docker Desktop's own distributions: not for a terminal (Windows Terminal leaves them out too).
pub fn internal_distribution(name: &str) -> bool {
    name.eq_ignore_ascii_case("docker-desktop") || name.eq_ignore_ascii_case("docker-desktop-data")
}

/// The command line for a shell id, from what is on this computer now: None for an id that isn't one of them.
/// `system` is the Windows folder (%SystemRoot%), `pwsh` PowerShell 7's program when it is there.
pub fn command_line(id: &str, shells: &[LocalShell], system: &str, pwsh: Option<&str>) -> Option<String> {
    let shell = shells.iter().find(|s| s.id == id)?;
    let quoted = |p: &str| format!("\"{p}\"");
    match shell.kind.as_str() {
        "powershell" if id == "pwsh" => pwsh.map(|p| format!("{} -NoLogo", quoted(p))),
        "powershell" => Some(format!("{} -NoLogo", quoted(&format!("{system}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")))),
        "cmd" => Some(quoted(&format!("{system}\\System32\\cmd.exe"))),
        "wsl" => {
            let name = id.strip_prefix("wsl:")?;
            if !valid_distribution(name) {
                return None;
            }
            Some(format!("{} -d {name} --cd ~", quoted(&format!("{system}\\System32\\wsl.exe"))))
        }
        _ => None,
    }
}

/// The home folder of the user with `uid` in an /etc/passwd text.
pub fn passwd_home(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        (f.len() >= 7 && f[2].parse::<u32>().ok() == Some(uid) && f[5].starts_with('/')).then(|| f[5].to_string())
    })
}

/// A distribution's folder as Windows reaches it, for the file panel: `\\wsl.localhost\<name>` plus a Linux path.
pub fn wsl_unc(name: &str, linux_path: &str) -> String {
    let rest = linux_path.trim_start_matches('/').replace('/', "\\");
    if rest.is_empty() {
        format!("\\\\wsl.localhost\\{name}\\")
    } else {
        format!("\\\\wsl.localhost\\{name}\\{rest}")
    }
}

#[cfg(windows)]
pub use imp::{distribution_home, shells, Pty};

#[cfg(not(windows))]
pub fn shells() -> Vec<LocalShell> {
    Vec::new()
}

#[cfg(windows)]
mod imp {
    use super::{command_line, internal_distribution, passwd_home, valid_distribution, wsl_unc, LocalShell};
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON};
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, InitializeProcThreadAttributeList, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    const LXSS: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss");

    fn system_root() -> String {
        std::env::var("SystemRoot").ok().filter(|s| Path::new(s).is_absolute()).unwrap_or_else(|| "C:\\Windows".to_string())
    }

    /// PowerShell 7, where its installer puts it.
    fn pwsh() -> Option<String> {
        ["ProgramFiles", "ProgramW6432"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .map(|base| PathBuf::from(base).join("PowerShell").join("7").join("pwsh.exe"))
            .find(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
    }

    /// A string value under the Lxss key ("" for the key itself), or None.
    fn reg_string(key: HKEY, sub: &str, name: &str) -> Option<String> {
        let sub = to_wide(sub);
        let name = to_wide(name);
        let mut buf = vec![0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer and its size in bytes go together; the strings end in NUL.
        let rc = unsafe {
            RegGetValueW(key, PCWSTR(sub.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut c_void), Some(&mut size))
        };
        if rc.is_err() {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').to_string())
    }

    fn reg_dword(key: HKEY, sub: &str, name: &str) -> Option<u32> {
        let sub = to_wide(sub);
        let name = to_wide(name);
        let mut value = 0u32;
        let mut size = 4u32;
        // SAFETY: a DWORD and its size.
        let rc = unsafe {
            RegGetValueW(key, PCWSTR(sub.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_DWORD, None, Some(&mut value as *mut u32 as *mut c_void), Some(&mut size))
        };
        rc.is_ok().then_some(value)
    }

    /// The WSL distributions in the registry: (name, default, version, default uid), installed ones only.
    fn distributions() -> Vec<(String, bool, Option<u32>, Option<u32>)> {
        let mut key = HKEY::default();
        // SAFETY: opens a key for reading; closed below.
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, LXSS, None, KEY_READ, &mut key) }.is_err() {
            return Vec::new();
        }
        let default = reg_string(key, "", "DefaultDistribution").unwrap_or_default();
        let mut out = Vec::new();
        for index in 0..256u32 {
            let mut name = [0u16; 128];
            let mut len = name.len() as u32;
            // SAFETY: the name buffer and its length in characters go together.
            if unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
                break;
            }
            let guid = String::from_utf16_lossy(&name[..len as usize]);
            // State 1: installed (3 is still installing, 4 being removed).
            if reg_dword(key, &guid, "State").is_some_and(|s| s != 1) {
                continue;
            }
            let Some(distro) = reg_string(key, &guid, "DistributionName") else { continue };
            if !valid_distribution(&distro) || internal_distribution(&distro) {
                continue;
            }
            let version = reg_dword(key, &guid, "Version");
            let uid = reg_dword(key, &guid, "DefaultUid");
            out.push((distro, guid.eq_ignore_ascii_case(&default), version, uid));
        }
        // SAFETY: opened above.
        let _ = unsafe { RegCloseKey(key) };
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        out
    }

    /// The shells on this computer, in the order the page lists them: PowerShell 7 (when installed), Windows
    /// PowerShell, Command Prompt, then the WSL distributions (the default one first).
    pub fn shells() -> Vec<LocalShell> {
        let mut list = Vec::new();
        let shell = |id: &str, name: &str, kind: &str| LocalShell { id: id.into(), name: name.into(), kind: kind.into(), default: false, version: None };
        if pwsh().is_some() {
            list.push(shell("pwsh", "PowerShell", "powershell"));
        }
        let system = system_root();
        if Path::new(&system).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe").is_file() {
            list.push(shell("powershell", "Windows PowerShell", "powershell"));
        }
        if Path::new(&system).join("System32\\cmd.exe").is_file() {
            list.push(shell("cmd", "Command Prompt", "cmd"));
        }
        if Path::new(&system).join("System32\\wsl.exe").is_file() {
            for (name, default, version, _) in distributions() {
                list.push(LocalShell { id: format!("wsl:{name}"), name, kind: "wsl".into(), default, version });
            }
        }
        list
    }

    /// A WSL distribution's home folder for its default user, as Windows reaches it (\\wsl.localhost\...), read
    /// from its /etc/passwd; its root when that can't be told. Reaching it starts the distribution.
    pub fn distribution_home(name: &str) -> Option<String> {
        let (_, _, _, uid) = distributions().into_iter().find(|d| d.0 == name)?;
        let home = std::fs::read_to_string(wsl_unc(name, "/etc/passwd"))
            .ok()
            .and_then(|passwd| passwd_home(&passwd, uid.unwrap_or(0)));
        Some(wsl_unc(name, home.as_deref().unwrap_or("/")))
    }

    /// A shell in a pseudo console. Reading and writing go through `reader` / `writer` (taken once each); the console
    /// is resized and closed here. Closing ends the shell: Windows gives its programs a moment, then ends them.
    pub struct Pty {
        console: Mutex<Option<HPCON>>,
        process: HANDLE,
        reader: Mutex<Option<File>>,
        writer: Mutex<Option<File>>,
    }

    // SAFETY: the handles are used from one thread at a time (the console behind its lock).
    unsafe impl Send for Pty {}
    unsafe impl Sync for Pty {}

    impl Pty {
        /// Starts the shell `id` (one of `shells()`), `cols` x `rows`, in `cwd`.
        pub fn spawn(id: &str, cols: u16, rows: u16, cwd: Option<&Path>) -> Result<Pty, String> {
            let line = command_line(id, &shells(), &system_root(), pwsh().as_deref()).ok_or("That shell isn't on this computer.")?;
            let mut cmd: Vec<u16> = to_wide(&line);
            let cwd: Option<Vec<u16>> = cwd.filter(|p| p.is_dir()).map(|p| p.as_os_str().encode_wide().chain([0]).collect());
            let size = COORD { X: cols.clamp(2, 1000) as i16, Y: rows.clamp(1, 1000) as i16 };
            // SAFETY: plain Win32 calls; every handle made here is closed on each way out.
            unsafe {
                let (mut in_read, mut in_write, mut out_read, mut out_write) = (HANDLE::default(), HANDLE::default(), HANDLE::default(), HANDLE::default());
                CreatePipe(&mut in_read, &mut in_write, None, 0).map_err(|e| format!("Couldn't make the terminal's pipe: {e}"))?;
                if let Err(e) = CreatePipe(&mut out_read, &mut out_write, None, 0) {
                    let _ = CloseHandle(in_read);
                    let _ = CloseHandle(in_write);
                    return Err(format!("Couldn't make the terminal's pipe: {e}"));
                }
                let console = CreatePseudoConsole(size, in_read, out_write, 0);
                // The console has its own copies now.
                let _ = CloseHandle(in_read);
                let _ = CloseHandle(out_write);
                let console = match console {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = CloseHandle(in_write);
                        let _ = CloseHandle(out_read);
                        return Err(format!("Couldn't open a terminal on this computer: {e}"));
                    }
                };
                let fail = |msg: String| {
                    ClosePseudoConsole(console);
                    let _ = CloseHandle(in_write);
                    let _ = CloseHandle(out_read);
                    Err(msg)
                };
                let mut bytes = 0usize;
                let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
                let mut attrs = vec![0u8; bytes.max(64)];
                let list = LPPROC_THREAD_ATTRIBUTE_LIST(attrs.as_mut_ptr() as *mut c_void);
                if let Err(e) = InitializeProcThreadAttributeList(Some(list), 1, None, &mut bytes) {
                    return fail(format!("Couldn't start the shell: {e}"));
                }
                if let Err(e) = UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    Some(console.0 as *const c_void),
                    std::mem::size_of::<HPCON>(),
                    None,
                    None,
                ) {
                    DeleteProcThreadAttributeList(list);
                    return fail(format!("Couldn't start the shell: {e}"));
                }
                let mut si = STARTUPINFOEXW::default();
                si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                // No standard handles of this app's: the shell's are the console's.
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                si.lpAttributeList = list;
                let mut pi = PROCESS_INFORMATION::default();
                let started = CreateProcessW(
                    PCWSTR::null(),
                    Some(PWSTR(cmd.as_mut_ptr())),
                    None,
                    None,
                    false,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    None,
                    cwd.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
                    &si.StartupInfo,
                    &mut pi,
                );
                DeleteProcThreadAttributeList(list);
                if let Err(e) = started {
                    return fail(format!("Couldn't start the shell: {e}"));
                }
                let _ = CloseHandle(pi.hThread);
                Ok(Pty {
                    console: Mutex::new(Some(console)),
                    process: pi.hProcess,
                    reader: Mutex::new(Some(File::from_raw_handle(out_read.0))),
                    writer: Mutex::new(Some(File::from_raw_handle(in_write.0))),
                })
            }
        }

        /// What the shell writes (once).
        pub fn take_reader(&self) -> Option<File> {
            self.reader.lock().ok()?.take()
        }

        /// Where typed text goes (once).
        pub fn take_writer(&self) -> Option<File> {
            self.writer.lock().ok()?.take()
        }

        pub fn resize(&self, cols: u16, rows: u16) {
            if let Ok(guard) = self.console.lock() {
                if let Some(console) = *guard {
                    let size = COORD { X: cols.clamp(2, 1000) as i16, Y: rows.clamp(1, 1000) as i16 };
                    // SAFETY: the console is open while it's in the lock.
                    let _ = unsafe { ResizePseudoConsole(console, size) };
                }
            }
        }

        /// Waits for the shell to end, up to `ms` (None: for good). Its exit code once it ended.
        pub fn wait(&self, ms: Option<u32>) -> Option<u32> {
            // SAFETY: the process handle is open for as long as this lives.
            unsafe {
                if WaitForSingleObject(self.process, ms.unwrap_or(u32::MAX)) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut code = 0u32;
                GetExitCodeProcess(self.process, &mut code).ok().map(|_| code)
            }
        }

        /// Closes the console: the shell and its programs end, and the reader gets to the end once the console's
        /// last output is read. Keep reading while this runs (it can wait for that).
        pub fn close(&self) {
            let console = self.console.lock().ok().and_then(|mut g| g.take());
            if let Some(console) = console {
                // SAFETY: taken out of the lock, so closed once.
                unsafe { ClosePseudoConsole(console) };
            }
        }

        /// Ends the shell itself, when closing the console didn't within a while.
        pub fn kill(&self) {
            // SAFETY: the process handle is open.
            let _ = unsafe { TerminateProcess(self.process, 1) };
        }
    }

    impl Drop for Pty {
        fn drop(&mut self) {
            self.close();
            // SAFETY: owned here, closed once.
            let _ = unsafe { CloseHandle(self.process) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(id: &str, kind: &str) -> LocalShell {
        LocalShell { id: id.into(), name: id.into(), kind: kind.into(), default: false, version: None }
    }

    #[test]
    fn only_names_wsl_takes_are_used() {
        for ok in ["Ubuntu", "Ubuntu-24.04", "Debian", "kali-linux", "openSUSE_Tumbleweed", "a.b"] {
            assert!(valid_distribution(ok), "{ok}");
        }
        for bad in ["", "Ubuntu & calc", "a b", "x\"y", "x;y", "-d", "--exec", ".hidden", "..\\x", "a/b", &"x".repeat(65)] {
            assert!(!valid_distribution(bad), "{bad}");
        }
        assert!(internal_distribution("docker-desktop") && internal_distribution("Docker-Desktop-Data") && !internal_distribution("Ubuntu"));
    }

    #[test]
    fn command_lines_come_from_the_system_folders() {
        let list = vec![shell("pwsh", "powershell"), shell("powershell", "powershell"), shell("cmd", "cmd"), shell("wsl:Ubuntu", "wsl")];
        let sys = "C:\\Windows";
        assert_eq!(command_line("pwsh", &list, sys, Some("C:\\Program Files\\PowerShell\\7\\pwsh.exe")).as_deref(), Some("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo"));
        assert_eq!(command_line("pwsh", &list, sys, None), None);
        assert_eq!(command_line("powershell", &list, sys, None).as_deref(), Some("\"C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoLogo"));
        assert_eq!(command_line("cmd", &list, sys, None).as_deref(), Some("\"C:\\Windows\\System32\\cmd.exe\""));
        assert_eq!(command_line("wsl:Ubuntu", &list, sys, None).as_deref(), Some("\"C:\\Windows\\System32\\wsl.exe\" -d Ubuntu --cd ~"));
        // Not one of the shells found: nothing runs.
        assert_eq!(command_line("wsl:Debian", &list, sys, None), None);
        assert_eq!(command_line("bash", &list, sys, None), None);
        assert_eq!(command_line("", &list, sys, None), None);
        // A listed id whose name isn't a WSL name (it can't be listed, but if it were): nothing runs.
        let odd = vec![shell("wsl:a b", "wsl")];
        assert_eq!(command_line("wsl:a b", &odd, sys, None), None);
    }

    #[test]
    fn the_home_folder_comes_from_passwd() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\ndaemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\nlab:x:1000:1000:Lab,,,:/home/lab:/bin/bash\n";
        assert_eq!(passwd_home(passwd, 1000).as_deref(), Some("/home/lab"));
        assert_eq!(passwd_home(passwd, 0).as_deref(), Some("/root"));
        assert_eq!(passwd_home(passwd, 4242), None);
        assert_eq!(passwd_home("broken line\n::1000::\n", 1000), None);
    }

    #[test]
    fn distribution_folders_as_windows_reaches_them() {
        assert_eq!(wsl_unc("Ubuntu", "/home/lab"), "\\\\wsl.localhost\\Ubuntu\\home\\lab");
        assert_eq!(wsl_unc("Ubuntu", "/"), "\\\\wsl.localhost\\Ubuntu\\");
        assert_eq!(wsl_unc("Debian", "/etc/passwd"), "\\\\wsl.localhost\\Debian\\etc\\passwd");
    }

    #[cfg(windows)]
    #[test]
    fn a_command_prompt_runs_in_a_pseudo_console() {
        use std::io::{Read, Write};
        let pty = Pty::spawn("cmd", 80, 24, None).expect("cmd starts");
        let mut reader = pty.take_reader().expect("reader");
        let mut writer = pty.take_writer().expect("writer");
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = out.clone();
        let t = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        writer.write_all(b"echo local-term-%NUMBER_OF_PROCESSORS:~0,0%442\r\n").unwrap();
        let mut seen = false;
        for _ in 0..100 {
            if String::from_utf8_lossy(&out.lock().unwrap()).contains("local-term-442") {
                seen = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(seen, "cmd's answer: {}", String::from_utf8_lossy(&out.lock().unwrap()));
        pty.resize(100, 30);
        writer.write_all(b"exit 7\r\n").unwrap();
        assert_eq!(pty.wait(Some(10_000)), Some(7));
        pty.close();
        drop(writer);
        t.join().unwrap();
    }
}

//! Files shared with an RDP server by the built-in client (rdp_client.rs):
//! one folder or a whole drive, read-only or not, as this device's option
//! for the server says (never synced: in a shared profile nobody else may
//! switch on sharing this computer's files). The server sees it as
//! `\\tsclient\<name>` (RDPDR drive redirection).
//!
//! On Windows IronRDP's own backend serves it: it checks every path the
//! server sends and opens each part relative to the one before without
//! following a link, so nothing outside the shared folder or drive can be
//! reached. Its copy in vendor/ takes a folder as the root, not only a drive
//! (VENDORED.md there).
//!
//! On macOS and Linux IronRDP's backend joins the server's path to the
//! folder as text, so here every path is checked first (`inside`): names
//! only, no `..`, and no link on the way. A read-only share refuses every
//! change there; on Windows the backend does.
//!
//! Either way the work is done on a thread of its own (`aside`), so a slow
//! disk doesn't hold up the session.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

/// The drive's device id on the RDPDR channel (0 is the smart card's).
const DEVICE_ID: u32 = 1;

/// The name the server is told this computer has: it shows the share as
/// "<name> on Submarine".
const COMPUTER_NAME: &str = "Submarine";

/// What to share, as the tab sends it (this device's option for the server).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    pub kind: ShareKind,
    /// The folder; for a drive its root (`D:\` on Windows; elsewhere the
    /// folder it is mounted on).
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareKind {
    Folder,
    Drive,
}

/// The name the server shows the share by (`\\tsclient\<name>`): the
/// folder's own name, or the drive's letter. Letters, digits, `-` and `_`
/// only, at most 32; "Shared" when nothing is left.
pub fn share_name(share: &Share) -> String {
    let path = share.path.trim();
    let bytes = path.as_bytes();
    let raw = if share.kind == ShareKind::Drive && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && path.len() <= 3 {
        path[..1].to_ascii_uppercase()
    } else {
        let trimmed = path.trim_end_matches(['\\', '/']);
        trimmed.rsplit(['\\', '/']).next().unwrap_or_default().to_string()
    };
    let name: String = raw.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(32).collect();
    if name.is_empty() {
        "Shared".into()
    } else {
        name
    }
}

/// The folder to share, checked once before the session: an absolute path
/// to a folder that's there, its links resolved (what the server may reach
/// is decided here). On Windows a drive is `X:\` of a drive that's there.
#[cfg_attr(mobile, allow(dead_code))]
pub fn root(share: &Share) -> Result<PathBuf, String> {
    let given = share.path.trim();
    if given.is_empty() {
        return Err("no folder was chosen to share".into());
    }
    #[cfg(windows)]
    if share.kind == ShareKind::Drive {
        let b = given.as_bytes();
        let letter = (b.len() == 2 || (b.len() == 3 && b[2] == b'\\')) && b[0].is_ascii_alphabetic() && b[1] == b':';
        let root = format!("{}:\\", given.get(..1).unwrap_or("").to_ascii_uppercase());
        if !letter || !Path::new(&root).is_dir() {
            return Err(format!("{given} isn't a drive on this computer"));
        }
        return Ok(PathBuf::from(root));
    }
    let path = Path::new(given);
    if !path.is_absolute() {
        return Err(format!("{given} isn't a full path"));
    }
    let real = std::fs::canonicalize(path).map_err(|_| format!("{given} isn't there"))?;
    if !real.is_dir() {
        return Err(format!("{given} isn't a folder"));
    }
    // IronRDP's backend for macOS and Linux takes the folder as text.
    #[cfg(not(windows))]
    if real.to_str().is_none() {
        return Err(format!("{given}: the folder's path isn't text this client can share"));
    }
    // The Windows backend takes `C:\…`, not the `\\?\C:\…` resolving gives, and a
    // folder on one of this computer's drives only.
    #[cfg(windows)]
    let real = {
        let shown = real.to_string_lossy().into_owned();
        let plain = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_string();
        if plain.starts_with(r"UNC\") || plain.starts_with(r"\\") {
            return Err(format!("{given} is on a network share; only a folder on this computer's own drives can be shared"));
        }
        PathBuf::from(plain)
    };
    Ok(real)
}

/// Where a path the server sent is, inside the shared folder `base`; None
/// when it would lead out of it. The path starts with a backslash (it is
/// joined to the folder as text: without one, `\x` after `/s/Share` would
/// be `/s/Sharex`), then names between backslashes: none empty, `.` or
/// `..`, none with `/` or NUL, and no symbolic link anywhere on the way (a
/// link may point anywhere). With `listing` the last part may be a pattern:
/// it names nothing by itself, so the answer is the folder before it, which is
/// what the backend opens to look for names that fit (its `has_wildcards` has
/// the same characters).
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
pub fn inside(base: &Path, path: &str, listing: bool) -> Option<PathBuf> {
    let mut out = base.to_path_buf();
    if path.is_empty() {
        return Some(out);
    }
    let rest = path.strip_prefix('\\')?;
    if rest.is_empty() {
        return Some(out);
    }
    let parts: Vec<&str> = rest.split('\\').collect();
    let count = parts.len();
    for (i, part) in parts.into_iter().enumerate() {
        // Before anything else, in a pattern too: the backend takes a `/` for a
        // separator, and `\../../etc/*` is one part here.
        if part.contains(['/', '\0']) {
            return None;
        }
        if listing && i + 1 == count && part.contains(['*', '?', '<', '>', '"']) {
            break;
        }
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        out.push(part);
        if std::fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
    }
    Some(out)
}

/// The shared files of a session: the RDPDR channel, and what tells the
/// session's loop that it has answers to send (`Rdpdr::poll_deferred_messages`)
/// or has caught up (`load`).
pub struct Drive {
    pub channel: ironrdp::rdpdr::Rdpdr,
    pub ready: Arc<Notify>,
    pub load: Arc<Load>,
}

/// How many of the server's requests the shared files' thread (`aside`) still
/// has to do.
#[derive(Debug, Default)]
pub struct Load {
    waiting: AtomicUsize,
    /// The thread is gone: nothing is worked off any more.
    ended: AtomicBool,
}

impl Load {
    /// The most that wait before the server has to.
    const MOST: usize = 32;

    /// So many that the session reads nothing more from the server until there
    /// are fewer (`Drive::ready` tells): what it sends to be written is in
    /// memory until its turn.
    pub fn full(&self) -> bool {
        self.waiting.load(Ordering::SeqCst) >= Self::MOST && !self.ended.load(Ordering::SeqCst)
    }
}

/// The channel for `share`. Not on a phone.
pub fn channel(share: &Share) -> Result<Drive, String> {
    #[cfg(windows)]
    {
        use ironrdp_rdpdr_native::{RedirectedDrive, WindowsRdpdrBackendFactory};
        // A drive's root or a folder: the vendored backend takes both.
        let drive = RedirectedDrive::new(DEVICE_ID, share_name(share), root(share)?, share.read_only).map_err(|e| e.to_string())?;
        let factory = WindowsRdpdrBackendFactory::new(drive);
        let backend = separators::Separators(Box::new(factory.build()));
        let (backend, ready, load) = aside::Aside::new(Box::new(backend))?;
        let channel = ironrdp::rdpdr::Rdpdr::new(Box::new(backend), COMPUTER_NAME.to_owned()).with_drives(Some(factory.initial_drives()));
        Ok(Drive { channel, ready, load })
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let backend = separators::Separators(Box::new(confined::Confined::new(root(share)?, share.read_only)));
        let (backend, ready, load) = aside::Aside::new(Box::new(backend))?;
        let channel = ironrdp::rdpdr::Rdpdr::new(Box::new(backend), COMPUTER_NAME.to_owned()).with_drives(Some(vec![(DEVICE_ID, share_name(share))]));
        Ok(Drive { channel, ready, load })
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (share, DEVICE_ID, COMPUTER_NAME);
        Err("files are shared from a computer, not from a phone".into())
    }
}

/// The drives this computer has, for the form (`X:\`); none but on Windows.
pub fn drives() -> Vec<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Storage::FileSystem::GetLogicalDrives;
        let used = unsafe { GetLogicalDrives() };
        ('A'..='Z').filter(|c| used & (1 << (*c as u32 - 'A' as u32)) != 0).map(|c| format!("{c}:\\")).collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// xrdp (0.10) sends the path of an open, a new file, a delete and a
/// rename's old name with `/` between names, while its listings and lookups
/// use `\`. IronRDP refuses a path that starts with `/` as a rooted one, so
/// the server could list the share but open nothing in it. No name on
/// Windows, macOS or Linux can hold a `/`, so it is only ever a separator:
/// it becomes `\` before the backend checks the path as always. Everything
/// else is passed on as it is.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod separators {
    use ironrdp::pdu::PduResult;
    use ironrdp::rdpdr::pdu::efs::{
        AnyIoCtlCode, DecodedDeviceControlRequest, DeviceControlRequest, DeviceIoRequest, FileInformationClass, PrinterIoRequest,
        ServerDeviceAnnounceResponse, ServerDriveIoRequest,
    };
    use ironrdp::rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
    use ironrdp::rdpdr::{Rdpdr, RdpdrBackend};
    use ironrdp::svc::SvcMessage;

    #[derive(Debug)]
    pub struct Separators(pub Box<dyn RdpdrBackend>);

    ironrdp::core::impl_as_any!(Separators);

    /// `req` with `\` for every `/` in the paths it names.
    pub fn with_backslashes(req: ServerDriveIoRequest) -> ServerDriveIoRequest {
        match req {
            ServerDriveIoRequest::ServerCreateDriveRequest(mut r) => {
                r.path = r.path.replace('/', "\\");
                ServerDriveIoRequest::ServerCreateDriveRequest(r)
            }
            ServerDriveIoRequest::ServerDriveSetInformationRequest(mut r) => {
                if let FileInformationClass::Rename(to) = &mut r.set_buffer {
                    to.file_name = to.file_name.replace('/', "\\");
                }
                ServerDriveIoRequest::ServerDriveSetInformationRequest(r)
            }
            other => other,
        }
    }

    impl RdpdrBackend for Separators {
        fn supports_drive_security(&self) -> bool {
            self.0.supports_drive_security()
        }

        fn reset(&mut self) -> PduResult<()> {
            self.0.reset()
        }

        fn restore_drive(&mut self, device_id: u32) -> PduResult<()> {
            self.0.restore_drive(device_id)
        }

        fn add_drive(&mut self, device_id: u32) -> PduResult<()> {
            self.0.add_drive(device_id)
        }

        fn remove_drive(&mut self, device_id: u32) -> PduResult<Vec<SvcMessage>> {
            self.0.remove_drive(device_id)
        }

        fn handle_server_device_announce_response(&mut self, pdu: ServerDeviceAnnounceResponse) -> PduResult<()> {
            self.0.handle_server_device_announce_response(pdu)
        }

        fn handle_scard_call(&mut self, req: DeviceControlRequest<ScardIoCtlCode>, call: ScardCall) -> PduResult<Vec<SvcMessage>> {
            self.0.handle_scard_call(req, call)
        }

        fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.0.handle_drive_io_request(with_backslashes(req))
        }

        fn handle_drive_device_control(&mut self, req: DecodedDeviceControlRequest<AnyIoCtlCode>) -> PduResult<Vec<SvcMessage>> {
            self.0.handle_drive_device_control(req)
        }

        fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
            self.0.poll_deferred_messages()
        }

        fn handle_user_logged_on(&mut self, rdpdr: &mut Rdpdr) -> PduResult<Vec<SvcMessage>> {
            self.0.handle_user_logged_on(rdpdr)
        }

        fn handle_printer_io_request(&mut self, req: PrinterIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.0.handle_printer_io_request(req)
        }

        fn reject_printer_write(&mut self, req: DeviceIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.0.reject_printer_write(req)
        }
    }
}

/// The shared folder's work on a thread of its own. Files are read and written
/// in it, and on a slow disk (a network share, a disk that has to spin up) that
/// held up the session's loop: the picture, the keyboard, even Close waited for
/// the disk. The answers go back in the order of the requests, through
/// `poll_deferred_messages`.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod aside {
    use super::Load;
    use ironrdp::pdu::{pdu_other_err, PduError, PduResult};
    use ironrdp::rdpdr::pdu::efs::{
        AnyIoCtlCode, DecodedDeviceControlRequest, DeviceControlRequest, DeviceIoRequest, PrinterIoRequest, ServerDeviceAnnounceResponse,
        ServerDriveIoRequest,
    };
    use ironrdp::rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
    use ironrdp::rdpdr::{Rdpdr, RdpdrBackend};
    use ironrdp::svc::SvcMessage;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use tokio::sync::Notify;

    type Backend = Box<dyn RdpdrBackend>;
    type Answers = PduResult<Vec<SvcMessage>>;

    enum Job {
        Drive(ServerDriveIoRequest),
        Control(DecodedDeviceControlRequest<AnyIoCtlCode>),
        /// What the backend itself finished later: a lock granted, a change in a
        /// folder the server watches.
        Late,
        /// Anything else the channel tells the backend, or asks it.
        Call(Box<dyn FnOnce(&mut Backend) -> PduResult<()> + Send>),
    }

    #[derive(Debug)]
    pub struct Aside {
        /// Each with the start it belongs to (`reset`), and so its answers.
        jobs: mpsc::Sender<(u64, Job)>,
        done: mpsc::Receiver<(u64, Answers)>,
        start: u64,
        load: Arc<Load>,
        /// A `Late` is on its way.
        looking: Arc<AtomicBool>,
        /// The last thing that went wrong, until it is told.
        failed: Option<PduError>,
        /// It was told that the thread is gone.
        told_gone: bool,
        security: bool,
    }

    /// The thread's end, whatever ended it: the session isn't to wait for it.
    struct Ending(Arc<Load>, Arc<Notify>);

    impl Drop for Ending {
        fn drop(&mut self) {
            self.0.ended.store(true, Ordering::SeqCst);
            self.1.notify_one();
        }
    }

    ironrdp::core::impl_as_any!(Aside);

    impl Aside {
        /// `backend` on its thread, what is notified when it has answers or has
        /// caught up, and how much it has to do. The thread ends with this.
        pub fn new(backend: Backend) -> Result<(Self, Arc<Notify>, Arc<Load>), String> {
            let security = backend.supports_drive_security();
            let ready = Arc::new(Notify::new());
            let load = Arc::new(Load::default());
            let looking = Arc::new(AtomicBool::new(false));
            let (jobs, waiting) = mpsc::channel::<(u64, Job)>();
            let (answer, done) = mpsc::channel();
            let (tell, looked, left) = (ready.clone(), looking.clone(), load.clone());
            std::thread::Builder::new()
                .name("rdp-share".into())
                .spawn(move || {
                    // Dropped last: what is handed over after it says so is refused.
                    let _ending = Ending(left.clone(), tell.clone());
                    let (mut backend, waiting) = (backend, waiting);
                    while let Ok((start, job)) = waiting.recv() {
                        let answers = match job {
                            Job::Drive(req) => backend.handle_drive_io_request(req),
                            Job::Control(req) => backend.handle_drive_device_control(req),
                            Job::Late => {
                                looked.store(false, Ordering::SeqCst);
                                backend.poll_deferred_messages()
                            }
                            Job::Call(call) => call(&mut backend).map(|()| Vec::new()),
                        };
                        let any = !matches!(&answers, Ok(messages) if messages.is_empty());
                        if any && answer.send((start, answers)).is_err() {
                            break;
                        }
                        // After the answers: who hears of the room finds them.
                        let was_full = left.waiting.fetch_sub(1, Ordering::SeqCst) == Load::MOST;
                        if any || was_full {
                            tell.notify_one();
                        }
                    }
                })
                .map_err(|e| format!("no thread for the shared files: {e}"))?;
            Ok((Self { jobs, done, start: 0, load: load.clone(), looking, failed: None, told_gone: false, security }, ready, load))
        }

        fn hand_over(&self, job: Job) -> PduResult<()> {
            self.load.waiting.fetch_add(1, Ordering::SeqCst);
            self.jobs.send((self.start, job)).map_err(|_| pdu_other_err!("the shared files stopped working"))
        }

        /// Hands `job` over; its answers come later. Never waits: the session's
        /// loop calls this, and a disk may hang. The session goes on without the
        /// shared files when their thread is gone, and says so once.
        fn later(&mut self, job: Job) {
            if let Err(e) = self.hand_over(job) {
                if !std::mem::replace(&mut self.told_gone, true) {
                    self.failed = Some(e);
                }
            }
        }

        /// Runs `call` after everything handed over before it, and waits for it.
        /// For what a session with nothing but shared files never does.
        fn now<T: Send + 'static>(&mut self, call: impl FnOnce(&mut Backend) -> PduResult<T> + Send + 'static) -> PduResult<T> {
            let (tx, rx) = mpsc::channel();
            self.hand_over(Job::Call(Box::new(move |backend| {
                let _ = tx.send(call(backend));
                Ok(())
            })))?;
            rx.recv().map_err(|_| pdu_other_err!("the shared files stopped working"))?
        }

        fn answers(&mut self) -> Vec<SvcMessage> {
            let mut messages = Vec::new();
            for (start, done) in self.done.try_iter() {
                match done {
                    // Asked for before the last new start.
                    _ if start != self.start => {}
                    Ok(answers) => messages.extend(answers),
                    Err(e) => self.failed = Some(e),
                }
            }
            messages
        }
    }

    impl RdpdrBackend for Aside {
        fn supports_drive_security(&self) -> bool {
            self.security
        }

        /// A new start: nothing of before it is answered any more.
        fn reset(&mut self) -> PduResult<()> {
            self.start += 1;
            self.later(Job::Call(Box::new(|backend| backend.reset())));
            Ok(())
        }

        fn restore_drive(&mut self, device_id: u32) -> PduResult<()> {
            self.later(Job::Call(Box::new(move |backend| backend.restore_drive(device_id))));
            Ok(())
        }

        fn add_drive(&mut self, device_id: u32) -> PduResult<()> {
            self.now(move |backend| backend.add_drive(device_id))
        }

        fn remove_drive(&mut self, device_id: u32) -> PduResult<Vec<SvcMessage>> {
            let last = self.now(move |backend| backend.remove_drive(device_id))?;
            let mut messages = self.answers();
            messages.extend(last);
            Ok(messages)
        }

        fn handle_server_device_announce_response(&mut self, pdu: ServerDeviceAnnounceResponse) -> PduResult<()> {
            self.later(Job::Call(Box::new(move |backend| backend.handle_server_device_announce_response(pdu))));
            Ok(())
        }

        fn handle_scard_call(&mut self, req: DeviceControlRequest<ScardIoCtlCode>, call: ScardCall) -> PduResult<Vec<SvcMessage>> {
            self.now(move |backend| backend.handle_scard_call(req, call))
        }

        fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.later(Job::Drive(req));
            Ok(Vec::new())
        }

        fn handle_drive_device_control(&mut self, req: DecodedDeviceControlRequest<AnyIoCtlCode>) -> PduResult<Vec<SvcMessage>> {
            self.later(Job::Control(req));
            Ok(Vec::new())
        }

        fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
            // One at a time. With the thread gone it stays on its way, and nothing is said.
            if !self.looking.swap(true, Ordering::SeqCst) {
                let _ = self.hand_over(Job::Late);
            }
            let messages = self.answers();
            // What went wrong is told once there is nothing to send with it.
            match self.failed.take() {
                Some(e) if messages.is_empty() => Err(e),
                failed => {
                    self.failed = failed;
                    Ok(messages)
                }
            }
        }

        /// Not for the backend: `rdpdr` can't go to another thread, and neither
        /// backend of a shared folder does anything here.
        fn handle_user_logged_on(&mut self, _rdpdr: &mut Rdpdr) -> PduResult<Vec<SvcMessage>> {
            Ok(Vec::new())
        }

        fn handle_printer_io_request(&mut self, req: PrinterIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.now(move |backend| backend.handle_printer_io_request(req))
        }

        fn reject_printer_write(&mut self, req: DeviceIoRequest) -> PduResult<Vec<SvcMessage>> {
            self.now(move |backend| backend.reject_printer_write(req))
        }
    }
}

/// IronRDP's backend for macOS and Linux behind a check of every path the
/// server sends (`inside`), and of every change for a read-only share.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod confined {
    use super::inside;
    use ironrdp::pdu::PduResult;
    use ironrdp::rdpdr::pdu::efs::{
        ClientDriveQueryDirectoryResponse, ClientDriveSetInformationResponse, CreateDisposition, CreateOptions, DesiredAccess,
        DeviceCreateResponse, DeviceIoResponse, DeviceWriteResponse, FileInformationClass, Information, NtStatus, ServerDeviceAnnounceResponse, ServerDriveIoRequest,
    };
    use ironrdp::rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
    use ironrdp::rdpdr::pdu::RdpdrPdu;
    use ironrdp::rdpdr::RdpdrBackend;
    use ironrdp::svc::SvcMessage;
    use ironrdp_rdpdr_native::backend::NixRdpdrBackend;
    use std::path::PathBuf;

    /// The most one read gives (as the Windows backend's limit).
    const MAX_READ: u32 = 1024 * 1024;

    #[derive(Debug)]
    pub struct Confined {
        inner: NixRdpdrBackend,
        base: PathBuf,
        read_only: bool,
    }

    ironrdp::core::impl_as_any!(Confined);

    impl Confined {
        /// `base` is `root`'s answer: resolved, and text.
        pub fn new(base: PathBuf, read_only: bool) -> Self {
            Self { inner: NixRdpdrBackend::new(base.to_string_lossy().into_owned()), base, read_only }
        }

        /// The answer to a request that mustn't reach the backend: a path that
        /// leads out of the folder, something there that is neither a file
        /// nor a folder (opening a FIFO waits for a writer, and would hold up
        /// the whole session), or a change to a read-only share.
        fn refused(&self, req: &ServerDriveIoRequest) -> Option<Vec<SvcMessage>> {
            let answer = |pdu: RdpdrPdu| Some(vec![SvcMessage::from(pdu)]);
            match req {
                ServerDriveIoRequest::ServerCreateDriveRequest(r) => {
                    // Told at once that it can't write, a program opens the file to read.
                    let writes = r.desired_access.intersects(
                        DesiredAccess::FILE_WRITE_DATA_OR_FILE_ADD_FILE
                            | DesiredAccess::FILE_APPEND_DATA_OR_FILE_ADD_SUBDIRECTORY
                            | DesiredAccess::GENERIC_WRITE
                            | DesiredAccess::GENERIC_ALL,
                    );
                    let changes = writes
                        || r.create_disposition != CreateDisposition::FILE_OPEN
                        || r.create_options.contains(CreateOptions::FILE_DELETE_ON_CLOSE);
                    let place = inside(&self.base, &r.path, false);
                    let odd = place.as_deref().and_then(|p| std::fs::symlink_metadata(p).ok()).is_some_and(|m| !m.is_file() && !m.is_dir());
                    if place.is_none() || odd || (self.read_only && changes) {
                        return answer(RdpdrPdu::DeviceCreateResponse(DeviceCreateResponse {
                            device_io_reply: DeviceIoResponse::new(r.device_io_request.clone(), NtStatus::ACCESS_DENIED),
                            file_id: 0,
                            information: Information::empty(),
                        }));
                    }
                }
                // A listing opens the folder it names, and looks at a name it asks about.
                ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(r) if r.initial_query != 0 => {
                    let place = inside(&self.base, &r.path, true);
                    let odd = place.as_deref().and_then(|p| std::fs::symlink_metadata(p).ok()).is_some_and(|m| !m.is_file() && !m.is_dir());
                    if place.is_none() || odd {
                        return answer(RdpdrPdu::ClientDriveQueryDirectoryResponse(ClientDriveQueryDirectoryResponse {
                            device_io_reply: DeviceIoResponse::new(r.device_io_request.clone(), NtStatus::NO_MORE_FILES),
                            buffer: None,
                        }));
                    }
                }
                ServerDriveIoRequest::ServerDriveSetInformationRequest(r) => {
                    let leads_out = matches!(&r.set_buffer, FileInformationClass::Rename(to) if inside(&self.base, &to.file_name, false).is_none());
                    if self.read_only || leads_out {
                        return ClientDriveSetInformationResponse::new(r, NtStatus::ACCESS_DENIED)
                            .ok()
                            .and_then(|resp| answer(RdpdrPdu::ClientDriveSetInformationResponse(resp)));
                    }
                }
                ServerDriveIoRequest::DeviceWriteRequest(r) if self.read_only => {
                    return answer(RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                        device_io_reply: DeviceIoResponse::new(r.device_io_request.clone(), NtStatus::ACCESS_DENIED),
                        length: 0,
                    }));
                }
                _ => {}
            }
            None
        }
    }

    impl RdpdrBackend for Confined {
        fn reset(&mut self) -> PduResult<()> {
            self.inner.reset()
        }

        fn restore_drive(&mut self, device_id: u32) -> PduResult<()> {
            self.inner.restore_drive(device_id)
        }

        fn handle_server_device_announce_response(&mut self, pdu: ServerDeviceAnnounceResponse) -> PduResult<()> {
            self.inner.handle_server_device_announce_response(pdu)
        }

        fn handle_scard_call(
            &mut self,
            req: ironrdp::rdpdr::pdu::efs::DeviceControlRequest<ScardIoCtlCode>,
            call: ScardCall,
        ) -> PduResult<Vec<SvcMessage>> {
            self.inner.handle_scard_call(req, call)
        }

        fn handle_drive_io_request(&mut self, mut req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
            if let Some(answer) = self.refused(&req) {
                return Ok(answer);
            }
            // A read gives a megabyte at most (the server reads on from there):
            // IronRDP's backend makes room for all the server asks, up to 4 GB.
            match &mut req {
                ServerDriveIoRequest::DeviceReadRequest(r) => r.length = r.length.min(MAX_READ),
                // The most a read-only share allows is reading.
                ServerDriveIoRequest::ServerCreateDriveRequest(r) if self.read_only => r.desired_access.remove(DesiredAccess::MAXIMUM_ALLOWED),
                _ => {}
            }
            self.inner.handle_drive_io_request(req)
        }

        fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
            self.inner.poll_deferred_messages()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(kind: ShareKind, path: &str) -> Share {
        Share { kind, path: path.into(), read_only: false }
    }

    #[test]
    fn the_server_sees_the_folder_or_drive_by_a_plain_name() {
        assert_eq!(share_name(&share(ShareKind::Folder, "/home/alice/To the server")), "Totheserver");
        assert_eq!(share_name(&share(ShareKind::Folder, r"C:\Users\alice\Shared\")), "Shared");
        assert_eq!(share_name(&share(ShareKind::Folder, r"C:\Users\alice\Pictures_2026")), "Pictures_2026");
        assert_eq!(share_name(&share(ShareKind::Drive, r"d:\")), "D");
        assert_eq!(share_name(&share(ShareKind::Drive, "/")), "Shared", "nothing left");
        assert_eq!(share_name(&share(ShareKind::Folder, "/srv/مشترک")), "Shared");
        assert_eq!(share_name(&share(ShareKind::Folder, &format!("/x/{}", "a".repeat(60)))).len(), 32);
    }

    #[test]
    fn the_options_from_the_tab() {
        let s: Share = serde_json::from_str(r#"{"kind":"folder","path":"/tmp/x","readOnly":true}"#).unwrap();
        assert_eq!(s, Share { kind: ShareKind::Folder, path: "/tmp/x".into(), read_only: true });
        let d: Share = serde_json::from_str(r#"{"kind":"drive","path":"D:\\"}"#).unwrap();
        assert!(d.kind == ShareKind::Drive && !d.read_only, "writable unless said");
        assert!(serde_json::from_str::<Share>(r#"{"kind":"everything","path":"/"}"#).is_err());
    }

    #[test]
    fn only_a_folder_that_is_there_is_shared() {
        let dir = std::env::temp_dir().join(format!("sub-share-root-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = root(&share(ShareKind::Folder, &dir.to_string_lossy())).unwrap();
        // The folder as resolved; on Windows in its plain `C:\…` form, without
        // the `\\?\` resolving puts in front (the backend doesn't take it).
        let resolved = std::fs::canonicalize(&dir).unwrap();
        #[cfg(windows)]
        let resolved = PathBuf::from(resolved.to_string_lossy().strip_prefix(r"\\?\").expect("resolved with \\\\?\\").to_string());
        assert_eq!(ok, resolved);
        assert!(root(&share(ShareKind::Folder, "")).is_err());
        assert!(root(&share(ShareKind::Folder, "relative/folder")).is_err());
        assert!(root(&share(ShareKind::Folder, &dir.join("not-there").to_string_lossy())).is_err());
        std::fs::write(dir.join("a-file"), b"x").unwrap();
        assert!(root(&share(ShareKind::Folder, &dir.join("a-file").to_string_lossy())).is_err(), "a file isn't a folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_from_the_server_stays_in_the_folder() {
        let base = std::env::temp_dir().join(format!("sub-share-inside-{}", std::process::id()));
        std::fs::create_dir_all(base.join("docs")).unwrap();
        // The root, a name, a folder and a name in it, a new file.
        assert_eq!(inside(&base, "", false), Some(base.clone()));
        assert_eq!(inside(&base, r"\", false), Some(base.clone()));
        assert_eq!(inside(&base, r"\docs\a.txt", false), Some(base.join("docs").join("a.txt")));
        assert_eq!(inside(&base, r"\new file (2).txt", false), Some(base.join("new file (2).txt")));
        // Out of the folder, or not a plain name.
        for bad in [r"\..", r"\docs\..\..\etc\passwd", r"\.\docs", r"\docs\\a", r"\a/../../b", "\\a\0b", "docs", r"docs\a", r"\docs\"] {
            assert_eq!(inside(&base, bad, false), None, "{bad:?}");
        }
        // A listing: the last name may end in `*`, which isn't part of it.
        assert_eq!(inside(&base, r"\*", true), Some(base.clone()));
        assert_eq!(inside(&base, r"\docs\*", true), Some(base.join("docs")));
        assert_eq!(inside(&base, r"\..*", true), Some(base.clone()), "names that start with two dots, not the folder above");
        assert_eq!(inside(&base, r"\..\*", true), None, "the folder above, listed");
        // A `/` separates names for the backend, in a pattern as anywhere else.
        for bad in [r"\../*", r"\../../../../etc/*", r"\docs\../../*", r"\docs/*", r"\out/*", "\\a\0*"] {
            assert_eq!(inside(&base, bad, true), None, "{bad:?}");
        }
        // Patterns as Windows sends them, for `*.txt` and `a?.*`; one name asked about.
        assert_eq!(inside(&base, r"\docs\<.txt", true), Some(base.join("docs")));
        assert_eq!(inside(&base, "\\docs\\a>\"*", true), Some(base.join("docs")));
        assert_eq!(inside(&base, r"\docs\a.txt", true), Some(base.join("docs").join("a.txt")));
        assert_eq!(inside(&base, r"\d*\a.txt", true), Some(base.join("d*").join("a.txt")), "a pattern is only ever the last part");
        assert_eq!(inside(&base, r"\docs\*", false), Some(base.join("docs").join("*")), "a `*` is a name's own elsewhere");
        #[cfg(unix)]
        {
            // A link inside that points out: never followed, wherever it is on the way.
            std::os::unix::fs::symlink("/etc", base.join("out")).unwrap();
            assert_eq!(inside(&base, r"\out", false), None);
            assert_eq!(inside(&base, r"\out\passwd", false), None);
            assert_eq!(inside(&base, r"\out", true), None);
            assert_eq!(inside(&base, r"\out\*", true), None);
            assert_eq!(inside(&base, r"\out*", true), Some(base.clone()), "only its name is looked at");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn odd_files_and_big_reads_in_the_folder_hold_nothing_up() {
        use ironrdp::core::ReadCursor;
        use ironrdp::rdpdr::pdu::efs::{DeviceIoRequest, ServerDriveIoRequest};
        use ironrdp::rdpdr::RdpdrBackend;
        let dir = std::env::temp_dir().join(format!("sub-share-odd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("small.txt"), b"hello").unwrap();
        assert!(std::process::Command::new("mkfifo").arg(dir.join("pipe")).status().unwrap().success());
        let base = std::fs::canonicalize(&dir).unwrap();
        let mut backend = confined::Confined::new(base, false);
        // A request as a server sends it (device 1), and the answer's bytes.
        let mut send = |file_id: u32, major: u32, payload: Vec<u8>| -> Vec<u8> {
            let mut bytes = Vec::new();
            for x in [1u32, file_id, 7, major, 0] {
                bytes.extend(x.to_le_bytes());
            }
            bytes.extend(payload);
            let mut src = ReadCursor::new(&bytes);
            let io = DeviceIoRequest::decode(&mut src).unwrap();
            let req = ServerDriveIoRequest::decode(io, &mut src).unwrap();
            backend.handle_drive_io_request(req).unwrap()[0].encode_unframed_pdu().unwrap()
        };
        // Opened to read (FILE_OPEN).
        let open = |path: &str| {
            let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let mut bytes = Vec::new();
            for x in [0x0012_0089u32, 0, 0, 0, 7, 1, 0, (units.len() * 2) as u32] {
                bytes.extend(x.to_le_bytes());
            }
            bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
            bytes
        };
        let status = |r: &[u8]| u32::from_le_bytes(r[12..16].try_into().unwrap());
        // A FIFO: refused at once, not opened (that would wait for a writer).
        assert_eq!(status(&send(0, 0, open(r"\pipe"))), 0xC000_0022, "access denied");
        // A read asking for 4 GB gets what there is, without room made for 4 GB.
        let r = send(0, 0, open(r"\small.txt"));
        assert_eq!(status(&r), 0);
        let file_id = u32::from_le_bytes(r[16..20].try_into().unwrap());
        let mut read = u32::MAX.to_le_bytes().to_vec();
        read.extend(0u64.to_le_bytes());
        read.extend([0u8; 20]);
        let r = send(file_id, 3, read);
        assert_eq!(status(&r), 0);
        assert_eq!(&r[20..], b"hello");
        // The server can't use up this process's file handles.
        for _ in 1..ironrdp_rdpdr_native::backend::MAX_OPEN_FILES {
            assert_eq!(status(&send(0, 0, open(r"\small.txt"))), 0);
        }
        assert_eq!(status(&send(0, 0, open(r"\small.txt"))), 0xC000_0001, "unsuccessful");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // A listing opens the folder it names, and a FIFO in its place would wait for
    // a writer, with the session behind it. One that is only a name in the folder
    // is listed like any other.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_listing_of_a_fifo_by_a_name_with_a_star_holds_nothing_up() {
        use ironrdp::core::ReadCursor;
        use ironrdp::rdpdr::pdu::efs::{DeviceIoRequest, ServerDriveIoRequest};
        use ironrdp::rdpdr::RdpdrBackend;
        let dir = std::env::temp_dir().join(format!("sub-share-star-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs").join("a.txt"), b"x").unwrap();
        assert!(std::process::Command::new("mkfifo").arg(dir.join("pipe")).status().unwrap().success());
        let base = std::fs::canonicalize(&dir).unwrap();
        let (done, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut backend = confined::Confined::new(base, false);
            let mut send = |file_id: u32, major: u32, minor: u32, payload: Vec<u8>| -> Vec<u8> {
                let mut bytes = Vec::new();
                for x in [1u32, file_id, 7, major, minor] {
                    bytes.extend(x.to_le_bytes());
                }
                bytes.extend(payload);
                let mut src = ReadCursor::new(&bytes);
                let io = DeviceIoRequest::decode(&mut src).unwrap();
                let req = ServerDriveIoRequest::decode(io, &mut src).unwrap();
                backend.handle_drive_io_request(req).unwrap()[0].encode_unframed_pdu().unwrap()
            };
            let text = |path: &str| path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
            let status = |r: Vec<u8>| u32::from_le_bytes(r[12..16].try_into().unwrap());
            let handle = |r: &[u8]| u32::from_le_bytes(r[16..20].try_into().unwrap());
            // The folder, opened as a server does before it lists anything.
            let open = || {
                let mut request = Vec::new();
                for x in [0x0012_0089u32, 0, 0, 0, 7, 1, 0, text(r"\").len() as u32] {
                    request.extend(x.to_le_bytes());
                }
                request.extend(text(r"\"));
                request
            };
            // A first look (FILE_BOTH_DIRECTORY_INFORMATION, initial): the same as opening what it names.
            let list = |path: &str| {
                let name = text(path);
                let mut query = 3u32.to_le_bytes().to_vec();
                query.push(1);
                query.extend((name.len() as u32).to_le_bytes());
                query.extend([0u8; 23]);
                query.extend(name);
                query
            };
            let file_id = handle(&send(0, 0, 0, open()));
            let pipe = status(send(file_id, 0x0C, 1, list(r"\pipe*")));
            let in_pipe = status(send(file_id, 0x0C, 1, list(r"\pipe\*")));
            let docs = status(send(file_id, 0x0C, 1, list(r"\docs\*")));
            // A listing holds a file handle too: it counts towards the limit.
            let mut other = 0;
            for _ in 2..ironrdp_rdpdr_native::backend::MAX_OPEN_FILES {
                let opened = send(0, 0, 0, open());
                other = handle(&opened);
                assert_eq!(status(opened), 0);
            }
            let one_more = status(send(0, 0, 0, open()));
            let one_more_list = status(send(other, 0x0C, 1, list(r"\docs\*")));
            // A handle's next listing takes the place of the one it had.
            let next_list = status(send(file_id, 0x0C, 1, list(r"\docs\*")));
            done.send([pipe, in_pipe, docs, one_more, one_more_list, next_list]).unwrap();
        });
        let [pipe, in_pipe, docs, one_more, one_more_list, next_list] =
            answers.recv_timeout(std::time::Duration::from_secs(10)).expect("answered, not waiting for a writer");
        assert_eq!(pipe, 0, "listed by its name");
        assert_eq!(in_pipe, 0x8000_0006, "no more files");
        assert_eq!(docs, 0, "a folder is listed as before");
        assert_eq!(one_more, 0xC000_0001, "unsuccessful");
        assert_eq!(one_more_list, 0xC000_000F, "no such file");
        assert_eq!(next_list, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server's requests to the backend for macOS and Linux, as the bytes it
    /// sends, and what it reads in the answers.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod served {
        use super::super::confined::Confined;
        use ironrdp::core::ReadCursor;
        use ironrdp::rdpdr::pdu::efs::{DeviceIoRequest, ServerDriveIoRequest};
        use ironrdp::rdpdr::RdpdrBackend;

        pub const OPEN: u32 = 1;
        pub const CREATE: u32 = 2;
        pub const OPEN_IF: u32 = 3;
        pub const OVERWRITE_IF: u32 = 5;
        pub const SUPERSEDE: u32 = 0;
        /// FILE_GENERIC_READ; with FILE_GENERIC_WRITE; MAXIMUM_ALLOWED; DELETE.
        pub const READ: u32 = 0x0012_0089;
        pub const WRITE: u32 = 0x0012_019F;
        pub const MOST: u32 = 0x0200_0000;
        pub const DELETE: u32 = 0x0001_0000;
        pub const FOLDER: u32 = 1;
        pub const DELETE_ON_CLOSE: u32 = 0x1000;

        pub const NO_SUCH_FILE: u32 = 0xC000_000F;
        pub const ACCESS_DENIED: u32 = 0xC000_0022;
        pub const NAME_COLLISION: u32 = 0xC000_0035;
        pub const PATH_NOT_FOUND: u32 = 0xC000_003A;
        pub const NOT_EMPTY: u32 = 0xC000_0101;
        pub const NO_MORE_FILES: u32 = 0x8000_0006;

        pub struct Server(pub Confined);

        fn text(s: &str) -> Vec<u8> {
            s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
        }

        fn number(r: &[u8], at: usize) -> u32 {
            u32::from_le_bytes(r[at..at + 4].try_into().unwrap())
        }

        impl Server {
            /// A folder of the test's own, shared.
            pub fn new(name: &str, read_only: bool) -> (Self, std::path::PathBuf) {
                let dir = std::env::temp_dir().join(format!("sub-share-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let base = std::fs::canonicalize(&dir).unwrap();
                (Self(Confined::new(base.clone(), read_only)), base)
            }

            fn send(&mut self, file_id: u32, major: u32, minor: u32, payload: Vec<u8>) -> Vec<u8> {
                let mut bytes: Vec<u8> = [1u32, file_id, 7, major, minor].into_iter().flat_map(u32::to_le_bytes).collect();
                bytes.extend(payload);
                let mut src = ReadCursor::new(&bytes);
                let io = DeviceIoRequest::decode(&mut src).unwrap();
                let req = ServerDriveIoRequest::decode(io, &mut src).unwrap();
                self.0.handle_drive_io_request(req).unwrap()[0].encode_unframed_pdu().unwrap()
            }

            /// The handle, or the status it was refused with.
            pub fn open(&mut self, path: &str, access: u32, disposition: u32, options: u32) -> Result<u32, u32> {
                let name = text(path);
                let mut payload: Vec<u8> = [access, 0, 0, 0, 7, disposition, options, name.len() as u32].into_iter().flat_map(u32::to_le_bytes).collect();
                payload.extend(name);
                let r = self.send(0, 0, 0, payload);
                match number(&r, 12) {
                    0 => Ok(number(&r, 16)),
                    status => Err(status),
                }
            }

            pub fn write(&mut self, file_id: u32, at: u64, data: &[u8]) -> u32 {
                let mut payload = (data.len() as u32).to_le_bytes().to_vec();
                payload.extend(at.to_le_bytes());
                payload.extend([0u8; 20]);
                payload.extend(data);
                number(&self.send(file_id, 4, 0, payload), 12)
            }

            pub fn close(&mut self, file_id: u32) -> u32 {
                number(&self.send(file_id, 2, 0, vec![0; 32]), 12)
            }

            pub fn rename(&mut self, file_id: u32, to: &str) -> u32 {
                let name = text(to);
                let mut payload = 10u32.to_le_bytes().to_vec();
                payload.extend((name.len() as u32 + 6).to_le_bytes());
                payload.extend([0u8; 24]);
                payload.extend([0, 0]);
                payload.extend((name.len() as u32).to_le_bytes());
                payload.extend(name);
                number(&self.send(file_id, 6, 0, payload), 12)
            }

            /// Marks what the handle is open on as to be deleted.
            pub fn delete(&mut self, file_id: u32) -> u32 {
                let mut payload = 13u32.to_le_bytes().to_vec();
                payload.extend(1u32.to_le_bytes());
                payload.extend([0u8; 24]);
                payload.push(1);
                number(&self.send(file_id, 6, 0, payload), 12)
            }

            /// One step of a listing, the first with its `path`: the answer, or its status.
            pub fn step(&mut self, file_id: u32, class: u32, path: Option<&str>) -> Result<Vec<u8>, u32> {
                let name = path.map(text).unwrap_or_default();
                let mut payload = class.to_le_bytes().to_vec();
                payload.push(path.is_some() as u8);
                payload.extend((name.len() as u32).to_le_bytes());
                payload.extend([0u8; 23]);
                payload.extend(name);
                let r = self.send(file_id, 0x0C, 1, payload);
                match number(&r, 12) {
                    0 => Ok(r[20..].to_vec()),
                    status => Err(status),
                }
            }

            /// One name of a listing (FILE_BOTH_DIRECTORY_INFORMATION), and when it was changed.
            pub fn name(&mut self, file_id: u32, path: Option<&str>) -> Result<(String, u64), u32> {
                let r = self.step(file_id, 3, path)?;
                let len = number(&r, 60) as usize;
                let units: Vec<u16> = r[93..93 + len].chunks_exact(2).map(|u| u16::from_le_bytes([u[0], u[1]])).collect();
                let changed = u64::from_le_bytes(r[24..32].try_into().unwrap());
                Ok((String::from_utf16(&units).unwrap().trim_end_matches('\0').to_string(), changed))
            }

            /// All of a listing, in order of name.
            pub fn names(&mut self, path: &str) -> Vec<String> {
                let folder = self.open(r"\", READ, OPEN, FOLDER).unwrap();
                let mut names = Vec::new();
                let mut next = self.name(folder, Some(path));
                while let Ok((name, _)) = next {
                    names.push(name);
                    next = self.name(folder, None);
                }
                self.close(folder);
                names.sort();
                names
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_file_on_the_share_opens_for_what_the_server_asks() {
        use served::*;
        let (mut server, dir) = Server::new("open", false);
        // One that is there is changed in place: it used to open to read only, and every write failed.
        std::fs::write(dir.join("notes.txt"), b"hello").unwrap();
        let file = server.open(r"\notes.txt", WRITE, OPEN, 0).unwrap();
        assert_eq!(server.write(file, 0, b"J"), 0);
        assert_eq!(server.write(file, u64::MAX, b"y"), 0, "at the end");
        assert_eq!(server.close(file), 0);
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"Jelloy");
        // Opened to read, it isn't written.
        let file = server.open(r"\notes.txt", READ, OPEN_IF, 0).unwrap();
        assert_ne!(server.write(file, 0, b"x"), 0);
        server.close(file);
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"Jelloy");
        // One the user may only read opens to read, and for as much as there is.
        let locked = dir.join("locked.txt");
        std::fs::write(&locked, b"x").unwrap();
        let mut only_read = std::fs::metadata(&locked).unwrap().permissions();
        only_read.set_readonly(true);
        std::fs::set_permissions(&locked, only_read).unwrap();
        assert!(server.open(r"\locked.txt", READ, OPEN, 0).is_ok());
        assert!(server.open(r"\locked.txt", READ, OPEN_IF, 0).is_ok());
        assert!(server.open(r"\locked.txt", MOST, OPEN, 0).is_ok());
        // Not for root, which may write it.
        if std::fs::OpenOptions::new().write(true).open(&locked).is_err() {
            assert_eq!(server.open(r"\locked.txt", WRITE, OPEN, 0), Err(ACCESS_DENIED));
        }
        // Superseded: replaced, not added to.
        std::fs::write(dir.join("report.txt"), b"the old and long report").unwrap();
        for disposition in [SUPERSEDE, OVERWRITE_IF] {
            let file = server.open(r"\report.txt", WRITE, disposition, 0).unwrap();
            assert_eq!(server.write(file, 0, b"new"), 0);
            server.close(file);
            assert_eq!(std::fs::read(dir.join("report.txt")).unwrap(), b"new");
        }
        // What isn't there, and what is: programs go by the difference.
        assert_eq!(server.open(r"\none.txt", READ, OPEN, 0), Err(NO_SUCH_FILE));
        assert_eq!(server.open(r"\none\a.txt", WRITE, CREATE, 0), Err(PATH_NOT_FOUND));
        assert_eq!(server.open(r"\report.txt", WRITE, CREATE, 0), Err(NAME_COLLISION));
        assert!(server.open(r"\docs", READ, CREATE, FOLDER).is_ok());
        assert_eq!(server.open(r"\docs", READ, CREATE, FOLDER), Err(NAME_COLLISION));
        assert!(server.open(r"\docs", WRITE, OPEN, FOLDER).is_ok(), "a folder opens whatever is asked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn what_opens_to_be_deleted_goes_when_it_closes() {
        use served::*;
        let (mut server, dir) = Server::new("delete", false);
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("full").join("inside")).unwrap();
        // xrdp deletes this way.
        let file = server.open(r"\a.txt", DELETE, OPEN, DELETE_ON_CLOSE).unwrap();
        assert!(dir.join("a.txt").exists());
        assert_eq!(server.close(file), 0);
        assert!(!dir.join("a.txt").exists());
        // A folder once it is empty; until then the server hears why not.
        let folder = server.open(r"\full", DELETE, OPEN, DELETE_ON_CLOSE | FOLDER).unwrap();
        assert_eq!(server.close(folder), NOT_EMPTY);
        let folder = server.open(r"\full\inside", DELETE, OPEN, DELETE_ON_CLOSE | FOLDER).unwrap();
        assert_eq!(server.close(folder), 0);
        assert!(dir.join("full").is_dir() && !dir.join("full").join("inside").exists());
        // Never the shared folder itself.
        assert_eq!(server.open(r"\", DELETE, OPEN, DELETE_ON_CLOSE | FOLDER), Err(ACCESS_DENIED));
        // A handle goes on under a new name: what has the old one since is left alone.
        std::fs::write(dir.join("draft.txt"), b"1").unwrap();
        let file = server.open(r"\draft.txt", DELETE, OPEN, 0).unwrap();
        assert_eq!(server.rename(file, r"\final.txt"), 0);
        std::fs::write(dir.join("draft.txt"), b"2").unwrap();
        assert_eq!(server.delete(file), 0);
        server.close(file);
        assert!(dir.join("draft.txt").exists() && !dir.join("final.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The path a handle was opened by can lead somewhere else since: to another
    // file, or through a link out of the folder.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_handle_changes_nothing_but_what_it_is_open_on() {
        use served::*;
        let (mut server, dir) = Server::new("stale", false);
        let outside = dir.with_file_name(format!("sub-share-stale-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("key"), b"secret").unwrap();
        // `\s` has a link that leads out; `\a\x\key` is the server's own.
        std::fs::create_dir(dir.join("s")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("s").join("x")).unwrap();
        std::fs::create_dir_all(dir.join("a").join("x")).unwrap();
        let mut open: Vec<u32> = Vec::new();
        for options in [0, 0, DELETE_ON_CLOSE] {
            open.push(server.open(r"\a\x\key", WRITE | DELETE, OPEN_IF, options).unwrap());
        }
        let folder = server.open(r"\a\x", READ, OPEN, FOLDER).unwrap();
        assert_eq!(server.name(folder, Some(r"\a\x\*")).unwrap().0, ".");
        // The server's goes, and the other folder takes its name: `\a\x\key` is the user's now.
        std::fs::remove_dir_all(dir.join("a")).unwrap();
        let s = server.open(r"\s", DELETE, OPEN, FOLDER).unwrap();
        assert_eq!(server.rename(s, r"\a"), 0);
        assert_eq!(std::fs::read(dir.join("a").join("x").join("key")).unwrap(), b"secret");
        assert_eq!(server.rename(open[0], r"\stolen"), NO_SUCH_FILE);
        assert_eq!(server.delete(open[1]), NO_SUCH_FILE);
        assert_eq!(server.close(open[2]), 0, "gone already is what was asked for");
        assert_eq!(server.name(folder, None), Err(NO_MORE_FILES), "nothing is told about what is there now");
        assert_eq!(std::fs::read(outside.join("key")).unwrap(), b"secret");
        assert!(!dir.join("stolen").exists());

        // The same in the folder: what took the file's name stays.
        std::fs::write(dir.join("old.txt"), b"old").unwrap();
        std::fs::write(dir.join("new.txt"), b"new").unwrap();
        let old = server.open(r"\old.txt", DELETE, OPEN, DELETE_ON_CLOSE).unwrap();
        let new = server.open(r"\new.txt", DELETE, OPEN, 0).unwrap();
        std::fs::remove_file(dir.join("old.txt")).unwrap();
        assert_eq!(server.rename(new, r"\old.txt"), 0);
        assert_eq!(server.close(old), 0);
        assert_eq!(std::fs::read(dir.join("old.txt")).unwrap(), b"new");
        // The handle that moved it is still good for it.
        assert_eq!(server.rename(new, r"\last.txt"), 0);
        assert!(dir.join("last.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_listing_has_all_that_fits_and_goes_on_past_what_is_gone() {
        use served::*;
        let (mut server, dir) = Server::new("list", false);
        std::fs::create_dir(dir.join("docs")).unwrap();
        for name in ["a.txt", "b.TXT", "c.txt.bak", "read me"] {
            std::fs::write(dir.join("docs").join(name), b"12345").unwrap();
        }
        // A folder has `.` and `..` first, the share's root has neither.
        assert_eq!(server.names(r"\*"), ["docs"]);
        assert_eq!(server.names(r"\docs\*"), [".", "..", "a.txt", "b.TXT", "c.txt.bak", "read me"]);
        // `*.txt` as Windows asks for it, in capitals or not; one name; none that fits.
        assert_eq!(server.names(r"\docs\<.txt"), ["a.txt", "b.TXT"]);
        assert_eq!(server.names(r"\docs\*me"), ["read me"]);
        assert_eq!(server.names(r"\docs\read me"), ["read me"]);
        assert!(server.names(r"\docs\*.pdf").is_empty());
        assert!(server.names(r"\none\*").is_empty());
        let folder = server.open(r"\docs", READ, OPEN, FOLDER).unwrap();
        assert_eq!(server.name(folder, Some(r"\docs\*.pdf")), Err(NO_SUCH_FILE));
        assert_eq!(server.name(folder, Some(&format!(r"\docs\{}", "*".repeat(256)))), Err(0xC000_0033), "too long a pattern");
        // The four forms a client has to know.
        for class in [1, 2, 3, 12] {
            assert!(server.step(folder, class, Some(r"\docs\a.txt")).is_ok(), "{class}");
        }
        // "Date modified" is when it was changed, not when it was read last.
        let day = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(dir.join("docs").join("a.txt")).unwrap().set_modified(day).unwrap();
        assert_eq!(server.name(folder, Some(r"\docs\a.txt")).unwrap().1, (1_000_000_000 + 11_644_473_600) * 10_000_000);
        // Files that go while the folder is listed, and names that aren't text,
        // don't end the listing: every file that stayed is in it.
        for i in 0..40 {
            std::fs::write(dir.join("docs").join(format!("temp{i:02}")), b"").unwrap();
        }
        #[cfg(target_os = "linux")]
        std::fs::write(dir.join("docs").join(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"caf\xe9")), b"").unwrap();
        let mut names = vec![server.name(folder, Some(r"\docs\*")).unwrap().0];
        // Past `.` and `..`, so that the names in the folder have been read.
        for _ in 0..2 {
            names.push(server.name(folder, None).unwrap().0);
        }
        for i in 0..40 {
            std::fs::remove_file(dir.join("docs").join(format!("temp{i:02}"))).unwrap();
        }
        let end = loop {
            match server.name(folder, None) {
                Ok((name, _)) => names.push(name),
                Err(status) => break status,
            }
        };
        assert_eq!(end, NO_MORE_FILES);
        // The one that may have been given before it went.
        assert!(names.iter().filter(|name| name.starts_with("temp")).count() <= 1, "{names:?}");
        names.retain(|name| !name.starts_with("temp"));
        names.sort();
        assert_eq!(names, [".", "..", "a.txt", "b.TXT", "c.txt.bak", "read me"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_read_only_share_opens_to_read_and_nothing_else() {
        use served::*;
        let (mut server, dir) = Server::new("ro", true);
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        assert!(server.open(r"\a.txt", READ, OPEN, 0).is_ok());
        for (access, disposition, options) in [(WRITE, OPEN, 0), (READ, OPEN_IF, 0), (READ, OVERWRITE_IF, 0), (DELETE, OPEN, DELETE_ON_CLOSE)] {
            assert_eq!(server.open(r"\a.txt", access, disposition, options), Err(ACCESS_DENIED), "{access:#x} {disposition} {options:#x}");
        }
        let file = server.open(r"\a.txt", MOST, OPEN, 0).unwrap();
        assert_eq!(server.write(file, 0, b"y"), ACCESS_DENIED);
        assert_eq!(server.delete(file), ACCESS_DENIED);
        assert_eq!(server.close(file), 0);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The backend's work holds nothing up: a request is handed over at once, and
    // its answer comes later, in turn. What was asked before a new start isn't
    // answered after it.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_slow_disk_doesnt_hold_the_session_up() {
        use ironrdp::pdu::PduResult;
        use ironrdp::rdpdr::pdu::efs::{
            DeviceCloseRequest, DeviceCloseResponse, DeviceControlRequest, DeviceIoRequest, DeviceIoResponse, MajorFunction, MinorFunction, NtStatus,
            ServerDeviceAnnounceResponse, ServerDriveIoRequest,
        };
        use ironrdp::rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
        use ironrdp::rdpdr::pdu::RdpdrPdu;
        use ironrdp::rdpdr::RdpdrBackend;
        use ironrdp::svc::SvcMessage;
        use std::sync::mpsc::{channel, Receiver};
        use std::time::Duration;

        /// Answers a request when the test says so, and has one late answer.
        #[derive(Debug)]
        struct Slow {
            go: Receiver<()>,
            late: Option<u32>,
        }
        ironrdp::core::impl_as_any!(Slow);
        fn answer(request: DeviceIoRequest) -> Vec<SvcMessage> {
            let device_io_response = DeviceIoResponse::new(request, NtStatus::SUCCESS);
            vec![SvcMessage::from(RdpdrPdu::DeviceCloseResponse(DeviceCloseResponse { device_io_response }))]
        }
        fn request(completion_id: u32) -> DeviceIoRequest {
            DeviceIoRequest { device_id: 1, file_id: 1, completion_id, major_function: MajorFunction::Close, minor_function: MinorFunction::from(0) }
        }
        impl RdpdrBackend for Slow {
            fn handle_server_device_announce_response(&mut self, _: ServerDeviceAnnounceResponse) -> PduResult<()> {
                Ok(())
            }
            fn handle_scard_call(&mut self, _: DeviceControlRequest<ScardIoCtlCode>, _: ScardCall) -> PduResult<Vec<SvcMessage>> {
                Ok(Vec::new())
            }
            fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
                self.go.recv().unwrap();
                match req {
                    ServerDriveIoRequest::DeviceCloseRequest(r) => Ok(answer(r.device_io_request)),
                    other => panic!("not asked here: {other:?}"),
                }
            }
            fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
                Ok(self.late.take().map(request).map(answer).unwrap_or_default())
            }
        }

        let (go, wait) = channel();
        let (mut aside, ready, load) = aside::Aside::new(Box::new(Slow { go: wait, late: None })).unwrap();
        let ask = |aside: &mut aside::Aside, id: u32| {
            let req = ServerDriveIoRequest::DeviceCloseRequest(DeviceCloseRequest { device_io_request: request(id) });
            assert!(aside.handle_drive_io_request(req).unwrap().is_empty(), "nothing yet");
        };
        // The completion ids of the answers there are.
        let answered = |aside: &mut aside::Aside| -> Vec<u32> {
            let messages = aside.poll_deferred_messages().unwrap();
            messages.iter().map(|m| u32::from_le_bytes(m.encode_unframed_pdu().unwrap()[8..12].try_into().unwrap())).collect()
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let told = || runtime.block_on(async { tokio::time::timeout(Duration::from_secs(10), ready.notified()).await.expect("told that there are answers") });

        for id in 1..=3 {
            ask(&mut aside, id);
        }
        assert!(answered(&mut aside).is_empty(), "handed over, not waited for");
        for _ in 1..=3 {
            go.send(()).unwrap();
        }
        let mut all = Vec::new();
        while all.len() < 3 {
            told();
            all.extend(answered(&mut aside));
        }
        assert_eq!(all, [1, 2, 3], "in turn");

        // A new start doesn't wait for what is running, and drops its answer.
        ask(&mut aside, 4);
        aside.reset().unwrap();
        ask(&mut aside, 5);
        for _ in 4..=5 {
            go.send(()).unwrap();
        }
        let mut after = Vec::new();
        while after.is_empty() {
            told();
            after = answered(&mut aside);
        }
        assert_eq!(after, [5]);

        // A disk that hangs takes any number of requests without a wait; past
        // some of them the session is told to read no more from the server, until
        // the disk has caught up.
        assert!(!load.full());
        let many = 100..200;
        for id in many.clone() {
            ask(&mut aside, id);
        }
        assert!(load.full());
        for _ in many.clone() {
            go.send(()).unwrap();
        }
        while load.full() {
            told();
        }
        let mut all = Vec::new();
        while all.len() < many.len() {
            all.extend(answered(&mut aside));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(all, many.collect::<Vec<u32>>());

        // With the thread gone (the backend panics once nobody can say "go"),
        // the session goes on reading, and hears of it once.
        for id in 0..50 {
            ask(&mut aside, id);
        }
        assert!(load.full());
        drop(go);
        while load.full() {
            told();
        }
        let mut said = 0;
        for id in 0..3 {
            ask(&mut aside, id);
            said += aside.poll_deferred_messages().is_err() as u32;
        }
        assert_eq!(said, 1);

        // The backend's own late answers come through too, at the first look or,
        // when the thread takes longer, once it has told.
        let (_go, wait) = channel();
        let (mut aside, ready, _load) = aside::Aside::new(Box::new(Slow { go: wait, late: Some(9) })).unwrap();
        let mut late = answered(&mut aside);
        if late.is_empty() {
            runtime.block_on(async { tokio::time::timeout(Duration::from_secs(10), ready.notified()).await.expect("told") });
            late = answered(&mut aside);
        }
        assert_eq!(late, [9]);
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn xrdp_opens_a_file_by_a_path_with_slashes() {
        use ironrdp::core::ReadCursor;
        use ironrdp::rdpdr::pdu::efs::{DeviceIoRequest, ServerDriveIoRequest};
        // How xrdp 0.10 asks to open `\hello.txt` to read it (from its traffic): device 1,
        // file 0, completion 2, create; read data + synchronize, shared, open, synchronous
        // I/O; and the path "/hello.txt".
        let create = |path: &str| {
            let mut bytes = Vec::new();
            let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
            for x in [1u32, 0, 2, 0, 0, 0x0010_0001, 0, 0, 0, 7, 1, 0x20, (units.len() * 2) as u32] {
                bytes.extend(x.to_le_bytes());
            }
            bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
            let mut src = ReadCursor::new(&bytes);
            let io = DeviceIoRequest::decode(&mut src).unwrap();
            match separators::with_backslashes(ServerDriveIoRequest::decode(io, &mut src).unwrap()) {
                ServerDriveIoRequest::ServerCreateDriveRequest(r) => r.path,
                other => panic!("not a create request: {other:?}"),
            }
        };
        assert_eq!(create("/hello.txt"), r"\hello.txt");
        assert_eq!(create("/docs/a b.txt"), r"\docs\a b.txt");
        assert_eq!(create(r"\as\before"), r"\as\before");
        // The backend still checks what comes out: a way out stays a way out.
        let base = std::env::temp_dir();
        assert_eq!(inside(&base, &create("/../etc/passwd"), false), None);
        assert_eq!(inside(&base, &create("//server/share"), false), None);
    }
}

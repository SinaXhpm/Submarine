use std::collections::HashSet;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;

use ironrdp_core::impl_as_any;
use ironrdp_pdu::{PduResult, encode_err};
use ironrdp_rdpdr::pdu::RdpdrPdu;
use ironrdp_rdpdr::pdu::efs::*;
use ironrdp_rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
use ironrdp_rdpdr::{
    RdpdrBackend, RdpdrBackendFactory, RdpdrBackendFactoryResult, RdpdrBackendProduct, RdpdrDrive, RdpdrPrinter,
};
use ironrdp_svc::SvcMessage;
use nix::dir::{Dir, OwningIter};
use nix::fcntl::OFlag;
use tracing::{debug, warn};

use super::printer::{PrintTarget, PrinterSpooler, unsupported_response, write_response};

/// The most file handles a server may hold at once: its open files, and a folder
/// being listed for each. With this process's handles gone, everything else in
/// it fails too. Half of what a process starts with: 1024 on a Linux desktop,
/// 256 for an app on macOS.
pub const MAX_OPEN_FILES: usize = if cfg!(target_os = "macos") { 128 } else { 512 };

#[derive(Debug, Default)]
pub struct NixRdpdrBackend {
    file_id: u32,
    file_base: String,
    file_map: std::collections::HashMap<u32, std::fs::File>,
    file_path_map: std::collections::HashMap<u32, String>,
    file_dir_map: std::collections::HashMap<u32, Listing>,
    /// The handles opened with FILE_DELETE_ON_CLOSE: what they are open on goes once they close.
    delete_on_close: HashSet<u32>,
    /// Print-job handling for the virtual printer, when one is announced.
    printer: Option<Printer>,
}

#[derive(Debug)]
struct Printer {
    device_id: u32,
    spooler: PrinterSpooler,
}

impl NixRdpdrBackend {
    pub fn new(file_base: String) -> Self {
        Self {
            file_base,
            ..Default::default()
        }
    }

    fn at_handle_limit(&self) -> bool {
        self.file_map.len() + self.file_dir_map.len() >= MAX_OPEN_FILES
    }

    /// After a rename: a handle open on what moved, or on something in it when it was a folder, goes on under
    /// the new name. With the old one, a delete through that handle would miss it, or take whatever has the
    /// old name since.
    fn moved(&mut self, from: &str, to: &str) {
        let paths = self
            .file_path_map
            .values_mut()
            .chain(self.file_dir_map.values_mut().map(|listing| &mut listing.folder));
        for path in paths {
            let rest = path.strip_prefix(from).filter(|rest| rest.is_empty() || rest.starts_with('/'));
            if let Some(new) = rest.map(|rest| format!("{to}{rest}")) {
                *path = new;
            }
        }
    }

    /// Accepts print jobs for the virtual printer announced as `device_id` and sends them to
    /// `target`.
    #[must_use]
    pub fn with_printer(mut self, device_id: u32, target: PrintTarget) -> Self {
        self.printer = Some(Printer {
            device_id,
            spooler: PrinterSpooler::new(target),
        });
        self
    }
}

impl_as_any!(NixRdpdrBackend);

/// What the server is told about a failed call. Programs go by it: a file that isn't there is made, one in
/// the way is asked about, one that can't be written is opened to read.
fn status_of(error: &std::io::Error) -> NtStatus {
    match error.kind() {
        ErrorKind::NotFound => NtStatus::NO_SUCH_FILE,
        ErrorKind::PermissionDenied => NtStatus::ACCESS_DENIED,
        ErrorKind::AlreadyExists => NtStatus::OBJECT_NAME_COLLISION,
        ErrorKind::NotADirectory => NtStatus::OBJECT_PATH_NOT_FOUND,
        ErrorKind::IsADirectory => NtStatus::FILE_IS_A_DIRECTORY,
        ErrorKind::DirectoryNotEmpty => NtStatus::DIRECTORY_NOT_EMPTY,
        ErrorKind::ReadOnlyFilesystem => NtStatus::MEDIA_WRITE_PROTECTED,
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => NtStatus::DISK_FULL,
        ErrorKind::InvalidFilename => NtStatus::OBJECT_NAME_INVALID,
        _ => NtStatus::UNSUCCESSFUL,
    }
}

/// What is at `path`; a link whose target is gone counts as the link itself.
fn look(path: &str) -> std::io::Result<std::fs::Metadata> {
    std::fs::metadata(path).or_else(|_| std::fs::symlink_metadata(path))
}

/// Which file or folder this is, whatever its name.
fn identity(meta: &std::fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

/// Writes out what was written to `file`.
fn flush(file: &std::fs::File) -> std::io::Result<()> {
    match file.sync_data() {
        // macOS has the disk itself write out its cache here, which a network volume refuses.
        Err(error) if cfg!(target_os = "macos") => nix::unistd::fsync(file).map_err(|_| error),
        done => done,
    }
}

/// Builds a [`NixRdpdrBackend`] for every RDPDR channel lifetime.
///
/// `drives` are announced as redirected folders; `printer` announces a virtual
/// printer named after the client, whose jobs go to the given target. Drive
/// device IDs must be unique and nonzero, and the printer takes the highest ID
/// no drive uses; [`RdpdrBackendFactory::build_rdpdr_backend`] reports a
/// configuration that breaks this with a [`NixRdpdrBackendFactoryError`].
#[derive(Debug, Clone)]
pub struct NixRdpdrBackendFactory {
    file_base: String,
    drives: Vec<(u32, String)>,
    printer: Option<(String, PrintTarget)>,
}

impl NixRdpdrBackendFactory {
    pub fn new(file_base: String) -> Self {
        Self {
            file_base,
            drives: Vec::new(),
            printer: None,
        }
    }

    #[must_use]
    pub fn with_drive(mut self, device_id: u32, name: String) -> Self {
        self.drives.push((device_id, name));
        self
    }

    #[must_use]
    pub fn with_printer(mut self, name: String, target: PrintTarget) -> Self {
        self.printer = Some((name, target));
        self
    }
}

/// The device ID the virtual printer takes unless a drive uses it.
const DEFAULT_PRINTER_DEVICE_ID: u32 = u32::MAX - 1;

impl RdpdrBackendFactory for NixRdpdrBackendFactory {
    fn build_rdpdr_backend(&self) -> RdpdrBackendFactoryResult<RdpdrBackendProduct> {
        let mut device_ids = HashSet::with_capacity(self.drives.len());
        for (device_id, name) in &self.drives {
            if *device_id == 0 {
                return Err(Box::new(NixRdpdrBackendFactoryError::ReservedDeviceId));
            }
            if !is_valid_device_name(name) {
                return Err(Box::new(NixRdpdrBackendFactoryError::InvalidDriveName(*device_id)));
            }
            if !device_ids.insert(*device_id) {
                return Err(Box::new(NixRdpdrBackendFactoryError::DuplicateDeviceId(*device_id)));
            }
        }

        let mut backend = NixRdpdrBackend::new(self.file_base.clone());
        let mut printer = None;
        if let Some((name, target)) = &self.printer {
            if !is_valid_device_name(name) {
                return Err(Box::new(NixRdpdrBackendFactoryError::InvalidPrinterName));
            }
            let mut device_id = DEFAULT_PRINTER_DEVICE_ID;
            while device_ids.contains(&device_id) {
                device_id = device_id
                    .checked_sub(1)
                    .filter(|device_id| *device_id != 0)
                    .ok_or(NixRdpdrBackendFactoryError::NoPrinterDeviceId)?;
            }
            backend = backend.with_printer(device_id, target.clone());
            printer = Some(RdpdrPrinter::new(
                device_id,
                name.clone(),
                DEFAULT_PRINTER_DRIVER_NAME.to_owned(),
            ));
        }

        let drives = self
            .drives
            .iter()
            .map(|(id, name)| RdpdrDrive::new(*id, name.clone()))
            .collect();
        let mut product = RdpdrBackendProduct::new(Box::new(backend), drives);
        if let Some(printer) = printer {
            product = product.with_printer(printer);
        }
        Ok(product)
    }
}

/// Device names are announced as NUL-terminated strings, so an empty name or one with an embedded
/// NUL would reach the server empty or cut short.
fn is_valid_device_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0')
}

/// Invalid [`NixRdpdrBackendFactory`] configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NixRdpdrBackendFactoryError {
    /// A drive used device ID 0.
    ReservedDeviceId,
    /// More than one drive used the same device ID.
    DuplicateDeviceId(u32),
    /// The drives use every device ID the printer could take.
    NoPrinterDeviceId,
    /// The drive with this device ID has an empty name or one with an embedded NUL.
    InvalidDriveName(u32),
    /// The printer has an empty name or one with an embedded NUL.
    InvalidPrinterName,
}

impl core::fmt::Display for NixRdpdrBackendFactoryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ReservedDeviceId => f.write_str("RDPDR device ID 0 is reserved"),
            Self::DuplicateDeviceId(device_id) => write!(f, "duplicate RDPDR device ID {device_id}"),
            Self::NoPrinterDeviceId => f.write_str("no RDPDR device ID is available for the printer"),
            Self::InvalidDriveName(device_id) => {
                write!(
                    f,
                    "RDPDR drive {device_id} has an empty name or one with an embedded NUL"
                )
            }
            Self::InvalidPrinterName => f.write_str("the RDPDR printer has an empty name or one with an embedded NUL"),
        }
    }
}

impl core::error::Error for NixRdpdrBackendFactoryError {}

impl RdpdrBackend for NixRdpdrBackend {
    fn reset(&mut self) -> PduResult<()> {
        if let Some(printer) = self.printer.as_mut() {
            printer.spooler.reset();
        }
        Ok(())
    }
    fn handle_server_device_announce_response(&mut self, pdu: ServerDeviceAnnounceResponse) -> PduResult<()> {
        if self
            .printer
            .as_ref()
            .is_some_and(|printer| printer.device_id == pdu.device_id)
        {
            if pdu.result_code == NtStatus::SUCCESS {
                tracing::info!("The server accepted the redirected printer");
            } else {
                warn!(?pdu.result_code, "The server rejected the redirected printer");
            }
        }
        Ok(())
    }
    fn handle_printer_io_request(&mut self, req: PrinterIoRequest) -> PduResult<Vec<SvcMessage>> {
        match self.printer.as_mut() {
            Some(printer) => printer.spooler.handle(req),
            None => Ok(vec![SvcMessage::from(unsupported_response(req))]),
        }
    }
    fn reject_printer_write(&mut self, req: DeviceIoRequest) -> PduResult<Vec<SvcMessage>> {
        match self.printer.as_mut() {
            Some(printer) => printer.spooler.reject_write(req),
            None => Ok(vec![SvcMessage::from(write_response(req, 0, NtStatus::NOT_SUPPORTED))]),
        }
    }
    fn handle_scard_call(
        &mut self,
        _req: DeviceControlRequest<ScardIoCtlCode>,
        _call: ScardCall,
    ) -> PduResult<Vec<SvcMessage>> {
        Ok(Vec::new())
    }
    fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
        debug!("handle_drive_io_request:{:?}", req);
        match req {
            ServerDriveIoRequest::DeviceWriteRequest(req_inner) => write_device(self, req_inner),
            ServerDriveIoRequest::ServerCreateDriveRequest(req_inner) => create_drive(self, req_inner),
            ServerDriveIoRequest::DeviceReadRequest(req_inner) => read_device(self, req_inner),
            ServerDriveIoRequest::DeviceCloseRequest(req_inner) => close_device(self, req_inner),
            ServerDriveIoRequest::DeviceFlushBuffersRequest(req_inner) => {
                // A program that flushes what it saved took "not supported" for a failed save.
                let status = match self.file_map.get(&req_inner.device_io_request.file_id).map(flush) {
                    Some(Ok(())) => NtStatus::SUCCESS,
                    Some(Err(error)) => {
                        warn!(%error, "Flush error");
                        status_of(&error)
                    }
                    None => NtStatus::INVALID_HANDLE,
                };
                Ok(vec![SvcMessage::from(RdpdrPdu::DeviceFlushBuffersResponse(
                    DeviceFlushBuffersResponse {
                        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, status),
                    },
                ))])
            }
            ServerDriveIoRequest::ServerDriveNotifyChangeDirectoryRequest(_) => {
                // TODO
                Ok(Vec::new())
            }
            ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(req_inner) => query_directory(self, req_inner),
            ServerDriveIoRequest::ServerDriveQueryInformationRequest(req_inner) => query_information(self, req_inner),
            ServerDriveIoRequest::ServerDriveQueryVolumeInformationRequest(req_inner) => {
                query_volume_information(self, req_inner)
            }
            ServerDriveIoRequest::ServerDriveSetInformationRequest(req_inner) => set_information(self, req_inner),
            ServerDriveIoRequest::DeviceControlRequest(req_inner) => Ok(vec![SvcMessage::from(
                RdpdrPdu::DeviceControlResponse(DeviceControlResponse {
                    device_io_reply: DeviceIoResponse::new(req_inner.header, NtStatus::SUCCESS),
                    output_buffer: None,
                }),
            )]),
            ServerDriveIoRequest::ServerDriveLockControlRequest(req_inner) => {
                // Not locked here, but answered, as FreeRDP does: a program on
                // the server would otherwise wait for the answer for good.
                Ok(vec![SvcMessage::from(RdpdrPdu::ClientDriveLockControlResponse(
                    ClientDriveLockControlResponse {
                        device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                    },
                ))])
            }
            ServerDriveIoRequest::ServerDriveQuerySecurityRequest(req_inner) => Ok(vec![SvcMessage::from(
                RdpdrPdu::ClientDriveQuerySecurityResponse(ClientDriveQuerySecurityResponse {
                    device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::NOT_SUPPORTED),
                    security_descriptor: None,
                }),
            )]),
            ServerDriveIoRequest::ServerDriveSetSecurityRequest(req_inner) => {
                let response = ClientDriveSetSecurityResponse::new(&req_inner, NtStatus::NOT_SUPPORTED)
                    .map_err(|error| encode_err!(error))?;
                Ok(vec![SvcMessage::from(RdpdrPdu::ClientDriveSetSecurityResponse(
                    response,
                ))])
            }
        }
    }
}

pub(crate) fn write_device(backend: &mut NixRdpdrBackend, req_inner: DeviceWriteRequest) -> PduResult<Vec<SvcMessage>> {
    return process_dependent_file(
        backend,
        req_inner.device_io_request,
        |request| {
            let res = RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                device_io_reply: DeviceIoResponse::new(request, NtStatus::NO_SUCH_FILE),
                length: 0u32,
            });
            Ok(vec![SvcMessage::from(res)])
        },
        |file, request| match write_inner(file, req_inner.offset, &req_inner.write_data) {
            Ok(length) => {
                if length == req_inner.write_data.len() {
                    Ok(vec![SvcMessage::from(RdpdrPdu::DeviceWriteResponse(
                        DeviceWriteResponse {
                            device_io_reply: DeviceIoResponse::new(request, NtStatus::SUCCESS),
                            length: u32::try_from(req_inner.write_data.len()).unwrap(),
                        },
                    ))])
                } else {
                    warn!(
                        "Written content len:{} is not equal to {}",
                        length,
                        req_inner.write_data.len()
                    );
                    let res = RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                        device_io_reply: DeviceIoResponse::new(request, NtStatus::UNSUCCESSFUL),
                        length: 0u32,
                    });
                    Ok(vec![SvcMessage::from(res)])
                }
            }
            Err(error) => {
                warn!(%error, "Write error");
                let res = RdpdrPdu::DeviceWriteResponse(DeviceWriteResponse {
                    device_io_reply: DeviceIoResponse::new(request, status_of(&error)),
                    length: 0u32,
                });
                Ok(vec![SvcMessage::from(res)])
            }
        },
    );
    fn write_inner(file: &mut std::fs::File, offset: u64, write_data: &[u8]) -> std::io::Result<usize> {
        // All ones is the end of the file, wherever that is by now (MS-RDPEFS 2.2.1.4.4).
        let sf = if offset == u64::MAX { SeekFrom::End(0) } else { SeekFrom::Start(offset) };
        file.seek(sf)?;
        file.write_all(write_data)?;
        file.flush()?;
        Ok(write_data.len())
    }
}

pub(crate) fn read_device(backend: &mut NixRdpdrBackend, req_inner: DeviceReadRequest) -> PduResult<Vec<SvcMessage>> {
    return process_dependent_file(
        backend,
        req_inner.device_io_request,
        |request| {
            let res = RdpdrPdu::DeviceReadResponse(DeviceReadResponse {
                device_io_reply: DeviceIoResponse::new(request, NtStatus::NO_SUCH_FILE),
                read_data: Vec::new(),
            });
            Ok(vec![SvcMessage::from(res)])
        },
        |file, request| match read_inner(file, req_inner.offset, usize::try_from(req_inner.length).unwrap()) {
            Ok(buf) => {
                let res = RdpdrPdu::DeviceReadResponse(DeviceReadResponse {
                    device_io_reply: DeviceIoResponse::new(request, NtStatus::SUCCESS),
                    read_data: buf,
                });
                Ok(vec![SvcMessage::from(res)])
            }
            Err(error) => {
                warn!(?error, "Read error");
                let res = RdpdrPdu::DeviceReadResponse(DeviceReadResponse {
                    device_io_reply: DeviceIoResponse::new(request, NtStatus::UNSUCCESSFUL),
                    read_data: Vec::new(),
                });
                Ok(vec![SvcMessage::from(res)])
            }
        },
    );
    fn read_inner(file: &mut std::fs::File, offset: u64, length: usize) -> std::io::Result<Vec<u8>> {
        let sf = SeekFrom::Start(offset);
        file.seek(sf)?;
        let mut buf = vec![0; length];

        let length = file.read(&mut buf)?;
        buf.resize(length, 0u8);
        Ok(buf)
    }
}

pub(crate) fn close_device(backend: &mut NixRdpdrBackend, req_inner: DeviceCloseRequest) -> PduResult<Vec<SvcMessage>> {
    let file_id = req_inner.device_io_request.file_id;
    let file = backend.file_map.remove(&file_id);
    backend.file_dir_map.remove(&file_id);
    let path = backend.file_path_map.remove(&file_id);
    let mut status = NtStatus::SUCCESS;
    if backend.delete_on_close.remove(&file_id) {
        let path = path.filter(|path| still_there(file.as_ref(), path));
        // Closed before it is deleted: a network volume keeps a file that is still open, under another name.
        drop(file);
        let gone = path.map_or(Ok(()), |path| delete(&path, &backend.file_base));
        // Gone already is what was asked for. Anything else is told here, as FreeRDP does: this is the
        // only answer in which the server hears of it.
        if let Some(error) = gone.err().filter(|error| error.kind() != ErrorKind::NotFound) {
            warn!(%error, "Remove file error on close");
            status = status_of(&error);
        }
    }
    let res = RdpdrPdu::DeviceCloseResponse(DeviceCloseResponse {
        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, status),
    });
    Ok(vec![SvcMessage::from(res)])
}

pub(crate) fn query_information(
    backend: &mut NixRdpdrBackend,
    req_inner: ServerDriveQueryInformationRequest,
) -> PduResult<Vec<SvcMessage>> {
    match backend.file_map.get(&req_inner.device_io_request.file_id) {
        Some(file) => match file.metadata() {
            Ok(meta) => {
                let path = backend
                    .file_path_map
                    .get(&req_inner.device_io_request.file_id)
                    .cloned()
                    .unwrap_or_default();
                let name_index = match path.rfind('/') {
                    // in fact, index only needs to be different for existing requests
                    #[expect(clippy::arithmetic_side_effects)]
                    Some(index) => index + 1,
                    None => 0,
                };
                let name = &path[name_index..];
                let file_attribute = get_file_attributes(&meta, name);
                if FileInformationClassLevel::FILE_BASIC_INFORMATION == req_inner.file_info_class_lvl {
                    let basic_info = FileBasicInformation {
                        creation_time: transform_to_filetime(meta.ctime()),
                        last_access_time: transform_to_filetime(meta.atime()),
                        last_write_time: transform_to_filetime(meta.mtime()),
                        change_time: transform_to_filetime(meta.ctime()),
                        file_attributes: file_attribute,
                    };
                    let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                        buffer: Some(FileInformationClass::Basic(basic_info)),
                    });
                    Ok(vec![SvcMessage::from(res)])
                } else if FileInformationClassLevel::FILE_STANDARD_INFORMATION == req_inner.file_info_class_lvl {
                    let dir = if meta.is_dir() { Boolean::True } else { Boolean::False };
                    let standard_info = FileStandardInformation {
                        allocation_size: i64::try_from(meta.size()).unwrap(),
                        end_of_file: i64::try_from(meta.size()).unwrap(),
                        number_of_links: u32::try_from(meta.nlink()).unwrap(),
                        delete_pending: Boolean::False,
                        directory: dir,
                    };
                    let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                        buffer: Some(FileInformationClass::Standard(standard_info)),
                    });
                    Ok(vec![SvcMessage::from(res)])
                } else if FileInformationClassLevel::FILE_ATTRIBUTE_TAG_INFORMATION == req_inner.file_info_class_lvl {
                    let info = FileAttributeTagInformation {
                        file_attributes: file_attribute,
                        reparse_tag: 0,
                    };
                    let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                        buffer: Some(FileInformationClass::AttributeTag(info)),
                    });
                    Ok(vec![SvcMessage::from(res)])
                } else {
                    warn!("unsupported file class");
                    let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                        device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::UNSUCCESSFUL),
                        buffer: None,
                    });
                    Ok(vec![SvcMessage::from(res)])
                }
            }
            Err(error) => {
                warn!(?error, "Get file metadata error");
                let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                    device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::UNSUCCESSFUL),
                    buffer: None,
                });
                Ok(vec![SvcMessage::from(res)])
            }
        },
        None => {
            warn!("no such file");
            let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::NO_SUCH_FILE),
                buffer: None,
            });
            Ok(vec![SvcMessage::from(res)])
        }
    }
}

pub(crate) fn query_volume_information(
    backend: &mut NixRdpdrBackend,
    req_inner: ServerDriveQueryVolumeInformationRequest,
) -> PduResult<Vec<SvcMessage>> {
    match backend.file_map.get(&req_inner.device_io_request.file_id) {
        Some(file) => {
            if let Ok(statvfs) = nix::sys::statvfs::fstatvfs(file.as_fd()) {
                if FileSystemInformationClassLevel::FILE_FS_FULL_SIZE_INFORMATION == req_inner.fs_info_class_lvl {
                    #[cfg_attr(target_os = "macos", expect(clippy::unnecessary_fallible_conversions))]
                    let info = FileFsFullSizeInformation {
                        total_alloc_units: i64::try_from(statvfs.blocks()).unwrap(),
                        caller_available_alloc_units: i64::try_from(statvfs.blocks_available()).unwrap(),
                        actual_available_alloc_units: i64::try_from(statvfs.blocks_available()).unwrap(),
                        sectors_per_alloc_unit: u32::try_from(statvfs.fragment_size()).unwrap(),
                        bytes_per_sector: 1,
                    };

                    Ok(vec![SvcMessage::from(
                        RdpdrPdu::ClientDriveQueryVolumeInformationResponse(
                            ClientDriveQueryVolumeInformationResponse {
                                device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                                buffer: Some(FileSystemInformationClass::FileFsFullSizeInformation(info)),
                            },
                        ),
                    )])
                } else if FileSystemInformationClassLevel::FILE_FS_ATTRIBUTE_INFORMATION == req_inner.fs_info_class_lvl
                {
                    Ok(vec![SvcMessage::from(
                        RdpdrPdu::ClientDriveQueryVolumeInformationResponse(
                            ClientDriveQueryVolumeInformationResponse {
                                device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                                buffer: Some(FileSystemInformationClass::FileFsAttributeInformation(
                                    FileFsAttributeInformation {
                                        file_system_attributes: FileSystemAttributes::FILE_CASE_SENSITIVE_SEARCH
                                            | FileSystemAttributes::FILE_CASE_PRESERVED_NAMES
                                            | FileSystemAttributes::FILE_UNICODE_ON_DISK,
                                        max_component_name_len: 260,
                                        file_system_name: "FAT32".to_owned(),
                                    },
                                )),
                            },
                        ),
                    )])
                } else if FileSystemInformationClassLevel::FILE_FS_VOLUME_INFORMATION == req_inner.fs_info_class_lvl {
                    Ok(vec![SvcMessage::from(
                        RdpdrPdu::ClientDriveQueryVolumeInformationResponse(
                            ClientDriveQueryVolumeInformationResponse {
                                device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                                buffer: Some(FileSystemInformationClass::FileFsVolumeInformation(
                                    FileFsVolumeInformation {
                                        volume_creation_time: transform_to_filetime(file.metadata().unwrap().ctime()),
                                        // blocks_available() may have different integer type on different platforms.
                                        // so we need to cast it to u32 uniformly. so if it is u32, it will emit 'useless conversion'
                                        // warning, i choose to mute it.
                                        #[expect(
                                            clippy::allow_attributes,
                                            reason = "we have to use allow as the useless_conversion isn't triggered on some platforms"
                                        )]
                                        #[allow(clippy::useless_conversion)]
                                        // Over 32 bits on a large free volume; only a serial number here.
                                        volume_serial_number: u32::try_from(statvfs.blocks_available()).unwrap_or(u32::MAX),
                                        supports_objects: Boolean::False,
                                        volume_label: "IRON_RDP".to_owned(),
                                    },
                                )),
                            },
                        ),
                    )])
                } else if FileSystemInformationClassLevel::FILE_FS_SIZE_INFORMATION == req_inner.fs_info_class_lvl {
                    Ok(vec![SvcMessage::from(
                        RdpdrPdu::ClientDriveQueryVolumeInformationResponse(
                            ClientDriveQueryVolumeInformationResponse {
                                device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::SUCCESS),
                                #[cfg_attr(target_os = "macos", expect(clippy::unnecessary_fallible_conversions))]
                                buffer: Some(FileSystemInformationClass::FileFsSizeInformation(
                                    FileFsSizeInformation {
                                        total_alloc_units: i64::try_from(statvfs.blocks()).unwrap(),
                                        available_alloc_units: i64::try_from(statvfs.blocks_free()).unwrap(),
                                        sectors_per_alloc_unit: u32::try_from(statvfs.fragment_size()).unwrap(),
                                        bytes_per_sector: 1,
                                    },
                                )),
                            },
                        ),
                    )])
                } else {
                    warn!("unsupported volume class");
                    Ok(vec![SvcMessage::from(
                        RdpdrPdu::ClientDriveQueryVolumeInformationResponse(
                            ClientDriveQueryVolumeInformationResponse {
                                device_io_reply: DeviceIoResponse::new(
                                    req_inner.device_io_request,
                                    NtStatus::UNSUCCESSFUL,
                                ),
                                buffer: None,
                            },
                        ),
                    )])
                }
            } else {
                warn!("no such file");
                let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                    device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::NO_SUCH_FILE),
                    buffer: None,
                });
                Ok(vec![SvcMessage::from(res)])
            }
        }
        None => {
            warn!("no such file");
            let res = RdpdrPdu::ClientDriveQueryInformationResponse(ClientDriveQueryInformationResponse {
                device_io_response: DeviceIoResponse::new(req_inner.device_io_request, NtStatus::NO_SUCH_FILE),
                buffer: None,
            });
            Ok(vec![SvcMessage::from(res)])
        }
    }
}

/// Whether `a` and `b` name the same file (a link as itself).
fn same_file(a: &str, b: &str) -> bool {
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => identity(&x) == identity(&y),
        _ => false,
    }
}

/// Whether `path`, which the handle on `file` was opened by (or renamed to), still leads to that file.
/// What was on the way there may be gone, with something else under its name: another file, which a rename
/// or a delete through the handle isn't meant for, or a folder with a link in it, which can lead out of the
/// shared folder.
fn still_there(file: Option<&std::fs::File>, path: &str) -> bool {
    match (file.map(std::fs::File::metadata), std::fs::symlink_metadata(path)) {
        (Some(Ok(open)), Ok(there)) => identity(&open) == identity(&there),
        _ => false,
    }
}

/// Whether `to` names a file other than `from`. The same file isn't: a rename
/// that only changes the case on a case-insensitive disk (macOS).
fn taken_by_another(from: &str, to: &str) -> bool {
    std::fs::symlink_metadata(to).is_ok() && !same_file(from, to)
}

/// Deletes a file, or a folder once it is empty: remove_file can't delete one. The shared folder itself
/// stays, as on Windows.
fn delete(path: &str, shared: &str) -> std::io::Result<()> {
    if same_file(path, shared) {
        Err(std::io::Error::from(ErrorKind::PermissionDenied))
    } else if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

pub(crate) fn set_information(
    backend: &mut NixRdpdrBackend,
    req_inner: ServerDriveSetInformationRequest,
) -> PduResult<Vec<SvcMessage>> {
    match backend.file_path_map.get(&req_inner.device_io_request.file_id).cloned() {
        Some(file) => {
            match &req_inner.set_buffer {
                FileInformationClass::Rename(info) => {
                    if !still_there(backend.file_map.get(&req_inner.device_io_request.file_id), &file) {
                        warn!("What was to be renamed isn't there any more");
                        let res = RdpdrPdu::ClientDriveSetInformationResponse(
                            ClientDriveSetInformationResponse::new(&req_inner, NtStatus::NO_SUCH_FILE)
                                .map_err(|e| encode_err!(e))?,
                        );
                        return Ok(vec![SvcMessage::from(res)]);
                    }
                    let mut to = backend.file_base.clone();
                    to.push_str(&info.file_name.replace('\\', "/"));
                    // Without "replace if exists" a name in use is refused, as
                    // on Windows: rename() would replace that file silently.
                    if matches!(info.replace_if_exists, Boolean::False) && taken_by_another(&file, &to) {
                        let res = RdpdrPdu::ClientDriveSetInformationResponse(
                            ClientDriveSetInformationResponse::new(&req_inner, NtStatus::OBJECT_NAME_COLLISION)
                                .map_err(|e| encode_err!(e))?,
                        );
                        return Ok(vec![SvcMessage::from(res)]);
                    }
                    if let Err(error) = std::fs::rename(&file, &to) {
                        warn!(?error, "Rename file error");
                        let res = RdpdrPdu::ClientDriveSetInformationResponse(
                            ClientDriveSetInformationResponse::new(&req_inner, status_of(&error))
                                .map_err(|e| encode_err!(e))?,
                        );
                        return Ok(vec![SvcMessage::from(res)]);
                    }
                    backend.moved(&file, &to);
                }
                FileInformationClass::Allocation(_) => {
                    //nothing to do
                }
                // DeletePending off asks for no delete.
                FileInformationClass::Disposition(info) if info.delete_pending != 0 => {
                    let there = still_there(backend.file_map.get(&req_inner.device_io_request.file_id), &file);
                    let gone = if there {
                        delete(&file, &backend.file_base)
                    } else {
                        Err(std::io::Error::from(ErrorKind::NotFound))
                    };
                    if let Err(error) = gone {
                        warn!(?error, "Remove file error");
                        let res = RdpdrPdu::ClientDriveSetInformationResponse(
                            ClientDriveSetInformationResponse::new(&req_inner, status_of(&error))
                                .map_err(|e| encode_err!(e))?,
                        );
                        return Ok(vec![SvcMessage::from(res)]);
                    }
                }
                FileInformationClass::Disposition(_) => {}
                FileInformationClass::EndOfFile(info) => {
                    if let Some(file) = backend.file_map.get(&req_inner.device_io_request.file_id) {
                        // SAFETY: the file must has been opened with write access in the last steps, since rdp prepares to set information. In addition it is a regular file.
                        let set_end_res = unsafe { nix::libc::ftruncate(file.as_raw_fd(), info.end_of_file) };
                        if set_end_res < 0 {
                            let error = std::io::Error::last_os_error();
                            warn!(%error, "Failed to set end of file");
                            let res = RdpdrPdu::ClientDriveSetInformationResponse(
                                ClientDriveSetInformationResponse::new(&req_inner, status_of(&error))
                                    .map_err(|e| encode_err!(e))?,
                            );
                            return Ok(vec![SvcMessage::from(res)]);
                        }
                    } else {
                        warn!("no such file");
                        let res = RdpdrPdu::ClientDriveSetInformationResponse(
                            ClientDriveSetInformationResponse::new(&req_inner, NtStatus::NO_SUCH_FILE)
                                .map_err(|e| encode_err!(e))?,
                        );
                        return Ok(vec![SvcMessage::from(res)]);
                    }
                }
                _ => {
                    // TODO
                }
            }
        }
        None => {
            warn!("no such file");
            let res = RdpdrPdu::ClientDriveSetInformationResponse(
                ClientDriveSetInformationResponse::new(&req_inner, NtStatus::NO_SUCH_FILE)
                    .map_err(|e| encode_err!(e))?,
            );
            return Ok(vec![SvcMessage::from(res)]);
        }
    }
    Ok(vec![SvcMessage::from(RdpdrPdu::ClientDriveSetInformationResponse(
        ClientDriveSetInformationResponse::new(&req_inner, NtStatus::SUCCESS).map_err(|e| encode_err!(e))?,
    ))])
}

// in fact, it is time in secs which is very small
#[expect(clippy::arithmetic_side_effects)]
pub(crate) fn transform_to_filetime(time_in_secs: i64) -> i64 {
    let mut time = time_in_secs * 10000000;
    time += 116444736000000000;
    time
}

pub(crate) fn get_file_attributes(meta: &std::fs::Metadata, file_name: &str) -> FileAttributes {
    let mut file_attribute = FileAttributes::empty();
    if meta.is_dir() {
        file_attribute |= FileAttributes::FILE_ATTRIBUTE_DIRECTORY;
    }
    if file_attribute.is_empty() {
        file_attribute |= FileAttributes::FILE_ATTRIBUTE_ARCHIVE;
    }

    if file_name.len() > 1 && file_name.starts_with('.') && file_name.as_bytes()[1] != b'.' {
        file_attribute |= FileAttributes::FILE_ATTRIBUTE_HIDDEN;
    }
    if meta.permissions().readonly() {
        file_attribute |= FileAttributes::FILE_ATTRIBUTE_READONLY;
    }
    file_attribute
}

/// The characters of a pattern. The last three are what Windows puts in the place of the first two before it
/// asks, so that they match as they did in DOS: `dir *.txt` asks for `<.txt`.
fn has_wildcards(name: &str) -> bool {
    name.contains(['*', '?', '<', '>', '"'])
}

/// Whether `name` fits `pattern`, in capitals or not, as Windows matches file names (FsRtlIsNameInExpression):
/// `*` is any run of characters, `?` any one, `<` any run up to the last dot, `>` one character, or none at a
/// dot or the end, and `"` a dot, or nothing at the end.
///
/// The time it takes grows with the length of one times the other, whatever the pattern: the server writes it.
fn name_fits(pattern: &str, name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let last_dot = name.iter().rposition(|c| *c == '.');
    let same = |a: char, b: char| a == b || a.to_uppercase().eq(b.to_uppercase());
    // From the pattern's end to its start: whether what is left of the pattern fits the name from each place
    // in it (the last place is its end).
    let mut fits = vec![false; name.len()];
    fits.push(true);
    for wanted in pattern.chars().rev() {
        let rest = fits.clone();
        for at in (0..rest.len()).rev() {
            let here = name.get(at).copied();
            // Whether the rest fits after this character, and whether this part of the pattern does.
            let after = |fits: &[bool]| at.checked_add(1).and_then(|next| fits.get(next)).copied().unwrap_or(false);
            let fit = match (wanted, here) {
                ('*', _) => rest[at] || after(&fits),
                ('<', Some(_)) if last_dot != Some(at) => rest[at] || after(&fits),
                ('<', _) => rest[at],
                ('>', None | Some('.')) => rest[at],
                ('"', None) => rest[at],
                ('>' | '?', Some(_)) => after(&rest),
                ('"', Some(c)) => c == '.' && after(&rest),
                (_, None) => false,
                (wanted, Some(c)) => same(wanted, c) && after(&rest),
            };
            fits[at] = fit;
        }
    }
    fits[0]
}

/// A folder being listed through a handle.
#[derive(Debug)]
struct Listing {
    /// The folder, with a `/` at the end.
    folder: String,
    /// Which folder it is: its name can come to be another's (see `still_there`).
    is: (u64, u64),
    /// Which names were asked for.
    pattern: String,
    /// `.` and `..` until they are given, first: a folder has them on Windows, the root of a drive doesn't.
    /// Programs that empty a folder take one with nothing in it at all for one that isn't there.
    dots: Vec<&'static str>,
    entries: OwningIter,
}

impl Listing {
    /// The next name that fits, and what is there. One that is gone by now (a program's temporary file) is
    /// passed over, and so is one that isn't UTF-8: the server would be told another name, which opens
    /// nothing. The listing used to end at either, without the rest of the folder.
    fn next_fitting(&mut self) -> Option<(String, std::fs::Metadata)> {
        if !std::fs::metadata(&self.folder).is_ok_and(|meta| identity(&meta) == self.is) {
            return None;
        }
        loop {
            let name = match self.dots.pop() {
                Some(dots) => dots.to_owned(),
                None => match self.entries.next()? {
                    Ok(entry) => match entry.file_name().to_str() {
                        Ok("." | "..") => continue,
                        Ok(name) => name.to_owned(),
                        Err(_) => {
                            debug!("A name that isn't UTF-8 is left out of the listing");
                            continue;
                        }
                    },
                    Err(error) => {
                        warn!(%error, "Read folder error");
                        return None;
                    }
                },
            };
            if name_fits(&self.pattern, &name) {
                if let Ok(meta) = look(&format!("{}{name}", self.folder)) {
                    return Some((name, meta));
                }
            }
        }
    }
}

/// The first answer to a listing: `path` ends in a pattern for the names in the folder before it, or in the
/// one name that is asked about. What else fits the pattern waits in the handle.
fn first_of_listing(
    backend: &mut NixRdpdrBackend,
    file_id: u32,
    path: &str,
) -> Result<Option<(String, std::fs::Metadata)>, NtStatus> {
    // Whatever the handle listed before is over.
    backend.file_dir_map.remove(&file_id);
    let path = path.replace('\\', "/");
    let (folder, pattern) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
    if pattern.chars().count() > MAX_PATTERN {
        return Err(NtStatus::OBJECT_NAME_INVALID);
    }
    if !has_wildcards(pattern) {
        let found = look(&format!("{}{path}", backend.file_base));
        return Ok(found.ok().map(|meta| (pattern.to_owned(), meta)));
    }
    if backend.at_handle_limit() {
        warn!("Too many files open for the server");
        return Ok(None);
    }
    let dots = if folder.is_empty() { Vec::new() } else { vec!["..", "."] };
    let folder = format!("{}{folder}/", backend.file_base);
    // Closed in the programs this app starts, as std opens files; a FIFO is no folder, and isn't waited for.
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let Ok(dir) = Dir::open(folder.as_str(), flags, nix::sys::stat::Mode::empty()) else {
        return Ok(None);
    };
    let Ok(meta) = std::fs::metadata(&folder) else {
        return Ok(None);
    };
    let mut listing = Listing {
        folder,
        is: identity(&meta),
        pattern: pattern.to_owned(),
        dots,
        entries: dir.into_iter(),
    };
    let first = listing.next_fitting();
    backend.file_dir_map.insert(file_id, listing);
    Ok(first)
}

/// The longest pattern a listing takes, as on Windows.
const MAX_PATTERN: usize = 255;

/// A name in a listing, in the form the server asked for; None when that isn't one of the four a client has
/// to know (MS-RDPEFS 2.2.3.3.10).
fn listed(class: &FileInformationClassLevel, name: String, meta: &std::fs::Metadata) -> Option<FileInformationClass> {
    let attributes = get_file_attributes(meta, &name);
    let created = transform_to_filetime(meta.ctime());
    let accessed = transform_to_filetime(meta.atime());
    let written = transform_to_filetime(meta.mtime());
    let changed = transform_to_filetime(meta.ctime());
    let size = i64::try_from(meta.size()).unwrap_or(i64::MAX);
    match *class {
        FileInformationClassLevel::FILE_BOTH_DIRECTORY_INFORMATION => Some(FileInformationClass::BothDirectory(
            FileBothDirectoryInformation::new(created, accessed, written, changed, size, attributes, name),
        )),
        FileInformationClassLevel::FILE_FULL_DIRECTORY_INFORMATION => Some(FileInformationClass::FullDirectory(
            FileFullDirectoryInformation::new(created, accessed, written, changed, size, attributes, name),
        )),
        FileInformationClassLevel::FILE_DIRECTORY_INFORMATION => Some(FileInformationClass::Directory(
            FileDirectoryInformation::new(created, accessed, written, changed, size, attributes, name),
        )),
        FileInformationClassLevel::FILE_NAMES_INFORMATION => {
            Some(FileInformationClass::Names(FileNamesInformation::new(name)))
        }
        _ => None,
    }
}

pub(crate) fn query_directory(
    backend: &mut NixRdpdrBackend,
    req_inner: ServerDriveQueryDirectoryRequest,
) -> PduResult<Vec<SvcMessage>> {
    let file_id = req_inner.device_io_request.file_id;
    let initial_query = req_inner.initial_query > 0;
    let found = if !backend.file_path_map.contains_key(&file_id) {
        warn!("no file to query directory");
        Err(NtStatus::NO_SUCH_FILE)
    } else if initial_query {
        first_of_listing(backend, file_id, &req_inner.path)
    } else {
        Ok(backend.file_dir_map.get_mut(&file_id).and_then(Listing::next_fitting))
    };
    let (status, buffer) = match found {
        Ok(Some((name, meta))) => match listed(&req_inner.file_info_class_lvl, name, &meta) {
            Some(info) => (NtStatus::SUCCESS, Some(info)),
            None => {
                warn!("unsupported file class for query directory");
                (NtStatus::NOT_SUPPORTED, None)
            }
        },
        Ok(None) if initial_query => (NtStatus::NO_SUCH_FILE, None),
        Ok(None) => (NtStatus::NO_MORE_FILES, None),
        Err(status) => (status, None),
    };
    Ok(vec![SvcMessage::from(RdpdrPdu::ClientDriveQueryDirectoryResponse(
        ClientDriveQueryDirectoryResponse {
            device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, status),
            buffer,
        },
    ))])
}

fn make_create_drive_resp(
    device_io_request: DeviceIoRequest,
    create_disposition: CreateDisposition,
    file_id: u32,
) -> PduResult<Vec<SvcMessage>> {
    let io_response = DeviceIoResponse::new(device_io_request, NtStatus::SUCCESS);
    let information = if create_disposition == CreateDisposition::FILE_OPEN_IF {
        Information::FILE_OPENED
    } else if create_disposition == CreateDisposition::FILE_OVERWRITE_IF {
        Information::FILE_OVERWRITTEN
    } else {
        Information::FILE_SUPERSEDED
    };
    let res = RdpdrPdu::DeviceCreateResponse(DeviceCreateResponse {
        device_io_reply: io_response,
        file_id,
        information,
    });
    Ok(vec![SvcMessage::from(res)])
}

/// Asks for writing in a file (or for adding to a folder).
fn wants_to_write(access: &DesiredAccess) -> bool {
    access.intersects(
        DesiredAccess::FILE_WRITE_DATA_OR_FILE_ADD_FILE
            | DesiredAccess::FILE_APPEND_DATA_OR_FILE_ADD_SUBDIRECTORY
            | DesiredAccess::GENERIC_WRITE
            | DesiredAccess::GENERIC_ALL,
    )
}

/// Opens a file as the server asked: for writing too only when it said so, so that one this user may only
/// read still opens to be read.
fn open_file(path: &str, req: &DeviceCreateRequest) -> std::io::Result<std::fs::File> {
    let mut making = std::fs::OpenOptions::new();
    making.read(true).write(true);
    match req.create_disposition {
        CreateDisposition::FILE_CREATE => making.create_new(true).open(path),
        CreateDisposition::FILE_OVERWRITE => making.truncate(true).open(path),
        // What was in a superseded file goes too: the new one takes its place.
        CreateDisposition::FILE_OVERWRITE_IF | CreateDisposition::FILE_SUPERSEDE => {
            making.truncate(true).create(true).open(path)
        }
        CreateDisposition::FILE_OPEN | CreateDisposition::FILE_OPEN_IF => {
            let existing = |write: bool| std::fs::OpenOptions::new().read(true).write(write).open(path);
            let opened = if wants_to_write(&req.desired_access) {
                existing(true)
            } else if req.desired_access.contains(DesiredAccess::MAXIMUM_ALLOWED) {
                existing(true).or_else(|_| existing(false))
            } else {
                existing(false)
            };
            match opened {
                Err(error)
                    if error.kind() == ErrorKind::NotFound
                        && req.create_disposition == CreateDisposition::FILE_OPEN_IF =>
                {
                    making.create_new(true).open(path)
                }
                opened => opened,
            }
        }
        _ => Err(std::io::Error::from(ErrorKind::InvalidInput)),
    }
}

/// Opens what the server names, or makes it: a file, or a folder to list and to look at.
fn open_or_make(path: &str, shared: &str, req: &DeviceCreateRequest) -> Result<std::fs::File, NtStatus> {
    let disposition = req.create_disposition;
    let folder_only = req.create_options.contains(CreateOptions::FILE_DIRECTORY_FILE);
    if req.create_options.contains(CreateOptions::FILE_DELETE_ON_CLOSE) && same_file(path, shared) {
        return Err(NtStatus::ACCESS_DENIED);
    }
    let opened = match std::fs::metadata(path) {
        Ok(_) if disposition == CreateDisposition::FILE_CREATE => return Err(NtStatus::OBJECT_NAME_COLLISION),
        Ok(meta) if meta.is_dir() => {
            let opens = disposition == CreateDisposition::FILE_OPEN || disposition == CreateDisposition::FILE_OPEN_IF;
            if !opens || req.create_options.contains(CreateOptions::FILE_NON_DIRECTORY_FILE) {
                return Err(NtStatus::FILE_IS_A_DIRECTORY);
            }
            // To read, whatever was asked: what goes into a folder is made by requests of its own.
            std::fs::File::open(path)
        }
        Ok(_) if folder_only => return Err(NtStatus::NOT_A_DIRECTORY),
        Err(_) if folder_only => {
            if disposition != CreateDisposition::FILE_CREATE && disposition != CreateDisposition::FILE_OPEN_IF {
                Err(std::io::Error::from(ErrorKind::NotFound))
            } else {
                std::fs::create_dir_all(path).and_then(|()| std::fs::File::open(path))
            }
        }
        _ => open_file(path, req),
    };
    opened.map_err(|error| {
        debug!(?error, "Open file error for path:{}", path);
        let parent_there = || std::path::Path::new(path).parent().is_some_and(std::path::Path::is_dir);
        // Programs make the folder first when it is the folder that is missing.
        if error.kind() == ErrorKind::NotFound && !parent_there() {
            NtStatus::OBJECT_PATH_NOT_FOUND
        } else {
            status_of(&error)
        }
    })
}

// in fact, index only needs to be different, so it is ok
#[expect(clippy::arithmetic_side_effects)]
pub(crate) fn create_drive(
    backend: &mut NixRdpdrBackend,
    req_inner: DeviceCreateRequest,
) -> PduResult<Vec<SvcMessage>> {
    let file_id = backend.file_id;
    backend.file_id += 1;
    let path = format!("{}{}", backend.file_base, req_inner.path.replace('\\', "/"));
    let opened = if backend.at_handle_limit() {
        warn!("Too many files open for the server");
        Err(NtStatus::UNSUCCESSFUL)
    } else {
        open_or_make(&path, &backend.file_base, &req_inner)
    };
    match opened {
        Ok(file) => {
            debug!("create drive file_id:{},path:{}", file_id, path);
            backend.file_map.insert(file_id, file);
            backend.file_path_map.insert(file_id, path);
            if req_inner.create_options.contains(CreateOptions::FILE_DELETE_ON_CLOSE) {
                backend.delete_on_close.insert(file_id);
            }
            make_create_drive_resp(req_inner.device_io_request, req_inner.create_disposition, file_id)
        }
        Err(status) => {
            let res = RdpdrPdu::DeviceCreateResponse(DeviceCreateResponse {
                device_io_reply: DeviceIoResponse::new(req_inner.device_io_request, status),
                file_id,
                information: Information::empty(),
            });
            Ok(vec![SvcMessage::from(res)])
        }
    }
}

pub(crate) fn process_dependent_file(
    backend: &mut NixRdpdrBackend,
    request: DeviceIoRequest,
    error_fx: impl Fn(DeviceIoRequest) -> PduResult<Vec<SvcMessage>>,
    fx: impl Fn(&mut std::fs::File, DeviceIoRequest) -> PduResult<Vec<SvcMessage>>,
) -> PduResult<Vec<SvcMessage>> {
    match backend.file_map.get_mut(&request.file_id) {
        None => error_fx(request),
        Some(file) => fx(file, request),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_error(factory: &NixRdpdrBackendFactory) -> NixRdpdrBackendFactoryError {
        let Err(error) = factory.build_rdpdr_backend() else {
            panic!("the factory accepted an invalid configuration");
        };
        *error
            .downcast_ref::<NixRdpdrBackendFactoryError>()
            .expect("a factory configuration error")
    }

    #[test]
    fn the_factory_rejects_reserved_and_duplicate_drive_ids() {
        let factory = NixRdpdrBackendFactory::new("/tmp".to_owned());
        assert_eq!(
            build_error(&factory.clone().with_drive(0, "zero".to_owned())),
            NixRdpdrBackendFactoryError::ReservedDeviceId
        );
        assert_eq!(
            build_error(&factory.with_drive(1, "a".to_owned()).with_drive(1, "b".to_owned())),
            NixRdpdrBackendFactoryError::DuplicateDeviceId(1)
        );
    }

    #[test]
    fn the_factory_rejects_empty_and_nul_names() {
        let factory = NixRdpdrBackendFactory::new("/tmp".to_owned());
        assert_eq!(
            build_error(&factory.clone().with_drive(1, String::new())),
            NixRdpdrBackendFactoryError::InvalidDriveName(1)
        );
        assert_eq!(
            build_error(&factory.clone().with_drive(2, "home\0x".to_owned())),
            NixRdpdrBackendFactoryError::InvalidDriveName(2)
        );
        assert_eq!(
            build_error(&factory.with_printer(String::new(), PrintTarget::DefaultPrinter)),
            NixRdpdrBackendFactoryError::InvalidPrinterName
        );
    }

    #[test]
    fn names_fit_patterns_as_on_windows() {
        for (pattern, name) in [
            ("*", "anything at all"),
            ("*", ".hidden"),
            ("a*.txt", "A long name.TXT"),
            ("*a*b*", "xxaxxbxx"),
            ("?.md", "a.md"),
            ("ÄRGER*", "ärger.doc"),
            // What Windows sends for `*.txt`, `a?c.log`, `name.*` and `*.`.
            ("<.txt", "a.b.txt"),
            ("a>c.log", "abc.log"),
            ("name\"*", "name"),
            ("name\"*", "name.tar.gz"),
            ("<", "no dot in it"),
            // `>` is nothing at a dot or the end: `ab??.txt` finds `ab.txt`.
            ("ab>>.txt", "ab.txt"),
            ("ab>>", "ab"),
        ] {
            assert!(name_fits(pattern, name), "{pattern:?} {name:?}");
        }
        for (pattern, name) in [
            ("", "a"),
            ("a", ""),
            ("*.txt", "a.txt.bak"),
            ("<.txt", "a.txt.bak"),
            ("?", "ab"),
            ("a?", "a"),
            ("a>c", "ac"),
            ("name\"*", "names"),
        ] {
            assert!(!name_fits(pattern, name), "{pattern:?} {name:?}");
        }
        // The longest pattern with the longest name, a hard one: still at once.
        assert!(!name_fits(&"*a".repeat(127), &"a".repeat(126)));
    }

    #[test]
    fn the_printer_takes_an_id_no_drive_uses() {
        let product = NixRdpdrBackendFactory::new("/tmp".to_owned())
            .with_drive(DEFAULT_PRINTER_DEVICE_ID, "taken".to_owned())
            .with_printer("printer".to_owned(), PrintTarget::DefaultPrinter)
            .build_rdpdr_backend()
            .expect("valid configuration");
        assert_eq!(
            product.printer().expect("printer").device_id(),
            DEFAULT_PRINTER_DEVICE_ID - 1
        );
    }
}

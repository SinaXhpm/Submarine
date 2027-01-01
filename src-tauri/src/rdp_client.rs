//! The built-in RDP client (#3, second step): an RDP session drawn in a
//! Submarine tab, on Devolutions' IronRDP, here in the backend.
//!
//! Why here and not in the webview (IronRDP also ships a WebAssembly client):
//! the login (NLA / CredSSP) and the check of the server's certificate stay
//! on this side, so the password never reaches the page. The page gets the
//! screen as the rectangles that changed (`frames`) and sends mouse and
//! keyboard back (`Cmd::Input`).
//!
//! The server's certificate is pinned the way an SSH host key is: the
//! caller is shown its SHA-256 fingerprint the first time, and warned when
//! it changes (`verify_cert`). RDP servers use self-signed certificates as a
//! rule, so no CA is asked; the TLS handshake still has to be signed with the
//! certificate's key, so a pinned certificate can't be replayed by someone
//! who doesn't hold that key.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine as _};
use ironrdp::cliprdr::backend::CliprdrBackend;
use ironrdp::cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardFormatName, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FileDescriptor, FormatDataRequest, FormatDataResponse, LockDataId,
};
use ironrdp::cliprdr::CliprdrClient;
use ironrdp::connector::connection_activation::ConnectionActivationState;
use ironrdp::connector::{self, BitmapConfig, ClientConnector, ClientConnectorState, Credentials, DesktopSize, Sequence as _};
use ironrdp::core::{decode, decode_cursor, IntoOwned as _, ReadCursor, WriteBuf};
use ironrdp::displaycontrol::client::DisplayControlClient;
use ironrdp::dvc::DrdynvcClient;
use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::graphics::pointer::DecodedPointer;
use ironrdp::input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp::pdu::bitmap::{BitmapData, BitmapUpdateData, Compression};
use ironrdp::pdu::fast_path::{FastPathHeader, FastPathUpdatePdu, Fragmentation, UpdateCode};
use ironrdp::pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp::pdu::geometry::InclusiveRectangle;
use ironrdp::pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags, SynchronizeFlags};
use ironrdp::pdu::mcs::{decode_send_data_indication, SendDataIndicationCtx};
use ironrdp::pdu::nego::SecurityProtocol;
use ironrdp::pdu::slow_path::{decode_slow_path_bitmap, read_graphics_update_type, GraphicsUpdateType};
use ironrdp::pdu::Action;
use ironrdp::pdu::rdp::capability_sets::{client_codecs_capabilities, BitmapCodecs, MajorPlatformType, RailSupportLevel};
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::pdu::rdp::headers::{decode_share_control, decode_share_data, ShareControlCtx, ShareControlPdu, ShareDataCtx, ShareDataPdu};
use ironrdp::pdu::rdp::refresh_rectangle::RefreshRectanglePdu;
use ironrdp::pdu::rdp::suppress_output::SuppressOutputPdu;
use ironrdp::pdu::rdp::vc::{ChannelControlFlags, ChannelPduHeader};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{split_tokio_framed, FramedWrite as _, TokioFramed};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_rustls::rustls;
use zeroize::Zeroizing;

use crate::rdp_files::{self, Note, Step};
use crate::rdp_share;
use crate::screen_flow::PageSize;
use crate::screen_link::{Counted, LinkStats, Meter, Probe, Traffic, LINK_EVERY, PROBE_SIDE};
use crate::vnc_client::{Copies, COPY_EVERY};

/// How often the changed parts of the screen go to the page, at most.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Each step of connecting that waits on the server (not on the user): a
/// server that takes the connection and then says nothing doesn't keep the
/// tab, its socket and its SSH route forever.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// Below this, a desktop is too small to be of use; above, too big to send.
const MIN_SIDE: u16 = 200;
const MAX_SIDE: u16 = 8192;
/// The tallest desktop: an 8K screen's height. A bitmap is at most as tall as
/// the desktop, and IronRDP makes room for it by its height times its width.
const MAX_HEIGHT: u16 = 4320;
/// More changed rectangles than this before a frame goes out: one rectangle
/// around them all is sent instead.
const MAX_RECTS: usize = 32;
/// The most pixels a desktop the server picks may have (a 4K screen fits):
/// its picture is kept here, four bytes a pixel.
const MAX_PIXELS: u32 = 3840 * 2160;

/// A desktop size the server announced, checked before its picture is made:
/// the server picks it (up to 65535 on a side), and a failed allocation would
/// end the whole app, not only this tab.
fn desktop_fits(width: u16, height: u16) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_HEIGHT || u32::from(width) * u32::from(height) > MAX_PIXELS {
        return Err(format!("The RDP server asked for a {width}×{height} desktop, which this client doesn't draw"));
    }
    Ok(())
}

/// What a fast-path update may come to, put together: the 8 MiB this client
/// tells the server it takes (IronRDP's connector, the Multifragment Update
/// capability). A server keeps to that whatever the screen: a bigger picture,
/// 4K included, goes as several updates.
const MAX_FAST_PATH_BYTES: usize = 8 * 1024 * 1024;
/// What one message on a static channel may come to, from its FLAG_FIRST on.
/// Well above a shared file's largest write (1 MiB) and the longest copy this
/// client brings over (`MAX_CLIP_BYTES`, 4 MB); a copy too long even for this
/// is passed over, not kept (`Intake::static_channel`).
const MAX_CHANNEL_BYTES: usize = 16 * 1024 * 1024;
/// What `drdynvc` may carry in a whole session. Here it has only Display
/// Control, a few hundred bytes a session. A budget and not a limit on one
/// message: IronRDP puts its messages together on its own, over any number of
/// static ones, up to a length the server declares.
const MAX_DYNAMIC_BYTES: usize = 16 * 1024 * 1024;
/// How much wider than the place it goes a bitmap may be: servers round a
/// width up to a multiple of 4.
const MAX_WIDTH_PADDING: u32 = 3;
/// What channel data is kept while the desktop restarts, a few seconds at
/// most. Files and copies are questions and answers, so a server that isn't
/// being answered soon stops with far less than this.
const MAX_REPLAY_BYTES: usize = 16 * 1024 * 1024;

/// Looks at every PDU from the server before IronRDP gets it. IronRDP puts
/// messages together from their parts with no limit of its own, and takes a
/// bitmap's width from the server, and a failed allocation would end the
/// whole app, not only this tab. Past a limit the session ends with a plain
/// message.
#[derive(Default)]
struct Intake {
    io_channel: u16,
    message_channel: Option<u16>,
    dynamic_channel: Option<u16>,
    /// The clipboard's channel, and where a copy that is too long is said.
    clipboard: Option<(u16, mpsc::UnboundedSender<ClipEvent>)>,
    /// A copy too long to keep is going by: none of it reaches IronRDP.
    passing_copy_over: bool,
    /// The failed answer IronRDP is to get in place of the one passed over
    /// (`failed_answer`, `settle`).
    owed: Option<Vec<u8>>,
    /// The fast-path update being put together: its bytes so far, and the
    /// parts of a bitmap update, to look at once it is whole.
    update_bytes: usize,
    bitmap_parts: Option<Vec<u8>>,
    /// The bytes so far of each static channel's unfinished message.
    unfinished: HashMap<u16, usize>,
    /// What `drdynvc` has carried so far.
    dynamic_bytes: usize,
}

impl Intake {
    /// Whether IronRDP is to get `pdu`; an error ends the session. What can't
    /// be read here is left for IronRDP to refuse.
    fn pass(&mut self, action: Action, pdu: &[u8]) -> Result<bool, String> {
        match action {
            Action::FastPath => self.fast_path(pdu).map(|()| true),
            Action::X224 => {
                let Ok(data) = decode_send_data_indication(pdu) else { return Ok(true) };
                if data.channel_id == self.io_channel {
                    slow_path_bitmaps(data).map(|()| true)
                } else if self.message_channel == Some(data.channel_id) {
                    Ok(true)
                } else {
                    self.static_channel(data.channel_id, data.user_data)
                }
            }
        }
    }

    fn fast_path(&mut self, pdu: &[u8]) -> Result<(), String> {
        let mut src = ReadCursor::new(pdu);
        if decode_cursor::<FastPathHeader>(&mut src).is_err() {
            return Ok(());
        }
        while let Ok(update) = decode_cursor::<FastPathUpdatePdu<'_>>(&mut src) {
            let bitmap = update.update_code == UpdateCode::Bitmap;
            match update.fragmentation {
                Fragmentation::Single => {
                    self.update_bytes = 0;
                    self.bitmap_parts = None;
                    if bitmap {
                        bitmap_update(update.data)?;
                    }
                }
                Fragmentation::First => {
                    self.update_bytes = update.data.len();
                    self.bitmap_parts = bitmap.then(|| update.data.to_vec());
                }
                Fragmentation::Next | Fragmentation::Last => {
                    self.update_bytes += update.data.len();
                    if self.update_bytes > MAX_FAST_PATH_BYTES {
                        return Err("The RDP server sent a screen update too large to take, so the session was ended.".into());
                    }
                    if let Some(parts) = &mut self.bitmap_parts {
                        parts.extend_from_slice(update.data);
                    }
                    if update.fragmentation == Fragmentation::Last {
                        self.update_bytes = 0;
                        if let Some(parts) = self.bitmap_parts.take() {
                            bitmap_update(&parts)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn static_channel(&mut self, id: u16, user_data: &[u8]) -> Result<bool, String> {
        let Ok(header) = decode::<ChannelPduHeader>(user_data) else { return Ok(true) };
        // Never asked for: no channel here is opened with compression.
        if header.flags.contains(ChannelControlFlags::PACKET_COMPRESSED) {
            return Err("The RDP server sent compressed channel data it wasn't asked for, so the session was ended.".into());
        }
        let first = header.flags.contains(ChannelControlFlags::FLAG_FIRST);
        let last = header.flags.contains(ChannelControlFlags::FLAG_LAST);
        let chunk = user_data.len().saturating_sub(8);
        if self.dynamic_channel == Some(id) {
            self.dynamic_bytes += chunk;
            if self.dynamic_bytes > MAX_DYNAMIC_BYTES {
                return Err("The RDP server sent too much on its dynamic channels, so the session was ended.".into());
            }
        }
        // A copy can be any length, and bringing it over is this client's own
        // idea: a long one is passed over and said to be too long, as a
        // shorter one is, and the session goes on. IronRDP sees none of it.
        if let Some((_, events)) = self.clipboard.as_ref().filter(|(channel, _)| *channel == id) {
            let declared = header.length as usize;
            if first {
                self.passing_copy_over = declared > MAX_CHANNEL_BYTES;
                if self.passing_copy_over {
                    // IronRDP waits for the answer it was: it gets a failed one
                    // instead, and a copy's text is said to be too long.
                    let pdu = user_data.get(8..).unwrap_or_default();
                    self.owed = failed_answer(pdu);
                    if pdu.starts_with(&[5, 0]) {
                        let _ = events.send(ClipEvent::ChannelTooLong(declared));
                    }
                }
            }
            if self.passing_copy_over {
                self.passing_copy_over = !last;
                return Ok(false);
            }
        }
        let so_far = match self.unfinished.get(&id) {
            _ if first => chunk,
            Some(bytes) => bytes + chunk,
            // No message is going on: IronRDP keeps nothing of this one.
            None => return Ok(true),
        };
        if so_far > MAX_CHANNEL_BYTES {
            return Err("The RDP server sent a channel message too large to take, so the session was ended.".into());
        }
        if last {
            self.unfinished.remove(&id);
        } else {
            self.unfinished.insert(id, so_far);
        }
        Ok(true)
    }
}

/// The failed answer in place of the server's message that starts with
/// `pdu`, when it answers something IronRDP waits for: a copy's data
/// (CB_FORMAT_DATA_RESPONSE), or a part of a file (CB_FILECONTENTS_RESPONSE,
/// for its stream). Each is a header (its type, CB_RESPONSE_FAIL, the length
/// of what follows) and the stream for a part.
fn failed_answer(pdu: &[u8]) -> Option<Vec<u8>> {
    match pdu.get(..2)? {
        [5, 0] => Some(vec![5, 0, 2, 0, 0, 0, 0, 0]),
        [9, 0] => Some([&[9, 0, 2, 0, 4, 0, 0, 0][..], pdu.get(8..12)?].concat()),
        _ => None,
    }
}

/// What the intake passed over and IronRDP still waits for, given to it as
/// a failed answer, so the clipboard goes on.
fn settle(stage: &mut ActiveStage, intake: &mut Intake) -> Vec<ActiveStageOutput> {
    let Some(pdu) = intake.owed.take() else { return Vec::new() };
    clip_step(stage, |c| ironrdp::svc::SvcProcessor::process(c, &pdu).map(Into::into)).unwrap_or_default()
}

/// A fast-path bitmap update, whole. One that can't be read is passed over
/// by IronRDP too.
fn bitmap_update(data: &[u8]) -> Result<(), String> {
    decode::<BitmapUpdateData<'_>>(data).map_or(Ok(()), |update| bitmaps_fit(&update.rectangles))
}

/// The bitmaps on the session's own channel, the slow way. An indication may
/// hold several PDUs, each starting with its length, and IronRDP takes them all.
fn slow_path_bitmaps(data: SendDataIndicationCtx<'_>) -> Result<(), String> {
    let mut rest = data.user_data;
    while let [low, high, ..] = *rest {
        let length = usize::from(u16::from_le_bytes([low, high]));
        let (part, after) = rest.split_at(if length == 0 || length > rest.len() { rest.len() } else { length });
        rest = after;
        // Compressed: IronRDP refuses it, there is no decompressor here.
        if let Ok(ShareDataCtx { compression_flags, pdu: ShareDataPdu::Update(update), .. }) = decode_share_data(SendDataIndicationCtx { user_data: part, ..data }) {
            let mut src = ReadCursor::new(&update);
            if compression_flags.is_empty() && matches!(read_graphics_update_type(&mut src), Ok(GraphicsUpdateType::Bitmap)) {
                if let Ok(update) = decode_slow_path_bitmap(&mut src) {
                    bitmaps_fit(&update.rectangles)?;
                }
            }
        }
    }
    Ok(())
}

/// A compressed 32 bpp bitmap gets room by the width it declares, where
/// IronRDP asks only for at least the rectangle's. The other kinds don't need
/// this: IronRDP caps the width of RLE bitmaps, and raw ones only use what came.
fn bitmaps_fit(rectangles: &[BitmapData<'_>]) -> Result<(), String> {
    let too_wide = |b: &BitmapData<'_>| {
        let place = u32::from(b.rectangle.right).saturating_sub(u32::from(b.rectangle.left)) + 1;
        b.bits_per_pixel == 32 && b.compression_flags.contains(Compression::BITMAP_COMPRESSION) && u32::from(b.width) > place + MAX_WIDTH_PADDING
    };
    if rectangles.iter().any(too_wide) {
        return Err("The RDP server sent a bitmap far wider than the place it goes, so the session was ended.".into());
    }
    Ok(())
}

/// Keeps a channel's `pdu` for the session while the desktop restarts.
fn hold_for_later(replay: &mut VecDeque<Vec<u8>>, held: &mut usize, pdu: &[u8]) -> Result<(), String> {
    *held += pdu.len();
    if *held > MAX_REPLAY_BYTES {
        return Err("The RDP server sent too much channel data while it restarted the desktop, so the session was ended.".into());
    }
    replay.push_back(pdu.to_vec());
    Ok(())
}

/// What the page asks of a running session.
pub enum Cmd {
    Input(Vec<InputEvent>),
    Resize(u16, u16),
    /// Text from this computer's clipboard for the server's, then (when the
    /// user pressed a paste key in the tab) that key, once the server has it.
    Paste(Zeroizing<String>, PasteKeys),
    /// The paste key alone: the server pastes what its clipboard holds (the
    /// user copied there last, or this device's clipboard has nothing to give).
    PasteKey(PasteKeys),
    /// This computer's copied files for the server's clipboard: the list the
    /// server is given and the files it names; then the key, as with text.
    PasteFiles(Vec<FileDescriptor>, Arc<Vec<rdp_files::Local>>, PasteKeys),
    /// Bring the server's copied files (that set) here: the user asked.
    FetchFiles(u64),
    /// Stop bringing that set, or let it go once here.
    StopFiles(u64),
    /// Whether the tab is shown: while it isn't, the server is asked to stop
    /// sending the picture (where it can), and to send all of it again after.
    Shown(bool),
    /// The tab moved to another window, whose page has nothing yet: the
    /// desktop's size and the whole picture, as it is here.
    Redraw,
    Close,
}

/// No probe this long after a resize went out: the server is about to start
/// the desktop over, and is better not asked to draw in the middle of it.
const RESIZE_SETTLE: Duration = Duration::from_secs(3);

/// What the desktop's restart takes of the session's own channel (IronRDP's
/// connection finalization). Anything else that comes then on it, a picture
/// or a pointer sent the slow way, the answer to a probe the server got as it
/// started over, is passed over. A compressed one can't be looked into: it
/// goes to the restart as before.
fn restart_takes(pdu: &ShareDataPdu) -> bool {
    matches!(
        pdu,
        ShareDataPdu::Synchronize(_)
            | ShareDataPdu::Control(_)
            | ShareDataPdu::ServerSetErrorInfo(_)
            | ShareDataPdu::MonitorLayout(_)
            | ShareDataPdu::FontMap(_)
            | ShareDataPdu::Compressed { .. }
    )
}

/// The corner the server is asked to draw again (`PROBE_SIDE` square).
fn probe_rect() -> InclusiveRectangle {
    InclusiveRectangle { left: 0, top: 0, right: PROBE_SIDE - 1, bottom: PROBE_SIDE - 1 }
}

fn overlaps(a: &InclusiveRectangle, b: &InclusiveRectangle) -> bool {
    a.left <= b.right && b.left <= a.right && a.top <= b.bottom && b.top <= a.bottom
}

/// A request on the session's own channel (a probe, a pause), made into bytes for the server.
fn share_data(stage: &ActiveStage, pdu: ShareDataPdu) -> Result<Vec<u8>, String> {
    let mut buf = WriteBuf::new();
    stage.encode_static(&mut buf, pdu).map_err(|e| format!("RDP: {e}"))?;
    Ok(buf.filled().to_vec())
}

/// The paste key the page held back while the text went to the server's
/// clipboard; the server is sent it once the text is there (see `paste_keys`).
#[derive(serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PasteKeys {
    /// Only put the text on the server's clipboard (the tab's button).
    None,
    /// Ctrl+V.
    Ctrlv,
    /// Shift+Insert.
    Shiftinsert,
    /// Cmd+V on a Mac, which is Win+V to the server: the Windows key is let
    /// go and Ctrl+V sent instead.
    Cmdv,
}

/// How long a held-back paste key waits for the server to take the text.
const PASTE_WAIT: Duration = Duration::from_millis(1500);
/// The most paste keys that may wait at once: a hand can't mean more than
/// this while a server answers none of them, and nothing waits for ever.
const MAX_HELD_PASTES: usize = 16;
/// How many of the server's reads of this device's files may be out at once.
const SERVE_JOBS: usize = 16;
/// How often the shared files' backend is asked for what it finished later.
const DRIVE_POLL: Duration = Duration::from_millis(100);
/// The most characters a copy on the server brings to this computer.
const MAX_CLIP_CHARS: usize = 1_000_000;
/// The most bytes such a copy can take (4 a character at most, and an end):
/// a longer answer isn't copied out of the channel at all.
const MAX_CLIP_BYTES: usize = MAX_CLIP_CHARS * 4 + 4;
/// Said when the server's list of the files it copied can't be read.
const LIST_UNREAD: &str = "The server's list of copied files couldn't be read.";

/// The paste keys held back until the server says it has the text or the
/// files, oldest first. A second paste used to take the first one's place,
/// and its key press was then never sent: pasting twice in a row pasted
/// once. The server answers the offers in the order they went out, so the
/// keys are matched to them in that order.
#[derive(Default)]
struct HeldPastes(VecDeque<(PasteKeys, tokio::time::Instant)>);

impl HeldPastes {
    /// Holds a paste's key back until `until`, when it goes anyway.
    fn hold(&mut self, keys: PasteKeys, until: tokio::time::Instant) {
        if keys != PasteKeys::None && self.0.len() < MAX_HELD_PASTES {
            self.0.push_back((keys, until));
        }
    }

    /// When the one that has waited longest gives up on the server.
    fn due(&self) -> Option<tokio::time::Instant> {
        self.0.front().map(|&(_, at)| at)
    }

    /// The oldest one, to be sent now.
    fn take(&mut self) -> Option<PasteKeys> {
        self.0.pop_front().map(|(keys, _)| keys)
    }
}

/// The keys that do the paste on the server, as operations on the session's
/// keyboard (`Database`; `held` says what is down there now). The modifier
/// goes with them, so a modifier the user already let go of doesn't turn the
/// paste into typing; one the user still holds stays down (pressed again, it
/// would be let go first, and the next key would come without it).
fn paste_keys(keys: PasteKeys, held: impl Fn(Scancode) -> bool) -> Vec<Operation> {
    let sc = |extended, code| Scancode::from_u8(extended, code);
    let (ctrl, shift, v, insert) = (sc(false, 0x1d), sc(false, 0x2a), sc(false, 0x2f), sc(true, 0x52));
    let press = |modifier, key| {
        if held(modifier) {
            vec![Operation::KeyPressed(key), Operation::KeyReleased(key)]
        } else {
            vec![Operation::KeyPressed(modifier), Operation::KeyPressed(key), Operation::KeyReleased(key), Operation::KeyReleased(modifier)]
        }
    };
    match keys {
        PasteKeys::None => Vec::new(),
        PasteKeys::Ctrlv => press(ctrl, v),
        PasteKeys::Shiftinsert => press(shift, insert),
        PasteKeys::Cmdv => {
            // Ctrl goes down before the Windows keys are let go: a Windows key
            // let go on its own opens the Start menu (GNOME's Activities).
            let ctrl_down = !held(ctrl);
            let mut ops = Vec::new();
            if ctrl_down {
                ops.push(Operation::KeyPressed(ctrl));
            }
            ops.extend([sc(true, 0x5b), sc(true, 0x5c)].into_iter().filter(|win| held(*win)).map(Operation::KeyReleased));
            ops.extend([Operation::KeyPressed(v), Operation::KeyReleased(v)]);
            if ctrl_down {
                ops.push(Operation::KeyReleased(ctrl));
            }
            ops
        }
    }
}

/// The paste key pressed on the server now (see `paste_keys`).
fn press_paste(keys: PasteKeys, db: &mut Database, stage: &mut ActiveStage, image: &mut DecodedImage) -> Result<Vec<ActiveStageOutput>, String> {
    let ops = paste_keys(keys, |k| db.is_key_pressed(k));
    let fast = db.apply(ops).into_vec();
    stage.process_fastpath_input(image, &fast).map_err(|e| format!("RDP: {e}"))
}

/// What the clipboard channel tells the session loop (`ClipBridge`).
#[derive(Debug)]
enum ClipEvent {
    /// The channel is up: this side says what it has to offer (nothing, until the user pastes).
    FormatListWanted,
    /// What the channel does, as the server and this side agreed (files or not).
    Caps(ClipboardGeneralCapabilityFlags),
    /// The server answered what this side offered.
    Offered(bool),
    /// The user copied something on the server: the format of its text and
    /// of its list of files, where it has them (files only when shared).
    RemoteCopy { text: Option<ClipboardFormatId>, files: Option<ClipboardFormatId> },
    /// The server wants this side's text, in this format.
    Wanted(ClipboardFormatId),
    /// The text the server copied, as asked for (none: it was gone).
    RemoteText(Option<Vec<u8>>),
    /// The server's answer was longer than MAX_CLIP_BYTES (this many bytes).
    RemoteTooLong(usize),
    /// An answer longer than the channel takes (MAX_CHANNEL_BYTES; this many
    /// bytes) went by: IronRDP was given a failed one in its place.
    ChannelTooLong(usize),
    /// The list of the files the server copied, and its lock on them.
    RemoteFiles(Vec<FileDescriptor>, Option<u32>),
    /// The server's answer to a request for a part of its files (none: it failed).
    FileData(u32, Option<Vec<u8>>),
    /// The server reads one of this side's files.
    FileWanted(FileContentsRequest),
    /// The server keeps this side's files as offered now, while it reads
    /// them; then it lets them go.
    Lock(u32),
    Unlock(u32),
}

/// The clipboard channel's backend: it passes what the server does on to the
/// session loop, which answers through the channel. Files go too when
/// `files` is set (file streams, never paths; see rdp_files.rs).
#[derive(Debug)]
struct ClipBridge {
    events: mpsc::UnboundedSender<ClipEvent>,
    files: bool,
}

impl ClipBridge {
    fn send(&self, event: ClipEvent) {
        let _ = self.events.send(event);
    }
}

ironrdp::core::impl_as_any!(ClipBridge);

impl CliprdrBackend for ClipBridge {
    fn temporary_directory(&self) -> &str {
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        let text = ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES;
        if !self.files {
            return text;
        }
        text | ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }

    fn on_ready(&mut self) {}

    fn on_request_format_list(&mut self) {
        self.send(ClipEvent::FormatListWanted);
    }

    fn on_format_list_response(&mut self, ok: bool) {
        self.send(ClipEvent::Offered(ok));
    }

    fn on_process_negotiated_capabilities(&mut self, capabilities: ClipboardGeneralCapabilityFlags) {
        self.send(ClipEvent::Caps(capabilities));
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let files = available_formats
            .iter()
            .find(|f| self.files && f.name().is_some_and(|n| n.value() == ClipboardFormatName::FILE_LIST.value()))
            .map(|f| f.id);
        self.send(ClipEvent::RemoteCopy { text: text_format(available_formats), files });
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.send(ClipEvent::Wanted(request.format));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let event = if response.is_error() {
            ClipEvent::RemoteText(None)
        } else if response.data().len() > MAX_CLIP_BYTES {
            ClipEvent::RemoteTooLong(response.data().len())
        } else {
            ClipEvent::RemoteText(Some(response.data().to_vec()))
        };
        self.send(event);
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        self.send(ClipEvent::RemoteFiles(files.to_vec(), clip_data_id));
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        self.send(ClipEvent::FileWanted(request));
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let data = (!response.is_error()).then(|| response.data().to_vec());
        self.send(ClipEvent::FileData(response.stream_id(), data));
    }

    fn on_lock(&mut self, data_id: LockDataId) {
        self.send(ClipEvent::Lock(data_id.0));
    }

    fn on_unlock(&mut self, data_id: LockDataId) {
        self.send(ClipEvent::Unlock(data_id.0));
    }
}

/// What the session asked of the server's clipboard: one answer comes for
/// each, in order.
#[derive(Debug, Clone, Copy)]
enum AskedFor {
    Text(ClipboardFormatId),
    Files,
}

/// How often the tab is told how far bringing the server's files is.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// How often requests the server doesn't answer, and locks no longer in use,
/// are looked at.
const CLIP_TIMEOUTS_EVERY: Duration = Duration::from_secs(5);

/// Files through the shared clipboard (rdp_files.rs): the files the server
/// copied, on their way here, waiting for the user (`fetch`) or here
/// (`ready`); and this side's files offered to the server (`serve`).
struct FileClip {
    /// The session's folder for the server's files: a folder in it for each set.
    dir: PathBuf,
    /// What the channel does, as agreed.
    caps: ClipboardGeneralCapabilityFlags,
    fetch: Option<rdp_files::Fetch>,
    /// The set here, while it is the server's newest copy.
    ready: Option<u64>,
    /// The sets so far, for their folders' names and the tab.
    sets: u64,
    /// When the tab was last told how far the bringing is.
    progress_said: Option<std::time::Instant>,
    /// This side's files offered last (the list and the files), offered
    /// again when the channel starts over.
    offered: Option<(Vec<FileDescriptor>, Arc<Vec<rdp_files::Local>>)>,
    serve: rdp_files::Serve,
}

impl FileClip {
    fn new(dir: PathBuf) -> Self {
        FileClip {
            dir,
            caps: ClipboardGeneralCapabilityFlags::empty(),
            fetch: None,
            ready: None,
            sets: 0,
            progress_said: None,
            offered: None,
            serve: rdp_files::Serve::default(),
        }
    }

    /// The server takes files through the clipboard.
    fn can_files(&self) -> bool {
        self.caps.contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED)
    }

    /// The server copied something else: the files it copied before go,
    /// here or on their way.
    fn outdated(&mut self, say: &dyn Fn(Note)) {
        if let Some(fetch) = self.fetch.take() {
            say(Note::Cleared { set: fetch.set });
            fetch.discard();
        }
        if let Some(set) = self.ready.take() {
            say(Note::Cleared { set });
        }
    }

    /// The list of the files the server copied: they come here on their own
    /// when they are small enough (`AUTO_BYTES`), else they wait for the user.
    fn listed(
        &mut self,
        stage: &mut ActiveStage,
        list: &[FileDescriptor],
        lock: Option<u32>,
        notice: &dyn Fn(&str),
        say: &dyn Fn(Note),
    ) -> Vec<ActiveStageOutput> {
        self.outdated(say);
        self.sets += 1;
        let set = self.sets;
        let huge = self.caps.contains(ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED);
        let fetch = match rdp_files::Fetch::plan(set, self.dir.join(set.to_string()), list, lock, huge) {
            Ok(fetch) if fetch.is_empty() => return Vec::new(),
            Ok(fetch) => fetch,
            Err(e) => {
                notice(&e);
                return Vec::new();
            }
        };
        let auto = fetch.small(rdp_files::AUTO_BYTES);
        say(Note::Copied { set, files: fetch.files(), bytes: fetch.bytes(), offered: !auto });
        let fetch = self.fetch.insert(fetch);
        if !auto {
            return Vec::new();
        }
        let step = fetch.start();
        self.after(stage, step, notice, say)
    }

    /// What a step of the bringing leads to: its requests go to the server;
    /// once it is done, the set is here, and what couldn't come is said.
    fn after(&mut self, stage: &mut ActiveStage, step: Step, notice: &dyn Fn(&str), say: &dyn Fn(Note)) -> Vec<ActiveStageOutput> {
        match step {
            Step::Ask(asks) => {
                if let Some(fetch) = &self.fetch {
                    if self.progress_said.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) {
                        let (done, total) = fetch.progress();
                        say(Note::Progress { set: fetch.set, done, total });
                        self.progress_said = Some(std::time::Instant::now());
                    }
                }
                ask_files(stage, asks)
            }
            Step::Done(done) => {
                let Some(fetch) = self.fetch.take() else { return Vec::new() };
                if !done.failed.is_empty() {
                    notice(&format!("Some of the server's files couldn't be brought here: {}.", rdp_files::some_names(&done.failed)));
                }
                if done.top.is_empty() {
                    say(Note::Cleared { set: fetch.set });
                    fetch.discard();
                } else {
                    self.ready = Some(fetch.set);
                    let dir = fetch.dir().to_path_buf();
                    say(Note::Ready { set: fetch.set, dir, top: done.top, files: done.files, bytes: done.bytes });
                }
                Vec::new()
            }
            Step::Failed(why) => {
                if let Some(fetch) = self.fetch.take() {
                    say(Note::Cleared { set: fetch.set });
                    fetch.discard();
                }
                notice(&why);
                Vec::new()
            }
        }
    }

    /// The server's answer to request `stream`, for a part of its files.
    fn answered(
        &mut self,
        stage: &mut ActiveStage,
        stream: u32,
        data: Option<&[u8]>,
        notice: &dyn Fn(&str),
        say: &dyn Fn(Note),
    ) -> Vec<ActiveStageOutput> {
        match self.fetch.as_mut().and_then(|fetch| fetch.answer(stream, data)) {
            Some(step) => self.after(stage, step, notice, say),
            None => Vec::new(),
        }
    }

    /// The user asked for set `set`, which was too large to come on its own.
    fn bring(&mut self, stage: &mut ActiveStage, set: u64, notice: &dyn Fn(&str), say: &dyn Fn(Note)) -> Vec<ActiveStageOutput> {
        match self.fetch.as_mut().filter(|fetch| fetch.set == set && !fetch.started()) {
            Some(fetch) => {
                let step = fetch.start();
                self.after(stage, step, notice, say)
            }
            None => Vec::new(),
        }
    }

    /// The user stopped set `set` coming, or let it go once here.
    fn stop(&mut self, set: u64, say: &dyn Fn(Note)) {
        if self.fetch.as_ref().is_some_and(|fetch| fetch.set == set) {
            if let Some(fetch) = self.fetch.take() {
                say(Note::Cleared { set });
                fetch.discard();
            }
        } else if self.ready == Some(set) {
            self.ready = None;
            say(Note::Cleared { set });
        }
    }

    /// The user pasted this side's files in the tab: the server is offered
    /// them. That lets go of the lock on the server's own copied files
    /// (IronRDP's `initiate_file_copy`), so any still coming stop.
    fn offer(
        &mut self,
        stage: &mut ActiveStage,
        list: Vec<FileDescriptor>,
        files: Arc<Vec<rdp_files::Local>>,
        notice: &dyn Fn(&str),
        say: &dyn Fn(Note),
    ) -> Result<Vec<ActiveStageOutput>, String> {
        if !self.can_files() {
            return Err("This server doesn't take files through the clipboard.".into());
        }
        if let Some(fetch) = self.fetch.take() {
            if fetch.started() {
                notice("Bringing the server's files stopped: this device's files went to the server's clipboard.");
            }
            say(Note::Cleared { set: fetch.set });
            fetch.discard();
        }
        let outputs = clip_step(stage, |c| c.initiate_file_copy(list.clone()))?;
        self.serve.offer(Arc::clone(&files));
        self.offered = Some((list, files));
        Ok(outputs)
    }

    /// The channel started over: the files offered last are offered again;
    /// none when there are none, or the server no longer takes them.
    fn offer_again(&mut self, stage: &mut ActiveStage, notice: &dyn Fn(&str), say: &dyn Fn(Note)) -> Option<Vec<ActiveStageOutput>> {
        let (list, files) = self.offered.take()?;
        let offered = self.offer(stage, list, files, notice, say).ok();
        if offered.is_none() {
            self.withdraw();
        }
        offered
    }

    /// The user pasted text, or the server refused the files: those offered
    /// can't be read any more (but the ones it locked can).
    fn withdraw(&mut self) {
        self.offered = None;
        self.serve.withdraw();
    }
}

/// The requests for parts of the server's files, sent. One IronRDP refuses
/// comes back as a failed answer (`ClipEvent::FileData`).
fn ask_files(stage: &mut ActiveStage, asks: Vec<FileContentsRequest>) -> Vec<ActiveStageOutput> {
    asks.into_iter().flat_map(|ask| clip_step(stage, |c| c.request_file_contents(ask)).unwrap_or_default()).collect()
}

/// The text format to ask for from what the server offers: Unicode, else ANSI.
fn text_format(formats: &[ClipboardFormat]) -> Option<ClipboardFormatId> {
    [ClipboardFormatId::CF_UNICODETEXT, ClipboardFormatId::CF_TEXT]
        .into_iter()
        .find(|id| formats.iter().any(|f| f.id == *id))
}

/// The server's text in `format`, up to its first NUL; none when it is too
/// long to bring over.
fn decode_clip_text(format: ClipboardFormatId, data: &[u8]) -> Result<String, String> {
    let text = if format == ClipboardFormatId::CF_UNICODETEXT {
        let units: Vec<u16> = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
        String::from_utf16_lossy(&units)
    } else {
        let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
        String::from_utf8_lossy(&data[..end]).into_owned()
    };
    let n = text.chars().count();
    if n > MAX_CLIP_CHARS {
        return Err(format!("The server's copy is too long to bring over ({n} characters; the most is {MAX_CLIP_CHARS})."));
    }
    Ok(text)
}

/// A clipboard step's frames, ready to send; a failure ends nothing but the
/// step (the session goes on without it).
fn clip_step(
    stage: &mut ActiveStage,
    step: impl FnOnce(&mut CliprdrClient) -> ironrdp::pdu::PduResult<ironrdp::cliprdr::CliprdrSvcMessages<ironrdp::cliprdr::Client>>,
) -> Result<Vec<ActiveStageOutput>, String> {
    let Some(channel) = stage.get_svc_processor_mut::<CliprdrClient>() else {
        return Ok(Vec::new());
    };
    let messages = step(channel).map_err(|e| format!("The shared clipboard: {e}"))?;
    let frame = stage.process_svc_processor_messages(messages).map_err(|e| format!("The shared clipboard: {e}"))?;
    Ok(if frame.is_empty() { Vec::new() } else { vec![ActiveStageOutput::ResponseFrame(frame)] })
}

/// What the shared files' backend finished since the last look, ready to send.
fn drive_deferred(stage: &mut ActiveStage) -> Result<Vec<ActiveStageOutput>, String> {
    let Some(channel) = stage.get_svc_processor_mut::<ironrdp::rdpdr::Rdpdr>() else {
        return Ok(Vec::new());
    };
    let messages = channel.poll_deferred_messages().map_err(|e| format!("The shared files: {e}"))?;
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let frame = stage
        .process_svc_messages_by_name(&ironrdp::rdpdr::Rdpdr::NAME, messages)
        .map_err(|e| format!("The shared files: {e}"))?;
    Ok(vec![ActiveStageOutput::ResponseFrame(frame)])
}

/// Tells the server what this side's clipboard has: text, or nothing.
fn offer_text(stage: &mut ActiveStage, has_text: bool) -> Result<Vec<ActiveStageOutput>, String> {
    let formats: &[ClipboardFormat] = if has_text { &[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)] } else { &[] };
    clip_step(stage, |c| c.initiate_copy(formats))
}

/// Until there may be answers of the shared files to send; never, without any.
async fn next_drive_answers(ready: &Option<Arc<tokio::sync::Notify>>, tick: &mut tokio::time::Interval) {
    match ready {
        Some(ready) => {
            tokio::select! {
                _ = ready.notified() => {}
                _ = tick.tick() => {}
            }
        }
        None => std::future::pending().await,
    }
}

/// The clipboard channel's next event; never, without the channel.
async fn next_clip_event(events: &mut Option<mpsc::UnboundedReceiver<ClipEvent>>) -> Option<ClipEvent> {
    match events {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until_due(due: Option<tokio::time::Instant>) {
    match due {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Mouse and keyboard from the page (TerminalView's RDP sibling, RdpCanvas).
#[derive(serde::Deserialize, Debug, Clone)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum InputEvent {
    /// A key by its scancode (set 1); bit 0x100 marks an extended (E0) key.
    Key { code: u16, down: bool },
    /// Text the page can't map to a key (a phone's keyboard, IME).
    Text { ch: String, down: bool },
    Move { x: u16, y: u16 },
    /// 0 left, 1 middle, 2 right, 3 back, 4 forward.
    Button { b: u8, down: bool },
    Wheel { vertical: bool, units: i16 },
    /// The page lost the keyboard: nothing may stay pressed on the server.
    ReleaseAll,
    /// The lock keys as they are on this device: the server's are set the
    /// same (else Num Lock could be on here and off there, and pressing it
    /// swapped the two).
    Sync { num: bool, caps: bool, scroll: bool },
}

/// How the refusal of a server without NLA starts; the RDP tab (rdpOptions.ts,
/// `RDP_NO_NLA_PREFIX`) knows it by this and offers the one-click opt-in.
pub const NO_NLA: &str = "This server doesn't use NLA";

/// Whether to go on with the way of logging in the server picked. NLA makes
/// the server prove it knows the password before the password is sent; without
/// it, the password goes inside TLS to whoever answered: a server that was
/// never asked to prove anything, or someone in the middle who answered
/// `PROTOCOL_SSL` to the offer of both. That is for the user to allow, per
/// server, not the default.
fn nla_gate(selected: SecurityProtocol, allow_without_nla: bool) -> Result<(), String> {
    if allow_without_nla || selected.intersects(SecurityProtocol::HYBRID | SecurityProtocol::HYBRID_EX) {
        return Ok(());
    }
    Err(format!(
        "{NO_NLA} (network level authentication), so it can't prove that it knows your password. Nothing was sent. If you trust this server and the network to it, allow servers without NLA for it and connect again."
    ))
}

/// Which of the server's desktop effects may be drawn (and sent over the link):
/// the "experience" choices of Remote Desktop Connection. Only a Windows server
/// acts on them; others (xrdp) draw what they draw.
#[derive(serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Effects {
    /// What this client always asked for: the wallpaper and visual styles,
    /// smooth fonts, no animations and no windows dragged with their contents.
    #[default]
    Standard,
    /// None of them but the picture itself: the least to send on a slow link.
    Minimal,
    /// All of them, for a fast link.
    Full,
}

/// How fast the link is said to be. The server may send less detail on a slower one.
#[derive(serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Lan,
    Broadband,
    Slow,
}

/// What the page asks of the picture for one server (the "Speed and quality"
/// choices of the tab, `rdpOptions.ts`). The default is what this client asked
/// for before they existed, byte for byte (`connector_config` is tested for it).
#[derive(serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Graphics {
    /// Bits a pixel: 32, 24 or 16. Less is less to send, and gradients band.
    pub colors: u8,
    pub effects: Effects,
    pub network: Network,
    /// Offer RemoteFX, a picture codec of Windows servers; it is used only if the server has it.
    pub remote_fx: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        Self { colors: 32, effects: Effects::Standard, network: Network::Lan, remote_fx: false }
    }
}

impl Graphics {
    /// The choices as the page sent them, or why they can't be used.
    pub fn checked(self) -> Result<Self, String> {
        if matches!(self.colors, 16 | 24 | 32) {
            Ok(self)
        } else {
            Err(format!("{}-bit colour isn't one of 16, 24 and 32", self.colors))
        }
    }

    /// A one-line account for the tab's log, where the choices are not the standard ones.
    pub fn describe(&self) -> Option<String> {
        if *self == Self::default() {
            return None;
        }
        let effects = match self.effects {
            Effects::Standard => "standard desktop effects",
            Effects::Minimal => "minimal desktop effects",
            Effects::Full => "all desktop effects",
        };
        let network = match self.network {
            Network::Lan => "a fast network",
            Network::Broadband => "broadband",
            Network::Slow => "a slow network",
        };
        let mut parts = vec![format!("{}-bit colour", self.colors), effects.to_string(), network.to_string()];
        if self.remote_fx {
            parts.push("RemoteFX offered".to_string());
        }
        Some(format!("Speed and quality: {}.", parts.join(", ")))
    }


    fn connection_type(&self) -> ConnectionType {
        match self.network {
            Network::Lan => ConnectionType::Lan,
            Network::Broadband => ConnectionType::BroadbandHigh,
            Network::Slow => ConnectionType::BroadbandLow,
        }
    }

    fn performance_flags(&self) -> PerformanceFlags {
        match self.effects {
            Effects::Standard => PerformanceFlags::default(),
            Effects::Minimal => {
                PerformanceFlags::DISABLE_WALLPAPER
                    | PerformanceFlags::DISABLE_FULLWINDOWDRAG
                    | PerformanceFlags::DISABLE_MENUANIMATIONS
                    | PerformanceFlags::DISABLE_THEMING
                    | PerformanceFlags::DISABLE_CURSOR_SHADOW
                    | PerformanceFlags::DISABLE_CURSORSETTINGS
            }
            Effects::Full => PerformanceFlags::ENABLE_FONT_SMOOTHING | PerformanceFlags::ENABLE_DESKTOP_COMPOSITION,
        }
    }

    /// The picture settings of the connection; none (the connector's own
    /// defaults: 32 bits, no codecs, lossless) where nothing was asked for.
    fn bitmap(&self) -> Option<BitmapConfig> {
        // On a link that isn't fast, the server may lower the picture's detail.
        let lossy = self.network != Network::Lan;
        if self.colors == 32 && !lossy && !self.remote_fx {
            return None;
        }
        let codecs = if self.remote_fx {
            client_codecs_capabilities(&[]).unwrap_or(BitmapCodecs(Vec::new()))
        } else {
            BitmapCodecs(Vec::new())
        };
        Some(BitmapConfig { lossy_compression: lossy, color_depth: u32::from(self.colors), codecs })
    }
}

/// Who to log in as, and the first size of the desktop.
pub struct Login {
    /// The server's name as the user gave it (TLS name and CredSSP target).
    pub host: String,
    pub username: String,
    pub domain: Option<String>,
    pub password: Zeroizing<String>,
    pub width: u16,
    pub height: u16,
    /// This server may be logged in to without NLA (see `nla_gate`).
    pub allow_no_nla: bool,
    pub graphics: Graphics,
    /// Share the clipboard with the server (text, both ways).
    pub clipboard: bool,
    /// With the clipboard shared, files go through it too, both ways: the
    /// session's folder for the server's (rdp_files.rs). None: text only.
    pub files_dir: Option<PathBuf>,
    /// Files shared with the server: their channel (rdp_share.rs).
    pub drive: Option<rdp_share::Drive>,
    /// The keyboard layout told to the server (`keyboard_layout`); 0 leaves
    /// it to the server.
    pub keyboard_layout: u32,
}

/// The keyboard layout to tell the server, as a Windows keyboard layout ID
/// (0x409 is US English). Keys go as scan codes, the physical key, and the
/// server turns them into characters with this layout, so it must be this
/// computer's, as the Microsoft client sends it. With 0, "the server's
/// default", a Windows server used a default of its own that its taskbar
/// didn't show: on an "ENG US" session Shift+2 typed `"`, not `@`.
///
/// On Windows it is the default input layout (Settings → Time & language →
/// Typing → Advanced keyboard settings; else the first in the language list),
/// not the one active at the moment: someone who also types Persian or
/// Russian would otherwise get a session in that layout whenever it happened
/// to be on when connecting. Elsewhere, and if it can't be read, 0 as before.
pub fn keyboard_layout() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETDEFAULTINPUTLANG, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
        let mut hkl: usize = 0;
        // SAFETY: SPI_GETDEFAULTINPUTLANG writes one HKL, a pointer-sized value, where pvParam points.
        let read = unsafe { SystemParametersInfoW(SPI_GETDEFAULTINPUTLANG, 0, Some((&mut hkl as *mut usize).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
        if read.is_ok() {
            return layout_of_hkl(hkl).unwrap_or(0);
        }
    }
    0
}

/// The keyboard layout ID of an input locale handle (HKL): its high word is
/// the layout (0x0409 US, 0x0809 UK, even under another language: English
/// with a UK keyboard is 0x08090409), unless it is 0xFnnn, a variant such as
/// US-Dvorak, whose ID only the registry knows: then the language's own
/// layout, its low word. None for no handle.
pub fn layout_of_hkl(hkl: usize) -> Option<u32> {
    let language = (hkl & 0xffff) as u32;
    let layout = ((hkl >> 16) & 0xffff) as u32;
    if language == 0 {
        return None;
    }
    Some(if layout == 0 || layout & 0xf000 == 0xf000 { language } else { layout })
}

/// "DOMAIN\user" or "user@domain" as the login name and domain NLA wants.
pub fn split_domain(user: &str) -> (String, Option<String>) {
    if let Some((domain, name)) = user.split_once('\\') {
        if !domain.is_empty() && !name.is_empty() {
            return (name.to_string(), Some(domain.to_string()));
        }
    }
    (user.to_string(), None)
}

/// "SHA256:<base64>" of a certificate, as SSH writes a host key's.
pub fn cert_fingerprint(der: &[u8]) -> String {
    format!("SHA256:{}", B64.encode(Sha256::digest(der)))
}

/// A size the server and the page can both work with.
pub fn clamp_size(width: u16, height: u16) -> (u16, u16) {
    let mut w = width.clamp(MIN_SIDE, MAX_SIDE);
    let mut h = height.clamp(MIN_SIDE, MAX_SIDE);
    // A tab on a 5K or 8K screen asks for no more than `desktop_fits` takes,
    // keeping its shape: the desktop is drawn scaled up to fill it.
    let pixels = u32::from(w) * u32::from(h);
    let k = (f64::from(MAX_PIXELS) / f64::from(pixels)).sqrt().min(f64::from(MAX_HEIGHT) / f64::from(h));
    if k < 1.0 {
        w = ((f64::from(w) * k) as u16).max(MIN_SIDE);
        h = ((f64::from(h) * k) as u16).max(MIN_SIDE);
    }
    // RDP wants an even width on some servers (and 4-aligned on old ones).
    (w & !3, h)
}

/// The TLS check: any certificate is taken here (RDP servers sign their own),
/// and pinned afterwards by the caller; the handshake's signatures are still
/// checked against it, so whoever answers holds the certificate's key.
#[derive(Debug)]
struct PinLater(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for PinLater {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// NLA here is NTLM, which needs no network of its own. Kerberos would (a
/// KDC); it isn't offered.
struct NoNetwork;

impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(
        &mut self,
        _request: &ironrdp::connector::sspi::generator::NetworkRequest,
    ) -> connector::ConnectorResult<Vec<u8>> {
        Err(connector::general_err!("Kerberos isn't supported: log in with a password"))
    }
}

fn connector_config(login: &Login) -> connector::Config {
    connector::Config {
        credentials: Credentials::UsernamePassword {
            username: login.username.clone(),
            password: login.password.to_string(),
        },
        domain: login.domain.clone(),
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: login.keyboard_layout,
        keyboard_functional_keys_count: 12,
        connection_type: login.graphics.connection_type(),
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: DesktopSize { width: login.width, height: login.height },
        monitor_layout: None,
        bitmap: login.graphics.bitmap(),
        client_build: 0,
        client_name: "Submarine".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(target_os = "android")]
        platform: MajorPlatformType::ANDROID,
        #[cfg(target_os = "ios")]
        platform: MajorPlatformType::IOS,
        #[cfg(not(any(windows, target_os = "macos", target_os = "android", target_os = "ios")))]
        platform: MajorPlatformType::UNIX,
        // The server's pointer shapes (without this IronRDP drops them). They
        // go to the page, which shows them as this device's pointer
        // (`pointer_frame`); none is drawn into the picture: that is only done
        // with software rendering, below.
        enable_server_pointer: true,
        // Shapes as a cursor takes them: plain alpha, and a pixel that inverts
        // what is under it (the text I-beam) drawn in a pattern, not left out.
        pointer_software_rendering: false,
        request_data: None,
        // The login goes in the logon info too (inside TLS: standard RDP
        // security is off), as mstsc does with a saved password: a server
        // without NLA (xrdp, by default) logs in with it instead of showing
        // its own login screen.
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        compression_type: None,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        performance_flags: login.graphics.performance_flags(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
    }
}

/// A frame for the page: the desktop's new size.
fn size_frame(w: u16, h: u16) -> Vec<u8> {
    let mut f = Vec::with_capacity(5);
    f.push(crate::screen_flow::SIZE_FRAME);
    f.extend_from_slice(&w.to_le_bytes());
    f.extend_from_slice(&h.to_le_bytes());
    f
}

/// A frame for the page: one rectangle of the desktop, RGBA rows.
fn rect_frame(image: &DecodedImage, r: &InclusiveRectangle) -> Option<Vec<u8>> {
    let (iw, ih) = (image.width(), image.height());
    let left = r.left.min(iw.saturating_sub(1));
    let top = r.top.min(ih.saturating_sub(1));
    let right = r.right.min(iw.saturating_sub(1));
    let bottom = r.bottom.min(ih.saturating_sub(1));
    if right < left || bottom < top {
        return None;
    }
    let (w, h) = (right - left + 1, bottom - top + 1);
    let stride = image.stride();
    let data = image.data();
    let mut f = Vec::with_capacity(9 + usize::from(w) * usize::from(h) * 4);
    f.push(2u8);
    for v in [left, top, w, h] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    for y in top..=bottom {
        let start = usize::from(y) * stride + usize::from(left) * 4;
        let row = data.get(start..start + usize::from(w) * 4)?;
        // Opaque: the alpha byte isn't always set by the decoders.
        f.extend(row.chunks_exact(4).flat_map(|px| [px[0], px[1], px[2], 255]));
    }
    Some(f)
}

/// The changed places as they go out: many of them, or together more than the
/// picture (the same place changing again and again), become one rectangle around
/// them, so a batch is never more than about one picture.
fn tidy(rects: Vec<InclusiveRectangle>, picture_area: u64) -> Vec<InclusiveRectangle> {
    let area: u64 = rects
        .iter()
        .map(|r| (u64::from(r.right.saturating_sub(r.left)) + 1) * (u64::from(r.bottom.saturating_sub(r.top)) + 1))
        .sum();
    if rects.len() > MAX_RECTS || area > picture_area {
        if let Some(first) = rects.first() {
            return vec![rects.iter().fold(first.clone(), |acc, r| union(&acc, r))];
        }
    }
    rects
}

fn union(a: &InclusiveRectangle, b: &InclusiveRectangle) -> InclusiveRectangle {
    InclusiveRectangle {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

/// A frame for the page: the server's mouse pointer, [3, what, w, h, x, y,
/// RGBA rows] (little-endian u16s). What: 0 the standard arrow, 1 none (the
/// server hid it), 2 the picture that follows, whose point (x, y) is the tip.
fn pointer_frame(pointer: ServerPointer<'_>) -> Vec<u8> {
    let mut f = vec![POINTER_FRAME];
    match pointer {
        ServerPointer::Picture(p)
            if p.width > 0 && p.height > 0 && p.bitmap_data.len() >= usize::from(p.width) * usize::from(p.height) * 4 =>
        {
            f.push(2);
            for v in [p.width, p.height, p.hotspot_x, p.hotspot_y] {
                f.extend_from_slice(&v.to_le_bytes());
            }
            f.extend_from_slice(&p.bitmap_data[..usize::from(p.width) * usize::from(p.height) * 4]);
        }
        ServerPointer::Hidden => {
            f.push(1);
            f.extend([0; 8]);
        }
        // A picture that can't be read is the standard arrow too.
        _ => {
            f.push(0);
            f.extend([0; 8]);
        }
    }
    f
}

const POINTER_FRAME: u8 = 3;

/// What the server says its pointer looks like.
enum ServerPointer<'a> {
    Standard,
    Hidden,
    Picture(&'a DecodedPointer),
}

/// A key from the page: set 1, bit 0x100 for an extended (E0) key.
fn scancode(code: u16) -> Scancode {
    Scancode::from_u8(code & 0x100 != 0, (code & 0xff) as u8)
}

const END: Scancode = Scancode::from_u8(true, 0x4f);
const DELETE: Scancode = Scancode::from_u8(true, 0x53);

/// The modifiers and the lock keys: a held one's repeats change nothing on
/// the server, so they aren't sent.
fn repeat_changes_nothing(sc: Scancode) -> bool {
    matches!(sc.as_u8(), (false, 0x1d | 0x2a | 0x36 | 0x38 | 0x3a | 0x45 | 0x46) | (true, 0x1d | 0x38 | 0x5b | 0x5c))
}

/// What the session's keyboard keeps from one batch of input to the next.
#[derive(Default)]
struct Keys {
    /// The End key that is down went to the server as Delete (Ctrl+Alt+End).
    end_is_delete: bool,
}

/// The page's input as the server gets it, in order.
/// - A key that is down already (this device repeats a held key) goes down
///   again, without going up first. IronRDP's `Database` lets it go first,
///   so a held Shift was many presses, and Windows took five of them for its
///   Sticky Keys shortcut. A modifier's or a lock key's repeat isn't sent.
/// - Ctrl+Alt+End is Ctrl+Alt+Del, as in Windows' own client: this device
///   keeps Ctrl+Alt+Del for itself.
/// - A release-all (the tab lost the keys) lets go of what was down before
///   it, not of a key pressed after it in the same batch.
fn to_server(db: &mut Database, keys: &mut Keys, events: Vec<InputEvent>) -> Vec<FastPathInputEvent> {
    let mut fast = Vec::new();
    for e in events {
        match e {
            InputEvent::ReleaseAll => {
                fast.extend(db.release_all());
                keys.end_is_delete = false;
            }
            InputEvent::Sync { num, caps, scroll } => {
                let mut locks = SynchronizeFlags::empty();
                locks.set(SynchronizeFlags::NUM_LOCK, num);
                locks.set(SynchronizeFlags::CAPS_LOCK, caps);
                locks.set(SynchronizeFlags::SCROLL_LOCK, scroll);
                fast.push(FastPathInputEvent::SyncEvent(locks));
            }
            InputEvent::Key { code, down } => {
                let mut sc = scancode(code);
                if sc == END {
                    let held = |code| db.is_key_pressed(Scancode::from_u8(false, code)) || db.is_key_pressed(Scancode::from_u8(true, code));
                    // Not an End that was down before Ctrl and Alt: that one
                    // is let go as End.
                    if down && !keys.end_is_delete && !db.is_key_pressed(END) && held(0x1d) && held(0x38) {
                        keys.end_is_delete = true;
                    }
                    if keys.end_is_delete {
                        sc = DELETE;
                        keys.end_is_delete = down;
                    }
                }
                if down && db.is_key_pressed(sc) {
                    if !repeat_changes_nothing(sc) {
                        let (extended, code) = sc.as_u8();
                        fast.push(FastPathInputEvent::KeyboardEvent(if extended { KeyboardFlags::EXTENDED } else { KeyboardFlags::empty() }, code));
                    }
                } else {
                    fast.extend(db.apply([if down { Operation::KeyPressed(sc) } else { Operation::KeyReleased(sc) }]).into_vec());
                }
            }
            other => fast.extend(db.apply(operations(vec![other])).into_vec()),
        }
    }
    fast
}

fn operations(events: Vec<InputEvent>) -> Vec<Operation> {
    let mut ops = Vec::new();
    for e in events {
        match e {
            InputEvent::Key { code, down } => {
                let sc = scancode(code);
                ops.push(if down { Operation::KeyPressed(sc) } else { Operation::KeyReleased(sc) });
            }
            InputEvent::Text { ch, down } => {
                for c in ch.chars() {
                    ops.push(if down { Operation::UnicodeKeyPressed(c) } else { Operation::UnicodeKeyReleased(c) });
                }
            }
            InputEvent::Move { x, y } => ops.push(Operation::MouseMove(MousePosition { x, y })),
            InputEvent::Button { b, down } => {
                let button = match b {
                    0 => MouseButton::Left,
                    1 => MouseButton::Middle,
                    2 => MouseButton::Right,
                    3 => MouseButton::X1,
                    4 => MouseButton::X2,
                    _ => continue,
                };
                ops.push(if down { Operation::MouseButtonPressed(button) } else { Operation::MouseButtonReleased(button) });
            }
            InputEvent::Wheel { vertical, units } => {
                ops.push(Operation::WheelRotations(WheelRotations { is_vertical: vertical, rotation_units: units }))
            }
            // The caller does these (`to_server`): a release-all from the
            // database's own list of what's down, a sync isn't an operation.
            InputEvent::ReleaseAll | InputEvent::Sync { .. } => {}
        }
    }
    ops
}

/// Connects over `stream` (a TCP socket, or a channel through an SSH
/// server), logs in, and runs the session until it ends or `Cmd::Close`.
/// `verify_cert` gets the server's certificate (DER) before any password is
/// sent and says whether to go on. `connected` runs once the desktop is
/// there, told whether the login was NLA (then the server took the password;
/// without NLA it shows its own login screen whatever was sent); `frame`
/// sends one frame to the page and says whether the page is still
/// listening; `remote_copy` is told when the user copies on the server
/// (with the clipboard shared), and given the copy's text once it is here
/// (none: it has no text, an image or files), `remote_files` what becomes of the files the
/// user copied there (with `Login::files_dir`); `link` gets how the link is
/// doing, every `LINK_EVERY` once the desktop is there. Returns why the
/// session ended.
#[allow(clippy::too_many_arguments)]
pub async fn run<S, V, VF>(
    stream: S,
    client_addr: SocketAddr,
    mut login: Login,
    verify_cert: V,
    connected: impl FnOnce(u16, u16, bool),
    notice: impl Fn(&str),
    frame: impl Fn(Vec<u8>) -> bool,
    remote_copy: impl Fn(Option<String>),
    remote_files: impl Fn(Note),
    link: impl Fn(LinkStats),
    flow: Arc<crate::screen_flow::Flow>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
) -> Result<String, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
    V: FnOnce(Vec<u8>) -> VF,
    VF: std::future::Future<Output = bool>,
{
    let host = login.host.clone();
    let traffic = Arc::new(Traffic::default());
    let mut framed = TokioFramed::new(Counted::new(stream, Arc::clone(&traffic)));
    let drdynvc = DrdynvcClient::new().with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())));
    let mut connector = ClientConnector::new(connector_config(&login), client_addr).with_static_channel(drdynvc);
    // The shared clipboard is a channel of its own, only there when it's wanted.
    let mut clip_events = None;
    let mut clip_says = None;
    let mut file_clip = None;
    if login.clipboard {
        let (tx, rx) = mpsc::unbounded_channel();
        clip_says = Some(tx.clone());
        let files = login.files_dir.is_some();
        connector = connector.with_static_channel(CliprdrClient::new(Box::new(ClipBridge { events: tx, files })));
        clip_events = Some(rx);
        file_clip = login.files_dir.take().map(FileClip::new);
    }
    // Files shared with the server: a channel of its own too.
    let mut drive_ready = None;
    let mut drive_load = None;
    if let Some(drive) = login.drive.take() {
        connector = connector.with_static_channel(drive.channel);
        drive_ready = Some(drive.ready);
        drive_load = Some(drive.load);
    }
    let allow_no_nla = login.allow_no_nla;
    drop(login);

    let should_upgrade = tokio::time::timeout(STEP_TIMEOUT, ironrdp_tokio::connect_begin(&mut framed, &mut connector))
        .await
        .map_err(|_| "The RDP server didn't answer within 30 seconds".to_string())?
        .map_err(|e| format!("The RDP server didn't answer as one: {}", with_causes(&e)))?;
    // How the server wants the login done is known now, before TLS and before
    // anything secret goes out: NLA, or the user's say-so, or no login at all.
    let nla = match &connector.state {
        ClientConnectorState::EnhancedSecurityUpgrade { selected_protocol } => {
            nla_gate(*selected_protocol, allow_no_nla)?;
            let nla = selected_protocol.intersects(SecurityProtocol::HYBRID | SecurityProtocol::HYBRID_EX);
            if !nla {
                notice("This server doesn't use NLA; the password goes inside TLS only (allowed for this server).");
            }
            nla
        }
        _ => return Err("The RDP server picked a way of logging in that this client doesn't offer".into()),
    };
    let (plain, leftover) = framed.into_inner();
    // A server sends nothing here: it waits for TLS. Bytes that came now
    // would be read as if they came inside TLS, from whoever holds the
    // certificate, while anyone on the way can have put them in.
    if !leftover.is_empty() {
        return Err("The RDP server sent data before TLS began, so the connection was dropped.".into());
    }

    // TLS, then the certificate check, before anything secret is sent.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinLater(provider)))
        .with_no_client_auth();
    // CredSSP doesn't work over a resumed session.
    tls_config.resumption = rustls::client::Resumption::disabled();
    let server_name = rustls::pki_types::ServerName::try_from(host.clone())
        .unwrap_or_else(|_| rustls::pki_types::ServerName::try_from("rdp-server").expect("a valid name"));
    let tls = tokio::time::timeout(STEP_TIMEOUT, tokio_rustls::TlsConnector::from(Arc::new(tls_config)).connect(server_name, plain))
        .await
        .map_err(|_| "TLS with the RDP server didn't finish within 30 seconds".to_string())?
        .map_err(|e| format!("TLS with the RDP server failed: {e}"))?;
    let cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.as_ref().to_vec())
        .ok_or("The RDP server sent no certificate")?;
    let public_key = {
        use x509_cert::der::Decode as _;
        let parsed = x509_cert::Certificate::from_der(&cert).map_err(|e| format!("The RDP server's certificate can't be read: {e}"))?;
        parsed
            .tbs_certificate()
            .subject_public_key_info()
            .subject_public_key
            .as_bytes()
            .ok_or("The RDP server's certificate has no usable key")?
            .to_vec()
    };
    if !verify_cert(cert).await {
        return Err("The RDP server's certificate wasn't accepted".into());
    }
    // The tab was closed, disconnected or opened again meanwhile (its sender
    // is gone): no login for nobody. Queued input and resizes stay queued.
    if cmds.is_closed() {
        return Ok("closed".into());
    }

    let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = TokioFramed::new(tls);
    let result = tokio::time::timeout(
        STEP_TIMEOUT,
        ironrdp_tokio::connect_finalize(upgraded, connector, &mut framed, &mut NoNetwork, host.clone().into(), public_key, None),
    )
    .await
    .map_err(|_| "Logging in to the RDP server didn't finish within 30 seconds".to_string())?
    .map_err(|e| login_error(&with_causes(&e)))?;

    let size = result.desktop_size;
    desktop_fits(size.width, size.height)?;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
    // What the server lets the client ask of the picture: to draw a part of it
    // again (the link's probe), and to stop and start sending it (a hidden tab).
    let mut can_measure = result.refresh_rect_support;
    let mut can_pause = result.suppress_output_support;
    let activation_factory = result.activation_factory;
    let mut intake = Intake {
        io_channel: result.io_channel_id,
        message_channel: result.message_channel_id,
        dynamic_channel: result.static_channels.get_channel_id_by_type::<DrdynvcClient>(),
        clipboard: result.static_channels.get_channel_id_by_type::<CliprdrClient>().zip(clip_says),
        ..Intake::default()
    };
    let mut stage: ActiveStage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    if !frame(size_frame(size.width, size.height)) {
        return Ok("closed".into());
    }
    connected(size.width, size.height, nla);

    let (mut reader, mut writer) = split_tokio_framed(framed);
    let mut db = Database::new();
    let mut key_state = Keys::default();
    // The server's pointer as last sent to the page, sent again when the page
    // starts over (`Cmd::Redraw`).
    let mut pointer: Option<Vec<u8>> = None;
    let mut dirty: Vec<InclusiveRectangle> = Vec::new();
    let mut tick = tokio::time::interval(FRAME_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut drive_tick = tokio::time::interval(DRIVE_POLL);
    drive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut clip_tick = tokio::time::interval(CLIP_TIMEOUTS_EVERY);
    clip_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The shared clipboard: this side's text (offered to the server only once
    // the user pastes it there), what the server's copies were asked for (one
    // answer comes for each, in order), and the paste keys held back until the
    // server has the text or the files.
    let mut local_text: Option<Zeroizing<String>> = None;
    let mut asked: VecDeque<AskedFor> = VecDeque::new();
    let mut held_paste = HeldPastes::default();
    // The server's reads of this device's files, each on a thread of its own:
    // a slow disk (a network share, a disk that has to spin up) would
    // otherwise hold up the loop, and with it the picture and the keyboard.
    let (read_tx, mut file_reads) = tokio::sync::mpsc::channel::<rdp_files::Served>(SERVE_JOBS);
    // This side's list of what it offers replaces what the server's clipboard
    // holds, the first one (nothing) too. A copy the server tells of before
    // it answered the list was made before, and is gone: it is passed over.
    let mut clip_ready = false;
    // The server's copies reach the tab at most every COPY_EVERY, the latest
    // one winning, and what goes wrong with them is said once: a small PDU from
    // the server is enough for either, and neither is under the frames' flow control.
    // A copy is told at once, and its text (if any) once it is here.
    let mut copies: Copies<Option<String>> = Copies::default();
    let mut copy_tick = tokio::time::interval(COPY_EVERY);
    copy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut said_clip_failed, mut said_too_long, mut said_list_unread) = (false, false, false);
    let once = |said: &mut bool, msg: &str| {
        if !std::mem::replace(said, true) {
            notice(msg);
        }
    };
    // The link: a probe now and then, the bytes since the last look, and
    // whether the picture is paused (the tab isn't shown).
    let mut link_tick = tokio::time::interval(LINK_EVERY);
    link_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut probe = Probe::default();
    probe.whole_picture();
    let mut meter = Meter::new(traffic);
    let mut paused = false;
    let mut said_no_pause = false;
    // A size asked for while the picture was paused (a server may refuse to
    // resize then: xrdp does), sent when it is back; and when one last went out.
    let mut resize_later: Option<(u16, u16)> = None;
    let mut resized_at: Option<tokio::time::Instant> = None;
    // Channel data (files, clipboard) that came while the desktop restarted:
    // the session takes it first, in order.
    let mut replay: VecDeque<Vec<u8>> = VecDeque::new();
    // The desktop's size after a restart: a server can go through them as fast
    // as it can send a few KB (see PageSize).
    let mut page_size = PageSize::told((size.width, size.height));

    loop {
        let paste_due = held_paste.due();
        // A disk that hangs, with the server asking on: nothing more is read from
        // the server for now. The keyboard and Close go on (see `Load::full`).
        let files_behind = drive_load.as_ref().is_some_and(|load| load.full());
        let outputs = if let Some(pdu) = replay.pop_front() {
            if intake.pass(Action::X224, &pdu)? {
                stage.process(&mut image, Action::X224, &pdu).map_err(|e| format!("RDP: {e}"))?
            } else {
                settle(&mut stage, &mut intake)
            }
        } else {
            tokio::select! {
                Some(event) = next_clip_event(&mut clip_events) => match event {
                    ClipEvent::FormatListWanted => {
                        let offered = match file_clip.as_mut().and_then(|fc| fc.offer_again(&mut stage, &notice, &remote_files)) {
                            Some(outputs) => Ok(outputs),
                            None => offer_text(&mut stage, local_text.is_some()),
                        };
                        // Not sent: nothing replaces the server's clipboard.
                        clip_ready = offered.is_err();
                        offered.unwrap_or_else(|e| {
                            once(&mut said_clip_failed, &e);
                            Vec::new()
                        })
                    }
                    ClipEvent::Caps(caps) => {
                        if let Some(fc) = &mut file_clip {
                            fc.caps = caps;
                        }
                        Vec::new()
                    }
                    // The server has the text or the files: the held-back paste
                    // key goes now. Refused, it would paste what the server had
                    // before: it doesn't.
                    ClipEvent::Offered(taken) => {
                        clip_ready = true;
                        let files = file_clip.as_ref().is_some_and(|fc| fc.offered.is_some());
                        if !taken {
                            if let Some(fc) = &mut file_clip {
                                fc.withdraw();
                            }
                        }
                        match held_paste.take() {
                            Some(keys) if taken => press_paste(keys, &mut db, &mut stage, &mut image)?,
                            Some(_) => {
                                notice(if files {
                                    "The server didn't take this device's files, so nothing was pasted."
                                } else {
                                    "The server didn't take this device's text, so nothing was pasted."
                                });
                                Vec::new()
                            }
                            None => Vec::new(),
                        }
                    }
                    ClipEvent::RemoteCopy { .. } if !clip_ready => Vec::new(),
                    // Files go before text: a copy that has both is mostly
                    // files with their names as text. The tab hears of any
                    // copy at once (an image too): its paste key then needs
                    // nothing from this device (see util/rdpClipboard.ts).
                    ClipEvent::RemoteCopy { text, files } => {
                        copies.due = Some(None);
                        if let Some(fc) = &mut file_clip {
                            fc.outdated(&remote_files);
                        }
                        let files = files.filter(|_| file_clip.as_ref().is_some_and(FileClip::can_files));
                        let ask = match (files, text) {
                            (Some(format), _) => Some((format, AskedFor::Files)),
                            (None, Some(format)) => Some((format, AskedFor::Text(format))),
                            (None, None) => None,
                        };
                        match ask {
                            Some((format, what)) => match clip_step(&mut stage, |c| c.initiate_paste(format)) {
                                Ok(outputs) => {
                                    asked.push_back(what);
                                    outputs
                                }
                                Err(e) => {
                                    once(&mut said_clip_failed, &e);
                                    Vec::new()
                                }
                            },
                            None => Vec::new(),
                        }
                    }
                    ClipEvent::RemoteText(None) => {
                        asked.pop_front();
                        Vec::new()
                    }
                    ClipEvent::RemoteTooLong(bytes) => {
                        match asked.pop_front() {
                            Some(AskedFor::Files) => once(&mut said_list_unread, LIST_UNREAD),
                            _ => once(&mut said_too_long, &format!("The server's copy is too long to bring over ({bytes} bytes; the most is {MAX_CLIP_CHARS} characters).")),
                        }
                        Vec::new()
                    }
                    // Its failed answer comes next, in its place.
                    ClipEvent::ChannelTooLong(bytes) => {
                        let msg = match asked.front() {
                            Some(AskedFor::Files) => format!("The server copied more files than are brought over at once (the most is {} files and folders).", rdp_files::MAX_FILES),
                            _ => format!("The server's copy is too long to bring over ({bytes} bytes; the most is {MAX_CLIP_CHARS} characters)."),
                        };
                        once(&mut said_too_long, &msg);
                        Vec::new()
                    }
                    ClipEvent::RemoteFiles(list, lock) => {
                        asked.pop_front();
                        match &mut file_clip {
                            // An older copy's, with a newer one on its way: passed over.
                            Some(fc) if asked.is_empty() => fc.listed(&mut stage, &list, lock, &notice, &remote_files),
                            _ => Vec::new(),
                        }
                    }
                    ClipEvent::FileData(stream, data) => match &mut file_clip {
                        Some(fc) => fc.answered(&mut stage, stream, data.as_deref(), &notice, &remote_files),
                        None => Vec::new(),
                    },
                    ClipEvent::FileWanted(request) => {
                        let answer = match &mut file_clip {
                            Some(fc) => fc.serve.answer(&request),
                            None => rdp_files::Answer::Now(FileContentsResponse::new_error(request.stream_id)),
                        };
                        let response = match answer {
                            rdp_files::Answer::Now(response) => Some(response),
                            // Read on a thread of its own, with a seat in the
                            // line back to the loop taken first: a server that
                            // asks for more at once than it waits for would
                            // otherwise have this device start a thread and a
                            // buffer (16 MB at most) for each request.
                            rdp_files::Answer::Job(job) => match read_tx.clone().try_reserve_owned() {
                                Ok(seat) => {
                                    tokio::task::spawn_blocking(move || {
                                        seat.send(job.run());
                                    });
                                    None
                                }
                                // The server hears that this one failed, and
                                // asks for it again.
                                Err(_) => Some(FileContentsResponse::new_error(request.stream_id)),
                            },
                        };
                        match response {
                            Some(response) => clip_step(&mut stage, |c| c.submit_file_contents(response)).unwrap_or_else(|e| {
                                once(&mut said_clip_failed, &e);
                                Vec::new()
                            }),
                            None => Vec::new(),
                        }
                    }
                    ClipEvent::Lock(id) => {
                        if let Some(fc) = &mut file_clip {
                            fc.serve.lock(id);
                        }
                        Vec::new()
                    }
                    ClipEvent::Unlock(id) => {
                        if let Some(fc) = &mut file_clip {
                            fc.serve.unlock(id);
                        }
                        Vec::new()
                    }
                    ClipEvent::Wanted(format) => {
                        let response = match local_text.as_deref() {
                            Some(text) if format == ClipboardFormatId::CF_UNICODETEXT => FormatDataResponse::new_unicode_string(text),
                            Some(text) if format == ClipboardFormatId::CF_TEXT => FormatDataResponse::new_string(text),
                            _ => FormatDataResponse::new_error(),
                        }
                        .into_owned();
                        clip_step(&mut stage, |c| c.submit_format_data(response)).unwrap_or_else(|e| {
                            once(&mut said_clip_failed, &e);
                            Vec::new()
                        })
                    }
                    ClipEvent::RemoteText(Some(data)) => {
                        match asked.pop_front() {
                            // An older copy's, with a newer one on its way: passed over.
                            _ if !asked.is_empty() => {}
                            Some(AskedFor::Files) => once(&mut said_list_unread, LIST_UNREAD),
                            asked_for => {
                                let format = match asked_for {
                                    Some(AskedFor::Text(format)) => format,
                                    _ => ClipboardFormatId::CF_UNICODETEXT,
                                };
                                match decode_clip_text(format, &data) {
                                    Ok(text) if !text.is_empty() => copies.due = Some(Some(text)),
                                    Ok(_) => {}
                                    Err(e) => once(&mut said_too_long, &e),
                                }
                            }
                        }
                        Vec::new()
                    }
                },
                // A read of one of this device's files has finished: its answer
                // goes to the server, and the file it kept open goes back to
                // `Serve` for the next part of it.
                Some(served) = file_reads.recv() => {
                    let response = match &mut file_clip {
                        Some(fc) => fc.serve.served(served),
                        None => served.answer(),
                    };
                    clip_step(&mut stage, |c| c.submit_file_contents(response)).unwrap_or_else(|e| {
                        once(&mut said_clip_failed, &e);
                        Vec::new()
                    })
                }
                // Requests the server doesn't answer, and locks no longer in
                // use, are let go.
                _ = clip_tick.tick(), if file_clip.is_some() => {
                    if let Some(fc) = &mut file_clip {
                        fc.serve.tick();
                    }
                    clip_step(&mut stage, |c| c.drive_timeouts()).unwrap_or_else(|e| {
                        once(&mut said_clip_failed, &e);
                        Vec::new()
                    })
                }
                _ = copy_tick.tick(), if copies.due.is_some() => {
                    if let Some(copy) = copies.take(std::time::Instant::now()) {
                        remote_copy(copy);
                    }
                    Vec::new()
                }
                // The shared files have answers (they are read and written on a
                // thread of their own) or have caught up, or it is time to look
                // for what they finished later: a lock granted, a change in a
                // folder the server watches.
                _ = next_drive_answers(&drive_ready, &mut drive_tick) => drive_deferred(&mut stage).unwrap_or_else(|e| {
                    notice(&e);
                    Vec::new()
                }),
                // How the link is doing, for the tab: the bytes since the last
                // look, the round trip, and a new probe unless one is still out
                // (a paused server draws nothing, so it isn't asked then).
                _ = link_tick.tick() => {
                    link(LinkStats { can_measure, can_pause, paused, ..meter.look(probe.rtt(), probe.out) });
                    // An answer that comes in the middle of a restart of the
                    // desktop is passed over there (see DeactivateAll); just
                    // after a resize, the server isn't asked at all.
                    let settling = resized_at.is_some_and(|at| at.elapsed() < RESIZE_SETTLE);
                    if can_measure && !paused && !settling && probe.out.is_none() {
                        let ask = share_data(&stage, ShareDataPdu::RefreshRectangle(RefreshRectanglePdu { areas_to_refresh: vec![probe_rect()] }))?;
                        writer.write_all(&ask).await.map_err(link_ended)?;
                        probe.out = Some(tokio::time::Instant::now());
                    }
                    Vec::new()
                }
                // The server didn't say it has the text in time: the key goes anyway.
                _ = sleep_until_due(paste_due), if paste_due.is_some() => {
                    let keys = held_paste.take().unwrap_or(PasteKeys::None);
                    press_paste(keys, &mut db, &mut stage, &mut image)?
                }
                pdu = reader.read_pdu(), if !files_behind => {
                    let (action, payload) = pdu.map_err(link_ended)?;
                    if intake.pass(action, &payload)? {
                        stage.process(&mut image, action, &payload).map_err(|e| format!("RDP: {e}"))?
                    } else {
                        settle(&mut stage, &mut intake)
                    }
                }
                cmd = cmds.recv() => match cmd {
                    None | Some(Cmd::Close) => {
                        if let Ok(outs) = stage.graceful_shutdown() {
                            for o in outs {
                                if let ActiveStageOutput::ResponseFrame(b) = o {
                                    let _ = writer.write_all(&b).await;
                                }
                            }
                        }
                        return Ok("closed".into());
                    }
                    Some(Cmd::Input(events)) => {
                        let fast = to_server(&mut db, &mut key_state, events);
                        stage.process_fastpath_input(&mut image, &fast).map_err(|e| format!("RDP: {e}"))?
                    }
                    Some(Cmd::PasteFiles(list, files, keys)) => {
                        let offered = match &mut file_clip {
                            Some(fc) => fc.offer(&mut stage, list, files, &notice, &remote_files),
                            None => Err("Files can't go through the clipboard in this session.".into()),
                        };
                        // As with text: the key goes once the server has the files,
                        // and when they can't go, at once on its own.
                        let (outputs, wait) = match offered {
                            Ok(outputs) => {
                                local_text = None;
                                (outputs, PASTE_WAIT)
                            }
                            Err(e) => {
                                notice(&e);
                                (Vec::new(), Duration::ZERO)
                            }
                        };
                        held_paste.hold(keys, tokio::time::Instant::now() + wait);
                        outputs
                    }
                    Some(Cmd::FetchFiles(set)) => match &mut file_clip {
                        Some(fc) => fc.bring(&mut stage, set, &notice, &remote_files),
                        None => Vec::new(),
                    },
                    Some(Cmd::StopFiles(set)) => {
                        if let Some(fc) = &mut file_clip {
                            fc.stop(set, &remote_files);
                        }
                        Vec::new()
                    }
                    Some(Cmd::Paste(text, keys)) => {
                        local_text = Some(text);
                        if let Some(fc) = &mut file_clip {
                            fc.withdraw();
                        }
                        held_paste.hold(keys, tokio::time::Instant::now() + PASTE_WAIT);
                        offer_text(&mut stage, true).unwrap_or_else(|e| {
                            notice(&e);
                            Vec::new()
                        })
                    }
                    Some(Cmd::PasteKey(keys)) => press_paste(keys, &mut db, &mut stage, &mut image)?,
                    Some(Cmd::Resize(w, h)) => {
                        let (w, h) = clamp_size(w, h);
                        if paused {
                            resize_later = Some((w, h));
                        } else if u32::from(w) != u32::from(image.width()) || u32::from(h) != u32::from(image.height()) {
                            if let Some(Ok(bytes)) = stage.encode_resize(u32::from(w), u32::from(h), None, None) {
                                writer.write_all(&bytes).await.map_err(link_ended)?;
                                resized_at = Some(tokio::time::Instant::now());
                            }
                        }
                        Vec::new()
                    }
                    // Paused: the server stops sending the picture. Shown again: it
                    // sends all of it, as it is now.
                    Some(Cmd::Shown(shown)) if shown == paused => {
                        if can_pause {
                            let desktop_rect = shown.then(|| InclusiveRectangle {
                                left: 0,
                                top: 0,
                                right: image.width().saturating_sub(1),
                                bottom: image.height().saturating_sub(1),
                            });
                            let bytes = share_data(&stage, ShareDataPdu::SuppressOutput(SuppressOutputPdu { desktop_rect }))?;
                            writer.write_all(&bytes).await.map_err(link_ended)?;
                            paused = !shown;
                            // Paused, a probe out isn't answered; shown, the whole picture comes first.
                            if shown {
                                probe.whole_picture();
                            } else {
                                probe.out = None;
                            }
                            // The size asked for meanwhile.
                            if let Some((w, h)) = resize_later.take().filter(|_| shown) {
                                if u32::from(w) != u32::from(image.width()) || u32::from(h) != u32::from(image.height()) {
                                    if let Some(Ok(bytes)) = stage.encode_resize(u32::from(w), u32::from(h), None, None) {
                                        writer.write_all(&bytes).await.map_err(link_ended)?;
                                        resized_at = Some(tokio::time::Instant::now());
                                    }
                                }
                            }
                        } else if !shown && !said_no_pause {
                            said_no_pause = true;
                            notice("This server can't pause the picture while the tab is hidden: it keeps sending it.");
                        }
                        Vec::new()
                    }
                    Some(Cmd::Shown(_)) => Vec::new(),
                    // The picture as it is here, not asked of the server: the size, then all of it.
                    Some(Cmd::Redraw) => {
                        page_size.anew((image.width(), image.height()));
                        dirty.clear();
                        dirty.push(InclusiveRectangle {
                            left: 0,
                            top: 0,
                            right: image.width().saturating_sub(1),
                            bottom: image.height().saturating_sub(1),
                        });
                        if let Some(p) = &pointer {
                            if !frame(p.clone()) {
                                return Ok("closed".into());
                            }
                        }
                        Vec::new()
                    }
                },
                // While the page is far behind on what it was sent, what changes
                // waits here as one rectangle at most (see screen_flow.rs).
                _ = tick.tick(), if (!dirty.is_empty() || page_size.waiting()) && flow.has_room() => {
                    // The size first: the frames below are drawn on it.
                    if let Some((w, h)) = page_size.next() {
                        if !frame(size_frame(w, h)) {
                            return Ok("closed".into());
                        }
                    }
                    let rects = tidy(std::mem::take(&mut dirty), u64::from(image.width()) * u64::from(image.height()));
                    for r in &rects {
                        if let Some(f) = rect_frame(&image, r) {
                            if !frame(f) {
                                return Ok("closed".into());
                            }
                        }
                    }
                    Vec::new()
                }
                // The page has caught up: what it is owed goes now, not with the
                // next thing the server says.
                _ = flow.room(), if (!dirty.is_empty() || page_size.waiting()) && !flow.has_room() => Vec::new(),
            }
        };

        for out in outputs {
            match out {
                ActiveStageOutput::ResponseFrame(bytes) => {
                    writer.write_all(&bytes).await.map_err(link_ended)?;
                }
                ActiveStageOutput::GraphicsUpdate(rect) => {
                    // The probe's corner drawn again: the server answered.
                    if probe.out.is_some() && overlaps(&rect, &probe_rect()) {
                        probe.answered(tokio::time::Instant::now());
                    }
                    if dirty.len() >= MAX_RECTS {
                        let all = dirty.iter().fold(rect.clone(), |acc, r| union(&acc, r));
                        dirty.clear();
                        dirty.push(all);
                    } else {
                        dirty.push(rect);
                    }
                }
                ActiveStageOutput::Terminate(reason) => return Ok(format!("{reason}")),
                // The pointer's shape over what is under it (a resize arrow on
                // a window's edge, the I-beam over text). Where the server puts
                // it isn't followed: the page can't move this device's pointer.
                ActiveStageOutput::PointerDefault | ActiveStageOutput::PointerHidden | ActiveStageOutput::PointerBitmap(_) => {
                    let f = pointer_frame(match &out {
                        ActiveStageOutput::PointerHidden => ServerPointer::Hidden,
                        ActiveStageOutput::PointerBitmap(p) => ServerPointer::Picture(p.as_ref()),
                        _ => ServerPointer::Standard,
                    });
                    if pointer.as_ref() != Some(&f) {
                        if !frame(f.clone()) {
                            return Ok("closed".into());
                        }
                        pointer = Some(f);
                    }
                }
                ActiveStageOutput::DeactivateAll => {
                    // The server starts the desktop over (a new size, mostly):
                    // the deactivation-reactivation sequence, then a new image.
                    // A probe out now would time the restart, not the link.
                    probe.whole_picture();
                    let mut activation = activation_factory.create();
                    let mut buf = WriteBuf::new();
                    // A server that starts the desktop over and then says nothing
                    // would hold this loop for good, deaf to Close.
                    let restarted_at = tokio::time::Instant::now();
                    let deadline = restarted_at + STEP_TIMEOUT;
                    let mut held = 0;
                    loop {
                        buf.clear();
                        let step = if activation.next_pdu_hint().is_some() {
                            let (action, pdu) = loop {
                                tokio::select! {
                                    read = reader.read_pdu() => break read.map_err(link_ended)?,
                                    // The tab still hears how the link is doing (a link that
                                    // stops in the middle of a restart isn't "fine" for 30 s).
                                    _ = link_tick.tick() => link(LinkStats { can_measure, can_pause, paused, ..meter.look(probe.rtt(), Some(restarted_at)) }),
                                    () = tokio::time::sleep_until(deadline) => {
                                        return Err("RDP: the server stopped answering while it restarted the desktop".into());
                                    }
                                }
                            };
                            // What the server still sends for the old desktop (a
                            // picture, the probe's answer) isn't part of the restart:
                            // the new desktop is drawn whole after it.
                            if action == Action::FastPath {
                                continue;
                            }
                            if let Ok(data) = decode_send_data_indication(&pdu) {
                                // Nor is a channel's (files, clipboard): it waits for the session.
                                if data.channel_id != activation.io_channel_id() {
                                    hold_for_later(&mut replay, &mut held, &pdu)?;
                                    continue;
                                }
                                // Nor what the restart doesn't take of the session's own channel.
                                if let Ok(ShareControlCtx { pdu: ShareControlPdu::Data(header), .. }) = decode_share_control(data) {
                                    if !restart_takes(&header.share_data_pdu) {
                                        continue;
                                    }
                                }
                            }
                            activation.step(&pdu, reader.last_read_at(), &mut buf)
                        } else {
                            activation.step_no_input(&mut buf)
                        };
                        let written = step.map_err(|e| format!("RDP: {e}"))?;
                        if written.size().is_some() {
                            writer.write_all(buf.filled()).await.map_err(link_ended)?;
                        }
                        if let ConnectionActivationState::Finalized {
                            desktop_size,
                            share_id,
                            enable_server_pointer,
                            pointer_software_rendering,
                            static_channel_chunk_size,
                            refresh_rect_support,
                            suppress_output_support,
                            ..
                        } = activation.connection_activation_state()
                        {
                            desktop_fits(desktop_size.width, desktop_size.height)?;
                            image = DecodedImage::new(PixelFormat::RgbA32, desktop_size.width, desktop_size.height);
                            dirty.clear();
                            if !stage.reactivate(
                                activation.io_channel_id(),
                                activation.user_channel_id(),
                                share_id,
                                enable_server_pointer,
                                pointer_software_rendering,
                                static_channel_chunk_size,
                            ) {
                                return Err("RDP: the server started over with settings this client can't use".into());
                            }
                            page_size.set((desktop_size.width, desktop_size.height));
                            can_measure = refresh_rect_support;
                            can_pause = suppress_output_support;
                            // Paused before the restart: paused again (the restart
                            // started the picture over); a server that can't any
                            // more just sends it.
                            if paused {
                                paused = false;
                                if can_pause {
                                    let bytes = share_data(&stage, ShareDataPdu::SuppressOutput(SuppressOutputPdu { desktop_rect: None }))?;
                                    writer.write_all(&bytes).await.map_err(link_ended)?;
                                    paused = true;
                                }
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// An error and what caused it, as far down as it goes. IronRDP's own text for
/// a refused NLA login is just "[CredSSP] CredSSP": the reason, the status the
/// server answered with (STATUS_LOGON_FAILURE, say), is in what caused it.
fn with_causes(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        text.push_str(": ");
        text.push_str(&c.to_string());
        cause = c.source();
    }
    text
}

/// The Windows statuses a refused NLA login comes with, in words a person can
/// act on. The tab asks for the password again on "didn't accept the user name
/// or password" (RdpSessionView.tsx, PASSWORD_REFUSED); a wrong password or user
/// name says so, as Windows itself does without telling which.
const LOGON_STATUSES: &[(&str, &str)] = &[
    ("STATUS_LOGON_FAILURE", "The RDP server didn't accept the user name or password"),
    ("STATUS_WRONG_PASSWORD", "The RDP server didn't accept the user name or password"),
    ("STATUS_NO_SUCH_USER", "The RDP server didn't accept the user name or password"),
    ("STATUS_PASSWORD_EXPIRED", "The account's password has expired: change it on the server first"),
    ("STATUS_PASSWORD_MUST_CHANGE", "The account must change its password before it logs in: change it on the server first"),
    ("STATUS_ACCOUNT_LOCKED_OUT", "The account is locked out on the RDP server (too many wrong passwords)"),
    ("STATUS_ACCOUNT_DISABLED", "The account is disabled on the RDP server"),
    ("STATUS_ACCOUNT_RESTRICTION", "The account can't log in this way (an empty password, or a rule of the server's)"),
    ("STATUS_INVALID_LOGON_HOURS", "The account isn't allowed to log in at this time"),
    ("STATUS_INVALID_WORKSTATION", "The account isn't allowed to log in from this computer"),
    ("STATUS_LOGON_TYPE_NOT_GRANTED", "The account isn't allowed to log in over Remote Desktop (it isn't in the Remote Desktop Users group)"),
    ("STATUS_LOGON_NOT_GRANTED", "The account isn't allowed to log in over Remote Desktop"),
    ("STATUS_SMARTCARD_LOGON_REQUIRED", "The account has to log in with a smart card"),
    ("STATUS_CTX_LOGON_DISABLED", "Remote Desktop logins are turned off for this account"),
    // After NLA, a server that took the password can still turn the account
    // away (its Early User Authorization Result).
    ("[CredSSP] access denied", "The RDP server took the password but doesn't let this account in over Remote Desktop (the Remote Desktop Users group)"),
];

/// How the tab says a running session's connection ended. A server that just
/// goes away shows up as an unexpected end of the TLS stream, which rustls
/// words with a link to its own manual; that and a cut link get plain words.
fn link_ended(e: std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        UnexpectedEof => "The RDP server closed the connection.".into(),
        ConnectionReset | ConnectionAborted | BrokenPipe | TimedOut => format!("The connection to the RDP server was lost ({e})."),
        _ => format!("The connection to the RDP server ended: {e}"),
    }
}

/// A login failure in words a person can act on, with what the client saw.
fn login_error(e: &str) -> String {
    if let Some((_, words)) = LOGON_STATUSES.iter().find(|(status, _)| e.contains(status)) {
        return format!("{words} ({e})");
    }
    let lower = e.to_lowercase();
    if lower.contains("logon") || lower.contains("credential") || lower.contains("password") || lower.contains("authentication") {
        format!("The RDP server didn't accept the user name or password ({e})")
    } else {
        format!("Couldn't log in to the RDP server: {e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp::pdu::rdp::capability_sets::CodecProperty;

    /// A refused NLA login, as IronRDP gives it: CredSSP, caused by the
    /// server's status. The reason used to be lost ("[CredSSP] CredSSP").
    fn refused(status: connector::sspi::credssp::NStatusCode) -> connector::ConnectorError {
        connector::ConnectorError::new(
            "CredSSP",
            connector::ConnectorErrorKind::Credssp(connector::sspi::Error::new_with_nstatus(
                connector::sspi::ErrorKind::InvalidToken,
                "CredSSP server returned an error status",
                status,
            )),
        )
    }

    #[test]
    fn a_refused_login_says_why() {
        use connector::sspi::credssp::NStatusCode;
        assert_eq!(refused(NStatusCode::LOGON_FAILURE).to_string(), "[CredSSP] CredSSP", "what was shown before");
        let e = login_error(&with_causes(&refused(NStatusCode::LOGON_FAILURE)));
        assert!(e.starts_with("The RDP server didn't accept the user name or password ("), "{e}");
        assert!(e.contains("STATUS_LOGON_FAILURE [0xc000006d]"), "the server's own status stays in: {e}");
        let e = login_error(&with_causes(&refused(NStatusCode::PASSWORD_EXPIRED)));
        assert!(e.starts_with("The account's password has expired"), "{e}");
        let e = login_error(&with_causes(&refused(NStatusCode::ACCOUNT_LOCKED_OUT)));
        assert!(e.starts_with("The account is locked out"), "{e}");
        let e = login_error(&with_causes(&refused(NStatusCode::LOGON_TYPE_NOT_GRANTED)));
        assert!(e.contains("Remote Desktop Users group"), "{e}");
        let e = login_error(&with_causes(&connector::ConnectorError::new("CredSSP", connector::ConnectorErrorKind::AccessDenied)));
        assert!(e.starts_with("The RDP server took the password but doesn't let this account in"), "{e}");
        // A status without words of its own still shows, with what the client saw.
        let e = login_error(&with_causes(&refused(NStatusCode(0xc000_0001))));
        assert!(e.starts_with("Couldn't log in to the RDP server: [CredSSP] CredSSP: InvalidToken"), "{e}");
        assert!(e.contains("0xc0000001"), "{e}");
        // The tab asks for the password again on a wrong password or user name.
        let tab = include_str!("../../src/components/RdpSessionView.tsx");
        assert!(tab.contains("/didn't accept the user name or password/"), "RdpSessionView.tsx: PASSWORD_REFUSED");
        for status in [NStatusCode::LOGON_FAILURE, NStatusCode::WRONG_PASSWORD, NStatusCode::NO_SUCH_USER] {
            assert!(login_error(&with_causes(&refused(status))).contains("didn't accept the user name or password"), "{status}");
        }
    }

    #[test]
    fn a_dropped_link_is_said_in_plain_words() {
        use std::io::{Error, ErrorKind};
        let gone = Error::new(
            ErrorKind::UnexpectedEof,
            "peer closed connection without sending TLS close_notify: https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof",
        );
        assert_eq!(link_ended(gone), "The RDP server closed the connection.");
        assert!(link_ended(Error::from(ErrorKind::ConnectionReset)).starts_with("The connection to the RDP server was lost ("));
        assert_eq!(link_ended(Error::other("boom")), "The connection to the RDP server ended: boom");
    }

    #[test]
    fn domain_forms() {
        assert_eq!(split_domain("CORP\\alice"), ("alice".into(), Some("CORP".into())));
        assert_eq!(split_domain("alice"), ("alice".into(), None));
        assert_eq!(split_domain("alice@corp.example"), ("alice@corp.example".into(), None));
        assert_eq!(split_domain("\\alice"), ("\\alice".into(), None));
    }

    #[test]
    fn a_server_without_nla_is_refused_unless_it_was_allowed() {
        let err = nla_gate(SecurityProtocol::SSL, false).unwrap_err();
        assert!(err.starts_with(NO_NLA), "{err}");
        assert!(err.contains("Nothing was sent"), "{err}");
        // Allowed for this server: the old way, TLS and the password inside it.
        assert!(nla_gate(SecurityProtocol::SSL, true).is_ok());
        // A server that does NLA is never in the way, allowed or not.
        for nla in [SecurityProtocol::HYBRID, SecurityProtocol::HYBRID_EX, SecurityProtocol::SSL | SecurityProtocol::HYBRID] {
            assert!(nla_gate(nla, false).is_ok(), "{nla:?}");
            assert!(nla_gate(nla, true).is_ok(), "{nla:?}");
        }
        // Nothing selected is no NLA either.
        assert!(nla_gate(SecurityProtocol::empty(), false).is_err());
    }

    fn login_with(graphics: Graphics) -> Login {
        Login {
            host: "server".into(),
            username: "user".into(),
            domain: None,
            password: Zeroizing::new("secret".into()),
            width: 1280,
            height: 720,
            allow_no_nla: false,
            graphics,
            clipboard: false,
            files_dir: None,
            drive: None,
            keyboard_layout: 0,
        }
    }

    #[test]
    fn keyboard_layout_ids() {
        // US, UK, Persian, German: the layout is the high word.
        assert_eq!(layout_of_hkl(0x0409_0409), Some(0x409));
        assert_eq!(layout_of_hkl(0x0809_0809), Some(0x809));
        assert_eq!(layout_of_hkl(0x0429_0429), Some(0x429));
        assert_eq!(layout_of_hkl(0x0407_0407), Some(0x407));
        // English (US) typed with a UK keyboard: the keyboard counts.
        assert_eq!(layout_of_hkl(0x0809_0409), Some(0x809));
        // A variant (US-Dvorak is 0xF002_0409): the language's own layout.
        assert_eq!(layout_of_hkl(0xF002_0409), Some(0x409));
        assert_eq!(layout_of_hkl(0x0000_0409), Some(0x409));
        assert_eq!(layout_of_hkl(0), None);
        // What the server is told: the login's layout, 0 when none was read.
        assert_eq!(connector_config(&login_with(Graphics::default())).keyboard_layout, 0);
        let us = Login { keyboard_layout: 0x409, ..login_with(Graphics::default()) };
        assert_eq!(connector_config(&us).keyboard_layout, 0x409);
    }

    #[test]
    fn a_paste_key_brings_its_modifier_and_cmd_v_becomes_ctrl_v() {
        let codes_holding = |keys, held: &[(bool, u8)]| {
            paste_keys(keys, |s: Scancode| held.contains(&s.as_u8()))
                .into_iter()
                .map(|op| match op {
                    Operation::KeyPressed(s) => (true, s.as_u8()),
                    Operation::KeyReleased(s) => (false, s.as_u8()),
                    _ => panic!("only keys"),
                })
                .collect::<Vec<_>>()
        };
        let codes = |keys| codes_holding(keys, &[]);
        assert!(codes(PasteKeys::None).is_empty());
        // Ctrl down, V down, V up, Ctrl up.
        assert_eq!(codes(PasteKeys::Ctrlv), [(true, (false, 0x1d)), (true, (false, 0x2f)), (false, (false, 0x2f)), (false, (false, 0x1d))]);
        assert_eq!(codes(PasteKeys::Shiftinsert), [(true, (false, 0x2a)), (true, (true, 0x52)), (false, (true, 0x52)), (false, (false, 0x2a))]);
        // A modifier the user still holds stays down: only the key goes.
        assert_eq!(codes_holding(PasteKeys::Ctrlv, &[(false, 0x1d)]), [(true, (false, 0x2f)), (false, (false, 0x2f))]);
        assert_eq!(codes_holding(PasteKeys::Shiftinsert, &[(false, 0x2a)]), [(true, (true, 0x52)), (false, (true, 0x52))]);
        // A Mac's Cmd is the server's Windows key: Ctrl goes down first, then
        // the Windows key that is down is let go (never on its own), then V.
        assert_eq!(
            codes_holding(PasteKeys::Cmdv, &[(true, 0x5b)]),
            [(true, (false, 0x1d)), (false, (true, 0x5b)), (true, (false, 0x2f)), (false, (false, 0x2f)), (false, (false, 0x1d))]
        );
        assert_eq!(codes(PasteKeys::Cmdv), codes(PasteKeys::Ctrlv), "no Windows key down: just Ctrl+V");
        // What the page sends.
        for (word, keys) in [("none", PasteKeys::None), ("ctrlv", PasteKeys::Ctrlv), ("shiftinsert", PasteKeys::Shiftinsert), ("cmdv", PasteKeys::Cmdv)] {
            assert_eq!(serde_json::from_str::<PasteKeys>(&format!("\"{word}\"")).unwrap(), keys);
        }
        let ts = include_str!("../../src/util/rdpClipboard.ts");
        for word in ["\"ctrlv\"", "\"shiftinsert\"", "\"cmdv\"", "\"none\""] {
            assert!(ts.contains(word), "src/util/rdpClipboard.ts must name {word}, as rdp_client::PasteKeys does");
        }
    }

    #[test]
    fn a_second_paste_waits_its_turn_instead_of_taking_the_first_one_s_place() {
        let now = tokio::time::Instant::now();
        let mut held = HeldPastes::default();
        assert_eq!(held.due(), None);
        assert_eq!(held.take(), None);
        // Only a paste that has a key to send waits at all.
        held.hold(PasteKeys::None, now);
        assert_eq!(held.due(), None, "the tab's button sends no key");
        held.hold(PasteKeys::Ctrlv, now + PASTE_WAIT);
        held.hold(PasteKeys::Shiftinsert, now + PASTE_WAIT + Duration::from_millis(10));
        assert_eq!(held.due(), Some(now + PASTE_WAIT), "the one waiting longest gives up first");
        assert_eq!(held.take(), Some(PasteKeys::Ctrlv), "answered in the order they went out");
        assert_eq!(held.due(), Some(now + PASTE_WAIT + Duration::from_millis(10)));
        assert_eq!(held.take(), Some(PasteKeys::Shiftinsert));
        assert_eq!(held.take(), None);
        // A server that answers none of them doesn't make the line grow.
        for _ in 0..MAX_HELD_PASTES * 2 {
            held.hold(PasteKeys::Ctrlv, now);
        }
        assert_eq!(held.0.len(), MAX_HELD_PASTES);
    }

    #[test]
    fn the_text_of_a_copy_on_the_server() {
        let unicode = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        // UTF-16, up to the NUL the server ends it with.
        let mut data = unicode("héllo ✓ 世界");
        data.extend([0, 0, b'x', 0]);
        assert_eq!(decode_clip_text(ClipboardFormatId::CF_UNICODETEXT, &data).unwrap(), "héllo ✓ 世界");
        // An odd byte at the end is left out, not a panic.
        let mut odd = unicode("ab");
        odd.push(0x41);
        assert_eq!(decode_clip_text(ClipboardFormatId::CF_UNICODETEXT, &odd).unwrap(), "ab");
        assert_eq!(decode_clip_text(ClipboardFormatId::CF_TEXT, b"plain\0rest").unwrap(), "plain");
        assert_eq!(decode_clip_text(ClipboardFormatId::CF_TEXT, b"").unwrap(), "");
        // Too long to bring over: said so, not copied.
        let long = unicode(&"x".repeat(MAX_CLIP_CHARS + 1));
        assert!(decode_clip_text(ClipboardFormatId::CF_UNICODETEXT, &long).unwrap_err().contains("too long"));
        assert!(decode_clip_text(ClipboardFormatId::CF_UNICODETEXT, &unicode(&"x".repeat(MAX_CLIP_CHARS))).is_ok());
    }

    fn said(rx: &mut mpsc::UnboundedReceiver<ClipEvent>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok()).map(|e| format!("{e:?}")).collect()
    }

    #[test]
    fn what_the_server_does_on_its_clipboard_reaches_the_session_loop() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut bridge = ClipBridge { events: tx, files: false };
        // A copy with Unicode text is asked for as Unicode; ANSI only as ANSI; no text: nothing to ask for.
        let f = |id| ClipboardFormat::new(id);
        let list = || f(ClipboardFormatId::new(49_300)).with_name(ClipboardFormatName::FILE_LIST);
        bridge.on_remote_copy(&[f(ClipboardFormatId::new(49_161)), f(ClipboardFormatId::CF_TEXT), f(ClipboardFormatId::CF_UNICODETEXT)]);
        bridge.on_remote_copy(&[f(ClipboardFormatId::CF_TEXT)]);
        bridge.on_remote_copy(&[f(ClipboardFormatId::new(8))]);
        // Files aren't shared: a list of them is nothing to ask for.
        bridge.on_remote_copy(&[list()]);
        bridge.on_request_format_list();
        bridge.on_format_list_response(true);
        bridge.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        bridge.on_format_data_response(FormatDataResponse::new_unicode_string("hi"));
        bridge.on_format_data_response(FormatDataResponse::new_error());
        let got = said(&mut rx);
        assert_eq!(got.len(), 9, "{got:?}");
        assert!(got[0].contains("text: Some") && got[0].contains("13") && got[0].contains("files: None"), "{}", got[0]);
        assert!(got[1].contains("text: Some") && got[1].contains("(1)"), "{}", got[1]);
        assert_eq!(got[2], "RemoteCopy { text: None, files: None }");
        assert_eq!(got[3], "RemoteCopy { text: None, files: None }");
        assert_eq!(got[4], "FormatListWanted");
        assert_eq!(got[5], "Offered(true)");
        assert!(got[6].starts_with("Wanted("), "{}", got[6]);
        assert!(got[7].starts_with("RemoteText(Some("), "{}", got[7]);
        assert_eq!(got[8], "RemoteText(None)");
        // This side doesn't say it takes files, so the server never offers any.
        assert_eq!(bridge.temporary_directory(), "");
        assert!(!bridge.client_capabilities().contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED));

        // Shared files: the list is found by its name (its number is the server's own).
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut bridge = ClipBridge { events: tx, files: true };
        let caps = bridge.client_capabilities();
        for flag in [
            ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES,
            ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED,
            ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS,
            ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA,
            ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED,
        ] {
            assert!(caps.contains(flag), "{flag:?}");
        }
        bridge.on_remote_copy(&[f(ClipboardFormatId::CF_UNICODETEXT), list()]);
        bridge.on_remote_copy(&[list()]);
        bridge.on_process_negotiated_capabilities(caps);
        bridge.on_remote_file_list(&[FileDescriptor::new("a.txt").with_file_size(3)], Some(4));
        let flags = ironrdp::cliprdr::pdu::FileContentsFlags::RANGE;
        bridge.on_file_contents_request(FileContentsRequest { stream_id: 7, index: 0, flags, position: 0, requested_size: 3, data_id: Some(1) });
        bridge.on_file_contents_response(FileContentsResponse::new_data_response(7, &b"abc"[..]));
        bridge.on_file_contents_response(FileContentsResponse::new_error(8));
        bridge.on_lock(LockDataId(1));
        bridge.on_unlock(LockDataId(1));
        let got = said(&mut rx);
        assert_eq!(got.len(), 9, "{got:?}");
        assert!(got[0].contains("text: Some") && got[0].contains("files: Some") && got[0].contains("49300"), "{}", got[0]);
        assert!(got[1].contains("text: None") && got[1].contains("files: Some"), "{}", got[1]);
        assert!(got[2].starts_with("Caps("), "{}", got[2]);
        assert!(got[3].starts_with("RemoteFiles([") && got[3].contains("a.txt") && got[3].ends_with("Some(4))"), "{}", got[3]);
        assert!(got[4].starts_with("FileWanted(") && got[4].contains("stream_id: 7"), "{}", got[4]);
        assert_eq!(got[5], "FileData(7, Some([97, 98, 99]))");
        assert_eq!(got[6], "FileData(8, None)");
        assert_eq!(got[7], "Lock(1)");
        assert_eq!(got[8], "Unlock(1)");
    }

    // A server nobody changed the speed and quality of must be asked exactly
    // what it was asked before they existed.
    #[test]
    fn untouched_speed_and_quality_ask_what_the_client_always_asked() {
        let c = connector_config(&login_with(Graphics::default()));
        assert!(c.bitmap.is_none(), "no picture settings of its own");
        assert_eq!(c.performance_flags, PerformanceFlags::default());
        assert_eq!(c.connection_type, ConnectionType::Lan);
        assert_eq!(Graphics::default().describe(), None, "nothing to say about the standard ones");
        // What the page keeps for a server that never had them is the default too.
        assert_eq!(serde_json::from_str::<Graphics>("{}").unwrap(), Graphics::default());
        assert!(Graphics::default().checked().is_ok());
    }

    #[test]
    fn fewer_colours_and_a_slower_link_change_the_picture_settings() {
        let b = connector_config(&login_with(Graphics { colors: 16, ..Graphics::default() })).bitmap.expect("16 bits is a setting");
        assert_eq!((b.color_depth, b.lossy_compression, b.codecs.0.len()), (16, false, 0));
        let b = connector_config(&login_with(Graphics { colors: 24, ..Graphics::default() })).bitmap.unwrap();
        assert_eq!(b.color_depth, 24);
        // A link that isn't fast: the server may lower the detail, and is told how fast it is.
        for (network, kind) in [(Network::Broadband, ConnectionType::BroadbandHigh), (Network::Slow, ConnectionType::BroadbandLow)] {
            let c = connector_config(&login_with(Graphics { network, ..Graphics::default() }));
            assert_eq!(c.connection_type, kind);
            let b = c.bitmap.expect("a slower link is a setting");
            assert_eq!((b.color_depth, b.lossy_compression, b.codecs.0.len()), (32, true, 0));
        }
        assert_eq!(connector_config(&login_with(Graphics::default())).connection_type, ConnectionType::Lan);
    }

    #[test]
    fn remotefx_is_offered_only_when_asked_for() {
        let b = connector_config(&login_with(Graphics { remote_fx: true, ..Graphics::default() })).bitmap.expect("RemoteFX is a setting");
        assert_eq!((b.color_depth, b.lossy_compression), (32, false));
        assert!(!b.codecs.0.is_empty() && b.codecs.0.iter().all(|c| matches!(c.property, CodecProperty::RemoteFx(_))));
        // With the other choices it stays one codec (RemoteFX), nothing else is offered.
        let b = connector_config(&login_with(Graphics { colors: 16, network: Network::Slow, remote_fx: true, ..Graphics::default() })).bitmap.unwrap();
        assert_eq!((b.color_depth, b.lossy_compression, b.codecs.0.len()), (16, true, 1));
    }

    #[test]
    fn the_restart_passes_over_updates_and_keeps_its_own_messages() {
        use ironrdp::pdu::rdp::finalization_messages::{MonitorLayoutPdu, SynchronizePdu};
        // What a server still sends while the desktop starts over: passed over.
        for pdu in [ShareDataPdu::Update(Vec::new()), ShareDataPdu::Pointer(Vec::new()), ShareDataPdu::PlaySound(Vec::new()), ShareDataPdu::ShutdownDenied] {
            assert!(!restart_takes(&pdu), "{pdu:?}");
        }
        // The restart's own: taken (and what can't be looked into isn't hidden from it).
        assert!(restart_takes(&ShareDataPdu::Synchronize(SynchronizePdu { target_user_id: 1007 })));
        assert!(restart_takes(&ShareDataPdu::MonitorLayout(MonitorLayoutPdu { monitors: Vec::new() })));
    }

    #[test]
    fn only_a_picture_over_the_probes_corner_answers_it() {
        let rect = |left, top, right, bottom| InclusiveRectangle { left, top, right, bottom };
        let p = probe_rect();
        assert!(overlaps(&rect(0, 0, 63, 63), &p), "the tile it is in");
        assert!(overlaps(&rect(7, 7, 7, 7), &p), "its last pixel");
        assert!(overlaps(&rect(0, 0, 1919, 1079), &p), "the whole desktop");
        assert!(!overlaps(&rect(8, 0, 100, 100), &p), "right of it");
        assert!(!overlaps(&rect(0, 8, 100, 100), &p), "under it");
        assert!(!overlaps(&rect(500, 400, 520, 410), &p), "a clock elsewhere");
    }

    #[test]
    fn desktop_effects_map_to_the_servers_flags() {
        let flags = |effects| connector_config(&login_with(Graphics { effects, ..Graphics::default() })).performance_flags;
        assert_eq!(flags(Effects::Standard), PerformanceFlags::default());
        let minimal = flags(Effects::Minimal);
        for f in [
            PerformanceFlags::DISABLE_WALLPAPER,
            PerformanceFlags::DISABLE_THEMING,
            PerformanceFlags::DISABLE_MENUANIMATIONS,
            PerformanceFlags::DISABLE_FULLWINDOWDRAG,
        ] {
            assert!(minimal.contains(f), "{f:?}");
        }
        assert!(!minimal.intersects(PerformanceFlags::ENABLE_FONT_SMOOTHING | PerformanceFlags::ENABLE_DESKTOP_COMPOSITION));
        let full = flags(Effects::Full);
        assert!(full.contains(PerformanceFlags::ENABLE_FONT_SMOOTHING | PerformanceFlags::ENABLE_DESKTOP_COMPOSITION));
        assert!(!full.intersects(
            PerformanceFlags::DISABLE_WALLPAPER
                | PerformanceFlags::DISABLE_THEMING
                | PerformanceFlags::DISABLE_MENUANIMATIONS
                | PerformanceFlags::DISABLE_FULLWINDOWDRAG
        ));
    }

    #[test]
    fn the_page_sends_camel_case_and_a_depth_that_isnt_offered_is_refused() {
        let g: Graphics = serde_json::from_str(r#"{"colors":16,"effects":"minimal","network":"broadband","remoteFx":true}"#).unwrap();
        assert_eq!(g, Graphics { colors: 16, effects: Effects::Minimal, network: Network::Broadband, remote_fx: true });
        // A part left out is the standard one.
        assert_eq!(serde_json::from_str::<Graphics>(r#"{"colors":16}"#).unwrap(), Graphics { colors: 16, ..Graphics::default() });
        for colors in [0u8, 8, 15, 33, 255] {
            assert!(Graphics { colors, ..Graphics::default() }.checked().is_err(), "{colors}");
        }
        for colors in [16u8, 24, 32] {
            assert!(Graphics { colors, ..Graphics::default() }.checked().is_ok(), "{colors}");
        }
        // A word this client doesn't know is an error, not the standard.
        assert!(serde_json::from_str::<Graphics>(r#"{"effects":"wild"}"#).is_err());
        assert!(serde_json::from_str::<Graphics>(r#"{"network":"dialup"}"#).is_err());
        assert!(serde_json::from_str::<Graphics>(r#"{"colors":"16"}"#).is_err());
    }

    #[test]
    fn the_log_line_says_what_was_chosen() {
        let g = Graphics { colors: 16, effects: Effects::Minimal, network: Network::Slow, remote_fx: true };
        assert_eq!(
            g.describe().as_deref(),
            Some("Speed and quality: 16-bit colour, minimal desktop effects, a slow network, RemoteFX offered.")
        );
        assert_eq!(
            Graphics { effects: Effects::Full, ..Graphics::default() }.describe().as_deref(),
            Some("Speed and quality: 32-bit colour, all desktop effects, a fast network.")
        );
    }

    #[test]
    fn the_tab_and_the_backend_use_the_same_words() {
        let ts = include_str!("../../src/util/rdpOptions.ts");
        for word in ["\"minimal\"", "\"full\"", "\"standard\"", "\"broadband\"", "\"slow\"", "\"lan\"", "remoteFx"] {
            assert!(ts.contains(word), "src/util/rdpOptions.ts must use {word}, as rdp_client::Graphics does");
        }
    }

    #[test]
    fn the_tab_recognises_the_refusal_by_its_start() {
        let ts = include_str!("../../src/util/rdpOptions.ts");
        assert!(
            ts.contains(&format!("\"{NO_NLA}\"")),
            "src/util/rdpOptions.ts: RDP_NO_NLA_PREFIX must be {NO_NLA:?}, the start of the refusal"
        );
    }

    #[test]
    fn changed_places_that_add_up_to_more_than_the_picture_become_one() {
        let rect = |left, top, right, bottom| InclusiveRectangle { left, top, right, bottom };
        let all = rect(0, 0, 99, 99);
        // The whole picture thirty times in one tick: one frame of it.
        let out = tidy(vec![all.clone(); 30], 100 * 100);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].left, out[0].top, out[0].right, out[0].bottom), (0, 0, 99, 99));
        // Two small places that don't add up to the picture stay two frames.
        let out = tidy(vec![rect(0, 0, 9, 9), rect(50, 50, 59, 59)], 100 * 100);
        assert_eq!(out.len(), 2);
        // More places than the limit become one rectangle around them, as before.
        let many: Vec<_> = (0..40u16).map(|i| rect(i, i, i, i)).collect();
        let out = tidy(many, 1_000_000);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].left, out[0].top, out[0].right, out[0].bottom), (0, 0, 39, 39));
        assert!(tidy(Vec::new(), 10).is_empty());
    }

    #[test]
    fn sizes_are_kept_in_range() {
        assert_eq!(clamp_size(1366, 768), (1364, 768));
        assert_eq!(clamp_size(50, 50), (200, 200));
        assert_eq!(clamp_size(3840, 2160), (3840, 2160));
        // Bigger than 4K: scaled down to fit, the shape kept.
        let (w, h) = clamp_size(7680, 4320);
        assert!(u32::from(w) * u32::from(h) <= MAX_PIXELS && w % 4 == 0 && (f64::from(w) / f64::from(h) - 16.0 / 9.0).abs() < 0.01, "{w}x{h}");
        let (w, h) = clamp_size(20000, 20000);
        assert!(w == h - h % 4 && u32::from(w) * u32::from(h) <= MAX_PIXELS, "{w}x{h}");
        // Taller than a desktop gets: the same, the shape kept.
        let (w, h) = clamp_size(1000, 8000);
        assert!(h <= MAX_HEIGHT && h >= MAX_HEIGHT - 1 && (f64::from(w) / f64::from(h) - 0.125).abs() < 0.01, "{w}x{h}");
        // What we ask for is always what we accept.
        for (a, b) in [(1366, 768), (7680, 4320), (20000, 20000), (50, 9000), (1000, 8000), (2160, 7680)] {
            let (w, h) = clamp_size(a, b);
            assert!(desktop_fits(w, h).is_ok(), "{a}x{b} -> {w}x{h}");
        }
    }

    // The server picks the desktop's size: anything that can't be drawn is
    // refused before its picture is made (65535 x 65535 would be 17 GB).
    #[test]
    fn a_desktop_the_server_picks_is_checked() {
        assert!(desktop_fits(1920, 1080).is_ok());
        assert!(desktop_fits(3840, 2160).is_ok());
        assert!(desktop_fits(0, 768).is_err());
        assert!(desktop_fits(65535, 65535).is_err());
        assert!(desktop_fits(8192, 8192).is_err());
        assert!(desktop_fits(8193, 100).is_err());
        // Narrow and tall: few pixels, but a bitmap on it can be very wide for its area.
        assert!(desktop_fits(1012, 8192).is_err());
        assert!(desktop_fits(1012, 4320).is_ok());
    }

    const IO: u16 = 1003;
    const MESSAGES: u16 = 1010;
    const DYNAMIC: u16 = 1005;
    const CLIPBOARD: u16 = 1006;
    const FILES: u16 = 1007;
    const FIRST: ChannelControlFlags = ChannelControlFlags::FLAG_FIRST;
    const NEXT: ChannelControlFlags = ChannelControlFlags::empty();
    const LAST: ChannelControlFlags = ChannelControlFlags::FLAG_LAST;

    fn intake() -> Intake {
        Intake { io_channel: IO, message_channel: Some(MESSAGES), dynamic_channel: Some(DYNAMIC), ..Intake::default() }
    }

    /// `user_data` on a channel, as it comes from the server.
    fn indication(channel_id: u16, user_data: &[u8]) -> Vec<u8> {
        let pdu = ironrdp::pdu::mcs::SendDataIndication { initiator_id: 1002, channel_id, user_data: std::borrow::Cow::Borrowed(user_data) };
        ironrdp::core::encode_vec(&ironrdp::pdu::x224::X224(pdu)).unwrap()
    }

    /// A chunk of a message of `declared` bytes on a static channel.
    fn chunk(channel: u16, declared: u32, flags: ChannelControlFlags, data: &[u8]) -> Vec<u8> {
        let mut user_data = ironrdp::core::encode_vec(&ChannelPduHeader { length: declared, flags }).unwrap();
        user_data.extend_from_slice(data);
        indication(channel, &user_data)
    }

    /// Sends a whole message of `bytes` in chunks; what `pass` said for each.
    fn message(i: &mut Intake, channel: u16, bytes: usize) -> Vec<Result<bool, String>> {
        message_with(i, channel, bytes, &[])
    }

    /// The same, for a message that starts with `head`.
    fn message_with(i: &mut Intake, channel: u16, bytes: usize, head: &[u8]) -> Vec<Result<bool, String>> {
        let mut part = [0u8; 16_000];
        part[..head.len()].copy_from_slice(head);
        let declared = u32::try_from(bytes).unwrap();
        let mut left = bytes;
        let mut said = Vec::new();
        let mut flags = FIRST;
        while left > 0 {
            let n = left.min(part.len());
            left -= n;
            if left == 0 {
                flags |= LAST;
            }
            said.push(i.pass(Action::X224, &chunk(channel, declared, flags, &part[..n])));
            flags = NEXT;
            part[..head.len()].fill(0);
        }
        said
    }

    fn fragment<'a>(fragmentation: Fragmentation, update_code: UpdateCode, data: &'a [u8]) -> FastPathUpdatePdu<'a> {
        FastPathUpdatePdu { fragmentation, update_code, compression_flags: None, compression_type: None, data }
    }

    fn fast_path(updates: &[FastPathUpdatePdu<'_>]) -> Vec<u8> {
        use ironrdp::pdu::fast_path::EncryptionFlags;
        let body: Vec<u8> = updates.iter().flat_map(|u| ironrdp::core::encode_vec(u).unwrap()).collect();
        let mut pdu = ironrdp::core::encode_vec(&FastPathHeader::new(EncryptionFlags::empty(), body.len())).unwrap();
        pdu.extend(body);
        pdu
    }

    fn bitmap(place: u16, width: u16, bits_per_pixel: u16, compression_flags: Compression) -> BitmapData<'static> {
        BitmapData {
            rectangle: InclusiveRectangle { left: 10, top: 20, right: 10 + place - 1, bottom: 20 + 63 },
            width,
            height: 64,
            bits_per_pixel,
            compression_flags,
            compressed_data_header: None,
            bitmap_data: &[0; 32],
        }
    }

    fn rdp6(place: u16, width: u16) -> BitmapData<'static> {
        bitmap(place, width, 32, Compression::BITMAP_COMPRESSION | Compression::NO_BITMAP_COMPRESSION_HDR)
    }

    fn bitmap_bytes(rectangles: Vec<BitmapData<'static>>) -> Vec<u8> {
        ironrdp::core::encode_vec(&BitmapUpdateData { rectangles }).unwrap()
    }

    /// A slow-path bitmap update as a Share Control PDU of its own (written out:
    /// IronRDP doesn't encode these). Its first word is its type, as in a fast-path one.
    fn slow_bitmap(rectangles: Vec<BitmapData<'static>>) -> Vec<u8> {
        let update = bitmap_bytes(rectangles);
        let length = u16::try_from(update.len()).unwrap();
        let mut pdu = (18 + length).to_le_bytes().to_vec(); // totalLength
        pdu.extend(0x17u16.to_le_bytes()); // a data PDU
        pdu.extend(1002u16.to_le_bytes()); // pduSource
        pdu.extend(1u32.to_le_bytes()); // shareId
        pdu.extend([0, 2]); // padding, medium priority
        pdu.extend(length.to_le_bytes()); // uncompressedLength
        pdu.extend([2, 0, 0, 0]); // an update, not compressed
        pdu.extend(update);
        pdu
    }

    #[test]
    fn a_screen_update_may_reach_what_the_server_was_told_and_no_more() {
        let mut i = intake();
        let part = vec![0u8; 16_000];
        let code = UpdateCode::SurfaceCommands;
        let parts = MAX_FAST_PATH_BYTES / part.len();
        // As big as this client said it takes, again and again: a 4K screen in several updates.
        for _ in 0..3 {
            assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::First, code, &part)])), Ok(true));
            for _ in 1..parts {
                assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::Next, code, &part)])), Ok(true));
            }
            let rest = &part[..MAX_FAST_PATH_BYTES - parts * part.len()];
            assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::Last, code, rest)])), Ok(true));
        }
        // A server that never says Last.
        assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::First, code, &part)])), Ok(true));
        let endless = fast_path(&[fragment(Fragmentation::Next, code, &part)]);
        for _ in 1..parts {
            assert_eq!(i.pass(Action::FastPath, &endless), Ok(true));
        }
        assert!(i.pass(Action::FastPath, &endless).unwrap_err().contains("too large"));
        // Several in one PDU count the same.
        let mut i = intake();
        let small = [0u8; 1000];
        let many: Vec<_> = (0..30).map(|_| fragment(Fragmentation::Next, code, &small)).collect();
        let many = fast_path(&many);
        assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::First, code, &small)])), Ok(true));
        let sent = (1..).find(|_| i.pass(Action::FastPath, &many).is_err()).unwrap();
        assert_eq!(sent, (MAX_FAST_PATH_BYTES - small.len()) / (30 * small.len()) + 1);
        // Whole updates add up to nothing, and what isn't an update is IronRDP's to refuse.
        let mut i = intake();
        let whole = fast_path(&[fragment(Fragmentation::Single, code, &part)]);
        for _ in 0..=parts {
            assert_eq!(i.pass(Action::FastPath, &whole), Ok(true));
        }
        assert_eq!(i.pass(Action::FastPath, &[0xff]), Ok(true));
    }

    #[test]
    fn a_channel_message_may_be_big_and_ends_the_session_past_the_limit() {
        let mut i = intake();
        // The longest copy brought over, a large file write, one up to the limit, in turn: all whole.
        for bytes in [MAX_CLIP_BYTES, 1024 * 1024, MAX_CHANNEL_BYTES, MAX_CHANNEL_BYTES] {
            assert!(message(&mut i, FILES, bytes).into_iter().all(|said| said == Ok(true)), "{bytes}");
        }
        // Past it: the first chunk over, whatever length was declared.
        let said = message(&mut i, FILES, MAX_CHANNEL_BYTES + 1);
        assert!(said.last().unwrap().as_ref().unwrap_err().contains("too large"), "{:?}", said.last());
        // Each channel counts for itself.
        let mut i = intake();
        let part = [0u8; 16_000];
        let (a, b) = (chunk(FILES, u32::MAX, NEXT, &part), chunk(1008, u32::MAX, NEXT, &part));
        assert_eq!(i.pass(Action::X224, &chunk(FILES, u32::MAX, FIRST, &part)), Ok(true));
        assert_eq!(i.pass(Action::X224, &chunk(1008, u32::MAX, FIRST, &part)), Ok(true));
        for _ in 0..(MAX_CHANNEL_BYTES / part.len() * 3 / 4) {
            assert_eq!(i.pass(Action::X224, &a), Ok(true));
            assert_eq!(i.pass(Action::X224, &b), Ok(true));
        }
        // Chunks that are whole messages leave nothing behind, however many.
        let mut i = intake();
        let whole = chunk(FILES, 16_000, FIRST | LAST, &part);
        for _ in 0..3000 {
            assert_eq!(i.pass(Action::X224, &whole), Ok(true));
        }
        // No message going on: IronRDP takes it as it is, or refuses it.
        for _ in 0..3000 {
            assert_eq!(i.pass(Action::X224, &chunk(FILES, 16_000, NEXT, &part)), Ok(true));
        }
        // The session's own channels aren't static ones.
        let mut i = intake();
        for channel in [IO, MESSAGES] {
            let looks_compressed = chunk(channel, 8, ChannelControlFlags::PACKET_COMPRESSED, &part);
            assert_eq!(i.pass(Action::X224, &looks_compressed), Ok(true));
        }
    }

    #[test]
    fn compressed_channel_data_ends_the_session() {
        // IronRDP's check of a message's length is skipped for these.
        let mut i = intake();
        let compressed = chunk(FILES, 16, FIRST | ChannelControlFlags::PACKET_COMPRESSED, &[0; 1600]);
        assert!(i.pass(Action::X224, &compressed).unwrap_err().contains("compressed"));
    }

    #[test]
    fn the_dynamic_channel_has_a_budget_for_the_session() {
        let mut i = intake();
        let part = [0u8; 16_000];
        let small = chunk(DYNAMIC, 16_000, FIRST | LAST, &part);
        for _ in 0..(MAX_DYNAMIC_BYTES / part.len()) {
            assert_eq!(i.pass(Action::X224, &small), Ok(true));
        }
        assert!(i.pass(Action::X224, &small).unwrap_err().contains("dynamic channels"));
        // No other channel has one.
        let mut i = intake();
        let other = chunk(FILES, 16_000, FIRST | LAST, &part);
        for _ in 0..=(MAX_DYNAMIC_BYTES / part.len()) {
            assert_eq!(i.pass(Action::X224, &other), Ok(true));
        }
    }

    #[test]
    fn a_copy_too_long_to_keep_is_passed_over_and_the_session_goes_on() {
        use ironrdp::cliprdr::pdu::ClipboardPdu;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut i = Intake { clipboard: Some((CLIPBOARD, tx)), ..intake() };
        let long = MAX_CHANNEL_BYTES + 5_000_000;
        // A copy's data (CB_FORMAT_DATA_RESPONSE): said once, and IronRDP is
        // owed a failed answer in its place.
        let data = [5, 0, 1, 0, 0, 0, 0, 0];
        assert!(message_with(&mut i, CLIPBOARD, long, &data).into_iter().all(|said| said == Ok(false)), "none of it reaches IronRDP");
        assert_eq!(said(&mut rx), [format!("ChannelTooLong({long})")], "said once");
        let owed = i.owed.take().expect("a failed answer");
        match ironrdp::core::decode::<ClipboardPdu<'_>>(&owed).unwrap() {
            ClipboardPdu::FormatDataResponse(r) => assert!(r.is_error()),
            other => panic!("{other:?}"),
        }
        // A part of a file (CB_FILECONTENTS_RESPONSE): that request fails, unsaid.
        let part = [9, 0, 1, 0, 0, 0, 0, 0, 7, 0, 0, 0];
        assert!(message_with(&mut i, CLIPBOARD, long, &part).into_iter().all(|said| said == Ok(false)));
        assert!(said(&mut rx).is_empty());
        let owed = i.owed.take().expect("a failed answer");
        assert_eq!(owed, [9, 0, 2, 0, 4, 0, 0, 0, 7, 0, 0, 0]);
        match ironrdp::core::decode::<ClipboardPdu<'_>>(&owed).unwrap() {
            ClipboardPdu::FileContentsResponse(r) => assert!(r.is_error() && r.stream_id() == 7 && r.data().is_empty()),
            other => panic!("{other:?}"),
        }
        // Anything else: IronRDP waits for none of it.
        assert!(message(&mut i, CLIPBOARD, long).into_iter().all(|said| said == Ok(false)));
        assert_eq!(i.owed, None);
        assert_eq!(failed_answer(&[9, 0, 1, 0]), None, "a part's answer cut short");
        // A copy that fits comes through, the longest one brought over too.
        assert!(message(&mut i, CLIPBOARD, 40).into_iter().all(|said| said == Ok(true)));
        assert!(message(&mut i, CLIPBOARD, MAX_CLIP_BYTES).into_iter().all(|said| said == Ok(true)));
        // One that stops halfway: the next one is looked at for itself.
        assert_eq!(i.pass(Action::X224, &chunk(CLIPBOARD, u32::MAX, FIRST, &[0; 100])), Ok(false));
        assert_eq!(i.pass(Action::X224, &chunk(CLIPBOARD, 10, FIRST | LAST, &[0; 10])), Ok(true));
        // Only the clipboard: on any other channel a message that long ends the session.
        assert!(message(&mut i, FILES, long).iter().any(Result::is_err));
    }

    #[test]
    fn a_bitmap_far_wider_than_its_place_ends_the_session() {
        let single = |b| fast_path(&[fragment(Fragmentation::Single, UpdateCode::Bitmap, &bitmap_bytes(vec![b]))]);
        let mut i = intake();
        // One pixel wide, declared as wide as a u16 goes: all that room would be made.
        assert!(i.pass(Action::FastPath, &single(rdp6(1, 65535))).unwrap_err().contains("wider"));
        assert!(i.pass(Action::FastPath, &single(rdp6(61, 65))).is_err(), "four over");
        // The same width, and a width rounded up to a multiple of 4.
        for (place, width) in [(64, 64), (61, 64), (1, 4), (3840, 3840), (3837, 3840)] {
            assert_eq!(i.pass(Action::FastPath, &single(rdp6(place, width))), Ok(true), "{place} {width}");
        }
        // The other kinds aren't sized by it: IronRDP caps RLE, and raw uses what came.
        let wide_rle = bitmap(1, 65535, 16, Compression::BITMAP_COMPRESSION | Compression::NO_BITMAP_COMPRESSION_HDR);
        assert_eq!(i.pass(Action::FastPath, &single(wide_rle)), Ok(true));
        assert_eq!(i.pass(Action::FastPath, &single(bitmap(1, 65535, 32, Compression::empty()))), Ok(true));
        // The second of several, and behind another update in the PDU.
        let two = bitmap_bytes(vec![rdp6(64, 64), rdp6(1, 65535)]);
        let palette = [0u8; 8];
        let pdu = fast_path(&[fragment(Fragmentation::Single, UpdateCode::Palette, &palette), fragment(Fragmentation::Single, UpdateCode::Bitmap, &two)]);
        assert!(i.pass(Action::FastPath, &pdu).is_err());
    }

    #[test]
    fn a_bitmap_in_parts_is_looked_at_once_whole() {
        let all = bitmap_bytes(vec![rdp6(1, 65535)]);
        for split in [1, 5, 12, all.len() - 1] {
            let (a, b) = all.split_at(split);
            let mut i = intake();
            assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::First, UpdateCode::Bitmap, a)])), Ok(true));
            assert!(i.pass(Action::FastPath, &fast_path(&[fragment(Fragmentation::Last, UpdateCode::Bitmap, b)])).is_err(), "{split}");
        }
        // A good one goes through, in three parts.
        let good = bitmap_bytes(vec![rdp6(61, 64)]);
        let (a, b) = good.split_at(9);
        let (b, c) = b.split_at(9);
        let mut i = intake();
        let parts = [(Fragmentation::First, a), (Fragmentation::Next, b), (Fragmentation::Last, c)];
        for (fragmentation, data) in parts {
            assert_eq!(i.pass(Action::FastPath, &fast_path(&[fragment(fragmentation, UpdateCode::Bitmap, data)])), Ok(true));
        }
        assert!(i.bitmap_parts.is_none());
    }

    #[test]
    fn a_bitmap_the_slow_way_is_looked_at_too() {
        let mut i = intake();
        let good = slow_bitmap(vec![rdp6(61, 64)]);
        let bad = slow_bitmap(vec![rdp6(1, 65535)]);
        assert_eq!(i.pass(Action::X224, &indication(IO, &good)), Ok(true));
        assert!(i.pass(Action::X224, &indication(IO, &bad)).unwrap_err().contains("wider"));
        // Behind a good PDU in the same indication: IronRDP takes them all.
        let together = [good.clone(), bad].concat();
        assert!(i.pass(Action::X224, &indication(IO, &together)).is_err());
        // What isn't one is left alone.
        assert_eq!(i.pass(Action::X224, &indication(IO, &[1, 2, 3])), Ok(true));
        assert_eq!(i.pass(Action::X224, b"not an indication"), Ok(true));
    }

    #[test]
    fn what_a_channel_sends_during_a_restart_is_kept_up_to_a_limit() {
        let (mut replay, mut held) = (VecDeque::new(), 0);
        let pdu = vec![0u8; 64 * 1024];
        for _ in 0..(MAX_REPLAY_BYTES / pdu.len()) {
            hold_for_later(&mut replay, &mut held, &pdu).unwrap();
        }
        assert_eq!(replay.len(), 256);
        assert!(hold_for_later(&mut replay, &mut held, &pdu).unwrap_err().contains("restarted the desktop"));
        assert_eq!(replay.len(), 256, "not kept");
    }

    // An attacker on the way adds bytes to the plain confirmation: they must
    // not be read as the first data from the server inside TLS.
    #[tokio::test]
    async fn bytes_that_come_before_tls_end_the_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let srv = tokio::spawn(async move {
            let _ = server.read(&mut [0u8; 1024]).await;
            // An X.224 confirmation that picks NLA, then what was put behind it.
            let mut answer = vec![3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
            answer.extend_from_slice(b"injected");
            server.write_all(&answer).await.unwrap();
            server
        });
        let (_tx, rx) = mpsc::unbounded_channel();
        let run = run(
            client,
            SocketAddr::from(([127, 0, 0, 1], 1)),
            login_with(Graphics::default()),
            |_| async { true },
            |_, _, _| {},
            |_| {},
            |_| true,
            |_| {},
            |_| {},
            |_| {},
            Arc::default(),
            rx,
        );
        let out = tokio::time::timeout(Duration::from_secs(5), run).await.expect("refused at once");
        assert!(out.unwrap_err().contains("before TLS"));
        drop(srv);
    }

    #[test]
    fn fingerprints_look_like_ssh_ones() {
        let f = cert_fingerprint(b"cert");
        assert!(f.starts_with("SHA256:") && !f.ends_with('='));
    }

    #[test]
    fn a_rectangle_frame_is_opaque_rgba_rows() {
        let mut image = DecodedImage::new(PixelFormat::RgbA32, 4, 2);
        let f = rect_frame(&image, &InclusiveRectangle { left: 1, top: 0, right: 2, bottom: 1 }).unwrap();
        assert_eq!(f[0], 2);
        assert_eq!(u16::from_le_bytes([f[5], f[6]]), 2, "width");
        assert_eq!(u16::from_le_bytes([f[7], f[8]]), 2, "height");
        assert_eq!(f.len(), 9 + 2 * 2 * 4);
        assert!(f[9..].chunks(4).all(|px| px[3] == 255));
        // Out of the image: cut to it, or nothing.
        assert!(rect_frame(&image, &InclusiveRectangle { left: 9, top: 9, right: 9, bottom: 9 }).is_some());
        let _ = &mut image;
    }

    #[test]
    fn input_maps_to_operations() {
        let ops = operations(
            vec![
                InputEvent::Key { code: 0x1e, down: true },
                InputEvent::Key { code: 0x148, down: false },
                InputEvent::Button { b: 2, down: true },
                InputEvent::Button { b: 9, down: true },
                InputEvent::Text { ch: "é".into(), down: true },
            ],
        );
        assert_eq!(ops.len(), 4);
    }

    fn key(code: u16, down: bool) -> InputEvent {
        InputEvent::Key { code, down }
    }

    /// The keys that go to the server: (up, extended, code).
    fn sent_keys(fast: Vec<FastPathInputEvent>) -> Vec<(bool, bool, u8)> {
        fast.into_iter()
            .map(|e| match e {
                FastPathInputEvent::KeyboardEvent(f, code) => (f.contains(KeyboardFlags::RELEASE), f.contains(KeyboardFlags::EXTENDED), code),
                other => panic!("only keys: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_held_key_goes_down_again_without_going_up_and_a_held_modifier_goes_down_once() {
        // Why: IronRDP's own database lets a key that is down go up first.
        let mut plain = Database::new();
        let _ = plain.apply([Operation::KeyPressed(Scancode::from_u8(false, 0x2a))]);
        assert_eq!(plain.apply([Operation::KeyPressed(Scancode::from_u8(false, 0x2a))]).len(), 2, "a release, then a press");
        let (mut db, mut keys) = (Database::new(), Keys::default());
        // Shift held (the device repeats it), then A held: Shift goes down
        // once (five times down and up was Windows' Sticky Keys shortcut), A
        // down twice, nothing goes up.
        let fast = to_server(&mut db, &mut keys, vec![key(0x2a, true), key(0x2a, true), key(0x2a, true), key(0x1e, true), key(0x1e, true)]);
        assert_eq!(sent_keys(fast), [(false, false, 0x2a), (false, false, 0x1e), (false, false, 0x1e)]);
        let fast = to_server(&mut db, &mut keys, vec![key(0x1e, false), key(0x2a, false)]);
        assert_eq!(sent_keys(fast), [(true, false, 0x1e), (true, false, 0x2a)]);
        // An extended key keeps its flag when it repeats.
        let fast = to_server(&mut db, &mut keys, vec![key(0x14b, true), key(0x14b, true), key(0x14b, false)]);
        assert_eq!(sent_keys(fast), [(false, true, 0x4b), (false, true, 0x4b), (true, true, 0x4b)]);
        // Nor do the other modifiers, the Windows keys or the lock keys repeat.
        for code in [0x36, 0x1d, 0x11d, 0x38, 0x138, 0x15b, 0x15c, 0x3a, 0x45, 0x46] {
            let fast = to_server(&mut db, &mut keys, vec![key(code, true), key(code, true), key(code, false)]);
            assert_eq!(sent_keys(fast).len(), 2, "{code:#x}");
        }
    }

    #[test]
    fn ctrl_alt_end_is_ctrl_alt_del() {
        let (mut db, mut keys) = (Database::new(), Keys::default());
        // End's repeat and its release are Delete's too, also once Ctrl and
        // Alt are up.
        let fast = to_server(
            &mut db,
            &mut keys,
            vec![key(0x1d, true), key(0x38, true), key(0x14f, true), key(0x14f, true), key(0x1d, false), key(0x38, false), key(0x14f, false)],
        );
        assert_eq!(
            sent_keys(fast),
            [(false, false, 0x1d), (false, false, 0x38), (false, true, 0x53), (false, true, 0x53), (true, false, 0x1d), (true, false, 0x38), (true, true, 0x53)]
        );
        assert!(!db.is_key_pressed(DELETE) && !db.is_key_pressed(END) && !keys.end_is_delete);
        // The right Ctrl and Alt too.
        let fast = to_server(&mut db, &mut keys, vec![key(0x11d, true), key(0x138, true), key(0x14f, true), key(0x14f, false), key(0x138, false), key(0x11d, false)]);
        assert_eq!(sent_keys(fast)[2..4], [(false, true, 0x53), (true, true, 0x53)]);
        // End alone, or with Ctrl only, is End.
        let fast = to_server(&mut db, &mut keys, vec![key(0x1d, true), key(0x14f, true), key(0x14f, false), key(0x1d, false)]);
        assert_eq!(sent_keys(fast), [(false, false, 0x1d), (false, true, 0x4f), (true, true, 0x4f), (true, false, 0x1d)]);
        // An End held before Ctrl and Alt stays End.
        let fast = to_server(
            &mut db,
            &mut keys,
            vec![key(0x14f, true), key(0x1d, true), key(0x38, true), key(0x14f, true), key(0x14f, false), key(0x38, false), key(0x1d, false)],
        );
        assert_eq!(
            sent_keys(fast),
            [(false, true, 0x4f), (false, false, 0x1d), (false, false, 0x38), (false, true, 0x4f), (true, true, 0x4f), (true, false, 0x38), (true, false, 0x1d)]
        );
        // The tab losing the keys lets go of Delete with the rest; the next End is End.
        let fast = to_server(&mut db, &mut keys, vec![key(0x1d, true), key(0x38, true), key(0x14f, true), InputEvent::ReleaseAll]);
        assert_eq!(sent_keys(fast).iter().filter(|k| k.0).count(), 3);
        assert!(!keys.end_is_delete && !db.is_key_pressed(DELETE));
        let fast = to_server(&mut db, &mut keys, vec![key(0x14f, true), key(0x14f, false)]);
        assert_eq!(sent_keys(fast), [(false, true, 0x4f), (true, true, 0x4f)]);
    }

    #[test]
    fn the_lock_keys_are_set_as_they_are_on_this_device() {
        let e: InputEvent = serde_json::from_str(r#"{"t":"sync","num":true,"caps":false,"scroll":true}"#).unwrap();
        let fast = to_server(&mut Database::new(), &mut Keys::default(), vec![e, key(0x45, true)]);
        match fast.as_slice() {
            [FastPathInputEvent::SyncEvent(locks), FastPathInputEvent::KeyboardEvent(_, 0x45)] => {
                assert_eq!(*locks, SynchronizeFlags::NUM_LOCK | SynchronizeFlags::SCROLL_LOCK)
            }
            other => panic!("{other:?}"),
        }
        assert!(include_str!("../../src/components/RemoteScreen.tsx").contains(r#"t: "sync""#), "RemoteScreen sends the sync");
    }

    #[test]
    fn the_pointer_goes_to_the_page_as_a_frame() {
        // Its shapes come (IronRDP drops them unless the server pointer is on),
        // as pictures, not drawn into the desktop.
        let config = connector_config(&login_with(Graphics::default()));
        assert!(config.enable_server_pointer && !config.pointer_software_rendering);
        let p = DecodedPointer { width: 2, height: 1, hotspot_x: 1, hotspot_y: 0, bitmap_data: vec![1, 2, 3, 4, 5, 6, 7, 8] };
        assert_eq!(pointer_frame(ServerPointer::Picture(&p)), [3, 2, 2, 0, 1, 0, 1, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(pointer_frame(ServerPointer::Standard), [3, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(pointer_frame(ServerPointer::Hidden), [3, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        // A picture without all its pixels, or with none, is the standard arrow.
        let short = DecodedPointer { bitmap_data: vec![0; 7], ..p };
        assert_eq!(pointer_frame(ServerPointer::Picture(&short))[1], 0);
        let empty = DecodedPointer { width: 0, height: 0, hotspot_x: 0, hotspot_y: 0, bitmap_data: Vec::new() };
        assert_eq!(pointer_frame(ServerPointer::Picture(&empty))[1], 0);
        assert_eq!(POINTER_FRAME, 3);
        assert!(include_str!("../../src/components/RemoteScreen.tsx").contains("kind === 3"), "RemoteScreen reads the pointer frame");
    }
}

//! Serial ports (#451): a saved node with `protocol = 'serial'` opens a
//! terminal on a serial port of this computer: a USB serial adapter, a
//! console or rollover cable to a switch or router, a board. Desktop only
//! (Windows, macOS, Linux); a phone says it can't.
//!
//! The node's `host` is the port's name (COM3, /dev/ttyUSB0) and its `serial`
//! column the line settings (`Settings`, JSON), synced with the profile like
//! the rest of the node: the settings belong to the device at the cable's far
//! end. The port is read and written by two threads, bridged into the same
//! kind of byte stream a telnet connection is, so the tab's terminal runs on
//! `telnet::run_pump` with `telnet::Kind::Serial`: what comes in goes to the
//! terminal as it is, and what is typed goes out as it is, but for Enter
//! (CR, LF or both) and a local echo when the settings ask (#479, `typed`).
//! The port's name may be this computer's own (the tab passes it), else the
//! node's host.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The speed a console port runs at unless told otherwise.
pub const DEFAULT_BAUD: u32 = 9600;
/// The speeds a port may be set to: from the slowest a UART does to the
/// fastest common USB adapters take.
const MIN_BAUD: u32 = 50;
const MAX_BAUD: u32 = 4_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Parity {
    #[default]
    None,
    Odd,
    Even,
}

/// Flow control: none, XON/XOFF (software) or RTS/CTS (hardware).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flow {
    #[default]
    None,
    Software,
    Hardware,
}

/// What the Enter key sends (#479): CR (what a terminal sends, the default),
/// LF, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Enter {
    #[default]
    Cr,
    Lf,
    Crlf,
}

/// A port's line settings. The usual console setting is the default:
/// 9600 baud, 8 data bits, no parity, 1 stop bit, no flow control (9600 8N1),
/// Enter as CR, no local echo (the device echoes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub baud: u32,
    pub data_bits: u8,
    pub parity: Parity,
    pub stop_bits: u8,
    pub flow: Flow,
    /// Show what is typed, for a device that doesn't send it back (#479).
    pub local_echo: bool,
    pub enter: Enter,
}

impl Default for Settings {
    fn default() -> Self {
        Self { baud: DEFAULT_BAUD, data_bits: 8, parity: Parity::None, stop_bits: 1, flow: Flow::None, local_echo: false, enter: Enter::Cr }
    }
}

/// How typed keys go to a port (#479): Enter as the settings say, and a copy
/// to the terminal when the device doesn't echo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Typing {
    pub local_echo: bool,
    pub enter: Enter,
}

/// The terminal's keys as they go out, and what is shown here for them
/// (empty without local echo). Enter (CR from the terminal) becomes what the
/// settings say. Shown: text, a new line for Enter, a rub-out for Backspace;
/// not a key's escape sequence (an arrow, F1), which the device answers.
pub fn typed(keys: &[u8], t: Typing) -> (Vec<u8>, Vec<u8>) {
    let enter: &[u8] = match t.enter {
        Enter::Cr => b"\r",
        Enter::Lf => b"\n",
        Enter::Crlf => b"\r\n",
    };
    let mut out = Vec::with_capacity(keys.len() + 1);
    for &b in keys {
        if b == b'\r' {
            out.extend_from_slice(enter);
        } else {
            out.push(b);
        }
    }
    let mut echo = Vec::new();
    if t.local_echo && keys.first() != Some(&0x1b) {
        for &b in keys {
            match b {
                b'\r' => echo.extend_from_slice(b"\r\n"),
                0x7f | 0x08 => echo.extend_from_slice(b"\x08 \x08"),
                b'\t' => echo.push(b),
                b if b >= 0x20 => echo.push(b),
                _ => {}
            }
        }
    }
    (out, echo)
}

impl Settings {
    /// The settings a node keeps, from its `serial` column. Each part that is
    /// missing or isn't one a port takes (a peer's typo, a newer version's
    /// value) falls back to its default rather than failing the whole node.
    pub fn parse(json: Option<&str>) -> Self {
        let value: Value = json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or(Value::Null);
        let d = Self::default();
        let num = |key: &str| value.get(key).and_then(Value::as_u64);
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_ascii_lowercase);
        Self {
            baud: num("baud")
                .and_then(|b| u32::try_from(b).ok())
                .filter(|b| (MIN_BAUD..=MAX_BAUD).contains(b))
                .unwrap_or(d.baud),
            data_bits: num("dataBits").and_then(|b| u8::try_from(b).ok()).filter(|b| (5..=8).contains(b)).unwrap_or(d.data_bits),
            parity: match text("parity").as_deref() {
                Some("odd") => Parity::Odd,
                Some("even") => Parity::Even,
                _ => d.parity,
            },
            stop_bits: num("stopBits").and_then(|b| u8::try_from(b).ok()).filter(|b| *b == 1 || *b == 2).unwrap_or(d.stop_bits),
            flow: match text("flow").as_deref() {
                Some("software") => Flow::Software,
                Some("hardware") => Flow::Hardware,
                _ => d.flow,
            },
            local_echo: value.get("localEcho").and_then(Value::as_bool).unwrap_or(d.local_echo),
            enter: match text("enter").as_deref() {
                Some("lf") => Enter::Lf,
                Some("crlf") => Enter::Crlf,
                _ => d.enter,
            },
        }
    }

    /// How typed keys go to the port.
    pub fn typing(&self) -> Typing {
        Typing { local_echo: self.local_echo, enter: self.enter }
    }

    /// As the `serial` column keeps it.
    pub fn to_json(self) -> String {
        serde_json::to_string(&self).unwrap_or_default()
    }

    /// In the usual short form: "9600 8N1", with the flow control after it.
    pub fn summary(&self) -> String {
        let parity = match self.parity {
            Parity::None => 'N',
            Parity::Odd => 'O',
            Parity::Even => 'E',
        };
        let flow = match self.flow {
            Flow::None => "",
            Flow::Software => " XON/XOFF",
            Flow::Hardware => " RTS/CTS",
        };
        format!("{} {}{}{}{}", self.baud, self.data_bits, parity, self.stop_bits, flow)
    }
}

/// A port's name as saved: COM3 (or `\\.\` and a device name) on Windows,
/// a path under /dev elsewhere. Anything else is refused before the port is
/// opened: the name comes from a synced row, which someone else may have
/// written in a shared profile. Returns the name to open.
pub fn check_port_name(name: &str) -> Result<String, String> {
    if cfg!(target_os = "android") {
        return check_usb_name(name);
    }
    check_port_name_for(name, cfg!(windows))
}

/// An Android USB adapter's name (#479, UsbSerial.kt): "usb:" and its vendor
/// and product (4 hex digits each), then "#N" for the Nth of the same and
/// "/N" for a port of a multi-port adapter. Returns it in lower case.
pub fn check_usb_name(name: &str) -> Result<String, String> {
    let name = name.trim().to_ascii_lowercase();
    let bad = || format!("{name:?} isn't the name of a USB serial adapter (usb:VVVV:PPPP)");
    let hex4 = |p: &str| p.len() == 4 && p.bytes().all(|b| b.is_ascii_hexdigit());
    let number = |p: &str| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    let rest = name.strip_prefix("usb:").ok_or_else(bad)?;
    let (rest, port) = rest.split_once('/').unwrap_or((rest, "0"));
    let (ids, nth) = rest.split_once('#').unwrap_or((rest, "1"));
    match ids.split_once(':') {
        Some((vendor, product)) if hex4(vendor) && hex4(product) && number(nth) && number(port) => Ok(name),
        _ => Err(bad()),
    }
}

fn check_port_name_for(name: &str, windows: bool) -> Result<String, String> {
    let name = name.trim();
    let bad = || format!("{name:?} isn't the name of a serial port");
    if name.is_empty() || name.len() > 128 || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad());
    }
    if windows {
        let upper = name.to_ascii_uppercase();
        if let Some(n) = upper.strip_prefix("COM") {
            if !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()) && n != "0" && !n.starts_with('0') {
                return Ok(upper);
            }
        }
        // A port with another name (a virtual pair's CNCA0), in the device
        // namespace.
        if let Some(device) = name.strip_prefix(r"\\.\") {
            if !device.is_empty() && device.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                return Ok(name.to_string());
            }
        }
        return Err(bad());
    }
    let Some(rest) = name.strip_prefix("/dev/") else {
        return Err(bad());
    };
    let ok_part = |p: &str| !p.is_empty() && p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:+".contains(&b));
    if rest.split('/').all(ok_part) {
        Ok(name.to_string())
    } else {
        Err(bad())
    }
}

/// A port on this computer, for the server form's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortInfo {
    pub name: String,
    /// What it is, when the system says: a USB adapter's product name.
    pub label: Option<String>,
}

/// Names in a person's order: COM2 before COM10.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn natural_key(name: &str) -> (String, u64) {
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (stem, num) = name.split_at(name.len() - digits);
    (stem.to_ascii_lowercase(), num.parse().unwrap_or(0))
}

/// The ports to offer, sorted. On macOS only the call-out devices (cu.*):
/// opening a tty.* waits for a carrier a console cable never raises.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn tidy_ports(mut ports: Vec<PortInfo>, macos: bool) -> Vec<PortInfo> {
    if macos {
        ports.retain(|p| !p.name.starts_with("/dev/tty."));
    }
    ports.sort_by_key(|p| natural_key(&p.name));
    ports.dedup_by(|a, b| a.name == b.name);
    ports
}

/// Per tab (session id): its open port, while it has one.
pub type Open = std::sync::Arc<tokio::sync::Mutex<std::collections::HashMap<String, Control>>>;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use desktop::*;
#[cfg(target_os = "ios")]
pub use phone::*;
#[cfg(target_os = "android")]
pub use android::*;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use super::*;
    use std::io::{ErrorKind, Read};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, oneshot, watch};

    /// How long a read or write waits before looking whether the port should
    /// close.
    const POLL: Duration = Duration::from_millis(20);
    /// How long the reader rests when nothing has come in (see `read_waiting`).
    const LOOK: Duration = Duration::from_millis(5);
    /// How long a break holds the line (Cisco's password recovery wants one
    /// of at least a quarter second).
    pub const BREAK: Duration = Duration::from_millis(500);

    /// This computer's serial ports, as the system lists them.
    pub fn list_ports() -> Vec<PortInfo> {
        // The crate's Linux list panics when /sys/class/tty isn't there (a
        // sandbox without /sys).
        if cfg!(target_os = "linux") && !std::path::Path::new("/sys/class/tty").is_dir() {
            return Vec::new();
        }
        let found = std::panic::catch_unwind(serialport::available_ports).ok().and_then(Result::ok).unwrap_or_default();
        let ports = found
            .into_iter()
            .filter(|p| !is_empty_uart(&p.port_name))
            .map(|p| PortInfo {
                label: match p.port_type {
                    serialport::SerialPortType::UsbPort(usb) => usb.product.or(usb.manufacturer).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                    serialport::SerialPortType::BluetoothPort => Some("Bluetooth".into()),
                    _ => None,
                },
                name: p.port_name,
            })
            .collect();
        tidy_ports(ports, cfg!(target_os = "macos"))
    }

    /// Linux keeps a ttyS for each 16550 slot whether a UART sits there or
    /// not; an empty one says type 0.
    fn is_empty_uart(name: &str) -> bool {
        if !cfg!(target_os = "linux") {
            return false;
        }
        let Some(dev) = name.strip_prefix("/dev/").filter(|d| d.starts_with("ttyS")) else {
            return false;
        };
        std::fs::read_to_string(format!("/sys/class/tty/{dev}/type")).map(|t| t.trim() == "0").unwrap_or(false)
    }

    /// A break to hold for this long, and where to say whether the port took it.
    type BreakAsk = (Duration, oneshot::Sender<Result<(), String>>);

    /// An open port, for the tab: a break to send, and its closing.
    #[derive(Clone)]
    pub struct Control {
        brk: mpsc::Sender<BreakAsk>,
        stop: Arc<AtomicBool>,
        released: watch::Receiver<bool>,
    }

    impl Control {
        /// Hold the line in break for `BREAK`; Ok once the port has done it.
        pub async fn send_break(&self) -> Result<(), String> {
            if *self.released.borrow() {
                return Err("The port is closed".into());
            }
            let (tx, rx) = oneshot::channel();
            self.brk.try_send((BREAK, tx)).map_err(|_| "The port is closed".to_string())?;
            match tokio::time::timeout(BREAK + Duration::from_secs(2), rx).await {
                Ok(Ok(done)) => done.map_err(|e| format!("The port couldn't send a break: {e}")),
                _ => Err("The port is closed".into()),
            }
        }

        /// Wait (up to `limit`) until the port is closed and the system has
        /// it back, so that it can be opened again. It closes by itself once
        /// its terminal ends; `force` tells it to close now.
        pub async fn wait_closed(&mut self, limit: Duration, force: bool) -> bool {
            if force {
                self.stop.store(true, Ordering::SeqCst);
            }
            tokio::time::timeout(limit, self.released.wait_for(|r| *r)).await.is_ok_and(|r| r.is_ok())
        }
    }

    /// What went wrong opening a port, in words a person can act on.
    fn describe(name: &str, e: &serialport::Error) -> String {
        use serialport::ErrorKind as K;
        match e.kind() {
            // Windows says this for a missing port and for one that another
            // program has open; Linux and macOS for one that is in use.
            K::NoDevice if cfg!(windows) => format!("Couldn't open {name}: it isn't there, or another program has it open."),
            K::NoDevice => format!("Couldn't open {name}: another program has it open."),
            K::Io(ErrorKind::NotFound) => format!("{name} isn't there. Is the adapter plugged in?"),
            K::Io(ErrorKind::PermissionDenied) if cfg!(target_os = "linux") => format!(
                "No permission to open {name}. Add your user to the dialout group (uucp on Arch), then sign out and in again."
            ),
            K::Io(ErrorKind::PermissionDenied) => format!("No permission to open {name}."),
            K::InvalidInput => format!("{name} doesn't take these settings: {}", e.description),
            _ => format!("Couldn't open {name}: {}", e.description),
        }
    }

    /// What the reader needs of a port.
    pub(super) trait Incoming: Read {
        /// How many bytes have come in and wait to be read.
        fn waiting(&self) -> std::io::Result<u32>;
    }

    impl Incoming for Box<dyn serialport::SerialPort> {
        fn waiting(&self) -> std::io::Result<u32> {
            Ok(self.bytes_to_read()?)
        }
    }

    /// Read what has come in, and never wait in the read for more. On Windows
    /// the port is one file that does one thing at a time, and nobody keeps
    /// the turns: a reader that waits in one read after the other gets in again
    /// before a write that has been waiting, over and over, and a typed key
    /// went out seconds later (#481). Resting out here leaves the port free.
    /// Nothing there is `TimedOut`, as from a read.
    pub(super) fn read_waiting(port: &mut impl Incoming, buf: &mut [u8]) -> std::io::Result<usize> {
        if port.waiting()? == 0 {
            std::thread::sleep(LOOK);
            return Err(ErrorKind::TimedOut.into());
        }
        port.read(buf)
    }

    /// Open `name` with `settings`. Blocking (run it off the async threads);
    /// `rt` drives the bridge. The stream ends when the port does (unplugged,
    /// or an error), and dropping it closes the port.
    pub fn open(name: &str, settings: &Settings, rt: tokio::runtime::Handle) -> Result<(Box<dyn crate::telnet::Duplex>, Control), String> {
        let port = serialport::new(name, settings.baud)
            .data_bits(match settings.data_bits {
                5 => serialport::DataBits::Five,
                6 => serialport::DataBits::Six,
                7 => serialport::DataBits::Seven,
                _ => serialport::DataBits::Eight,
            })
            .parity(match settings.parity {
                Parity::None => serialport::Parity::None,
                Parity::Odd => serialport::Parity::Odd,
                Parity::Even => serialport::Parity::Even,
            })
            .stop_bits(if settings.stop_bits == 2 { serialport::StopBits::Two } else { serialport::StopBits::One })
            .flow_control(match settings.flow {
                Flow::None => serialport::FlowControl::None,
                Flow::Software => serialport::FlowControl::Software,
                Flow::Hardware => serialport::FlowControl::Hardware,
            })
            .timeout(POLL)
            // As a terminal program does: the far end sees a terminal there.
            .dtr_on_open(true)
            .open()
            .map_err(|e| describe(name, &e))?;
        let mut reader = port.try_clone().map_err(|e| describe(name, &e))?;
        let mut writer = port;

        let (page_side, bridge_side) = tokio::io::duplex(64 * 1024);
        let (mut from_page, mut to_page) = tokio::io::split(bridge_side);
        let stop = Arc::new(AtomicBool::new(false));
        let (brk_tx, mut brk_rx) = mpsc::channel::<BreakAsk>(4);
        let (released_tx, released_rx) = watch::channel(false);

        // The port → the page, until either ends.
        let read_stop = Arc::clone(&stop);
        let read_rt = rt.clone();
        let read_thread = std::thread::Builder::new()
            .name("serial-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                while !read_stop.load(Ordering::SeqCst) {
                    // Elsewhere a read holds up no write.
                    let read = if cfg!(windows) { read_waiting(&mut reader, &mut buf) } else { reader.read(&mut buf) };
                    match read {
                        Ok(0) => break,
                        Ok(n) => {
                            if read_rt.block_on(to_page.write_all(&buf[..n])).is_err() {
                                break;
                            }
                        }
                        Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
                        // Unplugged, or the port failed.
                        Err(_) => break,
                    }
                }
                read_stop.store(true, Ordering::SeqCst);
                // `to_page` goes here: the page reads the end.
            })
            .map_err(|e| format!("Couldn't start reading {name}: {e}"))?;

        // The page → the port, and breaks. This thread outlives the reader
        // and says when the port is closed.
        let write_stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("serial-write".into())
            .spawn(move || {
                rt.block_on(async {
                    let mut buf = vec![0u8; 4096];
                    let mut tick = tokio::time::interval(POLL * 5);
                    loop {
                        tokio::select! {
                            n = from_page.read(&mut buf) => match n {
                                // The tab closed its terminal, or let the
                                // connection go before opening one.
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if write_all(&mut *writer, &buf[..n], &write_stop).is_err() {
                                        break;
                                    }
                                }
                            },
                            Some((hold, done)) = brk_rx.recv() => {
                                let held = writer.set_break();
                                if held.is_ok() {
                                    tokio::time::sleep(hold).await;
                                    let _ = writer.clear_break();
                                }
                                let _ = done.send(held.map_err(|e| e.description));
                            }
                            // A reconnect or the reader asked it to stop.
                            _ = tick.tick() => {
                                if write_stop.load(Ordering::SeqCst) {
                                    break;
                                }
                            }
                        }
                    }
                });
                write_stop.store(true, Ordering::SeqCst);
                let _ = read_thread.join();
                drop(writer);
                let _ = released_tx.send(true);
            })
            .map_err(|e| {
                stop.store(true, Ordering::SeqCst);
                format!("Couldn't start writing to {name}: {e}")
            })?;

        Ok((Box::new(page_side), Control { brk: brk_tx, stop, released: released_rx }))
    }

    /// All of `data` to the port, a piece at a time while flow control holds
    /// it back, unless the port is to close meanwhile.
    pub(super) fn write_all(port: &mut (impl std::io::Write + ?Sized), mut data: &[u8], stop: &AtomicBool) -> std::io::Result<()> {
        while !data.is_empty() {
            match port.write(data) {
                // Held back for as long as a write may wait: Unix says so with
                // TimedOut, Windows with a write of nothing.
                Ok(0) => {
                    if stop.load(Ordering::SeqCst) {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    // Should a driver say it at once, this doesn't spin.
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(n) => {
                    data = &data[n..];
                    // A long paste goes out in many writes: the reader gets in
                    // between them (see `read_waiting`).
                    if cfg!(windows) && !data.is_empty() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                    if stop.load(Ordering::SeqCst) {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod held_back_tests {
    use super::desktop::write_all;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A port whose far end holds the line for the first `held` writes, as
    /// Windows tells it: nothing written, and no error.
    struct Held {
        held: usize,
        got: Vec<u8>,
        stop_at: Option<(usize, &'static AtomicBool)>,
    }

    impl std::io::Write for Held {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if self.held > 0 {
                self.held -= 1;
                if let Some((_, stop)) = self.stop_at.filter(|(at, _)| *at == self.held) {
                    stop.store(true, Ordering::SeqCst);
                }
                return Ok(0);
            }
            let n = data.len().min(3);
            self.got.extend_from_slice(&data[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn flow_control_delays_a_write_and_does_not_end_the_port() {
        let mut port = Held { held: 5, got: Vec::new(), stop_at: None };
        write_all(&mut port, b"show version\r", &AtomicBool::new(false)).unwrap();
        assert_eq!(port.got, b"show version\r");
    }

    #[test]
    fn a_write_held_back_ends_when_the_port_is_to_close() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let mut port = Held { held: usize::MAX, got: Vec::new(), stop_at: Some((usize::MAX - 4, &STOP)) };
        assert!(write_all(&mut port, b"x", &STOP).is_err());
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod reader_tests {
    use super::desktop::{read_waiting, Incoming};
    use std::io::{Error, ErrorKind, Read};

    /// A port with these bytes waiting, or one that is gone. A read with
    /// nothing there would keep a typed key from going out.
    struct Port(Option<&'static [u8]>);

    impl Read for Port {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let waiting = self.0.filter(|w| !w.is_empty()).expect("read with nothing waiting");
            let n = waiting.len().min(buf.len());
            buf[..n].copy_from_slice(&waiting[..n]);
            self.0 = Some(&waiting[n..]);
            Ok(n)
        }
    }

    impl Incoming for Port {
        fn waiting(&self) -> std::io::Result<u32> {
            self.0.map(|w| w.len() as u32).ok_or_else(|| Error::from(ErrorKind::BrokenPipe))
        }
    }

    #[test]
    fn the_reader_never_sits_in_a_read() {
        let mut port = Port(Some(b"login: "));
        let mut buf = [0u8; 4];
        assert_eq!(read_waiting(&mut port, &mut buf).unwrap(), 4);
        assert_eq!(&buf, b"logi");
        assert_eq!(read_waiting(&mut port, &mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"n: ");
        assert_eq!(read_waiting(&mut port, &mut buf).unwrap_err().kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn a_port_that_is_gone_ends_the_reader() {
        assert_eq!(read_waiting(&mut Port(None), &mut [0u8; 4]).unwrap_err().kind(), ErrorKind::BrokenPipe);
    }
}

/// Android (#479): USB serial adapters through UsbSerial.kt (usb-serial-for-
/// android), reached over the app's plugin (android_bridge). The port is
/// bridged into the same kind of byte stream as on a computer: a task takes
/// what UsbSerial.kt's reader thread got from the adapter (a short wait at a
/// time, so a close is noticed) into it, another writes what the terminal
/// sends; when either side ends, the adapter is closed. An adapter pulled out
/// ends the stream, as on a computer.
#[cfg(target_os = "android")]
mod android {
    use super::*;
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tauri::AppHandle;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::watch;

    /// How long a break holds the line, as on a computer.
    pub const BREAK: Duration = Duration::from_millis(500);
    /// How long one read waits for something to come in before it is asked again.
    const READ_WAIT_MS: u64 = 200;
    /// How long one write may wait while flow control holds the line, before
    /// the rest is sent again (or the port closes meanwhile).
    const WRITE_WAIT_MS: u64 = 500;

    #[derive(Deserialize)]
    struct Listed {
        ports: Vec<PortInfo>,
    }
    #[derive(Deserialize)]
    struct Opened {
        id: i64,
    }
    #[derive(Deserialize)]
    struct Got {
        data: String,
    }
    #[derive(Deserialize)]
    struct Wrote {
        written: usize,
    }

    async fn call<T: serde::de::DeserializeOwned>(app: &AppHandle, command: &str, args: Value) -> Result<T, String> {
        crate::android_bridge::call::<T>(app, command, args).await
    }

    /// The adapters plugged in now (none when the phone can't host USB).
    pub async fn list_ports(app: &AppHandle) -> Vec<PortInfo> {
        call::<Listed>(app, "usbSerialPorts", serde_json::json!({})).await.map(|l| l.ports).unwrap_or_default()
    }

    /// An open adapter, for the tab: a break to send, and its closing.
    #[derive(Clone)]
    pub struct Control {
        app: AppHandle,
        id: i64,
        stop: Arc<AtomicBool>,
        released: watch::Receiver<bool>,
    }

    impl Control {
        pub async fn send_break(&self) -> Result<(), String> {
            if self.stop.load(Ordering::SeqCst) {
                return Err("The port is closed".into());
            }
            call::<Value>(&self.app, "usbSerialBreak", serde_json::json!({ "id": self.id, "ms": BREAK.as_millis() as u64 }))
                .await
                .map(|_| ())
        }

        /// Wait (up to `limit`) until the adapter is closed; `force` closes it now.
        pub async fn wait_closed(&mut self, limit: Duration, force: bool) -> bool {
            if force {
                self.stop.store(true, Ordering::SeqCst);
            }
            tokio::time::timeout(limit, self.released.wait_for(|done| *done)).await.is_ok_and(|r| r.is_ok())
        }
    }

    /// Opens the adapter `name` (Android asks the user the first time) with
    /// `settings`, as a byte stream for the tab's terminal.
    pub async fn open(app: &AppHandle, name: &str, settings: &Settings) -> Result<(Box<dyn crate::telnet::Duplex>, Control), String> {
        let parity = match settings.parity {
            Parity::None => "none",
            Parity::Odd => "odd",
            Parity::Even => "even",
        };
        let flow = match settings.flow {
            Flow::None => "none",
            Flow::Software => "software",
            Flow::Hardware => "hardware",
        };
        let args = serde_json::json!({
            "port": name, "baud": settings.baud, "dataBits": settings.data_bits, "stopBits": settings.stop_bits, "parity": parity, "flow": flow,
        });
        let id = call::<Opened>(app, "usbSerialOpen", args).await?.id;
        let (page_side, bridge_side) = tokio::io::duplex(64 * 1024);
        let (mut from_page, mut to_page) = tokio::io::split(bridge_side);
        let stop = Arc::new(AtomicBool::new(false));
        let (released_tx, released_rx) = watch::channel(false);

        let (read_app, read_stop) = (app.clone(), Arc::clone(&stop));
        let reader = tokio::spawn(async move {
            while !read_stop.load(Ordering::SeqCst) {
                match call::<Got>(&read_app, "usbSerialRead", serde_json::json!({ "id": id, "ms": READ_WAIT_MS })).await {
                    Ok(got) if !got.data.is_empty() => match B64.decode(got.data.as_bytes()) {
                        Ok(bytes) => {
                            if to_page.write_all(&bytes).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    Ok(_) => {}
                    // Pulled out, or closed.
                    Err(_) => break,
                }
            }
            read_stop.store(true, Ordering::SeqCst);
            let _ = to_page.shutdown().await;
        });

        let (write_app, write_stop) = (app.clone(), Arc::clone(&stop));
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                tokio::select! {
                    n = from_page.read(&mut buf) => match n {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if write_all(&write_app, id, &buf[..n], &write_stop).await.is_err() {
                                break;
                            }
                        }
                    },
                    // A reconnect, or the reader stopped.
                    () = tokio::time::sleep(Duration::from_millis(100)) => {
                        if write_stop.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
            }
            write_stop.store(true, Ordering::SeqCst);
            let _ = reader.await;
            let _ = call::<Value>(&write_app, "usbSerialClose", serde_json::json!({ "id": id })).await;
            let _ = released_tx.send(true);
        });
        Ok((Box::new(page_side), Control { app: app.clone(), id, stop, released: released_rx }))
    }

    /// All of `data` to the adapter, the rest again each time flow control
    /// held it back, unless the port is to close meanwhile (as on a computer).
    async fn write_all(app: &AppHandle, id: i64, mut data: &[u8], stop: &AtomicBool) -> Result<(), String> {
        while !data.is_empty() {
            if stop.load(Ordering::SeqCst) {
                return Err("The port is closing".into());
            }
            let args = serde_json::json!({ "id": id, "data": B64.encode(data), "ms": WRITE_WAIT_MS });
            let wrote = call::<Wrote>(app, "usbSerialWrite", args).await?;
            data = &data[wrote.written.min(data.len())..];
        }
        Ok(())
    }
}

/// iOS: no serial ports an app may open.
#[cfg(target_os = "ios")]
mod phone {
    use super::*;
    use std::time::Duration;

    /// What an iPhone or iPad says: it has no serial ports to open.
    const UNSUPPORTED: &str = "Serial ports work in the desktop app (Windows, macOS, Linux) and on Android.";

    #[derive(Clone)]
    pub struct Control;

    impl Control {
        pub async fn send_break(&self) -> Result<(), String> {
            Err(UNSUPPORTED.into())
        }

        pub async fn wait_closed(&mut self, _limit: Duration, _force: bool) -> bool {
            true
        }
    }

    pub fn list_ports() -> Vec<PortInfo> {
        Vec::new()
    }

    pub fn open(_name: &str, _settings: &Settings, _rt: tokio::runtime::Handle) -> Result<(Box<dyn crate::telnet::Duplex>, Control), String> {
        Err(UNSUPPORTED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_to_9600_8n1() {
        let s = Settings::default();
        assert_eq!(s.summary(), "9600 8N1");
        assert_eq!(Settings::parse(None), s);
        assert_eq!(Settings::parse(Some("")), s);
        assert_eq!(Settings::parse(Some("not json")), s);
    }

    #[test]
    fn settings_round_trip() {
        let s = Settings { baud: 115_200, data_bits: 7, parity: Parity::Even, stop_bits: 2, flow: Flow::Hardware, ..Settings::default() };
        assert_eq!(Settings::parse(Some(&s.to_json())), s);
        assert_eq!(s.summary(), "115200 7E2 RTS/CTS");
        let x = Settings { flow: Flow::Software, parity: Parity::Odd, ..Settings::default() };
        assert_eq!(x.summary(), "9600 8O1 XON/XOFF");
        assert_eq!(s.to_json(), r#"{"baud":115200,"dataBits":7,"parity":"even","stopBits":2,"flow":"hardware","localEcho":false,"enter":"cr"}"#);
        // #479: local echo and Enter go with them; settings saved before them read as before.
        let e = Settings { local_echo: true, enter: Enter::Crlf, ..s };
        assert_eq!(Settings::parse(Some(&e.to_json())), e);
        assert_eq!(Settings::parse(Some(r#"{"baud":115200,"dataBits":7,"parity":"even","stopBits":2,"flow":"hardware"}"#)), s);
        assert_eq!(Settings::parse(Some(r#"{"enter":"LF","localEcho":"yes"}"#)), Settings { enter: Enter::Lf, ..Settings::default() });
    }

    #[test]
    fn android_adapter_names_are_checked() {
        for ok in ["usb:0403:6001", "USB:10C4:EA60", "usb:1a86:7523#2", "usb:0403:6011/3", "usb:0403:6011#2/1"] {
            assert_eq!(check_usb_name(ok), Ok(ok.to_ascii_lowercase()), "{ok}");
        }
        for bad in ["", "usb:", "COM3", "/dev/ttyUSB0", "usb:403:6001", "usb:0403:600g", "usb:0403:6001#", "usb:0403:6001/x", "usb:0403:6001#2#3", "usb:0403-6001", "usb:0403:6001/1234"] {
            assert!(check_usb_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn typed_keys_go_out_with_the_chosen_enter_and_echo_when_asked() {
        let t = |local_echo, enter| Typing { local_echo, enter };
        // As before: what is typed goes out as it is, nothing is shown here.
        assert_eq!(typed(b"ls\r", t(false, Enter::Cr)), (b"ls\r".to_vec(), Vec::new()));
        assert_eq!(typed(b"ls\r", t(false, Enter::Lf)).0, b"ls\n");
        assert_eq!(typed(b"ls\r", t(false, Enter::Crlf)).0, b"ls\r\n");
        assert_eq!(typed(b"a\rb\r", t(false, Enter::Crlf)).0, b"a\r\nb\r\n", "a paste of several lines");
        // Echo: the text, a new line for Enter, a rub-out for Backspace (both kinds).
        assert_eq!(typed(b"ab\r", t(true, Enter::Lf)), (b"ab\n".to_vec(), b"ab\r\n".to_vec()));
        assert_eq!(typed(b"\x7f", t(true, Enter::Cr)).1, b"\x08 \x08");
        assert_eq!(typed(b"\x08", t(true, Enter::Cr)).1, b"\x08 \x08");
        assert_eq!(typed("é\t".as_bytes(), t(true, Enter::Cr)).1, "é\t".as_bytes(), "UTF-8 and Tab");
        // A key's escape sequence and other controls go out, but aren't shown.
        assert_eq!(typed(b"\x1b[A", t(true, Enter::Cr)), (b"\x1b[A".to_vec(), Vec::new()));
        assert_eq!(typed(b"\x03", t(true, Enter::Cr)), (b"\x03".to_vec(), Vec::new()));
        assert_eq!(Settings { local_echo: true, enter: Enter::Lf, ..Settings::default() }.typing(), t(true, Enter::Lf));
    }

    #[test]
    fn a_bad_part_falls_back_alone() {
        let s = Settings::parse(Some(r#"{"baud":10,"dataBits":9,"parity":"mark","stopBits":3,"flow":"magic"}"#));
        assert_eq!(s, Settings::default());
        let s = Settings::parse(Some(r#"{"baud":115200,"dataBits":"8","parity":"EVEN","stopBits":2.5}"#));
        assert_eq!(s, Settings { baud: 115_200, parity: Parity::Even, ..Settings::default() });
        let s = Settings::parse(Some(r#"{"baud":4294967297}"#));
        assert_eq!(s.baud, DEFAULT_BAUD, "a number past u32 isn't cut down to a small one");
        assert_eq!(Settings::parse(Some(r#"[1,2]"#)), Settings::default());
    }

    #[test]
    fn port_names_on_windows() {
        let ok = |n: &str| check_port_name_for(n, true);
        assert_eq!(ok("COM3"), Ok("COM3".into()));
        assert_eq!(ok(" com12 "), Ok("COM12".into()));
        assert_eq!(ok(r"\\.\CNCA0"), Ok(r"\\.\CNCA0".into()));
        for bad in ["", "COM", "COM0", "COM03", "COM1234", "COM3:", "LPT1", "C:\\x", r"\\.\a\b", r"\\server\pipe", "/dev/ttyUSB0", "COM 3", "CO\nM3", "COM3\u{0}"] {
            assert!(ok(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn port_names_elsewhere() {
        let ok = |n: &str| check_port_name_for(n, false);
        for good in ["/dev/ttyUSB0", "/dev/ttyACM1", "/dev/cu.usbserial-1410", "/dev/serial/by-id/usb-FTDI_FT232R_A1-if00-port0", "/dev/pts/7"] {
            assert_eq!(ok(good), Ok(good.into()), "{good:?}");
        }
        for bad in ["", "COM3", "ttyUSB0", "/dev/", "/dev/../etc/passwd", "/dev/./x", "/dev//x", "/etc/passwd", "/dev/tty USB0", "/dev/x;rm", "/dev/x$(y)"] {
            assert!(ok(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ports_sorted_naturally_and_tty_dropped_on_a_mac() {
        let p = |n: &str| PortInfo { name: n.into(), label: None };
        let got = tidy_ports(vec![p("COM10"), p("COM2"), p("COM1"), p("COM2")], false);
        assert_eq!(got.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["COM1", "COM2", "COM10"]);
        let got = tidy_ports(vec![p("/dev/tty.usbserial-1"), p("/dev/cu.usbserial-1"), p("/dev/cu.Bluetooth-Incoming-Port")], true);
        assert_eq!(got.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["/dev/cu.Bluetooth-Incoming-Port", "/dev/cu.usbserial-1"]);
    }
}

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
//! terminal as it is, and what is typed goes out as it is.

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

/// A port's line settings. The usual console setting is the default:
/// 9600 baud, 8 data bits, no parity, 1 stop bit, no flow control (9600 8N1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub baud: u32,
    pub data_bits: u8,
    pub parity: Parity,
    pub stop_bits: u8,
    pub flow: Flow,
}

impl Default for Settings {
    fn default() -> Self {
        Self { baud: DEFAULT_BAUD, data_bits: 8, parity: Parity::None, stop_bits: 1, flow: Flow::None }
    }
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
        }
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
    check_port_name_for(name, cfg!(windows))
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
#[cfg(any(target_os = "android", target_os = "ios"))]
pub use phone::*;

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
    /// close. On Windows a read and a write on one port take turns, so this is
    /// also the most a key waits behind a read.
    const POLL: Duration = Duration::from_millis(20);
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
                    match reader.read(&mut buf) {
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
    fn write_all(port: &mut dyn serialport::SerialPort, mut data: &[u8], stop: &AtomicBool) -> std::io::Result<()> {
        while !data.is_empty() {
            match port.write(data) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => data = &data[n..],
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

/// A phone has no serial ports: the same calls, none of them opens one.
#[cfg(any(target_os = "android", target_os = "ios"))]
mod phone {
    use super::*;
    use std::time::Duration;

    /// What a phone says: it has no serial ports to open.
    const UNSUPPORTED: &str = "Serial ports work in the desktop app (Windows, macOS, Linux).";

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
        let s = Settings { baud: 115_200, data_bits: 7, parity: Parity::Even, stop_bits: 2, flow: Flow::Hardware };
        assert_eq!(Settings::parse(Some(&s.to_json())), s);
        assert_eq!(s.summary(), "115200 7E2 RTS/CTS");
        let x = Settings { flow: Flow::Software, parity: Parity::Odd, ..Settings::default() };
        assert_eq!(x.summary(), "9600 8O1 XON/XOFF");
        assert_eq!(s.to_json(), r#"{"baud":115200,"dataBits":7,"parity":"even","stopBits":2,"flow":"hardware"}"#);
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

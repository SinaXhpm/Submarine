// A serial port node's line settings (#451), as the backend keeps them in the
// node's `serial` column (src-tauri/src/serial.rs `Settings`): synced with the
// profile, since they belong to the device at the cable's far end. The port's
// name is the node's host (COM3, /dev/ttyUSB0).

export type SerialParity = "none" | "odd" | "even";
export type SerialFlow = "none" | "software" | "hardware";
/** What Enter sends (#479). */
export type SerialEnter = "cr" | "lf" | "crlf";

export interface SerialSettings {
  baud: number;
  dataBits: number;
  parity: SerialParity;
  stopBits: number;
  flow: SerialFlow;
  /** Show what is typed, for a device that doesn't send it back (#479). */
  localEcho: boolean;
  enter: SerialEnter;
}

/** The usual console setting: 9600 8N1, no flow control. */
export const DEFAULT_SERIAL: SerialSettings = { baud: 9600, dataBits: 8, parity: "none", stopBits: 1, flow: "none", localEcho: false, enter: "cr" };

/** The speeds the form offers; another can be typed. */
export const BAUD_RATES = [1200, 2400, 4800, 9600, 19200, 38400, 57600, 74880, 115200, 230400, 460800, 921600];
export const MIN_BAUD = 50;
export const MAX_BAUD = 4_000_000;

/** The settings in a node from get_servers, each part checked as the backend does. */
export function serialOf(value: unknown): SerialSettings {
  const v = (value && typeof value === "object" ? value : {}) as Record<string, unknown>;
  const int = (x: unknown) => (typeof x === "number" && Number.isInteger(x) ? x : NaN);
  const baud = int(v.baud);
  const dataBits = int(v.dataBits);
  const stopBits = int(v.stopBits);
  return {
    baud: baud >= MIN_BAUD && baud <= MAX_BAUD ? baud : DEFAULT_SERIAL.baud,
    dataBits: dataBits >= 5 && dataBits <= 8 ? dataBits : DEFAULT_SERIAL.dataBits,
    parity: v.parity === "odd" || v.parity === "even" ? v.parity : "none",
    stopBits: stopBits === 2 ? 2 : 1,
    flow: v.flow === "software" || v.flow === "hardware" ? v.flow : "none",
    localEcho: v.localEcho === true,
    enter: v.enter === "lf" || v.enter === "crlf" ? v.enter : "cr",
  };
}

/** The short form: "9600 8N1", with the flow control after it. */
export function serialSummary(s: SerialSettings): string {
  const parity = s.parity === "odd" ? "O" : s.parity === "even" ? "E" : "N";
  const flow = s.flow === "software" ? " XON/XOFF" : s.flow === "hardware" ? " RTS/CTS" : "";
  return `${s.baud} ${s.dataBits}${parity}${s.stopBits}${flow}`;
}

/** A port on this computer, from serial_ports. */
export interface SerialPortInfo {
  name: string;
  label: string | null;
}

/**
 * The network port a serial node keeps in its row. It has none, but the
 * column must hold 1-65535 (add_server), and an older version that doesn't
 * know serial ports shows the node as an SSH server at this "port".
 */
export const SERIAL_ROW_PORT = 1;

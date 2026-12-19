// A serial port's name on this computer (#479). The node's port (its host) is
// synced with it; a port's name differs from one computer to another (COM3
// here, /dev/ttyUSB0 there), so each device may keep its own, here, by the
// server's sync id. The tab passes it to serial_connect; with none, the node's.
const KEY = "submarine-serial-ports";

const readAll = (): Record<string, unknown> => {
  try {
    const parsed = JSON.parse(localStorage.getItem(KEY) || "{}");
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
};

/** The server's port on this computer, empty for none. */
export function readSerialPortHere(uuid?: string | null): string {
  const kept = uuid ? readAll()[uuid] : undefined;
  return typeof kept === "string" ? kept : "";
}

export function writeSerialPortHere(uuid: string, port: string): void {
  const all = readAll();
  const kept = port.trim();
  if (kept) all[uuid] = kept;
  else delete all[uuid];
  try {
    if (Object.keys(all).length) localStorage.setItem(KEY, JSON.stringify(all));
    else localStorage.removeItem(KEY);
  } catch {
    // Best-effort, same as the other per-device prefs.
  }
}

export const forgetSerialPortHere = (uuid: string) => writeSerialPortHere(uuid, "");

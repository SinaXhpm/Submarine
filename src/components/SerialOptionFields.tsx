import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { RotateCw } from "lucide-react";
import { ChoiceRow, SwitchRow } from "./FormRows";
import { BAUD_RATES, type SerialEnter, type SerialFlow, type SerialParity, type SerialPortInfo, type SerialSettings } from "../util/serialSettings";
import { IS_ANDROID, IS_IOS, IS_MAC, IS_WINDOWS } from "../util/platform";
import { tk, useT } from "../i18n";

// A serial port node's port and line settings (#451), as the server form
// shows them. The port's name is the node's host; the settings sync with it
// (util/serialSettings). On Android the ports are USB serial adapters (#479,
// "usb:VVVV:PPPP"); an iPhone has none to list.

const PARITY_CHOICES: { value: SerialParity; label: string }[] = [
  { value: "none", label: tk("None|parity") },
  { value: "odd", label: tk("Odd|parity") },
  { value: "even", label: tk("Even|parity") },
];
const FLOW_CHOICES: { value: SerialFlow; label: string }[] = [
  { value: "none", label: tk("None|flow control") },
  { value: "software", label: tk("XON/XOFF (software)") },
  { value: "hardware", label: tk("RTS/CTS (hardware)") },
];

// What Enter sends (#479): the bytes' own names, the same in every language.
const ENTER_CHOICES: { value: SerialEnter; label: string }[] = [
  { value: "cr", label: "CR" },
  { value: "lf", label: "LF" },
  { value: "crlf", label: "CR LF" },
];

const EXAMPLE_PORT = IS_WINDOWS ? "COM3" : IS_MAC ? "/dev/cu.usbserial-1410" : IS_ANDROID ? "usb:0403:6001" : "/dev/ttyUSB0";

/** The port's name: typed, or picked from the ports this computer has. */
export function SerialPortField({ open, port, onPort, here = false }: {
  open: boolean;
  port: string;
  onPort: (name: string) => void;
  /** This computer's own port (#479): kept on this device only, no list of ports (the field above has it). */
  here?: boolean;
}) {
  const t = useT();
  const id = here ? "serial-port-here" : "serial-port";
  // null until the first answer.
  const [ports, setPorts] = useState<SerialPortInfo[] | null>(null);
  const [looking, setLooking] = useState(false);
  const look = useCallback(() => {
    if (IS_IOS) return;
    setLooking(true);
    invoke<SerialPortInfo[]>("serial_ports")
      .then((found) => setPorts(Array.isArray(found) ? found : []), () => setPorts([]))
      .finally(() => setLooking(false));
  }, []);
  useEffect(() => {
    if (open && !here) look();
  }, [open, look, here]);

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-3">
        <label htmlFor={id} className="text-[11px] font-bold text-zinc-400 ml-1">{here ? (IS_ANDROID ? t("Port on this device") : t("Port on this computer")) : t("Serial port")}</label>
        {!IS_IOS && !here && (
          <button
            type="button"
            onClick={look}
            disabled={looking}
            title={t("Look for ports again")}
            className="h-7 sm:h-6 px-2 inline-flex items-center gap-1 rounded-md text-[11px] font-semibold text-zinc-400 hover:text-zinc-200 hover:bg-white/5 disabled:opacity-50 transition-colors"
          >
            <RotateCw size={11} className={looking ? "animate-spin-brief" : ""} aria-hidden="true" />
            {t("Refresh")}
          </button>
        )}
      </div>
      <input
        id={id}
        type="text"
        value={port}
        onChange={(e) => onPort(e.target.value)}
        placeholder={here ? t("The port above") : EXAMPLE_PORT}
        autoCapitalize="none"
        autoCorrect="off"
        spellCheck={false}
        className="w-full h-9 bg-shade-1a1a1e rounded-lg px-3 text-[12px] text-white font-mono border border-white/10 outline-none focus:border-primary/50 focus:bg-shade-232328 transition-all shadow-inner"
      />
      {here && (
        <p className="text-[10.5px] text-zinc-500 leading-snug ml-1">
          {IS_ANDROID
            ? t("Kept on this device only, as a port's name differs from one device to another. Empty: the port above.")
            : t("Kept on this computer only, as a port's name differs from one computer to another. Empty: the port above.")}
        </p>
      )}
      {!here && ports !== null && ports.length === 0 && (
        <p className="text-[10.5px] text-zinc-500 leading-snug ml-1">
          {IS_ANDROID ? t("No USB serial adapters found. Plug one in with an OTG cable, then Refresh.") : t("No serial ports found on this computer. Plug the adapter in, then Refresh.")}
        </p>
      )}
      {!here && ports !== null && ports.length > 0 && (
        <div className="flex flex-wrap gap-1.5" aria-label={IS_ANDROID ? t("USB adapters plugged in") : t("Ports on this computer")} data-serial-ports>
          {ports.map((p) => (
            <button
              key={p.name}
              type="button"
              aria-pressed={port.trim() === p.name}
              onClick={() => onPort(p.name)}
              title={p.label ? `${p.name} · ${p.label}` : p.name}
              className={`max-w-full min-h-10 sm:min-h-7 px-2 py-1 rounded-md border text-[11px] text-left truncate transition-colors ${
                port.trim() === p.name ? "border-primary/40 bg-primary/15 text-primary" : "border-white/10 bg-white/[0.03] text-zinc-300 hover:bg-white/[0.07]"
              }`}
            >
              <span className="font-mono">{p.name}</span>
              {p.label && <span className="text-zinc-500"> · {p.label}</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/** Speed, data bits, parity, stop bits, flow control, what Enter sends and local echo. */
export function SerialLineFields({ s, set }: { s: SerialSettings; set: (patch: Partial<SerialSettings>) => void }) {
  const t = useT();
  // A speed set elsewhere that the list doesn't have stays choosable.
  const rates = BAUD_RATES.includes(s.baud) ? BAUD_RATES : [...BAUD_RATES, s.baud].sort((a, b) => a - b);
  return (
    <div className="space-y-2.5">
      <ChoiceRow
        label={t("Speed (baud)")}
        hint={t("Most consoles of switches and routers use 9600; boards often 115200.")}
        value={s.baud}
        onChange={(v) => set({ baud: Number(v) })}
        choices={rates.map((r) => ({ value: r, label: String(r) }))}
      />
      <ChoiceRow
        label={t("Data bits")}
        value={s.dataBits}
        onChange={(v) => set({ dataBits: Number(v) })}
        choices={[8, 7, 6, 5].map((b) => ({ value: b, label: String(b) }))}
      />
      <ChoiceRow label={t("Parity")} value={s.parity} onChange={(v) => set({ parity: v as SerialParity })} choices={PARITY_CHOICES} />
      <ChoiceRow
        label={t("Stop bits")}
        value={s.stopBits}
        onChange={(v) => set({ stopBits: Number(v) })}
        choices={[1, 2].map((b) => ({ value: b, label: String(b) }))}
      />
      <ChoiceRow label={t("Flow control")} value={s.flow} onChange={(v) => set({ flow: v as SerialFlow })} choices={FLOW_CHOICES} />
      <ChoiceRow label={t("Enter sends")} value={s.enter} onChange={(v) => set({ enter: v as SerialEnter })} choices={ENTER_CHOICES} />
      <SwitchRow
        label={t("Local echo")}
        hint={t("Shows what you type, for a device that doesn't send it back.")}
        checked={s.localEcho}
        onChange={(localEcho) => set({ localEcho })}
      />
    </div>
  );
}

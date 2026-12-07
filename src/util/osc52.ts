// Text a program on the server copies with OSC 52 (tmux, Vim, Neovim): the
// clipboards it names, then the text in base64. A read ("?") gets no answer.
import { invoke } from "@tauri-apps/api/core";

// Settings → Terminal → "Let programs on the server copy to the clipboard".
// Off unless turned on: any output, a file shown with cat or a login message,
// could change this device's clipboard. For this device.
export const SERVER_COPY_KEY = "submarine-terminal-server-copy";

export function readServerCopy(): boolean {
  try {
    return localStorage.getItem(SERVER_COPY_KEY) === "on";
  } catch {
    return false;
  }
}

/** The text in an OSC 52 sequence's data ("" for none). */
export function parseOsc52(data: string): string {
  const at = data.indexOf(";");
  const base64 = at < 0 ? "" : data.slice(at + 1);
  if (!base64 || base64 === "?") return "";
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(base64), (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}

// The backend writes it: no click or key comes with the sequence, and WebKit
// lets the page write only after one.
const writeClipboard = (text: string) => invoke("clipboard_write_text", { text });

// One write at a time, at most one in COPY_GAP_MS, and of what waits only the
// newest: a program that keeps copying, or a server that sends the sequence in
// a loop, can't pile up writes or fill the system's clipboard history. A copy
// goes out at once when none went out just before.
export const COPY_GAP_MS = 250;
let writing = false;
let waiting: string | null = null;

/** Puts `text` a program copied on this device's clipboard ("" does nothing). */
export function copyFromServer(text: string, write: (text: string) => Promise<unknown> = writeClipboard): void {
  if (!text) return;
  if (writing) {
    waiting = text;
    return;
  }
  writing = true;
  const started = Date.now();
  Promise.resolve()
    .then(() => write(text))
    .catch(() => {})
    .finally(() => {
      setTimeout(() => {
        writing = false;
        const next = waiting;
        waiting = null;
        if (next !== null) copyFromServer(next, write);
      }, Math.max(0, COPY_GAP_MS - (Date.now() - started)));
    });
}


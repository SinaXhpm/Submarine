// Terminals on this computer (#442): PowerShell, Command Prompt and the WSL
// distributions the backend finds by itself (local_term.rs). Windows only.
// The Servers page lists them in its "This PC" row; a click opens a tab.
import { invoke } from "@tauri-apps/api/core";
import { IS_WINDOWS } from "./platform";

export type LocalShellKind = "powershell" | "cmd" | "wsl";

export type LocalShell = {
  /** "pwsh", "powershell", "cmd" or "wsl:<distribution>": all the backend takes to open one. */
  id: string;
  name: string;
  kind: LocalShellKind;
  /** The WSL distribution wsl.exe opens by itself. */
  default: boolean;
  /** WSL 1 or 2. */
  version: number | null;
};

// Settings → Connections → "Show this PC's terminals". On unless turned off;
// for this device.
export const SHOW_THIS_PC_KEY = "submarine-show-this-pc";

export function readShowThisPc(): boolean {
  try {
    return localStorage.getItem(SHOW_THIS_PC_KEY) !== "off";
  } catch {
    return true;
  }
}

let listed: Promise<LocalShell[]> | null = null;

/** The shells on this computer: asked once, and again with `refresh` (a WSL distribution added since). */
export function listLocalShells(refresh = false): Promise<LocalShell[]> {
  if (!IS_WINDOWS) return Promise.resolve([]);
  if (!listed || refresh) {
    listed = invoke<LocalShell[]>("local_shells").catch(() => {
      listed = null;
      return [];
    });
  }
  return listed;
}

/** What a shell is called on the page: product and distribution names as they are, Command Prompt in the page's language. */
export function localShellLabel(shell: { kind: string; name: string }, t: (s: string) => string): string {
  return shell.kind === "cmd" ? t("Command Prompt") : shell.name;
}

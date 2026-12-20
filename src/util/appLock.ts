import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { IS_MOBILE } from "./platform";

// The passcode asked for after Submarine was minimized, or not used, for long
// (src-tauri/src/app_lock.rs). The backend decides when the lock screen is up
// and whether a passcode is right, and tells every window. This keeps what it
// said for this window, and tells it when the window is used;
// components/AppLock.tsx draws the lock screen.

/** What brings the lock screen up: so many seconds minimized, so many without
 *  use. null: not for that. */
export type Waits = { minimized_secs: number | null; idle_secs: number | null };

/** As the backend sends it (`Status`). */
export type AppLockStatus = {
  on: boolean;
  waits: Waits;
  digits: boolean;
  locked: boolean;
  /** Too many wrong tries: only the profile's password is taken. */
  password_only: boolean;
  /** This system tells when a window is minimized. A Wayland desktop doesn't. */
  minimize_told: boolean;
};

type Lock = AppLockStatus & {
  /** A phone's app in the background: covered until the backend has said
   *  whether the lock screen is up, so nothing shows in between. */
  covered: boolean;
  /** Sessions still connected when the window was asked to close while
   *  locked. 0: it wasn't. */
  closeAsked: number;
};

let lock: Lock = {
  on: false, waits: { minimized_secs: null, idle_secs: null }, digits: false, locked: false, password_only: false, minimize_told: true,
  covered: false, closeAsked: 0,
};
const listeners = new Set<() => void>();
const subscribe = (f: () => void) => { listeners.add(f); return () => { listeners.delete(f); }; };
const update = (next: Partial<Lock>) => {
  lock = { ...lock, ...next };
  if (!lock.locked) lock.closeAsked = 0;
  listeners.forEach((f) => f());
};

export const useAppLock = (): Lock => useSyncExternalStore(subscribe, () => lock);

/** The lock screen is up. */
export const appLocked = (): boolean => lock.locked;

/** The same, for a component that needs no more: it isn't drawn again when
 *  something else changes. */
export const useAppLocked = (): boolean => useSyncExternalStore(subscribe, appLocked);

/** The window was asked to close with sessions open: the lock screen says so. */
export const closeAskedWhileLocked = (sessions: number) => update({ closeAsked: sessions });

// Counts what the backend told, so an answer asked for before doesn't
// replace it.
let told = 0;
async function refresh() {
  const at = told;
  const status = await invoke<AppLockStatus>("app_lock_status").catch(() => null);
  if (status && told === at) update(status);
}

// What counts as using a window. `input` is for a phone's keyboard, which
// doesn't always send its keys as keys.
const USE = ["keydown", "input", "pointerdown", "pointermove", "wheel"];
/** At most this often the backend is told of it. */
const TELL_USE_EVERY_MS = 2000;
let toldUseAt = -Infinity;
let pointerAt = "";

function noteUse(e: Event) {
  // Only what the user did, not what the app's own code sends.
  if (lock.waits.idle_secs === null || lock.locked || !e.isTrusted) return;
  if (e.type === "pointermove") {
    // The page changing under a still pointer (a terminal's output) can send a
    // move too.
    const { screenX, screenY } = e as PointerEvent;
    const at = `${screenX},${screenY}`;
    if (at === pointerAt) return;
    pointerAt = at;
  }
  const now = performance.now();
  if (now - toldUseAt < TELL_USE_EVERY_MS) return;
  toldUseAt = now;
  void invoke("app_lock_used").catch(() => {});
}

/** Marks the lock screen's element. */
export const LOCK_ATTR = "data-app-lock";
// With Ctrl or ⌘, only what edits the field: not print, find or zoom.
const EDIT_KEYS = /^([acvxz]|Backspace|Delete|Arrow\w+|Home|End)$/i;

// While the lock screen is up, no key gets to the app behind it: its shortcuts
// listen on the window, ahead of anything the lock screen could stop. The
// browser still does its part (typing, Enter sends the form).
function guardKeys(e: Event) {
  if (!lock.locked && !lock.covered) return;
  e.stopImmediatePropagation();
  if (!(e instanceof KeyboardEvent) || e.key === "Tab") return;
  const inside = e.target instanceof Element && !!e.target.closest(`[${LOCK_ATTR}]`);
  const combo = (e.ctrlKey || e.metaKey) && !e.altKey && !EDIT_KEYS.test(e.key);
  // Escape would close the dialog the lock screen is.
  if (!inside || combo || e.key === "Escape") e.preventDefault();
}

/** Once per window, before the app draws (main.tsx). */
export function startAppLock() {
  for (const type of USE) window.addEventListener(type, noteUse, { capture: true, passive: true });
  for (const type of ["keydown", "keypress", "keyup"]) window.addEventListener(type, guardKeys, true);
  void listen<AppLockStatus>("app-lock", (e) => { told += 1; update(e.payload); }).then(refresh, refresh);
  if (IS_MOBILE) {
    void listen<boolean>("app-shown", async (e) => {
      if (!e.payload) {
        if (lock.on) update({ covered: true });
        return;
      }
      if (!lock.covered) return;
      await refresh();
      update({ covered: false });
    });
  }
}

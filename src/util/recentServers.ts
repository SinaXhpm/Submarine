// The servers this device connected to last, newest first, and the ones
// pinned in front of them: the Recent row at the bottom of the Servers page.
// Kept on this device (localStorage), per profile, by the server's sync uuid
// (its id differs from device to device). Only uuids and times: no names or
// addresses outside the profile's vault.

export type RecentServer = { uuid: string; at: number };

// The recent servers kept and shown, the pinned ones not counted.
export const RECENT_MAX = 10;

const PREFIX = "submarine-recent-servers:";
const PIN_PREFIX = "submarine-pinned-servers:";

// Profile names hold only [A-Za-z0-9_-], so ":" keeps the parts apart.
const keyOf = (profile: string) => `${PREFIX}${profile}`;
const pinKeyOf = (profile: string) => `${PIN_PREFIX}${profile}`;

// What is kept for `profile`: well-formed entries only, each server once, in
// the stored order (newest first). At most RECENT_MAX besides the pinned
// servers' (see withRecent).
export function readRecent(profile: string): RecentServer[] {
  try {
    const saved = JSON.parse(localStorage.getItem(keyOf(profile)) || "[]");
    if (!Array.isArray(saved)) return [];
    const seen = new Set<string>();
    const list: RecentServer[] = [];
    for (const e of saved) {
      if (!e || typeof e.uuid !== "string" || !e.uuid || !Number.isFinite(e.at) || seen.has(e.uuid)) continue;
      seen.add(e.uuid);
      list.push({ uuid: e.uuid, at: e.at });
    }
    return list;
  } catch {
    return [];
  }
}

export function writeRecent(profile: string, list: RecentServer[]) {
  try {
    if (list.length > 0) localStorage.setItem(keyOf(profile), JSON.stringify(list));
    else localStorage.removeItem(keyOf(profile));
  } catch { /* storage full or off: the row lasts until the app closes */ }
}

// `list` with `uuid` connected at `at`: first, once, with at most RECENT_MAX
// servers that aren't `pinned` (a pinned server keeps its time, for its
// "Last connected" line, without taking a place). The servers no longer in
// `known` (deleted here or by a sync) give up their place, but only when
// `known` holds `uuid` too: a list still loading, or one from before this
// server was saved, would drop the rest by mistake.
export function withRecent(list: RecentServer[], uuid: string, at: number, known?: ReadonlySet<string>, pinned?: ReadonlySet<string>): RecentServer[] {
  const prune = known?.has(uuid) ? known : null;
  const rest = list.filter((e) => e.uuid !== uuid && (!prune || prune.has(e.uuid)));
  let places = RECENT_MAX;
  return [{ uuid, at }, ...rest].filter((e) => pinned?.has(e.uuid) || places-- > 0);
}

// Pinned servers: first in the row, in the order they were pinned, whatever
// was connected since. Not history: clearing Recent or turning it off leaves
// them; they go when unpinned, or with their server or profile.
export function readPinned(profile: string): string[] {
  try {
    const saved = JSON.parse(localStorage.getItem(pinKeyOf(profile)) || "[]");
    if (!Array.isArray(saved)) return [];
    return [...new Set(saved.filter((u): u is string => typeof u === "string" && u !== ""))];
  } catch {
    return [];
  }
}

export function writePinned(profile: string, list: string[]) {
  try {
    if (list.length > 0) localStorage.setItem(pinKeyOf(profile), JSON.stringify(list));
    else localStorage.removeItem(pinKeyOf(profile));
  } catch { /* storage full or off: the pins last until the app closes */ }
}

// `list` with `uuid` pinned (after the others, or where it already is) or
// unpinned. Pins of servers no longer in `known` go, as in withRecent.
export function withPin(list: string[], uuid: string, pin: boolean, known?: ReadonlySet<string>): string[] {
  const prune = known?.has(uuid) ? known : null;
  const rest = list.filter((u) => (u === uuid ? pin : !prune || prune.has(u)));
  return pin && !rest.includes(uuid) ? [...rest, uuid] : rest;
}

// A deleted profile's: a new profile of the same name starts with none.
export function forgetProfileRecent(profile: string) {
  writeRecent(profile, []);
  writePinned(profile, []);
}

// Settings → Connections → "Keep recent servers". On unless turned off; for
// this device. Off: no list kept for any profile here, and the row shows the
// pinned servers only.
export const SHOW_RECENT_KEY = "submarine-show-recent-servers";

export function readShowRecent(): boolean {
  try {
    return localStorage.getItem(SHOW_RECENT_KEY) !== "off";
  } catch {
    return true;
  }
}

// Every profile's list on this device (not the pins): the switch was turned off.
export function forgetAllRecent() {
  try {
    const keys: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (key?.startsWith(PREFIX)) keys.push(key);
    }
    keys.forEach((key) => localStorage.removeItem(key));
  } catch { /* storage off: nothing was kept */ }
}

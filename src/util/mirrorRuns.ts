// What a tab's mirrors are doing and did, kept for as long as the tab is open.
// The backend forgets a run as it ends, and the panel that shows it goes each
// time its side panel closes or another tool opens: with the state in the
// panel, the result of a backup that ran meanwhile was nowhere to be seen.
import { useEffect, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface MirrorStatus {
  id: string;
  session_id: string;
  local: string;
  remote: string;
  direction: string;
  // "starting" | "scanning" | "initial-sync" | "watching" | "done" | "error" | "stopped",
  // and here "lost": it stopped, and not by the user's Stop.
  state: string;
  queue_depth: number;
  uploaded: number;
  downloaded: number;
  deleted: number;
  scanned: number;
  transfer_total: number;
  transfer_done: number;
  failed: number;      // copies and deletes that failed (the log says why)
  case_skipped: number; // names left alone: another differs only in letter case (the log names them)
  once: boolean;      // the first sync alone, ending as "done"
  last_event_ms: number;
  error?: string;
}

export interface MirrorLogEntry {
  mirror_id: string;
  ts_ms: number;
  level: "info" | "warn" | "error";
  event: string;       // "start" | "upload" | "soft-delete" | "delete" | "upload-fail" | ...
  path?: string;
  message?: string;
}

export type MirrorRuns = { statuses: Readonly<Record<string, MirrorStatus>>; logs: readonly MirrorLogEntry[] };

// A mirror that got to its end, failed, or went with the connection: it is
// gone from the backend, so its card can only be cleared.
export const mirrorEnded = (s: MirrorStatus) => s.state === "done" || s.state === "error" || s.state === "lost";

const LOG_CAP = 200;
/** `entry` added to a log of at most LOG_CAP lines. What went wrong stays
 *  longest: a few thousand copies after it used to push it out. */
export function withEntry(logs: readonly MirrorLogEntry[], entry: MirrorLogEntry): MirrorLogEntry[] {
  const next = [...logs, entry];
  if (next.length > LOG_CAP) {
    const plain = next.findIndex((l) => l.level === "info");
    next.splice(plain < 0 ? 0 : plain, 1);
  }
  return next;
}

/** The cards after the backend's `s`; `asked`: the user stopped that one. */
export function withStatus(statuses: Readonly<Record<string, MirrorStatus>>, s: MirrorStatus, asked: boolean): Record<string, MirrorStatus> {
  if (s.state === "stopped") {
    const { [s.id]: before, ...rest } = statuses;
    return asked || !before ? rest : { ...rest, [s.id]: { ...s, state: "lost" } };
  }
  // A new run of a pair takes the place of the card its last run left.
  const next: Record<string, MirrorStatus> = {};
  for (const [id, o] of Object.entries(statuses)) {
    if (id === s.id || !mirrorEnded(o) || o.local !== s.local || o.remote !== s.remote) next[id] = o;
  }
  next[s.id] = s;
  return next;
}

type Kept = { runs: MirrorRuns; asked: Set<string>; stop: () => void };
const NONE: MirrorRuns = { statuses: {}, logs: [] };
const tabs = new Map<string, Kept>();
const watchers = new Set<() => void>();

function change(sid: string, to: (runs: MirrorRuns) => Partial<MirrorRuns>) {
  const tab = tabs.get(sid);
  if (!tab) return;
  tab.runs = { ...tab.runs, ...to(tab.runs) };
  for (const w of watchers) w();
}

// Listens for a tab's mirrors from the first time its panel shows until the
// tab closes.
function follow(sid: string) {
  if (tabs.has(sid)) return;
  const subs = [
    listen<MirrorStatus>(`mirror-update-${sid}`, ({ payload: s }) => {
      if (!s?.id) return;
      const asked = tabs.get(sid)?.asked.has(s.id) ?? false;
      change(sid, (r) => ({ statuses: withStatus(r.statuses, s, asked) }));
    }),
    listen<MirrorLogEntry>(`mirror-log-${sid}`, ({ payload: entry }) => {
      if (entry) change(sid, (r) => ({ logs: withEntry(r.logs, entry) }));
    }),
  ];
  // Unlistened through the promises: the tab can close before they settle.
  tabs.set(sid, { runs: NONE, asked: new Set(), stop: () => subs.forEach((s) => void s.then((off) => off())) });
  // The ones that run already: the tab came from another window.
  invoke<MirrorStatus[]>("list_mirrors", { sessionId: sid })
    .then((list) => change(sid, (r) => ({ statuses: { ...r.statuses, ...Object.fromEntries(list.map((m) => [m.id, m])) } })))
    .catch(() => {});
}

/** A tab's mirrors: the ones that run, the ones that ended until their card is
 *  cleared, and their log. */
export function useMirrorRuns(sid: string): MirrorRuns {
  useEffect(() => follow(sid), [sid]);
  const read = () => tabs.get(sid)?.runs ?? NONE;
  return useSyncExternalStore((w) => { watchers.add(w); return () => { watchers.delete(w); }; }, read, read);
}

export async function stopMirror(sid: string, id: string) {
  tabs.get(sid)?.asked.add(id);
  await invoke("stop_mirror", { mirrorId: id });
}

export const clearMirrorCard = (sid: string, id: string) =>
  change(sid, ({ statuses: { [id]: _, ...rest } }) => ({ statuses: rest }));
export const clearMirrorLog = (sid: string) => change(sid, () => ({ logs: [] }));

/** The tab closed. */
export function forgetMirrorRuns(sid: string) {
  tabs.get(sid)?.stop();
  tabs.delete(sid);
}

/** On lock: session ids come from each profile's server ids, so the next
 *  profile's tabs would show this one's runs. */
export function forgetAllMirrorRuns() {
  for (const sid of [...tabs.keys()]) forgetMirrorRuns(sid);
}

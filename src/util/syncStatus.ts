// What a cloud sync did, as the views show it: the answer of `sync_now`
// (src-tauri/src/lib.rs, SyncReport), the runs of this opening of the profile
// (hooks/useCloudSync.ts), and why one failed, in words.
import { t } from "../i18n";
import { shareGoneFrom } from "./held";

/** A row that went up, or that an answer changed here. */
export interface SyncItem {
  /** The table it is in: "servers", "credentials", … */
  kind: string;
  name: string;
  what: "added" | "changed" | "deleted";
  /** Its saved password or key is part of what changed. */
  secret: boolean;
}

/** `items` has the first of them, `count` says how many there were. */
export interface SyncItems { count: number; items: SyncItem[]; }

export interface SyncReport {
  pushed: number;
  pulled: number;
  sent: SyncItems;
  received: SyncItems;
  /** Rows edited here and on another device, put together. */
  combined: number;
  /** Records of the server this device couldn't read. */
  unreadable: number;
  key_change: boolean;
  removed: number;
  emptied: number;
  backup: string | null;
  /** What was new came in, but sending failed, and why. */
  trouble: string | null;
}

/** Who asked for it: the button, an edit, the clock (or coming back to the
 *  window), or another try after a failure. */
export type SyncSource = "button" | "edit" | "auto" | "retry";
/** What the backend is at (its "sync-phase" event). */
export type SyncPhase = "waiting" | "checking" | "sending";

export interface SyncRun {
  id: number;
  source: SyncSource;
  started: number;
  ended: number;
  /** "partly": what was new came in, but nothing (or not all) went up. */
  outcome: "done" | "partly" | "failed";
  report: SyncReport | null;
  /** The backend's words. */
  error: string | null;
}

export interface SyncState {
  /** The sync running now. */
  running: { source: SyncSource; started: number; phase: SyncPhase } | null;
  /** The finished ones, the last one first. */
  runs: SyncRun[];
  /** Something changed here since the last sync that took it along. */
  unsent: boolean;
  /** When a failed one is tried again. */
  retryAt: number | null;
}

export const NO_SYNC: SyncState = { running: null, runs: [], unsent: false, retryAt: null };

export type SyncProblemKind = "offline" | "signed-out" | "certificate" | "server" | "paused" | "other";

export function syncProblemKind(error: string): SyncProblemKind {
  if (/NOT_SIGNED_IN|SESSION_EXPIRED|NO_TOKEN|invalid_token|Missing auth/i.test(error)) return "signed-out";
  if (shareGoneFrom(error) || /\[SYNC\] (OTHER_SERVER|DELETED_FROM_CLOUD)/.test(error)) return "paused";
  if (/UNTRUSTED_CERT|CERT_CHANGED|certificate/i.test(error)) return "certificate";
  if (/\[CLOUD\] NETWORK/.test(error)) return "offline";
  if (/\[CLOUD\] (HTTP (5\d\d|429)|rate_limited|too_many_requests|server_error|internal)/i.test(error)) return "server";
  return "other";
}

/** Passes by itself, so it is worth trying again. */
export const isPassing = (error: string) => ["offline", "server"].includes(syncProblemKind(error));

/** Why it failed, in a sentence. */
export function syncProblemText(error: string): string {
  switch (syncProblemKind(error)) {
    case "offline": return t("The sync server couldn't be reached.");
    case "signed-out": return t("Not signed in — lock this profile and sign in from the Cloud button on the picker.");
    case "certificate": return t("The sync server's certificate isn't trusted.");
    case "server": return t("The sync server has a problem right now.");
    case "paused": return t("This profile doesn't sync at the moment.");
    default: return error.replace(/^\[[A-Z_]+\]\s*/, "");
  }
}

/** What the user can do about it. */
export function syncProblemHint(error: string): string | null {
  switch (syncProblemKind(error)) {
    case "offline": return t("Check this device's connection. If it needs a proxy, set it in Settings, under Cloud sync.");
    case "certificate": return t("Lock this profile and check the sync server in the Cloud panel on the profile picker.");
    case "paused": return t("The notice on the Profile page says why.");
    default: return null;
  }
}

/** "sent 2, received 1", or that there was nothing to do. */
export function syncResultText(report: SyncReport): string {
  return report.pushed + report.pulled === 0
    ? t("Everything was up to date.")
    : t("Sent {pushed}, received {pulled}.", { pushed: report.pushed, pulled: report.pulled });
}

/** What the last sync leaves the user to know about, also from other pages
 *  (the mark on the sidebar): null while it works. A first try that only
 *  didn't get through is none, since the next one follows by itself. Nor is a
 *  profile that isn't to sync: its own notice stands where it matters. */
export function syncTrouble(runs: SyncRun[]): string | null {
  const [last, before] = runs;
  if (!last?.error) return null;
  const firstTry = last.source !== "button" && isPassing(last.error) && !before?.error;
  return firstTry || syncProblemKind(last.error) === "paused" ? null : last.error;
}

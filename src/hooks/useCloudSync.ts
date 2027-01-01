import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useTauriListen } from "./useTauriListen";
import { NO_SYNC, isPassing, syncProblemKind, type SyncPhase, type SyncReport, type SyncRun, type SyncSource, type SyncState } from "../util/syncStatus";

// Cloud sync of the open profile: when one runs, and what each of them did.
// One at a time. Asked for while another runs, the next one follows it: an
// edit made meanwhile isn't left for the next turn of the clock, and the
// button always does something.

/** How long an edit waits, so that a few in a row go in one sync. */
const EDIT_DELAY_MS = 6000;
/** The next tries after one that didn't get through. */
const RETRY_MS = [30_000, 60_000, 120_000, 300_000];
const RUNS_KEPT = 30;
/** Set while the server ended this device's sign-in: from then on a sync that
 *  isn't signed in is a failure to show, not someone who doesn't use the cloud. */
const EXPIRED_KEY = "submarine-cloud-session-ended";

interface Options {
  unlocked: boolean;
  /** Settings, Cloud sync, Auto-sync, and how often it looks. */
  autoSync: boolean;
  intervalMin: number;
  /** After each one: the lists may have changed. */
  onDone: (run: SyncRun, before: SyncRun | undefined) => Promise<void> | void;
}

export interface CloudSync {
  state: SyncState;
  /** Sync now. Resolves once it is done; never rejects (see `state`). */
  syncNow: () => Promise<void>;
  /** Something was edited: sync soon, if auto-sync is on. */
  bump: () => void;
  /** Before the profile closes: send what is still waiting, but don't take
   *  longer than `ms` over it. */
  flush: (ms: number) => Promise<void>;
  /** Whether `flush` would have anything to do. */
  wouldFlush: () => boolean;
}

export function useCloudSync({ unlocked, autoSync, intervalMin, onDone }: Options): CloudSync {
  const [state, setState] = useState<SyncState>(NO_SYNC);

  // Timers and events call in between renders, so what they go by is in refs.
  const unlockedRef = useRef(unlocked);
  unlockedRef.current = unlocked;
  const autoRef = useRef(autoSync);
  autoRef.current = autoSync;
  const onDoneRef = useRef(onDone);
  onDoneRef.current = onDone;
  // Counts the profile's openings: a sync that outlives its own says nothing
  // about the next profile.
  const opening = useRef(0);
  const runs = useRef<SyncRun[]>([]);
  const running = useRef<Promise<void> | null>(null);
  const next = useRef<{ source: SyncSource; done: Promise<void> } | null>(null);
  const edits = useRef(0);
  const sentEdits = useRef(0);
  const editTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const failures = useRef(0);
  const lastEnd = useRef(0);
  const lastId = useRef(0);

  const stop = (timer: typeof editTimer) => {
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  };

  const runRef = useRef<(source: SyncSource) => Promise<void>>(async () => {});

  const start = useCallback(async (source: SyncSource) => {
    const mine = opening.current;
    const started = Date.now();
    // What is edited from here on may be too late for this one.
    const edit = edits.current;
    stop(editTimer);
    stop(retryTimer);
    setState((s) => ({ ...s, running: { source, started, phase: "checking" }, retryAt: null }));
    let report: SyncReport | null = null;
    let error: string | null = null;
    try {
      report = await invoke<SyncReport>("sync_now");
      error = report.trouble || null;
    } catch (e) {
      error = String(e);
    }
    if (mine !== opening.current) return;
    lastEnd.current = Date.now();

    const signedOut = !!error && syncProblemKind(error) === "signed-out";
    const ended = localStorage.getItem(EXPIRED_KEY) === "1";
    if (error?.includes("SESSION_EXPIRED")) localStorage.setItem(EXPIRED_KEY, "1");
    else if (!signedOut && ended) localStorage.removeItem(EXPIRED_KEY);
    // Without an account there is nothing to sync with, and nothing to report.
    if (signedOut && source !== "button" && !ended && !error!.includes("SESSION_EXPIRED")) {
      setState((s) => ({ ...s, running: null }));
      return;
    }

    if (!error) sentEdits.current = Math.max(sentEdits.current, edit);
    failures.current = error ? failures.current + 1 : 0;
    let retryAt: number | null = null;
    if (error && isPassing(error) && autoRef.current) {
      const wait = RETRY_MS[Math.min(failures.current, RETRY_MS.length) - 1];
      retryAt = Date.now() + wait;
      retryTimer.current = setTimeout(() => { void runRef.current("retry"); }, wait);
    }
    const run: SyncRun = {
      id: ++lastId.current,
      source,
      started,
      ended: Date.now(),
      outcome: !error ? "done" : report ? "partly" : "failed",
      report,
      error,
    };
    const before = runs.current[0];
    runs.current = [run, ...runs.current].slice(0, RUNS_KEPT);
    setState({ running: null, runs: runs.current, unsent: edits.current > sentEdits.current, retryAt });
    try { await onDoneRef.current(run, before); } catch { /* the lists say so themselves */ }
  }, []);

  const run = useCallback((source: SyncSource): Promise<void> => {
    if (!unlockedRef.current) return Promise.resolve();
    if (!running.current) {
      const now = start(source).finally(() => { if (running.current === now) running.current = null; });
      running.current = now;
      return now;
    }
    // The running one does for these.
    if (source === "auto" || source === "retry") return running.current;
    if (next.current) {
      if (source === "button") next.current.source = source;
      return next.current.done;
    }
    const mine = opening.current;
    const waiting = { source, done: Promise.resolve() };
    waiting.done = running.current.then(() => {
      if (next.current === waiting) next.current = null;
      return mine === opening.current ? runRef.current(waiting.source) : undefined;
    });
    next.current = waiting;
    return waiting.done;
  }, [start]);
  runRef.current = run;

  const syncNow = useCallback(() => run("button"), [run]);

  const bump = useCallback(() => {
    if (!autoRef.current || !unlockedRef.current) return;
    stop(editTimer);
    editTimer.current = setTimeout(() => { editTimer.current = null; void run("edit"); }, EDIT_DELAY_MS);
  }, [run]);

  const wouldFlush = useCallback(
    // Not when it just didn't get through: waiting for that again helps nobody.
    () => unlockedRef.current && autoRef.current && failures.current === 0 && runs.current.length > 0 && edits.current > sentEdits.current,
    [],
  );
  const flush = useCallback(async (ms: number) => {
    if (!wouldFlush()) return;
    await Promise.race([run("edit"), new Promise<void>((done) => setTimeout(done, ms))]);
  }, [run, wouldFlush]);

  // Everything that changes a synced row passes here (`announce_edits` in
  // lib.rs), wherever in the app it was done.
  useTauriListen("profile-edited", () => {
    if (!unlockedRef.current) return;
    edits.current += 1;
    setState((s) => (s.unsent ? s : { ...s, unsent: true }));
    bump();
  }, [bump]);

  useTauriListen<SyncPhase>("sync-phase", (e) => {
    setState((s) => (s.running ? { ...s, running: { ...s.running, phase: e.payload } } : s));
  }, []);

  // Another profile, or none: nothing of this one's stays.
  useEffect(() => {
    if (!unlocked) return;
    return () => {
      opening.current += 1;
      stop(editTimer);
      stop(retryTimer);
      runs.current = [];
      running.current = null;
      next.current = null;
      edits.current = 0;
      sentEdits.current = 0;
      failures.current = 0;
      lastEnd.current = 0;
      setState(NO_SYNC);
    };
  }, [unlocked]);

  // Auto-sync: shortly after the unlock (whose own loading settles first), then
  // by the clock, which brings what others changed in a shared profile. Coming
  // back to the window looks too, but only when the clock's next turn is due:
  // people switch windows all the time, and the pace is the user's choice.
  useEffect(() => {
    if (!unlocked || !autoSync) return;
    const every = Math.max(1, intervalMin || 5) * 60_000;
    // The first one comes by itself, also when the window gets the focus before.
    lastEnd.current = Date.now();
    const first = setTimeout(() => { void run("auto"); }, 4000);
    const clock = setInterval(() => { void run("auto"); }, every);
    let back: ReturnType<typeof setTimeout> | null = null;
    const soon = (always: boolean) => {
      if (document.visibilityState === "hidden") return;
      if (!always && Date.now() - lastEnd.current < every) return;
      if (back) clearTimeout(back);
      back = setTimeout(() => { void run("auto"); }, 1500);
    };
    const onBack = () => soon(false);
    // The network is there again: no need to wait for the next try.
    const onOnline = () => { if (failures.current > 0) soon(true); };
    window.addEventListener("focus", onBack);
    window.addEventListener("online", onOnline);
    document.addEventListener("visibilitychange", onBack);
    return () => {
      clearTimeout(first);
      clearInterval(clock);
      if (back) clearTimeout(back);
      window.removeEventListener("focus", onBack);
      window.removeEventListener("online", onOnline);
      document.removeEventListener("visibilitychange", onBack);
      // Switched off with a push already waiting: that one is called off too.
      stop(editTimer);
      stop(retryTimer);
      setState((s) => (s.retryAt ? { ...s, retryAt: null } : s));
    };
  }, [unlocked, autoSync, intervalMin, run]);

  return { state, syncNow, bump, flush, wouldFlush };
}

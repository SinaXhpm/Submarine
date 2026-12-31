// Tabs in windows of their own (desktop): a server tab, or one terminal of an
// SSH tab, moves into a new window and back, its session still connected
// (src-tauri/src/detach.rs). One window shows it at a time: the view in the
// window it leaves stops and hands over its state (freeze), the view in the
// window it goes to starts from that state (an arrival) instead of
// connecting, and the first one goes without disconnecting (leaving).
//
// Each window is a page of its own, so everything here is per window.
import { invoke } from "@tauri-apps/api/core";
import { emit, listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { UserAttentionType } from "@tauri-apps/api/window";
import { IS_MOBILE } from "./platform";
import { t } from "../i18n";

/** The main window's label. */
export const MAIN_WINDOW = "main";
const DETACHED_PREFIX = "detached-";

/** This window's label. */
export function windowLabel(): string {
  try {
    return getCurrentWebviewWindow().label;
  } catch {
    return MAIN_WINDOW;
  }
}

/** Whether this window is one a tab moved into. */
export const isDetachedWindow = (): boolean => windowLabel().startsWith(DETACHED_PREFIX);

/** Whether tabs can have windows of their own here (not on a phone). */
export const CAN_DETACH = !IS_MOBILE;

/** Asks for the user's eye without taking the keyboard, as they are in another
 *  program: this window's taskbar button flashes, the Dock icon bounces. */
export function askForAttention() {
  if (IS_MOBILE) return;
  void getCurrentWebviewWindow().requestUserAttention(UserAttentionType.Informational).catch(() => {});
}

// ── What moves ────────────────────────────────────────────────────────────

/** A terminal's screen and scrollback (as @xterm/addon-serialize writes them),
 *  at the size they were drawn at, and what its view knew. */
export type TermSnapshot = {
  data: string;
  cols: number;
  rows: number;
  /** Its shell ended by itself (`exit`): keys go nowhere. */
  shellEnded: boolean;
  /** The connection of a terminal with a login of its own, when it has one. */
  ownConn: string | null;
  /** The last bit of output, for the password-prompt check. */
  recent: string;
};

/** What a session view hands over: its own state (`view`, read back by the
 *  same kind of view) and its terminals'. */
export type Frozen = {
  view: Record<string, unknown>;
  terminals: Record<string, TermSnapshot>;
};

/** A server tab on its way. `session` is the tab as the main window keeps it
 *  (DesktopApp's Session); `name`, the name the user gave the tab; `title`,
 *  the one a program in it set; `profile`, the open profile; `accent`, its
 *  server's colour (the line over the tab). */
export type SessionPackage = Frozen & {
  kind: "session";
  session: { id: string; serverId: number; serverName: string; protocol?: string; [key: string]: unknown };
  name?: string;
  title?: string;
  profile?: string | null;
  accent?: string;
};

/** How an SSH tab is now, for one of its terminals in a window of its own:
 *  `home`, the window the tab is in (where the terminal goes back to);
 *  `epoch`, its connection's (a reconnect opens the shell again); `status`,
 *  the tab's (as its dot shows it); `disabled` while it isn't connected;
 *  `sessionName`, the tab's name; `title`, the terminal's own (its tab's
 *  name in the tab). */
export type TermState = {
  sessionId: string;
  terminalId: string;
  home: string;
  epoch: number;
  status: string;
  disabled: boolean;
  reconnecting: boolean;
  serverName: string;
  sessionName: string;
  title: string;
};

/** One terminal of an SSH tab on its way: its tab's state, the title a
 *  program in it set (`programTitle`), and what its view needs besides. */
export type TerminalPackage = {
  kind: "terminal";
  state: TermState;
  programTitle?: string;
  serverId: number;
  serverUuid?: string | null;
  container?: { name: string; useSudo: boolean };
  ownLogin?: boolean;
  quickAuth?: unknown;
  snapshot: TermSnapshot;
};

export type Package = SessionPackage | TerminalPackage;

/** Whether `p` has the shape of a server tab's package (one came from
 *  another window through the backend). */
export function isSessionPackage(p: unknown): p is SessionPackage {
  const pkg = p as Partial<SessionPackage> | null;
  return !!pkg && pkg.kind === "session" && typeof pkg.session?.id === "string"
    && typeof pkg.view === "object" && pkg.view !== null
    && typeof pkg.terminals === "object" && pkg.terminals !== null;
}

/** Whether `p` has the shape of a terminal's package. */
export function isTerminalPackage(p: unknown): p is TerminalPackage {
  const pkg = p as Partial<TerminalPackage> | null;
  return !!pkg && pkg.kind === "terminal"
    && typeof pkg.state?.sessionId === "string" && typeof pkg.state.terminalId === "string"
    && typeof pkg.state.home === "string" && typeof pkg.state.title === "string"
    && typeof pkg.snapshot?.data === "string";
}

/** A shell's own login, when it has one (TerminalView's `ownConn`). */
export const ownConnOf = (sessionId: string, terminalId: string) => `${sessionId}::term-${terminalId}`;

// ── Handing over (the window a tab leaves) ────────────────────────────────

/** How a view stops and hands over what it shows, or starts again here if
 *  the move breaks off. `blocked` says why it can't move now (null: it can). */
export type Exporter<T> = {
  blocked?: () => string | null;
  freeze: () => Promise<T>;
  thaw: () => Promise<void>;
};

const sessionExporters = new Map<string, Exporter<Frozen>>();
const terminalExporters = new Map<string, Exporter<TermSnapshot>>();

/** A session view says how it moves; the returned function takes it back. */
export function exportSession(sessionId: string, exporter: Exporter<Frozen>): () => void {
  sessionExporters.set(sessionId, exporter);
  return () => {
    if (sessionExporters.get(sessionId) === exporter) sessionExporters.delete(sessionId);
  };
}

/** A terminal's view says how it moves; the returned function takes it back. */
export function exportTerminal(terminalId: string, exporter: Exporter<TermSnapshot>): () => void {
  terminalExporters.set(terminalId, exporter);
  return () => {
    if (terminalExporters.get(terminalId) === exporter) terminalExporters.delete(terminalId);
  };
}

export const sessionExporter = (sessionId: string) => sessionExporters.get(sessionId);
export const terminalExporter = (terminalId: string) => terminalExporters.get(terminalId);

/** Work a tab can't take along to another window, by session id: a batch of
 *  file transfers or an archive job going on in its file pane, an answer of
 *  the assistant in its AI panel (`kind` "ai": it acts in the tab's
 *  terminals, so none of them moves meanwhile). Their code runs in this
 *  window's page. */
type BusyKind = "ai";
const busy = new Map<string, Map<object, { why: string; kind?: BusyKind }>>();

/** `sessionId`'s tab can't move while this holds (`why` says so); the
 *  returned function ends it. */
export function markBusy(sessionId: string, why: string, kind?: BusyKind): () => void {
  const token = {};
  let marks = busy.get(sessionId);
  if (!marks) busy.set(sessionId, (marks = new Map()));
  marks.set(token, { why, kind });
  return () => {
    const now = busy.get(sessionId);
    if (!now?.delete(token)) return;
    if (!now.size) busy.delete(sessionId);
  };
}

/** Why `sessionId`'s tab has work on that can't move (of `kind`, when
 *  given); null: none. */
export function busyWhy(sessionId: string, kind?: BusyKind): string | null {
  for (const mark of busy.get(sessionId)?.values() ?? []) {
    if (!kind || mark.kind === kind) return mark.why;
  }
  return null;
}

/** Why the server tab `sessionId` can't move now; null: it can. */
export function sessionBlocked(sessionId: string): string | null {
  const exporter = sessionExporters.get(sessionId);
  if (!exporter) return t("This tab is still connecting.");
  return exporter.blocked?.() || busyWhy(sessionId);
}

/** Stops the server tab `sessionId` for a move: what its view hands over. */
export async function freezeSession(sessionId: string): Promise<Frozen> {
  const why = sessionBlocked(sessionId);
  if (why) throw new Error(why);
  return sessionExporters.get(sessionId)!.freeze();
}

/** The server tab `sessionId` starts again here (its move broke off). */
export async function thawSession(sessionId: string) {
  await sessionExporters.get(sessionId)?.thaw().catch(() => {});
}

/** Why the terminal `terminalId` can't move now; null: it can. */
export function terminalBlocked(terminalId: string): string | null {
  const exporter = terminalExporters.get(terminalId);
  if (!exporter) return t("This terminal is still opening.");
  return exporter.blocked?.() ?? null;
}

/** Ids (sessions, terminals) whose views are going to another window: their
 *  unmount leaves the session or shell open. */
const leaving = new Set<string>();
export const isLeaving = (id: string): boolean => leaving.has(id);
export function markLeaving(ids: Iterable<string>, on: boolean) {
  for (const id of ids) {
    if (on) leaving.add(id);
    else leaving.delete(id);
  }
}

/** Freezes the terminals in `ids` for a move, each marked leaving. Each needs
 *  its view here: a shell without one would be opened a second time there.
 *  On a failure, the ones frozen already start again. */
export async function freezeTerminals(ids: string[]): Promise<Record<string, TermSnapshot>> {
  const done: string[] = [];
  const out: Record<string, TermSnapshot> = {};
  try {
    for (const id of ids) {
      const exporter = terminalExporters.get(id);
      if (!exporter) throw new Error(t("This terminal is still opening."));
      const why = exporter.blocked?.();
      if (why) throw new Error(why);
      out[id] = await exporter.freeze();
      done.push(id);
      leaving.add(id);
    }
  } catch (e) {
    await thawTerminals(done);
    throw e;
  }
  return out;
}

/** Starts frozen terminals again here (the move broke off). */
export async function thawTerminals(ids: string[]) {
  for (const id of ids) {
    leaving.delete(id);
    await terminalExporters.get(id)?.thaw().catch(() => {});
  }
}

// ── Taking over (the window a tab comes to) ───────────────────────────────

/** Views state to start from, by session id (a session view's) and terminal
 *  id (a terminal's snapshot): set before the views mount, taken once. */
const arrivals = new Map<string, unknown>();

export function setArrivals(frozen: Frozen, sessionId?: string) {
  if (sessionId) arrivals.set(sessionId, frozen.view);
  for (const [id, snapshot] of Object.entries(frozen.terminals)) arrivals.set(id, snapshot);
}

export function setTerminalArrival(terminalId: string, snapshot: TermSnapshot) {
  arrivals.set(terminalId, snapshot);
}

/** The state a view starts from, if it came from another window. Once. */
export function takeArrival<T>(id: string): T | undefined {
  const value = arrivals.get(id) as T | undefined;
  arrivals.delete(id);
  return value;
}

// ── Terminals: the line in their output ────────────────────────────────────

const FENCE_WAIT_MS = 3000;

/** Holds a terminal's output in the backend from here on, and waits for
 *  what came before to reach this page (`terminal-fence-{id}`). */
export async function holdTerminalOutput(terminalId: string): Promise<void> {
  const seen = new Set<number>();
  let wanted: number | null = null;
  let reached: () => void = () => {};
  const fenced = new Promise<void>((resolve) => { reached = resolve; });
  const off = await listen<number>(`terminal-fence-${terminalId}`, (e) => {
    seen.add(e.payload);
    if (wanted !== null && seen.has(wanted)) reached();
  });
  try {
    wanted = await invoke<number>("terminal_hold", { terminalId });
    if (seen.has(wanted)) reached();
    // The fence comes behind output already on its way; if it doesn't come,
    // the move goes on: at worst a few bytes show twice or not at all.
    await Promise.race([fenced, new Promise((r) => setTimeout(r, FENCE_WAIT_MS))]);
  } finally {
    off();
  }
}

/** What a held terminal's backend kept goes to whichever view listens now. */
export const releaseTerminalOutput = (terminalId: string): Promise<boolean> =>
  invoke<boolean>("terminal_release", { terminalId }).catch(() => false);

// ── Events between windows ───────────────────────────────────────────────

/** A window was lost with a tab in it (a crash, a reload). */
export const WINDOW_LOST = "detach-window-closed";
/** A tab came back: `{ key, from, to }`, its package waits under `key`. */
export const TAB_RETURNED = "detach-returned";
/** A new window loaded and waits for its tab: its label. */
export const WINDOW_READY = "detach-ready";

/** Where a tab handed back goes, as the window returning it says. */
export type ReturnTo = { sessionId: string; terminalId?: string };
export type Returned = { key: string; from: string; to: ReturnTo };

// A tab's window tells the main one (emitTo MAIN_WINDOW):
/** How its tab is now: `TabState`. */
export const TAB_STATE = "detach-state";
export type TabState = { sessionId: string; status: string; prompt: boolean; title: string };
/** A line for the main window's log: `{ msg, type }`. */
export const TAB_LOG = "detach-log";
/** Its tab ended there (closed or disconnected for good): `{ sessionId, label }`. */
export const TAB_ENDED = "detach-ended";
/** A text size asked for in it (util/terminalFont's request): the main
 *  window keeps the setting. */
export const FONT_SIZE_ASKED = "detach-font-size";
/** "All chats" in its AI tab: the AI page, in the main window. */
export const AI_PAGE_ASKED = "detach-ai-page";
/** Its tab is dragged by the chip in its title bar: `{ label, over, to }`,
 *  over the window `to` it goes back to or not (that window shows where it
 *  would land). A terminal's window tells its tab's window this too. */
export const TAB_DRAGGING = "detach-dragging";
export type TabDragging = { label: string; over: boolean; to: string };
// The main window tells a tab's window (with its `label`):
/** The tab's server has a new name: `{ label, serverName }`. */
export const TAB_RENAMED = "detach-renamed";
/** A save of a file of the tab that is open in another program didn't reach
 *  the server: `{ label, message }`. */
export const TAB_NOT_UPLOADED = "detach-not-uploaded";

// An SSH tab and the windows its terminals moved into, by terminal id:
/** The tab tells how it is now: `TermState`. */
export const TERM_STATE = "detach-term-state";
/** A terminal's window asks for that (it just took its terminal): `{ terminalId }`. */
export const TERM_STATE_ASKED = "detach-term-state-asked";
/** The tab asks the terminal's window to put it back: `{ terminalId }`. */
export const TERM_COME_BACK = "detach-term-come-back";
/** The terminal ended in its window (closed there): `{ sessionId, terminalId, label }`. */
export const TERM_ENDED = "detach-term-ended";
/** A new terminal asked for in a terminal's window: it opens in the tab,
 *  `{ sessionId }`. */
export const TERM_NEW_ASKED = "detach-term-new";
export type TermEnded = {
  sessionId: string;
  terminalId: string;
  label: string;
  /** Its shell was left with `exit` and Settings closed it (util/closeOnExit),
   *  not the user. */
  exited?: boolean;
};

/** Window events (`window.dispatchEvent`) every window of the app hears.
 *  Only JSON goes along as the event's `detail`. */
const RELAYED = "detach-relayed";
type Relayed = { name: string; detail: unknown; from: string };
let relaying = false;

/** Passes the window events named on to the app's other windows, and theirs
 *  on to this one. The returned function stops it. */
export function relayWindowEvents(names: readonly string[]): () => void {
  const me = windowLabel();
  const onHere = (e: Event) => {
    if (relaying) return;
    const relayed: Relayed = { name: e.type, detail: (e as CustomEvent).detail ?? null, from: me };
    void emit(RELAYED, relayed).catch(() => {});
  };
  for (const name of names) window.addEventListener(name, onHere);
  const off = listen<Relayed>(RELAYED, (e) => {
    const { name, detail, from } = e.payload;
    if (from === me || !names.includes(name)) return;
    relaying = true;
    try {
      window.dispatchEvent(new CustomEvent(name, { detail }));
    } finally {
      relaying = false;
    }
  });
  return () => {
    for (const name of names) window.removeEventListener(name, onHere);
    void off.then((f) => f()).catch(() => {});
  };
}

const READY_WAIT_MS = 20000;

/**
 * Moves something into a new window: opens it (under the pointer when
 * `atPointer`), waits until it has loaded, then freezes what moves
 * (`freeze` → the package) and gives it over. `thaw` starts it here again
 * when that fails. Resolves with the new window's label.
 */
export async function moveToNewWindow(
  title: string,
  atPointer: boolean,
  freeze: () => Promise<Package>,
  thaw: () => Promise<void>,
): Promise<string> {
  const ready = new Set<string>();
  let label: string | null = null;
  let isReady: () => void = () => {};
  const readied = new Promise<void>((resolve) => { isReady = resolve; });
  const off = await listen<string>(WINDOW_READY, (e) => {
    ready.add(e.payload);
    if (label !== null && ready.has(label)) isReady();
  });
  try {
    label = await invoke<string>("detach_open", { title, atPointer });
    if (ready.has(label)) isReady();
    const inTime = await Promise.race([
      readied.then(() => true),
      new Promise<boolean>((r) => setTimeout(() => r(false), READY_WAIT_MS)),
    ]);
    if (!inTime) {
      void invoke("detach_close", { labels: [label] }).catch(() => {});
      throw new Error(t("The new window didn't open."));
    }
  } finally {
    off();
  }
  let pkg: Package;
  try {
    pkg = await freeze();
  } catch (e) {
    void invoke("detach_close", { labels: [label] }).catch(() => {});
    throw e;
  }
  try {
    await invoke("detach_give", { label, package: pkg });
  } catch (e) {
    await thaw();
    void invoke("detach_close", { labels: [label] }).catch(() => {});
    throw e;
  }
  return label;
}

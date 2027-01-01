// The window a server tab, or one terminal of an SSH tab, moved into
// (util/detach, src-tauri/src/detach.rs): that alone, under a title bar of
// its own. The window takes it once it has loaded, and hands it back when it
// closes, still connected: a server tab to the main window, a terminal to its
// tab, wherever that tab is. Settings stay the main window's: this page reads
// what it needs of them from the device's storage, and follows when they
// change there.
import { Suspense, useCallback, useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { flushSync } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { emit, emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Square, X } from "lucide-react";
import logoUrl from "./assets/logo-ui.png";
import { ConfirmProvider, useConfirm } from "./ui/confirm";
import { BroadcastProvider } from "./ui/broadcast";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import { useWindowNote } from "./components/WindowNote";
import { fromWorkspace, loadWorkspace } from "./workspaceLoader";
import { LANGUAGE_KEY, readLanguageSetting, setLanguageSetting, useT } from "./i18n";
import { BG_COLOR_KEY, PRIMARY_COLOR_KEY, applyTheme, readBackgroundColor, readPrimaryColor } from "./util/appTheme";
import { FONT_FAMILY_KEY, FONT_SIZE_REQUEST, readFontFamily } from "./util/terminalFont";
import { UI_FONT_FAMILY_KEY, applyFonts, readUiFontFamily } from "./util/uiFont";
import { TAB_CLICKS, matchClick, matchShortcut, type ShortcutAction } from "./util/shortcuts";
import { TAB_DOT } from "./util/serverLook";
import { isFtp } from "./util/serverProtocol";
import { clearTerminal } from "./util/pasteText";
import { errText, AI_CHATS_DELETED_EVENT, AI_LEVEL_EVENT, AI_OPEN_EVENT } from "./util/aiApi";
import { joinSentences } from "./util/sentences";
import {
  AI_PAGE_ASKED, FONT_SIZE_ASKED, MAIN_WINDOW, TAB_DRAGGING, TAB_ENDED, TAB_LOG, TAB_NOT_UPLOADED, TAB_RENAMED, TAB_RETURNED, TAB_STATE,
  TERM_COME_BACK, TERM_ENDED, TERM_NEW_ASKED, TERM_STATE, TERM_STATE_ASKED, WINDOW_LOST,
  askForAttention, freezeSession, freezeTerminals, isSessionPackage, isTerminalPackage, ownConnOf, relayWindowEvents, sessionBlocked,
  setArrivals, setTerminalArrival, terminalBlocked, thawSession, thawTerminals, windowLabel,
  type Package, type Returned, type ReturnTo, type SessionPackage, type TabDragging, type TabState, type TermEnded,
  type TermState, type TerminalPackage,
} from "./util/detach";
import { appLocked, closeAskedWhileLocked, useAppLocked } from "./util/appLock";

const SessionView = fromWorkspace("SessionView");
const RdpSessionView = fromWorkspace("RdpSessionView");
const TelnetSessionView = fromWorkspace("TelnetSessionView");
const LocalSessionView = fromWorkspace("LocalSessionView");
const FtpSessionView = fromWorkspace("FtpSessionView");
const VncSessionView = fromWorkspace("VncSessionView");
const TerminalView = fromWorkspace("TerminalView");

const appWindow = getCurrentWindow();
const ME = windowLabel();

// The colours before the first frame, as main.tsx sets the fonts.
applyTheme(readPrimaryColor(), readBackgroundColor());
// The tab's view is in the unlocked app's chunk: it loads while the tab is
// still on its way.
void loadWorkspace().catch(() => {});

// The tab, asked for once: the window opened for it says it has loaded and
// waits until the window it leaves hands it over (detach_take).
let taking: Promise<unknown> | null = null;
const takeTab = () => (taking ??= invoke<unknown>("detach_take").catch(() => null));

// Hands a package back (this window closes once it waits for the window it
// goes to). On a failure, what froze for it starts again here.
async function giveBack(back: Package, to: ReturnTo, thaw: () => Promise<void>) {
  try {
    await invoke("detach_return", { package: back, to });
  } catch (e) {
    await thaw();
    throw e;
  }
}

// How far the chip moves before it is a drag, as for the main window's tabs.
const DRAG_START_PX = 6;
// The keys that work anywhere in this window (see DetachedWindow).
const WINDOW_SHORTCUTS: readonly ShortcutAction[] = ["detachTab", "closeTab"];
// Settings saves many keys at once: their views hear of it once.
const SETTINGS_SETTLE_MS = 50;

export default function DetachedApp() {
  // A language change renders the whole window again (src/i18n).
  useT();
  return (
    <ConfirmProvider>
      <BroadcastProvider>
        {/* A crash outside the tab's view: the window goes, and the window
            it came from opens the tab again (detach-window-closed). */}
        <ErrorBoundary onReset={() => void appWindow.destroy().catch(() => {})}>
          <DetachedWindow />
        </ErrorBoundary>
      </BroadcastProvider>
    </ConfirmProvider>
  );
}

function DetachedWindow() {
  const t = useT();
  const confirm = useConfirm();
  const [note, showNote] = useWindowNote();
  // What came: a server tab (`pkg`), or one terminal of an SSH tab (`term`,
  // and how its tab is now, `termState`, told by that tab wherever it is).
  const [pkg, setPkg] = useState<SessionPackage | null>(null);
  const [term, setTerm] = useState<TerminalPackage | null>(null);
  const [termState, setTermState] = useState<TermState | null>(null);
  // It ended here: the view is gone and the window closes.
  const [ended, setEnded] = useState(false);
  // As a server tab's view reports them (null: not yet).
  const [status, setStatus] = useState<string | null>(null);
  const [prompt, setPrompt] = useState(false);
  // The title a program in it set.
  const [title, setTitle] = useState("");
  const [isMaximized, setIsMaximized] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // The chip is being dragged: "over" the window it goes back to (letting go
  // puts it back there), or "out" elsewhere.
  const [dragHint, setDragHint] = useState<"out" | "over" | null>(null);
  // A terminal of the tab here is being dragged over this window, from its
  // own (that window's label): letting go puts it back.
  const [dropHint, setDropHint] = useState<string | null>(null);

  const pkgRef = useRef(pkg);
  pkgRef.current = pkg;
  const termRef = useRef(term);
  termRef.current = term;
  const termStateRef = useRef(termState);
  termStateRef.current = termState;
  const titleRef = useRef(title);
  titleRef.current = title;
  const endedRef = useRef(false);
  // Handing it back is under way.
  const goingRef = useRef(false);

  // What comes, when it does. Nothing (or nothing this page shows): the
  // window closes, and the tab stays where it was.
  useEffect(() => {
    let gone = false;
    void takeTab().then((p) => {
      if (gone) return;
      if (isTerminalPackage(p)) {
        setTerminalArrival(p.state.terminalId, p.snapshot);
        setTitle(typeof p.programTitle === "string" ? p.programTitle : "");
        setTermState(p.state);
        setTerm(p);
        return;
      }
      if (!isSessionPackage(p)) {
        void invoke("detach_close", { labels: [ME] }).catch(() => appWindow.destroy());
        return;
      }
      setArrivals(p, p.session.id);
      setTitle(p.title ?? "");
      setPkg(p);
    });
    return () => { gone = true; };
  }, []);

  // Settings changed in the main window, where they are kept: this page
  // follows. Its views read theirs again on 'submarine-settings-changed', as
  // in the main window.
  useEffect(() => {
    let timer: number | undefined;
    const onStorage = (e: StorageEvent) => {
      if (e.storageArea !== localStorage) return;
      const key = e.key;
      if (key === null || key === PRIMARY_COLOR_KEY || key === BG_COLOR_KEY) applyTheme(readPrimaryColor(), readBackgroundColor());
      if (key === null || key === FONT_FAMILY_KEY || key === UI_FONT_FAMILY_KEY) applyFonts(readFontFamily(), readUiFontFamily());
      if (key === null || key === LANGUAGE_KEY) setLanguageSetting(readLanguageSetting());
      window.clearTimeout(timer);
      timer = window.setTimeout(() => window.dispatchEvent(new CustomEvent("submarine-settings-changed")), SETTINGS_SETTLE_MS);
    };
    window.addEventListener("storage", onStorage);
    return () => {
      window.removeEventListener("storage", onStorage);
      window.clearTimeout(timer);
    };
  }, []);

  // The main window shows a server tab in its lists (the server's card, the
  // tab count when the profile locks): how it is now.
  useEffect(() => {
    if (!pkg || ended || status === null) return;
    const state: TabState = { sessionId: pkg.session.id, status, prompt, title };
    void emitTo(MAIN_WINDOW, TAB_STATE, state).catch(() => {});
  }, [pkg, ended, status, prompt, title]);

  // A server tab's name; a terminal's tab's, with the terminal's after it.
  const name = pkg ? (pkg.name ?? pkg.session.serverName)
    : termState ? (termState.title ? `${termState.sessionName} · ${termState.title}` : termState.sessionName)
    : "";
  const fullLabel = title ? `${name} · ${title}` : name;
  // Behind the lock screen the taskbar and Alt+Tab show only the app's name.
  const locked = useAppLocked();
  useEffect(() => {
    if (locked) void appWindow.setTitle("Submarine").catch(() => {});
    else if (name) void appWindow.setTitle(fullLabel).catch(() => {});
  }, [name, fullLabel, locked]);

  // What a server tab's view tells, as the main window's tab strip hears it there.
  const onStatusChange = useCallback((_sid: string, s: string) => setStatus(s), []);
  const onPromptChange = useCallback((_sid: string, waiting: boolean) => setPrompt(waiting), []);
  const onSessionTitle = useCallback((_sid: string, text: string) => setTitle(text), []);
  const onTerminalsChange = useCallback(() => {}, []);
  const addLog = useCallback((msg: string, type = "info") => {
    void emitTo(MAIN_WINDOW, TAB_LOG, { msg, type }).catch(() => {});
  }, []);
  // And a terminal's.
  const onTermTitle = useCallback((_tid: string, text: string) => setTitle(text), []);
  // A new terminal asked for here (its key, or + once the shell ended) opens
  // in the tab, which comes to the front.
  const askNewTerminal = useCallback(() => {
    const s = termStateRef.current;
    if (s) void emit(TERM_NEW_ASKED, { sessionId: s.sessionId }).catch(() => {});
  }, []);

  // Its shell was left with `exit` and Settings closes it then.
  const exitedRef = useRef(false);

  // It ends here (its Close, or the window closed while it couldn't go
  // back): a server tab disconnected, a terminal closed; the window it came
  // from told, and this window closed.
  const endHere = useCallback(async () => {
    const p = pkgRef.current;
    const tp = termRef.current;
    if ((!p && !tp) || endedRef.current) return;
    endedRef.current = true;
    // Its view goes first, and closes what it has open as it goes (a server
    // tab's: the windows of its terminals too).
    flushSync(() => {
      setEnded(true);
      setMenu(null);
    });
    if (p) {
      await invoke("disconnect_session", { sessionId: p.session.id }).catch(() => {});
      await emitTo(MAIN_WINDOW, TAB_ENDED, { sessionId: p.session.id, label: ME }).catch(() => {});
    } else if (tp) {
      const { sessionId, terminalId } = tp.state;
      await invoke("close_terminal", { terminalId }).catch(() => {});
      if (tp.ownLogin) await invoke("disconnect_session", { sessionId: ownConnOf(sessionId, terminalId) }).catch(() => {});
      const gone: TermEnded = { sessionId, terminalId, label: ME, exited: exitedRef.current };
      await emit(TERM_ENDED, gone).catch(() => {});
    }
    await invoke("detach_close", { labels: [ME] }).catch(() => appWindow.destroy());
  }, []);

  // It goes back, still connected (a server tab to the main window, a
  // terminal to its tab), and this window closes. When it can't go now (a
  // transfer going on, say), closing the window asks whether to end it;
  // another way back just says why (`asked`: its tab asked for it, so this
  // window comes up to say it).
  const goBack = useCallback(async (how: "close" | "drag" | "menu" | "key" | "asked") => {
    const p = pkgRef.current;
    const tp = termRef.current;
    if ((!p && !tp) || endedRef.current || goingRef.current) return;
    const state = termStateRef.current ?? tp?.state;
    const why = tp && state ? terminalBlocked(state.terminalId) : p ? sessionBlocked(p.session.id) : null;
    if (why) {
      if (how !== "close") {
        showNote(why);
        if (how === "asked") void invoke("detach_focus", { label: ME }).catch(() => {});
        return;
      }
      const ok = await confirm({
        title: t("Close this window?"),
        message: joinSentences(why, tp ? t("Closing the window now closes the terminal.") : t("Closing the window now disconnects the tab.")),
        okLabel: tp ? t("Close terminal") : t("Disconnect and close"),
        cancelLabel: t("Stay"),
        destructive: true,
      });
      if (ok) await endHere();
      return;
    }
    goingRef.current = true;
    setMenu(null);
    try {
      if (tp && state) {
        const tid = state.terminalId;
        const snapshots = await freezeTerminals([tid]);
        const back: TerminalPackage = { ...tp, state, programTitle: titleRef.current || undefined, snapshot: snapshots[tid] };
        await giveBack(back, { sessionId: state.sessionId, terminalId: tid }, () => thawTerminals([tid]));
      } else if (p) {
        const sid = p.session.id;
        const frozen = await freezeSession(sid);
        const back: SessionPackage = {
          kind: "session",
          session: p.session,
          name: p.name,
          title: titleRef.current || undefined,
          profile: p.profile,
          accent: p.accent,
          ...frozen,
        };
        await giveBack(back, { sessionId: sid }, () => thawSession(sid));
      }
    } catch (e) {
      goingRef.current = false;
      showNote(t("The tab couldn't go back: {error}", { error: errText(e) }));
    }
  }, [confirm, endHere, showNote, t]);
  const goBackRef = useRef(goBack);
  goBackRef.current = goBack;

  // Closing the window (its ×, Alt+F4, the taskbar) puts it back.
  useEffect(() => {
    let off: (() => void) | null = null;
    let gone = false;
    appWindow.onCloseRequested((event) => {
      if ((!pkgRef.current && !termRef.current) || endedRef.current) return;
      event.preventDefault();
      // A question about it would come up behind the lock screen.
      if (appLocked()) { closeAskedWhileLocked(1); return; }
      void goBack("close");
    }).then((fn) => { if (gone) fn(); else off = fn; }).catch(() => {});
    return () => { gone = true; off?.(); };
  }, [goBack]);

  // Its Close tab keys or click (Settings → Keyboard shortcuts), as in the
  // main window: a server tab asks first while it is connected.
  const statusRef = useRef(status);
  statusRef.current = status;
  const closeHere = useCallback(async () => {
    if (pkgRef.current && statusRef.current === "connected") {
      const ok = await confirm({
        title: t("Close this session?"),
        message: t("The connection will be dropped."),
        okLabel: t("Close"),
        destructive: true,
      });
      if (!ok) return;
    }
    await endHere();
  }, [confirm, endHere, t]);

  // The key that moved it here takes it back, and the Close tab keys close
  // it. Left alone as in the main window: keys in a remote desktop, keys
  // while a dialog is open, and keys Settings is taking.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const action = matchShortcut(e, WINDOW_SHORTCUTS);
      if (!action) return;
      if ((e.target as HTMLElement | null)?.closest?.("[data-remote-keys], [data-shortcut-recorder]")) return;
      if (document.querySelector('[aria-modal="true"]')) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.repeat) return;
      if (action === "detachTab") void goBack("key");
      else void closeHere();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [goBack, closeHere]);

  // A terminal follows its tab: how it is now (a reconnect, a new name, the
  // window it is in), the tab asking for it back, and the tab's window lost
  // (a crash: the tab opens again in the main window, without it).
  useEffect(() => {
    if (!term) return;
    const { sessionId, terminalId } = term.state;
    const offs = [
      listen<TermState>(TERM_STATE, (e) => {
        const s = e.payload;
        if (s?.sessionId !== sessionId || s.terminalId !== terminalId || typeof s.home !== "string") return;
        setTermState(s);
      }),
      listen<{ terminalId?: unknown }>(TERM_COME_BACK, (e) => {
        if (e.payload?.terminalId === terminalId) void goBackRef.current("asked");
      }),
      listen<string>(WINDOW_LOST, (e) => {
        if (e.payload === termStateRef.current?.home) void endHere();
      }),
    ];
    // Asked once this listens: the tab may have changed since it sent it.
    void Promise.all(offs).then(() => emit(TERM_STATE_ASKED, { terminalId })).catch(() => {});
    return () => {
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
  }, [term, endHere]);

  // A terminal of the tab here, dragged by the chip of its window over this
  // one (the backend tells that window where the pointer is).
  useEffect(() => {
    const offs = [
      listen<TabDragging>(TAB_DRAGGING, (e) => {
        const { label, over, to } = (e.payload ?? {}) as Partial<TabDragging>;
        if (typeof label !== "string" || to !== ME) return;
        setDropHint((h) => (over === true ? label : h === label ? null : h));
      }),
      listen<Returned>(TAB_RETURNED, (e) => {
        const from = e.payload?.from;
        setDropHint((h) => (h === from ? null : h));
      }),
      listen<string>(WINDOW_LOST, (e) => {
        setDropHint((h) => (h === e.payload ? null : h));
      }),
    ];
    return () => {
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
  }, []);

  // A text size asked for here (a pinch, the key bar) changes the setting,
  // which the main window keeps; the new size comes back through storage.
  useEffect(() => {
    const onRequest = (e: Event) => {
      void emitTo(MAIN_WINDOW, FONT_SIZE_ASKED, (e as CustomEvent).detail ?? null).catch(() => {});
    };
    window.addEventListener(FONT_SIZE_REQUEST, onRequest);
    return () => window.removeEventListener(FONT_SIZE_REQUEST, onRequest);
  }, []);

  // "All chats" in the tab's AI panel: the AI page, in the main window.
  useEffect(() => {
    const onOpen = (e: Event) => {
      void emitTo(MAIN_WINDOW, AI_PAGE_ASKED, (e as CustomEvent).detail ?? null).catch(() => {});
      void invoke("detach_focus", { label: MAIN_WINDOW }).catch(() => {});
    };
    window.addEventListener(AI_OPEN_EVENT, onOpen);
    return () => window.removeEventListener(AI_OPEN_EVENT, onOpen);
  }, []);

  // What every window's views follow: a server's AI level, deleted chats,
  // and held changes allowed.
  useEffect(() => relayWindowEvents([AI_LEVEL_EVENT, AI_CHATS_DELETED_EVENT, "submarine-held-changed"]), []);

  // The server was renamed in the main window.
  useEffect(() => {
    const off = listen<{ label: string; serverName: string }>(TAB_RENAMED, (e) => {
      if (e.payload?.label !== ME || typeof e.payload.serverName !== "string") return;
      const serverName = e.payload.serverName;
      setPkg((p) => (p ? { ...p, session: { ...p.session, serverName } } : p));
    });
    return () => { void off.then((f) => f()).catch(() => {}); };
  }, []);

  // A save in another program that didn't reach the server: the main window
  // hears of it and knows where the tab is.
  useEffect(() => {
    const off = listen<{ label: string; message: string }>(TAB_NOT_UPLOADED, (e) => {
      if (e.payload?.label !== ME || typeof e.payload.message !== "string") return;
      askForAttention();
      void confirm({ title: t("Changes not uploaded"), message: e.payload.message, justTell: true });
    });
    return () => { void off.then((f) => f()).catch(() => {}); };
  }, [confirm, t]);

  // The maximize button's icon follows the window, however it changed.
  useEffect(() => {
    let off: (() => void) | null = null;
    let gone = false;
    const read = () => { appWindow.isMaximized().then(setIsMaximized).catch(() => {}); };
    read();
    appWindow.onResized(read).then((fn) => { if (gone) fn(); else off = fn; }).catch(() => {});
    return () => { gone = true; off?.(); };
  }, []);
  const toggleMaximize = () => { appWindow.toggleMaximize().catch(console.error); };

  // Escape closes the tab's menu.
  useEffect(() => {
    if (!menu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      setMenu(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [menu]);

  // Dragging the chip onto the window it goes back to (the main window, or
  // the one a terminal's tab is in) puts it back there. The pointer leaves
  // this window, so the backend says where it is.
  const chipDrag = useRef<{ x: number; y: number; to: string; moved: boolean; over: boolean; asking: boolean } | null>(null);
  const chipDragged = useRef(false);
  const tellDragging = (to: string, over: boolean) => {
    const drag: TabDragging = { label: ME, over, to };
    void emitTo(to, TAB_DRAGGING, drag).catch(() => {});
  };
  const onChipPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || (!pkg && !term) || ended) return;
    const to = termState?.home ?? MAIN_WINDOW;
    chipDrag.current = { x: e.clientX, y: e.clientY, to, moved: false, over: false, asking: false };
  };
  const onChipPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = chipDrag.current;
    if (!d) return;
    if (!d.moved) {
      if (Math.hypot(e.clientX - d.x, e.clientY - d.y) < DRAG_START_PX) return;
      d.moved = true;
      e.currentTarget.setPointerCapture(e.pointerId);
      setDragHint("out");
    }
    // One question at a time; the next move asks again.
    if (d.asking) return;
    d.asking = true;
    void invoke<boolean>("detach_pointer_over", { label: d.to }).catch(() => false).then((over) => {
      d.asking = false;
      if (chipDrag.current !== d || over === d.over) return;
      d.over = over;
      setDragHint(over ? "over" : "out");
      tellDragging(d.to, over);
    });
  };
  const endChipDrag = (dropped: boolean) => {
    const d = chipDrag.current;
    chipDrag.current = null;
    if (!d?.moved) return;
    setDragHint(null);
    // The click that ends a drag doesn't open the menu.
    chipDragged.current = true;
    setTimeout(() => { chipDragged.current = false; }, 0);
    if (d.over) tellDragging(d.to, false);
    if (!dropped) return;
    // Where it was let go: the last answer may be a move old.
    void invoke<boolean>("detach_pointer_over", { label: d.to }).catch(() => false).then((over) => {
      if (over) void goBack("drag");
    });
  };

  const sid = pkg?.session.id ?? "";
  const st = termState ? termState.status : (status ?? "connecting");
  const dotTone = TAB_DOT[!termState && prompt ? "waiting" : st] ?? "bg-zinc-500";
  const dotTitle =
    st === "connected"    ? t("Connected") :
    st === "connecting"   ? t("Connecting…") :
    st === "failed"       ? t("Connection failed") :
    st === "disconnected" ? t("Disconnected") :
    st === "idle"         ? t("Not connected") :
                            st;

  const session = pkg?.session;
  const view = term && termState ? (
      <TerminalView
        sessionId={termState.sessionId}
        terminalId={termState.terminalId}
        disabled={termState.disabled}
        reconnecting={termState.reconnecting}
        isActive
        shown
        isActiveView
        containerExec={term.container ? { container: term.container.name, useSudo: term.container.useSudo } : undefined}
        connectionEpoch={termState.epoch}
        serverId={term.serverId}
        serverName={termState.serverName}
        serverUuid={term.serverUuid ?? null}
        ownLogin={term.ownLogin}
        quickAuth={term.quickAuth}
        onTitle={onTermTitle}
        onClose={endHere}
        onExited={() => { exitedRef.current = true; void endHere(); }}
        onNewTerminal={askNewTerminal}
      />
    ) : !session ? null
    : session.local ? (
      <LocalSessionView
        session={session}
        displayName={name}
        onClose={endHere}
        onStatusChange={onStatusChange}
        isActiveView
        shown
        onSessionTitle={onSessionTitle}
      />
    ) : session.protocol === "rdp" ? (
      <RdpSessionView
        session={session}
        displayName={name}
        onClose={endHere}
        onStatusChange={onStatusChange}
        isActiveView
        shown
        onPromptChange={onPromptChange}
      />
    ) : session.protocol === "vnc" ? (
      <VncSessionView
        session={session}
        displayName={name}
        onClose={endHere}
        onStatusChange={onStatusChange}
        isActiveView
        shown
        onPromptChange={onPromptChange}
      />
    ) : isFtp(session.protocol) ? (
      <FtpSessionView
        session={session}
        profile={pkg.profile ?? null}
        displayName={name}
        onClose={endHere}
        onStatusChange={onStatusChange}
        isActiveView
        shown
        onPromptChange={onPromptChange}
      />
    ) : session.protocol === "telnet" || session.protocol === "serial" ? (
      <TelnetSessionView
        session={session}
        displayName={name}
        onClose={endHere}
        onStatusChange={onStatusChange}
        isActiveView
        shown
        onPromptChange={onPromptChange}
        onSessionTitle={onSessionTitle}
      />
    ) : (
      <SessionView
        session={session}
        profile={pkg.profile ?? null}
        displayName={name}
        onClose={endHere}
        addLog={addLog}
        onStatusChange={onStatusChange}
        onTerminalsChange={onTerminalsChange}
        onSessionTitle={onSessionTitle}
        isActiveView
        shown
        onPromptChange={onPromptChange}
      />
    );

  const menuItem = "w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2";
  const endItem = "w-full text-left px-3 py-1.5 hover:bg-rose-500/15 hover:text-rose-300 text-zinc-200";

  return (
    <div className="h-full w-full bg-background flex flex-col overflow-hidden text-zinc-200 select-none">
      <div
        data-tauri-drag-region
        onDoubleClick={(e) => {
          if ((e.target as HTMLElement).closest(".no-drag")) return;
          toggleMaximize();
        }}
        className="h-10 bg-shade-08080a flex items-center justify-between px-3 select-none shrink-0 z-50 drag absolute top-0 left-0 right-0"
      >
        {/* The bar's bottom edge, under the chip, which covers it. */}
        <span aria-hidden className="absolute inset-x-0 bottom-0 h-px bg-white/10 pointer-events-none" />
        <div data-tauri-drag-region className="flex items-end h-full min-w-0 flex-1">
          {/* The logo, with room on its left for a Mac's window buttons, as
              in the main window. */}
          <div data-tauri-drag-region className="hidden sm:flex items-center self-center pr-3 pl-[75px] md:pl-2 shrink-0">
            <img src={logoUrl} alt="" draggable={false} className="h-6 w-auto max-w-[24px] object-contain select-none" />
          </div>
          {(pkg || term) && (
            <div
              data-detached-tab=""
              title={fullLabel}
              onPointerDown={onChipPointerDown}
              onPointerMove={onChipPointerMove}
              onPointerUp={() => endChipDrag(true)}
              onPointerCancel={() => endChipDrag(false)}
              onLostPointerCapture={() => endChipDrag(false)}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ x: e.clientX, y: e.clientY });
              }}
              // A middle click, as on a tab in the main window: it closes
              // the tab by default, or takes it back. No wheel scrolling.
              onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
              onAuxClick={(e) => {
                const action = matchClick(e.nativeEvent, TAB_CLICKS);
                if (!action || ended) return;
                e.preventDefault();
                if (action === "detachTab") void goBack("menu");
                else void closeHere();
              }}
              className={`no-drag relative z-10 flex items-center gap-2 h-[33px] pl-3 pr-3 min-w-0 max-w-full rounded-t-lg bg-shade-141417 text-zinc-100 border-x border-t border-white/10 ${dragHint ? "cursor-grabbing opacity-60" : "cursor-grab"}`}
            >
              <span
                aria-hidden
                className="absolute left-2 right-2 top-0 h-[2px] rounded-b-full"
                style={{ background: pkg?.accent ?? "rgb(var(--primary))" }}
              />
              <span title={dotTitle} aria-label={dotTitle} className={`w-2 h-2 rounded-full shrink-0 ${dotTone}`} />
              {/* The name opens the tab's menu (a click, Enter or Space). */}
              <button
                type="button"
                aria-haspopup="menu"
                aria-expanded={!!menu}
                onClick={(e) => {
                  if (chipDragged.current) return;
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu(menu ? null : { x: r.left, y: r.bottom + 4 });
                }}
                className="min-w-0 truncate text-[11.5px] font-semibold whitespace-nowrap tracking-tight rounded outline-none focus-visible:ring-2 focus-visible:ring-primary/60 cursor-[inherit]"
              >
                {name}
                {title && (
                  <span className="font-normal opacity-70 ml-1">· <bdi>{title}</bdi></span>
                )}
              </button>
            </div>
          )}
        </div>
        <div className="flex items-center h-full gap-1 no-drag shrink-0">
          <button
            onClick={() => void appWindow.minimize().catch(() => {})}
            title={t("Minimize")}
            className="w-10 h-full flex items-center justify-center hover:bg-white/5 transition-colors"
          ><div className="w-3.5 h-[1.5px] bg-zinc-600" /></button>
          <button
            onClick={toggleMaximize}
            title={isMaximized ? t("Restore") : t("Maximize")}
            className="w-10 h-full flex items-center justify-center hover:bg-white/5 transition-colors group"
          >
            {isMaximized
              ? <Copy size={12} className="text-zinc-600 group-hover:text-zinc-300 scale-x-[-1]" />
              : <Square size={11} className="text-zinc-600 group-hover:text-zinc-300" />}
          </button>
          <button
            title={term ? t("Back to the server tab") : t("Back to the main window")}
            aria-label={term ? t("Back to the server tab") : t("Back to the main window")}
            onClick={() => void appWindow.close().catch(() => {})}
            className="w-10 h-full flex items-center justify-center hover:bg-red-500 group transition-all"
          ><X size={14} className="text-zinc-600 group-hover:text-white" /></button>
        </div>
      </div>

      <div className="flex-1 flex overflow-hidden pt-10">
        <main className="flex-1 flex flex-col min-w-0 min-h-0 bg-transparent relative">
          <div className="absolute inset-0 flex flex-col overflow-hidden">
            <div className="flex-1 relative bg-black/40">
              <div className="absolute inset-0 flex flex-col overflow-hidden">
                {view && !ended && (
                  <ErrorBoundary label={name} onReset={() => void endHere()}>
                    <Suspense fallback={null}>{view}</Suspense>
                  </ErrorBoundary>
                )}
              </div>
            </div>
          </div>
        </main>
      </div>

      {menu && (pkg || term) && (
        <>
          <div
            className="fixed inset-0 z-[60]"
            onClick={() => setMenu(null)}
            onContextMenu={(e) => { e.preventDefault(); setMenu(null); }}
          />
          <div
            className="fixed z-[70] bg-shade-15151a border border-white/10 rounded-md shadow-2xl py-1 min-w-[220px] text-[11px] no-drag"
            style={{ left: Math.min(menu.x, window.innerWidth - 240), top: Math.min(menu.y, window.innerHeight - 180) }}
          >
            {term ? (
              <>
                <button className={menuItem} onClick={() => { setMenu(null); void goBack("menu"); }}>
                  {t("Back to the server tab")}
                </button>
                <button
                  className={menuItem}
                  onClick={() => {
                    setMenu(null);
                    if (termState) clearTerminal(termState.terminalId);
                  }}
                >{t("Clear terminal")}</button>
                <div className="border-t border-white/5 my-1" />
                <button className={endItem} onClick={() => void endHere()}>{t("Close terminal")}</button>
              </>
            ) : (
              <>
                <button className={menuItem} onClick={() => { setMenu(null); void goBack("menu"); }}>
                  {t("Back to the main window")}
                </button>
                <button
                  className={menuItem}
                  onClick={() => {
                    setMenu(null);
                    window.dispatchEvent(new CustomEvent(`session-reconnect-${sid}`));
                  }}
                >{status === "idle" ? t("Connect") : t("Reconnect")}</button>
                {status !== "idle" && (
                  <button
                    className="w-full text-left px-3 py-1.5 hover:bg-white/10 text-zinc-200"
                    onClick={() => {
                      setMenu(null);
                      invoke("disconnect_session", { sessionId: sid }).catch(console.error);
                    }}
                  >{t("Disconnect")}</button>
                )}
                <div className="border-t border-white/5 my-1" />
                <button className={endItem} onClick={() => void endHere()}>{t("Close tab")}</button>
              </>
            )}
          </div>
        </>
      )}

      {dropHint && <div aria-hidden className="fixed inset-0 z-[89] pointer-events-none ring-2 ring-inset ring-primary/50" />}
      {(dragHint || dropHint) && (
        <div role="status" className="fixed top-12 left-1/2 -translate-x-1/2 z-[90] pointer-events-none">
          <span className="block px-3 py-1.5 rounded-md text-[12px] border bg-shade-121a24 border-primary/30 text-zinc-100 shadow-xl">
            {dropHint || dragHint === "over" ? t("Release to put the tab back")
              : term ? t("Drag onto the server tab's window to put it back")
              : t("Drag onto the main window to put the tab back")}
          </span>
        </div>
      )}
      {note}
    </div>
  );
}

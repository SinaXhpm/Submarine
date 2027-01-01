import { useState, useEffect, useCallback, useMemo, useRef, Suspense } from "react";
import { flushSync } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { emitTo, listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getVersion } from "@tauri-apps/api/app";
import {
  Plus, X, RefreshCw, Terminal, Key, Trash2,
  ArrowLeftRight, Shield, User, Cpu, TerminalSquare, List, Edit2,
  StickyNote, Search, Square, Copy, ChevronLeft, ChevronRight, MoreVertical, Radio,
  ChevronDown, Columns, LayoutGrid, Pin, PinOff, Server, Lock, FileCode2
} from "lucide-react";
import { useBroadcast } from "./ui/broadcast";
import { MenuBox } from "./ui/menuBox";
import { copyText } from "./util/clipboard";

import ProfileSelectPage from "./components/ProfileSelectPage";
import logoUrl from "./assets/logo-ui.png";
import PasswordField from "./components/PasswordField";
import type { QuickAuth, QuickSaved } from "./components/QuickConnectModal";
import { fromWorkspace, loadWorkspace, workspaceNow } from "./workspaceLoader";
import SecretTextarea from "./components/SecretTextarea";
import { VARIABLE_EXAMPLE } from "./util/commandVars";
import { tagsProblem } from "./util/commandTags";
import { commandFolders } from "./util/commandFolders";
import { LibraryCommands } from "./components/LibraryCommands";
import { useConfirm, useTextPrompt } from "./ui/confirm";
import { useSharingUnlock } from "./hooks/useSharingUnlock";
import { useSlideOverFocus } from "./ui/slideOverFocus";
import { RenameInput } from "./ui/renameInput";
import { forgetServerBookmarks } from "./util/sftpBookmarks";
import { forgetStartFolderHere, readStartFolderHere, writeStartFolderHere } from "./util/startFolders";
import { forgetSerialPortHere, readSerialPortHere, writeSerialPortHere } from "./util/serialPortHere";
import { rdpGatewayProblem } from "./util/rdpGateway";
import { SHOW_RECENT_KEY, forgetAllRecent, readPinned, readRecent, readShowRecent, withPin, withRecent, writePinned, writeRecent, type RecentServer } from "./util/recentServers";
import { setFolderLooksProfile } from "./util/commandFolderLooks";
import { SHOW_THIS_PC_KEY, listLocalShells, localShellLabel, readShowThisPc, type LocalShell } from "./util/localShells";
import { useIsNarrow, useTypingInShortPage } from "./hooks/useViewport";
import { appLocked, closeAskedWhileLocked } from "./util/appLock";
import { IS_IOS, IS_MOBILE } from "./util/platform";
import { FONT_FAMILY_KEY, FONT_SIZE_KEY, FONT_SIZE_REQUEST, readFontFamily, readFontSize, requestedFontSize } from "./util/terminalFont";
import { UI_FONT_FAMILY_KEY, applyFonts, readUiFontFamily } from "./util/uiFont";
import { BG_COLOR_KEY, PRIMARY_COLOR_KEY, applyTheme, readBackgroundColor, readPrimaryColor } from "./util/appTheme";
import { SCROLLBACK_KEY, readScrollback } from "./util/terminalScrollback";
import {
  BOLD_BRIGHT_KEY, CUSTOM_THEME_KEY, MIN_CONTRAST_KEY, THEME_KEY,
  readBoldBright, readCustomScheme, readMinContrast, readThemeId, schemeToWindowsTerminalJson,
} from "./util/terminalTheme";
import { USE_LOCAL_SHELL_KEY, readUseLocalShell } from "./util/terminalShell";
import { SHOW_TERMINAL_TITLES_KEY, readShowTerminalTitles } from "./util/terminalTitle";
import { CLOSE_ON_EXIT_KEY, readCloseOnExit } from "./util/closeOnExit";
import { SERVER_COPY_KEY, readServerCopy } from "./util/osc52";
import { USE_SSH_AGENT_KEY, readUseSshAgent } from "./util/sshAgent";
import { type LogChoice, forgetServerLogChoice, readServerLogChoice, writeServerLogChoice } from "./util/sessionLog";
import { AUTO_RECONNECT_KEY, DEFAULT_SESSION_KEEP, SEND_KEEPALIVES_KEY, forgetSessionKeep, readAutoReconnectDefault, readSendKeepalivesDefault, readSessionKeep, writeSessionKeep } from "./util/sessionKeep";
import { USE_SSH_CONFIG_KEY, readUseSshConfig } from "./util/sshConfig";
import { UPDATE_BETA_KEY, readUpdateBeta } from "./util/updateChannel";
import { DEFAULT_RDP_OPTIONS, forgetRdpOptions, readRdpOptions, writeRdpOptions } from "./util/rdpOptions";
import { DEFAULT_VNC_OPTIONS, forgetVncOptions, readVncOptions, writeVncOptions } from "./util/vncOptions";
import { readServerNetworkCard, writeServerNetworkCard, type NetworkCardChoice } from "./util/networkCards";
import { Sidebar } from "./components/Sidebar";
import { OpenServerMenu } from "./components/OpenServerMenu";
import { APP_SHORTCUTS, TAB_CLICKS, matchClick, matchShortcut } from "./util/shortcuts";
import { accentOf } from "./util/serverLook";
import { folderTree } from "./util/folderTree";
import { CommandScope, parseCommandScope, scopeToJson } from "./util/commandScope";
import CommandScopePicker from "./components/CommandScopePicker";
import type { HeldDeletion } from "./components/HeldDeletions";
import { ScriptsTab, type ScriptItem, type ScriptsTabHandle } from "./components/ScriptsTab";
import { forgetAllMirrorRuns, forgetMirrorRuns } from "./util/mirrorRuns";
import { forgetScriptRun, forgetScriptRuns } from "./util/sftpScript";
import { isFtp, serverProtocol, type ServerProtocol } from "./util/serverProtocol";
import { DEFAULT_SERIAL, SERIAL_ROW_PORT, serialOf } from "./util/serialSettings";
import { startupChoice } from "./util/startupChoice";
import { ai, errText, AI_CHATS_DELETED_EVENT, AI_LEVEL_EVENT, AI_OPEN_EVENT, AI_OPEN_SERVER_EVENT, type AiOpenServerDetail } from "./util/aiApi";
import { setAiServers, AI_CONNECT_EVENT, type AiConnectDetail, type AiServerState } from "./util/aiServers";
import { clearAiFocus, clearFeeds, requestAiFocus } from "./util/aiEvents";
import { ErrorBoundary, Guarded } from "./ui/ErrorBoundary";
import { FormError, unsavedQuestion, useUnsavedGuard } from "./ui/slideOverForm";
import { normalizeMirror, normalizeTunnel, parseObjectList } from "./util/serverJson";
import { tk, tn, tx, useT } from "./i18n";
import { joinSentences } from "./util/sentences";
import { heldAsShown, heldChanged, isMove, movedOnTheWay, shareGoneFrom, type ShareGone } from "./util/held";
import { useAppLocked } from "./util/appLock";
import { serversCalled } from "./util/openRequest";
import { sameServerFields } from "./util/serverRow";
import { useWindowNote } from "./components/WindowNote";
import {
  AI_PAGE_ASKED, CAN_DETACH, FONT_SIZE_ASKED, MAIN_WINDOW, TAB_DRAGGING, TAB_ENDED, TAB_LOG, TAB_NOT_UPLOADED, TAB_RENAMED, TAB_RETURNED, TAB_STATE, TERM_NEW_ASKED, WINDOW_LOST,
  askForAttention, freezeSession, isSessionPackage, moveToNewWindow, relayWindowEvents, sessionBlocked, setArrivals, thawSession,
  type Returned, type SessionPackage, type TabDragging, type TabState,
} from "./util/detach";

// The unlocked app is a chunk of its own (workspace.ts); these stand in for its
// components and render them directly once it is loaded.
const QuickConnectModal = fromWorkspace("QuickConnectModal");
const NodeGrid = fromWorkspace("NodeGrid");
const AddNodePanel = fromWorkspace("AddNodePanel");
const TerminalView = fromWorkspace("TerminalView");
const SettingsPanel = fromWorkspace("SettingsPanel");
const ProfilePanel = fromWorkspace("ProfilePanel");
const SessionView = fromWorkspace("SessionView");
const RdpSessionView = fromWorkspace("RdpSessionView");
const TelnetSessionView = fromWorkspace("TelnetSessionView");
const LocalSessionView = fromWorkspace("LocalSessionView");
const FtpSessionView = fromWorkspace("FtpSessionView");
const VncSessionView = fromWorkspace("VncSessionView");
const MonitoringPanel = fromWorkspace("MonitoringPanel");
const AiPage = fromWorkspace("AiPage");
const AgentsPanel = fromWorkspace("AgentsPanel");

const appWindow = getCurrentWindow();

// How long Lock waits for the open tabs to disconnect: a stuck mirror holds a
// disconnect for 2 s (mirror.rs), and an ordinary one takes moments.
const LOGOUT_DISCONNECT_LIMIT_MS = 3000;
// The login and key forms with nothing in them.
const EMPTY_CRED = { id: null, name: "", auth_type: "password", username: "", password: "", key_id: null };
const EMPTY_KEY = { id: null, name: "", public_key: "", private_key: "", passphrase: "" };
// How long a slide-over takes to slide out (their duration-500).
const SLIDE_OUT_MS = 500;
// A tab dragged lower than this (80 px under the 40 px title bar) leaves for
// a window of its own when let go (util/detach).
const TAB_OUT_Y = 120;
// The status words a Wall tile shows while its session isn't connected (the
// values of sessionStatuses; tk so the translation list finds them).
const SESSION_STATUS: Record<string, string> = {
  connecting: tk("connecting"),
  connected: tk("connected"),
  failed: tk("failed"),
  disconnected: tk("disconnected"),
  idle: tk("idle"),
};

// Sessions can be either DB-backed (saved node, `serverId > 0`) or quick
// connect (one-shot, `serverId === 0` and `quickAuth` populated). SessionView
// forwards `quickAuth` to `initiate_connection` which uses it instead of
// looking up the DB row.
// `serverUuid` is the saved server's sync id, which keys this device's own
// per-server settings (the Shell button, see util/shellSync.ts).
// `openOnly`: opened when the profile was unlocked, without connecting (the
// server's "At startup: Open the tab"); the tab waits for Connect
// (hooks/useWaitToConnect).
type Session = { id: string; serverId: number; serverName: string; serverUuid?: string | null; protocol?: ServerProtocol; mirrors?: string; startDir?: string; runOnConnect?: string; runOnConnectEvery?: boolean; runOnConnectHeld?: boolean; quickAuth?: QuickAuth | null; openOnly?: boolean; local?: LocalTab };
// A tab with a shell on this computer (#442, LocalSessionView): no server behind it.
type LocalTab = { id: string; name: string; kind: string };

// What a cloud sync did (lib.rs). With `trouble` it broke off half-way, and the
// rest is what it did until then.
type SyncReport = { pushed: number; pulled: number; key_change: boolean; removed?: number; emptied?: number; backup?: string | null; trouble?: string | null };

// A saved server's tab, as a click on it opens it.
function sessionOf(server: any): Session {
  return {
    id: `session-${server.id}`,
    serverId: server.id,
    serverName: server.name,
    protocol: serverProtocol(server.protocol),
    // Pass the raw mirrors JSON through to SessionView so the
    // MirrorsPanel can pre-populate "Saved on this node" without
    // another round-trip to the backend.
    mirrors: server.mirrors,
    // Where its files open the first time in the tab (#463).
    startDir: server.start_dir || "",
    serverUuid: server.uuid ?? null,
    // Commands to auto-run once on the first terminal (see SessionView).
    runOnConnect: server.run_on_connect || "",
    // And once into each new terminal of the tab (#256).
    runOnConnectEvery: !!server.run_on_connect_every,
    // Set or changed elsewhere, not allowed here yet: SessionView asks
    // before typing them.
    runOnConnectHeld: (server.held || []).includes("run_on_connect"),
  };
}

function DesktopApp() {
  const t = useT();
  const [isUnlocked, setIsUnlocked] = useState(false);
  // Multi-exec broadcast state lives in a shared provider (see App.tsx) so
  // TerminalView instances across every tab can read `enabled` + `targets`
  // without prop-drilling. The pill in the tab strip is the toggle + picker.
  const broadcast = useBroadcast();
  const [broadcastMenuOpen, setBroadcastMenuOpen] = useState(false);
  // `activeProfile` is the name the user picked + unlocked. Stays null
  // until ProfileSelectPage's onUnlocked fires, at which point the app
  // flips straight into the main view — no intermediate state.
  const [activeProfile, setActiveProfile] = useState<string | null>(null);
  // Per-entity cloud sync of the OPEN profile (the new Last-Write-Wins model).
  // `cloudSyncing` gates the sidebar button; `lastSyncLabel` feeds its tooltip.
  const [cloudSyncing, setCloudSyncing] = useState(false);
  const [lastSyncLabel, setLastSyncLabel] = useState<string | null>(null);
  const [activeView, setActiveView] = useState<string>("nodes");
  const [sessions, setSessions] = useState<Session[]>([]);
  // Tracks the live status of each open session ('connecting' | 'connected'
  // | 'failed' | 'disconnected', or 'idle' for an RDP tab on Android that
  // has nothing to connect yet). Updated via the callback every SessionView
  // fires on its own status change — single source of truth for the dot
  // colour on each tab. Cleared when a session is closed.
  const [sessionStatuses, setSessionStatuses] = useState<Record<string, string>>({});
  // Right-click menu pinned to a session tab. Closed by any click outside or
  // by choosing one of the menu items.
  const [tabMenu, setTabMenu] = useState<{ x: number; y: number; sessionId: string } | null>(null);
  // Names given to session tabs ("Rename tab" in that menu, or a
  // double-click), by session id, so two tabs of one server can differ.
  // Shown wherever the tab's name is; the server's own name stays its
  // identity (logs, prompts, tools). Dropped when the session closes and on
  // lock: session ids come from each profile's server ids, so another
  // profile would reuse them.
  const [tabNames, setTabNames] = useState<Record<string, string>>({});
  // The title a program in a terminal set itself (OSC 0/2, #391), by session
  // id: the active terminal's, cleaned (util/terminalTitle). Shown on the tab
  // after the name, and only there: lists, prompts and dialogs keep the
  // server's own name. Dropped when the session closes and on lock, like
  // tabNames: session ids come from each profile's server ids, so another
  // profile would reuse them.
  const [oscTitles, setOscTitles] = useState<Record<string, string>>({});
  const clearOscTitle = (sid: string) => setOscTitles(prev => { const { [sid]: _, ...rest } = prev; return rest; });
  // The tab whose menu shows the name editor; gone with the menu.
  const [tabRename, setTabRename] = useState<string | null>(null);
  // "Split view with" in that menu lists the other tabs once it is opened.
  const [tabSplitOpen, setTabSplitOpen] = useState(false);
  useEffect(() => {
    if (!tabMenu) setTabRename(null);
    setTabSplitOpen(false);
  }, [tabMenu]);
  const tabLabel = (s: Session) => tabNames[s.id] ?? s.serverName;
  const clearTabName = (sid: string) => setTabNames(prev => { const { [sid]: _, ...rest } = prev; return rest; });
  // Sessions merged into the current session-view canvas. When a session
  // tab is being viewed and this set is non-empty, its SessionView renders
  // side-by-side with each merged partner instead of full-width. Used by
  // the "Merge with…" context action on session tabs so users don't need
  // a separate Compare page to see two servers together.
  const [mergedSessionIds, setMergedSessionIds] = useState<string[]>([]);
  // "Wall" pinboard — a permanent tab at the end of the session strip
  // that hosts a user-controlled grid of individual terminals. Each
  // pin is a (sessionId, terminalId) pair; the tile mounts its OWN
  // TerminalView with `attachOnly=true`, hitching onto the same PTY
  // as the primary xterm in the session tab. That means the session
  // still owns the PTY lifecycle (open on tab creation, close on tab
  // close) and the Wall tile is a live mirror — it receives every
  // byte the PTY writes and can also send input into it. Trade-off:
  // scrollback in the Wall tile only accumulates from the moment of
  // pin (the primary xterm holds the full pre-pin history), and the
  // two xterms may fight briefly over resize_terminal on view switch,
  // which reflows correctly once one settles.
  type WallItem = { id: string; sessionId: string; terminalId: string };
  const [wallItems, setWallItems] = useState<WallItem[]>([]);
  // User-controlled grid density. Higher = smaller tiles, tighter row
  // packing. Clamped at 1..6 which covers phone-portrait (1) through
  // wide-monitor (6) comfortably; anything past 6 makes xterm columns
  // useless.
  const [wallCols, setWallCols] = useState<number>(2);
  // Rows on screen at once (#174): 0 = as many as the tiles need, each at
  // least WALL_MIN_ROW tall; a number = that many rows fill the screen, and
  // tiles past columns × rows scroll.
  const [wallRows, setWallRows] = useState<number>(0);
  // The grid area's height, so each row gets an explicit one. A flexible
  // row grew with the terminal in it, which fits itself to the row: a row
  // that had filled the screen kept doing so, and the Wall scrolled.
  const wallAreaRef = useRef<HTMLDivElement | null>(null);
  const [wallAreaH, setWallAreaH] = useState(0);
  const [wallPickerOpen, setWallPickerOpen] = useState(false);
  // Per-session terminals + active terminal id, bubbled up from each
  // SessionView via onTerminalsChange. Sourced here so the Wall picker
  // and pin/unpin helpers can enumerate terminals without duplicating
  // SessionView's state.
  type SessionTerm = { id: string; title: string; container?: { name: string; useSudo: boolean } };
  const [sessionTerminals, setSessionTerminals] = useState<Record<string, SessionTerm[]>>({});
  const [sessionActiveTerm, setSessionActiveTerm] = useState<Record<string, string>>({});
  const handleTerminalsChange = useCallback((sid: string, terms: SessionTerm[], activeTermId: string) => {
    setSessionTerminals(prev => {
      const cur = prev[sid];
      if (cur && cur.length === terms.length && cur.every((t, i) => t.id === terms[i].id && t.title === terms[i].title)) {
        return prev;
      }
      return { ...prev, [sid]: terms };
    });
    setSessionActiveTerm(prev => (prev[sid] === activeTermId ? prev : { ...prev, [sid]: activeTermId }));
    // A terminal that closed leaves no tile behind, with nothing to show.
    setWallItems(prev => {
      const next = prev.filter(i => i.sessionId !== sid || terms.some(t => t.id === i.terminalId));
      return next.length === prev.length ? prev : next;
    });
  }, []);
  // A session's active terminal set (or cleared) its own title (OSC 0/2,
  // #391). Stable identity matters: SessionView memoises on prop equality,
  // same reasoning as handleTerminalsChange above. An unchanged title is a
  // no-op so a program that re-sends its title doesn't re-render the app.
  const handleSessionTitle = useCallback((sid: string, title: string) => {
    if (title) {
      setOscTitles(prev => (prev[sid] === title ? prev : { ...prev, [sid]: title }));
    } else {
      setOscTitles(prev => {
        if (!(sid in prev)) return prev;
        const { [sid]: _, ...rest } = prev;
        return rest;
      });
    }
  }, []);
  const wallHasTerminal = (terminalId: string) => wallItems.some(i => i.terminalId === terminalId);
  const pinTerminalToWall = (sid: string, terminalId: string) => {
    if (wallHasTerminal(terminalId)) return;
    setWallItems(prev => [...prev, { id: `wall-${terminalId}`, sessionId: sid, terminalId }]);
  };
  const unpinTerminalFromWall = (terminalId: string) => {
    setWallItems(prev => prev.filter(i => i.terminalId !== terminalId));
  };
  const unpinSessionFromWall = (sid: string) => {
    setWallItems(prev => prev.filter(i => i.sessionId !== sid));
  };
  useEffect(() => {
    const el = wallAreaRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setWallAreaH(el.clientHeight));
    ro.observe(el);
    setWallAreaH(el.clientHeight);
    return () => ro.disconnect();
  }, [activeView]);
  // The grid's padding and gaps (p-1.5, gap-1.5), and the smallest row:
  // as many rows as needed don't go below 220 px (more scroll), a chosen
  // number of rows not below 120 px.
  const WALL_SPACE = 6;
  const wallRowHeight = (() => {
    const rows = wallRows || Math.max(1, Math.ceil(wallItems.length / wallCols));
    if (!wallAreaH) return "minmax(220px, 1fr)";
    const h = Math.floor((wallAreaH - 2 * WALL_SPACE - (rows - 1) * WALL_SPACE) / rows);
    return `${Math.max(wallRows ? 120 : 220, h)}px`;
  })();
  // Mobile-only session picker toggle. Horizontally-scrolling tabs eat
  // the whole title row on a 400 px phone; replacing them with a compact
  // dropdown gives the tab strip predictable width and matches iOS/
  // Android convention of "current context on top, tap to switch".
  const [mobileSessionPickerOpen, setMobileSessionPickerOpen] = useState(false);
  // The list hangs under the session pill, which a phone shows only while a
  // session is open. Closing the last session from the list took the pill
  // away with the list still marked open, so the next session started with
  // the list up and its backdrop over the whole screen.
  useEffect(() => {
    if (sessions.length === 0) setMobileSessionPickerOpen(false);
  }, [sessions.length]);
  const handleSessionStatus = useCallback((sessionId: string, status: string) => {
    setSessionStatuses((prev) => (prev[sessionId] === status ? prev : { ...prev, [sessionId]: status }));
  }, []);

  // Sessions whose connect is waiting on the user (host-key, 2FA or login
  // prompt). A background tab's prompt is hidden along with the tab, so the
  // tab strip marks it instead.
  const [promptSessions, setPromptSessions] = useState<Set<string>>(() => new Set());
  const handlePromptChange = useCallback((sessionId: string, waiting: boolean) => {
    setPromptSessions((prev) => {
      if (prev.has(sessionId) === waiting) return prev;
      const next = new Set(prev);
      if (waiting) next.add(sessionId);
      else next.delete(sessionId);
      return next;
    });
  }, []);
  // Tabs moved into windows of their own (util/detach), by window label: the
  // tab as it was here, and how it is there now, as its window tells. It
  // comes back here when its window closes.
  // The ref is always the latest: the windows' events read it, and may come
  // before a render.
  type DetachedTab = { label: string; session: Session; status: string; prompt: boolean };
  const [detached, setDetached] = useState<Record<string, DetachedTab>>({});
  const detachedRef = useRef(detached);
  const updateDetached = (change: (prev: Record<string, DetachedTab>) => Record<string, DetachedTab>) => {
    const next = change(detachedRef.current);
    if (next === detachedRef.current) return;
    detachedRef.current = next;
    setDetached(next);
  };
  const detachedTabOf = (sid: string) => Object.values(detachedRef.current).find((d) => d.session.id === sid);
  // Windows lost before their tab had left here (detachTab sees to them).
  const lostWindows = useRef(new Set<string>());
  // Locks so far: a tab that finishes moving after one doesn't stay open.
  const lockCount = useRef(0);
  // The window whose tab is dragged over this one by its chip: letting go
  // puts the tab back here.
  const [dropHint, setDropHint] = useState<string | null>(null);
  // Why a tab couldn't move, at the top of the window.
  const [windowNote, showWindowNote] = useWindowNote();
  // Each saved server's open tab, as its dot shows it on the server's card.
  const serverTabs = useMemo(() => {
    const open: Record<number, string> = {};
    for (const s of sessions) {
      if (s.serverId == null) continue;
      open[s.serverId] = promptSessions.has(s.id) ? "waiting" : (sessionStatuses[s.id] ?? "connecting");
    }
    for (const d of Object.values(detached)) {
      if (d.session.serverId == null) continue;
      open[d.session.serverId] = d.prompt ? "waiting" : d.status;
    }
    return open;
  }, [sessions, sessionStatuses, promptSessions, detached]);
  // The tabs' order on the strip, by session id: dragging a tab changes it,
  // and a new tab goes at the end. The sessions keep their own order, so
  // their views are never moved around in the page.
  const [tabOrder, setTabOrder] = useState<string[]>([]);
  const orderedSessions = useMemo(() => {
    const byId = new Map(sessions.map((s) => [s.id, s]));
    const out: Session[] = [];
    for (const id of tabOrder) {
      const s = byId.get(id);
      if (s) { out.push(s); byId.delete(id); }
    }
    for (const s of sessions) if (byId.has(s.id)) out.push(s);
    return out;
  }, [sessions, tabOrder]);
  // A closed tab leaves the order: opened again, it goes at the end, and the
  // next profile, whose tabs are numbered the same way, doesn't get its places.
  // A tab in a window of its own stays: it is away, not closed, and it takes
  // its place again when it is handed back. The lock empties both, so no place
  // is carried into the next profile.
  useEffect(() => {
    const open = new Set(sessions.map((s) => s.id));
    for (const d of Object.values(detached)) open.add(d.session.id);
    setTabOrder((prev) => (prev.every((id) => open.has(id)) ? prev : prev.filter((id) => open.has(id))));
  }, [sessions, detached]);
  // The tab being dragged along the strip, once it has moved.
  const [draggingTab, setDraggingTab] = useState<string | null>(null);
  // The + after the tabs: its menu opens under it.
  const [openServerAnchor, setOpenServerAnchor] = useState<HTMLElement | null>(null);

  // Maximize state mirrored from the OS window so the title-bar button can
  // swap its icon (single square = maximize, overlapping squares = restore)
  // and so the double-click drag-region handler always knows the correct
  // direction to toggle. Tauri's onResized event fires for every maximize /
  // restore / OS-driven snap, so it's the authoritative signal.
  const [isMaximized, setIsMaximized] = useState(false);
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    appWindow.isMaximized().then(setIsMaximized).catch(() => {});
    appWindow.onResized(() => {
      appWindow.isMaximized().then(setIsMaximized).catch(() => {});
    }).then((fn) => { unlisten = fn; }).catch(() => {});
    return () => { if (unlisten) unlisten(); };
  }, []);
  const toggleMaximize = useCallback(() => {
    appWindow.toggleMaximize().catch(console.error);
  }, []);

  // App version for the title bar, pulled from Tauri (tauri.conf.json) rather
  // than hardcoded so it can never drift from the real build. Shown faded next
  // to the brand name; stays empty (renders nothing) if the call ever fails.
  const [appVersion, setAppVersion] = useState<string>("");
  useEffect(() => {
    getVersion().then(setAppVersion).catch(() => {});
  }, []);

  // Persist the user's current folder across NodeGrid unmount/remount cycles.
  // NodeGrid is conditionally rendered (`activeView === "nodes" && ...`), so
  // its local state used to vanish the moment the user opened a session tab
  // — and they'd come back to the root folder view instead of the folder
  // they were browsing. Lifting the state here keeps the position sticky
  // for the whole profile session.
  const [activeFolderId, setActiveFolderId] = useState<number | null>(null);
  const [isPanelOpen, setIsPanelOpen] = useState(false);
  const [isQuickConnectOpen, setIsQuickConnectOpen] = useState(false);
  // Whether the host it saves goes to other people too, asked as it opens.
  const [quickToMembers, setQuickToMembers] = useState(false);
  useEffect(() => {
    if (!isQuickConnectOpen) return;
    let closed = false;
    invoke<{ share_id: string | null; role: string | null }>("profile_share_status")
      .then((s) => { if (!closed) setQuickToMembers(!!s.share_id && s.role !== "user"); }, () => {});
    return () => { closed = true; };
  }, [isQuickConnectOpen]);
  const [servers, setServers] = useState<any[]>([]);
  const [credentials, setCredentials] = useState<any[]>([]);
  const [sshKeys, setSshKeys] = useState<any[]>([]);
  const [folders, setFolders] = useState<any[]>([]);
  const [commands, setCommands] = useState<any[]>([]);
  const [logs, setLogs] = useState<{ msg: string, type: string, time: string }[]>([]);
  const [isCommandPanelOpen, setIsCommandPanelOpen] = useState(false);
  // `scope`: which servers it's for (util/commandScope); null for all of them.
  const [editCommandData, setEditCommandData] = useState<{ id: number | null, title: string, content: string, scope: CommandScope | null, is_secret: boolean, tags: string }>({ id: null, title: "", content: "", scope: null, is_secret: false, tags: "" });

  const [notes, setNotes] = useState<any[]>([]);
  const [isNotePanelOpen, setIsNotePanelOpen] = useState(false);
  const [editNoteData, setEditNoteData] = useState<{ id: number | null, title: string, body: string }>({ id: null, title: "", body: "" });
  // Shared query across Library sub-tabs. Persisting the string across a
  // Commands↔Notes switch lets the user narrow both lists with the same
  // typing — filter is applied against whichever array is active.
  const [libraryQuery, setLibraryQuery] = useState("");
  const [libraryTab, setLibraryTab] = useState<"commands" | "notes" | "scripts">("commands");
  // The commands' open folder, and the folders whose subfolders show
  // (LibraryCommands). Here for the same reason.
  const [libraryFolder, setLibraryFolder] = useState<string | null>(null);
  const [libraryUnfolded, setLibraryUnfolded] = useState<ReadonlySet<string>>(new Set());
  // The Scripts tab keeps its own list (ScriptsTab); this copy is for the
  // count, and `scriptsReload` has the tab load again after a sync.
  const [libraryScripts, setLibraryScripts] = useState<ScriptItem[]>([]);
  const [scriptsReload, setScriptsReload] = useState(0);
  const libraryScriptsRef = useRef<ScriptsTabHandle | null>(null);

  const [isCredPanelOpen, setIsCredPanelOpen] = useState(false);
  const [editCredData, setEditCredData] = useState<any>(EMPTY_CRED);

  const [isKeyPanelOpen, setIsKeyPanelOpen] = useState(false);
  const [editKeyData, setEditKeyData] = useState<any>(EMPTY_KEY);
  const [formError, setFormError] = useState("");
  const commandPanelRef = useSlideOverFocus(isCommandPanelOpen);
  const notePanelRef = useSlideOverFocus(isNotePanelOpen);
  const credPanelRef = useSlideOverFocus(isCredPanelOpen);
  const keyPanelRef = useSlideOverFocus(isKeyPanelOpen);
  // A panel or modal over the app: everything behind it goes inert, so Tab
  // can't walk into a server list or a terminal under the backdrop.
  const overlayOpen = isPanelOpen || isQuickConnectOpen || isCommandPanelOpen || isNotePanelOpen || isCredPanelOpen || isKeyPanelOpen;

  const defaultNode = {
    id: null as number | null,
    // "ssh", "rdp" (issue #3: it opens in the system's RDP app), "telnet"
    // (#179: it opens in a terminal, over telnet), "serial" (#451: a terminal
    // on a serial port of this computer), "vnc" (its screen in the tab)
    // or one of the FTP kinds (its files in the tab; util/serverProtocol).
    protocol: "ssh" as ServerProtocol,
    // An RDP server's window and sharing on this device (util/rdpOptions).
    rdpOptions: { ...DEFAULT_RDP_OPTIONS },
    // An SSH server's keepalives and reconnecting on this device (util/sessionKeep).
    sessionKeep: { ...DEFAULT_SESSION_KEEP },
    // An SSH or telnet server's session log on this device (util/sessionLog).
    logChoice: "default",
    // A VNC server's speed and quality on this device (util/vncOptions).
    vncOptions: { ...DEFAULT_VNC_OPTIONS },
    // A serial port's line settings (#451): synced with the node
    // (util/serialSettings); its name is the host.
    serial: { ...DEFAULT_SERIAL },
    // The network card its connections leave by on this device; null is
    // Automatic (util/networkCards).
    networkCard: null as NetworkCardChoice | null,
    name: "", host: "", port: 22, username: "", password: "",
    // "custom_pass" picked as default because most users adding a new
    // server have a password in hand; the vault option is mainly useful
    // *after* they've saved a few credentials and want to reuse one.
    authType: "custom_pass", credentialId: "", folderId: "", keyId: "",
    proxyType: "none", proxyHost: "", proxyPort: 1080,
    tunnels: [] as { local: string, remote: string, type: string, name?: string, stopped?: boolean }[],
    // At startup: autostart = open the tab and connect (SSH servers only);
    // autoOpen = open the tab without connecting (any kind of server).
    autostart: false,
    autoOpen: false,
    mirrors: [] as { local: string, remote: string, soft_delete: boolean, excludes: string[], includes: string[], direction: string, conflict_resolution: string }[],
    // The folders its files open in (#463): on the server, synced with it, and
    // on this computer, this device's own (util/startFolders).
    startDir: "" as string,
    startDirHere: "" as string,
    // A serial port's name on this computer (#479), this device's own.
    serialPortHere: "" as string,
    // An RDP server's RD Gateway (#475): its address ("" for none) and the
    // saved login it takes ("" for the server's own). Synced with the server.
    rdpGateway: "" as string,
    rdpGatewayLogin: "" as string,
    color: null as string | null,
    // Its glyph in the lists, a key from util/nodeIcons. null = the one its
    // kind of connection gives it.
    icon: null as string | null,
    // Free-form per-node description / runbook text. Lives on the server row
    // in the encrypted vault. Empty string by default — the textarea in the
    // panel renders a placeholder when blank.
    notes: "" as string,
    // Commands auto-typed into the FIRST terminal on the INITIAL connect only
    // (never on reconnect). Newline-separated. Empty = off.
    runOnConnect: "" as string,
    // Also typed once into every new terminal of the server (#256).
    runOnConnectEvery: false,
    // ProxyJump: id (as a string, like credentialId/folderId) of another node
    // to bounce through. Empty = connect directly. parseInt'd to a number (or
    // null) at save time.
    jumpHostId: "" as string,
    // Read-only attribution shown in the edit panel: who last edited this node
    // (email, when set) + the HLC stamp of that edit. Null on a new node.
    editedBy: null as string | null,
    updatedAt: null as string | null,
    // True only after the user typed into the password field on this form
    // instance. If still false at save time, the backend uses
    // `preserve_password` to keep the existing DB column. Without this
    // flag a transient `reveal_server_password` failure would silently
    // wipe the stored secret.
    password_dirty: false,
    // The row it was filled from when editing a server, for Save to see what
    // changed in it since (handleEditNode).
    loaded: null as Record<string, unknown> | null,
  };

  // Live width-based "narrow viewport" flag. Replaces a one-shot UA check
  // that couldn't see a desktop window being shrunk by the user — the new
  // hook updates on every resize so layout swaps follow the actual width.
  const isMobile = useIsNarrow();
  // The phone's dock steps aside while the keyboard leaves little height.
  const dockAway = useTypingInShortPage() && isMobile;

  // The tab strip, when its tabs don't fit (#322): which ends have more tabs
  // past them. Tabs coming, going or changing width are followed as well as
  // the strip's own width and scroll.
  const tabStripEl = useRef<HTMLDivElement | null>(null);
  const tabStripUnwatch = useRef<(() => void) | null>(null);
  const [tabsPast, setTabsPast] = useState({ left: false, right: false });
  const measureTabStrip = useCallback(() => {
    const el = tabStripEl.current;
    if (!el) return;
    const left = el.scrollLeft > 1;
    const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
    setTabsPast(p => (p.left === left && p.right === right ? p : { left, right }));
  }, []);
  // A ref callback, not an effect: the strip only exists once a profile is
  // open, and is watched from the moment it shows.
  const tabStripRef = useCallback((el: HTMLDivElement | null) => {
    tabStripUnwatch.current?.();
    tabStripUnwatch.current = null;
    tabStripEl.current = el;
    if (!el) return;
    const sizes = new ResizeObserver(measureTabStrip);
    const watch = () => {
      sizes.disconnect();
      sizes.observe(el);
      for (const tab of Array.from(el.children)) sizes.observe(tab);
      measureTabStrip();
    };
    watch();
    const tabs = new MutationObserver(watch);
    tabs.observe(el, { childList: true });
    el.addEventListener("scroll", measureTabStrip, { passive: true });
    tabStripUnwatch.current = () => {
      sizes.disconnect();
      tabs.disconnect();
      el.removeEventListener("scroll", measureTabStrip);
    };
  }, [measureTabStrip]);
  const tabScroll = (): ScrollBehavior =>
    window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth";
  // The tab on screen is kept in view, a new one too: otherwise it opens
  // past the end of a full strip, where nothing shows it.
  useEffect(() => {
    const el = tabStripEl.current;
    if (!el || !activeView.startsWith("session-")) return;
    const tab = Array.from(el.children).find((c) => (c as HTMLElement).dataset.tabId === activeView);
    if (!tab) return;
    const box = el.getBoundingClientRect();
    const r = tab.getBoundingClientRect();
    // Room for the arrow over each end.
    const room = 32;
    const left = r.left - box.left + el.scrollLeft;
    const right = left + r.width;
    if (left < el.scrollLeft + room) el.scrollTo({ left: Math.max(0, left - room), behavior: tabScroll() });
    else if (right > el.scrollLeft + el.clientWidth - room) el.scrollTo({ left: right - el.clientWidth + room, behavior: tabScroll() });
  }, [activeView, sessions.length]);
  const scrollTabs = (dir: -1 | 1) => {
    const el = tabStripEl.current;
    if (el) el.scrollBy({ left: dir * Math.max(120, el.clientWidth * 0.7), behavior: tabScroll() });
  };

  const [newNode, setNewNode] = useState(defaultNode);
  // A closed panel stays mounted, its fields hidden: what it held goes once it
  // has slid out, or a revealed password, key or passphrase would stay in the
  // page after it was put away.
  useEffect(() => {
    if (isPanelOpen) return;
    const t = setTimeout(() => setNewNode(defaultNode), SLIDE_OUT_MS);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isPanelOpen]);
  useEffect(() => {
    if (isCredPanelOpen) return;
    const t = setTimeout(() => setEditCredData(EMPTY_CRED), SLIDE_OUT_MS);
    return () => clearTimeout(t);
  }, [isCredPanelOpen]);
  useEffect(() => {
    if (isKeyPanelOpen) return;
    const t = setTimeout(() => setEditKeyData(EMPTY_KEY), SLIDE_OUT_MS);
    return () => clearTimeout(t);
  }, [isKeyPanelOpen]);
  const [appSettings, setAppSettings] = useState({
    primaryColor: readPrimaryColor(),
    backgroundColor: readBackgroundColor(),
    terminalFontSize: readFontSize(),
    // '' = the built-in cross-platform monospace stack (see util/terminalFont).
    terminalFontFamily: readFontFamily(),
    // '' = the app's own interface font (see util/uiFont).
    uiFontFamily: readUiFontFamily(),
    // Lines each terminal keeps above the screen. See util/terminalScrollback.
    terminalScrollback: readScrollback(),
    // Colours (util/terminalTheme): a scheme's id, the user's own scheme as
    // Windows Terminal JSON ("" for none), bold in bright colours, and
    // "keep text readable".
    terminalTheme: readThemeId(),
    terminalCustomScheme: (() => { const s = readCustomScheme(); return s ? schemeToWindowsTerminalJson(s) : ""; })(),
    terminalBoldBright: readBoldBright(),
    terminalMinContrast: readMinContrast(),
    // Off by default: terminals start the remote account's own shell, same
    // as before this setting existed. See util/terminalShell.
    useLocalShell: readUseLocalShell(),
    // On by default: tabs show the title a program sets after their name. See
    // util/terminalTitle.
    showTerminalTitles: readShowTerminalTitles(),
    // Off by default: a terminal left with `exit` or Ctrl+D closes. See
    // util/closeOnExit.
    closeOnExit: readCloseOnExit(),
    // Off by default: a program on the server may put what it copies on this
    // device's clipboard (OSC 52). See util/osc52.
    serverCopy: readServerCopy(),
    // On by default: logins may use keys from an ssh-agent on this computer.
    // See util/sshAgent.
    useSshAgent: readUseSshAgent(),
    // On by default: idle sessions send keepalives, and a dropped one logs back
    // in by itself. See util/sessionKeep.
    sendKeepalives: readSendKeepalivesDefault(),
    autoReconnect: readAutoReconnectDefault(),
    // On by default: connections use what ~/.ssh/config says about a host.
    // See util/sshConfig.
    useSshConfig: readUseSshConfig(),
    // Auto-sync defaults ON. Per-device (localStorage), like the other prefs.
    autoSync: localStorage.getItem('submarine-auto-sync') !== 'off',
    // Background pull cadence in minutes (min 1). Only gates the periodic
    // "pull collaborators' changes" timer — your own edits still push ~6s after
    // you stop typing regardless of this.
    syncIntervalMin: Math.max(1, parseInt(localStorage.getItem('submarine-sync-interval-min') || '5', 10) || 5),
    // Off by default: the update notice tells about full releases only. See
    // util/updateChannel.
    updateBeta: readUpdateBeta(),
    // On by default: the recent servers for the row on the Servers page
    // (the pinned ones show either way). See util/recentServers.
    showRecentServers: readShowRecent(),
    // On by default: the Servers page's "This PC" row (Windows). See
    // util/localShells.
    showThisPc: readShowThisPc(),
  });

  useEffect(() => {
    applyTheme(appSettings.primaryColor, appSettings.backgroundColor);
    localStorage.setItem(PRIMARY_COLOR_KEY, appSettings.primaryColor);
    localStorage.setItem(BG_COLOR_KEY, appSettings.backgroundColor);
    localStorage.setItem(FONT_SIZE_KEY, appSettings.terminalFontSize.toString());
    localStorage.setItem(FONT_FAMILY_KEY, appSettings.terminalFontFamily);
    localStorage.setItem(UI_FONT_FAMILY_KEY, appSettings.uiFontFamily);
    localStorage.setItem(SCROLLBACK_KEY, String(appSettings.terminalScrollback));
    localStorage.setItem(THEME_KEY, appSettings.terminalTheme);
    if (appSettings.terminalCustomScheme) localStorage.setItem(CUSTOM_THEME_KEY, appSettings.terminalCustomScheme);
    else localStorage.removeItem(CUSTOM_THEME_KEY);
    localStorage.setItem(BOLD_BRIGHT_KEY, appSettings.terminalBoldBright ? 'on' : 'off');
    localStorage.setItem(MIN_CONTRAST_KEY, appSettings.terminalMinContrast ? 'on' : 'off');
    localStorage.setItem(USE_LOCAL_SHELL_KEY, appSettings.useLocalShell ? 'on' : 'off');
    localStorage.setItem(SHOW_TERMINAL_TITLES_KEY, appSettings.showTerminalTitles === false ? 'off' : 'on');
    localStorage.setItem(CLOSE_ON_EXIT_KEY, appSettings.closeOnExit ? 'on' : 'off');
    localStorage.setItem(SERVER_COPY_KEY, appSettings.serverCopy ? 'on' : 'off');
    localStorage.setItem(USE_SSH_AGENT_KEY, appSettings.useSshAgent ? 'on' : 'off');
    // Monitoring reads it at each connect, in the background. A phone or
    // tablet has no ssh-agent (see readUseSshAgentForMonitor).
    invoke("set_use_ssh_agent", { enabled: !IS_MOBILE && appSettings.useSshAgent }).catch(() => {});
    localStorage.setItem(SEND_KEEPALIVES_KEY, appSettings.sendKeepalives === false ? 'off' : 'on');
    localStorage.setItem(AUTO_RECONNECT_KEY, appSettings.autoReconnect === false ? 'off' : 'on');
    localStorage.setItem(USE_SSH_CONFIG_KEY, appSettings.useSshConfig ? 'on' : 'off');
    invoke("set_use_ssh_config", { enabled: appSettings.useSshConfig }).catch(() => {});
    localStorage.setItem('submarine-auto-sync', appSettings.autoSync ? 'on' : 'off');
    localStorage.setItem('submarine-sync-interval-min', String(appSettings.syncIntervalMin));
    localStorage.setItem(UPDATE_BETA_KEY, appSettings.updateBeta ? 'on' : 'off');
    localStorage.setItem(SHOW_RECENT_KEY, appSettings.showRecentServers === false ? 'off' : 'on');
    localStorage.setItem(SHOW_THIS_PC_KEY, appSettings.showThisPc === false ? 'off' : 'on');
    // Tell already-mounted terminals to re-fit with the new font size / face.
    // Without this dispatch the listener in TerminalView is dead code and
    // users have to close+reopen every terminal to see a size change.
    window.dispatchEvent(new CustomEvent('submarine-settings-changed'));
  }, [appSettings]);

  // A pinch on a terminal and the key bar's text-size keys (util/terminalFont).
  useEffect(() => {
    const onRequest = (e: Event) => {
      const request = (e as CustomEvent).detail;
      setAppSettings((s) => {
        const size = requestedFontSize(s.terminalFontSize, request);
        return size === s.terminalFontSize ? s : { ...s, terminalFontSize: size };
      });
    };
    window.addEventListener(FONT_SIZE_REQUEST, onRequest);
    return () => window.removeEventListener(FONT_SIZE_REQUEST, onRequest);
  }, []);

  // The interface font and the font for text in columns (util/uiFont): set on
  // the page only when one of the two faces changes, since a change restyles
  // every element.
  useEffect(() => {
    applyFonts(appSettings.terminalFontFamily, appSettings.uiFontFamily);
  }, [appSettings.terminalFontFamily, appSettings.uiFontFamily]);

  // Nothing to set up before the first screen, so the profile picker is the
  // first frame (a "Loading…" screen here cost a render and a black frame):
  //  - The window's size and position are restored natively by the
  //    window-state plugin. The page never resizes the window.
  //  - `isMobile` is driven by `useIsNarrow()` (live viewport hook).
  //  - The profile picker comes first, so no vault is probed here;
  //    `dbExists` is set inside `handleProfileSelected` when the user picks
  //    a profile.

  // Stable per-session close handler. Allocated once per (sess.id) pair so
  // SessionView's memo comparison stays cheap and the prop reference doesn't
  // change just because some other session re-rendered. The closure reads
  // setters which are themselves stable via useState.
  const closeHandlersRef = useRef<Map<string, () => void>>(new Map());
  const getCloseHandler = useCallback((sessId: string) => {
    let h = closeHandlersRef.current.get(sessId);
    if (!h) {
      h = () => {
        setSessions(prev => prev.filter(s => s.id !== sessId));
        setSessionStatuses(prev => { const { [sessId]: _, ...rest } = prev; return rest; });
        clearTabName(sessId);
        clearOscTitle(sessId);
        forgetScriptRun(sessId);
        forgetMirrorRuns(sessId);
        setActiveView(prev => (prev === sessId ? "nodes" : prev));
        // Purge the closing session from broadcast state so a stale id doesn't
        // linger in the target set (would let a user re-enable broadcast and
        // silently exclude a phantom target from the count).
        broadcast.removeSession(sessId);
        // If the closing session was merged as a side pane in another
        // session's canvas, drop it — otherwise the tile would render
        // an empty <SessionView>. Collapse the whole split when it
        // falls below the 2-pane minimum.
        setMergedSessionIds(prev => {
          const next = prev.filter(id => id !== sessId);
          return next.length < 2 ? [] : next;
        });
        // Purge the closing session from the Wall pinboard too — a stale
        // tile with no backing SessionView would render blank.
        setWallItems(prev => prev.filter(i => i.sessionId !== sessId));
        closeHandlersRef.current.delete(sessId);
      };
      closeHandlersRef.current.set(sessId, h);
    }
    return h;
  }, [broadcast]);

  // Stable identity matters: SessionView memoises on prop equality, so a
  // fresh `addLog` reference on every DesktopApp render would force every
  // session subtree to re-render when one session's status flips. Same
  // reasoning as `handleSessionStatus` above.
  const addLog = useCallback((msg: string, type = "info") => {
    // Each entry gets a stable monotonically-increasing id so React can
    // reconcile rows correctly when the list is rendered reversed. Using
    // `key={index}` on a reverse-then-map list (the previous approach)
    // re-keys every row on every push and busts list reconciliation.
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    setLogs(prev => [...prev.slice(-99), { id, msg, type, time: new Date().toLocaleTimeString() }]);
  }, []);

  // A sync that deleted rows or emptied a saved key or password (done on
  // another device, or by whoever sent the server's answer) says so, and where
  // the profile as it was is kept. Renaming that file back isn't enough: the
  // next sync would do the same again, so the way back is the picker's.
  const logRemoved = useCallback((report: SyncReport) => {
    const removed = report.removed ?? 0;
    const emptied = report.emptied ?? 0;
    if (removed <= 0 && emptied <= 0) return;
    addLog(
      [
        removed > 0 && tn(removed, "Sync removed {count} item from this profile (deleted elsewhere).", "Sync removed {count} items from this profile (deleted elsewhere)."),
        emptied > 0 && tn(emptied, "Sync emptied a saved key or password in {count} item (done elsewhere).", "Sync emptied a saved key or password in {count} items (done elsewhere)."),
        report.backup && t("The profile as it was is kept as {backup}. To go back to it, lock the profile and use its ⋯ menu.", { backup: report.backup }),
      ].reduce<string>((all, s) => (s ? joinSentences(all, s) : all), ""),
      "info",
    );
  }, [addLog]);

  // Wrapped in useCallback because these are handed to memoised children
  // (SessionView, MirrorsPanel, etc.). Without stable identity every parent
  // render hands a fresh reference and defeats the child's memo gate.
  const refreshServers = useCallback(async () => {
    try { setServers((await invoke("get_servers")) as any[]); }
    catch (e) { addLog(`SYNC_SERVERS: ${e}`, "error"); }
  }, [addLog]);
  // A session allowed something held for this device's OK (on-connect
  // commands): the servers' `held` lists have changed.
  useEffect(() => {
    const onHeldChanged = () => { refreshServers(); };
    window.addEventListener("submarine-held-changed", onHeldChanged);
    return () => window.removeEventListener("submarine-held-changed", onHeldChanged);
  }, [refreshServers]);
  // An open tab's saved mirrors follow its server row: the Mirror panel saves
  // into it, and the server form or a sync can change or remove them while
  // the tab is open. A Play on the list from when the tab opened would run
  // an old mirror and write it back.
  useEffect(() => {
    setSessions(prev => {
      let changed = false;
      const next = prev.map(s => {
        const row = s.serverId ? servers.find(r => r.id === s.serverId) : undefined;
        if (!row || row.mirrors === s.mirrors) return s;
        changed = true;
        return { ...s, mirrors: row.mirrors };
      });
      return changed ? next : prev;
    });
  }, [servers]);
  // Allow what this device holds back for a server (see the review dialog in
  // the server list), then show the list as it now is. `server` is the row the
  // user read: if a sync changed it meanwhile, nothing is allowed. Says
  // whether it was.
  const allowHeld = useCallback(async (server: any, items: string[]): Promise<boolean> => {
    let allowed = true;
    try {
      await invoke("allow_held", { serverId: server.id, items, shown: heldAsShown(server) });
      addLog(tn(items.length, "Allowed {count} held change.", "Allowed {count} held changes."), "success");
    } catch (e) {
      allowed = false;
      addLog(heldChanged(e) ? t("{name} was changed again meanwhile, so nothing was allowed. Look at it again.", { name: server.name }) : `ALLOW_FAILED: ${e}`, "error");
    }
    await refreshServers();
    return allowed;
  }, [addLog, refreshServers]);
  const refreshCredentials = useCallback(async () => {
    try { setCredentials((await invoke("get_credentials")) as any[]); }
    catch (e) { addLog(`SYNC_CREDENTIALS: ${e}`, "error"); }
  }, [addLog]);
  const refreshSshKeys = useCallback(async () => {
    try { setSshKeys((await invoke("get_ssh_keys")) as any[]); }
    catch (e) { addLog(`SYNC_SSH_KEYS: ${e}`, "error"); }
  }, [addLog]);
  const refreshFolders = async () => {
    try { setFolders((await invoke("get_folders")) as any[]); }
    catch (e) { addLog(`SYNC_FOLDERS: ${e}`, "error"); }
  };
  const refreshCommands = async () => {
    try { setCommands((await invoke("get_commands")) as any[]); }
    catch (e) { addLog(`SYNC_COMMANDS: ${e}`, "error"); }
  };
  const refreshNotes = async () => {
    try { setNotes((await invoke("get_notes")) as any[]); }
    catch (e) { addLog(`SYNC_NOTES: ${e}`, "error"); }
  };
  const refreshScripts = async () => {
    try {
      setLibraryScripts(await invoke<ScriptItem[]>("get_scripts"));
      setScriptsReload((n) => n + 1);
    } catch (e) { addLog(`SYNC_SCRIPTS: ${e}`, "error"); }
  };
  const refreshAll = async () => {
    await Promise.all([
      refreshServers(),
      refreshCredentials(),
      refreshSshKeys(),
      refreshFolders(),
      refreshCommands(),
      refreshNotes(),
      refreshScripts(),
    ]);
  };

  // The session Library panel can add/edit commands and notes while this
  // grid is hidden, and this grid otherwise only loads them at unlock.
  // Reload both lists when the Library view is opened so it never shows
  // a stale copy of what the panel just added.
  useEffect(() => {
    if (activeView === "library") { refreshCommands(); refreshNotes(); refreshScripts(); }
    // refreshCommands/refreshNotes are plain functions (new each render);
    // listing them would re-fire on every render. They read no state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeView]);

  // What a shared profile waits on the user for: a new key, as a fingerprint
  // (until it's accepted a sync only pulls, see note_share_key), a grant the
  // sync couldn't open ("locked" while sharing is, "checking" until a sync has
  // tried it since, "unreadable" if that didn't open it; see note_share_grant),
  // and what sync would have deleted or replaced here (see HeldDeletions; a
  // personal profile can have that too).
  const [shareKeyChange, setShareKeyChange] = useState<string | null>(null);
  const [shareGrant, setShareGrant] = useState<"locked" | "checking" | "unreadable" | null>(null);
  // The server says this device isn't in the share any more (`removed`), or
  // that there is none (`ended`): nothing syncs until the user leaves it.
  const [shareGone, setShareGone] = useState<ShareGone | null>(null);
  const [heldDeletions, setHeldDeletions] = useState<HeldDeletion[]>([]);
  const refreshSharedState = useCallback(async () => {
    try {
      const s = await invoke<{ current: string | null; pending: string | null; grant_unread: boolean; grant_refused: boolean; identity_unlocked: boolean }>("share_key_state");
      setShareKeyChange(s.pending);
      setShareGrant(!s.grant_unread ? null : s.grant_refused ? "unreadable" : s.identity_unlocked ? "checking" : "locked");
    } catch {
      setShareKeyChange(null);
      setShareGrant(null);
    }
    try {
      setHeldDeletions(await invoke<HeldDeletion[]>("held_deletions_list"));
    } catch {
      setHeldDeletions([]);
    }
  }, []);

  // Per-entity cloud sync of the currently-open profile. Pushes every locally
  // changed record and merges back the server's view (Last-Write-Wins by HLC),
  // without the server ever decrypting anything. A guard prevents overlapping
  // runs; on success we reload all local lists so a pulled change shows at once.
  const handleCloudSync = useCallback(async () => {
    const failed = (msg: string) => {
      setShareGone(shareGoneFrom(msg));
      if (/NO_TOKEN|invalid_token|Missing auth|401/i.test(msg)) {
        addLog(t("Cloud sync: not signed in. Open the Cloud panel from the profile picker and sign in first."), "error");
      } else if (/NO_PROFILE_OPEN|DB_NOT_OPEN|NO_KEY|NO_HLC/i.test(msg)) {
        addLog(t("Cloud sync: no profile open — unlock a profile first."), "error");
      } else {
        addLog(t("Cloud sync failed: {error}", { error: msg }), "error");
      }
    };
    setCloudSyncing(true);
    try {
      const report = await invoke<SyncReport>("sync_now");
      setShareGone(null);
      await refreshAll();
      refreshSharedState();
      if (report.trouble) {
        failed(report.trouble);
      } else {
        setLastSyncLabel(t("Last synced {time}", { time: new Date().toLocaleTimeString() }));
        addLog(t("Cloud sync complete — pushed {pushed}, pulled {pulled}.", { pushed: report.pushed, pulled: report.pulled }), "success");
      }
      logRemoved(report);
      if (report.key_change) {
        addLog(t("This shared profile's key has changed. Your changes aren't uploaded until you deal with the notice in Servers."), "info");
      }
    } catch (e) {
      failed(String(e));
    } finally {
      setCloudSyncing(false);
    }
    // refreshAll closes over stable setters; addLog is memoised. Intentionally
    // excluded to keep this handler identity stable across renders.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [addLog, logRemoved]);

  // ---- Auto-sync (hybrid: after-edit debounce + window focus + interval) ----
  //
  // A quiet counterpart to handleCloudSync: it never toasts. Cloud sync is a
  // background convenience, so a transient network blip or a not-signed-in state
  // must not spew errors while the user is doing something else. Overlap is
  // guarded by a ref (React state is too laggy for timer/event callbacks that
  // fire between renders). Only the OUTCOME that matters — a pull that changed
  // local data — refreshes the UI.
  const autoSyncBusy = useRef(false);
  const isUnlockedRef = useRef(isUnlocked);
  useEffect(() => { isUnlockedRef.current = isUnlocked; }, [isUnlocked]);
  // What a shared profile still waits on from an earlier session shows on unlock.
  useEffect(() => {
    if (isUnlocked) refreshSharedState();
    else { setShareKeyChange(null); setShareGrant(null); setShareGone(null); setHeldDeletions([]); }
  }, [isUnlocked, refreshSharedState]);
  // The user compared the new key's fingerprint with the owner's: use it, and
  // sync, which uploads again. `fingerprint` is the one they saw: the backend
  // refuses if another key has come in since.
  const acceptShareKey = useCallback(async (fingerprint: string) => {
    try {
      await invoke("accept_share_key", { fingerprint });
      addLog(t("This shared profile now uses its new key."), "success");
    } catch (e) {
      addLog(t("Couldn't switch to the new key: {error}", { error: String(e) }), "error");
    }
    await handleCloudSync();
  }, [addLog, handleCloudSync]);
  // Mirror cloudSyncing into a ref so quietSync can see a manual sync in flight
  // WITHOUT depending on the state — otherwise every sync would toggle
  // cloudSyncing, change quietSync's identity, and tear down + restart the
  // interval effect, resetting the periodic timer so it might never fire.
  const cloudSyncingRef = useRef(cloudSyncing);
  useEffect(() => { cloudSyncingRef.current = cloudSyncing; }, [cloudSyncing]);

  // When the last background sync actually ran. The focus trigger reads this so
  // it can't out-pace the cadence the user configured — see the interval effect.
  const lastSyncAt = useRef(0);
  // refreshAll is redefined every render, so quietSync (which is deliberately
  // identity-stable) would otherwise capture the very first one forever and
  // repopulate the lists through stale handlers after a pull.
  const refreshAllRef = useRef(refreshAll);
  refreshAllRef.current = refreshAll;

  const quietSync = useCallback(async () => {
    if (autoSyncBusy.current || cloudSyncingRef.current) return;
    if (!isUnlockedRef.current) return;
    autoSyncBusy.current = true;
    setCloudSyncing(true);
    try {
      const report = await invoke<SyncReport>("sync_now");
      setShareGone(shareGoneFrom(report.trouble));
      if (report.pulled > 0) await refreshAllRef.current();
      refreshSharedState();
      if (!report.trouble) setLastSyncLabel(t("Last synced {time}", { time: new Date().toLocaleTimeString() }));
      logRemoved(report);
    } catch (e) {
      // Silent by design — not signed in, offline, or a viewer with nothing to
      // push. The manual Sync-now button is where errors surface loudly. Being
      // out of a share isn't one that passes: the Servers page says so.
      const gone = shareGoneFrom(e);
      if (gone) setShareGone(gone);
    } finally {
      // Stamped even on failure: a server that's down shouldn't turn every
      // window focus into a fresh retry storm.
      lastSyncAt.current = Date.now();
      autoSyncBusy.current = false;
      setCloudSyncing(false);
    }
    // All refs/setters are stable — quietSync keeps a fixed identity so the
    // interval effect isn't rebuilt on every sync.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The user's call on what is held (HeldDeletions). The sync that follows
  // sends kept rows, which brings them back for everyone (a viewer's stay on
  // this device), and deletions nothing had confirmed until now: this device
  // confirms them, so the others needn't ask.
  const resolveHeldDeletions = useCallback(async (deleteThem: boolean, shown: HeldDeletion[]) => {
    try {
      const n = await invoke<number>("resolve_held_deletions", { items: shown.map((i) => [i.uuid, i.at]), deleteThem });
      // None: something newer came for all of them, and is asked about now.
      if (n > 0) addLog(deleteThem ? tn(n, "Done here too: {count} item.", "Done here too: {count} items.") : tn(n, "Kept {count} item.", "Kept {count} items."), "success");
    } catch (e) {
      addLog(`HELD_DELETIONS: ${e}`, "error");
    }
    await refreshAllRef.current();
    await refreshSharedState();
    await handleCloudSync();
  }, [addLog, handleCloudSync, refreshSharedState]);

  // After-edit push, debounced so a burst of edits collapses into one sync a few
  // seconds after the user stops. Mutation handlers call this.
  const bumpTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const bumpSync = useCallback(() => {
    if (!appSettings.autoSync) return;
    if (bumpTimer.current) clearTimeout(bumpTimer.current);
    bumpTimer.current = setTimeout(() => { quietSync(); }, 6000);
  }, [appSettings.autoSync, quietSync]);

  // A password typed into a connect prompt with "Save password" ticked was
  // saved once its login worked: the servers changed, and the change syncs.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let gone = false;
    listen("server-password-saved", () => {
      refreshServers();
      bumpSync();
    }).then((fn) => { if (gone) fn(); else unlisten = fn; });
    return () => { gone = true; if (unlisten) unlisten(); };
  }, [refreshServers, bumpSync]);

  // Turning auto-sync off has to cancel a push that's already armed. The check
  // above only runs when the timer is SCHEDULED, so editing something and then
  // switching auto-sync off within the six-second window still fired the sync —
  // which is precisely the moment someone reaching for that switch (metered
  // connection, about to go offline) most wants it not to.
  useEffect(() => {
    if (appSettings.autoSync) return;
    if (bumpTimer.current) {
      clearTimeout(bumpTimer.current);
      bumpTimer.current = null;
    }
  }, [appSettings.autoSync]);

  // Interval (pulls collaborators' changes on shared profiles) + on-focus fresh
  // pull. Both are no-ops until a profile is unlocked and auto-sync is enabled.
  useEffect(() => {
    if (!isUnlocked || !appSettings.autoSync) return;
    const INTERVAL_MS = Math.max(1, appSettings.syncIntervalMin || 5) * 60 * 1000;
    // Pull once shortly after unlock so the app opens on fresh data (a delay so
    // the unlock's own refresh + autostart settle first).
    const initial = setTimeout(() => { quietSync(); }, 4000);
    const id = setInterval(() => { quietSync(); }, INTERVAL_MS);
    let focusTimer: ReturnType<typeof setTimeout> | null = null;
    // Coming back to the window is a good moment to be fresh, but it used to be
    // an UNCONDITIONAL sync — and on a desktop app you alt-tab back constantly,
    // so this fired far more often than the interval ever did. The cadence the
    // user picked was effectively decoration: set it to 30 minutes and you'd
    // still sync every time you switched windows. Now focus only pulls when the
    // interval is already due, so the setting means what it says.
    const onFocus = () => {
      if (document.visibilityState === "hidden") return;
      if (Date.now() - lastSyncAt.current < INTERVAL_MS) return;
      if (focusTimer) clearTimeout(focusTimer);
      focusTimer = setTimeout(() => { quietSync(); }, 1500);
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    return () => {
      clearTimeout(initial);
      clearInterval(id);
      if (focusTimer) clearTimeout(focusTimer);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    };
  }, [isUnlocked, appSettings.autoSync, appSettings.syncIntervalMin, quietSync]);

  // The servers this device connected to last (the Recent row on the Servers
  // page): a server goes first each time a tab of it reaches "connected".
  // Nothing is kept while Settings has "Keep recent servers" off.
  // Read and written through storage, so a late caller (a quick connect's
  // save) still works on the newest list.
  const [recentServers, setRecentServers] = useState<RecentServer[]>([]);
  // The ones pinned in front of them: kept with the switch off too.
  const [pinnedServers, setPinnedServers] = useState<string[]>([]);
  useEffect(() => {
    setRecentServers(activeProfile ? readRecent(activeProfile) : []);
    setPinnedServers(activeProfile ? readPinned(activeProfile) : []);
    // The looks of the Library's folders are this device's too, and read
    // straight from their store wherever they are drawn.
    setFolderLooksProfile(activeProfile);
  }, [activeProfile]);
  const showRecent = appSettings.showRecentServers !== false;
  const noteRecent = useCallback((uuid: string) => {
    if (!activeProfile || !showRecent) return;
    const known = new Set<string>(servers.map((s) => s.uuid).filter(Boolean));
    const next = withRecent(readRecent(activeProfile), uuid, Date.now(), known, new Set(readPinned(activeProfile)));
    writeRecent(activeProfile, next);
    setRecentServers(next);
  }, [activeProfile, servers, showRecent]);
  const pinServer = useCallback((uuid: string, pin: boolean) => {
    if (!activeProfile) return;
    const known = new Set<string>(servers.map((s) => s.uuid).filter(Boolean));
    const next = withPin(readPinned(activeProfile), uuid, pin, known);
    writePinned(activeProfile, next);
    setPinnedServers(next);
  }, [activeProfile, servers]);
  // Turned off: the recent servers go, with every profile's list on this
  // device. The pinned ones stay.
  useEffect(() => {
    if (showRecent) return;
    forgetAllRecent();
    setRecentServers([]);
  }, [showRecent]);
  // One server out of Recent, or all of them (null).
  const forgetRecent = useCallback((uuid: string | null) => {
    if (!activeProfile) return;
    const next = uuid ? readRecent(activeProfile).filter((e) => e.uuid !== uuid) : [];
    writeRecent(activeProfile, next);
    setRecentServers(next);
  }, [activeProfile]);
  // A quick connect's tab has no saved server until save_quick_connect_node
  // answers: its uuid, by session id, once it has one.
  const quickUuids = useRef<Record<string, string>>({});
  // The statuses as the last run below saw them: a tab counts once per
  // connect, not on every render while it stays connected.
  const statusesSeen = useRef<Record<string, string>>({});
  // Tabs handed back connected from a window of their own (util/detach): the
  // same connection, not a new one.
  const handedBack = useRef<Set<string>>(new Set());
  useEffect(() => {
    const before = statusesSeen.current;
    statusesSeen.current = sessionStatuses;
    for (const [id, status] of Object.entries(sessionStatuses)) {
      if (status !== "connected" || before[id] === "connected") continue;
      if (handedBack.current.delete(id)) continue;
      const uuid = sessions.find((s) => s.id === id)?.serverUuid ?? quickUuids.current[id];
      if (uuid) noteRecent(uuid);
    }
  }, [sessionStatuses, sessions, noteRecent]);

  // What this device keeps for a server and the sync doesn't: it goes with the server.
  const forgetServer = (s: { id: number; uuid?: string | null }) => {
    if (activeProfile) forgetServerBookmarks(activeProfile, s.id);
    if (s.uuid) {
      forgetRecent(s.uuid);
      pinServer(s.uuid, false);
      forgetRdpOptions(s.uuid);
      forgetSessionKeep(s.uuid);
      forgetServerLogChoice(s.uuid);
      forgetVncOptions(s.uuid);
      forgetStartFolderHere(s.uuid);
      forgetSerialPortHere(s.uuid);
    }
  };

  const removeServer = async (id: number) => {
    const server = (servers || []).find((s: any) => s.id === id);
    try {
      await invoke("delete_server", { id });
      forgetServer(server || { id });
      refreshServers();
      bumpSync();
      addLog(t("Server removed."), "info");
    } catch (e) { addLog(`DELETE_EXCEPTION: ${e}`, "error"); }
  };

  const removeFolder = async (id: number) => {
    // delete_folder takes its subfolders and every server in them along; note
    // which servers go, for the same per-server cleanup removeServer does.
    const tree = folderTree(folders);
    const inside = tree.subtreeOf(id);
    const gone: any[] = (servers || []).filter((s: any) => inside.has(tree.serverFolder(s) as number));
    try {
      await invoke("delete_folder", { id });
      gone.forEach(forgetServer);
      await Promise.all([refreshFolders(), refreshServers()]);
      bumpSync();
      addLog(t("Folder removed."), "info");
    } catch (e) { addLog(`DELETE_EXCEPTION: ${e}`, "error"); }
  };

  const createFolder = async (name: string, parentId: number | null = null) => {
    try {
      await invoke("add_folder", { name, parentId });
      await refreshFolders();
      bumpSync();
      addLog(t('Folder "{name}" created.', { name }), "success");
    } catch (e) {
      addLog(`FOLDER_ERROR: ${e}`, "error");
      throw e; // NodeGrid keeps the name input open for a retry
    }
  };

  // Drag and drop on the Servers page: a server into a folder, a folder into
  // another (null: the top level).
  const moveServerToFolder = async (id: number, folderId: number | null) => {
    try {
      await invoke("move_server_to_folder", { id, folderId });
      await refreshServers();
      bumpSync();
      const folder = folders.find((f: any) => f.id === folderId)?.name ?? t("folder");
      addLog(folderId === null ? t("Server moved to the top level.") : t('Server moved to "{folder}".', { folder }), "info");
    } catch (e) {
      addLog(`MOVE_ERROR: ${e}`, "error");
      throw e;
    }
  };
  const moveFolder = async (id: number, parentId: number | null) => {
    try {
      await invoke("move_folder", { id, parentId });
      await refreshFolders();
      bumpSync();
      const folder = folders.find((f: any) => f.id === parentId)?.name ?? t("folder");
      addLog(parentId === null ? t("Folder moved to the top level.") : t('Folder moved to "{folder}".', { folder }), "info");
    } catch (e) {
      addLog(`MOVE_ERROR: ${e}`, "error");
      throw e;
    }
  };

  // A folder's colour and icon, written as they are clicked (NodeGrid's
  // palette popover). No log line: the card itself shows the answer.
  const setFolderLook = async (id: number, color: string | null, icon: string | null) => {
    try {
      await invoke("set_folder_look", { id, color, icon });
      await refreshFolders();
      bumpSync();
    } catch (e) { addLog(`FOLDER_LOOK_ERROR: ${e}`, "error"); }
  };

  const renameFolder = async (id: number, name: string) => {
    try {
      await invoke("rename_folder", { id, name });
      await refreshFolders();
      bumpSync();
      addLog(t('Folder renamed to "{name}".', { name }), "info");
    } catch (e) {
      addLog(`RENAME_EXCEPTION: ${e}`, "error");
      throw e; // bubble up so NodeGrid can keep the input open if the user wants to retry
    }
  };

  // The servers set to open at startup are open: one asked for by name
  // (below) comes after them, so its tab is the one shown.
  const [startupDone, setStartupDone] = useState(false);

  // ProfileSelectPage handles the entire profile pick + password + create
  // flow on a single screen. By the time it fires `onUnlocked`, the
  // backend has both selected the profile AND decrypted the DB — we just
  // flip the UI and refresh data.
  const handleProfileUnlocked = async (name: string) => {
    setStartupDone(false);
    setActiveProfile(name);
    setIsUnlocked(true);
    addLog(t('Profile "{name}" unlocked.', { name }), "success");
    refreshAll();
    // Attribute future edits to the signed-in cloud account so shared/multi-
    // device profiles show "last edited by <email>". Best-effort; unattributed
    // when not signed in.
    invoke<{ signed_in: boolean; email: string | null }>("cloud_status")
      .then((s) => invoke("set_editor_label", { label: s.signed_in && s.email ? s.email : "" }))
      .catch(() => {});
    // Startup sweep: load servers directly (refreshAll is also doing this
    // in parallel, but its state update is async and we can't read `servers`
    // back here without a stale-closure race), pick the ones set to open at
    // startup ("At startup" in the server form), and stage them all into the
    // sessions tab strip in one setSessions call, in the list's order. Each
    // new view then kicks off its own connect on mount, or waits for Connect
    // when it opens only. The user lands on the first one that connects,
    // else on the first one opened.
    try {
      const list = await invoke<any[]>("get_servers");
      // Autostart someone else switched on in a shared profile waits for
      // this device's OK (Servers → Review) instead of connecting by itself.
      const isHeld = (s: any) => (s.held || []).includes("autostart");
      // And a server someone else moved waits for it before its tab opens:
      // Connect in that tab wouldn't ask about the new address, as opening
      // the server by hand does.
      const isMoved = (s: any) => movedOnTheWay(s, list).length > 0;
      // Open and connect: only SSH servers start by themselves (an RDP server
      // would open an app).
      const connects = (s: any) => !!s.autostart && !isHeld(s) && (s.protocol ?? "ssh") === "ssh";
      // Open the tab, not connected: any kind of server.
      const opensOnly = (s: any) => !connects(s) && !!s.auto_open && !isMoved(s);
      const waiting = list.filter((s) => (s.autostart && isHeld(s)) || (s.auto_open && !connects(s) && isMoved(s)));
      if (waiting.length > 0) {
        addLog(t("Autostart: {names} waiting for your OK (Servers → Review).", { names: waiting.map((s) => s.name).join(", ") }), "info");
      }
      const toOpen = list.filter((s) => connects(s) || opensOnly(s));
      if (toOpen.length === 0) return;
      const newSessions: Session[] = toOpen.map((s) => (opensOnly(s) ? { ...sessionOf(s), openOnly: true } : sessionOf(s)));
      setSessions((prev: Session[]) => {
        const seen = new Set(prev.map((p) => p.id));
        const fresh = newSessions.filter((n) => !seen.has(n.id));
        return [...prev, ...fresh];
      });
      setActiveView((newSessions.find((s) => !s.openOnly) ?? newSessions[0]).id);
      const started = newSessions.filter((s) => !s.openOnly).length;
      const opened = newSessions.length - started;
      if (started > 0) addLog(tn(started, "Autostart: opened {count} node.", "Autostart: opened {count} nodes."), "info");
      if (opened > 0) addLog(tn(opened, "Opened {count} tab without connecting.", "Opened {count} tabs without connecting."), "info");
    } catch (e) {
      addLog(`AUTOSTART_LOAD_FAILED: ${e}`, "error");
    } finally {
      setStartupDone(true);
    }
  };

  const confirm = useConfirm();
  const textPrompt = useTextPrompt();

  // Edits of server files that never got there (live_edit.rs): the backend
  // keeps the edited files, and here the user hears where. Mostly it finds them
  // as their tab closes, when the tab's own view is gone, or as the app does:
  // then this hears of it at the next start. Whatever comes back is shown, also
  // after this went, for the backend gives it only once.
  useEffect(() => {
    if (IS_MOBILE) return;
    const tell = async () => {
      const { kept, failed } = await invoke<{ kept: string[]; failed: string[] }>("take_unsent_edits");
      const said: string[] = [];
      const say = (text: string, list: string[], type: string) => {
        if (list.length === 0) return;
        said.push(`${text}\n\n${list.join("\n")}`);
        addLog(`${text} ${list.join(", ")}`, type);
      };
      say(t("Some edits never reached the server. Submarine kept the edited files here:"), kept, "warn");
      say(t("Some edits never reached the server, and Submarine couldn't move the edited files to a safe place. Copy them soon, as the temporary folder they are in gets cleared:"), failed, "error");
      if (said.length === 0) return;
      const open = await confirm({
        title: t("Changes not uploaded"),
        message: said.join("\n\n"),
        ...(kept.length > 0 ? { okLabel: t("Open the folder"), cancelLabel: t("Close") } : { justTell: true }),
      });
      if (open && kept.length > 0) await invoke("open_unsent_edits");
    };
    const telling = () => { tell().catch((e) => addLog(`UNSENT_EDITS: ${e}`, "error")); };
    let unlisten: (() => void) | undefined;
    let gone = false;
    // Asked for once it listens, so that none falls in between.
    listen("unsent-edits", telling).then((fn) => { if (gone) fn(); else { unlisten = fn; telling(); } });
    return () => { gone = true; unlisten?.(); };
  }, [addLog, confirm]);

  // A save of such a file that didn't reach the server, or a file that isn't
  // watched any more. The user is in another program just then, so it stays up
  // until it is read, in the window its tab is in.
  useEffect(() => {
    const sub = listen<{ sessionId: string; message: string }>("live-edit-trouble", (e) => {
      const { sessionId, message } = e.payload;
      addLog(message, "error");
      const away = detachedTabOf(sessionId);
      if (away) {
        void emitTo(away.label, TAB_NOT_UPLOADED, { label: away.label, message }).catch(() => {});
        return;
      }
      askForAttention();
      void confirm({ title: t("Changes not uploaded"), message, justTell: true });
    });
    return () => { void sub.then((fn) => fn()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [addLog, confirm]);

  const unlockSharingWith = useSharingUnlock();
  // The unlocked app's chunk (workspace.ts): fetched once the picker is up
  // and the page is idle, so it is in by the time a password is typed. The
  // slide-overs that stay mounted render once it is in (`workspaceIn`, also
  // when it came in another way, after a load here failed).
  const [workspaceReady, setWorkspaceReady] = useState(() => workspaceNow() !== null);
  useEffect(() => {
    let alive = true;
    const go = () => { loadWorkspace().then(() => { if (alive) setWorkspaceReady(true); }, () => {}); };
    // Safari's WebView (iOS) has no requestIdleCallback.
    const idle = typeof window.requestIdleCallback === "function";
    const id = idle ? window.requestIdleCallback(go, { timeout: 1500 }) : window.setTimeout(go, 300);
    return () => {
      alive = false;
      if (idle) window.cancelIdleCallback(id); else window.clearTimeout(id);
    };
  }, []);
  const workspaceIn = workspaceReady || workspaceNow() !== null;

  // A shared profile's grant changed while sharing was locked, so the sync
  // can't tell whether its key did: unlock sharing, and sync, which opens the
  // grant. A key that did change then waits for the user's OK as usual. The
  // same passphrase as ever, so no rule for it here but that it's there.
  const unlockSharing = async () => {
    try {
      const got = await unlockSharingWith({
        title: t("Unlock sharing"),
        message: t("This shared profile's key may have changed. Enter your sharing passphrase to check. Until then this device can't read what's new, and your changes aren't uploaded. The passphrase never leaves this device."),
        placeholder: t("Sharing passphrase"),
        okLabel: t("Unlock"),
        validate: (v) => (v.length < 1 ? t("Enter your sharing passphrase") : null),
      });
      if (!got) return;
      addLog(got === "reset" ? t("Sharing key reset. Profiles shared with you need new invitations from their owners.") : t("Sharing unlocked."), "success");
    } catch (e) {
      addLog(t("Couldn't unlock sharing: {error}", { error: String(e).replace(/^\[[A-Z_]+\]\s*/, "") }), "error");
      return;
    }
    await handleCloudSync();
    // Also when that sync failed: sharing is unlocked either way.
    await refreshSharedState();
  };

  // Window-close guard. Keep `sessions` mirrored into a ref so the close
  // handler (which is registered ONCE inside useEffect, capturing snapshot
  // state) always sees the latest array — without this we'd race against
  // the user opening/closing tabs and either over- or under-confirm.
  const sessionsRef = useRef(sessions);
  useEffect(() => { sessionsRef.current = sessions; }, [sessions]);

  // Intercept BOTH the in-app X button (which calls appWindow.close()) AND
  // OS-level closes (Alt+F4, taskbar context-menu close, system shutdown).
  // Both paths fire `onCloseRequested`. Showing a confirm when at least one
  // SSH session is connected prevents the most painful misclick: closing
  // the window mid-deploy / mid-edit and losing the terminal scrollback +
  // any in-flight SFTP transfers in one go. `appWindow.destroy()` bypasses
  // the close-requested hook so confirming actually exits — calling
  // `close()` again here would loop us straight back into the same prompt.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    appWindow.onCloseRequested(async (event) => {
      // The tabs in windows of their own close with this one too.
      const n = sessionsRef.current.length + Object.keys(detachedRef.current).length;
      if (n === 0) return; // nothing to lose — let the close proceed
      event.preventDefault();
      // The question below would come up behind the lock screen.
      if (appLocked()) { closeAskedWhileLocked(n); return; }
      const ok = await confirm({
        title: t("Close Submarine?"),
        message: tn(n, "{count} session is still connected. Closing now disconnects it and aborts any in-flight transfers.", "{count} sessions are still connected. Closing now disconnects them all and aborts any in-flight transfers."),
        okLabel: t("Close anyway"),
        cancelLabel: t("Stay"),
        destructive: true,
      });
      if (ok) {
        await appWindow.destroy();
      }
    }).then((fn) => { unlisten = fn; });
    return () => { if (unlisten) unlisten(); };
  }, [confirm]);
  // Commands typed since the last save are only in memory. The backend saves
  // them on exit; a phone's app has no exit to speak of, swiped away in the
  // background it just ends, so they are saved as it goes there. The
  // assistant's data too.
  useEffect(() => {
    if (!IS_MOBILE) return;
    const off = listen<boolean>("app-shown", (e) => {
      if (!e.payload) {
        invoke("persist_vault").catch(() => {});
        ai.persist().catch(() => {});
      }
    });
    return () => { off.then((f) => f()); };
  }, []);

  // A Library panel saves what is being typed as it closes, and at a Lock that
  // comes after the profile has closed, too late. So the open panels are asked
  // first: each adds the promise of its save to the list (false: it couldn't).
  const saveDrafts = async () => {
    const saves: Promise<boolean>[] = [];
    window.dispatchEvent(new CustomEvent("submarine-save-drafts", { detail: saves }));
    return (await Promise.all(saves)).every(Boolean);
  };

  // Lock the current profile and return to the picker. Confirms first when
  // there are open SSH sessions because they will be torn down — accidental
  // double-clicks on the lock icon shouldn't kill the user's terminal work.
  const handleLogout = async () => {
    // The tabs in windows of their own are open sessions too.
    const open = sessions.length + Object.keys(detachedRef.current).length;
    if (open > 0) {
      const ok = await confirm({
        title: t("Switch profile?"),
        message: tn(open, "You have {count} open session. Switching will disconnect it and take you back to the profile picker.", "You have {count} open sessions. Switching will disconnect them all and take you back to the profile picker."),
        okLabel: t("Switch"),
        cancelLabel: t("Stay"),
        destructive: true,
      });
      if (!ok) return;
    }
    if (!(await saveDrafts())) {
      const lockAnyway = await confirm({
        title: t("Lock without saving?"),
        message: t("What you were typing in the Library couldn't be saved.\n\nIf you lock now, it is lost."),
        okLabel: t("Lock anyway"),
        cancelLabel: t("Stay"),
        destructive: true,
        safeDefault: true,
      });
      if (!lockAnyway) return;
    }
    // The last save, before anything is torn down. If it fails (a stick
    // pulled, a full disk), what changed since the last good save is only in
    // memory, and locking throws that away: the user's call.
    try { await invoke("persist_vault"); }
    catch (e) {
      const lockAnyway = await confirm({
        title: t("Lock without saving?"),
        message: t("This profile couldn't be saved: {error}\n\nIf you lock it now, everything changed since the last good save is lost.", { error: String(e) }),
        okLabel: t("Lock anyway"),
        cancelLabel: t("Stay"),
        destructive: true,
        safeDefault: true,
      });
      if (!lockAnyway) return;
    }
    // The assistant's data is a file of its own, saved here the same way: the
    // save the backend makes as the profile closes can't ask anything.
    try { await ai.persist(); }
    catch (e) {
      const lockAnyway = await confirm({
        title: t("Lock without saving?"),
        message: t("The AI assistant's chats and settings couldn't be saved: {error}\n\nIf you lock now, what changed in them since the last good save is lost.", { error: errText(e) }),
        okLabel: t("Lock anyway"),
        cancelLabel: t("Stay"),
        destructive: true,
        safeDefault: true,
      });
      if (!lockAnyway) return;
    }
    // Best-effort: tell the backend to clean up each session. We don't
    // bail if one fails — `close_profile` will drop the DB anyway, and
    // the OS will eventually reap the sockets. All at once and with a
    // limit: one tab stuck on a server that stopped answering must not
    // keep the profile open, with its key in memory, while the screen
    // still waits for the lock.
    // The windows tabs moved into close first, without going back here: a
    // tab moving meanwhile stays here, or closes with its window
    // (lockCount).
    lockCount.current += 1;
    await invoke("detach_close").catch(() => {});
    const away = Object.values(detachedRef.current).map((d) => d.session);
    const disconnects = [...sessions, ...away].map((s) =>
      invoke("disconnect_session", { sessionId: s.id })
        .catch((e) => console.error("disconnect on logout failed:", e)));
    await Promise.race([
      Promise.all(disconnects),
      new Promise((done) => setTimeout(done, LOGOUT_DISCONNECT_LIMIT_MS)),
    ]);
    try { await invoke("close_profile"); }
    catch (e) { addLog(`LOGOUT_EXCEPTION: ${e}`, "error"); }

    // A request to show a session's AI tab, the sessions' AI feeds and the
    // links checked in replies mean nothing in the next profile, whose
    // servers are numbered from 1 too. They go here, once the runs have
    // stopped, and in the same step as the AI views below: until then a reply
    // still streaming checks its links again.
    clearAiFocus();
    clearFeeds();
    workspaceNow()?.clearUrlCache();
    // Reset all client state so the picker starts fresh — no stale
    // servers/credentials/sessions leaking across profile contexts.
    setIsUnlocked(false);
    setActiveProfile(null);
    setSessions([]);
    updateDetached(() => ({}));
    lostWindows.current.clear();
    setDropHint(null);
    setTabNames({});
    setOscTitles({});
    forgetScriptRuns();
    forgetAllMirrorRuns();
    setActiveView("nodes");
    setServers([]); setCredentials([]); setSshKeys([]); setFolders([]); setCommands([]); setNotes([]); setLibraryScripts([]);
    // The next profile numbers its servers from 1 too, so anything kept by
    // session id would land on its sessions: an armed broadcast most of all.
    broadcast.disable();
    broadcast.selectNone();
    setWallItems([]);
    setMergedSessionIds([]);
    setSessionStatuses({});
    setSessionTerminals({});
    setSessionActiveTerm({});
    setPromptSessions(new Set());
    setLastSyncLabel(null);
    setActiveFolderId(null);
    // And no revealed secret stays behind in a form.
    setNewNode(defaultNode);
    setEditCredData(EMPTY_CRED);
    setEditKeyData(EMPTY_KEY);
    // Nor this profile's lines in the Activity log: they name its servers.
    setLogs([]);
    addLog(t("Profile locked."), "info");
  };

  /** `stay`: the tab opens (and connects) behind the view that asked, as a
   *  chat with several servers asks for its servers. `connect`: a tab that is
   *  there but lost its connection connects again. */
  const openServer = async (server: any, stay = false, connect = false) => {
    const sessionId = `session-${server.id}`;
    // Its tab is in a window of its own: that window comes to the front (a
    // second tab here would have the same session).
    const away = detachedTabOf(sessionId);
    if (away) {
      if (await invoke<boolean>("detach_focus", { label: away.label }).catch(() => false)) return false;
      // The window is gone without a word: the tab opens here anew.
      updateDetached((prev) => { const { [away.label]: _, ...rest } = prev; return rest; });
      await invoke("disconnect_session", { sessionId }).catch(() => {});
    }
    const existing = sessions.find(s => s.id === sessionId);
    const status = sessionStatuses[sessionId] ?? "connecting";
    // Someone moved this server, or the jump host it goes through, and this
    // device hasn't allowed it: it still connects, but not unasked (check_way_to
    // in the backend refuses it), in a tab that is there already too. Cancel
    // has the focus, as for held commands.
    let allowedNow = false;
    for (const moved of existing && (status === "connected" || status === "connecting") ? [] : movedOnTheWay(server, serversRef.current)) {
      const item: string = moved.held.find(isMove);
      const ok = await confirm({
        title: t("Connect to the new address?"),
        message: t("{name} now connects to {to}. It connected to {from}, and this device hasn't allowed the change.", { name: moved.name, to: moved.moved_to || t("a new address"), from: item.slice("moved:".length) }),
        okLabel: t("Allow and connect"),
        cancelLabel: t("Not now"),
        safeDefault: true,
      });
      if (!ok || !(await allowHeld(moved, [item]))) {
        if (existing && !stay) setActiveView(sessionId);
        return false;
      }
      allowedNow = true;
    }
    if (!existing) {
      setSessions((prev: Session[]) => prev.some((s) => s.id === sessionId) ? prev : [...prev, sessionOf(server)]);
    } else if (allowedNow || (existing.openOnly && status === "idle") || (connect && (status === "failed" || status === "disconnected"))) {
      // Its tab opened at startup and waits: opening the server connects it,
      // as Connect in the tab does (hooks/useWaitToConnect). Or it lost its
      // connection, and was asked for to be connected.
      window.dispatchEvent(new CustomEvent(`session-reconnect-${sessionId}`));
    }

    if (!stay) setActiveView(sessionId);
    return true;
  };

  // The AI page's ways out: "All chats" shows it, and "Open the server" opens
  // a server chat's session, then its AI tab on that chat.
  const openServerRef = useRef(openServer);
  openServerRef.current = openServer;
  const serversRef = useRef(servers);
  serversRef.current = servers;
  useEffect(() => {
    const showAi = () => setActiveView("ai");
    const openForAi = (e: Event) => {
      const { serverUuid, chatId } = (e as CustomEvent<AiOpenServerDetail>).detail ?? {};
      const server = serversRef.current.find((s) => s.uuid === serverUuid);
      if (!server) return;
      void openServerRef.current(server).then((opened) => {
        // Only an SSH session has an AI tab to show.
        const ssh = !["rdp", "telnet", "vnc", "serial"].includes(server.protocol);
        if (opened && ssh) requestAiFocus(`session-${server.id}`, chatId ?? null);
      });
    };
    // A chat with several servers connects one, behind the chat, or shows its tab.
    const connectForAi = (e: Event) => {
      const { serverUuid, show } = (e as CustomEvent<AiConnectDetail>).detail ?? {};
      const server = serversRef.current.find((s) => s.uuid === serverUuid);
      if (server) void openServerRef.current(server, !show);
    };
    window.addEventListener(AI_OPEN_EVENT, showAi);
    window.addEventListener(AI_OPEN_SERVER_EVENT, openForAi);
    window.addEventListener(AI_CONNECT_EVENT, connectForAi);
    return () => {
      window.removeEventListener(AI_OPEN_EVENT, showAi);
      window.removeEventListener(AI_OPEN_SERVER_EVENT, openForAi);
      window.removeEventListener(AI_CONNECT_EVENT, connectForAi);
    };
  }, []);

  // Servers asked for by name, with `submarine --connect "my server"`: this
  // copy was started so, or another was and told this one (open_request.rs).
  // They wait there until a profile is open and the lock screen is gone.
  const openAsked = async () => {
    try {
      const names = await invoke<string[]>("take_open_requests");
      if (names.length === 0) return;
      const list = await invoke<any[]>("get_servers");
      // openServer looks here for who moved the servers on the way.
      setServers(list);
      serversRef.current = list;
      for (const name of names) {
        const found = serversCalled(list, name);
        if (found.length === 1) {
          await openServerRef.current(found[0], false, true);
        } else if (await confirm({
          title: found.length === 0 ? t('No server called "{name}"', { name }) : t('More than one server called "{name}"', { name }),
          message: found.length === 0
            ? t("This profile has no server with this name or address.")
            : t("Open the one you want from the list, or give each a name of its own."),
          okLabel: t("Show servers"),
          cancelLabel: t("Close"),
        })) {
          setActiveView("nodes");
        }
      }
    } catch (e) {
      addLog(`OPEN_REQUEST: ${e}`, "error");
    }
  };
  const openAskedRef = useRef(openAsked);
  openAskedRef.current = openAsked;
  const locked = useAppLocked();
  useEffect(() => {
    if (IS_MOBILE || !isUnlocked || !startupDone || locked) return;
    let over = false;
    const look = () => { if (!over) void openAskedRef.current(); };
    const listening = listen("open-request", look);
    // Only then the first look: a name that comes in between isn't missed.
    listening.then(look, look);
    return () => {
      over = true;
      listening.then((stop) => stop()).catch(() => {});
    };
  }, [isUnlocked, startupDone, locked]);

  // The connected SSH or FTP session of each saved server: a server's chat on the AI
  // page acts through it, as in the session's AI tab.
  const aiSessions = useMemo(() => {
    const m: Record<string, string> = {};
    for (const s of sessions) {
      if (s.serverUuid && ((s.protocol ?? "ssh") === "ssh" || isFtp(s.protocol)) && sessionStatuses[s.id] === "connected") m[s.serverUuid] = s.id;
    }
    return m;
  }, [sessions, sessionStatuses]);
  const aiServerNames = useMemo(() => Object.fromEntries(servers.filter((s) => s.uuid).map((s) => [s.uuid, s.name])), [servers]);
  // The servers a chat with several can have (SSH and FTP), and each one's tab.
  useEffect(() => {
    setAiServers(
      servers
        .filter((s) => s.uuid && (serverProtocol(s.protocol) === "ssh" || isFtp(s.protocol)))
        .map((s) => {
          const tab = serverTabs[s.id];
          const sid = aiSessions[s.uuid] ?? null;
          const state: AiServerState = sid ? "connected" : tab === "waiting" ? "waiting" : tab === "connecting" ? "connecting" : "closed";
          const host = s.host ? `${s.username ? `${s.username}@` : ""}${s.host}` : "";
          return { uuid: s.uuid, name: s.name || host || "Server", detail: host, ftp: isFtp(s.protocol), state, sessionId: sid };
        }),
    );
  }, [servers, serverTabs, aiSessions]);
  // Gone with the profile: the next one's sessions have the same ids.
  useEffect(() => () => setAiServers([]), []);

  // The agent gateway, for the rail: how much waits on the Agents page, and
  // whether it is on at all (the page reports both).
  const [agentsState, setAgentsState] = useState({ waiting: 0, enabled: false });
  const onAgentsState = useCallback((waiting: number, enabled: boolean) => {
    setAgentsState((a) => (a.waiting === waiting && a.enabled === enabled ? a : { waiting, enabled }));
  }, []);
  const openServerForAgent = useCallback((uuid: string) => {
    const server = serversRef.current.find((s) => s.uuid === uuid);
    if (server) void openServerRef.current(server);
  }, []);

  // This computer's shells (#442, util/localShells), for the Servers page's
  // "This PC" row: asked again each time the page shows (a WSL distribution
  // may have been added since).
  const [localShells, setLocalShells] = useState<LocalShell[]>([]);
  useEffect(() => {
    if (activeView !== "nodes" || appSettings.showThisPc === false) return;
    let gone = false;
    listLocalShells(true).then((list) => { if (!gone) setLocalShells(list); });
    return () => { gone = true; };
  }, [activeView, appSettings.showThisPc]);
  // A shell on this computer: a tab of its own each time, nothing saved.
  const localSeq = useRef(0);
  const openLocal = useCallback((shell: LocalShell) => {
    const sessionId = `session-local-${Date.now()}-${++localSeq.current}`;
    setSessions((prev: Session[]) => [...prev, {
      id: sessionId,
      serverId: 0,
      serverName: localShellLabel(shell, t),
      local: { id: shell.id, name: shell.name, kind: shell.kind },
    }]);
    setActiveView(sessionId);
  }, [t]);

  // Spawn a session from inline Quick Connect auth AND leave behind a reusable
  // node in the root directory so the target can be reconnected later without
  // re-typing credentials. The connection itself still rides `quickAuth`
  // (serverId = 0 sentinel = "look at quickAuth, not the DB") so it works
  // exactly as before even if the save fails; the persisted node is a
  // best-effort side effect the backend dedups by (host, port, username).
  const savedWithoutLogin = (name: string) => t("Saved node → {name}, without its password or key: this profile is shared.", { name });
  const openQuickConnect = (auth: QuickAuth) => {
    // An FTP server is saved first and then opened like any saved one: its tab
    // connects by the saved server (ftp_connect), with the certificate check
    // and the password prompt that come with it.
    if (isFtp(auth.protocol)) {
      setIsQuickConnectOpen(false);
      const shown = auth.username ? `${auth.username}@${auth.host}:${auth.port}` : `${auth.host}:${auth.port}`;
      addLog(t("Quick connect → {name}", { name: shown }), "info");
      invoke<QuickSaved>("save_quick_connect_node", { auth })
        .then(async ({ id, without_login }) => {
          const list = await invoke<any[]>("get_servers");
          refreshServers();
          bumpSync();
          if (without_login) addLog(savedWithoutLogin(shown), "info");
          const server = list.find((s) => s.id === id);
          if (server) await openServer(server);
        })
        .catch((e) => addLog(`QUICK_NODE_SAVE_FAILED: ${e}`, "error"));
      return;
    }
    const sessionId = `session-quick-${Date.now()}`;
    // No `user@` when the username is left blank (asked at connect, #54).
    const displayName = auth.username
      ? `${auth.username}@${auth.host}:${auth.port}`
      : `${auth.host}:${auth.port}`;
    setSessions((prev: Session[]) => [...prev, {
      id: sessionId,
      serverId: 0,
      serverName: displayName,
      quickAuth: auth,
    }]);
    setActiveView(sessionId);
    setIsQuickConnectOpen(false);
    addLog(t("Quick connect → {name}", { name: displayName }), "info");
    // Persist a root-level profile for reuse. Best-effort: a failure here must
    // never block the live connection the user just asked for.
    invoke<QuickSaved>("save_quick_connect_node", { auth })
      .then(({ id, without_login }) => {
        refreshServers(); bumpSync();
        addLog(without_login ? savedWithoutLogin(displayName) : t("Saved node → {name}", { name: displayName }), "success");
        // The saved server goes into Recent like any other: now if the tab
        // has connected already, else when it does. A failed list is logged
        // by refreshServers above; Recent only misses this connect then.
        invoke<any[]>("get_servers").then((list) => {
          const uuid = list.find((s) => s.id === id)?.uuid;
          if (!uuid) return;
          quickUuids.current[sessionId] = uuid;
          if (statusesSeen.current[sessionId] === "connected") noteRecent(uuid);
        }, () => {});
      })
      .catch((e) => addLog(`QUICK_NODE_SAVE_FAILED: ${e}`, "error"));
  };

  const handleEditNode = async (row: any) => {
    // The form fills from the table, not from the list on screen: the Ports,
    // Mirror and Library panels write the row themselves, and Save writes all
    // of it back.
    const server = (await invoke<any[]>("get_servers").catch(() => null))?.find((s) => s.id === row.id) ?? row;
    // Servers come back from get_servers with `has_password` (boolean) but
    // no plaintext. Reveal the secret only when the user opens the edit
    // sheet — that way the password never sits in renderer memory during
    // the normal grid/sidebar lifetime.
    let revealedPassword = "";
    if (server.has_password) {
      try {
        const v = await invoke<string | null>("reveal_server_password", { id: server.id });
        revealedPassword = v || "";
      } catch (e) {
        addLog(`REVEAL_PASSWORD_FAILED: ${e}`, "error");
      }
    }
    setNewNode({
      id: server.id,
      protocol: serverProtocol(server.protocol),
      rdpOptions: readRdpOptions(server.uuid),
      sessionKeep: readSessionKeep(server.uuid),
      logChoice: readServerLogChoice(server.uuid),
      vncOptions: readVncOptions(server.uuid),
      serial: serialOf(server.serial),
      networkCard: await readServerNetworkCard(server.id).catch(() => null),
      name: server.name || "",
      host: server.host || "",
      port: server.port || 22,
      username: server.username || "",
      password: revealedPassword,
      authType: server.auth_type || (server.credential_id ? "vault" : "custom_pass"),
      credentialId: server.credential_id?.toString() || "",
      folderId: server.folder_id?.toString() || "",
      keyId: server.key_id?.toString() || "",
      proxyType: server.proxy_type || "none",
      proxyHost: server.proxy_host || "",
      proxyPort: server.proxy_port || 1080,
      tunnels: parseObjectList(server.tunnels).map(normalizeTunnel),
      autostart: !!server.autostart,
      autoOpen: !!server.auto_open,
      mirrors: parseObjectList(server.mirrors).map(normalizeMirror),
      startDir: server.start_dir || "",
      startDirHere: readStartFolderHere(server.uuid),
      serialPortHere: readSerialPortHere(server.uuid),
      rdpGateway: server.rdp_gateway || "",
      rdpGatewayLogin: server.rdp_gateway_credential_id != null ? String(server.rdp_gateway_credential_id) : "",
      color: server.color ?? null,
      icon: server.icon ?? null,
      notes: server.notes || "",
      runOnConnect: server.run_on_connect || "",
      runOnConnectEvery: !!server.run_on_connect_every,
      jumpHostId: server.jump_host_id?.toString() || "",
      // Attribution (read-only display): who last edited + the HLC stamp.
      editedBy: server.edited_by ?? null,
      updatedAt: server.updated_at ?? null,
      // Starts clean — only flips true if the user types into the password
      // field. Save handler reads this to decide between `preserve_password`
      // and a real overwrite.
      password_dirty: false,
      // The row the form was filled from, for Save to see a change made since.
      loaded: server,
    });
    setIsPanelOpen(true);
  };

  // The Library and Logins forms. A close with changes in a form (a click
  // beside it, or its X) asks first, as the server form does
  // (ui/slideOverForm). A close clears the error line, which the forms share.
  const closeCommandPanel = () => { setIsCommandPanelOpen(false); setFormError(""); };
  const saveCommand = async () => {
    if (!editCommandData.title || !editCommandData.content) {
      setFormError(t("Title and Content are required."));
      addLog(t("Title and Content are required."), "error");
      return;
    }
    const scope = editCommandData.scope;
    if (scope && !scope.servers.length && !scope.folders.length) {
      setFormError(t("Tick at least one server or folder, or choose All servers."));
      return;
    }
    // In the user's language, before the backend refuses them in English.
    const tagsWrong = tagsProblem(editCommandData.tags);
    if (tagsWrong) {
      setFormError(tagsWrong);
      return;
    }
    try {
      // Tauri's #[tauri::command] macro exposes Rust snake_case params as
      // camelCase arg keys, so the key here is `isSecret`, not `is_secret`
      // (same as the existing `deleteThem` in resolve_held_deletions). The
      // value stays the snake_case `is_secret` field, which is what
      // get_commands returns. Do not "fix" the key back to snake_case —
      // that breaks the save with "missing required key isSecret".
      if (editCommandData.id) {
        // Title/content only: the secret flag and tags go through their
        // own call, and only when they changed here — so this form can't
        // undo a flag or tags set in the session panel since it opened.
        // The secret/tags call runs FIRST: it validates the tags and
        // refuses a bad one, so a bad tag stops the save before the
        // title/content are written.
        const orig = commands.find((c) => c.id === editCommandData.id);
        const secretChanged = !orig || !!orig.is_secret !== editCommandData.is_secret || (orig.tags || "") !== editCommandData.tags;
        if (secretChanged) {
          await invoke("set_command_secret_tags", { id: editCommandData.id, isSecret: editCommandData.is_secret, tags: editCommandData.tags || null });
        }
        await invoke("edit_command", { id: editCommandData.id, title: editCommandData.title, content: editCommandData.content });
        await invoke("set_command_scope", { id: editCommandData.id, scope: scopeToJson(scope) });
      } else {
        await invoke("add_command", { title: editCommandData.title, content: editCommandData.content, scope: scopeToJson(scope), isSecret: editCommandData.is_secret, tags: editCommandData.tags || null });
      }
      closeCommandPanel();
      refreshCommands();
      bumpSync();
      addLog(t("Command saved."), "success");
    } catch (e) {
      setFormError(t("Failed to save command: {error}", { error: String(e) }));
      addLog(`COMMAND_SAVE_ERROR: ${e}`, "error");
    }
  };
  const commandForm = useUnsavedGuard({
    open: isCommandPanelOpen,
    value: editCommandData,
    close: closeCommandPanel,
    save: saveCommand,
    question: (opened) => unsavedQuestion("command", !opened.id, opened.title),
  });

  const closeNotePanel = () => { setIsNotePanelOpen(false); setFormError(""); };
  const saveNote = async () => {
    if (!editNoteData.title.trim() && !editNoteData.body.trim()) {
      setFormError(t("Add a title or some content first."));
      return;
    }
    try {
      const action = editNoteData.id
        ? invoke("edit_note", { id: editNoteData.id, title: editNoteData.title, body: editNoteData.body })
        : invoke("add_note", { title: editNoteData.title, body: editNoteData.body });
      await action;
      closeNotePanel();
      refreshNotes();
      bumpSync();
      addLog(t("Note saved."), "success");
    } catch (e) {
      setFormError(t("Failed to save note: {error}", { error: String(e) }));
      addLog(`NOTE_SAVE_ERROR: ${e}`, "error");
    }
  };
  const noteForm = useUnsavedGuard({
    open: isNotePanelOpen,
    value: editNoteData,
    close: closeNotePanel,
    save: saveNote,
    question: (opened) => unsavedQuestion("note", !opened.id, opened.title),
  });

  const closeCredPanel = () => { setIsCredPanelOpen(false); setFormError(""); };
  const saveCred = async () => {
    if (!editCredData.name) {
      setFormError(t("Name is required."));
      addLog(t("Name is required."), "error");
      return;
    }
    if (editCredData.auth_type === "key" && !editCredData.key_id) {
      setFormError(t("Please select a linked SSH Private Key."));
      addLog(t("Please select a linked SSH Private Key."), "error");
      return;
    }
    try {
      // What the box holds, and whether to send it at all. An edit sends null
      // only when the form never got to read the saved password (the reveal
      // below failed) and nothing was typed in its place: null keeps the saved
      // one, so renaming a login can't wipe its password. An empty one clears
      // it, which is "ask when connecting" again — as a key login always does,
      // since it has no password of its own.
      const isKey = editCredData.auth_type === "key";
      const typed = isKey ? "" : (editCredData.password || "");
      const keepSaved = !isKey && !typed && !!editCredData.password_unread;
      const payload = {
        name: editCredData.name,
        authType: editCredData.auth_type || "password",
        // Blank = asked when connecting (issue #54).
        username: editCredData.username?.trim() ?? "",
        password: keepSaved ? null : (editCredData.id ? typed : (typed || null)),
        keyId: editCredData.auth_type === "key" ? (editCredData.key_id ? parseInt(editCredData.key_id.toString()) : null) : null
      };
      const action = editCredData.id
        ? invoke("edit_credential", { id: editCredData.id, ...payload })
        : invoke("add_credential", payload);
      await action;
      closeCredPanel();
      refreshCredentials();
      bumpSync();
      addLog(t("Credential saved."), "success");
    } catch (e) {
      setFormError(t("Failed to save credential: {error}", { error: String(e) }));
      addLog(`CRED_SAVE_ERROR: ${e}`, "error");
    }
  };
  // The revealed password is part of what the form opened with: only while
  // it is open, as in the form itself.
  const credForm = useUnsavedGuard({
    open: isCredPanelOpen,
    value: editCredData,
    close: closeCredPanel,
    save: saveCred,
    question: (opened) => unsavedQuestion("login", !opened.id, opened.name),
  });

  const closeKeyPanel = () => { setIsKeyPanelOpen(false); setFormError(""); };
  const saveKey = async () => {
    if (!editKeyData.name || !editKeyData.private_key) {
      setFormError(t("Name and Private Key are required."));
      addLog(t("Name and Private Key are required."), "error");
      return;
    }
    try {
      const payload = {
        name: editKeyData.name,
        publicKey: editKeyData.public_key,
        privateKey: editKeyData.private_key,
        passphrase: editKeyData.passphrase || null
      };
      const action = editKeyData.id
        ? invoke("edit_ssh_key", { id: editKeyData.id, ...payload })
        : invoke("add_ssh_key", payload);
      await action;
      closeKeyPanel();
      refreshSshKeys();
      bumpSync();
      addLog(t("SSH Key saved."), "success");
    } catch (e) {
      setFormError(t("Failed to save SSH Key: {error}", { error: String(e) }));
      addLog(`KEY_SAVE_ERROR: ${e}`, "error");
    }
  };
  // The same for the private key and passphrase.
  const keyForm = useUnsavedGuard({
    open: isKeyPanelOpen,
    value: editKeyData,
    close: closeKeyPanel,
    save: saveKey,
    question: (opened) => unsavedQuestion("key", !opened.id, opened.name),
  });

  // Closing a tab, from its ×, its keys or click (a middle click by default;
  // Settings → Keyboard shortcuts), its menu or the phone's list:
  // the connection goes, with the tab's name and its broadcast, split and
  // Wall places. With `ask`, a live connection is asked about first.
  const closeTab = async (sid: string, ask: boolean) => {
    if (ask && sessionStatuses[sid] === "connected") {
      const ok = await confirm({
        title: t("Close this session?"),
        // A shell on this computer (#442) has no connection: its programs end.
        message: sessions.find((x) => x.id === sid)?.local
          ? t("The shells in this tab end, and what runs in them.")
          : t("The connection will be dropped."),
        okLabel: t("Close"),
        destructive: true,
      });
      if (!ok) return;
    }
    invoke("disconnect_session", { sessionId: sid }).catch(() => {});
    setSessions(prev => prev.filter(x => x.id !== sid));
    setSessionStatuses(prev => { const { [sid]: _, ...rest } = prev; return rest; });
    clearTabName(sid);
    forgetScriptRun(sid);
    forgetMirrorRuns(sid);
    broadcast.removeSession(sid);
    setMergedSessionIds(prev => {
      const next = prev.filter(id => id !== sid);
      return next.length < 2 ? [] : next;
    });
    unpinSessionFromWall(sid);
    setActiveView(prev => (prev === sid ? "nodes" : prev));
  };

  const closeTabRef = useRef(closeTab);
  closeTabRef.current = closeTab;

  // A tab whose window was lost (a crash, a reload) opens here again, in
  // front, and connects anew: what its window showed is gone with it. Its
  // view here goes first, so the tab starts over.
  const reopenLost = async (sess: Session) => {
    const locks = lockCount.current;
    flushSync(() => setSessions((prev) => (prev.some((s) => s.id === sess.id) ? prev.filter((s) => s.id !== sess.id) : prev)));
    await invoke("disconnect_session", { sessionId: sess.id }).catch(() => {});
    // The profile was locked meanwhile: the tab went with it.
    if (lockCount.current !== locks) return;
    setSessions((prev) => (prev.some((s) => s.id === sess.id) ? prev : [...prev, sess]));
    setMergedSessionIds([]);
    setActiveView(sess.id);
    showWindowNote(t("A tab's window closed unexpectedly. The tab is back here."));
  };

  // A server tab moves into a window of its own (util/detach), still
  // connected: from its menu, its key (Settings → Keyboard shortcuts), or
  // dragged off the strip (`atPointer`: the window opens under the pointer).
  // It leaves the strip, keeping its name and place there for its return.
  const detaching = useRef(new Set<string>());
  const detachTab = async (sid: string, atPointer: boolean) => {
    if (!CAN_DETACH || detaching.current.has(sid)) return;
    const sess = sessions.find((s) => s.id === sid);
    if (!sess) return;
    const why = sessionBlocked(sid);
    if (why) {
      showWindowNote(why);
      return;
    }
    detaching.current.add(sid);
    const locks = lockCount.current;
    const name = tabNames[sid];
    try {
      const label = await moveToNewWindow(
        name ?? sess.serverName,
        atPointer,
        async (): Promise<SessionPackage> => ({
          kind: "session",
          session: sess,
          name,
          title: oscTitles[sid],
          profile: activeProfile,
          accent: accentOf(servers.find((x: any) => x.id === sess.serverId)?.color),
          ...(await freezeSession(sid)),
        }),
        () => thawSession(sid),
      );
      // The profile was locked meanwhile: the tab goes with it.
      if (lockCount.current !== locks) {
        void invoke("detach_close", { labels: [label] }).catch(() => {});
        void invoke("disconnect_session", { sessionId: sid }).catch(() => {});
        return;
      }
      const lost = lostWindows.current.delete(label);
      if (!lost) {
        updateDetached((prev) => ({
          ...prev,
          [label]: { label, session: sess, status: sessionStatuses[sid] ?? "connecting", prompt: promptSessions.has(sid) },
        }));
      }
      // The strip as it stands now, so the tab finds its place again when it
      // is handed back: until a tab has been dragged there is no order to
      // keep, and the tab would land at the end.
      setTabOrder((prev) => (prev.includes(sid) ? prev : orderedSessions.map((s) => s.id)));
      setSessions((prev) => prev.filter((s) => s.id !== sid));
      setSessionStatuses((prev) => { const { [sid]: _, ...rest } = prev; return rest; });
      broadcast.removeSession(sid);
      setMergedSessionIds((prev) => {
        const next = prev.filter((id) => id !== sid);
        return next.length < 2 ? [] : next;
      });
      unpinSessionFromWall(sid);
      handlePromptChange(sid, false);
      setActiveView((prev) => (prev === sid ? "nodes" : prev));
      // Its window was lost before the tab had left here.
      if (lost) void reopenLost(sess);
    } catch (e) {
      showWindowNote(joinSentences(t("The tab couldn't move to a new window."), errText(e)));
    } finally {
      detaching.current.delete(sid);
    }
  };
  const detachTabRef = useRef(detachTab);
  detachTabRef.current = detachTab;

  // What the tabs' own windows tell this one (util/detach).
  useEffect(() => {
    if (!CAN_DETACH) return;
    const drop = (label: string) => {
      updateDetached((prev) => {
        if (!prev[label]) return prev;
        const { [label]: _, ...rest } = prev;
        return rest;
      });
      setDropHint((h) => (h === label ? null : h));
    };
    // A tab handed back: it opens here again where it was, as it was there.
    const takeBack = async ({ key, from, to }: Returned) => {
      const pkg = await invoke<unknown>("detach_take_back", { key }).catch(() => null);
      const rec = detachedRef.current[from];
      if (!rec || rec.session.id !== to.sessionId) {
        // Nothing here waits for it (the profile was locked meanwhile).
        if (pkg) void invoke("disconnect_session", { sessionId: to.sessionId }).catch(() => {});
        return;
      }
      drop(from);
      if (!isSessionPackage(pkg) || pkg.session.id !== rec.session.id) {
        void reopenLost(rec.session);
        return;
      }
      const sid = rec.session.id;
      setArrivals(pkg, sid);
      handleSessionTitle(sid, typeof pkg.title === "string" ? pkg.title : "");
      if (rec.status === "connected") handedBack.current.add(sid);
      setSessionStatuses((prev) => ({ ...prev, [sid]: rec.status }));
      setSessions((prev) => (prev.some((s) => s.id === sid) ? prev : [...prev, rec.session]));
      setMergedSessionIds([]);
      setActiveView(sid);
      void invoke("detach_focus", { label: MAIN_WINDOW }).catch(() => {});
    };
    // A server tab here comes to the front (one of its terminals is back,
    // or asked for another).
    const toFront = (sid: string) => {
      if (!sessionsRef.current.some((s) => s.id === sid)) return;
      setMergedSessionIds((m) => (m.length === 0 || m.includes(sid) ? m : []));
      setActiveView(sid);
    };
    const offs = [
      listen<TabState>(TAB_STATE, (e) => {
        const { sessionId, status, prompt } = (e.payload ?? {}) as Partial<TabState>;
        if (typeof sessionId !== "string" || typeof status !== "string") return;
        const waiting = prompt === true;
        updateDetached((prev) => {
          const rec = Object.values(prev).find((d) => d.session.id === sessionId);
          if (!rec || (rec.status === status && rec.prompt === waiting)) return prev;
          return { ...prev, [rec.label]: { ...rec, status, prompt: waiting } };
        });
      }),
      listen<{ msg?: unknown; type?: unknown }>(TAB_LOG, (e) => {
        const { msg, type } = e.payload ?? {};
        if (typeof msg === "string") addLog(msg, typeof type === "string" ? type : "info");
      }),
      // Its tab closed there, or its window did with it disconnected.
      listen<{ sessionId?: unknown; label?: unknown }>(TAB_ENDED, (e) => {
        const { sessionId, label } = e.payload ?? {};
        if (typeof label !== "string") return;
        const rec = detachedRef.current[label];
        if (!rec || rec.session.id !== sessionId) return;
        drop(label);
        clearTabName(rec.session.id);
        clearOscTitle(rec.session.id);
      }),
      // The text size and the AI page are this window's.
      listen<unknown>(FONT_SIZE_ASKED, (e) => {
        window.dispatchEvent(new CustomEvent(FONT_SIZE_REQUEST, { detail: e.payload }));
      }),
      listen<unknown>(AI_PAGE_ASKED, (e) => {
        window.dispatchEvent(new CustomEvent(AI_OPEN_EVENT, { detail: e.payload ?? {} }));
      }),
      // A server tab's window, or a terminal's whose tab is here.
      listen<TabDragging>(TAB_DRAGGING, (e) => {
        const { label, over, to } = (e.payload ?? {}) as Partial<TabDragging>;
        if (typeof label !== "string" || to !== MAIN_WINDOW) return;
        setDropHint((h) => (over === true ? label : h === label ? null : h));
      }),
      listen<Returned>(TAB_RETURNED, (e) => {
        const { key, from, to } = (e.payload ?? {}) as Partial<Returned>;
        if (typeof key !== "string" || typeof from !== "string" || typeof to?.sessionId !== "string") return;
        setDropHint((h) => (h === from ? null : h));
        // A terminal going back to its tab: that tab's view takes it, and
        // the tab comes to the front when it is here.
        if (to.terminalId !== undefined) {
          toFront(to.sessionId);
          return;
        }
        void takeBack({ key, from, to });
      }),
      // A new terminal asked for in a terminal's window opens in its tab
      // (its view does that): the tab comes to the front when it is here.
      listen<{ sessionId?: unknown }>(TERM_NEW_ASKED, (e) => {
        if (typeof e.payload?.sessionId === "string") toFront(e.payload.sessionId);
      }),
      listen<string>(WINDOW_LOST, (e) => {
        const label = e.payload;
        if (typeof label !== "string") return;
        setDropHint((h) => (h === label ? null : h));
        const rec = detachedRef.current[label];
        if (!rec) {
          lostWindows.current.add(label);
          return;
        }
        drop(label);
        void reopenLost(rec.session);
      }),
    ];
    // What changes in one window that the others show too.
    const unrelay = relayWindowEvents([AI_LEVEL_EVENT, AI_CHATS_DELETED_EVENT, "submarine-held-changed"]);
    return () => {
      unrelay();
      for (const off of offs) void off.then((f) => f()).catch(() => {});
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The shortcuts that work anywhere in the window (util/shortcuts; Settings →
  // Keyboard shortcuts): open a server (the + after the last tab), close the
  // open tab (asking first while it is connected; no keys by default), the
  // open tab into a window of its own, and the next or the previous tab
  // (Ctrl+Tab and Ctrl+Shift+Tab by default; a terminal gets Ctrl+Tab as a
  // plain Tab, so the shell loses nothing). In the capture phase, before a
  // terminal turns the keys into input. Left alone:
  // keys in a remote desktop, which are the remote's own (switching its
  // windows, say), keys while a dialog or a form is open, and the keys
  // Settings is taking for a shortcut. In the open-a-server menu, its key
  // closes it (see OpenServerMenu).
  const orderedSessionsRef = useRef(orderedSessions);
  orderedSessionsRef.current = orderedSessions;
  const activeViewRef = useRef(activeView);
  activeViewRef.current = activeView;
  const overlayOpenRef = useRef(overlayOpen);
  overlayOpenRef.current = overlayOpen;
  const openServerButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const action = matchShortcut(e, APP_SHORTCUTS);
      if (!action) return;
      if ((e.target as HTMLElement | null)?.closest?.("[data-remote-keys], [data-shortcut-recorder], [data-open-server-menu]")) return;
      if (overlayOpenRef.current || document.querySelector('[aria-modal="true"]')) return;
      if (action === "openServer") {
        const plus = openServerButton.current;
        if (!plus) return;
        e.preventDefault();
        e.stopPropagation();
        if (!e.repeat) setOpenServerAnchor(plus);
        return;
      }
      if (action === "detachTab" || action === "closeTab") {
        const id = activeViewRef.current;
        if (!orderedSessionsRef.current.some((s) => s.id === id)) return;
        e.preventDefault();
        e.stopPropagation();
        if (e.repeat) return;
        if (action === "detachTab") void detachTabRef.current(id, false);
        else void closeTabRef.current(id, true);
        return;
      }
      const list = orderedSessionsRef.current;
      if (list.length === 0) return;
      e.preventDefault();
      e.stopPropagation();
      const at = list.findIndex((s) => s.id === activeViewRef.current);
      const step = action === "previousTab" ? -1 : 1;
      const next = list[at < 0 ? (step > 0 ? 0 : list.length - 1) : (at + step + list.length) % list.length];
      setMergedSessionIds((prev) => (prev.includes(next.id) ? prev : []));
      setActiveView(next.id);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  // Dragging a tab along the strip: it moves past a neighbour once the
  // pointer crosses that neighbour's middle. Dragged well below the bar or
  // out of the window, it moves into a window of its own when let go
  // (detachTab). A drag doesn't select the tab.
  const tabDrag = useRef<{ id: string; x: number; y: number; moved: boolean; out: boolean } | null>(null);
  const tabDragged = useRef(false);
  const [tabOut, setTabOut] = useState(false);
  const startTabDrag = (e: { button: number; clientX: number; clientY: number; target: EventTarget }, id: string) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-tab-close]")) return;
    tabDrag.current = { id, x: e.clientX, y: e.clientY, moved: false, out: false };
  };
  useEffect(() => {
    const move = (e: PointerEvent) => {
      const d = tabDrag.current;
      if (!d) return;
      // The button went up where this page didn't hear it: the drag is over.
      if ((e.buttons & 1) === 0) {
        finish(false);
        return;
      }
      if (!d.moved) {
        if (Math.abs(e.clientX - d.x) < 6 && (!CAN_DETACH || Math.abs(e.clientY - d.y) < 6)) return;
        d.moved = true;
        setDraggingTab(d.id);
        // The rest of the drag comes here, out of the window too.
        try { tabStripEl.current?.setPointerCapture(e.pointerId); } catch { /* the pointer is up already */ }
      }
      const out = CAN_DETACH && (e.clientY > TAB_OUT_Y || e.clientY < 0 || e.clientX < 0 || e.clientX > window.innerWidth);
      if (out !== d.out) {
        d.out = out;
        setTabOut(out);
      }
      if (out) return;
      const strip = tabStripEl.current;
      if (!strip) return;
      const tabs = [...strip.querySelectorAll<HTMLElement>("[data-tab-id]")];
      const now = tabs.map((el) => el.dataset.tabId as string);
      const others = tabs.filter((el) => el.dataset.tabId !== d.id);
      const at = others.filter((el) => { const r = el.getBoundingClientRect(); return r.left + r.width / 2 < e.clientX; }).length;
      const next = others.map((el) => el.dataset.tabId as string);
      next.splice(at, 0, d.id);
      if (next.join("\n") === now.join("\n")) return;
      // A tab in a window of its own is on no strip: it keeps the place it
      // had, counted from the front, or a drag here while it is away would
      // send it to the end when it is handed back.
      setTabOrder((prev) => {
        const out = [...next];
        for (const id of prev.filter((i) => !out.includes(i))) {
          out.splice(Math.min(prev.indexOf(id), out.length), 0, id);
        }
        return out;
      });
    };
    // `dropped`: let go (not cancelled); off the bar, the tab moves out.
    const finish = (dropped: boolean) => {
      const d = tabDrag.current;
      tabDrag.current = null;
      if (!d?.moved) return;
      setDraggingTab(null);
      setTabOut(false);
      // The click that ends a drag doesn't select the tab.
      tabDragged.current = true;
      setTimeout(() => { tabDragged.current = false; }, 0);
      if (dropped && d.out) void detachTabRef.current(d.id, true);
    };
    const end = (e: PointerEvent) => finish(e.type === "pointerup");
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", end);
    window.addEventListener("pointercancel", end);
    return () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", end);
      window.removeEventListener("pointercancel", end);
    };
  }, []);

  // Render helper, NOT a component — it is invoked as `{TitleBar()}` below,
  // never as `<TitleBar />`. Rendering it as a JSX element would give it a
  // fresh function identity on every DesktopApp render, so React would treat
  // it as a new component type and fully unmount + remount the whole title-bar
  // subtree (tab strip, pickers, window controls) on every render — throwing
  // away tab-strip scroll position and focus, and re-doing all that DOM work,
  // on every connect/reconnect and tab switch. Calling it inlines its JSX into
  // DesktopApp's own output with no component boundary, so React reconciles in
  // place. It closes over DesktopApp scope and uses no hooks, so a plain call
  // is safe. Do NOT convert this to `<TitleBar />`.
  const TitleBar = () => (
    <div
      data-tauri-drag-region
      onDoubleClick={(e) => {
        // Native double-click-to-maximize on the drag region matches OS
        // expectations on Windows/macOS/KDE. Tauri's drag region itself
        // doesn't dispatch this for us, so we wire it explicitly. Skip
        // when the click landed on an interactive child (tabs, buttons)
        // since those mark themselves with `no-drag`. Android's window
        // can't be maximized.
        const target = e.target as HTMLElement;
        if (IS_MOBILE || target.closest('.no-drag')) return;
        toggleMaximize();
      }}
      className="h-10 bg-shade-08080a flex items-center justify-between px-3 select-none shrink-0 z-50 drag absolute top-0 left-0 right-0"
    >
      {/* The bar's bottom edge, drawn under the tabs: the open tab covers it
          and joins the session's toolbar below. */}
      <span aria-hidden className="absolute inset-x-0 bottom-0 h-px bg-white/10 pointer-events-none" />
      {/* Logo + product name: hidden on phones to give the tab strip the
          whole row. Desktop keeps the original 75 px left padding for
          macOS traffic lights, plus the icon and brand; a tablet or an open
          iPhone Duo has no such lights to leave room for. */}
      <div className={`hidden sm:flex items-center gap-2 pr-4 ${IS_MOBILE ? 'pl-2' : 'pl-[75px] md:pl-2'}`} data-tauri-drag-region>
        <img src={logoUrl} alt="" draggable={false} className="h-6 w-auto max-w-[24px] object-contain select-none" />
        <span className="text-[12px] font-bold text-white tracking-tight">Submarine</span>
        {appVersion && (
          <span data-tauri-drag-region className="text-[11px] text-zinc-500/60 tracking-tight tabular-nums">v{appVersion}</span>
        )}
      </div>

      {/* Mobile session picker — replaces the horizontal tab strip on
          narrow viewports so a phone doesn't spend its whole title row
          on 3-character truncated tabs. A single pill shows the current
          session (or a "Servers" placeholder when nothing is open); tap
          opens a dropdown listing every session with status + close +
          merge affordances. Desktop still gets the full scrolling tab
          strip below. */}
      {isMobile && sessions.length > 0 && (
        <div className="flex-1 flex items-end justify-start pb-1 no-drag pl-2 pr-1 min-w-0">
          <div className="relative w-full">
            <button
              type="button"
              onClick={() => setMobileSessionPickerOpen(v => !v)}
              className={`relative w-full h-7 px-3 rounded-full flex items-center gap-2 border transition-all before:absolute before:inset-x-0 before:-top-1 before:-bottom-2 before:content-[''] ${
                activeView.startsWith('session-') || activeView === 'wall'
                  ? 'bg-primary/15 text-primary border-primary/40 shadow-inner'
                  : 'bg-white/[0.06] text-zinc-300 border-white/10'
              }`}
              aria-haspopup="listbox"
              aria-expanded={mobileSessionPickerOpen}
            >
              {(() => {
                const isWall = activeView === 'wall';
                const cur = sessions.find(s => s.id === activeView);
                const st = cur ? (sessionStatuses[cur.id] ?? 'connecting') : null;
                const dotTone =
                  cur && promptSessions.has(cur.id) ? 'bg-primary animate-pulse-brief' :
                  st === 'connected'    ? 'bg-emerald-400' :
                  st === 'connecting'   ? 'bg-amber-400 animate-pulse-brief' :
                  st === 'failed'       ? 'bg-rose-500' :
                  st === 'disconnected' ? 'bg-rose-500' :
                                          'bg-zinc-500';
                return (
                  <>
                    {isWall
                      ? <LayoutGrid size={12} className="shrink-0 text-primary" />
                      : (cur && <span className={`w-2 h-2 rounded-full shrink-0 ${dotTone}`} />)}
                    <span className="truncate flex-1 text-left text-[11px] font-bold">
                      {isWall
                        ? (wallItems.length > 0 ? t("Wall · {count} pinned", { count: wallItems.length }) : t("Wall"))
                        : cur ? tabLabel(cur) : tn(sessions.length, "{count} open session", "{count} open sessions")}
                    </span>
                    {mergedSessionIds.length > 0 && (
                      <span className="shrink-0 h-4 px-1 rounded-full bg-primary/25 text-primary text-[9px] font-bold flex items-center gap-0.5">
                        <Columns size={8} /> +{mergedSessionIds.length}
                      </span>
                    )}
                    <ChevronDown size={12} className={`shrink-0 transition-transform ${mobileSessionPickerOpen ? 'rotate-180' : ''}`} />
                  </>
                );
              })()}
            </button>
            {mobileSessionPickerOpen && (
              <>
                <div className="fixed inset-0 z-[60]" onClick={() => setMobileSessionPickerOpen(false)} />
                <div
                  role="listbox"
                  className="absolute z-[70] top-8 left-0 right-0 bg-shade-15151a border border-white/10 rounded-xl shadow-2xl p-1.5 max-h-[60vh] overflow-y-auto custom-scrollbar"
                >
                  {orderedSessions.map(s => {
                    const st = sessionStatuses[s.id] ?? 'connecting';
                    const dot =
                      promptSessions.has(s.id) ? 'bg-primary animate-pulse-brief' :
                      st === 'connected'    ? 'bg-emerald-400' :
                      st === 'connecting'   ? 'bg-amber-400 animate-pulse-brief' :
                      st === 'idle'         ? 'bg-zinc-500' :
                      'bg-rose-500';
                    const isActive = activeView === s.id;
                    const isMerged = mergedSessionIds.includes(s.id);
                    return (
                      <div key={s.id} className="flex items-center gap-1">
                        <button
                          role="option"
                          aria-selected={isActive}
                          onClick={() => { setActiveView(s.id); setMobileSessionPickerOpen(false); }}
                          className={`flex-1 flex items-center gap-2 px-2.5 py-3 sm:py-2 rounded-lg text-left transition-all ${
                            isActive
                              ? 'bg-primary/15 text-primary'
                              : isMerged
                                ? 'bg-primary/[0.05] text-primary/80'
                                : 'text-zinc-200 hover:bg-white/[0.06]'
                          }`}
                        >
                          <span className={`w-2 h-2 rounded-full shrink-0 ${dot}`} />
                          <span className="text-[12px] font-semibold truncate flex-1">{tabLabel(s)}</span>
                          {isMerged && !isActive && (
                            <span className="text-[11px] font-semibold text-primary/60">{t("Split-in")}</span>
                          )}
                        </button>
                        {/* Merge/unmerge toggle — mobile equivalent of
                            the desktop tab context menu. Only offered
                            when the current view is another session AND
                            this row isn't the one on screen. */}
                        {activeView.startsWith('session-') && activeView !== s.id && (
                          <button
                            onClick={(e) => {
                              e.stopPropagation();
                              if (isMerged) {
                                const next = mergedSessionIds.filter(id => id !== s.id);
                                // Below 2 members is a single view, not a split.
                                setMergedSessionIds(next.length < 2 ? [] : next);
                              } else {
                                // Fresh split: seed with the anchor so it
                                // holds visual position 0.
                                if (mergedSessionIds.length === 0) setMergedSessionIds([activeView, s.id]);
                                else setMergedSessionIds(prev => [...prev, s.id]);
                              }
                            }}
                            title={isMerged ? t("Remove from split view") : t("Split with current view")}
                            className={`h-8 w-8 shrink-0 rounded-lg flex items-center justify-center border transition-all ${
                              isMerged
                                ? 'bg-primary/15 text-primary border-primary/40'
                                : 'text-zinc-400 border-white/10 hover:bg-white/[0.06]'
                            }`}
                          >
                            <Columns size={13} />
                          </button>
                        )}
                        <button
                          onClick={(e) => {
                            e.stopPropagation();
                            void closeTab(s.id, false);
                          }}
                          title={t("Close session")}
                          className="h-10 w-10 sm:h-8 sm:w-8 shrink-0 rounded-lg flex items-center justify-center text-zinc-400 hover:text-red-400 hover:bg-white/[0.06] transition-all"
                        >
                          <X size={13} />
                        </button>
                      </div>
                    );
                  })}
                  {/* Wall entry — mobile equivalent of the desktop Wall
                      tab. Same pinboard, same state; just a different
                      entry point since the horizontal tab strip is
                      replaced by this dropdown on phone. */}
                  <div className="border-t border-white/5 my-1" />
                  <button
                    onClick={() => {
                      setMergedSessionIds([]);
                      setActiveView('wall');
                      setMobileSessionPickerOpen(false);
                    }}
                    className={`w-full flex items-center gap-2 px-2.5 py-3 sm:py-2 rounded-lg text-left transition-all ${
                      activeView === 'wall'
                        ? 'bg-primary/15 text-primary'
                        : 'text-zinc-200 hover:bg-white/[0.06]'
                    }`}
                  >
                    <LayoutGrid size={13} className="shrink-0" />
                    <span className="text-[12px] font-semibold flex-1">{t("Wall")}</span>
                    {wallItems.length > 0 && (
                      <span className="text-[11px] font-semibold text-primary/70">
                        {t("{count} pinned", { count: wallItems.length })}
                      </span>
                    )}
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}

      {/* The tab strip, with a + after the last tab. The row is a drag
          region; the tabs and the + opt out via no-drag, so a click selects
          instead of dragging the window. On a phone the dropdown above
          replaces it. */}
      <div data-tauri-drag-region className={`${isMobile ? 'hidden' : 'flex'} relative flex-1 min-w-0 h-full items-end`}>
      {/* The strip and its arrows: as wide as the tabs, at most the row, so
          the + follows the last tab and stays in view when they don't fit. */}
      <div className="relative flex min-w-0 h-full">
      <div
        ref={tabStripRef}
        data-tauri-drag-region
        className="flex min-w-0 overflow-x-auto no-scrollbar h-full items-end"
        onWheel={(e) => {
          // A mouse wheel scrolls the strip sideways; a touchpad's sideways
          // swipe does by itself. A wheel that counts in lines or pages
          // (some Linux set-ups) is turned into pixels.
          if (Math.abs(e.deltaY) <= Math.abs(e.deltaX)) return;
          const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? e.currentTarget.clientWidth : 1;
          e.currentTarget.scrollLeft += e.deltaY * unit;
        }}
      >
        {orderedSessions.map((s, i) => {
          const st = sessionStatuses[s.id] ?? "connecting";
          // Dot palette: green = connected, amber = connecting, red = failed
          // or disconnected. The pulse animation only runs while connecting
          // so a steady-state tab doesn't draw the eye every half second.
          // A prompt waiting on the user (host key, 2FA, login) outranks the
          // status: the dot pulses in the accent colour until it's answered.
          const waiting = promptSessions.has(s.id);
          const dotTone =
            waiting               ? "bg-primary animate-pulse-brief" :
            st === "connected"    ? "bg-emerald-400" :
            st === "connecting"   ? "bg-amber-400 animate-pulse-brief" :
            st === "failed"       ? "bg-rose-500" :
            st === "disconnected" ? "bg-rose-500" :
                                    "bg-zinc-500";
          const dotTitle =
            waiting               ? t("Waiting for you — open this tab to answer") :
            st === "connected"    ? t("Connected") :
            st === "connecting"   ? t("Connecting…") :
            st === "failed"       ? t("Connection failed") :
            st === "disconnected" ? t("Disconnected") :
            st === "idle"         ? t("Not connected") :
                                    st;
          // Broadcast indicator: small orange dot next to the status dot when
          // this session is in the target set AND broadcast is armed. Kept
          // separate from the status dot so the user can still tell "is it
          // connected?" and "is it broadcasting?" at a glance.
          const isBroadcastTarget = broadcast.enabled && broadcast.targetSessionIds.has(s.id);
          const isMergedTab = mergedSessionIds.includes(s.id);
          // The program's title after the name (#391). The name comes first
          // and stays whole, so a title can't pass for another server.
          const programTitle = oscTitles[s.id];
          const fullLabel = programTitle ? `${tabLabel(s)} · ${programTitle}` : tabLabel(s);
          // The open tab joins the session's toolbar below it, with a line in
          // the server's own colour on top. A thin line parts two tabs where
          // neither is the open one.
          const active = activeView === s.id;
          const nextTab = orderedSessions[i + 1];
          const divider = !active && !!nextTab && nextTab.id !== activeView;
          return (
            <div
              key={s.id}
              data-tab-id={s.id}
              onPointerDown={(e) => startTabDrag(e, s.id)}
              onClick={(e) => {
                // The click that ends a drag along the strip selects nothing.
                if (tabDragged.current) return;
                // Ctrl/⌘-click toggles this tab in the split beside the
                // currently-active session view — a quick keyboard-free
                // way to tile two servers together without going through
                // the right-click menu.
                if ((e.ctrlKey || e.metaKey) && activeView.startsWith('session-') && activeView !== s.id) {
                  setMergedSessionIds(prev => {
                    // Fresh split: seed with the anchor first so it holds
                    // position 0 for the rest of the split's lifetime.
                    if (prev.length === 0) return [activeView, s.id];
                    if (prev.includes(s.id)) {
                      const next = prev.filter(id => id !== s.id);
                      return next.length < 2 ? [] : next;
                    }
                    return [...prev, s.id];
                  });
                  return;
                }
                // Plain click on a tab that isn't part of the current
                // split exits the split — the user is asking for a
                // single-tab view of s.id, not "tile s.id next to the
                // sessions I had merged".
                if (!mergedSessionIds.includes(s.id)) setMergedSessionIds([]);
                setActiveView(s.id);
              }}
              // A middle click (Settings → Keyboard shortcuts) closes the
              // tab by default, as in a browser, asking first for a live
              // connection; or it moves the tab into a window of its own.
              // The wheel button's own scrolling never starts on a tab, set
              // or not: it would take the next click to end it.
              onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
              onAuxClick={(e) => {
                const action = matchClick(e.nativeEvent, TAB_CLICKS);
                if (!action) return;
                e.preventDefault();
                if (action === "closeTab") void closeTab(s.id, true);
                else void detachTab(s.id, false);
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setTabMenu({ x: e.clientX, y: e.clientY, sessionId: s.id });
              }}
              // A double-click opens the tab's menu with its name editor.
              onDoubleClick={(e) => {
                setTabMenu({ x: e.clientX, y: e.clientY, sessionId: s.id });
                setTabRename(s.id);
              }}
              // No max-width / no truncate: the user explicitly wants full
              // node names visible even when many sessions are open. The tab
              // row itself is horizontally scrollable (overflow-x-auto +
              // wheel-to-horizontal scroll above), so wider tabs just mean
              // more scrolling — they never hide the name behind an ellipsis.
              // `whitespace-nowrap` keeps long names on a single line.
              title={isMergedTab ? t("{name} · split beside current view (Ctrl-click to unpair)", { name: fullLabel }) : fullLabel}
              className={`group no-drag relative flex items-center gap-2 h-[33px] pl-3 pr-1.5 rounded-t-lg cursor-pointer shrink-0 transition-colors ${
                active
                  ? 'z-10 bg-shade-141417 text-zinc-100 border-x border-t border-white/10'
                  : isMergedTab
                    ? 'text-primary/90 bg-primary/[0.06] hover:bg-primary/10'
                    : 'text-zinc-400 hover:text-zinc-200 hover:bg-white/[0.04]'
              } ${draggingTab === s.id ? 'opacity-60' : ''}`}
            >
              {active && (
                <span
                  aria-hidden
                  className="absolute left-2 right-2 top-0 h-[2px] rounded-b-full"
                  style={{ background: accentOf(servers.find((x: any) => x.id === s.serverId)?.color) }}
                />
              )}
              <span
                title={dotTitle}
                className={`w-2 h-2 rounded-full shrink-0 ${dotTone}`}
                aria-label={dotTitle}
              />
              {isBroadcastTarget && (
                <span
                  title={t("Broadcast target")}
                  aria-label={t("Broadcast target")}
                  className="w-1.5 h-1.5 rounded-full shrink-0 bg-orange-400 shadow-[0_0_6px_rgba(251,146,60,0.7)]"
                />
              )}
              {isMergedTab && (
                <Columns size={9} className="text-primary/70 shrink-0" />
              )}
              {/* The name, the ID users need most: 11.5 px, not in capitals.
                  A button so the keyboard reaches the tab: its click bubbles
                  to the tab's own handler (and a menu key opens its menu). */}
              <button
                type="button"
                aria-current={active ? "page" : undefined}
                className="text-[11.5px] font-semibold whitespace-nowrap tracking-tight rounded outline-none focus-visible:ring-2 focus-visible:ring-primary/60"
              >
                {tabLabel(s)}
                {/* A long title is cut here; the tooltip has all of it. */}
                {programTitle && (
                  <span className="inline-block max-w-[16rem] truncate align-bottom ml-1 font-normal opacity-70">
                    · <bdi>{programTitle}</bdi>
                  </span>
                )}
              </button>
              {/* Mobile-only actions trigger. On phone we surface the same
                  tabMenu (Reconnect / Disconnect / Close) here since there
                  is no right-click on touch — a single kebab is a cleaner
                  affordance than a naked X plus a hidden long-press menu.
                  The X below is desktop-only so we don't stack both. */}
              <button
                type="button"
                aria-label={t("Session actions")}
                className="sm:hidden h-5 w-5 flex items-center justify-center rounded hover:bg-white/5 shrink-0 text-zinc-400"
                onClick={(e) => {
                  e.stopPropagation();
                  const rect = e.currentTarget.getBoundingClientRect();
                  setTabMenu({ x: rect.left, y: rect.bottom, sessionId: s.id });
                }}
              >
                <MoreVertical size={13} />
              </button>
              {/* Desktop-only close: always on the open tab, on hover (or
                  keyboard focus) on the others. A live connection is asked
                  about first. */}
              <button
                type="button"
                data-tab-close=""
                aria-label={t("Close session")}
                className={`hidden sm:flex h-5 w-5 items-center justify-center rounded hover:bg-white/10 shrink-0 text-zinc-400 hover:text-red-400 transition-opacity ${active ? '' : 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:!opacity-100'}`}
                onClick={(e) => {
                  e.stopPropagation();
                  void closeTab(s.id, true);
                }}
              >
                <X size={12} />
              </button>
              {divider && <span aria-hidden className="absolute right-0 top-2 bottom-2 w-px bg-white/10" />}
            </div>
          );
        })}
      </div>
      {/* More tabs past an end: an arrow over that end scrolls to them. */}
      {tabsPast.left && (
        <button
          type="button"
          onClick={() => scrollTabs(-1)}
          title={t("Show the tabs to the left")}
          aria-label={t("Show the tabs to the left")}
          className="no-drag absolute left-0 bottom-0 z-20 h-[33px] w-8 flex items-center justify-start pl-1 text-zinc-300 hover:text-white bg-gradient-to-r from-shade-08080a via-shade-08080a/90 to-transparent"
        >
          <ChevronLeft size={15} />
        </button>
      )}
      {tabsPast.right && (
        <button
          type="button"
          onClick={() => scrollTabs(1)}
          title={t("Show the tabs to the right")}
          aria-label={t("Show the tabs to the right")}
          className="no-drag absolute right-0 bottom-0 z-20 h-[33px] w-8 flex items-center justify-end pr-1 text-zinc-300 hover:text-white bg-gradient-to-l from-shade-08080a via-shade-08080a/90 to-transparent"
        >
          <ChevronRight size={15} />
        </button>
      )}
      </div>
      {/* The + after the last tab: a saved server from anywhere, without
          going back to the Servers page. */}
      {isUnlocked && (
        <button
          ref={openServerButton}
          type="button"
          // A click leaves the focus where it was (a terminal, say): the
          // menu gives it back there when Escape closes it.
          onMouseDown={(e) => e.preventDefault()}
          onClick={(e) => setOpenServerAnchor(openServerAnchor ? null : e.currentTarget)}
          title={t("Open a server")}
          aria-label={t("Open a server")}
          aria-haspopup="dialog"
          aria-expanded={!!openServerAnchor}
          className={`no-drag shrink-0 self-center ml-1 w-7 h-7 rounded-lg flex items-center justify-center transition-colors ${openServerAnchor ? 'bg-white/[0.08] text-white' : 'text-zinc-400 hover:text-white hover:bg-white/[0.08]'}`}
        >
          <Plus size={15} />
        </button>
      )}
      </div>
      {openServerAnchor && (
        <OpenServerMenu
          servers={servers}
          folders={folders}
          serverTabs={serverTabs}
          anchor={openServerAnchor}
          onOpen={(server) => { void openServer(server); }}
          onQuickConnect={() => setIsQuickConnectOpen(true)}
          onClose={() => setOpenServerAnchor(null)}
        />
      )}
      {/* Wall trigger — moved OUT of the scrollable tab strip and next
          to the Broadcast pill so both multi-session affordances live
          in the same "utility cluster" at the right edge of the title
          bar. Icon-only on every viewport (mobile inherits from
          Broadcast's compact pattern), badge for pin count so state is
          legible without text. Visible whenever there's at least one
          open session — the Wall itself only becomes useful with pins
          but the button is the discoverability entry point. */}
      {sessions.length >= 1 && (
        <div className="relative no-drag shrink-0 mx-1">
          <button
            type="button"
            onClick={() => {
              // Plain click on Wall exits any active session-split —
              // split-view and Wall are two different multi-view modes
              // and switching between them shouldn't leave stale
              // merged state behind.
              setMergedSessionIds([]);
              setActiveView("wall");
            }}
            title={wallItems.length > 0
              ? tn(wallItems.length, "Wall · {count} pinned terminal", "Wall · {count} pinned terminals")
              : t("Wall — pinboard for terminals across servers")}
            aria-label={t("Wall pinboard")}
            className={`relative flex items-center justify-center w-7 h-7 rounded-full transition-all max-sm:before:absolute max-sm:before:-inset-1.5 max-sm:before:content-[''] ${
              activeView === "wall"
                ? "bg-primary/15 border border-primary/40 text-primary shadow-inner shadow-primary/10"
                : "bg-white/[0.06] border border-white/10 text-zinc-400 hover:bg-white/[0.1] hover:text-white"
            }`}
          >
            <LayoutGrid size={12} />
            {wallItems.length > 0 && (
              <span
                className="absolute -top-1 -right-1 min-w-[14px] h-[14px] px-1 rounded-full bg-primary text-[9px] font-bold text-black flex items-center justify-center leading-none"
                aria-hidden="true"
              >
                {wallItems.length}
              </span>
            )}
          </button>
        </div>
      )}
      {/* Broadcast trigger — session-scoped multi-exec. Lives OUTSIDE the
          scrollable tab strip so it stays anchored at the right edge no
          matter how many tabs are open. Compact icon-only button (no
          "Broadcast" text) to reclaim titlebar space; the dropdown reveals
          the full checkbox picker. When armed, a small orange count badge
          hangs off the corner so the state is legible at a glance without
          words. Hidden until there are 2+ sessions since a single session
          has no one to broadcast to. */}
      {/* Server tabs only: this computer's shells (#442) aren't broadcast to. */}
      {sessions.filter((x) => !x.local).length >= 2 && (
        <div className="relative no-drag shrink-0 mx-1">
          <button
            type="button"
            onClick={() => setBroadcastMenuOpen(v => !v)}
            title={broadcast.enabled
              ? tn(broadcast.targetSessionIds.size, "Broadcasting to {count} session", "Broadcasting to {count} sessions")
              : t("Broadcast input to multiple sessions")}
            aria-label={t("Broadcast input")}
            className={`relative flex items-center justify-center w-7 h-7 rounded-full transition-all max-sm:before:absolute max-sm:before:-inset-1.5 max-sm:before:content-[''] ${
              broadcast.enabled
                ? "bg-orange-500/15 border border-orange-400/40 text-orange-300 shadow-inner shadow-orange-400/10"
                : "bg-white/[0.06] border border-white/10 text-zinc-400 hover:bg-white/[0.1] hover:text-white"
            }`}
          >
            <Radio size={12} className={broadcast.enabled ? "animate-pulse-brief" : ""} />
            {broadcast.enabled && broadcast.targetSessionIds.size > 0 && (
              <span
                className="absolute -top-1 -right-1 min-w-[14px] h-[14px] px-1 rounded-full bg-orange-500 text-[9px] font-bold text-black flex items-center justify-center leading-none"
                aria-hidden="true"
              >
                {broadcast.targetSessionIds.size}
              </span>
            )}
          </button>
          {broadcastMenuOpen && (
            <>
              <div
                className="fixed inset-0 z-[60]"
                onClick={() => setBroadcastMenuOpen(false)}
              />
              <div className="absolute z-[70] top-full mt-1 right-0 w-[280px] bg-shade-15151a border border-white/10 rounded-lg shadow-2xl p-2 text-[11px]">
                <div className="flex items-center justify-between mb-2 px-1">
                  <label className="flex items-center gap-2 cursor-pointer select-none">
                    <input
                      type="checkbox"
                      className="accent-orange-400"
                      checked={broadcast.enabled}
                      onChange={broadcast.toggleEnabled}
                    />
                    <span className="text-[12px] font-semibold text-zinc-200">
                      {t("Broadcast input")}
                    </span>
                  </label>
                  <button
                    onClick={() => setBroadcastMenuOpen(false)}
                    className="text-zinc-500 hover:text-white p-0.5"
                    aria-label={t("Close")}
                  >
                    <X size={12} />
                  </button>
                </div>
                <div className="flex items-center gap-1.5 px-1 pb-2 border-b border-white/5">
                  <button
                    onClick={() => broadcast.selectAll(sessions.map(s => s.id))}
                    className="px-2 py-0.5 rounded bg-white/[0.04] border border-white/10 text-[11px] text-zinc-300 hover:bg-white/[0.08] hover:text-white"
                  >
                    {t("All")}
                  </button>
                  <button
                    onClick={() => broadcast.selectNone()}
                    className="px-2 py-0.5 rounded bg-white/[0.04] border border-white/10 text-[11px] text-zinc-300 hover:bg-white/[0.08] hover:text-white"
                  >
                    {t("None")}
                  </button>
                  <div className="flex-1" />
                  <span className={`text-[11px] font-semibold ${
                    broadcast.enabled && broadcast.targetSessionIds.size >= 2
                      ? "text-orange-300"
                      : "text-zinc-500"
                  }`}>
                    {broadcast.enabled
                      ? (broadcast.targetSessionIds.size >= 2
                          ? t("Live · {count}", { count: broadcast.targetSessionIds.size })
                          : t("Pick 2+"))
                      : t("Off")}
                  </span>
                </div>
                <div className="max-h-[240px] overflow-y-auto custom-scrollbar mt-2 space-y-0.5">
                  {/* Not this computer's shells: what is typed for the servers never goes to them. */}
                  {orderedSessions.filter((s) => !s.local).map(s => {
                    const checked = broadcast.targetSessionIds.has(s.id);
                    const st = sessionStatuses[s.id] ?? "connecting";
                    return (
                      <label
                        key={s.id}
                        className={`flex items-center gap-2 px-2 py-1.5 rounded cursor-pointer ${
                          checked ? "bg-orange-500/10" : "hover:bg-white/[0.04]"
                        }`}
                      >
                        <input
                          type="checkbox"
                          className="accent-orange-400 shrink-0"
                          checked={checked}
                          onChange={() => broadcast.toggleTarget(s.id)}
                        />
                        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                          st === "connected" ? "bg-emerald-400" :
                          st === "connecting" ? "bg-amber-400" :
                          st === "idle" ? "bg-zinc-500" :
                          "bg-rose-500"
                        }`} />
                        <span className="truncate text-[11px] font-medium text-zinc-200 flex-1">
                          {tabLabel(s)}
                        </span>
                      </label>
                    );
                  })}
                </div>
              </div>
            </>
          )}
        </div>
      )}
      {/* Window controls: desktop only, at any window width (the window has
          no frame of its own, so a narrow one still needs them). Android has
          its own gesture nav / system back button, and the WebView window has
          no minimise or maximise affordance to surface — so the phone never
          shows the cluster, not even turned sideways, when it is as wide as a
          desktop window. */}
      {!IS_MOBILE && (
        <div className="flex items-center h-full gap-1 no-drag">
          <button
            onClick={() => appWindow.minimize()}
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
          <button title={t("Close")} onClick={() => appWindow.close()} className="w-10 h-full flex items-center justify-center hover:bg-red-500 group transition-all"><X size={14} className="text-zinc-600 group-hover:text-white" /></button>
        </div>
      )}
      {tabMenu && (() => {
        const targetId = tabMenu.sessionId;
        // Build the "Split view with" picker: every OTHER open session is
        // a candidate. When the target tab is the active view, ticked
        // entries are the current mergedSessionIds. When the target is
        // a different tab, we haven't switched to it yet — ticking a row
        // both switches focus to the target AND initializes the merged
        // set with the picked partner(s), so users don't need a "click
        // to focus, right-click to split" two-step.
        const targetIsActive = activeView === targetId;
        const currentMerges = targetIsActive ? mergedSessionIds : [];
        const others = sessions.filter(s => s.id !== targetId);
        // The saved server behind the tab, for Edit server. None for a quick
        // connect (server 0), or once the server has been deleted.
        const targetServerId = sessions.find(s => s.id === targetId)?.serverId ?? 0;
        const targetServer = targetServerId > 0 ? servers.find(sv => sv.id === targetServerId) : undefined;
        // Its address, for Copy address: none for a serial port or a shell here.
        const targetAddress: string = targetServer
          ? (targetServer.protocol === "serial" ? "" : targetServer.host || "")
          : sessions.find(s => s.id === targetId)?.quickAuth?.host ?? "";
        // A shell on this computer (#442): nothing to connect or disconnect; Close ends it.
        const targetIsLocal = !!sessions.find(s => s.id === targetId)?.local;
        return (
        <>
          <div className="fixed inset-0 z-[60]" onClick={() => { setTabMenu(null); setTabRename(null); }} onContextMenu={(e) => { e.preventDefault(); setTabMenu(null); setTabRename(null); }} />
          <MenuBox
            x={tabMenu.x}
            y={tabMenu.y}
            className="z-[70] bg-shade-15151a border border-white/10 rounded-md shadow-2xl py-1 min-w-[240px] max-w-[320px] text-[11px] no-drag"
          >
            {/* The tab's name. The editor opens inside this menu: Enter
                keeps the name (an empty one goes back to the server's),
                Esc goes back to the menu. */}
            {tabRename === targetId ? (
              <RenameInput
                initialValue={tabNames[targetId] ?? sessions.find(s => s.id === targetId)?.serverName ?? ""}
                placeholder={t("Tab name (empty: the server's)")}
                onCommit={(v) => {
                  const name = v.trim();
                  if (name) setTabNames(prev => ({ ...prev, [targetId]: name }));
                  else clearTabName(targetId);
                  setTabRename(null);
                  setTabMenu(null);
                }}
                onCancel={() => setTabRename(null)}
              />
            ) : (
              <button
                className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
                onClick={() => setTabRename(targetId)}
              >{t("Rename tab")}</button>
            )}
            {targetServer && (
              <button
                className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
                onClick={() => {
                  setTabMenu(null);
                  void handleEditNode(targetServer);
                }}
              >{t("Edit server")}</button>
            )}
            {targetAddress && (
              <button
                className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-3"
                onClick={() => {
                  setTabMenu(null);
                  copyText(targetAddress).catch((e) => addLog(`${e}`, "error"));
                }}
              >
                <span className="shrink-0">{t("Copy address")}</span>
                <span className="ml-auto min-w-0 truncate font-mono text-[10.5px] text-zinc-500" dir="ltr">{targetAddress}</span>
              </button>
            )}
            {/* A tab that hasn't connected yet (opened at startup, or an RDP
                tab on a phone) connects; there's nothing to disconnect. */}
            {!targetIsLocal && (
            <button
              className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
              onClick={() => {
                window.dispatchEvent(new CustomEvent(`session-reconnect-${targetId}`));
                setTabMenu(null);
              }}
            >{sessionStatuses[targetId] === "idle" ? t("Connect") : t("Reconnect")}</button>
            )}
            {!targetIsLocal && sessionStatuses[targetId] !== "idle" && (
              <button
                className="w-full text-left px-3 py-1.5 hover:bg-white/10 text-zinc-200"
                onClick={() => {
                  invoke("disconnect_session", { sessionId: targetId }).catch(console.error);
                  setTabMenu(null);
                }}
              >{t("Disconnect")}</button>
            )}
            {/* The tab in a window of its own, still connected. */}
            {CAN_DETACH && (
              <button
                className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
                onClick={() => {
                  setTabMenu(null);
                  void detachTab(targetId, false);
                }}
              >{t("Open in new window")}</button>
            )}

            {/* Pin/Unpin the session's currently-active terminal to
                the Wall — one-click convenience so users don't have to
                open the picker + tick a specific terminal for the
                common "just pin what I'm looking at" case. The picker
                remains for choosing a specific non-active terminal or
                pinning multiple at once. */}
            {(() => {
              const activeTid = sessionActiveTerm[targetId];
              const activeTermPinned = activeTid ? wallHasTerminal(activeTid) : false;
              const anyPinned = wallItems.some(i => i.sessionId === targetId);
              return (
                <>
                  {activeTid && (
                    <button
                      className="w-full text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
                      onClick={() => {
                        if (activeTermPinned) unpinTerminalFromWall(activeTid);
                        else pinTerminalToWall(targetId, activeTid);
                        setTabMenu(null);
                      }}
                    >
                      {activeTermPinned
                        ? (<><PinOff size={12} className="text-zinc-500" /> {t("Unpin active terminal")}</>)
                        : (<><Pin size={12} className="text-zinc-500" /> {t("Pin active terminal to Wall")}</>)}
                    </button>
                  )}
                  {anyPinned && (
                    <button
                      className="w-full text-left px-3 py-1.5 hover:bg-rose-500/10 hover:text-rose-300 text-zinc-400 flex items-center gap-2 text-[10.5px]"
                      onClick={() => { unpinSessionFromWall(targetId); setTabMenu(null); }}
                    >
                      <PinOff size={11} /> {t("Unpin ALL from this session")}
                    </button>
                  )}
                </>
              );
            })()}

            {/* Split view picker — the user's requested UX. Right-click
                any tab, tick which OTHER tabs you want tiled beside it.
                The right-clicked tab becomes the focused pane; ticked
                rows become side panes. Ticking auto-applies so there's
                no "Apply" button to hunt. One row until it is opened: with
                many tabs the list was most of the menu. Hidden entirely when
                there's only one open session (nothing to pair with). */}
            {others.length > 0 && (
              <>
                <div className="border-t border-white/5 my-1" />
                <div className="flex items-center">
                  <button
                    aria-expanded={tabSplitOpen}
                    onClick={() => setTabSplitOpen(open => !open)}
                    className="flex-1 min-w-0 text-left px-3 py-1.5 hover:bg-primary/15 hover:text-primary text-zinc-200 flex items-center gap-2"
                  >
                    <ChevronRight size={12} className={`shrink-0 text-zinc-500 transition-transform ${tabSplitOpen ? "rotate-90" : ""}`} />
                    <span className="truncate">{t("Split view with")}</span>
                    {currentMerges.length > 1 && (
                      <span className="shrink-0 px-1.5 rounded-full bg-primary/15 text-primary text-[10px] font-semibold">{currentMerges.length - 1}</span>
                    )}
                  </button>
                  {currentMerges.length > 0 && (
                    <button
                      onClick={() => { setMergedSessionIds([]); setTabMenu(null); }}
                      className="shrink-0 px-3 py-1.5 text-[11px] font-semibold text-zinc-500 hover:text-white"
                    >
                      {t("Clear")}
                    </button>
                  )}
                </div>
                {tabSplitOpen && (
                <div className="max-h-[200px] overflow-y-auto custom-scrollbar px-1 pb-1">
                  {others.map(s => {
                    const st = sessionStatuses[s.id] ?? "connecting";
                    const checked = currentMerges.includes(s.id);
                    return (
                      <label
                        key={s.id}
                        className={`flex items-center gap-2 px-2 py-1.5 rounded cursor-pointer ${
                          checked ? "bg-primary/10" : "hover:bg-white/[0.04]"
                        }`}
                      >
                        <input
                          type="checkbox"
                          className="accent-primary shrink-0"
                          checked={checked}
                          onChange={() => {
                            // Ticking: switch focus to the right-clicked
                            // tab (if not already) and add the picked
                            // partner. Unticking: drop the partner from
                            // the split — and collapse the split entirely
                            // when it would fall below the 2-pane minimum.
                            if (checked) {
                              const next = mergedSessionIds.filter(id => id !== s.id);
                              setMergedSessionIds(next.length < 2 ? [] : next);
                            } else {
                              if (!targetIsActive) {
                                setActiveView(targetId);
                                setMergedSessionIds([targetId, s.id]);
                              } else if (mergedSessionIds.length === 0) {
                                setMergedSessionIds([targetId, s.id]);
                              } else {
                                setMergedSessionIds(prev => prev.includes(s.id) ? prev : [...prev, s.id]);
                              }
                            }
                          }}
                        />
                        <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                          st === "connected" ? "bg-emerald-400" :
                          st === "connecting" ? "bg-amber-400" :
                          st === "idle" ? "bg-zinc-500" :
                          "bg-rose-500"
                        }`} />
                        <span className="truncate text-[11px] font-medium text-zinc-200 flex-1">
                          {tabLabel(s)}
                        </span>
                      </label>
                    );
                  })}
                </div>
                )}
              </>
            )}

            <div className="border-t border-white/5 my-1" />
            <button
              className="w-full text-left px-3 py-1.5 hover:bg-rose-500/15 hover:text-rose-300 text-zinc-200"
              onClick={() => {
                void closeTab(targetId, false);
                setTabMenu(null);
              }}
            >{t("Close tab")}</button>
          </MenuBox>
        </>
        );
      })()}
    </div>
  );

  // h-full (not h-screen) so the layout tracks #root's height from main.tsx —
  // when the Android soft keyboard opens the visualViewport shrinks and the
  // whole flex chain cascades above the keyboard instead of anchoring to
  // the un-shrunken layout viewport.
  return (
    <div className="h-full w-full bg-background flex flex-col overflow-hidden text-zinc-200 select-none">
      {TitleBar()}
      {!isUnlocked ? (
        <ProfileSelectPage onUnlocked={handleProfileUnlocked} />
      ) : (
        // Layout swap: on desktop the sidebar is a left rail (row).
        // On mobile we flip to flex-col-reverse so the sidebar component
        // renders at the bottom while staying first in DOM order — keyboard
        // tab-order stays intuitive and <main> grabs the full screen width
        // (terminal gains the ~50px the vertical rail used to eat).
        <Suspense fallback={null}>
        <div inert={overlayOpen ? "" : undefined} className={`flex-1 flex ${isMobile ? 'flex-col-reverse' : ''} overflow-hidden pt-10`}>
          {!dockAway && <Sidebar activeTab={activeView.startsWith('session-') ? 'nodes' : activeView} setActiveTab={setActiveView} isMobile={isMobile} onLogout={handleLogout} profileName={activeProfile} syncing={cloudSyncing} agentsOn={agentsState.enabled} agentsWaiting={agentsState.waiting} />}

          <main className="flex-1 flex flex-col min-w-0 min-h-0 bg-transparent relative">
            {activeView === "nodes" && (
              <ErrorBoundary label={t("Servers")}>
              <NodeGrid
                servers={servers}
                folders={folders}
                credentials={credentials}
                serverTabs={serverTabs}
                recentServers={recentServers}
                onForgetRecent={forgetRecent}
                localShells={appSettings.showThisPc === false ? [] : localShells}
                onOpenLocal={openLocal}
                pinnedServers={pinnedServers}
                onPinServer={pinServer}
                activeFolderId={activeFolderId}
                onActiveFolderChange={setActiveFolderId}
                onOpenServer={openServer}
                onEditServer={handleEditNode}
                onAddClick={(folderId?: number | null) => {
                  // When invoked from inside a folder header, seed the new
                  // node's folderId so the user doesn't have to re-pick the
                  // folder they just clicked into. Bare invocation (from the
                  // root grid's "Add server" card) stays at the empty default.
                  setNewNode({
                    ...defaultNode,
                    folderId: folderId != null ? String(folderId) : "",
                  });
                  setIsPanelOpen(true);
                }}
                onQuickConnect={() => setIsQuickConnectOpen(true)}
                onAllowHeld={allowHeld}
                keyChange={shareKeyChange}
                onAcceptKey={acceptShareKey}
                shareGrant={shareGrant}
                onUnlockSharing={unlockSharing}
                shareGone={shareGone}
                onOpenProfile={() => setActiveView("profile")}
                heldDeletions={heldDeletions}
                onResolveDeletions={resolveHeldDeletions}
                onRemoveServer={removeServer}
                onRemoveFolder={removeFolder}
                onRenameFolder={renameFolder}
                onFolderLook={setFolderLook}
                onCreateFolder={createFolder}
                onMoveServer={moveServerToFolder}
                onMoveFolder={moveFolder}
                onCloneServer={async (id: number) => {
                  try { await invoke("clone_server", { id }); refreshServers(); bumpSync(); addLog(t("Node cloned."), "success"); }
                  catch (e) { addLog(`CLONE_ERROR: ${e}`, "error"); }
                }}
                onReorderServers={async (ids: number[]) => {
                  // Rethrow on failure so NodeGrid drops its optimistic order
                  // override and reverts to the real (unchanged) arrangement.
                  try { await invoke("reorder_servers", { ids }); await refreshServers(); bumpSync(); }
                  catch (e) { addLog(`REORDER_ERROR: ${e}`, "error"); throw e; }
                }}
                isMobile={isMobile}
              />
              </ErrorBoundary>
            )}

            {activeView === "profile" && (
              <ErrorBoundary label={t("Profile")}>
                <ProfilePanel
                  onSync={handleCloudSync}
                  onShareLeft={() => { setShareGone(null); refreshSharedState(); }}
                  syncing={cloudSyncing}
                  lastSyncLabel={lastSyncLabel}
                  autoSync={appSettings.autoSync}
                  syncIntervalMin={appSettings.syncIntervalMin}
                  onSetInterval={(m: number) => setAppSettings((s: any) => ({ ...s, syncIntervalMin: m }))}
                  onToggleAutoSync={() => setAppSettings((s: any) => ({ ...s, autoSync: !s.autoSync }))}
                />
              </ErrorBoundary>
            )}

            {activeView === "settings" && (
              <ErrorBoundary label={t("Settings")}>
                <SettingsPanel
                  settings={appSettings}
                  setSettings={setAppSettings}
                  servers={servers}
                  isMobile={isMobile}
                  onOpenLogs={() => setActiveView("logs")}
                  onOpenAiChats={() => setActiveView("ai")}
                  onOpenAgents={() => setActiveView("agents")}
                />
              </ErrorBoundary>
            )}

            {activeView === "vault" && (
              <ErrorBoundary label={t("Logins")}><Guarded render={() => (
              <div className="flex-1 flex flex-col p-4 sm:p-8 space-y-6 sm:space-y-8 animate-in overflow-y-auto custom-scrollbar">
                <header className="flex flex-col sm:flex-row sm:justify-between sm:items-center gap-3 border-b border-zinc-700 pb-5 sm:pb-6 shrink-0">
                  <div className="min-w-0">
                    <h2 className="text-[18px] sm:text-[22px] font-bold text-white tracking-tight">{t("Logins")}</h2>
                    <p className="hidden sm:block text-[13px] text-zinc-400">{t("Your saved passwords and SSH keys.")}</p>
                  </div>
                  <div className="flex flex-wrap gap-2">
                    <button
                      onClick={() => { setEditCredData(EMPTY_CRED); setIsCredPanelOpen(true); }}
                      title={t("Add password")}
                      className="h-9 px-2.5 sm:px-4 bg-zinc-900 text-zinc-200 text-[12px] sm:text-[13px] font-bold rounded-xl border border-white/5 hover:bg-zinc-800 transition-all flex items-center gap-1.5"
                    >
                      <Plus size={14} /> <span className="hidden sm:inline">{t("Add password")}</span><span className="sm:hidden">{t("Password")}</span>
                    </button>
                    <button
                      onClick={() => { setEditKeyData(EMPTY_KEY); setIsKeyPanelOpen(true); }}
                      title={t("Add key")}
                      className="h-9 px-2.5 sm:px-4 bg-zinc-900 text-zinc-200 text-[12px] sm:text-[13px] font-bold rounded-xl border border-white/5 hover:bg-zinc-800 transition-all flex items-center gap-1.5"
                    >
                      <Plus size={14} /> <span className="hidden sm:inline">{t("Add key")}</span><span className="sm:hidden">{t("Key")}</span>
                    </button>
                    <button
                      onClick={async () => {
                        // Native window.prompt is a no-op in Tauri's Android
                        // WebView — themed useTextPrompt works everywhere.
                        const name = await textPrompt({
                          title: t("Generate SSH key"),
                          message: t("Give this key a name — it's just for your reference here in Submarine."),
                          placeholder: t("e.g. laptop-2026"),
                          okLabel: t("Generate"),
                          validate: (v) => v.length === 0 ? t("Name is required") : null,
                        });
                        if (name) invoke("generate_ssh_key", { name }).then(() => refreshSshKeys()).catch((e) => addLog(`KEY_GENERATE_ERROR: ${e}`, "error"));
                      }}
                      title={t("Generate key")}
                      className="h-9 px-2.5 sm:px-4 bg-primary text-black text-[12px] sm:text-[13px] font-bold rounded-xl shadow-lg shadow-primary/20 flex items-center gap-1.5"
                    >
                      <Key size={14} /> <span className="hidden sm:inline">{t("Generate key")}</span><span className="sm:hidden">{t("Generate")}</span>
                    </button>
                  </div>
                </header>

                <div className="space-y-10 pb-10">
                  <section>
                    <h3 className="text-[13px] font-bold text-zinc-400 mb-4 flex items-center gap-2">
                      <Shield size={14} /> {t("Saved passwords")}
                    </h3>
                    <div className="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-2">
                      {credentials.length === 0 ? (
                        <div className="col-span-full py-10 text-center text-zinc-600 text-[14px] italic border border-dashed border-white/5 rounded-2xl">{t("Nothing here yet.")}</div>
                      ) : (
                        credentials.map(c => (
                          <div key={c.id} className="bg-shade-16161a border border-white/5 rounded-xl p-3 group relative hover:border-primary/30 transition-all">
                            <div className="flex justify-between items-start mb-1">
                              <h4 className="text-[14px] font-bold text-zinc-100 truncate pr-10">{c.name}</h4>
                              <div className="flex items-center gap-2 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:group-has-[:focus-visible]:opacity-100 [@media(hover:none)]:!opacity-100 transition-opacity absolute right-3 top-3">
                                <button aria-label={t("Edit {name}", { name: c.name })} onClick={async () => {
                                  // Credentials list now ships `has_password` instead of plaintext;
                                  // pull the secret on demand for the edit sheet.
                                  let pw = "";
                                  // A password the form couldn't read is left
                                  // as it is when the login is saved, rather
                                  // than wiped by the blank box (saveCred).
                                  let unread = false;
                                  if (c.has_password) {
                                    try { pw = (await invoke<string | null>("reveal_credential_password", { id: c.id })) || ""; }
                                    catch (e) { unread = true; addLog(`REVEAL_CRED_FAILED: ${e}`, "error"); }
                                  }
                                  setEditCredData({ ...c, password: pw, password_unread: unread });
                                  setIsCredPanelOpen(true);
                                }} className="text-zinc-500 hover:text-white"><Edit2 size={14} /></button>
                                <button aria-label={t("Delete {name}", { name: c.name })} onClick={async () => {
                                  const ok = await confirm({ title: t("Delete saved password?"), message: t("“{name}” will be removed. Servers using this login will lose it.", { name: c.name }), destructive: true });
                                  if (!ok) return;
                                  invoke("delete_credential", { id: c.id }).then(() => { refreshCredentials(); bumpSync(); }).catch((e) => addLog(`CRED_DELETE_ERROR: ${e}`, "error"));
                                }} className="text-zinc-500 hover:text-red-500"><Trash2 size={14} /></button>
                              </div>
                            </div>
                            <div className="flex flex-col gap-0.5">
                              <div className="flex items-center gap-2 text-[11px] text-zinc-500 font-medium">
                                <User size={10} /> {c.username}
                              </div>
                              <div className="flex items-center gap-2 text-[11px] text-zinc-500 font-medium">
                                <Key size={10} /> {c.has_password ? "••••••••" : t("Using SSH key")}
                              </div>
                            </div>
                          </div>
                        ))
                      )}
                    </div>
                  </section>

                  <section>
                    <h3 className="text-[13px] font-bold text-zinc-400 mb-4 flex items-center gap-2">
                      <Key size={14} /> {t("SSH keys")}
                    </h3>
                    <div className="grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6 gap-2">
                      {sshKeys.length === 0 ? (
                        <div className="col-span-full py-10 text-center text-zinc-600 text-[14px] italic border border-dashed border-white/5 rounded-2xl">{t("No keys saved yet.")}</div>
                      ) : (
                        sshKeys.map((k: any) => (
                          <div key={k.id} className="bg-shade-16161a border border-white/5 rounded-xl p-3 group relative hover:border-primary/30 transition-all">
                            <div className="flex justify-between items-start mb-1">
                              <h4 className="text-[14px] font-bold text-zinc-100 truncate pr-10">{k.name}</h4>
                              <div className="flex items-center gap-2 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:group-has-[:focus-visible]:opacity-100 [@media(hover:none)]:!opacity-100 transition-opacity absolute right-3 top-3">
                                <button aria-label={t("Edit {name}", { name: k.name })} onClick={async () => {
                                  // Same pattern as credentials — pull the private key + passphrase
                                  // on demand instead of leaking them in the list response.
                                  let secrets: { private_key?: string|null; passphrase?: string|null } = {};
                                  if (k.has_private_key || k.has_passphrase) {
                                    try { secrets = await invoke<any>("reveal_ssh_key", { id: k.id }); }
                                    catch (e) { addLog(`REVEAL_KEY_FAILED: ${e}`, "error"); }
                                  }
                                  setEditKeyData({
                                    ...k,
                                    private_key: secrets.private_key || "",
                                    passphrase: secrets.passphrase || "",
                                  });
                                  setIsKeyPanelOpen(true);
                                }} className="text-zinc-500 hover:text-white"><Edit2 size={14} /></button>
                                <button aria-label={t("Delete {name}", { name: k.name })} onClick={async () => {
                                  const ok = await confirm({ title: t("Delete SSH key?"), message: t("“{name}” will be removed. This key cannot be recovered.", { name: k.name }), destructive: true });
                                  if (!ok) return;
                                  invoke("delete_ssh_key", { id: k.id }).then(() => { refreshSshKeys(); bumpSync(); }).catch((e) => addLog(`KEY_DELETE_ERROR: ${e}`, "error"));
                                }} className="text-zinc-500 hover:text-red-500"><Trash2 size={14} /></button>
                              </div>
                            </div>
                            <div className="flex flex-col gap-0.5">
                              <div className="flex items-center gap-2 text-[10px] text-zinc-500 font-mono truncate">
                                {k.public_key.substring(0, 24)}...
                              </div>
                              <div className="text-[10px] text-primary/50 font-medium">
                                {t("Private key")}
                              </div>
                            </div>
                          </div>
                        ))
                      )}
                    </div>
                  </section>
                </div>
              </div>
              )} /></ErrorBoundary>
            )}

            {/* Sessions live in an absolute layer that overlays the rest of
                `main` — that way each session's xterm stays mounted at its
                real measured size across tab switches, but doesn't take any
                layout space when the user navigates to notes / settings /
                etc. The previous `display:none` toggle caused a 0×0 →
                real-size reflow on every switch and corrupted the prompt
                with stacked fragments like `[root@local[root@local`. */}
            {(() => {
              // When the current view is a session and mergedSessionIds has
              // entries, tile the focused session and its merged partners
              // side-by-side inside the same canvas — the user's "put two
              // main tabs together as panes" request. Hidden sessions stay
              // mounted (absolute-positioned, opacity 0) so scrollback and
              // PTY state survive; visible ones are explicitly positioned
              // via left/width so the tile widths match the visible count
              // without triggering a display-mode flip that could reset
              // xterm layout.
              const viewIsSession = activeView.startsWith("session-") && sessions.some(s => s.id === activeView);
              // mergedSessionIds semantics: when non-empty it lists ALL
              // tiled panes (including the currently focused one) in
              // visual order. Visual order is deliberately independent
              // of activeView so that clicking a tile to focus it does
              // NOT slide the tile to position 0 — the user reported
              // the left pane "jumping to the other server" on focus
              // change and that reorder was the cause.
              const isTiled = viewIsSession
                && mergedSessionIds.length >= 2
                && mergedSessionIds.includes(activeView);
              const visibleIds = isTiled
                ? mergedSessionIds.filter(id => sessions.some(s => s.id === id))
                : (viewIsSession ? [activeView] : []);
              // Sessions stay mounted behind the other views (and behind each
              // other) so their terminals keep running: inert while hidden,
              // or Tab could land in a terminal nobody can see and send what
              // is typed next to its server.
              return (
                <div inert={viewIsSession ? undefined : ""} className={`${viewIsSession ? 'absolute inset-0' : 'out-of-view'} flex flex-col overflow-hidden`}>
                  <div className="flex-1 relative bg-black/40">
                    {sessions.map(sess => {
                      const idx = visibleIds.indexOf(sess.id);
                      const isVisible = idx >= 0;
                      const isFocused = activeView === sess.id;
                      const style: React.CSSProperties | undefined = isVisible
                        ? {
                            position: 'absolute',
                            top: 0,
                            bottom: 0,
                            left: `${(idx * 100) / visibleIds.length}%`,
                            width: `${100 / visibleIds.length}%`,
                          }
                        : undefined;
                      return (
                        <div
                          key={sess.id}
                          style={style}
                          inert={isVisible ? undefined : ""}
                          onMouseDownCapture={() => {
                            // Focus shift ONLY — tile positions live in
                            // mergedSessionIds and must stay stable across
                            // focus changes. Reordering here was the cause
                            // of the reported "left tile jumps to the other
                            // server when I click the right one" bug.
                            if (isTiled && !isFocused && isVisible) {
                              setActiveView(sess.id);
                            }
                          }}
                          // flex flex-col so SessionView's root `flex-1`
                          // actually fills the tile. Without this the tile
                          // has explicit position:absolute + top/bottom
                          // dimensions but SessionView's internal flex
                          // layout collapses to 0 height and the terminal
                          // + tool panels never draw.
                          className={`flex flex-col overflow-hidden ${
                            !isVisible
                              ? 'out-of-view'
                              : isTiled
                                ? `border ${isFocused ? 'border-primary/40 shadow-[inset_0_0_0_1px_rgba(var(--primary),0.15)]' : 'border-white/[0.05]'}`
                                : ''
                          }`}
                        >
                          {/* Merged (non-focused) tile header. Only the
                              focused pane keeps its full tab strip + tool
                              rail (via SessionView's default chrome);
                              merged panes get a slim 28-px header with
                              server name + a click-to-focus hint + a
                              detach X. Everything below that header is a
                              chromeless SessionView so it renders ONLY
                              the currently-active terminal without
                              stacking a second toolbar next to the
                              focused one. Vertical space wasted per
                              merged tile drops from ~48 px (full chrome)
                              to ~28 px (slim header). */}
                          {isVisible && isTiled && !isFocused && (
                            <div className="h-7 shrink-0 flex items-center gap-2 px-2 border-b border-white/5 bg-shade-111114 text-[10.5px]">
                              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                                (sessionStatuses[sess.id] ?? 'connecting') === 'connected' ? 'bg-emerald-400' :
                                (sessionStatuses[sess.id] ?? 'connecting') === 'connecting' ? 'bg-amber-400' :
                                (sessionStatuses[sess.id] ?? 'connecting') === 'idle' ? 'bg-zinc-500' :
                                'bg-rose-500'
                              }`} />
                              <span className="font-semibold text-zinc-200 truncate flex-1">
                                {tabLabel(sess)}
                              </span>
                              <button
                                onClick={(e) => {
                                  e.stopPropagation();
                                  const next = mergedSessionIds.filter(id => id !== sess.id);
                                  // Under 2 members isn't a split any more —
                                  // clear the list so the remaining pane
                                  // reverts to plain full-width single view.
                                  setMergedSessionIds(next.length < 2 ? [] : next);
                                }}
                                title={t("Remove this pane from the split view")}
                                className="h-5 w-5 rounded flex items-center justify-center text-zinc-500 hover:text-red-400 hover:bg-white/[0.05] transition-all"
                              >
                                <X size={11} />
                              </button>
                            </div>
                          )}
                          <ErrorBoundary
                            label={tabLabel(sess)}
                            // Closed as by its own close: the split, the Wall,
                            // broadcast and its status forget it too.
                            onReset={getCloseHandler(sess.id)}
                          >
                            {sess.local ? (
                              <LocalSessionView
                                session={sess}
                                displayName={tabLabel(sess)}
                                onClose={getCloseHandler(sess.id)}
                                onStatusChange={handleSessionStatus}
                                isActiveView={isFocused}
                                shown={isVisible && viewIsSession}
                                onSessionTitle={handleSessionTitle}
                              />
                            ) : sess.protocol === "rdp" ? (
                              <RdpSessionView
                                session={sess}
                                displayName={tabLabel(sess)}
                                onClose={getCloseHandler(sess.id)}
                                onStatusChange={handleSessionStatus}
                                isActiveView={isFocused}
                                shown={isVisible && viewIsSession}
                                onPromptChange={handlePromptChange}
                              />
                            ) : sess.protocol === "vnc" ? (
                              <VncSessionView
                                session={sess}
                                displayName={tabLabel(sess)}
                                onClose={getCloseHandler(sess.id)}
                                onStatusChange={handleSessionStatus}
                                isActiveView={isFocused}
                                shown={isVisible && viewIsSession}
                                onPromptChange={handlePromptChange}
                              />
                            ) : isFtp(sess.protocol) ? (
                              <FtpSessionView
                                session={sess}
                                profile={activeProfile}
                                displayName={tabLabel(sess)}
                                onClose={getCloseHandler(sess.id)}
                                onStatusChange={handleSessionStatus}
                                isActiveView={isFocused}
                                shown={isVisible && viewIsSession}
                                onPromptChange={handlePromptChange}
                              />
                            ) : sess.protocol === "telnet" || sess.protocol === "serial" ? (
                              <TelnetSessionView
                                session={sess}
                                displayName={tabLabel(sess)}
                                onClose={getCloseHandler(sess.id)}
                                onStatusChange={handleSessionStatus}
                                isActiveView={isFocused}
                                shown={isVisible && viewIsSession}
                                onPromptChange={handlePromptChange}
                                onSessionTitle={handleSessionTitle}
                              />
                            ) : (
                            <SessionView
                              session={sess}
                              profile={activeProfile}
                              displayName={tabLabel(sess)}
                              onClose={getCloseHandler(sess.id)}
                              addLog={addLog}
                              onStatusChange={handleSessionStatus}
                              onTerminalsChange={handleTerminalsChange}
                              onSessionTitle={handleSessionTitle}
                              chromeless={isVisible && isTiled && !isFocused}
                              isActiveView={isFocused}
                              shown={isVisible && viewIsSession}
                              onPromptChange={handlePromptChange}
                            />
                            )}
                          </ErrorBoundary>
                        </div>
                      );
                    })}
                  </div>
                </div>
              );
            })()}

            {/* Wall canvas — a grid of individual terminal tiles pinned
                from any session. Independent of the session-split
                canvas above; the two live side-by-side in `main` with
                only one visible at a time. Wall tiles mount their own
                TerminalView in attach-only mode so xterm scrollback +
                PTY ownership stay with the primary xterm in the
                session tab. */}
            {activeView === "wall" && (
              <div className="absolute inset-0 flex flex-col overflow-hidden bg-shade-0a0a0d">
                {/* Toolbar: cols and rows selectors + Add + Clear. Rows
                    default to as many as the tiles need; a number fits
                    that many on screen. On a narrow screen the selectors
                    scroll sideways. */}
                <div className="h-10 shrink-0 border-b border-white/5 bg-shade-111114 flex items-center gap-2 px-3">
                  <LayoutGrid size={12} className="text-primary/70 shrink-0" />
                  <span className="text-[11px] font-semibold text-zinc-400 shrink-0">
                    {wallItems.length > 0 ? t("Wall · {count}", { count: wallItems.length }) : t("Wall")}
                  </span>
                  <div className="flex-1 min-w-0 flex items-center gap-3 ml-2 overflow-x-auto no-scrollbar">
                    <div className="flex items-center gap-1 shrink-0" role="group" aria-label={t("Columns")}>
                      <span className="text-[11px] font-semibold text-zinc-500">{t("Cols")}</span>
                      {[1, 2, 3, 4, 5, 6].map(n => (
                        <button
                          key={n}
                          onClick={() => setWallCols(n)}
                          title={tn(n, "{count} column per row", "{count} columns per row")}
                          aria-pressed={wallCols === n}
                          className={`h-6 w-6 rounded flex items-center justify-center text-[10px] font-bold transition-all ${
                            wallCols === n
                              ? 'bg-primary/20 text-primary border border-primary/40'
                              : 'text-zinc-400 hover:bg-white/[0.06] border border-transparent'
                          }`}
                        >
                          {n}
                        </button>
                      ))}
                    </div>
                    <div className="flex items-center gap-1 shrink-0" role="group" aria-label={t("Rows")}>
                      <span className="text-[11px] font-semibold text-zinc-500">{t("Rows")}</span>
                      {[0, 1, 2, 3, 4].map(n => (
                        <button
                          key={n}
                          onClick={() => setWallRows(n)}
                          title={n === 0 ? t("As many rows as the tiles need") : tn(n, "{count} row on screen; more tiles scroll", "{count} rows on screen; more tiles scroll")}
                          aria-pressed={wallRows === n}
                          className={`h-6 ${n === 0 ? 'px-1.5' : 'w-6'} rounded flex items-center justify-center text-[10px] font-bold transition-all ${
                            wallRows === n
                              ? 'bg-primary/20 text-primary border border-primary/40'
                              : 'text-zinc-400 hover:bg-white/[0.06] border border-transparent'
                          }`}
                        >
                          {n === 0 ? t("Auto") : n}
                        </button>
                      ))}
                    </div>
                  </div>
                  <button
                    onClick={() => setWallPickerOpen(v => !v)}
                    title={t("Pick terminals to pin")}
                    className="px-3 py-1 bg-primary/15 hover:bg-primary/25 text-primary border border-primary/30 rounded-md text-[11px] font-semibold flex items-center gap-1.5"
                  >
                    <Plus size={11} /> {t("Add")}
                  </button>
                  {wallItems.length > 0 && (
                    <button
                      onClick={() => setWallItems([])}
                      title={t("Unpin everything (terminals stay open in their sessions)")}
                      className="px-3 py-1 bg-white/[0.04] hover:bg-rose-500/15 hover:text-rose-300 border border-white/10 rounded-md text-[11px] font-semibold text-zinc-400 flex items-center gap-1.5"
                    >
                      <X size={11} /> {t("Clear")}
                    </button>
                  )}
                </div>

                {/* Grid canvas. Empty state overlaid when nothing is
                    pinned so we don't just show a black rectangle to a
                    first-time visitor. */}
                <div ref={wallAreaRef} className="flex-1 relative bg-black/40 overflow-auto custom-scrollbar">
                  {wallItems.length === 0 ? (
                    <div className="absolute inset-0 flex flex-col items-center justify-center gap-4 text-center px-6 pointer-events-none">
                      <LayoutGrid size={40} className="text-zinc-600" />
                      <div className="text-zinc-400 text-[13px] max-w-md leading-relaxed">
                        {tx("The Wall is a pinboard for watching multiple {terminals} at once.", { terminals: <em>{t("terminals")}</em> })}<br/>
                        {tx("Right-click a session tab or use the {add} button above to pin any terminal from any server.", { add: <span className="text-primary font-semibold">{t("Add")}</span> })}
                      </div>
                    </div>
                  ) : (
                    <div
                      className="min-h-full grid gap-1.5 p-1.5"
                      style={{
                        gridTemplateColumns: `repeat(${wallCols}, minmax(0, 1fr))`,
                        gridAutoRows: wallRowHeight,
                      }}
                    >
                      {wallItems.map(item => {
                        const sess = sessions.find(s => s.id === item.sessionId);
                        if (!sess) return null;
                        const terms = sessionTerminals[item.sessionId] ?? [];
                        const term = terms.find(t => t.id === item.terminalId);
                        const st = sessionStatuses[item.sessionId] ?? 'connecting';
                        const dotTone =
                          st === 'connected'    ? 'bg-emerald-400' :
                          st === 'connecting'   ? 'bg-amber-400 animate-pulse-brief' :
                          st === 'idle'         ? 'bg-zinc-500' :
                                                  'bg-rose-500';
                        return (
                          <div
                            key={item.id}
                            className="flex flex-col overflow-hidden border border-white/10 rounded-md bg-shade-09090b shadow-[0_2px_10px_rgba(0,0,0,0.4)] hover:border-primary/30 transition-colors"
                          >
                            {/* Slim tile header — server + terminal
                                title, quick-jump into the session,
                                unpin. Terminal body below owns focus
                                so keystrokes go to xterm directly. */}
                            <div className="h-7 shrink-0 flex items-center gap-2 px-2 border-b border-white/5 bg-shade-141418 text-[10.5px] select-none">
                              <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotTone}`} />
                              <span className="font-semibold text-zinc-200 truncate">
                                {tabLabel(sess)}
                              </span>
                              <span className="text-zinc-600">·</span>
                              <span className="text-zinc-400 truncate flex-1">
                                {term?.title ?? item.terminalId}
                              </span>
                              <button
                                onClick={() => setActiveView(sess.id)}
                                title={t("Open this session in its own tab")}
                                className="h-5 w-5 rounded flex items-center justify-center text-zinc-500 hover:text-primary hover:bg-white/[0.05] transition-all"
                              >
                                <TerminalSquare size={11} />
                              </button>
                              <button
                                onClick={() => unpinTerminalFromWall(item.terminalId)}
                                title={t("Unpin from Wall")}
                                className="h-5 w-5 rounded flex items-center justify-center text-zinc-500 hover:text-red-400 hover:bg-white/[0.05] transition-all"
                              >
                                <PinOff size={11} />
                              </button>
                            </div>
                            {/* Attach-only TerminalView: hitches onto
                                the same PTY as the session's primary
                                xterm without owning the lifecycle, so
                                closing the Wall or unpinning doesn't
                                drop the session. */}
                            {sessionStatuses[item.sessionId] === 'connected' ? (
                              <div className="flex-1 min-h-0 relative">
                                <ErrorBoundary label={tabLabel(sess)}>
                                  <TerminalView
                                    sessionId={item.sessionId}
                                    terminalId={item.terminalId}
                                    attachOnly
                                    disabled={false}
                                    isActive={true}
                                    serverId={sess.serverId}
                                    serverName={sess.serverName}
                                  />
                                </ErrorBoundary>
                              </div>
                            ) : (
                              <div className="flex-1 flex items-center justify-center text-zinc-500 text-[11.5px] font-medium">
                                {t("Session {status}", { status: t(SESSION_STATUS[st] ?? st) })}
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>

                {/* Wall picker popover — 2-level session → terminal
                    tree so users can precisely pick which shells to
                    pin. Ticking a terminal pins; unticking unpins.
                    Session rows aren't selectable themselves; they
                    only group their terminals visually. */}
                {wallPickerOpen && (
                  <>
                    <div className="fixed inset-0 z-[65]" onClick={() => setWallPickerOpen(false)} />
                    <div className="absolute top-12 right-3 z-[66] w-80 max-h-[70vh] bg-shade-15151a border border-white/10 rounded-xl shadow-2xl p-2 flex flex-col">
                      <div className="px-2 pb-2 flex items-center justify-between shrink-0">
                        <span className="text-[11px] font-semibold text-zinc-500">
                          {t("Pin terminals")}
                        </span>
                        <button aria-label={t("Close")}
                          onClick={() => setWallPickerOpen(false)}
                          className="h-5 w-5 rounded flex items-center justify-center text-zinc-500 hover:text-white hover:bg-white/[0.05]"
                        >
                          <X size={11} />
                        </button>
                      </div>
                      {sessions.length === 0 ? (
                        <div className="px-2 py-6 text-center text-zinc-500 text-[11px]">
                          {t("No open sessions yet.")}
                        </div>
                      ) : (
                        <div className="overflow-y-auto custom-scrollbar space-y-1 pr-1">
                          {orderedSessions.map(s => {
                            const terms = sessionTerminals[s.id] ?? [];
                            const st = sessionStatuses[s.id] ?? 'connecting';
                            return (
                              <div key={s.id} className="rounded bg-white/[0.02] border border-white/5">
                                <div className="flex items-center gap-2 px-2 py-1.5 border-b border-white/5">
                                  <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                                    st === 'connected' ? 'bg-emerald-400' :
                                    st === 'connecting' ? 'bg-amber-400' :
                                    st === 'idle' ? 'bg-zinc-500' :
                                    'bg-rose-500'
                                  }`} />
                                  <span className="text-[11px] font-bold text-zinc-200 truncate flex-1">
                                    {tabLabel(s)}
                                  </span>
                                  <span className="text-[11px] text-zinc-500">
                                    {tn(terms.length, "{count} term", "{count} terms")}
                                  </span>
                                </div>
                                {terms.length === 0 ? (
                                  <div className="px-3 py-2 text-[10px] text-zinc-500 italic">
                                    {t("Session not yet ready.")}
                                  </div>
                                ) : (
                                  <div className="p-1 space-y-0.5">
                                    {terms.map(t => {
                                      const checked = wallHasTerminal(t.id);
                                      return (
                                        <label
                                          key={t.id}
                                          className={`flex items-center gap-2 px-2 py-1.5 rounded cursor-pointer ${
                                            checked ? 'bg-primary/10' : 'hover:bg-white/[0.04]'
                                          }`}
                                        >
                                          <input
                                            type="checkbox"
                                            className="accent-primary shrink-0"
                                            checked={checked}
                                            onChange={() => {
                                              if (checked) unpinTerminalFromWall(t.id);
                                              else pinTerminalToWall(s.id, t.id);
                                            }}
                                          />
                                          <TerminalSquare size={11} className="text-zinc-500 shrink-0" />
                                          <span className="text-[11px] text-zinc-200 truncate flex-1">
                                            {t.title}
                                          </span>
                                        </label>
                                      );
                                    })}
                                  </div>
                                )}
                              </div>
                            );
                          })}
                        </div>
                      )}
                    </div>
                  </>
                )}
              </div>
            )}

            {/* Library = Commands + Notes merged.
                Commands and Notes used to be two distinct rails; both are
                per-profile lists of small text blobs stored inside the
                encrypted vault, and the only real difference is
                "runnable snippet vs freeform text". A single tab with an
                internal segmented control gives us the sidebar slot back
                on narrow viewports and puts both lists under one search
                box. The sub-tab state (`libraryTab`) is kept at the parent
                so it survives navigation elsewhere and back. */}
            {activeView === "library" && <ErrorBoundary label={t("Library")}><Guarded render={() => {
              const q = libraryQuery.trim().toLowerCase();
              const filteredCommands = q
                ? commands.filter(c =>
                    (c.title || "").toLowerCase().includes(q) ||
                    (c.content || "").toLowerCase().includes(q) ||
                    (c.tags || "").toLowerCase().includes(q))
                : commands;
              const filteredNotes = q
                ? notes.filter(n =>
                    (n.title || "").toLowerCase().includes(q) ||
                    (n.body || "").toLowerCase().includes(q))
                : notes;
              const filteredScriptCount = q
                ? libraryScripts.filter(s =>
                    (s.title || "").toLowerCase().includes(q) ||
                    (s.body || "").toLowerCase().includes(q)).length
                : libraryScripts.length;
              const onCommandsTab = libraryTab === "commands";
              const onNotesTab = libraryTab === "notes";
              const onScriptsTab = libraryTab === "scripts";
              const addLabel = onCommandsTab ? t("Add command") : onNotesTab ? t("Add note") : t("Add script");
              const openAdd = () => {
                if (onScriptsTab) {
                  void libraryScriptsRef.current?.beginAdd();
                } else if (onCommandsTab) {
                  // Into the folder that is open.
                  const tags = (libraryFolder && commandFolders(commands).byKey.get(libraryFolder)?.path) || "";
                  setEditCommandData({ id: null, title: "", content: "", scope: null, is_secret: false, tags });
                  setIsCommandPanelOpen(true);
                } else {
                  setEditNoteData({ id: null, title: "", body: "" });
                  setIsNotePanelOpen(true);
                }
              };
              return (
                <div className="flex-1 flex flex-col p-4 sm:p-8 space-y-5 sm:space-y-6 animate-in overflow-y-auto custom-scrollbar">
                  <header className="flex flex-col gap-3 border-b border-zinc-700 pb-5 sm:pb-6 shrink-0">
                    <div className="flex flex-col sm:flex-row sm:justify-between sm:items-center gap-3">
                      <div className="min-w-0">
                        <h2 className="text-[18px] sm:text-[22px] font-bold text-white tracking-tight flex items-center gap-2">
                          {t("Library")}
                          <span
                            title={t("All entries are AES-256-GCM encrypted inside the current profile vault.")}
                            className="inline-flex items-center gap-1 h-5 px-1.5 rounded-full bg-emerald-500/10 border border-emerald-500/30 text-[9px] font-bold uppercase tracking-wider text-emerald-300"
                          >
                            <Shield size={9} /> {t("Vault-locked")}
                          </span>
                        </h2>
                        <p className="hidden sm:block text-[13px] text-zinc-400">
                          {t("Reusable snippets and freeform notes — encrypted with your profile key.")}
                        </p>
                      </div>
                      <div className="flex gap-2 items-center sm:shrink-0">
                        <div className="relative min-w-0">
                          <Search size={13} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-zinc-500 pointer-events-none" />
                          <input
                            type="text"
                            value={libraryQuery}
                            onChange={(e) => setLibraryQuery(e.target.value)}
                            placeholder={t("Search title or content…")}
                            className="h-9 pl-7 pr-3 w-44 sm:w-56 max-w-full bg-black/40 border border-white/10 rounded-xl text-[12px] text-zinc-200 placeholder:text-zinc-600 outline-none focus:border-primary/40"
                          />
                        </div>
                        <button
                          onClick={openAdd}
                          title={addLabel}
                          className="shrink-0 whitespace-nowrap h-9 px-3 sm:px-4 bg-primary text-black text-[12px] sm:text-[13px] font-bold rounded-xl shadow-lg shadow-primary/20 flex items-center gap-1.5 transition-all hover:brightness-110 self-start sm:self-auto"
                        >
                          <Plus size={14} /> {addLabel}
                        </button>
                      </div>
                    </div>
                    {/* Segmented control — Commands vs Notes. Counts sit
                        inside each pill so switching contexts is a single
                        glance. */}
                    <div className="flex items-center gap-1 self-start bg-black/30 border border-white/5 rounded-xl p-0.5">
                      <button
                        onClick={() => setLibraryTab("commands")}
                        className={`h-8 px-3 rounded-lg text-[12px] font-semibold transition-all flex items-center gap-1.5 ${
                          onCommandsTab
                            ? "bg-primary/15 text-primary shadow-inner"
                            : "text-zinc-400 hover:text-zinc-100"
                        }`}
                      >
                        <TerminalSquare size={12} /> {t("Commands")}
                        <span className={`text-[9px] font-bold ${onCommandsTab ? "text-primary/70" : "text-zinc-600"}`}>
                          {filteredCommands.length}
                        </span>
                      </button>
                      <button
                        onClick={() => setLibraryTab("notes")}
                        className={`h-8 px-3 rounded-lg text-[12px] font-semibold transition-all flex items-center gap-1.5 ${
                          onNotesTab
                            ? "bg-primary/15 text-primary shadow-inner"
                            : "text-zinc-400 hover:text-zinc-100"
                        }`}
                      >
                        <StickyNote size={12} /> {t("Notes")}
                        <span className={`text-[9px] font-bold ${onNotesTab ? "text-primary/70" : "text-zinc-600"}`}>
                          {filteredNotes.length}
                        </span>
                      </button>
                      <button
                        onClick={() => setLibraryTab("scripts")}
                        className={`h-8 px-3 rounded-lg text-[12px] font-semibold transition-all flex items-center gap-1.5 ${
                          onScriptsTab
                            ? "bg-primary/15 text-primary shadow-inner"
                            : "text-zinc-400 hover:text-zinc-100"
                        }`}
                      >
                        <FileCode2 size={12} /> {t("Scripts")}
                        <span className={`text-[9px] font-bold ${onScriptsTab ? "text-primary/70" : "text-zinc-600"}`}>
                          {filteredScriptCount}
                        </span>
                      </button>
                    </div>
                  </header>

                  {onCommandsTab ? (
                    <LibraryCommands
                      commands={commands}
                      search={libraryQuery}
                      folder={libraryFolder}
                      onFolder={setLibraryFolder}
                      unfolded={libraryUnfolded}
                      onUnfolded={setLibraryUnfolded}
                      servers={servers}
                      serverFolders={folders}
                      onEdit={(cmd) => {
                        setEditCommandData({ id: cmd.id, title: cmd.title, content: cmd.content, scope: parseCommandScope(cmd.scope), is_secret: !!cmd.is_secret, tags: cmd.tags || "" });
                        setIsCommandPanelOpen(true);
                      }}
                      onDelete={async (cmd) => {
                        const ok = await confirm({ title: t("Delete command?"), message: t("“{name}” will be removed.", { name: cmd.title }), destructive: true });
                        if (!ok) return;
                        invoke("delete_command", { id: cmd.id }).then(() => { refreshCommands(); bumpSync(); }).catch((e) => addLog(`COMMAND_DELETE_ERROR: ${e}`, "error"));
                      }}
                      onChanged={async () => { await refreshCommands(); bumpSync(); }}
                    />
                  ) : onScriptsTab ? (
                    <div className="max-w-3xl w-full space-y-2 pb-10">
                      <ScriptsTab ref={libraryScriptsRef} search={q} onList={setLibraryScripts} onChanged={bumpSync} reloadKey={scriptsReload} />
                    </div>
                  ) : (
                    <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4 pb-10">
                      {filteredNotes.length === 0 ? (
                        <div className="col-span-full py-12 text-center text-zinc-500 text-[14px] italic border border-dashed border-white/10 rounded-2xl">
                          {q ? t('No notes match "{query}".', { query: libraryQuery }) : t("No notes yet.")}
                        </div>
                      ) : (
                        filteredNotes.map(n => (
                          <div key={n.id} className="bg-shade-16161a border border-white/5 rounded-2xl p-4 flex flex-col group relative overflow-hidden shadow-inner h-[170px]">
                            <div className="flex justify-between items-start mb-2 gap-2">
                              <h3 className="text-[15px] font-bold text-primary tracking-tight truncate flex-1">{n.title || t("Untitled")}</h3>
                              <div className="flex items-center gap-2 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:group-has-[:focus-visible]:opacity-100 [@media(hover:none)]:!opacity-100 transition-opacity shrink-0">
                                <button aria-label={t("Edit {name}", { name: n.title || t("Untitled") })} onClick={() => { setEditNoteData({ id: n.id, title: n.title || "", body: n.body || "" }); setIsNotePanelOpen(true); }} className="text-zinc-500 hover:text-white transition-colors"><Edit2 size={14} /></button>
                                <button aria-label={t("Delete {name}", { name: n.title || t("Untitled") })} onClick={async () => {
                                  const ok = await confirm({ title: t("Delete note?"), message: t("“{name}” will be removed.", { name: n.title || t("Untitled") }), destructive: true });
                                  if (!ok) return;
                                  invoke("delete_note", { id: n.id }).then(() => { refreshNotes(); bumpSync(); }).catch((e) => addLog(`NOTE_DELETE_ERROR: ${e}`, "error"));
                                }} className="text-zinc-500 hover:text-red-500 transition-colors"><Trash2 size={14} /></button>
                              </div>
                            </div>
                            <div className="bg-black/30 rounded-xl p-3 border border-white/5 flex-1 relative group-hover:border-primary/20 transition-colors overflow-hidden cursor-pointer"
                                 onClick={() => { setEditNoteData({ id: n.id, title: n.title || "", body: n.body || "" }); setIsNotePanelOpen(true); }}>
                              <pre className="text-[12px] text-zinc-400 whitespace-pre-wrap leading-relaxed line-clamp-4 font-sans">{n.body}</pre>
                            </div>
                          </div>
                        ))
                      )}
                    </div>
                  )}
                </div>
              );
            }} /></ErrorBoundary>}

            {/* Monitor is mounted permanently and just CSS-hidden when not
                active. Unmounting would tear down the sample/history ring
                buffers, the per-node event listeners, and the 1s tick — so
                switching tabs felt like monitoring "stopped". Keeping it
                mounted preserves the live data; the backend pollers were
                always running, only the UI side was losing state. */}
            <div className={`flex-1 flex flex-col overflow-hidden ${activeView === "monitor" ? "" : "hidden"}`}>
              <ErrorBoundary label={t("Monitor")}>
                <MonitoringPanel servers={servers} refreshServers={refreshServers} addLog={addLog} active={activeView === "monitor"} />
              </ErrorBoundary>
            </div>

            {/* The AI page stays mounted too: a reply that is still coming in
                keeps its Channel and its place while another view is open. */}
            <div className={`flex-1 flex flex-col overflow-hidden ${activeView === "ai" ? "" : "hidden"}`}>
              <ErrorBoundary label="AI">
                <AiPage active={activeView === "ai"} openSessions={aiSessions} serverNames={aiServerNames} />
              </ErrorBoundary>
            </div>

            {/* The Agents page (desktop) stays mounted as well: it hears a new
                request while another view is open, and the rail counts it. */}
            {!IS_MOBILE && (
              <div className={`flex-1 flex flex-col overflow-hidden ${activeView === "agents" ? "" : "hidden"}`}>
                <ErrorBoundary label="Agents">
                  <AgentsPanel
                    active={activeView === "agents"}
                    servers={servers}
                    openSessions={aiSessions}
                    serverNames={aiServerNames}
                    onOpenServer={openServerForAgent}
                    onOpenSettings={() => setActiveView("settings")}
                    onState={onAgentsState}
                  />
                </ErrorBoundary>
              </div>
            )}

            {/* Compare workspace — pick any subset of open sessions and
                tile their currently-visible terminals in one canvas.
                Uses BroadcastContext.sessionTerminalMap to look up which
                of each session's tabs is the "current" one; a tile just
                re-mounts a TerminalView pointing at that (sessionId,
                terminalId) pair. Since the source SessionView also stays
                mounted, both instances stay in sync via the shared
                `terminal-output-<id>` events — closing a tile doesn't
                tear the terminal down, it just detaches this view.

                Layout: `grid-cols-N` for up to 4 tiles (1/2/2/2), then
                `grid-cols-3` for 5-9, then `grid-cols-4` for 10+. Rows
                fill down; each tile stretches equally so the user
                doesn't have to fiddle with dividers to compare row
                lengths — the whole point of compare mode is uniform
                side-by-side. */}
            {activeView === "logs" && (
              <ErrorBoundary label={t("Activity")}><Guarded render={() => (
              <div className="flex-1 flex flex-col p-3 sm:p-8 space-y-3 sm:space-y-6 animate-in overflow-hidden">
                <header className="flex flex-col sm:flex-row sm:justify-between sm:items-center gap-2 sm:gap-3 border-b border-zinc-700 pb-3 sm:pb-6 shrink-0">
                  <div className="flex items-center gap-2 min-w-0">
                    <button
                      onClick={() => setActiveView("settings")}
                      className="h-8 w-8 sm:hidden flex items-center justify-center rounded-lg text-zinc-400 hover:text-white hover:bg-white/5 transition-all shrink-0"
                      title={t("Back to Settings")}
                    >
                      <ChevronLeft size={18} />
                    </button>
                    <div className="min-w-0">
                      <h2 className="text-[16px] sm:text-[22px] font-bold text-white tracking-tight">{t("Activity")}</h2>
                      <p className="hidden sm:block text-[13px] text-zinc-400">{t("What the app has been doing.")}</p>
                    </div>
                  </div>
                  <div className="flex items-center gap-2 self-end sm:self-auto">
                    <button
                      onClick={() => setActiveView("settings")}
                      className="hidden sm:flex h-9 px-3 bg-white/[0.04] text-zinc-300 text-[12px] font-bold rounded-xl border border-white/5 hover:bg-white/10 hover:text-white transition-all items-center gap-1.5"
                    >
                      <ChevronLeft size={14} /> {t("Settings")}
                    </button>
                    <button onClick={async () => {
                      const ok = await confirm({ title: t("Clear activity log?"), message: t("All entries will be discarded."), destructive: true });
                      if (!ok) return;
                      setLogs([]);
                    }} className="h-8 sm:h-9 px-2.5 sm:px-4 bg-zinc-900 text-zinc-200 text-[11px] sm:text-[13px] font-bold rounded-xl border border-white/5 hover:bg-red-500/20 hover:text-red-400 hover:border-primary/50 transition-all flex items-center gap-1.5">
                      <Trash2 size={13} /> {t("Clear")}
                    </button>
                  </div>
                </header>

                <div className="flex-1 overflow-y-auto custom-scrollbar bg-black/50 rounded-xl sm:rounded-2xl border border-white/5 p-2 sm:p-4 space-y-0.5 sm:space-y-1 shadow-inner select-text cursor-text">
                  {logs.length === 0 ? (
                    <div className="h-full flex items-center justify-center text-zinc-600 text-[12px] sm:text-[14px] font-mono italic">
                      {t("Nothing yet.")}
                    </div>
                  ) : (
                    [...logs].reverse().map((log) => (
                      <div
                        key={(log as any).id ?? `${log.time}-${log.msg}`}
                        className="flex flex-col sm:flex-row sm:items-start sm:gap-3 text-[10px] sm:text-[12px] font-mono group hover:bg-white/5 p-1 rounded-md transition-colors"
                      >
                        <div className="flex items-baseline gap-2 sm:gap-3 sm:shrink-0">
                          <span className="text-zinc-600 sm:w-20 shrink-0">{log.time}</span>
                          <span className={`sm:w-24 shrink-0 font-bold uppercase ${log.type === 'error' ? 'text-red-500' : log.type === 'success' ? 'text-primary' : log.type === 'warn' ? 'text-amber-500' : 'text-sky-300'}`}>
                            [{log.type}]
                          </span>
                        </div>
                        <span className="text-zinc-300 break-all sm:flex-1">{log.msg}</span>
                      </div>
                    ))
                  )}
                </div>
              </div>
              )} /></ErrorBoundary>
            )}

          </main>
        </div>
        </Suspense>
      )}

      {workspaceIn && (
      <ErrorBoundary overlay label={t("Server form")} onReset={() => { setIsPanelOpen(false); setFormError(""); }}>
      <AddNodePanel
        isOpen={isPanelOpen} onClose={() => { setIsPanelOpen(false); setFormError(""); }}
        newNode={newNode} setNewNode={setNewNode}
        isEditMode={!!newNode.id}
        onSave={async () => {
          if (newNode.protocol === "serial" && (!newNode.name || !newNode.host?.trim())) {
            setFormError(t("Name and Serial port are required."));
            addLog(t("Name and Serial port are required."), "error");
            return;
          }
          if (!newNode.name?.trim() || !newNode.host?.trim()) {
            setFormError(t("Name and Host are required."));
            addLog(t("Name and Host are required."), "error");
            return;
          }
          if (newNode.authType === "vault" && !newNode.credentialId) {
            setFormError(t("Please pick a saved login."));
            addLog(t("Please pick a saved login."), "error");
            return;
          }
          if ((newNode.protocol ?? "ssh") === "ssh" && newNode.authType === "custom_key" && !newNode.keyId) {
            setFormError(t("Please pick an SSH key."));
            addLog(t("Please pick an SSH key."), "error");
            return;
          }
          // An RDP server's RD Gateway (#475): an address the backend takes, and
          // not together with an SSH server to go through.
          if (newNode.protocol === "rdp" && (newNode.rdpGateway || "").trim()) {
            const problem = rdpGatewayProblem(newNode.rdpGateway)
              ? t("The RD Gateway's address should be a host name or address, and a port if it isn't 443.")
              : newNode.jumpHostId ? t("Go through an SSH server or an RD Gateway, not both.") : null;
            if (problem) {
              setFormError(problem);
              addLog(problem, "error");
              return;
            }
          }
          // Save writes every field of the form back. What someone else, or a
          // panel of this server's tab, changed while it was open would go.
          if (newNode.id && newNode.loaded) {
            const now = (await invoke<any[]>("get_servers").catch(() => null))?.find((s) => s.id === newNode.id);
            if (now && !sameServerFields(now, newNode.loaded)) {
              const ok = await confirm({
                title: t("Save over a newer change?"),
                message: t("\"{name}\" was changed while this form was open. Saving puts everything back to what the form shows. To see the change, close the form without saving and open it again.", { name: now.name }),
                okLabel: t("Save anyway"),
                cancelLabel: t("Keep editing"),
                safeDefault: true,
              });
              if (!ok) return;
            }
          }
          try {
            // Identity fields are only meaningful for inline (custom_*) modes;
            // in vault mode the credential owns username/password/key and we
            // send nulls so the DB row matches reality. The backend's
            // `normalize_server_identity` enforces this again on the server
            // side as a belt-and-suspenders guarantee.
            const isInline = newNode.authType === "custom_pass" || newNode.authType === "custom_key" || newNode.authType === "agent";
            // An RDP (issue #3), telnet (#179) or VNC server has a host,
            // port, login (its own or a saved one) and maybe an SSH server to
            // go through; nothing that runs over SSH (forwards, mirrors,
            // autostart, a proxy, a key). Its saved password is kept: an RDP
            // server's for the built-in client and Remote Desktop Connection, a
            // telnet server's for the terminal's password button, a VNC
            // server's for its login.
            const isRdp = newNode.protocol === "rdp";
            const isTelnet = newNode.protocol === "telnet";
            const isVnc = newNode.protocol === "vnc";
            // A serial port of this computer (#451): its name as the host,
            // a login typed in the terminal (its password for the key
            // button), no network port.
            const isSerial = newNode.protocol === "serial";
            // An FTP server: the same, its saved password for its login.
            const ftpServer = isFtp(newNode.protocol);
            const payload = isRdp || isTelnet || isVnc || isSerial || ftpServer ? {
              name: newNode.name,
              host: newNode.host.trim(),
              port: isSerial ? SERIAL_ROW_PORT : newNode.port,
              username: isInline && !isVnc ? (newNode.username?.trim() || null) : null,
              password: newNode.authType === "custom_pass" ? (newNode.password || null) : null,
              credentialId: (newNode.authType === "vault" && newNode.credentialId) ? parseInt(newNode.credentialId) : null,
              folderId: newNode.folderId ? parseInt(newNode.folderId) : null,
              // An FTP server can go through a proxy, as an SSH one can.
              proxyType: ftpServer ? (newNode.proxyType || "none") : "none",
              proxyHost: ftpServer ? (newNode.proxyHost || "") : "",
              proxyPort: ftpServer ? (newNode.proxyPort || 1080) : 1080,
              tunnels: [],
              authType: newNode.authType === "vault" ? "vault" : "custom_pass",
              keyId: null,
              autostart: false,
              // An FTP server keeps its mirrors (they work over FTP too).
              mirrors: ftpServer ? (newNode.mirrors || []) : [],
              color: newNode.color ?? null,
              preservePassword: !!newNode.id && !newNode.password_dirty,
            } : {
              name: newNode.name,
              host: newNode.host.trim(),
              port: newNode.port,
              // A blank username stays blank: the connection asks for it
              // ("Login as", issue #54).
              username: isInline ? (newNode.username?.trim() || null) : null,
              password: newNode.authType === "custom_pass" ? (newNode.password || null) : null,
              credentialId: (newNode.authType === "vault" && newNode.credentialId) ? parseInt(newNode.credentialId) : null,
              folderId: newNode.folderId ? parseInt(newNode.folderId) : null,
              proxyType: newNode.proxyType || "none",
              proxyHost: newNode.proxyHost || "",
              proxyPort: newNode.proxyPort || 1080,
              // A forward's name is kept trimmed and a blank one not at all,
              // as the Ports panel keeps it; "stopped" only when it is.
              tunnels: (newNode.tunnels || []).map(({ name, stopped, ...t }: any) => ({
                ...t,
                ...(typeof name === "string" && name.trim() ? { name: name.trim() } : {}),
                ...(stopped ? { stopped: true } : {}),
              })),
              authType: newNode.authType,
              keyId: newNode.authType === "custom_key" && newNode.keyId ? parseInt(newNode.keyId) : null,
              autostart: !!newNode.autostart,
              mirrors: newNode.mirrors || [],
              color: newNode.color ?? null,
              // Edit-mode + untouched password field = ask the backend to
              // keep the existing column. Otherwise the bind below sends
              // whatever's in the field (including empty / null) which
              // would overwrite the DB value.
              preservePassword: !!newNode.id && !newNode.password_dirty,
            };
            // These writes share one save, at the end: each writes the whole vault.
            const action = newNode.id
              ? invoke<void>("edit_server", { id: newNode.id, ...payload, persist: false }).then(() => newNode.id!)
              : invoke<number>("add_server", { ...payload, persist: false });

            const savedId = await action;
            // Notes live on the server row but go through their own command
            // (set_server_notes) so we don't have to thread a long-text field
            // through every add/edit_server signature. Empty string is valid
            // — clears any previous note.
            try {
              await invoke("set_server_notes", { id: savedId, notes: newNode.notes || "", persist: false });
            } catch (e) {
              addLog(`SAVE_NOTES_FAILED: ${e}`, "error");
            }
            // Same separate-write pattern for the on-connect commands.
            try {
              await invoke("set_server_run_on_connect", { id: savedId, value: newNode.runOnConnect || "", every: !!newNode.runOnConnectEvery, persist: false });
            } catch (e) {
              addLog(`SAVE_RUN_ON_CONNECT_FAILED: ${e}`, "error");
            }
            // The network card on this device (kept apart from the synced row).
            try {
              await writeServerNetworkCard(savedId, newNode.networkCard ?? null, false);
            } catch (e) {
              addLog(`SAVE_NETWORK_CARD_FAILED: ${e}`, "error");
            }
            // ProxyJump target — same separate-write pattern. Empty string
            // means "no jump host" → store NULL.
            try {
              await invoke("set_server_jump_host", { id: savedId, value: newNode.jumpHostId ? parseInt(newNode.jumpHostId) : null, persist: false });
            } catch (e) {
              addLog(`SAVE_JUMP_HOST_FAILED: ${e}`, "error");
            }
            // At startup: open the tab without connecting, for any kind of
            // server (util/startupChoice; autostart went with the rest above).
            try {
              const sshServer = !isRdp && !isTelnet && !isVnc && !isSerial && !ftpServer;
              await invoke("set_server_auto_open", { id: savedId, value: startupChoice(newNode, sshServer) === "open", persist: false });
            } catch (e) {
              addLog(`SAVE_AUTO_OPEN_FAILED: ${e}`, "error");
            }
            // SSH, RDP, telnet, VNC or FTP: the same separate-write pattern.
            try {
              await invoke("set_server_protocol", { id: savedId, value: isRdp ? "rdp" : isTelnet ? "telnet" : isVnc ? "vnc" : isSerial ? "serial" : ftpServer ? newNode.protocol : null, persist: false });
            } catch (e) {
              addLog(`SAVE_PROTOCOL_FAILED: ${e}`, "error");
            }
            // A serial port's line settings (synced with it): the same
            // separate write. Another kind keeps the defaults (NULL).
            try {
              await invoke("set_server_serial", { id: savedId, value: isSerial ? (newNode.serial || DEFAULT_SERIAL) : DEFAULT_SERIAL, persist: false });
            } catch (e) {
              addLog(`SAVE_SERIAL_FAILED: ${e}`, "error");
            }
            // Its glyph in the lists (util/nodeIcons): the same separate
            // write. NULL means the one its kind of connection gives it.
            try {
              await invoke("set_server_icon", { id: savedId, value: newNode.icon || null, persist: false });
            } catch (e) {
              addLog(`SAVE_ICON_FAILED: ${e}`, "error");
            }
            // Where its files open (#463): an SSH or FTP server's.
            const hasFiles = !isRdp && !isTelnet && !isVnc && !isSerial;
            try {
              await invoke("set_server_start_dir", { id: savedId, value: hasFiles ? newNode.startDir || null : null, persist: false });
            } catch (e) {
              addLog(`SAVE_START_FOLDER_FAILED: ${e}`, "error");
            }
            // An RDP server's RD Gateway (#475); none for anything else.
            const gateway = isRdp ? (newNode.rdpGateway || "").trim() : "";
            try {
              await invoke("set_server_rdp_gateway", {
                id: savedId,
                address: gateway || null,
                credentialId: gateway && newNode.rdpGatewayLogin ? Number(newNode.rdpGatewayLogin) : null,
                persist: false,
              });
            } catch (e) {
              addLog(`SAVE_RDP_GATEWAY_FAILED: ${e}`, "error");
            }
            await invoke("persist_vault");
            // An RDP server's options are this device's own, kept by its sync
            // id (a new server has one once it's saved).
            if (isRdp) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                // Moved here by the user, not by someone else in a shared
                // profile: what it shares goes with it.
                const before = servers.find((s) => s.id === newNode.id);
                const moved = !!before && (before.host !== newNode.host || Number(before.port) !== Number(newNode.port));
                const options = newNode.rdpOptions || DEFAULT_RDP_OPTIONS;
                if (uuid) writeRdpOptions(uuid, moved ? { ...options, sharedFor: "" } : options);
              } catch (e) {
                addLog(`SAVE_RDP_OPTIONS_FAILED: ${e}`, "error");
              }
            }
            // An SSH server's keepalives and reconnecting: the same, this device's own.
            if (!isRdp && !isVnc && !isTelnet && !isSerial) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                if (uuid) writeSessionKeep(uuid, newNode.sessionKeep || DEFAULT_SESSION_KEEP);
              } catch (e) {
                addLog(`SAVE_SESSION_KEEP_FAILED: ${e}`, "error");
              }
            }
            // Where its files open on this computer: the same, this device's own.
            if (hasFiles && !IS_MOBILE) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                if (uuid) writeStartFolderHere(uuid, newNode.startDirHere || "");
              } catch (e) {
                addLog(`SAVE_START_FOLDER_FAILED: ${e}`, "error");
              }
            }
            // A serial port's name on this computer (#479): this device's own; none for anything else.
            // Android has USB adapters; an iPhone has no ports (its form has no field for it).
            if (!IS_IOS) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                if (uuid) writeSerialPortHere(uuid, isSerial ? newNode.serialPortHere || "" : "");
              } catch (e) {
                addLog(`SAVE_SERIAL_PORT_FAILED: ${e}`, "error");
              }
            }
            // An SSH or telnet server's session log: the same, this device's own.
            if (!isRdp && !isVnc && !ftpServer) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                if (uuid) writeServerLogChoice(uuid, (newNode.logChoice || "default") as LogChoice);
              } catch (e) {
                addLog(`SAVE_SESSION_LOG_FAILED: ${e}`, "error");
              }
            }
            // A VNC server's speed and quality: the same, this device's own.
            if (isVnc) {
              try {
                const uuid = (await invoke<any[]>("get_servers")).find((s) => s.id === savedId)?.uuid;
                if (uuid) writeVncOptions(uuid, newNode.vncOptions || DEFAULT_VNC_OPTIONS);
              } catch (e) {
                addLog(`SAVE_VNC_OPTIONS_FAILED: ${e}`, "error");
              }
            }
            setIsPanelOpen(false);
            setFormError("");
            refreshServers();
            bumpSync();
            // A tab open on this server shows its new name (Edit server is in
            // the tab's own menu). A tab given a name of its own keeps it. Its
            // files, when they haven't opened yet, open where the server says now.
            if (newNode.id) {
              const name = newNode.name;
              const startDir = hasFiles ? (newNode.startDir || "").trim() : "";
              setSessions(prev => prev.some(s => s.serverId === savedId && (s.serverName !== name || (s.startDir || "") !== startDir))
                ? prev.map(s => (s.serverId === savedId ? { ...s, serverName: name, startDir } : s))
                : prev);
              // And a tab in a window of its own, there.
              for (const d of Object.values(detachedRef.current)) {
                if (d.session.serverId !== savedId || d.session.serverName === name) continue;
                updateDetached(prev => (prev[d.label] ? { ...prev, [d.label]: { ...prev[d.label], session: { ...prev[d.label].session, serverName: name } } } : prev));
                void emitTo(d.label, TAB_RENAMED, { label: d.label, serverName: name }).catch(() => {});
              }
            }
            // If we just edited a node whose session is live, re-apply its saved
            // forwarding rules now so a changed/added tunnel comes up without a
            // manual reconnect. The backend cleared the stale tunnel cache when
            // the rules changed, so this re-seeds from the freshly-saved DB rules
            // (idempotent + a no-op when nothing forwarding-related changed).
            // A tab in a window of its own counts too.
            if (newNode.id && (sessionStatuses[`session-${savedId}`] ?? detachedTabOf(`session-${savedId}`)?.status) === "connected") {
              invoke("restart_session_tunnels", { sessionId: `session-${savedId}`, serverId: savedId }).catch(() => {});
            }
            addLog(newNode.id ? t("Node updated successfully.") : t("Node added successfully."), "success");
          } catch (e) {
            setFormError(t("Failed to save: {error}", { error: String(e) }));
            addLog(`SAVE_ERROR: ${e}`, "error");
          }
        }}
        formError={formError}
        credentials={credentials} sshKeys={sshKeys} refreshSshKeys={refreshSshKeys} folders={folders} refreshFolders={refreshFolders}
        refreshServers={refreshServers}
        servers={servers}
        isMobile={isMobile}
      />
      </ErrorBoundary>
      )}

      {workspaceIn && (
      <ErrorBoundary overlay label={t("Quick connect")} onReset={() => setIsQuickConnectOpen(false)}>
        <QuickConnectModal
          isOpen={isQuickConnectOpen}
          toMembers={quickToMembers}
          onClose={() => setIsQuickConnectOpen(false)}
          onConnect={openQuickConnect}
        />
      </ErrorBoundary>
      )}


      {/* The slide-overs stay mounted while closed (to slide out): inert
          then, so Tab can't reach their fields. */}
      <ErrorBoundary overlay label={t("Command form")} onReset={() => setIsCommandPanelOpen(false)}><Guarded render={() => (
      <div inert={isCommandPanelOpen ? undefined : ""} className={`fixed inset-0 z-50 transition-all duration-500 flex justify-end ${isCommandPanelOpen ? 'bg-black/80 backdrop-blur-sm' : 'opacity-0 pointer-events-none'}`} {...commandForm.backdropProps}>
        <div ref={commandPanelRef} tabIndex={-1} className={`w-full max-w-[400px] bg-shade-09090b border-l border-white/5 shadow-2xl transition-all duration-500 h-full flex flex-col outline-none ${isCommandPanelOpen ? 'translate-x-0' : 'translate-x-full'}`} onClick={(e) => e.stopPropagation()}>
          <div className="flex justify-between items-center p-6 border-b border-white/5 shrink-0">
            <h2 className="text-[15px] font-bold text-white tracking-tight flex items-center gap-2">
              <TerminalSquare size={18} className="text-primary" />
              {editCommandData.id ? t("Edit command") : t("New command")}
            </h2>
            <button aria-label={t("Close")} onClick={() => void commandForm.requestClose()} className="w-7 h-7 flex items-center justify-center text-zinc-500 hover:text-white bg-black border border-white/5 hover:bg-white/10 rounded-full transition-all">
              <X size={16} />
            </button>
          </div>
          <div className="p-6 flex-1 overflow-y-auto space-y-6">
            <FormError message={formError} active={isCommandPanelOpen} />
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Title")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("e.g. Update packages")} value={editCommandData.title} onChange={e => setEditCommandData({ ...editCommandData, title: e.target.value })} />
            </div>
            {/* Standard vs Secret: a secret's
                content is masked in the Library (eye toggle to reveal). */}
            <div className="grid grid-cols-2 gap-2">
              <button
                type="button"
                aria-pressed={!editCommandData.is_secret}
                onClick={() => setEditCommandData({ ...editCommandData, is_secret: false })}
                className={`h-10 rounded-lg border text-[12px] font-bold flex items-center justify-center gap-1.5 transition-all ${!editCommandData.is_secret ? "bg-primary/15 text-primary border-primary/40" : "bg-black border-white/10 text-zinc-400 hover:text-white"}`}
              >
                {t("Standard")}
              </button>
              <button
                type="button"
                aria-pressed={editCommandData.is_secret}
                onClick={() => setEditCommandData({ ...editCommandData, is_secret: true })}
                className={`h-10 rounded-lg border text-[12px] font-bold flex items-center justify-center gap-1.5 transition-all ${editCommandData.is_secret ? "bg-amber-500/15 text-amber-300 border-amber-500/40" : "bg-black border-white/10 text-zinc-400 hover:text-white"}`}
                title={t("Secret commands are masked in the list")}
              >
                <Lock size={13} /> {t("Secret")}
              </button>
            </div>
            <div className="space-y-1.5 flex-1 flex flex-col h-64">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{editCommandData.is_secret ? t("Secret command") : t("Command")}</label>
              {editCommandData.is_secret ? (
                <SecretTextarea
                  // A new secret starts readable so the user can see what
                  // they type; an existing one starts masked. The key
                  // remounts the field when switching commands so the
                  // default applies per command, not per panel open.
                  key={editCommandData.id ?? "new"}
                  defaultShow={editCommandData.id === null}
                  value={editCommandData.content}
                  onChange={(v) => setEditCommandData({ ...editCommandData, content: v })}
                  placeholder={t("Secret command — it runs in the shell and stays in its history")}
                  className="w-full flex-1 bg-black rounded-lg p-3 text-[13px] text-zinc-300 font-mono border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner custom-scrollbar resize-none"
                />
              ) : (
                <textarea className="w-full flex-1 bg-black rounded-lg p-3 text-[13px] text-zinc-300 font-mono border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner custom-scrollbar resize-none" placeholder="sudo apt update && sudo apt upgrade -y" value={editCommandData.content} onChange={e => setEditCommandData({ ...editCommandData, content: e.target.value })} />
              )}
              <p className="text-[11px] text-zinc-500 ml-1 leading-snug">{t("{example} asks for a value when you run or paste the command. The text after the colon is the default and can be left out.", { example: VARIABLE_EXAMPLE })}</p>
            </div>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Tags")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("docker, sysadmin, ubuntu, maintenance")} value={editCommandData.tags} onChange={e => setEditCommandData({ ...editCommandData, tags: e.target.value })} />
              <p className="text-[11px] text-zinc-500 ml-1 leading-snug">{t("Each tag is a folder in the Library. Use / for a folder inside another: WordPress/Plugins")}</p>
            </div>
            {/* Remounted per command opened, so it starts from that command's choice. */}
            <CommandScopePicker
              key={`${isCommandPanelOpen}-${editCommandData.id ?? "new"}`}
              scope={editCommandData.scope}
              onChange={(scope) => setEditCommandData((d) => ({ ...d, scope }))}
              servers={servers}
              folders={folders}
            />
          </div>
          <div className="p-6 border-t border-white/5 shrink-0">
            <button
              onClick={() => void commandForm.save()}
              className="w-full h-10 bg-primary text-black font-bold rounded-lg text-[13px] tracking-tight hover:brightness-110 transition-all active:scale-[0.98] shadow-[0_0_15px_rgba(var(--primary),0.2)] flex items-center justify-center gap-2"
            >
              {t("Save")}
            </button>
          </div>
        </div>
      </div>
      )} /></ErrorBoundary>

      <ErrorBoundary overlay label={t("Note form")} onReset={() => setIsNotePanelOpen(false)}><Guarded render={() => (
      <div inert={isNotePanelOpen ? undefined : ""} className={`fixed inset-0 z-50 transition-all duration-500 flex justify-end ${isNotePanelOpen ? 'bg-black/80 backdrop-blur-sm' : 'opacity-0 pointer-events-none'}`} {...noteForm.backdropProps}>
        <div ref={notePanelRef} tabIndex={-1} className={`w-full max-w-[480px] bg-shade-09090b border-l border-white/5 shadow-2xl transition-all duration-500 h-full flex flex-col outline-none ${isNotePanelOpen ? 'translate-x-0' : 'translate-x-full'}`} onClick={(e) => e.stopPropagation()}>
          <div className="flex justify-between items-center p-6 border-b border-white/5 shrink-0">
            <h2 className="text-[15px] font-bold text-white tracking-tight flex items-center gap-2">
              <StickyNote size={18} className="text-primary" />
              {editNoteData.id ? t("Edit note") : t("New note")}
            </h2>
            <button aria-label={t("Close")} onClick={() => void noteForm.requestClose()} className="w-7 h-7 flex items-center justify-center text-zinc-500 hover:text-white bg-black border border-white/5 hover:bg-white/10 rounded-full transition-all">
              <X size={16} />
            </button>
          </div>
          <div className="p-6 flex-1 overflow-y-auto space-y-6 flex flex-col">
            <FormError message={formError} active={isNotePanelOpen} />
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Title")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("e.g. Production credentials reminder")} value={editNoteData.title} onChange={e => setEditNoteData({ ...editNoteData, title: e.target.value })} />
            </div>
            <div className="space-y-1.5 flex-1 flex flex-col min-h-[240px]">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Content")}</label>
              <textarea className="w-full flex-1 bg-black rounded-lg p-3 text-[13px] text-zinc-300 border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner custom-scrollbar resize-none leading-relaxed" placeholder={t("Write anything — markdown, paths, secrets you'd otherwise forget…")} value={editNoteData.body} onChange={e => setEditNoteData({ ...editNoteData, body: e.target.value })} />
            </div>
          </div>
          <div className="p-6 border-t border-white/5 shrink-0">
            <button
              onClick={() => void noteForm.save()}
              className="w-full h-10 bg-primary text-black font-bold rounded-lg text-[13px] tracking-tight hover:brightness-110 transition-all active:scale-[0.98] shadow-[0_0_15px_rgba(var(--primary),0.2)] flex items-center justify-center gap-2"
            >
              {t("Save")}
            </button>
          </div>
        </div>
      </div>
      )} /></ErrorBoundary>

      <ErrorBoundary overlay label={t("Login form")} onReset={() => setIsCredPanelOpen(false)}><Guarded render={() => (
      <div inert={isCredPanelOpen ? undefined : ""} className={`fixed inset-0 z-50 transition-all duration-500 flex justify-end ${isCredPanelOpen ? 'bg-black/80 backdrop-blur-sm' : 'opacity-0 pointer-events-none'}`} {...credForm.backdropProps}>
        <div ref={credPanelRef} tabIndex={-1} className={`w-full max-w-[400px] bg-shade-09090b border-l border-white/5 shadow-2xl transition-all duration-500 h-full flex flex-col outline-none ${isCredPanelOpen ? 'translate-x-0' : 'translate-x-full'}`} onClick={(e) => e.stopPropagation()}>
          <div className="flex justify-between items-center p-6 border-b border-white/5 shrink-0">
            <h2 className="text-[15px] font-bold text-white tracking-tight flex items-center gap-2">
              <Shield size={18} className="text-primary" />
              {editCredData.id ? t("Edit login") : t("New login")}
            </h2>
            <button aria-label={t("Close")} onClick={() => void credForm.requestClose()} className="w-7 h-7 flex items-center justify-center text-zinc-500 hover:text-white bg-black border border-white/5 hover:bg-white/10 rounded-full transition-all">
              <X size={16} />
            </button>
          </div>
          <div className="p-6 flex-1 overflow-y-auto space-y-6">
            <FormError message={formError} active={isCredPanelOpen} />
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Name")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("e.g. Work server")} value={editCredData.name} onChange={e => setEditCredData({ ...editCredData, name: e.target.value })} />
            </div>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Username")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("Ask when connecting")} value={editCredData.username} onChange={e => setEditCredData({ ...editCredData, username: e.target.value })} />
            </div>
            <div className="space-y-4 pt-2">
              <div className="flex justify-between items-center">
                <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Sign in with")}</label>
                <select
                  className="bg-transparent text-[12px] font-bold text-primary outline-none cursor-pointer"
                  value={editCredData.auth_type || "password"}
                  onChange={e => setEditCredData({ ...editCredData, auth_type: e.target.value })}
                >
                  <option value="password" className="bg-shade-121215 text-primary">{t("Password")}</option>
                  <option value="key" className="bg-shade-121215 text-primary">{t("SSH key")}</option>
                </select>
              </div>
            </div>
            {editCredData.auth_type === "key" ? (
              <div className="space-y-1.5 animate-in fade-in">
                <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Pick a key")}</label>
                <select
                  className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-zinc-300 border border-white/10 outline-none focus:border-primary/50 transition-all shadow-inner"
                  value={editCredData.key_id?.toString() || ""}
                  onChange={e => setEditCredData({ ...editCredData, key_id: e.target.value ? parseInt(e.target.value) : null })}
                >
                  <option value="" className="bg-black text-zinc-500">{t("-- Pick a key --")}</option>
                  {sshKeys?.map((k: any) => (
                    <option key={k.id} value={k.id.toString()} className="bg-black text-white">{k.name}</option>
                  ))}
                </select>
              </div>
            ) : (
              <div className="space-y-1.5 animate-in fade-in">
                <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Password")}</label>
                <PasswordField
                  value={editCredData.password || ""}
                  onChange={(v) => setEditCredData({ ...editCredData, password: v })}
                  className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner"
                />
                <p className="text-[11px] text-zinc-500 ml-1">{t("Leave empty to be asked when connecting.")}</p>
              </div>
            )}
          </div>
          <div className="p-6 border-t border-white/5 shrink-0">
            <button
              onClick={() => void credForm.save()}
              className="w-full h-10 bg-primary text-black font-bold rounded-lg text-[13px] tracking-tight hover:brightness-110 transition-all active:scale-[0.98] flex items-center justify-center gap-2"
            >
              {t("Save")}
            </button>
          </div>
        </div>
      </div>
      )} /></ErrorBoundary>

      <ErrorBoundary overlay label={t("Key form")} onReset={() => setIsKeyPanelOpen(false)}><Guarded render={() => (
      <div inert={isKeyPanelOpen ? undefined : ""} className={`fixed inset-0 z-50 transition-all duration-500 flex justify-end ${isKeyPanelOpen ? 'bg-black/80 backdrop-blur-sm' : 'opacity-0 pointer-events-none'}`} {...keyForm.backdropProps}>
        <div ref={keyPanelRef} tabIndex={-1} className={`w-full max-w-[450px] bg-shade-09090b border-l border-white/5 shadow-2xl transition-all duration-500 h-full flex flex-col outline-none ${isKeyPanelOpen ? 'translate-x-0' : 'translate-x-full'}`} onClick={(e) => e.stopPropagation()}>
          <div className="flex justify-between items-center p-6 border-b border-white/5 shrink-0">
            <h2 className="text-[15px] font-bold text-white tracking-tight flex items-center gap-2">
              <Key size={18} className="text-primary" />
              {editKeyData.id ? t("Edit SSH key") : t("New SSH key")}
            </h2>
            <button aria-label={t("Close")} onClick={() => void keyForm.requestClose()} className="w-7 h-7 flex items-center justify-center text-zinc-500 hover:text-white bg-black border border-white/5 hover:bg-white/10 rounded-full transition-all">
              <X size={16} />
            </button>
          </div>
          <div className="p-6 flex-1 overflow-y-auto space-y-6">
            <FormError message={formError} active={isKeyPanelOpen} />
            {/* Reading the key out of ~/.ssh beats making the user cat it in a
                terminal and paste two multi-line blobs. Fields are filled in
                rather than saved outright — the name is a guess from the
                filename, and a passphrase-protected key still needs its
                passphrase, so the user reviews before saving. */}
            <button
              type="button"
              onClick={async () => {
                setFormError("");
                try {
                  const path = await invoke<string | null>("pick_ssh_key_file");
                  if (!path) return;
                  const loaded = await invoke<{
                    suggested_name: string;
                    private_key: string;
                    public_key: string;
                    encrypted: boolean;
                  }>("read_ssh_key_file", { path });
                  setEditKeyData({
                    ...editKeyData,
                    name: editKeyData.name || loaded.suggested_name,
                    public_key: loaded.public_key,
                    private_key: loaded.private_key,
                  });
                  addLog(
                    loaded.encrypted
                      ? t("Key loaded — it's passphrase-protected. Fill in the passphrase below, or leave it empty to be asked when connecting.")
                      : t("Key loaded from file."),
                    loaded.encrypted ? "info" : "success",
                  );
                } catch (e) {
                  setFormError(t("Couldn't read that key file: {error}", { error: String(e) }));
                  addLog(`KEY_FILE_READ_ERROR: ${e}`, "error");
                }
              }}
              className="w-full h-9 flex items-center justify-center gap-2 text-[12px] font-bold text-primary bg-primary/10 border border-primary/30 hover:bg-primary/20 rounded-lg transition-all"
            >
              <Key size={13} />
              {t("Load from a key file")}
            </button>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Name")}</label>
              <input type="text" className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner" placeholder={t("e.g. My laptop key")} value={editKeyData.name} onChange={e => setEditKeyData({ ...editKeyData, name: e.target.value })} />
            </div>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Public key")}</label>
              <textarea className="w-full h-24 bg-black rounded-lg p-3 text-[13px] text-zinc-400 font-mono border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner custom-scrollbar resize-none" placeholder="ssh-ed25519 ..." value={editKeyData.public_key} onChange={e => setEditKeyData({ ...editKeyData, public_key: e.target.value })} />
            </div>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Private key")}</label>
              <textarea className="w-full h-32 bg-black rounded-lg p-3 text-[13px] text-zinc-400 font-mono border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner custom-scrollbar resize-none" placeholder="-----BEGIN OPENSSH PRIVATE KEY-----" value={editKeyData.private_key} onChange={e => setEditKeyData({ ...editKeyData, private_key: e.target.value })} />
            </div>
            <div className="space-y-1.5">
              <label className="text-[12px] font-bold text-zinc-400 ml-1">{t("Passphrase (if any)")}</label>
              <PasswordField
                value={editKeyData.passphrase || ""}
                onChange={(v) => setEditKeyData({ ...editKeyData, passphrase: v })}
                className="w-full h-10 bg-black rounded-lg px-3 text-[13px] text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-zinc-900/50 transition-all shadow-inner"
              />
              <p className="text-[11px] text-zinc-500 ml-1">{t("For an encrypted key, leave empty to be asked when connecting.")}</p>
            </div>
          </div>
          <div className="p-6 border-t border-white/5 shrink-0">
            <button
              onClick={() => void keyForm.save()}
              className="w-full h-10 bg-primary text-black font-bold rounded-lg text-[13px] tracking-tight hover:brightness-110 transition-all active:scale-[0.98] flex items-center justify-center gap-2"
            >
              {t("Save")}
            </button>
          </div>
        </div>
      </div>
      )} /></ErrorBoundary>
      {windowNote}
      {/* A tab on its way into a window of its own, or back from one. */}
      {dropHint && <div aria-hidden className="fixed inset-0 z-[89] pointer-events-none ring-2 ring-inset ring-primary/50" />}
      {(dropHint || (tabOut && draggingTab)) && (
        <div role="status" className="fixed top-12 left-1/2 -translate-x-1/2 z-[90] pointer-events-none">
          <span className="block px-3 py-1.5 rounded-md text-[12px] border bg-shade-121a24 border-primary/30 text-zinc-100 shadow-xl">
            {dropHint ? t("Release to put the tab back") : t("Release to open in a new window")}
          </span>
        </div>
      )}
    </div>
  );
}

export default DesktopApp;
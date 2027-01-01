import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Terminal } from '@xterm/xterm';
import { disposeTerminal } from '../util/xtermDispose';
import { terminalRenderer } from '../util/terminalRenderer';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon, ISearchOptions } from '@xterm/addon-search';
import { Unicode11Addon } from '@xterm/addon-unicode11';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import '@xterm/xterm/css/xterm.css';
import { ClipboardPaste, Copy, KeyRound, TextSelect } from 'lucide-react';
import { useIsNarrow } from '../hooks/useViewport';
import { MobileKeyBar, ModifiersState, ModKey, SpecialKey } from './MobileKeyBar';
import { takesPasteAsBlock, useBroadcast } from '../ui/broadcast';
import HistorySearchOverlay from './HistorySearchOverlay';
import { DEFAULT_FONT_STACK, fontFamilyCss, keepInPinchRange, pinchFontSize, readFontFamily, readFontSize, requestFontSize } from '../util/terminalFont';
import { readScrollback } from '../util/terminalScrollback';
import { TERMINAL_CLEAR, TERMINAL_PASTE, clearTerminal, withoutPasteControls, type TerminalPaste } from '../util/pasteText';
import { TERMINAL_READ, TERMINAL_READ_REPLY, type TerminalRead, type TerminalReadReply } from '../util/terminalRead';
import { READABLE_CONTRAST, readBoldBright, readMinContrast, readScheme } from '../util/terminalTheme';
import { readUseLocalShell } from '../util/terminalShell';
import { sessionLogRequest } from '../util/sessionLog';
import { holdTerminalInput, writeTerminal } from '../util/terminalWrite';
import { attachMacImeGuard } from '../util/xtermInput';
import { readUseSshAgent } from '../util/sshAgent';
import { readSendKeepalives } from '../util/sessionKeep';
import { IS_MOBILE, IS_ANDROID, IS_IOS, IS_MAC } from '../util/platform';
import {
  TERMINAL_SHORTCUTS, comboOf, isWebviewEditKey, leftToWebview, matchClick, matchShortcut, reachesTerminal,
  shortcutFor, type Combo, type ShortcutAction,
} from '../util/shortcuts';
import { lastInputWasTouch } from '../util/lastInput';
import { allText, cellCount, isBefore, ordered, wordAt, type Cell, type CellRange } from '../util/touchSelect';
import { hardwareKeyboardAttached } from '../util/hardwareKeyboard';
import { useConfirm } from '../ui/confirm';
import { parseOsc1337, parseOsc7, type ShellFolder } from '../util/shellFolder';
import { titleReporter, type TitleReporter } from '../util/terminalTitle';
import { readCloseOnExit } from '../util/closeOnExit';
import { tn, useT } from '../i18n';
import { readClipboardText, copyText } from '../util/clipboard';
import { copyFromServer, osc52Copies, parseOsc52, readServerCopy, takeServerCopyHint } from '../util/osc52';
import { exportTerminal, holdTerminalOutput, isLeaving, markLeaving, releaseTerminalOutput, takeArrival, type TermSnapshot } from '../util/detach';

// Does the recent remote OUTPUT look like a no-echo password / passphrase
// prompt? Used to skip command-history capture so typed secrets (sudo, su,
// mysql -p, ssh/gpg passphrase) aren't persisted into searchable history. At a
// no-echo prompt the output still ENDS with the prompt text because the user's
// keystrokes were never echoed back, or with a star for each (sudo's
// pwfeedback) and "\b \b" for each one taken back. We strip ANSI colour/OSC
// sequences first and only match when the prompt is the trailing content. What
// it asks for may come with a colon of its own ("Password for
// 'https://me@example.com': "), and in the server's language.
const ASKS_FOR_SECRET = new RegExp(
  "(?:pass ?word|pass ?phrase|passcode|verification code|one-time|\\b(?:pin|otp|secret|token)\\b"
  + "|passwor[dt]|kennwort|mot de passe|phrase (?:de passe|secrète)|contraseña|frase de contraseña|senha|parola|wachtwoord|lösenord|adgangskode"
  + "|passord|salasana|has[łl]o|heslo|jelszó|şifre|пароль|密[码碼]|口令|パスワード|パスフレーズ|암호|비밀번호|पासवर्ड|كلمة (?:السر|المرور)|گذرواژه|رمز عبور|סיסמה|mật khẩu)"
  + "[^\\n]*[:：]$",
  "i",
);
const plainOutput = (out: string): string => out
  .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "") // OSC …BEL/ST
  .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")          // CSI …final
  .replace(/[\r\n]+/g, "\n");
const looksLikePasswordPrompt = (out: string): boolean => {
  const clean = plainOutput(out);
  // Back to the prompt itself, past whatever stands for the typed keys: a
  // corrected password leaves several characters for each of its own.
  let end = clean.length;
  while (end > 0 && /[\s*\x08]/.test(clean[end - 1])) end--;
  return ASKS_FOR_SECRET.test(clean.slice(Math.max(0, end - 160), end));
};
// Does the output end with `typed`? Then the server showed it, and it is no
// secret, whatever the words in it: "scp token.json web1:" reads like a prompt.
const echoed = (out: string, typed: string): boolean =>
  typed.trim() !== "" && plainOutput(out).trimEnd().endsWith(typed.trim());
// Is there a prompt with nothing typed at it yet, for a saved password to go to?
const awaitsPassword = (out: string, typed: string): boolean =>
  looksLikePasswordPrompt(out) && !/[*\x08]\s*$/.test(plainOutput(out)) && !echoed(out, typed);

// What the terminal says by itself, not what was typed: its answers to a
// program's questions (device attributes, status, cursor position, a mode, a
// colour, a setting) and its focus and mouse reports. They belong to that one
// program, so a broadcast doesn't copy them: elsewhere they arrive as typed
// text. F3 with a modifier looks like a cursor position (ESC [ 1 ; 2 R), so
// that key stays on its own server too.
const TERMINAL_REPLY = /^\x1b(?:\[[?>]?[0-9;]*[cnRt]|\[\??[0-9;]*\$y|\[[IO]|\[<[0-9;]+[Mm]|\][0-9]+;[^\x07\x1b]*(?:\x07|\x1b\\)|P[01]\$r[^\x1b]*\x1b\\)$/;
// What a program turns on to hear from the terminal: mouse reports (9, 1000,
// 1002, 1003, and their encodings 1005, 1006, 1015, 1016), focus reports (1004)
// and pastes marked as such (2004). A reconnect turns them off: the program that
// asked for them is gone, the new shell would take the reports for typed text,
// and with 2004 left on a paste of several lines isn't asked about. A program
// that wants them turns them on again (bash 5.1 and later, and zsh, do 2004 at
// each prompt).
const RESET_INPUT_MODES = '\x1b[?9;1000;1002;1003;1004;1005;1006;1015;1016;2004l';

// The characters Ctrl turns into ^_ (0x1F), the undo key of emacs, zsh and
// readline (#296). xterm only does this for "_", and not on a layout where "_"
// sits on a digit key. Native terminals go further: X11's rule gives ^_ for
// Ctrl+/, and PuTTY for Ctrl+- and Ctrl+/. By character: a layout where one of
// them takes Shift or sits on another non-letter key gets the same, except that
// the \ key without Shift stays ^\ (see attachCustomKeyEventHandler).
const isUnderscoreKey = (key: string) => key === "-" || key === "/" || key === "_";

// Once a terminal's shell has ended, the keys for these work without Shift as
// well: Ctrl+W closes it then, as it closes a browser's tab (see runShortcut).
const WITHOUT_SHIFT_ONCE_ENDED: readonly ShortcutAction[] = ['closeTerminal', 'newTerminal'];
const FIND: readonly ShortcutAction[] = ['find'];

// Shared search options — highlight all matches in yellow, the active
// match in orange. `decorations` uses the marker overlay so the highlight
// survives scrollback and repaints (the addon's built-in selection-based
// mode would clobber the user's own selection every keystroke). The
// overview-ruler fields are required by @xterm/addon-search
// but we don't render an overview ruler (no `overviewRulerLane` on the
// terminal), so their values are cosmetic — mirror the match colors so
// they'd still read sensibly if a ruler were ever enabled.
const SEARCH_OPTIONS: ISearchOptions = {
  caseSensitive: false,
  decorations: {
    matchBackground: '#facc15',
    matchBorder: '#facc15',
    matchOverviewRuler: '#facc15',
    activeMatchBackground: '#f97316',
    activeMatchBorder: '#f97316',
    activeMatchColorOverviewRuler: '#f97316',
  },
};

// State machine for the modifier stickies on the mobile key bar.
// off → armed → locked → off (cycled by repeated taps).
const cycleMod = (s: "off" | "armed" | "locked"): "off" | "armed" | "locked" =>
  s === "off" ? "armed" : s === "armed" ? "locked" : "off";

// A terminal can be shown in two places, its session tab and a Wall tile, but
// its PTY has one size (#174). A Wall tile only exists while the Wall is on
// screen, so while one is open it sets the size; the session tab, hidden
// behind it, sends nothing. When the tile goes away the tab gives the PTY its
// own size back. ptySizes remembers what each PTY was last
// given, so the same size isn't sent twice.
const ptySizes = new Map<string, { cols: number; rows: number }>();
const wallTiles = new Map<string, number>();
const sendPtySize = (terminalId: string, cols: number, rows: number) => {
  const last = ptySizes.get(terminalId);
  if (last && last.cols === cols && last.rows === rows) return;
  ptySizes.set(terminalId, { cols, rows });
  invoke('resize_terminal', { terminalId, cols, rows }).catch(() => {});
};
// Once the PTY is (re)opened: the backend drops resizes while a shell is
// starting, so the size is sent again, the open Wall tile's if there is one.
const resendPtySize = (terminalId: string, cols: number, rows: number) => {
  const size = (wallTiles.get(terminalId) ?? 0) > 0 ? ptySizes.get(terminalId) ?? { cols, rows } : { cols, rows };
  ptySizes.delete(terminalId);
  sendPtySize(terminalId, size.cols, size.rows);
};
const WALL_TILE_CLOSED = 'submarine-wall-tile-closed';
// The view each terminal's shell is opened for; a Wall tile opens none. A shell
// done opening after its view has gone (the terminal or its tab was closed
// meanwhile) is closed again: nobody would see it, and with its tab gone it
// would keep the connection up. Not when a newer view has the terminal by then:
// a server tab closed and opened again has the same first terminal.
const shellViews = new Map<string, object>();
// What @xterm/addon-serialize leaves out of a terminal's state, for a move to
// another window: the scroll region, the mouse report format and a hidden
// cursor, which full-screen programs set. From xterm's private fields; when
// they aren't there, the program puts things right at its next full redraw.
const MOUSE_ENCODINGS: Record<string, string> = { SGR: '1006', SGR_PIXELS: '1016' };
const unserializedModes = (term: Terminal): string => {
  try {
    const core = (term as any)._core;
    let out = '';
    const top = core?.buffers?.active?.scrollTop;
    const bottom = core?.buffers?.active?.scrollBottom;
    if (typeof top === 'number' && typeof bottom === 'number' && (top !== 0 || bottom !== term.rows - 1)) {
      // Setting the region moves the cursor home: it goes back after.
      const cursor = term.buffer.active;
      const row = cursor.cursorY + 1 - (term.modes.originMode ? top : 0);
      out += `\x1b[${top + 1};${bottom + 1}r\x1b[${row};${Math.min(cursor.cursorX, term.cols - 1) + 1}H`;
    }
    const encoding = MOUSE_ENCODINGS[String(core?.coreMouseService?.activeEncoding)];
    if (encoding) out += `\x1b[?${encoding}h`;
    if (core?.coreService?.isCursorHidden) out += '\x1b[?25l';
    return out;
  } catch {
    return '';
  }
};
// How long a terminal's size must hold before its PTY gets it. A layout
// change passes through sizes for a few frames: the narrow and the wide
// layout swap at 640 px (the terminal is 2 columns wide for a frame) and
// panels animate their width. The shell redraws its prompt for every size
// it is given, so each of those left the screen garbled and the cursor out
// of place.
const PTY_SIZE_SETTLE_MS = 150;
// How often a terminal tells the backend what it drew of the output, while
// output comes in. The backend hands it no more than it draws (Outflow in
// ssh_manager.rs), so a flood waits there, bounded, not in this page.
const DRAWN_REPORT_MS = 50;
// How long a hint toast stays: long enough to read a sentence.
const HINT_TOAST_MS = 8000;
// The end of the output that the password-prompt check looks at.
const PROMPT_TAIL = 2048;
// xterm parses a write in one go and only looks at the clock (12 ms, then the
// page gets a turn) between writes. What a write costs goes with its control
// sequences, not its bytes: 256 KiB of text is a moment, and handing it over
// whole keeps a flood's pace (in small pieces a busy page spends its turns
// drawing, and Ctrl+C took 40 s to show on a slowed one, not 5). The same bytes
// of control sequences would hold the page, every tab with it, for seconds, so
// past a few of those they go in pieces of WRITE_PIECE.
const WRITE_PIECE = 16 * 1024;
const WRITE_WHOLE_SEQUENCES = 256;

// Output as bytes: straight from base64 where the web view can, which makes
// none of the big strings a flood left behind for the garbage collector.
const fromBase64 = (Uint8Array as unknown as { fromBase64?: (s: string) => Uint8Array }).fromBase64?.bind(Uint8Array);
const decodeOutput = (b64: string): Uint8Array => {
  if (fromBase64) return fromBase64(b64);
  const bin = atob(b64);
  const data = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) data[i] = bin.charCodeAt(i);
  return data;
};
// `data` in order, whole or in pieces of WRITE_PIECE at most (the same memory,
// no copy). A character or a sequence cut in two is fine: xterm picks up where
// it was. Counted is what opens a sequence with work in it: ESC [, ESC ] and
// ESC P, and their one-character forms in UTF-8. A lone ESC isn't: binary junk
// has one every 256 bytes that opens nothing, and in pieces it took twice as long.
const opensSequence = (a: number, b: number) =>
  (a === 0x1b && (b === 0x5b || b === 0x5d || b === 0x50)) ||
  (a === 0xc2 && (b === 0x9b || b === 0x9d || b === 0x90));
const writePieces = (data: Uint8Array): Uint8Array[] => {
  let sequences = 0;
  for (let i = 0; i + 1 < data.length && sequences <= WRITE_WHOLE_SEQUENCES; i++) {
    if (opensSequence(data[i], data[i + 1])) sequences++;
  }
  if (sequences <= WRITE_WHOLE_SEQUENCES) return [data];
  const pieces: Uint8Array[] = [];
  for (let at = 0; at < data.length; at += WRITE_PIECE) pieces.push(data.subarray(at, at + WRITE_PIECE));
  return pieces;
};

// How long the cursor goes on blinking after the last key, click or focus.
const CURSOR_BLINK_IDLE_MS = 10_000;
// At the shell, a key starts a blink again that a program stopped, though not
// more often than this (see markUsed).
const BLINK_RESTART_MS = 1_000;
// Selecting text by touch (#324): a finger held this long without moving is a
// long press (Android's own wait is 400 to 500 ms), and it may drift this far
// and still be a long press or a tap. A finger dragging the selection past the
// top or bottom row scrolls a line this often.
const LONG_PRESS_MS = 500;
const TOUCH_SLOP_PX = 10;
const SELECT_SCROLL_MS = 60;

/** Where the touch selection's bar and handles go, in the pane (see longPress). */
type TouchUi = {
  /** The bar: x is its middle, y its bottom edge, or its top edge when below. */
  menu: { x: number; y: number; below: boolean };
  /** A selection is on: its handles, Copy and Select all show. Without one the bar only has Paste. */
  copy: boolean;
  /** Under the first cell's left edge and the last cell's right edge; null off the screen. */
  start: TouchHandleAt | null;
  end: TouchHandleAt | null;
};
/** A handle's corner; flip: it hangs to the other side, as it would leave the pane. */
type TouchHandleAt = { x: number; y: number; flip: boolean };
type TouchHandle = 'start' | 'end';
/** How far a handle's 40 px box reaches past its corner, to the left (start) or the right (end). */
const TOUCH_HANDLE_REACH = 28;
const TOUCH_MENU_BUTTON = 'h-10 px-3 flex items-center gap-1.5 whitespace-nowrap text-[13px] font-semibold text-zinc-100 active:bg-zinc-700';
type TouchSelectApi = {
  grab: (which: TouchHandle) => void;
  drag: (clientX: number, clientY: number, which: TouchHandle) => void;
  drop: () => void;
  copy: () => void;
  paste: () => void;
  selectAll: () => void;
};

// A pinch, by touch or on a trackpad, changes the text size at most this
// often (see zoomTo), and only once the fingers have moved this much nearer or
// apart.
const ZOOM_EVERY_MS = 100;
const PINCH_DEAD_ZONE = 0.05;
// Ctrl + wheel (see onZoomWheel): a move at least this long is a mouse wheel's
// notch, one size; shorter ones are a trackpad's, a size per WHEEL_PX_PER_SIZE
// of them, and a pause this long ends their run.
const WHEEL_NOTCH_PX = 30;
const WHEEL_PX_PER_SIZE = 5;
const WHEEL_RUN_GAP_MS = 150;

const TerminalView = ({
  sessionId,
  terminalId,
  disabled = false,
  reconnecting = false,
  isActive = true,
  shown = isActive,
  isActiveView = false,
  focusSignal = 0,
  keepFocusRef,
  containerExec,
  connectionEpoch = 0,
  serverId = 0,
  serverName = "",
  serverUuid,
  attachOnly = false,
  telnet = false,
  localShell,
  ownLogin = false,
  quickAuth = null,
  onFolder,
  onTitle,
  onClose,
  onExited,
  onNewTerminal,
}: {
  sessionId: string;
  terminalId: string;
  disabled?: boolean;
  /// The session is being reconnected: the read-only badge says so, with a
  /// dot that pulses for a few seconds of each attempt.
  reconnecting?: boolean;
  /// Attach-only mode: the PTY behind this terminal is owned by
  /// another TerminalView instance (typically the one inside the
  /// session tab). This instance ONLY listens to output events and
  /// forwards input — it doesn't call open_terminal on mount,
  /// close_terminal on unmount, or fight over resize_terminal. Used
  /// by the Wall pinboard so pinning a terminal doesn't duplicate the
  /// PTY or tear it down when Wall is closed.
  attachOnly?: boolean;
  /// Tells us when this terminal is the visible one in its parent. Used to
  /// trigger a refit + refresh whenever we become visible — without this,
  /// xterm's internal canvas can be left holding stale glyphs from before
  /// the parent's display/opacity change and the prompt appears garbled
  /// until the user types something.
  isActive?: boolean;
  /// On screen, active or not: the other panes of a split are shown too. A
  /// shown terminal follows the size of its box; a hidden one waits until it
  /// is shown again, so no size reaches a background PTY. The same as
  /// `isActive` when not given.
  shown?: boolean;
  /// True only when this terminal's SessionView is the frontmost server
  /// tab (DesktopApp's active view). Auto-focus is gated on this so a
  /// background session — or an attach-only Wall mirror — never steals the
  /// keyboard while the user is typing in the visible one.
  isActiveView?: boolean;
  /// Monotonic counter the parent SessionView bumps to pull keyboard focus
  /// into the active terminal for selections that DON'T change which
  /// terminal is active (re-clicking the current tab, re-selecting this
  /// server tab, or clicking a tab while focus sat in a tool pane). A
  /// change — not the value — triggers the focus; only the active terminal
  /// reacts.
  focusSignal?: number;
  /// While this holds true, becoming the active terminal doesn't take the
  /// focus. The parent sets it around a change that must leave the focus where
  /// it is: a tool panel closed from the keyboard keeps it on its toolbar
  /// button, also where the panel had the terminal's place (#298).
  keepFocusRef?: { readonly current: boolean };
  /// When set, this terminal runs `docker exec -it <container> <shell>`
  /// on the SSH host instead of the user's login shell. Used by the
  /// Docker tab in InfoPanel to open an interactive session inside a
  /// specific container without leaving the app.
  containerExec?: { container: string; useSudo: boolean };
  /// A telnet server's terminal (#179): it opens the connection its tab
  /// made (`telnet_open_terminal`) instead of a shell over SSH. The rest —
  /// keys, sizes, the saved-password button — works the same.
  telnet?: boolean;
  /// A shell on this computer (#442): its id from `local_shells`. It opens
  /// with `local_open_terminal` instead of a shell over SSH; the rest works
  /// the same.
  localShell?: string;
  /// Bumped by the parent SessionView on every successful reconnect.
  /// When the value changes we re-open a fresh PTY against the new SSH
  /// handle WITHOUT disposing xterm — the user keeps their scroll-back
  /// from before the drop and can copy/paste anything they did pre-drop.
  /// Initial mount is opened by the main effect, so we only act on
  /// value CHANGES after that.
  connectionEpoch?: number;
  /// Server id + name are used to stamp command-history rows so the
  /// Ctrl+Shift+R overlay can show which server the command was run against.
  /// Quick-connect sessions have serverId=0 and just record the display
  /// name — that's fine for search, since the row is orphaned from any
  /// saved node anyway.
  serverId?: number;
  serverName?: string;
  /// This terminal logs in on a connection of its own, as a new connection
  /// to the server would, instead of opening a channel on its tab's (issue
  /// #230): for servers that tie what a user may do to the login, such as
  /// CA Access Control's `sesu`. When that login fails it uses the tab's
  /// connection and says so.
  ownLogin?: boolean;
  /// The saved server's sync id, for this device's choices about it.
  serverUuid?: string | null;
  /// A quick connect's login (it has no saved server), for `ownLogin`.
  quickAuth?: unknown;
  /// The folder the shell says it is in (OSC 7 or OSC 1337 CurrentDir, see
  /// util/shellFolder), for the SFTP panel's Follow (#245). Reported at
  /// every prompt; the parent keeps what changed.
  onFolder?: (terminalId: string, path: string, host: string) => void;
  /// The title a program in this terminal set itself (OSC 0/2, #391), for
  /// the tabs: cleaned, at most one report every TITLE_GAP_MS while it keeps
  /// changing (util/terminalTitle), and "" when there is none, Settings turns
  /// titles off, or this terminal goes.
  onTitle?: (terminalId: string, title: string) => void;
  /// Closes the parent session tab.
  onClose?: () => void;
  /// The shell was left (`exit`, Ctrl+D), Settings closes its terminal then
  /// (util/closeOnExit), and its connection is still up: the parent closes it.
  onExited?: () => void;
  /// Opens another terminal in the parent session.
  onNewTerminal?: () => void;
}) => {
  const t = useT();
  // The connection this terminal's shell runs on: its tab's, or its own
  // (`ownLogin`), `<tab>::term-<terminal>`, which the backend takes as the
  // tab's for what was typed there (a password asked for, a host key).
  const ownConn = `${sessionId}::term-${terminalId}`;
  // Came from another window (util/detach): what it showed there, and its
  // shell, which is open already.
  const [arrival] = useState(() => (attachOnly ? undefined : takeArrival<TermSnapshot>(terminalId)));
  const shellConnRef = useRef(arrival?.ownConn ?? sessionId);
  // A shell is being opened (or opened again): the terminal can't move to
  // another window meanwhile. The input hold of that opening (holdInput).
  const openingRef = useRef<object | null>(null);
  // Handed over to another window: what still comes here is for the view
  // there (the backend sends a held terminal's output to every window).
  const frozenRef = useRef(false);
  // Ends the wait of this terminal's own login while it is in progress.
  const cancelOwnRef = useRef<(() => void) | null>(null);
  // Logs in on this terminal's own connection; resolves to the session to
  // open the shell on: its own, or the tab's when that login failed. Null when
  // it was cancelled (a newer login started, or the terminal or its tab went
  // away): then there is nothing to open.
  const connectOwn = async (term: Terminal): Promise<string | null> => {
    // One login at a time: a newer one (a reconnect) replaces one still in
    // progress, and the backend drops that one's connection when it starts.
    cancelOwnRef.current?.();
    let cancelled = false;
    let settle: (r: true | string | null) => void = () => {};
    const done = new Promise<true | string | null>((resolve) => { settle = resolve; });
    const cancel = () => { cancelled = true; settle(null); };
    cancelOwnRef.current = cancel;
    const offs = await Promise.all([
      listen(`connection-success-${ownConn}`, () => settle(true)),
      listen(`connection-failed-${ownConn}`, (e: any) => settle(String(e.payload?.reason ?? t('the login failed')))),
    ]);
    const timer = setTimeout(() => settle(t('no answer within 60 seconds')), 60000);
    if (!cancelled) {
      invoke('initiate_connection', {
        sessionId: ownConn,
        serverId,
        customPassword: null,
        quickAuth: quickAuth ?? null,
        sessionRole: 'terminal',
        separateSessions: false,
        useSshAgent: readUseSshAgent(),
        sendKeepalives: readSendKeepalives(serverUuid),
      }).catch((e) => settle(String(e)));
    }
    const result = await done;
    clearTimeout(timer);
    offs.forEach((off) => off());
    if (cancelOwnRef.current === cancel) cancelOwnRef.current = null;
    if (result === null) return null;
    if (result === true) return ownConn;
    term.writeln(`\x1b[33m${t("This terminal couldn't log in on its own ({reason}); it uses the tab's connection.", { reason: result })}\x1b[0m`);
    invoke('disconnect_session', { sessionId: ownConn }).catch(() => {});
    return sessionId;
  };
  // Ends this terminal's own login: one in progress is cancelled (the backend
  // drops its connection if it still comes up), one that's up is closed.
  const closeOwn = () => {
    const pending = cancelOwnRef.current;
    cancelOwnRef.current = null;
    pending?.();
    if (!pending && shellConnRef.current === sessionId) return;
    invoke('disconnect_session', { sessionId: ownConn }).catch(() => {});
    shellConnRef.current = sessionId;
  };
  const terminalRef = useRef<HTMLDivElement>(null);
  const xtermRef = useRef<Terminal | null>(null);
  const shellEndedRef = useRef(false);

  // The xterm setup effect lives for the terminal's entire lifetime.
  // Keep the latest close callback available without rebuilding xterm.
  const onCloseRef = useRef(onClose);
  const onExitedRef = useRef(onExited);
  onExitedRef.current = onExited;
  onCloseRef.current = onClose;

  const onNewTerminalRef = useRef(onNewTerminal);
  onNewTerminalRef.current = onNewTerminal;

  const fitAddonRef = useRef<FitAddon | null>(null);
  const rendererRef = useRef<ReturnType<typeof terminalRenderer> | null>(null);
  const searchAddonRef = useRef<SearchAddon | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const openedRef = useRef(false);
  // Lets go of what's typed while the shell is opening (util/terminalWrite), the
  // first time or again after a reconnect. A view that goes away first drops it.
  const releaseInputRef = useRef<((opened: boolean) => void) | null>(null);
  // This view, for shellViews.
  const viewRef = useRef({});
  // The xterm `onData` callback is bound once and persists for the life of the
  // component. We read this ref inside the callback so the latest `disabled`
  // state is observed without having to tear down and rebuild xterm.
  const disabledRef = useRef(disabled);
  useEffect(() => {
    disabledRef.current = disabled;
  }, [disabled]);
  // Mirror of `isActive`, for the focus signal's callback.
  const isActiveRef = useRef(isActive);
  useEffect(() => {
    isActiveRef.current = isActive;
  }, [isActive]);
  // Mirror of `shown` readable inside the ResizeObserver callback. The
  // observer is bound once at mount and runs for the lifetime of the
  // terminal, so a stale closure over the initial value would block the gate
  // from ever flipping. Set here, not in an effect: a change of layout reaches
  // the observer before an effect would run, and its size would be lost.
  const shownRef = useRef(shown);
  shownRef.current = shown;
  // Mirror of isActiveView, read inside focusTerminal's rAF / signal
  // callbacks (which would otherwise close over a stale value).
  const isActiveViewRef = useRef(isActiveView);
  useEffect(() => { isActiveViewRef.current = isActiveView; }, [isActiveView]);
  // Mirror of containerExec for the reconnect effect — same reason as
  // isActiveRef. The reconnect effect is keyed on `connectionEpoch`
  // alone (the parent re-creates the containerExec object every render
  // so including it in deps would re-fire every paint).
  const containerExecRef = useRef(containerExec);
  useEffect(() => { containerExecRef.current = containerExec; }, [containerExec]);
  // Last connectionEpoch we acted on. Initial mount's PTY is opened by
  // the main effect, so we should NOT re-open on the first run of the
  // reconnect effect — only on subsequent value changes.
  const lastEpochRef = useRef(connectionEpoch);
  // Set by a reconnect until xterm has read the RESET_INPUT_MODES it wrote.
  // Until then the old program's modes are still on, and what xterm reports
  // or answers is for that program: handleData drops it.
  const staleModesRef = useRef<object | null>(null);

  // Mobile-only sticky modifiers (Ctrl / Alt / Shift) for the on-screen
  // key bar. State doubles as render input (highlighting) and is mirrored
  // into a ref so the long-lived `term.onData` callback can read it without
  // re-binding every state change. Armed modifiers consume themselves on
  // the next typed char; locked modifiers persist until the user taps the
  // chip a third time.
  const isMobile = useIsNarrow();
  const [modifiers, setModifiers] = useState<ModifiersState>({ ctrl: "off", alt: "off", shift: "off" });
  const modifiersRef = useRef<ModifiersState>(modifiers);
  useEffect(() => { modifiersRef.current = modifiers; }, [modifiers]);
  // The bar is for a device with no Ctrl, Esc, Tab or arrows, at any width: a
  // tablet, or a phone turned sideways. A narrow desktop window has it too.
  const showKeyBar = (IS_MOBILE || isMobile) && !disabled;
  // A modifier left on with no bar in sight would go on changing what is typed.
  useEffect(() => {
    if (showKeyBar) return;
    setModifiers(m => (m.ctrl === "off" && m.alt === "off" && m.shift === "off" ? m : { ctrl: "off", alt: "off", shift: "off" }));
  }, [showKeyBar]);

  // In-terminal search (Ctrl+Shift+F / Cmd+Shift+F). Query state is component-scoped so
  // reopening the chip pre-fills the last search — matches VS Code / Chrome
  // muscle memory. showSearch drives the floating chip's mount so xterm
  // isn't burdened with a hidden overlay when the user isn't searching.
  const [showSearch, setShowSearch] = useState(false);
  const [query, setQuery] = useState('');

  // Command-history overlay (Ctrl+Shift+R / Cmd+Shift+R). Same document-level keydown
  // gate as search: only pop it when the user is focused inside this
  // terminal's DOM subtree, so multi-tab windows don't fire N overlays.
  const [showHistory, setShowHistory] = useState(false);

  // Broadcast context. `stateRef` gives us live access from inside the
  // xterm.onData closure without re-binding on every state change.
  // Callback identities on `broadcast` are stable (useCallback) so the
  // register effect below can depend on those directly without churn.
  const broadcast = useBroadcast();
  const broadcastRef = broadcast.stateRef;
  const registerActiveTerminal = broadcast.registerActiveTerminal;
  const unregisterActiveTerminal = broadcast.unregisterActiveTerminal;

  // Register this terminal as the "active" one for its session whenever
  // isActive flips true. Broadcast fan-out reads from sessionTerminalMap
  // to know which of a session's tabs is currently visible / receiving
  // input; a stale mapping to a background terminal would silently swallow
  // the mirrored keystrokes. Unregister only if we still hold the slot —
  // avoids racing with the newly-active terminal during a tab swap.
  useEffect(() => {
    if (!isActive) return;
    registerActiveTerminal(sessionId, terminalId);
    return () => {
      unregisterActiveTerminal(sessionId, terminalId);
    };
  }, [isActive, sessionId, terminalId, registerActiveTerminal, unregisterActiveTerminal]);

  // ── Broadcast fan-out ──────────────────────────────────────────────────
  // Broadcast writes AFTER the local write so if the fan-out throws
  // synchronously it doesn't drop the source shell's own byte. We only
  // fan out when there are 2+ selected targets — a single target would
  // let the user broadcast to a single foreign session, which is
  // technically fine but almost always a footgun ("wait, why did that
  // command run there instead of here?"). 2+ makes the intent explicit.
  const broadcastTargets = (): string[] => {
    const bcast = broadcastRef.current;
    // Fan out ONLY when the source session is itself one of the armed
    // targets. Without this guard, typing into an unrelated session (not in
    // the target set) still wrote to every target — so a command meant only
    // for the focused server would silently execute on the broadcast group.
    // Requiring the source to be a member makes "this pane broadcasts to the
    // group" the explicit, safe model.
    if (!bcast.enabled || bcast.targetSessionIds.size < 2 || !bcast.targetSessionIds.has(sessionId)) return [];
    return [...bcast.targetSessionIds]
      .filter((sid) => sid !== sessionId) // skip source; already written
      .map((sid) => bcast.sessionTerminalMap[sid])
      .filter(Boolean); // target has no live terminal — silently skip
  };
  // Fire-and-forget fan-out: a dead target just drops it.
  const broadcastInput = (bytes: number[]) => {
    for (const tid of broadcastTargets()) writeTerminal(tid, bytes);
  };

  // Buffer keystrokes locally so we can log "the command line the user
  // typed" on each Enter press. Best-effort: pastes, arrow-key edits,
  // multi-line entries will produce noisy or wrong rows — we accept that
  // rather than reimplement a shell parser in the browser. `commandBufRef`
  // is mutated inside the long-lived onData closure so a ref (not state)
  // is the right container.
  const commandBufRef = useRef<string>("");
  // Pasted text isn't recorded as history (see onData). `pastingRef` is set
  // while our right-click paste runs — term.paste() fires onData
  // synchronously — and `commandBufPastedRef` marks a command line that still
  // holds pasted text, so its Enter is skipped too.
  const pastingRef = useRef(false);
  const commandBufPastedRef = useRef(false);
  // Set while a paste from outside the terminal runs (see TERMINAL_PASTE):
  // what xterm's paste hands handleData then goes out as this says.
  const pasteRequestRef = useRef<{ enter: boolean } | null>(null);
  // The app's confirm dialog, for the terminal's long-lived handlers (links,
  // multi-line paste), which would otherwise see a stale function.
  const confirm = useConfirm();
  const confirmRef = useRef(confirm);
  confirmRef.current = confirm;
  const onFolderRef = useRef(onFolder);
  onFolderRef.current = onFolder;
  const onTitleRef = useRef(onTitle);
  onTitleRef.current = onTitle;
  // The program's title (util/terminalTitle), made with the xterm.
  const titlesRef = useRef<TitleReporter | null>(null);
  // The terminal's input handler (what xterm's onData runs), for keys that
  // don't come from xterm itself — the mobile key bar's arrows and symbols.
  const inputRef = useRef<((data: string) => void) | null>(null);
  // The word an on-screen keyboard is still composing, see flushComposition,
  // and whether a word has just ended and xterm hasn't sent it yet.
  const composingRef = useRef("");
  const compositionEndingRef = useRef(false);
  // Small tail of recent remote OUTPUT, kept only to detect no-echo password
  // prompts (see looksLikePasswordPrompt) — never persisted or displayed.
  const recentOutputRef = useRef<string>("");

  // Keyboards like Samsung's hold a word in a composition, which xterm sends
  // only when the word ends. A key bar key goes out at once, so it would land
  // before that word, and Ctrl plus a letter would wait for a space. So the
  // word is taken here: losing the focus ends the composition, and xterm
  // empties its field on blur, so it doesn't send the word a second time.
  const flushComposition = () => {
    const word = composingRef.current;
    const field = xtermRef.current?.textarea;
    if (!word || !field) return;
    composingRef.current = "";
    field.blur();
    field.focus();
    inputRef.current?.(word);
  };

  const toggleModifier = (m: ModKey) => {
    if (compositionEndingRef.current) { setTimeout(() => toggleModifier(m)); return; }
    flushComposition();
    setModifiers(prev => ({ ...prev, [m]: cycleMod(prev[m]) }));
  };
  // Called after a transformed char is sent so armed modifiers reset back
  // to "off" while locked ones survive (matches Termux's behavior). Skipped
  // when nothing was actually armed — avoids a useless setState ping.
  const consumeArmedModifiers = () => {
    setModifiers(prev => {
      if (prev.ctrl !== "armed" && prev.alt !== "armed" && prev.shift !== "armed") return prev;
      return {
        ctrl:  prev.ctrl  === "armed" ? "off" : prev.ctrl,
        alt:   prev.alt   === "armed" ? "off" : prev.alt,
        shift: prev.shift === "armed" ? "off" : prev.shift,
      };
    });
  };

  // Esc / Tab from the bar bypass the onData modifier pipeline (those keys
  // produce escape sequences directly, not printable chars), but Shift+Tab
  // still has a meaningful encoding so we honor it here.
  //
  // Arrows and symbols go through the terminal's input handler like typed
  // keys. An arrow sends what xterm sends for the real key: `ESC [ A` (or
  // `ESC O A` once the program asked for application cursor keys, as vim and
  // less do), and with modifiers armed `ESC [ 1 ; <m> A`, where m is 1 plus
  // Shift 1, Alt 2, Ctrl 4. The symbols (| ~ / -) are typed characters, so the
  // handler applies the armed modifiers to them itself.
  const sendSpecialKey = (key: SpecialKey) => {
    if (disabledRef.current) return;
    // A word that has just ended is on its way: this key goes after it.
    if (compositionEndingRef.current) { setTimeout(() => sendSpecialKey(key)); return; }
    flushComposition();
    if (key === "|" || key === "~" || key === "/" || key === "-") {
      inputRef.current?.(key);
      return;
    }
    if (key !== "esc" && key !== "tab") {
      const final = { up: "A", down: "B", right: "C", left: "D" }[key];
      const m = modifiersRef.current;
      const mod = 1 + (m.shift !== "off" ? 1 : 0) + (m.alt !== "off" ? 2 : 0) + (m.ctrl !== "off" ? 4 : 0);
      const appCursor = xtermRef.current?.modes.applicationCursorKeysMode ?? false;
      inputRef.current?.(mod > 1 ? `\x1b[1;${mod}${final}` : `\x1b${appCursor ? "O" : "["}${final}`);
      if (mod > 1) consumeArmedModifiers();
      return;
    }
    let bytes: number[];
    let consumes = false;
    if (key === "esc") {
      bytes = [0x1b];
    } else {
      if (modifiersRef.current.shift !== "off") {
        // ESC [ Z = CSI Z = back-tab (the standard Shift+Tab sequence).
        bytes = [0x1b, 0x5b, 0x5a];
        consumes = true;
      } else {
        bytes = [0x09];
      }
    }
    writeTerminal(terminalId, bytes);
    broadcastInput(bytes);
    if (consumes) consumeArmedModifiers();
  };

  // A shell is done opening: whether this view still has it. When no view
  // does (it went away meanwhile, see shellViews), the shell is closed again.
  const keepShell = () => {
    if (shellViews.get(terminalId) === viewRef.current) return true;
    if (!shellViews.has(terminalId)) invoke('close_terminal', { terminalId }).catch(() => {});
    return false;
  };

  // Keys wait while the shell opens (holdTerminalInput), and the terminal
  // can't move to another window meanwhile (openingRef).
  const holdInput = () => {
    const release = holdTerminalInput(terminalId);
    const hold = {};
    openingRef.current = hold;
    return (opened: boolean) => {
      if (openingRef.current === hold) openingRef.current = null;
      release(opened);
    };
  };

  // Reconnect handler: when the parent bumps connectionEpoch we re-open
  // the PTY against the new SSH handle and write a divider line into the
  // existing xterm so the user can scroll up to see everything they did
  // before the disconnect. The backend's `terminal_txs` HashMap.insert
  // overwrites the dead entry transparently, so write_terminal_data
  // routes to the new task without changing the terminal_id.
  useEffect(() => {
    if (connectionEpoch === lastEpochRef.current) return;
    lastEpochRef.current = connectionEpoch;
    const term = xtermRef.current;
    if (!term) return;
    // Visible separator. \x1b[33m = yellow, \x1b[0m = reset. The modes the
    // old program turned on go with it (RESET_INPUT_MODES). xterm reads a
    // write a little later, in a timer, and the terminal can get the focus
    // back first: a focus report made before then is the old program's
    // (staleModesRef). What the new shell sends comes after this write, so
    // what it asks is still answered.
    const reset = {};
    staleModesRef.current = reset;
    // So does the title it set; the new shell may set its own.
    titlesRef.current?.reset();
    term.write('\r\n\x1b[33m' + t('── reconnected ──') + '\x1b[0m\r\n' + RESET_INPUT_MODES, () => {
      if (staleModesRef.current === reset) staleModesRef.current = null;
    });
    // Attach-only viewers piggyback on someone else's PTY, so they
    // must not re-open the PTY on reconnect either — the owner
    // already did it and this instance just needs to keep reading
    // events off the same terminal_id.
    if (attachOnly) return;
    const releaseInput = holdInput();
    releaseInputRef.current = releaseInput;
    // As on the first open: the backend only takes resizes once the shell is
    // up, so a resize that landed while it was starting again (the window
    // was being dragged, a panel opened) is sent once more when it is. Without
    // this the shell kept the size it was reopened with, and wrapped its lines
    // at the wrong column until the next resize.
    const syncSize = () => {
      if (!keepShell()) return;
      shellEndedRef.current = false;
      releaseInput(true);
      resendPtySize(terminalId, term.cols, term.rows);
    };
    // A shell that couldn't open again because the link dropped once more
    // while it was opening (the session is down again, the banner above is
    // already trying) says nothing: a red "failed" line here read as if the
    // reconnecting had stopped. The next reconnect writes its own divider.
    // Known by the error (russh's "Disconnected", the backend's "Session not
    // connected": the session's watcher reports that drop too, sometimes
    // seconds later) or by the session being down already; the open's error
    // and the session's "disconnected" come in either order, so it looks a
    // moment later.
    const failed = (e: unknown, text: string) => {
      releaseInput(false);
      if (/^Disconnected\b|Session not connected/i.test(String(e))) return;
      setTimeout(() => { if (!disabledRef.current && xtermRef.current === term) term.writeln(`\x1b[31m${text}\x1b[0m`); }, 500);
    };
    const ce = containerExecRef.current;
    if (localShell) {
      invoke('local_open_terminal', {
        shellId: localShell,
        terminalId,
        cols: term.cols || 80,
        rows: term.rows || 24,
        sessionLog: logRequest(),
      }).then(syncSize, e => failed(e, t('Reconnect failed: {error}', { error: String(e) })));
    } else if (telnet) {
      invoke('telnet_open_terminal', {
        sessionId,
        terminalId,
        cols: term.cols || 80,
        rows: term.rows || 24,
        sessionLog: logRequest(),
      }).then(syncSize, e => failed(e, t('Reconnect failed: {error}', { error: String(e) })));
    } else if (ce) {
      invoke('open_container_terminal', {
        sessionId,
        terminalId,
        container: ce.container,
        cols: term.cols || 80,
        rows: term.rows || 24,
        useSudo: ce.useSudo,
        sessionLog: logRequest(),
      }).then(syncSize, e => failed(e, t('Reconnect into container failed: {error}', { error: String(e) })));
    } else {
      // A terminal with a login of its own logs in again first.
      (ownLogin ? connectOwn(term) : Promise.resolve(sessionId))
        .then((sid) => {
          if (sid === null) return false;
          shellConnRef.current = sid;
          return invoke('open_terminal', {
            sessionId: sid,
            terminalId,
            cols: term.cols || 80,
            rows: term.rows || 24,
            useLocalShell: readUseLocalShell(),
            sessionLog: logRequest(),
          }).then(() => true);
        })
        .then((opened) => { if (opened) syncSize(); else releaseInput(false); },
          e => failed(e, t('Reconnect failed: {error}', { error: String(e) })));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connectionEpoch]);

  // A terminal with a login of its own: the tab disconnected, so its own
  // connection goes too (a reconnect logs it in again); and that connection
  // dropping on its own is said in the terminal.
  useEffect(() => {
    if (disabled) closeOwn();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [disabled]);
  useEffect(() => {
    if (!ownLogin) return;
    const off = listen(`session-disconnected-${ownConn}`, (e: any) => {
      // This side closed it (the terminal, its tab, a failed login): no news.
      if (e.payload?.user_initiated) return;
      shellConnRef.current = sessionId;
      xtermRef.current?.write("\r\n\x1b[33m" + t("── this terminal's own login closed; reconnect the tab to log in again ──") + "\x1b[0m\r\n");
    });
    return () => { off.then((f) => f()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ownConn, ownLogin]);
  // The session log, if Settings or the server's choice has one
  // (util/sessionLog): read at each open, a reconnect included.
  const logRequest = () => sessionLogRequest({ uuid: serverUuid, id: serverId, name: serverName });
  // Where it goes, or why it couldn't start: said once in the terminal, the
  // way the app's other notes there are. The terminal opens either way.
  useEffect(() => {
    if (attachOnly) return;
    const off = listen(`terminal-log-${terminalId}`, (e: any) => {
      const p = e.payload || {};
      const note = p.error
        ? "\r\n\x1b[33m" + t("── session log: {error} ──", { error: String(p.error) }) + "\x1b[0m"
        : "\x1b[2m" + t("── logging this session to {path} ──", { path: String(p.path) }) + "\x1b[0m";
      xtermRef.current?.write(note + "\r\n");
    });
    return () => { off.then((f) => f()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [terminalId, attachOnly]);

  // The shell ended by itself (`exit`, Ctrl+D, its program quit): keys go
  // nowhere from here on, while everything else on screen still looks alive.
  // Not said for a connection that dropped: the banner and the badge do that.
  useEffect(() => {
    let gone = false;
    const off = listen(`terminal-closed-${terminalId}`, (e: any) => {
      if (!e.payload?.shell_ended || frozenRef.current) return;
      shellEndedRef.current = true;
      xtermRef.current?.write("\r\n\x1b[33m" + t("── this shell has ended; + opens a new terminal ──") + "\x1b[0m\r\n");
      if (e.payload.exited && !attachOnly && readCloseOnExit()) void closeWithShell();
    });
    // A server that goes down ends its shells first and the connection right
    // after: then the terminal stays, for the reconnect.
    const closeWithShell = async () => {
      await new Promise((r) => setTimeout(r, 300));
      if (!localShell && !(await invoke<boolean>('session_link_up', { sessionId: shellConnRef.current }).catch(() => false))) return;
      if (gone || !shellEndedRef.current || frozenRef.current) return;
      onExitedRef.current?.();
    };
    return () => { gone = true; off.then((f) => f()); };
  }, [terminalId]);

  // Move keyboard focus into this terminal's xterm. Shared by the
  // become-active effect and the parent-driven focus signal below, so the
  // user can type the moment a terminal tab (or its server tab) is selected
  // — issue #51. Bails in every situation where grabbing focus is wrong:
  //   • a phone or tablet, or a tap last on a PC's touch screen — focusing
  //     xterm would bring up the on-screen keyboard unasked. A PC with a
  //     touch screen used with its mouse and keys still gets the focus
  //     (lastInputWasTouch), and so does Android with a hardware keyboard
  //     in use (a keyboard cover, a USB or Bluetooth one), which shows no
  //     on-screen keyboard (hardwareKeyboardAttached);
  //   • a terminal whose SessionView isn't the frontmost server tab, or an
  //     attach-only Wall mirror (isActiveView=false) — never steal from the
  //     session the user is actually looking at;
  //   • a disconnected / not-yet-connected terminal (dead PTY; the reconnect
  //     banner or the connect-log view owns the screen). This also covers
  //     the fingerprint / 2FA prompts, which only appear while disabled;
  //   • the user is typing in a real input (SFTP path box, settings, the
  //     auth-retry password, the in-terminal Find box). xterm's own hidden
  //     <textarea> lives inside `.xterm`, so moving focus BETWEEN terminals
  //     is still allowed;
  //   • a modal dialog is open — confirm / overwrite / text-prompt all carry
  //     aria-modal.
  const focusTerminal = () => {
    if (IS_ANDROID) {
      // The checks below run once Android has answered, on the state then.
      void hardwareKeyboardAttached().then((attached) => { if (attached) focusNow(); });
      return;
    }
    if (IS_MOBILE || lastInputWasTouch()) return;
    focusNow();
  };
  const focusNow = () => {
    if (!isActiveViewRef.current) return;
    if (disabledRef.current) return;
    const term = xtermRef.current;
    if (!term) return;
    const active = document.activeElement as HTMLElement | null;
    if (active) {
      const tag = active.tagName;
      const isField =
        tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || active.isContentEditable;
      if (isField && !active.closest(".xterm")) return;
    }
    if (document.querySelector('[aria-modal="true"]')) return;
    term.focus();
  };

  // Refit and repaint when this terminal comes on screen. The parent moves a
  // hidden terminal out of the viewport (`.out-of-view` in App.css) or hides it
  // with display:none. xterm stops drawing it then and draws all of it again,
  // by itself, on the frame after it is back in view; its size is ours to
  // catch up with. Calling `fit()` recomputes cols/rows and `refresh()` forces
  // every visible row to repaint. rAF defers until the layout has settled
  // — without it `fit()` would measure 0×0 in the display:none case.
  const refit = () => {
    try {
      fitAddonRef.current?.fit();
      const t = xtermRef.current;
      if (t) t.refresh(0, Math.max(0, t.rows - 1));
    } catch { /* terminal not ready yet — next tick will catch it */ }
  };
  useEffect(() => {
    if (!isActive) return;
    // Read now, not in the frame: the parent clears it in an effect of its
    // own, which runs after this one.
    const keepFocus = !!keepFocusRef?.current;
    const id = requestAnimationFrame(() => {
      refit();
      // Layout has settled and this is now the visible terminal: land the
      // caret in it so the user can type without a second click (#51).
      if (!keepFocus) focusTerminal();
    });
    return () => cancelAnimationFrame(id);
  }, [isActive]);
  // A pane of a split comes on screen without becoming the active terminal.
  useEffect(() => {
    rendererRef.current?.setVisible(shown);
    if (!shown) return;
    const id = requestAnimationFrame(refit);
    return () => cancelAnimationFrame(id);
  }, [shown]);

  // Parent-driven re-focus. The effect above only fires when the ACTIVE
  // terminal CHANGES (isActive false→true); this handles the selections
  // that don't — re-clicking the current tab, re-selecting this server tab,
  // or clicking a tab while focus was in a tool pane — by reacting to a
  // bumped `focusSignal`. The signal is shared by all of a session's
  // terminals, so gate on isActiveRef: only the active one should grab it.
  const focusSignalRef = useRef(focusSignal);
  useEffect(() => {
    if (focusSignal === focusSignalRef.current) return; // mount / no real change
    focusSignalRef.current = focusSignal;
    const id = requestAnimationFrame(() => {
      if (isActiveRef.current) focusTerminal();
    });
    return () => cancelAnimationFrame(id);
  }, [focusSignal]);

  // The keys for the search chip, the command history and clearing the
  // terminal are with the terminal's other shortcuts (runShortcut, where xterm
  // is set up).

  // Close + clear search decorations. Refocuses xterm so the user's next
  // keystroke goes to the shell, not to nowhere.
  const closeSearch = () => {
    searchAddonRef.current?.clearDecorations();
    setShowSearch(false);
    // Return focus to xterm so keystrokes resume typing at the prompt.
    xtermRef.current?.focus();
  };

  const runFind = (direction: 'next' | 'prev') => {
    const addon = searchAddonRef.current;
    if (!addon || !query) return;
    if (direction === 'next') addon.findNext(query, SEARCH_OPTIONS);
    else addon.findPrevious(query, SEARCH_OPTIONS);
  };

  // Tiny inline toast for clipboard feedback (copy / paste / errors). Pattern
  // matches the per-component notify() used in SftpWorkspace / FilePanel —
  // keeps the component self-contained without a global toast provider.
  // The colour scheme's background also fills the padding around xterm.
  const [termBg, setTermBg] = useState(() => readScheme().theme.background ?? '#09090b');
  // A toast given its own time (a hint to read) wraps instead of being cut.
  const [toast, setToast] = useState<{ msg: string; tone: "ok" | "err" | "info"; long: boolean } | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const notify = (msg: string, tone: "ok" | "err" | "info" = "ok", ms?: number) => {
    setToast({ msg, tone, long: ms !== undefined });
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    toastTimerRef.current = window.setTimeout(() => setToast(null), ms ?? 1400);
  };

  // A long press on a touch screen (see longPress): on text it selects the
  // word, with a handle at each end and a bar with Copy, Paste and Select
  // all; on a blank cell the bar only has Paste. Only a tap on Paste pastes:
  // people long-press on a phone to select or to look, and a pasted line that
  // ends in a line break would run. The Paste-only bar goes with any other
  // touch, key or scroll; a selection ends with a tap (see dismissTouch).
  const [touchUi, setTouchUi] = useState<TouchUi | null>(null);
  const touchSelectRef = useRef<TouchSelectApi | null>(null);
  const touchMenuRef = useRef<HTMLDivElement | null>(null);
  // The bar is kept inside the pane, measured, since its width depends on the language.
  useLayoutEffect(() => {
    const el = touchMenuRef.current;
    const pane = el?.parentElement;
    if (!touchUi || !el || !pane) return;
    const room = Math.max(pane.clientWidth - el.offsetWidth - 8, 8);
    el.style.left = `${Math.min(Math.max(touchUi.menu.x - el.offsetWidth / 2, 8), room)}px`;
  }, [touchUi]);
  // A handle follows its finger anywhere until it lifts, also once the
  // handle has moved away from under it.
  const grabHandle = (e: React.PointerEvent<HTMLDivElement>, which: TouchHandle, at: { x: number; y: number }) => {
    e.preventDefault();
    e.stopPropagation();
    const api = touchSelectRef.current;
    const pane = e.currentTarget.parentElement?.getBoundingClientRect();
    if (!api || !pane) return;
    const dx = e.clientX - (pane.left + at.x);
    const dy = e.clientY - (pane.top + at.y);
    const id = e.pointerId;
    api.grab(which);
    const move = (ev: PointerEvent) => {
      if (ev.pointerId !== id) return;
      ev.preventDefault();
      api.drag(ev.clientX - dx, ev.clientY - dy, which);
    };
    const up = (ev: PointerEvent) => {
      if (ev.pointerId !== id) return;
      window.removeEventListener('pointermove', move, true);
      window.removeEventListener('pointerup', up, true);
      window.removeEventListener('pointercancel', up, true);
      api.drop();
    };
    window.addEventListener('pointermove', move, true);
    window.addEventListener('pointerup', up, true);
    window.addEventListener('pointercancel', up, true);
  };
  useEffect(() => {
    if (!touchUi || touchUi.copy) return;
    const hide = () => setTouchUi(null);
    const timer = window.setTimeout(hide, 6000);
    const onDown = (e: PointerEvent) => {
      if (!(e.target instanceof Element && e.target.closest('[data-touch-ui]'))) hide();
    };
    window.addEventListener('pointerdown', onDown, true);
    window.addEventListener('keydown', hide, true);
    window.addEventListener('wheel', hide, { capture: true, passive: true });
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('pointerdown', onDown, true);
      window.removeEventListener('keydown', hide, true);
      window.removeEventListener('wheel', hide, true);
    };
  }, [touchUi]);

  // The output ends in a password prompt (sudo, su, …): a button offers to
  // type a saved password there (#28). The next key typed or more output
  // takes it away. The backend types the password: it never comes here.
  const [atPasswordPrompt, setAtPasswordPrompt] = useState(false);
  const atPasswordPromptRef = useRef(false);
  const showPasswordButton = (on: boolean) => {
    if (atPasswordPromptRef.current === on) return;
    atPasswordPromptRef.current = on;
    setAtPasswordPrompt(on);
    if (!on) setPasswordMenu(null);
  };
  type SavedPassword = { label: string; detail: string; serverId?: number; credentialId?: number };
  const [passwordMenu, setPasswordMenu] = useState<SavedPassword[] | null>(null);
  const openPasswordMenu = async () => {
    try {
      const [servers, logins] = await Promise.all([
        invoke<any[]>('get_servers'),
        invoke<any[]>('get_credentials'),
      ]);
      const server = serverId > 0 ? servers.find((s) => s.id === serverId) : undefined;
      const items: SavedPassword[] = [];
      if (server?.has_password) {
        items.push({ label: t("This server's password"), detail: server.username || server.name, serverId: server.id });
      }
      // Its own saved login first, then the others.
      const withPassword = logins.filter((c) => c.has_password);
      withPassword.sort((a, b) => Number(b.id === server?.credential_id) - Number(a.id === server?.credential_id));
      for (const c of withPassword) {
        items.push({
          label: c.name,
          detail: c.id === server?.credential_id ? t("{username} · this server's login", { username: c.username }) : c.username,
          credentialId: c.id,
        });
      }
      setPasswordMenu(items);
    } catch (e) {
      notify(t("Couldn't read the saved passwords: {error}", { error: String(e) }), 'err');
    }
  };
  const typeSavedPassword = async (p: SavedPassword) => {
    setPasswordMenu(null);
    try {
      await invoke('type_saved_password', {
        terminalId,
        serverId: p.serverId ?? null,
        credentialId: p.credentialId ?? null,
      });
      showPasswordButton(false);
    } catch (e) {
      notify(String(e), 'err');
    }
    xtermRef.current?.focus();
  };

  useEffect(() => {
    if (!terminalRef.current) return;

    const term = new Terminal({
      cursorBlink: true,
      fontSize: readFontSize(),
      scrollback: readScrollback(),
      // Start on the always-installed fallback stack; the chosen face is
      // switched in below once it has loaded (handleSettingsChange). A bundled
      // font isn't loaded yet at this point, and xterm measures its cell size
      // from whatever face renders first — measuring the fallback and then
      // drawing the real font would leave gaps or overlapping glyphs.
      fontFamily: DEFAULT_FONT_STACK,
      // Colours: Settings → Terminal (util/terminalTheme).
      theme: readScheme().theme,
      drawBoldTextInBrightColors: readBoldBright(),
      minimumContrastRatio: readMinContrast() ? READABLE_CONTRAST : 1,
      allowProposedApi: true,
      rescaleOverlappingGlyphs: true,
      // Inside a program that takes the mouse (vi with mouse=a, mc, htop) a
      // plain drag goes to the program, and xterm selects on Shift+drag
      // instead, as PuTTY does. A Mac has no such key by default: this turns
      // on Option+drag there, as in Terminal.app and iTerm2. The Option key
      // keeps typing its characters (macOptionIsMeta stays off), so nothing
      // else changes. Read on macOS only; other platforms ignore it.
      macOptionClickForcesSelection: true,
      // OSC 8 hyperlinks a program on the server prints. What they show can
      // differ from where they go, so the real target is shown first, and
      // only an http(s) link opens, in the system browser (open_external_url
      // refuses anything else) rather than inside the app. xterm already
      // ignores other schemes while allowNonHttpProtocols is off.
      linkHandler: {
        allowNonHttpProtocols: false,
        activate: (_event, uri) => {
          void (async () => {
            if (!/^https?:\/\//i.test(uri)) return;
            let host = uri;
            try { host = new URL(uri).host; } catch { return; }
            // A very long target is cut so the dialog's buttons stay on
            // screen; the host line still says where it goes.
            const shown = uri.length > 300 ? `${uri.slice(0, 300)}…` : uri;
            const ok = await confirmRef.current({
              title: t('Open this link?'),
              message: t('A program in this terminal links to:\n\n{link}\n\nIt opens in your browser, at {host}.', { link: shown, host }),
              okLabel: t('Open'),
              safeDefault: true,
            });
            if (!ok) return;
            try {
              await invoke('open_external_url', { url: uri });
            } catch (e) {
              notify(t("Couldn't open the link: {error}", { error: String(e) }), 'err');
            }
          })();
        },
      },
    });

    const fitAddon = new FitAddon();
    fitAddonRef.current = fitAddon;
    term.loadAddon(fitAddon);
    const searchAddon = new SearchAddon();
    searchAddonRef.current = searchAddon;
    term.loadAddon(searchAddon);
    term.loadAddon(new Unicode11Addon());
    term.unicode.activeVersion = '11';
    // The folder the shell says it is in (#245); xterm has no use of its own
    // for these. OSC 1337 carries other iTerm2 commands too, which stay ignored.
    const folder = (f: ShellFolder | null) => {
      if (f) onFolderRef.current?.(terminalId, f.path, f.host);
      return !!f;
    };
    term.parser.registerOscHandler(7, (data) => { folder(parseOsc7(data)); return true; });
    term.parser.registerOscHandler(1337, (data) => folder(parseOsc1337(data)));
    // Text a program copied (OSC 52), when Settings lets programs copy (off
    // unless turned on), and only from the terminal in use: one out of sight
    // doesn't change the clipboard. A read gets no answer. While Settings
    // doesn't let programs copy, the first copy on this device says where to
    // allow it (not on an iPhone or iPad, which have no such setting).
    term.parser.registerOscHandler(52, (data) => {
      if (!document.hasFocus() || document.activeElement !== term.textarea) return true;
      if (readServerCopy()) copyFromServer(parseOsc52(data));
      else if (!IS_IOS && osc52Copies(data) && takeServerCopyHint()) {
        notify(t("A program on the server tried to copy to the clipboard. You can allow it in Settings, under Terminal configuration."), 'info', HINT_TOAST_MS);
      }
      return true;
    });
    // The title a program sets itself (OSC 0/2, #391): xterm reads the
    // sequence; the parent shows the title on the tabs.
    const titles = titleReporter((title) => onTitleRef.current?.(terminalId, title));
    titlesRef.current = titles;
    const titleDisposable = term.onTitleChange((title) => titles.set(title));
    term.open(terminalRef.current);

    // A scroll redraws the selection, and the DOM renderer draws every row for
    // that: a second time each frame on screen, and past xterm's pause out of
    // view, so a hidden terminal went on drawing. With nothing selected before
    // or now there is nothing to redraw (a click leaves both ends on one spot).
    // A private field: if it isn't there, xterm goes on as it was.
    const renderService = (term as any)._core?._renderService;
    if (renderService?.handleSelectionChanged) {
      const redrawSelection = renderService.handleSelectionChanged.bind(renderService);
      let selected = false;
      renderService.handleSelectionChanged = (start?: number[], end?: number[], columnMode?: boolean) => {
        const now = !!start && !!end && (start[0] !== end[0] || start[1] !== end[1]);
        if (now || selected) redrawSelection(start, end, columnMode);
        selected = now;
      };
    }

    // When xterm's scroll area gets shorter (`clear` erases the scrollback
    // too), the browser moves the scroll position up to fit and tells xterm a
    // frame later. If more output came in meanwhile, as with
    // `clear; seq 1 400` on one line, xterm took that for the user scrolling
    // up: the view stayed at the top and stopped following the output. That
    // move comes from xterm, so it is ignored like the ones xterm makes
    // itself. A private field: if it isn't there, xterm goes on as it was.
    const viewport = (term as any)._core?.viewport;
    if (typeof viewport?._innerRefresh === 'function' && typeof viewport._ignoreNextScrollEvent === 'boolean' && viewport._viewportElement) {
      const syncViewport = viewport._innerRefresh.bind(viewport);
      viewport._innerRefresh = () => {
        const box: HTMLElement = viewport._viewportElement;
        const before = box.scrollTop;
        syncViewport();
        if (!viewport._ignoreNextScrollEvent && box.scrollTop !== before) viewport._ignoreNextScrollEvent = true;
      };
    }

    const renderer = terminalRenderer(term, () => { if (shownRef.current) refit(); });
    rendererRef.current = renderer;
    renderer.setVisible(shownRef.current);

    // The cursor blinks while the terminal is in use and holds still
    // CURSOR_BLINK_IDLE_MS after the last key, click or focus, the way Windows
    // and GNOME stop a caret blinking. xterm's DOM renderer blinks with a CSS
    // animation the browser redraws at every frame: a focused terminal left
    // alone cost about 5% of a CPU core for it.
    //
    // A program can stop the blink too: nano, vim and other full-screen
    // programs send "no blink" (DECRST 12) with every screen update. A key
    // used to turn it back on each time. That made two option changes a key,
    // and xterm takes each as a new look: every row redrawn, its style sheets
    // written again, the glyph widths it measured forgotten. Held keys then
    // backed up behind the redraws (#305). So in a full-screen program (the
    // alternate screen) its choice stands, and the blink comes back when it
    // ends. At the shell a key starts it again as before, though not more
    // often than BLINK_RESTART_MS, for a program that runs there and sends
    // the same (vim with t_ti unset).
    let lastUse = Date.now();
    let blinkTimer: number | null = null;
    // The blink was stopped by blinkCheck, not by a program.
    let stoppedIdle = false;
    let programRestart = 0;
    const blinkCheck = () => {
      const left = lastUse + CURSOR_BLINK_IDLE_MS - Date.now();
      if (left > 0) {
        blinkTimer = window.setTimeout(blinkCheck, left);
        return;
      }
      blinkTimer = null;
      if (term.options.cursorBlink) {
        term.options.cursorBlink = false;
        stoppedIdle = true;
      }
    };
    const markUsed = () => {
      lastUse = Date.now();
      if (term.options.cursorBlink) {
        stoppedIdle = false;
      } else if (stoppedIdle) {
        stoppedIdle = false;
        term.options.cursorBlink = true;
      } else if (term.buffer.active.type === 'normal' && lastUse - programRestart >= BLINK_RESTART_MS) {
        programRestart = lastUse;
        term.options.cursorBlink = true;
      }
      if (blinkTimer === null) blinkTimer = window.setTimeout(blinkCheck, CURSOR_BLINK_IDLE_MS);
    };
    markUsed();
    // A full-screen program that stopped the blink ends without starting it
    // again: back at the shell the cursor blinks, unless nobody is there.
    const blinkAfterProgram = term.buffer.onBufferChange((buffer) => {
      if (buffer.type !== 'normal' || term.options.cursorBlink || stoppedIdle) return;
      if (Date.now() - lastUse >= CURSOR_BLINK_IDLE_MS) {
        stoppedIdle = true;
        return;
      }
      term.options.cursorBlink = true;
    });
    const blinkTextarea = term.textarea;
    const blinkHost = terminalRef.current;
    blinkTextarea?.addEventListener('focus', markUsed);
    blinkHost.addEventListener('mousedown', markUsed);

    // Its shell is this view's (shellViews).
    if (!attachOnly) shellViews.set(terminalId, viewRef.current);
    // For a paste that is broadcast to it from another terminal.
    const pasteAsBlock = () => term.modes.bracketedPasteMode;
    if (!attachOnly) takesPasteAsBlock.set(terminalId, pasteAsBlock);
    // Came from another window: its shell is open already, and it starts
    // with what it showed there, at the size it had there (the fit below
    // gives it this window's).
    if (arrival) {
      openedRef.current = true;
      shellEndedRef.current = arrival.shellEnded;
      recentOutputRef.current = arrival.recent;
      markLeaving([terminalId], false);
      if (arrival.cols > 0 && arrival.rows > 0) term.resize(arrival.cols, arrival.rows);
      term.write(arrival.data);
    }
    // Keys are taken from now on, the shell comes a little later.
    if (!openedRef.current && !attachOnly && !releaseInputRef.current) {
      releaseInputRef.current = holdInput();
    }

    const openTimer = window.setTimeout(() => {
      fitAddon.fit();
      // A Wall tile sets the size while it's open, also when fit() kept
      // xterm's default size and so fired no resize.
      if (attachOnly && (wallTiles.get(terminalId) ?? 0) > 0) sendPtySize(terminalId, term.cols, term.rows);

      // Start PTY Session with correct dimensions only ONCE. Attach-only
      // instances skip this entirely — they hitch onto an existing PTY
      // opened by the primary instance and would collide with it if they
      // tried to open the same terminal_id a second time.
      if (!openedRef.current && !attachOnly) {
        openedRef.current = true;
        // Branch: a `containerExec` prop means we want a docker-exec
        // session into a specific container, not the regular login
        // shell. Same xterm wiring, different backend command — the
        // PTY/data/resize event topology is identical so xterm doesn't
        // notice the difference.
        // The backend only takes resizes once the shell is up, so a refit
        // that landed while it was starting (e.g. the chosen font finished
        // loading and changed the cell size) is sent again once it's open.
        // syncSize says false when this view has gone by then (keepShell).
        const releaseInput = releaseInputRef.current ?? (() => {});
        const syncSize = () => {
          if (!keepShell()) return false;
          shellEndedRef.current = false;
          releaseInput(true);
          resendPtySize(terminalId, term.cols, term.rows);
          return true;
        };
        if (localShell) {
          invoke('local_open_terminal', {
            shellId: localShell,
            terminalId,
            cols: term.cols || 80,
            rows: term.rows || 24,
            sessionLog: logRequest(),
          }).then(syncSize, e => {
            releaseInput(false);
            term.writeln(`\x1b[31m${t('Failed to open terminal: {error}', { error: String(e) })}\x1b[0m`);
          });
        } else if (telnet) {
          invoke('telnet_open_terminal', {
            sessionId,
            terminalId,
            cols: term.cols || 80,
            rows: term.rows || 24,
            sessionLog: logRequest(),
          }).then(syncSize, e => {
            releaseInput(false);
            term.writeln(`\x1b[31m${t('Failed to open terminal: {error}', { error: String(e) })}\x1b[0m`);
          });
        } else if (containerExec) {
          invoke('open_container_terminal', {
            sessionId,
            terminalId,
            container: containerExec.container,
            cols: term.cols || 80,
            rows: term.rows || 24,
            useSudo: containerExec.useSudo,
            sessionLog: logRequest(),
          }).then(syncSize, e => {
            releaseInput(false);
            term.writeln(`\x1b[31m${t('Failed to attach to container: {error}', { error: String(e) })}\x1b[0m`);
          });
        } else {
          // A terminal with a login of its own logs in first.
          (ownLogin ? connectOwn(term) : Promise.resolve(sessionId)).then((sid) => {
            if (sid === null) return false;
            shellConnRef.current = sid;
            return invoke('open_terminal', {
              sessionId: sid,
              terminalId,
              cols: term.cols || 80,
              rows: term.rows || 24,
              useLocalShell: readUseLocalShell(),
              sessionLog: logRequest(),
            }).then(() => true);
          }).then((opened) => {
            if (!opened) {
              releaseInput(false);
              return;
            }
            if (!syncSize()) return;
            // Its shell takes input from now on: SessionView types a server's
            // on-connect commands once this arrives for its first terminal.
            window.dispatchEvent(new CustomEvent('submarine-terminal-opened', { detail: terminalId }));
          }, e => {
            releaseInput(false);
            term.writeln(`\x1b[31m${t('Failed to open terminal: {error}', { error: String(e) })}\x1b[0m`);
          });
        }
      }
    }, 50);

    xtermRef.current = term;

    // Handle Input — swallow keystrokes once the session is disconnected so
    // they don't pile up against a dead backend channel. When a mobile-key-bar
    // modifier is armed/locked we transform single printable characters into
    // the matching control sequence before sending (Ctrl+letter → 0x01-0x1a,
    // Alt+char → ESC-prefix). Multi-char inputs (paste, IME composition) are
    // forwarded verbatim because we can't sensibly "Ctrl" a phrase.
    const handleData = (data: string) => {
      if (disabledRef.current) return;
      // A report or answer for the program that went with the old connection
      // (staleModesRef): the new shell would take it for typed text.
      if (staleModesRef.current && TERMINAL_REPLY.test(data)) return;
      markUsed();
      showPasswordButton(false);
      // One write, to this terminal only. Enter in a call of its own could
      // land before the text, and here it follows the end of a bracketed
      // paste as it should. Broadcast stays out of it: a Library command can
      // be for this server alone.
      const request = pasteRequestRef.current;
      if (request) {
        writeTerminal(terminalId, Array.from(new TextEncoder().encode(request.enter ? `${data}\r` : data)));
        commandBufRef.current = "";
        commandBufPastedRef.current = !request.enter;
        return;
      }
      // A paste: our right-click path, or xterm's own keyboard paste, which
      // starts with the bracketed-paste marker when the remote program asked
      // for one. Never run through the armed modifiers or into history.
      const isPaste = pastingRef.current || data.startsWith("\x1b[200~");
      const mods = modifiersRef.current;
      const hasMod = mods.ctrl !== "off" || mods.alt !== "off" || mods.shift !== "off";
      let bytes: number[];
      if (hasMod && data.length === 1 && !isPaste) {
        if (mods.shift !== "off" && data >= "a" && data <= "z") data = data.toUpperCase();
        const code = data.charCodeAt(0);
        let ch = code;
        if (mods.ctrl !== "off") {
          if ((code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a)) {
            // Letters → C0 control (Ctrl+A = 0x01 … Ctrl+Z = 0x1a). `code & 0x1f`
            // does the right thing for both upper- and lower-case letters.
            ch = code & 0x1f;
          } else if (isUnderscoreKey(data)) {
            ch = 0x1f;
          }
          // Other non-letters under Ctrl are left as-is — Android's soft keyboard
          // rarely lets the user type the ones with defined C0 mappings
          // (Ctrl+@, Ctrl+[, Ctrl+\, Ctrl+] etc.) anyway, and silently
          // mangling normal punctuation while a Ctrl chip is lit would
          // confuse more than help.
        }
        bytes = [];
        if (mods.alt !== "off") bytes.push(0x1b); // ESC prefix → Meta
        bytes.push(...new TextEncoder().encode(String.fromCharCode(ch)));
        // What was sent is what the history below goes by: a key bar Ctrl+C
        // ends the line there as a real one does, or what was typed at a
        // password prompt would run into the next command.
        data = (mods.alt !== "off" ? "\x1b" : "") + String.fromCharCode(ch);
        consumeArmedModifiers();
      } else {
        bytes = Array.from(new TextEncoder().encode(data));
      }
      writeTerminal(terminalId, bytes);
      // (A paste is wrapped for this program: pasteText sends it to the others.)
      if (!TERMINAL_REPLY.test(data) && !pastingRef.current) broadcastInput(bytes);

      // ── Command history capture (best-effort) ────────────────────────────
      // Bufffer up bytes until we see a CR (Enter), then log the accumulated
      // line if it looks like a real command. Purely local heuristic — we do
      // not parse the shell's echo, so arrow-key edits will over-count or
      // mis-count. Skip anything under 3 chars to weed out "y\r" prompts and
      // stray Enters.
      //
      // Pasted text isn't recorded: a multi-line paste into an editor would
      // log every line (and, past the 1,000-entry cap, push out the real
      // history), and a pasted token or key isn't something to keep. A paste
      // that doesn't end in a line break leaves its last line on the prompt,
      // so that line's Enter is skipped too.
      if (isPaste) {
        const body = data.replace(/^\x1b\[200~/, "").replace(/\x1b\[201~$/, "");
        commandBufRef.current = "";
        commandBufPastedRef.current = !/[\r\n]$/.test(body);
        return;
      }
      for (let i = 0; i < data.length; i++) {
        const ch = data.charCodeAt(i);
        if (ch === 0x0d /* CR */ || ch === 0x0a /* LF */) {
          const line = commandBufRef.current.trim();
          const pasted = commandBufPastedRef.current;
          commandBufRef.current = "";
          commandBufPastedRef.current = false;
          // Do NOT persist what was typed at a no-echo password/passphrase
          // prompt — otherwise sudo/su/mysql -p/gpg secrets land verbatim in
          // searchable history. The onData handler can't see the PTY echo
          // mode, so we infer it from the remote output tail.
          const out = recentOutputRef.current;
          if (!pasted && line.length >= 3 && (!looksLikePasswordPrompt(out) || echoed(out, line))) {
            invoke('cmd_history_add', {
              serverId: serverId > 0 ? serverId : null,
              serverName: serverName || "",
              command: line,
            }).catch(() => { /* silent — history logging is best-effort */ });
          }
        } else if (ch === 0x7f /* DEL */ || ch === 0x08 /* BS */) {
          commandBufRef.current = commandBufRef.current.slice(0, -1);
        } else if (ch === 0x03 /* Ctrl+C */ || ch === 0x15 /* Ctrl+U */) {
          // Reset the buffer — the shell just cleared the line.
          commandBufRef.current = "";
          commandBufPastedRef.current = false;
        } else if (ch === 0x1b /* ESC — arrow keys etc. */) {
          // Skip the whole ESC sequence rather than treating the following
          // bytes as literal characters. Simple heuristic:
          //   ESC [ ... <final>   → CSI, final byte is 0x40-0x7e
          //   ESC O <char>         → SS3 (function keys); consume one byte
          //   ESC <char>           → any other simple sequence; consume one
          const nxt = i + 1 < data.length ? data.charCodeAt(i + 1) : -1;
          if (nxt === 0x5b /* [ */) {
            i += 1; // consume '['
            while (i + 1 < data.length) {
              const fin = data.charCodeAt(i + 1);
              i++;
              if (fin >= 0x40 && fin <= 0x7e) break;
            }
          } else if (nxt !== -1) {
            i += 1; // consume the byte after ESC
          }
        } else if (ch >= 0x20 && ch <= 0x7e) {
          commandBufRef.current += data[i];
          if (commandBufRef.current.length > 4096) {
            // Cap to keep pathological pastes from ballooning memory.
            commandBufRef.current = commandBufRef.current.slice(-4096);
          }
        }
        // Other control chars are ignored on the assumption they don't
        // contribute to the user's visible command line.
      }
    };
    // The mobile key bar's arrow and symbol keys come through here too, so
    // they're broadcast and recorded exactly like typed input.
    inputRef.current = handleData;
    const onDataDisposable = term.onData(handleData);
    // Mouse reports in the old form (a program that turned on 9 or 1000
    // without 1006) come from xterm here, not through onData: one character
    // per byte, past 127 from column 96 on. They go out as those bytes, not
    // as UTF-8. Like the other reports they're for this program alone: no
    // broadcast, no history, and none while the old program's modes are
    // still on after a reconnect.
    const onBinaryDisposable = term.onBinary((data) => {
      if (disabledRef.current || staleModesRef.current) return;
      writeTerminal(terminalId, Array.from(data, (c) => c.charCodeAt(0) & 0xff));
    });

    // With a modifier on, the first letter of a composition is the key it
    // combines with, so it doesn't wait for the word to end.
    const onCompositionUpdate = (e: CompositionEvent) => {
      composingRef.current = e.data;
      const m = modifiersRef.current;
      if (m.ctrl !== "off" || m.alt !== "off" || m.shift !== "off") setTimeout(flushComposition);
    };
    // xterm sends the word from a timer, set before this one. A tap can come
    // first, so until then the key bar waits (see sendSpecialKey).
    const onCompositionEnd = () => {
      composingRef.current = "";
      compositionEndingRef.current = true;
      setTimeout(() => { compositionEndingRef.current = false; });
    };
    term.textarea?.addEventListener("compositionupdate", onCompositionUpdate);
    term.textarea?.addEventListener("compositionend", onCompositionEnd);

    // Android: a keyboard app that types a key without a composition
    // (Gboard committing a key at once, keys that come in a fast burst) sends a
    // keydown with keyCode 229, then the key as an input event. xterm answers
    // that keydown by comparing its field's text before and after a zero-delay
    // timer and sending the difference; when keys come fast, those timers run
    // after the next keys have landed, and letters went out twice and out of
    // order. Kept from xterm, the keydown starts no such timer, and xterm's own
    // input handler sends each typed text as it is, once. A key that deletes
    // comes the same way and only that timer turned it into a backspace, so it
    // is sent here, one for each, as the timer did. Inside a composition
    // nothing changes: the keydown still reaches xterm, and the word goes when
    // the composition ends.
    //
    // A hardware keyboard (a keyboard cover, a USB or Bluetooth one): a key
    // typed with Shift or AltGr held comes as the modifier's own keydown, then
    // the character, as text from the keyboard app or as a keydown of its own.
    // xterm takes any keydown as "this key is mine" until a key comes up and
    // drops text that comes in between; after AltGr it also leaves the next
    // keydown to a keypress that never sends it. Capitals and symbols were
    // lost. The modifier alone sends nothing in xterm, so xterm doesn't get it.
    let imeKeyHidden = false;
    const onAndroidKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Shift" || ev.key === "AltGraph") {
        ev.stopPropagation();
        return;
      }
      imeKeyHidden = ev.keyCode === 229 && !ev.isComposing && !composingRef.current;
      if (imeKeyHidden) ev.stopPropagation();
    };
    const onAndroidInput = (ev: Event) => {
      const e = ev as InputEvent;
      if (!imeKeyHidden || e.isComposing) return;
      imeKeyHidden = false;
      if (e.inputType.startsWith("delete")) inputRef.current?.("\x7f");
      else if (e.inputType === "insertLineBreak" || e.inputType === "insertParagraph") inputRef.current?.("\r");
    };
    let detachImeGuard: (() => void) | undefined;
    if (IS_ANDROID) {
      term.element?.addEventListener("keydown", onAndroidKeyDown, true);
      term.textarea?.addEventListener("input", onAndroidInput);
    } else if (IS_MAC && !IS_IOS && term.element) {
      detachImeGuard = attachMacImeGuard(term.element, () => Boolean(composingRef.current));
    }

    // ---- Copy on select / paste on right-click --------------------------------
    // Selection-change fires per mouse move during a drag — that's noisy AND
    // it would clobber the clipboard mid-drag. We instead wait for the user
    // to release the mouse, then copy whatever is currently selected.
    const writeClipboard = async (text: string) => {
      try {
        await copyText(text);
        return true;
      } catch {
        return false;
      }
    };
    // term.getSelection() emits one '\n' per buffer row, including rows that
    // are mid-wrap continuations of the previous logical line — paste that
    // into anything and you get a phantom blank between every wrapped
    // segment. Walk the buffer ourselves using `isWrapped` so a wrapped
    // line round-trips as a single line. Plain (non-wrapped) row breaks
    // stay '\n'.
    const buildSelectedText = (): string => {
      const range = term.getSelectionPosition();
      if (!range) return '';
      const buf = term.buffer.active;
      const lines: string[] = [];
      for (let y = range.start.y; y <= range.end.y; y++) {
        const line = buf.getLine(y);
        if (!line) continue;
        const startX = y === range.start.y ? range.start.x : 0;
        const endX   = y === range.end.y   ? range.end.x   : undefined;
        const text = line.translateToString(true, startX, endX);
        if (y > range.start.y && line.isWrapped && lines.length > 0) {
          lines[lines.length - 1] += text;
        } else {
          lines.push(text);
        }
      }
      return lines.join('\n');
    };
    // A selection that runs past the last line ends in empty rows: Select all
    // takes the whole buffer, the blank rows under the prompt included.
    const selectedText = () => buildSelectedText().replace(/\n+$/, '');
    const copySelectionIfAny = async () => {
      const text = selectedText();
      // Selections of only blank padding (easy to grab when dragging across
      // a TUI screen) must neither clobber the clipboard with invisible
      // spaces nor toast a lie.
      if (!text.trim()) return;
      const ok = await writeClipboard(text);
      if (ok) notify(t('Copied'));
    };
    // A program that takes the mouse (mc, htop, vim with mouse=a) gets the
    // clicks from xterm. xterm keeps a click for the terminal only while the
    // bypass key is held: Shift, or Option on a Mac (macOptionClickForcesSelection
    // in the options above). The copy and the paste here go by the same key.
    const programHasMouse = () => term.modes.mouseTrackingMode !== 'none';
    const bypassesProgram = (ev: MouseEvent) => (IS_MAC ? ev.altKey : ev.shiftKey);
    // Copy-on-select must fire wherever the mouse is RELEASED — not only inside
    // the terminal. A user who drags a selection and lets go past the terminal's
    // edge (a very natural motion) still expects the copy, but the old handler
    // listened for `mouseup` on the terminal element itself, so a release
    // outside it never fired and only left the text selected.
    //
    // Instead: ARM on a left-button mousedown that starts inside this terminal,
    // then catch `mouseup` on the DOCUMENT so the release is seen anywhere.
    // Requiring the drag to have started here keeps an unrelated release
    // elsewhere from touching the clipboard, and copySelectionIfAny() no-ops
    // when there's no real selection — so a plain click (which clears the
    // selection) still can't clobber it. The selection end is set by the last
    // mousemove, so it's final by the time we read it on mouseup.
    //
    // Both in the capture phase, before xterm's own handlers (#369). In a
    // program that takes the mouse, xterm stops the bypass key's mousedown at
    // its own element, so a listener further out never saw that selection and
    // nothing was copied. And xterm sends the program the release all the same,
    // which in the SGR mouse mode most programs use counts as input and clears
    // the selection: it's read before that, and put back on screen after it.
    //
    // A press without the bypass key in such a program is the program's, so it
    // doesn't arm: no stale selection is copied by it. No snapshot of the
    // selection at mousedown is kept: xterm makes a double- or triple-click's
    // word or line in its own mousedown handler, after this one, and the
    // release reads it.
    let selectionArmed = false;
    let selectionForced = false;
    const onMouseDown = (ev: MouseEvent) => {
      // Assign (not just set-true) so a non-left mousedown re-disarms a flag
      // that got stuck from an earlier drag whose mouseup we never saw.
      const program = programHasMouse();
      selectionArmed = ev.button === 0 && (!program || bypassesProgram(ev));
      selectionForced = selectionArmed && program;
    };
    const onDocMouseUp = (ev: MouseEvent) => {
      if (ev.button !== 0 || !selectionArmed) return;
      selectionArmed = false;
      const range = selectionForced ? term.getSelectionPosition() : undefined;
      // Reads the selection at once, before its first await.
      void copySelectionIfAny();
      if (!range) return;
      setTimeout(() => {
        const length = (range.end.y - range.start.y) * term.cols + range.end.x - range.start.x;
        if (!term.hasSelection() && length > 0) term.select(range.start.x, range.start.y, length);
      }, 0);
    };
    // Ctrl+Shift+click (Cmd+Shift+click on a Mac) opens a new terminal. Only
    // those keys: on a Mac, Control+click is a right-click, which pastes here,
    // and a click with Alt as well is left alone. Where no terminal can be
    // opened from here (a Wall tile, a telnet tab), the click goes on to xterm.
    // Nothing else of this terminal sees it, the copy-on-select listener beside
    // this one included: the click doesn't copy a selection already there.
    const onNewTerminalClick = (ev: MouseEvent) => {
      if (!onNewTerminalRef.current) return;
      const primary = IS_MAC ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;
      if (ev.button !== 0 || !primary || !ev.shiftKey || ev.altKey) return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      onNewTerminalRef.current?.();
    };
    // If the window loses focus mid-drag (Alt-Tab, a focus-stealing dialog),
    // the button is released over another window and the matching `mouseup`
    // never reaches `document`, leaving selectionArmed stuck true. A later
    // unrelated left-click would then copy this terminal's stale selection and
    // clobber the clipboard. Disarm on blur so only a release we actually see
    // can copy.
    const onWindowBlur = () => { selectionArmed = false; };
    // The lines a paste puts in, a line break at its end left out.
    const pasteLines = (text: string) => text.replace(/(\r\n|\r|\n)$/, '').split(/\r\n|\r|\n/);
    // More than one line into a program that hasn't turned bracketed-paste
    // mode on (an older bash, a plain sh): each line would run the moment it
    // lands, so this asks first and shows what would run. With the mode on,
    // the program takes the paste as one block and nothing runs by itself; a
    // single line with a trailing newline runs as one command, as anywhere.
    // `elsewhere`: it is so in a session the paste is broadcast to, not here.
    const askLinesRun = (lines: string[], okLabel: string, elsewhere = false): Promise<boolean> => {
      const preview = lines.slice(0, 4).map((l) => (l.length > 70 ? `${l.slice(0, 70)}…` : l)).join('\n');
      return confirmRef.current({
        title: tn(lines.length, 'Paste {count} line?', 'Paste {count} lines?'),
        message: (elsewhere
          ? t("This also goes to a session whose program doesn't take a paste as one block, so there each line runs as soon as it lands:\n\n{preview}", { preview })
          : t("The program here doesn't take a paste as one block, so each line runs as soon as it lands:\n\n{preview}", { preview })) + (lines.length > 4 ? `\n${t('… and {count} more', { count: lines.length - 4 })}` : ''),
        okLabel,
        safeDefault: true,
      });
    };
    // Paste text into the PTY, however it got here. Disabled sessions silently
    // drop the paste (matches onData).
    const pasteText = async (raw: string, toast: boolean) => {
      if (disabledRef.current || !raw) return;
      // No escape sequence or other control character gets through (see pasteText.ts).
      const text = withoutPasteControls(raw);
      if (text !== raw) notify(t('Control characters left out of the paste'));
      if (!text) return;
      const lines = pasteLines(text);
      if (lines.length > 1) {
        const here = term.modes.bracketedPasteMode;
        const everywhere = here && broadcastTargets().every((tid) => takesPasteAsBlock.get(tid)?.());
        if (!everywhere && !(await askLinesRun(lines, t('Paste'), here))) return;
        if (disabledRef.current) return;
      }
      // Hand the text to xterm's own paste path instead of writing it raw to
      // the PTY. xterm collapses CRLF / lone LF to a single CR (one Enter per
      // line break — a Windows clipboard's `\r\n` would otherwise be two) and,
      // when the remote program has turned on bracketed-paste mode (vim,
      // bash ≥ 5.1, zsh, …), wraps the text in ESC[200~ … ESC[201~ so the
      // program knows it was pasted. The raw write skipped those brackets, so
      // vim treated every pasted line as typed input and auto-indented each
      // one on top of the previous (#56), and a shell ran each pasted line the
      // moment it arrived. Going through xterm also routes the paste through
      // onData like every other input; `pastingRef` keeps it out of history
      // and the armed modifiers.
      pastingRef.current = true;
      try {
        term.paste(text);
      } finally {
        pastingRef.current = false;
      }
      // To the broadcast's other sessions the same way, each wrapped or not as
      // the program there wants it: this one's markers would be typed text to
      // a plain sh, and every line after them a command.
      // One line that waits at the prompt here waits there too: a line break
      // at its end would run it at once in a plain sh, with nothing asked.
      const typed = text.replace(/\r?\n/g, '\r');
      const waits = lines.length === 1 && term.modes.bracketedPasteMode;
      for (const tid of broadcastTargets()) {
        const data = takesPasteAsBlock.get(tid)?.() ? `\x1b[200~${typed}\x1b[201~` : waits ? typed.replace(/\r$/, '') : typed;
        if (data) writeTerminal(tid, Array.from(new TextEncoder().encode(data)));
      }
      if (toast) notify(t('Pasted'));
    };
    // The clipboard's text comes from util/clipboard: on Windows, Linux and
    // Android the backend reads it, since WebView2 asks the user to allow the
    // page's own read (and a Block stays), WebKitGTK refuses it (#89) and can
    // crash on an empty clipboard, and Android's WebView refuses it outright.
    const pasteClipboard = async (toast: boolean) => {
      if (disabledRef.current) return;
      let text = '';
      try { text = await readClipboardText(); }
      catch { notify(t('Clipboard read denied'), 'err'); return; }
      await pasteText(text, toast);
    };
    // Ctrl+V, Ctrl+Shift+V, Shift+Insert and a phone's paste menu would reach
    // xterm's own paste. They go through pasteText instead, like a right-click,
    // so control characters and the question about several lines apply to
    // them too. The capture phase runs before xterm's handler.
    const onPasteEvent = (ev: ClipboardEvent) => {
      const raw = ev.clipboardData?.getData('text/plain') ?? '';
      ev.preventDefault();
      ev.stopImmediatePropagation();
      void pasteText(raw, false);
    };
    // Selecting text by touch (#324). A long press on text selects its word
    // and shows the bar and the handles; the finger, still down, or a handle
    // then moves an end. A long press on a blank cell shows only Paste. A tap
    // ends the selection. xterm selects only by mouse, so the cells go to
    // term.select(); xterm keeps the selection (also as the scrollback is
    // trimmed), and the handles are put where it says. The press is timed
    // here: iOS sends no context menu for a touch. Where that comes first
    // (Android, a Windows touch screen), it makes the same long press.
    let pressTimer: number | undefined;
    let pressFrom: { x: number; y: number } | null = null; // until the finger moves away or lifts
    let pressed = false; // the timer made this touch's long press
    let pressDone = false; // this touch made a long press, by the timer or a context menu
    let pressWord: CellRange | null = null; // the long-pressed word, while its finger stays down
    let tapFrom: { x: number; y: number } | null = null; // a touch that may be a tap ending the selection
    let touchSelecting = false;
    let touchUiKey = '';
    let selectCols = term.cols;
    let grabbed: Cell | null = null; // the end that stays while a handle moves
    let scrollTimer: number | undefined;
    let scrollStep = 0;
    let scrollApply: (() => number) | null = null;
    const cancelPress = () => {
      window.clearTimeout(pressTimer);
      pressTimer = undefined;
    };
    const stopSelectScroll = () => {
      window.clearInterval(scrollTimer);
      scrollTimer = undefined;
      scrollStep = 0;
      scrollApply = null;
    };
    const screenBox = () => {
      const screen = term.element?.querySelector('.xterm-screen');
      const pane = terminalRef.current?.parentElement;
      if (!screen || !pane) return null;
      const s = screen.getBoundingClientRect();
      const cellW = s.width / term.cols;
      const cellH = s.height / term.rows;
      if (!(cellW > 0) || !(cellH > 0)) return null;
      return { s, pane: pane.getBoundingClientRect(), cellW, cellH };
    };
    type ScreenBox = NonNullable<ReturnType<typeof screenBox>>;
    const colAt = (box: ScreenBox, clientX: number) =>
      Math.min(Math.max(Math.floor((clientX - box.s.left) / box.cellW), 0), term.cols - 1);
    // The screen row under a point: below 0 above the screen, rows or more below it.
    const rowAt = (box: ScreenBox, clientY: number) => Math.floor((clientY - box.s.top) / box.cellH);
    const selectRange = (range: CellRange) => term.select(range.start.x, range.start.y, cellCount(range, term.cols));
    const placeTouchUi = () => {
      if (!touchSelecting) return;
      const pos = term.getSelectionPosition();
      const box = screenBox();
      if (!pos || !box) return;
      const top = term.buffer.active.viewportY;
      const left = box.s.left - box.pane.left;
      const up = box.s.top - box.pane.top;
      // xterm's end is the column after the last cell. A handle at the
      // pane's edge turns round, so it stays on the screen of a phone.
      const handleAt = (which: TouchHandle, col: number, row: number): TouchHandleAt | null => {
        if (row < top || row >= top + term.rows) return null;
        const x = Math.round(left + col * box.cellW);
        const flip = which === 'start' ? x - TOUCH_HANDLE_REACH < 0 : x + TOUCH_HANDLE_REACH > box.pane.width;
        return { x, y: Math.round(up + (row - top + 1) * box.cellH), flip };
      };
      const start = handleAt('start', pos.start.x, pos.start.y);
      const end = handleAt('end', pos.end.x, pos.end.y);
      // The bar goes above the selection's first row on the screen, else
      // under its last row and the handles, else at the top.
      const firstRow = Math.min(Math.max(pos.start.y - top, 0), term.rows - 1);
      const lastRow = Math.min(Math.max(pos.end.y - top, 0), term.rows - 1);
      const above = up + firstRow * box.cellH - 8;
      const under = up + (lastRow + 1) * box.cellH + 40;
      const below = above < 52 && under + 48 <= box.pane.height;
      const y = Math.round(below ? under : Math.max(above, 52));
      const x = Math.round(start && end && pos.start.y === pos.end.y ? (start.x + end.x) / 2 : box.pane.width / 2);
      const ui: TouchUi = { menu: { x, y, below }, copy: true, start, end };
      const key = JSON.stringify(ui);
      if (key === touchUiKey) return;
      touchUiKey = key;
      setTouchUi(ui);
    };
    const dismissTouch = (clear: boolean) => {
      cancelPress();
      stopSelectScroll();
      pressWord = null;
      tapFrom = null;
      grabbed = null;
      const was = touchSelecting;
      touchSelecting = false;
      touchUiKey = '';
      setTouchUi(null);
      if (clear && was) term.clearSelection();
    };
    const startTouchSelection = (range: CellRange) => {
      touchSelecting = true;
      selectCols = term.cols;
      selectRange(range);
      placeTouchUi();
    };
    const longPress = (clientX: number, clientY: number) => {
      cancelPress();
      pressFrom = null;
      tapFrom = null;
      const box = screenBox();
      if (!box || pinched) return;
      pressDone = true;
      const row = Math.min(Math.max(rowAt(box, clientY), 0), term.rows - 1);
      const at = { x: colAt(box, clientX), y: term.buffer.active.viewportY + row };
      const word = wordAt(term.buffer.active, term.cols, at, term.options.wordSeparator);
      if (word) {
        pressWord = word;
        startTouchSelection(word);
        return;
      }
      if (touchSelecting) dismissTouch(true);
      if (disabledRef.current) return;
      // Above the finger.
      touchUiKey = '';
      setTouchUi({
        menu: { x: clientX - box.pane.left, y: Math.max(clientY - box.pane.top, 64) - 12, below: false },
        copy: false,
        start: null,
        end: null,
      });
    };
    // A finger at a point moves an end of the selection (rangeFor makes the
    // range from the cell under it). Above or below the screen, the
    // scrollback scrolls a line at a time, and the selection follows.
    const fingerTo = (clientX: number, clientY: number, rangeFor: (cell: Cell) => CellRange) => {
      const apply = () => {
        const box = screenBox();
        if (!box) return 0;
        const row = rowAt(box, clientY);
        const shownRow = Math.min(Math.max(row, 0), term.rows - 1);
        selectRange(rangeFor({ x: colAt(box, clientX), y: term.buffer.active.viewportY + shownRow }));
        return row < 0 ? -1 : row >= term.rows ? 1 : 0;
      };
      scrollApply = apply;
      const step = apply();
      if (step === scrollStep) return;
      window.clearInterval(scrollTimer);
      scrollTimer = undefined;
      scrollStep = step;
      if (step) {
        scrollTimer = window.setInterval(() => {
          term.scrollLines(scrollStep);
          scrollApply?.();
        }, SELECT_SCROLL_MS);
      }
    };
    // The finger still down after its long press: the selection runs from
    // the word, kept whole, to the finger.
    const moveFromWord = (clientX: number, clientY: number) => {
      const word = pressWord;
      if (!word) return;
      fingerTo(clientX, clientY, (cell) => {
        if (isBefore(cell, word.start)) return { start: cell, end: word.end };
        if (isBefore(word.end, cell)) return { start: word.start, end: cell };
        return word;
      });
    };
    touchSelectRef.current = {
      grab: (which) => {
        const pos = term.getSelectionPosition();
        if (!pos) return;
        grabbed = which === 'start' ? { x: Math.max(pos.end.x - 1, 0), y: pos.end.y } : pos.start;
      },
      drag: (clientX, clientY, which) => {
        const fixed = grabbed;
        const box = screenBox();
        if (!fixed || !box) return;
        // A handle hangs under the corner of its cell: the cell is half a
        // cell up from that corner, and toward the selection.
        const x = clientX + ((which === 'start' ? 1 : -1) * box.cellW) / 2;
        fingerTo(x, clientY - box.cellH / 2, (cell) => ordered(fixed, cell));
      },
      drop: () => {
        grabbed = null;
        stopSelectScroll();
      },
      copy: () => {
        // The text is read at once, before the selection goes.
        void copySelectionIfAny();
        dismissTouch(true);
      },
      paste: () => {
        dismissTouch(true);
        void pasteClipboard(true);
      },
      selectAll: () => {
        const range = allText(term.buffer.active, term.cols);
        if (range) startTouchSelection(range);
      },
    };
    // Typing (xterm drops the selection on input), a click elsewhere or a
    // new width ends it; scrolling and new output move the handles.
    const touchSelectionDisposable = term.onSelectionChange(() => {
      if (!touchSelecting) return;
      if (term.hasSelection()) placeTouchUi();
      else dismissTouch(false);
    });
    const touchRenderDisposable = term.onRender(() => placeTouchUi());
    const touchResizeDisposable = term.onResize(() => {
      if (touchSelecting && term.cols !== selectCols) dismissTouch(true);
    });
    // A touch on the terminal is a tap or a swipe, which its touchend tells
    // (onTouchEnd). Anything else outside the bar and the handles ends the
    // selection mode; a mouse's click in the terminal clears the selection
    // as it always does.
    const onTouchUiPointerDown = (ev: PointerEvent) => {
      if (!touchSelecting) return;
      const target = ev.target instanceof Element ? ev.target : null;
      if (target?.closest('[data-touch-ui]')) return;
      if (ev.pointerType === 'touch' && target && terminalRef.current?.contains(target)) return;
      dismissTouch(false);
    };
    window.addEventListener('pointerdown', onTouchUiPointerDown, true);

    // Right-click → paste. preventDefault swallows the platform context menu
    // so the user gets the terminal-style behavior they asked for. A long
    // press on a touch screen comes as a context menu too: it makes the long
    // press (see longPress), unless the timer already did. That one stops
    // here, before xterm's own handler: it moves xterm's text field under the
    // finger and focuses it, which brought a phone's keyboard up over the
    // selection.
    let lastPointerType = '';
    const onPointerDown = (ev: PointerEvent) => { lastPointerType = ev.pointerType; };
    const onContextMenu = (ev: MouseEvent) => {
      ev.preventDefault();
      const touch = IS_MOBILE || lastPointerType === 'touch' || (ev as PointerEvent).pointerType === 'touch';
      if (touch) {
        ev.stopPropagation();
        const timed = pressed;
        pressed = false;
        if (!timed && !pinched) longPress(ev.clientX, ev.clientY);
        return;
      }
      // A program that takes the mouse got this click from xterm (mc selects a
      // file with it), so pasting as well would type the clipboard into it
      // (#369). With the bypass key held, xterm kept the click for the
      // terminal, and it pastes, as Shift+right-click does in PuTTY.
      if (programHasMouse() && !bypassesProgram(ev)) return;
      void pasteClipboard(true);
    };
    // A finger's swipe does what a mouse wheel does (#372). xterm scrolls its
    // scrollback by touch on its own, but gives a program nothing: one on the
    // alternate screen (less, vim) got no arrow keys, and one that takes the
    // mouse (Claude Code's fullscreen view, tmux with the mouse on) no wheel,
    // so on a phone there was no way to scroll back in it. There, each row the
    // finger moves goes to xterm as one line of a wheel, and xterm sends it on
    // as it does a wheel's: as arrow keys, or as the program's wheel reports.
    // A second finger ends the swipe.
    let swipeY: number | null = null;
    let swipeRest = 0;
    // The text size by a pinch, Ctrl + wheel or a trackpad (#372): the saved
    // size of Settings → Terminal configuration (util/terminalFont), so every
    // terminal follows. A pinch's sizes go out in whole steps, at most every
    // ZOOM_EVERY_MS, since each one refits the terminals and resizes them on
    // the server too; its last one goes out when it ends.
    let zoomSize = 0;
    let zoomSent = 0;
    let zoomTimer: number | undefined;
    const sendZoom = () => {
      if (zoomSize === zoomSent) return;
      zoomSent = zoomSize;
      requestFontSize({ size: zoomSize });
    };
    const zoomTick = () => {
      zoomTimer = undefined;
      if (zoomSize === zoomSent) return;
      sendZoom();
      zoomTimer = window.setTimeout(zoomTick, ZOOM_EVERY_MS);
    };
    const zoomFrom = (size: number) => { zoomSize = zoomSent = size; };
    const zoomTo = (size: number) => {
      if (size === zoomSize) return;
      zoomSize = size;
      if (zoomTimer === undefined) zoomTick();
    };
    const zoomDone = () => {
      if (zoomTimer !== undefined) window.clearTimeout(zoomTimer);
      zoomTimer = undefined;
      sendZoom();
    };
    // Two fingers that pinch. From the second finger until the last one is
    // up, xterm gets no moves (it would scroll), nor does the webview (it would
    // zoom the page), and the finger left doesn't swipe.
    let pinch: { apart: number; size: number; moved: boolean } | null = null;
    let pinched = false;
    const fingersApart = (t: TouchList) => Math.hypot(t[0].clientX - t[1].clientX, t[0].clientY - t[1].clientY);
    const endPinch = () => {
      if (!pinch) return;
      pinch = null;
      zoomDone();
    };
    // xterm draws each row as an element of its own, and new output, a
    // selection or a new size makes them anew. A finger's moves and its lift
    // go on to the element it landed on, also once that has left the page,
    // and then nothing above it hears them: a pinch would stop at its first
    // step, a long press would never hear its lift. So the elements under the
    // fingers are listened to as well, for the events that no longer come
    // through the terminal.
    const fingerTargets = new Set<EventTarget>();
    const outside = (ev: Event) => !terminalRef.current?.contains(ev.target as Node);
    const onLostMove = (ev: Event) => { if (outside(ev)) onTouchMove(ev as TouchEvent); };
    const onLostEnd = (ev: Event) => { if (outside(ev)) onTouchEnd(ev as TouchEvent); };
    const followFingers = (touches: TouchList) => {
      for (let i = 0; i < touches.length; i++) {
        const el = touches[i].target;
        if (fingerTargets.has(el)) continue;
        fingerTargets.add(el);
        el.addEventListener('touchmove', onLostMove, { passive: false });
        el.addEventListener('touchend', onLostEnd);
        el.addEventListener('touchcancel', onLostEnd);
      }
    };
    const unfollowFingers = () => {
      fingerTargets.forEach((el) => {
        el.removeEventListener('touchmove', onLostMove);
        el.removeEventListener('touchend', onLostEnd);
        el.removeEventListener('touchcancel', onLostEnd);
      });
      fingerTargets.clear();
    };
    const onTouchStart = (ev: TouchEvent) => {
      cancelPress();
      // A first finger: what came before is over, also if its lift was lost.
      if (ev.touches.length === 1) {
        endPinch();
        pinched = false;
        unfollowFingers();
        followFingers(ev.touches);
        const finger = ev.touches[0];
        pressed = false;
        pressDone = false;
        pressWord = null;
        pressFrom = { x: finger.clientX, y: finger.clientY };
        tapFrom = touchSelecting ? pressFrom : null;
        pressTimer = window.setTimeout(() => {
          if (!pressFrom) return;
          pressed = true;
          longPress(pressFrom.x, pressFrom.y);
        }, LONG_PRESS_MS);
      } else {
        // More fingers: no long press, no tap, and no drag of the selection.
        pressFrom = null;
        pressWord = null;
        tapFrom = null;
        stopSelectScroll();
      }
      if (ev.touches.length === 2) {
        pinched = true;
        swipeY = null;
        followFingers(ev.touches);
        pinch = { apart: Math.max(fingersApart(ev.touches), 1), size: readFontSize(), moved: false };
        zoomFrom(pinch.size);
        return;
      }
      // A third finger ends the pinch.
      endPinch();
      if (pinched) return;
      swipeRest = 0;
      swipeY = ev.touches.length === 1 && (programHasMouse() || term.buffer.active.type === 'alternate')
        ? ev.touches[0].clientY
        : null;
    };
    const onTouchMove = (ev: TouchEvent) => {
      const first = ev.touches[0];
      if (pressFrom && first && Math.hypot(first.clientX - pressFrom.x, first.clientY - pressFrom.y) > TOUCH_SLOP_PX) {
        cancelPress();
        pressFrom = null;
        tapFrom = null;
      }
      // The long press's finger moves the selection; xterm doesn't scroll.
      if (pressWord && first && ev.touches.length === 1) {
        if (ev.cancelable) ev.preventDefault();
        ev.stopPropagation();
        moveFromWord(first.clientX, first.clientY);
        return;
      }
      if (pinched) {
        if (ev.cancelable) ev.preventDefault();
        ev.stopPropagation();
        if (!pinch || ev.touches.length !== 2) return;
        const scale = fingersApart(ev.touches) / pinch.apart;
        // Two fingers that land and rest change nothing.
        if (!pinch.moved && Math.abs(scale - 1) < PINCH_DEAD_ZONE) return;
        pinch.moved = true;
        zoomTo(pinchFontSize(pinch.size, scale));
        return;
      }
      if (swipeY === null) return;
      const screen = term.element?.querySelector('.xterm-screen');
      if (ev.touches.length !== 1 || !screen) {
        swipeY = null;
        return;
      }
      if (ev.cancelable) ev.preventDefault();
      const finger = ev.touches[0];
      // A finger moving down shows what was above: the wheel turned up.
      swipeRest += swipeY - finger.clientY;
      swipeY = finger.clientY;
      const rowHeight = screen.getBoundingClientRect().height / term.rows;
      if (!(rowHeight > 0)) return;
      const lines = Math.trunc(swipeRest / rowHeight);
      if (!lines) return;
      swipeRest -= lines * rowHeight;
      for (let i = 0; i < Math.abs(lines); i++) {
        screen.dispatchEvent(new WheelEvent('wheel', {
          deltaY: Math.sign(lines),
          deltaMode: WheelEvent.DOM_DELTA_LINE,
          clientX: finger.clientX,
          clientY: finger.clientY,
          bubbles: true,
          cancelable: true,
        }));
      }
    };
    const onTouchEnd = (ev: TouchEvent) => {
      cancelPress();
      pressFrom = null;
      // The lift of a long press is no tap: no click, which would clear the
      // selection and bring up the keyboard.
      if (pressDone && ev.type === 'touchend' && ev.cancelable) ev.preventDefault();
      if (ev.touches.length === 0) pressDone = false;
      if (pressWord) {
        pressWord = null;
        stopSelectScroll();
      }
      // A tap, not a swipe (a cancelled touch is the browser's scroll).
      if (tapFrom && ev.type === 'touchend' && ev.touches.length === 0) dismissTouch(true);
      tapFrom = null;
      swipeY = null;
      if (ev.touches.length < 2) endPinch();
      if (ev.touches.length === 0) {
        pinched = false;
        unfollowFingers();
      }
    };
    // A Mac's trackpad pinch comes as WebKit's gesture events, with the scale
    // since it began. iOS sends them too, beside the touches the pinch above
    // follows, so there they are only cancelled (they'd zoom the page).
    let gesture: { size: number; moved: boolean } | null = null;
    const onGestureStart = (ev: Event) => {
      ev.preventDefault();
      if (IS_IOS || pinched) return;
      gesture = { size: readFontSize(), moved: false };
      zoomFrom(gesture.size);
    };
    const onGestureChange = (ev: Event) => {
      ev.preventDefault();
      const scale = (ev as Event & { scale?: unknown }).scale;
      if (!gesture || typeof scale !== 'number') return;
      if (!gesture.moved && Math.abs(scale - 1) < PINCH_DEAD_ZONE) return;
      gesture.moved = true;
      zoomTo(pinchFontSize(gesture.size, scale));
    };
    const onGestureEnd = (ev: Event) => {
      ev.preventDefault();
      if (!gesture) return;
      gesture = null;
      zoomDone();
    };
    // Ctrl + wheel over the terminal, as in Windows Terminal (⌘ + wheel on a
    // Mac as well), instead of a scroll. A mouse wheel's notch is one size. A
    // trackpad's pinch on Windows comes as a run of short Ctrl + wheel moves:
    // that follows the fingers like a pinch, from the size the run began at.
    let wheelRun: { size: number; px: number; at: number } | null = null;
    const onZoomWheel = (ev: WheelEvent) => {
      if (!(ev.ctrlKey || (IS_MAC && ev.metaKey)) || !ev.deltaY) return;
      if (ev.cancelable) ev.preventDefault();
      ev.stopPropagation();
      if (gesture) return;
      if (ev.deltaMode !== WheelEvent.DOM_DELTA_PIXEL || Math.abs(ev.deltaY) >= WHEEL_NOTCH_PX) {
        wheelRun = null;
        requestFontSize({ step: ev.deltaY < 0 ? 1 : -1 });
        return;
      }
      const now = performance.now();
      if (!wheelRun || now - wheelRun.at > WHEEL_RUN_GAP_MS) {
        wheelRun = { size: readFontSize(), px: 0, at: now };
        zoomFrom(wheelRun.size);
      }
      wheelRun.at = now;
      wheelRun.px += ev.deltaY;
      zoomTo(keepInPinchRange(wheelRun.size, wheelRun.size - wheelRun.px / WHEEL_PX_PER_SIZE));
    };
    // A key held down while the focus moved here (Enter on a panel's close
    // button) goes on repeating into the terminal. It wasn't pressed for the
    // shell, so its repeats are dropped until a key goes down here. Keys an
    // input method takes (keyCode 229) are left alone: it has used them before
    // they get here, and xterm reads what it typed from its field afterwards.
    let noKeySinceFocus = false;
    const onTextareaFocus = () => { noKeySinceFocus = true; };
    term.textarea?.addEventListener('focus', onTextareaFocus);
    // The terminal's shortcuts (util/shortcuts; Settings → Keyboard
    // shortcuts): another terminal, close it, the search chip, the command
    // history, clear, copy, paste, select all. Taken here, before xterm turns
    // a key into input, so a key the shell uses can be set as well (Ctrl+C to
    // copy, say). Only the terminal with the keyboard sees its keys, so split
    // panes and tabs don't all act on one press. Returns false for keys used
    // here, true for keys left to the webview's own copy or paste, and
    // undefined for any other key.
    //
    // By default they're Ctrl+Shift combinations (⌘ on a Mac), which xterm
    // gives the program nothing for, so plain Ctrl+A (start of line), Ctrl+C
    // (SIGINT), Ctrl+R (reverse-i-search) and Ctrl+F (a page forward in less
    // and vim) keep going to it. Once the shell has ended, the keys to close
    // the terminal and open another work without Shift too. The webview's own
    // reload on Ctrl+Shift+R is cancelled app-wide (main.tsx). Clear is the
    // key other terminals use for it (WezTerm, Konsole, Warp).
    const runShortcut = (ev: KeyboardEvent): boolean | undefined => {
      const combo = comboOf(ev);
      if (!combo) return undefined;
      const action = shortcutFor(combo, TERMINAL_SHORTCUTS, shellEndedRef.current ? WITHOUT_SHIFT_ONCE_ENDED : []);
      if (!action) {
        // A key the webview copies or pastes with by itself, which isn't set
        // for that: it does nothing here.
        if (isWebviewEditKey(combo)) {
          ev.preventDefault();
          return false;
        }
        return undefined;
      }
      if (leftToWebview(action, combo)) return true;
      if (!runAction(action, combo, !ev.repeat)) return true;
      ev.preventDefault();
      return false;
    };
    // An action, on its keys or its click. False when it leaves them to the
    // terminal after all (copy, with nothing selected).
    const runAction = (action: ShortcutAction, combo: Combo, first: boolean): boolean => {
      switch (action) {
        case 'closeTerminal':
          if (first) onCloseRef.current?.();
          break;
        case 'newTerminal':
          if (first) onNewTerminalRef.current?.();
          break;
        case 'find':
          setShowSearch(true);
          // If already open, refocus the input so a second press selects the
          // existing query for a quick overwrite.
          requestAnimationFrame(() => {
            searchInputRef.current?.focus();
            searchInputRef.current?.select();
          });
          break;
        case 'history':
          setShowHistory(true);
          break;
        case 'clear':
          if (first) clearTerminal(terminalId);
          break;
        case 'selectAll':
          if (first) term.selectAll();
          break;
        case 'copy':
          // With nothing selected, keys the program would get go on to it:
          // Ctrl+C set to copy still stops a program, as in Windows Terminal.
          // After a copy on such keys the selection goes, so the next press
          // reaches the program again.
          if (!selectedText().trim()) {
            if (reachesTerminal(combo)) return false;
          } else if (first) {
            void copySelectionIfAny();
            if (reachesTerminal(combo)) term.clearSelection();
          }
          break;
        case 'paste':
          // The clipboard's text, through the same checks as a right-click's.
          if (first) void pasteClipboard(false);
          break;
      }
      return true;
    };
    // A middle click set for one of these actions (none by default): on the
    // terminal under the pointer, even one without the keyboard (a split's
    // other pane). Taken in the capture phase, before xterm sends it to a
    // program that takes the mouse (htop, vim) or, on Linux, pastes the
    // selected text with it; the wheel button's own scrolling doesn't start,
    // and the focus stays where it was. It acts on the button's release, as a
    // browser's middle click does, and not at all when the pointer left the
    // terminal before. Copy with nothing selected leaves the click to the
    // terminal, as it does its keys.
    let clickTaken = false;
    const clickAction = (ev: MouseEvent): ShortcutAction | null => {
      const action = matchClick(ev, TERMINAL_SHORTCUTS);
      return action === 'copy' && !selectedText().trim() ? null : action;
    };
    const onMiddleDown = (ev: MouseEvent) => {
      clickTaken = ev.button === 1 && !!clickAction(ev);
      if (!clickTaken) return;
      ev.preventDefault();
      ev.stopPropagation();
    };
    const onMiddleUp = (ev: MouseEvent) => {
      if (ev.button !== 1 || !clickTaken) return;
      ev.preventDefault();
      ev.stopPropagation();
    };
    const onMiddleClick = (ev: MouseEvent) => {
      if (ev.button !== 1 || !clickTaken) return;
      clickTaken = false;
      ev.preventDefault();
      ev.stopPropagation();
      const action = clickAction(ev);
      if (action) runAction(action, { ctrl: ev.ctrlKey, alt: ev.altKey, shift: ev.shiftKey, meta: ev.metaKey, key: 'Middle' }, true);
    };
    term.attachCustomKeyEventHandler((ev) => {
      // A held key's repeats (see noKeySinceFocus).
      if (ev.type === 'keydown' && !ev.repeat) noKeySinceFocus = false;
      if (noKeySinceFocus && ev.repeat && !ev.isComposing && ev.keyCode !== 229) {
        ev.preventDefault();
        return false;
      }
      if (ev.type === 'keydown') {
        const used = runShortcut(ev);
        if (used !== undefined) return used;
      }
      // ^_ (see isUnderscoreKey). No Alt or Meta: those combinations aren't ^_,
      // and with Ctrl+Alt the layout may be typing the character. No letter key:
      // those are xterm's, by keyCode, so Hebrew's Q key, which types /, stays ^Q.
      // Nor the \ key without Shift, where a few layouts type /: Ctrl on it stays
      // ^\, the quit signal. With Shift xterm has no ^\ there, so Ctrl+Shift on
      // it is ^_ where Shift types / (Russian, Ukrainian and others). Repeats go
      // out as any held key's do. Keyup and keypress send nothing with Ctrl down.
      if (
        ev.type === 'keydown' && ev.ctrlKey && !ev.altKey && !ev.metaKey &&
        isUnderscoreKey(ev.key) && !(ev.keyCode >= 65 && ev.keyCode <= 90) &&
        !(ev.keyCode === 220 && !ev.shiftKey)
      ) {
        ev.preventDefault();
        // What xterm does for a typed key before it sends the data.
        term.scrollToBottom();
        term.clearSelection();
        // A word still being composed goes first, as with the key bar's keys.
        const send = () => { flushComposition(); handleData('\x1f'); };
        if (compositionEndingRef.current) setTimeout(send); else send();
        return false;
      }
      return true;
    });
    // In the capture phase, before xterm's own handlers: with mouse tracking
    // on (htop, vim) those send the click to the program and stop it there.
    // The new-terminal click goes first, so it can keep the copy out.
    terminalRef.current.addEventListener('mousedown', onNewTerminalClick, true);
    terminalRef.current.addEventListener('mousedown', onMiddleDown, true);
    terminalRef.current.addEventListener('mouseup', onMiddleUp, true);
    terminalRef.current.addEventListener('auxclick', onMiddleClick, true);
    terminalRef.current.addEventListener('mousedown', onMouseDown, true);
    document.addEventListener('mouseup', onDocMouseUp, true);
    window.addEventListener('blur', onWindowBlur);
    terminalRef.current.addEventListener('pointerdown', onPointerDown, true);
    terminalRef.current.addEventListener('contextmenu', onContextMenu, true);
    terminalRef.current.addEventListener('paste', onPasteEvent, true);
    // Before xterm's own touch handlers too; touchmove can't be passive, it
    // keeps the swipe from scrolling the page.
    terminalRef.current.addEventListener('touchstart', onTouchStart, { capture: true, passive: true });
    terminalRef.current.addEventListener('touchmove', onTouchMove, { capture: true, passive: false });
    terminalRef.current.addEventListener('touchend', onTouchEnd, true);
    terminalRef.current.addEventListener('touchcancel', onTouchEnd, true);
    terminalRef.current.addEventListener('gesturestart', onGestureStart, { capture: true, passive: false });
    terminalRef.current.addEventListener('gesturechange', onGestureChange, { capture: true, passive: false });
    terminalRef.current.addEventListener('gestureend', onGestureEnd, { capture: true, passive: false });
    // Before xterm's own wheel handler, which would scroll.
    terminalRef.current.addEventListener('wheel', onZoomWheel, { capture: true, passive: false });
    // A paste from outside the terminal (see TERMINAL_PASTE). Text only to be
    // pasted (the Library's Paste, the AI's Insert) was asked about as a
    // paste; where each of its lines would run as it lands, that is asked
    // too, before anything goes in.
    const pasteRequested = async (text: string, enter: boolean) => {
      const lines = pasteLines(text);
      if (!enter && lines.length > 1 && !term.modes.bracketedPasteMode && !(await askLinesRun(lines, t('Paste and run')))) return;
      pasteRequestRef.current = { enter };
      try {
        term.paste(text);
      } finally {
        pasteRequestRef.current = null;
      }
    };
    // Only the view that owns the PTY takes it: a Wall tile would send the
    // text again.
    const onPasteRequest = (e: Event) => {
      const { terminalId: target, text, enter } = (e as CustomEvent<TerminalPaste>).detail;
      if (attachOnly || target !== terminalId) return;
      void pasteRequested(text, enter);
    };
    window.addEventListener(TERMINAL_PASTE, onPasteRequest);
    const onClearRequest = (e: Event) => {
      if ((e as CustomEvent<string>).detail === terminalId) clearLocalTerminalRef.current();
    };
    window.addEventListener(TERMINAL_CLEAR, onClearRequest);
    // The last `count` lines of the buffer, scrollback included, a wrapped
    // line rebuilt into one as buildSelectedText does. The blank lines at the
    // end (the rows under the prompt) are left out.
    const readTail = (count: number): string => {
      const buf = term.buffer.active;
      const lines: string[] = [];
      let text = '';
      for (let y = buf.length - 1; y >= 0 && lines.length < count; y--) {
        const line = buf.getLine(y);
        if (!line) continue;
        text = line.translateToString(true) + text;
        // A wrapped row goes on from the one above it.
        if (line.isWrapped && y > 0) continue;
        if (lines.length > 0 || text.trim()) lines.push(text);
        text = '';
      }
      return lines.reverse().join('\n');
    };
    // A read from outside the terminal (see TERMINAL_READ). The view that owns
    // the PTY answers, as for a paste: a Wall tile holds only what came since
    // it opened.
    const onReadRequest = (e: Event) => {
      const { requestId, terminalId: target, what, lines } = (e as CustomEvent<TerminalRead>).detail;
      if (attachOnly || target !== terminalId) return;
      const text = what === 'selection'
        ? buildSelectedText().replace(/\n+$/, '')
        : readTail(lines > 0 ? Math.floor(lines) : 0);
      window.dispatchEvent(new CustomEvent<TerminalReadReply>(TERMINAL_READ_REPLY, { detail: { requestId, terminalId, text } }));
    };
    window.addEventListener(TERMINAL_READ, onReadRequest);

    // Handle Resize, once the size has settled (PTY_SIZE_SETTLE_MS).
    let sizeTimer = 0;
    const onResizeDisposable = term.onResize(() => {
      // xterm moves the hidden field that takes the typing when the cursor
      // moves, not when the size changes. In a terminal made shorter (the
      // keyboard opened, a phone turned or folded) it was left below the box,
      // and the next key had the browser scroll the box down to it: the
      // terminal was blank until the server echoed something, which it doesn't
      // at a password prompt.
      (term as any)._core?._syncTextArea?.();
      window.clearTimeout(sizeTimer);
      sizeTimer = window.setTimeout(() => {
        if (!attachOnly && (wallTiles.get(terminalId) ?? 0) > 0) return;
        sendPtySize(terminalId, term.cols, term.rows);
      }, PTY_SIZE_SETTLE_MS);
    });
    // The session tab's view: the Wall tile that set the size has closed.
    const onWallTileClosed = (e: Event) => {
      if ((e as CustomEvent<string>).detail !== terminalId) return;
      if ((wallTiles.get(terminalId) ?? 0) > 0) return;
      sendPtySize(terminalId, term.cols, term.rows);
    };
    if (attachOnly) wallTiles.set(terminalId, (wallTiles.get(terminalId) ?? 0) + 1);
    else window.addEventListener(WALL_TILE_CLOSED, onWallTileClosed);

    // What this view drew of the output goes back (DRAWN_REPORT_MS): one
    // call while output comes, none when it doesn't. A Wall tile doesn't
    // tell; the session tab's view does.
    let drawnBytes = 0;
    let drawnTimer = 0;
    const drew = (n: number) => {
      drawnBytes += n;
      if (drawnTimer) return;
      drawnTimer = window.setTimeout(() => {
        drawnTimer = 0;
        invoke('terminal_drawn', { terminalId, bytes: drawnBytes }).catch(() => {});
        drawnBytes = 0;
      }, DRAWN_REPORT_MS);
    };

    // Handle Output with proper async cleanup for StrictMode
    const unlistenPromise = listen(`terminal-output-${terminalId}`, (event: any) => {
      if (frozenRef.current) return;
      // The backend now coalesces output and sends it base64-encoded (was a raw
      // JSON byte array — ~4x larger and one event per SSH packet, which flooded
      // this main-thread handler and froze the tab on big output). Decode back
      // to bytes; xterm buffers any multibyte sequence split across batches.
      const data = decodeOutput(event.payload as string);
      for (const piece of writePieces(data)) {
        if (attachOnly) {
          term.write(piece);
        } else {
          // Drawn once xterm has taken it in; also when xterm turned it away
          // (past its own limit), so the count stays true.
          try { term.write(piece, () => drew(piece.length)); } catch { drew(piece.length); }
        }
      }
      // Keep a short tail of decoded output so command-history capture can
      // recognize a no-echo password prompt and skip the typed secret.
      try {
        const txt = new TextDecoder().decode(data.length > PROMPT_TAIL ? data.subarray(data.length - PROMPT_TAIL) : data);
        const combined = recentOutputRef.current + txt;
        recentOutputRef.current = combined.length > 512 ? combined.slice(-512) : combined;
        showPasswordButton(awaitsPassword(recentOutputRef.current, commandBufRef.current));
      } catch { /* decode hiccup on a split multibyte chunk — ignore */ }
    });
    // What was held for it while it moved comes once it listens here.
    if (arrival) void unlistenPromise.then(() => releaseTerminalOutput(terminalId));

    // Moving to another window (util/detach): the backend holds the output
    // from here on, this view draws what came before, then hands over its
    // screen and stops; back here (thaw) when the move breaks off.
    const unexport = attachOnly ? () => {} : exportTerminal(terminalId, {
      blocked: () => (openingRef.current || cancelOwnRef.current || !openedRef.current
        ? t('This terminal is still opening.')
        : null),
      freeze: async () => {
        await holdTerminalOutput(terminalId);
        frozenRef.current = true;
        try {
          await new Promise<void>((resolve) => term.write('', resolve));
          // What it drew is told now: the backend waits for that.
          window.clearTimeout(drawnTimer);
          drawnTimer = 0;
          if (drawnBytes) invoke('terminal_drawn', { terminalId, bytes: drawnBytes }).catch(() => {});
          drawnBytes = 0;
          const { SerializeAddon } = await import('@xterm/addon-serialize');
          const serializer = new SerializeAddon();
          term.loadAddon(serializer);
          let data: string;
          try {
            data = serializer.serialize() + unserializedModes(term);
          } finally {
            serializer.dispose();
          }
          return {
            data,
            cols: term.cols,
            rows: term.rows,
            shellEnded: shellEndedRef.current,
            ownConn: shellConnRef.current === ownConn ? ownConn : null,
            recent: recentOutputRef.current,
          };
        } catch (e) {
          frozenRef.current = false;
          await releaseTerminalOutput(terminalId);
          throw e;
        }
      },
      thaw: async () => {
        frozenRef.current = false;
        markLeaving([terminalId], false);
        await releaseTerminalOutput(terminalId);
      },
    });

    // Coalesce resize bursts via rAF, and skip the refit on hidden tabs
    // so SIGWINCH doesn't leak to background PTYs (the become-visible
    // effect refits when the tab is shown again).
    let rafId = 0;
    const resizeObserver = new ResizeObserver(() => {
      if (!xtermRef.current) return;
      if (!shownRef.current) return;
      // A terminal at its bottom stays there. On a phone, the box changing
      // while output comes in (the key bar back after a reconnect, the
      // keyboard) is at times taken by xterm for the user scrolling up, and
      // the view then stops following what comes in: a reconnected session
      // kept showing the old one's last lines, its new prompt out of sight
      // below. Put it back at the bottom once the change has settled.
      const buf = xtermRef.current.buffer.active;
      if (buf.viewportY === buf.baseY) {
        requestAnimationFrame(() => requestAnimationFrame(() => xtermRef.current?.scrollToBottom()));
      }
      if (rafId) return; // a rAF is already queued; coalesce
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        if (!xtermRef.current) return;
        if (!shownRef.current) return;
        try {
          fitAddon.fit();
          const t = xtermRef.current;
          t.refresh(0, Math.max(0, t.rows - 1));
        } catch { /* swallow — xterm tolerates transient 0×0 sizes */ }
      });
    });
    resizeObserver.observe(terminalRef.current);
    
    // Handle Settings Change — font size and face apply live to open terminals.
    let fontDisposed = false;
    const handleSettingsChange = () => {
      // Program titles on or off.
      titles.refresh();
      // So does the scrollback; fewer lines than the terminal holds drops the
      // oldest ones.
      const scrollback = readScrollback();
      if (term.options.scrollback !== scrollback) term.options.scrollback = scrollback;
      // And the colours.
      const theme = readScheme().theme;
      if (JSON.stringify(term.options.theme) !== JSON.stringify(theme)) {
        term.options.theme = theme;
        setTermBg(theme.background ?? '#09090b');
      }
      const boldBright = readBoldBright();
      if (term.options.drawBoldTextInBrightColors !== boldBright) term.options.drawBoldTextInBrightColors = boldBright;
      const contrast = readMinContrast() ? READABLE_CONTRAST : 1;
      if (term.options.minimumContrastRatio !== contrast) term.options.minimumContrastRatio = contrast;
      const size = readFontSize();
      const family = fontFamilyCss(readFontFamily());
      if (term.options.fontSize === size && term.options.fontFamily === family) return;
      const apply = () => {
        if (fontDisposed) return;
        // A newer change may have loaded first — never let this older one
        // overwrite it.
        if (readFontSize() !== size || fontFamilyCss(readFontFamily()) !== family) return;
        term.options.fontSize = size;
        term.options.fontFamily = family;
        try {
          fitAddon.fit();
          term.refresh(0, Math.max(0, term.rows - 1));
        } catch { /* hidden tab (0×0) — the ResizeObserver refits on show */ }
      };
      // Wait until the face is ready so xterm measures the real glyph width,
      // not the fallback's (a mis-measured cell leaves gaps or overlaps).
      const fonts = (document as any).fonts;
      if (fonts?.load) Promise.all([fonts.load(`${size}px ${family}`), fonts.load(`bold ${size}px ${family}`)]).then(apply, apply);
      else apply();
    };
    window.addEventListener('submarine-settings-changed', handleSettingsChange);
    // Apply the saved face now (no-op when it's the default stack).
    handleSettingsChange();

    // ── Mobile QoL ───────────────────────────────────────────────────────────
    // Capture the container ref here so the listener add/remove calls and the
    // cleanup closure all reference the same element — the live ref can flip
    // to null between mount and cleanup if React tears the subtree down out
    // of order, and we'd leak event handlers in that case.
    const container = terminalRef.current;
    // On soft-keyboard open (`visualViewport.resize` shrinks) refit so xterm's
    // row count matches the now-shorter visible area and scroll to the
    // prompt so the cursor row sits just above the kb.
    //
    // We deliberately do NOT hook mousedown / touchstart here. Those fire at
    // the START of a selection drag, and a scrollToBottom() there yanks the
    // viewport out from under the user's finger and destroys the selection
    // anchor (v0.2.30-v0.2.31 regression). xterm already scrolls on user
    // keystrokes via `scrollOnUserInput` (default true) and on PTY writes,
    // so tapping to focus + typing already reveals the prompt without our
    // help. This handler is what actually implements "keyboard opens →
    // prompt in view" and is the only trigger we want.
    //
    // No-op on desktop: visualViewport.resize doesn't fire from window resizes,
    // only virtual-keyboard / pinch-zoom.
    const scrollPromptIntoView = () => {
      requestAnimationFrame(() => {
        try { fitAddon.fit(); } catch { /* terminal not ready */ }
        term.scrollToBottom();
      });
    };

    let lastVvHeight = window.visualViewport?.height ?? window.innerHeight;
    const onVvResize = () => {
      const h = window.visualViewport?.height ?? window.innerHeight;
      // The height is followed by all, or a terminal that was hidden while the
      // keyboard closed would miss its next opening. Only the terminal being
      // typed in moves: a shown pane beside it refits with its box and keeps
      // its place, and a hidden one must not refit, or its server is told a
      // new size and its shell redraws for nobody. `isActive` alone is true
      // for the front tab of a session behind others, `shown` isn't.
      if (h < lastVvHeight - 80 && isActiveRef.current && shownRef.current) {
        // Drop ≥80px almost always means the soft keyboard opened (not a
        // small browser-UI reflow). 80px is comfortably above the URL-bar
        // collapse delta on Chrome/Android.
        scrollPromptIntoView();
      }
      lastVvHeight = h;
    };
    window.visualViewport?.addEventListener('resize', onVvResize);

    return () => {
      fontDisposed = true;
      if (blinkTimer !== null) window.clearTimeout(blinkTimer);
      blinkAfterProgram.dispose();
      blinkTextarea?.removeEventListener('focus', markUsed);
      blinkHost.removeEventListener('mousedown', markUsed);
      window.removeEventListener('submarine-settings-changed', handleSettingsChange);
      resizeObserver.disconnect();
      onDataDisposable.dispose();
      onBinaryDisposable.dispose();
      titleDisposable.dispose();
      titlesRef.current = null;
      if (titles.dispose()) onTitleRef.current?.(terminalId, "");
      term.textarea?.removeEventListener("compositionupdate", onCompositionUpdate);
      term.textarea?.removeEventListener("compositionend", onCompositionEnd);
      term.element?.removeEventListener("keydown", onAndroidKeyDown, true);
      term.textarea?.removeEventListener("input", onAndroidInput);
      detachImeGuard?.();
      term.textarea?.removeEventListener('focus', onTextareaFocus);
      if (inputRef.current === handleData) inputRef.current = null;
      onResizeDisposable.dispose();
      cancelPress();
      stopSelectScroll();
      touchSelectionDisposable.dispose();
      touchRenderDisposable.dispose();
      touchResizeDisposable.dispose();
      window.removeEventListener('pointerdown', onTouchUiPointerDown, true);
      touchSelectRef.current = null;
      // Gone before its shell was asked for: none is opened.
      window.clearTimeout(openTimer);
      window.clearTimeout(sizeTimer);
      window.clearTimeout(drawnTimer);
      if (container) {
        container.removeEventListener('mousedown', onNewTerminalClick, true);
        container.removeEventListener('mousedown', onMiddleDown, true);
        container.removeEventListener('mouseup', onMiddleUp, true);
        container.removeEventListener('auxclick', onMiddleClick, true);
        container.removeEventListener('mousedown', onMouseDown, true);
        container.removeEventListener('pointerdown', onPointerDown, true);
        container.removeEventListener('contextmenu', onContextMenu, true);
        container.removeEventListener('paste', onPasteEvent, true);
        container.removeEventListener('touchstart', onTouchStart, true);
        container.removeEventListener('touchmove', onTouchMove, true);
        container.removeEventListener('touchend', onTouchEnd, true);
        container.removeEventListener('touchcancel', onTouchEnd, true);
        container.removeEventListener('gesturestart', onGestureStart, true);
        container.removeEventListener('gesturechange', onGestureChange, true);
        container.removeEventListener('gestureend', onGestureEnd, true);
        container.removeEventListener('wheel', onZoomWheel, true);
      }
      if (zoomTimer !== undefined) window.clearTimeout(zoomTimer);
      unfollowFingers();
      document.removeEventListener('mouseup', onDocMouseUp, true);
      window.removeEventListener('blur', onWindowBlur);
      window.removeEventListener(TERMINAL_PASTE, onPasteRequest);
      window.removeEventListener(TERMINAL_CLEAR, onClearRequest);
      window.removeEventListener(TERMINAL_READ, onReadRequest);
      window.visualViewport?.removeEventListener('resize', onVvResize);
      if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
      unlistenPromise.then(unlisten => unlisten());
      searchAddon.dispose();
      searchAddonRef.current = null;
      rendererRef.current = null;
      renderer.dispose();
      disposeTerminal(term);
      // Only the PTY owner tears the backend PTY down on unmount.
      // Attach-only viewers unmount without closing so the primary
      // xterm (in the session tab) keeps working.
      if (!attachOnly) {
        unexport();
        // Gone to another window (util/detach): its shell and its own login
        // go on there.
        const moved = isLeaving(terminalId);
        if (moved) markLeaving([terminalId], false);
        // Keys kept for a shell still opening go nowhere: it opens for no
        // one, and what they do there would go unseen. That shell is closed
        // once it's open (keepShell): the close below comes too early for it.
        releaseInputRef.current?.(false);
        if (shellViews.get(terminalId) === viewRef.current) shellViews.delete(terminalId);
        if (takesPasteAsBlock.get(terminalId) === pasteAsBlock) takesPasteAsBlock.delete(terminalId);
        if (!moved) {
          invoke('close_terminal', { terminalId }).catch(console.error);
          closeOwn();
        }
        window.removeEventListener(WALL_TILE_CLOSED, onWallTileClosed);
        ptySizes.delete(terminalId);
      } else {
        const left = (wallTiles.get(terminalId) ?? 1) - 1;
        if (left > 0) wallTiles.set(terminalId, left);
        else wallTiles.delete(terminalId);
        window.dispatchEvent(new CustomEvent(WALL_TILE_CLOSED, { detail: terminalId }));
      }
    };
  }, [sessionId, terminalId]);

  // Local presentation only: never send input or reset the terminal modes.
  // xterm keeps the row with the cursor; everything else goes, for good.
  const clearLocalTerminal = () => {
    const term = xtermRef.current;
    if (!term) return;
    // Full-screen applications own their alternate-screen layout. Clearing
    // it locally would leave their idea of the screen out of sync.
    if (term.buffer.active.type === 'alternate') {
      notify(t("Not while a full-screen app runs"), 'err');
      return;
    }
    searchAddonRef.current?.clearDecorations?.();
    term.clearSelection();
    term.clear();
    notify(t("Cleared"));
  };
  // The clear request's listener lives as long as the xterm; it calls the
  // latest one (its texts follow the language).
  const clearLocalTerminalRef = useRef(clearLocalTerminal);
  clearLocalTerminalRef.current = clearLocalTerminal;

  return (
    // flex-col so the MobileKeyBar can pin to the bottom of the terminal
    // pane (between xterm and the system soft keyboard). On desktop the bar
    // isn't rendered at all, so the xterm child claims the full height as
    // before.
    <div className="theme-dark h-full w-full p-2 pr-2 pb-0 relative flex flex-col" style={{ background: termBg }}>
      <div
        ref={terminalRef}
        // `clip` where the web view has it (iOS 16+): a box with `hidden` can
        // still be scrolled by the browser, to a field in it that is typed in.
        className="flex-1 min-h-0 w-full overflow-hidden overflow-clip select-text"
      />
      {/* The long press's handles and bar (see touchUi). Pressing them
          doesn't take the focus, so the soft keyboard stays up. A handle's
          box is a 40 px touch area; the drop in it points at its cell's
          corner. tabIndex makes the box a tap target for the browser's touch
          adjustment, which otherwise gives a finger on it to the terminal
          or a button nearby (its mousedown is cancelled: no focus). */}
      {touchUi && (['start', 'end'] as const).map((which) => {
        const at = touchUi[which];
        if (!at) return null;
        const hangsLeft = (which === 'start') !== at.flip;
        return (
          <div
            key={which}
            data-touch-ui
            data-touch-handle={which}
            tabIndex={-1}
            aria-hidden="true"
            onPointerDown={(e) => grabHandle(e, which, at)}
            onMouseDown={(e) => e.preventDefault()}
            style={{ left: at.x - (hangsLeft ? TOUCH_HANDLE_REACH : 40 - TOUCH_HANDLE_REACH), top: at.y - 4, touchAction: 'none' }}
            className="absolute z-30 w-10 h-10 outline-none"
          >
            <span className={`absolute left-3 top-1 w-4 h-4 bg-primary rounded-full ${hangsLeft ? 'rounded-tr-none' : 'rounded-tl-none'}`} />
          </div>
        );
      })}
      {touchUi && (touchUi.copy || !disabled) && (
        <div
          ref={touchMenuRef}
          data-touch-ui
          role="toolbar"
          onPointerDown={(e) => e.preventDefault()}
          onMouseDown={(e) => e.preventDefault()}
          style={{ left: touchUi.menu.x, top: touchUi.menu.y }}
          className={`absolute z-30 max-w-[calc(100%-16px)] flex items-center divide-x divide-white/10 rounded-lg bg-zinc-800 border border-white/15 shadow-xl overflow-hidden ${touchUi.menu.below ? '' : '-translate-y-full'}`}
        >
          {touchUi.copy && (
            <button type="button" data-touch-copy onClick={() => touchSelectRef.current?.copy()} className={TOUCH_MENU_BUTTON}>
              <Copy size={15} className="text-primary shrink-0" />
              {t('Copy')}
            </button>
          )}
          {!disabled && (
            <button type="button" data-paste-button onClick={() => touchSelectRef.current?.paste()} className={TOUCH_MENU_BUTTON}>
              <ClipboardPaste size={15} className="text-primary shrink-0" />
              {t('Paste')}
            </button>
          )}
          {touchUi.copy && (
            <button type="button" data-touch-select-all onClick={() => touchSelectRef.current?.selectAll()} className={TOUCH_MENU_BUTTON}>
              <TextSelect size={15} className="text-primary shrink-0" />
              {t('Select all')}
            </button>
          )}
        </div>
      )}
      {/* Search chip — floats above xterm; positioned inside the outer
          flex column so it never displaces the terminal grid. Absolute
          top-2 right-2 keeps it clear of the disconnected badge (which
          centers) and the clipboard toast (bottom-right). */}
      {showSearch && (
        <div className="absolute top-2 right-2 z-20 flex items-center gap-1 rounded-md bg-zinc-800 border border-white/10 px-1.5 py-1 shadow-lg">
          <input
            ref={searchInputRef}
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              // Keys typed here stay here (stopPropagation below): none of
              // them may reach the page's other key handlers.
              if (e.key === 'Escape') {
                e.preventDefault();
                setQuery('');
                closeSearch();
              } else if (e.key === 'Enter') {
                e.preventDefault();
                runFind(e.shiftKey ? 'prev' : 'next');
              } else if (matchShortcut(e.nativeEvent, FIND)) {
                // The find key again: select the query to type over it.
                e.preventDefault();
                (e.currentTarget as HTMLInputElement).select();
              }
              e.stopPropagation();
            }}
            placeholder={t('Find')}
            className="bg-transparent outline-none text-[12px] text-zinc-100 placeholder:text-zinc-500 w-40 px-1"
          />
          <button
            type="button"
            onClick={() => runFind('prev')}
            title={t('Previous match (Shift+Enter)')}
            className="px-1.5 py-0.5 text-[11px] text-zinc-300 hover:text-white hover:bg-white/5 rounded"
          >
            {'↑'}
          </button>
          <button
            type="button"
            onClick={() => runFind('next')}
            title={t('Next match (Enter)')}
            className="px-1.5 py-0.5 text-[11px] text-zinc-300 hover:text-white hover:bg-white/5 rounded"
          >
            {'↓'}
          </button>
          <button
            type="button"
            onClick={() => { setQuery(''); closeSearch(); }}
            title={t('Close (Esc)')}
            className="px-1.5 py-0.5 text-[11px] text-zinc-400 hover:text-white hover:bg-white/5 rounded"
          >
            {'✕'}
          </button>
        </div>
      )}
      {atPasswordPrompt && !disabled && !showSearch && (
        <div className="absolute top-2 right-2 z-20 flex flex-col items-end gap-1 max-w-[calc(100%-1rem)]">
          <button
            type="button"
            onClick={() => (passwordMenu ? setPasswordMenu(null) : void openPasswordMenu())}
            aria-haspopup="menu"
            aria-expanded={!!passwordMenu}
            title={t('Type a saved password at this prompt (no Enter)')}
            className="flex items-center gap-1.5 rounded-md bg-zinc-800 border border-white/10 px-2 py-1 shadow-lg text-[11px] text-zinc-200 hover:text-white hover:border-primary/40"
          >
            <KeyRound size={12} className="text-primary shrink-0" />
            <span className="whitespace-nowrap">{t('Saved password')}</span>
          </button>
          {passwordMenu && (
            <div
              role="menu"
              aria-label={t('Saved passwords')}
              onKeyDown={(e) => { if (e.key === 'Escape') { e.stopPropagation(); setPasswordMenu(null); xtermRef.current?.focus(); } }}
              className="w-64 max-w-full max-h-60 overflow-y-auto rounded-md bg-zinc-900 border border-white/10 shadow-xl p-1"
            >
              {passwordMenu.length === 0 ? (
                <div className="px-2 py-1.5 text-[11px] text-zinc-400">
                  {t('No saved passwords. Save one with the server or under Logins.')}
                </div>
              ) : passwordMenu.map((p) => (
                <button
                  key={p.serverId != null ? `s${p.serverId}` : `c${p.credentialId}`}
                  type="button"
                  role="menuitem"
                  onClick={() => void typeSavedPassword(p)}
                  className="w-full text-left px-2 py-1.5 rounded hover:bg-white/[0.06] focus:bg-white/[0.06] focus:outline-none"
                >
                  <div className="text-[11.5px] text-zinc-100 truncate">{p.label}</div>
                  {p.detail && <div className="text-[10px] text-zinc-500 truncate">{p.detail}</div>}
                </button>
              ))}
            </div>
          )}
        </div>
      )}
      {showKeyBar && (
        <MobileKeyBar
          modifiers={modifiers}
          onToggleModifier={toggleModifier}
          onSpecialKey={sendSpecialKey}
        />
      )}
      {/* Clipboard toast — bottom-right of the terminal pane, never wider
          than the pane (a split or a wide tool panel can leave it narrow).
          Pointer-events off so a stray hover never blocks selection /
          right-click. */}
      {toast && (
        <div className={`absolute bottom-3 right-3 z-20 pointer-events-none ${toast.long ? 'max-w-[min(28rem,calc(100%-1.5rem))]' : 'max-w-[calc(100%-1.5rem)]'}`}>
          <span
            role={toast.long ? 'status' : undefined}
            className={`block ${toast.long ? 'whitespace-normal leading-snug' : 'truncate'} px-2.5 py-1 rounded text-[11.5px] font-mono border ${
              toast.tone === 'err'
                ? 'bg-rose-500/15 border-rose-500/30 text-rose-300'
                : toast.tone === 'info'
                  ? 'bg-zinc-900/95 border-white/10 text-zinc-200'
                  : 'bg-emerald-500/15 border-emerald-500/30 text-emerald-300'
            }`}
          >
            {toast.msg}
          </span>
        </div>
      )}
      <HistorySearchOverlay
        isOpen={showHistory}
        onClose={() => {
          setShowHistory(false);
          // Return focus to xterm so the user can keep typing at the prompt
          // instead of losing keystrokes into the void.
          xtermRef.current?.focus();
        }}
        filterServerId={serverId > 0 ? serverId : null}
        onInsert={(command, execute) => {
          if (disabledRef.current) return;
          const payload = execute ? command + "\r" : command;
          const bytes = Array.from(new TextEncoder().encode(payload));
          writeTerminal(terminalId, bytes);
          // Mirror the inserted command into the local buffer so the next
          // Enter (if the user typed one manually) still logs correctly.
          if (!execute) {
            commandBufRef.current = command;
            commandBufPastedRef.current = false;
          }
        }}
      />
      {/* Disabled badge: NON-blocking. xterm stays interactive for scroll +
          mouse selection so the user can copy whatever was on screen at the
          time the session dropped. Keystrokes are still swallowed at the
          source via `disabledRef` in the onData callback — no input reaches
          a dead PTY. `pointer-events-none` keeps the badge from eating the
          select-drag that starts under it. */}
      {/* One line: centred like this it only gets half the width, and wrapped
          it covered two lines of the terminal on a phone, where the banner
          above already says the session is down. Solid colours (the tint
          over a dark ground), so the text under it doesn't show through. */}
      {disabled && (
        <div className="absolute top-2 left-1/2 -translate-x-1/2 z-10 pointer-events-none">
          {reconnecting ? (
            <span className="whitespace-nowrap px-2.5 py-1 rounded text-[11.5px] font-mono border bg-shade-2c1f0b border-amber-500/30 text-amber-200 shadow-lg flex items-center gap-1.5">
              <span className="w-1.5 h-1.5 rounded-full bg-amber-300 animate-pulse-brief" aria-hidden="true" />
              <span className="sm:hidden">{t('Reconnecting…')}</span>
              <span className="hidden sm:inline">{t('Reconnecting… buffer is read-only')}</span>
            </span>
          ) : (
            <span className="whitespace-nowrap px-2.5 py-1 rounded text-[11.5px] font-mono border bg-shade-2c1117 border-rose-500/30 text-rose-300 shadow-lg">
              <span className="sm:hidden">{t('Read-only')}</span>
              <span className="hidden sm:inline">{t('Disconnected — buffer is read-only')}</span>
            </span>
          )}
        </div>
      )}
    </div>
  );
};

export default TerminalView;
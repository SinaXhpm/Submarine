import React, { useState, useEffect, useLayoutEffect, useMemo, useRef, useImperativeHandle, forwardRef, memo } from "react";
import { createPortal, flushSync } from "react-dom";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { invoke } from "@tauri-apps/api/core";
import {
  Folder, File, ArrowUp, RefreshCw, Trash2, Edit3, Shield,
  X, ChevronUp, ChevronDown, Plus, MoreVertical, FolderSearch, FolderPlus,
  Download, Upload, ExternalLink, Move, CheckSquare, MinusSquare, Square, Search, Link2, Copy, Bookmark,
  Archive, PackageOpen,
} from "lucide-react";
import { FileEntry, FileProvider } from "../fs/types";
import {
  ARCHIVE_FORMATS, ArchiveFormat, JOB_CANCELLED, archiveFileName, archiveKind, cancelArchiveJob,
  extractFolderName, newArchiveJobId, suggestArchiveBase,
} from "../fs/archive";
import { localDir, localJoin, pathCrumbs } from "../fs/localPath";
import { COMPARE_LABEL, CompareMark, compareListings } from "../fs/compare";
import { useConfirm, useOverwritePrompt, OverwriteChoice } from "../ui/confirm";
import { useBackdropClose } from "../ui/backdrop";
import { IS_ANDROID, IS_IOS, IS_MOBILE, IS_WINDOWS } from "../util/platform";
import { FILE_SHORTCUTS, matchClick, matchShortcut } from "../util/shortcuts";
import { nameFilterMatcher } from "../util/nameFilter";
import { BOOKMARKS_MAX, readBookmarks, writeBookmarks } from "../util/sftpBookmarks";
import { minWidthOf, roomForNames, useWidths, writeWidth, type FileColumn } from "../util/fileColumns";
import { expandHome } from "../util/startFolders";
import { t, tk, tn, tx, useLanguage, useT } from "../i18n";
import { copyText as copyToClipboard } from "../util/clipboard";
import { markBusy } from "../util/detach";

// Batch overwrite state shared across items in a single download/upload run.
// Once the user picks "Overwrite all", "Skip all" or Cancel the kind is sticky
// and we stop prompting; "ask" means we prompt on each individual conflict.
// Mutated in place inside the helper so the loop sees updates immediately.
// `asking` is the question on screen, for those side by side to wait for.
type OverwriteBatchKind = "ask" | "overwrite-all" | "skip-all" | "cancel";
interface OverwriteBatch { kind: OverwriteBatchKind; asking?: Promise<unknown>; }

// What the backend allows a selection on this session (`sftp_batch_limits`).
interface BatchLimits { at_once: number; alone_up: number; alone_down: number; }
const ONE_BY_ONE: BatchLimits = { at_once: 1, alone_up: 0, alone_down: 0 };

// Which of a selection move alone, as the backend moves a folder's files. A
// folder has its own pool, a link's size says nothing of what it leads to, a
// big file would put the others' requests behind its data, and names that
// differ only in case are one file on a disk or server that ignores case.
function aloneInBatch(items: FileEntry[], limit: number) {
  const names = new Map<string, number>();
  for (const e of items) names.set(e.name.toLowerCase(), (names.get(e.name.toLowerCase()) ?? 0) + 1);
  return (e: FileEntry) => e.isDir || !!e.isSymlink || e.size > limit || names.get(e.name.toLowerCase())! > 1;
}

// `move` each item in turn, up to `atOnce` at a time: selected files one by one
// cost a few round trips each, in a row. An item that `alone` picks out waits
// for those moving and has the line to itself. Once `stopped` says so nothing
// new starts; what is moving finishes. `move` must not throw.
async function moveInTurn<T>(
  items: T[],
  atOnce: number,
  alone: (item: T) => boolean,
  stopped: () => boolean,
  move: (item: T) => Promise<void>,
): Promise<void> {
  const moving = new Set<Promise<void>>();
  for (const item of items) {
    const solo = alone(item);
    while (moving.size > 0 && (solo || moving.size >= atOnce)) await Promise.race(moving);
    if (stopped()) break;
    const turn: Promise<void> = move(item).finally(() => { moving.delete(turn); });
    moving.add(turn);
    if (solo) await turn;
  }
  await Promise.all(moving);
}

// Run a single transfer that may trip the backend's `EXISTS:<path>` sentinel.
// First attempt is always with overwrite=false unless the batch state already
// says "overwrite all". On EXISTS: consult batch state, prompt the user if
// needed, then either retry with overwrite=true or skip.
async function transferWithOverwriteCheck(
  invokeFn: (overwrite: boolean) => Promise<void>,
  name: string,
  direction: "download" | "upload",
  batchSize: number,
  batch: OverwriteBatch,
  overwritePrompt: (opts: { name: string; direction: "download" | "upload"; batchSize: number }) => Promise<OverwriteChoice>,
): Promise<"done" | "skipped" | "cancelled"> {
  if (batch.kind === "overwrite-all") {
    await invokeFn(true);
    return "done";
  }
  try {
    await invokeFn(false);
    return "done";
  } catch (err: any) {
    const msg = String(err);
    if (!msg.startsWith("EXISTS:")) throw err;
    // One question at a time, and the answer before may settle this one too.
    const answer = (batch.asking ?? Promise.resolve()).then(async (): Promise<OverwriteChoice> => {
      if (batch.kind !== "ask") return batch.kind;
      const choice = await overwritePrompt({ name, direction, batchSize });
      if (choice !== "overwrite" && choice !== "skip") batch.kind = choice;
      return choice;
    });
    batch.asking = answer.catch(() => {});
    const choice = await answer;
    if (choice === "cancel") return "cancelled";
    if (choice === "skip" || choice === "skip-all") return "skipped";
    await invokeFn(true);
    return "done";
  }
}

// Generic two-mode file panel. Drives all I/O through a `FileProvider` so
// the same component renders either the local filesystem or the remote SFTP
// tree. Drag-out and drop integration are handled by the parent workspace —
// FilePanel just emits lifecycle callbacks.

type SortColumn = "name" | "size" | "modified" | "permissions" | "owner";
interface SortState { column: SortColumn; asc: boolean; }

// The header's square icon buttons; a step smaller in the narrowest panes.
const HEADER_BUTTON_BASE =
  "shrink-0 flex items-center justify-center rounded bg-white/[0.04] border border-white/10 hover:bg-white/10";
const headerButton = (tight: boolean) => `${HEADER_BUTTON_BASE} ${tight ? "h-5 w-5" : "h-[22px] w-[22px]"}`;

// How the header lays itself out, from the width its buttons have (`inner`,
// in px). It goes by the pane, not the window: side by side, a pane is half
// the tool panel. The steps are sized for the remote pane, whose name group
// is the wider one, and both panes use them, so their headers are the same
// height next to each other.
//   rows   the name group shares a row with the buttons, or has its own
//   elev   what the remote pane's root/sudo control spells out: the icon
//          alone, the word, or the word and what it was reached through
//   tight  smaller gaps, for the narrowest panes
interface HeaderFit { rows: 1 | 2; elev: "full" | "word" | "icon"; tight: boolean }
const HEADER_FITS: { from: number; fit: HeaderFit }[] = [
  { from: 284, fit: { rows: 1, elev: "full", tight: false } },
  { from: 236, fit: { rows: 1, elev: "word", tight: false } },
  { from: 200, fit: { rows: 1, elev: "icon", tight: false } },
  { from: 160, fit: { rows: 2, elev: "full", tight: false } },
  { from: 124, fit: { rows: 2, elev: "word", tight: false } },
  { from: 0, fit: { rows: 2, elev: "icon", tight: true } },
];
const headerFitIndex = (inner: number) => HEADER_FITS.findIndex((s) => inner >= s.from);

// The file list's columns. The name column is as wide as the folder's longest
// name needs, from NAME_MIN to NAME_MAX (a longer name is cut short and shows
// in full on hover). The others are as wide as the widest value they can show
// and sit right after it, so in a wide pane the room left over stays empty at
// the end of the row instead of opening a gap between a name and its size.
// When a pane can't fit a column beside a NAME_MIN name, the columns give way
// from the end (owner, rights, changed, then size), and what they showed moves
// to a line under the name. A width the user set by dragging a heading's edge
// (util/fileColumns) takes the place of a column's own.
type MetaColumn = "size" | "modified" | "permissions" | "owner";
type ColumnWidths = Record<MetaColumn, number>;
const REMOTE_COLUMNS: MetaColumn[] = ["size", "modified", "permissions", "owner"];
const LOCAL_COLUMNS: MetaColumn[] = ["size", "modified"]; // local entries carry no rights or owner here
const COLUMN_LABEL: Record<MetaColumn, string> = { size: tk("Size"), modified: tk("Changed"), permissions: tk("Rights"), owner: tk("Owner") };
// The left-aligned columns keep a little room from the column before them
// (COLUMN_LEAD, part of their width), so a size and a date don't run together.
const COLUMN_CELL: Record<MetaColumn, string> = {
  size: "text-right text-[10.5px] text-zinc-300",
  modified: "pl-1.5 text-[9.5px] text-zinc-400",
  permissions: "pl-1.5 text-[10.5px] text-zinc-300 opacity-90",
  owner: "pl-1.5 text-[10.5px] text-zinc-300",
};
const COLUMN_LEAD: ColumnWidths = { size: 0, modified: 6, permissions: 6, owner: 6 };
// A column is as wide as the widest value it can show (at its text size) or
// its heading with the sort arrow, whichever is wider, in the list's own
// font: measured once (see measureColumns), these until then. An owner
// longer than the sample is cut short and shows in full on hover.
const COLUMN_SAMPLE: Record<MetaColumn, [string, number]> = {
  size: ["1023.9 KB", 10.5],
  modified: ["0000-00-00 00:00", 9.5],
  permissions: ["drwxr-xr-x", 10.5],
  owner: ["deployuser", 10.5],
};
const COLUMN_FALLBACK: ColumnWidths = { size: 56, modified: 98, permissions: 70, owner: 72 };
const SORT_ARROW = 15;  // the heading's arrow and its margin
const NAME_MIN = 128;
const NAME_MAX = 340;
const NAME_CHROME = 26; // the name column's icon, gap and padding
const CHECK_WIDTH = 14; // the selection boxes, in selection mode
const MENU_WIDTH = 16;  // a row's options button
const COLUMN_GAP = 6;   // gap-1.5
const LIST_INSET = 30;  // the list's padding, and a row's border and padding

// How many of `columns` fit beside a name column of `names` px in a list
// `width` px wide. Selection mode's boxes come out of the name's room, not a
// column's, so starting a selection never moves a column under the names.
const columnsThatFit = (width: number, columns: MetaColumn[], widths: ColumnWidths, names: number) => {
  let need = LIST_INSET + names + COLUMN_GAP + MENU_WIDTH;
  let fit = 0;
  for (const column of columns) {
    need += COLUMN_GAP + widths[column];
    if (need > width) break;
    fit++;
  }
  return fit;
};

// One canvas measures text for every pane.
let measureContext: CanvasRenderingContext2D | null | undefined;
const textContext = () => {
  if (measureContext === undefined) measureContext = document.createElement("canvas").getContext("2d");
  return measureContext;
};

// The width of the widest of `names` in `font`, in px, up to `cap`.
const widestName = (names: string[], font: string, cap: number) => {
  const ctx = textContext();
  if (!ctx) return cap;
  ctx.font = font;
  let widest = 0;
  for (const name of names) {
    widest = Math.max(widest, ctx.measureText(name).width);
    if (widest >= cap) return cap;
  }
  return widest;
};

const measureColumns = (family: string): ColumnWidths => {
  const ctx = textContext();
  const widths = { ...COLUMN_FALLBACK };
  if (!ctx) return widths;
  for (const column of Object.keys(COLUMN_SAMPLE) as MetaColumn[]) {
    const [sample, size] = COLUMN_SAMPLE[column];
    ctx.font = `400 ${size}px ${family}`;
    const value = ctx.measureText(sample).width;
    ctx.font = `700 10.5px ${family}`;
    const heading = ctx.measureText(`${t(COLUMN_LABEL[column])} `).width + SORT_ARROW;
    widths[column] = Math.ceil(Math.max(value, heading)) + 2 + COLUMN_LEAD[column];
  }
  return widths;
};

// The heading and the rows share their columns through a property on the list,
// so dragging a column's edge redraws none of the rows. While one is dragged
// the list also sets the other two, and the browser leaves the rows out of
// sight alone: with 2,000 files, laying them all out took a fifth of a second
// for every step of the pointer.
const GRID_COLUMNS: React.CSSProperties = { gridTemplateColumns: "var(--fs-columns)" };
const ROW_STYLE: React.CSSProperties = { ...GRID_COLUMNS, ...({ contentVisibility: "var(--fs-skip)", containIntrinsicHeight: "var(--fs-row)" } as object) };
const contentHeight = (row: Element | null | undefined) => {
  if (!row) return 0;
  const style = getComputedStyle(row);
  return row.getBoundingClientRect().height - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom) - parseFloat(style.borderTopWidth) - parseFloat(style.borderBottomWidth);
};

// Typed letters within this many ms of each other make one name to jump to.
const TYPE_AHEAD_MS = 800;

// The letter of a Ctrl/⌘ shortcut: the key's own, or on a layout without
// Latin letters (Persian, Russian…) the one printed beside it.
const shortcutLetter = (e: React.KeyboardEvent) =>
  /^[a-z]$/i.test(e.key) ? e.key.toLowerCase()
  : /^Key[A-Z]$/.test(e.code) ? e.code.slice(3).toLowerCase()
  : "";

export interface ActiveDrag {
  paneId: "local" | "remote";
  /** What is dragged: the selection when the row grabbed is in it, else that row. */
  entries: FileEntry[];
  x: number;
  y: number;
}

export interface FilePanelProps {
  provider: FileProvider;
  /** True when the underlying session is disconnected — UI is dimmed and ops are blocked. */
  disabled?: boolean;
  /** Optional session id to scope OS drag-drop events (Tauri fires them globally). */
  sessionId?: string;
  /** Notifies the parent of an active cross-pane drag. */
  onDragMove: (drag: ActiveDrag | null) => void;
  /** After an upload or download sent something to the other pane's folder, so that pane can show it. */
  onTransferred?: () => void;
  /**
   * Optional starting directory. Overrides the provider's home. If listing it
   * fails (e.g. the saved dir was removed since last session), the panel falls
   * back to the provider's home without surfacing the error.
   */
  initialPath?: string;
  /** Fires after every successful navigation — workspace uses it to persist. */
  onPathChange?: (path: string) => void;
  /**
   * Live read of whatever directory the *other* pane is currently in. Wired
   * from SftpWorkspace via the sibling's FilePanelHandle. Used by the remote
   * pane's download action: if the local pane has a directory open, the
   * download lands there directly instead of popping a folder picker.
   */
  getOppositeDir?: () => string | undefined;
  /**
   * Extra controls rendered next to the pane label (remote: the root/sudo
   * badge). The pane root carries `group/pane` and `data-elev` (full | word |
   * icon), which says how much such a control should spell out at this width.
   */
  headerExtra?: React.ReactNode;
  /// A pane on its own, with no other pane to send to (a WSL tab's files,
  /// #442): no Upload. Its folder opens in the system's file manager instead.
  standalone?: boolean;
  /** A line of its own under the header's buttons (remote: why sudo failed). */
  headerNote?: React.ReactNode;
  /** File operations in this pane run as root — tint the header so it's unmistakable. */
  rootMode?: boolean;
  /** The folder to open first, from the server's settings (#463). One that can't be listed is said, and `initialPath` comes next. */
  startPath?: string;
  /** Where this pane keeps its bookmarked folders (util/sftpBookmarks). None: no bookmarks (a server that isn't saved). */
  bookmarksKey?: string;
  /** Why archive and extract can't run in this pane right now (remote: sudo root mode). None: they can. */
  archiveOff?: string;
  /** Compare (#18): the other pane's listing, to mark this one's rows against (fs/compare). None: compare is off. */
  compareWith?: FileEntry[] | null;
  /** While comparing: leave out the files that look the same on both sides. Folders on both sides stay, to open. */
  hideSame?: boolean;
  /** This pane's listing whenever it changes, for the other pane to compare with. */
  onEntriesChange?: (entries: FileEntry[]) => void;
}

// How a compare mark shows on its row (fs/compare): the edge and a tint, as
// in the legend; what it means is in the row's tooltip.
const COMPARE_ROW: Record<CompareMark, string> = {
  only: "border-amber-400 bg-amber-500/[0.08]",
  type: "border-rose-400 bg-rose-500/[0.08]",
  size: "border-rose-400 bg-rose-500/[0.08]",
  newer: "border-emerald-400 bg-emerald-500/[0.08]",
  older: "border-zinc-500 bg-white/[0.03]",
};

// What a row's columns say.
const formatRights = (isDir: boolean, perm?: number, isSymlink?: boolean) => {
  const kind = isSymlink ? "l" : isDir ? "d" : "-";
  if (perm === undefined) return kind + "---------";
  const r = (v: number) => (v & 4 ? "r" : "-");
  const w = (v: number) => (v & 2 ? "w" : "-");
  const x = (v: number) => (v & 1 ? "x" : "-");
  const u = (perm >> 6) & 7, g = (perm >> 3) & 7, o = perm & 7;
  return kind + r(u) + w(u) + x(u) + r(g) + w(g) + x(g) + r(o) + w(o) + x(o);
};
const formatTime = (ts?: number) => {
  if (!ts) return "-";
  const d = new Date(ts * 1000);
  const pad = (n: number) => n.toString().padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
};
const formatSize = (bytes: number) => {
  if (!bytes) return "0 B";
  const k = 1024;
  const sizes = ["B", "KB", "MB", "GB", "TB"];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return parseFloat((bytes / Math.pow(k, i)).toFixed(1)) + " " + sizes[i];
};
const columnText = (column: MetaColumn, entry: FileEntry, owner: string) =>
  column === "size" ? (entry.isDir ? "" : formatSize(entry.size))
  : column === "modified" ? formatTime(entry.modified)
  : column === "owner" ? owner
  : formatRights(entry.isDir, entry.permissions, entry.isSymlink);

// What a row does when used. It depends on far more than the row shows, and has
// to see the pane as it is by then, so a row reaches it through a ref.
interface RowActions {
  mouseDown: (e: React.MouseEvent, entry: FileEntry) => void;
  auxClick: (e: React.MouseEvent, entry: FileEntry) => void;
  click: (e: React.MouseEvent, entry: FileEntry) => void;
  open: (entry: FileEntry) => void;
  menu: (e: React.MouseEvent, entry: FileEntry) => void;
}

// One row of the list. A component of its own, so that moving through a folder
// of thousands, or selecting in it, draws only the rows that change: drawing
// them all took the thread for a fifth of a second per key.
const FileRow = memo(function FileRow({ entry, isSel, isCursor, outlined, inMode, columns, moved, owner, mark, actions }: {
  entry: FileEntry;
  isSel: boolean;
  /** The keyboard is on it, and `outlined`: shows that it is. */
  isCursor: boolean;
  outlined: boolean;
  inMode: boolean;
  /** The columns shown, and those that gave way (see columnsThatFit). */
  columns: MetaColumn[];
  moved: MetaColumn[];
  owner: string;
  mark?: CompareMark;
  actions: React.MutableRefObject<RowActions>;
  /** Only so that another language draws the row again. */
  language: string;
}) {
  const movedText = moved.map((c) => columnText(c, entry, owner)).filter(Boolean).join(" · ");
  return (
    <div
      onMouseDown={(e) => actions.current.mouseDown(e, entry)}
      onAuxClick={(e) => actions.current.auxClick(e, entry)}
      onContextMenu={(e) => actions.current.menu(e, entry)}
      onClick={(e) => actions.current.click(e, entry)}
      onDoubleClick={() => actions.current.open(entry)}
      data-fs-row-path={entry.path}
      data-fs-row-isdir={entry.isDir ? "1" : "0"}
      data-fs-row-selected={isSel ? "1" : "0"}
      style={ROW_STYLE}
      className={`group grid gap-x-1.5 px-2.5 py-1 border-l-2 cursor-pointer transition-colors items-center scroll-mt-8 ${
        isSel
          ? "bg-indigo-500/15 border-indigo-400 text-indigo-100"
          : mark
            ? `${COMPARE_ROW[mark]} text-zinc-200 hover:bg-white/5 hover:text-white`
            : "border-transparent text-zinc-200 hover:bg-white/5 hover:text-white"
      } ${outlined ? "ring-1 ring-inset ring-indigo-400/60" : ""}`}
      title={mark ? t(COMPARE_LABEL[mark]) : undefined}
      data-fs-compare={mark}
    >
      {/* Selection mode only. A click anywhere on the row does what
          a click on its box would. */}
      {inMode && (
        <span className="flex items-center justify-center">
          {isSel
            ? <CheckSquare size={12} className="text-indigo-300" />
            : <Square size={12} className="text-zinc-500 group-hover:text-zinc-300" />}
        </span>
      )}
      <div className="flex items-center gap-2 min-w-0 pr-1">
        <span
          className="relative inline-flex shrink-0"
          title={entry.isSymlink ? (entry.brokenLink ? t("Broken link: target is missing or not accessible") : t("Symbolic link")) : undefined}
        >
          {entry.isDir
            ? <Folder size={12} className="text-indigo-300" />
            : <File size={12} className={entry.brokenLink ? "text-rose-400/70" : "text-zinc-500"} />}
          {entry.isSymlink && (
            <Link2
              size={8}
              className={`absolute -bottom-1 -right-1.5 rounded-sm bg-zinc-950 ${entry.brokenLink ? "text-rose-400" : "text-sky-300"}`}
            />
          )}
        </span>
        <div title={entry.name} className={`min-w-0 flex-1 truncate text-[11px] ${entry.brokenLink ? "text-zinc-400 line-through decoration-rose-400/50" : "text-zinc-100"}`}>{entry.name}</div>
        {mark && <span className="sr-only">{t(COMPARE_LABEL[mark])}</span>}
      </div>
      {columns.map((c) => (
        <div key={c} className={`truncate ${COLUMN_CELL[c]}`} title={c === "owner" ? owner : undefined}>{columnText(c, entry, owner)}</div>
      ))}
      {/* The row's menu, for a pointer without a right button. Shown
          on hover, on the selected rows and on the keyboard's row
          (always on Android, which has no hover). */}
      <button
        type="button"
        tabIndex={-1}
        onMouseDown={(e) => e.stopPropagation()}
        onClick={(e) => actions.current.menu(e, entry)}
        title={t("Options")}
        aria-label={t("Options")}
        className={`flex items-center justify-center rounded text-zinc-400 hover:text-white hover:bg-white/10 hover:!opacity-100 ${
          IS_MOBILE || isSel || isCursor ? "opacity-60" : "opacity-0 group-hover:opacity-60"
        }`}
      >
        <MoreVertical size={11} />
      </button>
      {/* What the columns that gave way show: a line of its own
          under the name, as wide as the row. */}
      {movedText && (
        <div
          style={{ gridColumn: `${inMode ? 2 : 1} / -1` }}
          className="row-start-2 pl-5 truncate text-[10px] text-zinc-500"
        >
          {movedText}
        </div>
      )}
    </div>
  );
});

// The path box suggests this many names at most: the rest is one more letter away.
const SUGGESTIONS_MAX = 100;

// The format last picked in the archive dialog, one per side: `zip` is a
// good default on the desktop, `tar.gz` on a server, where `zip` is often
// missing.
const archiveFormatKey = (side: string) => `submarine-archive-format-${side}`;

// An archive or extract job that is running, shown as a row with a Cancel
// button until it ends.
type ArchiveJob = { id: string; label: string; cancelling: boolean };

export interface FilePanelHandle {
  refresh: () => Promise<void>;
  currentDir: () => string;
  /** Send `items` of this pane into `dir` of the other one: a download from the remote pane, an upload from the local one. */
  sendTo: (items: FileEntry[], dir: string) => Promise<void>;
  /** Go to `path` without a message when it can't be listed: false then (the pane stays where it was). */
  goTo: (path: string) => Promise<boolean>;
}

const FilePanel = forwardRef<FilePanelHandle, FilePanelProps>(({
  provider,
  disabled = false,
  sessionId,
  onDragMove,
  onTransferred,
  initialPath,
  startPath,
  onPathChange,
  getOppositeDir,
  headerExtra,
  standalone = false,
  headerNote,
  rootMode = false,
  bookmarksKey,
  archiveOff,
  compareWith = null,
  hideSame = false,
  onEntriesChange,
}, ref) => {
  const t = useT();
  const language = useLanguage();
  const [currentPath, setCurrentPath] = useState("");
  // The server has no SFTP: the remote pane works over shell commands.
  const [viaShell, setViaShell] = useState(false);
  // Last five distinct directories visited in this panel, MRU first. Lives
  // in component state (cleared per session) — persistence didn't seem
  // worth the complexity given users usually want recents from this work
  // session, not whatever they were doing last week. Updated from `fetch`
  // when navigation succeeds.
  const [recentDirs, setRecentDirs] = useState<string[]>([]);
  const [recentOpen, setRecentOpen] = useState(false);
  // Bookmarked folders: the star at the end of the path box, and their own
  // part of the Recent list. Kept on this device (util/sftpBookmarks).
  const [bookmarks, setBookmarks] = useState<string[]>(() => (bookmarksKey ? readBookmarks(bookmarksKey) : []));
  useEffect(() => { setBookmarks(bookmarksKey ? readBookmarks(bookmarksKey) : []); }, [bookmarksKey]);
  const [entries, setEntries] = useState<FileEntry[]>([]);
  const [loading, setLoading] = useState(false);
  // Why nothing could be listed yet. The message about it is gone after a
  // moment, and from then on the pane said "Empty".
  const [loadError, setLoadError] = useState("");
  // Multi-selection lives as a Set of paths (see onRowClick for the clicks).
  // lastSelectedPathRef is the anchor a Shift-click or Shift-arrow ranges
  // from, and rangeBaseRef what was selected before a run of those began (see
  // selectRange). Both change through setAnchor.
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const lastSelectedPathRef = useRef<string | null>(null);
  const rangeBaseRef = useRef<Set<string> | null>(null);
  const setAnchor = (path: string | null) => {
    lastSelectedPathRef.current = path;
    rangeBaseRef.current = null;
  };
  // What a transfer copied leaves the selection, as in other two-pane file
  // managers. What failed, was skipped or didn't get its turn stays in it, to
  // be sent again. Ends a run of Shift ranges: its base would bring them back.
  const deselectCopied = (copied: Set<string>) => {
    if (copied.size === 0) return;
    setSelected((prev) => {
      const kept = [...prev].filter((p) => !copied.has(p));
      return kept.length === prev.size ? prev : new Set(kept);
    });
    const anchor = lastSelectedPathRef.current;
    setAnchor(anchor && !copied.has(anchor) ? anchor : null);
  };
  // Selection mode: the rows show selection boxes, and a plain click adds or
  // removes a row instead of selecting just that one. Entered by Ctrl/⌘-click,
  // a Shift range, Ctrl+A, Space, "Select" in a row's menu (on a touch screen
  // a long press opens it) or "Select more" on the selection bar. Left once
  // nothing is selected (Esc, a click on empty space, the bar's Clear).
  const [selectMode, setSelectMode] = useState(false);
  useEffect(() => { if (selected.size === 0) setSelectMode(false); }, [selected]);
  const inMode = selectMode && selected.size > 0;
  // The row the keyboard is on, and whether the keyboard moved it last (its
  // outline only shows then: after a click the selection says where it is).
  const [cursor, setCursor] = useState<string | null>(null);
  const [keyNav, setKeyNav] = useState(false);
  const [sort, setSort] = useState<SortState>({ column: "name", asc: true });

  const [tempInput, setTempInput] = useState("");
  const [inputFocused, setInputFocused] = useState(false);
  const [activeSuggestion, setActiveSuggestion] = useState(-1);
  // The path box shows the folders as buttons until it's clicked or tabbed
  // into, then the path as text to edit.
  const pathInputRef = useRef<HTMLInputElement | null>(null);
  const crumbsRef = useRef<HTMLDivElement | null>(null);
  const pathBlurTimerRef = useRef<number | null>(null);
  // Name filter applied AFTER sort — case-insensitive substring, or a `*` /
  // `?` wildcard pattern for the whole name (util/nameFilter). Kept separate
  // from the path bar so the user can leave a filter active while
  // typing into the path. Sticky across `cd` so a quick filter session can
  // span sibling dirs; the X button clears it.
  const [nameFilter, setNameFilter] = useState("");
  // The filter's row opens from the magnifier beside the path (or Ctrl+F in
  // the list) and is closed at first. Closing it clears the filter, so no
  // rows are ever left out by a filter that isn't on screen.
  const [filterOpen, setFilterOpen] = useState(false);
  const filterInputRef = useRef<HTMLInputElement | null>(null);

  const [contextMenu, setContextMenu] = useState<{ x: number; y: number; entry: FileEntry } | null>(null);
  // `orig`: the mode and owner the Properties dialog opened with, so Save
  // only sends what the user changed.
  // "archive": v1 is the name without its extension, v2 the format.
  // `dir` and `items`: the folder shown and what was selected when the dialog
  // opened. That is what it acts on: the pane can move on under it, when it
  // follows the terminal and a `cd` ends there.
  const [modal, setModal] = useState<{ type: "rename" | "mkdir" | "properties" | "move" | "move-bulk" | "archive"; dir: string; entry?: FileEntry; items?: FileEntry[]; v1?: string; v2?: string; orig?: { mode: number; uid?: number } } | null>(null);
  const modalBackdrop = useBackdropClose(() => setModal(null));
  const [notification, setNotification] = useState<{ msg: string; type: "info" | "success" | "error" } | null>(null);
  const notifyTimerRef = useRef<number | null>(null);
  const [jobs, setJobs] = useState<ArchiveJob[]>([]);

  const [dragOver, setDragOver] = useState(false);
  const paneRef = useRef<HTMLDivElement | null>(null);
  const dropTargetRef = useRef<HTMLDivElement | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const currentPathRef = useRef(currentPath);
  useEffect(() => { currentPathRef.current = currentPath; }, [currentPath]);

  // Android quick-picker state. There is no OS-level folder picker that
  // returns a real filesystem path on Android (SAF returns content URIs
  // that Rust's std::fs can't open), so we replace the desktop rfd call
  // with a small popover of writable paths returned by the backend. Loaded
  // lazily the first time the user opens the popover so we don't burn a
  // touch-probe per directory on every panel mount.
  const [androidPickerOpen, setAndroidPickerOpen] = useState(false);
  const [androidQuickDirs, setAndroidQuickDirs] = useState<{ label: string; path: string }[] | null>(null);

  // The header follows its own width (see HEADER_FITS). Only the step is
  // state, so dragging the panel's divider re-renders the pane when a step
  // is crossed, not on every pixel.
  const headerRowRef = useRef<HTMLDivElement | null>(null);
  const [fitIndex, setFitIndex] = useState(0);
  const fit = HEADER_FITS[fitIndex].fit;
  const headerBtn = headerButton(fit.tight);
  // Before the first paint, so a narrow pane never flashes the wide layout.
  useLayoutEffect(() => {
    const el = headerRowRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const measure = () => {
      // 0 while the pane is hidden (the other tab): keep the last step.
      const inner = el.clientWidth;
      if (inner > 0) setFitIndex(headerFitIndex(inner));
    };
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    measure();
    return () => observer.disconnect();
  }, []);

  // The list's columns follow the list's width the same way (see
  // columnsThatFit): only how many fit is state. The rows' font is read
  // once, for measuring names and columns.
  const listRef = useRef<HTMLDivElement | null>(null);
  const [listFont, setListFont] = useState("");
  const [ownWidths, setOwnWidths] = useState(COLUMN_FALLBACK);
  const [columnsFit, setColumnsFit] = useState(3);
  const metaColumns = provider.id === "remote" ? REMOTE_COLUMNS : LOCAL_COLUMNS;
  // What the user set by dragging a heading's edge, and the one being dragged
  // now (kept when it is let go).
  const keptWidths = useWidths(provider.id);
  const [dragged, setDragged] = useState<{ column: FileColumn; width: number; row: number } | null>(null);
  const setWidths = useMemo(() => (dragged ? { ...keptWidths, [dragged.column]: dragged.width } : keptWidths), [keptWidths, dragged]);
  const columnWidths = useMemo<ColumnWidths>(() => {
    const widths = { ...ownWidths };
    for (const c of metaColumns) widths[c] = setWidths[c] ?? ownWidths[c];
    return widths;
  }, [ownWidths, setWidths, metaColumns]);
  const fitColumns = () => {
    // 0 while the pane is hidden (the other tab): keep the last fit.
    const width = dropTargetRef.current?.clientWidth ?? 0;
    if (width <= 0) return;
    setColumnsFit(columnsThatFit(width, metaColumns, columnWidths, roomForNames(setWidths.name, NAME_MIN, width)));
  };
  const fitColumnsRef = useRef(fitColumns);
  fitColumnsRef.current = fitColumns;
  useLayoutEffect(() => {
    const scroller = dropTargetRef.current;
    const rows = listRef.current;
    if (!scroller || !rows) return;
    const style = getComputedStyle(rows);
    setListFont(`${style.fontWeight} ${style.fontSize} ${style.fontFamily}`);
    setOwnWidths(measureColumns(style.fontFamily));
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => fitColumnsRef.current());
    observer.observe(scroller);
    return () => observer.disconnect();
  }, []);
  useLayoutEffect(() => { fitColumnsRef.current(); }, [columnWidths, setWidths.name]);

  // Drag the edge of a column's heading: the column follows the pointer and
  // keeps the width it is let go at. Widening one may take the room of the
  // columns after it, which then give way as in a narrower pane, but not its
  // own: the edge would go from under the pointer.
  const startColumnDrag = (e: React.PointerEvent<HTMLElement>, column: FileColumn) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const edge = e.currentTarget;
    const cell = edge.parentElement as HTMLElement;
    const list = dropTargetRef.current?.clientWidth ?? 0;
    // From what's on screen: a name column set in a wider pane shows narrower.
    const startWidth = cell.getBoundingClientRect().width;
    const startX = e.clientX;
    let room = list - LIST_INSET - MENU_WIDTH - COLUMN_GAP;
    if (column !== "name") {
      room -= roomForNames(setWidths.name, NAME_MIN, list) + COLUMN_GAP;
      for (const before of metaColumns.slice(0, metaColumns.indexOf(column))) room -= columnWidths[before] + COLUMN_GAP;
    }
    const widest = Math.max(minWidthOf(column), room);
    const row = contentHeight(listRef.current?.querySelector("[data-fs-row-path]"));
    let width: number | null = null;
    const move = (ev: PointerEvent) => {
      // A click, or the first of a double-click, moves the pointer a little.
      if (width === null && Math.abs(ev.clientX - startX) < 3) return;
      width = Math.min(widest, Math.max(minWidthOf(column), Math.round(startWidth + ev.clientX - startX)));
      setDragged({ column, width, row });
    };
    const end = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", end);
      window.removeEventListener("pointercancel", end);
      if (width !== null && ev.type === "pointerup") {
        // As wide as it shows, which for the names can be less than the
        // pointer asked for: the next drag starts where this one ended.
        const asked = width;
        flushSync(() => setDragged({ column, width: asked, row }));
        writeWidth(provider.id, column, Math.min(asked, Math.ceil(cell.getBoundingClientRect().width)));
      }
      setDragged(null);
    };
    // Keeps the resize cursor while the pointer is off the thin edge.
    edge.setPointerCapture(e.pointerId);
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", end);
    window.addEventListener("pointercancel", end);
  };

  // ---- helpers ----------------------------------------------------------------

  // One timer for the one message shown: an earlier message's timer must not
  // take down a later one early. `ms` lets a longer message stay longer.
  const notify = (msg: string, type: "info" | "success" | "error" = "info", ms = 4000) => {
    setNotification({ msg, type });
    if (notifyTimerRef.current !== null) window.clearTimeout(notifyTimerRef.current);
    notifyTimerRef.current = window.setTimeout(() => {
      notifyTimerRef.current = null;
      setNotification(null);
    }, ms);
  };
  useEffect(() => () => {
    if (notifyTimerRef.current !== null) window.clearTimeout(notifyTimerRef.current);
  }, []);

  // ---- listing / navigation ---------------------------------------------------

  const pushRecent = (path: string) => {
    if (!path) return;
    setRecentDirs((prev) => {
      const next = [path, ...prev.filter((p) => p !== path)];
      return next.slice(0, 5);
    });
  };

  const toggleBookmark = (path: string) => {
    if (!bookmarksKey || !path) return;
    const marked = bookmarks.includes(path);
    if (!marked && bookmarks.length >= BOOKMARKS_MAX) {
      notify(t("Up to {max} bookmarks: remove one to add another", { max: BOOKMARKS_MAX }), "info");
      return;
    }
    const next = marked ? bookmarks.filter((p) => p !== path) : [...bookmarks, path];
    setBookmarks(next);
    writeBookmarks(bookmarksKey, next);
  };

  // A row to bring into view once the next listing is on screen (see the
  // layout effect after the sorting).
  const revealRef = useRef<{ path: string; block: ScrollLogicalPosition } | null>(null);

  // Every listing asked for gets the next number, and only the newest one's
  // answer is used. On a slow link answers come back out of order: open a
  // big folder, then another before the first has listed, and the older
  // answer would land last and put the pane back in the folder just left.
  const listSeqRef = useRef(0);

  // The path box shows the folder listed, but not over a path being typed in
  // it (focused, and its text no longer the folder shown).
  const syncPathBox = (path: string) => {
    const box = pathInputRef.current;
    if (box && document.activeElement === box && box.value !== currentPathRef.current) return;
    setTempInput(path);
  };

  // `reveal`: a row to select in the new folder if it is there (going up
  // selects the folder just left).
  // `fallback`: another path to list if this one can't be (see the path box).
  // `quiet`: no message when it can't be listed (the caller says it its way).
  // True when this listing is the one shown.
  const fetch = async (path: string, reveal?: string, fallback?: string, quiet = false): Promise<boolean> => {
    const seq = ++listSeqRef.current;
    setLoading(true);
    try {
      const result = await provider.list(path);
      if (seq !== listSeqRef.current) return false;
      const present = new Set(result.entries.map((e) => e.path));
      setEntries(result.entries);
      setLoadError("");
      setViaShell(!!result.viaShell);
      setCurrentPath(result.currentPath);
      syncPathBox(result.currentPath);
      if (result.currentPath === currentPathRef.current) {
        // A refresh keeps the selection and the keyboard's row, less what
        // is gone. It ends a run of Shift ranges, whose base may be gone.
        setSelected((prev) => {
          const kept = [...prev].filter((p) => present.has(p));
          return kept.length === prev.size ? prev : new Set(kept);
        });
        setCursor((c) => (c && present.has(c) ? c : null));
        const anchor = lastSelectedPathRef.current;
        setAnchor(anchor && present.has(anchor) ? anchor : null);
      } else if (reveal && present.has(reveal)) {
        selectOnly(reveal);
        setCursor(reveal);
        revealRef.current = { path: reveal, block: "center" };
      } else {
        setSelected(new Set());
        setAnchor(null);
        setCursor(null);
      }
      onPathChange?.(result.currentPath);
      pushRecent(result.currentPath);
      return true;
    } catch (err: any) {
      if (seq !== listSeqRef.current) return false;
      if (fallback !== undefined && fallback !== path) {
        // Its `finally` sees a newer listing under way and leaves the
        // spinner to that one.
        return fetch(fallback, reveal);
      }
      if (!quiet) notify(t("List failed: {error}", { error: String(err) }), "error");
      return false;
    } finally {
      if (seq === listSeqRef.current) setLoading(false);
    }
  };

  // Initial load: the server's start folder when it has one, then the
  // caller-supplied `initialPath` (the per-server-saved directory), and the
  // provider's home if that no longer exists — that way a saved path being
  // removed doesn't strand the user with an error screen. A start folder was
  // typed by the user, so one that can't be opened is said.
  const load = async () => {
    const seq = ++listSeqRef.current;
    const tryFetch = async (path: string) => {
      const result = await provider.list(path);
      if (seq !== listSeqRef.current) return; // the user went elsewhere meanwhile
      setEntries(result.entries);
      setLoadError("");
      setViaShell(!!result.viaShell);
      setCurrentPath(result.currentPath);
      syncPathBox(result.currentPath);
      setSelected(new Set());
      setAnchor(null);
      setCursor(null);
      onPathChange?.(result.currentPath);
      pushRecent(result.currentPath);
    };
    const lastOrHome = async () => {
      if (initialPath) {
        try { await tryFetch(initialPath); return; }
        catch { /* fall through to home */ }
      }
      const home = await provider.homePath();
      await tryFetch(home);
    };
    setLoading(true);
    try {
      if (!startPath) { await lastOrHome(); return; }
      // The local pane goes to the Desktop by itself; `~` is the home folder.
      const home = () => (provider.id === "local" ? invoke<string>("local_home_dir") : provider.homePath());
      try { await tryFetch(await expandHome(startPath, home)); }
      catch (err) {
        await lastOrHome();
        if (seq === listSeqRef.current) notify(t("The start folder {path} can't be opened: {error}", { path: startPath, error: String(err) }), "error", 8000);
      }
    } catch (err: any) {
      if (seq !== listSeqRef.current) return;
      setLoadError(String(err));
      notify(t("Failed to load: {error}", { error: String(err) }), "error");
    } finally {
      if (seq === listSeqRef.current) setLoading(false);
    }
  };
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [provider]);
  // Without a connection there was nothing to list. Now there may be one.
  useEffect(() => {
    if (!disabled && loadError) void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [disabled]);

  // The folder shown, once more. Before the first one could be listed there is
  // none: asked for by its empty path, it was the home folder every time.
  const refresh = async () => {
    if (loadError) await load();
    else await fetch(currentPathRef.current);
  };

  // `sendTo` goes through a ref that every render points at its own
  // upload/download, so the handle (made once) never runs a stale one;
  // `goTo` and `refresh` the same for the listing.
  const sendToRef = useRef<(items: FileEntry[], dir: string) => Promise<void>>(async () => {});
  const fetchRef = useRef(fetch);
  fetchRef.current = fetch;
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;
  useImperativeHandle(ref, () => ({
    refresh: () => refreshRef.current(),
    currentDir: () => currentPathRef.current,
    sendTo: (items, dir) => sendToRef.current(items, dir),
    goTo: (path) => fetchRef.current(path, undefined, undefined, true),
  }), []);

  const goUp = () => fetch(provider.parentPath(currentPath), currentPath);

  // ---- selection -------------------------------------------------------------

  // The clicks every desktop file manager has:
  //   - plain click  → just this row (in selection mode: add or remove it)
  //   - Ctrl/⌘+click → add or remove this row
  //   - Shift+click  → the rows from the anchor to this one, added to the
  //                    selection with Ctrl/⌘ or in selection mode
  // Ranges use `ordered` (the rendered order), not `entries`, so they match
  // what is on screen.
  const selectOnly = (path: string) => {
    setSelected(new Set([path]));
    setAnchor(path);
  };
  const toggleRow = (path: string) => {
    const next = new Set(selected);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    setSelected(next);
    setAnchor(path);
    setSelectMode(true);
  };
  // The rows from the anchor to `to`. A run of Shift-clicks or Shift-arrows
  // from one anchor grows and shrinks one range on top of what was selected
  // before the run began: nothing, unless the run adds (`add` at its start).
  // False when the anchor isn't on screen to range from.
  const selectRange = (to: string, ordered: FileEntry[], add: boolean) => {
    const a = ordered.findIndex(x => x.path === lastSelectedPathRef.current);
    const b = ordered.findIndex(x => x.path === to);
    if (a < 0 || b < 0) return false;
    const [lo, hi] = a <= b ? [a, b] : [b, a];
    if (!rangeBaseRef.current) rangeBaseRef.current = add ? new Set(selected) : new Set();
    const next = new Set(rangeBaseRef.current);
    for (const x of ordered.slice(lo, hi + 1)) next.add(x.path);
    setSelected(next);
    if (next.size > 1) setSelectMode(true);
    return true; // the anchor stays where the range started
  };
  const onRowClick = (e: React.MouseEvent, entry: FileEntry, ordered: FileEntry[]) => {
    setCursor(entry.path);
    setKeyNav(false);
    const add = e.ctrlKey || e.metaKey || inMode;
    if (e.shiftKey && selectRange(entry.path, ordered, add)) return;
    if (add) toggleRow(entry.path);
    else selectOnly(entry.path);
  };

  // Forward-walking autocomplete. As the user types a path, look at the
  // segment AFTER the last separator and prefix-match it against whichever
  // directory's listing applies. Three sources, in order of preference:
  //   1. typed path's parent matches the pane's current directory → use
  //      the already-loaded `entries` (free, no SFTP roundtrip).
  //   2. typed parent matches a previously-prefetched lookahead → reuse
  //      that cached listing.
  //   3. typed parent is somewhere else → kick a debounced provider.list
  //      to load it (effect below), then case 2 lights up.
  const [lookaheadParent, setLookaheadParent] = useState<string>("");
  const [lookaheadEntries, setLookaheadEntries] = useState<FileEntry[]>([]);

  // Split the typed input into (parent_dir, leaf_prefix) using either '/'
  // or '\' as the separator so Windows local paths work too.
  const splitInputPath = (input: string): { parent: string; leaf: string } | null => {
    const sep = Math.max(input.lastIndexOf('/'), input.lastIndexOf('\\'));
    if (sep < 0) return null;
    // Keep the trailing separator on the parent so "/var/" parses as
    // parent=/var/, leaf="" — that's what makes typing the slash trigger
    // a fresh listing of the directory below.
    const parent = input.substring(0, sep + 1);
    const leaf = input.substring(sep + 1);
    return { parent, leaf };
  };

  // A typed folder the way the provider names one: no separator at the end,
  // except on a root.
  const typedFolder = (typed: string) =>
    provider.id === "local" ? localDir(typed) : typed.replace(/[\\/]+$/, "") || "/";

  // Prefetch listings for typed paths outside the current directory. Debounced
  // so a fast typist doesn't fire one SFTP request per keystroke; skipped
  // when the typed parent already matches currentPath (free from `entries`).
  useEffect(() => {
    if (!inputFocused) return;
    const split = splitInputPath(tempInput);
    if (!split) return;
    const probe = typedFolder(split.parent);
    if (probe === currentPath || probe === lookaheadParent) return;
    const t = setTimeout(async () => {
      try {
        const result = await provider.list(probe);
        setLookaheadEntries(result.entries);
        // Remembered as typed, not as the provider resolved it (another
        // letter case, a link followed): it is compared with what is typed.
        setLookaheadParent(probe);
      } catch { /* parent doesn't exist (yet) — suggestions just stay empty */ }
    }, 220);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tempInput, inputFocused, currentPath]);

  const suggestions = (() => {
    if (!inputFocused) return [];
    const split = splitInputPath(tempInput);
    if (!split) return [];
    const probe = typedFolder(split.parent);
    const source =
      probe === currentPath      ? entries :
      probe === lookaheadParent  ? lookaheadEntries :
                                   [];
    const leafLower = split.leaf.toLowerCase();
    const found: FileEntry[] = [];
    for (const e of source) {
      if (!e.name.toLowerCase().startsWith(leafLower)) continue;
      found.push(e);
      if (found.length === SUGGESTIONS_MAX) break;
    }
    return found;
  })();

  const pickSuggestion = (e: FileEntry) => {
    setTempInput(e.path);
    if (e.isDir) fetch(e.path);
    setInputFocused(false);
  };

  // ---- path bar folders ---------------------------------------------------------

  const crumbs = useMemo(
    () => (provider.id === "local" || currentPath.startsWith("/") ? pathCrumbs(currentPath) : []),
    [currentPath, provider.id],
  );
  // A long path scrolls inside the bar: keep its end, the folder open now, in
  // view.
  useEffect(() => {
    const el = crumbsRef.current;
    if (el) el.scrollLeft = el.scrollWidth;
  }, [currentPath, inputFocused]);
  useEffect(() => () => {
    if (pathBlurTimerRef.current != null) window.clearTimeout(pathBlurTimerRef.current);
  }, []);

  // ---- context menu auto-close ------------------------------------------------

  useEffect(() => {
    if (!contextMenu) return;
    const onWindowMouseDown = (ev: MouseEvent) => {
      const target = ev.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      setContextMenu(null);
    };
    const timer = setTimeout(() => window.addEventListener("mousedown", onWindowMouseDown), 50);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("mousedown", onWindowMouseDown);
    };
  }, [contextMenu]);

  // Its row is gone once another folder shows.
  useEffect(() => { setContextMenu(null); }, [currentPath]);

  const openMenu = (e: React.MouseEvent, entry: FileEntry) => {
    e.preventDefault();
    e.stopPropagation();
    // Right-click on a row that isn't already part of the selection should
    // switch focus to it (Explorer/Finder behaviour), out of selection mode
    // too, so the menu acts on that row alone. Right-click on a row that IS
    // selected keeps the multi-selection so bulk actions apply.
    if (!selected.has(entry.path)) {
      selectOnly(entry.path);
      setSelectMode(false);
    }
    setCursor(entry.path);
    setKeyNav(false);
    setContextMenu({ x: e.clientX, y: e.clientY, entry });
  };
  // The menu opens at the pointer and moves up or left as far as it has to
  // to stay in the window, by its own size.
  useLayoutEffect(() => {
    const el = menuRef.current;
    if (!contextMenu || !el) return;
    const { width, height } = el.getBoundingClientRect();
    const x = Math.max(4, Math.min(contextMenu.x, window.innerWidth - width - 4));
    const y = Math.max(4, Math.min(contextMenu.y, window.innerHeight - height - 4));
    if (x !== contextMenu.x || y !== contextMenu.y) setContextMenu({ ...contextMenu, x, y });
  }, [contextMenu]);

  // ---- drag-source -------------------------------------------------------------

  const DRAG_START_THRESHOLD = 6;

  // Files and folders alike. A row that is part of the selection takes the
  // whole selection along; any other row goes alone.
  const handleRowMouseDown = (e: React.MouseEvent, entry: FileEntry) => {
    // Copy path's click (see onRowAuxClick): the wheel button's own scrolling
    // doesn't start.
    if (e.button === 1 && matchClick(e.nativeEvent, FILE_SHORTCUTS)) e.preventDefault();
    if (disabled || e.button !== 0) return;

    const startX = e.clientX;
    const startY = e.clientY;
    let dragStarted = false;
    const entries = selected.has(entry.path)
      ? sortedEntries.filter((x) => selected.has(x.path))
      : [entry];

    const onMove = (ev: MouseEvent) => {
      if (!dragStarted) {
        if (Math.abs(ev.clientX - startX) < DRAG_START_THRESHOLD &&
            Math.abs(ev.clientY - startY) < DRAG_START_THRESHOLD) return;
        dragStarted = true;
      }
      onDragMove({
        paneId: provider.id as "local" | "remote",
        entries,
        x: ev.clientX,
        y: ev.clientY,
      });
    };

    const onUp = () => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
      // Workspace listens for its own `mouseup` and uses the active drag (which
      // we keep up to date via `onDragMove`) to dispatch the cross-pane
      // transfer. We just clear our local indicator here.
      onDragMove(null);
    };

    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  };

  // Live-edit toast. `sftp_open_remote_file` downloads the file to a temp
  // dir, opens it in the system editor, and watches the file's mtime.
  // Every time the user saves, Rust pushes the change back to the server
  // and emits `sftp-sync-status-{id}`, so the user sees their save actually
  // landed. One that didn't is told by the app (DesktopApp, "live-edit-trouble"):
  // this pane may be closed by then.
  useEffect(() => {
    if (!sessionId) return;
    // Unlistened through the promise: the panel can close before it settles.
    const sub = listen<{ status: string; message?: string }>(
      `sftp-sync-status-${sessionId}`,
      (event) => {
        const { status, message } = event.payload || ({} as any);
        if (status === "success") notify(message || t("Changes uploaded"), "success");
      },
    );
    return () => { sub.then((fn) => fn()); };
  }, [sessionId]);

  // ---- OS-level drag-drop into this pane --------------------------------------
  // Tauri 2 routes OS file drops through `tauri://drag-drop`; HTML5 drop events
  // fire too but their `File.path` is empty inside Tauri. We listen to this
  // window's drops (a tab moved to a window of its own has its panes there)
  // and dispatch only when the cursor landed inside our root: anywhere in the
  // pane, the selection bar over the list's end included.
  //
  // Only the remote pane takes OS drops (they're uploads). The local pane is
  // given a sessionId too, for its Upload button, so checking that alone made
  // a drop on the local pane upload the files to `<local folder>/<name>` on
  // the server.

  useEffect(() => {
    if (!sessionId || provider.id !== "remote") return;
    // Unlistened through the promise: the panel can close before it settles.
    const sub = getCurrentWebviewWindow().listen<{ paths: string[]; position: { x: number; y: number } }>(
      "tauri://drag-drop",
      async (event) => {
        const { paths, position } = event.payload || ({} as any);
        if (!paths?.length || !paneRef.current) return;
        // Physical pixels on Windows; elementFromPoint takes CSS pixels, which
        // is what macOS and Linux report. At another scale than 100% this
        // tested a point further out: the other pane, or another server's.
        const scale = IS_WINDOWS ? window.devicePixelRatio : 1;
        const hit = document.elementFromPoint(position.x / scale, position.y / scale);
        if (!hit || !paneRef.current.contains(hit)) return;
        setDragOver(false);
        const dir = currentPathRef.current;
        const batch: OverwriteBatch = { kind: "ask" };
        let count = 0;
        let cancelled = false;
        // The rest starts from this window: the tab can't move meanwhile.
        const done = markBusy(sessionId, t("Wait for the file transfers to finish."));
        try {
          for (const p of paths) {
            if (cancelled) break;
            const name = (IS_WINDOWS ? p.split(/[\\/]/) : p.split("/")).pop() || "file";
            notify(t("Uploading {name}...", { name }), "info");
            try {
              // A folder goes as in uploadItems: it is given the folder it goes
              // into. As a file, Unix opens it, and the remote file is created
              // or emptied before the first read fails.
              const isDir = await invoke<boolean>("local_is_dir", { path: p }).catch(() => false);
              const cmd = isDir ? "sftp_upload_dir" : "sftp_upload_file";
              const remote = isDir ? dir : dir.endsWith("/") ? `${dir}${name}` : `${dir}/${name}`;
              const res = await transferWithOverwriteCheck(
                (ow) => invoke(cmd, { sessionId, localPath: p, remotePath: remote, overwrite: ow }),
                name, "upload", paths.length, batch, overwritePrompt
              );
              if (res === "done") { count++; notify(t("Uploaded {name}", { name }), "success"); }
              if (res === "cancelled") { cancelled = true; }
            } catch (err: any) {
              // Stopped from its card: the rest of the batch stops with it.
              if (String(err) === "cancelled") { cancelled = true; break; }
              notify(t("Upload failed: {error}", { error: String(err) }), "error");
            }
          }
        } finally {
          done();
        }
        if (cancelled) notify(count > 0 ? t("Upload stopped after {count} of {total} items", { count, total: paths.length }) : t("Upload batch cancelled"), "info");
        // Only if the pane is still there: the user may have moved on.
        await refreshAfterJob(dir);
      }
    );
    return () => { sub.then((fn) => fn()); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, provider.id]);

  // ---- modals -----------------------------------------------------------------

  // Properties shows the path's current mode and owner, read fresh and
  // following symlinks: chmod/chown on a link change its target, and the
  // listing only has the link's own mode (777). The setuid/setgid/sticky
  // bits are kept so Save can't drop them.
  const openProperties = async (entry: FileEntry) => {
    setContextMenu(null);
    let permissions = entry.permissions;
    let uid = entry.uid;
    if (provider.stat) {
      try {
        ({ permissions, uid } = await provider.stat(entry.path));
      } catch (err: any) {
        notify(t("Properties: {error}", { error: String(err) }), "error");
        return;
      }
    }
    const mode = permissions !== undefined ? permissions & 0o7777 : 0o755;
    setModal({ type: "properties", dir: currentPath, entry, v1: mode.toString(8).padStart(3, "0"), v2: uid?.toString(), orig: { mode, uid } });
  };

  // The dialog stays up until the server answers: a second Enter on a slow
  // link would run the rename or mkdir again, and report a failure over one
  // that worked.
  const submittingRef = useRef(false);
  const submitModal = async () => {
    if (!modal || submittingRef.current) return;
    submittingRef.current = true;
    const { type, dir, entry, v1, v2 } = modal;
    if (type === "archive") {
      // The dialog stays open when the name is refused; the job itself runs
      // on after it closes.
      try {
        if (await startArchive(dir, modal.items ?? [], v1 || "", (v2 || "zip") as ArchiveFormat)) setModal(null);
      } finally {
        submittingRef.current = false;
      }
      return;
    }
    try {
      if (type === "rename" && entry && v1) {
        const destDir = provider.parentPath(entry.path);
        const dest = provider.joinPath(destDir, v1);
        await provider.rename(entry.path, dest);
        // The row keeps its place in the selection and the keyboard's place
        // under its new name (the refresh below keeps both).
        setSelected((prev) => {
          if (!prev.has(entry.path)) return prev;
          const next = new Set(prev);
          next.delete(entry.path);
          return next.add(dest);
        });
        if (lastSelectedPathRef.current === entry.path) setAnchor(dest);
        setCursor(dest);
        revealRef.current = { path: dest, block: "nearest" };
        notify(t("Renamed to {name}", { name: v1 }), "success");
      } else if (type === "move" && entry && v1) {
        // v1 is the destination *directory* the user typed (matches the
        // bulk-move semantics so users have a single mental model). We
        // append the entry's own name so the item keeps its filename. To
        // change the filename, the user picks "Rename" instead.
        const destDir = typedFolder(v1);
        const dest = provider.joinPath(destDir, entry.name);
        if (dest === entry.path) throw new Error(t("Destination is the current location — nothing to move."));
        await provider.rename(entry.path, dest);
        notify(t("Moved {name} → {dir}", { name: entry.name, dir: destDir }), "success");
      } else if (type === "move-bulk" && v1) {
        // v1 is the destination *directory*; each selected item keeps its
        // own name under it.
        const dest = typedFolder(v1);
        const items = modal.items ?? [];
        let count = 0;
        for (const it of items) {
          try {
            await provider.rename(it.path, provider.joinPath(dest, it.name));
            count++;
          } catch (err: any) {
            notify(t("Move failed for {name}: {error}", { name: it.name, error: String(err) }), "error");
          }
        }
        if (count > 0) {
          setSelected(new Set());
          setAnchor(null);
          notify(items.length === 1 ? t("Moved {name} → {dir}", { name: items[0].name, dir: dest }) : t("Moved {count} of {total} items → {dir}", { count, total: items.length, dir: dest }), "success");
        }
      } else if (type === "mkdir" && v1) {
        const made = provider.joinPath(dir, v1);
        await provider.mkdir(made);
        if (dir === currentPathRef.current) {
          selectOnly(made);
          setCursor(made);
          revealRef.current = { path: made, block: "nearest" };
        }
        notify(t("Created {name}", { name: v1 }), "success");
      } else if (type === "properties" && entry && v1 && provider.chmod) {
        const mode = parseInt(v1, 8);
        if (isNaN(mode) || mode < 0 || mode > 0o7777) throw new Error(t("Invalid octal mode"));
        const orig = modal.orig;
        // Only what changed. Owner first: Linux clears setuid/setgid on a
        // chown, so the mode goes on after it (again, if it has those bits).
        let chowned = false;
        if (v2 && provider.chown) {
          const uid = parseInt(v2);
          if (!isNaN(uid) && uid !== orig?.uid) {
            await provider.chown(entry.path, uid, null); // null: keep the group
            chowned = true;
          }
        }
        const chmodded = mode !== orig?.mode || (chowned && (mode & 0o6000) !== 0);
        if (chmodded) await provider.chmod(entry.path, mode);
        notify(chowned || chmodded ? t("Properties updated") : t("Nothing changed"), chowned || chmodded ? "success" : "info");
      }
      await refreshAfterJob(currentPath);
    } catch (err: any) {
      notify(t("Failed: {error}", { error: String(err) }), "error");
    } finally {
      submittingRef.current = false;
      setModal(null);
    }
  };

  // Once a dialog closes the list has the keyboard again (F2, a new name,
  // Enter, and the arrows go on from the renamed row).
  const hadModalRef = useRef(false);
  useEffect(() => {
    const active = document.activeElement;
    if (hadModalRef.current && !modal && (!active || active === document.body)) {
      dropTargetRef.current?.focus({ preventScroll: true });
    }
    hadModalRef.current = !!modal;
  }, [modal]);

  // ---- removal ----------------------------------------------------------------

  const confirmDialog = useConfirm();
  const overwritePrompt = useOverwritePrompt();

  // Bulk-aware delete. Pops a single confirm dialog regardless of count, then
  // applies provider.remove to each item in turn — best-effort: an item that
  // fails doesn't halt the rest, and one toast says how the batch went.
  // Selection is cleared on success so the user isn't left with stale paths
  // highlighted.
  const removeItems = async (items: FileEntry[]) => {
    if (items.length === 0) return;
    const ok = await confirmDialog({
      title: items.length === 1 ? t("Delete item") : t("Delete {count} items", { count: items.length }),
      message: items.length === 1
        ? (items[0].isSymlink
            ? t("Delete the link “{name}”? Only the link is removed; what it points to is not touched.", { name: items[0].name })
            : items[0].isDir
            ? t("Permanently delete folder “{name}” and everything inside?", { name: items[0].name })
            : t("Permanently delete “{name}”?", { name: items[0].name }))
        : t("Permanently delete {count} items? Folders include their contents; links are removed without touching what they point to.", { count: items.length }),
      okLabel: t("Delete"),
      destructive: true,
    });
    if (!ok) return;
    let count = 0;
    // The first item that could not be deleted, and why. One toast has to
    // say how the whole batch went, so only the first is kept.
    let failure: { name: string; reason: string } | null = null;
    let failed = 0;
    let stopped = false;
    for (const it of items) {
      try { await provider.remove(it.path, it.isDir, it.isSymlink); count++; }
      catch (err: any) {
        // A remote folder's delete was stopped from its card: the rest of
        // the batch stops with it.
        if (String(err) === "cancelled") { stopped = true; break; }
        failed++;
        failure ??= { name: it.name, reason: String(err) };
      }
    }
    if (count > 0) {
      setSelected(new Set());
      setAnchor(null);
    }
    if (stopped) {
      notify(count > 0 ? t("Delete stopped after {count} of {total} items", { count, total: items.length }) : t("Delete stopped. What was already removed is gone."), "info");
    } else if (failure) {
      notify(
        items.length === 1
          ? t("Delete failed for {name}: {reason}", { name: failure.name, reason: failure.reason })
          : failed === 1
          ? t("Deleted {count} of {total} items. {name}: {reason}", { count, total: items.length, name: failure.name, reason: failure.reason })
          : t("Deleted {count} of {total} items. {failed} failed; the first: {name}: {reason}", { count, total: items.length, failed, name: failure.name, reason: failure.reason }),
        "error",
      );
    } else {
      notify(items.length === 1 ? t("Deleted {name}", { name: items[0].name }) : t("Deleted {count} of {total} items", { count, total: items.length }), "success");
    }
    // A folder that could not be removed completely, or whose delete was
    // stopped, may have lost part of its contents: show what is there now,
    // if the pane is still there.
    await refreshAfterJob(currentPath);
  };

  // ---- archive and extract ------------------------------------------------------

  // Names that differ only by case are one entry on a Windows or macOS disk;
  // on a server they are two.
  const foldCase = provider.id === "local" && (provider.pathSep === "\\" || /Mac/i.test(navigator.platform));
  const sameName = (a: string, b: string) => (foldCase ? a.toLowerCase() === b.toLowerCase() : a === b);

  // Each running job's row key → the id of the backend call it is in now
  // (null once cancelled). A ref, so Cancel always reaches the current call.
  const jobCallsRef = useRef(new Map<string, string | null>());

  // Runs a job as a row with a Cancel button until it ends; several can run
  // at once. `work` asks `nextId` for the id of each backend call it makes, so
  // Cancel reaches whichever is running, and a job cancelled between two
  // calls doesn't start the next one.
  const runJob = async (label: string, work: (nextId: () => string) => Promise<void>) => {
    const key = newArchiveJobId();
    jobCallsRef.current.set(key, key);
    setJobs((cur) => [...cur, { id: key, label, cancelling: false }]);
    // Its row and Cancel are this window's.
    const done = sessionId ? markBusy(sessionId, t("Wait for the archive job to finish.")) : () => {};
    let calls = 0;
    const nextId = () => {
      if (jobCallsRef.current.get(key) === null) throw JOB_CANCELLED;
      const id = calls++ === 0 ? key : newArchiveJobId();
      jobCallsRef.current.set(key, id);
      return id;
    };
    try {
      await work(nextId);
    } finally {
      done();
      jobCallsRef.current.delete(key);
      setJobs((cur) => cur.filter((job) => job.id !== key));
    }
  };

  const cancelJob = (key: string) => {
    const call = jobCallsRef.current.get(key);
    if (call === undefined || call === null) return;
    jobCallsRef.current.set(key, null);
    setJobs((cur) => cur.map((job) => (job.id === key ? { ...job, cancelling: true } : job)));
    cancelArchiveJob(call).catch(() => {});
  };

  // Shows what a finished job made, if the pane is still in that folder: the
  // folder lists again (the selection stays) and `reveal` is scrolled to.
  const refreshAfterJob = async (dir: string, reveal?: string) => {
    if (currentPathRef.current !== dir) return;
    if (reveal) revealRef.current = { path: reveal, block: "nearest" };
    await fetch(dir);
  };

  const jobFailed = (what: "archive" | "extract", err: unknown) => {
    const reason = String(err);
    if (reason === JOB_CANCELLED) notify(what === "archive" ? t("Archive cancelled") : t("Extract cancelled"), "info");
    else notify(what === "archive" ? t("Archive failed: {reason}", { reason }) : t("Extract failed: {reason}", { reason }), "error", 8000);
  };

  const openArchiveDialog = (items: FileEntry[]) => {
    if (items.length === 0) return;
    // The folder's own name, for several items; none at a root ("/", "C:\").
    const last = currentPath.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || "";
    const dirName = last.includes(":") ? "" : last;
    let format: ArchiveFormat = provider.id === "remote" ? "tar.gz" : "zip";
    try {
      const saved = localStorage.getItem(archiveFormatKey(provider.id));
      const known = ARCHIVE_FORMATS.find((f) => f.format === saved);
      if (known) format = known.format;
    } catch { /* storage unavailable: keep the default */ }
    setModal({
      type: "archive",
      dir: currentPath,
      items,
      v1: suggestArchiveBase(items, dirName, entries.map((e) => e.name), foldCase),
      v2: format,
    });
  };

  // False when the name is refused (the dialog stays open). True once the job
  // has started; it reports its own result.
  const startArchive = async (dir: string, items: FileEntry[], base: string, format: ArchiveFormat): Promise<boolean> => {
    const name = base.trim() ? archiveFileName(base, format) : "";
    if (!name || /[\\/\0]/.test(name)) {
      notify(t("Invalid archive name"), "error");
      return false;
    }
    if (items.some((it) => sameName(it.name, name))) {
      notify(t("{name} is one of the items being archived", { name }), "error");
      return false;
    }
    // The listing tells while it is still that folder's; the backend does anyway.
    const clash = dir === currentPath ? entries.filter((e) => sameName(e.name, name)) : [];
    // A folder is never replaced, so it isn't offered.
    if (clash.some((e) => e.isDir)) {
      notify(t("A folder named {name} is already here", { name }), "error");
      return false;
    }
    const replace = () => confirmDialog({
      title: t("Replace archive"),
      message: t("“{name}” already exists in this folder. Replace it?", { name }),
      okLabel: t("Replace"),
      destructive: true,
    });
    let overwrite = false;
    if (clash.length > 0) {
      if (!(await replace())) return false;
      overwrite = true;
    }
    try { localStorage.setItem(archiveFormatKey(provider.id), format); } catch { /* not remembered */ }
    const names = items.map((it) => it.name);
    const label = items.length === 1 ? items[0].name : tn(items.length, "{count} item", "{count} items");
    void runJob(t("Archiving {label} → {name}", { label, name }), async (nextId) => {
      try {
        let warning: string | null;
        try {
          warning = await provider.archive(dir, names, name, format, overwrite, nextId());
        } catch (err) {
          // The listing was out of date: the name is taken after all.
          if (overwrite || !String(err).startsWith("EXISTS:")) throw err;
          if (!(await replace())) return;
          warning = await provider.archive(dir, names, name, format, true, nextId());
        }
        if (warning) notify(t("Created {name}, with a warning:\n{warning}", { name, warning }), "info", 10000);
        else notify(t("Created {name}", { name }), "success");
        await refreshAfterJob(dir, provider.joinPath(dir, name));
      } catch (err) {
        jobFailed("archive", err);
      }
    });
    return true;
  };

  // `intoFolder`: into a folder named after the archive; otherwise into this
  // folder. Same-named files are replaced without asking, so anything but a
  // brand-new folder is confirmed first.
  const extractEntry = async (entry: FileEntry, intoFolder: boolean) => {
    const dir = currentPath;
    const folder = intoFolder ? extractFolderName(entry.name) : null;
    if (intoFolder && !folder) return;
    const destDir = folder ? provider.joinPath(dir, folder) : dir;
    const fresh = folder !== null && !entries.some((e) => sameName(e.name, folder));
    if (!fresh) {
      const ok = await confirmDialog({
        title: t("Extract archive"),
        message: t("Extract “{name}” into {dir}? Files with the same names are replaced.", { name: entry.name, dir: destDir }),
        okLabel: t("Extract"),
      });
      if (!ok) return;
    }
    void runJob(t("Extracting {name}", { name: entry.name }), async (nextId) => {
      try {
        const warning = await provider.extract(dir, entry.name, folder, nextId());
        if (warning) notify(t("Extracted {name}, with a warning:\n{warning}", { name: entry.name, warning }), "info", 10000);
        else notify(t("Extracted {name}", { name: entry.name }), "success");
        await refreshAfterJob(dir, folder ? destDir : undefined);
      } catch (err) {
        jobFailed("extract", err);
      }
    });
  };

  // ---- contextual actions -----------------------------------------------------

  // Remote → local download. Bulk-aware, folder-aware. Destination is
  // whatever the local pane is currently showing (`getOppositeDir`) — that's
  // almost always what the user wants and saves the round-trip through a
  // folder picker every single time. Only falls back to the native picker
  // if the sibling pane hasn't reported a directory yet (e.g. it's still
  // loading). Folders go through `sftp_download_dir` which walks the tree
  // and preserves structure; individual files go through the single-file
  // command. Both paths emit progress on the same `sftp-transfer-{id}`
  // channel so the user sees uniform cards.
  // `into`: the local folder to download into (a drop on the local pane, or
  // on a folder row in it) in place of the folder that pane shows.
  const downloadItems = async (items: FileEntry[], into?: string) => {
    if (!sessionId || items.length === 0) return;
    let dest = into ?? getOppositeDir?.();
    if (!dest) {
      // Fallback destination when the sibling pane hasn't reported a dir
      // yet. Desktop opens the rfd folder picker; Android has no picker
      // that returns a real filesystem path we can hand to Rust, so we
      // land in the app-visible default (Downloads or, if scoped storage
      // blocks it, app-scoped external files). Users can navigate from
      // there if they want a different subfolder.
      try {
        // iOS: the app's Documents folder (Files › On My iPhone › Submarine).
        dest = IS_ANDROID
          ? ((await invoke<string>("android_default_local_dir")) || undefined)
          : IS_IOS
            ? ((await invoke<string>("local_home_dir")) || undefined)
            : ((await invoke<string | null>("select_local_folder")) || undefined);
      } catch (err: any) { notify(t("Pick folder failed: {error}", { error: String(err) }), "error"); return; }
      if (!dest) return;
    }
    const destDir = localDir(dest);
    const fileCount = items.filter(e => !e.isDir).length;
    const dirCount  = items.filter(e =>  e.isDir).length;
    const summary =
      items.length === 1
        ? (items[0].isDir ? t("Downloading folder {name}…", { name: items[0].name }) : t("Downloading {name}…", { name: items[0].name }))
        : !dirCount
          ? tn(fileCount, "Downloading {count} file…", "Downloading {count} files…")
          : !fileCount
            ? tn(dirCount, "Downloading {count} folder…", "Downloading {count} folders…")
            : t("Downloading {files} and {folders}…", {
                files: tn(fileCount, "{count} file", "{count} files"),
                folders: tn(dirCount, "{count} folder", "{count} folders"),
              });
    notify(summary, "info");
    const batch: OverwriteBatch = { kind: "ask" };
    let count = 0;
    const copied = new Set<string>();
    let cancelled = false;
    const limits = await invoke<BatchLimits>("sftp_batch_limits", { sessionId }).catch(() => ONE_BY_ONE);
    // The rest of the batch starts from this window: the tab can't move to
    // another one meanwhile (util/detach).
    const done = markBusy(sessionId, t("Wait for the file transfers to finish."));
    await moveInTurn(items, limits.at_once, aloneInBatch(items, limits.alone_down), () => cancelled, async (e) => {
      try {
        // A folder is given the folder it goes into (the backend adds its
        // name), a file the full path it is saved as.
        const dest = e.isDir ? destDir : localJoin(destDir, e.name);
        const cmd = e.isDir ? "sftp_download_dir" : "sftp_download_file";
        const res = await transferWithOverwriteCheck(
          (ow) => invoke(cmd, { sessionId, remotePath: e.path, localPath: dest, overwrite: ow }),
          e.name, "download", items.length, batch, overwritePrompt
        );
        if (res === "done") { count++; copied.add(e.path); }
        if (res === "cancelled") { cancelled = true; }
      } catch (err: any) {
        // Stopped from its card: the rest of the batch stops with it.
        if (String(err) === "cancelled") { cancelled = true; return; }
        notify(t("Download failed for {name}: {error}", { name: e.name, error: String(err) }), "error");
      }
    }).finally(done);
    deselectCopied(copied);
    if (count > 0) onTransferred?.();
    if (cancelled) {
      notify(count > 0 ? t("Download stopped after {count} of {total} items", { count, total: items.length }) : t("Download batch cancelled"), "info");
    } else if (count > 0) {
      notify(items.length === 1 ? t("Downloaded {name}", { name: items[0].name }) : t("Downloaded {count} of {total} items", { count, total: items.length }), "success");
    }
  };

  // Local → remote upload. Mirror of downloadItems — handles both files
  // (sftp_upload_file) and directories (sftp_upload_dir recursive walk).
  // Destination is whatever directory the remote pane is showing; if the
  // remote pane hasn't reported one yet (still loading), we bail with a
  // clear error rather than guessing the home dir.
  // `into`: the remote folder to upload into, as with downloadItems.
  const uploadItems = async (items: FileEntry[], into?: string) => {
    if (!sessionId || items.length === 0) return;
    const dest = into ?? getOppositeDir?.();
    if (!dest) { notify(t("Open a directory in the remote pane first."), "error"); return; }
    const trimmed = dest.replace(/[\\/]+$/, "");
    const fileCount = items.filter((e) => !e.isDir).length;
    const dirCount = items.filter((e) => e.isDir).length;
    const summary = items.length === 1
      ? (items[0].isDir ? t("Uploading folder {name}…", { name: items[0].name }) : t("Uploading {name}…", { name: items[0].name }))
      : !dirCount
        ? tn(fileCount, "Uploading {count} file…", "Uploading {count} files…")
        : fileCount === 1
          ? tn(dirCount, "Uploading {files} file + {count} folder…", "Uploading {files} file + {count} folders…", { files: fileCount })
          : tn(dirCount, "Uploading {files} files + {count} folder…", "Uploading {files} files + {count} folders…", { files: fileCount });
    notify(summary, "info");
    const batch: OverwriteBatch = { kind: "ask" };
    let count = 0;
    const copied = new Set<string>();
    let cancelled = false;
    const limits = await invoke<BatchLimits>("sftp_batch_limits", { sessionId }).catch(() => ONE_BY_ONE);
    // The rest of the batch starts from this window: the tab can't move to
    // another one meanwhile (util/detach).
    const done = markBusy(sessionId, t("Wait for the file transfers to finish."));
    await moveInTurn(items, limits.at_once, aloneInBatch(items, limits.alone_up), () => cancelled, async (e) => {
      try {
        // For files we pass the remote target as a full file path; for dirs
        // we pass the remote PARENT and sftp_upload_dir hangs the source
        // basename underneath it (same convention as sftp_download_dir).
        const remotePath = e.isDir ? trimmed : `${trimmed}/${e.name}`;
        const cmd = e.isDir ? "sftp_upload_dir" : "sftp_upload_file";
        const res = await transferWithOverwriteCheck(
          (ow) => invoke(cmd, { sessionId, localPath: e.path, remotePath, overwrite: ow }),
          e.name, "upload", items.length, batch, overwritePrompt
        );
        if (res === "done") { count++; copied.add(e.path); }
        if (res === "cancelled") { cancelled = true; }
      } catch (err: any) {
        // Stopped from its card: the rest of the batch stops with it.
        if (String(err) === "cancelled") { cancelled = true; return; }
        notify(t("Upload failed for {name}: {error}", { name: e.name, error: String(err) }), "error");
      }
    }).finally(done);
    deselectCopied(copied);
    if (count > 0) onTransferred?.();
    if (cancelled) {
      notify(count > 0 ? t("Upload stopped after {count} of {total} items", { count, total: items.length }) : t("Upload batch cancelled"), "info");
    } else if (count > 0) {
      notify(items.length === 1 ? t("Uploaded {name}", { name: items[0].name }) : t("Uploaded {count} of {total} items", { count, total: items.length }), "success");
    }
  };
  sendToRef.current = (items, dir) => (provider.id === "remote" ? downloadItems(items, dir) : uploadItems(items, dir));

  // Remote: open in OS default editor with a save-watcher that re-uploads on
  // every change. Backed by the existing `sftp_open_remote_file` command.
  const liveEditEntry = async (entry: FileEntry) => {
    if (!sessionId || entry.isDir) return;
    try {
      notify(t("Opening {name} in default editor…", { name: entry.name }), "info");
      await invoke("sftp_open_remote_file", { sessionId, remotePath: entry.path });
    } catch (err: any) {
      notify(t("Open failed: {error}", { error: String(err) }), "error");
    }
  };

  // Local: open file in default OS application.
  const openLocalEntry = async (entry: FileEntry) => {
    if (entry.isDir) { fetch(entry.path); return; }
    try {
      await invoke("local_open_file", { localPath: entry.path });
    } catch (err: any) {
      notify(t("Open failed: {error}", { error: String(err) }), "error");
    }
  };

  // Copy name / Copy path in a row's menu. `done` is the message once copied.
  const copyText = async (text: string, done: string) => {
    try {
      await copyToClipboard(text);
      notify(done, "success");
    } catch (err: any) {
      notify(t("Copy failed: {error}", { error: String(err) }), "error");
    }
  };

  // Copy path's click (Settings → Keyboard shortcuts; a middle click by
  // default, as in MobaXterm, #437): the path of the row under the pointer,
  // whatever is selected.
  const onRowAuxClick = (e: React.MouseEvent, entry: FileEntry) => {
    if (disabled || matchClick(e.nativeEvent, FILE_SHORTCUTS) !== "copyPath") return;
    e.preventDefault();
    void copyText(entry.path, t("Copied path"));
  };

  // Local: reveal in OS file manager.
  const revealLocalEntry = async (entry: FileEntry) => {
    try {
      await invoke("local_open_in_explorer", { localPath: entry.path });
    } catch (err: any) {
      notify(t("Reveal failed: {error}", { error: String(err) }), "error");
    }
  };

  // A double-click or Enter on a row.
  const openEntry = (entry: FileEntry) => {
    if (entry.isDir) { fetch(entry.path); return; }
    if (entry.brokenLink) { notify(t("“{name}” is a broken link: its target is missing or not accessible.", { name: entry.name }), "error"); return; }
    // For files: remote → live-edit (download + open editor + auto-upload on
    // save); local → open in the OS default app. Both are desktop-only — on
    // Android opening a file is a no-op (there's no OS default editor to hand
    // off to).
    if (IS_MOBILE) return;
    if (provider.id === "remote") liveEditEntry(entry);
    else openLocalEntry(entry);
  };

  // ---- owners -----------------------------------------------------------------
  // The remote OWNER column: an SFTP listing has only numeric uids, so the
  // names are looked up on the server (sftp_resolve_owners) for uids not
  // asked about yet, and kept for this pane. A server that can't do it (no
  // POSIX sh), or two failed lookups, stop the asking: SFTP-only accounts
  // aren't sent an exec on every folder change. Without a name the uid shows.
  const [owners, setOwners] = useState<Map<number, string>>(() => new Map());
  const ownersAskedRef = useRef(new Set<number>());
  const ownerFailuresRef = useRef(0);
  useEffect(() => {
    if (provider.id !== "remote" || !sessionId || ownerFailuresRef.current >= 2) return;
    const ask = [...new Set(entries.map((e) => e.uid).filter((u): u is number => typeof u === "number"))]
      .filter((u) => !ownersAskedRef.current.has(u));
    if (ask.length === 0) return;
    ask.forEach((u) => ownersAskedRef.current.add(u));
    invoke<{ owners: { uid: number; name: string }[]; status: string }>("sftp_resolve_owners", { sessionId, uids: ask })
      .then((found) => {
        if (found.status !== "complete") ownerFailuresRef.current = 2;
        if (found.owners.length === 0) return;
        setOwners((prev) => {
          const next = new Map(prev);
          for (const o of found.owners) next.set(o.uid, o.name);
          return next;
        });
      })
      .catch(() => {
        ownerFailuresRef.current += 1;
        ask.forEach((u) => ownersAskedRef.current.delete(u));
      });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entries]);
  const ownerName = (entry: FileEntry) =>
    entry.uid === undefined ? "" : owners.get(entry.uid) ?? String(entry.uid);

  // ---- compare (#18) ------------------------------------------------------------

  useEffect(() => { onEntriesChange?.(entries); }, [entries]); // eslint-disable-line react-hooks/exhaustive-deps
  const compareMarks = useMemo(
    () => (compareWith ? compareListings(entries, compareWith) : null),
    [entries, compareWith],
  );

  // ---- sorting ----------------------------------------------------------------

  // Kept between renders, and so are the rows: the pane renders for many things
  // that leave the list as it is (a key in the path box, the divider of the tool
  // panel), and sorting and building thousands of rows for each of them took
  // the thread from the terminal beside it.
  const sortedEntries = useMemo(() => {
    const sorted = [...entries].sort((a, b) => {
      if (a.isDir !== b.isDir) return b.isDir ? 1 : -1;
      let va: any, vb: any;
      switch (sort.column) {
        case "name": va = a.name.toLowerCase(); vb = b.name.toLowerCase(); break;
        case "size": va = a.isDir ? -1 : a.size; vb = b.isDir ? -1 : b.size; break;
        case "modified": va = a.modified || 0; vb = b.modified || 0; break;
        case "permissions": va = a.permissions || 0; vb = b.permissions || 0; break;
        case "owner": va = ownerName(a).toLowerCase(); vb = ownerName(b).toLowerCase(); break;
      }
      if (va < vb) return sort.asc ? -1 : 1;
      if (va > vb) return sort.asc ? 1 : -1;
      return 0;
    });
    const matches = nameFilterMatcher(nameFilter);
    const named = matches ? sorted.filter(e => matches(e.name)) : sorted;
    return compareMarks && hideSame ? named.filter((e) => e.isDir || compareMarks.has(e.path)) : named;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entries, sort, nameFilter, compareMarks, hideSame, owners]);
  const filteredOut = nameFilter.trim() || (compareMarks && hideSame) ? entries.length - sortedEntries.length : 0;

  // As wide as the folder's longest name needs (see NAME_MIN). Measured on
  // the whole listing, so the columns hold still while a filter is typed.
  const ownNameWidth = useMemo(() => {
    if (!listFont) return NAME_MIN;
    const text = widestName(entries.map((e) => e.name), listFont, NAME_MAX - NAME_CHROME);
    return Math.min(NAME_MAX, Math.max(NAME_MIN, Math.ceil(text) + NAME_CHROME));
  }, [entries, listFont]);
  const nameWidth = setWidths.name ?? ownNameWidth;

  // A new folder starts at the top; then the row `fetch` (or a dialog) asked
  // for comes into view.
  useLayoutEffect(() => {
    if (dropTargetRef.current) dropTargetRef.current.scrollTop = 0;
  }, [currentPath]);
  useLayoutEffect(() => {
    const reveal = revealRef.current;
    if (!reveal) return;
    revealRef.current = null;
    const index = sortedEntries.findIndex((e) => e.path === reveal.path);
    (listRef.current?.children[index] as HTMLElement | undefined)?.scrollIntoView({ block: reveal.block });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entries]);

  // ---- select-all -------------------------------------------------------------
  // Over the rows on screen: a filter leaves the others out, and typing one
  // drops the rows it hides from the selection, so what is selected is always
  // what the selection bar and the menu act on.
  const selectAllVisible = () => {
    if (sortedEntries.length === 0) return;
    setSelected(new Set(sortedEntries.map(e => e.path)));
    setAnchor(sortedEntries[sortedEntries.length - 1].path);
    setSelectMode(true);
  };
  const clearSelection = () => {
    setSelected(new Set());
    setAnchor(null);
  };
  const selectedEntries = sortedEntries.filter(e => selected.has(e.path));

  // While the selection bar is up, the message and the running jobs at the
  // pane's bottom right sit above it: a long job's row must not cover the
  // bar's buttons. The bar wraps to two rows in a narrow pane, so its top is
  // measured, not assumed.
  const selBarRef = useRef<HTMLDivElement | null>(null);
  const [noticeLift, setNoticeLift] = useState(0);
  const barUp = selectedEntries.length > 0;
  useLayoutEffect(() => {
    const bar = selBarRef.current;
    const pane = paneRef.current;
    if (!barUp || !bar || !pane) { setNoticeLift(0); return; }
    const measure = () => setNoticeLift(Math.max(0, Math.round(pane.getBoundingClientRect().bottom - bar.getBoundingClientRect().top)));
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(bar);
    observer.observe(pane);
    return () => observer.disconnect();
  }, [barUp]);
  const allSelected = sortedEntries.length > 0 && selectedEntries.length === sortedEntries.length;
  useEffect(() => {
    if (selected.size === 0) return;
    const shown = new Set(sortedEntries.map((e) => e.path));
    const kept = [...selected].filter((p) => shown.has(p));
    if (kept.length === selected.size) return;
    setSelected(new Set(kept));
    const anchor = lastSelectedPathRef.current;
    setAnchor(anchor && shown.has(anchor) ? anchor : null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nameFilter]);

  // ---- keyboard ---------------------------------------------------------------
  // The list takes the focus when it is clicked or tabbed to. Then:
  //   ↑ ↓ Home End PgUp PgDn  move; outside selection mode the selection
  //                           moves along. Shift extends it, Ctrl/⌘ moves alone
  //   Space                   start selection mode / add or remove the row
  //   Enter                   open             Backspace, Alt+↑  up a folder
  //   Delete (⌘⌫)             delete           F2                rename
  //   Ctrl/⌘+A                select all       Esc               clear it
  //   Ctrl/⌘+F                the name filter
  //   letters                 the next name that starts with what was typed
  const typeAheadRef = useRef({ text: "", at: 0 });

  const openFilter = () => {
    setFilterOpen(true);
    // Already open: back into it, with what is typed selected.
    filterInputRef.current?.focus();
    filterInputRef.current?.select();
  };
  const closeFilter = () => {
    setFilterOpen(false);
    setNameFilter("");
  };

  const scrollToRow = (index: number) =>
    (listRef.current?.children[index] as HTMLElement | undefined)?.scrollIntoView({ block: "nearest" });

  const moveCursor = (index: number, mods: { shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }) => {
    if (sortedEntries.length === 0) return;
    const at = Math.max(0, Math.min(sortedEntries.length - 1, index));
    const to = sortedEntries[at].path;
    setCursor(to);
    setKeyNav(true);
    if (mods.shiftKey) {
      if (!lastSelectedPathRef.current) setAnchor(cursor ?? to);
      if (!selectRange(to, sortedEntries, inMode)) selectOnly(to);
    } else if (!(mods.ctrlKey || mods.metaKey) && !inMode) {
      selectOnly(to);
    }
    scrollToRow(at);
  };

  // The same letter again goes on to the next name that starts with it.
  const typeAhead = (key: string, from: number) => {
    const typed = typeAheadRef.current;
    const now = Date.now();
    typed.text = now - typed.at > TYPE_AHEAD_MS ? key : typed.text + key;
    typed.at = now;
    const text = typed.text.toLowerCase();
    const repeat = [...text].every((c) => c === text[0]);
    const prefix = repeat ? text[0] : text;
    const start = repeat ? from + 1 : Math.max(from, 0);
    for (let i = 0; i < sortedEntries.length; i++) {
      const at = (start + i) % sortedEntries.length;
      if (sortedEntries[at].name.toLowerCase().startsWith(prefix)) {
        moveCursor(at, { shiftKey: false, ctrlKey: false, metaKey: false });
        return;
      }
    }
  };

  const onListKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (disabled) return;
    // A row's options button keeps Enter and Space for itself.
    if (e.target !== e.currentTarget && (e.key === "Enter" || e.key === " ")) return;
    // A key closes the row menu; Esc does only that.
    if (contextMenu) {
      setContextMenu(null);
      if (e.key === "Escape") { e.preventDefault(); return; }
    }
    const at = sortedEntries.findIndex((x) => x.path === (cursor ?? lastSelectedPathRef.current));
    const current = at >= 0 ? sortedEntries[at] : undefined;
    const ctrl = e.ctrlKey || e.metaKey;
    const page = () => {
      const row = listRef.current?.firstElementChild as HTMLElement | null;
      return Math.max(1, Math.floor((dropTargetRef.current?.clientHeight ?? 0) / (row?.offsetHeight || 24)) - 2);
    };
    const typing = Date.now() - typeAheadRef.current.at <= TYPE_AHEAD_MS;
    // Copy path's keys (none by default; Settings → Keyboard shortcuts): the
    // selected rows' paths, one per line, as their menu copies them, or the
    // path of the row the keys are on.
    if (matchShortcut(e.nativeEvent, FILE_SHORTCUTS) === "copyPath") {
      e.preventDefault();
      e.stopPropagation();
      const rows = selectedEntries.length > 0 ? selectedEntries : current ? [current] : [];
      if (rows.length === 1) void copyText(rows[0].path, t("Copied path"));
      else if (rows.length > 1) void copyText(rows.map((x) => x.path).join("\n"), t("Copied {count} paths", { count: rows.length }));
      return;
    }
    switch (e.key) {
      case "ArrowDown": moveCursor(at < 0 ? 0 : at + 1, e); break;
      case "ArrowUp":
        if (e.altKey) goUp();
        else moveCursor(at < 0 ? 0 : at - 1, e);
        break;
      case "Home": moveCursor(0, e); break;
      case "End": moveCursor(sortedEntries.length - 1, e); break;
      case "PageDown": moveCursor(at < 0 ? 0 : at + page(), e); break;
      case "PageUp": moveCursor(at < 0 ? 0 : at - page(), e); break;
      case "Enter": if (current) openEntry(current); break;
      case "Backspace":
        if (e.metaKey) removeItems(selectedEntries);
        else goUp();
        break;
      case "Delete": removeItems(selectedEntries); break;
      case "F2": if (current) setModal({ type: "rename", dir: currentPath, entry: current, v1: current.name }); break;
      case "Escape":
        if (selected.size === 0) return;
        clearSelection();
        break;
      case " ":
        if (typing && !ctrl) { typeAhead(" ", at); break; }
        if (!current) break;
        setCursor(current.path);
        setKeyNav(true);
        if (ctrl || inMode) {
          toggleRow(current.path);
        } else {
          setSelected(new Set([...selected, current.path]));
          setAnchor(current.path);
          setSelectMode(true);
        }
        break;
      default:
        if (ctrl && !e.altKey && shortcutLetter(e) === "a") selectAllVisible();
        else if (ctrl && !e.altKey && shortcutLetter(e) === "f") openFilter();
        else if (e.key.length === 1 && !ctrl && !e.altKey) typeAhead(e.key, at);
        else return;
    }
    e.preventDefault();
    e.stopPropagation();
  };

  const toggleSort = (col: SortColumn) =>
    setSort((p) => ({ column: col, asc: p.column === col ? !p.asc : true }));

  const sortIcon = (col: SortColumn) => {
    if (sort.column !== col) return null;
    return sort.asc
      ? <ChevronUp size={11} className="inline ml-1 text-indigo-400" />
      : <ChevronDown size={11} className="inline ml-1 text-indigo-400" />;
  };

  // ---- HTML5 dragover for visual feedback during OS-level drop ----------------
  // Only the remote pane takes the drop (see the tauri://drag-drop listener);
  // over the local pane the cursor says so instead of a highlight.

  const onDragOver = (e: React.DragEvent) => {
    e.preventDefault();
    if (provider.id === "remote") setDragOver(true);
    else e.dataTransfer.dropEffect = "none";
  };
  const onDragLeave = (e: React.DragEvent) => { e.preventDefault(); setDragOver(false); };
  const onDrop = (e: React.DragEvent) => { e.preventDefault(); setDragOver(false); };

  const isRemote = provider.id === "remote";

  // The Recent list, and a row of it: open the folder, or (the bookmark at
  // its end) add or remove its bookmark. Mouse-down keeps the focus on the
  // list's button, whose blur closes the list.
  const recentShown = recentDirs.filter((p) => p !== currentPath);
  const currentBookmarked = bookmarks.includes(currentPath);
  const dirRow = (path: string, part: "recent" | "bookmark") => {
    const marked = bookmarks.includes(path);
    return (
      <div key={`${part}:${path}`} className="flex items-center rounded hover:bg-white/10">
        <button
          onMouseDown={(e) => { e.preventDefault(); setRecentOpen(false); fetch(path); }}
          className="flex-1 min-w-0 flex items-center gap-2 p-1.5 text-left hover:text-white"
          title={path}
        >
          <Folder size={11} className="text-indigo-300 shrink-0" />
          <span className="truncate">{path}</span>
        </button>
        {bookmarksKey && (
          <button
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => toggleBookmark(path)}
            title={marked ? t("Remove the bookmark") : t("Bookmark this folder")}
            aria-label={marked ? t("Remove the bookmark for {path}", { path }) : t("Bookmark {path}", { path })}
            aria-pressed={marked}
            className={`p-1.5 shrink-0 ${marked ? "text-amber-300 hover:text-amber-200" : "text-zinc-500 hover:text-zinc-200"}`}
          >
            <Bookmark size={11} fill={marked ? "currentColor" : "none"} />
          </button>
        )}
      </div>
    );
  };

  // The list's columns at this width (see columnsThatFit), shared by the
  // header and the rows; the ones that gave way show under each name.
  const [shownColumns, movedColumns] = useMemo(
    () => [metaColumns.slice(0, columnsFit), metaColumns.slice(columnsFit)],
    [metaColumns, columnsFit],
  );
  const gridTemplateColumns = [
    ...(inMode ? [`${CHECK_WIDTH}px`] : []),
    `minmax(0, ${nameWidth}px)`,
    ...shownColumns.map((c) => `${columnWidths[c]}px`),
    `${MENU_WIDTH}px`,
  ].join(" ");

  // The rows, kept between renders with sortedEntries above; of the ones made
  // again, FileRow draws only those that changed.
  const rowActions = useRef<RowActions>(null!);
  rowActions.current = {
    mouseDown: handleRowMouseDown,
    auxClick: onRowAuxClick,
    click: (e, entry) => onRowClick(e, entry, sortedEntries),
    open: openEntry,
    menu: openMenu,
  };
  const rows = useMemo(() => sortedEntries.map((entry) => (
    <FileRow
      key={entry.path}
      entry={entry}
      isSel={selected.has(entry.path)}
      isCursor={entry.path === cursor}
      outlined={keyNav && entry.path === cursor}
      inMode={inMode}
      columns={shownColumns}
      moved={movedColumns}
      owner={ownerName(entry)}
      mark={compareMarks?.get(entry.path)}
      actions={rowActions}
      language={language}
    />
    // eslint-disable-next-line react-hooks/exhaustive-deps
  )), [sortedEntries, selected, cursor, keyNav, inMode, shownColumns, movedColumns, compareMarks, owners, language]);

  // The edge between a column's heading and the next one, to drag. Not on a
  // phone: too thin for a finger, and most columns give way there.
  const columnEdge = (column: FileColumn) => !IS_MOBILE && (
    <span
      data-fs-column-edge={column}
      title={t("Drag to resize · double-click resets")}
      onPointerDown={(e) => startColumnDrag(e, column)}
      onDoubleClick={() => writeWidth(provider.id, column, null)}
      className="group/edge absolute inset-y-0 -right-[7px] w-2 z-10 flex justify-center cursor-col-resize touch-none"
    >
      <span className={`my-1 w-px transition-colors ${dragged?.column === column ? "bg-primary" : "bg-white/10 group-hover/edge:bg-primary/70"}`} />
    </span>
  );

  return (
    <div
      ref={paneRef}
      data-fs-pane={provider.id}
      data-fs-current-path={currentPath}
      data-elev={fit.elev}
      className="group/pane flex-1 flex flex-col h-full bg-shade-09090b p-1.5 gap-1.5 overflow-hidden relative select-none"
    >
      {disabled && (
        <div className="absolute inset-0 z-30 bg-black/55 backdrop-blur-[1px] flex items-center justify-center text-zinc-300 text-xs font-mono">
          <span className="px-3 py-1.5 bg-red-500/15 border border-red-500/30 rounded text-red-300">
            {t("Session disconnected")}
          </span>
        </div>
      )}

      {(notification || jobs.length > 0) && (
        // Bottom-right of the pane, not top-right — top-right used to sit
        // on top of the path-bar header and obscure the first row of
        // entries on a short pane. Bottom keeps the file list visible.
        // Running archive jobs stack above the message, each with its own
        // Cancel, so a later message can't hide that one is still going.
        <div className="absolute bottom-3 right-3 z-50 max-w-[calc(100%-1.5rem)] flex flex-col items-end gap-1.5 pointer-events-none"
          style={noticeLift > 0 ? { bottom: noticeLift + 6 } : undefined}>
          {jobs.map((job) => (
            <div key={job.id} className="pointer-events-auto max-w-full flex items-center gap-2 pl-3 pr-1 py-1 rounded-lg border text-[11px] font-mono shadow-2xl backdrop-blur-md bg-indigo-950/90 border-indigo-500/30 text-indigo-300">
              <RefreshCw size={11} className="shrink-0 animate-spin" />
              <span className="min-w-0 truncate" title={job.label}>{job.cancelling ? t("Cancelling… {label}", { label: job.label }) : `${job.label}…`}</span>
              <button onClick={() => cancelJob(job.id)} disabled={job.cancelling}
                title={t("Cancel")} aria-label={t("Cancel: {label}", { label: job.label })}
                className="shrink-0 p-1 rounded hover:bg-white/10 hover:text-white disabled:opacity-40 disabled:hover:bg-transparent">
                <X size={11} />
              </button>
            </div>
          ))}
          {/* The message only informs: clicks go through it to the rows. */}
          {notification && (
            <div className={`max-w-full px-3 py-1.5 rounded-lg border text-[11px] font-mono [overflow-wrap:anywhere] whitespace-pre-line shadow-2xl backdrop-blur-md animate-in fade-in slide-in-from-bottom-4 duration-300 ${
              notification.type === "success" ? "bg-emerald-950/90 border-emerald-500/30 text-emerald-400" :
              notification.type === "error"   ? "bg-rose-950/90 border-rose-500/30 text-rose-400" :
                                                "bg-indigo-950/90 border-indigo-500/30 text-indigo-400"
            }`}>{notification.msg}</div>
          )}
        </div>
      )}

      {/* Header: the pane's name and buttons on top, the path on a row of
          its own so a long path stays readable even in a narrow pane. */}
      <div className={`w-full flex flex-col gap-1.5 p-1.5 border rounded-lg shrink-0 shadow-lg ${
        rootMode ? "bg-rose-950/30 border-rose-500/40" : "bg-shade-121214 border-white/5"
      }`}>
        {/* Three groups: who (the name, plus the pane's own control: Browse
            here, root/sudo on the remote side), where to go, what to make.
            One row when the pane has the width; otherwise the name group
            takes a row to itself. Both panes switch at the same widths
            (HEADER_FITS), so side by side their lists start level. */}
        <div ref={headerRowRef} className={`relative flex flex-wrap items-center gap-y-1.5 ${fit.tight ? "gap-x-1" : "gap-x-2"}`}>
          <div className={`flex items-center gap-1.5 min-w-0 min-h-[22px] ${fit.rows === 2 ? "basis-full justify-between" : ""}`}>
            <span className="text-[11px] font-semibold text-zinc-300 pl-1 shrink-0">
              {t(provider.label)}
            </span>
            {viaShell && (
              <span
                title={t("This server has no SFTP, so files go over shell commands. Everything works the same, just slower. On OpenWrt, `opkg install openssh-sftp-server` adds SFTP.")}
                className="text-[9px] font-bold uppercase tracking-wider text-amber-300 bg-amber-500/10 border border-amber-500/30 rounded px-1 shrink-0 cursor-help"
              >
                {t("Shell")}
              </span>
            )}
            {/* iOS has no folder picker: the pane stays in the app's own folders. */}
            {provider.id === "local" && !IS_IOS && (
              <button
                onClick={async () => {
                  if (IS_ANDROID) {
                    // First open pulls the quick-dir list; subsequent opens
                    // reuse the cached list so scoped-storage probes don't
                    // rerun on every click.
                    if (!androidQuickDirs) {
                      try {
                        const dirs = await invoke<{ label: string; path: string }[]>("android_quick_dirs");
                        setAndroidQuickDirs(dirs);
                      } catch (err: any) {
                        notify(t("Browse failed: {error}", { error: String(err) }), "error");
                        return;
                      }
                    }
                    setAndroidPickerOpen((v) => !v);
                    return;
                  }
                  try {
                    const picked = await invoke<string | null>("select_local_folder");
                    if (picked) await fetch(picked);
                  } catch (err: any) {
                    notify(t("Browse failed: {error}", { error: String(err) }), "error");
                  }
                }}
                title={t("Browse for folder")}
                aria-label={t("Browse for folder")}
                className={`${headerBtn} text-emerald-300`}
              >
                <FolderSearch size={11} />
              </button>
            )}
            {headerExtra}
          </div>
          <div className={`flex items-center shrink-0 ${fit.tight ? "gap-0.5" : "gap-1"}`}>
            <button onClick={goUp} title={t("Up")} aria-label={t("Up")} className={`${headerBtn} text-zinc-200`}>
              <ArrowUp size={11} />
            </button>
            <button
              onClick={() => setRecentOpen((p) => !p)}
              onBlur={() => setTimeout(() => setRecentOpen(false), 200)}
              disabled={recentShown.length === 0 && bookmarks.length === 0}
              title={t("Recent and bookmarked folders")}
              aria-label={t("Recent directories")}
              className={`${headerBtn} text-zinc-200 disabled:opacity-30 disabled:cursor-not-allowed`}
            >
              <ChevronDown size={11} />
            </button>
            <button onClick={() => void refresh()} title={t("Refresh")} aria-label={t("Refresh")}
              className={`${headerBtn} text-zinc-200`}>
              <RefreshCw size={11} className={loading ? "animate-spin" : ""} />
            </button>
          </div>
          <button onClick={() => setModal({ type: "mkdir", dir: currentPath, v1: "" })} title={t("New folder")} aria-label={t("New folder")}
            className={`${headerBtn} text-indigo-300 ml-auto`}>
            <FolderPlus size={11} />
          </button>
          {/* Both lists open under the buttons across the header's width, so
              neither is cut off by a narrow pane. */}
          {recentOpen && (recentShown.length > 0 || bookmarks.length > 0) && (
            <div className="absolute top-full mt-1 inset-x-0 z-50 max-h-[320px] overflow-y-auto bg-shade-0c0c0e/95 border border-white/10 rounded-lg shadow-2xl p-1 backdrop-blur-md font-mono text-[11px] text-zinc-200 no-scrollbar">
              {recentShown.length > 0 && (
                <>
                  <div className="px-2 py-1 text-[11px] text-zinc-500 font-semibold">{t("Recent")}</div>
                  {recentShown.map((p) => dirRow(p, "recent"))}
                </>
              )}
              {recentShown.length > 0 && bookmarks.length > 0 && <div className="my-1 h-px bg-white/10" />}
              {bookmarks.length > 0 && (
                <>
                  <div className="px-2 py-1 text-[11px] text-zinc-500 font-semibold">{t("Bookmarks")}</div>
                  {bookmarks.map((p) => dirRow(p, "bookmark"))}
                </>
              )}
            </div>
          )}
          {IS_ANDROID && androidPickerOpen && androidQuickDirs && (
            <div className="absolute top-full mt-1 inset-x-0 z-50 bg-shade-0c0c0e/95 border border-white/10 rounded-lg shadow-2xl p-1 backdrop-blur-md font-mono text-[11px]">
              {androidQuickDirs.length === 0 ? (
                <div className="p-2 text-zinc-400 text-[10.5px]">
                  {t("No writable locations found. On Android 11+ shared storage requires SAF — the app can only read/write its own scoped storage directly.")}
                </div>
              ) : androidQuickDirs.map((d) => (
                <button
                  key={d.path}
                  onClick={() => { setAndroidPickerOpen(false); fetch(d.path); }}
                  className="w-full flex items-center gap-2 p-1.5 rounded text-left text-zinc-200 hover:bg-white/10 hover:text-white"
                >
                  <Folder size={11} className="text-indigo-300 shrink-0" />
                  <div className="flex-1 min-w-0">
                    <div className="truncate">{d.label}</div>
                    <div className="truncate text-[9.5px] text-zinc-500">{d.path}</div>
                  </div>
                </button>
              ))}
            </div>
          )}
        </div>
        {headerNote}
        <div className="relative flex items-center gap-1">
          <div className="relative flex-1 min-w-0 h-6">
          <input
            ref={pathInputRef}
            type="text"
            value={tempInput}
            onChange={(e) => { setTempInput(e.target.value); setActiveSuggestion(-1); }}
            onFocus={(e) => {
              if (pathBlurTimerRef.current != null) {
                window.clearTimeout(pathBlurTimerRef.current);
                pathBlurTimerRef.current = null;
              }
              if (!inputFocused) {
                // From the folder buttons: the path open now, caret at its end.
                setTempInput(currentPath);
                const el = e.currentTarget;
                requestAnimationFrame(() => el.setSelectionRange(el.value.length, el.value.length));
              }
              setInputFocused(true);
            }}
            onBlur={() => {
              pathBlurTimerRef.current = window.setTimeout(() => {
                pathBlurTimerRef.current = null;
                setInputFocused(false);
              }, 250);
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "Enter") {
                e.preventDefault();
                if (activeSuggestion >= 0 && activeSuggestion < suggestions.length) {
                  pickSuggestion(suggestions[activeSuggestion]);
                } else {
                  // The path as typed: a name can end in a space. Only when
                  // there's no such folder are a paste's stray spaces at
                  // either end dropped. A line break never belongs to it.
                  const typed = tempInput.replace(/[\r\n]+/g, "");
                  const trimmed = typed.trim();
                  if (trimmed) {
                    // Drop the autocomplete dropdown so the user clearly
                    // sees navigation kick off, and blur the input so
                    // browser default form-like behaviour doesn't kick in.
                    setInputFocused(false);
                    (e.currentTarget as HTMLInputElement).blur();
                    fetch(typed, undefined, trimmed);
                  }
                }
              } else if (e.key === "ArrowDown" && suggestions.length > 0) {
                e.preventDefault(); setActiveSuggestion((p) => (p + 1) % suggestions.length);
              } else if (e.key === "ArrowUp" && suggestions.length > 0) {
                e.preventDefault(); setActiveSuggestion((p) => (p - 1 + suggestions.length) % suggestions.length);
              } else if (e.key === "Escape") {
                setInputFocused(false);
                e.currentTarget.blur();
              }
            }}
            placeholder={t("Path…")}
            className={`w-full h-full px-2 bg-white/[0.04] border border-white/10 rounded text-[11px] font-mono focus:outline-none focus:border-indigo-400/50 focus:bg-white/10 ${inputFocused ? "text-zinc-100" : "text-transparent placeholder:text-transparent"}`}
          />
          {!inputFocused && (
            // Each folder opens with a click; the rest of the box edits the
            // path as text.
            <div
              ref={crumbsRef}
              onClick={(e) => { if (!(e.target as HTMLElement).closest("button")) pathInputRef.current?.focus(); }}
              // A vertical wheel doesn't scroll sideways on its own, and the
              // start of a long path would be out of reach.
              onWheel={(e) => { if (!e.deltaX) e.currentTarget.scrollLeft += e.deltaY; }}
              className="absolute inset-0 flex items-center px-2 text-[11px] font-mono overflow-x-auto no-scrollbar cursor-text"
            >
              {crumbs.length === 0 && (
                <span className="shrink-0 whitespace-nowrap text-zinc-500">{currentPath || t("Path…")}</span>
              )}
              {crumbs.map((c, i) => (
                <React.Fragment key={c.path}>
                  {i > 0 && crumbs[i - 1].label !== "/" && (
                    <span className="shrink-0 px-px text-zinc-600">{provider.pathSep}</span>
                  )}
                  {i < crumbs.length - 1 ? (
                    <button
                      type="button"
                      onClick={() => fetch(c.path)}
                      title={c.path}
                      className="shrink-0 whitespace-nowrap px-0.5 rounded text-zinc-300 hover:text-indigo-200 hover:bg-white/10 focus:outline-none focus-visible:ring-1 focus-visible:ring-indigo-400/60"
                    >
                      {c.label}
                    </button>
                  ) : (
                    <span className="shrink-0 whitespace-nowrap px-0.5 text-zinc-100">{c.label}</span>
                  )}
                </React.Fragment>
              ))}
            </div>
          )}
          </div>
          {bookmarksKey && (
            <button
              onClick={() => toggleBookmark(currentPath)}
              disabled={!currentPath}
              title={currentBookmarked ? t("Remove this folder's bookmark") : t("Bookmark this folder")}
              aria-label={t("Bookmark this folder")}
              aria-pressed={currentBookmarked}
              className={`${HEADER_BUTTON_BASE} h-6 w-6 disabled:opacity-30 ${currentBookmarked ? "text-amber-300" : "text-zinc-200"}`}
            >
              <Bookmark size={11} fill={currentBookmarked ? "currentColor" : "none"} />
            </button>
          )}
          <button
            onClick={() => (filterOpen ? closeFilter() : openFilter())}
            title={filterOpen ? t("Close the name filter") : t("Filter by name (Ctrl+F)")}
            aria-label={t("Filter by name")}
            aria-pressed={filterOpen}
            className={`${HEADER_BUTTON_BASE} h-6 w-6 ${filterOpen ? "text-indigo-200 bg-indigo-500/20 border-indigo-400/40" : "text-zinc-200"}`}
          >
            <Search size={11} />
          </button>
          {inputFocused && suggestions.length > 0 && (
            <div className="absolute top-[28px] left-0 right-0 max-h-[220px] overflow-y-auto z-50 bg-shade-0c0c0e/95 border border-white/10 rounded-lg shadow-2xl p-1 backdrop-blur-md font-mono text-[11px] text-zinc-200 no-scrollbar">
              {suggestions.map((s, idx) => (
                <button key={s.path} onClick={() => pickSuggestion(s)}
                  className={`w-full flex items-center justify-between p-1.5 rounded text-left transition-colors ${
                    idx === activeSuggestion ? "bg-indigo-500/30 text-white font-bold" : "hover:bg-white/5 hover:text-white"
                  }`}>
                  <div className="flex items-center gap-2 truncate">
                    {s.isDir ? <Folder size={11} className="text-indigo-300 shrink-0" /> : <File size={11} className="text-zinc-500 shrink-0" />}
                    <span className="truncate">{s.name}</span>
                  </div>
                  {s.isDir && <span className="text-[9px] bg-indigo-500/20 text-indigo-300 px-1 rounded">{t("dir")}</span>}
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      {/* Filter row, opened from the magnifier beside the path. Lets the
          user trim the rendered list by name without touching sort or the
          path bar. Sticky across cd so they can hunt the same name across
          sibling dirs; the X clears it, and Esc closes the row. Enter or ↓
          goes on to the rows that are left. */}
      {filterOpen && (
        <div className="shrink-0 flex items-center gap-1 px-2 py-1 bg-shade-0e0e10 border border-white/5 rounded text-[10.5px] font-mono">
          <Search size={11} className="text-zinc-500 shrink-0" />
          <input
            ref={filterInputRef}
            type="text"
            autoFocus
            value={nameFilter}
            onChange={(e) => setNameFilter(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                closeFilter();
                dropTargetRef.current?.focus({ preventScroll: true });
              } else if ((e.key === "Enter" || e.key === "ArrowDown") && sortedEntries.length > 0) {
                e.preventDefault();
                dropTargetRef.current?.focus({ preventScroll: true });
                moveCursor(0, { shiftKey: false, ctrlKey: false, metaKey: false });
              }
            }}
            placeholder={t("Filter by name…")}
            title={t("Filter by name. Wildcards match the whole name: * any characters, ? one character (e.g. *.sh)")}
            className="flex-1 min-w-0 h-5 bg-transparent text-zinc-100 placeholder:text-zinc-600 focus:outline-none"
          />
          {nameFilter && (
            <>
              <span className="text-[9.5px] text-zinc-500 shrink-0">
                {sortedEntries.length}/{entries.length}
              </span>
              <button
                onClick={() => { setNameFilter(""); filterInputRef.current?.focus(); }}
                title={t("Clear filter")}
                className="shrink-0 p-0.5 rounded text-zinc-400 hover:text-white hover:bg-white/10"
              >
                <X size={10} />
              </button>
            </>
          )}
        </div>
      )}

      {/* Bulk action bar — shows for any non-empty selection so the user can
          send / move / delete with one click without right-clicking. It is a
          FLOATING overlay (absolute, pinned bottom-center) rather than a flex
          sibling, so its appearance never pushes the file list down — the rows
          stay exactly where they are when a selection starts (the list gets
          room at its end instead, so its last rows can scroll clear of it).
          Centred by its margins, so it may grow to the pane's width before it
          wraps (a left: 50% would leave it half of that). */}
      {selectedEntries.length > 0 && (
        <div ref={selBarRef} className="absolute bottom-3 inset-x-2 mx-auto w-fit z-20 flex flex-wrap items-center justify-center gap-1.5 px-2.5 py-1.5 bg-indigo-950/95 border border-indigo-500/40 rounded-lg shadow-2xl shadow-black/50 backdrop-blur-md text-[10.5px] text-indigo-100 font-mono">
          <span className="font-semibold text-[11px] text-indigo-300 shrink-0">
            {t("{count} selected", { count: selectedEntries.length })}
          </span>
          {!inMode && (
            <button
              onClick={() => setSelectMode(true)}
              title={t("Add rows with a click (Ctrl+click, Shift+click and Space do it too)")}
              className="px-2 py-0.5 rounded bg-white/5 text-indigo-200 hover:bg-white/10 flex items-center gap-1"
            >
              <CheckSquare size={10} /> {t("Select more")}
            </button>
          )}
          <div className="flex-1" />
          {isRemote && (
            <button
              // The second click of a double click: not a second batch.
              onClick={(ev) => { if (ev.detail < 2) downloadItems(selectedEntries); }}
              title={getOppositeDir?.()
                ? t("Download to {dir}", { dir: getOppositeDir!()! })
                : t("Pick a destination folder…")}
              className="px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-300 hover:bg-emerald-500/25 flex items-center gap-1"
            >
              <Download size={10} /> {t("Download")}
            </button>
          )}
          {!isRemote && !standalone && (
            <button
              onClick={(ev) => { if (ev.detail < 2) uploadItems(selectedEntries); }}
              title={getOppositeDir?.()
                ? t("Upload to {dir}", { dir: getOppositeDir!()! })
                : t("Open a remote directory first…")}
              disabled={!getOppositeDir?.()}
              className="px-2 py-0.5 rounded bg-sky-500/15 text-sky-300 hover:bg-sky-500/25 flex items-center gap-1 disabled:opacity-40 disabled:cursor-not-allowed"
            >
              <Upload size={10} /> {t("Upload")}
            </button>
          )}
          <button
            onClick={() => setModal({ type: "move-bulk", dir: currentPath, items: selectedEntries, v1: currentPath })}
            className="px-2 py-0.5 rounded bg-white/5 text-zinc-200 hover:bg-white/10 flex items-center gap-1"
          >
            <Move size={10} /> {t("Move…")}
          </button>
          <button
            onClick={() => removeItems(selectedEntries)}
            className="px-2 py-0.5 rounded bg-rose-500/15 text-rose-300 hover:bg-rose-500/25 flex items-center gap-1"
          >
            <Trash2 size={10} /> {t("Delete")}
          </button>
          <button
            onClick={clearSelection}
            title={t("Clear the selection (Esc)")}
            className="px-2 py-0.5 rounded bg-white/5 text-zinc-400 hover:bg-white/10 flex items-center gap-1"
          >
            <X size={10} /> {t("Clear")}
          </button>
        </div>
      )}

      {/* List. It takes the keyboard focus when clicked or tabbed to (see
          onListKeyDown), so keys go to the pane they are meant for. */}
      <div
        ref={dropTargetRef}
        tabIndex={0}
        aria-label={t("{pane} files", { pane: t(provider.label) })}
        onKeyDown={onListKeyDown}
        onBlur={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setKeyNav(false); }}
        onDragOver={onDragOver}
        onDragLeave={onDragLeave}
        onDrop={onDrop}
        style={{ "--fs-columns": gridTemplateColumns, ...(dragged ? { "--fs-skip": "auto", "--fs-row": `${dragged.row}px` } : {}) } as React.CSSProperties}
        className={`flex-1 border rounded-lg bg-shade-121214 flex flex-col overflow-y-auto overflow-x-hidden transition-all duration-200 border-indigo-500/30 shadow-2xl shadow-indigo-950/10 outline-none focus-visible:border-indigo-400/70 ${dragOver ? "border-indigo-400 bg-indigo-950/10" : ""}`}
      >
        {/* The rows' columns, lined up with them: its padding matches the
            list's and a row's own. In selection mode the box in front selects
            all, or clears the selection once everything is selected. */}
        <div
          style={GRID_COLUMNS}
          className="grid gap-1.5 pl-4 pr-3.5 bg-shade-161619 border-b border-white/5 font-mono text-[10.5px] text-zinc-300 font-bold shrink-0 sticky top-0 z-10 shadow-md"
        >
          {inMode && (
            <button
              type="button"
              tabIndex={-1}
              role="checkbox"
              aria-checked={allSelected ? "true" : "mixed"}
              onClick={() => (allSelected ? clearSelection() : selectAllVisible())}
              title={allSelected ? t("Clear the selection (Esc)") : t("Select all (Ctrl+A)")}
              aria-label={allSelected ? t("Clear the selection") : t("Select all")}
              className="flex items-center justify-center py-1.5 text-indigo-300 hover:text-indigo-100"
            >
              {allSelected ? <CheckSquare size={12} /> : <MinusSquare size={12} />}
            </button>
          )}
          <div className="relative min-w-0">
            <div className="cursor-pointer hover:text-white py-1.5 truncate" onClick={() => toggleSort("name")}>
              {t("Name")} {sortIcon("name")}
            </div>
            {columnEdge("name")}
          </div>
          {shownColumns.map((c) => (
            <div key={c} className="relative min-w-0">
              <div
                className={`cursor-pointer hover:text-white py-1.5 truncate ${c === "size" ? "text-right" : "pl-1.5"}`}
                onClick={() => toggleSort(c)}
              >
                {t(COLUMN_LABEL[c])} {sortIcon(c)}
              </div>
              {columnEdge(c)}
            </div>
          ))}
        </div>

        {/* The rows. A click on the empty space around them clears the
            selection. While the selection bar is up, there is room for it at
            the end, so the last rows can scroll clear of it. */}
        <div
          ref={listRef}
          className={`flex-1 p-1 font-mono text-[11px] ${barUp ? "pb-16 [&>*]:scroll-mb-16" : ""}`}
          onClick={(e) => { if (e.target === e.currentTarget) clearSelection(); }}
        >
          {loading && sortedEntries.length === 0 ? (
            <div className="text-center py-14 text-zinc-400">{t("Loading…")}</div>
          ) : sortedEntries.length === 0 ? (
            <div className="text-center py-14 px-3 text-zinc-500 break-words">
              {loadError
                ? t("Failed to load: {error}", { error: loadError })
                : filteredOut && nameFilter.trim()
                  ? t("No names match “{filter}”", { filter: nameFilter.trim() })
                  : filteredOut ? t("Every file here looks the same on the other side") : t("Empty")}
            </div>
          ) : (
            rows
          )}
        </div>
      </div>

      {/* Context menu (portal) — bulk-aware. When the right-click anchor is
          part of a multi-selection, actions like Download / Move / Delete
          apply to the whole set; per-item actions (Rename, Properties,
          Edit) only show when exactly one row is selected. */}
      {contextMenu && createPortal((() => {
        const acting = selectedEntries.length > 0 ? selectedEntries : [contextMenu.entry];
        const multi = acting.length > 1;
        const uploadDir = isRemote ? undefined : getOppositeDir?.();
        return (
        <div ref={menuRef}
          style={{ top: contextMenu.y, left: contextMenu.x }}
          className="fixed z-[9999] min-w-[180px] bg-shade-0c0c0e border border-white/10 rounded-lg shadow-2xl p-1 backdrop-blur-md font-mono text-[11.5px] text-zinc-200">

          {/* Primary actions: open a folder or a local file, send what is
              selected to the other pane, live-edit a remote file. */}
          {!multi && contextMenu.entry.isDir && (
            <button onClick={() => { setContextMenu(null); fetch(contextMenu.entry.path); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <Folder size={11} className="text-indigo-400" /><span>{t("Open")}</span>
            </button>
          )}
          {!multi && !contextMenu.entry.isDir && !isRemote && !IS_MOBILE && (
            <button onClick={() => { setContextMenu(null); openLocalEntry(contextMenu.entry); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <ExternalLink size={11} className="text-indigo-400" /><span>{t("Open")}</span>
            </button>
          )}
          {isRemote ? (
            <button onClick={() => { setContextMenu(null); downloadItems(acting); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <Download size={11} className="text-emerald-400" />
              <span>{multi ? t("Download ({count})", { count: acting.length }) : t("Download…")}</span>
            </button>
          ) : standalone ? null : (
            <button onClick={() => { setContextMenu(null); uploadItems(acting); }}
              disabled={!uploadDir}
              title={uploadDir ? t("Upload to {dir}", { dir: uploadDir }) : t("Open a remote directory first…")}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white disabled:opacity-40 disabled:hover:bg-transparent disabled:cursor-not-allowed">
              <Upload size={11} className="text-sky-400" />
              <span>{multi ? t("Upload ({count})", { count: acting.length }) : t("Upload")}</span>
            </button>
          )}
          {/* Live-edit needs a local temp file + a native OS editor + a
              filesystem watcher. Android has none of those in a form we
              can bridge, so the backend command returns an error there
              — hide the menu item entirely rather than surface it. */}
          {isRemote && !multi && !contextMenu.entry.isDir && !IS_MOBILE && (
            <button onClick={() => { setContextMenu(null); liveEditEntry(contextMenu.entry); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <ExternalLink size={11} className="text-indigo-400" /><span>{t("Edit (auto-upload)")}</span>
            </button>
          )}

          {!isRemote && !multi && !IS_MOBILE && (
            <button onClick={() => { setContextMenu(null); revealLocalEntry(contextMenu.entry); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <FolderSearch size={11} className="text-emerald-300" /><span>{t("Reveal in Explorer")}</span>
            </button>
          )}

          {/* Into selection mode, where a click adds or removes a row: the
              way to pick several rows without a keyboard. */}
          {!inMode ? (
            <button onClick={() => { setContextMenu(null); setSelectMode(true); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <CheckSquare size={11} className="text-indigo-300" /><span>{t("Select")}</span>
            </button>
          ) : !allSelected && (
            <button onClick={() => { setContextMenu(null); selectAllVisible(); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <CheckSquare size={11} className="text-indigo-300" /><span>{t("Select all")}</span>
            </button>
          )}

          <div className="h-px bg-white/5 my-1" />

          <button onClick={() => { setContextMenu(null); setModal({ type: "mkdir", dir: currentPath, v1: "" }); }}
            className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
            <Plus size={11} className="text-indigo-300" /><span>{t("New folder")}</span>
          </button>
          {!multi && (
            <button onClick={() => { setContextMenu(null); setModal({ type: "rename", dir: currentPath, entry: contextMenu.entry, v1: contextMenu.entry.name }); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <Edit3 size={11} /><span>{t("Rename")}</span>
            </button>
          )}
          <button onClick={() => {
              setContextMenu(null);
              // Both single and bulk move ask for a destination *directory*
              // (we auto-append the original name). Defaulting v1 to the
              // current path means the user only edits the directory part —
              // no chance to fat-finger the filename and rename by accident.
              if (multi) setModal({ type: "move-bulk", dir: currentPath, items: acting, v1: currentPath });
              else setModal({ type: "move", dir: currentPath, entry: contextMenu.entry, v1: currentPath });
            }}
            className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
            <Move size={11} /><span>{multi ? t("Move ({count}) to…", { count: acting.length }) : t("Move to…")}</span>
          </button>
          {/* A row's name or full path; for several rows, their paths, one
              per line. */}
          {!multi ? (
            <>
              <button onClick={() => { setContextMenu(null); copyText(contextMenu.entry.name, t("Copied name")); }}
                className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
                <Copy size={11} /><span>{t("Copy name")}</span>
              </button>
              <button onClick={() => { setContextMenu(null); copyText(contextMenu.entry.path, t("Copied path")); }}
                className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
                <Copy size={11} /><span>{t("Copy path")}</span>
              </button>
            </>
          ) : (
            <button onClick={() => { setContextMenu(null); copyText(acting.map((e) => e.path).join("\n"), t("Copied {count} paths", { count: acting.length })); }}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <Copy size={11} /><span>{t("Copy {count} paths", { count: acting.length })}</span>
            </button>
          )}
          {!multi && provider.chmod && (
            <button onClick={() => openProperties(contextMenu.entry)}
              className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white">
              <Shield size={11} /><span>{t("Properties")}</span>
            </button>
          )}

          {/* Archive what is selected, or extract the archive right-clicked:
              into this folder, or into a folder named after it. */}
          <div className="h-px bg-white/5 my-1" />
          <button onClick={() => { setContextMenu(null); openArchiveDialog(acting); }}
            disabled={!!archiveOff} title={archiveOff}
            className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white disabled:opacity-40 disabled:hover:bg-transparent disabled:cursor-not-allowed">
            <Archive size={11} className="text-amber-300" />
            <span>{multi ? t("Add {count} to archive…", { count: acting.length }) : t("Add to archive…")}</span>
          </button>
          {!multi && !contextMenu.entry.isDir && archiveKind(contextMenu.entry.name) && (
            <>
              <button onClick={() => { setContextMenu(null); extractEntry(contextMenu.entry, false); }}
                disabled={!!archiveOff} title={archiveOff}
                className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white disabled:opacity-40 disabled:hover:bg-transparent disabled:cursor-not-allowed">
                <PackageOpen size={11} className="text-amber-300" /><span>{t("Extract here")}</span>
              </button>
              {extractFolderName(contextMenu.entry.name) && (
                <button onClick={() => { setContextMenu(null); extractEntry(contextMenu.entry, true); }}
                  disabled={!!archiveOff} title={archiveOff}
                  className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-white/10 text-left hover:text-white disabled:opacity-40 disabled:hover:bg-transparent disabled:cursor-not-allowed">
                  <PackageOpen size={11} className="text-amber-300 shrink-0" />
                  <span className="truncate max-w-[220px]">{t("Extract to “{folder}”", { folder: `${extractFolderName(contextMenu.entry.name)}${provider.pathSep}` })}</span>
                </button>
              )}
            </>
          )}

          <div className="h-px bg-white/5 my-1" />
          <button onClick={() => { setContextMenu(null); removeItems(acting); }}
            className="w-full flex items-center gap-2 p-1.5 rounded hover:bg-rose-950/20 text-left text-rose-400">
            <Trash2 size={11} /><span>{multi ? t("Delete ({count})", { count: acting.length }) : t("Delete")}</span>
          </button>
        </div>
        );
      })(),
        document.body
      )}

      {/* Modal */}
      {modal && (
        <div className="fixed inset-0 z-[9998] bg-black/60 backdrop-blur-sm flex items-center justify-center p-4" {...modalBackdrop}>
          <div onClick={(e) => e.stopPropagation()}
            onKeyDown={(e) => { if (e.key === "Escape") { e.preventDefault(); setModal(null); } }}
            className="w-full max-w-[320px] bg-shade-121214 border border-white/5 rounded-xl shadow-2xl p-4 font-mono text-[11px]">
            <div className="flex items-center justify-between mb-3">
              <span className="font-semibold text-zinc-300">
                {modal.type === "rename" ? t("Rename") :
                 modal.type === "mkdir" ? t("New directory") :
                 modal.type === "move" ? t("Move to…") :
                 modal.type === "archive" ? ((modal.items?.length ?? 0) > 1 ? t("Archive {count} items", { count: modal.items!.length }) : t("Add to archive")) :
                 modal.type === "move-bulk" ? t("Move {count} items to…", { count: modal.items?.length ?? 0 }) : t("Properties")}
              </span>
              <button aria-label={t("Close")} onClick={() => setModal(null)} className="text-zinc-500 hover:text-white"><X size={12} /></button>
            </div>
            <div className="space-y-3">
              {modal.type === "properties" ? (
                <>
                  <div>{tx("Name: {name}", { name: <span className="text-zinc-100 font-bold">{modal.entry?.name}</span> })}</div>
                  <div>{tx("Path: {path}", { path: <span className="text-zinc-400 text-[10px] block truncate">{modal.entry?.path}</span> })}</div>
                  {modal.entry?.isSymlink && (
                    <div className="text-[10px] text-amber-300/80">
                      {t("This is a link: these are the settings of the file it points to, and changes apply to that file.")}
                    </div>
                  )}

                  {/* RWX matrix — owner/group/other × read/write/execute. The
                      checkbox grid is the source of truth; the octal input
                      below mirrors it and accepts manual edits both ways.
                      setuid/setgid/sticky (the 4th octal digit) aren't on the
                      grid but ride along untouched. */}
                  {(() => {
                    const parsed = parseInt(modal.v1 || "0", 8);
                    const full = isNaN(parsed) ? 0 : parsed & 0o7777;
                    const mode = full & 0o777;
                    const roles: { key: "owner" | "group" | "other"; label: string; shift: number }[] = [
                      { key: "owner", label: t("Owner"), shift: 6 },
                      { key: "group", label: t("Group"), shift: 3 },
                      { key: "other", label: t("Other"), shift: 0 },
                    ];
                    const bits: { key: "r" | "w" | "x"; label: string; bit: number }[] = [
                      { key: "r", label: "R", bit: 4 },
                      { key: "w", label: "W", bit: 2 },
                      { key: "x", label: "X", bit: 1 },
                    ];
                    const toggle = (shift: number, bit: number) => {
                      const next = full ^ (bit << shift);
                      setModal({ ...modal, v1: next.toString(8).padStart(3, "0") });
                    };
                    return (
                      <div className="pt-1">
                        <label className="text-[11px] text-zinc-400 block mb-1.5">{t("Permissions")}</label>
                        <div className="grid grid-cols-[60px_repeat(3,1fr)] gap-1 text-center text-[10px] text-zinc-400 font-mono">
                          <div />
                          {bits.map((b) => <div key={b.key} className="font-bold">{b.label}</div>)}
                          {roles.map((role) => (
                            <React.Fragment key={role.key}>
                              <div className="text-left text-zinc-300 self-center">{role.label}</div>
                              {bits.map((b) => {
                                const on = ((mode >> role.shift) & b.bit) !== 0;
                                return (
                                  <button
                                    key={b.key}
                                    type="button"
                                    onClick={() => toggle(role.shift, b.bit)}
                                    className={`h-6 rounded border transition-colors ${
                                      on
                                        ? "bg-indigo-500/20 border-indigo-400/40 text-indigo-200"
                                        : "bg-white/[0.04] border-white/10 text-zinc-500 hover:bg-white/[0.08]"
                                    }`}
                                  >
                                    {on ? "✓" : ""}
                                  </button>
                                );
                              })}
                            </React.Fragment>
                          ))}
                        </div>
                      </div>
                    );
                  })()}

                  <div className="flex gap-2 pt-1">
                    <div className="flex-1">
                      <label className="text-[10px] text-zinc-400 block mb-1">{t("Octal")}</label>
                      <input type="text" value={modal.v1 || ""}
                        onChange={(e) => {
                          // Only accept up to 4 digits (setuid/setgid/sticky
                          // first), each 0–7 — anything else is ignored so
                          // the checkbox grid never sees garbage.
                          const v = e.target.value.replace(/[^0-7]/g, "").slice(0, 4);
                          setModal({ ...modal, v1: v });
                        }}
                        className="w-full h-7 px-2 bg-white/5 border border-white/5 rounded text-zinc-200 focus:outline-none focus:border-indigo-400/40 text-[11.5px] font-mono" />
                    </div>
                    <div className="flex-1">
                      <label className="text-[10px] text-zinc-400 block mb-1">{t("Owner UID")}</label>
                      <input type="text" value={modal.v2 || ""}
                        onChange={(e) => {
                          // Digits only: parseInt would read "1,000" as UID 1.
                          setModal({ ...modal, v2: e.target.value.replace(/\D/g, "") });
                        }}
                        className="w-full h-7 px-2 bg-white/5 border border-white/5 rounded text-zinc-200 focus:outline-none focus:border-indigo-400/40 text-[11.5px]" />
                    </div>
                  </div>
                </>
              ) : modal.type === "archive" ? (
                <>
                  <div>
                    <label className="text-[10px] text-zinc-400 block mb-1">{t("Archive name")}</label>
                    <input type="text" autoFocus value={modal.v1 || ""}
                      onFocus={(e) => e.currentTarget.select()}
                      onChange={(e) => setModal({ ...modal, v1: e.target.value })}
                      onKeyDown={(e) => e.key === "Enter" && !(e.nativeEvent.isComposing || e.keyCode === 229) && submitModal()}
                      className="w-full h-7 px-2 bg-white/5 border border-white/5 rounded text-zinc-200 focus:outline-none focus:border-indigo-400/40 text-[11.5px] font-mono" />
                  </div>
                  <div>
                    <label className="text-[10px] text-zinc-400 block mb-1">{t("Format")}</label>
                    <div role="radiogroup" aria-label={t("Format")} className="grid grid-cols-3 gap-1">
                      {ARCHIVE_FORMATS.map((f) => (
                        <button key={f.format} type="button" role="radio" aria-checked={modal.v2 === f.format}
                          onClick={() => setModal({ ...modal, v2: f.format })}
                          className={`h-7 rounded border transition-colors ${
                            modal.v2 === f.format
                              ? "bg-indigo-500/20 border-indigo-400/40 text-indigo-200"
                              : "bg-white/[0.04] border-white/10 text-zinc-400 hover:bg-white/[0.08]"
                          }`}>
                          {f.ext}
                        </button>
                      ))}
                    </div>
                  </div>
                  <div className="text-[10px] text-zinc-500 truncate"
                    title={provider.joinPath(modal.dir, archiveFileName(modal.v1 || "", (modal.v2 || "zip") as ArchiveFormat))}>
                    {tx("Saved here as {name}", { name: <span className="text-zinc-300">{archiveFileName(modal.v1 || "", (modal.v2 || "zip") as ArchiveFormat)}</span> })}
                  </div>
                </>
              ) : (
                <div>
                  <label className="text-[10px] text-zinc-400 block mb-1">
                    {modal.type === "move" || modal.type === "move-bulk"
                      ? t("Destination directory")
                      : t("Name")}
                  </label>
                  <input type="text" autoFocus value={modal.v1 || ""}
                    onChange={(e) => setModal({ ...modal, v1: e.target.value })}
                    onKeyDown={(e) => e.key === "Enter" && !(e.nativeEvent.isComposing || e.keyCode === 229) && submitModal()}
                    className="w-full h-7 px-2 bg-white/5 border border-white/5 rounded text-zinc-200 focus:outline-none focus:border-indigo-400/40 text-[11.5px] font-mono" />
                </div>
              )}
              <div className="flex gap-2 justify-end pt-2">
                <button onClick={() => setModal(null)} className="px-3 h-7 rounded border border-white/5 text-zinc-400 hover:text-white">{t("Cancel")}</button>
                <button onClick={submitModal} className="px-3 h-7 rounded bg-indigo-500 text-white font-bold hover:bg-indigo-600">{modal.type === "archive" ? t("Create") : t("Apply")}</button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
});

FilePanel.displayName = "FilePanel";

export default FilePanel;

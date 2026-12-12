// The file panes' column widths set by dragging a heading's edge (#463). Kept on
// this device, the local panes' and the remote ones' apart. A column without one
// sizes itself (FilePanel). Every open pane follows a change, in the windows
// tabs were moved to as well.
import { useSyncExternalStore } from "react";

export type PaneSide = "local" | "remote";
export type FileColumn = "name" | "size" | "modified" | "permissions" | "owner";
export type SetWidths = Partial<Record<FileColumn, number>>;

const PREFIX = "submarine-file-columns:";
const CHANGED = "submarine-file-columns-changed";
const COLUMNS: FileColumn[] = ["name", "size", "modified", "permissions", "owner"];
const MAX_WIDTH = 4000;

/** The narrowest a column can be dragged: some of its text still shows, and its
 *  edge can be grabbed again. */
export const minWidthOf = (column: FileColumn) => (column === "name" ? 80 : 36);

/** The names get their column's room first, up to this share of the list, so a
 *  wide name column set in a wide pane leaves room for others in a narrow one. */
const NAME_SHARE = 0.6;

/** The room the name column needs before the others get theirs, in a list
 *  `list` px wide. `auto` is what it needs when it sizes itself. */
export function roomForNames(set: number | undefined, auto: number, list: number): number {
  if (set === undefined) return auto;
  return set <= auto ? set : Math.max(auto, Math.min(set, Math.round(list * NAME_SHARE)));
}

export function parseWidths(raw: string | null): SetWidths {
  const widths: SetWidths = {};
  try {
    const kept = JSON.parse(raw || "{}");
    for (const column of COLUMNS) {
      const w = kept?.[column];
      if (typeof w === "number" && w >= minWidthOf(column) && w <= MAX_WIDTH) widths[column] = w;
    }
  } catch {
    // Not ours to read: the columns size themselves.
  }
  return widths;
}

// The same object for the same stored text: what useSyncExternalStore compares.
const read = new Map<PaneSide, { raw: string | null; widths: SetWidths }>();
export function readWidths(side: PaneSide): SetWidths {
  let raw: string | null = null;
  try {
    raw = localStorage.getItem(PREFIX + side);
  } catch {
    // Storage off: nothing is kept.
  }
  const last = read.get(side);
  if (last && last.raw === raw) return last.widths;
  const widths = parseWidths(raw);
  read.set(side, { raw, widths });
  return widths;
}

/** Keep a column's width, or let it size itself again (null). */
export function writeWidth(side: PaneSide, column: FileColumn, width: number | null): void {
  const widths: SetWidths = { ...readWidths(side) };
  if (width === null) delete widths[column];
  else widths[column] = Math.min(MAX_WIDTH, Math.max(minWidthOf(column), Math.round(width)));
  try {
    if (Object.keys(widths).length) localStorage.setItem(PREFIX + side, JSON.stringify(widths));
    else localStorage.removeItem(PREFIX + side);
  } catch {
    // Best-effort, same as the other per-device prefs.
  }
  window.dispatchEvent(new Event(CHANGED));
}

// `storage` is how another window's change is heard.
const subscribe = (changed: () => void) => {
  window.addEventListener(CHANGED, changed);
  window.addEventListener("storage", changed);
  return () => {
    window.removeEventListener(CHANGED, changed);
    window.removeEventListener("storage", changed);
  };
};

export const useWidths = (side: PaneSide): SetWidths => useSyncExternalStore(subscribe, () => readWidths(side));

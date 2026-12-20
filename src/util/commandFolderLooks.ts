import { useSyncExternalStore } from "react";
import { folderKey } from "./commandFolders";

// What the Library's folders look like: a colour and a glyph for each
// (util/nodeIcons). Its folders are the commands' own tags
// (util/commandFolders) and nothing is stored for a folder itself, so a look
// is kept on this device (localStorage), per profile, by the folder's key —
// no new record, nothing new to sync, and a version from before this shows
// the plain folders it always did. Another device shows its own looks.
//
// The Library page and a session's Library panel both read this, so the
// store lives here with its own watchers rather than in a page's state: a
// colour chosen on the page shows on the panel's chips at once.

export type FolderLook = { color?: string | null; icon?: string | null };
/** By folder key (`folderKey`), the keys of folders with a look of their own. */
export type FolderLooks = Readonly<Record<string, FolderLook>>;

const PREFIX = "submarine-folder-looks:";
// Enough for any library; a store kept on the device can't grow without end.
// The oldest entries go first (object keys keep the order they were put in).
const MAX_FOLDERS = 500;

const NONE: FolderLooks = {};

let profile: string | null = null;
let looks: FolderLooks = NONE;
const watchers = new Set<() => void>();

// Profile names hold only [A-Za-z0-9_-], so ":" keeps the parts apart.
const keyOf = (name: string) => `${PREFIX}${name}`;

const clean = (value: unknown): FolderLooks => {
  if (!value || typeof value !== "object" || Array.isArray(value)) return NONE;
  const out: Record<string, FolderLook> = {};
  for (const [key, look] of Object.entries(value as Record<string, unknown>)) {
    if (!key || !look || typeof look !== "object") continue;
    const { color, icon } = look as FolderLook;
    const kept: FolderLook = {};
    if (typeof color === "string" && color) kept.color = color;
    if (typeof icon === "string" && icon) kept.icon = icon;
    if (kept.color || kept.icon) out[key] = kept;
  }
  return out;
};

const read = (name: string | null): FolderLooks => {
  if (!name) return NONE;
  try {
    return clean(JSON.parse(localStorage.getItem(keyOf(name)) || "{}"));
  } catch {
    return NONE;
  }
};

const save = (next: FolderLooks) => {
  looks = next;
  if (profile) {
    try {
      localStorage.setItem(keyOf(profile), JSON.stringify(next));
    } catch {
      // A full store leaves the looks as they are in this window.
    }
  }
  for (const watcher of watchers) watcher();
};

/** The profile whose looks are shown; null while none is open. */
export function setFolderLooksProfile(name: string | null) {
  if (name === profile) return;
  profile = name;
  looks = read(name);
  for (const watcher of watchers) watcher();
}

const subscribe = (watcher: () => void) => {
  watchers.add(watcher);
  return () => void watchers.delete(watcher);
};
const snapshot = () => looks;

/** The looks of the open profile's folders, redrawn when one of them changes. */
export function useFolderLooks(): FolderLooks {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}

/** The look of one folder, by its key: `{}` for a folder with none of its own. */
export const folderLook = (all: FolderLooks, key: string): FolderLook => all[key] ?? {};

/** Give a folder (by key) a colour and a glyph; both empty takes its look away. */
export function setFolderLook(key: string, look: FolderLook) {
  if (!key) return;
  const next = { ...looks };
  delete next[key];
  if (look.color || look.icon) {
    const kept: FolderLook = {};
    if (look.color) kept.color = look.color;
    if (look.icon) kept.icon = look.icon;
    next[key] = kept;
  }
  const keys = Object.keys(next);
  for (const old of keys.slice(0, Math.max(0, keys.length - MAX_FOLDERS))) delete next[old];
  save(next);
}

const inside = (key: string, folder: string) => key === folder || key.startsWith(`${folder}/`);

/** The look of a renamed folder follows it, and so do its subfolders' (`to` a
 *  path; empty for the top level). A folder that ends up nowhere — the one
 *  that was taken away — keeps no look. */
export function moveFolderLooks(from: string, to: string) {
  if (!from) return;
  const target = folderKey(to);
  const next: Record<string, FolderLook> = {};
  // The ones that stay first, so a folder moved onto another one wins however
  // the two were put in the store.
  for (const [key, look] of Object.entries(looks)) if (!inside(key, from)) next[key] = look;
  let moved = false;
  for (const [key, look] of Object.entries(looks)) {
    if (!inside(key, from)) continue;
    moved = true;
    // The folder's own key becomes `target`; one inside it keeps the rest of
    // its path under it (at the top level, that is its whole new path).
    const rest = key.slice(from.length).replace(/^\//, "");
    const moveTo = target ? (rest ? `${target}/${rest}` : target) : rest;
    if (moveTo) next[moveTo] = look;
  }
  if (moved) save(next);
}

import { splitTags, tagKey } from "./commandTags";

// The Library's folders are its commands' tags (#456): a command tagged
// `WordPress/Plugins` is in the folder Plugins, in the folder WordPress. Nothing
// is kept for a folder itself, so there is nothing new to sync and a version
// from before folders shows the tags as it always did. A folder is there as
// long as a command has its tag; a command with two tags is in both folders.

/** The commands without a folder, where a folder's key is expected. */
export const NO_FOLDER = "";

export interface CommandFolder {
  /** What tells folders apart: the path as `tagKey` has it, without spaces around the slashes. */
  key: string;
  /** The path as the first command with it spells it. */
  path: string;
  /** The last part of the path. */
  name: string;
  /** The commands in it and in its subfolders, each once. */
  count: number;
  children: CommandFolder[];
}

type Tagged = { tags?: string | null };

/** The folders a tag names, outermost first; none for a tag of only slashes. */
export const folderParts = (tag: string): string[] => tag.split("/").map((p) => p.trim()).filter(Boolean);
const keyOf = (parts: string[]) => parts.map(tagKey).join("/");
export const folderKey = (path: string): string => keyOf(folderParts(path));
const isInside = (key: string, folder: string) => key === folder || key.startsWith(`${folder}/`);

// "Backups 2" before "Backups 10", and case aside.
const byName = (a: CommandFolder, b: CommandFolder) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });

/** The folder tree of these commands, sorted by name, and how many commands have no folder. */
export function commandFolders(commands: Tagged[]): { folders: CommandFolder[]; byKey: Map<string, CommandFolder>; loose: number } {
  const byKey = new Map<string, CommandFolder>();
  const folders: CommandFolder[] = [];
  let loose = 0;
  for (const command of commands) {
    const counted = new Set<string>();
    for (const tag of splitTags(command.tags)) {
      const parts = folderParts(tag);
      let siblings = folders;
      for (let i = 1; i <= parts.length; i++) {
        const key = keyOf(parts.slice(0, i));
        let folder = byKey.get(key);
        if (!folder) {
          folder = { key, path: parts.slice(0, i).join("/"), name: parts[i - 1], count: 0, children: [] };
          byKey.set(key, folder);
          siblings.push(folder);
        }
        if (!counted.has(key)) {
          counted.add(key);
          folder.count++;
        }
        siblings = folder.children;
      }
    }
    if (counted.size === 0) loose++;
  }
  const sort = (list: CommandFolder[]) => {
    list.sort(byName);
    for (const folder of list) sort(folder.children);
  };
  sort(folders);
  return { folders, byKey, loose };
}

/** Whether a command is in this folder or one inside it (NO_FOLDER: in none). */
export function inFolder(tags: string | null | undefined, folder: string): boolean {
  const keys = splitTags(tags).map(folderKey).filter(Boolean);
  return folder === NO_FOLDER ? keys.length === 0 : keys.some((key) => isInside(key, folder));
}

const join = (tags: string[]) => splitTags(tags.join(",")).join(", ");

/** A command's tags once it's dropped on the folder `to` (a path; NO_FOLDER to
 *  take it out), coming from the folder `from` that is open (a key), if one is.
 *  It leaves the folder it is dragged out of. Dragged from the whole list, a
 *  command in one folder moves; one in several gets this one as well, as
 *  nothing says which of them it should leave. */
export function movedTags(tags: string | null | undefined, from: string | null, to: string): string {
  const have = splitTags(tags);
  const target = folderKey(to);
  const leaves = (tag: string) => {
    const key = folderKey(tag);
    if (!key || key === target) return false;
    if (from) return isInside(key, from);
    return target === NO_FOLDER || have.filter((t) => folderKey(t)).length === 1;
  };
  const at = have.findIndex(leaves);
  const kept = have.filter((tag) => !leaves(tag));
  if (target && !kept.some((tag) => folderKey(tag) === target)) {
    // In the place of the one it left, else at the end.
    const before = at < 0 ? kept.length : have.slice(0, at).filter((tag) => !leaves(tag)).length;
    kept.splice(before, 0, folderParts(to).join("/"));
  }
  return join(kept);
}

/** A command's tags once the folder `from` (a key) is called `to` (a path). Its
 *  subfolders go along. With `to` the folder it is in (or NO_FOLDER, for one at
 *  the top), that takes the folder away and leaves what was in it there. */
export function renamedTags(tags: string | null | undefined, from: string, to: string): string {
  const depth = from.split("/").length;
  return join(splitTags(tags).map((tag) => {
    if (!isInside(folderKey(tag), from)) return tag;
    return [...folderParts(to), ...folderParts(tag).slice(depth)].join("/");
  }));
}

/** The path of the folder this one is in, NO_FOLDER for one at the top. */
export const parentPath = (path: string): string => folderParts(path).slice(0, -1).join("/");

// psftp-style SFTP scripts (#45). A script is kept in the profile's Library
// (the synced `scripts` table) and run by hand in an open SFTP or FTP tab, on
// that tab's connection: one command per line, psftp's file commands without
// `!` (this device's shell) and `open`. A file that is there is overwritten,
// as psftp does. A failing line stops the script, unless the script is set to
// keep going (psftp's -be). A script starts in the home folders, the server's
// and this device's.
//
// Paths as in psftp: a target names the copy (`get a.txt b.txt`, and with -r
// `get -r site backup` makes or adds to the folder `backup`); a file whose
// target is a folder goes into it, and so does `mv` into a folder. `*` and `?`
// match names in the last part of a path for ls, mget, mput, rm, rmdir, mv
// and chmod. `~` is the home folder. Words are split at spaces; double quotes
// keep one together, and `""` inside them is a quote. Lines starting with #
// are notes.
import { useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { t, tn } from "../i18n";
import { localJoin, localRoot } from "../fs/localPath";
import { markBusy } from "./detach";
import { IS_MAC, IS_WINDOWS } from "./platform";
import { joinSentences } from "./sentences";

export type ScriptCmd =
  | { op: "cd"; path: string | null }
  | { op: "lcd"; path: string }
  | { op: "pwd" | "lpwd" | "quit" }
  | { op: "ls"; path: string | null }
  | { op: "get" | "put"; recursive: boolean; src: string; dest: string | null }
  | { op: "mget" | "mput"; recursive: boolean; srcs: string[] }
  | { op: "rm" | "mkdir" | "rmdir"; paths: string[] }
  | { op: "mv"; srcs: string[]; dest: string }
  | { op: "chmod"; mode: string; paths: string[] };
type Op = ScriptCmd["op"];

export type ScriptLine = { line: number; text: string; cmd: ScriptCmd };
export type ScriptProblem = { line: number; text: string; error: string };

const ALIASES: Record<string, Op> = { dir: "ls", del: "rm", delete: "rm", ren: "mv", rename: "mv", bye: "quit", exit: "quit" };
// The fewest and most paths each takes (chmod: after its mode).
const ARITY: Record<Op, [number, number]> = {
  cd: [0, 1], lcd: [1, 1], pwd: [0, 0], lpwd: [0, 0], quit: [0, 0], ls: [0, 1],
  get: [1, 2], put: [1, 2], mget: [1, Infinity], mput: [1, Infinity],
  rm: [1, Infinity], mkdir: [1, Infinity], rmdir: [1, Infinity], mv: [2, Infinity], chmod: [1, Infinity],
};
// psftp has these, but a script here doesn't: they reach past the tab's own
// connection (another server, this device's shell) or resume a transfer.
const NOT_HERE = new Set(["open", "close", "reget", "reput"]);
const OCTAL = /^[0-7]{1,4}$/;
const SYMBOLIC = /^[ugoa]*[-+=][rwxst]*(,[ugoa]*[-+=][rwxst]*)*$/;

const isWild = (s: string) => /[*?]/.test(s);

// The last part of a path and what comes before it (with its separator).
// Paths on a Windows device split at either separator.
function splitLast(path: string, local: boolean): { dir: string; name: string } {
  const cut = local && IS_WINDOWS ? Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) : path.lastIndexOf("/");
  return { dir: path.slice(0, cut + 1), name: path.slice(cut + 1) };
}

// Words are split at spaces and tabs only, as in psftp: other blanks (a
// no-break space) are part of a name, and the review of a held script shows
// them.
const isBlank = (c: string) => c === " " || c === "\t";

// A line's words, or null when a quote isn't closed.
function words(text: string): string[] | null {
  const out: string[] = [];
  let i = 0;
  while (i < text.length) {
    while (i < text.length && isBlank(text[i])) i++;
    if (i >= text.length) break;
    let word = "";
    while (i < text.length && !isBlank(text[i])) {
      if (text[i] !== '"') {
        word += text[i++];
        continue;
      }
      i++;
      for (;;) {
        if (i >= text.length) return null;
        if (text[i] === '"' && text[i + 1] === '"') { word += '"'; i += 2; continue; }
        if (text[i] === '"') { i++; break; }
        word += text[i++];
      }
    }
    out.push(word);
  }
  return out;
}

function parseLine(text: string): ScriptCmd | string {
  if (text.startsWith("!")) return t('"{command}" can\'t be used in a script.', { command: "!" });
  const all = words(text);
  if (!all) return t("A quote isn't closed.");
  const [first, ...rest] = all;
  const word = first.toLowerCase();
  if (NOT_HERE.has(word)) return t('"{command}" can\'t be used in a script.', { command: first });
  const op = (ALIASES[word] ?? word) as Op;
  if (!Object.prototype.hasOwnProperty.call(ARITY, op)) return t('Unknown command "{command}".', { command: first });
  // Options: -r for the four that copy, and "--" ends them. chmod's first word
  // is its mode, which may start with "-".
  let recursive = false;
  let args = rest;
  if (op !== "chmod") {
    const takesR = op === "get" || op === "put" || op === "mget" || op === "mput";
    let i = 0;
    for (; i < args.length && args[i].length > 1 && args[i].startsWith("-"); i++) {
      if (args[i] === "--") { i++; break; }
      if (takesR && args[i] === "-r") { recursive = true; continue; }
      return t('Unknown option "{option}".', { option: args[i] });
    }
    args = args.slice(i);
  }
  const [min, max] = ARITY[op];
  if (op === "chmod") {
    if (args.length < 2) return t("chmod needs a mode, like 644 or u+x, and a path.");
    if (!OCTAL.test(args[0]) && !SYMBOLIC.test(args[0])) {
      return t('"{mode}" isn\'t a mode: use a number like 644, or letters like u+x.', { mode: args[0] });
    }
  } else if (args.length < min) {
    return op === "mv" ? t("{command} needs a source and a target.", { command: first }) : t("{command} needs a path.", { command: first });
  } else if (args.length > max) {
    return t("Too many paths for {command}.", { command: first });
  }
  const wild = op === "ls" || op === "mget" || op === "mput" || op === "rm" || op === "rmdir" ? args
    : op === "mv" ? args.slice(0, -1)
    : op === "chmod" ? args.slice(1)
    : [];
  if (wild.some((w) => isWild(splitLast(w, op === "mput").dir))) {
    return t("Wildcards (* and ?) only work in the last part of a path.");
  }
  switch (op) {
    case "cd":
    case "ls":
      return { op, path: args[0] ?? null };
    case "lcd":
      return { op, path: args[0] };
    case "pwd":
    case "lpwd":
    case "quit":
      return { op };
    case "get":
    case "put":
      return { op, recursive, src: args[0], dest: args[1] ?? null };
    case "mget":
    case "mput":
      return { op, recursive, srcs: args };
    case "rm":
    case "mkdir":
    case "rmdir":
      return { op, paths: args };
    case "mv":
      return { op, srcs: args.slice(0, -1), dest: args[args.length - 1] };
    case "chmod":
      return { op, mode: args[0], paths: args.slice(1) };
  }
}

/** A script's commands, by line (counted from 1), and what can't be run. */
export function parseScript(body: string): { lines: ScriptLine[]; problems: ScriptProblem[] } {
  const lines: ScriptLine[] = [];
  const problems: ScriptProblem[] = [];
  body.replace(/^\uFEFF/, "").split(/\r\n|\r|\n/).forEach((raw, i) => {
    const text = raw.replace(/^[ \t]+|[ \t]+$/g, "");
    if (!text || text.startsWith("#")) return;
    const cmd = parseLine(text);
    if (typeof cmd === "string") problems.push({ line: i + 1, text, error: cmd });
    else lines.push({ line: i + 1, text, cmd });
  });
  return { lines, problems };
}

// ---- Paths ----

const tidy = (parts: string[]): string[] => {
  const out: string[] = [];
  for (const part of parts) {
    if (!part || part === ".") continue;
    if (part === "..") out.pop();
    else out.push(part);
  }
  return out;
};

/** A server path from the folder the script is in. */
export function remoteResolve(cwd: string, path: string): string {
  return "/" + tidy((path.startsWith("/") ? path : `${cwd}/${path}`).split("/")).join("/");
}
const remoteName = (path: string) => path.slice(path.lastIndexOf("/") + 1);
const remoteJoin = (dir: string, name: string) => (dir.endsWith("/") ? dir + name : `${dir}/${name}`);
const remoteParent = (path: string) => {
  const cut = path.lastIndexOf("/");
  return cut <= 0 ? "/" : path.slice(0, cut);
};

/** A path on this device from the folder the script is in there. On Windows,
 *  "C:" and "C:foo" are read from that drive's root (a script has no folder
 *  per drive), "\foo" from the root of the drive the script is on. */
export function localResolve(cwd: string, path: string): string {
  if (cwd.startsWith("/")) {
    return "/" + tidy((path.startsWith("/") ? path : `${cwd}/${path}`).split("/")).join("/");
  }
  let p = path.replace(/\//g, "\\");
  if (/^[a-zA-Z]:(?!\\)/.test(p)) p = `${p.slice(0, 2)}\\${p.slice(2)}`;
  else if (p.startsWith("\\") && !p.startsWith("\\\\")) p = localRoot(cwd).replace(/\\$/, "") + p;
  const full = localRoot(p) ? p : localJoin(cwd, p);
  const root = localRoot(full);
  return root + tidy(full.slice(root.length).split("\\")).join("\\");
}
const localName = (path: string) =>
  path.slice((path.startsWith("/") ? path.lastIndexOf("/") : Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))) + 1);

function globRegex(pattern: string, caseless: boolean): RegExp {
  let re = "";
  for (const ch of pattern) re += ch === "*" ? ".*" : ch === "?" ? "." : ch.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&");
  return new RegExp(`^${re}$`, caseless ? "isu" : "su");
}

/** chmod's letters (u+x, go-w, a=r) on a mode. */
export function applySymbolic(mode: number, spec: string): number {
  let m = mode & 0o7777;
  for (const clause of spec.split(",")) {
    const [, who, op, perms] = /^([ugoa]*)([-+=])([rwxst]*)$/.exec(clause) ?? [];
    if (op === undefined) continue;
    const classes = !who || who.includes("a") ? "ugo" : who;
    let bits = 0;
    let mask = 0;
    for (const c of classes) {
      const shift = c === "u" ? 6 : c === "g" ? 3 : 0;
      mask |= 0o7 << shift;
      if (perms.includes("r")) bits |= 4 << shift;
      if (perms.includes("w")) bits |= 2 << shift;
      if (perms.includes("x")) bits |= 1 << shift;
      if (c === "u") mask |= 0o4000;
      if (c === "g") mask |= 0o2000;
      if (c === "o") mask |= 0o1000;
      if (perms.includes("s") && c === "u") bits |= 0o4000;
      if (perms.includes("s") && c === "g") bits |= 0o2000;
    }
    if (perms.includes("t")) bits |= 0o1000;
    m = op === "+" ? m | bits : op === "-" ? m & ~bits : (m & ~mask) | bits;
  }
  return m;
}

// ---- Running ----

export type ScriptLogKind = "cmd" | "out" | "ok" | "warn" | "error" | "end";
export type ScriptLogEntry = { kind: ScriptLogKind; text: string; line?: number };
export type ScriptRunStatus = "running" | "stopping" | "done" | "failed" | "stopped";
export type ScriptRunView = {
  scriptId: number;
  title: string;
  status: ScriptRunStatus;
  log: readonly ScriptLogEntry[];
  /** Older entries no longer kept. */
  dropped: number;
};
export type RunnableScript = { id: number; title: string; body: string; keep_going: boolean };

type RemoteEntry = { name: string; path: string; is_dir: boolean; is_symlink?: boolean };
type Listing = { current_path: string; entries: RemoteEntry[] };
type Item = { path: string; isDir: boolean; isLink?: boolean };

type Run = {
  sid: string;
  scriptId: number;
  title: string;
  keepGoing: boolean;
  status: ScriptRunStatus;
  log: ScriptLogEntry[];
  dropped: number;
  /** Stop was pressed, a transfer's card was stopped, or the connection went. */
  stopped: boolean;
  lost: boolean;
  quit: boolean;
  /** The full id of the transfer that runs (`{session}~{name}`). */
  transfer: string | null;
  home: string;
  lhome: string;
  cwd: string;
  lcwd: string;
  line: number;
  errors: number;
  timer: number | null;
};

const MAX_LOG = 2000;
const runs = new Map<string, Run>();
const views = new Map<string, ScriptRunView>();
const listeners = new Set<() => void>();
const notify = () => { for (const l of listeners) l(); };

// The view is redrawn at most every 100 ms: a script can log fast.
function publish(run: Run, now = false) {
  if (!now) {
    if (run.timer === null) run.timer = window.setTimeout(() => publish(run, true), 100);
    return;
  }
  if (run.timer !== null) { window.clearTimeout(run.timer); run.timer = null; }
  if (runs.get(run.sid) !== run) return;
  views.set(run.sid, { scriptId: run.scriptId, title: run.title, status: run.status, log: run.log.slice(), dropped: run.dropped });
  notify();
}

function push(run: Run, entry: ScriptLogEntry) {
  run.log.push(entry);
  if (run.log.length > MAX_LOG) {
    run.log.shift();
    run.dropped++;
  }
  publish(run);
}
const ok = (run: Run, text: string) => push(run, { kind: "ok", text, line: run.line });
const out = (run: Run, text: string) => push(run, { kind: "out", text, line: run.line });
const warn = (run: Run, text: string) => push(run, { kind: "warn", text, line: run.line });

// The script stops here: something failed and it doesn't keep going.
class Halt extends Error {}
// Stopped: by the user, or the connection went.
class Stopped extends Error {}

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

function checkStop(run: Run) {
  if (run.stopped) throw new Stopped();
}

// Something failed. With "keep going" it's told and counted; without, the
// script stops at this line.
function fail(run: Run, text: string) {
  checkStop(run);
  run.errors++;
  push(run, { kind: "error", text, line: run.line });
  if (!run.keepGoing) throw new Halt();
}

// One piece of a command: a failure in it is a failure of the line.
async function step(run: Run, fn: () => Promise<void>) {
  checkStop(run);
  try {
    await fn();
  } catch (e) {
    if (e instanceof Halt || e instanceof Stopped) throw e;
    fail(run, message(e));
  }
}

// A path as typed, from the folder the script is in; "~" is the home folder
// (the server's, or this device's).
const fromHome = (word: string, home: string, local: boolean) => {
  if (word === "~") return home;
  return word.startsWith("~/") || (local && IS_WINDOWS && word.startsWith("~\\")) ? home + word.slice(1) : word;
};
const rpath = (run: Run, word: string) => remoteResolve(run.cwd, fromHome(word, run.home, false));
const lpath = (run: Run, word: string) => localResolve(run.lcwd, fromHome(word, run.lhome, true));

const remote = <T,>(run: Run, cmd: string, args: Record<string, unknown>) => invoke<T>(cmd, { sessionId: run.sid, ...args });
const notOnServer = (path: string) => t('"{path}" isn\'t on the server.', { path });
const nothingMatches = (pattern: string) => t('Nothing matches "{pattern}".', { pattern });
const cantList = (path: string, e: unknown) => t("Can't list {path}: {error}", { path, error: message(e) });

async function remoteKind(run: Run, path: string): Promise<"dir" | "file" | null> {
  let mode: number | null;
  try {
    mode = (await remote<{ permissions: number | null }>(run, "sftp_stat", { path })).permissions;
  } catch {
    return null;
  }
  const type = (mode ?? 0) & 0o170000;
  if (type === 0o040000) return "dir";
  if (type) return "file";
  // The server didn't say: a folder can be listed.
  try {
    await remote(run, "sftp_list_dir", { path });
    return "dir";
  } catch {
    return "file";
  }
}

async function localKind(path: string): Promise<"dir" | "file" | null> {
  try {
    return (await invoke<boolean>("local_is_dir", { path })) ? "dir" : "file";
  } catch {
    return null;
  }
}

// A failed server step, said more plainly when what it was about isn't there.
async function explain(run: Run, path: string, e: unknown): Promise<never> {
  if ((await remoteKind(run, path)) === null) throw new Error(notOnServer(path));
  throw e;
}

// What a word names on the server: what its wildcards match, or the one item
// it names. Null when nothing does (that failure is told already).
async function remoteItems(run: Run, word: string): Promise<Item[] | null> {
  const { dir, name } = splitLast(word, false);
  if (isWild(name)) {
    const folder = rpath(run, dir || ".");
    let listing: Listing;
    try {
      listing = await remote<Listing>(run, "sftp_list_dir", { path: folder });
    } catch (e) {
      fail(run, (await remoteKind(run, folder)) === null ? notOnServer(folder) : cantList(folder, e));
      return null;
    }
    const re = globRegex(name, false);
    const found = listing.entries.filter((e) => e.name !== "." && e.name !== ".." && re.test(e.name));
    if (found.length) return found.map((e) => ({ path: e.path, isDir: e.is_dir, isLink: !!e.is_symlink }));
    fail(run, nothingMatches(word));
    return null;
  }
  const path = rpath(run, word);
  const kind = await remoteKind(run, path);
  if (kind) return [{ path, isDir: kind === "dir" }];
  fail(run, notOnServer(path));
  return null;
}

// The same on this device. Names match without case on Windows.
async function localItems(run: Run, word: string): Promise<Item[] | null> {
  const { dir, name } = splitLast(word, true);
  if (isWild(name)) {
    const folder = lpath(run, dir || ".");
    let listing: { entries: RemoteEntry[] };
    try {
      listing = await invoke<{ entries: RemoteEntry[] }>("local_list_dir", { path: folder });
    } catch (e) {
      fail(run, (await localKind(folder)) === null ? t('"{path}" isn\'t on this device.', { path: folder }) : cantList(folder, e));
      return null;
    }
    const re = globRegex(name, IS_WINDOWS);
    const found = listing.entries.filter((e) => re.test(e.name));
    if (found.length) return found.map((e) => ({ path: e.path, isDir: e.is_dir }));
    fail(run, nothingMatches(word));
    return null;
  }
  const path = lpath(run, word);
  const kind = await localKind(path);
  if (kind) return [{ path, isDir: kind === "dir" }];
  fail(run, t('"{path}" isn\'t on this device.', { path }));
  return null;
}

// A target typed with a slash at its end names a folder. When there is none,
// the line fails, as in psftp: the copy would become a file of that name, and
// the next file sent there would take its place.
const namesFolder = (word: string, local: boolean) => (local && IS_WINDOWS ? /[\\/]$/ : /\/$/).test(word);

let transfers = 0;
// A download or upload, overwriting what's there. Its name lets Stop cancel
// it; the backend registers it a moment after the call starts, so Stop asks
// again until it ends. What a folder's copy left out is told as a warning.
async function transfer(run: Run, cmd: string, args: Record<string, unknown>) {
  checkStop(run);
  const name = `script${Date.now().toString(36)}n${++transfers}`;
  run.transfer = `${run.sid}~${name}`;
  const again = window.setInterval(() => { if (run.stopped) cancelTransfer(run); }, 300);
  try {
    const leftOut = await remote<string | null>(run, cmd, { ...args, overwrite: true, transferId: name });
    if (leftOut) warn(run, leftOut);
  } catch (e) {
    // Stopped here, or from its card in the file pane.
    if (run.stopped || String(e) === "cancelled") {
      run.stopped = true;
      throw new Stopped();
    }
    throw e;
  } finally {
    window.clearInterval(again);
    run.transfer = null;
  }
}

function cancelTransfer(run: Run) {
  if (run.transfer) invoke("sftp_cancel_transfer", { transferId: run.transfer }).catch(() => {});
}

// `dest`: as typed, or null for the folder the script is in on this device.
async function download(run: Run, src: string, isDir: boolean, dest: string | null) {
  const name = remoteName(src) || "folder";
  let localPath: string;
  let shown: string;
  let saveAs = false;
  if (dest === null) {
    localPath = isDir ? run.lcwd : localJoin(run.lcwd, name);
    shown = localJoin(run.lcwd, name);
  } else {
    const target = lpath(run, dest);
    if (!isDir && (await localKind(target)) === "dir") {
      localPath = shown = localJoin(target, name);
    } else if (!isDir && namesFolder(dest, true)) {
      throw new Error(notFolderHere(target));
    } else {
      localPath = shown = target;
      saveAs = true;
    }
  }
  await transfer(run, isDir ? "sftp_download_dir" : "sftp_download_file", { remotePath: src, localPath, saveAs });
  ok(run, t("Downloaded {from} to {to}", { from: src, to: shown }));
}

async function upload(run: Run, src: string, isDir: boolean, dest: string | null) {
  const name = localName(src) || "folder";
  let remotePath: string;
  let shown: string;
  let saveAs = false;
  if (dest === null) {
    remotePath = isDir ? run.cwd : remoteJoin(run.cwd, name);
    shown = remoteJoin(run.cwd, name);
  } else {
    const target = rpath(run, dest);
    if (!isDir && (await remoteKind(run, target)) === "dir") {
      remotePath = shown = remoteJoin(target, name);
    } else if (!isDir && namesFolder(dest, false)) {
      throw new Error(notFolderOnServer(target));
    } else {
      remotePath = shown = target;
      saveAs = isDir;
    }
  }
  await transfer(run, isDir ? "sftp_upload_dir" : "sftp_upload_file", { localPath: src, remotePath, ...(isDir ? { saveAs } : {}) });
  ok(run, t("Uploaded {from} to {to}", { from: src, to: shown }));
}

async function removeFile(run: Run, path: string) {
  try {
    await remote(run, "sftp_remove_file", { path });
  } catch (e) {
    if ((await remoteKind(run, path)) === "dir") throw new Error(t('"{path}" is a folder: use rmdir to remove it.', { path }));
    await explain(run, path, e);
  }
  ok(run, t("Removed {path}", { path }));
}

async function removeDir(run: Run, path: string) {
  try {
    await remote(run, "sftp_remove_dir", { path, onlyEmpty: true });
  } catch (e) {
    const kind = await remoteKind(run, path);
    if (kind === "file") throw new Error(t('"{path}" isn\'t a folder: use rm to remove it.', { path }));
    if (kind === "dir" && (await remote<Listing>(run, "sftp_list_dir", { path }).catch(() => null))?.entries.length) {
      throw new Error(t('"{path}" isn\'t empty.', { path }));
    }
    await explain(run, path, e);
  }
  ok(run, t("Removed the folder {path}", { path }));
}

const notFolderOnServer = (path: string) => t('"{path}" isn\'t a folder on the server.', { path });
const notFolderHere = (path: string) => t('"{path}" isn\'t a folder on this device.', { path });

async function runLine(run: Run, cmd: ScriptCmd): Promise<void> {
  switch (cmd.op) {
    case "quit":
      run.quit = true;
      return;
    case "pwd":
      return out(run, t("Remote folder: {path}", { path: run.cwd }));
    case "lpwd":
      return out(run, t("Local folder: {path}", { path: run.lcwd }));
    case "cd": {
      const target = cmd.path === null ? run.home : rpath(run, cmd.path);
      if ((await remoteKind(run, target)) !== "dir") return fail(run, notFolderOnServer(target));
      run.cwd = target;
      return ok(run, t("Remote folder: {path}", { path: target }));
    }
    case "lcd": {
      const target = lpath(run, cmd.path);
      if ((await localKind(target)) !== "dir") return fail(run, notFolderHere(target));
      run.lcwd = target;
      return ok(run, t("Local folder: {path}", { path: target }));
    }
    case "ls": {
      const word = cmd.path ?? ".";
      let entries: RemoteEntry[];
      if (isWild(splitLast(word, false).name)) {
        const found = await remoteItems(run, word);
        if (!found) return;
        entries = found.map((i) => ({ name: remoteName(i.path), path: i.path, is_dir: i.isDir }));
      } else {
        const path = rpath(run, word);
        try {
          entries = (await remote<Listing>(run, "sftp_list_dir", { path })).entries;
        } catch (e) {
          if ((await remoteKind(run, path)) === "file") return fail(run, notFolderOnServer(path));
          return fail(run, cantList(path, e));
        }
        if (!entries.length) return out(run, t("(empty folder)"));
      }
      for (const e of entries) out(run, e.is_dir ? `${e.name}/` : e.name);
      return;
    }
    case "get": {
      const src = rpath(run, cmd.src);
      const kind = await remoteKind(run, src);
      if (!kind) {
        return fail(run, joinSentences(notOnServer(src), isWild(cmd.src) && t("For wildcards, use {command}.", { command: "mget" })));
      }
      if (kind === "dir" && !cmd.recursive) return fail(run, t('"{path}" is a folder: use {command} -r to copy it.', { path: src, command: "get" }));
      return download(run, src, kind === "dir", cmd.dest);
    }
    case "put": {
      const src = lpath(run, cmd.src);
      const kind = await localKind(src);
      if (!kind) {
        return fail(run, joinSentences(t('"{path}" isn\'t on this device.', { path: src }), isWild(cmd.src) && t("For wildcards, use {command}.", { command: "mput" })));
      }
      if (kind === "dir" && !cmd.recursive) return fail(run, t('"{path}" is a folder: use {command} -r to copy it.', { path: src, command: "put" }));
      return upload(run, src, kind === "dir", cmd.dest);
    }
    case "mget":
    case "mput": {
      // Two names that differ only in letter case have one place on these
      // disks: the second file would take the first one's, and both would
      // read as downloaded.
      const oneCase = cmd.op === "mget" && (IS_WINDOWS || IS_MAC);
      const places = new Map<string, string>();
      for (const word of cmd.srcs) {
        const found = cmd.op === "mget" ? await remoteItems(run, word) : await localItems(run, word);
        for (const item of found ?? []) {
          if (item.isDir && !cmd.recursive) {
            warn(run, t("Skipped the folder {path}: use {command} -r for folders.", { path: item.path, command: cmd.op }));
            continue;
          }
          if (oneCase) {
            const place = remoteName(item.path).toLowerCase();
            const other = places.get(place) ?? item.path;
            if (other !== item.path) {
              fail(run, t("{path} wasn't downloaded: on this device its name is the same as that of {other}.", { path: item.path, other }));
              continue;
            }
            places.set(place, item.path);
          }
          await step(run, () => (cmd.op === "mget" ? download(run, item.path, item.isDir, null) : upload(run, item.path, item.isDir, null)));
        }
      }
      return;
    }
    case "rm":
      for (const word of cmd.paths) {
        const found = isWild(splitLast(word, false).name) ? await remoteItems(run, word) : [{ path: rpath(run, word), isDir: false }];
        for (const item of found ?? []) {
          // Matched by a wildcard: rm is for files (a link to a folder is one).
          if (item.isDir && !item.isLink) {
            warn(run, t("Skipped {path}: it's a folder.", { path: item.path }));
            continue;
          }
          await step(run, () => removeFile(run, item.path));
        }
      }
      return;
    case "rmdir":
      for (const word of cmd.paths) {
        const found = isWild(splitLast(word, false).name) ? await remoteItems(run, word) : [{ path: rpath(run, word), isDir: true }];
        for (const item of found ?? []) {
          if (!item.isDir || item.isLink) {
            warn(run, t("Skipped {path}: it isn't a folder.", { path: item.path }));
            continue;
          }
          await step(run, () => removeDir(run, item.path));
        }
      }
      return;
    case "mkdir":
      for (const word of cmd.paths) {
        const path = rpath(run, word);
        await step(run, async () => {
          try {
            await remote(run, "sftp_create_dir", { path });
          } catch (e) {
            // There already: what the line asks for is so.
            if ((await remoteKind(run, path)) === "dir") return warn(run, t('"{path}" is already there.', { path }));
            // mkdir makes one folder, as in psftp: the one it's in must be there.
            if ((await remoteKind(run, remoteParent(path))) !== "dir") throw new Error(notFolderOnServer(remoteParent(path)));
            throw e;
          }
          ok(run, t("Created {path}", { path }));
        });
      }
      return;
    case "mv": {
      const sources: string[] = [];
      for (const word of cmd.srcs) {
        const found = isWild(splitLast(word, false).name) ? await remoteItems(run, word) : [{ path: rpath(run, word), isDir: false }];
        sources.push(...(found ?? []).map((i) => i.path));
      }
      if (!sources.length) return;
      const dest = rpath(run, cmd.dest);
      const into = (await remoteKind(run, dest)) === "dir";
      if (!into && sources.length > 1) return fail(run, notFolderOnServer(dest));
      // "archive/" that isn't there: a file would become it. A folder may
      // get its new name with a slash.
      if (!into && namesFolder(cmd.dest, false) && (await remoteKind(run, sources[0])) !== "dir") return fail(run, notFolderOnServer(dest));
      // The backend makes a missing folder for a rename; a script's mv doesn't.
      if (!into && (await remoteKind(run, remoteParent(dest))) !== "dir") return fail(run, notFolderOnServer(remoteParent(dest)));
      for (const from of sources) {
        const to = into ? remoteJoin(dest, remoteName(from)) : dest;
        await step(run, async () => {
          await remote(run, "sftp_rename", { oldpath: from, newpath: to }).catch((e) => explain(run, from, e));
          ok(run, t("Moved {from} to {to}", { from, to }));
        });
      }
      return;
    }
    case "chmod": {
      const octal = OCTAL.test(cmd.mode) ? parseInt(cmd.mode, 8) : null;
      for (const word of cmd.paths) {
        const found = isWild(splitLast(word, false).name) ? await remoteItems(run, word) : [{ path: rpath(run, word), isDir: false }];
        for (const { path } of found ?? []) {
          await step(run, async () => {
            let mode = octal;
            if (mode === null) {
              const now = await remote<{ permissions: number | null }>(run, "sftp_stat", { path }).catch((e) => explain(run, path, e));
              if (now.permissions == null) throw new Error(t("The server doesn't show the permissions of {path}: use a number, like 644.", { path }));
              mode = applySymbolic(now.permissions, cmd.mode);
            }
            await remote(run, "sftp_set_permissions", { path, permissions: mode }).catch((e) => explain(run, path, e));
            ok(run, t("Set the permissions of {path} to {mode}", { path, mode: mode.toString(8).padStart(3, "0") }));
          });
        }
      }
      return;
    }
  }
}

function end(run: Run, status: ScriptRunStatus, text: string) {
  run.status = status;
  push(run, { kind: "end", text });
  publish(run, true);
}

/** Runs a script on a tab's connection (`sid`), one run per tab at a time. */
export async function runScript(sid: string, script: RunnableScript): Promise<void> {
  const before = runs.get(sid);
  if (before && (before.status === "running" || before.status === "stopping")) return;
  const run: Run = {
    sid, scriptId: script.id, title: script.title, keepGoing: script.keep_going,
    status: "running", log: [], dropped: 0, stopped: false, lost: false, quit: false, transfer: null,
    home: "", lhome: "", cwd: "", lcwd: "", line: 0, errors: 0, timer: null,
  };
  runs.set(sid, run);
  publish(run, true);
  const { lines, problems } = parseScript(script.body);
  if (problems.length) {
    for (const p of problems) {
      push(run, { kind: "cmd", text: p.text, line: p.line });
      push(run, { kind: "error", text: p.error, line: p.line });
    }
    return end(run, "failed", t("Not run: fix the lines above first."));
  }
  let unlisten: (() => void) | null = null;
  // The run goes on in this window's page: the tab can't move meanwhile.
  const done = markBusy(sid, t("A script is running in this tab."));
  try {
    unlisten = await listen(`session-disconnected-${sid}`, () => {
      run.lost = true;
      run.stopped = true;
      cancelTransfer(run);
    });
    try {
      run.home = (await remote<Listing>(run, "sftp_list_dir", { path: "" })).current_path;
      run.cwd = run.home;
      run.lhome = run.lcwd = await invoke<string>("local_home_dir");
    } catch (e) {
      return end(run, "failed", t("Couldn't start: {error}", { error: message(e) }));
    }
    try {
      for (const l of lines) {
        checkStop(run);
        run.line = l.line;
        push(run, { kind: "cmd", text: l.text, line: l.line });
        await step(run, () => runLine(run, l.cmd));
        if (run.quit) break;
      }
    } catch (e) {
      if (!(e instanceof Halt) && !(e instanceof Stopped)) throw e;
      if (run.lost) return end(run, "stopped", t("Connection lost. Stopped at line {line}.", { line: run.line }));
      if (e instanceof Halt) return end(run, "failed", t("Stopped at line {line}.", { line: run.line }));
      return end(run, "stopped", t("Stopped by you."));
    }
    if (run.errors) end(run, "failed", tn(run.errors, "Finished with {count} error.", "Finished with {count} errors."));
    else end(run, "done", t("Finished."));
  } catch (e) {
    end(run, "failed", message(e));
  } finally {
    unlisten?.();
    done();
  }
}

/** Stops the script running on a tab, at the command it is on. */
export function stopScript(sid: string) {
  const run = runs.get(sid);
  if (!run || run.status !== "running") return;
  run.stopped = true;
  run.status = "stopping";
  cancelTransfer(run);
  publish(run, true);
}

/** Forgets a tab's last run (not one that runs). */
export function clearScriptRun(sid: string) {
  const run = runs.get(sid);
  if (!run || run.status === "running" || run.status === "stopping") return;
  runs.delete(sid);
  views.delete(sid);
  notify();
}

/** The tab closed: its run goes, stopped if it still runs. */
export function forgetScriptRun(sid: string) {
  const run = runs.get(sid);
  if (!run) return;
  if (run.status === "running") {
    run.stopped = true;
    cancelTransfer(run);
  }
  // A run that still ends after this shows nothing: it is no longer the tab's.
  runs.delete(sid);
  views.delete(sid);
  notify();
}

/** On lock, every run goes: session ids come from each profile's server ids,
 *  so the next profile's tabs would show this one's logs. */
export function forgetScriptRuns() {
  for (const sid of [...runs.keys()]) forgetScriptRun(sid);
}

const subscribe = (l: () => void) => {
  listeners.add(l);
  return () => { listeners.delete(l); };
};

/** The script run of a tab, kept after it ends until cleared. */
export function useScriptRun(sid: string | null | undefined): ScriptRunView | null {
  const read = () => (sid ? views.get(sid) ?? null : null);
  return useSyncExternalStore(subscribe, read, read);
}

import { t } from "../i18n";
import { MAX_TAGS, MAX_TAG_LENGTH, splitTags } from "./commandTags";

// The Library's commands as a file, out and in (#456): JSON, or CSV for a
// spreadsheet. A command's folders are its tags (util/commandFolders), so the
// tags carry them. Reading is lenient: other programs name their columns and
// fields their own way.

export type FileCommand = { title: string; content: string; tags: string; is_secret: boolean };
export type CommandFormat = "json" | "csv";

/** Why a file can't be read: not a list of commands, or too many in it. */
export class CommandFileError extends Error {
  constructor(readonly reason: "unreadable" | "too_many") { super(reason); }
}

// The backend's own limits (add_imported_commands in lib.rs).
export const MAX_FILE_COMMANDS = 4000;
const MAX_TITLE = 200;
const MAX_CONTENT = 256 * 1024;

type Exported = { title: string; content: string; tags?: string | null; is_secret?: boolean };

export function commandsToJson(commands: Exported[]): string {
  const list = commands.map((c) => ({
    title: c.title,
    command: c.content,
    ...(splitTags(c.tags).length ? { tags: splitTags(c.tags) } : {}),
    ...(c.is_secret ? { secret: true } : {}),
  }));
  return JSON.stringify({ format: "submarine-commands", version: 1, commands: list }, null, 2) + "\n";
}

// A spreadsheet runs a cell that starts like a formula, and in a shared profile
// the command in it can be someone else's. Such a cell goes out behind a ', which
// a spreadsheet shows as text and `readCsv` takes off again.
const FORMULA = /^[=+\-@\t\r]/;
const cell = (value: string) => {
  const safe = FORMULA.test(value) ? `'${value}` : value;
  return /[",\r\n;\t]|^\s|\s$/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
};

/** With a byte order mark: without one Excel takes the file for the system's old code page. */
export function commandsToCsv(commands: Exported[]): string {
  const rows = commands.map((c) => [c.title, c.content, splitTags(c.tags).join(", "), c.is_secret ? "yes" : ""]);
  return "\uFEFF" + [["title", "command", "tags", "secret"], ...rows].map((r) => r.map(cell).join(",")).join("\r\n") + "\r\n";
}

// ── Reading ──────────────────────────────────────────────────────────────

/** A file's text: by its byte order mark, else UTF-8, else the code page older Windows programs save in. */
export function decodeText(bytes: Uint8Array): string {
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return new TextDecoder("utf-16le").decode(bytes);
  if (bytes[0] === 0xfe && bytes[1] === 0xff) return new TextDecoder("utf-16be").decode(bytes);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return new TextDecoder("windows-1252").decode(bytes);
  }
}

// What each part of a command is called, here and elsewhere.
const FIELDS = {
  title: ["title", "name", "label", "command name", "description"],
  content: ["command", "content", "script", "cmd", "body", "snippet", "code", "text", "value"],
  tags: ["tags", "tag", "labels"],
  folder: ["folder", "group", "category", "path"],
  secret: ["secret", "is_secret", "hidden"],
} as const;
type Field = keyof typeof FIELDS;

const isYes = (v: unknown) => v === true || v === 1 || (typeof v === "string" && /^(yes|true|1|y)$/i.test(v.trim()));

// The folder first, so that it is the one the command is listed in; then what
// the backend would refuse is cut to what it takes.
function tagsFrom(tags: string, folder: string): string {
  return splitTags([folder.replace(/\\/g, "/").replace(/,/g, " ").trim(), tags].filter(Boolean).join(","))
    .map((tag) => Array.from(tag).slice(0, MAX_TAG_LENGTH).join("").trim())
    .filter(Boolean)
    .slice(0, MAX_TAGS)
    .join(", ");
}

// As the backend keeps a title; a command without one gets its own first line,
// unless that is secret.
function titleFrom(title: string, content: string, secret: boolean): string {
  // eslint-disable-next-line no-control-regex
  const clean = (s: string) => Array.from(s.replace(/[\u0000-\u001f\u007f-\u009f]/g, "")).slice(0, MAX_TITLE).join("").trim();
  return clean(title) || (secret ? t("Secret command") : "") || Array.from(clean(content.trim().split(/\r?\n/)[0])).slice(0, 60).join("").trim();
}

function commandFrom(get: (field: Field) => string, secret: boolean): FileCommand | null {
  const content = get("content").replace(/\r\n/g, "\n");
  if (!content.trim() || new TextEncoder().encode(content).length > MAX_CONTENT) return null;
  return { title: titleFrom(get("title"), content, secret), content, tags: tagsFrom(get("tags"), get("folder")), is_secret: secret };
}

function readJson(value: unknown): (FileCommand | null)[] {
  const box = value as Record<string, unknown> | null;
  const list = Array.isArray(value) ? value
    : ["commands", "snippets", "items", "data"].map((k) => box?.[k]).find(Array.isArray);
  if (!list) throw new CommandFileError("unreadable");
  return list.map((item: unknown) => {
    if (typeof item === "string") return commandFrom((f) => (f === "content" ? item : ""), false);
    if (!item || typeof item !== "object") return null;
    const fields = new Map(Object.entries(item).map(([k, v]) => [k.toLowerCase(), v]));
    const get = (field: Field) => {
      for (const name of FIELDS[field]) {
        const v = fields.get(name);
        if (typeof v === "string" && v) return v;
        if (Array.isArray(v)) return v.filter((x) => typeof x === "string").join(field === "folder" ? "/" : ",");
      }
      return "";
    };
    return commandFrom(get, FIELDS.secret.some((name) => isYes(fields.get(name))));
  });
}

/** The rows of a CSV text: quoted cells may hold the separator, line breaks and doubled quotes. */
export function csvRows(text: string, separator: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [], value = "", quoted = false, began = false;
  const endCell = () => { row.push(value); value = ""; began = false; };
  const endRow = () => { endCell(); if (row.length > 1 || row[0].trim()) rows.push(row); row = []; };
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (quoted) {
      if (ch !== '"') value += ch;
      else if (text[i + 1] === '"') { value += '"'; i++; }
      else quoted = false;
    } else if (ch === '"' && !began) { quoted = true; began = true; }
    else if (ch === separator) endCell();
    else if (ch === "\n") endRow();
    else if (ch === "\r") { if (text[i + 1] !== "\n") endRow(); }
    else { value += ch; began = true; }
  }
  if (value || row.length) endRow();
  return rows;
}

// Excel writes ; where the system's decimal sign is a comma. The one that cuts
// the first line into the most cells is the file's.
const separatorOf = (text: string) =>
  [",", ";", "\t"].map((s) => [s, csvRows(text.slice(0, 4096), s)[0]?.length ?? 0] as const).reduce((a, b) => (b[1] > a[1] ? b : a))[0];

function readCsv(text: string): (FileCommand | null)[] {
  const rows = csvRows(text, separatorOf(text));
  if (!rows.length) throw new CommandFileError("unreadable");
  const heads = rows[0].map((h) => h.trim().toLowerCase());
  const at = (field: Field) => FIELDS[field].map((name) => heads.indexOf(name)).find((i) => i >= 0) ?? -1;
  const column: Record<Field, number> = { title: at("title"), content: at("content"), tags: at("tags"), folder: at("folder"), secret: at("secret") };
  const headed = column.content >= 0;
  // No headings: the order this app writes them in, or a list of commands.
  if (!headed) Object.assign(column, rows[0].length > 1 ? { title: 0, content: 1, tags: 2, folder: -1, secret: 3 } : { title: -1, content: 0, tags: -1, folder: -1, secret: -1 });
  return rows.slice(headed ? 1 : 0).map((row) => {
    const get = (field: Field) => {
      const raw = row[column[field]] ?? "";
      return raw[0] === "'" && FORMULA.test(raw.slice(1)) ? raw.slice(1) : raw;
    };
    return commandFrom(get, isYes(get("secret")));
  });
}

/** The commands in a file's text, and how many entries had no command in them.
 *  Throws a CommandFileError for a file that isn't a list of commands. */
export function readCommands(text: string): { commands: FileCommand[]; left: number } {
  const body = text.replace(/^\uFEFF/, "");
  // A workbook or a photo picked by mistake, not a text.
  if (body.includes("\0")) throw new CommandFileError("unreadable");
  let entries: (FileCommand | null)[];
  if (/^\s*[[{]/.test(body)) {
    let value: unknown;
    try {
      value = JSON.parse(body);
    } catch {
      throw new CommandFileError("unreadable");
    }
    entries = readJson(value);
  } else {
    entries = readCsv(body);
  }
  const commands = entries.filter((c): c is FileCommand => c !== null);
  if (!commands.length) throw new CommandFileError("unreadable");
  if (commands.length > MAX_FILE_COMMANDS) throw new CommandFileError("too_many");
  return { commands, left: entries.length - commands.length };
}

/** What sets a command apart for an import: the same title and text is the same command. */
export const commandId = (c: { title: string; content: string }) => `${c.title}\u0000${c.content}`;

/** The commands that aren't in the Library yet, each once. */
export function newCommands(found: FileCommand[], have: { title: string; content: string }[]): FileCommand[] {
  const seen = new Set(have.map(commandId));
  return found.filter((c) => {
    const id = commandId(c);
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

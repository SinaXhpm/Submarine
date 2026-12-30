import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { ChevronRight, Download, Edit2, Folder, FolderMinus, GripVertical, Palette, Pencil, Lock, MoreVertical, Server, TerminalSquare, Trash2, Upload, X } from "lucide-react";
import { useBackdropClose } from "../ui/backdrop";
import { useConfirm, useFocusTrap, useTextPrompt } from "../ui/confirm";
import { useShowMore } from "../hooks/useShowMore";
import { useIsCompact } from "../hooks/useViewport";
import { tn, useT } from "../i18n";
import { describeScope, parseCommandScope } from "../util/commandScope";
import { splitTags, tagsProblem } from "../util/commandTags";
import { NO_FOLDER, commandFolders, folderKey, folderParts, inFolder, movedTags, parentPath, renamedTags, type CommandFolder } from "../util/commandFolders";
import { CommandFileError, MAX_FILE_COMMANDS, commandsToCsv, commandsToJson, decodeText, newCommands, readCommands, type CommandFormat } from "../util/commandFiles";
import { folderLook, moveFolderLooks, setFolderLook, useFolderLooks } from "../util/commandFolderLooks";
import { nodeIcon } from "../util/nodeIcons";
import { glyphStyle } from "../util/serverLook";
import { LookPopover } from "./LookPicker";
import { IS_MOBILE } from "../util/platform";

// The Library page's commands (#456): their folders, which are their tags
// (util/commandFolders), beside the cards, or above them where there's no room.
// A card's grip drags it onto another folder. Commands go to a file and come
// from one here too (util/commandFiles). The cards are drawn a page at a time:
// a library of 1,500 took a second to open and as long for each letter typed in
// the search.

export interface LibraryCommand {
  id: number;
  title: string;
  content: string;
  scope?: string | null;
  is_secret?: boolean;
  tags?: string | null;
}

interface Props {
  commands: LibraryCommand[];
  /** What is typed in the page's search box. */
  search: string;
  /** The open folder's key (util/commandFolders), NO_FOLDER, or null for every command. The page keeps it, so it is still open after a look at another view. */
  folder: string | null;
  onFolder: (key: string | null) => void;
  /** The folders whose subfolders show. */
  unfolded: ReadonlySet<string>;
  onUnfolded: (keys: ReadonlySet<string>) => void;
  servers: any[];
  serverFolders: any[];
  onEdit: (command: LibraryCommand) => void;
  onDelete: (command: LibraryCommand) => void;
  /** Commands were changed here: read them again, and sync. */
  onChanged: () => Promise<void> | void;
}

const MAX_FILE_BYTES = 20 * 1024 * 1024;
const TOOL_BUTTON = "h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold bg-white/5 border border-white/10 text-zinc-300 hover:text-white hover:bg-white/10 transition-colors flex items-center gap-1.5 shrink-0 disabled:opacity-40 disabled:pointer-events-none";

// `lifted`: the card being dragged. Memoized: a drag and a folder opened redraw none of the others.
const Card = memo(function Card({ command, scope, lifted, onGrab, onEdit, onDelete }: {
  command: LibraryCommand;
  scope: string | null;
  lifted: boolean;
  onGrab?: (e: React.PointerEvent<HTMLElement>, command: LibraryCommand) => void;
  onEdit: (command: LibraryCommand) => void;
  onDelete: (command: LibraryCommand) => void;
}) {
  const t = useT();
  const looks = useFolderLooks();
  return (
    <div data-library-command={command.id} className={`bg-shade-16161a border border-white/5 rounded-2xl p-4 flex flex-col group relative overflow-hidden shadow-inner h-[150px] transition-opacity ${lifted ? "opacity-40" : ""}`}>
      <div className="flex justify-between items-start mb-2">
        <h3 className="text-[16px] font-bold text-primary tracking-tight truncate flex-1 flex items-center gap-1.5">
          {command.is_secret && <Lock size={13} className="text-amber-400 shrink-0" />}
          <span className="truncate">{command.title}</span>
        </h3>
        <div className="flex items-center gap-2 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 sm:group-has-[:focus-visible]:opacity-100 [@media(hover:none)]:!opacity-100 transition-opacity">
          {onGrab && (
            <span onPointerDown={(e) => onGrab(e, command)} title={t("Drag onto a folder")} data-command-grip className="text-zinc-500 hover:text-white transition-colors cursor-grab touch-none">
              <GripVertical size={14} />
            </span>
          )}
          <button aria-label={t("Edit {name}", { name: command.title })} onClick={() => onEdit(command)} className="text-zinc-500 hover:text-white transition-colors"><Edit2 size={14} /></button>
          <button aria-label={t("Delete {name}", { name: command.title })} onClick={() => onDelete(command)} className="text-zinc-500 hover:text-red-500 transition-colors"><Trash2 size={14} /></button>
        </div>
      </div>
      <div className="bg-black/30 rounded-xl p-3 border border-white/5 flex-1 relative group-hover:border-primary/20 transition-colors overflow-hidden">
        <pre className="text-[12px] text-zinc-400 font-mono whitespace-pre-wrap leading-relaxed line-clamp-3">{command.is_secret ? "••••••" : command.content}</pre>
      </div>
      {command.tags && (
        <div className="mt-2 flex flex-wrap gap-1">
          {splitTags(command.tags).map((tag) => {
            const look = folderLook(looks, folderKey(tag));
            const Glyph = nodeIcon(look.icon) ?? Folder;
            return (
              <span key={tag} className="inline-flex items-center gap-1 h-4 px-1.5 max-w-full rounded-full bg-white/5 border border-white/10 text-[9px] font-semibold text-zinc-400">
                <Glyph size={8} className="shrink-0" style={glyphStyle(look.color)} /> <span className="truncate">{tag}</span>
              </span>
            );
          })}
        </div>
      )}
      {scope && (
        <div className="mt-2 flex items-center gap-1.5 text-[11px] text-zinc-400 min-w-0" data-command-scope>
          <Server size={11} className="shrink-0 text-zinc-500" />
          <span className="truncate">{t("For {scope}", { scope })}</span>
        </div>
      )}
    </div>
  );
});

export function LibraryCommands({ commands, search, folder, onFolder, unfolded, onUnfolded, servers, serverFolders, onEdit, onDelete, onChanged }: Props) {
  const t = useT();
  const looks = useFolderLooks();
  const confirm = useConfirm();
  const textPrompt = useTextPrompt();
  // The same two functions for the cards at every draw of the page, which
  // comes with each letter typed in its search box.
  const actions = useRef({ onEdit, onDelete });
  actions.current = { onEdit, onDelete };
  const editCard = useCallback((c: LibraryCommand) => actions.current.onEdit(c), []);
  const deleteCard = useCallback((c: LibraryCommand) => actions.current.onDelete(c), []);
  // No room beside the cards: the folders open above them.
  const compact = useIsCompact();
  const [pickerOpen, setPickerOpen] = useState(false);

  const tree = useMemo(() => commandFolders(commands), [commands]);
  // A folder that is gone (its last command left it, or a sync renamed it) shows every command.
  const here = folder === null || folder === NO_FOLDER || tree.byKey.has(folder) ? folder : null;
  const hereName = here === null ? t("All commands") : here === NO_FOLDER ? t("No folder") : tree.byKey.get(here)!.path.split("/").join(" / ");

  const q = search.trim().toLowerCase();
  const inHere = useMemo(() => (here === null ? commands : commands.filter((c) => inFolder(c.tags, here))), [commands, here]);
  const matches = useMemo(() => {
    const has = (text: string | null | undefined) => (text || "").toLowerCase().includes(q);
    return (list: LibraryCommand[]) => (q ? list.filter((c) => has(c.title) || has(c.content) || has(c.tags)) : list);
  }, [q]);
  const found = useMemo(() => matches(inHere), [matches, inHere]);
  // A search in one folder says when there is more to find in the others.
  const elsewhere = useMemo(() => (q && here !== null ? matches(commands).length - found.length : 0), [q, here, matches, commands, found]);
  const [shown, endRef] = useShowMore(`${here === null ? "all" : `in ${here}`}\n${q}`, found.length);

  // One line about what was just done here, or what went wrong.
  const [notice, setNotice] = useState<{ text: string; bad?: boolean } | null>(null);
  const noticeTimer = useRef<number | undefined>(undefined);
  const say = useCallback((text: string, bad = false) => {
    window.clearTimeout(noticeTimer.current);
    setNotice({ text, bad });
    noticeTimer.current = window.setTimeout(() => setNotice(null), bad ? 12000 : 6000);
  }, []);
  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);

  // ---- folders ----------------------------------------------------------------

  const retag = async (changes: { id: number; tags: string }[]): Promise<boolean> => {
    const wrong = changes.map((c) => tagsProblem(c.tags)).find(Boolean);
    if (wrong) { say(wrong, true); return false; }
    try {
      await invoke("set_commands_tags", { changes });
      await onChanged();
      return true;
    } catch (e) {
      say(t("Couldn't save: {error}", { error: String(e) }), true);
      return false;
    }
  };
  const changeFolder = (from: CommandFolder, to: string) =>
    retag(commands.filter((c) => inFolder(c.tags, from.key)).map((c) => ({ id: c.id, tags: renamedTags(c.tags, from.key, to) })));

  const rename = async (f: CommandFolder) => {
    const typed = await textPrompt({
      title: t("Rename folder"),
      message: t("Use / for a folder inside another, as in WordPress/Plugins."),
      initialValue: f.path,
      okLabel: t("Rename"),
      validate: (v) => (!folderParts(v).length ? t("Type a name.") : v.includes(",") ? t("A folder's name can't have a comma in it.") : null),
    });
    const path = typed === null ? "" : folderParts(typed).join("/");
    if (!path || path === f.path || !(await changeFolder(f, path))) return;
    moveFolderLooks(f.key, path);
    if (here && (here === f.key || here.startsWith(`${f.key}/`))) onFolder(folderKey(path) + here.slice(f.key.length));
  };
  const remove = async (f: CommandFolder) => {
    const up = parentPath(f.path);
    const ok = await confirm({
      title: t("Remove the folder {name}?", { name: f.path }),
      message: tn(f.count, "Its {count} command stays in the Library.", "Its {count} commands stay in the Library."),
      okLabel: t("Remove folder"),
    });
    if (!ok || !(await changeFolder(f, up))) return;
    // Its own look goes with it; a folder that was inside it keeps its look
    // where it lands (under the folder above, or at the top level).
    setFolderLook(f.key, {});
    moveFolderLooks(f.key, up);
    if (here && (here === f.key || here.startsWith(`${f.key}/`))) onFolder(up ? folderKey(up) : null);
  };
  const toggle = (key: string) => {
    const next = new Set(unfolded);
    if (!next.delete(key)) next.add(key);
    onUnfolded(next);
  };

  const [menu, setMenu] = useState<{ folder: CommandFolder; x: number; y: number; from: HTMLElement } | null>(null);
  // The colour-and-icon panel, opened from a folder's menu and put where the
  // menu was (components/LookPicker). Named apart from a row's own look.
  const [lookPanel, setLookPanel] = useState<{ folder: CommandFolder; x: number; y: number } | null>(null);
  const chooseLook = (f: CommandFolder) => {
    const at = menu && menu.folder.key === f.key ? menu : null;
    // The panel is wider and taller than the menu: keep it in the window.
    setLookPanel({
      folder: f,
      x: Math.max(8, Math.min(at ? at.x : 16, window.innerWidth - 288)),
      y: Math.max(8, Math.min(at ? at.y : 72, window.innerHeight - 272)),
    });
  };
  // A folder gone (its last command left it, here or on another device)
  // takes its panel with it.
  useEffect(() => {
    if (lookPanel && !tree.byKey.has(lookPanel.folder.key)) setLookPanel(null);
  }, [tree, lookPanel]);
  const menuRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!menu) return;
    menuRef.current?.querySelector("button")?.focus();
    const away = (e: Event) => { if (!menuRef.current?.contains(e.target as Node)) setMenu(null); };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); setMenu(null); menu.from.focus(); }
    };
    // Its place was picked for the window as it was: a phone turned or folded
    // since could have it off the screen. By the width, as the keyboard going
    // away changes the height alone.
    const width = window.innerWidth;
    const resized = () => { if (window.innerWidth !== width) setMenu(null); };
    window.addEventListener("resize", resized);
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("wheel", away, true);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("resize", resized);
      window.removeEventListener("pointerdown", away, true);
      window.removeEventListener("wheel", away, true);
      window.removeEventListener("keydown", onKey);
    };
  }, [menu]);
  const openMenu = (e: React.MouseEvent<HTMLElement>, f: CommandFolder) => {
    e.preventDefault();
    const row = (e.currentTarget.closest("[data-command-folder]") ?? e.currentTarget) as HTMLElement;
    const from = row.querySelector<HTMLElement>("[data-folder-options]") ?? row;
    const at = from.getBoundingClientRect();
    setMenu({ folder: f, from, x: Math.min(at.left, window.innerWidth - 190), y: Math.min(at.bottom + 4, window.innerHeight - 92) });
  };

  // ---- drag a card onto a folder ----------------------------------------------

  // Pointer events, as the servers' cards: the window takes files dropped on it,
  // and a page's own drag and drop doesn't work in one that does.
  const [dragged, setDragged] = useState<LibraryCommand | null>(null);
  const [over, setOver] = useState<string | null>(null);
  const ghostRef = useRef<HTMLDivElement | null>(null);
  const treeRef = useRef<HTMLElement | null>(null);
  const dropRef = useRef<(command: LibraryCommand, key: string) => void>(() => {});
  dropRef.current = (command, key) => {
    const tags = movedTags(command.tags, here || null, key === NO_FOLDER ? NO_FOLDER : tree.byKey.get(key)?.path ?? NO_FOLDER);
    if (tags === splitTags(command.tags).join(", ")) return;
    void retag([{ id: command.id, tags }]).then((ok) => {
      if (ok) say(key === NO_FOLDER ? t("{name} is in no folder now.", { name: command.title }) : t("{name} is in {folder} now.", { name: command.title, folder: tree.byKey.get(key)?.path ?? "" }));
    });
  };
  const unfoldRef = useRef<(key: string) => void>(() => {});
  unfoldRef.current = (key) => {
    if (!unfolded.has(key) && tree.byKey.get(key)?.children.length) onUnfolded(new Set(unfolded).add(key));
  };
  const grab = useCallback((e: React.PointerEvent<HTMLElement>, command: LibraryCommand) => {
    if (e.button !== 0) return;
    e.preventDefault();
    let target: string | null = null;
    let hold: number | undefined;
    setDragged(command);
    document.body.style.userSelect = "none";
    const move = (ev: PointerEvent) => {
      const ghost = ghostRef.current;
      if (ghost) ghost.style.transform = `translate(${ev.clientX + 12}px, ${ev.clientY + 8}px)`;
      const box = treeRef.current?.getBoundingClientRect();
      if (box && ev.clientX < box.right) {
        if (ev.clientY < box.top + 28) treeRef.current!.scrollTop -= 14;
        else if (ev.clientY > box.bottom - 28) treeRef.current!.scrollTop += 14;
      }
      const row = document.elementFromPoint(ev.clientX, ev.clientY)?.closest<HTMLElement>("[data-command-folder]");
      const key = row?.dataset.commandFolder ?? null;
      if (key === target) return;
      target = key;
      setOver(key);
      // Held over a folder, it opens, to drop into one inside it.
      window.clearTimeout(hold);
      if (key) hold = window.setTimeout(() => unfoldRef.current(key), 600);
    };
    const end = (ev: PointerEvent | KeyboardEvent) => {
      if (ev instanceof KeyboardEvent) {
        if (ev.key !== "Escape") return;
        ev.preventDefault();
      }
      window.clearTimeout(hold);
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", end);
      window.removeEventListener("pointercancel", end);
      window.removeEventListener("keydown", end, true);
      document.body.style.userSelect = "";
      setDragged(null);
      setOver(null);
      if (ev.type === "pointerup" && target !== null) dropRef.current(command, target);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", end);
    window.addEventListener("pointercancel", end);
    window.addEventListener("keydown", end, true);
  }, []);

  // ---- files --------------------------------------------------------------------

  const fileRef = useRef<HTMLInputElement | null>(null);
  const [exporting, setExporting] = useState(false);
  const importFile = async (file: File) => {
    const name = file.name;
    if (file.size > MAX_FILE_BYTES) { say(t("{file} is too big for a list of commands.", { file: name }), true); return; }
    try {
      const read = readCommands(decodeText(new Uint8Array(await file.arrayBuffer())));
      const fresh = newCommands(read.commands, commands);
      if (!fresh.length) { say(t("Every command in {file} is in the Library already.", { file: name })); return; }
      const twice = read.commands.length - fresh.length;
      const ok = await confirm({
        title: t("Import commands"),
        message: [
          tn(read.commands.length, "{file} has {count} command.", "{file} has {count} commands.", { file: name }),
          ...(twice ? [tn(twice, "{count} is in the Library already, so it is left out.", "{count} are in the Library already, so they are left out.")] : []),
          ...(read.left ? [tn(read.left, "{count} entry has no command in it and is left out.", "{count} entries have no command in them and are left out.")] : []),
          "",
          t("The first ones: {names}", { names: fresh.slice(0, 3).map((c) => `“${c.title}”`).join(", ") }),
        ].join("\n"),
        okLabel: tn(fresh.length, "Import {count} command", "Import {count} commands"),
      });
      if (!ok) return;
      const added = await invoke<number>("import_commands", {
        commands: fresh.map((c) => ({ title: c.title, content: c.content, tags: c.tags || null, is_secret: c.is_secret })),
      });
      await onChanged();
      say(tn(added, "{count} command imported.", "{count} commands imported."));
    } catch (e) {
      say(
        e instanceof CommandFileError && e.reason === "too_many" ? t("{file} has more than {max} commands. Split it into smaller files.", { file: name, max: MAX_FILE_COMMANDS.toLocaleString() })
        : e instanceof CommandFileError ? t("{file} isn't a list of commands Submarine can read. It takes CSV with a column named command, or JSON.", { file: name })
        : String(e).includes("TOO_MANY_TO_SYNC") ? t("With these the profile would be too big to sync: about {max} items at most, deleted ones included. Nothing was imported.", { max: (4500).toLocaleString() })
        : t("Import failed: {error}", { error: String(e) }),
        true,
      );
    }
  };

  const scopeOf = (c: LibraryCommand) => {
    const scope = parseCommandScope(c.scope);
    return scope ? describeScope(scope, servers, serverFolders) : null;
  };

  // ---- drawing --------------------------------------------------------------------

  const open = (key: string | null) => { onFolder(key); setPickerOpen(false); };
  const row = (key: string | null, name: string, count: number, depth: number, f?: CommandFolder) => {
    const at = here === key;
    const isOpen = !!f && unfolded.has(f.key);
    // The folder's own colour and glyph, kept on this device (commandFolderLooks).
    const look = f ? folderLook(looks, f.key) : {};
    const RowGlyph = nodeIcon(look.icon) ?? Folder;
    return (
      <li key={key === null ? "all" : `in ${key}`}>
        <div
          // Every command has no place of its own to drop one on.
          data-command-folder={key ?? undefined}
          onContextMenu={f ? (e) => openMenu(e, f) : undefined}
          style={{ paddingLeft: depth * 14 }}
          className={`group/folder flex items-center h-10 sm:h-8 rounded-lg transition-colors ${
            over !== null && over === key ? "ring-2 ring-inset ring-primary bg-primary/10" : at ? "bg-primary/15 text-primary" : "text-zinc-300 hover:bg-white/5"
          }`}
        >
          {f && f.children.length > 0 ? (
            <button
              type="button"
              aria-expanded={isOpen}
              aria-label={isOpen ? t("Hide the folders in {name}", { name: f.path }) : t("Show the folders in {name}", { name: f.path })}
              onClick={() => toggle(f.key)}
              className="w-6 h-full shrink-0 flex items-center justify-center text-zinc-500 hover:text-white"
            >
              <ChevronRight size={13} className={`transition-transform ${isOpen ? "rotate-90" : ""}`} />
            </button>
          ) : <span className="w-6 shrink-0" />}
          <button
            type="button"
            aria-current={at ? "true" : undefined}
            onClick={() => open(key)}
            className="flex-1 min-w-0 h-full flex items-center gap-2 text-left text-[12.5px] font-medium outline-none focus-visible:underline"
          >
            {key === null ? <TerminalSquare size={13} className="shrink-0 opacity-70" /> : <RowGlyph size={13} className={`shrink-0 ${key === NO_FOLDER ? "opacity-40" : "opacity-70"}`} style={glyphStyle(look.color)} />}
            <span className="truncate" title={f?.path}>{name}</span>
            <span className="ml-auto pl-1 text-[10.5px] tabular-nums text-zinc-500">{count}</span>
          </button>
          {f ? (
            <button
              type="button"
              data-folder-options
              aria-label={t("Actions for {name}", { name: f.path })}
              aria-haspopup="menu"
              onClick={(e) => openMenu(e, f)}
              className="w-7 h-full shrink-0 flex items-center justify-center text-zinc-500 hover:text-white sm:opacity-0 sm:group-hover/folder:opacity-100 focus-visible:opacity-100 [@media(hover:none)]:!opacity-100"
            >
              <MoreVertical size={13} />
            </button>
          ) : <span className="w-7 shrink-0" />}
        </div>
      </li>
    );
  };
  const rows = (list: CommandFolder[], depth: number): React.ReactNode[] =>
    list.flatMap((f) => [row(f.key, f.name, f.count, depth, f), ...(unfolded.has(f.key) ? rows(f.children, depth + 1) : [])]);
  const hasFolders = tree.folders.length > 0;
  const folderList = (
    <ul className="space-y-0.5">
      {row(null, t("All commands"), commands.length, 0)}
      {rows(tree.folders, 0)}
      {(tree.loose > 0 || here === NO_FOLDER) && row(NO_FOLDER, t("No folder"), tree.loose, 0)}
    </ul>
  );

  return (
    <div className="flex gap-6 pb-10">
      {hasFolders && !compact && (
        <nav ref={treeRef} aria-label={t("Folders")} className="w-56 shrink-0 self-start sticky top-0 max-h-[calc(100dvh-7rem)] overflow-y-auto custom-scrollbar pr-1">
          {folderList}
        </nav>
      )}
      <div className="flex-1 min-w-0 space-y-4">
        <div className="flex items-center gap-2 min-w-0">
          {hasFolders && compact ? (
            <button type="button" aria-expanded={pickerOpen} onClick={() => setPickerOpen((v) => !v)} className={`${TOOL_BUTTON} flex-1 min-w-0 shrink`}>
              {(() => {
                const look = here ? folderLook(looks, here) : {};
                const Glyph = nodeIcon(look.icon) ?? Folder;
                return <Glyph size={13} className="shrink-0" style={glyphStyle(look.color)} />;
              })()}
              <span className="truncate">{hereName}</span>
              <span className="text-[10.5px] text-zinc-500">{inHere.length}</span>
              <ChevronRight size={13} className={`ml-auto shrink-0 transition-transform ${pickerOpen ? "rotate-90" : ""}`} />
            </button>
          ) : (
            <h3 className="flex-1 min-w-0 truncate text-[13px] font-semibold text-zinc-300">
              {hereName} <span className="text-zinc-500 font-medium">{inHere.length}</span>
            </h3>
          )}
          <button type="button" onClick={() => fileRef.current?.click()} title={t("Add commands from a CSV or JSON file")} className={TOOL_BUTTON}>
            <Upload size={13} /> {t("Import")}
          </button>
          <button type="button" disabled={commands.length === 0} onClick={() => setExporting(true)} title={t("Save commands to a CSV or JSON file")} className={TOOL_BUTTON}>
            <Download size={13} /> {t("Export")}
          </button>
          {/* A phone's picker greys out what it has no known type for, which a
              CSV file often is: any file can be chosen there. */}
          <input
            ref={fileRef}
            type="file"
            accept={IS_MOBILE ? undefined : ".csv,.json,text/csv,application/json"}
            className="hidden"
            data-commands-file
            onChange={(e) => {
              const file = e.target.files?.[0];
              // The same file can be chosen again.
              e.target.value = "";
              if (file) void importFile(file);
            }}
          />
        </div>
        {hasFolders && compact && pickerOpen && (
          <nav aria-label={t("Folders")} className="max-h-[50dvh] overflow-y-auto custom-scrollbar rounded-xl border border-white/10 bg-shade-121214 p-1.5">{folderList}</nav>
        )}
        {notice && (
          <div role={notice.bad ? "alert" : "status"} className={`flex items-start gap-2 rounded-lg border px-3 py-2 text-[12px] break-words ${notice.bad ? "border-rose-500/30 bg-rose-500/10 text-rose-200" : "border-emerald-500/30 bg-emerald-500/10 text-emerald-200"}`}>
            <span className="flex-1 min-w-0">{notice.text}</span>
            <button type="button" aria-label={t("Dismiss")} onClick={() => setNotice(null)} className="shrink-0 opacity-70 hover:opacity-100"><X size={13} /></button>
          </div>
        )}
        {found.length === 0 ? (
          <div className="py-12 text-center text-zinc-500 text-[14px] italic border border-dashed border-white/10 rounded-2xl">
            {q ? t('No commands match "{query}".', { query: search }) : here === null ? t("No commands yet.") : t("No commands in this folder.")}
          </div>
        ) : (
          <div className={`grid grid-cols-1 md:grid-cols-2 gap-4 ${hasFolders ? "xl:grid-cols-3" : "lg:grid-cols-3"}`}>
            {found.slice(0, shown).map((c) => (
              <Card key={c.id} command={c} scope={scopeOf(c)} lifted={dragged?.id === c.id} onGrab={hasFolders && !compact ? grab : undefined} onEdit={editCard} onDelete={deleteCard} />
            ))}
          </div>
        )}
        <div ref={endRef} aria-hidden />
        {elsewhere > 0 && (
          <button type="button" onClick={() => onFolder(null)} className="text-[12px] text-primary hover:underline">
            {tn(elsewhere, "{count} more in the other folders", "{count} more in the other folders")}
          </button>
        )}
      </div>

      {dragged && createPortal(
        <div ref={ghostRef} style={{ position: "fixed", top: 0, left: 0, transform: "translate(-999px, 0)", pointerEvents: "none", zIndex: 10000 }} className="max-w-[260px] bg-shade-0c0c0e/95 border border-primary/40 rounded-lg px-3 py-1.5 text-[12px] font-semibold text-zinc-100 shadow-2xl flex items-center gap-2">
          <TerminalSquare size={12} className="text-primary shrink-0" /> <span className="truncate">{dragged.title}</span>
        </div>,
        document.body,
      )}
      {menu && createPortal(
        <div ref={menuRef} role="menu" aria-label={t("Actions for {name}", { name: menu.folder.path })} style={{ top: menu.y, left: menu.x }} className="fixed z-[9998] w-44 bg-shade-0c0c0e border border-white/10 rounded-lg shadow-2xl p-1 text-[12px] text-zinc-200">
          {([
            [Pencil, t("Rename…"), rename],
            [Palette, t("Colour and icon…"), chooseLook],
            [FolderMinus, t("Remove folder"), remove],
          ] as const).map(([Icon, label, run]) => (
            <button key={label} type="button" role="menuitem" onClick={() => { setMenu(null); void run(menu.folder); }} className="w-full flex items-center gap-2 h-10 sm:h-8 px-2 rounded hover:bg-white/10 focus:bg-white/10 outline-none text-left">
              <Icon size={13} className="text-zinc-400" /> {label}
            </button>
          ))}
        </div>,
        document.body,
      )}
      {lookPanel && (
        <LookPopover
          key={lookPanel.folder.key}
          name={lookPanel.folder.path}
          at={lookPanel}
          color={folderLook(looks, lookPanel.folder.key).color ?? null}
          icon={folderLook(looks, lookPanel.folder.key).icon ?? null}
          fallback={Folder}
          onColor={(color) => setFolderLook(lookPanel.folder.key, { ...folderLook(looks, lookPanel.folder.key), color })}
          onIcon={(icon) => setFolderLook(lookPanel.folder.key, { ...folderLook(looks, lookPanel.folder.key), icon })}
          onClose={() => setLookPanel(null)}
        />
      )}
      {exporting && (
        <ExportDialog
          commands={commands}
          folder={here === null ? null : { name: hereName, commands: inHere }}
          onClose={() => setExporting(false)}
          onSaved={(where) => { setExporting(false); say(t("Saved to {path}", { path: where })); }}
        />
      )}
    </div>
  );
}

// What goes into the file and which kind it is. Secret commands stay out unless
// they are asked for: the file holds them as plain text.
function ExportDialog({ commands, folder, onClose, onSaved }: {
  commands: LibraryCommand[];
  folder: { name: string; commands: LibraryCommand[] } | null;
  onClose: () => void;
  onSaved: (where: string) => void;
}) {
  const t = useT();
  const panelRef = useRef<HTMLDivElement | null>(null);
  useFocusTrap(1, panelRef);
  const backdrop = useBackdropClose(onClose);
  const [wholeLibrary, setWholeLibrary] = useState(folder === null);
  const [format, setFormat] = useState<CommandFormat>("csv");
  const [withSecrets, setWithSecrets] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); onClose(); } };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const picked = wholeLibrary || !folder ? commands : folder.commands;
  const secrets = picked.filter((c) => c.is_secret).length;
  const going = withSecrets ? picked : picked.filter((c) => !c.is_secret);
  const save = async () => {
    setBusy(true);
    setError("");
    try {
      const where = await invoke<string | null>("save_commands_file", { format, text: format === "json" ? commandsToJson(going) : commandsToCsv(going) });
      if (where) onSaved(where);
    } catch (e) {
      setError(t("Couldn't save: {error}", { error: String(e) }));
    } finally {
      setBusy(false);
    }
  };
  const choice = (on: boolean, pick: () => void, label: string, hint?: string) => (
    <button type="button" role="radio" aria-checked={on} onClick={pick} className={`flex-1 min-w-0 min-h-10 px-3 py-1.5 rounded-lg border text-left transition-colors ${on ? "bg-primary/15 border-primary/40 text-primary" : "bg-white/[0.03] border-white/10 text-zinc-300 hover:text-white"}`}>
      <span className="block truncate text-[12px] font-semibold">{label}</span>
      {hint && <span className="block text-[10.5px] text-zinc-500">{hint}</span>}
    </button>
  );
  return createPortal(
    <div className="fixed inset-0 z-[9997] bg-black/60 backdrop-blur-sm flex items-center justify-center p-4" {...backdrop}>
      <div ref={panelRef} role="dialog" aria-modal="true" aria-labelledby="export-commands-title" onClick={(e) => e.stopPropagation()} className="w-full max-w-[420px] bg-shade-121214 border border-white/10 rounded-xl shadow-2xl p-4 space-y-4 animate-in zoom-in-95 fade-in duration-150">
        <div className="flex items-center justify-between gap-3">
          <h2 id="export-commands-title" className="text-[13px] font-semibold text-zinc-100">{t("Export commands")}</h2>
          <button type="button" aria-label={t("Close")} onClick={onClose} className="p-[14px] -m-[14px] sm:p-0 sm:m-0 text-zinc-500 hover:text-white"><X size={14} /></button>
        </div>
        {folder && (
          <div role="radiogroup" aria-label={t("Which commands")} className="flex gap-2">
            {choice(!wholeLibrary, () => setWholeLibrary(false), folder.name, tn(folder.commands.length, "{count} command", "{count} commands"))}
            {choice(wholeLibrary, () => setWholeLibrary(true), t("All commands"), tn(commands.length, "{count} command", "{count} commands"))}
          </div>
        )}
        <div role="radiogroup" aria-label={t("Format")} className="flex gap-2">
          {choice(format === "csv", () => setFormat("csv"), "CSV", t("For a spreadsheet"))}
          {choice(format === "json", () => setFormat("json"), "JSON", t("For other programs"))}
        </div>
        {secrets > 0 && (
          <label className="flex items-start gap-2.5 text-[12px] text-zinc-300 cursor-pointer">
            <input type="checkbox" checked={withSecrets} onChange={(e) => setWithSecrets(e.target.checked)} className="mt-0.5 accent-[var(--primary-hex)]" />
            <span>
              {tn(secrets, "Include {count} secret command", "Include {count} secret commands")}
              <span className="block text-[11px] text-amber-200/80">{t("Anyone who opens the file can read them.")}</span>
            </span>
          </label>
        )}
        {error && <p role="alert" className="text-[12px] text-rose-300 break-words">{error}</p>}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onClose} className="h-10 sm:h-9 px-4 rounded-lg text-[12px] font-semibold text-zinc-300 hover:text-white bg-white/5 border border-white/10">{t("Cancel")}</button>
          <button type="button" data-default-focus disabled={busy || going.length === 0} onClick={() => void save()} className="h-10 sm:h-9 px-4 rounded-lg text-[12px] font-bold bg-primary text-black disabled:opacity-40">
            {tn(going.length, "Export {count} command…", "Export {count} commands…")}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}

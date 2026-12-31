import { Fragment, useState, useEffect, useMemo, useRef, type ReactNode } from "react";
import { parseCommandScope, scopeMatches, scopeToJson, serverScopeIds } from "../util/commandScope";
import { invoke } from "@tauri-apps/api/core";
import { Play, Plus, RefreshCw, Search, X, Terminal, StickyNote, ClipboardCopy, ChevronDown, ChevronRight, Pencil, Check, Server, Lock, Folder, FileCode2 } from "lucide-react";
import { useConfirm, useVariablesPrompt } from "../ui/confirm";
import { writeToTerminal } from "../util/pasteText";
import { VARIABLE_EXAMPLE, commandVars, fillCommand } from "../util/commandVars";
import { stripHidden } from "../util/hiddenChars";
import SecretTextarea from "./SecretTextarea";
import { splitTags, tagsProblem } from "../util/commandTags";
import { commandFolders, inFolder } from "../util/commandFolders";
import { folderLook, useFolderLooks } from "../util/commandFolderLooks";
import { nodeIcon } from "../util/nodeIcons";
import { glyphStyle } from "../util/serverLook";
import { useShowMore } from "../hooks/useShowMore";
import { serverRowChanged } from "../util/serverJson";
import { useT } from "../i18n";
import { copyText } from "../util/clipboard";
import { ScriptsTab, type ScriptsTabHandle } from "./ScriptsTab";

// Side panel that opens from a terminal session and surfaces *both* the
// user's saved Quick Commands and their Notes, and the SFTP scripts that run
// on this tab (ScriptsTab). Two patterns for editing:
//
//   - Notes are edit-by-default: clicking a row expands it directly into an
//     editable title input + body textarea. No Edit toggle. Save lights up
//     only when the draft diverges from the stored copy, and collapsing the
//     row or switching tabs auto-saves any pending changes so the user
//     can't lose work by clicking away.
//
//   - Commands stay compact by default (one-liner row + action buttons),
//     because they're typically short and a dropped-in textarea per item
//     would bloat the list. An Edit button on each row toggles the same
//     inline editor for that command.
//
// Both kinds get Play (write + CR → execute), Paste (write without CR →
// drop into the prompt for review), and Copy (clipboard) actions. Search
// runs client-side over the active tab's title + body fields.

// `scope`: which servers it's for (util/commandScope), as stored.
// `is_secret`: masked in the list (eye toggle to reveal in the editor);
// `tags`: comma-separated list, for filtering.
interface CommandItem { id: number; title: string; content: string; scope?: string | null; is_secret?: boolean; tags?: string | null; }
interface NoteItem { id: number; title: string; body: string; }
type Tab = "commands" | "notes" | "scripts" | "node";

// Single shared "what's being edited right now" slot. Only one row can be
// editing at a time (notes expand-to-edit, commands toggle-to-edit), so a
// flat tagged union is simpler than two parallel sets of useState fields.
type EditTarget =
  | { kind: "command"; id: number | null; title: string; body: string; is_secret: boolean; tags: string } // id null = a new command being added
  | { kind: "note"; id: number | null; title: string; body: string }; // id null = a new note being added

// Whether the command of a card's Run button is cut short on that card. Measured,
// not counted: a card shows about 30 characters in the narrowest panel and far
// more in a wide one.
const cutOnCard = (button: HTMLElement) => {
  const line = button.closest("[data-command-card]")?.querySelector("pre");
  return !line || line.scrollWidth > line.clientWidth;
};

// `headerActions`: extra title-bar buttons from the session view (full screen),
// shown just before Close. `sessionId`/`connected`: the tab's connection,
// for the Scripts tab (scripts run on it).
export const CmdsPanel = ({ activeTab, onClose, headerActions, serverId, serverName, sessionId, connected = false }: { activeTab: string; onClose: () => void; headerActions?: React.ReactNode; serverId?: number; serverName?: string; sessionId?: string; connected?: boolean }) => {
  const t = useT();
  const confirm = useConfirm();
  const askVariables = useVariablesPrompt();
  const looks = useFolderLooks();
  const [tab, setTab] = useState<Tab>("commands");
  const [commands, setCommands] = useState<CommandItem[]>([]);
  const [notes, setNotes] = useState<NoteItem[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  // Visible filters for the commands list: one folder at a time (a folder is a
  // tag, util/commandFolders; its key), and/or secrets only. Typing a tag in
  // the search box already matches it, but the chips make filtering
  // discoverable without knowing the names.
  const [folder, setFolder] = useState<string | null>(null);
  const [secretsOnly, setSecretsOnly] = useState(false);
  // Scope for a command being added from this panel: this server (the
  // session's server, so it lands under "For this server") or all servers.
  const [newScope, setNewScope] = useState<"this" | "all">("this");
  const [loading, setLoading] = useState(false);
  // This session's server and its folders, by uuid, for the commands that
  // are for some servers only (util/commandScope). Null: not a saved server.
  const [scopeIds, setScopeIds] = useState<{ server: string | null; folders: string[] } | null>(null);

  // Node notes — the per-server free-form notes from AddNodePanel, surfaced
  // here so the user can read/edit them next to commands + notes without
  // bouncing back to the server editor. Source of truth is the same SQLite
  // column (servers.notes) — we fetch via get_servers and save via
  // set_server_notes. `nodeOriginal` mirrors the persisted copy so Save lights
  // up only when the draft diverges (same dirty-check pattern as commands/notes).
  const hasNode = typeof serverId === "number" && serverId > 0;
  const [nodeDraft, setNodeDraft] = useState<string>("");
  const [nodeOriginal, setNodeOriginal] = useState<string>("");
  const [nodeSaving, setNodeSaving] = useState(false);
  const nodeDraftRef = useRef<string>("");
  useEffect(() => { nodeDraftRef.current = nodeDraft; }, [nodeDraft]);

  // The Scripts tab keeps its own list and drafts; this counts them for its tab.
  const hasScripts = !!sessionId;
  const scriptsRef = useRef<ScriptsTabHandle | null>(null);
  const [scriptCount, setScriptCount] = useState(0);

  const [edit, setEdit] = useState<EditTarget | null>(null);
  const [saving, setSaving] = useState(false);
  // Why the last save failed, until the next one.
  const [saveError, setSaveError] = useState<string | null>(null);
  // Ref mirror of the edit slot so the cleanup logic in tab-switch /
  // refresh / unmount can read the latest draft without re-binding the
  // effect on every keystroke.
  const editRef = useRef<EditTarget | null>(null);
  useEffect(() => { editRef.current = edit; }, [edit]);

  // Snapshot of the saved title/body for the row currently being edited.
  // Used to gate the Save button (only enabled when the draft differs) and
  // to know whether an auto-save should fire on collapse.
  const originalForEdit = (target: EditTarget): { title: string; body: string; is_secret?: boolean; tags?: string } | null => {
    if (target.kind === "command") {
      const c = commands.find((x) => x.id === target.id);
      return c ? { title: c.title || "", body: c.content || "", is_secret: !!c.is_secret, tags: c.tags || "" } : null;
    }
    const n = notes.find((x) => x.id === target.id);
    return n ? { title: n.title || "", body: n.body || "" } : null;
  };

  const isDirty = (target: EditTarget | null): boolean => {
    if (!target) return false;
    // A new command or note has no saved original: dirty once a title and
    // a body are both typed (the same bar as the main Library's save
    // validation, so a half-typed draft is never auto-saved into existence).
    if (target.id === null) {
      return target.title.trim() !== "" && target.body.trim() !== "";
    }
    const o = originalForEdit(target);
    if (!o) return false;
    if (o.title !== target.title || o.body !== target.body) return true;
    if (target.kind === "command") return o.is_secret !== target.is_secret || (o.tags || "") !== target.tags;
    return false;
  };

  const fetchAll = async () => {
    setLoading(true);
    try {
      const tasks: Promise<any>[] = [
        invoke<CommandItem[]>("get_commands"),
        invoke<NoteItem[]>("get_notes"),
      ];
      // Pull node notes from get_servers when this Library is scoped to a
      // session. The backend exposes only the bulk list — cheap enough
      // (handful of rows) and avoids a new single-server command.
      // And the folders, for which of the commands are for this server.
      if (hasNode) tasks.push(invoke<any[]>("get_servers"), invoke<any[]>("get_folders"));
      // The Scripts tab shows its own error when it can't load them.
      if (hasScripts) {
        invoke<unknown[]>("get_scripts").then((l) => setScriptCount((l || []).length)).catch((e) => console.error("get_scripts", e));
      }
      const out = await Promise.all(tasks);
      setCommands((out[0] as CommandItem[]) || []);
      setNotes((out[1] as NoteItem[]) || []);
      if (hasNode) {
        const servers = (out[2] as any[]) || [];
        const server = servers.find((s) => s.id === serverId);
        const text: string = server?.notes ?? "";
        setNodeOriginal(text);
        // A draft being typed stays: this also runs on Refresh.
        setNodeDraft((draft) => (draft !== nodeOriginal ? draft : text));
        setScopeIds(server ? serverScopeIds(server, (out[3] as any[]) || []) : null);
      } else {
        setScopeIds(null);
      }
    } catch (e) {
      console.error("Failed to fetch Library data:", e);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => { fetchAll(); }, [serverId]);

  const isNodeDirty = nodeDraft !== nodeOriginal;
  // False when the notes couldn't be saved (the reason is on screen).
  const saveNodeNotes = async () => {
    if (!hasNode || nodeSaving || !isNodeDirty) return true;
    setNodeSaving(true);
    setSaveError(null);
    try {
      await invoke("set_server_notes", { id: serverId, notes: nodeDraft });
      setNodeOriginal(nodeDraft);
      serverRowChanged();
      return true;
    } catch (e) {
      setSaveError(t("Couldn't save the notes: {error}", { error: String(e) }));
      return false;
    } finally {
      setNodeSaving(false);
    }
  };

  // Save the currently editing row (if dirty), without touching the edit
  // state itself — the caller decides whether to collapse afterwards. We
  // accept a target arg so callers that already cleared local state can
  // still pass through their snapshot. False when the save failed: the text
  // goes back into the editor, which may have closed already.
  const flushIfDirty = async (target: EditTarget | null) => {
    if (!target) return true;
    if (!isDirty(target)) return true;
    setSaveError(null);
    try {
      if (target.kind === "command") {
        const isNew = target.id === null;
        await persistCommand(target);
        // A new row has no id until it is reloaded; without this the
        // auto-saved row would stay invisible until the next refresh.
        if (isNew) fetchAll();
      } else {
        const isNew = target.id === null;
        await persistNote(target);
        if (isNew) fetchAll();
      }
      return true;
    } catch (e) {
      setEdit((cur) => cur ?? target);
      setSaveError(t("Couldn't save \"{title}\": {error}", { title: target.title || t("Untitled"), error: String(e) }));
      return false;
    }
  };

  // Everything being typed, saved. False when something couldn't be.
  const flushDrafts = async () => {
    const saved = await flushIfDirty(editRef.current);
    const scriptSaved = (await scriptsRef.current?.flush()) ?? true;
    return (await saveNodeNotes()) && saved && scriptSaved;
  };

  // Close, another tool and closing the tab all unmount this panel, and what
  // is being typed would go with it. From refs, for the latest drafts and
  // lists; X has saved them already. The panel can't show a failure any more,
  // so a dialog does.
  const flushRef = useRef(flushDrafts);
  flushRef.current = flushDrafts;
  const closedRef = useRef(false);
  useEffect(() => () => {
    if (closedRef.current) return;
    void flushRef.current().then((saved) => {
      if (!saved) void confirm({ title: t("Not saved"), message: t("What you were typing in the Library couldn't be saved."), okLabel: t("OK") });
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // Lock asks before the profile closes, while a save can still land
  // (`saveDrafts` in DesktopApp).
  useEffect(() => {
    const onSaveDrafts = (e: Event) => { (e as CustomEvent<Promise<boolean>[]>).detail.push(flushRef.current()); };
    window.addEventListener("submarine-save-drafts", onSaveDrafts);
    return () => window.removeEventListener("submarine-save-drafts", onSaveDrafts);
  }, []);

  // Tab switch: persist whatever's open in the current tab before clearing
  // the editor and search so the next tab starts clean. Also auto-saves
  // pending node-notes draft when leaving the Node tab so the user can't
  // lose work by switching tabs.
  useEffect(() => {
    const snapshot = editRef.current;
    setSearchQuery("");
    setEdit(null);
    flushIfDirty(snapshot);
    if (hasNode && nodeDraftRef.current !== nodeOriginal) {
      void saveNodeNotes();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  const beginEditCommand = (c: CommandItem) => {
    setEdit({ kind: "command", id: c.id, title: c.title || "", body: c.content || "", is_secret: !!c.is_secret, tags: c.tags || "" });
  };
  const beginEditNote = (n: NoteItem) => {
    setEdit({ kind: "note", id: n.id, title: n.title || "", body: n.body || "" });
  };

  // A new draft is added once. Refresh saves a whole draft and leaves it open,
  // and Lock or closing the panel then saves what is open again: an edit can
  // be saved twice, an add would make a second copy. Once added, the draft
  // closes; its row is in the list after the reload.
  const addedDrafts = useRef(new WeakSet<EditTarget>());
  const addOnce = async (target: EditTarget, add: () => Promise<unknown>): Promise<void> => {
    if (addedDrafts.current.has(target)) return;
    addedDrafts.current.add(target);
    try {
      await add();
    } catch (e) {
      addedDrafts.current.delete(target);
      throw e;
    }
    if (editRef.current === target) editRef.current = null;
    setEdit((cur) => (cur === target ? null : cur));
  };

  // Start a new command draft, scoped to this server by default (when the
  // panel has one) so it lands under "For this server" once saved.
  const beginAddCommand = () => {
    setNewScope(scopeIds?.server ? "this" : "all");
    // Into the folder whose chip is on.
    setEdit({ kind: "command", id: null, title: "", body: "", is_secret: false, tags: here?.path ?? "" });
  };

  // Persist one command draft: add when id is null, edit otherwise. For a
  // new command the scope comes from newScope; the new id comes back from
  // a reload (add_command returns no id), so callers reload after an add.
  // Edits keep the review order: the secret flag/tags go through
  // set_command_secret_tags FIRST, and only when they actually changed,
  // so a bad tag stops the save before the title/content are written.
  const persistCommand = async (target: Extract<EditTarget, { kind: "command" }>): Promise<void> => {
    if (target.id === null) {
      // In the user's language, before the backend refuses them in English.
      const problem = tagsProblem(target.tags);
      if (problem) throw problem;
      const scope = newScope === "this" && scopeIds?.server
        ? scopeToJson({ servers: [scopeIds.server], folders: [] })
        : null;
      await addOnce(target, () => invoke("add_command", { title: target.title, content: target.body, scope, isSecret: target.is_secret, tags: target.tags || null }));
      return;
    }
    const o = originalForEdit(target);
    const secretChanged = !o || o.is_secret !== target.is_secret || (o.tags || "") !== target.tags;
    if (secretChanged) {
      // In the user's language, before the backend refuses them in English.
      const problem = tagsProblem(target.tags);
      if (problem) throw problem;
      await invoke("set_command_secret_tags", { id: target.id, isSecret: target.is_secret, tags: target.tags || null });
    }
    await invoke("edit_command", { id: target.id, title: target.title, content: target.body });
    setCommands((prev) => prev.map((c) => c.id === target.id ? { ...c, title: target.title, content: target.body, is_secret: target.is_secret, tags: target.tags } : c));
  };

  // Start a new note draft.
  const beginAddNote = () => {
    setEdit({ kind: "note", id: null, title: "", body: "" });
  };

  // Persist one note draft: add when id is null, edit otherwise. The new
  // id comes back from a reload (add_note returns no id), so callers
  // reload after an add.
  const persistNote = async (target: Extract<EditTarget, { kind: "note" }>): Promise<void> => {
    if (target.id === null) {
      await addOnce(target, () => invoke("add_note", { title: target.title, body: target.body }));
    } else {
      await invoke("edit_note", { id: target.id, title: target.title, body: target.body });
      setNotes((prev) => prev.map((n) => n.id === target.id ? { ...n, title: target.title, body: target.body } : n));
    }
  };

  const cancelEdit = () => {
    setEdit(null);
  };

  // Collapse the currently expanded note (auto-saves on the way out). Used
  // when the user clicks the chevron-area of an expanded note to retract it.
  const collapseEditedNote = async () => {
    const snapshot = editRef.current;
    setEdit(null);
    await flushIfDirty(snapshot);
  };

  const saveEdit = async () => {
    if (!edit || saving) return;
    setSaving(true);
    setSaveError(null);
    try {
      const isNew = edit.id === null;
      if (edit.kind === "command") {
        await persistCommand(edit);
      } else {
        await persistNote(edit);
      }
      // Something was just created: clear the search and filters so it
      // is visible in the list instead of hidden behind them.
      if (isNew) { setSearchQuery(""); setFolder(null); setSecretsOnly(false); }
      setEdit(null);
      fetchAll();
    } catch (e) {
      setSaveError(t("Couldn't save: {error}", { error: String(e) }));
    } finally {
      setSaving(false);
    }
  };

  // Put `text` in the active terminal as a paste (util/pasteText).
  // `execute=true` presses Enter after it so the shell runs it; false leaves
  // the cursor at the end so the user can review / edit before pressing Enter
  // themselves. A card shows only the start of a command: `cut` says its line
  // was cut short there. `secret` hides the content in the confirm dialog
  // (revealable there) and always asks before a run — and a secret has no
  // Paste button, Run only.
  const toTerminal = (text: string, execute: boolean, cut = false, secret = false) =>
    void writeToTerminal({ terminalId: activeTab, text, enter: execute, cut, confirm, secret });

  // Run or Paste of a command. One with variables (util/commandVars) asks for
  // their values first and shows the whole line with them in it, so it no
  // longer counts as cut short. More than one line, a long run of blanks and
  // a secret are still asked about after that, as for any command. The hidden
  // characters go first, as they do on the way to the terminal: one inside a
  // variable would keep it from being seen as one here.
  const sendCommand = async (c: CommandItem, execute: boolean, cut = false) => {
    const secret = !!c.is_secret;
    const text = stripHidden(c.content);
    const vars = commandVars(text);
    if (vars.length === 0) { toTerminal(c.content, execute, cut, secret); return; }
    const values = await askVariables({
      title: t("Values for \"{title}\"", { title: c.title || t("Untitled") }),
      vars,
      preview: secret ? null : (v) => stripHidden(fillCommand(text, v)),
      okLabel: execute ? t("Run") : t("Paste"),
    });
    if (values) toTerminal(fillCommand(text, values), execute, false, secret);
  };

  const copyToClipboard = async (text: string) => {
    try { await copyText(text); }
    catch (e) { console.error("Clipboard write failed:", e); }
  };

  const q = searchQuery.toLowerCase();
  // The folders for the filter chips below: the open one after the ones it is
  // in, then the ones inside it. One that is gone (its tag was renamed away)
  // filters nothing, and neither does "Secrets" without a secret left: an empty
  // list would have no way back.
  const tree = useMemo(() => commandFolders(commands), [commands]);
  const here = folder !== null && tree.byKey.has(folder) ? tree.byKey.get(folder)! : null;
  const chain = here ? here.key.split("/").map((_, i, parts) => tree.byKey.get(parts.slice(0, i + 1).join("/"))!) : [];
  const inside = here ? here.children : tree.folders;
  const hasSecrets = commands.some((c) => !!c.is_secret);
  const onlySecrets = secretsOnly && hasSecrets;
  // Commands for this server first (#22), then those for every server; the
  // ones for other servers aren't shown. A session that isn't a saved server
  // (quick connect) shows those for every server.
  const matching = commands.filter((c) => {
    const matchesQuery = c.title.toLowerCase().includes(q) || c.content.toLowerCase().includes(q) || (c.tags || "").toLowerCase().includes(q);
    const matchesFolder = !here || inFolder(c.tags, here.key);
    const matchesSecret = !onlySecrets || !!c.is_secret;
    return matchesQuery && matchesFolder && matchesSecret;
  });
  const forThisServer = matching.filter((c) => {
    const s = parseCommandScope(c.scope);
    return !!s && !!scopeIds && scopeMatches(s, scopeIds);
  });
  const filteredCommands = [...forThisServer, ...matching.filter((c) => !parseCommandScope(c.scope))];
  const [commandsShown, commandsEndRef] = useShowMore(`${here?.key ?? ""}\n${onlySecrets}\n${q}`, filteredCommands.length);
  const headingAt = (i: number) =>
    forThisServer.length === 0 ? null : i === 0 ? t("For this server") : i === forThisServer.length ? t("All servers") : null;
  const filteredNotes = notes.filter(
    (n) => (n.title || "").toLowerCase().includes(q) || (n.body || "").toLowerCase().includes(q)
  );

  const tabLabel = tab === "commands" ? t("Commands") : tab === "notes" ? t("Notes") : tab === "scripts" ? t("Scripts") : t("Node");
  // The command editor, shared by editing a card and adding a new one.
  // `isNew` adds the scope picker (this server vs all servers), starts
  // a secret readable so the user can see what they type, and labels
  // the save button Add. Edits keep the stored scope and start masked.
  const renderCommandEditor = (target: Extract<EditTarget, { kind: "command" }>, isNew: boolean) => (
    <div className="p-3 space-y-2">
      <input
        type="text"
        value={target.title}
        onChange={(e) => setEdit({ ...target, title: e.target.value })}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === "Escape") { e.preventDefault(); cancelEdit(); }
        }}
        placeholder={t("Title")}
        className="w-full h-7 px-2 bg-black/40 border border-white/10 rounded text-[11px] text-white placeholder-zinc-600 focus:outline-none focus:border-primary/50"
        autoFocus
      />
      {target.is_secret ? (
        <SecretTextarea
          value={target.body}
          onChange={(v) => setEdit({ ...target, body: v })}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (e.key === "Escape") { e.preventDefault(); cancelEdit(); }
            if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); saveEdit(); }
          }}
          placeholder={t("Secret command — it runs in the shell and stays in its history")}
          rows={5}
          defaultShow={isNew}
          className="w-full p-2 bg-black/40 border border-white/10 rounded font-mono text-[11px] text-zinc-200 placeholder-zinc-600 leading-relaxed resize-y focus:outline-none focus:border-primary/50 custom-scrollbar"
        />
      ) : (
        <textarea
          value={target.body}
          onChange={(e) => setEdit({ ...target, body: e.target.value })}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing || e.keyCode === 229) return;
            if (e.key === "Escape") { e.preventDefault(); cancelEdit(); }
            if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); saveEdit(); }
          }}
          placeholder={t("Command body — runnable in shell")}
          rows={5}
          className="w-full p-2 bg-black/40 border border-white/10 rounded font-mono text-[11px] text-zinc-200 placeholder-zinc-600 leading-relaxed resize-y focus:outline-none focus:border-primary/50 custom-scrollbar"
        />
      )}
      <p className="text-[10px] text-zinc-500 leading-snug">{t("{example} asks for a value when you run or paste the command. The text after the colon is the default and can be left out.", { example: VARIABLE_EXAMPLE })}</p>
      <div className="flex items-center gap-2">
        {/* A toggle: its name stays "Secret", and aria-pressed says
            whether it is on (a label that turned into "Standard" left it
            unclear what a press would do). */}
        <button
          type="button"
          aria-pressed={target.is_secret}
          onClick={() => setEdit({ ...target, is_secret: !target.is_secret })}
          className={`flex items-center gap-1.5 h-10 sm:h-7 px-2.5 rounded-lg border text-[10px] font-bold transition-all ${target.is_secret ? "bg-amber-500/10 text-amber-300 border-amber-500/30" : "bg-white/[0.04] text-zinc-400 border-white/10 hover:text-white"}`}
          title={t("Secret commands are masked in the list")}
        >
          <Lock size={11} /> {t("Secret")}
        </button>
        <input
          type="text"
          value={target.tags}
          onChange={(e) => setEdit({ ...target, tags: e.target.value })}
          placeholder={t("Tags (comma separated)")}
          title={t("Each tag is a folder in the Library. Use / for a folder inside another: WordPress/Plugins")}
          className="flex-1 min-w-0 h-10 sm:h-7 px-2 bg-black/40 border border-white/10 rounded text-[11px] text-white placeholder-zinc-600 focus:outline-none focus:border-primary/50"
        />
      </div>
      {isNew && scopeIds?.server && (
        <div className="flex items-center gap-2">
          <span className="text-[10px] font-bold text-zinc-500 shrink-0">{t("For")}</span>
          <button
            type="button"
            onClick={() => setNewScope("this")}
            className={`h-10 sm:h-7 px-2.5 rounded-lg border text-[10px] font-bold transition-all ${newScope === "this" ? "bg-primary/15 text-primary border-primary/40" : "bg-white/[0.04] text-zinc-400 border-white/10 hover:text-white"}`}
          >
            {serverName || t("This server")}
          </button>
          <button
            type="button"
            onClick={() => setNewScope("all")}
            className={`h-10 sm:h-7 px-2.5 rounded-lg border text-[10px] font-bold transition-all ${newScope === "all" ? "bg-primary/15 text-primary border-primary/40" : "bg-white/[0.04] text-zinc-400 border-white/10 hover:text-white"}`}
          >
            {t("All servers")}
          </button>
        </div>
      )}
      <div className="flex gap-1.5">
        <button
          onClick={cancelEdit}
          disabled={saving}
          className="flex-1 h-7 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-50"
        >
          <X size={11} /> {t("Cancel")}
        </button>
        <button
          onClick={saveEdit}
          disabled={saving || !isDirty(target)}
          data-unsaved={isDirty(target) || undefined}
          className="flex-1 h-7 rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 hover:border-primary flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
          title={isNew ? t("Add command") : t("Save (Ctrl+Enter)")}
        >
          {saving ? <RefreshCw size={11} className="animate-spin" /> : <Check size={11} />} {isNew ? t("Add") : t("Save")}
        </button>
      </div>
    </div>
  );

  // The note editor, shared by expanding a note and adding a new one.
  // `isNew` adds a Cancel button (an existing note collapses to save)
  // and labels the save button Add.
  const renderNoteEditor = (target: Extract<EditTarget, { kind: "note" }>, isNew: boolean) => (
    <div className="px-3 pb-3 space-y-2">
      <input
        type="text"
        value={target.title}
        onChange={(e) => setEdit({ ...target, title: e.target.value })}
        placeholder={t("Title")}
        className="w-full h-7 px-2 bg-black/40 border border-white/10 rounded text-[11px] text-white placeholder-zinc-600 focus:outline-none focus:border-primary/50"
      />
      <textarea
        value={target.body}
        onChange={(e) => setEdit({ ...target, body: e.target.value })}
        onKeyDown={(e) => {
          if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); saveEdit(); }
        }}
        placeholder={t("Note body — markdown, paths, snippets…")}
        rows={6}
        className="w-full p-2 bg-black/40 border border-white/10 rounded font-sans text-[11px] text-zinc-200 placeholder-zinc-600 leading-relaxed resize-y focus:outline-none focus:border-primary/50 custom-scrollbar"
        autoFocus
      />
      <div className="flex gap-1.5 flex-wrap">
        {isNew && (
        <button
          onClick={cancelEdit}
          disabled={saving}
          className="flex-1 h-7 min-w-[64px] rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-50"
        >
          <X size={11} /> {t("Cancel")}
        </button>
        )}
        <button
          onClick={() => copyToClipboard(target.body || "")}
          className="flex-1 h-7 min-w-[64px] rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all"
          title={t("Copy current body to clipboard")}
        >
          <ClipboardCopy size={11} /> {t("Copy")}
        </button>
        <button
          onClick={() => toTerminal(target.body || "", false)}
          className="flex-1 h-7 min-w-[64px] rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all"
          title={t("Paste body into active terminal (no Enter)")}
        >
          <Play size={11} fill="currentColor" /> {t("Paste")}
        </button>
        <button
          onClick={saveEdit}
          disabled={saving || !isDirty(target)}
          data-unsaved={isDirty(target) || undefined}
          className="flex-1 h-7 min-w-[64px] rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 hover:border-primary flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
          title={isNew ? t("Add note") : (isDirty(target) ? t("Save changes (Ctrl+Enter)") : t("No unsaved changes"))}
        >
          {saving ? <RefreshCw size={11} className="animate-spin" /> : <Check size={11} />} {isNew ? t("Add") : t("Save")}
        </button>
      </div>
    </div>
  );

  const TabIcon = tab === "commands" ? Terminal : tab === "notes" ? StickyNote : tab === "scripts" ? FileCode2 : Server;
  const tabCount = 2 + (hasScripts ? 1 : 0) + (hasNode ? 1 : 0);
  // Four tabs don't fit the narrowest panel (240 px) with their icons in every
  // language: then they go without icons, a little smaller, each as wide as
  // its words. A name that still doesn't fit ends in "…", full on hover.
  const four = tabCount === 4;
  const tabButton = (id: Tab, Icon: typeof Terminal, label: string, extra: ReactNode) => (
    <button
      onClick={() => setTab(id)}
      title={four ? label : undefined}
      className={`h-9 flex items-center justify-center font-semibold transition-all ${four ? "flex-auto min-w-0 px-1 gap-1 text-[11px]" : "gap-1.5 text-[12px]"} ${
        tab === id
          ? "text-primary bg-primary/5 border-b border-primary"
          : "text-zinc-500 hover:text-zinc-200 hover:bg-white/[0.03] border-b border-transparent"
      }`}
    >
      {!four && <Icon size={12} />}
      <span className={four ? "truncate" : undefined}>{label}</span>
      {extra}
    </button>
  );

  return (
    <div className="flex-1 flex flex-col h-full overflow-hidden bg-shade-09090b">
      {/* Title Bar */}
      <div className="h-12 px-4 shrink-0 flex items-center justify-between border-b border-white/5 bg-white/5">
        <div className="flex items-center gap-2 min-w-0">
          <TabIcon size={14} className="text-primary shrink-0" />
          <span className="text-[11px] font-semibold text-zinc-300 truncate">
            {tab === "node" && serverName ? t("Library · {tab} · {server}", { tab: tabLabel, server: serverName }) : t("Library · {tab}", { tab: tabLabel })}
          </span>
        </div>
        <div className="flex items-center gap-2 shrink-0">
          {/* Add a command (or secret) or a note from this session,
              without going back to the main Library. Saves any open
              draft first. */}
          {(tab === "commands" || tab === "notes" || tab === "scripts") && (
            <button
              onClick={async () => {
                if (!(await flushDrafts())) return;
                if (tab === "commands") beginAddCommand();
                else if (tab === "notes") beginAddNote();
                else await scriptsRef.current?.beginAdd();
              }}
              disabled={loading}
              className="p-1.5 rounded-lg text-zinc-500 hover:text-white hover:bg-white/5 transition-all disabled:opacity-50"
              title={tab === "commands" ? t("Add command") : tab === "notes" ? t("Add note") : t("Add script")}
              aria-label={tab === "commands" ? t("Add command") : tab === "notes" ? t("Add note") : t("Add script")}
            >
              <Plus size={14} />
            </button>
          )}
          <button
            onClick={async () => { await flushDrafts(); fetchAll(); if (tab === "scripts") await scriptsRef.current?.refresh(); }}
            disabled={loading}
            className="p-1.5 rounded-lg text-zinc-500 hover:text-white hover:bg-white/5 transition-all disabled:opacity-50"
            title={t("Refresh list")}
          >
            <RefreshCw size={14} className={loading ? "animate-spin" : ""} />
          </button>
          {headerActions}
          <button
            onClick={async () => {
              // A failed save keeps the panel open, with the text and the reason.
              if (await flushDrafts()) { closedRef.current = true; onClose(); }
            }}
            className="p-1.5 rounded-lg text-zinc-500 hover:text-white hover:bg-white/5 transition-all"
            title={t("Close panel")}
          >
            <X size={14} />
          </button>
        </div>
      </div>

      {/* Tabs — Commands and Notes, Scripts when the panel has a tab's
          connection to run them on, and Node when a saved server is in
          scope. */}
      <div className={`${four ? "flex" : tabCount === 3 ? "grid grid-cols-3" : "grid grid-cols-2"} shrink-0 border-b border-white/5 bg-black/20`}>
        {tabButton("commands", Terminal, t("Commands"), <span className="shrink-0 text-[9px] opacity-60">{commands.length}</span>)}
        {tabButton("notes", StickyNote, t("Notes"), <span className="shrink-0 text-[9px] opacity-60">{notes.length}</span>)}
        {hasScripts && tabButton("scripts", FileCode2, t("Scripts"), <span className="shrink-0 text-[9px] opacity-60">{scriptCount}</span>)}
        {hasNode && tabButton("node", Server, t("Node"), isNodeDirty && <span className="shrink-0 text-[9px] text-amber-400">●</span>)}
      </div>

      {saveError && (
        <div role="alert" className="shrink-0 px-3 py-1.5 border-b border-white/5 bg-rose-500/10 text-[10.5px] text-rose-300 break-words">
          {saveError}
        </div>
      )}

      {/* Search Input — only on list-shaped tabs; the Node tab is a single
          editor so search would have nothing to filter. */}
      {tab !== "node" && (
        <div className="p-3 shrink-0 border-b border-white/5 bg-black/20">
          <div className="relative">
            <Search size={14} className="absolute left-3 top-1/2 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              placeholder={tab === "commands" ? t("Search commands (title, body, tags)...") : tab === "scripts" ? t("Search scripts (title + body)...") : t("Search notes (title + body)...")}
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              className="w-full h-8 pl-9 pr-3 bg-white/5 border border-white/5 rounded-lg text-xs text-white placeholder-zinc-500 focus:outline-none focus:border-primary/50 focus:bg-white/10 transition-all"
            />
          </div>
          {/* Filter chips — commands tab only. "All" clears both filters;
              "Secrets" shows only secret commands; a folder's chip shows only
              the commands in it, and then the folders inside it have chips
              too. A click on the open one goes back up. The two filters
              combine (a secret in a folder shows under both). */}
          {tab === "commands" && (tree.folders.length > 0 || hasSecrets) && (
            <div className="flex gap-1.5 mt-2 overflow-x-auto no-scrollbar" data-command-folders>
              <button
                type="button"
                aria-pressed={!here && !onlySecrets}
                onClick={() => { setFolder(null); setSecretsOnly(false); }}
                className={`shrink-0 h-6 px-2.5 rounded-full border text-[10px] font-bold transition-all ${!here && !onlySecrets ? "bg-primary/15 text-primary border-primary/40" : "bg-white/5 border-white/10 text-zinc-400 hover:text-white"}`}
              >
                {t("All")}
              </button>
              {hasSecrets && (
                <button
                  type="button"
                  aria-pressed={onlySecrets}
                  onClick={() => setSecretsOnly(!onlySecrets)}
                  className={`shrink-0 h-6 px-2.5 rounded-full border text-[10px] font-bold transition-all flex items-center gap-1 ${onlySecrets ? "bg-amber-500/15 text-amber-300 border-amber-500/40" : "bg-white/5 border-white/10 text-zinc-400 hover:text-white"}`}
                >
                  <Lock size={10} /> {t("Secrets")}
                </button>
              )}
              {[...chain, ...inside].map((f, i) => {
                const open = i < chain.length;
                // The folder's own colour and glyph, as the Library page shows them.
                const look = folderLook(looks, f.key);
                const Glyph = nodeIcon(look.icon) ?? Folder;
                return (
                  <button
                    key={f.key}
                    type="button"
                    title={f.path}
                    aria-pressed={open}
                    onClick={() => setFolder(f !== here ? f.key : chain[chain.length - 2]?.key ?? null)}
                    className={`shrink-0 h-6 px-2.5 rounded-full border text-[10px] font-bold transition-all flex items-center gap-1 ${open ? "bg-primary/15 text-primary border-primary/40" : "bg-white/5 border-white/10 text-zinc-400 hover:text-white"}`}
                  >
                    <Glyph size={10} style={open ? undefined : glyphStyle(look.color)} /> {f.name} <span className="font-medium opacity-60">{f.count}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* List */}
      <div className="flex-1 overflow-y-auto p-3 space-y-2 no-scrollbar">
        {tab === "scripts" && sessionId ? (
          <ScriptsTab ref={scriptsRef} sessionId={sessionId} connected={connected} search={searchQuery} onList={(l) => setScriptCount(l.length)} />
        ) : loading ? (
          <div className="flex flex-col items-center justify-center py-12 text-zinc-500 gap-2">
            <RefreshCw size={24} className="animate-spin text-primary opacity-60" />
            <span className="text-[11px]">{tab === "commands" ? t("Loading commands...") : tab === "notes" ? t("Loading notes...") : t("Loading node...")}</span>
          </div>
        ) : tab === "node" ? (
          <div className="flex flex-col h-full gap-2">
            <div className="flex items-center justify-between gap-2 shrink-0">
              <div className="flex items-center gap-2 min-w-0">
                <Server size={12} className="text-primary shrink-0" />
                <span className="text-[11px] font-bold text-zinc-200 truncate">{serverName || t("Node #{id}", { id: String(serverId) })}</span>
              </div>
              <button
                onClick={() => copyToClipboard(nodeDraft || "")}
                disabled={!nodeDraft}
                className="h-7 px-2 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
                title={t("Copy current draft to clipboard")}
              >
                <ClipboardCopy size={11} /> {t("Copy")}
              </button>
            </div>
            <textarea
              value={nodeDraft}
              onChange={(e) => setNodeDraft(e.target.value)}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); void saveNodeNotes(); }
              }}
              placeholder={t("Notes for this node — paths, credentials hints, runbook steps…\nSaved on tab switch or Ctrl+Enter.")}
              className="flex-1 w-full p-3 bg-black/40 border border-white/10 rounded-lg font-sans text-[12px] text-zinc-200 placeholder-zinc-600 leading-relaxed resize-none focus:outline-none focus:border-primary/50 custom-scrollbar"
            />
            <div className="flex gap-1.5 shrink-0">
              <button
                onClick={() => setNodeDraft(nodeOriginal)}
                disabled={nodeSaving || !isNodeDirty}
                className="flex-1 h-8 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
                title={t("Revert to last saved version")}
              >
                <X size={11} /> {t("Revert")}
              </button>
              <button
                onClick={() => void saveNodeNotes()}
                disabled={nodeSaving || !isNodeDirty}
                className="flex-1 h-8 rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 hover:border-primary flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
                title={t("Save (Ctrl+Enter, auto-saves on tab switch)")}
              >
                {nodeSaving ? <RefreshCw size={11} className="animate-spin" /> : <Check size={11} />} {t("Save")}
              </button>
            </div>
          </div>
        ) : tab === "commands" ? (
          <>
            {edit?.kind === "command" && edit.id === null && (
              <div className="group relative rounded-lg border border-white/5 bg-white/[0.02] hover:bg-white/[0.04] hover:border-white/10 transition-all">
                {renderCommandEditor(edit, true)}
              </div>
            )}
            {filteredCommands.length > 0 ? (
            filteredCommands.slice(0, commandsShown).map((c, i) => {
              // Narrowed to the command being edited (or null): the editor
              // reads is_secret/tags, which only the command variant has.
              const cmdEdit = edit?.kind === "command" && edit.id === c.id ? edit : null;
              const heading = headingAt(i);
              return (
                <Fragment key={c.id}>
                {heading && (
                  <div className="px-1 pt-1 text-[11px] font-semibold text-zinc-500" data-command-group>
                    {heading}
                  </div>
                )}
                <div
                  className="group relative rounded-lg border border-white/5 bg-white/[0.02] hover:bg-white/[0.04] hover:border-white/10 transition-all"
                >
                  {cmdEdit ? renderCommandEditor(cmdEdit, false) : (
                    <div className="p-3" data-command-card>
                      <div className="flex items-start justify-between gap-3">
                        <div className="flex-1 min-w-0">
                          <h4 className="text-xs font-bold text-zinc-200 truncate group-hover:text-primary transition-colors flex items-center gap-1.5">
                            {c.is_secret && <Lock size={11} className="text-amber-400 shrink-0" />}
                            <span className="truncate">{c.title}</span>
                          </h4>
                          <pre
                            className="mt-1.5 p-1.5 px-2 bg-black/40 rounded border border-white/5 font-mono text-[10px] text-zinc-400 truncate whitespace-nowrap overflow-hidden"
                            title={c.is_secret ? t("Secret command — its content is hidden.") : c.content}
                          >
                            {c.is_secret ? "••••••" : <>{c.content.split('\n')[0] || ""}{c.content.split('\n').length > 1 ? " ..." : ""}</>}
                          </pre>
                          {c.tags && (
                            <div className="mt-1.5 flex flex-wrap gap-1">
                              {splitTags(c.tags).map((tag) => (
                                <span key={tag} className="inline-flex items-center gap-0.5 h-4 px-1.5 rounded-full bg-white/5 border border-white/10 text-[9px] font-semibold text-zinc-400">
                                  <Folder size={8} /> {tag}
                                </span>
                              ))}
                            </div>
                          )}
                        </div>
                      </div>
                      <div className="flex gap-1.5 mt-2">
                        <button
                          onClick={(e) => void sendCommand(c, true, cutOnCard(e.currentTarget))}
                          className="flex-1 h-7 rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 hover:border-primary flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all"
                          title={t("Run in active terminal (writes + Enter)")}
                        >
                          <Play size={11} fill="currentColor" /> {t("Run")}
                        </button>
                        {!c.is_secret && (
                          <button
                            onClick={() => void sendCommand(c, false)}
                            className="flex-1 h-7 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all"
                            title={t("Paste into active terminal (no Enter)")}
                          >
                            <ClipboardCopy size={11} /> {t("Paste")}
                          </button>
                        )}
                        <button
                          onClick={async () => {
                            // The command being typed is saved first; if that
                            // fails, its editor stays open.
                            if (await flushIfDirty(editRef.current)) beginEditCommand(c);
                          }}
                          className="flex-1 h-7 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all"
                          title={t("Edit command inline")}
                        >
                          <Pencil size={11} /> {t("Edit")}
                        </button>
                      </div>
                    </div>
                  )}
                </div>
                </Fragment>
              );
            })
          ) : edit?.kind === "command" && edit.id === null ? null : (
            <div className="flex flex-col items-center justify-center py-16 text-zinc-600 text-center px-4">
              <Terminal size={32} className="opacity-20 mb-2" />
              <span className="text-xs font-bold text-zinc-500">{t("No commands found")}</span>
              <p className="text-[10px] mt-1 text-zinc-600 max-w-[200px]">
                {searchQuery || here || onlySecrets ? t("No matches for your search or filters.") : t("Save commands in the main app to surface them here.")}
              </p>
            </div>
            )}
            <div ref={commandsEndRef} aria-hidden />
          </>
        ) : (
          <>
            {edit?.kind === "note" && edit.id === null && (
              <div className="group relative rounded-lg border border-white/5 bg-white/[0.02] hover:bg-white/[0.04] hover:border-white/10 transition-all">
                <div className="pt-3">{renderNoteEditor(edit, true)}</div>
              </div>
            )}
            {filteredNotes.length > 0 ? (
          filteredNotes.map((n) => {
            const expanded = edit?.kind === "note" && edit.id === n.id;
            return (
              <div
                key={n.id}
                className="group relative rounded-lg border border-white/5 bg-white/[0.02] hover:bg-white/[0.04] hover:border-white/10 transition-all"
              >
                <button
                  onClick={async () => {
                    if (expanded) {
                      // Click on row again → collapse + auto-save.
                      collapseEditedNote();
                    } else if (await flushIfDirty(editRef.current)) {
                      // Switching from one note to another also auto-saves;
                      // if that fails the editor stays on the unsaved note.
                      beginEditNote(n);
                    }
                  }}
                  className="w-full flex items-start gap-2 px-3 pt-3 pb-2 text-left"
                >
                  <span className="mt-0.5 text-zinc-500 group-hover:text-zinc-300 shrink-0">
                    {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                  </span>
                  <div className="flex-1 min-w-0">
                    <h4 className="text-xs font-bold text-zinc-200 truncate group-hover:text-primary transition-colors">
                      {(expanded ? edit.title : n.title) || t("Untitled")}
                    </h4>
                    {!expanded && (
                      <p className="mt-1 text-[10px] text-zinc-500 truncate">
                        {(n.body || "").split('\n')[0] || <span className="italic">{t("(empty)")}</span>}
                      </p>
                    )}
                  </div>
                </button>

                {expanded && renderNoteEditor(edit, false)}
              </div>
            );
          })
        ) : edit?.kind === "note" && edit.id === null ? null : (
          <div className="flex flex-col items-center justify-center py-16 text-zinc-600 text-center px-4">
            <StickyNote size={32} className="opacity-20 mb-2" />
            <span className="text-xs font-bold text-zinc-500">{t("No notes found")}</span>
            <p className="text-[10px] mt-1 text-zinc-600 max-w-[200px]">
              {searchQuery ? t("No matches for your search query.") : t("Add notes from the Notes tab to surface them here.")}
            </p>
          </div>
        )}
          </>
        )}
      </div>
    </div>
  );
};

import { forwardRef, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, Check, ChevronDown, ChevronRight, FileCode2, HelpCircle, Play, Plus, RefreshCw, Search, ShieldAlert, Square, Trash2, X } from "lucide-react";
import { useConfirm, useFocusTrap } from "../ui/confirm";
import { tk, tn, useT } from "../i18n";
import { inspect, segments } from "../util/hiddenChars";
import { ExactSegments } from "./ai/ExactText";
import { clearScriptRun, parseScript, runScript, stopScript, useScriptRun, type ScriptLogKind, type ScriptRunView } from "../util/sftpScript";

// The Scripts tab of a server tab's Library panel (#45), and the Scripts panel
// of an FTP tab: the profile's scripts, each run on this tab's connection
// (util/sftpScript), with the log of the last run. Editing works as for notes:
// a click opens a script, and what is typed is saved when it closes. A script
// someone else added or changed in a shared profile, or that came in an
// imported profile file, runs only once this device's user has read and
// allowed it (approvals.rs, held_scripts).

export type ScriptItem = { id: number; title: string; body: string; keep_going: boolean; held?: boolean; edited_by?: string | null };
type Draft = { id: number | null; title: string; body: string; keep_going: boolean };
export type ScriptsTabHandle = {
  /** Opens a new script, after saving the one being typed. */
  beginAdd: () => Promise<void>;
  /** Saves what is being typed; false when it couldn't be. */
  flush: () => Promise<boolean>;
  refresh: () => Promise<void>;
};

// What a script can do, by example (commands and names are the same in every
// language).
const SCRIPT_HELP: [string, string][] = [
  ["cd /var/www", tk("Go to a folder on the server. cd alone goes to the home folder.")],
  ["lcd backups", tk("Go to a folder on this device.")],
  ["pwd · lpwd", tk("Show the folder the script is in, on the server and on this device.")],
  ["ls logs", tk("List a folder on the server.")],
  ["get app.conf", tk("Download a file into the folder the script is in on this device.")],
  ["get app.conf old.conf", tk("Download it under another name, or into that folder if it is one.")],
  ["get -r site site-copy", tk("Download a folder: the copy is made, or added to.")],
  ["put · put -r", tk("Upload, the same way, from this device to the server.")],
  ["mget *.log · mput *.csv", tk("Download or upload all that match, into the folder the script is in. With -r, folders too.")],
  ["mkdir uploads", tk("Make a folder on the server.")],
  ["rm old.zip · rmdir empty", tk("Remove a file, or an empty folder.")],
  ["mv a.txt b.txt", tk("Rename, or move into a folder.")],
  ["chmod 644 index.html", tk("Set permissions: a number like 644, or letters like u+x.")],
  ["quit", tk("End the script here.")],
];

/** The commands a script can use, for beside its editor. */
export function ScriptHelp() {
  const t = useT();
  return (
    <div className="rounded-lg border border-white/10 bg-black/30 p-2.5 space-y-2 text-[11px]">
      <dl className="space-y-1.5">
        {SCRIPT_HELP.map(([example, what]) => (
          <div key={example}>
            <dt dir="ltr" className="font-mono text-primary/90 break-all">{example}</dt>
            <dd className="text-zinc-400 leading-snug">{t(what)}</dd>
          </div>
        ))}
      </dl>
      <p className="text-zinc-500 leading-snug">
        {t("One command per line; lines that start with # are notes. Put names with spaces in double quotes. * and ? match names in the last part of a path, and ~ is the home folder. Files that are there are overwritten.")}
      </p>
    </div>
  );
}

/** What in a script can't run, line by line, as it is typed. */
export function ScriptProblems({ body }: { body: string }) {
  const t = useT();
  const problems = useMemo(() => parseScript(body).problems, [body]);
  if (!problems.length) return null;
  return (
    <ul className="max-h-24 overflow-y-auto custom-scrollbar space-y-0.5 text-[10.5px] text-amber-300/90">
      {problems.map((p) => (
        <li key={p.line} className="break-words">{t("Line {line}: {error}", { line: p.line, error: p.error })}</li>
      ))}
    </ul>
  );
}

const LOG_TONE: Record<ScriptLogKind, string> = {
  cmd: "text-zinc-100",
  out: "pl-3 text-zinc-300",
  ok: "pl-3 text-emerald-300/80",
  warn: "pl-3 text-amber-300/90",
  error: "pl-3 text-rose-300",
  end: "pt-1 font-semibold",
};

/** The last run of a script in this tab: what each line did, and how it ended. */
function RunLog({ run }: { run: ScriptRunView }) {
  const t = useT();
  const boxRef = useRef<HTMLDivElement | null>(null);
  // Kept at the end while the user hasn't scrolled up.
  const atEnd = useRef(true);
  useLayoutEffect(() => {
    const box = boxRef.current;
    if (box && atEnd.current) box.scrollTop = box.scrollHeight;
  }, [run.log]);
  const sid = useRef(run);
  sid.current = run;
  const live = run.status === "running" || run.status === "stopping";
  const endTone = run.status === "done" ? "text-emerald-300" : run.status === "failed" ? "text-rose-300" : "text-amber-300";
  return (
    <div
      ref={boxRef}
      role="log"
      aria-label={run.title || t("Untitled")}
      aria-busy={live}
      onScroll={(e) => {
        const box = e.currentTarget;
        atEnd.current = box.scrollHeight - box.scrollTop - box.clientHeight < 8;
      }}
      className="max-h-64 overflow-y-auto custom-scrollbar px-3 py-2 font-mono text-[10.5px] leading-relaxed space-y-0.5"
    >
      {run.dropped > 0 && (
        <div className="italic text-zinc-600">{tn(run.dropped, "{count} earlier line isn't shown.", "{count} earlier lines aren't shown.")}</div>
      )}
      {run.log.map((e, i) => (
        <div key={run.dropped + i} dir="auto" className={`whitespace-pre-wrap break-words ${LOG_TONE[e.kind]} ${e.kind === "end" ? endTone : ""}`}>
          {e.kind === "cmd" && e.line !== undefined && (
            <span className="mr-2 select-none text-zinc-600">{t("Line {line}", { line: e.line })}</span>
          )}
          {e.text}
        </div>
      ))}
    </div>
  );
}

/** The script as it will run, for its review: every line that isn't blank,
 *  by number (so no command hides below blank lines), hidden characters as
 *  escapes such as ⟨U+202E⟩ (util/hiddenChars). */
function ExactScript({ body }: { body: string }) {
  const t = useT();
  const lines = useMemo(
    () => body.split(/\r\n|\r|\n/)
      .map((text, i) => ({ n: i + 1, text, note: text.trimStart().startsWith("#") }))
      .filter((l) => l.text.trim() !== ""),
    [body],
  );
  const found = useMemo(() => inspect(body), [body]);
  return (
    <>
      <div dir="ltr" className="max-h-72 overflow-auto custom-scrollbar rounded bg-black/40 border border-white/5 px-2 py-1 font-mono text-[11px] leading-relaxed">
        {lines.map((l) => (
          <div key={l.n} className="flex gap-2">
            <span className="w-8 shrink-0 text-right text-zinc-600 select-none">{l.n}</span>
            <span className={`min-w-0 whitespace-pre-wrap break-all ${l.note ? "text-zinc-500" : "text-amber-200/90"}`}>
              <ExactSegments segs={segments(l.text, { blankRuns: false })} />
            </span>
          </div>
        ))}
      </div>
      {(found.hidden || found.nonAsciiLetters) && (
        <div className="mt-1.5 space-y-1 text-[11px] leading-snug text-amber-300">
          {found.hidden && (
            <p className="flex items-start gap-1.5"><AlertTriangle size={12} aria-hidden="true" className="mt-px shrink-0" />{t("This script contains hidden characters, shown in amber.")}</p>
          )}
          {found.nonAsciiLetters && (
            <p className="flex items-start gap-1.5"><AlertTriangle size={12} aria-hidden="true" className="mt-px shrink-0" />{t("It contains letters outside ASCII, which can look like ASCII ones.")}</p>
          )}
        </div>
      )}
    </>
  );
}

/** A held script, read before it runs. Allow runs exactly what is shown. */
function HeldScriptReview({ script, onAllow, onClose }: { script: ScriptItem; onAllow: () => Promise<void>; onClose: () => void }) {
  const t = useT();
  const panelRef = useRef<HTMLDivElement | null>(null);
  useFocusTrap(1, panelRef);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); onClose(); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const allow = async () => {
    setBusy(true);
    setError(null);
    try {
      await onAllow();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return createPortal(
    <div className="fixed inset-0 z-[9998] bg-black/60 backdrop-blur-sm flex items-center justify-center p-4" onClick={onClose}>
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="held-script-title"
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-[560px] max-h-[80vh] flex flex-col bg-shade-121214 border border-white/10 rounded-xl shadow-2xl font-mono text-[12px] animate-in zoom-in-95 fade-in duration-150"
      >
        <div className="flex items-start justify-between gap-3 p-4 pb-2">
          <div className="flex items-center gap-2">
            <ShieldAlert size={14} className="text-amber-400" />
            <span id="held-script-title" className="text-[12px] font-semibold text-zinc-200">{t("Waiting for your OK")}</span>
          </div>
          <button aria-label={t("Close")} onClick={onClose} className="text-zinc-500 hover:text-white shrink-0">
            <X size={12} />
          </button>
        </div>
        <p className="px-4 pb-3 text-[12px] text-zinc-400 leading-relaxed">
          {t("This script came from someone you share this profile with, or from a profile file you imported. It doesn't run on this device until you allow it, so read what it does first. Allowing counts for this device only.")}
        </p>
        <div className="flex-1 overflow-y-auto custom-scrollbar px-4 pb-2">
          <section aria-label={script.title || t("Untitled")} className="rounded-lg border border-white/10 bg-white/[0.02] p-3">
            <div className="text-[12.5px] font-bold text-zinc-100 truncate">{script.title || t("Untitled")}</div>
            {script.edited_by && <div className="text-[10.5px] text-zinc-500 truncate">{t("last changed by {name}", { name: script.edited_by })}</div>}
            <div className="mt-2"><ExactScript body={script.body} /></div>
            <p className="mt-2 text-[11px] text-zinc-400">
              {script.keep_going ? t("If a line fails, it keeps going.") : t("If a line fails, the script stops there.")}
            </p>
          </section>
          {error && <p role="alert" className="mt-2 text-[11px] text-rose-300 break-words">{error}</p>}
        </div>
        <div className="flex justify-end gap-2 p-4 pt-2">
          <button
            onClick={onClose}
            data-default-focus
            className="px-3 h-8 rounded text-[12px] font-semibold bg-white/[0.04] border border-white/10 text-zinc-300 hover:bg-white/[0.08] hover:text-white"
          >
            {t("Cancel")}
          </button>
          <button
            disabled={busy}
            onClick={allow}
            className="px-3 h-8 rounded text-[12px] font-semibold bg-primary/15 border border-primary/40 text-primary hover:bg-primary/25 disabled:opacity-50"
          >
            {t("Allow and run")}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}

const BUTTON = "flex-1 h-10 sm:h-7 min-w-[64px] rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 hover:border-white/20 text-zinc-300 hover:text-white flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed";
const DANGER = "flex-1 h-10 sm:h-7 min-w-[64px] rounded-lg bg-white/[0.04] border border-white/10 hover:bg-rose-500/15 hover:border-rose-500/30 text-zinc-300 hover:text-rose-300 flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed";
const PRIMARY = "flex-1 h-10 sm:h-7 min-w-[64px] rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 hover:border-primary flex items-center justify-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed";

// `sessionId`/`connected`: the tab's connection the scripts run on; without a
// session (the Library page) scripts are only written and read here. `search`:
// the search box above. `onList`: the scripts, each time they load, for a
// count. `onChanged`: one was added, changed or deleted here. `reloadKey`: a
// new value loads the list again (a sync brought changes); a draft stays.
export const ScriptsTab = forwardRef<ScriptsTabHandle, {
  sessionId?: string;
  connected?: boolean;
  search?: string;
  onList?: (list: ScriptItem[]) => void;
  onChanged?: () => void;
  reloadKey?: number;
}>(function ScriptsTab({ sessionId, connected = false, search = "", onList, onChanged, reloadKey }, ref) {
  const t = useT();
  const confirm = useConfirm();
  const [scripts, setScripts] = useState<ScriptItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [edit, setEdit] = useState<Draft | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [helpOpen, setHelpOpen] = useState(false);
  const [review, setReview] = useState<ScriptItem | null>(null);
  const run = useScriptRun(sessionId);
  const running = run?.status === "running" || run?.status === "stopping";

  const editRef = useRef<Draft | null>(null);
  useEffect(() => { editRef.current = edit; }, [edit]);
  const scriptsRef = useRef<ScriptItem[]>([]);
  useEffect(() => { scriptsRef.current = scripts; }, [scripts]);
  const onListRef = useRef(onList);
  onListRef.current = onList;
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;

  const load = async (): Promise<ScriptItem[] | null> => {
    try {
      const list = (await invoke<ScriptItem[]>("get_scripts")) || [];
      setScripts(list);
      onListRef.current?.(list);
      return list;
    } catch (e) {
      setError(t("Couldn't load the scripts: {error}", { error: String(e) }));
      return null;
    } finally {
      setLoading(false);
    }
  };
  useEffect(() => { void load(); }, []); // eslint-disable-line react-hooks/exhaustive-deps
  const firstKey = useRef(reloadKey);
  useEffect(() => {
    if (reloadKey !== firstKey.current) void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey]);

  const isDirty = (d: Draft | null) => {
    if (!d) return false;
    // A new script is saved once it has a title and a line, as a note is.
    if (d.id === null) return d.title.trim() !== "" && d.body.trim() !== "";
    const saved = scriptsRef.current.find((s) => s.id === d.id);
    return !!saved && (saved.title !== d.title || saved.body !== d.body || saved.keep_going !== d.keep_going);
  };

  // A new draft is added once: Lock, closing the panel and switching all save
  // what is open, and an add would otherwise make a second copy.
  const added = useRef(new WeakSet<Draft>());
  const persist = async (d: Draft) => {
    if (d.id === null) {
      if (added.current.has(d)) return;
      added.current.add(d);
      try {
        await invoke("add_script", { title: d.title, body: d.body, keepGoing: d.keep_going });
      } catch (e) {
        added.current.delete(d);
        throw e;
      }
      if (editRef.current === d) editRef.current = null;
      setEdit((cur) => (cur === d ? null : cur));
    } else {
      await invoke("edit_script", { id: d.id, title: d.title, body: d.body, keepGoing: d.keep_going });
    }
    onChangedRef.current?.();
    await load();
  };

  const remove = async (d: Draft) => {
    if (d.id === null) return;
    const id = d.id;
    const name = d.title || t("Untitled");
    if (!(await confirm({ title: t("Delete script?"), message: t("“{name}” will be removed.", { name }), destructive: true }))) return;
    setError(null);
    try {
      await invoke("delete_script", { id });
    } catch (e) {
      setError(t("Couldn't delete \"{title}\": {error}", { title: name, error: String(e) }));
      return;
    }
    // Gone: nothing is left to save.
    if (editRef.current?.id === id) editRef.current = null;
    setEdit((cur) => (cur?.id === id ? null : cur));
    onChangedRef.current?.();
    await load();
  };

  // Saves `d` when it has changes; on a failure it goes back in the editor.
  const flushDraft = async (d: Draft | null) => {
    if (!d || !isDirty(d)) return true;
    setError(null);
    try {
      await persist(d);
      return true;
    } catch (e) {
      setEdit((cur) => cur ?? d);
      setError(t("Couldn't save \"{title}\": {error}", { title: d.title || t("Untitled"), error: String(e) }));
      return false;
    }
  };

  const flushRef = useRef(() => flushDraft(editRef.current));
  flushRef.current = () => flushDraft(editRef.current);

  useImperativeHandle(ref, () => ({
    beginAdd: async () => {
      if (await flushRef.current()) setEdit({ id: null, title: "", body: "", keep_going: false });
    },
    flush: () => flushRef.current(),
    refresh: async () => {
      if (await flushRef.current()) await load();
    },
  }));

  // Unmounted (another tab of the panel, the panel or the server tab closed):
  // what is being typed is saved; the panel can't show a failure any more, so
  // a dialog does. Lock asks first, while a save can still land.
  useEffect(() => {
    const onSaveDrafts = (e: Event) => { (e as CustomEvent<Promise<boolean>[]>).detail.push(flushRef.current()); };
    window.addEventListener("submarine-save-drafts", onSaveDrafts);
    return () => {
      window.removeEventListener("submarine-save-drafts", onSaveDrafts);
      void flushRef.current().then((saved) => {
        if (!saved) void confirm({ title: t("Not saved"), message: t("What you were typing in the Library couldn't be saved."), okLabel: t("OK") });
      });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const save = async () => {
    if (!edit || saving) return;
    setSaving(true);
    setError(null);
    try {
      await persist(edit);
      setEdit(null);
    } catch (e) {
      setError(t("Couldn't save: {error}", { error: String(e) }));
    } finally {
      setSaving(false);
    }
  };

  const toggle = async (s: ScriptItem) => {
    const open = editRef.current;
    if (open?.id === s.id) {
      setEdit(null);
      await flushDraft(open);
    } else if (await flushDraft(open)) {
      setEdit({ id: s.id, title: s.title || "", body: s.body || "", keep_going: !!s.keep_going });
    }
  };

  // Runs what is saved now: a sync may have changed it since the list loaded.
  // A held one is read first.
  const start = async (id: number) => {
    if (!sessionId || !(await flushDraft(editRef.current))) return;
    const list = await load();
    const s = list?.find((x) => x.id === id);
    if (!s) {
      if (list) setError(t("This script was deleted."));
      return;
    }
    if (s.held) setReview(s);
    else void runScript(sessionId, s);
  };

  const allowAndRun = async (s: ScriptItem) => {
    if (!sessionId) return;
    try {
      await invoke("allow_script", { id: s.id, body: s.body, keepGoing: s.keep_going });
    } catch (e) {
      const msg = String(e);
      // Changed again while it was read: show what it is now.
      if (msg.startsWith("[SCRIPT] CHANGED")) {
        const fresh = (await load())?.find((x) => x.id === s.id);
        if (fresh) setReview(fresh);
        else setReview(null);
        throw t("It changed while you were reading it. This is the new version.");
      }
      if (msg.startsWith("[SCRIPT] NOT_FOUND")) {
        void load();
        throw t("This script was deleted.");
      }
      throw e;
    }
    setReview(null);
    void load();
    void runScript(sessionId, s);
  };

  const q = search.toLowerCase();
  const shown = scripts.filter((s) => (s.title || "").toLowerCase().includes(q) || (s.body || "").toLowerCase().includes(q));
  const runBlocked = !connected ? t("Not connected") : running ? t("A script is running in this tab.") : null;

  const editor = (d: Draft, isNew: boolean) => (
    <div className="px-3 pb-3 space-y-2">
      <input
        type="text"
        value={d.title}
        onChange={(e) => setEdit({ ...d, title: e.target.value })}
        placeholder={t("Title")}
        aria-label={t("Title")}
        className="w-full h-7 px-2 bg-black/40 border border-white/10 rounded text-[11px] text-white placeholder-zinc-600 focus:outline-none focus:border-primary/50"
        autoFocus={isNew}
      />
      <textarea
        value={d.body}
        onChange={(e) => setEdit({ ...d, body: e.target.value })}
        onKeyDown={(e) => {
          if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); void save(); }
        }}
        placeholder={"cd /var/www\nmget *.log"}
        aria-label={t("Script")}
        rows={7}
        wrap="off"
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        dir="ltr"
        className="w-full p-2 bg-black/40 border border-white/10 rounded font-mono text-[11px] text-zinc-200 placeholder-zinc-600 leading-relaxed resize-y focus:outline-none focus:border-primary/50 custom-scrollbar"
        autoFocus={!isNew}
      />
      <ScriptProblems body={d.body} />
      <label className="flex items-start gap-2 text-[11px] text-zinc-300 cursor-pointer select-none">
        <input
          type="checkbox"
          checked={d.keep_going}
          onChange={(e) => setEdit({ ...d, keep_going: e.target.checked })}
          className="mt-0.5 accent-primary"
        />
        <span>
          {t("Keep going after an error")}
          <span className="block text-[10px] text-zinc-500">{t("Off: the script stops at the first line that fails.")}</span>
        </span>
      </label>
      {helpOpen && <ScriptHelp />}
      <div className="flex gap-1.5 flex-wrap">
        {isNew ? (
          <button onClick={() => setEdit(null)} disabled={saving} className={BUTTON}>
            <X size={11} /> {t("Cancel")}
          </button>
        ) : (
          <button
            onClick={() => void remove(d)}
            disabled={saving}
            className={DANGER}
            aria-label={t("Delete {name}", { name: d.title || t("Untitled") })}
          >
            <Trash2 size={11} /> {t("Delete")}
          </button>
        )}
        <button onClick={() => setHelpOpen((v) => !v)} aria-pressed={helpOpen} className={BUTTON} title={t("What a script can do")}>
          <HelpCircle size={11} /> {t("Help")}
        </button>
        <button
          onClick={() => void save()}
          disabled={saving || !isDirty(d)}
          data-unsaved={isDirty(d) || undefined}
          className={PRIMARY}
          title={isNew ? t("Add script") : isDirty(d) ? t("Save changes (Ctrl+Enter)") : t("No unsaved changes")}
        >
          {saving ? <RefreshCw size={11} className="animate-spin" /> : <Check size={11} />} {isNew ? t("Add") : t("Save")}
        </button>
      </div>
    </div>
  );

  return (
    <>
      {error && (
        <div role="alert" className="rounded-lg px-3 py-1.5 bg-rose-500/10 text-[10.5px] text-rose-300 break-words">{error}</div>
      )}

      {run && sessionId && (
        <section aria-label={t("Script run")} className="rounded-lg border border-white/10 bg-black/30">
          <div className="flex items-center gap-2 px-3 h-9 border-b border-white/5">
            {running ? <RefreshCw size={12} className="animate-spin text-primary shrink-0" /> : <FileCode2 size={12} className="text-zinc-500 shrink-0" />}
            <span className="flex-1 min-w-0 truncate text-[11.5px] font-semibold text-zinc-200">{run.title || t("Untitled")}</span>
            {running ? (
              <button
                onClick={() => stopScript(sessionId)}
                disabled={run.status === "stopping"}
                className="h-10 sm:h-7 px-2 rounded-lg bg-rose-500/10 border border-rose-500/30 text-rose-300 hover:bg-rose-500/20 flex items-center gap-1.5 text-[10px] font-bold transition-all disabled:opacity-50"
              >
                <Square size={9} fill="currentColor" /> {run.status === "stopping" ? t("Stopping…") : t("Stop")}
              </button>
            ) : (
              <button
                onClick={() => clearScriptRun(sessionId)}
                className="h-10 sm:h-7 px-2 rounded-lg bg-white/[0.04] border border-white/10 hover:bg-white/10 text-zinc-300 hover:text-white flex items-center gap-1.5 text-[10px] font-bold transition-all"
              >
                <X size={11} /> {t("Clear")}
              </button>
            )}
          </div>
          <RunLog run={run} />
        </section>
      )}

      {loading ? (
        <div className="flex flex-col items-center justify-center py-12 text-zinc-500 gap-2">
          <RefreshCw size={24} className="animate-spin text-primary opacity-60" />
          <span className="text-[11px]">{t("Loading scripts...")}</span>
        </div>
      ) : (
        <>
          {edit?.id === null && (
            <div className="rounded-lg border border-white/5 bg-white/[0.02]">
              <div className="pt-3">{editor(edit, true)}</div>
            </div>
          )}
          {shown.map((s) => {
            const open = edit?.id === s.id;
            return (
              <div key={s.id} data-script-card="" className="group relative rounded-lg border border-white/5 bg-white/[0.02] hover:bg-white/[0.04] hover:border-white/10 transition-all">
                <div className="flex items-start gap-1 pr-2">
                  <button onClick={() => void toggle(s)} aria-expanded={open} className="flex-1 min-w-0 flex items-start gap-2 px-3 pt-3 pb-2 text-left">
                    <span className="mt-0.5 text-zinc-500 group-hover:text-zinc-300 shrink-0">
                      {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                    </span>
                    <span className="flex-1 min-w-0">
                      <span className="flex items-center gap-1.5 min-w-0">
                        <span className="text-xs font-bold text-zinc-200 truncate group-hover:text-primary transition-colors">
                          {(open && edit ? edit.title : s.title) || t("Untitled")}
                        </span>
                        {s.held && (
                          <span className="shrink-0 inline-flex items-center gap-1 h-4 px-1.5 rounded bg-amber-500/15 border border-amber-500/30 text-amber-300 text-[9.5px] font-bold">
                            <ShieldAlert size={9} aria-hidden="true" /> {t("Waiting for your OK")}
                          </span>
                        )}
                      </span>
                      {!open && (
                        <span dir="ltr" className="block mt-1 font-mono text-[10px] text-zinc-500 truncate">
                          {(s.body || "").split("\n").find((l) => l.trim() && !l.trim().startsWith("#"))?.trim() || <span className="italic">{t("(empty)")}</span>}
                        </span>
                      )}
                    </span>
                  </button>
                  {sessionId && <button
                    onClick={() => void start(s.id)}
                    disabled={!!runBlocked}
                    title={runBlocked ?? (s.held ? t("Read it first: it's waiting for your OK") : t("Run on this tab's connection"))}
                    aria-label={t("Run {name}", { name: s.title || t("Untitled") })}
                    className="mt-1 sm:mt-2 shrink-0 h-10 sm:h-7 px-2 rounded-lg bg-primary/10 text-primary border border-primary/20 hover:bg-primary hover:text-zinc-950 flex items-center gap-1 text-[10px] font-bold transition-all disabled:opacity-40 disabled:cursor-not-allowed"
                  >
                    <Play size={10} fill="currentColor" /> {t("Run")}
                  </button>}
                </div>
                {open && edit && editor(edit, false)}
              </div>
            );
          })}
          {shown.length === 0 && edit?.id !== null && (
            <div className="flex flex-col items-center justify-center py-16 text-zinc-600 text-center px-4">
              <FileCode2 size={32} className="opacity-20 mb-2" />
              <span className="text-xs font-bold text-zinc-500">{t("No scripts found")}</span>
              <p className="text-[10px] mt-1 text-zinc-600 max-w-[220px]">
                {search ? t("No matches for your search query.")
                  : sessionId ? t("A script runs file commands on this tab's connection, one line at a time, as psftp does. Add one with +.")
                  : t("A script runs file commands on a server, one line at a time, as psftp does. Run it from the Library panel of an SSH tab, or the Scripts panel of an FTP tab.")}
              </p>
            </div>
          )}
        </>
      )}

      {review && <HeldScriptReview script={review} onAllow={() => allowAndRun(review)} onClose={() => setReview(null)} />}
    </>
  );
});

const HEADER_BUTTON = "h-10 w-10 sm:h-7 sm:w-7 flex items-center justify-center rounded-lg text-zinc-500 hover:text-white hover:bg-white/5 transition-all";

/** The Scripts panel of an FTP tab (an SSH tab has them in its Library
 *  panel): the scripts, with a search box, each run on this tab. */
export function ScriptsSidePanel({ sessionId, connected, onClose }: { sessionId: string; connected: boolean; onClose: () => void }) {
  const t = useT();
  const ref = useRef<ScriptsTabHandle | null>(null);
  const [search, setSearch] = useState("");
  return (
    <div className="flex-1 flex flex-col min-h-0 overflow-hidden bg-shade-09090b">
      <div className="h-10 px-3 shrink-0 flex items-center justify-between gap-2 border-b border-white/5 bg-white/5">
        <div className="flex items-center gap-2 min-w-0">
          <FileCode2 size={14} className="text-primary shrink-0" />
          <span className="text-[11px] font-semibold text-zinc-300 truncate">{t("Scripts")}</span>
        </div>
        <div className="flex items-center gap-1 shrink-0">
          <button onClick={() => void ref.current?.beginAdd()} title={t("Add script")} aria-label={t("Add script")} className={HEADER_BUTTON}>
            <Plus size={14} />
          </button>
          <button onClick={() => void ref.current?.refresh()} title={t("Refresh list")} aria-label={t("Refresh list")} className={HEADER_BUTTON}>
            <RefreshCw size={14} />
          </button>
          <button
            onClick={async () => {
              // A failed save keeps the panel open, with the text and the reason.
              if ((await ref.current?.flush()) ?? true) onClose();
            }}
            title={t("Close panel")}
            aria-label={t("Close panel")}
            className={HEADER_BUTTON}
          >
            <X size={14} />
          </button>
        </div>
      </div>
      <div className="p-3 shrink-0 border-b border-white/5 bg-black/20">
        <div className="relative">
          <Search size={14} className="absolute left-3 top-1/2 -translate-y-1/2 text-zinc-500" />
          <input
            type="text"
            placeholder={t("Search scripts (title + body)...")}
            aria-label={t("Search scripts (title + body)...")}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            className="w-full h-8 pl-9 pr-3 bg-white/5 border border-white/5 rounded-lg text-xs text-white placeholder-zinc-500 focus:outline-none focus:border-primary/50 focus:bg-white/10 transition-all"
          />
        </div>
      </div>
      <div className="flex-1 overflow-y-auto p-3 space-y-2 no-scrollbar">
        <ScriptsTab ref={ref} sessionId={sessionId} connected={connected} search={search} />
      </div>
    </div>
  );
}

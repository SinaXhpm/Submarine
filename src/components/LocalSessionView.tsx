import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FolderOpen, Loader2, Monitor, Plus, X } from "lucide-react";
import TerminalView from "./TerminalView";
import FilePanel from "./FilePanel";
import { createLocalProvider } from "../fs/localProvider";
import { useT } from "../i18n";
import { localShellLabel } from "../util/localShells";
import { busyWhy, exportSession, freezeTerminals, isLeaving, markLeaving, takeArrival, terminalBlocked, thawTerminals } from "../util/detach";

// A tab with a shell on this computer (#442): PowerShell, Command Prompt or a
// WSL distribution, opened from the Servers page's "This PC" row. Its
// terminals run in the backend's pseudo console (local_term.rs); + opens
// another of the same shell. A WSL tab also shows that distribution's files.
// No server behind it: no AI, no agents, no ports, no reconnect.

// The title Windows gives a console at first, the program's own path (C:\WINDOWS\System32\cmd.exe): not
// a title the shell set, and already on the tab as its name.
const CONSOLE_TITLE = /^[a-z]:\\.*\\(cmd|powershell|pwsh|wsl)\.exe$/i;

// What the tab takes along to another window (util/detach): its terminals
// go on, each from its own snapshot.
type MovedLocal = { terms: number[]; active: number; ended: number[]; next: number; files: boolean; filesPath: string | null };

export default function LocalSessionView({ session, displayName, onClose, onStatusChange, isActiveView = false, shown = true, onSessionTitle }: any) {
  const t = useT();
  const shell = session.local as { id: string; name: string; kind: string };
  const isWsl = shell.kind === "wsl";
  const distro = isWsl ? shell.id.replace(/^wsl:/, "") : "";
  const [arrived] = useState(() => takeArrival<MovedLocal>(session.id));
  const [terms, setTerms] = useState<number[]>(() => arrived?.terms ?? [1]);
  const [next, setNext] = useState(() => arrived?.next ?? 2);
  const [active, setActive] = useState(() => arrived?.active ?? 1);
  const [ended, setEnded] = useState<Set<number>>(() => new Set(arrived?.ended ?? []));
  const [files, setFiles] = useState(() => arrived?.files ?? false);
  const [filesPath, setFilesPath] = useState<string | null>(() => arrived?.filesPath ?? null);
  const [filesError, setFilesError] = useState("");
  const [focusTick, setFocusTick] = useState(0);
  // Its terminals' ids start with the session's, so closing the tab ends them all (disconnect_session).
  const termId = useCallback((n: number) => `${session.id}-term-local-${n}`, [session.id]);
  // The pane is named after the distribution, not "Local".
  const provider = useMemo(() => Object.assign(createLocalProvider(), { label: distro || "Local" }), [distro]);
  const name = displayName || localShellLabel(shell, t);

  // A shell that ended by itself (exit), as the backend says.
  const termsKey = terms.join(",");
  useEffect(() => {
    const subs = terms.map((n) =>
      listen(`terminal-closed-${termId(n)}`, (e: any) => {
        if (e.payload?.shell_ended) setEnded((s) => new Set(s).add(n));
      }),
    );
    return () => { subs.forEach((p) => p.then((f) => f())); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [termsKey, termId]);

  // Running while one of its shells is: the tab's dot, and Close asks first.
  const running = terms.some((n) => !ended.has(n));
  useEffect(() => { onStatusChange?.(session.id, running ? "connected" : "disconnected"); }, [onStatusChange, session.id, running]);
  useEffect(() => { if (isActiveView) setFocusTick((v) => v + 1); }, [isActiveView, active]);

  // What a move to another window takes along, as things are now.
  const nowRef = useRef<() => MovedLocal>(null!);
  nowRef.current = () => ({ terms, active, ended: [...ended], next, files, filesPath });
  useEffect(() => exportSession(session.id, {
    blocked: () => {
      for (const n of nowRef.current().terms) {
        const why = terminalBlocked(termId(n));
        if (why) return why;
      }
      return null;
    },
    freeze: async () => {
      const view = nowRef.current();
      const terminals = await freezeTerminals(view.terms.map(termId));
      markLeaving([session.id], true);
      return { view, terminals };
    },
    thaw: async () => {
      markLeaving([session.id], false);
      await thawTerminals(nowRef.current().terms.map(termId));
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }), [session.id]);

  // Closed: every shell of the tab ends (gone to another window: they go on there).
  useEffect(() => () => {
    if (isLeaving(session.id)) {
      markLeaving([session.id], false);
      return;
    }
    invoke("disconnect_session", { sessionId: session.id }).catch(console.error);
  }, [session.id]);

  const newTerminal = useCallback(() => {
    setTerms((list) => [...list, next]);
    setActive(next);
    setNext((v) => v + 1);
  }, [next]);
  const closeTerminal = useCallback((n: number) => {
    if (terms.length <= 1) { onClose?.(); return; }
    const rest = terms.filter((x) => x !== n);
    setTerms(rest);
    setEnded((s) => { const c = new Set(s); c.delete(n); return c; });
    if (active === n) setActive(rest[Math.max(0, terms.indexOf(n) - 1)] ?? rest[0]);
  }, [terms, active, onClose]);
  // A shell was left with `exit` or Ctrl+D, and Settings closes its terminal
  // then (util/closeOnExit): the tab goes with the last one, unless its file
  // pane still copies. Rendered at once: two that end together would each
  // count the other as still open.
  const closeTerminalRef = useRef(closeTerminal);
  closeTerminalRef.current = closeTerminal;
  const closeExited = (n: number) => {
    const open = nowRef.current().terms;
    if (isLeaving(session.id) || !open.includes(n) || (open.length <= 1 && busyWhy(session.id))) return;
    flushSync(() => closeTerminalRef.current(n));
  };

  // The distribution's files: its user's home, asked once (it starts the distribution).
  const toggleFiles = () => {
    const open = !files;
    setFiles(open);
    if (open && !filesPath) {
      setFilesError("");
      invoke<string>("local_wsl_home", { name: distro }).then(setFilesPath, (e) => setFilesError(String(e)));
    }
  };

  return (
    <div className="relative flex-1 flex flex-col min-h-0 bg-shade-0a0a0c text-white overflow-hidden" data-local-session={shell.id}>
      <div className="h-10 shrink-0 flex items-center gap-2 px-3 border-b border-white/5 bg-shade-141417">
        <Monitor size={14} className="shrink-0 text-primary" aria-hidden="true" />
        <span className="text-[12px] font-semibold text-zinc-100 truncate" title={t("Opens a terminal on this computer in a new tab")}>{name}</span>
        <span className="shrink-0 h-5 px-1.5 inline-flex items-center rounded border border-white/10 bg-white/[0.04] text-[10px] font-bold uppercase tracking-wider text-zinc-400">
          {isWsl ? "WSL" : t("This PC")}
        </span>
        <div className="min-w-0 flex-1 flex items-center gap-1 overflow-x-auto no-scrollbar" role="tablist" aria-label={t("Terminals")}>
          {terms.map((n, i) => (
            <div key={n} className="shrink-0 flex items-center">
              <button
                role="tab"
                aria-selected={n === active}
                onClick={() => { setActive(n); setFocusTick((v) => v + 1); }}
                className={`h-7 pl-2.5 pr-1.5 rounded-l-lg text-xs font-semibold transition-colors ${n === active ? "bg-primary/10 text-primary" : "bg-white/5 text-zinc-400 hover:bg-white/10"} ${ended.has(n) ? "line-through opacity-60" : ""}`}
              >
                {i + 1}
              </button>
              <button
                onClick={() => closeTerminal(n)}
                aria-label={t("Close terminal")}
                title={t("Close terminal")}
                className={`h-7 w-6 rounded-r-lg flex items-center justify-center transition-colors ${n === active ? "bg-primary/10 text-primary/80" : "bg-white/5 text-zinc-500"} hover:text-red-300`}
              >
                <X size={11} />
              </button>
            </div>
          ))}
          <button
            onClick={newTerminal}
            aria-label={t("New terminal")}
            title={t("New terminal")}
            className="shrink-0 h-7 w-7 rounded-lg flex items-center justify-center bg-white/5 text-zinc-300 hover:bg-white/10"
          >
            <Plus size={13} />
          </button>
        </div>
        {isWsl && (
          <button
            onClick={toggleFiles}
            aria-pressed={files}
            title={t("Files")}
            className={`h-7 px-2 flex items-center gap-1.5 rounded-lg text-xs font-semibold transition-colors ${files ? "bg-primary/15 text-primary" : "bg-white/5 text-zinc-300 hover:bg-white/10"}`}
          >
            <FolderOpen size={13} /><span className="hidden sm:inline">{t("Files")}</span>
          </button>
        )}
        <button
          onClick={onClose}
          title={t("Close session")}
          aria-label={t("Close session")}
          className="h-7 px-2 flex items-center gap-1.5 rounded-lg bg-white/5 text-zinc-300 hover:bg-red-500/15 hover:text-red-300 text-xs font-semibold transition-colors"
        >
          <X size={13} /><span className="hidden sm:inline">{t("Close")}</span>
        </button>
      </div>

      <div className="flex-1 min-h-0 flex flex-col">
        <div className={`${files ? "basis-[55%]" : "flex-1"} min-h-0 relative`}>
          {terms.map((n) => (
            <div key={n} className={n === active ? "absolute inset-0" : "absolute inset-0 invisible"}>
              <TerminalView
                sessionId={session.id}
                terminalId={termId(n)}
                localShell={shell.id}
                isActive={n === active}
                shown={shown && n === active}
                isActiveView={isActiveView && n === active}
                focusSignal={focusTick}
                serverId={0}
                serverName={name}
                onTitle={(_tid: string, title: string) => { if (n === active) onSessionTitle?.(session.id, CONSOLE_TITLE.test(title) ? "" : title); }}
                onNewTerminal={newTerminal}
                onClose={() => closeTerminal(n)}
                onExited={() => closeExited(n)}
              />
            </div>
          ))}
        </div>
        {files && (
          <div className="basis-[45%] min-h-0 flex flex-col border-t border-white/5 p-2" data-wsl-files>
            {filesPath ? (
              <FilePanel
                provider={provider}
                sessionId={session.id}
                onDragMove={() => {}}
                initialPath={filesPath}
                bookmarksKey={`wsl:${distro}`}
                standalone
              />
            ) : filesError ? (
              <div className="m-auto max-w-md text-center text-[12px] text-red-300/90 break-words">{filesError}</div>
            ) : (
              <div className="m-auto flex items-center gap-2 text-[12px] text-zinc-500">
                <Loader2 size={14} className="animate-spin" /> {t("Opening {name}…", { name })}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}

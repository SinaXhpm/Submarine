import { useEffect, useState } from "react";
import {
  AlertTriangle, CheckCircle2, ChevronRight, Clock, Copy, FileCode, FileText, Folder, Gauge, KeyRound, Loader2, Lock, Server, Terminal,
} from "lucide-react";
import { tk, tn, useT } from "../i18n";
import { copyText } from "../util/clipboard";
import { syncProblemHint, syncProblemKind, syncProblemText, syncResultText, type SyncItem, type SyncItems, type SyncPhase, type SyncRun, type SyncSource, type SyncState } from "../util/syncStatus";

// How cloud sync is doing, next to the Sync now button: what the running one
// is at, how the last one ended and why, and below "Sync history" every one
// since the profile was opened, with the items it moved.

const PHASES: Record<SyncPhase, string> = {
  waiting: tk("Waiting for another sync to finish…"),
  checking: tk("Asking the server what's new…"),
  sending: tk("Sending your changes…"),
};
const SOURCES: Record<SyncSource, string> = {
  button: tk("Sync now"),
  edit: tk("After a change"),
  auto: tk("Automatic"),
  retry: tk("Retry"),
};
const WHAT: Record<SyncItem["what"], string> = { added: tk("added"), changed: tk("changed"), deleted: tk("deleted") };
const ICONS: Record<string, typeof Server> = {
  servers: Server, credentials: Lock, ssh_keys: KeyRound, folders: Folder, commands: Terminal, notes: FileText, scripts: FileCode, monitor_configs: Gauge,
};

const clock = (ms: number) => new Date(ms).toLocaleTimeString();

// The time, each second while something is counted from or to `mark`.
function useNow(mark: number | null): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!mark) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [mark]);
  return now;
}

interface Props {
  state: SyncState;
  /** Changes that wait for the user's OK in Servers. */
  held: number;
  onRetry: () => void;
}

export default function SyncStatus({ state, held, onRetry }: Props) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const { running, runs, unsent, retryAt } = state;
  const last = runs[0] as SyncRun | undefined;
  const now = useNow(running?.started ?? retryAt);
  const took = running ? Math.floor((now - running.started) / 1000) : 0;
  const wait = retryAt ? Math.max(0, Math.ceil((retryAt - now) / 1000)) : 0;
  const unreadable = last?.report?.unreadable ?? 0;

  return (
    <div className="space-y-2 text-[11.5px]">
      <div role="status" className="space-y-1.5">
        {running ? (
          <div className="flex items-center gap-1.5 text-zinc-300">
            <Loader2 size={12} className="animate-spin text-primary shrink-0" />
            <span>{t(PHASES[running.phase])}</span>
            {took >= 3 && <span className="text-zinc-500">{t("{count} s", { count: took })}</span>}
          </div>
        ) : !last ? (
          <div className="text-zinc-500">{t("Not synced yet this session.")}</div>
        ) : last.outcome === "done" ? (
          <div className="flex items-start gap-1.5 text-emerald-300/90">
            <CheckCircle2 size={12} className="mt-0.5 shrink-0" />
            <span>
              {t("Last synced {time}", { time: clock(last.ended) })}
              {last.report && <span className="text-zinc-400"> · {syncResultText(last.report)}</span>}
            </span>
          </div>
        ) : syncProblemKind(last.error ?? "") === "paused" ? (
          <div className="text-amber-200/90">{syncProblemText(last.error ?? "")}</div>
        ) : (
          <div className="px-3 py-2 rounded-lg bg-rose-500/10 border border-rose-500/30 text-rose-100 text-[12px] space-y-1.5">
            <div className="flex items-start gap-2">
              <AlertTriangle size={13} className="mt-0.5 shrink-0 text-rose-300" />
              <div className="min-w-0 flex-1 space-y-1">
                <div className="break-words">
                  <span className="font-bold">
                    {last.outcome === "partly"
                      ? t("What was new came in, but your changes weren't all sent ({time}).", { time: clock(last.ended) })
                      : t("The last sync failed ({time}).", { time: clock(last.ended) })}
                  </span>{" "}
                  {syncProblemText(last.error ?? "")}
                </div>
                {syncProblemHint(last.error ?? "") && <div className="text-rose-100/75 break-words">{syncProblemHint(last.error ?? "")}</div>}
              </div>
            </div>
            <div className="flex items-center gap-3 flex-wrap pl-[21px]">
              <button onClick={onRetry} className="h-7 px-2.5 rounded-md bg-rose-500/20 border border-rose-400/30 font-bold hover:bg-rose-500/30">
                {t("Retry")}
              </button>
              {retryAt && <span className="text-rose-100/70">{t("By itself in {count} s", { count: wait })}</span>}
            </div>
          </div>
        )}
        {unsent && !running && (
          <div className="flex items-center gap-1.5 text-amber-200/90">
            <Clock size={12} className="shrink-0" /> {t("Changes made here are waiting to be sent.")}
          </div>
        )}
        {held > 0 && (
          <div className="flex items-start gap-1.5 text-amber-200/90">
            <AlertTriangle size={12} className="mt-0.5 shrink-0" />
            <span>{tn(held, "A change made elsewhere is waiting for your OK.", "{count} changes made elsewhere are waiting for your OK.")}</span>
          </div>
        )}
        {unreadable > 0 && (
          <div className="flex items-start gap-1.5 text-amber-200/90">
            <AlertTriangle size={12} className="mt-0.5 shrink-0" />
            <span>{tn(unreadable, "{count} item on the server can't be read by this device.", "{count} items on the server can't be read by this device.")}</span>
          </div>
        )}
      </div>

      {runs.length > 0 && (
        <div>
          <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} className="flex items-center gap-1 text-zinc-400 hover:text-zinc-200">
            <ChevronRight size={12} className={`transition-transform ${open ? "rotate-90" : ""}`} />
            {t("Sync history")}
          </button>
          {open && (
            <ul className="mt-1.5 max-h-72 overflow-y-auto custom-scrollbar rounded-lg border border-white/5 divide-y divide-white/5 bg-black/20">
              {runs.map((run) => <RunRow key={run.id} run={run} />)}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

function RunRow({ run }: { run: SyncRun }) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const { report, error } = run;
  const combined = report?.combined ?? 0;
  const more = !!error || !!report && report.pushed + report.pulled + combined > 0;
  return (
    <li className="px-2.5 py-1.5">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        disabled={!more}
        aria-expanded={more ? open : undefined}
        className="w-full flex items-center gap-2 text-left text-zinc-300 enabled:hover:text-white"
      >
        {error ? <AlertTriangle size={11} className="shrink-0 text-rose-300" /> : <CheckCircle2 size={11} className="shrink-0 text-emerald-400" />}
        <span className="shrink-0 tabular-nums text-zinc-500">{clock(run.ended)}</span>
        <span className="flex-1 min-w-0 truncate">{error ? syncProblemText(error) : report && syncResultText(report)}</span>
        <span className="hidden sm:inline shrink-0 text-zinc-600">{t(SOURCES[run.source])}</span>
        <ChevronRight size={11} className={`shrink-0 transition-transform ${open ? "rotate-90" : ""} ${more ? "" : "invisible"}`} />
      </button>
      {open && more && (
        <div className="pl-[19px] pt-1.5 pb-1 space-y-2">
          {error && (
            <div className="flex items-start gap-2">
              <code className="flex-1 min-w-0 break-words whitespace-pre-wrap font-mono text-[10.5px] text-rose-200/90 select-text">{error}</code>
              <button
                type="button"
                onClick={() => { void copyText(error).then(() => { setCopied(true); setTimeout(() => setCopied(false), 1500); }).catch(() => {}); }}
                className="shrink-0 flex items-center gap-1 text-zinc-400 hover:text-zinc-100"
              >
                <Copy size={11} /> {copied ? t("Copied") : t("Copy")}
              </button>
            </div>
          )}
          {report && <ItemList title={t("Sent")} list={report.sent} />}
          {report && <ItemList title={t("Received")} list={report.received} />}
          {combined > 0 && (
            <p className="text-zinc-500">
              {tn(combined, "{count} item was changed here and on another device; both changes were kept.", "{count} items were changed here and on another device; both changes were kept.")}
            </p>
          )}
        </div>
      )}
    </li>
  );
}

function ItemList({ title, list }: { title: string; list: SyncItems }) {
  const t = useT();
  if (list.count === 0) return null;
  return (
    <div>
      <div className="text-[10.5px] text-zinc-500">{title}</div>
      <ul>
        {list.items.map((item, i) => {
          const Icon = ICONS[item.kind] ?? FileText;
          return (
            <li key={i} className="flex items-center gap-1.5 text-zinc-300">
              <Icon size={11} aria-hidden className="shrink-0 text-zinc-500" />
              <span className="truncate">{item.name || t("Untitled")}</span>
              <span className="shrink-0 text-zinc-500">{t(WHAT[item.what])}</span>
              {item.secret && item.what !== "deleted" && (
                <span className="shrink-0 flex items-center gap-1 text-primary/80"><KeyRound size={10} aria-hidden /> {t("with its password or key")}</span>
              )}
            </li>
          );
        })}
      </ul>
      {list.count > list.items.length && <div className="text-zinc-500">{t("+{count} more", { count: list.count - list.items.length })}</div>}
    </div>
  );
}

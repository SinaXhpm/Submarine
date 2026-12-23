import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ShieldAlert, X } from "lucide-react";
import { useFocusTrap } from "../ui/confirm";
import { isMove } from "../util/held";
import { segments } from "../util/hiddenChars";
import { ExactSegments } from "./ai/ExactText";
import { t, useT } from "../i18n";

// What this device holds back until its user allows it: a change someone else
// made in a shared profile that would act on its own here, or what a profile
// imported from elsewhere would do (see src-tauri/src/approvals.rs). Opened from
// the notice above the server list.

type HeldServer = {
  id: number;
  name: string;
  run_on_connect?: string;
  run_on_connect_every?: boolean;
  edited_by?: string | null;
  held?: string[];
  moved_to?: string | null;
};

/** A move first (it's why the rest is held), then commands (they run in a shell), autostart, forwards, monitor commands. */
const rank = (item: string) =>
  isMove(item) ? 0 : item === "run_on_connect" ? 1 : item === "autostart" ? 2 : item.startsWith("tunnel:") ? 3 : 4;
const byRank = (a: string, b: string) => rank(a) - rank(b) || a.localeCompare(b);

/** One held item, in words, with the text it would run when there is one. */
function describe(item: string, server: HeldServer): { what: string; detail?: string } {
  if (isMove(item)) {
    return {
      what: t("Now connects to {address}", { address: server.moved_to || t("a new address") }),
      detail: t("It connected to {address}. Opening it asks you first.", { address: item.slice("moved:".length) }),
    };
  }
  if (item === "run_on_connect") {
    const what = server.run_on_connect_every
      ? t("Types these commands into your terminal when you connect, and into each new terminal you open")
      : t("Types these commands into your terminal when you connect");
    return { what, detail: server.run_on_connect || "" };
  }
  if (item === "autostart") {
    return { what: t("Connects by itself when you unlock this profile") };
  }
  if (item.startsWith("tunnel:")) {
    const [kind, local, remote] = item.slice("tunnel:".length).split("|");
    if (kind === "D") return { what: t("SOCKS proxy on {local}", { local }), detail: t("Programs set to use it reach the network through the server.") };
    if (kind === "L") return { what: t("Local forward {local} → {remote}", { local, remote }), detail: t("Connections to that address on this computer go through the server to the target.") };
    if (kind === "R") return { what: t("Remote forward: the server listens on {local} and sends connections to {remote}", { local, remote }), detail: t("Whoever reaches that port on the server reaches this side.") };
    return { what: t("Forward {forward}", { forward: item.slice("tunnel:".length) }) };
  }
  if (item.startsWith("metric:")) {
    return { what: t("Monitor command, run on the server at every check"), detail: item.slice("metric:".length) };
  }
  return { what: item };
}

export function HeldReview({ servers, onAllow, onClose }: {
  servers: HeldServer[];
  /** Allows `items` of the server as it is shown here; false when a sync
   *  changed it meanwhile (or it failed), and nothing was allowed. */
  onAllow: (server: HeldServer, items: string[]) => Promise<boolean>;
  onClose: () => void;
}) {
  const t = useT();
  const panelRef = useRef<HTMLDivElement | null>(null);
  useFocusTrap(1, panelRef);
  const [busy, setBusy] = useState(false);
  // The names of the servers whose change wasn't allowed at the last try.
  const [notAllowed, setNotAllowed] = useState<string[]>([]);
  const held = servers.filter((s) => (s.held || []).length > 0);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); onClose(); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Everything allowed: nothing left to review.
  useEffect(() => {
    if (held.length === 0) onClose();
  }, [held.length, onClose]);

  // What is listed here, as it is listed: never "all there is", which may be
  // more by now.
  const allow = async (list: { server: HeldServer; items: string[] }[]) => {
    setBusy(true);
    const failed: string[] = [];
    try {
      for (const { server, items } of list) if (!(await onAllow(server, items))) failed.push(server.name);
    } finally {
      setNotAllowed(failed);
      setBusy(false);
    }
  };

  // An imported profile holds all its servers: one OK for all of them.
  const allowEverything = () => allow(held.map((server) => ({ server, items: server.held || [] })));

  return createPortal(
    <div className="fixed inset-0 z-[9998] bg-black/60 backdrop-blur-sm flex items-center justify-center p-4" onClick={onClose}>
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="held-review-title"
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-[560px] max-h-[80vh] flex flex-col bg-shade-121214 border border-white/10 rounded-xl shadow-2xl font-mono text-[12px] animate-in zoom-in-95 fade-in duration-150"
      >
        <div className="flex items-start justify-between gap-3 p-4 pb-2">
          <div className="flex items-center gap-2">
            <ShieldAlert size={14} className="text-amber-400" />
            <span id="held-review-title" className="text-[12px] font-semibold text-zinc-200">
              {t("Waiting for your OK")}
            </span>
          </div>
          <button aria-label={t("Close")} onClick={onClose} className="text-zinc-500 hover:text-white shrink-0">
            <X size={12} />
          </button>
        </div>
        <p className="px-4 pb-3 text-[12px] text-zinc-400 leading-relaxed">
          {t("These came from someone you share this profile with, or from a profile file you imported. Until you allow one, it doesn't run on this device: commands aren't typed, forwards stay stopped, autostart doesn't connect and monitor commands don't run. Allowing counts for this device only.")}
        </p>
        {notAllowed.length > 0 && (
          <p role="alert" className="mx-4 mb-3 rounded border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-[11.5px] text-rose-200 leading-relaxed">
            {t("Not allowed, because it was changed again meanwhile: {names}. Look at it again.", { names: notAllowed.join(", ") })}
          </p>
        )}
        <div className="flex-1 overflow-y-auto custom-scrollbar px-4 pb-2 space-y-3">
          {held.map((s) => (
            <section key={s.id} aria-label={s.name} className="rounded-lg border border-white/10 bg-white/[0.02] p-3">
              <div className="flex items-center justify-between gap-2 mb-2">
                <div className="min-w-0">
                  <div className="text-[12.5px] font-bold text-zinc-100 truncate">{s.name}</div>
                  {s.edited_by && <div className="text-[10.5px] text-zinc-500 truncate">{t("last changed by {name}", { name: s.edited_by })}</div>}
                </div>
                {(s.held || []).length > 1 && (
                  <button
                    disabled={busy}
                    onClick={() => allow([{ server: s, items: s.held || [] }])}
                    className="shrink-0 px-2.5 h-7 rounded text-[11.5px] font-semibold bg-white/[0.04] border border-white/10 text-zinc-300 hover:bg-white/[0.08] hover:text-white disabled:opacity-50"
                  >
                    {t("Allow all")}
                  </button>
                )}
              </div>
              <ul className="space-y-2">
                {[...(s.held || [])].sort(byRank).map((item) => {
                  const d = describe(item, s);
                  return (
                    <li key={item} className="flex items-start justify-between gap-3">
                      <div className="min-w-0 flex-1">
                        <div className="text-[12px] text-zinc-200 break-words">{d.what}</div>
                        {d.detail && (
                          item === "run_on_connect" || item.startsWith("metric:") ? (
                            <pre className="mt-1 max-h-32 overflow-auto custom-scrollbar rounded bg-black/40 border border-white/5 px-2 py-1 text-[11px] text-amber-200/90 whitespace-pre-wrap break-all"><ExactSegments segs={segments(d.detail)} /></pre>
                          ) : (
                            <div className="mt-0.5 text-[11px] text-zinc-500">{d.detail}</div>
                          )
                        )}
                      </div>
                      <button
                        disabled={busy}
                        onClick={() => allow([{ server: s, items: [item] }])}
                        aria-label={t("Allow: {what}", { what: d.what })}
                        className="shrink-0 px-2.5 h-7 rounded text-[11.5px] font-semibold bg-primary/15 border border-primary/40 text-primary hover:bg-primary/25 disabled:opacity-50"
                      >
                        {t("Allow")}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </section>
          ))}
        </div>
        <div className="flex justify-end gap-2 p-4 pt-2">
          {held.length > 1 && (
            <button
              disabled={busy}
              onClick={allowEverything}
              className="px-3 h-8 rounded text-[12px] font-semibold bg-primary/15 border border-primary/40 text-primary hover:bg-primary/25 disabled:opacity-50"
            >
              {t("Allow everything")}
            </button>
          )}
          <button
            onClick={onClose}
            data-default-focus
            className="px-3 h-8 rounded text-[12px] font-semibold bg-white/[0.04] border border-white/10 text-zinc-300 hover:bg-white/[0.08] hover:text-white"
          >
            {t("Close")}
          </button>
        </div>
      </div>
    </div>,
    document.body
  );
}

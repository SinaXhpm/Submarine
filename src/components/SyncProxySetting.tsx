import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, CheckCircle2, Loader2 } from "lucide-react";
import { useT } from "../i18n";
import { syncProblemKind, syncProblemText } from "../util/syncStatus";
import ProxyEditor, { draftOf, proxyIncomplete, proxyOf, type ProxyDraft } from "./ProxyEditor";
import { hostOf, type CloudConfigView } from "./SyncServerSetting";

// Settings, Cloud sync: the proxy that sync, the sign-in and sharing go
// through on this device. The same setting as under "Change" in the Cloud
// panel, where nobody looks for it with a profile open. The server itself is
// only changed there, since another one signs this device out.

interface Props {
  /** It changed: a sync that failed for want of it can go again. */
  onSaved: () => void;
}

export default function SyncProxySetting({ onSaved }: Props) {
  const t = useT();
  const [view, setView] = useState<CloudConfigView | null>(null);
  const [draft, setDraft] = useState<ProxyDraft | null>(null);
  const [busy, setBusy] = useState<"test" | "save" | null>(null);
  const [note, setNote] = useState<{ ok: boolean; text: string; detail?: string } | null>(null);

  useEffect(() => {
    let gone = false;
    invoke<CloudConfigView>("cloud_get_config")
      .then((v) => { if (!gone) { setView(v); setDraft(draftOf(v.proxy)); } })
      .catch((e) => { if (!gone) setNote({ ok: false, text: String(e) }); });
    return () => { gone = true; };
  }, []);

  if (!view || !draft) return note && <p className="text-[12px] text-rose-300 break-words">{note.text}</p>;

  const host = hostOf(view.server);
  const proxy = proxyOf(draft);
  const saved = draftOf(view.proxy);
  const changed = draft.mode !== saved.mode || proxy.url !== proxyOf(saved).url;
  const failed = (e: unknown) => {
    const error = String(e);
    const known = syncProblemKind(error) !== "other";
    setNote({ ok: false, text: known ? syncProblemText(error) : error.replace(/^\[[A-Z_]+\]\s*/, ""), detail: known ? error : undefined });
  };

  const test = async () => {
    setBusy("test");
    setNote(null);
    try {
      const ms = await invoke<number>("cloud_test_connection", { server: view.server, proxy, cert: view.cert });
      setNote({ ok: true, text: t("{host} answered in {count} ms.", { host, count: ms }) });
    } catch (e) { failed(e); } finally { setBusy(null); }
  };
  const save = async () => {
    setBusy("save");
    setNote(null);
    try {
      // The server as it is, so the sign-in stays.
      const now = await invoke<CloudConfigView>("cloud_set_config", { server: view.is_custom ? view.server : "", proxy, cert: view.cert });
      setView(now);
      setDraft(draftOf(now.proxy));
      setNote({ ok: true, text: t("Saved. Sync goes this way from now on.") });
      onSaved();
    } catch (e) { failed(e); } finally { setBusy(null); }
  };

  return (
    <div className="space-y-3">
      <div>
        <div className="text-sm font-semibold text-zinc-100">{t("Proxy for cloud sync")}</div>
        <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
          {t("For networks that only let you out through a proxy. Syncing, signing in and sharing use it; connections to your servers don't. System takes what this device is set to.")}
        </p>
      </div>
      <ProxyEditor draft={draft} disabled={!!busy} onChange={(d) => { setDraft(d); setNote(null); }} />
      {note && (
        <div role="status" className={`flex items-start gap-1.5 text-[12px] ${note.ok ? "text-emerald-300/90" : "text-rose-300"}`}>
          {note.ok ? <CheckCircle2 size={13} className="mt-0.5 shrink-0" /> : <AlertTriangle size={13} className="mt-0.5 shrink-0" />}
          <div className="min-w-0 break-words">
            {note.text}
            {note.detail && <div className="font-mono text-[10.5px] text-rose-200/70 select-text">{note.detail}</div>}
          </div>
        </div>
      )}
      <div className="flex items-center justify-end gap-2">
        <button
          type="button"
          onClick={test}
          disabled={!!busy || proxyIncomplete(draft)}
          className="h-9 px-4 rounded-xl bg-white/5 border border-white/10 text-zinc-200 text-[12px] font-semibold hover:bg-white/10 disabled:opacity-40 flex items-center gap-1.5"
        >
          {busy === "test" && <Loader2 size={12} className="animate-spin" />} {t("Test")}
        </button>
        <button
          type="button"
          onClick={save}
          disabled={!!busy || !changed || proxyIncomplete(draft)}
          className="h-9 px-4 rounded-xl bg-primary text-black text-[12px] font-bold disabled:opacity-40 flex items-center gap-1.5"
        >
          {busy === "save" && <Loader2 size={12} className="animate-spin" />} {t("Save")}
        </button>
      </div>
    </div>
  );
}

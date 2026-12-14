import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Server, AlertTriangle, ChevronRight, ShieldCheck } from "lucide-react";
import { useConfirm } from "../ui/confirm";
import { tk, useT } from "../i18n";

// Self-hosting: which server cloud sync uses, and an optional proxy. Shown at
// the end of the Cloud panel, one line until "Change". The backend checks and
// saves the settings (`cloud_config.rs`). Another server signs this device
// out, since a sign-in only counts on the server that issued it, and every
// profile stays with the server it syncs with.

export type ProxyMode = "system" | "direct" | "manual";
export interface ProxyConfig { mode: ProxyMode; url: string; }
export interface CloudConfigView {
  /** The server in use. */
  server: string;
  default_server: string;
  is_custom: boolean;
  proxy: ProxyConfig;
  /** The certificate accepted for the server in use ("SHA256:<base64>"), or "". */
  cert: string;
  /** Why the saved settings couldn't be used, when they couldn't. */
  load_error: string | null;
}

// "https://sync.example.com:8443" → "sync.example.com:8443".
export const hostOf = (url: string) => {
  try { return new URL(url).host || url; } catch { return url; }
};

// "SHA256:<base64>" → "AB:CD:…", the form `openssl x509 -noout -fingerprint
// -sha256` prints, for comparing with the server's own.
export const fingerprintHex = (fingerprint: string) => {
  try {
    const b64 = fingerprint.replace(/^SHA256:/, "");
    const bytes = atob(b64 + "=".repeat((4 - (b64.length % 4)) % 4));
    return [...bytes].map((c) => c.charCodeAt(0).toString(16).toUpperCase().padStart(2, "0")).join(":");
  } catch {
    return fingerprint;
  }
};

// A self-hosted https server's certificate that no public certificate
// authority vouches for comes back from the check as one of these, with its
// fingerprint, for the user to compare and accept (cloud_config.rs).
const CERT_REFUSED = /^\[CLOUD\] (UNTRUSTED_CERT|CERT_CHANGED): (SHA256:[A-Za-z0-9+/]+)/;
const SERVER_CERT_COMMAND = "openssl x509 -in cert.pem -noout -fingerprint -sha256";

interface Props {
  view: CloudConfigView;
  signedIn: boolean;
  onChanged: (view: CloudConfigView, serverChanged: boolean) => void;
}

const PROXY_MODES: { mode: ProxyMode; label: string }[] = [
  { mode: "system", label: tk("System") },
  { mode: "direct", label: tk("None") },
  { mode: "manual", label: tk("Manual") },
];

const SyncServerSetting = ({ view, signedIn, onChanged }: Props) => {
  const t = useT();
  const confirm = useConfirm();
  const [editing, setEditing] = useState(false);
  const [server, setServer] = useState("");
  const [proxy, setProxy] = useState<ProxyConfig>(view.proxy);
  const [proxyOpen, setProxyOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const startEdit = () => {
    setServer(view.is_custom ? view.server : "");
    setProxy(view.proxy);
    setProxyOpen(view.proxy.mode !== "system");
    setError(null);
    setEditing(true);
  };

  // The user compares a certificate no public authority vouches for with the
  // server's own, and accepts it or not. A changed one is asked about as a
  // possible attack.
  const acceptCert = (host: string, fingerprint: string, changed: boolean) => {
    const hex = fingerprintHex(fingerprint);
    return changed
      ? confirm({
          title: t("Certificate has CHANGED"),
          message: [
            t("The host '{host}' is presenting a different certificate than the one you trusted before. This is what a man-in-the-middle attack looks like — but it can also mean the server admin renewed the certificate.", { host }),
            t("New {keyType} fingerprint: {fingerprint}", { keyType: "SHA-256", fingerprint: hex }),
            `${t("Verify the new fingerprint out-of-band (call the admin, check the server console) before accepting.")}\n${SERVER_CERT_COMMAND}`,
          ].join("\n\n"),
          okLabel: t("Accept new certificate"),
          destructive: true,
          safeDefault: true,
        })
      : confirm({
          title: t("Trust this certificate?"),
          message: [
            `${t("The authenticity of host '{host}' can't be established.", { host })}\n${t("{keyType} fingerprint is {fingerprint}.", { keyType: "SHA-256", fingerprint: hex })}`,
            `${t("No public certificate authority vouches for it. Compare the fingerprint with the server's own before you trust it: from then on, only this certificate is taken for this server. On the server, this shows it:")}\n${SERVER_CERT_COMMAND}`,
          ].join("\n\n"),
          okLabel: t("Trust"),
          safeDefault: true,
        });
  };

  // A self-hosted server has to answer before it is saved, and then the user
  // confirms where their password will go. Back to the default only asks when
  // it signs this device out.
  const save = async (input: string) => {
    setError(null);
    const custom = input.trim();
    const changing = custom
      ? custom.replace(/\/+$/, "").toLowerCase() !== view.server.toLowerCase()
      : view.is_custom;
    // The certificate accepted for this server so far, if it stays.
    let cert = custom && !changing ? view.cert : "";
    if (custom) {
      setBusy(true);
      // At most one certificate to accept: one that changes again right after
      // is an error, not a second question.
      for (let asked = false; ; asked = true) {
        try {
          await invoke<number>("cloud_test_connection", { server: custom, proxy, cert });
          break;
        } catch (e) {
          const refused = CERT_REFUSED.exec(String(e));
          if (refused && !asked) {
            setBusy(false);
            if (!(await acceptCert(hostOf(custom), refused[2], refused[1] === "CERT_CHANGED"))) return;
            cert = refused[2];
            setBusy(true);
            continue;
          }
          setError(t("{host} didn't answer: {error}", { host: hostOf(custom), error: String(e) }));
          setBusy(false);
          return;
        }
      }
      setBusy(false);
    }
    const signOut = changing && signedIn;
    if (changing && custom) {
      if (!(await confirm({
        title: t("Use {host}?", { host: hostOf(custom) }),
        message: signOut
          ? t("Your email and password go to {host} when you sign in, and your profiles' encrypted data when they sync. Only use a server you trust.\n\nThis signs you out on this device. Your profiles keep syncing with the server they sync with now.", { host: hostOf(custom) })
          : t("Your email and password go to {host} when you sign in, and your profiles' encrypted data when they sync. Only use a server you trust.", { host: hostOf(custom) }),
        okLabel: t("Use this server"),
      }))) return;
    } else if (signOut && !(await confirm({
      title: t("Use the default server?"),
      message: t("This signs you out on this device. Your profiles keep syncing with the server they sync with now."),
      okLabel: t("Use the default"),
    }))) return;
    setBusy(true);
    try {
      const saved = await invoke<CloudConfigView>("cloud_set_config", { server: custom, proxy, cert });
      setEditing(false);
      onChanged(saved, saved.server !== view.server);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const input =
    "w-full h-9 px-3 bg-zinc-900/60 border border-white/10 rounded-lg text-[12.5px] font-mono text-zinc-50 placeholder:text-zinc-600 outline-none focus:border-primary/50 disabled:opacity-50";
  const proxyLabel = proxy.mode === "manual" ? (proxy.url ? hostOf(proxy.url) : t("Manual")) : t(PROXY_MODES.find((m) => m.mode === proxy.mode)!.label);

  return (
    <div className="mt-2 pt-3 border-t border-white/5 text-[11.5px] text-zinc-500 space-y-2">
      {view.load_error && (
        <p className="text-amber-300/90 flex items-start gap-1.5">
          <AlertTriangle size={12} className="mt-0.5 shrink-0" />
          <span className="break-words">{view.load_error}</span>
        </p>
      )}
      {!editing ? (
        <div className="flex items-center gap-2 min-w-0">
          <Server size={12} className="shrink-0" />
          <span className="shrink-0">{t("Sync server:")}</span>
          <span className={`font-mono truncate ${view.is_custom ? "text-primary" : "text-zinc-400"}`} title={view.server}>
            {hostOf(view.server)}
          </span>
          {view.is_custom && <span className="text-zinc-600 shrink-0">{t("(custom)")}</span>}
          {view.cert && (
            <span
              className="shrink-0 text-zinc-500"
              title={t("Accepted certificate: {fingerprint}", { fingerprint: fingerprintHex(view.cert) })}
              aria-label={t("Accepted certificate: {fingerprint}", { fingerprint: fingerprintHex(view.cert) })}
            >
              <ShieldCheck size={12} />
            </span>
          )}
          <button onClick={startEdit} className="ml-auto shrink-0 hover:text-primary">
            {t("Change")}
          </button>
        </div>
      ) : (
        <div className="space-y-2">
          <input
            value={server}
            onChange={(e) => setServer(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && !busy && save(server)}
            placeholder={t("{host} (default)", { host: hostOf(view.default_server) })}
            disabled={busy}
            className={input}
            aria-label={t("Sync server URL")}
            autoFocus
          />
          <p className="text-zinc-600">{t("Empty for the default. Use https:// (http:// only for localhost).")}</p>

          <button
            type="button"
            onClick={() => setProxyOpen(!proxyOpen)}
            aria-expanded={proxyOpen}
            className="flex items-center gap-1 hover:text-zinc-300"
          >
            <ChevronRight size={12} className={`transition-transform ${proxyOpen ? "rotate-90" : ""}`} />
            {t("Proxy: {mode}", { mode: proxyLabel })}
          </button>
          {proxyOpen && (
            <div className="pl-4 space-y-2">
              <div role="radiogroup" aria-label={t("Proxy")} className="grid grid-cols-3 gap-1">
                {PROXY_MODES.map((m) => (
                  <button
                    key={m.mode}
                    type="button"
                    role="radio"
                    aria-checked={proxy.mode === m.mode}
                    disabled={busy}
                    onClick={() => setProxy({ ...proxy, mode: m.mode })}
                    className={`h-7 rounded border transition-colors disabled:opacity-50 ${
                      proxy.mode === m.mode
                        ? "bg-primary/15 border-primary/40 text-zinc-100"
                        : "bg-white/[0.04] border-white/10 text-zinc-400 hover:bg-white/[0.08]"
                    }`}
                  >
                    {t(m.label)}
                  </button>
                ))}
              </div>
              {proxy.mode === "manual" && (
                <input
                  value={proxy.url}
                  onChange={(e) => setProxy({ ...proxy, url: e.target.value })}
                  placeholder={t("socks5h://127.0.0.1:1080 or http://user:pw@proxy:3128")}
                  disabled={busy}
                  className={input}
                  aria-label={t("Proxy address")}
                />
              )}
            </div>
          )}

          {error && <p className="text-rose-300 break-words">{error}</p>}
          <div className="flex items-center gap-2 justify-end">
            {view.is_custom && (
              <button onClick={() => save("")} disabled={busy} className="mr-auto hover:text-primary disabled:opacity-50">
                {t("Reset to default")}
              </button>
            )}
            <button
              onClick={() => { setEditing(false); setError(null); }}
              disabled={busy}
              className="h-7 px-3 rounded bg-white/5 border border-white/10 text-zinc-300 hover:bg-white/10 disabled:opacity-50"
            >
              {t("Cancel")}
            </button>
            <button
              onClick={() => save(server)}
              disabled={busy}
              className="h-7 px-3 rounded bg-primary text-black font-bold disabled:opacity-50"
            >
              {busy ? t("Checking…") : t("Save")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
};

export default SyncServerSetting;

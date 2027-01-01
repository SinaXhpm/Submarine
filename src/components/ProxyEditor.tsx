import { t, tk, useT } from "../i18n";

// The proxy cloud sync goes through (`cloud_config.rs`), as fields. The
// backend takes one address, `scheme://user:password@host:port`. Used by the
// Cloud panel on the profile picker and by Settings.

export type ProxyMode = "system" | "direct" | "manual";
export interface ProxyConfig { mode: ProxyMode; url: string; }

export interface ProxyFields { type: "http" | "https" | "socks5"; host: string; port: string; user: string; password: string; }
/** The setting while it is edited: each keystroke is kept as typed. */
export interface ProxyDraft { mode: ProxyMode; fields: ProxyFields; }

const TYPES: { id: ProxyFields["type"]; label: string; port: string }[] = [
  { id: "http", label: "HTTP", port: "3128" },
  { id: "https", label: "HTTPS", port: "443" },
  { id: "socks5", label: "SOCKS5", port: "1080" },
];
const MODES: { mode: ProxyMode; label: string }[] = [
  { mode: "system", label: tk("System") },
  { mode: "direct", label: tk("None") },
  { mode: "manual", label: tk("Manual") },
];
const EMPTY: ProxyFields = { type: "http", host: "", port: "", user: "", password: "" };

const decoded = (s: string) => { try { return decodeURIComponent(s); } catch { return s; } };

/** An address as the backend keeps it, or as someone pastes it. Null: no such. */
export function parseProxyUrl(url: string): ProxyFields | null {
  const m = /^(https?|socks5h?):\/\/(?:([^@/]*)@)?(\[[^\]]+\]|[^:/?#@]+)(?::(\d+))?\/?$/i.exec(url.trim());
  if (!m) return null;
  const scheme = m[1].toLowerCase();
  const [user, ...rest] = (m[2] ?? "").split(":");
  // The backend writes an address without the port when it is the scheme's own.
  const port = m[4] ?? (scheme === "http" ? "80" : scheme === "https" ? "443" : "1080");
  return { type: scheme.startsWith("socks") ? "socks5" : (scheme as "http" | "https"), host: m[3], port, user: decoded(user), password: decoded(rest.join(":")) };
}

/** With what stands in the host box sorted out: a whole address, or
 *  "host:port", is pasted or typed there just as often. */
export function tidyProxy(f: ProxyFields): ProxyFields {
  const host = f.host.trim();
  const whole = parseProxyUrl(host);
  if (whole) return { ...whole, user: whole.user || f.user, password: whole.password || f.password };
  const pair = /^(\[[^\]]+\]|[^:\s]+):(\d{1,5})$/.exec(host);
  return pair ? { ...f, host: pair[1], port: pair[2] } : { ...f, host };
}

export function proxyUrl(fields: ProxyFields): string {
  const f = tidyProxy(fields);
  const host = f.host;
  if (!host) return "";
  // encodeURIComponent leaves these, and a URL's login can't have them bare.
  const enc = (s: string) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase());
  const login = f.user || f.password ? `${enc(f.user)}${f.password ? ":" + enc(f.password) : ""}@` : "";
  const bare = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const port = f.port.trim() || TYPES.find((x) => x.id === f.type)!.port;
  // "socks5h" says it outright: the proxy looks the server's name up.
  return `${f.type === "socks5" ? "socks5h" : f.type}://${login}${bare}:${port}`;
}

export const draftOf = (proxy: ProxyConfig): ProxyDraft => ({ mode: proxy.mode, fields: parseProxyUrl(proxy.url) ?? EMPTY });
export const proxyOf = (draft: ProxyDraft): ProxyConfig => ({ mode: draft.mode, url: draft.mode === "manual" ? proxyUrl(draft.fields) : "" });
/** Nothing to save or test yet. */
export const proxyIncomplete = (draft: ProxyDraft) => draft.mode === "manual" && !draft.fields.host.trim();
/** "http://host:port", without the login, or the mode's name. */
export function proxyLabel(draft: ProxyDraft): string {
  if (draft.mode !== "manual" || !draft.fields.host.trim()) return t(MODES.find((m) => m.mode === draft.mode)!.label);
  return proxyUrl({ ...draft.fields, user: "", password: "" }).replace("socks5h:", "socks5:");
}

interface Props {
  draft: ProxyDraft;
  disabled?: boolean;
  onChange: (draft: ProxyDraft) => void;
}

export default function ProxyEditor({ draft, disabled, onChange }: Props) {
  const t = useT();
  const { mode, fields } = draft;
  const set = (change: Partial<ProxyFields>) => onChange({ mode, fields: { ...fields, ...change } });
  const input =
    "w-full min-w-0 h-9 px-3 bg-zinc-900/60 border border-white/10 rounded-lg text-[12.5px] font-mono text-zinc-50 placeholder:text-zinc-600 outline-none focus:border-primary/50 disabled:opacity-50";
  const choice = (on: boolean) =>
    `h-8 rounded border text-[12px] transition-colors disabled:opacity-50 ${on ? "bg-primary/15 border-primary/40 text-zinc-100" : "bg-white/[0.04] border-white/10 text-zinc-400 hover:bg-white/[0.08]"}`;
  const plain = { autoCapitalize: "off", autoCorrect: "off", autoComplete: "off", spellCheck: false, disabled };
  return (
    <div className="space-y-2">
      <div role="radiogroup" aria-label={t("Proxy")} className="grid grid-cols-3 gap-1">
        {MODES.map((m) => (
          <button key={m.mode} type="button" role="radio" aria-checked={mode === m.mode} disabled={disabled} onClick={() => onChange({ mode: m.mode, fields })} className={choice(mode === m.mode)}>
            {t(m.label)}
          </button>
        ))}
      </div>
      {mode === "manual" && (
        <>
          <div role="radiogroup" aria-label={t("Type")} className="grid grid-cols-3 gap-1">
            {TYPES.map((x) => (
              <button key={x.id} type="button" role="radio" aria-checked={fields.type === x.id} disabled={disabled} onClick={() => set({ type: x.id })} className={choice(fields.type === x.id)}>
                {x.label}
              </button>
            ))}
          </div>
          <div className="grid grid-cols-[1fr_5.5rem] gap-1.5">
            <input {...plain} value={fields.host} onChange={(e) => set({ host: e.target.value })} onBlur={() => onChange({ mode, fields: tidyProxy(fields) })} placeholder={t("Proxy address")} aria-label={t("Proxy address")} className={input} />
            <input
              {...plain}
              value={fields.port}
              onChange={(e) => set({ port: e.target.value.replace(/\D/g, "").slice(0, 5) })}
              inputMode="numeric"
              placeholder={TYPES.find((x) => x.id === fields.type)!.port}
              aria-label={t("Port")}
              className={input}
            />
          </div>
          <div className="grid grid-cols-2 gap-1.5">
            <input {...plain} value={fields.user} onChange={(e) => set({ user: e.target.value })} placeholder={t("Username")} aria-label={t("Username")} className={input} />
            <input {...plain} type="password" autoComplete="new-password" value={fields.password} onChange={(e) => set({ password: e.target.value })} placeholder={t("Password")} aria-label={t("Password")} className={input} />
          </div>
          <p className="text-[11px] text-zinc-500">{t("Leave the username and password empty if the proxy doesn't ask for them.")}</p>
        </>
      )}
    </div>
  );
}

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ExternalLink, KeyRound, List, Loader2, MessagesSquare, Pencil, PlugZap, Plus, Sparkles, Star, Trash2 } from "lucide-react";
import { useConfirm } from "../../ui/confirm";
import {
  ai, effortChoices, effortLabel, errText, inputFrom, nearby, PRESETS, presetFor,
  type Kind, type Profile, type ProviderInput, type ProviderView, type Route,
} from "../../util/aiApi";
import { IS_MOBILE } from "../../util/platform";
import { ChatGptButton, ChatGptMark, openUsage, useChatGptSignIn, WaitingForBrowser } from "./ChatGpt";
import { forgetModels, ModelList, useModels } from "./ModelMenu";

// Settings → AI: the providers the assistant talks to, each with its
// key, or its ChatGPT sign-in. Every save goes through the backend; the key
// never comes back, only whether one is set.

const KIND_LABEL: Record<Kind, string> = { anthropic: "Anthropic", openai: "OpenAI", chatgpt: "ChatGPT plan", compat: "OpenAI-compatible" };
const PROFILE_LABEL: Record<Profile, string> = {
  open_router: "OpenRouter", deep_seek: "DeepSeek", groq: "Groq", gemini: "Gemini", ollama: "Ollama",
  lm_studio: "LM Studio", open_ai_chat: "OpenAI (Chat Completions)", custom: "Other",
};

const emptyInput = (): ProviderInput => ({
  id: null, name: "Anthropic", kind: "anthropic", profile: null, base_url: "https://api.anthropic.com",
  key: { action: "keep" }, model: "claude-opus-5-5",
  defaults: { effort: "medium", max_tokens: 64000, show_reasoning: true, fallback: true },
  context_tokens: null, allow_data_collection: false, route: { mode: "system" }, is_default: false,
});

/** The address as typed, once it is an http or https URL. */
const parseUrl = (s: string): URL | null => {
  try {
    const u = new URL(s.trim());
    return u.protocol === "http:" || u.protocol === "https:" ? u : null;
  } catch {
    return null;
  }
};

/** Whether the provider's name and address are part of what the user has to
 *  fill in: a server of their own, or an address changed from its preset's. */
const ownAddress = (f: ProviderInput): boolean => {
  if (f.kind === "chatgpt") return false;
  if (f.kind === "compat" && (f.profile === "ollama" || f.profile === "lm_studio" || f.profile === "custom" || f.profile === "open_ai_chat")) return true;
  return f.base_url.replace(/\/+$/, "") !== presetFor(f.kind, f.profile)?.base;
};

/** Where a saved provider's key goes. */
const keyPlace = (v: ProviderView) => ({ host: v.host, plain: v.plain_http, route: v.route });

/** Whether two connections are the same one. */
const sameRoute = (a: Route, b: Route): boolean => {
  if (a.mode === "manual") return b.mode === "manual" && a.url === b.url;
  if (a.mode === "server") return b.mode === "server" && a.server_uuid === b.server_uuid;
  return a.mode === b.mode;
};

/** What a provider still needs before a chat can use it (null: nothing). */
const missing = (p: ProviderView): string | null => {
  if (p.kind === "chatgpt" && !p.account?.signed_in) return "Signed out";
  if (p.kind === "chatgpt" && !p.account?.plan) return "Not allowed to use your plan yet";
  if (p.kind !== "compat" && !p.has_key) return "No API key";
  return p.model ? null : "No model picked";
};

const field = "w-full h-10 sm:h-9 px-3 bg-zinc-950 border border-white/10 rounded-lg text-[13px] text-zinc-100 focus:outline-none focus:border-primary/50";
const label = "text-[12px] font-semibold text-zinc-500";
const smallBtn = "h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold border transition-all flex items-center gap-1.5 disabled:opacity-40";
const quietBtn = `${smallBtn} border-white/10 text-zinc-300 hover:bg-white/5`;
const rowIcon = "h-10 w-10 sm:h-8 sm:w-8 shrink-0 flex items-center justify-center rounded-lg text-zinc-400 hover:text-zinc-100 hover:bg-white/5";

const Switch = ({ on, onChange, label: aria }: { on: boolean; onChange: (v: boolean) => void; label: string }) => (
  <button
    type="button"
    role="switch"
    aria-label={aria}
    aria-checked={on}
    onClick={() => onChange(!on)}
    className={`relative shrink-0 w-11 h-6 rounded-full transition-colors before:absolute before:-inset-y-2 before:inset-x-0 before:content-[''] ${on ? "bg-primary" : "bg-zinc-700"}`}
  >
    <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? "left-[22px]" : "left-0.5"}`} />
  </button>
);

const SwitchRow = ({ text, on, onChange, label: aria }: { text: string; on: boolean; onChange: (v: boolean) => void; label?: string }) => (
  <div className="flex items-center justify-between gap-3">
    <span className="text-[12px] text-zinc-300">{text}</span>
    <Switch on={on} label={aria ?? text} onChange={onChange} />
  </div>
);

/** What most people never need, folded away. */
const Advanced = ({ children, open }: { children: ReactNode; open: boolean }) => (
  <details open={open} className="group/adv rounded-xl border border-white/5 bg-white/[0.02]">
    <summary className="cursor-pointer select-none list-none px-3 min-h-10 sm:min-h-9 flex items-center gap-1.5 text-[12px] font-semibold text-zinc-400 hover:text-zinc-200">
      <ChevronDown size={13} className="transition-transform group-open/adv:rotate-0 -rotate-90" /> Advanced
    </summary>
    <div className="px-3 pb-3 pt-1 space-y-3">{children}</div>
  </details>
);

interface Props {
  /** The saved servers, for "Through one of my servers…". Read here when not given (the AI tab and page). */
  servers?: any[];
  onOpenChats?: () => void;
  /** Inside the AI tab or page: the card alone, without the Settings section's heading. */
  embedded?: boolean;
  /** The providers as they are after each change, for a view that lists them too. */
  onChanged?: (providers: ProviderView[]) => void;
}

export const AiSettings = ({ servers: given, onOpenChats, embedded = false, onChanged }: Props) => {
  const confirm = useConfirm();
  const [providers, setProviders] = useState<ProviderView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState<ProviderInput | null>(null);
  // The editor's identity: new each time it opens, and kept through a save, so
  // saving a new provider (which gives it an id) doesn't remount the editor.
  const [editorKey, setEditorKey] = useState(0);
  const openEditor = (input: ProviderInput) => {
    setEditing(input);
    setEditorKey((k) => k + 1);
  };

  // The saved servers, when the caller has none to give.
  const [read, setRead] = useState<any[]>([]);
  useEffect(() => {
    if (given) return;
    let alive = true;
    invoke<any[]>("get_servers").then((rows) => { if (alive) setRead(rows); }, () => { /* the list stays empty */ });
    return () => { alive = false; };
  }, [given]);
  const servers = given ?? read;

  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;
  // A list the caller hasn't been told about yet: the save before Test or
  // the models' list isn't told, since the first-run screen goes on to the
  // chats when told and would close the editor before the answer shows. It is
  // told when the editor closes or the card goes.
  const untold = useRef<ProviderView[] | null>(null);
  const tellUntold = useCallback(() => {
    const list = untold.current;
    untold.current = null;
    if (list) onChangedRef.current?.(list);
  }, []);
  const reload = useCallback(async (tell = true) => {
    try {
      const list = await ai.providers();
      setProviders(list);
      setError(null);
      if (tell) {
        untold.current = null;
        onChangedRef.current?.(list);
      } else {
        untold.current = list;
      }
    } catch (e) {
      setProviders((p) => p ?? []);
      setError(errText(e));
    }
  }, []);

  useEffect(() => { void reload(); }, [reload]);
  useEffect(() => tellUntold, [tellUntold]);

  const signIn = useChatGptSignIn(async (p) => {
    forgetModels(p.id);
    await reload();
  });

  const remove = async (p: ProviderView) => {
    const account = p.kind === "chatgpt";
    const ok = await confirm({
      title: `Delete ${p.name}?`,
      message: `${account ? "You are signed out of ChatGPT here." : "Its API key is deleted from this device."} Chats that use it stay; pick another provider in them.`,
      okLabel: "Delete", destructive: true, safeDefault: true,
    });
    if (!ok) return;
    try {
      // OpenAI is told first: afterwards nothing here knows the session.
      const confirmed = p.account?.signed_in ? await ai.chatgptSignOut(p.id) : true;
      await ai.deleteProvider(p.id);
      forgetModels(p.id);
      setEditing(null);
      await reload();
      if (!confirmed) await notConfirmed();
    } catch (e) { setError(errText(e)); }
  };

  const notConfirmed = () => confirm({
    title: "Signed out on this device",
    message: "OpenAI didn't confirm that the sign-in ended on its side. To end it there too, open ChatGPT's settings and disconnect Submarine.",
    okLabel: "OK",
    justTell: true,
  });

  const signOut = async (p: ProviderView) => {
    try {
      const confirmed = await ai.chatgptSignOut(p.id);
      forgetModels(p.id);
      await reload();
      if (!confirmed) await notConfirmed();
    } catch (e) { setError(errText(e)); }
  };

  const withdraw = async (p: ProviderView) => {
    try { await ai.withdrawConsent(p.id); await reload(); } catch (e) { setError(errText(e)); }
  };

  const makeDefault = async (p: ProviderView) => {
    try { await ai.saveProvider({ ...inputFrom(p), is_default: true }); await reload(); } catch (e) { setError(errText(e)); }
  };

  const list = providers ?? [];
  const plans = list.filter((p) => p.kind === "chatgpt");
  // The sign-in needs a browser that comes back to this app: a computer's.
  const offerPlan = !IS_MOBILE && providers !== null && plans.length === 0;

  const row = (p: ProviderView) => {
    const needs = missing(p);
    const plan = p.kind === "chatgpt";
    return (
      <div key={p.id} data-provider={p.id} className="rounded-xl bg-zinc-950/60 border border-white/5 px-3 py-2.5 space-y-2">
        <div className="flex items-center gap-1">
          <div className="min-w-0 flex-1 space-y-0.5">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold text-zinc-100">
              {plan && <ChatGptMark size={14} />}
              <span className="truncate">{p.name}</span>
              {p.is_default && list.length > 1 && <span className="shrink-0 px-1.5 rounded-full text-[10px] font-semibold text-primary bg-primary/10 border border-primary/20">New chats</span>}
            </div>
            <div className="text-[11px] text-zinc-500 truncate">
              {p.model || "No model"} · {plan ? p.account?.email ?? "ChatGPT plan" : <>{p.kind === "compat" ? PROFILE_LABEL[p.profile] : KIND_LABEL[p.kind]} · {p.host}</>}
            </div>
            <div className="text-[11px] text-zinc-500 flex flex-wrap items-center gap-x-2">
              <span className={`flex items-center gap-1.5 ${needs ? "text-amber-400" : "text-emerald-400/90"}`}>
                <span className={`h-1.5 w-1.5 rounded-full ${needs ? "bg-amber-400" : "bg-emerald-400"}`} /> {needs ?? "Ready"}
              </span>
              {p.plain_http && <span className="text-amber-400">Not encrypted</span>}
              {plan && p.has_key && <button type="button" onClick={openUsage} className="underline hover:text-zinc-300">Manage usage</button>}
              {p.consent_at && (
                <span>
                  You agreed to send chats here.{" "}
                  <button type="button" onClick={() => void withdraw(p)} className="underline hover:text-zinc-300">Withdraw</button>
                </span>
              )}
            </div>
          </div>
          {!p.is_default && (
            <button type="button" aria-label={`Use ${p.name} for new chats`} title="Use for new chats" onClick={() => void makeDefault(p)} className={rowIcon}><Star size={14} /></button>
          )}
          <button type="button" aria-label={`Edit ${p.name}`} title="Edit" onClick={() => openEditor(inputFrom(p))} className={rowIcon}>
            <Pencil size={14} />
          </button>
        </div>
        {plan && !p.has_key && (signIn.waiting === p.id ? <WaitingForBrowser again /> : (
          <div className="space-y-2">
            {p.account?.signed_in && <p className="text-[11.5px] text-zinc-400 leading-snug">You're signed in, but didn't let Submarine use your plan. Allow it, or add a provider with an API key.</p>}
            <button type="button" onClick={() => void signIn.start(p.id)} className={quietBtn}>{p.account?.signed_in ? "Allow plan use" : "Sign in again"}</button>
          </div>
        ))}
      </div>
    );
  };

  const card = (
      <div className={embedded ? "space-y-4" : "bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl"}>
        <p className="text-[12px] text-zinc-400 leading-relaxed">
          What answers in your chats. Requests go from this device straight to the provider; keys and sign-ins stay on this device, encrypted, and are never synced or exported.
        </p>

        {onOpenChats && (
          <button
            type="button"
            onClick={onOpenChats}
            className="px-4 h-10 sm:h-9 bg-primary/10 border border-primary/30 text-primary rounded-xl text-xs font-semibold hover:bg-primary hover:text-zinc-950 transition-all w-full flex items-center justify-center gap-2"
          >
            <MessagesSquare size={14} /> Chats
          </button>
        )}

        {error && <p className="text-[12px] text-rose-300 bg-rose-500/10 border border-rose-500/20 rounded-lg px-3 py-2" dir="auto">{error}</p>}
        {signIn.error && <p role="alert" className="text-[12px] text-rose-300 bg-rose-500/10 border border-rose-500/20 rounded-lg px-3 py-2" dir="auto">{signIn.error}</p>}

        {(offerPlan || signIn.waiting === "new") && (
          <div data-chatgpt-offer="" className="rounded-xl border border-white/10 bg-white/[0.03] p-3.5 space-y-3">
            {signIn.waiting === "new" ? <WaitingForBrowser again={false} /> : (
              <>
                <div className="space-y-1">
                  <div className="text-[13px] font-semibold text-zinc-100">Use your ChatGPT plan</div>
                  <p className="text-[12px] text-zinc-400 leading-snug">Sign in with ChatGPT Plus or Pro. The assistant's answers count toward your plan's usage, and you need no API key.</p>
                </div>
                <ChatGptButton onClick={() => void signIn.start(null)} />
              </>
            )}
          </div>
        )}

        {providers === null && <div className="flex justify-center py-3 text-zinc-500"><Loader2 size={14} className="animate-spin" /></div>}
        {list.length > 0 && <div className="space-y-2">{list.map(row)}</div>}

        {editing ? (
          <ProviderEditor
            key={editorKey}
            input={editing}
            view={list.find((p) => p.id === editing.id) ?? null}
            alone={list.every((p) => p.id === editing.id)}
            servers={servers}
            onCancel={() => { setEditing(null); tellUntold(); }}
            onSaved={async (v, done) => {
              setEditing((e) => (done ? null : e ? { ...e, id: v.id } : e));
              await reload(done);
            }}
            onSignIn={(id) => { setEditing(null); tellUntold(); void signIn.start(id); }}
            onSignOut={(v) => { setEditing(null); void signOut(v); }}
            onDelete={editing.id ? () => { const v = list.find((p) => p.id === editing.id); if (v) void remove(v); } : undefined}
          />
        ) : providers !== null && (
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => openEditor(emptyInput())}
              className="flex-1 min-w-[12rem] px-4 h-10 sm:h-9 bg-zinc-900 border border-white/5 text-zinc-300 rounded-xl text-xs font-semibold hover:bg-white/5 transition-all flex items-center justify-center gap-2"
            >
              <Plus size={14} /> {offerPlan ? "Use an API key or a local model" : "Add provider"}
            </button>
            {!IS_MOBILE && plans.length > 0 && signIn.waiting !== "new" && (
              <button type="button" onClick={() => void signIn.start(null)} className="px-4 h-10 sm:h-9 border border-white/5 text-zinc-400 rounded-xl text-xs font-semibold hover:bg-white/5 hover:text-zinc-200 transition-all flex items-center justify-center gap-2">
                <ChatGptMark size={14} /> Another ChatGPT account
              </button>
            )}
          </div>
        )}
      </div>
  );
  if (embedded) return card;
  return (
    <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
      <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
        <Sparkles size={14} /> AI Assistant
      </div>
      {card}
    </section>
  );
};

interface EditorProps {
  input: ProviderInput;
  view: ProviderView | null;
  /** No other provider: new chats use this one whatever is set. */
  alone: boolean;
  servers: any[];
  onCancel: () => void;
  /** `done` is false for the save that Test or the models' list makes first. */
  onSaved: (v: ProviderView, done: boolean) => void | Promise<void>;
  onSignIn: (id: number) => void;
  onSignOut: (v: ProviderView) => void;
  onDelete?: () => void;
}

const ProviderEditor = ({ input, view, alone, servers, onCancel, onSaved, onSignIn, onSignOut, onDelete }: EditorProps) => {
  const [f, setF] = useState<ProviderInput>(input);
  const [preset, setPreset] = useState("Anthropic");
  // Where the name and the address show: decided when the editor opens or
  // another preset is picked, not while they are typed.
  const [own, setOwn] = useState(() => ownAddress(input));
  const [unfolded] = useState(() => input.route.mode !== "system");
  const [newKey, setNewKey] = useState("");
  const [replacing, setReplacing] = useState(!view?.has_key);
  // Where the saved key goes (null: no key saved). It doesn't follow the
  // address to another host, from https to plain http, or a plain-http
  // address to another connection: there it is entered again, or removed,
  // and a save that would keep it is refused (KEY_HOST).
  const [keyFor, setKeyFor] = useState(view?.has_key ? keyPlace(view) : null);
  const [busy, setBusy] = useState<string | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [listing, setListing] = useState(false);
  const models = useModels(f.id, false);
  const set = (patch: Partial<ProviderInput>) => setF((cur) => ({ ...cur, ...patch }));
  const plan = f.kind === "chatgpt";
  const efforts = effortChoices(f.kind, f.profile);
  const known = presetFor(f.kind, f.profile);
  const url = parseUrl(f.base_url);
  const plain = url ? url.protocol === "http:" : /^http:\/\//i.test(f.base_url.trim());
  // Why the saved key can't stay as it is (null: it can).
  const keyMoved: "host" | "http" | "route" | null =
    plan || keyFor === null || url === null ? null
    : url.host !== keyFor.host ? "host"
    : !plain ? null
    : !keyFor.plain ? "http"
    : !sameRoute(f.route, keyFor.route) ? "route"
    : null;
  // The key field: to replace the key, for a saved key that can't stay, and
  // once a key is typed (moving the address back doesn't hide it).
  const askKey = replacing || keyMoved !== null || newKey !== "";

  const applyPreset = (name: string) => {
    const p = PRESETS.find((x) => x.label === name);
    if (!p) return;
    setPreset(name);
    const next: ProviderInput = {
      ...f,
      name: p.label === "Other (OpenAI-compatible)" ? "My server" : p.label,
      kind: p.kind, profile: p.profile, base_url: p.base, model: p.model,
      context_tokens: p.context ?? null,
      defaults: { ...f.defaults, effort: p.kind === "anthropic" ? "medium" : null, max_tokens: p.kind === "anthropic" ? 64000 : null },
    };
    setF(next);
    setOwn(ownAddress(next));
    setListing(false);
    setMsg(null);
  };

  /** `done`: the user's own Save, which closes the editor, unless a model
   *  still has to be picked: the provider's list opens for that. */
  const save = async (done = true): Promise<ProviderView | null> => {
    const pickNext = done && !f.model.trim();
    setBusy("save");
    setMsg(null);
    try {
      const key = askKey && newKey.trim() ? { action: "set" as const, value: newKey } : f.key;
      const v = await ai.saveProvider({ ...f, key });
      // Another key or address can have other models.
      if (key.action !== "keep" || (view && view.host !== v.host)) forgetModels(v.id);
      // From now on this editor edits the saved provider: a second Save
      // updates it instead of adding another one.
      setF((cur) => ({ ...cur, id: v.id, key: { action: "keep" } }));
      setNewKey("");
      setReplacing(false);
      setKeyFor(v.has_key ? keyPlace(v) : null);
      await onSaved(v, done && !pickNext);
      if (pickNext) {
        setListing(true);
        setMsg({ ok: true, text: "Saved. Now pick a model, and save again." });
      }
      return v;
    } catch (e) {
      setMsg({ ok: false, text: errText(e) });
      return null;
    } finally {
      setBusy(null);
    }
  };

  const test = async () => {
    const v = await save(false);
    if (!v) return;
    setBusy("test");
    try { setMsg({ ok: true, text: await ai.testProvider(v.id) }); } catch (e) { setMsg({ ok: false, text: errText(e) }); } finally { setBusy(null); }
  };

  // The provider is saved first: the list is asked with its key.
  const openModels = async () => {
    if (listing) { setListing(false); return; }
    if (await save(false)) setListing(true);
  };
  const { load } = models;
  useEffect(() => { if (listing && f.id) void load(false); }, [listing, f.id, load]);

  const route = f.route;
  const routeMode = route.mode;
  const setRoute = (r: Route) => set({ route: r });
  const isLocalPreset = f.kind === "compat" && (f.profile === "ollama" || f.profile === "lm_studio");
  const viaServer = routeMode === "server" || routeMode === "chat_server";
  const near = plain && url ? nearby(url.hostname) : null;
  const withKey = newKey.trim() !== "" || (keyFor !== null && f.key.action !== "remove");

  const nameField = (
    <label className="space-y-1 block">
      <div className={label}>Name</div>
      <input className={field} value={f.name} maxLength={80} onChange={(e) => set({ name: e.target.value })} />
    </label>
  );
  const addressField = (
    <label className="space-y-1 block">
      <div className={label}>Address</div>
      <input className={field} value={f.base_url} placeholder={known?.base || "https://…"} onChange={(e) => set({ base_url: e.target.value })} spellCheck={false} dir="ltr" />
      {plain && <p className="text-[11px] text-amber-400">Not encrypted: plain http is only allowed for a server on this machine or network.</p>}
      {near === "cgnat" && <p className="text-[11px] text-amber-400">Carriers use 100.64/10 addresses too, so plain http there is only safe inside Tailscale or a similar private network.</p>}
      {(near === "cgnat" || near === "network") && !viaServer && (
        <p className="text-[11px] text-amber-400">On another network, such as hotel Wi-Fi or mobile data, the same address can belong to someone else, and what is sent goes to them.</p>
      )}
    </label>
  );
  const contextField = (
    <label className="space-y-1 block">
      <div className={label}>Context size (tokens)</div>
      <input
        className={field}
        inputMode="numeric"
        value={f.context_tokens ?? ""}
        placeholder={isLocalPreset ? "4096" : "128000"}
        onChange={(e) => {
          const n = parseInt(e.target.value.replace(/\D/g, ""), 10);
          set({ context_tokens: Number.isFinite(n) && n > 0 ? n : null });
        }}
      />
      {f.profile === "ollama" && <p className="text-[11px] text-zinc-500 leading-snug">Ollama gives a model 4k of context on machines with less than 24 GB of graphics memory, and silently drops the start of a longer chat. Raise it in Ollama's settings or with OLLAMA_CONTEXT_LENGTH, then enter the new size here.</p>}
      {f.profile === "lm_studio" && <p className="text-[11px] text-zinc-500 leading-snug">The context length is set when the model is loaded in LM Studio.</p>}
    </label>
  );

  return (
    <div data-provider-editor="" className="space-y-4 rounded-xl border border-white/10 bg-white/[0.02] p-3 sm:p-4">
      <div className="flex items-center gap-2 text-[13px] font-semibold text-zinc-100">
        {plan && <ChatGptMark size={15} />}{f.id ? `Edit ${view?.name ?? f.name}` : "Add a provider"}
      </div>

      {!input.id && !f.id && (
        <div role="group" aria-label="Provider" className="flex flex-wrap gap-1.5">
          {PRESETS.map((p) => (
            <button key={p.label} type="button" aria-pressed={preset === p.label} onClick={() => applyPreset(p.label)}
              className={`h-10 sm:h-8 px-3 rounded-lg text-[12px] border ${preset === p.label ? "border-primary/40 bg-primary/10 text-primary font-semibold" : "border-white/10 text-zinc-300 hover:bg-white/5"}`}>
              {p.label === "Other (OpenAI-compatible)" ? "Another service" : p.label}
            </button>
          ))}
        </div>
      )}
      {!f.id && isLocalPreset && <p className="text-[11.5px] text-zinc-400 leading-snug">A model on this computer or your network. {PROFILE_LABEL[f.profile!]} has to be running; no key is needed.</p>}
      {!f.id && f.profile === "custom" && <p className="text-[11.5px] text-zinc-400 leading-snug">Any service that speaks OpenAI's Chat Completions format.</p>}

      {plan && view && (
        <div className="space-y-1.5">
          <div className={label}>Account</div>
          <div className="flex flex-wrap items-center gap-2">
            <span className="flex-1 min-w-[10rem] truncate text-[13px] text-zinc-200" dir="ltr">{view.account?.email ?? (view.account?.signed_in ? "Signed in" : "Signed out")}</span>
            {(!view.account?.signed_in || !view.account.plan) && (
              <button type="button" className={quietBtn} onClick={() => onSignIn(view.id)}>{view.account?.signed_in ? "Allow plan use" : "Sign in again"}</button>
            )}
            {view.account?.signed_in && <button type="button" className={quietBtn} onClick={() => onSignOut(view)}>Sign out</button>}
          </div>
        </div>
      )}

      {own && <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">{nameField}{addressField}</div>}

      {!plan && (
        <div className="space-y-1">
          <div className="flex items-center justify-between gap-2">
            <div className={label}>API key{f.kind === "compat" && own ? " (if it needs one)" : ""}</div>
            {known?.keys && !own && askKey && (
              <button type="button" onClick={() => void invoke("open_external_url", { url: known.keys }).catch(() => {})} className="h-10 sm:h-5 inline-flex items-center gap-1 text-[11.5px] text-primary hover:underline">
                Get a key <ExternalLink size={11} />
              </button>
            )}
          </div>
          {view?.has_key && !askKey ? (
            <div className="flex items-center gap-2">
              <span className="flex-1 text-[12px] text-emerald-400/90 flex items-center gap-1.5"><KeyRound size={12} /> Saved on this device</span>
              <button type="button" className={quietBtn} onClick={() => setReplacing(true)}>Replace</button>
              <button type="button" className={quietBtn} onClick={() => { set({ key: { action: "remove" } }); setReplacing(true); }}>Remove</button>
            </div>
          ) : (
            <input
              aria-label="API key"
              className={field}
              type="password"
              autoComplete="off"
              value={newKey}
              placeholder={f.kind === "compat" && own ? "Optional for local servers" : "Paste the key"}
              onChange={(e) => setNewKey(e.target.value)}
              dir="ltr"
            />
          )}
          {keyMoved && f.key.action === "keep" && !newKey.trim() && (
            <p className="text-[11px] text-amber-400">
              {keyMoved === "host"
                ? `The saved key was for ${keyFor?.host}. Enter the key for ${url?.host}, or `
                : keyMoved === "http"
                  ? "The saved key was for https, and plain http isn't encrypted. Enter it again to send it this way, or "
                  : "The saved key was for another connection, and plain http isn't encrypted. Enter it again for this one, or "}
              <button type="button" className="underline hover:text-amber-300" onClick={() => { set({ key: { action: "remove" } }); setReplacing(true); }}>remove it</button>.
            </p>
          )}
          {f.key.action === "remove" && <p className="text-[11px] text-amber-400">The key is removed when you save.</p>}
        </div>
      )}

      <div className="space-y-1">
        <div className={label}>Model</div>
        <div className="flex gap-2">
          <input aria-label="Model" className={field} value={f.model} placeholder="Pick one from the list" onChange={(e) => set({ model: e.target.value })} spellCheck={false} dir="ltr" />
          <button type="button" aria-expanded={listing} className={`${quietBtn} shrink-0`} disabled={!!busy} onClick={() => void openModels()}>
            {busy === "save" && !listing ? <Loader2 size={12} className="animate-spin" /> : <List size={12} />} {listing ? "Hide the list" : "Show the list"}
          </button>
        </div>
        {listing && (
          <div className="rounded-lg border border-white/10 p-1.5">
            <ModelList value={f.model} models={models.models} busy={models.busy} error={models.error} onPick={(m) => { set({ model: m }); setMsg(null); }} onReload={() => void models.load(true)} />
          </div>
        )}
      </div>

      {isLocalPreset && contextField}

      {!alone && <SwitchRow text="Use for new chats" on={f.is_default} onChange={(v) => set({ is_default: v })} />}

      <Advanced open={unfolded}>
        {!own && <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">{nameField}{!plan && addressField}</div>}
        {!plan && (
          <label className="space-y-1 block">
            <div className={label}>Kind</div>
            <select
              className={field}
              value={f.kind === "compat" ? `compat:${f.profile ?? "custom"}` : f.kind}
              onChange={(e) => {
                const v = e.target.value;
                if (v.startsWith("compat:")) set({ kind: "compat", profile: v.slice(7) as Profile });
                else set({ kind: v as Kind, profile: null });
              }}
            >
              <option value="anthropic">Anthropic</option>
              <option value="openai">OpenAI</option>
              {(Object.keys(PROFILE_LABEL) as Profile[]).map((p) => <option key={p} value={`compat:${p}`}>{PROFILE_LABEL[p]} (OpenAI-compatible)</option>)}
            </select>
          </label>
        )}
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          {efforts.length > 0 && (
            <label className="space-y-1 block">
              <div className={label}>Effort for new chats</div>
              <select className={field} value={f.defaults.effort ?? ""} onChange={(e) => set({ defaults: { ...f.defaults, effort: e.target.value || null } })}>
                <option value="">Provider's default</option>
                {efforts.map((e) => <option key={e} value={e}>{effortLabel(f.kind, f.profile, e)}</option>)}
              </select>
            </label>
          )}
          {!plan && (
            <label className="space-y-1 block">
              <div className={label}>Longest reply (tokens)</div>
              <input
                className={field}
                inputMode="numeric"
                value={f.defaults.max_tokens ?? ""}
                placeholder="Provider's default"
                onChange={(e) => {
                  const n = parseInt(e.target.value.replace(/\D/g, ""), 10);
                  set({ defaults: { ...f.defaults, max_tokens: Number.isFinite(n) && n > 0 ? n : null } });
                }}
              />
            </label>
          )}
          {f.kind === "compat" && !isLocalPreset && contextField}
        </div>

        {f.kind === "anthropic" && (
          <div className="space-y-2">
            <SwitchRow text="Show reasoning summaries" on={f.defaults.show_reasoning} onChange={(v) => set({ defaults: { ...f.defaults, show_reasoning: v } })} />
            <SwitchRow text="Retry on another model when declined" on={f.defaults.fallback} onChange={(v) => set({ defaults: { ...f.defaults, fallback: v } })} />
          </div>
        )}

        {f.kind === "compat" && f.profile === "open_router" && (
          <SwitchRow text="Allow upstream providers that may store or train on data" label="Allow providers that may store or train on data" on={f.allow_data_collection} onChange={(v) => set({ allow_data_collection: v })} />
        )}

        <div className="space-y-1">
          <div className={label}>Connection</div>
          <select
            aria-label="Connection"
            className={field}
            value={routeMode}
            onChange={(e) => {
              const m = e.target.value as Route["mode"];
              if (m === "manual") setRoute({ mode: "manual", url: route.mode === "manual" ? route.url : "" });
              else if (m === "server") setRoute({ mode: "server", server_uuid: route.mode === "server" ? route.server_uuid : (servers.find((s) => s.uuid)?.uuid ?? "") });
              else setRoute({ mode: m } as Route);
            }}
          >
            <option value="system">System proxy settings</option>
            <option value="direct">Direct, no proxy</option>
            <option value="manual">Through a proxy…</option>
            <option value="server">Through one of my servers…</option>
            <option value="chat_server">Through the chat's own server</option>
          </select>
          {route.mode === "manual" && (
            <input className={field} value={route.url} placeholder="socks5h://host:1080 or http://host:3128" onChange={(e) => setRoute({ mode: "manual", url: e.target.value })} spellCheck={false} dir="ltr" />
          )}
          {route.mode === "manual" && route.url.includes(":********@") && (
            <p className="mt-1 text-[11px] text-zinc-500">The saved password shows as ********; leave it to keep it. It goes only to this same proxy: for another address, type it again.</p>
          )}
          {route.mode === "server" && (
            <select className={field} value={route.server_uuid} onChange={(e) => setRoute({ mode: "server", server_uuid: e.target.value })}>
              {servers.filter((s) => s.uuid).map((s) => <option key={s.uuid} value={s.uuid}>{s.name}</option>)}
            </select>
          )}
          {viaServer && (
            <p className="text-[11px] text-zinc-500 leading-snug">
              Requests go out from that server, through its open SSH session, so the provider sees the server's address.{" "}
              {plain
                ? "Plain http has no TLS: that server, and its network when the address isn't on the server itself, see the key and the content."
                : "TLS still runs from this device to the provider: the server sees which host is contacted, never the key or the content."}
              {" "}The session must be open.
              {route.mode === "chat_server" && " Chats with no server can't use this route."}
            </p>
          )}
          {route.mode === "chat_server" && plain && withKey && (
            <p className="text-[11px] text-amber-400 leading-snug">With plain http, the API key goes unencrypted to each server you chat about.</p>
          )}
        </div>
      </Advanced>

      {msg && <p role="status" className={`text-[12px] rounded-lg px-3 py-2 border ${msg.ok ? "text-emerald-300 bg-emerald-500/10 border-emerald-500/20" : "text-rose-300 bg-rose-500/10 border-rose-500/20"}`} dir="auto">{msg.text}</p>}

      <div className="flex flex-wrap gap-2">
        <button type="button" disabled={!!busy} onClick={() => void save()} className={`${smallBtn} bg-primary/10 border-primary/30 text-primary hover:bg-primary hover:text-zinc-950`}>
          {busy === "save" && <Loader2 size={12} className="animate-spin" />} Save
        </button>
        <button type="button" disabled={!!busy} onClick={() => void test()} title="Saves, then sends one tiny request, which costs a few tokens" className={quietBtn}>
          {busy === "test" ? <Loader2 size={12} className="animate-spin" /> : <PlugZap size={12} />} Test
        </button>
        <button type="button" onClick={onCancel} className={`${smallBtn} border-white/10 text-zinc-400 hover:bg-white/5`}>Close</button>
        {onDelete && (
          <button type="button" onClick={onDelete} className={`${smallBtn} ml-auto border-rose-500/30 text-rose-300 hover:bg-rose-500/10`}>
            <Trash2 size={12} /> Delete
          </button>
        )}
      </div>
      <p className="text-[11px] text-zinc-500">Test saves the provider and sends one tiny request, which costs a few tokens.</p>
    </div>
  );
};

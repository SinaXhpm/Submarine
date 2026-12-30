import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Check, Loader2, RotateCcw, Search, Settings } from "lucide-react";
import { ai, effortLabel, errText, type ChatSettings, type ModelInfo, type ProviderView } from "../../util/aiApi";

// What answers in a chat, picked in one place: the provider, its model and
// the effort. The menu under the message box and the chat's settings show the
// same thing, and Settings → AI assistant picks a provider's model from the
// same list.

/** Each provider's models, as it last named them, for as long as the app
 *  runs. Reading them is a call to the provider, so it is asked once; the
 *  reload button asks again. */
const modelLists = new Map<number, ModelInfo[]>();

/** The next look at a provider's models asks it again: its key or account changed. */
export const forgetModels = (providerId: number) => void modelLists.delete(providerId);

/** A provider's models, read when `wanted` for the first time. */
export const useModels = (providerId: number | null, wanted: boolean) => {
  // Kept with their provider: an answer that comes after another one was
  // picked isn't taken for that one's.
  const [read, setRead] = useState<{ of: number | null; models: ModelInfo[] | null; busy: boolean; error: string | null }>({ of: null, models: null, busy: false, error: null });
  const load = useCallback(async (again: boolean): Promise<ModelInfo[] | null> => {
    if (providerId === null) return null;
    const kept = modelLists.get(providerId);
    if (kept && !again) { setRead({ of: providerId, models: kept, busy: false, error: null }); return kept; }
    setRead({ of: providerId, models: kept ?? null, busy: true, error: null });
    try {
      const models = await ai.models(providerId);
      modelLists.set(providerId, models);
      setRead((r) => (r.of === providerId ? { of: providerId, models, busy: false, error: null } : r));
      return models;
    } catch (e) {
      // No list: the chat keeps its model, and an id can be typed.
      setRead((r) => (r.of === providerId ? { ...r, busy: false, error: errText(e) } : r));
      return null;
    }
  }, [providerId]);
  useEffect(() => { if (wanted) void load(false); }, [wanted, load]);
  const mine = read.of === providerId ? read : null;
  return {
    models: mine?.models ?? (providerId === null ? null : modelLists.get(providerId) ?? null),
    busy: mine?.busy ?? false,
    error: mine?.error ?? null,
    load,
  };
};

const room = (n: number) => (n >= 1_000_000 ? `${+(n / 1_000_000).toFixed(1)}M` : `${Math.round(n / 1000)}k`);

interface ModelListProps {
  value: string;
  models: ModelInfo[] | null;
  busy: boolean;
  error: string | null;
  disabled?: boolean;
  onPick: (id: string) => void;
  onReload: () => void;
  /** The list's height, as a class: fixed, so a menu doesn't jump while it is searched. */
  height?: string;
  autoFocus?: boolean;
}

/**
 * A provider's models with a search box. What is typed can be a model's id
 * too: one that is too new for the list, or that an OpenAI-compatible server
 * takes without listing it.
 */
export const ModelList = ({ value, models, busy, error, disabled = false, onPick, onReload, height = "max-h-56", autoFocus = false }: ModelListProps) => {
  const [query, setQuery] = useState("");
  const box = useRef<HTMLDivElement>(null);
  const q = query.trim();
  const rows = useMemo(() => {
    const all = models ?? [];
    // The model in use shows first when the list doesn't have it.
    const known = value && !all.some((m) => m.id === value) ? [{ id: value, name: null, context: null, max_output: null, efforts: [] }, ...all] : all;
    const words = q.toLowerCase().split(/\s+/).filter(Boolean);
    return known.filter((m) => words.every((w) => `${m.name ?? ""} ${m.id}`.toLowerCase().includes(w)));
  }, [models, value, q]);
  const typed = q && !/\s/.test(q) && !rows.some((m) => m.id === q) ? q : null;

  const pick = (id: string) => {
    setQuery("");
    if (id !== value) onPick(id);
  };
  // Up and Down walk through the box and the rows. Enter in the box takes the
  // only row there is, or goes to the first of several.
  const onKey = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    const stops = Array.from(box.current?.querySelectorAll<HTMLElement>("input, [data-model]") ?? []);
    const at = stops.indexOf(document.activeElement as HTMLElement);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      stops[Math.max(0, Math.min(stops.length - 1, at + (e.key === "ArrowDown" ? 1 : -1)))]?.focus();
    } else if (e.key === "Enter" && at === 0) {
      e.preventDefault();
      if (stops.length === 2) stops[1].click();
      else stops[1]?.focus();
    }
  };

  const row = "w-full min-h-10 sm:min-h-8 px-2 py-1 rounded-lg text-left flex items-center gap-2 disabled:opacity-40 focus:outline-none focus-visible:ring-1 focus-visible:ring-primary/60";
  return (
    <div ref={box} onKeyDown={onKey} className="space-y-1.5 min-w-0">
      <div className="flex items-center gap-1">
        <label className="relative flex-1 min-w-0">
          <Search size={12} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-zinc-500 pointer-events-none" />
          <input
            aria-label="Find a model"
            value={query}
            disabled={disabled}
            autoFocus={autoFocus}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search, or type a model's id"
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            className="w-full h-10 sm:h-8 pl-7 pr-2 bg-zinc-950 border border-white/10 rounded-lg text-[12px] text-zinc-100 focus:outline-none focus:border-primary/50 disabled:opacity-50"
          />
        </label>
        <button type="button" disabled={disabled || busy} onClick={onReload} aria-label="Read the models again" title="Read the models again"
          className="h-10 w-10 sm:h-8 sm:w-8 shrink-0 rounded-lg flex items-center justify-center text-zinc-400 hover:text-zinc-100 hover:bg-white/5 disabled:opacity-40">
          {busy ? <Loader2 size={13} className="animate-spin" /> : <RotateCcw size={13} />}
        </button>
      </div>
      {error && <p className="text-[11px] text-amber-400 leading-snug px-1" dir="auto">Couldn't read the models: {error}. You can type a model's id above.</p>}
      <ul aria-label="Models" className={`${height} overflow-y-auto custom-scrollbar`}>
        {rows.map((m) => {
          const on = m.id === value;
          const named = m.name && m.name !== m.id;
          return (
            <li key={m.id}>
              <button type="button" data-model={m.id} aria-current={on || undefined} disabled={disabled} onClick={() => pick(m.id)} title={m.id}
                className={`${row} ${on ? "bg-primary/10 text-zinc-100" : "text-zinc-300 hover:bg-white/5"}`}>
                <Check size={13} className={`shrink-0 text-primary ${on ? "" : "invisible"}`} />
                <span className="flex-1 min-w-0 flex flex-col">
                  <span className={`truncate text-[12.5px] ${named ? "" : "font-mono text-[12px]"}`} dir="ltr">{named ? m.name : m.id}</span>
                  {named && <span className="truncate text-[10.5px] font-mono text-zinc-500" dir="ltr">{m.id}</span>}
                </span>
                {m.context ? <span className="shrink-0 text-[10.5px] text-zinc-500" title={`Takes in up to ${m.context.toLocaleString()} tokens`}>{room(m.context)}</span> : null}
              </button>
            </li>
          );
        })}
        {typed && (
          <li>
            <button type="button" data-model={typed} disabled={disabled} onClick={() => pick(typed)} className={`${row} text-zinc-300 hover:bg-white/5`}>
              <Check size={13} className="invisible shrink-0" />
              <span className="flex-1 min-w-0 truncate text-[12.5px]">Use the id <span className="font-mono text-[12px] text-zinc-100" dir="ltr">{typed}</span></span>
            </button>
          </li>
        )}
        {rows.length === 0 && !typed && (
          <li className="px-2 py-2 text-[12px] text-zinc-500">{busy ? "Reading the models…" : q ? "No model by that name." : "No models yet. Type a model's id above."}</li>
        )}
      </ul>
    </div>
  );
};

/** One of a few choices, all in sight. */
const Choice = ({ on, disabled, onClick, title, children }: { on: boolean; disabled?: boolean; onClick: () => void; title?: string; children: ReactNode }) => (
  <button type="button" aria-pressed={on} disabled={disabled} onClick={onClick} title={title}
    className={`h-10 sm:h-7 px-2.5 max-w-full rounded-lg text-[11.5px] border inline-flex items-center disabled:opacity-40 ${
      on ? "border-primary/40 bg-primary/10 text-primary font-semibold" : "border-white/10 text-zinc-300 hover:bg-white/5"
    }`}>
    <span className="truncate">{children}</span>
  </button>
);

export const smallLabel = "text-[11px] font-semibold text-zinc-500";

interface Props {
  providers: ProviderView[];
  provider: ProviderView | null;
  settings: ChatSettings;
  /** The effort levels of the model in use. */
  levels: string[];
  models: ReturnType<typeof useModels>;
  disabled: boolean;
  onProvider: (id: number) => void;
  onModel: (id: string) => void;
  onEffort: (e: string | null) => void;
  /** Opens the providers' own settings. */
  onOpenSettings?: () => void;
  /** What a change does now: said under the choices. */
  note?: string | null;
  height?: string;
  autoFocus?: boolean;
}

/** The provider, its model, and the effort. Each choice counts at once. */
export const ModelPicker = ({ providers, provider, settings, levels, models, disabled, onProvider, onModel, onEffort, onOpenSettings, note, height, autoFocus }: Props) => {
  const kind = provider?.kind ?? "compat";
  const profile = provider?.kind === "compat" ? provider.profile : null;
  return (
    <div className="space-y-3">
      {(providers.length > 1 || !provider) && (
        <div className="space-y-1">
          <div className={smallLabel}>Provider</div>
          <div role="group" aria-label="Provider" className="flex flex-wrap gap-1.5">
            {providers.map((p) => <Choice key={p.id} on={p.id === provider?.id} disabled={disabled} onClick={() => { if (p.id !== provider?.id) onProvider(p.id); }}>{p.name}</Choice>)}
          </div>
        </div>
      )}
      {provider && (
        <div className="space-y-1">
          <div className={smallLabel}>Model</div>
          <ModelList key={provider.id} value={settings.model} models={models.models} busy={models.busy} error={models.error} disabled={disabled}
            onPick={onModel} onReload={() => void models.load(true)} height={height} autoFocus={autoFocus} />
        </div>
      )}
      {provider && levels.length > 0 && (
        <div className="space-y-1">
          <div className={smallLabel}>Effort <span className="font-normal">· more thinks longer and uses more</span></div>
          <div role="group" aria-label="Effort" className="flex flex-wrap gap-1.5">
            <Choice on={!settings.effort} disabled={disabled} onClick={() => settings.effort && onEffort(null)} title="What the provider uses when nothing is picked">Default</Choice>
            {levels.map((l) => <Choice key={l} on={settings.effort === l} disabled={disabled} onClick={() => settings.effort !== l && onEffort(l)}>{effortLabel(kind, profile, l)}</Choice>)}
          </div>
        </div>
      )}
      {note && <p className="text-[11px] text-zinc-500 leading-snug">{note}</p>}
      {onOpenSettings && (
        <button type="button" onClick={onOpenSettings} className="h-10 sm:h-7 inline-flex items-center gap-1.5 text-[11.5px] text-zinc-400 hover:text-zinc-100">
          <Settings size={12} /> Providers and keys
        </button>
      )}
    </div>
  );
};

// The SSH server a connection goes through (ProxyJump), in the server form:
// what is picked, and under it a list to search. A plain <select> had every
// server in one long line-up, by name alone.
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ArrowRight, Check, ChevronDown, Search } from "lucide-react";
import { useT } from "../i18n";
import { folderTree } from "../util/folderTree";
import { nodeIcon } from "../util/nodeIcons";
import { IS_MOBILE } from "../util/platform";
import { PROTOCOL_ICON, avatarStyle, protocolOf } from "../util/serverLook";

export function JumpServerField({ open, servers, folders, selfId, value, lost, label, direct, onChange }: {
  /** The form is open: the list closes with it. */
  open: boolean;
  servers: any[] | null | undefined;
  folders: any[] | null | undefined;
  /** The server being edited, which can't go through itself. */
  selfId: number | null | undefined;
  /** The picked server's id, "" for a direct connection. */
  value: string;
  /** What the picked one is when it can't be picked (any more); null: it can. */
  lost: string | null;
  label: string;
  /** What the direct connection is called. */
  direct: string;
  onChange: (id: string) => void;
}) {
  const t = useT();
  const [listed, setListed] = useState(false);
  const [query, setQuery] = useState("");
  const [pick, setPick] = useState(0);
  const boxRef = useRef<HTMLDivElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const tree = useMemo(() => folderTree(folders), [folders]);
  const where = (s: any): string => {
    const id = tree.serverFolder(s);
    return id == null ? "" : tree.pathOf(id).map((f: any) => f.name).join(" › ");
  };

  // The ones other servers go through already come first: there are few of
  // them, and the next server behind one usually takes the same.
  const { used, others } = useMemo(() => {
    const hops = new Set((servers ?? []).map((s: any) => s.jump_host_id).filter((id: any) => id != null));
    const offered = (servers ?? []).filter((s: any) => s.id !== selfId && protocolOf(s) === "ssh");
    return { used: offered.filter((s: any) => hops.has(s.id)), others: offered.filter((s: any) => !hops.has(s.id)) };
  }, [servers, selfId]);
  const q = query.trim().toLowerCase();
  const fits = (s: any) => !q || [s.name, s.host, where(s)].some((x) => String(x ?? "").toLowerCase().includes(q));
  const first = used.filter(fits);
  const rest = others.filter(fits);
  // null is the direct connection, which a search leaves out.
  const rows: (any | null)[] = [...(q ? [] : [null]), ...first, ...rest];
  const picked = (servers ?? []).find((s: any) => s.id.toString() === value);

  const show = () => {
    setQuery("");
    setPick(Math.max(0, [null, ...used, ...others].findIndex((s) => (s ? s.id.toString() : "") === value)));
    setListed(true);
  };
  const hide = (refocus: boolean) => {
    setListed(false);
    if (refocus) buttonRef.current?.focus({ preventScroll: true });
  };
  const choose = (s: any | null) => {
    onChange(s ? s.id.toString() : "");
    hide(true);
  };
  useEffect(() => { if (!open) setListed(false); }, [open]);
  useLayoutEffect(() => {
    if (!listed) return;
    boxRef.current?.scrollIntoView({ block: "nearest" });
    const away = (e: PointerEvent) => { if (!boxRef.current?.contains(e.target as Node)) setListed(false); };
    window.addEventListener("pointerdown", away, true);
    return () => window.removeEventListener("pointerdown", away, true);
  }, [listed]);
  // In the list alone: scrollIntoView would move the form with it.
  useLayoutEffect(() => {
    const list = listRef.current;
    const row = list?.querySelector<HTMLElement>(`[data-pick="${pick}"]`);
    if (!list || !row) return;
    const top = row.offsetTop, bottom = top + row.offsetHeight;
    if (top < list.scrollTop) list.scrollTop = pick === 0 ? 0 : top;
    else if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight;
  }, [pick, listed]);

  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!listed || e.nativeEvent.isComposing) return;
    if (e.key === "ArrowDown") { e.preventDefault(); setPick((p) => Math.min(p + 1, rows.length - 1)); }
    else if (e.key === "ArrowUp") { e.preventDefault(); setPick((p) => Math.max(p - 1, 0)); }
    else if (e.key === "Enter") { e.preventDefault(); if (pick < rows.length) choose(rows[pick]); }
    else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); hide(true); }
    else if (e.key === "Tab") setListed(false);
  };

  const avatar = (s: any) => {
    const Icon = nodeIcon(s.icon) ?? PROTOCOL_ICON[protocolOf(s)];
    return <span className="w-6 h-6 rounded-md border flex items-center justify-center shrink-0" style={avatarStyle(s.color)}><Icon size={12} /></span>;
  };
  const row = (s: any | null, i: number) => {
    const at = i === pick;
    const on = (s ? s.id.toString() : "") === value;
    const folder = s ? where(s) : "";
    return (
      <button
        key={s ? s.id : "direct"}
        id={`jump-server-${i}`}
        type="button"
        tabIndex={-1}
        data-pick={i}
        role="option"
        aria-selected={on}
        onMouseMove={() => { if (!at) setPick(i); }}
        onClick={() => choose(s)}
        className={`w-full flex items-center gap-2.5 px-2 h-12 sm:h-10 rounded-lg text-left ${at ? "bg-primary/10" : ""}`}
      >
        {s ? avatar(s) : <span className="w-6 h-6 rounded-md border border-white/10 flex items-center justify-center shrink-0 text-zinc-400"><ArrowRight size={12} /></span>}
        <span className="min-w-0 flex-1">
          <span className={`block truncate text-[12.5px] font-semibold ${at ? "text-primary" : "text-zinc-100"}`}>{s ? s.name : direct}</span>
          {s && (
            <span className="block truncate text-[10.5px] text-zinc-500">
              {folder && <>{folder} · </>}
              <span className="font-mono">{s.host}</span>
            </span>
          )}
        </span>
        {on && <Check size={14} className="shrink-0 text-primary" aria-hidden />}
      </button>
    );
  };
  const heading = (text: string) => <div aria-hidden className="px-2 pt-2 pb-1 text-[11px] font-semibold text-zinc-500">{text}</div>;
  const from = q ? 0 : 1;

  return (
    <div ref={boxRef} className="space-y-1.5" onKeyDown={onKey}>
      <label htmlFor="jump-server" className="text-[11px] font-bold text-zinc-400 ml-1">{label}</label>
      <button
        ref={buttonRef}
        id="jump-server"
        type="button"
        aria-haspopup="listbox"
        aria-expanded={listed}
        onClick={() => (listed ? hide(true) : show())}
        className={`w-full h-9 bg-shade-1a1a1e rounded-lg px-3 flex items-center gap-2.5 text-left text-[12px] border outline-none focus:border-primary/50 transition-all shadow-inner ${listed ? "border-primary/50" : "border-white/10"}`}
      >
        {lost !== null ? (
          <span className="min-w-0 flex-1 truncate text-rose-300">{lost}</span>
        ) : picked ? (
          <>
            {avatar(picked)}
            <span className="min-w-0 flex-1 flex items-baseline gap-2">
              <span className="truncate font-semibold text-zinc-100">{picked.name}</span>
              <span className="truncate text-[11px] font-mono text-zinc-500">{picked.host}</span>
            </span>
          </>
        ) : (
          <span className="min-w-0 flex-1 truncate text-zinc-400">{direct}</span>
        )}
        <ChevronDown size={14} className={`shrink-0 text-zinc-500 transition-transform ${listed ? "rotate-180" : ""}`} aria-hidden />
      </button>
      {listed && (
        <div className="rounded-lg border border-white/10 bg-shade-15151a p-1.5">
          <div className="relative mb-1">
            <Search size={14} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-zinc-500 pointer-events-none" />
            <input
              // A phone's keyboard would cover the list before it was seen.
              autoFocus={!IS_MOBILE}
              value={query}
              onChange={(e) => { setQuery(e.target.value); setPick(0); }}
              placeholder={t("Search servers…")}
              aria-label={t("Search servers…")}
              role="combobox"
              aria-expanded="true"
              aria-controls="jump-server-list"
              aria-activedescendant={rows.length > pick ? `jump-server-${pick}` : undefined}
              className="w-full h-9 pl-8 pr-2 rounded-lg bg-black/40 border border-white/10 focus:border-primary/50 text-[12.5px] text-zinc-100 outline-none placeholder:text-zinc-600"
            />
          </div>
          <div ref={listRef} id="jump-server-list" role="listbox" aria-label={label} className="relative max-h-64 overflow-y-auto custom-scrollbar">
            {!q && row(null, 0)}
            {first.length > 0 && !q && heading(t("Already used as a jump server"))}
            {first.map((s: any, i: number) => row(s, from + i))}
            {first.length > 0 && rest.length > 0 && !q && heading(t("Other servers"))}
            {rest.map((s: any, i: number) => row(s, from + first.length + i))}
            {first.length + rest.length === 0 && (
              <div className="px-3 py-3 text-[12px] text-zinc-500">{q ? t("No matches.") : t("No SSH server saved yet.")}</div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown, ExternalLink, Plug, Plus, Search, Server, ShieldAlert, X } from "lucide-react";
import { LevelPicker } from "./LevelPicker";
import { connectServer, useAiServersKnown, type AiServer } from "../../util/aiServers";
import type { Level, LevelInfo } from "../../util/aiApi";

// The servers of a chat that works with several: a chip per server (its tab's
// state and its level), a menu per chip, and a picker to add servers. The
// assistant acts on each one within its own level, through its own tab.

/** A server of the chat, as the bar shows it. */
export interface ChatServer {
  uuid: string;
  label: string;
  /** The chat's name for it in tool calls (s1, s2, …); none in a chat about one server. */
  handle: string | null;
  ftp: boolean;
  facts: string | null;
}

/** The most servers one chat works with (the backend's MAX_CHAT_SERVERS). */
export const MAX_CHAT_SERVERS = 12;

const SHORT: Record<Level, string> = { suggest: "Suggest", ask_all: "Ask all", ask: "Ask", auto: "Auto", full: "Full access" };
const TONE: Record<Level, string> = {
  suggest: "text-zinc-400",
  ask_all: "text-sky-300",
  ask: "text-emerald-300",
  auto: "text-rose-300",
  full: "text-rose-200",
};

type State = AiServer["state"] | "missing";

const DOT: Record<State, string> = {
  connected: "bg-emerald-400",
  connecting: "bg-amber-400 animate-pulse",
  waiting: "bg-amber-400 animate-pulse",
  closed: "bg-zinc-600",
  missing: "bg-rose-400",
};

const STATE_TEXT: Record<State, string> = {
  connected: "Connected",
  connecting: "Connecting…",
  waiting: "Waiting for you in its tab (a login prompt)",
  closed: "Not connected",
  missing: "This server no longer exists",
};

/** A server's tab, as this window knows it: its open session counts first
 *  (a tab in a window of its own knows only its own), then the list; a server
 *  not in a list this window keeps no longer exists. */
const stateOf = (all: AiServer[], uuid: string, sessions: Record<string, string>, known: boolean): State =>
  sessions[uuid] ? "connected" : all.find((s) => s.uuid === uuid)?.state ?? (known ? "missing" : "closed");

/** A box under (or over) `anchor`, inside the window. Escape or a click
 *  outside closes it. */
const Popover = ({ anchor, onClose, children, width = 288, label }: { anchor: HTMLElement; onClose: () => void; children: ReactNode; width?: number; label: string }) => {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number; maxHeight: number } | null>(null);
  const place = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const r = anchor.getBoundingClientRect();
    const h = el.getBoundingClientRect().height;
    const w = Math.min(width, window.innerWidth - 16);
    const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
    const below = window.innerHeight - r.bottom - 12;
    const above = r.top - 12;
    const down = below >= Math.min(h, 320) || below >= above;
    const maxHeight = Math.max(160, down ? below : above);
    setPos({ left, top: down ? r.bottom + 4 : Math.max(8, r.top - 4 - Math.min(h, maxHeight)), maxHeight });
  }, [anchor, width]);
  useLayoutEffect(place, [place, children]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Escape in a dialog the box opened (a level change asks) is the dialog's.
      if (e.key === "Escape" && !document.querySelector("[role=dialog]:not([data-ai-popover])")) { e.stopPropagation(); onClose(); anchor.focus({ preventScroll: true }); }
    };
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node;
      if (ref.current?.contains(t) || anchor.contains(t)) return;
      if (t instanceof Element && t.closest("[role=dialog]:not([data-ai-popover])")) return;
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", onDown);
    window.addEventListener("resize", place);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("resize", place);
    };
  }, [anchor, onClose, place]);
  return createPortal(
    <div
      ref={ref}
      role="dialog"
      aria-label={label}
      data-ai-overlay=""
      data-ai-popover=""
      style={pos ? { left: pos.left, top: pos.top, maxHeight: pos.maxHeight, width: Math.min(width, window.innerWidth - 16) } : { left: -9999, top: -9999, width }}
      className="fixed z-[9990] overflow-y-auto rounded-xl border border-white/10 bg-shade-16161a shadow-2xl shadow-black/60 text-[12px] select-text"
    >
      {children}
    </div>,
    document.body,
  );
};

interface PickerProps {
  all: AiServer[];
  /** Already in the chat: not offered. */
  taken: string[];
  onPick: (uuids: string[]) => void;
  onCancel?: () => void;
  /** What the button says. */
  okLabel: string;
  /** A note over the buttons. */
  note?: string | null;
  disabled?: boolean;
  autoFocus?: boolean;
}

/** The servers to add: a search box, a list to tick, and the button. */
export const ServerPicker = ({ all, taken, onPick, onCancel, okLabel, note, disabled, autoFocus }: PickerProps) => {
  const [query, setQuery] = useState("");
  const [picked, setPicked] = useState<string[]>([]);
  const room = MAX_CHAT_SERVERS - taken.length;
  const offered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return all
      .filter((s) => !taken.includes(s.uuid))
      .filter((s) => !q || s.name.toLowerCase().includes(q) || s.detail.toLowerCase().includes(q))
      // Connected ones first: they can be worked on at once.
      .sort((a, b) => Number(b.state === "connected") - Number(a.state === "connected") || a.name.localeCompare(b.name));
  }, [all, taken, query]);
  const toggle = (uuid: string) =>
    setPicked((p) => (p.includes(uuid) ? p.filter((x) => x !== uuid) : p.length < room ? [...p, uuid] : p));

  return (
    <div className="flex flex-col min-h-0">
      <div className="p-2 border-b border-white/5">
        <div className="relative">
          <Search size={13} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-zinc-500" />
          <input
            value={query}
            autoFocus={autoFocus}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && picked.length > 0 && !disabled) { e.preventDefault(); onPick(picked); }
            }}
            placeholder="Search servers"
            aria-label="Search servers"
            dir="auto"
            className="w-full h-10 sm:h-8 pl-8 pr-2 bg-zinc-950 border border-white/10 rounded-lg text-[12px] text-zinc-200 focus:outline-none focus:border-primary/50"
          />
        </div>
      </div>
      <div role="listbox" aria-multiselectable="true" aria-label="Servers" className="flex-1 min-h-0 max-h-72 overflow-y-auto p-1">
        {offered.length === 0 && (
          <p className="px-3 py-3 text-zinc-500">
            {all.length === 0 ? "No SSH or FTP servers saved yet." : query ? "No server matches." : "Every server is in this chat already."}
          </p>
        )}
        {offered.map((s) => {
          const on = picked.includes(s.uuid);
          const full = !on && picked.length >= room;
          return (
            <button
              key={s.uuid}
              type="button"
              role="option"
              aria-selected={on}
              disabled={full}
              onClick={() => toggle(s.uuid)}
              className={`w-full text-left px-2.5 py-2.5 sm:py-1.5 rounded-lg flex items-center gap-2 disabled:opacity-40 ${on ? "bg-primary/10" : "hover:bg-white/5"}`}
            >
              <span className={`h-4 w-4 shrink-0 rounded border flex items-center justify-center ${on ? "bg-primary border-primary text-zinc-950" : "border-white/20"}`}>
                {on && <Check size={11} strokeWidth={3} />}
              </span>
              <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${DOT[s.state]}`} title={STATE_TEXT[s.state]} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-zinc-100" dir="auto">{s.name}</span>
                {s.detail && <span className="block truncate text-[10.5px] text-zinc-500 font-mono" dir="ltr">{s.detail}</span>}
              </span>
              {s.ftp && <span className="shrink-0 text-[10px] px-1.5 py-0.5 rounded bg-white/5 text-zinc-400">FTP</span>}
            </button>
          );
        })}
      </div>
      {note && <p className="px-3 pt-2 text-[11px] leading-snug text-amber-300/90">{note}</p>}
      {room <= 0 && <p className="px-3 pt-2 text-[11px] text-zinc-500">A chat works with at most {MAX_CHAT_SERVERS} servers.</p>}
      <div className="p-2 flex items-center justify-end gap-2">
        {picked.length > 0 && <span className="mr-auto text-[11px] text-zinc-500">{picked.length} picked</span>}
        {onCancel && (
          <button type="button" onClick={onCancel} className="h-10 sm:h-8 px-3 rounded-lg text-[12px] border border-white/10 text-zinc-300 hover:bg-white/5">Cancel</button>
        )}
        <button
          type="button"
          disabled={disabled || picked.length === 0}
          onClick={() => onPick(picked)}
          className="h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold bg-primary/15 border border-primary/30 text-primary hover:bg-primary hover:text-zinc-950 disabled:opacity-40 disabled:hover:bg-primary/15 disabled:hover:text-primary"
        >
          {okLabel}
        </button>
      </div>
    </div>
  );
};

interface BarProps {
  members: ChatServer[];
  all: AiServer[];
  /** The open session of each of the chat's servers, by uuid. */
  sessions: Record<string, string>;
  /** Each server's level, by uuid, once read. */
  levels: Record<string, LevelInfo | undefined>;
  onLevel: (uuid: string, info: LevelInfo) => void;
  /** The chat is answering: its servers don't change meanwhile. */
  busy: boolean;
  /** Adding a server makes this chat one with several (it isn't yet). */
  converts: boolean;
  /** The whole new list of the chat's servers. */
  onSet: (uuids: string[]) => Promise<void>;
  /** The picker opens (from the chat's menu). */
  adding: boolean;
  onAdding: (open: boolean) => void;
}

/** What adding a server says when it makes the chat one with several. */
export const CONVERT_NOTE = "This chat will work with several servers. Its next message is read again without the provider's cache, so it costs more once.";

export const ServerBar = ({ members, all, sessions, levels, onLevel, busy, converts, onSet, adding, onAdding }: BarProps) => {
  // A tab in a window of its own: the servers are changed and connected from the main window.
  const known = useAiServersKnown();
  const state = (uuid: string) => stateOf(all, uuid, sessions, known);
  const [menu, setMenu] = useState<{ uuid: string; anchor: HTMLElement } | null>(null);
  // A state, not a ref: the picker opened from the chat's menu needs the button drawn first.
  const [addEl, setAddEl] = useState<HTMLButtonElement | null>(null);
  const [saving, setSaving] = useState(false);

  const set = async (uuids: string[]) => {
    setSaving(true);
    try { await onSet(uuids); } finally { setSaving(false); }
  };

  const closed = known ? members.filter((m) => state(m.uuid) === "closed") : [];
  const red = members.filter((m) => {
    const l = levels[m.uuid]?.level;
    return l === "auto" || l === "full";
  });
  const open = menu ? members.find((m) => m.uuid === menu.uuid) : null;
  const openServer = open ? all.find((s) => s.uuid === open.uuid) : null;

  return (
    <div className="shrink-0 border-b border-white/5 bg-white/[0.015]">
      <div className="flex items-center gap-1.5 px-2 py-1.5 overflow-x-auto [scrollbar-width:thin]">
        <Server size={12} className="shrink-0 text-zinc-500" aria-hidden />
        {members.map((m) => {
          const st = state(m.uuid);
          const level = levels[m.uuid]?.level;
          return (
            <button
              key={m.uuid}
              type="button"
              aria-haspopup="dialog"
              aria-expanded={menu?.uuid === m.uuid}
              aria-label={`${m.label}: ${STATE_TEXT[st]}${level ? `, ${SHORT[level]}` : ""}`}
              title={`${m.label} · ${STATE_TEXT[st]}${level ? ` · ${SHORT[level]}` : ""}`}
              onClick={(e) => setMenu(menu?.uuid === m.uuid ? null : { uuid: m.uuid, anchor: e.currentTarget })}
              className={`shrink-0 h-10 sm:h-7 max-w-[14rem] pl-2 pr-1.5 rounded-full border flex items-center gap-1.5 text-[11.5px] transition-colors ${
                menu?.uuid === m.uuid ? "border-primary/40 bg-primary/10" : level === "full" ? "border-rose-500/50 bg-rose-500/10 hover:bg-rose-500/15" : "border-white/10 hover:bg-white/5"
              }`}
            >
              <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${DOT[st]}`} />
              <span className="truncate text-zinc-100" dir="auto">{m.label}</span>
              {level && (
                <span className={`shrink-0 flex items-center gap-0.5 text-[10.5px] font-semibold ${TONE[level]}`}>
                  {(level === "auto" || level === "full") && <ShieldAlert size={10} />}
                  {SHORT[level]}
                </span>
              )}
              <ChevronDown size={11} className="shrink-0 text-zinc-500" />
            </button>
          );
        })}
        <button
          ref={setAddEl}
          type="button"
          disabled={busy || saving || !known || members.length >= MAX_CHAT_SERVERS}
          aria-haspopup="dialog"
          aria-expanded={adding}
          title={!known ? "Add servers from the main window" : busy ? "Wait for the answer, or stop it, to change the servers" : "Add servers to this chat"}
          onClick={() => onAdding(!adding)}
          className="shrink-0 h-10 sm:h-7 px-2.5 rounded-full border border-dashed border-white/15 text-[11.5px] text-zinc-300 hover:bg-white/5 hover:text-zinc-100 flex items-center gap-1 disabled:opacity-40"
        >
          <Plus size={12} /> {members.length === 0 ? "Add servers" : "Add"}
        </button>
        {closed.length > 0 && (
          <button
            type="button"
            onClick={() => closed.forEach((m) => connectServer(m.uuid))}
            title="Open their tabs and connect, without leaving this chat"
            className="shrink-0 ml-auto h-10 sm:h-7 px-2.5 rounded-full text-[11px] text-amber-200/90 hover:bg-amber-500/10 flex items-center gap-1"
          >
            <Plug size={11} /> {closed.length === 1 && members.length === 1 ? "Connect" : closed.length === members.length ? "Connect all" : `Connect ${closed.length}`}
          </button>
        )}
      </div>
      {members.length > 1 && red.length > 0 && (
        <p className="px-3 pb-1.5 text-[10.5px] leading-snug text-rose-200/80">
          {red.map((m) => m.label).join(", ")} {red.length === 1 ? "runs" : "run"} commands without asking. In a chat with several servers, text on one server can try to steer what the assistant does on another; each server's level still applies.
        </p>
      )}

      {adding && addEl && known && (
        <Popover anchor={addEl} onClose={() => onAdding(false)} width={320} label="Add servers">
          <ServerPicker
            all={all}
            taken={members.map((m) => m.uuid)}
            okLabel="Add to chat"
            autoFocus
            disabled={busy || saving}
            note={converts ? CONVERT_NOTE : null}
            onCancel={() => onAdding(false)}
            onPick={(uuids) => { onAdding(false); void set([...members.map((m) => m.uuid), ...uuids]); }}
          />
        </Popover>
      )}

      {menu && open && (
        <Popover anchor={menu.anchor} onClose={() => setMenu(null)} label={`${open.label} in this chat`}>
          <div className="p-3 space-y-3">
            <div className="flex items-start gap-2">
              <div className="min-w-0 flex-1">
                <div className="text-[13px] font-semibold text-zinc-100 truncate" dir="auto">{open.label}</div>
                {openServer?.detail && <div className="text-[11px] text-zinc-500 font-mono truncate" dir="ltr">{openServer.detail}</div>}
              </div>
              {open.handle && (
                <span title="The name the assistant uses for it in this chat" className="shrink-0 text-[10.5px] font-mono px-1.5 py-0.5 rounded bg-white/5 text-zinc-400">{open.handle}</span>
              )}
              <button type="button" aria-label="Close" onClick={() => setMenu(null)} className="shrink-0 -mr-1 -mt-1 h-8 w-8 rounded-lg text-zinc-500 hover:text-white hover:bg-white/5 flex items-center justify-center">
                <X size={14} />
              </button>
            </div>
            <MemberState member={open} state={state(open.uuid)} known={known} />
            <div className="space-y-1.5 pt-2 border-t border-white/5">
              <div className="text-[11px] font-semibold text-zinc-500">Permission level{open.ftp ? " (files only)" : ""}</div>
              <LevelPicker
                variant="list"
                serverUuid={open.uuid}
                serverName={levels[open.uuid]?.name || open.label}
                sessionId={sessions[open.uuid] ?? null}
                info={levels[open.uuid] ?? null}
                onChanged={(i) => onLevel(open.uuid, i)}
              />
            </div>
            {open.facts && (
              <details className="pt-2 border-t border-white/5">
                <summary className="cursor-pointer select-none text-[11px] text-zinc-500">What the assistant knows about it</summary>
                <pre className="mt-1.5 whitespace-pre-wrap text-zinc-400 font-mono text-[11px]" dir="ltr">{open.facts}</pre>
              </details>
            )}
            <div className="pt-2 border-t border-white/5">
              <button
                type="button"
                disabled={busy || saving || !known}
                title={!known ? "Change the servers from the main window" : busy ? "Wait for the answer, or stop it, to change the servers" : undefined}
                onClick={() => { const u = open.uuid; setMenu(null); void set(members.map((m) => m.uuid).filter((x) => x !== u)); }}
                className="h-10 sm:h-8 px-3 rounded-lg text-[12px] text-rose-300 hover:bg-rose-500/10 flex items-center gap-1.5 disabled:opacity-40"
              >
                <X size={12} /> Take out of this chat
              </button>
            </div>
          </div>
        </Popover>
      )}
    </div>
  );
};

/** A server's tab, and what can be done about it from the chat. */
const MemberState = ({ member, state, known }: { member: ChatServer; state: State; known: boolean }) => (
  <div className="flex flex-wrap items-center gap-2">
    <span className={`h-2 w-2 shrink-0 rounded-full ${DOT[state]}`} />
    <span className={`flex-1 min-w-[8rem] text-[12px] ${state === "connected" ? "text-zinc-300" : state === "missing" ? "text-rose-300" : "text-amber-200/90"}`}>{STATE_TEXT[state]}</span>
    {state === "closed" && known && (
      <button type="button" onClick={() => connectServer(member.uuid)} className="h-10 sm:h-7 px-2.5 rounded-lg text-[11.5px] font-semibold border border-primary/40 text-primary hover:bg-primary/10 flex items-center gap-1">
        <Plug size={11} /> Connect
      </button>
    )}
    {state !== "missing" && state !== "closed" && known && (
      <button type="button" onClick={() => connectServer(member.uuid, true)} className="h-10 sm:h-7 px-2.5 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 flex items-center gap-1">
        <ExternalLink size={11} /> Show its tab
      </button>
    )}
  </div>
);

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Send, Square, RotateCcw, Flag, ChevronDown, MoreHorizontal, Pencil, Trash2, Loader2, ArrowLeft, Paperclip, SlidersHorizontal, MessageSquarePlus, Copy, Check, ArrowDown, ServerCog, ListPlus, X } from "lucide-react";
import { useConfirm, useTextPrompt } from "../../ui/confirm";
import { openFeedback } from "../Feedback";
import { Markdown } from "./Markdown";
import { ToolCard, fromRecord, LIVE_CAP, type LiveCall } from "./ToolCard";
import { openUsage, PlanNote, useChatGptSignIn, WaitingForBrowser } from "./ChatGpt";
import { FullAccessBanner } from "./LevelPicker";
import { forgetModels, ModelPicker, smallLabel, useModels } from "./ModelMenu";
import { Popover } from "./Popover";
import { ServerBar, ServerPicker, CONVERT_NOTE, type ChatServer } from "./ServerBar";
import {
  ai, chatGptError, consentNeeded, consentNote, effortChoices, effortLabel, errText, inputFrom, undoChangedQuestion, CONTEXT_WARN, AI_CHAT_CHANGED_EVENT, AI_CHATS_DELETED_EVENT, AI_LEVEL_EVENT,
  type AiChatChangedDetail, type AiChatsDeletedDetail, type AiEvent, type AiLevelDetail, type Answer, type CallRecord, type ChatItem, type ChatSettings, type ChatView, type ContextUse, type Level, type LevelInfo,
  type Limits, type ProviderView, type Usage,
} from "../../util/aiApi";
import { feedOf, type AiFeed } from "../../util/aiEvents";
import { useAiServers, sessionsOf, connectServer } from "../../util/aiServers";
import { copyText } from "../../util/clipboard";
import { IS_MOBILE } from "../../util/platform";
import { markBusy } from "../../util/detach";
import { t } from "../../i18n";

// One chat: opening it continues the same history; its provider,
// model and effort can change between messages. Replies stream in as events
// on a Channel (util/aiApi.ts), batched by the backend. In a server chat a
// reply can call tools: each call shows as a card, in order, with the text
// around it.

type Seg = { kind: "text" | "thinking" | "user"; text: string } | { kind: "call"; key: string };

interface Live {
  runId: number | null;
  /** The turn the run answers: what the chat has after it shows from `segs`. */
  userSeq: number | null;
  segs: Seg[];
  /** Each call's card, by its key: its place in `segs`. */
  calls: Record<string, LiveCall>;
  /** The card a call id's events go to. A call that repeats an id gets a
   *  card of its own, so nothing of an earlier card carries over to it. */
  cards: Record<string, string>;
  model: string;
  notices: { kind: string; text: string }[];
  usage: Usage | null;
  context: ContextUse | null;
  /** The provider took the newest request: its answer is on the way. */
  answering: boolean;
  /** When the newest event came. */
  at: number;
}

const fresh = (model: string): Live => ({ runId: null, userSeq: null, segs: [], calls: {}, cards: {}, model, notices: [], usage: null, context: null, answering: false, at: Date.now() });

const fmt = (n: number) => (n >= 10000 ? `${Math.round(n / 1000)}k` : n.toLocaleString());

/** A wait in seconds, as a provider's reset header gives it. */
const after = (s: number) => {
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  return m < 60 ? `${m}m ${s % 60}s` : `${Math.floor(m / 60)}h ${m % 60}m`;
};

/** What the provider's headers said was left of its own limits at the last
 *  request. Nothing shows for a provider that sends no such headers. */
const LimitsNote = ({ limits }: { limits: Limits }) => {
  const parts: string[] = [];
  const of = (left: number, cap: number | null) => `${fmt(left)}${cap ? ` of ${fmt(cap)}` : ""}`;
  if (limits.tokens !== null) parts.push(`${of(limits.tokens, limits.tokens_limit)} tokens`);
  if (limits.requests !== null) parts.push(`${of(limits.requests, limits.requests_limit)} requests`);
  if (!parts.length) return null;
  return (
    <span className="text-[11px] text-zinc-500 shrink-0" title="What the provider said was left of its own limits when it answered last. The figure is for your key, not for this chat.">
      provider left {parts.join(" · ")}
      {limits.reset ? ` · full again in ${after(limits.reset)}` : ""}
    </span>
  );
};

/** How much of a reply a report quotes, in code points: the feedback form
 *  takes 4,000 (MESSAGE_MAX), and the person's own words need room. */
const REPORT_QUOTE_MAX = 3000;

/** How long the message box's Stop ignores the pointer once it takes the
 *  place of Send or Queue: the click or tap that sent or queued the message
 *  is still under it. Longer for the second click of a double-click. */
const STOP_GRACE_MS = 400;
const STOP_DOUBLE_MS = 900;

/** "stop" typed while the assistant answers is Stop, not a message for later. */
const SAYS_STOP = /^\/?stop[.!]*$/i;

/** A message written while the assistant answers. The run's next step takes it
 *  along with its results; when there is none (the answer ends first), it is
 *  sent by itself once the answers before it end. Stop puts it back in the
 *  message box instead. */
interface Queued {
  id: number;
  text: string;
}

/** Messages, in order, as one text for the message box. */
const joined = (texts: string[]) => texts.filter((s) => s.trim()).join("\n\n");

/** Text from the user's terminal, for the composer's Attach (AI tab only). */
export interface Attach {
  selection: () => Promise<string | null>;
  tail: () => Promise<string | null>;
}

interface Props {
  chatId: number;
  providers: ProviderView[];
  onChanged: () => void;
  onDeleted: () => void;
  onBack?: () => void;
  /** Present in a session's AI tab: "Insert into terminal". */
  onInsert?: (code: string) => void;
  /** The open session of the chat's server: the assistant's tools act through it. */
  sessionId?: string | null;
  /** The server's level, for what the cards offer. */
  level?: Level | null;
  /** Every event of a run, for the AI terminal. `routed`: a chat with
   *  several servers sent it to each server's AI terminal itself. */
  onRunEvent?: (e: AiEvent, routed: boolean) => void;
  /** In a session's AI tab: the tab's server (its uuid). */
  tabServer?: string | null;
  attach?: Attach;
  /** The AI tab's own controls: what takes the title's place (its chat
   *  picker), what ends the bar, what the chat's settings add, and the notes
   *  shown under the bar. */
  titleSlot?: ReactNode;
  barEnd?: ReactNode;
  drawerExtra?: ReactNode;
  banner?: ReactNode;
  /** Opens the chat that "Continue in a new chat" made. Without it the
   *  chat doesn't offer that. */
  onContinued?: (chatId: number) => void;
  /** On the AI page, for a server's chat: open the server's session and its
   *  AI tab on this chat. */
  onOpenServer?: (serverUuid: string, chatId: number) => void;
  /** On the AI page: the connected session of each saved server, by uuid. A
   *  server's chat acts through its server's, as in the AI tab. */
  sessions?: Record<string, string>;
  /** "Continue in a new chat" started or ended: the AI tab holds its chat. */
  onContinuing?: (on: boolean) => void;
  /** This view is answering (a reply, or a summary) or holds queued
   *  messages, or not: the AI page and the AI tab don't switch chats under it. */
  onBusy?: (busy: boolean) => void;
  /** The backend says this chat is answering, in a view that isn't this one. */
  elsewhere?: boolean;
  /** A provider changed from here (signed in again, or saved for new chats): read them again. */
  onProviders?: () => void;
  /** Opens the providers' settings: keys, sign-ins, addresses. */
  onOpenSettings?: () => void;
}

/** Whether the chat's settings are open, kept per device. Closed by default:
 *  the chat gets the room. */
const DRAWER_KEY = "submarine-ai-options-open";
const readDrawer = () => {
  try { return localStorage.getItem(DRAWER_KEY) === "1"; } catch { return false; }
};

/** A part of the chat's settings, with its name. */
export const Section = ({ title, children }: { title: string; children: ReactNode }) => (
  <section className="px-3 sm:px-4 py-3 space-y-2 border-t border-white/5">
    <h3 className="text-[12px] font-semibold text-zinc-200">{title}</h3>
    {children}
  </section>
);

/** The longest reply, in tokens, typed in place: it counts on Enter, or once
 *  the field or the settings are left. Escape puts back what it was. */
const ReplyLimit = ({ value, cap, disabled, onSet }: { value: number | null; cap: number | null; disabled: boolean; onSet: (n: number | null) => void }) => {
  const [text, setText] = useState(value ? String(value) : "");
  useEffect(() => { setText(value ? String(value) : ""); }, [value]);
  const typed = text.trim();
  const bad = typed !== "" && !/^[1-9]\d{0,6}$/.test(typed);
  const commit = () => {
    const n = typed ? Number(typed) : null;
    if (!bad && n !== value) onSet(n);
  };
  const latest = useRef(commit);
  latest.current = commit;
  useEffect(() => () => latest.current(), []);
  return (
    <label className="block space-y-1">
      <span className={smallLabel}>Longest reply, in tokens</span>
      <input
        aria-label="Longest reply, in tokens"
        inputMode="numeric"
        value={text}
        disabled={disabled}
        placeholder="Provider's default"
        aria-invalid={bad || undefined}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") { e.preventDefault(); commit(); }
          if (e.key === "Escape") { e.stopPropagation(); setText(value ? String(value) : ""); }
        }}
        className={`block w-full sm:w-56 h-10 sm:h-8 px-2.5 bg-zinc-950 border rounded-lg text-[12px] text-zinc-100 focus:outline-none disabled:opacity-40 ${bad ? "border-rose-500/50" : "border-white/10 focus:border-primary/50"}`}
      />
      <span className={`block text-[11px] leading-snug ${bad ? "text-rose-300" : "text-zinc-500"}`}>
        {bad ? "A whole number from 1, or empty for the provider's default."
          : cap ? `Empty means the provider's default. This model writes at most ${cap.toLocaleString()} tokens in a reply, whatever is asked for here.`
          : "Empty means the provider's default."}
      </span>
    </label>
  );
};

/** Shown while the answer brings nothing new, with how long that has been: a
 *  provider that doesn't answer looked like an app that hangs. After text it
 *  shows only once that took a while. */
const Waiting = ({ live, host, after }: { live: Live; host: string; after: boolean }) => {
  const [, tick] = useState(0);
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, []);
  const s = Math.floor((Date.now() - live.at) / 1000);
  if (after && s < 10) return null;
  const mute = s >= 30 && !live.answering;
  return (
    <div data-quiet className={`flex items-center gap-2 text-[12px] ${mute ? "text-amber-300" : "text-zinc-500"}`}>
      <Loader2 size={12} className="animate-spin shrink-0" />
      <span className="min-w-0 break-words">{mute ? `No answer from ${host} yet` : `${live.model || "Waiting"}…`}{s >= 10 && <span className="tabular-nums">{` · ${s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`}`}</span>}</span>
    </div>
  );
};

/** An icon button in a chat's bar: as tall on a phone as the bar's other controls. */
export const barIcon = "h-10 w-9 sm:h-7 sm:w-7 shrink-0 rounded-lg flex items-center justify-center";

/** An on/off switch in the chat's settings. */
export const Toggle = ({ on, label, onChange, disabled }: { on: boolean; label: string; onChange: (v: boolean) => void; disabled?: boolean }) => (
  <button type="button" role="switch" aria-checked={on} disabled={disabled} onClick={() => onChange(!on)}
    className="min-h-10 sm:min-h-0 flex items-center gap-2 text-[12px] text-zinc-300 disabled:opacity-40">
    <span className={`w-7 h-4 rounded-full transition-colors relative ${on ? "bg-primary/70" : "bg-white/15"}`}>
      <span className={`absolute top-0.5 h-3 w-3 rounded-full bg-knob transition-all ${on ? "left-3.5" : "left-0.5"}`} />
    </span>
    {label}
  </button>
);

const planButton = "h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold bg-primary/15 border border-primary/30 text-primary hover:bg-primary hover:text-zinc-950 transition-all";

/** Appends to the last segment of that kind, or starts one. */
const grow = (segs: Seg[], kind: "text" | "thinking", text: string): Seg[] => {
  const last = segs[segs.length - 1];
  if (last && last.kind === kind) return [...segs.slice(0, -1), { kind, text: last.text + text }];
  return [...segs, { kind, text }];
};

/** A new card at the end, for call `id`: its events go to it from now on. */
const addCard = (l: Live, id: string, call: LiveCall): Live => {
  const key = String(l.segs.length);
  return { ...l, segs: [...l.segs, { kind: "call", key }], calls: { ...l.calls, [key]: call }, cards: { ...l.cards, [id]: key } };
};

const reduce = (l: Live, e: AiEvent): Live => {
  switch (e.type) {
    case "run_started": return { ...l, runId: e.run_id, userSeq: e.user_seq, model: e.model };
    case "user_message": return { ...l, answering: false, segs: [...l.segs, { kind: "user", text: e.text }] };
    case "model": return { ...l, model: e.model };
    case "text_delta": return { ...l, segs: grow(l.segs, "text", e.text) };
    case "thinking_delta": return { ...l, segs: grow(l.segs, "thinking", e.text) };
    case "answering": return { ...l, answering: true };
    case "notice": return { ...l, answering: l.answering && e.kind !== "retry", notices: [...l.notices, { kind: e.kind, text: e.text }] };
    case "usage": return { ...l, usage: e.usage };
    case "context": return { ...l, context: { used: e.used, limit: e.limit } };
    case "tool_call":
      return addCard(l, e.call_id, { id: e.call_id, tool: e.tool, input: e.input, needs: e.needs, reason: e.reason, red: e.red, path: e.path, preview: e.preview, how: null, command: null, out: "", err: "", started: null, record: null, server: e.server ?? null });
    case "tool_running": {
      const key = l.cards[e.call_id];
      const c = l.calls[key];
      return c ? { ...l, calls: { ...l.calls, [key]: { ...c, how: e.how, command: e.command, started: Date.now() } } } : l;
    }
    case "tool_output": {
      const key = l.cards[e.call_id];
      const c = l.calls[key];
      if (!c) return l;
      const stream = e.stream === "err" ? "err" : "out";
      if (c[stream].length >= LIVE_CAP) return l;
      return { ...l, calls: { ...l.calls, [key]: { ...c, [stream]: (c[stream] + e.text).slice(0, LIVE_CAP) } } };
    }
    case "tool_result": {
      const key = l.cards[e.call_id];
      const c = l.calls[key];
      // A result for a card that has one is another call's (the id was
      // repeated), and a call that never waited or ran has no card yet.
      if (!c || c.record) return { ...addCard(l, e.call_id, fromRecord(e.record)), answering: false };
      return { ...l, answering: false, calls: { ...l.calls, [key]: { ...c, how: e.record.how ?? c.how, out: c.out || e.record.out || "", err: c.err || e.record.err || "", record: e.record } } };
    }
    default: return l;
  }
};

/** A button that copies `text`, and says so for a moment. */
const CopyButton = ({ text, label, className }: { text: () => string; label: string; className: string }) => {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = window.setTimeout(() => setDone(false), 1500);
    return () => window.clearTimeout(t);
  }, [done]);
  return (
    <button
      type="button"
      aria-label={done ? "Copied" : label}
      title={done ? "Copied" : label}
      onClick={() => void copyText(text()).then(() => setDone(true)).catch(() => {})}
      className={className}
    >
      {done ? <Check size={11} className="text-emerald-400" /> : <Copy size={11} />}
    </button>
  );
};

/** The menu's "Copy chat": the whole chat as Markdown. */
const CopyChatItem = ({ text, onDone }: { text: () => string; onDone: () => void }) => {
  const [state, setState] = useState<"idle" | "done" | "failed">("idle");
  // The latest: a reply streaming in renders the menu again every few ms.
  const doneRef = useRef(onDone);
  doneRef.current = onDone;
  useEffect(() => {
    if (state === "idle") return;
    const t = window.setTimeout(() => { setState("idle"); if (state === "done") doneRef.current(); }, 700);
    return () => window.clearTimeout(t);
  }, [state]);
  return (
    <button type="button" className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200 flex items-center gap-2"
      title="The whole chat as Markdown: messages, commands and notes"
      onClick={() => void copyText(text()).then(() => setState("done")).catch(() => setState("failed"))}>
      {state === "done" ? <Check size={12} className="text-emerald-400" /> : <Copy size={12} />}
      {state === "done" ? "Copied" : state === "failed" ? "Couldn't copy" : "Copy chat"}
    </button>
  );
};

/** A fence longer than any run of backticks in `text`, so the block holds it whole. */
const fenceFor = (text: string) => "`".repeat(Math.max(3, ...Array.from(text.matchAll(/`+/g), (m) => m[0].length + 1)));

/** What one call did, for the chat's copy as Markdown. */
const callMarkdown = (c: CallRecord, where: string): string => {
  const on = where ? ` on ${where}` : "";
  const end = c.summary || c.state;
  if (c.tool === "run_command") {
    const cmd = c.command || String(c.input.command ?? "");
    const f = fenceFor(cmd);
    return `Command${on} (${end}):\n\n${f}sh\n${cmd}\n${f}`;
  }
  if (c.tool === "copy_to_workspace" || c.tool === "copy_from_workspace") {
    const [a, b] = c.tool === "copy_to_workspace" ? ["the server", "the workspace"] : ["the workspace", "the server"];
    return `Copied${on} from ${a}: \`${String(c.input.from ?? "")}\` to ${b}: \`${c.path || String(c.input.to ?? "")}\` (${end})`;
  }
  const verb: Record<string, string> = {
    list_directory: "Listed", read_file: "Read", write_file: "Wrote", edit_file: "Edited",
    workspace_list: "Listed in the workspace", workspace_read: "Read in the workspace", workspace_write: "Wrote in the workspace",
  };
  return `${verb[c.tool] ?? c.tool}${on}: \`${c.path || String(c.input.path ?? "")}\` (${end})`;
};

/** The whole chat as Markdown: the messages, the calls, and the chat's notes. */
const chatMarkdown = (v: ChatView, nameOf: (uuid: string | undefined) => string | null): string => {
  const out = [`# ${v.title}`];
  for (const i of v.items) {
    if (i.kind === "note") {
      if (i.text) out.push(`*${i.text}*`);
    } else if (i.kind === "user") {
      for (const said of i.results ? i.said ?? [] : [i.text]) if (said) out.push(`**You:**\n\n${said}`);
    } else {
      if (i.text) out.push(`**Assistant:**\n\n${i.text}`);
      for (const c of i.calls ?? []) out.push(callMarkdown(c, nameOf(c.server) ?? ""));
    }
  }
  return `${out.join("\n\n")}\n`;
};

export const ChatPanel = ({
  chatId, providers, onChanged, onDeleted, onBack, onInsert, sessionId: givenSession = null, level: givenLevel = null, onRunEvent, attach,
  titleSlot, barEnd, drawerExtra, banner, onContinued, onOpenServer, sessions, onContinuing, onBusy, elsewhere = false, tabServer = null,
  onProviders, onOpenSettings,
}: Props) => {
  const confirm = useConfirm();
  const prompt = useTextPrompt();
  const [view, setView] = useState<ChatView | null>(null);
  // The session the assistant's tools act through: the tab's, or on the AI
  // page the chat's server's when it is connected.
  const onPage = sessions !== undefined;
  const sessionId = givenSession ?? (view?.server_uuid ? sessions?.[view.server_uuid] ?? null : null);
  // On the AI page, the level that session's calls are decided at: shown as
  // the AI tab shows it, with Full access's banner.
  const [pageLevel, setPageLevel] = useState<LevelInfo | null>(null);
  const pageServer = onPage && sessionId ? view?.server_uuid ?? null : null;
  useEffect(() => {
    if (!pageServer || !sessionId) { setPageLevel(null); return; }
    let gone = false;
    const read = () => ai.levelInfo(pageServer, sessionId).then((i) => { if (!gone) setPageLevel(i); }).catch(() => {});
    void read();
    const onChange = (e: Event) => { if ((e as CustomEvent<AiLevelDetail>).detail?.serverUuid === pageServer) void read(); };
    window.addEventListener(AI_LEVEL_EVENT, onChange);
    return () => { gone = true; window.removeEventListener(AI_LEVEL_EVENT, onChange); };
  }, [pageServer, sessionId]);
  const level = givenLevel ?? pageLevel?.level ?? null;

  // A chat with several servers: its servers, each one's open session (from
  // its own tab) and level. A chat about one server shows its server the same
  // way on the AI page, where servers can be added to it.
  const allServers = useAiServers();
  const multi = !!view?.multi;
  const members = useMemo<ChatServer[]>(() => {
    if (!view) return [];
    if (view.multi) return view.servers.filter((s) => !s.removed).map((s) => ({ uuid: s.uuid, label: s.label, handle: s.handle, ftp: s.ftp, facts: s.facts }));
    if (view.server_uuid) {
      return [{ uuid: view.server_uuid, label: view.server_label ?? "Server", handle: null, ftp: !!allServers.find((x) => x.uuid === view.server_uuid)?.ftp, facts: view.facts }];
    }
    return [];
  }, [view, allServers]);
  const memberKey = members.map((m) => m.uuid).join(",");
  /** The open session of each server in `uuids`: the tab's own one as the tab has it. */
  const sessionsFor = useCallback((uuids: string[]) => {
    const out = sessionsOf(allServers, uuids);
    if (tabServer && givenSession && uuids.includes(tabServer)) out[tabServer] = givenSession;
    return out;
  }, [allServers, tabServer, givenSession]);
  const memberSessions = useMemo(() => sessionsFor(memberKey ? memberKey.split(",") : []), [sessionsFor, memberKey]);
  const sessionsKey = JSON.stringify(memberSessions);
  const [memberLevels, setMemberLevels] = useState<Record<string, LevelInfo>>({});
  useEffect(() => {
    if (!multi || !memberKey) { setMemberLevels({}); return; }
    let gone = false;
    const uuids = memberKey.split(",");
    const now: Record<string, string> = JSON.parse(sessionsKey);
    const read = (uuid: string) =>
      ai.levelInfo(uuid, now[uuid] ?? null).then((i) => { if (!gone) setMemberLevels((l) => ({ ...l, [uuid]: i })); }).catch(() => {});
    uuids.forEach((u) => void read(u));
    const onChange = (e: Event) => {
      const u = (e as CustomEvent<AiLevelDetail>).detail?.serverUuid;
      if (u && uuids.includes(u)) void read(u);
    };
    window.addEventListener(AI_LEVEL_EVENT, onChange);
    return () => { gone = true; window.removeEventListener(AI_LEVEL_EVENT, onChange); };
  }, [multi, memberKey, sessionsKey]);
  /** A server's name on a card, from every server the chat has had. */
  const nameOf = useCallback((uuid: string | undefined | null) => (uuid ? view?.servers.find((s) => s.uuid === uuid)?.label ?? null : null), [view]);
  // The picker to add servers is open (from the bar, or the menu).
  const [adding, setAdding] = useState(false);
  // The servers each call of a run is for, by call id: its events go to that
  // server's AI terminal.
  const callServer = useRef(new Map<string, string>());
  const runFeeds = useRef<{ by: Record<string, AiFeed>; all: AiFeed[] } | null>(null);

  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const [live, setLive] = useState<Live | null>(null);
  // What the provider's headers last said is left of its own limits. It
  // outlives the run (`live` ends with it) so the drawer keeps showing it,
  // and it isn't saved: it is a figure for the key, not for the chat.
  const [limits, setLimits] = useState<Limits | null>(null);
  const [error, setError] = useState<string | null>(null);
  // What the ChatGPT plan refused a send with, when nothing of it is stored.
  const [planError, setPlanError] = useState<string | null>(null);
  // Signed in again since the last failure.
  const [signedIn, setSignedIn] = useState(false);
  const [text, setText] = useState("");
  // Messages written while the assistant answers, until its run takes them or
  // they are sent, one at a time, after it.
  const [queue, setQueue] = useState<Queued[]>([]);
  const queueRef = useRef(queue);
  queueRef.current = queue;
  const queueSeq = useRef(0);
  const queueRev = useRef(0);
  // Stop was pressed: shown until the answer has ended, which a command on a
  // slow server can hold up for some seconds.
  const [stopping, setStopping] = useState(false);
  // The same for the code that is starting a run: before the run has its id
  // there is nothing to stop yet, so it is stopped once it has.
  const stopWanted = useRef(false);
  // The last message queued when Stop was pressed. Those up to it go back to
  // the message box once the answer has ended; later ones are sent.
  const stopMark = useRef<number | null>(null);
  const runId = live?.runId ?? null;
  // A failure here loses nothing: what the run doesn't take is sent after it.
  useEffect(() => {
    if (runId !== null) ai.queue(runId, ++queueRev.current, queue).catch(() => {});
  }, [runId, queue]);
  const [levels, setLevels] = useState<string[]>([]);
  const [menu, setMenu] = useState(false);
  // The menu hangs left from its button, inside the window: on a phone, with
  // the button near the middle of the bar, it moves right until it fits.
  const menuBox = useRef<HTMLDivElement>(null);
  const [menuShift, setMenuShift] = useState(0);
  useLayoutEffect(() => {
    if (!menu) return;
    const place = () => {
      const el = menuBox.current;
      // Its holder is as wide as the button.
      const holder = el?.parentElement;
      if (!el || !holder) return;
      const right = holder.getBoundingClientRect().right;
      setMenuShift(Math.max(0, Math.min(8 - (right - el.offsetWidth), window.innerWidth - 8 - right)));
    };
    place();
    window.addEventListener("resize", place);
    return () => window.removeEventListener("resize", place);
  }, [menu]);
  const [attachMenu, setAttachMenu] = useState(false);
  const [drawer, setDrawerState] = useState(readDrawer);
  // The settings show what answers in one line; "Change" opens the choices.
  const [picking, setPicking] = useState(false);
  // The model menu's button while the menu is open.
  const [modelMenu, setModelMenu] = useState<HTMLElement | null>(null);
  // A provider whose models are shown before the chat goes over to it.
  const [browse, setBrowse] = useState<number | null>(null);
  const closeModelMenu = useCallback(() => { setModelMenu(null); setBrowse(null); }, []);
  // "Continue in a new chat" is writing its summary.
  const [continuing, setContinuing] = useState(false);
  const drafted = useRef(false);
  const drawerRef = useRef<HTMLDivElement>(null);
  const drawerButton = useRef<HTMLButtonElement>(null);
  const composer = useRef<HTMLTextAreaElement>(null);
  // When a click or tap last sent or queued a message, for the message box's Stop.
  const clickedAt = useRef(-Infinity);
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const runEvent = useRef(onRunEvent);
  runEvent.current = onRunEvent;
  // The one of now when a run ends, not the one of when it started: that one
  // would reload the chat list with the search and filter of back then.
  const changedRef = useRef(onChanged);
  changedRef.current = onChanged;
  const providersRef = useRef(onProviders);
  providersRef.current = onProviders;
  // On the AI page, the feed of the session a run acts through: its events go
  // to that session's AI terminal too, as the AI tab's do. Taken when the run
  // starts, so a later session with the same id (the next profile's) never
  // gets them.
  const runFeed = useRef<AiFeed | undefined>(undefined);

  // Reloading doesn't clear an error: the reload after a failed run would wipe
  // the message it is meant to show. A new send or retry clears it.
  const load = useCallback(async () => {
    try {
      setView(await ai.loadChat(chatId));
    } catch (e) {
      setError(errText(e));
    }
  }, [chatId]);

  useEffect(() => {
    setView(null);
    setLive(null);
    // Another chat can be on another provider: its limits are its own.
    setLimits(null);
    setText("");
    setQueue([]);
    stick.current = true;
    drafted.current = false;
    void load();
  }, [load]);

  // A deleted chat goes from every view showing it, this one included: what
  // it held doesn't stay on screen.
  const deletedRef = useRef(onDeleted);
  deletedRef.current = onDeleted;
  useEffect(() => {
    const onGone = (e: Event) => {
      const d = (e as CustomEvent<AiChatsDeletedDetail>).detail;
      if (d?.all || d?.ids?.includes(chatId)) deletedRef.current();
    };
    window.addEventListener(AI_CHATS_DELETED_EVENT, onGone);
    return () => window.removeEventListener(AI_CHATS_DELETED_EVENT, onGone);
  }, [chatId]);

  // Renamed, or given a folder, from a list's row menu: the chat shows it
  // here too, title and all.
  useEffect(() => {
    const onChanged = (e: Event) => {
      if ((e as CustomEvent<AiChatChangedDetail>).detail?.chatId === chatId) void load();
    };
    window.addEventListener(AI_CHAT_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(AI_CHAT_CHANGED_EVENT, onChanged);
  }, [chatId, load]);

  // Queued messages hold the view too: between two answers nothing runs.
  const busyHere = !!live || continuing || queue.length > 0;

  // A run in another view ended: its answer shows here too.
  const wasElsewhere = useRef(elsewhere);
  useEffect(() => {
    if (wasElsewhere.current && !elsewhere && !busyHere) void load();
    wasElsewhere.current = elsewhere;
  }, [elsewhere, busyHere, load]);
  const busyRef = useRef(onBusy);
  busyRef.current = onBusy;
  useEffect(() => { busyRef.current?.(busyHere); }, [busyHere]);
  useEffect(() => () => { busyRef.current?.(false); }, []);
  // A tab's assistant answering: the tab, or one of its terminals, can't
  // move to another window meanwhile (util/detach), as its cards wait on
  // this page and it acts in the terminals here.
  useEffect(
    () => (busyHere && !onPage && sessionId ? markBusy(sessionId, t("Wait for the assistant to finish."), "ai") : undefined),
    [busyHere, onPage, sessionId],
  );

  // A chat that "Continue in a new chat" made opens with the summary in its
  // composer, once.
  useEffect(() => {
    if (!view?.draft || drafted.current) return;
    drafted.current = true;
    const draft = view.draft;
    setText((t) => t || draft);
  }, [view]);

  const settings = view?.settings;
  const provider = providers.find((p) => p.id === settings?.provider_id) ?? null;
  // The chat's provider now, and the one that answers: an answer goes on with
  // the provider it started with when another is picked meanwhile.
  const providerNow = useRef<number | null>(null);
  providerNow.current = settings?.provider_id ?? null;
  const runProvider = useRef<number | null>(null);
  // While a run answers, its own turns show from its events: the chat, read
  // again meanwhile (a new model, a new name), has the finished ones too.
  const userSeq = live?.userSeq ?? null;
  const items = useMemo(() => {
    const all = view?.items ?? [];
    const own = userSeq === null ? -1 : all.findIndex((i) => (i.seq ?? 0) > userSeq);
    return own < 0 ? all : all.slice(0, own);
  }, [view, userSeq]);

  useEffect(() => {
    if (!settings?.provider_id || !settings.model) { setLevels([]); return; }
    let gone = false;
    ai.effortLevels(settings.provider_id, settings.model)
      .then((l) => { if (!gone) setLevels(l); })
      .catch(() => { if (!gone && provider) setLevels(effortChoices(provider.kind, provider.kind === "compat" ? provider.profile : null)); });
    return () => { gone = true; };
  }, [settings?.provider_id, settings?.model, provider]);

  // The provider's models, for the model menu and the reply limit's hint:
  // read when the menu or the chat's settings first show.
  const browsed = providers.find((p) => p.id === browse) ?? null;
  const listed = browsed ?? provider;
  const models = useModels(listed?.id ?? null, (drawer || modelMenu !== null) && (listed?.kind !== "chatgpt" || listed.has_key));
  const canPick = !!provider && !!settings?.model;
  const model = models.models?.find((m) => m.id === settings?.model);
  /** The most the model takes as output, when the provider said so. */
  const modelCap = model?.max_output ?? null;

  const signIn = useChatGptSignIn((p) => {
    forgetModels(p.id);
    providersRef.current?.();
    // (Another view may have signed in another account.)
    if (p.id !== provider?.id) return;
    setSignedIn(true);
    setPlanError(null);
  });

  const setDrawer = (open: boolean) => {
    setDrawerState(open);
    setPicking(false);
    setBrowse(null);
    try { localStorage.setItem(DRAWER_KEY, open ? "1" : "0"); } catch { /* not kept */ }
  };
  useEffect(() => {
    if (!drawer) return;
    // Escape in a dialog or a view on top of the chat is theirs.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector('[role=dialog], [data-ai-overlay]')) setDrawer(false);
    };
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node;
      if (drawerRef.current?.contains(t) || drawerButton.current?.contains(t)) return;
      // A dialog the settings opened (turning on Auto, say) isn't outside them.
      if (t instanceof Element && t.closest("[role=dialog]")) return;
      setDrawer(false);
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onDown);
    return () => { window.removeEventListener("keydown", onKey); window.removeEventListener("mousedown", onDown); };
  }, [drawer]);

  // The message box grows with what is typed, up to about ten lines.
  useEffect(() => {
    const el = composer.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 240)}px`;
  }, [text]);

  // Follow the reply as it grows, unless the user scrolled up to read. A card
  // that waits and is taller than the view shows from its top instead: the
  // start of what the user approves stays in view, not only its end.
  useEffect(() => {
    const el = scroller.current;
    if (!el || !stick.current) return;
    el.scrollTop = el.scrollHeight;
    const card = el.querySelector<HTMLElement>("[data-waiting]");
    const above = card ? el.getBoundingClientRect().top - card.getBoundingClientRect().top : 0;
    if (above > 0) el.scrollTop -= above + 8;
  }, [view, live]);

  // Scrolled up from the end: a button brings the end back.
  const [away, setAway] = useState(false);
  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    setAway(el.scrollHeight - el.scrollTop - el.clientHeight > 240);
  };
  const toEnd = () => {
    const el = scroller.current;
    if (!el) return;
    stick.current = true;
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  };

  const onEvent = useCallback((e: AiEvent) => {
    const routed = runFeeds.current;
    // The AI tab's own handler hears a run to its end, even once this view is
    // gone (its chat deleted while answering): the tab is held until then.
    runEvent.current?.(e, !!routed);
    // Nothing else does once this view is gone: a run winding down after Lock
    // reaches no session's feed (the next profile's have the same ids) and
    // reloads nothing.
    if (!alive.current) return;
    if (routed) {
      // A chat with several servers: a call's events go to its server's AI
      // terminal, the run's own (start, end) to each of them.
      let uuid: string | undefined;
      if (e.type === "tool_call") {
        uuid = e.server;
        if (uuid) callServer.current.set(e.call_id, uuid);
      } else if (e.type === "tool_running" || e.type === "tool_output") {
        uuid = callServer.current.get(e.call_id);
      } else if (e.type === "tool_result") {
        uuid = e.record.server ?? callServer.current.get(e.call_id);
      } else {
        routed.all.forEach((f) => f.emit(e, chatId));
      }
      if (uuid) routed.by[uuid]?.emit(e, chatId);
    } else {
      runFeed.current?.emit(e, chatId);
    }
    const at = Date.now();
    setLive((cur) => ({ ...reduce(cur ?? fresh(""), e), at }));
    if (e.type === "user_message") setQueue((q) => q.filter((x) => x.id !== e.id));
    if (e.type === "limits" && runProvider.current === providerNow.current) setLimits(e.limits);
    if (e.type === "run_started" && stopWanted.current) void ai.stop(e.run_id).catch(() => {});
    if (e.type === "run_finished") {
      // Stopped from outside (the AI terminal's Ctrl+C, the chat's menu): the
      // queue stops with it, as with the Stop here.
      if (e.stop === "stopped") stopMark.current ??= queueSeq.current;
      // The plan's refusal can be a sign-in that ended: the provider says so.
      if (chatGptError(e.error)) providersRef.current?.();
      // A failed run marks its message ("No answer: …"), which the reload
      // shows; the error isn't repeated in a box of its own.
      void load().then(() => setLive(null));
      changedRef.current();
    }
  }, [load, chatId]);

  /** Asks once per provider before anything goes to it. The yes is for the
   *  host the dialog names: if the provider's address changed since this
   *  list was read, the backend refuses it, and the dialog asks once more
   *  with the address it has now. */
  const askConsent = async (providerId: number): Promise<boolean> => {
    let list = providers;
    for (let again = false; ; again = true) {
      const p = list.find((x) => x.id === providerId);
      if (!p) return false;
      const note = consentNote(p);
      const ok = await confirm({
        title: `Send chats to ${p.host}?`,
        message:
          `Messages you send, and everything the assistant reads on your servers (command output, file contents, folder listings), will be sent to ${p.host}. Submarine sends it nowhere else. Don't use the assistant on servers whose data must not leave them.` +
          (note ? `\n\n${note}` : ""),
        okLabel: "Continue",
        safeDefault: true,
      });
      if (!ok) return false;
      try {
        await ai.consent(providerId, p.host);
        return true;
      } catch (e) {
        if (again || !String(e).startsWith("[AI] CONSENT_HOST")) throw e;
        list = await ai.providers();
      }
    }
  };

  // What a failed send or summary shows. Consent is asked only for the chat's
  // own provider; a consent tag that names another one means this view is
  // behind (the chat's provider changed meanwhile), so the chat is read again.
  const failText = (e: unknown): string => {
    if (chatGptError(e)) {
      setPlanError(chatGptError(e));
      onProviders?.();
    }
    if (consentNeeded(e) === null) return errText(e);
    void load();
    return "This chat's provider changed meanwhile. Check it, then try again.";
  };

  /** Puts the queued messages back in the message box, after `first` and
   *  before what is typed there: the queue stops, and nothing is lost. A
   *  send that never started (a no to the provider's consent dialog, no
   *  provider, the chat answering elsewhere) does this, so nothing else is
   *  sent after a no, or into the same failure. */
  const putBack = (first: string[] = []) => {
    const queued = queueRef.current.map((q) => q.text);
    setQueue([]);
    setText((typed) => joined([...first, ...queued, typed]));
  };

  const start = async (kind: "send" | "retry", body?: string) => {
    setError(null);
    setPlanError(null);
    setSignedIn(false);
    stopWanted.current = false;
    setStopping(false);
    stick.current = true;
    callServer.current.clear();
    if (multi) {
      // Each server's feed, taken now: a later session with the same id (the
      // next profile's) never gets this run's events.
      const by: Record<string, AiFeed> = {};
      for (const [uuid, sid] of Object.entries(memberSessions)) {
        const f = feedOf(sid);
        if (f) by[uuid] = f;
      }
      runFeeds.current = { by, all: Object.values(by) };
      runFeed.current = undefined;
    } else {
      runFeeds.current = null;
      runFeed.current = onPage && sessionId ? feedOf(sessionId) : undefined;
    }
    setLive(fresh(settings?.model ?? ""));
    runProvider.current = settings?.provider_id ?? null;
    const runSessions = multi ? memberSessions : null;
    const go = async () => {
      const id = await (kind === "send" ? ai.send(chatId, body ?? "", onEvent, sessionId, runSessions) : ai.retry(chatId, onEvent, sessionId, runSessions));
      if (stopWanted.current) void ai.stop(id).catch(() => {});
    };
    try {
      await go();
      if (kind === "send") void load();
    } catch (e) {
      const pid = consentNeeded(e);
      const own = pid !== null && pid === settings?.provider_id ? pid : null;
      try {
        // Stopped before it started: nothing is asked, and nothing is sent.
        if (own !== null && !stopWanted.current && (await askConsent(own))) {
          await go();
          if (kind === "send") void load();
          onChanged();
          return;
        }
        // A no to the dialog shows nothing; any other error does.
        if (own === null) setError(failText(e));
      } catch (e2) {
        setError(failText(e2));
      }
      setLive(null);
      putBack(kind === "send" && body ? [body] : []);
    }
  };

  /** Sends the message, or queues it while an answer runs (or queued
   *  messages wait: it goes after them). */
  const send = () => {
    const body = text.trim();
    if (!body || continuing) return;
    setText("");
    if (live && SAYS_STOP.test(body)) {
      requestStop();
      return;
    }
    if (live || queue.length > 0) {
      const id = ++queueSeq.current;
      setQueue((q) => [...q, { id, text: body }]);
      return;
    }
    void start("send", body);
  };

  // A queued message no step took goes once the answer before it ends. After
  // Stop, what was queued until then goes back to the message box instead: a
  // next answer right away would look as if Stop had done nothing.
  const drain = useRef<() => void>(() => {});
  drain.current = () => {
    if (live || continuing || !view) return;
    setStopping(false);
    const upTo = stopMark.current ?? -1;
    stopMark.current = null;
    const back = queue.filter((q) => q.id <= upTo);
    if (back.length > 0) {
      setQueue(queue.filter((q) => q.id > upTo));
      setText((typed) => joined([...back.map((q) => q.text), typed]));
      return;
    }
    if (queue.length === 0) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    void start("send", next.text);
  };
  useEffect(() => { drain.current(); }, [live, continuing, view, queue]);

  /** A queued message back in the message box, before what is typed there. */
  const editQueued = (id: number) => {
    const q = queueRef.current.find((x) => x.id === id);
    if (!q) return;
    setQueue((list) => list.filter((x) => x.id !== id));
    setText((typed) => joined([q.text, typed]));
    composer.current?.focus();
  };

  const removeQueued = (id: number) => setQueue((list) => list.filter((x) => x.id !== id));

  /** Every Stop here. Before the run has its id, and for the summary of
   *  "Continue in a new chat", the chat's runs are stopped; one that isn't
   *  there yet is stopped as it starts (`stopWanted`). Pressed again, it asks
   *  again. */
  const requestStop = () => {
    stopWanted.current = true;
    stopMark.current = queueSeq.current;
    setStopping(true);
    (live?.runId != null ? ai.stop(live.runId) : ai.stopChat(chatId)).catch((e) => {
      if (!alive.current) return;
      setStopping(false);
      setError(errText(e));
    });
  };
  // The summary's run is there only once what the new chat needs was checked,
  // and its id isn't known here.
  useEffect(() => {
    if (!stopping || !continuing) return;
    const again = window.setInterval(() => void ai.stopChat(chatId).catch(() => {}), 500);
    return () => window.clearInterval(again);
  }, [stopping, continuing, chatId]);

  // The message box's Stop takes the Send button's place, so the second
  // click of a double-click on Send, or a quick second tap, would land on it:
  // those stop nothing (see STOP_GRACE_MS), and every other press does.
  const stopFromComposer = (e: React.MouseEvent) => {
    const since = performance.now() - clickedAt.current;
    if (e.detail > 0 && since < (e.detail > 1 ? STOP_DOUBLE_MS : STOP_GRACE_MS)) return;
    requestStop();
  };

  const decide = async (callId: string, answer: Answer) => {
    if (live?.runId == null) return;
    try {
      await ai.decide(live.runId, callId, answer);
    } catch (e) {
      setError(errText(e));
    }
  };

  // The card's path and this chat go with the id: a log entry that isn't
  // this card's change is refused.
  // In a chat with several servers, through the session of the card's server.
  const undo = async (actionId: number, path: string, server?: string | null) => {
    const sid = multi ? (server ? memberSessions[server] ?? null : null) : sessionId;
    if (!sid) {
      setError(multi && server ? `Connect ${nameOf(server) ?? "the server"} to undo a change there.` : "Open the server's session to undo a change.");
      return;
    }
    try {
      await ai.undo(actionId, sid, false, path, chatId);
    } catch (e) {
      if (!String(e).startsWith("[AI] UNDO_CHANGED")) { setError(errText(e)); return; }
      const ok = await confirm(undoChangedQuestion(path));
      if (!ok) return;
      try { await ai.undo(actionId, sid, true, path, chatId); } catch (e2) { setError(errText(e2)); return; }
    }
    await load();
  };

  /** Sets the chat's servers (the whole list): it becomes one with several
   *  if it isn't. New servers are probed through their open sessions. */
  const setServers = async (uuids: string[]) => {
    setError(null);
    try {
      const v = await ai.setChatServers(chatId, uuids.map((u) => ({ serverUuid: u, sessionId: sessionsFor([u])[u] ?? null })));
      if (alive.current) setView(v);
      onChanged();
    } catch (e) {
      if (alive.current) setError(errText(e));
    }
  };

  /** Sets the chat's workspace folder on this computer, or takes it away
   *  (`pick` false). The folder comes from the system's folder picker. */
  const setWorkspace = async (pick: boolean) => {
    setError(null);
    try {
      let folder: string | null = null;
      if (pick) {
        folder = await invoke<string | null>("pick_local_directory");
        if (!folder) return;
      }
      const v = await ai.setChatWorkspace(chatId, folder);
      if (alive.current) setView(v);
      onChanged();
    } catch (e) {
      if (alive.current) setError(errText(e));
    }
  };

  // The settings on their way to being saved: a second change made meanwhile
  // (the effort right after the model) builds on them, not on the ones before.
  const saving = useRef<ChatSettings | null>(null);
  const change = async (patch: Partial<ChatSettings>) => {
    if (!settings) return;
    const next = { ...(saving.current ?? settings), ...patch };
    saving.current = next;
    // What was picked shows at once; the chat read again shows what was saved.
    setView((v) => (v ? { ...v, settings: next } : v));
    try {
      await ai.setChatSettings(chatId, next);
      onChanged();
    } catch (e) {
      setError(errText(e));
    }
    if (saving.current !== next) return;
    saving.current = null;
    await load();
  };

  const takeProvider = (p: ProviderView, model: string) => {
    setBrowse(null);
    // The limits on screen are the old provider's.
    setLimits(null);
    const { effort, max_tokens, show_reasoning, fallback } = p.defaults;
    void change({ provider_id: p.id, model, effort, max_tokens, show_reasoning, fallback });
  };
  const pickProvider = (id: number) => {
    const p = providers.find((x) => x.id === id);
    if (!p) return;
    if (id === settings?.provider_id) setBrowse(null);
    // One saved without a model answers once one of its models is picked.
    else if (!p.model) setBrowse(id);
    else takeProvider(p, p.model);
  };
  const pickModel = (id: string) => {
    if (browsed) takeProvider(browsed, id);
    else void change({ model: id });
  };

  const rename = async () => {
    setMenu(false);
    const t = await prompt({ title: "Rename chat", initialValue: view?.title ?? "", okLabel: "Rename" });
    if (t == null) return;
    try { await ai.renameChat(chatId, t); await load(); onChanged(); } catch (e) { setError(errText(e)); }
  };

  const remove = async () => {
    setMenu(false);
    const hadServers = !!view?.server_uuid || !!view?.servers.length;
    const ok = await confirm({
      title: "Delete this chat?",
      message: hadServers
        ? "It is removed from this device.\n\nThe activity log keeps the commands the assistant ran in it and the earlier content of files it changed, for up to 90 days. You can clear the log in Activity."
        : "It is removed from this device.",
      okLabel: "Delete",
      destructive: true,
      safeDefault: true,
    });
    if (!ok) return;
    // A server chat's commands and earlier file contents can go with it.
    const clear = hadServers && (await confirm({
      title: "Clear its activity too?",
      message: "The activity log keeps the commands this chat ran and the earlier content of files it changed, for up to 90 days. Clear them now? Then its changes can't be undone.",
      okLabel: "Clear them",
      cancelLabel: "Keep them",
      destructive: true,
      safeDefault: true,
    }));
    // The deletion's event closes the chat here too, as in every other view.
    try { await ai.deleteChat(chatId, clear); } catch (e) { setError(errText(e)); }
  };

  /** Whether a new chat starts as this one is set now. */
  const forNew = !!provider && !!settings && provider.is_default && provider.model === settings.model && provider.defaults.effort === settings.effort
    && provider.defaults.max_tokens === settings.max_tokens && provider.defaults.show_reasoning === settings.show_reasoning && provider.defaults.fallback === settings.fallback;
  /** New chats start with this chat's provider, model and settings. */
  const useForNew = async () => {
    if (!settings?.provider_id) return;
    setError(null);
    try {
      // As it is saved now: this view's list can be behind.
      const p = (await ai.providers()).find((x) => x.id === settings.provider_id);
      if (!p) return;
      const { model, effort, max_tokens, show_reasoning, fallback } = settings;
      await ai.saveProvider({ ...inputFrom(p), model, defaults: { effort, max_tokens, show_reasoning, fallback }, is_default: true });
      onProviders?.();
    } catch (e) {
      setError(errText(e));
    }
  };

  // As a terminal's links ask. The host gets a line of its own: an address
  // can start with what looks like another host. A very long one is cut, so
  // that line and the buttons stay in view.
  const openLink = async (url: string) => {
    let host: string;
    try { host = new URL(url).host; } catch { return; }
    const shown = url.length > 300 ? `${url.slice(0, 300)}…` : url;
    const ok = await confirm({ title: "Open this link?", message: `${shown}\n\nIt opens in your browser, at ${host}.`, okLabel: "Open", safeDefault: true });
    if (ok) invoke("open_external_url", { url }).catch((e) => setError(errText(e)));
  };

  // Into the feedback form, inside the app: Google Play asks that an AI reply
  // can be reported without leaving it. The reply is in the message, where
  // the person can change it; nothing goes until they press Send.
  const report = async (item: ChatItem) => {
    const text = item.text?.trim() ?? "";
    const ok = await confirm({
      title: "Report this reply?",
      message:
        "The form for writing to the developer opens with this reply in it. Say what's wrong with it, and take out anything private from your servers. Nothing is sent until you press Send.",
      okLabel: "Open the form",
      safeDefault: true,
    });
    if (!ok) return;
    const points = Array.from(text);
    const quoted = points.length > REPORT_QUOTE_MAX ? `${points.slice(0, REPORT_QUOTE_MAX).join("")}…` : text;
    openFeedback({ append: `Report of an AI reply.\n\nThe reply:\n${quoted || "(no text)"}\n\nWhat's wrong with it: ` });
  };

  // What the messages get instead of the functions above, which are new on
  // every render, and each letter typed in the message box is one. These stay
  // the same and call the latest ones, so a letter doesn't draw every message
  // of a long chat again (see Item).
  const latest = useRef({ openLink, report, undo, onInsert });
  latest.current = { openLink, report, undo, onInsert };
  const itemLink = useCallback((url: string) => void latest.current.openLink(url), []);
  const itemReport = useCallback((item: ChatItem) => void latest.current.report(item), []);
  const canInsert = onInsert !== undefined;
  const itemInsert = useMemo(() => (canInsert ? (code: string) => latest.current.onInsert?.(code) : undefined), [canInsert]);
  /** Undo for a card, when its server's session is open. */
  const undoFor = useCallback((server: string | null | undefined) => {
    const ok = multi ? !!server && !!memberSessions[server] : !!sessionId;
    return ok ? (actionId: number, path: string) => void latest.current.undo(actionId, path, server) : undefined;
  }, [multi, memberSessions, sessionId]);

  const addAttachment = async (what: "selection" | "tail") => {
    setAttachMenu(false);
    if (!attach) return;
    const got = what === "selection" ? await attach.selection() : await attach.tail();
    if (!got || !got.trim()) {
      setError(what === "selection" ? "Nothing is selected in the terminal." : "The terminal has no output to attach.");
      return;
    }
    // The terminal shows what the server printed. Tag characters in it could
    // carry instructions nobody sees, and a ``` in it would end the block, so
    // the rest would read as the user's own words: they go, and the fence is
    // longer than any run of backticks inside.
    let body = (got.length > 64 * 1024 ? got.slice(-64 * 1024) : got).replace(/[\u{E0000}-\u{E007F}]/gu, "");
    // A cut inside an emoji leaves half of it first, which the backend can't
    // read, so the send would fail.
    const first = body.charCodeAt(0);
    if (first >= 0xdc00 && first <= 0xdfff) body = body.slice(1);
    let end = body.length;
    while (end > 0 && body.charCodeAt(end - 1) === 0x0a) end--;
    body = body.slice(0, end);
    let longest = 0;
    for (let i = 0, run = 0; i < body.length; i++) {
      run = body.charCodeAt(i) === 0x60 ? run + 1 : 0;
      if (run > longest) longest = run;
    }
    const fence = "`".repeat(Math.max(3, longest + 1));
    const label = what === "selection" ? "Selected terminal text" : "The last lines of my terminal";
    setText((t) => `${t}${t && !t.endsWith("\n") ? "\n" : ""}${label}:\n${fence}text\n${body}\n${fence}\n`);
  };

  /** "Continue in a new chat": the backend writes a summary of this chat and
   *  makes the new one, which opens with the summary in its composer. */
  const continueNew = async () => {
    if (!onContinued) return;
    setError(null);
    setPlanError(null);
    stopWanted.current = false;
    setStopping(false);
    setContinuing(true);
    onContinuing?.(true);
    const go = () => ai.continueChat(chatId, sessionId, multi ? memberSessions : null);
    try {
      let r;
      try {
        r = await go();
      } catch (e) {
        // As for a send: only the chat's own provider is asked about.
        const pid = consentNeeded(e);
        if (pid === null || pid !== settings?.provider_id) throw e;
        // A no to the dialog shows nothing, and nor does Stop.
        if (stopWanted.current || !(await askConsent(pid))) return;
        r = await go();
      }
      onChanged();
      // Only from the chat that asked: one the user left has nothing to open.
      if (alive.current) onContinued(r.chat.id);
    } catch (e) {
      if (alive.current && !String(e).includes("STOPPED")) setError(failText(e));
    } finally {
      onContinuing?.(false);
      if (alive.current) setContinuing(false);
    }
  };

  const totals = useMemo(() => {
    let input = 0, output = 0, cached = 0, cost = 0, hasCost = false;
    for (const i of view?.items ?? []) {
      if (i.kind === "assistant" && i.usage) {
        input += i.usage.input; output += i.usage.output; cached += i.usage.cache_read;
        if (typeof i.usage.cost === "number") { cost += i.usage.cost; hasCost = true; }
      }
    }
    return { input, output, cached, cost: hasCost ? cost : null };
  }, [view]);

  const lastFailure = (() => {
    const items = view?.items ?? [];
    for (let i = items.length - 1; i >= 0; i--) {
      if (items[i].kind === "note") continue;
      return items[i].kind === "user" ? items[i].failed ?? null : null;
    }
    return null;
  })();
  const lastUserFailed = !!lastFailure;

  if (!view) {
    return (
      <div className="flex-1 flex items-center justify-center text-zinc-500 text-sm">
        {error ? <span className="text-rose-300">{error}</span> : <Loader2 size={16} className="animate-spin" />}
      </div>
    );
  }

  const kind = provider?.kind ?? "compat";
  const profile = provider && provider.kind === "compat" ? provider.profile : null;
  const running = !!live || continuing;
  // What keeps a ChatGPT plan from answering: the sign-in as it is now, or
  // what the last send was refused with. An earlier refusal says nothing
  // about a sign-in made since.
  const refused = planError ?? (signedIn ? null : chatGptError(lastFailure?.error ?? ""));
  const planStop = kind !== "chatgpt" || running ? null
    : !provider?.account?.signed_in ? "CHATGPT_SIGN_IN"
    : !provider.account.plan ? "CHATGPT_NO_PLAN"
    : refused;
  const modelName = model?.name || settings?.model || "";
  const modelNote = browsed ? `Pick a model to go on with ${browsed.name}.`
    : live ? "This answer goes on as it started. A change counts from the next one."
    : view.items.length > 0 ? "After a switch the whole chat is read again without the provider's cache, so the next message uses more."
    : null;
  const picker = (place: "menu" | "panel") => settings && (
    <ModelPicker
      providers={providers}
      provider={listed}
      settings={browsed ? { ...settings, model: "" } : settings}
      levels={browsed ? [] : levels}
      models={models}
      disabled={continuing}
      onProvider={pickProvider}
      onModel={pickModel}
      onEffort={(e) => void change({ effort: e })}
      onOpenSettings={onOpenSettings && (() => { closeModelMenu(); setDrawer(false); onOpenSettings(); })}
      note={modelNote}
      height={place === "menu" ? "h-52" : "max-h-52"}
      autoFocus={place === "menu" && !IS_MOBILE}
    />
  );
  // With tools, a run has steps: what is written meanwhile goes along with the
  // next one, which a card that waits for the user holds up.
  const hasSteps = members.length > 0 || !!view.workspace;
  const cardWaits = !!live && Object.values(live.calls).some((c) => c.needs !== "none" && !c.how && !c.record);
  const queueNote = hasSteps
    ? cardWaits ? "The assistant reads this once you answer the card above" : "The assistant reads this at its next step, or right after this answer"
    : queue.length === 1 ? "Queued: sent when this answer ends" : `Queued: ${queue.length} messages, sent one at a time as each answer ends`;
  // The context meter: the last request's input against the model's limit.
  const context = live?.context ?? view.context;
  const share = context?.limit ? context.used / context.limit : null;
  const canContinue = !!onContinued && view.items.some((i) => i.kind === "assistant");
  const serverChat = !!view.server_uuid;
  // Only at Ask: at Ask every command, the list's commands ask too. In a chat
  // with several servers, by the card's server.
  const canAlwaysOn = (server: string | null | undefined) => (multi ? !!server && memberLevels[server]?.level === "ask" : level === "ask");
  const lastText = live ? live.segs.map((s, i) => (s.kind === "text" ? i : -1)).reduce((a, b) => Math.max(a, b), -1) : -1;
  // The server bar: a chat with several servers always; on the AI page any
  // chat (servers can be added to it); in a tab, a chat about the tab's
  // server only while servers are being added (the tab's bar has its level).
  const showBar = multi || onPage || adding;
  const barLevels: Record<string, LevelInfo | undefined> = multi ? memberLevels : view.server_uuid && pageLevel ? { [view.server_uuid]: pageLevel } : {};
  // Adding a server makes a chat with history one with several: said once, in the picker.
  const converts = !multi && view.items.length > 0;
  const fullMembers = multi ? members.filter((m) => memberLevels[m.uuid]?.level === "full" && memberSessions[m.uuid]) : [];
  const autoMembers = multi ? members.filter((m) => memberLevels[m.uuid]?.level === "auto") : [];

  return (
    <div className="flex-1 flex flex-col min-h-0 min-w-0">
      {/* One bar: the title (or the tab's chat picker), the chat's settings,
          the menu. Stop is in the message box, in the Send button's place, and
          the model is picked under it.
          The settings are in the drawer under the bar, closed by default. */}
      <div className="relative shrink-0 z-20">
        <div className="h-11 px-1 sm:px-2 flex items-center gap-1 sm:gap-1.5 border-b border-white/5 bg-white/[0.02]">
          {onBack && (
            <button type="button" aria-label="Back to chats" onClick={onBack} className={`${barIcon} text-zinc-400 hover:text-zinc-100 hover:bg-white/5`}>
              <ArrowLeft size={16} />
            </button>
          )}
          {titleSlot ?? <div className="flex-1 min-w-0 px-1 text-[13px] font-semibold text-zinc-100 truncate" dir="auto">{view.title}</div>}
          <button
            ref={drawerButton}
            type="button"
            aria-label="Chat settings"
            aria-expanded={drawer}
            title="Chat settings"
            onClick={() => setDrawer(!drawer)}
            className={`${barIcon} ${drawer ? "text-primary bg-primary/10" : "text-zinc-400 hover:text-zinc-100 hover:bg-white/5"}`}
          >
            <SlidersHorizontal size={14} />
          </button>
          <div className="relative">
            <button type="button" aria-label="Chat menu" onClick={() => setMenu((m) => !m)} className={`${barIcon} text-zinc-400 hover:text-zinc-100 hover:bg-white/5`}>
              <MoreHorizontal size={16} />
            </button>
            {menu && (
              <div ref={menuBox} style={{ right: -menuShift }} className="absolute top-11 sm:top-9 z-40 w-56 rounded-xl border border-white/10 bg-shade-16161a shadow-2xl p-1 text-[12px]">
                <button type="button" className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200 flex items-center gap-2" onClick={() => void rename()}>
                  <Pencil size={12} /> Rename
                </button>
                <button type="button" disabled={running} className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200 flex items-center gap-2 disabled:opacity-40"
                  title={running ? "The servers can change once this answer ends" : "Let the assistant work on more servers in this chat"} onClick={() => { setMenu(false); setAdding(true); }}>
                  <ServerCog size={12} /> Add servers
                </button>
                <CopyChatItem text={() => chatMarkdown(view, nameOf)} onDone={() => setMenu(false)} />
                {canContinue && (
                  <button type="button" disabled={running} className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200 flex items-center gap-2 disabled:opacity-40"
                    title={running ? "Once this answer ends" : "A new chat that starts from a summary of this one"} onClick={() => { setMenu(false); void continueNew(); }}>
                    <MessageSquarePlus size={12} /> Continue in a new chat
                  </button>
                )}
                <button type="button" className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-rose-500/10 text-rose-300 flex items-center gap-2" onClick={() => void remove()}>
                  <Trash2 size={12} /> Delete
                </button>
              </div>
            )}
          </div>
          {barEnd}
        </div>

        {drawer && (
          <div ref={drawerRef} data-chat-settings="" className="absolute left-0 right-0 top-full max-h-[calc(100vh-17rem)] sm:max-h-[70vh] overflow-y-auto custom-scrollbar border-b border-white/10 bg-shade-141417 shadow-2xl shadow-black/60">
            <div className="max-w-3xl mx-auto">
              <div className="sticky top-0 z-10 h-11 sm:h-10 pl-3 sm:pl-4 pr-1 sm:pr-2 flex items-center bg-shade-141417">
                <h2 className="flex-1 text-[13px] font-semibold text-zinc-100">Chat settings</h2>
                <button type="button" aria-label="Close chat settings" title="Close" onClick={() => setDrawer(false)} className={`${barIcon} text-zinc-400 hover:text-zinc-100 hover:bg-white/5`}>
                  <X size={15} />
                </button>
              </div>
              <Section title="What answers">
                {canPick && (
                  <div className="flex flex-wrap items-center gap-2">
                    <div className="flex-1 min-w-[10rem]">
                      <div className="text-[12.5px] text-zinc-200 truncate" dir="auto">{modelName}</div>
                      <div className="text-[11px] text-zinc-500 truncate">{provider.name}{levels.length > 0 && ` · ${settings.effort ? effortLabel(kind, profile, settings.effort) : "Default"} effort`}</div>
                    </div>
                    {forNew ? (
                      <span className="flex items-center gap-1.5 text-[11px] text-zinc-500"><Check size={12} className="text-emerald-400" /> New chats start with this</span>
                    ) : (
                      <button type="button" disabled={continuing} onClick={() => void useForNew()} title="New chats start with this provider, model, effort and the settings under Advanced"
                        className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 disabled:opacity-40">
                        Use for new chats
                      </button>
                    )}
                    <button type="button" aria-expanded={picking} disabled={continuing} onClick={() => setPicking((p) => !p)}
                      className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 disabled:opacity-40">
                      {picking ? "Done" : "Change model"}
                    </button>
                  </div>
                )}
                {(picking || !canPick) && <div className={canPick ? "pt-1" : ""}>{picker("panel")}</div>}
              </Section>
              {drawerExtra}
              {/* A folder on this computer for the chat: desktop only. */}
              {!IS_MOBILE && (
                <Section title="Workspace folder">
                  <div className="flex flex-wrap items-center gap-2">
                    {view.workspace ? (
                      <>
                        <span className="flex-1 min-w-[8rem] truncate font-mono text-[11.5px] text-zinc-300" dir="ltr" title={view.workspace}>{view.workspace}</span>
                        <button type="button" disabled={running} onClick={() => void setWorkspace(true)} className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 disabled:opacity-40">Change</button>
                        <button type="button" disabled={running} onClick={() => void setWorkspace(false)} className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 disabled:opacity-40">Remove</button>
                      </>
                    ) : (
                      <button type="button" disabled={running} onClick={() => void setWorkspace(true)} className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 disabled:opacity-40">Choose a folder</button>
                    )}
                    {live && <span className="text-[11px] text-zinc-500">It can change once this answer ends.</span>}
                  </div>
                  <p className="text-[11px] text-zinc-500 leading-snug">
                    {members.length > 0
                      ? "The assistant can list, read and write this folder on your computer, and copy files between it and a server. Writes and copies follow the server's permission level."
                      : "The assistant can list, read and write this folder on your computer. In a chat without a server, every write asks first."}
                    {" "}The provider gets the folder's name and the files the assistant reads, nothing else from this computer.
                  </p>
                </Section>
              )}
              {kind !== "chatgpt" && settings && (
                <details className="group/adv border-t border-white/5">
                  <summary className="cursor-pointer select-none list-none px-3 sm:px-4 min-h-11 sm:min-h-10 flex items-center gap-1.5 text-[12px] font-semibold text-zinc-200">
                    <ChevronDown size={13} className="text-zinc-500 transition-transform group-open/adv:rotate-0 -rotate-90" /> Advanced
                  </summary>
                  <div className="px-3 sm:px-4 pb-3 space-y-3">
                    <ReplyLimit value={settings.max_tokens} cap={modelCap} disabled={continuing} onSet={(n) => void change({ max_tokens: n })} />
                    {kind === "anthropic" && (
                      <div className="flex flex-col gap-2">
                        <Toggle on={settings.show_reasoning} disabled={continuing} label="Reasoning summaries" onChange={(v) => void change({ show_reasoning: v })} />
                        <Toggle on={settings.fallback} disabled={continuing} label="Retry on another model when declined" onChange={(v) => void change({ fallback: v })} />
                      </div>
                    )}
                  </div>
                </details>
              )}
              {(context || totals.input + totals.output > 0 || totals.cost !== null || limits) && (
                <Section title="Used so far">
                  <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5">
                    {context && (
                      <span className="text-[11px] text-zinc-500 flex items-center gap-1.5" title="How much of the model's context the last request filled">
                        context {fmt(context.used)}{context.limit ? ` of ${fmt(context.limit)}` : ""}
                        {share !== null && (
                          <span className="w-16 h-1.5 rounded-full bg-white/10 overflow-hidden" aria-label={`${Math.round(share * 100)}% of the context`}>
                            <span className={`block h-full ${share >= CONTEXT_WARN ? "bg-amber-400" : "bg-primary/70"}`} style={{ width: `${Math.min(100, Math.round(share * 100))}%` }} />
                          </span>
                        )}
                      </span>
                    )}
                    {(totals.input + totals.output > 0 || totals.cost !== null) && (
                      <span className="text-[11px] text-zinc-500" title="Tokens used by this chat">
                        {totals.input + totals.output > 0 && <>in {fmt(totals.input)}{totals.cached > 0 && ` (${fmt(totals.cached)} cached)`} · out {fmt(totals.output)}</>}
                        {totals.cost !== null && <> · ${totals.cost.toFixed(4)}</>}
                      </span>
                    )}
                    {limits && <LimitsNote limits={limits} />}
                  </div>
                </Section>
              )}
            </div>
          </div>
        )}
      </div>
      {showBar && (
        <ServerBar
          members={members}
          all={allServers}
          sessions={multi ? memberSessions : view.server_uuid && sessionId ? { [view.server_uuid]: sessionId } : {}}
          levels={barLevels}
          onLevel={(uuid, info) => (multi ? setMemberLevels((l) => ({ ...l, [uuid]: info })) : setPageLevel(info))}
          busy={running}
          converts={converts}
          onSet={setServers}
          adding={adding}
          onAdding={setAdding}
        />
      )}
      {fullMembers.map((m) => (
        <FullAccessBanner key={m.uuid} serverName={memberLevels[m.uuid]?.name || m.label} serverUuid={m.uuid} sessionId={memberSessions[m.uuid]} info={memberLevels[m.uuid]}
          onChanged={(i) => setMemberLevels((l) => ({ ...l, [m.uuid]: i }))} />
      ))}
      {multi && members.length === 1 && autoMembers.length === 1 && (
        <div className="shrink-0 px-3 py-1 text-[11px] text-rose-200 border-b border-rose-500/30 bg-rose-500/10">
          Auto on {autoMembers[0].label}: commands run without asking, except ones that look risky.
        </div>
      )}
      {onPage && pageServer && sessionId && pageLevel?.level === "full" && (
        <FullAccessBanner serverName={pageLevel.name || view.server_label || "this server"} serverUuid={pageServer} sessionId={sessionId} info={pageLevel} onChanged={setPageLevel} />
      )}
      {onPage && pageLevel?.level === "auto" && (
        <div className="shrink-0 px-3 py-1 text-[11px] text-rose-200 border-b border-rose-500/30 bg-rose-500/10">
          Auto on {pageLevel.name || view.server_label || "this server"}: commands run without asking, except ones that look risky.
        </div>
      )}
      {elsewhere && !live && !continuing && (
        <div className="shrink-0 px-3 py-1 text-[11px] text-zinc-400 border-b border-white/5 flex items-center gap-2">
          <Loader2 size={11} className="animate-spin shrink-0" />
          <span className="flex-1">{stopping ? "Stopping the answer in the other view…" : "This chat is answering in another view."}</span>
          <button type="button" onClick={requestStop} className="h-10 sm:h-7 px-2.5 rounded-lg text-[11.5px] font-semibold border border-white/10 text-zinc-300 hover:bg-white/5">
            Stop
          </button>
        </div>
      )}
      {onPage && serverChat && !sessionId && (
        <div className="shrink-0 px-3 py-1 text-[11px] text-amber-300/80 border-b border-white/5 flex flex-wrap items-center gap-x-2 gap-y-1">
          <span className="flex-1 min-w-[12rem]">The assistant can't reach {view.server_label ?? "this server"}: it isn't connected.</span>
          {view.server_uuid && allServers.some((s) => s.uuid === view.server_uuid) && (
            <button type="button" onClick={() => connectServer(view.server_uuid!)}
              className="h-10 sm:h-7 px-2.5 rounded-lg text-[11px] font-semibold border border-amber-400/30 text-amber-200 hover:bg-amber-500/10">
              Connect
            </button>
          )}
          {onOpenServer && view.server_uuid && (
            <button type="button" onClick={() => onOpenServer(view.server_uuid!, chatId)} disabled={running}
              className="h-10 sm:h-7 px-2.5 rounded-lg text-[11px] font-semibold border border-amber-400/30 text-amber-200 hover:bg-amber-500/10 disabled:opacity-40">
              Open the server
            </button>
          )}
        </div>
      )}
      {banner}

      {/* The app keeps text from being selected; a chat's text is there to be read, selected and copied. */}
      <div ref={scroller} onScroll={onScroll} className="relative flex-1 min-h-0 overflow-y-auto px-3 py-4 space-y-4 select-text cursor-auto">
        {view.facts && (
          <details className="rounded-lg border border-white/5 bg-white/[0.02] text-[11.5px]">
            <summary className="cursor-pointer select-none px-3 py-3 sm:py-1.5 text-zinc-500">
              {view.facts_sent ? "Server facts sent to the assistant" : "Server facts (found after the chat started; used by Submarine's checks, not sent)"}
            </summary>
            <pre className="px-3 pb-2 whitespace-pre-wrap text-zinc-400 font-mono text-[11px]" dir="ltr">{view.facts}</pre>
          </details>
        )}
        {view.items.length === 0 && !live && (
          members.length === 0 && (multi || onPage) && !adding ? (
            <div className="max-w-md mx-auto mt-6 space-y-3 select-none">
              <div className="text-center space-y-1">
                <p className="text-[13.5px] text-zinc-200">Ask anything.</p>
                <p className="text-[12px] text-zinc-500">To let the assistant work on your servers, pick them here. It can use several at once, for jobs that need them together; each one keeps its own permission level.</p>
              </div>
              <div className="rounded-xl border border-white/10 bg-white/[0.02] overflow-hidden">
                <ServerPicker all={allServers} taken={[]} okLabel="Use in this chat" disabled={running} onPick={(uuids) => void setServers(uuids)} />
              </div>
            </div>
          ) : (
            <div className="text-center text-zinc-500 text-[13px] mt-10 select-none">
              {multi && members.length > 0
                ? `Ask about ${members.map((m) => m.label).join(", ")}. The assistant acts on each one only within the level set for it.`
                : serverChat ? `Ask about ${view.server_label ?? "this server"}. The assistant acts only within the level set for it.` : "Ask anything. This chat has no access to any server."}
            </div>
          )
        )}
        {items.map((item, i) => (
          <Item key={`${item.kind}-${item.seq ?? `n${i}`}`} item={item} onOpenLink={itemLink} onInsert={itemInsert} onReport={itemReport} undoFor={undoFor} nameOf={multi ? nameOf : undefined} undone={view.undone} />
        ))}
        {live && (
          <div className="space-y-2">
            {live.segs.map((s, i) =>
              s.kind === "call" ? (
                live.calls[s.key] && (
                  <ToolCard key={s.key} call={live.calls[s.key]} live canAlways={canAlwaysOn(live.calls[s.key].server)} onDecide={(a) => decide(live.calls[s.key].id, a)} onStop={requestStop} stopping={stopping}
                    onUndo={undoFor(live.calls[s.key].server)} serverName={multi ? nameOf(live.calls[s.key].server) : null} />
                )
              ) : s.kind === "user" ? (
                <Said key={i} text={s.text} />
              ) : s.kind === "thinking" ? (
                <Thinking key={i} text={s.text} open={i === live.segs.length - 1} />
              ) : (
                <div key={i} className="text-[13.5px] text-zinc-200 leading-relaxed">
                  <Markdown text={s.text} streaming={i === lastText} onOpenLink={itemLink} onInsert={itemInsert} />
                </div>
              ),
            )}
            {stopping && !Object.values(live.calls).some((c) => !c.record) ? (
              <div role="status" className="flex items-center gap-2 text-[12px] text-zinc-500"><Loader2 size={12} className="animate-spin" /> Stopping…</div>
            ) : !Object.values(live.calls).some((c) => !c.record) && (
              <Waiting live={live} host={providers.find((p) => p.id === runProvider.current)?.host ?? "the provider"} after={["text", "thinking"].includes(live.segs[live.segs.length - 1]?.kind ?? "")} />
            )}
            {live.notices.map((n, i) => (
              <div key={i} className={`text-[11.5px] rounded-lg px-3 py-1.5 border ${n.kind === "context" || n.kind === "max_sessions" || n.kind === "steps" || n.kind === "hidden" ? "text-amber-300 bg-amber-500/10 border-amber-500/20" : "text-zinc-400 bg-white/[0.03] border-white/5"}`}>{n.text}</div>
            ))}
          </div>
        )}
        {!live && canContinue && share !== null && share >= CONTEXT_WARN && (
          <div className="rounded-lg border border-amber-500/20 bg-amber-500/10 px-3 py-2 space-y-2">
            <p className="text-[12px] text-amber-200 leading-snug">
              This chat fills {Math.round(share * 100)}% of what the model can take in. Each message of a long chat costs more, and once it is full the provider refuses it or drops its start. A new chat that starts from a summary of this one avoids that.
            </p>
            <div className="flex items-center gap-2">
              <button type="button" disabled={continuing} onClick={() => void continueNew()}
                className="h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold border border-amber-400/40 text-amber-200 hover:bg-amber-500/10 flex items-center gap-1.5 disabled:opacity-70">
                {continuing ? <Loader2 size={12} className="animate-spin" /> : <MessageSquarePlus size={12} />}
                {continuing ? "Writing a summary…" : "Continue in a new chat"}
              </button>
              {continuing && (
                <button type="button" onClick={requestStop} className="h-10 sm:h-8 px-2.5 rounded-lg text-[12px] font-semibold border border-white/10 text-zinc-300 hover:bg-white/5">
                  {stopping ? "Stopping…" : "Stop"}
                </button>
              )}
            </div>
          </div>
        )}
        {continuing && !(share !== null && share >= CONTEXT_WARN) && (
          <div className="flex items-center gap-2 text-[12px] text-zinc-400">
            <Loader2 size={12} className="animate-spin" /> Writing a summary for the new chat…
            <button type="button" onClick={requestStop} className="h-10 sm:h-7 px-2 rounded-lg text-[11px] border border-white/10 text-zinc-300 hover:bg-white/5">{stopping ? "Stopping…" : "Stop"}</button>
          </div>
        )}
        {error && <div className="text-[12px] text-rose-300 bg-rose-500/10 border border-rose-500/20 rounded-lg px-3 py-2" dir="auto">{error}</div>}
        {planStop && (signIn.waiting !== null || ["CHATGPT_LIMIT", "CHATGPT_SIGN_IN", "CHATGPT_NO_PLAN"].includes(planStop)) && (
          <div data-plan-stop={planStop} className="rounded-xl border border-white/10 bg-white/[0.03] px-3 py-3 space-y-2 select-none">
            {signIn.waiting !== null ? <WaitingForBrowser again /> : planStop === "CHATGPT_LIMIT" ? (
              <>
                <p className="text-[13px] font-semibold text-zinc-100">Usage limit reached</p>
                <p className="text-[12px] text-zinc-400 leading-snug">It is your ChatGPT plan's limit, or the one set for Submarine. ChatGPT's settings show which one, and when it starts again. Another provider or model can go on with this chat.</p>
                <button type="button" onClick={openUsage} className={planButton}>Manage usage</button>
              </>
            ) : (
              <>
                <p className="text-[13px] font-semibold text-zinc-100">{planStop === "CHATGPT_SIGN_IN" ? "You're signed out of ChatGPT" : "Submarine can't use your ChatGPT plan yet"}</p>
                <p className="text-[12px] text-zinc-400 leading-snug">{planStop === "CHATGPT_SIGN_IN" ? "This chat answers with your ChatGPT plan. Sign in again to go on, or pick another provider under the message box." : "You're signed in, but didn't allow it. Allow it to go on, or pick another provider under the message box."}</p>
                <button type="button" onClick={() => void signIn.start(provider!.id)} className={planButton}>{planStop === "CHATGPT_SIGN_IN" ? "Sign in again" : "Allow plan use"}</button>
              </>
            )}
            {signIn.error && <p role="alert" className="text-[12px] text-rose-300" dir="auto">{signIn.error}</p>}
          </div>
        )}
        {lastUserFailed && !live && (
          <button type="button" onClick={() => void start("retry")} className="h-10 sm:h-8 px-3 rounded-lg text-[12px] font-semibold border border-white/10 text-zinc-300 hover:bg-white/5 flex items-center gap-1.5">
            <RotateCcw size={12} /> Try again
          </button>
        )}
        {away && (
          <div className="sticky bottom-0 flex justify-center pointer-events-none select-none">
            <button type="button" onClick={toEnd} aria-label="Jump to the latest"
              className="pointer-events-auto h-10 sm:h-8 px-3 rounded-full border border-white/10 bg-shade-16161a/95 shadow-lg shadow-black/40 text-[11.5px] text-zinc-300 hover:text-zinc-100 flex items-center gap-1.5">
              <ArrowDown size={12} /> {live ? "Follow the reply" : "Latest"}
            </button>
          </div>
        )}
      </div>

      <div className="shrink-0 border-t border-white/5">
        {queue.length > 0 && (
          <div className="px-2 pt-2 space-y-1">
            <div className="flex items-center gap-2 px-1">
              <span className="flex-1 min-w-0 text-[11px] text-zinc-500">
                {queueNote}
              </span>
              {queue.length > 1 && (
                <button type="button" onClick={() => setQueue([])}
                  className="h-10 sm:h-6 px-2 shrink-0 rounded-lg text-[11px] text-zinc-400 hover:text-rose-300 hover:bg-white/5">
                  Remove all
                </button>
              )}
            </div>
            <ul aria-label="Queued messages" className="max-h-32 overflow-y-auto space-y-1">
              {queue.map((q) => (
                <li key={q.id} className="flex items-center gap-1 rounded-lg border border-white/10 bg-white/[0.03] pl-2.5">
                  <span className="flex-1 min-w-0 truncate text-[12.5px] text-zinc-300" dir="auto" title={q.text}>{q.text}</span>
                  <button type="button" aria-label="Edit queued message" title="Back to the message box" onClick={() => editQueued(q.id)}
                    className={`${barIcon} text-zinc-500 hover:text-zinc-200 hover:bg-white/5`}>
                    <Pencil size={12} />
                  </button>
                  <button type="button" aria-label="Remove from the queue" title="Remove from the queue" onClick={() => removeQueued(q.id)}
                    className={`${barIcon} text-zinc-500 hover:text-rose-300 hover:bg-white/5`}>
                    <X size={13} />
                  </button>
                </li>
              ))}
            </ul>
          </div>
        )}
        <div className="p-2 flex items-end gap-2">
          {attach && (
            <div className="relative">
              <button type="button" aria-label="Attach" title="Attach terminal output" disabled={continuing} onClick={() => setAttachMenu((m) => !m)}
                className="h-10 w-10 shrink-0 rounded-xl border border-white/10 text-zinc-400 flex items-center justify-center hover:text-zinc-100 hover:bg-white/5 disabled:opacity-40">
                <Paperclip size={16} />
              </button>
              {attachMenu && (
                <div className="absolute left-0 bottom-12 z-20 w-60 rounded-xl border border-white/10 bg-shade-16161a shadow-2xl p-1 text-[12px]">
                  <button type="button" className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200" onClick={() => void addAttachment("selection")}>Terminal selection</button>
                  <button type="button" className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-200" onClick={() => void addAttachment("tail")}>Last 200 lines of the terminal</button>
                </div>
              )}
            </div>
          )}
          <textarea
            aria-label="Message"
            value={text}
            disabled={continuing}
            dir="auto"
            ref={composer}
            rows={2}
            placeholder={continuing ? "Answering…" : live ? (hasSteps ? "Write while the assistant works" : "Queue a message for after this answer") : "Message the assistant"}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              // A phone's keyboard has no Shift+Enter: Enter makes a new line
              // there and the Send button sends (Ctrl+Enter from a real keyboard).
              // keyCode 229: Safari's Enter that ends an IME word comes after
              // the composition, with isComposing already false.
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && e.nativeEvent.keyCode !== 229 && (!IS_MOBILE || e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                send();
              }
            }}
            className="flex-1 resize-none min-h-[3.25rem] max-h-60 bg-zinc-950 border border-white/10 rounded-xl px-3 py-2 text-[13.5px] leading-relaxed text-zinc-100 focus:outline-none focus:border-primary/50 disabled:opacity-50"
          />
          {running && (
            <button
              type="button"
              aria-label="Stop"
              aria-busy={stopping}
              title={stopping ? "Stopping…" : queue.length > 0 ? "Stop the answer. The queued messages go back to the message box." : "Stop the answer"}
              onClick={stopFromComposer}
              className="h-10 w-10 shrink-0 rounded-xl bg-rose-500/15 border border-rose-500/40 text-rose-300 flex items-center justify-center hover:bg-rose-500/25 transition-all"
            >
              {stopping ? <Loader2 size={16} className="animate-spin" /> : <Square size={14} fill="currentColor" />}
            </button>
          )}
          {/* While an answer runs, what is typed gets the Send button's place
              as Queue, and Stop moves left of it: a habit click on the last
              button never stops the answer. */}
          {(!running || (!!live && !!text.trim())) && (
            <button
              type="button"
              aria-label={live ? "Add to queue" : "Send"}
              title={live ? (hasSteps ? "Send while the assistant works" : "Send after this answer") : undefined}
              disabled={!text.trim()}
              onClick={(e) => {
                const queueing = !!live;
                // Stop takes this button's place now.
                if (e.detail > 0) clickedAt.current = performance.now();
                send();
                // The Queue button goes with the text: the box keeps the focus.
                if (queueing && !IS_MOBILE) composer.current?.focus();
              }}
              className="h-10 w-10 shrink-0 rounded-xl bg-primary/15 border border-primary/30 text-primary flex items-center justify-center disabled:opacity-40 hover:bg-primary hover:text-zinc-950 transition-all"
            >
              {live ? <ListPlus size={16} /> : <Send size={16} />}
            </button>
          )}
        </div>
        {/* What answers, in sight and one click from a change. */}
        <div className="px-2 pb-1 sm:pb-1.5 -mt-1 flex items-center justify-between gap-3">
          <button
            type="button"
            aria-label="Model and effort"
            aria-haspopup="dialog"
            aria-expanded={modelMenu !== null}
            title={provider ? `${provider.name}: ${settings?.model || "no model picked"}` : "Pick what answers"}
            disabled={continuing}
            onClick={(e) => { const el = e.currentTarget; setBrowse(null); setModelMenu((m) => (m ? null : el)); }}
            className={`h-10 sm:h-7 min-w-0 px-2 rounded-lg inline-flex items-center gap-1.5 text-[12px] disabled:opacity-40 ${modelMenu ? "bg-white/10 text-zinc-100" : provider && modelName ? "text-zinc-300 hover:bg-white/5 hover:text-zinc-100" : "text-amber-300 hover:bg-white/5"}`}
          >
            <span className="truncate" dir="auto">{provider && modelName ? modelName : "Pick a model"}</span>
            {provider && settings?.effort && levels.length > 0 && <span className="shrink-0 text-zinc-500">{effortLabel(kind, profile, settings.effort)}</span>}
            <ChevronDown size={12} className="shrink-0 text-zinc-500" />
          </button>
          {kind === "chatgpt" && <PlanNote className="min-w-0" />}
        </div>
        {modelMenu && (
          <Popover anchor={modelMenu} onClose={closeModelMenu} width={340} label="Model and effort">
            <div className="p-3">{picker("menu")}</div>
          </Popover>
        )}
      </div>
    </div>
  );
};

const Thinking = ({ text, open }: { text: string; open?: boolean }) => (
  <details open={open} className="group rounded-lg border border-white/5 bg-white/[0.02]">
    <summary className="cursor-pointer select-none list-none px-3 py-3 sm:py-1.5 text-[11.5px] text-zinc-500 flex items-center gap-1">
      <ChevronDown size={12} className="transition-transform group-open:rotate-0 -rotate-90" /> Thinking
    </summary>
    <div className="px-3 pb-2 text-[12px] text-zinc-500 whitespace-pre-wrap leading-relaxed" dir="auto">{text}</div>
  </details>
);

const Failed = ({ failed }: { failed: NonNullable<ChatItem["failed"]> }) => (
  <div className="max-w-[85%] space-y-1">
    {failed.partial && <div className="text-[12.5px] text-zinc-400 border-l-2 border-white/10 pl-2 whitespace-pre-wrap" dir="auto">{failed.partial}</div>}
    <div className={`text-[11px] ${failed.stopped ? "text-zinc-500" : "text-rose-300"}`} dir="auto">
      {failed.stopped ? "Stopped." : `No answer: ${errText(failed.error)}`}
    </div>
  </div>
);

/** A small icon button under a message: as tall as a finger on a phone. */
const msgIcon = "h-10 w-10 -my-3 sm:h-auto sm:w-auto sm:my-0 sm:p-1 flex items-center justify-center rounded hover:bg-white/5 hover:text-zinc-300";

/** The numbers behind one answer, folded away until asked for: which model
 *  wrote it, what it used, what it cost and why it ended. Only what the
 *  provider reported shows; providers that send no usage show none. */
const AnswerDetails = ({ item }: { item: ChatItem }) => {
  const u = item.usage;
  const rows: [string, string][] = [];
  if (item.model) rows.push(["Model", item.model]);
  if (item.answered_by) rows.push(["Answered by", item.answered_by]);
  if (u) {
    rows.push(["Input tokens", u.input.toLocaleString()]);
    if (u.cache_read > 0) rows.push(["Read from the provider's cache", u.cache_read.toLocaleString()]);
    if (u.cache_write > 0) rows.push(["Written to the provider's cache", u.cache_write.toLocaleString()]);
    rows.push(["Output tokens", u.output.toLocaleString()]);
    if (typeof u.cost === "number") rows.push(["Cost, as the provider counts it", `$${u.cost.toFixed(4)}`]);
  }
  if (item.stop === "cut_off") rows.push(["Ended", "at the output limit"]);
  else if (item.stop === "context_full") rows.push(["Ended", "with the model's context full"]);
  if (!rows.length) return null;
  return (
    <details className="group/det -mt-0.5">
      <summary className="cursor-pointer select-none list-none inline-flex items-center gap-1 h-10 sm:h-auto text-[10.5px] text-zinc-600 hover:text-zinc-400">
        <ChevronDown size={10} className="transition-transform group-open/det:rotate-0 -rotate-90" /> Details
      </summary>
      <dl className="mt-1 mb-1 grid grid-cols-[auto_auto] justify-start gap-x-3 gap-y-0.5 text-[10.5px] text-zinc-500">
        {rows.map(([k, v]) => (
          <div key={k} className="contents">
            <dt className="text-zinc-600">{k}</dt>
            <dd className="font-mono text-zinc-400" dir="ltr">{v}</dd>
          </div>
        ))}
      </dl>
    </details>
  );
};

/** The user's own words, as a bubble with a Copy button. */
const Said = ({ text }: { text: string }) => (
  <div className="group flex flex-col items-end gap-1">
    <div className="max-w-[85%] rounded-2xl rounded-br-md bg-primary/10 border border-primary/20 px-3 py-2 text-[13.5px] text-zinc-100 whitespace-pre-wrap break-words" dir="auto">{text}</div>
    {text && (
      <div className="select-none text-zinc-600 sm:opacity-0 sm:group-hover:opacity-100 sm:focus-within:opacity-100 [@media(hover:none)]:!opacity-100 transition-opacity">
        <CopyButton text={() => text} label="Copy this message" className={msgIcon} />
      </div>
    )}
  </div>
);

/** One finished message, drawn again only when something it shows changed: the
 *  chat gives it functions that stay the same from one render to the next. */
const Item = memo(function Item({ item, onOpenLink, onInsert, onReport, undoFor, nameOf, undone }: {
  item: ChatItem;
  onOpenLink: (url: string) => void;
  onInsert?: (code: string) => void;
  onReport: (item: ChatItem) => void;
  /** Undo for a card of this server, when it can be undone from here. */
  undoFor: (server: string | null | undefined) => ((actionId: number, path: string) => void) | undefined;
  /** In a chat with several servers: a card's server's name. */
  nameOf?: (uuid: string | undefined) => string | null;
  undone: number[];
}) {
  if (item.kind === "note") {
    const warn = item.note === "refused" || item.note === "cut_off" || item.note === "context_full" || item.note === "empty" || item.note === "hidden";
    return <div className={`text-center text-[11px] ${warn ? "text-amber-400/90" : "text-zinc-500"}`} dir="auto">{item.text}</div>;
  }
  if (item.kind === "user") {
    // A turn of tool results isn't a message: only what the user wrote during
    // that step shows, and what happened after it.
    const said = item.results ? item.said ?? [] : [item.text ?? ""];
    if (!said.length && !item.failed) return null;
    return (
      <div className="space-y-1">
        {said.map((text, j) => <Said key={j} text={text} />)}
        {item.failed && <div className="flex flex-col items-end"><Failed failed={item.failed} /></div>}
      </div>
    );
  }
  return (
    <div className="space-y-1.5">
      {item.thinking && <Thinking text={item.thinking} />}
      {item.text && (
        <div className="text-[13.5px] text-zinc-200 leading-relaxed">
          <Markdown text={item.text} onOpenLink={onOpenLink} onInsert={onInsert} />
        </div>
      )}
      {/* Keyed by place: two calls can have the same id. */}
      {item.calls?.map((c, j) => (
        <ToolCard key={j} call={fromRecord(c)} live={false} canAlways={false} onDecide={async () => {}} onUndo={undoFor(c.server)}
          undone={c.action_id != null && undone.includes(c.action_id)} serverName={nameOf?.(c.server) ?? null} />
      ))}
      <div className="flex items-center gap-2 text-[10.5px] text-zinc-600 select-none">
        {item.model && <span>{item.model}</span>}
        {item.answered_by && <span className="text-amber-400/80">· answered by {item.answered_by}</span>}
        {item.usage && <span>· {fmt(item.usage.input)} in · {fmt(item.usage.output)} out</span>}
        <span className="ml-auto flex items-center gap-1 -mr-2 sm:mr-0">
          {item.text && <CopyButton text={() => item.text ?? ""} label="Copy this reply (Markdown)" className={msgIcon} />}
          <button type="button" aria-label="Report this reply" title="Report this reply" onClick={() => onReport(item)} className={msgIcon}>
            <Flag size={11} />
          </button>
        </span>
      </div>
      <AnswerDetails item={item} />
    </div>
  );
});

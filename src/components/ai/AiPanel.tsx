import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown, History, LayoutList, Loader2, Plus, Settings, Sparkles, TerminalSquare, X } from "lucide-react";
import { ChatPanel, Section, Toggle, barIcon } from "./ChatPanel";
import { useChatMenu } from "./ChatMenu";
import { useChatActions } from "./useChatActions";
import { LevelPicker, FullAccessBanner } from "./LevelPicker";
import { ActivityView } from "./ActivityView";
import { AiSettings } from "./AiSettings";
import {
  ai, errText, AI_LEVEL_EVENT, AI_OPEN_EVENT,
  type AiEvent, type AiLevelDetail, type AiOpenDetail, type ChatSummary, type Level, type LevelInfo, type ProviderView,
} from "../../util/aiApi";
import type { AiFeed } from "../../util/aiEvents";

// The session's AI tab: chats about this server, at the level set for it.
// The assistant's tools act through this session only. Every event of its
// runs also goes to the session's AI terminal. One thin bar on top; the
// chat's settings are in a drawer, so the chat has the room.

/** Whether the AI terminal opens by itself on a run's first command. */
const OPEN_TERMINAL_KEY = "submarine-ai-open-terminal";
const readOpenTerminal = () => {
  try { return localStorage.getItem(OPEN_TERMINAL_KEY) !== "0"; } catch { return true; }
};

interface Props {
  sessionId: string;
  serverUuid: string | null;
  serverName: string;
  connected: boolean;
  /** The tab is on screen. */
  active: boolean;
  // The tab's terminal side: the AI terminal's feed and how to show it, Insert
  // into the terminal, attaching its text. An FTP server's tab has no terminal
  // and gives none of them (its assistant has file tools only).
  feed?: AiFeed;
  onShowTerminal?: () => void;
  onInsert?: (code: string) => void;
  readTerminal?: (what: "selection" | "tail") => Promise<string | null>;
  /** How many calls wait for the user's answer. */
  onPending: (n: number) => void;
  onClose: () => void;
  headerActions?: ReactNode;
  /** A chat to show, asked for from outside ("Open the server" on the AI
   *  page): `id` null means the one open last. `n` changes with each ask. */
  openChat?: { id: number | null; n: number } | null;
  /** The level calls are decided at, as it changes. */
  onLevel?: (level: Level) => void;
}

export const AiPanel = ({ sessionId, serverUuid, serverName, connected, active, feed, onShowTerminal, onInsert, readTerminal, onPending, onClose, headerActions, openChat, onLevel }: Props) => {
  const [providers, setProviders] = useState<ProviderView[] | null>(null);
  const [info, setInfo] = useState<LevelInfo | null>(null);
  const [chats, setChats] = useState<ChatSummary[]>([]);
  const [chatId, setChatId] = useState<number | null>(null);
  const [picked, setPicked] = useState(false);
  const [chatMenu, setChatMenu] = useState(false);
  const [activity, setActivity] = useState(false);
  // The activity of one chat, from its row menu: null is the whole server's.
  const [activityChat, setActivityChat] = useState<{ id: number; title: string } | null>(null);
  // The providers and their keys, over the chat: the same as Settings → AI
  // assistant, without leaving the tab.
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [openTerminal, setOpenTerminal] = useState(readOpenTerminal);
  const [busy, setBusy] = useState(false);
  // The chats this tab is answering in: the one on screen, and the ones it
  // keeps going out of sight. Their panels stay, so a run goes on, its cards
  // wait where they were, and the chat is as it was when it comes back.
  const [answering, setAnswering] = useState<number[]>([]);
  const onChatBusy = useCallback((id: number, on: boolean) => {
    setAnswering((prev) => (on ? (prev.includes(id) ? prev : [...prev, id]) : prev.filter((x) => x !== id)));
  }, []);
  const [error, setError] = useState<string | null>(null);
  // What the store has to say (set aside, nearly full). It is told once, to
  // this tab or the AI page, whichever asks first.
  const [notice, setNotice] = useState<string | null>(null);
  // The calls waiting for the user, by chat: the tab's badge counts them all,
  // and a chat answering out of sight says how many of them are its.
  const pending = useRef(new Map<number, Set<string>>());
  const [waiting, setWaiting] = useState<Record<number, number>>({});
  // The chats whose run has opened the AI terminal already.
  const opened = useRef(new Set<number>());
  const menuRef = useRef<HTMLDivElement>(null);
  const level = info?.level ?? null;

  const refreshChats = useCallback(async () => {
    if (!serverUuid) return;
    try { setChats(await ai.chats({ kind: "server", server_uuid: serverUuid }, "")); } catch { /* shown on use */ }
  }, [serverUuid]);

  const refreshLevel = useCallback(async () => {
    if (!serverUuid) return;
    try { setInfo(await ai.levelInfo(serverUuid, sessionId)); } catch { setInfo({ level: "ask", saved: "ask", posix: null, name: null }); }
  }, [serverUuid, sessionId]);

  const readNotice = useCallback(() => {
    ai.notice().then((n) => n && setNotice(n)).catch(() => {});
  }, []);

  const readProviders = useCallback(() => {
    ai.providers().then(setProviders).catch((e) => setError(errText(e)));
  }, []);

  // Providers can change in Settings while the tab is away: read them again
  // each time it comes back.
  useEffect(() => {
    if (!active) return;
    readProviders();
    void refreshLevel();
    void refreshChats();
    readNotice();
  }, [active, readProviders, refreshLevel, refreshChats, readNotice]);

  // A disconnect ends Full access in the backend: the tab shows it.
  useEffect(() => { void refreshLevel(); }, [connected, refreshLevel]);

  // A level changed elsewhere (the server card, the AI page): follow it.
  useEffect(() => {
    const onChange = (e: Event) => {
      if ((e as CustomEvent<AiLevelDetail>).detail?.serverUuid === serverUuid) void refreshLevel();
    };
    window.addEventListener(AI_LEVEL_EVENT, onChange);
    return () => window.removeEventListener(AI_LEVEL_EVENT, onChange);
  }, [serverUuid, refreshLevel]);

  useEffect(() => { if (level) onLevel?.(level); }, [level, onLevel]);

  // The chat open last for this server. A chat asked for meanwhile wins: the
  // answer that comes after it is dropped.
  useEffect(() => {
    if (!serverUuid || picked) return;
    let gone = false;
    ai.lastChat(serverUuid)
      .then((id) => { if (!gone) { setChatId(id); setPicked(true); } })
      .catch(() => { if (!gone) setPicked(true); });
    return () => { gone = true; };
  }, [serverUuid, picked]);

  // A chat asked for from outside. A chat answering meanwhile keeps running:
  // it goes on in the background.
  useEffect(() => {
    if (!openChat) return;
    setActivity(false);
    if (openChat.id != null) {
      setChatId(openChat.id);
      setPicked(true);
    } else {
      setPicked(false);
    }
    void refreshChats();
    // Only a new ask counts.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [openChat?.n]);

  useEffect(() => { feed?.setChat(chatId); }, [feed, chatId]);

  // The chat list closes on a click elsewhere, and on Escape.
  useEffect(() => {
    if (!chatMenu) return;
    const onDown = (e: MouseEvent) => { if (!menuRef.current?.contains(e.target as Node)) setChatMenu(false); };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") setChatMenu(false); };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => { window.removeEventListener("mousedown", onDown); window.removeEventListener("keydown", onKey); };
  }, [chatMenu]);

  const newChat = async () => {
    if (!serverUuid) return;
    setChatMenu(false);
    setBusy(true);
    setError(null);
    try {
      const c = await ai.createChat(null, null, { serverUuid, sessionId });
      setChatId(c.id);
      void refreshChats();
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  const showAllChats = () => {
    setChatMenu(false);
    window.dispatchEvent(new CustomEvent<AiOpenDetail>(AI_OPEN_EVENT, { detail: chatId != null ? { chatId } : {} }));
  };

  // The open chat, for the handlers that are made once and live as long as
  // the tab: a run goes on while another chat is on screen.
  const shownRef = useRef(chatId);
  shownRef.current = chatId;

  // A run's events, for the chat they belong to. `routed`: a chat with
  // several servers sent them to each server's terminal itself.
  const runEvent = useCallback((id: number, e: AiEvent, routed: boolean) => {
    if (!routed) feed?.emit(e, id);
    const p = pending.current;
    const calls = p.get(id) ?? new Set<string>();
    if (!p.has(id)) p.set(id, calls);
    if (e.type === "run_started") { calls.clear(); opened.current.delete(id); }
    // An approval and a question both wait for the user.
    if (e.type === "tool_call" && e.needs !== "none") calls.add(e.call_id);
    if (e.type === "tool_running" || e.type === "tool_result") calls.delete(e.call_id);
    // A run's saves may have left a notice (the store nearly full).
    if (e.type === "run_finished") { p.delete(id); readNotice(); void refreshChats(); }
    let total = 0;
    const counts: Record<number, number> = {};
    p.forEach((set, chat) => { total += set.size; if (set.size) counts[chat] = set.size; });
    setWaiting((prev) => {
      const same = Object.keys(counts).length === Object.keys(prev).length && Object.entries(counts).every(([k, n]) => prev[Number(k)] === n);
      return same ? prev : counts;
    });
    onPending(total);
    // The terminal opens on the first command of the chat on screen, so the
    // user sees it run. It follows that chat, so a run out of sight doesn't
    // open it: it would show another chat.
    if (e.type === "tool_call" && e.tool === "run_command" && id === shownRef.current && !opened.current.has(id) && onShowTerminal && readOpenTerminal()) {
      opened.current.add(id);
      onShowTerminal();
    }
  }, [feed, onPending, onShowTerminal, readNotice, refreshChats]);

  const attach = readTerminal ? { selection: () => readTerminal("selection"), tail: () => readTerminal("tail") } : undefined;
  const current = chats.find((c) => c.id === chatId);
  // The open chat answering in another view: the list is read again until
  // that run ends, so the banner goes and the chat shows the answer.
  const runningElsewhere = !answering.includes(chatId ?? -1) && current?.state === "running";
  // The chats answering out of sight, and what they wait for.
  const away = answering.filter((id) => id !== chatId);
  const awayWaiting = away.reduce((n, id) => n + (waiting[id] ?? 0), 0);
  useEffect(() => {
    if (!active || (!runningElsewhere && away.length === 0)) return;
    const t = window.setInterval(() => void refreshChats(), 3000);
    return () => window.clearInterval(t);
  }, [active, runningElsewhere, away.length, refreshChats]);
  // The name as it is now (the tab keeps the one it opened with), for the
  // level picker's questions and the Full access banner.
  const currentName = info?.name || serverName;
  // The level picker turns on Full access through this session, when it is up.
  const liveSession = connected ? sessionId : null;

  // A chat's row menu: rename, copy, continue, folder, activity, stop and
  // delete, the same as on the AI page. The tab works through its own
  // session, so that is the one a copy of a chat starts with.
  const sessions = useMemo(() => (serverUuid && liveSession ? { [serverUuid]: liveSession } : {}), [serverUuid, liveSession]);
  const { actions, busy: working, flash } = useChatActions({
    chats,
    sessions,
    open: setChatId,
    reload: () => void refreshChats(),
    onError: setError,
  });
  const rowMenu = useChatMenu({
    ...actions,
    activity: (c) => { setActivityChat({ id: c.id, title: c.title }); setActivity(true); },
  });

  // The chat picker: the open chat's title, opening this server's chats.
  const picker = (
    <div ref={menuRef} className="relative flex-1 min-w-0 flex items-center gap-1.5">
      <Sparkles size={14} className="hidden sm:block text-primary shrink-0 ml-1" />
      <button
        type="button"
        aria-expanded={chatMenu}
        title="This server's chats"
        onClick={() => setChatMenu((m) => !m)}
        className="h-10 sm:h-8 min-w-0 flex-1 px-2 rounded-lg hover:bg-white/5 text-[13px] font-semibold text-zinc-100 flex items-center gap-1.5"
      >
        <span className="truncate" dir="auto">{current?.title ?? (chatId ? "Chat" : "AI assistant")}</span>
        <ChevronDown size={13} className="shrink-0 text-zinc-500" />
      </button>
      {chatMenu && (
        <div className="absolute left-0 top-10 z-40 w-[min(22rem,90vw)] max-h-96 overflow-y-auto rounded-xl border border-white/10 bg-shade-16161a shadow-2xl p-1 text-[12px]">
          <button type="button" disabled={!connected || busy || !providers?.length} onClick={() => void newChat()} className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-primary flex items-center gap-2 disabled:opacity-40">
            <Plus size={12} /> New chat
          </button>
          {chats.length === 0 && <div className="px-3 py-2 text-zinc-500">No chats about {serverName} yet.</div>}
          {chats.map((c) => (
            <button key={c.id} type="button" onClick={() => { setChatId(c.id); setChatMenu(false); }}
              {...rowMenu.onRow(c, c.state === "running" || answering.includes(c.id))}
              className={`w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 ${c.id === chatId ? "text-primary" : "text-zinc-200"}`}>
              <div className="flex items-center gap-1.5">
                {(c.state === "running" || answering.includes(c.id)) && <Loader2 size={11} className="animate-spin text-primary shrink-0" />}
                {!!waiting[c.id] && <span className="shrink-0 text-[10px] text-amber-300">waits for you</span>}
                <div className="truncate" dir="auto">{c.title}</div>
              </div>
              <div className="text-[10.5px] text-zinc-500 truncate">
                {c.multi && c.servers.length > 1 && <span dir="auto">With {c.servers.map((x) => x.label).join(", ")} · </span>}
                {c.provider_name ?? "No provider"} · {c.model}
              </div>
            </button>
          ))}
          <div className="mt-1 pt-1 border-t border-white/5">
            <button type="button" onClick={() => { setChatMenu(false); setActivityChat(null); setActivity(true); }} className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-300 flex items-center gap-2">
              <History size={12} /> Activity on {serverName}
            </button>
            <button type="button" onClick={showAllChats} className="w-full text-left px-3 py-3 sm:py-2 rounded-lg hover:bg-white/5 text-zinc-300 flex items-center gap-2">
              <LayoutList size={12} /> All chats
            </button>
          </div>
        </div>
      )}
    </div>
  );

  // The end of the bar: the level, the AI terminal, full size, close.
  const barEnd = (
    <>
      {serverUuid && (
        <LevelPicker variant="chip" serverUuid={serverUuid} serverName={currentName} sessionId={liveSession} info={info} onChanged={setInfo} />
      )}
      {onShowTerminal && (
        <button type="button" onClick={onShowTerminal} aria-label="Show in a terminal" title="Show the assistant's commands in a terminal" className={`${barIcon} max-[339px]:hidden text-zinc-400 hover:text-zinc-100 hover:bg-white/5`}>
          <TerminalSquare size={15} />
        </button>
      )}
      <button type="button" onClick={() => setSettingsOpen(true)} aria-label="AI settings" title="AI providers and keys" className={`${barIcon} text-zinc-400 hover:text-zinc-100 hover:bg-white/5`}>
        <Settings size={15} />
      </button>
      {headerActions}
      <button type="button" onClick={onClose} aria-label="Close" className={`${barIcon} text-zinc-500 hover:text-white hover:bg-white/5`}>
        <X size={15} />
      </button>
    </>
  );

  // What the chat's settings add in the tab: the level, with what each one
  // means, the activity, and the AI terminal.
  const drawerExtra = serverUuid && (
    <Section title={`What it may do on ${serverName}`}>
      <LevelPicker variant="list" serverUuid={serverUuid} serverName={currentName} sessionId={liveSession} info={info} onChanged={setInfo} />
      <div className="flex flex-wrap items-center gap-3 pt-1">
        {onShowTerminal && (
          <>
            <button type="button" onClick={onShowTerminal} className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 flex items-center gap-1.5">
              <TerminalSquare size={13} /> Show in a terminal
            </button>
            <Toggle on={openTerminal} label="Open it for each run" onChange={(v) => {
              setOpenTerminal(v);
              try { localStorage.setItem(OPEN_TERMINAL_KEY, v ? "1" : "0"); } catch { /* not kept */ }
            }} />
          </>
        )}
        <button type="button" onClick={() => { setActivityChat(null); setActivity(true); }} className="h-10 sm:h-8 px-3 rounded-lg text-[11.5px] border border-white/10 text-zinc-300 hover:bg-white/5 flex items-center gap-1.5">
          <History size={13} /> Activity and always-run commands
        </button>
      </div>
    </Section>
  );

  // Shown in every state of the tab: it is told only once.
  const noticeBox = notice && (
    <div className="shrink-0 mx-3 mt-2 text-[11.5px] text-amber-300 bg-amber-500/10 border border-amber-500/20 rounded-lg px-3 py-2">{notice}</div>
  );

  // A chat still answering while another one is on screen. It keeps running;
  // this says so, and opens it, so an answer or a call waiting for you is
  // never lost behind a switch.
  const awayNote = away.length > 0 && (
    <div className="shrink-0 px-3 py-1.5 text-[11px] border-b border-white/5 flex items-center gap-2 bg-white/[0.02]">
      <Loader2 size={11} className="animate-spin text-primary shrink-0" />
      <span className="flex-1 min-w-0 truncate text-zinc-400" dir="auto">
        {away.length === 1
          ? `${chats.find((c) => c.id === away[0])?.title ?? "Another chat"} is still answering.`
          : `${away.length} other chats are still answering.`}
        {awayWaiting > 0 && <span className="text-amber-300"> {awayWaiting === 1 ? "One thing waits for you there." : `${awayWaiting} things wait for you there.`}</span>}
      </span>
      {away.length === 1 && (
        <button type="button" onClick={() => setChatId(away[0])} className="shrink-0 h-7 px-2 rounded-lg border border-white/10 text-[11px] text-zinc-300 hover:bg-white/5">Open it</button>
      )}
    </div>
  );

  // A row menu's action under way, and what it did: a copy and a summary take
  // a moment, and a folder picked in the system's dialog shows nowhere else.
  const workNote = (working || flash) && (
    <div className="shrink-0 mx-3 mt-2 text-[11.5px] text-zinc-300 bg-white/[0.03] border border-white/10 rounded-lg px-3 py-2 flex items-start gap-2">
      {working && <Loader2 size={11} className="animate-spin text-primary shrink-0 mt-0.5" />}
      <span className="flex-1 min-w-0 break-words" dir="auto">{working ?? flash}</span>
    </div>
  );

  const banner = (
    <>
      {awayNote}
      {workNote}
      {serverUuid && info?.level === "full" && (
        <FullAccessBanner serverName={currentName} serverUuid={serverUuid} sessionId={sessionId} info={info} onChanged={setInfo} />
      )}
      {level === "suggest" && <div className="shrink-0 px-3 py-1 text-[11px] text-zinc-500 border-b border-white/5">Suggest only: the assistant can't reach {serverName}; it writes commands for you.</div>}
      {!connected && <div className="shrink-0 px-3 py-1 text-[11px] text-amber-300/80 border-b border-white/5">Not connected: the assistant can answer, but can't act on {serverName} until the session is back.</div>}
      {noticeBox}
      {error && <div className="shrink-0 mx-3 mt-2 text-[12px] text-rose-300 bg-rose-500/10 border border-rose-500/20 rounded-lg px-3 py-2" dir="auto">{error}</div>}
    </>
  );

  // The bar on its own, for the states without a chat.
  const bar = (
    <div className="h-11 px-1 sm:px-2 flex items-center gap-1 sm:gap-1.5 border-b border-white/5 bg-white/[0.02] shrink-0">
      {picker}
      {barEnd}
    </div>
  );

  const activityView = activity && serverUuid && (
    <div data-ai-overlay="" className="absolute inset-0 z-30 flex flex-col bg-shade-121214">
      <ActivityView
        serverUuid={serverUuid}
        serverName={serverName}
        sessionId={liveSession}
        chat={activityChat}
        onShowAll={() => setActivityChat(null)}
        onOpenChat={(id) => { setChatId(id); setActivity(false); }}
        onClose={() => setActivity(false)}
      />
    </div>
  );

  const settingsView = settingsOpen && (
    <div data-ai-overlay="" data-ai-settings="" className="absolute inset-0 z-30 flex flex-col bg-shade-121214">
      <div className="h-11 px-2 sm:px-3 flex items-center gap-2 border-b border-white/5 bg-white/[0.02] shrink-0">
        <Settings size={14} className="text-zinc-400 shrink-0" />
        <div className="flex-1 min-w-0 truncate text-[12px] font-semibold text-zinc-400">AI assistant settings</div>
        <button type="button" onClick={() => setSettingsOpen(false)} aria-label="Close AI settings" className={`${barIcon} text-zinc-500 hover:text-white hover:bg-white/5`}>
          <X size={15} />
        </button>
      </div>
      <div className="flex-1 overflow-y-auto custom-scrollbar p-3 sm:p-4">
        <AiSettings embedded onChanged={setProviders} />
      </div>
    </div>
  );

  // The chat on screen, and every chat still answering: each keeps its panel,
  // in one list, by chat, so a switch moves none of them. The chat that comes
  // back is as it was left: its answer as it came in, its cards where they
  // were. Out of sight a panel is hidden, and takes no focus and no key.
  const shownChat = serverUuid && providers?.length && picked ? chatId : null;
  const mounted = shownChat == null ? answering : [shownChat, ...answering.filter((id) => id !== shownChat)];
  const panels = mounted.map((id) => {
    const shown = id === shownChat;
    return (
      <div key={id} className={shown ? "flex-1 flex flex-col min-h-0" : "hidden"} inert={shown ? undefined : ""}>
        <ChatPanel
          chatId={id}
          providers={providers ?? []}
          onChanged={() => void refreshChats()}
          onDeleted={() => { if (shown) setChatId(null); onChatBusy(id, false); void refreshChats(); }}
          onInsert={onInsert}
          sessionId={liveSession}
          tabServer={serverUuid}
          level={level}
          onRunEvent={(e, routed) => runEvent(id, e, routed)}
          attach={attach}
          titleSlot={shown ? picker : undefined}
          barEnd={shown ? barEnd : undefined}
          drawerExtra={shown ? drawerExtra : undefined}
          banner={shown ? banner : undefined}
          onContinued={(next) => { if (shown) setChatId(next); void refreshChats(); }}
          onProviders={readProviders}
          onOpenSettings={() => setSettingsOpen(true)}
          onBusy={(on) => onChatBusy(id, on)}
          elsewhere={!answering.includes(id) && chats.find((c) => c.id === id)?.state === "running"}
        />
      </div>
    );
  });

  let body: ReactNode;
  if (!serverUuid) {
    body = (
      <>
        {bar}
        {noticeBox}
        <div className="p-6 text-center text-[12.5px] text-zinc-400">Save this server to use the assistant here. A quick connection has nothing to keep its chats and level with.</div>
      </>
    );
  } else if (providers && providers.length === 0) {
    // The first provider is added right here; the tab goes on to its chats
    // as soon as it is saved.
    body = (
      <>
        {bar}
        {noticeBox}
        <div data-ai-setup="" className="flex-1 overflow-y-auto custom-scrollbar p-3 sm:p-4 space-y-3">
          <div className="text-[12.5px] text-zinc-300">Pick what answers, to use the assistant on {serverName}.</div>
          <AiSettings embedded onChanged={setProviders} />
        </div>
      </>
    );
  } else if (providers === null || !picked) {
    body = (
      <>
        {bar}
        {noticeBox}
        <div className="flex-1 flex items-center justify-center text-zinc-500"><Loader2 size={16} className="animate-spin" /></div>
      </>
    );
  } else if (chatId == null) {
    body = (
      <>
        {bar}
        {banner}
        <div className="flex-1 flex flex-col items-center justify-center gap-3 p-6 text-center">
          <div className="text-[12.5px] text-zinc-400 max-w-sm">Ask the assistant about {serverName}. It works over this session, within the level set for it.</div>
          <button type="button" disabled={!connected || busy} onClick={() => void newChat()} className="h-10 sm:h-9 px-4 rounded-lg text-[12px] font-semibold border border-primary/40 text-primary hover:bg-primary/10 flex items-center gap-1.5 disabled:opacity-40">
            {busy ? <Loader2 size={12} className="animate-spin" /> : <Plus size={12} />} New chat
          </button>
        </div>
      </>
    );
  } else {
    // The chat's own panel, below, brings the bar and the notes with it.
    body = null;
  }

  return (
    <div className="relative flex-1 flex flex-col min-h-0">
      {/* Behind the activity view nothing takes the focus or a key. */}
      <div className="flex-1 flex flex-col min-h-0" inert={activity || settingsOpen ? "" : undefined}>
        {body}
        {panels}
      </div>
      {activityView}
      {settingsView}
      {rowMenu.node}
    </div>
  );
};

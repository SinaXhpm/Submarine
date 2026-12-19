// The AI tab's run events, shared with the session's AI terminal. The tab
// feeds every event of its runs in; the terminal reads them live, and when it
// opens mid-run it first gets what the current run has said so far.

import type { AiEvent } from "./aiApi";

/** Sent on `window` when a session's view should show its AI tab. */
export const AI_FOCUS_EVENT = "submarine-ai-focus";

// Requests for a session whose view isn't there yet: it takes its own when it
// mounts, if that is soon. By session id: the chat to open (null for the one
// open last), and when it was asked.
const focusWaiting = new Map<string, { chatId: number | null; at: number }>();
const FOCUS_WAIT_MS = 60_000;

/** Asks a session's view to show its AI tab, on `chatId` when given. */
export function requestAiFocus(sessionId: string, chatId: number | null) {
  focusWaiting.set(sessionId, { chatId, at: Date.now() });
  window.dispatchEvent(new CustomEvent(AI_FOCUS_EVENT, { detail: { sessionId } }));
}

/** The request waiting for this session, which it clears: `undefined` when there is none. */
export function takeAiFocus(sessionId: string): number | null | undefined {
  const req = focusWaiting.get(sessionId);
  if (!req) return undefined;
  focusWaiting.delete(sessionId);
  return Date.now() - req.at < FOCUS_WAIT_MS ? req.chatId : undefined;
}

/** Drops every request: the profile is closing, and ids mean other things in the next. */
export function clearAiFocus() {
  focusWaiting.clear();
}

// Each session's feed, so a run of that server's chat started on the AI page
// shows in the session's AI terminal too.
const feeds = new Map<string, AiFeed>();

/** Makes a session's feed known; the function it returns takes it back. */
export function registerFeed(sessionId: string, feed: AiFeed): () => void {
  feeds.set(sessionId, feed);
  return () => {
    if (feeds.get(sessionId) === feed) feeds.delete(sessionId);
  };
}

export const feedOf = (sessionId: string): AiFeed | undefined => feeds.get(sessionId);

/** Forgets every session's feed: the profile is closing, and the next one's
 *  sessions have the same ids. */
export function clearFeeds() {
  feeds.clear();
}

export interface AiFeed {
  /** `from`: the chat the event belongs to, when it isn't the one shown —
   *  a chat answering in the background keeps its own events, and the
   *  terminal gets them when that chat comes back. */
  emit: (e: AiEvent, from?: number | null) => void;
  subscribe: (fn: (e: AiEvent) => void) => () => void;
  /** The shown chat's current run, as far as it has come (empty between runs). */
  current: () => AiEvent[];
  /** The chat whose runs this is, for the terminal's replay of earlier ones. */
  chatId: () => number | null;
  setChat: (id: number | null) => void;
  /** Called when the chat changes: the terminal starts over. */
  onChat: (fn: (id: number | null) => void) => () => void;
  /** The session's server (its uuid): in a chat with several, the terminal
   *  shows only this server's commands. */
  server: () => string | null;
}

/** How many events of one run are kept for a terminal that opens late. */
const KEEP = 20000;

export const createFeed = (server: string | null = null): AiFeed => {
  const subs = new Set<(e: AiEvent) => void>();
  const chatSubs = new Set<(id: number | null) => void>();
  // Each chat's current run, as far as it has come: the one on screen, and
  // the ones answering in the background. A run's own are dropped when it
  // ends, so only what is still going is held.
  const runs = new Map<number, AiEvent[]>();
  let chat: number | null = null;
  return {
    emit: (e, from) => {
      const id = from ?? chat;
      if (id != null) {
        if (e.type === "run_started") runs.delete(id);
        const run = runs.get(id) ?? [];
        if (!runs.has(id)) runs.set(id, run);
        if (run.length < KEEP) run.push(e);
      }
      if (id === chat) subs.forEach((f) => f(e));
      if (e.type === "run_finished" && id != null) runs.delete(id);
    },
    subscribe: (fn) => {
      subs.add(fn);
      return () => { subs.delete(fn); };
    },
    current: () => (chat != null ? runs.get(chat) ?? [] : []),
    chatId: () => chat,
    setChat: (id) => {
      if (id === chat) return;
      chat = id;
      chatSubs.forEach((f) => f(id));
    },
    onChat: (fn) => {
      chatSubs.add(fn);
      return () => { chatSubs.delete(fn); };
    },
    server: () => server,
  };
};

// The saved servers the assistant can work on (SSH and FTP) and each one's
// tab, for chats with several servers: DesktopApp keeps the list, a chat
// reads it. A store of its own, not props: the AI tab of every session would
// render again on each status change otherwise.

import { useSyncExternalStore } from "react";

export type AiServerState = "connected" | "connecting" | "waiting" | "closed";

export interface AiServer {
  uuid: string;
  name: string;
  /** user@host, to tell servers with the same name apart in the picker. */
  detail: string;
  /** An FTP server: files only. */
  ftp: boolean;
  /** Its tab: connected, connecting, waiting on the user (a login prompt), or none. */
  state: AiServerState;
  /** Its session while it is connected: the assistant acts through it. */
  sessionId: string | null;
}

let list: AiServer[] = [];
// Whether a window keeps the list at all: a tab moved into a window of its
// own (util/detach) doesn't, and there a server not in it isn't "gone".
let known = false;
const subs = new Set<() => void>();

export function setAiServers(next: AiServer[]) {
  if (known && same(list, next)) return;
  list = next;
  known = true;
  subs.forEach((f) => f());
}

const same = (a: AiServer[], b: AiServer[]) =>
  a.length === b.length && a.every((x, i) => {
    const y = b[i];
    return x.uuid === y.uuid && x.name === y.name && x.detail === y.detail && x.ftp === y.ftp && x.state === y.state && x.sessionId === y.sessionId;
  });

const subscribe = (f: () => void) => {
  subs.add(f);
  return () => { subs.delete(f); };
};

/** Every server the assistant can work on, kept up to date. */
export const useAiServers = (): AiServer[] => useSyncExternalStore(subscribe, () => list);

/** This window keeps the list (the main window does). */
export const useAiServersKnown = (): boolean => useSyncExternalStore(subscribe, () => known);

/** The connected session of each server in `servers`, by uuid. */
export const sessionsOf = (servers: AiServer[], uuids: string[]): Record<string, string> => {
  const out: Record<string, string> = {};
  for (const u of uuids) {
    const s = servers.find((x) => x.uuid === u);
    if (s?.sessionId) out[u] = s.sessionId;
  }
  return out;
};

/** Sent on `window` to open a saved server's tab: `show` brings it to the
 *  front, otherwise it connects behind the view that asked. */
export const AI_CONNECT_EVENT = "submarine-ai-connect";
export type AiConnectDetail = { serverUuid: string; show: boolean };

export const connectServer = (serverUuid: string, show = false) =>
  window.dispatchEvent(new CustomEvent<AiConnectDetail>(AI_CONNECT_EVENT, { detail: { serverUuid, show } }));

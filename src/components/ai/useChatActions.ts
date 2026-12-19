import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useConfirm, useTextPrompt } from "../../ui/confirm";
import { ai, duplicateChat, errText, type ChatSummary } from "../../util/aiApi";
import type { ChatMenuActions, MenuChat } from "./ChatMenu";

// What a chat's row menu does, for both chat lists: the AI page and a
// session's AI tab. The list says how a chat opens and how it is read again;
// the questions, the copies and the errors are the same in both.

export interface ChatActionsOpts {
  /** The chats the list holds: a chat's servers, for the delete question and
   *  for the sessions a copy starts with. */
  chats: ChatSummary[];
  /** The connected session of each server, by uuid. */
  sessions: Record<string, string>;
  /** Opens a chat in this list's view: a copy, and the chat a continue made. */
  open: (chatId: number) => void;
  /** Reads the list again after a change. */
  reload: () => void;
  /** Where an error shows (null clears it). */
  onError: (text: string | null) => void;
}

/** How long a line like "Copied as …" stays. */
const FLASH_MS = 6000;

/**
 * The actions of a chat's row menu, with what to say while one is under way
 * (`busy`) and after it (`flash`). The list renders both in its own style.
 */
export const useChatActions = (opts: ChatActionsOpts) => {
  const confirm = useConfirm();
  const prompt = useTextPrompt();
  // The newest list and handlers: an action is called long after its render.
  const o = useRef(opts);
  o.current = opts;
  const [busy, setBusy] = useState<string | null>(null);
  const [flash, setFlash] = useState<string | null>(null);
  const timer = useRef(0);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const say = (text: string) => {
    setFlash(text);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setFlash(null), FLASH_MS);
  };

  /** The chat as the list has it. */
  const summary = (chat: MenuChat) => o.current.chats.find((c) => c.id === chat.id);
  /** The connected session of each of these servers, the closed ones left out. */
  const live = (uuids: string[]) => {
    const out: Record<string, string> = {};
    for (const u of uuids) {
      const s = o.current.sessions[u];
      if (s) out[u] = s;
    }
    return out;
  };
  /** The open session of a chat about one server, for a new chat from it. */
  const ownSession = (c: ChatSummary | undefined) => (c && !c.multi && c.server_uuid ? o.current.sessions[c.server_uuid] ?? null : null);

  const rename = async (chat: MenuChat) => {
    const name = await prompt({ title: "Rename chat", initialValue: chat.title, okLabel: "Rename" });
    if (name == null) return;
    try {
      await ai.renameChat(chat.id, name);
      o.current.reload();
    } catch (e) {
      o.current.onError(errText(e));
    }
  };

  const remove = async (chat: MenuChat) => {
    const c = summary(chat);
    const hadServers = !!c?.server_uuid || !!c?.servers?.length;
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
    const clear = hadServers && (await confirm({
      title: "Clear its activity too?",
      message: "The activity log keeps the commands this chat ran and the earlier content of files it changed, for up to 90 days. Clear them now? Then its changes can't be undone.",
      okLabel: "Clear them",
      cancelLabel: "Keep them",
      destructive: true,
      safeDefault: true,
    }));
    // The deletion's event closes the chat in every view showing it.
    try {
      await ai.deleteChat(chat.id, clear);
      o.current.reload();
    } catch (e) {
      o.current.onError(errText(e));
    }
  };

  /** A copy of the chat, with none of its messages, open right away. */
  const duplicate = async (chat: MenuChat) => {
    o.current.onError(null);
    setBusy(`Copying ${chat.title}…`);
    try {
      const copy = await duplicateChat(chat.id, o.current.sessions);
      o.current.open(copy.id);
      o.current.reload();
      say(`Copied as ${copy.title}: the same servers, folder and settings, no messages.`);
    } catch (e) {
      o.current.onError(errText(e));
    } finally {
      setBusy(null);
    }
  };

  /** "Continue in a new chat" from the row: the backend writes a summary of
   *  the chat, and the new chat opens with it in its message box. */
  const continueNew = async (chat: MenuChat) => {
    const c = summary(chat);
    o.current.onError(null);
    setBusy(`Writing a summary of ${chat.title}…`);
    try {
      const r = await ai.continueChat(chat.id, ownSession(c), c?.multi ? live((c.servers ?? []).map((s) => s.uuid)) : null);
      o.current.open(r.chat.id);
      o.current.reload();
    } catch (e) {
      // Stop ends the summary: that is an answer, not an error.
      if (!String(e).includes("STOPPED")) o.current.onError(errText(e));
    } finally {
      setBusy(null);
    }
  };

  /** Gives the chat a folder on this computer to work in, from the system's
   *  folder picker. The first folder adds the workspace tools to the chat. */
  const workspace = async (chat: MenuChat) => {
    o.current.onError(null);
    try {
      const folder = await invoke<string | null>("pick_local_directory");
      if (!folder) return;
      await ai.setChatWorkspace(chat.id, folder);
      o.current.reload();
      say(`${chat.title} works in ${folder}. Its options have the folder too, to change or remove.`);
    } catch (e) {
      o.current.onError(errText(e));
    }
  };

  const actions: ChatMenuActions = {
    rename: (c) => void rename(c),
    stop: (c) => void ai.stopChat(c.id).catch((e) => o.current.onError(errText(e))),
    remove: (c) => void remove(c),
    duplicate: (c) => void duplicate(c),
    continueNew: (c) => void continueNew(c),
    workspace: (c) => void workspace(c),
  };

  return { actions, busy, flash };
};

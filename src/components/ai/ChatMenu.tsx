import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Copy, FolderOpen, History, MessageSquarePlus, Pencil, Square, Trash2 } from "lucide-react";
import { IS_IOS, IS_MOBILE } from "../../util/platform";

// The menu of a chat in a chat list: right-click on a desktop, a long press
// on a touch screen. Both lists (the AI page and a session's AI tab) use it,
// so a chat is renamed, copied, stopped and deleted the same way in both.
// What each item does is in useChatActions.ts; a list gives only the ones
// that suit it (the AI tab shows the activity of its own server, say).

/** As much of a chat as the menu needs. */
export interface MenuChat {
  id: number;
  title: string;
  /** How many turns the chat holds: one with none has nothing to continue. */
  turns?: number;
}

interface Open {
  chat: MenuChat;
  /** This chat is answering: Stop answering shows, and what a run blocks doesn't. */
  running: boolean;
  x: number;
  y: number;
  /** How tall the menu is, to keep it inside the window. */
  height: number;
  /** The row the menu belongs to: focus goes back to it on Escape. */
  from: HTMLElement;
}

/** How wide the menu is, and how tall one item is (`h-10 sm:h-8`), with the
 *  padding around the list. */
const WIDTH = 208;
const PAD = 8;
const rowHeight = () => (window.innerWidth < 640 ? 40 : 32);

export interface ChatMenuActions {
  rename: (chat: MenuChat) => void;
  stop: (chat: MenuChat) => void;
  remove: (chat: MenuChat) => void;
  /** A copy of the chat: the same servers, folder and settings, no messages. */
  duplicate?: (chat: MenuChat) => void;
  /** "Continue in a new chat": a summary of this one starts a new chat. */
  continueNew?: (chat: MenuChat) => void;
  /** Picks the folder on this computer the chat may use (desktop only). */
  workspace?: (chat: MenuChat) => void;
  /** Shows what the assistant did in this chat. */
  activity?: (chat: MenuChat) => void;
}

interface Item {
  Icon: typeof Pencil;
  label: string;
  run: (chat: MenuChat) => void;
  red?: boolean;
}

/**
 * Gives a chat list its row menu. `onRow` goes on each row (its right-click
 * and, on iOS, its long press, where no right-click reaches the page), and
 * `node` is rendered once, anywhere in the list.
 */
export const useChatMenu = (actions: ChatMenuActions) => {
  const [menu, setMenu] = useState<Open | null>(null);
  const boxRef = useRef<HTMLDivElement | null>(null);
  // The newest actions, so a row's handlers never hold an old closure.
  const act = useRef(actions);
  act.current = actions;

  // What this chat offers now. While it answers, the two that would change
  // what the assistant has in front of it stay out: the backend refuses them.
  const itemsFor = (chat: MenuChat, running: boolean): Item[] => {
    const a = act.current;
    const list: Item[] = [{ Icon: Pencil, label: "Rename…", run: (c) => act.current.rename(c) }];
    if (a.duplicate) list.push({ Icon: Copy, label: "Duplicate", run: (c) => act.current.duplicate?.(c) });
    if (a.continueNew && !running && (chat.turns ?? 1) > 0) {
      list.push({ Icon: MessageSquarePlus, label: "Continue in a new chat", run: (c) => act.current.continueNew?.(c) });
    }
    if (a.workspace && !running && !IS_MOBILE) {
      list.push({ Icon: FolderOpen, label: "Workspace folder…", run: (c) => act.current.workspace?.(c) });
    }
    if (a.activity) list.push({ Icon: History, label: "Show activity", run: (c) => act.current.activity?.(c) });
    if (running) list.push({ Icon: Square, label: "Stop answering", run: (c) => act.current.stop(c) });
    list.push({ Icon: Trash2, label: "Delete chat", run: (c) => act.current.remove(c), red: true });
    return list;
  };

  useEffect(() => {
    if (!menu) return;
    boxRef.current?.querySelector("button")?.focus();
    const away = (e: Event) => { if (!boxRef.current?.contains(e.target as Node)) setMenu(null); };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); setMenu(null); menu.from.focus(); }
    };
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("wheel", away, true);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointerdown", away, true);
      window.removeEventListener("wheel", away, true);
      window.removeEventListener("keydown", onKey);
    };
  }, [menu]);

  const open = (from: HTMLElement, at: { x: number; y: number }, chat: MenuChat, running: boolean) => {
    const height = PAD + itemsFor(chat, running).length * rowHeight();
    setMenu({
      chat,
      running,
      from,
      height,
      x: Math.max(4, Math.min(at.x, window.innerWidth - WIDTH - 4)),
      y: Math.max(4, Math.min(at.y, window.innerHeight - height - 4)),
    });
  };

  // A long press, for iOS: everywhere else the system sends a right-click of
  // its own. A finger that moves is a scroll, not a press.
  const hold = useRef<{ x: number; y: number; fired: boolean; timer: number } | null>(null);
  const drop = () => {
    if (!hold.current || hold.current.fired) return;
    clearTimeout(hold.current.timer);
    hold.current = null;
  };
  useEffect(() => () => clearTimeout(hold.current?.timer), []);

  const onRow = (chat: MenuChat, running: boolean) => ({
    onContextMenu: (e: React.MouseEvent<HTMLElement>) => {
      e.preventDefault();
      open(e.currentTarget, { x: e.clientX, y: e.clientY }, chat, running);
    },
    onPointerDown: (e: React.PointerEvent<HTMLElement>) => {
      clearTimeout(hold.current?.timer);
      hold.current = null;
      if (!IS_IOS || e.pointerType !== "touch") return;
      const from = e.currentTarget;
      const h = { x: e.clientX, y: e.clientY, fired: false, timer: 0 };
      h.timer = window.setTimeout(() => { h.fired = true; open(from, h, chat, running); }, 500);
      hold.current = h;
    },
    onPointerMove: (e: React.PointerEvent<HTMLElement>) => {
      const h = hold.current;
      if (h && Math.hypot(e.clientX - h.x, e.clientY - h.y) > 8) drop();
    },
    onPointerUp: drop,
    onPointerCancel: drop,
    // No click (nor a tap on what the menu covers) when the finger lifts.
    onTouchEnd: (e: React.TouchEvent<HTMLElement>) => { if (hold.current?.fired) e.preventDefault(); },
  });

  const node = menu && createPortal(
    <div
      ref={boxRef}
      role="menu"
      aria-label={`Actions for ${menu.chat.title}`}
      style={{ top: menu.y, left: menu.x, width: WIDTH }}
      className="fixed z-[9998] bg-shade-0c0c0e border border-white/10 rounded-lg shadow-2xl p-1 text-[12px] text-zinc-200"
    >
      {itemsFor(menu.chat, menu.running).map(({ Icon, label, run, red }) => (
        <button
          key={label}
          type="button"
          role="menuitem"
          onClick={() => { setMenu(null); run(menu.chat); }}
          className={`w-full flex items-center gap-2 h-10 sm:h-8 px-2 rounded outline-none text-left hover:bg-white/10 focus:bg-white/10 ${red ? "text-rose-300" : ""}`}
        >
          <Icon size={13} className={`shrink-0 ${red ? "text-rose-300/80" : "text-zinc-400"}`} /> <span className="truncate">{label}</span>
        </button>
      ))}
    </div>,
    document.body,
  );

  return { onRow, node, close: () => setMenu(null) };
};

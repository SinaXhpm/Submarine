// What this device holds back until its user allows it (src-tauri/src/approvals.rs),
// as the views see it: an entry is a word or two ("run_on_connect",
// "tunnel:…", "moved:<where it went>") on a server's row (`held`).

export const isMove = (item: string) => item.startsWith("moved:");

/** What the user had in front of them, for `allow_held`: the entry alone
 *  doesn't hold the commands, or where a moved server goes now. If a sync
 *  changed one of them meanwhile, nothing is allowed (`heldChanged`). */
export function heldAsShown(server: { run_on_connect?: string | null; run_on_connect_every?: boolean; moved_to?: string | null }) {
  return {
    run_on_connect: server.run_on_connect ?? "",
    run_on_connect_every: !!server.run_on_connect_every,
    moved_to: server.moved_to ?? null,
  };
}

export const heldChanged = (error: unknown) => String(error).includes("[HELD] CHANGED");

/** The servers on the way to `server` that someone moved and this device's
 *  user hasn't allowed: itself, and the jump host it goes through. The rule is
 *  the backend's (approvals::refuse_held_move); this is who to ask about. */
export function movedOnTheWay(server: any, servers: any[]): any[] {
  const moved: any[] = [];
  const seen = new Set<number>();
  for (let s = server; s && !seen.has(s.id); s = s.jump_host_id ? servers.find((r) => r.id === s.jump_host_id) : undefined) {
    seen.add(s.id);
    if ((s.held || []).some(isMove)) moved.push(s);
  }
  return moved;
}

/** Why a shared profile doesn't sync any more: its owner took this account out
 *  of it, or there is no such share (stopped, also by the owner on another of
 *  their devices). */
export type ShareGone = "removed" | "ended";

/** Read from a sync's error, or from that of the member list. */
export function shareGoneFrom(error: unknown): ShareGone | null {
  const text = String(error);
  if (/\[CLOUD\] share_deleted|\[SHARE\] SHARE_ENDED/.test(text)) return "ended";
  if (/\[CLOUD\] forbidden|\[SHARE\] NOT_A_MEMBER/.test(text)) return "removed";
  return null;
}

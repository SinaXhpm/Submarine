// Settings → Terminal: "Close a terminal when its shell ends" (#521). Off by
// default, and kept per device: a terminal left with `exit` or Ctrl+D closes,
// and its tab with the last one. Which ends count, the backend says
// (ssh_manager::left_by_exit).

export const CLOSE_ON_EXIT_KEY = "submarine-terminal-close-on-exit";

export function readCloseOnExit(): boolean {
  try {
    return localStorage.getItem(CLOSE_ON_EXIT_KEY) === "on";
  } catch {
    return false;
  }
}

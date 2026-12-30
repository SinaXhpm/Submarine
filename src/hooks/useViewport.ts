import { useEffect, useState } from "react";
import { IS_MOBILE } from "../util/platform";

// Live viewport-width flags: isNarrow / isCompact.

const NARROW_BREAKPOINT = 640;   // sm — labels collapse to icons
const TABLE_BREAKPOINT = 768;    // md — a list's columns fit side by side
const COMPACT_BREAKPOINT = 900;  // 2-pane layouts collapse to single column
const SHORT_PAGE = 400;          // a phone's page with the keyboard up, see below

// Only the yes or no is state: dragging the window's edge re-renders a
// component (DesktopApp: the whole app) when the answer changes, not on every
// pixel.
function useNarrowerThan(limit: number): boolean {
  // SSR-safe default (Tauri webview always has window, but the guard keeps
  // hot-reload from blowing up on the initial render in some setups).
  const [narrower, setNarrower] = useState<boolean>(() =>
    typeof window !== "undefined" && window.innerWidth < limit
  );
  useEffect(() => {
    const onResize = () => setNarrower(window.innerWidth < limit);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [limit]);
  return narrower;
}

export function useIsNarrow(): boolean {
  return useNarrowerThan(NARROW_BREAKPOINT);
}

/// Too narrow for a table of the servers: its names were cut to a letter or two
/// (an iPhone Duo open and upright, a small window).
export function useIsTooNarrowForTable(): boolean {
  return useNarrowerThan(TABLE_BREAKPOINT);
}

/// "Compact" = too tight to fit terminal + tool side-by-side comfortably.
/// SessionView uses this to switch its split into a stacked single-pane
/// view with a back-chip to swap.
export function useIsCompact(): boolean {
  return useNarrowerThan(COMPACT_BREAKPOINT);
}

const NO_KEYBOARD = /^(checkbox|radio|range|color|file|button|submit|reset|image)$/;
const typing = (): boolean => {
  const el = document.activeElement;
  if (el instanceof HTMLInputElement) return !NO_KEYBOARD.test(el.type);
  return el instanceof HTMLTextAreaElement || (el instanceof HTMLElement && el.isContentEditable);
};

/// The on-screen keyboard is up on a phone and leaves the page little height.
/// A closed iPhone Duo is short: on its side the keyboard leaves 236 px, of
/// which the title row, the tabs, the key bar and the dock left the terminal
/// two lines. Always false on a desktop, where a low window has no keyboard on
/// it. By focus and height together: the height alone would hide the dock on a
/// small phone turned sideways, and the ways to tell the keyboard itself apart
/// differ between Android (the page shrinks) and iOS (only visualViewport does).
export function useTypingInShortPage(): boolean {
  const [short, setShort] = useState(false);
  useEffect(() => {
    if (!IS_MOBILE) return;
    let frame = 0;
    // In the next frame: the focus moving from one field to the next is on
    // neither for a moment.
    const look = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => setShort((window.visualViewport?.height ?? window.innerHeight) < SHORT_PAGE && typing()));
    };
    look();
    window.visualViewport?.addEventListener("resize", look);
    window.addEventListener("resize", look);
    document.addEventListener("focusin", look);
    document.addEventListener("focusout", look);
    return () => {
      cancelAnimationFrame(frame);
      window.visualViewport?.removeEventListener("resize", look);
      window.removeEventListener("resize", look);
      document.removeEventListener("focusin", look);
      document.removeEventListener("focusout", look);
    };
  }, []);
  return short;
}

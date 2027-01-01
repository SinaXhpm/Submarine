// How much of the page's height can be seen: all of it, or what an on-screen
// keyboard leaves.

const NO_KEYBOARD = /^(checkbox|radio|range|color|file|button|submit|reset|image)$/;

/// The focus is on something that brings up a phone's keyboard.
export const typing = (): boolean => {
  const el = document.activeElement;
  if (el instanceof HTMLInputElement) return !NO_KEYBOARD.test(el.type);
  return el instanceof HTMLTextAreaElement || (el instanceof HTMLElement && el.isContentEditable);
};

// The least part of the page a keyboard leaves. On a phone on its side it is
// still over a third.
const LEAST = 0.25;
// The most a keyboard has taken so far.
let keyboard = 0;

/// When an iPhone Duo is folded or unfolded with the keyboard up, iOS can tell a
/// height that is wrong, and nothing after it: 0 px unfolded (the app was gone,
/// with only the keyboard left), 144 of 345 px closed (two lines of terminal).
export const visibleHeightMissing = (): boolean => {
  const vv = window.visualViewport;
  return !!vv && vv.scale < 1.01 && vv.height < window.innerHeight * LEAST;
};

/// In px. While iOS doesn't tell a real one, the page less the tallest keyboard so
/// far: the terminal's last line may end a bit above the keyboard, but not under it.
export function visibleHeight(): number {
  const vv = window.visualViewport, page = window.innerHeight;
  if (!vv) return page;
  if (visibleHeightMissing()) return typing() ? Math.max(page - keyboard, page / 2) : page;
  // Zoomed in, less of the page is seen without a keyboard.
  if (vv.scale < 1.01) keyboard = Math.max(keyboard, page - vv.height);
  return vv.height;
}

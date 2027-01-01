// How much of the page's height can be seen: all of it, or what an on-screen
// keyboard leaves.

const NO_KEYBOARD = /^(checkbox|radio|range|color|file|button|submit|reset|image)$/;

/// The focus is on something that brings up a phone's keyboard.
export const typing = (): boolean => {
  const el = document.activeElement;
  if (el instanceof HTMLInputElement) return !NO_KEYBOARD.test(el.type);
  return el instanceof HTMLTextAreaElement || (el instanceof HTMLElement && el.isContentEditable);
};

// No keyboard leaves this little: a closed iPhone Duo on its side has 205 px.
const LEAST = 50;
// The most a keyboard has taken so far.
let keyboard = 0;

/// Unfolding an iPhone Duo with the keyboard up, iOS can say that 0 px are
/// visible, and nothing after it: the app was gone, with only the keyboard left.
export const visibleHeightMissing = (): boolean => {
  const vv = window.visualViewport;
  return !!vv && vv.height < LEAST && window.innerHeight >= LEAST;
};

/// In px. While iOS doesn't say, the page less the tallest keyboard so far: the
/// terminal's last line may end a bit above the keyboard, but not under it.
export function visibleHeight(): number {
  const vv = window.visualViewport, page = window.innerHeight;
  if (!vv) return page;
  if (visibleHeightMissing()) return typing() ? Math.max(page - keyboard, page / 2) : page;
  // Zoomed in, less of the page is seen without a keyboard.
  if (vv.scale < 1.01) keyboard = Math.max(keyboard, page - vv.height);
  return vv.height;
}

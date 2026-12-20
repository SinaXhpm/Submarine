// The later clicks of a double-click land on whatever is under the pointer by
// then, and the first click may have taken that away: the X of a form closes
// it, and the click right after presses the window's own Close button ("Close
// Submarine?") or opens the server card that stood behind the form. The same
// happens with the click that answers a dialog.
//
// Such a leftover is told apart by its own target: the thing the user clicked
// first is gone from the page, so the click after it was never aimed at what
// took its place, and it stops here, before anything sees it.
//
// What is left alone:
//  - a click with a count of its own (the user aimed again: `detail` is 1),
//  - one further than NEAR_PX from the click it follows,
//  - a double-click on something that is still there (selecting a word in the
//    terminal, the tab strip's own double-click),
//  - clicks made by a script, which have no count (the lab tests click that
//    way).
//
// The dialogs guard their own buttons the other way round (ui/confirm.tsx):
// there the dialog comes up under the pointer, here it goes away under it.

/// How far apart two clicks of one double-click may be and still count as the
/// same spot.
const NEAR_PX = 12;

/// The click a multi-click began with: what it was aimed at, and where.
type Anchor = { target: EventTarget | null; x: number; y: number };

/// The mouse events an element acts on. Pointer events are left out on
/// purpose: nothing here acts on them (they carry drags and long presses),
/// and they have no click count.
const KINDS = ["mousedown", "mouseup", "click", "dblclick", "auxclick"] as const;

/// Watches a window's clicks and drops the ones left over from a click that
/// closed something. Returns the undo.
export function installCloseShield(win: Window = window): () => void {
  let anchor: Anchor | null = null;
  const shield = (event: Event) => {
    const e = event as MouseEvent;
    if (!e.isTrusted) return;
    const near = anchor && Math.abs(e.clientX - anchor.x) <= NEAR_PX && Math.abs(e.clientY - anchor.y) <= NEAR_PX;
    if (e.detail <= 1 || !near) {
      // The first click of a multi-click, or one aimed somewhere else: this
      // is the click the ones after it are measured against.
      anchor = { target: e.target, x: e.clientX, y: e.clientY };
      return;
    }
    const gone = anchor?.target instanceof Node && !win.document.contains(anchor.target);
    if (!gone) return;
    e.stopPropagation();
    e.preventDefault();
  };
  for (const kind of KINDS) win.addEventListener(kind, shield, true);
  return () => {
    for (const kind of KINDS) win.removeEventListener(kind, shield, true);
  };
}

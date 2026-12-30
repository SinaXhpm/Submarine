import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";

/** A box under (or over) `anchor`, inside the window. Escape or a click
 *  outside closes it. */
export const Popover = ({ anchor, onClose, children, width = 288, label }: { anchor: HTMLElement; onClose: () => void; children: ReactNode; width?: number; label: string }) => {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top?: number; bottom?: number; maxHeight: number } | null>(null);
  const place = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const r = anchor.getBoundingClientRect();
    const h = el.getBoundingClientRect().height;
    const w = Math.min(width, window.innerWidth - 16);
    const left = Math.max(8, Math.min(r.left, window.innerWidth - w - 8));
    const below = window.innerHeight - r.bottom - 12;
    const above = r.top - 12;
    const down = below >= Math.min(h, 320) || below >= above;
    const maxHeight = Math.max(160, down ? below : above);
    // Over the anchor it is held by its lower edge, so it stays against the
    // anchor when what it shows gets shorter or longer.
    setPos(down
      ? { left, top: r.bottom + 4, maxHeight }
      : { left, bottom: Math.max(8, Math.min(window.innerHeight - r.top + 4, window.innerHeight - maxHeight - 8)), maxHeight });
  }, [anchor, width]);
  useLayoutEffect(place, [place, children]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Escape in a dialog the box opened (a level change asks) is the dialog's.
      if (e.key === "Escape" && !document.querySelector("[role=dialog]:not([data-ai-popover])")) { e.stopPropagation(); onClose(); anchor.focus({ preventScroll: true }); }
    };
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node;
      if (ref.current?.contains(t) || anchor.contains(t)) return;
      if (t instanceof Element && t.closest("[role=dialog]:not([data-ai-popover])")) return;
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", onDown);
    window.addEventListener("resize", place);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("resize", place);
    };
  }, [anchor, onClose, place]);
  return createPortal(
    <div
      ref={ref}
      role="dialog"
      aria-label={label}
      data-ai-overlay=""
      data-ai-popover=""
      style={pos ? { left: pos.left, top: pos.top, bottom: pos.bottom, maxHeight: pos.maxHeight, width: Math.min(width, window.innerWidth - 16) } : { left: -9999, top: -9999, width }}
      className="fixed z-[9990] overflow-y-auto rounded-xl border border-white/10 bg-shade-16161a shadow-2xl shadow-black/60 text-[12px] select-text"
    >
      {children}
    </div>,
    document.body,
  );
};

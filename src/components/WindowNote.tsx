// A short line at the top of a window that goes away by itself: why a tab
// couldn't move into a window of its own, or back (util/detach).
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

const SHOWN_MS = 5000;

/** The note to render, and the function that shows one. */
export function useWindowNote(): [ReactNode, (text: string) => void] {
  const [note, setNote] = useState<string | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const show = useCallback((text: string) => {
    setNote(text);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setNote(null), SHOWN_MS);
  }, []);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const view = note ? (
    <div role="status" className="fixed top-12 left-1/2 -translate-x-1/2 z-[90] max-w-[calc(100%-2rem)] pointer-events-none">
      <span className="block px-3 py-1.5 rounded-md text-[12px] border bg-shade-1a1215 border-rose-500/30 text-rose-200 shadow-xl">
        {note}
      </span>
    </div>
  ) : null;
  return [view, show];
}

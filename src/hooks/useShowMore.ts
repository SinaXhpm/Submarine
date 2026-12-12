import { useEffect, useRef, useState } from "react";

const scrollerOf = (el: Element): Element | null => {
  for (let up = el.parentElement; up; up = up.parentElement) {
    if (/auto|scroll/.test(getComputedStyle(up).overflowY)) return up;
  }
  return null;
};

/** A long list drawn a page at a time: how many of its `total` rows to draw now,
 *  and a ref for an empty element right after them. More are drawn when that
 *  comes near the view. `key` is what the list shows (a folder, a search): with
 *  another one it starts at the first page again. */
export function useShowMore(key: string, total: number, page = 60) {
  const [shown, setShown] = useState({ key, count: page });
  const count = shown.key === key ? shown.count : page;
  const endRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const end = endRef.current;
    if (!end || count >= total) return;
    const more = () => setShown({ key, count: count + page });
    if (typeof IntersectionObserver === "undefined") { more(); return; }
    // A new observer for each page says at once whether the end is still near.
    const near = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) more();
    }, { root: scrollerOf(end), rootMargin: "800px 0px" });
    near.observe(end);
    return () => near.disconnect();
  }, [key, count, total, page]);
  return [Math.min(count, total), endRef] as const;
}

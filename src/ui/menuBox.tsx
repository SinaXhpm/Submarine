import { useLayoutEffect, useRef, useState, type ReactNode } from "react";

// A right-click menu's box at the pointer, kept inside the window, also when
// what is in it gets longer (a row that opens).
export const MenuBox = ({ x, y, className, children }: { x: number; y: number; className: string; children: ReactNode }) => {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ left: x, top: y });
  // After each render, before it shows: any of them can change the height.
  useLayoutEffect(() => {
    const { width, height } = ref.current!.getBoundingClientRect();
    const left = Math.max(8, Math.min(x, window.innerWidth - width - 8));
    const top = Math.max(8, Math.min(y, window.innerHeight - height - 8));
    setPos((p) => (p.left === left && p.top === top ? p : { left, top }));
  });
  return (
    <div ref={ref} className={`fixed overflow-y-auto custom-scrollbar ${className}`} style={{ ...pos, maxHeight: window.innerHeight - 16 }}>
      {children}
    </div>
  );
};

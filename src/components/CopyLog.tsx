import { useEffect, useState } from "react";
import { Check, Copy, X } from "lucide-react";
import { useT } from "../i18n";
import { copyText } from "../util/clipboard";

export interface LogLine { msg: string; type: string; time?: string }

/** A connection's log as text, a line each. Some of it is the server's own
 *  words, so no control characters. */
export function logText(lines: LogLine[]): string {
  return lines.map((l) => (l.time ? `[${l.time}] ${l.msg}` : l.msg)).join("\n").replace(/[^\P{Cc}\t\n]/gu, "");
}

/** Copies the connection's log. It's wanted where the log can't be reached: a
 *  prompt covers it, or the connection came up and dropped, and its screen is
 *  gone (#27). */
export function CopyLogButton({ lines, className, wordClass = "" }: {
  lines: LogLine[];
  className: string;
  /** Hides the word where there's no room for it. */
  wordClass?: string;
}) {
  const t = useT();
  const [state, setState] = useState<"idle" | "done" | { error: string }>("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = window.setTimeout(() => setState("idle"), state === "done" ? 1500 : 5000);
    return () => window.clearTimeout(timer);
  }, [state]);
  const label = state === "idle" ? t("Copy log") : state === "done" ? t("Copied") : t("Copy failed: {error}", { error: state.error });
  return (
    <button
      type="button"
      // The cursor stays in the code field.
      onMouseDown={(e) => e.preventDefault()}
      onClick={() => void copyText(logText(lines)).then(() => setState("done"), (e) => setState({ error: String(e?.message ?? e) }))}
      title={label}
      aria-label={label}
      className={className}
    >
      {state === "idle" ? <Copy size={13} className="shrink-0" /> : state === "done" ? <Check size={13} className="shrink-0" /> : <X size={13} className="shrink-0" />}
      <span className={`truncate max-w-[16rem] ${wordClass}`}>{label}</span>
    </button>
  );
}

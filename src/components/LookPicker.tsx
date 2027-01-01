import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { useT } from "../i18n";
import { NODE_ICONS, type Glyph } from "../util/nodeIcons";
import { TAG_COLOURS, customTagColour, pickerValue } from "../util/tagColours";
import { avatarStyle } from "../util/serverLook";

// What a server or a folder looks like where it is listed: its colour (the
// swatches the server form has always had) and its glyph (util/nodeIcons).
// The fields go in a form; the popover is for the things that have no form of
// their own, the folders on the Servers page and the Library's.
//
// Both write as they are clicked, with no OK to press: the avatar beside the
// name changes at once, which is the whole answer to "what will this look
// like".

export interface Look {
  color: string | null;
  icon: string | null;
}

interface FieldProps extends Look {
  /** The glyph the thing has by itself, shown as the "Default" choice. */
  fallback: Glyph;
  onColor: (color: string | null) => void;
  onIcon: (icon: string | null) => void;
}

const CELL = "w-7 h-7 sm:w-6 sm:h-6 rounded-md flex items-center justify-center border transition-colors outline-none focus-visible:ring-2 focus-visible:ring-primary/60";

/** The colour swatches, one of them the system's colour picker for any other colour. */
export function ColourSwatches({ color, onColor }: { color: string | null; onColor: (color: string | null) => void }) {
  const t = useT();
  const custom = customTagColour(color);
  return (
    // A group of its own: the colours and the glyphs both have a "Default", so
    // a reader needs to hear which row it is in.
    <div role="group" aria-label={t("Tag colour")} className="flex items-center gap-2 flex-wrap">
      {TAG_COLOURS.map((p) => {
        const selected = (color ?? null) === p.value;
        return (
          <button
            key={p.name}
            type="button"
            title={t(p.name)}
            aria-label={t(p.name)}
            aria-pressed={selected}
            onClick={() => onColor(p.value)}
            className={`w-6 h-6 rounded-full ${p.value ? "" : "bg-zinc-500"} ring-2 ring-transparent hover:ring-white/30 transition-all ${selected ? "ring-white" : ""}`}
            style={p.value ? { background: p.value } : undefined}
          />
        );
      })}
      {/* Any other colour: the system's colour picker, as a swatch of its own
          (it shows the colour once one is chosen). */}
      <label
        title={t("Another colour…")}
        className={`relative w-6 h-6 rounded-full cursor-pointer ring-2 ring-transparent hover:ring-white/30 transition-all ${custom ? "ring-white" : ""}`}
        style={{ background: custom ?? "conic-gradient(#ef4444, #eab308, #22c55e, #06b6d4, #3b82f6, #a855f7, #ef4444)" }}
      >
        <input
          type="color"
          aria-label={t("Another colour")}
          value={pickerValue(color ?? null)}
          onChange={(e) => onColor(e.target.value)}
          className="absolute inset-0 w-full h-full opacity-0 cursor-pointer"
        />
      </label>
    </div>
  );
}

/** The glyphs to choose from, the first of them the one the thing has by itself. */
export function IconChoices({ color, icon, fallback: Fallback, onIcon }: Omit<FieldProps, "onColor">) {
  const t = useT();
  const paint = avatarStyle(color);
  return (
    <div role="group" aria-label={t("Icon")} className="grid grid-cols-8 gap-1 w-fit">
      {/* The glyph it has by itself: a server's kind of connection, a folder's
          plain folder. Chosen, it keeps following the kind. */}
      <button
        type="button"
        title={t("Default")}
        aria-label={t("Default")}
        aria-pressed={!icon}
        onClick={() => onIcon(null)}
        className={`${CELL} ${!icon ? "border-primary/60" : "border-white/10 bg-white/[0.03] text-zinc-400 hover:text-white hover:bg-white/10"}`}
        style={!icon ? paint : undefined}
      >
        <Fallback size={13} />
      </button>
      {NODE_ICONS.map(({ key, name, Icon }) => {
        const selected = icon === key;
        return (
          <button
            key={key}
            type="button"
            title={t(name)}
            aria-label={t(name)}
            aria-pressed={selected}
            onClick={() => onIcon(key)}
            className={`${CELL} ${selected ? "border-primary/60" : "border-white/10 bg-white/[0.03] text-zinc-400 hover:text-white hover:bg-white/10"}`}
            style={selected ? paint : undefined}
          >
            <Icon size={13} />
          </button>
        );
      })}
    </div>
  );
}

/** Both, with their labels, for a form (the server form's "Tag colour" row). */
export function LookFields({ color, icon, fallback, onColor, onIcon }: FieldProps) {
  const t = useT();
  return (
    <div className="space-y-3">
      <div className="space-y-1.5">
        <label className="text-[11px] font-bold text-zinc-400 ml-1">{t("Tag colour")}</label>
        <ColourSwatches color={color} onColor={onColor} />
      </div>
      <div className="space-y-1.5">
        <label className="text-[11px] font-bold text-zinc-400 ml-1">{t("Icon")}</label>
        <IconChoices color={color} icon={icon} fallback={fallback} onIcon={onIcon} />
      </div>
    </div>
  );
}

/** Both in a panel beside what they are for: `at` is where its button is. */
export function LookPopover({ name, at, color, icon, fallback, onColor, onIcon, onClose }: FieldProps & {
  /** The name of the folder or server, for the panel's own label. */
  name: string;
  at: { x: number; y: number };
  onClose: () => void;
}) {
  const t = useT();
  const panelRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    panelRef.current?.querySelector("button")?.focus();
    const away = (e: Event) => { if (!panelRef.current?.contains(e.target as Node)) onClose(); };
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); onClose(); } };
    window.addEventListener("pointerdown", away, true);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointerdown", away, true);
      window.removeEventListener("keydown", onKey);
    };
  }, [onClose]);
  return createPortal(
    <div
      ref={panelRef}
      role="dialog"
      aria-label={t("Colour and icon for {name}", { name })}
      // Kept in the window as it is now: a phone turned, or an iPhone Duo folded,
      // with the panel open has less room than when its place was picked.
      style={{
        top: Math.max(8, Math.min(at.y, window.innerHeight - 272)),
        left: Math.max(8, Math.min(at.x, window.innerWidth - 288)),
      }}
      // Wide enough for eight of each across, on a phone's bigger cells too.
      className="fixed z-[9998] w-[280px] bg-shade-0c0c0e border border-white/10 rounded-lg shadow-2xl p-3 space-y-3"
      onClick={(e) => e.stopPropagation()}
      // The panel sits on cards that open on a click; its own clicks stay in it.
      onDoubleClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.stopPropagation()}
    >
      <ColourSwatches color={color} onColor={onColor} />
      <IconChoices color={color} icon={icon} fallback={fallback} onIcon={onIcon} />
    </div>,
    document.body,
  );
}

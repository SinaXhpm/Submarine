import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Trash2, X } from "lucide-react";
import { useFocusTrap } from "../ui/confirm";
import { tk, useT } from "../i18n";
import { sentenceGap } from "../util/sentences";

// What sync would have taken away here, held until this device's user decides
// (src-tauri/src/approvals.rs, hold_deletions and hold_wipe). In a shared
// profile: one sync deleting much of it at once, or an SSH key, and what would
// have emptied a saved key or password. In any profile: what the sync server
// says without showing that a device with the profile did it. Opened from the
// notice above the server list.

export type HeldDeletion = {
  uuid: string;
  /** What is held for it: the answer is about that, and nothing newer. */
  at: string;
  entity_type: string;
  name: string;
  /** A saved key or password in it would be emptied. */
  emptied?: boolean;
  /** It would become another item: another name and another address or login. A
   *  saved key or password in it can go with that (`emptied`). */
  replaced?: boolean;
  /** What that one is called, with its address or login, as `name` then is. */
  becomes?: string | null;
  /** Nothing shows that a device with this profile did it. */
  unconfirmed?: boolean;
};

const KINDS: [string, string][] = [
  ["servers", tk("Servers")],
  ["folders", tk("Folders")],
  ["credentials", tk("Logins")],
  ["ssh_keys", tk("SSH keys")],
  ["commands", tk("Commands")],
  ["notes", tk("Notes")],
  ["scripts", tk("Scripts")],
  ["monitor_configs", tk("Monitoring settings")],
];

export function HeldDeletions({ items, onResolve, onClose }: {
  items: HeldDeletion[];
  /** The answer for `shown`: more can have come in since. */
  onResolve: (deleteThem: boolean, shown: HeldDeletion[]) => Promise<void>;
  onClose: () => void;
}) {
  const t = useT();
  const panelRef = useRef<HTMLDivElement | null>(null);
  useFocusTrap(1, panelRef);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); onClose(); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Decided: nothing left to review.
  useEffect(() => {
    if (items.length === 0) onClose();
  }, [items.length, onClose]);

  const decide = async (deleteThem: boolean, list: HeldDeletion[]) => {
    setBusy(true);
    try { await onResolve(deleteThem, list); } finally { setBusy(false); }
  };
  const groupsOf = (part: HeldDeletion[]) => [
    ...KINDS.map(([type, label]) => [label, part.filter((i) => !i.emptied && !i.replaced && i.entity_type === type)] as const),
    [tk("Saved key or password emptied"), part.filter((i) => i.emptied && !i.replaced)] as const,
    [tk("Turned into a different item"), part.filter((i) => i.replaced)] as const,
  ].filter(([, list]) => list.length > 0);
  const anyEmptied = items.some((i) => i.emptied && !i.unconfirmed);
  // What only the server says, then what people did: each with its own words
  // and its own answer. Behind thirty deletions of a co-member's, one that
  // nobody made would be out of sight, and go along with their "Delete here
  // too".
  const parts = [
    {
      list: items.filter((i) => i.unconfirmed),
      title: t("Unconfirmed changes from the sync server"),
      about: [
        t("The sync server says these were deleted, or turned into a different item, but nothing proves that a device with this profile did it. Older versions of Submarine don't send that proof, so it can be true. Do the same here only if you know that it is. If in doubt, keep the items."),
        t("Kept items come back on every device with this profile, or, if you can only view it, stay on this device."),
      ],
    },
    {
      list: items.filter((i) => !i.unconfirmed),
      title: anyEmptied ? t("Deleted or emptied by someone else") : t("Deleted by someone else"),
      about: [
        anyEmptied
          ? t("Someone you share this profile with deleted these, or emptied a saved key or password in them. They're still here as they were: do the same here, or keep them.")
          : t("Someone you share this profile with deleted these in one go. They're still here: delete them here too, or keep them."),
        t("Kept items come back for everyone, or, if you can only view this profile, stay on this device."),
      ],
    },
  ].filter((p) => p.list.length > 0);
  // One part's buttons stay in view below its list. With two, each part has
  // its own right behind its items, so that what a button decides is what was
  // just read.
  const answers = (list: HeldDeletion[]) => (
    <>
      <button
        disabled={busy}
        onClick={() => decide(false, list)}
        className="px-3 h-8 rounded text-[12px] font-semibold bg-primary/15 border border-primary/40 text-primary hover:bg-primary/25 disabled:opacity-50"
      >
        {t("Keep them")}
      </button>
      <button
        disabled={busy}
        onClick={() => decide(true, list)}
        className="px-3 h-8 rounded text-[12px] font-semibold bg-rose-500/10 border border-rose-500/40 text-rose-300 hover:bg-rose-500/20 disabled:opacity-50"
      >
        {list.every((i) => !i.emptied && !i.replaced) ? t("Delete here too") : t("Do the same here")}
      </button>
    </>
  );

  return createPortal(
    <div className="fixed inset-0 z-[9998] bg-black/60 backdrop-blur-sm flex items-center justify-center p-4" onClick={onClose}>
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby="held-deletions-title"
        onClick={(e) => e.stopPropagation()}
        className="w-full max-w-[520px] max-h-[80vh] flex flex-col bg-shade-121214 border border-white/10 rounded-xl shadow-2xl font-mono text-[12px] animate-in zoom-in-95 fade-in duration-150"
      >
        <div className="flex items-start justify-between gap-3 p-4 pb-2">
          <div className="flex items-center gap-2">
            <Trash2 size={14} className="text-amber-400" />
            <span id="held-deletions-title" className="text-[12px] font-semibold text-zinc-200">
              {parts[0]?.title}
            </span>
          </div>
          <button aria-label={t("Close")} onClick={onClose} className="text-zinc-500 hover:text-white shrink-0">
            <X size={12} />
          </button>
        </div>
        <p className="px-4 pb-3 text-[12px] text-zinc-400 leading-relaxed">{parts[0]?.about.join(sentenceGap())}</p>
        <div className="flex-1 overflow-y-auto custom-scrollbar px-4 pb-2 space-y-3">
          {parts.map((part, n) => (
            <div key={part.title} role="group" aria-label={part.title} className={`space-y-3 ${n > 0 ? "pt-3 border-t border-white/10" : ""}`}>
              {n > 0 && (
                <div className="space-y-1">
                  <div className="text-[12px] font-semibold text-zinc-200">{part.title}</div>
                  <p className="text-[12px] text-zinc-400 leading-relaxed">{part.about.join(sentenceGap())}</p>
                </div>
              )}
              {groupsOf(part.list).map(([label, list]) => (
                <section key={label} aria-label={t(label)} className="rounded-lg border border-white/10 bg-white/[0.02] p-3">
                  <div className="text-[11.5px] font-semibold text-zinc-500 mb-1.5">{t(label)}</div>
                  <ul className="space-y-1">
                    {list.map((i) => (
                      <li key={i.uuid} className="text-[12px] text-zinc-200 break-words">
                        {i.name || t("(no name)")}
                        {i.replaced && i.becomes != null && <span className="text-amber-300"> → {i.becomes || t("(no name)")}</span>}
                        {i.replaced && i.emptied && <div className="text-rose-300">{t("Saved key or password emptied")}</div>}
                      </li>
                    ))}
                  </ul>
                </section>
              ))}
              {parts.length > 1 && <div className="flex justify-end gap-2">{answers(part.list)}</div>}
            </div>
          ))}
        </div>
        {parts.length === 1 && <div className="flex justify-end gap-2 p-4 pt-2">{answers(parts[0].list)}</div>}
      </div>
    </div>,
    document.body,
  );
}

import { useCallback, useEffect, useState } from "react";
import { RefreshCw } from "lucide-react";
import { useT } from "../i18n";
import { IS_MOBILE } from "../util/platform";
import { listNetworkCards, networkCardChoice, networkCardLabel, type NetworkCard, type NetworkCardChoice } from "../util/networkCards";

// The server form's "Network card" row (util/networkCards): Automatic, or one
// of this device's network cards for the server's connections to leave by. The
// list is read when the form opens, and again with the button beside it.
export function NetworkCardField({ open, value, onChange, via }: {
  /** The form is open: the list is read then. */
  open: boolean;
  value: NetworkCardChoice | null;
  onChange: (card: NetworkCardChoice | null) => void;
  /** The server goes through a jump host or an SSH server. */
  via: boolean;
}) {
  const t = useT();
  const [cards, setCards] = useState<NetworkCard[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const load = useCallback(async () => {
    setBusy(true);
    try {
      setCards(await listNetworkCards());
      setError("");
    } catch (e) {
      setCards([]);
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, []);
  useEffect(() => {
    if (open) void load();
  }, [open, load]);

  const chosen = value ? cards?.find((c) => c.id === value.id) : undefined;
  // Chosen, and not among the cards connected now (unplugged, turned off).
  const missing = !!value && cards !== null && !chosen;
  const optionText = (c: NetworkCard) => [networkCardLabel(c, t), c.addresses[0]].filter(Boolean).join(" — ");
  // The chosen card's description and addresses, under the list.
  const about = chosen ? [IS_MOBILE ? "" : chosen.detail, ...chosen.addresses].filter(Boolean).join(" · ") : "";

  return (
    <div className="space-y-1">
      <div className="flex justify-between items-center gap-3">
        <label htmlFor="server-network-card" className="text-[11px] font-bold text-zinc-400 shrink-0">{t("Network card")}</label>
        <div className="flex-1 min-w-0 flex items-center gap-1.5">
          <select
            id="server-network-card"
            className="flex-1 min-w-0 h-9 bg-shade-1a1a1e rounded-lg px-3 text-[12px] text-zinc-300 border border-white/10 outline-none focus:border-primary/50 focus:bg-shade-232328 transition-all shadow-inner"
            value={value?.id ?? ""}
            onChange={(e) => {
              const id = e.target.value;
              if (!id) return onChange(null);
              const card = cards?.find((c) => c.id === id);
              if (card) onChange(networkCardChoice(card, t));
            }}
          >
            <option value="" className="bg-shade-1a1a1e">{t("Automatic (the system picks)")}</option>
            {missing && value && (
              <option value={value.id} className="bg-shade-1a1a1e">{t("{name} (not connected now)", { name: value.name })}</option>
            )}
            {(cards || []).map((c) => (
              <option key={c.id} value={c.id} className="bg-shade-1a1a1e">{optionText(c)}</option>
            ))}
          </select>
          <button
            type="button"
            onClick={() => void load()}
            disabled={busy}
            title={t("Refresh")}
            aria-label={t("Refresh")}
            className="h-10 w-10 sm:h-9 sm:w-9 shrink-0 flex items-center justify-center rounded-lg border border-white/10 bg-shade-1a1a1e text-zinc-400 hover:text-zinc-200 disabled:opacity-50 transition-colors"
          >
            <RefreshCw size={13} className={busy ? "animate-spin" : ""} aria-hidden="true" />
          </button>
        </div>
      </div>
      {about && <p className="text-[10.5px] text-zinc-400 leading-snug ml-1 break-all">{about}</p>}
      {missing && (
        <p className="text-[10.5px] text-amber-300/90 leading-snug ml-1">
          {t("This card isn't connected now: the server won't connect until it is, or until you choose another.")}
        </p>
      )}
      {error && <p className="text-[10.5px] text-red-400 leading-snug ml-1">{t("Couldn't list this device's network cards: {error}", { error })}</p>}
      <p className="text-[10.5px] text-zinc-500 leading-snug ml-1">
        {t("Kept on this device only. If the card isn't connected, the connection fails instead of going another way.")}
        {via && value && <> {t("Through a jump host or SSH server, it's the card for the connection to that server.")}</>}
        {via && !value && <> {t("Through a jump host or SSH server, Automatic uses that server's own card.")}</>}
      </p>
    </div>
  );
}

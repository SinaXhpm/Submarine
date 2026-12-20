import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Lock, Timer, type LucideIcon } from "lucide-react";
import { useTextPrompt } from "../ui/confirm";
import { tn, useT } from "../i18n";
import { useAppLock, type Waits } from "../util/appLock";
import { IS_MOBILE } from "../util/platform";

// The passcode asked for after Submarine was minimized, or not used, for long
// (src-tauri/src/app_lock.rs), for the open profile on this device. Each has a
// switch and a time of its own, off until turned on here; the passcode is one
// for both.
const MINUTE = 60;
const HOUR = 60 * MINUTE;
const PRESETS = [MINUTE, 5 * MINUTE, 15 * MINUTE, 30 * MINUTE, HOUR, 4 * HOUR];
const FIRST = 15 * MINUTE;
// As in app_lock.rs.
const MAX = 7 * 24 * HOUR;
const MIN_PASSCODE = 4;

const FIELD = "h-10 sm:h-8 bg-shade-1a1a1e rounded-lg px-2.5 text-[12px] text-zinc-200 border border-white/10 outline-none focus:border-primary/50";
const BUTTON = "px-3 h-10 sm:h-8 rounded-lg text-[12px] font-semibold bg-white/[0.04] border border-white/10 text-zinc-300 hover:bg-white/[0.08] hover:text-white disabled:opacity-40";

export default function PasscodeCard({ card, label }: { card: string; label: string }) {
  const t = useT();
  const textPrompt = useTextPrompt();
  const { on, waits, minimize_told: minimizeTold } = useAppLock();
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ text: string; tone: "ok" | "err" } | null>(null);

  /** Runs one change. True when it was made: not cancelled, not refused. */
  const run = async (work: () => Promise<string | null>) => {
    setBusy(true);
    setMsg(null);
    try {
      const done = await work();
      if (done) setMsg({ text: done, tone: "ok" });
      return done !== null;
    } catch (e) {
      const raw = String(e);
      setMsg({
        text: raw.includes("PASSWORD_ONLY") ? t("Too many wrong tries. Only this profile's password is taken now.")
          : raw.includes("WRONG") ? t("That isn't the passcode, nor this profile's password.")
          : raw,
        tone: "err",
      });
      return false;
    } finally {
      setBusy(false);
    }
  };

  const askProof = () => textPrompt({
    title: t("Enter your passcode"),
    message: t("This profile's password works too."),
    placeholder: t("Passcode"),
    password: true,
    keepWhitespace: true,
    okLabel: t("Continue"),
  });
  const askNew = async () => {
    const first = await textPrompt({
      title: t("Choose a passcode"),
      message: t("At least {count} characters: digits, letters or both.", { count: MIN_PASSCODE }),
      placeholder: t("Passcode"),
      password: true,
      keepWhitespace: true,
      okLabel: t("Continue"),
      validate: (v) => [...v].length < MIN_PASSCODE ? t("Use at least {count} characters.", { count: MIN_PASSCODE }) : null,
    });
    if (first === null) return null;
    return textPrompt({
      title: t("Type the passcode again"),
      placeholder: t("Passcode"),
      password: true,
      keepWhitespace: true,
      okLabel: t("Save"),
      validate: (v) => v !== first ? t("The two don't match.") : null,
    });
  };

  const setWait = (which: keyof Waits, secs: number | null) => run(async () => {
    const next = { ...waits, [which]: secs };
    if (!on) {
      const passcode = await askNew();
      if (passcode === null) return null;
      await invoke("app_lock_set", { waits: next, passcode });
      return t("On. If you forget the passcode, this profile's password unlocks it.");
    }
    // A longer wait and one turned off take the passcode: the backend says.
    try {
      await invoke("app_lock_set", { waits: next });
    } catch (e) {
      if (!String(e).includes("NEEDS_PROOF")) throw e;
      const proof = await askProof();
      if (proof === null) return null;
      await invoke("app_lock_set", { waits: next, proof });
    }
    return "";
  });
  const changePasscode = () => run(async () => {
    const proof = await askProof();
    if (proof === null) return null;
    const passcode = await askNew();
    if (passcode === null) return null;
    await invoke("app_lock_set", { waits, passcode, proof });
    return t("Passcode changed.");
  });

  const row = (which: keyof Waits, Icon: LucideIcon, title: string, about: string | null, works = true) => {
    const secs = waits[which];
    const checked = secs !== null;
    return (
      <div role="group" aria-label={title} className="space-y-2">
        <div className="flex items-center justify-between gap-4">
          <div className="min-w-0">
            <div className="flex items-center gap-1.5 text-[13px] font-semibold text-zinc-100">
              <Icon size={14} className="text-primary shrink-0" /> {title}
            </div>
            {about && <p className="text-[11.5px] text-zinc-500 leading-relaxed mt-1">{about}</p>}
          </div>
          <button
            role="switch"
            aria-checked={checked}
            aria-label={title}
            disabled={busy || (!works && !checked)}
            onClick={() => void setWait(which, checked ? null : FIRST)}
            className={`relative shrink-0 w-11 h-6 rounded-full transition-colors disabled:opacity-40 ${checked ? "bg-primary" : "bg-zinc-700"}`}
          >
            <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${checked ? "left-[22px]" : "left-0.5"}`} />
          </button>
        </div>
        {checked && <WaitPicker secs={secs} busy={busy} onPick={(s) => setWait(which, s)} />}
      </div>
    );
  };

  return (
    <section className={card}>
      <div>
        <div className={label}>{t("Passcode")}</div>
        <p className="text-[11.5px] text-zinc-500 leading-relaxed mt-1">
          {t("Your sessions stay connected behind the lock screen. Only for this profile on this device.")}
        </p>
      </div>
      {row("minimized_secs", Lock,
        IS_MOBILE ? t("Ask for a passcode after the app was in the background") : t("Ask for a passcode after Submarine was minimized"),
        minimizeTold ? null : t("This doesn't work here: Wayland doesn't tell apps when they're minimized. Use the one below instead."),
        minimizeTold)}
      {row("idle_secs", Timer,
        t("Ask for a passcode when Submarine isn't used"),
        t("No key, mouse or touch for that long. It also locks while you only watch a log or a dashboard."))}
      {(on || msg) && (
        <div className="flex items-center justify-between gap-3 flex-wrap">
          <p role="status" className={`min-w-0 text-[11.5px] break-words ${msg?.tone === "err" ? "text-rose-300" : "text-emerald-300"}`}>{msg?.text}</p>
          {on && <button type="button" className={`${BUTTON} ml-auto`} disabled={busy} onClick={() => void changePasscode()}>{t("Change passcode")}</button>}
        </div>
      )}
    </section>
  );
}

/** "Ask after": a few times to pick from, or one typed in. */
function WaitPicker({ secs, busy, onPick }: { secs: number; busy: boolean; onPick: (secs: number) => Promise<boolean> }) {
  const t = useT();
  // The custom time being typed: none while a preset is picked.
  const [custom, setCustom] = useState<{ amount: string; unit: number } | null>(null);
  const isCustom = custom !== null || !PRESETS.includes(secs);
  const draft = custom ?? (secs % HOUR === 0 ? { amount: String(secs / HOUR), unit: HOUR } : { amount: String(secs / MINUTE), unit: MINUTE });
  const draftSecs = /^\d{1,5}$/.test(draft.amount.trim()) ? Number(draft.amount) * draft.unit : NaN;
  const ok = draftSecs >= MINUTE && draftSecs <= MAX;
  const timeText = (s: number) =>
    s % HOUR === 0 ? tn(s / HOUR, "{count} hour", "{count} hours") : tn(s / MINUTE, "{count} minute", "{count} minutes");
  const save = async () => {
    if (!ok || busy || draftSecs === secs) return;
    if (await onPick(draftSecs)) setCustom(null);
  };

  return (
    <div className="flex items-center gap-2 flex-wrap text-[12px] text-zinc-400">
      <label className="flex items-center gap-2">
        {t("Ask after")}
        <select
          className={FIELD}
          disabled={busy}
          value={isCustom ? "custom" : String(secs)}
          onChange={(e) => {
            if (e.target.value === "custom") { setCustom(draft); return; }
            setCustom(null);
            void onPick(Number(e.target.value));
          }}
        >
          {PRESETS.map((s) => <option key={s} value={s}>{timeText(s)}</option>)}
          <option value="custom">{t("Custom time")}</option>
        </select>
      </label>
      {isCustom && (
        <form className="flex items-center gap-2 flex-wrap" onSubmit={(e) => { e.preventDefault(); void save(); }}>
          <input
            className={`${FIELD} w-20 tabular-nums`}
            inputMode="numeric"
            aria-label={t("Custom time")}
            aria-invalid={!ok}
            value={draft.amount}
            onChange={(e) => setCustom({ ...draft, amount: e.target.value })}
          />
          <select className={FIELD} aria-label={t("Unit")} value={draft.unit} onChange={(e) => setCustom({ ...draft, unit: Number(e.target.value) })}>
            <option value={MINUTE}>{t("minutes")}</option>
            <option value={HOUR}>{t("hours")}</option>
          </select>
          <button type="submit" className={BUTTON} disabled={busy || !ok || draftSecs === secs}>{t("Save")}</button>
          {!ok && <span className="text-[11.5px] text-rose-300">{t("From 1 minute to 7 days.")}</span>}
        </form>
      )}
    </div>
  );
}

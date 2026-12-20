import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Lock, Square, X } from "lucide-react";
import logoUrl from "../assets/logo-ui.png";
import { tn, useT } from "../i18n";
import { LOCK_ATTR, useAppLock } from "../util/appLock";
import { IS_MOBILE } from "../util/platform";

/** The lock screen (util/appLock), over everything this window shows. */
export default function AppLock() {
  const { locked, covered } = useAppLock();
  return locked || covered ? <LockScreen /> : null;
}

// A modal <dialog>: it is drawn above every other layer, whatever its z-index,
// and the browser keeps clicks, focus, file drops and screen readers out of
// what is behind it. The app stays as it was there, at its size, so terminals
// aren't resized and nothing has to load again. Keys: guardKeys.
function LockScreen() {
  const t = useT();
  const { locked, digits, password_only: passwordOnly, closeAsked } = useAppLock();
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [typed, setTyped] = useState("");
  const [wantsPassword, setWantsPassword] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const password = wantsPassword || passwordOnly;

  useLayoutEffect(() => {
    const d = dialog.current;
    if (!d) return;
    const show = () => { if (!d.open) d.showModal(); input.current?.focus(); };
    show();
    // Nothing but the unlock below takes it away.
    d.addEventListener("close", show);
    return () => {
      d.removeEventListener("close", show);
      // Gives the focus back to what had it.
      d.close();
    };
  }, []);
  // The field comes after the cover, and stays focused when its kind changes.
  useEffect(() => { if (locked && !busy) input.current?.focus(); }, [locked, busy, password]);

  const unlock = async () => {
    if (!typed || busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke("app_lock_unlock", { typed });
    } catch (e) {
      const raw = String(e);
      if (raw.includes("WRONG")) setError(password ? t("That isn't this profile's password.") : t("That isn't the passcode."));
      // PASSWORD_ONLY as a last try of the passcode: the text above the field says it.
      else if (raw.includes("PASSWORD_ONLY")) setError(password ? t("That isn't this profile's password.") : null);
      else setError(raw);
    }
    setTyped("");
    setBusy(false);
  };

  return (
    <dialog
      ref={dialog}
      {...{ [LOCK_ATTR]: "" }}
      aria-labelledby="app-lock-title"
      className="fixed inset-0 m-0 p-0 border-0 w-full h-full max-w-none max-h-none flex flex-col text-zinc-100 outline-none"
      style={{ background: "var(--background)" }}
    >
      {!IS_MOBILE && <TitleBar />}
      <div className="flex-1 min-h-0 overflow-y-auto flex flex-col items-center px-4 pt-[12vh] pb-4">
        <img src={logoUrl} alt="" draggable={false} className="w-16 h-16 object-contain select-none" />
        {locked && (
          <form
            onSubmit={(e) => { e.preventDefault(); void unlock(); }}
            className="mt-5 w-full max-w-[300px] flex flex-col items-stretch"
          >
            <h1 id="app-lock-title" className="flex items-center justify-center gap-2 text-[16px] font-semibold text-zinc-100">
              <Lock size={14} className="text-primary shrink-0" /> {t("Submarine is locked")}
            </h1>
            {passwordOnly && (
              <p className="mt-1.5 text-[12px] text-amber-300 text-center leading-relaxed">
                {t("Too many wrong tries. Type this profile's password.")}
              </p>
            )}
            <input
              ref={input}
              type="password"
              // Number keys for a passcode of digits; else the usual keyboard.
              inputMode={digits && !password ? "numeric" : undefined}
              autoComplete="off"
              value={typed}
              onChange={(e) => { setTyped(e.target.value); setError(null); }}
              readOnly={busy}
              placeholder={password ? t("Profile password") : t("Passcode")}
              aria-label={password ? t("Profile password") : t("Passcode")}
              aria-invalid={!!error}
              className="mt-4 w-full h-11 sm:h-10 px-3 bg-black/40 border border-white/10 rounded-lg text-[14px] text-center text-zinc-100 outline-none focus:border-primary/50 placeholder:text-zinc-600"
            />
            <p role="alert" className="min-h-[20px] mt-1.5 text-[11.5px] text-center text-rose-300 break-words">{error}</p>
            <button
              type="submit"
              disabled={!typed || busy}
              className="mt-1 h-11 sm:h-9 rounded-lg text-[12.5px] font-semibold bg-primary/15 border border-primary/40 text-primary hover:bg-primary/25 disabled:opacity-40"
            >
              {busy ? t("Checking…") : t("Unlock")}
            </button>
            {!passwordOnly && (
              <button
                type="button"
                onClick={() => { setWantsPassword(!wantsPassword); setTyped(""); setError(null); }}
                className="mt-2 h-10 sm:h-8 text-[11.5px] text-zinc-400 hover:text-zinc-200"
              >
                {password ? t("Use the passcode") : t("Use this profile's password")}
              </button>
            )}
            {closeAsked > 0 && (
              <p role="status" className="mt-3 text-[11.5px] text-center text-amber-300 leading-relaxed">
                {tn(closeAsked, "{count} session is still connected. Unlock Submarine to close it.", "{count} sessions are still connected. Unlock Submarine to close it.")}
              </p>
            )}
          </form>
        )}
      </div>
    </dialog>
  );
}

// The window has no frame of its own, and the app's title bar is behind the
// lock screen: it can still be moved, minimized and closed.
function TitleBar() {
  const t = useT();
  const appWindow = getCurrentWindow();
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    const read = () => { appWindow.isMaximized().then(setMaximized, () => {}); };
    read();
    const off = appWindow.onResized(read);
    return () => { off.then((f) => f(), () => {}); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const button = "w-10 h-full flex items-center justify-center hover:bg-white/5 transition-colors text-zinc-500 hover:text-zinc-200";
  return (
    <div data-tauri-drag-region className="h-10 shrink-0 flex items-center justify-end gap-1">
      <button type="button" tabIndex={-1} title={t("Minimize")} className={button} onClick={() => void appWindow.minimize().catch(() => {})}>
        <div className="w-3.5 h-[1.5px] bg-current" />
      </button>
      <button type="button" tabIndex={-1} title={maximized ? t("Restore") : t("Maximize")} className={button} onClick={() => void appWindow.toggleMaximize().catch(() => {})}>
        {maximized ? <Copy size={12} className="scale-x-[-1]" /> : <Square size={11} />}
      </button>
      <button type="button" tabIndex={-1} title={t("Close")} className={`${button} hover:bg-red-500 hover:text-white`} onClick={() => void appWindow.close().catch(() => {})}>
        <X size={14} />
      </button>
    </div>
  );
}

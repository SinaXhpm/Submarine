import { useEffect, useLayoutEffect, useRef, useState, type Dispatch, type KeyboardEvent, type MouseEvent, type MutableRefObject, type SetStateAction } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Check, X, ShieldAlert, KeyRound } from "lucide-react";
import { useT, tx } from "../i18n";
import { sentenceGap } from "../util/sentences";

// The host-key and keyboard-interactive (2FA / password) prompts of a
// connection, as an SSH tab and an RDP tab (issue #3, its SSH server) show
// them. State and answers stay with the tab; this only draws them.

/// An Enter this soon after the fingerprint box came up was meant for what the
/// user did before it.
const TOO_SOON_MS = 500;
const FOCUS_RING = "outline-none focus:outline focus:outline-2 focus:outline-offset-2 focus:outline-primary";

export function AuthPrompts({
  fingerprintPrompt,
  kbiPrompt,
  kbiValues,
  setKbiValues,
  kbiFirstInputRef,
  handleFingerprintResponse,
  handleKbiSubmit,
  handleKbiCancel,
  serverName,
  displayName,
  active,
}: {
  fingerprintPrompt: any;
  kbiPrompt: any;
  kbiValues: string[];
  setKbiValues: Dispatch<SetStateAction<string[]>>;
  kbiFirstInputRef?: MutableRefObject<HTMLInputElement | null>;
  handleFingerprintResponse: (accepted: boolean) => void;
  handleKbiSubmit: () => void;
  handleKbiCancel: () => void;
  serverName: string;
  displayName?: string;
  /// Its tab is the one in front: the fingerprint box takes the keyboard.
  active: boolean;
}) {
  const t = useT();
  // The fingerprint box takes the keyboard when it comes up, or when its tab
  // comes to the front, as the code box does (its tab does that): Enter
  // accepts a server seen for the first time (#524), Tab goes to the other
  // button. For a key that changed Enter aborts: accepting that one is not to
  // happen in passing.
  const fingerprintRef = useRef<HTMLButtonElement>(null);
  const fingerprintAt = useRef(0);
  const fingerprintNonce = fingerprintPrompt?.nonce;
  useLayoutEffect(() => {
    if (!fingerprintNonce || !active) return;
    fingerprintAt.current = performance.now();
    fingerprintRef.current?.focus();
  }, [fingerprintNonce, active]);
  const answerFingerprint = (accepted: boolean) => (e: MouseEvent) => {
    // A key's click has no count. One that was on its way is left out.
    if (e.detail === 0 && performance.now() - fingerprintAt.current < TOO_SOON_MS) return;
    handleFingerprintResponse(accepted);
  };
  // Nor does a key held since before the box answer it.
  const noRepeat = (e: KeyboardEvent) => { if (e.repeat && e.key !== "Tab") e.preventDefault(); };
  // A password prompt may offer "Save password" (the backend says so, and
  // saves it once the login with it worked); ticked to start with unless the
  // backend says otherwise (a login that also tried keys).
  const offerSave = !!kbiPrompt?.save;
  const ticked = kbiPrompt?.save?.checked !== false;
  const [save, setSave] = useState(ticked);
  const nonce = kbiPrompt?.nonce;
  useEffect(() => { setSave(ticked); }, [nonce, ticked]);
  const submit = async () => {
    if (offerSave && nonce) await invoke("kbi_save_choice", { nonce, save }).catch(() => {});
    handleKbiSubmit();
  };
  return (
  <>
    {/* Fingerprint Prompt — two flavors:
          • mismatch=false → first time seeing this host, light warning
          • mismatch=true  → host key CHANGED, looks like a MITM,
                             red treatment + explicit copy that lists
                             the old fingerprints we used to trust */}
    {fingerprintPrompt && (() => {
      const isMismatch = !!fingerprintPrompt.mismatch;
      // An RDP server proves itself with a certificate, an SSH server with a key.
      // An RDP server's or an FTPS server's TLS certificate (lib.rs), not an SSH host key.
      const isCert = fingerprintPrompt.keyType === "RDP certificate" || fingerprintPrompt.keyType === "FTPS certificate";
      const tone = isMismatch
        ? "border-red-500/40 bg-red-500/10"
        : "border-amber-500/30 bg-amber-500/5";
      const accent = isMismatch ? "text-red-400" : "text-amber-500";
      const acceptBtn = isMismatch
        ? "bg-red-500 text-white hover:bg-red-400"
        : "bg-amber-500 text-black hover:bg-amber-400";
      return (
      <div className={`mt-6 p-4 border ${tone} rounded-xl animate-in fade-in slide-in-from-bottom-4`}>
        <div className="flex items-start gap-3">
          <ShieldAlert className={`${accent} mt-1 shrink-0`} size={20} />
          <div className="flex-1 min-w-0">
            <h3 className={`text-sm font-bold ${accent}`}>
              {isMismatch ? (isCert ? t("Certificate has CHANGED") : t("Host key has CHANGED")) : t("Unknown host fingerprint")}
            </h3>
            {isMismatch ? (
              <p className="text-zinc-300 mt-2 mb-4 leading-relaxed">
                {isCert
                  ? t("The host '{host}' is presenting a different certificate than the one you trusted before. This is what a man-in-the-middle attack looks like — but it can also mean the server admin renewed the certificate.", { host: fingerprintPrompt.host })
                  : t("The host '{host}' is presenting a different key than the one you trusted before. This is what a man-in-the-middle attack looks like — but it can also mean the server admin rotated the key.", { host: fingerprintPrompt.host })}<br/><br/>
                {tx("New {keyType} fingerprint: {fingerprint}", { keyType: fingerprintPrompt.keyType, fingerprint: <span className="text-white font-bold break-all">{fingerprintPrompt.fingerprint}</span> })}<br/>
                {Array.isArray(fingerprintPrompt.priorFingerprints) && fingerprintPrompt.priorFingerprints.length > 0 && (
                  <span className="block mt-1 text-zinc-500 text-[11px]">
                    {tx("Previously trusted: {fingerprints}", { fingerprints: <span className="font-mono break-all">{fingerprintPrompt.priorFingerprints.join(", ")}</span> })}
                  </span>
                )}
                <span className="block mt-3 text-red-300 text-[12px]">{t("Verify the new fingerprint out-of-band (call the admin, check the server console) before accepting.")}</span>
              </p>
            ) : (
              <p className="text-zinc-400 mt-2 mb-4 leading-relaxed">
                {t("The authenticity of host '{host}' can't be established.", { host: fingerprintPrompt.host })}<br/>
                {/* OpenSSH says so here too: with a key of another kind on file, this isn't quite a first visit. */}
                {fingerprintPrompt.otherKindListed && (
                  <span className="block my-2 text-amber-300 text-[12px]">
                    {t("The known_hosts file on this device has only another kind of key for this host, and the server didn't show that one. It got new keys, or this is another server.")}{sentenceGap()}
                    {t("Verify the new fingerprint out-of-band (call the admin, check the server console) before accepting.")}
                  </span>
                )}
                {isCert
                  ? tx("{keyType} fingerprint is {fingerprint}.", { keyType: fingerprintPrompt.keyType, fingerprint: <span className="text-white font-bold break-all">{fingerprintPrompt.fingerprint}</span> })
                  : tx("{keyType} key fingerprint is {fingerprint}.", { keyType: fingerprintPrompt.keyType, fingerprint: <span className="text-white font-bold break-all">{fingerprintPrompt.fingerprint}</span> })}<br/>
                {t("Are you sure you want to continue connecting?")}
              </p>
            )}
            {/* On a phone the two share the row, or each takes a full row
                when they don't fit — never a label broken over two lines. */}
            <div className="flex flex-wrap gap-2 sm:gap-3">
              <button
                ref={isMismatch ? undefined : fingerprintRef}
                onClick={answerFingerprint(true)}
                onKeyDown={noRepeat}
                className={`flex-1 sm:flex-none px-4 sm:px-6 py-2 ${acceptBtn} ${FOCUS_RING} font-semibold text-xs whitespace-nowrap rounded-lg transition-colors flex items-center justify-center gap-2`}
              >
                <Check size={14} /> {isMismatch ? (isCert ? t("Accept new certificate") : t("Accept new key")) : t("Accept & save")}
              </button>
              <button
                ref={isMismatch ? fingerprintRef : undefined}
                onClick={answerFingerprint(false)}
                onKeyDown={noRepeat}
                className={`flex-1 sm:flex-none px-4 sm:px-6 py-2 bg-white/5 text-zinc-300 ${FOCUS_RING} font-semibold text-xs whitespace-nowrap rounded-lg hover:bg-white/10 transition-colors flex items-center justify-center gap-2`}
              >
                <X size={14} /> {isMismatch ? t("Abort") : t("Reject")}
              </button>
            </div>
          </div>
        </div>
      </div>
      );
    })()}

    {/* Keyboard-Interactive (2FA / verification-code) prompt. The
        server drives the wording via `name` / `instructions` / each
        prompt's label; we render one input per prompt (masked unless
        the server set echo=true, e.g. a plain username). Enter on the
        last field submits. */}
    {kbiPrompt && (
      <div className="mt-6 p-4 border border-primary/30 bg-primary/5 rounded-xl animate-in fade-in slide-in-from-bottom-4">
        <div className="flex items-start gap-3">
          <KeyRound className="text-primary mt-1 shrink-0" size={20} />
          <div className="flex-1 min-w-0">
            <h3 className="text-sm font-bold text-primary">
              {/* An RD Gateway's consent message (#475): a notice to accept or decline. */}
              {kbiPrompt.kind === "consent"
                ? t("Message from the RD Gateway")
                : kbiPrompt.name && String(kbiPrompt.name).trim() ? kbiPrompt.name : t("Verification required")}
            </h3>
            {/* Which server is asking — the server's own wording rarely
                says, and several tabs can be connecting at once. */}
            <p className="mt-0.5 text-[11.5px] text-zinc-500 truncate" title={serverName}>
              {displayName || serverName}
            </p>
            {kbiPrompt.instructions && String(kbiPrompt.instructions).trim() && (
              <p className="text-zinc-400 mt-2 leading-relaxed whitespace-pre-wrap break-words">
                {kbiPrompt.instructions}
              </p>
            )}
            <div className="mt-3 space-y-3">
              {(kbiPrompt.prompts || []).map((p: any, i: number) => (
                <div key={i} className="space-y-1.5">
                  <label className="block text-[12px] text-zinc-300 break-words">
                    {p?.prompt || t("Response")}
                  </label>
                  <input
                    type={p?.echo ? "text" : "password"}
                    ref={i === 0 ? kbiFirstInputRef : undefined}
                    className="w-full h-9 bg-shade-1a1a1e rounded-lg px-3 text-sm text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-shade-232328 transition-all"
                    // A login name or code, never prose: a phone keyboard
                    // must not capitalise "alice" into "Alice".
                    autoCapitalize="none"
                    autoCorrect="off"
                    spellCheck={false}
                    value={kbiValues[i] ?? ""}
                    onChange={e => setKbiValues(vals => {
                      const next = [...vals];
                      next[i] = e.target.value;
                      return next;
                    })}
                    onKeyDown={e => {
                      if (e.key === "Enter" && i === (kbiPrompt.prompts?.length ?? 1) - 1) void submit();
                    }}
                  />
                </div>
              ))}
            </div>
            {offerSave && (
              <label className="mt-3 flex items-start gap-2 text-[12px] text-zinc-300 cursor-pointer select-none">
                <input
                  type="checkbox"
                  checked={save}
                  onChange={(e) => setSave(e.target.checked)}
                  className="mt-0.5 h-4 w-4 accent-primary"
                />
                <span>
                  {String(kbiPrompt.save?.label || t("Save password"))}
                  <span className="block text-[11px] text-zinc-500">{t("Kept in this profile's encrypted vault once the login with it works.")}</span>
                  {kbiPrompt.save?.note && (
                    <span className="block text-[11px] text-amber-400/80">{String(kbiPrompt.save.note)}</span>
                  )}
                </span>
              </label>
            )}
            <div className="flex flex-wrap gap-2 sm:gap-3 mt-4">
              <button
                onClick={() => void submit()}
                className="flex-1 sm:flex-none px-4 sm:px-6 py-2 bg-primary text-black font-semibold text-xs whitespace-nowrap rounded-lg hover:bg-primary/80 transition-colors flex items-center justify-center gap-2"
              >
                <Check size={14} /> {kbiPrompt.kind === "consent" ? t("Accept") : t("Submit")}
              </button>
              <button
                onClick={handleKbiCancel}
                className="flex-1 sm:flex-none px-4 sm:px-6 py-2 bg-white/5 text-zinc-300 font-semibold text-xs whitespace-nowrap rounded-lg hover:bg-white/10 transition-colors flex items-center justify-center gap-2"
              >
                <X size={14} /> {kbiPrompt.kind === "consent" ? t("Decline") : t("Cancel")}
              </button>
            </div>
          </div>
        </div>
      </div>
    )}
  </>
  );
}

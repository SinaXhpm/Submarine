import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Users, Check, Loader2, Download, AlertTriangle, X } from "lucide-react";
import { useSharingUnlock } from "../hooks/useSharingUnlock";
import { RoleBadge } from "./shareRoles";
import { useT } from "../i18n";

// Profiles OTHER people shared with you, and the ones you share yourself, shown
// in the Cloud panel (which the profile picker owns). This is the only half of
// sharing that can't live inside a profile: taking one of these CREATES a local
// profile, so it belongs where profiles are born. Everything about a profile
// you already have — who can see it, their roles, revoking — is in that
// profile's own Profile panel. Your own are here for a device that doesn't have
// them: once a profile is shared, your own copy in the cloud stays as it was.

interface ShareInfo { share_id: string; name: string; role: string; status: string; owner_email: string; }

type Props = { onLocalProfilesChanged: () => void };

export default function InvitesSection({ onLocalProfilesChanged }: Props) {
  const t = useT();
  const unlockSharing = useSharingUnlock();
  const [shares, setShares] = useState<ShareInfo[]>([]);
  const [err, setErr] = useState<string | null>(null);
  const [ok, setOk] = useState<string | null>(null);

  const clean = (e: unknown) => String(e).replace(/^\[[A-Z_]+\]\s*/, "");
  const fail = (e: unknown) => { setErr(clean(e)); setOk(null); };
  const flash = (m: string) => { setOk(m); setErr(null); setTimeout(() => setOk(null), 5000); };

  const load = useCallback(async () => {
    try {
      setShares(await invoke<ShareInfo[]>("list_shares"));
    } catch {
      // Identity not set up yet (or offline) — nothing to show, not an error.
      setShares([]);
    }
  }, []);

  useEffect(() => { load(); }, [load]);

  // Same on-demand rule as the Profile panel: ask for the sharing passphrase at
  // the moment it's needed, never as an upfront setup step.
  const ensureIdentity = useCallback(async (): Promise<boolean> => {
    const s = await invoke<{ unlocked: boolean; exists_on_server: boolean }>("identity_status");
    if (s.unlocked) return true;
    const got = await unlockSharing({
      title: t("Unlock sharing"),
      message:
        t("Sharing has its own passphrase — it protects the key these profiles are locked to. Enter yours, or pick one now if this is your first time. It never leaves this device."),
      placeholder: t("Sharing passphrase (min 8)"),
      okLabel: t("Continue"),
      validate: (v) => (v.length < 8 ? t("At least 8 characters") : null),
    });
    if (!got) return false;
    if (got === "reset") flash(t("Sharing key reset. Profiles shared with you need new invitations from their owners."));
    await load();
    return true;
  }, [unlockSharing, load, t]);

  if (shares.length === 0 && !err && !ok) return null;

  const groups = [
    { title: t("Shared with you"), list: shares.filter((s) => s.role !== "owner") },
    { title: t("Shared by you"), list: shares.filter((s) => s.role === "owner") },
  ].filter((g) => g.list.length > 0);

  return (
    <div className="mt-4 pt-4 border-t border-white/5 space-y-2">
      {err && (
        <div className="px-3 py-2 rounded bg-rose-500/10 border border-rose-500/30 text-rose-200 text-[11.5px] flex items-start gap-2">
          <AlertTriangle size={12} className="mt-0.5 shrink-0" />
          <span className="flex-1 break-words">{err}</span>
          <button aria-label={t("Dismiss")} onClick={() => setErr(null)} className="text-rose-300/70 hover:text-white"><X size={11} /></button>
        </div>
      )}
      {ok && !err && (
        <div className="px-3 py-2 rounded bg-emerald-500/10 border border-emerald-500/30 text-emerald-200 text-[11.5px]">{ok}</div>
      )}

      {groups.map((g) => (
        <div key={g.title} className="space-y-2">
          <div className="flex items-center gap-2 text-zinc-300">
            <Users size={14} className="text-indigo-300" />
            <span className="text-[12.5px] font-bold">{g.title}</span>
          </div>
          {g.list.map((s) => (
            <InviteRow
              key={s.share_id}
              share={s}
              ensureIdentity={ensureIdentity}
              onDone={() => { load(); onLocalProfilesChanged(); }}
              onError={fail}
              onOk={flash}
            />
          ))}
        </div>
      ))}
    </div>
  );
}

// One invitation. "Accept" (still pending) and "Set up here" (already accepted
// on another device) are the same operation — take the shared profile and give
// it a home on THIS machine, under a local password of your own choosing.
function InviteRow({ share, ensureIdentity, onDone, onError, onOk }: {
  share: ShareInfo;
  ensureIdentity: () => Promise<boolean>;
  onDone: () => void;
  onError: (e: unknown) => void;
  onOk: (m: string) => void;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState(share.name);
  const [pw, setPw] = useState("");
  const [busy, setBusy] = useState(false);

  const pending = share.status === "pending";
  const own = share.role === "owner";

  const take = async () => {
    if (pw.length < 8) { onError(t("Local password must be at least 8 characters.")); return; }
    setBusy(true);
    try {
      if (!(await ensureIdentity())) return;
      if (pending) await invoke("accept_share", { shareId: share.share_id });
      const rep = await invoke<{ pushed: number; pulled: number }>("import_shared_profile", {
        shareId: share.share_id, localName: name.trim(), vaultPassword: pw,
      });
      onOk(t("\"{name}\" is ready — pulled {count} item(s). Open it from the profile list.", { name: name.trim(), count: rep.pulled }));
      setOpen(false); setPw("");
      onDone();
    } catch (e) { onError(e); } finally { setBusy(false); }
  };

  return (
    <div className="bg-zinc-900/40 border border-white/5 rounded-lg p-2.5">
      <div className="flex items-center gap-2">
        <Users size={13} className="text-indigo-300 shrink-0" />
        <div className="min-w-0 flex-1">
          <div className="text-[12.5px] text-zinc-100 font-semibold truncate">{share.name}</div>
          <div className="text-[10.5px] text-zinc-500 truncate">{own ? t("For another device of yours") : t("from {email}", { email: share.owner_email })}</div>
        </div>
        <RoleBadge role={share.role} />
        <button
          onClick={() => setOpen((o) => !o)}
          className="h-7 px-2.5 rounded-lg bg-primary text-black text-[11px] font-bold flex items-center gap-1"
        >
          {pending ? <><Check size={12} /> {t("Accept")}</> : <><Download size={12} /> {t("Set up here")}</>}
        </button>
      </div>
      {open && (
        <div className="mt-2 pt-2 border-t border-white/5 space-y-2">
          <p className="text-[10.5px] text-zinc-500 leading-relaxed">
            {own
              ? t("This makes a copy on this device, locked with the password below. If this device has the profile already, open that one instead: its Profile page offers to use the shared one.")
              : t("This makes a copy on this device. The password below is yours alone — it locks the copy on this machine and has nothing to do with {email}'s password.", { email: share.owner_email })}
          </p>
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={t("Name it on this device")}
            className="w-full h-8 px-2.5 bg-black/40 border border-white/10 rounded-lg text-[12px] text-zinc-100 outline-none focus:border-primary/50"
          />
          <input
            type="password"
            value={pw}
            onChange={(e) => setPw(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && take()}
            placeholder={t("Password for this copy (min 8)")}
            className="w-full h-8 px-2.5 bg-black/40 border border-white/10 rounded-lg text-[12px] text-zinc-100 outline-none focus:border-primary/50 placeholder:text-zinc-600"
          />
          <div className="flex gap-2">
            <button
              onClick={take}
              disabled={busy}
              className="h-8 px-3 rounded-lg bg-primary text-black text-[11.5px] font-bold disabled:opacity-40 flex items-center gap-1.5"
            >
              {busy ? <Loader2 size={12} className="animate-spin" /> : <Check size={12} />} {t("Set up")}
            </button>
            <button
              onClick={() => setOpen(false)}
              className="h-8 px-3 rounded-lg bg-white/5 border border-white/10 text-zinc-300 text-[11.5px] font-bold"
            >
              {t("Cancel")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

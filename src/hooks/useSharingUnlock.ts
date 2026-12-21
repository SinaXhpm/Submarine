import { useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useT } from "../i18n";
import { useConfirm, useTextPrompt } from "../ui/confirm";

/** The unlock prompt as the place that asks for it words it. */
export interface UnlockPrompt {
  title: string;
  message: string;
  placeholder: string;
  okLabel: string;
  validate: (v: string) => string | null;
}

/** "unlocked" with the passphrase, "reset" to a new key, null: given up. */
export type UnlockResult = "unlocked" | "reset" | null;

// Unlocking sharing with its passphrase (setup_identity), from wherever it's
// needed. A passphrase that doesn't open the key offers Reset sharing key, for
// someone who forgot it: a new key with a new passphrase, which the server
// takes only with the account's password (reset_identity). Other errors are
// thrown, as setup_identity's always were.
export function useSharingUnlock(): (prompt: UnlockPrompt) => Promise<UnlockResult> {
  const t = useT();
  const confirm = useConfirm();
  const textPrompt = useTextPrompt();

  const reset = useCallback(async (): Promise<UnlockResult> => {
    if (!(await confirm({
      title: t("Reset your sharing key?"),
      message: t("Only if you forgot your sharing passphrase. You get a new key with a new passphrase, and the old key stops working.\n\n• Profiles you share keep working: your own access moves to the new key as each one syncs.\n• Profiles shared with you stay on your devices, but their owners have to invite you again before you can add them to another device or get their next key. Invitations you haven't accepted yet have to be sent again.\n• On your other devices, lock the profile, then unlock sharing with the new passphrase."),
      okLabel: t("Reset sharing key"),
      destructive: true,
      okTwoStep: true,
    }))) return null;
    const password = await textPrompt({
      title: t("Your account password"),
      message: t("The server takes a new sharing key only with your cloud account's password."),
      placeholder: t("Account password"),
      password: true,
      keepWhitespace: true,
      okLabel: t("Continue"),
      validate: (v) => (v.length < 1 ? t("Enter your account password") : null),
    });
    if (!password) return null;
    const pass = await textPrompt({
      title: t("New sharing passphrase"),
      message: t("Pick a new passphrase for sharing. It never leaves this device."),
      placeholder: t("Sharing passphrase (min 8)"),
      password: true,
      okLabel: t("Continue"),
      validate: (v) => (v.length < 8 ? t("At least 8 characters") : null),
    });
    if (!pass) return null;
    const again = await textPrompt({
      title: t("New sharing passphrase"),
      message: t("Type it once more."),
      placeholder: t("Sharing passphrase (min 8)"),
      password: true,
      okLabel: t("Reset sharing key"),
      validate: (v) => (v === pass ? null : t("The two passphrases differ")),
    });
    if (!again) return null;
    await invoke("reset_identity", { encPassphrase: pass, currentPassword: password });
    return "reset";
  }, [confirm, textPrompt, t]);

  return useCallback(async (prompt: UnlockPrompt): Promise<UnlockResult> => {
    for (;;) {
      const pass = await textPrompt({ ...prompt, password: true });
      if (!pass) return null;
      try {
        await invoke("setup_identity", { encPassphrase: pass });
        return "unlocked";
      } catch (e) {
        if (!/\b(WRONG_PASSPHRASE|KEY_MISMATCH)\b/.test(String(e))) throw e;
      }
      const forgot = await confirm({
        title: t("That isn't your sharing passphrase"),
        message: t("Try again. If you forgot it, you can reset the sharing key: a new key with a new passphrase. Profiles shared with you then need new invitations from their owners."),
        okLabel: t("Reset sharing key…"),
        cancelLabel: t("Try again"),
      });
      if (forgot) return reset();
    }
  }, [confirm, textPrompt, reset, t]);
}

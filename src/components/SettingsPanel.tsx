import { useEffect, useMemo, useRef, useState } from "react";
import { Settings, Palette, RefreshCw, List, Cloud, Minus, Plus, ArrowRight, X, KeyRound, EyeOff, ExternalLink, MessageSquare, ArrowUpCircle } from "lucide-react";
import { openFeedback } from "./Feedback";
import {
  MAX_FONT_SIZE, MIN_FONT_SIZE, clampFontSize, fontFamilyCss,
  isFontAvailable, primaryFontName, sanitizeFontFamily,
} from "../util/terminalFont";
import {
  ShellSyncPair, localPathProblem, readShellSyncPairs, readShellSyncServers, remotePathProblem,
  setShellSyncServer, writeShellSyncPairs,
} from "../util/shellSync";
import { invoke } from "@tauri-apps/api/core";
import CopyValue from "./CopyValue";
import { AiSettings } from "./ai/AiSettings";
import { AgentSettings } from "./agents/AgentSettings";
import { ShortcutSettings } from "./ShortcutSettings";
import { useIsNarrow } from "../hooks/useViewport";
import FontPicker from "./FontPicker";
import SyncProxySetting from "./SyncProxySetting";
import { loadInstalledFonts } from "../util/systemFonts";
import { MAX_SCROLLBACK, MIN_SCROLLBACK, clampScrollback } from "../util/terminalScrollback";
import {
  CUSTOM_THEME_ID, DEFAULT_THEME_ID, SCHEMES, TerminalScheme, XTERM_ANSI,
  parseWindowsTerminalScheme, schemeToWindowsTerminalJson,
} from "../util/terminalTheme";
import { IS_ANDROID, IS_IOS, IS_MOBILE, IS_WINDOWS } from "../util/platform";
import { LANGUAGES, languageSetting, setLanguageSetting, systemLanguage, tk, tx, useLanguage, useT } from "../i18n";
import { translationIssueUrl } from "../util/links";
import {
  DEFAULT_LOG_FILE_NAME, LogMode, SessionLogDefaults, readSessionLogDefaults, writeSessionLogDefaults,
} from "../util/sessionLog";

// Where this install keeps its data (see src-tauri/src/portable.rs). `portable`
// means a `submarine-data` folder next to the executable is in use; `warning`
// is set when such a folder exists but couldn't be written to.
interface StorageInfo {
  portable: boolean;
  data_dir: string;
  warning: string | null;
}

// Slider covers the everyday range; the number field takes anything 1–99.
const SLIDER_MAX = 40;

// "Use my default shell" (open_terminal in lib.rs): offered only where this
// computer has a shell of its own to start, which the backend knows
// (`local_shell`: none on Windows and Android, or without $SHELL).
function DefaultShellSetting({ settings, setSettings }: any) {
  const t = useT();
  const [shell, setShell] = useState<string | null>(null);
  useEffect(() => {
    invoke<string | null>("local_shell").then(setShell, () => setShell(null));
  }, []);
  if (!shell) return null;
  const name = shell.split("/").pop();
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Use my default shell")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("New terminals start {name}, the shell this computer uses, as a login shell on the server in place of the account's own. {name} reads the server's own startup files; nothing is copied from here. The server's welcome message isn't shown in these terminals. A server without {name}, or one that can't start it this way (a Windows server, some network devices), opens the account's own shell as before.", { name: name ?? "" })}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={!!settings.useLocalShell}
          aria-label={t("Use my default shell")}
          onClick={() => setSettings((s: any) => ({ ...s, useLocalShell: !s.useLocalShell }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${settings.useLocalShell ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${settings.useLocalShell ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Session logs" (util/sessionLog, src-tauri/src/session_log.rs, #397): this
// device's default. Off by default. Not on a phone or tablet.
function SessionLogSettings() {
  const t = useT();
  const [log, setLog] = useState<SessionLogDefaults>(readSessionLogDefaults);
  const [defaultFolder, setDefaultFolder] = useState("");
  const [pickError, setPickError] = useState("");
  useEffect(() => {
    invoke<string | null>("session_log_default_folder").then((f) => setDefaultFolder(f || ""), () => {});
  }, []);
  const change = (next: Partial<SessionLogDefaults>) => {
    const merged = { ...log, ...next };
    setLog(merged);
    writeSessionLogDefaults(merged);
  };
  const choose = async () => {
    setPickError("");
    try {
      const folder = await invoke<string | null>("pick_local_directory");
      if (folder) change({ folder });
    } catch (e) {
      setPickError(t("Couldn't open the folder picker: {error}", { error: String(e) }));
    }
  };
  const field = "flex-1 min-w-0 bg-black/30 border border-white/10 rounded-lg px-3 py-2 text-sm text-zinc-200 placeholder:text-zinc-600 focus:outline-none focus:border-primary/50";
  const off = log.mode === "off";
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl space-y-4">
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Session logs")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("Write a terminal's output to a file while the session runs, so a dropped connection keeps what came before it. For SSH, container and telnet terminals. A server can have its own choice in its details.")}
          </p>
        </div>
        <select
          aria-label={t("Session logs")}
          value={log.mode}
          onChange={(e) => change({ mode: e.target.value as LogMode })}
          className="shrink-0 h-9 bg-shade-1a1a1e rounded-lg px-2 text-[12px] text-zinc-300 border border-white/10 outline-none focus:border-primary/50"
        >
          <option value="off" className="bg-shade-1a1a1e">{t("Off")}</option>
          <option value="text" className="bg-shade-1a1a1e">{t("Text only")}</option>
          <option value="all" className="bg-shade-1a1a1e">{t("All output")}</option>
        </select>
      </div>
      {!off && (
        <p className="text-[12px] text-zinc-500 leading-relaxed">
          {log.mode === "text"
            ? t("Text only: what you'd read on the screen, without colours and other escape codes. Easy to read, search and paste into a ticket.")
            : t("All output: everything the server sent, escape codes included. Shown with cat in a terminal, it looks as it did; in a text editor it's hard to read.")}
        </p>
      )}
      <div className="space-y-1.5">
        <label className="text-[11px] font-bold text-zinc-400" htmlFor="session-log-folder">{t("Folder")}</label>
        <div className="flex items-center gap-2">
          <input
            id="session-log-folder"
            type="text"
            value={log.folder}
            placeholder={defaultFolder}
            onChange={(e) => change({ folder: e.target.value })}
            spellCheck={false}
            autoCapitalize="none"
            autoCorrect="off"
            className={field}
          />
          <button
            type="button"
            onClick={choose}
            className="shrink-0 px-3 py-2 rounded-lg text-[12px] font-semibold text-zinc-300 bg-white/5 border border-white/10 hover:bg-white/10 transition-colors"
          >
            {t("Choose…")}
          </button>
        </div>
        {pickError && <p className="text-[11px] text-rose-400">{pickError}</p>}
      </div>
      <div className="space-y-1.5">
        <label className="text-[11px] font-bold text-zinc-400" htmlFor="session-log-file">{t("File name")}</label>
        <input
          id="session-log-file"
          type="text"
          value={log.fileName}
          placeholder={DEFAULT_LOG_FILE_NAME}
          onChange={(e) => change({ fileName: e.target.value })}
          spellCheck={false}
          autoCapitalize="none"
          autoCorrect="off"
          className={"w-full " + field}
        />
        <p className="text-[11px] text-zinc-500 leading-relaxed">
          {t("&S is the server's name, &H its host and &P its port; &Y, &M and &D the date and &T the time the session opened. A / makes a folder.")}
        </p>
      </div>
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-[13px] font-semibold text-zinc-200">{t("Add to a log that exists")}</div>
          <p className="text-[12px] text-zinc-500 leading-relaxed mt-0.5">{t("Off, a log with the same name is started again.")}</p>
        </div>
        <button
          role="switch"
          aria-checked={log.append}
          aria-label={t("Add to a log that exists")}
          onClick={() => change({ append: !log.append })}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${log.append ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${log.append ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
      <p className="text-[11px] text-zinc-500 leading-relaxed">
        {t("Kept on this device only. A change applies to terminals opened after it.")}
      </p>
    </div>
  );
}

// "Show program titles on tabs" (util/terminalTitle, #391). On by default.
function ProgramTitlesSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = settings.showTerminalTitles !== false;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Show program titles on tabs")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("A program on the server can give its terminal a title, such as the folder you're in or the file you're editing. Tabs show it after their name. Off, they show only the name.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Show program titles on tabs")}
          onClick={() => setSettings((s: any) => ({ ...s, showTerminalTitles: !(s.showTerminalTitles !== false) }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Let programs on the server copy to the clipboard" (util/osc52). Off by
// default: any output from a server could change this device's clipboard.
function CloseOnExitSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = !!settings.closeOnExit;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Close a terminal when its shell ends")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("When you leave a session with exit or Ctrl+D, its terminal closes, and the tab with its last one. The tab stays open while something in it still runs, such as a transfer, a port forward or a mirror. A session that ends right after it opens stays too, so you can read why. Off, an ended terminal stays open to scroll back through.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Close a terminal when its shell ends")}
          onClick={() => setSettings((s: any) => ({ ...s, closeOnExit: !s.closeOnExit }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

function ServerCopySetting({ settings, setSettings }: any) {
  const t = useT();
  const on = !!settings.serverCopy;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Let programs on the server copy to the clipboard")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("Vim, tmux and other programs can then put what they copy on this device's clipboard, from the terminal you're typing in. Only for servers you trust: what you paste next may come from the server.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Let programs on the server copy to the clipboard")}
          onClick={() => setSettings((s: any) => ({ ...s, serverCopy: !s.serverCopy }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Show this PC's terminals" (util/localShells, #442). On by default; on
// Windows only, where they are.
function ThisPcSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = settings.showThisPc !== false;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Show this PC's terminals")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("A row on the Servers page with PowerShell, Command Prompt and the WSL distributions on this computer. A click opens a terminal in a new tab.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Show this PC's terminals")}
          onClick={() => setSettings((s: any) => ({ ...s, showThisPc: !(s.showThisPc !== false) }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Keep recent servers" (util/recentServers). On by default. Off, the lists
// kept on this device are deleted and no new ones are kept; pinned servers stay.
function RecentServersSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = settings.showRecentServers !== false;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Keep recent servers")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("A row at the bottom of the Servers page with the last 10 servers you connected to, after the ones you pinned. The list is kept on this device only. Off, the list is deleted and no new one is kept; pinned servers stay.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Keep recent servers")}
          onClick={() => setSettings((s: any) => ({ ...s, showRecentServers: !(s.showRecentServers !== false) }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}
// "Send keepalives" and "Reconnect automatically" (util/sessionKeep).
function SessionKeepSettings({ settings, setSettings }: any) {
  const t = useT();
  const rows = [
    {
      field: "sendKeepalives",
      title: t("Send keepalives"),
      text: t("While a session is idle, check on it every 30 seconds and ask the system to keep the connection open. This stops routers and firewalls from dropping it, and shows a dead connection quickly. Off, the server's or firewall's idle timeout can close the session, and an idle session can look connected long after the link has died. A change applies the next time a session connects."),
    },
    {
      field: "autoReconnect",
      title: t("Reconnect automatically"),
      text: t("When a session drops, log back in every 5 seconds until it works or the server turns the login down, and bring its port forwards back. Off, the tab stays disconnected until you press Reconnect."),
    },
  ];
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl space-y-5">
      {rows.map(({ field, title, text }) => {
        const on = settings[field] !== false;
        return (
          <div key={field} className="flex items-center justify-between gap-4">
            <div className="min-w-0">
              <div className="text-sm font-semibold text-zinc-100">{title}</div>
              <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">{text}</p>
            </div>
            <button
              role="switch"
              aria-checked={on}
              aria-label={title}
              onClick={() => setSettings((s: any) => ({ ...s, [field]: !(s[field] !== false) }))}
              className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
            >
              <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
            </button>
          </div>
        );
      })}
      <p className="text-[11px] text-zinc-500 leading-relaxed">
        {t("These are for this device. A server can have its own choice in its details. They apply to SSH sessions.")}
      </p>
    </div>
  );
}

// "Use keys from an ssh-agent" (util/sshAgent, src-tauri/src/agent_auth.rs).
function SshAgentSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = settings.useSshAgent !== false;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Use keys from an ssh-agent")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("Log in with keys held by an ssh-agent on this computer: Pageant, the Windows OpenSSH agent and agents that use its pipe (such as 1Password), the agent in SSH_AUTH_SOCK, or the one IdentityAgent names in ~/.ssh/config. Keys on smartcards and hardware tokens can be used through an agent that supports them. It's used only when a server has no saved password or key, its key's passphrase isn't saved, or the server turns its key down. Turn off to use only what's saved for each server.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Use keys from an ssh-agent")}
          onClick={() => setSettings((s: any) => ({ ...s, useSshAgent: !(s.useSshAgent !== false) }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Use settings from ~/.ssh/config" (util/sshConfig, src-tauri/src/ssh_config.rs).
function SshConfigSetting({ settings, setSettings }: any) {
  const t = useT();
  const on = settings.useSshConfig !== false;
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Use settings from ~/.ssh/config")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("Connect the way the OpenSSH client would: a server whose address is an alias in ~/.ssh/config connects to its HostName and Port, takes its User when no username is saved, uses the ssh-agent IdentityAgent names, and goes through its ProxyCommand (such as cloudflared or tsh) or ProxyJump unless the server has a jump host or proxy of its own. Its IdentityFile keys and CertificateFile certificates log in when a server has no saved password or key (Teleport, for one), and the host keys and certificate authorities in your known_hosts are trusted without the first-time prompt. Host blocks are matched against a server's address and its name; Include and Match are followed, Match exec is never run. These files are only read, and nothing from them is synced. Turn off to use only what's saved for each server.")}
          </p>
        </div>
        <button
          role="switch"
          aria-checked={on}
          aria-label={t("Use settings from ~/.ssh/config")}
          onClick={() => setSettings((s: any) => ({ ...s, useSshConfig: !(s.useSshConfig !== false) }))}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// "Block screenshots" (Android only): FLAG_SECURE on the app's window. Kept
// on the device by the app's Android plugin rather than in these settings, so
// it applies from the first frame when the app starts (android_bridge.rs).
function SecureScreenSetting() {
  const t = useT();
  const [on, setOn] = useState<boolean | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    invoke<boolean>("get_secure_screen").then(setOn, (e) => setError(String(e)));
  }, []);
  const toggle = () => {
    if (on === null) return;
    setError(null);
    invoke<boolean>("set_secure_screen", { enabled: !on }).then(setOn, (e) => setError(String(e)));
  };
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Block screenshots")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("Keep Submarine out of screenshots, screen recordings and screen sharing, so passwords and terminal output can't be captured, not even by an app that records the screen. You can't take screenshots of it yourself while this is on. The preview in the recent apps list is always hidden (Android 13 and later).")}
          </p>
          {error && <p className="text-[12px] text-rose-300 mt-2 break-words">{error}</p>}
        </div>
        <button
          role="switch"
          aria-checked={!!on}
          aria-label={t("Block screenshots")}
          disabled={on === null}
          onClick={toggle}
          className={`relative shrink-0 w-11 h-6 rounded-full transition-colors disabled:opacity-50 ${on ? 'bg-primary' : 'bg-zinc-700'}`}
        >
          <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${on ? 'left-[22px]' : 'left-0.5'}`} />
        </button>
      </div>
    </div>
  );
}

// Families installed on this device, lower case: the list a font picker
// shows. The canvas probe in isFontAvailable can miss a font the webview does
// draw (seen on macOS, #59), and a font picked under "Installed on this
// device" must not then be called missing. Null until the list is in, so a
// warning can't flash on and off; if the list can't be read, it is empty and
// the probe decides alone.
function useListedFonts(): Set<string> | null {
  const [listed, setListed] = useState<Set<string> | null>(null);
  useEffect(() => {
    let alive = true;
    loadInstalledFonts().then(
      (fonts) => { if (alive) setListed(new Set(fonts.map((f) => f.family.toLowerCase()))); },
      () => { if (alive) setListed(new Set()); },
    );
    return () => { alive = false; };
  }, []);
  return listed;
}

// The interface font (#331): menus, panels and forms, on this device. Text
// set in columns follows the terminal font, with this one for the characters
// that font lacks (util/uiFont). Applied ~0.5 s after you stop typing, like
// the terminal font: a change restyles the whole page.
function InterfaceFontSetting({ settings, setSettings }: any) {
  const t = useT();
  const family: string = settings.uiFontFamily || "";
  const [draft, setDraft] = useState(family);
  useEffect(() => setDraft(family), [family]);
  const commitTimer = useRef<number | null>(null);
  useEffect(() => () => { if (commitTimer.current) window.clearTimeout(commitTimer.current); }, []);
  const commit = (v: string) => {
    if (commitTimer.current) { window.clearTimeout(commitTimer.current); commitTimer.current = null; }
    const clean = sanitizeFontFamily(v);
    setSettings((s: any) => (s.uiFontFamily === clean ? s : { ...s, uiFontFamily: clean }));
  };
  const onChange = (v: string) => {
    setDraft(v);
    if (commitTimer.current) window.clearTimeout(commitTimer.current);
    commitTimer.current = window.setTimeout(() => commit(v), 500);
  };
  const listed = useListedFonts();
  const installed = useMemo(
    () => !draft.trim() || listed === null || listed.has(primaryFontName(draft).toLowerCase()) || isFontAvailable(draft),
    [draft, listed],
  );

  return (
    <div className="space-y-2 pt-6 border-t border-white/5">
      <div className="flex justify-between items-center gap-2">
        <label htmlFor="ui-font-family" className="text-[12px] font-semibold text-zinc-500">{t("Interface font")}</label>
        {draft && (
          <button
            type="button"
            onClick={() => { setDraft(""); commit(""); }}
            className="text-[11px] font-semibold text-zinc-400 hover:text-white transition-colors"
          >
            {t("Use default")}
          </button>
        )}
      </div>
      <FontPicker
        kind="interface"
        id="ui-font-family"
        value={draft}
        onChange={onChange}
        onCommit={commit}
        placeholder={t("Default — pick from the list or type a font name")}
      />
      {!installed && (
        <p className="text-[11.5px] text-amber-400/90">
          {t("\"{name}\" doesn't seem to be installed on this device, so the default font is used instead.", { name: primaryFontName(draft) })}
        </p>
      )}
      <p className="text-[11.5px] text-zinc-500 leading-relaxed">
        {t("The font of menus, panels and forms on this device. Paths and figures set in columns use the terminal font, and this one for any character the terminal font doesn't have, such as Chinese.")}
      </p>
    </div>
  );
}

// Terminal font face + size. Both are drafts while you type: the size field
// can sit empty mid-edit (it used to snap back to 14 the moment it was
// cleared, which made small sizes impossible to type on Android), and the
// face is applied ~0.5 s after you stop typing instead of re-measuring every
// open terminal on each keystroke.
function TerminalFontSettings({ settings, setSettings }: any) {
  const t = useT();
  const size = clampFontSize(settings.terminalFontSize);
  const family: string = settings.terminalFontFamily || "";

  const [sizeDraft, setSizeDraft] = useState(String(size));
  useEffect(() => setSizeDraft(String(size)), [size]);
  const setSize = (n: number) =>
    setSettings((s: any) => ({ ...s, terminalFontSize: clampFontSize(n) }));

  const [familyDraft, setFamilyDraft] = useState(family);
  useEffect(() => setFamilyDraft(family), [family]);
  const commitTimer = useRef<number | null>(null);
  useEffect(() => () => { if (commitTimer.current) window.clearTimeout(commitTimer.current); }, []);
  const commitFamily = (v: string) => {
    if (commitTimer.current) { window.clearTimeout(commitTimer.current); commitTimer.current = null; }
    const clean = sanitizeFontFamily(v);
    setSettings((s: any) => (s.terminalFontFamily === clean ? s : { ...s, terminalFontFamily: clean }));
  };
  const onFamilyChange = (v: string) => {
    setFamilyDraft(v);
    if (commitTimer.current) window.clearTimeout(commitTimer.current);
    commitTimer.current = window.setTimeout(() => commitFamily(v), 500);
  };

  const listed = useListedFonts();
  const installed = useMemo(
    () => listed === null || listed.has(primaryFontName(familyDraft).toLowerCase()) || isFontAvailable(familyDraft),
    [familyDraft, listed],
  );
  const previewFamily = fontFamilyCss(familyDraft);

  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-6 shadow-xl">
      {/* Font face */}
      <div className="space-y-2">
        <div className="flex justify-between items-center gap-2">
          <label htmlFor="term-font-family" className="text-[12px] font-semibold text-zinc-500">{t("Font")}</label>
          {familyDraft && (
            <button
              type="button"
              onClick={() => { setFamilyDraft(""); commitFamily(""); }}
              className="text-[11px] font-semibold text-zinc-400 hover:text-white transition-colors"
            >
              {t("Use default")}
            </button>
          )}
        </div>
        <FontPicker
          value={familyDraft}
          onChange={onFamilyChange}
          onCommit={commitFamily}
          placeholder={t("Default monospace — pick from the list or type a font name")}
        />
        {!installed && (
          <p className="text-[11.5px] text-amber-400/90">
            {t("\"{name}\" doesn't seem to be installed on this device, so the default font is used instead.", { name: primaryFontName(familyDraft) })}
          </p>
        )}
        <p className="text-[11.5px] text-zinc-500 leading-relaxed">
          {t("Built-in fonts ship with the app and work on every device. Any font installed on this device works too, including Nerd Fonts for starship / powerline prompts.")}
        </p>
      </div>

      {/* Font size */}
      <div className="space-y-3 pt-5 border-t border-white/5">
        <div className="flex justify-between items-center gap-3">
          <label htmlFor="term-font-size" className="text-[12px] font-semibold text-zinc-500">{t("Font size (px)")}</label>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              aria-label={t("Smaller font")}
              onClick={() => setSize(size - 1)}
              disabled={size <= MIN_FONT_SIZE}
              className="w-8 h-8 flex items-center justify-center bg-black border border-white/10 rounded-lg text-zinc-300 hover:text-white hover:border-primary/40 disabled:opacity-30 transition-colors"
            >
              <Minus size={14} />
            </button>
            <input
              id="term-font-size"
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              value={sizeDraft}
              onChange={(e) => {
                const v = e.target.value.replace(/[^0-9]/g, "").slice(0, 2);
                setSizeDraft(v);
                const n = parseInt(v, 10);
                if (n >= MIN_FONT_SIZE) setSize(n);
              }}
              onBlur={() => setSizeDraft(String(size))}
              className="w-14 h-8 bg-black border border-white/10 rounded-lg px-2 text-[12px] font-bold text-white focus:border-primary/50 outline-none text-center"
            />
            <button
              type="button"
              aria-label={t("Larger font")}
              onClick={() => setSize(size + 1)}
              disabled={size >= MAX_FONT_SIZE}
              className="w-8 h-8 flex items-center justify-center bg-black border border-white/10 rounded-lg text-zinc-300 hover:text-white hover:border-primary/40 disabled:opacity-30 transition-colors"
            >
              <Plus size={14} />
            </button>
          </div>
        </div>
        <input
          type="range"
          aria-label={t("Font size")}
          min={MIN_FONT_SIZE}
          max={SLIDER_MAX}
          value={Math.min(size, SLIDER_MAX)}
          onChange={(e) => setSize(parseInt(e.target.value, 10))}
          className="w-full accent-primary"
        />
        <p className="text-[11.5px] text-zinc-500">{t("Any size from {min} to {max} — type it in or use the − / + buttons.", { min: MIN_FONT_SIZE, max: MAX_FONT_SIZE })}</p>
      </div>

      {/* Live preview */}
      <div className="rounded-xl bg-shade-09090b border border-white/5 px-3 py-2.5 overflow-x-auto custom-scrollbar">
        <pre
          className="m-0 whitespace-pre text-shade-e4e4e7 leading-snug"
          style={{ fontFamily: previewFamily, fontSize: Math.min(size, 28) }}
        >
          <span className="text-primary">user@server</span>:~$ ls -la{"\n"}0O 1lI | {"{}"} [] =&gt; ✓
        </pre>
      </div>
    </div>
  );
}

// A few lines of `ls -l` in a scheme's colours, to pick one by.
function SchemePreview({ scheme, boldBright }: { scheme: TerminalScheme; boldBright: boolean }) {
  const t = scheme.theme;
  // The default scheme leaves the ANSI colours to xterm; these are xterm's.
  const c = (k: keyof typeof XTERM_ANSI) => (t as Record<string, string | undefined>)[k] ?? XTERM_ANSI[k];
  // Bold text, in the bright colour when the terminal draws it that way.
  const b = (k: "red" | "green" | "blue" | "cyan") => ({
    color: c(boldBright ? (`bright${k[0].toUpperCase()}${k.slice(1)}` as keyof typeof XTERM_ANSI) : k),
    fontWeight: 700,
  });
  const fg = t.foreground ?? "#e4e4e7";
  return (
    <div
      aria-hidden="true"
      className="rounded-lg border border-white/10 px-3 py-2 font-mono text-[11px] leading-[1.45] overflow-hidden whitespace-pre"
      style={{ background: t.background, color: fg }}
    >
      {/* Short lines: they fit a phone's width too. */}
      <div><span style={b("green")}>user@server</span>:<span style={b("blue")}>~</span>$ ls -lh</div>
      <div>drwxr-xr-x 4.0K <span style={b("blue")}>projects</span></div>
      <div>-rwxr-xr-x  812 <span style={b("green")}>deploy.sh</span></div>
      <div>lrwxrwxrwx   11 <span style={b("cyan")}>logs</span> -&gt; /var/log</div>
      <div>-rw-r--r-- 2.1M <span style={b("red")}>backup.tar.gz</span></div>
      <div><span style={{ color: c("yellow") }}>warning:</span> <span style={{ color: c("magenta") }}>3</span> files changed <span style={{ color: c("brightBlack") }}># comment</span></div>
    </div>
  );
}

// Terminal colours (util/terminalTheme): a scheme, bold in bright colours,
// "keep text readable", and a scheme of the user's own pasted as Windows
// Terminal JSON.
function TerminalColoursSetting({ settings, setSettings }: any) {
  const t = useT();
  const custom = useMemo(() => {
    if (!settings.terminalCustomScheme) return null;
    try { return parseWindowsTerminalScheme(settings.terminalCustomScheme); } catch { return null; }
  }, [settings.terminalCustomScheme]);
  const schemes = custom ? [...SCHEMES, custom] : SCHEMES;
  const current = schemes.find((s) => s.id === settings.terminalTheme) ?? SCHEMES[0];
  const [importing, setImporting] = useState(false);
  const [pasted, setPasted] = useState("");
  const [importError, setImportError] = useState<string | null>(null);
  const useImported = () => {
    try {
      if (pasted.length > 20000) throw new Error(t("That's too long for one colour scheme."));
      const s = parseWindowsTerminalScheme(pasted);
      setSettings((prev: any) => ({ ...prev, terminalCustomScheme: schemeToWindowsTerminalJson(s), terminalTheme: CUSTOM_THEME_ID }));
      setImporting(false);
      setPasted("");
      setImportError(null);
    } catch (e: any) {
      setImportError(e?.message ?? String(e));
    }
  };
  const removeCustom = () =>
    setSettings((prev: any) => ({
      ...prev,
      terminalCustomScheme: "",
      terminalTheme: prev.terminalTheme === CUSTOM_THEME_ID ? DEFAULT_THEME_ID : prev.terminalTheme,
    }));
  const swatch = (s: TerminalScheme) => {
    const th = s.theme as Record<string, string | undefined>;
    const dots = ["red", "green", "yellow", "blue", "magenta", "cyan"].map((k) => th[k] ?? XTERM_ANSI[k as keyof typeof XTERM_ANSI]);
    const on = s.id === current.id;
    return (
      <button
        key={s.id}
        type="button"
        role="radio"
        aria-checked={on}
        onClick={() => setSettings((prev: any) => ({ ...prev, terminalTheme: s.id }))}
        className={`flex flex-col items-stretch gap-1.5 min-w-0 rounded-lg border p-1.5 text-left transition-colors ${on ? "border-primary/60 bg-primary/10" : "border-white/10 hover:border-white/25"}`}
      >
        {/* The colours on the scheme's background, the name under them: two
            to a row fit a phone without cutting names short. */}
        <span className="flex items-center justify-center gap-[3px] rounded h-5" style={{ background: th.background }}>
          {dots.map((d, i) => <span key={i} className="w-1.5 h-1.5 rounded-full" style={{ background: d }} />)}
        </span>
        <span className={`truncate px-0.5 text-[12px] ${on ? "text-white font-semibold" : "text-zinc-300"}`}>{s.name}</span>
      </button>
    );
  };
  const toggle = (key: "terminalBoldBright" | "terminalMinContrast", label: string, text: string) => (
    <div className="flex items-center justify-between gap-4">
      <div className="min-w-0">
        <div className="text-[12.5px] font-semibold text-zinc-100">{label}</div>
        <p className="text-[11.5px] text-zinc-500 leading-relaxed mt-0.5">{text}</p>
      </div>
      <button
        role="switch"
        aria-checked={!!settings[key]}
        aria-label={label}
        onClick={() => setSettings((s: any) => ({ ...s, [key]: !s[key] }))}
        className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${settings[key] ? "bg-primary" : "bg-zinc-700"}`}
      >
        <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${settings[key] ? "left-[22px]" : "left-0.5"}`} />
      </button>
    </div>
  );
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
      <div className="text-[12px] font-semibold text-zinc-500">{t("Colours")}</div>
      <div role="radiogroup" aria-label={t("Colour scheme")} className="grid grid-cols-2 gap-2">
        {schemes.map(swatch)}
      </div>
      <SchemePreview scheme={current} boldBright={settings.terminalBoldBright !== false} />
      {toggle("terminalBoldBright", t("Bold text in bright colours"),
        t("Bold text in one of the first eight colours uses its bright version, as most terminals do."))}
      {toggle("terminalMinContrast", t("Keep text readable"),
        t("Text a program colours too close to the background, like dark blue on black, is drawn lighter or darker so it can be read."))}
      <div className="space-y-2">
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => { setImporting((v) => !v); setImportError(null); }}
            aria-expanded={importing}
            className="px-3 py-1.5 rounded-lg border border-white/10 text-[12px] text-zinc-200 hover:border-primary/40 hover:text-white"
          >
            {custom ? t("Replace my scheme…") : t("Use my own scheme…")}
          </button>
          {custom && (
            <button
              type="button"
              onClick={removeCustom}
              className="px-3 py-1.5 rounded-lg border border-white/10 text-[12px] text-zinc-400 hover:border-rose-400/40 hover:text-rose-300"
            >
              {t("Remove {name}", { name: custom.name })}
            </button>
          )}
        </div>
        {importing && (
          <div className="space-y-2">
            <p className="text-[11.5px] text-zinc-500 leading-relaxed">
              {t("Paste a Windows Terminal colour scheme (JSON with name, background, foreground and the 16 colours from black to brightWhite). Sites that collect terminal schemes offer this format.")}
            </p>
            <textarea
              value={pasted}
              onChange={(e) => { setPasted(e.target.value); setImportError(null); }}
              rows={6}
              spellCheck={false}
              aria-label={t("Windows Terminal colour scheme")}
              placeholder={'{\n  "name": "My scheme",\n  "background": "#1e1e2e",\n  "foreground": "#cdd6f4",\n  …\n}'}
              className="w-full bg-black border border-white/10 rounded-lg px-2 py-1.5 text-[11px] font-mono text-zinc-200 focus:border-primary/50 outline-none"
            />
            {importError && <p role="alert" className="text-[11.5px] text-rose-300">{importError}</p>}
            <button
              type="button"
              onClick={useImported}
              disabled={!pasted.trim()}
              className="px-3 py-1.5 rounded-lg bg-primary/20 border border-primary/40 text-[12px] text-white disabled:opacity-40"
            >
              {t("Use it")}
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

// Lines each terminal keeps to scroll back through (util/terminalScrollback).
// A typed number applies on Enter or when the field loses focus: applied on
// each keystroke, typing 25000 would pass through 2 and clamp to the minimum.
const SCROLLBACK_STEP = 1000;
const groupDigits = (n: number) => String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",");

function TerminalScrollbackSetting({ settings, setSettings }: any) {
  const t = useT();
  const lines = clampScrollback(settings.terminalScrollback);
  const [draft, setDraft] = useState(String(lines));
  useEffect(() => setDraft(String(lines)), [lines]);
  const set = (n: number) =>
    setSettings((s: any) => ({ ...s, terminalScrollback: clampScrollback(n) }));
  const commit = () => {
    const n = parseInt(draft, 10);
    const next = Number.isFinite(n) ? clampScrollback(n) : lines;
    setDraft(String(next));
    if (next !== lines) set(next);
  };
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-3 shadow-xl">
      <div className="flex justify-between items-center gap-3">
        <label htmlFor="term-scrollback" className="text-[12px] font-semibold text-zinc-500">{t("Scrollback (lines)")}</label>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            aria-label={t("Fewer scrollback lines")}
            onClick={() => set(lines - SCROLLBACK_STEP)}
            disabled={lines <= MIN_SCROLLBACK}
            className="w-8 h-8 flex items-center justify-center bg-black border border-white/10 rounded-lg text-zinc-300 hover:text-white hover:border-primary/40 disabled:opacity-30 transition-colors"
          >
            <Minus size={14} />
          </button>
          <input
            id="term-scrollback"
            type="text"
            inputMode="numeric"
            pattern="[0-9]*"
            value={draft}
            onChange={(e) => setDraft(e.target.value.replace(/[^0-9]/g, "").slice(0, 5))}
            onBlur={commit}
            onKeyDown={(e) => { if (e.key === "Enter") commit(); }}
            className="w-20 h-8 bg-black border border-white/10 rounded-lg px-2 text-[12px] font-bold text-white focus:border-primary/50 outline-none text-center"
          />
          <button
            type="button"
            aria-label={t("More scrollback lines")}
            onClick={() => set(lines + SCROLLBACK_STEP)}
            disabled={lines >= MAX_SCROLLBACK}
            className="w-8 h-8 flex items-center justify-center bg-black border border-white/10 rounded-lg text-zinc-300 hover:text-white hover:border-primary/40 disabled:opacity-30 transition-colors"
          >
            <Plus size={14} />
          </button>
        </div>
      </div>
      <p className="text-[11.5px] text-zinc-500 leading-relaxed">
        {t("How many lines each terminal keeps to scroll back through, from {min} to {max}. More lines take more memory in every open terminal. A change applies to open terminals too; a smaller number drops their oldest lines.", { min: groupDigits(MIN_SCROLLBACK), max: groupDigits(MAX_SCROLLBACK) })}
      </p>
    </div>
  );
}

// What the Shell button in a session's toolbar pushes, and which servers show
// it. Both are this device's own (see util/shellSync.ts): the files are this
// machine's, so neither is in the vault. Shell-agnostic on purpose: a plain
// local/remote list, for whatever shell the user runs.
function ShellConfigSyncSettings({ servers }: { servers: any[] }) {
  const t = useT();
  const [pairs, setPairs] = useState<ShellSyncPair[]>(() => readShellSyncPairs());
  const [chosen, setChosen] = useState<string[]>(() => readShellSyncServers());

  const persist = (next: ShellSyncPair[]) => {
    setPairs(next);
    writeShellSyncPairs(next);
  };
  const toggle = (uuid: string, on: boolean) => {
    setShellSyncServer(uuid, on);
    setChosen(readShellSyncServers());
  };
  // Saved servers (a quick connect has no sync id), by name.
  const choices = servers
    .filter((s) => typeof s.uuid === "string" && s.uuid)
    .sort((a, b) => String(a.name).localeCompare(String(b.name)));

  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl space-y-4">
      <div>
        <div className="text-sm font-semibold text-zinc-100">{t("Shell config sync")}</div>
        <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
          {t("Files and folders from this computer for the Shell button in a session's toolbar to push to that server: your shell config, theme, plugins. The place on the server is below its home folder, so one list works whatever the user name. You see what would change before anything is sent, and a file it replaces is kept in ~/.submarine-trash on the server. Keys, credentials, command history and .git folders are never pushed.")}
        </p>
      </div>

      <div className="space-y-2">
        {pairs.map((pair, i) => {
          const problem = localPathProblem(pair.local) ?? remotePathProblem(pair.remote);
          return (
            <div key={i} className="space-y-1">
              <div className="flex items-center gap-2">
                <input
                  type="text"
                  value={pair.local}
                  onChange={(e) => persist(pairs.map((p, idx) => idx === i ? { ...p, local: e.target.value } : p))}
                  placeholder="~/.zshrc"
                  aria-label={t("File or folder on this computer")}
                  spellCheck={false}
                  className="flex-1 min-w-0 bg-black/30 border border-white/10 rounded-lg px-3 py-2 text-sm text-zinc-200 placeholder:text-zinc-600 focus:outline-none focus:border-primary/50"
                />
                <ArrowRight size={14} className="text-zinc-600 shrink-0" />
                <input
                  type="text"
                  value={pair.remote}
                  onChange={(e) => persist(pairs.map((p, idx) => idx === i ? { ...p, remote: e.target.value } : p))}
                  placeholder=".zshrc"
                  aria-label={t("Place on the server, below its home folder")}
                  spellCheck={false}
                  className="flex-1 min-w-0 bg-black/30 border border-white/10 rounded-lg px-3 py-2 text-sm text-zinc-200 placeholder:text-zinc-600 focus:outline-none focus:border-primary/50"
                />
                <button
                  onClick={() => persist(pairs.filter((_, idx) => idx !== i))}
                  aria-label={t("Remove pair")}
                  title={t("Remove pair")}
                  className="shrink-0 p-2 rounded-lg text-zinc-500 hover:bg-white/10 hover:text-rose-400 transition-colors"
                >
                  <X size={14} />
                </button>
              </div>
              {problem && <p className="text-[11px] text-amber-300 pl-1">{problem}</p>}
            </div>
          );
        })}
        {pairs.length === 0 && (
          <p className="text-[12px] text-zinc-500 italic">{t("Nothing to push yet.")}</p>
        )}
      </div>

      <button
        onClick={() => persist([...pairs, { local: "", remote: "" }])}
        className="flex items-center gap-1.5 text-xs font-semibold text-primary hover:text-primary/80 transition-colors"
      >
        <Plus size={14} /> {t("Add pair")}
      </button>

      <div className="pt-4 border-t border-white/5">
        <div className="text-[12px] font-semibold text-zinc-200">{t("Push to")}</div>
        <p className="text-[12px] text-zinc-500 mt-0.5">
          {t("The servers that show the Shell button. Only this device keeps the choice.")}
        </p>
        {choices.length === 0 ? (
          <p className="text-[12px] text-zinc-500 italic mt-2">{t("No saved servers yet.")}</p>
        ) : (
          <div className="mt-2 max-h-56 overflow-y-auto custom-scrollbar space-y-0.5 pr-1">
            {choices.map((s) => (
              <label key={s.uuid} className="flex items-center gap-2.5 px-2 py-1.5 rounded-lg hover:bg-white/[0.03] cursor-pointer">
                <input
                  type="checkbox"
                  checked={chosen.includes(s.uuid)}
                  onChange={(e) => toggle(s.uuid, e.target.checked)}
                  className="accent-primary w-4 h-4 shrink-0"
                />
                <span className="text-[13px] text-zinc-200 truncate">{s.name}</span>
                <span className="text-[11px] text-zinc-500 truncate">{s.host}</span>
              </label>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

// Settings → Language (src/i18n): the system's language when the app has it,
// English otherwise, or a fixed choice. Per device, like the rest here. Below
// it, a word to native speakers: the translations were made with AI. "Suggest
// a fix" opens Send feedback with the language on the message's first line;
// a GitHub issue, titled with the language, is the other way.
function LanguageSetting() {
  const t = useT();
  const lang = useLanguage();
  const sys = LANGUAGES.find((l) => l.id === systemLanguage());
  const [linkError, setLinkError] = useState("");
  const suggest = () => {
    const name = LANGUAGES.find((l) => l.id === lang)?.name ?? lang;
    openFeedback({ prefill: `${t("Language")}: ${name} (${lang})\n\n` });
  };
  const githubIssue = () => {
    setLinkError("");
    invoke("open_external_url", { url: translationIssueUrl(lang) })
      .catch((e) => setLinkError(t("Couldn't open the link: {error}", { error: String(e) })));
  };
  return (
    <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 shadow-xl">
      <div className="flex items-center justify-between gap-4">
        <div className="min-w-0">
          <div className="text-sm font-semibold text-zinc-100">{t("Language")}</div>
          <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
            {t("The app's own text. Messages from a server, and from the connection, stay as they are.")}
          </p>
        </div>
        <select
          aria-label={t("Language")}
          value={languageSetting()}
          onChange={(e) => setLanguageSetting(e.target.value as any)}
          className="shrink-0 bg-black border border-white/10 rounded-lg px-2 py-1.5 text-[12px] text-zinc-200 focus:border-primary/50 outline-none"
        >
          <option value="system">{t("Same as the system ({name})", { name: sys?.name ?? "English" })}</option>
          {LANGUAGES.map((l) => <option key={l.id} value={l.id}>{l.name}</option>)}
        </select>
      </div>
      <div className="mt-4 pt-4 border-t border-white/5 flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <p className="min-w-0 flex-1 basis-64 text-[12px] text-zinc-400 leading-relaxed">
          {t("The translations were made with AI. If you see a wrong word, or know a better one in your language, please tell us.")}
        </p>
        <div className="shrink-0 flex flex-wrap items-center gap-x-3 gap-y-1">
          <button
            type="button"
            onClick={suggest}
            className="inline-flex items-center gap-1.5 min-h-[40px] sm:min-h-0 px-3 py-1.5 rounded-lg border border-white/10 bg-white/5 text-[12px] text-zinc-200 hover:bg-white/10 hover:text-white transition-colors"
          >
            <MessageSquare size={12} aria-hidden="true" />
            {t("Suggest a fix")}
          </button>
          <button
            type="button"
            onClick={githubIssue}
            className="inline-flex items-center gap-1 min-h-[40px] sm:min-h-0 text-[11.5px] text-zinc-500 hover:text-zinc-200 transition-colors"
          >
            <ExternalLink size={11} aria-hidden="true" />
            {t("or open a GitHub issue")}
          </button>
        </div>
        {linkError && <p role="alert" className="basis-full text-[11px] text-red-300">{linkError}</p>}
      </div>
    </div>
  );
}

const SettingsPanel = ({ settings, setSettings, onOpenLogs, onOpenAiChats, onOpenAgents, onSyncProxySaved, servers = [] }: any) => {
  const t = useT();
  const narrow = useIsNarrow();
  const accentColors = [
    { name: tk('Light blue'), value: '#60a5fa' },
    { name: tk('Sky'), value: '#38bdf8' },
    { name: tk('Cyan'), value: '#22d3ee' },
    { name: tk('Indigo'), value: '#818cf8' },
    { name: tk('Emerald'), value: '#10b981' },
    { name: tk('Rose'), value: '#f43f5e' },
  ];

  const bgColors = [
    { name: tk('Onyx'), value: '#050505' },
    { name: tk('Charcoal'), value: '#0a0a0c' },
    { name: tk('Slate'), value: '#0f172a' },
    { name: tk('Nord'), value: '#2e3440' },
    { name: tk('Dark gray'), value: '#1a1a1a' },
    { name: tk('Deep Space'), value: '#0d0d10' },
    // A light background turns the whole interface light (util/appTheme).
    { name: tk('Snow'), value: '#fafafa' },
    { name: tk('Paper'), value: '#f5f5f4' },
    { name: tk('Silver'), value: '#e4e4e7' },
  ];

  // Read-only storage summary from the backend: where data lives and whether
  // a `submarine-data` folder next to the exe (portable mode) is in use.
  const [storage, setStorage] = useState<StorageInfo | null>(null);
  useEffect(() => {
    invoke<StorageInfo>("get_storage_info").then(setStorage).catch(() => setStorage(null));
  }, []);
  // Updates: only in builds that look for them on GitHub (not the stores',
  // not Flatpak: about::app_info).
  const [updatesOn, setUpdatesOn] = useState(false);
  useEffect(() => {
    invoke<{ updates: boolean }>("app_info").then((i) => setUpdatesOn(!!i.updates)).catch(() => setUpdatesOn(false));
  }, []);

  return (
    <div className="flex-1 p-4 sm:p-10 overflow-y-auto custom-scrollbar animate-in">
      <header className="mb-6 sm:mb-10">
        <h2 className="text-xl sm:text-2xl font-bold text-white tracking-tight flex items-center gap-3">
          <Settings size={24} className="text-primary" /> {t("Settings")}
        </h2>
        <p className="text-[13px] text-zinc-400 mt-2">
          {t("Tweak how Submarine looks and feels.")}
          {' '}
          <span className="text-zinc-500 italic">{t("Per-device — preferences live in this machine's local storage and don't sync with your cloud profile.")}</span>
        </p>
      </header>

      {/* Columns rather than a grid: the sections are very different heights, and
          a 2-col grid rows them up so a short card leaves a tall empty gap beside
          it. Column flow packs them, and break-inside-avoid keeps a card whole. */}
      <div className="columns-1 md:columns-2 gap-4 sm:gap-8">
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <LanguageSetting />
        </section>

        {/* Appearance Section */}
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <Palette size={14} /> {t("UI customization")}
          </div>

          <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-8 shadow-xl">
            {/* Accent Color */}
            <div className="space-y-4">
              <div className="flex justify-between items-center">
                <label className="text-[12px] font-semibold text-zinc-500">{t("Primary accent color")}</label>
                <div className="flex items-center gap-2">
                  <input 
                    type="color" 
                    value={settings.primaryColor} 
                    onChange={(e) => setSettings({ ...settings, primaryColor: e.target.value })}
                    className="w-6 h-6 rounded-md bg-transparent cursor-pointer border-none p-0"
                  />
                  <input 
                    type="text" 
                    value={settings.primaryColor} 
                    onChange={(e) => setSettings({ ...settings, primaryColor: e.target.value })}
                    className="w-20 h-6 bg-black border border-white/10 rounded px-1.5 text-[10px] font-mono text-zinc-400 focus:border-primary/50 outline-none"
                  />
                </div>
              </div>
              <div className="grid grid-cols-6 gap-3">
                {accentColors.map(c => (
                  <button
                    key={c.value}
                    onClick={() => setSettings({ ...settings, primaryColor: c.value })}
                    className={`w-full aspect-square rounded-xl border-2 transition-all ${settings.primaryColor === c.value ? 'border-white scale-110 shadow-lg' : 'border-transparent hover:scale-105'}`}
                    style={{ backgroundColor: c.value }}
                    title={t(c.name)}
                  />
                ))}
              </div>
            </div>

            {/* Background Theme */}
            <div className="space-y-4 pt-6 border-t border-white/5">
              <div className="flex justify-between items-center">
                <label className="text-[12px] font-semibold text-zinc-500">{t("Background theme")}</label>
                <div className="flex items-center gap-2">
                  <input 
                    type="color" 
                    value={settings.backgroundColor} 
                    onChange={(e) => setSettings({ ...settings, backgroundColor: e.target.value })}
                    className="w-6 h-6 rounded-md bg-transparent cursor-pointer border-none p-0"
                  />
                  <input 
                    type="text" 
                    value={settings.backgroundColor} 
                    onChange={(e) => setSettings({ ...settings, backgroundColor: e.target.value })}
                    className="w-20 h-6 bg-black border border-white/10 rounded px-1.5 text-[10px] font-mono text-zinc-400 focus:border-primary/50 outline-none"
                  />
                </div>
              </div>
              <div className="grid grid-cols-6 gap-3">
                {bgColors.map(c => (
                  <button
                    key={c.value}
                    onClick={() => setSettings({ ...settings, backgroundColor: c.value })}
                    className={`w-full aspect-square rounded-xl border-2 transition-all ${settings.backgroundColor === c.value ? 'border-white scale-110 shadow-lg' : 'border-white/10 hover:scale-105'}`}
                    style={{ backgroundColor: c.value }}
                    title={t(c.name)}
                  />
                ))}
              </div>
            </div>

            <InterfaceFontSetting settings={settings} setSettings={setSettings} />
          </div>
        </section>

        {/* Terminal Section */}
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <Settings size={14} /> {t("Terminal configuration")}
          </div>

          <TerminalFontSettings settings={settings} setSettings={setSettings} />

          <TerminalColoursSetting settings={settings} setSettings={setSettings} />

          <TerminalScrollbackSetting settings={settings} setSettings={setSettings} />

          <ProgramTitlesSetting settings={settings} setSettings={setSettings} />

          <CloseOnExitSetting settings={settings} setSettings={setSettings} />

          {/* Not on an iPhone or iPad: the app can't write its clipboard without a tap. */}
          {!IS_IOS && <ServerCopySetting settings={settings} setSettings={setSettings} />}

          <DefaultShellSetting settings={settings} setSettings={setSettings} />

          {!IS_MOBILE && <SessionLogSettings />}
          
          <ShellConfigSyncSettings servers={servers} />
        </section>

        {/* Not on a phone, which has no keyboard for them. A tablet may. */}
        {!(IS_MOBILE && narrow) && <ShortcutSettings />}

        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <RefreshCw size={14} /> {t("Connections")}
          </div>

          <SessionKeepSettings settings={settings} setSettings={setSettings} />
          <RecentServersSetting settings={settings} setSettings={setSettings} />
          {IS_WINDOWS && <ThisPcSetting settings={settings} setSettings={setSettings} />}
        </section>

        {/* Not on a phone or tablet, which has no ssh-agent or ~/.ssh/config to use. */}
        {!IS_MOBILE && (
          <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
            <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
              <KeyRound size={14} /> {t("Authentication")}
            </div>

            <SshAgentSetting settings={settings} setSettings={setSettings} />
            <SshConfigSetting settings={settings} setSettings={setSettings} />
          </section>
        )}

        <AiSettings servers={servers} onOpenChats={onOpenAiChats} />

        {/* Agents on this computer reach servers through Submarine: desktop only. */}
        {!IS_MOBILE && <AgentSettings onOpenPanel={onOpenAgents} />}

        {IS_ANDROID && (
          <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
            <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
              <EyeOff size={14} /> {t("Privacy")}
            </div>

            <SecureScreenSetting />
          </section>
        )}

        {/* Activity Section — moved out of the sidebar so the top-level
            navigation stays focused on primary workflows. Logs are diagnostic
            only; keeping them one click deep here cleans up the sidebar on
            mobile (six icons → five) without burying the data. */}
        {onOpenLogs && (
          <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
            <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
              <List size={14} /> {t("Activity log")}
            </div>

            <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
              <p className="text-sm text-zinc-400 leading-relaxed">
                {t("Diagnostic timeline of what the app has been doing this session. Useful for confirming a connection actually failed or watching a transfer's progress in retrospect.")}
              </p>
              <button
                onClick={onOpenLogs}
                className="px-4 h-9 bg-primary/10 border border-primary/30 text-primary rounded-xl text-xs font-semibold hover:bg-primary hover:text-zinc-950 transition-all w-full flex items-center justify-center gap-2"
              >
                <List size={14} /> {t("View activity log")}
              </button>
            </div>
          </section>
        )}

        {/* Help & feedback: a message to the developer (components/Feedback.tsx). */}
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <MessageSquare size={14} /> {t("Help & feedback")}
          </div>
          <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
            <p className="text-sm text-zinc-400 leading-relaxed">
              {t("Found a problem, have an idea, or know a better word for a translation? Send a message to the developer. Only what you type is sent.")}
            </p>
            <button
              type="button"
              onClick={() => openFeedback()}
              className="px-4 min-h-[40px] h-10 sm:h-9 sm:min-h-0 bg-primary/10 border border-primary/30 text-primary rounded-xl text-xs font-semibold hover:bg-primary hover:text-zinc-950 transition-all w-full flex items-center justify-center gap-2"
            >
              <MessageSquare size={14} /> {t("Send feedback")}
            </button>
          </div>
        </section>

        {/* Cloud Section */}
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <Cloud size={14} /> {t("Cloud sync")}
          </div>

          <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
            <div className="flex items-center justify-between gap-4">
              <div className="min-w-0">
                <div className="text-sm font-semibold text-zinc-100">{t("Auto-sync")}</div>
                <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
                  {t("Keep open profiles synced in the background — shortly after you make a change, when you return to the window, and every few minutes to pull in others' edits on shared profiles. Turn off to sync only with the manual button.")}
                </p>
              </div>
              <button
                role="switch"
                aria-label={t("Auto-sync")}
                aria-checked={settings.autoSync !== false}
                onClick={() => setSettings((s: any) => ({ ...s, autoSync: !(s.autoSync !== false) }))}
                className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${settings.autoSync !== false ? 'bg-primary' : 'bg-zinc-700'}`}
              >
                <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${settings.autoSync !== false ? 'left-[22px]' : 'left-0.5'}`} />
              </button>
            </div>

            <div className="border-t border-white/5 pt-4">
              <SyncProxySetting onSaved={onSyncProxySaved} />
            </div>

            {settings.autoSync !== false && (
              <div className="border-t border-white/5 pt-4 text-[12px] text-zinc-400">
                {tx("Currently checking every {interval}. Change it on the Profile tab, next to Sync now.", {
                  interval: <span className="text-zinc-100 font-semibold">{t("{count} min", { count: settings.syncIntervalMin ?? 5 })}</span>,
                })}
              </div>
            )}
          </div>
        </section>

        {/* Updates Section */}
        {updatesOn && (
          <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
            <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
              <ArrowUpCircle size={14} /> {t("Updates")}
            </div>

            <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
              <div className="flex items-center justify-between gap-4">
                <div className="min-w-0">
                  <div className="text-sm font-semibold text-zinc-100">{t("Tell me about beta versions")}</div>
                  <p className="text-[12px] text-zinc-400 leading-relaxed mt-1">
                    {t("Betas are test builds of the next version and may still have rough edges. With this on, the notice on the profile list also tells you about them.")}
                  </p>
                </div>
                <button
                  role="switch"
                  aria-label={t("Tell me about beta versions")}
                  aria-checked={!!settings.updateBeta}
                  onClick={() => setSettings((s: any) => ({ ...s, updateBeta: !s.updateBeta }))}
                  className={`relative shrink-0 w-11 h-6 rounded-full transition-colors ${settings.updateBeta ? 'bg-primary' : 'bg-zinc-700'}`}
                >
                  <span className={`absolute top-0.5 h-5 w-5 rounded-full bg-knob transition-all ${settings.updateBeta ? 'left-[22px]' : 'left-0.5'}`} />
                </button>
              </div>
            </div>
          </section>
        )}

        {/* Maintenance Section */}
        <section className="break-inside-avoid space-y-3 mb-4 sm:mb-8">
          <div className="flex items-center gap-2 text-zinc-400 font-semibold text-xs">
            <RefreshCw size={14} /> {t("Maintenance")}
          </div>

          <div className="bg-shade-121215 border border-white/5 rounded-2xl p-6 space-y-4 shadow-xl">
            {storage && (
              <div className="space-y-1.5 pb-4 border-b border-white/5">
                <div className="flex items-center gap-2">
                  <span className="text-[12px] font-semibold text-zinc-500">{t("Data folder")}</span>
                  {storage.portable && (
                    <span className="px-1.5 py-0.5 rounded-md text-[10px] font-bold uppercase tracking-wider text-primary bg-primary/10 border border-primary/30">
                      {t("Portable")}
                    </span>
                  )}
                </div>
                <CopyValue value={storage.data_dir} className="max-w-full text-zinc-300">
                  <span className="font-mono text-[11.5px] break-all select-text">{storage.data_dir}</span>
                </CopyValue>
                {storage.warning && (
                  <p className="text-[11.5px] text-amber-400/90 leading-relaxed">{storage.warning}</p>
                )}
              </div>
            )}
            <p className="text-sm text-zinc-400 leading-relaxed">
              {t("These preferences are persisted in your local environment. Resetting will revert all UI aesthetics to factory defaults.")}
            </p>
            <button
              onClick={() => {
                if(window.confirm(t("Reset all UI customizations?"))) {
                  setSettings((s: any) => ({ ...s, primaryColor: '#60a5fa', backgroundColor: '#0a0a0c', terminalFontSize: 14, terminalFontFamily: '' }));
                }
              }}
              className="px-4 h-9 bg-zinc-900 border border-white/5 text-zinc-300 rounded-xl text-xs font-semibold hover:bg-white/5 transition-all w-full"
            >
              {t("Reset to defaults")}
            </button>
          </div>
        </section>
      </div>
    </div>
  );
};

export default SettingsPanel;

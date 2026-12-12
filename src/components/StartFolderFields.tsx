import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FolderOpen } from "lucide-react";
import { useT } from "../i18n";
import { IS_MOBILE, IS_WINDOWS } from "../util/platform";

// The server form's start folders (#463): where each side of an SSH or FTP
// server's files opens. The one on the server is synced with it; the one on this
// computer is this device's own (util/startFolders). A phone keeps to the
// server's: its own files have no paths worth typing.

const FIELD = "w-full h-9 bg-shade-1a1a1e rounded-lg px-3 text-[12px] font-mono text-white border border-white/10 outline-none focus:border-primary/50 focus:bg-shade-232328 transition-all shadow-inner placeholder:text-zinc-600";
const AS_TYPED = { spellCheck: false, autoCapitalize: "off", autoCorrect: "off", autoComplete: "off" } as const;

export function StartFolderFields({ onServer, here, setOnServer, setHere }: {
  onServer: string;
  here: string;
  setOnServer: (dir: string) => void;
  setHere: (dir: string) => void;
}) {
  const t = useT();
  const [browseError, setBrowseError] = useState("");
  const browse = async () => {
    setBrowseError("");
    try {
      const picked = await invoke<string | null>("select_local_folder");
      if (picked) setHere(picked);
    } catch (e) {
      setBrowseError(t("Browse failed: {error}", { error: String(e) }));
    }
  };
  return (
    <div className="space-y-2 pt-1" data-start-folders>
      <div>
        <div className="text-[11px] font-bold text-zinc-300">{t("Start folders")}</div>
        <div className="text-[10.5px] text-zinc-500 leading-snug">{t("Where the file panel opens. Leave empty to open the folder you used last.")}</div>
      </div>
      <div className="space-y-1">
        <label htmlFor="start-folder-server" className="text-[11px] font-bold text-zinc-400 ml-1">{t("On the server")}</label>
        <input id="start-folder-server" type="text" {...AS_TYPED} className={FIELD} placeholder="/var/www" value={onServer} onChange={(e) => setOnServer(e.target.value)} />
      </div>
      {!IS_MOBILE && (
        <div className="space-y-1">
          <label htmlFor="start-folder-here" className="text-[11px] font-bold text-zinc-400 ml-1">{t("On this computer")}</label>
          <div className="flex gap-2">
            <input id="start-folder-here" type="text" {...AS_TYPED} className={FIELD} placeholder={IS_WINDOWS ? "D:\\Projects" : "~/projects"} value={here} onChange={(e) => setHere(e.target.value)} />
            <button
              type="button"
              onClick={() => void browse()}
              title={t("Browse for folder")}
              aria-label={t("Browse for folder")}
              className="w-9 h-9 bg-white/5 border border-white/10 rounded-lg text-zinc-300 hover:text-white hover:bg-white/10 transition-all flex items-center justify-center shrink-0"
            >
              <FolderOpen size={14} />
            </button>
          </div>
          {browseError && <p role="alert" className="text-[10.5px] text-rose-300 ml-1 break-words">{browseError}</p>}
          <p className="text-[10px] text-zinc-500 ml-1">{t("The folder on this computer is kept on this device only.")}</p>
        </div>
      )}
    </div>
  );
}

// Where a server's files open (#463). The folder on the server is synced with it
// (`start_dir` on its row); the one on this computer is this device's own, kept
// here by the server's sync id, as a path on one computer means nothing on
// another. With none, a pane opens in the folder it was last in (SftpWorkspace).
const KEY = "submarine-start-folders";

const readAll = (): Record<string, unknown> => {
  try {
    const parsed = JSON.parse(localStorage.getItem(KEY) || "{}");
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
};

/** The server's start folder on this computer, empty for none. */
export function readStartFolderHere(uuid?: string | null): string {
  const kept = uuid ? readAll()[uuid] : undefined;
  return typeof kept === "string" ? kept : "";
}

export function writeStartFolderHere(uuid: string, folder: string): void {
  const all = readAll();
  const kept = folder.trim();
  if (kept) all[uuid] = kept;
  else delete all[uuid];
  try {
    if (Object.keys(all).length) localStorage.setItem(KEY, JSON.stringify(all));
    else localStorage.removeItem(KEY);
  } catch {
    // Best-effort, same as the other per-device prefs.
  }
}

export const forgetStartFolderHere = (uuid: string) => writeStartFolderHere(uuid, "");

/** `~` and `~/www` as a full path, which is what people type for a folder in
 *  their home folder; SFTP and the local listing know no `~`. `home` is only
 *  asked for when the path starts with one. */
export async function expandHome(path: string, home: () => Promise<string>): Promise<string> {
  const tilde = /^~(?:[\\/]+(.*))?$/s.exec(path);
  if (!tilde) return path;
  const base = await home();
  if (!tilde[1]) return base;
  const sep = /^[a-z]:|^\\\\/i.test(base) ? "\\" : "/";
  return /[\\/]$/.test(base) ? base + tilde[1] : base + sep + tilde[1];
}

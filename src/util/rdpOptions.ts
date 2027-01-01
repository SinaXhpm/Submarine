// RDP options (issue #3): how an RDP server's window looks and what it shares
// with the server. This device's own settings (localStorage), kept by the
// server's sync id like shellSync.ts: a window size belongs to this screen,
// and in a shared profile nobody else may switch on sharing this computer's
// files. A server's address is synced, though, so there what is shared stays
// with the address it was chosen for (`sharedFor`). The RDP tab hands them to
// the backend (src-tauri/src/rdp.rs).
import { t, tk } from "../i18n";

export interface RdpOptions {
  /** Where it opens: in this computer's RDP app, or in its Submarine tab (the
   *  built-in client: experimental, built from an IronRDP commit rather than
   *  a release, so only when chosen). The options below are the RDP app's. */
  app: "builtin" | "system";
  fullScreen: boolean;
  /** The window's size when not full screen. */
  width: number;
  height: number;
  /** The full screen covers all of this computer's screens. */
  allMonitors: boolean;
  /** The bar at the top of the full screen (Remote Desktop Connection's). */
  connectionBar: boolean;
  /** The RDP app's colour depth; the built-in client has its own (`colors`). */
  appColors: RdpColors;
  /** Share the clipboard. In the built-in client: text, this device's only
   *  when pasted into the server (see rdpClipboard.ts). */
  clipboard: boolean;
  /** This computer's drives (with Remmina: the home folder). */
  drives: boolean;
  /** The built-in client may log in to this server without NLA. Off: a server
   *  that doesn't do NLA is refused before anything is sent (audit 2, #4). */
  allowNoNla: boolean;
  /** The built-in client's speed and quality (the next four): the defaults are
   *  what it always asked for. Kept equal to `rdp_client::Graphics`. */
  colors: RdpColors;
  /** Which of the server's desktop effects may be drawn (Windows servers act on it). */
  effects: RdpEffects;
  /** How fast the link is said to be; the server may send less detail on a slower one. */
  network: RdpNetwork;
  /** Offer RemoteFX; it is used only if the server has it. */
  remoteFx: boolean;
  /** The desktop's size as a part of the tab's: fewer pixels to send, drawn
   *  larger and softer. The tab asks the server for it (RemoteScreen), at
   *  once while connected. */
  resolution: RdpResolution;
  /** Ask the server to stop sending the picture while the tab is hidden (a
   *  few seconds on), and to send all of it when the tab is back. */
  pauseHidden: boolean;
  /** The built-in client sends the Windows key to the server. Off, it is this
   *  device's alone, as in other RDP apps (#524). Not asked on an Apple
   *  keyboard: its Cmd key always goes (Cmd+V pastes with it). */
  windowsKey: boolean;
  /** Files the built-in client shares with the server: nothing, one folder,
   *  or a whole drive (`sharePath`: the folder, or the drive's `D:\`), read
   *  only or not. Kept equal to `rdp_share::Share`. */
  share: RdpShareKind;
  sharePath: string;
  shareReadOnly: boolean;
  /** The server's address ("host:port", as the backend writes it) all this is
   *  for. In a shared profile, if the server moves, the clipboard, the files
   *  and the login without NLA stay off until the user allows them for the new
   *  address (`rdp::moved`). In a personal profile it follows the server.
   *  Empty until the server first connects. */
  sharedFor: string;
}

export type RdpShareKind = "off" | "folder" | "drive";

export type RdpColors = 32 | 24 | 16;
export type RdpEffects = "standard" | "minimal" | "full";
export type RdpNetwork = "lan" | "broadband" | "slow";
export type RdpResolution = 1 | 0.75 | 0.5;

export const RDP_OPTIONS_KEY = "submarine-rdp-options";

// What Remote Desktop Connection does on its own, files kept private.
export const DEFAULT_RDP_OPTIONS: RdpOptions = {
  app: "system", fullScreen: true, width: 1600, height: 900, allMonitors: false, connectionBar: true, appColors: 32, clipboard: true, drives: false, allowNoNla: false,
  colors: 32, effects: "standard", network: "lan", remoteFx: false, resolution: 1, pauseHidden: true, windowsKey: false,
  share: "off", sharePath: "", shareReadOnly: false, sharedFor: "",
};

/** The choices of what the built-in client shares, as the form lists them; a
 *  drive is a drive letter on Windows (elsewhere a drive is the folder it is
 *  mounted on). */
export function rdpShareChoices(windows: boolean): { value: RdpShareKind; label: string }[] {
  return [
    { value: "off", label: tk("Nothing") },
    { value: "folder", label: tk("A folder") },
    ...(windows ? [{ value: "drive" as const, label: tk("A whole drive") }] : []),
  ];
}

/** What the built-in client is told to share (`rdp_share::Share`), or nothing. */
export function rdpShare(o: RdpOptions): { kind: "folder" | "drive"; path: string; readOnly: boolean } | null {
  return o.share !== "off" && o.sharePath.trim() ? { kind: o.share, path: o.sharePath.trim(), readOnly: o.shareReadOnly } : null;
}

/** The name the server shows a share by (`\\tsclient\<name>`, "<name> on
 *  Submarine" in a Windows server's This PC): the folder's own name or the
 *  drive's letter, letters, digits, `-` and `_` only, at most 32, "Shared"
 *  when nothing is left. Kept equal to `rdp_share::share_name`, which names
 *  the share for real; this one is for the server form, before connecting. */
export function rdpShareName(kind: "folder" | "drive", path: string): string {
  const p = path.trim();
  const raw = kind === "drive" && /^[A-Za-z]:[\\/]?$/.test(p)
    ? p[0].toUpperCase()
    : p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "";
  return [...raw].filter((c) => /^[A-Za-z0-9_-]$/.test(c)).slice(0, 32).join("") || "Shared";
}

/** The choices of the built-in client's speed and quality, as the form lists them. */
export const RDP_COLOR_CHOICES: { value: RdpColors; label: string }[] = [
  { value: 32, label: tk("True colour (32-bit)") },
  { value: 24, label: tk("24-bit") },
  { value: 16, label: tk("High colour (16-bit)") },
];
export const RDP_EFFECT_CHOICES: { value: RdpEffects; label: string }[] = [
  { value: "standard", label: tk("Standard") },
  { value: "minimal", label: tk("Minimal (fastest)") },
  { value: "full", label: tk("Full (all effects)") },
];
export const RDP_NETWORK_CHOICES: { value: RdpNetwork; label: string }[] = [
  { value: "lan", label: tk("Fast (local network)") },
  { value: "broadband", label: tk("Broadband") },
  { value: "slow", label: tk("Slow (mobile, or far away)") },
];

export const RDP_RESOLUTION_CHOICES: { value: RdpResolution; label: string }[] = [
  { value: 1, label: tk("Full (sharpest)") },
  { value: 0.75, label: tk("Three quarters") },
  { value: 0.5, label: tk("Half (least to send)") },
];

/** What the built-in client is told about the picture: only the speed and quality. */
export function rdpGraphics(o: RdpOptions): Pick<RdpOptions, "colors" | "effects" | "network" | "remoteFx"> {
  return { colors: o.colors, effects: o.effects, network: o.network, remoteFx: o.remoteFx };
}

/** Whether a session opened with `used` needs to connect again for `now`:
 *  what the server is told when the session starts (the resolution and the
 *  pause go to a running session at once). */
export function rdpNeedsReconnect(used: RdpOptions, now: RdpOptions): boolean {
  const g = (o: RdpOptions) => JSON.stringify([rdpGraphics(o), o.clipboard, rdpShare(o)]);
  return g(used) !== g(now);
}

/** Speed and quality in one go: the choices each one sets (RemoteFX and the
 *  pause are left as they are: one depends on the server, the other costs
 *  nothing). "Balanced" is the standard. */
export type RdpPreset = "best" | "balanced" | "light";
type PresetChoices = Pick<RdpOptions, "colors" | "effects" | "network" | "resolution">;
export const RDP_PRESETS: { value: RdpPreset; label: string; set: PresetChoices }[] = [
  { value: "best", label: tk("Best picture"), set: { colors: 32, effects: "full", network: "lan", resolution: 1 } },
  { value: "balanced", label: tk("Balanced"), set: { colors: 32, effects: "standard", network: "lan", resolution: 1 } },
  { value: "light", label: tk("Less data"), set: { colors: 16, effects: "minimal", network: "slow", resolution: 0.75 } },
];

/** The preset the choices are, if they are one. */
export function rdpPresetOf(o: RdpOptions): RdpPreset | null {
  const keys = Object.keys(RDP_PRESETS[0].set) as (keyof PresetChoices)[];
  return RDP_PRESETS.find((p) => keys.every((k) => p.set[k] === o[k]))?.value ?? null;
}

/** How the built-in client's refusal of a server without NLA starts: the tab
 *  offers the one-click opt-in for it. Kept equal to `rdp_client::NO_NLA`
 *  (a Rust test checks it). */
export const RDP_NO_NLA_PREFIX = "This server doesn't use NLA";

/** How the backend's refusal to hand a server with a network card chosen
 *  (util/networkCards) to the RDP app starts: the app can't be told which card
 *  to use, so the tab opens it in the built-in client. Kept equal to the start
 *  of `rdp::CARD_OPENS_IN_TAB` (a Rust test checks it). */
export const RDP_CARD_IN_TAB_PREFIX = "This server has a network card chosen";

/** What the tab and the form say about the built-in client. */
export const RDP_BUILTIN_EXPERIMENTAL =
  tk("Experimental: the built-in RDP client is built from an IronRDP commit, not an official IronRDP release, and may be unstable.");

export const RDP_WINDOW_SIZES: [number, number][] = [
  [1280, 720],
  [1366, 768],
  [1600, 900],
  [1920, 1080],
  [2560, 1440],
];

const readAll = (): Record<string, unknown> => {
  try {
    const raw = localStorage.getItem(RDP_OPTIONS_KEY);
    const parsed = raw ? JSON.parse(raw) : null;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
};

/** A server's options on this device; the defaults where none are kept. */
export function readRdpOptions(uuid?: string | null): RdpOptions {
  const kept = uuid ? (readAll()[uuid] as Partial<RdpOptions> | undefined) : undefined;
  const o = { ...DEFAULT_RDP_OPTIONS };
  if (kept && typeof kept === "object") {
    if (kept.app === "builtin" || kept.app === "system") o.app = kept.app;
    if (typeof kept.fullScreen === "boolean") o.fullScreen = kept.fullScreen;
    if (Number.isFinite(kept.width)) o.width = Number(kept.width);
    if (Number.isFinite(kept.height)) o.height = Number(kept.height);
    if (typeof kept.allMonitors === "boolean") o.allMonitors = kept.allMonitors;
    if (typeof kept.connectionBar === "boolean") o.connectionBar = kept.connectionBar;
    if (RDP_COLOR_CHOICES.some((c) => c.value === kept.appColors)) o.appColors = kept.appColors as RdpColors;
    if (typeof kept.clipboard === "boolean") o.clipboard = kept.clipboard;
    if (typeof kept.drives === "boolean") o.drives = kept.drives;
    if (typeof kept.allowNoNla === "boolean") o.allowNoNla = kept.allowNoNla;
    if (RDP_COLOR_CHOICES.some((c) => c.value === kept.colors)) o.colors = kept.colors as RdpColors;
    if (RDP_EFFECT_CHOICES.some((c) => c.value === kept.effects)) o.effects = kept.effects as RdpEffects;
    if (RDP_NETWORK_CHOICES.some((c) => c.value === kept.network)) o.network = kept.network as RdpNetwork;
    if (typeof kept.remoteFx === "boolean") o.remoteFx = kept.remoteFx;
    if (RDP_RESOLUTION_CHOICES.some((c) => c.value === kept.resolution)) o.resolution = kept.resolution as RdpResolution;
    if (typeof kept.pauseHidden === "boolean") o.pauseHidden = kept.pauseHidden;
    if (typeof kept.windowsKey === "boolean") o.windowsKey = kept.windowsKey;
    if (kept.share === "off" || kept.share === "folder" || kept.share === "drive") o.share = kept.share;
    if (typeof kept.sharePath === "string") o.sharePath = kept.sharePath;
    if (typeof kept.shareReadOnly === "boolean") o.shareReadOnly = kept.shareReadOnly;
    if (typeof kept.sharedFor === "string") o.sharedFor = kept.sharedFor;
  }
  return o;
}

export function writeRdpOptions(uuid: string, options: RdpOptions): void {
  const all = readAll();
  all[uuid] = options;
  try {
    localStorage.setItem(RDP_OPTIONS_KEY, JSON.stringify(all));
  } catch {
    // Best-effort, same as the other per-device prefs.
  }
}

/** A server connected, and the backend says `target` is the address its
 *  options are for from now on (`rdp::pins_address`); none when they stay with
 *  the one they have. */
export function pinRdpAddress(uuid: string | null | undefined, target: unknown): void {
  if (!uuid || typeof target !== "string" || !target) return;
  const o = readRdpOptions(uuid);
  if (o.sharedFor !== target) writeRdpOptions(uuid, { ...o, sharedFor: target });
}

export function forgetRdpOptions(uuid: string): void {
  const all = readAll();
  delete all[uuid];
  try {
    localStorage.setItem(RDP_OPTIONS_KEY, JSON.stringify(all));
  } catch {
    // Best-effort, same as the other per-device prefs.
  }
}

/** One line for the RDP tab: "Full screen · clipboard shared · files not shared". */
export function describeRdpOptions(o: RdpOptions): string {
  return [
    !o.fullScreen
      ? t("Window {width}×{height}", { width: o.width, height: o.height })
      : o.allMonitors ? t("Full screen on all monitors") : t("Full screen"),
    ...(o.appColors === 32 ? [] : [t("{bits}-bit colour", { bits: o.appColors })]),
    o.clipboard ? t("clipboard shared") : t("clipboard not shared"),
    o.drives ? t("files shared") : t("files not shared"),
  ].join(" · ");
}

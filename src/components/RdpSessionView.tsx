import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AlertTriangle, ClipboardPaste, ExternalLink, FlaskConical, FolderSymlink, Loader2, MonitorSmartphone, RotateCw, SlidersHorizontal, X } from "lucide-react";
import { AuthPrompts } from "./AuthPrompts";
import RemoteScreen, { type RemoteScreenHandle } from "./RemoteScreen";
import { FilesPanel, LinkMark, LinkPanel, RdpSettingsPanel, ToolPanel, usePauseWhileHidden, type SharedNow } from "./ScreenTabTools";
import { usePageShown } from "../hooks/usePageShown";
import { readUseSshAgent } from "../util/sshAgent";
import { IS_MOBILE, IS_WINDOWS } from "../util/platform";
import { formatBytes, type LinkStats } from "../util/screenLink";
import {
  RDP_BUILTIN_EXPERIMENTAL, RDP_CARD_IN_TAB_PREFIX, RDP_NO_NLA_PREFIX, RDP_PRESETS, describeRdpOptions, pinRdpAddress, rdpGraphics, rdpNeedsReconnect, rdpShare, readRdpOptions, writeRdpOptions,
  type RdpOptions,
} from "../util/rdpOptions";
import { APPLE_KEYS } from "../util/shortcuts";
import { type PasteKeys, ServerCopyWatch, type WatchState, clipboardMark, pasteKeysOf, readLocalClipboard, takeServerCopy } from "../util/rdpClipboard";
import { scancodeFor } from "../util/scancodes";
import { useT, tn, tx } from "../i18n";
import NotConnected from "./NotConnected";
import { useWaitToConnect } from "../hooks/useWaitToConnect";
import { sentenceGap } from "../util/sentences";
import { copyText } from "../util/clipboard";
import { exportSession, isLeaving, markLeaving, takeArrival } from "../util/detach";

// An RDP server's tab (issue #3). By default Submarine opens the system's RDP
// app (through a forward on the node's own loopback address while the node
// has an SSH server); then the tab shows how that went and opens the app
// again on request. Remote Desktop Connection on Windows gets the saved
// password; the other apps ask for it themselves. As this device's
// option, the desktop shows in the tab itself: the experimental built-in
// client (rdp_client.rs), straight or through the node's SSH server, with the
// saved password or one asked for here. A phone has only that one, offered
// in the tab. Either way the tab asks the host-key, certificate and login
// questions.

// `password`: the app got the saved password (Remote Desktop Connection).
type Opened = { app: string; address: string; via: string | null; tracked: boolean; password?: boolean };

// How the built-in client says the server refused the user name or password
// (rdp_client.rs, login_error).
const PASSWORD_REFUSED = /didn't accept the user name or password/;
type LogLine = { msg: string; type: string; time: string };

// Files the user copied on the server (rdp_files.rs, `rdp-files-<id>`), from
// its newest copy: "offered" waits for "Bring them here" (too many bytes to
// come by themselves), "coming" is on its way (`done` bytes so far), "here"
// waits for "Copy them here", and "copied" is on this device's clipboard.
type ServerFiles = { set: number; files: number; bytes: number; state: "offered" | "coming" | "here" | "copied"; done?: number; error?: string };

type Status = "idle" | "connecting" | "connected" | "failed" | "disconnected";

// What the tab takes along to another window (util/detach): the session goes
// on, and the view there starts from this. `waiting`: it was opened without
// connecting, and waits there too.
type MovedRdp = {
  waiting: boolean;
  builtin: boolean;
  status: Status;
  logs: LogLine[];
  opened: Opened | null;
  reason: string;
  appClosed: string[] | null;
  appFailed: string[] | null;
  usedOptions: string;
  shareClipboard: boolean;
  serverCopy: string | null;
  // Whether the user copied on the server last (ServerCopyWatch).
  watch: WatchState | null;
  serverFiles: ServerFiles | null;
  filesFor: { set: number; mark: number | null } | null;
  moved: { was: string; now: string } | null;
  usedOpts: RdpOptions | null;
  shared: SharedNow | null;
  link: LinkStats | null;
};

// `shown`: the tab is on screen (alone, or in a split), not behind another view.
export default function RdpSessionView({ session, displayName, onClose, onStatusChange, isActiveView = false, shown = true, onPromptChange }: any) {
  const t = useT();
  // Came from another window with its session (util/detach): it starts from
  // there instead of connecting.
  const [arrived] = useState(() => takeArrival<MovedRdp>(session.id));
  const adopted = arrived && !arrived.waiting ? arrived : undefined;
  const adoptRef = useRef(adopted);
  // Read once: a tab keeps the way it opened with until it's closed (a phone
  // can switch to the built-in client from the tab).
  const [builtin, setBuiltin] = useState(() => adopted?.builtin ?? readRdpOptions(session.serverUuid).app === "builtin");
  // A tab opened at startup without connecting waits for Connect: the tab
  // shows it as "idle", and the status here is what it would be without it.
  const { waiting, connectNow } = useWaitToConnect(session, !!adopted);
  // "idle" on a phone until the built-in client is chosen: there's no RDP app.
  const [status, setStatus] = useState<Status>(() => adopted?.status ?? (IS_MOBILE && !builtin ? "idle" : "connecting"));
  const [logs, setLogs] = useState<LogLine[]>(() => adopted?.logs ?? []);
  const [opened, setOpened] = useState<Opened | null>(() => adopted?.opened ?? null);
  const [reason, setReason] = useState(() => adopted?.reason ?? "");
  // Set when an RDP window this tab can follow closed: its last words.
  const [appClosed, setAppClosed] = useState<string[] | null>(() => adopted?.appClosed ?? null);
  // Set when an app that hands the file on (macOS `open`, Remmina) failed.
  const [appFailed, setAppFailed] = useState<string[] | null>(() => adopted?.appFailed ?? null);
  const [busy, setBusy] = useState(false);
  // The options the RDP app was last opened with (this device's, read then).
  const [usedOptions, setUsedOptions] = useState(() => adopted?.usedOptions ?? "");

  const canvasRef = useRef<RemoteScreenHandle | null>(null);
  // The built-in client shares the clipboard with the server (this server's
  // option, read when the tab connects).
  const [shareClipboard, setShareClipboard] = useState(() => adopted?.shareClipboard ?? false);
  // Text the user copied on the server that didn't go on this computer's
  // clipboard by itself (the tab wasn't in front, or a webview that wants a
  // click for that): one click does.
  const [serverCopy, setServerCopy] = useState<string | null>(() => adopted?.serverCopy ?? null);
  // Whether the user copied on the server last (see pasteToServer).
  const [watch] = useState(() => new ServerCopyWatch(adopted?.watch));
  const inFront = useRef(false);
  // Files the user copied on the server, and the set that goes on this
  // device's clipboard by itself once here: the one copied with the tab in
  // front, or asked for with "Bring them here". With the clipboard's mark
  // then: it goes there only if nothing else was copied here since.
  const [serverFiles, setServerFiles] = useState<ServerFiles | null>(() => adopted?.serverFiles ?? null);
  const filesFor = useRef<{ set: number; mark: Promise<number | null> } | null>(
    adopted?.filesFor ? { set: adopted.filesFor.set, mark: Promise.resolve(adopted.filesFor.mark) } : null,
  );
  // The server isn't at the address this device's sharing was chosen for: it
  // is off for this connection (`rdp::moved`).
  const [moved, setMoved] = useState<{ was: string; now: string } | null>(() => adopted?.moved ?? null);
  // The built-in client's saved password was refused: the next connect asks for
  // it (with a "Save password" tick) instead of trying it again.
  const askPassword = useRef(false);
  const passwordRetries = useRef(0);
  // Hidden while the desktop shows; open again on request.
  const [showLog, setShowLog] = useState(false);
  // The built-in client's tools: this server's options on this device as its
  // panels change them, the ones the session now open was opened with, what it
  // shares, and how its link is doing.
  const [opts, setOpts] = useState<RdpOptions>(() => readRdpOptions(session.serverUuid));
  const [usedOpts, setUsedOpts] = useState<RdpOptions | null>(() => adopted?.usedOpts ?? null);
  const [shared, setShared] = useState<SharedNow | null>(() => adopted?.shared ?? null);
  const [link, setLink] = useState<LinkStats | null>(() => adopted?.link ?? null);
  const [panel, setPanel] = useState<"link" | "files" | "settings" | null>(null);
  const [drives, setDrives] = useState<string[]>([]);

  const [fingerprintPrompt, setFingerprintPrompt] = useState<any>(null);
  const [kbiPrompt, setKbiPrompt] = useState<any>(null);
  const [kbiValues, setKbiValues] = useState<string[]>([]);
  const fpNonceRef = useRef<string | null>(null);
  const kbiNonceRef = useRef<string | null>(null);
  const kbiFirstInputRef = useRef<HTMLInputElement | null>(null);
  const promptWaiting = !!(fingerprintPrompt || kbiPrompt);

  // What a move to another window takes along, as things are now.
  const nowRef = useRef<() => MovedRdp>(null!);
  nowRef.current = () => ({
    waiting, builtin, status, logs, opened, reason, appClosed, appFailed, usedOptions, shareClipboard, serverCopy,
    watch: null, serverFiles, filesFor: null, moved, usedOpts, shared, link,
  });
  const promptRef = useRef(promptWaiting);
  promptRef.current = promptWaiting;
  // This page shows the desktop (again): it comes over a new channel, whole.
  const reattach = () => {
    const screen = canvasRef.current;
    if (!screen) return Promise.reject(new Error(t("The tab isn't ready yet. Try again.")));
    return invoke("screen_reattach", { sessionId: session.id, frames: screen.newChannel() });
  };
  useEffect(() => exportSession(session.id, {
    blocked: () => {
      const now = nowRef.current();
      if (now.waiting) return null;
      // A refused password is asked for again in a moment (askPassword).
      if (now.status === "connecting" || askPassword.current) return t("This tab is still connecting.");
      if (promptRef.current) return t("Answer the login prompt first.");
      return null;
    },
    freeze: async () => {
      const view = nowRef.current();
      if (view.waiting) return { view, terminals: {} };
      // The desktop's frames wait for the window it goes to. A session that
      // ended meanwhile shows as ended there.
      if (view.builtin && view.status === "connected") await invoke("screen_park", { sessionId: session.id }).catch(() => {});
      const wanted = filesFor.current;
      view.filesFor = wanted ? { set: wanted.set, mark: await wanted.mark } : null;
      view.watch = await watch.save();
      markLeaving([session.id], true);
      return { view, terminals: {} };
    },
    thaw: async () => {
      markLeaving([session.id], false);
      const now = nowRef.current();
      if (now.builtin && now.status === "connected") await reattach().catch(() => {});
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }), [session.id]);

  useEffect(() => { onStatusChange?.(session.id, waiting ? "idle" : status); }, [onStatusChange, session.id, status, waiting]);
  useEffect(() => { onPromptChange?.(session.id, promptWaiting); }, [onPromptChange, session.id, promptWaiting]);
  useEffect(() => () => onPromptChange?.(session.id, false), [onPromptChange, session.id]);
  useEffect(() => {
    if (kbiPrompt && isActiveView) kbiFirstInputRef.current?.focus();
  }, [kbiPrompt, isActiveView]);

  const pushLog = useCallback((p: any) => {
    const time = new Date().toLocaleTimeString();
    setLogs((l) => [...l.slice(-499), { msg: String(p?.msg ?? ""), type: String(p?.type ?? "info"), time }]);
  }, []);

  const connect = useCallback(() => {
    setStatus("connecting");
    setOpened(null);
    setAppClosed(null);
    setAppFailed(null);
    setReason("");
    setMoved(null);
    const failed = (e: unknown) => {
      const why = String(e);
      pushLog({ msg: why, type: "error" });
      setReason(why);
      setStatus("failed");
    };
    if (builtin) {
      const canvas = canvasRef.current;
      if (!canvas) return failed(t("The tab isn't ready yet. Try again."));
      pushLog({ msg: t(RDP_BUILTIN_EXPERIMENTAL), type: "warning" });
      const options = readRdpOptions(session.serverUuid);
      // The panels show what this session has, and the resolution is sized for at once.
      setOpts(options);
      setUsedOpts(options);
      setShared(null);
      setLink(null);
      const { width, height } = canvas.wantedSize(options.resolution);
      invoke("rdp_builtin_open", {
        sessionId: session.id,
        serverId: session.serverId,
        useSshAgent: readUseSshAgent(),
        width,
        height,
        allowNoNla: options.allowNoNla,
        graphics: rdpGraphics(options),
        clipboard: options.clipboard,
        // A phone or tablet shares no files: its backend has no drive to give.
        share: IS_MOBILE ? null : rdpShare(options),
        sharedFor: options.sharedFor,
        askPassword: askPassword.current,
        frames: canvas.newChannel(),
      }).catch(failed);
      setShareClipboard(options.clipboard);
      setServerCopy(null);
      setServerFiles(null);
      filesFor.current = null;
      watch.forget();
      return;
    }
    const options = readRdpOptions(session.serverUuid);
    setUsedOptions(describeRdpOptions(options));
    invoke("initiate_rdp", { sessionId: session.id, serverId: session.serverId, useSshAgent: readUseSshAgent(), options }).catch((e) => {
      // A network card is chosen for the server: the RDP app can't be told
      // which card to use, so this tab opens it with its own client.
      if (String(e).startsWith(RDP_CARD_IN_TAB_PREFIX)) {
        pushLog({ msg: String(e), type: "info" });
        setBuiltin(true);
        return;
      }
      failed(e);
    });
  }, [builtin, session.id, session.serverId, session.serverUuid, pushLog, t, watch]);

  // Listen first, then connect: a result that comes back at once must find
  // its listener (see #167).
  useEffect(() => {
    // Opened at startup without connecting: nothing starts until Connect.
    if (waiting) return;
    let cancelled = false;
    const id = session.id;
    // The server's files are here: on this device's clipboard at once when
    // that was asked for (`filesFor`), else the bar offers it.
    const filesHere = async (set: number, files: number, bytes: number) => {
      const wanted = filesFor.current?.set === set ? filesFor.current : null;
      filesFor.current = null;
      let state: ServerFiles["state"] = "here";
      let error: string | undefined;
      if (wanted) {
        const mark = await wanted.mark;
        // Where the mark can't be told (Linux), only while the tab is in front.
        if (mark !== null || (inFront.current && document.hasFocus())) {
          try {
            if (await invoke<boolean>("rdp_builtin_files_to_clipboard", { sessionId: id, set, mark })) {
              state = "copied";
              watch.copiedHere(null);
            }
          } catch (e) {
            error = String(e);
          }
        }
      }
      setServerFiles((f) => (f?.set === set ? { set, files, bytes, state, error } : f));
    };
    const filesSaid = (p: any) => {
      const set = Number(p?.set);
      if (p?.kind === "copied") {
        // The server's clipboard holds these now, not the text it had.
        setServerCopy(null);
        // Small enough to come by themselves: on this device's clipboard too,
        // if the user copied them with the tab in front (as with text).
        filesFor.current = !p.offered && inFront.current && document.hasFocus() ? { set, mark: clipboardMark() } : null;
        setServerFiles({ set, files: Number(p.files), bytes: Number(p.bytes), state: p.offered ? "offered" : "coming", done: 0 });
      } else if (p?.kind === "progress") {
        setServerFiles((f) => (f?.set === set ? { ...f, state: "coming", done: Number(p.done) } : f));
      } else if (p?.kind === "ready") {
        void filesHere(set, Number(p.files), Number(p.bytes));
      } else if (p?.kind === "cleared") {
        if (filesFor.current?.set === set) filesFor.current = null;
        setServerFiles((f) => (f?.set === set ? null : f));
      }
    };
    const subs = Promise.all([
      listen(`session-log-${id}`, (e: any) => pushLog(e.payload)),
      listen(`fingerprint-prompt-${id}`, (e: any) => {
        fpNonceRef.current = e.payload?.nonce ?? null;
        setFingerprintPrompt(e.payload);
      }),
      listen(`fingerprint-prompt-dismiss-${id}`, (e: any) => {
        const nonce = e.payload?.nonce;
        if (nonce && fpNonceRef.current && nonce !== fpNonceRef.current) return;
        fpNonceRef.current = null;
        setFingerprintPrompt(null);
      }),
      listen(`kbi-prompt-${id}`, (e: any) => {
        const p = e.payload;
        kbiNonceRef.current = p?.nonce ?? null;
        setKbiPrompt(p);
        setKbiValues(Array.isArray(p?.prompts) ? p.prompts.map(() => "") : []);
      }),
      listen(`kbi-prompt-dismiss-${id}`, (e: any) => {
        const nonce = e.payload?.nonce;
        if (nonce && kbiNonceRef.current && nonce !== kbiNonceRef.current) return;
        kbiNonceRef.current = null;
        setKbiPrompt(null);
        setKbiValues([]);
      }),
      // connect() cleared the notes below: an app that ends at once may
      // already have reported, ahead of this.
      listen(`connection-success-${id}`, (e: any) => {
        askPassword.current = false;
        passwordRetries.current = 0;
        setOpened(e.payload as Opened);
        setShared((e.payload?.shared as SharedNow | null) ?? null);
        setStatus("connected");
        pinRdpAddress(session.serverUuid, e.payload?.target);
      }),
      listen(`rdp-moved-${id}`, (e: any) => {
        setMoved({ was: String(e.payload?.was ?? ""), now: String(e.payload?.now ?? "") });
        setShareClipboard(false);
        setUsedOptions(describeRdpOptions({ ...readRdpOptions(session.serverUuid), clipboard: false, drives: false }));
      }),
      // How the built-in client's link is doing, every 2 seconds.
      listen(`rdp-link-${id}`, (e: any) => setLink(e.payload as LinkStats)),
      listen(`connection-failed-${id}`, (e: any) => {
        const why = String(e.payload?.reason ?? t("The connection failed."));
        askPassword.current = false;
        setReason(why);
        setStatus("failed");
        // The server refused the password: ask for it at once, twice at most.
        if (builtin && PASSWORD_REFUSED.test(why) && passwordRetries.current < 2) {
          passwordRetries.current += 1;
          askPassword.current = true;
          setTimeout(() => connect(), 300);
        }
      }),
      listen(`session-disconnected-${id}`, (e: any) => {
        setReason(String(e.payload?.reason ?? t("The connection closed.")));
        setStatus("disconnected");
      }),
      listen(`rdp-app-exited-${id}`, (e: any) => {
        setAppClosed(Array.isArray(e.payload?.said) ? e.payload.said : []);
      }),
      listen(`rdp-app-failed-${id}`, (e: any) => {
        setAppFailed(Array.isArray(e.payload?.said) ? e.payload.said : []);
      }),
      // The user copied on the server: its text (if it has any) for this
      // computer's clipboard. Without text (an image, files) the server's
      // clipboard holds something else than the text it had.
      listen(`rdp-clipboard-${id}`, (e: any) => {
        const text = e.payload?.text;
        if (inFront.current && document.hasFocus()) watch.serverCopied();
        else watch.forget();
        if (typeof text !== "string") {
          setServerCopy(null);
          return;
        }
        void takeServerCopy(text, inFront.current, setServerCopy).then((here) => {
          if (here) watch.copiedHere(text);
        });
      }),
      // Files the user copied on the server, on their way here.
      listen(`rdp-files-${id}`, (e: any) => filesSaid(e.payload)),
    ]);
    // Came from another window: the session there goes on here, if it's
    // still up; the desktop is drawn here from now on. A tab hidden a while
    // before it moved had its picture paused: it shows here.
    const takeOver = async (from: MovedRdp) => {
      if (from.status !== "connected") return;
      const alive = await invoke<boolean>("detach_session_alive", { sessionId: id, terminals: [] }).catch(() => false);
      if (cancelled) return;
      if (!alive) {
        setReason(t("The connection closed."));
        setStatus("disconnected");
        return;
      }
      if (!from.builtin) return;
      try {
        await reattach();
        invoke("rdp_builtin_shown", { sessionId: id, shown: true }).catch(() => {});
      } catch (e) {
        if (cancelled) return;
        setReason(String(e));
        setStatus("disconnected");
      }
    };
    // A phone connects once the built-in client is chosen in the tab.
    subs.then(() => {
      if (cancelled) return;
      const from = adoptRef.current;
      adoptRef.current = undefined;
      if (from) void takeOver(from);
      else if (builtin || !IS_MOBILE) connect();
    });
    // The tab menu's Reconnect.
    const onReconnect = () => connect();
    window.addEventListener(`session-reconnect-${id}`, onReconnect);
    return () => {
      cancelled = true;
      window.removeEventListener(`session-reconnect-${id}`, onReconnect);
      subs.then((fns) => fns.forEach((f) => f()));
      // Gone to another window (util/detach): the session goes on there.
      if (isLeaving(id)) {
        markLeaving([id], false);
        return;
      }
      if (builtin) invoke("rdp_builtin_close", { sessionId: id }).catch(console.error);
      invoke("disconnect_session", { sessionId: id }).catch(console.error);
    };
  }, [builtin, session.id, connect, pushLog, t, waiting, watch]);

  const handleFingerprintResponse = async (accepted: boolean) => {
    const nonce = fingerprintPrompt?.nonce;
    fpNonceRef.current = null;
    setFingerprintPrompt(null);
    if (nonce) await invoke("verify_fingerprint_response", { nonce, accepted }).catch(console.error);
  };
  const answerKbi = async (responses: string[] | null) => {
    const nonce = kbiPrompt?.nonce;
    kbiNonceRef.current = null;
    setKbiPrompt(null);
    setKbiValues([]);
    if (nonce) await invoke("submit_kbi_response", { nonce, responses }).catch(console.error);
  };

  const openAgain = async () => {
    setBusy(true);
    // Cleared before asking: an app that fails at once reports before the
    // answer below arrives.
    setAppClosed(null);
    setAppFailed(null);
    try {
      // Not always the app opened before (one may have been installed since).
      // With the options as they are now: they may have changed since.
      const options = readRdpOptions(session.serverUuid);
      setUsedOptions(describeRdpOptions(options));
      const again = await invoke<{ app: string; tracked: boolean; password: boolean }>("rdp_open_again", { sessionId: session.id, options });
      setOpened((o) => (o ? { ...o, app: again.app, tracked: again.tracked, password: again.password } : o));
      pushLog({ msg: t("Opened {app} again.", { app: again.app }), type: "success" });
    } catch (e) {
      pushLog({ msg: String(e), type: "error" });
    } finally {
      setBusy(false);
    }
  };

  // This computer's clipboard to the server's, then the paste key (the Paste
  // button sends Ctrl+V) once the text is there. Files copied here go instead
  // of text, when there are any (the backend sends the key then). A paste key
  // goes alone when the user copied on the server last and nothing was copied
  // here since (`watch`), when this computer's clipboard has no text, or
  // when it can't go: the server pastes what it has. The button then sends
  // nothing.
  const pasteToServer = async (keys: PasteKeys, fromKey: boolean) => {
    const keyAlone = () => {
      if (fromKey) invoke("rdp_builtin_paste_key", { sessionId: session.id, keys }).catch(() => {});
    };
    if (fromKey && (await watch.sameMark())) {
      keyAlone();
      return;
    }
    // A phone's clipboard holds no files.
    if (!IS_MOBILE) {
      try {
        if (await invoke<boolean>("rdp_builtin_paste_files", { sessionId: session.id, keys })) {
          watch.sentFromHere(null);
          return;
        }
      } catch (e) {
        // The files can't go: the text does, if there is any.
        pushLog({ msg: String(e), type: "warning" });
      }
    }
    let text: string;
    try {
      text = await readLocalClipboard();
    } catch (e) {
      pushLog({ msg: t("This computer's clipboard couldn't be read: {error}", { error: String(e) }), type: "warning" });
      keyAlone();
      return;
    }
    if (fromKey && (await watch.sameText(text))) {
      keyAlone();
      return;
    }
    // Empty text would empty the server's clipboard: never sent.
    if (!text) {
      if (fromKey) keyAlone();
      else pushLog({ msg: t("This device's clipboard holds no text to paste."), type: "warning" });
      return;
    }
    try {
      await invoke("rdp_builtin_paste", { sessionId: session.id, text, keys });
      watch.sentFromHere(text);
    } catch (e) {
      pushLog({ msg: String(e), type: "warning" });
      keyAlone();
    }
  };
  // A paste key in the tab: held back from the screen until the text is on the
  // server (capture phase, ahead of the screen's own key handler). Its repeats
  // while held go nowhere: the screen would type them.
  const onPasteKey = (e: React.KeyboardEvent) => {
    if (!shareClipboard || status !== "connected" || e.nativeEvent.isComposing) return;
    const keys = pasteKeysOf(e);
    if (!keys) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat) return;
    // Cmd+V on a Mac: the server has the Windows key down. A Ctrl tap now
    // keeps it from opening the Start menu when the user lets go of Cmd
    // before the paste is done.
    if (keys === "cmdv") {
      const code = scancodeFor("ControlLeft");
      if (code !== null) {
        invoke("rdp_builtin_input", { sessionId: session.id, events: [{ t: "key", code, key: "Control", down: true }, { t: "key", code, key: "Control", down: false }] }).catch(() => {});
      }
    }
    void pasteToServer(keys, true);
  };

  // "Open it on the server" (Files panel): Win+R on the server, then the
  // share's address typed into Run. Enter is left to the user: with the
  // server's session locked, Win+R does nothing there and the address would
  // go into the password box, where an Enter would be a failed login.
  // Closing the panel gives the screen the keyboard again for that Enter.
  const openShareOnServer = async () => {
    const win = scancodeFor("MetaLeft"), r = scancodeFor("KeyR");
    if (!shared || win === null || r === null) return;
    const send = (events: object[]) => invoke("rdp_builtin_input", { sessionId: session.id, events });
    try {
      await send([{ t: "key", code: win, down: true }, { t: "key", code: r, down: true }, { t: "key", code: r, down: false }, { t: "key", code: win, down: false }]);
      // Run takes a moment to open; what is typed before goes to the window in front.
      await new Promise((done) => setTimeout(done, 1000));
      const address = `\\\\tsclient\\${shared.name}`;
      await send([...address].flatMap((ch) => [{ t: "text", ch, down: true }, { t: "text", ch, down: false }]));
    } catch (e) {
      pushLog({ msg: String(e), type: "warning" });
    }
    setPanel(null);
  };

  // A choice made in a panel: kept for the server on this device at once,
  // over what the server form may have changed meanwhile.
  const setOpt = (patch: Partial<RdpOptions>) => {
    const next = { ...(session.serverUuid ? readRdpOptions(session.serverUuid) : opts), ...patch };
    setOpts(next);
    if (session.serverUuid) writeRdpOptions(session.serverUuid, next);
  };
  const togglePanel = (which: "link" | "files" | "settings") => {
    if (panel === which) return setPanel(null);
    if (session.serverUuid) setOpts(readRdpOptions(session.serverUuid));
    if (which === "files" && IS_WINDOWS) invoke<string[]>("rdp_share_drives").then(setDrives, () => setDrives([]));
    setPanel(which);
  };
  const lessData = () => {
    const light = RDP_PRESETS.find((p) => p.value === "light");
    if (light) setOpt(light.set);
    setPanel("settings");
  };

  // The picture pauses while the tab is hidden (behind another tab or view,
  // or the window minimised), if the server can and the user lets it: a few
  // seconds on, and it comes back as soon as the tab does.
  const pageShown = usePageShown();
  inFront.current = isActiveView && shown && pageShown;
  usePauseWhileHidden(builtin && status === "connected" && !(shown && pageShown) && opts.pauseHidden, "rdp_builtin_shown", session.id);
  // No link to show without a connection.
  useEffect(() => {
    if (status !== "connected") setPanel((p) => (p === "link" ? null : p));
  }, [status]);

  // The server's files on this device's clipboard: said for a few seconds.
  const filesCopied = serverFiles?.state === "copied" ? serverFiles.set : null;
  useEffect(() => {
    if (filesCopied === null) return;
    const timer = setTimeout(() => setServerFiles((f) => (f?.set === filesCopied && f.state === "copied" ? null : f)), 5000);
    return () => clearTimeout(timer);
  }, [filesCopied]);
  // "Bring them here": the files come, then go on this device's clipboard
  // unless something else is copied here meanwhile.
  const bringFiles = (set: number) => {
    filesFor.current = { set, mark: clipboardMark() };
    setServerFiles((f) => (f?.set === set ? { ...f, state: "coming", done: 0, error: undefined } : f));
    invoke("rdp_builtin_fetch_files", { sessionId: session.id, set }).catch((e) => pushLog({ msg: String(e), type: "warning" }));
  };
  // Stop them coming, or let them go once here: they are deleted.
  const dropFiles = (set: number) => {
    if (filesFor.current?.set === set) filesFor.current = null;
    setServerFiles(null);
    invoke("rdp_builtin_stop_files", { sessionId: session.id, set }).catch(console.error);
  };
  const copyFilesHere = (set: number) => {
    invoke("rdp_builtin_files_to_clipboard", { sessionId: session.id, set, mark: null }).then(
      () => {
        watch.copiedHere(null);
        setServerFiles((f) => (f?.set === set ? { ...f, state: "copied", error: undefined } : f));
      },
      (e) => setServerFiles((f) => (f?.set === set ? { ...f, error: String(e) } : f)),
    );
  };
  const filesLine = (f: ServerFiles) => {
    const what = tn(f.files, "{count} file ({size})", "{count} files ({size})", { size: formatBytes(f.bytes) });
    if (f.state === "coming") return t("Bringing the server's files here: {done} of {total}.", { done: formatBytes(f.done ?? 0), total: formatBytes(f.bytes) });
    if (f.state === "copied") return t("The server's files are on this device's clipboard: {what}.", { what });
    return t("Files were copied on the server: {what}.", { what });
  };

  const name = displayName || session.serverName;
  if (waiting) return <NotConnected name={name} onConnect={connectNow} onClose={onClose} />;
  const working = status === "connecting";
  const broken = status === "failed" || status === "disconnected";
  // A server without NLA was refused before anything was sent: the tab offers
  // to allow it for this server on this device, and connects again.
  const noNla = status === "failed" && reason.startsWith(RDP_NO_NLA_PREFIX) && !!session.serverUuid && !moved;
  const allowWithoutNla = () => {
    if (!session.serverUuid) return;
    writeRdpOptions(session.serverUuid, { ...readRdpOptions(session.serverUuid), allowNoNla: true });
    pushLog({ msg: t("Servers without NLA are allowed for this server now."), type: "warning" });
    connect();
  };

  // The user allows what was shared for the server's new address: it goes to
  // the server from a new connection on (for the RDP app, its next window).
  const allowNewAddress = () => {
    if (!session.serverUuid || !moved) return;
    writeRdpOptions(session.serverUuid, { ...readRdpOptions(session.serverUuid), sharedFor: moved.now });
    pushLog({ msg: t("What this device shares with the server is allowed for {address} now.", { address: moved.now }), type: "warning" });
    setMoved(null);
    if (!builtin && status === "connected") void openAgain();
    else connect();
  };
  const movedNote = (place: string) => moved && (
    <div role="status" className={`shrink-0 px-3 py-1.5 flex items-center gap-2 bg-amber-500/10 text-[11.5px] text-amber-200 ${place}`}>
      <AlertTriangle size={12} className="shrink-0" aria-hidden="true" />
      <span className="min-w-0 break-words">{t("This server moved from {was} to {now}, so the files, clipboard and login without NLA this device allowed are off.", { was: moved.was, now: moved.now })}</span>
      <button
        onClick={allowNewAddress}
        className="ml-auto shrink-0 h-6 px-2 rounded-md bg-amber-500/20 text-amber-100 hover:bg-amber-500/30 font-semibold"
      >
        {t("Allow here")}
      </button>
    </div>
  );

  const prompts = promptWaiting && (
    <div
      role="dialog"
      aria-label={t("Connection prompt for {name}", { name: session.serverName })}
      className="absolute inset-0 z-40 flex items-start justify-center bg-black/70 backdrop-blur-sm p-4 sm:p-8 overflow-y-auto"
    >
      <div className="max-w-2xl w-full mt-6 sm:mt-12">
        <AuthPrompts
          active={isActiveView}
          fingerprintPrompt={fingerprintPrompt}
          kbiPrompt={kbiPrompt}
          kbiValues={kbiValues}
          setKbiValues={setKbiValues}
          kbiFirstInputRef={kbiFirstInputRef}
          handleFingerprintResponse={handleFingerprintResponse}
          handleKbiSubmit={() => answerKbi(kbiValues)}
          handleKbiCancel={() => answerKbi(null)}
          serverName={session.serverName}
          displayName={displayName}
        />
      </div>
    </div>
  );

  const logPanel = (
    <div
      className="flex-1 min-h-0 bg-shade-121214 border border-white/5 rounded-2xl p-4 font-mono text-[12px] overflow-y-auto overscroll-contain custom-scrollbar select-text cursor-text"
      style={{ WebkitOverflowScrolling: "touch", lineHeight: 1.5 }}
    >
      {logs.map((l, i) => (
        <div key={i} className={`mb-2 ${l.type === "error" ? "text-red-400" : l.type === "success" ? "text-primary" : l.type === "warning" ? "text-amber-300" : "text-zinc-400"}`}>
          <span className="text-zinc-600 opacity-50 mr-3">[{l.time}]</span>
          {l.msg}
        </div>
      ))}
    </div>
  );

  // The experimental client's mark, on its tab whatever its state.
  const experimentalBadge = (
    <span
      role="note"
      title={t(RDP_BUILTIN_EXPERIMENTAL)}
      aria-label={t(RDP_BUILTIN_EXPERIMENTAL)}
      className="shrink-0 inline-flex items-center gap-1 h-5 px-1.5 rounded border border-amber-500/30 bg-amber-500/10 text-amber-300 text-[10px] font-bold uppercase tracking-wider"
    >
      <FlaskConical size={10} aria-hidden="true" />
      <span className="hidden [@container(min-width:560px)]:inline">{t("Experimental")}</span>
    </span>
  );

  // A phone: no RDP app to hand it to, so the built-in client is offered here,
  // and saved as this device's choice for the server once taken.
  if (IS_MOBILE && !builtin) {
    const useBuiltin = () => {
      if (session.serverUuid) writeRdpOptions(session.serverUuid, { ...readRdpOptions(session.serverUuid), app: "builtin" });
      setStatus("connecting");
      setBuiltin(true);
    };
    return (
      <div className="relative flex-1 flex flex-col p-4 sm:p-8 bg-shade-0a0a0c text-white overflow-hidden">
        <div className="max-w-2xl w-full mx-auto">
          <div className="flex items-center gap-3 mb-4">
            <div className="shrink-0 w-9 h-9 rounded-xl flex items-center justify-center bg-primary/10 text-primary" aria-hidden="true">
              <MonitorSmartphone size={16} />
            </div>
            <div className="min-w-0 flex-1">
              <h2 className="text-sm font-semibold text-zinc-100 truncate" title={session.serverName}>{name}</h2>
              <p className="text-[11px] mt-0.5 text-zinc-500">{t("RDP server")}</p>
            </div>
            <button
              onClick={onClose}
              title={t("Close session")}
              aria-label={t("Close session")}
              className="h-8 px-2.5 flex items-center gap-1.5 rounded-lg bg-white/5 text-zinc-300 hover:bg-red-500/15 hover:text-red-300 text-xs font-semibold transition-colors"
            >
              <X size={13} />
            </button>
          </div>
          <div role="note" className="flex gap-2.5 p-3 rounded-xl border border-amber-500/25 bg-amber-500/5 text-[12.5px] leading-relaxed text-amber-200/90">
            <FlaskConical size={15} className="shrink-0 mt-0.5 text-amber-300" aria-hidden="true" />
            <span>
              {t("On a phone, RDP servers open with Submarine's built-in RDP client. {note} Your choice is kept for this server on this phone.", { note: t(RDP_BUILTIN_EXPERIMENTAL) })}
            </span>
          </div>
          <button
            onClick={useBuiltin}
            className="mt-4 h-10 px-4 flex items-center gap-2 rounded-xl bg-primary/15 text-primary hover:bg-primary/25 text-[13px] font-semibold transition-colors"
          >
            <FlaskConical size={14} aria-hidden="true" /> {t("Open with the built-in client")}
          </button>
        </div>
      </div>
    );
  }

  if (builtin) {
    const connected = status === "connected";
    // A change the session now open hasn't got: the panels offer to connect again.
    const reconnectForOpts = connected && usedOpts && rdpNeedsReconnect(usedOpts, opts)
      ? () => { setPanel(null); connect(); }
      : null;
    return (
      <div data-rdp-status={status} className="relative flex-1 flex flex-col bg-shade-0a0a0c text-white overflow-hidden">
        {/* The labels show by the bar's own width, not the window's: in a split
            view the tab is a part of the window. */}
        <div className="shrink-0 h-9 px-2 sm:px-3 flex items-center gap-2 border-b border-white/5 bg-shade-141417 [container-type:inline-size]">
          <span className={`shrink-0 ${broken ? "text-red-400" : "text-primary"}`} aria-hidden="true">
            {working ? <Loader2 size={14} className="animate-spin-brief" /> : broken ? <AlertTriangle size={14} /> : <MonitorSmartphone size={14} />}
          </span>
          <span className="min-w-0 truncate text-[12px] font-semibold text-zinc-200" title={session.serverName}>{name}</span>
          <span className={`min-w-0 truncate text-[11px] ${broken ? "text-red-400/90" : "text-zinc-500"}`}>
            {working ? t("Connecting…") : status === "failed" ? t("Connection failed") : status === "disconnected" ? t("Disconnected") : "RDP"}
          </span>
          {experimentalBadge}
          <div className="ml-auto shrink-0 flex items-center gap-1.5">
            {connected && shareClipboard && (
              <button
                onClick={() => void pasteToServer("ctrlv", false)}
                title={t("Paste this device's clipboard into the server")}
                aria-label={t("Paste this device's clipboard into the server")}
                className="h-7 px-2 flex items-center gap-1.5 rounded-md bg-white/5 text-zinc-300 hover:text-zinc-100 text-[11px] font-semibold transition-colors"
              >
                <ClipboardPaste size={12} aria-hidden="true" /><span className="hidden [@container(min-width:560px)]:inline">{t("Paste")}</span>
              </button>
            )}
            {connected && <LinkMark link={link} open={panel === "link"} onClick={() => togglePanel("link")} />}
            {/* A phone or tablet shares no files: its backend has no drive to give. */}
            {!IS_MOBILE && (
              <button
                onClick={() => togglePanel("files")}
                aria-expanded={panel === "files"}
                title={t("Shared files")}
                aria-label={t("Shared files")}
                className={`h-7 px-2 flex items-center gap-1.5 rounded-md text-[11px] font-semibold transition-colors ${panel === "files" ? "bg-primary/15 text-primary" : "bg-white/5 text-zinc-400 hover:text-zinc-200"}`}
              >
                <FolderSymlink size={12} aria-hidden="true" /><span className="hidden [@container(min-width:700px)]:inline">{t("Files")}</span>
              </button>
            )}
            <button
              onClick={() => togglePanel("settings")}
              aria-expanded={panel === "settings"}
              title={t("Speed and quality")}
              aria-label={t("Speed and quality")}
              className={`h-7 px-2 flex items-center gap-1.5 rounded-md text-[11px] font-semibold transition-colors ${panel === "settings" ? "bg-primary/15 text-primary" : "bg-white/5 text-zinc-400 hover:text-zinc-200"}`}
            >
              <SlidersHorizontal size={12} aria-hidden="true" /><span className="hidden [@container(min-width:700px)]:inline">{t("Settings")}</span>
            </button>
            {connected && (
              <button
                onClick={() => setShowLog((v) => !v)}
                aria-pressed={showLog}
                title={showLog ? t("Hide the log") : t("Show the log")}
                className={`h-7 px-2 rounded-md text-[11px] font-semibold transition-colors ${showLog ? "bg-primary/15 text-primary" : "bg-white/5 text-zinc-400 hover:text-zinc-200"}`}
              >
                {t("Log")}
              </button>
            )}
            {noNla && (
              <button
                onClick={allowWithoutNla}
                title={t("Log in to this server without NLA: the password then goes inside TLS only")}
                className="h-7 px-2 flex items-center gap-1.5 rounded-md bg-amber-500/15 text-amber-200 hover:bg-amber-500/25 text-[11px] font-semibold transition-colors"
              >
                <AlertTriangle size={12} aria-hidden="true" />{t("Allow without NLA")}
              </button>
            )}
            {broken && (
              <button
                onClick={connect}
                title={t("Reconnect")}
                aria-label={t("Reconnect")}
                className="h-7 px-2 flex items-center gap-1.5 rounded-md bg-primary/10 text-primary hover:bg-primary/20 text-[11px] font-semibold transition-colors"
              >
                <RotateCw size={12} /><span className="hidden [@container(min-width:560px)]:inline">{t("Reconnect")}</span>
              </button>
            )}
            <button
              onClick={onClose}
              title={t("Close session")}
              aria-label={t("Close session")}
              className="h-7 px-2 flex items-center gap-1.5 rounded-md bg-white/5 text-zinc-300 hover:bg-red-500/15 hover:text-red-300 text-[11px] font-semibold transition-colors"
            >
              <X size={12} /><span className="hidden [@container(min-width:560px)]:inline">{t("Close")}</span>
            </button>
          </div>
        </div>

        <div className="relative flex-1 min-h-0 flex flex-col" onKeyDownCapture={onPasteKey}>
          <RemoteScreen
            ref={canvasRef}
            sessionId={session.id}
            active={isActiveView && !promptWaiting && !panel}
            connected={connected}
            inputCommand="rdp_builtin_input"
            resizeCommand="rdp_builtin_resize"
            scale={opts.resolution}
            syncLocks
            windowsKey={APPLE_KEYS || opts.windowsKey}
          />
          {(!connected || showLog) && (
            <div className="absolute inset-0 z-10 flex flex-col p-4 sm:p-8 bg-shade-0a0a0c/90">
              <div className="max-w-2xl w-full mx-auto flex-1 flex flex-col min-h-0">
                {broken && reason && <p className="mb-3 sm:mb-4 text-[12.5px] text-red-300/90 break-words">{reason}</p>}
                {logPanel}
              </div>
            </div>
          )}
        </div>
        {/* Notes about the session lie over the top of the desktop, below the
            bar. As rows above it, each one that came or went gave the desktop a
            new size, which the server took as a resize (some start the session
            over for it). Outside the screen's box: a paste key here isn't the
            server's. */}
        <div className="absolute top-9 inset-x-0 z-20 flex flex-col bg-shade-141417 shadow-lg shadow-black/40 empty:hidden">
          {movedNote("border-b border-white/5")}
          {connected && serverCopy !== null && (
            <div role="status" className="shrink-0 px-3 py-1.5 flex items-center gap-2 border-b border-white/5 bg-primary/10 text-[11.5px] text-zinc-200">
              <span className="min-w-0 truncate">{t("Text was copied on the server ({count} characters).", { count: serverCopy.length })}</span>
              <button
                onClick={() => copyText(serverCopy).then(() => {
                  watch.copiedHere(serverCopy);
                  setServerCopy(null);
                }, () => {})}
                className="shrink-0 h-6 px-2 rounded-md bg-primary/20 text-primary hover:bg-primary/30 font-semibold"
              >
                {t("Copy it here")}
              </button>
              <button onClick={() => setServerCopy(null)} aria-label={t("Dismiss")} className="ml-auto shrink-0 text-zinc-500 hover:text-zinc-300">
                <X size={12} />
              </button>
            </div>
          )}
          {connected && serverFiles && (
            <div role="status" className="shrink-0 px-3 py-1.5 flex items-center gap-2 border-b border-white/5 bg-primary/10 text-[11.5px] text-zinc-200">
              {serverFiles.state === "coming" && <Loader2 size={12} className="shrink-0 animate-spin-brief text-primary" aria-hidden="true" />}
              <span className="min-w-0 truncate">{filesLine(serverFiles)}</span>
              {serverFiles.error && <span className="min-w-0 truncate text-amber-300" title={serverFiles.error}>{serverFiles.error}</span>}
              {(serverFiles.state === "offered" || serverFiles.state === "here") && (
                <button
                  onClick={() => (serverFiles.state === "offered" ? bringFiles(serverFiles.set) : copyFilesHere(serverFiles.set))}
                  className="shrink-0 h-6 px-2 rounded-md bg-primary/20 text-primary hover:bg-primary/30 font-semibold"
                >
                  {serverFiles.state === "offered" ? t("Bring them here") : t("Copy them here")}
                </button>
              )}
              {serverFiles.state === "coming" ? (
                <button onClick={() => dropFiles(serverFiles.set)} className="ml-auto shrink-0 h-6 px-2 rounded-md bg-white/5 text-zinc-300 hover:text-zinc-100 font-semibold">
                  {t("Stop")}
                </button>
              ) : (
                <button
                  onClick={() => (serverFiles.state === "copied" ? setServerFiles(null) : dropFiles(serverFiles.set))}
                  aria-label={t("Dismiss")}
                  className="ml-auto shrink-0 text-zinc-500 hover:text-zinc-300"
                >
                  <X size={12} />
                </button>
              )}
            </div>
          )}
        </div>

        {/* Outside the screen: a paste key in a panel isn't the server's. */}
        {panel === "link" && (
          <ToolPanel title={t("Connection")} onClose={() => setPanel(null)}>
            <LinkPanel link={link} onLessData={lessData} />
          </ToolPanel>
        )}
        {panel === "files" && (
          <ToolPanel title={t("Shared files")} onClose={() => setPanel(null)}>
            <FilesPanel shared={connected ? shared : undefined} o={opts} set={setOpt} drives={drives} reconnect={reconnectForOpts} onOpenOnServer={connected && shared ? openShareOnServer : undefined} />
          </ToolPanel>
        )}
        {panel === "settings" && (
          <ToolPanel title={t("Speed and quality")} onClose={() => setPanel(null)}>
            <RdpSettingsPanel o={opts} set={setOpt} reconnect={reconnectForOpts} />
          </ToolPanel>
        )}

        {prompts}
      </div>
    );
  }

  return (
    <div className="relative flex-1 flex flex-col p-4 sm:p-8 bg-shade-0a0a0c text-white overflow-hidden">
      <div className="max-w-2xl w-full mx-auto flex-1 flex flex-col min-h-0">
        <div className="flex items-center gap-3 mb-3 sm:mb-4">
          <div
            className={`shrink-0 w-9 h-9 rounded-xl flex items-center justify-center ${broken ? "bg-red-500/10 text-red-400" : "bg-primary/10 text-primary"}`}
            aria-hidden="true"
          >
            {working ? <Loader2 size={16} className="animate-spin-brief" /> : broken ? <AlertTriangle size={16} /> : <MonitorSmartphone size={16} />}
          </div>
          <div className="min-w-0 flex-1">
            <h2 className="text-sm font-semibold text-zinc-100 truncate" title={session.serverName}>{name}</h2>
            <p className={`text-[11px] mt-0.5 ${broken ? "text-red-400/90" : "text-zinc-500"}`}>
              {working ? t("Connecting…") : status === "failed" ? t("Connection failed") : status === "disconnected" ? t("Disconnected") : t("RDP · opened in {app}", { app: opened?.app ?? t("the RDP app") })}
            </p>
          </div>
          <div className="shrink-0 flex items-center gap-2">
            {status === "connected" && (
              <button
                onClick={openAgain}
                disabled={busy}
                title={t("Open the RDP app again")}
                className="h-8 px-2.5 sm:px-3 flex items-center gap-1.5 rounded-lg bg-primary/10 text-primary hover:bg-primary/20 text-xs font-semibold transition-colors disabled:opacity-50"
              >
                <ExternalLink size={13} /><span className="hidden sm:inline">{t("Open again")}</span>
              </button>
            )}
            {broken && (
              <button
                onClick={connect}
                title={t("Reconnect")}
                aria-label={t("Reconnect")}
                className="h-8 px-2.5 sm:px-3 flex items-center gap-1.5 rounded-lg bg-primary/10 text-primary hover:bg-primary/20 text-xs font-semibold transition-colors"
              >
                <RotateCw size={13} /><span className="hidden sm:inline">{t("Reconnect")}</span>
              </button>
            )}
            <button
              onClick={onClose}
              title={t("Close session")}
              aria-label={t("Close session")}
              className="h-8 px-2.5 sm:px-3 flex items-center gap-1.5 rounded-lg bg-white/5 text-zinc-300 hover:bg-red-500/15 hover:text-red-300 text-xs font-semibold transition-colors"
            >
              <X size={13} /><span className="hidden sm:inline">{t("Close")}</span>
            </button>
          </div>
        </div>

        {movedNote("mb-3 sm:mb-4 rounded-xl")}
        {status === "connected" && opened && (
          <div className="mb-3 sm:mb-4 p-4 rounded-2xl border border-white/5 bg-shade-121214 text-[12.5px] leading-relaxed text-zinc-300 space-y-1.5">
            <p>
              {opened.via
                ? tx("{app} connects to {address} — a port of this computer that goes through the SSH server {via}.", { app: opened.app, address: <span className="font-mono text-zinc-100">{opened.address}</span>, via: <span className="text-zinc-100">{opened.via}</span> })
                : tx("{app} connects to {address}.", { app: opened.app, address: <span className="font-mono text-zinc-100">{opened.address}</span> })}
            </p>
            {usedOptions && <p className="text-zinc-400">{usedOptions}</p>}
            <p className="text-zinc-500">
              {opened.password ? t("It got the saved password.") : t("It asks for the RDP password itself.")}
              {opened.via ? sentenceGap() + t("The connection stays open while this tab does; closing the tab ends it.") : ""}
            </p>
            {appFailed && (
              <div className="pt-1 text-red-300/90">
                <p>{t("{app} couldn't open it.", { app: opened.app })}</p>
                {appFailed.map((l, i) => <p key={i} className="font-mono text-[11px] text-zinc-500 break-all">{l}</p>)}
              </div>
            )}
            {appClosed && (
              <div className="pt-1 text-amber-300/90">
                <p>{t("The RDP window was closed. Open it again with “Open again”.")}</p>
                {appClosed.map((l, i) => <p key={i} className="font-mono text-[11px] text-zinc-500 break-all">{l}</p>)}
              </div>
            )}
          </div>
        )}
        {broken && reason && (
          <p className="mb-3 sm:mb-4 text-[12.5px] text-red-300/90 break-words">{reason}</p>
        )}

        {logPanel}

        {prompts}
      </div>
    </div>
  );
}

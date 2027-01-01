import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AlertTriangle, ClipboardPaste, Loader2, MonitorSmartphone, RotateCw, ShieldAlert, SlidersHorizontal, X } from "lucide-react";
import { AuthPrompts } from "./AuthPrompts";
import RemoteScreen, { type RemoteScreenHandle } from "./RemoteScreen";
import { LinkMark, LinkPanel, ToolPanel, VncSettingsPanel, usePauseWhileHidden } from "./ScreenTabTools";
import { usePageShown } from "../hooks/usePageShown";
import { readUseSshAgent } from "../util/sshAgent";
import type { LinkStats } from "../util/screenLink";
import { VNC_PRESETS, readVncOptions, vncNeedsReconnect, writeVncOptions, type VncOptions } from "../util/vncOptions";
import { type PasteKeys, ServerCopyWatch, type WatchState, pasteKeysOf, readLocalClipboard, takeServerCopy } from "../util/rdpClipboard";
import { scancodeFor } from "../util/scancodes";
import { useT, tk } from "../i18n";
import NotConnected from "./NotConnected";
import { useWaitToConnect } from "../hooks/useWaitToConnect";
import { copyText } from "../util/clipboard";
import { exportSession, isLeaving, markLeaving, takeArrival } from "../util/detach";

// A VNC server's tab: the server's screen in the tab itself (vnc_client.rs),
// straight to it or through the node's SSH server, whose host-key and login
// questions it asks, with the saved VNC password or one asked for here. Plain
// VNC isn't encrypted: the tab says so when it goes straight to the server.

type LogLine = { msg: string; type: string; time: string };
type Status = "connecting" | "connected" | "failed" | "disconnected";

// What the tab takes along to another window (util/detach): the session goes
// on, and the view there starts from this. `waiting`: it was opened without
// connecting, and waits there too.
type MovedVnc = {
  waiting: boolean;
  status: Status;
  logs: LogLine[];
  reason: string;
  via: string | null;
  shareClipboard: boolean;
  serverCopy: string | null;
  // Whether the user copied on the server last (ServerCopyWatch).
  watch: WatchState | null;
  pasteNote: string | null;
  usedOpts: VncOptions | null;
  link: LinkStats | null;
};

// How vnc_client.rs (explain) says the server refused the password.
const PASSWORD_REFUSED = /refused the password|said: Authentication failed/i;

const NOT_ENCRYPTED = tk("VNC isn't encrypted: the screen and what is typed cross the network as they are. Through an SSH server, it's private up to that server.");

// `shown`: the tab is on screen (alone, or in a split), not behind another view.
export default function VncSessionView({ session, displayName, onClose, onStatusChange, isActiveView = false, shown = true, onPromptChange }: any) {
  const t = useT();
  // Came from another window with its session (util/detach): it starts from
  // there instead of connecting.
  const [arrived] = useState(() => takeArrival<MovedVnc>(session.id));
  const adopted = arrived && !arrived.waiting ? arrived : undefined;
  const adoptRef = useRef(adopted);
  // A tab opened at startup without connecting waits for Connect: the tab
  // shows it as "idle", and the status here stays "connecting" until then.
  const { waiting, connectNow } = useWaitToConnect(session, !!adopted);
  const [status, setStatus] = useState<Status>(() => adopted?.status ?? "connecting");
  const [logs, setLogs] = useState<LogLine[]>(() => adopted?.logs ?? []);
  const [reason, setReason] = useState(() => adopted?.reason ?? "");
  // Set once connected: the SSH server it goes through, or "" straight.
  const [via, setVia] = useState<string | null>(() => adopted?.via ?? null);
  const screenRef = useRef<RemoteScreenHandle | null>(null);
  // The saved VNC password was refused: the next connect asks for it (with a
  // "Save password" tick) instead of trying it again.
  const askPassword = useRef(false);
  const passwordRetries = useRef(0);
  // Hidden while the screen shows; open again on request.
  const [showLog, setShowLog] = useState(false);
  // The clipboard shared with the server (this server's option, read when the
  // tab connects); text copied on the server that didn't go on this device's
  // clipboard by itself (the tab wasn't in front, or a webview that wants a
  // click for that); and why a paste didn't go to the server.
  const [shareClipboard, setShareClipboard] = useState(() => adopted?.shareClipboard ?? false);
  const [serverCopy, setServerCopy] = useState<string | null>(() => adopted?.serverCopy ?? null);
  // Whether the user copied on the server last (see pasteToServer).
  const [watch] = useState(() => new ServerCopyWatch(adopted?.watch));
  const inFront = useRef(false);
  const [pasteNote, setPasteNote] = useState<string | null>(() => adopted?.pasteNote ?? null);
  // The tab's tools: this server's options on this device as the settings
  // panel changes them, the ones the session now open was opened with, and
  // how its link is doing.
  const [opts, setOpts] = useState<VncOptions>(() => readVncOptions(session.serverUuid));
  const [usedOpts, setUsedOpts] = useState<VncOptions | null>(() => adopted?.usedOpts ?? null);
  const [link, setLink] = useState<LinkStats | null>(() => adopted?.link ?? null);
  const [panel, setPanel] = useState<"link" | "settings" | null>(null);

  const [fingerprintPrompt, setFingerprintPrompt] = useState<any>(null);
  const [kbiPrompt, setKbiPrompt] = useState<any>(null);
  const [kbiValues, setKbiValues] = useState<string[]>([]);
  const fpNonceRef = useRef<string | null>(null);
  const kbiNonceRef = useRef<string | null>(null);
  const kbiFirstInputRef = useRef<HTMLInputElement | null>(null);
  const promptWaiting = !!(fingerprintPrompt || kbiPrompt);

  // What a move to another window takes along, as things are now.
  const nowRef = useRef<() => MovedVnc>(null!);
  nowRef.current = () => ({ waiting, status, logs, reason, via, shareClipboard, serverCopy, watch: null, pasteNote, usedOpts, link });
  const promptRef = useRef(promptWaiting);
  promptRef.current = promptWaiting;
  // This page shows the screen (again): it comes over a new channel, whole.
  const reattach = () => {
    const screen = screenRef.current;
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
      // The screen's frames wait for the window it goes to. A session that
      // ended meanwhile shows as ended there.
      if (view.status === "connected") await invoke("screen_park", { sessionId: session.id }).catch(() => {});
      view.watch = await watch.save();
      markLeaving([session.id], true);
      return { view, terminals: {} };
    },
    thaw: async () => {
      markLeaving([session.id], false);
      if (nowRef.current().status === "connected") await reattach().catch(() => {});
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
    setReason("");
    setVia(null);
    const failed = (e: unknown) => {
      const why = String(e);
      pushLog({ msg: why, type: "error" });
      setReason(why);
      setStatus("failed");
    };
    const screen = screenRef.current;
    if (!screen) return failed(t("The tab isn't ready yet. Try again."));
    const options = readVncOptions(session.serverUuid);
    // The panels show what this session has, and the resolution is sized for at once.
    setOpts(options);
    setUsedOpts(options);
    setLink(null);
    const { width, height } = screen.wantedSize(options.resolution);
    invoke("vnc_open", {
      sessionId: session.id,
      serverId: session.serverId,
      useSshAgent: readUseSshAgent(),
      width,
      height,
      options,
      clipboard: options.clipboard,
      askPassword: askPassword.current,
      frames: screen.newChannel(),
    }).catch(failed);
    setShareClipboard(options.clipboard);
    setServerCopy(null);
    setPasteNote(null);
    watch.forget();
  }, [session.id, session.serverId, session.serverUuid, pushLog, t, watch]);

  // Listen first, then connect: a result that comes back at once must find
  // its listener (see #167).
  useEffect(() => {
    // Opened at startup without connecting: nothing starts until Connect.
    if (waiting) return;
    let cancelled = false;
    const id = session.id;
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
      listen(`connection-success-${id}`, (e: any) => {
        askPassword.current = false;
        passwordRetries.current = 0;
        setVia(e.payload?.via ?? "");
        setStatus("connected");
      }),
      listen(`connection-failed-${id}`, (e: any) => {
        const why = String(e.payload?.reason ?? t("The connection failed."));
        askPassword.current = false;
        setReason(why);
        setStatus("failed");
        // The server refused the password: ask for it at once, twice at most.
        if (PASSWORD_REFUSED.test(why) && passwordRetries.current < 2) {
          passwordRetries.current += 1;
          askPassword.current = true;
          setTimeout(() => connect(), 300);
        }
      }),
      listen(`session-disconnected-${id}`, (e: any) => {
        setReason(String(e.payload?.reason ?? t("The connection closed.")));
        setStatus("disconnected");
      }),
      listen(`vnc-link-${id}`, (e: any) => setLink(e.payload as LinkStats)),
      // Text the user copied on the server, for this device's clipboard.
      listen(`vnc-clipboard-${id}`, (e: any) => {
        const text = String(e.payload?.text ?? "");
        if (inFront.current && document.hasFocus()) watch.serverCopied();
        else watch.forget();
        void takeServerCopy(text, inFront.current, setServerCopy).then((here) => {
          if (here) watch.copiedHere(text);
        });
        // The server sends its clipboard as Latin-1; the VNC library reads it as
        // UTF-8, so a character beyond ASCII arrives as a replacement mark.
        if (text.includes("\uFFFD")) {
          pushLog({ msg: t("Some characters of the server's copy didn't come through: a VNC clipboard carries plain ASCII text only."), type: "warning" });
        }
      }),
    ]);
    // Came from another window: the session there goes on here, if it's
    // still up; the screen is drawn here from now on. A tab hidden a while
    // before it moved had its updates paused: they come again here.
    const takeOver = async (from: MovedVnc) => {
      if (from.status !== "connected") return;
      const alive = await invoke<boolean>("detach_session_alive", { sessionId: id, terminals: [] }).catch(() => false);
      if (cancelled) return;
      try {
        if (!alive) throw new Error(t("The connection closed."));
        await reattach();
        invoke("vnc_shown", { sessionId: id, shown: true }).catch(() => {});
      } catch (e) {
        if (cancelled) return;
        setReason(e instanceof Error ? e.message : String(e));
        setStatus("disconnected");
      }
    };
    subs.then(() => {
      if (cancelled) return;
      const from = adoptRef.current;
      adoptRef.current = undefined;
      if (from) void takeOver(from);
      else connect();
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
      invoke("disconnect_session", { sessionId: id }).catch(console.error);
    };
  }, [session.id, connect, pushLog, t, waiting, watch]);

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

  // This device's clipboard to the server's, then the paste key (the Paste
  // button only sets the server's clipboard). Text the server's clipboard
  // can't carry isn't sent, and the tab says why; a held-back key press still
  // goes on its own (its modifier is down on the server already), and the
  // server pastes what it has. So it does when the user copied on the server
  // last and nothing was copied here since (`watch`), or this device's
  // clipboard has no text.
  const pasteToServer = async (keys: PasteKeys, fromKey: boolean) => {
    const key = (code: string, k: string, down: boolean) => ({ t: "key", code: scancodeFor(code) ?? 0, key: k, down });
    const sendKey = () => {
      if (!fromKey) return;
      const events =
        keys === "shiftinsert" ? [key("Insert", "Insert", true), key("Insert", "Insert", false)]
        // Cmd+V on a Mac is Super+V to the server: Ctrl+V instead.
        : keys === "cmdv" ? [key("ControlLeft", "Control", true), key("MetaLeft", "Meta", false), key("KeyV", "v", true), key("KeyV", "v", false), key("ControlLeft", "Control", false)]
        : [key("KeyV", "v", true), key("KeyV", "v", false)];
      invoke("vnc_input", { sessionId: session.id, events }).catch(() => {});
    };
    if (fromKey && (await watch.sameMark())) {
      sendKey();
      return;
    }
    let text: string;
    try {
      text = await readLocalClipboard();
    } catch (e) {
      pushLog({ msg: t("This device's clipboard couldn't be read: {error}", { error: String(e) }), type: "warning" });
      sendKey();
      return;
    }
    if (fromKey && (await watch.sameText(text))) {
      sendKey();
      return;
    }
    // Empty text would empty the server's clipboard: never sent.
    if (!text) {
      if (!fromKey) setPasteNote(t("This device's clipboard holds no text to paste."));
      sendKey();
      return;
    }
    try {
      await invoke("vnc_paste", { sessionId: session.id, text });
      watch.sentFromHere(text);
      setPasteNote(null);
    } catch (e) {
      setPasteNote(String(e));
      pushLog({ msg: String(e), type: "warning" });
    }
    sendKey();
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
    void pasteToServer(keys, true);
  };

  // A choice made in the settings panel: kept for the server on this device
  // at once, over what the server form may have changed meanwhile.
  const setOpt = (patch: Partial<VncOptions>) => {
    const next = { ...(session.serverUuid ? readVncOptions(session.serverUuid) : opts), ...patch };
    setOpts(next);
    if (session.serverUuid) writeVncOptions(session.serverUuid, next);
  };
  const togglePanel = (which: "link" | "settings") => {
    if (panel === which) return setPanel(null);
    if (session.serverUuid) setOpts(readVncOptions(session.serverUuid));
    setPanel(which);
  };
  const lessData = () => {
    const light = VNC_PRESETS.find((p) => p.value === "light");
    if (light) setOpt(light.set);
    setPanel("settings");
  };

  // No updates are asked for while the tab is hidden (behind another tab or
  // view, or the window minimised), if the user lets it: a few seconds on, and
  // they start again as soon as the tab is back.
  const pageShown = usePageShown();
  inFront.current = isActiveView && shown && pageShown;
  usePauseWhileHidden(status === "connected" && !(shown && pageShown) && opts.pauseHidden, "vnc_shown", session.id);
  // No link to show without a connection.
  useEffect(() => {
    if (status !== "connected") setPanel((p) => (p === "link" ? null : p));
  }, [status]);

  const name = displayName || session.serverName;
  if (waiting) return <NotConnected name={name} onConnect={connectNow} onClose={onClose} />;
  const working = status === "connecting";
  const broken = status === "failed" || status === "disconnected";
  const connected = status === "connected";
  // A change the session now open hasn't got: the settings panel offers to connect again.
  const reconnectForOpts = connected && usedOpts && vncNeedsReconnect(usedOpts, opts)
    ? () => { setPanel(null); connect(); }
    : null;

  return (
    <div data-vnc-status={status} className="relative flex-1 flex flex-col bg-shade-0a0a0c text-white overflow-hidden">
      {/* The labels show by the bar's own width, not the window's: in a split
          view the tab is a part of the window. */}
      <div className="shrink-0 h-9 px-2 sm:px-3 flex items-center gap-2 border-b border-white/5 bg-shade-141417 [container-type:inline-size]">
        <span className={`shrink-0 ${broken ? "text-red-400" : "text-primary"}`} aria-hidden="true">
          {working ? <Loader2 size={14} className="animate-spin-brief" /> : broken ? <AlertTriangle size={14} /> : <MonitorSmartphone size={14} />}
        </span>
        <span className="min-w-0 truncate text-[12px] font-semibold text-zinc-200" title={session.serverName}>{name}</span>
        {connected && via === "" && (
          <span
            className="shrink-0 inline-flex items-center gap-1 h-5 px-1.5 rounded border border-amber-500/30 bg-amber-500/10 text-amber-300 text-[10px] font-bold uppercase tracking-wider"
            title={t(NOT_ENCRYPTED)}
          >
            <ShieldAlert size={10} aria-hidden="true" />
            <span className="hidden [@container(min-width:560px)]:inline">{t("Not encrypted")}</span>
          </span>
        )}
        <span className={`min-w-0 truncate text-[11px] ${broken ? "text-red-400/90" : "text-zinc-500"}`}>
          {working ? t("Connecting…") : status === "failed" ? t("Connection failed") : status === "disconnected" ? t("Disconnected") : via ? t("VNC · through {via}", { via }) : "VNC"}
        </span>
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
          ref={screenRef}
          sessionId={session.id}
          active={isActiveView && !promptWaiting && !panel}
          connected={connected}
          inputCommand="vnc_input"
          resizeCommand="vnc_resize"
          scale={opts.resolution}
        />
        {(!connected || showLog) && (
          <div className="absolute inset-0 z-10 flex flex-col p-4 sm:p-8 bg-shade-0a0a0c/90">
            <div className="max-w-2xl w-full mx-auto flex-1 flex flex-col min-h-0">
              {broken && reason && <p className="mb-3 sm:mb-4 text-[12.5px] text-red-300/90 break-words">{reason}</p>}
              <div
                className="flex-1 min-h-0 bg-shade-121214 border border-white/5 rounded-2xl p-4 font-mono text-[12px] overflow-y-auto overscroll-contain custom-scrollbar select-text cursor-text"
                style={{ WebkitOverflowScrolling: "touch", lineHeight: 1.5 }}
              >
                {logs.map((l, i) => (
                  <div
                    key={i}
                    className={`mb-2 ${l.type === "error" ? "text-red-400" : l.type === "success" ? "text-primary" : l.type === "warning" ? "text-amber-300/90" : "text-zinc-400"}`}
                  >
                    <span className="text-zinc-600 opacity-50 mr-3">[{l.time}]</span>
                    {l.msg}
                  </div>
                ))}
              </div>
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
        {connected && pasteNote !== null && (
          <div role="status" className="shrink-0 px-3 py-1.5 flex items-center gap-2 border-b border-white/5 bg-amber-500/10 text-[11.5px] text-amber-200">
            <span className="min-w-0">{pasteNote}</span>
            <button onClick={() => setPasteNote(null)} aria-label={t("Dismiss")} className="ml-auto shrink-0 text-zinc-500 hover:text-zinc-300">
              <X size={12} />
            </button>
          </div>
        )}
      </div>

      {/* Outside the screen: a paste key in a panel isn't the server's. */}
      {panel === "link" && (
        <ToolPanel title={t("Connection")} onClose={() => setPanel(null)}>
          <LinkPanel link={link} onLessData={lessData} />
        </ToolPanel>
      )}
      {panel === "settings" && (
        <ToolPanel title={t("Speed and quality")} onClose={() => setPanel(null)}>
          <VncSettingsPanel o={opts} set={setOpt} reconnect={reconnectForOpts} />
        </ToolPanel>
      )}

      {promptWaiting && (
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
      )}
    </div>
  );
}

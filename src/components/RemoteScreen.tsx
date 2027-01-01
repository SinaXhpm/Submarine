import { forwardRef, useCallback, useEffect, useImperativeHandle, useMemo, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Keyboard, Loader2 } from "lucide-react";
import { IS_MAC, IS_MOBILE } from "../util/platform";
import { codeForKey, scancodeFor } from "../util/scancodes";
import { useT } from "../i18n";

// The screen of a remote desktop in its tab (VNC, vnc_client.rs) and its
// mouse and keyboard. The backend sends frames over a channel: [1, w, h] when
// the desktop's size changes, [2, x, y, w, h, RGBA rows] for a part that
// changed (little-endian u16s). Input goes back in small batches, one per
// animation frame, through `inputCommand`; the size the tab wants through
// `resizeCommand`. A key is sent with both what it means (KeyboardEvent.key)
// and which key it is (its scan code): each protocol takes what it needs.

export type RemoteScreenHandle = {
  /** A new frame channel, drawn on this canvas (one per connect). */
  newChannel: () => Channel<ArrayBuffer>;
  /** The size the desktop should have for the tab (larger on a phone), at
   *  `scale` (the resolution: the `scale` prop's unless given). */
  wantedSize: (scale?: number) => { width: number; height: number };
};

// A phone gets a desktop larger than its screen: at least 720 on its short
// side (as far as its pixel density goes, so it stays sharp), drawn to fit
// and zoomed with two fingers. A phone-sized desktop is too small for most
// programs. Elsewhere the desktop is the tab's size. Either way `scale` (an
// RDP server's resolution choice) makes it smaller, drawn larger to fit.
const PHONE_SHORT_SIDE = 720;
const MAX_ZOOM = 5;
function desktopFor(w: number, h: number, scale: number): { width: number; height: number } {
  let k = scale;
  if (IS_MOBILE) {
    const short = Math.max(1, Math.min(w, h));
    k *= Math.min(Math.max(1, PHONE_SHORT_SIDE / short), Math.max(1, window.devicePixelRatio || 1));
  }
  return { width: Math.floor(w * k), height: Math.floor(h * k) };
}

/** The most input events the backend takes in one call (`vnc_input`,
 *  `rdp_builtin_input`). */
const MAX_EVENTS = 512;

/** The least one frame counts for, as in the backend (screen_flow.rs). */
const MIN_FRAME = 4096;

type Ev =
  | { t: "key"; code: number; key: string; down: boolean }
  | { t: "text"; ch: string; down: boolean }
  | { t: "move"; x: number; y: number }
  | { t: "button"; b: number; down: boolean }
  | { t: "wheel"; vertical: boolean; units: number }
  | { t: "releaseall" }
  | { t: "sync"; num: boolean; caps: boolean; scroll: boolean };

// The lock keys: pressed, they change the server's lock too, so what it has
// is checked again at the next key.
const LOCK_KEYS = new Set(["NumLock", "CapsLock", "ScrollLock"]);

// A Mac (or an iPad) has no Num Lock: its keypad always types digits, so the
// server's stays on.
const NUM_LOCK_ALWAYS_ON = IS_MAC;

// By the key itself: with some Linux layouts Alt+Shift says it is "Meta" too.
const isWindowsKey = (e: React.KeyboardEvent) => /^Meta(Left|Right)$/.test(e.code || codeForKey(e.key));

// The server's mouse pointer (RDP): the standard arrow, none, or a picture
// with its tip at (x, y).
type ServerPointer = "default" | "none" | { image: ImageData; x: number; y: number };

/** The CSS cursor for the server's pointer, drawn `ratio` times its size
 *  (as the desktop is drawn), at most 128 pixels a side (the most browsers
 *  show). */
function cursorFor(p: ServerPointer, ratio: number): string {
  if (p === "default" || p === "none") return p;
  const { width: pw, height: ph } = p.image;
  // Close to its own size: kept sharp.
  const k = Math.min(Math.abs(ratio - 1) < 0.05 ? 1 : ratio, 128 / pw, 128 / ph);
  const w = Math.max(1, Math.round(pw * k)), h = Math.max(1, Math.round(ph * k));
  const own = document.createElement("canvas");
  own.width = pw;
  own.height = ph;
  own.getContext("2d")?.putImageData(p.image, 0, 0);
  let shown = own;
  if (w !== pw || h !== ph) {
    shown = document.createElement("canvas");
    shown.width = w;
    shown.height = h;
    shown.getContext("2d")?.drawImage(own, 0, 0, w, h);
  }
  const x = Math.min(w - 1, Math.round((p.x * w) / pw)), y = Math.min(h - 1, Math.round((p.y * h) / ph));
  return `url(${shown.toDataURL("image/png")}) ${x} ${y}, default`;
}

type Props = {
  sessionId: string;
  active: boolean;
  connected: boolean;
  /** The command that takes a batch of input events. */
  inputCommand: string;
  /** The command that takes the size the tab wants. */
  resizeCommand: string;
  /** The desktop's size as a part of the tab's (1 unless chosen lower). */
  scale?: number;
  /** The server takes this device's lock keys (RDP): sent before a key when
   *  they may differ from what it has. */
  syncLocks?: boolean;
  /** The Windows key goes to the server. Where not, it is this device's, with
   *  what is pressed while it is held. */
  windowsKey?: boolean;
};

const RemoteScreen = forwardRef<RemoteScreenHandle, Props>(
  ({ sessionId, active, connected, inputCommand, resizeCommand, scale = 1, syncLocks = false, windowsKey = true }, ref) => {
    const t = useT();
    const boxRef = useRef<HTMLDivElement | null>(null);
    const canvasRef = useRef<HTMLCanvasElement | null>(null);
    const imeRef = useRef<HTMLTextAreaElement | null>(null);
    const [desk, setDesk] = useState<{ w: number; h: number } | null>(null);
    // Nothing drawn yet on this connection: a slow server can take a while
    // to send its first picture.
    const [painted, setPainted] = useState(false);
    const paintedRef = useRef(false);
    // The tab's size: the desktop is drawn as large as fits, keeping its shape.
    const [box, setBox] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
    const queue = useRef<Ev[]>([]);
    const flushing = useRef(false);
    // The batches on their way, one after the other.
    const sending = useRef<Promise<unknown>>(Promise.resolve());
    // The channel of the session now open: a replaced one's frames are dropped.
    const channelGen = useRef(0);
    // Bytes of frames that have come and aren't yet told to the backend, which
    // holds the next ones back while the page is far behind (screen_ack).
    const unacked = useRef(0);
    const ackTimer = useRef(0);
    const ack = useCallback(
      (n: number) => {
        unacked.current += n;
        if (ackTimer.current) return;
        ackTimer.current = window.setTimeout(() => {
          ackTimer.current = 0;
          const bytes = unacked.current;
          unacked.current = 0;
          if (bytes > 0) invoke("screen_ack", { sessionId, bytes }).catch(() => {});
        }, 20);
      },
      [sessionId],
    );
    useEffect(() => () => window.clearTimeout(ackTimer.current), []);
    // A phone's keyboard is up (it takes part of the tab while it is).
    const typing = useRef(false);
    // The tab size the desktop was last sized for, and the resolution.
    const sizedFor = useRef<{ w: number; h: number } | null>(null);
    const scaleRef = useRef(scale);
    // Two-finger zoom (1 = the whole desktop fits) and the pan, in CSS pixels
    // from the centre.
    const [view, setView] = useState({ z: 1, x: 0, y: 0 });
    const viewRef = useRef(view);
    viewRef.current = view;
    // The desktop's size on screen at zoom 1.
    const fit = desk && box.w > 0 ? (() => { const k = Math.min(box.w / desk.w, box.h / desk.h); return { w: Math.floor(desk.w * k), h: Math.floor(desk.h * k) }; })() : null;
    const fitRef = useRef(fit);
    fitRef.current = fit;
    // The server's pointer, shown at the size the desktop is drawn. A phone
    // has no pointer to show it as.
    const [serverPointer, setServerPointer] = useState<ServerPointer>("default");
    const pointerRatio = fit && desk ? fit.w / desk.w : 1;
    const cursor = useMemo(() => (IS_MOBILE ? undefined : cursorFor(serverPointer, pointerRatio)), [serverPointer, pointerRatio]);
    // The lock keys as last sent to the server (num, caps, scroll); null when
    // it may have others (a new connection, the keys were elsewhere, a lock
    // key went to it).
    const sentLocks = useRef<string | null>(null);
    // A zoomed desktop still covers the tab: it can't be panned off it.
    const clampView = (z: number, x: number, y: number) => {
      const f = fitRef.current;
      const b = boxRef.current?.getBoundingClientRect();
      if (!f || !b) return { z: 1, x: 0, y: 0 };
      const mx = Math.max(0, (f.w * z - b.width) / 2);
      const my = Math.max(0, (f.h * z - b.height) / 2);
      return { z, x: Math.max(-mx, Math.min(mx, x)), y: Math.max(-my, Math.min(my, y)) };
    };
    // The tab changed size (the keyboard, the phone turned): a zoomed desktop
    // still covers it.
    useEffect(() => {
      setView((v) => {
        if (v.z === 1) return v;
        const c = clampView(v.z, v.x, v.y);
        return c.x === v.x && c.y === v.y ? v : c;
      });
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [fit?.w, fit?.h, box.w, box.h]);

    const send = useCallback(
      (ev: Ev) => {
        queue.current.push(ev);
        if (flushing.current) return;
        flushing.current = true;
        requestAnimationFrame(() => {
          flushing.current = false;
          // Moves in a row: only the last one matters.
          const events = queue.current.splice(0, queue.current.length).filter((e, i, all) => !(e.t === "move" && all[i + 1]?.t === "move"));
          // In order, one batch after the other, and none over what the
          // backend takes at once (a long paste or IME commit, a release
          // after a press, were dropped whole).
          for (let i = 0; i < events.length; i += MAX_EVENTS) {
            const batch = events.slice(i, i + MAX_EVENTS);
            sending.current = sending.current.then(() => invoke(inputCommand, { sessionId, events: batch })).catch(() => {});
          }
        });
      },
      [sessionId, inputCommand],
    );

    useImperativeHandle(ref, () => ({
      newChannel: () => {
        paintedRef.current = false;
        setPainted(false);
        setServerPointer("default");
        sentLocks.current = null;
        const gen = ++channelGen.current;
        unacked.current = 0;
        const ch = new Channel<ArrayBuffer>();
        ch.onmessage = (raw: ArrayBuffer | number[]) => {
          // A session this tab has since replaced (Reconnect) may still
          // send a frame or two: it must not resize or paint over the new one.
          if (gen !== channelGen.current) return;
          // Every frame of this session is told to the backend, whatever it
          // turns out to hold: it counts the bytes it sent.
          ack(Math.max(MIN_FRAME, raw instanceof ArrayBuffer ? raw.byteLength : Array.isArray(raw) ? raw.length : 0));
          // Bytes, or a list of numbers when Tauri had to fall back from its
          // binary IPC (slower, still drawn).
          const buf = raw instanceof ArrayBuffer ? raw : Array.isArray(raw) ? new Uint8Array(raw).buffer : null;
          const canvas = canvasRef.current;
          if (!canvas || !buf || buf.byteLength < 5) return;
          const v = new DataView(buf);
          const kind = v.getUint8(0);
          if (kind === 1) {
            const w = v.getUint16(1, true);
            const h = v.getUint16(3, true);
            canvas.width = w;
            canvas.height = h;
            setDesk({ w, h });
            setView({ z: 1, x: 0, y: 0 });
          } else if (kind === 2 && buf.byteLength >= 9) {
            const x = v.getUint16(1, true), y = v.getUint16(3, true);
            const w = v.getUint16(5, true), h = v.getUint16(7, true);
            if (w === 0 || h === 0 || buf.byteLength < 9 + w * h * 4) return;
            const ctx = canvas.getContext("2d");
            ctx?.putImageData(new ImageData(new Uint8ClampedArray(buf, 9, w * h * 4), w, h), x, y);
            if (!paintedRef.current) {
              paintedRef.current = true;
              setPainted(true);
            }
          } else if (kind === 3 && buf.byteLength >= 10 && !IS_MOBILE) {
            // The server's pointer: [3, what, w, h, x, y, RGBA rows], what
            // 0 the arrow, 1 none, 2 the picture (rdp_client.rs, pointer_frame).
            const what = v.getUint8(1);
            const w = v.getUint16(2, true), h = v.getUint16(4, true);
            if (what === 2 && w > 0 && h > 0 && buf.byteLength >= 10 + w * h * 4) {
              setServerPointer({ image: new ImageData(new Uint8ClampedArray(buf.slice(10, 10 + w * h * 4)), w, h), x: v.getUint16(6, true), y: v.getUint16(8, true) });
            } else {
              setServerPointer(what === 1 ? "none" : "default");
            }
          }
        };
        return ch;
      },
      wantedSize: (scale?: number) => {
        const r = boxRef.current?.getBoundingClientRect();
        const w = Math.max(200, r?.width ?? 1024), h = Math.max(200, r?.height ?? 768);
        sizedFor.current = { w, h };
        if (scale !== undefined) scaleRef.current = scale;
        return desktopFor(w, h, scaleRef.current);
      },
    }));

    useEffect(() => {
      const el = boxRef.current;
      if (!el) return;
      const ro = new ResizeObserver(() => { const r = el.getBoundingClientRect(); setBox({ w: r.width, h: r.height }); });
      ro.observe(el);
      return () => ro.disconnect();
    }, []);

    // The desktop follows the tab's size (a moment after it settles).
    useEffect(() => {
      const box = boxRef.current;
      if (!box || !connected) return;
      let timer = 0;
      const ro = new ResizeObserver(() => {
        window.clearTimeout(timer);
        timer = window.setTimeout(() => {
          const r = box.getBoundingClientRect();
          if (r.width < 50 || r.height < 50) return;
          // The keyboard coming up or going: the desktop keeps its size and is
          // drawn smaller for the moment, not laid out again each time. A new
          // width (the phone turned) still counts.
          const last = sizedFor.current;
          if (typing.current && last && Math.abs(r.width - last.w) <= 4) return;
          sizedFor.current = { w: r.width, h: r.height };
          const d = desktopFor(r.width, r.height, scaleRef.current);
          invoke(resizeCommand, { sessionId, width: d.width, height: d.height }).catch(() => {});
        }, 400);
      });
      ro.observe(box);
      return () => {
        ro.disconnect();
        window.clearTimeout(timer);
      };
    }, [sessionId, connected, resizeCommand]);

    // A new resolution: the desktop is sized for it at once.
    useEffect(() => {
      if (scaleRef.current === scale) return;
      scaleRef.current = scale;
      const r = boxRef.current?.getBoundingClientRect();
      if (!connected || !r || r.width < 50 || r.height < 50) return;
      sizedFor.current = { w: r.width, h: r.height };
      const d = desktopFor(r.width, r.height, scale);
      invoke(resizeCommand, { sessionId, width: d.width, height: d.height }).catch(() => {});
    }, [scale, connected, sessionId, resizeCommand]);

    // Keys focus here when the tab is shown.
    useEffect(() => {
      if (active && connected && !IS_MOBILE) canvasRef.current?.focus();
    }, [active, connected]);

    // A point on the canvas as a point of the remote desktop.
    const toDesk = (clientX: number, clientY: number) => {
      const c = canvasRef.current;
      if (!c) return null;
      const r = c.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) return null;
      const x = Math.round(((clientX - r.left) / r.width) * c.width);
      const y = Math.round(((clientY - r.top) / r.height) * c.height);
      return { x: Math.max(0, Math.min(c.width - 1, x)), y: Math.max(0, Math.min(c.height - 1, y)) };
    };
    const move = (clientX: number, clientY: number) => {
      const p = toDesk(clientX, clientY);
      if (p) send({ t: "move", ...p });
    };

    // ---- mouse ----
    // A phone's browser follows a touch with mouse events of its own: they
    // aren't clicks of their own (a tap would be a double click).
    const lastTouch = useRef(0);
    const fromTouch = () => Date.now() - lastTouch.current < 800;
    const onMouseMove = (e: React.MouseEvent) => {
      if (!fromTouch()) move(e.clientX, e.clientY);
    };
    // The buttons pressed on the screen and not let go there yet.
    const held = useRef(new Set<number>());
    const onMouseDown = (e: React.MouseEvent) => {
      e.preventDefault();
      if (fromTouch()) return;
      canvasRef.current?.focus();
      move(e.clientX, e.clientY);
      held.current.add(e.button);
      send({ t: "button", b: e.button, down: true });
    };
    const onMouseUp = (e: React.MouseEvent) => {
      e.preventDefault();
      if (fromTouch()) return;
      move(e.clientX, e.clientY);
      held.current.delete(e.button);
      send({ t: "button", b: e.button, down: false });
    };
    // A button let go off the screen (over the black bars, another pane or
    // outside the window) is let go on the server too: else the server goes
    // on dragging. The screen's own handler runs first and takes it off.
    useEffect(() => {
      const up = (e: MouseEvent) => {
        if (held.current.delete(e.button)) send({ t: "button", b: e.button, down: false });
      };
      window.addEventListener("mouseup", up);
      return () => window.removeEventListener("mouseup", up);
    }, [send]);
    const onWheel = (e: React.WheelEvent) => {
      const vertical = Math.abs(e.deltaY) >= Math.abs(e.deltaX);
      const delta = vertical ? e.deltaY : e.deltaX;
      if (delta === 0) return;
      // A notch is 120; away from the user is positive.
      const units = Math.max(-255, Math.min(255, Math.round(-delta * (e.deltaMode === 1 ? 40 : 1.2))));
      if (units !== 0) send({ t: "wheel", vertical, units });
    };

    // ---- keyboard ----
    // The server's lock keys set as this device's before a key that isn't one
    // (Num Lock on here and off there typed arrows on the keypad, and pressing
    // it swapped the two).
    const syncLocksFor = (e: React.KeyboardEvent) => {
      if (!syncLocks || e.repeat) return;
      if (LOCK_KEYS.has(e.code)) {
        sentLocks.current = null;
        return;
      }
      const num = NUM_LOCK_ALWAYS_ON || e.getModifierState("NumLock");
      const caps = e.getModifierState("CapsLock");
      const scroll = e.getModifierState("ScrollLock");
      const now = `${num}${caps}${scroll}`;
      if (sentLocks.current === now) return;
      sentLocks.current = now;
      send({ t: "sync", num, caps, scroll });
    };
    // The Windows key stays here (`windowsKey`): this system opens its own menu
    // with it or keeps the whole combination. What does come through while it is
    // held isn't typed on the server either. metaKey as well: a let-go the
    // system kept for itself doesn't hold the keys back.
    const windowsKeyHeld = useRef(false);
    const staysHere = (e: React.KeyboardEvent, down: boolean) => {
      if (windowsKey) return false;
      if (isWindowsKey(e)) {
        windowsKeyHeld.current = down;
        return true;
      }
      return down && windowsKeyHeld.current && e.metaKey;
    };
    const onKey = (down: boolean) => (e: React.KeyboardEvent) => {
      if (e.nativeEvent.isComposing || staysHere(e, down)) return;
      const code = scancodeFor(e.code);
      if (down) syncLocksFor(e);
      if (code !== null) {
        send({ t: "key", code, key: e.key, down });
        e.preventDefault();
      } else if (down && e.key.length === 1) {
        send({ t: "text", ch: e.key, down: true });
        send({ t: "text", ch: e.key, down: false });
        e.preventDefault();
      }
    };
    const onBlur = () => {
      held.current.clear();
      windowsKeyHeld.current = false;
      send({ t: "releaseall" });
      // The lock keys may change while the keys are elsewhere.
      sentLocks.current = null;
    };

    // ---- touch (a phone): tap is a click, a long press a right click,
    // dragging moves the pointer with the left button down; two fingers zoom
    // (pinch) and pan. ----
    const touch = useRef<{ x: number; y: number; at: number; moved: boolean; long: number } | null>(null);
    const pinch = useRef<{ d0: number; z0: number; x0: number; y0: number; mx0: number; my0: number } | null>(null);
    const twoFingers = (e: React.TouchEvent) => {
      const a = e.touches[0], b = e.touches[1];
      return { d: Math.max(1, Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY)), mx: (a.clientX + b.clientX) / 2, my: (a.clientY + b.clientY) / 2 };
    };
    const onTouchStart = (e: React.TouchEvent) => {
      lastTouch.current = Date.now();
      if (e.touches.length >= 2) {
        // A second finger: no click or drag from the first one.
        const s = touch.current;
        touch.current = null;
        if (s) {
          window.clearTimeout(s.long);
          if (s.moved) send({ t: "button", b: 0, down: false });
        }
        if (e.touches.length === 2) {
          const g = twoFingers(e);
          const v = viewRef.current;
          pinch.current = { d0: g.d, z0: v.z, x0: v.x, y0: v.y, mx0: g.mx, my0: g.my };
        }
        return;
      }
      if (pinch.current) return;
      const t = e.touches[0];
      move(t.clientX, t.clientY);
      const long = window.setTimeout(() => {
        if (touch.current && !touch.current.moved) {
          send({ t: "button", b: 2, down: true });
          send({ t: "button", b: 2, down: false });
          touch.current = null;
        }
      }, 550);
      touch.current = { x: t.clientX, y: t.clientY, at: Date.now(), moved: false, long };
    };
    const onTouchMove = (e: React.TouchEvent) => {
      lastTouch.current = Date.now();
      const p = pinch.current;
      if (p) {
        if (e.touches.length !== 2) return;
        const g = twoFingers(e);
        const b = boxRef.current?.getBoundingClientRect();
        if (!b) return;
        // The point under the fingers stays under them while zooming.
        const z = Math.max(1, Math.min(MAX_ZOOM, (p.z0 * g.d) / p.d0));
        const cx = b.left + b.width / 2, cy = b.top + b.height / 2;
        const x = g.mx - cx - (z / p.z0) * (p.mx0 - cx - p.x0);
        const y = g.my - cy - (z / p.z0) * (p.my0 - cy - p.y0);
        setView(clampView(z, x, y));
        return;
      }
      const s = touch.current;
      if (!s || e.touches.length !== 1) return;
      const t = e.touches[0];
      if (!s.moved && Math.hypot(t.clientX - s.x, t.clientY - s.y) > 8) {
        s.moved = true;
        window.clearTimeout(s.long);
        send({ t: "button", b: 0, down: true });
      }
      if (s.moved) move(t.clientX, t.clientY);
    };
    const onTouchEnd = (e: React.TouchEvent) => {
      lastTouch.current = Date.now();
      // No mouse events after it (see fromTouch).
      if (e.cancelable) e.preventDefault();
      if (pinch.current) {
        // Done when the last finger is up; the one left isn't a click.
        if (e.touches.length === 0) pinch.current = null;
        return;
      }
      const s = touch.current;
      touch.current = null;
      if (!s) return;
      window.clearTimeout(s.long);
      if (s.moved) {
        send({ t: "button", b: 0, down: false });
      } else {
        send({ t: "button", b: 0, down: true });
        send({ t: "button", b: 0, down: false });
      }
    };
    // The system took the touch over (a gesture): nothing stays pressed.
    const onTouchCancel = () => {
      lastTouch.current = Date.now();
      pinch.current = null;
      const s = touch.current;
      touch.current = null;
      if (!s) return;
      window.clearTimeout(s.long);
      if (s.moved) send({ t: "button", b: 0, down: false });
    };

    // A phone's keyboard types into a hidden box. What the box holds is kept
    // in step with what was sent: each change goes as the keys that make it
    // (the letters added, a Backspace for each one taken away). A keyboard
    // that builds a word up and corrects it as it goes (Chinese, Japanese and
    // Korean ones, swipe typing, some others) then types it once, as it shows
    // it; sending each step's text, as before, typed "hhehelhellhello".
    // The box starts with one character, so a delete always has something to
    // remove, and starts over after a line or when it gets long.
    const imeSent = useRef(" ");
    // A new connection's box is a new one, holding its one character.
    useEffect(() => { imeSent.current = " "; }, [connected]);
    const tap = (key: "Backspace" | "Enter") => {
      const code = scancodeFor(key) ?? 0;
      send({ t: "key", code, key, down: true });
      send({ t: "key", code, key, down: false });
    };
    const resetIme = (box: HTMLTextAreaElement) => {
      box.value = " ";
      box.setSelectionRange(1, 1);
      imeSent.current = " ";
    };
    const syncIme = (box: HTMLTextAreaElement) => {
      const now = box.value;
      const was = imeSent.current;
      let same = 0;
      while (same < now.length && same < was.length && now[same] === was[same]) same++;
      for (let i = was.length; i > same; i--) tap("Backspace");
      for (const ch of now.slice(same)) {
        if (ch === "\n") tap("Enter");
        else {
          send({ t: "text", ch, down: true });
          send({ t: "text", ch, down: false });
        }
      }
      imeSent.current = now;
    };
    const onImeInput = (e: React.FormEvent<HTMLTextAreaElement>) => {
      const box = e.currentTarget;
      const native = e.nativeEvent as InputEvent;
      syncIme(box);
      // An Enter that left no line break in the box (some keyboards) is still an Enter.
      if (native.inputType === "insertLineBreak" && !box.value.includes("\n")) tap("Enter");
      if (native.isComposing) return;
      if (native.inputType === "insertLineBreak" || box.value === "" || box.value.includes("\n") || box.value.length > 200) resetIme(box);
    };
    // Keys that type nothing (Tab, Esc, the arrows, F1-F12, Delete…), and any
    // key held with Ctrl, Alt or Meta, go as keys, as the canvas sends them;
    // the box keeps the focus (Tab would move it away, and the keys after it
    // were lost; on Android, Esc too). What types text comes through the box
    // (above). A phone's keys have no code (no scan code): found from the key.
    const onImeKey = (down: boolean) => (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      const n = e.nativeEvent;
      if (n.isComposing || n.keyCode === 229 || e.key === "Unidentified" || e.key === "Process" || e.key === "Dead") return;
      if (e.key === "Backspace" || e.key === "Enter" || e.key === "Shift" || e.key === "CapsLock") return;
      if (staysHere(e, down)) return;
      const named = e.key.length > 1;
      const held = (e.ctrlKey || e.altKey || e.metaKey) && !e.getModifierState("AltGraph");
      if (!named && !held) return;
      const code = scancodeFor(e.code || codeForKey(e.key));
      if (code === null) return;
      send({ t: "key", code, key: e.key, down });
      e.preventDefault();
    };

    // data-remote-keys: keys typed here are the remote desktop's, so the
    // app's own shortcuts (Ctrl+Tab between tabs) leave them alone.
    return (
      <div ref={boxRef} data-remote-keys="" className="theme-dark relative flex-1 min-h-0 w-full flex items-center justify-center bg-black overflow-hidden">
        <canvas
          ref={canvasRef}
          tabIndex={0}
          aria-label={t("Remote desktop")}
          className="outline-none touch-none"
          style={fit ? { width: fit.w, height: fit.h, cursor, transform: view.z === 1 ? undefined : `translate(${view.x}px, ${view.y}px) scale(${view.z})`, transformOrigin: "center" } : { display: "none" }}
          onMouseMove={onMouseMove}
          onMouseDown={onMouseDown}
          onMouseUp={onMouseUp}
          onWheel={onWheel}
          onKeyDown={onKey(true)}
          onKeyUp={onKey(false)}
          onBlur={onBlur}
          onContextMenu={(e) => e.preventDefault()}
          onTouchStart={onTouchStart}
          onTouchMove={onTouchMove}
          onTouchEnd={onTouchEnd}
          onTouchCancel={onTouchCancel}
        />
        {connected && !painted && (
          <div className="absolute inset-0 flex items-center justify-center gap-2 text-[12px] text-zinc-500 pointer-events-none" role="status">
            <Loader2 size={14} className="animate-spin-brief" />
            {t("Waiting for the desktop…")}
          </div>
        )}
        {IS_MOBILE && connected && (
          <>
            <textarea
              ref={imeRef}
              aria-label={t("Type on the remote desktop")}
              defaultValue=" "
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              onInput={onImeInput}
              onKeyDown={onImeKey(true)}
              onKeyUp={onImeKey(false)}
              onFocus={(e) => {
                typing.current = true;
                // Typing goes on at the end of what the box holds.
                const end = e.currentTarget.value.length;
                e.currentTarget.setSelectionRange(end, end);
              }}
              onBlur={() => { typing.current = false; windowsKeyHeld.current = false; send({ t: "releaseall" }); }}
              className="absolute opacity-0 w-px h-px -left-10 top-0"
            />
            <button
              type="button"
              onClick={() => {
                // Closed with Back, the box keeps its focus: focusing it again
                // is what brings the keyboard back.
                const t = imeRef.current;
                if (!t) return;
                if (document.activeElement !== t) t.focus();
                else {
                  // At once, the keyboard would go and not come back.
                  t.blur();
                  window.setTimeout(() => t.focus(), 60);
                }
              }}
              aria-label={t("Show the keyboard")}
              className="absolute right-3 bottom-3 w-11 h-11 rounded-full bg-zinc-800/90 border border-white/10 text-zinc-200 flex items-center justify-center shadow-lg"
            >
              <Keyboard size={18} />
            </button>
          </>
        )}
      </div>
    );
  },
);

export default RemoteScreen;

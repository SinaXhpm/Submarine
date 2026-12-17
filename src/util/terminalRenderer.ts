import { CanvasAddon } from '@xterm/addon-canvas';
import { WebglAddon } from '@xterm/addon-webgl';
import type { Terminal } from '@xterm/xterm';
import { IS_MOBILE } from './platform';

const MAX_WEBGL_TERMINALS = 8;
let activeWebgl = 0;
let webglSupported: boolean | undefined;
const idleWebgl = new Set<() => void>();

function supportsWebgl(): boolean {
  if (webglSupported === undefined) {
    const gl = document.createElement('canvas').getContext('webgl2');
    webglSupported = !!gl;
    gl?.getExtension('WEBGL_lose_context')?.loseContext();
  }
  return webglSupported;
}

export function terminalRenderer(term: Terminal, refit: () => void) {
  let webgl: WebglAddon | undefined;
  let canvas: CanvasAddon | undefined;
  let webglFailed = false;
  let releaseTimer: number | undefined;

  const release = () => {
    window.clearTimeout(releaseTimer);
    idleWebgl.delete(release);
    if (!webgl) return;
    const addon = webgl;
    webgl = undefined;
    activeWebgl--;
    // addon-webgl 0.18 removes the canvas but leaves its context alive (xterm.js #6068).
    const gl = (addon as unknown as { _renderer?: { _gl?: WebGL2RenderingContext } })._renderer?._gl;
    addon.dispose();
    if (gl && !gl.isContextLost()) gl.getExtension('WEBGL_lose_context')?.loseContext();
  };

  const useCanvas = () => {
    if (canvas) return;
    const addon = new CanvasAddon();
    try {
      term.loadAddon(addon);
      canvas = addon;
    } catch {
      addon.dispose(); // Keep xterm's DOM renderer.
    }
  };

  return {
    setVisible(visible: boolean) {
      // A phone or tablet keeps xterm's own DOM renderer for now: WebGL is
      // only tested on the desktop so far.
      if (IS_MOBILE) return;
      window.clearTimeout(releaseTimer);
      idleWebgl.delete(release);
      if (!visible) {
        // Keep the context through quick tab switches, not for the lifetime of a hidden session.
        if (webgl) {
          idleWebgl.add(release);
          releaseTimer = window.setTimeout(release, 750);
        }
        return;
      }
      if (webgl || webglFailed) return;
      if (!supportsWebgl()) {
        webglFailed = true;
        useCanvas();
        return;
      }
      if (activeWebgl >= MAX_WEBGL_TERMINALS) {
        idleWebgl.values().next().value?.();
      }
      if (activeWebgl < MAX_WEBGL_TERMINALS) {
        canvas?.dispose();
        canvas = undefined;
        let addon: WebglAddon | undefined;
        try {
          addon = new WebglAddon();
          term.loadAddon(addon);
          webgl = addon;
          activeWebgl++;
          addon.onContextLoss(() => {
            if (!webgl || webgl !== addon) return;
            webglFailed = true;
            release();
            useCanvas();
            refit();
          });
          return;
        } catch {
          addon?.dispose();
          webglFailed = true;
        }
      }
      useCanvas();
    },
    dispose() {
      release();
    },
  };
}

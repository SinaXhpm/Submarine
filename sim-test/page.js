// In the test build only: runs what run.mjs asks for and sends the answer back.
(() => {
  const HOST = "http://127.0.0.1:8787", boot = Math.random().toString(36).slice(2);
  const S = (window.__sim = { boot, errs: [], sizes: [], t0: Date.now() });
  addEventListener("error", (e) => S.errs.push(String(e.message)));
  addEventListener("unhandledrejection", (e) => S.errs.push("promise: " + String(e.reason).slice(0, 200)));
  const note = (why) => {
    const v = window.visualViewport, last = S.sizes.at(-1);
    const n = [innerWidth, innerHeight, Math.round(v?.width ?? 0), Math.round(v?.height ?? 0), Math.round(v?.pageTop ?? 0)];
    if (!last || String(last.n) !== String(n)) S.sizes.push({ t: Date.now() - S.t0, why, n });
  };
  note("start"); addEventListener("resize", () => note("resize")); addEventListener("DOMContentLoaded", () => note("loaded"));
  visualViewport?.addEventListener("resize", () => note("vv")); visualViewport?.addEventListener("scroll", () => note("vvscroll"));
  (async () => {
    for (;;) {
      try {
        const c = await (await fetch(`${HOST}/page?boot=${boot}`)).json();
        if (!c.js) continue;
        let v; try { v = await (0, eval)(c.js); } catch (e) { v = { __err: String((e && e.stack) || e).slice(0, 500) }; }
        await fetch(`${HOST}/done?id=${c.id}`, { method: "POST", body: JSON.stringify(v ?? null) });
      } catch { await new Promise((r) => setTimeout(r, 300)); }
    }
  })();
})();

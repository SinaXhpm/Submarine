// node run.mjs PHONE OUT: drives the app in a booted simulator. PHONE is "duo" or "phone".
// Env: UDID, DUOCTL (path), MODULES (folder with node_modules/ssh2), HOSTKEY (file), VARIANT (name in the output).
import http from "node:http";
import { execFile } from "node:child_process";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { promisify } from "node:util";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { startSsh } from "./ssh.mjs";
const sh = promisify(execFile), sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const HERE = dirname(fileURLToPath(import.meta.url)), [PHONE, OUT] = process.argv.slice(2);
const { UDID, DUOCTL, MODULES, HOSTKEY, VARIANT = "app", APP_ID = "com.sinaxhpm.submarine" } = process.env;
mkdirSync(OUT, { recursive: true });
const lines = [], t0 = Date.now();
const say = (s) => { const l = `[${((Date.now() - t0) / 1000).toFixed(0)}s] ${s}`; console.log(l); lines.push(l); writeFileSync(join(OUT, `${VARIANT}.txt`), lines.join("\n") + "\n"); };
const AUDIT = readFileSync(join(HERE, "audit.js"), "utf8").replace(/^\/\/.*\n/, "");

// ── the page's bridge ──
let seq = 1, queue = [], waiting = null, boot = null; const open = new Map();
http.createServer((q, r) => {
  const u = new URL(q.url, "http://x"); const head = { "Access-Control-Allow-Origin": "*", "Cache-Control": "no-store", "Content-Type": "application/json" };
  if (u.pathname === "/page") {
    boot = u.searchParams.get("boot"); waiting?.end("{}"); r.writeHead(200, head);
    const next = queue.shift(); if (next) { waiting = null; return r.end(JSON.stringify(next)); }
    waiting = r; r.on("close", () => { if (waiting === r) waiting = null; }); setTimeout(() => { if (waiting === r) { waiting = null; r.end("{}"); } }, 15000); return;
  }
  if (u.pathname === "/done") { let b = ""; q.on("data", (d) => (b += d)); q.on("end", () => { r.writeHead(200, head); r.end("{}"); const f = open.get(Number(u.searchParams.get("id"))); open.delete(Number(u.searchParams.get("id"))); f?.(JSON.parse(b || "null")); }); return; }
  r.writeHead(404, head); r.end("{}");
}).listen(8787, "127.0.0.1");
const js = (code, ms = 20000) => new Promise((done) => {
  const c = { id: seq++, js: code }; const t = setTimeout(() => { open.delete(c.id); queue = queue.filter((x) => x !== c); done({ __err: "no answer from the page" }); }, ms);
  open.set(c.id, (v) => { clearTimeout(t); done(v); });
  if (waiting) { const w = waiting; waiting = null; w.end(JSON.stringify(c)); } else queue.push(c);
});
const until = async (cond, ms = 15000) => { for (const t = Date.now(); Date.now() - t < ms;) { if ((await js(`!!(${cond})`, 5000)) === true) return true; await sleep(250); } return false; };
const button = (s) => `[...document.querySelectorAll('button')].find(b => (b.title||b.getAttribute('aria-label')||b.textContent||'').trim().startsWith(${JSON.stringify(s)}) && b.checkVisibility())`;
const click = (sel) => js(`(() => { const e = ${sel}; if (!e) return 'none'; e.click(); return 'ok'; })()`);
const fill = (sel, v) => js(`(() => { const i = ${sel}; if (!i) return 'none'; Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(i, ${JSON.stringify(v)}); i.dispatchEvent(new Event('input', { bubbles: true })); return 'ok'; })()`);

// ── the phone ──
const duo = async (...a) => { try { return (await sh(DUOCTL, ["-d", UDID, ...a.map(String)], { timeout: 60000 })).stdout; } catch (e) { return "FAILED " + (e.stderr || e.message).trim().slice(0, 300); } };
const simctl = async (...a) => { try { return (await sh("xcrun", ["simctl", ...a], { timeout: 60000 })).stdout; } catch (e) { return "FAILED " + (e.stderr || e.message).trim().slice(0, 300); } };
const state = async () => { const s = await duo("state"); try { return JSON.parse(s); } catch { return { raw: s }; } };
const shot = async (name) => { const f = join(OUT, `${VARIANT}-${name}.png`); const r = PHONE === "duo" ? await duo("screenshot", f) : await simctl("io", UDID, "screenshot", f); if (r.startsWith("FAILED")) say(`  picture ${name}: ${r}`); };
const PAGE = `(() => { const p = document.createElement('div'); p.style.cssText = 'position:fixed;visibility:hidden;padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)'; document.body.append(p); const c = getComputedStyle(p); const insets = [c.paddingTop, c.paddingRight, c.paddingBottom, c.paddingLeft].map(parseFloat); p.remove(); const v = visualViewport, r = document.getElementById('root').getBoundingClientRect(); return { inner: [innerWidth, innerHeight], visible: [Math.round(v.width), Math.round(v.height)], pageTop: Math.round(v.pageTop), scale: v.scale, root: [Math.round(r.top), Math.round(r.height)], insets, screen: [screen.width, screen.height], menu: (() => { const a = document.querySelector('aside')?.getBoundingClientRect(); return !a ? 'none' : a.height > a.width ? 'side' : 'bottom'; })(), tabs: (() => { const b = [...document.querySelectorAll('button')].find(b => (b.title || '').startsWith('SFTP')); return b ? b.getBoundingClientRect().height > 0 : null; })(), focus: document.activeElement?.className?.toString().slice(0, 30) || document.activeElement?.tagName }; })()`;
const TERM = `(() => { const s = document.querySelector('.xterm-screen'); if (!s) return null; const rows = [...document.querySelectorAll('.xterm-rows > div')], box = document.querySelector('.xterm').parentElement.getBoundingClientRect(), v = visualViewport; const seen = rows.filter(r => { const b = r.getBoundingClientRect(); return b.top >= box.top - 2 && b.top >= v.offsetTop - 2 && b.bottom <= Math.min(box.bottom, v.offsetTop + v.height) + 2 && r.textContent.trim(); }); const b = s.getBoundingClientRect(); return { same: document.querySelector('.xterm').dataset.mark === 'same', rows: rows.length, seen: seen.length, last: seen.at(-1)?.textContent.trim() ?? null, size: [Math.round(b.width), Math.round(b.height)], top: Math.round(b.top - v.offsetTop) }; })()`;
const audit = async (name) => { await sleep(500); const a = await js(AUDIT); say(`  ${name}: ${Array.isArray(a) ? (a.length ? a.slice(0, 10).join(" | ") : "ok") : JSON.stringify(a)}`); await shot(name.replace(/[^\w-]+/g, "-")); };
// Where the page's top left corner is on the screen: a tap in the middle, and where the page saw it.
let corner = null;
const locate = async () => {
  const s = await state(); if (!s.sizePoints) return say("  no screen size: " + JSON.stringify(s)); const [w, h] = s.sizePoints; const x = Math.round(w / 2), y = Math.round(h / 3);
  await js(`(() => { window.__tap = null; const stop = (e) => { const t = e.touches?.[0] ?? e; window.__tap ??= [t.clientX, t.clientY]; e.preventDefault(); e.stopImmediatePropagation(); }; const kinds = ['pointerdown','touchstart','touchend','mousedown','click']; kinds.forEach(k => addEventListener(k, stop, { capture: true, passive: false })); setTimeout(() => kinds.forEach(k => removeEventListener(k, stop, { capture: true })), 6000); })()`);
  const r = await duo("tap", x, y); await sleep(400); const t = await js("window.__tap"); await js("new Promise(r => setTimeout(r, 4500))");
  corner = Array.isArray(t) ? [Math.round(x - t[0]), Math.round(y - t[1])] : null; say(`  the page starts at ${JSON.stringify(corner)} on a ${w}x${h} screen${corner ? "" : ` (tap: ${r.trim()}, page saw ${JSON.stringify(t)})`}`); return corner;
};
const tapPage = async (sel) => { const r = await js(`(() => { const e = ${sel}; if (!e) return null; const b = e.getBoundingClientRect(); return [b.left + b.width / 2, b.top + Math.min(b.height / 2, 60)]; })()`); if (!Array.isArray(r) || !corner) return "nothing to tap"; return (await duo("tap", Math.round(corner[0] + r[0]), Math.round(corner[1] + r[1]))).trim(); };

const POSES = { "closed-upright": ["close", "portrait"], "closed-sideways": ["close", "landscape"], "open-upright": ["open", "portrait"], "open-sideways": ["open", "landscape"], "half-open": ["half", "landscape"] };
const pose = async (name) => { const [fold, turn] = POSES[name]; const a = await duo(fold); const b = await duo("rotate", turn); await sleep(900); const s = await state(); const bad = [a, b].filter((x) => x.startsWith("FAILED")); return `${name}: ${s.activeScreen} ${s.hingeAngle}° ${s.orientation} ${JSON.stringify(s.sizePoints)}${bad.length ? " " + bad.join(" ") : ""}`; };
const step = async (name, f) => { say("## " + name); try { await f(); } catch (e) { say("  STEP FAILED " + (e.stack || e)); await shot("failed-" + name.replace(/[^\w-]+/g, "-")); } };

const ssh = await startSsh({ port: 2222, hostKey: readFileSync(HOSTKEY), modules: MODULES });
const unlock = async () => {
  await until("document.querySelector('input[type=password]') || [...document.querySelectorAll('button')].some(b => b.textContent.includes('Personal'))", 20000);
  if (!(await js("!!document.querySelector('input[type=password]')"))) await click("[...document.querySelectorAll('button')].find(b => b.textContent.includes('Personal'))");
  await until("document.querySelector('input[type=password]')", 5000); await fill("document.querySelector('input[type=password]')", "simtest-pass");
  await js("document.querySelector('input[type=password]').form ? document.querySelector('input[type=password]').form.requestSubmit() : document.querySelector('input[type=password]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))");
};
await step("start", async () => {
  if (PHONE === "duo") say("  " + (await pose("closed-upright")));
  say("  launch: " + (await simctl("launch", UDID, APP_ID)).trim());
  if (!(await until("document.getElementById('root')?.children.length", 60000))) { say("  THE PAGE NEVER ANSWERED"); await shot("start"); process.exit(1); }
  say("  sizes since the page loaded (width, height, visible width, visible height, scroll): " + JSON.stringify((await js("__sim.sizes")).map?.((s) => [s.t, s.why, ...s.n])));
  say("  user agent: " + (await js("navigator.userAgent"))); say("  page: " + JSON.stringify(await js(PAGE))); await shot("start");
});
await step("profile and servers", async () => {
  await js("localStorage.setItem('submarine-lang','en')");
  const FORM = "document.querySelector('input[aria-label=\"Profile name\"]')", HAS = "[...document.querySelectorAll('button')].some(b => b.textContent.includes('Personal'))";
  await until(FORM + " || " + HAS, 15000);
  if (await js("!!" + FORM)) {
  say("  name " + (await fill(`document.querySelector('input[aria-label="Profile name"]')`, "Personal")));
  for (const p of ["Password", "Confirm password"]) say(`  ${p} ` + (await fill(`document.querySelector('input[aria-label="${p}"]')`, "simtest-pass")));
  await audit("create-profile"); say("  create " + (await click(button("Create profile"))));
  say("  opened " + (await until(button("Add server"), 60000)));
  } else say("  a profile is there already");
  const add = (name, extra = {}) => js(`window.__TAURI_INTERNALS__.invoke('add_server', ${JSON.stringify({ name, host: "127.0.0.1", port: 2222, username: "deploy", password: "simtest", credentialId: null, folderId: null, proxyType: "none", proxyHost: "", proxyPort: 1080, tunnels: [], authType: "custom_pass", keyId: null, autostart: false, mirrors: [], color: null, persist: true, ...extra })}).then(v => 'saved ' + v)`);
  for (const n of ["web-frontend-production-eu", "db-primary", "backup"]) say("  " + JSON.stringify(await add(n)));
  await js("setTimeout(() => location.reload(), 50)"); await sleep(2500); await unlock();
  say("  servers shown " + (await until("document.body.innerText.includes('db-primary')", 60000))); await audit("servers-first");
});
// The page should end above the home bar in every position, and have the menu that goes with its width.
const SIZE = { "closed-upright": [382, 644], "closed-sideways": [594, 432], "open-upright": [669, 835], "open-sideways": [867, 635], "half-open": [867, 635] };
const judged = [];
const judge = (p, page, when) => {
  const [w, h] = SIZE[p] ?? []; if (!w) return ""; const wrong = [];
  if (page.inner[0] !== w) wrong.push(`width ${page.inner[0]} for ${w}`); if (page.inner[1] !== h) wrong.push(`height ${page.inner[1]} for ${h}`);
  if (page.menu !== "none" && (page.inner[0] < 640) !== (page.menu === "bottom")) wrong.push(`the menu at the ${page.menu} at ${page.inner[0]} wide`);
  judged.push([when + " " + p, wrong]); return wrong.length ? " WRONG: " + wrong.join(", ") : " right";
};
if (PHONE === "duo" && !process.env.EXPERIMENT) await step("sizes over folds", async () => {
  say("  viewport: " + (await js("document.querySelector('meta[name=\"viewport\"]').content")));
  for (const p of ["closed-sideways", "closed-upright", "open-upright", "closed-upright", "open-sideways", "open-upright", "open-sideways", "closed-upright"]) {
    say("  " + (await pose(p))); await sleep(1500); const n = await js("__sim.sizes.length"); await sleep(1500); const page = await js(PAGE), more = (await js("__sim.sizes.length")) - n; if (more > 2) say("    FLIPPING: " + more + " sizes in 1.5 s"); say(`    page ${JSON.stringify(page.inner)} menu ${page.menu}${judge(p, page, "sizes")}`);
  }
});
// EXPERIMENT: the page set up in other ways, one after the other, each in a newly started app.
if (process.env.EXPERIMENT) {
  const WAYS = {
    "as it is": "",
    "height by css": "#root{height:100%!important}",
    "a bit taller": "html{min-height:calc(100% + 1px)}",
    "fixed": "html,body{height:100px!important;overflow:hidden}#root{position:fixed;inset:0;height:auto!important}",
  };
  const NOW = "({ inner: [innerWidth, innerHeight], doc: [document.documentElement.clientHeight, document.documentElement.scrollHeight, document.body.scrollHeight], root: document.getElementById('root').getBoundingClientRect().height, y: scrollY, n: __sim.sizes.length })";
  let fold = "close", turn = "portrait"; const sum = {};
  const go = async (p) => { const [f, t] = POSES[p]; for (let i = 0; i < 3; i++) { if (f !== fold || i) await duo(f); if (t !== turn || i) await duo("rotate", t); fold = f; turn = t; const s = await state(); if ((s.activeScreen === "cover") === (f === "close") && s.orientation === t) return true; } return false; };
  for (const round of [1, 2]) for (const name of process.env.EXPERIMENT.split(",")) await step(`${name}, round ${round}`, async () => {
    await go("closed-upright"); await simctl("terminate", UDID, APP_ID); await sleep(800); await simctl("launch", UDID, APP_ID); await sleep(3000); await until("document.getElementById('root')?.children.length", 40000); await unlock();
    say("  open " + (await until("document.body.innerText.includes('db-primary')", 30000)));
    await js(`(() => { const s = document.createElement('style'); s.id = 'way'; s.textContent = ${JSON.stringify(WAYS[name])}; document.head.append(s); })()`); await sleep(500); say("  start " + JSON.stringify(await js(NOW)));
    for (const p of ["closed-sideways", "open-sideways", "open-upright", "closed-upright", "open-upright", "open-sideways", "closed-sideways", "closed-upright"]) {
      const ok = await go(p); await sleep(1200); const a = await js(NOW); await sleep(1800); const b = await js(NOW); const right = String(b.inner) === String(SIZE[p]);
      say(`  ${p}${ok ? "" : " NOT REACHED"}: ${JSON.stringify(b)} ${right ? "right" : "WRONG, should be " + SIZE[p]}${b.n - a.n > 2 ? " FLIPPING, " + (b.n - a.n) + " sizes in 1.8 s" : ""}`);
      if (ok) { const x = (sum[name] ??= [0, 0]); x[1]++; if (right) x[0]++; }
      if (round === 1 && ["open-upright", "closed-upright"].includes(p)) await shot(`way-${name.replace(/ /g, "-")}-${p}`);
    }
    say("  sizes " + JSON.stringify((await js("__sim.sizes")).map?.((s) => [s.t, s.why, ...s.n]).slice(-60)));
  });
  say("## result"); for (const [name, [r, n]] of Object.entries(sum)) say(`  ${name}: ${r} of ${n} right`); process.exit(0);
}
const poses = PHONE === "duo" ? Object.keys(POSES) : ["as-is"];
if (process.env.QUICK !== "1") for (const p of poses) await step("pages " + p, async () => {
  if (PHONE === "duo") say("  " + (await pose(p))); const page = await js(PAGE); say("  page: " + JSON.stringify(page) + judge(p, page, "pages"));
  for (const v of ["Servers", "Logins", "Library", "Settings"]) { await click(button(v)); await audit(`${p}-${v.toLowerCase()}`); }
  await click(button("Servers"));
});
await step("terminal", async () => {
  if (PHONE === "duo") say("  " + (await pose("closed-upright")));
  say("  open " + (await click("[...document.querySelectorAll('h3')].find(h => h.textContent.includes('web-frontend'))")));
  // A click by script counts as a key there, and the box takes none in its first half second.
  if (await until(button("Accept"), 15000)) { await sleep(900); say("  host key " + (await click(button("Accept")))); }
  say("  prompt " + (await until("document.querySelector('.xterm-rows')?.textContent.includes('deploy@web')", 30000)));
  await js("document.querySelector('.xterm') && (document.querySelector('.xterm').dataset.mark = 'same')"); await sleep(800);
  say("  " + JSON.stringify(await js(TERM))); await audit("terminal-first");
});
const report = async (tag, p0) => { const t = await js(TERM), p = await js(PAGE); if (p0) say("  sizes:" + judge(p0, p, "terminal")); say(`  ${tag}: terminal ${JSON.stringify(t)}`); say(`    page ${JSON.stringify(p)} server was told ${JSON.stringify(ssh.seen.sizes.at(-1))} (${ssh.seen.sizes.length} sizes, ${ssh.seen.logins} logins, ${ssh.seen.shells} shells)`); };
const keys = async (tag) => {
  if (!(await locate())) return; const before = ssh.seen.keys.length; say("  tap the terminal: " + (await tapPage("document.querySelector('.xterm-screen')")));
  const up = await until("visualViewport.height < innerHeight - 80 || innerHeight < 420", 6000); await sleep(1200); await report(`${tag} keyboard ${up ? "up" : "NOT UP"}`); await shot(`${tag}-keyboard`);
  // Any key of the middle row: what counts is that one arrives and what the page does then.
  const s = await state(); if (s.sizePoints) { const [w, h] = s.sizePoints, p = await js(PAGE); const top = corner[1] + p.visible[1] + (p.inner[1] === p.visible[1] ? 0 : 0); await duo("tap", Math.round(w * 0.4), Math.round(top + (h - top) * 0.45)); await sleep(900); }
  say(`  the server got ${JSON.stringify(ssh.seen.keys.slice(before))}`); await report(`${tag} after a key`); await shot(`${tag}-after-key`);
};
if (PHONE === "duo") {
  await step("terminal over folds", async () => { for (const p of ["open-sideways", "closed-upright", "open-upright", "closed-sideways", "half-open", "closed-upright"]) { say("  " + (await pose(p))); await report(p, p); await shot("term-" + p); } });
  for (const p of ["closed-upright", "closed-sideways", "open-upright", "open-sideways"]) await step("keyboard " + p, async () => { await js("document.activeElement?.blur()"); await sleep(600); say("  " + (await pose(p))); await keys("kbd-" + p); await js("document.activeElement?.blur()"); await sleep(1200); const back = await js(PAGE); say("  keyboard gone: page " + JSON.stringify(back.inner) + " menu " + back.menu + " tabs " + back.tabs + judge(p, back, "after the keyboard")); });
  await step("fold with the keyboard up", async () => { let i = 0; for (const p of ["closed-upright", "open-sideways", "closed-upright", "open-upright", "closed-sideways", "open-sideways", "closed-upright", "open-sideways", "closed-sideways"]) { i++; await js("document.querySelector('.xterm-helper-textarea')?.focus()"); const n = ssh.seen.sizes.length, k = await js("__sim.sizes.length"); say("  " + (await pose(p)));
    // What iOS says is visible, and how tall the app is, over three seconds.
    const seen = await js("(async () => { const r = []; for (let i = 0; i < 12; i++) { r.push([Math.round(visualViewport.height), Math.round(document.getElementById('root').getBoundingClientRect().height)]); await new Promise(f => setTimeout(f, 250)); } return r; })()");
    const told = await js("__sim.sizes.slice(" + Number(k) + ").map(s => s.why + ' ' + s.n.join(','))"); say("    visible, app: " + JSON.stringify(seen)); say("    events: " + JSON.stringify(told));
    if (!Array.isArray(seen) || seen.at(-1)[1] < 100) say("    APP GONE in fold " + i + " " + p); if (Array.isArray(seen) && seen.some((x) => x[0] < 150)) say("    iOS TOLD A WRONG HEIGHT in fold " + i + ": " + seen.at(-1)[0] + ", the app took " + seen.at(-1)[1]);
    await report(p, p); say("    " + (ssh.seen.sizes.length - n) + " sizes sent to the server in this fold"); await shot("kbd-fold-" + i + "-" + p); } });
  // Should the bottom still go missing: what brings it back?
  if (judged.some(([, w]) => w.some((x) => x.startsWith("height")))) await step("what brings the bottom back", async () => {
    await js("document.activeElement?.blur()"); await sleep(800);
    const tries = { "a taller page for a moment": "(async () => { const s = document.documentElement.style; s.height = 'calc(100% + 40px)'; await new Promise(r => setTimeout(r, 300)); s.height = ''; })()", "a scroll to the top": "scrollTo(0, 0)", "another scale for a moment": "(async () => { const m = document.querySelector('meta[name=\"viewport\"]'), c = m.content; m.content = c.replace('initial-scale=1.0', 'initial-scale=1.001'); await new Promise(r => setTimeout(r, 300)); m.content = c; })()" };
    for (const p of ["open-sideways", "closed-upright", "open-upright"]) { say("  " + (await pose(p))); await sleep(1000); say("    height " + (await js("innerHeight")) + " for " + SIZE[p][1]); if ((await js("innerHeight")) === SIZE[p][1]) continue; for (const [name, code] of Object.entries(tries)) { await js(code); await sleep(700); say(`    ${name}: ${await js("innerHeight")}`); } }
  });
  await step("without the scroll fix", async () => { await js("document.activeElement?.blur()"); await sleep(600); say("  " + (await pose("closed-upright"))); await js("window.__scrollTo = window.scrollTo; window.scrollTo = () => {}"); await keys("nofix"); await js("window.scrollTo = window.__scrollTo; document.activeElement?.blur()"); });
}
await step("light appearance", async () => { say("  " + ((await simctl("ui", UDID, "appearance", "light")) || "set").trim()); if (PHONE === "duo") say("  " + (await pose("closed-upright"))); await sleep(1500); await shot("light-appearance"); await simctl("ui", UDID, "appearance", "dark"); });
await step("end", async () => { const bad = judged.filter(([, w]) => w.length); if (judged.length) say(`  sizes and menus: ${judged.length - bad.length} of ${judged.length} right${bad.map(([n, w]) => "\n    " + n + ": " + w.join(", ")).join("")}`); say("  page errors: " + JSON.stringify(await js("__sim.errs"))); say("  sizes: " + JSON.stringify((await js("__sim.sizes")).map?.((s) => [s.t, s.why, ...s.n]).slice(-40))); say("  ssh: " + JSON.stringify({ ...ssh.seen, sizes: ssh.seen.sizes.length })); });
process.exit(0);

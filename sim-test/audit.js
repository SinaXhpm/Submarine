// What leaves the screen, can't be seen or spills out of its button on the page shown now.
(() => {
  const W = innerWidth, H = document.getElementById("root").getBoundingClientRect().height, out = [];
  const scrolls = (el, ax) => { for (let p = el.parentElement; p; p = p.parentElement) { const o = getComputedStyle(p)[ax === "x" ? "overflowX" : "overflowY"]; if (/auto|scroll/.test(o) && (ax === "x" ? p.scrollWidth > p.clientWidth : p.scrollHeight > p.clientHeight)) return true; } return false; };
  for (const el of document.querySelectorAll("button,input,select,textarea,h1,h2,h3,[role=menu],[role=dialog]")) {
    if (el.closest(".xterm") || el.closest(".hidden")) continue;
    const r = el.getBoundingClientRect(); if (r.width < 2 || r.height < 2 || !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue;
    const name = (el.getAttribute("title") || el.getAttribute("aria-label") || el.textContent || el.tagName).trim().slice(0, 40);
    if ((r.right > W + 1 || r.left < -1) && !scrolls(el, "x")) out.push("x " + el.tagName + " '" + name + "' " + Math.round(r.left) + ".." + Math.round(r.right));
    if ((r.bottom > H + 1 || r.top < -1) && !scrolls(el, "y")) out.push("y " + el.tagName + " '" + name + "' " + Math.round(r.top) + ".." + Math.round(r.bottom) + " of " + Math.round(H));
  }
  for (const b of document.querySelectorAll('button')) { if (b.closest('.xterm') || b.disabled) continue; const r = b.getBoundingClientRect(); if (r.width < 2 || r.right < 0 || r.left > W || r.top > H || r.bottom < 0 || !b.checkVisibility({ checkVisibilityCSS: true }) || b.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) continue; out.push("unseen button '" + (b.title || b.getAttribute('aria-label') || b.textContent).trim().slice(0, 40) + "'"); }
  for (const b of document.querySelectorAll('button')) if (!b.closest('.xterm') && b.textContent.trim() && b.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) && b.clientHeight > 8 && (b.scrollHeight > b.clientHeight + 2 || b.scrollWidth > b.clientWidth + 2) && getComputedStyle(b).overflow === 'visible') out.push("text spills out of button '" + b.textContent.trim().slice(0, 40) + "' " + b.scrollWidth + 'x' + b.scrollHeight + ' in ' + b.clientWidth + 'x' + b.clientHeight);
  if (/crashed/.test(document.body.innerText)) out.push('PAGE CRASHED ' + document.body.innerText.match(/.*crashed[^]{0,140}/)[0]);
  const de = document.documentElement; if (de.scrollWidth > W + 1) out.push("page wider than the screen: " + de.scrollWidth);
  return out;
})()

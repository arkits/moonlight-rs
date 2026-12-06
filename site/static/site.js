// Progressive enhancement only: every page reads fine without this file.
(() => {
  // Menu button: opens the docs sidebar if there is one, else the header nav.
  const btn = document.querySelector(".menu-btn");
  const panel = document.querySelector(".sidebar") || document.querySelector(".site-nav");
  if (btn && panel) {
    btn.addEventListener("click", () => {
      const open = panel.classList.toggle("open");
      btn.setAttribute("aria-expanded", String(open));
    });
    panel.addEventListener("click", (e) => {
      if (e.target.closest("a")) { panel.classList.remove("open"); btn.setAttribute("aria-expanded", "false"); }
    });
  }

  // Copy buttons on code blocks. Prompt markers (.p) and comments (.c) are left out.
  for (const pre of document.querySelectorAll("pre")) {
    const b = document.createElement("button");
    b.className = "copy"; b.type = "button"; b.textContent = "Copy";
    b.addEventListener("click", async () => {
      const clone = pre.cloneNode(true);
      clone.querySelectorAll(".copy, .p, .c").forEach((n) => n.remove());
      const text = clone.textContent.split("\n").map((l) => l.trimEnd()).filter(Boolean).join("\n");
      try {
        await navigator.clipboard.writeText(text);
        b.textContent = "Copied"; b.classList.add("done");
      } catch { b.textContent = "Press ⌘C"; }
      setTimeout(() => { b.textContent = "Copy"; b.classList.remove("done"); }, 1400);
    });
    pre.appendChild(b);
  }

  // Tabs (platform pickers). Remembers the choice across pages for this viewer.
  const KEY = "mlrs-platform";
  let saved = null;
  try { saved = localStorage.getItem(KEY); } catch {}
  const groups = document.querySelectorAll(".tabs");
  const select = (name, store) => {
    for (const g of groups) {
      const tab = g.querySelector(`[role="tab"][data-tab="${name}"]`);
      if (!tab) continue;
      for (const t of g.querySelectorAll('[role="tab"]')) {
        const on = t === tab;
        t.setAttribute("aria-selected", String(on));
        t.tabIndex = on ? 0 : -1;
        g.querySelector(`#${t.getAttribute("aria-controls")}`).hidden = !on;
      }
    }
    if (store) try { localStorage.setItem(KEY, name); } catch {}
  };
  for (const g of groups) {
    g.addEventListener("click", (e) => {
      const t = e.target.closest('[role="tab"]');
      if (t) select(t.dataset.tab, true);
    });
  }
  if (!saved) {
    const p = (navigator.userAgentData?.platform || navigator.platform || "").toLowerCase();
    saved = p.includes("mac") ? "macos" : p.includes("win") ? "windows" : p.includes("linux") ? "linux" : null;
  }
  if (saved) select(saved, false);

  // Table of contents: highlight the section being read.
  const links = [...document.querySelectorAll(".toc a")];
  if (links.length && "IntersectionObserver" in window) {
    const byId = new Map(links.map((a) => [a.hash.slice(1), a]));
    const heads = [...byId.keys()].map((id) => document.getElementById(id)).filter(Boolean);
    const visible = new Set();
    const io = new IntersectionObserver((entries) => {
      for (const e of entries) e.isIntersecting ? visible.add(e.target.id) : visible.delete(e.target.id);
      const first = heads.find((h) => visible.has(h.id));
      if (!first) return;
      links.forEach((a) => a.classList.toggle("active", a === byId.get(first.id)));
    }, { rootMargin: "-64px 0px -65% 0px" });
    heads.forEach((h) => io.observe(h));
  }
})();

// Bars that grow when scrolled into view.
(() => {
  const els = document.querySelectorAll(".reveal");
  if (!els.length) return;
  if (!("IntersectionObserver" in window)) { els.forEach((e) => e.classList.add("in")); return; }
  const io = new IntersectionObserver((entries) => {
    for (const e of entries) if (e.isIntersecting) { e.target.classList.add("in"); io.unobserve(e.target); }
  }, { threshold: 0.25 });
  els.forEach((e) => io.observe(e));
})();

// The signal band: frames of video packets cross a lossy wire. Parity rebuilds
// up to two lost packets per frame (illustrative; real frames carry 20 % parity
// in up to four blocks). Losing more costs a reference frame invalidation.
(() => {
  const root = document.getElementById("signal");
  if (!root) return;
  const canvas = root.querySelector("canvas");
  const ctx = canvas.getContext("2d");
  const out = Object.fromEntries([...root.querySelectorAll("[data-k]")].map((b) => [b.dataset.k, b]));
  const css = getComputedStyle(document.documentElement);
  const C = {
    accent: css.getPropertyValue("--accent").trim() || "#ffd38a",
    text: css.getPropertyValue("--text").trim() || "#f3eff9",
    danger: css.getPropertyValue("--danger").trim() || "#ff6f86",
    dim: css.getPropertyValue("--dim").trim() || "#8d87b0",
  };
  const ROWS = 8, PARITY = 2, CELL = 7, GAP = 3, STEP = CELL + GAP;
  const Z = { fec: 0.2, wire0: 0.38, wire1: 0.7, reasm: 0.72 };
  const reduce = matchMedia("(prefers-reduced-motion: reduce)").matches;

  let W = 0, H = 0, top = 0, dpr = 1;
  let frames = [], bits = [], tokens = [], noise = [];
  let n = 0;
  const stats = { frames: 0, lost: 0, rec: 0, rfi: 0 };

  function resize() {
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    W = canvas.clientWidth; H = canvas.clientHeight;
    canvas.width = Math.round(W * dpr); canvas.height = Math.round(H * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    top = Math.round((H - ROWS * STEP) / 2 + 6);
  }
  const speed = () => Math.max(70, W * 0.085);

  function emit() {
    const kf = n % 90 === 0;
    n++;
    const cols = kf ? 3 : 1;
    const cells = [];
    // Mostly sparse loss, occasionally a burst that overwhelms the parity.
    const burst = Math.random() < 0.01 ? 3 + (Math.random() * 2 | 0) : 0;
    const total = cols * ROWS;
    const lostIdx = new Set();
    for (let i = 0; i < total; i++) if (Math.random() < 0.014) lostIdx.add(i);
    for (let i = 0; i < burst; i++) lostIdx.add((Math.random() * total) | 0);
    for (let c = 0; c < cols; c++) for (let r = 0; r < ROWS; r++) {
      const i = c * ROWS + r;
      cells.push({ c, r, parity: r >= ROWS - PARITY, lostAt: lostIdx.has(i) ? Z.wire0 + 0.03 + Math.random() * (Z.wire1 - Z.wire0 - 0.08) : null, lost: false, flash: 0 });
    }
    frames.push({ x: -cols * STEP, cols, kf, cells, decided: false, dead: false, parityBudget: PARITY * cols });
  }

  function update(dt) {
    const v = speed();
    // Frame spacing: one column gap between frames.
    const last = frames[frames.length - 1];
    if (!last || last.x >= STEP * 1.1) emit();
    for (const f of frames) {
      f.x += v * dt;
      for (const cell of f.cells) {
        const cx = f.x + cell.c * STEP;
        if (cell.lostAt !== null && !cell.lost && cx > cell.lostAt * W) {
          cell.lost = true; stats.lost++;
          bits.push({ x: cx, y: top + cell.r * STEP, vy: 30 + Math.random() * 40, vx: v * 0.4, a: 1 });
        }
        if (cell.flash > 0) cell.flash = Math.max(0, cell.flash - dt * 1.6);
      }
      if (!f.decided && f.x > Z.reasm * W) {
        f.decided = true; stats.frames++;
        const lost = f.cells.filter((c) => c.lost);
        if (lost.length <= f.parityBudget) { lost.forEach((c) => (c.flash = 1)); stats.rec += lost.length; }
        else { f.dead = true; stats.rfi++; tokens.push({ x: f.x, life: 1 }); }
      }
    }
    frames = frames.filter((f) => f.x < W + 30);
    for (const b of bits) { b.y += b.vy * dt; b.vy += 220 * dt; b.x += b.vx * dt; b.a -= dt * 1.3; }
    bits = bits.filter((b) => b.a > 0);
    for (const t of tokens) t.x -= v * 3.2 * dt;
    tokens = tokens.filter((t) => t.x > -40);
    if (Math.random() < 0.6) noise.push({ x: (Z.wire0 + Math.random() * (Z.wire1 - Z.wire0)) * W, y: top - 8 + Math.random() * (ROWS * STEP + 16), a: 0.5 });
    for (const p of noise) p.a -= dt * 1.2;
    noise = noise.filter((p) => p.a > 0);
  }

  function rect(x, y, w, h, r) {
    ctx.beginPath();
    if (ctx.roundRect) ctx.roundRect(x, y, w, h, r); else ctx.rect(x, y, w, h);
  }

  function draw() {
    ctx.clearRect(0, 0, W, H);
    // Zone boundaries.
    ctx.strokeStyle = "rgba(196,184,255,0.16)"; ctx.setLineDash([3, 5]); ctx.lineWidth = 1;
    for (const z of [Z.wire0, Z.wire1]) { ctx.beginPath(); ctx.moveTo(Math.round(z * W) + 0.5, 34); ctx.lineTo(Math.round(z * W) + 0.5, H); ctx.stroke(); }
    ctx.setLineDash([]);
    // Static on the wire.
    for (const p of noise) { ctx.fillStyle = `rgba(255,255,255,${p.a * 0.25})`; ctx.fillRect(p.x, p.y, 1.5, 1.5); }

    const reasmX = Z.reasm * W;
    for (const f of frames) {
      if (f.x > reasmX) {
        // Reassembled: one solid frame per column, fading as it's presented.
        const t = Math.min(1, (f.x - reasmX) / (W - reasmX));
        for (let c = 0; c < f.cols; c++) {
          const x = f.x + c * STEP;
          ctx.globalAlpha = Math.max(0, 1 - t * 0.9);
          if (f.dead) {
            ctx.strokeStyle = C.danger; ctx.lineWidth = 1;
            rect(x + 0.5, top + 0.5, CELL - 1, ROWS * STEP - GAP - 1, 2); ctx.stroke();
          } else {
            ctx.fillStyle = f.kf ? C.text : C.accent;
            rect(x, top, CELL, (ROWS - PARITY) * STEP - GAP, 2); ctx.fill();
          }
        }
        ctx.globalAlpha = 1;
        for (const cell of f.cells) if (cell.flash > 0) {
          const x = f.x + cell.c * STEP + CELL / 2, y = top + cell.r * STEP + CELL / 2;
          ctx.strokeStyle = C.accent; ctx.globalAlpha = cell.flash; ctx.lineWidth = 1.5;
          ctx.beginPath(); ctx.arc(x, y, 4 + (1 - cell.flash) * 14, 0, Math.PI * 2); ctx.stroke();
          ctx.globalAlpha = 1;
        }
        continue;
      }
      if (f.kf) {
        ctx.fillStyle = C.dim; ctx.font = "10px 'JetBrains Mono', monospace";
        ctx.fillText("IDR", f.x, top - 8);
      }
      for (const cell of f.cells) {
        const x = f.x + cell.c * STEP, y = top + cell.r * STEP;
        if (cell.lost) {
          ctx.strokeStyle = C.danger; ctx.setLineDash([2, 2]); ctx.lineWidth = 1.2;
          rect(x + 0.5, y + 0.5, CELL - 1, CELL - 1, 1.5); ctx.stroke(); ctx.setLineDash([]);
          continue;
        }
        if (cell.parity) {
          // Parity appears once the host has computed it.
          const a = Math.max(0, Math.min(1, (f.x - Z.fec * W) / 40));
          if (a <= 0) continue;
          ctx.globalAlpha = a; ctx.strokeStyle = C.accent; ctx.lineWidth = 1.2;
          rect(x + 0.6, y + 0.6, CELL - 1.2, CELL - 1.2, 1.5); ctx.stroke(); ctx.globalAlpha = 1;
        } else {
          ctx.fillStyle = f.kf ? C.text : C.accent;
          rect(x, y, CELL, CELL, 1.5); ctx.fill();
        }
      }
    }
    for (const b of bits) {
      ctx.globalAlpha = Math.max(0, b.a); ctx.fillStyle = C.danger;
      rect(b.x, b.y, CELL, CELL, 1.5); ctx.fill();
    }
    ctx.globalAlpha = 1;
    // Reference frame invalidation requests travelling back to the host.
    ctx.font = "10px 'JetBrains Mono', monospace";
    for (const t of tokens) {
      const y = top + ROWS * STEP + 12;
      ctx.fillStyle = C.text;
      ctx.beginPath(); ctx.moveTo(t.x, y); ctx.lineTo(t.x + 5, y - 4); ctx.lineTo(t.x + 5, y + 4); ctx.fill();
      ctx.fillStyle = C.dim; ctx.fillText("invalidate ref", t.x + 10, y + 3.5);
    }
  }

  let shown = "";
  function report() {
    const s = `${stats.frames}|${stats.lost}|${stats.rec}|${stats.rfi}`;
    if (s === shown) return;
    shown = s;
    for (const k in out) out[k].textContent = String(stats[k]).padStart(k === "frames" ? 5 : 3, "0");
  }

  resize();
  if ("ResizeObserver" in window) new ResizeObserver(() => { resize(); if (reduce) draw(); }).observe(canvas);

  if (reduce) {
    // Settle into a representative still frame.
    for (let i = 0; i < 900; i++) update(1 / 60);
    draw(); report();
    return;
  }
  // Pre-fill so the band isn't empty on load.
  for (let i = 0; i < 480; i++) update(1 / 60);
  Object.assign(stats, { frames: 0, lost: 0, rec: 0, rfi: 0 });

  let visible = true, prev = 0, raf = 0;
  const loop = (ts) => {
    const dt = prev ? Math.min(0.05, (ts - prev) / 1000) : 1 / 60;
    prev = ts;
    update(dt); draw();
    report();
    raf = visible ? requestAnimationFrame(loop) : 0;
  };
  const start = () => { if (!raf && visible && !document.hidden) { prev = 0; raf = requestAnimationFrame(loop); } };
  if ("IntersectionObserver" in window) {
    new IntersectionObserver(([e]) => { visible = e.isIntersecting; start(); }).observe(root);
  }
  document.addEventListener("visibilitychange", () => { if (document.hidden) { cancelAnimationFrame(raf); raf = 0; } else start(); });
  start();
})();

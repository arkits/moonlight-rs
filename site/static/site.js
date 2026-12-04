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

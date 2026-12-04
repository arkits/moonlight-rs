#!/usr/bin/env python3
"""Builds the moonlight-rs website into site/_site. Standard library only.

    python3 site/build.py            # build
    python3 site/build.py --serve    # build, then serve on http://localhost:8000

Pages are HTML fragments in site/pages. Docs pages get the docs layout (sidebar,
table of contents from their <h2>s, prev/next links); add a new one by writing
pages/docs/<slug>.html and listing it in NAV below. `{{root}}` in a page expands
to the relative path of the site root, so links work under any Pages base path.
"""

import html
import re
import shutil
import sys
from pathlib import Path

SITE = Path(__file__).resolve().parent
OUT = SITE / "_site"
REPO = "https://github.com/arkits/moonlight-rs"
NAME = "moonlight-rs"

# (group, [(slug, title, description)]). The slug "" is /docs/ itself.
NAV = [
    ("Start here", [
        ("", "Introduction", "What moonlight-rs is, what works today, and where to go next."),
        ("installation", "Installation", "Build the client and host from source on macOS, Windows and Linux."),
        ("first-stream", "Your first stream", "Run a host, pair a client and start streaming in a few minutes."),
    ]),
    ("Client", [
        ("client", "Client app", "Discovering hosts, pairing, launching apps and the client's settings."),
        ("streaming", "While streaming", "Shortcuts, the stream toolbar, the stats overlay, frame pacing and CSV stats logs."),
    ]),
    ("Host", [
        ("host", "Running a host", "The host desktop app and the headless moonlight-host CLI."),
        ("host-pipeline", "Capture, encode & input", "How the host captures, encodes and injects input on each platform."),
        ("apps", "Apps & displays", "Per-display Desktop apps and custom apps in host.json."),
    ]),
    ("Internals", [
        ("protocol", "Protocol", "The GameStream protocol as moonlight-rs implements it: HTTP, pairing, RTSP, control, video, audio."),
        ("performance", "Performance", "Where the time goes, and how to measure it with moonlight-bench."),
        ("development", "Development", "Workspace layout, tests, Docker checks and CI."),
    ]),
    ("Help", [
        ("reference", "Reference", "Every CLI option and environment variable in one place."),
        ("troubleshooting", "Troubleshooting", "Permissions, stutter, and other things to check first."),
        ("roadmap", "Roadmap & status", "What is done, what is verified, and what is left."),
    ]),
]

GITHUB_ICON = '<svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27.68 0 1.36.09 2 .27 1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0016 8c0-4.42-3.58-8-8-8z"/></svg>'

LOGO = '<svg viewBox="0 0 32 32" aria-hidden="true"><defs><mask id="moon-m"><rect width="32" height="32" fill="#fff"/><circle cx="21" cy="11" r="10" fill="#000"/></mask></defs><circle cx="15" cy="17" r="11" fill="#f2b45c" mask="url(#moon-m)"/></svg>'


def shell(*, root, title, description, body, current, body_class=""):
    nav_items = [("docs/", "Docs", "docs"), ("docs/installation/", "Install", "install")]
    cur = ' aria-current="page"'
    nav = "".join(
        f'<a href="{root}{href}"{cur if key == current else ""}>{label}</a>'
        for href, label, key in nav_items
    )
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta name="description" content="{html.escape(description)}">
<meta property="og:title" content="{html.escape(title)}">
<meta property="og:description" content="{html.escape(description)}">
<meta property="og:type" content="website">
<meta name="theme-color" content="#0d0d0f">
<link rel="icon" href="{root}assets/favicon.svg" type="image/svg+xml">
<link rel="preload" href="{root}assets/fonts/InstrumentSans-Regular.woff2" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="{root}assets/fonts/InstrumentSans-SemiBold.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="{root}assets/style.css">
<script src="{root}assets/site.js" defer></script>
</head>
<body class="{body_class}">
<a class="skip" href="#main">Skip to content</a>
<header class="site-header">
  <div class="inner">
    <a class="brand" href="{root}" aria-label="{NAME} home">{LOGO}<span>moonlight<span class="rs">-rs</span></span></a>
    <button class="menu-btn" type="button" aria-expanded="false">Menu</button>
    <nav class="site-nav" aria-label="Site">
      {nav}
      <a class="gh" href="{REPO}">{GITHUB_ICON}GitHub</a>
    </nav>
  </div>
</header>
{body}
</body>
</html>
"""


def slugify(text):
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text).lower()
    return re.sub(r"[^a-z0-9]+", "-", text).strip("-")


def add_heading_ids(content):
    """Gives every h2/h3 an id and a hover anchor; returns (content, [(id, text)] for h2s)."""
    toc, seen = [], set()

    def repl(m):
        tag, attrs, inner = m.group(1), m.group(2) or "", m.group(3)
        idm = re.search(r'id="([^"]+)"', attrs)
        hid = idm.group(1) if idm else slugify(inner)
        base, n = hid, 2
        while hid in seen:
            hid, n = f"{base}-{n}", n + 1
        seen.add(hid)
        if not idm:
            attrs += f' id="{hid}"'
        if tag == "h2":
            toc.append((hid, re.sub(r"<[^>]+>", "", inner)))
        return f'<{tag}{attrs}>{inner}<a class="anchor" href="#{hid}" aria-label="Link to this section">#</a></{tag}>'

    content = re.sub(r"<(h[23])((?:\s[^>]*)?)>(.*?)</\1>", repl, content, flags=re.S)
    return content, toc


def wrap_tables(content):
    return re.sub(r"(<table\b.*?</table>)", r'<div class="table-wrap">\1</div>', content, flags=re.S)


def docs_page(index, flat):
    slug, title, desc, group = flat[index]
    root = "../" if slug == "" else "../../"
    src = SITE / "pages" / "docs" / f"{slug or 'index'}.html"
    content = src.read_text().replace("{{root}}", root)
    content, toc = add_heading_ids(wrap_tables(content))

    side = []
    for g, items in NAV:
        side.append(f'<div class="group">{g}</div>')
        for s, t, _ in items:
            href = f"{root}docs/{s + '/' if s else ''}"
            cur = ' aria-current="page"' if s == slug else ""
            side.append(f'<a href="{href}"{cur}>{t}</a>')

    toc_html = ""
    if len(toc) > 1:
        toc_html = '<div class="group">On this page</div>' + "".join(
            f'<a href="#{i}">{html.escape(t)}</a>' for i, t in toc
        )

    pager = []
    if index > 0:
        ps, pt = flat[index - 1][0], flat[index - 1][1]
        pager.append(f'<a class="prev" href="{root}docs/{ps + "/" if ps else ""}"><small>Previous</small>{pt}</a>')
    if index < len(flat) - 1:
        ns, nt = flat[index + 1][0], flat[index + 1][1]
        pager.append(f'<a class="next" href="{root}docs/{ns + "/" if ns else ""}"><small>Next</small>{nt}</a>')

    edit = f"{REPO}/edit/main/site/pages/docs/{slug or 'index'}.html"
    body = f"""<div class="docs">
  <nav class="sidebar" aria-label="Documentation">{''.join(side)}</nav>
  <main class="doc" id="main">
    <article>
      <div class="crumb">{group}</div>
      <h1>{title}</h1>
      <p class="lede">{desc}</p>
      {content}
    </article>
    <nav class="pager" aria-label="Pages">{''.join(pager)}</nav>
    <a class="edit" href="{edit}">Edit this page on GitHub</a>
  </main>
  <aside class="toc" aria-label="On this page">{toc_html}</aside>
</div>"""
    page_title = f"{title} · {NAME}"
    current = "install" if slug == "installation" else "docs"
    out = OUT / "docs" / slug / "index.html" if slug else OUT / "docs" / "index.html"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(shell(root=root, title=page_title, description=desc, body=body, current=current, body_class="docs-body"))


def plain_page(name, out_rel, title, description):
    depth = out_rel.count("/")
    root = "../" * depth
    content = (SITE / "pages" / name).read_text().replace("{{root}}", root)
    footer = f"""<footer class="site-footer"><div class="wrap">
  <span>moonlight-rs · GPL-3.0-or-later. Not affiliated with NVIDIA, Moonlight or Sunshine.</span>
  <span><a href="{root}docs/">Docs</a> · <a href="{REPO}">GitHub</a> · <a href="{REPO}/issues">Issues</a></span>
</div></footer>"""
    out = OUT / out_rel
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(shell(root=root, title=title, description=description, body=content + footer, current=None))


def build():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir()
    shutil.copytree(SITE / "static", OUT / "assets")
    (OUT / ".nojekyll").write_text("")

    flat = [(s, t, d, g) for g, items in NAV for s, t, d in items]
    for i in range(len(flat)):
        docs_page(i, flat)

    plain_page(
        "index.html", "index.html",
        "moonlight-rs: a Moonlight client and Sunshine-compatible host in Rust",
        "A game-streaming client and a Sunshine-compatible host, both written in Rust, "
        "sharing one implementation of the GameStream protocol.",
    )
    plain_page("404.html", "404.html", f"Not found · {NAME}", "This page doesn't exist.")
    # 404.html is served from any depth, so it needs absolute asset paths.
    p = OUT / "404.html"
    p.write_text(p.read_text().replace('href="assets/', 'href="/moonlight-rs/assets/')
                 .replace('src="assets/', 'src="/moonlight-rs/assets/')
                 .replace('href="docs/', 'href="/moonlight-rs/docs/')
                 .replace('href=""', 'href="/moonlight-rs/"'))

    pages = sorted(str(p.relative_to(OUT)) for p in OUT.rglob("*.html"))
    print(f"built {len(pages)} pages into {OUT}")


if __name__ == "__main__":
    build()
    if "--serve" in sys.argv:
        import functools
        import http.server

        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(OUT))
        print("serving on http://localhost:8000")
        http.server.ThreadingHTTPServer(("", 8000), handler).serve_forever()

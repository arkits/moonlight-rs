#!/usr/bin/env python3
"""Builds the moonlight-rs website into site/_site. Standard library only.

    python3 site/build.py            # build
    python3 site/build.py --serve    # build, then serve on http://localhost:8000

Pages are HTML fragments in site/pages. Docs pages get the docs layout (sidebar,
table of contents from their <h2>s, prev/next links); add a new one by writing
pages/docs/<slug>.html and listing it in NAV below. `{{root}}` in a page expands
to the relative path of the site root, so links work under any Pages base path.
"""

import datetime
import html
import json
import re
import subprocess
import shutil
import sys
from pathlib import Path

SITE = Path(__file__).resolve().parent
OUT = SITE / "_site"
REPO = "https://github.com/arkits/moonlight-rs"
# Where Pages serves the site. Canonical URLs, the sitemap and social cards use it.
SITE_URL = "https://arkits.github.io/moonlight-rs/"
NAME = "moonlight-rs"

# (group, [(slug, title, description)]). The slug "" is /docs/ itself.
NAV = [
    ("Start here", [
        ("", "Introduction", "What moonlight-rs is, what works today, and where to go next."),
        ("installation", "Installation", "Install nightly builds with one command, download them by hand, or build from source."),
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

LOGO = '<svg viewBox="0 0 32 32" aria-hidden="true"><defs><linearGradient id="tide-s" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#151a46"/><stop offset=".72" stop-color="#5a3c86"/><stop offset="1" stop-color="#c76a8a"/></linearGradient><radialGradient id="tide-m" cx=".4" cy=".35" r=".7"><stop offset="0" stop-color="#fffaf0"/><stop offset="1" stop-color="#ffd38a"/></radialGradient></defs><rect width="32" height="32" rx="8" fill="url(#tide-s)"/><path d="M0 18h32v6a8 8 0 0 1-8 8H8a8 8 0 0 1-8-8z" fill="#120e33"/><circle cx="16" cy="12.5" r="5.5" fill="url(#tide-m)"/><g fill="#ffe3b0"><rect x="11.5" y="20.5" width="9" height="1.6" rx=".8"/><rect x="13.5" y="23.4" width="6" height="1.6" rx=".8" opacity=".7"/><rect x="14.5" y="26.3" width="3.5" height="1.6" rx=".8" opacity=".45"/></g></svg>'


def shell(*, root, path, title, description, body, current, body_class="", head_extra="", jsonld=None, index=True):
    nav_items = [("docs/", "Docs", "docs"), ("docs/installation/", "Install", "install")]
    cur = ' aria-current="page"'
    nav = "".join(
        f'<a href="{root}{href}"{cur if key == current else ""}>{label}</a>'
        for href, label, key in nav_items
    )
    url = SITE_URL + path
    t, d = html.escape(title), html.escape(description)
    if index:
        meta = f"""<link rel="canonical" href="{url}">
<meta property="og:type" content="{'website' if path == '' else 'article'}">
<meta property="og:site_name" content="{NAME}">
<meta property="og:url" content="{url}">
<meta property="og:title" content="{t}">
<meta property="og:description" content="{d}">
<meta property="og:image" content="{SITE_URL}assets/og.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="moonlight-rs: game streaming, both ends, in Rust.">
<meta name="twitter:card" content="summary_large_image">"""
    else:
        meta = '<meta name="robots" content="noindex">'
    if jsonld:
        meta += '\n<script type="application/ld+json">' + json.dumps(jsonld, separators=(",", ":")).replace("</", "<\\/") + "</script>"
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta name="description" content="{html.escape(description)}">
{meta}
<meta name="theme-color" content="#0b0a1f">
<link rel="icon" href="{root}assets/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="{root}assets/apple-touch-icon.png">
{head_extra}<link rel="preload" href="{root}assets/fonts/InstrumentSans-Regular.woff2" as="font" type="font/woff2" crossorigin>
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
    path = f"docs/{slug}/" if slug else "docs/"
    crumbs = [("Home", SITE_URL), ("Docs", SITE_URL + "docs/")]
    if slug:
        crumbs.append((title, SITE_URL + path))
    jsonld = [
        {"@context": "https://schema.org", "@type": "TechArticle", "headline": title, "description": desc,
         "url": SITE_URL + path, "dateModified": modified(src), "inLanguage": "en",
         "isPartOf": {"@type": "WebSite", "name": NAME, "url": SITE_URL}},
        {"@context": "https://schema.org", "@type": "BreadcrumbList", "itemListElement": [
            {"@type": "ListItem", "position": i + 1, "name": n, "item": u} for i, (n, u) in enumerate(crumbs)]},
    ]
    SITEMAP.append((path, modified(src)))
    out.write_text(shell(root=root, path=path, title=page_title, description=desc, body=body, current=current,
                         body_class="docs-body", jsonld=jsonld))


def plain_page(name, out_rel, title, description, path, **kw):
    depth = out_rel.count("/")
    root = "../" * depth
    content = (SITE / "pages" / name).read_text().replace("{{root}}", root)
    footer = f"""<footer class="site-footer"><div class="wrap">
  <span>moonlight-rs · GPL-3.0-or-later. Not affiliated with NVIDIA, Moonlight or Sunshine.</span>
  <span><a href="{root}docs/">Docs</a> · <a href="{REPO}">GitHub</a> · <a href="{REPO}/issues">Issues</a></span>
</div></footer>"""
    out = OUT / out_rel
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(shell(root=root, path=path, title=title, description=description, body=content + footer,
                         current=None, **kw))


SITEMAP = []


def minify_css(css):
    """Strips comments and insignificant whitespace. Enough for a hand-written stylesheet."""
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    css = re.sub(r"\s+", " ", css)
    css = re.sub(r"\s*([{};,>])\s*", r"\1", css)
    css = re.sub(r":\s+", ":", css)  # also tightens "a :hover"-free selectors; no descendant pseudo selectors are written with a space
    return css.replace(";}", "}").strip()


def modified(src):
    """Last commit date of a source file, or today if it isn't committed yet."""
    try:
        d = subprocess.run(["git", "log", "-1", "--format=%cs", "--", str(src)], cwd=SITE,
                           capture_output=True, text=True, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        d = ""
    return d or datetime.date.today().isoformat()


def build():
    if OUT.exists():
        shutil.rmtree(OUT)
    OUT.mkdir()
    shutil.copytree(SITE / "static", OUT / "assets")
    css = OUT / "assets" / "style.css"
    css.write_text(minify_css(css.read_text()))
    (OUT / ".nojekyll").write_text("")
    # The installers are served from the site root:
    #   curl -fsSL https://arkits.github.io/moonlight-rs/install.sh | sh
    for script in ("install.sh", "install.ps1"):
        shutil.copy(SITE.parent / "scripts" / script, OUT / script)

    flat = [(s, t, d, g) for g, items in NAV for s, t, d in items]
    for i in range(len(flat)):
        docs_page(i, flat)

    home_desc = ("A Moonlight game-streaming client and a Sunshine-compatible host, both written in Rust "
                 "and sharing one GameStream implementation. Hardware decode, zero-copy rendering, HDR10.")
    home_ld = [
        {"@context": "https://schema.org", "@type": "WebSite", "name": NAME, "url": SITE_URL, "description": home_desc},
        {"@context": "https://schema.org", "@type": "SoftwareSourceCode", "name": NAME, "description": home_desc,
         "url": SITE_URL, "codeRepository": REPO, "programmingLanguage": "Rust",
         "license": "https://spdx.org/licenses/GPL-3.0-or-later.html",
         "runtimePlatform": ["macOS", "Windows", "Linux"],
         "keywords": "Moonlight, Sunshine, GameStream, game streaming, remote play, Rust, NVENC, VideoToolbox, HDR"},
    ]
    plain_page(
        "index.html", "index.html",
        "moonlight-rs · Moonlight client and Sunshine-compatible host in Rust",
        home_desc, "", jsonld=home_ld,
        head_extra=f'<link rel="preload" href="assets/fonts/InstrumentSerif-Italic.woff2" as="font" type="font/woff2" crossorigin>\n',
    )
    SITEMAP.insert(0, ("", modified(SITE / "pages" / "index.html")))
    plain_page("404.html", "404.html", f"Page not found · {NAME}", "This page doesn't exist.", "404.html", index=False)
    # 404.html is served from any depth, so it needs absolute asset paths.
    p = OUT / "404.html"
    p.write_text(p.read_text().replace('href="assets/', 'href="/moonlight-rs/assets/')
                 .replace('src="assets/', 'src="/moonlight-rs/assets/')
                 .replace('href="docs/', 'href="/moonlight-rs/docs/')
                 .replace('href=""', 'href="/moonlight-rs/"'))

    urls = "".join(f"<url><loc>{SITE_URL}{p}</loc><lastmod>{d}</lastmod></url>" for p, d in SITEMAP)
    (OUT / "sitemap.xml").write_text(
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        f'<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">{urls}</urlset>\n')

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

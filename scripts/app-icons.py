#!/usr/bin/env python3
"""Generate the client's app icons (crates/moonlight-app/assets/icons/*.svg).

Run from anywhere: `python3 scripts/app-icons.py`. The app embeds the SVGs and
rasterizes the one picked in Settings with resvg.

Grid follows Apple's macOS icon template: 1024x1024 canvas, 824x824 body
(100px margin), continuous-curvature corners, soft drop shadow beneath.
"""
import math, os, random

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "moonlight-app", "assets", "icons")
os.makedirs(OUT, exist_ok=True)
C, H = 512, 412  # center, half-size of icon body


def squircle(cx=C, cy=C, h=H, n=5.0, steps=160):
    pts = []
    for i in range(steps):
        t = 2 * math.pi * i / steps
        c, s = math.cos(t), math.sin(t)
        x = cx + h * math.copysign(abs(c) ** (2 / n), c)
        y = cy + h * math.copysign(abs(s) ** (2 / n), s)
        pts.append(f"{x:.1f},{y:.1f}")
    return "M" + " L".join(pts) + " Z"


SQ = squircle()


def wrap(name, defs, body, rim=0.22):
    """Common frame: shadow, clip to squircle, inner rim highlight."""
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024">
<title>{name}</title>
<defs>
  <clipPath id="sq"><path d="{SQ}"/></clipPath>
  <filter id="shadow" x="-20%" y="-20%" width="140%" height="140%">
    <feGaussianBlur in="SourceAlpha" stdDeviation="14"/>
    <feOffset dy="12"/>
    <feComponentTransfer><feFuncA type="linear" slope="0.32"/></feComponentTransfer>
    <feMerge><feMergeNode/><feMergeNode in="SourceGraphic"/></feMerge>
  </filter>
  <linearGradient id="rim" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#fff" stop-opacity="{rim}"/>
    <stop offset="0.45" stop-color="#fff" stop-opacity="0.04"/>
    <stop offset="1" stop-color="#fff" stop-opacity="{rim*0.45:.3f}"/>
  </linearGradient>
  <filter id="soft" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="28"/></filter>
  <filter id="softer" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="60"/></filter>
  <filter id="tiny" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="6"/></filter>
{defs}
</defs>
<g filter="url(#shadow)"><path d="{SQ}" fill="#000"/></g>
<g clip-path="url(#sq)">
{body}
</g>
<path d="{SQ}" fill="none" stroke="url(#rim)" stroke-width="4" clip-path="url(#sq)"/>
</svg>
"""


def stars(seed, n, box=(100, 100, 924, 924), rmax=4.2, color="#fff", avoid=None):
    rnd = random.Random(seed)
    out = []
    for _ in range(n):
        x = rnd.uniform(box[0] + 30, box[2] - 30)
        y = rnd.uniform(box[1] + 30, box[3] - 30)
        if avoid and math.hypot(x - avoid[0], y - avoid[1]) < avoid[2]:
            continue
        r = rnd.uniform(1.4, rmax)
        o = rnd.uniform(0.25, 0.9)
        out.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="{r:.1f}" fill="{color}" opacity="{o:.2f}"/>')
    return "\n".join(out)


def sparkle(x, y, s, color="#fff", o=1.0):
    """Four-point star."""
    k = s * 0.16
    d = (f"M{x},{y-s} C{x+k},{y-k} {x+k},{y-k} {x+s},{y} "
         f"C{x+k},{y+k} {x+k},{y+k} {x},{y+s} "
         f"C{x-k},{y+k} {x-k},{y+k} {x-s},{y} "
         f"C{x-k},{y-k} {x-k},{y-k} {x},{y-s} Z")
    return f'<path d="{d}" fill="{color}" opacity="{o}"/>'



def crescent(ox, oy, r, bx, by, br):
    """Exact path for circle(ox,oy,r) minus circle(bx,by,br)."""
    d = math.hypot(bx - ox, by - oy)
    a = (r * r - br * br + d * d) / (2 * d)
    h = math.sqrt(r * r - a * a)
    ux, uy = (bx - ox) / d, (by - oy) / d
    mx, my = ox + a * ux, oy + a * uy
    p1 = (mx - h * uy, my + h * ux)
    p2 = (mx + h * uy, my - h * ux)
    # outer arc p1->p2 the long way (away from bite); inner arc back along bite circle
    return (f"M{p1[0]:.2f} {p1[1]:.2f} A{r} {r} 0 1 1 {p2[0]:.2f} {p2[1]:.2f} "
            f"A{br} {br} 0 0 0 {p1[0]:.2f} {p1[1]:.2f} Z")


icons = []

# 1 ─ Amber Crescent: refined version of the current favicon ────────────────
C1 = crescent(480, 548, 262, 612, 420, 232)
icons.append(("01-amber-crescent", "Amber Crescent", """
  <radialGradient id="bg" cx="0.3" cy="0.2" r="1.05">
    <stop offset="0" stop-color="#2a2f55"/><stop offset="0.55" stop-color="#121427"/><stop offset="1" stop-color="#06070d"/>
  </radialGradient>
  <linearGradient id="moon" x1="0.15" y1="0.1" x2="0.75" y2="1">
    <stop offset="0" stop-color="#ffe6b8"/><stop offset="0.45" stop-color="#f5b85e"/><stop offset="1" stop-color="#d27a2c"/>
  </linearGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  {stars(1, 34, avoid=(480, 540, 330))}
  {sparkle(745, 300, 26, o=0.95)}
  {sparkle(690, 720, 14, o=0.6)}
  <path d="{C1}" fill="#f2a64a" opacity="0.6" filter="url(#softer)"/>
  <clipPath id="c1"><path d="{C1}"/></clipPath>
  <g clip-path="url(#c1)">
    <path d="{C1}" fill="url(#moon)"/>
    <circle cx="400" cy="660" r="44" fill="#b8641f" opacity="0.18"/>
    <circle cx="318" cy="520" r="26" fill="#b8641f" opacity="0.16"/>
    <circle cx="470" cy="760" r="20" fill="#b8641f" opacity="0.14"/>
  </g>
"""))

# 2 ─ Moonrise Display: moon breaks out of a screen ─────────────────────────
C2 = crescent(560, 400, 150, 640, 330, 128)
icons.append(("02-moonrise-display", "Moonrise Display", """
  <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#4b4fd0"/><stop offset="1" stop-color="#1b1a5c"/>
  </linearGradient>
  <linearGradient id="bezel" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#3a3d4d"/><stop offset="1" stop-color="#16171f"/>
  </linearGradient>
  <linearGradient id="screen" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#0d1240"/><stop offset="0.7" stop-color="#3b2a7a"/><stop offset="1" stop-color="#c0629a"/>
  </linearGradient>
  <linearGradient id="moon" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#fff7e6"/><stop offset="1" stop-color="#ffc56b"/>
  </linearGradient>
  <linearGradient id="stand" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#d9dbe6"/><stop offset="1" stop-color="#8d90a3"/>
  </linearGradient>
  <clipPath id="scr"><rect x="232" y="352" width="560" height="350" rx="22"/></clipPath>
  <clipPath id="above"><rect x="0" y="0" width="1024" height="352"/></clipPath>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  <ellipse cx="512" cy="260" rx="360" ry="200" fill="#8b8ff5" opacity="0.35" filter="url(#softer)"/>
  {stars(2, 16, box=(120, 120, 900, 330))}
  <!-- stand -->
  <path d="M452 722 L572 722 L594 806 L430 806 Z" fill="url(#stand)"/>
  <rect x="380" y="800" width="264" height="22" rx="11" fill="#c8cad6"/>
  <!-- monitor -->
  <rect x="210" y="330" width="604" height="394" rx="40" fill="url(#bezel)"/>
  <rect x="232" y="352" width="560" height="350" rx="22" fill="url(#screen)"/>
  <g clip-path="url(#scr)">
    {stars(3, 22, box=(232, 352, 792, 600))}
    <path d="M232 640 Q360 590 470 630 T792 610 L792 702 L232 702 Z" fill="#1d1546" opacity="0.9"/>
    <path d="M232 670 Q420 640 560 668 T792 660 L792 702 L232 702 Z" fill="#0b0a24"/>
  </g>
  <!-- moon: inside screen + popping out above bezel -->
  <path d="{C2}" fill="#ffd27a" opacity="0.75" filter="url(#soft)"/>
  <path d="{C2}" fill="url(#moon)"/>
  <rect x="210" y="330" width="604" height="394" rx="40" fill="none" stroke="#ffffff" stroke-opacity="0.18" stroke-width="3"/>
"""))

# 3 ─ Moonbeam: crescent emitting stream lines ───────────────────────────────
icons.append(("03-moonbeam", "Moonbeam", """
  <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#0b3a5c"/><stop offset="0.6" stop-color="#062237"/><stop offset="1" stop-color="#03111d"/>
  </linearGradient>
  <linearGradient id="moon" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#9ee8ff"/>
  </linearGradient>
  <linearGradient id="beam" x1="0" y1="0" x2="1" y2="0">
    <stop offset="0" stop-color="#bff3ff" stop-opacity="1"/><stop offset="1" stop-color="#3cc8ff" stop-opacity="0"/>
  </linearGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  <circle cx="380" cy="512" r="300" fill="#2fb7ff" opacity="0.28" filter="url(#softer)"/>
  {stars(4, 18, avoid=(380, 512, 300))}
  <path d="{crescent(360, 512, 240, 470, 512, 210)}" fill="url(#moon)"/>
  <rect x="470" y="380" width="380" height="36" rx="18" fill="url(#beam)"/>
  <rect x="510" y="494" width="330" height="36" rx="18" fill="url(#beam)"/>
  <rect x="470" y="608" width="380" height="36" rx="18" fill="url(#beam)"/>
"""))

# 4 ─ Lunar Pad: moon whose craters form a controller layout ────────────────
icons.append(("04-lunar-pad", "Lunar Pad", """
  <radialGradient id="bg" cx="0.5" cy="0.15" r="1">
    <stop offset="0" stop-color="#3a3f58"/><stop offset="1" stop-color="#0d0f18"/>
  </radialGradient>
  <radialGradient id="moon" cx="0.36" cy="0.3" r="0.8">
    <stop offset="0" stop-color="#fbf6ea"/><stop offset="0.6" stop-color="#ddd5c3"/><stop offset="1" stop-color="#9c9483"/>
  </radialGradient>
  <radialGradient id="crater" cx="0.62" cy="0.65" r="0.7">
    <stop offset="0" stop-color="#c9c0ac"/><stop offset="1" stop-color="#8e8574"/>
  </radialGradient>
  <filter id="dent" x="-20%" y="-20%" width="140%" height="140%">
    <feOffset dx="-4" dy="-6" in="SourceAlpha" result="o"/>
    <feGaussianBlur in="o" stdDeviation="4" result="b"/>
    <feComposite in="SourceAlpha" in2="b" operator="out" result="inner"/>
    <feFlood flood-color="#5d5546" flood-opacity="0.75"/><feComposite in2="inner" operator="in" result="sh"/>
    <feMerge><feMergeNode in="SourceGraphic"/><feMergeNode in="sh"/></feMerge>
  </filter>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  {stars(5, 26, avoid=(512, 530, 360))}
  <circle cx="512" cy="530" r="330" fill="#fff4d6" opacity="0.18" filter="url(#softer)"/>
  <circle cx="512" cy="530" r="300" fill="url(#moon)"/>
  <g filter="url(#dent)" fill="url(#crater)">
    <!-- d-pad -->
    <path d="M345 470 h44 a8 8 0 0 1 8 8 v44 h44 a8 8 0 0 1 8 8 v44 a8 8 0 0 1 -8 8 h-44 v44 a8 8 0 0 1 -8 8 h-44 a8 8 0 0 1 -8 -8 v-44 h-44 a8 8 0 0 1 -8 -8 v-44 a8 8 0 0 1 8 -8 h44 v-44 a8 8 0 0 1 8 -8 Z"/>
    <!-- face buttons -->
    <circle cx="652" cy="478" r="34"/>
    <circle cx="704" cy="552" r="34"/>
    <circle cx="600" cy="552" r="34"/>
    <circle cx="652" cy="626" r="34"/>
    <!-- small craters -->
    <circle cx="470" cy="340" r="22"/>
    <circle cx="560" cy="740" r="28"/>
    <circle cx="420" cy="720" r="14"/>
  </g>
  <!-- terminator shading -->
  <circle cx="512" cy="530" r="300" fill="none" stroke="#3b3528" stroke-opacity="0.25" stroke-width="40" filter="url(#tiny)" clip-path="url(#sq)"/>
"""))

# 5 ─ Play Crescent: bold sunset gradient, play glyph inside crescent ───────
C5 = crescent(482, 540, 262, 600, 470, 218)
icons.append(("05-play-crescent", "Play Crescent", """
  <linearGradient id="bg" x1="0.1" y1="0" x2="0.9" y2="1">
    <stop offset="0" stop-color="#ffb648"/><stop offset="0.5" stop-color="#ff5e62"/><stop offset="1" stop-color="#a32ad4"/>
  </linearGradient>
  <linearGradient id="moon" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#ffe9f1"/>
  </linearGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  <ellipse cx="512" cy="180" rx="420" ry="160" fill="#fff" opacity="0.18" filter="url(#softer)"/>
  <path d="{C5}" fill="#5a0f3c" opacity="0.3" transform="translate(0 18)" filter="url(#soft)"/>
  <path d="{C5}" fill="url(#moon)"/>
  <path d="M570 372 C570 352 590 341 607 351 L776 451 C793 461 793 485 776 495 L607 595 C590 605 570 594 570 574 Z" fill="#5a0f3c" opacity="0.25" transform="translate(0 16)" filter="url(#tiny)"/>
  <path d="M570 372 C570 352 590 341 607 351 L776 451 C793 461 793 485 776 495 L607 595 C590 605 570 594 570 574 Z" fill="url(#moon)"/>
"""))

# 6 ─ Signal Moon: moon broadcasting arcs ───────────────────────────────────
arcs = []
for i, (r, o) in enumerate([(250, 0.95), (370, 0.65), (490, 0.38)]):
    x0, y0 = 300, 724
    a1, a2 = math.radians(-82), math.radians(-8)
    p1 = (x0 + r * math.cos(a1), y0 + r * math.sin(a1))
    p2 = (x0 + r * math.cos(a2), y0 + r * math.sin(a2))
    arcs.append(f'<path d="M{p1[0]:.1f} {p1[1]:.1f} A{r} {r} 0 0 1 {p2[0]:.1f} {p2[1]:.1f}" fill="none" stroke="url(#arc)" stroke-width="52" stroke-linecap="round" opacity="{o}"/>')
icons.append(("06-signal-moon", "Signal Moon", """
  <linearGradient id="bg" x1="0" y1="1" x2="1" y2="0">
    <stop offset="0" stop-color="#05122e"/><stop offset="1" stop-color="#1e3f8f"/>
  </linearGradient>
  <radialGradient id="moon" cx="0.38" cy="0.32" r="0.75">
    <stop offset="0" stop-color="#ffffff"/><stop offset="1" stop-color="#b9d4ff"/>
  </radialGradient>
  <linearGradient id="arc" x1="0" y1="1" x2="1" y2="0">
    <stop offset="0" stop-color="#7fe0ff"/><stop offset="1" stop-color="#c6b6ff"/>
  </linearGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  {stars(6, 20, avoid=(300, 724, 560))}
  <circle cx="300" cy="724" r="190" fill="#6ab8ff" opacity="0.45" filter="url(#softer)"/>
  {''.join(arcs)}
  <circle cx="300" cy="724" r="128" fill="url(#moon)"/>
  <circle cx="262" cy="700" r="18" fill="#9fb8e6" opacity="0.5"/>
  <circle cx="336" cy="770" r="12" fill="#9fb8e6" opacity="0.45"/>
  <circle cx="326" cy="676" r="9" fill="#9fb8e6" opacity="0.4"/>
"""))

# 7 ─ Liquid Glass: frosted glass disc over a crescent ──────────────────────
C7 = crescent(420, 410, 230, 520, 300, 190)
icons.append(("07-liquid-glass", "Liquid Glass", """
  <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#5b7cff"/><stop offset="0.55" stop-color="#6a3ee0"/><stop offset="1" stop-color="#2a0f6b"/>
  </linearGradient>
  <linearGradient id="moon" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="#ffe7a3"/><stop offset="1" stop-color="#ff9a3d"/>
  </linearGradient>
  <clipPath id="glass"><circle cx="560" cy="580" r="250"/></clipPath>
  <filter id="frost" x="-30%" y="-30%" width="160%" height="160%"><feGaussianBlur stdDeviation="22"/></filter>
  <linearGradient id="spec" x1="0.2" y1="0" x2="0.8" y2="1">
    <stop offset="0" stop-color="#fff" stop-opacity="0.95"/><stop offset="0.35" stop-color="#fff" stop-opacity="0.15"/>
    <stop offset="0.7" stop-color="#fff" stop-opacity="0.05"/><stop offset="1" stop-color="#fff" stop-opacity="0.6"/>
  </linearGradient>
  <radialGradient id="sheen" cx="0.35" cy="0.25" r="0.9">
    <stop offset="0" stop-color="#fff" stop-opacity="0.38"/><stop offset="1" stop-color="#fff" stop-opacity="0.08"/>
  </radialGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  <path d="{C7}" fill="url(#moon)"/>
  <!-- glass: blurred backdrop + tint + rim -->
  <g clip-path="url(#glass)">
    <rect width="1024" height="1024" fill="url(#bg)"/>
    <path d="{C7}" fill="url(#moon)" filter="url(#frost)"/>
    <circle cx="560" cy="580" r="250" fill="url(#sheen)"/>
  </g>
  <circle cx="560" cy="604" r="250" fill="none" stroke="#1a0850" stroke-opacity="0.18" stroke-width="20" filter="url(#tiny)"/>
  <circle cx="560" cy="580" r="248" fill="none" stroke="url(#spec)" stroke-width="5"/>
  <path d="M630 520 l60 -60" stroke="none"/>
  <!-- glyph etched into glass -->
  <path d="M520 500 C520 486 535 478 547 485 L652 547 C664 554 664 572 652 579 L547 641 C535 648 520 640 520 626 Z" fill="#fff" opacity="0.92"/>
"""))

# 8 ─ Tide: moon over water, reflection as stream bars ──────────────────────
bars = []
rows = [(600, 150, 1.0), (636, 116, 0.85), (672, 176, 0.7), (708, 92, 0.6), (744, 132, 0.45), (780, 64, 0.35), (816, 100, 0.25)]
rnd = random.Random(8)
for y, w, o in rows:
    off = rnd.uniform(-18, 18)
    bars.append(f'<rect x="{512 - w/2 + off:.1f}" y="{y}" width="{w}" height="16" rx="8" fill="url(#refl)" opacity="{o}"/>')
icons.append(("08-tide", "Tide", """
  <linearGradient id="sky" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#151a46"/><stop offset="0.75" stop-color="#5a3c86"/><stop offset="1" stop-color="#c76a8a"/>
  </linearGradient>
  <linearGradient id="sea" x1="0" y1="0" x2="0" y2="1">
    <stop offset="0" stop-color="#1a1440"/><stop offset="1" stop-color="#07061a"/>
  </linearGradient>
  <radialGradient id="moon" cx="0.4" cy="0.35" r="0.7">
    <stop offset="0" stop-color="#fffaf0"/><stop offset="1" stop-color="#ffd38a"/>
  </radialGradient>
  <linearGradient id="refl" x1="0" y1="0" x2="1" y2="0">
    <stop offset="0" stop-color="#ffd38a" stop-opacity="0.3"/><stop offset="0.5" stop-color="#fff2d6"/><stop offset="1" stop-color="#ffd38a" stop-opacity="0.3"/>
  </linearGradient>
""", f"""
  <rect width="1024" height="580" fill="url(#sky)"/>
  <rect y="572" width="1024" height="452" fill="url(#sea)"/>
  {stars(9, 22, box=(100, 100, 924, 500), avoid=(512, 400, 230))}
  <circle cx="512" cy="400" r="200" fill="#ffc98a" opacity="0.5" filter="url(#softer)"/>
  <circle cx="512" cy="400" r="138" fill="url(#moon)"/>
  <rect y="570" width="1024" height="4" fill="#ffd9a8" opacity="0.35"/>
  {''.join(bars)}
"""))

# 9 ─ Rust Crescent: copper crescent with gear teeth ────────────────────────
teeth = []
for i in range(16):
    a = i * 22.5
    tx = 470 + 270 * math.sin(math.radians(a)); ty = 545 - 270 * math.cos(math.radians(a))
    if math.hypot(tx - 598, ty - 430) < 218 + 70:
        continue
    teeth.append(f'<rect x="-34" y="-300" width="68" height="80" rx="16" transform="translate(470 545) rotate({a})"/>')
icons.append(("09-rust-crescent", "Rust Crescent", """
  <radialGradient id="bg" cx="0.5" cy="0.25" r="1">
    <stop offset="0" stop-color="#34302e"/><stop offset="1" stop-color="#121010"/>
  </radialGradient>
  <linearGradient id="cu" x1="0.1" y1="0" x2="0.8" y2="1">
    <stop offset="0" stop-color="#ffc08a"/><stop offset="0.45" stop-color="#e2733a"/><stop offset="1" stop-color="#8f3415"/>
  </linearGradient>
  <mask id="cres" maskUnits="userSpaceOnUse" x="0" y="0" width="1024" height="1024"><rect width="1024" height="1024" fill="#fff"/><circle cx="598" cy="430" r="218" fill="#000"/></mask>
  <filter id="emb" x="-10%" y="-10%" width="120%" height="120%">
    <feGaussianBlur in="SourceAlpha" stdDeviation="5" result="b"/>
    <feSpecularLighting in="b" surfaceScale="5" specularConstant="0.9" specularExponent="22" lighting-color="#ffe2c4" result="s">
      <fePointLight x="250" y="150" z="420"/>
    </feSpecularLighting>
    <feComposite in="s" in2="SourceAlpha" operator="in" result="s2"/>
    <feComposite in="SourceGraphic" in2="s2" operator="arithmetic" k1="0" k2="1" k3="0.55" k4="0"/>
  </filter>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  {stars(10, 14, avoid=(470, 545, 340), color="#ffd9bf")}
  <circle cx="470" cy="545" r="290" fill="#e2733a" opacity="0.32" filter="url(#softer)"/>
  <g mask="url(#cres)" filter="url(#emb)" fill="url(#cu)">
    <circle cx="470" cy="545" r="250"/>
    {''.join(teeth)}
  </g>
"""))

# 10 ─ Eclipse: corona ring with diamond-ring sparkle ───────────────────────
icons.append(("10-eclipse", "Eclipse", """
  <radialGradient id="bg" cx="0.5" cy="0.5" r="0.75">
    <stop offset="0" stop-color="#1b1622"/><stop offset="1" stop-color="#040306"/>
  </radialGradient>
  <radialGradient id="corona" cx="0.5" cy="0.5" r="0.5">
    <stop offset="0.6" stop-color="#ffb347" stop-opacity="0"/>
    <stop offset="0.66" stop-color="#ffe2a8" stop-opacity="1"/>
    <stop offset="0.74" stop-color="#ff9a3d" stop-opacity="0.75"/>
    <stop offset="1" stop-color="#d8456b" stop-opacity="0"/>
  </radialGradient>
  <radialGradient id="disc" cx="0.42" cy="0.38" r="0.7">
    <stop offset="0" stop-color="#1c1a24"/><stop offset="1" stop-color="#050408"/>
  </radialGradient>
""", f"""
  <rect width="1024" height="1024" fill="url(#bg)"/>
  {stars(11, 22, avoid=(512, 512, 380))}
  <circle cx="512" cy="512" r="380" fill="url(#corona)" filter="url(#soft)"/>
  <circle cx="512" cy="512" r="330" fill="url(#corona)"/>
  <circle cx="512" cy="512" r="222" fill="url(#disc)"/>
  <circle cx="512" cy="512" r="222" fill="none" stroke="#fff3d6" stroke-width="5" opacity="0.9"/>
  <circle cx="672" cy="358" r="40" fill="#fff" opacity="0.8" filter="url(#tiny)"/>
  {sparkle(672, 358, 92, o=1)}
  <circle cx="672" cy="358" r="14" fill="#fff"/>
"""))


for slug, name, defs, body in icons:
    with open(os.path.join(OUT, f"{slug[3:]}.svg"), "w") as f:
        f.write(wrap(name, defs, body))
print("\n".join(s for s, *_ in icons))

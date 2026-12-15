#!/usr/bin/env python3
"""Draws the app icon (DESIGN.md, App icon) as SVG, then, with
rsvg-convert and iconutil, the .icns the bundle uses:

    scripts/make-icon.py   # writes crates/rt-app/assets/icon/rust-table.{svg,icns,png}

Colours are the print theme's (theme.rs): cyanotype ground, white
linework, two clouded cells (`rev-tint` under a `rev` cloud)."""
import math, os, subprocess, sys, tempfile

GROUND, RAISED, LINE, REV = "#123A6B", "#1B4A84", "#F2F6FB", "#FFAD9F"
OUT = os.path.join(os.path.dirname(__file__), "..", "crates", "rt-app", "assets", "icon")

def cloud(x0, y0, x1, y1, chord):
    """A revision cloud around the rect: half-circle arcs bulging outward."""
    pts = []
    def edge(ax, ay, bx, by):
        n = max(1, round(math.hypot(bx - ax, by - ay) / chord))
        return [(ax + (bx - ax) * i / n, ay + (by - ay) * i / n) for i in range(n)]
    pts = edge(x0, y0, x1, y0) + edge(x1, y0, x1, y1) + edge(x1, y1, x0, y1) + edge(x0, y1, x0, y0)
    d = f"M {pts[0][0]:.1f} {pts[0][1]:.1f}"
    for i in range(len(pts)):
        bx, by = pts[(i + 1) % len(pts)]
        ax, ay = pts[i]
        r = math.hypot(bx - ax, by - ay) / 2
        d += f" A {r:.1f} {r:.1f} 0 0 1 {bx:.1f} {by:.1f}"
    return d + " Z"

def svg():
    # macOS icon grid: an 824px body on a 1024px canvas.
    x0, y0, w, h = 232, 270, 560, 470
    cols, head, rows = 3, 110, 3
    cw, rh = w / cols, (h - head) / rows
    parts = [
        '<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">',
        f'<rect x="100" y="100" width="824" height="824" rx="185" fill="{GROUND}"/>',
        f'<rect x="{x0}" y="{y0}" width="{w}" height="{head}" fill="{RAISED}"/>',
    ]
    # Rules: cells thin, header rule heavier, the frame 2px-in-spirit.
    for c in range(1, cols):
        x = x0 + c * cw
        parts.append(f'<line x1="{x:.1f}" y1="{y0}" x2="{x:.1f}" y2="{y0 + h}" stroke="{LINE}" stroke-width="10"/>')
    for r in range(1, rows):
        y = y0 + head + r * rh
        parts.append(f'<line x1="{x0}" y1="{y:.1f}" x2="{x0 + w}" y2="{y:.1f}" stroke="{LINE}" stroke-width="10"/>')
    parts.append(f'<line x1="{x0}" y1="{y0 + head}" x2="{x0 + w}" y2="{y0 + head}" stroke="{LINE}" stroke-width="18"/>')
    parts.append(f'<rect x="{x0}" y="{y0}" width="{w}" height="{h}" fill="none" stroke="{LINE}" stroke-width="24"/>')
    # The clouded cells: two of the middle row, the cloud on their rules.
    # (No delta: at icon sizes a triangle reads as a warning sign.)
    cx0, cy0 = x0 + cw, y0 + head + rh
    cx1, cy1 = x0 + w, cy0 + rh
    parts.append(f'<rect x="{cx0:.1f}" y="{cy0:.1f}" width="{cx1 - cx0:.1f}" height="{cy1 - cy0:.1f}" fill="#4A3966"/>')
    parts.append(f'<path d="{cloud(cx0, cy0, cx1, cy1, 62)}" fill="none" stroke="{REV}" stroke-width="20" stroke-linejoin="round"/>')
    parts.append("</svg>")
    return "\n".join(parts) + "\n"

def main():
    os.makedirs(OUT, exist_ok=True)
    path = os.path.join(OUT, "rust-table.svg")
    with open(path, "w") as f:
        f.write(svg())
    with tempfile.TemporaryDirectory() as tmp:
        iconset = os.path.join(tmp, "rust-table.iconset")
        os.mkdir(iconset)
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                px = size * scale
                name = f"icon_{size}x{size}{'@2x' if scale == 2 else ''}.png"
                subprocess.run(["rsvg-convert", "-w", str(px), "-h", str(px), path, "-o", os.path.join(iconset, name)], check=True)
        subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(OUT, "rust-table.icns")], check=True)
        # The About window's picture.
        subprocess.run(["rsvg-convert", "-w", "256", "-h", "256", path, "-o", os.path.join(OUT, "rust-table.png")], check=True)
    print("wrote", os.path.normpath(OUT))

if __name__ == "__main__":
    sys.exit(main())

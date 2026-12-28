#!/usr/bin/env python3
"""Original Strandcut icon draft: dark rounded square + timeline tracks + playhead.

Generates the SVG source and PNGs from the same geometry constants, so the
raster files match the vector source without needing an SVG converter
(none is installed on this machine). Pure PIL, supersampled x4 then
downscaled with LANCZOS for clean edges at small sizes.
"""
import os
import shutil

from PIL import Image, ImageDraw

OUT = os.path.dirname(os.path.abspath(__file__))
ICONS = os.path.join(OUT, "icons")
SS = 4  # supersample factor for PNG rendering

# --- geometry (256x256 canvas) ---
BG = (8, 8, 248, 248)
BG_RADIUS = 56
BG_FILL = "#141821"
BG_STROKE = "#2B3345"

# timeline clip segments: (x0, y0, x1, y1, fill) -- three tracks, two clips each
CLIPS = [
    (36, 76, 112, 106, "#2EC4B6"),   # track 1 (video) teal
    (120, 76, 220, 106, "#1F8A80"),
    (36, 116, 88, 146, "#F2B134"),   # track 2 (audio) amber
    (96, 116, 188, 146, "#D98E2B"),
    (36, 156, 140, 186, "#7C6FF0"),  # track 3 violet
    (148, 156, 220, 186, "#5A4FC4"),
]
CLIP_RADIUS = 8

# ruler ticks along the top
TICKS_X = [40, 72, 104, 136, 168, 200]
TICK_Y = (54, 63)
TICK_COLOR = "#46536B"

# playhead: vertical line + inverted-triangle handle
PLAYHEAD_X = 164
PLAYHEAD_Y = (52, 204)
PLAYHEAD_WIDTH = 7
PLAYHEAD_COLOR = "#FF5A3C"
HANDLE = [(147, 34), (181, 34), (164, 58)]


def hex_to_rgb(h):
    return tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))


def write_svg(path):
    parts = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        "<!-- Strandcut original icon draft: timeline tracks + playhead. "
        "No third-party logo elements. -->",
        '<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" '
        'viewBox="0 0 256 256">',
        f'  <rect x="{BG[0]}" y="{BG[1]}" width="{BG[2]-BG[0]}" '
        f'height="{BG[3]-BG[1]}" rx="{BG_RADIUS}" fill="{BG_FILL}" '
        f'stroke="{BG_STROKE}" stroke-width="2"/>',
    ]
    for x in TICKS_X:
        parts.append(
            f'  <line x1="{x}" y1="{TICK_Y[0]}" x2="{x}" y2="{TICK_Y[1]}" '
            f'stroke="{TICK_COLOR}" stroke-width="4" stroke-linecap="round"/>'
        )
    for x0, y0, x1, y1, fill in CLIPS:
        parts.append(
            f'  <rect x="{x0}" y="{y0}" width="{x1-x0}" height="{y1-y0}" '
            f'rx="{CLIP_RADIUS}" fill="{fill}"/>'
        )
    parts.append(
        f'  <line x1="{PLAYHEAD_X}" y1="{PLAYHEAD_Y[0]}" x2="{PLAYHEAD_X}" '
        f'y2="{PLAYHEAD_Y[1]}" stroke="{PLAYHEAD_COLOR}" '
        f'stroke-width="{PLAYHEAD_WIDTH}" stroke-linecap="round"/>'
    )
    pts = " ".join(f"{x},{y}" for x, y in HANDLE)
    parts.append(f'  <polygon points="{pts}" fill="{PLAYHEAD_COLOR}"/>')
    parts.append("</svg>")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(parts) + "\n")


def render_master():
    s = SS
    img = Image.new("RGBA", (256 * s, 256 * s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle(
        [c * s for c in BG], radius=BG_RADIUS * s,
        fill=hex_to_rgb(BG_FILL) + (255,),
        outline=hex_to_rgb(BG_STROKE) + (255,), width=2 * s,
    )
    for x in TICKS_X:
        d.line([x * s, TICK_Y[0] * s, x * s, TICK_Y[1] * s],
               fill=hex_to_rgb(TICK_COLOR) + (255,), width=4 * s)
    for x0, y0, x1, y1, fill in CLIPS:
        d.rounded_rectangle(
            [x0 * s, y0 * s, x1 * s, y1 * s], radius=CLIP_RADIUS * s,
            fill=hex_to_rgb(fill) + (255,),
        )
    d.line([PLAYHEAD_X * s, PLAYHEAD_Y[0] * s,
            PLAYHEAD_X * s, PLAYHEAD_Y[1] * s],
           fill=hex_to_rgb(PLAYHEAD_COLOR) + (255,), width=PLAYHEAD_WIDTH * s)
    # round caps for the playhead line ends
    r = PLAYHEAD_WIDTH * s // 2
    for cy in PLAYHEAD_Y:
        d.ellipse([PLAYHEAD_X * s - r, cy * s - r,
                   PLAYHEAD_X * s + r, cy * s + r],
                  fill=hex_to_rgb(PLAYHEAD_COLOR) + (255,))
    d.polygon([(x * s, y * s) for x, y in HANDLE],
              fill=hex_to_rgb(PLAYHEAD_COLOR) + (255,))
    return img


def main():
    os.makedirs(ICONS, exist_ok=True)
    svg_path = os.path.join(ICONS, "strandcut.svg")
    write_svg(svg_path)
    print(svg_path)

    master = render_master()
    for size in (256, 128, 64, 48):
        png = master.resize((size, size), Image.LANCZOS)
        flat = os.path.join(ICONS, f"strandcut-{size}.png")
        png.save(flat)
        print(flat, png.size)
        # hicolor theme layout copy, ready to drop into an AppDir / tarball
        themed_dir = os.path.join(
            ICONS, "hicolor", f"{size}x{size}", "apps")
        os.makedirs(themed_dir, exist_ok=True)
        shutil.copyfile(flat, os.path.join(themed_dir, "strandcut.png"))
    scalable_dir = os.path.join(ICONS, "hicolor", "scalable", "apps")
    os.makedirs(scalable_dir, exist_ok=True)
    shutil.copyfile(svg_path, os.path.join(scalable_dir, "strandcut.svg"))


if __name__ == "__main__":
    main()

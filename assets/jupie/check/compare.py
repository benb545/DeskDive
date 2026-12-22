#!/usr/bin/env python3
"""Compares the frames render.mjs wrote and draws contact sheets of them.

    python3 assets/jupie/check/compare.py <frames dir> [<sheets dir>]

Both pages run the same character code at the same virtual times with the
same seeded randomness, so every pair must be identical. Prints each pair that
is not and exits 1. With a sheets dir, writes one labelled sheet per group:
the prototype frame, the overlay page's frame on black, and the overlay
page's frame over a light and a dark backdrop (it is drawn on a transparent
page, as the overlay hosts it). Needs Pillow and numpy.
"""
import json
import pathlib
import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFont

GROUPS = [
    ("states", "state-"),
    ("faces", "face-"),
    ("spin-laugh", "spin-"),
    ("laugh", "laugh-"),
    ("gaze-calm", ("look-", "calm-")),
    ("idle-behaviours", "auto-"),
]


def load(path):
    return np.asarray(Image.open(path).convert("RGBA")).astype(np.int16)


def font(size):
    for name in ("/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Helvetica.ttc"):
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            pass
    return ImageFont.load_default()


def backdrop(size, light):
    w, h = size
    y = np.linspace(0, 1, h)[:, None]
    x = np.linspace(0, 1, w)[None, :]
    if light:
        r = 236 - 30 * x + 0 * y
        g = 238 - 20 * y + 0 * x
        b = 244 - 10 * x * y
    else:
        r = 40 + 50 * x + 0 * y
        g = 46 + 30 * y + 0 * x
        b = 78 + 60 * x * y
    img = np.dstack([r, g, b, np.full((h, w), 255.0)]).astype(np.uint8)
    return Image.fromarray(img, "RGBA")


def sheet(frames_dir, names, title, out, per_row):
    """Each cell: the prototype frame, the overlay page's frame on black, and
    the overlay page's transparent frame over a light and a dark backdrop."""
    first = Image.open(frames_dir / "proto" / f"{names[0]}.png")
    tile = (first.size[0] // 2, first.size[1] // 2)       # CSS pixels
    gap, label_h, head = 6, 18, 30
    cell_w = 4 * tile[0] + 3 * 2
    cell_h = label_h + tile[1]
    rows = (len(names) + per_row - 1) // per_row
    width = per_row * cell_w + (per_row + 1) * gap * 2
    height = head + rows * (cell_h + gap * 2) + gap
    img = Image.new("RGBA", (width, height), (24, 24, 28, 255))
    draw = ImageDraw.Draw(img)
    draw.text((gap * 2, 7), f"{title}: prototype | overlay page | page on light | page on dark", fill=(230, 230, 235, 255), font=font(15))
    light, dark = backdrop(tile, True), backdrop(tile, False)
    small = lambda path: Image.open(path).convert("RGBA").resize(tile, Image.LANCZOS)
    for i, name in enumerate(names):
        x = gap * 2 + (i % per_row) * (cell_w + gap * 2)
        y = head + (i // per_row) * (cell_h + gap * 2)
        draw.text((x, y), name, fill=(200, 200, 210, 255), font=font(13))
        alpha = small(frames_dir / "alpha" / f"{name}.png")
        tiles = [small(frames_dir / "proto" / f"{name}.png"), small(frames_dir / "page" / f"{name}.png"),
                 Image.alpha_composite(light, alpha), Image.alpha_composite(dark, alpha)]
        for col, t in enumerate(tiles):
            img.paste(t, (x + col * (tile[0] + 2), y + label_h))
    img.convert("RGB").save(out)


def main():
    if len(sys.argv) not in (2, 3):
        print(__doc__.strip(), file=sys.stderr)
        return 2
    frames = pathlib.Path(sys.argv[1])
    meta = json.loads((frames / "shots.json").read_text())
    names = meta["shots"]
    bad = []
    for name in names:
        a, b = load(frames / "proto" / f"{name}.png"), load(frames / "page" / f"{name}.png")
        if a.shape != b.shape:
            bad.append((name, "size", a.shape, b.shape))
            continue
        diff = np.abs(a - b).max(axis=2)
        if diff.any():
            bad.append((name, int(diff.max()), int((diff > 0).sum())))
    print(f"{len(names)} frame pairs, seed {meta['seed']}, {meta['gpu']}, page {meta['page']}: "
          f"{len(names) - len(bad)} identical, {len(bad)} different")
    for entry in bad:
        print("  differs:", *entry)
    if len(sys.argv) == 3:
        out = pathlib.Path(sys.argv[2])
        out.mkdir(parents=True, exist_ok=True)
        for title, prefix in GROUPS:
            group = [n for n in names if n.startswith(prefix)]
            if group:
                sheet(frames, group, title, out / f"sheet-{title}.png", 2)
        print(f"sheets in {out}")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

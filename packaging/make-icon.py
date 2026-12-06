#!/usr/bin/env python3
"""Draws the Outcast icon (a screen sending out waves) as PNG files."""
import os, sys
from PIL import Image, ImageDraw

S = 1024
out_dir = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
# Rounded tile with a vertical blue gradient.
grad = Image.new("RGBA", (S, S))
gd = ImageDraw.Draw(grad)
top, bottom = (36, 84, 150), (18, 38, 74)
for y in range(S):
    t = y / (S - 1)
    gd.line([(0, y), (S, y)], fill=tuple(int(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle([40, 40, S - 40, S - 40], radius=210, fill=255)
img.paste(grad, (0, 0), mask)
d = ImageDraw.Draw(img)
white, accent = (236, 244, 255, 255), (98, 178, 255, 255)
# Screen with a stand.
d.rounded_rectangle([200, 250, 824, 680], radius=48, outline=white, width=44)
d.rounded_rectangle([470, 680, 554, 770], radius=10, fill=white)
d.rounded_rectangle([350, 760, 674, 806], radius=23, fill=white)
# Waves leaving the screen, from a dot near its bottom.
cx, cy = 512, 585
d.ellipse([cx - 34, cy - 34, cx + 34, cy + 34], fill=accent)
for r in (110, 190, 270):
    d.arc([cx - r, cy - r, cx + r, cy + r], start=225, end=315, fill=accent, width=40)
for size in (256, 128, 64, 48):
    img.resize((size, size), Image.LANCZOS).save(os.path.join(out_dir, f"outcast-{size}.png"))

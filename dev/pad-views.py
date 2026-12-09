#!/usr/bin/env python3
"""Reads the controller panel's model off frames of one pad at rest under
different cameras: whether the face and the back can be told apart.

    pad-views.py <out-dir> <name>=<frame.png>...

Needs `front`, `top` and `back`; every other name starting `back` or
`below` is read as a view of the back too. The model's box is where the
front and the straight-on back frames differ, the only thing the camera
moves. Each view's box is cropped to <out-dir>/model-<name>.png.

Prints one line a view, `<name> pad=<px> coloured=<px> luma=<0..255>`:
the pixels unlike the card (the box's own corner), those of them
saturated (a face button's symbol or the lightbar, which no shell or
control is), and the mean luminance of the pad.

Fails unless the face views carry symbols and every back view carries
under a twentieth of the front's, every back view is darker than four
fifths of the front, and each back view differs from the front over more
than a quarter of the box.
"""
import os
import sys

import pixels
from PIL import ImageChops

SATURATED = 90
UNLIKE = 12
SYMBOLS = 40


def read(img):
    card = img.getpixel((2, 2))
    pad = coloured = total = 0
    for r, g, b in img.getdata():
        if max(abs(r - card[0]), abs(g - card[1]), abs(b - card[2])) <= UNLIKE:
            continue
        pad += 1
        total += 0.2126 * r + 0.7152 * g + 0.0722 * b
        if max(r, g, b) - min(r, g, b) > SATURATED:
            coloured += 1
    return pad, coloured, total / max(1, pad)


def main():
    out = sys.argv[1]
    frames = {name: pixels.load(path) for name, path in (a.split("=", 1) for a in sys.argv[2:])}
    for name in ("front", "top", "back"):
        if name not in frames:
            sys.exit(f"pad-views: no {name} frame")
    box = ImageChops.difference(frames["front"], frames["back"]).point(lambda v: 255 if v > UNLIKE else 0).getbbox()
    if box is None:
        sys.exit("pad-views: the front and the back frames are the same picture")
    pad_px = 4
    box = (max(0, box[0] - pad_px), max(0, box[1] - pad_px), min(frames["front"].width, box[2] + pad_px), min(frames["front"].height, box[3] + pad_px))
    crops, reads = {}, {}
    for name, img in frames.items():
        crops[name] = img.crop(box)
        crops[name].save(os.path.join(out, f"model-{name}.png"))
        reads[name] = read(crops[name])
        print(f"{name} pad={reads[name][0]} coloured={reads[name][1]} luma={reads[name][2]:.0f}")
    print(f"box {box[2] - box[0]}x{box[3] - box[1]} at {box[0]},{box[1]}")

    failures = []
    front = reads["front"]
    for name in ("front", "top"):
        if reads[name][1] < SYMBOLS:
            failures.append(f"{name} shows {reads[name][1]} coloured px, no symbols")
    for name in frames:
        if not name.startswith(("back", "below")):
            continue
        _, coloured, luma = reads[name]
        if coloured * 20 >= front[1]:
            failures.append(f"{name} shows {coloured} coloured px against the front's {front[1]}")
        if luma >= front[2] * 0.8:
            failures.append(f"{name} is as bright as the front ({luma:.0f} against {front[2]:.0f})")
        share = pixels.differing(crops["front"], crops[name], UNLIKE)
        if share <= 0.25:
            failures.append(f"{name} differs from the front over {share:.2f} of the box")
    if failures:
        sys.exit("pad-views: " + "; ".join(failures))


if __name__ == "__main__":
    main()

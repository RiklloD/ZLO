#!/usr/bin/env python3
"""Builds `windows/icon.ico`, the icon of ZLO.exe, from `icon.png`.

Needs Pillow:  python3 -m venv v && v/bin/pip install pillow && v/bin/python make_ico.py

The picture keeps the margin a Mac's Dock wants; a Windows icon fills its square, so that goes.
"""
import io
import struct
from pathlib import Path

from PIL import Image

HERE = Path(__file__).parent
SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 128, 256)


def main() -> None:
    whole = Image.open(HERE / "icon.png").convert("RGBA")
    # The body stands at 100..924; the larger sizes keep a little of its shadow.
    tight, loose = whole.crop((98, 98, 926, 926)), whole.crop((84, 84, 940, 940))
    drawn = [(tight if s < 64 else loose).resize((s, s), Image.Resampling.LANCZOS, reducing_gap=3.0) for s in SIZES]
    heads, bodies, at = [], [], 6 + 16 * len(SIZES)
    for size, picture in zip(SIZES, drawn):
        one = io.BytesIO()
        # A bitmap for all but the largest: older code in Windows takes no PNG at the small sizes.
        picture.save(one, "ICO", sizes=[(size, size)], bitmap_format="png" if size == 256 else "bmp")
        body = one.getvalue()[22:]
        heads.append(struct.pack("<4B2H2I", size % 256, size % 256, 0, 0, 1, 32, len(body), at))
        bodies.append(body)
        at += len(body)
    (HERE.parent / "windows/icon.ico").write_bytes(struct.pack("<3H", 0, 1, len(SIZES)) + b"".join(heads + bodies))


main()

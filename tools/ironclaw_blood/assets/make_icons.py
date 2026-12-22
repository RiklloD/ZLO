#!/usr/bin/env python3
"""Builds `fonts/ZLOIcons.ttf` and `../kit/glyphs.blood` from `icons/*.svg` and
`logos/*.svg`, so the app draws every icon and provider logo as text: crisp at
any size, in any ink, through the glyph atlas the window already has.

Needs fonttools and picosvg (which brings skia-pathops):
    python3 -m venv v && v/bin/pip install fonttools picosvg && v/bin/python make_icons.py

Lucide icons are ISC, the provider logos t3code's and lobe-icons' sets (MIT).
"""
import re
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.svgLib.path import parse_path
from picosvg.svg import SVG

HERE = Path(__file__).parent
EM = 2400  # one icon grid unit of 24 is 100 font units
FIRST = 0xE000


def flat(path: Path) -> tuple[list[str], tuple[float, float, float, float]]:
    """The outlines of an SVG with its strokes expanded, and its view box."""
    text = path.read_text()
    text = re.sub(r"<title>.*?</title>", "", text, flags=re.S)
    text = text.replace("currentColor", "black").replace('width="1em"', "").replace('height="1em"', "")
    text = re.sub(r'\sstyle="[^"]*"', "", text)
    svg = SVG.fromstring(text)
    box = svg.view_box()
    pico = svg.topicosvg(ndigits=4, inplace=False, allow_text=False, drop_unsupported=True)
    return [s.as_path().d for s in pico.shapes()], (box.x, box.y, box.w, box.h)


def glyph(path: Path):
    outlines, (x, y, w, h) = flat(path)
    pen = TTGlyphPen(None)
    side = max(w, h)
    k = EM / side
    # Centred on the square, y up.
    dx, dy = (side - w) / 2 - x, (side - h) / 2 - y
    quad = Cu2QuPen(pen, max_err=0.6, reverse_direction=True)
    place = TransformPen(quad, (k, 0, 0, -k, dx * k, EM - dy * k))
    for d in outlines:
        parse_path(d, place)
    return pen.glyph()


def blood_name(stem: str) -> str:
    return re.sub(r"[^A-Z0-9]+", "_", stem.upper())


def main() -> None:
    order, cmap, glyphs, table = [".notdef"], {}, {".notdef": TTGlyphPen(None).glyph()}, []
    code = FIRST
    for folder, prefix in (("icons", ""), ("logos", "LOGO_")):
        for path in sorted((HERE / folder).glob("*.svg")):
            name = f"{folder}.{path.stem}"
            glyphs[name] = glyph(path)
            order.append(name)
            cmap[code] = name
            table.append((prefix + blood_name(path.stem), code, path.stem, folder))
            code += 1

    fb = FontBuilder(EM, isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap(cmap)
    fb.setupGlyf(glyphs)
    # The left bearing is where the ink begins: a renderer moves a glyph by the difference, and
    # with 0 every icon narrower than its square would stand at the square's left side.
    outlines = fb.font["glyf"]
    for g in order:
        outlines[g].recalcBounds(outlines)
    fb.setupHorizontalMetrics({g: (EM, getattr(outlines[g], "xMin", 0)) for g in order})
    fb.setupHorizontalHeader(ascent=EM, descent=0)
    fb.setupNameTable({"familyName": "ZLO Icons", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=EM, sTypoDescender=0, sTypoLineGap=0, usWinAscent=EM, usWinDescent=0, sCapHeight=EM)
    fb.setupPost()
    fb.font["head"].created = fb.font["head"].modified = 3849000000  # the same bytes on every run
    fb.font.recalcTimestamp = False
    fb.save(HERE / "fonts" / "ZLOIcons.ttf")

    lines = [
        "/// Every icon and provider logo as a character of `ZLO Icons`. Made by",
        "/// `assets/make_icons.py` from `assets/icons` and `assets/logos`; do not edit.",
        "namespace zlo.kit.glyphs",
        "",
    ]
    for const, c, stem, folder in table:
        lines.append(f'pub const {const}: str = "{chr(c)}"')
    logos = [(s, c) for _, c, s, f in table if f == "logos"]
    lines += ["", "/// The logo of `assets/logos/<name>.svg`, or an empty text.", "pub fn logo(name: str) -> str {"]
    for stem, c in logos:
        lines.append(f'    if name == "{stem}" {{ return LOGO_{blood_name(stem)} }}')
    lines += ['    ""', "}", "", "/// Every glyph in order, for the gallery."]
    lines += [f"pub const ALL: [str; {len(table)}] = ["] + [f"    {t[0]}," for t in table] + ["]", ""]
    (HERE.parent / "kit" / "glyphs.blood").write_text("\n".join(lines))
    print(f"{len(table)} glyphs")


main()

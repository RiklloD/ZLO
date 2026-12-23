#!/usr/bin/env python3
"""Makes `fonts/ZLOMath.ttf`, the face formulas are set in, from Latin Modern Math 1.959. Needs
fontTools; run it with the path of `latinmodern-math.otf` (from https://ctan.org/pkg/lm-math), once,
after changing what is kept.

- Only what the formulas of `zlo.kit.formula` can ask for stays: letters, Greek, the mathematical
  alphabets, operators, arrows, delimiters, and every larger size and piece of them.
- The outlines become quadratic, so that a glyph's box can be read from the file.
- The renderer draws text, not glyph numbers: glyph N also answers to the character U+E000 + N, which
  is how a larger bracket or a piece of one is drawn.
- The baseline stands 0.8 of the size under the top of a line as high as the size.

The licence (GUST Font License) asks for another name and a manifest: `latinmodernmath-NOTICE.txt`."""
import sys
from pathlib import Path

from fontTools import subset
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables._c_m_a_p import CmapSubtable

HERE = Path(__file__).parent / "fonts"
PRIVATE = 0xE000
KEEP = [
    (0x20, 0x7E), (0xA0, 0xA0), (0xAC, 0xAC), (0xB0, 0xB1), (0xB7, 0xB7), (0xD7, 0xD7), (0xF7, 0xF7), (0x131, 0x131), (0x237, 0x237),
    (0x300, 0x308), (0x30A, 0x30C), (0x338, 0x338), (0x391, 0x3F6), (0x2016, 0x2016), (0x2020, 0x2022), (0x2026, 0x2026),
    (0x2032, 0x2037), (0x2040, 0x2040), (0x2057, 0x2057), (0x20D7, 0x20D7), (0x2100, 0x214F), (0x2190, 0x21FF), (0x2200, 0x22FF), (0x2308, 0x230B),
    (0x23B0, 0x23B1), (0x23DC, 0x23E1), (0x25A0, 0x25FF), (0x2660, 0x2667), (0x27C2, 0x27C2), (0x27E6, 0x27EF), (0x27F5, 0x27FF),
    (0x2A00, 0x2A06), (0x2A7D, 0x2A7E), (0x2AAF, 0x2AB0), (0x2ABE, 0x2ABE), (0x1D400, 0x1D7FF),
]


def main(source):
    font = TTFont(source)
    o = subset.Options()
    o.layout_features = []
    o.glyph_names = False
    o.name_IDs = [0, 1, 2, 3, 4, 5, 6]
    o.drop_tables += ["FFTM", "GDEF", "GPOS", "GSUB"]
    s = subset.Subsetter(o)
    s.populate(unicodes=[c for a, b in KEEP for c in range(a, b + 1)])
    s.subset(font)

    order = font.getGlyphOrder()
    drawn = font.getGlyphSet()
    glyf = newTable("glyf")
    glyf.glyphOrder = order
    glyf.glyphs = {}
    for name in order:
        pen = TTGlyphPen(drawn)
        drawn[name].draw(Cu2QuPen(pen, 1.0, reverse_direction=True))
        glyf.glyphs[name] = pen.glyph()
    font["loca"] = newTable("loca")
    font["glyf"] = glyf
    maxp = font["maxp"]
    maxp.tableVersion = 0x00010000
    for k in "maxZones maxTwilightPoints maxStorage maxFunctionDefs maxInstructionDefs maxStackElements maxSizeOfInstructions maxComponentElements maxPoints maxContours maxCompositePoints maxCompositeContours maxComponentDepth".split():
        setattr(maxp, k, 1 if k == "maxZones" else 0)
    del font["CFF "]
    font.sfntVersion = "\000\001\000\000"
    font["post"].formatType = 3.0

    cmap = dict(font.getBestCmap())
    assert len(order) <= 0x1900, "more glyphs than private characters"
    assert not any(PRIVATE <= c < PRIVATE + 0x1900 for c in cmap)
    for i, name in enumerate(order):
        cmap[PRIVATE + i] = name
    tables = []
    for kind, plat, enc in ((4, 3, 1), (12, 3, 10)):
        t = CmapSubtable.newSubtable(kind)
        t.platformID, t.platEncID, t.language = plat, enc, 0
        t.cmap = {c: n for c, n in cmap.items() if kind == 12 or c < 0x10000}
        tables.append(t)
    font["cmap"].tables = tables

    em = font["head"].unitsPerEm
    up, down = round(em * 0.8), round(em * 0.2)
    font["hhea"].ascent, font["hhea"].descent, font["hhea"].lineGap = up, -down, 0
    os2 = font["OS/2"]
    os2.sTypoAscender, os2.sTypoDescender, os2.sTypoLineGap = up, -down, 0
    os2.usWinAscent, os2.usWinDescent = up, down
    for n in font["name"].names:
        if n.nameID in (1, 3, 4, 6):
            n.string = "ZLO Math" if n.nameID != 6 else "ZLOMath-Regular"
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    font.save(HERE / "ZLOMath.ttf")
    print(len(order), "glyphs", (HERE / "ZLOMath.ttf").stat().st_size, "bytes")


main(sys.argv[1])

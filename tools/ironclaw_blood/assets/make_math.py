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
    metrics(HERE / "ZLOMath.ttf")


def metrics(path):
    """`app/rich/math_table.blood`: the sizes the layout needs, so that no file is read for them."""
    f = TTFont(path)
    order, glyf, hmtx, math, em = f.getGlyphOrder(), f["glyf"], f["hmtx"], f["MATH"].table, f["head"].unitsPerEm
    at = {n: i for i, n in enumerate(order)}
    k = lambda v: round(v * 1000 / em)
    for n in order:
        glyf[n].recalcBounds(glyf)
    size = [(k(hmtx[n][0]), k(getattr(glyf[n], "yMax", 0)), k(-getattr(glyf[n], "yMin", 0))) for n in order]
    info = math.MathGlyphInfo
    pairs = lambda cov, vals: sorted((at[g], k(v.Value)) for g, v in zip(cov.glyphs, vals))
    ital = pairs(info.MathItalicsCorrectionInfo.Coverage, info.MathItalicsCorrectionInfo.ItalicsCorrection)
    top = pairs(info.MathTopAccentAttachment.TopAccentCoverage, info.MathTopAccentAttachment.TopAccentAttachment)
    var = math.MathVariants
    grow, wide, sizes, parts = [], [], [], []
    for rows_, cov, made in ((grow, var.VertGlyphCoverage, var.VertGlyphConstruction), (wide, var.HorizGlyphCoverage, var.HorizGlyphConstruction)):
        for g, c in sorted(zip(cov.glyphs, made), key=lambda x: at[x[0]]):
            a = c.GlyphAssembly
            mine = [(at[r.VariantGlyph], k(r.AdvanceMeasurement)) for r in c.MathGlyphVariantRecord]
            them = [(at[p.glyph], k(p.StartConnectorLength), k(p.EndConnectorLength), k(p.FullAdvance), p.PartFlags & 1) for p in a.PartRecords] if a else []
            rows_.append((at[g], len(sizes), len(mine), k(a.ItalicsCorrection.Value) if a else 0, len(parts), len(them)))
            sizes += mine
            parts += them
    runs = []
    for c, n in sorted((c, at[n]) for c, n in f.getBestCmap().items() if not PRIVATE <= c < PRIVATE + 0x1900):
        if runs and runs[-1][1] + 1 == c and runs[-1][2] + (c - runs[-1][0]) == n:
            runs[-1][1] = c
        else:
            runs.append([c, c, n])
    C = math.MathConstants
    val = lambda n: getattr(C, n).Value if hasattr(getattr(C, n), "Value") else getattr(C, n)
    names = """script_scale=ScriptPercentScaleDown script_script_scale=ScriptScriptPercentScaleDown delimited_sub_formula_min_height=DelimitedSubFormulaMinHeight
        display_operator_min_height=DisplayOperatorMinHeight math_leading=MathLeading axis_height=AxisHeight accent_base_height=AccentBaseHeight flattened_accent_base_height=FlattenedAccentBaseHeight
        subscript_shift_down=SubscriptShiftDown subscript_top_max=SubscriptTopMax subscript_baseline_drop_min=SubscriptBaselineDropMin superscript_shift_up=SuperscriptShiftUp
        superscript_shift_up_cramped=SuperscriptShiftUpCramped superscript_bottom_min=SuperscriptBottomMin superscript_baseline_drop_max=SuperscriptBaselineDropMax sub_superscript_gap_min=SubSuperscriptGapMin
        superscript_bottom_max_with_subscript=SuperscriptBottomMaxWithSubscript space_after_script=SpaceAfterScript upper_limit_gap_min=UpperLimitGapMin upper_limit_baseline_rise_min=UpperLimitBaselineRiseMin
        lower_limit_gap_min=LowerLimitGapMin lower_limit_baseline_drop_min=LowerLimitBaselineDropMin fraction_num_shift_up=FractionNumeratorShiftUp fraction_num_display_shift_up=FractionNumeratorDisplayStyleShiftUp
        fraction_den_shift_down=FractionDenominatorShiftDown fraction_den_display_shift_down=FractionDenominatorDisplayStyleShiftDown fraction_num_gap_min=FractionNumeratorGapMin
        fraction_num_display_gap_min=FractionNumDisplayStyleGapMin fraction_rule_thickness=FractionRuleThickness fraction_den_gap_min=FractionDenominatorGapMin fraction_den_display_gap_min=FractionDenomDisplayStyleGapMin
        overbar_vertical_gap=OverbarVerticalGap overbar_rule_thickness=OverbarRuleThickness radical_vertical_gap=RadicalVerticalGap radical_display_vertical_gap=RadicalDisplayStyleVerticalGap
        radical_rule_thickness=RadicalRuleThickness radical_extra_ascender=RadicalExtraAscender radical_kern_before_degree=RadicalKernBeforeDegree radical_kern_after_degree=RadicalKernAfterDegree"""
    consts = [(a, val(b) / (100 if "scale" in a else em)) for a, b in (x.split("=") for x in names.split())]
    rows = lambda v, n: "\n".join("    " + ", ".join(v[i:i + n]) + "," for i in range(0, len(v), n))
    tup = lambda v: ["(" + ", ".join(map(str, x)) + ")" for x in v]
    out = f'''/// The measures of `fonts/ZLOMath.ttf` that formulas are laid out by, in thousandths of the size.
/// Written by assets/make_math.py; do not edit.
namespace zlo.rich.math_table

pub const OVERLAP: f32 = {var.MinConnectorOverlap / em}
/// Every glyph: how far it moves the pen, how high it reaches and how deep.
pub const SIZES: [(i16, i16, i16); {len(size)}] = [
{rows(tup(size), 12)}
]
/// The glyphs of characters: first, last, and the glyph of the first.
pub const RUNS: [(u32, u32, u16); {len(runs)}] = [
{rows(tup(runs), 10)}
]
/// How far a slanted glyph leans out, and where an accent sits, for the ones that say so.
pub const LEANS: [(u16, i16); {len(ital)}] = [
{rows(tup(ital), 14)}
]
pub const TOPS: [(u16, i16); {len(top)}] = [
{rows(tup(top), 14)}
]
/// What grows upright: the glyph, its larger sizes (from, count), the lean of the one put together
/// and its pieces (from, count).
pub const GROWS: [(u16, u16, u16, i16, u16, u16); {len(grow)}] = [
{rows(tup(grow), 8)}
]
/// The same of what grows to the side: a brace over a term, an arrow under words, a broad hat.
pub const WIDENS: [(u16, u16, u16, i16, u16, u16); {len(wide)}] = [
{rows(tup(wide), 8)}
]
pub const LARGER: [(u16, i16); {len(sizes)}] = [
{rows(tup(sizes), 14)}
]
/// Pieces: the glyph, the overlap it allows at both ends, its length, and 1 where it repeats.
pub const PIECES: [(u16, i16, i16, i16, u8); {len(parts)}] = [
{rows(tup(parts), 8)}
]

pub fn constants() -> math.tex.MathConstants {{
    math.tex.MathConstants {{
{chr(10).join(f"        {a}: {b:.4f}" for a, b in consts)}
        radical_degree_bottom_raise_percent: {float(C.RadicalDegreeBottomRaisePercent)}
    }}
}}
'''
    (HERE.parent.parent / "app/rich/math_table.blood").write_text(out)
    print(len(size), "sizes", len(grow), "grow", len(wide), "widen", len(sizes), "larger", len(parts), "pieces")


if sys.argv[1] == "--measures":
    metrics(HERE / "ZLOMath.ttf")
else:
    main(sys.argv[1])

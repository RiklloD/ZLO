#!/usr/bin/env python3
"""Prepares the text faces Blood cannot derive while drawing. Needs fontTools; run it
from anywhere, once, after replacing a font. The OFL allows both changes (neither family
reserves its name).

- `HostGrotesk-Oblique.ttf`: the regular cut slanted by 12 degrees, for emphasis in
  replies. The family ships no italic; Rune slants it while drawing.
- Every face gets lines 1.25 times its size apart, Rune's default, with the baseline where
  Rune puts it: Blood takes a paragraph's leading from its font, which says 1.33.
- `HostGrotesk-Loose.ttf`: the regular cut with lines 1.5 times the size apart, for the
  small wrapped descriptions of settings. Blood takes a paragraph's leading from its font.
- `HostGrotesk-Title.ttf`, `HostGrotesk-Lead.ttf`, `HostGrotesk-Name.ttf`: the semibold and medium cuts with its letters closer, for
  large type; the renderer has no letter spacing of its own.
- `JetBrainsMono-*.ttf` lose their ligatures, so `->` stays two characters wide and
  reads as typed, as in the Rune app."""
import math
from pathlib import Path

from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

HERE = Path(__file__).parent / "fonts"


def save(font, path):
    font["head"].modified = font["head"].created  # the same bytes on every run
    font.recalcTimestamp = False
    font.save(path)


# The middle of a line above its baseline, in ems: half of ascent less descent as each family
# came. Kept here because `lines` writes over both.
MIDDLE = {"HostGrotesk": 0.35, "JetBrainsMono": 0.36}
# Those ascents and descents, in ems. They stay in the fields only Windows reads: the Linux host rounds with
# them, as Rune does, to find a line's baseline (`line_base` in `text_linux.c`).
OWN = {"HostGrotesk": (1.015, 0.315), "JetBrainsMono": (1.02, 0.3)}


def lines(font, family, ratio):
    """Lines `ratio` ems apart, their baseline where the face's own ascent and descent centre
    it. FreeType rounds ascent and descent up, so both leave room for that."""
    em, hhea, os2 = font["head"].unitsPerEm, font["hhea"], font["OS/2"]
    base = MIDDLE[family] * em
    body = 1.15 * em
    hhea.ascent = os2.sTypoAscender = round(base + body / 2)
    hhea.descent = os2.sTypoDescender = round(base - body / 2)
    hhea.lineGap = os2.sTypoLineGap = round(ratio * em) - (hhea.ascent - hhea.descent)
    os2.usWinAscent, os2.usWinDescent = (round(x * em) for x in OWN[family])


def oblique():
    font = TTFont(HERE / "HostGrotesk-Regular.ttf")
    glyphs = font.getGlyphSet()
    slant = (1, 0, math.tan(math.radians(12)), 1, 0, 0)
    new = {}
    for name in font.getGlyphOrder():
        pen, rec = TTGlyphPen(None), DecomposingRecordingPen(glyphs)
        glyphs[name].draw(rec)
        rec.replay(TransformPen(pen, slant))
        new[name] = pen.glyph()
    for name, g in new.items():
        font["glyf"][name] = g
    for tag in ("fpgm", "prep", "cvt ", "gasp", "hdmx", "VDMX", "LTSH", "fvar", "gvar", "avar", "HVAR", "MVAR", "STAT"):
        if tag in font:
            del font[tag]
    for rec in font["name"].names:
        if rec.nameID in (1, 4, 6, 16):
            text = str(rec)
            rec.string = text.replace("Regular", "Oblique") if "Regular" in text else text + (
                "Oblique" if rec.nameID == 6 else " Oblique")
    save(font, HERE / "HostGrotesk-Oblique.ttf")


def loose():
    font = TTFont(HERE / "HostGrotesk-Regular.ttf")
    lines(font, "HostGrotesk", 1.5)
    for rec in font["name"].names:
        if rec.nameID in (1, 4, 6, 16):
            rec.string = str(rec).replace("Regular", "Loose") if "Regular" in str(rec) else str(rec) + (
                "Loose" if rec.nameID == 6 else " Loose")
    save(font, HERE / "HostGrotesk-Loose.ttf")


def closer(name, by, cut="SemiBold"):
    """A cut with every letter `by` thousandths of the size nearer the next."""
    font = TTFont(HERE / f"HostGrotesk-{cut}.ttf")
    advances = font["hmtx"].metrics
    for glyph, (advance, bearing) in advances.items():
        if advance:
            advances[glyph] = (advance - by, bearing)
    for rec in font["name"].names:
        if rec.nameID in (1, 4, 6, 16):
            rec.string = str(rec).replace(cut, name)
    save(font, HERE / f"HostGrotesk-{name}.ttf")


def plain_mono(path):
    font = TTFont(path)
    gsub = font["GSUB"].table
    drop = {i for i, f in enumerate(gsub.FeatureList.FeatureRecord) if f.FeatureTag in ("calt", "liga", "clig", "dlig")}
    if not drop:
        return
    for script in gsub.ScriptList.ScriptRecord:
        for lang in [script.Script.DefaultLangSys] + [r.LangSys for r in script.Script.LangSysRecord]:
            if lang:
                lang.FeatureIndex = [i for i in lang.FeatureIndex if i not in drop]
                lang.FeatureCount = len(lang.FeatureIndex)
    for i in drop:
        gsub.FeatureList.FeatureRecord[i].FeatureTag = "xxxx"
    save(font, path)


for face in sorted(HERE.glob("*Mono-*.ttf")) + sorted(HERE.glob("HostGrotesk-*.ttf")):
    cut = TTFont(face)
    lines(cut, face.name.split("-")[0], 1.25)
    save(cut, face)
oblique()
loose()
closer("Title", 22)
closer("Lead", 14)
closer("Name", 6, "Medium")
for mono in sorted(HERE.glob("JetBrainsMono-*.ttf")):
    plain_mono(mono)
print("faces ready")

#!/usr/bin/env python3
"""Prepares the text faces Blood cannot derive while drawing. Needs fontTools; run it
from anywhere, once, after replacing a font. The OFL allows both changes (neither family
reserves its name).

- `HostGrotesk-Oblique.ttf`: the regular cut slanted by 12 degrees, for emphasis in
  replies. The family ships no italic; Rune slants it while drawing.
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


oblique()
for mono in sorted(HERE.glob("JetBrainsMono-*.ttf")):
    plain_mono(mono)
print("faces ready")

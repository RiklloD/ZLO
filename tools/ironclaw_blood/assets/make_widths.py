"""Writes app/rich/widths.blood: how wide the letters of the interface's typeface are, for laying out
diagrams where no window measures text. Run: python assets/make_widths.py"""
import os
from fontTools.ttLib import TTFont
here = os.path.dirname(os.path.abspath(__file__))
f = TTFont(os.path.join(here, "fonts/HostGrotesk-Regular.ttf"))
g = TTFont(os.path.join(here, "fonts/HostGrotesk-SemiBold.ttf"))
def table(f):
    cmap, hmtx, em = f.getBestCmap(), f["hmtx"], f["head"].unitsPerEm
    def w(c): return round(hmtx[cmap[c]][0] * 1000 / em) if c in cmap else 600
    return [w(c) for c in range(32, 127)], [w(c) for c in range(160, 384)]
def rows(v):
    return ",\n".join("    " + ", ".join(str(x) for x in v[i:i + 24]) for i in range(0, len(v), 24))
a, b = table(f); c, _ = table(g)
out = f'''/// How wide the letters of the interface's typeface are, in thousandths of its size. Written by
/// assets/make_widths.py; do not edit.
namespace zlo.rich.widths

const PLAIN: [u16; {len(a)}] = [
{rows(a)},
]
const BOLD: [u16; {len(c)}] = [
{rows(c)},
]
/// U+00A0 to U+017F.
const LATIN: [u16; {len(b)}] = [
{rows(b)},
]

/// The width of `text` set in one line of `pt` points.
pub fn of(text: str, pt: f32, bold: bool = false) -> f32 {{
    let sum: u64 = 0
    for c in text.chars() {{
        let n = c.to_u32().to_u64()
        sum += if n >= 32 && n < 127 {{ (if bold {{ BOLD[n - 32] }} else {{ PLAIN[n - 32] }}).to_u64() }}
            else if n >= 160 && n < 384 {{ LATIN[n - 160].to_u64() }}
            else if n >= 0x1100 && (n < 0x2000 || n >= 0x2E80) {{ 1000 }}
            else {{ 620 }}
    }}
    sum.to_f32() * pt / 1000.0
}}
'''
open(os.path.join(here, "../app/rich/widths.blood"), "w").write(out)

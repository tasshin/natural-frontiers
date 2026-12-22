# /// script
# requires-python = ">=3.10"
# dependencies = ["fonttools"]
# ///
"""Bake the HUD typefaces in `assets/fonts/` from Google Fonts (all SIL OFL 1.1).

egui rasterizes plain glyphs and ignores OpenType features, so Alegreya Sans
(old-style, proportional figures by default) gets its lining tabular figures
baked straight into the character map: treasury and date readouts then keep a
steady width while they tick. Alegreya Sans is also subset to Latin +
punctuation. Marcellus carries a Reserved Font Name and ships unmodified.

    uv run scripts/bake_fonts.py
"""

from __future__ import annotations

import io
import urllib.request
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont

BASE = "https://raw.githubusercontent.com/google/fonts/main/ofl"
OUT = Path(__file__).resolve().parent.parent / "assets" / "fonts"
UNICODES = [
    *range(0x20, 0x7F),
    *range(0xA0, 0x250),  # Latin-1, Extended-A/B
    *range(0x1E00, 0x1F00),  # Latin Extended Additional
    *range(0x2010, 0x2028),  # dashes, quotes, daggers, ellipsis
    0x2030, 0x2032, 0x2033, 0x2039, 0x203A, 0x20AC,
    0x2190, 0x2191, 0x2192, 0x2193, 0x2212, 0x2248, 0x2260, 0x2264, 0x2265, 0x221E, 0x00D7,
]


def fetch(path: str) -> bytes:
    with urllib.request.urlopen(f"{BASE}/{path}", timeout=60) as r:
        return r.read()


def single_subst(font: TTFont, tag: str) -> dict[str, str]:
    """Merged glyph -> glyph map of every single substitution under `tag`."""
    gsub = font["GSUB"].table
    out: dict[str, str] = {}
    for rec in gsub.FeatureList.FeatureRecord:
        if rec.FeatureTag != tag:
            continue
        for li in rec.Feature.LookupListIndex:
            for st in gsub.LookupList.Lookup[li].SubTable:
                st = getattr(st, "ExtSubTable", st)
                if st.LookupType == 1:
                    out.update(st.mapping)
    return out


def bake_figures(font: TTFont) -> None:
    lnum, tnum = single_subst(font, "lnum"), single_subst(font, "tnum")
    for table in font["cmap"].tables:
        for ch in "0123456789":
            g = table.cmap.get(ord(ch))
            if g is None:
                continue
            g = lnum.get(g, g)
            table.cmap[ord(ch)] = tnum.get(g, g)
    cmap, hmtx = font.getBestCmap(), font["hmtx"]
    widths = {hmtx[cmap[ord(ch)]][0] for ch in "0123456789"}
    assert len(widths) == 1, f"figures are not tabular: {widths}"


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for weight in ("Medium", "Bold"):
        font = TTFont(io.BytesIO(fetch(f"alegreyasans/AlegreyaSans-{weight}.ttf")))
        bake_figures(font)
        opts = subset.Options()
        opts.layout_features = ["kern"]
        opts.name_IDs = ["*"]
        opts.notdef_outline = True
        sub = subset.Subsetter(opts)
        sub.populate(unicodes=UNICODES)
        sub.subset(font)
        path = OUT / f"AlegreyaSans-{weight}.ttf"
        font.save(path)
        print(f"{path.name}: {path.stat().st_size / 1024:.0f} KB")
    for src, dst in [
        ("marcellus/Marcellus-Regular.ttf", "Marcellus-Regular.ttf"),
        ("marcellus/OFL.txt", "Marcellus-OFL.txt"),
        ("alegreyasans/OFL.txt", "AlegreyaSans-OFL.txt"),
    ]:
        (OUT / dst).write_bytes(fetch(src))
        print(dst)


if __name__ == "__main__":
    main()

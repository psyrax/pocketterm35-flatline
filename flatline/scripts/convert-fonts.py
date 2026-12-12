"""Convert the fonts (woff2) to TTF for Slint.

WOFF2 is a lossless wrapper: decompressing it gives back the original sfnt tables.
Usage: /opt/miniconda3/envs/flatline/bin/python scripts/convert-fonts.py SRC_DIR DEST_DIR
"""
import pathlib
import sys

from fontTools.ttLib import TTFont

src, dest = (pathlib.Path(a) for a in sys.argv[1:3])
files = sorted(src.glob("*.woff2"))
if not files:
    sys.exit(f"no .woff2 files in {src}: point SRC_DIR at the folder with the .woff2 fonts")
for f in files:
    font = TTFont(f)
    font.flavor = None
    out = dest / (f.stem + ".ttf")
    font.save(out)
    name = font["name"].getDebugName(4)
    print(f"{f.name} -> {out} ({name}, weight {font['OS/2'].usWeightClass})")

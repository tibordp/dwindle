#!/bin/sh
# Builds the icon font from Tabler's, keeping only the icons listed here, so that
# the full set never enters the repo or the binary. It writes
# crates/ui/assets/icons.ttf, its licence, and crates/ui/src/widgets/icon_glyphs.rs.
# Add an icon by adding its name (tabler.io/icons) and running this again; the build
# needs none of it.
set -e
VERSION=3.50.0
ICONS="
activity
backspace
battery-2
calculator
calendar
check
chevron-left
chevron-right
clipboard
clock
cloud
cloud-fog
cloud-rain
cloud-snow
cloud-storm
device-gamepad-2
device-tablet
divide
dots
droplet
equal
eraser
eye
file
folder
folder-plus
haze
haze-moon
home
info-circle
key
layout-grid
minus
moon
mouse
notes
pencil
player-play
plus
power
printer
qrcode
refresh
screen-share
search
server
settings
snail
sun
sunrise
sunset
tag
terminal-2
trash
usb
wind
wifi
wifi-1
wifi-off
world
x
"
cd "$(dirname "$0")/.."
BASE=https://cdn.jsdelivr.net/npm/@tabler/icons-webfont@$VERSION
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL -o "$work/full.ttf" "$BASE/dist/fonts/tabler-icons.ttf"
curl -fsSL -o "$work/full.css" "$BASE/dist/tabler-icons.css"
curl -fsSL -o crates/ui/assets/icons.LICENSE "$BASE/LICENSE"
uv run --with fonttools python -I - "$work" "$VERSION" $ICONS <<'EOF'
import re
import sys

from fontTools import subset
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

work, version, names = sys.argv[1], sys.argv[2], sys.argv[3:]
css = open(f"{work}/full.css").read()
points = {}
for name in names:
    found = re.search(r"\.ti-%s:before\s*\{\s*content:\s*\"\\([0-9a-fA-F]+)\"" % re.escape(name), css)
    if not found:
        sys.exit(f"no icon called {name}")
    points[name] = int(found.group(1), 16)

options = subset.Options()
options.hinting = False
options.layout_features = []
options.name_IDs = [1, 2]
options.notdef_outline = False
options.glyph_names = False
font = TTFont(f"{work}/full.ttf")
subsetter = subset.Subsetter(options)
subsetter.populate(unicodes=points.values())
subsetter.subset(font)

# Tabler's glyphs sit flush left in their cells, so an icon centred by its cell
# wouldn't be: move each to the middle of its cell. Vertically they're fine, and
# that keeps the Wi-Fi icons' dots in one place.
glyphs = font.getGlyphSet()
for name in font.getGlyphOrder():
    bounds = BoundsPen(glyphs)
    glyphs[name].draw(bounds)
    if not bounds.bounds:
        continue
    advance = font["hmtx"][name][0]
    dx = (advance - bounds.bounds[0] - bounds.bounds[2]) / 2
    outline = DecomposingRecordingPen(glyphs)
    glyphs[name].draw(outline)
    pen = TTGlyphPen(None)
    outline.replay(TransformPen(pen, (1, 0, 0, 1, dx, 0)))
    glyph = pen.glyph()
    glyph.recalcBounds(font["glyf"])
    font["glyf"][name] = glyph
    font["hmtx"][name] = (advance, glyph.xMin)
font.save("crates/ui/assets/icons.ttf")

with open("crates/ui/src/widgets/icon_glyphs.rs", "w") as out:
    out.write(f"//! Written by scripts/icons.sh, from Tabler {version}: the characters in the icon font.\n\n")
    for name, point in sorted(points.items()):
        out.write(f"pub const {name.upper().replace('-', '_')}: char = '\\u{{{point:x}}}';\n")
EOF
ls -l crates/ui/assets/icons.ttf

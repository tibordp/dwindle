#!/bin/sh
# Builds the icon font from Tabler's, keeping only the icons listed here, so that
# the full set never enters the repo or the binary. It writes
# crates/ui/assets/icons.ttf, its licence, and crates/ui/src/widgets/icon_glyphs.rs.
# Add an icon by adding its name (tabler.io/icons) and running this again; the build
# needs none of it. A name ending in -filled is the icon's filled style, which Tabler
# keeps in a font of its own, and is copied in from there.
set -e
VERSION=3.50.0
ICONS="
activity
arrow-back-up
arrows-shuffle
backspace
battery-2
bluetooth
bomb
calculator
calendar
check
chess
chess-bishop
chess-bishop-filled
chess-filled
chess-king
chess-king-filled
chess-knight
chess-knight-filled
chess-queen
chess-queen-filled
chess-rook
chess-rook-filled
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
disc
divide
dots
droplet
equal
eraser
eye
file
flag
folder
folder-plus
grid-3x3
haze
haze-moon
home
info-circle
key
layout-grid
list-numbers
lock
microphone-2
minus
moon
mouse
music
network
notes
pencil
player-pause
player-play
player-skip-back
player-skip-forward
playlist
playlist-add
plus
power
printer
qrcode
refresh
repeat
repeat-once
robot
screen-share
search
server
settings
snail
square-number-2
sun
sunrise
sunset
tag
terminal-2
trash
usb
users
volume
wifi
wifi-1
wifi-off
wind
world
x
"
cd "$(dirname "$0")/.."
BASE=https://cdn.jsdelivr.net/npm/@tabler/icons-webfont@$VERSION
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL -o "$work/full.ttf" "$BASE/dist/fonts/tabler-icons.ttf"
curl -fsSL -o "$work/full.css" "$BASE/dist/tabler-icons.css"
curl -fsSL -o "$work/filled.ttf" "$BASE/dist/fonts/tabler-icons-filled.ttf"
curl -fsSL -o "$work/filled.css" "$BASE/dist/tabler-icons-filled.css"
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


def codepoints(css, wanted):
    found = {}
    for name, look_for in wanted:
        point = re.search(r"\.ti-%s:before\s*\{\s*content:\s*\"\\([0-9a-fA-F]+)\"" % re.escape(look_for), css)
        if not point:
            sys.exit(f"no icon called {name}")
        found[name] = int(point.group(1), 16)
    return found


# A filled icon is under its plain name in the filled font's stylesheet.
points = codepoints(open(f"{work}/full.css").read(), [(n, n) for n in names if not n.endswith("-filled")])
filled = codepoints(open(f"{work}/filled.css").read(), [(n, n.removesuffix("-filled")) for n in names if n.endswith("-filled")])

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

# The filled icons, copied in from a subset of their own font under their own codepoints,
# which the outline font doesn't use.
if filled:
    other = TTFont(f"{work}/filled.ttf")
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=filled.values())
    subsetter.subset(other)
    assert other["head"].unitsPerEm == font["head"].unitsPerEm
    source = other.getBestCmap()
    for name, point in filled.items():
        glyph = f"filled-{name}"
        font["glyf"][glyph] = other["glyf"][source[point]]
        font["hmtx"][glyph] = other["hmtx"][source[point]]
        for table in font["cmap"].tables:
            if table.isUnicode():
                table.cmap[point] = glyph
    # The glyph table puts the glyphs added to it in its own order, which the font takes.
    font.setGlyphOrder(list(font["glyf"].glyphOrder))
    points.update(filled)

# Tabler's glyphs sit flush left in their cells, so an icon centred by its cell
# wouldn't be: move each to the middle of its cell. Vertically most are fine, and
# leaving them keeps the Wi-Fi icons' dots in one place; the chess pieces stand low,
# and go to the middle of the line, as a board's squares want them.
glyphs = font.getGlyphSet()
cmap = font.getBestCmap()
upright = {cmap[point] for name, point in points.items() if name.startswith("chess")}
middle = (font["hhea"].ascent + font["hhea"].descent) / 2
for name in font.getGlyphOrder():
    bounds = BoundsPen(glyphs)
    glyphs[name].draw(bounds)
    if not bounds.bounds:
        continue
    advance = font["hmtx"][name][0]
    dx = (advance - bounds.bounds[0] - bounds.bounds[2]) / 2
    dy = middle - (bounds.bounds[1] + bounds.bounds[3]) / 2 if name in upright else 0
    outline = DecomposingRecordingPen(glyphs)
    glyphs[name].draw(outline)
    pen = TTGlyphPen(None)
    outline.replay(TransformPen(pen, (1, 0, 0, 1, dx, dy)))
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

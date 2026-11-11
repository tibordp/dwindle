#!/bin/sh
# Takes the screenshots in site/screenshots/ from a running Dwindle, over SSH: the home screen,
# the Games folder, the system sheet, each game part played, Notes, the calendar, Settings,
# and some of them in dark mode. Run it again after changing the UI.
#
#   scripts/screenshots.sh            from dwindle.local
#   DWINDLE_HOST=HOST scripts/screenshots.sh
#
# The games start from the saves in scripts/screenshots/, put in place over SFTP, and Notes
# shows only the note there. The Dwindle's own saves are copied first and put back at the
# end, its own notes are set aside and put back, and the dark mode setting is put back too.
# Taps go where this version's layout puts things. It needs your key in the Dwindle's
# authorized_keys, and ImageMagick's magick.
set -eu
cd "$(dirname "$0")/.."
HOST=${DWINDLE_HOST:-dwindle.local}
OUT=site/screenshots
FIXTURES=scripts/screenshots
NOTES=/var/local/apps/notes
NOTE=$NOTES/1790000000.txt
mkdir -p "$OUT"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

d() { ssh -o BatchMode=yes -o ConnectTimeout=8 "root@$HOST" "$@"; }
put() { printf 'put "%s" "%s"\n' "$1" "$2" | sftp -q -b - -o BatchMode=yes "root@$HOST" >/dev/null; }
# Lets the panel finish before a dump.
settle() { sleep "${1:-3}"; }
shot() {
    settle "${2:-3}"
    d screen dump > "$tmp/$1.pgm"
    magick "$tmp/$1.pgm" "$OUT/$1.png"
    echo "$OUT/$1.png"
}
# Runs sftp's commands on stdin.
sftp_do() { sftp -q -b - -o BatchMode=yes "root@$HOST" >/dev/null; }
# Stops APP, so that the next time it's opened it reads its save afresh.
restart() { d app signal "$1" 9 >/dev/null 2>&1 || true; }
open() { d app "$1" >/dev/null; }
tap() { d screen tap "$1" "$2" >/dev/null; }

# The Dwindle's own saves, put back at the end.
for app in chess 2048 minesweeper sudoku; do
    file=/var/local/apps/$app/$app.json
    if d cat "$file" > "$tmp/own-$app.json" 2>/dev/null && [ -s "$tmp/own-$app.json" ]; then
        echo "$file" >> "$tmp/own"
    fi
done
dark=$(d settings /display/dark | sed -n '1s/.*= //p')
restore() {
    d settings /display/dark "$dark" >/dev/null
    while read -r file; do
        app=$(basename "$file" .json)
        put "$tmp/own-$app.json" "$file"
        restart "$app"
    done < "$tmp/own" 2>/dev/null || true
    echo "rm $NOTE" | sftp_do 2>&1 || true
    # The Dwindle's own notes, back where they were.
    while read -r name; do
        printf 'rename "%s" "%s"\n' "$NOTES/$name.aside" "$NOTES/$name"
    done < "$tmp/notes" 2>/dev/null | sftp_do || true
    restart notes
    open launcher
    rm -rf "$tmp"
}
trap restore EXIT

d settings /display/dark false >/dev/null
open launcher
for app in chess 2048 minesweeper sudoku; do
    put "$FIXTURES/$app.json" "/var/local/apps/$app/$app.json"
    restart "$app"
done
# The Dwindle's own notes, set aside: Notes lists only files ending in .txt.
d ls "$NOTES" 2>/dev/null | awk '$NF ~ /\.txt$/ { print $NF }' > "$tmp/notes" || true
while read -r name; do
    printf 'rename "%s" "%s"\n' "$NOTES/$name" "$NOTES/$name.aside"
done < "$tmp/notes" | sftp_do
put "$FIXTURES/note.txt" "$NOTE"
restart notes

# The home screen, and the Games folder open on it.
shot home
tap 409 1043
shot games
tap 536 300
settle 2

# Each game, part played.
open chess
settle 4
# White's knight on f3, picked up to show where it can go.
tap 690 942
shot chess
open sudoku
settle 4
# A square with a 5 in it, which rings the other 5s.
tap 418 368
shot sudoku
open minesweeper
shot minesweeper 4
open 2048
shot 2048 4

open notes
settle 4
# The note, open.
tap 400 175
shot notes
open calendar
shot calendar 4

# The system sheet, over the open apps.
open chess
settle 4
d screen sheet >/dev/null
shot sheet
d screen sheet >/dev/null

open settings
shot settings 4

# Dark mode.
d settings /display/dark true >/dev/null
open launcher
shot home-dark 5
open chess
shot chess-dark 4

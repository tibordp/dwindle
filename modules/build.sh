#!/bin/sh
# Builds the modules of ours that Amazon's own kernel loads, in Docker, from Amazon's source
# in kernel/: the ones for dwindle's kernel come with it, from modules/build-kernel.sh. See
# modules/README.md. A named volume keeps the unpacked
# tree between runs, as a Mac's filesystem can't hold it: the kernel's has names that
# differ only in case. The modules built go in kernel/out/lib/modules/3.0.35-lab126.
#
#   modules/build.sh                   for the Paperwhite 3's, into kernel/out
#   BOARD=kindle10 modules/build.sh    for the Kindle basic 10th generation's, into kernel/out-kindle10
set -e
cd "$(dirname "$0")/.."
BOARD=${BOARD:-paperwhite3}
case "$BOARD" in
    paperwhite3) ARCHIVE=Kindle_src_5.16.2.1.1_4097470002.tar.gz OUT=kernel/out ;;
    kindle10) ARCHIVE=Kindle_src_5.18.1.1.1_4769670023.tar.gz OUT=kernel/out-kindle10 ;;
    *) echo "BOARD is paperwhite3 or kindle10" >&2; exit 2 ;;
esac
if [ ! -f "kernel/$ARCHIVE" ]; then
    echo "kernel/$ARCHIVE is missing; modules/README.md says where it comes from" >&2
    exit 1
fi
mkdir -p "$OUT"
docker build -q -t dwindle-kernel-build modules >/dev/null
docker run --rm \
    -e BOARD="$BOARD" \
    -v dwindle-kernel:/k \
    -v "$PWD/kernel/$ARCHIVE":/archive.tar.gz:ro \
    -v "$PWD/modules":/in:ro \
    -v "$PWD/$OUT":/out \
    dwindle-kernel-build \
    sh /in/in-container.sh

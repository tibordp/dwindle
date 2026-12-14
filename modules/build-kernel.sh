#!/bin/sh
# Builds dwindle's kernel and every module for it, in Docker: Amazon's source with the
# platform's patch series applied and its config fragment over their config. See
# modules/README.md. It's left in the platform's directory as it goes on the Kindle's root:
# boot/zImage and lib/modules/<release>, with kernel.config.diff beside them, every option
# that came out different from Amazon's.
#
#   modules/build-kernel.sh                  wario's, the Paperwhite 3's, in kernel/out/wario
#   PLATFORM=rex modules/build-kernel.sh     rex's, the Kindle basic 10th generation's, in kernel/out/rex
#   PLATFORM=yoshi modules/build-kernel.sh   yoshi's, the Kindle 4's, in kernel/out/yoshi
set -e
cd "$(dirname "$0")/.."
PLATFORM=${PLATFORM:-wario}
case "$PLATFORM" in
    wario) ARCHIVE=Kindle_src_5.16.2.1.1_4097470002.tar.gz RELEASE=3.0.35-dwindle ;;
    rex) ARCHIVE=Kindle_src_5.18.1.1.1_4769670023.tar.gz RELEASE=4.1.15-dwindle ;;
    yoshi) ARCHIVE=Kindle_src_4.1.4_3543630001.tar.gz RELEASE=2.6.31-rt11-dwindle ;;
    *) echo "PLATFORM is wario, rex or yoshi" >&2; exit 2 ;;
esac
# Yoshi's 2.6.31 needs a compiler of its time.
IMAGE=dwindle-kernel-build DOCKERFILE=modules/Dockerfile
[ "$PLATFORM" != yoshi ] || { IMAGE=dwindle-kernel-build-yoshi; DOCKERFILE=modules/Dockerfile.yoshi; }
OUT=kernel/out/$PLATFORM
if [ ! -f "kernel/$ARCHIVE" ]; then
    echo "kernel/$ARCHIVE is missing; modules/README.md says where it comes from" >&2
    exit 1
fi
BUILD=$(git rev-parse --short=10 HEAD)
[ -z "$(git status --porcelain)" ] || BUILD="$BUILD-dirty"
mkdir -p "$OUT"
docker build -q -t "$IMAGE" -f "$DOCKERFILE" modules >/dev/null
docker run --rm \
    -e BUILD="$BUILD" \
    -e PLATFORM="$PLATFORM" \
    -v dwindle-kernel:/k \
    -v "$PWD/kernel/$ARCHIVE":/archive.tar.gz:ro \
    -v "$PWD/modules":/in:ro \
    -v "$PWD/$OUT":/out \
    --hostname kindle \
    "$IMAGE" \
    sh /in/kernel-in-container.sh
echo "built $OUT/boot/zImage, $(wc -c < "$OUT/boot/zImage") bytes, and $OUT/lib/modules/$RELEASE"

#!/bin/sh
# Builds dwindle's kernel, Amazon's with modules/kernel.config over their config, in Docker.
# See modules/README.md. It's left in kernel/out/zImage.
set -e
cd "$(dirname "$0")/.."
ARCHIVE=Kindle_src_5.16.2.1.1_4097470002.tar.gz
if [ ! -f "kernel/$ARCHIVE" ]; then
    echo "kernel/$ARCHIVE is missing; modules/README.md says where it comes from" >&2
    exit 1
fi
BUILD=$(git rev-parse --short=10 HEAD)
[ -z "$(git status --porcelain)" ] || BUILD="$BUILD-dirty"
mkdir -p kernel/out
docker build -q -t dwindle-kernel-build modules >/dev/null
docker run --rm \
    -e BUILD="$BUILD" \
    -v dwindle-kernel:/k \
    -v "$PWD/kernel/$ARCHIVE":/archive.tar.gz:ro \
    -v "$PWD/modules":/in:ro \
    -v "$PWD/kernel/out":/out \
    dwindle-kernel-build \
    sh /in/kernel-in-container.sh
echo "built kernel/out/zImage, $(wc -c < kernel/out/zImage) bytes"

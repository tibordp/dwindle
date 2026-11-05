#!/bin/sh
# Builds the kernel modules dwindle needs that stock doesn't have, in Docker, from
# Amazon's source in kernel/. See modules/README.md. A named volume keeps the unpacked
# tree between runs, as a Mac's filesystem can't hold it: the kernel's has names that
# differ only in case. What's built goes in kernel/out.
set -e
cd "$(dirname "$0")/.."
ARCHIVE=Kindle_src_5.16.2.1.1_4097470002.tar.gz
if [ ! -f "kernel/$ARCHIVE" ]; then
    echo "kernel/$ARCHIVE is missing; modules/README.md says where it comes from" >&2
    exit 1
fi
mkdir -p kernel/out
docker build -q -t dwindle-kernel-build modules >/dev/null
docker run --rm \
    -v dwindle-kernel:/k \
    -v "$PWD/kernel/$ARCHIVE":/archive.tar.gz:ro \
    -v "$PWD/modules":/in:ro \
    -v "$PWD/kernel/out":/out \
    dwindle-kernel-build \
    sh /in/in-container.sh
# Part of the main build, which shouldn't need Amazon's source to build.
cp kernel/out/dwindle_buffer.ko modules/

#!/bin/sh
# Puts what modules/build.sh and modules/build-kernel.sh built on a Kindle, through dwindle's
# shell: kernel/out is laid out as the root is. The modules go first and the kernel last, as
# dwindle's kernel loads only its own. The new kernel is the one booted from the next boot on.
#
#   modules/install.sh [HOST]
set -e
cd "$(dirname "$0")/../kernel/out"
HOST=${1:-${KINDLE_HOST:-192.168.0.64}}
put() {
    ssh -o BatchMode=yes -o ConnectTimeout=8 "root@$HOST" install "/$1" < "$1" | head -1
}
[ -f boot/zImage ] || { echo "kernel/out/boot/zImage is missing: modules/build-kernel.sh builds it" >&2; exit 1; }
find lib/modules -name '*.ko' | sort | while read -r module; do put "$module"; done
put boot/zImage

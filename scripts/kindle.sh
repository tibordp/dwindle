#!/bin/sh
# Build dwindle and run it on the Kindle over SSH.
#
#   scripts/kindle.sh build            cross-compile (needs cargo-zigbuild)
#
# Through dwindle, while it is running:
#   scripts/kindle.sh update           build, install, arm, reboot into it and wait for it
#   scripts/kindle.sh shell [cmd]      dwindle's shell
#
# Through stock:
#   scripts/kindle.sh hosted [args]    build, copy to /tmp on the Kindle, run with --hosted
#   scripts/kindle.sh ssh [cmd]        shell on the Kindle
#   scripts/kindle.sh log              print the last PID 1 boot log
#   scripts/kindle.sh install          put /sbin/dwindle, the waveform and the shim on the rootfs
#   scripts/kindle.sh arm              boot dwindle once on the next boot
#   scripts/kindle.sh uninstall        restore Amazon's /sbin/init
set -eu

KINDLE_HOST=${KINDLE_HOST:-192.168.0.64}
KINDLE_PORT=${KINDLE_PORT:-2222}
DWINDLE_PORT=${DWINDLE_PORT:-22}
TARGET=armv7-unknown-linux-musleabihf
BIN=target/$TARGET/release/dwindle

cd "$(dirname "$0")/.."

k() {
    ssh -p "$KINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

# dwindle's shell on PID 1.
d() {
    ssh -p "$DWINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

build() {
    cargo zigbuild --release --target "$TARGET"
}

cmd=${1:-}
[ $# -gt 0 ] && shift
case "$cmd" in
    build) build ;;
    update)
        d status >/dev/null
        build
        d install < "$BIN"
        d arm
        d reboot || true
        echo "waiting for dwindle to come back..."
        sleep 10
        for _ in $(seq 60); do
            if d status 2>/dev/null; then
                exit 0
            fi
            # Stock answering means the new build didn't come up.
            if k true 2>/dev/null; then
                echo "came up in stock; scripts/kindle.sh log for what happened" >&2
                exit 1
            fi
            sleep 3
        done
        echo "no answer from the Kindle" >&2
        exit 1
        ;;
    shell) d "$@" ;;
    hosted)
        build
        k 'cat > /tmp/dwindle && chmod +x /tmp/dwindle' < "$BIN"
        k /tmp/dwindle --hosted "$@"
        ;;
    ssh) k "$@" ;;
    log) k 'cat /var/local/dwindle/boot.log' ;;
    install)
        build
        k 'cat > /tmp/dwindle' < "$BIN"
        k 'cat > /tmp/init.dwindle' < shim/init
        k 'set -e
            sh -n /tmp/init.dwindle
            # First install: refuse unless /sbin/init is still the stock 5.16.2.1.1 one.
            if [ ! -e /sbin/init.orig ]; then
                md5sum /sbin/init | grep -q 0a269aebd272b98a02bca338e4c8c688
            fi
            mount -o rw,remount /
            trap "sync; mount -o ro,remount /" EXIT
            [ -e /sbin/init.orig ] || cp -p /sbin/init /sbin/init.orig
            cp /tmp/dwindle /sbin/dwindle.new && chmod 755 /sbin/dwindle.new && mv /sbin/dwindle.new /sbin/dwindle
            mkdir -p /lib/firmware/dwindle
            cp /var/local/eink/waveforms/*.wrf.gz /lib/firmware/dwindle/epdc.wrf.gz
            cp /tmp/init.dwindle /sbin/init.new && chmod 755 /sbin/init.new && mv /sbin/init.new /sbin/init
            ls -la /sbin/init /sbin/init.orig /sbin/dwindle /lib/firmware/dwindle'
        # SSH access and an initial RNG seed live on /var/local.
        k 'mkdir -p /var/local/dwindle && cat > /var/local/dwindle/authorized_keys' < "${DWINDLE_PUBKEY:-$HOME/.ssh/id_ed25519.pub}"
        head -c 512 /dev/urandom | k 'cat > /var/local/dwindle/random-seed'
        ;;
    arm) k 'mount -o rw,remount / && touch /etc/dwindle.arm && sync; mount -o ro,remount /; ls -la /etc/dwindle.arm' ;;
    uninstall)
        k 'set -e; [ -e /sbin/init.orig ]
            mount -o rw,remount /
            trap "sync; mount -o ro,remount /" EXIT
            rm -f /etc/dwindle.arm
            cp /sbin/init.orig /sbin/init.new && mv /sbin/init.new /sbin/init
            md5sum /sbin/init'
        ;;
    *)
        sed -n '2,16p' "$0"
        exit 2
        ;;
esac

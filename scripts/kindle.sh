#!/bin/sh
# Build dwindle and run it on the Kindle over SSH.
#
#   scripts/kindle.sh build            cross-compile both builds (needs cargo-zigbuild)
#
# Through dwindle, while it is running:
#   scripts/kindle.sh update           build, install, arm, reboot into it and wait for it
#   scripts/kindle.sh shell [cmd]      dwindle's shell
#   scripts/kindle.sh recovery         build recovery and boot it once from the trial slot,
#                                      where its Replace recovery tile makes it recovery
#
# Through recovery, with KINDLE_PASSWORD set to the password its screen shows, over USB
# unless RECOVERY_HOST says otherwise:
#   scripts/kindle.sh recovery-shell [cmd]   recovery's shell
#   scripts/kindle.sh recovery-leave         build, install the main build, reboot into it
#
# Through stock:
#   scripts/kindle.sh ssh [cmd]        shell on the Kindle
#   scripts/kindle.sh log              print the last PID 1 boot log
#   scripts/kindle.sh install          put both builds and the shim on the rootfs
#   scripts/kindle.sh arm              boot dwindle once on the next boot
#   scripts/kindle.sh uninstall        restore Amazon's /sbin/init
#
# With DWINDLE_RELEASE set to an unpacked release, its binaries are installed and nothing
# is built.
set -eu

# As ssh's askpass, for recovery's password.
if [ -n "${KINDLE_ASKPASS:-}" ]; then
    printf '%s\n' "$KINDLE_PASSWORD"
    exit 0
fi

KINDLE_HOST=${KINDLE_HOST:-192.168.0.64}
KINDLE_PORT=${KINDLE_PORT:-2222}
DWINDLE_PORT=${DWINDLE_PORT:-22}
RECOVERY_HOST=${RECOVERY_HOST:-192.168.15.244}
TARGET=armv7-unknown-linux-musleabihf
BIN=target/$TARGET/release/dwindle
RECOVERY_TARGET=target/recovery
RECOVERY_BIN=$RECOVERY_TARGET/$TARGET/release/dwindle
SHIM_BIN=target/$TARGET/release/dwindle-shim
if [ -n "${DWINDLE_RELEASE:-}" ]; then
    DWINDLE_RELEASE=$(cd "$DWINDLE_RELEASE" && pwd)
    BIN=$DWINDLE_RELEASE/dwindle.main
    RECOVERY_BIN=$DWINDLE_RELEASE/dwindle.recovery
    SHIM_BIN=$DWINDLE_RELEASE/init
fi

cd "$(dirname "$0")/.."

k() {
    ssh -p "$KINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

# dwindle's shell on PID 1.
d() {
    ssh -p "$DWINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

# Recovery's shell: a new host key each boot, and a password each boot.
r() {
    KINDLE_ASKPASS=1 SSH_ASKPASS="$0" SSH_ASKPASS_REQUIRE=force ssh -p "$DWINDLE_PORT" \
        -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
        -o PreferredAuthentications=password -o ConnectTimeout=8 "root@$RECOVERY_HOST" "$@"
}

build() {
    [ -z "${DWINDLE_RELEASE:-}" ] || return 0
    cargo zigbuild --release --target "$TARGET"
}

# The shim, built alone: it's its own small binary.
build_shim() {
    [ -z "${DWINDLE_RELEASE:-}" ] || return 0
    cargo zigbuild --release -p dwindle-shim --target "$TARGET"
    echo "shim $(wc -c < "$SHIM_BIN") bytes"
}

# Fails if the recovery build reaches for a feature it must do without.
build_recovery() {
    [ -z "${DWINDLE_RELEASE:-}" ] || return 0
    CARGO_TARGET_DIR=$RECOVERY_TARGET cargo zigbuild --release --no-default-features --target "$TARGET"
    if LC_ALL=C strings "$RECOVERY_BIN" | grep -E '/var/local|authorized_keys|3\.0\.35-dwindle|4\.1\.15-dwindle'; then
        echo "recovery must not depend on /var/local or our kernel: see docs/recovery.md" >&2
        exit 1
    fi
    echo "main $(wc -c < "$BIN" 2>/dev/null || echo '?') bytes, recovery $(wc -c < "$RECOVERY_BIN") bytes"
}

# Waits for the main build to answer after a reboot.
wait_for_dwindle() {
    echo "waiting for dwindle to come back..."
    sleep 10
    for _ in $(seq 60); do
        if d status 2>/dev/null; then
            return 0
        fi
        # Stock answering means the shim isn't installed and the new build didn't come up.
        if k true 2>/dev/null; then
            echo "came up in stock; scripts/kindle.sh log prints the boot log" >&2
            exit 1
        fi
        sleep 3
    done
    # With the shim installed, a build that doesn't come up leads to recovery, which takes a
    # password and so doesn't answer here.
    echo "dwindle didn't answer: if the Kindle came up in recovery, its password is on the" \
        "panel, for KINDLE_PASSWORD=... scripts/kindle.sh recovery-shell" >&2
    exit 1
}

cmd=${1:-}
[ $# -gt 0 ] && shift
case "$cmd" in
    build)
        build
        build_recovery
        build_shim
        ;;
    update)
        d status >/dev/null
        build
        d install < "$BIN"
        d arm
        d reboot || true
        wait_for_dwindle
        ;;
    shell) d "$@" ;;
    recovery)
        d status >/dev/null
        build_recovery
        d install trial < "$RECOVERY_BIN"
        d arm trial
        d reboot || true
        echo "rebooting into the recovery build from the trial slot: its password is on the panel," \
            "and its Replace recovery tile makes it recovery"
        ;;
    recovery-shell) r "$@" ;;
    recovery-leave)
        build
        r install < "$BIN"
        r arm
        r reboot || true
        wait_for_dwindle
        ;;
    ssh) k "$@" ;;
    log) k 'cat /var/local/dwindle/boot.log' ;;
    install)
        build
        build_recovery
        build_shim
        k 'cat > /tmp/dwindle' < "$BIN"
        k 'cat > /tmp/dwindle-recovery' < "$RECOVERY_BIN"
        k 'cat > /tmp/init.dwindle' < "$SHIM_BIN"
        k 'set -e
            # First install: refuse unless /sbin/init is still the stock 5.16.2.1.1 one.
            if [ ! -e /sbin/init.orig ]; then
                md5sum /sbin/init | grep -q 0a269aebd272b98a02bca338e4c8c688
            fi
            mount -o rw,remount /
            trap "sync; mount -o ro,remount /" EXIT
            [ -e /sbin/init.orig ] || cp -p /sbin/init /sbin/init.orig
            cp /tmp/dwindle /sbin/dwindle.new && chmod 755 /sbin/dwindle.new && mv /sbin/dwindle.new /sbin/dwindle.main
            cp /tmp/dwindle-recovery /sbin/dwindle.new && chmod 755 /sbin/dwindle.new && mv /sbin/dwindle.new /sbin/dwindle.recovery
            cp /tmp/init.dwindle /sbin/init.new && chmod 755 /sbin/init.new && mv /sbin/init.new /sbin/init
            ls -la /sbin/init /sbin/init.orig /sbin/dwindle.main /sbin/dwindle.recovery'
        # SSH access and an initial RNG seed live on /var/local.
        k 'mkdir -p /var/local/dwindle && cat > /var/local/dwindle/authorized_keys' < "${DWINDLE_PUBKEY:-$HOME/.ssh/id_ed25519.pub}"
        head -c 512 /dev/urandom | k 'cat > /var/local/dwindle/random-seed'
        ;;
    arm) k 'mount -o rw,remount / && echo main > /etc/dwindle.slot && sync; mount -o ro,remount /; ls -la /etc/dwindle.slot' ;;
    uninstall)
        k 'set -e; [ -e /sbin/init.orig ]
            mount -o rw,remount /
            trap "sync; mount -o ro,remount /" EXIT
            rm -f /etc/dwindle.slot
            cp /sbin/init.orig /sbin/init.new && mv /sbin/init.new /sbin/init
            md5sum /sbin/init'
        ;;
    *)
        sed -n '2,25p' "$0"
        exit 2
        ;;
esac

#!/bin/sh
# Build dwindle and run it on the Kindle over SSH.
#
#   scripts/kindle.sh build            cross-compile the builds (needs cargo-zigbuild): the main
#                                      build for each of Lab126's platforms, wario, rex and yoshi,
#                                      or for DWINDLE_PLATFORM alone, with our kernel from
#                                      kernel/out/<platform> (yoshi's runs on Amazon's), into
#                                      target/<platform>; recovery and the shim, the same for
#                                      every platform
#
# The commands below find which platform the Kindle is, from its device tree or its
# /proc/cpuinfo, unless DWINDLE_PLATFORM says.
#
# Through dwindle, while it is running:
#   scripts/kindle.sh update           build, install, arm, reboot into it and wait for it
#   scripts/kindle.sh shell [cmd]      dwindle's shell
#   scripts/kindle.sh recovery         build recovery and boot it once from the trial slot,
#                                      where its Replace recovery tile makes it recovery
#
# Through recovery, with its password, dwindle unless KINDLE_PASSWORD says otherwise (as its
# screen shows), over USB unless RECOVERY_HOST says otherwise:
#   scripts/kindle.sh recovery-shell [cmd]   recovery's shell
#   scripts/kindle.sh recovery-leave         build, install the main build, reboot into it
#
# Through stock, at KINDLE_HOST and KINDLE_PORT:
#   scripts/kindle.sh ssh [cmd]        shell on the Kindle
#   scripts/kindle.sh log              print the last PID 1 boot log
#   scripts/kindle.sh install          put the main build for its platform, recovery and the
#                                      shim on the rootfs
#   scripts/kindle.sh arm              boot dwindle once on the next boot
#   scripts/kindle.sh uninstall        restore Amazon's /sbin/init
#
# With DWINDLE_RELEASE set to an unpacked release, its binaries are installed and nothing
# is built.
set -eu
export KINDLE_PASSWORD="${KINDLE_PASSWORD:-dwindle}"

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
PLATFORMS="wario rex yoshi"
RECOVERY_TARGET=target/recovery
RECOVERY_BIN=$RECOVERY_TARGET/$TARGET/release/dwindle
SHIM_BIN=target/$TARGET/release/dwindle-shim
if [ -n "${DWINDLE_RELEASE:-}" ]; then
    DWINDLE_RELEASE=$(cd "$DWINDLE_RELEASE" && pwd)
    RECOVERY_BIN=$DWINDLE_RELEASE/dwindle.recovery
    SHIM_BIN=$DWINDLE_RELEASE/init
fi

# The main build for a platform.
main_bin() {
    if [ -n "${DWINDLE_RELEASE:-}" ]; then
        echo "$DWINDLE_RELEASE/dwindle.main.$1"
    else
        echo "target/$1/$TARGET/release/dwindle"
    fi
}

cd "$(dirname "$0")/.."

k() {
    ssh -p "$KINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

# dwindle's shell on PID 1.
d() {
    ssh -p "$DWINDLE_PORT" -o BatchMode=yes -o ConnectTimeout=8 "root@$KINDLE_HOST" "$@"
}

# Recovery's shell: a new host key each boot, and its password.
r() {
    KINDLE_ASKPASS=1 SSH_ASKPASS="$0" SSH_ASKPASS_REQUIRE=force ssh -p "$DWINDLE_PORT" \
        -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
        -o PreferredAuthentications=password -o ConnectTimeout=8 "root@$RECOVERY_HOST" "$@"
}

# Lab126's platform of the Kindle that the shell given reaches, stock's, dwindle's or
# recovery's: rex's kernels have a device tree that says so, wario's have none, and yoshi's
# kernel names the board in /proc/cpuinfo.
platform_through() {
    if [ -n "${DWINDLE_PLATFORM:-}" ]; then
        echo "$DWINDLE_PLATFORM"
    elif "$1" cat /proc/device-tree/compatible 2>/dev/null | tr '\0' '\n' | grep -qx 'amzn,imx6sll-rex'; then
        echo rex
    elif "$1" cat /proc/cpuinfo 2>/dev/null | grep -q '^Hardware.*YOSHI'; then
        echo yoshi
    else
        echo wario
    fi
}

# The main build for a platform, with our kernel for it built in, except on yoshi, which
# runs on Amazon's kernel and has no touchscreen, for which Trackpad is left out.
build() {
    [ -z "${DWINDLE_RELEASE:-}" ] || return 0
    features=
    [ "$1" = yoshi ] && features="--no-default-features --features base"
    # shellcheck disable=SC2086
    DWINDLE_PLATFORM=$1 CARGO_TARGET_DIR=target/$1 cargo zigbuild --release --target "$TARGET" $features
    echo "main for $1 $(wc -c < "$(main_bin "$1")") bytes"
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
    if LC_ALL=C strings "$RECOVERY_BIN" | grep -E '/var/local|authorized_keys|3\.0\.35-dwindle|4\.1\.15-dwindle|2\.6\.31-rt11-dwindle'; then
        echo "recovery must not depend on /var/local or our kernel: see docs/recovery.md" >&2
        exit 1
    fi
    echo "recovery $(wc -c < "$RECOVERY_BIN") bytes"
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
    echo "dwindle didn't answer: if the Kindle came up in recovery, scripts/kindle.sh" \
        "recovery-shell reaches it" >&2
    exit 1
}

cmd=${1:-}
[ $# -gt 0 ] && shift
case "$cmd" in
    build)
        for platform in ${DWINDLE_PLATFORM:-$PLATFORMS}; do
            build "$platform"
        done
        build_recovery
        build_shim
        ;;
    update)
        d status >/dev/null
        platform=$(platform_through d)
        build "$platform"
        d install < "$(main_bin "$platform")"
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
        r status >/dev/null
        platform=$(platform_through r)
        build "$platform"
        r install < "$(main_bin "$platform")"
        r arm
        r reboot || true
        wait_for_dwindle
        ;;
    ssh) k "$@" ;;
    log) k 'cat /var/local/dwindle/boot.log' ;;
    install)
        k true
        platform=$(platform_through k)
        echo "installing on a Kindle on $platform"
        build "$platform"
        build_recovery
        build_shim
        k 'cat > /tmp/dwindle' < "$(main_bin "$platform")"
        k 'cat > /tmp/dwindle-recovery' < "$RECOVERY_BIN"
        k 'cat > /tmp/init.dwindle' < "$SHIM_BIN"
        k 'set -e
            # First install: refuse unless /sbin/init is still the stock one, of the firmware
            # dwindle knows: 5.16.2.1.1 on the Paperwhite 3, 5.18.1.1.1 on the Kindle basic 10th
            # generation, 4.1.4 on the Kindle 4.
            if [ ! -e /sbin/init.orig ]; then
                md5sum /sbin/init | grep -qE "0a269aebd272b98a02bca338e4c8c688|e74e48e88840db096de5c95382b18494|22c6921a87831ae523ada1798a31cf86"
            fi
            mount -o rw,remount /
            trap "sync; mount -o ro,remount /" EXIT
            [ -e /sbin/init.orig ] || cp -p /sbin/init /sbin/init.orig
            cp /tmp/dwindle /sbin/dwindle.new && chmod 755 /sbin/dwindle.new && mv /sbin/dwindle.new /sbin/dwindle.main
            # The Kindle 4 keeps stock as its recovery: dwindle'"'"'s recovery build is untried there.
            if [ "'"$platform"'" = yoshi ]; then
                [ -e /sbin/dwindle.recovery ] || cp -p /sbin/init.orig /sbin/dwindle.recovery
            else
                cp /tmp/dwindle-recovery /sbin/dwindle.new && chmod 755 /sbin/dwindle.new && mv /sbin/dwindle.new /sbin/dwindle.recovery
            fi
            cp /tmp/init.dwindle /sbin/init.new && chmod 755 /sbin/init.new && mv /sbin/init.new /sbin/init
            # Where dwindle mounts its data partition. The Kindle 4 has no /var/local on its
            # root, only in the /var that stock mounts over it, so it is made on the root itself.
            mkdir -p /tmp/dwindle-root && mount -o bind / /tmp/dwindle-root
            mkdir -p /tmp/dwindle-root/var/local
            umount /tmp/dwindle-root && rmdir /tmp/dwindle-root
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

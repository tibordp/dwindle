#!/bin/sh
# Boots the real ARMv7 shim as PID 1 under QEMU, on an ext3 root as bare as the
# Kindle's: read-only, with only console and null in /dev. Every boot is told panic=0,
# so that if the shim didn't set the timeout itself, a dying PID 1 would hang and the
# case would time out. A slot here reports its PID, the panic timeout, the root's mount
# mode and whether /etc/dwindle.slot is there on the serial port, and dies or powers off
# as told. The kernel is OpenWrt's generic one, as Amazon's needs a Kindle.
set -e
cd "$(dirname "$0")/.."
cargo zigbuild --release -p dwindle-shim --target armv7-unknown-linux-musleabihf >/dev/null 2>&1
exec docker run --rm -i \
    -v "$PWD/target/armv7-unknown-linux-musleabihf/release:/build:ro" \
    -v dwindle-qemu-cache:/cache \
    rust:1-bookworm bash -s <<'SCRIPT'
set -u
[ -s /build/dwindle-shim ] || { echo "no shim built"; exit 2; }
KERNEL_URL=https://downloads.openwrt.org/releases/23.05.5/targets/armsr/armv7/openwrt-23.05.5-armsr-armv7-generic-kernel.bin
export DEBIAN_FRONTEND=noninteractive
apt-get -qq update >/dev/null 2>&1
apt-get -qq install -y --no-install-recommends qemu-system-arm >/dev/null 2>&1 || { echo "no qemu"; exit 2; }
dpkg --add-architecture armhf
apt-get -qq update >/dev/null 2>&1
cd /cache
[ -s kernel.bin ] || curl -fsSL -o kernel.bin "$KERNEL_URL" || { echo "no kernel"; exit 2; }
[ -s busybox ] || { apt-get -qq download busybox-static:armhf >/dev/null 2>&1 && dpkg -x busybox-static_*.deb bb && cp bb/bin/busybox busybox && rm -rf bb busybox-static_*.deb; }
[ -s busybox ] || { echo "no busybox"; exit 2; }
W=$(mktemp -d)
failures=0

slot() { # NAME THEN
    cat > "$W/root/sbin/dwindle.$1" <<S
#!/bin/sh
exec >/dev/console 2>&1
/bin/busybox mount -t proc proc /proc
root=\$(/bin/busybox grep ' / ' /proc/mounts | /bin/busybox grep -v rootfs | /bin/busybox cut -d' ' -f4 | /bin/busybox cut -d, -f1)
slotfile=none
[ -e /etc/dwindle.slot ] && slotfile=there
echo "REPORT $1 pid=\$\$ panic=\$(/bin/busybox cat /proc/sys/kernel/panic) root=\$root slotfile=\$slotfile dev=\$(/bin/busybox ls /dev | /bin/busybox wc -l)"
/bin/busybox umount /proc
$2
S
    chmod 755 "$W/root/sbin/dwindle.$1"
}

fresh() {
    rm -rf "$W/root" "$W/disk"
    mkdir -p "$W/root"/{sbin,bin,etc,proc,dev}
    cp /build/dwindle-shim "$W/root/sbin/init"
    cp /cache/busybox "$W/root/bin/busybox"
    chmod 755 "$W/root/bin/busybox" "$W/root/sbin/init"
    ln -s busybox "$W/root/bin/sh"
    mknod "$W/root/dev/console" c 5 1
    mknod "$W/root/dev/null" c 1 3
    slot main 'exit 1'
    slot recovery '/bin/busybox poweroff -f'
}

# run WHAT TIMEOUT EXPECTED-REPORTS...: boots until it powers off or the time's up.
run() {
    what=$1; limit=$2; shift 2
    mke2fs -q -t ext3 -b 4096 -d "$W/root" -F "$W/disk" 64M >/dev/null 2>&1
    timeout "$limit" qemu-system-arm -M virt -cpu cortex-a15 -m 256 -nographic -no-user-config -nodefaults -serial stdio \
        -kernel /cache/kernel.bin -append "root=/dev/vda ro rootwait console=ttyAMA0 panic=0 quiet" \
        -drive "file=$W/disk,format=raw,if=none,id=d" -device virtio-blk-device,drive=d >"$W/log" 2>&1 </dev/null
    got=$(tr -d '\r' <"$W/log" | grep -E '^REPORT ' || true)
    want=$(printf '%s\n' "$@")
    if [ "$got" = "$want" ]; then
        echo "ok   $what"
    else
        echo "FAIL $what"; echo "  got:"; echo "$got" | sed 's/^/    /'; echo "  wanted:"; echo "$want" | sed 's/^/    /'
        echo "  log tail:"; tr -d '\r' <"$W/log" | tail -12 | cut -c1-110 | sed 's/^/    /'
        failures=$((failures + 1))
    fi
}

R="pid=1 panic=10 root=ro slotfile=none dev=2"

fresh; run "no slot boots recovery" 120 "REPORT recovery $R"
fresh; echo main > "$W/root/etc/dwindle.slot"
run "a slot that dies panics, reboots, and lands in recovery" 180 "REPORT main $R" "REPORT recovery $R"
fresh; echo nosuch > "$W/root/etc/dwindle.slot"; run "a missing slot falls to recovery" 120 "REPORT recovery $R"
fresh; echo main > "$W/root/etc/dwindle.slot"; printf 'x' > "$W/root/sbin/dwindle.main"
run "a corrupt slot falls to recovery" 120 "REPORT recovery $R"
fresh; printf '../../bin/sh\n' > "$W/root/etc/dwindle.slot"; run "a path isn't a name" 120 "REPORT recovery $R"
# Nothing to run: the shim returns, PID 1 dies, and it reboots rather than hang.
fresh; rm "$W/root/sbin/dwindle.recovery"
run "with nothing to run, nothing reports" 40 ""
reboots=$(tr -d '\r' <"$W/log" | grep -c 'Rebooting in 10 seconds' || true)
if [ "$reboots" -ge 2 ]; then echo "ok   and it keeps rebooting, $reboots times so far"; else echo "FAIL rebooted $reboots times"; tr -d '\r' <"$W/log" | tail -8 | cut -c1-110; failures=$((failures + 1)); fi
echo "$failures failed"
[ "$failures" = 0 ]
SCRIPT

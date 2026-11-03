#!/bin/sh
# Runs the real shim through what it does in a throwaway root, in Docker: it really
# remounts, unlinks and execs, which its unit tests can't. The slots are little scripts
# that say who they are and whether the root was left read-only.
set -e
cd "$(dirname "$0")/.."
cargo zigbuild --release -p dwindle-shim --target aarch64-unknown-linux-musl >/dev/null 2>&1
exec docker run --rm -i --privileged \
    -v "$PWD/target/aarch64-unknown-linux-musl/release/dwindle-shim:/shim:ro" \
    busybox:1.36-musl sh -s <<'SCRIPT'
set -u
panic=$(cat /proc/sys/kernel/panic)
trap 'echo "$panic" > /proc/sys/kernel/panic' EXIT
R=/r
mkdir -p $R
failures=0

fresh() {
    umount $R 2>/dev/null
    mount -t tmpfs tmpfs $R
    mkdir -p $R/sbin $R/etc $R/proc $R/bin
    cp /bin/busybox $R/bin/busybox
    ln -s busybox $R/bin/sh
    cp /shim $R/sbin/init
    for name in dwindle.main dwindle.prev dwindle.recovery; do
        printf '#!/bin/sh\nif /bin/busybox touch /probe 2>&-; then ro=writable; else ro=readonly; fi\necho "%s $ro"\n' "$name" > $R/sbin/$name
        chmod 755 $R/sbin/$name
    done
}

# check WHAT EXPECTED-OUTPUT
check() {
    # As the kernel leaves it.
    mount -o remount,ro $R
    got=$(chroot $R /sbin/init 2>&1) || got="exit $?"
    mount -o remount,rw $R
    slot=gone
    [ -e $R/etc/dwindle.slot ] && slot=there
    if [ "$got" = "$2" ] && [ "$slot" = gone ]; then
        echo "ok   $1"
    else
        echo "FAIL $1: got [$got] slot [$slot], wanted [$2]"
        failures=$((failures + 1))
    fi
}

fresh;                                              check "no slot is recovery"             "dwindle.recovery readonly"
fresh; echo main > $R/etc/dwindle.slot;             check "a slot boots once"               "dwindle.main readonly"
                                                    check "and only once"                   "dwindle.recovery readonly"
fresh; echo prev > $R/etc/dwindle.slot;             check "any slot by name"                "dwindle.prev readonly"
fresh; echo recovery > $R/etc/dwindle.slot;         check "recovery by name"                "dwindle.recovery readonly"
fresh; echo ../../bin/sh > $R/etc/dwindle.slot;     check "a path isn't a name"             "dwindle.recovery readonly"
fresh; printf '\377\000x' > $R/etc/dwindle.slot;    check "a garbled slot file is no slot"  "dwindle.recovery readonly"
fresh; echo nosuchslot > $R/etc/dwindle.slot;       check "a missing slot falls to recovery" "dwindle.recovery readonly"
fresh; echo main > $R/etc/dwindle.slot; printf 'x' > $R/sbin/dwindle.main
                                                    check "a corrupt slot falls to recovery" "dwindle.recovery readonly"
fresh; rm $R/sbin/dwindle.recovery;                 check "no recovery ends in a reboot"    "exit 1"
fresh; echo main > $R/etc/dwindle.slot; rm $R/sbin/dwindle.main $R/sbin/dwindle.recovery
                                                    check "nothing to run ends in a reboot" "exit 1"
umount $R
echo "$failures failed"
[ "$failures" = 0 ]
SCRIPT

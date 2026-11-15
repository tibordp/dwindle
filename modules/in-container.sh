# The inside of modules/build.sh: the modules of ours that Amazon's own kernel loads.
set -e

# Rex's Amazon kernel, the Kindle basic 10th generation's, 4.1.15: only kexec, which boots ours. Its
# tree is built whole once, with Amazon's config, for the CRCs of what the kernel exports,
# which MODVERSIONS has a module match. Their panel driver doesn't build from their source,
# and nothing here needs it.
# Unexported: Vivante's GPU driver has a make variable of the same name.
platform=${PLATFORM:-wario}
unset PLATFORM
if [ "$platform" = rex ]; then
    RELEASE=4.1.15-lab126
    VERMAGIC="$RELEASE SMP preempt mod_unload modversions ARMv7 p2v8"
    TREE=/k/rex-amazons
    JOBS=$(nproc)
    if [ ! -f "$TREE/Module.symvers" ]; then
        echo "building Amazon's kernel once, for its symbols' CRCs..."
        rm -rf "$TREE"
        mkdir "$TREE"
        tar xzOf /archive.tar.gz gplrelease/linux-4.1.15.tar.gz | tar xz -C "$TREE"
        cd "$TREE"
        sed 's/^CONFIG_FB_MXC_EINK_V2_PANEL=m/# CONFIG_FB_MXC_EINK_V2_PANEL is not set/' /in/rex/config-4.1.15-lab126 > .config
        yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
        make -j"$JOBS" zImage modules > /tmp/amazons.log 2>&1 || { grep -B2 -A12 -E 'error|Error' /tmp/amazons.log | tail -40; exit 1; }
    fi
    cd "$TREE"
    KEXEC=/k/rex-kexec
    rm -rf "$KEXEC"
    mkdir "$KEXEC"
    cp /in/dwindle_kexec.c "$KEXEC/kexec.c"
    cp arch/arm/kernel/relocate_kernel.S "$KEXEC/"
    printf 'obj-m := dwindle_kexec.o\ndwindle_kexec-y := kexec.o relocate_kernel.o\nccflags-y := -DDWINDLE_KEXEC_DT\n' > "$KEXEC/Kbuild"
    make M="$KEXEC" modules > /tmp/kexec.log 2>&1 || { tail -30 /tmp/kexec.log; exit 1; }
    grep -iE 'warning' /tmp/kexec.log || true
    OUT="/out/lib/modules/$RELEASE/extra"
    mkdir -p "$OUT"
    arm-linux-gnueabi-readelf -p .modinfo "$KEXEC/dwindle_kexec.ko" | grep -q "vermagic=$VERMAGIC" || { echo "dwindle_kexec.ko doesn't have $RELEASE's vermagic" >&2; exit 1; }
    arm-linux-gnueabi-strip --strip-debug -o "$OUT/dwindle_kexec.ko" "$KEXEC/dwindle_kexec.ko"
    echo "built lib/modules/$RELEASE/extra/dwindle_kexec.ko: vermagic $VERMAGIC"
    exit 0
fi
# Wario's, the Paperwhite 3's, 3.0.35.
RELEASE=3.0.35-lab126
VERMAGIC="$RELEASE preempt mod_unload ARMv7 p2v8"
JOBS=$(nproc)

if [ ! -d /k/wario-amazons ]; then
    echo "unpacking..."
    mkdir /k/wario-amazons
    tar xzOf /archive.tar.gz gplrelease/linux-3.0.35.tar.gz | tar xz -C /k/wario-amazons
fi
cd /k/wario-amazons

# From the original each time, so that this can run again. GadgetFS was patched here once;
# its original goes back too.
for file in drivers/usb/gadget/inode.c drivers/usb/gadget/hid.c drivers/usb/gadget/f_hid.c; do
    [ -e "$file.orig" ] || cp "$file" "$file.orig"
    cp "$file.orig" "$file"
done
patch -s -p1 < /in/wario/patches/0001-g-hid-parameters.patch

# The running kernel's config, but with the HID gadget as a module. oldconfig also drops the
# options Amazon left out of the source, like CONFIG_FB_MXC_EINK_REAGL, which no module here
# uses.
sed 's/^# CONFIG_USB_G_HID is not set/CONFIG_USB_G_HID=m/' /in/wario/config-3.0.35-lab126 > .config
yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
make -j"$JOBS" modules_prepare > /tmp/prepare.log 2>&1 || { tail -20 /tmp/prepare.log; exit 1; }
# With no vmlinux here, modpost can't check the kernel's exports: loading the module will.
make -j"$JOBS" M=drivers/usb/gadget KBUILD_MODPOST_WARN=1 modules > /tmp/modules.log 2>&1 || { tail -20 /tmp/modules.log; exit 1; }

# Ours, which isn't a change to anything.
BUFFER=/k/wario-buffer
rm -rf "$BUFFER"
mkdir "$BUFFER"
cp /in/wario/dwindle_buffer.c "$BUFFER"
echo 'obj-m := dwindle_buffer.o' > "$BUFFER/Kbuild"
make M="$BUFFER" KBUILD_MODPOST_WARN=1 modules > /tmp/buffer.log 2>&1 || { tail -20 /tmp/buffer.log; exit 1; }

# Ours too: kexec, from source in the tree that Amazon's config doesn't build, with
# relocate_kernel.S as it is.
KEXEC=/k/wario-kexec
rm -rf "$KEXEC"
mkdir "$KEXEC"
cp /in/dwindle_kexec.c "$KEXEC/kexec.c"
cp arch/arm/kernel/relocate_kernel.S "$KEXEC/"
printf 'obj-m := dwindle_kexec.o\ndwindle_kexec-y := kexec.o relocate_kernel.o\n' > "$KEXEC/Kbuild"
make M="$KEXEC" KBUILD_MODPOST_WARN=1 modules > /tmp/kexec.log 2>&1 || { tail -30 /tmp/kexec.log; exit 1; }
grep -iE 'warning' /tmp/kexec.log || true

# The built modules, where they go on the Kindle's root.
OUT="/out/lib/modules/$RELEASE/extra"
mkdir -p "$OUT"
deliver() {
    arm-linux-gnueabi-readelf -p .modinfo "$1" | grep -q "vermagic=$VERMAGIC" || {
        echo "$1 doesn't have the running kernel's vermagic:" >&2
        arm-linux-gnueabi-readelf -p .modinfo "$1" >&2
        exit 1
    }
    arm-linux-gnueabi-strip --strip-debug -o "$OUT/$2" "$1"
    echo "built lib/modules/$RELEASE/extra/$2: vermagic $VERMAGIC"
}
deliver drivers/usb/gadget/g_hid.ko g_hid.ko
deliver "$BUFFER/dwindle_buffer.ko" dwindle_buffer.ko
deliver "$KEXEC/dwindle_kexec.ko" dwindle_kexec.ko

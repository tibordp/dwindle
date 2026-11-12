# The inside of modules/build.sh: the modules of ours that Amazon's own kernel loads.
set -e
RELEASE=3.0.35-lab126
VERMAGIC="$RELEASE preempt mod_unload ARMv7 p2v8"
JOBS=$(nproc)

if [ ! -d /k/linux ]; then
    echo "unpacking..."
    mkdir /k/linux
    tar xzOf /archive.tar.gz gplrelease/linux-3.0.35.tar.gz | tar xz -C /k/linux
fi
cd /k/linux

# From the original each time, so that this can run again.
INODE=drivers/usb/gadget/inode.c
[ -e "$INODE.orig" ] || cp "$INODE" "$INODE.orig"
cp "$INODE.orig" "$INODE"
patch -s -p1 < /in/patches/0001-gadgetfs-replies.patch

# The running kernel's config, but with gadgetfs as a module. oldconfig also drops the options
# Amazon left out of the source, like CONFIG_FB_MXC_EINK_REAGL, which no module here uses.
sed 's/^# CONFIG_USB_GADGETFS is not set/CONFIG_USB_GADGETFS=m/' /in/config-3.0.35-lab126 > .config
yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
make -j"$JOBS" modules_prepare > /tmp/prepare.log 2>&1 || { tail -20 /tmp/prepare.log; exit 1; }
# With no vmlinux here, modpost can't check the kernel's exports: loading the module will.
make -j"$JOBS" M=drivers/usb/gadget KBUILD_MODPOST_WARN=1 modules > /tmp/modules.log 2>&1 || { tail -20 /tmp/modules.log; exit 1; }

# Ours, which isn't a change to anything.
BUFFER=/k/dwindle_buffer
rm -rf "$BUFFER"
mkdir "$BUFFER"
cp /in/dwindle_buffer.c "$BUFFER"
echo 'obj-m := dwindle_buffer.o' > "$BUFFER/Kbuild"
make M="$BUFFER" KBUILD_MODPOST_WARN=1 modules > /tmp/buffer.log 2>&1 || { tail -20 /tmp/buffer.log; exit 1; }

# Ours too: kexec, from source in the tree that Amazon's config doesn't build, with
# relocate_kernel.S as it is.
KEXEC=/k/dwindle_kexec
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
    echo "built kernel/out/lib/modules/$RELEASE/extra/$2: vermagic $VERMAGIC"
}
deliver drivers/usb/gadget/gadgetfs.ko gadgetfs-replies.ko
deliver "$BUFFER/dwindle_buffer.ko" dwindle_buffer.ko
deliver "$KEXEC/dwindle_kexec.ko" dwindle_kexec.ko

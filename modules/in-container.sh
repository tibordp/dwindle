# The inside of modules/build.sh.
set -e
VERMAGIC="3.0.35-lab126 preempt mod_unload ARMv7 p2v8"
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
patch -s -p1 < /in/gadgetfs-replies.patch

# The running kernel's config, but for what's wanted here. oldconfig also drops what
# Amazon left out of the source, like CONFIG_FB_MXC_EINK_REAGL, which no module here uses.
sed 's/^# CONFIG_USB_GADGETFS is not set/CONFIG_USB_GADGETFS=m/' /in/config-3.0.35-lab126 > .config
yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
make -j"$JOBS" modules_prepare > /tmp/prepare.log 2>&1 || { tail -20 /tmp/prepare.log; exit 1; }
# With no vmlinux here, modpost can't tell what the kernel exports: loading it will.
make -j"$JOBS" M=drivers/usb/gadget KBUILD_MODPOST_WARN=1 modules > /tmp/modules.log 2>&1 || { tail -20 /tmp/modules.log; exit 1; }

BUILT=drivers/usb/gadget/gadgetfs.ko
arm-linux-gnueabi-readelf -p .modinfo "$BUILT" | grep -q "vermagic=$VERMAGIC" || {
    echo "$BUILT doesn't have the running kernel's vermagic:" >&2
    arm-linux-gnueabi-readelf -p .modinfo "$BUILT" >&2
    exit 1
}
cp "$BUILT" /out/gadgetfs-replies.ko
echo "built kernel/out/gadgetfs-replies.ko: vermagic $VERMAGIC"

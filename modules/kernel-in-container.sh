# The inside of modules/build-kernel.sh: dwindle's kernel and every module for it. A tree of
# its own, so that the one modules for Amazon's kernel are built in isn't touched.
set -e
# Unexported: Vivante's GPU driver has a make variable of the same name.
platform=${PLATFORM:-wario}
unset PLATFORM
case "$platform" in
    wario)
        LINUX=linux-3.0.35 RELEASE=3.0.35-dwindle TREE=/k/wario-dwindle
        VERMAGIC="$RELEASE preempt mod_unload ARMv7 p2v8"
        AMAZONS=/in/wario/config-3.0.35-lab126 FRAGMENT=/in/wario/kernel.config PATCHES=/in/wario/patches
        ;;
    rex)
        LINUX=linux-4.1.15 RELEASE=4.1.15-dwindle TREE=/k/rex-dwindle
        VERMAGIC="$RELEASE SMP preempt mod_unload modversions ARMv7 p2v8"
        AMAZONS=/in/rex/config-4.1.15-lab126 FRAGMENT=/in/rex/kernel.config PATCHES=/in/rex/patches
        ;;
    yoshi)
        LINUX=linux-2.6.31 RELEASE=2.6.31-rt11-dwindle TREE=/k/yoshi-dwindle
        VERMAGIC="$RELEASE mod_unload ARMv7 "
        AMAZONS=/in/yoshi/config-2.6.31-rt11-lab126 FRAGMENT=/in/yoshi/kernel.config PATCHES=/in/yoshi/patches
        ;;
    *) echo "no platform $platform" >&2; exit 2 ;;
esac
JOBS=$(nproc)

if [ ! -d "$TREE" ]; then
    echo "unpacking..."
    mkdir "$TREE.new"
    # The Kindle 4's source has its kernel as a .tar.bz2, in a directory of its own, the
    # others' as a .tar.gz with none.
    if tar tzf /archive.tar.gz "gplrelease/$LINUX.tar.bz2" > /dev/null 2>&1; then
        tar xzOf /archive.tar.gz "gplrelease/$LINUX.tar.bz2" | tar xj --strip-components=1 -C "$TREE.new"
    else
        tar xzOf /archive.tar.gz "gplrelease/$LINUX.tar.gz" | tar xz -C "$TREE.new"
    fi
    mv "$TREE.new" "$TREE"
fi
cd "$TREE"

# Exactly the patches of the series, in its order. The tree stays between builds, with a copy
# of the patches applied to it, so a series that's changed is taken off again first, and only
# the files the patches touch are built again. The copy changes with each patch put on or taken
# off, so that a patch that doesn't fit leaves it saying what the tree has; each is tried first,
# so that one that doesn't fit leaves none of its hunks behind.
APPLIED="$TREE/.dwindle-patches"
WANTED=/tmp/wanted
rm -rf "$WANTED"
mkdir "$WANTED"
grep -v '^#' "$PATCHES/series" | grep . > "$WANTED/series" || true
while read -r patch; do cp "$PATCHES/$patch" "$WANTED/"; done < "$WANTED/series"
if ! diff -r -q "$WANTED" "$APPLIED" > /dev/null 2>&1; then
    if [ -d "$APPLIED" ]; then
        tac "$APPLIED/series" > /tmp/applied-last-first
        while read -r patch; do
            patch -R -s -p1 --dry-run < "$APPLIED/$patch" > /dev/null \
                || { echo "$patch won't come off: remove $TREE from the dwindle-kernel volume" >&2; exit 1; }
            patch -R -s -p1 < "$APPLIED/$patch"
            sed -i '$d' "$APPLIED/series"
            rm "$APPLIED/$patch"
        done < /tmp/applied-last-first
        rm -rf "$APPLIED"
    fi
    mkdir "$APPLIED"
    : > "$APPLIED/series"
    while read -r patch; do
        patch -s -p1 --dry-run < "$WANTED/$patch" > /dev/null || { echo "$patch doesn't apply" >&2; exit 1; }
        patch -s -p1 < "$WANTED/$patch"
        cp "$WANTED/$patch" "$APPLIED/"
        echo "$patch" >> "$APPLIED/series"
        echo "applied $patch"
    done < "$WANTED/series"
fi

# Amazon's config, with ours over it: an option set in both is ours. A comment that starts with an
# option's name doesn't count, only a line setting it or saying it's not set.
OURS=$(grep -o -E '^(CONFIG_[A-Za-z0-9_]+=|# CONFIG_[A-Za-z0-9_]+ is not set)' "$FRAGMENT" | grep -o -E 'CONFIG_[A-Za-z0-9_]+' | sort -u)
grep -v -E "^(# )?($(echo "$OURS" | paste -sd '|'))[ =]" "$AMAZONS" > .config.new
cat "$FRAGMENT" >> .config.new
cmp -s .config.new .config.asked || { cp .config.new .config; cp .config.new .config.asked; }
yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
for option in $(grep -o -E '^CONFIG_[A-Za-z0-9_]+=.*' "$FRAGMENT" | tr ' ' '?'); do
    grep -q -x "$(echo "$option" | tr '?' ' ')" .config || { echo "$option didn't stay set" >&2; exit 1; }
done
for option in $(grep -o -E '^# CONFIG_[A-Za-z0-9_]+ is not set' "$FRAGMENT" | cut -d' ' -f2); do
    ! grep -q "^$option=" .config || { echo "$option is set, and shouldn't be" >&2; exit 1; }
done

# Every option that isn't as Amazon has it, to read beside the build: the value
# the board's fragment asked for, and the value oldconfig gave it.
{
    echo "# Every option of this kernel that isn't as in Amazon's config, as"
    echo "# \"option: Amazon's -> ours\", with n for an option not set or not there."
    awk '
        FNR == 1 { file++ }
        /^CONFIG_[A-Za-z0-9_]+=/ {
            name = $0; sub(/=.*/, "", name)
            value[file, name] = substr($0, length(name) + 2); names[name] = 1
        }
        END {
            for (name in names) {
                theirs = ((1, name) in value) ? value[1, name] : "n"
                ours = ((2, name) in value) ? value[2, name] : "n"
                if (theirs != ours) print name ": " theirs " -> " ours
            }
        }' "$AMAZONS" .config | sort
} > /out/kernel.config.diff

# How uname -v tells it's ours, and which build: "#1 PREEMPT dwindle <commit> <id>". The ID is
# new each build, as two builds of a tree with changes have the same commit: dwindle's build
# carries the ID of the kernel it was built with, and loads its modules into that one only.
ID=$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')
export KBUILD_BUILD_USER=dwindle KBUILD_BUILD_HOST=kindle KBUILD_BUILD_VERSION=1 KBUILD_BUILD_TIMESTAMP="dwindle $BUILD $ID"
# mkcompile_h keeps compile.h when only the version line differs, which would keep the first
# build's commit there. 2.6.31 keeps it in include/linux.
rm -f include/generated/compile.h include/linux/compile.h
# Emulated make now and then loses track of a child; it carries on from where it was.
for try in 1 2 3; do make -j"$JOBS" zImage modules > /tmp/kernel.log 2>&1 && break; done || { grep -B2 -A12 -E 'error|Error' /tmp/kernel.log | tail -60; exit 1; }
[ "$(cat include/config/kernel.release)" = "$RELEASE" ] || { echo "the release is $(cat include/config/kernel.release), not $RELEASE" >&2; exit 1; }

# The Kindle basic 10th generation's panel driver is Amazon's module, loaded with its version
# checks waived: the types it sees have to be the same here, or it'd get them wrong.
[ "$platform" != rex ] || bash /in/check-panel-imports.sh

# Ours that aren't a change to anything, built for this kernel too.
extra() {
    dir="/k/extra-$RELEASE/$1"
    rm -rf "$dir"
    mkdir -p "$dir"
    shift
    "$@"
    make M="$dir" modules > "/tmp/$(basename "$dir").log" 2>&1 || { tail -30 "/tmp/$(basename "$dir").log"; exit 1; }
}
buffer() { cp /in/wario/dwindle_buffer.c "$dir/"; echo 'obj-m := dwindle_buffer.o' > "$dir/Kbuild"; }
# The Paperwhite 3's: the Kindle basic 10th generation's kernel has memfd, so no buffer module,
# and its kexec is still to come.
kexec() {
    cp /in/dwindle_kexec.c "$dir/kexec.c"
    cp arch/arm/kernel/relocate_kernel.S "$dir/"
    printf 'obj-m := dwindle_kexec.o\ndwindle_kexec-y := kexec.o relocate_kernel.o\n' > "$dir/Kbuild"
}
if [ "$platform" = wario ]; then
    extra dwindle_buffer buffer
    extra dwindle_kexec kexec
fi
# Yoshi's: 2.6.31 has no memfd, so the buffer module, for our kernel. Amazon's was built with
# kexec, and dwindle runs no apps on it, so it needs no module of ours: an empty directory for
# it, where dwindle's build looks.
if [ "$platform" = yoshi ]; then
    extra dwindle_buffer buffer
    rm -rf "/out/lib/modules/2.6.31-rt11-lab126"
    mkdir -p "/out/lib/modules/2.6.31-rt11-lab126"
fi

# All of it laid out as on the Kindle's root, each module checked to be this kernel's.
STAGE=/tmp/stage
MODULES="$STAGE/lib/modules/$RELEASE"
rm -rf "$STAGE"
make modules_install INSTALL_MOD_PATH="$STAGE" INSTALL_MOD_STRIP=1 DEPMOD=true > /tmp/install.log 2>&1 || { tail -20 /tmp/install.log; exit 1; }
find "$MODULES" -maxdepth 1 ! -type d -delete
mkdir -p "$MODULES/extra" "$STAGE/boot"
if [ "$platform" = wario ]; then
    # The trackpad's, where it is for Amazon's kernel: here it's the tree's own.
    mv "$MODULES/kernel/drivers/usb/gadget/g_hid.ko" "$MODULES/extra/g_hid.ko"
    for module in "/k/extra-$RELEASE/dwindle_buffer/dwindle_buffer.ko" "/k/extra-$RELEASE/dwindle_kexec/dwindle_kexec.ko"; do
        arm-linux-gnueabi-strip --strip-debug -o "$MODULES/extra/$(basename "$module")" "$module"
    done
fi
if [ "$platform" = yoshi ]; then
    arm-linux-gnueabi-strip --strip-debug -o "$MODULES/extra/dwindle_buffer.ko" "/k/extra-$RELEASE/dwindle_buffer/dwindle_buffer.ko"
fi
find "$MODULES" -name '*.ko' | while read -r module; do
    arm-linux-gnueabi-readelf -p .modinfo "$module" | grep -q "vermagic=$VERMAGIC" || { echo "$module doesn't have this kernel's vermagic" >&2; exit 1; }
done
cp arch/arm/boot/zImage "$STAGE/boot/zImage"
rm -rf "/out/lib/modules/$RELEASE"
mkdir -p /out/lib/modules /out/boot
cp -r "$MODULES" /out/lib/modules/
cp "$STAGE/boot/zImage" /out/boot/zImage
# Written last, so that the rest of kernel/out/<platform> is complete by the time dwindle's build sees
# build-id change.
echo "$ID" > /out/build-id
strings vmlinux | grep -m1 'Linux version'
echo "$(find "$MODULES" -name '*.ko' | wc -l) modules, vermagic $VERMAGIC"

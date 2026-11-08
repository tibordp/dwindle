# The inside of modules/build-kernel.sh. A tree of its own, so that the modules' isn't touched.
set -e
if [ ! -d /k/full ]; then
    echo "unpacking..."
    mkdir /k/full
    tar xzOf /archive.tar.gz gplrelease/linux-3.0.35.tar.gz | tar xz -C /k/full
fi
cd /k/full
# Perl since 5.22 refuses defined(@array); this changes nothing in what's built.
sed -i 's/defined(@\(val\))/@\1/' kernel/timeconst.pl
# setns() for the mount namespace, once: the tree stays between builds.
grep -q mntns_operations fs/proc/namespaces.c || patch -p1 < /in/mntns-setns.patch
# A UTS namespace's own kernel release, once.
grep -q 'dwindle:' kernel/utsname_sysctl.c || patch -p1 < /in/uts-release.patch
# /proc/meminfo as other kernels have it, with MemAvailable; getrandom(); and an entropy
# estimate that reads don't spend. In this order, each once.
grep -q 'dwindle: MemAvailable' fs/proc/meminfo.c || patch -p1 < /in/meminfo.patch
grep -q 'SYSCALL_DEFINE3(getrandom' drivers/char/random.c || patch -p1 < /in/getrandom.patch
grep -q "doesn't spend its estimate" drivers/char/random.c || patch -p1 < /in/entropy-no-debit.patch
# Amazon's config, with ours over it: what's set in both is ours.
grep -v -E "^(# )?($(grep -o -E 'CONFIG_[A-Z0-9_]+' /in/kernel.config | paste -sd '|'))[ =]" /in/config-3.0.35-lab126 > .config
cat /in/kernel.config >> .config
yes "" | make oldconfig > /tmp/oldconfig.log 2>&1 || { tail -20 /tmp/oldconfig.log; exit 1; }
for option in $(grep -o -E '^CONFIG_[A-Z0-9_]+=[^ ]*' /in/kernel.config); do
    grep -q -x "$option" .config || { echo "$option didn't stay set" >&2; exit 1; }
done
# How uname -v tells it's ours: "#1 PREEMPT dwindle <commit>".
export KBUILD_BUILD_USER=dwindle KBUILD_BUILD_HOST=kindle KBUILD_BUILD_VERSION=1 KBUILD_BUILD_TIMESTAMP="dwindle $BUILD"
# mkcompile_h keeps compile.h when only the version line differs, which would keep the first
# build's commit there.
rm -f include/generated/compile.h
# Emulated make now and then loses track of a child; it carries on from where it was.
for try in 1 2 3; do make -j"$(nproc)" zImage > /tmp/kernel.log 2>&1 && break; done || { tail -30 /tmp/kernel.log; exit 1; }
cp arch/arm/boot/zImage /out/zImage
strings vmlinux | grep -m1 'Linux version'

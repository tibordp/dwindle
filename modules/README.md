# The kernel, and modules

dwindle runs on a kernel of its own: Amazon's source for this Kindle, which they publish,
with a short series of patches and a few changes to their config, booted from theirs by kexec.
Everything it loads is built with it, from the same tree. Amazon's own kernel stays where it
is, and is the kernel recovery runs on, so three modules of ours are built for it as well.

Amazon builds one kernel for each of Lab126's platforms, a SoC and the Kindles on it, so ours is
built for a platform too, in a directory of its own: `wario/`, the Paperwhite 3's, `rex/`,
the Kindle basic 10th generation's and the Paperwhite 4's, and `yoshi/`, the Kindle 4's. The build scripts take the
platform as `PLATFORM`, `wario` if it's not given. Every difference from stock is in this
directory, and nowhere else:

| File | |
|---|---|
| `wario/config-3.0.35-lab126` | Amazon's config, from `/proc/config.gz` on their kernel |
| `wario/kernel.config` | our changes to it, with the reasons |
| `wario/patches/series` | the patches to Amazon's source, in order; each says what, why and from where |
| `wario/dwindle_buffer.c` | a module of ours: memory for an app and PID 1 to share, which 3.0 and the Kindle 4's 2.6.31 have no memfd for |
| `wario/firmware/` | the only firmware built into our kernel, with where it's from and its licence in `firmware/WHENCE` |
| `rex/config-4.1.15-lab126`, `rex/kernel.config`, `rex/patches/` | the same three for rex |
| `rex/mxc_epdc_v2_fb.*.imports`, `rex/mxc_epdc_v2_fb.networking`, `rex/amazons-symtypes/`, `check-panel-imports.sh` | how rex's build checks Amazon's panel module would see the same kernel it was built for |
| `yoshi/config-2.6.31-rt11-lab126`, `yoshi/kernel.config`, `yoshi/patches/` | the same three for yoshi |
| `dwindle_kexec.c` | a module of ours: kexec, which Amazon's kernels were built without, but for the Kindle 4's |
| `build-kernel.sh` | builds our kernel and all its modules; `kernel-in-container.sh` is its inside |
| `build.sh` | builds our modules for Amazon's kernel; `in-container.sh` is its inside |
| `Dockerfile` | the toolchain: Ubuntu 16.04's GCC 4.9, as stock used 4.9.1 |
| `Dockerfile.yoshi` | yoshi's toolchain: Ubuntu 12.04's Linaro GCC 4.5.3, as stock used Linaro's 4.5-2011.04 |

Amazon's source isn't in this repository: it's 331 MB. `kernel/` is ignored by git, and
holds it and the build output.

## Building

Get the source for the firmware on this Kindle (a Paperwhite 3 on 5.16.2.1.1) from
[Amazon's list](https://www.amazon.com/gp/help/customer/display.html?nodeId=200203720),
under Kindle Paperwhite (7th Generation):

```sh
mkdir -p kernel
curl -o kernel/Kindle_src_5.16.2.1.1_4097470002.tar.gz https://s3.amazonaws.com/kindledownloads/Kindle_src_5.16.2.1.1_4097470002.tar.gz
```

Its SHA-256 is `af3355ecc855d4c91ab86b3442ec05209b3748e3bf594277cba3261f2e6bafa5`.
Inside it, `gplrelease/linux-3.0.35.tar.gz` is the kernel. Not every archive on that list
is for this one: `Kindle_src_5.10.1.1_3358210034.tar.gz` has a 4.1.15 kernel.

Then, with Docker running:

```sh
modules/build-kernel.sh
modules/build.sh
```

Both unpack the kernel into the Docker volume `dwindle-kernel`, each into a tree of its own,
as a Mac's filesystem can't hold it. The build output is in `kernel/out/<platform>`, laid out as
it goes on the Kindle's root; wario's:

| In `kernel/out/wario` | From | |
|---|---|---|
| `boot/zImage` | `build-kernel.sh` | our kernel |
| `kernel.config.diff` | `build-kernel.sh` | every option of it that isn't as Amazon's |
| `lib/modules/3.0.35-dwindle/` | `build-kernel.sh` | every module for it |
| `lib/modules/3.0.35-lab126/extra/` | `build.sh` | `dwindle_kexec`, `dwindle_buffer` and `g_hid` for Amazon's |

A module only loads into the kernel it was built for. The kernel checks one thing, a
module's vermagic against its own: `3.0.35-dwindle preempt mod_unload ARMv7 p2v8` for ours,
`3.0.35-lab126 …` for Amazon's. This config has neither `MODVERSIONS` nor module signing, so
between two kernels of the same release, a module whose structures don't match would load and
misbehave. Hence a release of our own, the same config and compiler for a kernel and its
modules, and both builds checking the vermagic of all they deliver.

## Into dwindle

dwindle's main build has one platform's kernel and modules built into it, with the `kernel`
feature, which is on by default: wario's from `kernel/out/wario`, or with
`DWINDLE_PLATFORM=rex`, rex's from `kernel/out/rex`, or with `DWINDLE_PLATFORM=yoshi`, yoshi's
from `kernel/out/yoshi`.
`build.rs` makes a constant of the kernel and a list of the modules by their path, which the
code looks the modules it loads up in. A missing kernel or a module built for the wrong kernel
fails dwindle's build, and a test (`sys::modules`) fails if a module a board on the platform loads isn't
there, rather than a boot without it. A new kernel is a new build of dwindle:

```sh
modules/build-kernel.sh
modules/build.sh
scripts/kindle.sh update
```

Nothing from the kernel's directory goes on the root, and `clean` removes the files earlier
builds put there: on the Paperwhite 3, `/boot/zImage` and `/boot/zImage.prev`,
`/lib/modules/3.0.35-dwindle`, and ours in `/lib/modules/3.0.35-lab126/extra`; on the Kindle
basic 10th generation, `/lib/modules/4.1.15-dwindle` and `dwindle_kexec` in
`/lib/modules/4.1.15-lab126/extra`.
Built with `--no-default-features --features full` instead, for the tests or to try something
with no kernel built, dwindle stays on the kernel it was booted on, with modules from
`/lib/modules/<release>`, as recovery does.

**Which kernel's modules.** Each build of the kernel has an ID of its own, made up at random,
the last word of its `uname -v` and in `kernel/out/<platform>/build-id`, and dwindle has the ID of the
one it was built with. On that kernel, dwindle's modules come from the binary and nowhere
else. On Amazon's kernel, our modules built for Amazon's come from the binary, `dwindle_kexec`
among them, and the rest are stock's on the root. On any other kernel, such as a build of ours
that isn't this binary's, none of dwindle's modules load, as nothing could tell whether they'd
match, and the log says so. `insmod PATH` loads a module from a file, on any kernel.

**To try a kernel once**, build dwindle with the kernel and boot that build from a slot of its
own. Should the trial not come up, the next boot is recovery, and main, with its own kernel, is
still there to arm:

```sh
ssh root@dwindle.local install trial < target/armv7-unknown-linux-musleabihf/release/dwindle
ssh root@dwindle.local arm trial
ssh root@dwindle.local reboot
```

## `dwindle_buffer`

An app and PID 1 share a screenful of pixels. On a tmpfs file, the app needs a writable
descriptor to map it, and with that it can `ftruncate` it, or grow it until the tmpfs is full. PID 1
reading a page that's gone is a SIGBUS, and PID 1 dying reboots the device. Newer kernels have
sealed `memfd`s for this.

Here, each open of `/dev/dwindle-buffer` is a new buffer. `do_sys_ftruncate` refuses anything
that isn't a regular file, and there's no `read` or `write`. An open needs `CAP_SYS_ADMIN` as
well as the node being root's, as it holds memory. The `SET_SIZE` ioctl works once, and it's
done before an app gets the descriptor. It allocates the pages, zeroed, and `mmap` inserts them
all with `vm_insert_page`, so there's no fault handler to get wrong. `VM_DONTEXPAND` stops
`mremap` asking for more. A mapping holds the file open, so the pages stay until the last
descriptor and mapping have gone.

Only a shared mapping of the start of it works.

`app check NAME` tries all of this from an app's user. The tests in Docker can't load it, so they
use a file through `Buffer::in_file`.

## `dwindle_kexec`

The kernel has no kexec (`# CONFIG_KEXEC is not set`), but nothing kexec needs is missing from
it, so a module can do it. It's `arch/arm/kernel/machine_kexec.c` and `relocate_kernel.S` from
the same tree, the latter built as it is, with the symbols that aren't exported found through
`kallsyms_lookup_name`: `setup_mm_for_reboot`, `cpu_v7_proc_fin`, `cpu_v7_reset` and
`kernel_restart_prepare`. The CPU is single-core, so there are no others to stop.

`/dev/dwindle-kexec` is root's, and needs `CAP_SYS_BOOT` as well. `LOAD` takes a zImage, a command
line and where RAM is, and copies them into pages that aren't where they're going, with the
indirection list `relocate_kernel.S` reads. `EXEC` shuts devices down as a reboot does, flushes
and turns off the caches, L2 included, and jumps. It doesn't come back.

The ATAGs are made again in the module, as `CONFIG_ATAGS_PROC` is off and nothing kept them:
memory, the command line, and the values the bootloader gave this kernel, which Lab126 exports
(`system_serial16`, `system_rev16`, the MAC and its secret, the Bluetooth MAC, `system_bootmode`
and `system_postmode`, `system_post`, `ddr_mfgid`), along with `system_rev` and the serial.

On the way it logs where it's got to, flushing the caches each time. Lab126's kernel keeps its
log at a fixed place in RAM (`log_pos_goal=0x8fff0000`) and shows the last boot's in
`/proc/printkbuf`, so how far it got can be read after a reset. The one attempt made without
those flushes was the only one that hung, until the watchdog reset it 60 s later.

### On rex

`PLATFORM=rex modules/build.sh` builds it for Amazon's 4.1.15 with `DWINDLE_KEXEC_DT`, which
boots with a device tree instead of ATAGs. dwindle writes the tree (`src/sys/fdt.rs`) from
`/proc/device-tree`, with the command line in `/chosen/bootargs` and no initrd, and `LOAD_DT`
places it 128 MiB into RAM. The jump is 4.1's own `soft_restart`, as its `machine_kexec` has it.

Two things a kernel finds after the bootloader aren't so after another kernel, and both hang
the new one with no log, until the watchdog powers the board off and on:

- **Clocks.** Amazon's kernel gates every clock nothing uses, and Lab126's fuse driver reads
  the OCOTP before it asks for that clock, so the read never ends. The module turns every
  clock gate on (`CCM_CCGR0` to `CCGR6`) before the jump, as the bootloader leaves them.
- **Falcon.** Amazon's kernel has no driver of its own for the eMMC: `mmcblk1` is Lab126's
  Falcon block driver, which calls into code the bootloader leaves in RAM, and that code never
  returns when a kernel started by kexec calls it. The kernel also calls it to save its log
  before every reset. Our kernel is booted with `nofalcon`, and the tree dwindle writes gives
  the eMMC's controller, which Amazon's tree marks `falcon_blk`, the `compatible` of the other
  SD/MMC controllers, so the kernel's own driver takes it. The `mmc1` alias keeps it
  `mmcblk1`.

The shell's `kexec PATH [CMDLINE]` loads it and goes down as for a reboot, ending in the jump,
with all of USB unloaded first, cable detection included, as before a sleep, so that the new
kernel's drivers start the controller from nothing.
Unless given a command line, it passes on this kernel's with the board's options for our
kernel (`nofalcon` on rex) and `panic=10 init=/sbin/dwindle.main`,
so the new kernel runs main itself as PID 1, with no shim and nothing armed, and with its panic
timeout set from the start. Should main die there, the reboot goes through U-Boot and the shim
into recovery, as from any slot, and should the kernel not be able to run it, it runs
`/sbin/init`, which is the shim. Recovery doesn't have it.

## Wario's kernel

`modules/build-kernel.sh` builds it and every module for it, in a tree of its own in the
Docker volume: Amazon's tarball, the patches of `wario/patches/series`, and Amazon's config with
`wario/kernel.config` over it. Its release is `3.0.35-dwindle`, `uname -v` is `#1 PREEMPT dwindle
<commit> <ID>`, the commit being dwindle's, `-dirty` if the tree had changes, and the ID made
up for each build, which `kernel/out/wario/build-id` has too. `/proc/version` says `dwindle@kindle`.

### Changes to the config

`wario/kernel.config` has the changes and their reasons, in these groups:

| | |
|---|---|
| Whose kernel it is | the release; no initramfs |
| IPv6 | on, with none of its tunnels, policy routing or IPsec modes |
| Chroots | cgroups v1 with only the freezer and CPU accounting; UTS namespaces and no others; `security.*` extended attributes on ext3, for file capabilities |
| Safer defaults | ext3 mounts `data=ordered` unless told otherwise |
| Finding out what went wrong | `user_debug=`; a `power/async` file per device |
| Modules stock doesn't have | the HID gadget |
| Only the drivers in use | modules for the drivers dwindle loads and unloads itself; TUN and FUSE built in; none of the drivers for other Kindles on the board, the 3G modem, or looking into hardware |
| Firmware in the kernel | only `wario/firmware/`: NXP's SDMA firmware 3.6 from linux-firmware, in place of Amazon's two blobs |

A chroot isn't a container, so there's nothing that limits or isolates: no PID, user, IPC or
network namespaces, and no controllers for memory, the scheduler or devices.

Each build leaves `kernel/out/<platform>/kernel.config.diff`: every option that came out different from
Amazon's, 37 of them, as `option: Amazon's -> ours`, so that `oldconfig`'s handling of
`kernel.config` can be seen. Five lines there aren't from `kernel.config`. Four went with the
options they belong to: `PPP_ASYNC` and `SLHC` with PPP, `USB_SERIAL_OPTION` and
`USB_SERIAL_WWAN` with USB serial. The fifth is `CONFIG_FB_MXC_EINK_REAGL: m -> n`, as Amazon left that code out of
the source they publish, and its option with it.

### Firmware in the kernel

Amazon's config builds two blobs from the tree's `firmware/` into the kernel, and nothing in
the tree says whose they are or whether they may be passed on: `imx/default.fw.gz`, a default
waveform the panel's driver falls back on when the panel's own doesn't come, and
`imx/sdma/sdma-imx6q-to1.bin`, firmware 1.1 for the SoC's SDMA controller, which the kernel
loads before anything else could answer for it. Ours builds in neither. The panel's own
waveform always comes, as dwindle reads it from before p1, and should that fail a second
request gets the same answer. The SDMA controller gets NXP's 3.6 from linux-firmware, which
may be passed on unmodified: it keeps the layout of the script table Amazon's driver reads,
and adds to its end. Nothing here uses an SDMA channel while running; the only driver that
could ask for one is the serial port's.

### Changes to the source

`wario/patches/series` lists the patches in the order they're applied, and each says at its top
what it does, why, and where it's from. The tree stays between builds with a copy of the patches
applied to it, so a series that's changed is taken off again first.

| Patch | |
|---|---|
| `0000-timeconst-perl` | builds with a Perl newer than 5.22 |
| `0001-g-hid-parameters` | the HID gadget takes its descriptor as parameters; see [below](#the-trackpads-gadget) |
| `0002-mntns-setns` | `setns()` for the mount namespace, from 3.8 |
| `0003-uts-release` | a UTS namespace's own kernel release |
| `0010-fat-fallocate-no-hide-stale` | `fallocate()` on FAT that gives an empty file its clusters without zeroing them |
| `0004-meminfo` | `/proc/meminfo` without Amazon's additions, and with `MemAvailable`, from 3.14 |
| `0005-getrandom` | the `getrandom()` syscall, from 3.17 |
| `0006-entropy-no-debit` | an entropy estimate that reading doesn't spend, as from 5.18 |
| `0007-no-tcpreset` | no `/proc/tcpreset` |
| `0008-uart-rts-interrupt` | the serial console's RTS interrupt off |
| `0009-pmic-wake-outside-spinlock` | the PMIC's interrupts can be set to wake without sleeping under a spinlock |

**Features stock doesn't have.** `0002` gives `setns()` the mount namespace: 3.0 has the syscall
and `/proc/PID/ns`, but only for the net, UTS and IPC namespaces, of which the config has only
UTS. With it, a process can be started in another's mount namespace, through
`/proc/PID/ns/mnt`, rather than forked from one already there. On dwindle-black, a namespace
whose root was a loop-mounted ext3 image `pivot_root`ed into was joined from outside, stayed
up while any process was in it, and went with the last one, the loop device letting go of the
image by itself and leaving it clean; the frozen state of a cgroup held across a suspend.
`0003` makes `/proc/sys/kernel/osrelease` writable in any UTS namespace but the kernel's own,
where writing it is refused, so that a chroot can report another release to software that
checks it: Debian's `libc6` package refuses to install on anything before 3.2, though its
glibc runs on 3.0. Nothing upstream has this.

`0010` lets a chroot's image on the store be made in a second rather than minutes. FAT has no
holes in files, so making one big writes every byte of it, which wears the eMMC for zeros
ext3 never reads. With the patch, `fallocate(fd, FALLOC_FL_NO_HIDE_STALE, 0, len)` on an empty
file on FAT gives the file its clusters and its size, and the file reads as the clusters'
last contents. `FALLOC_FL_NO_HIDE_STALE` is mainline's reserved value 0x04, kept for
out-of-tree patches that do this on other filesystems; it never went upstream, as anyone could
read deleted files with it. Here the flag takes `CAP_SYS_ADMIN`, works only on an empty file, and
only alone. Amazon's kernel says `EOPNOTSUPP`, and dwindle then writes every block.

**To look like the kernels software expects.**

- `0004` takes out Amazon's additions to `/proc/meminfo`: lines that aren't `Key: number`,
  which break parsers of it (rustup's, psutil's), after a walk over every page of memory on
  each read. In their place is `MemAvailable`: free memory, and the part of the page cache
  and reclaimable slab that can be had back, short of the low watermarks.
- `0005` adds `getrandom()` as syscall 384, with 5.6's `GRND_INSECURE`. It waits only until
  the input pool has first been credited 128 bits, which dwindle's seed sees to early in a
  boot. 376 to 383, the syscalls in between, say `ENOSYS`. Without it, crypto libraries fall
  back to `/dev/urandom`, and some (AWS-LC, in rustup) check the entropy estimate first and
  wait while it's low.
- `0006` stops extraction from the input pool from spending its entropy estimate. On 3.0,
  which mixes in few interrupts, every read of `/dev/urandom` lowered it, so `/dev/random`
  blocked and the estimate looked low to anything that asked (`RNDGETENTCNT`). The output
  pools still run down, so they go on reseeding from the input pool.

**Fixes to Amazon's code.**

- `0007`: Lab126 made `/proc/tcpreset` once per address family, so with IPv6 it was
  registered twice, with a warning and a backtrace at every boot. Writing to it resets every
  TCP connection, and any user could. It isn't made at all now.
- `0008`: the serial driver enabled the RTS line's interrupt for every port. The console's has
  no such line in its platform data, and with nothing soldered on its pin floats: IRQ 58 fired
  about 60 times a second with the Kindle idle, three times the timer's 21, with no byte
  received. With the patch it fires only for writes to the console.
- `0009`: asking the PMIC's critical-battery interrupt to wake the system made Amazon's
  driver take a mutex and write over I2C with a spinlock held (`BUG: scheduling while
  atomic`), which stock never met, as Wario's board leaves the charger's wakeup off. Both of
  the PMIC's interrupt chips now pass a wakeup on after the spinlock's let go. With
  `/sys/bus/platform/devices/max77696-charger.0/power/wakeup` set to `enabled`, a sleep and a
  wake by the alarm went through with no complaint. Nothing turns it on yet, and a wake by a
  battery that's really low hasn't been seen.

### Its modules

There are 16, all built with it, and all but `ath` are there because dwindle loads them, and
unloads some, itself:

| | |
|---|---|
| USB | `fsl_otg_arc`, `ehci-hcd`, `arcotg_udc`, and one gadget at a time: `g_ether`, `g_serial`, `g_file_storage` or `g_hid`. Changing the port's mode means unloading one gadget and loading another, which 3.0 can only do with modules, and the stack is unloaded for a sleep with USB power and before a kexec |
| Wi-Fi | `cfg80211`, `ath6kl_sdio`, and `ath`, which nothing loads: the build only goes into `ath/` through it. dwindle hands the driver its firmware from `/opt/ar6k`, and a driver built into the kernel would ask for firmware before dwindle is there to answer |
| The panel | `mxc_epdc_fb`, likewise, for its waveform |
| Touch | `cyttsp4_i2c`, `cyttsp4_core`, `cyttsp4_mt_b`: touch takes the better part of a second to start, and as modules, that happens once USB, the way back in, is up |
| Ours | `dwindle_buffer` and `dwindle_kexec` |

Drivers that are always there and cost nothing are built in instead: TUN and FUSE. The other
modules Amazon's config builds are for other Kindles on the same board, Wario (the Voyage's
light and proximity sensors, pressure buttons and haptics, another touchscreen), for the 3G
models' modem (`mwan`, USB serial, PPP), or for looking into hardware (Cypress's touch tools,
i.MX28's performance monitor, crypto's self-tests), and aren't built. Built from the same
tree, the modules stock has too come out with the same imported and exported symbols as
stock's, but for the panel's driver.

A Kindle that had an earlier build keeps its modules in `/lib/modules/3.0.35-dwindle` until
`clean` removes them: nothing reads them.

- **Wi-Fi** is `cfg80211`, `ath` and `ath6kl_sdio`, version 3.4.0.158 as on stock. Their
  source is in the kernel tree itself, in `compat-wireless/`, which the top `Makefile` builds
  along with the rest.
- **The panel's driver**, `mxc_epdc_fb`, is built without `CONFIG_FB_MXC_EINK_REAGL`, so it
  doesn't need `mxc_epdc_eink.ko`, Amazon's one proprietary module, which has the REAGL
  waveforms' processing and can't load into this kernel anyway. dwindle doesn't use those
  waveforms. So nothing loaded is built by anyone else, and the kernel isn't tainted.
- **`extra/g_hid.ko`** is the tree's own `g_hid.ko`, where it is for Amazon's kernel.

### Booting it, and its command line

Main kexecs into the kernel built into it as the first thing it does at boot: from a cold
boot, our kernel was up over SSH 20 to 22 s after `reboot`, against 17 to 21 for Amazon's. It
passes on Amazon's kernel's command line, with `panic=10` and `init=` the slot. Should main
not get there, main carries on on Amazon's kernel, and `status` and the status page say so,
and why.
For a boot with more on it, the shell's `kexec built-in` takes a whole command line:

- `user_debug=28` has the kernel log the address, the PC and the registers when a fault
  kills a process (`CONFIG_DEBUG_USER`). A runtime that takes faults on purpose, as a JVM
  does, fills the log with them, so it's for a boot spent looking for something.
- `initcall_debug` logs how long each device takes to suspend and resume. Without it,
  `write /sys/power/device_suspend_time_threshold 20000` logs those that take over 20 ms.

**A kernel panic's text is kept**, by Lab126's own log buffer: the log is at a fixed place
in memory (`log_pos_goal=0x8fff0000`), and each kernel that boots copies the log it finds there
to `/proc/printkbuf` first. A panic reboots after 10 s, and the boot that follows is Amazon's
kernel into recovery, where `cat /proc/printkbuf` has the panic and its backtrace until the
next reboot. On our kernel that file has Amazon's kernel's few seconds before the kexec. The
buffer is 32 KB, which both kernels have to agree on, so `CONFIG_LOG_BUF_SHIFT` stays as it is.

Any kernel can be booted by hand with the shell's `kexec`, Amazon's own included, from the
eMMC before p1, or one built from the same tarball: Amazon's config with only
`0000-timeconst-perl` builds a kernel whose symbols are Amazon's but for the compiler's names
for inlined copies, and whose addresses differ by Amazon's initramfs
(`CONFIG_INITRAMFS_SOURCE` is empty in their config; theirs is linked in by hand). It isn't the
same to the bit, as theirs was built with GCC 4.9.1 and this with Ubuntu's 4.9.3.

One built with no initramfs at all skips Amazon's `recovery-util` too: the kernel mounts p1
itself and runs the program `init=` names. dwindle needs nothing from it, as it loads the panel's
modules and serves the panel's waveform itself, read from where the initramfs reads it, the
FAT filesystem before p1. From `kexec` to
dwindle answering over SSH took 7 to 9 s like that, with Wi-Fi up 5 s into the new kernel,
where a reboot through U-Boot took 21 s, with Wi-Fi up at 11 s.

### Measurements, 2026-11-10

On dwindle.local, with all of the above: Wi-Fi joined and up 7 s into the kernel, USB
networking, a chroot started and joined, a full refresh of the panel in 668 ms as before, and
two sleeps of 15 s woken by the alarm. Waking takes 0.92 to 0.95 s in the kernel's device
resume, as on stock: 322 ms of it is the eMMC, 85 ms the Wi-Fi card, and most of the rest
comes after those with no one device over 20 ms to its name.

## Rex's kernel

`PLATFORM=rex modules/build-kernel.sh` builds it, into `kernel/out/rex`, from
`Kindle_src_5.18.1.1.1_4769670023.tar.gz` in `kernel/`, the Kindle basic 10th generation's,
which serves the Paperwhite 4 too:
Amazon's 4.1.15 with `rex/kernel.config` over their config, released as `4.1.15-dwindle`. It
adds IPv6, TUN and USB gadgets made through configfs (ECM, ACM, mass storage and HID, built in),
and `rex/patches/0002-fat-fallocate-no-hide-stale.patch`, wario's FAT `fallocate` for 4.1.
`PLATFORM=rex modules/build.sh` builds `dwindle_kexec` for Amazon's kernel, and dwindle built
with `DWINDLE_PLATFORM=rex` has both in it, and kexecs into ours at boot, as on wario.

Amazon's source leaves out `mxc_epdc_fb_lab126.c`, which their panel driver includes, so the
driver isn't built here, and dwindle is to load Amazon's own `mxc_epdc_v2_fb.ko` into this
kernel with its version checks waived (`CONFIG_MODULE_FORCE_LOAD`). The build checks in their
place that the module would see the kernel it was built for: `check-panel-imports.sh` takes
each of the symbols it imports, read from the module, one list for each Kindle's build of it:
the Kindle basic 10th generation's 155 (`rex/mxc_epdc_v2_fb.jaeger.imports`) and the
Paperwhite 4's 167 (`rex/mxc_epdc_v2_fb.moonshine.imports`). For
any whose CRC differs from Amazon's, compares the types its CRC covers with Amazon's own,
kept in `rex/amazons-symtypes/`. Only networking types, which IPv6 reshapes and a panel
driver never touches, may differ (`rex/mxc_epdc_v2_fb.networking`). That's why the cgroup freezer
and cpuacct, which the Paperwhite 3's kernel has, aren't in this one: each controller changes
`struct cgroup`, which the slab, `struct page` and `struct module` reach, and the module
couldn't be loaded safely. Chroots make do with a cgroup hierarchy that has no controllers.

**The Paperwhite 4.** Amazon builds the Paperwhite 4 a kernel of its own, with the TI LM3695
frontlight and the MAX14656 USB detector where the Kindle basic 10th generation has a TPS61160
and a TSU6111, and its panel module is a build of its own. Ours has both Kindles' drivers, each
binding only to what the device tree has, and `rex/patches/0010-both-usb-detectors.patch` lets
the two USB detectors build together. The Paperwhite 4's panel module imports four symbols
Amazon's source doesn't have: `do_pixel_line`, a NEON routine, `frontlight_set_brightness`
and `get_ui_brightness`, and `idme_hwid_value`. `rex/patches/0009-paperwhite-4-panel-symbols.patch`
adds them as the Paperwhite 4's own kernel has them, read from its image: the routine is the
same instructions, and the other three get the CRCs the module expects. With Falcon off, the
Paperwhite 4's eMMC took HS400 from the SD/MMC driver and then failed every transfer, so
`rex/patches/0011-emmc-without-hs400.patch` keeps it to HS200, as the Kindle basic 10th
generation's eMMC runs.

The module also reaches into the PXP driver's `struct pxp_tx_desc`, which no symbol's CRC
covers. Amazon's module was built without its `pixel_nums`, which nothing uses, and with it
the module reads the descriptor's `next` one word early and crashes on its first update:
`rex/patches/0001-pxp-descriptor-as-amazons.patch` takes it out.

Powering off goes through the PMIC's handler, which puts the eMMC to sleep with Lab126's
`mmc_shipmode`, asking their Falcon services to send the commands. Under kexec those never
return, and the watchdog restarted the board instead:
`rex/patches/0003-poweroff-without-falcon.patch` makes `mmc_shipmode` do nothing with
Falcon off, as the eMMC is then sdhci's, which has flushed it and put it to sleep by then. The
handler still waits for power on the USB cable to go before it powers off, as the PMIC would
start the board again at once. Under Amazon's kernel, pulling the cable out then powers the
board off; under ours it doesn't yet (TODO.md).

A reset by the watchdog is warm, so that RAM, and Lab126's log of the last boot in it, outlives
the reset, and the next kernel shows that log in `/proc/printkbuf`: the PMIC turns the i.MX's
watchdog signal into a cold reset unless told otherwise.
`rex/patches/0004-watchdog-resets-warm.patch` makes warm the default of Lab126's driver in
ours, and dwindle writes `watchdog_use_warm_reset` under Amazon's. An oops and a panic are
written out of the caches into RAM as soon as they're printed, as the reset throws away what's
still in them: `rex/patches/0005-oops-and-panic-reach-ram.patch`.

The PMIC's driver set both of the CPU's bucks to its DVS run voltage, 1.1 V, at probe. After a
cold boot the CPU is then at U-Boot's 792 MHz, and cpufreq, finding a frequency that isn't one
of its operating points, raises the voltage before it raises the frequency. After the kexec the
CPU is at 996 MHz, which is one, so it ran at 1.1 V in place of the 1.275 V the operating point
asks for until the governor's first change, at times seconds later: now and then a write went
missing from the L1 cache, and about one start in six crashed.
`rex/patches/0007-pmic-keeps-the-run-voltage.patch` has the driver leave the run voltage
as it finds it, and `rex/patches/0006-cpufreq-supplies-for-the-frequency-found.patch` has
cpufreq set the supplies for the frequency it finds the CPU at.

Lab126's battery driver reads the PMIC every 60 s, and announced a change only when the cable or
the battery's presence changed, so charging finishing on the cable went unannounced and the
charge light stayed amber until the cable was plugged in again.
`rex/patches/0008-battery-status-changes-announced.patch` announces the battery's status
when it changes, keeping the one it last announced itself, as reading the status in sysfs works
it out again.

## Yoshi's kernel

`PLATFORM=yoshi modules/build-kernel.sh` builds it, into `kernel/out/yoshi`, from
`Kindle_src_4.1.4_3543630001.tar.gz` in `kernel/`, the Kindle 4's (SHA-256
`4fcfb28afd7279c85a907c125bd2eb79b5500af1f4645ba01d54bc4099c378d6`), whose
`gplrelease/linux-2.6.31.tar.bz2` is the kernel: Amazon's 2.6.31 with `yoshi/kernel.config` over
their config, released as `2.6.31-rt11-dwindle`, with `Dockerfile.yoshi`'s compiler. The config
leaves out Amazon's initramfs, whose files their source doesn't have, and adds what wario's
config adds that 2.6.31 has: IPv6, TUN, FUSE built in, the cgroup freezer and CPU accounting,
UTS namespaces, ext3's `security.*` attributes and `data=ordered` by default, and
`DEBUG_USER`; and it builds Lab126's power button driver as a module (0009). `dwindle_buffer` is built for it too, in `extra/`, as 2.6.31 has no memfd; with
the `noop_llseek` 2.6.37 added, in the module's source for older kernels. The patches:

- `0000-boardid-header`: Lab126's `boardid.h`, which the source includes and leaves out, from
  the U-Boot in the Kindle basic 10th generation's release.
- `0001-kindle-touch-headers`: `battery_id.h`, `llog.h` and `linux/einkfb.h`, left out the same
  way, unchanged from the Kindle Touch's 5.1.0 release (`Kindle_src_5.1.0_1557760049.tar.gz`,
  SHA-256 `b0989c3330a1ab102fd3b6a0cea49c3cec58d4da1fd1618eb4dd013370e73300`), the same
  generation of Lab126's code. Its battery IDs for the Kindle 4 are those its kernel's image has.
- `0002-kindle-version-header`: `linux/kindle_version.h`, `dwindle` for the version the
  kernel's boot messages give.
- `0003-atag-cmdline`: the command line in the ATAGs, which Lab126's kernel ignores unless built
  for development, so that a kernel booted by kexec gets the one it's given and not
  `CONFIG_CMDLINE`. U-Boot passes none.
- `0004-waveform-as-firmware`: with no initramfs, nothing mounts the waveform's filesystem at
  `/mnt/wfm`, where Lab126's eink layer reads `waveform_to_use.gz`, so the layer asks for the
  waveform as firmware through the EPDC's device, as the Paperwhite 3's driver does, and dwindle
  answers from the same filesystem before p1 ([`sys/waveform.rs`](../src/sys/waveform.rs)).
- `0005-meminfo`, `0006-getrandom`, `0007-entropy-no-debit`, `0008-no-tcpreset`: wario's
  patches of the same names, for 2.6.31. Amazon's 2.6.31 adds nothing of its own to
  `/proc/meminfo`, so only MemAvailable is added. getrandom is syscall 384, as on wario, with
  365 to 383 saying ENOSYS. `/proc/tcpreset` was registered twice once IPv6 was on, with a
  backtrace at every boot.
- `0009-power-button-key`: Lab126's power button driver says online for a press let go within
  about 2.5 s, or offline once it's been held that long. It now also gives `KEY_POWER` on an
  input device, `yoshibutton`, down as the press comes and up as the button is let go, so that
  dwindle times a hold itself, as on wario and rex. It's a module, loaded after the keypad and
  the arrows, so that they keep `event0` and `event1`, as on Amazon's kernel, where recovery
  still has the uevents.
- `0010-ar6003-all-multicast`: the AR6003's firmware filters, set per multicast group, didn't
  let through IPv6's all-nodes and solicited-node groups, so there were no router
  advertisements and no answers to neighbour solicitations. The driver asks the firmware for
  all multicast instead, as it did only for `IFF_ALLMULTI` or more than seven groups.
- `0011-fat-fallocate-no-hide-stale`, `0013-uts-release`: wario's patches of the same names, for
  2.6.31, where `fallocate` is an inode operation, and where the `sysctl` syscall can write a
  kernel release too, so it's refused there the same way.
- `0012-setns`: `setns()`, syscall 375, and `/proc/PID/ns` with `mnt` and `uts`, neither of
  which 2.6.31 has: 3.0's syscall and directory, with the mount namespace's operations as
  wario's `mntns-setns` has them. Chroots join a running one's namespaces through them.
- `0014-prlimit64`, `0015-recvmmsg`: syscalls 369 and 365, from 2.6.36 and 2.6.33, as 3.0 has
  them. `recvmmsg` runs the security hook on every message, as 2.6.31 has no `recvmsg` without
  it.
- `0016-boottime`: `CLOCK_BOOTTIME`, from 2.6.39, for `clock_gettime`, `clock_nanosleep`, POSIX
  timers and timerfd. ARM has no persistent clock here, so the kernel never counted the time
  suspended (Lab126's count in `/proc/uptime`'s last field is their RTC driver's): the RTC
  class's resume tells timekeeping, as 3.0.35's does, where it set the time of day before. So
  `/proc/uptime`'s first field counts the time suspended too.
- `0017-wakeup-count`: `/sys/power/wakeup_count`, 2.6.36's, without events that last a while.
  Lab126's drivers report no wakeup events, in 3.0 as here, so the power button and the PMIC
  RTC's alarm, `rtc1`, which dwindle wakes by, report them here: one that comes as the Kindle 4
  goes to sleep stops the sleep.
- `0018-sysfs-no-remount`: 2.6.31's sysfs remounted its one superblock with each new mount's
  flags, so a chroot's read-only `/sys` made every `/sys` read-only, dwindle's included, and the
  next suspend failed. As in 3.0, a new mount leaves the superblock as it is.

Amazon's kernel for the Kindle 4 was built with kexec and `/proc/atags`, so it needs no
`dwindle_kexec`: dwindle loads our kernel with `kexec_load`, with the ATAGs from `/proc/atags`
and its own command line in them, and asks for the jump with `reboot`, from a child, as for a
restart ([`sys/kexec.rs`](../src/sys/kexec.rs)). The Kindle 4's main build is `base,kernel`
with `DWINDLE_PLATFORM=yoshi`.

Lab126's EPDC driver has no shutdown hook, so a jump leaves the panel's controller as it was,
and our kernel doesn't come up from a jump made while an update is being drawn. At boot, main
is about 5 s in, and the initramfs's splash takes about 0.2 s more; the jump waits until
`mxc_epdc_powerup` reads `0`.

Lab126's watchdog driver starts the watchdog as it loads and feeds it from a kernel timer, so a
kernel that hangs once that driver is up isn't reset by it; one that hangs before then is.

On 2026-12-14 it was booted from main's shell, on Amazon's kernel, with main armed, by
`kexec /var/local/zImage` and Amazon's command line with `panic=10 init=/sbin/dwindle.trial`,
trial built with `base,kernel`: the panel with its own waveform, the buttons, USB networking
and Wi-Fi came up, dwindle 1.6 s into the new kernel.

## The trackpad's gadget

The trackpad is the kernel's HID gadget, `g_hid`, with the mouse's report descriptor. In 3.0,
`g_hid` makes a function only for a `hidg` platform device registered by board code, and the
Kindle's registers none, so `0001-g-hid-parameters.patch` has it take the descriptor, the
report's length and the interface's subclass and protocol as parameters, and register that
device itself. dwindle loads it with them (`usb/mouse.rs`), along with the composite
framework's ids and strings, and writes a report at a time to `/dev/hidg0`. Our kernel on the
Kindle basic 10th generation has `f_hid` built in, made through configfs with the same
descriptor.

It's a kernel gadget, not one in userspace through GadgetFS, because of stock's controller
driver, `arcotg_udc`. It primes the status stage of a control transfer as soon as the
gadget's `setup()` returns, so an answer from userspace, written later, never reaches the
computer; and when the cable's pulled it waits for the gadget to disable its endpoints, which
GadgetFS leaves to userspace. A kernel gadget answers inside `setup()` and disables its own
endpoints, as stock's gadgets do.

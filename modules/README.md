# Kernel modules

Modules for the Kindle's own kernel, which stays as it is: Amazon publishes its source,
and a module built from that with the running kernel's config and a like compiler loads
into it. Stock has no GadgetFS, the filesystem that lets a USB device be written in
userspace, so `src/usb/gadgetfs.rs` needs one from here. And nothing on this kernel gives
memory an app can map but not truncate, so `src/ui/child.rs` needs `dwindle_buffer`.

| File | |
|---|---|
| `build.sh` | builds everything in Docker; `in-container.sh` is its inside |
| `Dockerfile` | the toolchain: Ubuntu 16.04's GCC 4.9, as stock used 4.9.1 |
| `config-3.0.35-lab126` | the running kernel's config, from `/proc/config.gz` |
| `gadgetfs-replies.patch` | our change to GadgetFS |
| `dwindle_buffer.c` | memory for an app and PID 1 to share |
| `dwindle_kexec.c` | kexec, for this kernel, which was built without it |
| `build-kernel.sh` | builds our kernel; `kernel-in-container.sh` is its inside |
| `kernel.config` | what our kernel changes in Amazon's config |
| `mntns-setns.patch` | `setns()` for the mount namespace, in our kernel |
| `uts-release.patch` | a UTS namespace's own kernel release, in our kernel |
| `meminfo.patch` | `/proc/meminfo` without Amazon's additions, and with `MemAvailable` |
| `getrandom.patch` | the `getrandom()` syscall, from 3.17 |
| `entropy-no-debit.patch` | an entropy estimate that reading doesn't spend, as from 5.18 |

Amazon's source isn't in this repository: it's 331 MB. `kernel/` is ignored by git, and
holds it and what's built.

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
modules/build.sh
```

The first run unpacks the kernel into the Docker volume `dwindle-kernel` and takes under a
minute, even under emulation on an ARM Mac. It leaves `kernel/out/gadgetfs-replies.ko` and
`kernel/out/dwindle_buffer.ko`, having checked that their vermagic is what the kernel asks for:
`3.0.35-lab126 preempt mod_unload ARMv7 p2v8`. That's the only check the kernel does:
this config has neither `MODVERSIONS` nor module signing, so a module whose structures
don't match would load and misbehave. Hence the same config and a like compiler.
Rebuilt the same way, stock's own gadget modules came out with the vermagic and imported
symbols of those on the device.

## Installing

They go on the root, beside stock's own, in `/lib/modules/3.0.35-lab126/extra`. Installing
dwindle doesn't replace them, and `clean` keeps them. dwindle's shell can put them there, and
says the hash of what it wrote:

```sh
ssh root@192.168.0.64 install /lib/modules/3.0.35-lab126/extra/dwindle_buffer.ko < kernel/out/dwindle_buffer.ko
ssh root@192.168.0.64 install /lib/modules/3.0.35-lab126/extra/gadgetfs-replies.ko < kernel/out/gadgetfs-replies.ko
```

Without `dwindle_buffer`, the apps in processes of their own don't start, and say so in
place of the app. The ones in PID 1, like the launcher, Status, Settings and the trackpad,
work as before, and so does the rest. It's loaded the first time an app needs it, so once
it's there, Reopen on that page works with no reboot. Without `gadgetfs-replies`, the
trackpad says it's missing. Recovery loads neither.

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
the same tree, the latter built as it is, with what isn't exported found through
`kallsyms_lookup_name`: `setup_mm_for_reboot`, `cpu_v7_proc_fin`, `cpu_v7_reset` and
`kernel_restart_prepare`. The CPU is single-core, so there are no others to stop.

`/dev/dwindle-kexec` is root's, and needs `CAP_SYS_BOOT` as well. `LOAD` takes a zImage, a command
line and where RAM is, and copies them into pages that aren't where they're going, with the
indirection list `relocate_kernel.S` reads. `EXEC` shuts devices down as a reboot does, flushes
and turns off the caches, L2 included, and jumps. It doesn't come back.

The ATAGs are made again in the module, as `CONFIG_ATAGS_PROC` is off and nothing kept them:
memory, the command line, and what the bootloader told this kernel, which Lab126 exports
(`system_serial16`, `system_rev16`, the MAC and its secret, the Bluetooth MAC, `system_bootmode`
and `system_postmode`, `system_post`, `ddr_mfgid`), along with `system_rev` and the serial.

On the way it logs where it's got to, flushing the caches each time. Lab126's kernel keeps its
log at a fixed place in RAM (`log_pos_goal=0x8fff0000`) and shows the last boot's in
`/proc/printkbuf`, so how far it got can be read after a reset. The one attempt made without
those flushes was the only one that hung, until the watchdog reset it 60 s later.

The shell's `kexec PATH [CMDLINE]` loads it and goes down as for a reboot, ending in the jump,
with all of USB unloaded first, cable detection included, as before a sleep, so that the new
kernel's drivers start the controller from nothing.
Unless given a command line, it passes on this kernel's with `panic=10 init=/sbin/dwindle.main`,
so the new kernel runs main itself as PID 1, with no shim and nothing armed, and with its panic
timeout set from the start. Should main die there, the reboot goes through U-Boot and the shim
into recovery, as from any slot, and should the kernel not be able to run it, it runs
`/sbin/init`, which is the shim. Recovery doesn't have it.

## Our kernel

`modules/build-kernel.sh` builds it, in a tree of its own in the same Docker volume, and leaves
it in `kernel/out/zImage`. It's Amazon's config with `kernel.config` over it: IPv6, with none of
its tunnels, as those change `MAX_HEADER`, which stock's modules were built with; cgroups v1 with
the freezer and CPU accounting only; UTS namespaces, and no others, as the network namespace
changes `struct net`; ext3's `security.*` extended attributes, where file capabilities (`setcap`)
are kept, for chroots; and no initramfs. The cgroup fields come near the end of
`task_struct`, after anything a driver reaches; the scheduler's, memory's and cpusets' controllers
would change structures before them, and are left out.

`mntns-setns.patch` gives `setns()` the mount namespace, as 3.8 did (upstream's 8823c079): 3.0
has the syscall and `/proc/PID/ns`, but only for the net, UTS and IPC namespaces, of which the
config has only UTS. With it, a process can be started in another's mount namespace, through
`/proc/PID/ns/mnt`, rather than forked from one already there. It changes no structure. On
dwindle-black, a namespace whose root was a loop-mounted ext3 image `pivot_root`ed into was
joined from outside, stayed up while any process was in it, and went with the last one, the loop
device letting go of the image by itself and leaving it clean; the frozen state of a cgroup
held across a suspend. `uts-release.patch` makes `/proc/sys/kernel/osrelease` writable in any UTS namespace but the
kernel's own, where writing it is refused, so that a chroot can report another release to
software that checks it: Debian's `libc6` package refuses to install on anything before 3.2,
though its glibc runs on 3.0. Nothing upstream has this.

Three more patches make it look more like the kernels that software expects:

- `meminfo.patch` takes out what Amazon added to `/proc/meminfo`: lines that aren't
  `Key: number`, which break parsers of it (rustup's, psutil's), after a walk over every page
  of memory on each read. In their place is `MemAvailable`, as 3.14 added it: free memory, and
  what of the page cache and reclaimable slab can be had back, short of the low watermarks.
- `getrandom.patch` adds `getrandom()` as syscall 384, as 3.17 did, with 5.6's
  `GRND_INSECURE`. It waits only until the input pool has first been credited 128 bits, which
  dwindle's seed sees to early in a boot. 376 to 383, the syscalls in between, say `ENOSYS`.
  Without it, crypto libraries fall back to `/dev/urandom`, and some (AWS-LC, in rustup) check
  the entropy estimate first and wait while it's low.
- `entropy-no-debit.patch` stops what's drawn from the input pool from spending its entropy
  estimate, as 5.18 did. On 3.0, which mixes in few interrupts, every read of `/dev/urandom`
  lowered it, so `/dev/random` blocked and the estimate looked low to anything that asked
  (`RNDGETENTCNT`). The output pools still run down, so they go on reseeding from the input pool.

The release stays `3.0.35-lab126`, which every module's vermagic has to match, so it's
told apart by its build: `uname -v` is `#1 PREEMPT dwindle <commit>`, the commit being dwindle's,
`-dirty` if the tree had changes, and `/proc/version` says `dwindle@kindle`.

It goes on the root, where installing dwindle doesn't replace it:

```sh
ssh root@192.168.0.64 install /boot/zImage < kernel/out/zImage
```

Main kexecs into it as the first thing it does at boot: from a cold boot, our kernel was up over
SSH 20 to 22 s after `reboot`, against 17 to 21 for Amazon's. Stock's Wi-Fi modules work with it,
though their source isn't in the tarball, as the netlink sockets they reach through inline
helpers come before what IPv6 adds to `struct net`. So does all the hardware tried: USB in every
mode, Trackpad, sleep and waking by the alarm or the button, touch, the panel and the light.

Any kernel can be booted by hand with the shell's `kexec`, Amazon's own included, from the eMMC
before p1, or one built from the same tarball: Amazon's config, with `kernel/timeconst.pl` taught that Perl no longer takes
`defined(@array)`, builds a kernel whose symbols are Amazon's but for the compiler's names for
inlined copies, and whose addresses differ by Amazon's initramfs (`CONFIG_INITRAMFS_SOURCE` is
empty in their config; theirs is linked in by hand). It isn't the same to the bit, as theirs was
built with GCC 4.9.1 and this with Ubuntu's 4.9.3.

One built with no initramfs at all skips Amazon's `recovery-util` too: the kernel mounts p1
itself and runs what `init=` says. dwindle needs nothing from it, as it loads the panel's
modules and serves the waveform (`/lib/firmware/dwindle/epdc.wrf.gz`) itself. From `kexec` to
dwindle answering over SSH took 7 to 9 s like that, with Wi-Fi up 5 s into the new kernel,
where a reboot through U-Boot took 21 s, with Wi-Fi up at 11 s.

## The patch

Stock's USB controller driver, `arcotg_udc`, primes the status stage of a control
transfer as soon as the gadget's `setup()` returns, and takes the endpoint's direction
from that. Kernel gadgets queue their answer inside `setup()`, so it works for them.
GadgetFS hands the request to userspace first, so an answer written later goes the wrong
way and never reaches the computer, which gives up after 5 s per request. Requests with
no data stage work, so a device seems to enumerate, but with no strings and no HID report
descriptor.

The controller's driver is left alone, and comes from stock. Instead, writing tag 2
rather than 0 to the device's file puts a table of answers before the configurations, and
`setup()` answers IN requests from it, stalling any it doesn't have. So a device can't
work out what to answer when asked, only say up front, which suits HID. OUT requests go
to userspace as usual. The comment at the top of the patch has the table's format.

It also disables a gadget's endpoints when the computer goes away. When the cable's
pulled, `arcotg_udc` doesn't end what's queued: it waits up to 15 s for the gadget to
disable its endpoints, as stock's gadgets do, and then stops the controller. GadgetFS
leaves that to userspace, so a write waiting on a report stayed stuck, and closing the
device during those 15 s turned the controller's clock off under that wait, which then
touched the controller and took the kernel down.

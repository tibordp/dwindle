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

Both go on the root, beside stock's own, in `/lib/modules/3.0.35-lab126/extra`. Installing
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

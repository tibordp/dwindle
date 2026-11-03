# Kernel modules

Modules for the Kindle's own kernel, which stays as it is: Amazon publishes its source,
and a module built from that with the running kernel's config and a like compiler loads
into it. Stock has no GadgetFS, the filesystem that lets a USB device be written in
userspace, so `src/usb/gadgetfs.rs` needs one from here.

| File | |
|---|---|
| `build.sh` | builds everything in Docker; `in-container.sh` is its inside |
| `Dockerfile` | the toolchain: Ubuntu 16.04's GCC 4.9, as stock used 4.9.1 |
| `config-3.0.35-lab126` | the running kernel's config, from `/proc/config.gz` |
| `gadgetfs-replies.patch` | our change to GadgetFS |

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
minute, even under emulation on an ARM Mac. It leaves `kernel/out/gadgetfs-replies.ko`, having
checked that its vermagic is what the kernel asks for:
`3.0.35-lab126 preempt mod_unload ARMv7 p2v8`. That's the only check the kernel does:
this config has neither `MODVERSIONS` nor module signing, so a module whose structures
don't match would load and misbehave. Hence the same config and a like compiler.
Rebuilt the same way, stock's own gadget modules came out with the vermagic and imported
symbols of those on the device.

## Installing

Modules live on `/var/local`, which isn't replaced by installing dwindle:

```sh
scp kernel/out/gadgetfs-replies.ko root@192.168.0.64:/var/local/dwindle/modules/
```

`scp` exits with 1 from dwindle's SFTP server even when it worked, so read the file back
to be sure.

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

# The recovery build

A second build of dwindle, for when everything else has gone wrong: a fixed,
known-good userspace to fall back on. It's the same code built with
`--no-default-features`, so it needs nothing of dwindle's but its own binary.

## The shim and its slots

`/sbin/init` is the shim, `crates/shim`, small enough to read in one sitting since it
can't be fixed in place if it's wrong:

- `/etc/dwindle.slot` names a slot, `/sbin/dwindle.NAME`, for one boot. It's off the disk
  before that runs, so a slot that dies leads to recovery rather than to itself. Anything
  in that file that isn't a plain short word is ignored.
- With no slot file, or if the slot won't run, it's recovery. If that won't run either,
  PID 1 ending reboots.
- Run as a command rather than as PID 1, the shim runs stock's init, `/sbin/init.orig`, with
  the same arguments, or recovery if `clean --delete` has removed stock's, and leaves the
  slot file alone. Stock's `reboot` and `halt` run `/sbin/init 6` and `/sbin/init 0`, as
  sysvinit's `telinit`, from recovery's shell on a Kindle whose recovery is still stock.

Recovery is the last resort, with nothing below it. It has much less to go wrong than a
full system, and it only changes after it's been running in a slot for long enough to be
trusted. `scripts/kindle.sh recovery` installs the recovery build as `trial`, arms it and
reboots. Booted from any slot but recovery's, the recovery build's home page has a
`Replace recovery` tile, which makes the build running then the recovery: a hard link to
`/sbin/dwindle.recovery.new`, renamed over `/sbin/dwindle.recovery`, with a sync on either
side. So the new recovery is the file that booted and was tried, not another copy of it. The
recovery build's shell has the same as `recovery replace`, for a screen that can't reach the
tile's dialog.
The previous recovery is kept as `/sbin/dwindle.recovery.prev`. Should the slot's file
have been replaced since the boot, nothing changes. A recovery that doesn't work would reboot
forever, with only a serial adapter to get out of that, as a firmware update takes getting a
file onto p4.

`scripts/test-shim.sh` runs the real binary through these in a throwaway root in Docker,
and `scripts/test-shim-qemu.sh` boots the ARMv7 binary as PID 1 under QEMU on an ext3 root
as bare as the Kindle's, with a kernel told `panic=0`, so that a dying slot only gets back
to recovery if the shim did its part.

**Installing the shim is the one risky step**, as a shim that crashes before setting the
panic timeout would hang at every boot. So the tests above run it before it's installed,
and `scripts/kindle.sh install` refuses to replace any `/sbin/init` but stock's, which it
keeps as `/sbin/init.orig`.

## Everything is decided at build time

Each thing the main build has beyond recovery is a Cargo feature, named after
the facility, and recovery is the build without them. Code that takes a facility
for granted doesn't compile in recovery. `scripts/test.sh` tests recovery beside the main
build with our kernel and without it, and `scripts/kindle.sh build` builds main and
recovery, so that shows up at once.

**Adding a feature, decide whether recovery has it.** If not, put it behind a
feature, new or existing. If so, it has to manage without the features left out.

| Feature | Without it |
|---|---|
| `persistence` | `/var/local` isn't mounted. Settings live in memory, at their defaults. The log is memory and the kernel's. No entropy seed, no `authorized_keys` or SSH password of its own, and no `clean`. |
| `apps` | Only its home page, the status page, settings and Wi-Fi, all in PID 1. No launcher or other apps, no processes or system API, no `dwindle_buffer` module, no user store, printing, VNC or HTTPS. |
| `sleep` | It never suspends, and the screen locks only from the power menu: the power button does nothing. |
| `timezones` | Everything's UTC, and the tz database isn't in the binary. |
| `kexec` | No `kexec` in the shell. |
| `kernel` | No kernel of ours built in, nor modules: recovery stays on Amazon's kernel, with IPv4 only, and its modules come from the root, as stock left them. `scripts/kindle.sh build` fails if the recovery binary mentions `3.0.35-dwindle` or `4.1.15-dwindle`. |
| `chroots` | No chroots, nor the cgroup hierarchy or devpts. |
| `resolver` | No stub resolver: `/var/run/resolv.conf` names the name servers themselves. |

As a backstop, `scripts/kindle.sh build` fails if the recovery binary mentions
`/var/local` or `authorized_keys`.

## Dependencies

| Needs | From | If it's not there |
|---|---|---|
| The binary | the root filesystem | nothing runs |
| USB and panel modules | `/lib/modules` on the root filesystem | loaded optimistically: logged, and it carries on without |
| Wi-Fi modules and firmware | the root filesystem, `/opt/ar6k` on the Paperwhite 3, `/opt/brcm_4343w` on rex | no Wi-Fi |
| `/etc/resolv.conf`, a symlink into `/var/run` | the root filesystem | no name lookups |
| The waveform | nothing of ours: see below | |

## The waveform, and Amazon's code that runs before us

The panel needs nothing from dwindle. The kernel image has an initramfs linked
into it, so it doesn't show on the command line. Its `/init` is Amazon's
`bin/recovery-util`, which runs on every boot, before the root filesystem is
mounted. On a normal boot it does the following in "auto-pilot mode", then hands
over to `kinit` to mount the root; the menu and diags are other modes, seemingly
chosen through `/proc/bootmode`:

- It mounts a FAT32 filesystem from the raw area before p1 (at `0x1c41000`, with
  no partition of its own) on `/mnt/wfm`, feeds the waveform in it to the panel
  driver, and loads the panel's modules from its own `/lib/modules`. So
  `/proc/eink/waveform/source` reads `stored`, and no firmware request reaches
  us. Recovery has shown this working with `/var/local` not mounted. Our kernel
  has no initramfs, so on our kernel the panel driver asks for the waveform, and
  main reads the waveform from the same place.
- It checks the partition table on every boot, and has code to rewrite it and
  format the userstore (`check_and_create_partitions`, "Reinitializing partition
  table", "Formatting userstore"). When it does that hasn't been tested.
- It looks for `update*.bin` on p4 and checks its signature.
- It has a recovery menu on the serial console, a diags mode, and can export p4
  over USB mass storage with its own `g_file_storage.ko`.

U-Boot, in `mmcblk0boot0`, chooses between them: `bootcmd` boots the main kernel,
`bootcmd_diags` a second one at `0xe41000` from 2016, and it has fastboot and
factory modes too, with overrides for each. The diags kernel's root is p2, but
that no longer holds a root filesystem: stock mounts it at `/usr/share/nh`, and
reformats it if that fails. So diags can't be counted on to boot.

So there's a recovery of Amazon's below ours, which doesn't depend on anything of
ours. This is from its strings and the boot log, not from reading the code.

On rex, the Kindle basic 10th generation and the Paperwhite 4, the initramfs is in the Android boot image on p1, and its
`/init` is the same program, going by its strings: it mounts the waveform's partition, p2, at
`/mnt/wfm`, loads the panel's driver from its own `/lib/modules` with the waveform's name,
reads the same two files on the root, and looks for updates on the user store, p10. Recovery,
on Amazon's kernel, takes the panel as that leaves it, as on the Paperwhite 3. On our kernel,
main mounts the waveform's partition and loads the panel's driver itself
([filesystem.md](filesystem.md)).

## The home page

The page recovery opens on, to read from across the room and act on with no computer: the
password and how to log in, the USB and Wi-Fi addresses, then tiles for the next step.
`Boot dwindle` arms and reboots, `Restart recovery` reboots without arming, and
`Power off` arms and turns off, each after asking. `USB` changes the port's mode on the
spot, `Wi-Fi` and `Settings` open those pages. Booted from another slot, `Replace recovery`
takes the place of `USB`, also after asking, and USB is in Settings. The log fills the rest of
the page. Everything's a fixed size, so nothing moves as the page's contents change.

## Getting in

There's nothing to authenticate against, and the binary could be handed to
anyone, so it can't carry anyone's key.

- **The host key** is made at each boot, so clients have to skip checking it.
- **The password** is `dwindle`, the same at every boot and shown on the panel, so that
  getting in needn't wait for someone to read the screen. The button beside it puts a random
  one in its place, until the next boot. Recovery joins no Wi-Fi network by itself, having no
  settings, so it's reached over USB unless someone joins one.
- **Entropy** comes from crediting the pool as it is at boot, since this kernel
  has no `getrandom` and crypto would otherwise wait minutes on `/dev/random`.
  That's weak, and accepted: it's a throwaway host key on a 3.0 kernel with no
  secure boot.

**USB** can be a drive instead of a network, from the settings app or the shell's
`usb` command, showing a computer stock's user store (p4) raw. That's the way to drop an
`update*.bin` on it when nothing else works, which Amazon's initramfs installs on the next
boot, or to reformat it. It can also be a serial port with the shell on it and no password, as getting
there takes the screen or a shell already, or just charge. A drive that's been ejected
comes back when the cable's pulled. The chosen mode lasts until the next boot here, which
is a network; the main build keeps it in the `/usb/mode` setting.

Wi-Fi is there, but knows no networks; the settings app joins one until the next
boot. mDNS is there too, under the default name, so it's `dwindle.local`
on the cable without having to remember an address.

# The paths dwindle touches

Every path dwindle reads, writes, mounts or hands to the kernel, grouped by
where it lives. Most important is which partition each thing is on and
who writes it. Keep it up to date with every change that adds, moves or drops
a path.

The recovery build doesn't use any of the files on `/var/local`: see
[recovery.md](recovery.md).

The sections below are the Kindle Paperwhite 3's. The rex Kindles' differences are in
[their own section](#the-kindle-basic-10th-generation-and-the-paperwhite-4): the rest is the
same on all three.

## Partitions (eMMC, `mmcblk0`)

| Partition | Size | Contents | dwindle |
|---|---|---|---|
| `mmcblk0boot0` | 2 MiB | eMMC boot area: U-Boot, built 2023 | untouched |
| `mmcblk0boot1` | 2 MiB | eMMC boot area, empty | untouched |
| `mmcblk0p1` | 450 MiB | root filesystem, ext3, stock's until `clean` | mounted by the kernel (`root=/dev/mmcblk0p1 ro`); remounted rw only to write the files marked *rw* below |
| `mmcblk0p2` | 64 MiB | the diags partition by name, but stock mounts it at `/usr/share/nh`, for a purpose not known; ext3, with almost nothing on it | untouched |
| `mmcblk0p3` | 64 MiB | `/var/local`, ext3 | mounted at `/var/local` (`MS_NOATIME`); all of dwindle's state |
| `mmcblk0p4` | 3.0 GiB | stock's user store (books, documents), FAT | its FAT32 filesystem starts 8 KiB in, in a partition of its own; mounted at `/var/run/store` through `/dev/loop0` ([`store`](../src/store.rs)), except while offered raw to a computer when USB is set to be a drive, with `g_file_storage`; a computer ejecting it brings it back. Recovery doesn't mount it. Pages printed to the Kindle are kept on it in `Printed/<time>-<job>/<page>.page` (grey, run-length packed, see [`raster`](../crates/api/src/raster.rs)), with `name.txt` for the job's own name, written for each job (with `.spool-<job>` beside them while one's arriving). SSH keys are read from `*.pub` and `authorized_keys` at its top level when asked to in Settings or with `ssh add store` (any over 16 MiB is skipped, and named, as it can't be keys and would crowd PID 1), and never written there. Chroots' images go in `Chroots/` by convention; any path will do |

Before p1, in the raw area dwindle never touches:

| Offset | Size | Contents |
|---|---|---|
| `0x0` | 64 KiB | MBR |
| `0x41000` | 3.7 MiB | the kernel (`bootcmd`), built 2023, with an initramfs linked in; root p1 |
| `0xe41000` | 2.6 MiB | the diags kernel (`bootcmd_diags`), built 2016, with its own initramfs; its root is p2, which no longer holds a root filesystem |
| `0x1c41000` | 3.7 MiB, up to p1 | a FAT32 filesystem with no partition, mounted at `/mnt/wfm` by the initramfs: `waveform_to_use/*.wrf.gz` and `images/*.raw.gz`. On our kernel, which has no initramfs, dwindle reads the waveform from this filesystem itself, opening the eMMC read-only ([`sys/waveform.rs`](../src/sys/waveform.rs)) |

**All of this must survive anything we ever do to the disk.** The panel's waveform
comes from that FAT filesystem on every boot, so everything before p1 stays as it
is, whatever happens to the partitions. A panel with no waveform can't show
anything, including how to fix it.

The initramfs runs first and its `/init` is Amazon's `bin/recovery-util`: see
[recovery.md](recovery.md). It checks the partition table on every boot and can
rewrite it.

Mounted at boot besides: `proc` on `/proc`, `sysfs` on `/sys`, a `tmpfs`
on `/dev` (mode 755), populated by dwindle (there is no devtmpfs), and a `tmpfs`
on `/var/run`.

An app in a process of its own has a screenful of pixels in a sealed memfd, or on the Paperwhite
3, whose kernel has no memfd, from `/dev/dwindle-buffer`, which is memory and has no file.

`/var/run/resolv.conf` is written there, naming the stub resolver in PID 1, which asks the
name servers of the Wi-Fi lease (none for a fixed address) or `/net/nameservers`; in
recovery it names those itself. `/etc/resolv.conf` on the root is a symlink to it, which
musl reads for each name lookup, along with `/etc/hosts` and `/etc/services`.

## Root filesystem (p1)

Read-only except where marked; *rw* means written inside
`sys::with_writable_root` (remount rw, write, sync, remount ro).

| Path | Use |
|---|---|
| `/sbin/init` | the boot shim (`crates/shim` in this repo): boots a slot once if one is armed, else recovery |
| `/boot/zImage`, `/boot/zImage.prev` | our kernel, as earlier builds installed it, on a device that has one; nothing reads the files, and `clean` removes them |
| `/sbin/init.orig` | stock's init script, as it was found, for `scripts/kindle.sh uninstall`, until `clean` |
| `/sbin/dwindle.main` | the main build; *rw*: `install` writes `.new` beside it and renames it over |
| `/sbin/dwindle.recovery` | the recovery build; *rw*: the `Replace recovery` tile of a recovery build booted from another slot, or `install recovery` |
| `/sbin/dwindle.NAME` | any other slot, by name |
| `/sbin/dwindle.main.prev` | *rw*: hard link to the binary that was running before an `install`, and so on for each path installed to |
| `/etc/dwindle.slot` | *rw*: names the slot for the next boot; `arm` and the system sheet's reboot and power off write it; the shim deletes it before booting that |
| `/dev/console`, `/dev/null` | device nodes for the first process, before its own `/dev` is mounted over them |
| `/etc/hosts`, `/etc/services`, `/etc/resolv.conf` | read by musl; the last is a symlink into `/var/run` |
| `/etc/version.txt` | not ours: Amazon's initramfs looks at it, for updates it seems |
| `/PRE_GM_DEBUGGING_FEATURES_ENABLED__REMOVE_AT_GMC` | not ours: an empty, immutable file, from the jailbreak going by its date. With it there, Amazon's initramfs skips its downgrade checks on an update from p4 |
| `/lib/modules/<release>/…` | kernel modules (`init_module` from memory); see below. `3.0.35-lab126` is Amazon's kernel's, as stock left it: recovery's modules come from there, and so do main's on Amazon's kernel, except ours. Our modules, and all of our kernel's, are built into main. On a device that had an earlier build, our modules in `3.0.35-lab126/extra` and all of `3.0.35-dwindle` are still there; nothing reads them, and `clean` removes them |
| `/lib/firmware/<name>` | firmware served to the kernel on request; not the waveform, which is the panel's own, from before p1 |
| `/lib/firmware/dwindle/epdc.wrf.gz` | a copy of the waveform that earlier builds made, on a device that has one; nothing reads the copy, and `clean` removes it |
| `/opt/ar6k/target/AR6003/hw2.1.1/bin/AR6003_wfo_calfile.bin`, `fw-4.bin` | Wi-Fi calibration and firmware (stock's files); the driver asks for them by absolute path. Not dwindle's to pass on, so they stay here. A file that doesn't match the SHA-256 of the files dwindle was tried with is still served, and the mismatch is logged |

Kernel modules loaded, by their path under `/lib/modules/<release>`. On our kernel they come
from the binary. On Amazon's kernel they come from that directory, except ours, which come from
the binary.

- USB: `kernel/drivers/usb/otg/fsl_otg_arc.ko`,
  `kernel/drivers/usb/host/ehci-hcd.ko`,
  `kernel/drivers/usb/gadget/arcotg_udc.ko`, and one of
  `kernel/drivers/usb/gadget/g_ether.ko`,
  `kernel/drivers/usb/gadget/g_file_storage.ko` or
  `kernel/drivers/usb/gadget/g_serial.ko`, which makes `/dev/ttyGS0` for the shell
  (unloaded and reloaded around a sleep on USB power, and to change between them). On the
  Kindle basic 10th generation the controller is built in, and the gadget is made through
  configfs: on Amazon's kernel from `kernel/fs/configfs/configfs.ko`,
  `kernel/drivers/usb/gadget/libcomposite.ko` and, as each mode first needs it, its function
  in `kernel/drivers/usb/gadget/function/`: `u_ether` and `usb_f_ecm`, `usb_f_mass_storage`,
  or `u_serial` and `usb_f_acm`, which makes `/dev/ttyGS0`. They stay loaded. Our kernel has
  them built in.
- Display and touch: `extra/mxc_epdc_eink.ko`, on Amazon's kernel only, whose panel driver
  needs it,
  `kernel/drivers/video/mxc/mxc_epdc_fb.ko`,
  `kernel/drivers/input/touchscreen/cyttsp4_{i2c,core,mt_b}.ko`.
- Wi-Fi: `kernel/compat-wireless/net/wireless/cfg80211.ko`,
  `kernel/compat-wireless/drivers/net/wireless/ath/ath6kl/ath6kl_sdio.ko`
  (with `board_data_file=` pointing into `/opt/ar6k`). On the Kindle 4,
  `kernel/drivers/net/wireless/ar6003/ar6003.ko`, which asks for its firmware by absolute
  paths under `/opt/ar6k/target/AR6003/hw2.1.1/bin`.
- Ours, built into main for either kernel (`modules/README.md`), and not loaded by recovery:
  `extra/dwindle_buffer.ko`, the first time an app in a process of its own starts on the
  Paperwhite 3, without which those apps don't start there, and say why; and `extra/g_hid.ko`,
  the HID gadget patched to take its descriptor as parameters, while the trackpad app has the
  USB port, without which it says so; and
  `extra/dwindle_kexec.ko`, at every boot of main on Amazon's kernel to boot ours, and for the
  shell's `kexec`.
- The shell's `insmod PATH` takes any path under it.

## `/var/local` (p3)

All of dwindle's state is in `/var/local/dwindle` (created at boot if
missing, mode 0700), plus stock's waveforms. An app in a process of its own runs as a
user of its own (see [ui.md](ui.md)), and has `/var/local/apps/NAME`, mode 0700, as its.

| Path | Written | Use |
|---|---|---|
| `settings` | safe save, mode 0600, a second after a change and before reboot or suspend | every setting ([`settings`](../src/settings/mod.rs)), the SSH password among them as nothing but its Argon2id hash |
| `settings.new` | transiently | the safe save's temporary file |
| `boot.log` | appended and fsynced per line | this boot's log |
| `boot.log.1` | renamed from `boot.log` at boot | the previous boot's log |
| `kernel.log` | appended and fsynced as the kernel logs | this boot's kernel log, up to 4 MiB |
| `kernel.log.1` | renamed from `kernel.log` at boot | the previous boot's kernel log |
| `battery-history` (+ `.new`) | safe save, hourly while awake and before each sleep or shutdown | the battery's level over the last two days, for the status app |
| `random-seed` (+ `.new`) | safe save at boot | entropy credited at the next boot |
| `ssh_host_ed25519_key` (+ `.new`) | safe save, once, if missing or unreadable | the SSH host key |
| `authorized_keys` (+ `.new`) | safe save, mode 0600, when a key is added or removed in Settings or with the shell's `ssh`; or by hand | SSH public keys, read on every login ([`logins`](../src/admin/logins.rs)); lines that aren't a bare key, such as one with options before it, are kept but let nobody in |
| `udc-stall.txt` | by the stall watcher, which is off unless started | USB controller dumps |
| `light`, `power`, `wifi` | never | left over from before the settings file, on a device that had them; nothing reads them, and `clean` removes them |
| `notes/`, `weather.json` | never | left over from before apps had folders of their own, on a device that had them; nothing reads them, and `clean` removes them |
| `/var/local/eink/waveforms/*.wrf.gz` | never (stock's) | stock's copy of the waveform; nothing reads the copy, and `clean` removes it |
| `/var/local/apps/notes/<time>.txt` (+ `.new`) | safe save, a moment after typing | the notes app's notes |
| `/var/local/apps/weather/weather.json` (+ `.new`) | safe save, after each fetch | the weather app's last forecast, to show with no network |
| `/var/local/apps/{minesweeper,2048,sudoku,chess}/NAME.json` (+ `.new`) | safe save, after each move | the game under way; a chess game between two Dwindles isn't saved |
| `/var/local/apps/music/library.sqlite` | SQLite's own, as a scan finds changes and as playlists change | Music's library: the tags of the tracks on the store, which a scan can always make again, and the playlists, which only it has |

Anything else there (`screen.pgm`, `after.pgm`) was put there by hand
through the shell or SFTP.

## Devices (`/dev`, a tmpfs)

Nodes are made from `/sys/dev/{block,char}` at boot and from uevents later
(`/dev/<DEVNAME>`). Used directly: `/dev/fb0` (the panel),
`/dev/input/event0` (power button), `/dev/input/event1` (touchscreen),
`/dev/rtc0`, `/dev/urandom`, `/dev/kmsg` (log), `/dev/mem` (the `udc`
command and the stall watcher: USB controller registers, which they read
and, to clear the NAK bits, write), `/dev/mmcblk0p3` (mounted),
`/dev/root` (remounted), `/dev/mmcblk0p4` and `/dev/loop0` (the user store),
`/dev/ttyGS0` (the serial console), `/dev/hidg0` (the trackpad app), `/dev/dwindle-buffer` (an app's pixels), `/dev/dwindle-kexec` (booting our
kernel, and `kexec`), `/dev/mmcblk0`, read-only (the panel's waveform, from before p1),
`/dev/loop1` to `/dev/loop7` (chroots' images), and `/dev/pts` (devpts, mounted at boot, mode
620, group 5) with `/dev/ptmx` (made from sysfs as the rest are), bound into chroots.

## Kernel interfaces (`/proc`, `/sys`)

Not storage, but the kernel interfaces dwindle writes and reads:

- sysctls under `/proc/sys`: `kernel/panic` (10), `kernel/panic_on_oops`
  (1), `kernel/hotplug` (empty), `kernel/modprobe` (empty), `kernel/hostname` (from `/system/hostname`), read `kernel/random/entropy_avail`.
  With apps, to leave no SysV IPC: `kernel/shmall` (0), `kernel/msgmni` (0), `kernel/sem` (no arrays).
  With IPv6, under `net/ipv6/conf/wlan0`: `accept_ra` and `autoconf` (0 with a fixed IPv6
  address, 1 with SLAAC), and `disable_ipv6` (1 and then 0 again, going back to SLAAC).
- `/proc/meminfo`, `/proc/mounts`, `/proc/<pid>/comm`, `/proc/<pid>/fd` (who has
  a file open on the store), `/proc/self/exe`, `/proc/self/oom_score_adj`,
  `/proc/iomem`, `/proc/interrupts`, `/proc/net/tcp`, `/proc/loadavg`, `/proc/net/if_inet6`
  (IPv6 addresses, where the kernel has IPv6), `/proc/net/ipv6_route` (IPv6 default routes),
  `/proc/cmdline` (passed on to a kexec'd kernel), `/proc/eink/waveform/{source,human_version}`.
- `/sys/class/misc/<name>/dev`, for the node of one of our modules' devices once it's loaded.
- Chroots: `/proc/sys/kernel/osrelease`, written in a chroot's own UTS namespace, and
  `/sys/block/loopN/loop/backing_file`, which loop device has which image.
- Touch: `/sys/devices/platform/imx-i2c.1/i2c-1/1-0024/main_ttsp_core.cyttsp4_i2c_adapter/enable_grip_suppression`,
  written 0 once the touchscreen is open, as the controller otherwise reports a moving finger far
  less often.
- Power: `/sys/power/state`, `/sys/power/wakeup_count`,
  `/sys/class/rtc/rtc0/wakealarm` (`rtc1`, the PMIC's, on the Kindle 4),
  `/sys/class/power_supply/max77696-{battery,charger}`,
  `/sys/class/power_supply/max77696-uic/present`,
  `/sys/devices/system/wario_battery/wario_battery0` (the fuel gauge),
  `/sys/devices/system/wario_hall/wario_hall0/hall_detect` (the lid),
  `/sys/devices/system/cpu/cpu0/cpufreq` (the governor; `scaling_min_freq`
  raised to `cpuinfo_max_freq` for two seconds after a touch),
  `/sys/class/backlight/max77696-bl`,
  `/sys/class/leds/max77696-leds.{0,1}/brightness` and
  `/sys/devices/platform/imx-i2c.0/i2c-0/0-003c/max77696-leds.{0,1}/manual_mode`
  (the power light: 0 is green, 1 is amber). On the Kindle 4,
  `/sys/devices/system/yoshi_battery/yoshi_battery0` (the battery and its gauge) and
  `/sys/devices/platform/fsl-usb2-udc/connected`, there only while a cable is; its kernel
  lights the power light itself.
- Networking: `/sys/class/net/<if>` (`address`, `carrier`,
  `statistics/*`: bytes, packets, errors and drops for the status page), netlink sockets
  (route, generic/nl80211, uevents). On the Kindle 4, `/proc/net/wireless` for the signal.
- USB: `/sys/devices/platform/fsl-usb2-udc/gadget/gadget-lun0/file` (the drive's
  backing file). On the Kindle basic 10th generation, configfs is mounted at
  `/sys/kernel/config`, and the gadget is `usb_gadget/dwindle` there, with the drive's
  backing file at `functions/mass_storage.0/lun.0/file`; `/sys/class/udc` names the
  controller it's bound to.
- Firmware loading: `/sys<devpath>/{loading,data}`.

## `/var/run` (a tmpfs)

| Path | Use |
|---|---|
| `resolv.conf` | the stub resolver, or in recovery the name servers, as above |
| `store/` | where the user store is mounted |
| `cgroup/` | the cgroup hierarchy, freezer and cpuacct, mounted at boot on our kernel, or with no controllers (`name=dwindle`) on the Kindle basic 10th generation's; `chroots/NAME/` for each chroot that's been run |
| `chroots/NAME/` | empty: the mount point for a chroot's image, in its own namespace only |
| `chroots/hostname`, `chroots/localtime` | written as a chroot starts, and bound into it |

## The Kindle basic 10th generation and the Paperwhite 4

Both are on rex, with the same disk. What's said here of the one is of the other too, but for
the end.


Its eMMC is `mmcblk1`, with a GPT, and U-Boot in `mmcblk1boot0`:

| Partition | Name | Contents | dwindle |
|---|---|---|---|
| `mmcblk1p1` | boot | an Android boot image: Amazon's kernel, its initramfs (uncompressed newc cpio) and the device tree | read only, for Amazon's panel driver, out of the initramfs ([`sys/bootimage.rs`](../src/sys/bootimage.rs)) |
| `mmcblk1p2` | wfm | 4 MiB, FAT12: `waveform_to_use/*.wrf.gz` and `images/*.raw.gz` | on our kernel, the waveform's name read from it, and mounted read-only at `/mnt/wfm`, where Amazon's panel driver reads the waveform itself; never written |
| `mmcblk1p3` | keys | Amazon's | untouched |
| `mmcblk1p4`, `p5` | reserved | | untouched |
| `mmcblk1p6` | miscdata | Amazon's | untouched |
| `mmcblk1p7` | snapshot | Lab126's "Falcon", which our kernel doesn't use (`nofalcon`) | untouched |
| `mmcblk1p8` | system | the root filesystem, ext3 | as `mmcblk0p1` on the Paperwhite 3 |
| `mmcblk1p9` | cache | `/var/local`, ext3 | as `mmcblk0p3` |
| `mmcblk1p10` | userdata | the user store: an MBR of its own, with its FAT32 filesystem 8 KiB in | as `mmcblk0p4` |

Nothing before p1 holds the waveform here, but U-Boot, the boot image and the waveform's
partition are left as they are all the same.

On the root besides: `/opt/brcm_4343w/wifi/firmware/fw_bcmdhd_sr.bin` and
`/opt/brcm_4343w/wifi/nvram/nvram_wfo.txt`, the Wi-Fi firmware and its NVRAM, which `bcmdhd`
reads itself by the paths it's given (stock's files, not dwindle's to pass on); and `/mnt/wfm`,
empty, where the waveform's partition is mounted. Amazon's modules are under
`/lib/modules/4.1.15-lab126`: `kernel/drivers/net/wireless/bcmdhd/bcmdhd.ko`,
`kernel/drivers/input/touchscreen/cyttsp5{,_i2c}.ko`, and USB's (see above). Its panel's
driver is loaded by Amazon's initramfs on Amazon's kernel, and by main from the boot image on
ours. On our kernel, these modules come from the binary.

Devices: `/dev/input/event1` (the power button, the PMIC's), `/dev/input/event2`
(touchscreen), `/dev/mmcblk1p1` and `/dev/mmcblk1p2`, read-only, `/dev/mmcblk1p9` (mounted),
and `/dev/mmcblk1p10` and `/dev/loop0` (the user store). `/dev/dwindle-buffer` isn't used, as
both kernels have sealed memfds.

On the Paperwhite 4, the touchscreen's module is
`kernel/drivers/input/touchscreen/gt9xx-ts.ko`, and USB power is read from the MAX14656, at
`/sys/bus/i2c/devices/2-0035/online`.

Kernel interfaces, in place of the Paperwhite 3's:

- Power: `/sys/class/power_supply/bd71827_bat` and `bd71827_ac`,
  `/sys/class/power_supply/imx_usb_charger/online`, `/sys/bus/platform/devices/rex_hall/hall_detect`
  (the lid), `/sys/class/backlight/bl`, and `/sys/class/leds/{green,amber}`.
- Touch: `/sys/bus/i2c/devices/1-0024/enable_grip_suppression`.
- USB: configfs, as above.
- `/proc/device-tree`, written out as a flattened device tree for a kexec into our kernel
  ([`sys/fdt.rs`](../src/sys/fdt.rs)).

## Writes from the shell

`write PATH VALUE` and SFTP write anywhere, as root. `screen dump PATH`
writes a PGM wherever it's told (without `PATH` it goes to stdout, for the other
end of an SSH connection). These aren't fixed paths, but they are
how files like `screen.pgm` end up on `/var/local`.

## Removing the rest

`clean` lists everything on the root and `/var/local` that isn't in this document,
and `clean --delete` removes it, stock and the jailbreak included, clearing the
immutable flag the jailbreak puts on its files. It looks at the root through a bind
mount on `/var/run/clean`, so that it sees the files under `/dev`, `/proc`, `/sys`,
`/var/run` and `/var/local`: of that, only `/dev/console` and `/dev/null` stay, and the
list shows the rest under those same names. It also makes `/var/local` root's,
mode 0755. It leaves stock unable to boot, so it refuses unless `/sbin/init` and
`/sbin/dwindle.recovery` are programs with `/sbin/dwindle.` in them, as the shim and
recovery have: the Kindle 4's stock init is a program too. The list of paths it keeps is
[`KEEP`](../src/admin/clean.rs), which has to follow this document. The main build has it;
recovery doesn't.

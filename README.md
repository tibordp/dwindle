# dwindle

A userland for the Kindle Paperwhite 3 and the Kindle basic 10th generation, written in Rust:
one binary that runs as PID 1 in place of Amazon's software and does the work itself: booting, networking, SSH and a shell,
the E Ink screen and its apps, and power management. Most apps run as the same binary, each
in a process of its own; other software runs only in chroots.
[`docs/architecture.md`](docs/architecture.md) describes how it fits together.

A Kindle running dwindle is called a Dwindle here.

## The devices

dwindle runs on two Kindles, jailbroken, with SSH working in stock:

- **The Kindle Paperwhite 3** (7th generation, Wi-Fi), on Amazon's firmware 5.16.2.1.1. The
  first install refuses unless `/sbin/init` is that firmware's.
- **The Kindle basic 10th generation** (2019), on Amazon's firmware 5.18.1.1.1. Its panel is
  600×800, and the screen is laid out as on the Paperwhite and scaled. Releases and
  `scripts/kindle.sh` don't cover it yet: building and installing for it is by hand, below.

Other Kindles, the 3G models' modem, and other firmware versions aren't supported.
[`docs/architecture.md`](docs/architecture.md) has how the two differ.

## Features

- **Boot:** mounts the filesystems, makes the device nodes, loads the kernel modules and
  serves firmware to the drivers, and keeps a log on flash that survives a hard reset.
- **Kernel:** Amazon's kernel rebuilt from their source, with IPv6 and a few additions, built
  into the main binary for the board it's for. The main build boots into it on every boot by
  kexec, through a module of ours, since Amazon's kernel has no kexec.
- **Networking:** USB networking (CDC ECM, which macOS and Linux support without extra
  drivers) with a DHCP server for the computer on the cable, and Wi-Fi (WPA2-Personal, or open) with a
  built-in supplicant and DHCP client. IPv6 alongside IPv4, by SLAAC or a fixed address, on
  our kernel; IPv4 only on Amazon's.
- **SSH:** public-key logins (and a password, if set), a built-in shell (dwindle's own
  commands, not a Unix shell), and SFTP for the whole filesystem.
- **Screen:** a UI toolkit for the E Ink panel and touchscreen, and a system sheet with a
  swipe down from the top edge: the light, Wi-Fi, Bluetooth where there is any, settings,
  power, and the open apps.
- **Apps:** Sketch, Calculator, Calendar, Notes, Weather, Files, Paper (the printed pages),
  a browser that shows web pages as text and pictures, QR code, Trackpad, Terminal, and a
  Games folder: Snake, Minesweeper, 2048, Sudoku, and Chess for two players, against the
  Dwindle, or against another Dwindle on the same network. On a Kindle with Bluetooth, Music:
  a library by artist, album and song from the tags, a queue with shuffle and repeat, covers,
  and playlists. Most apps run in processes of their own and make their requests of the system
  through a typed API.
- **Bluetooth:** on the Kindle basic 10th generation, pairing and sound to headphones or a
  speaker (A2DP, with an SBC encoder of dwindle's own), for one app at a time.
- **Power:** one controller decides when to dim, when to sleep and when Wi-Fi saves power,
  from the needs services and apps declare. Timers can wake the system from suspend.
- **Settings:** kept in one file, checked against a schema.
- **Files:** the Kindle's user store, used by apps and offered to a computer as a USB drive.
- **Chroots:** other Linux userlands in ext3 or squashfs images, with shells over SSH or in
  the Terminal app.
- **For the network:** a driverless printer (IPP Everywhere and AirPrint), and the screen over
  VNC.

It doesn't read e-books, and has nothing of Amazon's store or services. Nothing on a web page
runs. [`TODO.md`](TODO.md) lists the plans not built yet.

## Risks, and the safeguards

dwindle replaces the system that boots, so a mistake can leave a Kindle that doesn't start.
The safeguards:

- **Stock stays on the disk.** dwindle is installed beside it, and `scripts/kindle.sh
  uninstall` puts stock's `/sbin/init` back, as long as `clean --delete` hasn't removed stock.
- **Booting dwindle lasts one boot.** `/sbin/init` becomes a small shim that boots the slot
  `/etc/dwindle.slot` names, deleting the file first, and otherwise recovery. Whatever goes
  wrong, the next boot is recovery: a panic in dwindle or the kernel reboots, holding the power
  button for very long resets the hardware, and `stay SECS` in the shell sets a timer that
  reboots unless turned off with `stay`.
- **Recovery is replaced only by a recovery that has booted.** A new recovery build boots once
  from a trial slot, and its Replace recovery tile makes it recovery. See
  [`docs/recovery.md`](docs/recovery.md).
- **Below that,** Amazon's own recovery takes an update file on the user store, over USB.
- **The panel's waveform is never written.** It's in the raw area before the first partition
  on the Paperwhite 3, and on a partition of its own on the Kindle basic 10th generation, and
  without it the panel can't show anything.

Installing the shim is the one risky step: a shim that didn't run would leave nothing to
boot. Back up the whole eMMC first, from stock:

```sh
ssh -p 2222 root@KINDLE 'dd if=/dev/mmcblk0 bs=1M' > mmcblk0.img
ssh -p 2222 root@KINDLE 'dd if=/dev/mmcblk0boot0 bs=1M' > mmcblk0boot0.img
ssh -p 2222 root@KINDLE 'dd if=/dev/mmcblk0boot1 bs=1M' > mmcblk0boot1.img
```

`KINDLE` and the port are wherever stock's SSH server answers. On the Kindle basic 10th
generation, the eMMC is `mmcblk1`, so the commands read `mmcblk1`, `mmcblk1boot0` and
`mmcblk1boot1`.

## Installing a release

Download `dwindle-VERSION.tar.gz` from the
releases and unpack it. From a checkout of this repository at the same version, with stock's
SSH server reachable (`KINDLE_HOST` and `KINDLE_PORT` say where; `DWINDLE_PUBKEY` is the key
allowed to log in to dwindle, `~/.ssh/id_ed25519.pub` by default):

```sh
DWINDLE_RELEASE=path/to/dwindle-VERSION scripts/kindle.sh install
scripts/kindle.sh arm
scripts/kindle.sh ssh reboot
```

`install` puts the two builds at `/sbin/dwindle.main` and `/sbin/dwindle.recovery`, keeps
stock's `/sbin/init` as `/sbin/init.orig` and installs the shim in its place, and puts your
public key in `/var/local/dwindle/authorized_keys`, with a first seed for the random number
generator.

Once dwindle is running, a new main build goes in from dwindle's shell: `install` writes the
binary on stdin to the main slot, keeping the running one as `/sbin/dwindle.main.prev`, and
`arm` then `reboot` boots it.

```sh
ssh root@dwindle.local install < dwindle.main
ssh root@dwindle.local arm
ssh root@dwindle.local reboot
```

A Dwindle is `dwindle.local` (or the name in `/system/hostname`) while it's awake, over Wi-Fi
or USB; over USB it's also `192.168.15.244`. `help` in the shell lists its commands.

### On the Kindle basic 10th generation

There's no release for the Kindle basic 10th generation, and `scripts/kindle.sh install`
refuses its stock. Build dwindle for it (see Building, with `DWINDLE_PLATFORM=rex`), then
from stock's shell, with the root remounted
read-write: copy the shim to `/sbin/init`, keeping stock's as `/sbin/init.orig`, the main build
to `/sbin/dwindle.main`, and the recovery build to `/sbin/dwindle.trial`; write `trial` to
`/etc/dwindle.slot` and reboot. That boots the recovery build from the trial slot: log in with
the password on its screen, `dwindle`, and `recovery replace` in its shell (or its Replace
recovery tile) makes it recovery; then `arm` and `reboot` boot main. Once dwindle is running,
`clean` lists stock's files, and `clean --delete` removes them, which frees the root's space:
there's room for main and recovery beside stock, but not for much more.

## Building

You need:

- Rust with the `armv7-unknown-linux-musleabihf` target, and
  [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild) with Zig, to cross-compile.
- Docker, to build the kernel and to run the tests (the code is Linux-only).
- Amazon's source for the Kindle, which the kernel is built from: `modules/README.md` says
  where it comes from and how to check it.

The main build has our kernel built in, so the kernel comes first:

```sh
modules/build-kernel.sh
modules/build.sh
scripts/kindle.sh build
scripts/test.sh
```

Those build for the Paperwhite 3's platform, wario. Our kernel is built for Lab126's platform,
not for one Kindle: for rex, the Kindle basic 10th generation's, the kernel and the module for
Amazon's kernel are built with `PLATFORM=rex`, and dwindle with `DWINDLE_PLATFORM=rex`, in a
target directory of its own:

```sh
PLATFORM=rex modules/build-kernel.sh
PLATFORM=rex modules/build.sh
DWINDLE_PLATFORM=rex CARGO_TARGET_DIR=target/rex cargo zigbuild --release --target armv7-unknown-linux-musleabihf
```

The recovery build and the shim are the same for both.

`scripts/kindle.sh build` builds the main build, the recovery build and the shim;
`scripts/test.sh` tests the main build with our kernel and without it, and the recovery
build. To build without our kernel, use `--no-default-features --features full`.

With your own builds, `scripts/kindle.sh install` builds and installs them, and
`scripts/kindle.sh update` builds the main build, installs it on a running Dwindle, reboots
into it and waits for it to come back. The comment at the top of `scripts/kindle.sh` lists
its other commands, and the environment it takes.

The UI crates build and test on macOS directly, and the simulator shows the screen in a
window:

```sh
cargo test -p dwindle-ui
cargo run -p dwindle-sim
```

[`docs/releasing.md`](docs/releasing.md) has how releases are made.

## Layout

- `src/main.rs`, `src/service.rs`: booting, and the service table.
- `src/sys`: the kernel, kexec into ours, modules, and the boot plumbing.
- `src/net`: interfaces, USB networking, Wi-Fi, mDNS, the stub resolver.
- `src/usb.rs`, `src/store.rs`: USB port modes, and the user store.
- `src/power`: the power controller and the hardware it drives.
- `src/settings`: settings and their schema.
- `src/ui`, `src/apps`: the screen, and the apps that stay in PID 1.
- `src/api.rs`: PID 1's side of the app API.
- `src/admin`: the shell, SSH and SFTP.
- `src/chroots`: chroots, and making and moving their images.
- `src/print`, `src/vnc`: the printer, and the screen over VNC.
- `build.rs`: the commit a build is from, and our kernel and modules, built into the binary.
- `crates/ui`: the UI, independent of the device: drawing, text, and the compositor's core
  ([`docs/ui.md`](docs/ui.md) has the design).
- `crates/api`: the app API.
- `crates/apps`: the apps that run in processes of their own.
- `crates/html`: HTML read into blocks of text, links, pictures and fields, for the browser.
- `crates/term`: the terminal's grid and its widget.
- `crates/ext3`: making an empty ext3 image, for a chroot.
- `crates/sim`: the simulator.
- `crates/shim`: `/sbin/init`, which chooses the slot to boot. `scripts/test-shim.sh` and
  `scripts/test-shim-qemu.sh` run it through its cases.
- `src/board.rs`: everything that differs between the two Kindles.
- `modules/`: building our kernels and modules from Amazon's source.
- `kernel/`: not in git: Amazon's source, and the kernel and modules built from it.
- `scripts/`: building, testing, installing, releasing.
- [`docs/filesystem.md`](docs/filesystem.md): every path dwindle touches, partition by
  partition.
- [`TODO.md`](TODO.md): the plans not built yet.

## Licence

dwindle is free software under the GNU General Public License, version 3 or later: see
[`LICENSE`](LICENSE).

The kernel built into the main build is Linux, under the GPL version 2: Amazon's source with
the patches, configuration and modules in [`modules/`](modules), which are under the GPL
version 2 too. Each release offers the kernel's source beside its binaries. The SDMA firmware
linked into the kernel is NXP's, under
[`modules/wario/firmware/LICENSE.sdma_firmware`](modules/wario/firmware/LICENSE.sdma_firmware); the
icons are Tabler's, under [`crates/ui/assets/icons.LICENSE`](crates/ui/assets/icons.LICENSE);
the Rust crates and fonts built in are under their own licences, which a release lists in
`THIRD-PARTY.md`.

Amazon's software, the panel's waveform and the Wi-Fi firmware stay on the device and aren't
in this repository or its releases: dwindle reads them from the device.

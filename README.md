# dwindle

A replacement userland for Amazon Kindle, written in Rust

<p align="center">
  <img src="site/screenshots/home.png" width="360" alt="A Dwindle's home screen: the time and date over a grid of app icons">
</p>

[`docs/architecture.md`](docs/architecture.md) describes how it fits together.

## The devices

dwindle runs on three Kindles, jailbroken, with SSH working in stock:

- **The Kindle Paperwhite 3** (7th generation, Wi-Fi), on Amazon's firmware 5.16.2.1.1. The
  first install refuses unless `/sbin/init` is that firmware's.
- **The Kindle basic 10th generation** (2019), on Amazon's firmware 5.18.1.1.1. Its panel is
  600×800, and the screen is laid out as on the Paperwhite and scaled. The first install
  refuses unless `/sbin/init` is that firmware's.
- **The Kindle Paperwhite 4** (2018, Wi-Fi), on Amazon's firmware 5.18.1.1.1, with the Goodix
  touchscreen. Some have a Parade touchscreen instead, which dwindle doesn't drive yet. The
  first install refuses unless `/sbin/init` is that firmware's.

Other Kindles, the 3G models' modem, and other firmware versions aren't supported.
[`docs/architecture.md`](docs/architecture.md) has how they differ.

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
  Dwindle, or against another Dwindle on the same network. On a Dwindle with Bluetooth, Music:
  a library by artist, album and song from the tags, a queue with shuffle and repeat, covers,
  and playlists. Most apps run in processes of their own and make their requests of the system
  through a typed API.
- **Bluetooth:** on the Kindle basic 10th generation and the Paperwhite 4, pairing and sound
  to headphones or a speaker (A2DP, with an SBC encoder of dwindle's own), for one app at a
  time.
- **Power:** one controller decides when to dim, when to lock the screen, when to sleep and
  when Wi-Fi saves power, from the needs services and apps declare. The power button locks the
  screen and sleeps, or only locks it, as set; music keeps playing behind the lock screen.
  Timers can wake the system from suspend.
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
  on the Paperwhite 3, and on a partition of its own on the other two, and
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

A release has a main build for each of Lab126's platforms, the SoC and the kernel Amazon
builds for it: `dwindle.main.wario` for the Paperwhite 3, `dwindle.main.rex` for the Kindle
basic 10th generation. `install` finds which the Kindle is from its device tree, and refuses
unless `/sbin/init` is stock's, of the firmware above. It puts the main build for that
platform at `/sbin/dwindle.main` and the recovery build at `/sbin/dwindle.recovery`, keeps
stock's `/sbin/init` as `/sbin/init.orig` and installs the shim in its place, and puts your
public key in `/var/local/dwindle/authorized_keys`, with a first seed for the random number
generator.

Once dwindle is running, a new main build goes in from dwindle's shell: `install` writes the
binary on stdin to the main slot, keeping the running one as `/sbin/dwindle.main.prev`, and
`arm` then `reboot` boots it. The binary is the Dwindle's platform's, `dwindle.main.wario` or
`dwindle.main.rex`; `scripts/kindle.sh update` picks it by itself.

```sh
ssh root@dwindle.local install < dwindle.main.wario
ssh root@dwindle.local arm
ssh root@dwindle.local reboot
```

A Dwindle is `dwindle.local` (or the name in `/system/hostname`) while it's awake, over Wi-Fi
or USB; over USB it's also `192.168.15.244`. `help` in the shell lists its commands. Once
dwindle is running, `clean` lists stock's files, and `clean --delete` removes them, which
frees the root's space: on the Kindle basic 10th generation there's room for main and recovery
beside stock, but not for much more, and on the Paperwhite 4 not for both: `install` stops
with the root full, and `TODO.md` has the way round it.

## Building

You need:

- Rust with the `armv7-unknown-linux-musleabihf` target, and
  [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild) with Zig, to cross-compile.
- Docker, to build the kernel and to run the tests (the code is Linux-only).
- Amazon's source for the Kindles, which the kernels are built from: `modules/README.md` says
  where it comes from and how to check it.

Our kernel is built for each of Lab126's platforms, wario and rex, and the main build for a
platform has that platform's kernel built in, so the kernels come first. `modules/` takes the
platform as `PLATFORM`, wario if it's not given:

```sh
PLATFORM=wario modules/build-kernel.sh
PLATFORM=wario modules/build.sh
PLATFORM=rex modules/build-kernel.sh
PLATFORM=rex modules/build.sh
scripts/kindle.sh build
scripts/test.sh
```

`scripts/kindle.sh build` builds the main build for each platform into `target/<platform>`
(for one alone, set `DWINDLE_PLATFORM`), and the recovery build and the shim, which are the
same for both. `scripts/test.sh` tests the main build with wario's kernel and without our
kernel, and the recovery build; `DWINDLE_PLATFORM=rex` tests it with rex's. To build without
our kernel, use `--no-default-features --features full`.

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
- `src/board`: everything that differs between the Kindles, by platform.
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

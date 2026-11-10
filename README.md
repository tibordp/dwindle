# dwindle

A userland for the Kindle Paperwhite 3, written in Rust: one binary that
runs as PID 1 in place of Amazon's software and does the work itself:
booting, networking, SSH and a shell, the E Ink screen and its apps, and
power management. Most apps run as the same binary, each in its own
process; other software runs only in chroots.
[`docs/architecture.md`](docs/architecture.md) describes how it fits together.

## What it does

- **Boot:** mounts the filesystems, makes the device nodes, loads the
  kernel modules and serves firmware to the drivers, and keeps a log on
  flash that survives a hard reset.
- **Kernel:** Amazon's kernel rebuilt from their source with IPv6. The
  main build kexecs into it on every boot, through a kexec module of ours,
  since Amazon's kernel has no kexec.
- **Networking:** USB networking (CDC ECM, which macOS and Linux support
  without extra drivers) with a DHCP server for the computer on the cable,
  and Wi-Fi (WPA2-Personal) with a built-in supplicant and DHCP client.
  IPv6 alongside IPv4, by SLAAC or a fixed address, on our kernel; IPv4
  only on Amazon's.
- **SSH:** public-key logins (and a password, if set), a built-in shell
  (dwindle's own commands, not a Unix shell), and SFTP for the whole
  filesystem.
- **Screen:** a small UI framework for the E Ink panel and touchscreen;
  apps are confined to processes of their own and ask the system for
  what they need through a typed API.
- **Power:** one controller decides when to dim, when to sleep and when
  Wi-Fi saves power, from what services and apps say they need. Timers
  can wake the system from suspend.
- **Settings:** kept in one file, checked against a schema.
- **Files:** the Kindle's user store, used by apps and offered to a
  computer as a USB drive.
- **Chroots:** other Linux userlands in ext3 or squashfs images, with
  shells over SSH or in the Terminal app.
- **For the network:** a driverless printer (IPP Everywhere and AirPrint),
  and the screen over VNC.
- **A browser** that shows web pages as text and pictures, an article on its own where there
  is one, with links to follow and searches. Nothing on a page runs.

## How it boots

dwindle is installed alongside the stock system. `/sbin/init` on the
Kindle is a small binary of our own ([`crates/shim`](crates/shim)) that
chooses what boots. If `/etc/dwindle.slot` names a slot, it deletes the
file and runs `/sbin/dwindle.NAME`, so arming lasts exactly one boot.
Otherwise, or if that won't run, it runs recovery (see
[`docs/recovery.md`](docs/recovery.md)). The main build then kexecs into
our kernel, which is built into the main build along with every module
dwindle loads; recovery stays on Amazon's. If anything goes wrong, a
reboot gets back to recovery:

- a panic in dwindle, or in the kernel, reboots;
- holding the power button for very long resets the hardware;
- an optional dead-man timer reboots unless disarmed with `stay`.

## Requirements

- A Kindle Paperwhite 3, jailbroken, with SSH working in stock. The
  first install refuses unless `/sbin/init` is the one from firmware
  5.16.2.1.1.
- Rust with [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
  to cross-compile for `armv7-unknown-linux-musleabihf`.
- Docker, for the tests (the code is Linux-only).

## Building and testing

The device binary, and its tests (in Docker):

```sh
cargo zigbuild --release --target armv7-unknown-linux-musleabihf
scripts/test.sh
```

The UI crates build and test on macOS directly, and the simulator shows
the screen in a window:

```sh
cargo test -p dwindle-ui
cargo run -p dwindle-sim
```

## Installing

From stock, over Wi-Fi (`KINDLE_HOST` and `KINDLE_PORT` pick the Kindle;
`DWINDLE_PUBKEY` the key allowed to log in, `~/.ssh/id_ed25519.pub` by
default):

```sh
scripts/kindle.sh install
scripts/kindle.sh arm
scripts/kindle.sh ssh reboot
```

This puts the two builds at `/sbin/dwindle.main` and
`/sbin/dwindle.recovery`, keeps stock's `/sbin/init` as `/sbin/init.orig`
and installs the shim, copies the panel's waveform where
dwindle looks for it, and puts your public key in
`/var/local/dwindle/authorized_keys`. `scripts/kindle.sh uninstall` puts
stock's init back, as long as `clean --delete` hasn't removed stock from
the disk.

Once dwindle is running, update it from its shell: `install` writes the
binary on stdin to the main slot, or the slot given, keeping the running
one as `/sbin/dwindle.main.prev`; `arm` then `reboot` boots it.

```sh
ssh root@192.168.15.244 install < target/armv7-unknown-linux-musleabihf/release/dwindle
ssh root@192.168.15.244 arm
ssh root@192.168.15.244 reboot
```

`192.168.15.244` is the Kindle's address over USB; over Wi-Fi it's
whatever the network assigns. On either, it's also `dwindle.local` (or the
name in `/system/hostname`) while it's awake. `help` in the shell lists
its commands.

`scripts/kindle.sh update` builds, does all three, and waits for dwindle
to come back; `scripts/kindle.sh shell` opens the shell.

## Recovery

Recovery is the same code built without the features listed in
[`docs/recovery.md`](docs/recovery.md), so it needs nothing but its own
binary. `scripts/kindle.sh recovery` builds recovery and boots that build
once from the trial slot, where its `Replace recovery` tile makes the
build recovery; `scripts/test.sh` builds and tests both builds.

## Layout

- `src/main.rs`, `src/service.rs`: booting, and the service table.
- `src/sys`: the kernel and the boot plumbing.
- `src/net`: interfaces, USB networking, Wi-Fi.
- `src/usb.rs`, `src/store.rs`: USB port modes, and the user store.
- `src/power`: the power controller and the hardware it drives.
- `src/settings`: settings and their schema.
- `src/ui`, `src/apps`: the screen, and the apps that stay in PID 1.
- `src/api.rs`: PID 1's side of the app API.
- `src/admin`: the shell, SSH and SFTP.
- `src/print`, `src/vnc`: the printer, and the screen over VNC.
- `crates/ui`: the UI, independent of the device: drawing, text, and the
  compositor's core ([`docs/ui.md`](docs/ui.md) has the design).
- `crates/api`: the app API.
- `crates/apps`: the apps that run in processes of their own.
- `crates/html`: HTML read into blocks of text, links, pictures and fields, for the browser.
- `crates/sim`: the simulator.
- `crates/shim`: `/sbin/init`, which chooses what boots.
  `scripts/test-shim.sh` and `scripts/test-shim-qemu.sh` run it through its cases.
- `shim/`: the init script it replaces.
- `modules/`: building our kernel and modules from Amazon's source.
- `scripts/`: building, testing, installing.
- [`docs/filesystem.md`](docs/filesystem.md): every path dwindle touches,
  partition by partition.
- [`TODO.md`](TODO.md): what isn't built yet.

Amazon's files (the panel waveform, the Wi-Fi firmware) stay on the
device and aren't in this repository.

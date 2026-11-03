# dwindle

A userland for the Kindle Paperwhite 3, written in Rust: one binary that
runs as PID 1 instead of Amazon's software. It never forks or execs.
Everything it does, it does itself: bringing the system up, networking,
SSH and a shell, the E Ink screen and its apps, and power management.

## What it does

- **Boot:** mounts the filesystems, makes the device nodes, loads the
  kernel modules and serves firmware to the drivers, and keeps a log on
  flash that survives a hard reset.
- **Networking:** USB networking (CDC ECM, which macOS and Linux drive
  without drivers) with its own DHCP server for the host on the cable, and
  Wi-Fi as a WPA2-Personal station with its own supplicant and DHCP client.
- **SSH:** public-key logins, a built-in shell (dwindle's own commands,
  not a Unix shell), and SFTP for the whole filesystem.
- **Screen:** a small UI framework for the E Ink panel and touchscreen;
  apps are async tasks.
- **Power:** one controller decides when to dim, when to sleep and when
  Wi-Fi saves power, from what everything else says it needs. Timers can
  wake the system from suspend.
- **Settings:** kept in one file, checked against a schema.

## How it boots, for now

Until dwindle can stand on its own, it is installed next to the stock
system. `/sbin/init` on the Kindle is a small binary of our own
([`crates/shim`](crates/shim)) that chooses what boots. If
`/etc/dwindle.slot` names a slot, it deletes the file and runs
`/sbin/dwindle.NAME`, so arming lasts exactly one boot. Otherwise, or if
that won't run, it runs recovery, the build in
[`docs/recovery.md`](docs/recovery.md).
Whatever goes wrong, getting back to recovery takes a reboot:

- a panic in dwindle, or in the kernel, reboots;
- holding the power button for 3 seconds reboots;
- an optional dead-man timer reboots unless told to stay.

## Requirements

- A Kindle Paperwhite 3, jailbroken, with SSH working in stock. The
  first install refuses unless `/sbin/init` is the one from firmware
  5.16.2.1.1.
- Rust with [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
  to cross-compile for `armv7-unknown-linux-musleabihf`.
- Docker, for the tests (the code is Linux-only).

## Building and testing

The device binary, and its tests (in Docker, since that code is
Linux-only):

```sh
cargo zigbuild --release --target armv7-unknown-linux-musleabihf
scripts/test.sh
```

The UI crates build and test on the Mac directly, and the simulator shows
the screen in a window that behaves like the panel:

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
stock's init back.

Once dwindle is running, it updates itself: `install` takes a new binary
on stdin for the main slot, or for the one it's told (keeping the running
one as `/sbin/dwindle.main.prev`), and `arm` then `reboot` boot it.

```sh
ssh root@192.168.15.244 install < target/armv7-unknown-linux-musleabihf/release/dwindle
ssh root@192.168.15.244 arm
ssh root@192.168.15.244 reboot
```

`192.168.15.244` is the Kindle on the USB cable. Over Wi-Fi it's whatever
address the network gives it. On either, it's also `dwindle.local` (or whatever
`/system/hostname` says) while it's awake. Type `help` in the shell for its
commands.

`scripts/kindle.sh update` does all three with a fresh build and waits
for dwindle to come back; `scripts/kindle.sh shell` opens its shell.

## Recovery

`scripts/kindle.sh recovery` builds the same code without the features in
`docs/recovery.md`: a binary that needs nothing but itself, for when
everything else has gone wrong. Both builds are built and tested every time.

## Layout

- `src/sys`: the kernel and the boot plumbing.
- `src/net`: interfaces, USB networking, Wi-Fi.
- `src/power`: the power controller and the hardware it drives.
- `src/settings`: settings and their schema.
- `src/ui`, `src/apps`: the screen, and the apps on it.
- `src/admin`: the shell, SSH and SFTP.
- `crates/ui`: the UI, independent of the device: drawing, text, and the
  compositor's core ([`docs/ui.md`](docs/ui.md) has the design).
- `crates/sim`: the simulator.
- `crates/shim`: `/sbin/init`, which chooses what boots.
  `scripts/test-shim.sh` and `scripts/test-shim-qemu.sh` run it through its cases.
- `shim/`: the init script it replaces.
- `scripts/`: building, testing, installing.
- [`docs/filesystem.md`](docs/filesystem.md): every path dwindle touches,
  partition by partition.

Amazon's files (the panel waveform, the Wi-Fi firmware) stay on the
device and aren't in this repository.

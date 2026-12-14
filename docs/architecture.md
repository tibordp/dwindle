# How dwindle fits together

dwindle replaces everything Amazon runs on a Kindle Paperwhite 3 or a Kindle basic 10th
generation after the bootloader: the main build boots a kernel of its own, built from Amazon's
source. This is the whole of it, from the bootloader to a finger on the screen: the parts,
each one's responsibilities, and how they talk. For the detail of a part, follow the
links; the other documents go deeper and this one doesn't repeat them:

- [ui.md](ui.md): the compositor, the toolkit and why they're the way they are.
- [filesystem.md](filesystem.md): every path touched, partition by partition.
- [recovery.md](recovery.md): the recovery build and Amazon's code that runs before us.
- [../modules/README.md](../modules/README.md): building our kernel and our modules from Amazon's source.
- [releasing.md](releasing.md): versions, releases and CI.

These describe the parts that exist. Plans not built yet are in [../TODO.md](../TODO.md).

## The machines

Three boards, on two of Lab126's platforms, which [`board`](../src/board/mod.rs) tells apart at
boot: everything that differs between them, from the disk's partitions to the panel's driver,
is a field of [`board::Board`](../src/board/mod.rs), so the code above it is the same.

| | Kindle Paperwhite 3 (2015, wario) | Kindle basic 10th generation (2019, rex) | Kindle Paperwhite 4 (2018, rex) |
|---|---|---|---|
| SoC | i.MX6 SoloLite: one Cortex-A9, 396 to 996 MHz | i.MX6SLL: one Cortex-A9, up to 996 MHz | the same |
| RAM | 512 MiB | 512 MiB | 512 MiB |
| Panel | 1072×1448, 300 ppi, behind an EPDC | 600×800, 167 ppi, behind the same EPDC family; the toolkit lays out at 1072 wide and scales ([ui.md](ui.md)) | 1072×1448, 300 ppi, as the Paperwhite 3's, behind the Kindle basic 10th generation's EPDC |
| Touch | Cypress TrueTouch Gen4, protocol B | Cypress Gen5 (Parade), protocol A | Goodix GT9xx, protocol B |
| Frontlight | the PMIC's | TI TPS61160 | TI LM3695 |
| PMIC | MAX77696: battery, charger, RTC, lights | ROHM BD71827: battery, charger, RTC; the lights are LED classes | the same |
| Wi-Fi | ath6kl | Broadcom 4343W (`bcmdhd`) | the same |
| Amazon's kernel | 3.0.35, with ATAGs | 4.1.15, with a device tree, in an Android boot image on p1 | the same, but a build of its own |
| Our kernel | `3.0.35-dwindle` | `4.1.15-dwindle` | the same kernel |
| eMMC | `mmcblk0`, MBR | `mmcblk1`, GPT | the same |

A fourth board, the Kindle 4 (2011, yoshi: an i.MX508 with 256 MiB, a 600×800 panel and
buttons instead of a touchscreen), boots the main build without our kernel, on Amazon's
2.6.31. Its buttons drive the interface, it reads its battery and sleeps, and it joins
Wi-Fi through Atheros's own AR6003 driver, over wireless extensions: what's left is in TODO.md.
Main kexecs at boot into our kernel for it, Amazon's 2.6.31 with wario's config additions
and patches, and what 2.6.31 lacks that dwindle and chroots use: `setns` and `/proc/PID/ns`,
`CLOCK_BOOTTIME`, `/sys/power/wakeup_count`, `prlimit64` and `recvmmsg`
([modules/README.md](../modules/README.md)).
`scripts/kindle.sh` builds and installs it like the others, recovery included.

All three in the table have a frontlight and a USB port, used as a device. Every rex Kindle's device tree
is compatible with `amzn,imx6sll-rex`, and the Paperwhite 4's is told by a node for its
frontlight, a TI LM3695. U-Boot boots Amazon's kernel,
signed on rex, so our kernel only ever comes by kexec. Amazon's 3.0 has
no devtmpfs and no `getrandom`, loads firmware through userspace, and loads only modules built
from Amazon's source. The main build replaces Amazon's kernel with ours at boot (see Booting),
built for the platform it's for (`DWINDLE_PLATFORM`, [../modules/README.md](../modules/README.md)).

Three things about this hardware shape everything:

- **The panel is slow and keeps its picture without power.** A refresh takes 190 to 650
  ms, can flash, leaves ghosts and costs energy, and a picture stays up through a suspend.
  So refreshing is a decision made centrally, nothing redraws by itself, and an app can go
  on being useful while the system sleeps.
- **A battery that lasts weeks comes from sleeping.** Almost all the time is meant to be
  spent suspended to RAM, so nothing may keep the system up without saying so, and timers
  have to be able to wake it.
- **There's no safety net but a reboot.** With no serial port soldered on, the way back
  from anything has to work with no help from the broken part.

## The whole thing on one page

```
 U-Boot → kernel + Amazon's initramfs (waveform, partition check) → /sbin/init (the shim)
                                                                         │ one exec
                                 ┌───────────────────────────────────────┘
                                 ▼
 ┌─ PID 1: /sbin/dwindle.main or dwindle.recovery ──────────────────────────────────────┐
 │                                                                                      │
 │  boot()         mounts, sysctls, device nodes, log, entropy, settings, power         │
 │                                                                                      │
 │  service table  reaper  links  usb  usb-mode  console  dhcp  ssh  wifi  wifi-leases  │
 │                 mdns-usb  mdns-wifi  sntp  print  vnc  battery  panel                │
 │                 powerbutton  ui  resolver                                            │
 │                                                                                      │
 │  power          the one place that decides sleep, the light, Wi-Fi power saving      │
 │  settings       dconf-style paths, checked against a schema, in one file             │
 │  changes        "something you might show has changed", to whoever's listening       │
 │                                                                                      │
 │  ui thread      compositor + host ──► panel thread ──► /dev/fb0                      │
 │     ▲     │                                                                          │
 │     │     ├── trees here: launcher, status, settings, trackpad, sheet, keyboard…     │
 │     │     └── relay per app elsewhere ──────────┐                                    │
 │  touch thread                                   │                                    │
 │                                                 │                                    │
 │  api: one Connection per app ◄───────────────┐  │                                    │
 └──────────────────────────────────────────────┼──┼────────────────────────────────────┘
                                 API socket     │  │  UI socket + a shared screenful
                                                ▼  ▼
                          ┌─ dwindle app NAME …  (uid 10000+, its own folder) ─┐
                          │   the same tree loop, dwindle-api's client         │
                          │   sketch calculator widgets calendar notes weather │
                          │   files paper qr browser snake minesweeper 2048    │
                          │   sudoku chess terminal                            │
                          └────────────────────────────────────────────────────┘
```

One binary is all of this. Outside chroots, it never runs anything but itself: an app is the same file
started again, as `/proc/self/exe app NAME …`, and there's no shell, no libc userland and
nothing of Amazon's above the kernel at runtime, other than the modules and firmware it
loads.

## Principles

These are the decisions the rest follows from. Change one knowingly.

- **Everything is declared in one place.** The services are the table in `main.rs`, the
  apps are the table in `apps/mod.rs`, and the settings are the table in `settings/keys.rs`.
  Ordering, retries, sleep behaviour, permissions and defaults live in those tables, not
  scattered through the code they describe.
- **Decisions are pure and the hardware is behind a trait.** The power controller's `Core`
  and the UI's `Compositor` take time as an argument and touch nothing, so they run on a
  fake clock in tests. Threads, devices and syscalls are a thin layer around them.
- **Resources last as long as a value.** A hold, a timer, a call, a listening service, a
  borrowed USB port: each ends when something's dropped. Nothing has to remember to clean
  up, and a dead process can't leave anything behind.
- **Needs, not instructions.** Services and apps state needs (stay awake, keep the
  light on, this region changed in this way). One place adds them up and decides.
- **A change goes out as a notice, and you look again.** A notice says what kind of
  thing changed, not how, so nobody can miss a step by falling behind.
- **Build time decides the features.** Recovery is the same source without some Cargo
  features, not a runtime mode, so code that takes something for granted doesn't compile.
- **Getting back takes only a reboot.** Booting a slot lasts one boot, so whatever goes
  wrong, the next boot is recovery unless something deliberately said otherwise.

## Booting

On the Paperwhite 3:

```
 U-Boot (mmcblk0boot0)
   └─ kernel at 0x41000, initramfs linked in
        └─ recovery-util (Amazon's): loads the waveform and the panel's modules from the raw
           area before p1, checks the partition table, looks for update*.bin on p4
             └─ kinit mounts p1 read-only, runs /sbin/init
                  └─ the shim (crates/shim)
                       ├─ /etc/dwindle.slot names a slot: delete the file, sync, exec it
                       │    └─ main, on Amazon's kernel: kexec into ours, built into main,
                       │       before anything's loaded, with init= the same slot
                       │         └─ our kernel mounts p1 itself, runs the slot as PID 1
                       └─ otherwise, or if that won't run: exec /sbin/dwindle.recovery
```

**Our kernel**, on the Paperwhite 3, is Amazon's, built from their tarball with IPv6, cgroups v1 (the freezer and CPU
accounting), `setns` for mount namespaces, UTS namespaces whose kernel release can be set,
a standard `/proc/meminfo` with `MemAvailable`, `getrandom()`, an entropy estimate that
reading doesn't spend, and a few fixes to Amazon's code (`modules/wario/kernel.config` and
`modules/wario/patches/series`), and no initramfs. Its release is `3.0.35-dwindle`, and every module
it loads is built with it, Wi-Fi's and the panel's included: none of Amazon's, which it would
refuse. Only the drivers dwindle loads are built as modules, with TUN and FUSE built in and none
of the drivers for other Kindles on the board, and the only firmware built in is NXP's for the SDMA
controller, from linux-firmware (`modules/wario/firmware/WHENCE`). The kernel and its modules are
built into main (the `kernel` feature), and so are ours for Amazon's kernel: on our kernel,
modules come from the binary and nowhere else, and on another build of ours, none load, as
each kernel build has an ID, in its `uname -v`, and main knows only its own. Our kernel is
booted from Amazon's through our `dwindle_kexec` module (see [modules/README.md](../modules/README.md)).
Main does that first, unless it's on its own kernel already, or this boot came from a kexec
already (`init=` on the command line). Should it stay on Amazon's kernel, it carries on there
with Amazon's modules from the root, and `status` and the status page say why.
Recovery never does: it stays on Amazon's kernel, with IPv4 only. Should ours not come up, the
next boot goes through U-Boot and the shim into recovery, as when a slot dies.

U-Boot, Amazon's kernel and its initramfs are Amazon's and stay untouched, along with
everything on the disk before p1, without which the panel can't show anything. The boot chain's detail is in
[recovery.md](recovery.md).

**On the Kindle basic 10th generation** the chain is the same from U-Boot, in
`mmcblk1boot0`, to the shim, with Amazon's kernel, its initramfs and the device tree in an
Android boot image on p1, the waveform on a partition of its own, p2, and the root on p8. Our kernel is
Amazon's 4.1.15 with IPv6, TUN, configfs gadgets and FAT `fallocate`
(`modules/rex/kernel.config` and `modules/rex/patches/series`), released as
`4.1.15-dwindle`, and kexec writes it a device tree from the running kernel's, with the eMMC
handed to the kernel's own SD/MMC driver and Lab126's Falcon code switched off (`nofalcon`).

**On the Paperwhite 4** the chain and the disk are the Kindle basic 10th generation's. Amazon
builds it a kernel of its own, with its frontlight and USB detector, and its panel module is a
build of its own too, which needs four symbols Amazon's source leaves out. Our one rex kernel
has both Kindles' drivers, and those four symbols, as the Paperwhite 4's kernel has them
(`modules/rex/patches/0009-paperwhite-4-panel-symbols.patch`); see
[../modules/README.md](../modules/README.md). The Paperwhite 4's kernel also takes the panel's pixel clock
from PLL3 at 320 MHz, where Amazon's source takes PLL5 at 200 MHz, from which the 80 MHz its
panel asks for can't be divided; ours is told the same in the device tree kexec writes it, as
`assigned-clocks` on the EPDC's node (`Panel::pixel_clock`).
Amazon's panel driver can't be built from their source, so main loads it into our kernel from
the boot image's initramfs, with its version checks waived. Our kernel has neither the cgroup
freezer nor CPU accounting, as each changes structures that driver reaches, so chroots there
have a cgroup hierarchy with no controllers (see Chroots). The detail is in
[../modules/README.md](../modules/README.md).

**The shim** is the only part that can't be fixed in place, so it's `no_std`, depends only
on libc, and is short enough to read in one sitting. Deleting the slot file before running
the slot is the whole trick: a build that dies on the way up leads to recovery at the next
reboot, not back to itself. There's nothing below recovery: if that won't run, PID 1 ends
and the kernel reboots.

**Arming** is writing the slot file, which `sys::arm` does on a briefly writable root.
Reboot and Power off on the screen arm first, as does `scripts/kindle.sh update`. A panic, a
plain `reboot` from the shell, a hardware reset and the screen's reboot to recovery don't, and
so come up in recovery.

**`main`** decides this process's role before anything else. Started as `app` or
`app-check`, it's an app, and as `chroot-helper`, it sets up a process in a chroot; neither
returns. Otherwise it insists on being PID 1, sets a panic hook that logs and reboots, and
starts the dead-man timer if started with `--deadman`, which the shim never does (`stay SECS`
in the shell sets one). `boot()` then
does, in this order, the setup everything else assumes:

1. Mounts `/proc`, `/sys` and a tmpfs on `/dev`.
2. Sets `kernel/panic` to 10 s and `panic_on_oops`, so a crash reboots rather than hangs, and
   empties `kernel/hotplug` and `kernel/modprobe`, so that modules are only ever ours to load.
3. Makes device nodes from sysfs. Only `null`, `zero`, `random` and `urandom` are for
   everyone; the rest are root's.
4. Attaches the log to `/dev/kmsg`.
5. On main, on Amazon's kernel, boots ours by kexec, which starts this list again on that
   kernel (see above).
6. Mounts p3 on `/var/local` (`persistence`): rotates the log, credits the saved entropy
   seed, since crypto would otherwise wait minutes on this kernel, and loads the settings.
7. Mounts a tmpfs on `/var/run` for `resolv.conf`, sets up the mounts chroots need (cgroups and
   devpts, with `chroots`), and starts the uevent thread, which makes
   nodes for hotplugged devices and answers firmware requests. On this kernel, a request
   nobody answers stalls its driver for 60 s.
8. Starts the power controller, which everything after this might hold or set timers on.

Then it builds a tokio runtime with two workers, connects the API for apps in this process,
starts the service table, and the main thread parks for good.

## Source map

```
 crates/shim          /sbin/init; libc only
 crates/ui            dwindle-ui: drawing, text, widgets, runtime, compositor core; runs on a Mac
 crates/sim           a Mac window that behaves like the panel; depends only on dwindle-ui
 crates/api           dwindle-api: apps' requests of the system, the wire format, HTTPS, rasters
 crates/apps          dwindle-apps: the apps in processes of their own
 crates/ext3          dwindle-ext3: makes an empty ext3 filesystem, for chroot create; std only
 crates/term          dwindle-term: a terminal's state from a program's output, its keys, and its grid widget
 crates/html          dwindle-html: HTML read into blocks of styled, linked text, with CSS's display and an article found; knows nothing of the screen
 .  (src/)            dwindle: PID 1 and the binary

 dwindle ──► dwindle-apps ──► dwindle-api
    │              ├────────► dwindle-html
    │              ├────────► dwindle-term ──► dwindle-ui
    │              └────────► dwindle-ui
    ├────────────────────────► dwindle-api
    ├────────────────────────► dwindle-ext3
    └────────────────────────► dwindle-ui
```

The dependency arrows do real work. `dwindle-apps` can't depend on `dwindle`, so an app
there can't name anything of PID 1's. It wouldn't work if it could: PID 1's statics are
empty in another process.

| In `src/` | |
|---|---|
| `main.rs` | this process's role, `boot()`, the service table |
| `board/` | the device: one description per board, by platform, of its partitions, panel driver, input devices, PMIC paths and modules, recognised at boot |
| `service.rs` | running the table: retries, dependencies, stopping, the way down |
| `sys/` | syscall wrappers, device nodes, uevents and firmware, entropy, the log, the clock, input devices, processes, the ways out |
| `power/` | `core` decides, `controller` carries it out, `hw` is the hardware, `history` the battery's past |
| `settings/` | the store, the schema in `keys`, watching |
| `changes.rs` | the notices |
| `store.rs`, `usb.rs`, `usb/` | the user store, and the USB port's mode |
| `net/` | interfaces, DHCP both ways, Wi-Fi with its own WPA2 and open networks, mDNS, SNTP, the resolver and its stub |
| `bluetooth/` | the Bluetooth controller brought up and given to the kernel as `hci0` |
| `admin/` | SSH and who may log in, the shell, its line editor and the terminals it runs on, SFTP, the serial console |
| `print/`, `vnc/` | a network printer and a VNC server (main build) |
| `ui/` | the host around the compositor, the panel, touch, and `child`: apps in processes |
| `api.rs` | PID 1's side of `dwindle-api` |
| `chroots/` | chroots, and `helper`: the code a new process runs to go into one |
| `apps/` | the table of apps, and those that stay in PID 1 |

## Builds

`Cargo.toml`'s default features, `full` and `kernel`, make the main build;
`--no-default-features` makes recovery, and `--no-default-features --features full` the main
build without our kernel. `full` is `base` and `touch`, and the Kindle 4, which has no
touchscreen, is built with `base` and `kernel`. `scripts/test.sh` tests
all three, `scripts/kindle.sh build` builds main and recovery, and the build fails if the recovery binary mentions `/var/local`,
`authorized_keys` or our kernel's release.

| Feature | Brings | Recovery instead |
|---|---|---|
| `persistence` | everything on `/var/local` | settings in memory at their defaults, a host key and a password made each boot, the password on the panel |
| `apps` | launcher, every other app, processes, the API, printing, VNC, HTTPS, the store | a home page, Status, Settings and Wi-Fi, all in PID 1 |
| `sleep` | suspending | it never sleeps |
| `timezones` | the tz database | UTC |
| `chroots` | chroots, which need our kernel | none |
| `kexec` | the shell's `kexec`, through our module | no `kexec` |
| `kernel` | our kernel and modules built into the binary, and booted into at boot | Amazon's kernel, with modules from the root |
| `resolver` | a stub resolver, which asks `.local` names over mDNS | `resolv.conf` names the name servers themselves |
| `bluetooth` | the shell's `bluetooth`, on a board with a controller | no Bluetooth |
| `touch` | the apps that need a touchscreen: Trackpad | none |

Release builds are `armv7-unknown-linux-musleabihf`, static, with `panic = "abort"`, fat LTO
and one codegen unit: the main binary is about 15.6 MB with our kernel and modules in it,
recovery 5.9 MB, the shim under 6 KB.

## Services

`service.rs` runs one table, from `main.rs`:

| Kind | Runs as | Stops? | For |
|---|---|---|---|
| `task` | future on the runtime | yes, by dropping | network servers |
| `keyed` | future, while a key function says something | restarted whenever the key changes | services that depend on a setting or a state |
| `thread` | a thread | no | blocking work: the radio, the screen, input |
| `once` | a thread, to the end | no | bringing something up, with others `after` it |

A service returning an error is run again after 1 s, doubling to 60 s, and starting over
once it's run for that long. `no_retry` opts out. `after` orders them: USB comes first among
the services that load modules, as it's the way back in if the rest fails.

**`keyed` is the pattern most services use.** Each has a key function, looked at again on
every `changes` notice. While it returns `Some(k)` the future runs with `k`; when `k`
changes it's dropped and started afresh; `None` means idle. So `print` is
`settings::get(PRINT_ENABLED).then(hostname)`, and renaming the device or turning printing
off needs no code in the printer: dropping the future closes the socket and withdraws
the mDNS advertisement along with everything else it held.

**Going down** has two speeds. `service::shutdown` is the orderly way: each `on_stop` hook,
last in the table first, for up to 5 s each, then every child is killed, settings are saved
and the kernel log kept, then reboot or power off. Panics and the dead-man timer call
`control::bail` directly, which trusts less.

`services` and `services stop NAME` in the shell show and drive all this.

## Threads in PID 1

| Thread | Does |
|---|---|
| main | parks, having built the runtime |
| 2 tokio workers | every `task` and `keyed` service, every tree in this process, relays, API connections |
| `ui` | owns the compositor and the host's state |
| `panel` | writes the framebuffer and sends updates, which can block |
| `touch`, `powerbutton` | read input devices |
| `power` | the controller |
| `settings` | the safe save, a second after a change |
| `uevent`, `links` | kernel events |
| `wifi` | owns the radio |
| `reaper` | `waitpid`, passing on children's exit statuses |
| `deadman` | looks at the dead-man deadline twice a second |
| `app-stderr` | one for each app in a process, turning its stderr into log lines |

The panel, the radio and the power controller each belong to one thread, and everyone else
sends it messages. The compositor and the power controller take `std::sync::mpsc` messages and
have no async in them, and trees and services reach them through small async wrappers with a
oneshot for the answer.

## Power

The rule is that exactly one thread decides. Everything else states its needs.

```
 holds, timers, touches, button, front app, settings ──► Controller ──► Core::plan(now) ──► Plan
                                                            ▲                                │
                                                            └── loops, sleeping until plan.next
 Plan: light level · low latency · fast CPU · suspend now, with this alarm · when to look again
 Core: in use (Full) · locked (Locked) · quietly awake for a timer (Dark)
```

Awake, the system steps down as it's left alone: the light dims, then the screen locks, then
the system sleeps. Locked, the light's off, the screen shows the lock screen and takes no
touches, and everything else runs on: only the power button brings the screen back. Every way
into a sleep goes through the lock, if only for a moment.

| | Stops | Of an app's, counts |
|---|---|---|
| `light` | dimming, the idle lock, the idle sleep | only while it's in front |
| `screen` | the idle lock, the idle sleep | only while it's in front |
| `awake` | the idle sleep | only while it's in front |
| `keep_running` | every sleep: the button locks instead, and the system sleeps once it's let go | wherever it is |
| `low_latency`, `fast_cpu` | nothing: Wi-Fi power saving off, the CPU fast | wherever it is |

- **A hold** asks for some of these for as long as the value lives. `at_most` is a backstop
  for one that could leak, and `no_limit` takes a limit off again. An app's are taken through
  the API, for it, and the controller is told which app is in front: an app out of sight
  doesn't keep the light on or the system up for the screen. SSH holds the system `awake` per
  connection, with `low_latency` while someone types. VNC holds the `screen` with
  `low_latency` per client, as a locked screen would keep its user out. A print job holds it
  `awake` up to a limit. `install`, `clean --delete`, the chroot jobs and Files' copying keep
  it running while they write, and Music while a track plays; the sound output keeps the CPU
  fast while it streams. In a quiet wake none of `awake`, `screen` or `light` count: only a
  timer's `Wake` and `keep_running` keep it up, as a session whose link went with the sleep
  would otherwise keep every quiet wake up.
- **The power button** locks the screen. With `/power/button` at `sleep`, as it is by
  default, it sleeps the system too, at once, despite `awake`, `screen` and `light`, or as soon
  as nothing keeps it running. At `lock`, the system runs on, and sleeps once left alone as
  long as `/power/sleep` says, counted from the lock. Pressed while locked or asleep, it brings
  the screen back, and calls off a sleep that was waiting. The power menu's Lock screen and the
  shell's `lock` lock it too.
- **A timer** runs on `CLOCK_BOOTTIME`, so suspended time counts, and setting the clock
  doesn't disturb it. A lazy one fires at the next wake. A waking one sets the RTC, with
  `within(slack)` letting several share a wake. It hands its owner a `Wake`, a hold already
  in place before the owner runs, which keeps the system up until it's dropped, or for a
  minute: nobody's looking at a quiet wake, and an owner that's stuck mustn't keep it up
  for good. A timer whose work takes longer says so with `at_most`, or `no_limit`, and
  `Wake::into_hold` gives the hold itself to do the same with. `every` ticks, with the
  next tick set before the last is handed over, so a waking one's alarm is never unset.
- **Everything said is heard before anything's decided,** and once more just before
  suspending: getting ready takes a second or more, and a hold taken, a timer set, the
  button pressed again or a touch in that time is acted on rather than slept through. If
  the sleep's off, everything put away for it comes back.
- **Asking to sleep is answered**: `power::sleep` and `may_sleep` say why not, something
  that keeps the system running or a build that doesn't sleep, and the shell's `suspend` then
  says the same.
- **The screen is told it's locked** only when the system stays up locked: a lock that's the
  way into a sleep at once leaves the sleep screen to the sleep's steps. It's told it's
  unlocked before the wake steps, so either way the panel changes once. The app in front is
  told it's covered while the screen's locked. An app that paints its own picture for a sleep
  (`Asleep::Repaint`) is told `Phase::Sleeping` for the lock too, and its picture is what the
  lock shows, through a sleep from the lock as well; it can keep that picture current with
  `show_asleep`. For any other, the lock screen shows: the sleep screen with a lock in place of
  the moon, and nothing on it that could go out of date.
- **A step** runs before a user-visible sleep and after the full wake that follows, each on
  its own thread with a 10 s limit. There are four, set by `on_sleep` in the table: the
  USB port, Wi-Fi, the battery's history and the screen. They sleep from the last in the
  table to the first, and wake in reverse. A step can also act right before every suspend
  and right after it (`suspending` and `resumed`), quiet wakes' included: Wi-Fi does, on a
  board whose driver doesn't keep the chip through a suspend (the Kindle basic 10th
  generation's `bcmdhd`, and the Kindle 4's `ar6003`, which cuts the chip's power) and with
  Wi-Fi on. It leaves the network and unloads the driver
  before each suspend, and the radio starts afresh after, so quiet wakes reconnect as they
  do on the Paperwhite 3, whose driver keeps its interface and reconnects by itself.
- **The policy**: by default the light dims to a quarter after 5 minutes idle, and the screen
  locks and the system sleeps after 10. On USB power the screen still locks then, but the
  system doesn't sleep, as sleeping drops the link. `/power/*` sets these, and what the power
  button does.

### A sleep and two kinds of wake

```
 idle long enough, or the button, nothing kept running
   │
   ├─ steps sleep:  screen: Phase::Sleeping to the app in front
   │                         Asleep::Repaint → up to 500 ms to paint the sleeping picture
   │                         Asleep::Screen  → the sleep screen, full refresh
   │                         clean up rough regions, wait for the panel, hold it
   │                battery: record the level, and when it fell asleep
   │                usb:     on USB power, take the gadget off the port
   ├─ flush settings, steps suspending (wifi: on a board whose driver loses the chip,
   │  unload it), the wakeup_count handshake, set the RTC alarm, write "mem"
   │
   ▼ suspended
   │
   ├─ steps resumed after every suspend (wifi: load the driver again, start the radio)
   │
   ├─ the power button ── full wake ── steps wake (usb, battery, screen)
   │                                   screen: Phase::Waking, one full refresh
   │
   └─ the alarm ── quiet wake (Awake::Dark): no wake steps, the light stays off, the panel held
                     due timers fire, lazy ones too, each waking one with its hold
                     an app can get something on the panel with system::show_asleep
                     back to sleep once nothing but a timer's wake or keep_running
                     holds it, at least 1 s after waking;
                     a wake's own hold lets go after a minute unless its timer says otherwise
                     the power button turns this into a full wake
```

The `wakeup_count` handshake stops an event arriving just before suspend being slept
through: writing the count back fails, and it tries again in 5 s, with the screen
left as it is for the sleep unless the button's pressed or a hold taken meanwhile, which
calls it off. Reading the count waits for as long as a wakeup event is in progress, so
it's read on a thread of its own and given 2 s. The Kindle 4's 2.6.31 has no count, which
came in 2.6.37, so there an event in between is slept through until the next one.

This is how Calendar's date moves at midnight with the screen untouched and no one there.
It sets a waking timer, wakes quietly, repaints into its buffer, calls `show_asleep`, which
releases the panel for one full refresh and holds it again, then drops its `Wake`.

**A battery at its last** powers it off. The kernel sends `BATTERY=critical` at 3.2 V, or on the
PMIC's own critical signal, once and only off the charger, after waiting out a dip, and the uevent
thread takes it to the power controller. With external power there anyway it stays on, as the
gauge may be wrong; otherwise it goes down as for a power off, with an empty battery and nothing
else on the screen, which stays there. It isn't armed, so the next boot is recovery: a battery
that only reads empty can't keep main from coming up forever. Recovery does the same. Plugging a
charger into a Kindle that's off turns it on, so that's into recovery too. Asleep, nothing sees
it: the PMIC's battery interrupts don't wake the system, as Wario's board leaves its charger
device's wakeup off. On Amazon's kernel, turning that on has their driver sleep with a lock
held (`BUG: scheduling while atomic` at every suspend); ours has that fixed, but nothing turns
it on yet. So a Kindle asleep sleeps until the PMIC cuts the power.

## Notices and settings

**`changes`** is one tokio broadcast channel of a small enum: `Supply`, `Lid`, `Light`,
`Link`, `Usb`, `Store`, `Services`, `Printed`, `Wifi`, `Settings` and the like. Whoever
shows or depends on something subscribes and looks again. A receiver that falls behind gets
`Lagged`, which means look at everything. Keyed services and apps both run off it, and an app
in a process of its own gets the same notices through `dwindle:changes`.

An app subscribes *before* reading the state it shows, as a change between reading and listening
would otherwise go unseen until the next look.

**Settings** are dconf-style paths in one keyfile, `/var/local/dwindle/settings`. Read once
at boot; from then on memory is the truth.

- Each key in `settings/keys.rs` has a type, a default and a description. Things that come in
  numbers are templates, as `/wifi/networks/*/pmk`.
- Only keys that were set get written, so a new default reaches everyone who didn't change it. A
  value or key this build can't read gets a warning and stays in the file, for the build
  that wrote it.
- `write` changes several keys as one, so nobody sees half of it. `watch` calls back for a
  directory, and every change also goes out as `Change::Settings`.
- Saving is a temporary file and a rename a second after a change, and before a suspend or
  reboot. The file is mode 0600, and keys like Wi-Fi's are marked secret.

## The screen

Most of this is [ui.md](ui.md). The shape of it:

```
 dwindle-ui                                       src/ui
 ───────────────────────                          ──────────────────────────
 widgets, layout, text                            Host: the ui thread's state
 Ui (runtime): one tree,                          ├─ Compositor<Epdc>
   frames compared, damage                        ├─ apps: Slot per app, front, back stack
 Compositor: layers, commit,                      ├─ keyboard, sheet, power menu, sleep screen
   waveforms, ghost counting ◄──────────────────  ├─ chooser, clipboard, fingers
 keyboard, gesture                                └─ panel thread, Mirror (for VNC)
```

**`dwindle-ui` knows nothing of the device**, and the simulator runs it on a Mac. The device
provides `Panel`, which is the framebuffer and a place to send updates, and input.

**A tree** is a component tree running in `ui_task`: one loop that takes input, ticks
timers and tasks, paints the whole frame, compares it with the last and presents the
difference. It's the same loop everywhere, generic over a `Link` trait for the other
side: `Here` copies pixels into a layer and sends the host a message, `ToHost` writes to a
shared buffer and sends one over a socket. The keyboard, the sheet, the power menu, the
chooser and every app are all trees, so only their z-order and routing are special.

**The compositor deals in layers and damage, never widgets.** Layers are opaque rectangles
with a z-order. Presenting records a change and sends nothing; the host handles everything
waiting, and then a single `commit` works out the fewest updates that cover it, with the
strongest kind taking overlaps. The kinds become waveforms: Content is GL16, Feedback DU,
Motion A2, Full GC16. Fast updates are remembered as rough and cleaned up at quality once
they've been left alone for 400 ms, and up to 1.6 s more while a finger is down; Feedback that
was black and white already needs none. A tile with 24 quality updates flashes next time. A change
that depends on a layer still painting (a new app, the keyboard) waits at most a second, so
that everything goes out as one refresh and a stuck app can't freeze the screen.

| z | Layer |
|---|---|
| 0 | apps, one visible; the page for one that stopped |
| 50 | the on-screen keyboard |
| 60 | the system sheet, the power menu |
| 70 | the chooser |
| 100 | the sleep screen |
| 200 | the message on the way down, which nothing gets past |

### A touch, from finger to panel

```
 touch thread      cyttsp4 → corrected contacts; power::activity(); Msg::Touch
   │
 ui thread         top-edge check (a swipe down from the top opens the sheet, anything else
   │               there is held until the finger stays put or lifts); the layer under the finger;
   │               Input::Touch
   ├── in PID 1 ───────────────┐
   └── elsewhere: relay ─ socket ─ reader task ─┐
                               ▼                ▼
 tree's task       Ui::touch → update → view → reconcile → paint → compare → damage
                               │                │
                               │ Here           │ ToHost: write to the shared buffer,
                               │                │ FromApp::Present; hear copies it to the
                               │                │ layer, sends Msg::Present, then Taken
                               ▼                ▼
 ui thread         Msg::Present → all else waiting → commit → Panel::update
   │
 panel thread      write the framebuffer → group by waveform → an update ioctl per rectangle
```

The CPU is held at full speed for 2 s after a touch, because the governor is slow to notice a
burst and the answer to a touch is exactly that. Between touches, an app doesn't run unless it
has a timer or a notice.

### A tree's phases

`Phase` goes down the whole tree: `Shown`, `Hidden`, `Sleeping`, `Waking`, `Covered` and
`Uncovered`. An app's table entry says what happens around them:

- **`Hidden`**: `Keep` goes on running behind others without painting. `Stop` is gone, with all
  its state, and starts afresh next time. Most apps stop. A fresh start took about 100 ms when
  it was measured, with Sketch.
- **`Asleep`**: `Repaint` paints the picture that stays up during sleep, and `Screen` gets the
  sleep screen.

## Apps

Everything on screen is in the table in `apps/mod.rs`:

| App | Where | Behind others | Asleep | Imports |
|---|---|---|---|---|
| Launcher | PID 1 | keep | screen | |
| Status | PID 1 | stop | screen | |
| Settings | PID 1 | stop | screen | |
| Trackpad | PID 1 | stop | screen | |
| Sketch | process | keep | repaint | |
| Calculator | process | stop | screen | |
| Widgets | process | stop | screen | |
| Notes | process | keep | screen | |
| QR code | process | stop | repaint | system |
| Snake | process | keep | screen | power |
| Terminal | process | keep | screen | chroot, changes, settings |
| Minesweeper | process | keep | screen | |
| 2048 | process | keep | screen | |
| Sudoku | process | keep | screen | |
| Chess | process | keep | screen | power, services, system |
| Calendar | process | stop | repaint | changes, clock, power, system |
| Weather | process | stop | repaint | clock, net, power, settings, system |
| Files | process | stop | screen | changes, clock, open, power, store |
| Paper | process | stop | repaint | changes, clock, power, print, store, system |
| Browser | process | keep | screen | net, power |

Notes, Widgets and Browser export `dwindle:open`. An empty imports list still leaves the
abilities that need no import: reading the clock, its own folder, painting.

The launcher is first, so it's in front at boot and `Request::Home` goes to it. Recovery's
table has its home page there instead.

Status and Settings stay in PID 1 because they read PID 1's state directly (Wi-Fi, services, the
log, every setting), and Trackpad because it borrows the USB port. Each would need an interface
for that first. The launcher just hasn't been moved.

An app asks for actions it can't take itself by emitting a `Request` from its root: `Home`, `Back`,
`Open(name)`, and the system layers' own `PowerMenu`, `Reboot` and the like. Coming from another
process, only `Home`, `Back` and `Open` get across at all.

## Apps in processes

### Starting and stopping

`Host::bring_to_front` makes a layer as usual, and for an app with `process: true` spawns
`child::relay` in place of a tree. From the host's side that's the same input channel and the
same messages, which is why the host and compositor barely know.

```
 PID 1: relay                                     child: dwindle app NAME W H SOCKET BUFFER API
 ─────────────                                    ──────────────────────────────────────────────
 a screenful, sealed memfd ───── mapped by both ───┐
 socketpair: UI ──────────────────────────────────────┤  close every fd but these three
 socketpair: API ─────────────────────────────────────┤  log to stderr only; panics say so there
 Command("/proc/self/exe"): env cleared,              │  nice 5, RLIMIT_AS 256 MB, PR_SET_NAME
   DWINDLE_DATA, cwd = its folder,                    │  oom_score_adj 1000
   setgroups, setgid, setuid before exec,             │  connect the API client, on a thread "api"
   stdout null, stderr to the log, as "NAME: …"       │  look itself up in the same table
                                                      │  1-worker runtime, ui_task(ToHost)
```

PID 1 sets `oom_score_adj` to -1000 for itself, so the kernel kills apps first.

**Stopping** closes the socket, which ends the child's input, which ends its tree and its
process. A child that hasn't gone within a second is killed. The reaper is the only thing calling
`waitpid`, since PID 1 inherits everything, so `process::spawn` registers each child under a
lock it holds across `fork`, and the reaper hands the status to whoever's waiting.

**Ending by itself** reaches the relay as the socket closing. `Msg::Ended` removes the layer,
and if the app was in front, a page says it stopped, offering to reopen it. It doesn't reopen
by itself, so an app that can't start doesn't go round and round. Behind others, it simply starts
afresh next time. In kiosk mode it does reopen by itself, after a wait that doubles each time, from
1 s to a minute (see [the UI](ui.md#kiosk-mode)).

### The channels between them

Three channels, kept separate since they're different in kind:

| | Carries | Direction |
|---|---|---|
| The UI socket | input, phases, `Present`, `Home`, `Back`, `Open`, copy and paste | both |
| The buffer | one screenful of pixels: a sealed memfd, or from `/dev/dwindle-buffer` | app writes, PID 1 reads |
| The API socket | calls, cancels, releases, replies, notices, files | both |

Both sockets carry postcard messages with a four-byte length in front, at most 4 MiB.

**Pixels** take turns. The app writes the changed pixels to the buffer and sends `Present` with the
rectangles, then doesn't write there again until `Taken` comes back. Meanwhile it keeps
painting into its own frame, and its pending changes go out together, so a slow compositor means
fewer frames, not a queue of them. PID 1 clips every rectangle to the layer before copying.
Getting the turns wrong could tear a frame but nothing else.

**The buffer can't be taken away from PID 1.** An app needs a writable descriptor to map it,
and on an ordinary file that also lets it truncate: PID 1 would then get a SIGBUS reading it,
and PID 1 dying reboots the device. On a kernel with memfd (3.17 and later, so the Kindle basic
10th generation's 4.1) it's a memfd sealed against shrinking and growing and against new seals,
which the app can write to but never change the size of. The Paperwhite 3's 3.0 has no memfd,
and there it comes from a module of ours, [`dwindle_buffer`](../modules/README.md): its buffer
isn't a file, so there's nothing to truncate, grow or write to, and all its pages are there for
as long as anything has it open. Only root can open it, and PID 1 says its size before an app
sees it, so an app can't get more. The module is built into main, for either of the Paperwhite's
kernels, and should it not load, these apps say they can't start, and the rest carries on.

**PID 1 doesn't trust an app's messages.** Bad lengths and bytes that don't decode get an app killed
on the spot, and `Open` only works for names in the table.

The same `Input` enum drives trees in both places, with `Input::Root` the exception: it only goes
to the system's own layers.

## The system API

`crates/api` is the set of requests an app can make of the system, whichever process it's in.
It's shaped like the WebAssembly component model, without wasm: named, versioned interfaces of
numbered methods, per-app imports and exports in a table, and handles the host tracks per
connection.

```
 ToHost::Call { id, interface: "dwindle:power@0.1", method: 0, args: <postcard> }
 ToHost::Cancel(id)                      nobody's waiting for this call any more
 ToHost::Release(handle)                 this thing's no longer needed
 FromHost::Reply { id, result }
 FromHost::Notice(change)
 FromHost::Opened { name } + a file      SCM_RIGHTS, alongside
```

| Interface | Methods | |
|---|---|---|
| `dwindle:power@0.1` | `HOLD`, `SET_NEEDS`, `TIMER`, `AT_MOST` | staying awake, being woken |
| `dwindle:changes@0.1` | `WATCH` | notices from now on |
| `dwindle:clock@0.1` | `ZONE_AT` | the zone's offset and name at a given time; the time itself needs no call |
| `dwindle:system@0.1` | `HOSTNAME`, `SHOW_ASLEEP` | the system as a whole |
| `dwindle:net@0.1` | `ONLINE` | waiting for a default route |
| `dwindle:store@0.1` | `PATH` | where the store is, if it's there |
| `dwindle:settings@0.1` | `GET`, `SET` | only under `/NAME/` |
| `dwindle:print@0.1` | `ENABLED` | being a printer; printed pages are files on the store |
| `dwindle:open@0.1` | `FILE` | opening a file with whichever app takes it |
| `dwindle:services@0.1` | `ADVERTISE` | being found on the local network as `_dwindle-NAME._tcp`, under the device's name, on a port of 1024 or above, with the TXT lines given, while the handle's held |
| `dwindle:chroot@0.1` | `LIST`, `SPAWN`, `STOP`, `REMOVE`, `CONFIGURE`, `CREATE`, `EXPORT`, `DISMISS`, `ROOM` | chroots: only Terminal imports it |

Not everything in the crate is a call. HTTPS runs in the asking process with its own rustls and
webpki roots, finding other devices that advertise a kind of service (`services::browse`) is a
one-shot mDNS question over IPv4 from the asking process's own socket, reading printed pages is reading files, and writing a file safely is just code.
Those are libraries both sides share.

**Two kinds of call.** `call_now` is answered inline by the host and blocks for the answer, so
it can be used anywhere, even while painting: `clock::local` is. That's why the child reads its
API socket on a thread of its own rather than on the runtime. `call` returns a future, on its
way as soon as it's made, and dropping it sends `Cancel`, which aborts the host's task.

**Handles are numbered by the client**, so that one can be released even while the call making it
is still under way. Dropping the handle is the release. A hold goes like this:

```
 app:   drop(api::power::Hold) → drop(Handle) → ToHost::Release(id)
 PID 1: Connection removes id from handles → drop(power::Hold) → Msg::Release → Core
 app dies instead: socket closes → serve returns → Connection dropped → same from there
```

So nothing an app holds can outlive it. The cancel-and-fire race on timers is settled by
`keep_for_call`: a hold from a timer firing is only kept if that call is still wanted.

**The same in PID 1.** Apps staying in PID 1 go through the API too, on one connection called
`here` whose `send` is a function call rather than a socket, with no checks, since they could
reach everything anyway. So code using the API doesn't care where it runs, and PID 1's own code
uses `crate::power` and the like directly.

## Confinement

An app has only the access listed here. It isn't a security boundary to bet much on, on a 3.0 kernel
(see the limits at the end), but it stops one app's mistakes, or an attacker who gets into one, from
reaching the rest.

| | |
|---|---|
| Who | its own uid and gid, an FNV-1a hash of its name into 10000..60000, the same every boot as its files stay. No other groups, but for the store's |
| Its folder | `/var/local/apps/NAME`, 0700, chowned to it when that's not already so. `system::data_dir()` says where, and it's the working directory |
| Everyone else's | `/var/local/dwindle` is 0700 root; other apps' folders are 0700 theirs |
| Devices | nothing but `null`, `zero`, `random`, `urandom` |
| The store | FAT, so it's all root's, group 1000, mode 0770. Only apps importing `dwindle:store` get that group |
| The API | only its imports, or `Error::NotImported`; settings only under its own name |
| Limits | nice 5, 256 MB of address space, first to go if memory runs out, no SysV IPC, as nothing here uses it and its objects outlive their creator |
| Inherited | nothing: the environment's cleared, every other fd closed, stdin and stdout are null |

`app check NAME` in the shell starts a process confined as that app would be, and has it try
the actions it shouldn't be able to take: read or write the eMMC, write the framebuffer, read
the settings and host key, write to the root, sysctl and sysfs, signal PID 1, become root, remount,
listen on a low port, make SysV memory or another buffer, truncate or grow the buffer it's given or
its mapping of it. It prints which attempts were refused and which allowed, and PID 1 then reads all
of the buffer back.

## Opening a file

Apps can offer each other things, without knowing who. For now that's `dwindle:open`, whose kinds
are file extensions. An app calls `open::file(file, name)` with a file it has open:

```
 Files ── open::file(fd, "note.txt") ──► Connection (API socket, SCM_RIGHTS) ──► Msg::OpenFile
                                                                                     │
 Host: only the app in front may ask. providers_of(exports, name):                   │
   none ─ Error::NoProvider, and Files shows it itself or says it can't  ◄───────────┤
   one  ─ give_file                                                      ◄───────────┤
   more ─ the chooser, a tree at z 70; none chosen ─ Error::Cancelled    ◄───────────┘
           │
 give_file ─ api::deliver → FromHost::Opened + fd ── (kept until it connects, if it's starting)
           └ back stack: push whoever's in front, bring this one to the front

 Notes ── open::next() ─► Opened { name, file } ── read it, show it, drop it
 Notes ── Request::Back ─► pop the stack, back to Files, in the same folder
```

PID 1 passes the open file itself, so Notes, with no store group, can read that one file and
nothing else on the store. While an app is on the back stack it keeps running even if it would
otherwise stop. Going home or straight to another app forgets the stack and stops the apps
kept running for it.

## The store and the USB port

**The store** is p4, 3 GiB of FAT for anything to keep files on, mounted at `/var/run/store`.
Its filesystem starts 8 KiB in, in a partition within the partition, for a computer's sake, so
it's mounted through `/dev/loop0` at that offset. It's `flush`-mounted, `noexec` and `nosuid`,
and recovery leaves it alone. It's there except while a computer has it, as both writing to it
would wreck it, so any code using it asks where it is each time, copes with the answer being
nothing, and looks again on `Change::Store`.

**The USB port** is one thing at a time. On the Paperwhite 3, whose kernel's gadget drivers
run one at a time, changing means unloading one and loading another. On the Kindle basic 10th
generation it's one gadget made through configfs (`usb/configfs.rs`), on Amazon's kernel and
on ours: changing takes it off the controller, links the mode's function into its
configuration, sets the mode's ids, and binds it again, with nothing loaded or unloaded.
Either way the computer sees the cable pulled and plugged back in:

| Mode | Is | |
|---|---|---|
| Network | `g_ether` (`ecm`): CDC ECM, with its own DHCP server | the Kindle's `192.168.15.244`, the host's `.201` |
| Drive | `g_file_storage` (`mass_storage`) on the store's partition | offered once a computer takes the port up, the store unmounted first; ejecting, or pulling the cable, brings it back |
| Serial | `g_serial` (`acm`) | the shell on `/dev/ttyGS0`, with no login: getting here takes the screen or a shell |
| Charge | nothing | |
| Hid | `g_hid` (`hid`), with the mouse's descriptor from `usb/mouse.rs`, which writes its reports to `/dev/hidg0` | borrowed by Trackpad, never chosen; on the Kindle basic 10th generation only on our kernel, as Amazon's has no `f_hid` |

The gadgets are each board's (`board::Gadgets`), with configfs's function names in brackets
above. configfs sets the USB version to 2.0 and each mode's device class as the module gadgets
have them: left at the kernel's 0, a Mac never wakes a serial port it's put to sleep. Bound
straight after a wake, our kernel's controller isn't ready to tell the computer, so if the
cable's in and nothing has taken the port up within 2 s, it's bound again.

**A drive** starts empty, with the store here: at boot, when chosen with no computer there,
and once the cable's out after a computer had it. It's offered when a computer takes the port
up, which the controller's state in `/sys/class/udc` says (`configured`); a charger powers the
cable but never does, so the store stays here on one. The Paperwhite 3's kernel has no
`/sys/class/udc`, so there power on the cable is taken for a computer. A computer that ejects
the drive and stays plugged in doesn't get it again until the cable's been out. Pulled without
an eject, the drive goes, which puts the computer's writes where the kernel sees them, and the
store is mounted here again.

`usb::state` is a key: plugged in or not, the chosen mode, ejected or not. `usb::follow`, as a
keyed service, brings the port to that state. A chosen mode is the setting `/usb/mode`;
recovery's lasts until reboot.

**Who gets to keep the store.** Unmounting can fail with `EBUSY`, when something's holding a
file open on it. `api::stop_holders` then kills any app with a file open there that doesn't
import the store, as it got that file from someone and doesn't get to keep a computer from
having it. Apps that do import it might be writing, so they're left, and changing to a drive
fails, saying something's using the store. So does a running chroot whose image is on the store
or whose manifest has it: its namespace isn't in PID 1's mounts, where the unmount looks, so
the store asks first, and says which to stop.

## Chroots

A chroot is a Linux userland, such as Alpine's, that programs run in beside dwindle's own, much
as WSL runs distros: the same kernel, a container that isn't very isolated, and the host's own
userland next to them. They're the main build's, on our kernel only, which has the cgroups and
the `setns` they need; elsewhere `chroot` says so.

**A chroot is an entry in settings**, `/chroots/NAME/`: `image`, the path of an ext3 or squashfs
image (told apart by their magic), `writable`, `user`, whom programs run as unless told (root
if none), and `mounts/*/`, its manifest, a directory per mount with a `source`, a `target`
(where that source usually goes, if not given) and `readonly`. `chroot add` makes one with every
mount but the store's:

| Source | Target | Contents |
|---|---|---|
| `proc` | `/proc` | a proc of its own |
| `sys` | `/sys` | sysfs, read-only by default |
| `dev` | `/dev` | a tmpfs with `null`, `zero`, `full`, `random`, `urandom`, `tty` and `ptmx`, dwindle's `/dev/pts`, a `shm` and the `fd` links: no disks |
| `tmp` | `/tmp`, `/run` | tmpfs |
| `resolv` | `/etc/resolv.conf` | dwindle's, so it follows Wi-Fi |
| `hostname` | `/etc/hostname` | the Kindle's |
| `localtime` | `/etc/localtime` | the time zone's TZif data; a zone given as a TZ string goes in `TZ` instead |
| `store` | `/mnt/store` | the user store, with its group for the programs running there |
| a path | as given | any of dwindle's paths, bound |

**Running is having a process in its cgroup**, `/var/run/cgroup/chroots/NAME`, with the freezer
and CPU accounting. On the Kindle basic 10th generation, whose kernel has neither, it's a
hierarchy with no controllers, `name=dwindle`: it still says which processes are a chroot's,
but stopping one kills its processes in rounds until none is left, rather than freezing them
first, and there's no CPU time to show. `chroots::spawn` runs `dwindle chroot-helper`, which
ends by execing the program:

- **The first** gets a free loop device from `loop1` to `loop7`, set to let go of the image by
  itself once nothing has it. The helper makes a mount namespace, mounts the image and the
  manifest on an empty directory under `/var/run/chroots`, and `pivot_root`s into it, leaving
  nothing of the Kindle's in there. On 3.0 the old root is taken off through a descriptor kept
  from before, as `umount(".")` after a pivot reaches the new root. An ext3 image is mounted
  `data=ordered,barrier=1`, where this kernel's default is neither: `writeback` can leave a file
  written just before a reset holding its blocks' old data, and without barriers the
  journal's order doesn't hold through a loop device, whose writes are only the image's pages
  in the page cache until a flush, which it makes an `fsync` of the image. On our kernel it makes
  a UTS namespace too, with the Kindle's hostname, which the chroot can change without changing
  the Kindle's, and the kernel release `/chroots/NAME/release` gives, if it gives one (see
  `modules/uts-release.patch`). A chroot set to have one doesn't start on a kernel without them.
- **Any other** opens `/proc/PID/ns/mnt` and `/proc/PID/ns/uts` of a process from the cgroup, and
  the helper `setns`es into them. The pid is checked to be in the cgroup still, after: one that came back as something
  else wouldn't be. Starts and joins are one at a time.
- Either way, the helper goes in the cgroup only then, becomes the user from the chroot's own
  `/etc/passwd` and `/etc/group` (a uid, or uid:gid, needs no entry there, and has home `/` and
  `/bin/sh`), with `nice` 5 and `oom_score_adj` 1000 but no limit on memory,
  and execs, in their home, with `HOME`, `USER`, `LOGNAME`, `SHELL` and `PATH`, or the user's
  shell as a login shell if given nothing. Until the exec it can report an error on a pipe
  that closes at the exec, so `spawn` returns once the program is running, or with why not.

**It ends by itself:** when the last process exits, the kernel takes the namespace down with
all it had mounted, and the loop device lets go of the image. Nothing here notices or needs to.
`chroots::stop` freezes the cgroup, kills everything in it, thaws it, and waits for it to be
empty and the image let go of. Every chroot is stopped so before a reboot or power off.

**Making one, and moving its files,** is `chroot create`, `import` and `export`:

- **`create [--full] NAME SIZE [IMAGE]`** writes an empty ext3 image with `crates/ext3`, in
  `Chroots/` on the store unless given a path, and adds the chroot. On the store it's under
  4 GiB, and there has to be room for it. It's in PID 1, and finishes if the client goes.
  - FAT has no holes in files. By default the image is quick-formatted: our kernel's FAT gives
    it its clusters without zeroing them (`fallocate` with `FALLOC_FL_NO_HIDE_STALE`, from
    `modules/wario/patches`), and only the blocks ext3 and e2fsck read are written, the inode tables in
    full, about a hundredth of the image. A gigabyte takes about a second. The rest of the
    image holds the clusters' old contents, deleted files included, until ext3 writes over
    it; the journal starts at a random sequence, so that an old image's journal left
    underneath never passes for the next transaction.
  - `--full`, or another kernel, which refuses the `fallocate`, writes every block, at about
    7 MiB/s: two and a half minutes a gigabyte, shown as it goes.
  - Anywhere but FAT the image has holes, which read as zeros, and only nonzero blocks are
    written either way.
  - The Terminal app's form for a new chroot has the same choice, as a Quick format checkbox
    that starts ticked.
- **`import NAME FROM`** unpacks a tar archive, gzipped or not, into the image: from a file, an
  `https://` URL (`dwindle-api`'s `download`, which streams it, however big, as long as the
  server keeps sending), or `-`, SSH's stdin. Owners, modes, times, links, device nodes and
  named pipes are kept, and the extended attributes this kernel has (`user.`, `security.`, `trusted.`); others, as
  macOS puts in its archives, are left out and named.
- **`export NAME [PATH]`** writes its files as a gzipped tar archive, extended attributes
  included, to a new file, or to stdout, which on a terminal it won't. A file with several names
  goes in once, and its other names as hard links to it; device nodes and named pipes go in as
  such; sockets are left out.

The tar crate does most of it. Hard links, device nodes and named pipes are ours: it doesn't
notice hard links when writing, names device nodes and pipes by their path on the Kindle when
writing them, which it then refuses, and unpacks them as empty files.

The helper does both of the last as root, run as for a program but not exec'ing: in a copy of
the chroot's namespace with the manifest's mounts taken off, so that an archive reaches the image
alone, never the store or `/dev`, and files the manifest's mounts hide are there to export.
That leaves it no `/dev/urandom` either, which Rust's std falls back on for `HashMap`'s seed on a
kernel without `getrandom`, so the code that runs in there doesn't use one. Joining the
chroot passes over these helpers, which identify themselves on their command line. An image some
loop device has already, which an unpacking can leave mounted after the chroot's own namespace
has gone, is mounted through that device again, never a second one: two would be two
filesystems writing the same blocks.

**The Terminal app** is how chroots are used and looked after on the Kindle itself. Its home
screen has the sessions open, and a card for each chroot: its system (its `os-release`, read
through `/proc/PID/root` while it runs and kept in `/chroots/NAME/system`), how big and, while
it runs, how full, with a shell as its user or as root, Stop, and Settings, Export and Remove
behind ⋯. A session is a tab, a grid above the keyboard. It imports `dwindle:chroot`, which
nothing else does, as running anything in a chroot is as good as root: `LIST`, `STOP`,
`REMOVE` (stopping it first, and its image too if asked), `CONFIGURE` (writable, user, and the
manifest's sources as toggles), `ROOM` (the free space on the store, and its archives), and
`SPAWN`, which starts a chroot's shell, or dwindle's prompt over a raw pty in PID 1, and answers
with the pty's master, sent alongside the answer (`FromHost::Descriptors`).

`CREATE` and `EXPORT` start jobs in PID 1 (`chroots/jobs.rs`), which go on whether or not the
app's still there, and are in `LIST` with how far they've got; a `Change::Chroots` notice says
when one moves on, a second apart at most, as when a chroot's added, removed, started or
stopped. Making one writes its image, then unpacks Alpine's latest minimal root filesystem for
armv7 (stable or edge, from its `latest-releases.yaml`, held in memory and checked against its
SHA-256 first) or an archive on the store into it, and makes its user with `useradd`, or
BusyBox's `adduser` without it, as root. One that fails is taken away, image and all, and its
job stays saying why until it's dismissed. An export goes to `Chroots/NAME-DATE-TIME.tar.gz`
on the store, and is removed if it fails. PID 1 keeps nothing of a session: closing its tab closes the master
and hangs it up, as the app ending does. The app gathers a program's output for 40 ms,
feeds it to `dwindle-term`'s `Term` (`xterm-256color`, with every feature its terminfo promises
but wide characters and mouse reporting), and shows it with the grid widget, which draws again only
the rows that changed and marks them as feedback, and resizes the pty as it fits above the
keyboard. Two fingers going apart or together on a session make the text a size bigger or
smaller once they lift, from 16 to 48 pixels per em, for every session; the size is kept in
`/terminal/face`. The pty is resized to match, so a program redraws at the new width, but lines
already written aren't wrapped again.

Root in a chroot is the Kindle's root, with every capability: it stays in there only because
its namespace holds nothing else. There's no PID namespace, so a chroot sees every process.
Orphans come to PID 1 as any orphan does, and the reaper says nothing of them.

**`chroot run` has the terminal** it's run from until the program's done, at dwindle's prompt
or as SSH's command (see [Ways in](#ways-in)):

- **On a terminal** (the prompt, the serial console, `ssh -t`), it's a pty whose master stays in
  PID 1. The helper makes the slave the controlling terminal of a session of its own, owned by
  the user and the group `tty`, so ^C reaches the foreground process group. `TERM` and the size are
  the terminal's, and the size follows the client's window. It's over when the program has ended and
  its output has been sent; dropping the master then hangs up any processes it left behind.
- **Without one**, it's three pipes, stdout and stderr going back as such as they're written,
  and over until the program has ended and both have, as with OpenSSH: something it leaves in
  the background with them open keeps it. As SSH's command, the client's input is its stdin,
  closed at EOF. At the prompt reading a pipe, the input is more lines for the prompt, so it
  has no stdin.
- Signals the client sends go to the program, or on a terminal to the foreground process group.
  Hanging up sends it SIGHUP, or hangs up the terminal.

## The browser

The Browser app (`crates/apps/src/browser.rs`) reads pages with `dwindle-html`, which knows
nothing of the screen or the network: it parses with html5ever and lists the resources the page
needs fetched.

- **The article.** By default only a page's article, found as Firefox's reader view finds it:
  paragraphs score their containers, names like `article` or `sidebar` count for or against,
  links count against, and inside the best, blocks of mostly links or furniture are dropped. A page
  with nothing like one is read whole, as is any page on asking.
- **CSS** decides only whether something shows: rules that set `display` or `visibility`, for a
  536 CSS pixel wide, monochrome, touch screen, without rules that need a pseudo-class. Style
  sheets are fetched before the page is shown, with the 24 latest kept.
- **Nothing runs.** `<noscript>` is shown, a `<meta>` refresh soon is followed in the page's
  place, and a closed `<details>` shows its summary.
- **Pictures** (PNG, JPEG, WebP, GIF) are decoded and dithered to 16 greys by
  `dwindle_ui::image`, at twice the width the page gives them, no wider than the screen. None
  takes more than 12 megapixels to decode, nor all of a page's 24 shown. Only the page on
  screen and the one before keep theirs.
- **Forms** are shown with their text fields (passwords as dots) and buttons, and sent by `GET`
  or `POST` as the page or the button says; the rest of a form's fields are sent as the page
  has them. A form that sends files isn't shown. Reloading a page a form was sent to sends it
  again, unless the server sent the browser on from there.
- **One refresh a page:** the current page stays on screen until the next page has its HTML,
  CSS and pictures, or until its pictures have had 3 s; any later come together.
- **History:** 30 pages, each coming back to where it was read to. Links to `#places` go to
  them. Cookies are kept in memory while the browser runs. `.html` files open from Files.
- Words without a dot are searched for on DuckDuckGo's HTML results page. Plain HTTP isn't
  fetched: `http://` links go to `https://`.

## Networking

There's no NetworkManager, wpa_supplicant, dhclient or anything else: it's all here, and all
small, because it talks directly to netlink and ioctls.

- **USB** gets a fixed address and fixed MACs, so the host keeps its settings. Its DHCP server
  has exactly one client and offers no router or DNS, so a computer never routes anything but
  this subnet through the Kindle.
- **Wi-Fi** is one thread owning the radio. It loads the board's driver (`cfg80211` and
  `ath6kl_sdio` on the Paperwhite 3, `bcmdhd` on the Kindle basic 10th generation, `ar6003` on
  the Kindle 4), then keeps one of the remembered networks joined: scan, connect over nl80211
  (a FullMAC chip does the rest), the WPA2 4-way handshake itself in `wifi/wpa.rs`, then DHCP.
  A kernel without cfg80211, the Kindle 4's 2.6.31, gets wireless extensions instead
  (`wifi/wext.rs`): ioctls, and events in route netlink link messages. Which one is decided by
  the interface, `phy80211` or `wireless` in `/sys/class/net/wlan0`. The AR6003's firmware
  writes the association request's RSN element itself, so the handshake takes that one from
  the driver's `IWEVASSOCREQIE`. The firmware also retries by itself after a lost link, so
  `wext.rs` stops it, and keeps from the radio the disconnects its own commands cause. Only the derived PMK is
  kept, in `/wifi/networks/<ssid>/pmk`, never the passphrase. An open network, with
  `/wifi/networks/<ssid>/open` in place of a PMK, is up as soon as it's associated. Power saving goes off while anything
  holds `low_latency`. Leases renew on a power timer, so time asleep counts. A network can have
  a fixed address instead, `/wifi/networks/<ssid>/address` and `router`, set on its page in
  Settings or with `wifi address`: then it's a lease that never runs out, with no DHCP, and
  changing it re-addresses the link that's up. USB keeps its own fixed segment.
- **IPv6** is there when the kernel has it (`net::ipv6`), which ours does and Amazon's doesn't, and
  everything works without it. On Wi-Fi a network's address is SLAAC from the router's
  advertisements by default, with its default route, as the kernel does it, or a fixed one,
  `/wifi/networks/<ssid>/address6` and `router6`, set on its page in Settings next to IPv4's or
  with `wifi address6`. A fixed one turns the advertisements off for the interface
  (`accept_ra` and `autoconf`), removes the addresses and route they gave, and sets the address and
  default route through the kernel's IPv6 ioctls. Going back to SLAAC turns IPv6 off and on again on
  the interface, which solicits the router at once. USB has its link-local address. There's no
  DHCPv6, and name servers still come from the IPv4 lease or `/net/nameservers`, which may name
  IPv6 ones.
  Listening is on one socket for both (`[::]`, with IPv4 mapped into it), or `0.0.0.0` without
  IPv6, and peers are shown as IPv4 when they are (`net::canonical`). VNC on the Kindle only
  listens on `127.0.0.1` and `[::1]`. SNTP and HTTPS try IPv6 addresses too, in the order
  getaddrinfo gives, which puts them first when there's a route for them.
- **mDNS** has a responder per interface, a keyed service, answering for `NAME.local` with that
  interface's addresses, and for every service `advertise`d (a returned guard, withdrawn on drop).
  So a service appears on DNS-SD for exactly as long as it's up. It answers on IPv4 and IPv6 alike,
  with A and AAAA records whichever it's asked on, link-local addresses included, or with an
  NSEC saying there's only the other kind. A new IPv6 address, as SLAAC gives one, starts it
  again with it. A one-shot question, from a port other than 5353, is answered to the asker
  alone as ordinary DNS (RFC 6762 6.7): the question echoed, no cache-flush bit, and kept ten
  seconds. That's how an app finds others, with `dig -p 5353` as a way to look.
- **SNTP** sets the clock and the RTC every few hours once there's a default route. Timers don't
  care, being on boot time. The RTC and log stay UTC; only the times shown are local.
- **Name lookups** are musl's, reading `/etc/resolv.conf`, a symlink on the read-only root to
  `/var/run/resolv.conf`, which names a stub resolver in PID 1 (`net/stub.rs`, the `resolver`
  feature): 127.0.0.53, and `fd69:2a30:47ff::53` on `lo` with IPv6, over UDP and TCP. It's
  bound to `lo`, so nothing on a network reaches it, and leaves 127.0.0.1 and ::1 to a name
  server in a chroot, which shares the network. It asks the name servers of
  `/net/nameservers` if it has any and the lease's otherwise, whether the address is leased or
  fixed: the first, the next 400 ms later, all again after 1.5 s, for 4.5 s in all, over TCP
  for an answer too long for UDP. An answer too long for the asker over UDP is as many whole
  records as fit, saying there's more, which a client that won't ask again over TCP can use. A fixed address has none of its own, so with none set
  nothing can be looked up, and Settings says so. `.local` names and link-local addresses'
  reverse names it asks over mDNS, one-shot, on each network: the first answer, or for a PTR
  question every answer within a second; link-local IPv6 addresses are left out, as an answer
  can't say which network. Its own name, its own addresses backwards, and the services it
  `advertise`s it answers itself, the last from the responder's own records, as the
  responder doesn't answer questions asked like this about anything but the name: a list of
  the services on offer has this host's alongside the network's. Answers are kept as long as they
  say, an hour at most, 512 of them, and forgotten when the name servers change or on
  `dns flush`; the same question asked again meanwhile is asked once. Recovery has no stub: the file names the name
  servers themselves.
- **HTTPS** is rustls and webpki roots with hyper, in `dwindle-api`, one connection per request.
  Certificates are checked against the clock, so a clock far enough off fails, saying so. `get`
  takes at most 4 MiB in 30 s, into memory, as does `page`, which asks for HTML or text to show
  and sends and keeps cookies in a jar it's given; both say where a response came from after
  redirects, and its `Content-Type`. `download` writes
  the response body to the path it's given, of any size, as long as the server doesn't go quiet for
  30 s.

Nothing on the network gets an answer while the system sleeps.

**Bluetooth** is on rex only, the Kindle basic 10th generation and the Paperwhite 4: a Broadcom 4343W, as is its Wi-Fi,
on a UART, `/dev/ttymxc2`. It's on as the setting `/bluetooth/enabled` says, from boot and
whenever the setting changes: Settings' Bluetooth page and the shell's `bluetooth on` and
`off` set it. Coming on, in PID 1:

1. Power on, through Lab126's `/proc/bluetooth/btenable`.
2. The UART's switch, `/proc/bluetooth/sleep/uart_clk`, to `1`, before the UART is opened. It
   moves the UART's clock from the 4 MHz oscillator, as Amazon's `uart_at_4m` has it, to
   80 MHz, and lets the UART's interrupts through. At `0`, the driver drops them unhandled, and
   the powered controller's first byte locks the board up until the watchdog resets it.
3. The UART to 3 Mbaud, which the controller is told first. The driver keeps the 4 MHz it
   read as it started and sets speeds for that, so it's asked for each speed scaled by 4 MHz
   over 80 MHz, through `BOTHER`.
4. Broadcom's firmware, the `.hcd` file in `/opt/brcm_4343w`, sent as the HCI commands it's
   made of, in about 0.5 s. The controller restarts into it at 115200, and is given the address
   from the device tree's `idme` and 3 Mbaud again.
5. The kernel's HCI line discipline on the UART, which makes `hci0`, and `hci0` powered up.

PID 1 keeps the UART open while Bluetooth is on; `bluetooth off` closes it, which removes
`hci0`, then turns the switch and the power off, in that order. Bluetooth is turned off for
each suspend, as the controller would otherwise draw current all the while, and on again after
the wake, about a second later.

Once `hci0` is up, it's set up through the kernel's management socket: Secure Simple Pairing
on, the hostname as its name, the link keys kept in the settings loaded, and powered on. It
isn't connectable, but each paired device is on the kernel's list of those that may connect
(Add Device), so the kernel answers their pages while they're not connected, and nobody
else's. Pairing (Settings' Pair a device, or `bluetooth scan` and `pair`) is with no PIN and
nothing to confirm, as headphones pair, and only ever started by the Dwindle. A listener in PID 1 with a management
socket of its own keeps each new link key under `/bluetooth/devices/ADDRESS`, and answers a
request to confirm, or for a PIN, yes only for the device being paired with and no for any
other.

**A2DP**, to headphones or a speaker (`bluetooth/a2dp.rs`):
- **SDP:** a server on PSM 1 answers with the Dwindle's one record, an A2DP Source. Some sinks
  (the Px7 S2e) look it up before they answer AVDTP.
- **A link** is a sink connected, on AVDTP's signalling channel, an L2CAP channel on PSM 25,
  authenticated and encrypted with the link key. Either end opens it: the Dwindle calls each
  paired device as Bluetooth comes on, for up to 40 s, as headphones that were connected when
  the Dwindle went down hold on to that link for half a minute or so; Settings' Connect calls
  one; and a listener on PSM 25 takes a sink that connects itself. A thread for each link
  answers the sink's signals while nothing plays: about our endpoint, a configuration of it, a
  pause, a delay report, an end.
- **The stream** is configured by whichever end gets there first: SBC, joint stereo, 16 blocks,
  8 subbands, loudness, at 44.1 or 48 kHz and the highest bitpool both take up to 53. The
  Dwindle's configuring is Discover, the first free audio sink whose capabilities have SBC, Set
  Configuration and Open. Once configured, it stays at its rate, as some sinks chime at being
  configured again; sound resamples to it instead. Starting is Start; letting go is Suspend,
  and the link stays for the next stream.
- **Packets** go on a second L2CAP channel to PSM 25: RTP, each as many SBC frames as
  fit in the channel's MTU (7 in 895 bytes), sent when their first sample is due. Playing holds
  the system awake and the CPU at its top speed (`Needs::fast_cpu`), which keeps the memory bus
  fast: at its low frequency the UART only just carries the stream, about 360 kbit/s at 48 kHz,
  and packets fall further behind the clock until the sink runs dry. Measured on 2026-11-13
  over 187 s: 1,932 of 10,040 packets more than 100 ms late with the bus left to scale, and
  none more than 20 ms late with the hold, each sent in 2 ms at most.
- **SBC** is Dwindle's own encoder (`bluetooth/sbc.rs`), the specification's for 8 subbands,
  checked against ffmpeg's decoder by an ignored test: 65.7 dB of SNR on a tone, with the
  73 samples of delay the specification gives.

`bluetooth test` writes names of 248 bytes to the controller through the kernel and reads each
back. Measured on 2026-11-13, nothing came back different, at any bus speed: hardware flow
control holds the controller off while the UART is slow to read. The bus's low frequency, which
it drops to when nothing asks for more, makes each command about 3.3 times as slow: 92 round
trips a second against 301 with the bus high, and 324 with the CPU at 996 MHz, which asks for
the bus high itself.

## Sound

**One output, one app at a time**, through `dwindle:sound` (`crates/api/src/sound.rs`,
`sound.rs`): for now, the headphones or speaker connected over Bluetooth. An app knows only
whether there's an output, and why not if there isn't, worded for people (Bluetooth off, none
paired, none connected), with `Change::Sound` saying when to ask again. Opening the output never
connects anything: it starts a stream on the link that's there, or fails at once.

An app opens the output at the rate it decodes to, and has it until its handle goes, or the
app does; another app asking meanwhile is refused, saying which app has it. The samples go
through a ring in a sealed memfd: a header of the frames written, which only the app moves on,
the frames read, which only PID 1 does, and the output's status, then stereo 16-bit frames; an
eventfd each way says there's something to look at. PID 1 believes no count beyond the ring's
size. A thread for each claim takes the frames, resamples them to the stream's rate where it's
another, scales them by `/sound/volume` (0 to 100, cubed), and pushes them into the stream.
While a stream plays, it holds the system awake and the CPU fast; paused, it lets go, and a
sink that closes a paused stream gets a new one at the next resume. Skipping to another track,
an app flushes the frames still in the ring.

**The resampler** is a windowed sinc: 32 taps, 128 phases, a Blackman window, passing up to
92% of half the lower rate. A 1 kHz tone through 48 to 44.1 kHz keeps its level and its pitch,
in a test.

**Music** (`crates/apps/src/music/`) plays the tracks under `Music/` on the store, six folders
deep: MP3, FLAC, Ogg Vorbis, AAC and WAV, decoded with symphonia in the app's own process, a
thread for each track. It's there on a board with Bluetooth.

- **The library** (`library.rs`) is an SQLite database in the app's folder, `library.sqlite`,
  with each track's tags: title, artist, album artist, album, disc, number, year and length. A
  scan in the background, when the app opens or comes back into view and when the store comes
  back from a computer, reads the tags only of files that are new or changed since the last, by
  size and time, and drops the ones gone. A tag that's missing comes from the file's name and
  folders. The pages show it by artist, album and song, with "The" passed over in sorting.
- **Playlists** are in the same database, naming their tracks by where they are under
  `Music/`, so a track gone from the store stays in its playlists, unshown, in case it comes
  back. The tracks can always be made again from the store; the playlists can't, so a newer
  layout of the database is migrated to, never made afresh.
- **What plays** is a queue: a list played from where it was tapped, shuffled or not, repeating
  all of it or one track, with tracks put next or at the end from a track's menu. A track runs
  on into the next on the same output, at the same rate, and the output's opened again at
  another. Seeking opens the track again at the time asked for (`player.rs`).
- **The progress bar** moves a 40th of the track at a time, from the frames the output has
  played, and the page is drawn again only when it does, as a running clock would refresh the
  panel every second; a timer wakes when the next step is due, and none runs while paused.
- **The cover** on the page of what's playing (`cover.rs`) is the picture in the tags, the front
  cover where they say which, or else a picture beside the tracks called `cover`, `folder` or
  `front`, in the panel's greys, in a square that stays the same size whatever the picture's
  shape.

## Ways in

**SSH** on port 22 is russh, with a persistent ed25519 host key and public keys from
`authorized_keys`, re-read on each attempt. Settings lists the keys, removes them, and adds them
from the clipboard, from GitHub (`github.com/USER.keys`) or from `.pub` files copied on to the
store, and the shell's `ssh` does as much, taking keys on stdin too (`admin/logins.rs`). It can
also take a password, any password, offered only while one's set and kept as nothing but an
Argon2id hash in the settings. Each wrong one locks everyone out of it for longer, up to a
minute, as with VNC, and one is checked at a time, as each takes 19 MiB (a hash made elsewhere
can ask for more); keys are never locked out. SSH can be turned off altogether, in Settings or
with `ssh off`: then nothing listens on 22, and every session ends with it, which leaves the
shell on USB as a serial port. Recovery has none of that: it always listens, and it makes a key
each boot and shows its password on the panel: `dwindle`, until the button beside it makes a
random one. A connection holds the system awake. It also forwards TCP tunnels, which is how
VNC gets reached when it's set to listen locally only.

**The shell** (`admin/shell.rs`) isn't a Unix shell. It's PID 1's own commands, run inside PID 1:
`status`, `power`, `settings`, `services`, `wifi`, `usb`, `app`, `screen`, `log`, `dmesg`, `ps`,
`ssh`, `install`, `arm`, `reboot` and so on. Most answer once they're done. `repl.rs` gives it a
line editor on a terminal, and takes lines from a pipe; `ssh host command` runs one.

**A session's terminal** (`admin/terminal.rs`) is an SSH channel or the serial tty: its input
(keys or bytes, a new window size, a signal, EOF, hanging up), its output, and whether it's a
terminal at all. Each SSH session is a task with its channel, running the prompt
(`repl::serve`) or a command over it, and the serial console runs the same prompt over its tty,
so the shell knows nothing of how it's reached. A command that needs the terminal for as long
as it runs takes it over and gives it back: `chroot run` (see [Chroots](#chroots)), and `log -f`,
the log as it's written until ^C or hanging up. Typed after such a line, on a terminal, is the
program's; from a pipe, the lines after it wait for it. `cat PATH` as SSH's command is sent as
it's read, only as fast as the client takes it, so that a file can be any size; at a prompt it
shows the first MiB. On a terminal, a command that reads stdin asks for it instead: `wifi join`
without a passphrase and `ssh password` a line that isn't shown (the password twice), `ssh add` and
`clipboard -` lines until ^D, as a takeover too. `install`, which takes a binary, is SSH's command
only.

**SFTP** serves the whole filesystem as root, which is also how `scp` works. The root stays
read-only, as remounting is for `install` and `arm`.

**Updating** is `install` taking a binary on stdin, writing `.new` and renaming it over the
slot, with the previous one kept as a hard link `.prev`, then `arm` and `reboot`.
`scripts/kindle.sh update` does it all. The binary is the whole release, our kernel and
its modules included, so a slot is a kernel too. `install` takes a zImage or a module as well, at
a path, for trying something by hand. The recovery slot and the shim are deliberately
harder: see [recovery.md](recovery.md).

**VNC** on 5900 (main build, off by default) shows a `Mirror`: a copy of the frames sent to the
panel, kept only while someone wants it, so a viewer costs the panel nothing and sees its picture.
Its pointer becomes a finger, its keyboard goes to the app in front, and text it pastes goes on
the clipboard. Its password check is
VNC's own, which isn't much, so Settings says so.

**Printing** on 631 (main build) makes it a driverless printer: IPP Everywhere and AirPrint, found
by mDNS, with the computer laying out pages and sending PWG or URF rasters, the panel's exact
size being the default paper. `print/` parses IPP and takes in rasters with limits on everything, as it's anyone's on the
network, writes grey pages to `Printed/` on the store, says `Change::Printed` and brings Paper
to the front, which reads those files. That's the shape of a service and an app working together:
the service runs in PID 1 with no knowledge of the app but its name, and they share only a folder
and a notice.

## When things go wrong

| Failure | Outcome |
|---|---|
| An app panics or crashes | it alone is gone; the log says how; the page offers to reopen it, or in kiosk mode it starts again by itself |
| An app hangs in front | the compositor stops waiting for it after a second; in the system sheet, holding the app's tile offers Kill, which ends its process at once |
| An app sends nonsense | it's killed |
| An app holds something when it dies | PID 1 lets go of it |
| Memory runs out | apps first, and an app past 256 MB fails on its own first |
| A service fails | logged, retried from 1 s up to 60 s; `services` shows it |
| The panel or the UI fails | logged, not retried, and SSH still works |
| PID 1 panics | the hook logs, saves settings and the kernel log, and reboots, into recovery unless something armed a slot since boot |
| PID 1 hangs | a long hold of the power button resets the hardware; or the dead-man timer, if started with one |
| The kernel panics | it reboots in 10 s, into recovery, where `cat /proc/printkbuf` has its log, the panic included, until the next reboot |
| A bad build | the next reboot is recovery, as the slot file went before it ran |
| Recovery won't run | it reboots forever, with only a serial adapter out: why recovery changes so rarely |

**The log** goes to stderr, `/dev/kmsg`, a ring in memory and, on main, `boot.log`, fsynced per
line, so it survives a hard reset. The boot before is `boot.log.1`. The kernel's log goes to
`kernel.log` as the kernel logs it, fsynced, so a hang that ends in the watchdog's reset leaves
its last lines there; the boot before is `kernel.log.1`. A child's stderr arrives as `NAME: …`.

## Testing

The architecture makes this work, since little of it needs the device:

- **Pure cores on fake clocks:** `power::core` and `compositor` directly, and `power/tests.rs` for
  the controller on a backend whose clock jumps ahead whenever it would wait.
- **Both sides of a socket in one process:** `ui/child/tests.rs` runs relay and tree together, all
  but the exec, including nonsense and rectangles off the screen. `api.rs` tests the connection.
- **Apps with no system:** `dwindle_api::testing` is a fake host for tests of apps.
- **On a Mac:** `dwindle-ui` tests natively, and `dwindle-sim` is a window behaving like the panel,
  with `--script` to run input on a fake clock and save the screen.
- **In Docker:** `scripts/test.sh` runs the main build with our kernel and without it, and
  recovery, as Linux, each in its own target. CI runs the same natively (see
  [releasing.md](releasing.md)).
- **The shim:** `scripts/test-shim.sh` runs it through its cases in a throwaway root, and
  `scripts/test-shim-qemu.sh` boots it as PID 1 on ARMv7 with a kernel that doesn't reboot by
  itself.
- **On the Kindle:** `app check`, `screen dump` and `screen tap` from the shell, and `power` for
  the holds and their holders.

## Adding things

| To add | Do |
|---|---|
| A service | a line in `services()`. A `keyed` one if it depends on anything that changes, and notify a `Change` when the state the key reads changes. Decide about recovery |
| A setting | a `Key` in `settings/keys.rs` and in `ALL`. Apps' own go under `/NAME/` |
| A notice | a variant of `Change`, sent from the code that notices the change |
| An app | a line in `apps/mod.rs`, and `crates/apps` if it can run confined, with `imports` listing the interfaces it uses. `uid_of` gives it a folder |
| A method | a number and a typed function in `crates/api`, an arm in `Connection::dispatch` |
| An interface | a module in `crates/api` with `NAME`, and arms in dispatch. A new major version is a new name |
| A file kind | `Export { interface: open::NAME, kinds: &[…] }` on the app, then `open::next` in it |
| A path on disk | an entry in [filesystem.md](filesystem.md), always |
| A kernel module | built with [modules/README.md](../modules/README.md), and it must match the running kernel exactly |

Each feature decides whether recovery has it. Each UI change decides what kind of update it is, and
keeps the layout where it is: e-ink makes moving things expensive.

## Known limits

Things that are the way they are for now, and aren't obvious from the rest:

- **Stock stays on the disk until `clean`**, setuid binaries among them. A setuid binary is part of
  the permission model like anything else on the disk, and those weren't put there with it in mind.
  After `clean` there are none, and getting stock back takes a firmware update on p4 and a new
  jailbreak.
- **Importing doesn't govern the network.** Any app can open sockets, and connect anywhere or listen
  on a high port: `dwindle:net` only answers whether it's online. Likewise, the world-readable
  parts of the root and `/proc` are readable, and there's no seccomp, namespaces or cgroups.
- **The network-facing services are in PID 1.** SSH, the IPP and raster parsers, VNC and DHCP all
  are. They're written not to trust their input, but a bug in one of them is a bug in PID 1.
- **Status, Settings, the launcher and Trackpad are in PID 1**, as there's no interface yet for
  the state they read.
- **Dispatch is written by hand.** Each method is a constant and a function on one side and a
  match arm on the other, with nothing checking they agree but tests.
- **uids could collide.** They're a hash of the name. Today's 16 names don't, worked out by hand,
  but no test checks it, and a collision would mean two apps being the same user.
- **Moving to folders of their own left old data behind.** Notes and the weather forecast from
  before are in `/var/local/dwindle/notes` and `weather.json`, where nothing reads them, on any
  device that had them, until `clean` removes them.
- **Some things are there to exercise this.** Widgets keeps a given file open and has a Crash
  button, and the `.demo` kind gives the chooser something to choose between.
- **Recovery has none of this**, by design: its apps are all in PID 1.
- **A kernel and its modules go together.** The kernel checks a module only by its release,
  so one from an earlier build of ours would load into a later one whose config moved a
  structure it uses, and misbehave. Hence both are in the binary, and each kernel build has an
  ID.

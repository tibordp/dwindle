# To do

Features not built yet. The documents in `docs/` describe the parts that exist; plans go here.
This isn't in any order, and being here doesn't mean it's decided.

## Toolkit

- **Skipping `view` for unchanged props**, when they're `PartialEq`. For now a parent's render
  renders its components too.
- **Subscriptions:** external events (Wi-Fi status, a followed setting) arriving through
  subscriptions, cancelled along with the component, rather than a task waiting on `changes`.
- **Callbacks as closures**, not only `fn` pointers, everywhere: so far a text field's
  `on_change` and the trackpad's `on_gesture` take one. Props then need an explicit comparison.
- **A JSX-like macro**, purely as syntax over the builders.
- **A general canvas:** raw touches and drawing. The sketchpad stands in for now.
- **Pictures turned as the camera held them:** EXIF orientation isn't followed.
- **Snapshot tests:** rendering trees headlessly and comparing them to reference images in the
  repository, with a command to accept intended changes.

## Text

- **Choosing the fonts**, judged on the panel. Ubuntu Light and Hack are placeholders. The
  candidates are Noto Sans, Inter or Atkinson Hyperlegible for the UI. All OFL-licensed.
- **A serif class for reading**, with Literata as the candidate.
- **Smaller fonts for recovery:** a character set per font class, chosen with feature flags.
  Subsets generated with a script (fonttools through `uv`) and committed, so the build needs no
  extra tools.
- **CJK**, perhaps.
- **For a reader app:** hyphenation, justification and paging.

## The keyboard

- **More of a terminal's keys:** PgUp/PgDn, Home/End and F-keys, beside the Esc, Tab, arrows,
  Ctrl and Alt there are now.
- **Long-press for accents:** variants appear over the neighbouring keys, inside the keyboard's
  own area; slide onto one and release.
- **Telling whether a hardware keyboard is attached**, and a USB keyboard to attach. USB host
  mode isn't built, and needs modules built from Amazon's source.
- **The keyboard in a landscape app.** Not decided how; landscape apps get none for now.

## The screen

- **Signage:** something that stays up asleep and updates itself on a schedule, as the calendar
  and weather apps do.

## Apps and the API

- **A test that apps' uids don't collide.** Today's names don't.
- **A macro for interfaces**, in place of the hand-written constants, functions and arms in
  `Connection::dispatch`.
- **Moving Status, Settings, the launcher and Trackpad out of PID 1**, with the interfaces they'd
  need.

## Games

- **Lichess**, as one more opponent in Chess beside two players at one Dwindle, the Dwindle
  itself, and another Dwindle:
  an OAuth token, the Board API's stream of a game's events as NDJSON, and moves sent back in
  UCI's notation, as the other opponents' are. `dwindle-api`'s HTTP client limits a server's
  response in time and size, so a stream that stays open for a whole game needs a way of reading
  the body as it comes.
- **For the toolkit, from writing them:** `PaintCx` can mark a change as feedback but not as
  motion, so a board drawn from its props gets DU rather than A2; the long press's delay isn't
  exported, so Minesweeper has a copy; and a button's label can't be made bigger for a pad of
  keys.

## Chroots

The chroots as built, and how they work, are described in
[docs/architecture.md](docs/architecture.md#chroots).

### After the foundation

- **A process table in Status:** every process, grouped by chroot, dwindle's own and its apps
  in a group of their own, each with its CPU time and memory, and killable, one at a time or a
  chroot at once.

## The terminal

The terminal as built is in [docs/architecture.md](docs/architecture.md#chroots): tabs of chroot
shells and dwindle's prompt, over the terminal keyboard. Still to come, portrait only throughout:

- **Unpacking into a chroot that's there**, from the store, as `chroot import` does; for now the
  Terminal makes a new one from an archive.
- **More distros to make one from**, Debian's among them, which have no ready root filesystem
  for armv7 as Alpine has.
- **The Terminal's settings:** scrollback length, black and white only for the fastest
  refreshes (the grid has it, nothing sets it), and which chroot a new tab opens in. The text
  size is set by pinching.
- **Wrapping lines again** when the terminal gets narrower or wider, for the text already
  written outside full-screen programs; for now they're cut.
- **Mouse reporting,** so that a tap is a click in `htop` or `mc`.
- **Wide characters** taking two cells, and italic slanted.
- **The bell,** shown on its tab.
- **dwindle's prompt hearing the window change size**, which a chroot's shell does.

## The browser

The browser as built is in [docs/architecture.md](docs/architecture.md#the-browser). Still to come:

- **Choosing in a form's lists, boxes and buttons:** for now those are sent as the page has
  them. Forms that send files.
- **SVG pictures,** and tapping a picture that's a link.
- **More of CSS** than whether something shows, and more of `visibility` than hiding all that's
  inside.
- **Character sets** other than UTF-8 and the Western single-byte ones.
- **Cookies kept** past the browser stopping, and refused for a whole public suffix (`co.uk`),
  which needs the list of them.
- **A link to the same place twice** going there again: for now the second does nothing.
- **Back from a file** opened from Files going back to Files.

## Sound and Bluetooth

Agreed on 2026-11-13, for a music player on the Kindle basic 10th generation, which has
Bluetooth and no sound card; the Paperwhite 3 has neither.

**Sound is a facility of PID 1's**, with no ALSA between apps and it:

- An app asks the system API for the output, and has it to itself. It sends plain PCM, at the
  rate it decodes to; PID 1 resamples to the output's rate, applies the volume, and hands it on.
- The samples go through a ring in a sealed memfd, as an app's screen does: a header with the
  app's write position and PID 1's read position, counts of frames that only grow, and an
  eventfd each way for room and for samples. PID 1 clamps the app's position, which it can't
  trust, so a wrong one is silence or a closed stream, never a read outside the ring. The API
  socket carries opening, pausing, resuming, draining and the position played.
  No mixer for now, and no system sounds (a splash, touch feedback): a mixer can come later
  behind the same API.
- A second app asking while one has the output is refused, until the first lets go. The claim
  lasts as long as its handle, so an app that stops or crashes lets go without trying; pausing
  keeps it, and an app gives it up once it's done playing, not at every pause.
- Outputs behind one interface: A2DP to paired headphones first; an ALSA device, such as a
  USB DAC, later, which needs the USB port as a host, which neither Kindle uses yet.
- Decoding is the app's, in its own process, so a bad file can't take PID 1 down.
- One volume, on the system sheet beside the light: the headphones' own through AVRCP's absolute
  volume where they have it, otherwise PID 1 scaling the samples.
- A stream playing holds the system awake, with the screen asleep; pausing lets go.
- For chroots, ALSA's loopback (`snd-aloop`) could make a sound card whose other end PID 1
  reads, if programs there playing sound turns out to matter.

**Bluetooth**, all in PID 1 above the kernel, as Wi-Fi is: our kernel has the core, Classic and
LE, L2CAP and the UART transport; A2DP has never been the kernel's anywhere. In order:

1. ~~**The controller**~~, done 2026-11-13: `bluetooth on` in the shell, `hci0` at 3 Mbaud,
   off for each suspend (docs/architecture.md, Networking). Learned, and still open:
   - The bus's low frequency slows commands about 3.3 times and loses nothing, but A2DP's data
     doesn't keep up at it: a playing stream holds the CPU fast, which holds the bus high
     (docs/architecture.md).
   - Lab126's sleep protocol (`/proc/bluetooth/sleep/proto`) can't be used as it is: while it
     counts the controller as asleep, it turns the UART's flow control off, which stops the
     controller sending until its HOST_WAKE line rises, and that only rises with the
     controller's own sleep mode on (Broadcom's 0xFC27). That sleep mode in turn needs
     BT_WAKE raised before every send, which stock's own stack did and the kernel's line
     discipline doesn't. So while Bluetooth is on, the controller never sleeps.
   - Waking the system from Bluetooth, for a page-turning remote, say, would need the
     controller kept on through a suspend, with HOST_WAKE as a wake source.
2. ~~**Pairing**~~, done 2026-11-13, and a Bluetooth page in Settings, with Bluetooth on as a
   setting, on 2026-11-14; tried with a Bowers & Wilkins Px7 S2e. Still open: the Px7 S2e
   doesn't connect to the Dwindle itself when switched on, though the Dwindle lets it, most
   likely as it calls only the devices it was last used with; the Dwindle calls it as Bluetooth
   comes on, and Settings has Connect.
3. ~~**SDP**~~, done 2026-11-13: the Px7 S2e looks up the source's record before it answers
   AVDTP at all.
4. ~~**A2DP source**~~, done 2026-11-13. Still open: Music had a few dropouts a track, not from
   Wi-Fi (VNC and browsing made no difference), cause not found yet; and the SBC encoder's check
   against ffmpeg (`cargo test -- --ignored sbc`) runs only by hand.
5. **AVRCP:** the headphones' play, pause and skip, and their volume.
6. ~~**The sound API**, and **a music player**~~, done 2026-11-14 (docs/architecture.md, Sound).
   Still to do: the volume on the system sheet, now only the setting `/sound/volume`; Music's
   tracks by their tags, with durations and seeking.

## The kernel

- **More IPv6:** name servers from router advertisements (RDNSS), for a network with no IPv4.
  The kernel already hands those options to whoever listens on netlink (`RTNLGRP_ND_USEROPT`),
  so it's all in PID 1.
- **A battery at its last, asleep.** Our kernel can now have the PMIC's low and critical
  battery interrupts wake it (`max77696-charger.0/power/wakeup`), but nothing turns that on,
  and a wake by a battery that's really low hasn't been seen: the gauge's other alerts share
  the interrupt and might wake it for nothing. Or, as stock does, a waking timer under some
  charge to look at the voltage. Not decided which.
- **Swap in memory, and a VPN:** TUN is built into our kernel, and wants `/dev/net/tun` in a
  chroot's `/dev`. zram isn't built any more: it's in `drivers/staging`, which this tree's
  Kconfig leaves out, so `kernel-in-container.sh` would build its directory by itself again
  (`make M=drivers/staging/zram CONFIG_ZRAM=m CONFIG_XVMALLOC=m`), and `xvmalloc.c` wants a
  `MODULE_LICENSE`, without which loading xvmalloc taints the kernel. Then zram wants a size, a
  swap header written and `swapon`, behind a setting.
- **Waking sooner.** 0.92 s of a wake is the kernel resuming devices one after another: the
  eMMC 322 ms, then Wi-Fi's card and its firmware. `power/async` on the eMMC's devices would
  have them side by side. Not tried: resuming them side by side could break the order things
  suspend in.
- **Saying that the last boot was a panic**, where it's seen: in recovery, from
  `/proc/printkbuf`. Changing the recovery slot on a device waits for approval.
- **Addresses without the MAC in them:** the global address is EUI-64, so every server reached
  sees the Wi-Fi MAC, on every network. Kept for now for being simple and predictable. If it's
  done, stable per-network addresses (RFC 7217) made by dwindle, as 3.0 has no
  `addr_gen_mode`: the advertisements kept for the router and prefix, `autoconf` off, and the
  address a hash of a secret, the network and the prefix. Rather than temporary addresses
  (`CONFIG_IPV6_PRIVACY`), which suit something that mostly connects out, not a server.
- **Bit for bit:** Amazon's kernel built with GCC 4.9.1 and their build strings, to show that
  the booted kernel is theirs but for our changes.


## The Kindle basic, 10th generation

A port to a second device, surveyed read-only on 2026-11-12: a Kindle basic 10th generation
(2019) on firmware 5.18.1.1.1. It's Lab126's "rex" board: an i.MX6SLL, 512 MB, Linux
4.1.15-lab126 (SMP, device tree), with Amazon's source in `Kindle_src_5.18.1.1.1_4769670023`.
Its config rebuilds unchanged, and a module built against it loads: no module signing, only
`MODVERSIONS`.

**The disk.** The eMMC is `mmcblk1`, with a GPT:

| PW3 | KT4 |
|---|---|
| p1, the root, ext3 | p8 `system`, ext3; `/sbin/init` is a shell script, as the shim expects |
| p3, `/var/local` | p9 `cache` |
| p4, the user store | p10 `userdata`, with an MBR of its own and FAT32 at sector 16 |
| the waveform: FAT32 at 0x1c41000, no partition | p2 `wfm`, FAT12, the same `waveform_to_use/*.wrf.gz` |

p1 is an Android boot image (kernel, initramfs, device tree) checked by a signed U-Boot, so
our own kernel comes by kexec, as on the PW3. p3 `keys`, p6 `miscdata` and p7 `snapshot`
(Lab126's snapshot boot, `falcon`) are left alone.

**The differences:**

- **The board, in code:** `KINDLE_10` in `src/board.rs` has the panel's driver, touch
  (protocol A on Amazon's kernel), power, the disk, the waveform's FAT12 partition, Wi-Fi and
  USB.
- **The panel's timings** need measuring again on its driver, `mxc_epdc_v2_fb`.
- **The screen's size:** scaled in the toolkit (`docs/ui.md`, "Panels of other sizes"). Still to
  look at on the panel itself: the games' pixel-exact boards, the dots of `fill_dots`, and
  whether text wants hinting at 167 ppi.
- **USB:** network, drive and serial work through configfs on both kernels, and Trackpad's HID
  on ours, which has `f_hid`.

**Our kernel, in order:**

1. **Build it:** Amazon's 4.1.15 config plus IPv6, TUN, `MODULE_FORCE_LOAD` and configfs
   gadgets, released as `4.1.15-dwindle`, from
   `modules/build-kernel.sh` with a board to build for. Amazon's source leaves out
   `mxc_epdc_fb_lab126.c`, so the panel driver isn't built: the build checks that the CRCs of
   the symbols Amazon's `mxc_epdc_v2_fb.ko` imports are the same in ours.
2. **The panel driver:** read from p1's boot image, out of its initramfs (newc cpio), never
   copied anywhere, and loaded with `MODULE_INIT_IGNORE_MODVERSIONS | IGNORE_VERMAGIC`, which
   `MODULE_FORCE_LOAD` allows, after p2 is mounted read-only at `/mnt/wfm` for its waveform.
3. **kexec:** works by hand, with `kexec PATH`: dwindle comes up on our kernel with the panel,
   touch and Wi-Fi (see `modules/README.md`).
4. **Bring-up on it:** done.
5. **In main:** done: built with `DWINDLE_PLATFORM=rex`, main has our kernel and kexecs
   into it at boot. CI, releases and `scripts/kindle.sh` build for it as for the Paperwhite 3.
6. **Recovery:** done: the recovery build is the KT4's recovery, and stock is removed. Its
   digitizer can't reach the Replace recovery tile's dialog, so recovery's shell has
   `recovery replace`.

Left over: one armed boot from the trial slot ended in a power cycle that wiped its log, and
hasn't happened again; Amazon's panel driver reads its waveform from `/mnt/wfm` itself, which
it might instead ask for as firmware, as our PW3 driver does, so `clean` keeps that folder.

**Powering off on the USB cable doesn't finish.** The PMIC's power-off waits for the cable
to be pulled out, as the PMIC would start the board again. Under Amazon's kernel, in recovery,
the amber LED stays on until then and goes off as the cable comes out; under ours, it stays on
after. Why isn't known: the wait prints the cable's voltage every 200 ms, and with the
watchdog's reset warm (patch 0004) that log is in `/proc/printkbuf` after the next start.


## The Paperwhite 4

dwindle runs on a Kindle Paperwhite 4 (Wi-Fi) since 2026-11-20, on our kernel. Still to do:

- **The Parade touchscreen.** Some Paperwhite 4s have the Kindle basic 10th generation's Parade
  (cyttsp5) touchscreen where this one has a Goodix. Stock asks at I2C address 0x24 for the
  Parade one and loads its driver if it answers, the Goodix one's otherwise; dwindle loads only
  the Goodix driver. The device tree has both.
- **The first install.** Stock leaves 30 MB free on the root, short of main (25 MB) and
  recovery (6 MB) together, so `scripts/kindle.sh install` stops with the root full. It was
  installed by hand: main built without our kernel (16 MB), with stock's `/sbin/init` as
  recovery; then the recovery build from the trial slot, made recovery with its tile; then
  `clean --delete`, and main with our kernel.

## The Kindle 4

dwindle boots on a Kindle 4 (non-touch, yoshi, firmware 4.1.4) since 2026-12-13, on Amazon's
2.6.31 kernel, with stock's sysvinit as recovery. Still to do:

- **The panel's updates.** Areas are sent with `FBIO_EINK_UPDATE_DISPLAY_AREA`, partial or
  full. The driver has a fast effect too: `fx_update_fast`, 2, in the Kindle Touch's
  `einkfb.h` (`modules/yoshi/patches/0001`), untested on the Kindle 4's driver.
- **Links in text focusable**, so that the browser's links can be followed with the arrows and the middle button. A
  text area keeps all four arrows, so only Back leaves it.
- **The terminal with buttons**: once typing has started, Back and the arrows go to the
  shell, so only Home leaves the grid; scrolling back and zooming are touch only.
- **Panning a zoomed page in Paper** is a drag only.
- **Keeping the time through a battery cut.** The clock is set in `rtc0`, the SoC's, which
  keeps it across restarts. Lab126's RTC driver treats the PMIC's, `rtc1`, as the one that
  survives everything and copies it over at boot; whether `rtc0` survives a power-off or an
  empty battery is untested.
- **Our kernel** builds and boots by kexec from the shell (`modules/README.md`). Still to do:
  main kexecing into it at boot; IPv6, TUN, the UTS namespace and the cgroup freezer and
  cpuacct in its config; wario's small patches (timeconst-perl, meminfo, getrandom,
  entropy-no-debit, no-tcpreset) and `dwindle_buffer`; `CLOCK_BOOTTIME` with timerfd,
  `/sys/power/wakeup_count`, `recvmmsg` and `prlimit64`, and the power button as a key; then
  dwindle's workarounds for 2.6.31 moved onto those.

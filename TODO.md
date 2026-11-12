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

- **The board, in code.** The paths and numbers below differ per device. The plan is one
  description per board, picked by the device tree's `compatible` at boot, so that one source
  tree and its tests cover both; only the kernel built into main differs between builds.
- **The panel:** `mxc_epdc_v2_fb`, 600 by 800 at 167 ppi (stride 608). `mxcfb_update_data`
  is 80 bytes (`dither_mode` and `quant_bit` added, the `hist_*` fields moved to the end), so
  `MXCFB_SEND_UPDATE` is `0x4050462E`, and the waveform modes are DU 1, GC16 2, GL16 3, A2 6.
  The layouts and the panel timings need measuring again at the smaller size.
- **The waveform reader** (`src/sys/waveform.rs`): FAT12 as well as FAT32, from p2.
- **Touch:** `cyttsp5_mt` (Parade), event2; `gt9xx` is registered too, for other panels.
- **Power:** a ROHM BD71827 (`bd71827_bat`, `bd71827_ac`, its RTC as rtc0, a power key on
  event1 as well as the SoC's on event0), the light on `/sys/class/backlight/bl` (0-2399, an
  LM3695), LEDs `amber` and `green`. Sleep is `mem`. No hall sensor.
- **Wi-Fi:** a Broadcom 4343W on `bcmdhd`, with cfg80211. Whether it hands EAPOL to our own
  supplicant and takes keys over nl80211 is the biggest unknown. Its firmware and NVRAM stay
  on the device, in `/opt/brcm_4343w`.
- **USB:** the ChipIdea `ci_hdrc` driver in place of `arcotg_udc`, with configfs and
  FunctionFS available. `src/sys/udc.rs` and the GadgetFS patch were written for arcotg.
- **Our kernel:** a full build of 4.1.15 for its `Module.symvers` (MODVERSIONS), IPv6, TUN,
  the gadget changes. kexec has to pass a device tree rather than ATAGs, cope with an SMP
  kernel on one core, and keep clear of the memory `falcon` reserves at 0x9ffc0000.

**In order:**

1. The board description, with the PW3 as the first board and nothing else changed.
2. The KT4 board: panel, waveform, touch, power, store. Main without our kernel (`full`), on
   Amazon's, tried for one boot through the shim, which falls back to Amazon's system until recovery is
   ported.
3. Wi-Fi and USB.
4. Our kernel by kexec, then recovery and its slot.

# To do

What isn't built yet. The documents in `docs/` describe what exists; plans go here. This isn't
in any order, and being here doesn't mean it's decided.

## Toolkit

- **Skipping `view` for unchanged props**, when they're `PartialEq`. For now a parent's render
  renders its components too.
- **Subscriptions:** external events (Wi-Fi status, a followed setting) arriving through
  subscriptions, cancelled along with the component, rather than a task waiting on `changes`.
- **Callbacks as closures**, not only `fn` pointers, everywhere: so far only a text field's
  `on_change` takes one. Props then need an explicit comparison.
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

- **A terminal layout:** Ctrl, Alt, Esc, Tab, arrows, PgUp/PgDn, Home/End and F-keys, with
  latching modifiers (a double tap locks them). Normal fields never get it. For now a terminal
  gets the text layout.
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

In a Games folder in the launcher, with Snake. Each saves the game in progress to its data
directory as it goes, as the sheet can close or kill it at any time. No animations: a move goes
out as a fast update, cleaned up once things settle.

- **Minesweeper:** tap to open a square, hold to flag it; the first tap is never a mine. At the
  80 px touch minimum a board is about 13 by 17 squares.
- **2048:** a swipe moves the tiles, with arrow buttons as well; the tiles jump rather than slide.
- **Sudoku:** puzzles generated with one solution each, rated by the techniques solving them
  takes. Pencil marks, and a pad of 1 to 9 for entering numbers.
- **Chess**, in three modes from the start:
  - two players on one Kindle;
  - against an engine of our own in Rust: alpha-beta search, with how far ahead it looks as
    the difficulty. Not Stockfish, which is GPL-3, C++, and a process to manage;
  - two Kindles on the same network. Each advertises itself with DNS-SD through PID 1's mDNS
    responder, as `_dwindle-chess._tcp`, and finds the others by browsing, which the responder
    doesn't do yet: an interface for apps to advertise and browse, rather than each app on its
    own socket on port 5353. The game goes over TCP between the two apps, starting only once
    the invited player accepts on screen.

  The pieces are Tabler's chess icons, outline for white and filled for black.

  The rules (moves, check, mate, stalemate, castling, en passant, promotion, repetition and the
  50-move rule) are one module, and what makes the other side's moves is another: the player
  at the screen, the engine, or a peer. They're told moves and send them back in UCI notation,
  with offers of a draw, resigning and the other side going away as messages of their own. That
  is the shape of Lichess's Board API, so Lichess can be one more such opponent later: an OAuth
  token, a stream of a game's events as NDJSON, and moves sent back. `dwindle-api`'s HTTP
  client limits what a server sends in time and size, so a stream that stays open for a whole
  game needs a way of reading the body as it comes.

## Chroots

What there is, and how it works, is in [docs/architecture.md](docs/architecture.md#chroots).

### After the foundation

- **The terminal** (below) is where chroots are made and managed on the Kindle itself. Settings
  doesn't show them.
- **A process table in Status:** every process, grouped by chroot, dwindle's own and its apps
  in a group of their own, each with its CPU time and memory, and killable, one at a time or a
  chroot at once.

## The terminal

What there is is in [docs/architecture.md](docs/architecture.md#chroots): tabs of chroot shells
and dwindle's prompt, over the terminal keyboard. Still to come, portrait only throughout:

- **Unpacking into a chroot that's there**, from the store, as `chroot import` does; for now the
  Terminal makes a new one from an archive.
- **More distros to make one from**, Debian's among them, which have no ready root filesystem
  for armv7 as Alpine has.
- **The Terminal's settings:** scrollback length, black and white only for the fastest
  refreshes (the grid has it, nothing sets it), and which chroot a new tab opens in. The text
  size is set by pinching.
- **Wrapping lines again** when the terminal gets narrower or wider, for what's already been
  written outside full-screen programs; for now they're cut.
- **Mouse reporting,** so that a tap is a click in `htop` or `mc`.
- **Wide characters** taking two cells, and italic slanted.
- **The bell,** shown on its tab.
- **dwindle's prompt hearing the window change size**, which a chroot's shell does.

## The browser

What there is is in [docs/architecture.md](docs/architecture.md#the-browser). Still to come:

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
  have them side by side. Not tried: what it could break is the order things suspend in.
- **Saying that the last boot was a panic**, where it's seen: in recovery, from
  `/proc/printkbuf`. Recovery is frozen for now.
- **Addresses without the MAC in them:** the global address is EUI-64, so every server reached
  sees the Wi-Fi MAC, on every network. Kept for now for being simple and predictable. If it's
  done, stable per-network addresses (RFC 7217) made by dwindle, as 3.0 has no
  `addr_gen_mode`: the advertisements kept for the router and prefix, `autoconf` off, and the
  address a hash of a secret, the network and the prefix. Rather than temporary addresses
  (`CONFIG_IPV6_PRIVACY`), which suit something that mostly connects out, not a server.
- **Bit for bit:** Amazon's kernel built with GCC 4.9.1 and their build strings, to show that
  what's booted is theirs but for what's changed.


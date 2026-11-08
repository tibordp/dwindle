# To do

What isn't built yet. The documents in `docs/` describe what exists; plans go here. This isn't
in any order, and being here doesn't mean it's decided.

## Toolkit

- **An `.autofocus()` prop.**
- **Skipping `view` for unchanged props**, when they're `PartialEq`. For now a parent's render
  renders its components too.
- **Subscriptions:** external events (Wi-Fi status, a followed setting) arriving through
  subscriptions, cancelled along with the component, rather than a task waiting on `changes`.
- **Callbacks as closures**, not only `fn` pointers. Props then need an explicit comparison.
- **A JSX-like macro**, purely as syntax over the builders.
- **A general canvas:** raw touches and drawing. The sketchpad stands in for now.
- **Images:** decoding (`png`, `zune-jpeg`) and dithering to 16 greys once, at decode time:
  Floyd–Steinberg for photos, ordered for anything partly redrawn.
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

## Chroots

What there is, and how it works, is in [docs/architecture.md](docs/architecture.md#chroots).

### After the foundation

- **The terminal** (below) is where chroots are made and managed on the Kindle itself. Settings
  doesn't show them.
- **A process table in Status:** every process, grouped by chroot, dwindle's own and its apps
  in a group of their own, each with its CPU time and memory, and killable, one at a time or a
  chroot at once.

## The terminal

An app with control surfaces of its own (tabs, a home screen, settings) rather than a bare grid
with a config file and a multiplexer. Portrait only.

- **Privileged.** Running anything in a chroot is as good as root, whatever user it runs as:
  root in there is the Kindle's, and setuid binaries and file capabilities work as anywhere. So
  `dwindle:chroot`, the interface it uses, is an import like no other app's: the terminal has
  it and is trusted for it, with nothing more guarding it, and no other app gets it by default.
  It offers `list`, `create`, `import` and `export` with progress, `stop`, `remove`, and `spawn`.
- **Sessions are the app's.** `spawn` has PID 1 start the program on a new pty, in a chroot as
  `chroot run` does, or dwindle's own prompt (`repl::serve` over the slave), hand the app the
  master by `SCM_RIGHTS`, and keep nothing. Closing a tab closes the master, which hangs the
  session up; the app ending ends its sessions, as with any terminal emulator. So it keeps
  running when it isn't in front. No exit status: reading the master just ends.
- **`TERM=xterm-256color`**, with what `infocmp xterm-256color` promises as the list of what has
  to work: the VT100 and VT220 core (scroll regions, inserting and deleting, attributes, line
  drawing, cursor and keypad modes), the alternate screen, 256 colours and truecolour, bracketed
  paste, function keys, titles (OSC 0/2, for tab names), and mouse reporting, which gives a tap
  a meaning in `htop` or `mc`. Not sixel, Tektronix or xterm's window operations. `vte` parses;
  the grid is ours. `vttest` and `esctest` run in a chroot.
- **The home screen** lists the chroots: whether each is running, its processes and CPU time,
  its image's size and default user. Tapping one opens a shell in it; from there it can be
  stopped, exported to or imported from a file on the store, removed (its image too, if asked),
  or have its settings changed: default user, writable, and the manifest as toggles. A new one
  is a distro from a short list (Alpine stable and edge, from `latest-releases.yaml`, checked
  against its SHA-256), a size, then create and import with progress, then asking for a user
  to make with `adduser` as root and use by default.
- **A session** is a tab strip (each tab's chroot and title, and the bell), the grid, and a slim
  toolbar: the keyboard, Ctrl, Esc and Tab, font size, copy, paste, and a new tab, which can also
  be dwindle's own prompt. The keyboard is the terminal layout under The keyboard.
- **On e-ink:** what a program writes is gathered for 50-100 ms and drawn as one partial refresh
  of the cells that changed. Typing and echo use the fast black-and-white waveform, and a clean
  grey refresh takes the ghosting away once the screen's been still a moment. Colours are greys,
  with bold; a "fast refresh" setting makes everything black and white, so that every refresh
  can be the fast kind. The cursor is a block that doesn't blink. Scrollback is dragged; output
  arriving meanwhile doesn't pull it to the end, a button does. Font size, by pinching or the
  toolbar, resizes the pty.
- **Its settings:** font size, scrollback length, fast refresh, and which chroot a new tab
  opens in.

## The kernel

- **More IPv6:** name servers from router advertisements (RDNSS), for a network with no IPv4.
- **Addresses without the MAC in them:** the global address is EUI-64, so every server reached
  sees the Wi-Fi MAC, on every network. Kept for now for being simple and predictable. If it's
  done, stable per-network addresses (RFC 7217) made by dwindle, as 3.0 has no
  `addr_gen_mode`: the advertisements kept for the router and prefix, `autoconf` off, and the
  address a hash of a secret, the network and the prefix. Rather than temporary addresses
  (`CONFIG_IPV6_PRIVACY`), which suit something that mostly connects out, not a server.
- **Bit for bit:** Amazon's kernel built with GCC 4.9.1 and their build strings, to show that
  what's booted is theirs but for what's changed.


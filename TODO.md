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

What there is, and how it works, is in [docs/architecture.md](docs/architecture.md#chroots). What's
left of the foundation:

- **A terminal, and streaming, over SSH.** SSH forwarding a terminal properly: what `pty-req`
  says of the terminal and its size, `window-change` as `TIOCSWINSZ`, signals, and the exit
  status. dwindle opens the master and gives the slave to the user, and the helper makes it the
  controlling terminal of a new session; closing the master hangs the session up. Without a
  terminal, `chroot run` gets SSH's stdin as it comes and sends what it writes as it's written,
  rather than once it's ended. So `ssh -t kindle chroot run alpine` is a shell in Alpine.
- **`chroot create NAME SIZE [IMAGE]`:** an empty ext3 image made with `crates/ext3`,
  `Chroots/NAME.ext3` on the store unless given a path, then the entry. Every block is written,
  as FAT has no sparse files: a gigabyte is a gigabyte written, about a minute, with progress.
- **`chroot import NAME TARBALL|URL`:** a `.tar.gz` such as Alpine's minirootfs unpacked into
  it with owners, modes, symlinks and hard links kept, in the chroot's namespace, by the helper,
  as root. Over HTTPS with `fetch`'s client, or from a file.
- **Security xattrs:** `CONFIG_EXT3_FS_SECURITY` is off, so `security.capability` can't be set,
  and what a distro gives capabilities with `setcap` would need to be setuid instead. Turning it
  on in our kernel changes nothing stock's modules use.

### After the foundation

- **The terminal app** is where chroots are made the friendly way: choosing a distro, creating
  its image and importing it, with progress, and then a shell in it. Settings doesn't show them.
- **A process table in Status:** every process, grouped by chroot, dwindle's own and its apps
  in a group of their own, each with its CPU time and memory, and killable, one at a time or a
  chroot at once.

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


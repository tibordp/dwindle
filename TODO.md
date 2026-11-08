# To do

What isn't built yet. The documents in `docs/` describe what exists; plans go here. This isn't
in any order, and being here doesn't mean it's decided.

## Toolkit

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

What there is is in [docs/architecture.md](docs/architecture.md#chroots): tabs of chroot shells
and dwindle's prompt, over the terminal keyboard. Still to come, portrait only throughout:

- **Unpacking into a chroot that's there**, from the store, as `chroot import` does; for now the
  Terminal makes a new one from an archive.
- **More distros to make one from**, Debian's among them, which have no ready root filesystem
  for armv7 as Alpine has.
- **Its settings:** font size, scrollback length, black and white only for the fastest
  refreshes (the grid has it, nothing sets it), and which chroot a new tab opens in. Font size
  by pinching too.
- **Mouse reporting,** so that a tap is a click in `htop` or `mc`.
- **Wide characters** taking two cells, and italic slanted.
- **The bell,** shown on its tab.
- **dwindle's prompt hearing the window change size**, which a chroot's shell does.

## The browser

What there is: pages fetched over HTTPS and shown as text in pages to turn, links, back and
forward, and a page's `<main>` first with the whole page on asking. Still to come:

- **Reader mode:** finding a page's article by itself, where it has no `<main>` or its `<main>`
  holds menus that CSS would hide (Wikipedia's languages and tools).
- **Images**, once the toolkit decodes them (see the toolkit).
- **Links within a page** (`#fragment`), going to where they point; for now they do nothing.
- **Coming back to where you were** in a page, going back to it.
- **Forms:** searches that ask by `GET` first, such as a site's own search box.
- **Opening `.html` files** from Files, through `dwindle:open`.
- **Some CSS:** `display: none` from style sheets, at least.
- **Character sets** named only in the page's `<meta>`; for now it's UTF-8 unless the server
  says Latin-1.
- **Cookies,** for sites that need them to show anything.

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


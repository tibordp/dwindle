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

- **A kiosk app claiming the top edge**, so that the swipe doesn't open the sheet. The way out is
  then SSH, which fits the shell being the admin interface.
- **Signage:** something that stays up asleep and updates itself on a schedule, as the calendar
  and weather apps do.

## Apps and the API

- **A test that apps' uids don't collide.** Today's names don't.
- **A macro for interfaces**, in place of the hand-written constants, functions and arms in
  `Connection::dispatch`.
- **Moving Status, Settings, the launcher and Trackpad out of PID 1**, with the interfaces they'd
  need.

## The kernel

- **IPv6:** a kernel from Amazon's tarball with `CONFIG_IPV6=y`, and no tunnels, boots through
  `kexec`, gets a link-local and a global address on Wi-Fi, and answers pings. The stock Wi-Fi
  modules work with it, though their source isn't in the tarball. Built with no initramfs and
  run with `init=/sbin/dwindle.main`, it's up in 7 to 9 s. Left: main kexecing into it first
  thing at every boot, from a kernel kept on the root, but not recovery, which stays on Amazon's
  kernel; trying sleep, USB and the rest on it first; the build of it kept in `modules/`; dwindle's services listening on IPv6, mDNS's AAAA records
  and DNS asking for them; whether a default route comes from the router; privacy addresses
  (`CONFIG_IPV6_PRIVACY` is off, so the address carries the MAC).
- **Bit for bit:** Amazon's kernel built with GCC 4.9.1 and their build strings, to show that
  what's booted is theirs but for what's changed.


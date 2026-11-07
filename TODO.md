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

A chroot is a Linux userland, such as Alpine's, that dwindle runs programs in, beside its own,
much as WSL runs distros: one kernel, a container that isn't very isolated, and the host's own
userland next to them. It's a part of the system, kept in its settings, not a tool for apps.
This is the foundation; the socket into dwindle, the terminal, SFTP into a chroot and choosing
one by login name come after it. Main only, on our kernel only, which has what it needs: cgroups
v1 and `setns` for mount namespaces. On Amazon's kernel, or in recovery, there are none.

### What a chroot is

- **An entry in settings**, `/chroots/*/…`, named with `settings::name`. A chroot exists when it
  has one; an image with no entry is just a file.
  - `image`: the path to its image, anywhere: on the store, `Chroots/NAME.ext3` by convention, or
    on `/var/local`.
  - `writable`: whether the image is mounted read-write (default yes). A squashfs one never is.
  - `user`: whom programs run as when nobody says, by name in its own `/etc/passwd`; root if none.
  - `mounts/*/…`: its manifest, what's mounted inside it, a directory per mount (below).
- **An image** per chroot, which is the chroot: copy one onto the Kindle and add it, or have
  `chroot create` make one, in `Chroots/` on the store unless told where. ext3 or
  squashfs (zlib), told apart by their magic, not by name. Each chroot gets a loop device of its
  own from `loop1` to `loop7`, as `loop0` is the store's: up to seven at once.
- **Its state** is whether its cgroup has any processes. Nothing else is kept.

### The manifest

What the chroot gets from dwindle, a directory per mount under `/chroots/*/mounts/`, named
however suits: `source`, `target` inside the chroot (each source has one it goes to unless
told), and `readonly`. Nothing is implied, so a chroot without one for `proc` has no `/proc`. A
new entry gets one of each but the last, named after its source.

| Source | Target | What it is |
|---|---|---|
| `proc` | `/proc` | a proc of its own |
| `sys` | `/sys` | sysfs, read-only |
| `dev` | `/dev` | a tmpfs with `null`, `zero`, `full`, `random`, `urandom`, `tty`, and `ptmx` and `pts` bound from dwindle's, and nothing else |
| `tmp` | `/tmp`, `/run` | tmpfs, gone with the chroot |
| `resolv` | `/etc/resolv.conf` | dwindle's, bound read-only, so it follows Wi-Fi |
| `hostname` | `/etc/hostname` | the Kindle's |
| `localtime` | `/etc/localtime` | the time zone from `/time/zone` |
| `store` | `/mnt/store` | the user store, as a slave mount (see USB below); processes get its group |
| an absolute path | as given | any of dwindle's paths, bound |

### Its namespace and cgroup

- **dwindle mounts a cgroup hierarchy at boot**, freezer and cpuacct, at `/var/run/cgroup`, with
  a group per chroot, `chroots/NAME`, made as it's first needed. Every process of a chroot is
  in it, and stays in it: only root outside can move one.
- **Starting a chroot** is starting its first process when its cgroup is empty:
  1. set up a free loop device on the image, read-only if it isn't writable, with
     `LO_FLAGS_AUTOCLEAR`;
  2. the child joins the cgroup and calls `unshare(CLONE_NEWNS)`;
  3. it mounts the image and the manifest, `pivot_root`s into it, and detaches the old root, so
     that the namespace holds the chroot and nothing of the Kindle's;
  4. it becomes the user and execs.

  dwindle closes its end of the loop device once it's mounted, so the device holds the image
  only as long as the namespace does.
- **Any other process** joins it: open `/proc/PID/ns/mnt` for a pid from the cgroup's `tasks`,
  check that the pid is still there (one that came back as something else wouldn't be in the
  cgroup), `setns`, join the cgroup, become the user, exec. It lands at the chroot's `/`. Starts
  and joins of one chroot are one at a time, so two can't start it at once.
- **It ends by itself.** When its last process exits, the kernel tears the namespace down with
  everything mounted in it, and the loop device lets go of the image. Nothing is told; nothing
  needs to be.
- **Stopping one** is freezing its cgroup, sending SIGKILL to everything in `tasks`, and thawing
  it, so that nothing forks in between, then waiting for the cgroup to be empty and the loop
  device to be clear (`/sys/block/loopN/loop` gone). Everything is stopped like this before
  powering off or rebooting, before `/var/local` and the store are unmounted.
- **The work in the child** is done by dwindle's own binary, run as a helper the way an app
  process is, before the PID 1 check in `main`, so that it can allocate, read `/etc/passwd`
  and report what went wrong, and then execs the program.
- The reaper says nothing of reaping a chroot's orphans, which come to PID 1 as any orphan does.

### Who programs run as

- **A user of the chroot's**, by name, from its `/etc/passwd` and `/etc/group`: uid, gid,
  supplementary groups, home and shell. Plus the store's group (1000) when the manifest has
  `store`, as the store is root's and that group's. That's also the group Alpine makes for its
  first user, who so has the store either way. dwindle's apps' uids, from 10000, don't overlap
  with what a distro makes for its users.
- **Root**, which is the Kindle's root, with every capability: nothing stops it doing anything
  outside, writing `mmcblk0` and loading modules included. What keeps it in the chroot is only
  that the namespace has nothing else in it, which root can undo. Programs run as the chroot's
  user unless root is asked for, or the entry's `user` is unset.
- `HOME`, `USER`, `LOGNAME`, `SHELL`, `PATH` and `TERM` are set, the working directory is home,
  and with no command it's the user's shell as a login shell.
- Limits as for an app: `nice`, the memory rlimit, `oom_score_adj` above apps'.

### A terminal for it

- **dwindle mounts devpts at `/dev/pts`** and makes `/dev/ptmx`. There's one instance, as
  `DEVPTS_MULTIPLE_INSTANCES` is off, so chroots share it, through the manifest's `dev`.
- For a program with a terminal, dwindle opens the master, gives the slave to the user, and the
  helper makes it the controlling terminal of a new session. Closing the master hangs the
  session up.
- Without one, it's three pipes.

### In the shell and over SSH

| Command | |
|---|---|
| `chroot` | each: its image, whether it's running, its processes and CPU time |
| `chroot add NAME IMAGE` | an entry for an image that's there, with the default manifest |
| `chroot create NAME SIZE [IMAGE]` | an empty ext3 image, `Chroots/NAME.ext3` on the store unless given a path, then the entry |
| `chroot import NAME TARBALL\|URL` | unpack a root filesystem into it, as Alpine's minirootfs is |
| `chroot run NAME [-u USER\|--root] [CMD…]` | run in it, on a terminal if SSH asked for one, else with SSH's stdin and exit status |
| `chroot stop NAME` | stop everything in it |
| `chroot remove NAME` | the entry, not the image; it has to be stopped |

- **SSH has to forward a terminal properly**: what `pty-req` says of the terminal and its size,
  `window-change` as `TIOCSWINSZ`, and the exit status. So `ssh -t kindle chroot run alpine`
  is a shell in Alpine, and `ssh kindle chroot run alpine -- apk add vim` a command.
- **`chroot create` makes the image with `crates/ext3`**, writing every block, as FAT has no
  sparse files: a gigabyte is a gigabyte written, about a minute, with progress. Its images
  haven't been mounted by the Kindle's own kernel yet, only by a current one.
- **Security xattrs:** `CONFIG_EXT3_FS_SECURITY` is off, so `security.capability` can't be set,
  and what a distro gives capabilities with `setcap` would need to be setuid instead. Turning it
  on in our kernel changes nothing stock's modules use.
- **Importing** unpacks a `.tar.gz` with owners, modes, symlinks and hard links kept, in the
  chroot's namespace, by the helper, as root. Over HTTPS with `fetch`'s client, or from a file.

### The store and USB

Drive mode can't give a computer the store while anything has it, and today it only checks
PID 1's own mounts, which a chroot's namespace isn't in.

- **A running chroot whose image is on the store**, or whose manifest has `store`, holds it, as
  an app importing the store does, since it might be writing. Drive mode refuses while one is
  running, and says which: `chroot stop alpine` first. It doesn't stop them itself.
- **The store is a slave mount inside a chroot**, so that unmounting it in PID 1 reaches the
  chroot's copy too, and fails while something there has a file open on it, rather than leaving
  the FAT filesystem mounted in there while a computer writes the partition.
- An image on the store that's offered to a computer can't be started: "its image is on the
  store, which a computer has".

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


# Releasing

## Versions

dwindle has one version for the whole workspace, in `[workspace.package]` in `Cargo.toml`, by
date: YEAR.MONTH.N, where N counts the month's releases from 0, as `2026.11.0`. A build says
which commit it's from as well, and whether the tree had changes (`status` in the shell), so
a version names a release, and the commit names a build.

## Making a release

```sh
scripts/release.sh
git push origin main v2026.11.0
```

`scripts/release.sh` wants a clean tree on `main`. It sets the next version (this month's
first, or one after this month's last tag), or the one it's given, commits that as "Release
VERSION", and tags the commit `vVERSION`. It pushes nothing. Pushing the tag starts the
release workflow.

## CI

`.github/workflows/ci.yml` runs on every push to `main` and every pull request:

- **Tests** run the libraries' tests, the main build's without our kernel
  (`--no-default-features --features full`), and the recovery build's (`--no-default-features`),
  in the `rust:1-bookworm` image and as root, as `scripts/test.sh` runs them: unpacking a
  chroot's archive keeps who owns what. Warnings fail the build.
- For each platform dwindle supports, wario and rex: **Our kernel** builds the platform's
  kernel and modules (see below), **Tests with our kernel built in** runs the main build's tests
  with them, in the same image, and **The main build for a Dwindle** cross-compiles the main
  build with them, as a release would, and keeps the binary for a week. A platform's main build
  serves every Kindle on it, and its tests go through every board on it.
- **Recovery and the shim for a Dwindle** cross-compiles those two, which are the same on
  every Dwindle. Those builds share `.github/actions/zigbuild` with the release, and fail on
  warnings too, but for the one zig's linker prints about an optimisation setting.
- **Licences** run `cargo deny check licenses sources`: every crate has to be under a licence in
  `deny.toml`, all of which dwindle's GPL-3.0-or-later can be distributed with, from crates.io.
  It also checks that `THIRD-PARTY.md` is the file `scripts/third-party.sh` writes now: every
  crate built in, and its licence's text, from `about.toml` and `about.hbs`. Settings' About
  page in the main build shows it, and a release ships it, so after a change of dependencies,
  run the script and commit the new `THIRD-PARTY.md`.

A release is for every Kindle dwindle supports: a main build for each platform, wario and rex,
with our kernel for it built in, and the recovery build and the shim, which are the same for
both.

`.github/workflows/release.yml` runs for a tag `v*`. It checks that the tag is the workspace's
version, builds both platforms' kernels, then the main builds, recovery and the shim with
`scripts/kindle.sh build` (which checks that the recovery build doesn't depend on our kernel or on `/var/local`),
and packs them with `scripts/package.sh` into a GitHub release:

- `dwindle-VERSION.tar.gz`: `dwindle.main.wario` and `dwindle.main.rex`, `dwindle.recovery`
  and `init`, dwindle's licence, the icons' and the SDMA firmware's, and `THIRD-PARTY.md`.
  `scripts/kindle.sh install` picks the main build for the Kindle it installs on.
- `dwindle-VERSION-kernel-source.tar.gz`: the source of the kernels in the main builds, which
  the GPL version 2 asks to be offered with them: Amazon's `linux-3.0.35.tar.gz` and
  `linux-4.1.15.tar.gz`, and `modules/` as of the release.
- `SHA256SUMS`.

The notes list the commits since the last release.

**The kernel in CI.** The shared step in `.github/actions/kernel` takes a platform. It keeps
Amazon's archive for it in the cache (330 MB for wario's), downloading it from Amazon only when
the cache doesn't have it, and keeps `kernel/out/<platform>` in the cache for as long as nothing
that builds it in `modules/` changes: the shared files, and the platform's directory. Building
the kernel and modules takes the Docker image in `modules/` (Ubuntu 16.04, for Linaro's GCC
4.9), `modules/build-kernel.sh` and `modules/build.sh`.

## Installing a release

`DWINDLE_RELEASE=path/to/dwindle-VERSION scripts/kindle.sh install` installs an unpacked
release's binaries rather than building them; README.md has the rest.

## The website

`site/` is the website, published to GitHub Pages by `.github/workflows/pages.yml` whenever it
changes on main. Its fonts are the ones dwindle draws with. `scripts/screenshots.sh` takes the
screenshots in `site/screenshots/` from a running Dwindle over SSH (`DWINDLE_HOST`, by default
`dwindle.local`): it starts the games from the saves in `scripts/screenshots/`, taps where the
current layout puts things, and puts back the Dwindle's own saves and notes
afterwards. Run it again after a change to the UI, and commit the new pictures.

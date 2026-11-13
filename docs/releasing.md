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
- **Our kernel** builds the kernel and modules (see below), and **Tests with our kernel built
  in** runs the main build's tests with them, in the same image.
- **Licences** run `cargo deny check licenses sources`: every crate has to be under a licence in
  `deny.toml`, all of which dwindle's GPL-3.0-or-later can be distributed with, from crates.io.
  It also checks that `THIRD-PARTY.md` is the file `scripts/third-party.sh` writes now: every
  crate built in, and its licence's text, from `about.toml` and `about.hbs`. Settings' About
  page in the main build shows it, and a release ships it, so after a change of dependencies,
  run the script and commit the new `THIRD-PARTY.md`.

Releases and CI are the Kindle Paperwhite 3's: its kernel, and dwindle built with it. The
Kindle basic 10th generation's main build, with its own kernel (`DWINDLE_BOARD=kindle10`), is
built by hand for now, as the README says.

`.github/workflows/release.yml` runs for a tag `v*`. It checks that the tag is the workspace's
version, builds the kernel, then the main, recovery and shim builds with `scripts/kindle.sh
build` (which checks that the recovery build doesn't depend on our kernel or on `/var/local`),
and packs them with `scripts/package.sh` into a GitHub release:

- `dwindle-VERSION.tar.gz`: `dwindle.main`, `dwindle.recovery` and `init`, dwindle's licence,
  the icons' and the SDMA firmware's, and `THIRD-PARTY.md`.
- `dwindle-VERSION-kernel-source.tar.gz`: the source of the kernel in `dwindle.main`, which
  the GPL version 2 asks to be offered with it: Amazon's `linux-3.0.35.tar.gz` and `modules/`
  as of the release.
- `SHA256SUMS`.

The notes list the commits since the last release.

**The kernel in CI.** The shared step in `.github/actions/kernel` keeps Amazon's 330 MB archive
in the cache, downloading it from Amazon only when the cache doesn't have it, and keeps
`kernel/out` in the cache for as long as nothing in `modules/` changes. Building the kernel
and modules takes the Docker image in `modules/` (Ubuntu 16.04, for Linaro's GCC 4.9),
`modules/build-kernel.sh` and `modules/build.sh`.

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

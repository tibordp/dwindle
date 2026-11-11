#!/bin/sh
# Writes THIRD-PARTY.md: every crate built into dwindle's binaries, under which licence, and
# the licence's text, from about.toml and about.hbs. The main build shows it in Settings, and
# a release ships it; CI checks it's up to date. Run it after changing dependencies. It needs
# cargo-about (cargo install --locked --features cli cargo-about).
set -eu
cd "$(dirname "$0")/.."
cargo about generate --fail about.hbs -o THIRD-PARTY.md

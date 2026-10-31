#!/bin/sh
# Runs the library's tests on Linux in Docker: the code is Linux-only, so
# it doesn't build for the Mac. Named volumes keep the registry and the
# build between runs. Extra arguments go to `cargo test`.
set -e
cd "$(dirname "$0")/.."
exec docker run --rm \
    -v "$PWD":/src:ro \
    -v dwindle-cargo-registry:/usr/local/cargo/registry \
    -v dwindle-test-target:/target \
    -e CARGO_TARGET_DIR=/target \
    -w /src \
    rust:1-bookworm \
    cargo test --lib "$@"

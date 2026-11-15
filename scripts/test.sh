#!/bin/sh
# Runs the library's tests on Linux in Docker: the code is Linux-only, so
# it doesn't build for the Mac. Named volumes keep the registry and the
# build between runs. Extra arguments go to `cargo test`. It tests the main
# build with our kernel from kernel/out/<platform> built in (DWINDLE_PLATFORM, wario if
# it's not set), the main build without our kernel (`full`), and the recovery build
# (docs/recovery.md), each in a target of its own.
set -e
cd "$(dirname "$0")/.."
run() {
    target=$1
    shift
    docker run --rm \
        -v "$PWD":/src:ro \
        -v dwindle-cargo-registry:/usr/local/cargo/registry \
        -v "$target":/target \
        -e CARGO_TARGET_DIR=/target \
        -e DWINDLE_PLATFORM \
        -w /src \
        rust:1-bookworm \
        cargo test --lib "$@"
}
run dwindle-test-target --workspace --exclude dwindle-shim --exclude dwindle-sim "$@"
run dwindle-test-target-full --no-default-features --features full "$@"
run dwindle-test-target-recovery --no-default-features "$@"

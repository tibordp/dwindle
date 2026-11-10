#!/bin/sh
# Runs the library's tests on Linux in Docker: the code is Linux-only, so
# it doesn't build for the Mac. Named volumes keep the registry and the
# build between runs. Extra arguments go to `cargo test`. It tests the main
# build, which has our kernel in it from kernel/out, the same without it
# (`full`), and the recovery build (docs/recovery.md), each in its own target.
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
        -w /src \
        rust:1-bookworm \
        cargo test --lib "$@"
}
run dwindle-test-target --workspace --exclude dwindle-shim --exclude dwindle-sim "$@"
run dwindle-test-target-full --no-default-features --features full "$@"
run dwindle-test-target-recovery --no-default-features "$@"

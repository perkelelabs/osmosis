#!/usr/bin/env bash
# Builds in Podman: scripts/build.sh [static|test|clippy|fmt]. static -> build/osmosis
set -euo pipefail
cd "$(dirname "$0")/.."
image=docker.io/library/rust:1-alpine
run() {
    podman run --rm --security-opt label=disable -v "$PWD:/src" -w /src \
        -v osmosis-target:/target -v osmosis-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target \
        "$image" sh -ec "apk add -q git musl-dev; git config --global --add safe.directory '*'; $1"
}
case ${1:-static} in
static) run 'cargo build --release --locked; mkdir -p build; cp /target/release/osmosis build/' ;;
test) run 'cargo test --locked' ;;
clippy) run 'rustup component add clippy; cargo clippy --all-targets --locked -- -D warnings' ;;
fmt) run 'rustup component add rustfmt; cargo fmt' ;;
*) echo "usage: scripts/build.sh [static|test|clippy|fmt]" >&2; exit 2 ;;
esac

#!/usr/bin/env bash
# Builds in Podman: scripts/build.sh [static|test|clippy|fmt|fmt-check]. static -> build/osmosis
set -euo pipefail
cd "$(dirname "$0")/.."
image=docker.io/library/rust:1-alpine
ca=()
if [[ -r /etc/ssl/certs/ca-certificates.crt ]]; then
    ca=(
        -v /etc/ssl/certs/ca-certificates.crt:/etc/ssl/certs/ca-certificates.crt:ro
        -e SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
        -e CURL_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt
        -e CARGO_HTTP_CAINFO=/etc/ssl/certs/ca-certificates.crt
    )
fi
git_mount=()
if [[ -f .git ]] && common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null); then
    git_mount=(-v "$common:$common:ro")
fi
run() {
    local cmd=$1
    shift
    podman run --rm --security-opt label=disable ${ca[@]+"${ca[@]}"} ${git_mount[@]+"${git_mount[@]}"} \
        -v "$PWD:/src" -w /src \
        -v osmosis-target:/target -v osmosis-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target \
        "$image" sh -ec "apk add -q git musl-dev; git config --global --add safe.directory '*'; $cmd" -- "$@"
}
case ${1:-static} in
# With glibc: the malloc of musl takes five times the power when threads use it.
static)
    target=x86_64-unknown-linux-gnu
    podman run --rm --security-opt label=disable ${ca[@]+"${ca[@]}"} ${git_mount[@]+"${git_mount[@]}"} \
        -v "$PWD:/src" -w /src \
        -v osmosis-target-gnu:/target -v osmosis-cargo:/usr/local/cargo/registry -e CARGO_TARGET_DIR=/target \
        -e RUSTFLAGS='-C target-feature=+crt-static' docker.io/library/rust:1-slim \
        sh -ec "cargo build --release --locked --target $target; mkdir -p build; cp /target/$target/release/osmosis build/"
    ;;
test)
    shift
    run 'cargo test --locked "$@"' "$@"
    ;;
clippy) run 'rustup component add clippy; cargo clippy --all-targets --locked -- -D warnings' ;;
fmt) run 'rustup component add rustfmt; cargo fmt' ;;
fmt-check) run 'rustup component add rustfmt; cargo fmt --check -- --files-with-diff' ;;
*) echo "usage: scripts/build.sh [static|test|clippy|fmt|fmt-check]" >&2; exit 2 ;;
esac

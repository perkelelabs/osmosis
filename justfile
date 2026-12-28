# Entry points for the build, test and install scripts (docs/keep.md, docs/sync.md).
# `just` lists the recipes. Linux builds, tests and checks run in Podman (scripts/build.sh).

# Recipes run in bash whatever the caller's shell is (zsh does not split unquoted words), and
# get their arguments unchanged as "$@".
set shell := ["bash", "-euo", "pipefail", "-c"]
set positional-arguments

[private]
default:
    @just --list

# Build the static Linux binary in Podman -> build/osmosis
[linux]
build:
    scripts/build.sh static

# Build the release binary natively with cargo -> build/osmosis
[macos]
build:
    cargo build --release --locked
    mkdir -p build
    cp target/release/osmosis build/osmosis

# Run the unit and integration tests in Podman (pass optional cargo test args)
[linux]
test *args:
    scripts/build.sh test "$@"

# Run the unit and integration tests with cargo (pass optional cargo test args)
[macos]
test *args:
    cargo test --locked "$@"

# Run the KVM power-cut tests in Podman; needs /dev/kvm (args: [machines] [seconds] [seed] [fsync])
[linux]
test-power *args: build
    tests/power/run.sh "$@"

# Run formatting check and clippy in Podman with warnings as errors
[linux]
lint: fmt-check
    scripts/build.sh clippy

# Run formatting check and clippy with cargo
[macos]
lint: fmt-check
    cargo clippy --all-targets --locked -- -D warnings

# Format the Rust sources in Podman
[linux]
fmt:
    scripts/build.sh fmt

# Format the Rust sources
[macos]
fmt:
    cargo fmt

# List the Rust files that `cargo fmt` would change (in Podman)
[linux]
fmt-check:
    scripts/build.sh fmt-check

# List the Rust files that `cargo fmt` would change
[macos]
fmt-check:
    cargo fmt --check -- --files-with-diff

# Build and install osmosis (default: binary + keep timer; `sync`: binary + live sync service)
[linux]
install mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    case "$1" in
        "")
            "{{ just_executable() }}" build
            scripts/install.sh
            ;;
        sync)
            "{{ just_executable() }}" build
            scripts/install-sync.sh
            ;;
        *)
            echo "usage: just install [sync]" >&2
            exit 2
            ;;
    esac

# Build and install ~/.local/bin/osmosis
[macos]
install: build
    mkdir -p ~/.local/bin
    install -m755 build/osmosis ~/.local/bin/osmosis

# Build and update osmosis on both a koppi peer and this computer's osmosis-sync service
[linux]
update koppi:
    scripts/update.sh "$1"

# Remove osmosis binaries and systemd units from this machine (keeps config, cache and state)
[linux]
uninstall:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Removes osmosis binaries and systemd user units."
    echo "Keeps:"
    echo "  config: ~/.config/osmosis"
    echo "  cache:  ~/.cache/osmosis"
    echo "  state:  ~/.local/state/osmosis"
    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user disable --now osmosis-sync.service 2>/dev/null || true
        systemctl --user disable --now osmosis.timer 2>/dev/null || true
    fi
    rm -f ~/.local/bin/osmosis ~/.config/systemd/user/osmosis-sync.service
    if [[ -e /usr/local/bin/osmosis || -e /etc/systemd/user/osmosis.service || -e /etc/systemd/user/osmosis.timer ]]; then
        sudo rm -f /usr/local/bin/osmosis /etc/systemd/user/osmosis.service /etc/systemd/user/osmosis.timer
    fi
    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user daemon-reload 2>/dev/null || true
    fi

# Remove ~/.local/bin/osmosis from this machine (keeps config, cache and state)
[macos]
uninstall:
    rm -f ~/.local/bin/osmosis

# Remove build/ and target/
clean:
    rm -rf build target

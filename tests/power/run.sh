#!/usr/bin/env bash
# Power cuts: a virtual machine in Podman works with osmosis and is killed, again and again. Needs /dev/kvm.
#   tests/power/run.sh [machines at a time] [seconds] [seed] [core.fsync of git]
# The default of git, which does not make its loose objects sure, is `committed,-loose-object`.
set -euo pipefail
cd "$(dirname "$0")"
podman build -q -t localhost/osmosis-power . >/dev/null
exec podman run --rm --security-opt label=disable --device /dev/kvm -v "$PWD:/w:ro" \
    -v "$PWD/../../build/osmosis:/osmosis:ro" localhost/osmosis-power \
    python3 -B /w/host.py osmosis "${1:-2}" "${2:-60}" "${3:-1}" "${4:-committed,-loose-object}"

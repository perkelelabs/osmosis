#!/usr/bin/env bash
# Builds osmosis and puts it on both computers at once: scripts/update.sh <koppi>
# Runs on the computer with the service osmosis-sync. Two versions do not talk to each other. Can run again.
set -euo pipefail
cd "$(dirname "$0")/.."
koppi=${1:?usage: scripts/update.sh <koppi>}
scripts/build.sh static
koppi run "$koppi" -- sh -c 'cat > /tmp/osmosis.new && test -s /tmp/osmosis.new &&
  sudo install -m755 /tmp/osmosis.new /usr/local/bin/osmosis && rm /tmp/osmosis.new' < build/osmosis
scripts/install-sync.sh

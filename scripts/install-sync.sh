#!/usr/bin/env bash
# Installs build/osmosis and the sync for the user of this computer. Can run again.
# The other computer only needs the program (scripts/install.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
install -Dm755 build/osmosis ~/.local/bin/osmosis
install -Dm644 -t ~/.config/systemd/user systemd/osmosis-sync.service
systemctl --user daemon-reload
systemctl --user enable osmosis-sync.service
systemctl --user restart osmosis-sync.service

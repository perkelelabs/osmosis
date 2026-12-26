#!/usr/bin/env bash
# Installs build/osmosis and its timer on this computer. Can run again.
set -euo pipefail
cd "$(dirname "$0")/.."
sudo install -m755 build/osmosis /usr/local/bin/osmosis
sudo install -m644 -t /etc/systemd/user systemd/osmosis.service systemd/osmosis.timer
systemctl --user daemon-reload
systemctl --user enable --now osmosis.timer

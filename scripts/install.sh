#!/usr/bin/env bash
# Installs build/tandem and its timer on this computer. Can run again.
set -euo pipefail
cd "$(dirname "$0")/.."
sudo install -m755 build/tandem /usr/local/bin/tandem
sudo install -m644 -t /etc/systemd/user systemd/tandem.service systemd/tandem.timer
systemctl --user daemon-reload
systemctl --user enable --now tandem.timer

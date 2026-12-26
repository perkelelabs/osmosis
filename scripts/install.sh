#!/usr/bin/env bash
# Installs build/tandem and its timer for this user. Can run again.
set -euo pipefail
cd "$(dirname "$0")/.."
install -Dm755 build/tandem ~/.local/bin/tandem
install -Dm644 -t ~/.config/systemd/user systemd/tandem.service systemd/tandem.timer
systemctl --user daemon-reload
systemctl --user enable --now tandem.timer

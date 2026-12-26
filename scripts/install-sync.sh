#!/usr/bin/env bash
# Installs build/tandem and the timer of the sync for the user of this computer. Can run again.
# The other computer only needs the program (scripts/install.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
install -Dm755 build/tandem ~/.local/bin/tandem
install -Dm644 -t ~/.config/systemd/user systemd/tandem-sync.service systemd/tandem-sync.timer
systemctl --user daemon-reload
systemctl --user enable --now tandem-sync.timer

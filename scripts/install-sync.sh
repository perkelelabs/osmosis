#!/usr/bin/env bash
# Installs build/tandem and the sync for the user of this computer. Can run again.
# The other computer only needs the program (scripts/install.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
install -Dm755 build/tandem ~/.local/bin/tandem
install -Dm644 -t ~/.config/systemd/user systemd/tandem-sync.service
systemctl --user daemon-reload
systemctl --user enable tandem-sync.service
systemctl --user restart tandem-sync.service

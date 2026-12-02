#!/bin/bash
# Restore the stock greetd config and PAM file and remove the Rubix session.
# Run with sudo. Does not touch /var/lib/rubixGreeter unless --purge is given.
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    echo "run with sudo" >&2
    exit 1
fi
backupDir=/etc/greetd/backup

systemctl disable greetd.service 2>/dev/null || true
[[ -f $backupDir/config.toml ]] && install -m 0644 "$backupDir/config.toml" /etc/greetd/config.toml
[[ -f $backupDir/pam.greetd ]] && install -m 0644 "$backupDir/pam.greetd" /etc/pam.d/greetd
rm -f /usr/local/bin/rubixSession /usr/share/wayland-sessions/rubix.desktop
[[ ${1:-} == --purge ]] && rm -rf /var/lib/rubixGreeter /var/log/regreet /var/cache/rubixGreeter

echo "Restored. Re-enable the console login with: sudo systemctl enable getty@tty1.service"

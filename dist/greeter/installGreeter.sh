#!/bin/bash
# Install the greetd login screen for Rubix. Run with sudo from this directory:
#   sudo ./installGreeter.sh
# Does NOT enable greetd; the enable commands are printed at the end.
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
    echo "run with sudo" >&2
    exit 1
fi
userName=${SUDO_USER:?run via sudo, not as a root login}
srcDir=$(cd "$(dirname "$0")" && pwd)
greeterDir=/var/lib/rubixGreeter
backupDir=/etc/greetd/backup

mkdir -p "$backupDir"
[[ -f /etc/greetd/config.toml && ! -f $backupDir/config.toml ]] && cp -p /etc/greetd/config.toml "$backupDir/config.toml"
[[ -f /etc/pam.d/greetd && ! -f $backupDir/pam.greetd ]] && cp -p /etc/pam.d/greetd "$backupDir/pam.greetd"

install -d -o "$userName" -g greeter -m 2750 "$greeterDir" "$greeterDir/config" "$greeterDir/config/rubix"
install -d -o greeter -g greeter -m 0755 /var/log/regreet
install -d -o greeter -g greeter -m 0700 /var/cache/rubixGreeter

sed "s/@USER@/$userName/" "$srcDir/config.toml" >/etc/greetd/config.toml
chmod 0644 /etc/greetd/config.toml
install -m 0644 "$srcDir/pam.greetd" /etc/pam.d/greetd
install -m 0755 "$srcDir/rubixSession" /usr/local/bin/rubixSession
# The boot lock screen (separate repo); its PAM service checks the password and
# unlocks the login keyring.
loginDir=/home/$userName/Projects/rubixLogin
if [[ -x $loginDir/target/release/rubixLogin ]]; then
    install -m 0755 "$loginDir/target/release/rubixLogin" /usr/local/bin/rubixLogin
    install -m 0644 "$loginDir/dist/pam.rubixLogin" /etc/pam.d/rubixlogin
else
    echo "warning: build $loginDir first (cargo build --release); the boot lock needs it" >&2
fi
install -d /usr/share/wayland-sessions
install -m 0644 "$srcDir/rubix.desktop" /usr/share/wayland-sessions/rubix.desktop

sudo -u "$userName" "/home/$userName/Scripts/rubixTheme.py" --only regreet || true
sudo -u "$userName" "/home/$userName/Scripts/rubixGreeterSync.py"

cat <<MSG
Installed. greetd is NOT enabled. To switch on:
  sudo systemctl disable getty@tty1.service   # only if it is enabled
  sudo systemctl enable greetd.service
Takes effect at the next boot (or: sudo systemctl start greetd, which ends the
current VT1 session). Optional: apply zprofile.patch to ~/.zprofile first
(cd ~/dotfiles && patch -p1 < $srcDir/zprofile.patch) so a greetd session does
not also try the tty1 launcher.
Fallback: Ctrl+Alt+F2 for a tty login, or sudo ./uninstallGreeter.sh.
MSG

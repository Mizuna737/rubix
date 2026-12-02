# Rubix greetd login screen

greetd runs `rubix --greeter -- regreet ...` as user `greeter` on VT1. The
card is transparent around the wallpaper Rubix draws; picking the Rubix
session runs `/usr/local/bin/rubixSession`.

Files: `config.toml` (greetd), `pam.greetd` (stock plus gnome-keyring),
`rubixSession` + `rubix.desktop` (session), `regreet.toml` (reference copy; the
live one is generated), `zprofile.patch` (optional), install/uninstall scripts.

## Install
    sudo ./installGreeter.sh
Backs up the stock greetd config and PAM file to /etc/greetd/backup, creates
/var/lib/rubixGreeter, and runs `~/Scripts/rubixGreeterSync.py`. It does not
enable greetd. Apply the .zprofile patch so greetd sessions skip the tty1
launcher (`RUBIX_SESSION` marker): `cd ~/dotfiles && patch -p1 < dist/greeter/zprofile.patch`.
The Awesome xsession (`/usr/share/xsessions/awesome.desktop`) already exists and
shows up in regreet's session list.

## Enable
    sudo systemctl disable getty@tty1.service   # if enabled
    sudo systemctl enable greetd.service
then reboot.

## Fallback
Ctrl+Alt+F2 gives a tty login. To undo: `sudo systemctl disable greetd`, then
`sudo ./uninstallGreeter.sh` and re-enable getty@tty1.

## Theme sync
`rubixTheme.py` has a `regreet` target that writes `~/.cache/rubix/regreet.css`
and, when /var/lib/rubixGreeter exists, runs `rubixGreeterSync.py`, which copies
the stylesheet, the wallpaper currently on screen, and a greeter Rubix config
built from yours (outputs, decoration; no keybinds or bar). Run
`rubixGreeterSync.py` by hand after installing a new Rubix build, since the
greeter uses its own copy of the binary. Test staging with `--dest DIR`.

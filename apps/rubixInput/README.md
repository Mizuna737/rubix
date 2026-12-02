# rubixInput

GTK4 app for editing Rubix input bindings over the compositor's IPC socket
(`$XDG_RUNTIME_DIR/rubix.sock`). It never edits config files itself; every write goes through
Rubix. See `docs/rubixInput.md` for the contract and the UI spec.

    cargo build -p rubixInput
    cargo run -p rubixInput      # needs a running Rubix new enough to serve get_device_schematic

Install `rubixInput.desktop` next to the binary on `$PATH` to launch it from a menu.

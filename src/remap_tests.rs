use super::*;
use crate::evdev_keys::key_code;

fn k(name: &str) -> u16 {
    key_code(name).unwrap()
}

fn config(toml_text: &str) -> (RemapConfig, Vec<String>) {
    let raw: RawRemap = toml::from_str(toml_text).unwrap();
    let mut problems = Vec::new();
    let cfg = RemapConfig::from_raw(raw, &mut problems);
    (cfg, problems)
}

const TARTARUS: DeviceIdent = DeviceIdent { vendor: 0x1532, product: 0x0244, name: "Razer Razer Tartarus Pro Keyboard" };
const OTHER: DeviceIdent = DeviceIdent { vendor: 0x3554, product: 0xfa09, name: "Compx 2.4G Wireless Receiver" };

#[test]
fn device_table_beats_global_and_unlisted_keys_fall_through() {
    let (cfg, problems) = config(
        r#"
        [global]
        capslock = "grave"
        leftalt = "leftctrl"
        [device."1532:0244"]
        leftalt = "leftshift"
        "#,
    );
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(cfg.resolve(Some(&TARTARUS), k("leftalt")), k("leftshift"));
    assert_eq!(cfg.resolve(Some(&TARTARUS), k("capslock")), k("grave"));
    assert_eq!(cfg.resolve(Some(&OTHER), k("leftalt")), k("leftctrl"));
    assert_eq!(cfg.resolve(None, k("capslock")), k("grave"));
    assert_eq!(cfg.resolve(Some(&OTHER), k("a")), k("a"));
}

#[test]
fn identity_entry_opts_a_device_out_of_a_global_remap() {
    let (cfg, _) = config("[global]\ncapslock = \"grave\"\n[device.\"1532:0244\"]\ncapslock = \"capslock\"\n");
    assert_eq!(cfg.resolve(Some(&TARTARUS), k("capslock")), k("capslock"));
    assert_eq!(cfg.resolve(Some(&OTHER), k("capslock")), k("grave"));
}

#[test]
fn remap_is_one_step_not_transitive() {
    let (cfg, _) = config("[global]\ncapslock = \"grave\"\ngrave = \"esc\"\n");
    assert_eq!(cfg.resolve(None, k("capslock")), k("grave"));
    assert_eq!(cfg.resolve(None, k("grave")), k("esc"));
}

#[test]
fn id_selector_beats_name_selector() {
    let (cfg, _) = config(
        "[device.\"name:tartarus\"]\na = \"b\"\n[device.\"1532:0244\"]\na = \"c\"\n[device.\"name:razer\"]\nz = \"x\"\n",
    );
    assert_eq!(cfg.resolve(Some(&TARTARUS), k("a")), k("c"));
    assert_eq!(cfg.resolve(Some(&TARTARUS), k("z")), k("x"));
}

#[test]
fn bad_entries_are_reported_and_skipped() {
    let (cfg, problems) = config("[global]\nnope = \"a\"\nb = \"nope\"\nc = \"d\"\n[device.\"zz\"]\na = \"b\"\n");
    assert_eq!(problems.len(), 3, "{problems:?}");
    assert_eq!(cfg.global.len(), 1);
    assert!(cfg.devices.is_empty());
}

#[test]
fn release_uses_the_key_that_was_pressed_even_after_a_remap_change() {
    let (before, _) = config("[global]\ncapslock = \"grave\"\n");
    let (after, _) = config("[global]\ncapslock = \"esc\"\n");
    let mut held = HeldKeys::default();
    let caps = k("capslock");
    assert_eq!(held.translate("event7", caps, true, |c| before.resolve(None, c)), k("grave"));
    assert_eq!(held.translate("event7", caps, false, |c| after.resolve(None, c)), k("grave"));
    // The next press sees the new config.
    assert_eq!(held.translate("event7", caps, true, |c| after.resolve(None, c)), k("esc"));
}

#[test]
fn unmatched_release_passes_through_and_removed_devices_are_forgotten() {
    let mut held = HeldKeys::default();
    assert_eq!(held.translate("event7", 30, false, |_| 99), 30);
    held.translate("event7", 30, true, |_| 99);
    held.forget_source("event7");
    assert_eq!(held.translate("event7", 30, false, |_| 99), 30);
}

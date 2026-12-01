use super::*;

fn profile(text: &str, user: bool) -> DeviceProfile {
    let mut problems = Vec::new();
    let p = DeviceProfile::parse(text, user, &mut problems, "test").unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    p
}

#[test]
fn shipped_profiles_parse_cleanly_and_match_max_devices() {
    let (profiles, problems) = DeviceProfiles::load(None);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(profiles.find(0x1532, 0x0244, "x").unwrap().name, "Razer Tartarus Pro");
    let mouse = profiles.find(0x1b1c, 0x2b00, "x").unwrap();
    assert_eq!(mouse.kind, DeviceKind::Mouse);
    assert_eq!(mouse.keys.iter().filter(|k| k.code >= 2 && k.code <= 13).count(), 12);
    assert!(profiles.find(0x3554, 0xfa09, "x").is_some());
    assert!(profiles.find(0x1234, 0x5678, "x").is_none());
}

#[test]
fn user_profile_beats_builtin_and_name_constraint_beats_plain() {
    let builtin = profile("ids = [\"1532:0244\"]\nname = \"builtin\"\n", false);
    let user = profile("ids = [\"1532:0244\"]\nname = \"user\"\n", true);
    let named = profile("ids = [\"1532:0244\"]\nname = \"named\"\nname_contains = \"Tartarus\"\n", false);
    let set = DeviceProfiles { profiles: vec![builtin.clone(), named.clone()] };
    assert_eq!(set.find(0x1532, 0x244, "Razer Tartarus").unwrap().name, "named");
    assert_eq!(set.find(0x1532, 0x244, "Other").unwrap().name, "builtin");
    let set = DeviceProfiles { profiles: vec![builtin, user, named] };
    assert_eq!(set.find(0x1532, 0x244, "Razer Tartarus").unwrap().name, "user");
}

#[test]
fn unknown_keys_and_unmatchable_profiles_are_reported() {
    let mut problems = Vec::new();
    let p = DeviceProfile::parse("ids = [\"1:2\"]\nname = \"n\"\n[[key]]\nkey = \"bogus\"\nx = 0\ny = 0\n", false, &mut problems, "t").unwrap();
    assert!(p.keys.is_empty());
    assert_eq!(problems.len(), 1);
    assert!(DeviceProfile::parse("name = \"n\"\n", false, &mut problems, "t").is_none());
}

#[test]
fn the_tartarus_profile_maps_twenty_analog_axes() {
    let (profiles, _) = DeviceProfiles::load(None);
    let p = profiles.axes_for(0x1532, 0x0244, "Razer Tartarus Pro (analog)").unwrap();
    assert_eq!(p.axes.len(), 20);
    assert_eq!(p.axes.iter().map(|a| a.abs_code).collect::<Vec<_>>(), (27..=46).collect::<Vec<u16>>());
    assert_eq!(p.axes.last().unwrap().key, "space");
    assert!(p.axes.iter().all(|a| p.keys.iter().any(|k| k.code == a.key_code)), "every axis key is on the schematic");
}

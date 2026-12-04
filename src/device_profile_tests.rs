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

fn data(keys: &[(&str, f32, f32, f32, f32)]) -> ProfileData {
    ProfileData {
        ids: vec!["1532:0244".into()],
        name: "Pad".into(),
        kind: DeviceKind::Keypad,
        name_contains: None,
        keys: keys
            .iter()
            .map(|&(key, x, y, w, h)| KeyData { key: key.into(), x, y, w, h, shape: KeyShape::Rect, label: None })
            .collect(),
        axes: None,
    }
}

#[test]
fn validation_rejects_duplicates_bad_sizes_and_ids() {
    assert!(data(&[("a", 0.0, 0.0, 1.0, 1.0), ("b", 1.5, 0.0, 2.0, 1.0)]).problems().is_empty());
    assert_eq!(data(&[("a", 0.0, 0.0, 1.0, 1.0), ("KEY_A", 1.0, 0.0, 1.0, 1.0)]).problems().len(), 1);
    assert_eq!(data(&[("a", 0.0, 0.0, 0.0, 1.0)]).problems().len(), 1);
    assert_eq!(data(&[("a", 0.0, 0.0, 1.0, 20.5)]).problems().len(), 1);
    assert_eq!(data(&[("nonsense", 0.0, 0.0, 1.0, 1.0)]).problems().len(), 1);
    let mut d = data(&[]);
    d.ids = vec!["zz:1".into(), "12345:1".into(), "1:2".into()];
    assert_eq!(d.problems().len(), 2);
    d.ids.clear();
    assert_eq!(d.problems().len(), 1);
    d.name_contains = Some("pad".into());
    assert!(d.problems().is_empty());
}

#[test]
fn written_profile_parses_back_identically() {
    let mut d = data(&[("a", 0.0, 0.25, 1.0, 1.0), ("b", 1.5, 0.0, 2.0, 1.0)]);
    d.keys[1].label = Some("Bee".into());
    d.keys[1].shape = KeyShape::Wheel;
    let axes = vec![AxisData { code: 27, key: "a".into() }];
    let text = d.to_toml(&axes).unwrap();
    let back = ProfileData::from_profile(&profile(&text, true));
    d.axes = Some(axes);
    assert_eq!(back, d);
    let empty = data(&[("a", 0.0, 0.0, 1.0, 1.0)]);
    let back = ProfileData::from_profile(&profile(&empty.to_toml(&[]).unwrap(), true));
    assert_eq!(back.keys, empty.keys);
}

#[test]
fn suggested_profile_lays_keys_out_in_rows_of_eight() {
    let keys: Vec<String> = (0..10).map(|i| format!("f{}", i + 1)).collect();
    let s = suggest_profile("Pad", 0x1532, 0x0244, &keys, false, true);
    assert_eq!(s.ids, vec!["1532:0244".to_owned()]);
    assert_eq!(s.kind, DeviceKind::Mouse);
    assert_eq!((s.keys[7].x, s.keys[7].y, s.keys[8].x, s.keys[8].y), (7.0, 0.0, 0.0, 1.0));
    assert!(s.problems().is_empty());
}

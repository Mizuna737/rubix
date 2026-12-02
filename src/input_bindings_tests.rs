use super::*;

fn vmods() -> VirtualMods {
    let mut problems = Vec::new();
    let mods = VirtualMods::from_raw(
        HashMap::from([("f17".to_string(), "M5".to_string()), ("f18".to_string(), "M6".to_string())]),
        &mut problems,
    );
    assert!(problems.is_empty(), "{problems:?}");
    mods
}

fn device(vendor: u16, product: u16, name: &'static str, profile: Option<&'static str>) -> DeviceFacts<'static> {
    DeviceFacts { ident: DeviceIdent { vendor, product, name }, profile }
}

#[test]
fn selectors_parse_ids_names_and_profile_names() {
    assert_eq!(
        BindingSelector::parse("1532:0244"),
        Some(BindingSelector::Device(DeviceSelector::Id { vendor: 0x1532, product: 0x0244 }))
    );
    assert!(matches!(BindingSelector::parse("name:Tartarus"), Some(BindingSelector::Device(DeviceSelector::Name(_)))));
    assert_eq!(BindingSelector::parse("Razer Tartarus V2"), Some(BindingSelector::Profile("razer tartarus v2".into())));
    assert_eq!(BindingSelector::parse("name:"), None);
    assert_eq!(BindingSelector::parse("zz:yy"), None);
    assert_eq!(BindingSelector::parse(" "), None);
}

#[test]
fn selectors_match_their_own_device_only() {
    let d = device(0x1532, 0x0244, "Razer Tartarus V2", Some("Razer Tartarus V2"));
    assert!(BindingSelector::parse("1532:0244").unwrap().matches(&d));
    assert!(BindingSelector::parse("name:tartarus").unwrap().matches(&d));
    assert!(BindingSelector::parse("razer tartarus v2").unwrap().matches(&d));
    assert!(!BindingSelector::parse("1532:0245").unwrap().matches(&d));
    assert!(!BindingSelector::parse("Corsair Grid").unwrap().matches(&d));
    let bare = device(0x1532, 0x0244, "Razer Tartarus V2", None);
    assert!(!BindingSelector::parse("razer tartarus v2").unwrap().matches(&bare));
}

#[test]
fn virtual_modifier_names_are_checked() {
    let mut problems = Vec::new();
    let mods = VirtualMods::from_raw(
        HashMap::from([
            ("f17".to_string(), "Shift".to_string()),
            ("nosuchkey".to_string(), "M1".to_string()),
            ("f18".to_string(), "M5".to_string()),
            ("f19".to_string(), "m5".to_string()),
        ]),
        &mut problems,
    );
    assert_eq!(problems.len(), 2);
    assert_eq!(mods.for_key(key_code("f18").unwrap()), mods.for_key(key_code("f19").unwrap()), "one name, two keys");
    assert!(mods.for_key(key_code("f17").unwrap()).is_none());
    assert!(mods.bit("M5").is_some());
}

#[test]
fn gesture_triggers_parse_keys_modifiers_and_gestures() {
    let mods = vmods();
    let t = parse_gesture_trigger("M5+Super+f19:DoubleTap", &mods).unwrap();
    assert_eq!((t.mods.logo, t.mods.alt, t.gesture, t.code), (true, false, Gesture::DoubleTap, key_code("f19").unwrap()));
    assert_eq!(t.mods.vmods, 1u64 << mods.bit("m5").unwrap());
    assert_eq!(parse_gesture_trigger("f17:Tap", &mods).unwrap().gesture, Gesture::Tap);
    assert_eq!(parse_gesture_trigger("f17:LongTap", &mods).unwrap().gesture, Gesture::LongTap);
    assert!(parse_gesture_trigger("f17:Hold", &mods).is_err());
    assert!(parse_gesture_trigger("f17:tap", &mods).is_err());
    assert!(parse_gesture_trigger("Super:Tap", &mods).is_err());
    assert!(parse_gesture_trigger("f17+f18:Tap", &mods).is_err_and(|e| e.contains("more than one key")));
    assert!(parse_gesture_trigger("nosuch:Tap", &mods).is_err());
}

#[test]
fn analog_triggers_parse_depth_modifiers_and_reject_nonsense() {
    let vm = vmods();
    let t = parse_analog_trigger("M5+Shift+1:Press@30", &vm).unwrap();
    assert_eq!((t.code, t.edge, t.depth, t.mods.shift), (2, Edge::Press, 30, true));
    assert_eq!(t.mods.vmods, 1u64 << vm.bit("M5").unwrap());
    assert_eq!(parse_analog_trigger("1:Release@100", &vm).unwrap().depth, 100);
    for bad in ["1:Press", "1:Press@0", "1:Press@101", "1:Press@x", "1:Release@-3", "nokey:Press@5", "1+2:Press@5"] {
        assert!(parse_analog_trigger(bad, &vm).is_err(), "{bad}");
    }
    assert!(is_analog_trigger("f17:Press@5") && !is_analog_trigger("f17:Tap"));
}

#[test]
fn depth_qualified_gesture_triggers_parse() {
    let vm = vmods();
    let t = parse_gesture_trigger("M5+1:LongTap@60", &vm).unwrap();
    assert_eq!((t.gesture, t.depth, t.code), (Gesture::LongTap, 60, 2));
    assert_eq!(parse_gesture_trigger("1:Tap", &vm).unwrap().depth, 0);
    assert_eq!(parse_gesture_trigger("1:DoubleTap@100", &vm).unwrap().depth, 100);
    for bad in ["1:Tap@0", "1:Tap@101", "1:Tap@x", "1:Tap@", "1:Hold@50", "1:Nope@5"] {
        assert!(parse_gesture_trigger(bad, &vm).is_err(), "{bad}");
    }
}

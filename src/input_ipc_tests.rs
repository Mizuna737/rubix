use super::*;

fn depth(device: u32, code: u16, depth: u8) -> InputEvt {
    InputEvt::Depth { device: Some(device), key: String::new(), code, depth }
}

fn watching(device: u32, code: u16) -> InputSub {
    InputSub::new(HashSet::new(), Some((device, code)))
}

fn depth_of(evt: Option<InputEvt>) -> Option<u8> {
    match evt {
        Some(InputEvt::Depth { depth, .. }) => Some(depth),
        _ => None,
    }
}

#[test]
fn depth_is_limited_but_ends_and_the_latest_sample_survive() {
    let mut sub = watching(1, 30);
    let t0 = Instant::now();
    assert_eq!(depth_of(sub.route(&depth(1, 30, 10), t0)), Some(10));
    assert_eq!(depth_of(sub.route(&depth(1, 30, 20), t0 + Duration::from_millis(5))), None);
    assert_eq!(depth_of(sub.route(&depth(1, 30, 30), t0 + Duration::from_millis(9))), None);
    assert_eq!(depth_of(sub.flush(t0 + Duration::from_millis(10))), None);
    assert_eq!(depth_of(sub.flush(t0 + Duration::from_millis(20))), Some(30));
    assert_eq!(depth_of(sub.flush(t0 + Duration::from_millis(40))), None);
    assert_eq!(depth_of(sub.route(&depth(1, 30, 50), t0 + Duration::from_millis(21))), None);
    assert_eq!(depth_of(sub.route(&depth(1, 30, 0), t0 + Duration::from_millis(22))), Some(0));
    assert_eq!(depth_of(sub.flush(t0 + Duration::from_millis(100))), None);
}

#[test]
fn only_the_watched_key_and_listed_devices_are_routed() {
    let mut sub = InputSub::new(HashSet::from([2]), Some((1, 30)));
    let now = Instant::now();
    assert!(sub.route(&depth(1, 31, 10), now).is_none());
    assert!(sub.route(&depth(2, 30, 10), now).is_none());
    let key = |device| InputEvt::Key { device, key: String::new(), code: 1, pressed: true };
    assert!(sub.route(&key(Some(2)), now).is_some());
    assert!(sub.route(&key(Some(1)), now).is_none());
    assert!(sub.route(&key(None), now).is_none());
}

#[test]
fn config_paths_stay_inside_the_config_directory() {
    let dir = Path::new("/cfg");
    assert_eq!(config_path(dir, "keys/a.toml").unwrap(), PathBuf::from("/cfg/keys/a.toml"));
    assert!(config_path(dir, "../a.toml").is_err());
    assert!(config_path(dir, "/etc/a.toml").is_err());
    assert!(config_path(dir, "a.txt").is_err());
}

#[test]
fn capture_outcome_serializes_snake_case_status() {
    let cap = serde_json::to_string(&CaptureOutcome::bare(CaptureStatus::Timeout)).unwrap();
    assert!(cap.contains(r#""status":"timeout""#), "{cap}");
}

#[test]
fn chords_are_unreachable_when_the_key_is_remapped_away_or_owned_by_gestures() {
    assert_eq!(chord_note("tab", false, None), None);
    assert_eq!(chord_note("tab", true, None).as_deref(), Some("tab on this device is handled by its gestures"));
    assert_eq!(chord_note("tab", true, Some("x")).as_deref(), Some("tab is remapped to x on this device"));
}

#[test]
fn profile_file_stem_prefers_request_then_current_file_then_name() {
    let cur = Path::new("/cfg/devices/myPad.toml");
    assert_eq!(profile_stem(Some("other.toml"), Some(cur), "X").unwrap(), "other");
    assert_eq!(profile_stem(None, Some(cur), "X").unwrap(), "myPad");
    assert_eq!(profile_stem(None, None, "Razer Tartarus Pro").unwrap(), "razerTartarusPro");
    assert!(profile_stem(Some("../x"), None, "X").is_err());
}

#[test]
fn press_step_combo_decisions() {
    let ms = Duration::from_millis;
    assert_eq!(press_step(None, Some(1), true), PressStep::Defer);
    assert_eq!(press_step(None, Some(1), false), PressStep::Capture);
    assert_eq!(press_step(Some((Some(1), ms(20))), Some(1), false), PressStep::Capture);
    assert_eq!(press_step(Some((Some(1), ms(90))), Some(1), false), PressStep::ResolveFirst);
    assert_eq!(press_step(Some((Some(1), ms(20))), Some(2), false), PressStep::ResolveFirst);
    assert_eq!(press_step(Some((Some(1), ms(5))), Some(1), true), PressStep::Hold);
    assert_eq!(press_step(Some((Some(1), ms(5))), Some(2), true), PressStep::ResolveFirst);
}

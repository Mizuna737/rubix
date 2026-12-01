use super::*;
use crate::learn_rows::{Group, Source};
use std::path::PathBuf;

fn row(trigger: &str, group: Group, bound: bool, editable: bool) -> Row {
    Row {
        group,
        trigger: trigger.to_owned(),
        chord: trigger.to_owned(),
        scope: "global".into(),
        summary: String::new(),
        source: bound.then(|| Source { table: vec!["keybinds".into()], key: trigger.to_owned(), file: PathBuf::from("a.toml") }),
        editable,
        shadowed: false,
        current: None,
    }
}

fn state(rows: Vec<Row>) -> LearnState {
    let mut s = LearnState::new("DP-1".into());
    s.select(
        Selected { device: Some(1), physical: 2, code: 2, key_name: "1".into(), sym_name: Some("1".into()), button: false, axis: false },
        DeviceCard { name: "Pad".into(), profile: None, seen: vec![2] },
        rows,
    );
    s
}

fn type_text(s: &mut LearnState, text: &str) {
    for c in text.chars() {
        s.key(LearnKey::Char(c));
    }
}

fn pad_with_addon() -> DeviceDescriptor {
    use rubix_device_kit::{Control, ControlOption, DeviceInfo};
    let c = |id: &str, kind, value| Control { control: id.into(), label: id.into(), group: "g".into(), kind, value, writable: true };
    DeviceDescriptor {
        info: DeviceInfo { device: "pad".into(), label: "Pad".into(), usb: None, profile: None },
        controls: vec![
            c("mode", ControlKind::Toggle, serde_json::json!(false)),
            c("stage", ControlKind::Choice { options: vec![ControlOption { id: "lo".into(), label: "Low".into() }] }, serde_json::json!("lo")),
            c("level", ControlKind::Range { min: 0.0, max: 9.0, step: 1.0, unit: String::new() }, serde_json::json!(1)),
        ],
    }
}

#[test]
fn device_control_flow_picks_device_control_then_value() {
    let mut s = state(vec![row("1", Group::Chord, false, true)]);
    s.controls = vec![pad_with_addon()];
    s.key(LearnKey::Enter);
    let i = list_items(&s.rows[0], None).iter().position(|i| i.label == "DeviceControl...").unwrap();
    s.screen = match s.screen.clone() {
        Screen::Choose { row, browse_cursor, .. } => Screen::Choose { row, filter: TextField::default(), cursor: i, chain: None, browse_cursor },
        other => panic!("{other:?}"),
    };
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert_eq!(s.visible_picks().len(), 1, "one device offered");
    s.key(LearnKey::Enter);
    assert_eq!(s.visible_picks().len(), 3, "its controls");
    type_text(&mut s, "mode");
    s.key(LearnKey::Enter);
    assert_eq!(s.visible_picks().iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["Toggle", "true", "false"]);
    let Outcome::Write(w) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { chain, .. } = *w else { panic!("expected Set") };
    assert!(matches!(&chain[..], [NavAction::DeviceControl { device, control, value }] if device == "pad" && control == "mode" && value == "Toggle"));
}

#[test]
fn device_control_flow_falls_back_to_typed_text_and_backs_out() {
    let mut s = state(vec![row("1", Group::Chord, false, true)]);
    s.screen = Screen::Device { row: s.rows[0].clone(), pick: DevicePick::Device, filter: TextField::default(), cursor: 0, chain: None, browse_cursor: 0 };
    assert!(s.visible_picks().is_empty(), "no addon, nothing offered");
    type_text(&mut s, "ghost");
    s.key(LearnKey::Enter);
    type_text(&mut s, "led");
    s.key(LearnKey::Enter);
    type_text(&mut s, "50");
    s.key(LearnKey::Escape);
    assert!(matches!(&s.screen, Screen::Device { pick: DevicePick::Control { device }, .. } if device == "ghost"));
    s.key(LearnKey::Escape);
    s.key(LearnKey::Escape);
    assert!(matches!(s.screen, Screen::Choose { .. }));
    s.screen = Screen::Device { row: s.rows[0].clone(), pick: DevicePick::Value { device: "ghost".into(), control: "led".into() }, filter: TextField::default(), cursor: 0, chain: None, browse_cursor: 0 };
    type_text(&mut s, "50");
    let Outcome::Write(w) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { chain, .. } = *w else { panic!() };
    assert!(matches!(&chain[..], [NavAction::DeviceControl { value, .. }] if *value == serde_json::json!(50)));
}

#[test]
fn filter_ranks_fuzzy_matches_and_keeps_blank_in_order() {
    let labels: Vec<String> = ["ToggleMap", "ToggleStack", "StackNext", "NoOp"].iter().map(|s| s.to_string()).collect();
    assert_eq!(filter_matches("", &labels), [0, 1, 2, 3]);
    let m = filter_matches("stack", &labels);
    assert_eq!(m.len(), 2);
    assert!(m.contains(&1) && m.contains(&2) && !m.contains(&0));
    assert_eq!(filter_matches("noop", &labels), [3]);
    assert!(filter_matches("zzz", &labels).is_empty());
    assert_eq!(filter_matches("TOGGLEMAP", &labels), [0]);
}

#[test]
fn every_listed_action_builds_and_agrees_with_its_variant() {
    for (name, param) in ACTIONS {
        let action = match param {
            Param::None => build_action(name, None),
            Param::Text(_) => build_action(name, Some("x")),
            Param::Device => Some(NavAction::DeviceControl { device: "d".into(), control: "c".into(), value: serde_json::json!("Toggle") }),
        };
        let action = action.unwrap_or_else(|| panic!("{name} does not build"));
        assert!(matches!((param, param_of(&action)), (Param::None, Some(Param::None)) | (Param::Text(_), Some(Param::Text(_))) | (Param::Device, Some(Param::Device))), "{name}");
    }
    assert!(build_action("NotAThing", None).is_none());
}

#[test]
fn chains_serialize_as_single_value_or_array() {
    let one = chain_value(&[NavAction::ToggleMap]).unwrap();
    assert_eq!(one, toml::Value::String("ToggleMap".into()));
    let two = chain_value(&[NavAction::StackNext, NavAction::Spawn("x".into())]).unwrap();
    assert_eq!(two.as_array().unwrap().len(), 2);
    assert_eq!(two[1]["Spawn"].as_str(), Some("x"));
    assert!(chain_value(&[]).is_none());
}

#[test]
fn browse_cursor_skips_rows_that_cannot_be_edited() {
    let mut s = state(vec![row("a", Group::Hold, true, false), row("1:Tap", Group::Tap, true, true), row("t", Group::Typing, false, false), row("1:LongTap", Group::LongTap, false, true)]);
    assert!(matches!(s.screen, Screen::Browse { cursor: 1 }));
    s.key(LearnKey::Down);
    assert!(matches!(s.screen, Screen::Browse { cursor: 3 }));
    s.key(LearnKey::Down);
    assert!(matches!(s.screen, Screen::Browse { cursor: 1 }));
    s.key(LearnKey::Up);
    assert!(matches!(s.screen, Screen::Browse { cursor: 3 }));
}

#[test]
fn only_control_keys_operate_the_browse_screen() {
    let s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    assert!(s.wants_key(LearnKey::Enter) && s.wants_key(LearnKey::Escape));
    assert!(!s.wants_key(LearnKey::Char('a')));
    let mut s = s;
    s.key(LearnKey::Enter);
    assert!(s.wants_key(LearnKey::Char('a')));
}

#[test]
fn escape_closes_from_browse_and_steps_back_elsewhere() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Choose { .. }));
    assert!(matches!(s.key(LearnKey::Escape), Outcome::Stay));
    assert!(matches!(s.screen, Screen::Browse { .. }));
    assert!(matches!(s.key(LearnKey::Escape), Outcome::Close));
}

#[test]
fn picking_a_plain_action_writes_it() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.key(LearnKey::Enter);
    type_text(&mut s, "togglemap");
    let items = s.visible_items();
    assert_eq!(items[0].label, "ToggleMap");
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { row, chain } = *request else { panic!("expected a set") };
    assert_eq!(row.trigger, "1:Tap");
    assert!(matches!(chain.as_slice(), [NavAction::ToggleMap]));
    assert!(matches!(s.screen, Screen::Browse { .. }));
}

#[test]
fn parameterized_actions_ask_for_their_text() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.key(LearnKey::Enter);
    type_text(&mut s, "togglelayer");
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Param { .. }));
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay), "empty text is refused");
    type_text(&mut s, "gam");
    s.key(LearnKey::Char('e'));
    s.key(LearnKey::Backspace);
    s.key(LearnKey::Char('e'));
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { chain, .. } = *request else { panic!("expected a set") };
    assert!(matches!(chain.as_slice(), [NavAction::ToggleLayer(n)] if n == "game"));
}

#[test]
fn a_script_becomes_spawn() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.key(LearnKey::Enter);
    type_text(&mut s, "spawn");
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Script { .. }));
    type_text(&mut s, "notify-send hi");
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { chain, .. } = *request else { panic!("expected a set") };
    assert!(matches!(chain.as_slice(), [NavAction::Spawn(c)] if c == "notify-send hi"));
}

#[test]
fn a_chain_collects_picks_until_done() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.key(LearnKey::Enter);
    type_text(&mut s, "fallback");
    s.key(LearnKey::Enter);
    for name in ["stacknext", "togglemap"] {
        type_text(&mut s, name);
        assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    }
    assert_eq!(s.visible_items()[0].choice, Choice::Done);
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::Set { chain, .. } = *request else { panic!("expected a set") };
    assert!(matches!(chain.as_slice(), [NavAction::StackNext, NavAction::ToggleMap]));
}

#[test]
fn clear_is_offered_and_works_only_for_bound_rows() {
    let mut s = state(vec![row("1:Tap", Group::Tap, true, true), row("1:LongTap", Group::LongTap, false, true)]);
    assert!(matches!(s.key(LearnKey::Delete), Outcome::Write(r) if matches!(*r, WriteRequest::Clear { .. })));
    s.key(LearnKey::Down);
    assert!(matches!(s.key(LearnKey::Delete), Outcome::Stay));
    s.key(LearnKey::Enter);
    assert!(!s.visible_items().iter().any(|i| i.choice == Choice::Clear));
    s.key(LearnKey::Escape);
    s.key(LearnKey::Up);
    s.key(LearnKey::Enter);
    assert!(s.visible_items().iter().any(|i| i.choice == Choice::Clear));
}

#[test]
fn naming_a_new_file_validates_the_stem() {
    let mut s = state(vec![row("1:Tap", Group::Tap, false, true)]);
    s.ask_file_name(row("1:Tap", Group::Tap, false, true), vec![NavAction::NoOp], "razerTartarusPro");
    assert_eq!(s.field().unwrap().text, "razerTartarusPro");
    for _ in 0..20 {
        s.key(LearnKey::Backspace);
    }
    s.key(LearnKey::Char('/'));
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert!(s.notice.is_some());
    s.key(LearnKey::Backspace);
    type_text(&mut s, "pad");
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::NewFile { stem, .. } = *request else { panic!("expected a new file") };
    assert_eq!(stem, "pad");
}

fn entry_row(group: Group, trigger: &str, current: Option<&str>) -> Row {
    let mut r = row(trigger, group, current.is_some(), true);
    r.current = current.map(|text| toml::from_str::<toml::Table>(&format!("v = {text}")).unwrap()["v"].clone());
    r
}

#[test]
fn a_remap_validates_its_target_before_it_writes() {
    let mut s = state(vec![entry_row(Group::Remap, "capslock", None)]);
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::RemapTarget, .. }));
    type_text(&mut s, "nokey");
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert!(s.notice.as_deref().is_some_and(|n| n.contains("unknown key")));
    assert!(s.capture("f24"));
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::SetEntry { value, .. } = *request else { panic!("expected an entry") };
    assert_eq!(value, toml::Value::String("f24".into()));
}

#[test]
fn a_hold_is_a_pick_and_a_bad_chord_is_refused() {
    let mut s = state(vec![entry_row(Group::Typing, "a", Some("{ hold = \"Shift\", tapping_term_ms = 200, long_ms = 99, streak_ms = 120 }"))]);
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::TypingChoose { .. }));
    s.key(LearnKey::Down);
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::SetEntry { value, .. } = *request else { panic!("expected an entry") };
    assert_eq!(value["hold"].as_str(), Some("Control"));
    assert_eq!(value["tapping_term_ms"].as_integer(), Some(200), "timings that still apply survive");
    assert!(value.get("long_ms").is_none());

    s.key(LearnKey::Enter);
    for _ in 0..4 {
        s.key(LearnKey::Down);
    }
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::LongChord, .. }));
    type_text(&mut s, "Control+nokey");
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert!(s.notice.is_some());
    for _ in 0..20 {
        s.key(LearnKey::Backspace);
    }
    type_text(&mut s, "Control+x");
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::SetEntry { value, .. } = *request else { panic!("expected an entry") };
    assert_eq!(value["long"].as_str(), Some("Control+x"));
    assert_eq!(value["streak_ms"].as_integer(), Some(120));
    assert!(value.get("hold").is_none() && value.get("tapping_term_ms").is_none());
}

#[test]
fn a_role_takes_a_name_then_an_optional_also() {
    let mut s = state(vec![entry_row(Group::Role, "5", None)]);
    s.key(LearnKey::Enter);
    type_text(&mut s, "Super");
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::RoleName, .. }), "a real modifier name is not a role name");
    for _ in 0..5 {
        s.key(LearnKey::Backspace);
    }
    type_text(&mut s, "M5");
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::RoleAlso(_), .. }));
    type_text(&mut s, "Hyper");
    assert!(matches!(s.key(LearnKey::Enter), Outcome::Stay));
    assert!(s.notice.is_some());
    for _ in 0..5 {
        s.key(LearnKey::Backspace);
    }
    type_text(&mut s, "Super");
    let Outcome::Write(request) = s.key(LearnKey::Enter) else { panic!("expected a write") };
    let WriteRequest::SetEntry { value, .. } = *request else { panic!("expected an entry") };
    assert_eq!((value["name"].as_str(), value["also"].as_str()), (Some("M5"), Some("Super")));
}

#[test]
fn the_meter_tracks_depth_and_remembers_the_last_peak() {
    let mut m = Meter::default();
    assert_eq!(m.shown_peak(), None);
    for d in [20, 70, 40] {
        m.sample(d);
    }
    assert_eq!((m.current, m.shown_peak()), (40, Some(70)));
    m.sample(0);
    assert_eq!((m.current, m.shown_peak()), (0, Some(70)));
    m.sample(30);
    assert_eq!(m.shown_peak(), Some(30), "a new press starts a new peak");
    m.sample(0);
    assert_eq!(m.last_peak, Some(30));
}

#[test]
fn depth_samples_only_move_the_selected_analog_key() {
    let mut s = LearnState::new(String::new());
    s.select(Selected { device: Some(1), physical: 2, code: 2, key_name: "1".into(), sym_name: None, button: false, axis: true }, DeviceCard { name: "t".into(), profile: None, seen: vec![] }, vec![]);
    assert!(!s.note_depth(Some(1), 3, 50));
    assert!(s.note_depth(Some(1), 2, 50));
    assert_eq!(s.meter.current, 50);
    s.selected.as_mut().unwrap().axis = false;
    assert!(!s.note_depth(Some(1), 2, 60));
}

#[test]
fn the_depth_slot_row_asks_for_gesture_and_depth_then_assigns() {
    let mut s = LearnState::new(String::new());
    let row = Row { group: Group::Analog, trigger: String::new(), chord: "1".into(), scope: String::new(), summary: String::new(), source: None, editable: true, shadowed: false, current: None };
    s.select(Selected { device: Some(1), physical: 2, code: 2, key_name: "1".into(), sym_name: None, button: false, axis: true }, DeviceCard { name: "t".into(), profile: None, seen: vec![] }, vec![row]);
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::DepthSlot, .. }));
    for c in "Tap@500".chars() {
        s.key(LearnKey::Char(c));
    }
    s.key(LearnKey::Enter);
    assert!(matches!(s.screen, Screen::Entry { step: EntryStep::DepthSlot, .. }) && s.notice.is_some());
    for _ in 0..3 {
        s.key(LearnKey::Backspace);
    }
    for c in "40".chars() {
        s.key(LearnKey::Char(c));
    }
    s.key(LearnKey::Enter);
    match &s.screen {
        Screen::Choose { row, .. } => assert_eq!((row.trigger.as_str(), row.group), ("1:Tap@40", Group::Tap)),
        other => panic!("{other:?}"),
    }
}

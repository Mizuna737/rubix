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
    }
}

fn state(rows: Vec<Row>) -> LearnState {
    let mut s = LearnState::new("DP-1".into());
    s.select(
        Selected { device: Some(1), physical: 2, code: 2, key_name: "1".into(), sym_name: Some("1".into()), button: false },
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
        };
        let action = action.unwrap_or_else(|| panic!("{name} does not build"));
        assert!(matches!((param, param_of(&action)), (Param::None, Some(Param::None)) | (Param::Text(_), Some(Param::Text(_)))), "{name}");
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

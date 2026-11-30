use super::*;

fn infos(list: &[(&str, i32)]) -> Vec<LayerInfo> {
    list.iter().map(|(n, p)| LayerInfo { name: n.to_string(), priority: *p }).collect()
}

#[test]
fn automatic_state_follows_the_condition() {
    let i = infos(&[("game", 0)]);
    let mut s = LayerState::default();
    assert!(!s.set_auto(&i, &[false]));
    assert!(s.set_auto(&i, &[true]));
    assert_eq!(s.active_names(&i), ["game"]);
    assert!(!s.set_auto(&i, &[true]), "no change, no report");
    assert!(s.set_auto(&i, &[false]));
    assert!(s.active(&i).is_empty());
}

#[test]
fn manual_override_holds_until_the_automatic_condition_changes() {
    let i = infos(&[("game", 0)]);
    let mut s = LayerState::default();
    s.set_auto(&i, &[true]);
    s.apply_manual(&i, LayerOp::Disable, "game").unwrap();
    assert!(s.active(&i).is_empty());
    s.set_auto(&i, &[true]);
    assert!(s.active(&i).is_empty(), "re-evaluating the same condition keeps the override");
    s.set_auto(&i, &[false]);
    s.set_auto(&i, &[true]);
    assert_eq!(s.active_names(&i), ["game"], "the condition changed, so automatic takes over again");
}

#[test]
fn manual_enable_survives_while_the_condition_stays_false() {
    let i = infos(&[("game", 0)]);
    let mut s = LayerState::default();
    s.apply_manual(&i, LayerOp::Enable, "game").unwrap();
    s.set_auto(&i, &[false]);
    assert_eq!(s.active_names(&i), ["game"]);
    s.apply_manual(&i, LayerOp::Toggle, "game").unwrap();
    assert!(s.active(&i).is_empty());
    assert!(s.apply_manual(&i, LayerOp::Toggle, "nope").is_err());
}

#[test]
fn precedence_is_priority_then_recency_then_name() {
    let i = infos(&[("a", 0), ("b", 0), ("c", 5), ("d", 0)]);
    let mut s = LayerState::default();
    s.apply_manual(&i, LayerOp::Enable, "b").unwrap();
    s.apply_manual(&i, LayerOp::Enable, "a").unwrap();
    s.apply_manual(&i, LayerOp::Enable, "c").unwrap();
    s.apply_manual(&i, LayerOp::Enable, "d").unwrap();
    assert_eq!(s.active_names(&i), ["c", "d", "a", "b"]);
    s.apply_manual(&i, LayerOp::Disable, "d").unwrap();
    s.apply_manual(&i, LayerOp::Enable, "d").unwrap();
    assert_eq!(s.active_names(&i), ["c", "d", "a", "b"], "d is newest again");
}

#[test]
fn reload_keeps_manual_state_for_layers_that_remain() {
    let before = infos(&[("a", 0), ("gone", 0)]);
    let mut s = LayerState::default();
    s.apply_manual(&before, LayerOp::Enable, "a").unwrap();
    s.apply_manual(&before, LayerOp::Enable, "gone").unwrap();
    let after = infos(&[("a", 0), ("new", 0)]);
    s.set_auto(&after, &[false, false]);
    assert_eq!(s.active_names(&after), ["a"]);
}

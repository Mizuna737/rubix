use super::*;
use std::time::{Duration, Instant};

fn item(id: i32, enabled: bool) -> MenuItem {
    MenuItem { id, label: format!("i{id}"), kind: MenuItemKind::Normal, enabled, children: Vec::new(), icon: None }
}

fn sep() -> MenuItem {
    MenuItem { id: -1, label: String::new(), kind: MenuItemKind::Separator, enabled: false, children: Vec::new(), icon: None }
}

fn stack() -> MenuStack {
    MenuStack::new(vec![sep(), item(1, true), item(2, false), sep(), item(3, true)])
}

#[test]
fn down_skips_separators_and_disabled_and_wraps() {
    let mut s = stack();
    let mut seen = Vec::new();
    for _ in 0..4 {
        s.key(NavKey::Down);
        seen.push(s.highlight_at(0));
    }
    assert_eq!(seen, vec![Some(1), Some(4), Some(1), Some(4)]);
}

#[test]
fn up_from_nothing_lands_on_the_last_selectable_and_skips_back() {
    let mut s = stack();
    s.key(NavKey::Up);
    assert_eq!(s.highlight_at(0), Some(4));
    s.key(NavKey::Up);
    assert_eq!(s.highlight_at(0), Some(1));
}

#[test]
fn a_menu_with_nothing_selectable_does_not_move() {
    let mut s = MenuStack::new(vec![sep(), item(1, false)]);
    assert_eq!(s.key(NavKey::Down), MenuOutcome::Stay);
    assert_eq!(s.highlight_at(0), None);
    assert_eq!(s.key(NavKey::Enter), MenuOutcome::Stay);
}

#[test]
fn enter_picks_the_highlighted_item() {
    let mut s = stack();
    s.key(NavKey::Down);
    assert_eq!(s.key(NavKey::Enter), MenuOutcome::Pick(1));
}

fn nested() -> MenuStack {
    let mut parent = item(10, true);
    parent.children = vec![item(11, false), item(12, true)];
    MenuStack::new(vec![parent, item(20, true)])
}

#[test]
fn right_opens_a_submenu_on_its_first_selectable_and_left_closes_one_level() {
    let mut s = nested();
    s.key(NavKey::Down);
    s.key(NavKey::Right);
    assert_eq!((s.depth(), s.highlight_at(1)), (2, Some(1)));
    assert_eq!(s.key(NavKey::Enter), MenuOutcome::Pick(12));
    assert_eq!(s.key(NavKey::Left), MenuOutcome::Stay);
    assert_eq!(s.depth(), 1);
    assert_eq!(s.key(NavKey::Escape), MenuOutcome::Close);
}

#[test]
fn enter_on_a_parent_opens_it_rather_than_picking() {
    let mut s = nested();
    s.key(NavKey::Down);
    assert_eq!(s.key(NavKey::Enter), MenuOutcome::Stay);
    assert_eq!(s.depth(), 2);
}

#[test]
fn pointer_selects_clears_and_opens_a_submenu_only_after_resting() {
    let t = Instant::now();
    let mut s = nested();
    s.pointer(Some((0, Some(0))), t);
    assert_eq!((s.depth(), s.highlight_at(0)), (1, Some(0)));
    s.open_rested(t);
    assert_eq!(s.depth(), 1, "not yet");
    s.open_rested(t + Duration::from_secs(1));
    assert_eq!((s.depth(), s.highlight_at(1)), (2, None));
    s.pointer(Some((1, Some(1))), t);
    s.pointer(Some((0, Some(0))), t);
    assert_eq!((s.depth(), s.highlight_at(1)), (2, Some(1)), "same row keeps the submenu");
    s.pointer(Some((0, Some(1))), t);
    assert_eq!((s.depth(), s.highlight_at(0)), (1, Some(1)));
    s.pointer(Some((0, None)), t);
    assert_eq!(s.highlight_at(0), None);
    s.pointer(Some((0, Some(1))), t);
    s.pointer(None, t);
    assert_eq!(s.highlight_at(0), None);
}

#[test]
fn keys_cancel_a_pending_rest_and_share_the_selection_with_the_pointer() {
    let t = Instant::now();
    let mut s = nested();
    s.pointer(Some((0, Some(0))), t);
    s.key(NavKey::Down);
    s.open_rested(t + Duration::from_secs(1));
    assert_eq!(s.depth(), 1);
    assert_eq!(s.highlight_at(0), Some(1));
}

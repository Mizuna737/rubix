use smithay::utils::Size;

use super::*;
use crate::model::tiling::SplitDirection;

fn rect() -> Rectangle<i32, Logical> {
    Rectangle::new(Point::from((0, 0)), Size::from((10, 10)))
}

fn drag(kind: DragKind) -> PointerDrag {
    PointerDrag {
        id: 1,
        kind,
        monitor: 0,
        group: (0, 0),
        origin: Rectangle::new(Point::from((100, 50)), Size::from((400, 300))),
        start: Point::from((150.0, 80.0)),
        pos: Point::from((150.0, 80.0)),
        target: None,
    }
}

fn on_window(id: u32, monitor: u32, col: usize, row: usize) -> Option<DropTarget> {
    Some(DropTarget::Window { id, monitor, col, row, rect: rect() })
}

fn on_empty(monitor: u32, col: usize, row: usize) -> Option<DropTarget> {
    Some(DropTarget::EmptyGroup { monitor, col, row, rect: rect() })
}

#[test]
fn the_ghost_keeps_its_size_and_follows_the_pointer() {
    let mut d = drag(DragKind::Swap);
    assert_eq!(d.ghost(), d.origin);
    d.pos = Point::from((250.0, 60.0));
    assert_eq!(d.ghost(), Rectangle::new(Point::from((200, 30)), Size::from((400, 300))));
}

#[test]
fn dropping_on_nothing_or_on_itself_cancels() {
    assert_eq!(edit_for_drop(&drag(DragKind::Swap), None), None);
    assert_eq!(edit_for_drop(&drag(DragKind::Swap), on_window(1, 0, 0, 0)), None);
    assert_eq!(edit_for_drop(&drag(DragKind::Move), on_window(1, 0, 0, 0)), None);
}

#[test]
fn a_swap_drop_on_another_window_swaps_even_across_monitors() {
    assert_eq!(edit_for_drop(&drag(DragKind::Swap), on_window(2, 0, 1, 0)), Some(DragEdit::Swap { a: 1, b: 2 }));
    assert_eq!(edit_for_drop(&drag(DragKind::Swap), on_window(2, 1, 0, 0)), Some(DragEdit::Swap { a: 1, b: 2 }));
}

#[test]
fn a_move_drop_joins_the_other_windows_group_on_the_same_monitor() {
    assert_eq!(edit_for_drop(&drag(DragKind::Move), on_window(2, 0, 1, 0)), Some(DragEdit::Move { id: 1, monitor: 0, to: (1, 0) }));
    assert_eq!(edit_for_drop(&drag(DragKind::Move), on_window(2, 0, 0, 0)), None, "same group");
    assert_eq!(edit_for_drop(&drag(DragKind::Move), on_window(2, 1, 0, 0)), None, "other monitor");
}

#[test]
fn dropping_on_an_empty_group_moves_there_for_both_kinds() {
    for kind in [DragKind::Swap, DragKind::Move] {
        assert_eq!(edit_for_drop(&drag(kind), on_empty(0, 2, 0)), Some(DragEdit::Move { id: 1, monitor: 0, to: (2, 0) }));
        assert_eq!(edit_for_drop(&drag(kind), on_empty(1, 2, 0)), None, "other monitor");
        assert_eq!(edit_for_drop(&drag(kind), on_empty(0, 0, 0)), None, "its own group");
    }
}

#[test]
fn band_slots_tile_the_work_area_like_the_layout() {
    let bounds = Rect { x: 100, y: 20, width: 1000, height: 600 };
    assert_eq!(band_slot_at(bounds, 3, 100.0), Some(0));
    assert_eq!(band_slot_at(bounds, 3, 432.9), Some(0));
    assert_eq!(band_slot_at(bounds, 3, 433.0), Some(1));
    assert_eq!(band_slot_at(bounds, 3, 1099.5), Some(2));
    assert_eq!(band_slot_at(bounds, 3, 1100.0), None);
    assert_eq!(band_slot_at(bounds, 3, 99.0), None);
    assert_eq!(band_slot_at(bounds, 0, 500.0), None);
    let strips: Vec<Rect> = (0..3).map(|i| slot_rect(bounds, 3, i)).collect();
    assert_eq!(strips[0].x + strips[0].width, strips[1].x);
    assert_eq!(strips[2].x + strips[2].width, 1100);
    assert_eq!((strips[1].y, strips[1].height), (20, 600));
}

fn group_of(ids: &[u32]) -> Group {
    let mut group = Group::new(TilingNode::new(ids[0]), ids[0]);
    for id in &ids[1..] {
        let leaf = group.layout.as_mut().unwrap().find_window_mut(ids[0]).unwrap();
        TilingNode::split_window(leaf, SplitDirection::Horizontal, *id);
    }
    group
}

fn ids(group: &Group) -> Vec<u32> {
    group.window_ids()
}

#[test]
fn swapping_across_groups_keeps_each_leaf_and_the_active_window() {
    let mut x = group_of(&[1, 2]);
    let mut y = group_of(&[3]);
    x.active_window = Some(1);
    assert!(swap_across_groups(&mut x, &mut y, 1, 3));
    assert_eq!(ids(&x), vec![3, 2]);
    assert_eq!(ids(&y), vec![1]);
    assert_eq!((x.active_window, y.active_window), (Some(3), Some(1)));
}

#[test]
fn swapping_inside_a_group_trades_the_two_leaves() {
    let mut g = group_of(&[1, 2, 3]);
    g.active_window = Some(2);
    let before = ids(&g);
    assert_eq!(before.len(), 3);
    assert!(swap_within_group(&mut g, 1, 2));
    let after = ids(&g);
    let (pa, pb) = (before.iter().position(|&i| i == 1).unwrap(), before.iter().position(|&i| i == 2).unwrap());
    assert_eq!((after[pa], after[pb]), (2, 1));
    assert_eq!(g.active_window, Some(1), "the active window moves with its leaf");
    assert!(after.contains(&3));
}

#[test]
fn swaps_refuse_windows_that_are_not_where_they_should_be() {
    let mut g = group_of(&[1, 2]);
    assert!(!swap_within_group(&mut g, 1, 9));
    assert!(!swap_within_group(&mut g, 1, 1));
    let mut h = group_of(&[3]);
    assert!(!swap_across_groups(&mut g, &mut h, 9, 3));
    assert_eq!(ids(&g).len(), 2);
}

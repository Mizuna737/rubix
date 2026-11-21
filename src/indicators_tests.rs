use super::*;
use crate::model::grid::{Column, Group};
use crate::model::tiling::TilingNode;

const BOUNDS: Rect = Rect { x: 10, y: 20, width: 1001, height: 600 };
const GAP: u32 = 10;
const W: u32 = 2;

/// Each column is a list of rows (true = populated) plus its active row.
fn monitor(visible: usize, cols: &[(&[bool], usize)]) -> Monitor {
    let mut m = Monitor::new(1, 1);
    let mut next = 1;
    for (rows, active) in cols {
        let mut c = Column::new(0);
        for populated in rows.iter() {
            if *populated {
                c.add_group(Group::new(TilingNode::Leaf { window_id: next }, next));
                next += 1;
            } else {
                c.add_group(Group::empty());
            }
        }
        c.scroll_column(*active as isize);
        m.add_column(c);
    }
    // Drop the default column Monitor::new seeded.
    assert!(m.remove_active_group());
    m.increment_visible_columns(visible as isize - 1);
    m
}

#[test]
fn single_group_has_no_lines() {
    let m = monitor(1, &[(&[true], 0)]);
    assert!(indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W).is_empty());
}

#[test]
fn populated_group_above_draws_top_only() {
    let m = monitor(1, &[(&[true, true], 1)]);
    let r = indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.y, BOUNDS.y + GAP / 2 - W / 2);
    assert_eq!(r[0].1.height, W);
}

#[test]
fn populated_group_below_draws_bottom_only() {
    let m = monitor(1, &[(&[true, true], 0)]);
    let r = indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.y, BOUNDS.y + BOUNDS.height - GAP / 2 - W / 2);
}

#[test]
fn empty_groups_above_and_below_still_draw() {
    let m = monitor(1, &[(&[false, true, false], 1)]);
    assert_eq!(indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W).len(), 2);
}

#[test]
fn offscreen_populated_column_draws_right_line() {
    let m = monitor(1, &[(&[true], 0), (&[true], 0)]);
    let r = indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.x, BOUNDS.x + BOUNDS.width - GAP / 2 - W / 2);
    assert_eq!(r[0].1.width, W);
    assert_eq!(r[0].1.y, BOUNDS.y + GAP);
    assert_eq!(r[0].1.height, BOUNDS.height - 2 * GAP);
}

#[test]
fn offscreen_empty_column_still_draws_right_line() {
    let m = monitor(1, &[(&[true], 0), (&[false, false], 0)]);
    assert_eq!(indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W).len(), 1);
}

#[test]
fn tiny_gaps_and_bounds_do_not_panic() {
    let m = monitor(1, &[(&[true, true], 1), (&[true], 0)]);
    let tiny = Rect { x: 0, y: 0, width: 1, height: 1 };
    let _ = indicator_rects(&m, 0..m.visible_columns(), tiny, 0, 5);
    let _ = indicator_rects(&m, 0..m.visible_columns(), tiny, 50, 5);
}

#[test]
fn top_line_matches_window_x_and_width_per_column() {
    let rows: &[bool] = &[true, true];
    let m = monitor(3, &[(rows, 1), (rows, 1), (rows, 1)]);
    let layout = m.compute_layout(BOUNDS, GAP, 0);
    let lines = indicator_rects(&m, 0..m.visible_columns(), BOUNDS, GAP, W);
    assert_eq!(lines.len(), 3);
    assert_eq!(layout.len(), 3);
    for ((_, line), (_, win)) in lines.iter().zip(layout.iter()) {
        assert_eq!(line.x, win.x);
        assert_eq!(line.width, win.width);
    }
}

#[test]
fn left_and_right_lines_for_centered_band() {
    let m = monitor(2, &[(&[true], 0), (&[true], 0), (&[true], 0), (&[true], 0)]);
    let r = indicator_rects(&m, 1..3, BOUNDS, GAP, W);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].1.x, BOUNDS.x + GAP / 2 - W / 2);
    assert_eq!(r[1].1.x, BOUNDS.x + BOUNDS.width - GAP / 2 - W / 2);
}

#[test]
fn left_line_only_when_a_column_is_left_of_the_band() {
    let m = monitor(2, &[(&[true], 0), (&[true], 0), (&[true], 0)]);
    let r = indicator_rects(&m, 1..3, BOUNDS, GAP, W);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.x, BOUNDS.x + GAP / 2 - W / 2);
    let m = monitor(2, &[(&[false], 0), (&[true], 0), (&[true], 0)]);
    assert_eq!(indicator_rects(&m, 1..3, BOUNDS, GAP, W).len(), 1, "an empty column counts");
    let m = monitor(2, &[(&[true], 0), (&[true], 0)]);
    assert!(indicator_rects(&m, 0..2, BOUNDS, GAP, W).is_empty());
}

#[test]
fn keys_follow_the_column_across_rotation() {
    let mut m = monitor(2, &[(&[true, true], 1), (&[true, true], 0)]);
    let before = indicator_rects(&m, 0..2, BOUNDS, GAP, W);
    assert_eq!(before.len(), 2);
    let top_id = m.columns()[0].id();
    let bottom_id = m.columns()[1].id();
    assert_eq!(before[0].0, IndicatorKey::Top(top_id));
    assert_eq!(before[1].0, IndicatorKey::Bottom(bottom_id));
    m.rotate_columns(1);
    let after = indicator_rects(&m, 0..2, BOUNDS, GAP, W);
    let find = |k| after.iter().find(|(key, _)| *key == k).map(|(_, r)| *r).unwrap();
    // Column 0 moved to slot 1: its Top line now sits at the right band's x.
    assert_eq!(find(IndicatorKey::Top(top_id)).x, before[1].1.x);
    assert_eq!(find(IndicatorKey::Bottom(bottom_id)).x, before[0].1.x);
}

#[test]
fn line_codes_round_trip_and_edges_have_none() {
    for k in [IndicatorKey::Top(7), IndicatorKey::Bottom(7)] {
        assert_eq!(IndicatorKey::from_line_code(k.line_code().unwrap()), k);
    }
    assert!(IndicatorKey::LeftEdge.line_code().is_none());
}

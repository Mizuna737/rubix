use super::*;

fn metrics(extent: f32, max_depth: Option<usize>) -> Metrics {
    Metrics { along: 8.0, across: 4.0, gap: 2.0, extent, max_depth }
}

fn column(id: u32, groups: usize, active: usize) -> ColumnSnap {
    ColumnSnap { id, filled: vec![true; groups], stacked: vec![false; groups], active }
}

fn snap(columns: Vec<ColumnSnap>) -> Snapshot {
    let band = 0..columns.len();
    Snapshot { columns, band, focus_col: 0 }
}

#[test]
fn every_stack_puts_its_active_group_on_the_center_row() {
    let m = metrics(32.0, None);
    let cells = layout_cells(&snap(vec![column(1, 4, 2), column(2, 1, 0), column(3, 3, 0)]), &m);
    let center = m.center_across();
    for (col, row) in [(0, 2), (1, 0), (2, 0)] {
        let c = cells.iter().find(|c| c.col == col && c.offset == 0).unwrap();
        assert_eq!(c.across, center, "column {col} row {row}");
    }
    let above = cells.iter().find(|c| c.col == 0 && c.offset == -1).unwrap();
    assert_eq!(above.across, center - 6.0);
    let below = cells.iter().find(|c| c.col == 0 && c.offset == 1).unwrap();
    assert_eq!(below.across, center + 6.0);
    assert_eq!(cells.iter().filter(|c| c.col == 1).count(), 1);
}

#[test]
fn depth_fits_the_thickness_and_max_depth_caps_it() {
    assert_eq!(metrics(32.0, None).depth_limit(), 2);
    assert_eq!(metrics(32.0, Some(1)).depth_limit(), 1);
    assert_eq!(metrics(32.0, Some(9)).depth_limit(), 2);
    assert_eq!(metrics(4.0, None).depth_limit(), 0);
}

#[test]
fn a_cut_off_stack_fades_only_at_its_tip() {
    let m = metrics(32.0, None);
    let cells = layout_cells(&snap(vec![column(1, 9, 4)]), &m);
    assert_eq!(cells.len(), 5);
    let tips: Vec<i32> = cells.iter().filter(|c| c.tip).map(|c| c.offset).collect();
    assert_eq!(tips, [-2, 2]);
    let fits = layout_cells(&snap(vec![column(1, 3, 1)]), &m);
    assert!(fits.iter().all(|c| !c.tip));
}

#[test]
fn keys_follow_the_column_and_the_row_not_the_slot() {
    let m = metrics(32.0, None);
    let before = layout_cells(&snap(vec![column(7, 3, 0)]), &m);
    let after = layout_cells(&snap(vec![column(7, 3, 1)]), &m);
    for row in 0..3 {
        let a = before.iter().find(|c| c.key == cell_key(7, row)).unwrap();
        let b = after.iter().find(|c| c.key == cell_key(7, row)).unwrap();
        assert_eq!(a.across - b.across, 6.0);
    }
}

#[test]
fn a_vertical_edge_transposes_the_picture() {
    let h = to_local(Orientation::Horizontal, 10.0, 3.0, 8.0, 4.0);
    let v = to_local(Orientation::Vertical, 10.0, 3.0, 8.0, 4.0);
    assert_eq!((h.x, h.y, h.w, h.h), (10.0, 3.0, 8.0, 4.0));
    assert_eq!((v.x, v.y, v.w, v.h), (3.0, 10.0, 4.0, 8.0));
}

#[test]
fn a_rotation_wraps_only_the_column_moving_against_it() {
    let strip = 30.0;
    assert_eq!(wrap_delta(10.0, 20.0, true, strip), None);
    assert_eq!(wrap_delta(20.0, 20.0, true, strip), None);
    assert_eq!(wrap_delta(20.0, 0.0, true, strip), Some(10.0));
    assert_eq!(wrap_delta(0.0, 20.0, false, strip), Some(-10.0));
}

#[test]
fn strip_length_covers_the_cells_and_the_frame_margin() {
    let m = metrics(32.0, None);
    assert_eq!(strip_length(0, &m), 0.0);
    assert_eq!(strip_length(1, &m), 8.0 + 4.0);
    assert_eq!(strip_length(3, &m), 24.0 + 4.0 + 4.0);
}

#[test]
fn group_tooltip_lists_titles_and_caps_at_eight() {
    let lines: Vec<String> = (0..10).map(|i| format!("w{i}")).collect();
    let tip = group_tooltip(0, 1, &lines);
    assert!(tip.starts_with("Column 1, row 2: 10 windows\nw0\n"));
    assert!(tip.contains("\nw7\n"));
    assert!(!tip.contains("w8"));
    assert!(tip.ends_with("\u{2026}and 2 more"));
    assert_eq!(group_tooltip(0, 0, &lines[..1]), "Column 1, row 1: 1 window\nw0");
}

#[test]
fn window_line_names_title_then_app_id() {
    let id = |a: Option<&str>, t: Option<&str>| (a.map(str::to_owned), t.map(str::to_owned));
    assert_eq!(window_line(Some(&id(Some("kitty"), Some("vim")))), "vim (kitty)");
    assert_eq!(window_line(Some(&id(Some("kitty"), None))), "kitty");
    assert_eq!(window_line(Some(&id(None, None))), "Untitled");
    assert_eq!(window_line(None), "Untitled");
}

use super::*;

fn spans(v: &[Span]) -> Vec<(f32, f32)> {
    v.iter().map(|s| (s.offset, s.length)).collect()
}

fn right_edge(v: &[Span]) -> f32 {
    v.last().map_or(0.0, |s| s.offset + s.length)
}

#[test]
fn slots_sit_at_start_center_and_end() {
    let l = layout_slots(1000.0, 10.0, 4.0, &[50.0], &[100.0], &[60.0, 40.0]);
    assert_eq!(spans(&l.start), [(10.0, 50.0)]);
    assert_eq!(spans(&l.center), [(450.0, 100.0)]);
    assert_eq!(spans(&l.end), [(1000.0 - 10.0 - 104.0, 60.0), (1000.0 - 10.0 - 40.0, 40.0)]);
}

#[test]
fn center_does_not_drift_as_neighbours_resize() {
    let a = layout_slots(1000.0, 10.0, 4.0, &[50.0], &[100.0], &[60.0]);
    let b = layout_slots(1000.0, 10.0, 4.0, &[300.0, 80.0], &[100.0], &[10.0, 10.0, 10.0]);
    assert_eq!(a.center, b.center);
    assert_eq!(a.center[0].offset + a.center[0].length / 2.0, 500.0);
}

#[test]
fn multi_module_center_is_centered_as_a_group() {
    let l = layout_slots(1000.0, 0.0, 10.0, &[], &[100.0, 50.0], &[]);
    assert_eq!(spans(&l.center), [(420.0, 100.0), (530.0, 50.0)]);
}

#[test]
fn start_slot_that_collides_with_center_shrinks_instead_of_overlapping() {
    let l = layout_slots(1000.0, 10.0, 4.0, &[400.0, 400.0], &[100.0], &[]);
    let center_lo = l.center[0].offset;
    assert_eq!(center_lo, 450.0);
    assert!(right_edge(&l.start) <= center_lo - 4.0 + 0.001, "start ends at {}", right_edge(&l.start));
    assert!(l.start[0].length < 400.0 && l.start[1].length < 400.0);
    assert_eq!(l.start[0].offset, 10.0);
}

#[test]
fn end_slot_that_collides_with_center_shrinks_instead_of_overlapping() {
    let l = layout_slots(1000.0, 10.0, 4.0, &[], &[100.0], &[900.0]);
    assert!(l.end[0].offset >= l.center[0].offset + 100.0 + 4.0 - 0.001);
    assert!((right_edge(&l.end) - 990.0).abs() < 0.001, "still flush to the end");
}

#[test]
fn without_a_center_start_and_end_share_the_edge() {
    let l = layout_slots(100.0, 0.0, 4.0, &[80.0], &[], &[80.0]);
    assert!(right_edge(&l.start) <= l.end[0].offset - 4.0 + 0.001);
    assert!((right_edge(&l.end) - 100.0).abs() < 0.001);
    assert!((l.start[0].length - l.end[0].length).abs() < 0.001, "equal asks share equally");
}

#[test]
fn center_too_wide_for_the_edge_shrinks_around_the_midpoint() {
    let l = layout_slots(200.0, 10.0, 0.0, &[], &[400.0], &[]);
    assert!((l.center[0].length - 180.0).abs() < 0.001);
    assert!((l.center[0].offset - 10.0).abs() < 0.001);
}

#[test]
fn empty_slots_produce_no_spans() {
    let l = layout_slots(500.0, 8.0, 4.0, &[], &[], &[]);
    assert_eq!(l, SlotLayout::default());
}

#[test]
fn vertical_edges_use_the_same_numbers() {
    // The layout only knows lengths along the axis, so a 300 px tall edge is
    // just length = 300.
    let l = layout_slots(300.0, 6.0, 2.0, &[40.0], &[60.0], &[40.0]);
    assert_eq!(spans(&l.start), [(6.0, 40.0)]);
    assert_eq!(spans(&l.center), [(120.0, 60.0)]);
    assert_eq!(spans(&l.end), [(254.0, 40.0)]);
}

#[test]
fn degenerate_edge_never_produces_negative_lengths() {
    let l = layout_slots(10.0, 20.0, 4.0, &[30.0], &[30.0], &[30.0]);
    for s in l.start.iter().chain(&l.center).chain(&l.end) {
        assert!(s.length >= 0.0 && s.length.is_finite(), "{s:?}");
    }
}

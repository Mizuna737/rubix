use super::*;

#[test]
fn argb_network_order_becomes_rgba() {
    let argb = [0x80, 0x10, 0x20, 0x30, 0xff, 0x01, 0x02, 0x03, 0xaa];
    assert_eq!(argb_to_rgba(&argb), vec![0x10, 0x20, 0x30, 0x80, 0x01, 0x02, 0x03, 0xff]);
}

#[test]
fn best_pixmap_takes_the_smallest_that_covers_the_target() {
    let sizes = [(16, 16), (48, 48), (32, 32), (64, 64)];
    assert_eq!(best_pixmap(&sizes, 30), Some(2));
    assert_eq!(best_pixmap(&sizes, 32), Some(2));
    assert_eq!(best_pixmap(&sizes, 1), Some(0));
}

#[test]
fn best_pixmap_falls_back_to_the_largest_and_skips_bad_sizes() {
    let sizes = [(0, 0), (16, 16), (-4, 8), (24, 24), (24, 24)];
    assert_eq!(best_pixmap(&sizes, 100), Some(3));
    assert_eq!(best_pixmap(&[(0, 0)], 16), None);
    assert_eq!(best_pixmap(&[], 16), None);
}

#[test]
fn tint_keeps_coverage_and_swaps_color() {
    // One half-covered premultiplied black pixel becomes half-covered premultiplied red.
    assert_eq!(tint(vec![0, 0, 0, 128], [255, 0, 0, 255]), vec![128, 0, 0, 128]);
}

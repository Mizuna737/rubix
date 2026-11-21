use super::*;

fn edge(mode: BarEdgeMode, thickness: u32) -> BarEdge {
    BarEdge { mode, thickness, lip_length: None }
}

fn edges(top: BarEdge, bottom: BarEdge, left: BarEdge, right: BarEdge) -> CapEdges {
    CapEdges { top, bottom, left, right }
}

fn none() -> BarEdge {
    edge(BarEdgeMode::None, 20)
}

fn area(g: &CapGeometry) -> i64 {
    g.pieces.iter().map(|p| p.size.w as i64 * p.size.h as i64).sum()
}

fn disjoint(g: &CapGeometry) -> bool {
    g.pieces.iter().enumerate().all(|(i, a)| {
        g.pieces.iter().skip(i + 1).all(|b| a.intersection(*b).is_none())
    })
}

#[test]
fn no_full_edge_draws_nothing() {
    let e = edges(none(), none(), none(), none());
    assert!(cap_geometry(1000, 600, &e, 10).is_none());
}

#[test]
fn single_top_is_one_strip_with_square_hole() {
    let e = edges(edge(BarEdgeMode::Full, 30), none(), none(), none());
    let g = cap_geometry(1000, 600, &e, 12).unwrap();
    assert_eq!(g.hole, rect(0, 30, 1000, 570));
    assert_eq!(g.radii, [0; 4]);
    assert_eq!(g.pieces, vec![rect(0, 0, 1000, 30)]);
}

#[test]
fn top_and_left_fill_the_screen_corner_and_round_the_inner_curve() {
    let e = edges(
        edge(BarEdgeMode::Full, 30),
        none(),
        edge(BarEdgeMode::Full, 20),
        none(),
    );
    let g = cap_geometry(1000, 600, &e, 12).unwrap();
    assert_eq!(g.hole, rect(20, 30, 980, 570));
    assert_eq!(g.radii, [12, 0, 0, 0]);
    // Top strip spans the full width, so the screen corner is filled.
    assert!(g.pieces.contains(&rect(0, 0, 1000, 30)));
    assert!(g.pieces.contains(&rect(0, 30, 20, 570)));
    assert!(g.pieces.contains(&rect(20, 30, 12, 12)));
    assert!(disjoint(&g));
}

#[test]
fn all_four_edges_round_every_inner_corner() {
    let e = edges(
        edge(BarEdgeMode::Full, 30),
        edge(BarEdgeMode::Full, 30),
        edge(BarEdgeMode::Full, 20),
        edge(BarEdgeMode::Full, 20),
    );
    let g = cap_geometry(1000, 600, &e, 10).unwrap();
    assert_eq!(g.hole, rect(20, 30, 960, 540));
    assert_eq!(g.radii, [10; 4]);
    assert_eq!(g.pieces.len(), 8);
    assert!(disjoint(&g));
    // Strips plus four corner boxes account for exactly screen minus hole,
    // less the area the rounded corners give back to the hole.
    let strips = 1000 * 30 * 2 + 20 * 540 * 2;
    assert_eq!(area(&g), strips as i64 + 4 * 100);
}

#[test]
fn corner_lips_hang_off_the_full_edge_and_finish_the_curve() {
    // Max's default: top Full, left and right Corner.
    let e = edges(
        edge(BarEdgeMode::Full, 30),
        none(),
        edge(BarEdgeMode::Corner, 0),
        edge(BarEdgeMode::Corner, 0),
    );
    let g = cap_geometry(1000, 600, &e, 16).unwrap();
    assert_eq!(g.hole, rect(0, 30, 1000, 570));
    assert_eq!(g.radii, [16, 16, 0, 0]);
    assert_eq!(
        g.pieces,
        vec![rect(0, 0, 1000, 30), rect(0, 30, 16, 16), rect(984, 30, 16, 16)]
    );
}

#[test]
fn explicit_lip_length_cuts_the_lip_short_but_never_longer_than_the_curve() {
    let mut left = edge(BarEdgeMode::Corner, 0);
    left.lip_length = Some(6);
    let mut right = edge(BarEdgeMode::Corner, 0);
    right.lip_length = Some(500);
    let e = edges(edge(BarEdgeMode::Full, 30), none(), left, right);
    let g = cap_geometry(1000, 600, &e, 16).unwrap();
    assert!(g.pieces.contains(&rect(0, 30, 16, 6)));
    assert!(g.pieces.contains(&rect(984, 30, 16, 16)));
}

#[test]
fn lip_on_a_horizontal_edge_extends_from_a_full_side_edge() {
    let mut top = edge(BarEdgeMode::Corner, 0);
    top.lip_length = Some(5);
    let e = edges(top, none(), edge(BarEdgeMode::Full, 24), none());
    let g = cap_geometry(800, 600, &e, 10).unwrap();
    assert_eq!(g.hole, rect(24, 0, 776, 600));
    assert_eq!(g.radii, [10, 0, 0, 0]);
    assert!(g.pieces.contains(&rect(24, 0, 5, 10)));
}

#[test]
fn bottom_lip_grows_upward_from_the_bottom_edge() {
    let e = edges(
        none(),
        edge(BarEdgeMode::Full, 30),
        edge(BarEdgeMode::Corner, 0),
        none(),
    );
    let g = cap_geometry(1000, 600, &e, 10).unwrap();
    assert_eq!(g.radii, [0, 0, 0, 10]);
    assert!(g.pieces.contains(&rect(0, 560, 10, 10)));
}

#[test]
fn corner_without_a_full_neighbour_is_none() {
    use BarEdgeMode::*;
    // Left Corner needs top or bottom Full; only the right edge is Full.
    assert_eq!(effective_modes([None, None, Corner, Full]), [None, None, None, Full]);
    let e = edges(none(), none(), edge(Corner, 0), edge(Full, 20));
    let g = cap_geometry(1000, 600, &e, 10).unwrap();
    assert_eq!(g.radii, [0; 4]);
    assert_eq!(g.pieces, vec![rect(980, 0, 20, 600)]);
    // Corner next to Corner with nothing Full at all draws nothing.
    let e = edges(edge(Corner, 0), none(), edge(Corner, 0), none());
    assert!(cap_geometry(1000, 600, &e, 10).is_none());
}

#[test]
fn radius_larger_than_thickness_still_stays_inside_the_hole() {
    let e = edges(
        edge(BarEdgeMode::Full, 8),
        none(),
        edge(BarEdgeMode::Full, 8),
        none(),
    );
    let g = cap_geometry(1000, 600, &e, 40).unwrap();
    assert_eq!(g.radii[0], 40);
    assert!(g.pieces.contains(&rect(8, 8, 40, 40)));
    // A radius beyond half the hole is clamped rather than folding the curve.
    let g = cap_geometry(100, 60, &e, 500).unwrap();
    assert_eq!(g.radii[0], (g.hole.size.w.min(g.hole.size.h)) / 2);
}

#[test]
fn oversized_thickness_clamps_to_the_output() {
    let e = edges(
        edge(BarEdgeMode::Full, 5000),
        edge(BarEdgeMode::Full, 5000),
        none(),
        none(),
    );
    let g = cap_geometry(100, 60, &e, 10).unwrap();
    assert_eq!(g.hole.size.h, 0);
    assert_eq!(area(&g), 100 * 60);
}

#[test]
fn reservation_counts_only_full_edges() {
    let e = edges(
        edge(BarEdgeMode::Full, 30),
        edge(BarEdgeMode::None, 99),
        edge(BarEdgeMode::Corner, 99),
        edge(BarEdgeMode::Full, 12),
    );
    assert_eq!(
        reserved_insets(&e),
        BarInsets { top: 30, bottom: 0, left: 0, right: 12 }
    );
}

#[test]
fn apply_insets_shrinks_each_side_and_saturates() {
    let bounds = Rect { x: 0, y: 0, width: 1000, height: 600 };
    let r = apply_insets(bounds, BarInsets { top: 30, bottom: 10, left: 20, right: 5 });
    assert_eq!(r, Rect { x: 20, y: 30, width: 975, height: 560 });
    let r = apply_insets(bounds, BarInsets { top: 700, bottom: 700, left: 2000, right: 2000 });
    assert_eq!((r.width, r.height), (0, 0));
}

#[test]
fn edge_rect_is_none_unless_full() {
    let e = edges(edge(BarEdgeMode::Full, 30), none(), edge(BarEdgeMode::Corner, 30), none());
    assert_eq!(edge_rect(EdgeSide::Top, 1000, 600, &e), Some(rect(0, 0, 1000, 30)));
    assert_eq!(edge_rect(EdgeSide::Left, 1000, 600, &e), None, "corner lips carry no modules");
    assert_eq!(edge_rect(EdgeSide::Bottom, 1000, 600, &e), None);
}

#[test]
fn edge_rects_leave_shared_corners_to_the_horizontal_edges_width() {
    let e = edges(
        edge(BarEdgeMode::Full, 30),
        edge(BarEdgeMode::Full, 20),
        edge(BarEdgeMode::Full, 40),
        edge(BarEdgeMode::Full, 50),
    );
    assert_eq!(edge_rect(EdgeSide::Top, 1000, 600, &e), Some(rect(40, 0, 910, 30)));
    assert_eq!(edge_rect(EdgeSide::Bottom, 1000, 600, &e), Some(rect(40, 580, 910, 20)));
    assert_eq!(edge_rect(EdgeSide::Left, 1000, 600, &e), Some(rect(0, 30, 40, 550)));
    assert_eq!(edge_rect(EdgeSide::Right, 1000, 600, &e), Some(rect(950, 30, 50, 550)));
}

#[test]
fn edge_orientation_follows_the_side() {
    use crate::bar_layout::Orientation::*;
    assert_eq!([EdgeSide::Top, EdgeSide::Bottom].map(|s| s.orientation()), [Horizontal, Horizontal]);
    assert_eq!([EdgeSide::Left, EdgeSide::Right].map(|s| s.orientation()), [Vertical, Vertical]);
}

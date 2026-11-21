use std::time::Instant;

use crate::state::{Pos, RubixState};
use crate::model::geometry::Rect;
use std::collections::HashMap;

fn make_rect(x: u32, y: u32, w: u32, h: u32) -> Rect {
    Rect { x, y, width: w, height: h }
}

fn pos(x: i32, y: i32) -> Pos {
    Pos { x, y }
}

// ---- ease ----

#[test]
fn ease_zero_is_zero() {
    assert_eq!(RubixState::ease(0.0), 0.0);
}

#[test]
fn ease_one_is_one() {
    assert_eq!(RubixState::ease(1.0), 1.0);
}

#[test]
fn ease_clamps_below_zero() {
    assert_eq!(RubixState::ease(-0.5), RubixState::ease(0.0));
}

#[test]
fn ease_clamps_above_one() {
    assert_eq!(RubixState::ease(1.5), RubixState::ease(1.0));
}

#[test]
fn ease_is_monotonic() {
    let step = 0.01;
    let mut prev = RubixState::ease(0.0);
    for i in 1..=100u32 {
        let t = i as f32 * step;
        let val = RubixState::ease(t);
        assert!(val >= prev, "ease not monotonic at t={}", t);
        prev = val;
    }
}

#[test]
fn ease_out_is_above_linear() {
    for i in 1..100u32 {
        let t = i as f32 / 100.0;
        let val = RubixState::ease(t);
        assert!(val > t, "ease({}) should be > {} for ease-out", t, t);
    }
}

// ---- lerp_pos ----

#[test]
fn lerp_pos_at_zero_equals_from() {
    let from = pos(10, 20);
    let to = pos(30, 40);
    let result = RubixState::lerp_pos(from, to, 0.0);
    assert_eq!(result, from);
}

#[test]
fn lerp_pos_at_one_equals_to() {
    let from = pos(10, 20);
    let to = pos(30, 40);
    let result = RubixState::lerp_pos(from, to, 1.0);
    assert_eq!(result, to);
}

#[test]
fn lerp_pos_midpoint_is_rounded_average() {
    let from = pos(0, 0);
    let to = pos(10, 10);
    let result = RubixState::lerp_pos(from, to, 0.5);
    assert_eq!(result.x, 5);
    assert_eq!(result.y, 5);
}

#[test]
fn lerp_pos_midpoint_of_even_odd() {
    let from = pos(0, 0);
    let to = pos(9, 9);
    let result = RubixState::lerp_pos(from, to, 0.5);
    // (0 + 9*0.5) = 4.5 -> round to 4 or 5
    assert!(result.x == 4 || result.x == 5);
    assert!(result.y == 4 || result.y == 5);
}

#[test]
fn lerp_pos_handles_negative_from() {
    // A leave-to-top / enter-from-above endpoint can legitimately be negative
    // now that coordinates are signed (no clamp).
    let from = pos(0, -500);
    let to = pos(0, 100);
    let result = RubixState::lerp_pos(from, to, 0.0);
    assert_eq!(result.y, -500);
}

// ---- plan_transition: Scroll ----

fn plan_scroll(
    current: HashMap<u32, Pos>,
    targets: &[(u32, Rect)],
    down: bool,
) -> HashMap<u32, crate::state::Tween> {
    let now = Instant::now();
    // Use a generous bounds height for testing
    let bounds = make_rect(0, 0, 1920, 1080);
    let transition = crate::state::Transition::Scroll { down };
    RubixState::plan_transition(&current, targets, transition, bounds, now)
}

#[test]
fn plan_scroll_down_move_in_both() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 100));
    let targets = vec![(1, make_rect(0, 150, 200, 300))];
    let tweens = plan_scroll(current, &targets, true);
    assert!(tweens.contains_key(&1));
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Move);
    assert_eq!(tween.from, pos(0, 100));
    assert_eq!(tween.to, pos(0, 150));
}

#[test]
fn plan_scroll_down_enter_in_targets_only() {
    let current: HashMap<u32, Pos> = HashMap::new();
    let target = make_rect(0, 0, 200, 300);
    let targets = vec![(1, target)];
    let tweens = plan_scroll(current, &targets, true);
    assert!(tweens.contains_key(&1));
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(tween.to, pos(target.x as i32, target.y as i32));
    assert_eq!(tween.from.x, target.x as i32);
    // enter from BELOW: from.y = target.y + bounds.height
    assert_eq!(tween.from.y, target.y as i32 + 1080);
}

#[test]
fn plan_scroll_down_leave_in_current_only() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let cur = pos(0, 100);
    current.insert(1, cur);
    let targets: Vec<(u32, Rect)> = vec![];
    let tweens = plan_scroll(current, &targets, true);
    assert!(tweens.contains_key(&1));
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    assert_eq!(tween.from, cur);
    // leave to TOP: to.y = current.y - bounds.height -- NO clamp, may go negative.
    assert_eq!(tween.to.y, 100 - 1080);
    assert_eq!(tween.to.x, cur.x);
}

#[test]
fn plan_scroll_down_enter_from_below() {
    let current: HashMap<u32, Pos> = HashMap::new();
    let target = make_rect(0, 500, 200, 300);
    let targets = vec![(1, target)];
    let tweens = plan_scroll(current, &targets, true);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(tween.from.x, target.x as i32);
    assert_eq!(tween.from.y, target.y as i32 + 1080);
}

#[test]
fn plan_scroll_down_leave_to_top_goes_negative() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let cur = pos(0, 400);
    current.insert(1, cur);
    let targets: Vec<(u32, Rect)> = vec![];
    let tweens = plan_scroll(current, &targets, true);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    // to.y = current.y - bounds.height, unclamped -- this is the bug fix:
    // a near-top group must slide fully off-screen (negative), not freeze at 0.
    assert_eq!(tween.to.y, 400 - 1080);
    assert!(tween.to.y < 0);
}

#[test]
fn plan_scroll_up_enter_from_above_is_negative() {
    let current: HashMap<u32, Pos> = HashMap::new();
    let target = make_rect(0, 500, 200, 300);
    let targets = vec![(1, target)];
    let tweens = plan_scroll(current, &targets, false);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(tween.from.x, target.x as i32);
    // enter from ABOVE: from.y = target.y - bounds.height, unclamped.
    assert_eq!(tween.from.y, 500 - 1080);
}

#[test]
fn plan_scroll_up_leave_to_bottom() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let cur = pos(0, 200);
    current.insert(1, cur);
    let targets: Vec<(u32, Rect)> = vec![];
    let tweens = plan_scroll(current, &targets, false);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    // to.y = current.y + bounds.height
    assert_eq!(tween.to.y, 200 + 1080);
}

#[test]
fn plan_empty_current_one_target_gives_enter() {
    let current: HashMap<u32, Pos> = HashMap::new();
    let target = make_rect(0, 0, 200, 300);
    let targets = vec![(1, target)];
    let tweens = plan_scroll(current, &targets, true);
    assert_eq!(tweens.len(), 1);
    assert!(tweens.contains_key(&1));
    assert_eq!(tweens[&1].kind, crate::state::TweenKind::Enter);
    assert_eq!(tweens[&1].to, pos(target.x as i32, target.y as i32));
}

#[test]
fn plan_both_current_and_targets_populated() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 0));
    current.insert(2, pos(100, 0));
    // only window 1 is still visible; window 2 is leaving
    let targets = vec![(1, make_rect(0, 50, 100, 200))];
    let tweens = plan_scroll(current, &targets, true);
    assert_eq!(tweens.len(), 2);
    assert!(tweens.contains_key(&1));
    assert_eq!(tweens[&1].kind, crate::state::TweenKind::Move);
    assert!(tweens.contains_key(&2));
    assert_eq!(tweens[&2].kind, crate::state::TweenKind::Leave);
}

// ---- plan_transition: Rotate ----

fn plan_rotate(
    current: HashMap<u32, Pos>,
    targets: &[(u32, Rect)],
    right: bool,
) -> HashMap<u32, crate::state::Tween> {
    let now = Instant::now();
    let bounds = make_rect(0, 0, 1920, 1080);
    RubixState::plan_transition(&current, targets, crate::state::Transition::Rotate { right }, bounds, now)
}

#[test]
fn plan_rotate_right_enters_from_left_and_leaves_to_right() {
    let target = make_rect(1500, 0, 200, 300);
    let tweens = plan_rotate(HashMap::new(), &vec![(1, target)], true);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(tween.from, pos(1500 - 1920, 0));
    assert_eq!(tween.to, pos(1500, 0));

    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(100, 0));
    let tween = plan_rotate(current, &vec![], true)[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    assert_eq!(tween.to, pos(100 + 1920, 0));
}

#[test]
fn plan_rotate_left_enters_from_right_and_leaves_to_left() {
    let target = make_rect(100, 0, 200, 300);
    let tween = plan_rotate(HashMap::new(), &vec![(1, target)], false)[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(tween.from, pos(100 + 1920, 0));

    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(1500, 0));
    let tween = plan_rotate(current, &vec![], false)[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    assert_eq!(tween.to, pos(1500 - 1920, 0));
}

#[test]
fn plan_rotate_move_goes_current_to_target_unchanged() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 0));
    let target = make_rect(500, 0, 200, 300);
    let targets = vec![(1, target)];
    let tweens = plan_rotate(current, &targets, true);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Move);
    assert_eq!(tween.from, pos(0, 0));
    assert_eq!(tween.to, pos(target.x as i32, target.y as i32));
}

// ---- plan_transition: Rotate wrap (ghost) ----
//
// Render injection (the actual second draw call in winit.rs/udev.rs) is not
// unit-testable here -- it needs a live renderer/backend. These tests only
// cover the pure wrap-core math in `plan_rotate_move`.

#[test]
fn plan_rotate_wrap_right_to_left_sets_ghost() {
    // 3 columns, bounds width 1920 -> cw = 640. Window moves from the
    // rightmost column (x=1280) to the leftmost (x=0): long_delta = -1280,
    // |long_delta| = 1280 > 960 (width/2) -> wrap.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let orig_from = pos(1280, 0);
    current.insert(1, orig_from);
    let orig_to = make_rect(0, 0, 640, 1080);
    let targets = vec![(1, orig_to)];
    let tweens = plan_rotate(current, &targets, true);
    let tween = tweens[&1];

    assert_eq!(tween.kind, crate::state::TweenKind::Move);
    // wrap_delta = long_delta + width = -1280 + 1920 = 640
    let wrap_delta = 640;
    // Space copy: lands at the real destination.
    assert_eq!(tween.to, pos(0, 0));
    assert_eq!(tween.from, pos(0 - wrap_delta, 0));
    // Ghost: exits off the near edge, starting where the window is now.
    let ghost = tween.ghost.expect("wrap should set a ghost");
    assert_eq!(ghost.from, orig_from);
    assert_eq!(ghost.to, pos(orig_from.x + wrap_delta, orig_from.y));
}

#[test]
fn plan_rotate_wrap_left_to_right_sets_ghost() {
    // Mirror direction: window moves from leftmost (x=0) to rightmost (x=1280).
    // long_delta = 1280 > 960 -> wrap; wrap_delta = 1280 - 1920 = -640.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let orig_from = pos(0, 0);
    current.insert(1, orig_from);
    let orig_to = make_rect(1280, 0, 640, 1080);
    let targets = vec![(1, orig_to)];
    let tweens = plan_rotate(current, &targets, false);
    let tween = tweens[&1];

    let wrap_delta = -640;
    assert_eq!(tween.to, pos(1280, 0));
    assert_eq!(tween.from, pos(1280 - wrap_delta, 0));
    let ghost = tween.ghost.expect("wrap should set a ghost");
    assert_eq!(ghost.from, orig_from);
    assert_eq!(ghost.to, pos(orig_from.x + wrap_delta, orig_from.y));
}

#[test]
fn plan_rotate_two_columns_right_wraps_only_the_right_window() {
    // 2 columns on 1920: swap, each delta is exactly width/2.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 0));
    current.insert(2, pos(960, 0));
    let targets = vec![(1, make_rect(960, 0, 960, 1080)), (2, make_rect(0, 0, 960, 1080))];
    let tweens = plan_rotate(current, &targets, true);

    // Left window moves straight right.
    assert_eq!(tweens[&1].ghost, None);
    assert_eq!(tweens[&1].from, pos(0, 0));
    assert_eq!(tweens[&1].to, pos(960, 0));

    // Right window wraps: ghost exits off the right edge, copy enters from the left.
    let wrapper = tweens[&2];
    let ghost = wrapper.ghost.expect("right window wraps");
    assert_eq!(ghost.from, pos(960, 0));
    assert_eq!(ghost.to, pos(960 + 960, 0));
    assert_eq!(wrapper.from, pos(-960, 0));
    assert_eq!(wrapper.to, pos(0, 0));
}

#[test]
fn plan_rotate_two_columns_left_wraps_only_the_left_window() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 0));
    current.insert(2, pos(960, 0));
    let targets = vec![(1, make_rect(960, 0, 960, 1080)), (2, make_rect(0, 0, 960, 1080))];
    let tweens = plan_rotate(current, &targets, false);

    // Right window moves straight left.
    assert_eq!(tweens[&2].ghost, None);
    assert_eq!(tweens[&2].from, pos(960, 0));
    assert_eq!(tweens[&2].to, pos(0, 0));

    // Left window wraps: ghost exits off the left edge, copy enters from the right.
    let wrapper = tweens[&1];
    let ghost = wrapper.ghost.expect("left window wraps");
    assert_eq!(ghost.from, pos(0, 0));
    assert_eq!(ghost.to, pos(-960, 0));
    assert_eq!(wrapper.from, pos(960 + 960, 0));
    assert_eq!(wrapper.to, pos(960, 0));
}

#[test]
fn plan_rotate_three_columns_only_the_wrapping_column_wraps_both_directions() {
    let xs = [0, 640, 1280];
    for right in [true, false] {
        let mut current: HashMap<u32, Pos> = HashMap::new();
        for (i, x) in xs.iter().enumerate() { current.insert(i as u32, pos(*x, 0)); }
        // right: 0->640, 1->1280, 2->0. left: 0->1280, 1->0, 2->640.
        let dest: [i32; 3] = if right { [640, 1280, 0] } else { [1280, 0, 640] };
        let targets: Vec<(u32, Rect)> = dest.iter().enumerate()
            .map(|(i, x)| (i as u32, make_rect(*x as u32, 0, 640, 1080))).collect();
        let tweens = plan_rotate(current, &targets, right);
        let wrapper = if right { 2 } else { 0 };
        for i in 0..3u32 {
            assert_eq!(tweens[&i].ghost.is_some(), i == wrapper, "right={right} col={i}");
            assert_eq!(tweens[&i].to, pos(dest[i as usize], 0));
        }
    }
}

#[test]
fn plan_rotate_short_adjacent_move_is_not_a_wrap() {
    // |delta| < width/2: a short, plain Move -- no ghost.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let orig_from = pos(0, 0);
    current.insert(1, orig_from);
    let orig_to = make_rect(500, 0, 200, 300);
    let targets = vec![(1, orig_to)];
    let tweens = plan_rotate(current, &targets, true);
    let tween = tweens[&1];

    assert_eq!(tween.ghost, None);
    assert_eq!(tween.from, orig_from);
    assert_eq!(tween.to, pos(500, 0));
}

// ---- reveal: shrink/grow in place ----
//
// The reveal swap trades two NON-adjacent groups: the displaced one is headed
// for a column that is off-screen by definition, so there is no edge to travel
// toward. Both endpoints of every reveal tween are therefore the same point,
// and all the motion lives in the scale channel.

fn plan_reveal(
    current: HashMap<u32, Pos>,
    targets: &[(u32, Rect)],
) -> HashMap<u32, crate::state::Tween> {
    let bounds = make_rect(0, 0, 1920, 1080);
    RubixState::plan_transition(
        &current,
        targets,
        crate::state::Transition::Reveal,
        bounds,
        Instant::now(),
    )
}

#[test]
fn plan_reveal_enter_grows_from_nothing_in_place() {
    let current: HashMap<u32, Pos> = HashMap::new();
    let target = make_rect(300, 200, 400, 500);
    let tweens = plan_reveal(current, &vec![(1, target)]);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Enter);
    // No slide: unlike Scroll/Rotate, `from` is not offset off-screen.
    assert_eq!(tween.from, pos(300, 200));
    assert_eq!(tween.to, pos(300, 200));
    assert_eq!(tween.scale, Some(crate::state::ScaleTrack { from: 0.0, to: 1.0 }));
}

#[test]
fn plan_reveal_leave_shrinks_to_nothing_in_place() {
    let mut current: HashMap<u32, Pos> = HashMap::new();
    let cur = pos(300, 200);
    current.insert(1, cur);
    let tweens = plan_reveal(current, &vec![]);
    let tween = tweens[&1];
    assert_eq!(tween.kind, crate::state::TweenKind::Leave);
    assert_eq!(tween.from, cur);
    assert_eq!(tween.to, cur, "a shrinking window must not also travel off-screen");
    assert_eq!(tween.scale, Some(crate::state::ScaleTrack { from: 1.0, to: 0.0 }));
}

#[test]
fn plan_reveal_leaves_untouched_columns_unscaled() {
    // Only two groups swap; every other visible column holds still. Those
    // windows must stay on the cheap Space-mapped path -- a scale channel here
    // would unmap them and hand them to the hand-rolled render list for no
    // reason.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(7, pos(900, 0));
    let tweens = plan_reveal(current, &vec![(7, make_rect(900, 0, 300, 600))]);
    let tween = tweens[&7];
    assert_eq!(tween.kind, crate::state::TweenKind::Move);
    assert_eq!(tween.scale, None);
    assert_eq!(tween.from, tween.to);
}

#[test]
fn plan_reveal_swaps_both_directions_at_once() {
    // The real shape of a swap: the revealed group enters while the displaced
    // group leaves, in the same plan, at the same slot.
    let mut current: HashMap<u32, Pos> = HashMap::new();
    current.insert(1, pos(0, 0));                       // displaced
    let targets = vec![(10, make_rect(0, 0, 300, 600))]; // revealed
    let tweens = plan_reveal(current, &targets);
    assert_eq!(tweens[&1].kind, crate::state::TweenKind::Leave);
    assert_eq!(tweens[&1].scale.unwrap().to, 0.0);
    assert_eq!(tweens[&10].kind, crate::state::TweenKind::Enter);
    assert_eq!(tweens[&10].scale.unwrap().from, 0.0);
    // Both animate over the same rect, which is what reads as a trade.
    assert_eq!(tweens[&1].from, tweens[&10].to);
}

// ---- lerp_scale ----

#[test]
fn lerp_scale_hits_both_endpoints() {
    let track = crate::state::ScaleTrack { from: 0.0, to: 1.0 };
    assert_eq!(RubixState::lerp_scale(track, 0.0), 0.0);
    assert_eq!(RubixState::lerp_scale(track, 1.0), 1.0);
}

#[test]
fn lerp_scale_runs_backwards_for_a_shrink() {
    let track = crate::state::ScaleTrack { from: 1.0, to: 0.0 };
    assert_eq!(RubixState::lerp_scale(track, 0.0), 1.0);
    assert_eq!(RubixState::lerp_scale(track, 0.5), 0.5);
    assert_eq!(RubixState::lerp_scale(track, 1.0), 0.0);
}

// ---- group_bounds (the Group maximize stage's rect) ----

use crate::state::group_bounds;

#[test]
fn group_bounds_of_no_matching_tiles_is_none() {
    // The off-screen case: a scrolled-away group contributes no entries to
    // `targets`, and must not be blown up.
    let targets = vec![(1, make_rect(0, 0, 100, 100))];
    assert_eq!(group_bounds(&targets, &[7, 8]), None);
}

#[test]
fn group_bounds_of_empty_id_list_is_none() {
    let targets = vec![(1, make_rect(0, 0, 100, 100))];
    assert_eq!(group_bounds(&targets, &[]), None);
}

#[test]
fn group_bounds_of_a_lone_tile_is_that_tile() {
    let tile = make_rect(30, 40, 200, 300);
    let targets = vec![(1, tile)];
    assert_eq!(group_bounds(&targets, &[1]), Some(tile));
}

#[test]
fn group_bounds_unions_across_a_split_seam() {
    // Two tiles stacked with a 10px seam between them: the union must span the
    // seam, not report either half.
    let targets = vec![
        (1, make_rect(100, 0, 400, 295)),
        (2, make_rect(100, 305, 400, 295)),
    ];
    assert_eq!(group_bounds(&targets, &[1, 2]), Some(make_rect(100, 0, 400, 600)));
}

#[test]
fn group_bounds_ignores_tiles_outside_the_group() {
    // Neighbouring columns are in `targets` too; including them would blow the
    // window up across the whole screen instead of its own band.
    let targets = vec![
        (1, make_rect(0, 0, 300, 600)),
        (2, make_rect(310, 0, 300, 600)),
        (3, make_rect(620, 0, 300, 600)),
    ];
    assert_eq!(group_bounds(&targets, &[2]), Some(make_rect(310, 0, 300, 600)));
}

// The claim the whole approach rests on: the union of a group's tiles IS the
// column band `compute_layout` laid them into. If this ever fails, the Group
// stage is misaligned against the grid and the rect must be computed from the
// band arithmetic directly instead of derived from the tiles.
#[test]
fn group_bounds_reproduces_the_column_band_exactly() {
    use crate::model::grid::{Column, Group, Monitor};
    use crate::model::tiling::{SplitDirection, TilingNode};

    let bounds = make_rect(0, 0, 1920, 1080);
    let (outer_gap, inner_gap) = (20, 10);

    // Same grid twice, differing only in how many windows sit in column 1's
    // group: one window, versus a three-way split.
    let build = |middle: Group| {
        let mut mon = Monitor::new(0, 0);
        for group in [Group::new(TilingNode::Leaf { window_id: 1 }, 1), middle, Group::new(TilingNode::Leaf { window_id: 9 }, 9)] {
            let mut col = Column::new(0);
            col.add_group(group);
            mon.add_column(col);
        }
        mon.increment_visible_columns(3);
        mon
    };

    let mut split = Group::new(TilingNode::Leaf { window_id: 2 }, 2);
    split.add_window(SplitDirection::Vertical, 3, 2);
    split.add_window(SplitDirection::Horizontal, 4, 3);

    let lone = build(Group::new(TilingNode::Leaf { window_id: 2 }, 2));
    let many = build(split);

    let band = lone
        .compute_layout(bounds, outer_gap, inner_gap)
        .into_iter()
        .find(|(id, _)| *id == 2)
        .map(|(_, rect)| rect)
        .expect("the lone window's tile is its whole band");

    let targets = many.compute_layout(bounds, outer_gap, inner_gap);
    assert_eq!(
        group_bounds(&targets, &[2, 3, 4]),
        Some(band),
        "a split group's tiles must union back to the band a lone window fills"
    );
}

// ---- the maximize ring ----

use crate::state::{next_maximize, MaximizeState};

const W: u32 = 1;

#[test]
fn forward_from_rest_enters_at_group_when_the_window_has_siblings() {
    assert_eq!(next_maximize(MaximizeState::None, W, true, true), MaximizeState::Group(W));
}

#[test]
fn forward_runs_group_then_monitor_then_none() {
    let a = next_maximize(MaximizeState::None, W, true, true);
    let b = next_maximize(a, W, true, true);
    let c = next_maximize(b, W, true, true);
    assert_eq!((a, b, c), (MaximizeState::Group(W), MaximizeState::Monitor(W), MaximizeState::None));
}

#[test]
fn reverse_from_rest_goes_straight_to_monitor() {
    assert_eq!(next_maximize(MaximizeState::None, W, false, true), MaximizeState::Monitor(W));
}

#[test]
fn reverse_runs_monitor_then_group_then_none() {
    let a = next_maximize(MaximizeState::None, W, false, true);
    let b = next_maximize(a, W, false, true);
    let c = next_maximize(b, W, false, true);
    assert_eq!((a, b, c), (MaximizeState::Monitor(W), MaximizeState::Group(W), MaximizeState::None));
}

// A lone window's tile already IS its group rect, so the Group stage would be a
// press that visibly does nothing. It has to vanish from the ring in BOTH
// directions, not just the forward one.
#[test]
fn a_lone_window_skips_group_going_forward() {
    assert_eq!(next_maximize(MaximizeState::None, W, true, false), MaximizeState::Monitor(W));
}

#[test]
fn a_lone_window_skips_group_going_backward() {
    assert_eq!(next_maximize(MaximizeState::Monitor(W), W, false, false), MaximizeState::None);
}

#[test]
fn both_directions_leave_the_ring_at_none() {
    assert_eq!(next_maximize(MaximizeState::Monitor(W), W, true, true), MaximizeState::None);
    assert_eq!(next_maximize(MaximizeState::Group(W), W, false, true), MaximizeState::None);
}

// Reversing mid-cycle must retrace, not skip: Group -> Monitor -> Group.
#[test]
fn reversing_after_a_forward_press_returns_to_the_previous_stage() {
    let forward = next_maximize(MaximizeState::Group(W), W, true, true);
    assert_eq!(forward, MaximizeState::Monitor(W));
    assert_eq!(next_maximize(forward, W, false, true), MaximizeState::Group(W));
}

// Another window holding the cycle does not hand over its position -- the new
// window enters the ring from the start of whichever direction was pressed.
#[test]
fn a_press_on_a_different_window_takes_over_the_cycle_from_the_start() {
    let other = MaximizeState::Monitor(99);
    assert_eq!(next_maximize(other, W, true, true), MaximizeState::Group(W));
    assert_eq!(next_maximize(other, W, false, true), MaximizeState::Monitor(W));
}

// ---- idle_timer_delay ----

use crate::config::IdleConfig;
use crate::state::idle_timer_delay;
use std::time::Duration;

fn idle_cfg(enabled: bool, screen_off_seconds: u64) -> IdleConfig {
    IdleConfig { enabled, screen_off_seconds, inhibit_when_fullscreen: true }
}

#[test]
fn idle_timer_disarms_while_screen_already_off() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(true, false, false, &cfg, Duration::ZERO), None);
}

#[test]
fn idle_timer_disarms_while_inhibited() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(false, true, false, &cfg, Duration::ZERO), None);
}

#[test]
fn idle_timer_disarms_when_disabled() {
    let cfg = idle_cfg(false, 600);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, Duration::ZERO), None);
}

#[test]
fn idle_timer_disarms_at_zero_seconds_even_when_enabled() {
    let cfg = idle_cfg(true, 0);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, Duration::ZERO), None);
}

#[test]
fn idle_timer_arms_full_timeout_with_no_elapsed_time() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, Duration::ZERO), Some(Duration::from_secs(600)));
}

#[test]
fn idle_timer_arms_remaining_time_after_partial_elapse() {
    let cfg = idle_cfg(true, 600);
    let elapsed = Duration::from_secs(400);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, elapsed), Some(Duration::from_secs(200)));
}

// Config hot-reload shortening the timeout below the already-elapsed idle
// duration must fire almost immediately, not wait out a fresh full timeout --
// `saturating_sub` clamps to zero rather than underflowing/panicking.
#[test]
fn idle_timer_clamps_to_zero_when_already_past_the_new_shorter_timeout() {
    let cfg = idle_cfg(true, 60);
    let elapsed = Duration::from_secs(600);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, elapsed), Some(Duration::ZERO));
}

// screen_off and idle_inhibited are independent guards -- both set still
// disarms (order/precedence should not matter).
#[test]
fn idle_timer_disarms_when_both_screen_off_and_inhibited() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(true, true, false, &cfg, Duration::ZERO), None);
}

// A fullscreen window disarms the idle timer exactly like a real
// idle-inhibit lock, when `inhibit_when_fullscreen` is on (the default) --
// this is what keeps an X11 game (no idle-inhibit protocol available to it
// at all) from being blanked mid-session.
#[test]
fn idle_timer_disarms_when_fullscreen_and_inhibit_when_fullscreen_is_on() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(false, false, true, &cfg, Duration::ZERO), None);
}

// With the config knob off, a fullscreen window is back to ordinary
// idle-inhibit-protocol behaviour -- no special-casing, normal delay.
#[test]
fn idle_timer_ignores_fullscreen_when_inhibit_when_fullscreen_is_off() {
    let cfg = IdleConfig { enabled: true, screen_off_seconds: 600, inhibit_when_fullscreen: false };
    assert_eq!(idle_timer_delay(false, false, true, &cfg, Duration::ZERO), Some(Duration::from_secs(600)));
}

// No fullscreen window: unchanged behaviour regardless of the knob.
#[test]
fn idle_timer_unaffected_by_inhibit_when_fullscreen_when_nothing_is_fullscreen() {
    let cfg = idle_cfg(true, 600);
    assert_eq!(idle_timer_delay(false, false, false, &cfg, Duration::ZERO), Some(Duration::from_secs(600)));
}

// ---- any_off / all_off (Phase 3: per-output power state) ----

use crate::state::{all_off, any_off};

fn statuses(pairs: &[(&str, bool)]) -> Vec<(String, bool)> {
    pairs.iter().map(|(n, off)| (n.to_string(), *off)).collect()
}

#[test]
fn any_off_is_false_with_no_outputs() {
    assert!(!any_off(&statuses(&[])));
}

#[test]
fn any_off_is_false_when_every_output_is_on() {
    assert!(!any_off(&statuses(&[("DP-3", false), ("HDMI-A-1", false)])));
}

#[test]
fn any_off_is_true_when_one_of_several_outputs_is_off() {
    assert!(any_off(&statuses(&[("DP-3", true), ("HDMI-A-1", false)])));
}

#[test]
fn all_off_is_false_with_no_outputs() {
    // Deliberately not vacuously true -- nothing to call "blanked" yet.
    assert!(!all_off(&statuses(&[])));
}

#[test]
fn all_off_is_false_when_only_some_outputs_are_off() {
    assert!(!all_off(&statuses(&[("DP-3", true), ("HDMI-A-1", false)])));
}

#[test]
fn all_off_is_true_only_when_every_output_is_off() {
    assert!(all_off(&statuses(&[("DP-3", true), ("HDMI-A-1", true)])));
}

// The idle timer must keep counting down while any output is still lit
// (its job -- blank everything -- isn't done), but wake-on-input must fire
// as soon as even one output is dark. Same input, deliberately different
// answers -- this is the crux of the Phase 3 any-vs-all split.
#[test]
fn any_and_all_diverge_on_a_partially_off_multi_monitor_setup() {
    let mixed = statuses(&[("DP-3", true), ("HDMI-A-1", false)]);
    assert!(any_off(&mixed), "wake-on-input should still have something to wake");
    assert!(!all_off(&mixed), "idle timer should still be counting down");
}

// ---- mouse_follows_focus_target (pure geometry, no compositor) ----

use crate::state::mouse_follows_focus_target;
use smithay::utils::{Logical, Point, Rectangle};

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
    Rectangle::new((x, y).into(), (w, h).into())
}

#[test]
fn mouse_follows_focus_target_is_none_when_pointer_already_inside_window() {
    let window = rect(0, 0, 200, 200);
    let outputs = [rect(0, 0, 1920, 1080)];
    let pointer = Point::<f64, Logical>::from((50.0, 50.0));
    assert_eq!(mouse_follows_focus_target(window, &outputs, pointer), None);
}

#[test]
fn mouse_follows_focus_target_is_none_when_window_is_off_every_output() {
    // Mirrors grid_tests.rs::focus_window_alone_can_park_the_cursor_off_screen --
    // the model tolerates a focused window with no on-screen geometry at all.
    let window = rect(5000, 5000, 200, 200);
    let outputs = [rect(0, 0, 1920, 1080)];
    let pointer = Point::<f64, Logical>::from((10.0, 10.0));
    assert_eq!(mouse_follows_focus_target(window, &outputs, pointer), None);
}

#[test]
fn mouse_follows_focus_target_picks_the_larger_straddled_intersection() {
    // Window spans two outputs; most of it sits on the second (wider overlap),
    // so the target must be the centre of that larger slice, not the first
    // output encountered or the window's own centre.
    let window = rect(1800, 0, 400, 200); // 1800..2200
    let left_output = rect(0, 0, 1920, 1080); // overlap: 1800..1920 (120 wide)
    let right_output = rect(1920, 0, 1920, 1080); // overlap: 1920..2200 (280 wide)
    let outputs = [left_output, right_output];
    let pointer = Point::<f64, Logical>::from((10.0, 10.0));
    let target = mouse_follows_focus_target(window, &outputs, pointer).expect("straddling window is visible");
    // Larger intersection is on the right output: x in [1920, 2200], y in [0, 200].
    assert_eq!(target, Point::from((2060.0, 100.0)));
}

#[test]
fn mouse_follows_focus_target_uses_the_visible_part_when_partly_off_the_right_edge() {
    let window = rect(1800, 0, 400, 200); // 1800..2200, only one output
    let outputs = [rect(0, 0, 1920, 1080)];
    let pointer = Point::<f64, Logical>::from((10.0, 10.0));
    let target = mouse_follows_focus_target(window, &outputs, pointer).expect("partially visible window is visible");
    // Visible slice is x in [1800, 1920], y in [0, 200] -- centre of that, not
    // the centre of the full (partly off-screen) window rect.
    assert_eq!(target, Point::from((1860.0, 100.0)));
}

#[test]
fn mouse_follows_focus_target_is_the_true_centre_when_fully_visible_on_one_output() {
    let window = rect(100, 100, 200, 200);
    let outputs = [rect(0, 0, 1920, 1080)];
    let pointer = Point::<f64, Logical>::from((10.0, 10.0));
    let target = mouse_follows_focus_target(window, &outputs, pointer).expect("fully visible window is visible");
    assert_eq!(target, Point::from((200.0, 200.0)));
}

// ---- fullscreen_veto (the focus-follows-mouse gate's predicate) ----
//
// `RubixState` cannot be constructed in a unit test -- there is no test-only
// harness for it anywhere in this file or crate, and every existing test here
// works either against plain model data or a free function extracted for this
// exact reason (see `mouse_follows_focus_target` above). `fullscreen_veto`
// follows the same pattern rather than introducing a new harness.

use crate::state::{fullscreen_veto, output_containing_center, select_fullscreen_output, visible_fullscreen_ids};
use std::collections::HashSet;

#[test]
fn fullscreen_veto_suppresses_when_the_focused_window_is_fullscreen_under_the_pointer() {
    let mut fullscreen_windows = HashSet::new();
    fullscreen_windows.insert(7);
    assert!(fullscreen_veto(&fullscreen_windows, Some(7), Some("DP-1"), Some("DP-1")));
}

#[test]
fn fullscreen_veto_does_not_suppress_when_the_pointer_is_on_another_output() {
    let mut fullscreen_windows = HashSet::new();
    fullscreen_windows.insert(7);
    assert!(!fullscreen_veto(&fullscreen_windows, Some(7), Some("DP-1"), Some("DP-3")));
}

#[test]
fn fullscreen_veto_does_not_suppress_when_a_different_window_is_focused() {
    let mut fullscreen_windows = HashSet::new();
    fullscreen_windows.insert(7);
    assert!(!fullscreen_veto(&fullscreen_windows, Some(3), Some("DP-1"), Some("DP-1")));
}

#[test]
fn fullscreen_veto_does_not_suppress_with_no_focused_window() {
    let mut fullscreen_windows = HashSet::new();
    fullscreen_windows.insert(7);
    assert!(!fullscreen_veto(&fullscreen_windows, None, None, Some("DP-1")));
}

#[test]
fn fullscreen_veto_does_not_suppress_when_nothing_is_fullscreen() {
    let fullscreen_windows = HashSet::new();
    assert!(!fullscreen_veto(&fullscreen_windows, Some(7), Some("DP-1"), Some("DP-1")));
}

// ---- select_fullscreen_output (which monitor a fullscreen window owns) ----

fn geo(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
    Rectangle::new((x, y).into(), (w, h).into())
}

fn two_outputs() -> Vec<(String, Rectangle<i32, Logical>)> {
    vec![
        ("DP-3".to_string(), geo(0, 0, 3440, 1440)),
        ("DP-1".to_string(), geo(3440, 0, 3840, 2160)),
    ]
}

fn at(x: i32, y: i32) -> Option<Point<i32, Logical>> {
    Some(Point::from((x, y)))
}

#[test]
fn select_output_prefers_the_named_output_over_everything() {
    let picked = select_fullscreen_output(
        Some("DP-3"),
        Some(geo(3440, 0, 3840, 2160)),
        at(3500, 10),
        Some("DP-1"),
        &two_outputs(),
    );
    assert_eq!(picked.as_deref(), Some("DP-3"));
}

#[test]
fn select_output_uses_the_centre_of_the_requested_rect() {
    let picked = select_fullscreen_output(None, Some(geo(3440, 0, 3840, 2160)), at(10, 10), Some("DP-3"), &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-1"));
}

#[test]
fn select_output_requested_rect_straddling_outputs_goes_by_centre() {
    // Mostly on DP-3 with its right edge poking into DP-1.
    let picked = select_fullscreen_output(None, Some(geo(1000, 0, 3000, 1000)), None, None, &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-3"));
}

#[test]
fn select_output_falls_to_location_when_request_centre_is_off_every_output() {
    let picked = select_fullscreen_output(None, Some(geo(20000, 0, 100, 100)), at(3500, 10), Some("DP-3"), &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-1"));
}

#[test]
fn select_output_uses_location_before_the_active_output() {
    let picked = select_fullscreen_output(None, None, at(3500, 10), Some("DP-3"), &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-1"));
}

#[test]
fn select_output_uses_the_active_output_without_location() {
    let picked = select_fullscreen_output(None, None, None, Some("DP-1"), &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-1"));
}

#[test]
fn select_output_falls_back_to_the_first_output() {
    let picked = select_fullscreen_output(None, None, None, None, &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-3"));
}

#[test]
fn select_output_skips_an_unplugged_hint_and_active_output() {
    let picked = select_fullscreen_output(Some("HDMI-A-1"), None, None, Some("HDMI-A-1"), &two_outputs());
    assert_eq!(picked.as_deref(), Some("DP-3"));
}

#[test]
fn select_output_with_no_outputs_is_none() {
    assert_eq!(select_fullscreen_output(Some("DP-1"), Some(geo(0, 0, 10, 10)), at(0, 0), Some("DP-1"), &[]), None);
}

#[test]
fn output_containing_center_merges_to_the_right_monitor() {
    // A partial X11 request (position only) merged over a 1920x1080 base: the
    // centre lands on DP-1 even though the origin is on DP-3's right edge.
    let merged = geo(3400, 0, 1920, 1080);
    assert_eq!(output_containing_center(merged, &two_outputs()).as_deref(), Some("DP-1"));
}

// ---- visible_fullscreen_ids (per-output fullscreen visibility) ----

fn entry(id: u32, output: &str, stamp: u64) -> (u32, String, u64) {
    (id, output.to_string(), stamp)
}

#[test]
fn fullscreen_stays_visible_when_focus_is_on_another_output() {
    let entries = [entry(21, "DP-1", 1)];
    let visible = visible_fullscreen_ids(&entries, Some((5, "DP-3")));
    assert!(visible.contains(&21));
}

#[test]
fn fullscreen_is_hidden_when_a_tiled_window_on_its_output_is_focused() {
    let entries = [entry(21, "DP-1", 1)];
    let visible = visible_fullscreen_ids(&entries, Some((5, "DP-1")));
    assert!(visible.is_empty());
}

#[test]
fn fullscreen_is_visible_when_it_is_focused_or_nothing_is_focused() {
    let entries = [entry(21, "DP-1", 1)];
    assert!(visible_fullscreen_ids(&entries, Some((21, "DP-1"))).contains(&21));
    assert!(visible_fullscreen_ids(&entries, None).contains(&21));
}

#[test]
fn two_fullscreen_on_one_output_the_focused_one_wins() {
    let entries = [entry(21, "DP-1", 5), entry(22, "DP-1", 9)];
    let visible = visible_fullscreen_ids(&entries, Some((21, "DP-1")));
    assert_eq!(visible, HashSet::from([21]));
}

#[test]
fn two_fullscreen_on_one_output_unfocused_the_most_recent_wins() {
    let entries = [entry(21, "DP-1", 9), entry(22, "DP-1", 5)];
    let visible = visible_fullscreen_ids(&entries, Some((5, "DP-3")));
    assert_eq!(visible, HashSet::from([21]));
}

#[test]
fn two_fullscreen_on_one_output_equal_stamps_break_ties_by_id() {
    let entries = [entry(21, "DP-1", 3), entry(22, "DP-1", 3)];
    assert_eq!(visible_fullscreen_ids(&entries, None), HashSet::from([22]));
    let reversed = [entry(22, "DP-1", 3), entry(21, "DP-1", 3)];
    assert_eq!(visible_fullscreen_ids(&reversed, None), HashSet::from([22]));
}

#[test]
fn fullscreen_windows_on_different_outputs_are_each_visible() {
    let entries = [entry(21, "DP-1", 1), entry(30, "DP-3", 2)];
    let visible = visible_fullscreen_ids(&entries, Some((21, "DP-1")));
    assert_eq!(visible, HashSet::from([21, 30]));
}

// ---- color_state_change_ready (the fullscreen-teardown colour debounce) ----
//
// Extracted as a free function for the same reason as `fullscreen_veto`
// above: `RubixState` cannot be constructed in a unit test.

use crate::state::color_state_change_ready;

#[test]
fn color_state_change_ready_is_immediate_when_no_recent_teardown() {
    assert!(color_state_change_ready(None, Duration::from_secs(10)));
}

#[test]
fn color_state_change_ready_is_not_ready_before_the_settle_window_elapses() {
    assert!(!color_state_change_ready(
        Some(Duration::from_secs(3)),
        Duration::from_secs(10)
    ));
}

#[test]
fn color_state_change_ready_is_ready_exactly_at_the_settle_window() {
    assert!(color_state_change_ready(
        Some(Duration::from_secs(10)),
        Duration::from_secs(10)
    ));
}

#[test]
fn color_state_change_ready_is_ready_after_the_settle_window() {
    assert!(color_state_change_ready(
        Some(Duration::from_secs(15)),
        Duration::from_secs(10)
    ));
}

#[test]
fn color_state_change_ready_is_not_ready_at_the_2026_09_04_postmortem_gap() {
    // The observed incident: a manual HDR toggle 8s after a game quit took
    // the EGL context down. Anything under the 10s settle window must still
    // be held off.
    assert!(!color_state_change_ready(
        Some(Duration::from_secs(8)),
        Duration::from_secs(10)
    ));
}

// ---- gpu_recovery_exhausted (bounding context-loss recovery retries) ----

use crate::state::gpu_recovery_exhausted;

#[test]
fn gpu_recovery_exhausted_is_false_below_the_limit() {
    assert!(!gpu_recovery_exhausted(11, 12));
}

#[test]
fn gpu_recovery_exhausted_is_true_at_the_limit() {
    assert!(gpu_recovery_exhausted(12, 12));
}

#[test]
fn gpu_recovery_exhausted_is_true_above_the_limit() {
    assert!(gpu_recovery_exhausted(13, 12));
}

// ---- feedback pulse ----

use crate::state::{FeedbackPulse, PulseEdge};


fn pulse_at(start: Instant, intensity: f32, ms: u64) -> FeedbackPulse {
    FeedbackPulse::new("DP-1".into(), PulseEdge::Left, intensity, Duration::from_millis(ms), start)
}

#[test]
fn pulse_is_active_before_expiry_and_inactive_after() {
    let start = Instant::now();
    let p = pulse_at(start, 1.0, 400);
    assert!(p.is_active(start));
    assert!(p.is_active(start + Duration::from_millis(399)));
    assert!(!p.is_active(start + Duration::from_millis(400)));
    assert!(!p.is_active(start + Duration::from_secs(60)));
}

#[test]
fn pulse_zero_duration_is_never_active() {
    let start = Instant::now();
    assert!(!pulse_at(start, 1.0, 0).is_active(start));
}

#[test]
fn pulse_intensity_decreases_monotonically_to_zero() {
    let start = Instant::now();
    let p = pulse_at(start, 0.8, 500);
    assert!((p.current_intensity(start) - 0.8).abs() < 1e-6);
    let mut prev = p.current_intensity(start);
    for ms in 1..500 {
        let v = p.current_intensity(start + Duration::from_millis(ms));
        assert!(v <= prev, "intensity rose at {}ms", ms);
        prev = v;
    }
    assert_eq!(p.current_intensity(start + Duration::from_millis(500)), 0.0);
}

#[test]
fn pulse_clamps_duration_and_intensity() {
    let start = Instant::now();
    let p = pulse_at(start, 5.0, 60_000);
    assert_eq!(p.duration, FeedbackPulse::MAX_DURATION);
    assert_eq!(p.intensity, 1.0);
    assert!(!p.is_active(start + FeedbackPulse::MAX_DURATION));
    assert_eq!(pulse_at(start, -1.0, 100).intensity, 0.0);
    assert_eq!(pulse_at(start, f32::NAN, 100).intensity, 0.0);
}

#[test]
fn pulse_edge_parse_accepts_only_known_names() {
    assert_eq!(PulseEdge::parse("all"), Some(PulseEdge::All));
    assert_eq!(PulseEdge::parse("top"), Some(PulseEdge::Top));
    assert_eq!(PulseEdge::parse("middle"), None);
    assert_eq!(PulseEdge::parse("Left"), None);
}

#[test]
fn step_animations_tracks_pulse_lifetime() {
    let mut event_loop = smithay::reexports::calloop::EventLoop::try_new().unwrap();
    let display = smithay::reexports::wayland_server::Display::new().unwrap();
    let mut state = RubixState::new(&mut event_loop, display, crate::config::Config::load());
    assert!(!state.step_animations());
    state.feedback_pulse = Some(pulse_at(Instant::now(), 1.0, 1000));
    assert!(state.step_animations());
    state.feedback_pulse = Some(pulse_at(Instant::now() - Duration::from_secs(2), 1.0, 100));
    assert!(!state.step_animations());
    assert!(state.feedback_pulse.is_none());
}

// ---- select_migration_target ----

#[test]
fn migration_prefers_the_primary_when_connected() {
    let remaining = vec!["HDMI-A-1".to_string(), "DP-3".to_string()];
    assert_eq!(crate::state::select_migration_target(Some("DP-3"), &remaining).as_deref(), Some("DP-3"));
}

#[test]
fn migration_falls_back_to_any_remaining_output_when_primary_is_gone() {
    let remaining = vec!["HDMI-A-1".to_string()];
    assert_eq!(crate::state::select_migration_target(Some("DP-3"), &remaining).as_deref(), Some("HDMI-A-1"));
    assert_eq!(crate::state::select_migration_target(None, &remaining).as_deref(), Some("HDMI-A-1"));
}

#[test]
fn migration_has_no_target_when_nothing_remains() {
    assert_eq!(crate::state::select_migration_target(Some("DP-3"), &[]), None);
}

// ---- plan_line_tweens ----

fn line_map(entries: &[(u32, i32)]) -> HashMap<u32, Rect> {
    entries.iter().map(|(c, x)| (*c, make_rect(*x as u32, 5, 900, 2))).collect()
}

fn plan_lines(
    old: &HashMap<u32, Rect>,
    new: &HashMap<u32, Rect>,
    transition: crate::state::Transition,
) -> HashMap<u32, crate::state::LineTween> {
    RubixState::plan_line_tweens(old, new, transition, make_rect(0, 0, 1920, 1080), Instant::now())
}

#[test]
fn line_rotate_right_wraps_one_and_slides_other() {
    // Two columns swap: code 2 at left goes right (slides), code 4 at right wraps to left.
    let old = line_map(&[(2, 10), (4, 970)]);
    let new = line_map(&[(2, 970), (4, 10)]);
    let t = plan_lines(&old, &new, crate::state::Transition::Rotate { right: true });
    assert_eq!(t.len(), 2);
    let slide = t[&2].tween;
    assert!(slide.ghost.is_none());
    assert_eq!(slide.from, pos(10, 5));
    assert_eq!(slide.to, pos(970, 5));
    let wrap = t[&4].tween;
    assert!(wrap.ghost.is_some());
    assert_eq!(wrap.to, pos(10, 5));
    assert_eq!(t[&4].size, (900, 2));
}

#[test]
fn line_new_key_enters_from_trailing_side() {
    let old = line_map(&[]);
    let new = line_map(&[(2, 500)]);
    let t = plan_lines(&old, &new, crate::state::Transition::Rotate { right: true });
    assert_eq!(t[&2].tween.kind, crate::state::TweenKind::Enter);
    assert_eq!(t[&2].tween.from, pos(500 - 1920, 5));
}

#[test]
fn line_gone_key_leaves() {
    let old = line_map(&[(2, 500)]);
    let t = plan_lines(&old, &line_map(&[]), crate::state::Transition::Rotate { right: true });
    assert_eq!(t[&2].tween.kind, crate::state::TweenKind::Leave);
    assert_eq!(t[&2].tween.to, pos(500 + 1920, 5));
}

#[test]
fn line_scroll_and_reveal_plan_nothing() {
    let old = line_map(&[(2, 10)]);
    let new = line_map(&[(2, 20), (4, 30)]);
    assert!(plan_lines(&old, &new, crate::state::Transition::Scroll { down: true }).is_empty());
    assert!(plan_lines(&old, &new, crate::state::Transition::Reveal).is_empty());
}

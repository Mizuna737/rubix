use super::*;

const KEY: KeyId = KeyId { device: 1, code: 2 };

fn press(depth: u8, hysteresis: u8, binding: u32) -> Point {
    Point { edge: Edge::Press, depth, hysteresis, hold_ms: 0, binding }
}

fn release(depth: u8, hysteresis: u8, binding: u32) -> Point {
    Point { edge: Edge::Release, depth, hysteresis, hold_ms: 0, binding }
}

fn feed(engine: &mut AnalogEngine, points: &[Point], depths: &[u8]) -> Vec<(Edge, u8)> {
    let mut out = Vec::new();
    for &d in depths {
        engine.update(KEY, d, points, &mut out);
    }
    out.iter().map(|f| (f.edge, f.depth)).collect()
}

#[test]
fn normalize_scales_and_clamps() {
    assert_eq!(normalize(0, 0, 255), 0);
    assert_eq!(normalize(255, 0, 255), 100);
    assert_eq!(normalize(128, 0, 255), 50);
    assert_eq!(normalize(-10, 0, 255), 0);
    assert_eq!(normalize(900, 0, 255), 100);
    assert_eq!(normalize(5, -10, 10), 75);
    assert_eq!(normalize(3, 5, 5), 0);
}

#[test]
fn press_fires_once_per_crossing_and_rearms_below_hysteresis() {
    let mut e = AnalogEngine::default();
    let points = [press(30, 5, 0)];
    assert_eq!(feed(&mut e, &points, &[10, 29, 30, 50, 100]), vec![(Edge::Press, 30)]);
    // Dipping to 26 is above 30 - 5, so no re-arm.
    assert!(feed(&mut e, &points, &[26, 40]).is_empty());
    // Below 25 re-arms.
    assert_eq!(feed(&mut e, &points, &[24, 31]), vec![(Edge::Press, 30)]);
}

#[test]
fn press_near_zero_rearms_at_zero() {
    let mut e = AnalogEngine::default();
    let points = [press(3, 5, 0)];
    assert_eq!(feed(&mut e, &points, &[10, 1, 10]), vec![(Edge::Press, 3)]);
    assert_eq!(feed(&mut e, &points, &[0, 10]), vec![(Edge::Press, 3)]);
}

#[test]
fn several_points_fire_in_the_order_the_finger_passes_them() {
    let mut e = AnalogEngine::default();
    let points = [press(70, 5, 1), press(30, 5, 2), release(30, 5, 3), release(70, 5, 4)];
    let ups = feed(&mut e, &points, &[100]);
    assert_eq!(ups, vec![(Edge::Press, 30), (Edge::Press, 70)]);
    let downs = feed(&mut e, &points, &[0]);
    assert_eq!(downs, vec![(Edge::Release, 70), (Edge::Release, 30)]);
}

#[test]
fn release_needs_arming_above_hysteresis() {
    let mut e = AnalogEngine::default();
    let points = [release(30, 5, 0)];
    // Never reached 35: dropping below 30 is not a release.
    assert!(feed(&mut e, &points, &[32, 10]).is_empty());
    assert_eq!(feed(&mut e, &points, &[36, 29]), vec![(Edge::Release, 30)]);
    // Fired: jitter around 30 does nothing until it climbs to 35 again.
    assert!(feed(&mut e, &points, &[31, 29, 33, 28]).is_empty());
}

#[test]
fn release_at_full_depth_arms_at_the_cap() {
    let mut e = AnalogEngine::default();
    let points = [release(98, 5, 0)];
    assert_eq!(feed(&mut e, &points, &[100, 50]), vec![(Edge::Release, 98)]);
}

#[test]
fn a_point_appearing_while_deep_does_not_fire_for_the_past() {
    let mut e = AnalogEngine::default();
    assert!(feed(&mut e, &[], &[60]).is_empty());
    let points = [press(30, 5, 0)];
    assert!(feed(&mut e, &points, &[65]).is_empty());
    assert_eq!(feed(&mut e, &points, &[10, 40]), vec![(Edge::Press, 30)]);
}

#[test]
fn dropped_points_forget_their_state() {
    let mut e = AnalogEngine::default();
    let a = [press(30, 5, 0)];
    assert_eq!(feed(&mut e, &a, &[50]).len(), 1);
    assert!(feed(&mut e, &[], &[60]).is_empty());
    // The point is back while the key sits deep: settled, no fire.
    assert!(feed(&mut e, &a, &[70]).is_empty());
}

#[test]
fn forget_device_clears_only_that_device() {
    let mut e = AnalogEngine::default();
    let other = KeyId { device: 9, code: 2 };
    let mut out = Vec::new();
    e.update(KEY, 50, &[press(30, 5, 0)], &mut out);
    e.update(other, 50, &[press(30, 5, 0)], &mut out);
    e.forget_device(1);
    assert_eq!(e.depth(KEY), 0);
    assert_eq!(e.depth(other), 50);
}

#[test]
fn stable_updates_after_prune_match_plain_updates() {
    let points = [press(30, 5, 0), release(60, 5, 1)];
    let depths = [10, 35, 70, 55, 20, 40, 90, 10];
    let mut plain = AnalogEngine::default();
    let expected = feed(&mut plain, &points, &depths);
    let mut stable = AnalogEngine::default();
    stable.prune(KEY, &points);
    let mut out = Vec::new();
    for &d in &depths {
        stable.update_stable(KEY, d, &points, &mut out);
    }
    assert_eq!(out.iter().map(|f| (f.edge, f.depth)).collect::<Vec<_>>(), expected);
}

fn hold(depth: u8, hysteresis: u8, hold_ms: Ms, binding: u32) -> Point {
    Point { edge: Edge::Hold, depth, hysteresis, hold_ms, binding }
}

fn hold_fires(e: &mut AnalogEngine, now: Ms, points: &[Point]) -> Vec<u8> {
    let mut out = Vec::new();
    e.hold_tick(KEY, now, points, &mut out);
    out.iter().map(|f| f.depth).collect()
}

#[test]
fn hold_fires_after_dwell_once_per_press() {
    let mut e = AnalogEngine::default();
    let points = [hold(90, 5, 150, 0)];
    e.hold_sample(KEY, 100, 1000, &points);
    assert_eq!(e.hold_deadline(KEY, &points), Some(1150));
    assert!(hold_fires(&mut e, 1149, &points).is_empty());
    assert_eq!(hold_fires(&mut e, 1150, &points), vec![90]);
    assert!(hold_fires(&mut e, 1300, &points).is_empty());
    // Still deep: samples after the fire do not re-arm it.
    e.hold_sample(KEY, 100, 1400, &points);
    assert_eq!(e.hold_deadline(KEY, &points), None);
    // Release re-arms for the next press.
    e.hold_sample(KEY, 0, 1500, &points);
    e.hold_sample(KEY, 95, 1600, &points);
    assert_eq!(hold_fires(&mut e, 1750, &points), vec![90]);
}

#[test]
fn hold_dwell_restarts_only_below_hysteresis_floor() {
    let mut e = AnalogEngine::default();
    let points = [hold(90, 5, 150, 0)];
    e.hold_sample(KEY, 95, 0, &points);
    e.hold_sample(KEY, 86, 100, &points);
    assert_eq!(hold_fires(&mut e, 150, &points), vec![90]);

    let mut e = AnalogEngine::default();
    e.hold_sample(KEY, 95, 0, &points);
    e.hold_sample(KEY, 84, 100, &points);
    assert_eq!(e.hold_deadline(KEY, &points), None);
    e.hold_sample(KEY, 92, 120, &points);
    assert!(hold_fires(&mut e, 150, &points).is_empty());
    assert_eq!(hold_fires(&mut e, 270, &points), vec![90]);
}

#[test]
fn hold_never_fires_after_release_or_device_removal() {
    let mut e = AnalogEngine::default();
    let points = [hold(90, 5, 150, 0)];
    e.hold_sample(KEY, 100, 0, &points);
    assert!(e.hold_release(KEY));
    assert!(hold_fires(&mut e, 500, &points).is_empty());
    e.hold_sample(KEY, 100, 600, &points);
    e.forget_device(KEY.device);
    assert!(hold_fires(&mut e, 900, &points).is_empty());
}

#[test]
fn deepest_dwelling_hold_wins_and_shallower_waits() {
    let mut e = AnalogEngine::default();
    let points = [hold(60, 5, 150, 1), hold(95, 5, 150, 2)];
    e.hold_sample(KEY, 70, 0, &points);
    e.hold_sample(KEY, 100, 100, &points);
    // The shallow dwell is complete at 150 but the deeper one is dwelling.
    assert!(hold_fires(&mut e, 150, &points).is_empty());
    assert_eq!(e.hold_deadline(KEY, &points), Some(250));
    assert_eq!(hold_fires(&mut e, 250, &points), vec![95]);
    assert!(hold_fires(&mut e, 400, &points).is_empty());

    // Only the shallow point reached: it fires on its own.
    let mut e = AnalogEngine::default();
    e.hold_sample(KEY, 70, 0, &points);
    assert_eq!(hold_fires(&mut e, 150, &points), vec![60]);
}

#[test]
fn point_change_keeps_fired_latch_but_restarts_dwell() {
    let mut e = AnalogEngine::default();
    let points = [hold(90, 5, 150, 0)];
    e.hold_sample(KEY, 100, 0, &points);
    assert_eq!(hold_fires(&mut e, 150, &points), vec![90]);
    e.reset_points();
    e.hold_sample(KEY, 100, 200, &points);
    assert_eq!(e.hold_deadline(KEY, &points), None);
}

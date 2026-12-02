use super::*;

const KEY: KeyId = KeyId { device: 1, code: 2 };

fn press(depth: u8, hysteresis: u8, binding: u32) -> Point {
    Point { edge: Edge::Press, depth, hysteresis, binding }
}

fn release(depth: u8, hysteresis: u8, binding: u32) -> Point {
    Point { edge: Edge::Release, depth, hysteresis, binding }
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

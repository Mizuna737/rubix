use super::*;

const D: f32 = 1500.0;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

#[test]
fn unproject_inverts_project() {
    for theta in [-1.2_f32, -0.5, 0.0, 0.4, 1.1] {
        for pivot in [0.0_f32, -300.0, 300.0] {
            for (u, v) in [(-250.0, -120.0), (0.0, 80.0), (210.0, 140.0)] {
                let (sx, sy) = project(u, v, theta, pivot, D).unwrap();
                let (bu, bv) = unproject(sx, sy, theta, pivot, D).unwrap();
                assert!(close(bu, u) && close(bv, v), "theta {theta} pivot {pivot}: ({u},{v}) -> ({bu},{bv})");
            }
        }
    }
}

#[test]
fn at_zero_angle_the_projection_is_the_identity() {
    assert_eq!(project(120.0, -40.0, 0.0, 0.0, D), Some((120.0, -40.0)));
    let (u, v) = unproject(120.0, -40.0, 0.0, 0.0, D).unwrap();
    assert!(close(u, 120.0) && close(v, -40.0));
}

#[test]
fn edge_on_collapses_to_a_line_and_misses_every_pixel_off_it() {
    let theta = FRAC_PI_2;
    let bounds = projected_bounds([-400.0, -300.0, 400.0, 300.0], theta, 0.0, D).unwrap();
    assert!(bounds[2] - bounds[0] < 1.0, "width {}", bounds[2] - bounds[0]);
    // A pixel a few px off the line maps to a plane point far outside the window.
    let hit = unproject(5.0, 0.0, theta, 0.0, D);
    assert!(hit.is_none_or(|(u, _)| u.abs() > 400.0));
}

#[test]
fn the_far_edge_shrinks_and_the_near_edge_grows() {
    // Positive theta pushes the right edge away from the camera.
    let (far_x, far_y) = project(400.0, 100.0, 0.6, 0.0, D).unwrap();
    let (near_x, near_y) = project(-400.0, 100.0, 0.6, 0.0, D).unwrap();
    assert!(far_y < 100.0 && near_y > 100.0);
    assert!(far_x < 400.0 && near_x.abs() > 400.0 * 0.6_f32.cos() * 0.99);
}

#[test]
fn a_ray_behind_the_camera_misses() {
    // The camera is at z = -D; a corner pushed to z <= -D has no projection.
    assert_eq!(project(2000.0, 0.0, -FRAC_PI_2, 0.0, 1000.0), None);
}

#[test]
fn camera_distance_never_drops_below_the_floor() {
    assert_eq!(camera_distance(0.1, 1000.0), 1500.0);
    assert_eq!(camera_distance(2.5, 1000.0), 2500.0);
    assert_eq!(camera_distance(100.0, 1000.0), 20000.0);
}

#[test]
fn direction_follows_walk_order() {
    let order = [4, 7, 9];
    assert_eq!(switch_direction(&order, 4, 7), 1.0);
    assert_eq!(switch_direction(&order, 9, 4), -1.0);
    assert_eq!(switch_direction(&order, 7, 4), -1.0);
}

fn anim(style: StackSwitch, now: Instant) -> StackAnim {
    StackAnim::new(style, 1, 2, 1.0, now, Duration::from_millis(400))
}

#[test]
fn flip_shows_a_turning_away_then_b_turning_in() {
    let a = anim(StackSwitch::Flip, Instant::now());
    let first = a.faces(0.5);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].face, Face::A);
    assert!(first[0].theta > 0.0 && first[0].theta < FRAC_PI_2);
    let second = a.faces(1.5);
    assert_eq!(second[0].face, Face::B);
    assert!(second[0].theta < 0.0, "B arrives from the other side");
    assert!(close(a.faces(0.0)[0].theta, 0.0) && close(a.faces(2.0)[0].theta, 0.0));
}

#[test]
fn opposite_directions_turn_opposite_ways() {
    let now = Instant::now();
    let mut back = anim(StackSwitch::Flip, now);
    back.dir = -1.0;
    assert!(anim(StackSwitch::Flip, now).faces(0.5)[0].theta > 0.0);
    assert!(back.faces(0.5)[0].theta < 0.0);
}

#[test]
fn swing_keeps_b_flat_behind_the_door_and_the_hinge_follows_direction() {
    let now = Instant::now();
    let fwd = anim(StackSwitch::Swing, now).faces(0.5);
    assert_eq!((fwd[0].face, fwd[0].theta), (Face::B, 0.0));
    assert_eq!(fwd[1].face, Face::A);
    assert_eq!(fwd[1].pivot, -1.0);
    let mut back = anim(StackSwitch::Swing, now);
    back.dir = -1.0;
    assert_eq!(back.faces(0.5)[1].pivot, 1.0);
    assert_eq!(anim(StackSwitch::Swing, now).faces(1.0).len(), 1);
}

#[test]
fn an_animation_runs_x0_to_x1_and_lands_on_b() {
    let t0 = Instant::now();
    let a = anim(StackSwitch::Flip, t0);
    assert_eq!(a.x_at(t0, Easing::Linear), 0.0);
    assert!(close(a.x_at(t0 + Duration::from_millis(200), Easing::Linear), 1.0));
    assert!(a.finished(t0 + Duration::from_millis(400)));
    assert_eq!(a.target(), 2);
}

#[test]
fn retargeting_a_new_window_mid_flip_keeps_the_turn_continuous() {
    let t0 = Instant::now();
    let mut a = anim(StackSwitch::Flip, t0);
    let mid = t0 + Duration::from_millis(100);
    let before = a.x_at(mid, Easing::Linear);
    a.retarget(3, mid, Easing::Linear, Duration::from_millis(400));
    assert!(close(a.x_at(mid, Easing::Linear), before));
    // A was still showing, so the incoming face was swapped for the new target.
    assert_eq!((a.a, a.b, a.target()), (1, 3, 3));
    assert!(a.x1 > a.x0);
}

#[test]
fn retargeting_after_the_halfway_point_replaces_the_face_that_is_leaving() {
    let t0 = Instant::now();
    let mut a = anim(StackSwitch::Flip, t0);
    let mid = t0 + Duration::from_millis(300);
    let before = a.x_at(mid, Easing::Linear);
    a.retarget(3, mid, Easing::Linear, Duration::from_millis(400));
    assert!(close(a.x_at(mid, Easing::Linear), before));
    // B was showing; the turn heads back toward the other side, now showing 3.
    assert_eq!((a.a, a.b, a.target()), (3, 2, 3));
    assert!(a.x1 < a.x0);
}

#[test]
fn retargeting_to_the_old_window_turns_back() {
    let t0 = Instant::now();
    let mut a = anim(StackSwitch::Flip, t0);
    let mid = t0 + Duration::from_millis(100);
    a.retarget(1, mid, Easing::Linear, Duration::from_millis(400));
    assert_eq!(a.target(), 1);
    assert!(a.x1 == 0.0 && a.x0 > 0.0);
    assert!(a.duration < Duration::from_millis(400));
}

#[test]
fn retargeting_never_stacks_a_second_animation() {
    let t0 = Instant::now();
    let mut a = anim(StackSwitch::Swing, t0);
    a.retarget(3, t0 + Duration::from_millis(50), Easing::EaseOut, Duration::from_millis(400));
    a.retarget(4, t0 + Duration::from_millis(80), Easing::EaseOut, Duration::from_millis(400));
    assert_eq!(a.target(), 4);
}

#[test]
fn easings_are_pinned_at_both_ends_and_clamp() {
    for e in [Easing::Linear, Easing::EaseOut, Easing::EaseInOut] {
        assert_eq!(ease(e, 0.0), 0.0);
        assert!(close(ease(e, 1.0), 1.0));
        assert!(close(ease(e, 2.0), 1.0) && ease(e, -1.0) == 0.0);
    }
}

#[test]
fn dim_is_zero_flat_and_full_edge_on() {
    assert_eq!(dim_factor(0.0, 0.5), 1.0);
    assert!(close(dim_factor(FRAC_PI_2, 0.5), 0.5));
    assert_eq!(dim_factor(1.0, 0.0), 1.0);
}

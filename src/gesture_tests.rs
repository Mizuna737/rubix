use super::*;

const A: KeyId = KeyId { device: 1, code: 100 };
const B: KeyId = KeyId { device: 1, code: 101 };

fn cfg() -> KeyCfg {
    KeyCfg { modifier: None, also: None, tap: None, long_tap: None, double_tap: None, long_tap_ms: 250, double_tap_ms: 200, axis: false }
}

fn down(e: &mut GestureEngine, now: Ms, key: KeyId, c: KeyCfg) -> Vec<Fire> {
    let mut out = Vec::new();
    e.other_input(now, Some(key), &mut out);
    e.key_down(now, key, c, &mut out);
    out
}

fn up(e: &mut GestureEngine, now: Ms, key: KeyId) -> Vec<Fire> {
    let mut out = Vec::new();
    e.key_up(now, key, &mut out);
    out
}

fn fire(key: KeyId, gesture: Gesture, binding: u32) -> Fire {
    Fire { key, gesture, binding, peak: None }
}

fn tick(e: &mut GestureEngine, now: Ms) -> Vec<Fire> {
    let mut out = Vec::new();
    e.tick(now, &mut out);
    out
}

#[test]
fn tap_fires_on_release_with_no_delay() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), long_tap: Some(2), ..cfg() };
    assert!(down(&mut e, 0, A, c).is_empty());
    assert_eq!(up(&mut e, 100, A), vec![fire(A, Gesture::Tap, 1)]);
    assert_eq!(e.next_deadline(), None);
}

#[test]
fn long_tap_fires_on_release_after_the_threshold() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), long_tap: Some(2), ..cfg() };
    down(&mut e, 0, A, c);
    assert_eq!(up(&mut e, 250, A), vec![fire(A, Gesture::LongTap, 2)]);
}

#[test]
fn a_long_press_with_no_long_tap_binding_is_a_tap() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..cfg() });
    assert_eq!(up(&mut e, 900, A), vec![fire(A, Gesture::Tap, 1)]);
}

#[test]
fn a_long_press_with_a_long_tap_binding_is_not_also_a_tap() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), long_tap: Some(2), ..cfg() });
    assert_eq!(up(&mut e, 900, A), vec![fire(A, Gesture::LongTap, 2)]);
}

#[test]
fn a_long_press_with_no_long_tap_still_waits_when_double_tap_is_bound() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() });
    assert!(up(&mut e, 900, A).is_empty());
    assert_eq!(tick(&mut e, 1100), vec![fire(A, Gesture::Tap, 1)]);
}

#[test]
fn tap_waits_out_the_window_only_when_double_tap_is_bound() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    assert!(up(&mut e, 50, A).is_empty());
    assert_eq!(e.next_deadline(), Some(250));
    assert!(tick(&mut e, 249).is_empty());
    assert_eq!(tick(&mut e, 250), vec![fire(A, Gesture::Tap, 1)]);
    assert_eq!(e.next_deadline(), None);
}

#[test]
fn two_taps_inside_the_window_are_a_double_tap_and_no_tap() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    assert!(down(&mut e, 150, A, c).is_empty());
    assert_eq!(up(&mut e, 200, A), vec![fire(A, Gesture::DoubleTap, 3)]);
    assert!(tick(&mut e, 1000).is_empty());
}

#[test]
fn second_tap_after_the_window_is_a_fresh_tap() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    let late = down(&mut e, 400, A, c);
    assert_eq!(late, vec![fire(A, Gesture::Tap, 1)]);
    assert!(up(&mut e, 450, A).is_empty());
    assert_eq!(tick(&mut e, 650), vec![fire(A, Gesture::Tap, 1)]);
}

#[test]
fn second_press_held_past_the_window_flushes_the_first_tap() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), long_tap: Some(2), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    down(&mut e, 100, A, c);
    assert_eq!(e.next_deadline(), Some(250));
    assert_eq!(tick(&mut e, 250), vec![fire(A, Gesture::Tap, 1)]);
    assert_eq!(up(&mut e, 400, A), vec![fire(A, Gesture::LongTap, 2)]);
}

#[test]
fn other_input_settles_a_waiting_tap_before_it_proceeds() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    assert_eq!(down(&mut e, 100, B, cfg()), vec![fire(A, Gesture::Tap, 1)]);
    assert_eq!(e.next_deadline(), None);
}

#[test]
fn other_input_makes_a_modifier_key_a_hold() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { modifier: Some(2), tap: Some(1), ..cfg() };
    down(&mut e, 0, A, c);
    assert_eq!(e.active_mask(), 0);
    let mut out = Vec::new();
    e.other_input(40, None, &mut out);
    assert!(out.is_empty());
    assert_eq!(e.active_mask(), 1 << 2);
    assert!(up(&mut e, 80, A).is_empty(), "a hold is not also a tap");
    assert_eq!(e.active_mask(), 0);
}

#[test]
fn a_key_press_activates_the_hold_before_its_own_lookup() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(0), ..cfg() });
    let mut out = Vec::new();
    e.other_input(10, Some(B), &mut out);
    assert_eq!(e.active_mask(), 1);
}

#[test]
fn holds_combine() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(0), ..cfg() });
    down(&mut e, 10, B, KeyCfg { modifier: Some(1), ..cfg() });
    assert_eq!(e.active_mask(), 1);
    let mut out = Vec::new();
    e.other_input(20, None, &mut out);
    assert_eq!(e.active_mask(), 0b11);
    up(&mut e, 30, A);
    assert_eq!(e.active_mask(), 0b10);
}

#[test]
fn other_input_spends_a_key_without_a_modifier_role() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..cfg() });
    let mut out = Vec::new();
    e.other_input(10, None, &mut out);
    assert!(up(&mut e, 20, A).is_empty());
    assert_eq!(e.active_mask(), 0);
}

#[test]
fn a_hold_flushes_the_first_tap_of_a_double_tap_attempt() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { modifier: Some(0), tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    down(&mut e, 100, A, c);
    let mut out = Vec::new();
    e.other_input(120, None, &mut out);
    assert_eq!(out, vec![fire(A, Gesture::Tap, 1)]);
    assert_eq!(e.active_mask(), 1);
}

#[test]
fn reset_mid_gesture_fires_nothing_and_releases_holds() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { modifier: Some(0), tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    down(&mut e, 60, B, c);
    let mut out = Vec::new();
    e.other_input(70, None, &mut out);
    assert_eq!(e.active_mask(), 1);
    out.clear();
    e.reset();
    assert_eq!(e.active_mask(), 0);
    assert_eq!(e.next_deadline(), None);
    assert!(tick(&mut e, 10_000).is_empty());
    assert!(out.is_empty());
}

#[test]
fn a_key_held_across_reset_is_still_consumed_on_release_but_fires_nothing() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..cfg() });
    e.reset();
    let mut out = Vec::new();
    assert!(e.key_up(50, A, &mut out));
    assert!(out.is_empty());
    assert!(e.is_idle());
}

#[test]
fn releasing_an_unknown_key_is_not_consumed() {
    let mut e = GestureEngine::default();
    let mut out = Vec::new();
    assert!(!e.key_up(0, A, &mut out));
}

#[test]
fn another_keys_tap_settles_a_waiting_tap_first() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    up(&mut e, 50, A);
    down(&mut e, 100, B, KeyCfg { tap: Some(9), ..cfg() });
    assert_eq!(up(&mut e, 120, B), vec![fire(B, Gesture::Tap, 9)]);
}

#[test]
fn forgetting_a_device_drops_its_holds() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(0), ..cfg() });
    let mut out = Vec::new();
    e.other_input(5, None, &mut out);
    e.forget_device(1);
    assert_eq!(e.active_mask(), 0);
    assert!(e.is_idle());
}

#[test]
fn also_is_asserted_once_and_released_with_the_key() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { modifier: Some(0), also: Some(125), ..cfg() };
    down(&mut e, 0, A, c);
    assert_eq!(e.assert_also(Some(B)), vec![125]);
    assert_eq!(e.assert_also(Some(B)), Vec::<u16>::new());
    assert_eq!(e.also_active(), vec![(0, 125)]);
    up(&mut e, 50, A);
    assert_eq!(e.take_also_releases(), vec![125]);
    assert!(e.take_also_releases().is_empty());
    assert!(e.also_active().is_empty());
}

#[test]
fn also_is_not_asserted_for_its_own_key_or_without_one() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(0), also: Some(125), ..cfg() });
    assert!(e.assert_also(Some(A)).is_empty());
    down(&mut e, 5, B, KeyCfg { modifier: Some(1), ..cfg() });
    assert_eq!(e.assert_also(None), vec![125]);
}

#[test]
fn reset_and_device_removal_owe_the_also_release() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(0), also: Some(125), ..cfg() });
    e.assert_also(None);
    e.reset();
    assert_eq!(e.take_also_releases(), vec![125]);
    down(&mut e, 10, A, KeyCfg { modifier: Some(0), also: Some(125), ..cfg() });
    e.assert_also(None);
    e.forget_device(1);
    assert_eq!(e.take_also_releases(), vec![125]);
}

fn analog() -> KeyCfg {
    KeyCfg { axis: true, ..cfg() }
}

fn peak_of(fires: &[Fire]) -> Option<u8> {
    fires.first().and_then(|f| f.peak)
}

#[test]
fn tap_carries_the_deepest_sample_before_release() {
    let mut e = GestureEngine::default();
    e.note_depth(A, 30);
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..analog() });
    e.note_depth(A, 80);
    e.note_depth(A, 55);
    let fires = up(&mut e, 40, A);
    e.note_depth(A, 100);
    assert_eq!(peak_of(&fires), Some(80));
}

#[test]
fn sample_before_the_press_counts_and_stale_peaks_do_not() {
    let mut e = GestureEngine::default();
    e.note_depth(A, 90);
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..analog() });
    assert_eq!(peak_of(&up(&mut e, 10, A)), Some(90));
    e.note_depth(A, 0);
    e.note_depth(A, 20);
    down(&mut e, 100, A, KeyCfg { tap: Some(1), ..analog() });
    assert_eq!(peak_of(&up(&mut e, 110, A)), Some(20));
}

#[test]
fn keys_without_an_axis_have_no_peak() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), ..cfg() });
    e.note_depth(A, 99);
    assert_eq!(peak_of(&up(&mut e, 10, A)), None);
}

#[test]
fn double_tap_peak_is_the_shallower_tap() {
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..analog() };
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, c);
    e.note_depth(A, 90);
    assert!(up(&mut e, 20, A).is_empty());
    e.note_depth(A, 0);
    down(&mut e, 100, A, c);
    e.note_depth(A, 50);
    let fires = up(&mut e, 120, A);
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].gesture, Gesture::DoubleTap);
    assert_eq!(fires[0].peak, Some(50));
}

#[test]
fn delayed_single_tap_keeps_its_own_peak() {
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..analog() };
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, c);
    e.note_depth(A, 75);
    up(&mut e, 20, A);
    e.note_depth(A, 0);
    let fires = tick(&mut e, 300);
    assert_eq!((fires.len(), peak_of(&fires)), (1, Some(75)));
}

#[test]
fn long_tap_peak_covers_the_whole_hold() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { tap: Some(1), long_tap: Some(2), ..analog() });
    e.note_depth(A, 95);
    e.note_depth(A, 40);
    let fires = up(&mut e, 400, A);
    assert_eq!((fires[0].gesture, fires[0].peak), (Gesture::LongTap, Some(95)));
}

#[test]
fn cancelled_press_fires_no_gesture_on_release() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), long_tap: Some(2), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    e.cancel_press(A);
    assert!(up(&mut e, 400, A).is_empty());
    assert_eq!(e.next_deadline(), None);
    // The next press is a normal one again.
    down(&mut e, 1000, A, KeyCfg { tap: Some(1), ..cfg() });
    assert_eq!(up(&mut e, 1050, A), vec![fire(A, Gesture::Tap, 1)]);
}

#[test]
fn cancelled_press_settles_a_waiting_first_tap_as_a_tap() {
    let mut e = GestureEngine::default();
    let c = KeyCfg { tap: Some(1), double_tap: Some(3), ..cfg() };
    down(&mut e, 0, A, c);
    assert!(up(&mut e, 50, A).is_empty());
    down(&mut e, 100, A, c);
    e.cancel_press(A);
    assert!(up(&mut e, 150, A).is_empty());
    assert_eq!(tick(&mut e, 250), vec![fire(A, Gesture::Tap, 1)]);
}

#[test]
fn cancelled_modifier_key_stays_a_modifier() {
    let mut e = GestureEngine::default();
    down(&mut e, 0, A, KeyCfg { modifier: Some(2), tap: Some(1), ..cfg() });
    e.cancel_press(A);
    assert_eq!(e.active_mask(), 1 << 2);
    assert!(up(&mut e, 50, A).is_empty());
}

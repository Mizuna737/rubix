use super::*;

const A: KeyId = KeyId { device: 1, code: 30 };
const S: KeyId = KeyId { device: 1, code: 31 };
const X: KeyId = KeyId { device: 1, code: 45 };
const Q: KeyId = KeyId { device: 1, code: 16 };
const SHIFT: u16 = 42;
const CTRL: u16 = 29;

fn home() -> TypingCfg {
    TypingCfg { kind: TypingKind::HoldTap { hold: SHIFT }, term_ms: 150, streak_ms: 100, dwell_ms: 0 }
}

fn long() -> TypingCfg {
    TypingCfg { kind: TypingKind::Long { alt: EmitKey { mods: vec![CTRL], code: 45 } }, term_ms: 200, streak_ms: 150, dwell_ms: 0 }
}

/// Test rig: numbers events with tokens so they read as scripts.
struct Rig {
    e: TypingEngine,
    next: u64,
}

impl Rig {
    fn new() -> Rig {
        Rig { e: TypingEngine::default(), next: 1 }
    }

    fn press(&mut self, now: Ms, key: KeyId, cfg: Option<TypingCfg>) -> (u64, Verdict, Vec<Action>) {
        self.edge(now, key, true, cfg)
    }

    fn release(&mut self, now: Ms, key: KeyId) -> (u64, Verdict, Vec<Action>) {
        self.edge(now, key, false, None)
    }

    fn edge(&mut self, now: Ms, key: KeyId, pressed: bool, cfg: Option<TypingCfg>) -> (u64, Verdict, Vec<Action>) {
        let token = self.next;
        self.next += 1;
        let mut out = Vec::new();
        let v = self.e.key(now, key, pressed, cfg, token, &mut out);
        (token, v, out)
    }

    fn tick(&mut self, now: Ms) -> Vec<Action> {
        let mut out = Vec::new();
        self.e.tick(now, &mut out);
        out
    }
}

use Action::{Alt, Deliver};
const fn key(code: u16, pressed: bool) -> Action {
    Action::Key { code, pressed }
}

#[test]
fn quick_tap_is_press_then_release_at_release() {
    let mut r = Rig::new();
    let (p, v, out) = r.press(0, A, Some(home()));
    assert_eq!((v, out), (Verdict::Consume, vec![]));
    let (rel, v, out) = r.release(80, A);
    assert_eq!(v, Verdict::Consume);
    assert_eq!(out, vec![Deliver(p), Deliver(rel)]);
    assert!(r.e.is_idle());
}

#[test]
fn held_past_term_is_the_modifier_until_release() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    assert_eq!(r.e.next_deadline(), Some(150));
    assert_eq!(r.tick(149), vec![]);
    assert_eq!(r.tick(150), vec![key(SHIFT, true)]);
    let (_, v, out) = r.release(400, A);
    assert_eq!((v, out), (Verdict::Consume, vec![key(SHIFT, false)]));
    assert!(r.e.is_idle());
}

#[test]
fn permissive_hold_modifier_lands_before_the_other_key() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    let (b, v, out) = r.press(40, Q, None);
    assert_eq!((v, out), (Verdict::Consume, vec![]));
    let (brel, v, out) = r.release(70, Q);
    assert_eq!(v, Verdict::Consume);
    assert_eq!(out, vec![key(SHIFT, true), Deliver(b), Deliver(brel)]);
    let (_, _, out) = r.release(90, A);
    assert_eq!(out, vec![key(SHIFT, false)]);
    assert!(r.e.is_idle());
}

#[test]
fn quick_roll_types_two_taps_in_order() {
    let mut r = Rig::new();
    let (a, ..) = r.press(0, A, Some(home()));
    let (b, ..) = r.press(40, Q, None);
    let (arel, v, out) = r.release(80, A);
    assert_eq!(v, Verdict::Consume);
    assert_eq!(out, vec![Deliver(a), Deliver(b), Deliver(arel)]);
    // The second key's release is plain: it was delivered above.
    let (_, v, out) = r.release(100, Q);
    assert_eq!((v, out), (Verdict::Pass, vec![]));
}

#[test]
fn streak_bypass_presses_at_once_and_repeats() {
    let mut r = Rig::new();
    let (_, v, _) = r.press(0, Q, None);
    assert_eq!(v, Verdict::Pass);
    let (_, v, out) = r.press(60, A, Some(home()));
    assert_eq!((v, out), (Verdict::Pass, vec![]));
    // Held for a long time: nothing pending, no timer, release passes through.
    assert_eq!(r.e.next_deadline(), None);
    assert_eq!(r.tick(5000), vec![]);
    let (_, v, out) = r.release(5000, A);
    assert_eq!((v, out), (Verdict::Pass, vec![]));
}

#[test]
fn streak_window_is_exclusive_of_its_edge() {
    let mut r = Rig::new();
    r.press(0, Q, None);
    let (_, v, _) = r.press(100, A, Some(home()));
    assert_eq!(v, Verdict::Consume);
}

#[test]
fn queued_typing_key_in_a_streak_is_plain_after_the_decision() {
    // a down (undecided), s down 40ms later: s is within the streak window of a.
    let mut r = Rig::new();
    let (a, ..) = r.press(0, A, Some(home()));
    let (s, v, _) = r.press(40, S, Some(home()));
    assert_eq!(v, Verdict::Consume);
    let (arel, _, out) = r.release(80, A);
    assert_eq!(out, vec![Deliver(a), Deliver(s), Deliver(arel)]);
    assert!(!r.e.is_idle() || r.e.next_deadline().is_none());
}

fn home_ctrl() -> TypingCfg {
    TypingCfg { kind: TypingKind::HoldTap { hold: CTRL }, term_ms: 150, streak_ms: 100, dwell_ms: 0 }
}

#[test]
fn second_hold_tap_key_resolves_on_its_own_term_after_the_first() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    r.press(110, S, Some(home_ctrl()));
    assert_eq!(r.tick(150), vec![key(SHIFT, true)]);
    assert_eq!(r.e.next_deadline(), Some(110 + 150));
    assert_eq!(r.tick(260), vec![key(CTRL, true)]);
}

#[test]
fn a_pair_buffered_behind_two_undecided_keys_holds_both() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    r.press(110, S, Some(home_ctrl()));
    let (q, ..) = r.press(120, Q, None);
    let (qrel, _, out) = r.release(130, Q);
    assert_eq!(out, vec![key(SHIFT, true), key(CTRL, true), Deliver(q), Deliver(qrel)]);
}

#[test]
fn long_key_tap_delivers_at_release() {
    let mut r = Rig::new();
    let (p, v, out) = r.press(0, X, Some(long()));
    assert_eq!((v, out), (Verdict::Consume, vec![]));
    let (rel, _, out) = r.release(120, X);
    assert_eq!(out, vec![Deliver(p), Deliver(rel)]);
}

#[test]
fn long_key_held_past_term_sends_the_alternate_once() {
    let mut r = Rig::new();
    r.press(0, X, Some(long()));
    assert_eq!(r.tick(200), vec![Alt(EmitKey { mods: vec![CTRL], code: 45 }, 1)]);
    assert_eq!(r.tick(900), vec![]);
    let (_, v, out) = r.release(1000, X);
    assert_eq!((v, out), (Verdict::Consume, vec![]));
    assert!(r.e.is_idle());
}

#[test]
fn long_key_with_a_second_key_down_is_a_plain_tap_in_order() {
    let mut r = Rig::new();
    let (x, ..) = r.press(0, X, Some(long()));
    let (q, v, out) = r.press(50, Q, None);
    assert_eq!(v, Verdict::Consume);
    assert_eq!(out, vec![Deliver(x), Deliver(q)]);
    let (_, v, _) = r.release(90, X);
    assert_eq!(v, Verdict::Pass);
}

#[test]
fn long_key_in_a_streak_repeats_like_a_plain_key() {
    let mut r = Rig::new();
    r.press(0, Q, None);
    let (_, v, _) = r.press(120, X, Some(long()));
    assert_eq!(v, Verdict::Pass);
    assert_eq!(r.tick(2000), vec![]);
}

#[test]
fn long_key_late_timer_still_orders_by_timestamp() {
    // Released at 250 but the timer was late: the term (200) came first.
    let mut r = Rig::new();
    r.press(0, X, Some(long()));
    let (_, _, out) = r.release(250, X);
    assert_eq!(out, vec![Alt(EmitKey { mods: vec![CTRL], code: 45 }, 1)]);
}

#[test]
fn hold_tap_released_late_with_no_timer_is_still_a_hold() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    let (_, _, out) = r.release(300, A);
    assert_eq!(out, vec![key(SHIFT, true), key(SHIFT, false)]);
}

#[test]
fn release_of_an_older_key_passes_while_a_key_is_undecided() {
    let mut r = Rig::new();
    r.press(0, Q, None);
    r.press(200, A, Some(home()));
    let (_, v, out) = r.release(210, Q);
    assert_eq!((v, out), (Verdict::Pass, vec![]));
}

#[test]
fn pointer_input_holds_a_hold_tap_and_taps_a_long_key() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    let mut out = Vec::new();
    r.e.pointer_input(30, &mut out);
    assert_eq!(out, vec![key(SHIFT, true)]);
    r.release(60, A);

    let mut r = Rig::new();
    let (x, ..) = r.press(0, X, Some(long()));
    let mut out = Vec::new();
    r.e.pointer_input(30, &mut out);
    assert_eq!(out, vec![Deliver(x)]);
}

#[test]
fn reset_taps_the_undecided_key_flushes_the_buffer_and_frees_modifiers() {
    let mut r = Rig::new();
    let (a, ..) = r.press(0, A, Some(home()));
    let (q, ..) = r.press(30, Q, None);
    let mut out = Vec::new();
    r.e.reset(&mut out);
    assert_eq!(out, vec![Deliver(a), Deliver(q)]);
    assert_eq!(r.e.next_deadline(), None);

    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    r.tick(150);
    let mut out = Vec::new();
    r.e.reset(&mut out);
    assert_eq!(out, vec![key(SHIFT, false)]);
    // The key is still down: its release is swallowed, not a second release.
    let (_, v, out) = r.release(500, A);
    assert_eq!((v, out), (Verdict::Consume, vec![]));
    assert!(r.e.is_idle());
}

#[test]
fn forgetting_a_device_releases_its_modifier_and_drops_its_buffer() {
    let mut r = Rig::new();
    r.press(0, A, Some(home()));
    r.tick(150);
    let mut out = Vec::new();
    r.e.forget_device(160, 1, &mut out);
    assert_eq!(out, vec![key(SHIFT, false)]);
    assert!(r.e.is_idle());
}

#[test]
fn key_with_no_typing_config_is_never_delayed() {
    let mut r = Rig::new();
    let (_, v, out) = r.press(0, Q, None);
    assert_eq!((v, out), (Verdict::Pass, vec![]));
    let (_, v, out) = r.release(10, Q);
    assert_eq!((v, out), (Verdict::Pass, vec![]));
    assert!(r.e.is_idle());
}

fn dwell(ms: Ms) -> TypingCfg {
    TypingCfg { dwell_ms: ms, ..home() }
}

#[test]
fn dwell_zero_is_plain_permissive_hold() {
    let mut r = Rig::new();
    r.press(0, A, Some(dwell(0)));
    let (b, ..) = r.press(5, Q, None);
    let (brel, _, out) = r.release(10, Q);
    assert_eq!(out, vec![key(SHIFT, true), Deliver(b), Deliver(brel)]);
}

#[test]
fn overlap_under_dwell_rolls_and_types_both() {
    let mut r = Rig::new();
    let (a, ..) = r.press(0, A, Some(dwell(60)));
    let (b, ..) = r.press(20, Q, None);
    let (brel, _, out) = r.release(40, Q);
    assert_eq!(out, vec![]);
    let (arel, _, out) = r.release(80, A);
    assert_eq!(out, vec![Deliver(a), Deliver(b), Deliver(brel), Deliver(arel)]);
}

#[test]
fn overlap_past_dwell_is_a_hold() {
    let mut r = Rig::new();
    r.press(0, A, Some(dwell(60)));
    let (b, ..) = r.press(30, Q, None);
    let (brel, _, out) = r.release(70, Q);
    assert_eq!(out, vec![key(SHIFT, true), Deliver(b), Deliver(brel)]);
}

#[test]
fn a_later_qualifying_release_still_holds_after_an_early_one_did_not() {
    let mut r = Rig::new();
    r.press(0, A, Some(dwell(60)));
    let (b, ..) = r.press(10, Q, None);
    let (brel, _, out) = r.release(30, Q);
    assert_eq!(out, vec![]);
    let (c, ..) = r.press(50, S, None);
    let (crel, _, out) = r.release(90, S);
    assert_eq!(out, vec![key(SHIFT, true), Deliver(b), Deliver(brel), Deliver(c), Deliver(crel)]);
}

#[test]
fn dwell_at_or_above_the_term_never_permissive_holds() {
    let mut r = Rig::new();
    r.press(0, A, Some(dwell(150)));
    let (b, ..) = r.press(20, Q, None);
    let (brel, _, out) = r.release(60, Q);
    assert_eq!(out, vec![]);
    assert_eq!(r.tick(150), vec![key(SHIFT, true), Deliver(b), Deliver(brel)]);
}

#[test]
fn dwell_is_per_key() {
    let mut r = Rig::new();
    r.press(0, A, Some(dwell(60)));
    r.press(20, Q, None);
    assert_eq!(r.release(40, Q).2, vec![]);
    let mut r2 = Rig::new();
    r2.press(0, A, Some(dwell(10)));
    r2.press(20, Q, None);
    assert_eq!(r2.release(40, Q).2[0], key(SHIFT, true));
}

#[test]
fn alt_carries_the_long_keys_device() {
    let mut r = Rig::new();
    let other = KeyId { device: 7, code: 45 };
    r.press(0, other, Some(long()));
    assert_eq!(r.tick(200), vec![Alt(EmitKey { mods: vec![CTRL], code: 45 }, 7)]);
}

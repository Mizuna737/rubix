use super::*;

fn ids<'a>(it: impl Iterator<Item = &'a FocusEntry>) -> Vec<u32> {
    it.map(|e| e.id).collect()
}

#[test]
fn regaining_focus_moves_a_window_to_the_front_once() {
    let t = Instant::now();
    let mut h = FocusHistory::default();
    h.record(1, t);
    h.record(2, t);
    h.record(1, t);
    h.record(1, t);
    assert_eq!(ids(h.recent()), [1, 2]);
}

#[test]
fn removed_windows_leave_the_history() {
    let t = Instant::now();
    let mut h = FocusHistory::default();
    h.record(1, t);
    h.record(2, t);
    h.remove(1);
    assert_eq!(ids(h.recent()), [2]);
}

#[test]
fn settled_skips_windows_passed_through_quickly() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut h = FocusHistory::default();
    h.record(1, t);
    h.record(2, t + ms(1000)); // 1 held 1000ms
    h.record(3, t + ms(1050)); // 2 held 50ms: passed through
    assert_eq!(ids(h.settled(ms(300))), [3, 1]);
    assert_eq!(ids(h.recent()), [3, 2, 1]);
}

use super::*;

// Locks are numbered; `alive` and `killed` are the sets passed in.
fn book() -> LockBook<u32> {
    LockBook::default()
}

#[test]
fn first_lock_locks_and_a_second_live_one_is_refused() {
    let mut b = book();
    assert!(b.request(1, |_| true));
    assert!(b.locked);
    assert!(!b.request(2, |_| true));
    assert_eq!(b.locker(), Some(&1));
}

#[test]
fn an_abandoned_session_stays_locked_until_a_new_locker_unlocks() {
    let mut b = book();
    assert!(b.request(1, |_| true));
    // Locker 1 died: nothing unlocks by itself.
    assert!(b.locked);
    assert!(b.request(2, |&l| l != 1));
    assert_eq!(b.locker(), Some(&2));
    assert!(b.unlock(|&l| l != 1, |_| false));
    assert!(!b.locked);
}

#[test]
fn a_refused_lockers_unlock_is_ignored() {
    let mut b = book();
    b.request(1, |_| true);
    b.request(2, |_| true);
    // smithay kills client 2 for the bad unlock, then calls `unlock`.
    assert!(!b.unlock(|_| true, |&l| l == 2));
    assert!(b.locked);
}

#[test]
fn a_refused_lockers_unlock_is_ignored_after_the_owner_died() {
    let mut b = book();
    b.request(1, |_| true);
    b.request(2, |_| true);
    assert!(!b.unlock(|&l| l != 1, |&l| l == 2));
    assert!(b.locked);
}

#[test]
fn a_cleaned_up_refused_client_does_not_block_the_real_unlock() {
    let mut b = book();
    b.request(1, |_| true);
    b.request(2, |_| true);
    // Client 2 is long gone (not alive), though its killed flag stays set.
    assert!(b.unlock(|&l| l != 2, |&l| l == 2));
}

#[test]
fn unlock_while_unlocked_does_nothing() {
    let mut b = book();
    assert!(!b.unlock(|_| true, |_| false));
}

#[test]
fn respawn_backoff_doubles_to_the_cap_and_resets_after_a_stable_run() {
    use std::time::Duration;
    let mut b = RespawnBackoff::new();
    let quick = Duration::from_secs(1);
    let waits: Vec<_> = (0..6).map(|_| b.delay_after(quick).as_millis()).collect();
    assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 8000]);
    // 29s is not enough to count as stable; 30s is.
    assert_eq!(b.delay_after(Duration::from_secs(29)).as_millis(), 8000);
    assert_eq!(b.delay_after(Duration::from_secs(30)).as_millis(), 500);
    assert_eq!(b.delay_after(quick).as_millis(), 1000);
}

#[test]
fn start_locked_book_is_locked_without_a_locker_and_a_client_can_take_it() {
    let mut b = book();
    b.start_locked();
    assert!(b.locked && b.locker().is_none());
    assert!(b.request(1, |_| true));
    assert!(b.unlock(|_| true, |_| false));
}

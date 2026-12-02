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

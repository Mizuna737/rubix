use super::*;

#[test]
fn release_follows_the_press_not_the_fresh_decision() {
    let mut fates = KeyFates::default();
    fates.press((1, 30), true);
    assert!(fates.release((1, 30), false), "press was consumed, so the release is, even if nothing matches now");
    fates.press((1, 30), false);
    assert!(!fates.release((1, 30), true), "press reached the client, so the release must too");
}

#[test]
fn a_release_without_a_press_uses_the_fresh_decision_and_fates_are_per_key() {
    let mut fates = KeyFates::default();
    assert!(fates.release((1, 30), true));
    assert!(!fates.release((1, 30), false));
    fates.press((1, 30), true);
    fates.press((2, 30), false);
    assert!(!fates.release((2, 30), true));
    assert!(fates.release((1, 30), false));
    assert!(!fates.release((1, 30), false), "a fate is used once");
}

use super::*;

fn tiers() -> DepthTiers {
    DepthTiers {
        plain: vec![(Gesture::Tap, 1)],
        tiers: vec![
            Tier { gesture: Gesture::Tap, depth: 70, binding: 3 },
            Tier { gesture: Gesture::Tap, depth: 40, binding: 2 },
            Tier { gesture: Gesture::LongTap, depth: 40, binding: 5 },
            Tier { gesture: Gesture::Tap, depth: 40, binding: 9 },
        ],
    }
}

#[test]
fn highest_depth_not_above_peak_wins() {
    let t = tiers();
    assert_eq!(t.select(Gesture::Tap, 100), Some((3, 70)));
    assert_eq!(t.select(Gesture::Tap, 70), Some((3, 70)));
    assert_eq!(t.select(Gesture::Tap, 69), Some((2, 40)));
}

#[test]
fn shallow_press_falls_back_to_plain() {
    let t = tiers();
    assert_eq!(t.select(Gesture::Tap, 39), Some((1, 0)));
    assert_eq!(t.select(Gesture::Tap, 0), Some((1, 0)));
}

#[test]
fn equal_depth_keeps_the_first() {
    assert_eq!(tiers().select(Gesture::Tap, 50), Some((2, 40)));
}

#[test]
fn kinds_are_independent_and_missing_plain_is_none() {
    let t = tiers();
    assert_eq!(t.select(Gesture::LongTap, 90), Some((5, 40)));
    assert_eq!(t.select(Gesture::LongTap, 10), None);
    assert_eq!(t.select(Gesture::DoubleTap, 90), None);
}

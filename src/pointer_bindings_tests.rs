use std::collections::HashMap;

use super::*;

fn vmods() -> VirtualMods {
    let mut problems = Vec::new();
    let mods = VirtualMods::from_raw(HashMap::from([("f17".to_string(), "M5".to_string())]), &mut problems);
    assert!(problems.is_empty(), "{problems:?}");
    mods
}

fn parse(text: &str) -> ParsedPointer {
    parse_pointer_trigger(text, &vmods()).expect("a pointer trigger").expect("valid")
}

#[test]
fn scroll_click_and_drag_triggers_parse_with_modifiers() {
    let m5 = 1u64 << vmods().bit("m5").unwrap();
    let p = parse("M5+ScrollDown");
    assert_eq!((p.trigger, p.vmods, p.logo), (PointerTrigger::Scroll(ScrollDirection::Down), m5, false));
    let p = parse("Super+Shift+scrollleft");
    assert_eq!((p.trigger, p.logo, p.shift), (PointerTrigger::Scroll(ScrollDirection::Left), true, true));
    assert_eq!(parse("Super+Middle").trigger, PointerTrigger::Click(BTN_MIDDLE));
    assert_eq!(parse("Side").trigger, PointerTrigger::Click(BTN_SIDE));
    assert_eq!(parse("Alt+LeftClick").trigger, PointerTrigger::Click(BTN_LEFT));
    assert_eq!(parse("M5+LeftDrag").trigger, PointerTrigger::Drag(BTN_LEFT));
    assert_eq!(parse("MiddleDrag").trigger, PointerTrigger::Drag(BTN_MIDDLE));
    assert_eq!(parse("Super+btn_forward").trigger, PointerTrigger::Click(0x115));
}

#[test]
fn bare_left_and_right_stay_arrow_keys() {
    assert!(parse_pointer_trigger("Super+Left", &vmods()).is_none());
    assert!(parse_pointer_trigger("Right", &vmods()).is_none());
    assert!(parse_pointer_trigger("Super+h", &vmods()).is_none());
    assert!(parse_pointer_trigger("f17:Tap", &vmods()).is_none());
    assert!(parse_pointer_trigger("f17", &vmods()).is_none());
}

#[test]
fn a_bad_modifier_on_a_pointer_trigger_is_an_error() {
    assert!(parse_pointer_trigger("Hyper+ScrollUp", &vmods()).is_some_and(|r| r.is_err()));
}

#[test]
fn bindings_match_exact_modifiers_and_trigger() {
    let p = parse("Super+M5+ScrollDown");
    let binding = PointerBinding {
        logo: p.logo,
        alt: p.alt,
        ctrl: p.ctrl,
        shift: p.shift,
        vmods: p.vmods,
        trigger: p.trigger,
        chain: vec![NavAction::StackNextWrapping],
        description: None,
    };
    let down = PointerTrigger::Scroll(ScrollDirection::Down);
    let logo = ModifiersState { logo: true, ..Default::default() };
    assert!(binding.matches(down, &logo, p.vmods));
    assert!(!binding.matches(down, &logo, 0), "virtual modifier missing");
    assert!(!binding.matches(down, &ModifiersState::default(), p.vmods), "Super missing");
    assert!(!binding.matches(PointerTrigger::Scroll(ScrollDirection::Up), &logo, p.vmods));
    let extra = ModifiersState { logo: true, shift: true, ..Default::default() };
    assert!(!binding.matches(down, &extra, p.vmods), "modifiers match exactly");
}

#[test]
fn wheel_notches_come_one_per_120() {
    let mut a = ScrollAccumulator::default();
    assert_eq!(a.feed(120.0, 120.0), 1);
    assert_eq!(a.feed(-120.0, 120.0), -1);
    assert_eq!(a.feed(240.0, 120.0), 2, "a fast spin lands as several notches");
}

#[test]
fn high_resolution_wheels_accumulate_to_a_notch() {
    let mut a = ScrollAccumulator::default();
    assert_eq!(a.feed(30.0, 120.0), 0);
    assert_eq!(a.feed(60.0, 120.0), 0);
    assert_eq!(a.feed(40.0, 120.0), 1);
    assert_eq!(a.feed(110.0, 120.0), 1, "the 10 left over carries");
}

#[test]
fn reversing_drops_the_remainder() {
    let mut a = ScrollAccumulator::default();
    assert_eq!(a.feed(100.0, 120.0), 0);
    assert_eq!(a.feed(-100.0, 120.0), 0, "no notch owed to the old direction");
    assert_eq!(a.feed(-20.0, 120.0), -1);
}

#[test]
fn continuous_sources_accumulate_the_configured_distance() {
    let mut a = ScrollAccumulator::default();
    let (amount, unit) = scroll_measure(None, Some(12.0), false, 30.0);
    assert_eq!((a.feed(amount, unit), a.feed(amount, unit), a.feed(amount, unit)), (0, 0, 1));
    a.reset();
    assert_eq!(a.feed(29.0, 30.0), 0);
}

#[test]
fn scroll_measure_prefers_v120_and_scales_old_wheels() {
    assert_eq!(scroll_measure(Some(120.0), Some(15.0), true, 30.0), (120.0, 120.0));
    assert_eq!(scroll_measure(None, Some(15.0), true, 30.0), (120.0, 120.0));
    assert_eq!(scroll_measure(None, None, false, 30.0).0, 0.0);
    let mut a = ScrollAccumulator::default();
    assert_eq!(a.feed(0.0, 120.0), 0);
    assert_eq!(a.feed(f64::NAN, 120.0), 0);
    assert_eq!(a.feed(10.0, 0.0), 0, "a zero unit never divides");
}

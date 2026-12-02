use super::*;
use crate::device_profile::{DeviceKind, ProfileKey};

fn key(x: f32, y: f32, w: f32, h: f32) -> ProfileKey {
    ProfileKey { code: 30, key: "a".into(), x, y, w, h, shape: KeyShape::Rect, label: None }
}

fn profile(keys: Vec<ProfileKey>) -> DeviceProfile {
    DeviceProfile { name: "t".into(), kind: DeviceKind::Keypad, ids: vec![], name_contains: None, keys, axes: vec![], user: false, path: None }
}

#[test]
fn the_schematic_fits_its_area_at_one_scale() {
    let p = profile(vec![key(0.0, 0.0, 1.0, 1.0), key(4.0, 1.0, 1.0, 1.0)]);
    let area = LocalRect::new(10.0, 20.0, 500.0, 200.0);
    let rects = picture_rects(&p, area, 1000.0, 0.0);
    assert_eq!(rects.len(), 2);
    // Height is the limit: 2 rows in 200px is 100px a unit.
    assert!((rects[0].w - 100.0).abs() < 0.01 && (rects[1].x - (rects[0].x + 400.0)).abs() < 0.01);
    for r in &rects {
        assert!(r.within(&area));
    }
}

#[test]
fn the_schematic_never_grows_past_the_key_size_and_is_centered() {
    let p = profile(vec![key(0.0, 0.0, 2.0, 1.0)]);
    let area = LocalRect::new(0.0, 0.0, 400.0, 400.0);
    let rect = picture_rects(&p, area, 50.0, 0.0)[0];
    assert!((rect.w - 100.0).abs() < 0.01 && (rect.h - 50.0).abs() < 0.01);
    assert!((rect.x - 150.0).abs() < 0.01 && (rect.y - 175.0).abs() < 0.01);
}

#[test]
fn an_empty_profile_or_area_draws_nothing() {
    assert!(picture_rects(&profile(vec![]), LocalRect::new(0.0, 0.0, 10.0, 10.0), 50.0, 2.0).is_empty());
    assert!(picture_rects(&profile(vec![key(0.0, 0.0, 1.0, 1.0)]), LocalRect::new(0.0, 0.0, 0.0, 10.0), 50.0, 2.0).is_empty());
}

#[test]
fn long_text_is_cut_to_fit() {
    let font = FontStyle { family: None, size: 10.0 };
    let measure = |t: &str, _: &FontStyle| (t.chars().count() as f32 * 10.0, 10.0);
    assert_eq!(fit("short", 100.0, &font, &measure), "short");
    let cut = fit("a very long label", 60.0, &font, &measure);
    assert!(cut.ends_with('\u{2026}') && cut.chars().count() <= 6);
    assert_eq!(fit("anything", 5.0, &font, &measure), "");
}

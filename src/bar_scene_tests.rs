use super::*;

const DUR: Duration = Duration::from_millis(100);

fn shape(key: ItemKey, x: f32, w: f32, color: Rgba) -> SceneItem {
    SceneItem {
        key,
        rect: LocalRect::new(x, 0.0, w, 10.0),
        kind: ItemKind::Shape { radii: [0.0; 4], color, nits: None },
        anim: AnimHint::default(),
    }
}

fn text(key: ItemKey, s: &str) -> SceneItem {
    SceneItem {
        key,
        rect: LocalRect::new(0.0, 0.0, 20.0, 10.0),
        kind: ItemKind::Text { text: s.into(), font: FontStyle { family: None, size: 12.0 }, color: [1.0; 4] },
        anim: AnimHint::default(),
    }
}

fn scene(items: Vec<SceneItem>) -> BarScene {
    BarScene { items }
}

fn at(t0: Instant, ms: u64) -> Instant {
    t0 + Duration::from_millis(ms)
}

fn find(tween: &SceneTween, id: u64) -> &Visual {
    &tween.drawn().iter().find(|d| d.id == id).expect("drawn").visual
}

#[test]
fn new_key_fades_in_and_settles() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [1.0; 4])]), DUR);
    assert_eq!(tw.drawn().len(), 1);
    assert_eq!(tw.drawn()[0].visual.alpha, 0.0);
    assert!(tw.step(at(t0, 50)));
    let mid = tw.drawn()[0].visual.alpha;
    assert!(mid > 0.0 && mid < 1.0, "mid-fade alpha {mid}");
    assert!(!tw.step(at(t0, 100)));
    assert_eq!(tw.drawn()[0].visual.alpha, 1.0);
}

#[test]
fn moved_resized_and_recolored_key_tweens() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [0.0, 0.0, 0.0, 1.0])]), DUR);
    tw.step(at(t0, 200));
    let id = tw.drawn()[0].id;
    tw.apply(at(t0, 300), &scene(vec![shape(1, 40.0, 30.0, [1.0, 0.0, 0.0, 1.0])]), DUR);
    assert_eq!(tw.drawn()[0].id, id, "same key keeps its id");
    assert_eq!(find(&tw, id).rect.x, 0.0);
    assert!(tw.step(at(t0, 350)));
    let v = find(&tw, id).clone();
    assert!(v.rect.x > 0.0 && v.rect.x < 40.0);
    assert!(v.rect.w > 10.0 && v.rect.w < 30.0);
    let ItemKind::Shape { color, .. } = v.kind else { panic!("shape") };
    assert!(color[0] > 0.0 && color[0] < 1.0);
    assert!(!tw.step(at(t0, 400)));
    assert_eq!(find(&tw, id).rect.x, 40.0);
}

#[test]
fn unchanged_scene_does_not_restart_an_animation() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    let s = scene(vec![shape(1, 0.0, 10.0, [1.0; 4])]);
    tw.apply(t0, &s, DUR);
    tw.apply(at(t0, 60), &s, DUR);
    assert!(!tw.step(at(t0, 100)), "re-applying the same scene must not push the end out");
}

#[test]
fn removed_key_fades_out_and_is_dropped() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [1.0; 4]), shape(2, 20.0, 10.0, [1.0; 4])]), DUR);
    tw.step(at(t0, 200));
    tw.apply(at(t0, 300), &scene(vec![shape(2, 20.0, 10.0, [1.0; 4])]), DUR);
    assert_eq!(tw.drawn().len(), 2, "kept alive while fading");
    assert!(tw.step(at(t0, 350)));
    assert!(tw.drawn().iter().any(|d| d.visual.alpha > 0.0 && d.visual.alpha < 1.0));
    assert!(!tw.step(at(t0, 400)));
    assert_eq!(tw.drawn().len(), 1);
}

#[test]
fn key_returning_while_fading_out_comes_back() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [1.0; 4])]), DUR);
    tw.step(at(t0, 200));
    tw.apply(at(t0, 300), &scene(vec![]), DUR);
    tw.apply(at(t0, 320), &scene(vec![shape(1, 0.0, 10.0, [1.0; 4])]), DUR);
    tw.step(at(t0, 500));
    assert_eq!(tw.drawn().len(), 1);
    assert_eq!(tw.drawn()[0].visual.alpha, 1.0);
}

#[test]
fn changed_text_crossfades_old_run_out_new_run_in() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![text(1, "12:00")]), DUR);
    tw.step(at(t0, 200));
    tw.apply(at(t0, 300), &scene(vec![text(1, "12:01")]), DUR);
    assert_eq!(tw.drawn().len(), 2);
    let strings: Vec<(&str, f32)> = tw
        .drawn()
        .iter()
        .map(|d| match &d.visual.kind {
            ItemKind::Text { text, .. } => (text.as_str(), d.visual.alpha),
            _ => panic!("text"),
        })
        .collect();
    assert_eq!(strings[0], ("12:00", 1.0), "old run underneath, still opaque");
    assert_eq!(strings[1], ("12:01", 0.0), "new run starts invisible");
    assert!(tw.step(at(t0, 350)));
    assert!(!tw.step(at(t0, 400)));
    assert_eq!(tw.drawn().len(), 1);
    assert_eq!(tw.drawn()[0].visual.alpha, 1.0);
}

#[test]
fn per_item_hint_overrides_the_default_duration() {
    let t0 = Instant::now();
    let mut item = shape(1, 0.0, 10.0, [1.0; 4]);
    item.anim.duration = Some(Duration::from_millis(400));
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![item]), DUR);
    assert!(tw.step(at(t0, 300)), "still running past the default duration");
    assert!(!tw.step(at(t0, 400)));
}

#[test]
fn zero_duration_settles_immediately() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [1.0; 4])]), Duration::ZERO);
    assert!(!tw.step(t0));
    assert_eq!(tw.drawn()[0].visual.alpha, 1.0);
}

#[test]
fn duplicate_keys_keep_the_first() {
    let t0 = Instant::now();
    let mut tw = SceneTween::default();
    tw.apply(t0, &scene(vec![shape(1, 0.0, 10.0, [1.0; 4]), shape(1, 50.0, 10.0, [1.0; 4])]), DUR);
    assert_eq!(tw.drawn().len(), 1);
    assert_eq!(tw.drawn()[0].visual.rect.x, 0.0);
}

#[test]
fn clip_cuts_shapes_and_drops_text_that_does_not_fit() {
    let mut s = scene(vec![shape(1, -5.0, 30.0, [1.0; 4]), shape(2, 100.0, 10.0, [1.0; 4]), text(3, "wide")]);
    s.clip_to(&LocalRect::new(0.0, 0.0, 15.0, 10.0));
    assert_eq!(s.items.len(), 1, "off-bounds shape and the 20-wide text are both gone");
    assert_eq!(s.items[0].rect, LocalRect::new(0.0, 0.0, 15.0, 10.0));
}

#[test]
fn translate_moves_a_hinted_start_rect_with_the_item() {
    let mut s = scene(vec![shape(1, 10.0, 5.0, [1.0; 4])]);
    s.items[0].anim.from_rect = Some(LocalRect::new(-4.0, 0.0, 5.0, 5.0));
    s.translate(100.0, 7.0);
    assert_eq!(s.items[0].rect.x, 110.0);
    assert_eq!(s.items[0].anim.from_rect, Some(LocalRect::new(96.0, 7.0, 5.0, 5.0)));
}

use super::*;
use crate::bar_modules::LocalTime;
use crate::bar_scene::ItemKind;
use crate::config::bar_config_from_toml;

struct Mono;
impl TextMetrics for Mono {
    fn measure(&self, text: &str, font: &FontStyle) -> (f32, f32) {
        (text.chars().count() as f32 * font.size / 2.0, font.size)
    }
}

fn at(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn wall(minute: u32, second: u32) -> WallTime {
    WallTime {
        local: LocalTime { year: 2026, month: 11, day: 5, hour: 14, minute, second, weekday: 4, yday: 309 },
        nanos: 0,
    }
}

const BODY: &str = r#"
enabled = true
top = "Full"
left = "None"
right = "None"
top_thickness = 30
font_size = 10
padding = 0
spacing = 4
edge_padding = 10
edge_glow = false
modules = { top = { start = [], center = ["clock"], end = [] } }
[clock]
format = "%H:%M"
"#;

fn palette() -> BarPalette {
    BarPalette { text: [1.0; 4], accent: [0.0, 1.0, 0.0, 1.0], muted: [0.5; 4], glow: [1.0, 0.5, 0.0, 1.0], white_nits: 203.0 }
}

fn inputs<'a>(
    name: &'a str,
    size: (i32, i32),
    bar: &'a crate::config::BarConfig,
    now: Instant,
    wall: WallTime,
) -> OutputInputs<'a> {
    OutputInputs {
        name,
        size,
        cfg: bar.for_output(name),
        module_configs: &bar.module_configs,
        learn: Box::leak(Box::new(crate::config::LearnConfig::default())),
        palette: palette(),
        grid: None,
        text: &Mono,
        custom: Box::leak(Box::new(crate::bar_custom::CustomFeeds::default())),
        default_duration: Duration::from_millis(100),
        now,
        wall,
        transition: None,
        inner_radius: 16,
        outer_gap: 0,
        indicators_visible: true,
        bounds: None,
        lines: None,
        map: None,
        windows: Box::leak(Box::new(HashMap::new())),
        stacked: Box::leak(Box::new(std::collections::HashSet::new())),
    }
}

fn texts(rt: &BarRuntime, name: &str) -> Vec<(String, f32, f32, f32)> {
    rt.drawn(name)
        .flat_map(|(_, items)| items.iter())
        .filter_map(|d| match &d.visual.kind {
            ItemKind::Text { text, .. } => Some((text.clone(), d.visual.rect.x, d.visual.rect.y, d.visual.alpha)),
            _ => None,
        })
        .collect()
}

#[test]
fn earliest_tick_picks_the_soonest_deadline() {
    let t = Instant::now();
    assert_eq!(earliest_tick([Some(at(t, 30)), None, Some(at(t, 10))]), Some(at(t, 10)));
    assert_eq!(earliest_tick([None, None]), None);
    assert_eq!(earliest_tick(std::iter::empty()), None);
}

#[test]
fn wake_delay_arms_once_per_deadline() {
    let t = Instant::now();
    let mut armed = None;
    assert_eq!(wake_delay(&mut armed, Some(at(t, 500)), t), Some(Duration::from_millis(500)));
    assert_eq!(wake_delay(&mut armed, Some(at(t, 500)), at(t, 100)), None, "already pending");
    assert_eq!(wake_delay(&mut armed, Some(at(t, 900)), at(t, 100)), None, "pending timer is earlier");
    assert_eq!(
        wake_delay(&mut armed, Some(at(t, 200)), at(t, 100)),
        Some(Duration::from_millis(100)),
        "an earlier deadline arms a second, sooner timer"
    );
    assert_eq!(wake_delay(&mut armed, None, at(t, 100)), None);
}

#[test]
fn wake_delay_forgets_a_fired_timer_and_never_spins() {
    let t = Instant::now();
    let mut armed = Some(at(t, 100));
    assert_eq!(wake_delay(&mut armed, Some(at(t, 50)), at(t, 150)), Some(MIN_WAKE), "overdue still waits a tick");
    assert_eq!(armed, Some(at(t, 50)));
    let mut fired = Some(at(t, 100));
    assert_eq!(wake_delay(&mut fired, Some(at(t, 400)), at(t, 150)), Some(Duration::from_millis(250)));
}

#[test]
fn palette_falls_back_without_a_theme_and_honors_overrides() {
    let bar = bar_config_from_toml("enabled = true");
    let mut style = bar.defaults.style.clone();
    let p = bar_palette(None, &style, 203.0);
    assert_eq!((p.text, p.accent, p.muted), (FALLBACK_TEXT, FALLBACK_ACCENT, FALLBACK_MUTED));
    style.text_color = crate::config::parse_color("#ff0000");
    assert_eq!(bar_palette(None, &style, 203.0).text, [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn a_full_edge_builds_modules_and_centers_the_clock() {
    let bar = bar_config_from_toml(BODY);
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, t0, wall(5, 0)));
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 500), wall(5, 0)));
    let t = texts(&rt, "DP-3");
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].0, "14:05");
    let width = 5.0 * 5.0;
    assert_eq!(t[0].1, 500.0 - width / 2.0, "centered on the edge");
    assert_eq!(t[0].2, 10.0, "vertically centered in 30 px");
    assert_eq!(t[0].3, 1.0);
}

#[test]
fn no_modules_are_built_for_edges_that_are_not_full() {
    let bar = bar_config_from_toml(&BODY.replace("top = \"Full\"", "top = \"None\""));
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, Instant::now(), wall(5, 0)));
    assert_eq!(rt.drawn("DP-3").count(), 0);
}

#[test]
fn the_clock_text_changes_on_the_minute_and_crossfades() {
    let bar = bar_config_from_toml(BODY);
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, t0, wall(5, 59)));
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 500), wall(5, 59)));
    assert!(rt.wake_delay("DP-3", at(t0, 500)).is_some(), "a clock timer is armed");

    // Past the boundary the module is due, so it re-ticks and the text changes.
    let live = rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 1500), wall(6, 0)));
    assert!(live, "crossfade is animating");
    let t = texts(&rt, "DP-3");
    let strings: Vec<&str> = t.iter().map(|x| x.0.as_str()).collect();
    assert_eq!(strings, ["14:05", "14:06"], "old run under, new run over");
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 1700), wall(6, 0)));
    assert_eq!(texts(&rt, "DP-3").len(), 1);
}

#[test]
fn config_change_rebuilds_the_modules() {
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    let bar = bar_config_from_toml(BODY);
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, t0, wall(5, 0)));
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 500), wall(5, 0)));
    let other = bar_config_from_toml(&BODY.replace("%H:%M", "%H.%M"));
    rt.step_output(&inputs("DP-3", (1000, 600), &other, at(t0, 600), wall(5, 0)));
    rt.step_output(&inputs("DP-3", (1000, 600), &other, at(t0, 1000), wall(5, 0)));
    assert_eq!(texts(&rt, "DP-3")[0].0, "14.05");
}

#[test]
fn vertical_edge_stacks_the_clock_upright() {
    let body = BODY
        .replace("top = \"Full\"", "top = \"None\"")
        .replace("left = \"None\"", "left = \"Full\"\nleft_thickness = 40")
        .replace("modules = { top", "modules = { left");
    let bar = bar_config_from_toml(&body);
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, t0, wall(7, 0)));
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 500), wall(7, 0)));
    let t = texts(&rt, "DP-3");
    assert_eq!(t.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["14", "07"]);
    assert!(t[0].2 < t[1].2, "hours above minutes");
    assert_eq!(t[0].1, (40.0 - 10.0) / 2.0, "centered across the thickness");
    assert_eq!(t[0].2 + 10.0, 300.0, "block centered on the edge's length");
}

#[test]
fn crowded_slots_clip_instead_of_overlapping() {
    let body = BODY.replace("end = []", "end = [\"cpu\", \"memory\"]");
    let bar = bar_config_from_toml(&body);
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (80, 600), &bar, t0, wall(5, 0)));
    rt.step_output(&inputs("DP-3", (80, 600), &bar, at(t0, 500), wall(5, 0)));
    let mut spans: Vec<(f32, f32)> = rt
        .drawn("DP-3")
        .flat_map(|(_, items)| items.iter())
        .filter(|d| matches!(d.visual.kind, ItemKind::Text { .. }))
        .map(|d| (d.visual.rect.x, d.visual.rect.x + d.visual.rect.w))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    for pair in spans.windows(2) {
        assert!(pair[0].1 <= pair[1].0 + 0.001, "text overlaps: {spans:?}");
    }
    assert!(spans.iter().all(|s| s.0 >= 0.0 && s.1 <= 80.0), "{spans:?}");
}

#[test]
fn pill_sits_under_the_content_and_pads_it() {
    let body = format!("{BODY}\n").replace("padding = 0", "padding = 2\npill_color = \"#112233\"\npill_radius = 6\npill_padding = 5");
    let bar = bar_config_from_toml(&body);
    let t0 = Instant::now();
    let mut rt = BarRuntime::default();
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, t0, wall(5, 0)));
    rt.step_output(&inputs("DP-3", (1000, 600), &bar, at(t0, 500), wall(5, 0)));
    let items: Vec<&Drawn> = rt.drawn("DP-3").flat_map(|(_, i)| i.iter()).collect();
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0].visual.kind, ItemKind::Shape { .. }), "pill is behind the text");
    let (pill, text) = (&items[0].visual.rect, &items[1].visual.rect);
    assert_eq!(text.x - pill.x, 5.0);
    assert_eq!(pill.w, text.w + 10.0);
    assert_eq!((pill.y, pill.h), (2.0, 26.0), "padding keeps it off the bar's edges");
}

use super::*;

fn time(day: u32, hour: u32, minute: u32, second: u32) -> LocalTime {
    LocalTime { year: 2026, month: 11, day, hour, minute, second, weekday: 5, yday: 324 }
}

#[test]
fn ordinal_suffixes_cover_every_special_case() {
    let cases = [
        (1, "st"), (2, "nd"), (3, "rd"), (4, "th"), (10, "th"), (11, "th"), (12, "th"), (13, "th"),
        (14, "th"), (20, "th"), (21, "st"), (22, "nd"), (23, "rd"), (24, "th"), (30, "th"), (31, "st"),
    ];
    for (day, want) in cases {
        assert_eq!(ordinal_suffix(day), want, "day {day}");
    }
}

#[test]
fn clock_matches_the_waybar_script() {
    let t = time(28, 13, 5, 9);
    assert_eq!(format_clock("%A, %B %-d%o   %-I:%M %p", &t), "Friday, November 28th   1:05 PM");
    let first = time(1, 0, 7, 0);
    assert_eq!(format_clock("%A, %B %-d%o   %-I:%M %p", &first), "Friday, November 1st   12:07 AM");
}

#[test]
fn clock_formats_padding_and_flags() {
    let t = time(3, 9, 4, 5);
    assert_eq!(format_clock("%d %e %-d", &t), "03  3 3");
    assert_eq!(format_clock("%H:%M:%S", &t), "09:04:05");
    assert_eq!(format_clock("%I|%-I|%P", &t), "09|9|am");
    assert_eq!(format_clock("%Y-%m-%d %a %b %y %j", &t), "2026-11-03 Fri Nov 26 324");
    assert_eq!(format_clock("100%% %q %", &t), "100% %q %");
}

#[test]
fn twelve_hour_clock_has_no_hour_zero() {
    assert_eq!(format_clock("%I", &time(1, 0, 0, 0)), "12");
    assert_eq!(format_clock("%I", &time(1, 12, 0, 0)), "12");
    assert_eq!(format_clock("%I", &time(1, 23, 0, 0)), "11");
}

#[test]
fn seconds_in_the_format_pick_the_tick_granularity() {
    assert!(shows_seconds("%H:%M:%S"));
    assert!(shows_seconds("%-S"));
    assert!(!shows_seconds("%H:%M %p"));
    assert!(!shows_seconds("100%% S"));
}

#[test]
fn clock_delay_lands_just_past_the_next_boundary() {
    assert_eq!(clock_delay(10, 250_000_000, true), Duration::from_millis(752));
    assert_eq!(clock_delay(30, 0, false), Duration::from_millis(30_002));
    assert_eq!(clock_delay(59, 999_000_000, false), Duration::from_millis(3));
    assert_eq!(clock_delay(0, 0, false), Duration::from_millis(60_002));
}

const STAT: &str = "cpu  100 20 30 400 50 6 7 8 9 10\ncpu0 1 2 3 4 5 6 7 8 9 10\nintr 1\n";

#[test]
fn cpu_stat_takes_the_aggregate_line_and_counts_iowait_as_idle() {
    let t = parse_cpu_stat(STAT).expect("parses");
    assert_eq!(t.idle, 450);
    assert_eq!(t.total, 100 + 20 + 30 + 400 + 50 + 6 + 7 + 8);
}

#[test]
fn cpu_stat_rejects_garbage() {
    assert_eq!(parse_cpu_stat(""), None);
    assert_eq!(parse_cpu_stat("cpu0 1 2 3 4\n"), None);
    assert_eq!(parse_cpu_stat("cpu  1 2 x 4\n"), None);
    assert_eq!(parse_cpu_stat("cpu  1 2\n"), None);
}

#[test]
fn cpu_usage_is_the_busy_share_of_the_delta() {
    let a = CpuTimes { idle: 100, total: 200 };
    let b = CpuTimes { idle: 150, total: 300 };
    assert_eq!(cpu_usage_percent(a, b), 50.0);
    assert_eq!(cpu_usage_percent(a, a), 0.0, "no elapsed time");
    assert_eq!(cpu_usage_percent(b, a), 0.0, "counters went backwards");
    let busy = CpuTimes { idle: 100, total: 300 };
    assert_eq!(cpu_usage_percent(a, busy), 100.0);
}

const MEMINFO: &str = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\nMemAvailable:    4000000 kB\nBuffers: 5 kB\n";

#[test]
fn meminfo_uses_total_minus_available() {
    let m = parse_meminfo(MEMINFO).expect("parses");
    assert_eq!(m, MemInfo { total_kib: 16_000_000, available_kib: 4_000_000 });
    assert_eq!(m.used_kib(), 12_000_000);
    assert_eq!(m.used_percent(), 75.0);
    assert!((m.used_gib() - 11.444).abs() < 0.01);
}

#[test]
fn meminfo_rejects_missing_or_zero_fields() {
    assert_eq!(parse_meminfo("MemTotal: 10 kB\n"), None);
    assert_eq!(parse_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB\n"), None);
    assert_eq!(parse_meminfo(""), None);
}

#[test]
fn available_above_total_does_not_underflow() {
    let m = MemInfo { total_kib: 10, available_kib: 20 };
    assert_eq!(m.used_percent(), 0.0);
}

#[test]
fn template_fills_known_names_and_leaves_the_rest() {
    assert_eq!(fill_template("x {usage}% {nope}", &[("usage", "7".into())]), "x 7% {nope}");
}

struct Mono;
impl TextMetrics for Mono {
    fn measure(&self, text: &str, font: &FontStyle) -> (f32, f32) {
        (text.chars().count() as f32 * font.size / 2.0, font.size)
    }
}

fn ctx<'a>(wall: &'a WallTime, font: &'a FontStyle) -> ModuleContext<'a> {
    ModuleContext {
        now: Instant::now(),
        wall,
        output: "DP-3",
        palette: BarPalette { text: [1.0; 4], accent: [0.0, 1.0, 0.0, 1.0], muted: [0.5; 4], glow: [1.0, 0.5, 0.0, 1.0], white_nits: 203.0 },
        font,
        grid: None,
        transition: None,
        anim_duration: Duration::from_millis(100),
        text: &Mono,
        custom: Box::leak(Box::new(CustomFeeds::default())),
        spacing: 8.0,
        windows: Box::leak(Box::new(std::collections::HashMap::new())),
        stacked: Box::leak(Box::new(std::collections::HashSet::new())),
    }
}

fn configs() -> BarModuleConfigs {
    BarModuleConfigs {
        clock: BarClockConfig { format: "%H:%M".into() },
        cpu: BarCpuConfig { interval_ms: 2000, format: "cpu {usage}%".into(), min_chars: 0, level_bar: true, level_bar_nits: None, level_bar_nits_track: true, emphasis_above: None, emphasis_color: None },
        memory: BarMemoryConfig { interval_ms: 2000, format: "{used}G".into(), min_chars: 0, level_bar: false, level_bar_nits: None, level_bar_nits_track: true, emphasis_above: None, emphasis_color: None },
        minimap: crate::config::BarMinimapConfig { max_depth: None, cell_width: 8.0, cell_height: 4.0, cell_gap: 2.0, band_nits: Some(400.0), focus_nits: Some(600.0), glow: true, focus_color: crate::config::BarPaletteColor::Glow, on_screen_opacity: 0.7, offscreen_opacity: 0.5, reverse_scroll: false },
        layers: crate::config::BarLayersConfig { show_when_empty: false, empty_label: "base".into(), separator: " ".into(), labels: Default::default(), colors: Default::default() },
        volume: crate::config::BarVolumeConfig { step: 5.0, max_volume: 100.0, show_percent: true, muted_color: None, level_bar_nits: None, level_bar_nits_track: true },
        network: Default::default(),
        tray: Default::default(),
        lengths: Default::default(),
        menus: Default::default(),
        custom: Default::default(),
        rings: Default::default(),
    }
}

fn plain_look(level_bar: bool) -> PercentLook {
    PercentLook { level_bar, glow: LevelBarGlow::new(None, true), emphasis: Emphasis { above: None, color: None }, override_color: None }
}

fn texts(scene: &BarScene) -> Vec<String> {
    scene
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn horizontal_clock_is_one_line_and_asks_for_its_width() {
    let wall = WallTime { local: time(5, 14, 9, 0), nanos: 0 };
    let font = FontStyle { family: None, size: 10.0 };
    let c = ctx(&wall, &font);
    let m = build_module("clock", &configs()).unwrap();
    let edge = EdgeInfo { orientation: Orientation::Horizontal, thickness: 30.0 };
    assert_eq!(m.size_request(&c, &edge), 25.0);
    let scene = m.scene(&c, &edge, 25.0);
    assert_eq!(texts(&scene), ["14:09"]);
    assert_eq!(scene.items[0].rect.y, 10.0, "vertically centered in the thickness");
}

#[test]
fn vertical_clock_stacks_hours_over_minutes_upright_and_centered() {
    let wall = WallTime { local: time(5, 14, 9, 0), nanos: 0 };
    let font = FontStyle { family: None, size: 10.0 };
    let c = ctx(&wall, &font);
    let m = build_module("clock", &configs()).unwrap();
    let edge = EdgeInfo { orientation: Orientation::Vertical, thickness: 30.0 };
    assert_eq!(m.size_request(&c, &edge), 20.0);
    let scene = m.scene(&c, &edge, 20.0);
    assert_eq!(texts(&scene), ["14", "09"]);
    assert_eq!(scene.items[0].rect.y, 0.0);
    assert_eq!(scene.items[1].rect.y, 10.0);
    assert_eq!(scene.items[0].rect.x, 10.0, "10 wide text centered in 30");
}

#[test]
fn clock_ticks_on_the_minute_unless_seconds_are_shown() {
    let wall = WallTime { local: time(5, 14, 9, 40), nanos: 0 };
    let font = FontStyle { family: None, size: 10.0 };
    let c = ctx(&wall, &font);
    let m = build_module("clock", &configs()).unwrap();
    assert_eq!(m.next_tick(&c).unwrap() - c.now, Duration::from_millis(20_002));
    let mut cfg = configs();
    cfg.clock.format = "%H:%M:%S".into();
    let m = build_module("clock", &cfg).unwrap();
    assert_eq!(m.next_tick(&c).unwrap() - c.now, Duration::from_millis(1002));
}

#[test]
fn vertical_cpu_shows_just_the_number() {
    let wall = WallTime::default();
    let font = FontStyle { family: None, size: 10.0 };
    let c = ctx(&wall, &font);
    let m = build_module("cpu", &configs()).unwrap();
    let edge = EdgeInfo { orientation: Orientation::Vertical, thickness: 30.0 };
    assert_eq!(texts(&m.scene(&c, &edge, 40.0)), ["0"]);
    let horiz = EdgeInfo { orientation: Orientation::Horizontal, thickness: 30.0 };
    assert_eq!(texts(&m.scene(&c, &horiz, 40.0)), ["cpu 0%"]);
}

#[test]
fn level_bar_fill_width_follows_the_percentage() {
    let wall = WallTime::default();
    let font = FontStyle { family: None, size: 10.0 };
    let c = ctx(&wall, &font);
    let edge = EdgeInfo { orientation: Orientation::Horizontal, thickness: 30.0 };
    let scene = percent_scene(&c, &edge, 80.0, "x".into(), Some(25.0), &plain_look(true), TextAlign::Start);
    let fill = scene.items.iter().find(|i| i.key == KEY_FILL).unwrap();
    let track = scene.items.iter().find(|i| i.key == KEY_TRACK).unwrap();
    assert_eq!(fill.rect.w, 20.0);
    assert_eq!(track.rect.w, 80.0);
    assert!(percent_scene(&c, &edge, 80.0, "x".into(), Some(25.0), &plain_look(false), TextAlign::Start).items.iter().all(|i| i.key == KEY_TEXT));
}

#[test]
fn unknown_module_names_build_nothing() {
    assert!(build_module("nope", &configs()).is_none());
    for name in KNOWN_MODULES {
        assert!(build_module(name, &configs()).is_some());
    }
}

#[test]
fn live_proc_files_parse() {
    // The real files on any Linux host; guards the parsers against format drift.
    if let Ok(s) = std::fs::read_to_string("/proc/stat") {
        assert!(parse_cpu_stat(&s).is_some());
    }
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        assert!(parse_meminfo(&s).is_some());
    }
}

#[test]
fn reserved_width_takes_the_wider_of_text_and_min_chars() {
    assert_eq!(reserved_width(10.0, 4, 8.0), 32.0);
    assert_eq!(reserved_width(40.0, 4, 8.0), 40.0);
    assert_eq!(reserved_width(10.0, 0, 8.0), 10.0);
}

#[test]
fn align_offset_pushes_text_toward_its_side() {
    assert_eq!(align_offset(32.0, 16.0, TextAlign::Start), 0.0);
    assert_eq!(align_offset(32.0, 16.0, TextAlign::Center), 8.0);
    assert_eq!(align_offset(32.0, 16.0, TextAlign::End), 16.0);
    assert_eq!(align_offset(10.0, 16.0, TextAlign::End), 0.0);
}

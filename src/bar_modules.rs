//! Bar modules: the trait the runtime drives, the context they read, and the
//! first three native modules (clock, cpu, memory).
//!
//! A module never touches the renderer. It answers four questions: how much
//! room it wants along the bar's axis, what its scene is right now, when it
//! next needs to be asked again, and (from phase 4) what to do with an event.

use std::time::{Duration, Instant};

use crate::bar_layout::Orientation;
use crate::bar_scene::{BarScene, FontStyle, ItemKind, LocalRect, Rgba};
use crate::bar_custom::{CustomFeeds, CustomOutput};
use crate::config::{BarMenuEntry, BarClockConfig, BarCpuConfig, BarCustomConfig, BarMemoryConfig, BarModuleConfigs, BarVolumeConfig};
use crate::bar_popup::{MenuItem, MenuItemKind, MenuSource};
use crate::state::Transition;
use crate::model::grid::Monitor;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EdgeInfo {
    pub orientation: Orientation,
    /// Cross-axis extent of the bar, logical px.
    pub thickness: f32,
}

/// Measures text the way the renderer will draw it.
pub(crate) trait TextMetrics {
    /// `(advance_width, line_height)`, logical px.
    fn measure(&self, text: &str, font: &FontStyle) -> (f32, f32);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BarPalette {
    pub text: Rgba,
    pub accent: Rgba,
    pub muted: Rgba,
    /// The theme's glow color, which contrasts with the rest of the palette.
    pub glow: Rgba,
    /// The bar's fixed reference white, in nits.
    pub white_nits: f32,
}

/// What a module may read. Read-only by construction.
pub(crate) struct ModuleContext<'a> {
    pub now: Instant,
    pub wall: &'a WallTime,
    #[allow(dead_code)] // for output-specific modules (network, volume, minimap)
    pub output: &'a str,
    pub palette: BarPalette,
    pub font: &'a FontStyle,
    pub grid: Option<&'a Monitor>,
    /// The navigation transition that just changed the grid, for modules that
    /// animate with the windows. Set only on the tick that follows the change.
    pub transition: Option<Transition>,
    /// The global `[animation]` duration, for motion that must match the windows.
    pub anim_duration: Duration,
    pub text: &'a dyn TextMetrics,
    /// The latest output of each custom-command instance.
    pub custom: &'a CustomFeeds,
    /// `[bar] spacing`: logical px between neighbors in a slot.
    pub spacing: f32,
    /// (app id, title) of the windows on this output's grid.
    pub windows: &'a std::collections::HashMap<u32, (Option<String>, Option<String>)>,
    /// Every window that sits in a stacked group.
    pub stacked: &'a std::collections::HashSet<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClickButton {
    Left,
    Right,
    Middle,
}

/// A pointer event over a module. `x`/`y` are logical px in the module's own
/// coordinates (the same origin its `scene` draws from).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ModuleEvent {
    Click { button: ClickButton, x: f32, y: f32 },
    /// One discrete wheel step.
    Scroll { up: bool, x: f32, y: f32 },
    /// The pointer moved within the module.
    Hover { x: f32, y: f32 },
}

/// What the compositor should do for a module that handled an event.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ModuleAction {
    /// Run a shell command, detached.
    Spawn(String),
    /// Focus the group at this column and row of the output's grid.
    FocusCell { col: usize, row: usize },
    /// Rotate the active monitor's columns, as the rotate-columns chord does.
    RotateColumns { right: bool },
    /// Open a drop-down menu anchored to the module.
    OpenMenu { source: MenuSource, items: Vec<MenuItem>, user: Vec<BarMenuEntry> },
    /// A tray click the compositor completes with screen coordinates and the menu anchor.
    Tray(crate::bar_tray::TrayRequest),
    /// Open the map view on this module's output, anchored to the module.
    OpenMap,
}

/// Where text sits in room wider than itself, along the bar: `Start` toward the
/// edge's start, `End` toward its end, so a trailing unit stays put.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Offset of text `text_w` wide inside `room`.
pub(crate) fn align_offset(room: f32, text_w: f32, align: TextAlign) -> f32 {
    let slack = (room - text_w).max(0.0);
    match align {
        TextAlign::Start => 0.0,
        TextAlign::Center => slack / 2.0,
        TextAlign::End => slack,
    }
}

/// The text area's width: the text, but at least `min_chars` digit widths.
pub(crate) fn reserved_width(text_w: f32, min_chars: u32, digit_w: f32) -> f32 {
    text_w.max(min_chars as f32 * digit_w)
}

pub(crate) trait BarModule {
    /// Called once at creation and again whenever `next_tick` comes due:
    /// refresh whatever the module samples.
    fn tick(&mut self, _ctx: &ModuleContext) {}
    /// True for modules that draw the grid: the runtime ticks them whenever it
    /// changes (window open/close/move, focus, rotate, scroll, zoom).
    fn wants_grid(&self) -> bool {
        false
    }
    /// The minimap's settings, for the one module the map view grows out of.
    fn minimap_config(&self) -> Option<&crate::config::BarMinimapConfig> {
        None
    }
    /// The custom-command instance this module shows. The runtime re-ticks the
    /// module whenever that instance prints a new line.
    fn custom_instance(&self) -> Option<&str> {
        None
    }
    /// Every custom-command instance this module shows, when it shows more than one.
    fn custom_instances(&self) -> Vec<String> {
        self.custom_instance().map(str::to_owned).into_iter().collect()
    }
    /// True for modules fed by the audio backend: the runtime re-ticks them
    /// whenever it publishes.
    fn uses_audio(&self) -> bool {
        false
    }
    /// True for modules that show stateful menu items or backend state: the
    /// runtime re-ticks them whenever `bar_status` publishes.
    fn uses_status(&self) -> bool {
        false
    }
    /// Which side of its room the module's text sits on when the room is wider
    /// than the text. Called once at creation, from the module's slot.
    fn set_text_align(&mut self, _align: TextAlign) {}
    /// Extent along the bar's axis, logical px.
    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32;
    /// The module's scene in local coordinates (x right, y down) inside
    /// `length` along the axis by `edge.thickness` across it.
    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene;
    fn next_tick(&self, ctx: &ModuleContext) -> Option<Instant>;
    fn event(&mut self, _event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        None
    }
    /// The tooltip for the spot the last `Hover` event reported; multi-line allowed.
    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        None
    }
}

pub(crate) const KNOWN_MODULES: &[&str] = &["clock", "cpu", "memory", "minimap", "volume", "network", "tray", "layers"];

/// The right-click menu of a module: its own items, then the user's
/// `[[bar.<module>.menu]]` entries. None when both are empty.
pub(crate) fn menu_action(source: MenuSource, base: Vec<MenuItem>, user: &[BarMenuEntry]) -> Option<ModuleAction> {
    let items = crate::bar_status::with_user_items(base, user);
    (!items.is_empty()).then(|| ModuleAction::OpenMenu { source, items, user: user.to_vec() })
}

pub(crate) fn build_module(name: &str, cfg: &BarModuleConfigs) -> Option<Box<dyn BarModule>> {
    match name {
        "clock" => Some(Box::new(ClockModule { cfg: cfg.clock.clone(), menu: cfg.menus.clock.clone() })),
        "cpu" => Some(Box::new(CpuModule::new(cfg.cpu.clone(), cfg.menus.cpu.clone()))),
        "memory" => Some(Box::new(MemoryModule::new(cfg.memory.clone(), cfg.menus.memory.clone()))),
        "minimap" => Some(Box::new(crate::bar_minimap::MinimapModule::new(cfg.minimap.clone()))),
        "volume" => Some(Box::new(VolumeModule::new(cfg.volume.clone(), cfg.menus.volume.clone()))),
        "network" => Some(Box::new(crate::bar_network::NetworkModule::new(cfg.network.clone(), cfg.menus.network.clone()))),
        // The tray would claim StatusNotifierWatcher on the greeter's bus.
        "tray" if crate::greeter_mode() => None,
        "tray" => Some(Box::new(crate::bar_tray::TrayModule::new(cfg.tray.clone()))),
        "layers" => Some(Box::new(crate::bar_layers::LayersModule::new(cfg.layers.clone()))),
        _ if name.starts_with(crate::bar_custom::RINGS_PREFIX) => {
            let rings_name = &name[crate::bar_custom::RINGS_PREFIX.len()..];
            Some(Box::new(crate::bar_rings::RingsModule::new(rings_name, cfg.rings.get(rings_name)?.clone())))
        }
        _ => {
            let instance = name.strip_prefix(crate::bar_custom::CUSTOM_PREFIX)?;
            let custom = cfg.custom.get(instance)?;
            Some(Box::new(CustomModule { instance: instance.to_owned(), icon: custom.icon.as_deref().map(expand_icon_path), cfg: custom.clone(), output: CustomOutput::default(), align: TextAlign::Start }))
        }
    }
}

/// A right click on a module whose only menu is the user's entries.
fn right_click_menu(event: &ModuleEvent, user: &[BarMenuEntry]) -> Option<ModuleAction> {
    match event {
        ModuleEvent::Click { button: ClickButton::Right, .. } => menu_action(MenuSource::None, Vec::new(), user),
        _ => None,
    }
}

// ---- time ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LocalTime {
    pub year: i32,
    /// 1..=12
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = Sunday
    pub weekday: u32,
    /// 1-based
    pub yday: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WallTime {
    pub local: LocalTime,
    pub nanos: u32,
}

impl WallTime {
    pub(crate) fn now() -> Self {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = since.as_secs() as libc::time_t;
        // SAFETY: `tm` is plain data that localtime_r fully overwrites on success.
        let tm = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&secs, &mut tm).is_null() {
                return Self { local: LocalTime::default(), nanos: since.subsec_nanos() };
            }
            tm
        };
        Self {
            local: LocalTime {
                year: tm.tm_year + 1900,
                month: (tm.tm_mon + 1) as u32,
                day: tm.tm_mday as u32,
                hour: tm.tm_hour as u32,
                minute: tm.tm_min as u32,
                second: tm.tm_sec.min(59) as u32,
                weekday: tm.tm_wday as u32,
                yday: (tm.tm_yday + 1) as u32,
            },
            nanos: since.subsec_nanos(),
        }
    }
}

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

pub(crate) fn ordinal_suffix(day: u32) -> &'static str {
    if (11..=13).contains(&(day % 100)) {
        return "th";
    }
    match day % 10 {
        1 => "st",
        2 => "nd",
        3 => "rd",
        _ => "th",
    }
}

fn hour12(hour: u32) -> u32 {
    match hour % 12 {
        0 => 12,
        h => h,
    }
}

/// strftime subset: `%A %a %B %b %d %e %H %I %M %S %p %P %Y %y %m %j %%`, with
/// a `-` flag (`%-d`) dropping the zero padding, plus `%o` for the day's
/// ordinal suffix (st/nd/rd/th). An unknown specifier is kept literally.
pub(crate) fn format_clock(format: &str, t: &LocalTime) -> String {
    let mut out = String::with_capacity(format.len() + 8);
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut bare = false;
        if chars.peek() == Some(&'-') {
            bare = true;
            chars.next();
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        let num = |v: u32, width: usize| {
            if bare { v.to_string() } else { format!("{v:0width$}") }
        };
        let weekday = WEEKDAYS[(t.weekday % 7) as usize];
        let month = MONTHS[(t.month.clamp(1, 12) - 1) as usize];
        match spec {
            'A' => out.push_str(weekday),
            'a' => out.push_str(&weekday[..3]),
            'B' => out.push_str(month),
            'b' => out.push_str(&month[..3]),
            'd' => out.push_str(&num(t.day, 2)),
            'e' => out.push_str(&if bare { t.day.to_string() } else { format!("{:>2}", t.day) }),
            'H' => out.push_str(&num(t.hour, 2)),
            'I' => out.push_str(&num(hour12(t.hour), 2)),
            'M' => out.push_str(&num(t.minute, 2)),
            'S' => out.push_str(&num(t.second, 2)),
            'm' => out.push_str(&num(t.month, 2)),
            'j' => out.push_str(&num(t.yday, 3)),
            'p' => out.push_str(if t.hour < 12 { "AM" } else { "PM" }),
            'P' => out.push_str(if t.hour < 12 { "am" } else { "pm" }),
            'Y' => out.push_str(&t.year.to_string()),
            'y' => out.push_str(&num(t.year.rem_euclid(100) as u32, 2)),
            'o' => out.push_str(ordinal_suffix(t.day)),
            '%' => out.push('%'),
            other => {
                out.push('%');
                if bare {
                    out.push('-');
                }
                out.push(other);
            }
        }
    }
    out
}

/// Whether the format changes every second rather than every minute.
pub(crate) fn shows_seconds(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some('-') => {
                if chars.next() == Some('S') {
                    return true;
                }
            }
            Some('S') => return true,
            _ => {}
        }
    }
    false
}

/// Time until the clock's text next changes. A hair past the boundary so the
/// timer never lands just before it and shows the old second again.
pub(crate) fn clock_delay(second: u32, nanos: u32, per_second: bool) -> Duration {
    let into_second = Duration::from_nanos(nanos as u64);
    let whole = if per_second { 1 } else { 60 - second.min(59) as u64 };
    Duration::from_secs(whole).saturating_sub(into_second) + Duration::from_millis(2)
}

// ---- /proc ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

/// The aggregate `cpu ` line of `/proc/stat`. Idle counts iowait as idle; the
/// guest columns are already inside user/nice, so only the first eight count.
pub(crate) fn parse_cpu_stat(text: &str) -> Option<CpuTimes> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line.split_whitespace().skip(1).take(8).map(|f| f.parse().ok()).collect::<Option<_>>()?;
    if fields.len() < 4 {
        return None;
    }
    let idle = fields[3] + fields.get(4).copied().unwrap_or(0);
    Some(CpuTimes { idle, total: fields.iter().sum() })
}

/// Percent busy between two samples; 0 when no time passed or a counter went backwards.
pub(crate) fn cpu_usage_percent(prev: CpuTimes, cur: CpuTimes) -> f32 {
    let (Some(total), Some(idle)) = (cur.total.checked_sub(prev.total), cur.idle.checked_sub(prev.idle)) else {
        return 0.0;
    };
    if total == 0 {
        return 0.0;
    }
    (total.saturating_sub(idle) as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemInfo {
    pub total_kib: u64,
    pub available_kib: u64,
}

pub(crate) fn parse_meminfo(text: &str) -> Option<MemInfo> {
    let field = |name: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(name))?
            .trim_start_matches(':')
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total_kib = field("MemTotal")?;
    let available_kib = field("MemAvailable")?;
    (total_kib > 0).then_some(MemInfo { total_kib, available_kib })
}

impl MemInfo {
    pub(crate) fn used_kib(&self) -> u64 {
        self.total_kib.saturating_sub(self.available_kib)
    }

    pub(crate) fn used_percent(&self) -> f32 {
        (self.used_kib() as f32 / self.total_kib as f32 * 100.0).clamp(0.0, 100.0)
    }

    pub(crate) fn used_gib(&self) -> f32 {
        self.used_kib() as f32 / (1024.0 * 1024.0)
    }
}

/// Replaces each `{name}` with its value; unknown placeholders stay as written.
pub(crate) fn fill_template(format: &str, values: &[(&str, String)]) -> String {
    let mut out = format.to_owned();
    for (name, value) in values {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

// ---- shared scene pieces ----

const KEY_TEXT: u64 = 1;
pub(crate) const KEY_TRACK: u64 = 2;
pub(crate) const KEY_FILL: u64 = 3;
const KEY_ICON: u64 = 4;
const ICON_GAP: f32 = 4.0;
const LEVEL_BAR_HEIGHT: f32 = 2.0;
const LEVEL_BAR_MARGIN: f32 = 3.0;

fn text_item(scene: &mut BarScene, key: u64, x: f32, y: f32, size: (f32, f32), text: String, ctx: &ModuleContext) {
    text_item_colored(scene, key, x, y, size, text, ctx, ctx.palette.text);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn text_item_colored(scene: &mut BarScene, key: u64, x: f32, y: f32, size: (f32, f32), text: String, ctx: &ModuleContext, color: Rgba) {
    scene.push_text(key, LocalRect::new(x, y, size.0, size.1), &text, ctx.font, color);
}

/// The HDR peak luminance of a level bar's fill, from `level_bar_nits` and
/// `level_bar_nits_track`.
#[derive(Clone, Copy)]
pub(crate) struct LevelBarGlow {
    nits: Option<f32>,
    track: bool,
}

impl LevelBarGlow {
    pub(crate) fn new(nits: Option<f32>, track: bool) -> Self {
        Self { nits, track }
    }

    /// `level` is 0..=1. Tracking runs from the bar's white at 0 up to the peak
    /// at 1.
    pub(crate) fn nits_at(self, level: f32, white: f32) -> Option<f32> {
        let peak = self.nits?;
        if !self.track {
            return Some(peak);
        }
        Some(white + (peak - white).max(0.0) * level)
    }
}

/// When a level-bar module's value crosses a threshold, its text and bar take
/// a different color.
#[derive(Clone, Copy)]
pub(crate) struct Emphasis {
    above: Option<f32>,
    color: Option<Rgba>,
}

impl Emphasis {
    pub(crate) fn new(above: Option<f32>, color: Option<smithay::backend::renderer::Color32F>) -> Self {
        Self { above, color: color.map(color32_to_rgba) }
    }

    /// The emphasis color if `percent` is above the threshold.
    pub(crate) fn color_at(self, percent: Option<f32>, ctx: &ModuleContext) -> Option<Rgba> {
        let (above, percent) = (self.above?, percent?);
        (percent > above).then(|| self.color.unwrap_or(ctx.palette.accent))
    }
}

pub(crate) fn color32_to_rgba(c: smithay::backend::renderer::Color32F) -> Rgba {
    [c.r(), c.g(), c.b(), c.a()]
}

/// The color for the reported class; `stale` outranks the others.
pub(crate) fn class_color(
    reported: &[String],
    colors: &std::collections::BTreeMap<String, smithay::backend::renderer::Color32F>,
) -> Option<Rgba> {
    let stale = reported.iter().find(|c| *c == "stale");
    stale.into_iter().chain(reported.iter()).find_map(|c| colors.get(c)).map(|c| color32_to_rgba(*c))
}

pub(crate) fn expand_icon_path(path: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(crate::bar_custom::expand_tilde(path, &std::env::var("HOME").unwrap_or_default()))
}

/// Draws the icon at `path` in `rect` (square). `text_tint` is the module's current text color,
/// used unless `color` says otherwise.
pub(crate) fn push_icon(scene: &mut BarScene, key: u64, rect: LocalRect, path: &std::path::Path, color: crate::config::BarIconColor, text_tint: Rgba) {
    use crate::bar_icons::{register, IconSource};
    use crate::config::BarIconColor;
    let source = match color {
        BarIconColor::Original => IconSource::File(path.to_owned()),
        BarIconColor::Text | BarIconColor::Fixed(_) => {
            let c = if let BarIconColor::Fixed(c) = color { color32_to_rgba(c) } else { text_tint };
            IconSource::Tinted { path: path.to_owned(), rgba: c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8) }
        }
    };
    scene.push(key, rect, ItemKind::Icon { image: register(source), size: rect.w });
}

/// How a level-bar module is drawn, shared by cpu, memory and custom modules.
struct PercentLook {
    level_bar: bool,
    glow: LevelBarGlow,
    emphasis: Emphasis,
    /// A color that outranks emphasis (a custom module's `class` color).
    override_color: Option<Rgba>,
}

/// A percentage read-out: a single line of text and, optionally, a thin level
/// bar under it whose fill width tweens as the percentage moves. The text and
/// bar share one color: the override, else the emphasis color while `percent`
/// is above the threshold, else the bar's text and accent colors.
fn percent_scene(
    ctx: &ModuleContext,
    edge: &EdgeInfo,
    length: f32,
    text: String,
    percent: Option<f32>,
    look: &PercentLook,
    align: TextAlign,
) -> BarScene {
    let (level_bar, glow) = (look.level_bar, look.glow);
    let tint = look.override_color.or_else(|| look.emphasis.color_at(percent, ctx));
    let percent = percent.unwrap_or(0.0);
    let mut scene = BarScene::default();
    let size = ctx.text.measure(&text, ctx.font);
    let (x, y) = match edge.orientation {
        Orientation::Horizontal => (align_offset(length, size.0, align), (edge.thickness - size.1) / 2.0),
        Orientation::Vertical => ((edge.thickness - size.0) / 2.0, (length - size.1) / 2.0),
    };
    if !text.is_empty() {
        text_item_colored(&mut scene, KEY_TEXT, x, y, size, text, ctx, tint.unwrap_or(ctx.palette.text));
    }
    if level_bar {
        let (bx, bw) = match edge.orientation {
            Orientation::Horizontal => (0.0, length),
            Orientation::Vertical => (x, size.0),
        };
        let by = match edge.orientation {
            Orientation::Horizontal => edge.thickness - LEVEL_BAR_MARGIN - LEVEL_BAR_HEIGHT,
            Orientation::Vertical => y + size.1 + 1.0,
        };
        let radii = [LEVEL_BAR_HEIGHT / 2.0; 4];
        let mut track = ctx.palette.muted;
        track[3] *= 0.3;
        scene.push(KEY_TRACK, LocalRect::new(bx, by, bw, LEVEL_BAR_HEIGHT), ItemKind::Shape { radii, color: track, nits: None });
        let level = percent.clamp(0.0, 100.0) / 100.0;
        scene.push(
            KEY_FILL,
            LocalRect::new(bx, by, bw * level, LEVEL_BAR_HEIGHT),
            ItemKind::Shape { radii, color: tint.unwrap_or(ctx.palette.accent), nits: glow.nits_at(level, ctx.palette.white_nits) },
        );
    }
    scene
}

/// Vertical text is centered across the bar and its length is its height, so
/// `min_chars` only matters horizontally.
fn percent_request(ctx: &ModuleContext, edge: &EdgeInfo, text: &str, level_bar: bool, min_chars: u32) -> f32 {
    let (w, h) = ctx.text.measure(text, ctx.font);
    match edge.orientation {
        Orientation::Horizontal => reserved_width(w, min_chars, ctx.text.measure("0", ctx.font).0),
        Orientation::Vertical if level_bar => h + 1.0 + LEVEL_BAR_HEIGHT,
        Orientation::Vertical => h,
    }
}

// ---- clock ----

struct ClockModule {
    cfg: BarClockConfig,
    menu: Vec<BarMenuEntry>,
}

impl ClockModule {
    /// HH then MM, in the 12 or 24 hour form the format uses.
    fn stacked(&self, t: &LocalTime) -> [String; 2] {
        let twelve = self.cfg.format.contains("%I") || self.cfg.format.contains("%-I") || self.cfg.format.contains("%p");
        [format_clock(if twelve { "%I" } else { "%H" }, t), format_clock("%M", t)]
    }
}

impl BarModule for ClockModule {
    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        match edge.orientation {
            Orientation::Horizontal => ctx.text.measure(&format_clock(&self.cfg.format, &ctx.wall.local), ctx.font).0,
            Orientation::Vertical => {
                let [h, m] = self.stacked(&ctx.wall.local);
                ctx.text.measure(&h, ctx.font).1 + ctx.text.measure(&m, ctx.font).1
            }
        }
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let mut scene = BarScene::default();
        match edge.orientation {
            Orientation::Horizontal => {
                let text = format_clock(&self.cfg.format, &ctx.wall.local);
                let size = ctx.text.measure(&text, ctx.font);
                text_item(&mut scene, KEY_TEXT, 0.0, (edge.thickness - size.1) / 2.0, size, text, ctx);
            }
            Orientation::Vertical => {
                let lines = self.stacked(&ctx.wall.local);
                let sizes = lines.each_ref().map(|l| ctx.text.measure(l, ctx.font));
                let total = sizes[0].1 + sizes[1].1;
                let mut y = (length - total) / 2.0;
                for (i, (line, size)) in lines.into_iter().zip(sizes).enumerate() {
                    text_item(&mut scene, KEY_TEXT + i as u64, (edge.thickness - size.0) / 2.0, y, size, line, ctx);
                    y += size.1;
                }
            }
        }
        scene
    }

    fn next_tick(&self, ctx: &ModuleContext) -> Option<Instant> {
        let per_second = shows_seconds(&self.cfg.format);
        Some(ctx.now + clock_delay(ctx.wall.local.second, ctx.wall.nanos, per_second))
    }

    fn tooltip(&self, ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        Some(format_clock("%A, %B %-d%o %Y", &ctx.wall.local))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        right_click_menu(event, &self.menu)
    }
}

// ---- cpu ----

struct CpuModule {
    cfg: BarCpuConfig,
    menu: Vec<BarMenuEntry>,
    prev: Option<CpuTimes>,
    usage: f32,
    due: Option<Instant>,
    align: TextAlign,
}

impl CpuModule {
    fn new(cfg: BarCpuConfig, menu: Vec<BarMenuEntry>) -> Self {
        Self { cfg, menu, prev: None, usage: 0.0, due: None, align: TextAlign::Start }
    }

    fn label(&self, orientation: Orientation) -> String {
        let usage = format!("{}", self.usage.round() as u32);
        match orientation {
            Orientation::Horizontal => fill_template(&self.cfg.format, &[("usage", usage)]),
            Orientation::Vertical => usage,
        }
    }
}

impl BarModule for CpuModule {
    fn set_text_align(&mut self, align: TextAlign) {
        self.align = align;
    }

    fn tick(&mut self, ctx: &ModuleContext) {
        let cur = std::fs::read_to_string("/proc/stat").ok().as_deref().and_then(parse_cpu_stat);
        if let (Some(prev), Some(cur)) = (self.prev, cur) {
            self.usage = cpu_usage_percent(prev, cur);
        }
        let warming = self.prev.is_none();
        self.prev = cur.or(self.prev);
        // The first delta needs a second sample; take it soon rather than after a full interval.
        let wait = if warming { Duration::from_millis(250) } else { Duration::from_millis(self.cfg.interval_ms) };
        self.due = Some(ctx.now + wait);
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        percent_request(ctx, edge, &self.label(edge.orientation), self.cfg.level_bar, self.cfg.min_chars)
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        percent_scene(ctx, edge, length, self.label(edge.orientation), Some(self.usage), &PercentLook { level_bar: self.cfg.level_bar, glow: LevelBarGlow::new(self.cfg.level_bar_nits, self.cfg.level_bar_nits_track), emphasis: Emphasis::new(self.cfg.emphasis_above, self.cfg.emphasis_color), override_color: None }, self.align)
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        self.due
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        Some(format!("CPU {}%", self.usage.round() as u32))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        right_click_menu(event, &self.menu)
    }
}

// ---- memory ----

struct MemoryModule {
    cfg: BarMemoryConfig,
    menu: Vec<BarMenuEntry>,
    info: Option<MemInfo>,
    due: Option<Instant>,
    align: TextAlign,
}

impl MemoryModule {
    fn new(cfg: BarMemoryConfig, menu: Vec<BarMenuEntry>) -> Self {
        Self { cfg, menu, info: None, due: None, align: TextAlign::Start }
    }

    fn percent(&self) -> f32 {
        self.info.map_or(0.0, |i| i.used_percent())
    }

    fn label(&self, orientation: Orientation) -> String {
        let percent = format!("{}", self.percent().round() as u32);
        match orientation {
            Orientation::Horizontal => fill_template(
                &self.cfg.format,
                &[
                    ("used", format!("{:.1}", self.info.map_or(0.0, |i| i.used_gib()))),
                    ("percentage", percent),
                ],
            ),
            Orientation::Vertical => percent,
        }
    }
}

impl BarModule for MemoryModule {
    fn set_text_align(&mut self, align: TextAlign) {
        self.align = align;
    }

    fn tick(&mut self, ctx: &ModuleContext) {
        self.info = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .as_deref()
            .and_then(parse_meminfo)
            .or(self.info);
        self.due = Some(ctx.now + Duration::from_millis(self.cfg.interval_ms));
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        percent_request(ctx, edge, &self.label(edge.orientation), self.cfg.level_bar, self.cfg.min_chars)
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        percent_scene(ctx, edge, length, self.label(edge.orientation), Some(self.percent()), &PercentLook { level_bar: self.cfg.level_bar, glow: LevelBarGlow::new(self.cfg.level_bar_nits, self.cfg.level_bar_nits_track), emphasis: Emphasis::new(self.cfg.emphasis_above, self.cfg.emphasis_color), override_color: None }, self.align)
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        self.due
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        let info = self.info?;
        Some(format!("Memory {:.1} / {:.1} GiB", info.used_gib(), info.total_kib as f32 / (1024.0 * 1024.0)))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        right_click_menu(event, &self.menu)
    }
}

// ---- volume ----

const VOLUME_KEY_ICON: u64 = 10;
const VOLUME_KEY_PERCENT: u64 = 11;
const VOLUME_ICON_GAP: f32 = 6.0;
const VOLUME_BAR_LENGTH_H: f32 = 56.0;
const VOLUME_BAR_LENGTH_V: f32 = 36.0;
const VOLUME_BAR_THICKNESS: f32 = 4.0;
const VOLUME_VERTICAL_GAP: f32 = 2.0;
const VOLUME_MUTED_ALPHA: f32 = 0.6;
/// How long a local change outranks the server's report, so a burst of
/// wheel steps is not undone by the events of the earlier ones.
const VOLUME_HOLD: Duration = Duration::from_millis(400);

struct VolumeModule {
    cfg: BarVolumeConfig,
    menu: Vec<BarMenuEntry>,
    snap: crate::bar_audio::AudioState,
    shown: f32,
    muted: bool,
    /// Latest user-chosen volume and when it stops outranking the server.
    target: Option<(f32, Instant)>,
    mute_hold: Option<Instant>,
}

impl VolumeModule {
    fn new(cfg: BarVolumeConfig, menu: Vec<BarMenuEntry>) -> Self {
        crate::bar_audio::ensure_started();
        Self { cfg, menu, snap: Default::default(), shown: 0.0, muted: false, target: None, mute_hold: None }
    }

    fn icon(&self) -> &'static str {
        if !self.snap.available || self.muted {
            return "\u{f075f}";
        }
        match self.shown {
            v if v < 34.0 => "\u{f057f}",
            v if v < 67.0 => "\u{f0580}",
            _ => "\u{f057e}",
        }
    }

    fn level(&self) -> f32 {
        (self.shown / self.cfg.max_volume.max(100.0)).clamp(0.0, 1.0)
    }

    fn percent_text(&self, orientation: Orientation) -> String {
        if !self.snap.available {
            return "--".to_owned();
        }
        let n = self.shown.round() as u32;
        match orientation {
            Orientation::Horizontal => format!("{n}%"),
            Orientation::Vertical => n.to_string(),
        }
    }

    fn dimmed(&self) -> bool {
        self.muted || !self.snap.available
    }

    fn colors(&self, ctx: &ModuleContext) -> (Rgba, Rgba) {
        if self.dimmed() {
            let mut c = self.cfg.muted_color.map_or(ctx.palette.muted, color32_to_rgba);
            c[3] *= VOLUME_MUTED_ALPHA;
            (c, c)
        } else {
            (ctx.palette.text, ctx.palette.accent)
        }
    }

}

impl BarModule for VolumeModule {
    fn tick(&mut self, ctx: &ModuleContext) {
        self.snap = crate::bar_audio::snapshot();
        if self.mute_hold.is_some_and(|t| t > ctx.now) {
        } else {
            self.mute_hold = None;
            self.muted = self.snap.muted;
        }
        if let Some((target, until)) = self.target {
            if until > ctx.now && (self.snap.volume - target).abs() >= 1.0 {
                return;
            }
            self.target = None;
        }
        self.shown = self.snap.volume;
    }

    fn uses_audio(&self) -> bool {
        true
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        let icon = ctx.text.measure("\u{f057e}", ctx.font);
        match edge.orientation {
            Orientation::Horizontal => {
                let mut w = icon.0 + VOLUME_ICON_GAP + VOLUME_BAR_LENGTH_H;
                if self.cfg.show_percent {
                    w += VOLUME_ICON_GAP + ctx.text.measure("100%", ctx.font).0;
                }
                w
            }
            Orientation::Vertical => {
                let mut h = icon.1 + VOLUME_VERTICAL_GAP + VOLUME_BAR_LENGTH_V;
                if self.cfg.show_percent {
                    h += VOLUME_VERTICAL_GAP + ctx.text.measure("100", ctx.font).1;
                }
                h
            }
        }
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let mut scene = BarScene::default();
        let (text_color, bar_color) = self.colors(ctx);
        let icon = self.icon();
        let icon_size = ctx.text.measure(icon, ctx.font);
        let level = self.level();
        let radii = [VOLUME_BAR_THICKNESS / 2.0; 4];
        let mut track = ctx.palette.muted;
        track[3] *= 0.3;
        let nits = if self.dimmed() { None } else { LevelBarGlow::new(self.cfg.level_bar_nits, self.cfg.level_bar_nits_track).nits_at(level, ctx.palette.white_nits) };
        let percent = self.cfg.show_percent.then(|| self.percent_text(edge.orientation));
        match edge.orientation {
            Orientation::Horizontal => {
                let wide = ctx.text.measure("\u{f057e}", ctx.font).0;
                let percent_w = percent.as_ref().map_or(0.0, |t| VOLUME_ICON_GAP + ctx.text.measure(t, ctx.font).0);
                // The bar takes whatever the icon and the number leave.
                let bar_len = (length - wide - VOLUME_ICON_GAP - percent_w).max(0.0);
                text_item_colored(&mut scene, VOLUME_KEY_ICON, 0.0, (edge.thickness - icon_size.1) / 2.0, icon_size, icon.to_owned(), ctx, text_color);
                let bx = wide + VOLUME_ICON_GAP;
                let by = (edge.thickness - VOLUME_BAR_THICKNESS) / 2.0;
                scene.push(KEY_TRACK, LocalRect::new(bx, by, bar_len, VOLUME_BAR_THICKNESS), ItemKind::Shape { radii, color: track, nits: None });
                scene.push(KEY_FILL, LocalRect::new(bx, by, bar_len * level, VOLUME_BAR_THICKNESS), ItemKind::Shape { radii, color: bar_color, nits });
                if let Some(text) = percent {
                    let size = ctx.text.measure(&text, ctx.font);
                    text_item_colored(&mut scene, VOLUME_KEY_PERCENT, bx + bar_len + VOLUME_ICON_GAP, (edge.thickness - size.1) / 2.0, size, text, ctx, text_color);
                }
            }
            Orientation::Vertical => {
                let percent_h = percent.as_ref().map_or(0.0, |t| VOLUME_VERTICAL_GAP + ctx.text.measure(t, ctx.font).1);
                let wide_h = ctx.text.measure("\u{f057e}", ctx.font).1;
                // The bar takes whatever the icon and the number leave of the length.
                let bar_len = (length - wide_h - VOLUME_VERTICAL_GAP - percent_h).max(0.0);
                let mut y = 0.0;
                text_item_colored(&mut scene, VOLUME_KEY_ICON, (edge.thickness - icon_size.0) / 2.0, y, icon_size, icon.to_owned(), ctx, text_color);
                y += wide_h + VOLUME_VERTICAL_GAP;
                let bx = (edge.thickness - VOLUME_BAR_THICKNESS) / 2.0;
                scene.push(KEY_TRACK, LocalRect::new(bx, y, VOLUME_BAR_THICKNESS, bar_len), ItemKind::Shape { radii, color: track, nits: None });
                let fill = bar_len * level;
                scene.push(KEY_FILL, LocalRect::new(bx, y + bar_len - fill, VOLUME_BAR_THICKNESS, fill), ItemKind::Shape { radii, color: bar_color, nits });
                if let Some(text) = percent {
                    let size = ctx.text.measure(&text, ctx.font);
                    text_item_colored(&mut scene, VOLUME_KEY_PERCENT, (edge.thickness - size.0) / 2.0, y + bar_len + VOLUME_VERTICAL_GAP, size, text, ctx, text_color);
                }
            }
        }
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        match (self.target.map(|t| t.1), self.mute_hold) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        if !self.snap.available {
            return Some("Audio server unavailable".to_owned());
        }
        let state = if self.muted { ", muted" } else { "" };
        Some(format!("{}\n{}%{state}", self.snap.description, self.shown.round() as u32))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        if !self.snap.available {
            return right_click_menu(event, &self.menu);
        }
        match event {
            ModuleEvent::Scroll { up, .. } => {
                let delta = if *up { self.cfg.step } else { -self.cfg.step };
                self.shown = (self.shown + delta).clamp(0.0, self.cfg.max_volume);
                self.target = Some((self.shown, Instant::now() + VOLUME_HOLD));
                crate::bar_audio::set_volume(self.shown);
                None
            }
            ModuleEvent::Click { button: ClickButton::Left, .. } => {
                self.muted = !self.muted;
                self.mute_hold = Some(Instant::now() + VOLUME_HOLD);
                crate::bar_audio::toggle_mute();
                None
            }
            ModuleEvent::Click { button: ClickButton::Right, .. } => {
                let items = self
                    .snap
                    .sinks
                    .iter()
                    .enumerate()
                    .map(|(i, sink)| MenuItem {
                        id: i as i32,
                        label: if sink.description.is_empty() { sink.name.clone() } else { sink.description.clone() },
                        kind: MenuItemKind::Radio { checked: sink.name == self.snap.default_sink },
                        enabled: true,
                        children: Vec::new(),
                        icon: None,
                    })
                    .collect::<Vec<_>>();
                menu_action(MenuSource::Volume, items, &self.menu)
            }
            _ => None,
        }
    }
}

// ---- custom command ----

struct CustomModule {
    instance: String,
    cfg: BarCustomConfig,
    icon: Option<std::path::PathBuf>,
    /// The last output the command printed.
    output: CustomOutput,
    align: TextAlign,
}

impl CustomModule {
    /// The `classes` color for the reported class; `stale` outranks the others.
    fn class_color(&self) -> Option<Rgba> {
        class_color(&self.output.classes, &self.cfg.classes)
    }

    /// Room the icon takes along the bar's axis, with its gap to the text.
    fn icon_room(&self, ctx: &ModuleContext) -> f32 {
        if self.icon.is_none() {
            return 0.0;
        }
        let side = ctx.text.measure("0", ctx.font).1;
        side + if self.output.text.is_empty() { 0.0 } else { ICON_GAP }
    }

    fn look(&self) -> PercentLook {
        PercentLook {
            level_bar: self.cfg.level_bar,
            glow: LevelBarGlow::new(self.cfg.level_bar_nits, self.cfg.level_bar_nits_track),
            emphasis: Emphasis::new(self.cfg.emphasis_above, self.cfg.emphasis_color),
            override_color: self.class_color(),
        }
    }
}

impl BarModule for CustomModule {
    fn set_text_align(&mut self, align: TextAlign) {
        self.align = align;
    }

    fn tick(&mut self, ctx: &ModuleContext) {
        if let Some(output) = ctx.custom.latest(&self.instance) {
            self.output = output.clone();
        }
    }

    fn custom_instance(&self) -> Option<&str> {
        Some(&self.instance)
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        self.icon_room(ctx) + percent_request(ctx, edge, &self.output.text, self.cfg.level_bar, self.cfg.min_chars)
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let look = self.look();
        let room = self.icon_room(ctx);
        let area = (length - room).max(0.0);
        let mut scene = percent_scene(ctx, edge, area, self.output.text.clone(), self.output.percentage, &look, self.align);
        let Some(path) = &self.icon else { return scene };
        let side = ctx.text.measure("0", ctx.font).1;
        let tint = look.override_color.or_else(|| look.emphasis.color_at(self.output.percentage, ctx)).unwrap_or(ctx.palette.text);
        let rect = match edge.orientation {
            Orientation::Horizontal => {
                scene.translate(room, 0.0);
                // The icon rides the text's leading side when the text is pushed toward the end.
                let lead = align_offset(area, ctx.text.measure(&self.output.text, ctx.font).0, self.align);
                LocalRect::new(lead, (edge.thickness - side) / 2.0, side, side)
            }
            Orientation::Vertical => {
                scene.translate(0.0, room);
                LocalRect::new((edge.thickness - side) / 2.0, 0.0, side, side)
            }
        };
        push_icon(&mut scene, KEY_ICON, rect, path, self.cfg.icon_color, tint);
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        None
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        self.output.tooltip.clone()
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        let command = match event {
            ModuleEvent::Hover { .. } => return None,
            ModuleEvent::Click { button: ClickButton::Left, .. } => &self.cfg.on_click,
            ModuleEvent::Click { button: ClickButton::Right, .. } => {
                if self.cfg.on_click_right.is_none() && !self.output.menu.is_empty() {
                    return Some(ModuleAction::OpenMenu {
                        source: MenuSource::Custom { instance: self.instance.clone() },
                        items: self.output.menu.clone(),
                        user: Vec::new(),
                    });
                }
                &self.cfg.on_click_right
            }
            ModuleEvent::Click { button: ClickButton::Middle, .. } => &self.cfg.on_click_middle,
            ModuleEvent::Scroll { up: true, .. } => &self.cfg.on_scroll_up,
            ModuleEvent::Scroll { up: false, .. } => &self.cfg.on_scroll_down,
        };
        let home = std::env::var("HOME").unwrap_or_default();
        command.as_ref().map(|c| ModuleAction::Spawn(crate::bar_custom::expand_tilde(c, &home)))
    }
}

#[cfg(test)]
#[path = "bar_modules_tests.rs"]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use smithay::input::keyboard::{
    xkb::{keysym_from_name, KEYSYM_NO_FLAGS},
    ModifiersState,
};
use smithay::backend::renderer::Color32F;
use smithay::utils::Transform;

use crate::input::NavAction;

#[path = "config_loader.rs"]
mod config_loader;

/// Built-in fallback, used when no user config exists or one fails to parse.
/// Also serves as the copy-paste reference at `config/default/`.
///
/// Split across files the same way a user's config is, and merged through the
/// real loader rather than concatenated: a bare top-level key (`startup`,
/// `sdr_white_nits`) appearing after another file's `[section]` header would
/// silently parse as a member of that section. Merging also means every test
/// that touches the defaults exercises the merge path.
const DEFAULT_PARTS: [(&str, &str); 4] = [
    ("decoration.toml", include_str!("../config/default/decoration.toml")),
    ("input.toml", include_str!("../config/default/input.toml")),
    ("layout.toml", include_str!("../config/default/layout.toml")),
    ("startup.toml", include_str!("../config/default/startup.toml")),
];

/// The built-in defaults as one merged table. Panics on failure: these files
/// are compiled in, so a problem here is a build-time mistake, not user input.
fn default_config_table() -> toml::Table {
    let parsed: Vec<(&str, toml::Table)> = DEFAULT_PARTS
        .iter()
        .map(|(name, text)| {
            (*name, toml::from_str(text).unwrap_or_else(|e| panic!("built-in {name} must parse: {e}")))
        })
        .collect();
    config_loader::merge_parsed(&parsed)
        .unwrap_or_else(|e| panic!("built-in defaults must merge: {e}"))
        .0
}

/// The built-in defaults, resolved.
fn default_raw_config() -> RawConfig {
    config_loader::deserialize_merged(default_config_table())
        .unwrap_or_else(|e| panic!("built-in defaults must deserialize: {e}"))
}

thread_local! {
    /// Problems noticed while parsing the config, drained by the caller after a
    /// `load`/`reload` so they can be surfaced to the user rather than only logged.
    ///
    /// A thread-local rather than a threaded-through `&mut Vec` because the parse
    /// helpers (`parse_chord`, `parse_mode`, `parse_color_or`, ...) are free
    /// functions called from deep inside `resolve`, and every one of them is a
    /// place where a typo silently drops a setting. Both `load` and `reload` run
    /// entirely on the compositor thread, so there is no cross-thread interleaving
    /// to worry about.
    static DIAGNOSTICS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Record a config problem: logged exactly as before, *and* kept for the user.
///
/// Every caller is a spot where the config asked for something we could not honor
/// and we fell back instead -- which is precisely the class of failure that used
/// to vanish into the log.
pub(crate) fn note_config_problem(message: String) {
    tracing::warn!("{message}");
    DIAGNOSTICS.with(|d| d.borrow_mut().push(message));
}

/// Take everything noted since the last drain. Call once after `load`/`reload`.
pub(crate) fn take_config_diagnostics() -> Vec<String> {
    DIAGNOSTICS.with(|d| std::mem::take(&mut *d.borrow_mut()))
}

/// Where config problems are surfaced, beyond always being logged.
///
/// Defaults to `Osd` because a status bar is not guaranteed to exist, let alone to
/// have somewhere to put a notification -- whereas a desktop notification is the
/// one channel a fresh install can reasonably assume.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConfigErrorSink {
    /// `notify-send`, if it and a notification daemon are present.
    #[default]
    Osd,
    /// A `config_error` message pushed to every IPC subscriber (see ipc.rs).
    Ipc,
    Both,
    /// Log only -- the pre-existing behavior.
    Silent,
}

impl ConfigErrorSink {
    fn osd(self) -> bool {
        matches!(self, ConfigErrorSink::Osd | ConfigErrorSink::Both)
    }
    fn ipc(self) -> bool {
        matches!(self, ConfigErrorSink::Ipc | ConfigErrorSink::Both)
    }
}

/// Resolved `[diagnostics]` section.
#[derive(Clone, Copy, Debug)]
pub struct DiagnosticsConfig {
    pub config_errors: ConfigErrorSink,
    /// Seconds the main loop may go without dispatching before the watchdog aborts; 0 = off.
    pub watchdog_secs: u64,
}

const DEFAULT_WATCHDOG_SECS: u64 = 10;

impl Default for DiagnosticsConfig {
    fn default() -> Self {
        Self { config_errors: ConfigErrorSink::default(), watchdog_secs: DEFAULT_WATCHDOG_SECS }
    }
}

impl DiagnosticsConfig {
    pub fn wants_osd(&self) -> bool {
        self.config_errors.osd()
    }
    pub fn wants_ipc(&self) -> bool {
        self.config_errors.ipc()
    }
}

// Optional section: a config omitting `[diagnostics]` parses fine and gets `Osd`.
#[derive(Deserialize)]
struct RawDiagnostics {
    #[serde(default)]
    config_errors: ConfigErrorSink,
    #[serde(default = "default_watchdog_secs")]
    watchdog_secs: u64,
}

fn default_watchdog_secs() -> u64 {
    DEFAULT_WATCHDOG_SECS
}

impl Default for RawDiagnostics {
    fn default() -> Self {
        Self { config_errors: ConfigErrorSink::default(), watchdog_secs: DEFAULT_WATCHDOG_SECS }
    }
}

/// Runtime configuration, resolved from `config.toml` (or the built-in default).
/// Chords have already been parsed into concrete modifier/keysym matches here --
/// the raw string form only exists during deserialization.
pub struct Config {
    pub visible_columns: usize,
    /// How config problems reach the user. Live/hot-reloadable, and deliberately
    /// swapped *before* the diagnostics from that same reload are reported, so
    /// changing the sink takes effect on the edit that changes it.
    pub diagnostics: DiagnosticsConfig,
    pub outer_gap: u32,
    pub inner_gap: u32,
    /// The global plain chords; per-device tables, virtual modifiers and gesture
    /// bindings are in `bindings`.
    pub keybinds: Vec<Keybind>,
    /// Per-device bindings, `[modifiers]` and gesture bindings; see `input_bindings.rs`.
    pub bindings: crate::input_bindings::InputBindings,
    /// Key remaps applied before XKB; see `remap.rs`. Live/hot-reloadable.
    pub remap: crate::remap::RemapConfig,
    pub animation_duration: Duration,
    /// Commands run once (via `sh -c`) after the compositor is up -- the Rubix
    /// equivalent of AwesomeWM's autorun. Fired once the Wayland socket is
    /// published, so children inherit WAYLAND_DISPLAY and get DISPLAY set to
    /// XWayland's display, which X clients can connect to before it is ready
    /// (see main.rs).
    pub startup: Vec<String>,
    /// Per-connector output placement, resolved from `[[output]]` entries.
    /// Empty when the user config omits the section (or has no entries) --
    /// the udev backend falls back to auto left-to-right layout in that case.
    pub outputs: Vec<OutputConfig>,
    /// Window placement rules, resolved from `[[rule]]` entries -- pins a
    /// matching window to an output and/or grid slot at spawn time. See
    /// `WindowRule` and `Config::window_placement_for`.
    pub window_rules: Vec<WindowRule>,
    /// Desktop wallpaper. Live/hot-reloadable, and also settable at runtime
    /// over IPC (`set_wallpaper`); see src/wallpaper.rs.
    pub wallpaper: WallpaperConfig,
    /// SDR white luminance (nits) fed to the HDR encode shader's
    /// `sdr_white_nits` uniform for `hdr = true` outputs. Live/hot-reloadable;
    /// also adjustable at runtime via the IncreaseSdrWhite/DecreaseSdrWhite
    /// keybinds (see RubixState::sdr_white_nits, the actual live value the
    /// render path reads -- this field only seeds/reseeds it). Always in
    /// [80, 300], clamped here at resolve time.
    pub sdr_white_nits: f32,

    /// Hovering a window gives it keyboard focus. Live/hot-reloadable, and also
    /// flippable at runtime via the ToggleFocusFollowsMouse keybind (see
    /// RubixState::focus_follows_mouse, the live value the input path reads --
    /// this field only seeds/reseeds it).
    pub focus_follows_mouse: bool,

    /// A keyboard/IPC-initiated focus change warps the pointer to the centre
    /// of the newly focused window. Live/hot-reloadable, and also flippable at
    /// runtime via the ToggleMouseFollowsFocus keybind (see
    /// RubixState::mouse_follows_focus, the live value the input path reads --
    /// this field only seeds/reseeds it). The counterpart to
    /// focus_follows_mouse, not a replacement for it.
    pub mouse_follows_focus: bool,

    /// Border appearance. Live/hot-reloadable like the rest of the config;
    /// the render path reads it fresh every frame.
    pub decoration: DecorationConfig,

    /// Self-contained idle screen-off timer -- Rubix's own DPMS-equivalent,
    /// independent of any external daemon (gestureControl, swayidle, ...).
    /// Live/hot-reloadable: `RubixState::reload_config` re-arms the idle
    /// timer against the new `screen_off_seconds` immediately.
    pub idle: IdleConfig,
    /// `[lock]`: what a locked session (ext-session-lock) shows. Live/hot-reloadable.
    pub lock: LockConfig,

    /// Which layer-shell surfaces stay visible above an exclusive fullscreen window.
    pub fullscreen: FullscreenConfig,

    /// Live theme extraction: a contrast-solved palette derived from the
    /// active wallpaper and re-derived whenever it changes. Off by default --
    /// see `ThemeConfig::enable`.
    pub theme: ThemeConfig,

    /// Compositor-drawn status bar. Off by default -- see `BarConfig::enabled`.
    pub bar: BarConfig,
    /// Offscreen-content lines drawn in the outer gap. On by default.
    pub indicators: IndicatorsConfig,
    /// The marks showing where you are in a stacked group. On by default.
    pub stack_indicator: StackIndicatorConfig,
    /// The animation played when a stacked group's visible window changes.
    pub stack_animation: StackAnimationConfig,
    /// The learn/assign overlay (`ToggleLearn`): layout, colors and fonts.
    pub learn: LearnConfig,
}

/// How the visible window of a stacked group changes.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StackSwitch {
    /// The old top turns edge-on around its vertical centre line, then the new
    /// top turns in from the other side.
    #[default]
    Flip,
    /// The old top swings open around one vertical edge like a door, with the
    /// new top already in place behind it.
    Swing,
    /// Instant swap.
    None,
}

/// Progress curve of the stack-switch animation.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Easing {
    Linear,
    EaseOut,
    #[default]
    EaseInOut,
}

/// Resolved stack-switch animation knobs (`[animation]`, `stack_*` keys).
#[derive(Clone, Debug, PartialEq)]
pub struct StackAnimationConfig {
    pub stack_switch: StackSwitch,
    pub duration: Duration,
    pub easing: Easing,
    /// Camera distance as a multiple of the window's larger side.
    pub perspective: f32,
    /// How dark a window gets as it turns edge-on, 0.0-1.0.
    pub dim: f32,
}

/// Which edge of a stacked group's rect its marks sit along.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StackEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

/// Whether the marks sit in the gap just outside the group's rect or inside it.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StackPlacement {
    #[default]
    Gap,
    Inside,
}

/// Where along its edge the row of marks sits.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StackAlign {
    Start,
    #[default]
    Center,
    End,
}

/// Resolved `[stack_indicator]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackIndicatorConfig {
    pub enabled: bool,
    pub edge: StackEdge,
    pub placement: StackPlacement,
    pub align: StackAlign,
    /// Size of one mark along the edge, logical px.
    pub mark_length: u32,
    /// Size of one mark across the edge, logical px.
    pub mark_thickness: u32,
    /// Gap between neighboring marks, logical px.
    pub spacing: u32,
    /// Shift away from the group's edge, logical px: positive moves outward, negative inward.
    pub offset: i32,
    pub active_color: BarPaletteColor,
    pub inactive_color: BarPaletteColor,
    pub active_opacity: f32,
    pub inactive_opacity: f32,
}

/// A learn-overlay color: the popup surface, or a theme palette name or hex color.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LearnColor {
    Surface,
    Palette(BarPaletteColor),
}

impl LearnColor {
    fn parse(text: &str) -> Option<Self> {
        if text == "surface" {
            return Some(Self::Surface);
        }
        BarPaletteColor::parse(text).map(Self::Palette)
    }
}

/// Which outputs draw the learn overlay.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LearnOutput {
    /// The output the pointer is on.
    #[default]
    Pointer,
    All,
}

/// Resolved `[learn]`. Every length is logical px unless it says fraction.
#[derive(Debug, Clone, PartialEq)]
pub struct LearnConfig {
    pub output: LearnOutput,
    /// Panel size as fractions of the output.
    pub width: f32,
    pub height: f32,
    /// Where the panel sits when smaller than the output: 0 is left/top, 1 is right/bottom.
    pub align_x: f32,
    pub align_y: f32,
    pub padding: f32,
    pub corner_radius: f32,
    pub border_width: f32,
    /// Share of the panel's inner width given to the device picture.
    pub picture_fraction: f32,
    /// Most one schematic key unit may grow to.
    pub key_size: f32,
    pub key_gap: f32,
    pub key_radius: f32,
    pub row_padding: f32,
    /// Most list rows shown at once.
    pub max_rows: usize,
    /// `None` takes the bar's font.
    pub font: Option<String>,
    pub font_size: Option<f32>,
    /// Title text size relative to the body.
    pub title_scale: f32,
    pub backdrop_color: LearnColor,
    pub backdrop_opacity: f32,
    pub panel_color: LearnColor,
    pub border_color: LearnColor,
    pub text_color: LearnColor,
    pub muted_color: LearnColor,
    pub key_color: LearnColor,
    pub key_opacity: f32,
    pub highlight_color: LearnColor,
    pub highlight_opacity: f32,
    /// Color of the Remap, Modifier and Typing group labels.
    pub role_color: LearnColor,
    /// The live depth meter drawn on the selected analog key, and the mark for the last press's peak.
    pub meter_color: LearnColor,
    pub meter_peak_color: LearnColor,
    /// Meter bar thickness in px.
    pub meter_thickness: f32,
    pub remap_label: String,
    pub modifier_label: String,
    pub typing_label: String,
}

impl Default for LearnConfig {
    fn default() -> Self {
        resolve_learn(RawLearn::default())
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct RawLearn {
    output: LearnOutput,
    width: f32,
    height: f32,
    align_x: f32,
    align_y: f32,
    padding: f32,
    corner_radius: f32,
    border_width: f32,
    picture_fraction: f32,
    key_size: f32,
    key_gap: f32,
    key_radius: f32,
    row_padding: f32,
    max_rows: usize,
    font: Option<String>,
    font_size: Option<f32>,
    title_scale: f32,
    backdrop_color: String,
    backdrop_opacity: f32,
    panel_color: String,
    border_color: String,
    text_color: String,
    muted_color: String,
    key_color: String,
    key_opacity: f32,
    highlight_color: String,
    highlight_opacity: f32,
    role_color: String,
    meter_color: String,
    meter_peak_color: String,
    meter_thickness: f32,
    remap_label: String,
    modifier_label: String,
    typing_label: String,
}

impl Default for RawLearn {
    fn default() -> Self {
        RawLearn {
            output: LearnOutput::default(),
            width: 0.8,
            height: 0.75,
            align_x: 0.5,
            align_y: 0.5,
            padding: 20.0,
            corner_radius: 14.0,
            border_width: 1.0,
            picture_fraction: 0.45,
            key_size: 56.0,
            key_gap: 5.0,
            key_radius: 7.0,
            row_padding: 5.0,
            max_rows: 10,
            font: None,
            font_size: None,
            title_scale: 1.3,
            backdrop_color: "#000000".to_string(),
            backdrop_opacity: 0.55,
            panel_color: "surface".to_string(),
            border_color: "muted".to_string(),
            text_color: "foreground".to_string(),
            muted_color: "muted".to_string(),
            key_color: "muted".to_string(),
            key_opacity: 0.25,
            highlight_color: "accent".to_string(),
            highlight_opacity: 0.3,
            role_color: "accent".to_string(),
            meter_color: "accent".to_string(),
            meter_peak_color: "foreground".to_string(),
            meter_thickness: 8.0,
            remap_label: "Remap".to_string(),
            modifier_label: "Modifier".to_string(),
            typing_label: "Typing".to_string(),
        }
    }
}

fn resolve_learn(raw: RawLearn) -> LearnConfig {
    let color = |field: &str, text: &str, fallback: LearnColor| {
        LearnColor::parse(text).unwrap_or_else(|| {
            note_config_problem(format!("learn.{field} {text:?} is not \"surface\", a theme color name or a hex color; using the default"));
            fallback
        })
    };
    let fraction = |v: f32, lo: f32, default: f32| if v.is_finite() { v.clamp(lo, 1.0) } else { default };
    let length = |v: f32, default: f32| if v.is_finite() { v.max(0.0) } else { default };
    let label = |text: String, default: &str| if text.trim().is_empty() { default.to_owned() } else { text };
    use BarPaletteColor::*;
    LearnConfig {
        output: raw.output,
        width: fraction(raw.width, 0.2, 0.8),
        height: fraction(raw.height, 0.2, 0.75),
        align_x: fraction(raw.align_x, 0.0, 0.5),
        align_y: fraction(raw.align_y, 0.0, 0.5),
        padding: length(raw.padding, 20.0),
        corner_radius: length(raw.corner_radius, 14.0),
        border_width: length(raw.border_width, 1.0),
        picture_fraction: fraction(raw.picture_fraction, 0.1, 0.45).min(0.8),
        key_size: length(raw.key_size, 56.0).max(8.0),
        key_gap: length(raw.key_gap, 5.0),
        key_radius: length(raw.key_radius, 7.0),
        row_padding: length(raw.row_padding, 5.0),
        max_rows: raw.max_rows.max(3),
        font: raw.font.filter(|f| !f.is_empty()),
        font_size: raw.font_size.filter(|s| s.is_finite() && *s > 0.0),
        title_scale: length(raw.title_scale, 1.3).max(0.5),
        backdrop_color: color("backdrop_color", &raw.backdrop_color, LearnColor::Palette(Fixed(Color32F::new(0.0, 0.0, 0.0, 1.0)))),
        backdrop_opacity: fraction(raw.backdrop_opacity, 0.0, 0.55),
        panel_color: color("panel_color", &raw.panel_color, LearnColor::Surface),
        border_color: color("border_color", &raw.border_color, LearnColor::Palette(Muted)),
        text_color: color("text_color", &raw.text_color, LearnColor::Palette(Foreground)),
        muted_color: color("muted_color", &raw.muted_color, LearnColor::Palette(Muted)),
        key_color: color("key_color", &raw.key_color, LearnColor::Palette(Muted)),
        key_opacity: fraction(raw.key_opacity, 0.0, 0.25),
        highlight_color: color("highlight_color", &raw.highlight_color, LearnColor::Palette(Accent)),
        highlight_opacity: fraction(raw.highlight_opacity, 0.0, 0.3),
        role_color: color("role_color", &raw.role_color, LearnColor::Palette(Accent)),
        meter_color: color("meter_color", &raw.meter_color, LearnColor::Palette(Accent)),
        meter_peak_color: color("meter_peak_color", &raw.meter_peak_color, LearnColor::Palette(Foreground)),
        meter_thickness: length(raw.meter_thickness, 8.0).max(1.0),
        remap_label: label(raw.remap_label, "Remap"),
        modifier_label: label(raw.modifier_label, "Modifier"),
        typing_label: label(raw.typing_label, "Typing"),
    }
}

/// Resolved `[indicators]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IndicatorsConfig {
    pub enabled: bool,
    /// Line thickness in logical pixels.
    pub width: u32,
    pub color: Color32F,
}

/// Which animation, if any, modulates a border ring.
///
/// `None` is not merely the default -- it is a distinct code path. A ring
/// whose effect is `None` produces a `RingInputs` with no time component, so
/// it compares equal frame to frame, reuses its cached element, and generates
/// no damage. Everything below is opt-in and costs nothing until it is asked
/// for.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BorderEffect {
    #[default]
    None,
    /// Sinusoidal swell, the whole ring in phase.
    Pulse,
    /// Like `Pulse` but weighted to dwell at the low end, so it reads as
    /// breathing rather than blinking.
    Breathing,
    /// A travelling wave running around the ring's perimeter.
    GradientFlow,
    /// A bright head chasing a decaying tail around the perimeter.
    Comet,
    /// Marching ants: dashes of `dash_length` separated by `dash_gap`, drifting
    /// clockwise along the border path. Gaps are transparent.
    Dashes,
}

/// How one screen edge takes part in the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Default)]
pub enum BarEdgeMode {
    /// Nothing is drawn on this edge.
    #[default]
    None,
    /// A lip that grows from an adjacent `Full` edge just far enough to finish
    /// the inner curve. Reserves nothing. Without a `Full` neighbour it is
    /// treated as `None`.
    Corner,
    /// The whole edge, reserving `thickness` of screen space.
    Full,
}

/// One edge of the cap, resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarEdge {
    pub mode: BarEdgeMode,
    /// Logical px. Only a `Full` edge uses it.
    pub thickness: u32,
    /// Logical px along the edge. `None` is "just far enough to finish the
    /// inner curve". Only a `Corner` edge uses it.
    pub lip_length: Option<u32>,
}

/// The cap's material: the subset of the window decoration material that has
/// a meaning for a fixed shape. The refraction look and blur radius stay the
/// decoration's global knobs, so cap and windows always match.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarMaterial {
    pub opacity: f32,
    pub backdrop_tonemap: bool,
    pub backdrop_blur: bool,
    pub refract: bool,
}

/// Module names in one edge's three slots, in draw order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarSlots {
    pub start: Vec<String>,
    pub center: Vec<String>,
    pub end: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarModuleLists {
    pub top: BarSlots,
    pub bottom: BarSlots,
    pub left: BarSlots,
    pub right: BarSlots,
}

impl BarModuleLists {
    pub(crate) fn for_edge(&self, edge: crate::bar_geometry::EdgeSide) -> &BarSlots {
        use crate::bar_geometry::EdgeSide;
        match edge {
            EdgeSide::Top => &self.top,
            EdgeSide::Bottom => &self.bottom,
            EdgeSide::Left => &self.left,
            EdgeSide::Right => &self.right,
        }
    }
}

/// The optional rounded backdrop behind each module.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarPill {
    pub color: Color32F,
    pub radius: f32,
    /// Logical px between a module's content and its pill's edge, along the bar.
    pub padding: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarStyle {
    /// `None` is the system monospace face.
    pub font: Option<String>,
    pub font_size: f32,
    /// Logical px kept clear around each module (outside its pill).
    pub padding: f32,
    /// Logical px between modules in a slot, and between slots.
    pub spacing: f32,
    /// Logical px between the ends of the edge and its outermost modules.
    pub edge_padding: f32,
    /// `None` takes the theme's foreground.
    pub text_color: Option<Color32F>,
    /// `None` takes the theme's accent.
    pub accent: Option<Color32F>,
    pub pill: Option<BarPill>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarClockConfig {
    pub format: String,
}

/// `[bar.layers]`: the active input layers.
#[derive(Clone, Debug, PartialEq)]
pub struct BarLayersConfig {
    /// Show `empty_label` while no layer is active, instead of hiding the module.
    pub show_when_empty: bool,
    pub empty_label: String,
    pub separator: String,
    /// Text shown for a layer, by layer name; unlisted layers show their name.
    pub labels: std::collections::BTreeMap<String, String>,
    /// Text color of a layer, by layer name; unlisted layers take the bar's text color.
    pub colors: std::collections::BTreeMap<String, BarPaletteColor>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarCpuConfig {
    pub interval_ms: u64,
    pub format: String,
    pub min_chars: u32,
    pub level_bar: bool,
    pub level_bar_nits: Option<f32>,
    pub level_bar_nits_track: bool,
    pub emphasis_above: Option<f32>,
    pub emphasis_color: Option<Color32F>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarMemoryConfig {
    pub interval_ms: u64,
    pub format: String,
    pub min_chars: u32,
    pub level_bar: bool,
    pub level_bar_nits: Option<f32>,
    pub level_bar_nits_track: bool,
    pub emphasis_above: Option<f32>,
    pub emphasis_color: Option<Color32F>,
}

/// Widest default cpu text: the gear, a space and "100%".
const DEFAULT_CPU_MIN_CHARS: u32 = 6;
/// Widest default memory text: the square, a space and "99.9G".
const DEFAULT_MEMORY_MIN_CHARS: u32 = 7;

/// A module's optional `size`, `min_size` and `max_size`: lengths along the
/// edge in logical px, applied to its size request by the runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModuleLength {
    pub size: Option<f32>,
    pub min: Option<f32>,
    pub max: Option<f32>,
}

impl ModuleLength {
    /// `size` fixes the length; otherwise the request is clamped to [min, max].
    pub(crate) fn apply(&self, request: f32) -> f32 {
        match self.size {
            Some(size) => size,
            None => request.max(self.min.unwrap_or(0.0)).min(self.max.unwrap_or(f32::INFINITY)),
        }
    }
}

/// `[bar.tray]`: the StatusNotifierItem tray.
#[derive(Clone, Debug, PartialEq)]
pub struct BarTrayConfig {
    /// Icon slots reserved along the edge, whatever the item count.
    pub slots: usize,
    /// Icon edge in logical px; `None` fits the bar's thickness.
    pub icon_size: Option<f32>,
    /// Item ids or titles that are never shown.
    pub hidden: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarVolumeConfig {
    pub step: f32,
    pub max_volume: f32,
    pub show_percent: bool,
    /// `None` takes the bar palette's muted color.
    pub muted_color: Option<Color32F>,
    pub level_bar_nits: Option<f32>,
    pub level_bar_nits_track: bool,
}

/// One `[[bar.<module>.menu]]` entry: a command, a toggle (with `status`), or a separator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarMenuEntry {
    pub label: String,
    pub exec: Option<String>,
    /// Exit code 0 means "on"; makes the entry a check item.
    pub status: Option<String>,
    /// Run instead of `exec` when the status is on.
    pub exec_off: Option<String>,
    pub separator: bool,
    /// A glob of network interfaces whose presence means "on", in place of `status` (VPN entries).
    pub interface: Option<String>,
}

/// One `[[bar.network.vpn]]` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct BarVpnConfig {
    pub name: String,
    pub status: Option<String>,
    pub connect: Option<String>,
    pub disconnect: Option<String>,
    pub interface: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarNetworkConfig {
    pub interval_ms: u64,
    pub ignore_interfaces: Vec<String>,
    pub show_rates: bool,
    pub level_bar_nits: Option<f32>,
    pub level_bar_nits_track: bool,
    /// `None` takes the bar palette's muted color.
    pub muted_color: Option<Color32F>,
    pub on_click: Option<String>,
    pub status_interval_s: u64,
    pub vpn: Vec<BarVpnConfig>,
}

impl Default for BarTrayConfig {
    fn default() -> Self {
        Self { slots: 5, icon_size: None, hidden: Vec::new() }
    }
}

impl Default for BarNetworkConfig {
    fn default() -> Self {
        resolve_bar_network(&None).0
    }
}

/// The `[[bar.<module>.menu]]` arrays of the built-in modules.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BarModuleMenus {
    pub clock: Vec<BarMenuEntry>,
    pub cpu: Vec<BarMenuEntry>,
    pub memory: Vec<BarMenuEntry>,
    pub volume: Vec<BarMenuEntry>,
    pub minimap: Vec<BarMenuEntry>,
    pub network: Vec<BarMenuEntry>,
}

/// One `[bar.custom.<name>]` instance: a long-lived command whose JSON lines
/// feed a module that is referenced in module lists as `custom.<name>`.
#[derive(Clone, Debug, PartialEq)]
pub struct BarCustomConfig {
    pub exec: String,
    /// Shell commands run on a click or scroll over the module; `~` expands.
    pub on_click: Option<String>,
    pub on_click_right: Option<String>,
    pub on_click_middle: Option<String>,
    pub on_scroll_up: Option<String>,
    pub on_scroll_down: Option<String>,
    /// Image drawn left of the text (SVG, PNG or JPEG); `~` expands.
    pub icon: Option<String>,
    pub icon_color: BarIconColor,
    /// Text area at least this many digit widths; 0 leaves it to the text.
    pub min_chars: u32,
    pub level_bar: bool,
    pub level_bar_nits: Option<f32>,
    pub level_bar_nits_track: bool,
    pub emphasis_above: Option<f32>,
    pub emphasis_color: Option<Color32F>,
    /// Text and level-bar color per `class` the command reports.
    pub classes: std::collections::BTreeMap<String, Color32F>,
}

/// How a bar icon is colored: `Text` follows the module's text color (so theme and emphasis
/// apply), `Fixed` is one color, `Original` keeps the file's own colors.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BarIconColor {
    #[default]
    Text,
    Fixed(Color32F),
    Original,
}

/// One `[bar.rings.<name>]` module: concentric progress rings, outermost first,
/// each fed by its own custom-style command. Listed in module lists as `rings.<name>`.
#[derive(Clone, Debug, PartialEq)]
pub struct BarRingsConfig {
    pub rings: Vec<BarRingConfig>,
    /// Image drawn in the middle (SVG, PNG or JPEG); `~` expands.
    pub icon: Option<String>,
    pub icon_color: BarIconColor,
    pub ring_width: f32,
    pub ring_gap: f32,
    pub on_click: Option<String>,
    pub on_click_right: Option<String>,
    pub on_click_middle: Option<String>,
    pub on_scroll_up: Option<String>,
    pub on_scroll_down: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarRingConfig {
    pub exec: String,
    /// `None` uses the bar's accent.
    pub color: Option<Color32F>,
    pub nits: Option<f32>,
    pub nits_track: bool,
    pub emphasis_above: Option<f32>,
    pub emphasis_color: Option<Color32F>,
    pub classes: std::collections::BTreeMap<String, Color32F>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarMinimapConfig {
    /// Most groups drawn above and below the center row; `None` fits as many as the bar's thickness allows.
    pub max_depth: Option<u32>,
    pub cell_width: f32,
    pub cell_height: f32,
    pub cell_gap: f32,
    /// HDR luminance of the band frame and the center-row cells; `None` keeps the bar's white.
    pub band_nits: Option<f32>,
    /// HDR luminance of the focused cell; `None` keeps the bar's white.
    pub focus_nits: Option<f32>,
    pub glow: bool,
    pub focus_color: BarPaletteColor,
    /// Opacity of the unfocused cells on the center row of the visible band.
    pub on_screen_opacity: f32,
    /// Opacity of every other cell.
    pub offscreen_opacity: f32,
    /// Scroll up rotates right and down rotates left, instead of the reverse.
    pub reverse_scroll: bool,
}

/// A color named from the theme palette, so it follows wallpaper changes, or a
/// fixed one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarPaletteColor {
    Foreground,
    Accent,
    Muted,
    Glow,
    Fixed(Color32F),
}

impl BarPaletteColor {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "foreground" => Some(Self::Foreground),
            "accent" => Some(Self::Accent),
            "muted" => Some(Self::Muted),
            "glow" => Some(Self::Glow),
            _ => parse_color(text).map(Self::Fixed),
        }
    }
}

/// The per-module `[bar.<name>]` tables. Shared by every output.
#[derive(Clone, Debug, PartialEq)]
pub struct BarModuleConfigs {
    pub clock: BarClockConfig,
    pub cpu: BarCpuConfig,
    pub memory: BarMemoryConfig,
    pub minimap: BarMinimapConfig,
    pub volume: BarVolumeConfig,
    pub network: BarNetworkConfig,
    pub tray: BarTrayConfig,
    pub layers: BarLayersConfig,
    /// `size`/`min_size`/`max_size` per module name (`custom.<name>` for custom instances).
    pub lengths: std::collections::BTreeMap<String, ModuleLength>,
    pub menus: BarModuleMenus,
    pub custom: std::collections::BTreeMap<String, BarCustomConfig>,
    pub rings: std::collections::BTreeMap<String, BarRingsConfig>,
}

/// Everything about the cap on one output.
#[derive(Clone, Debug, PartialEq)]
pub struct BarOutputConfig {
    pub top: BarEdge,
    pub bottom: BarEdge,
    pub left: BarEdge,
    pub right: BarEdge,
    /// Inner corner radius in logical px. `None` follows the windows:
    /// `decoration.corner_radius + layout.outer_gap`, concentric with them.
    pub inner_radius: Option<u32>,
    pub material: BarMaterial,
    /// `None` takes the theme's surface color, or a built-in dark fallback.
    pub color: Option<Color32F>,
    pub modules: BarModuleLists,
    pub style: BarStyle,
    /// Offscreen-column and group indicators glow inside the cap instead of
    /// drawing as outer-gap lines, where the cap has room for them.
    pub edge_glow: bool,
    /// HDR luminance of those glows; `None` keeps the bar's white.
    pub edge_glow_nits: Option<f32>,
    /// Fraction of its span (the screen side, or a column's width) each glow
    /// tapers over, centered on the span.
    pub edge_glow_length: f32,
    pub map: BarMapConfig,
}

/// `[bar.map]`: the map view that grows out of the minimap.
#[derive(Clone, Debug, PartialEq)]
pub struct BarMapConfig {
    /// Logical px; `None` is 60% of the output.
    pub width: Option<f32>,
    /// Logical px; `None` is 50% of the output.
    pub height: Option<f32>,
    pub row_height: f32,
    pub icon_size: f32,
    pub keys: BarMapKeys,
    /// Terminal that runs `Terminal=true` apps as `<terminal> -e <exec>`.
    pub terminal: String,
    /// Most search results listed.
    pub max_results: usize,
    /// What search matches, in rank order.
    pub search_sources: Vec<SearchSource>,
    /// Whether launches are counted and used to order equal matches.
    pub history: bool,
    /// A window must have held focus this long to count in the Tab cycle.
    pub cycle_dwell_ms: u64,
}

/// One kind of thing the map's search can match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SearchSource {
    Windows,
    Apps,
    Commands,
}

/// The map's key scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarMapKeys {
    /// Arrow keys move; printable keys belong to search.
    #[default]
    Arrows,
    /// Arrow keys and h/j/k/l move; `/` starts search.
    Vim,
}

impl BarOutputConfig {
    pub(crate) fn edges(&self) -> crate::bar_geometry::CapEdges {
        crate::bar_geometry::CapEdges {
            top: self.top,
            bottom: self.bottom,
            left: self.left,
            right: self.right,
        }
    }
}

/// Resolved `[bar]`. See `config/default/bar.toml` for the on-disk defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct BarConfig {
    /// Master switch. `false` draws no cap and reserves nothing, so windows
    /// tile to the full output.
    pub enabled: bool,
    /// Applies to any output without its own entry in `outputs`.
    pub defaults: BarOutputConfig,
    /// `[bar.output."<name>"]` entries, already layered over the defaults.
    pub outputs: HashMap<String, BarOutputConfig>,
    pub module_configs: BarModuleConfigs,
}

impl BarConfig {
    pub fn for_output(&self, name: &str) -> &BarOutputConfig {
        self.outputs.get(name).unwrap_or(&self.defaults)
    }

    /// Whether any output asks for a frosted backdrop.
    pub(crate) fn wants_blur(&self) -> bool {
        self.enabled
            && std::iter::once(&self.defaults)
                .chain(self.outputs.values())
                .any(|o| o.material.backdrop_blur)
    }

    /// Screen space the cap reserves on `name`; all zero while disabled.
    pub(crate) fn insets_for(&self, name: &str) -> crate::bar_geometry::BarInsets {
        if !self.enabled {
            return crate::bar_geometry::BarInsets::default();
        }
        crate::bar_geometry::reserved_insets(&self.for_output(name).edges())
    }

    /// Everything that moves tiled windows, for deciding whether a reload
    /// needs a re-layout. Sorted so equal configs compare equal.
    pub(crate) fn reservation_key(&self) -> Vec<(String, crate::bar_geometry::BarInsets)> {
        let mut key: Vec<_> = self
            .outputs
            .keys()
            .map(|name| (name.clone(), self.insets_for(name)))
            .collect();
        key.sort_by(|a, b| a.0.cmp(&b.0));
        key.push((String::new(), self.insets_for("")));
        key
    }
}

/// Resolved `[lock]`. See `config/default/` for the on-disk defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct LockConfig {
    /// Drawn on every output while the session is locked, under the locker's
    /// own surface and alone on an output the locker has not covered (yet).
    pub color: Color32F,
    /// Shell command for the boot-time locker (`rubix --start-locked`);
    /// empty when unset.
    pub command: String,
}

/// Resolved `[idle]`. See `config/default/` for the on-disk defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdleConfig {
    /// Master switch. `false` disables the timer outright, independent of
    /// `screen_off_seconds`.
    pub enabled: bool,
    /// Seconds of no keyboard/pointer activity before Rubix powers every
    /// output off. `0` disables the timer regardless of `enabled` -- treated
    /// as "no timeout" rather than "blank instantly", matching how `0` reads
    /// as "off" for `border_width`/`corner_radius` above.
    pub screen_off_seconds: u64,
    /// While `true` (the default) and any window is fullscreen, the screen
    /// does not blank on the idle timer -- a client that never took an
    /// idle-inhibit lock (X11 clients cannot; XWayland implements no
    /// idle-inhibit protocol at all) would otherwise have its panel blanked
    /// mid-session. This pins the panel on indefinitely for as long as a
    /// window stays fullscreen, which is an OLED burn-in consideration on
    /// some hardware -- that trade is why it's a config key, not hardcoded.
    /// Set `false` to fall back to plain idle-inhibit-protocol behaviour.
    pub inhibit_when_fullscreen: bool,
}

/// `[fullscreen]`: layer-shell surfaces drawn over a window that fills its output.
/// Everything else (bar, other layer surfaces, tooltips) is hidden so the window
/// can be scanned out directly.
#[derive(Debug, Clone, PartialEq)]
pub struct FullscreenConfig {
    pub overlay_above: bool,
    pub above_namespaces: Vec<String>,
    pub sdr_mode: FullscreenSdrMode,
}

/// What an HDR output does while an SDR window fills it.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FullscreenSdrMode {
    /// The output stays in HDR and the window is composited into it, so nothing blinks.
    /// The window cannot be scanned out directly.
    #[default]
    KeepHdr,
    /// The output drops to SDR for as long as the window fills it and returns to HDR
    /// afterwards. The window can be scanned out directly; the screen blinks twice.
    SwitchToSdr,
}

/// Resolved wallpaper settings. An absent `path` means no wallpaper: outputs
/// clear to black, which is what every config predating this section did.
#[derive(Debug, Clone, PartialEq)]
pub struct WallpaperConfig {
    pub path: Option<PathBuf>,
    pub mode: crate::wallpaper::WallpaperMode,
    /// Linear-light gain applied to the image at decode time. 1.0 leaves it
    /// untouched; 0.5 halves its luminance. Exists because an image graded far
    /// above a panel's peak reads as uniformly too bright rather than as more
    /// dynamic range. Clamped to [0.05, 4.0] in `resolve`.
    pub luminance_scale: f32,
    /// Seconds each image is shown when `path` names a directory. Ignored for a
    /// single file. Minimum 1.
    pub interval_seconds: u64,
    /// Show a directory's images in a random order (reshuffled on every
    /// start and config reload) instead of sorted.
    pub shuffle: bool,
    /// What luminance (cd/m²) in the source image counts as white when the
    /// wallpaper is tone-mapped onto an SDR output. Measured against the file's
    /// own grading, before `luminance_scale` is applied, so the HDR and SDR
    /// renderings can be tuned independently. Only the wallpaper uses this;
    /// ordinary HDR windows keep `sdr_white_nits`. Clamped to [80, 10000].
    pub sdr_reference_nits: f32,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        WallpaperConfig {
            path: None,
            mode: crate::wallpaper::WallpaperMode::default(),
            luminance_scale: 1.0,
            interval_seconds: 300,
            shuffle: false,
            sdr_reference_nits: crate::hdr_shaders::SDR_WHITE_NITS,
        }
    }
}

/// Resolved `[theme]`. Off by default: a fresh install writes nothing and
/// spawns nothing until this is explicitly turned on. See
/// `RubixState`'s wallpaper-change handling in `state.rs` for where this
/// actually drives a solve.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeConfig {
    /// Master switch. `false` (the default) means the theme is never solved,
    /// written, or broadcast -- wallpaper decode pays no extra cost either.
    pub enable: bool,
    /// Where the solved theme is written as JSON, atomically (temp file plus
    /// rename) so a consumer never reads a half-written file. `~` expands to
    /// $HOME.
    pub output_path: PathBuf,
    /// Shell command (`sh -c`) run, detached, after each write. Point this at
    /// a renderer such as `rubixTheme.py` to push the theme into other apps.
    pub on_change: Option<String>,
    /// Contrast target for body text, in APCA `Lc`. Clamped to `[0, 106]`.
    pub target_lc: f32,
    /// Whether the focused window's border takes its colour from the wallpaper
    /// instead of `[decoration] active_color`. `false` (the default) leaves an
    /// explicitly configured border alone, because silently overriding a colour
    /// the user typed is worse than doing nothing.
    pub apply_to_borders: bool,
    /// Override for the solve's window opacity. `None` derives the worst case
    /// across the live active/inactive decoration styles -- see
    /// `worst_case_backdrop_params`.
    pub opacity: Option<f32>,
    /// Override for the backdrop luminance cap, in nits. `None` derives it the
    /// same way as `opacity`.
    pub backdrop_cap_nits: Option<f32>,
    /// Override for whether the solve treats the backdrop as blurred. `None`
    /// derives it the same way as `opacity`.
    pub backdrop_blurred: Option<bool>,
    /// Mirrors the top-level `sdr_white_nits`, not independently settable --
    /// text legibility is judged against the same SDR reference the rest of
    /// the compositor uses.
    pub sdr_white_nits: f32,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        resolve_theme(RawTheme::default(), default_sdr_white_nits())
    }
}

impl ThemeConfig {
    /// Inputs to `theme::solve`: explicit `[theme]` overrides win; anything
    /// left unset falls back to the worst case across the live active/
    /// inactive window styles (see `worst_case_backdrop_params`), because
    /// inactive windows typically show more wallpaper than active ones and
    /// the theme is solved once and shared by every window.
    pub(crate) fn solve_params(&self, decoration: &DecorationConfig) -> crate::theme::ThemeParams {
        let (derived_opacity, derived_cap, derived_blurred) = worst_case_backdrop_params(decoration);
        crate::theme::ThemeParams {
            opacity: self.opacity.unwrap_or(derived_opacity),
            backdrop_cap_nits: self.backdrop_cap_nits.or(derived_cap),
            backdrop_blurred: self.backdrop_blurred.unwrap_or(derived_blurred),
            sdr_white_nits: self.sdr_white_nits,
            target_lc: self.target_lc,
        }
    }
}

/// The worst-case opacity, backdrop cap, and blur-vs-sharp across the active
/// and inactive window styles: the *lower* opacity (more wallpaper shows
/// through), the *higher* or absent cap (less tone-mapping), and unblurred
/// unless BOTH styles blur. A theme is solved once per wallpaper and shared by
/// every window, so it has to hold up against whichever style shows the most
/// backdrop -- usually the inactive one, but a rule can flip that per window,
/// so both are checked rather than assuming which wins.
pub(crate) fn worst_case_backdrop_params(decoration: &DecorationConfig) -> (f32, Option<f32>, bool) {
    let opacity = decoration.active.opacity.min(decoration.inactive.opacity);
    let cap_for = |style: &WindowStyle| style.backdrop_tonemap.then_some(decoration.backdrop_luminance_nits);
    let backdrop_cap_nits = match (cap_for(&decoration.active), cap_for(&decoration.inactive)) {
        // Either style leaving the backdrop uncapped is the worse case: a
        // capped theme would understate what a window over that style shows.
        (None, _) | (_, None) => None,
        (Some(a), Some(b)) => Some(a.max(b)),
    };
    let backdrop_blurred = decoration.active.backdrop_blur && decoration.inactive.backdrop_blur;
    (opacity, backdrop_cap_nits, backdrop_blurred)
}

fn resolve_theme(raw: RawTheme, sdr_white_nits: f32) -> ThemeConfig {
    ThemeConfig {
        enable: raw.enable,
        output_path: expand_tilde(raw.output_path),
        on_change: raw.on_change,
        target_lc: raw.target_lc.clamp(0.0, 106.0),
        opacity: raw.opacity,
        backdrop_cap_nits: raw.backdrop_cap_nits,
        backdrop_blurred: raw.backdrop_blurred,
        apply_to_borders: raw.apply_to_borders,
        sdr_white_nits,
    }
}

#[derive(Deserialize)]
struct RawTheme {
    #[serde(default)]
    enable: bool,
    #[serde(default = "default_theme_output_path")]
    output_path: String,
    #[serde(default)]
    on_change: Option<String>,
    #[serde(default = "default_theme_target_lc")]
    target_lc: f32,
    #[serde(default)]
    opacity: Option<f32>,
    #[serde(default)]
    backdrop_cap_nits: Option<f32>,
    #[serde(default)]
    backdrop_blurred: Option<bool>,
    #[serde(default)]
    apply_to_borders: bool,
}

impl Default for RawTheme {
    fn default() -> Self {
        RawTheme {
            enable: false,
            output_path: default_theme_output_path(),
            on_change: None,
            target_lc: default_theme_target_lc(),
            opacity: None,
            backdrop_cap_nits: None,
            apply_to_borders: false,
            backdrop_blurred: None,
        }
    }
}

fn default_theme_output_path() -> String {
    "~/.cache/rubix/theme.json".to_string()
}

fn default_theme_target_lc() -> f32 {
    crate::theme::LC_BODY
}

/// Resolved placement for one physical output, matched by connector name
/// (e.g. "DP-3", "HDMI-A-1") at connect time in udev.rs.
pub struct OutputConfig {
    pub name: String,
    /// Top-left corner in global compositor space.
    pub position: (i32, i32),
    /// Preferred (width, height); `None` means use the output's own preferred mode.
    pub mode: Option<(i32, i32)>,
    pub primary: bool,
    /// Output transform (rotation/flip). Defaults to `Transform::Normal` when
    /// the config omits `transform` or the string is unrecognized.
    pub transform: Transform,
    /// Opt-in HDR (BT.2020/PQ) for this output. Default false -- omitting
    /// `hdr` (or setting it false) leaves the SDR path byte-for-byte
    /// unchanged. Requires an HDR-capable display; see src/hdr.rs.
    pub hdr: bool,
    /// Wallpaper for this output specifically, overriding `[wallpaper] path`.
    /// `None` falls back to the global one; see src/wallpaper.rs.
    pub wallpaper: Option<PathBuf>,
    /// Columns instantiated on this output's monitor, overriding `[layout]
    /// visible_columns`. `None` falls back to the global one. Like the global
    /// value it only seeds the monitor when it is created.
    pub visible_columns: Option<usize>,
}

/// A resolved chord: the exact modifier set and keysym to match, plus its action.
#[derive(Clone, Debug)]
pub struct Keybind {
    /// Real modifiers plus the virtual ones (a bit mask over `[modifiers]` names) that must be held.
    mods: crate::input_bindings::ModKey,
    keysym: u32,
    /// For the cheat sheet and learn UI in a later batch.
    pub description: Option<String>,
    /// The first action of the chain: what chord echo and the map-cycle checks see.
    pub action: NavAction,
    /// Every action in binding order (the first is `action`). Run in order,
    /// stopping at the first one that applies; a plain bind is a chain of one.
    pub chain: std::rc::Rc<[NavAction]>,
}

impl Keybind {
    /// (modifiers, keysym), for labelling.
    pub fn trigger_parts(&self) -> (crate::input_bindings::ModKey, u32) {
        (self.mods, self.keysym)
    }

    /// True when the live modifier state and resolved keysym match this bind.
    /// Modifiers must match *exactly*, so `Alt+h` is not fired by `Super+Alt+h`,
    /// and virtual modifiers likewise (`vmask` is the held set).
    pub fn matches(&self, mods: &ModifiersState, vmask: u64, sym: u32) -> bool {
        use smithay::input::keyboard::keysyms::{KEY_ISO_Left_Tab, KEY_Tab};
        // Shift+Tab resolves to ISO_Left_Tab; a "Shift+Tab" chord is written with Tab.
        let sym = if self.keysym == KEY_Tab && self.mods.shift && sym == KEY_ISO_Left_Tab { KEY_Tab } else { sym };
        self.mods.matches(mods, vmask) && self.keysym == sym
    }
}

// ---- deserialization (raw string form) ----

/// A keybind's value: one action, or a list of them tried in order. Untagged,
/// so `"Super+h" = "FocusWindowLeft"` and `"F14" = ["StackNext", "FocusWindowRight"]`
/// both read without a wrapper.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawBinding {
    One(NavAction),
    Chain(Vec<NavAction>),
    /// Table form carrying a description: `{ action = <either form above>, description = "..." }`.
    Described { action: RawActions, description: Option<String> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawActions {
    One(NavAction),
    Chain(Vec<NavAction>),
}

impl RawBinding {
    fn into_parts(self) -> (Vec<NavAction>, Option<String>) {
        match self {
            RawBinding::One(action) => (vec![action], None),
            RawBinding::Chain(actions) => (actions, None),
            RawBinding::Described { action: RawActions::One(action), description } => (vec![action], description),
            RawBinding::Described { action: RawActions::Chain(actions), description } => (actions, description),
        }
    }
}

/// `[keybinds]`: global chords, plus `[keybinds.device."<selector>"]` tables.
#[derive(Deserialize, Default)]
struct RawKeybinds {
    #[serde(default)]
    device: HashMap<String, HashMap<String, RawBinding>>,
    #[serde(flatten)]
    global: HashMap<String, RawBinding>,
}

impl RawKeybinds {
    #[cfg(test)]
    fn len(&self) -> usize {
        self.global.len()
    }
}

/// `[modifiers]`: global key -> name roles, plus `[modifiers.device."<selector>"]` tables.
#[derive(Deserialize, Default)]
struct RawModifiers {
    #[serde(default)]
    device: HashMap<String, HashMap<String, RawModifier>>,
    #[serde(flatten)]
    global: HashMap<String, RawModifier>,
}

use crate::input_bindings::RawModifier;

/// One `[typing]` key: `{ hold = "Shift" }` or `{ long = "Control+x" }`, with
/// optional per-key thresholds; `{}` makes the key plain.
#[derive(Deserialize, Default, Clone)]
struct RawTypingKey {
    hold: Option<String>,
    long: Option<String>,
    tapping_term_ms: Option<u64>,
    long_ms: Option<u64>,
    streak_ms: Option<u64>,
    dwell_ms: Option<u64>,
}

/// `[typing.global]` and `[typing.device."<selector>"]` key tables.
#[derive(Deserialize, Default)]
struct RawTypingTables {
    #[serde(default)]
    global: HashMap<String, RawTypingKey>,
    #[serde(default)]
    device: HashMap<String, HashMap<String, RawTypingKey>>,
}

/// `[typing]`: default thresholds plus the key tables.
#[derive(Deserialize, Default)]
struct RawTyping {
    tapping_term_ms: Option<u64>,
    long_ms: Option<u64>,
    streak_ms: Option<u64>,
    dwell_ms: Option<u64>,
    #[serde(default)]
    global: HashMap<String, RawTypingKey>,
    #[serde(default)]
    device: HashMap<String, HashMap<String, RawTypingKey>>,
}

/// One `when` entry of a layer: the `[[decoration.rule]]` matchers plus `fullscreen`.
#[derive(Deserialize, Default)]
struct RawWindowMatch {
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    effects_locked: Option<bool>,
    #[serde(default)]
    fullscreen: Option<bool>,
}

/// `[layer.<name>]`: tables shaped like their top-level namesakes.
#[derive(Deserialize, Default)]
struct RawLayer {
    #[serde(default)]
    priority: i32,
    #[serde(default)]
    passthrough: bool,
    #[serde(default)]
    when: Vec<RawWindowMatch>,
    #[serde(default)]
    keybinds: RawKeybinds,
    #[serde(default)]
    modifiers: RawModifiers,
    #[serde(default)]
    typing: RawTypingTables,
    #[serde(default)]
    remap: crate::remap::RawRemap,
}

/// `[analog]`: default hysteresis in depth percent, with per-key overrides in
/// `[analog.key.<key>]`.
#[derive(Deserialize)]
struct RawAnalog {
    #[serde(default = "default_analog_hysteresis")]
    hysteresis: u8,
    #[serde(default = "default_analog_hold_ms")]
    hold_ms: u64,
    #[serde(default)]
    key: HashMap<String, RawAnalogKey>,
}

impl Default for RawAnalog {
    fn default() -> Self {
        RawAnalog { hysteresis: default_analog_hysteresis(), hold_ms: default_analog_hold_ms(), key: HashMap::new() }
    }
}

#[derive(Deserialize)]
struct RawAnalogKey {
    hysteresis: Option<u8>,
    hold_ms: Option<u64>,
}

fn default_analog_hysteresis() -> u8 {
    crate::input_bindings::DEFAULT_ANALOG_HYSTERESIS
}

fn default_analog_hold_ms() -> u64 {
    crate::input_bindings::DEFAULT_ANALOG_HOLD_MS
}

/// `[gestures]`: global thresholds, with per-key overrides in `[gestures.key."<key>"]`.
#[derive(Deserialize)]
struct RawGestures {
    #[serde(default = "default_long_tap_ms")]
    long_tap_ms: u64,
    #[serde(default = "default_double_tap_ms")]
    double_tap_ms: u64,
    #[serde(default = "default_scroll_distance")]
    scroll_distance: u32,
    #[serde(default)]
    key: HashMap<String, RawGestureKey>,
    #[serde(default)]
    device: HashMap<String, RawGestureKey>,
}

impl Default for RawGestures {
    fn default() -> Self {
        RawGestures {
            long_tap_ms: default_long_tap_ms(),
            double_tap_ms: default_double_tap_ms(),
            scroll_distance: default_scroll_distance(),
            key: HashMap::new(),
            device: HashMap::new(),
        }
    }
}

#[derive(Deserialize)]
struct RawGestureKey {
    long_tap_ms: Option<u64>,
    double_tap_ms: Option<u64>,
}

fn default_long_tap_ms() -> u64 {
    crate::input_bindings::DEFAULT_LONG_TAP_MS
}

fn default_double_tap_ms() -> u64 {
    crate::input_bindings::DEFAULT_DOUBLE_TAP_MS
}

fn default_scroll_distance() -> u32 {
    crate::input_bindings::DEFAULT_SCROLL_DISTANCE
}

// No serde renames anywhere: config keys mirror the Rust identifiers exactly
// (snake_case fields, PascalCase NavAction variants). The less translation
// between code and config, the fewer places they can silently drift.
#[derive(Deserialize)]
struct RawConfig {
    layout: RawLayout,
    #[serde(default)]
    animation: RawAnimation,
    #[serde(default)]
    input: RawInput,
    // Optional section: a config omitting `[diagnostics]` surfaces config problems
    // as desktop notifications (see `ConfigErrorSink`).
    #[serde(default)]
    diagnostics: RawDiagnostics,
    // Optional section: a config omitting `[decoration]` gets the built-in
    // border defaults (2px, Catppuccin blue/surface1, no HDR luminance).
    #[serde(default)]
    decoration: RawDecoration,
    // Top-level scalar (must sit before the first [table] header in the TOML
    // file -- see config/default/). Live/hot-reloadable: HDR Phase 4's
    // SDR-white-nits slider, adjustable via keybind (IncreaseSdrWhite /
    // DecreaseSdrWhite) or by editing this value and saving. Default mirrors
    // hdr_shaders::SDR_WHITE_NITS (BT.2408 reference SDR white); resolved
    // value is clamped to [80, 300] in `Config::resolve`.
    #[serde(default = "default_sdr_white_nits")]
    sdr_white_nits: f32,
    keybinds: RawKeybinds,
    #[serde(default)]
    remap: crate::remap::RawRemap,
    // Virtual modifiers: key name -> modifier name; see `input_bindings.rs`.
    #[serde(default)]
    modifiers: RawModifiers,
    #[serde(default)]
    gestures: RawGestures,
    // Analog depth thresholds; see `analog.rs`.
    #[serde(default)]
    analog: RawAnalog,
    // Typing-grade tap/hold; see `typing.rs`.
    #[serde(default)]
    typing: RawTyping,
    // Named binding layers; see `layers.rs` and `[layer.<name>]` in input.toml.
    #[serde(default)]
    layer: HashMap<String, RawLayer>,
    // Optional: a config omitting `startup` parses fine (empty list = run nothing).
    #[serde(default)]
    startup: Vec<String>,
    // Optional: a config omitting `[[output]]` entirely parses fine (empty list =
    // auto left-to-right layout for every connector; see udev.rs). Field name is
    // singular to match the `[[output]]` TOML array-of-tables header exactly (no
    // serde rename); the resolved `Config::outputs` is plural since it's built
    // manually in resolve(), not deserialized directly.
    #[serde(default)]
    output: Vec<RawOutput>,
    // Optional: a config omitting `[[rule]]` entirely parses fine (empty list =
    // every window uses default placement). Field name is singular to match
    // the `[[rule]]` TOML array-of-tables header exactly, same convention as
    // `output` above. Distinct from `decoration.rule` (`RawBorderRule`),
    // which lives nested under `[decoration]` and controls appearance, not
    // placement.
    #[serde(default)]
    rule: Vec<RawWindowRule>,
    // Optional section: a config omitting [wallpaper] draws no wallpaper at all
    // (the desktop clears to black), which is what every pre-wallpaper config
    // already did.
    #[serde(default)]
    wallpaper: RawWallpaper,
    // Optional section: a config omitting [idle] gets the defaults below
    // (enabled, 600s) -- so a fresh install blanks its OLED panel out of the
    // box with no separate setup.
    #[serde(default)]
    idle: RawIdle,
    #[serde(default)]
    fullscreen: RawFullscreen,
    #[serde(default)]
    lock: RawLock,
    // Optional section: a config omitting [theme] leaves the feature off --
    // no solve, no file write, no spawn. See `ThemeConfig::enable`.
    #[serde(default)]
    theme: RawTheme,
    // Optional section: a config omitting [bar] draws no bar at all -- an
    // unfinished feature landing in a daily-driver compositor must not change
    // what the user sees until they opt in.
    #[serde(default)]
    bar: RawBar,
    #[serde(default)]
    indicators: RawIndicators,
    #[serde(default)]
    stack_indicator: RawStackIndicator,
    #[serde(default)]
    learn: RawLearn,
}

#[derive(Deserialize)]
struct RawStackIndicator {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    edge: StackEdge,
    #[serde(default)]
    placement: StackPlacement,
    #[serde(default)]
    align: StackAlign,
    #[serde(default = "default_stack_mark_length")]
    mark_length: u32,
    #[serde(default = "default_stack_mark_thickness")]
    mark_thickness: u32,
    #[serde(default = "default_stack_spacing")]
    spacing: u32,
    #[serde(default)]
    offset: i32,
    #[serde(default = "default_stack_active_color")]
    active_color: String,
    #[serde(default = "default_stack_inactive_color")]
    inactive_color: String,
    #[serde(default = "default_stack_active_opacity")]
    active_opacity: f32,
    #[serde(default = "default_stack_inactive_opacity")]
    inactive_opacity: f32,
}

impl Default for RawStackIndicator {
    fn default() -> Self {
        RawStackIndicator {
            enabled: true,
            edge: StackEdge::default(),
            placement: StackPlacement::default(),
            align: StackAlign::default(),
            mark_length: default_stack_mark_length(),
            mark_thickness: default_stack_mark_thickness(),
            spacing: default_stack_spacing(),
            offset: 0,
            active_color: default_stack_active_color(),
            inactive_color: default_stack_inactive_color(),
            active_opacity: default_stack_active_opacity(),
            inactive_opacity: default_stack_inactive_opacity(),
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_stack_mark_length() -> u32 {
    16
}
fn default_stack_mark_thickness() -> u32 {
    3
}
fn default_stack_spacing() -> u32 {
    4
}
fn default_stack_active_color() -> String {
    "accent".to_string()
}
fn default_stack_inactive_color() -> String {
    "muted".to_string()
}
fn default_stack_active_opacity() -> f32 {
    1.0
}
fn default_stack_inactive_opacity() -> f32 {
    0.6
}

fn resolve_stack_color(field: &str, text: &str, fallback: BarPaletteColor) -> BarPaletteColor {
    BarPaletteColor::parse(text).unwrap_or_else(|| {
        note_config_problem(format!("stack_indicator.{field} {text:?} is not a theme color name or a hex color; using the default"));
        fallback
    })
}

fn resolve_stack_indicator(raw: RawStackIndicator) -> StackIndicatorConfig {
    let opacity = |v: f32, default: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { default };
    StackIndicatorConfig {
        enabled: raw.enabled,
        edge: raw.edge,
        placement: raw.placement,
        align: raw.align,
        mark_length: raw.mark_length.max(1),
        mark_thickness: raw.mark_thickness.max(1),
        spacing: raw.spacing,
        offset: raw.offset,
        active_color: resolve_stack_color("active_color", &raw.active_color, BarPaletteColor::Accent),
        inactive_color: resolve_stack_color("inactive_color", &raw.inactive_color, BarPaletteColor::Muted),
        active_opacity: opacity(raw.active_opacity, 1.0),
        inactive_opacity: opacity(raw.inactive_opacity, 0.6),
    }
}

#[derive(Deserialize)]
struct RawIndicators {
    #[serde(default = "default_indicators_enabled")]
    enabled: bool,
    #[serde(default = "default_indicators_width")]
    width: u32,
    #[serde(default = "default_indicators_color")]
    color: String,
}

impl Default for RawIndicators {
    fn default() -> Self {
        RawIndicators {
            enabled: default_indicators_enabled(),
            width: default_indicators_width(),
            color: default_indicators_color(),
        }
    }
}

fn default_indicators_enabled() -> bool {
    true
}

fn default_indicators_width() -> u32 {
    2
}

fn default_indicators_color() -> String {
    "#ffffff".to_string()
}

#[derive(Deserialize, Default)]
struct RawWallpaper {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    mode: crate::wallpaper::WallpaperMode,
    #[serde(default = "default_luminance_scale")]
    luminance_scale: f32,
    #[serde(default = "default_interval_seconds")]
    interval_seconds: u64,
    #[serde(default)]
    shuffle: bool,
    #[serde(default = "default_sdr_reference_nits")]
    sdr_reference_nits: f32,
}

fn default_sdr_reference_nits() -> f32 {
    crate::hdr_shaders::SDR_WHITE_NITS
}

fn default_interval_seconds() -> u64 {
    300
}

fn default_luminance_scale() -> f32 {
    1.0
}

#[derive(Deserialize)]
struct RawOutput {
    name: String,
    position: [i32; 2],
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    transform: Option<String>,
    #[serde(default)]
    hdr: bool,
    #[serde(default)]
    wallpaper: Option<String>,
    #[serde(default)]
    visible_columns: Option<usize>,
}

#[derive(Deserialize)]
struct RawLayout {
    visible_columns: usize,
    // Gaps are optional: a config predating them (or a minimal one) still parses,
    // falling back to the same values the layout was hardcoded to before config wiring.
    #[serde(default = "default_outer_gap")]
    outer_gap: u32,
    #[serde(default = "default_inner_gap")]
    inner_gap: u32,
}

// Optional section: a config omitting `[animation]` entirely still parses,
// falling back to `default_duration_ms` below.
#[derive(Deserialize)]
struct RawAnimation {
    #[serde(default = "default_duration_ms")]
    duration_ms: u64,
    #[serde(default)]
    stack_switch: StackSwitch,
    #[serde(default = "default_stack_duration_ms")]
    stack_duration_ms: u64,
    #[serde(default)]
    stack_easing: Easing,
    #[serde(default = "default_stack_perspective")]
    stack_perspective: f32,
    #[serde(default = "default_stack_dim")]
    stack_dim: f32,
}

impl Default for RawAnimation {
    fn default() -> Self {
        RawAnimation {
            duration_ms: default_duration_ms(),
            stack_switch: StackSwitch::default(),
            stack_duration_ms: default_stack_duration_ms(),
            stack_easing: Easing::default(),
            stack_perspective: default_stack_perspective(),
            stack_dim: default_stack_dim(),
        }
    }
}

fn default_stack_duration_ms() -> u64 {
    320
}
fn default_stack_perspective() -> f32 {
    2.5
}
fn default_stack_dim() -> f32 {
    0.35
}

fn resolve_stack_animation(raw: &RawAnimation) -> StackAnimationConfig {
    let finite = |v: f32, default: f32| if v.is_finite() { v } else { default };
    StackAnimationConfig {
        stack_switch: raw.stack_switch,
        duration: Duration::from_millis(raw.stack_duration_ms),
        easing: raw.stack_easing,
        // Below 1.5 the camera sits inside the window's own swing radius.
        perspective: finite(raw.stack_perspective, default_stack_perspective()).clamp(1.5, 20.0),
        dim: finite(raw.stack_dim, default_stack_dim()).clamp(0.0, 1.0),
    }
}

// Optional section: a config omitting `[input]` parses fine, taking the
// defaults below.
#[derive(Default, Deserialize)]
struct RawInput {
    // Off by default: click-to-focus is the conventional expectation, and
    // focus-follows-mouse changes what every keystroke does, so it is opt-in.
    #[serde(default)]
    focus_follows_mouse: bool,
    // Off by default: the same opt-in reasoning as focus_follows_mouse, applied
    // to the reverse direction.
    #[serde(default)]
    mouse_follows_focus: bool,
}

#[derive(Deserialize)]
struct RawFullscreen {
    #[serde(default = "default_overlay_above")]
    overlay_above: bool,
    #[serde(default = "default_above_namespaces")]
    above_namespaces: Vec<String>,
    #[serde(default)]
    sdr_mode: FullscreenSdrMode,
}

impl Default for RawFullscreen {
    fn default() -> Self {
        RawFullscreen {
            overlay_above: default_overlay_above(),
            above_namespaces: default_above_namespaces(),
            sdr_mode: FullscreenSdrMode::default(),
        }
    }
}

fn default_overlay_above() -> bool {
    true
}

fn default_above_namespaces() -> Vec<String> {
    vec!["notifications".to_string()]
}

#[derive(Deserialize)]
struct RawLock {
    #[serde(default = "default_lock_color")]
    color: String,
    #[serde(default)]
    command: String,
}

impl Default for RawLock {
    fn default() -> Self {
        RawLock { color: default_lock_color(), command: String::new() }
    }
}

fn default_lock_color() -> String {
    "#000000".into()
}

// Optional section: a config omitting `[idle]` parses fine, taking the
// defaults below (enabled, 600s) -- see `IdleConfig`'s doc comment.
#[derive(Deserialize)]
struct RawIdle {
    #[serde(default = "default_idle_enabled")]
    enabled: bool,
    #[serde(default = "default_screen_off_seconds")]
    screen_off_seconds: u64,
    #[serde(default = "default_inhibit_when_fullscreen")]
    inhibit_when_fullscreen: bool,
}

impl Default for RawIdle {
    fn default() -> Self {
        RawIdle {
            enabled: default_idle_enabled(),
            screen_off_seconds: default_screen_off_seconds(),
            inhibit_when_fullscreen: default_inhibit_when_fullscreen(),
        }
    }
}

fn default_idle_enabled() -> bool {
    true
}

fn default_screen_off_seconds() -> u64 {
    600
}

fn default_inhibit_when_fullscreen() -> bool {
    true
}

#[derive(Deserialize, Default, Clone)]
struct RawBarSlots {
    #[serde(default)]
    start: Vec<String>,
    #[serde(default)]
    center: Vec<String>,
    #[serde(default)]
    end: Vec<String>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarModules {
    top: Option<RawBarSlots>,
    bottom: Option<RawBarSlots>,
    left: Option<RawBarSlots>,
    right: Option<RawBarSlots>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarMenuEntry {
    label: Option<String>,
    exec: Option<String>,
    status: Option<String>,
    exec_off: Option<String>,
    separator: Option<bool>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarVpn {
    name: Option<String>,
    status: Option<String>,
    connect: Option<String>,
    disconnect: Option<String>,
    interface: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarNetwork {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    interval_ms: Option<u64>,
    ignore_interfaces: Option<Vec<String>>,
    show_rates: Option<bool>,
    level_bar_nits: Option<f32>,
    level_bar_nits_track: Option<bool>,
    muted_color: Option<String>,
    on_click: Option<String>,
    status_interval_s: Option<u64>,
    #[serde(default)]
    vpn: Vec<RawBarVpn>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarClock {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    format: Option<String>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarLayers {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    show_when_empty: Option<bool>,
    empty_label: Option<String>,
    separator: Option<String>,
    labels: Option<HashMap<String, String>>,
    colors: Option<HashMap<String, String>>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarMinimap {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    max_depth: Option<u32>,
    cell_width: Option<f32>,
    cell_height: Option<f32>,
    cell_gap: Option<f32>,
    band_nits: Option<f32>,
    focus_nits: Option<f32>,
    glow: Option<bool>,
    focus_color: Option<String>,
    on_screen_opacity: Option<f32>,
    offscreen_opacity: Option<f32>,
    reverse_scroll: Option<bool>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarTray {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    slots: Option<usize>,
    icon_size: Option<f32>,
    #[serde(default)]
    hidden: Vec<String>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarVolume {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    step: Option<f32>,
    max_volume: Option<f32>,
    show_percent: Option<bool>,
    muted_color: Option<String>,
    level_bar_nits: Option<f32>,
    level_bar_nits_track: Option<bool>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarCpu {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    min_chars: Option<u32>,
    interval_ms: Option<u64>,
    format: Option<String>,
    level_bar: Option<bool>,
    level_bar_nits: Option<f32>,
    level_bar_nits_track: Option<bool>,
    emphasis_above: Option<f32>,
    emphasis_color: Option<String>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarCustom {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    min_chars: Option<u32>,
    exec: Option<String>,
    icon: Option<String>,
    icon_color: Option<String>,
    on_click: Option<String>,
    on_click_right: Option<String>,
    on_click_middle: Option<String>,
    on_scroll_up: Option<String>,
    on_scroll_down: Option<String>,
    level_bar: Option<bool>,
    level_bar_nits: Option<f32>,
    level_bar_nits_track: Option<bool>,
    emphasis_above: Option<f32>,
    emphasis_color: Option<String>,
    classes: Option<HashMap<String, String>>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarRings {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    icon: Option<String>,
    icon_color: Option<String>,
    ring_width: Option<f32>,
    ring_gap: Option<f32>,
    on_click: Option<String>,
    on_click_right: Option<String>,
    on_click_middle: Option<String>,
    on_scroll_up: Option<String>,
    on_scroll_down: Option<String>,
    ring: Option<Vec<RawBarRing>>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarRing {
    exec: Option<String>,
    color: Option<String>,
    nits: Option<f32>,
    nits_track: Option<bool>,
    emphasis_above: Option<f32>,
    emphasis_color: Option<String>,
    classes: Option<HashMap<String, String>>,
}

#[derive(Deserialize, Default, Clone)]
struct RawBarMemory {
    size: Option<f32>,
    min_size: Option<f32>,
    max_size: Option<f32>,
    min_chars: Option<u32>,
    interval_ms: Option<u64>,
    format: Option<String>,
    level_bar: Option<bool>,
    level_bar_nits: Option<f32>,
    level_bar_nits_track: Option<bool>,
    emphasis_above: Option<f32>,
    emphasis_color: Option<String>,
    #[serde(default)]
    menu: Vec<RawBarMenuEntry>,
}

// Optional section: a config omitting `[bar]` parses fine, taking the
// defaults below -- `enabled = false`, so the cap is invisible until the user
// opts in.
//
// Every setting is an `Option` so `[bar.output."<name>"]` can override just
// the keys it names and inherit the rest.
#[derive(Deserialize, Default, Clone)]
struct RawBarSettings {
    top: Option<BarEdgeMode>,
    bottom: Option<BarEdgeMode>,
    left: Option<BarEdgeMode>,
    right: Option<BarEdgeMode>,
    top_thickness: Option<u32>,
    bottom_thickness: Option<u32>,
    left_thickness: Option<u32>,
    right_thickness: Option<u32>,
    top_lip_length: Option<u32>,
    bottom_lip_length: Option<u32>,
    left_lip_length: Option<u32>,
    right_lip_length: Option<u32>,
    inner_radius: Option<u32>,
    color: Option<String>,
    opacity: Option<f32>,
    backdrop_tonemap: Option<bool>,
    backdrop_blur: Option<bool>,
    refract: Option<bool>,
    modules: Option<RawBarModules>,
    font: Option<String>,
    font_size: Option<f32>,
    padding: Option<f32>,
    spacing: Option<f32>,
    edge_padding: Option<f32>,
    text_color: Option<String>,
    accent: Option<String>,
    pill_color: Option<String>,
    pill_radius: Option<f32>,
    pill_padding: Option<f32>,
    edge_glow: Option<bool>,
    edge_glow_nits: Option<f32>,
    edge_glow_length: Option<f32>,
    map: Option<RawBarMap>,
}

/// `RawBarSettings` with each listed key taken from `over` first, then `self`, and the
/// `extra` fields spelled out; the struct literal fails to compile if a key is missed.
macro_rules! layered_settings {
    ($self:ident, $over:ident; $($f:ident),* ; $($extra:tt)*) => {
        RawBarSettings { $($f: $over.$f.clone().or_else(|| $self.$f.clone()),)* $($extra)* }
    };
}

/// `RawBarSettings` copied key for key out of a `RawBar`.
macro_rules! copy_settings {
    ($src:ident; $($f:ident),*) => {
        RawBarSettings { $($f: $src.$f.clone()),* }
    };
}

impl RawBarSettings {
    /// `over`'s keys win; anything `over` leaves unset falls through to `self`.
    fn layered(&self, over: &RawBarSettings) -> RawBarSettings {
        layered_settings!(
            self, over;
            top, bottom, left, right, top_thickness, bottom_thickness, left_thickness, right_thickness,
            top_lip_length, bottom_lip_length, left_lip_length, right_lip_length, inner_radius, color, opacity,
            backdrop_tonemap, backdrop_blur, refract, font, font_size, padding, spacing, edge_padding,
            text_color, accent, pill_color, pill_radius, pill_padding, edge_glow, edge_glow_nits,
            edge_glow_length;
            modules: layer_modules(&self.modules, &over.modules),
            map: match (&self.map, &over.map) {
                (Some(b), Some(o)) => Some(b.layered(o)),
                (b, o) => o.clone().or_else(|| b.clone()),
            },
        )
    }
}

#[derive(Deserialize, Default, Clone)]
struct RawBarMap {
    width: Option<f32>,
    height: Option<f32>,
    row_height: Option<f32>,
    icon_size: Option<f32>,
    keys: Option<String>,
    terminal: Option<String>,
    max_results: Option<usize>,
    search_sources: Option<Vec<String>>,
    history: Option<bool>,
    cycle_dwell_ms: Option<u64>,
}

impl RawBarMap {
    fn layered(&self, over: &RawBarMap) -> RawBarMap {
        RawBarMap {
            width: over.width.or(self.width),
            height: over.height.or(self.height),
            row_height: over.row_height.or(self.row_height),
            icon_size: over.icon_size.or(self.icon_size),
            keys: over.keys.clone().or_else(|| self.keys.clone()),
            terminal: over.terminal.clone().or_else(|| self.terminal.clone()),
            max_results: over.max_results.or(self.max_results),
            search_sources: over.search_sources.clone().or_else(|| self.search_sources.clone()),
            history: over.history.or(self.history),
            cycle_dwell_ms: over.cycle_dwell_ms.or(self.cycle_dwell_ms),
        }
    }
}

/// Per edge, an override's slot lists replace the base's wholesale: a half
/// merged slot list (the base's `end` under the override's `center`) would be
/// surprising.
fn layer_modules(base: &Option<RawBarModules>, over: &Option<RawBarModules>) -> Option<RawBarModules> {
    match (base, over) {
        (None, None) => None,
        (Some(m), None) | (None, Some(m)) => Some(m.clone()),
        (Some(b), Some(o)) => Some(RawBarModules {
            top: o.top.clone().or_else(|| b.top.clone()),
            bottom: o.bottom.clone().or_else(|| b.bottom.clone()),
            left: o.left.clone().or_else(|| b.left.clone()),
            right: o.right.clone().or_else(|| b.right.clone()),
        }),
    }
}

// The settings are spelled out here rather than `#[serde(flatten)]`ed from
// `RawBarSettings`: the config schema test scrapes this struct's fields, and
// flatten would hide them from it.
#[derive(Deserialize, Default)]
struct RawBar {
    #[serde(default)]
    enabled: bool,
    top: Option<BarEdgeMode>,
    bottom: Option<BarEdgeMode>,
    left: Option<BarEdgeMode>,
    right: Option<BarEdgeMode>,
    top_thickness: Option<u32>,
    bottom_thickness: Option<u32>,
    left_thickness: Option<u32>,
    right_thickness: Option<u32>,
    top_lip_length: Option<u32>,
    bottom_lip_length: Option<u32>,
    left_lip_length: Option<u32>,
    right_lip_length: Option<u32>,
    inner_radius: Option<u32>,
    color: Option<String>,
    opacity: Option<f32>,
    backdrop_tonemap: Option<bool>,
    backdrop_blur: Option<bool>,
    refract: Option<bool>,
    modules: Option<RawBarModules>,
    font: Option<String>,
    font_size: Option<f32>,
    padding: Option<f32>,
    spacing: Option<f32>,
    edge_padding: Option<f32>,
    text_color: Option<String>,
    accent: Option<String>,
    pill_color: Option<String>,
    pill_radius: Option<f32>,
    pill_padding: Option<f32>,
    edge_glow: Option<bool>,
    edge_glow_nits: Option<f32>,
    edge_glow_length: Option<f32>,
    map: Option<RawBarMap>,
    clock: Option<RawBarClock>,
    cpu: Option<RawBarCpu>,
    memory: Option<RawBarMemory>,
    minimap: Option<RawBarMinimap>,
    volume: Option<RawBarVolume>,
    network: Option<RawBarNetwork>,
    tray: Option<RawBarTray>,
    layers: Option<RawBarLayers>,
    #[serde(default)]
    custom: HashMap<String, RawBarCustom>,
    #[serde(default)]
    rings: HashMap<String, RawBarRings>,
    // Singular to match the `[bar.output."<name>"]` header, same convention as
    // `[[output]]`.
    #[serde(default)]
    output: HashMap<String, RawBarSettings>,
}

impl RawBar {
    fn settings(&self) -> RawBarSettings {
        copy_settings!(
            self;
            top, bottom, left, right, top_thickness, bottom_thickness, left_thickness, right_thickness,
            top_lip_length, bottom_lip_length, left_lip_length, right_lip_length, inner_radius, color, opacity,
            backdrop_tonemap, backdrop_blur, refract, font, font_size, padding, spacing, edge_padding,
            text_color, accent, pill_color, pill_radius, pill_padding, edge_glow, edge_glow_nits,
            edge_glow_length,
            modules, map
        )
    }
}

const DEFAULT_BAR_THICKNESS: u32 = 32;


fn default_duration_ms() -> u64 {
    250
}

fn default_outer_gap() -> u32 {
    20
}

fn default_inner_gap() -> u32 {
    10
}

pub(crate) fn default_sdr_white_nits() -> f32 {
    crate::hdr_shaders::SDR_WHITE_NITS
}

impl Config {
    /// Load and resolve the config: every `*.toml` file under the user's
    /// config directory, deep-merged (see `config_loader`), if present and
    /// valid, else the built-in default. Never panics on a missing or
    /// malformed user config -- the compositor must still come up.
    pub fn load() -> Self {
        if let Some(dir) = config_dir() {
            let files = config_loader::discover_config_files(&dir);
            match config_loader::merge_all(&dir, &files) {
                Ok((table, prov)) => {
                    for msg in config_loader::check_unknown_keys(&table, &prov) {
                        note_config_problem(msg);
                    }
                    match config_loader::deserialize_merged(table) {
                        Ok(raw) => return Self::resolve(raw),
                        Err(e) => note_config_problem(format!("{e}; using built-in defaults")),
                    }
                }
                Err(e) => note_config_problem(format!("{e}; using built-in defaults")),
            }
        } else {
            note_config_problem("no config directory found; using built-in defaults".to_string());
        }
        Self::resolve(default_raw_config())
    }

    fn resolve(raw: RawConfig) -> Self {
        let mut problems = Vec::new();
        let typing_timing = resolve_typing_timing(&raw.typing, &mut problems);
        let (global_kb, global_mods, devices_raw) =
            split_scopes(raw.keybinds, raw.modifiers, RawTypingTables { global: raw.typing.global, device: raw.typing.device });
        let mut layers_raw: Vec<(String, RawLayer)> = raw.layer.into_iter().collect();
        layers_raw.sort_by(|a, b| a.0.cmp(&b.0));
        let layers_split: Vec<_> = layers_raw
            .into_iter()
            .map(|(name, l)| {
                let (kb, mods, devices) = split_scopes(l.keybinds, l.modifiers, l.typing);
                (name, l.priority, l.passthrough, l.when, l.remap, kb, mods, devices)
            })
            .collect();
        // Every modifier table, labelled for problem reports: the default device
        // tables, then each layer's own table and device tables. One name space.
        let mut mod_tables: Vec<(String, HashMap<String, RawModifier>)> =
            devices_raw.iter().map(|d| (format!("modifiers.device.\"{}\"", d.selector), d.mods.clone())).collect();
        for (name, _, _, _, _, _, mods, devices) in &layers_split {
            mod_tables.push((format!("layer.{name}.modifiers"), mods.clone()));
            for d in devices {
                mod_tables.push((format!("layer.{name}.modifiers.device.\"{}\"", d.selector), d.mods.clone()));
            }
        }
        let (vmods, mut roles) = crate::input_bindings::VirtualMods::from_scopes(global_mods, &mod_tables, &mut problems);
        let mut roles = roles.drain(..);
        let global = resolve_bind_table(global_kb.keybinds, &vmods, &mut problems);
        let keybinds = global.keybinds;
        let global_tables = crate::input_bindings::GlobalTables {
            gestures: global.gestures,
            analog: global.analog,
            analog_timing: resolve_analog_timing(raw.analog, &mut problems),
            pointer: global.pointer,
            plain_keys: global.plain_keys,
            typing: resolve_typing_table(global_kb.typing, "typing.global", &mut problems),
        };
        let mut device_scopes = Vec::new();
        for d in devices_raw {
            let role = roles.next().unwrap_or_default();
            if let Some(scope) = make_scope(&d.selector, d.keybinds, d.typing, role, &vmods, "device table", &mut problems) {
                device_scopes.push((d.selector, scope));
            }
        }
        let mut layers = Vec::new();
        for (name, priority, passthrough, when, layer_remap, kb, _mods, devices) in layers_split {
            let own_roles = roles.next().unwrap_or_default();
            let mut scopes: Vec<(String, crate::input_bindings::DeviceScope)> = Vec::new();
            for d in devices {
                let role = roles.next().unwrap_or_default();
                let what = format!("layer.{name} device table");
                if let Some(scope) = make_scope(&d.selector, d.keybinds, d.typing, role, &vmods, &what, &mut problems) {
                    scopes.push((d.selector, scope));
                }
            }
            scopes.sort_by(|a, b| a.1.selector.rank().cmp(&b.1.selector.rank()).then_with(|| a.0.cmp(&b.0)));
            let mut scopes: Vec<_> = scopes.into_iter().map(|(_, s)| s).collect();
            let own = resolve_bind_table(kb.keybinds, &vmods, &mut problems);
            let own_typing = resolve_typing_table(kb.typing, &format!("layer.{name}.typing.global"), &mut problems);
            scopes.push(crate::input_bindings::DeviceScope {
                selector: crate::input_bindings::BindingSelector::Any,
                keybinds: own.keybinds,
                gestures: own.gestures,
                analog: own.analog,
                pointer: own.pointer,
                modifiers: own_roles.0,
                modifier_also: own_roles.1,
                typing: own_typing,
                plain_keys: own.plain_keys,
            });
            let when = resolve_when(&name, when, &mut problems);
            let remap = crate::remap::RemapConfig::from_raw(layer_remap, &mut problems);
            layers.push(crate::input_bindings::Layer { name, priority, passthrough, when, scopes, remap });
        }
        let timing = resolve_gesture_timing(raw.gestures, &mut problems);
        let bindings = crate::input_bindings::InputBindings::new(device_scopes, global_tables, vmods, timing, typing_timing, layers, &mut problems);

        let remap = crate::remap::RemapConfig::from_raw(raw.remap, &mut problems);
        for problem in problems {
            note_config_problem(problem);
        }

        let outputs = raw
            .output
            .into_iter()
            .map(|o| OutputConfig {
                name: o.name,
                position: (o.position[0], o.position[1]),
                mode: o.mode.as_deref().and_then(parse_mode),
                primary: o.primary,
                transform: o.transform.as_deref().and_then(parse_transform).unwrap_or(Transform::Normal),
                hdr: o.hdr,
                wallpaper: o.wallpaper.map(expand_tilde),
                visible_columns: o.visible_columns,
            })
            .collect();

        // Clamped once and reused: `decoration`'s backdrop ceiling defaults to
        // window white, and must track the *clamped* value rather than the raw
        // one so an out-of-range `sdr_white_nits` cannot drag the backdrop
        // reference somewhere the display never goes.
        let sdr_white_nits = raw.sdr_white_nits.clamp(80.0, 300.0);
        let mut config = Config {
            visible_columns: raw.layout.visible_columns,
            diagnostics: DiagnosticsConfig { config_errors: raw.diagnostics.config_errors, watchdog_secs: raw.diagnostics.watchdog_secs },
            outer_gap: raw.layout.outer_gap,
            inner_gap: raw.layout.inner_gap,
            keybinds,
            bindings,
            remap,
            animation_duration: Duration::from_millis(raw.animation.duration_ms),
            stack_animation: resolve_stack_animation(&raw.animation),
            startup: raw.startup,
            outputs,
            window_rules: resolve_window_rules(raw.rule, raw.layout.visible_columns),
            wallpaper: WallpaperConfig {
                path: raw.wallpaper.path.map(expand_tilde),
                mode: raw.wallpaper.mode,
                // Clamped rather than rejected: this is a value users tune by
                // nudging it, and a typo'd 40 should darken to the floor, not
                // decode a black desktop or refuse to load the config.
                luminance_scale: raw.wallpaper.luminance_scale.clamp(0.05, 4.0),
                // Floored at 1: a zero interval would re-decode continuously.
                interval_seconds: raw.wallpaper.interval_seconds.max(1),
                shuffle: raw.wallpaper.shuffle,
                sdr_reference_nits: raw.wallpaper.sdr_reference_nits.clamp(80.0, 10000.0),
            },
            sdr_white_nits,
            focus_follows_mouse: raw.input.focus_follows_mouse,
            mouse_follows_focus: raw.input.mouse_follows_focus,
            decoration: resolve_decoration(raw.decoration, sdr_white_nits),
            idle: IdleConfig {
                enabled: raw.idle.enabled,
                screen_off_seconds: raw.idle.screen_off_seconds,
                inhibit_when_fullscreen: raw.idle.inhibit_when_fullscreen,
            },
            fullscreen: FullscreenConfig {
                overlay_above: raw.fullscreen.overlay_above,
                above_namespaces: raw.fullscreen.above_namespaces,
                sdr_mode: raw.fullscreen.sdr_mode,
            },
            lock: LockConfig {
                // Always opaque: the lock screen never shows what is behind it.
                color: match parse_color(&raw.lock.color) {
                    Some(c) => Color32F::new(c.r(), c.g(), c.b(), 1.0),
                    None => {
                        note_config_problem(format!("unparseable lock color {:?}; using black", raw.lock.color));
                        Color32F::new(0.0, 0.0, 0.0, 1.0)
                    }
                },
                command: raw.lock.command,
            },
            theme: resolve_theme(raw.theme, sdr_white_nits),
            bar: resolve_bar(raw.bar),
            indicators: IndicatorsConfig {
                enabled: raw.indicators.enabled,
                width: raw.indicators.width,
                color: resolve_indicator_color(&raw.indicators.color),
            },
            stack_indicator: resolve_stack_indicator(raw.stack_indicator),
            learn: resolve_learn(raw.learn),
        };
        // The login screen runs no session: nothing to autostart, no screen
        // blanking under the greeter, no user hook. Applied here so a config
        // reload cannot bring any of them back.
        if crate::greeter_mode() {
            config.startup.clear();
            config.idle.enabled = false;
            config.theme.on_change = None;
        }
        config
    }

    /// Re-read and re-merge every `*.toml` file under the user's config
    /// directory for hot-reload. Returns `None` if there's nothing to load or
    /// the merge/parse fails -- the caller keeps its current config
    /// (keep-last-good), so a broken edit never disturbs the running session.
    /// Distinct from [`load`](Self::load), which substitutes the built-in
    /// default at startup: on reload we deliberately do *not* fall back to
    /// default, preserving the last set of working binds.
    pub fn reload() -> Option<Config> {
        let dir = config_dir()?;
        let files = config_loader::discover_config_files(&dir);
        let (table, prov) = config_loader::merge_all(&dir, &files)
            .map_err(|e| note_config_problem(format!("config reload failed ({e}); keeping current config")))
            .ok()?;
        for msg in config_loader::check_unknown_keys(&table, &prov) {
            note_config_problem(msg);
        }
        let raw = config_loader::deserialize_merged(table)
            .map_err(|e| note_config_problem(format!("config reload failed ({e}); keeping current config")))
            .ok()?;
        Some(Config::resolve(raw))
    }

    /// Resolve which output/column/row a new window should land in, per
    /// matching `[[rule]]` entries. Rules accumulate in file order like
    /// `DecorationConfig::style_for` -- a later matching rule overrides only
    /// the fields it names, so a broad rule plus a narrow correction works
    /// the obvious way. Returns all-`None` when nothing matches, which the
    /// caller (see `handlers/compositor.rs`) takes as "use default placement".
    pub fn window_placement_for(&self, app_id: Option<&str>, title: Option<&str>) -> WindowPlacement {
        let mut placement = WindowPlacement::default();
        for rule in &self.window_rules {
            if rule.matches(app_id, title) {
                if rule.output.is_some() {
                    placement.output = rule.output.clone();
                }
                if rule.column.is_some() {
                    placement.column = rule.column;
                }
                if rule.row.is_some() {
                    placement.row = rule.row;
                }
            }
        }
        placement
    }
}

/// The user's config directory merged into one table, with the file behind each
/// key path, for the learn overlay: it explains and edits bindings by the TOML
/// they were written in, which the resolved `Config` no longer carries. `None`
/// when there is no config directory or it does not merge.
pub(crate) fn load_raw_sources() -> Option<(PathBuf, toml::Table, std::collections::HashMap<String, PathBuf>)> {
    let dir = config_dir()?;
    let files = config_loader::discover_config_files(&dir);
    let (table, prov) = config_loader::merge_all(&dir, &files).ok()?;
    Some((dir, table, prov))
}

#[cfg(test)]
pub(crate) fn config_loader_files_for_tests(dir: &std::path::Path) -> Option<(toml::Table, std::collections::HashMap<String, PathBuf>)> {
    let files = config_loader::discover_config_files(dir);
    config_loader::merge_all(dir, &files).ok()
}

/// `$XDG_CONFIG_HOME/rubix`, falling back to `~/.config/rubix`. The root
/// directory recursively walked for `*.toml` config files.
pub fn config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("rubix"));
        }
    }
    std::env::var("HOME").ok().map(|home| PathBuf::from(home).join(".config/rubix"))
}

/// Directory to hand the file watcher: the canonicalized config root, so a
/// stow symlink (e.g. `~/.config/rubix` -> the dotfiles repo) is followed to
/// the real directory -- watching the symlink's own parent would miss writes
/// to the target tree. Watched recursively by the caller, since config files
/// can live in nested subdirectories. Returns `None` when the config
/// directory doesn't exist at all -- the compiled-in default can't be
/// hot-reloaded, so there is simply nothing to watch.
pub fn config_watch_target() -> Option<PathBuf> {
    config_dir()?.canonicalize().ok()
}

/// True when a filesystem event warrants a config reload: it touches a
/// `*.toml` file and is a content, create, or delete change. Bare metadata
/// touches are filtered out -- our own read bumps the file's access time, and
/// reacting to that would feed back into an endless reload loop
/// (self-limiting under `relatime`, but cheap to rule out regardless).
pub fn should_reload(event: &calloop_notify::notify::Event) -> bool {
    use calloop_notify::notify::event::{EventKind, ModifyKind};

    let touches_config = event.paths.iter().any(|p| config_loader::has_config_extension(p));
    let is_write = match &event.kind {
        EventKind::Create(_) | EventKind::Remove(_) => true,
        EventKind::Modify(kind) => !matches!(kind, ModifyKind::Metadata(_)),
        _ => false,
    };
    touches_config && is_write
}

/// Parse a mode string like `"1280x400"` into `(width, height)`. Returns `None`
/// (with a warning) on anything that doesn't split cleanly into two ints on
/// 'x' -- an unparseable mode falls back to the output's preferred mode rather
/// than failing config resolution.
fn parse_mode(mode: &str) -> Option<(i32, i32)> {
    let Some((w, h)) = mode.split_once('x') else {
        note_config_problem(format!("malformed output mode '{mode}'; falling back to preferred mode"));
        return None;
    };
    match (w.trim().parse::<i32>(), h.trim().parse::<i32>()) {
        (Ok(w), Ok(h)) => Some((w, h)),
        _ => {
            note_config_problem(format!("malformed output mode '{mode}'; falling back to preferred mode"));
            None
        }
    }
}

/// Parse a `transform` string (e.g. `"270"`, `"flipped-90"`, `"right"`) into a
/// [`Transform`]. Unrecognized strings warn and return `None`, falling back to
/// `Transform::Normal` at the call site rather than failing config resolution.
fn parse_transform(transform: &str) -> Option<Transform> {
    match transform {
        "normal" | "0" => Some(Transform::Normal),
        "90" => Some(Transform::_90),
        "180" => Some(Transform::_180),
        "270" => Some(Transform::_270),
        "flipped" => Some(Transform::Flipped),
        "flipped-90" => Some(Transform::Flipped90),
        "flipped-180" => Some(Transform::Flipped180),
        "flipped-270" => Some(Transform::Flipped270),
        // NOTE: xrandr-style aliases for how Max thinks about rotation direction.
        // This CW/CCW mapping is a best guess and has NOT been hardware-verified;
        // if `left`/`right` come out rotated the wrong way on real hardware, swap
        // these two arms (_90 <-> _270).
        "left" => Some(Transform::_90),
        "right" => Some(Transform::_270),
        _ => {
            note_config_problem(format!("unrecognized output transform '{transform}'; falling back to normal"));
            None
        }
    }
}

/// The keysym the standard evdev xkb keymap gives F13..F24 where it is not the
/// F-key itself (symbols/inet): the F-key names then never match a key press.
fn standard_keymap_f_key(name: &str) -> Option<&'static str> {
    Some(match name {
        "F13" => "XF86Tools",
        "F14" => "XF86Launch5",
        "F15" => "XF86Launch6",
        "F16" => "XF86Launch7",
        "F17" => "XF86Launch8",
        "F18" => "XF86Launch9",
        "F20" => "XF86AudioMicMute",
        "F21" => "XF86TouchpadToggle",
        "F22" => "XF86TouchpadOn",
        "F23" => "XF86TouchpadOff",
        _ => return None,
    })
}

/// Parse a chord like `"Alt+Return"` into a resolved [`Keybind`]. Modifier tokens
/// are case-insensitive; the final token is an xkb keysym name. An unknown key
/// name drops the bind (with a warning) rather than aborting startup.
fn parse_chord(chord: &str, chain: Vec<NavAction>, vmod_names: &crate::input_bindings::VirtualMods) -> Option<Keybind> {
    let Some(action) = chain.first().cloned() else {
        note_config_problem(format!("chord '{chord}' has an empty action list; ignoring bind"));
        return None;
    };
    let mut mods = crate::input_bindings::ModKey::default();
    let mut keysym = None;

    for token in chord.split('+').map(str::trim) {
        match crate::emit_key::RealMod::parse(token) {
            Some(real) => mods.set(real),
            None => {
                if let Some(bit) = vmod_names.bit(token) {
                    mods.vmods |= 1u64 << bit;
                    continue;
                }
                let sym = keysym_from_name(token, KEYSYM_NO_FLAGS).raw();
                if sym == 0 {
                    note_config_problem(format!("unknown key '{token}' in chord '{chord}'; ignoring bind"));
                    return None;
                }
                if let Some(real) = standard_keymap_f_key(token) {
                    note_config_problem(format!(
                        "'{token}' in chord '{chord}' never fires with the standard keymap; it produces {real} - bind \"{real}\""
                    ));
                }
                keysym = Some(sym);
            }
        }
    }

    Some(Keybind {
        mods,
        keysym: keysym?,
        description: None,
        action,
        chain: chain.into(),
    })
}

/// A layer's `when` entries. One with no fields would match every window, so
/// it is reported and dropped rather than silently switching the layer on.
fn resolve_when(layer: &str, raw: Vec<RawWindowMatch>, problems: &mut Vec<String>) -> Vec<WindowMatcher> {
    let mut out = Vec::new();
    for m in raw {
        let matcher = WindowMatcher { app_id: m.app_id, title: m.title, effects_locked: m.effects_locked, fullscreen: m.fullscreen };
        if matcher.is_empty() {
            problems.push(format!("layer.{layer}: a `when` entry with no fields would match every window; ignoring it"));
        } else {
            out.push(matcher);
        }
    }
    out
}

/// The first `EmitKey` in a chain whose text does not parse.
fn bad_emit_key(chain: &[NavAction]) -> Option<String> {
    chain.iter().find_map(|a| match a {
        NavAction::EmitKey(text) => crate::emit_key::EmitKey::parse(text).err(),
        _ => None,
    })
}

/// The first `DeviceControl` in a chain whose device, control or value is malformed.
fn bad_device_control(chain: &[NavAction]) -> Option<String> {
    chain.iter().find_map(|a| match a {
        NavAction::DeviceControl { device, control, value } => crate::device_control::value_problem(device, control, value),
        _ => None,
    })
}

/// One device selector's raw tables, from `[keybinds.device]` and `[modifiers.device]`.
struct RawScope {
    selector: String,
    keybinds: HashMap<String, RawBinding>,
    mods: HashMap<String, RawModifier>,
    typing: HashMap<String, RawTypingKey>,
}

/// A table pair's global half: its chords and typing keys.
struct RawGlobal {
    keybinds: HashMap<String, RawBinding>,
    typing: HashMap<String, RawTypingKey>,
}

/// Split a `[keybinds]` + `[modifiers]` pair into its global tables and one
/// `RawScope` per distinct device selector text, sorted by selector.
#[allow(clippy::type_complexity)]
fn split_scopes(
    keybinds: RawKeybinds,
    modifiers: RawModifiers,
    typing: RawTypingTables,
) -> (RawGlobal, HashMap<String, RawModifier>, Vec<RawScope>) {
    let mut by_selector: std::collections::BTreeMap<String, RawScope> = Default::default();
    fn scope(map: &mut std::collections::BTreeMap<String, RawScope>, selector: String) -> &mut RawScope {
        map.entry(selector.clone()).or_insert_with(|| RawScope {
            selector,
            keybinds: HashMap::new(),
            mods: HashMap::new(),
            typing: HashMap::new(),
        })
    }
    for (selector, keybinds) in keybinds.device {
        scope(&mut by_selector, selector).keybinds = keybinds;
    }
    for (selector, mods) in modifiers.device {
        scope(&mut by_selector, selector).mods = mods;
    }
    for (selector, typing) in typing.device {
        scope(&mut by_selector, selector).typing = typing;
    }
    (RawGlobal { keybinds: keybinds.global, typing: typing.global }, modifiers.global, by_selector.into_values().collect())
}

/// Resolve one device table; a selector that parses to nothing is reported and dropped.
fn make_scope(
    selector: &str,
    keybinds: HashMap<String, RawBinding>,
    typing: HashMap<String, RawTypingKey>,
    roles: crate::input_bindings::ModifierRoles,
    vmods: &crate::input_bindings::VirtualMods,
    what: &str,
    problems: &mut Vec<String>,
) -> Option<crate::input_bindings::DeviceScope> {
    let Some(parsed) = crate::input_bindings::BindingSelector::parse(selector) else {
        problems.push(format!("{what} '{selector}' is not 'vendor:product' (hex), 'name:<text>' or a profile name; ignoring it"));
        return None;
    };
    let t = resolve_bind_table(keybinds, vmods, problems);
    let typing = resolve_typing_table(typing, &format!("{what} '{selector}' typing"), problems);
    Some(crate::input_bindings::DeviceScope {
        selector: parsed,
        keybinds: t.keybinds,
        gestures: t.gestures,
        analog: t.analog,
        pointer: t.pointer,
        modifiers: roles.0,
        modifier_also: roles.1,
        typing,
        plain_keys: t.plain_keys,
    })
}

fn resolve_typing_timing(raw: &RawTyping, problems: &mut Vec<String>) -> crate::typing::TypingTiming {
    use crate::typing::TypingTiming;
    let d = TypingTiming::default();
    let mut pick = |name: &str, value: Option<u64>, default: u64| match value {
        Some(0) => {
            problems.push(format!("typing.{name} must be above 0; using {default}"));
            default
        }
        Some(v) => v,
        None => default,
    };
    TypingTiming {
        tapping_term_ms: pick("tapping_term_ms", raw.tapping_term_ms, d.tapping_term_ms),
        long_ms: pick("long_ms", raw.long_ms, d.long_ms),
        streak_ms: pick("streak_ms", raw.streak_ms, d.streak_ms),
        dwell_ms: raw.dwell_ms.unwrap_or(d.dwell_ms),
    }
}

/// Resolve one `[typing]` key table. Bad entries are reported and dropped; an
/// entry with neither `hold` nor `long` is an explicit plain key.
fn resolve_typing_table(
    raw: HashMap<String, RawTypingKey>,
    table: &str,
    problems: &mut Vec<String>,
) -> HashMap<u16, Option<crate::typing::TypingSpec>> {
    use crate::typing::{TypingKind, TypingSpec};
    let mut entries: Vec<_> = raw.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = HashMap::new();
    for (name, key) in entries {
        let Some(code) = crate::evdev_keys::key_code(&name) else {
            problems.push(format!("{table}: unknown key '{name}'; ignoring it"));
            continue;
        };
        let kind = match (&key.hold, &key.long) {
            (None, None) => None,
            (Some(_), Some(_)) => {
                problems.push(format!("{table}: '{name}' sets both hold and long; pick one, ignoring the key"));
                continue;
            }
            (Some(hold), None) => {
                let held = crate::emit_key::modifier_code(hold).or_else(|| crate::evdev_keys::key_code(hold));
                match held {
                    Some(hold) => Some(TypingKind::HoldTap { hold }),
                    None => {
                        problems.push(format!("{table}: '{name}' hold = '{hold}' is not a key; ignoring it"));
                        continue;
                    }
                }
            }
            (None, Some(long)) => match crate::emit_key::EmitKey::parse(long) {
                Ok(alt) => Some(TypingKind::Long { alt }),
                Err(e) => {
                    problems.push(format!("{table}: '{name}' {e}; ignoring it"));
                    continue;
                }
            },
        };
        let term = match kind {
            Some(TypingKind::HoldTap { .. }) => key.tapping_term_ms,
            _ => key.long_ms,
        };
        if kind.is_some() && term == Some(0) {
            problems.push(format!("{table}: '{name}' has a zero term; ignoring the key"));
            continue;
        }
        out.insert(code, kind.map(|kind| TypingSpec { kind, term_ms: term, streak_ms: key.streak_ms, dwell_ms: key.dwell_ms }));
    }
    out
}

/// Whether the config loader would accept `key = value` in a `[typing]` key
/// table; the error is its message.
pub(crate) fn validate_typing_entry(key: &str, value: &toml::Value) -> Result<(), String> {
    let raw = RawTypingKey::deserialize(value.clone()).map_err(|e| e.to_string())?;
    let mut problems = Vec::new();
    let table = resolve_typing_table(HashMap::from([(key.to_owned(), raw)]), "typing", &mut problems);
    if table.is_empty() || !problems.is_empty() { Err(problems.join("; ")) } else { Ok(()) }
}

struct BindTable {
    keybinds: Vec<Keybind>,
    gestures: Vec<crate::input_bindings::GestureBinding>,
    analog: Vec<crate::input_bindings::AnalogBinding>,
    pointer: Vec<crate::pointer_bindings::PointerBinding>,
    plain_keys: Vec<(String, u16)>,
}

/// Resolve one table of `[keybinds]` entries: plain chords, gesture triggers
/// (`"F17:Tap"`, which carry a `:`) and pointer triggers (`"M5+ScrollDown"`,
/// whose last token names a wheel direction or a mouse button). Bad entries
/// are reported and dropped.
fn resolve_bind_table(
    raw: HashMap<String, RawBinding>,
    vmods: &crate::input_bindings::VirtualMods,
    problems: &mut Vec<String>,
) -> BindTable {
    use crate::pointer_bindings::{is_drag_action, parse_pointer_trigger, PointerBinding, PointerTrigger};
    let mut entries: Vec<_> = raw.into_iter().collect();
    // Map order is arbitrary; first-match lookup must not depend on it.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut table = BindTable { keybinds: Vec::new(), gestures: Vec::new(), analog: Vec::new(), pointer: Vec::new(), plain_keys: Vec::new() };
    for (chord, binding) in entries {
        let (chain, description) = binding.into_parts();
        if let Some(e) = bad_emit_key(&chain).or_else(|| bad_device_control(&chain)) {
            problems.push(format!("keybinds: '{chord}': {e}; ignoring bind"));
            continue;
        }
        if crate::input_bindings::is_analog_trigger(&chord) {
            let mut binding = match crate::input_bindings::parse_analog_trigger(&chord, vmods) {
                Ok(b) => b,
                Err(e) => {
                    problems.push(format!("keybinds: {e}; ignoring bind"));
                    continue;
                }
            };
            if chain.is_empty() {
                problems.push(format!("chord '{chord}' has an empty action list; ignoring bind"));
                continue;
            }
            binding.chain = chain;
            binding.description = description;
            table.analog.push(binding);
        } else if chord.contains(':') {
            let trigger = match crate::input_bindings::parse_gesture_trigger(&chord, vmods) {
                Ok(t) => t,
                Err(e) => {
                    problems.push(format!("keybinds: {e}; ignoring bind"));
                    continue;
                }
            };
            if chain.is_empty() {
                problems.push(format!("chord '{chord}' has an empty action list; ignoring bind"));
                continue;
            }
            table.gestures.push(crate::input_bindings::GestureBinding {
                mods: trigger.mods,
                code: trigger.code,
                gesture: trigger.gesture,
                depth: trigger.depth,
                chain,
                description,
            });
        } else if let Some(parsed) = parse_pointer_trigger(&chord, vmods) {
            let p = match parsed {
                Ok(p) => p,
                Err(e) => {
                    problems.push(format!("keybinds: {e}; ignoring bind"));
                    continue;
                }
            };
            if chain.is_empty() {
                problems.push(format!("chord '{chord}' has an empty action list; ignoring bind"));
                continue;
            }
            let drag = matches!(p.trigger, PointerTrigger::Drag(_));
            if drag && !chain.iter().any(is_drag_action) {
                problems.push(format!("keybinds: '{chord}' is a drag trigger and needs SwapWindow or MoveWindow; ignoring bind"));
                continue;
            }
            if !drag && chain.iter().any(is_drag_action) {
                problems.push(format!("keybinds: SwapWindow and MoveWindow only work on a drag trigger ('{chord}'); they do nothing here"));
            }
            table.pointer.push(PointerBinding {
                mods: p.mods,
                trigger: p.trigger,
                chain: chain.into(),
                description,
            });
        } else if let Some(mut kb) = parse_chord(&chord, chain, vmods) {
            kb.description = description;
            // Evdev names and xkb keysym names agree for letters, digits and F-keys,
            // which is where gesture roles live; others simply go unchecked.
            if let Some(code) = chord.rsplit('+').next().and_then(crate::evdev_keys::key_code) {
                table.plain_keys.push((chord.clone(), code));
            }
            table.keybinds.push(kb);
        }
    }
    table
}

fn resolve_analog_timing(raw: RawAnalog, problems: &mut Vec<String>) -> crate::input_bindings::AnalogTiming {
    use crate::analog::MAX_DEPTH;
    fn clamp(value: u8, what: String, problems: &mut Vec<String>) -> u8 {
        if value >= MAX_DEPTH {
            problems.push(format!("analog: {what} must be below {MAX_DEPTH}; using {}", MAX_DEPTH - 1));
            MAX_DEPTH - 1
        } else {
            value
        }
    }
    let hysteresis = clamp(raw.hysteresis, "hysteresis".into(), problems);
    let mut per_key = HashMap::new();
    let mut hold_ms_per_key = HashMap::new();
    let mut keys: Vec<_> = raw.key.into_iter().collect();
    keys.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, over) in keys {
        let Some(code) = crate::evdev_keys::key_code(&name) else {
            problems.push(format!("analog.key: unknown key '{name}'; ignoring it"));
            continue;
        };
        if let Some(h) = over.hysteresis {
            per_key.insert(code, clamp(h, format!("key '{name}' hysteresis"), problems));
        }
        if let Some(ms) = over.hold_ms {
            hold_ms_per_key.insert(code, ms);
        }
    }
    crate::input_bindings::AnalogTiming { hysteresis, per_key, hold_ms: raw.hold_ms, hold_ms_per_key }
}

fn resolve_gesture_timing(raw: RawGestures, problems: &mut Vec<String>) -> crate::input_bindings::GestureTiming {
    use crate::input_bindings::{DEFAULT_DOUBLE_TAP_MS, DEFAULT_LONG_TAP_MS, DEFAULT_SCROLL_DISTANCE};
    fn positive(value: u64, default: u64, what: String, problems: &mut Vec<String>) -> u64 {
        if value == 0 {
            problems.push(format!("gestures: {what} must be above 0; using {default}"));
            default
        } else {
            value
        }
    }
    let long = positive(raw.long_tap_ms, DEFAULT_LONG_TAP_MS, "long_tap_ms".into(), problems);
    let double = positive(raw.double_tap_ms, DEFAULT_DOUBLE_TAP_MS, "double_tap_ms".into(), problems);
    let scroll = positive(raw.scroll_distance as u64, DEFAULT_SCROLL_DISTANCE as u64, "scroll_distance".into(), problems) as u32;
    let mut per_key = HashMap::new();
    for (name, over) in raw.key {
        let Some(code) = crate::evdev_keys::key_code(&name) else {
            problems.push(format!("gestures.key: unknown key '{name}'; ignoring it"));
            continue;
        };
        let l = over.long_tap_ms.map(|v| positive(v, long, format!("key '{name}' long_tap_ms"), problems));
        let d = over.double_tap_ms.map(|v| positive(v, double, format!("key '{name}' double_tap_ms"), problems));
        per_key.insert(code, (l, d));
    }
    let mut per_device = Vec::new();
    for (selector, over) in raw.device {
        let Some(parsed) = crate::input_bindings::BindingSelector::parse(&selector) else {
            problems.push(format!("gestures.device '{selector}' is not 'vendor:product' (hex), 'name:<text>' or a profile name; ignoring it"));
            continue;
        };
        let l = over.long_tap_ms.map(|v| positive(v, long, format!("device '{selector}' long_tap_ms"), problems));
        let d = over.double_tap_ms.map(|v| positive(v, double, format!("device '{selector}' double_tap_ms"), problems));
        per_device.push((selector, parsed, l, d));
    }
    crate::input_bindings::GestureTiming::new(long, double, scroll, per_key, per_device)
}


// ---- decoration (HDR Phase 5b) ----

/// How one window is dressed in one focus state: its border's appearance and
/// its own opacity.
///
/// Named for the window rather than the border because it no longer describes
/// only the border -- `opacity` applies to the window's own surface. Both are
/// selected by the same rules (class, title, focus), so they share a struct
/// rather than duplicating the matching.
///
/// `luminance_nits: None` means "no opinion" -- the border sits at SDR white
/// like every other SDR element, which is also what happens on any non-HDR
/// output regardless of what this says.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowStyle {
    pub color: Color32F,
    pub luminance_nits: Option<f32>,
    /// How far the glow reaches beyond the ring, in logical pixels. `0`
    /// (the default) draws a plain ring with no glow at all.
    pub glow_margin: u32,
    /// Shapes how quickly the glow gives out. `1.0` is linear; higher values
    /// keep the glow tight to the border, lower values spread it.
    pub glow_falloff: f32,
    /// The window's own opacity, `0.0`-`1.0`. `1.0` (the default) leaves the
    /// window untouched and preserves every optimization an opaque window
    /// gets.
    pub opacity: f32,
    /// Cap the backdrop quad's highlights at `sdr_reference_nits` instead of
    /// letting the raw HDR wallpaper show through. `false` (the default)
    /// preserves existing behaviour.
    pub backdrop_tonemap: bool,
    /// Sample the pre-blurred backdrop buffer instead of the sharp wallpaper.
    /// `false` (the default) preserves existing behaviour.
    pub backdrop_blur: bool,
    /// Refract the backdrop quad through a faceted crystal-like field instead
    /// of showing the wallpaper flat. `false` (the default) preserves existing
    /// behaviour.
    pub refract: bool,
    /// Which animation, if any, modulates the border ring. `None` (the
    /// default) is the plain static ring -- see `BorderEffect::None`.
    pub effect: BorderEffect,
    /// Cycles per second. Clamped to [0.01, 20.0] at resolve time.
    pub effect_speed: f32,
    /// The luminance the effect peaks at on an HDR output, in nits. `None`
    /// leaves the ring's colour alone and the effect modulates alpha only.
    pub effect_luminance_nits: Option<f32>,
    /// How far the effect dips the ring's alpha at its trough, 0.0-1.0.
    /// `0.0` modulates nothing but colour -- which, paired with
    /// `effect_luminance_nits`, is a pure luminance animation an SDR
    /// compositor cannot express.
    pub effect_depth: f32,
    /// Ticks per second the effect is sampled at. The ring's inputs quantise
    /// to this, so a 24 fps effect rebuilds (and damages) 24 times a second
    /// on a 165 Hz panel instead of 165. Clamped to [1, 240].
    pub effect_fps: u32,
    /// How long the effect runs after the window enters this state before it
    /// eases out to the steady border, in milliseconds. `0` loops forever.
    pub effect_settle_ms: u32,
    /// Dash length in logical pixels (`BorderEffect::Dashes`).
    pub dash_length: f32,
    /// Gap between dashes in logical pixels (`BorderEffect::Dashes`).
    pub dash_gap: f32,
    /// Crossfade time between the active and inactive look on a focus change,
    /// in milliseconds. `0` switches instantly.
    pub focus_fade_ms: u32,
    /// A focus sweep in flight over this window, filled in per frame.
    pub sweep: Option<crate::border_fx::SweepDraw>,
    /// A sweep-to-effect handoff in flight over this window, filled in per frame.
    pub handoff: Option<crate::border_fx::HandoffDraw>,
}

impl WindowStyle {
    /// Whether the effect changes over time. A `Dashes` ring at the minimum speed
    /// (what `effect_speed = 0` clamps to) is static, so it asks for no ticks.
    pub fn effect_animates(&self) -> bool {
        match self.effect {
            BorderEffect::None => false,
            BorderEffect::Dashes => self.effect_speed > crate::border_fx::STATIC_SPEED,
            _ => true,
        }
    }
}

impl Default for DecorationConfig {
    /// The resolved defaults, for callers (tests, mostly) that want a
    /// baseline `DecorationConfig` without going through TOML parsing.
    fn default() -> Self {
        resolve_decoration(RawDecoration::default(), default_sdr_white_nits())
    }
}

/// Resolved `[decoration]`. `active`/`inactive` are the fallbacks; `rules` are
/// consulted first, in config order.
pub struct DecorationConfig {
    /// Logical pixels, drawn outside the client rect. `0` disables borders
    /// entirely and short-circuits all decoration work in the render path.
    pub border_width: u32,
    /// Corner radius in logical pixels. `0` (the default) disables rounding
    /// entirely and keeps the batched, un-attributed element path every
    /// backend used before rounding existed.
    pub corner_radius: u32,
    pub active: WindowStyle,
    pub inactive: WindowStyle,
    pub rules: Vec<BorderRule>,
    /// Layered over the resolved style (after the rules) for a focused /
    /// unfocused window that sits in a stacked group. Empty by default, which
    /// leaves a stacked window dressed exactly like an unstacked one.
    pub stacked_active: StyleOverride,
    pub stacked_inactive: StyleOverride,
    /// Opacity for a window covered by others. `1.0` (the default) disables
    /// the whole occlusion check, including its per-frame geometry work.
    pub obscured_opacity: f32,
    /// How covered a window must be, 0.0-1.0, before it counts as obscured.
    pub obscured_threshold: f32,
    /// Blur radius for the backdrop, in logical pixels. Global rather than
    /// per-rule: each distinct radius needs its own precomputed buffer, and a
    /// 4K 16-bit RGBA wallpaper is already ~66 MB. `0` disables blur
    /// entirely and skips the blur work at decode time.
    pub backdrop_blur_radius: u32,
    /// Ceiling, in nits, for the backdrop quad's highlights. Separate from
    /// `sdr_reference_nits`, which normalises the *whole* wallpaper for an SDR
    /// output and is deliberately large; this one answers a different
    /// question -- "how bright may what shows through a window get" -- and its
    /// natural answer is window white. Defaults to the live `sdr_white_nits`.
    ///
    /// The roll-off knee sits at `0.8x` this value, so a setting above the
    /// wallpaper's actual peak luminance makes the cap an exact no-op.
    /// Clamped to `[10.0, 10000.0]` -- the floor is far below
    /// `sdr_white_nits`'s own `[80, 300]` because useful values here are
    /// expected to sit well *under* window white.
    pub backdrop_luminance_nits: f32,
    /// Peak ray offset for the crystal-facet backdrop refraction, in logical
    /// pixels. Scaled by the output scale before it reaches the shader.
    /// Clamped to `[0.0, 200.0]`.
    pub refract_strength: f32,
    /// Facet cell size for the backdrop refraction, in logical pixels.
    /// Scaled by the output scale before it reaches the shader. Clamped to
    /// `[4.0, 2000.0]`.
    pub refract_facet_size: f32,
    /// Per-channel dispersion spread, `0.0`-`1.0`, before the seam
    /// amplification the shader applies. Clamped to `[0.0, 1.0]`.
    pub refract_dispersion: f32,
    /// Whether ANY style or rule names an effect other than `None`.
    ///
    /// The per-frame "is anything animating" check consults this first, so a
    /// config that never asked for an effect pays a single bool test rather
    /// than a walk over every window resolving styles.
    pub any_effect: bool,
    /// `[decoration.sharing]`: the look of a window being screen-shared.
    /// `None` (table absent) is off.
    pub sharing: Option<SharingConfig>,
    pub focus_sweep: FocusSweepConfig,
}

/// Resolved `[decoration.sharing]`.
pub struct SharingConfig {
    pub style: StyleOverride,
    /// Also dress every window on an output that is being captured whole.
    pub include_monitor_shares: bool,
}

/// How the focus sweep travels.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SweepStyle {
    /// Two heads leave the entry point in opposite directions and meet on the far side.
    #[default]
    Split,
    /// One head goes clockwise all the way round.
    Single,
}

/// Resolved `[decoration.focus_sweep]`.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusSweepConfig {
    pub enabled: bool,
    pub style: SweepStyle,
    pub duration_ms: u32,
    /// Tail length as a fraction of the perimeter.
    pub length: f32,
    /// `None` follows the window's active colour.
    pub color: Option<Color32F>,
    /// `None` picks a level above the border's own.
    pub nits: Option<f32>,
    pub easing: Easing,
    pub min_interval_ms: u32,
    /// Anchor the active effect where the sweep ends and grow it out from there.
    pub handoff: bool,
    pub grow_ms: u32,
}

impl Default for FocusSweepConfig {
    fn default() -> Self {
        resolve_focus_sweep(RawFocusSweep::default())
    }
}

/// A conditional override. `app_id`/`title` are case-insensitive substring
/// tests; `effects_locked`, when set, requires the window's effects-lock state
/// (see `RubixState::effects_locked_windows`) to equal it exactly. All set
/// matchers must match (AND), and a rule with none of them set matches every
/// window (useful as a catch-all placed last).
pub struct BorderRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    /// `Some(true)` matches only locked windows, `Some(false)` only unlocked
    /// ones, `None` is not a constraint.
    pub effects_locked: Option<bool>,
    pub active: StyleOverride,
    pub inactive: StyleOverride,
}

/// The fields one rule sets, each independently optional.
///
/// Every field is separate so a rule can change exactly one thing -- setting
/// only `active_opacity` should dim a window without also deciding its border
/// colour. An earlier design required a rule to name a colour before any of its
/// other fields applied, which meant an opacity-only rule silently did nothing.
///
/// `luminance_nits` is doubly optional on purpose: the outer layer is "did the
/// rule mention it", the inner is "did it ask for no opinion" (a zero or
/// negative value). Collapsing them would make `= 0` indistinguishable from
/// omitting the key.
#[derive(Default)]
pub struct StyleOverride {
    pub color: Option<Color32F>,
    pub luminance_nits: Option<Option<f32>>,
    pub glow_margin: Option<u32>,
    pub glow_falloff: Option<f32>,
    pub opacity: Option<f32>,
    pub backdrop_tonemap: Option<bool>,
    pub backdrop_blur: Option<bool>,
    pub refract: Option<bool>,
    pub effect: Option<BorderEffect>,
    pub effect_speed: Option<f32>,
    /// Doubly optional for the same reason `luminance_nits` already is --
    /// outer = "did the rule mention it", inner = "did it ask for no
    /// opinion".
    pub effect_luminance_nits: Option<Option<f32>>,
    pub effect_depth: Option<f32>,
    pub effect_fps: Option<u32>,
    pub effect_settle_ms: Option<u32>,
    pub dash_length: Option<f32>,
    pub dash_gap: Option<f32>,
    pub focus_fade_ms: Option<u32>,
}

impl StyleOverride {
    pub(crate) fn apply(&self, style: &mut WindowStyle) {
        if let Some(color) = self.color {
            style.color = color;
        }
        if let Some(nits) = self.luminance_nits {
            style.luminance_nits = nits;
        }
        if let Some(glow) = self.glow_margin {
            style.glow_margin = glow;
        }
        if let Some(falloff) = self.glow_falloff {
            style.glow_falloff = falloff;
        }
        if let Some(opacity) = self.opacity {
            style.opacity = opacity;
        }
        if let Some(tonemap) = self.backdrop_tonemap {
            style.backdrop_tonemap = tonemap;
        }
        if let Some(blur) = self.backdrop_blur {
            style.backdrop_blur = blur;
        }
        if let Some(refract) = self.refract {
            style.refract = refract;
        }
        if let Some(effect) = self.effect {
            style.effect = effect;
        }
        if let Some(speed) = self.effect_speed {
            style.effect_speed = speed;
        }
        if let Some(nits) = self.effect_luminance_nits {
            style.effect_luminance_nits = nits;
        }
        if let Some(depth) = self.effect_depth {
            style.effect_depth = depth;
        }
        if let Some(fps) = self.effect_fps {
            style.effect_fps = fps;
        }
        if let Some(ms) = self.effect_settle_ms {
            style.effect_settle_ms = ms;
        }
        if let Some(length) = self.dash_length {
            style.dash_length = length;
        }
        if let Some(gap) = self.dash_gap {
            style.dash_gap = gap;
        }
        if let Some(ms) = self.focus_fade_ms {
            style.focus_fade_ms = ms;
        }
    }
}

fn contains_ignore_case(haystack: Option<&str>, needle: &str) -> bool {
    haystack.is_some_and(|h| str_contains_ignore_case(h, needle))
}

/// Case-insensitive substring test. ASCII inputs (the overwhelmingly common case, and called per
/// window per frame) take an allocation-free path; anything else falls back to full Unicode
/// lowercasing so behavior is unchanged.
fn str_contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        return n.is_empty() || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[cfg(test)]
mod contains_ignore_case_tests {
    use super::str_contains_ignore_case;

    #[test]
    fn ascii_matches_ignoring_case() {
        assert!(str_contains_ignore_case("Firefox Developer", "FOX d"));
        assert!(str_contains_ignore_case("abc", ""));
        assert!(!str_contains_ignore_case("ab", "abc"));
        assert!(!str_contains_ignore_case("firefox", "chrome"));
    }

    #[test]
    fn non_ascii_falls_back_to_unicode_lowercase() {
        assert!(str_contains_ignore_case("ÉCOLE", "école"));
    }
}

/// Shared substring-matcher semantics for every rule kind that matches on
/// `app_id`/`title` (`BorderRule`, `WindowRule`): both are case-insensitive
/// substring tests, a matcher that is set but does not match rejects the rule,
/// an unset matcher is simply not a constraint, and a rule with neither set
/// matches every window.
fn matches_app_id_and_title(
    rule_app_id: &Option<String>,
    rule_title: &Option<String>,
    app_id: Option<&str>,
    title: Option<&str>,
) -> bool {
    rule_app_id.as_ref().is_none_or(|n| contains_ignore_case(app_id, n))
        && rule_title.as_ref().is_none_or(|n| contains_ignore_case(title, n))
}

/// What a [`WindowMatcher`] looks at: one window's identity and state.
pub struct WindowFacts<'a> {
    pub app_id: Option<&'a str>,
    pub title: Option<&'a str>,
    pub effects_locked: bool,
    pub fullscreen: bool,
}

/// A window condition with the same matchers as `[[decoration.rule]]`
/// (`app_id` and `title` substrings via `matches_app_id_and_title`,
/// `effects_locked`), plus `fullscreen`. All set fields must match; an unset
/// field is no constraint, so an empty matcher matches every window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowMatcher {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub effects_locked: Option<bool>,
    pub fullscreen: Option<bool>,
}

impl WindowMatcher {
    pub fn matches(&self, w: &WindowFacts) -> bool {
        matches_app_id_and_title(&self.app_id, &self.title, w.app_id, w.title)
            && self.effects_locked.is_none_or(|locked| locked == w.effects_locked)
            && self.fullscreen.is_none_or(|full| full == w.fullscreen)
    }

    /// No field set: matches every window.
    pub fn is_empty(&self) -> bool {
        self.app_id.is_none() && self.title.is_none() && self.effects_locked.is_none() && self.fullscreen.is_none()
    }

    /// Whether a title or app id change can change the answer.
    pub fn watches_identity(&self) -> bool {
        self.app_id.is_some() || self.title.is_some()
    }
}

impl BorderRule {
    fn matches(&self, app_id: Option<&str>, title: Option<&str>, effects_locked: bool) -> bool {
        matches_app_id_and_title(&self.app_id, &self.title, app_id, title)
            && self.effects_locked.is_none_or(|locked| locked == effects_locked)
    }
}

// ---- window placement rules ----

/// A rule that pins a matching window to a particular output and/or grid slot
/// at spawn time -- the Rubix equivalent of `awful.rules` moving a client to
/// another screen and tag. Matching is the same case-insensitive substring
/// test `BorderRule` uses (see `matches_app_id_and_title`); this struct is
/// deliberately kept free of any border/decoration field -- that's
/// `decoration.toml`'s job.
///
/// `column`/`row` name a slot in the *matched output's* grid (see
/// `model::grid`); leaving either unset falls through to the default
/// placement (split the destination's focused window), scoped to `output`
/// when that is set.
pub struct WindowRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub output: Option<String>,
    pub column: Option<usize>,
    pub row: Option<usize>,
}

impl WindowRule {
    fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        matches_app_id_and_title(&self.app_id, &self.title, app_id, title)
    }
}

/// The placement `Config::window_placement_for` resolves for one new window --
/// every matching rule's named fields layered over the last, in file order,
/// same accumulation rule `DecorationConfig::style_for` uses.
#[derive(Default)]
pub struct WindowPlacement {
    pub output: Option<String>,
    pub column: Option<usize>,
    pub row: Option<usize>,
}

#[derive(Deserialize)]
struct RawWindowRule {
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    column: Option<usize>,
    #[serde(default)]
    row: Option<usize>,
}

/// Rows are created dynamically as windows spawn, so there is no monitor-side
/// bound to validate `row` against the way `column` has `visible_columns`.
/// This is a sanity ceiling only -- a rule naming a row past it is almost
/// certainly a typo, not an intentionally deep grid.
const MAX_REASONABLE_WINDOW_RULE_ROW: usize = 64;

/// Resolve `[[rule]]` entries, validating `column`/`row` against what's
/// actually known at config-load time. Out-of-range values are reported (see
/// `note_config_problem`) and dropped from the rule -- which falls that rule
/// through to default placement -- rather than clamped silently or left to
/// panic deep in the grid at spawn time.
fn resolve_window_rules(raw: Vec<RawWindowRule>, visible_columns: usize) -> Vec<WindowRule> {
    raw.into_iter()
        .map(|r| {
            let column = r.column.and_then(|c| {
                if c >= visible_columns.max(1) {
                    note_config_problem(format!(
                        "window rule column {c} is out of range (only {visible_columns} \
                         column(s) configured); ignoring this rule's placement"
                    ));
                    None
                } else {
                    Some(c)
                }
            });
            let row = r.row.and_then(|row| {
                if row > MAX_REASONABLE_WINDOW_RULE_ROW {
                    note_config_problem(format!(
                        "window rule row {row} exceeds the sanity cap of \
                         {MAX_REASONABLE_WINDOW_RULE_ROW}; ignoring this rule's placement"
                    ));
                    None
                } else {
                    Some(row)
                }
            });
            WindowRule { app_id: r.app_id, title: r.title, output: r.output, column, row }
        })
        .collect()
}

impl DecorationConfig {
    /// The style for one window: the section defaults, with every matching
    /// rule layered over them in file order.
    ///
    /// Rules accumulate rather than the first match winning, and each rule
    /// touches only the fields it names. That makes a broad rule plus a narrow
    /// exception work the obvious way -- dim every window, then a later rule
    /// pins one class back to fully opaque without having to restate its
    /// colours.
    ///
    /// `effects_locked` both scopes which rules can match (see
    /// `BorderRule::matches`) and, applied after every rule, overrides
    /// whatever they set: a locked window always ends at `opacity = 1.0`,
    /// `backdrop_blur = false`, `refract = false`, regardless of what a
    /// matching rule (including a lock-scoped one) asked for. A locked rule
    /// can still set colour/glow/effect fields freely -- only those three
    /// fields are pinned.
    pub fn style_for(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
        focused: bool,
        effects_locked: bool,
    ) -> WindowStyle {
        self.style_for_themed(app_id, title, focused, effects_locked, None)
    }

    /// `style_for` with the wallpaper-derived border colour, when enabled,
    /// standing in for the section's configured colour.
    ///
    /// The theme replaces the baseline rather than the result, so a rule that
    /// names a colour still wins over the wallpaper -- that is how a lock-scoped
    /// rule marks a locked window. Windows no colour rule matches follow the
    /// wallpaper as before. Only the RGB is taken from the theme; the section's
    /// alpha stands.
    pub fn style_for_themed(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
        focused: bool,
        effects_locked: bool,
        theme_color: Option<Color32F>,
    ) -> WindowStyle {
        self.style_for_stacked(app_id, title, focused, effects_locked, theme_color, false)
    }

    /// `style_for_themed` for a window that may sit in a stacked group.
    ///
    /// The stacked override goes on after every rule, so a stack looks like a
    /// stack whichever app is in it; a field it leaves unset keeps whatever the
    /// base style and rules produced. The lock pins below still win last.
    pub fn style_for_stacked(
        &self,
        app_id: Option<&str>,
        title: Option<&str>,
        focused: bool,
        effects_locked: bool,
        theme_color: Option<Color32F>,
        stacked: bool,
    ) -> WindowStyle {
        let mut style = if focused { self.active.clone() } else { self.inactive.clone() };
        if let Some(themed) = theme_color {
            style.color = Color32F::new(themed.r(), themed.g(), themed.b(), style.color.a());
        }
        for rule in &self.rules {
            if rule.matches(app_id, title, effects_locked) {
                let over = if focused { &rule.active } else { &rule.inactive };
                over.apply(&mut style);
            }
        }
        if stacked {
            let over = if focused { &self.stacked_active } else { &self.stacked_inactive };
            over.apply(&mut style);
        }
        if effects_locked {
            style.opacity = 1.0;
            style.backdrop_blur = false;
            style.refract = false;
        }
        style
    }
}

#[derive(Deserialize)]
struct RawDecoration {
    #[serde(default = "default_border_width")]
    border_width: u32,
    #[serde(default)]
    corner_radius: u32,
    #[serde(default = "default_active_color")]
    active_color: String,
    #[serde(default = "default_inactive_color")]
    inactive_color: String,
    #[serde(default)]
    active_luminance_nits: Option<f32>,
    #[serde(default)]
    inactive_luminance_nits: Option<f32>,
    #[serde(default)]
    active_glow_margin: u32,
    #[serde(default)]
    inactive_glow_margin: u32,
    #[serde(default = "default_glow_falloff")]
    glow_falloff: f32,
    #[serde(default = "default_opacity")]
    active_opacity: f32,
    #[serde(default = "default_opacity")]
    inactive_opacity: f32,
    #[serde(default = "default_opacity")]
    obscured_opacity: f32,
    #[serde(default = "default_obscured_threshold")]
    obscured_threshold: f32,
    #[serde(default)]
    active_backdrop_tonemap: bool,
    #[serde(default)]
    inactive_backdrop_tonemap: bool,
    #[serde(default)]
    active_backdrop_blur: bool,
    #[serde(default)]
    inactive_backdrop_blur: bool,
    #[serde(default = "default_backdrop_blur_radius")]
    backdrop_blur_radius: u32,
    // `None` rather than a default fn: the fallback is the live
    // `sdr_white_nits`, which lives on a different struct and is not knowable
    // here. Resolved in `resolve_decoration`.
    #[serde(default)]
    backdrop_luminance_nits: Option<f32>,
    #[serde(default)]
    active_refract: bool,
    #[serde(default)]
    inactive_refract: bool,
    #[serde(default = "default_refract_strength")]
    refract_strength: f32,
    #[serde(default = "default_refract_facet_size")]
    refract_facet_size: f32,
    #[serde(default = "default_refract_dispersion")]
    refract_dispersion: f32,
    #[serde(default)]
    active_effect: BorderEffect,
    #[serde(default)]
    inactive_effect: BorderEffect,
    // Shared across both states, same convention `glow_falloff` follows.
    #[serde(default = "default_effect_speed")]
    effect_speed: f32,
    #[serde(default)]
    active_effect_luminance_nits: Option<f32>,
    #[serde(default)]
    inactive_effect_luminance_nits: Option<f32>,
    #[serde(default = "default_effect_depth")]
    effect_depth: f32,
    #[serde(default = "default_effect_fps")]
    effect_fps: u32,
    #[serde(default)]
    effect_settle_ms: u32,
    #[serde(default = "default_dash_length")]
    dash_length: f32,
    #[serde(default = "default_dash_gap")]
    dash_gap: f32,
    #[serde(default)]
    focus_fade_ms: u32,
    #[serde(default)]
    sharing: Option<RawSharing>,
    #[serde(default)]
    focus_sweep: RawFocusSweep,
    // Stacked-group overrides, layered over the resolved active/inactive style
    // for windows in a stacked group. All optional: unset falls back to the
    // non-stacked value, so an untouched config looks the same.
    #[serde(default)]
    stacked_active_color: Option<String>,
    #[serde(default)]
    stacked_active_luminance_nits: Option<f32>,
    #[serde(default)]
    stacked_active_glow_margin: Option<u32>,
    #[serde(default)]
    stacked_active_opacity: Option<f32>,
    #[serde(default)]
    stacked_active_backdrop_tonemap: Option<bool>,
    #[serde(default)]
    stacked_active_backdrop_blur: Option<bool>,
    #[serde(default)]
    stacked_active_refract: Option<bool>,
    #[serde(default)]
    stacked_active_effect: Option<BorderEffect>,
    #[serde(default)]
    stacked_active_effect_luminance_nits: Option<f32>,
    #[serde(default)]
    stacked_inactive_color: Option<String>,
    #[serde(default)]
    stacked_inactive_luminance_nits: Option<f32>,
    #[serde(default)]
    stacked_inactive_glow_margin: Option<u32>,
    #[serde(default)]
    stacked_inactive_opacity: Option<f32>,
    #[serde(default)]
    stacked_inactive_backdrop_tonemap: Option<bool>,
    #[serde(default)]
    stacked_inactive_backdrop_blur: Option<bool>,
    #[serde(default)]
    stacked_inactive_refract: Option<bool>,
    #[serde(default)]
    stacked_inactive_effect: Option<BorderEffect>,
    #[serde(default)]
    stacked_inactive_effect_luminance_nits: Option<f32>,
    #[serde(default)]
    stacked_glow_falloff: Option<f32>,
    #[serde(default)]
    stacked_effect_speed: Option<f32>,
    #[serde(default)]
    stacked_effect_depth: Option<f32>,
    #[serde(default)]
    stacked_effect_fps: Option<u32>,
    #[serde(default)]
    stacked_effect_settle_ms: Option<u32>,
    #[serde(default)]
    stacked_dash_length: Option<f32>,
    #[serde(default)]
    stacked_dash_gap: Option<f32>,
    #[serde(default)]
    stacked_focus_fade_ms: Option<u32>,
    // Singular to match the `[[decoration.rule]]` array-of-tables header
    // exactly, same convention as `[[output]]`.
    #[serde(default)]
    rule: Vec<RawBorderRule>,
}

impl Default for RawDecoration {
    fn default() -> Self {
        RawDecoration {
            border_width: default_border_width(),
            corner_radius: 0,
            active_color: default_active_color(),
            inactive_color: default_inactive_color(),
            active_luminance_nits: None,
            inactive_luminance_nits: None,
            active_glow_margin: 0,
            inactive_glow_margin: 0,
            glow_falloff: default_glow_falloff(),
            active_opacity: default_opacity(),
            inactive_opacity: default_opacity(),
            obscured_opacity: default_opacity(),
            obscured_threshold: default_obscured_threshold(),
            active_backdrop_tonemap: false,
            inactive_backdrop_tonemap: false,
            active_backdrop_blur: false,
            inactive_backdrop_blur: false,
            backdrop_blur_radius: default_backdrop_blur_radius(),
            backdrop_luminance_nits: None,
            active_refract: false,
            inactive_refract: false,
            refract_strength: default_refract_strength(),
            refract_facet_size: default_refract_facet_size(),
            refract_dispersion: default_refract_dispersion(),
            active_effect: BorderEffect::default(),
            inactive_effect: BorderEffect::default(),
            effect_speed: default_effect_speed(),
            active_effect_luminance_nits: None,
            inactive_effect_luminance_nits: None,
            effect_depth: default_effect_depth(),
            effect_fps: default_effect_fps(),
            effect_settle_ms: 0,
            dash_length: default_dash_length(),
            dash_gap: default_dash_gap(),
            focus_fade_ms: 0,
            sharing: None,
            focus_sweep: RawFocusSweep::default(),
            stacked_active_color: None,
            stacked_active_luminance_nits: None,
            stacked_active_glow_margin: None,
            stacked_active_opacity: None,
            stacked_active_backdrop_tonemap: None,
            stacked_active_backdrop_blur: None,
            stacked_active_refract: None,
            stacked_active_effect: None,
            stacked_active_effect_luminance_nits: None,
            stacked_inactive_color: None,
            stacked_inactive_luminance_nits: None,
            stacked_inactive_glow_margin: None,
            stacked_inactive_opacity: None,
            stacked_inactive_backdrop_tonemap: None,
            stacked_inactive_backdrop_blur: None,
            stacked_inactive_refract: None,
            stacked_inactive_effect: None,
            stacked_inactive_effect_luminance_nits: None,
            stacked_glow_falloff: None,
            stacked_effect_speed: None,
            stacked_effect_depth: None,
            stacked_effect_fps: None,
            stacked_effect_settle_ms: None,
            stacked_dash_length: None,
            stacked_dash_gap: None,
            stacked_focus_fade_ms: None,
            rule: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
struct RawBorderRule {
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    effects_locked: Option<bool>,
    #[serde(default)]
    active_color: Option<String>,
    #[serde(default)]
    inactive_color: Option<String>,
    #[serde(default)]
    active_luminance_nits: Option<f32>,
    #[serde(default)]
    inactive_luminance_nits: Option<f32>,
    #[serde(default)]
    active_glow_margin: Option<u32>,
    #[serde(default)]
    inactive_glow_margin: Option<u32>,
    #[serde(default)]
    glow_falloff: Option<f32>,
    #[serde(default)]
    active_opacity: Option<f32>,
    #[serde(default)]
    inactive_opacity: Option<f32>,
    #[serde(default)]
    active_backdrop_tonemap: Option<bool>,
    #[serde(default)]
    inactive_backdrop_tonemap: Option<bool>,
    #[serde(default)]
    active_backdrop_blur: Option<bool>,
    #[serde(default)]
    inactive_backdrop_blur: Option<bool>,
    #[serde(default)]
    active_refract: Option<bool>,
    #[serde(default)]
    inactive_refract: Option<bool>,
    #[serde(default)]
    active_effect: Option<BorderEffect>,
    #[serde(default)]
    inactive_effect: Option<BorderEffect>,
    #[serde(default)]
    effect_speed: Option<f32>,
    #[serde(default)]
    active_effect_luminance_nits: Option<f32>,
    #[serde(default)]
    inactive_effect_luminance_nits: Option<f32>,
    #[serde(default)]
    effect_depth: Option<f32>,
    #[serde(default)]
    effect_fps: Option<u32>,
    #[serde(default)]
    effect_settle_ms: Option<u32>,
    #[serde(default)]
    dash_length: Option<f32>,
    #[serde(default)]
    dash_gap: Option<f32>,
    #[serde(default)]
    focus_fade_ms: Option<u32>,
}

/// `[decoration.sharing]`: one stateless set of keys, applied over whatever the
/// window would otherwise wear.
#[derive(Deserialize, Default)]
struct RawSharing {
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    luminance_nits: Option<f32>,
    #[serde(default)]
    glow_margin: Option<u32>,
    #[serde(default)]
    glow_falloff: Option<f32>,
    #[serde(default)]
    effect: Option<BorderEffect>,
    #[serde(default)]
    effect_speed: Option<f32>,
    #[serde(default)]
    effect_luminance_nits: Option<f32>,
    #[serde(default)]
    effect_depth: Option<f32>,
    #[serde(default)]
    effect_fps: Option<u32>,
    #[serde(default)]
    dash_length: Option<f32>,
    #[serde(default)]
    dash_gap: Option<f32>,
    #[serde(default)]
    include_monitor_shares: bool,
}

#[derive(Deserialize)]
struct RawFocusSweep {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    style: SweepStyle,
    #[serde(default = "default_sweep_duration_ms")]
    duration_ms: u32,
    #[serde(default = "default_sweep_length")]
    length: f32,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    nits: Option<f32>,
    #[serde(default = "default_sweep_easing")]
    easing: Easing,
    #[serde(default)]
    min_interval_ms: u32,
    #[serde(default)]
    handoff: bool,
    #[serde(default = "default_sweep_grow_ms")]
    grow_ms: u32,
}

impl Default for RawFocusSweep {
    fn default() -> Self {
        RawFocusSweep {
            enabled: false,
            style: SweepStyle::default(),
            duration_ms: default_sweep_duration_ms(),
            length: default_sweep_length(),
            color: None,
            nits: None,
            easing: default_sweep_easing(),
            min_interval_ms: 0,
            handoff: false,
            grow_ms: default_sweep_grow_ms(),
        }
    }
}

fn default_sweep_grow_ms() -> u32 {
    300
}

fn default_sweep_duration_ms() -> u32 {
    450
}

fn default_sweep_length() -> f32 {
    0.15
}

fn default_sweep_easing() -> Easing {
    Easing::EaseOut
}

fn default_dash_length() -> f32 {
    12.0
}

fn default_dash_gap() -> f32 {
    8.0
}

fn default_border_width() -> u32 {
    2
}

/// Slightly super-linear, so the glow stays close to the border rather than
/// washing across the gap. Subtlety in HDR comes from headroom, not spread.
fn default_glow_falloff() -> f32 {
    2.0
}

fn default_opacity() -> f32 {
    1.0
}

fn default_backdrop_blur_radius() -> u32 {
    32
}

/// Peak ray offset for the crystal-facet backdrop refraction, in logical
/// pixels. Subtle enough to read as glass, not as a funhouse mirror.
fn default_refract_strength() -> f32 {
    12.0
}

/// Cleavage-plane spacing for the backdrop refraction, in logical pixels of
/// the window itself.
///
/// Not the size of a face: four plane families intersect at this spacing and a
/// second octave runs at 3.3x it, so visible faces come out several times
/// finer than the number suggests.
///
/// The default has moved twice, both times because the unit changed under it.
/// It was 90.0 for the Voronoi field, where the value genuinely was a cell
/// size. It then had to grow for the cleavage field. And it had to grow again
/// -- by about 5x -- once the field was anchored to the window rather than to
/// the wallpaper, because before that the coordinate advanced by only
/// `window_width / output_width` per window pixel instead of by 1. The visible
/// consequence of that bug is worth recording: facet size used to scale with
/// window size, so a small window got proportionally coarser facets and a
/// fullscreen one got them 1:1. It is now the same on every window, which is
/// what makes this number mean anything.
fn default_refract_facet_size() -> f32 {
    750.0
}

/// Per-channel dispersion spread for the crystal-facet backdrop refraction,
/// before the seam amplification the shader applies.
fn default_refract_dispersion() -> f32 {
    0.35
}

/// Nearly-covered rather than entirely covered, so a window peeking out by a
/// few pixels behind a maximized neighbour still fades.
fn default_obscured_threshold() -> f32 {
    0.9
}

fn default_effect_speed() -> f32 {
    1.0
}

fn default_effect_depth() -> f32 {
    0.6
}

fn default_effect_fps() -> u32 {
    24
}

fn default_active_color() -> String {
    "#89b4fa".to_string()
}

fn default_inactive_color() -> String {
    "#45475a".to_string()
}

/// Parse `#RGB`, `#RRGGBB`, or `#RRGGBBAA` (the leading `#` optional) into a
/// straight-alpha sRGB color. Returns `None` on anything else so the caller
/// can warn and fall back rather than taking a malformed color as authoritative.
///
/// Note the components stay sRGB-*encoded* here. Linearization happens in the
/// render path, where it can be paired with the luminance scaling -- doing it
/// at parse time would make `WindowStyle::color` mean something different from
/// what the user typed.
pub(crate) fn parse_color(text: &str) -> Option<Color32F> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    let component = |i: usize, len: usize| -> Option<f32> {
        let slice = &hex.get(i * len..(i + 1) * len)?;
        let value = u8::from_str_radix(&slice.repeat(2 / len), 16).ok()?;
        Some(value as f32 / 255.0)
    };
    match hex.len() {
        3 => Some(Color32F::new(component(0, 1)?, component(1, 1)?, component(2, 1)?, 1.0)),
        6 => Some(Color32F::new(component(0, 2)?, component(1, 2)?, component(2, 2)?, 1.0)),
        8 => Some(Color32F::new(
            component(0, 2)?,
            component(1, 2)?,
            component(2, 2)?,
            component(3, 2)?,
        )),
        _ => None,
    }
}

/// Luminance is only meaningful as a positive absolute value. A zero or
/// negative entry is read as "no opinion" rather than as a request to make the
/// border black, which is almost certainly not what someone typing `0` meant.
/// Expand a leading `~` to `$HOME`.
///
/// Wallpaper paths are the first config value a user naturally writes with a
/// tilde -- every other path in this config is compositor-managed. An
/// unexpandable `~` is left as-is so the eventual "no such file" names the path
/// the user actually typed.
fn expand_tilde(path: String) -> PathBuf {
    let Some(rest) = path.strip_prefix("~/") else {
        return PathBuf::from(path);
    };
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(rest),
        None => PathBuf::from(path),
    }
}

fn resolve_luminance(nits: Option<f32>) -> Option<f32> {
    nits.filter(|n| *n > 0.0)
}

/// Opacity outside 0..=1 is meaningless rather than interesting: below zero is
/// the same as zero, above one is the same as one, and a NaN would poison the
/// blend. Clamped here so the render path never has to think about it.
fn resolve_opacity(value: f32) -> f32 {
    if value.is_nan() { 1.0 } else { value.clamp(0.0, 1.0) }
}

fn resolve_effect_speed(v: f32) -> f32 {
    v.clamp(0.01, 20.0)
}

fn resolve_effect_depth(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn resolve_effect_fps(v: u32) -> u32 {
    v.clamp(1, 240)
}

/// Dashes shorter than a pixel alias into noise; a zero gap is a solid ring.
fn resolve_dash_length(v: f32) -> f32 {
    if v.is_nan() { default_dash_length() } else { v.clamp(1.0, 1000.0) }
}

fn resolve_dash_gap(v: f32) -> f32 {
    if v.is_nan() { default_dash_gap() } else { v.clamp(0.0, 1000.0) }
}

fn resolve_focus_sweep(raw: RawFocusSweep) -> FocusSweepConfig {
    FocusSweepConfig {
        enabled: raw.enabled,
        style: raw.style,
        duration_ms: raw.duration_ms.clamp(1, 10_000),
        length: if raw.length.is_nan() { default_sweep_length() } else { raw.length.clamp(0.02, 0.5) },
        color: raw.color.as_deref().and_then(|c| {
            let parsed = parse_color(c);
            if parsed.is_none() {
                note_config_problem(format!("unparseable focus_sweep color {c:?}; following the active color"));
            }
            parsed
        }),
        nits: resolve_luminance(raw.nits),
        easing: raw.easing,
        min_interval_ms: raw.min_interval_ms,
        handoff: raw.handoff,
        grow_ms: raw.grow_ms.min(10_000),
    }
}

/// A resolved `[bar]` from the table's body (no `[bar]` header), for tests in
/// other modules that cannot see the private raw structs.
#[cfg(test)]
pub(crate) fn bar_config_from_toml(body: &str) -> BarConfig {
    resolve_bar(toml::from_str(body).expect("bar body parses"))
}

fn resolve_bar(raw: RawBar) -> BarConfig {
    let base = raw.settings();
    let defaults = resolve_bar_settings(&base, "");
    let outputs = raw
        .output
        .into_iter()
        .map(|(name, over)| {
            let resolved = resolve_bar_settings(&base.layered(&over), &format!(" for output {name}"));
            (name, resolved)
        })
        .collect();
    let module_configs = resolve_bar_module_configs(&raw.clock, &raw.cpu, &raw.memory, &raw.minimap, &raw.volume, &raw.network, &raw.tray, &raw.layers, &raw.custom, &raw.rings);
    let mut defaults = defaults;
    let mut outputs: HashMap<String, BarOutputConfig> = outputs;
    prune_undefined_custom(&mut defaults.modules, &module_configs, "");
    for (name, cfg) in outputs.iter_mut() {
        prune_undefined_custom(&mut cfg.modules, &module_configs, &format!(" for output {name}"));
    }
    BarConfig { enabled: raw.enabled, defaults, outputs, module_configs }
}

const DEFAULT_BAR_FONT_SIZE: f32 = 14.0;
const DEFAULT_MODULE_INTERVAL_MS: u64 = 2000;

fn resolve_bar_module_configs(
    clock: &Option<RawBarClock>,
    cpu: &Option<RawBarCpu>,
    memory: &Option<RawBarMemory>,
    minimap: &Option<RawBarMinimap>,
    volume: &Option<RawBarVolume>,
    network: &Option<RawBarNetwork>,
    tray: &Option<RawBarTray>,
    layers: &Option<RawBarLayers>,
    custom: &HashMap<String, RawBarCustom>,
    rings: &HashMap<String, RawBarRings>,
) -> BarModuleConfigs {
    let (network_cfg, network_menu) = resolve_bar_network(network);
    let interval = |ms: Option<u64>| ms.unwrap_or(DEFAULT_MODULE_INTERVAL_MS).max(100);
    let clock = clock.clone().unwrap_or_default();
    let cpu = cpu.clone().unwrap_or_default();
    let memory = memory.clone().unwrap_or_default();
    let minimap = minimap.clone().unwrap_or_default();
    let volume = volume.clone().unwrap_or_default();
    let tray = tray.clone().unwrap_or_default();
    let layers = layers.clone().unwrap_or_default();
    let size = |v: Option<f32>, default: f32| v.filter(|v| v.is_finite()).unwrap_or(default).max(1.0);
    let emphasis_above = |v: Option<f32>| v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
    let emphasis_color = |name: &str, text: &Option<String>| {
        parse_color_or_note(text.as_deref(), |t| format!("unparseable bar {name} emphasis_color {t:?}; using the accent"))
    };
    let icon_color = |name: &str, text: &Option<String>| match text.as_deref() {
        None => BarIconColor::Text,
        Some("original") => BarIconColor::Original,
        Some(t) => parse_color(t).map(BarIconColor::Fixed).unwrap_or_else(|| {
            note_config_problem(format!("unparseable bar {name} icon_color {t:?}; using the text color"));
            BarIconColor::Text
        }),
    };
    let mut custom_out = std::collections::BTreeMap::new();
    for (name, raw) in custom {
        let exec = raw.exec.clone().unwrap_or_default();
        if exec.trim().is_empty() {
            note_config_problem(format!("bar.custom.{name} has no exec; ignoring it"));
            continue;
        }
        let mut classes = std::collections::BTreeMap::new();
        for (class, text) in raw.classes.iter().flatten() {
            match parse_color(text) {
                Some(c) => {
                    classes.insert(class.clone(), c);
                }
                None => note_config_problem(format!("unparseable color {text:?} for class {class:?} in bar.custom.{name}; skipping it")),
            }
        }
        custom_out.insert(
            name.clone(),
            BarCustomConfig {
                exec,
                on_click: raw.on_click.clone().filter(|c| !c.trim().is_empty()),
                on_click_right: raw.on_click_right.clone().filter(|c| !c.trim().is_empty()),
                on_click_middle: raw.on_click_middle.clone().filter(|c| !c.trim().is_empty()),
                on_scroll_up: raw.on_scroll_up.clone().filter(|c| !c.trim().is_empty()),
                on_scroll_down: raw.on_scroll_down.clone().filter(|c| !c.trim().is_empty()),
                icon: raw.icon.clone().filter(|c| !c.trim().is_empty()),
                icon_color: icon_color(&format!("custom.{name}"), &raw.icon_color),
                min_chars: raw.min_chars.unwrap_or(0),
                level_bar: raw.level_bar.unwrap_or(false),
                level_bar_nits: resolve_luminance(raw.level_bar_nits),
                level_bar_nits_track: raw.level_bar_nits_track.unwrap_or(true),
                emphasis_above: emphasis_above(raw.emphasis_above),
                emphasis_color: emphasis_color(&format!("custom.{name}"), &raw.emphasis_color),
                classes,
            },
        );
    }
    let clean = |v: &Option<String>| v.clone().filter(|c| !c.trim().is_empty());
    let mut rings_out = std::collections::BTreeMap::new();
    for (name, raw) in rings {
        let mut ring_cfgs = Vec::new();
        for raw_ring in raw.ring.iter().flatten() {
            let exec = raw_ring.exec.clone().unwrap_or_default();
            if exec.trim().is_empty() {
                note_config_problem(format!("a ring in bar.rings.{name} has no exec; skipping it"));
                continue;
            }
            let mut classes = std::collections::BTreeMap::new();
            for (class, text) in raw_ring.classes.iter().flatten() {
                match parse_color(text) {
                    Some(c) => {
                        classes.insert(class.clone(), c);
                    }
                    None => note_config_problem(format!("unparseable color {text:?} for class {class:?} in bar.rings.{name}; skipping it")),
                }
            }
            ring_cfgs.push(BarRingConfig {
                exec,
                color: parse_color_or_note(raw_ring.color.as_deref(), |t| format!("unparseable color {t:?} in bar.rings.{name}; using the accent")),
                nits: resolve_luminance(raw_ring.nits),
                nits_track: raw_ring.nits_track.unwrap_or(false),
                emphasis_above: emphasis_above(raw_ring.emphasis_above),
                emphasis_color: emphasis_color(&format!("rings.{name}"), &raw_ring.emphasis_color),
                classes,
            });
        }
        if ring_cfgs.is_empty() {
            note_config_problem(format!("bar.rings.{name} has no [[bar.rings.{name}.ring]] with an exec; ignoring it"));
            continue;
        }
        rings_out.insert(
            name.clone(),
            BarRingsConfig {
                rings: ring_cfgs,
                icon: clean(&raw.icon),
                icon_color: icon_color(&format!("rings.{name}"), &raw.icon_color),
                ring_width: raw.ring_width.filter(|v| v.is_finite()).unwrap_or(2.5).max(0.5),
                ring_gap: raw.ring_gap.filter(|v| v.is_finite()).unwrap_or(1.0).max(0.0),
                on_click: clean(&raw.on_click),
                on_click_right: clean(&raw.on_click_right),
                on_click_middle: clean(&raw.on_click_middle),
                on_scroll_up: clean(&raw.on_scroll_up),
                on_scroll_down: clean(&raw.on_scroll_down),
            },
        );
    }
    let opacity = |v: Option<f32>, default: f32| v.filter(|v| v.is_finite()).unwrap_or(default).clamp(0.0, 1.0);
    let menus = BarModuleMenus {
        clock: resolve_menu_entries("clock", &clock.menu),
        cpu: resolve_menu_entries("cpu", &cpu.menu),
        memory: resolve_menu_entries("memory", &memory.menu),
        volume: resolve_menu_entries("volume", &volume.menu),
        minimap: resolve_menu_entries("minimap", &minimap.menu),
        network: network_menu,
    };
    let length = |name: String, size: Option<f32>, min: Option<f32>, max: Option<f32>| {
        let ok = |v: Option<f32>| v.filter(|v| v.is_finite() && *v >= 0.0);
        (name, ModuleLength { size: ok(size), min: ok(min), max: ok(max) })
    };
    let net = network.clone().unwrap_or_default();
    let mut lengths: std::collections::BTreeMap<String, ModuleLength> = [
        length("clock".into(), clock.size, clock.min_size, clock.max_size),
        length("cpu".into(), cpu.size, cpu.min_size, cpu.max_size),
        length("memory".into(), memory.size, memory.min_size, memory.max_size),
        length("minimap".into(), minimap.size, minimap.min_size, minimap.max_size),
        length("volume".into(), volume.size, volume.min_size, volume.max_size),
        length("network".into(), net.size, net.min_size, net.max_size),
        length("tray".into(), tray.size, tray.min_size, tray.max_size),
        length("layers".into(), layers.size, layers.min_size, layers.max_size),
    ]
    .into_iter()
    .filter(|(_, l)| *l != ModuleLength::default())
    .collect();
    for (name, raw) in custom {
        let (name, l) = length(format!("custom.{name}"), raw.size, raw.min_size, raw.max_size);
        if l != ModuleLength::default() {
            lengths.insert(name, l);
        }
    }
    for (name, raw) in rings {
        let (name, l) = length(format!("rings.{name}"), raw.size, raw.min_size, raw.max_size);
        if l != ModuleLength::default() {
            lengths.insert(name, l);
        }
    }
    BarModuleConfigs {
        lengths,
        network: network_cfg,
        menus,
        custom: custom_out,
        rings: rings_out,
        minimap: BarMinimapConfig {
            max_depth: minimap.max_depth,
            cell_width: size(minimap.cell_width, 8.0),
            cell_height: size(minimap.cell_height, 4.0),
            cell_gap: minimap.cell_gap.filter(|v| v.is_finite()).unwrap_or(2.0).max(0.0),
            band_nits: resolve_luminance(Some(minimap.band_nits.unwrap_or(400.0))),
            focus_nits: resolve_luminance(Some(minimap.focus_nits.unwrap_or(600.0))),
            glow: minimap.glow.unwrap_or(true),
            focus_color: match minimap.focus_color.as_deref().map(|t| (t, BarPaletteColor::parse(t))) {
                Some((_, Some(color))) => color,
                Some((text, None)) => {
                    tracing::warn!("bar.minimap.focus_color {text:?} is not a theme color name or a hex color; using glow");
                    BarPaletteColor::Glow
                }
                None => BarPaletteColor::Glow,
            },
            on_screen_opacity: opacity(minimap.on_screen_opacity, 0.7),
            offscreen_opacity: opacity(minimap.offscreen_opacity, 0.5),
            reverse_scroll: minimap.reverse_scroll.unwrap_or(false),
        },
        clock: BarClockConfig {
            format: clock.format.unwrap_or_else(|| "%A, %B %-d%o   %-I:%M %p".to_string()),
        },
        cpu: BarCpuConfig {
            interval_ms: interval(cpu.interval_ms),
            format: cpu.format.unwrap_or_else(|| "\u{2699} {usage}%".to_string()),
            min_chars: cpu.min_chars.unwrap_or(DEFAULT_CPU_MIN_CHARS),
            level_bar: cpu.level_bar.unwrap_or(true),
            level_bar_nits: resolve_luminance(cpu.level_bar_nits),
            level_bar_nits_track: cpu.level_bar_nits_track.unwrap_or(true),
            emphasis_above: emphasis_above(cpu.emphasis_above),
            emphasis_color: emphasis_color("cpu", &cpu.emphasis_color),
        },
        layers: BarLayersConfig {
            show_when_empty: layers.show_when_empty.unwrap_or(false),
            empty_label: layers.empty_label.clone().unwrap_or_else(|| "base".to_string()),
            separator: layers.separator.clone().unwrap_or_else(|| " ".to_string()),
            labels: layers.labels.iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect(),
            colors: layers
                .colors
                .iter()
                .flatten()
                .filter_map(|(name, text)| match BarPaletteColor::parse(text) {
                    Some(c) => Some((name.clone(), c)),
                    None => {
                        note_config_problem(format!("bar.layers.colors.{name} {text:?} is not a theme color name or a hex color; using the text color"));
                        None
                    }
                })
                .collect(),
        },
        tray: BarTrayConfig {
            slots: tray.slots.unwrap_or(5).clamp(1, 64),
            icon_size: tray.icon_size.filter(|v| v.is_finite() && *v >= 1.0),
            hidden: tray.hidden.clone(),
        },
        volume: BarVolumeConfig {
            step: size(volume.step, 5.0),
            max_volume: size(volume.max_volume, 100.0),
            show_percent: volume.show_percent.unwrap_or(true),
            muted_color: parse_color_or_note(volume.muted_color.as_deref(), |t| {
                format!("unparseable bar volume muted_color {t:?}; using the muted palette color")
            }),
            level_bar_nits: resolve_luminance(volume.level_bar_nits),
            level_bar_nits_track: volume.level_bar_nits_track.unwrap_or(true),
        },
        memory: BarMemoryConfig {
            interval_ms: interval(memory.interval_ms),
            format: memory.format.unwrap_or_else(|| "\u{25A6} {used}G".to_string()),
            min_chars: memory.min_chars.unwrap_or(DEFAULT_MEMORY_MIN_CHARS),
            level_bar: memory.level_bar.unwrap_or(true),
            level_bar_nits: resolve_luminance(memory.level_bar_nits),
            level_bar_nits_track: memory.level_bar_nits_track.unwrap_or(true),
            emphasis_above: emphasis_above(memory.emphasis_above),
            emphasis_color: emphasis_color("memory", &memory.emphasis_color),
        },
    }
}

fn resolve_menu_entries(module: &str, raw: &[RawBarMenuEntry]) -> Vec<BarMenuEntry> {
    let clean = |v: &Option<String>| v.clone().filter(|c| !c.trim().is_empty());
    let mut out = Vec::new();
    for entry in raw {
        if entry.separator.unwrap_or(false) {
            out.push(BarMenuEntry { separator: true, ..Default::default() });
            continue;
        }
        let Some(label) = entry.label.clone().filter(|l| !l.trim().is_empty()) else {
            note_config_problem(format!("bar.{module}.menu entry has no label; skipping it"));
            continue;
        };
        out.push(BarMenuEntry {
            label,
            exec: clean(&entry.exec),
            status: clean(&entry.status),
            exec_off: clean(&entry.exec_off),
            separator: false,
            interface: None,
        });
    }
    out
}

fn resolve_bar_network(raw: &Option<RawBarNetwork>) -> (BarNetworkConfig, Vec<BarMenuEntry>) {
    let raw = raw.clone().unwrap_or_default();
    let clean = |v: &Option<String>| v.clone().filter(|c| !c.trim().is_empty());
    let mut vpn = Vec::new();
    for entry in &raw.vpn {
        let Some(name) = entry.name.clone().filter(|n| !n.trim().is_empty()) else {
            note_config_problem("bar.network.vpn entry has no name; skipping it".to_owned());
            continue;
        };
        vpn.push(BarVpnConfig {
            name,
            status: clean(&entry.status),
            connect: clean(&entry.connect),
            disconnect: clean(&entry.disconnect),
            interface: clean(&entry.interface),
        });
    }
    let cfg = BarNetworkConfig {
        interval_ms: raw.interval_ms.unwrap_or(DEFAULT_MODULE_INTERVAL_MS).max(250),
        ignore_interfaces: raw.ignore_interfaces.clone().unwrap_or_default(),
        show_rates: raw.show_rates.unwrap_or(false),
        level_bar_nits: resolve_luminance(raw.level_bar_nits),
        level_bar_nits_track: raw.level_bar_nits_track.unwrap_or(true),
        muted_color: parse_color_or_note(raw.muted_color.as_deref(), |t| {
            format!("unparseable bar network muted_color {t:?}; using the muted palette color")
        }),
        on_click: clean(&raw.on_click),
        status_interval_s: raw.status_interval_s.unwrap_or(30).max(1),
        vpn,
    };
    (cfg, resolve_menu_entries("network", &raw.menu))
}

fn resolve_bar_slots(raw: Option<&RawBarSlots>, default: BarSlots, edge: &str, scope: &str) -> BarSlots {
    let Some(raw) = raw else { return default };
    let keep = |names: &[String]| -> Vec<String> {
        names
            .iter()
            .filter(|n| {
                let known = crate::bar_modules::KNOWN_MODULES.contains(&n.as_str())
                    || [crate::bar_custom::CUSTOM_PREFIX, crate::bar_custom::RINGS_PREFIX]
                        .iter()
                        .any(|p| n.strip_prefix(p).is_some_and(|r| !r.is_empty()));
                if !known {
                    note_config_problem(format!("bar{scope}: unknown module {n:?} in {edge}; skipping it"));
                }
                known
            })
            .cloned()
            .collect()
    };
    BarSlots { start: keep(&raw.start), center: keep(&raw.center), end: keep(&raw.end) }
}

/// Drops `custom.<name>` and `rings.<name>` references that no table defines.
fn prune_undefined_custom(lists: &mut BarModuleLists, configs: &BarModuleConfigs, scope: &str) {
    for slots in [&mut lists.top, &mut lists.bottom, &mut lists.left, &mut lists.right] {
        for names in [&mut slots.start, &mut slots.center, &mut slots.end] {
            names.retain(|n| {
                let (table, defined) = if let Some(i) = n.strip_prefix(crate::bar_custom::CUSTOM_PREFIX) {
                    (format!("[bar.custom.{i}] table with an exec"), configs.custom.contains_key(i))
                } else if let Some(i) = n.strip_prefix(crate::bar_custom::RINGS_PREFIX) {
                    (format!("[bar.rings.{i}] table with a ring"), configs.rings.contains_key(i))
                } else {
                    return true;
                };
                if !defined {
                    note_config_problem(format!("bar{scope}: {n:?} has no {table}; skipping it"));
                }
                defined
            });
        }
    }
}

fn resolve_bar_modules(raw: &Option<RawBarModules>, scope: &str) -> BarModuleLists {
    let raw = raw.clone().unwrap_or_default();
    let top_default = BarSlots {
        start: Vec::new(),
        center: vec!["clock".to_string()],
        end: vec!["cpu".to_string(), "memory".to_string()],
    };
    BarModuleLists {
        top: resolve_bar_slots(raw.top.as_ref(), top_default, "top", scope),
        bottom: resolve_bar_slots(raw.bottom.as_ref(), BarSlots::default(), "bottom", scope),
        left: resolve_bar_slots(raw.left.as_ref(), BarSlots::default(), "left", scope),
        right: resolve_bar_slots(raw.right.as_ref(), BarSlots::default(), "right", scope),
    }
}

fn resolve_bar_style(raw: &RawBarSettings, scope: &str) -> BarStyle {
    let color = |name: &str, text: &Option<String>| {
        parse_color_or_note(text.as_deref(), |t| format!("unparseable bar {name} {t:?}{scope}; using the default"))
    };
    let non_negative = |v: Option<f32>, default: f32| v.filter(|v| v.is_finite()).unwrap_or(default).max(0.0);
    let pill = color("pill_color", &raw.pill_color).map(|color| BarPill {
        color,
        radius: non_negative(raw.pill_radius, 8.0),
        padding: non_negative(raw.pill_padding, 4.0),
    });
    BarStyle {
        font: raw.font.clone().filter(|f| !f.trim().is_empty()),
        font_size: non_negative(raw.font_size, DEFAULT_BAR_FONT_SIZE).max(1.0),
        padding: non_negative(raw.padding, 4.0),
        spacing: non_negative(raw.spacing, 6.0),
        edge_padding: non_negative(raw.edge_padding, 10.0),
        text_color: color("text_color", &raw.text_color),
        accent: color("accent", &raw.accent),
        pill,
    }
}

/// `scope` only decorates warnings (empty for the defaults).
fn resolve_bar_settings(raw: &RawBarSettings, scope: &str) -> BarOutputConfig {
    use BarEdgeMode::*;
    let declared = [
        raw.top.unwrap_or(Full),
        raw.bottom.unwrap_or(None),
        raw.left.unwrap_or(Corner),
        raw.right.unwrap_or(Corner),
    ];
    let modes = crate::bar_geometry::effective_modes(declared);
    for ((name, was), now) in ["top", "bottom", "left", "right"].into_iter().zip(declared).zip(modes) {
        if was != now {
            note_config_problem(format!(
                "bar{scope}: {name} = Corner needs a Full edge on an adjacent side; treating it as None"
            ));
        }
    }
    // A Full edge is floored at 1px: zero would draw a cap that reserves
    // nothing, which is what `None` is for.
    let edge = |mode: BarEdgeMode, thickness: Option<u32>, lip: Option<u32>| BarEdge {
        mode,
        thickness: thickness.unwrap_or(DEFAULT_BAR_THICKNESS).max(1),
        lip_length: lip,
    };
    BarOutputConfig {
        top: edge(modes[0], raw.top_thickness, raw.top_lip_length),
        bottom: edge(modes[1], raw.bottom_thickness, raw.bottom_lip_length),
        left: edge(modes[2], raw.left_thickness, raw.left_lip_length),
        right: edge(modes[3], raw.right_thickness, raw.right_lip_length),
        inner_radius: raw.inner_radius,
        material: BarMaterial {
            opacity: resolve_opacity(raw.opacity.unwrap_or(1.0)),
            backdrop_tonemap: raw.backdrop_tonemap.unwrap_or(false),
            backdrop_blur: raw.backdrop_blur.unwrap_or(false),
            refract: raw.refract.unwrap_or(false),
        },
        color: parse_color_or_note(raw.color.as_deref(), |t| format!("unparseable bar color {t:?}{scope}; using the theme color")),
        modules: resolve_bar_modules(&raw.modules, scope),
        style: resolve_bar_style(raw, scope),
        edge_glow: raw.edge_glow.unwrap_or(true),
        edge_glow_nits: resolve_luminance(Some(raw.edge_glow_nits.unwrap_or(500.0))),
        edge_glow_length: raw.edge_glow_length.unwrap_or(0.75).clamp(0.05, 1.0),
        map: resolve_bar_map(raw.map.as_ref()),
    }
}

fn resolve_bar_map(raw: Option<&RawBarMap>) -> BarMapConfig {
    let raw = raw.cloned().unwrap_or_default();
    let length = |v: Option<f32>| v.filter(|v| v.is_finite() && *v >= 1.0);
    BarMapConfig {
        width: length(raw.width),
        height: length(raw.height),
        row_height: length(raw.row_height).unwrap_or(26.0),
        icon_size: length(raw.icon_size).unwrap_or(18.0),
        keys: match raw.keys.as_deref() {
            None | Some("Arrows") => BarMapKeys::Arrows,
            Some("Vim") => BarMapKeys::Vim,
            Some(other) => {
                note_config_problem(format!("bar.map.keys {other:?} is not \"Arrows\" or \"Vim\"; using \"Arrows\""));
                BarMapKeys::Arrows
            }
        },
        terminal: raw.terminal.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "kitty".to_owned()),
        max_results: raw.max_results.filter(|n| *n >= 1).unwrap_or(12),
        search_sources: resolve_search_sources(raw.search_sources.as_deref()),
        history: raw.history.unwrap_or(true),
        cycle_dwell_ms: raw.cycle_dwell_ms.unwrap_or(400),
    }
}

fn resolve_search_sources(raw: Option<&[String]>) -> Vec<SearchSource> {
    let mut out = Vec::new();
    for name in raw.unwrap_or_default() {
        let source = match name.as_str() {
            "windows" => SearchSource::Windows,
            "apps" => SearchSource::Apps,
            "commands" => SearchSource::Commands,
            other => {
                note_config_problem(format!("bar.map.search_sources {other:?} is not \"windows\", \"apps\" or \"commands\"; ignored"));
                continue;
            }
        };
        if !out.contains(&source) {
            out.push(source);
        }
    }
    if out.is_empty() {
        out = vec![SearchSource::Windows, SearchSource::Apps, SearchSource::Commands];
    }
    out
}

/// `parse_color` on an optional value, recording `problem(text)` when it is set but unparseable.
fn parse_color_or_note(text: Option<&str>, problem: impl FnOnce(&str) -> String) -> Option<Color32F> {
    text.and_then(|t| {
        let parsed = parse_color(t);
        if parsed.is_none() {
            note_config_problem(problem(t));
        }
        parsed
    })
}

fn resolve_indicator_color(text: &str) -> Color32F {
    parse_color(text).unwrap_or_else(|| {
        note_config_problem(format!("unparseable indicators color {text:?}; falling back to white"));
        Color32F::new(1.0, 1.0, 1.0, 1.0)
    })
}

fn resolve_color(text: &str, fallback: Color32F) -> Color32F {
    match parse_color(text) {
        Some(color) => color,
        None => {
            note_config_problem(format!("unparseable border color {text:?}; falling back"));
            fallback
        }
    }
}

/// A `StyleOverride` from raw values: `nits` is [border, effect] luminance, `flags` is
/// [backdrop_tonemap, backdrop_blur, refract], `effect_knobs` is (speed, depth, fps) and
/// `timing` is (settle_ms, dash_length, dash_gap, focus_fade_ms).
fn resolved_style(
    color: Option<Color32F>,
    nits: [Option<f32>; 2],
    glow_margin: Option<u32>,
    glow_falloff: Option<f32>,
    opacity: Option<f32>,
    flags: [Option<bool>; 3],
    effect: Option<BorderEffect>,
    effect_knobs: (Option<f32>, Option<f32>, Option<u32>),
    timing: (Option<u32>, Option<f32>, Option<f32>, Option<u32>),
) -> StyleOverride {
    StyleOverride {
        color,
        luminance_nits: nits[0].map(|n| resolve_luminance(Some(n))),
        glow_margin,
        glow_falloff,
        opacity: opacity.map(resolve_opacity),
        backdrop_tonemap: flags[0],
        backdrop_blur: flags[1],
        refract: flags[2],
        effect,
        effect_speed: effect_knobs.0.map(resolve_effect_speed),
        effect_luminance_nits: nits[1].map(|n| resolve_luminance(Some(n))),
        effect_depth: effect_knobs.1.map(resolve_effect_depth),
        effect_fps: effect_knobs.2.map(resolve_effect_fps),
        effect_settle_ms: timing.0,
        dash_length: timing.1.map(resolve_dash_length),
        dash_gap: timing.2.map(resolve_dash_gap),
        focus_fade_ms: timing.3,
    }
}

fn resolve_decoration(raw: RawDecoration, sdr_white_nits: f32) -> DecorationConfig {
    let active_fallback = parse_color(&default_active_color()).expect("built-in color parses");
    let inactive_fallback = parse_color(&default_inactive_color()).expect("built-in color parses");

    let rules = raw
        .rule
        .into_iter()
        .map(|r| {
            let color = |text: Option<String>, fallback: Color32F| {
                text.map(|c| resolve_color(&c, fallback))
            };
            BorderRule {
                active: resolved_style(
                    color(r.active_color, active_fallback),
                    [r.active_luminance_nits, r.active_effect_luminance_nits],
                    r.active_glow_margin,
                    r.glow_falloff,
                    r.active_opacity,
                    [r.active_backdrop_tonemap, r.active_backdrop_blur, r.active_refract],
                    r.active_effect,
                    (r.effect_speed, r.effect_depth, r.effect_fps),
                    (r.effect_settle_ms, r.dash_length, r.dash_gap, r.focus_fade_ms),
                ),
                inactive: resolved_style(
                    color(r.inactive_color, inactive_fallback),
                    [r.inactive_luminance_nits, r.inactive_effect_luminance_nits],
                    r.inactive_glow_margin,
                    r.glow_falloff,
                    r.inactive_opacity,
                    [r.inactive_backdrop_tonemap, r.inactive_backdrop_blur, r.inactive_refract],
                    r.inactive_effect,
                    (r.effect_speed, r.effect_depth, r.effect_fps),
                    (r.effect_settle_ms, r.dash_length, r.dash_gap, r.focus_fade_ms),
                ),
                app_id: r.app_id,
                title: r.title,
                effects_locked: r.effects_locked,
            }
        })
        .collect::<Vec<BorderRule>>();

    let stacked_active = resolved_style(
        raw.stacked_active_color.as_deref().map(|c| resolve_color(c, active_fallback)),
        [raw.stacked_active_luminance_nits, raw.stacked_active_effect_luminance_nits],
        raw.stacked_active_glow_margin,
        raw.stacked_glow_falloff,
        raw.stacked_active_opacity,
        [raw.stacked_active_backdrop_tonemap, raw.stacked_active_backdrop_blur, raw.stacked_active_refract],
        raw.stacked_active_effect,
        (raw.stacked_effect_speed, raw.stacked_effect_depth, raw.stacked_effect_fps),
        (raw.stacked_effect_settle_ms, raw.stacked_dash_length, raw.stacked_dash_gap, raw.stacked_focus_fade_ms),
    );
    let stacked_inactive = resolved_style(
        raw.stacked_inactive_color.as_deref().map(|c| resolve_color(c, inactive_fallback)),
        [raw.stacked_inactive_luminance_nits, raw.stacked_inactive_effect_luminance_nits],
        raw.stacked_inactive_glow_margin,
        raw.stacked_glow_falloff,
        raw.stacked_inactive_opacity,
        [raw.stacked_inactive_backdrop_tonemap, raw.stacked_inactive_backdrop_blur, raw.stacked_inactive_refract],
        raw.stacked_inactive_effect,
        (raw.stacked_effect_speed, raw.stacked_effect_depth, raw.stacked_effect_fps),
        (raw.stacked_effect_settle_ms, raw.stacked_dash_length, raw.stacked_dash_gap, raw.stacked_focus_fade_ms),
    );

    let sharing = raw.sharing.map(|s| SharingConfig {
        style: resolved_style(
            s.color.as_deref().map(|c| resolve_color(c, active_fallback)),
            [s.luminance_nits, s.effect_luminance_nits],
            s.glow_margin,
            s.glow_falloff,
            None,
            [None, None, None],
            s.effect,
            (s.effect_speed, s.effect_depth, s.effect_fps),
            (None, s.dash_length, s.dash_gap, None),
        ),
        include_monitor_shares: s.include_monitor_shares,
    });

    let any_effect = raw.active_effect != BorderEffect::None
        || sharing.as_ref().is_some_and(|s| s.style.effect.is_some_and(|e| e != BorderEffect::None))
        || stacked_active.effect.is_some_and(|e| e != BorderEffect::None)
        || stacked_inactive.effect.is_some_and(|e| e != BorderEffect::None)
        || raw.inactive_effect != BorderEffect::None
        || rules.iter().any(|r| {
            r.active.effect.is_some_and(|e| e != BorderEffect::None)
                || r.inactive.effect.is_some_and(|e| e != BorderEffect::None)
        });

    DecorationConfig {
        border_width: raw.border_width,
        corner_radius: raw.corner_radius,
        active: WindowStyle {
            color: resolve_color(&raw.active_color, active_fallback),
            luminance_nits: resolve_luminance(raw.active_luminance_nits),
            glow_margin: raw.active_glow_margin,
            glow_falloff: raw.glow_falloff,
            opacity: resolve_opacity(raw.active_opacity),
            backdrop_tonemap: raw.active_backdrop_tonemap,
            backdrop_blur: raw.active_backdrop_blur,
            refract: raw.active_refract,
            effect: raw.active_effect,
            effect_speed: resolve_effect_speed(raw.effect_speed),
            effect_luminance_nits: resolve_luminance(raw.active_effect_luminance_nits),
            effect_depth: resolve_effect_depth(raw.effect_depth),
            effect_fps: resolve_effect_fps(raw.effect_fps),
            effect_settle_ms: raw.effect_settle_ms,
            dash_length: resolve_dash_length(raw.dash_length),
            dash_gap: resolve_dash_gap(raw.dash_gap),
            focus_fade_ms: raw.focus_fade_ms,
            sweep: None,
            handoff: None,
        },
        inactive: WindowStyle {
            color: resolve_color(&raw.inactive_color, inactive_fallback),
            luminance_nits: resolve_luminance(raw.inactive_luminance_nits),
            glow_margin: raw.inactive_glow_margin,
            glow_falloff: raw.glow_falloff,
            opacity: resolve_opacity(raw.inactive_opacity),
            backdrop_tonemap: raw.inactive_backdrop_tonemap,
            backdrop_blur: raw.inactive_backdrop_blur,
            refract: raw.inactive_refract,
            effect: raw.inactive_effect,
            effect_speed: resolve_effect_speed(raw.effect_speed),
            effect_luminance_nits: resolve_luminance(raw.inactive_effect_luminance_nits),
            effect_depth: resolve_effect_depth(raw.effect_depth),
            effect_fps: resolve_effect_fps(raw.effect_fps),
            effect_settle_ms: raw.effect_settle_ms,
            dash_length: resolve_dash_length(raw.dash_length),
            dash_gap: resolve_dash_gap(raw.dash_gap),
            focus_fade_ms: raw.focus_fade_ms,
            sweep: None,
            handoff: None,
        },
        rules,
        stacked_active,
        stacked_inactive,
        obscured_opacity: resolve_opacity(raw.obscured_opacity),
        obscured_threshold: resolve_opacity(raw.obscured_threshold),
        backdrop_blur_radius: raw.backdrop_blur_radius,
        // Falls back to window white: what shows through a window should not
        // out-shine the window itself.
        backdrop_luminance_nits: raw
            .backdrop_luminance_nits
            .unwrap_or(sdr_white_nits)
            .clamp(10.0, 10000.0),
        refract_strength: raw.refract_strength.clamp(0.0, 200.0),
        refract_facet_size: raw.refract_facet_size.clamp(4.0, 2000.0),
        refract_dispersion: raw.refract_dispersion.clamp(0.0, 1.0),
        any_effect,
        sharing,
        focus_sweep: resolve_focus_sweep(raw.focus_sweep),
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;

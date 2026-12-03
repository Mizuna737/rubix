//! Time-dependent border behaviour layered over the steady ring: the focus
//! crossfade, settling effects, the focus sweep and the screen-share override.
//!
//! The ring shader and `style_for_window` stay the single place a border is
//! resolved. This module owns the clocks (when did each window last gain or
//! lose focus, which fades and sweeps are in flight, which windows the
//! ScreenCast portal is capturing) plus the pure maths that turns a clock into
//! a number, so the maths can be tested without a compositor.
//!
//! Nothing here asks for frames by itself: `RubixState::border_tick_interval`
//! only schedules ticks while a fade or sweep is live or an effect still
//! animates, and every time here is quantised to `FX_HZ`, so an idle desktop
//! stays idle and a live one damages 60 times a second at most.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use smithay::backend::renderer::Color32F;

use crate::config::{BorderEffect, SweepStyle, WindowStyle};
use crate::RubixState;

/// Rate fades, sweeps and settle ramps are sampled at.
pub(crate) const FX_HZ: f64 = 60.0;

/// How long a settling effect takes to ease out to the steady border.
const SETTLE_EASE_MS: f32 = 400.0;

/// `effect_speed` at or below this (what a configured 0 clamps to) makes `Dashes` static.
pub(crate) const STATIC_SPEED: f32 = 0.010_001;

/// A focus sweep in flight over one window, resolved for drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SweepDraw {
    /// Perimeter coordinate (0..1) the light enters at.
    pub entry: f32,
    /// Eased progress, 0..1.
    pub progress: f32,
    /// Overall brightness, falling to 0 at the end.
    pub fade: f32,
    /// Tail length as a fraction of the perimeter.
    pub length: f32,
    pub split: bool,
    pub color: Color32F,
    pub nits: Option<f32>,
}

/// A sweep-to-effect handoff in flight over one window, resolved for drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandoffDraw {
    /// Perimeter coordinate (0..1) the effect grows out from and counts its phase from.
    pub anchor: f32,
    /// How much of the ring the effect has been revealed over, 0..1.
    pub coverage: f32,
    /// When the effect's phase started counting.
    pub origin: Instant,
}

/// A blend between the inactive (0) and active (1) look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    dur: Duration,
}

impl Fade {
    fn progress(&self, now: Instant) -> f32 {
        let dur = self.dur.as_secs_f32().max(1e-3);
        (now.saturating_duration_since(self.start).as_secs_f32() / dur).clamp(0.0, 1.0)
    }

    /// Where the blend stands, 0..1 (1 = fully active). Ease-out.
    pub(crate) fn level(&self, now: Instant) -> f32 {
        let e = 1.0 - (1.0 - self.progress(now)).powi(3);
        self.from + (self.to - self.from) * e
    }

    fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

struct Sweep {
    start: Instant,
    entry: f32,
}

struct Handoff {
    /// When the reveal begins; later than now while the sweep is still travelling.
    start: Instant,
    anchor: f32,
    grow_ms: u32,
    /// Coverage held from the moment focus left mid-reveal, so the fade-out
    /// starts from what was showing.
    frozen: Option<f32>,
}

impl Handoff {
    fn coverage(&self, now: Instant) -> f32 {
        self.frozen.unwrap_or_else(|| match now.checked_duration_since(self.start) {
            None => 0.0,
            Some(d) => reveal_coverage(d.as_secs_f32() * 1000.0, self.grow_ms),
        })
    }

    fn growing(&self, now: Instant) -> bool {
        self.frozen.is_none()
            && now < self.start + Duration::from_millis(self.grow_ms as u64)
    }
}

/// Fraction of the ring revealed `elapsed_ms` into the grow: ease-out, instant at zero length.
pub(crate) fn reveal_coverage(elapsed_ms: f32, grow_ms: u32) -> f32 {
    if grow_ms == 0 {
        return 1.0;
    }
    let t = (elapsed_ms / grow_ms as f32).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Where a handoff's effect is anchored: where the sweep ends. A split sweep's heads
/// meet opposite the entry; a single head comes back round to it.
pub(crate) fn handoff_anchor(style: SweepStyle, entry: f32) -> f32 {
    match style {
        SweepStyle::Split => (entry + 0.5).rem_euclid(1.0),
        SweepStyle::Single => entry,
    }
}

/// Milliseconds after focus gain at which the reveal begins: when the sweep arrives
/// at its end point, or at once when no sweep runs.
pub(crate) fn reveal_start_ms(sweep_fired: bool, sweep_duration_ms: u32) -> u32 {
    if sweep_fired { sweep_duration_ms } else { 0 }
}

/// Reveal mask at perimeter coordinate `p`: opens both ways from `anchor` and
/// reaches every point, seam included, at full coverage. Reference for
/// `revealMask` in the shader. `feather` is the soft edge as a perimeter fraction.
#[cfg(test)]
pub(crate) fn reveal_mask(p: f32, anchor: f32, coverage: f32, feather: f32) -> f32 {
    let d = ((p - anchor + 0.5).rem_euclid(1.0) - 0.5).abs();
    ((coverage * (0.5 + feather) - d) / feather).clamp(0.0, 1.0)
}

/// Copy the effect-related fields of `src` onto `dst`.
pub(crate) fn copy_effect(dst: &mut WindowStyle, src: &WindowStyle) {
    dst.effect = src.effect;
    dst.effect_speed = src.effect_speed;
    dst.effect_depth = src.effect_depth;
    dst.effect_fps = src.effect_fps;
    dst.dash_length = src.dash_length;
    dst.dash_gap = src.dash_gap;
    dst.effect_luminance_nits = src.effect_luminance_nits;
}

/// How much of an effect's amplitude remains `elapsed_ms` after its state began.
/// `settle_ms == 0` never settles; otherwise full strength until then, then an
/// ease-out to zero over `SETTLE_EASE_MS`.
pub(crate) fn settle_amp(elapsed_ms: f32, settle_ms: u32) -> f32 {
    if settle_ms == 0 {
        return 1.0;
    }
    let t = ((elapsed_ms - settle_ms as f32) / SETTLE_EASE_MS).clamp(0.0, 1.0);
    (1.0 - t).powi(3)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// The luminance a style's border actually emits on an HDR output: its explicit
/// level, or what the white-referred fallback works out to.
fn emitted_nits(style: &WindowStyle, sdr_white_nits: f32) -> f32 {
    style.luminance_nits.unwrap_or_else(|| {
        let c = crate::hdr_shaders::srgb_to_bt2020_abs10k(style.color, sdr_white_nits);
        crate::hdr_shaders::bt2020_luminance([c.r(), c.g(), c.b()]) * 10_000.0
    })
}

/// Scale an effect's reach by `amp` (1 = as configured, 0 = steady border).
/// Dashes close their gaps instead, so they merge into a solid ring rather than
/// snapping to one. At zero the effect is dropped so it stops asking for frames.
pub(crate) fn scale_effect(style: &mut WindowStyle, amp: f32, sdr_white_nits: f32) {
    if style.effect == BorderEffect::None || amp >= 1.0 {
        return;
    }
    let amp = amp.max(0.0);
    style.effect_depth *= amp;
    style.dash_gap *= amp;
    if let Some(peak) = style.effect_luminance_nits {
        let base = emitted_nits(style, sdr_white_nits);
        style.effect_luminance_nits = Some(lerp(base, peak, amp));
    }
    if amp <= 0.0 {
        style.effect = BorderEffect::None;
    }
}

/// The look `level` of the way from `inactive` to `active`. `current` is the
/// style of the state the window is actually in; everything not blended
/// (opacity, backdrop flags) comes from it.
///
/// Effects are discrete, so when the two sides differ the dominant side's effect
/// plays with its amplitude dipping to nothing at the midpoint rather than
/// snapping.
pub(crate) fn blend_styles(
    active: &WindowStyle,
    inactive: &WindowStyle,
    current: &WindowStyle,
    level: f32,
    sdr_white_nits: f32,
) -> WindowStyle {
    let level = level.clamp(0.0, 1.0);
    let mut out = current.clone();
    out.color = Color32F::new(
        lerp(inactive.color.r(), active.color.r(), level),
        lerp(inactive.color.g(), active.color.g(), level),
        lerp(inactive.color.b(), active.color.b(), level),
        lerp(inactive.color.a(), active.color.a(), level),
    );
    out.glow_margin =
        lerp(inactive.glow_margin as f32, active.glow_margin as f32, level).round() as u32;
    out.glow_falloff = lerp(inactive.glow_falloff, active.glow_falloff, level);
    out.luminance_nits = match (active.luminance_nits, inactive.luminance_nits) {
        (None, None) => None,
        _ => Some(lerp(
            emitted_nits(inactive, sdr_white_nits),
            emitted_nits(active, sdr_white_nits),
            level,
        )),
    };

    let dominant = if level >= 0.5 { active } else { inactive };
    out.effect = dominant.effect;
    out.effect_speed = dominant.effect_speed;
    out.effect_depth = dominant.effect_depth;
    out.effect_fps = dominant.effect_fps;
    out.dash_length = dominant.dash_length;
    out.dash_gap = dominant.dash_gap;
    out.effect_luminance_nits = dominant.effect_luminance_nits;
    let amp = if active.effect == inactive.effect {
        if let (Some(a), Some(i)) = (active.effect_luminance_nits, inactive.effect_luminance_nits) {
            out.effect_luminance_nits = Some(lerp(i, a, level));
        }
        1.0
    } else {
        (2.0 * level - 1.0).abs()
    };
    scale_effect(&mut out, amp, sdr_white_nits);
    out
}

// ---- focus sweep geometry ----

fn quarter(half: (f32, f32), r: f32) -> f32 {
    ((half.0 - r) + (half.1 - r) + r * std::f32::consts::FRAC_PI_2).max(1.0 / 65536.0)
}

/// Arc-length coordinate, 0..1, of the boundary point `u` into the first
/// quadrant, unfolded into the quadrant `pos` falls in. Mirrors `perimeterCoord`
/// in the ring shader: 0 at the right edge's midpoint, increasing clockwise on
/// screen (y down), so the top centre is 0.75.
fn unfold(u: f32, pos: (f32, f32), quarter: f32) -> f32 {
    let t = match (pos.1 >= 0.0, pos.0 >= 0.0) {
        (true, true) => u,
        (true, false) => 2.0 * quarter - u,
        (false, true) => 4.0 * quarter - u,
        (false, false) => 2.0 * quarter + u,
    };
    t / (4.0 * quarter)
}

/// Perimeter coordinate of the window-edge point nearest to `target`, given as an
/// offset from the window's centre. `None` (no earlier focus) enters at top-centre.
pub(crate) fn entry_coord(half: (f32, f32), radius: f32, target: Option<(f32, f32)>) -> f32 {
    let Some((tx, ty)) = target else { return 0.75 };
    let r = radius.min(half.0).min(half.1).max(0.0);
    let q = quarter(half, r);
    let inner = (half.0 - r, half.1 - r);
    let (ax, ay) = (tx.abs(), ty.abs());
    let d = (ax - inner.0, ay - inner.1);
    let u = if d.0 > 0.0 && d.1 > 0.0 {
        inner.1 + r * d.1.atan2(d.0)
    } else if ax - half.0 >= ay - half.1 {
        ay.clamp(0.0, inner.1)
    } else {
        inner.1 + r * std::f32::consts::FRAC_PI_2 + (inner.0 - ax.clamp(0.0, inner.0))
    };
    unfold(u, (tx, ty), q)
}

/// Brightness 0..1 at perimeter coordinate `p` for a sweep that entered at `entry`
/// and has travelled `progress` of its way. Reference for `sweepAmount` in the shader,
/// which cannot be unit-tested without a GPU.
///
/// A head moves clockwise from the entry point (Split adds a second one moving
/// the other way, each covering half the perimeter). Its tail trails behind and
/// only exists along ground already covered, so nothing lights up before the head
/// arrives.
#[cfg(test)]
pub(crate) fn sweep_intensity(p: f32, entry: f32, progress: f32, split: bool, length: f32) -> f32 {
    let travelled = progress.clamp(0.0, 1.0) * if split { 0.5 } else { 1.0 };
    let tail = |behind: f32| {
        if behind > length || behind > travelled {
            0.0
        } else {
            let x = 1.0 - behind / length;
            x * x
        }
    };
    let cw = tail((entry + travelled - p).rem_euclid(1.0));
    if split {
        (cw + tail((p - (entry - travelled)).rem_euclid(1.0))).min(1.0)
    } else {
        cw
    }
}

/// Overall brightness of a sweep `t` (raw time fraction) of the way through: full
/// until three quarters, then gone by the end.
pub(crate) fn sweep_fade(t: f32) -> f32 {
    let x = ((t - 0.75) / 0.25).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

// ---- dashes ----

/// Dash layout for a perimeter of `perimeter` px: `(length, period)` nudged so a
/// whole number of periods fits and the pattern has no seam where it wraps.
#[cfg(test)]
pub(crate) fn dash_layout(perimeter: f32, length: f32, gap: f32) -> (f32, f32) {
    let period = (length + gap).max(1.0);
    let count = (perimeter / period).round().max(1.0);
    let scale = perimeter / (count * period);
    (length * scale, period * scale)
}

/// Whether arc position `s` px is inside a dash, for dashes of `length` every
/// `period` px drifting `offset` px clockwise.
#[cfg(test)]
pub(crate) fn dash_on(s: f32, offset: f32, length: f32, period: f32) -> bool {
    (s - offset).rem_euclid(period) < length
}

// ---- state ----

/// Clock for fades, sweeps, settling and screen-share tracking.
pub struct BorderFx {
    /// The frame clock, quantised to `FX_HZ`; every resolution this frame reads it.
    pub(crate) now: Instant,
    /// When each window last entered each state: `[inactive, active]`.
    since: HashMap<u32, [Instant; 2]>,
    fades: HashMap<u32, Fade>,
    sweeps: HashMap<u32, Sweep>,
    handoffs: HashMap<u32, Handoff>,
    last_focused: Option<u32>,
    /// The last window that held focus, kept across moments of no focus.
    last_window: Option<u32>,
    /// Centre of that window, remembered so it survives the window closing.
    last_center: Option<(f32, f32)>,
    last_sweep_start: Option<Instant>,
    shared_windows: HashSet<u32>,
    shared_monitors: HashSet<String>,
}

impl BorderFx {
    pub fn new(now: Instant) -> Self {
        Self {
            now,
            since: HashMap::new(),
            fades: HashMap::new(),
            sweeps: HashMap::new(),
            handoffs: HashMap::new(),
            last_focused: None,
            last_window: None,
            last_center: None,
            last_sweep_start: None,
            shared_windows: HashSet::new(),
            shared_monitors: HashSet::new(),
        }
    }

    /// Track exactly the windows in `ids`; one seen for the first time starts
    /// both state clocks now.
    fn sync_windows(&mut self, ids: impl Iterator<Item = u32> + Clone) {
        let now = self.now;
        for id in ids.clone() {
            self.since.entry(id).or_insert([now, now]);
        }
        let live: HashSet<u32> = ids.collect();
        self.since.retain(|id, _| live.contains(id));
        self.fades.retain(|id, _| live.contains(id));
        self.sweeps.retain(|id, _| live.contains(id));
        self.handoffs.retain(|id, _| live.contains(id));
    }

    /// Milliseconds the window has spent in its current state.
    pub(crate) fn state_elapsed_ms(&self, id: u32, active: bool) -> f32 {
        self.since.get(&id).map_or(f32::MAX, |s| {
            self.now.saturating_duration_since(s[usize::from(active)]).as_secs_f32() * 1000.0
        })
    }

    /// The blend level while a fade is running for `id`.
    pub(crate) fn fade_level(&self, id: u32) -> Option<f32> {
        self.fades.get(&id).map(|f| f.level(self.now))
    }

    fn current_level(&self, id: u32, focused_before: bool) -> f32 {
        self.fade_level(id).unwrap_or(if focused_before { 1.0 } else { 0.0 })
    }

    /// Head start of a fade toward `to`, from wherever the window currently is, so a
    /// fade interrupted mid-way continues rather than snapping.
    fn start_fade(&mut self, id: u32, was_focused: bool, to: f32, ms: u32) {
        let from = self.current_level(id, was_focused);
        if ms == 0 {
            self.fades.remove(&id);
        } else {
            self.fades.insert(
                id,
                Fade { from, to, start: self.now, dur: Duration::from_millis(ms as u64) },
            );
        }
    }

    pub(crate) fn sweep_for(&self, id: u32, duration_ms: u32) -> Option<(f32, f32)> {
        let s = self.sweeps.get(&id)?;
        let t = self.now.saturating_duration_since(s.start).as_secs_f32()
            / (duration_ms.max(1) as f32 / 1000.0);
        (t < 1.0).then_some((s.entry, t))
    }

    pub(crate) fn handoff_draw(&self, id: u32) -> Option<HandoffDraw> {
        let h = self.handoffs.get(&id)?;
        Some(HandoffDraw { anchor: h.anchor, coverage: h.coverage(self.now), origin: h.start })
    }

    pub(crate) fn is_live(&self, id: u32) -> bool {
        self.fades.contains_key(&id)
            || self.sweeps.contains_key(&id)
            || self.handoffs.get(&id).is_some_and(|h| h.growing(self.now))
    }

    pub(crate) fn any_live(&self) -> bool {
        !self.fades.is_empty()
            || !self.sweeps.is_empty()
            || self.handoffs.values().any(|h| h.growing(self.now))
    }

    fn retire(&mut self, sweep_ms: u32) {
        let now = self.now;
        self.fades.retain(|_, f| !f.done(now));
        // A handoff outlives its reveal (the effect keeps its phase) but not the
        // window's active look.
        let (fades, focused) = (&self.fades, self.last_focused);
        self.handoffs.retain(|id, _| focused == Some(*id) || fades.contains_key(id));
        let dur = Duration::from_millis(sweep_ms as u64);
        self.sweeps.retain(|_, s| now.saturating_duration_since(s.start) < dur);
    }

    /// Replace the set of captured targets. True when anything changed.
    pub(crate) fn set_shared(&mut self, windows: HashSet<u32>, monitors: HashSet<String>) -> bool {
        let changed = windows != self.shared_windows || monitors != self.shared_monitors;
        self.shared_windows = windows;
        self.shared_monitors = monitors;
        changed
    }

    pub(crate) fn window_is_captured(&self, id: u32) -> bool {
        self.shared_windows.contains(&id)
    }

    pub(crate) fn monitor_is_captured(&self, name: &str) -> bool {
        self.shared_monitors.contains(name)
    }

    pub(crate) fn any_monitor_captured(&self) -> bool {
        !self.shared_monitors.is_empty()
    }
}

/// Snap `now` down to a `FX_HZ` tick counted from `start`.
fn quantise(start: Instant, now: Instant) -> Instant {
    let ticks = (now.saturating_duration_since(start).as_secs_f64() * FX_HZ).floor();
    start + Duration::from_secs_f64(ticks / FX_HZ)
}

impl RubixState {
    fn window_center(&self, id: u32) -> Option<(f32, f32)> {
        let window = self.windows.get(&id)?;
        let loc = self.space.element_location(window)?;
        let size = window.geometry().size;
        Some((loc.x as f32 + size.w as f32 / 2.0, loc.y as f32 + size.h as f32 / 2.0))
    }

    /// Once per frame, before rendering: advance the frame clock, notice a focus
    /// change and start whatever it sets off, retire what has finished.
    pub(crate) fn step_border_fx(&mut self) {
        let now = quantise(self.start_time, Instant::now());
        self.border_fx.now = now;
        self.border_fx.sync_windows(self.windows.keys().copied());

        let focused = self.focused_window_id();
        if focused != self.border_fx.last_focused {
            self.border_fx_focus_changed(focused);
        }
        if let Some(id) = focused
            && let Some(center) = self.window_center(id)
        {
            self.border_fx.last_center = Some(center);
        }
        let sweep_ms = self.config.decoration.focus_sweep.duration_ms;
        self.border_fx.retire(sweep_ms);
    }

    fn border_fx_focus_changed(&mut self, focused: Option<u32>) {
        let old = self.border_fx.last_focused;
        let now = self.border_fx.now;
        // Resolved before touching the clocks: the fade length is the destination
        // state's own `focus_fade_ms`, which can differ per rule.
        let fade_ms = |id: u32, active: bool| {
            self.windows
                .contains_key(&id)
                .then(|| crate::decoration::base_style(self, id, active).focus_fade_ms)
        };
        let old_ms = old.and_then(|id| fade_ms(id, false));
        let new_ms = focused.and_then(|id| fade_ms(id, true));

        if let (Some(id), Some(ms)) = (old, old_ms) {
            self.border_fx.start_fade(id, true, 0.0, ms);
            if let Some(h) = self.border_fx.handoffs.get_mut(&id)
                && h.frozen.is_none()
                && h.growing(now)
            {
                h.frozen = Some(h.coverage(now));
            }
            if let Some(s) = self.border_fx.since.get_mut(&id) {
                s[0] = now;
            }
        }
        if let (Some(id), Some(ms)) = (focused, new_ms) {
            self.border_fx.start_fade(id, false, 1.0, ms);
            if let Some(s) = self.border_fx.since.get_mut(&id) {
                s[1] = now;
            }
        }
        if let Some(id) = focused {
            self.start_focus_light(id);
            self.border_fx.last_window = Some(id);
        }
        self.border_fx.last_focused = focused;
    }

    /// Start the sweep and the handoff for a window that just gained focus.
    fn start_focus_light(&mut self, id: u32) {
        let cfg = self.config.decoration.focus_sweep.clone();
        let now = self.border_fx.now;
        let Some(window) = self.windows.get(&id) else { return };
        if (!cfg.enabled && !cfg.handoff) || crate::state::is_unmanaged(window) {
            return;
        }
        let revisit = self.border_fx.last_window == Some(id);
        let size = window.geometry().size;
        let half = (size.w as f32 / 2.0, size.h as f32 / 2.0);
        let target = match (self.border_fx.last_center, self.window_center(id)) {
            (Some(prev), Some(mine)) if self.border_fx.last_window.is_some() && !revisit => {
                Some((prev.0 - mine.0, prev.1 - mine.1))
            }
            _ => None,
        };
        let entry = entry_coord(half, self.config.decoration.corner_radius as f32, target);
        let too_soon = self.border_fx.last_sweep_start.is_some_and(|t| {
            now.saturating_duration_since(t) < Duration::from_millis(cfg.min_interval_ms as u64)
        });
        let sweeps = cfg.enabled && !revisit && !too_soon;
        if sweeps {
            self.border_fx.sweeps.insert(id, Sweep { start: now, entry });
            self.border_fx.last_sweep_start = Some(now);
        }
        if cfg.handoff {
            let anchor = if sweeps { handoff_anchor(cfg.style, entry) } else { entry };
            let delay = reveal_start_ms(sweeps, cfg.duration_ms);
            self.border_fx.handoffs.insert(
                id,
                Handoff {
                    start: now + Duration::from_millis(delay as u64),
                    anchor,
                    grow_ms: cfg.grow_ms,
                    frozen: None,
                },
            );
        } else {
            self.border_fx.handoffs.remove(&id);
        }
    }

    /// Re-read which windows and monitors the ScreenCast portal is streaming and,
    /// when that changed, repaint so the share border appears or goes at once.
    pub(crate) fn refresh_sharing(&mut self) {
        let mut windows = HashSet::new();
        let mut monitors = HashSet::new();
        if let Some(captures) = &self.screencast_captures {
            for (target, _) in captures.lock().unwrap().values() {
                match target {
                    crate::portal::capture::CaptureTarget::Window(id) => {
                        windows.insert(*id);
                    }
                    crate::portal::capture::CaptureTarget::Monitor(name) => {
                        monitors.insert(name.clone());
                    }
                }
            }
        }
        if self.border_fx.set_shared(windows, monitors) && self.config.decoration.sharing.is_some() {
            self.nudge_render();
        }
    }

    /// Whether `id` is being screen-shared: captured as a window, or (opt-in)
    /// sitting on an output that is captured whole.
    pub(crate) fn window_is_shared(&self, id: u32) -> bool {
        let Some(sharing) = &self.config.decoration.sharing else { return false };
        if self.border_fx.window_is_captured(id) {
            return true;
        }
        if !sharing.include_monitor_shares || !self.border_fx.any_monitor_captured() {
            return false;
        }
        self.windows.get(&id).is_some_and(|window| {
            self.space
                .outputs_for_element(window)
                .iter()
                .any(|o| self.border_fx.monitor_is_captured(&o.name()))
        })
    }
}

/// The sweep for `id` resolved against the config, or `None` when none is live.
pub(crate) fn sweep_draw(
    state: &RubixState,
    id: u32,
    active_color: Color32F,
    active: &WindowStyle,
) -> Option<SweepDraw> {
    let cfg = &state.config.decoration.focus_sweep;
    if !cfg.enabled {
        return None;
    }
    let (entry, t) = state.border_fx.sweep_for(id, cfg.duration_ms)?;
    // Above the border by default, so the light reads as brighter than what it
    // travels over: the effect's own peak, else half again the border, else
    // double SDR white.
    let nits = cfg.nits.or(active.effect_luminance_nits).or(active.luminance_nits.map(|n| n * 1.5)).or(Some(
        state.sdr_white_nits * 2.0,
    ));
    Some(SweepDraw {
        entry,
        progress: crate::stack_anim::ease(cfg.easing, t),
        fade: sweep_fade(t),
        length: cfg.length,
        split: cfg.style == SweepStyle::Split,
        color: cfg.color.unwrap_or(active_color),
        nits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: (f32, f32) = (100.0, 50.0);
    const R: f32 = 10.0;

    fn style() -> WindowStyle {
        let mut s = crate::config::DecorationConfig::default().active;
        s.effect = BorderEffect::None;
        s
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn entry_faces_the_other_window() {
        assert!(near(entry_coord(HALF, R, Some((900.0, 0.0))), 0.0), "right");
        assert!(near(entry_coord(HALF, R, Some((0.0, 900.0))), 0.25), "below");
        assert!(near(entry_coord(HALF, R, Some((-900.0, 0.0))), 0.5), "left");
        assert!(near(entry_coord(HALF, R, Some((0.0, -900.0))), 0.75), "above");
    }

    #[test]
    fn entry_defaults_to_top_centre_and_matches_it() {
        assert!(near(entry_coord(HALF, R, None), 0.75));
        assert!(near(entry_coord(HALF, R, None), entry_coord(HALF, R, Some((0.0, -5000.0)))));
    }

    #[test]
    fn diagonal_neighbour_enters_on_the_corner_arc() {
        let p = entry_coord(HALF, R, Some((5000.0, 5000.0)));
        let q = quarter(HALF, R);
        let expected = (40.0 + R * std::f32::consts::FRAC_PI_4) / (4.0 * q);
        assert!((p - expected).abs() < 1e-3, "{p} vs {expected}");
    }

    #[test]
    fn entry_for_an_overlapping_window_picks_the_nearest_edge() {
        // Inside the rect, closest to the right edge.
        assert!(near(entry_coord(HALF, R, Some((90.0, 5.0))), 5.0 / (4.0 * quarter(HALF, R))));
        // Inside, closest to the bottom edge.
        let p = entry_coord(HALF, R, Some((0.0, 40.0)));
        assert!(near(p, 0.25), "{p}");
    }

    #[test]
    fn entry_is_always_a_valid_coordinate() {
        for (x, y) in [(0.0, 0.0), (1.0, -1.0), (-300.0, 20.0), (7.0, 7.0), (-1e6, 1e6)] {
            let p = entry_coord(HALF, R, Some((x, y)));
            assert!((0.0..=1.0).contains(&p), "{p} for ({x}, {y})");
        }
        // Zero-radius and over-rounded windows do not divide by zero.
        assert!(entry_coord((50.0, 50.0), 0.0, Some((100.0, 100.0))).is_finite());
        assert!(entry_coord((50.0, 20.0), 500.0, Some((100.0, 100.0))).is_finite());
    }

    #[test]
    fn sweep_is_dark_before_the_head_arrives() {
        // Just started: a point well away from the entry is unlit.
        assert_eq!(sweep_intensity(0.5, 0.0, 0.05, false, 0.15), 0.0);
        // The head is at its brightest and the tail dims behind it.
        let head = sweep_intensity(0.3, 0.0, 0.3, false, 0.15);
        let tail = sweep_intensity(0.2, 0.0, 0.3, false, 0.15);
        assert!(near(head, 1.0) && tail < head && tail > 0.0);
        assert_eq!(sweep_intensity(0.1, 0.0, 0.3, false, 0.15), 0.0, "past the tail");
        assert_eq!(sweep_intensity(0.4, 0.0, 0.3, false, 0.15), 0.0, "ahead of the head");
    }

    #[test]
    fn split_heads_leave_in_opposite_directions_and_meet_opposite() {
        let entry = 0.25;
        let a = sweep_intensity(0.30, entry, 0.2, true, 0.15);
        let b = sweep_intensity(0.20, entry, 0.2, true, 0.15);
        assert!(a > 0.0 && b > 0.0, "both sides are lit");
        // At the end the heads are on the far side, half a turn from entry.
        let far = (entry + 0.5).rem_euclid(1.0);
        assert!(sweep_intensity(far, entry, 1.0, true, 0.15) > 0.9);
        assert!(sweep_intensity(entry, entry, 1.0, true, 0.15) < 0.01, "the entry has gone dark");
    }

    #[test]
    fn single_head_goes_the_whole_way_round() {
        let entry = 0.75;
        // Half way round the head is on the opposite side.
        assert!(sweep_intensity(0.25, entry, 0.5, false, 0.15) > 0.9);
        assert!(sweep_intensity(0.75, entry, 0.5, false, 0.15) < 0.01);
    }

    #[test]
    fn sweep_covers_at_most_the_tail_length() {
        let n = 2000;
        let lit = (0..n).filter(|i| sweep_intensity(*i as f32 / n as f32, 0.1, 0.6, false, 0.15) > 0.0).count();
        let frac = lit as f32 / n as f32;
        assert!((frac - 0.15).abs() < 0.01, "{frac}");
    }

    #[test]
    fn sweep_fades_out_at_the_end() {
        assert_eq!(sweep_fade(0.0), 1.0);
        assert_eq!(sweep_fade(0.75), 1.0);
        assert!(sweep_fade(0.9) < 1.0 && sweep_fade(0.9) > 0.0);
        assert_eq!(sweep_fade(1.0), 0.0);
    }

    #[test]
    fn fade_runs_from_one_state_to_the_other() {
        let t0 = Instant::now();
        let f = Fade { from: 0.0, to: 1.0, start: t0, dur: Duration::from_millis(100) };
        assert_eq!(f.level(t0), 0.0);
        assert!(f.level(t0 + Duration::from_millis(50)) > 0.5, "ease-out leads linear");
        assert_eq!(f.level(t0 + Duration::from_millis(100)), 1.0);
        assert!(f.done(t0 + Duration::from_millis(100)));
        assert!(!f.done(t0 + Duration::from_millis(99)));
    }

    #[test]
    fn an_interrupted_fade_continues_from_where_it_was() {
        let t0 = Instant::now();
        let mut fx = BorderFx::new(t0);
        fx.start_fade(1, false, 1.0, 100);
        fx.now = t0 + Duration::from_millis(40);
        let mid = fx.fade_level(1).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        // Focus leaves again: the fade back starts at `mid`, not at 1.
        fx.start_fade(1, true, 0.0, 100);
        assert_eq!(fx.fade_level(1).unwrap(), mid);
        fx.now = t0 + Duration::from_millis(200);
        assert_eq!(fx.fade_level(1).unwrap(), 0.0);
    }

    #[test]
    fn a_zero_length_fade_is_instant() {
        let mut fx = BorderFx::new(Instant::now());
        fx.start_fade(1, false, 1.0, 0);
        assert!(fx.fade_level(1).is_none());
    }

    #[test]
    fn blend_endpoints_match_the_states() {
        let mut active = style();
        active.color = Color32F::new(1.0, 0.0, 0.0, 1.0);
        active.glow_margin = 12;
        let mut inactive = style();
        inactive.color = Color32F::new(0.0, 0.0, 1.0, 0.5);
        let at1 = blend_styles(&active, &inactive, &active, 1.0, 200.0);
        let at0 = blend_styles(&active, &inactive, &inactive, 0.0, 200.0);
        assert_eq!(at1.color, active.color);
        assert_eq!(at1.glow_margin, 12);
        assert_eq!(at0.color, inactive.color);
        assert_eq!(at0.glow_margin, 0);
        let mid = blend_styles(&active, &inactive, &active, 0.5, 200.0);
        assert!(near(mid.color.r(), 0.5) && near(mid.color.a(), 0.75));
        assert_eq!(mid.glow_margin, 6);
    }

    #[test]
    fn blending_luminance_stays_unset_when_neither_side_sets_it() {
        let (a, i) = (style(), style());
        assert_eq!(blend_styles(&a, &i, &a, 0.4, 200.0).luminance_nits, None);
        let mut a = style();
        a.luminance_nits = Some(600.0);
        let mid = blend_styles(&a, &i, &a, 0.5, 200.0).luminance_nits.unwrap();
        assert!(mid > 200.0 && mid < 600.0, "{mid}");
    }

    #[test]
    fn differing_effects_dip_to_nothing_at_the_midpoint() {
        let mut active = style();
        active.effect = BorderEffect::Breathing;
        active.effect_depth = 0.6;
        let inactive = style();
        let near_active = blend_styles(&active, &inactive, &active, 0.9, 200.0);
        assert_eq!(near_active.effect, BorderEffect::Breathing);
        assert!(near(near_active.effect_depth, 0.6 * 0.8));
        let mid = blend_styles(&active, &inactive, &active, 0.5, 200.0);
        assert_eq!(mid.effect, BorderEffect::None, "no amplitude left to animate");
        let near_inactive = blend_styles(&active, &inactive, &active, 0.2, 200.0);
        assert_eq!(near_inactive.effect, BorderEffect::None);
    }

    #[test]
    fn settle_holds_then_eases_out_then_stops() {
        assert_eq!(settle_amp(1e9, 0), 1.0, "0 never settles");
        assert_eq!(settle_amp(0.0, 3000), 1.0);
        assert_eq!(settle_amp(3000.0, 3000), 1.0);
        let mid = settle_amp(3200.0, 3000);
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(settle_amp(3400.0, 3000), 0.0);
    }

    #[test]
    fn scaling_an_effect_to_zero_drops_it() {
        let mut s = style();
        s.effect = BorderEffect::Pulse;
        s.effect_depth = 0.6;
        s.effect_luminance_nits = Some(700.0);
        scale_effect(&mut s, 0.5, 200.0);
        assert!(near(s.effect_depth, 0.3));
        assert!(s.effect_luminance_nits.unwrap() < 700.0);
        scale_effect(&mut s, 0.0, 200.0);
        assert_eq!(s.effect, BorderEffect::None);
    }

    #[test]
    fn settling_dashes_close_their_gaps() {
        let mut s = style();
        s.effect = BorderEffect::Dashes;
        s.dash_gap = 8.0;
        scale_effect(&mut s, 0.25, 200.0);
        assert!(near(s.dash_gap, 2.0));
    }

    #[test]
    fn dash_layout_fits_a_whole_number_of_periods() {
        let (len, period) = dash_layout(1000.0, 12.0, 8.0);
        assert!(near(1000.0 / period, (1000.0 / period).round()));
        assert!(near(len / period, 12.0 / 20.0), "ratio of dash to period is kept");
        // A perimeter shorter than one period still gets one.
        let (_, p) = dash_layout(5.0, 12.0, 8.0);
        assert!(near(p, 5.0));
    }

    #[test]
    fn dashes_alternate_and_march() {
        let (len, period) = (12.0, 20.0);
        assert!(dash_on(0.0, 0.0, len, period));
        assert!(dash_on(11.9, 0.0, len, period));
        assert!(!dash_on(12.1, 0.0, len, period));
        assert!(dash_on(20.5, 0.0, len, period));
        // Shifting the offset clockwise moves a dash forward.
        assert!(!dash_on(1.0, 5.0, len, period), "the gap before the moved dash");
        assert!(dash_on(16.0, 5.0, len, period));
        // Negative positions wrap rather than going dark.
        assert!(dash_on(-0.5 + 20.0, 0.0, len, period) == dash_on(-0.5, 0.0, len, period));
    }

    #[test]
    fn handoff_anchors_where_the_sweep_ends() {
        assert!(near(handoff_anchor(SweepStyle::Single, 0.3), 0.3), "single comes back to the entry");
        assert!(near(handoff_anchor(SweepStyle::Split, 0.3), 0.8), "split heads meet opposite");
        assert!(near(handoff_anchor(SweepStyle::Split, 0.75), 0.25), "wraps past the seam");
    }

    #[test]
    fn reveal_opens_both_ways_across_the_seam() {
        let f = 0.01;
        // Anchored just past the seam: the mask reaches back across it as fast as forward.
        let anchor = 0.02;
        assert_eq!(reveal_mask(anchor, anchor, 0.0, f), 0.0, "nothing before it starts");
        let c = 0.2;
        let ahead = reveal_mask(0.10, anchor, c, f);
        let behind = reveal_mask(0.94, anchor, c, f);
        assert!(near(ahead, 1.0) && near(behind, 1.0), "{ahead} {behind}");
        assert_eq!(reveal_mask(0.60, anchor, c, f), 0.0, "far side still hidden");
        let edge = reveal_mask(anchor + c * 0.5, anchor, c, f);
        assert!(edge > 0.0 && edge < 1.0 || near(edge, 1.0), "soft edge {edge}");
        // Full coverage reaches the opposite point, so the ring is complete.
        for p in [0.0, 0.25, 0.52, 0.77, 0.999] {
            assert!(near(reveal_mask(p, anchor, 1.0, f), 1.0), "{p}");
        }
    }

    #[test]
    fn reveal_coverage_eases_out_to_full() {
        assert_eq!(reveal_coverage(0.0, 300), 0.0);
        assert!(reveal_coverage(150.0, 300) > 0.5, "ease-out is front-loaded");
        assert_eq!(reveal_coverage(300.0, 300), 1.0);
        assert_eq!(reveal_coverage(5.0, 0), 1.0, "zero length is instant");
    }

    #[test]
    fn handoff_waits_for_the_sweep_and_the_fallback_starts_at_once() {
        let t0 = Instant::now();
        let h = Handoff {
            start: t0 + Duration::from_millis(reveal_start_ms(true, 450) as u64),
            anchor: 0.0,
            grow_ms: 300,
            frozen: None,
        };
        assert_eq!(h.coverage(t0 + Duration::from_millis(449)), 0.0);
        assert!(h.coverage(t0 + Duration::from_millis(600)) > 0.0);
        assert_eq!(h.coverage(t0 + Duration::from_millis(750)), 1.0);
        assert!(h.growing(t0 + Duration::from_millis(600)));
        assert!(!h.growing(t0 + Duration::from_millis(750)), "static once grown");
        assert_eq!(reveal_start_ms(false, 450), 0);
    }

    #[test]
    fn settle_still_wins_over_a_slow_handoff() {
        // Sweep 450 + grow 300 = 750 ms to full; a 200 ms settle is already gone by then.
        let full_at = (reveal_start_ms(true, 450) + 300) as f32;
        assert_eq!(settle_amp(full_at, 200), 0.0);
    }

    #[test]
    fn quantise_snaps_down_to_a_tick() {
        let start = Instant::now();
        let a = quantise(start, start + Duration::from_millis(100));
        let b = quantise(start, start + Duration::from_millis(105));
        assert_eq!(a, b, "same 60 Hz tick");
        assert!(quantise(start, start + Duration::from_millis(118)) > a);
    }

    #[test]
    fn set_shared_reports_only_real_changes() {
        let mut fx = BorderFx::new(Instant::now());
        let w: HashSet<u32> = [3].into();
        assert!(fx.set_shared(w.clone(), HashSet::new()));
        assert!(!fx.set_shared(w, HashSet::new()));
        assert!(fx.set_shared(HashSet::new(), ["DP-1".to_string()].into()));
        assert!(fx.monitor_is_captured("DP-1") && !fx.window_is_captured(3));
    }
}

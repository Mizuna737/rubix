//! Per-output module runtime: builds each `Full` edge's modules, ticks the ones
//! that are due, lays them out, and keeps a `SceneTween` per module so the
//! renderer always has the current animated draw list.
//!
//! No renderer here. `BarRuntime::step_all` is called from
//! `RubixState::step_animations`, where the line tweens are stepped, and
//! `bar::module_elements` reads the result at compose time.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::bar_geometry::{edge_rect, CapEdges, EdgeSide};
use crate::config::BarEdgeMode;
use crate::bar_layout::{layout_slots, Orientation};
use crate::bar_modules::{
    build_module, BarModule, BarPalette, EdgeInfo, ModuleAction, ModuleContext, ModuleEvent, TextAlign, TextMetrics, WallTime,
};
use crate::bar_popup::{layout_menu, menu_scene, tooltip_scene, PopupColors, PopupLayer, TOOLTIP_DELAY};
use crate::bar_scene::{AnimHint, BarScene, Drawn, FontStyle, ItemKind, LocalRect, Rgba, SceneTween, opaque};
use crate::config::{BarModuleConfigs, BarModuleLists, BarOutputConfig, BarSlots, BarStyle};
use crate::model::geometry::Rect;
use crate::model::grid::Monitor;
use crate::model::traits::CountWindows;
use crate::state::{RubixState, Transition};
use crate::theme::{abs10k_to_display_srgb, Theme};

/// The pill sits under everything else a module draws.
const KEY_PILL: u64 = u64::MAX;

/// The module index the edge glows are drawn under.
pub(crate) const EDGE_GLOW_MODULE: usize = usize::MAX;

const GLOW_STRIP: f32 = 3.0;
const GLOW_SOFTNESS: f32 = 1.5;
const GLOW_GHOST: u64 = 1 << 62;
const GLOW_SIDE_KEY: u64 = 1 << 40;

/// Shortest timer the scheduler arms, so a module that keeps reporting a
/// deadline in the past cannot spin the render loop.
const MIN_WAKE: Duration = Duration::from_millis(1);

const FALLBACK_TEXT: Rgba = [0.9, 0.9, 0.92, 1.0];
const FALLBACK_ACCENT: Rgba = [0.55, 0.7, 1.0, 1.0];
const FALLBACK_MUTED: Rgba = [0.6, 0.6, 0.65, 1.0];
const FALLBACK_GLOW: Rgba = [1.0, 0.49, 0.27, 1.0];
const FALLBACK_SURFACE: Rgba = [0.12, 0.12, 0.14, 1.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Start,
    Center,
    End,
}

struct PlacedModule {
    side: EdgeSide,
    slot: Slot,
    module: Box<dyn BarModule>,
    next_tick: Option<Instant>,
    tween: SceneTween,
    /// The custom-command feed version this module last ticked at.
    custom_version: u64,
    /// Where the module's own coordinates start on the output, and its edge,
    /// as of the last layout: what pointer events are translated with.
    origin: (f32, f32),
    edge: Option<EdgeInfo>,
    /// `size`/`min_size`/`max_size` applied to the module's request.
    length: crate::config::ModuleLength,
}

/// Everything that decides which modules exist. A change rebuilds them.
#[derive(Clone, PartialEq)]
struct Setup {
    lists: BarModuleLists,
    configs: BarModuleConfigs,
    edges: CapEdges,
}

/// Everything that decides where modules go and what color they are.
#[derive(Clone, PartialEq)]
struct LayoutKey {
    size: (i32, i32),
    style: BarStyle,
    palette: BarPalette,
}

/// Everything that decides what the edge glows look like. A change rebuilds them.
#[derive(Clone, PartialEq)]
struct GlowKey {
    lines: Vec<(u32, Rect)>,
    left: bool,
    right: bool,
    size: (i32, i32),
    edges: CapEdges,
    inner_radius: u32,
    outer_gap: u32,
    length: f32,
    bounds_x: u32,
    on: bool,
    nits: Option<f32>,
    accent: Rgba,
    white: f32,
    bounds_width: u32,
}

#[derive(Default)]
struct OutputBar {
    /// Which of top, bottom, left, right carry an edge glow, so the matching
    /// outer-gap lines stay hidden.
    glow_active: [bool; 4],
    glow: SceneTween,
    glow_key: Option<GlowKey>,
    grid_sig: Option<u64>,
    setup: Option<Setup>,
    layout_key: Option<LayoutKey>,
    modules: Vec<PlacedModule>,
    /// The deadline of the timer already pending for this output, if any.
    armed: Option<Instant>,
    tooltip_tween: SceneTween,
    menu_tween: SceneTween,
    map_tween: SceneTween,
    /// The map's hover tooltip, drawn above the map.
    map_tip_tween: SceneTween,
    /// The learn overlay, drawn above everything else.
    learn_tween: SceneTween,
}

#[derive(Default)]
pub(crate) struct BarRuntime {
    outputs: HashMap<String, OutputBar>,
    pub(crate) popup: PopupLayer,
}

/// What one output's step reads.
pub(crate) struct OutputInputs<'a> {
    pub name: &'a str,
    pub size: (i32, i32),
    pub cfg: &'a BarOutputConfig,
    pub module_configs: &'a BarModuleConfigs,
    pub learn: &'a crate::config::LearnConfig,
    pub palette: BarPalette,
    pub grid: Option<&'a Monitor>,
    pub text: &'a dyn TextMetrics,
    pub custom: &'a crate::bar_custom::CustomFeeds,
    pub default_duration: Duration,
    pub now: Instant,
    pub wall: WallTime,
    /// The navigation transition that just changed the grid, if any.
    pub transition: Option<Transition>,
    pub inner_radius: u32,
    pub outer_gap: u32,
    /// Whether the offscreen indicators are shown at all right now.
    pub indicators_visible: bool,
    /// The window area, for the width a rotation wraps through.
    pub bounds: Option<Rect>,
    /// `IndicatorKey::line_code` -> rect of each column line, from the last layout.
    pub lines: Option<&'a HashMap<u32, Rect>>,
    /// The grid and window identities, while the map is open on this output.
    pub map: Option<&'a crate::bar_map::MapInputs>,
    /// (app id, title) of every window on the grid, for module tooltips.
    pub windows: &'a HashMap<u32, (Option<String>, Option<String>)>,
    /// Every window that sits in a stacked group.
    pub stacked: &'a std::collections::HashSet<u32>,
}

/// The earliest of several optional deadlines.
pub(crate) fn earliest_tick(ticks: impl IntoIterator<Item = Option<Instant>>) -> Option<Instant> {
    ticks.into_iter().flatten().min()
}

/// How long to arm a timer for, if one is needed. `armed` is the deadline of
/// the timer already pending: a timer that has come due is forgotten, and one
/// pending at or before `earliest` already covers it, so renders that happen
/// for other reasons never pile up timers.
pub(crate) fn wake_delay(armed: &mut Option<Instant>, earliest: Option<Instant>, now: Instant) -> Option<Duration> {
    if armed.is_some_and(|a| a <= now) {
        *armed = None;
    }
    let earliest = earliest?;
    if armed.is_some_and(|a| a <= earliest) {
        return None;
    }
    *armed = Some(earliest);
    Some(earliest.saturating_duration_since(now).max(MIN_WAKE))
}

/// Theme colors with built-in fallbacks, overridden by the config's knobs.
pub(crate) fn bar_palette(theme: Option<&Theme>, style: &BarStyle, sdr_white_nits: f32) -> BarPalette {
    let themed = |pick: fn(&Theme) -> [f32; 3], fallback: Rgba| -> Rgba {
        theme.map_or(fallback, |t| {
            opaque(abs10k_to_display_srgb(pick(t), sdr_white_nits))
        })
    };
    let over = |c: Option<smithay::backend::renderer::Color32F>, base: Rgba| c.map_or(base, |c| [c.r(), c.g(), c.b(), c.a()]);
    BarPalette {
        text: over(style.text_color, themed(|t| t.foreground.abs10k, FALLBACK_TEXT)),
        accent: over(style.accent, themed(|t| t.accent.abs10k, FALLBACK_ACCENT)),
        muted: themed(|t| t.muted.abs10k, FALLBACK_MUTED),
        glow: themed(|t| t.glow.abs10k, FALLBACK_GLOW),
        white_nits: sdr_white_nits,
    }
}

struct RendererMetrics<'a>(&'a std::cell::RefCell<crate::text::TextRenderer>);

impl TextMetrics for RendererMetrics<'_> {
    fn measure(&self, text: &str, font: &FontStyle) -> (f32, f32) {
        self.0.borrow_mut().measure(text, font.family.as_deref(), font.size)
    }
}

impl BarRuntime {
    /// Advance every output's modules to now. True while any tween runs.
    pub(crate) fn step_all(&mut self, state: &RubixState, transition: Option<Transition>) -> bool {
        if !state.config.bar.enabled {
            self.outputs.clear();
            self.popup.hover = None;
            self.popup.menu = None;
            self.popup.map = None;
            self.popup.learn = None;
            return false;
        }
        self.popup.surface = state.theme().map_or(FALLBACK_SURFACE, |t| {
            opaque(abs10k_to_display_srgb(t.surface.abs10k, state.config.theme.sdr_white_nits))
        });
        let now = Instant::now();
        let wall = WallTime::now();
        let metrics = RendererMetrics(&state.text);
        let mut live = false;
        let mut stepped = 0;
        for output in state.space.outputs() {
            let Some(geo) = state.space.output_geometry(output) else { continue };
            let name = output.name();
            let cfg = state.config.bar.for_output(&name);
            let grid = output
                .user_data()
                .get::<crate::state::MonitorId>()
                .and_then(|m| state.workspace.monitor(m.0));
            let monitor_id = output.user_data().get::<crate::state::MonitorId>().map(|m| m.0);
            let inner_radius = cfg.inner_radius.unwrap_or(
                state.config.decoration.corner_radius.saturating_add(state.config.outer_gap),
            );
            let map_inputs = self
                .popup
                .map
                .as_ref()
                .filter(|m| m.output == name)
                .map(|m| crate::bar_map::collect_inputs(state, &name, grid, !m.query.is_empty()));
            let stacked: std::collections::HashSet<u32> = state.stacked.iter().flatten().copied().collect();
            // Window identities lock every toplevel; only a hover tooltip reads them.
            let hovered = self.popup.hover.as_ref().is_some_and(|h| h.output == name);
            let identities: HashMap<u32, (Option<String>, Option<String>)> = grid
                .filter(|_| hovered)
                .map(|m| {
                    m.columns().iter().flat_map(|c| c.groups().iter().flat_map(|g| g.window_ids())).map(|id| (id, state.window_identity(id))).collect()
                })
                .unwrap_or_default();
            let inputs = OutputInputs {
                windows: &identities,
                stacked: &stacked,
                map: map_inputs.as_ref(),
                transition,
                inner_radius,
                outer_gap: state.config.outer_gap,
                indicators_visible: state.config.indicators.enabled && state.maximized.window().is_none(),
                bounds: monitor_id.and_then(|m| state.output_bounds_for(m)),
                lines: monitor_id.and_then(|m| state.line_laid_for(m)),
                name: &name,
                size: (geo.size.w, geo.size.h),
                cfg,
                module_configs: &state.config.bar.module_configs,
                learn: &state.config.learn,
                palette: bar_palette(state.theme(), &cfg.style, state.config.theme.sdr_white_nits),
                grid,
                text: &metrics,
                custom: &state.bar_custom.feeds,
                default_duration: state.config.animation_duration,
                now,
                wall,
            };
            live |= self.step_output(&inputs);
            stepped += 1;
        }
        if self.outputs.len() != stepped {
            let names: Vec<String> = state.space.outputs().filter(|o| state.space.output_geometry(o).is_some()).map(|o| o.name()).collect();
            self.outputs.retain(|name, _| names.contains(name));
        }
        live
    }

    fn step_output(&mut self, inp: &OutputInputs) -> bool {
        let bar = self.outputs.entry(inp.name.to_owned()).or_default();
        let font = FontStyle { family: inp.cfg.style.font.clone(), size: inp.cfg.style.font_size };
        let ctx = ModuleContext {
            now: inp.now,
            wall: &inp.wall,
            output: inp.name,
            palette: inp.palette,
            font: &font,
            grid: inp.grid,
            transition: inp.transition,
            anim_duration: inp.default_duration,
            text: inp.text,
            custom: inp.custom,
            spacing: inp.cfg.style.spacing,
            windows: inp.windows,
            stacked: inp.stacked,
        };
        let mut dirty = false;

        let setup = Setup { lists: inp.cfg.modules.clone(), configs: inp.module_configs.clone(), edges: inp.cfg.edges() };
        if bar.setup.as_ref() != Some(&setup) {
            bar.modules = build_modules(&setup, &ctx);
            bar.setup = Some(setup);
            self.popup.hover = None;
            dirty = true;
        }

        if bar.modules.iter().any(|m| m.module.wants_grid()) {
            let sig = grid_signature(inp.grid);
            if bar.grid_sig != Some(sig) {
                bar.grid_sig = Some(sig);
                for placed in bar.modules.iter_mut().filter(|m| m.module.wants_grid()) {
                    placed.module.tick(&ctx);
                    placed.next_tick = placed.module.next_tick(&ctx);
                }
                dirty = true;
            }
        }

        for placed in &mut bar.modules {
            let feed = feed_version(&*placed.module, &ctx).or_else(|| placed.module.uses_audio().then(crate::bar_audio::version))
                .or_else(|| placed.module.uses_status().then(crate::bar_status::version));
            if let Some(version) = feed.filter(|v| *v != placed.custom_version) {
                placed.custom_version = version;
                placed.module.tick(&ctx);
                placed.next_tick = placed.module.next_tick(&ctx);
                dirty = true;
            }
            if placed.next_tick.is_some_and(|t| t <= inp.now) {
                placed.module.tick(&ctx);
                placed.next_tick = placed.module.next_tick(&ctx);
                dirty = true;
            }
        }

        let key = LayoutKey { size: inp.size, style: inp.cfg.style.clone(), palette: inp.palette };
        if bar.layout_key.as_ref() != Some(&key) {
            bar.layout_key = Some(key);
            dirty = true;
        }

        if dirty {
            relayout(bar, inp, &ctx);
        }

        update_edge_glow(bar, inp);
        update_popups(bar, &mut self.popup, inp, &ctx, &font);
        update_map(bar, &mut self.popup, inp, &font);
        update_learn(bar, &self.popup, inp, &font);

        let mut live = bar.glow.step(inp.now);
        live |= bar.tooltip_tween.step(inp.now);
        live |= bar.menu_tween.step(inp.now);
        live |= bar.map_tween.step(inp.now);
        live |= bar.map_tip_tween.step(inp.now);
        live |= bar.learn_tween.step(inp.now);
        for placed in &mut bar.modules {
            live |= placed.tween.step(inp.now);
        }
        live
    }

    /// Which of top, bottom, left, right draw their offscreen indicators as an
    /// edge glow; the matching outer-gap lines are not drawn.
    pub(crate) fn edge_glow_active(&self, output: &str) -> [bool; 4] {
        self.outputs.get(output).map_or([false; 4], |bar| bar.glow_active)
    }

    /// The draw list for `output`: each module's index with its drawn items,
    /// back to front within a module.
    pub(crate) fn drawn(&self, output: &str) -> impl Iterator<Item = (usize, &[Drawn])> {
        self.outputs.get(output).into_iter().flat_map(|bar| {
            // The edge glows sit behind the modules, under the reserved index.
            std::iter::once((EDGE_GLOW_MODULE, bar.glow.drawn()))
                .filter(|(_, d)| !d.is_empty())
                .chain(bar.modules.iter().enumerate().map(|(i, m)| (i, m.tween.drawn())))
        })
    }

    /// The tooltip and menu draw lists for `output`, tooltip first so the menu sits above it.
    pub(crate) fn popup_drawn(&self, output: &str) -> impl Iterator<Item = (usize, &[Drawn])> {
        self.outputs.get(output).into_iter().flat_map(|bar| {
            [(0, bar.tooltip_tween.drawn()), (1, bar.menu_tween.drawn()), (2, bar.map_tween.drawn()), (3, bar.map_tip_tween.drawn()), (4, bar.learn_tween.drawn())]
                .into_iter()
                .filter(|(_, d)| !d.is_empty())
        })
    }

    /// The module under `pos` (output-local logical px) on `output`, if any.
    /// Deliver `event` to it, giving the event's module-local position from
    /// `make`, and mark the output's bar dirty so the module updates at once.
    /// `None` when no module is there, so the click is not the bar's.
    pub(crate) fn dispatch(
        &mut self,
        output: &str,
        pos: (f64, f64),
        make: impl FnOnce(f32, f32) -> ModuleEvent,
    ) -> Option<Option<ModuleAction>> {
        let bar = self.outputs.get_mut(output)?;
        let (px, py) = (pos.0 as f32, pos.1 as f32);
        let placed = bar.modules.iter_mut().find(|m| {
            m.tween.clip.is_some_and(|c| px >= c.x && px < c.x + c.w && py >= c.y && py < c.y + c.h)
        })?;
        let edge = placed.edge?;
        let action = placed.module.event(&make(px - placed.origin.0, py - placed.origin.1), &edge);
        bar.layout_key = None;
        Some(action)
    }

    /// Whether any module of `output` lies under `pos` (output-local logical px).
    pub(crate) fn module_at(&self, output: &str, pos: (f64, f64)) -> bool {
        self.module_index_at(output, pos).is_some()
    }

    /// Whether any output has a module with a hit rect, so a hover can land at all.
    pub(crate) fn has_hit_rects(&self) -> bool {
        self.outputs.values().any(|b| b.modules.iter().any(|m| m.tween.clip.is_some()))
    }

    fn module_index_at(&self, output: &str, pos: (f64, f64)) -> Option<usize> {
        let (px, py) = (pos.0 as f32, pos.1 as f32);
        self.outputs.get(output)?.modules.iter().position(|m| {
            m.tween.clip.is_some_and(|c| px >= c.x && px < c.x + c.w && py >= c.y && py < c.y + c.h)
        })
    }

    /// The hit rect and bar edge of the first minimap on `output`: what the map view grows out of.
    pub(crate) fn minimap_anchor(&self, output: &str) -> Option<(LocalRect, EdgeSide)> {
        self.outputs.get(output)?.modules.iter().find(|m| m.module.minimap_config().is_some()).and_then(|m| Some((m.tween.clip?, m.side)))
    }

    /// The hit rect and bar edge of the module under `pos`: what a popup anchors to.
    pub(crate) fn module_anchor(&self, output: &str, pos: (f64, f64)) -> Option<(LocalRect, EdgeSide)> {
        let placed = &self.outputs.get(output)?.modules[self.module_index_at(output, pos)?];
        Some((placed.tween.clip?, placed.side))
    }

    /// The pointer moved to `pos` (output-local; `None` off every output). Tracks the module it
    /// rests on for the tooltip and tells the module. True when the tooltip may need a redraw.
    pub(crate) fn hover(&mut self, output: Option<&str>, pos: (f64, f64), now: Instant) -> bool {
        let index = output.and_then(|o| self.module_index_at(o, pos));
        let (Some(output), Some(index)) = (output, index) else {
            return self.popup.hover.take().is_some();
        };
        let same = self.popup.hover.as_ref().is_some_and(|h| h.output == output && h.module == index);
        if !same {
            self.popup.hover = Some(crate::bar_popup::Hover {
                output: output.to_owned(),
                module: index,
                since: now,
                elapsed: false,
                dismissed: false,
            });
        }
        if let Some(placed) = self.outputs.get_mut(output).map(|b| &mut b.modules[index]) {
            if let Some(edge) = placed.edge {
                let hover = ModuleEvent::Hover { x: pos.0 as f32 - placed.origin.0, y: pos.1 as f32 - placed.origin.1 };
                placed.module.event(&hover, &edge);
            }
        }
        !same || self.popup.hover.as_ref().is_some_and(|h| h.elapsed && !h.dismissed)
    }

    /// How long until `output` next needs a render for its modules' sake, if a
    /// timer is not already pending for it. See `wake_delay`.
    pub(crate) fn wake_delay(&mut self, output: &str, now: Instant) -> Option<Duration> {
        let hover_due = self
            .popup
            .hover
            .as_ref()
            .filter(|h| h.output == output && !h.elapsed)
            .map(|h| h.since + TOOLTIP_DELAY)
            .or_else(|| self.popup.menu.as_ref().filter(|m| m.output == output).and_then(|m| m.stack.rest_due()))
            .or_else(|| {
                let map = self.popup.map.as_ref().filter(|m| m.output == output)?;
                let notice = map.notice.as_ref().map(|(_, _, at)| *at + crate::bar_map::NOTICE_FOR);
                map.tip.as_ref().zip(map.hover).map(|(_, (_, since))| since + TOOLTIP_DELAY).or(notice).filter(|due| *due > now)
            });
        let bar = self.outputs.get_mut(output)?;
        let earliest = earliest_tick(bar.modules.iter().map(|m| m.next_tick).chain([hover_due]));
        // `schedule_render` keeps one render timer per output and may have dropped or replaced the
        // one this armed, so only a render that is running right now proves nothing is lost: forget
        // the old deadline and re-request every time.
        bar.armed = None;
        wake_delay(&mut bar.armed, earliest, now)
    }
}

/// A cheap fingerprint of everything the grid draws: the minimap rebuilds when
/// it changes, which covers every window open/close/move, focus, rotate, scroll
/// and zoom.
pub(crate) fn grid_signature(grid: Option<&Monitor>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(m) = grid {
        let band = m.band();
        (m.id, band.start, band.end, m.active_column()).hash(&mut h);
        for c in m.columns() {
            (c.id(), c.active_row(), c.groups().len()).hash(&mut h);
            for g in c.groups() {
                g.count_windows().hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Rebuilds the edge glows when anything that shapes them changed. Every glow is
/// a tapered lens that never reaches a corner: side glows are centered on the
/// screen side, row glows on each column that has groups above or below its
/// active one, keyed like the indicator lines so a rotate slides (and wraps) them the same way.
fn update_edge_glow(bar: &mut OutputBar, inp: &OutputInputs) {
    let (width, height) = inp.size;
    let edges = inp.cfg.edges();
    let on = inp.cfg.edge_glow && inp.indicators_visible;
    if !on && bar.glow_key.as_ref().is_some_and(|k| !k.on) {
        return;
    }
    let (left, right) = inp.grid.map_or((false, false), |m| {
        let band = m.band();
        (band.start > 0, band.end < m.columns().len())
    });
    let mut lines: Vec<(u32, Rect)> = inp.lines.map(|l| l.iter().map(|(c, r)| (*c, *r)).collect()).unwrap_or_default();
    lines.sort_by_key(|(c, _)| *c);
    let key = GlowKey {
        lines,
        left,
        right,
        size: inp.size,
        edges,
        inner_radius: inp.inner_radius,
        outer_gap: inp.outer_gap,
        length: inp.cfg.edge_glow_length,
        bounds_x: inp.bounds.map_or(0, |b| b.x),
        on,
        nits: inp.cfg.edge_glow_nits,
        accent: inp.palette.accent,
        white: inp.palette.white_nits,
        bounds_width: inp.bounds.map_or(0, |b| b.width),
    };
    if bar.glow_key.as_ref() == Some(&key) {
        return;
    }
    bar.glow_active = [on; 4];
    let mut scene = BarScene::default();
    let nits = inp.cfg.edge_glow_nits;
    let color = inp.palette.accent;
    let length = inp.cfg.edge_glow_length;
    let gap = inp.outer_gap as f32;
    let (bx, bw) = inp.bounds.map_or((0.0, width as f32), |b| (b.x as f32, b.width as f32));
    let thick = |side: EdgeSide| edges.get(side).thickness as f32;
    let mode = |side: EdgeSide| edges.get(side).mode;
    let kind = ItemKind::Glow { radii: [GLOW_STRIP / 2.0; 4], color, softness: GLOW_SOFTNESS, taper: 1.0, nits };
    if on {
        let prev_lines = bar.glow_key.as_ref().map(|k| k.lines.clone()).unwrap_or_default();
        let rotate = inp.transition.and_then(|t| match t {
            Transition::Rotate { right } => Some(right),
            _ => None,
        });
        let side_len = height as f32 * length;
        for (side, covered) in [(EdgeSide::Left, left), (EdgeSide::Right, right)] {
            if !covered {
                continue;
            }
            let x = match (side, mode(side) == BarEdgeMode::Full) {
                (EdgeSide::Left, true) => thick(side) - GLOW_STRIP - 1.0,
                (EdgeSide::Left, false) => bx + gap / 2.0 - GLOW_STRIP / 2.0,
                (_, true) => width as f32 - thick(side) + 1.0,
                (_, false) => bx + bw - gap / 2.0 - GLOW_STRIP / 2.0,
            };
            let rect = LocalRect::new(x, (height as f32 - side_len) / 2.0, GLOW_STRIP, side_len);
            let slot = if side == EdgeSide::Left { 2 } else { 3 };
            scene.push(GLOW_SIDE_KEY + slot, rect, kind.clone());
        }
        for (code, line) in &key.lines {
            let is_bottom = code & 1 == 1;
            let edge = if is_bottom { EdgeSide::Bottom } else { EdgeSide::Top };
            let y = match (is_bottom, mode(edge)) {
                (false, BarEdgeMode::Full) => thick(edge) - GLOW_STRIP - 1.0,
                (false, BarEdgeMode::Corner) => 1.0,
                (true, BarEdgeMode::Full) => height as f32 - thick(edge) + 1.0,
                (true, BarEdgeMode::Corner) => height as f32 - GLOW_STRIP - 1.0,
                _ => line.y as f32 + line.height as f32 / 2.0 - GLOW_STRIP / 2.0,
            };
            let span = line.width as f32;
            let len = span * length;
            let x0 = line.x as f32 + (span - len) / 2.0;
            let item_key = *code as u64;
            let mut hint = AnimHint::default();
            let before = prev_lines.iter().find(|(pc, _)| pc == code);
            if let (Some(right), Some((_, p)), Some(b)) = (rotate, before, inp.bounds) {
                if let Some(delta) = crate::bar_minimap::wrap_delta(p.x as f32, line.x as f32, right, b.width as f32) {
                    hint.from_rect = Some(LocalRect::new(x0 - delta, y, len, GLOW_STRIP));
                    hint.from_alpha = Some(0.0);
                    let from = LocalRect::new(p.x as f32 + (p.width as f32 * (1.0 - length)) / 2.0, y, p.width as f32 * length, GLOW_STRIP);
                    scene.push_hinted(
                        item_key | GLOW_GHOST,
                        LocalRect::new(from.x + delta, y, from.w, GLOW_STRIP),
                        kind.clone(),
                        AnimHint { from_rect: Some(from), from_alpha: Some(1.0), to_alpha: Some(0.0), ..AnimHint::default() },
                    );
                }
            }
            scene.push_hinted(item_key, LocalRect::new(x0, y, len, GLOW_STRIP), kind.clone(), hint);
        }
    }
    bar.glow.white_nits = inp.palette.white_nits;
    bar.glow.apply(inp.now, &scene, inp.default_duration);
    bar.glow_key = Some(key);
}

fn popup_colors(surface: Rgba, inp: &OutputInputs, font: &FontStyle) -> PopupColors {
    PopupColors {
        surface,
        border: inp.palette.muted,
        text: inp.palette.text,
        muted: inp.palette.muted,
        accent: inp.palette.accent,
        font: font.clone(),
    }
}

/// Rebuild the tooltip and menu scenes for this output and feed them to their tweens. A popup
/// that is gone gets an empty scene, which fades its items out.
fn update_popups(bar: &mut OutputBar, popup: &mut PopupLayer, inp: &OutputInputs, ctx: &ModuleContext, font: &FontStyle) {
    let measure = |t: &str| inp.text.measure(t, font);
    let out = (inp.size.0 as f32, inp.size.1 as f32);
    let mut tooltip = BarScene::default();
    let mut menu_scene_out = BarScene::default();
    if let Some(menu) = popup.menu.as_mut() {
        if menu.output == inp.name {
            let colors = popup_colors(popup.surface, inp, font);
            menu.stack.open_rested(inp.now);
            let built = crate::bar_dbusmenu::guarded("laying out a menu", || {
                let layout = layout_menu(&menu.stack, menu.anchor, menu.side, out, &measure);
                (menu_scene(&layout, &menu.stack, &colors, &measure), layout)
            });
            match built {
                Some((scene, layout)) => {
                    menu_scene_out = scene;
                    menu.layout = Some(layout);
                }
                // The grabs see the missing menu on the next event and let go.
                None => popup.menu = None,
            }
        }
    } else if let Some(hover) = popup.hover.as_mut().filter(|h| h.output == inp.name) {
        if inp.now >= hover.since + TOOLTIP_DELAY {
            hover.elapsed = true;
        }
        if hover.elapsed && !hover.dismissed {
            if let Some(placed) = bar.modules.get(hover.module) {
                let body = placed.edge.and_then(|edge| placed.module.tooltip(ctx, &edge)).filter(|t| !t.is_empty());
                if let (Some(body), Some(anchor)) = (body, placed.tween.clip) {
                    let colors = popup_colors(popup.surface, inp, font);
                    tooltip = tooltip_scene(&body, anchor, placed.side, out, &colors, &measure);
                }
            }
        }
    }
    bar.tooltip_tween.white_nits = inp.palette.white_nits;
    bar.tooltip_tween.apply(inp.now, &tooltip, inp.default_duration);
    bar.menu_tween.white_nits = inp.palette.white_nits;
    bar.menu_tween.apply(inp.now, &menu_scene_out, inp.default_duration);
}

/// Rebuilds the learn overlay's scene for this output while it is open; a closed overlay gets an
/// empty scene, which fades it out.
fn update_learn(bar: &mut OutputBar, popup: &PopupLayer, inp: &OutputInputs, font: &FontStyle) {
    let mut scene = BarScene::default();
    if let Some(learn) = popup.learn.as_ref().filter(|l| inp.learn.output == crate::config::LearnOutput::All || l.output == inp.name) {
        let font = FontStyle { family: inp.learn.font.clone().or_else(|| font.family.clone()), size: inp.learn.font_size.unwrap_or(font.size) };
        let colors = crate::learn_scene::resolve_colors(inp.learn, popup.surface, &inp.palette);
        let measure = |t: &str, f: &FontStyle| inp.text.measure(t, f);
        scene = crate::learn_scene::learn_scene(&crate::learn_scene::SceneInputs {
            state: learn,
            cfg: inp.learn,
            colors: &colors,
            font,
            out: (inp.size.0 as f32, inp.size.1 as f32),
            measure: &measure,
        });
    }
    bar.learn_tween.white_nits = inp.palette.white_nits;
    bar.learn_tween.apply(inp.now, &scene, inp.default_duration);
}

/// Rebuilds the map view's scene for this output: open, growing out of the minimap, or folding
/// back into it. It goes away with its minimap, and once a closing map has finished.
fn update_map(bar: &mut OutputBar, popup: &mut PopupLayer, inp: &OutputInputs, font: &FontStyle) {
    let mut scene = BarScene::default();
    let mut tip = BarScene::default();
    if let Some(map) = popup.map.as_mut().filter(|m| m.output == inp.name) {
        let minimap = bar.modules.iter().find_map(|placed| {
            let cfg = placed.module.minimap_config()?;
            Some((cfg, placed.tween.clip?, placed.side, placed.edge?, placed.origin))
        });
        let built = match (minimap, inp.map) {
            (Some((cfg, anchor, side, edge, origin)), Some(inputs)) => {
                let cells: Vec<(u64, LocalRect)> = crate::bar_minimap::cell_rects(inp.grid, cfg, &edge)
                    .into_iter()
                    .map(|(key, r)| (key, LocalRect::new(r.x + origin.0, r.y + origin.1, r.w, r.h)))
                    .collect();
                let colors = popup_colors(popup.surface, inp, font);
                let stepped = crate::bar_map::step_map(
                    map,
                    &crate::bar_map::StepInputs {
                        inputs,
                        anchor,
                        side,
                        cells: &cells,
                        minimap: cfg,
                        cfg: &inp.cfg.map,
                        menu: &inp.module_configs.menus.minimap,
                        colors: &colors,
                        palette: &inp.palette,
                        text: inp.text,
                        out: (inp.size.0 as f32, inp.size.1 as f32),
                        now: inp.now,
                        duration: inp.default_duration,
                    },
                );
                if let (Some((rect, body)), Some((_, since))) = (map.tip.as_ref(), map.hover) {
                    if inp.now >= since + TOOLTIP_DELAY {
                        let font = font.clone();
                        let measure = |t: &str| inp.text.measure(t, &font);
                        let out = (inp.size.0 as f32, inp.size.1 as f32);
                        tip = tooltip_scene(body, *rect, map.side, out, &colors, &measure);
                    }
                }
                if let Some((rect, text, _)) = map.notice.as_ref() {
                    let font = font.clone();
                    let measure = |t: &str| inp.text.measure(t, &font);
                    let out = (inp.size.0 as f32, inp.size.1 as f32);
                    tip = tooltip_scene(text, *rect, map.side, out, &colors, &measure);
                }
                stepped
            }
            _ => None,
        };
        match built {
            Some(s) => scene = s,
            None => popup.map = None,
        }
    }
    bar.map_tween.white_nits = inp.palette.white_nits;
    bar.map_tween.apply(inp.now, &scene, inp.default_duration);
    bar.map_tip_tween.white_nits = inp.palette.white_nits;
    bar.map_tip_tween.apply(inp.now, &tip, inp.default_duration);
}

fn build_modules(setup: &Setup, ctx: &ModuleContext) -> Vec<PlacedModule> {
    let mut out = Vec::new();
    for side in EdgeSide::ALL {
        if setup.edges.get(side).mode != crate::config::BarEdgeMode::Full {
            continue;
        }
        let slots = setup.lists.for_edge(side);
        for (slot, names) in slots_in_order(slots) {
            for name in names {
                let Some(mut module) = build_module(name, &setup.configs) else { continue };
                module.set_text_align(match slot {
                    Slot::Start => TextAlign::Start,
                    Slot::Center => TextAlign::Center,
                    Slot::End => TextAlign::End,
                });
                module.tick(ctx);
                let next_tick = module.next_tick(ctx);
                let custom_version = feed_version(&*module, ctx).or_else(|| module.uses_audio().then(crate::bar_audio::version)).or_else(|| module.uses_status().then(crate::bar_status::version)).unwrap_or(0);
                out.push(PlacedModule { side, slot, module, next_tick, tween: SceneTween::default(), custom_version, origin: (0.0, 0.0), edge: None, length: setup.configs.lengths.get(name.as_str()).copied().unwrap_or_default() });
            }
        }
    }
    out
}

fn slots_in_order(slots: &BarSlots) -> [(Slot, &Vec<String>); 3] {
    [(Slot::Start, &slots.start), (Slot::Center, &slots.center), (Slot::End, &slots.end)]
}

/// Lay out every edge, ask each module for its scene at its final length, and
/// feed the results (in bar-local coordinates) to the module tweens.
fn relayout(bar: &mut OutputBar, inp: &OutputInputs, ctx: &ModuleContext) {
    let style = &inp.cfg.style;
    let inset = style.padding + style.pill.map_or(0.0, |p| p.padding);
    let edges = inp.cfg.edges();
    for side in EdgeSide::ALL {
        let members: Vec<usize> = (0..bar.modules.len()).filter(|&i| bar.modules[i].side == side).collect();
        if members.is_empty() {
            continue;
        }
        let Some(rect) = edge_rect(side, inp.size.0, inp.size.1, &edges) else {
            for &i in &members {
                bar.modules[i].tween.white_nits = inp.palette.white_nits;
                bar.modules[i].tween.apply(inp.now, &BarScene::default(), inp.default_duration);
            }
            continue;
        };
        let orientation = side.orientation();
        let mut origin = (rect.loc.x as f32, rect.loc.y as f32);
        let (axis_len, mut thickness) = match orientation {
            Orientation::Horizontal => (rect.size.w as f32, rect.size.h as f32),
            Orientation::Vertical => (rect.size.h as f32, rect.size.w as f32),
        };
        // The edge glow runs along the inner side of a Full edge; keep modules
        // out of that lane even while no glow is lit, so nothing shifts when
        // one appears.
        if inp.cfg.edge_glow {
            let lane = (GLOW_STRIP + 2.0).min(thickness);
            thickness -= lane;
            match side {
                EdgeSide::Bottom => origin.1 += lane,
                EdgeSide::Right => origin.0 += lane,
                EdgeSide::Top | EdgeSide::Left => {}
            }
        }
        let edge = EdgeInfo { orientation, thickness };

        let mut sizes: [Vec<f32>; 3] = Default::default();
        let mut slot_members: [Vec<usize>; 3] = Default::default();
        for &i in &members {
            let s = match bar.modules[i].slot {
                Slot::Start => 0,
                Slot::Center => 1,
                Slot::End => 2,
            };
            sizes[s].push(bar.modules[i].length.apply(bar.modules[i].module.size_request(ctx, &edge)) + 2.0 * inset);
            slot_members[s].push(i);
        }
        let layout = layout_slots(axis_len, style.edge_padding, style.spacing, &sizes[0], &sizes[1], &sizes[2]);
        let spans = [&layout.start, &layout.center, &layout.end];
        for (s, indices) in slot_members.iter().enumerate() {
            for (&i, span) in indices.iter().zip(spans[s]) {
                let content = (span.length - 2.0 * inset).max(0.0);
                let mut scene = module_scene(&bar.modules[i], ctx, &edge, content, style);
                let along = span.offset + inset;
                let (dx, dy) = match orientation {
                    Orientation::Horizontal => (origin.0 + along, origin.1),
                    Orientation::Vertical => (origin.0, origin.1 + along),
                };
                scene.translate(dx, dy);
                bar.modules[i].origin = (dx, dy);
                bar.modules[i].edge = Some(edge);
                // The pill is added past the content's clip, so the draw-time
                // clip reaches as far as it does along the strip.
                let pad = style.pill.map_or(0.0, |p| p.padding);
                bar.modules[i].tween.clip = Some(match orientation {
                    Orientation::Horizontal => LocalRect::new(dx - pad, dy, content + 2.0 * pad, edge.thickness),
                    Orientation::Vertical => LocalRect::new(dx, dy - pad, edge.thickness, content + 2.0 * pad),
                });
                bar.modules[i].tween.white_nits = inp.palette.white_nits;
                bar.modules[i].tween.apply(inp.now, &scene, inp.default_duration);
            }
        }
    }
}

/// One module's scene in its own coordinates (origin at the content's top-left),
/// clipped to its allotted room, with the pill underneath when one is configured.
fn module_scene(placed: &PlacedModule, ctx: &ModuleContext, edge: &EdgeInfo, content: f32, style: &BarStyle) -> BarScene {
    let mut scene = placed.module.scene(ctx, edge, content);
    let (w, h) = match edge.orientation {
        Orientation::Horizontal => (content, edge.thickness),
        Orientation::Vertical => (edge.thickness, content),
    };
    scene.clip_to(&LocalRect::new(0.0, 0.0, w, h));
    if let Some(pill) = style.pill {
        let cross = (edge.thickness - 2.0 * style.padding).max(0.0);
        let rect = match edge.orientation {
            Orientation::Horizontal => {
                LocalRect::new(-pill.padding, style.padding, content + 2.0 * pill.padding, cross)
            }
            Orientation::Vertical => {
                LocalRect::new(style.padding, -pill.padding, cross, content + 2.0 * pill.padding)
            }
        };
        let radius = pill.radius.min(rect.w.min(rect.h) / 2.0);
        let color = [pill.color.r(), pill.color.g(), pill.color.b(), pill.color.a()];
        let mut with_pill = BarScene::default();
        with_pill.push(KEY_PILL, rect, ItemKind::Shape { radii: [radius; 4], color, nits: None });
        with_pill.items.extend(scene.items);
        scene = with_pill;
    }
    scene
}

#[cfg(test)]
#[path = "bar_runtime_tests.rs"]
mod tests;

/// The summed feed versions of a module's custom instances (each only grows), or `None` when it has none.
fn feed_version(module: &dyn BarModule, ctx: &ModuleContext) -> Option<u64> {
    let instances = module.custom_instances();
    (!instances.is_empty()).then(|| instances.iter().map(|n| ctx.custom.version(n)).sum())
}

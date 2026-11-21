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
use crate::bar_layout::{layout_slots, Orientation};
use crate::bar_modules::{
    build_module, BarModule, BarPalette, EdgeInfo, ModuleContext, TextMetrics, WallTime,
};
use crate::bar_scene::{BarScene, Drawn, FontStyle, ItemKind, LocalRect, Rgba, SceneTween};
use crate::config::{BarModuleConfigs, BarModuleLists, BarOutputConfig, BarSlots, BarStyle};
use crate::model::grid::Monitor;
use crate::state::RubixState;
use crate::theme::{abs10k_to_display_srgb, Theme};

/// The pill sits under everything else a module draws.
const KEY_PILL: u64 = u64::MAX;

/// Shortest timer the scheduler arms, so a module that keeps reporting a
/// deadline in the past cannot spin the render loop.
const MIN_WAKE: Duration = Duration::from_millis(1);

const FALLBACK_TEXT: Rgba = [0.9, 0.9, 0.92, 1.0];
const FALLBACK_ACCENT: Rgba = [0.55, 0.7, 1.0, 1.0];
const FALLBACK_MUTED: Rgba = [0.6, 0.6, 0.65, 1.0];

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

#[derive(Default)]
struct OutputBar {
    setup: Option<Setup>,
    layout_key: Option<LayoutKey>,
    modules: Vec<PlacedModule>,
    /// The deadline of the timer already pending for this output, if any.
    armed: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct BarRuntime {
    outputs: HashMap<String, OutputBar>,
}

/// What one output's step reads.
pub(crate) struct OutputInputs<'a> {
    pub name: &'a str,
    pub size: (i32, i32),
    pub cfg: &'a BarOutputConfig,
    pub module_configs: &'a BarModuleConfigs,
    pub palette: BarPalette,
    pub grid: Option<&'a Monitor>,
    pub text: &'a dyn TextMetrics,
    pub default_duration: Duration,
    pub now: Instant,
    pub wall: WallTime,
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
            let [r, g, b] = abs10k_to_display_srgb(pick(t), sdr_white_nits);
            [r, g, b, 1.0]
        })
    };
    let over = |c: Option<smithay::backend::renderer::Color32F>, base: Rgba| c.map_or(base, |c| [c.r(), c.g(), c.b(), c.a()]);
    BarPalette {
        text: over(style.text_color, themed(|t| t.foreground.abs10k, FALLBACK_TEXT)),
        accent: over(style.accent, themed(|t| t.accent.abs10k, FALLBACK_ACCENT)),
        muted: themed(|t| t.muted.abs10k, FALLBACK_MUTED),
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
    pub(crate) fn step_all(&mut self, state: &RubixState) -> bool {
        if !state.config.bar.enabled {
            self.outputs.clear();
            return false;
        }
        let now = Instant::now();
        let wall = WallTime::now();
        let metrics = RendererMetrics(&state.text);
        let mut names: Vec<String> = Vec::new();
        let mut live = false;
        for output in state.space.outputs() {
            let Some(geo) = state.space.output_geometry(output) else { continue };
            let name = output.name();
            let cfg = state.config.bar.for_output(&name);
            let grid = output
                .user_data()
                .get::<crate::state::MonitorId>()
                .and_then(|m| state.workspace.monitor(m.0));
            let inputs = OutputInputs {
                name: &name,
                size: (geo.size.w, geo.size.h),
                cfg,
                module_configs: &state.config.bar.module_configs,
                palette: bar_palette(state.theme(), &cfg.style, state.config.theme.sdr_white_nits),
                grid,
                text: &metrics,
                default_duration: state.config.animation_duration,
                now,
                wall,
            };
            live |= self.step_output(&inputs);
            names.push(name);
        }
        self.outputs.retain(|name, _| names.contains(name));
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
            text: inp.text,
        };
        let mut dirty = false;

        let setup = Setup { lists: inp.cfg.modules.clone(), configs: inp.module_configs.clone(), edges: inp.cfg.edges() };
        if bar.setup.as_ref() != Some(&setup) {
            bar.modules = build_modules(&setup, &ctx);
            bar.setup = Some(setup);
            dirty = true;
        }

        for placed in &mut bar.modules {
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

        let mut live = false;
        for placed in &mut bar.modules {
            live |= placed.tween.step(inp.now);
        }
        live
    }

    /// The draw list for `output`: each module's index with its drawn items,
    /// back to front within a module.
    pub(crate) fn drawn(&self, output: &str) -> impl Iterator<Item = (usize, &[Drawn])> {
        self.outputs
            .get(output)
            .into_iter()
            .flat_map(|bar| bar.modules.iter().enumerate().map(|(i, m)| (i, m.tween.drawn())))
    }

    /// How long until `output` next needs a render for its modules' sake, if a
    /// timer is not already pending for it. See `wake_delay`.
    pub(crate) fn wake_delay(&mut self, output: &str, now: Instant) -> Option<Duration> {
        let bar = self.outputs.get_mut(output)?;
        let earliest = earliest_tick(bar.modules.iter().map(|m| m.next_tick));
        wake_delay(&mut bar.armed, earliest, now)
    }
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
                module.tick(ctx);
                let next_tick = module.next_tick(ctx);
                out.push(PlacedModule { side, slot, module, next_tick, tween: SceneTween::default() });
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
        let origin = (rect.loc.x as f32, rect.loc.y as f32);
        let (axis_len, thickness) = match orientation {
            Orientation::Horizontal => (rect.size.w as f32, rect.size.h as f32),
            Orientation::Vertical => (rect.size.h as f32, rect.size.w as f32),
        };
        let edge = EdgeInfo { orientation, thickness };

        let mut sizes: [Vec<f32>; 3] = Default::default();
        let mut slot_members: [Vec<usize>; 3] = Default::default();
        for &i in &members {
            let s = match bar.modules[i].slot {
                Slot::Start => 0,
                Slot::Center => 1,
                Slot::End => 2,
            };
            sizes[s].push(bar.modules[i].module.size_request(ctx, &edge) + 2.0 * inset);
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

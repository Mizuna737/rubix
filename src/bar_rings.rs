//! Concentric progress rings (`[bar.rings.<name>]`): one ring per command, outermost first, each
//! filled clockwise from 12 o'clock to the percentage its command reports, with an optional icon
//! in the middle.

use std::time::Instant;

use crate::bar_custom::{ring_instance, CustomOutput};
use crate::bar_layout::Orientation;
use crate::bar_modules::{
    class_color, expand_icon_path, push_icon, BarModule, ClickButton, Emphasis, EdgeInfo, LevelBarGlow, ModuleAction, ModuleContext,
    ModuleEvent,
};
use crate::bar_scene::{BarScene, ItemKind, LocalRect, Rgba};
use crate::config::BarRingsConfig;

/// Margin between the widget and the bar's edges, logical px.
const MARGIN: f32 = 2.0;
/// Degrees per straight segment of a drawn arc.
const ARC_STEP_DEG: f32 = 5.0;
const KEY_ICON: u64 = 1;
/// Each ring owns this many keys: its track, then one per arc segment.
const KEYS_PER_RING: u64 = 100;
const TRACK_ALPHA: f32 = 0.25;

/// Degrees swept for a percentage; over 100 stays a full circle.
pub(crate) fn sweep_degrees(percent: Option<f32>) -> f32 {
    percent.filter(|p| p.is_finite()).unwrap_or(0.0).clamp(0.0, 100.0) * 3.6
}

/// A point on a circle, `angle_deg` clockwise from 12 o'clock.
pub(crate) fn arc_point(center: (f32, f32), radius: f32, angle_deg: f32) -> (f32, f32) {
    let a = angle_deg.to_radians();
    (center.0 + radius * a.sin(), center.1 - radius * a.cos())
}

/// The `(start, end)` angles of each straight segment approximating a sweep from 12 o'clock.
pub(crate) fn arc_segments(sweep_deg: f32) -> Vec<(f32, f32)> {
    if sweep_deg <= 0.0 {
        return Vec::new();
    }
    let count = (sweep_deg / ARC_STEP_DEG).ceil() as usize;
    (0..count).map(|i| (i as f32 * ARC_STEP_DEG, ((i + 1) as f32 * ARC_STEP_DEG).min(sweep_deg))).collect()
}

pub(crate) struct RingsModule {
    cfg: BarRingsConfig,
    icon: Option<std::path::PathBuf>,
    instances: Vec<String>,
    outputs: Vec<CustomOutput>,
}

impl RingsModule {
    pub(crate) fn new(name: &str, cfg: BarRingsConfig) -> Self {
        let instances = (0..cfg.rings.len()).map(|i| ring_instance(name, i)).collect();
        let outputs = vec![CustomOutput::default(); cfg.rings.len()];
        Self { icon: cfg.icon.as_deref().map(expand_icon_path), cfg, instances, outputs }
    }

    fn diameter(edge: &EdgeInfo) -> f32 {
        (edge.thickness - 2.0 * MARGIN).max(8.0)
    }
}

impl BarModule for RingsModule {
    fn tick(&mut self, ctx: &ModuleContext) {
        for (instance, slot) in self.instances.iter().zip(&mut self.outputs) {
            if let Some(output) = ctx.custom.latest(instance) {
                *slot = output.clone();
            }
        }
    }

    fn custom_instances(&self) -> Vec<String> {
        self.instances.clone()
    }

    fn size_request(&self, _ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        Self::diameter(edge)
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let mut scene = BarScene::default();
        let d = Self::diameter(edge).min(length.max(0.0));
        // Local x/y, not along/across: the module draws in its own coordinates.
        let (along, across) = match edge.orientation {
            Orientation::Horizontal => ((length - d) / 2.0, (edge.thickness - d) / 2.0),
            Orientation::Vertical => ((edge.thickness - d) / 2.0, (length - d) / 2.0),
        };
        let center = (along + d / 2.0, across + d / 2.0);
        let width = self.cfg.ring_width;
        let mut inner_radius = d / 2.0;
        for (i, (ring, output)) in self.cfg.rings.iter().zip(&self.outputs).enumerate() {
            let radius = d / 2.0 - width / 2.0 - i as f32 * (width + self.cfg.ring_gap);
            if radius <= width / 2.0 {
                break;
            }
            inner_radius = radius - width / 2.0;
            let color: Rgba = class_color(&output.classes, &ring.classes)
                .or_else(|| Emphasis::new(ring.emphasis_above, ring.emphasis_color).color_at(output.percentage, ctx))
                .or_else(|| ring.color.map(crate::bar_modules::color32_to_rgba))
                .unwrap_or(ctx.palette.accent);
            let base = 2 + i as u64 * KEYS_PER_RING;
            let mut track = color;
            track[3] *= TRACK_ALPHA;
            scene.push(
                base,
                LocalRect::new(center.0 - radius - width / 2.0, center.1 - radius - width / 2.0, (radius + width / 2.0) * 2.0, (radius + width / 2.0) * 2.0),
                ItemKind::Outline { radii: [radius + width / 2.0; 4], color: track, width, nits: None },
            );
            let sweep = sweep_degrees(output.percentage);
            let nits = LevelBarGlow::new(ring.nits, ring.nits_track).nits_at(sweep / 360.0, ctx.palette.white_nits);
            for (j, (a, b)) in arc_segments(sweep).into_iter().enumerate() {
                if let Some((rect, kind)) = ItemKind::line(arc_point(center, radius, a), arc_point(center, radius, b), width, color, nits) {
                    scene.push(base + 1 + j as u64, rect, kind);
                }
            }
        }
        if let Some(path) = &self.icon {
            let side = (inner_radius * 2.0 * 0.8).max(1.0);
            let rect = LocalRect::new(center.0 - side / 2.0, center.1 - side / 2.0, side, side);
            push_icon(&mut scene, KEY_ICON, rect, path, self.cfg.icon_color, ctx.palette.text);
        }
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        None
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        let lines: Vec<&str> = self.outputs.iter().filter_map(|o| o.tooltip.as_deref()).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        let command = match event {
            ModuleEvent::Hover { .. } => return None,
            ModuleEvent::Click { button: ClickButton::Left, .. } => &self.cfg.on_click,
            ModuleEvent::Click { button: ClickButton::Right, .. } => &self.cfg.on_click_right,
            ModuleEvent::Click { button: ClickButton::Middle, .. } => &self.cfg.on_click_middle,
            ModuleEvent::Scroll { up: true, .. } => &self.cfg.on_scroll_up,
            ModuleEvent::Scroll { up: false, .. } => &self.cfg.on_scroll_down,
        };
        let home = std::env::var("HOME").unwrap_or_default();
        command.as_ref().map(|c| ModuleAction::Spawn(crate::bar_custom::expand_tilde(c, &home)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_clamps_and_ignores_garbage() {
        assert_eq!(sweep_degrees(Some(50.0)), 180.0);
        assert_eq!(sweep_degrees(Some(250.0)), 360.0);
        assert_eq!(sweep_degrees(Some(f32::NAN)), 0.0);
        assert_eq!(sweep_degrees(None), 0.0);
    }

    #[test]
    fn arcs_start_at_twelve_and_run_clockwise() {
        let (x, y) = arc_point((10.0, 10.0), 5.0, 0.0);
        assert!((x - 10.0).abs() < 1e-4 && (y - 5.0).abs() < 1e-4);
        let (x, y) = arc_point((10.0, 10.0), 5.0, 90.0);
        assert!((x - 15.0).abs() < 1e-4 && (y - 10.0).abs() < 1e-4);
    }

    #[test]
    fn segments_cover_the_sweep_exactly() {
        assert!(arc_segments(0.0).is_empty());
        let segs = arc_segments(12.0);
        assert_eq!(segs, vec![(0.0, 5.0), (5.0, 10.0), (10.0, 12.0)]);
        assert_eq!(arc_segments(360.0).len(), 72);
    }
}

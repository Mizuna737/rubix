//! The layer indicator: shows which input layers are active, redrawing the
//! moment a layer toggles. It reads a snapshot the compositor publishes from
//! `layers_apply`, and is re-ticked through the `bar_status` version, so it
//! never polls.

use std::sync::Mutex;
use std::time::Instant;

use crate::bar_layout::Orientation;
use crate::bar_minimap::palette_color;
use crate::bar_modules::{text_item_colored, BarModule, EdgeInfo, ModuleContext};
use crate::bar_scene::BarScene;
use crate::config::BarLayersConfig;

static ACTIVE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Publishes the active layer names to the bar; wakes it only on a change.
pub(crate) fn publish(names: Vec<String>) {
    let Ok(mut active) = ACTIVE.lock() else { return };
    if *active != names {
        *active = names;
        drop(active);
        crate::bar_status::bump();
    }
}

fn snapshot() -> Vec<String> {
    ACTIVE.lock().map(|a| a.clone()).unwrap_or_default()
}

pub(crate) struct LayersModule {
    cfg: BarLayersConfig,
    active: Vec<String>,
}

impl LayersModule {
    pub(crate) fn new(cfg: BarLayersConfig) -> Self {
        Self { cfg, active: Vec::new() }
    }

    /// (label, layer name or None for the empty label), in active order.
    fn parts(&self) -> Vec<(String, Option<&str>)> {
        if self.active.is_empty() {
            return if self.cfg.show_when_empty { vec![(self.cfg.empty_label.clone(), None)] } else { Vec::new() };
        }
        self.active
            .iter()
            .map(|n| (self.cfg.labels.get(n).cloned().unwrap_or_else(|| n.clone()), Some(n.as_str())))
            .collect()
    }

    fn text(&self) -> String {
        self.parts().into_iter().map(|(l, _)| l).collect::<Vec<_>>().join(&self.cfg.separator)
    }
}

impl BarModule for LayersModule {
    fn tick(&mut self, _ctx: &ModuleContext) {
        self.active = snapshot();
    }

    fn uses_status(&self) -> bool {
        true
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        let parts = self.parts();
        if parts.is_empty() {
            return 0.0;
        }
        match edge.orientation {
            Orientation::Horizontal => ctx.text.measure(&self.text(), ctx.font).0,
            Orientation::Vertical => parts.iter().map(|(l, _)| ctx.text.measure(l, ctx.font).1).sum(),
        }
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let mut scene = BarScene::default();
        let parts = self.parts();
        let sep = ctx.text.measure(&self.cfg.separator, ctx.font).0;
        let mut at = 0.0;
        for (i, (label, layer)) in parts.into_iter().enumerate() {
            let size = ctx.text.measure(&label, ctx.font);
            let color = layer
                .and_then(|n| self.cfg.colors.get(n))
                .map_or(ctx.palette.text, |c| palette_color(*c, &ctx.palette));
            let key = 1 + i as u64;
            match edge.orientation {
                Orientation::Horizontal => {
                    text_item_colored(&mut scene, key, at, (edge.thickness - size.1) / 2.0, size, label, ctx, color);
                    at += size.0 + sep;
                }
                Orientation::Vertical => {
                    text_item_colored(&mut scene, key, (edge.thickness - size.0) / 2.0, at.min(length), size, label, ctx, color);
                    at += size.1;
                }
            }
        }
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        None
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        (!self.active.is_empty()).then(|| format!("Layers: {}", self.active.join(", ")))
    }
}

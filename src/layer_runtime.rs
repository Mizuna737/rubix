//! Glue between the layer state (`layers.rs`) and the compositor: matching the
//! focused window, applying changes to the live bindings, and telling IPC.

use crate::config::WindowFacts;
use crate::layers::{LayerInfo, LayerOp};
use crate::state::RubixState;

impl RubixState {
    fn layer_infos(&self) -> Vec<LayerInfo> {
        self.config
            .bindings
            .layers()
            .iter()
            .map(|l| LayerInfo { name: l.name.clone(), priority: l.priority })
            .collect()
    }

    /// Whether each layer's `when` matches the focused window right now. A layer
    /// with no `when`, or no focused window, is off.
    fn layers_auto(&self) -> Vec<bool> {
        let layers = self.config.bindings.layers();
        let Some(id) = self.focused_window_id() else {
            return vec![false; layers.len()];
        };
        let (app_id, title) = self.window_identity(id);
        let facts = WindowFacts {
            app_id: app_id.as_deref(),
            title: title.as_deref(),
            effects_locked: self.effects_locked_windows.contains(&id),
            fullscreen: self.fullscreen_windows.contains(&id),
        };
        layers.iter().map(|l| l.when.iter().any(|m| m.matches(&facts))).collect()
    }

    /// Re-evaluate the automatic conditions and bring the live bindings in line
    /// with the layer state. `force` applies the state even when the active set
    /// did not change (a freshly swapped config starts with none active).
    pub(crate) fn layers_sync(&mut self, force: bool) {
        if self.config.bindings.layers().is_empty() {
            self.layer_state = Default::default();
            return;
        }
        let infos = self.layer_infos();
        let auto = self.layers_auto();
        self.layer_state.set_auto(&infos, &auto);
        self.layers_apply(&infos, force);
    }

    fn layers_apply(&mut self, infos: &[LayerInfo], force: bool) {
        let active = self.layer_state.active(infos);
        if !force && active == self.config.bindings.active_layers() {
            return;
        }
        // In-flight gestures describe bindings about to be replaced: drop them
        // without firing, release held virtual modifiers, as on a config reload.
        self.gesture_reset();
        self.config.bindings.set_active_layers(active);
        self.analog.reset_points();
        self.ipc_dirty = true;
        let layers = self.active_layer_names();
        self.pending_ipc_events.push(crate::ipc::IpcEvent::LayersChanged { layers });
        tracing::info!("active layers: [{}]", self.active_layer_names().join(", "));
    }

    pub(crate) fn active_layer_names(&self) -> Vec<String> {
        let bindings = &self.config.bindings;
        bindings.active_layers().iter().map(|&i| bindings.layers()[i].name.clone()).collect()
    }

    /// `ToggleLayer`/`EnableLayer`/`DisableLayer`.
    pub(crate) fn layer_manual(&mut self, op: LayerOp, name: &str) {
        let infos = self.layer_infos();
        if self.layer_state.apply_manual(&infos, op, name).is_err() {
            tracing::warn!("{op:?} names no layer '{name}'; ignoring it");
            return;
        }
        self.layers_apply(&infos, false);
    }

    pub(crate) fn layer_views(&self) -> Vec<crate::ipc::LayerView> {
        let bindings = &self.config.bindings;
        bindings
            .layers()
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let (automatic, manual) = self.layer_state.status(&l.name);
                crate::ipc::LayerView {
                    name: l.name.clone(),
                    priority: l.priority,
                    passthrough: l.passthrough,
                    active: bindings.active_layers().contains(&i),
                    automatic,
                    manual,
                }
            })
            .collect()
    }
}

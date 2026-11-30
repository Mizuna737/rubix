//! Layer activation state: which layers are on, and in what precedence order.
//!
//! A layer (see `input_bindings::Layer`) is on when its automatic condition
//! holds (its `when` matchers against the focused window), unless a manual
//! `ToggleLayer`/`EnableLayer`/`DisableLayer` overrides that. A manual override
//! lasts until the layer's automatic condition next changes, then the automatic
//! result takes over again. A layer with no `when` never changes automatically,
//! so its manual state sticks until toggled again (or the config removes it).
//!
//! Precedence among active layers, highest first: `priority` (bigger wins),
//! then the most recently activated, then name. Pure state, no compositor types.

use std::collections::HashMap;

/// What the state needs to know about a defined layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerInfo {
    pub name: String,
    pub priority: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerOp {
    Toggle,
    Enable,
    Disable,
}

#[derive(Default)]
pub struct LayerState {
    auto: HashMap<String, bool>,
    manual: HashMap<String, bool>,
    /// Activation stamp of every layer currently on; larger is more recent.
    since: HashMap<String, u64>,
    stamp: u64,
}

impl LayerState {
    fn effective(&self, name: &str) -> bool {
        self.manual.get(name).or_else(|| self.auto.get(name)).copied().unwrap_or(false)
    }

    /// Stamp layers that just came on, forget ones that went off or no longer exist.
    fn sync_since(&mut self, infos: &[LayerInfo]) {
        let on: Vec<&str> = infos.iter().map(|i| i.name.as_str()).filter(|n| self.effective(n)).collect();
        self.since.retain(|name, _| on.contains(&name.as_str()));
        for name in on {
            if !self.since.contains_key(name) {
                self.stamp += 1;
                self.since.insert(name.to_string(), self.stamp);
            }
        }
    }

    /// Feed fresh automatic results (`auto[i]` belongs to `infos[i]`). A layer
    /// whose automatic result changed loses its manual override. Layers no
    /// longer defined are forgotten. Returns whether the active set changed.
    pub fn set_auto(&mut self, infos: &[LayerInfo], auto: &[bool]) -> bool {
        let before = self.active_names(infos);
        let names: Vec<&str> = infos.iter().map(|i| i.name.as_str()).collect();
        self.auto.retain(|n, _| names.contains(&n.as_str()));
        self.manual.retain(|n, _| names.contains(&n.as_str()));
        for (info, &now) in infos.iter().zip(auto) {
            let previous = self.auto.insert(info.name.clone(), now).unwrap_or(false);
            if previous != now {
                self.manual.remove(&info.name);
            }
        }
        self.sync_since(infos);
        self.active_names(infos) != before
    }

    /// Apply a manual operation. Err when no such layer is defined.
    pub fn apply_manual(&mut self, infos: &[LayerInfo], op: LayerOp, name: &str) -> Result<(), ()> {
        if !infos.iter().any(|i| i.name == name) {
            return Err(());
        }
        let on = match op {
            LayerOp::Toggle => !self.effective(name),
            LayerOp::Enable => true,
            LayerOp::Disable => false,
        };
        self.manual.insert(name.to_string(), on);
        self.sync_since(infos);
        Ok(())
    }

    /// Indices into `infos` of the active layers, highest precedence first.
    pub fn active(&self, infos: &[LayerInfo]) -> Vec<usize> {
        let mut on: Vec<usize> = (0..infos.len()).filter(|&i| self.effective(&infos[i].name)).collect();
        on.sort_by(|&a, &b| {
            let stamp = |i: usize| self.since.get(&infos[i].name).copied().unwrap_or(0);
            infos[b]
                .priority
                .cmp(&infos[a].priority)
                .then_with(|| stamp(b).cmp(&stamp(a)))
                .then_with(|| infos[a].name.cmp(&infos[b].name))
        });
        on
    }

    pub fn active_names(&self, infos: &[LayerInfo]) -> Vec<String> {
        self.active(infos).into_iter().map(|i| infos[i].name.clone()).collect()
    }

    /// `(automatic result, manual override)` for one layer, for IPC.
    pub fn status(&self, name: &str) -> (bool, Option<bool>) {
        (self.auto.get(name).copied().unwrap_or(false), self.manual.get(name).copied())
    }
}

#[cfg(test)]
#[path = "layers_tests.rs"]
mod tests;

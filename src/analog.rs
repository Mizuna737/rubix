//! Analog depth as a gesture source: threshold crossings with hysteresis.
//! Pure logic -- depth samples in, fires out -- so it runs without a
//! compositor. `input.rs` feeds it and dispatches what it fires.
//!
//! Depth is 0..=100 (see [`normalize`]). A key carries any number of actuation
//! points, each its own binding:
//!
//! - `Press@N` fires once when depth rises to N or more. It re-arms only after
//!   depth falls below `N - hysteresis`, so jitter around N cannot repeat it.
//! - `Release@N` fires once when depth falls below N, but only after depth has
//!   risen to `N + hysteresis` (capped at 100) since it last fired.
//!
//! The engine never sees bindings, only the [`Point`]s in force for a key at
//! the moment of each sample, so a layer change simply changes the points.
//! A point that appears while the key is already deep starts in its settled
//! state for the previous depth: it does not fire for a crossing that happened
//! before it existed.

use std::collections::HashMap;

use smallvec::SmallVec;

use crate::gesture::KeyId;

pub const MAX_DEPTH: u8 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Edge {
    Press,
    Release,
}

/// One actuation point in force for a key; `binding` is opaque to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub edge: Edge,
    pub depth: u8,
    pub hysteresis: u8,
    pub binding: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnalogFire {
    pub key: KeyId,
    pub edge: Edge,
    pub depth: u8,
    pub binding: u32,
}

/// Map a raw axis value onto 0..=100 over its reported range. An empty or
/// inverted range reads as 0.
pub fn normalize(value: i32, min: i32, max: i32) -> u8 {
    if max <= min {
        return 0;
    }
    let span = i64::from(max) - i64::from(min);
    let scaled = (i64::from(value) - i64::from(min)).clamp(0, span) * i64::from(MAX_DEPTH) / span;
    scaled as u8
}

/// Press: true once fired (latched until depth falls below the floor).
/// Release: true once armed (depth reached the ceiling since it last fired).
fn settled(point: &Point, depth: u8) -> bool {
    match point.edge {
        Edge::Press => depth >= point.depth,
        Edge::Release => depth >= point.depth.saturating_add(point.hysteresis).min(MAX_DEPTH),
    }
}

#[derive(Default)]
pub struct AnalogEngine {
    depth: HashMap<KeyId, u8>,
    state: HashMap<(KeyId, Edge, u8), bool>,
}

impl AnalogEngine {
    #[cfg(test)]
    pub fn depth(&self, key: KeyId) -> u8 {
        self.depth.get(&key).copied().unwrap_or(0)
    }

    /// Feed one depth sample. Fires are appended to `out`, lowest depth first
    /// for a rising sample and highest first for a falling one, so a fast
    /// press that jumps past several points acts on them in the order the
    /// finger passed them.
    pub fn update(&mut self, key: KeyId, depth: u8, points: &[Point], out: &mut Vec<AnalogFire>) {
        self.prune(key, points);
        self.update_stable(key, depth, points, out);
    }

    /// Drop the state of points `key` no longer has.
    pub fn prune(&mut self, key: KeyId, points: &[Point]) {
        self.state.retain(|(k, edge, d), _| *k != key || points.iter().any(|p| p.edge == *edge && p.depth == *d));
    }

    /// `update` for a caller that already pruned for this exact `points` set:
    /// the hot per-sample path skips the full state scan.
    pub fn update_stable(&mut self, key: KeyId, depth: u8, points: &[Point], out: &mut Vec<AnalogFire>) {
        let depth = depth.min(MAX_DEPTH);
        let previous = self.depth.insert(key, depth).unwrap_or(0);
        let mut order: SmallVec<[&Point; 8]> = points.iter().collect();
        if depth >= previous {
            order.sort_by_key(|p| (p.depth, p.edge));
        } else {
            order.sort_by_key(|p| (std::cmp::Reverse(p.depth), p.edge));
        }
        for point in order {
            let slot = (key, point.edge, point.depth);
            let was = *self.state.entry(slot).or_insert_with(|| settled(point, previous));
            let now = match point.edge {
                Edge::Press => {
                    if !was && depth >= point.depth {
                        out.push(AnalogFire { key, edge: Edge::Press, depth: point.depth, binding: point.binding });
                        true
                    } else {
                        was && !(depth < point.depth.saturating_sub(point.hysteresis) || depth == 0)
                    }
                }
                Edge::Release => {
                    if was && depth < point.depth {
                        out.push(AnalogFire { key, edge: Edge::Release, depth: point.depth, binding: point.binding });
                        false
                    } else {
                        was || settled(point, depth)
                    }
                }
            };
            self.state.insert(slot, now);
        }
    }

    pub fn forget_device(&mut self, device: u32) {
        self.depth.retain(|k, _| k.device != device);
        self.state.retain(|(k, ..), _| k.device != device);
    }

    /// Config reload or layer change: the points in force are about to differ.
    /// Depths are kept, so a held key does not re-fire when the same point
    /// returns; states are rebuilt from the last depth on the next sample.
    pub fn reset_points(&mut self) {
        self.state.clear();
    }
}

#[cfg(test)]
#[path = "analog_tests.rs"]
mod tests;

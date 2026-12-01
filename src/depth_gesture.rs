//! Depth-qualified gestures: `"<key>:Tap@N"`, `LongTap@N`, `DoubleTap@N`.
//! Pure logic. A key press on an analog key is tagged with the deepest
//! depth reached between press and release (the "peak", tracked by the
//! gesture engine from analog samples); when its gesture resolves, the
//! binding with the highest N not above the peak wins, and the unqualified
//! binding is the fallback.

use crate::gesture::Gesture;

/// One depth-qualified binding in force for a key; `binding` is opaque.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tier {
    pub gesture: Gesture,
    pub depth: u8,
    pub binding: u32,
}

/// What a key going down could resolve to, split by depth. Tiers are listed
/// in precedence order (the first of equal depth wins).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DepthTiers {
    pub plain: Vec<(Gesture, u32)>,
    pub tiers: Vec<Tier>,
}

impl DepthTiers {
    pub fn is_empty(&self) -> bool {
        self.tiers.is_empty()
    }

    /// The binding for a recognized `gesture` whose press peaked at `peak`,
    /// with the depth it was qualified by (0 for the unqualified fallback).
    pub fn select(&self, gesture: Gesture, peak: u8) -> Option<(u32, u8)> {
        let best = self
            .tiers
            .iter()
            .filter(|t| t.gesture == gesture && t.depth <= peak)
            .fold(None::<&Tier>, |best, t| match best {
                Some(b) if b.depth >= t.depth => Some(b),
                _ => Some(t),
            });
        best.map(|t| (t.binding, t.depth))
            .or_else(|| self.plain.iter().find(|(g, _)| *g == gesture).map(|(_, id)| (*id, 0)))
    }
}

#[cfg(test)]
#[path = "depth_gesture_tests.rs"]
mod tests;

//! What each pressed key's press did, so its release does the same.
//!
//! Bindings, layers and config can change between a key's press and release
//! (a layer toggles, Super is let go first), so deciding the release afresh can
//! hand the client a release for a press it never saw, or swallow the release
//! of a press it did get. Same idea as `remap::HeldKeys`, for the filter.

use std::collections::HashMap;

/// Device id (0 when unidentified) and evdev code, after remapping.
pub type FateKey = (u32, u16);

#[derive(Default)]
pub struct KeyFates {
    consumed: HashMap<FateKey, bool>,
}

impl KeyFates {
    /// Record what a press did: `consumed` is true when the compositor kept it.
    pub fn press(&mut self, key: FateKey, consumed: bool) {
        self.consumed.insert(key, consumed);
    }

    /// Whether a release must be consumed. Follows the recorded press; a release
    /// with no recorded press (the key went down before Rubix saw it) uses
    /// `fresh`, the decision made on the release itself.
    pub fn release(&mut self, key: FateKey, fresh: bool) -> bool {
        self.consumed.remove(&key).unwrap_or(fresh)
    }
}

#[cfg(test)]
#[path = "key_fates_tests.rs"]
mod tests;

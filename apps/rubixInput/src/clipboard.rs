//! The app-level clipboard for bindings: what a Copy button or drag carries, and where it may go.
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub group: String,
    pub value: Value,
}

/// Remap, Role and Typing hold plain values, not action chains.
pub fn is_entry_group(group: &str) -> bool {
    matches!(group, "Remap" | "Role" | "Typing")
}

/// Action chains go between any chain groups; plain-value groups only between rows of the same group.
pub fn compatible(source: &str, target: &str) -> bool {
    match (is_entry_group(source), is_entry_group(target)) {
        (false, false) => true,
        (true, true) => source == target,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_mix_freely_but_entries_only_match_their_own_group() {
        assert!(compatible("Tap", "DoubleTap"));
        assert!(compatible("Chord", "Pointer"));
        assert!(compatible("Remap", "Remap"));
        assert!(!compatible("Remap", "Role"));
        assert!(!compatible("Typing", "Tap"));
        assert!(!compatible("Tap", "Role"));
    }
}

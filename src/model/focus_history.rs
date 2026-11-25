//! Which windows held keyboard focus, most recent last. Feeds Tab cycling in
//! the map view and, later, reversible navigation.

use std::time::{Duration, Instant};

/// A window that gained focus, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FocusEntry {
    pub id: u32,
    pub at: Instant,
}

/// Each window appears at most once: regaining focus moves it to the end.
#[derive(Debug, Default)]
pub struct FocusHistory {
    entries: Vec<FocusEntry>,
}

/// Oldest entries are dropped past this, so a long session can't grow it
/// without bound.
const CAPACITY: usize = 256;

impl FocusHistory {
    pub fn record(&mut self, id: u32, now: Instant) {
        if self.entries.last().is_some_and(|e| e.id == id) {
            return;
        }
        self.entries.retain(|e| e.id != id);
        self.entries.push(FocusEntry { id, at: now });
        if self.entries.len() > CAPACITY {
            self.entries.remove(0);
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.entries.retain(|e| e.id != id);
    }

    /// Most recent first, including the window focused now.
    pub fn recent(&self) -> impl Iterator<Item = &FocusEntry> {
        self.entries.iter().rev()
    }

    /// Most recent first, skipping windows that only held focus for less than
    /// `dwell` before something else took it -- the windows keyboard
    /// navigation passes through on its way somewhere. The current window is
    /// always included.
    pub fn settled(&self, dwell: Duration) -> impl Iterator<Item = &FocusEntry> {
        let held = |i: usize| self.entries.get(i + 1).map(|next| next.at.saturating_duration_since(self.entries[i].at));
        (0..self.entries.len())
            .rev()
            .filter(move |&i| held(i).is_none_or(|d| d >= dwell))
            .map(move |i| &self.entries[i])
    }
}

#[cfg(test)]
#[path = "focus_history_tests.rs"]
mod tests;

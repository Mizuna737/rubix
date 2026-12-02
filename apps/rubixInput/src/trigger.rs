//! Pure trigger-string and depth-bar logic, kept free of GTK so it can be tested.

pub const DEPTH_KINDS: [&str; 6] = ["Tap", "LongTap", "DoubleTap", "Press", "Release", "Hold"];

#[derive(Debug, Clone, PartialEq)]
pub struct DepthSlot {
    /// Everything before the `:`, modifiers included (`Shift+1`).
    pub chord: String,
    pub kind: String,
    pub depth: u8,
}

/// `Shift+1:Press@40` -> chord `Shift+1`, kind `Press`, depth 40. Depth is 1..=99.
pub fn parse_depth_trigger(trigger: &str) -> Option<DepthSlot> {
    let (chord, suffix) = trigger.rsplit_once(':')?;
    let (kind, depth) = suffix.trim().split_once('@')?;
    if !DEPTH_KINDS.contains(&kind) || chord.is_empty() {
        return None;
    }
    let depth: u8 = depth.parse().ok()?;
    (1..=99).contains(&depth).then(|| DepthSlot {
        chord: chord.to_owned(),
        kind: kind.to_owned(),
        depth,
    })
}

pub fn build_depth_trigger(chord: &str, kind: &str, depth: u8) -> String {
    format!("{chord}:{kind}@{}", depth.clamp(1, 99))
}

/// Depth bar geometry: 0 at the top, 100 at the bottom, drags clamp to a legal slot depth.
pub fn depth_from_y(y: f64, height: f64) -> u8 {
    if height <= 0.0 {
        return 1;
    }
    ((y / height) * 100.0).round().clamp(1.0, 99.0) as u8
}

pub fn y_from_depth(depth: u8, height: f64) -> f64 {
    f64::from(depth) / 100.0 * height
}

/// Live depth plus the peak of the most recent press, which stays visible after release.
#[derive(Debug, Default, Clone, Copy)]
pub struct PeakTracker {
    pub depth: u8,
    pub peak: u8,
    pressing: bool,
}

impl PeakTracker {
    pub fn update(&mut self, depth: u8) {
        if depth > 0 && !self.pressing {
            self.pressing = true;
            self.peak = 0;
        }
        if depth == 0 {
            self.pressing = false;
        }
        self.depth = depth;
        if self.pressing {
            self.peak = self.peak.max(depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_depth_slots() {
        let slot = parse_depth_trigger("Shift+1:Press@40").unwrap();
        assert_eq!((slot.chord.as_str(), slot.kind.as_str(), slot.depth), ("Shift+1", "Press", 40));
        assert!(parse_depth_trigger("1:Tap").is_none());
        assert!(parse_depth_trigger("1:Press@0").is_none());
        assert!(parse_depth_trigger("1:Press@100").is_none());
        assert!(parse_depth_trigger("1:Bogus@40").is_none());
        assert!(parse_depth_trigger("1:Press@x").is_none());
    }

    #[test]
    fn build_round_trips_and_clamps() {
        assert_eq!(build_depth_trigger("1", "Hold", 95), "1:Hold@95");
        assert_eq!(build_depth_trigger("1", "Hold", 0), "1:Hold@1");
    }

    #[test]
    fn drag_maps_to_legal_depth() {
        assert_eq!(depth_from_y(-20.0, 200.0), 1);
        assert_eq!(depth_from_y(100.0, 200.0), 50);
        assert_eq!(depth_from_y(500.0, 200.0), 99);
        assert_eq!(depth_from_y(10.0, 0.0), 1);
        assert_eq!(depth_from_y(y_from_depth(37, 300.0), 300.0), 37);
    }

    #[test]
    fn peak_survives_release_and_resets_on_next_press() {
        let mut t = PeakTracker::default();
        for d in [10, 60, 45, 0] {
            t.update(d);
        }
        assert_eq!((t.depth, t.peak), (0, 60));
        t.update(20);
        assert_eq!((t.depth, t.peak), (20, 20));
    }
}

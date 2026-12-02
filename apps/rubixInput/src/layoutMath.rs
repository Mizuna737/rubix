//! Pure logic for the layout editor: grid snapping, resize limits, free-spot placement,
//! key-name checks and the draft profile that is edited and sent back.
use std::collections::HashSet;

use serde_json::{json, Value};

pub const STEP: f64 = 0.25;
pub const MIN_SIZE: f64 = 0.5;
pub const MAX_SIZE: f64 = 20.0;
/// New keys are placed within this many columns before a new row is started.
const COLUMNS: f64 = 8.0;

pub fn snap(v: f64) -> f64 {
    (v / STEP).round() * STEP
}

/// A key moved by `(dx, dy)` key units from `(x, y)`, snapped; never left of or above the origin.
pub fn move_key(x: f64, y: f64, dx: f64, dy: f64) -> (f64, f64) {
    (snap(x + dx).max(0.0), snap(y + dy).max(0.0))
}

pub fn resize_key(w: f64, h: f64, dw: f64, dh: f64) -> (f64, f64) {
    (snap(w + dw).clamp(MIN_SIZE, MAX_SIZE), snap(h + dh).clamp(MIN_SIZE, MAX_SIZE))
}

fn overlaps(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    const EPS: f64 = 1e-6;
    a.0 + a.2 > b.0 + EPS && b.0 + b.2 > a.0 + EPS && a.1 + a.3 > b.1 + EPS && b.1 + b.3 > a.1 + EPS
}

/// First position on the whole-unit grid, scanning rows of 8 columns left to right, where a `w` by `h` key
/// overlaps none of `rects` (x, y, w, h). A row below every key always exists, so this ends.
pub fn free_spot(rects: &[(f64, f64, f64, f64)], w: f64, h: f64) -> (f64, f64) {
    let bottom = rects.iter().map(|r| r.1 + r.3).fold(0.0, f64::max).ceil();
    let mut y = 0.0;
    while y <= bottom {
        let mut x = 0.0;
        while x < COLUMNS {
            if !rects.iter().any(|r| overlaps((x, y, w, h), *r)) {
                return (x, y);
            }
            x += 1.0;
        }
        y += 1.0;
    }
    (0.0, bottom)
}

/// The form the compositor resolves names by: trimmed, lowercase, without a `KEY_` prefix.
pub fn normalize_key_name(text: &str) -> String {
    let lower = text.trim().to_ascii_lowercase();
    lower.strip_prefix("key_").unwrap_or(&lower).to_owned()
}

/// Whether `text` names a known key that no other key of the profile uses.
pub fn check_key_name<'a>(text: &str, names: &HashSet<String>, others: impl Iterator<Item = &'a str>) -> Result<String, String> {
    let name = normalize_key_name(text);
    if name.is_empty() {
        return Err("Enter a key name".to_owned());
    }
    if !names.contains(&name) {
        return Err(format!("'{}' is not an evdev key name", text.trim()));
    }
    if others.into_iter().any(|o| normalize_key_name(o) == name) {
        return Err(format!("'{name}' is already in this layout"));
    }
    Ok(name)
}

pub fn parse_ids(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct DraftKey {
    pub key: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub shape: String,
    pub label: Option<String>,
}

/// A profile as edited. Axes are not part of it: the compositor keeps them when a request omits them.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub ids: Vec<String>,
    pub name: String,
    pub kind: String,
    pub name_contains: Option<String>,
    pub keys: Vec<DraftKey>,
}

impl Draft {
    pub fn from_json(v: &Value) -> Option<Draft> {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        let keys = v["keys"]
            .as_array()?
            .iter()
            .map(|k| DraftKey {
                key: text(&k["key"]).unwrap_or_default(),
                x: k["x"].as_f64().unwrap_or(0.0),
                y: k["y"].as_f64().unwrap_or(0.0),
                w: k["w"].as_f64().unwrap_or(1.0),
                h: k["h"].as_f64().unwrap_or(1.0),
                shape: text(&k["shape"]).unwrap_or_else(|| "Rect".to_owned()),
                label: text(&k["label"]),
            })
            .collect();
        Some(Draft {
            ids: v["ids"].as_array().into_iter().flatten().filter_map(text).collect(),
            name: text(&v["name"])?,
            kind: text(&v["kind"]).unwrap_or_else(|| "Other".to_owned()),
            name_contains: text(&v["name_contains"]),
            keys,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "ids": self.ids,
            "name": self.name,
            "kind": self.kind,
            "name_contains": self.name_contains,
            "keys": self.keys.iter().map(|k| json!({
                "key": k.key, "x": k.x, "y": k.y, "w": k.w, "h": k.h, "shape": k.shape, "label": k.label,
            })).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapping_and_moves_stay_on_the_quarter_grid() {
        assert_eq!(snap(0.1), 0.0);
        assert_eq!(snap(0.13), 0.25);
        assert_eq!(snap(1.37), 1.25);
        assert_eq!(move_key(1.0, 1.0, 0.3, -0.6), (1.25, 0.5));
        assert_eq!(move_key(0.25, 0.25, -3.0, -3.0), (0.0, 0.0));
    }

    #[test]
    fn resize_snaps_and_respects_minimum_and_maximum() {
        assert_eq!(resize_key(1.0, 1.0, 0.4, 0.0), (1.5, 1.0));
        assert_eq!(resize_key(1.0, 1.0, -5.0, -0.9), (0.5, 0.5));
        assert_eq!(resize_key(19.0, 1.0, 9.0, 40.0), (20.0, 20.0));
    }

    #[test]
    fn free_spot_takes_the_first_gap_then_a_new_row() {
        assert_eq!(free_spot(&[], 1.0, 1.0), (0.0, 0.0));
        let row: Vec<_> = (0..3).map(|i| (f64::from(i), 0.0, 1.0, 1.0)).collect();
        assert_eq!(free_spot(&row, 1.0, 1.0), (3.0, 0.0));
        let gap = [(0.0, 0.0, 1.0, 1.0), (2.0, 0.0, 1.0, 1.0)];
        assert_eq!(free_spot(&gap, 1.0, 1.0), (1.0, 0.0));
        let wide = [(0.0, 0.0, 2.0, 1.0), (2.0, 0.5, 6.5, 1.0)];
        assert_eq!(free_spot(&wide, 1.0, 1.0), (0.0, 1.0));
        let full: Vec<_> = (0..8).map(|i| (f64::from(i), 0.0, 1.0, 1.0)).collect();
        assert_eq!(free_spot(&full, 1.0, 1.0), (0.0, 1.0));
    }

    #[test]
    fn key_names_are_checked_against_the_list_and_the_layout() {
        let names: HashSet<String> = ["a", "tab", "kp1"].iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(check_key_name(" KEY_Tab ", &names, ["a"].into_iter()), Ok("tab".to_owned()));
        assert!(check_key_name("zzz", &names, std::iter::empty()).is_err());
        assert!(check_key_name("", &names, std::iter::empty()).is_err());
        assert!(check_key_name("A", &names, ["a"].into_iter()).is_err());
    }

    #[test]
    fn ids_split_on_commas_and_spaces() {
        assert_eq!(parse_ids("1532:0244, 1b1c:2b00  "), vec!["1532:0244", "1b1c:2b00"]);
        assert!(parse_ids(" , ").is_empty());
    }
}

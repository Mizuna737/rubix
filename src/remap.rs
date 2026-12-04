//! Per-device and global key remapping, applied to the evdev code before XKB
//! sees the key (see `RubixState::process_input_event`).
//!
//! Resolution is a single step, never transitive: with `capslock -> grave` and
//! `grave -> escape` configured, Caps Lock is grave, not escape. Precedence for
//! one key: a `vendor:product` device table, then a `name:` device table, then
//! the global table. A device table that lists the key wins even when it maps
//! the key to itself, which is how a device opts out of a global remap.

use std::collections::HashMap;

use crate::evdev_keys::key_code;

/// Which device a `[remap.device."..."]` table applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceSelector {
    Id { vendor: u16, product: u16 },
    /// Case-insensitive substring of the device name.
    Name(String),
}

impl DeviceSelector {
    /// `"1532:0244"` (hex vendor:product) or `"name:<substring>"`.
    pub fn parse(text: &str) -> Option<DeviceSelector> {
        let text = text.trim();
        if let Some(name) = text.strip_prefix("name:") {
            let name = name.trim();
            return (!name.is_empty()).then(|| DeviceSelector::Name(name.to_ascii_lowercase()));
        }
        let (vendor, product) = parse_usb_id(text)?;
        Some(DeviceSelector::Id { vendor, product })
    }

    pub(crate) fn matches(&self, device: &DeviceIdent) -> bool {
        match self {
            DeviceSelector::Id { vendor, product } => device.vendor == *vendor && device.product == *product,
            DeviceSelector::Name(sub) => device.name.to_ascii_lowercase().contains(sub.as_str()),
        }
    }
}

/// Parse `"1532:0244"` into `(vendor, product)`.
pub fn parse_usb_id(text: &str) -> Option<(u16, u16)> {
    let (vendor, product) = text.trim().split_once(':')?;
    Some((u16::from_str_radix(vendor.trim(), 16).ok()?, u16::from_str_radix(product.trim(), 16).ok()?))
}

/// The identity of the device an event came from, as far as remapping cares.
#[derive(Clone, Copy, Debug)]
pub struct DeviceIdent<'a> {
    pub vendor: u16,
    pub product: u16,
    pub name: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemapConfig {
    pub global: HashMap<u16, u16>,
    /// Id selectors first, then name selectors, each group sorted by its
    /// selector text so resolution never depends on map iteration order.
    pub devices: Vec<(DeviceSelector, HashMap<u16, u16>)>,
}

#[derive(serde::Deserialize, Default)]
pub struct RawRemap {
    #[serde(default)]
    pub global: HashMap<String, String>,
    #[serde(default)]
    pub device: HashMap<String, HashMap<String, String>>,
}

fn resolve_table(raw: HashMap<String, String>, scope: &str, problems: &mut Vec<String>) -> HashMap<u16, u16> {
    let mut table = HashMap::new();
    for (from, to) in raw {
        match (key_code(&from), key_code(&to)) {
            (Some(f), Some(t)) => {
                table.insert(f, t);
            }
            (None, _) => problems.push(format!("remap {scope}: unknown key '{from}'; ignoring it")),
            (_, None) => problems.push(format!("remap {scope}: unknown key '{to}' (target of '{from}'); ignoring it")),
        }
    }
    table
}

/// Whether the config loader would accept `from = "to"`; the error is its message.
pub(crate) fn validate_entry(from: &str, to: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    let table = resolve_table(HashMap::from([(from.to_owned(), to.to_owned())]), "remap", &mut problems);
    if table.is_empty() { Err(problems.join("; ")) } else { Ok(()) }
}

impl RemapConfig {
    pub fn from_raw(raw: RawRemap, problems: &mut Vec<String>) -> RemapConfig {
        let global = resolve_table(raw.global, "global", problems);
        let mut keyed: Vec<(String, DeviceSelector, HashMap<u16, u16>)> = Vec::new();
        for (selector, table) in raw.device {
            let Some(parsed) = DeviceSelector::parse(&selector) else {
                problems.push(format!("remap.device '{selector}' is neither 'vendor:product' (hex) nor 'name:<text>'; ignoring it"));
                continue;
            };
            let table = resolve_table(table, &format!("device '{selector}'"), problems);
            keyed.push((selector, parsed, table));
        }
        keyed.sort_by(|a, b| {
            let rank = |s: &DeviceSelector| matches!(s, DeviceSelector::Name(_)) as u8;
            rank(&a.1).cmp(&rank(&b.1)).then_with(|| a.0.cmp(&b.0))
        });
        RemapConfig { global, devices: keyed.into_iter().map(|(_, s, t)| (s, t)).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.global.is_empty() && self.devices.iter().all(|(_, t)| t.is_empty())
    }

    /// The evdev code a key from `device` should become. `device` is `None`
    /// for an event from an unidentified source (only the global table applies).
    pub fn resolve(&self, device: Option<&DeviceIdent>, code: u16) -> u16 {
        self.lookup(device, code).unwrap_or(code)
    }

    /// `resolve`, but None when no table lists the key (so a layer can tell
    /// "remapped to itself" from "not mentioned").
    pub fn lookup(&self, device: Option<&DeviceIdent>, code: u16) -> Option<u16> {
        if let Some(device) = device {
            for (selector, table) in &self.devices {
                if selector.matches(device) && let Some(to) = table.get(&code) {
                    return Some(*to);
                }
            }
        }
        self.global.get(&code).copied()
    }
}

/// Remembers what each held key was remapped to at press time, so the release
/// undoes the key that was actually pressed even if the config reloaded, or
/// the device's identity changed, while it was down.
#[derive(Default)]
pub struct HeldKeys {
    held: HashMap<String, HashMap<u16, u16>>,
}

impl HeldKeys {
    /// `source` is the event's device node id. On press `resolve` picks the
    /// target and it is recorded; on release the recorded target is returned
    /// (and forgotten). A release with no recorded press passes through as-is:
    /// the key went down before Rubix saw it, unremapped.
    pub fn translate(&mut self, source: &str, code: u16, pressed: bool, resolve: impl FnOnce(u16) -> u16) -> u16 {
        if pressed {
            let to = resolve(code);
            match self.held.get_mut(source) {
                Some(keys) => {
                    keys.insert(code, to);
                }
                None => {
                    self.held.insert(source.to_owned(), HashMap::from([(code, to)]));
                }
            }
            to
        } else {
            self.held.get_mut(source).and_then(|keys| keys.remove(&code)).unwrap_or(code)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.held.values().all(HashMap::is_empty)
    }

    pub fn forget_source(&mut self, source: &str) {
        self.held.remove(source);
    }
}

#[cfg(test)]
#[path = "remap_tests.rs"]
mod tests;

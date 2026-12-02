//! Device profiles: shipped data describing a device by vendor:product, with
//! a schematic layout of its keys so bindings can later be drawn on a picture
//! of it. Schematic only: no vendor logos or product art.
//!
//! Built-in profiles live in `config/default/devices/*.toml` (compiled in).
//! Users add or override profiles with `devices/*.toml` in their config
//! directory; a user profile wins over a built-in one for the same device.
//! The config loader skips that directory (see `config_loader::walk`), so a
//! profile is never mistaken for config.

use std::path::Path;

use serde::Deserialize;

use crate::evdev_keys::key_code;
use crate::remap::parse_usb_id;

const BUILTIN: &[(&str, &str)] = &[
    ("corsairSideGridMouse.toml", include_str!("../config/default/devices/corsairSideGridMouse.toml")),
    ("keyboard.toml", include_str!("../config/default/devices/keyboard.toml")),
    ("razerTartarus.toml", include_str!("../config/default/devices/razerTartarus.toml")),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
pub enum DeviceKind {
    Keyboard,
    Keypad,
    Mouse,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
pub enum KeyShape {
    #[default]
    Rect,
    Round,
    Wheel,
}

#[derive(Clone, Debug)]
pub struct ProfileKey {
    /// Evdev code, resolved from `key`.
    pub code: u16,
    pub key: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub shape: KeyShape,
    pub label: Option<String>,
}

/// An analog axis (evdev ABS code) carrying the depth of one profile key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileAxis {
    pub abs_code: u16,
    /// The key's evdev code, which analog bindings name.
    pub key_code: u16,
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct DeviceProfile {
    pub name: String,
    pub kind: DeviceKind,
    /// `(vendor, product)` pairs this profile describes. May be empty when
    /// `name_contains` alone selects the device.
    pub ids: Vec<(u16, u16)>,
    /// Lowercased substring the device name must contain, when set.
    pub name_contains: Option<String>,
    pub keys: Vec<ProfileKey>,
    /// Axis -> key mapping for devices that report depth as ABS axes.
    pub axes: Vec<ProfileAxis>,
    pub user: bool,
}

#[derive(Deserialize)]
struct RawProfile {
    #[serde(default)]
    ids: Vec<String>,
    name: String,
    #[serde(default)]
    kind: DeviceKind,
    name_contains: Option<String>,
    #[serde(default)]
    key: Vec<RawProfileKey>,
    #[serde(default)]
    axis: Vec<RawProfileAxis>,
}

#[derive(Deserialize)]
struct RawProfileAxis {
    code: u16,
    key: String,
}

#[derive(Deserialize)]
struct RawProfileKey {
    key: String,
    x: f32,
    y: f32,
    #[serde(default = "one")]
    w: f32,
    #[serde(default = "one")]
    h: f32,
    #[serde(default)]
    shape: KeyShape,
    label: Option<String>,
}

fn one() -> f32 {
    1.0
}

impl DeviceProfile {
    pub fn parse(text: &str, user: bool, problems: &mut Vec<String>, source: &str) -> Option<DeviceProfile> {
        let raw: RawProfile = match toml::from_str(text) {
            Ok(raw) => raw,
            Err(e) => {
                problems.push(format!("device profile {source}: {e}; ignoring it"));
                return None;
            }
        };
        let mut ids = Vec::new();
        for id in &raw.ids {
            match parse_usb_id(id) {
                Some(pair) => ids.push(pair),
                None => problems.push(format!("device profile {source}: id '{id}' is not 'vendor:product' in hex; ignoring it")),
            }
        }
        if ids.is_empty() && raw.name_contains.is_none() {
            problems.push(format!("device profile {source}: needs ids or name_contains to match anything; ignoring it"));
            return None;
        }
        let mut keys = Vec::new();
        for k in raw.key {
            match key_code(&k.key) {
                Some(code) => keys.push(ProfileKey {
                    code,
                    key: k.key,
                    x: k.x,
                    y: k.y,
                    w: k.w,
                    h: k.h,
                    shape: k.shape,
                    label: k.label,
                }),
                None => problems.push(format!("device profile {source}: unknown key '{}'; skipping it", k.key)),
            }
        }
        let mut axes: Vec<ProfileAxis> = Vec::new();
        for a in raw.axis {
            match key_code(&a.key) {
                Some(_) if axes.iter().any(|x| x.abs_code == a.code) => {
                    problems.push(format!("device profile {source}: axis {} is mapped twice; keeping the first", a.code));
                }
                Some(key_code) => axes.push(ProfileAxis { abs_code: a.code, key_code, key: a.key }),
                None => problems.push(format!("device profile {source}: axis {} names unknown key '{}'; skipping it", a.code, a.key)),
            }
        }
        Some(DeviceProfile {
            name: raw.name,
            kind: raw.kind,
            ids,
            name_contains: raw.name_contains.map(|n| n.to_ascii_lowercase()),
            keys,
            axes,
            user,
        })
    }

    fn matches(&self, vendor: u16, product: u16, name: &str) -> bool {
        let id_ok = self.ids.is_empty() || self.ids.contains(&(vendor, product));
        let name_ok = self.name_contains.as_ref().is_none_or(|sub| name.to_ascii_lowercase().contains(sub.as_str()));
        id_ok && name_ok
    }
}

#[derive(Default)]
pub struct DeviceProfiles {
    profiles: Vec<DeviceProfile>,
}

impl DeviceProfiles {
    /// Built-ins plus every `*.toml` directly in `<user_dir>/devices`.
    /// Problems are returned, never fatal.
    pub fn load(user_dir: Option<&Path>) -> (DeviceProfiles, Vec<String>) {
        let mut problems = Vec::new();
        let mut profiles = Vec::new();
        for (file, text) in BUILTIN {
            if let Some(p) = DeviceProfile::parse(text, false, &mut problems, file) {
                profiles.push(p);
            }
        }
        if let Some(dir) = user_dir.map(|d| d.join("devices")) && let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<_> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "toml"))
                .collect();
            files.sort();
            for path in files {
                let source = path.display().to_string();
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        if let Some(p) = DeviceProfile::parse(&text, true, &mut problems, &source) {
                            profiles.push(p);
                        }
                    }
                    Err(e) => problems.push(format!("device profile {source}: {e}; ignoring it")),
                }
            }
        }
        (DeviceProfiles { profiles }, problems)
    }

    /// Best profile for a device: user over built-in, then one that also
    /// constrains the name over one that does not, then the later-loaded.
    pub fn find(&self, vendor: u16, product: u16, name: &str) -> Option<&DeviceProfile> {
        self.profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| p.matches(vendor, product, name))
            .max_by_key(|(i, p)| (p.user, p.name_contains.is_some(), *i))
            .map(|(_, p)| p)
    }

    /// The best profile for a device, when it maps analog axes.
    pub fn axes_for(&self, vendor: u16, product: u16, name: &str) -> Option<&DeviceProfile> {
        self.find(vendor, product, name).filter(|p| !p.axes.is_empty())
    }

    pub fn all(&self) -> &[DeviceProfile] {
        &self.profiles
    }
}

#[cfg(test)]
#[path = "device_profile_tests.rs"]
mod tests;

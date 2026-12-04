//! Device profiles: shipped data describing a device by vendor:product, with
//! a schematic layout of its keys so bindings can later be drawn on a picture
//! of it. Schematic only: no vendor logos or product art.
//!
//! Built-in profiles live in `config/default/devices/*.toml` (compiled in).
//! Users add or override profiles with `devices/*.toml` in their config
//! directory; a user profile wins over a built-in one for the same device.
//! The config loader skips that directory (see `config_loader::walk`), so a
//! profile is never mistaken for config.

use std::path::{Path, PathBuf};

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
    /// The file a user profile was loaded from.
    pub path: Option<PathBuf>,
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
            path: None,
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
                        if let Some(mut p) = DeviceProfile::parse(&text, true, &mut problems, &source) {
                            p.path = Some(path.clone());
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

    /// The built-in profile that would describe the device without any user file.
    pub fn builtin_for(&self, vendor: u16, product: u16, name: &str) -> Option<&DeviceProfile> {
        self.profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.user && p.matches(vendor, product, name))
            .max_by_key(|(i, p)| (p.name_contains.is_some(), *i))
            .map(|(_, p)| p)
    }
}

/// Largest key width or height a profile may declare, in key units.
const MAX_KEY_SIZE: f32 = 20.0;

#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct KeyData {
    pub key: String,
    pub x: f32,
    pub y: f32,
    #[serde(default = "one")]
    pub w: f32,
    #[serde(default = "one")]
    pub h: f32,
    #[serde(default)]
    pub shape: KeyShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct AxisData {
    pub code: u16,
    pub key: String,
}

/// A profile as exchanged over IPC and written to a user file. `axes: None`
/// on a request means "keep the device's current axes".
#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct ProfileData {
    #[serde(default)]
    pub ids: Vec<String>,
    pub name: String,
    #[serde(default)]
    pub kind: DeviceKind,
    #[serde(default)]
    pub name_contains: Option<String>,
    #[serde(default)]
    pub keys: Vec<KeyData>,
    #[serde(default)]
    pub axes: Option<Vec<AxisData>>,
}

impl ProfileData {
    pub fn from_profile(p: &DeviceProfile) -> ProfileData {
        ProfileData {
            ids: p.ids.iter().map(|(v, d)| format!("{v:04x}:{d:04x}")).collect(),
            name: p.name.clone(),
            kind: p.kind,
            name_contains: p.name_contains.clone(),
            keys: p
                .keys
                .iter()
                .map(|k| KeyData { key: k.key.clone(), x: k.x, y: k.y, w: k.w, h: k.h, shape: k.shape, label: k.label.clone() })
                .collect(),
            axes: Some(p.axes.iter().map(|a| AxisData { code: a.abs_code, key: a.key.clone() }).collect()),
        }
    }

    /// Every reason this profile cannot be saved; empty when it can.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.name.trim().is_empty() {
            out.push("name is empty".to_owned());
        }
        for id in &self.ids {
            let well_formed = id.split_once(':').is_some_and(|(v, p)| {
                (1..=4).contains(&v.trim().len()) && (1..=4).contains(&p.trim().len()) && parse_usb_id(id).is_some()
            });
            if !well_formed {
                out.push(format!("id '{id}' is not 'vendor:product' in hex"));
            }
        }
        if self.ids.is_empty() && self.name_contains.as_deref().is_none_or(|n| n.trim().is_empty()) {
            out.push("needs at least one id or name_contains".to_owned());
        }
        let mut seen = std::collections::HashSet::new();
        for k in &self.keys {
            match key_code(&k.key) {
                None => out.push(format!("unknown key '{}'", k.key)),
                Some(code) if !seen.insert(code) => out.push(format!("key '{}' appears twice", k.key)),
                Some(_) => {}
            }
            if !k.x.is_finite() || !k.y.is_finite() {
                out.push(format!("key '{}' has a position that is not a number", k.key));
            }
            if !(k.w > 0.0 && k.w <= MAX_KEY_SIZE && k.h > 0.0 && k.h <= MAX_KEY_SIZE) {
                out.push(format!("key '{}' size must be above 0 and at most {MAX_KEY_SIZE}", k.key));
            }
        }
        if let Some(axes) = &self.axes {
            let mut codes = std::collections::HashSet::new();
            for a in axes {
                if key_code(&a.key).is_none() {
                    out.push(format!("axis {} names unknown key '{}'", a.code, a.key));
                }
                if !codes.insert(a.code) {
                    out.push(format!("axis {} is mapped twice", a.code));
                }
            }
        }
        out
    }

    /// The `devices/*.toml` text for this profile; `axes` are the ones to write.
    pub fn to_toml(&self, axes: &[AxisData]) -> Result<String, String> {
        #[derive(serde::Serialize)]
        struct File<'a> {
            ids: &'a [String],
            name: &'a str,
            kind: DeviceKind,
            #[serde(skip_serializing_if = "Option::is_none")]
            name_contains: Option<&'a str>,
            key: &'a [KeyData],
            axis: &'a [AxisData],
        }
        let file = File {
            ids: &self.ids,
            name: self.name.trim(),
            kind: self.kind,
            name_contains: self.name_contains.as_deref().filter(|n| !n.trim().is_empty()),
            key: &self.keys,
            axis: axes,
        };
        toml::to_string(&file).map_err(|e| e.to_string())
    }
}

/// A starting profile for a device with none: its seen keys in rows of 8.
pub fn suggest_profile(name: &str, vendor: u16, product: u16, keys: &[String], keyboard: bool, pointer: bool) -> ProfileData {
    ProfileData {
        ids: vec![format!("{vendor:04x}:{product:04x}")],
        name: name.to_owned(),
        kind: if keyboard {
            DeviceKind::Keyboard
        } else if pointer {
            DeviceKind::Mouse
        } else {
            DeviceKind::Other
        },
        name_contains: None,
        keys: keys
            .iter()
            .enumerate()
            .map(|(i, key)| KeyData {
                key: key.clone(),
                x: (i % 8) as f32,
                y: (i / 8) as f32,
                w: 1.0,
                h: 1.0,
                shape: KeyShape::Rect,
                label: None,
            })
            .collect(),
        axes: Some(Vec::new()),
    }
}

#[cfg(test)]
#[path = "device_profile_tests.rs"]
mod tests;

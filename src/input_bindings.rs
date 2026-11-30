//! Per-device bindings, virtual modifiers and gesture bindings: the resolved
//! form of `[keybinds.device."..."]`, `[modifiers]` and `[gestures]`.
//!
//! The global `[keybinds]` chords stay in `Config::keybinds`; everything else
//! lives in [`InputBindings`]. For one event, device tables are consulted
//! first (most specific selector first: vendor:product, then `name:`, then
//! profile name), then the global table, so a per-device binding beats a global
//! one for the same trigger.

use std::collections::{HashMap, HashSet};

use smithay::input::keyboard::ModifiersState;

use crate::config::Keybind;
use crate::devices::DeviceRegistry;
use crate::evdev_keys::key_code;
use crate::gesture::{Gesture, KeyCfg, Ms};
use crate::input::NavAction;
use crate::remap::{DeviceIdent, DeviceSelector};

pub const DEFAULT_LONG_TAP_MS: Ms = 250;
pub const DEFAULT_DOUBLE_TAP_MS: Ms = 200;
const GLOBAL_SCOPE: u32 = 0xFFFF;
const MAX_BINDINGS_PER_SCOPE: usize = 0xFFFF;

/// The real modifier tokens a virtual modifier may not shadow.
pub const REAL_MODIFIER_TOKENS: &[&str] = &["super", "logo", "mod4", "meta", "alt", "mod1", "ctrl", "control", "shift"];

/// Which device a `[keybinds.device."..."]` table applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingSelector {
    Device(DeviceSelector),
    /// A device profile's display name, case-insensitive and exact.
    Profile(String),
}

impl BindingSelector {
    /// `"1532:0244"`, `"name:<substring>"`, or a profile name.
    pub fn parse(text: &str) -> Option<BindingSelector> {
        let text = text.trim();
        if let Some(device) = DeviceSelector::parse(text) {
            return Some(BindingSelector::Device(device));
        }
        (!text.is_empty() && !text.contains(':')).then(|| BindingSelector::Profile(text.to_ascii_lowercase()))
    }

    fn rank(&self) -> u8 {
        match self {
            BindingSelector::Device(DeviceSelector::Id { .. }) => 0,
            BindingSelector::Device(DeviceSelector::Name(_)) => 1,
            BindingSelector::Profile(_) => 2,
        }
    }

    pub fn matches(&self, device: &DeviceFacts) -> bool {
        match self {
            BindingSelector::Device(selector) => selector.matches(&device.ident),
            BindingSelector::Profile(name) => device.profile.is_some_and(|p| p.eq_ignore_ascii_case(name)),
        }
    }
}

/// What binding selectors can match on, for the device behind an event.
pub struct DeviceFacts<'a> {
    pub ident: DeviceIdent<'a>,
    pub profile: Option<&'a str>,
}

/// The device behind an event, if the registry knows it.
pub fn device_facts(registry: &DeviceRegistry, id: Option<u32>) -> Option<DeviceFacts<'_>> {
    let device = registry.get(id?)?;
    Some(DeviceFacts { ident: device.ident(), profile: device.profile.as_deref() })
}

/// `[modifiers]`: named virtual modifiers, each realized by one or more keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualMods {
    /// Lowercased, sorted; a name's bit is its index.
    names: Vec<String>,
    by_key: HashMap<u16, u8>,
}

impl VirtualMods {
    pub fn from_raw(raw: HashMap<String, String>, problems: &mut Vec<String>) -> VirtualMods {
        let mut keyed: Vec<(u16, String)> = Vec::new();
        for (key, name) in raw {
            let lower = name.trim().to_ascii_lowercase();
            let valid = !lower.is_empty() && lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid || REAL_MODIFIER_TOKENS.contains(&lower.as_str()) {
                problems.push(format!("modifiers: '{name}' (for key '{key}') is not a usable modifier name; ignoring it"));
                continue;
            }
            let Some(code) = key_code(&key) else {
                problems.push(format!("modifiers: unknown key '{key}'; ignoring it"));
                continue;
            };
            keyed.push((code, lower));
        }
        let mut names: Vec<String> = keyed.iter().map(|(_, n)| n.clone()).collect();
        names.sort();
        names.dedup();
        if names.len() > 64 {
            problems.push("modifiers: more than 64 distinct names; the extras are ignored".to_string());
            names.truncate(64);
        }
        let by_key = keyed
            .into_iter()
            .filter_map(|(code, name)| Some((code, names.iter().position(|n| *n == name)? as u8)))
            .collect();
        VirtualMods { names, by_key }
    }

    pub fn bit(&self, name: &str) -> Option<u8> {
        self.names.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| i as u8)
    }

    pub fn for_key(&self, code: u16) -> Option<u8> {
        self.by_key.get(&code).copied()
    }
}

#[derive(Clone, Debug)]
pub struct GestureBinding {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub vmods: u64,
    pub code: u16,
    pub gesture: Gesture,
    pub chain: Vec<NavAction>,
    /// For the cheat sheet and learn UI in a later batch.
    #[allow(dead_code)]
    pub description: Option<String>,
}

impl GestureBinding {
    fn matches(&self, code: u16, gesture: Gesture, mods: &ModifiersState, vmask: u64) -> bool {
        self.code == code
            && self.gesture == gesture
            && self.logo == mods.logo
            && self.alt == mods.alt
            && self.ctrl == mods.ctrl
            && self.shift == mods.shift
            && self.vmods == vmask
    }
}

/// A parsed gesture trigger, before its action is attached.
#[derive(Debug, PartialEq, Eq)]
pub struct Trigger {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub vmods: u64,
    pub code: u16,
    pub gesture: Gesture,
}

/// Parse `"[mods+]key:Gesture"` where gesture is `Tap`, `LongTap` or `DoubleTap`,
/// mods are real (`Super`, `Alt`, `Ctrl`, `Shift`) or declared virtual
/// modifiers, and key is an evdev key name (as in `[remap]`).
pub fn parse_gesture_trigger(text: &str, vmods: &VirtualMods) -> Result<Trigger, String> {
    let (chord, gesture) = text.rsplit_once(':').ok_or_else(|| format!("'{text}' has no ':Gesture' suffix"))?;
    let gesture = match gesture.trim() {
        "Tap" => Gesture::Tap,
        "LongTap" => Gesture::LongTap,
        "DoubleTap" => Gesture::DoubleTap,
        other => return Err(format!("unknown gesture '{other}' in '{text}' (expected Tap, LongTap or DoubleTap)")),
    };
    let mut trigger = Trigger { logo: false, alt: false, ctrl: false, shift: false, vmods: 0, code: 0, gesture };
    let mut code = None;
    for token in chord.split('+').map(str::trim) {
        match token.to_ascii_lowercase().as_str() {
            "super" | "logo" | "mod4" | "meta" => trigger.logo = true,
            "alt" | "mod1" => trigger.alt = true,
            "ctrl" | "control" => trigger.ctrl = true,
            "shift" => trigger.shift = true,
            _ => {
                if let Some(bit) = vmods.bit(token) {
                    trigger.vmods |= 1u64 << bit;
                } else if let Some(c) = key_code(token) {
                    if code.replace(c).is_some() {
                        return Err(format!("'{text}' names more than one key"));
                    }
                } else {
                    return Err(format!("unknown key or modifier '{token}' in '{text}'"));
                }
            }
        }
    }
    trigger.code = code.ok_or_else(|| format!("'{text}' names no key"))?;
    Ok(trigger)
}

#[derive(Clone, Debug)]
pub struct DeviceScope {
    pub selector: BindingSelector,
    pub keybinds: Vec<Keybind>,
    pub gestures: Vec<GestureBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureTiming {
    pub long_tap_ms: Ms,
    pub double_tap_ms: Ms,
    per_key: HashMap<u16, (Option<Ms>, Option<Ms>)>,
}

impl Default for GestureTiming {
    fn default() -> Self {
        GestureTiming { long_tap_ms: DEFAULT_LONG_TAP_MS, double_tap_ms: DEFAULT_DOUBLE_TAP_MS, per_key: HashMap::new() }
    }
}

impl GestureTiming {
    pub fn new(long_tap_ms: Ms, double_tap_ms: Ms, per_key: HashMap<u16, (Option<Ms>, Option<Ms>)>) -> Self {
        GestureTiming { long_tap_ms, double_tap_ms, per_key }
    }

    fn for_key(&self, code: u16) -> (Ms, Ms) {
        let (long, double) = self.per_key.get(&code).copied().unwrap_or_default();
        (long.unwrap_or(self.long_tap_ms), double.unwrap_or(self.double_tap_ms))
    }
}

/// Everything beyond the global `[keybinds]` chords.
#[derive(Clone, Debug, Default)]
pub struct InputBindings {
    /// Most specific selector first; ties by selector text.
    pub devices: Vec<DeviceScope>,
    pub global_gestures: Vec<GestureBinding>,
    pub mods: VirtualMods,
    pub timing: GestureTiming,
    gesture_keys: HashSet<u16>,
}

fn pack(scope: u32, index: usize) -> u32 {
    scope << 16 | index as u32
}

impl InputBindings {
    pub fn new(
        mut devices: Vec<(String, DeviceScope)>,
        global_gestures: Vec<GestureBinding>,
        mods: VirtualMods,
        timing: GestureTiming,
        problems: &mut Vec<String>,
    ) -> InputBindings {
        devices.sort_by(|a, b| a.1.selector.rank().cmp(&b.1.selector.rank()).then_with(|| a.0.cmp(&b.0)));
        let devices: Vec<DeviceScope> = devices.into_iter().map(|(_, scope)| scope).collect();
        for g in std::iter::once(&global_gestures).chain(devices.iter().map(|d| &d.gestures)) {
            if g.len() > MAX_BINDINGS_PER_SCOPE {
                problems.push("more than 65535 gesture bindings in one table; the rest are ignored".to_string());
            }
        }
        let gesture_keys = global_gestures
            .iter()
            .chain(devices.iter().flat_map(|d| d.gestures.iter()))
            .map(|g| g.code)
            .chain(mods.by_key.keys().copied())
            .collect();
        InputBindings { devices, global_gestures, mods, timing, gesture_keys }
    }

    /// Cheap pre-check: is this key a gesture key for any device?
    pub fn is_gesture_key(&self, code: u16) -> bool {
        self.gesture_keys.contains(&code)
    }

    fn scopes_for<'a>(&'a self, facts: Option<&'a DeviceFacts<'a>>) -> impl Iterator<Item = &'a DeviceScope> + 'a {
        self.devices.iter().filter(move |d| facts.is_some_and(|f| d.selector.matches(f)))
    }

    /// The plain chord an event triggers: the first device table that binds it,
    /// else the global one. Real and virtual modifiers must match exactly.
    pub fn find_keybind<'a>(
        &'a self,
        global: &'a [Keybind],
        facts: Option<&'a DeviceFacts<'a>>,
        mods: &ModifiersState,
        vmask: u64,
        sym: u32,
    ) -> Option<&'a Keybind> {
        self.scopes_for(facts)
            .find_map(|scope| scope.keybinds.iter().find(|kb| kb.matches(mods, vmask, sym)))
            .or_else(|| global.iter().find(|kb| kb.matches(mods, vmask, sym)))
    }

    /// The gesture setup for a key going down, or None when the key is not a
    /// gesture key for this device (plain typing: never delayed or consumed).
    pub fn key_cfg(&self, facts: Option<&DeviceFacts>, code: u16, mods: &ModifiersState, vmask: u64) -> Option<KeyCfg> {
        if !self.gesture_keys.contains(&code) {
            return None;
        }
        let scopes: Vec<(u32, &[GestureBinding])> = self
            .devices
            .iter()
            .enumerate()
            .filter(|(_, d)| facts.is_some_and(|f| d.selector.matches(f)))
            .map(|(i, d)| (i as u32, d.gestures.as_slice()))
            .chain(std::iter::once((GLOBAL_SCOPE, self.global_gestures.as_slice())))
            .collect();
        let declared_here = scopes.iter().any(|(_, g)| g.iter().any(|b| b.code == code));
        let modifier = self.mods.for_key(code);
        if !declared_here && modifier.is_none() {
            return None;
        }
        let find = |gesture| {
            scopes.iter().find_map(|(scope, list)| {
                list.iter().take(MAX_BINDINGS_PER_SCOPE).position(|b| b.matches(code, gesture, mods, vmask)).map(|i| pack(*scope, i))
            })
        };
        let (long_tap_ms, double_tap_ms) = self.timing.for_key(code);
        Some(KeyCfg {
            modifier,
            tap: find(Gesture::Tap),
            long_tap: find(Gesture::LongTap),
            double_tap: find(Gesture::DoubleTap),
            long_tap_ms,
            double_tap_ms,
        })
    }

    /// The action chain behind a binding id handed out by `key_cfg`.
    pub fn gesture_chain(&self, id: u32) -> Option<&[NavAction]> {
        let list = match id >> 16 {
            GLOBAL_SCOPE => &self.global_gestures,
            scope => &self.devices.get(scope as usize)?.gestures,
        };
        list.get((id & 0xFFFF) as usize).map(|b| b.chain.as_slice())
    }
}

#[cfg(test)]
#[path = "input_bindings_tests.rs"]
mod tests;

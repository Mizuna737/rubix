//! Per-device bindings, virtual modifiers and gesture bindings: the resolved
//! form of `[keybinds.device."..."]`, `[modifiers]` and `[gestures]`.
//!
//! The global `[keybinds]` chords stay in `Config::keybinds`; everything else
//! lives in [`InputBindings`]. For one event, device tables are consulted
//! first (most specific selector first: vendor:product, then `name:`, then
//! profile name), then the global table, so a per-device binding beats a global
//! one for the same trigger.

use std::collections::{HashMap, HashSet};

use smallvec::SmallVec;
use smithay::input::keyboard::ModifiersState;

use crate::config::Keybind;
use crate::depth_gesture::{DepthTiers, Tier};
use crate::devices::DeviceRegistry;
use crate::evdev_keys::key_code;
use crate::analog::{Edge, Point, MAX_DEPTH};
use crate::gesture::{Gesture, KeyCfg, Ms};
use crate::input::NavAction;
use crate::pointer_bindings::{PointerBinding, PointerTrigger};
use crate::remap::{DeviceIdent, DeviceSelector};
use crate::typing::{TypingCfg, TypingSpec, TypingTiming};
use serde::Deserialize;

pub const DEFAULT_LONG_TAP_MS: Ms = 250;
pub const DEFAULT_DOUBLE_TAP_MS: Ms = 200;
pub const DEFAULT_SCROLL_DISTANCE: u32 = 30;
const GLOBAL_SCOPE: u32 = 0xFFFF;
const MAX_BINDINGS_PER_SCOPE: usize = 0xFFFF;

/// The real modifier tokens a virtual modifier may not shadow.

/// Which device a `[keybinds.device."..."]` table applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingSelector {
    Device(DeviceSelector),
    /// A device profile's display name, case-insensitive and exact.
    Profile(String),
    /// Every device, and events with no identified device. Only a layer's own
    /// (non-device) table uses it; config text never parses to it.
    Any,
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

    pub(crate) fn rank(&self) -> u8 {
        match self {
            BindingSelector::Device(DeviceSelector::Id { .. }) => 0,
            BindingSelector::Device(DeviceSelector::Name(_)) => 1,
            BindingSelector::Profile(_) => 2,
            BindingSelector::Any => 3,
        }
    }

    /// `matches` for an event that may have no known device.
    fn applies_to(&self, facts: Option<&DeviceFacts>) -> bool {
        match self {
            BindingSelector::Any => true,
            _ => facts.is_some_and(|f| self.matches(f)),
        }
    }

    pub fn matches(&self, device: &DeviceFacts) -> bool {
        match self {
            BindingSelector::Device(selector) => selector.matches(&device.ident),
            BindingSelector::Profile(name) => device.profile.is_some_and(|p| p.eq_ignore_ascii_case(name)),
            BindingSelector::Any => true,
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

/// One `[modifiers]` value: `"M5"`, or `{ name = "M5", also = "Super" }` to
/// also hold that real modifier at the seat while the key acts as a modifier.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(untagged)]
pub enum RawModifier {
    Name(String),
    Detailed { name: String, #[serde(default)] also: Option<String> },
}

impl RawModifier {
    fn parts(&self) -> (&str, Option<&str>) {
        match self {
            RawModifier::Name(name) => (name, None),
            RawModifier::Detailed { name, also } => (name, also.as_deref()),
        }
    }
}

/// A role's key, name and optional real modifier code.
type ModifierEntry = (u16, String, Option<u16>);

/// One `[modifiers]` table's valid entries, sorted by key so problems and later
/// steps do not depend on map order.
fn parse_modifier_table(raw: HashMap<String, RawModifier>, table: &str, problems: &mut Vec<String>) -> Vec<ModifierEntry> {
    let mut entries: Vec<_> = raw.into_iter().collect();
    entries.sort();
    let mut keyed = Vec::new();
    for (key, role) in entries {
        let (name, also) = role.parts();
        let also = match also {
            None => None,
            Some(token) => match crate::emit_key::modifier_code(token) {
                Some(code) => Some(code),
                None => {
                    problems.push(format!("{table}: also = '{token}' (for key '{key}') is not Super, Alt, Ctrl or Shift; ignoring it"));
                    None
                }
            },
        };
        let lower = name.trim().to_ascii_lowercase();
        let valid = !lower.is_empty() && lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid || crate::emit_key::RealMod::TOKENS.contains(&lower.as_str()) {
            problems.push(format!("{table}: '{name}' (for key '{key}') is not a usable modifier name; ignoring it"));
            continue;
        }
        let Some(code) = key_code(&key) else {
            problems.push(format!("{table}: unknown key '{key}'; ignoring it"));
            continue;
        };
        keyed.push((code, lower, also));
    }
    keyed
}

/// Whether the config loader would accept `key = value` in a `[modifiers]` table;
/// the error is its message.
pub(crate) fn validate_modifier_entry(key: &str, value: &toml::Value) -> Result<(), String> {
    let role = RawModifier::deserialize(value.clone()).map_err(|e| e.to_string())?;
    let mut problems = Vec::new();
    let entries = parse_modifier_table(HashMap::from([(key.to_owned(), role)]), "modifiers", &mut problems);
    // `also` problems drop only the `also`; for an edit they refuse the whole entry.
    if entries.is_empty() || !problems.is_empty() { Err(problems.join("; ")) } else { Ok(()) }
}

/// `[modifiers]`: named virtual modifiers, each realized by one or more keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VirtualMods {
    /// Lowercased, sorted; a name's bit is its index.
    names: Vec<String>,
    by_key: HashMap<u16, u8>,
    also_by_key: HashMap<u16, u16>,
}

/// One table's roles: key code -> modifier bit, and key code -> `also` real key.
pub type ModifierRoles = (HashMap<u16, u8>, HashMap<u16, u16>);

impl VirtualMods {
    pub fn from_raw(raw: HashMap<String, String>, problems: &mut Vec<String>) -> VirtualMods {
        let raw = raw.into_iter().map(|(k, v)| (k, RawModifier::Name(v))).collect();
        VirtualMods::from_scopes(raw, &[], problems).0
    }

    /// The global table plus further tables, each with the label problems name
    /// it by (device tables, layer tables), in the given order. Names are
    /// shared by every table, so a name declared only for one device is still
    /// usable in any trigger; the returned maps (key code -> bit) are those
    /// tables' roles, in input order.
    pub fn from_scopes(
        global: HashMap<String, RawModifier>,
        devices: &[(String, HashMap<String, RawModifier>)],
        problems: &mut Vec<String>,
    ) -> (VirtualMods, Vec<ModifierRoles>) {
        let global = parse_modifier_table(global, "modifiers", problems);
        let devices: Vec<Vec<ModifierEntry>> = devices
            .iter()
            .map(|(label, raw)| parse_modifier_table(raw.clone(), label, problems))
            .collect();
        let mut names: Vec<String> =
            global.iter().chain(devices.iter().flatten()).map(|(_, n, _)| n.clone()).collect();
        names.sort();
        names.dedup();
        if names.len() > 64 {
            problems.push("modifiers: more than 64 distinct names; the extras are ignored".to_string());
            names.truncate(64);
        }
        let roles = |keyed: Vec<ModifierEntry>| -> ModifierRoles {
            let bits = keyed
                .iter()
                .filter_map(|(code, name, _)| Some((*code, names.iter().position(|n| n == name)? as u8)))
                .collect::<HashMap<_, _>>();
            let also = keyed.iter().filter(|(c, ..)| bits.contains_key(c)).filter_map(|(c, _, a)| Some((*c, (*a)?))).collect();
            (bits, also)
        };
        let (by_key, also_by_key) = roles(global);
        let per_device = devices.into_iter().map(roles).collect();
        (VirtualMods { names: names.clone(), by_key, also_by_key }, per_device)
    }

    pub fn bit(&self, name: &str) -> Option<u8> {
        self.names.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| i as u8)
    }

    pub fn for_key(&self, code: u16) -> Option<u8> {
        self.by_key.get(&code).copied()
    }

    /// Every declared (lowercased) modifier name, sorted.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The declared (lowercased) name of the modifier on bit `bit`.
    pub fn name(&self, bit: u8) -> Option<&str> {
        self.names.get(bit as usize).map(String::as_str)
    }

    pub fn also_for_key(&self, code: u16) -> Option<u16> {
        self.also_by_key.get(&code).copied()
    }
}

/// The exact modifier set a trigger needs: real modifiers plus a bit mask over
/// the `[modifiers]` virtual names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModKey {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub vmods: u64,
}

impl ModKey {
    pub fn set(&mut self, real: crate::emit_key::RealMod) {
        use crate::emit_key::RealMod;
        match real {
            RealMod::Logo => self.logo = true,
            RealMod::Alt => self.alt = true,
            RealMod::Ctrl => self.ctrl = true,
            RealMod::Shift => self.shift = true,
        }
    }

    /// True when the live modifier state and held virtual mask are exactly this set.
    pub fn matches(&self, mods: &ModifiersState, vmask: u64) -> bool {
        self.logo == mods.logo
            && self.alt == mods.alt
            && self.ctrl == mods.ctrl
            && self.shift == mods.shift
            && self.vmods == vmask
    }
}

#[derive(Clone, Debug)]
pub struct GestureBinding {
    pub mods: ModKey,
    pub code: u16,
    pub gesture: Gesture,
    /// `Tap@N` and friends: the press must reach this depth (1..=100); 0 for none.
    pub depth: u8,
    pub chain: Vec<NavAction>,
    /// For the cheat sheet and learn UI in a later batch.
    pub description: Option<String>,
}

impl GestureBinding {
    fn matches(&self, code: u16, gesture: Gesture, mods: &ModifiersState, vmask: u64) -> bool {
        self.code == code && self.gesture == gesture && self.mods.matches(mods, vmask)
    }
}

/// A parsed gesture trigger, before its action is attached.
#[derive(Debug, PartialEq, Eq)]
pub struct Trigger {
    pub mods: ModKey,
    pub code: u16,
    pub gesture: Gesture,
    pub depth: u8,
}

/// The gesture a `Tap` / `LongTap` / `DoubleTap` suffix names.
pub fn gesture_from_name(name: &str) -> Option<Gesture> {
    match name {
        "Tap" => Some(Gesture::Tap),
        "LongTap" => Some(Gesture::LongTap),
        "DoubleTap" => Some(Gesture::DoubleTap),
        _ => None,
    }
}

/// An `@N` depth, a whole number in 1..=[`MAX_DEPTH`].
pub fn parse_depth(text: &str) -> Option<u8> {
    text.parse().ok().filter(|d| (1..=MAX_DEPTH).contains(d))
}

fn depth_error(text: &str) -> String {
    format!("'{text}': depth must be a whole number from 1 to {MAX_DEPTH}")
}

/// Parse `"[mods+]key:Gesture[@N]"` where gesture is `Tap`, `LongTap` or `DoubleTap`
/// (`@N`, N in 1..=100, qualifies it by analog depth),
/// mods are real (`Super`, `Alt`, `Ctrl`, `Shift`) or declared virtual
/// modifiers, and key is an evdev key name (as in `[remap]`).
pub fn parse_gesture_trigger(text: &str, vmods: &VirtualMods) -> Result<Trigger, String> {
    let (chord, gesture) = text.rsplit_once(':').ok_or_else(|| format!("'{text}' has no ':Gesture' suffix"))?;
    let (gesture, depth) = match gesture.trim().split_once('@') {
        Some((g, n)) => {
            let depth = parse_depth(n.trim()).ok_or_else(|| depth_error(text))?;
            (g.trim(), depth)
        }
        None => (gesture.trim(), 0),
    };
    let Some(gesture) = gesture_from_name(gesture) else {
        return Err(format!("unknown gesture '{gesture}' in '{text}' (expected Tap, LongTap or DoubleTap, optionally with @depth)"));
    };
    let (mods, code) = parse_key_chord(chord, text, vmods)?;
    Ok(Trigger { mods, code, gesture, depth })
}

/// The modifiers and evdev key of `"[mods+]key"`; `text` is the whole trigger, for errors.
fn parse_key_chord(chord: &str, text: &str, vmods: &VirtualMods) -> Result<(ModKey, u16), String> {
    let mut mods = ModKey::default();
    let mut code = None;
    for token in chord.split('+').map(str::trim) {
        match crate::emit_key::RealMod::parse(token) {
            Some(real) => mods.set(real),
            None => {
                if let Some(bit) = vmods.bit(token) {
                    mods.vmods |= 1u64 << bit;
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
    let code = code.ok_or_else(|| format!("'{text}' names no key"))?;
    Ok((mods, code))
}

/// `"[mods+]key:Press@N"` / `"[mods+]key:Release@N"` / `"[mods+]key:Hold@N"`: an actuation point of an
/// analog key, depth N in 1..=100.
#[derive(Clone, Debug)]
pub struct AnalogBinding {
    pub mods: ModKey,
    pub code: u16,
    pub edge: Edge,
    pub depth: u8,
    pub chain: Vec<NavAction>,
    pub description: Option<String>,
}

impl AnalogBinding {
    fn matches(&self, mods: &ModifiersState, vmask: u64) -> bool {
        self.mods.matches(mods, vmask)
    }
}

/// The `Press@N` / `Release@N` / `Hold@N` suffix of a trigger, if `text` has one.
fn analog_suffix(text: &str) -> Option<(&str, &str)> {
    let (chord, suffix) = text.rsplit_once(':')?;
    let suffix = suffix.trim();
    (suffix.starts_with("Press") || suffix.starts_with("Release") || suffix.starts_with("Hold")).then_some((chord, suffix))
}

pub fn is_analog_trigger(text: &str) -> bool {
    analog_suffix(text).is_some()
}

/// Parse an analog trigger; the key, modifiers and error style are those of
/// [`parse_gesture_trigger`].
pub fn parse_analog_trigger(text: &str, vmods: &VirtualMods) -> Result<AnalogBinding, String> {
    let (chord, suffix) = analog_suffix(text).ok_or_else(|| format!("'{text}' is not a Press@N, Release@N or Hold@N trigger"))?;
    let (edge, rest) = match suffix.split_once('@') {
        Some(("Press", n)) => (Edge::Press, n),
        Some(("Release", n)) => (Edge::Release, n),
        Some(("Hold", n)) => (Edge::Hold, n),
        _ => return Err(format!("'{text}': expected Press@<depth>, Release@<depth> or Hold@<depth>")),
    };
    let depth = parse_depth(rest.trim()).ok_or_else(|| depth_error(text))?;
    let (mods, code) = parse_key_chord(chord, text, vmods)?;
    Ok(AnalogBinding {
        mods,
        code,
        edge,
        depth,
        chain: Vec::new(),
        description: None,
    })
}

pub const DEFAULT_ANALOG_HYSTERESIS: u8 = 5;

/// One binding as `get_bindings` reports it.
#[derive(Clone, Debug, serde::Serialize)]
pub struct BindingView {
    /// `layer:<name>`, `device` or `global`.
    pub scope: String,
    /// The trigger without its gesture: modifiers then key, e.g. `M5+1`, `Super+Return`.
    pub key: String,
    /// `Chord` (a plain chord), `Tap`, `LongTap`, `DoubleTap`, `Press@30`, `Release@30`, `Hold@95`.
    pub gesture: String,
    pub actions: Vec<NavAction>,
}

pub const DEFAULT_ANALOG_HOLD_MS: Ms = 150;

/// `[analog]`: the default hysteresis and hold time, with per-key overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalogTiming {
    pub hysteresis: u8,
    pub per_key: HashMap<u16, u8>,
    pub hold_ms: Ms,
    pub hold_ms_per_key: HashMap<u16, Ms>,
}

impl Default for AnalogTiming {
    fn default() -> Self {
        AnalogTiming { hysteresis: DEFAULT_ANALOG_HYSTERESIS, per_key: HashMap::new(), hold_ms: DEFAULT_ANALOG_HOLD_MS, hold_ms_per_key: HashMap::new() }
    }
}

impl AnalogTiming {
    fn for_key(&self, code: u16) -> u8 {
        self.per_key.get(&code).copied().unwrap_or(self.hysteresis)
    }

    fn hold_ms_for_key(&self, code: u16) -> Ms {
        self.hold_ms_per_key.get(&code).copied().unwrap_or(self.hold_ms)
    }
}

#[derive(Clone, Debug)]
pub struct DeviceScope {
    pub selector: BindingSelector,
    pub keybinds: Vec<Keybind>,
    pub gestures: Vec<GestureBinding>,
    pub analog: Vec<AnalogBinding>,
    pub pointer: Vec<PointerBinding>,
    /// This device's `[modifiers.device."..."]` roles: key code -> modifier bit.
    pub modifiers: HashMap<u16, u8>,
    /// The `also` real modifier of those roles that have one.
    pub modifier_also: HashMap<u16, u16>,
    /// `[typing]` entries: key code -> its behavior, or None where the key is
    /// explicitly plain (shadows a typing entry from a table below).
    pub typing: HashMap<u16, Option<TypingSpec>>,
    /// Plain chords' evdev key codes (chord text, code), to warn about the
    /// ones a gesture role shadows; not consulted at runtime.
    pub plain_keys: Vec<(String, u16)>,
}

/// The global table's counterpart of [`DeviceScope`] beyond `Config::keybinds`.
#[derive(Clone, Debug, Default)]
pub struct GlobalTables {
    pub gestures: Vec<GestureBinding>,
    pub analog: Vec<AnalogBinding>,
    pub analog_timing: AnalogTiming,
    pub pointer: Vec<PointerBinding>,
    pub plain_keys: Vec<(String, u16)>,
    pub typing: HashMap<u16, Option<TypingSpec>>,
}

/// A named set of bindings and remaps laid over the defaults; see `layers.rs`
/// for activation and precedence.
#[derive(Clone, Debug)]
pub struct Layer {
    pub name: String,
    pub priority: i32,
    /// Keys this layer does not bind go straight to the client: lower layers,
    /// the default bindings, and their gesture and modifier roles are skipped.
    pub passthrough: bool,
    /// Automatic activation: any entry matching the focused window turns the
    /// layer on. Empty means manual only.
    pub when: Vec<crate::config::WindowMatcher>,
    /// Device tables most specific first, then the layer's own table (`Any`).
    pub scopes: Vec<DeviceScope>,
    /// Remaps stack over the defaults even under `passthrough`: a remap is
    /// part of the key, not a binding.
    pub remap: crate::remap::RemapConfig,
}

const MAX_LAYERS: usize = 64;
const MAX_SCOPES_PER_LAYER: usize = 64;
const LAYER_SCOPE_BASE: u32 = 0x4000;

fn layer_scope_id(layer: usize, scope: usize) -> u32 {
    LAYER_SCOPE_BASE + (layer * MAX_SCOPES_PER_LAYER + scope) as u32
}

/// A device selector with its long-tap and double-tap overrides.
type DeviceTiming = (BindingSelector, Option<Ms>, Option<Ms>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureTiming {
    pub long_tap_ms: Ms,
    pub double_tap_ms: Ms,
    /// Finger and continuous scrolling: distance that counts as one wheel notch.
    pub scroll_distance: u32,
    per_key: HashMap<u16, (Option<Ms>, Option<Ms>)>,
    /// `[gestures.device."..."]` overrides, most specific selector first.
    per_device: Vec<DeviceTiming>,
}

impl Default for GestureTiming {
    fn default() -> Self {
        GestureTiming {
            long_tap_ms: DEFAULT_LONG_TAP_MS,
            double_tap_ms: DEFAULT_DOUBLE_TAP_MS,
            scroll_distance: DEFAULT_SCROLL_DISTANCE,
            per_key: HashMap::new(),
            per_device: Vec::new(),
        }
    }
}

impl GestureTiming {
    pub fn new(
        long_tap_ms: Ms,
        double_tap_ms: Ms,
        scroll_distance: u32,
        per_key: HashMap<u16, (Option<Ms>, Option<Ms>)>,
        mut per_device: Vec<(String, BindingSelector, Option<Ms>, Option<Ms>)>,
    ) -> Self {
        per_device.sort_by(|a, b| a.1.rank().cmp(&b.1.rank()).then_with(|| a.0.cmp(&b.0)));
        let per_device = per_device.into_iter().map(|(_, s, l, d)| (s, l, d)).collect();
        GestureTiming { long_tap_ms, double_tap_ms, scroll_distance, per_key, per_device }
    }

    /// Per field: the key's own override, else the first matching device
    /// table that sets it, else the global value.
    pub(crate) fn for_key(&self, facts: Option<&DeviceFacts>, code: u16) -> (Ms, Ms) {
        let (long, double) = self.per_key.get(&code).copied().unwrap_or_default();
        let device = |pick: fn(&DeviceTiming) -> Option<Ms>| {
            facts.and_then(|f| self.per_device.iter().filter(|d| d.0.matches(f)).find_map(pick))
        };
        (
            long.or_else(|| device(|d| d.1)).unwrap_or(self.long_tap_ms),
            double.or_else(|| device(|d| d.2)).unwrap_or(self.double_tap_ms),
        )
    }
}

/// Up to three modifier views, held inline so a key lookup allocates nothing.
pub struct ModViews {
    items: [(ModifiersState, u64); 3],
    len: usize,
}

impl ModViews {
    pub fn iter(&self) -> std::slice::Iter<'_, (ModifiersState, u64)> {
        self.items[..self.len].iter()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.len
    }
}

/// Everything beyond the global `[keybinds]` chords.
#[derive(Clone, Debug, Default)]
pub struct InputBindings {
    /// Most specific selector first; ties by selector text.
    pub devices: Vec<DeviceScope>,
    pub global_gestures: Vec<GestureBinding>,
    pub global_analog: Vec<AnalogBinding>,
    pub global_pointer: Vec<PointerBinding>,
    pub mods: VirtualMods,
    pub timing: GestureTiming,
    pub analog_timing: AnalogTiming,
    pub typing_timing: TypingTiming,
    global_typing: HashMap<u16, Option<TypingSpec>>,
    /// Defined layers, sorted by name; the index is a layer's identity.
    layers: Vec<Layer>,
    /// Indices into `layers`, highest precedence first.
    active: Vec<usize>,
    gesture_keys: HashSet<u16>,
    analog_keys: HashSet<u16>,
    has_pointer: bool,
    has_typing: bool,
    layer_infos: std::rc::Rc<[crate::layers::LayerInfo]>,
    watches_identity: bool,
}

fn pack(scope: u32, index: usize) -> u32 {
    scope << 16 | index as u32
}

/// Warnings for plain chords bound on a key a gesture role owns: the key is
/// consumed by the gesture engine before chords are matched, so they never fire.
pub fn shadowed_chord_warnings(table: &str, plain: &[(String, u16)], roles: &HashSet<u16>) -> Vec<String> {
    plain
        .iter()
        .filter(|(_, code)| roles.contains(code))
        .map(|(chord, _)| {
            format!("{table}: '{chord}' is bound on a gesture key (a gesture binding or [modifiers] role owns it), so it is never consulted; use ':Tap' or drop it")
        })
        .collect()
}

impl InputBindings {
    pub fn new(
        mut devices: Vec<(String, DeviceScope)>,
        global: GlobalTables,
        mods: VirtualMods,
        timing: GestureTiming,
        typing_timing: TypingTiming,
        mut layers: Vec<Layer>,
        problems: &mut Vec<String>,
    ) -> InputBindings {
        devices.sort_by(|a, b| a.1.selector.rank().cmp(&b.1.selector.rank()).then_with(|| a.0.cmp(&b.0)));
        let names: Vec<String> = devices.iter().map(|(n, _)| n.clone()).collect();
        let devices: Vec<DeviceScope> = devices.into_iter().map(|(_, scope)| scope).collect();
        let GlobalTables { gestures: global_gestures, analog: global_analog, pointer: global_pointer, plain_keys, typing: global_typing, analog_timing } = global;
        for g in std::iter::once(&global_gestures).chain(devices.iter().map(|d| &d.gestures)) {
            if g.len() > MAX_BINDINGS_PER_SCOPE {
                problems.push("more than 65535 gesture bindings in one table; the rest are ignored".to_string());
            }
        }
        let global_roles: HashSet<u16> = global_gestures.iter().map(|g| g.code).chain(mods.by_key.keys().copied()).collect();
        problems.extend(shadowed_chord_warnings("keybinds", &plain_keys, &global_roles));
        for (name, scope) in names.iter().zip(&devices) {
            let roles: HashSet<u16> = global_roles
                .iter()
                .copied()
                .chain(scope.gestures.iter().map(|g| g.code))
                .chain(scope.modifiers.keys().copied())
                .collect();
            problems.extend(shadowed_chord_warnings(&format!("keybinds.device.\"{name}\""), &scope.plain_keys, &roles));
        }
        if layers.len() > MAX_LAYERS {
            problems.push(format!("more than {MAX_LAYERS} layers; the rest are ignored"));
            layers.truncate(MAX_LAYERS);
        }
        for layer in &mut layers {
            if layer.scopes.len() > MAX_SCOPES_PER_LAYER {
                problems.push(format!("layer '{}': more than {MAX_SCOPES_PER_LAYER} tables; the rest are ignored", layer.name));
                layer.scopes.truncate(MAX_SCOPES_PER_LAYER);
            }
            let roles: HashSet<u16> = layer
                .scopes
                .iter()
                .flat_map(|d| d.gestures.iter().map(|g| g.code).chain(d.modifiers.keys().copied()))
                .collect();
            for scope in &layer.scopes {
                problems.extend(shadowed_chord_warnings(&format!("layer.{}.keybinds", layer.name), &scope.plain_keys, &roles));
            }
        }
        let layer_infos = layers
            .iter()
            .map(|l| crate::layers::LayerInfo { name: l.name.clone(), priority: l.priority })
            .collect();
        let watches_identity = layers.iter().any(|l| l.when.iter().any(|m| m.watches_identity()));
        let mut bindings = InputBindings {
            devices,
            global_gestures,
            global_analog,
            global_pointer,
            mods,
            timing,
            analog_timing,
            typing_timing,
            global_typing,
            layers,
            active: Vec::new(),
            gesture_keys: HashSet::new(),
            analog_keys: HashSet::new(),
            has_pointer: false,
            has_typing: false,
            layer_infos,
            watches_identity,
        };
        bindings.recompute_derived();
        bindings
    }

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// Indices into `layers()` of the active layers, highest precedence first.
    pub fn active_layers(&self) -> &[usize] {
        &self.active
    }

    /// Replace the active layer set and refresh what is derived from it.
    pub fn set_active_layers(&mut self, active: Vec<usize>) {
        self.active = active.into_iter().filter(|&i| i < self.layers.len()).collect();
        self.recompute_derived();
    }

    /// Whether any layer's matchers look at app id or title, so a commit may
    /// change the answer.
    pub fn layers_watch_identity(&self) -> bool {
        self.watches_identity
    }

    pub fn layer_infos(&self) -> std::rc::Rc<[crate::layers::LayerInfo]> {
        self.layer_infos.clone()
    }

    /// Layers in force for lookups: the active ones down to and including the
    /// first passthrough layer, and whether that barrier cut off the defaults.
    fn effective_layers(&self) -> (Vec<&Layer>, bool) {
        let mut out = Vec::new();
        for &i in &self.active {
            let layer = &self.layers[i];
            out.push(layer);
            if layer.passthrough {
                return (out, true);
            }
        }
        (out, false)
    }

    /// `gesture_keys` and `has_pointer`, over the scopes currently in force.
    fn recompute_derived(&mut self) {
        let (layers, barrier) = self.effective_layers();
        let mut keys: HashSet<u16> = HashSet::new();
        let mut analog: HashSet<u16> = HashSet::new();
        let mut pointer = false;
        let mut typing = false;
        let mut add = |d: &DeviceScope| {
            typing |= d.typing.values().any(Option::is_some);
            keys.extend(d.gestures.iter().map(|g| g.code).chain(d.modifiers.keys().copied()));
            analog.extend(d.analog.iter().map(|a| a.code));
            pointer |= !d.pointer.is_empty();
        };
        layers.iter().flat_map(|l| l.scopes.iter()).for_each(&mut add);
        if !barrier {
            self.devices.iter().for_each(&mut add);
            keys.extend(self.global_gestures.iter().map(|g| g.code).chain(self.mods.by_key.keys().copied()));
            analog.extend(self.global_analog.iter().map(|a| a.code));
            pointer |= !self.global_pointer.is_empty();
            typing |= self.global_typing.values().any(Option::is_some);
        }
        self.gesture_keys = keys;
        self.analog_keys = analog;
        self.has_pointer = pointer;
        self.has_typing = typing;
    }

    /// First hit walking the active layers (most specific table first inside
    /// each), then the default device tables, then `global`. A passthrough
    /// layer ends the walk: whatever it does not bind is nobody's.
    fn find_in_scopes<'a, T>(
        &'a self,
        facts: Option<&DeviceFacts>,
        pick: impl Fn(&'a DeviceScope) -> Option<T>,
        global: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        for &i in &self.active {
            let layer = &self.layers[i];
            if let Some(hit) = layer.scopes.iter().filter(|s| s.selector.applies_to(facts)).find_map(&pick) {
                return Some(hit);
            }
            if layer.passthrough {
                return None;
            }
        }
        self.devices.iter().filter(|s| s.selector.applies_to(facts)).find_map(pick).or_else(global)
    }

    /// Every table of one kind that applies to `facts`, highest precedence first, with its
    /// packed scope id: layers, then device tables, then global. A passthrough layer ends
    /// the walk.
    fn gather_scopes<'a, T>(
        &'a self,
        facts: Option<&DeviceFacts>,
        pick: impl Fn(&'a DeviceScope) -> &'a Vec<T>,
        global: &'a [T],
    ) -> SmallVec<[(u32, &'a [T]); 8]> {
        let mut scopes: SmallVec<[(u32, &[T]); 8]> = SmallVec::new();
        for &li in &self.active {
            let layer = &self.layers[li];
            for (si, scope) in layer.scopes.iter().enumerate().filter(|(_, s)| s.selector.applies_to(facts)) {
                scopes.push((layer_scope_id(li, si), pick(scope).as_slice()));
            }
            if layer.passthrough {
                return scopes;
            }
        }
        for (i, d) in self.devices.iter().enumerate().filter(|(_, d)| d.selector.applies_to(facts)) {
            scopes.push((i as u32, pick(d).as_slice()));
        }
        scopes.push((GLOBAL_SCOPE, global));
        scopes
    }

    /// The evdev code a key becomes: active layers' remaps first (highest
    /// precedence first), then `base`.
    pub fn resolve_remap(&self, base: &crate::remap::RemapConfig, device: Option<&DeviceIdent>, code: u16) -> u16 {
        self.active
            .iter()
            .find_map(|&i| self.layers[i].remap.lookup(device, code))
            .unwrap_or_else(|| base.resolve(device, code))
    }

    /// Whether any active layer remaps anything.
    pub fn layer_remap_active(&self) -> bool {
        self.active.iter().any(|&i| !self.layers[i].remap.is_empty())
    }

    /// Any pointer binding at all: lets the input path skip pointer matching.
    pub fn has_pointer(&self) -> bool {
        self.has_pointer
    }

    /// Any typing key in force: lets the input path skip the typing stage.
    pub fn has_typing(&self) -> bool {
        self.has_typing
    }

    /// The typing behavior of a key on this device, thresholds resolved: the
    /// first table that mentions it (layers, device tables, global; a
    /// passthrough layer ends the walk), None when plain.
    pub fn typing_key(&self, facts: Option<&DeviceFacts>, code: u16) -> Option<TypingCfg> {
        if !self.has_typing {
            return None;
        }
        let spec = self.find_in_scopes(facts, |scope| scope.typing.get(&code).cloned(), || self.global_typing.get(&code).cloned())?;
        spec.map(|spec| self.typing_timing.cfg(&spec))
    }

    /// Cheap pre-check: is this key a gesture key for any device?
    pub fn is_gesture_key(&self, code: u16) -> bool {
        self.gesture_keys.contains(&code)
    }

    /// The virtual modifier a key acts as on this device: a matching device
    /// table's role first, else the global one.
    #[cfg(test)]
    pub fn modifier_for(&self, facts: Option<&DeviceFacts>, code: u16) -> Option<u8> {
        self.modifier_role(facts, code).map(|(bit, _)| bit)
    }

    /// `modifier_for`, with the role's `also` real modifier.
    pub fn modifier_role(&self, facts: Option<&DeviceFacts>, code: u16) -> Option<(u8, Option<u16>)> {
        self.find_in_scopes(
            facts,
            |scope| scope.modifiers.get(&code).map(|&bit| (bit, scope.modifier_also.get(&code).copied())),
            || self.mods.for_key(code).map(|bit| (bit, self.mods.also_for_key(code))),
        )
    }

    /// The (real modifiers, virtual mask) pairs a binding may be written
    /// against while real modifiers are asserted for virtual ones: as held,
    /// then with the asserted real modifiers hidden (`M5+x`), then with their
    /// virtual bits hidden (`Super+x`). `also` is the engine's active list.
    pub fn mod_views(mods: &ModifiersState, vmask: u64, also: &[(u8, u16)]) -> ModViews {
        let mut views = ModViews { items: [(*mods, vmask); 3], len: 1 };
        if also.is_empty() {
            return views;
        }
        let mut no_real = *mods;
        let mut no_virtual = vmask;
        for &(bit, code) in also {
            match code {
                125 => no_real.logo = false,
                56 => no_real.alt = false,
                29 => no_real.ctrl = false,
                42 => no_real.shift = false,
                _ => {}
            }
            no_virtual &= !(1u64 << bit);
        }
        views.items[1] = (no_real, vmask);
        views.items[2] = (*mods, no_virtual);
        views.len = 3;
        views
    }

    /// The pointer binding a trigger fires: the first device table that binds
    /// it, else the global one. Real and virtual modifiers must match exactly.
    pub fn find_pointer<'a>(
        &'a self,
        facts: Option<&'a DeviceFacts<'a>>,
        trigger: PointerTrigger,
        mods: &ModifiersState,
        vmask: u64,
    ) -> Option<&'a PointerBinding> {
        self.find_in_scopes(
            facts,
            |scope| scope.pointer.iter().find(|b| b.matches(trigger, mods, vmask)),
            || self.global_pointer.iter().find(|b| b.matches(trigger, mods, vmask)),
        )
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
        self.find_in_scopes(
            facts,
            |scope| scope.keybinds.iter().find(|kb| kb.matches(mods, vmask, sym)),
            || global.iter().find(|kb| kb.matches(mods, vmask, sym)),
        )
    }

    /// The gesture setup for a key going down, or None when the key is not a
    /// gesture key for this device (plain typing: never delayed or consumed).
    #[cfg(test)]
    pub fn key_cfg(&self, facts: Option<&DeviceFacts>, code: u16, mods: &ModifiersState, vmask: u64) -> Option<KeyCfg> {
        self.key_cfg_also(facts, code, mods, vmask, &[])
    }

    /// `key_cfg` with asserted `also` modifiers (see `mod_views`).
    #[cfg(test)]
    pub fn key_cfg_also(&self, facts: Option<&DeviceFacts>, code: u16, mods: &ModifiersState, vmask: u64, also: &[(u8, u16)]) -> Option<KeyCfg> {
        self.key_setup(facts, code, mods, vmask, also, false).map(|(cfg, _)| cfg)
    }

    /// `key_cfg_also` plus the depth tiers of a key that has an analog axis
    /// (`axis`). Without an axis, `@N` bindings do not exist for the key. With
    /// one, the plain tap/long/double ids are what the engine waits on (a
    /// qualified id stands in when only qualified bindings exist) and the
    /// tiers say what each really resolves to once the peak is known.
    pub fn key_setup(
        &self,
        facts: Option<&DeviceFacts>,
        code: u16,
        mods: &ModifiersState,
        vmask: u64,
        also: &[(u8, u16)],
        axis: bool,
    ) -> Option<(KeyCfg, DepthTiers)> {
        let views = Self::mod_views(mods, vmask, also);
        if !self.gesture_keys.contains(&code) {
            return None;
        }
        let scopes = self.gather_scopes(facts, |s| &s.gestures, &self.global_gestures);
        let usable = |b: &GestureBinding| b.code == code && (axis || b.depth == 0);
        let declared_here = scopes.iter().any(|(_, g)| g.iter().any(usable));
        let (modifier, also) = self.modifier_role(facts, code).map_or((None, None), |(m, a)| (Some(m), a));
        if !declared_here && modifier.is_none() {
            return None;
        }
        let hits = |gesture: Gesture, qualified: bool| {
            let mut found: SmallVec<[(u8, u32); 4]> = SmallVec::new();
            for (scope, list) in &scopes {
                for (i, b) in list.iter().enumerate().take(MAX_BINDINGS_PER_SCOPE) {
                    if b.gesture == gesture && (b.depth > 0) == qualified && usable(b) && views.iter().any(|(m, v)| b.matches(code, gesture, m, *v)) {
                        found.push((b.depth, pack(*scope, i)));
                    }
                }
            }
            found
        };
        let mut depth_tiers = DepthTiers::default();
        let mut ids = [None; 3];
        for (slot, gesture) in [Gesture::Tap, Gesture::LongTap, Gesture::DoubleTap].into_iter().enumerate() {
            let plain = hits(gesture, false).first().map(|(_, id)| *id);
            if let Some(id) = plain {
                depth_tiers.plain.push((gesture, id));
            }
            let qualified = if axis { hits(gesture, true) } else { SmallVec::new() };
            depth_tiers.tiers.extend(qualified.iter().map(|(depth, binding)| Tier { gesture, depth: *depth, binding: *binding }));
            ids[slot] = plain.or_else(|| qualified.first().map(|(_, id)| *id));
        }
        let (long_tap_ms, double_tap_ms) = self.timing.for_key(facts, code);
        let cfg = KeyCfg { modifier, also, tap: ids[0], long_tap: ids[1], double_tap: ids[2], long_tap_ms, double_tap_ms, axis };
        Some((cfg, depth_tiers))
    }

    /// Any analog binding on this key code in force for some device.
    pub fn is_analog_key(&self, code: u16) -> bool {
        self.analog_keys.contains(&code)
    }

    /// The actuation points in force for a key: for each (edge, depth) the
    /// first table that binds it, walking layers, device tables, global (a
    /// passthrough layer ends the walk), with the key's hysteresis.
    pub fn analog_points(&self, facts: Option<&DeviceFacts>, code: u16, mods: &ModifiersState, vmask: u64, also: &[(u8, u16)]) -> Vec<Point> {
        if !self.analog_keys.contains(&code) {
            return Vec::new();
        }
        let views = Self::mod_views(mods, vmask, also);
        let scopes = self.gather_scopes(facts, |s| &s.analog, &self.global_analog);
        let hysteresis = self.analog_timing.for_key(code);
        let hold_ms = self.analog_timing.hold_ms_for_key(code);
        let mut points: Vec<Point> = Vec::new();
        for (scope, list) in &scopes {
            for (i, b) in list.iter().enumerate().take(MAX_BINDINGS_PER_SCOPE).filter(|(_, b)| b.code == code) {
                let hit = views.iter().any(|(m, v)| b.matches(m, *v));
                if hit && !points.iter().any(|p| p.edge == b.edge && p.depth == b.depth) {
                    points.push(Point { edge: b.edge, depth: b.depth, hysteresis, hold_ms, binding: pack(*scope, i) });
                }
            }
        }
        points
    }

    /// Every binding in force for a device, highest precedence first, one
    /// entry per (trigger, gesture): what an addon needs to light or label
    /// keys. Pointer bindings are left out.
    pub fn binding_views(&self, global: &[Keybind], facts: Option<&DeviceFacts>) -> Vec<BindingView> {
        let mut out: Vec<BindingView> = Vec::new();
        let mut push = |scope: String, key: String, gesture: &str, actions: &[NavAction]| {
            if !out.iter().any(|b| b.key == key && b.gesture == gesture) {
                out.push(BindingView { scope, key, gesture: gesture.to_owned(), actions: actions.to_vec() });
            }
        };
        let label = |m: ModKey, name: String| {
            let vmods = m.vmods;
            let mut text = String::new();
            for (on, token) in [(m.logo, "Super"), (m.ctrl, "Control"), (m.alt, "Alt"), (m.shift, "Shift")] {
                if on {
                    text.push_str(token);
                    text.push('+');
                }
            }
            for vname in self.mods.names.iter().enumerate().filter(|(bit, _)| vmods >> bit & 1 == 1).map(|(_, n)| n) {
                text.push_str(vname);
                text.push('+');
            }
            text + &name
        };
        let key_text = |code: u16| crate::evdev_keys::key_name(code).map_or_else(|| code.to_string(), str::to_owned);
        let mut add_scope = |scope: &str, keybinds: &[Keybind], gestures: &[GestureBinding], analog: &[AnalogBinding]| {
            for kb in keybinds {
                let (mods, sym) = kb.trigger_parts();
                let name = smithay::input::keyboard::xkb::keysym_get_name(smithay::input::keyboard::xkb::Keysym::new(sym));
                push(scope.to_owned(), label(mods, name), "Chord", &kb.chain);
            }
            for g in gestures {
                let gesture = if g.depth > 0 { format!("{:?}@{}", g.gesture, g.depth) } else { format!("{:?}", g.gesture) };
                push(scope.to_owned(), label(g.mods, key_text(g.code)), &gesture, &g.chain);
            }
            for a in analog {
                let gesture = format!("{}@{}", a.edge.name(), a.depth);
                push(scope.to_owned(), label(a.mods, key_text(a.code)), &gesture, &a.chain);
            }
        };
        for &li in &self.active {
            let layer = &self.layers[li];
            for scope in layer.scopes.iter().filter(|s| s.selector.applies_to(facts)) {
                add_scope(&format!("layer:{}", layer.name), &scope.keybinds, &scope.gestures, &scope.analog);
            }
            if layer.passthrough {
                return out;
            }
        }
        for scope in self.devices.iter().filter(|s| s.selector.applies_to(facts)) {
            add_scope("device", &scope.keybinds, &scope.gestures, &scope.analog);
        }
        add_scope("global", global, &self.global_gestures, &self.global_analog);
        out
    }

    /// The action chain behind a binding id handed out by `analog_points`.
    pub fn analog_chain(&self, id: u32) -> Option<&[NavAction]> {
        let list = match id >> 16 {
            GLOBAL_SCOPE => &self.global_analog,
            scope if scope >= LAYER_SCOPE_BASE => {
                let flat = (scope - LAYER_SCOPE_BASE) as usize;
                &self.layers.get(flat / MAX_SCOPES_PER_LAYER)?.scopes.get(flat % MAX_SCOPES_PER_LAYER)?.analog
            }
            scope => &self.devices.get(scope as usize)?.analog,
        };
        list.get((id & 0xFFFF) as usize).map(|b| b.chain.as_slice())
    }

    /// The action chain behind a binding id handed out by `key_cfg`.
    pub fn gesture_chain(&self, id: u32) -> Option<&[NavAction]> {
        let list = match id >> 16 {
            GLOBAL_SCOPE => &self.global_gestures,
            scope if scope >= LAYER_SCOPE_BASE => {
                let flat = (scope - LAYER_SCOPE_BASE) as usize;
                &self.layers.get(flat / MAX_SCOPES_PER_LAYER)?.scopes.get(flat % MAX_SCOPES_PER_LAYER)?.gestures
            }
            scope => &self.devices.get(scope as usize)?.gestures,
        };
        list.get((id & 0xFFFF) as usize).map(|b| b.chain.as_slice())
    }
}

#[cfg(test)]
#[path = "input_bindings_tests.rs"]
mod tests;

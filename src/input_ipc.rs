//! What the rubixInput app needs over IPC beyond the read-only calls: a device's
//! schematic, a key's editable binding rows, writes through `config_writeback`,
//! next-key capture and a rate-limited live key/depth stream.
//!
//! Row building and writes reuse the learn overlay's pure logic (`learn_rows`,
//! `learn::chain_value`, `config_writeback`); this module adds the request-shaped
//! views and the compositor-side state. The app never grabs input: a capture
//! swallows exactly one press, and nothing else changes.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use smithay::backend::input::KeyState;
use smithay::input::keyboard::xkb;
use smithay::input::keyboard::Keycode;

use crate::config_writeback::{apply_to_file, apply_to_new_file, camel_case, file_stem, Edit, WritebackError};
use crate::device_profile::{suggest_profile, AxisData, DeviceKind, DeviceProfile, KeyShape, ProfileData};
use crate::evdev_keys::{key_code, key_name};
use crate::input::NavAction;
use crate::input_bindings::{device_facts, BindingSelector};
use crate::learn::{chain_value, Param, ACTIONS};
use crate::learn_rows::{self, Group, KeySel, Row};
use crate::learn_runtime::{entry_kind, global_entry_table, lookup};
use crate::state::RubixState;

pub(crate) const CAPTURE_DEFAULT_MS: u64 = 15_000;
const CAPTURE_MAX_MS: u64 = 60_000;
/// A persistent capture ends after this long without a press.
const CAPTURE_PERSISTENT_IDLE_MS: u64 = 300_000;
const DEPTH_MIN_GAP: Duration = Duration::from_millis(16);
/// Wheel events closer together than this belong to one capture.
const SCROLL_BURST: Duration = Duration::from_millis(250);

// ---- action catalog ----

#[derive(Serialize)]
pub(crate) struct ActionView {
    name: &'static str,
    /// `none`, `text` or `device` (a `DeviceControl`: pick a device, a control and a value).
    param: &'static str,
    prompt: Option<&'static str>,
}

/// Every action the overlay offers, plus `Spawn`.
pub(crate) fn action_catalog() -> Vec<ActionView> {
    let mut out = vec![ActionView { name: "Spawn", param: "text", prompt: Some("Command to run") }];
    out.extend(ACTIONS.iter().map(|(name, param)| match param {
        Param::None => ActionView { name, param: "none", prompt: None },
        Param::Text(prompt) => ActionView { name, param: "text", prompt: Some(prompt) },
        Param::Device => ActionView { name, param: "device", prompt: None },
    }));
    out
}

// ---- device schematic ----

#[derive(Serialize)]
pub(crate) struct SchematicKey {
    key: String,
    code: u16,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    shape: KeyShape,
    label: Option<String>,
    /// The profile maps an analog axis to this key.
    analog: bool,
}

#[derive(Serialize)]
pub(crate) struct SchematicView {
    device: u32,
    name: String,
    profile: Option<String>,
    kind: Option<DeviceKind>,
    keys: Vec<SchematicKey>,
}

fn schematic_keys(profile: &DeviceProfile) -> Vec<SchematicKey> {
    profile
        .keys
        .iter()
        .map(|k| SchematicKey {
            key: k.key.clone(),
            code: k.code,
            x: k.x,
            y: k.y,
            w: k.w,
            h: k.h,
            shape: k.shape,
            label: k.label.clone(),
            analog: profile.axes.iter().any(|a| a.key_code == k.code),
        })
        .collect()
}

#[derive(Serialize)]
pub(crate) struct DeviceProfileView {
    device: u32,
    /// The profile in force; null when the device has none.
    profile: Option<ProfileData>,
    /// `builtin`, the user file's path, or null with no profile.
    source: Option<String>,
    /// A built-in profile exists for this device (what "reset" falls back to).
    builtin: bool,
    /// A starting point when there is no profile: the keys seen so far.
    suggested: Option<ProfileData>,
    /// Every key name a profile may use, for client-side validation.
    key_names: Vec<&'static str>,
}

/// File stem for a saved profile: the request's `file`, else the file already in force, else the camelCase name.
fn profile_stem(file: Option<&str>, current: Option<&Path>, name: &str) -> Result<String, String> {
    if let Some(f) = file {
        return file_stem(f).ok_or_else(|| format!("'{f}' is not a usable file name"));
    }
    let existing = current.and_then(|p| p.file_stem()).and_then(|s| s.to_str());
    Ok(existing.map_or_else(|| camel_case(name), str::to_owned))
}

// ---- key rows ----

#[derive(Serialize)]
pub(crate) struct SourceView {
    table: Vec<String>,
    key: String,
    /// Relative to the config directory.
    file: String,
}

#[derive(Serialize)]
pub(crate) struct RowView {
    group: Group,
    /// The TOML key to write for this slot.
    trigger: String,
    chord: String,
    scope: String,
    summary: String,
    source: Option<SourceView>,
    editable: bool,
    shadowed: bool,
    /// The entry's raw value as JSON (an action, an array chain, or a table).
    value: Option<serde_json::Value>,
    /// False when the binding cannot fire from this device's key; `note` says why.
    reachable: bool,
    note: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ScopeView {
    label: String,
    table: Vec<String>,
    typing: Vec<String>,
    modifiers: Vec<String>,
    remap: Vec<String>,
    /// False for tables under a passthrough layer: bindings there are switched off.
    visible: bool,
    /// The file holding `table`, when it exists yet.
    file: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct AnalogView {
    hold_ms: u64,
    hold_ms_overridden: bool,
    hysteresis: u8,
    hysteresis_overridden: bool,
}

#[derive(Serialize)]
pub(crate) struct KeyBindingsView {
    device: Option<u32>,
    physical: String,
    key: String,
    button: bool,
    axis: bool,
    rows: Vec<RowView>,
    scopes: Vec<ScopeView>,
    analog: Option<AnalogView>,
    /// Every declared virtual modifier name (lowercase), for building chord triggers.
    modifiers: Vec<String>,
}

/// Why plain `Key` chords of a key cannot fire on this device, if they cannot: a key the
/// gesture recognizer owns (it has gesture bindings or a modifier role there) never reaches
/// the chord matcher, and a key remapped away never produces its own name.
fn chord_note(key: &str, gesture_owned: bool, remapped_to: Option<&str>) -> Option<String> {
    if let Some(to) = remapped_to {
        return Some(format!("{key} is remapped to {to} on this device"));
    }
    gesture_owned.then(|| format!("{key} on this device is handled by its gestures"))
}

fn row_view(row: Row, raw: &toml::Table, chord_note: Option<&str>) -> RowView {
    let unreachable = row.group == Group::Chord && chord_note.is_some();
    let value = row
        .current
        .as_ref()
        .or_else(|| row.source.as_ref().and_then(|s| lookup(raw, &s.table, &s.key)))
        .and_then(|v| serde_json::to_value(v).ok());
    RowView {
        group: row.group,
        trigger: row.trigger,
        chord: row.chord,
        scope: row.scope,
        summary: row.summary,
        source: row.source.map(|s| SourceView { table: s.table, key: s.key, file: s.file.display().to_string() }),
        editable: row.editable,
        shadowed: row.shadowed,
        value,
        reachable: !unreachable,
        note: if unreachable { chord_note.map(str::to_owned) } else { None },
    }
}

// ---- writes ----

/// Where an existing binding lives, as `get_key_bindings` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    pub table: Vec<String>,
    pub file: String,
}

#[derive(Serialize)]
pub(crate) struct NeedsFile {
    suggested: String,
}

#[derive(Serialize)]
pub(crate) struct WriteReport {
    ok: bool,
    message: String,
    /// Relative to the config directory.
    file: Option<String>,
    /// Config problems found when the written config was loaded again.
    problems: Vec<String>,
    /// The write has nowhere to go yet: resend with `new_file` set to a file stem.
    needs_file: Option<NeedsFile>,
}

impl WriteReport {
    fn failed(message: String) -> Self {
        WriteReport { ok: false, message, file: None, problems: Vec::new(), needs_file: None }
    }

    fn needs_file(suggested: String) -> Self {
        WriteReport { ok: false, message: "no file holds this device's table yet".to_owned(), file: None, problems: Vec::new(), needs_file: Some(NeedsFile { suggested }) }
    }
}

/// `file` (relative to the config directory) as a path; anything that could leave
/// the directory or is not a `.toml` file is refused.
fn config_path(dir: &Path, file: &str) -> Result<PathBuf, String> {
    let rel = Path::new(file);
    let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
    if !plain || rel.extension().is_none_or(|e| e != "toml") {
        return Err(format!("'{file}' is not a .toml path inside the config directory"));
    }
    Ok(dir.join(rel))
}

fn analog_table(key: &str) -> Vec<String> {
    ["analog", "key", key].iter().map(|s| s.to_string()).collect()
}

// ---- capture and stream ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptureStatus {
    Captured,
    Timeout,
    Cancelled,
}

#[derive(Clone, Serialize)]
pub(crate) struct CaptureOutcome {
    status: CaptureStatus,
    device: Option<u32>,
    /// The key as pressed (what the device's schematic names).
    physical: Option<String>,
    /// The key after remapping (what bindings name).
    key: Option<String>,
    /// The keysym name of the key unmodified, for chords written with keysyms.
    sym: Option<String>,
    button: bool,
    /// Modifiers held at the press: real ones (`Super`, `Control`, `Alt`, `Shift`) then virtual names.
    modifiers: Vec<String>,
}

impl CaptureOutcome {
    fn bare(status: CaptureStatus) -> Self {
        CaptureOutcome { status, device: None, physical: None, key: None, sym: None, button: false, modifiers: Vec::new() }
    }
}

/// A live input line pushed to `subscribe_input` clients as `{"type":"input","event":...}`.
#[derive(Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum InputEvt {
    Key { device: Option<u32>, key: String, code: u16, pressed: bool },
    Depth { device: Option<u32>, key: String, code: u16, depth: u8 },
}

/// One client's `subscribe_input` choice, plus the state its rate limit needs.
#[derive(Default)]
pub(crate) struct InputSub {
    pub devices: HashSet<u32>,
    /// The key whose depth to stream: logical device id (0 for none) and evdev code.
    pub depth: Option<(u32, u16)>,
    last_depth: Option<Instant>,
    pending: Option<InputEvt>,
}

impl InputSub {
    pub(crate) fn new(devices: HashSet<u32>, depth: Option<(u32, u16)>) -> Self {
        InputSub { devices, depth, ..Default::default() }
    }

    pub(crate) fn active(&self) -> bool {
        !self.devices.is_empty() || self.depth.is_some()
    }

    /// The line to send for `evt`, if this client wants it now. Depth is limited to one
    /// line per `DEPTH_MIN_GAP`, keeping the latest sample; 0 and 100 always go out so a
    /// press's end and bottom are never dropped.
    pub(crate) fn route(&mut self, evt: &InputEvt, now: Instant) -> Option<InputEvt> {
        match evt {
            InputEvt::Key { device, .. } => device.is_some_and(|d| self.devices.contains(&d)).then(|| evt.clone()),
            InputEvt::Depth { device, code, depth, .. } => {
                if self.depth != Some((device.unwrap_or(0), *code)) {
                    return None;
                }
                let due = self.last_depth.is_none_or(|t| now.duration_since(t) >= DEPTH_MIN_GAP);
                if due || matches!(depth, 0 | 100) {
                    self.last_depth = Some(now);
                    self.pending = None;
                    Some(evt.clone())
                } else {
                    self.pending = Some(evt.clone());
                    None
                }
            }
        }
    }

    /// A held-back depth sample whose gap has passed.
    pub(crate) fn flush(&mut self, now: Instant) -> Option<InputEvt> {
        let due = self.last_depth.is_none_or(|t| now.duration_since(t) >= DEPTH_MIN_GAP);
        if !due {
            return None;
        }
        let evt = self.pending.take()?;
        self.last_depth = Some(now);
        Some(evt)
    }
}

struct Capture {
    client: u64,
    /// Peer pid of the arming client's IPC socket, to recognize clicks on its own window.
    pid: Option<u32>,
    deadline: Instant,
    /// Keeps capturing after each press, until cancelled; `deadline` is then an idle limit.
    persistent: bool,
    /// Modifier keys (real, or with a `[modifiers]` role) pass through so they can be held for the press.
    chord: bool,
}

/// The compositor-side state for all of the above.
#[derive(Default)]
pub(crate) struct InputIpc {
    capture: Option<Capture>,
    /// Keys whose press a capture swallowed, so their release is swallowed too.
    held: HashSet<(Option<u32>, u16)>,
    /// A real modifier press a non-chord capture swallowed but has not yet resolved.
    pending_mod: Option<PendingMod>,
    last_scroll: Option<Instant>,
    pub(crate) results: Vec<(u64, CaptureOutcome)>,
    pub(crate) events: Vec<InputEvt>,
    /// Union of what subscribers want, refreshed every loop cycle (see main.rs).
    key_devices: HashSet<u32>,
    depth_watch: HashSet<(u32, u16)>,
}

impl InputIpc {
    pub(crate) fn set_watch(&mut self, key_devices: HashSet<u32>, depth_watch: HashSet<(u32, u16)>) {
        self.key_devices = key_devices;
        self.depth_watch = depth_watch;
    }

    fn finish(&mut self, status: CaptureStatus) {
        self.pending_mod = None;
        if let Some(c) = self.capture.take() {
            self.results.push((c.client, CaptureOutcome::bare(status)));
        }
    }
}

/// A swallowed modifier press waiting to see whether a non-modifier key follows it.
struct PendingMod {
    device: Option<u32>,
    code: u16,
    at: Instant,
    /// What capturing the modifier itself reports, built at its press.
    outcome: CaptureOutcome,
}

/// How long after a modifier press a non-modifier key still counts as the same combo.
const COMBO_WINDOW: Duration = Duration::from_millis(60);

#[derive(Debug, PartialEq, Eq)]
enum PressStep {
    /// Swallow it as a new pending modifier.
    Defer,
    /// Swallow it; the pending modifier stays pending.
    Hold,
    /// Capture it now; any pending modifier is already in the xkb state.
    Capture,
    /// Capture the pending modifier itself, then handle this press again.
    ResolveFirst,
}

/// `pending` is the device and age of the pending modifier, if any.
fn press_step(pending: Option<(Option<u32>, Duration)>, device: Option<u32>, is_modifier: bool) -> PressStep {
    match (pending, is_modifier) {
        (None, true) => PressStep::Defer,
        (None, false) => PressStep::Capture,
        (Some((d, _)), true) if d == device => PressStep::Hold,
        (Some(_), true) => PressStep::ResolveFirst,
        (Some((d, age)), false) if d == device && age <= COMBO_WINDOW => PressStep::Capture,
        (Some(_), false) => PressStep::ResolveFirst,
    }
}

const KEY_ESC: u16 = 1;
const BTN_LEFT: u16 = 0x110;

/// evdev codes of the left and right Control, Shift, Alt and Super keys.
const REAL_MODIFIER_CODES: [u16; 8] = [29, 97, 42, 54, 56, 100, 125, 126];

fn vt_chord(code: u16, mods: &smithay::input::keyboard::ModifiersState) -> bool {
    // F1..F10 and F11/F12: Control+Alt+Fn switches VT, which must stay reachable.
    mods.ctrl && mods.alt && matches!(code, 59..=68 | 87 | 88)
}

impl RubixState {
    // ---- reads ----

    pub(crate) fn ipc_schematic(&self, device: u32) -> Result<SchematicView, String> {
        let d = self.devices.get(device).ok_or_else(|| format!("no device {device}"))?;
        let profile = self.device_profiles.find(d.vendor, d.product, &d.name);
        Ok(SchematicView {
            device,
            name: profile.map_or_else(|| d.name.clone(), |p| p.name.clone()),
            profile: profile.map(|p| p.name.clone()),
            kind: profile.map(|p| p.kind),
            keys: profile.map(schematic_keys).unwrap_or_default(),
        })
    }

    pub(crate) fn ipc_device_profile(&self, device: u32) -> Result<DeviceProfileView, String> {
        let d = self.devices.get(device).ok_or_else(|| format!("no device {device}"))?;
        let profile = self.device_profiles.find(d.vendor, d.product, &d.name);
        let builtin = self.device_profiles.builtin_for(d.vendor, d.product, &d.name).is_some();
        let suggested = profile.is_none().then(|| {
            let keys: Vec<String> = d.seen_keys.iter().filter_map(|c| key_name(*c)).map(str::to_owned).collect();
            suggest_profile(&d.name, d.vendor, d.product, &keys, d.keyboard, d.pointer)
        });
        Ok(DeviceProfileView {
            device,
            profile: profile.map(ProfileData::from_profile),
            source: profile.map(|p| p.path.as_ref().map_or_else(|| "builtin".to_owned(), |p| p.display().to_string())),
            builtin,
            suggested,
            key_names: crate::evdev_keys::key_names(),
        })
    }

    pub(crate) fn ipc_key_bindings(&self, device: Option<u32>, physical: &str, key: Option<&str>, sym: Option<&str>, button: bool) -> Result<KeyBindingsView, String> {
        if device.is_some_and(|id| self.devices.get(id).is_none()) {
            return Err(format!("no device {}", device.unwrap_or(0)));
        }
        if physical == learn_rows::SCROLL_KEY {
            return self.ipc_scroll_bindings(device);
        }
        let physical_code = key_code(physical).ok_or_else(|| format!("unknown key '{physical}'"))?;
        let code = match key {
            Some(k) => key_code(k).ok_or_else(|| format!("unknown key '{k}'"))?,
            None => physical_code,
        };
        let (_, raw, prov) = crate::config::load_raw_sources().ok_or("there is no config directory to read bindings from")?;
        let facts = device_facts(&self.devices, device);
        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
        let layers = self.active_layer_refs();
        let name = key_name(code).map_or_else(|| code.to_string(), str::to_owned);
        let axis = !button && device.and_then(|id| self.devices.get(id)).is_some_and(|d| d.nodes.iter().any(|n| self.key_has_axis(Some(n), physical_code)));
        let sel = KeySel { physical: physical_code, code, key_name: &name, sym_name: sym, button, axis };
        let remapped_to = (!button && key.is_none())
            .then(|| {
                let d = device.and_then(|id| self.devices.get(id));
                let to = self.config.bindings.resolve_remap(&self.config.remap, d.map(|d| d.ident()).as_ref(), physical_code);
                (to != physical_code).then(|| key_name(to).map_or_else(|| to.to_string(), str::to_owned))
            })
            .flatten();
        let gesture_owned = !button
            && self.config.bindings.key_setup(facts.as_ref(), code, &smithay::input::keyboard::ModifiersState::default(), 0, &[], axis).is_some();
        let note = chord_note(&name, gesture_owned, remapped_to.as_deref());
        let rows = learn_rows::build_rows(&raw, &prov, &layers, &applies, &sel).into_iter().map(|r| row_view(r, &raw, note.as_deref())).collect();
        let scopes = self.scope_views(&raw, &prov, &layers, &applies);
        let timing = &self.config.bindings.analog_timing;
        let analog = axis.then(|| AnalogView {
            hold_ms: timing.hold_ms_per_key.get(&code).copied().unwrap_or(timing.hold_ms),
            hold_ms_overridden: timing.hold_ms_per_key.contains_key(&code),
            hysteresis: timing.per_key.get(&code).copied().unwrap_or(timing.hysteresis),
            hysteresis_overridden: timing.per_key.contains_key(&code),
        });
        Ok(KeyBindingsView { device, physical: physical.to_owned(), key: name, button, axis, rows, scopes, analog, modifiers: self.config.bindings.mods.names().to_vec() })
    }

    /// The wheel's rows: a button-like key with only pointer rows.
    fn ipc_scroll_bindings(&self, device: Option<u32>) -> Result<KeyBindingsView, String> {
        let id = device.ok_or("the scroll wheel belongs to a device")?;
        let horizontal = self.devices.get(id).ok_or_else(|| format!("no device {id}"))?.hwheel;
        let (_, raw, prov) = crate::config::load_raw_sources().ok_or("there is no config directory to read bindings from")?;
        let facts = device_facts(&self.devices, device);
        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
        let layers = self.active_layer_refs();
        let rows = learn_rows::build_scroll_rows(&raw, &prov, &layers, &applies, horizontal).into_iter().map(|r| row_view(r, &raw, None)).collect();
        let scopes = self.scope_views(&raw, &prov, &layers, &applies);
        let name = learn_rows::SCROLL_KEY.to_owned();
        Ok(KeyBindingsView { device, physical: name.clone(), key: name, button: true, axis: false, rows, scopes, analog: None, modifiers: self.config.bindings.mods.names().to_vec() })
    }

    fn scope_views(&self, raw: &toml::Table, prov: &learn_rows::Provenance, layers: &[learn_rows::LayerRef], applies: &dyn Fn(&str) -> bool) -> Vec<ScopeView> {
        let chain = learn_rows::scope_chain_full(raw, layers, applies);
        chain
            .scopes
            .iter()
            .enumerate()
            .map(|(i, s)| ScopeView {
                label: s.label.clone(),
                table: s.table.clone(),
                typing: s.typing.clone(),
                modifiers: s.modifiers.clone(),
                remap: s.remap.clone(),
                visible: i < chain.visible,
                file: prov.get(&s.table.join(".")).map(|f| f.display().to_string()),
            })
            .collect()
    }

    // ---- writes ----

    /// Read the written config back as the compositor would load it, for the problems it reports.
    fn config_problems() -> Vec<String> {
        crate::config::take_config_diagnostics();
        let _ = crate::config::Config::load();
        crate::config::take_config_diagnostics()
    }

    fn settled(res: Result<(), WritebackError>, file: String, message: String) -> WriteReport {
        match res {
            Ok(()) => WriteReport { ok: true, message, file: Some(file), problems: Self::config_problems(), needs_file: None },
            Err(e) => WriteReport::failed(format!("could not write {file}: {e}")),
        }
    }

    fn device_stem(&self, device: Option<u32>, fallback: &str) -> String {
        device.and_then(|id| self.devices.get(id)).map_or_else(|| fallback.to_owned(), |d| camel_case(&d.name))
    }

    pub(crate) fn ipc_set_binding(&self, device: Option<u32>, trigger: &str, actions: &[NavAction], target: Option<Target>, new_file: Option<&str>) -> Result<WriteReport, String> {
        if learn_rows::parse_trigger(trigger).is_none() {
            return Err(format!("'{trigger}' is not a trigger"));
        }
        let value = chain_value(actions).ok_or("actions is empty")?;
        let (dir, raw, prov) = crate::config::load_raw_sources().ok_or("there is no config directory to write to")?;
        if let Some(t) = target {
            let value = learn_rows::keep_description(lookup(&raw, &t.table, trigger), value);
            let res = apply_to_file(&config_path(&dir, &t.file)?, &t.table, &Edit::Set { key: trigger, value: &value }).map(|_| ());
            return Ok(Self::settled(res, t.file.clone(), format!("Saved {trigger} in {}", t.file)));
        }
        let facts = device_facts(&self.devices, device);
        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
        let found = match device {
            Some(_) => learn_rows::device_table(&raw, &prov, &applies),
            None => learn_rows::global_table(&prov),
        };
        if let Some((table, file)) = found {
            let res = apply_to_file(&dir.join(&file), &table, &Edit::Set { key: trigger, value: &value }).map(|_| ());
            let shown = file.display().to_string();
            return Ok(Self::settled(res, shown.clone(), format!("Saved {trigger} in {shown}")));
        }
        let Some(stem) = new_file else {
            return Ok(WriteReport::needs_file(self.device_stem(device, "keybinds")));
        };
        let stem = file_stem(stem).ok_or("new_file is not a usable file name")?;
        let (table, header) = match device.and_then(|id| self.devices.get(id)) {
            Some(d) => (
                vec!["keybinds".to_owned(), "device".to_owned(), format!("{:04x}:{:04x}", d.vendor, d.product)],
                format!("Bindings for {}. Created by rubixInput.", d.name),
            ),
            None => (vec!["keybinds".to_owned()], "Global bindings. Created by rubixInput.".to_owned()),
        };
        let res = apply_to_new_file(&dir, &stem, &header, &table, &Edit::Set { key: trigger, value: &value });
        Ok(Self::settled_new(res, &dir, trigger))
    }

    fn settled_new(res: Result<PathBuf, WritebackError>, dir: &Path, trigger: &str) -> WriteReport {
        match res {
            Ok(path) => {
                let file = path.strip_prefix(dir).unwrap_or(&path).display().to_string();
                Self::settled(Ok(()), file.clone(), format!("Saved {trigger} in {file}"))
            }
            Err(e) => WriteReport::failed(format!("could not write: {e}")),
        }
    }

    pub(crate) fn ipc_clear_binding(&self, trigger: &str, target: &Target) -> Result<WriteReport, String> {
        let (dir, _, _) = crate::config::load_raw_sources().ok_or("there is no config directory to write to")?;
        let path = config_path(&dir, &target.file)?;
        Ok(match apply_to_file(&path, &target.table, &Edit::Remove { key: trigger }) {
            Ok(false) => WriteReport { ok: true, message: format!("{trigger} was not set in {}", target.file), file: Some(target.file.clone()), problems: Vec::new(), needs_file: None },
            res => Self::settled(res.map(|_| ()), target.file.clone(), format!("Cleared {trigger} in {}", target.file)),
        })
    }

    pub(crate) fn ipc_set_entry(&self, device: Option<u32>, group: Group, trigger: &str, value: serde_json::Value, target: Option<Target>, new_file: Option<&str>) -> Result<WriteReport, String> {
        if !matches!(group, Group::Remap | Group::Role | Group::Typing) {
            return Err("group must be Remap, Role or Typing".to_owned());
        }
        let value: toml::Value = serde_json::from_value(value).map_err(|e| format!("value: {e}"))?;
        let (dir, raw, prov) = crate::config::load_raw_sources().ok_or("there is no config directory to write to")?;
        if let Some(t) = target {
            let res = apply_to_file(&config_path(&dir, &t.file)?, &t.table, &Edit::Set { key: trigger, value: &value }).map(|_| ());
            return Ok(Self::settled(res, t.file.clone(), format!("Saved {trigger} in {}", t.file)));
        }
        let facts = device_facts(&self.devices, device);
        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
        let found = match device {
            Some(_) => learn_rows::entry_table(&raw, &prov, &applies, group),
            None => learn_rows::global_table(&prov).map(|(_, file)| (global_entry_table(group), file)),
        };
        if let Some((table, file)) = found {
            let res = apply_to_file(&dir.join(&file), &table, &Edit::Set { key: trigger, value: &value }).map(|_| ());
            let shown = file.display().to_string();
            return Ok(Self::settled(res, shown.clone(), format!("Saved {trigger} in {shown}")));
        }
        let Some(stem) = new_file else {
            return Ok(WriteReport::needs_file(self.device_stem(device, "input")));
        };
        let stem = file_stem(stem).ok_or("new_file is not a usable file name")?;
        let (table, header) = match device.and_then(|id| self.devices.get(id)) {
            Some(d) => (
                vec![entry_kind(group).to_owned(), "device".to_owned(), format!("{:04x}:{:04x}", d.vendor, d.product)],
                format!("{} for {}. Created by rubixInput.", entry_kind(group), d.name),
            ),
            None => (global_entry_table(group), "Global input settings. Created by rubixInput.".to_owned()),
        };
        let res = apply_to_new_file(&dir, &stem, &header, &table, &Edit::Set { key: trigger, value: &value });
        Ok(Self::settled_new(res, &dir, trigger))
    }

    /// Write `<config>/devices/<stem>.toml` for a device and reload profiles. Built-ins are compiled in and never touched.
    pub(crate) fn ipc_set_device_profile(&mut self, device: u32, profile: ProfileData, file: Option<&str>) -> Result<WriteReport, String> {
        let d = self.devices.get(device).ok_or_else(|| format!("no device {device}"))?;
        let (vendor, product, dev_name) = (d.vendor, d.product, d.name.clone());
        let problems = profile.problems();
        if !problems.is_empty() {
            return Ok(WriteReport { ok: false, message: "the profile is not valid".to_owned(), file: None, problems, needs_file: None });
        }
        let current = self.device_profiles.find(vendor, product, &dev_name);
        let axes: Vec<AxisData> = profile
            .axes
            .clone()
            .unwrap_or_else(|| current.map(|p| ProfileData::from_profile(p).axes.unwrap_or_default()).unwrap_or_default());
        let current_path = current.and_then(|p| p.path.clone());
        let dir = crate::config::config_dir().ok_or("there is no config directory to write to")?;
        let devices_dir = dir.join("devices");
        let stem = profile_stem(file, current_path.as_deref(), &profile.name)?;
        let path = devices_dir.join(format!("{stem}.toml"));
        let shown = format!("devices/{stem}.toml");
        if path.exists() && current_path.as_deref() != Some(path.as_path()) {
            return Ok(WriteReport::failed(format!("{shown} already exists and is not this device's profile")));
        }
        let text = profile.to_toml(&axes)?;
        let tmp = devices_dir.join(format!(".{stem}.toml.tmp"));
        let written = std::fs::create_dir_all(&devices_dir)
            .and_then(|()| std::fs::write(&tmp, text))
            .and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Ok(WriteReport::failed(format!("could not write {shown}: {e}")));
        }
        let problems = self.reload_device_profiles();
        Ok(WriteReport { ok: true, message: format!("Saved {shown}"), file: Some(shown), problems, needs_file: None })
    }

    /// Remove the user profile in force for a device, falling back to the built-in one.
    pub(crate) fn ipc_delete_device_profile(&mut self, device: u32) -> Result<WriteReport, String> {
        let d = self.devices.get(device).ok_or_else(|| format!("no device {device}"))?;
        let path = self.device_profiles.find(d.vendor, d.product, &d.name).and_then(|p| p.path.clone());
        let Some(path) = path else {
            return Ok(WriteReport::failed("this device has no user profile".to_owned()));
        };
        let in_devices_dir = crate::config::config_dir().is_some_and(|dir| path.parent() == Some(dir.join("devices").as_path()));
        if !in_devices_dir {
            return Ok(WriteReport::failed("the profile is not in the config devices directory".to_owned()));
        }
        let shown = path.file_name().map_or_else(String::new, |n| format!("devices/{}", n.to_string_lossy()));
        if let Err(e) = std::fs::remove_file(&path) {
            return Ok(WriteReport::failed(format!("could not remove {shown}: {e}")));
        }
        let problems = self.reload_device_profiles();
        Ok(WriteReport { ok: true, message: format!("Removed {shown}"), file: Some(shown), problems, needs_file: None })
    }

    /// Set (or, with `value` null, remove) one per-key analog knob in `[analog.key.<key>]`.
    pub(crate) fn ipc_set_analog_knob(&self, key: &str, knob: &str, value: Option<u64>, new_file: Option<&str>) -> Result<WriteReport, String> {
        let code = key_code(key).ok_or_else(|| format!("unknown key '{key}'"))?;
        let name = key_name(code).unwrap_or(key);
        let toml_value = match (knob, value) {
            ("hold_ms", Some(v)) => Some(toml::Value::Integer(i64::try_from(v).map_err(|_| "hold_ms is too large")?)),
            ("hysteresis", Some(v)) if v < u64::from(crate::analog::MAX_DEPTH) => Some(toml::Value::Integer(v as i64)),
            ("hysteresis", Some(_)) => return Err(format!("hysteresis must be below {}", crate::analog::MAX_DEPTH)),
            ("hold_ms" | "hysteresis", None) => None,
            _ => return Err("knob must be hold_ms or hysteresis".to_owned()),
        };
        let (dir, _, prov) = crate::config::load_raw_sources().ok_or("there is no config directory to write to")?;
        let table = analog_table(name);
        let holder = [table.join("."), "analog".to_owned()].iter().find_map(|k| prov.get(k).cloned());
        let Some(value) = toml_value else {
            let Some(file) = holder else {
                return Ok(WriteReport { ok: true, message: format!("{knob} was not set for {name}"), file: None, problems: Vec::new(), needs_file: None });
            };
            let shown = file.display().to_string();
            let res = apply_to_file(&dir.join(&file), &table, &Edit::Remove { key: knob }).map(|_| ());
            return Ok(Self::settled(res, shown.clone(), format!("Cleared {knob} for {name} in {shown}")));
        };
        let edit = Edit::Set { key: knob, value: &value };
        let file = holder.or_else(|| learn_rows::global_table(&prov).map(|(_, f)| f));
        if let Some(file) = file {
            let shown = file.display().to_string();
            let res = apply_to_file(&dir.join(&file), &table, &edit).map(|_| ());
            return Ok(Self::settled(res, shown.clone(), format!("Saved {knob} for {name} in {shown}")));
        }
        let Some(stem) = new_file else {
            return Ok(WriteReport::needs_file("analog".to_owned()));
        };
        let stem = file_stem(stem).ok_or("new_file is not a usable file name")?;
        let res = apply_to_new_file(&dir, &stem, "Analog key settings. Created by rubixInput.", &table, &edit);
        Ok(Self::settled_new(res, &dir, knob))
    }

    // ---- capture ----

    fn capture_active(&self) -> bool {
        self.input_ipc.capture.as_ref().is_some_and(|c| c.deadline > Instant::now()) && !self.session_lock.is_locked()
    }

    /// Analog samples of a key a capture is about to take (or has taken and not yet seen
    /// released) must not fire depth bindings.
    pub(crate) fn capture_suppresses(&self, device: Option<u32>, code: u16) -> bool {
        self.capture_active() || self.input_ipc.held.contains(&(device, code))
    }

    pub(crate) fn capture_arm(&mut self, client: u64, pid: Option<u32>, timeout_ms: Option<u64>, persistent: bool, chord: bool) -> Result<u64, String> {
        if self.session_lock.is_locked() {
            return Err("session is locked".to_owned());
        }
        if self.capture_active() && self.input_ipc.capture.as_ref().is_some_and(|c| c.client != client) {
            return Err("another client has a capture pending".to_owned());
        }
        let ms = if persistent { CAPTURE_PERSISTENT_IDLE_MS } else { timeout_ms.unwrap_or(CAPTURE_DEFAULT_MS).clamp(1000, CAPTURE_MAX_MS) };
        self.input_ipc.capture = Some(Capture { client, pid, deadline: Instant::now() + Duration::from_millis(ms), persistent, chord });
        Ok(ms)
    }

    /// True when `client` had a capture pending (its `cancelled` outcome is queued).
    pub(crate) fn capture_cancel(&mut self, client: u64) -> bool {
        let mine = self.input_ipc.capture.as_ref().is_some_and(|c| c.client == client);
        if mine {
            self.input_ipc.finish(CaptureStatus::Cancelled);
        }
        mine
    }

    pub(crate) fn capture_client_gone(&mut self, client: u64) {
        if self.input_ipc.capture.as_ref().is_some_and(|c| c.client == client) {
            self.input_ipc.capture = None;
            self.input_ipc.pending_mod = None;
        }
    }

    /// Called every loop cycle: a capture past its deadline ends as `timeout`, and locking
    /// the session ends one as `cancelled` (the keys typed at the lock screen are secret).
    pub(crate) fn capture_expire(&mut self) {
        if self.input_ipc.capture.is_none() {
            return;
        }
        if self.session_lock.is_locked() {
            self.input_ipc.finish(CaptureStatus::Cancelled);
        } else if self.input_ipc.capture.as_ref().is_some_and(|c| c.deadline <= Instant::now()) {
            self.input_ipc.finish(CaptureStatus::Timeout);
        }
    }

    fn capture_done(&mut self, outcome: CaptureOutcome) {
        let Some(c) = self.input_ipc.capture.as_mut() else { return };
        let client = c.client;
        if c.persistent {
            c.deadline = Instant::now() + Duration::from_millis(CAPTURE_PERSISTENT_IDLE_MS);
        } else {
            self.input_ipc.capture = None;
        }
        self.input_ipc.results.push((client, outcome));
    }

    /// A keyboard-node key edge, after remapping. True when a capture took it (the press that
    /// completes it, or the later release of that press): it then reaches neither bindings nor clients.
    pub(crate) fn capture_takes_key(&mut self, physical: Keycode, remapped: Keycode, state: KeyState) -> bool {
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let code = physical.raw().saturating_sub(8) as u16;
        let pressed = state == KeyState::Pressed;
        if !pressed {
            if !self.input_ipc.held.remove(&(device, code)) {
                return false;
            }
            // The press went through the xkb state; the release must too, or a modifier sticks.
            if let Some(keyboard) = self.seat.get_keyboard() {
                keyboard.input_intercept(self, remapped, state, |_, _, _| ());
            }
            if self.input_ipc.pending_mod.as_ref().is_some_and(|p| p.device == device && p.code == code) {
                if let Some(p) = self.input_ipc.pending_mod.take() {
                    self.capture_done(p.outcome);
                }
            }
            return true;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return false };
        if !self.capture_active() || vt_chord(code, &keyboard.modifier_state()) {
            return false;
        }
        // Escape always ends a capture, so a persistent one is never a trap.
        if code == KEY_ESC {
            self.input_ipc.finish(CaptureStatus::Cancelled);
            self.input_ipc.held.insert((device, code));
            return true;
        }
        let facts = crate::input_bindings::device_facts(&self.devices, device);
        let chord = self.input_ipc.capture.as_ref().is_some_and(|c| c.chord);
        let real_modifier = REAL_MODIFIER_CODES.contains(&code);
        if chord && (real_modifier || self.config.bindings.modifier_role(facts.as_ref(), code).is_some()) {
            return false;
        }
        if !chord {
            let pending = self.input_ipc.pending_mod.as_ref().map(|p| (p.device, p.at.elapsed()));
            match press_step(pending, device, real_modifier) {
                PressStep::ResolveFirst => {
                    if let Some(p) = self.input_ipc.pending_mod.take() {
                        self.capture_done(p.outcome);
                    }
                    if !self.capture_active() {
                        return false;
                    }
                    return self.capture_takes_key(physical, remapped, state);
                }
                PressStep::Hold => {
                    keyboard.input_intercept(self, remapped, state, |_, _, _| ());
                    self.input_ipc.held.insert((device, code));
                    return true;
                }
                PressStep::Defer | PressStep::Capture => {}
            }
        }
        self.input_ipc.pending_mod = None;
        let mods = keyboard.modifier_state();
        let mut modifiers: Vec<String> = [(mods.logo, "Super"), (mods.ctrl, "Control"), (mods.alt, "Alt"), (mods.shift, "Shift")]
            .into_iter()
            .filter_map(|(on, name)| on.then(|| name.to_owned()))
            .collect();
        let vmask = self.gestures.held_mask();
        modifiers.extend(self.config.bindings.mods.names().iter().enumerate().filter(|(bit, _)| vmask >> bit & 1 == 1).map(|(_, n)| n.clone()));
        let sym = keyboard
            .input_intercept(self, remapped, state, |_, _, handle| handle.raw_syms().first().map(|s| xkb::keysym_get_name(*s)))
            .0;
        self.input_ipc.held.insert((device, code));
        let remapped_code = remapped.raw().saturating_sub(8) as u16;
        let outcome = CaptureOutcome {
            status: CaptureStatus::Captured,
            device,
            physical: key_name(code).map(str::to_owned),
            key: key_name(remapped_code).map(str::to_owned),
            sym,
            button: false,
            modifiers,
        };
        if !chord && real_modifier {
            self.input_ipc.pending_mod = Some(PendingMod { device, code, at: Instant::now(), outcome });
        } else {
            self.capture_done(outcome);
        }
        true
    }

    /// True when the pointer is over a window of the client that armed the capture, so it can
    /// still click its own Cancel/Listen toggle. Without a pid match, the left button is exempt.
    fn pointer_on_capturer(&self, code: u16) -> bool {
        let Some(pid) = self.input_ipc.capture.as_ref().and_then(|c| c.pid) else { return code == BTN_LEFT };
        let focused_pid = self
            .seat
            .get_pointer()
            .and_then(|p| p.current_focus())
            .and_then(|s| smithay::reexports::wayland_server::Resource::client(&s))
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .map(|cred| cred.pid as u32);
        focused_pid == Some(pid)
    }

    /// A pointer button edge, its device already tagged. Same contract as `capture_takes_key`.
    pub(crate) fn capture_takes_button(&mut self, code: u16, pressed: bool) -> bool {
        let device = self.input_device.as_ref().and_then(|d| d.device);
        if !pressed {
            return self.input_ipc.held.remove(&(device, code));
        }
        if !self.capture_active() {
            return false;
        }
        if self.pointer_on_capturer(code) {
            return false;
        }
        self.input_ipc.held.insert((device, code));
        let name = key_name(code).map(str::to_owned);
        self.capture_done(CaptureOutcome { status: CaptureStatus::Captured, device, physical: name.clone(), key: name, sym: None, button: true, modifiers: Vec::new() });
        true
    }

    /// A wheel notch while a plain capture listens: it names the wheel of the device it came from.
    /// True when the capture ate it. Notches over the capturing app's own window pass through
    /// (as do all of them when it has no pid to recognize), and a burst reports once.
    pub(crate) fn capture_takes_scroll(&mut self) -> bool {
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let plain = self.input_ipc.capture.as_ref().is_some_and(|c| !c.chord);
        if device.is_none() || !plain || !self.capture_active() || self.input_ipc.pending_mod.is_some() || self.pointer_on_capturer(BTN_LEFT) {
            return false;
        }
        let now = Instant::now();
        if self.input_ipc.last_scroll.is_some_and(|t| now.duration_since(t) < SCROLL_BURST) {
            self.input_ipc.last_scroll = Some(now);
            return true;
        }
        self.input_ipc.last_scroll = Some(now);
        let name = Some(learn_rows::SCROLL_KEY.to_owned());
        self.capture_done(CaptureOutcome { status: CaptureStatus::Captured, device, physical: name.clone(), key: name, sym: None, button: true, modifiers: Vec::new() });
        true
    }

    // ---- stream ----

    pub(crate) fn note_input_key(&mut self, code: u16, pressed: bool) {
        // Never stream while locked: the keys are the user's password.
        if self.session_lock.is_locked() {
            return;
        }
        let device = self.input_device.as_ref().and_then(|d| d.device);
        if device.is_some_and(|d| self.input_ipc.key_devices.contains(&d)) {
            let key = key_name(code).map_or_else(|| code.to_string(), str::to_owned);
            self.input_ipc.events.push(InputEvt::Key { device, key, code, pressed });
        }
    }

    pub(crate) fn note_input_depth(&mut self, device: Option<u32>, code: u16, depth: u8) {
        if self.session_lock.is_locked() {
            return;
        }
        if self.input_ipc.depth_watch.contains(&(device.unwrap_or(0), code)) {
            let key = key_name(code).map_or_else(|| code.to_string(), str::to_owned);
            self.input_ipc.events.push(InputEvt::Depth { device, key, code, depth });
        }
    }
}

#[cfg(test)]
#[path = "input_ipc_tests.rs"]
mod tests;

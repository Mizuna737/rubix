//! What is bound to a key, read back from the merged config tables for the
//! learn overlay.
//!
//! The compositor's own binding tables are resolved and anonymous; the overlay
//! also needs the TOML key as written, the table it sits in and the file that
//! supplied it, so it can both explain and edit a binding. This module walks
//! the raw merged `toml::Table` (and its provenance map) in the same
//! precedence order the resolved bindings use: active layers first, then
//! default device tables, then global. Everything here is pure.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::input_bindings::{gesture_from_name, parse_depth, BindingSelector};

/// Which file supplied each dotted key path; see `config_loader::Provenance`.
pub(crate) type Provenance = HashMap<String, PathBuf>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LayerRef {
    pub name: String,
    pub passthrough: bool,
}

/// One table in the precedence chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScopeRef {
    /// "layer game", "device 1532:0244", "global" ...
    pub label: String,
    /// The bindings table's path in the config.
    pub table: Vec<String>,
    /// The matching `[typing]` table's path.
    pub typing: Vec<String>,
    /// The matching `[modifiers]` table's path.
    pub modifiers: Vec<String>,
    /// The matching `[remap]` table's path.
    pub remap: Vec<String>,
}

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn sub<'a>(table: &'a toml::Table, parts: &[&str]) -> Option<&'a toml::Table> {
    let mut cur = table;
    for part in parts {
        cur = cur.get(*part)?.as_table()?;
    }
    Some(cur)
}

/// The selectors in the `device` sub-tables of `<base>.<kind>` for every kind in `kinds`
/// that parse and apply, most specific first, each once.
fn applicable_selectors(raw: &toml::Table, base: &[&str], kinds: &[&str], applies: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut found: Vec<(u8, String)> = Vec::new();
    for kind in kinds {
        let mut at: Vec<&str> = base.to_vec();
        at.extend([*kind, "device"]);
        let Some(devices) = sub(raw, &at) else { continue };
        for (sel, value) in devices {
            let Some(rank) = value.is_table().then(|| BindingSelector::parse(sel)).flatten().map(|s| s.rank()) else { continue };
            if applies(sel) && !found.iter().any(|(_, s)| s == sel) {
                found.push((rank, sel.clone()));
            }
        }
    }
    found.sort();
    found.into_iter().map(|(_, sel)| sel).collect()
}

const KINDS: &[&str] = &["keybinds", "typing", "modifiers", "remap"];

fn extend(base: &[&str], more: &[&str]) -> Vec<String> {
    base.iter().chain(more).map(|s| s.to_string()).collect()
}

/// The tables that can hold anything for this device, in precedence order.
/// `visible` of them are consulted by bindings, typing keys and modifier roles;
/// the rest sit under a passthrough layer, which switches those off (remaps
/// are the exception and still reach through).
pub(crate) struct Chain {
    pub scopes: Vec<ScopeRef>,
    pub visible: usize,
    /// The passthrough layer that cut the chain.
    pub cut: Option<String>,
}

impl Chain {
    pub(crate) fn visible(&self) -> &[ScopeRef] {
        &self.scopes[..self.visible]
    }

    pub(crate) fn hidden(&self) -> &[ScopeRef] {
        &self.scopes[self.visible..]
    }
}

/// Every table that can hold anything for this device, highest precedence first.
/// `layers` are the active layers, highest precedence first.
pub(crate) fn scope_chain_full(raw: &toml::Table, layers: &[LayerRef], applies: &dyn Fn(&str) -> bool) -> Chain {
    let mut scopes = Vec::new();
    let mut visible = None;
    let mut cut = None;
    for layer in layers {
        let name = layer.name.as_str();
        for sel in applicable_selectors(raw, &["layer", name], KINDS, applies) {
            scopes.push(ScopeRef {
                label: format!("layer {name}, device {sel}"),
                table: extend(&["layer", name, "keybinds", "device"], &[&sel]),
                typing: extend(&["layer", name, "typing", "device"], &[&sel]),
                modifiers: extend(&["layer", name, "modifiers", "device"], &[&sel]),
                remap: extend(&["layer", name, "remap", "device"], &[&sel]),
            });
        }
        scopes.push(ScopeRef {
            label: format!("layer {name}"),
            table: extend(&["layer", name, "keybinds"], &[]),
            typing: extend(&["layer", name, "typing", "global"], &[]),
            modifiers: extend(&["layer", name, "modifiers"], &[]),
            remap: extend(&["layer", name, "remap", "global"], &[]),
        });
        if layer.passthrough && visible.is_none() {
            visible = Some(scopes.len());
            cut = Some(layer.name.clone());
        }
    }
    for sel in applicable_selectors(raw, &[], KINDS, applies) {
        scopes.push(ScopeRef {
            label: format!("device {sel}"),
            table: extend(&["keybinds", "device"], &[&sel]),
            typing: extend(&["typing", "device"], &[&sel]),
            modifiers: extend(&["modifiers", "device"], &[&sel]),
            remap: extend(&["remap", "device"], &[&sel]),
        });
    }
    scopes.push(ScopeRef {
        label: "global".into(),
        table: extend(&["keybinds"], &[]),
        typing: extend(&["typing", "global"], &[]),
        modifiers: extend(&["modifiers"], &[]),
        remap: extend(&["remap", "global"], &[]),
    });
    let visible = visible.unwrap_or(scopes.len());
    Chain { scopes, visible, cut }
}

/// The tables bindings consult, highest precedence first: a passthrough layer
/// ends the chain after its own tables.
#[cfg(test)]
pub(crate) fn scope_chain(raw: &toml::Table, layers: &[LayerRef], applies: &dyn Fn(&str) -> bool) -> Vec<ScopeRef> {
    scope_chain_full(raw, layers, applies).visible().to_vec()
}

/// The default device table a new binding for this device goes into, and the
/// file that holds it. `None` when the device has no table of its own yet.
pub(crate) fn device_table(raw: &toml::Table, prov: &Provenance, applies: &dyn Fn(&str) -> bool) -> Option<(Vec<String>, PathBuf)> {
    applicable_selectors(raw, &[], &["keybinds"], applies).into_iter().find_map(|sel| {
        let table = path(&["keybinds", "device", &sel]);
        let file = prov.get(&table.join("."))?.clone();
        Some((table, file))
    })
}

/// Where a new remap, modifier role or typing key for this device goes: the
/// `device` table of its kind for the most specific selector any of the device's
/// tables use, in the file holding that selector's table of that kind, else the
/// file of its other tables. `None` when the device has no table at all.
pub(crate) fn entry_table(raw: &toml::Table, prov: &Provenance, applies: &dyn Fn(&str) -> bool, group: Group) -> Option<(Vec<String>, PathBuf)> {
    let kind = match group {
        Group::Remap => "remap",
        Group::Role => "modifiers",
        Group::Typing => "typing",
        _ => "keybinds",
    };
    let sel = applicable_selectors(raw, &[], KINDS, applies).into_iter().next()?;
    let table = path(&[kind, "device", &sel]);
    let file = std::iter::once(kind).chain(KINDS.iter().copied().filter(|k| *k != kind)).find_map(|k| prov.get(&format!("{k}.device.{sel}")))?.clone();
    Some((table, file))
}

/// The file that holds the global `[keybinds]` table.
pub(crate) fn global_table(prov: &Provenance) -> Option<(Vec<String>, PathBuf)> {
    Some((path(&["keybinds"]), prov.get("keybinds")?.clone()))
}

// ---- trigger text ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) enum Group {
    Remap,
    Role,
    Typing,
    Tap,
    LongTap,
    DoubleTap,
    Hold,
    Analog,
    Chord,
    Pointer,
}

impl Group {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Group::Tap => "Tap",
            Group::LongTap => "Long tap",
            Group::DoubleTap => "Double tap",
            Group::Hold => "Hold",
            Group::Analog => "Analog",
            Group::Chord => "Key",
            Group::Pointer => "Pointer",
            Group::Remap => "Remap",
            Group::Role => "Modifier",
            Group::Typing => "Typing",
        }
    }
}

/// A binding's trigger text taken apart: canonical real modifiers, other
/// modifier tokens (virtual) as written, the key token and the gesture suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedTrigger {
    pub mods: Vec<String>,
    pub key: String,
    pub suffix: Option<String>,
}

fn canonical_mod(token: &str) -> Option<&'static str> {
    crate::emit_key::RealMod::parse(token).map(crate::emit_key::RealMod::canonical)
}

/// `Tap`, `LongTap`, `DoubleTap`, each optionally `@N`, or `Press@N` / `Release@N` / `Hold@N`.
fn is_gesture_suffix(s: &str) -> bool {
    match s.split_once('@') {
        Some((kind, n)) => (gesture_from_name(kind).is_some() || matches!(kind, "Press" | "Release" | "Hold")) && parse_depth(n).is_some(),
        None => gesture_from_name(s).is_some(),
    }
}

/// A trigger suffix that qualifies a gesture by depth: `Tap@40`, not `Press@30`.
fn is_depth_gesture(suffix: &str) -> bool {
    suffix.split_once('@').is_some_and(|(kind, _)| gesture_from_name(kind).is_some())
}

/// The trigger text and group for a depth slot typed as `Tap@40`, `LongTap@60`,
/// `DoubleTap@40`, `Press@30`, `Release@30` or `Hold@95` on `key_name`.
pub(crate) fn depth_slot(text: &str, key_name: &str) -> Option<(String, Group)> {
    let text = text.trim();
    let (kind, _) = text.split_once('@')?;
    if !is_gesture_suffix(text) {
        return None;
    }
    let group = match kind {
        "Tap" => Group::Tap,
        "LongTap" => Group::LongTap,
        "DoubleTap" => Group::DoubleTap,
        _ => Group::Analog,
    };
    Some((format!("{key_name}:{text}"), group))
}

pub(crate) fn parse_trigger(text: &str) -> Option<ParsedTrigger> {
    let text = text.trim();
    let (chord, suffix) = match text.rsplit_once(':') {
        Some((chord, suffix)) if is_gesture_suffix(suffix.trim()) => (chord, Some(suffix.trim().to_owned())),
        _ => (text, None),
    };
    let (mods_text, key) = match chord.rsplit_once('+') {
        Some((mods, key)) if !key.is_empty() => (mods, key),
        _ => ("", chord),
    };
    if key.trim().is_empty() {
        return None;
    }
    let mods = mods_text
        .split('+')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| canonical_mod(t).map_or_else(|| t.to_owned(), str::to_owned))
        .collect();
    Some(ParsedTrigger { mods, key: key.trim().to_owned(), suffix })
}

impl ParsedTrigger {
    /// Two spellings of one trigger compare equal: modifier order, aliases and case.
    pub(crate) fn identity(&self) -> String {
        let mut mods: Vec<String> = self.mods.iter().map(|m| m.to_ascii_lowercase()).collect();
        mods.sort();
        mods.dedup();
        format!("{}|{}|{}", mods.join("+"), self.key.to_ascii_lowercase(), self.suffix.as_deref().unwrap_or(""))
    }

    /// "Shift+1", "M5+Super+x": modifiers in a fixed order, then the key.
    pub(crate) fn chord_label(&self) -> String {
        let order = |m: &str| ["Super", "Control", "Alt", "Shift"].iter().position(|x| *x == m).unwrap_or(4);
        let mut mods = self.mods.clone();
        mods.sort_by_key(|m| (order(m), m.clone()));
        mods.dedup();
        mods.into_iter().chain(std::iter::once(self.key.clone())).collect::<Vec<_>>().join("+")
    }
}

/// How a binding's value reads in a list: `ToggleMap`, `Spawn kitty`, `A / B`.
pub(crate) fn describe_value(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        toml::Value::Array(items) => items.iter().map(describe_value).collect::<Vec<_>>().join(" / "),
        toml::Value::Table(t) => {
            if let Some(toml::Value::String(d)) = t.get("description") {
                return d.clone();
            }
            if let Some(action) = t.get("action") {
                return describe_value(action);
            }
            t.iter().map(|(k, v)| format!("{k} {}", describe_value(v))).collect::<Vec<_>>().join(", ")
        }
        other => other.to_string(),
    }
}

/// `new` as the value for a key whose current value is `old`: a described
/// binding (`{ action = .., description = .. }`) keeps its description.
pub(crate) fn keep_description(old: Option<&toml::Value>, new: toml::Value) -> toml::Value {
    let Some(description) = old.and_then(|o| o.as_table()).filter(|t| t.contains_key("action")).and_then(|t| t.get("description")) else {
        return new;
    };
    let mut table = toml::Table::new();
    table.insert("action".into(), new);
    table.insert("description".into(), description.clone());
    toml::Value::Table(table)
}

// ---- rows ----

/// Where a row's binding sits in the config, for editing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub table: Vec<String>,
    /// The TOML key as written.
    pub key: String,
    /// Relative to the config directory.
    pub file: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub group: Group,
    /// The TOML key to write for this slot (as written for an existing binding).
    pub trigger: String,
    /// "Shift+1", "M5+x": what is pressed, without the gesture.
    pub chord: String,
    pub scope: String,
    pub summary: String,
    pub source: Option<Source>,
    pub editable: bool,
    /// Another table earlier in the chain already binds the same trigger.
    pub shadowed: bool,
    /// The entry's raw value, for editing a remap, role or typing key in place.
    pub current: Option<toml::Value>,
}

/// What identifies a key in trigger text: every spelling it may have as the
/// last token, lowercased, and the virtual modifier name if it acts as one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeyQuery {
    pub names: Vec<String>,
    pub vmod: Option<String>,
}

fn pointer_name(key: &str) -> bool {
    key.ends_with("click") || key.ends_with("drag") || key.starts_with("scroll") || matches!(key, "middle" | "side" | "extra")
}

fn group_for(parsed: &ParsedTrigger, by_key: bool) -> Group {
    if !by_key {
        return Group::Hold;
    }
    match parsed.suffix.as_deref() {
        Some("Tap") => Group::Tap,
        Some("LongTap") => Group::LongTap,
        Some("DoubleTap") => Group::DoubleTap,
        Some(s) if s.starts_with("Tap@") => Group::Tap,
        Some(s) if s.starts_with("LongTap@") => Group::LongTap,
        Some(s) if s.starts_with("DoubleTap@") => Group::DoubleTap,
        Some(_) => Group::Analog,
        None if pointer_name(&parsed.key.to_ascii_lowercase()) => Group::Pointer,
        None => Group::Chord,
    }
}

/// Every binding in `chain` that involves the key (as its key or as the
/// virtual modifier it holds), in precedence order. A trigger bound in several
/// tables appears once per table; later ones are marked shadowed.
pub(crate) fn collect_rows(raw: &toml::Table, prov: &Provenance, chain: &[ScopeRef], query: &KeyQuery) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for scope in chain {
        let table = sub(raw, &scope.table.iter().map(String::as_str).collect::<Vec<_>>());
        for (key, value) in table.into_iter().flatten() {
            if key == "device" && value.is_table() {
                continue;
            }
            let Some(parsed) = parse_trigger(key) else { continue };
            let by_key = query.names.contains(&parsed.key.to_ascii_lowercase());
            let by_vmod = query.vmod.as_ref().is_some_and(|v| parsed.mods.iter().any(|m| m.eq_ignore_ascii_case(v)));
            if !by_key && !by_vmod {
                continue;
            }
            let group = group_for(&parsed, by_key);
            let identity = parsed.identity();
            let shadowed = seen.contains(&identity);
            seen.push(identity);
            let file_key = scope.table.iter().cloned().chain(std::iter::once(key.clone())).collect::<Vec<_>>().join(".");
            let source = prov.get(&file_key).map(|file| Source { table: scope.table.clone(), key: key.clone(), file: file.clone() });
            rows.push(Row {
                group,
                trigger: key.clone(),
                chord: parsed.chord_label(),
                scope: scope.label.clone(),
                summary: describe_value(value),
                editable: source.is_some() && group != Group::Hold,
                source,
                shadowed,
                current: None,
            });
        }
    }
    rows.sort_by_key(|r| r.group);
    rows
}

/// The slots a key always offers, whether or not they are bound yet.
pub(crate) fn standard_triggers(button: Option<u16>, key_name: &str) -> Vec<(String, Group)> {
    match button {
        Some(code) => {
            let mut out = vec![(button_click(code, key_name), Group::Pointer)];
            if let Some(name) = named_button(code) {
                out.push((format!("{name}Drag"), Group::Pointer));
            }
            out
        }
        None => vec![
            (format!("{key_name}:Tap"), Group::Tap),
            (format!("{key_name}:LongTap"), Group::LongTap),
            (format!("{key_name}:DoubleTap"), Group::DoubleTap),
        ],
    }
}

/// The schematic key standing for a device's scroll wheel; the app adds it, the wheel is not an evdev key.
pub(crate) const SCROLL_KEY: &str = "Scroll";

/// The scroll slots a wheel offers: up and down, plus left and right on a horizontal wheel.
pub(crate) fn scroll_triggers(horizontal: bool) -> Vec<(String, Group)> {
    let names: &[&str] = if horizontal { &["ScrollUp", "ScrollDown", "ScrollLeft", "ScrollRight"] } else { &["ScrollUp", "ScrollDown"] };
    names.iter().map(|n| ((*n).to_owned(), Group::Pointer)).collect()
}

/// Every scroll binding in force for the device, bound or not, with its modifiers and scope.
pub(crate) fn build_scroll_rows(raw: &toml::Table, prov: &Provenance, layers: &[LayerRef], applies: &dyn Fn(&str) -> bool, horizontal: bool) -> Vec<Row> {
    let chain = scope_chain_full(raw, layers, applies);
    let names = ["scrollup", "scrolldown", "scrollleft", "scrollright"].map(str::to_owned).to_vec();
    let rows = collect_rows(raw, prov, chain.visible(), &KeyQuery { names, vmod: None });
    with_standard_slots(rows, scroll_triggers(horizontal))
}

fn named_button(code: u16) -> Option<&'static str> {
    use crate::pointer_bindings::{BTN_EXTRA, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE};
    match code {
        BTN_LEFT => Some("Left"),
        BTN_RIGHT => Some("Right"),
        BTN_MIDDLE => Some("Middle"),
        BTN_SIDE => Some("Side"),
        BTN_EXTRA => Some("Extra"),
        _ => None,
    }
}

fn button_click(code: u16, key_name: &str) -> String {
    named_button(code).map_or_else(|| key_name.to_owned(), |n| format!("{n}Click"))
}

/// The trigger spellings a pointer button answers to, lowercased.
pub(crate) fn button_names(code: u16, key_name: &str) -> Vec<String> {
    let mut names = vec![key_name.to_ascii_lowercase()];
    if let Some(n) = named_button(code) {
        let n = n.to_ascii_lowercase();
        names.push(format!("{n}click"));
        names.push(format!("{n}drag"));
        if matches!(n.as_str(), "middle" | "side" | "extra") {
            names.push(n);
        }
    }
    names
}

/// `rows` plus an unbound slot for each standard trigger no row already covers.
pub(crate) fn with_standard_slots(mut rows: Vec<Row>, standard: Vec<(String, Group)>) -> Vec<Row> {
    for (trigger, group) in standard {
        let Some(parsed) = parse_trigger(&trigger) else { continue };
        let identity = parsed.identity();
        if rows.iter().any(|r| r.editable && !r.shadowed && parse_trigger(&r.trigger).is_some_and(|p| p.identity() == identity)) {
            continue;
        }
        rows.push(Row {
            group,
            chord: parsed.chord_label(),
            trigger,
            scope: String::new(),
            summary: String::new(),
            source: None,
            editable: true,
            shadowed: false,
            current: None,
        });
    }
    rows.sort_by_key(|r| (r.group, r.source.is_none()));
    rows
}

// ---- remaps, modifier roles and typing keys ----

fn table_at<'a>(raw: &'a toml::Table, path: &[String]) -> Option<&'a toml::Table> {
    sub(raw, &path.iter().map(String::as_str).collect::<Vec<_>>())
}

fn source_of(prov: &Provenance, table: &[String], key: &str) -> Option<Source> {
    let file_key = table.iter().cloned().chain(std::iter::once(key.to_owned())).collect::<Vec<_>>().join(".");
    prov.get(&file_key).map(|file| Source { table: table.to_vec(), key: key.to_owned(), file: file.clone() })
}

/// `[typing]`'s default for a timing, from the merged config.
fn typing_default(raw: &toml::Table, name: &str, default: u64) -> u64 {
    raw.get("typing").and_then(|t| t.get(name)).and_then(toml::Value::as_integer).and_then(|v| u64::try_from(v).ok()).unwrap_or(default)
}

/// A typing key as a list reads it: what it does, then the timings in force,
/// those set on the key itself marked `(key)`.
pub(crate) fn describe_typing(raw: &toml::Table, value: &toml::Value) -> String {
    use crate::typing::{DEFAULT_DWELL_MS, DEFAULT_LONG_MS, DEFAULT_STREAK_MS, DEFAULT_TAPPING_TERM_MS};
    let get = |k: &str| value.get(k).and_then(toml::Value::as_integer).and_then(|v| u64::try_from(v).ok());
    let timing = |label: &str, own: Option<u64>, default: u64| match own {
        Some(v) => format!("{label} {v}ms (key)"),
        None => format!("{label} {default}ms"),
    };
    let (what, term) = match (value.get("hold"), value.get("long")) {
        (Some(h), _) => (format!("hold = {}", describe_value(h)), timing("term", get("tapping_term_ms"), typing_default(raw, "tapping_term_ms", DEFAULT_TAPPING_TERM_MS))),
        (None, Some(l)) => (format!("long = {}", describe_value(l)), timing("after", get("long_ms"), typing_default(raw, "long_ms", DEFAULT_LONG_MS))),
        (None, None) => return "typed normally (explicit)".to_owned(),
    };
    let streak = timing("streak", get("streak_ms"), typing_default(raw, "streak_ms", DEFAULT_STREAK_MS));
    let dwell = timing("dwell", get("dwell_ms"), typing_default(raw, "dwell_ms", DEFAULT_DWELL_MS));
    format!("{what}  {term}, {streak}, {dwell}")
}

/// A `[modifiers]` value as `(name, also)`.
pub(crate) fn modifier_parts(value: &toml::Value) -> Option<(String, Option<String>)> {
    match value {
        toml::Value::String(name) => Some((name.clone(), None)),
        toml::Value::Table(t) => Some((t.get("name")?.as_str()?.to_owned(), t.get("also").and_then(toml::Value::as_str).map(str::to_owned))),
        _ => None,
    }
}

fn entry_row(group: Group, scope: &ScopeRef, key: &str, summary: String, source: Option<Source>, current: &toml::Value, shadowed: bool) -> Row {
    Row {
        group,
        trigger: key.to_owned(),
        chord: key.to_owned(),
        scope: scope.label.clone(),
        summary,
        editable: source.is_some(),
        source,
        shadowed,
        current: Some(current.clone()),
    }
}

/// The remap, modifier role and typing rows for a key, in the order the input
/// path applies them: `physical` is the key as pressed (remaps name it), `code`
/// the key after remapping (roles and typing keys name that one).
pub(crate) fn collect_entry_rows(raw: &toml::Table, prov: &Provenance, chain: &Chain, physical: u16, code: u16) -> Vec<Row> {
    use crate::evdev_keys::key_code;
    let mut rows = Vec::new();
    let mut seen = false;
    for scope in &chain.scopes {
        for (key, value) in table_at(raw, &scope.remap).into_iter().flatten() {
            if key_code(key) != Some(physical) {
                continue;
            }
            let Some(target) = value.as_str() else { continue };
            rows.push(entry_row(Group::Remap, scope, key, format!("\u{2192} {target}"), source_of(prov, &scope.remap, key), value, seen));
            seen = true;
        }
    }
    let mut seen = false;
    for scope in chain.visible() {
        for (key, value) in table_at(raw, &scope.modifiers).into_iter().flatten() {
            if (key == "device" && value.is_table()) || key_code(key) != Some(code) {
                continue;
            }
            let Some((name, also)) = modifier_parts(value) else { continue };
            let summary = match also {
                Some(also) => format!("{name}, also holds {also}"),
                None => name,
            };
            rows.push(entry_row(Group::Role, scope, key, summary, source_of(prov, &scope.modifiers, key), value, seen));
            seen = true;
        }
    }
    let mut seen = false;
    for scope in chain.visible() {
        for (key, value) in table_at(raw, &scope.typing).into_iter().flatten() {
            if key_code(key) != Some(code) {
                continue;
            }
            rows.push(entry_row(Group::Typing, scope, key, describe_typing(raw, value), source_of(prov, &scope.typing, key), value, seen));
            seen = true;
        }
    }
    if let (false, Some(layer)) = (seen, &chain.cut) {
        let hidden = chain.hidden().iter().find_map(|scope| {
            table_at(raw, &scope.typing)?.iter().find(|(k, _)| key_code(k) == Some(code)).map(|(k, v)| (scope, k, v))
        });
        if let Some((scope, key, value)) = hidden {
            rows.push(Row {
                group: Group::Typing,
                trigger: key.clone(),
                chord: key.clone(),
                scope: scope.label.clone(),
                summary: format!("off in layer {layer} (would be {})", describe_typing(raw, value)),
                source: None,
                editable: false,
                shadowed: false,
                current: None,
            });
        }
    }
    rows
}

/// `rows` plus an unset slot for the remap, modifier role and typing key of a
/// keyboard key that has none in force.
pub(crate) fn with_entry_slots(mut rows: Vec<Row>, physical_name: &str, key_name: &str) -> Vec<Row> {
    let covered = |rows: &[Row], group: Group| rows.iter().any(|r| r.group == group && !r.shadowed && (r.editable || group == Group::Typing));
    for (group, trigger) in [(Group::Remap, physical_name), (Group::Role, key_name), (Group::Typing, key_name)] {
        if covered(&rows, group) {
            continue;
        }
        rows.push(Row {
            group,
            trigger: trigger.to_owned(),
            chord: trigger.to_owned(),
            scope: String::new(),
            summary: String::new(),
            source: None,
            editable: true,
            shadowed: false,
            current: None,
        });
    }
    rows.sort_by_key(|r| (r.group, r.source.is_none()));
    rows
}

/// The key as the overlay selects it.
pub(crate) struct KeySel<'a> {
    pub physical: u16,
    /// After remapping: the key bindings, roles and typing keys name.
    pub code: u16,
    pub key_name: &'a str,
    pub sym_name: Option<&'a str>,
    pub button: bool,
    /// The key has an analog axis on this device: it offers a new-depth-slot row.
    pub axis: bool,
}

/// Everything the overlay lists for a key in the current layer state, in the
/// order the input path meets it: remap, modifier role, typing key, bindings.
pub(crate) fn build_rows(raw: &toml::Table, prov: &Provenance, layers: &[LayerRef], applies: &dyn Fn(&str) -> bool, sel: &KeySel) -> Vec<Row> {
    let chain = scope_chain_full(raw, layers, applies);
    let entries = if sel.button { Vec::new() } else { collect_entry_rows(raw, prov, &chain, sel.physical, sel.code) };
    let vmod = entries.iter().find(|r| r.group == Group::Role && !r.shadowed).and_then(|r| r.current.as_ref()).and_then(modifier_parts).map(|(name, _)| name);
    let names = if sel.button {
        button_names(sel.code, sel.key_name)
    } else {
        std::iter::once(sel.key_name.to_ascii_lowercase()).chain(sel.sym_name.map(str::to_ascii_lowercase)).collect()
    };
    let mut rows = collect_rows(raw, prov, chain.visible(), &KeyQuery { names, vmod });
    rows.extend(entries);
    let mut rows = with_standard_slots(rows, standard_triggers(sel.button.then_some(sel.code), sel.key_name));
    if !sel.axis {
        for row in rows.iter_mut().filter(|r| parse_trigger(&r.trigger).and_then(|p| p.suffix).is_some_and(|s| is_depth_gesture(&s))) {
            row.summary.push_str("  (ignored: this key has no analog axis)");
        }
    } else if !sel.button {
        rows.push(Row {
            group: Group::Analog,
            trigger: String::new(),
            chord: sel.key_name.to_owned(),
            scope: String::new(),
            summary: "Add a depth slot: Tap@N, LongTap@N, DoubleTap@N, Press@N, Release@N, Hold@N".to_owned(),
            source: None,
            editable: true,
            shadowed: false,
            current: None,
        });
        rows.sort_by_key(|r| (r.group, r.trigger.is_empty(), r.source.is_none()));
    }
    if sel.button {
        return rows;
    }
    let physical_name = crate::evdev_keys::key_name(sel.physical).unwrap_or(sel.key_name);
    with_entry_slots(rows, physical_name, sel.key_name)
}

#[cfg(test)]
#[path = "learn_rows_tests.rs"]
mod tests;

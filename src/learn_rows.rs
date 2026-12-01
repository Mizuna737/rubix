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

use crate::input_bindings::BindingSelector;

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

/// The selectors of `<base>.device` that parse and apply, most specific first.
fn applicable_selectors<'a>(device_tables: &'a toml::Table, applies: &dyn Fn(&str) -> bool) -> Vec<&'a str> {
    let mut found: Vec<(u8, &str)> = device_tables
        .iter()
        .filter(|(_, v)| v.is_table())
        .filter_map(|(sel, _)| Some((BindingSelector::parse(sel)?.rank(), sel.as_str())))
        .filter(|(_, sel)| applies(sel))
        .collect();
    found.sort();
    found.into_iter().map(|(_, sel)| sel).collect()
}

/// Every table that can bind a key for this device, highest precedence first.
/// `layers` are the active layers, highest precedence first; a passthrough layer
/// ends the chain after its own tables.
pub(crate) fn scope_chain(raw: &toml::Table, layers: &[LayerRef], applies: &dyn Fn(&str) -> bool) -> Vec<ScopeRef> {
    let mut chain = Vec::new();
    for layer in layers {
        let name = layer.name.as_str();
        if let Some(devices) = sub(raw, &["layer", name, "keybinds", "device"]) {
            for sel in applicable_selectors(devices, applies) {
                chain.push(ScopeRef {
                    label: format!("layer {name}, device {sel}"),
                    table: vec!["layer".into(), name.into(), "keybinds".into(), "device".into(), sel.into()],
                    typing: vec!["layer".into(), name.into(), "typing".into(), "device".into(), sel.into()],
                });
            }
        }
        chain.push(ScopeRef {
            label: format!("layer {name}"),
            table: path(&["layer", name, "keybinds"]),
            typing: path(&["layer", name, "typing", "global"]),
        });
        if layer.passthrough {
            return chain;
        }
    }
    if let Some(devices) = sub(raw, &["keybinds", "device"]) {
        for sel in applicable_selectors(devices, applies) {
            chain.push(ScopeRef {
                label: format!("device {sel}"),
                table: path(&["keybinds", "device", sel]),
                typing: path(&["typing", "device", sel]),
            });
        }
    }
    chain.push(ScopeRef { label: "global".into(), table: path(&["keybinds"]), typing: path(&["typing", "global"]) });
    chain
}

/// The default device table a new binding for this device goes into, and the
/// file that holds it. `None` when the device has no table of its own yet.
pub(crate) fn device_table(raw: &toml::Table, prov: &Provenance, applies: &dyn Fn(&str) -> bool) -> Option<(Vec<String>, PathBuf)> {
    let devices = sub(raw, &["keybinds", "device"])?;
    applicable_selectors(devices, applies).into_iter().find_map(|sel| {
        let table = path(&["keybinds", "device", sel]);
        let file = prov.get(&table.join("."))?.clone();
        Some((table, file))
    })
}

/// The file that holds the global `[keybinds]` table.
pub(crate) fn global_table(prov: &Provenance) -> Option<(Vec<String>, PathBuf)> {
    Some((path(&["keybinds"]), prov.get("keybinds")?.clone()))
}

// ---- trigger text ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Tap,
    LongTap,
    DoubleTap,
    Hold,
    Analog,
    Chord,
    Pointer,
    Typing,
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
    match token.to_ascii_lowercase().as_str() {
        "super" | "logo" | "mod4" | "meta" => Some("Super"),
        "alt" | "mod1" => Some("Alt"),
        "ctrl" | "control" => Some("Control"),
        "shift" => Some("Shift"),
        _ => None,
    }
}

const GESTURE_SUFFIXES: &[&str] = &["Tap", "LongTap", "DoubleTap"];

fn is_gesture_suffix(s: &str) -> bool {
    GESTURE_SUFFIXES.contains(&s) || ((s.starts_with("Press@") || s.starts_with("Release@")) && s.rsplit('@').next().is_some_and(|n| n.parse::<u8>().is_ok()))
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
        let Some(table) = sub(raw, &scope.table.iter().map(String::as_str).collect::<Vec<_>>()) else { continue };
        for (key, value) in table {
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
            });
        }
        let typing = sub(raw, &scope.typing.iter().map(String::as_str).collect::<Vec<_>>());
        for (key, value) in typing.into_iter().flatten() {
            if (key == "device" && value.is_table()) || !query.names.contains(&key.to_ascii_lowercase()) {
                continue;
            }
            let hold = value.get("hold").map(describe_value);
            let long = value.get("long").map(describe_value);
            let summary = match (hold, long) {
                (Some(h), _) => format!("hold = {h}"),
                (None, Some(l)) => format!("long press = {l}"),
                (None, None) => "typed normally".to_owned(),
            };
            rows.push(Row { group: Group::Typing, trigger: key.clone(), chord: key.clone(), scope: scope.label.clone(), summary, source: None, editable: false, shadowed: false });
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
        });
    }
    rows.sort_by_key(|r| (r.group, r.source.is_none()));
    rows
}

#[cfg(test)]
#[path = "learn_rows_tests.rs"]
mod tests;

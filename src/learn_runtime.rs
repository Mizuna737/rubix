//! The learn overlay's compositor side: opening and closing it, taking input
//! from every device while it is open, reading what a key is bound to, and
//! writing an assignment back to the config.
//!
//! The overlay is drawn by the bar's popup layer (`bar_runtime::update_learn`)
//! from `PopupLayer::learn`; this module owns that state's lifecycle. Input is
//! taken at the top of the event pipeline (`input.rs`), before remapped keys
//! reach gestures, bindings or clients, so nothing a device does while the
//! overlay is up leaks out. A key pressed before the overlay opened still
//! has its release delivered normally, so nothing sticks.

use smithay::backend::input::KeyState;
use smithay::input::keyboard::keysyms::{KEY_BackSpace, KEY_Delete, KEY_Down, KEY_Escape, KEY_KP_Enter, KEY_Return, KEY_Up, KEY_XF86Switch_VT_1, KEY_XF86Switch_VT_12};
use smithay::input::keyboard::xkb;
use smithay::input::keyboard::Keycode;

use crate::config_writeback::{apply_to_file, apply_to_new_file, camel_case, Edit};
use crate::device_profile::DeviceKind;
use crate::input_bindings::{device_facts, BindingSelector};
use crate::learn::{chain_value, DeviceCard, LearnKey, LearnState, Outcome, Screen, Selected, WriteRequest};
use crate::learn_rows::{self, Group, KeySel, LayerRef, Row};
use crate::state::RubixState;

/// What the filter saw of one key edge.
struct KeyFacts {
    sym: u32,
    utf8: String,
    raw_name: Option<String>,
    /// No Control, Alt or Super held: the key types a character.
    plain: bool,
}

#[allow(non_upper_case_globals)]
fn learn_key(facts: &KeyFacts) -> Option<LearnKey> {
    match facts.sym {
        KEY_Escape => Some(LearnKey::Escape),
        KEY_Return | KEY_KP_Enter => Some(LearnKey::Enter),
        KEY_Up => Some(LearnKey::Up),
        KEY_Down => Some(LearnKey::Down),
        KEY_BackSpace => Some(LearnKey::Backspace),
        KEY_Delete => Some(LearnKey::Delete),
        _ => {
            let mut chars = facts.utf8.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if facts.plain && !c.is_control() => Some(LearnKey::Char(c)),
                _ => None,
            }
        }
    }
}

/// The top-level table a remap, role or typing key lives under.
pub(crate) fn entry_kind(group: Group) -> &'static str {
    match group {
        Group::Remap => "remap",
        Group::Role => "modifiers",
        _ => "typing",
    }
}

/// The table for such an entry that is not tied to a device.
pub(crate) fn global_entry_table(group: Group) -> Vec<String> {
    match group {
        Group::Role => vec!["modifiers".to_owned()],
        _ => vec![entry_kind(group).to_owned(), "global".to_owned()],
    }
}

pub(crate) fn lookup<'a>(raw: &'a toml::Table, table: &[String], key: &str) -> Option<&'a toml::Value> {
    let mut cur = raw;
    for part in table {
        cur = cur.get(part)?.as_table()?;
    }
    cur.get(key)
}

impl RubixState {
    /// The active binding layers, highest precedence first, as the rows module reads them.
    pub(crate) fn active_layer_refs(&self) -> Vec<LayerRef> {
        let bindings = &self.config.bindings;
        bindings
            .active_layers()
            .iter()
            .filter_map(|&i| bindings.layers().get(i))
            .map(|l| LayerRef { name: l.name.clone(), passthrough: l.passthrough })
            .collect()
    }

    pub(crate) fn learn_open(&self) -> bool {
        self.bar_runtime.popup.learn.is_some()
    }

    pub(crate) fn toggle_learn(&mut self) {
        if self.learn_open() {
            self.learn_close();
            return;
        }
        // The overlay is drawn by the bar's popup layer; opening it with no bar would take
        // every device and show nothing.
        if !self.config.bar.enabled {
            tracing::warn!("the learn overlay is drawn by the bar's popup layer: enable [bar] to use it");
            return;
        }
        if self.menu_is_open() {
            self.menu_close();
            self.menu_release_grabs();
        }
        self.gesture_reset();
        let output = self
            .output_at(self.pointer_location)
            .or_else(|| self.space.outputs().next().cloned())
            .map(|o| o.name())
            .unwrap_or_default();
        self.bar_runtime.popup.learn = Some(LearnState::new(output));
        self.learn_refresh_controls();
        self.nudge_render();
    }

    /// Hand the overlay the addons' current devices for its `DeviceControl` pick lists.
    pub(crate) fn learn_refresh_controls(&mut self) {
        let devices = self.device_controls.all_devices();
        if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
            learn.controls = devices;
        }
    }

    pub(crate) fn learn_close(&mut self) {
        self.bar_runtime.popup.learn = None;
        self.nudge_render();
    }

    /// A depth sample while the overlay is open: drives the live meter.
    pub(crate) fn learn_note_depth(&mut self, key: crate::gesture::KeyId, depth: u8) {
        let device = (key.device != 0).then_some(key.device);
        let changed = self.bar_runtime.popup.learn.as_mut().is_some_and(|l| l.note_depth(device, key.code, depth));
        if changed {
            self.nudge_render();
        }
    }

    /// The config was reloaded: what the key is bound to may have changed.
    pub(crate) fn learn_config_reloaded(&mut self) {
        if self.learn_open() {
            self.learn_refresh_rows();
        }
    }

    /// Whether a device can operate the overlay's own keys (Escape, Enter, arrows, text).
    /// A keypad or mouse never does: all of its keys are for learning.
    fn learn_control_device(&self, device: Option<u32>) -> bool {
        let Some(d) = device.and_then(|id| self.devices.get(id)) else { return true };
        match self.device_profiles.find(d.vendor, d.product, &d.name) {
            Some(profile) => profile.kind == DeviceKind::Keyboard,
            None => d.keyboard && !d.pointer,
        }
    }

    /// A keyboard-node key edge while the overlay is open. True when the overlay took it;
    /// false for the release of a key the overlay never saw pressed.
    pub(crate) fn learn_takes_key(&mut self, physical: Keycode, remapped: Keycode, state: KeyState) -> bool {
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let code = remapped.raw().saturating_sub(8) as u16;
        let pressed = state == KeyState::Pressed;
        let Some(learn) = self.bar_runtime.popup.learn.as_mut() else { return false };
        if !pressed && !learn.held.remove(&(device, code)) {
            return false;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return false };
        let facts = keyboard
            .input_intercept(self, remapped, state, |_, mods, handle| {
                let sym = handle.modified_sym();
                KeyFacts {
                    sym: sym.raw(),
                    utf8: xkb::keysym_to_utf8(sym),
                    raw_name: handle.raw_syms().first().map(|s| xkb::keysym_get_name(*s)),
                    plain: !(mods.ctrl || mods.alt || mods.logo),
                }
            })
            .0;
        if !pressed {
            return true;
        }
        let Some(learn) = self.bar_runtime.popup.learn.as_mut() else { return true };
        learn.held.insert((device, code));
        // A VT switch must stay reachable if the overlay ever misbehaves.
        if (KEY_XF86Switch_VT_1..=KEY_XF86Switch_VT_12).contains(&facts.sym) {
            self.pending_vt = Some((facts.sym - KEY_XF86Switch_VT_1 + 1) as i32);
            return true;
        }
        let browsing = matches!(learn.screen, Screen::Browse { .. });
        let operate = learn_key(&facts).filter(|k| learn.wants_key(*k));
        let physical = physical.raw().saturating_sub(8) as u16;
        let control = operate.filter(|_| self.learn_control_device(device));
        // The remap picker takes the next key pressed on the device being edited as its target;
        // only the keys that confirm or leave still operate it.
        let capturing = self.bar_runtime.popup.learn.as_ref().is_some_and(|l| l.capturing() && l.selected.as_ref().is_some_and(|s| s.device == device));
        if capturing && !matches!(control, Some(LearnKey::Enter | LearnKey::Escape | LearnKey::Backspace | LearnKey::Delete)) {
            if let (Some(name), Some(learn)) = (crate::evdev_keys::key_name(physical), self.bar_runtime.popup.learn.as_mut()) {
                learn.capture(name);
            }
            self.nudge_render();
            return true;
        }
        match control {
            Some(key) => {
                let outcome = self.bar_runtime.popup.learn.as_mut().map(|l| l.key(key));
                if let Some(outcome) = outcome {
                    self.learn_apply(outcome);
                }
            }
            None if browsing => self.learn_select(device, physical, code, facts.raw_name, false),
            None => {}
        }
        self.nudge_render();
        true
    }

    /// A pointer button edge while the overlay is open. True when the overlay took it.
    pub(crate) fn learn_takes_button(&mut self, node: String, code: u16, pressed: bool) -> bool {
        if !self.learn_open() {
            return false;
        }
        self.tag_button_device(node, code, pressed);
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let Some(learn) = self.bar_runtime.popup.learn.as_mut() else { return false };
        if !pressed {
            return learn.held.remove(&(device, code));
        }
        learn.held.insert((device, code));
        if matches!(learn.screen, Screen::Browse { .. }) {
            self.learn_select(device, code, code, None, true);
        }
        self.nudge_render();
        true
    }

    fn learn_select(&mut self, device: Option<u32>, physical: u16, code: u16, sym_name: Option<String>, button: bool) {
        let key_name = crate::evdev_keys::key_name(code).map_or_else(|| code.to_string(), str::to_owned);
        let axis = !button && self.key_has_axis(self.input_device.as_ref().map(|d| d.node.as_str()), physical);
        let selected = Selected { device, physical, code, key_name, sym_name, button, axis };
        let card = self.learn_card(device);
        let (rows, notice) = self.learn_rows_for(&selected);
        if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
            learn.select(selected, card, rows);
            learn.notice = notice;
        }
    }

    fn learn_card(&self, device: Option<u32>) -> DeviceCard {
        match device.and_then(|id| self.devices.get(id)) {
            Some(d) => {
                let profile = self.device_profiles.find(d.vendor, d.product, &d.name).cloned();
                DeviceCard {
                    name: profile.as_ref().map_or_else(|| d.name.clone(), |p| p.name.clone()),
                    profile,
                    seen: d.seen_keys.iter().copied().collect(),
                }
            }
            None => DeviceCard { name: "Keyboard".to_owned(), profile: None, seen: Vec::new() },
        }
    }

    fn learn_refresh_rows(&mut self) {
        let Some(selected) = self.bar_runtime.popup.learn.as_ref().and_then(|l| l.selected.clone()) else { return };
        let (rows, notice) = self.learn_rows_for(&selected);
        if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
            learn.set_rows(rows);
            if notice.is_some() {
                learn.notice = notice;
            }
        }
    }

    /// Everything bound to the key in the current layer state, plus its unbound standard slots.
    fn learn_rows_for(&self, selected: &Selected) -> (Vec<Row>, Option<String>) {
        let Some((_, raw, prov)) = crate::config::load_raw_sources() else {
            return (Vec::new(), Some("There is no config directory to read bindings from".to_owned()));
        };
        let facts = device_facts(&self.devices, selected.device);
        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
        let layers = self.active_layer_refs();
        let sel = KeySel { physical: selected.physical, code: selected.code, key_name: &selected.key_name, sym_name: selected.sym_name.as_deref(), button: selected.button, axis: selected.axis };
        (learn_rows::build_rows(&raw, &prov, &layers, &applies, &sel), None)
    }

    fn learn_apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Stay => {}
            Outcome::Close => self.learn_close(),
            Outcome::Write(request) => self.learn_write(*request),
        }
    }

    fn learn_notice(&mut self, text: String) {
        if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
            learn.notice = Some(text);
        }
    }

    /// Carry out an assignment: edit the file the binding came from, or the
    /// device's file, or a new one. The config watcher reloads it from there.
    fn learn_write(&mut self, request: WriteRequest) {
        let Some((dir, raw, prov)) = crate::config::load_raw_sources() else {
            return self.learn_notice("There is no config directory to write to".to_owned());
        };
        let device = self.bar_runtime.popup.learn.as_ref().and_then(|l| l.selected.as_ref()).and_then(|s| s.device);
        let result: Result<String, String> = match request {
            WriteRequest::Clear { row } => match &row.source {
                Some(source) => apply_to_file(&dir.join(&source.file), &source.table, &Edit::Remove { key: &source.key })
                    .map(|_| format!("Cleared {} in {}", row.trigger, source.file.display()))
                    .map_err(|e| e.to_string()),
                None => Err("Nothing to clear".to_owned()),
            },
            WriteRequest::Set { row, chain } => {
                let Some(value) = chain_value(&chain) else { return };
                match &row.source {
                    Some(source) => {
                        let value = learn_rows::keep_description(lookup(&raw, &source.table, &source.key), value);
                        apply_to_file(&dir.join(&source.file), &source.table, &Edit::Set { key: &source.key, value: &value })
                            .map(|_| format!("Saved {} in {}", row.trigger, source.file.display()))
                            .map_err(|e| e.to_string())
                    }
                    None => {
                        let facts = device_facts(&self.devices, device);
                        let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
                        let target = match device {
                            Some(_) => learn_rows::device_table(&raw, &prov, &applies),
                            None => learn_rows::global_table(&prov),
                        };
                        match target {
                            Some((table, file)) => apply_to_file(&dir.join(&file), &table, &Edit::Set { key: &row.trigger, value: &value })
                                .map(|_| format!("Saved {} in {}", row.trigger, file.display()))
                                .map_err(|e| e.to_string()),
                            None => {
                                let suggested = device.and_then(|id| self.devices.get(id)).map_or_else(|| "keybinds".to_owned(), |d| camel_case(&d.name));
                                if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
                                    learn.ask_file_name(row, chain, &suggested);
                                }
                                return;
                            }
                        }
                    }
                }
            }
            WriteRequest::SetEntry { row, value } => match &row.source {
                Some(source) => apply_to_file(&dir.join(&source.file), &source.table, &Edit::Set { key: &source.key, value: &value })
                    .map(|_| format!("Saved {} in {}", row.trigger, source.file.display()))
                    .map_err(|e| e.to_string()),
                None => {
                    let facts = device_facts(&self.devices, device);
                    let applies = |text: &str| BindingSelector::parse(text).is_some_and(|s| facts.as_ref().is_some_and(|f| s.matches(f)));
                    let target = match device {
                        Some(_) => learn_rows::entry_table(&raw, &prov, &applies, row.group),
                        None => learn_rows::global_table(&prov).map(|(_, file)| (global_entry_table(row.group), file)),
                    };
                    match target {
                        Some((table, file)) => apply_to_file(&dir.join(&file), &table, &Edit::Set { key: &row.trigger, value: &value })
                            .map(|_| format!("Saved {} in {}", row.trigger, file.display()))
                            .map_err(|e| e.to_string()),
                        None => {
                            let suggested = device.and_then(|id| self.devices.get(id)).map_or_else(|| "input".to_owned(), |d| camel_case(&d.name));
                            if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
                                learn.ask_entry_file_name(row, value, &suggested);
                            }
                            return;
                        }
                    }
                }
            },
            WriteRequest::NewFileEntry { row, value, stem } => {
                let (table, header) = match device.and_then(|id| self.devices.get(id)) {
                    Some(d) => (
                        vec![entry_kind(row.group).to_owned(), "device".to_owned(), format!("{:04x}:{:04x}", d.vendor, d.product)],
                        format!("{} for {}. Created by Rubix learn mode.", entry_kind(row.group), d.name),
                    ),
                    None => (global_entry_table(row.group), "Global input settings. Created by Rubix learn mode.".to_owned()),
                };
                apply_to_new_file(&dir, &stem, &header, &table, &Edit::Set { key: &row.trigger, value: &value })
                    .map(|path| format!("Saved {} in {}", row.trigger, path.display()))
                    .map_err(|e| e.to_string())
            }
            WriteRequest::NewFile { row, chain, stem } => {
                let Some(value) = chain_value(&chain) else { return };
                let (table, header) = match device.and_then(|id| self.devices.get(id)) {
                    Some(d) => (
                        vec!["keybinds".to_owned(), "device".to_owned(), format!("{:04x}:{:04x}", d.vendor, d.product)],
                        format!("Bindings for {}. Created by Rubix learn mode.", d.name),
                    ),
                    None => (vec!["keybinds".to_owned()], "Global bindings. Created by Rubix learn mode.".to_owned()),
                };
                apply_to_new_file(&dir, &stem, &header, &table, &Edit::Set { key: &row.trigger, value: &value })
                    .map(|path| format!("Saved {} in {}", row.trigger, path.display()))
                    .map_err(|e| e.to_string())
            }
        };
        match result {
            Ok(text) => {
                self.learn_notice(text);
                self.learn_refresh_rows_keep_notice();
            }
            Err(e) => self.learn_notice(format!("Could not write: {e}")),
        }
        self.nudge_render();
    }

    fn learn_refresh_rows_keep_notice(&mut self) {
        let notice = self.bar_runtime.popup.learn.as_ref().and_then(|l| l.notice.clone());
        self.learn_refresh_rows();
        if let Some(learn) = self.bar_runtime.popup.learn.as_mut() {
            learn.notice = notice;
        }
    }
}

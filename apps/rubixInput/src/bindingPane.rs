//! Right pane: the selected key's trigger rows, grouped, with edit / clear / add.
use std::{cell::RefCell, collections::HashSet, rc::{Rc, Weak}};

use gtk4 as gtk;
use gtk::{gdk, glib, prelude::*};
use serde_json::{json, Value};

use crate::{
    actionEditor::{self, ChainSpec, EntrySpec},
    app::App,
    chordEditor::{ChordEdit, ChordSpec},
    chordMath::{canonical_mod, split_chord},
    clipboard::{compatible, is_entry_group, Clip},
    confirm::confirm,
    model::{scroll_directions, value_to_actions, KeyBindings, Row, SCROLL_KEY},
};

/// Every Paste button of the current rows with its row's group, so the clipboard can show or hide them.
type Pastes = Rc<RefCell<Vec<(gtk::Button, String)>>>;

/// Role is called Modifier in the UI; IPC and config keep `Role`.
fn group_title(group: &str) -> &str {
    if group == "Role" { "Modifier" } else { group }
}

fn group_hint(group: &str) -> Option<&'static str> {
    Some(match group {
        "Remap" => "Make this key send a different key",
        "Role" => "Hold this key to act as a modifier for other keys",
        "Typing" => "Types normally; a hold or long press does something else",
        "Tap" => "Short press",
        "LongTap" => "Held past the long-tap time",
        "DoubleTap" => "Two quick taps",
        "Hold" => "Held at depth",
        "Analog" => "Fires at a depth on analog keys",
        "Chord" => "Fires with these modifiers held",
        "Pointer" => "Mouse buttons and scroll",
        _ => return None,
    })
}

pub struct BindingPane {
    pub root: gtk::Box,
    title: gtk::Label,
    list: gtk::ListBox,
    // Groups whose unreachable rows the user chose to show; survives the refresh after a write.
    show_unreachable: Rc<RefCell<HashSet<String>>>,
    pastes: Pastes,
}

impl BindingPane {
    pub fn new() -> BindingPane {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_margin_top(8);
        root.set_margin_start(8);
        root.set_margin_end(8);
        let title = gtk::Label::new(Some("Select a key"));
        title.set_xalign(0.0);
        title.add_css_class("title-3");
        root.append(&title);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).build();
        scroll.add_css_class("card");
        root.append(&scroll);
        BindingPane { root, title, list, show_unreachable: Rc::new(RefCell::new(HashSet::new())), pastes: Rc::new(RefCell::new(Vec::new())) }
    }

    /// Show a Paste button only where the clipboard's contents could go.
    pub fn refresh_paste(&self, clip: Option<&Clip>) {
        for (button, group) in self.pastes.borrow().iter() {
            button.set_visible(clip.is_some_and(|c| compatible(&c.group, group)));
        }
    }

    fn empty(&self) {
        self.pastes.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
    }

    pub fn clear(&self, message: &str) {
        self.title.set_text(message);
        self.empty();
    }

    pub fn set_bindings(&self, app: &Weak<App>, device_name: &str, kb: &KeyBindings) {
        self.title.set_text(&if kb.key.is_empty() || kb.key == kb.physical {
            format!("{device_name}  /  {}", kb.physical)
        } else {
            format!("{device_name}  /  {} (acts as {})", kb.physical, kb.key)
        });
        self.empty();
        self.list.set_selection_mode(gtk::SelectionMode::None);
        let mods = app.upgrade().and_then(|a| a.st.borrow().sel_key.as_ref().map(|k| k.mods.clone())).unwrap_or_default();
        let mut groups: Vec<(&str, Vec<&Row>)> = Vec::new();
        for row in &kb.rows {
            // The analog panel owns depth slots, including the empty "add a slot" row.
            if row.group == "Analog" && row.trigger.is_empty() {
                continue;
            }
            match groups.last_mut() {
                Some((g, rows)) if *g == row.group => rows.push(row),
                _ => groups.push((&row.group, vec![row])),
            }
        }
        if !kb.button && !groups.iter().any(|(g, _)| *g == "Chord") {
            let at = groups.iter().position(|(g, _)| *g == "Pointer").unwrap_or(groups.len());
            groups.insert(at, ("Chord", Vec::new()));
        }
        for (group, rows) in groups {
            let header = gtk::ListBoxRow::new();
            header.set_selectable(false);
            header.set_activatable(false);
            header.add_css_class("groupHeader");
            let label = gtk::Label::new(Some(group_title(group)));
            label.set_xalign(0.0);
            let head = gtk::Box::new(gtk::Orientation::Vertical, 0);
            head.append(&label);
            if let Some(hint) = group_hint(group) {
                let hint = gtk::Label::new(Some(hint));
                hint.set_xalign(0.0);
                hint.add_css_class("muted");
                head.append(&hint);
            }
            if group == "Chord" && !kb.button {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                head.set_hexpand(true);
                line.append(&head);
                let add = gtk::Button::with_label("+ Chord");
                add.set_valign(gtk::Align::Center);
                let (a, scopes, device, key, name) = (app.clone(), kb.scopes.clone(), kb.device, chord_key(kb), kb.key.clone());
                let mods = mods.clone();
                add.connect_clicked(move |_| {
                    let Some(app) = a.upgrade() else { return };
                    let sym = app.st.borrow().sel_key.as_ref().and_then(|k| k.sym.clone());
                    let key = key.clone().or(sym).unwrap_or_else(|| name.clone());
                    actionEditor::open_chain(&app, ChainSpec {
                        title: "Add chord".to_owned(),
                        trigger: String::new(),
                        device,
                        initial: Vec::new(),
                        fixed_target: None,
                        scopes: scopes.clone(),
                        chord: Some(ChordSpec { key, mods: mods.clone(), device, edit: None, pointer: false, choices: Vec::new() }),
                    });
                });
                line.append(&add);
                header.set_child(Some(&line));
            } else if group == "Pointer" && kb.button {
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                head.set_hexpand(true);
                line.append(&head);
                let kinds = if kb.physical == SCROLL_KEY {
                    let horizontal = app.upgrade().is_some_and(|a| a.st.borrow().devices.iter().any(|d| Some(d.id) == kb.device && d.hwheel));
                    let choices: Vec<String> = scroll_directions(horizontal).into_iter().map(str::to_owned).collect();
                    vec![("Scroll", choices[0].clone(), choices)]
                } else {
                    pointer_kinds(&rows).into_iter().map(|(label, key)| (label, key, Vec::new())).collect()
                };
                for (label, key, choices) in kinds {
                    let add = gtk::Button::with_label(&format!("+ {label} with modifier"));
                    add.set_valign(gtk::Align::Center);
                    let (a, scopes, device) = (app.clone(), kb.scopes.clone(), kb.device);
                    add.connect_clicked(move |_| {
                        let Some(app) = a.upgrade() else { return };
                        actionEditor::open_chain(&app, ChainSpec {
                            title: format!("Add {} with modifier", if choices.is_empty() { &key } else { label }),
                            trigger: key.clone(),
                            device,
                            initial: Vec::new(),
                            fixed_target: None,
                            scopes: scopes.clone(),
                            chord: Some(ChordSpec { key: key.clone(), mods: Vec::new(), device, edit: None, pointer: true, choices: choices.clone() }),
                        });
                    });
                    line.append(&add);
                }
                header.set_child(Some(&line));
            } else {
                header.set_child(Some(&head));
            }
            self.list.append(&header);
            let hidden: Vec<&Row> = rows.iter().copied().filter(|r| !r.reachable).collect();
            for row in rows.iter().filter(|r| r.reachable) {
                let built = build_row(app, kb, row, &self.pastes);
                self.list.append(&built);
                if !mods.is_empty() && row.group == "Chord" && row.source.as_ref().is_some_and(|s| same_mods(&split_chord(&s.key).0, &mods)) {
                    self.list.set_selection_mode(gtk::SelectionMode::Single);
                    self.list.select_row(Some(&built));
                    glib::idle_add_local_once(move || {
                        built.grab_focus();
                    });
                }
            }
            if hidden.is_empty() {
                continue;
            }
            let shown = self.show_unreachable.borrow().contains(group);
            let rows_widgets: Vec<gtk::ListBoxRow> = hidden.iter().map(|r| build_unreachable(app, kb, r, shown, &self.pastes)).collect();
            let toggle_row = gtk::ListBoxRow::new();
            toggle_row.set_selectable(false);
            toggle_row.set_activatable(false);
            let toggle = gtk::ToggleButton::with_label(&toggle_text(hidden.len(), shown));
            toggle.set_active(shown);
            toggle.set_halign(gtk::Align::Start);
            toggle_row.set_child(Some(&toggle));
            self.list.append(&toggle_row);
            for w in &rows_widgets {
                self.list.append(w);
            }
            let (state, group, count) = (self.show_unreachable.clone(), group.to_owned(), hidden.len());
            toggle.connect_toggled(move |t| {
                let on = t.is_active();
                t.set_label(&toggle_text(count, on));
                if on {
                    state.borrow_mut().insert(group.clone());
                } else {
                    state.borrow_mut().remove(&group);
                }
                for w in &rows_widgets {
                    w.set_visible(on);
                }
            });
        }
    }
}

/// The key as existing chords of this key spell it, else None (the caller falls back to the keysym, then the key name).
fn chord_key(kb: &KeyBindings) -> Option<String> {
    let row = kb.rows.iter().find(|r| r.group == "Chord" && r.source.is_some())?;
    Some(split_chord(&row.source.as_ref()?.key).1)
}

/// The button's click and drag triggers (as ("Click", "LeftClick")), taken from its Pointer rows.
fn pointer_kinds(rows: &[&Row]) -> Vec<(&'static str, String)> {
    let keys: Vec<String> = rows.iter().map(|r| split_chord(&r.trigger).1).collect();
    let drag = keys.iter().find(|k| k.to_ascii_lowercase().ends_with("drag")).cloned();
    let click = keys.into_iter().find(|k| !k.to_ascii_lowercase().ends_with("drag"));
    click.map(|k| ("Click", k)).into_iter().chain(drag.map(|k| ("Drag", k))).collect()
}

fn same_mods(a: &[String], b: &[String]) -> bool {
    let norm = |m: &[String]| {
        let mut v: Vec<String> = m.iter().map(|t| canonical_mod(t).to_ascii_lowercase()).collect();
        v.sort();
        v.dedup();
        v
    };
    norm(a) == norm(b)
}

fn toggle_text(count: usize, shown: bool) -> String {
    if shown { format!("Hide {count} unreachable") } else { format!("Show {count} unreachable") }
}

/// A row that cannot fire from this key: dimmed, with the reason under it.
fn build_unreachable(app: &Weak<App>, kb: &KeyBindings, row: &Row, visible: bool, pastes: &Pastes) -> gtk::ListBoxRow {
    let out = build_row(app, kb, row, pastes);
    out.add_css_class("unreachable");
    if let Some(line) = out.child() {
        out.set_child(gtk::Widget::NONE);
        let stack = gtk::Box::new(gtk::Orientation::Vertical, 2);
        stack.append(&line);
        let note = gtk::Label::new(row.note.as_deref());
        note.set_xalign(0.0);
        note.add_css_class("muted");
        stack.append(&note);
        out.set_child(Some(&stack));
    }
    out.set_visible(visible);
    out
}

fn build_row(app: &Weak<App>, kb: &KeyBindings, row: &Row, pastes: &Pastes) -> gtk::ListBoxRow {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let out = gtk::ListBoxRow::new();
    out.set_selectable(false);
    out.set_activatable(false);
    out.set_child(Some(&line));
    if row.shadowed {
        out.add_css_class("shadowed");
    }
    let device = kb.device;

    let Some(source) = row.source.clone() else {
        let add = gtk::Button::with_label(&format!("+ {}", group_title(&row.group)));
        add.set_sensitive(row.editable);
        add.set_tooltip_text(Some(&row.trigger));
        let (a, slot, scopes) = (app.clone(), row.clone(), kb.scopes.clone());
        add.connect_clicked(move |_| {
            let Some(app) = a.upgrade() else { return };
            if is_entry_group(&slot.group) {
                actionEditor::open_entry(&app, EntrySpec {
                    title: format!("Add {}", group_title(&slot.group)),
                    trigger: slot.trigger.clone(),
                    device,
                    group: slot.group.clone(),
                    initial: Value::Null,
                    target: None,
                });
            } else {
                actionEditor::open_chain(&app, ChainSpec {
                    title: format!("Add {}", slot.trigger),
                    trigger: slot.trigger.clone(),
                    device,
                    initial: Vec::new(),
                    fixed_target: None,
                    scopes: scopes.clone(),
                    chord: None,
                });
            }
        });
        line.append(&add);
        if row.editable {
            line.append(&paste_button(app, pastes, row, device));
            wire_row(&out, app, row, device, None);
        }
        return out;
    };

    let trigger = gtk::Label::new(Some(&source.key));
    trigger.set_xalign(0.0);
    trigger.set_width_chars(14);
    line.append(&trigger);
    let scope = gtk::Label::new(Some(&row.scope));
    scope.add_css_class("muted");
    scope.set_width_chars(18);
    scope.set_xalign(0.0);
    line.append(&scope);
    let summary = gtk::Label::new(Some(&row.summary));
    summary.set_xalign(0.0);
    summary.set_hexpand(true);
    summary.set_ellipsize(gtk::pango::EllipsizeMode::End);
    summary.set_tooltip_text(Some(&row.summary));
    line.append(&summary);
    if !row.editable {
        return out;
    }

    let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy.set_tooltip_text(Some("Copy this binding"));
    let (a, row2) = (app.clone(), row.clone());
    copy.connect_clicked(move |_| copy_row(&a, &row2));
    line.append(&copy);
    line.append(&paste_button(app, pastes, row, device));
    wire_row(&out, app, row, device, Some(&source));

    let edit = gtk::Button::from_icon_name("document-edit-symbolic");
    edit.set_tooltip_text(Some("Edit"));
    let (a, row2, src) = (app.clone(), row.clone(), source.clone());
    edit.connect_clicked(move |_| {
        let Some(app) = a.upgrade() else { return };
        if row2.group == "Chord" {
            let (mods, key) = split_chord(&src.key);
            actionEditor::open_chain(&app, ChainSpec {
                title: format!("Edit {}", src.key),
                trigger: src.key.clone(),
                device,
                initial: value_to_actions(&row2.value),
                fixed_target: Some(src.target()),
                scopes: Vec::new(),
                chord: Some(ChordSpec {
                    key,
                    mods,
                    device,
                    pointer: false,
                    choices: Vec::new(),
                    edit: Some(ChordEdit { scope: row2.scope.clone(), source: src.clone(), actions: value_to_actions(&row2.value) }),
                }),
            });
        } else if is_entry_group(&row2.group) {
            actionEditor::open_entry(&app, EntrySpec {
                title: format!("Edit {}", group_title(&row2.group)),
                trigger: src.key.clone(),
                device,
                group: row2.group.clone(),
                initial: row2.value.clone(),
                target: Some(src.target()),
            });
        } else {
            actionEditor::open_chain(&app, ChainSpec {
                title: format!("Edit {}", src.key),
                trigger: src.key.clone(),
                device,
                initial: value_to_actions(&row2.value),
                fixed_target: Some(src.target()),
                scopes: Vec::new(),
                chord: None,
            });
        }
    });
    line.append(&edit);

    let clear = gtk::Button::from_icon_name("edit-delete-symbolic");
    clear.set_tooltip_text(Some("Clear this binding"));
    let a = app.clone();
    clear.connect_clicked(move |_| {
        if let Some(app) = a.upgrade() {
            app.clear_binding(&source.key, source.target());
        }
    });
    line.append(&clear);
    out
}

fn copy_row(app: &Weak<App>, row: &Row) {
    if let Some(app) = app.upgrade() {
        app.set_clip(Clip { group: row.group.clone(), value: row.value.clone() });
    }
}

fn paste_button(app: &Weak<App>, pastes: &Pastes, row: &Row, device: Option<u32>) -> gtk::Button {
    let paste = gtk::Button::from_icon_name("edit-paste-symbolic");
    paste.set_tooltip_text(Some("Paste the copied binding here"));
    let compat = app.upgrade().is_some_and(|a| a.clip.borrow().as_ref().is_some_and(|c| compatible(&c.group, &row.group)));
    paste.set_visible(compat);
    pastes.borrow_mut().push((paste.clone(), row.group.clone()));
    let (a, row) = (app.clone(), row.clone());
    paste.connect_clicked(move |b| {
        let clip = a.upgrade().and_then(|app| app.clip.borrow().clone());
        if let Some(clip) = clip {
            paste_into(&a, b, &row, device, &clip);
        }
    });
    paste
}

/// Write `clip` to the row's trigger: in place when the row is bound (after asking), else to the
/// default table like a new binding.
fn paste_into(app: &Weak<App>, anchor: &impl IsA<gtk::Widget>, row: &Row, device: Option<u32>, clip: &Clip) {
    if !compatible(&clip.group, &row.group) || !row.editable {
        return;
    }
    let (a, row2, clip) = (app.clone(), row.clone(), clip.clone());
    let write = move || {
        let Some(app) = a.upgrade() else { return };
        let (trigger, target) = match &row2.source {
            Some(src) => (src.key.clone(), Some(src.target())),
            None => (row2.trigger.clone(), None),
        };
        if is_entry_group(&row2.group) {
            app.set_entry(device, &row2.group, &trigger, clip.value.clone(), target);
        } else {
            app.set_binding(device, &trigger, value_to_actions(&clip.value), target);
        }
    };
    if row.source.is_some() {
        confirm(anchor, "Replace the existing binding?", "Replace", write);
    } else {
        write();
    }
}

/// Ctrl+C / Ctrl+V on the focused row, drag from bound rows, drop onto any editable row.
fn wire_row(out: &gtk::ListBoxRow, app: &Weak<App>, row: &Row, device: Option<u32>, source: Option<&crate::model::Source>) {
    out.set_focusable(true);
    let keys = gtk::EventControllerKey::new();
    let (a, r, bound) = (app.clone(), row.clone(), source.is_some());
    let widget = out.clone();
    keys.connect_key_pressed(move |_, key, _, state| {
        if !state.contains(gdk::ModifierType::CONTROL_MASK) {
            return glib::Propagation::Proceed;
        }
        if key == gdk::Key::c && bound {
            copy_row(&a, &r);
            return glib::Propagation::Stop;
        }
        if key == gdk::Key::v {
            let clip = a.upgrade().and_then(|app| app.clip.borrow().clone());
            if let Some(clip) = clip {
                paste_into(&a, &widget, &r, device, &clip);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    out.add_controller(keys);

    let from = source.map(|s| json!([s.table, s.key]));
    if from.is_some() {
        let drag = gtk::DragSource::new();
        drag.set_actions(gdk::DragAction::COPY);
        let payload = json!({"group": row.group, "value": row.value, "from": from}).to_string();
        drag.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&payload.to_value())));
        out.add_controller(drag);
    }
    let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::COPY);
    let (a, r, widget) = (app.clone(), row.clone(), out.clone());
    drop.connect_drop(move |_, value, _, _| {
        let Some(payload) = value.get::<String>().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return false };
        let (Some(group), true) = (payload["group"].as_str(), payload.get("value").is_some()) else { return false };
        let same = r.source.as_ref().is_some_and(|s| payload["from"] == json!([s.table, s.key]));
        if same {
            return false;
        }
        let clip = Clip { group: group.to_owned(), value: payload["value"].clone() };
        paste_into(&a, &widget, &r, device, &clip);
        true
    });
    out.add_controller(drop);
}

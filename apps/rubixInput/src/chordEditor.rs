//! The chord part of the binding editor: modifier toggles, a key recorder, the scope chooser and
//! the conflict check before a chord is written.
use std::{cell::Cell, rc::Rc};

use gtk4 as gtk;
use gtk::prelude::*;
use serde_json::Value;

use crate::{
    app::App,
    chordMath::{build_chord, canonical_mod, clears_for, conflict_message, find_conflicts, REAL_MODS},
    confirm::confirm,
    model::{value_to_actions, Scope, Source},
};

/// An existing chord row being edited: its scope label, where it lives and what it does.
pub struct ChordEdit {
    pub scope: String,
    pub source: Source,
    pub actions: Vec<Value>,
}

pub struct ChordSpec {
    /// The key part of the trigger (`Tab`).
    pub key: String,
    /// Modifiers to start with.
    pub mods: Vec<String>,
    pub device: Option<u32>,
    pub edit: Option<ChordEdit>,
    /// A pointer trigger: the key is a button's click or drag, not something to record.
    pub pointer: bool,
    /// Pointer keys to choose between (the scroll directions); empty when `key` is fixed.
    pub choices: Vec<String>,
}

pub struct ChordUi {
    pub root: gtk::Box,
    toggles: Vec<(String, gtk::ToggleButton)>,
    scope_dd: Option<gtk::DropDown>,
    scopes: Vec<Scope>,
    spec: ChordSpec,
    key_of: Rc<dyn Fn() -> String>,
    recording: Rc<Cell<bool>>,
}

impl ChordUi {
    pub fn new(app: &Rc<App>, spec: ChordSpec, scopes: &[Scope]) -> ChordUi {
        let virtuals: Vec<String> = {
            let mut names: Vec<String> = app.st.borrow().kb.as_ref().map(|kb| kb.modifiers.clone()).unwrap_or_default();
            for m in spec.mods.iter().map(|m| canonical_mod(m)) {
                if !REAL_MODS.contains(&m.as_str()) && !names.contains(&m) {
                    names.push(m);
                }
            }
            names.sort();
            names.dedup();
            names
        };
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let heading = gtk::Label::new(None);
        heading.set_xalign(0.0);
        root.append(&heading);
        let choice_dd = (!spec.choices.is_empty()).then(|| {
            let labels: Vec<&str> = spec.choices.iter().map(String::as_str).collect();
            let dd = gtk::DropDown::from_strings(&labels);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&gtk::Label::new(Some("Direction")));
            row.append(&dd);
            root.append(&row);
            dd
        });
        let key_of: Rc<dyn Fn() -> String> = {
            let (choices, fixed, choice_dd) = (spec.choices.clone(), spec.key.clone(), choice_dd.clone());
            Rc::new(move || choice_dd.as_ref().and_then(|d| choices.get(d.selected() as usize).cloned()).unwrap_or_else(|| fixed.clone()))
        };

        let toggle_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toggle_row.append(&gtk::Label::new(Some("Modifiers")));
        let wanted: Vec<String> = spec.mods.iter().map(|m| canonical_mod(m).to_ascii_lowercase()).collect();
        let toggles: Vec<(String, gtk::ToggleButton)> = REAL_MODS
            .iter()
            .map(|m| (*m).to_owned())
            .chain(virtuals)
            .map(|name| {
                let t = gtk::ToggleButton::with_label(&name);
                t.set_active(wanted.contains(&name.to_ascii_lowercase()));
                toggle_row.append(&t);
                (name, t)
            })
            .collect();
        let record = gtk::ToggleButton::with_label("Record");
        record.set_tooltip_text(Some("Hold the modifiers and press the key"));
        if !spec.pointer {
            toggle_row.append(&record);
        }
        let scroller = gtk::ScrolledWindow::builder().child(&toggle_row).vscrollbar_policy(gtk::PolicyType::Never).build();
        root.append(&scroller);
        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.add_css_class("muted");
        root.append(&status);

        let scope_dd = spec.edit.is_none().then(|| {
            let labels: Vec<&str> = scopes.iter().map(|s| s.label.as_str()).collect();
            let dd = gtk::DropDown::from_strings(&labels);
            let preferred = scopes.iter().position(|s| s.label.starts_with("device")).unwrap_or(0);
            dd.set_selected(preferred as u32);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&gtk::Label::new(Some("Write to")));
            row.append(&dd);
            root.append(&row);
            dd
        });

        let ui = ChordUi { root, toggles, scope_dd, scopes: scopes.to_vec(), spec, key_of, recording: Rc::new(Cell::new(false)) };
        let refresh = {
            let (heading, toggles, key_of) = (heading, ui.toggles.clone(), ui.key_of.clone());
            Rc::new(move || heading.set_text(&format!("Trigger  {}", build_chord(&active(&toggles), &key_of()))))
        };
        refresh();
        for (_, t) in &ui.toggles {
            let r = refresh.clone();
            t.connect_toggled(move |_| r());
        }
        if let Some(dd) = &choice_dd {
            let r = refresh.clone();
            dd.connect_selected_notify(move |_| r());
        }
        {
            let (app, toggles, status, recording, key) = (Rc::downgrade(app), ui.toggles.clone(), status, ui.recording.clone(), ui.spec.key.clone());
            record.connect_toggled(move |b| {
                let Some(app) = app.upgrade() else { return };
                if !b.is_active() {
                    if recording.replace(false) {
                        app.cancel_chord_capture();
                        status.set_text("");
                    }
                    return;
                }
                if recording.replace(true) {
                    return;
                }
                status.set_text(&format!("Hold the modifiers and press {key}"));
                let (b, toggles, status, recording) = (b.clone(), toggles.clone(), status.clone(), recording.clone());
                app.start_chord_capture(Rc::new(move |mods| {
                    recording.set(false);
                    b.set_active(false);
                    match mods {
                        Some(mods) => {
                            let held: Vec<String> = mods.iter().map(|m| m.to_ascii_lowercase()).collect();
                            for (name, t) in &toggles {
                                t.set_active(held.contains(&name.to_ascii_lowercase()));
                            }
                            status.set_text("");
                        }
                        None => status.set_text("Recording ended without a key press."),
                    }
                }));
            });
        }
        ui
    }

    pub fn trigger(&self) -> String {
        build_chord(&active(&self.toggles), &(self.key_of)())
    }

    /// Stop an unfinished recording (the dialog is closing).
    pub fn cancel(&self, app: &App) {
        if self.recording.replace(false) {
            app.cancel_chord_capture();
        }
    }

    /// Check for conflicts, then write. `done` runs once the write has been sent.
    pub fn commit(&self, app: &Rc<App>, anchor: &impl IsA<gtk::Widget>, actions: Vec<Value>, done: impl Fn() + 'static) {
        let trigger = self.trigger();
        let (target_label, target) = match (&self.spec.edit, &self.scope_dd) {
            (Some(e), _) => (e.scope.clone(), e.source.target()),
            (None, Some(dd)) => match self.scopes.get(dd.selected() as usize) {
                Some(s) => (s.label.clone(), s.target()),
                None => return,
            },
            (None, None) => return,
        };
        let Some(kb) = app.st.borrow().kb.clone() else { return };
        let order: Vec<String> = kb.scopes.iter().map(|s| s.label.clone()).collect();
        let existing: Vec<(String, String)> = kb
            .rows
            .iter()
            .filter(|r| r.group == "Chord" || r.group == "Pointer")
            .filter_map(|r| r.source.as_ref().map(|s| (r.scope.clone(), s.key.clone())))
            .collect();
        let old_key = self.spec.edit.as_ref().map(|e| e.source.key.clone());
        let ignore = self.spec.edit.as_ref().map(|e| (e.scope.as_str(), e.source.key.as_str()));
        let conflicts = find_conflicts(&trigger, &target_label, ignore, &order, &existing);
        let clears: Vec<(String, Vec<Value>)> = clears_for(old_key.as_deref(), &trigger, &conflicts.same_scope)
            .into_iter()
            .map(|key| {
                let old = match &self.spec.edit {
                    Some(e) if Some(&key) == old_key.as_ref() => e.actions.clone(),
                    _ => kb
                        .rows
                        .iter()
                        .find(|r| r.scope == target_label && r.source.as_ref().is_some_and(|s| s.key == key))
                        .map(|r| value_to_actions(&r.value))
                        .unwrap_or_default(),
                };
                (key, old)
            })
            .collect();
        let device = self.spec.device;
        let (a, trigger2) = (app.clone(), trigger.clone());
        let write = move || {
            a.write_chord(device, &trigger2, actions, target, clears);
            done();
        };
        match conflict_message(&trigger, &conflicts, &target_label) {
            Some(message) => confirm(anchor, &message, if conflicts.same_scope.is_empty() { "Save anyway" } else { "Replace" }, write),
            None => write(),
        }
    }
}

fn active(toggles: &[(String, gtk::ToggleButton)]) -> Vec<String> {
    toggles.iter().filter(|(_, t)| t.is_active()).map(|(n, _)| n.clone()).collect()
}

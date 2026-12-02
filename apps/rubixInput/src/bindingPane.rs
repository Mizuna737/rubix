//! Right pane: the selected key's trigger rows, grouped, with edit / clear / add.
use std::{cell::RefCell, collections::HashSet, rc::{Rc, Weak}};

use gtk4 as gtk;
use gtk::prelude::*;
use serde_json::Value;

use crate::{
    actionEditor::{self, ChainSpec, EntrySpec},
    app::App,
    model::{value_to_actions, KeyBindings, Row},
};

pub struct BindingPane {
    pub root: gtk::Box,
    title: gtk::Label,
    list: gtk::ListBox,
    // Groups whose unreachable rows the user chose to show; survives the refresh after a write.
    show_unreachable: Rc<RefCell<HashSet<String>>>,
}

fn is_entry_group(group: &str) -> bool {
    matches!(group, "Remap" | "Role" | "Typing")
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
        BindingPane { root, title, list, show_unreachable: Rc::new(RefCell::new(HashSet::new())) }
    }

    fn empty(&self) {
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
        for (group, rows) in groups {
            let header = gtk::ListBoxRow::new();
            header.set_selectable(false);
            header.set_activatable(false);
            header.add_css_class("groupHeader");
            let label = gtk::Label::new(Some(group));
            label.set_xalign(0.0);
            header.set_child(Some(&label));
            self.list.append(&header);
            let hidden: Vec<&Row> = rows.iter().copied().filter(|r| !r.reachable).collect();
            for row in rows.iter().filter(|r| r.reachable) {
                self.list.append(&build_row(app, kb, row));
            }
            if hidden.is_empty() {
                continue;
            }
            let shown = self.show_unreachable.borrow().contains(group);
            let rows_widgets: Vec<gtk::ListBoxRow> = hidden.iter().map(|r| build_unreachable(app, kb, r, shown)).collect();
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

fn toggle_text(count: usize, shown: bool) -> String {
    if shown { format!("Hide {count} unreachable") } else { format!("Show {count} unreachable") }
}

/// A row that cannot fire from this key: dimmed, with the reason under it.
fn build_unreachable(app: &Weak<App>, kb: &KeyBindings, row: &Row, visible: bool) -> gtk::ListBoxRow {
    let out = build_row(app, kb, row);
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

fn build_row(app: &Weak<App>, kb: &KeyBindings, row: &Row) -> gtk::ListBoxRow {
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
        let add = gtk::Button::with_label(&format!("+ {}", row.group));
        add.set_sensitive(row.editable);
        add.set_tooltip_text(Some(&row.trigger));
        let (a, row, scopes) = (app.clone(), row.clone(), kb.scopes.clone());
        add.connect_clicked(move |_| {
            let Some(app) = a.upgrade() else { return };
            if is_entry_group(&row.group) {
                actionEditor::open_entry(&app, EntrySpec {
                    title: format!("Add {}", row.group),
                    trigger: row.trigger.clone(),
                    device,
                    group: row.group.clone(),
                    initial: Value::Null,
                    target: None,
                });
            } else {
                actionEditor::open_chain(&app, ChainSpec {
                    title: format!("Add {}", row.trigger),
                    trigger: row.trigger.clone(),
                    device,
                    initial: Vec::new(),
                    fixed_target: None,
                    scopes: scopes.clone(),
                });
            }
        });
        line.append(&add);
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

    let edit = gtk::Button::from_icon_name("document-edit-symbolic");
    edit.set_tooltip_text(Some("Edit"));
    let (a, row2, src) = (app.clone(), row.clone(), source.clone());
    edit.connect_clicked(move |_| {
        let Some(app) = a.upgrade() else { return };
        if is_entry_group(&row2.group) {
            actionEditor::open_entry(&app, EntrySpec {
                title: format!("Edit {}", row2.group),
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

//! Modal editor windows: the action-chain editor for bindings and a plain value editor for
//! Remap / Role / Typing entries.
use std::{cell::RefCell, rc::Rc};

use gtk4 as gtk;
use gtk::prelude::*;
use serde_json::{json, Value};

use crate::{
    app::App,
    chordEditor::{ChordSpec, ChordUi},
    model::{action_label, actions_for, chain_fits, is_drag_trigger, ActionInfo, Scope},
};

pub struct ChainSpec {
    pub title: String,
    pub trigger: String,
    pub device: Option<u32>,
    pub initial: Vec<Value>,
    /// Set when editing an existing row in place; otherwise the user picks a scope.
    pub fixed_target: Option<Value>,
    pub scopes: Vec<Scope>,
    /// A plain chord: modifiers, recording and conflict check replace the fixed trigger.
    pub chord: Option<ChordSpec>,
}

pub struct EntrySpec {
    pub title: String,
    pub trigger: String,
    pub device: Option<u32>,
    pub group: String,
    pub initial: Value,
    pub target: Option<Value>,
}

fn dialog(app: &App, title: &str, w: i32, h: i32) -> (gtk::Window, gtk::Box) {
    let win = gtk::Window::builder()
        .title(title)
        .transient_for(&app.window)
        .modal(true)
        .default_width(w)
        .default_height(h)
        .build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.set_margin_top(10);
    body.set_margin_bottom(10);
    body.set_margin_start(10);
    body.set_margin_end(10);
    win.set_child(Some(&body));
    (win, body)
}

fn string_list(items: &[String]) -> gtk::StringList {
    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
    gtk::StringList::new(&refs)
}

pub fn open_chain(app: &Rc<App>, mut spec: ChainSpec) {
    let (win, body) = dialog(app, &spec.title, 760, 600);
    let chord_ui = spec.chord.take().map(|c| Rc::new(ChordUi::new(app, c, &spec.scopes)));
    if let Some(ui) = &chord_ui {
        body.append(&ui.root);
    } else {
        let heading = gtk::Label::new(Some(&format!("Trigger  {}", spec.trigger)));
        heading.set_xalign(0.0);
        body.append(&heading);
    }

    let scope_dd = gtk::DropDown::new(Some(string_list(
        &std::iter::once("Default (device table)".to_owned())
            .chain(spec.scopes.iter().map(|s| s.label.clone()))
            .collect::<Vec<_>>(),
    )), gtk::Expression::NONE);
    if spec.fixed_target.is_none() && chord_ui.is_none() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.append(&gtk::Label::new(Some("Write to")));
        row.append(&scope_dd);
        body.append(&row);
    }

    let columns = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    columns.set_vexpand(true);
    body.append(&columns);

    let chain: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(spec.initial.clone()));
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    let chain_list = gtk::ListBox::new();
    chain_list.set_selection_mode(gtk::SelectionMode::None);

    // Left: searchable catalog.
    let left = gtk::Box::new(gtk::Orientation::Vertical, 6);
    left.set_size_request(240, -1);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search actions"));
    left.append(&search);
    let drag = is_drag_trigger(&spec.trigger);
    let actions: Vec<ActionInfo> = actions_for(&app.st.borrow().actions, drag);
    let catalog = gtk::ListBox::new();
    for a in &actions {
        let label = gtk::Label::new(Some(&a.name));
        label.set_xalign(0.0);
        catalog.append(&label);
    }
    let names: Vec<String> = actions.iter().map(|a| a.name.to_lowercase()).collect();
    {
        let (catalog, search_ref) = (catalog.clone(), search.clone());
        catalog.set_filter_func(move |row| {
            let query = search_ref.text().to_lowercase();
            names.get(usize::try_from(row.index()).unwrap_or(usize::MAX)).is_some_and(|n| n.contains(&query))
        });
    }
    {
        let catalog = catalog.clone();
        search.connect_search_changed(move |_| catalog.invalidate_filter());
    }
    left.append(&gtk::ScrolledWindow::builder().child(&catalog).vexpand(true).build());
    columns.append(&left);

    // Right: parameter form above the chain.
    let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
    right.set_hexpand(true);
    let form_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let form_hint = gtk::Label::new(Some("Pick an action on the left to add it."));
    form_hint.set_xalign(0.0);
    form_hint.add_css_class("muted");
    form_slot.append(&form_hint);
    right.append(&form_slot);
    let chain_title = gtk::Label::new(Some("Chain (the first applicable action runs)"));
    chain_title.set_xalign(0.0);
    right.append(&chain_title);
    right.append(&gtk::ScrolledWindow::builder().child(&chain_list).vexpand(true).build());
    columns.append(&right);

    refresh_chain(&chain_list, &chain, &save, drag);

    {
        let (chain, chain_list, save, form_slot) = (chain.clone(), chain_list.clone(), save.clone(), form_slot.clone());
        let controls = app.st.borrow().controls.clone();
        catalog.connect_row_selected(move |_, row| {
            let Some(row) = row else { return };
            let Some(info) = actions.get(usize::try_from(row.index()).unwrap_or(usize::MAX)) else { return };
            while let Some(child) = form_slot.first_child() {
                form_slot.remove(&child);
            }
            let (chain, chain_list, save) = (chain.clone(), chain_list.clone(), save.clone());
            let on_add: Rc<dyn Fn(Value)> = Rc::new(move |action| {
                chain.borrow_mut().push(action);
                refresh_chain(&chain_list, &chain, &save, drag);
            });
            form_slot.append(&build_form(info, &controls, on_add));
        });
    }

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    buttons.append(&cancel);
    buttons.append(&save);
    body.append(&buttons);
    {
        let win = win.clone();
        cancel.connect_clicked(move |_| win.close());
    }
    if let Some(ui) = &chord_ui {
        let (ui, app) = (ui.clone(), Rc::downgrade(app));
        win.connect_close_request(move |_| {
            if let Some(app) = app.upgrade() {
                ui.cancel(&app);
            }
            gtk::glib::Propagation::Proceed
        });
    }
    {
        let (win, app) = (win.clone(), app.clone());
        let ChainSpec { trigger, device, fixed_target, scopes, .. } = spec;
        save.connect_clicked(move |save| {
            if let Some(ui) = &chord_ui {
                let win = win.clone();
                ui.commit(&app, save, chain.borrow().clone(), move || win.close());
                return;
            }
            let target = match &fixed_target {
                Some(t) => Some(t.clone()),
                None => match scope_dd.selected() {
                    0 => None,
                    n => scopes.get(n as usize - 1).map(Scope::target),
                },
            };
            app.set_binding(device, &trigger, chain.borrow().clone(), target);
            win.close();
        });
    }
    win.present();
}

fn refresh_chain(list: &gtk::ListBox, chain: &Rc<RefCell<Vec<Value>>>, save: &gtk::Button, drag: bool) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let items = chain.borrow().clone();
    save.set_sensitive(chain_fits(&items, drag));
    for (i, item) in items.iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let label = gtk::Label::new(Some(&action_label(item)));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.append(&label);
        let make = |icon: &str, enabled: bool, f: ChainEdit| {
            let b = gtk::Button::from_icon_name(icon);
            b.set_sensitive(enabled);
            let (list, chain, save) = (list.clone(), chain.clone(), save.clone());
            b.connect_clicked(move |_| {
                f(&mut chain.borrow_mut());
                refresh_chain(&list, &chain, &save, drag);
            });
            b
        };
        row.append(&make("go-up-symbolic", i > 0, Box::new(move |c| c.swap(i, i - 1))));
        row.append(&make("go-down-symbolic", i + 1 < items.len(), Box::new(move |c| c.swap(i, i + 1))));
        row.append(&make("list-remove-symbolic", true, Box::new(move |c| {
            c.remove(i);
        })));
        list.append(&row);
    }
}

fn build_form(info: &ActionInfo, controls: &Value, on_add: Rc<dyn Fn(Value)>) -> gtk::Widget {
    let form = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let title = gtk::Label::new(Some(&info.name));
    title.set_xalign(0.0);
    form.append(&title);
    let add = gtk::Button::with_label(&format!("Add {}", info.name));
    add.set_halign(gtk::Align::End);
    let name = info.name.clone();
    match info.param.as_str() {
        "text" => {
            let entry = gtk::Entry::new();
            entry.set_placeholder_text(info.prompt.as_deref());
            form.append(&entry);
            let submit = {
                let (entry, on_add) = (entry.clone(), on_add.clone());
                move || {
                    let text = entry.text().to_string();
                    if !text.trim().is_empty() {
                        on_add(json!({ name.clone(): text }));
                        entry.set_text("");
                    }
                }
            };
            let submit = Rc::new(submit);
            let s = submit.clone();
            entry.connect_activate(move |_| s());
            add.connect_clicked(move |_| submit());
        }
        "device" => {
            let getter = device_form(&form, controls);
            add.connect_clicked(move |_| {
                if let Some(value) = getter.borrow().as_ref().and_then(|g| g()) {
                    on_add(value);
                }
            });
        }
        _ => {
            add.connect_clicked(move |_| on_add(json!(name.clone())));
        }
    }
    form.append(&add);
    form.upcast()
}

struct DeviceEntry {
    label: String,
    id: String,
    controls: Vec<Value>,
}

type ChainEdit = Box<dyn Fn(&mut Vec<Value>)>;
type ValueGetter = Rc<dyn Fn() -> Value>;
type ActionGetter = Rc<RefCell<Option<Box<dyn Fn() -> Option<Value>>>>>;

/// Builds the DeviceControl pickers into `form`; the returned slot yields the finished action.
fn device_form(form: &gtk::Box, controls: &Value) -> ActionGetter {
    let devices: Vec<DeviceEntry> = controls["addons"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|addon| {
            let addon_name = addon["addon"].as_str().unwrap_or_default().to_owned();
            addon["devices"].as_array().into_iter().flatten().map(move |d| DeviceEntry {
                label: format!("{addon_name} / {}", d["label"].as_str().unwrap_or_default()),
                id: d["device"].as_str().unwrap_or_default().to_owned(),
                controls: d["controls"].as_array().cloned().unwrap_or_default(),
            })
        })
        .collect();
    let getter: ActionGetter = Rc::new(RefCell::new(None));
    if devices.is_empty() {
        let note = gtk::Label::new(Some("No device controls are available."));
        note.add_css_class("muted");
        form.append(&note);
        return getter;
    }
    let devices = Rc::new(devices);
    let device_dd = gtk::DropDown::new(Some(string_list(&devices.iter().map(|d| d.label.clone()).collect::<Vec<_>>())), gtk::Expression::NONE);
    let control_dd = gtk::DropDown::new(None::<gtk::StringList>, gtk::Expression::NONE);
    let value_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    form.append(&device_dd);
    form.append(&control_dd);
    form.append(&value_slot);
    let value_getter: Rc<RefCell<Option<ValueGetter>>> = Rc::new(RefCell::new(None));

    let rebuild_value = {
        let (devices, device_dd, control_dd, value_slot, value_getter) =
            (devices.clone(), device_dd.clone(), control_dd.clone(), value_slot.clone(), value_getter.clone());
        move || {
            while let Some(child) = value_slot.first_child() {
                value_slot.remove(&child);
            }
            let control = devices
                .get(device_dd.selected() as usize)
                .and_then(|d| d.controls.get(control_dd.selected() as usize));
            *value_getter.borrow_mut() = control.map(|c| {
                let (widget, get) = value_widget(c);
                value_slot.append(&widget);
                get
            });
        }
    };
    let rebuild_value = Rc::new(rebuild_value);
    {
        let (devices, control_dd, rebuild) = (devices.clone(), control_dd.clone(), rebuild_value.clone());
        let device_dd2 = device_dd.clone();
        let fill_controls = Rc::new(move || {
            let labels: Vec<String> = devices
                .get(device_dd2.selected() as usize)
                .map(|d| d.controls.iter().map(|c| c["label"].as_str().unwrap_or_default().to_owned()).collect())
                .unwrap_or_default();
            control_dd.set_model(Some(&string_list(&labels)));
            rebuild();
        });
        let f = fill_controls.clone();
        device_dd.connect_selected_notify(move |_| f());
        fill_controls();
    }
    {
        let rebuild = rebuild_value;
        control_dd.connect_selected_notify(move |_| rebuild());
    }
    let (devices, device_dd, control_dd) = (devices, device_dd, control_dd);
    *getter.borrow_mut() = Some(Box::new(move || {
        let device = devices.get(device_dd.selected() as usize)?;
        let control = device.controls.get(control_dd.selected() as usize)?;
        let value = value_getter.borrow().as_ref()?();
        Some(json!({"DeviceControl": {
            "device": device.id,
            "control": control["control"],
            "value": value,
        }}))
    }));
    getter
}

fn value_widget(control: &Value) -> (gtk::Widget, ValueGetter) {
    match control["kind"].as_str().unwrap_or_default() {
        "Toggle" => {
            let sw = gtk::Switch::new();
            sw.set_halign(gtk::Align::Start);
            sw.set_active(control["value"].as_bool().unwrap_or(true));
            (sw.clone().upcast(), Rc::new(move || json!(sw.is_active())))
        }
        "Choice" => {
            let options: Vec<(String, String)> = control["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| (o["id"].as_str().unwrap_or_default().to_owned(), o["label"].as_str().unwrap_or_default().to_owned()))
                .collect();
            let dd = gtk::DropDown::new(Some(string_list(&options.iter().map(|o| o.1.clone()).collect::<Vec<_>>())), gtk::Expression::NONE);
            (dd.clone().upcast(), Rc::new(move || json!(options.get(dd.selected() as usize).map(|o| o.0.clone()))))
        }
        "Range" => {
            let (min, max) = (control["min"].as_f64().unwrap_or(0.0), control["max"].as_f64().unwrap_or(100.0));
            let step = control["step"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0);
            let spin = gtk::SpinButton::with_range(min, max, step);
            spin.set_value(control["value"].as_f64().unwrap_or(min));
            if step.fract() != 0.0 {
                spin.set_digits(2);
            }
            (spin.clone().upcast(), Rc::new(move || {
                let v = spin.value();
                if v.fract() == 0.0 { json!(v as i64) } else { json!(v) }
            }))
        }
        "Trigger" => {
            let note = gtk::Label::new(Some("No value."));
            note.add_css_class("muted");
            note.set_xalign(0.0);
            (note.upcast(), Rc::new(|| Value::Null))
        }
        kind => {
            let entry = gtk::Entry::new();
            let initial = &control["value"];
            entry.set_text(&if initial.is_null() { String::new() } else { initial.to_string() });
            entry.set_placeholder_text(Some(if kind == "Color" { "#rrggbb" } else { "value as JSON" }));
            let is_color = kind == "Color";
            (entry.clone().upcast(), Rc::new(move || {
                let text = entry.text().to_string();
                match serde_json::from_str::<Value>(&text) {
                    Ok(v) if !is_color => v,
                    _ => json!(text.trim_matches('"')),
                }
            }))
        }
    }
}

/// Plain value editor for Remap / Role / Typing rows: a string, or JSON when it starts with `{` or `[`.
pub fn open_entry(app: &Rc<App>, spec: EntrySpec) {
    let (win, body) = dialog(app, &spec.title, 480, 180);
    let heading = gtk::Label::new(Some(&format!("{}  {}", spec.group, spec.trigger)));
    heading.set_xalign(0.0);
    body.append(&heading);
    let entry = gtk::Entry::new();
    entry.set_text(&match &spec.initial {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    });
    entry.set_placeholder_text(Some("key name, or JSON for a table"));
    body.append(&entry);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&save);
    body.append(&buttons);
    {
        let win = win.clone();
        cancel.connect_clicked(move |_| win.close());
    }
    let submit = {
        let (win, app, entry) = (win.clone(), app.clone(), entry.clone());
        Rc::new(move || {
            let text = entry.text().to_string();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            let value = if trimmed.starts_with('{') || trimmed.starts_with('[') {
                serde_json::from_str(trimmed).unwrap_or_else(|_| json!(trimmed))
            } else {
                json!(trimmed)
            };
            app.set_entry(spec.device, &spec.group, &spec.trigger, value, spec.target.clone());
            win.close();
        })
    };
    let s = submit.clone();
    entry.connect_activate(move |_| s());
    save.connect_clicked(move |_| submit());
    win.present();
}

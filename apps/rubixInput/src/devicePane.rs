//! Left pane: device list, Listen toggle and the key schematic.
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Weak,
};

use gtk4 as gtk;
use gtk::prelude::*;

use crate::{
    app::App,
    model::{Device, Schematic},
};

const UNIT: f64 = 46.0;

pub struct DevicePane {
    pub root: gtk::Box,
    list: gtk::ListBox,
    fixed: gtk::Fixed,
    listen: gtk::ToggleButton,
    status: gtk::Label,
    cancel: gtk::Button,
    buttons: RefCell<HashMap<String, gtk::Button>>,
    ids: RefCell<Vec<u32>>,
    selected_key: RefCell<Option<String>>,
    // Programmatic changes must not echo back as user selections.
    quiet: Cell<bool>,
}

impl DevicePane {
    pub fn new(app: Weak<App>) -> DevicePane {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.set_margin_top(8);
        root.set_margin_bottom(8);
        root.set_margin_start(8);
        root.set_margin_end(8);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let listen = gtk::ToggleButton::with_label("Listen");
        listen.set_tooltip_text(Some("Capture the next physical key press and select it"));
        let status = gtk::Label::new(None);
        status.add_css_class("listening");
        status.set_hexpand(true);
        status.set_xalign(0.0);
        let cancel = gtk::Button::with_label("Cancel");
        cancel.set_visible(false);
        top.append(&listen);
        top.append(&status);
        top.append(&cancel);
        root.append(&top);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let list_scroll = gtk::ScrolledWindow::builder().child(&list).min_content_height(110).max_content_height(160).build();
        list_scroll.set_propagate_natural_height(true);
        root.append(&list_scroll);

        let fixed = gtk::Fixed::new();
        let schem_scroll = gtk::ScrolledWindow::builder().child(&fixed).vexpand(true).hexpand(true).build();
        schem_scroll.add_css_class("card");
        root.append(&schem_scroll);

        let a = app.clone();
        list.connect_row_selected(move |_, row| {
            let (Some(row), Some(app)) = (row, a.upgrade()) else { return };
            let pane = &app.devices;
            if pane.quiet.get() {
                return;
            }
            let id = pane.ids.borrow().get(usize::try_from(row.index()).unwrap_or(usize::MAX)).copied();
            if let Some(id) = id {
                app.select_device(id);
            }
        });
        let a = app.clone();
        listen.connect_toggled(move |btn| {
            let Some(app) = a.upgrade() else { return };
            if app.devices.quiet.get() {
                return;
            }
            app.set_listening(btn.is_active());
        });
        let a = app;
        cancel.connect_clicked(move |_| {
            if let Some(app) = a.upgrade() {
                app.set_listening(false);
            }
        });

        DevicePane {
            root,
            list,
            fixed,
            listen,
            status,
            cancel,
            buttons: RefCell::new(HashMap::new()),
            ids: RefCell::new(Vec::new()),
            selected_key: RefCell::new(None),
            quiet: Cell::new(false),
        }
    }

    pub fn set_devices(&self, devices: &[Device], selected: Option<u32>) {
        self.quiet.set(true);
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut ids = Vec::new();
        for d in devices {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let name = gtk::Label::new(Some(&d.name));
            name.set_xalign(0.0);
            let sub = gtk::Label::new(Some(d.profile.as_deref().unwrap_or("no profile")));
            sub.set_xalign(0.0);
            sub.add_css_class("muted");
            row.append(&name);
            row.append(&sub);
            self.list.append(&row);
            ids.push(d.id);
        }
        if let Some(index) = selected.and_then(|s| ids.iter().position(|i| *i == s)) {
            if let Some(row) = self.list.row_at_index(i32::try_from(index).unwrap_or(0)) {
                self.list.select_row(Some(&row));
            }
        }
        *self.ids.borrow_mut() = ids;
        self.quiet.set(false);
    }

    pub fn set_schematic(&self, app: &Weak<App>, schematic: &Schematic) {
        while let Some(child) = self.fixed.first_child() {
            self.fixed.remove(&child);
        }
        let mut buttons = HashMap::new();
        for k in &schematic.keys {
            let label = k.label.as_deref().unwrap_or(&k.key);
            let button = gtk::Button::with_label(label);
            button.add_css_class("keyCap");
            button.set_tooltip_text(Some(&k.key));
            match k.shape.as_str() {
                "Round" => button.add_css_class("round"),
                "Wheel" => button.add_css_class("wheel"),
                _ => {}
            }
            if k.analog {
                button.add_css_class("analog");
            }
            button.set_size_request(((k.w * UNIT) - 4.0).max(24.0) as i32, ((k.h * UNIT) - 4.0).max(24.0) as i32);
            let (a, key) = (app.clone(), k.key.clone());
            button.connect_clicked(move |_| {
                if let Some(app) = a.upgrade() {
                    app.select_key_by_click(&key);
                }
            });
            self.fixed.put(&button, k.x * UNIT + 6.0, k.y * UNIT + 6.0);
            buttons.insert(k.key.clone(), button);
        }
        *self.buttons.borrow_mut() = buttons;
        let selected = self.selected_key.borrow().clone();
        self.mark_selected(selected.as_deref());
    }

    pub fn mark_selected(&self, key: Option<&str>) {
        *self.selected_key.borrow_mut() = key.map(str::to_owned);
        for (name, button) in self.buttons.borrow().iter() {
            if Some(name.as_str()) == key {
                button.add_css_class("selected");
            } else {
                button.remove_css_class("selected");
            }
        }
    }

    pub fn flash(&self, key: &str, pressed: bool) {
        if let Some(button) = self.buttons.borrow().get(key) {
            if pressed {
                button.add_css_class("pressed");
            } else {
                button.remove_css_class("pressed");
            }
        }
    }

    pub fn clear_flash(&self) {
        for button in self.buttons.borrow().values() {
            button.remove_css_class("pressed");
        }
    }

    pub fn set_listening(&self, on: bool, text: &str) {
        self.quiet.set(true);
        self.listen.set_active(on);
        self.quiet.set(false);
        self.cancel.set_visible(on);
        self.status.set_text(text);
    }
}

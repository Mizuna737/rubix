//! Edit mode for a device's schematic: drag keys, drag the corner handle to resize, an inspector
//! for the selected key and the profile fields. Saving goes through `set_device_profile`.
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
};

use gtk4 as gtk;
use gtk::{gdk, glib, prelude::*};

use crate::{
    app::App,
    confirm::confirm,
    layoutMath::{check_key_name, free_spot, move_key, normalize_key_name, parse_ids, resize_key, Draft, DraftKey},
};

pub const UNIT: f64 = 46.0;
const PAD: f64 = 6.0;
const HANDLE: f64 = 12.0;
const KINDS: [&str; 4] = ["Keyboard", "Keypad", "Mouse", "Other"];
const SHAPES: [&str; 3] = ["Rect", "Round", "Wheel"];

/// What a one-shot capture fills in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LayoutCapture {
    Field,
    Add,
}

struct Session {
    device: u32,
    original: Draft,
    draft: Draft,
    names: HashSet<String>,
    can_reset: bool,
    selected: Option<usize>,
}

#[derive(Clone, Copy)]
enum Mode {
    Move,
    Resize,
}

struct Drag {
    index: usize,
    mode: Mode,
    start: (f64, f64, f64, f64),
}

pub struct LayoutEditor {
    app: Weak<App>,
    pub root: gtk::Box,
    fixed: gtk::Fixed,
    name: gtk::Entry,
    kind: gtk::DropDown,
    ids: gtk::Entry,
    reset: gtk::Button,
    add: gtk::Button,
    inspector: gtk::Box,
    key_entry: gtk::Entry,
    key_status: gtk::Label,
    press: gtk::Button,
    label: gtk::Entry,
    shape: gtk::DropDown,
    s: RefCell<Option<Session>>,
    drag: RefCell<Option<Drag>>,
    quiet: Cell<bool>,
}

fn rect_px(k: &DraftKey) -> (f64, f64, f64, f64) {
    (k.x * UNIT + PAD, k.y * UNIT + PAD, (k.w * UNIT - 4.0).max(24.0), (k.h * UNIT - 4.0).max(24.0))
}

impl LayoutEditor {
    pub fn new(app: Weak<App>, fixed: gtk::Fixed) -> Rc<LayoutEditor> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("card");
        root.set_visible(false);
        let pad = |b: &gtk::Box| {
            b.set_margin_top(6);
            b.set_margin_bottom(6);
            b.set_margin_start(6);
            b.set_margin_end(6);
        };

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        pad(&bar);
        let add = gtk::Button::with_label("Add key");
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        let cancel = gtk::Button::with_label("Cancel");
        let reset = gtk::Button::with_label("Reset to built-in");
        reset.set_visible(false);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        for w in [add.upcast_ref::<gtk::Widget>(), spacer.upcast_ref(), reset.upcast_ref(), cancel.upcast_ref(), save.upcast_ref()] {
            bar.append(w);
        }
        root.append(&bar);

        let fields = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        pad(&fields);
        let name = gtk::Entry::new();
        name.set_placeholder_text(Some("Profile name"));
        name.set_hexpand(true);
        let kind = gtk::DropDown::from_strings(&KINDS);
        let ids = gtk::Entry::new();
        ids.set_placeholder_text(Some("ids, e.g. 1532:0244"));
        ids.set_width_chars(16);
        fields.append(&name);
        fields.append(&kind);
        fields.append(&ids);
        root.append(&fields);

        let inspector = gtk::Box::new(gtk::Orientation::Vertical, 4);
        pad(&inspector);
        inspector.set_visible(false);
        let key_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let key_entry = gtk::Entry::new();
        key_entry.set_placeholder_text(Some("key code"));
        key_entry.set_hexpand(true);
        let press = gtk::Button::with_label("Press key");
        key_row.append(&key_entry);
        key_row.append(&press);
        let key_status = gtk::Label::new(None);
        key_status.set_xalign(0.0);
        key_status.add_css_class("keyError");
        key_status.set_visible(false);
        let detail = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let label = gtk::Entry::new();
        label.set_placeholder_text(Some("label"));
        label.set_hexpand(true);
        let shape = gtk::DropDown::from_strings(&SHAPES);
        let delete = gtk::Button::with_label("Delete key");
        detail.append(&label);
        detail.append(&shape);
        detail.append(&delete);
        inspector.append(&key_row);
        inspector.append(&key_status);
        inspector.append(&detail);
        root.append(&inspector);

        let ed = Rc::new(LayoutEditor {
            app,
            root,
            fixed: fixed.clone(),
            name,
            kind,
            ids,
            reset,
            add,
            inspector,
            key_entry,
            key_status,
            press,
            label,
            shape,
            s: RefCell::new(None),
            drag: RefCell::new(None),
            quiet: Cell::new(false),
        });
        ed.wire(&save, &cancel, &delete);
        ed
    }

    fn wire(self: &Rc<Self>, save: &gtk::Button, cancel: &gtk::Button, delete: &gtk::Button) {
        let e = self.clone();
        self.name.connect_changed(move |w| {
            let text = w.text().to_string();
            e.edit(|d| d.name = text);
        });
        let e = self.clone();
        self.ids.connect_changed(move |w| {
            let ids = parse_ids(&w.text());
            e.edit(|d| d.ids = ids);
        });
        let e = self.clone();
        self.kind.connect_selected_notify(move |w| {
            let kind = KINDS.get(w.selected() as usize).copied().unwrap_or("Other");
            e.edit(|d| d.kind = kind.to_owned());
        });
        let e = self.clone();
        self.label.connect_changed(move |w| {
            let text = w.text().trim().to_owned();
            e.edit_key(|k| k.label = (!text.is_empty()).then_some(text));
        });
        let e = self.clone();
        self.shape.connect_selected_notify(move |w| {
            let shape = SHAPES.get(w.selected() as usize).copied().unwrap_or("Rect");
            e.edit_key(|k| k.shape = shape.to_owned());
        });
        let e = self.clone();
        self.key_entry.connect_changed(move |w| e.key_text_changed(&w.text()));
        let e = self.clone();
        self.press.connect_clicked(move |_| e.start_capture(LayoutCapture::Field));
        let e = self.clone();
        self.add.connect_clicked(move |_| e.start_capture(LayoutCapture::Add));
        let e = self.clone();
        delete.connect_clicked(move |_| e.delete_selected());
        let e = self.clone();
        save.connect_clicked(move |_| e.save());
        let e = self.clone();
        cancel.connect_clicked(move |_| e.request_leave());
        let e = self.clone();
        self.reset.connect_clicked(move |b| {
            let e = e.clone();
            confirm(b, "Delete your layout file and go back to the built-in layout?", "Reset", move || e.reset_to_builtin());
        });

        let drag = gtk::GestureDrag::new();
        let e = self.clone();
        drag.connect_drag_begin(move |_, x, y| e.drag_begin(x, y));
        let e = self.clone();
        drag.connect_drag_update(move |_, ox, oy| e.drag_update(ox, oy));
        let e = self.clone();
        drag.connect_drag_end(move |_, ox, oy| {
            e.drag_update(ox, oy);
            *e.drag.borrow_mut() = None;
        });
        self.fixed.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        let e = self.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if e.active() && key == gdk::Key::Delete {
                e.delete_selected();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.fixed.add_controller(keys);
        self.fixed.set_focusable(true);
    }

    pub fn active(&self) -> bool {
        self.s.borrow().is_some()
    }

    pub fn begin(self: &Rc<Self>, device: u32, draft: Draft, names: HashSet<String>, can_reset: bool) {
        *self.s.borrow_mut() = Some(Session { device, original: draft.clone(), draft: draft.clone(), names, can_reset, selected: None });
        self.quiet.set(true);
        self.name.set_text(&draft.name);
        self.ids.set_text(&draft.ids.join(", "));
        self.kind.set_selected(KINDS.iter().position(|k| *k == draft.kind).unwrap_or(3) as u32);
        self.quiet.set(false);
        self.reset.set_visible(can_reset);
        self.root.set_visible(true);
        if let Some(app) = self.app.upgrade() {
            app.set_editing(true);
        }
        self.select(None);
    }

    /// Leave edit mode without asking or saving.
    pub fn finish(&self) {
        if self.s.borrow_mut().take().is_none() {
            return;
        }
        *self.drag.borrow_mut() = None;
        self.root.set_visible(false);
        self.capture_ended();
        while let Some(child) = self.fixed.first_child() {
            self.fixed.remove(&child);
        }
        if let Some(app) = self.app.upgrade() {
            app.cancel_layout_capture();
            app.set_editing(false);
        }
    }

    fn edit(&self, change: impl FnOnce(&mut Draft)) {
        if self.quiet.get() {
            return;
        }
        if let Some(s) = self.s.borrow_mut().as_mut() {
            change(&mut s.draft);
        }
    }

    fn edit_key(&self, change: impl FnOnce(&mut DraftKey)) {
        if self.quiet.get() {
            return;
        }
        {
            let mut s = self.s.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            let Some(k) = s.selected.and_then(|i| s.draft.keys.get_mut(i)) else { return };
            change(k);
        }
        self.render();
    }

    fn select(&self, index: Option<usize>) {
        let key = {
            let mut s = self.s.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            s.selected = index.filter(|i| *i < s.draft.keys.len());
            s.selected.map(|i| s.draft.keys[i].clone())
        };
        self.quiet.set(true);
        self.inspector.set_visible(key.is_some());
        self.key_status.set_visible(false);
        self.key_entry.remove_css_class("error");
        if let Some(k) = key {
            self.key_entry.set_text(&k.key);
            self.label.set_text(k.label.as_deref().unwrap_or(""));
            self.shape.set_selected(SHAPES.iter().position(|s| *s == k.shape).unwrap_or(0) as u32);
        }
        self.quiet.set(false);
        self.render();
    }

    fn render(&self) {
        while let Some(child) = self.fixed.first_child() {
            self.fixed.remove(&child);
        }
        let s = self.s.borrow();
        let Some(s) = s.as_ref() else { return };
        for (i, k) in s.draft.keys.iter().enumerate() {
            let (x, y, w, h) = rect_px(k);
            let cell = gtk::Label::new(Some(k.label.as_deref().unwrap_or(&k.key)));
            cell.set_width_chars(1);
            cell.set_max_width_chars(1);
            cell.set_ellipsize(gtk::pango::EllipsizeMode::End);
            cell.add_css_class("editKey");
            match k.shape.as_str() {
                "Round" => cell.add_css_class("round"),
                "Wheel" => cell.add_css_class("wheel"),
                _ => {}
            }
            if s.selected == Some(i) {
                cell.add_css_class("selected");
            }
            cell.set_size_request(w as i32, h as i32);
            cell.set_can_target(false);
            self.fixed.put(&cell, x, y);
        }
        if let Some(k) = s.selected.and_then(|i| s.draft.keys.get(i)) {
            let (x, y, w, h) = rect_px(k);
            let handle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            handle.add_css_class("resizeHandle");
            handle.set_size_request(HANDLE as i32, HANDLE as i32);
            handle.set_can_target(false);
            self.fixed.put(&handle, x + w - HANDLE, y + h - HANDLE);
        }
    }

    fn drag_begin(&self, px: f64, py: f64) {
        if !self.active() {
            return;
        }
        self.fixed.grab_focus();
        let hit = {
            let s = self.s.borrow();
            let Some(s) = s.as_ref() else { return };
            let inside = |k: &DraftKey, margin: f64| {
                let (x, y, w, h) = rect_px(k);
                px >= x + w - margin && px <= x + w && py >= y + h - margin && py <= y + h
            };
            let handle = s.selected.filter(|i| inside(&s.draft.keys[*i], HANDLE));
            handle.map(|i| (i, Mode::Resize)).or_else(|| {
                s.draft.keys.iter().enumerate().rev().find_map(|(i, k)| {
                    let (x, y, w, h) = rect_px(k);
                    (px >= x && px <= x + w && py >= y && py <= y + h).then_some((i, Mode::Move))
                })
            })
        };
        match hit {
            Some((index, mode)) => {
                let start = self.s.borrow().as_ref().map(|s| {
                    let k = &s.draft.keys[index];
                    (k.x, k.y, k.w, k.h)
                });
                if self.s.borrow().as_ref().and_then(|s| s.selected) != Some(index) {
                    self.select(Some(index));
                }
                *self.drag.borrow_mut() = start.map(|start| Drag { index, mode, start });
            }
            None => {
                *self.drag.borrow_mut() = None;
                self.select(None);
            }
        }
    }

    fn drag_update(&self, ox: f64, oy: f64) {
        let Some((index, mode, start)) = self.drag.borrow().as_ref().map(|d| (d.index, d.mode, d.start)) else { return };
        let (dx, dy) = (ox / UNIT, oy / UNIT);
        {
            let mut s = self.s.borrow_mut();
            let Some(k) = s.as_mut().and_then(|s| s.draft.keys.get_mut(index)) else { return };
            match mode {
                Mode::Move => (k.x, k.y) = move_key(start.0, start.1, dx, dy),
                Mode::Resize => (k.w, k.h) = resize_key(start.2, start.3, dx, dy),
            }
        }
        self.render();
    }

    fn key_text_changed(&self, text: &str) {
        if self.quiet.get() {
            return;
        }
        let verdict = {
            let s = self.s.borrow();
            let Some(s) = s.as_ref() else { return };
            let Some(i) = s.selected else { return };
            let others = s.draft.keys.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, k)| k.key.as_str());
            check_key_name(text, &s.names, others)
        };
        match verdict {
            Ok(name) => {
                self.key_entry.remove_css_class("error");
                self.key_status.set_visible(false);
                self.edit_key(|k| k.key = name);
            }
            Err(msg) => {
                self.key_entry.add_css_class("error");
                self.key_status.set_text(&msg);
                self.key_status.set_visible(true);
            }
        }
    }

    fn start_capture(&self, mode: LayoutCapture) {
        if let Some(app) = self.app.upgrade() {
            if app.layout_capturing() {
                app.cancel_layout_capture();
                return;
            }
            app.start_layout_capture(mode);
            let button = if mode == LayoutCapture::Add { &self.add } else { &self.press };
            button.set_label("Press a key...");
        }
    }

    /// The capture finished or was cancelled: put the button captions back.
    pub fn capture_ended(&self) {
        self.add.set_label("Add key");
        self.press.set_label("Press key");
    }

    pub fn on_captured(&self, mode: LayoutCapture, physical: &str) {
        self.capture_ended();
        let name = normalize_key_name(physical);
        match mode {
            LayoutCapture::Field => {
                if self.s.borrow().as_ref().and_then(|s| s.selected).is_some() {
                    self.key_entry.set_text(&name);
                }
            }
            LayoutCapture::Add => {
                let existing = {
                    let s = self.s.borrow();
                    s.as_ref().and_then(|s| s.draft.keys.iter().position(|k| normalize_key_name(&k.key) == name))
                };
                if let Some(i) = existing {
                    self.select(Some(i));
                    if let Some(app) = self.app.upgrade() {
                        app.show_message(false, &format!("'{name}' is already in this layout"));
                    }
                    return;
                }
                let index = {
                    let mut s = self.s.borrow_mut();
                    let Some(s) = s.as_mut() else { return };
                    let rects: Vec<_> = s.draft.keys.iter().map(|k| (k.x, k.y, k.w, k.h)).collect();
                    let (x, y) = free_spot(&rects, 1.0, 1.0);
                    s.draft.keys.push(DraftKey { key: name, x, y, w: 1.0, h: 1.0, shape: "Rect".to_owned(), label: None });
                    s.draft.keys.len() - 1
                };
                self.select(Some(index));
            }
        }
    }

    fn delete_selected(&self) {
        {
            let mut s = self.s.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            match s.selected {
                Some(i) if i < s.draft.keys.len() => {
                    s.draft.keys.remove(i);
                }
                _ => return,
            }
        }
        self.select(None);
    }

    fn dirty(&self) -> bool {
        self.s.borrow().as_ref().is_some_and(|s| s.draft != s.original)
    }

    fn save(&self) {
        if self.key_status.is_visible() {
            if let Some(app) = self.app.upgrade() {
                app.show_message(false, "Fix the key code first");
            }
            return;
        }
        let req = self.s.borrow().as_ref().map(|s| {
            serde_json::json!({"type": "set_device_profile", "device": s.device, "profile": s.draft.to_json(), "file": null})
        });
        if let (Some(req), Some(app)) = (req, self.app.upgrade()) {
            app.save_layout(req);
        }
    }

    fn reset_to_builtin(&self) {
        let device = self.s.borrow().as_ref().filter(|s| s.can_reset).map(|s| s.device);
        if let (Some(device), Some(app)) = (device, self.app.upgrade()) {
            app.save_layout(serde_json::json!({"type": "delete_device_profile", "device": device}));
        }
    }

    fn request_leave(self: &Rc<Self>) {
        if !self.dirty() {
            self.finish();
            return;
        }
        let Some(app) = self.app.upgrade() else { return };
        let dialog = gtk::AlertDialog::builder()
            .message("Save changes to this layout?")
            .buttons(["Save", "Discard", "Keep editing"])
            .cancel_button(2)
            .default_button(0)
            .modal(true)
            .build();
        let e = self.clone();
        dialog.choose(Some(&app.window), gtk::gio::Cancellable::NONE, move |choice| match choice {
            Ok(0) => e.save(),
            Ok(1) => e.finish(),
            _ => {}
        });
    }
}

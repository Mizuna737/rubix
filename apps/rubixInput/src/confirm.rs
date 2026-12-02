//! A small anchored confirmation: a popover with a question and two buttons.
use std::{cell::RefCell, rc::Rc};

use gtk4 as gtk;
use gtk::{glib, prelude::*};

pub fn confirm(anchor: &impl IsA<gtk::Widget>, text: &str, ok_label: &str, on_ok: impl FnOnce() + 'static) {
    let pop = gtk::Popover::new();
    pop.set_parent(anchor);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    body.set_margin_top(8);
    body.set_margin_bottom(8);
    body.set_margin_start(8);
    body.set_margin_end(8);
    let label = gtk::Label::new(Some(text));
    label.set_wrap(true);
    label.set_max_width_chars(36);
    let ok = gtk::Button::with_label(ok_label);
    ok.add_css_class("suggested-action");
    let cancel = gtk::Button::with_label("Cancel");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&cancel);
    buttons.append(&ok);
    body.append(&label);
    body.append(&buttons);
    pop.set_child(Some(&body));
    let action = Rc::new(RefCell::new(Some(on_ok)));
    let p = pop.clone();
    ok.connect_clicked(move |_| {
        p.popdown();
        if let Some(f) = action.borrow_mut().take() {
            f();
        }
    });
    let p = pop.clone();
    cancel.connect_clicked(move |_| p.popdown());
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
}

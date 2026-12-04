#![allow(non_snake_case)]

mod actionEditor;
mod analogPanel;
mod app;
mod bindingPane;
mod chordEditor;
mod chordMath;
mod clipboard;
mod confirm;
mod devicePane;
mod ipc;
mod layoutEditor;
mod layoutMath;
mod model;
mod theme;
mod trigger;

use std::{cell::RefCell, rc::Rc};

use gtk4 as gtk;
use gtk::{glib, prelude::*};

fn main() -> glib::ExitCode {
    let gtk_app = gtk::Application::builder().application_id("local.rubixInput").build();
    let held: Rc<RefCell<Option<Rc<app::App>>>> = Rc::new(RefCell::new(None));
    gtk_app.connect_activate(move |gtk_app| {
        let mut held = held.borrow_mut();
        match held.as_ref() {
            Some(app) => app.window.present(),
            None => *held = Some(app::App::new(gtk_app)),
        }
    });
    gtk_app.run()
}

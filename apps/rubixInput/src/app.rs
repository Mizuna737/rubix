//! The application core: window, connection lifecycle, shared state and every request the panes make.
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
    time::Duration,
};

use gtk4 as gtk;
use gtk::{gdk, glib, prelude::*};
use serde_json::{json, Value};

use crate::{
    analogPanel::AnalogPanel,
    bindingPane::BindingPane,
    clipboard::Clip,
    devicePane::DevicePane,
    ipc::{self, Conn, Msg, Sock},
    layoutEditor::LayoutCapture,
    layoutMath::Draft,
    model::{ActionInfo, Device, KeyBindings, Schematic, SelKey, Source},
    theme,
};


enum Tag {
    Devices,
    Schematic(u32),
    KeyBindings,
    Actions,
    Controls,
    Theme,
    /// `rest` is sent step by step, each only after the one before succeeded (a dragged marker is
    /// set-new then clear-old). When a step fails, the rollbacks of the finished steps are sent.
    Write { step: Step, rest: VecDeque<Step>, undo: Vec<Value> },
    Capture,
    Plain,
    Profile(u32),
    /// A `set_device_profile` or `delete_device_profile` of the device being edited.
    ProfileWrite(u32),
}

pub struct Step {
    pub req: Value,
    /// Restores what this step changed, sent if a later step fails.
    pub rollback: Option<Value>,
}

/// Called with the modifiers held for a recorded chord, or None when the recording ended without one.
type ChordCapture = Rc<dyn Fn(Option<Vec<String>>)>;

/// Devices whose keys stream, and the one analog key whose depth streams.
type InputSub = (Vec<u32>, Option<(Option<u32>, String)>);

#[derive(Default)]
pub struct State {
    pub devices: Vec<Device>,
    pub sel_device: Option<u32>,
    pub schematic: Option<Schematic>,
    pub sel_key: Option<SelKey>,
    pub kb: Option<KeyBindings>,
    pub actions: Vec<ActionInfo>,
    pub controls: Value,
    listening: bool,
    layout_capture: Option<LayoutCapture>,
    chord_capture: Option<ChordCapture>,
    input_sub: Option<InputSub>,
}

struct Banner {
    revealer: gtk::Revealer,
    label: gtk::Label,
    file_row: gtk::Box,
    file_entry: gtk::Entry,
    shown: Cell<u64>,
    pending_file: RefCell<Option<Value>>,
}

pub struct App {
    pub window: gtk::ApplicationWindow,
    pub st: RefCell<State>,
    pub devices: DevicePane,
    pub bindings: BindingPane,
    pub analog: AnalogPanel,
    /// Survives key and device changes; only the app's own rows and drags use it.
    pub clip: RefCell<Option<Clip>>,
    banner: Banner,
    stack: gtk::Stack,
    provider: gtk::CssProvider,
    conn: RefCell<Option<Conn>>,
    pending: RefCell<VecDeque<Tag>>,
    gen: Cell<u64>,
    tx: async_channel::Sender<Msg>,
    me: Weak<App>,
}

impl App {
    pub fn new(gtk_app: &gtk::Application) -> Rc<App> {
        let (tx, rx) = async_channel::unbounded();
        let provider = gtk::CssProvider::new();
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }

        let banner_label = gtk::Label::new(None);
        banner_label.set_wrap(true);
        banner_label.set_xalign(0.0);
        banner_label.set_hexpand(true);
        let file_entry = gtk::Entry::new();
        file_entry.set_placeholder_text(Some("new file name"));
        let file_button = gtk::Button::with_label("Create file");
        let file_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        file_row.append(&file_entry);
        file_row.append(&file_button);
        file_row.set_visible(false);
        let dismiss = gtk::Button::from_icon_name("window-close-symbolic");
        let banner_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        banner_box.add_css_class("banner");
        banner_box.append(&banner_label);
        banner_box.append(&file_row);
        banner_box.append(&dismiss);
        let revealer = gtk::Revealer::builder().child(&banner_box).build();

        let app = Rc::new_cyclic(|weak: &Weak<App>| {
            let window = gtk::ApplicationWindow::builder()
                .application(gtk_app)
                .title("Rubix Input")
                .default_width(1180)
                .default_height(720)
                .build();
            App {
                window,
                st: RefCell::new(State { controls: Value::Null, ..State::default() }),
                devices: DevicePane::new(weak.clone()),
                bindings: BindingPane::new(),
                analog: AnalogPanel::new(weak.clone()),
                clip: RefCell::new(None),
                banner: Banner {
                    revealer: revealer.clone(),
                    label: banner_label.clone(),
                    file_row: file_row.clone(),
                    file_entry: file_entry.clone(),
                    shown: Cell::new(0),
                    pending_file: RefCell::new(None),
                },
                stack: gtk::Stack::new(),
                provider,
                conn: RefCell::new(None),
                pending: RefCell::new(VecDeque::new()),
                gen: Cell::new(0),
                tx,
                me: weak.clone(),
            }
        });

        let offline = gtk::Label::new(Some("Rubix not running\nWaiting for the compositor socket..."));
        offline.set_justify(gtk::Justification::Center);
        offline.add_css_class("muted");
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_position(430);
        paned.set_shrink_start_child(false);
        paned.set_start_child(Some(&app.devices.root));
        let right = gtk::Box::new(gtk::Orientation::Vertical, 6);
        right.append(&app.bindings.root);
        right.append(&app.analog.root);
        paned.set_end_child(Some(&right));
        app.stack.add_named(&paned, Some("main"));
        app.stack.add_named(&offline, Some("offline"));
        app.stack.set_visible_child_name("offline");
        app.stack.set_vexpand(true);

        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&revealer);
        page.append(&app.stack);
        app.window.set_child(Some(&page));

        {
            let a = Rc::downgrade(&app);
            file_button.connect_clicked(move |_| {
                let Some(app) = a.upgrade() else { return };
                let name = app.banner.file_entry.text().to_string();
                let req = app.banner.pending_file.borrow_mut().take();
                if let (Some(mut req), false) = (req, name.trim().is_empty()) {
                    req["new_file"] = json!(name.trim());
                    app.banner.revealer.set_reveal_child(false);
                    app.send_write(req);
                }
            });
            let a = Rc::downgrade(&app);
            dismiss.connect_clicked(move |_| {
                if let Some(app) = a.upgrade() {
                    app.banner.pending_file.borrow_mut().take();
                    app.banner.revealer.set_reveal_child(false);
                }
            });
            let a = Rc::downgrade(&app);
            glib::spawn_future_local(async move {
                while let Ok(msg) = rx.recv().await {
                    let Some(app) = a.upgrade() else { break };
                    app.on_msg(msg);
                }
            });
            let a = Rc::downgrade(&app);
            glib::timeout_add_local(Duration::from_secs(2), move || {
                let Some(app) = a.upgrade() else { return glib::ControlFlow::Break };
                app.try_connect();
                glib::ControlFlow::Continue
            });
        }
        app.apply_theme(None);
        app.try_connect();
        app.window.present();
        app
    }

    fn try_connect(&self) {
        if self.conn.borrow().is_some() {
            return;
        }
        self.gen.set(self.gen.get() + 1);
        let Ok(conn) = Conn::connect(self.gen.get(), &self.tx) else { return };
        self.pending.borrow_mut().clear();
        *self.st.borrow_mut() = State { controls: Value::Null, ..State::default() };
        *self.conn.borrow_mut() = Some(conn);
        self.stack.set_visible_child_name("main");
        self.bindings.clear("Select a key");
        self.analog.hide();
        self.devices.set_devices(&[], None);
        self.sub_send(&json!({"type": "subscribe"}));
        self.sub_send(&json!({"type": "subscribe_events"}));
        self.send(Tag::Theme, json!({"type": "get_theme"}));
        self.send(Tag::Actions, json!({"type": "list_actions"}));
        self.send(Tag::Controls, json!({"type": "list_device_controls"}));
        self.send(Tag::Devices, json!({"type": "list_devices"}));
    }

    fn disconnect(&self) {
        if let Some(conn) = self.conn.borrow_mut().take() {
            conn.close();
        }
        self.pending.borrow_mut().clear();
        self.devices.set_listening(false, "");
        self.devices.clear_flash();
        self.stack.set_visible_child_name("offline");
    }

    fn send(&self, tag: Tag, body: Value) {
        let conn = self.conn.borrow();
        let Some(conn) = conn.as_ref() else { return };
        self.pending.borrow_mut().push_back(tag);
        if conn.send_req(&body).is_err() {
            self.pending.borrow_mut().pop_back();
        }
    }

    fn sub_send(&self, body: &Value) {
        if let Some(conn) = self.conn.borrow().as_ref() {
            let _ = conn.send_sub(body);
        }
    }

    fn on_msg(&self, msg: Msg) {
        if msg.gen != self.gen.get() {
            return;
        }
        let Some(line) = msg.line else {
            self.disconnect();
            return;
        };
        match msg.sock {
            Sock::Sub => {
                if ipc::is_push(&line) {
                    self.on_push(&line);
                }
            }
            Sock::Req if ipc::is_push(&line) => self.on_push(&line),
            Sock::Req => self.on_reply(&line),
        }
    }

    fn on_push(&self, line: &Value) {
        match line["type"].as_str() {
            Some("input") => self.on_input(line),
            Some("capture_result") => self.on_capture(line),
            Some("theme_changed") => self.apply_theme(Some(&line["theme"])),
            Some("config_error") => {
                let messages: Vec<&str> = line["messages"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                if !messages.is_empty() {
                    self.show_message(false, &messages.join("\n"));
                }
                self.request_bindings();
            }
            Some("event") => match line["event"].as_str() {
                Some("layers_changed") => self.request_bindings(),
                Some("device_added" | "device_removed") => {
                    self.send(Tag::Devices, json!({"type": "list_devices"}));
                    self.request_bindings();
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn on_input(&self, line: &Value) {
        let device = line["device"].as_u64().and_then(|d| u32::try_from(d).ok());
        let key = line["key"].as_str().unwrap_or_default();
        let st = self.st.borrow();
        if device != st.sel_device {
            return;
        }
        match line["event"].as_str() {
            Some("key") => self.devices.flash(key, line["pressed"].as_bool().unwrap_or(false)),
            Some("depth") if st.sel_key.as_ref().is_some_and(|k| k.physical == key) => {
                self.analog.set_depth(line["depth"].as_u64().unwrap_or(0).min(100) as u8);
            }
            _ => {}
        }
    }

    fn on_reply(&self, line: &Value) {
        let Some(tag) = self.pending.borrow_mut().pop_front() else { return };
        if line["type"] == "error" {
            self.show_message(false, line["message"].as_str().unwrap_or("request failed"));
            if let Tag::Write { undo, .. } = tag {
                self.roll_back(undo);
                return;
            }
            if matches!(tag, Tag::Capture) {
                let recording = self.st.borrow_mut().chord_capture.take();
                if let Some(done) = recording {
                    done(None);
                }
                self.st.borrow_mut().listening = false;
                self.st.borrow_mut().layout_capture = None;
                self.devices.set_listening(false, "");
                self.devices.layout.capture_ended();
            }
            return;
        }
        match tag {
            Tag::Devices => self.on_devices(line),
            Tag::Schematic(id) => {
                let mut st = self.st.borrow_mut();
                if st.sel_device != Some(id) {
                    return;
                }
                let parsed = Schematic::from_json(line);
                let device = st.devices.iter().find(|d| d.id == id).cloned();
                let schematic = match (parsed, &device) {
                    (Some(s), _) if s.has_profile => s,
                    (_, Some(d)) => Schematic::fallback(d),
                    (Some(s), None) => s,
                    (None, None) => return,
                };
                let schematic = match &device {
                    Some(d) => schematic.with_scroll(d),
                    None => schematic,
                };
                self.devices.set_schematic(&self.me, &schematic);
                st.schematic = Some(schematic);
                drop(st);
                self.update_input_sub();
            }
            Tag::KeyBindings => {
                let kb = KeyBindings::from_json(line);
                let name = {
                    let st = self.st.borrow();
                    let current = st.sel_key.as_ref().is_some_and(|k| k.physical == kb.physical);
                    if !current || kb.device != st.sel_device {
                        return;
                    }
                    st.devices.iter().find(|d| Some(d.id) == kb.device).map_or_else(|| "Unknown device".to_owned(), |d| d.name.clone())
                };
                self.bindings.set_bindings(&self.me, &name, &kb);
                self.analog.set_bindings(&kb);
                self.st.borrow_mut().kb = Some(kb);
                self.update_input_sub();
            }
            Tag::Actions => self.st.borrow_mut().actions = ActionInfo::list_from_json(line),
            Tag::Controls => self.st.borrow_mut().controls = line.clone(),
            Tag::Theme => self.apply_theme(Some(&line["theme"])),
            Tag::Write { step, rest, undo } => self.on_write_result(line, step, rest, undo),
            Tag::Profile(id) => self.on_profile(id, line),
            Tag::ProfileWrite(id) => self.on_profile_write(id, line),
            Tag::Capture | Tag::Plain => {}
        }
    }

    pub fn set_clip(&self, clip: Clip) {
        // The system clipboard gets a text form for pasting elsewhere; paste inside the app uses `clip`.
        self.window.clipboard().set_text(&clip.value.to_string());
        self.bindings.refresh_paste(Some(&clip));
        *self.clip.borrow_mut() = Some(clip);
        self.show_message(true, "Copied");
    }

    pub fn begin_layout_edit(&self) {
        if let Some(id) = self.st.borrow().sel_device {
            self.send(Tag::Profile(id), json!({"type": "get_device_profile", "device": id}));
        }
    }

    fn on_profile(&self, id: u32, line: &Value) {
        if self.st.borrow().sel_device != Some(id) || self.devices.layout.active() {
            return;
        }
        let profile = if line["profile"].is_null() { &line["suggested"] } else { &line["profile"] };
        let Some(draft) = Draft::from_json(profile) else { return };
        let names = line["key_names"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let user_file = line["source"].as_str().is_some_and(|s| s != "builtin");
        let can_reset = user_file && line["builtin"].as_bool().unwrap_or(false);
        self.devices.layout.begin(id, draft, names, can_reset);
    }

    fn on_profile_write(&self, id: u32, line: &Value) {
        let message = line["message"].as_str().unwrap_or_default();
        let problems: Vec<&str> = line["problems"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let text = if problems.is_empty() { message.to_owned() } else { format!("{message}\n{}", problems.join("\n")) };
        if !line["ok"].as_bool().unwrap_or(false) {
            self.show_message(false, &text);
            return;
        }
        self.show_message(problems.is_empty(), &text);
        self.devices.layout.finish();
        self.send(Tag::Devices, json!({"type": "list_devices"}));
        if self.st.borrow().sel_device == Some(id) {
            self.select_device(id);
        }
    }

    pub fn save_layout(&self, req: Value) {
        let id = req["device"].as_u64().and_then(|d| u32::try_from(d).ok()).unwrap_or_default();
        self.send(Tag::ProfileWrite(id), req);
    }

    /// Lock everything that works on the normal selection while a layout is being edited.
    pub fn set_editing(&self, on: bool) {
        self.devices.set_editing(on);
        self.bindings.root.set_sensitive(!on);
        self.analog.root.set_sensitive(!on);
    }

    pub fn layout_capturing(&self) -> bool {
        self.st.borrow().layout_capture.is_some()
    }

    pub fn start_layout_capture(&self, mode: LayoutCapture) {
        self.st.borrow_mut().layout_capture = Some(mode);
        self.send(Tag::Capture, json!({"type": "capture_next_key"}));
    }

    pub fn cancel_layout_capture(&self) {
        if self.st.borrow_mut().layout_capture.take().is_some() {
            self.send(Tag::Plain, json!({"type": "cancel_capture"}));
            self.devices.layout.capture_ended();
        }
    }

    fn on_devices(&self, line: &Value) {
        let devices: Vec<Device> = line["devices"].as_array().into_iter().flatten().filter_map(Device::from_json).collect();
        let (selected, changed) = {
            let st = self.st.borrow();
            let keep = st.sel_device.filter(|s| devices.iter().any(|d| d.id == *s));
            let pick = keep.or_else(|| devices.iter().find(|d| d.profile.is_some()).or(devices.first()).map(|d| d.id));
            (pick, pick != st.sel_device)
        };
        self.st.borrow_mut().devices = devices.clone();
        self.devices.set_devices(&devices, selected);
        if changed {
            match selected {
                Some(id) => self.select_device(id),
                None => self.st.borrow_mut().sel_device = None,
            }
        }
    }

    fn on_write_result(&self, line: &Value, step: Step, mut rest: VecDeque<Step>, mut undo: Vec<Value>) {
        let req = step.req;
        let ok = line["ok"].as_bool().unwrap_or(false);
        let message = line["message"].as_str().unwrap_or_default();
        let problems: Vec<&str> = line["problems"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !ok {
            if let Some(suggested) = line["needs_file"]["suggested"].as_str() {
                self.show_message(false, message);
                self.banner.file_entry.set_text(suggested);
                self.banner.file_row.set_visible(true);
                *self.banner.pending_file.borrow_mut() = Some(req);
            } else {
                self.show_message(false, message);
            }
            self.roll_back(undo);
            return;
        }
        undo.extend(step.rollback);
        if problems.is_empty() {
            self.show_message(true, message);
        } else {
            self.show_message(false, &format!("{message}\n{}", problems.join("\n")));
        }
        if let Some(next) = rest.pop_front() {
            self.send(Tag::Write { step: Step { req: next.req.clone(), rollback: next.rollback }, rest, undo }, next.req);
        }
        self.request_bindings();
        let a = self.me.clone();
        // The config watcher reloads asynchronously, so the first re-read can predate the new value.
        glib::timeout_add_local_once(Duration::from_millis(700), move || {
            if let Some(app) = a.upgrade() {
                app.request_bindings();
            }
        });
    }

    pub fn show_message(&self, ok: bool, text: &str) {
        self.banner.label.set_text(text);
        let box_ = self.banner.revealer.child();
        if let Some(b) = box_ {
            b.remove_css_class(if ok { "error" } else { "ok" });
            b.add_css_class(if ok { "ok" } else { "error" });
        }
        self.banner.file_row.set_visible(false);
        self.banner.revealer.set_reveal_child(true);
        let token = self.banner.shown.get() + 1;
        self.banner.shown.set(token);
        if ok {
            let a = self.me.clone();
            glib::timeout_add_local_once(Duration::from_secs(5), move || {
                if let Some(app) = a.upgrade() {
                    if app.banner.shown.get() == token {
                        app.banner.revealer.set_reveal_child(false);
                    }
                }
            });
        }
    }

    pub fn apply_theme(&self, theme: Option<&Value>) {
        let palette = theme::palette(theme.filter(|t| !t.is_null()));
        self.provider.load_from_string(&theme::css(&palette));
        self.analog.set_palette(palette);
    }

    pub fn select_device(&self, id: u32) {
        self.devices.layout.finish();
        self.devices.set_edit_enabled(false);
        {
            let mut st = self.st.borrow_mut();
            st.sel_device = Some(id);
            st.sel_key = None;
            st.kb = None;
            st.schematic = None;
        }
        self.devices.mark_selected(None);
        self.devices.clear_flash();
        self.bindings.clear("Select a key");
        self.analog.hide();
        self.send(Tag::Schematic(id), json!({"type": "get_device_schematic", "device": id}));
        self.update_input_sub();
    }

    pub fn select_key_by_click(&self, key: &str) {
        self.select_key(SelKey { physical: key.to_owned(), key: None, sym: None, button: false, mods: Vec::new() });
    }

    fn select_key(&self, key: SelKey) {
        self.devices.mark_selected(Some(&key.physical));
        self.analog.reset_live();
        self.analog.hide();
        {
            let mut st = self.st.borrow_mut();
            st.sel_key = Some(key);
            st.kb = None;
        }
        self.bindings.clear("Loading...");
        self.request_bindings();
        self.update_input_sub();
    }

    fn request_bindings(&self) {
        let st = self.st.borrow();
        let Some(k) = &st.sel_key else { return };
        let body = json!({"type": "get_key_bindings", "device": st.sel_device, "physical": k.physical,
            "key": k.key, "sym": k.sym, "button": k.button});
        drop(st);
        self.send(Tag::KeyBindings, body);
    }

    /// Keys only for the selected device, depth only for the selected analog key.
    fn update_input_sub(&self) {
        let desired = {
            let st = self.st.borrow();
            let analog_key = st.sel_key.as_ref().filter(|k| {
                st.kb.as_ref().is_some_and(|kb| kb.physical == k.physical && kb.analog.is_some())
                    || st.schematic.as_ref().is_some_and(|s| s.keys.iter().any(|sk| sk.key == k.physical && sk.analog))
            });
            (
                st.sel_device.into_iter().collect::<Vec<_>>(),
                analog_key.map(|k| (st.sel_device, k.physical.clone())),
            )
        };
        if self.st.borrow().input_sub.as_ref() == Some(&desired) {
            return;
        }
        let depth = desired.1.as_ref().map(|(d, k)| json!({"device": d, "key": k}));
        self.sub_send(&json!({"type": "subscribe_input", "devices": desired.0, "depth": depth}));
        self.st.borrow_mut().input_sub = Some(desired);
    }

    pub fn set_listening(&self, on: bool) {
        if on == self.st.borrow().listening {
            return;
        }
        self.st.borrow_mut().listening = on;
        if on {
            self.devices.set_listening(true, "Listening — press Esc or click here to stop");
            self.send(Tag::Capture, json!({"type": "capture_next_key", "persistent": true}));
        } else {
            self.devices.set_listening(false, "");
            self.send(Tag::Plain, json!({"type": "cancel_capture"}));
        }
    }

    /// Record the modifiers held while the next key is pressed (modifier keys pass through
    /// so they can be held). `done` gets None when the recording timed out or was cancelled.
    pub fn start_chord_capture(&self, done: ChordCapture) {
        if self.st.borrow().listening || self.st.borrow().layout_capture.is_some() {
            self.show_message(false, "Turn Listen off before recording a chord.");
            done(None);
            return;
        }
        if let Some(previous) = self.st.borrow_mut().chord_capture.replace(done) {
            previous(None);
        }
        self.send(Tag::Capture, json!({"type": "capture_next_key", "chord": true}));
    }

    pub fn cancel_chord_capture(&self) {
        if self.st.borrow_mut().chord_capture.take().is_some() {
            self.send(Tag::Plain, json!({"type": "cancel_capture"}));
        }
    }

    fn on_capture(&self, line: &Value) {
        let status = line["status"].as_str();
        let chord = self.st.borrow_mut().chord_capture.take();
        if let Some(done) = chord {
            let mods = (status == Some("captured")).then(|| {
                line["modifiers"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
            });
            done(mods);
            return;
        }
        let layout_mode = self.st.borrow_mut().layout_capture.take();
        if let Some(mode) = layout_mode {
            match (status, line["physical"].as_str()) {
                (Some("captured"), Some(physical)) => self.devices.layout.on_captured(mode, physical),
                _ => self.devices.layout.capture_ended(),
            }
            return;
        }
        // A persistent capture keeps listening after each press; only its end turns Listen off.
        let was_listening = if status == Some("captured") {
            self.st.borrow().listening
        } else {
            self.devices.set_listening(false, "");
            std::mem::replace(&mut self.st.borrow_mut().listening, false)
        };
        match status {
            Some("captured") => {
                let device = line["device"].as_u64().and_then(|d| u32::try_from(d).ok());
                let text = |v: &Value| v.as_str().map(str::to_owned);
                if !was_listening {
                    return;
                }
                let Some(physical) = text(&line["physical"]) else { return };
                if device.is_some() && device != self.st.borrow().sel_device {
                    self.devices.set_devices(&self.st.borrow().devices.clone(), device);
                    self.select_device(device.unwrap_or_default());
                } else if device.is_none() {
                    let mut st = self.st.borrow_mut();
                    st.sel_device = None;
                    st.schematic = None;
                }
                self.select_key(SelKey {
                    physical,
                    key: text(&line["key"]),
                    sym: text(&line["sym"]),
                    button: line["button"].as_bool().unwrap_or(false),
                    mods: line["modifiers"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
                });
            }
            Some("timeout") if was_listening => self.show_message(false, "Listen stopped after being idle for a while."),
            _ => {}
        }
    }

    fn send_write(&self, req: Value) {
        self.send_steps(vec![Step { req, rollback: None }]);
    }

    pub fn send_steps(&self, steps: Vec<Step>) {
        let mut rest: VecDeque<Step> = steps.into();
        if let Some(first) = rest.pop_front() {
            self.send(Tag::Write { step: Step { req: first.req.clone(), rollback: first.rollback }, rest, undo: Vec::new() }, first.req);
        }
    }

    /// Undo finished steps, newest first.
    fn roll_back(&self, undo: Vec<Value>) {
        if !undo.is_empty() {
            self.show_message(false, "A step of the change failed; restoring the earlier steps.");
        }
        self.send_steps(undo.into_iter().rev().map(|req| Step { req, rollback: None }).collect());
    }

    pub fn set_binding(&self, device: Option<u32>, trigger: &str, actions: Vec<Value>, target: Option<Value>) {
        self.send_write(
            json!({"type": "set_binding", "device": device, "trigger": trigger, "actions": actions,
                "target": target, "new_file": null}),
        );
    }

    pub fn clear_binding(&self, trigger: &str, target: Value) {
        self.send_write(json!({"type": "clear_binding", "trigger": trigger, "target": target}));
    }

    pub fn set_entry(&self, device: Option<u32>, group: &str, trigger: &str, value: Value, target: Option<Value>) {
        self.send_write(
            json!({"type": "set_entry", "device": device, "group": group, "trigger": trigger, "value": value,
                "target": target, "new_file": null}),
        );
    }

    /// Set `trigger` after clearing each of `clears` (key, its old actions), all in one table; a
    /// failed step restores the ones before it.
    pub fn write_chord(&self, device: Option<u32>, trigger: &str, actions: Vec<Value>, target: Value, clears: Vec<(String, Vec<Value>)>) {
        let set = |key: &str, actions: &[Value]| {
            json!({"type": "set_binding", "device": device, "trigger": key, "actions": actions, "target": target, "new_file": null})
        };
        let mut steps: Vec<Step> = clears
            .iter()
            .map(|(key, old)| Step {
                req: json!({"type": "clear_binding", "trigger": key, "target": target}),
                rollback: (!old.is_empty()).then(|| set(key, old)),
            })
            .collect();
        steps.push(Step { req: set(trigger, &actions), rollback: None });
        self.send_steps(steps);
    }

    pub fn move_slot(&self, device: Option<u32>, old: &Source, new_trigger: &str, actions: Vec<Value>) {
        let set = json!({"type": "set_binding", "device": device, "trigger": new_trigger, "actions": actions,
            "target": old.target(), "new_file": null});
        let clear = json!({"type": "clear_binding", "trigger": old.key, "target": old.target()});
        self.send_steps(vec![Step { req: set, rollback: None }, Step { req: clear, rollback: None }]);
    }

    pub fn set_knob(&self, knob: &str, value: Option<i64>) {
        let key = self.st.borrow().kb.as_ref().map(|kb| kb.physical.clone());
        let Some(key) = key else { return };
        self.send_write(json!({"type": "set_analog_knob", "key": key, "knob": knob, "value": value, "new_file": null}));
    }
}

//! Depth bar for analog keys: live depth and last-press peak, one draggable marker per depth
//! slot, add-slot controls and the two per-key knobs.
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

use gtk4 as gtk;
use gtk::{cairo, glib, prelude::*};
use serde_json::Value;

use crate::{
    actionEditor::{self, ChainSpec},
    app::App,
    model::{value_to_actions, KeyBindings, Source},
    theme::{rgb, Palette},
    trigger::{build_depth_trigger, depth_from_y, parse_depth_trigger, y_from_depth, PeakTracker, DEPTH_KINDS},
};

const BAR_X: f64 = 10.0;
const BAR_W: f64 = 36.0;
const GRAB_PX: f64 = 9.0;

struct MarkerUi {
    chord: String,
    kind: String,
    depth: u8,
    live_depth: u8,
    source: Source,
    actions: Vec<Value>,
}

struct PanelState {
    tracker: PeakTracker,
    markers: Vec<MarkerUi>,
    drag: Option<(usize, f64)>,
    height: f64,
    device: Option<u32>,
    palette: Palette,
}

pub struct AnalogPanel {
    pub root: gtk::Box,
    area: gtk::DrawingArea,
    readout: gtk::Label,
    state: Rc<RefCell<PanelState>>,
    hold: gtk::SpinButton,
    hysteresis: gtk::SpinButton,
    hold_reset: gtk::Button,
    hysteresis_reset: gtk::Button,
    hold_note: gtk::Label,
    hysteresis_note: gtk::Label,
    chord_key: RefCell<String>,
    scopes: RefCell<Vec<crate::model::Scope>>,
    quiet: Cell<bool>,
    pending: RefCell<[Option<glib::SourceId>; 2]>,
}

fn marker_color(kind: &str) -> (f64, f64, f64) {
    match kind {
        "Press" => (0.35, 0.75, 0.45),
        "Release" => (0.90, 0.60, 0.25),
        "Hold" => (0.85, 0.40, 0.45),
        "Tap" => (0.40, 0.65, 0.95),
        "LongTap" => (0.65, 0.50, 0.90),
        _ => (0.85, 0.80, 0.35),
    }
}

fn draw(state: &mut PanelState, cr: &cairo::Context, h: i32) {
    state.height = f64::from(h);
    let height = f64::from(h);
    let p = &state.palette;
    let (sr, sg, sb) = rgb(&p.surface);
    let (ar, ag, ab) = rgb(&p.accent);
    let (fr, fg, fb) = rgb(&p.foreground);
    cr.set_source_rgb(sr, sg, sb);
    cr.rectangle(BAR_X, 0.0, BAR_W, height);
    let _ = cr.fill();
    cr.set_source_rgba(ar, ag, ab, 0.85);
    cr.rectangle(BAR_X, 0.0, BAR_W, y_from_depth(state.tracker.depth, height));
    let _ = cr.fill();
    if state.tracker.peak > 0 {
        let y = y_from_depth(state.tracker.peak, height);
        cr.set_source_rgb(fr, fg, fb);
        cr.set_line_width(2.0);
        cr.move_to(BAR_X - 4.0, y);
        cr.line_to(BAR_X + BAR_W + 4.0, y);
        let _ = cr.stroke();
    }
    cr.set_font_size(11.0);
    for (i, m) in state.markers.iter().enumerate() {
        let (r, g, b) = marker_color(&m.kind);
        let y = y_from_depth(m.live_depth, height);
        let dragging = state.drag.is_some_and(|(d, _)| d == i);
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(if dragging { 4.0 } else { 3.0 });
        cr.move_to(BAR_X - 6.0, y);
        cr.line_to(BAR_X + BAR_W + 6.0, y);
        let _ = cr.stroke();
        let mods = m.chord.rsplit_once('+').map_or(String::new(), |(m, _)| format!("{m}+"));
        cr.move_to(BAR_X + BAR_W + 12.0, (y + 4.0).clamp(10.0, height - 2.0));
        let _ = cr.show_text(&format!("{mods}{}@{}", m.kind, m.live_depth));
    }
}

impl AnalogPanel {
    pub fn new(app: Weak<App>) -> AnalogPanel {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        root.set_margin_start(8);
        root.set_margin_end(8);
        root.set_margin_bottom(8);
        root.add_css_class("card");
        root.set_visible(false);

        let state = Rc::new(RefCell::new(PanelState {
            tracker: PeakTracker::default(),
            markers: Vec::new(),
            drag: None,
            height: 1.0,
            device: None,
            palette: Palette::default(),
        }));
        let area = gtk::DrawingArea::new();
        area.set_content_width(170);
        area.set_content_height(260);
        area.set_margin_top(8);
        area.set_margin_bottom(8);
        area.set_margin_start(8);
        {
            let state = state.clone();
            area.set_draw_func(move |_, cr, _, h| draw(&mut state.borrow_mut(), cr, h));
        }
        let gesture = gtk::GestureDrag::new();
        {
            let (state, area) = (state.clone(), area.clone());
            gesture.connect_drag_begin(move |_, _, y| {
                let mut s = state.borrow_mut();
                let height = s.height;
                s.drag = s
                    .markers
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (i, (y_from_depth(m.live_depth, height) - y).abs()))
                    .filter(|(_, d)| *d <= GRAB_PX)
                    .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)))
                    .map(|(i, _)| (i, y));
                area.queue_draw();
            });
        }
        {
            let (state, area) = (state.clone(), area.clone());
            gesture.connect_drag_update(move |_, _, dy| {
                let mut s = state.borrow_mut();
                let height = s.height;
                if let Some((i, start)) = s.drag {
                    s.markers[i].live_depth = depth_from_y(start + dy, height);
                }
                area.queue_draw();
            });
        }
        {
            let (state, area, app) = (state.clone(), area.clone(), app.clone());
            gesture.connect_drag_end(move |_, _, dy| {
                let (moved, device) = {
                    let mut s = state.borrow_mut();
                    let height = s.height;
                    let Some((i, start)) = s.drag.take() else { return };
                    let new_depth = depth_from_y(start + dy, height);
                    let clash = s.markers.iter().enumerate().any(|(j, o)| {
                        j != i && o.chord == s.markers[i].chord && o.kind == s.markers[i].kind && o.depth == new_depth
                    });
                    let m = &mut s.markers[i];
                    m.live_depth = m.depth;
                    if new_depth == m.depth {
                        (None, s.device)
                    } else if clash {
                        if let Some(app) = app.upgrade() {
                            app.show_message(false, "That depth already has the same slot.");
                        }
                        (None, s.device)
                    } else {
                        let m = &s.markers[i];
                        (Some((m.source.clone(), build_depth_trigger(&m.chord, &m.kind, new_depth), m.actions.clone())), s.device)
                    }
                };
                area.queue_draw();
                if let (Some((source, trigger, actions)), Some(app)) = (moved, app.upgrade()) {
                    app.move_slot(device, &source, &trigger, actions);
                }
            });
        }
        area.add_controller(gesture);
        root.append(&area);

        let side = gtk::Box::new(gtk::Orientation::Vertical, 8);
        side.set_margin_top(8);
        side.set_margin_end(8);
        side.set_hexpand(true);
        let readout = gtk::Label::new(Some("Depth 0%   Peak 0%"));
        readout.set_xalign(0.0);
        side.append(&readout);

        let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let kind_dd = gtk::DropDown::from_strings(&DEPTH_KINDS);
        let depth_spin = gtk::SpinButton::with_range(1.0, 99.0, 1.0);
        depth_spin.set_value(50.0);
        let add = gtk::Button::with_label("Add slot");
        add_row.append(&kind_dd);
        add_row.append(&depth_spin);
        add_row.append(&add);
        side.append(&add_row);

        let (hold, hold_reset, hold_note) = knob_row(&side, "Hold (ms)", 0.0, 5000.0, 10.0);
        let (hysteresis, hysteresis_reset, hysteresis_note) = knob_row(&side, "Hysteresis (%)", 0.0, 99.0, 1.0);
        root.append(&side);

        let panel = AnalogPanel {
            root,
            area,
            readout,
            state,
            hold,
            hysteresis,
            hold_reset,
            hysteresis_reset,
            hold_note,
            hysteresis_note,
            chord_key: RefCell::new(String::new()),
            scopes: RefCell::new(Vec::new()),
            quiet: Cell::new(false),
            pending: RefCell::new([None, None]),
        };

        {
            let a = app.clone();
            add.connect_clicked(move |_| {
                let Some(app) = a.upgrade() else { return };
                let panel = &app.analog;
                let kind = DEPTH_KINDS[(kind_dd.selected() as usize).min(DEPTH_KINDS.len() - 1)];
                let trigger = build_depth_trigger(&panel.chord_key.borrow(), kind, depth_spin.value() as u8);
                let device = panel.state.borrow().device;
                let clash = panel.state.borrow().markers.iter().any(|m| {
                    build_depth_trigger(&m.chord, &m.kind, m.depth) == trigger
                });
                if clash {
                    app.show_message(false, &format!("{trigger} is already bound."));
                    return;
                }
                actionEditor::open_chain(&app, ChainSpec {
                    title: format!("Add {trigger}"),
                    trigger,
                    device,
                    initial: Vec::new(),
                    fixed_target: None,
                    scopes: panel.scopes.borrow().clone(),
                });
            });
        }
        for (index, knob) in ["hold_ms", "hysteresis"].into_iter().enumerate() {
            let a = app.clone();
            let spin = if index == 0 { &panel.hold } else { &panel.hysteresis };
            spin.connect_value_changed(move |spin| {
                let Some(app) = a.upgrade() else { return };
                let panel = &app.analog;
                if panel.quiet.get() {
                    return;
                }
                let value = spin.value() as i64;
                let a2 = Rc::downgrade(&app);
                if let Some(old) = panel.pending.borrow_mut()[index].take() {
                    old.remove();
                }
                let id = glib::timeout_add_local_once(Duration::from_millis(450), move || {
                    if let Some(app) = a2.upgrade() {
                        app.analog.pending.borrow_mut()[index] = None;
                        app.set_knob(knob, Some(value));
                    }
                });
                panel.pending.borrow_mut()[index] = Some(id);
            });
            let a = app.clone();
            let reset = if index == 0 { &panel.hold_reset } else { &panel.hysteresis_reset };
            reset.connect_clicked(move |_| {
                if let Some(app) = a.upgrade() {
                    app.set_knob(knob, None);
                }
            });
        }
        panel
    }

    pub fn set_palette(&self, palette: Palette) {
        self.state.borrow_mut().palette = palette;
        self.area.queue_draw();
    }

    pub fn hide(&self) {
        self.root.set_visible(false);
    }

    pub fn set_bindings(&self, kb: &KeyBindings) {
        let Some(info) = &kb.analog else {
            self.root.set_visible(false);
            return;
        };
        self.root.set_visible(true);
        *self.chord_key.borrow_mut() = if kb.key.is_empty() { kb.physical.clone() } else { kb.key.clone() };
        *self.scopes.borrow_mut() = kb.scopes.clone();
        {
            let mut s = self.state.borrow_mut();
            s.device = kb.device;
            s.drag = None;
            s.markers = kb
                .rows
                .iter()
                .filter_map(|r| {
                    let source = r.source.clone()?;
                    let slot = parse_depth_trigger(&source.key)?;
                    Some(MarkerUi {
                        chord: slot.chord,
                        kind: slot.kind,
                        depth: slot.depth,
                        live_depth: slot.depth,
                        source,
                        actions: value_to_actions(&r.value),
                    })
                })
                .collect();
        }
        self.quiet.set(true);
        self.hold.set_value(info.hold_ms as f64);
        self.hysteresis.set_value(info.hysteresis as f64);
        self.quiet.set(false);
        self.hold_reset.set_sensitive(info.hold_ms_overridden);
        self.hysteresis_reset.set_sensitive(info.hysteresis_overridden);
        self.hold_note.set_text(if info.hold_ms_overridden { "custom" } else { "default" });
        self.hysteresis_note.set_text(if info.hysteresis_overridden { "custom" } else { "default" });
        self.area.queue_draw();
    }

    pub fn reset_live(&self) {
        self.state.borrow_mut().tracker = PeakTracker::default();
        self.update_readout();
    }

    pub fn set_depth(&self, depth: u8) {
        self.state.borrow_mut().tracker.update(depth);
        self.update_readout();
    }

    fn update_readout(&self) {
        let t = self.state.borrow().tracker;
        self.readout.set_text(&format!("Depth {}%   Last peak {}%", t.depth, t.peak));
        self.area.queue_draw();
    }
}

fn knob_row(side: &gtk::Box, title: &str, min: f64, max: f64, step: f64) -> (gtk::SpinButton, gtk::Button, gtk::Label) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.set_width_chars(14);
    let spin = gtk::SpinButton::with_range(min, max, step);
    let reset = gtk::Button::with_label("Reset to default");
    let note = gtk::Label::new(None);
    note.add_css_class("muted");
    row.append(&label);
    row.append(&spin);
    row.append(&note);
    row.append(&reset);
    side.append(&row);
    (spin, reset, note)
}

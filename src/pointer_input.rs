//! Pointer bindings at runtime: scroll and click triggers, and the window drag
//! a drag trigger starts. Matching is `InputBindings::find_pointer`; this file
//! decides when an event is the binding's and runs what it asks.
//!
//! A drag's model change is never made inside the grab (a grab handles events
//! while the pointer and keyboard locks are held, and re-laying out takes
//! them): the drop queues a `DragEdit`, `run_pointer_drag_edits` performs it
//! once `process_input_event` has the pointer back, the same deferral the map
//! view uses for its own drops.

use smithay::{
    backend::input::Axis,
    input::{keyboard::GrabStartData as KeyboardStart, pointer::Focus, pointer::GrabStartData as PointerStart},
    utils::{Logical, Point, Rectangle, Size, SERIAL_COUNTER},
};

use crate::input::NavAction;
use crate::input_bindings::device_facts;
use crate::pointer_bindings::{scroll_measure, PointerTrigger, ScrollDirection};
use crate::pointer_drag::{band_slot_at, edit_for_drop, slot_rect, DragEdit, DragKind, DropTarget, PointerDrag};
use crate::state::{MonitorId, PointerWarp, RubixState};

/// A burst of drops can't grow the queue without bound.
const DRAG_EDITS_MAX: usize = 4;

/// One axis of one scroll event: v120 steps and plain amount, as libinput reports them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AxisReading {
    pub v120: Option<f64>,
    pub amount: Option<f64>,
}

impl RubixState {
    /// True while a real or virtual modifier is held: what lets a pointer
    /// binding act over a bar module, which otherwise keeps its own events.
    pub(crate) fn pointer_modifier_held(&self) -> bool {
        let mods = self.seat.get_keyboard().map(|k| k.modifier_state()).unwrap_or_default();
        mods.logo || mods.alt || mods.ctrl || mods.shift || self.gestures.active_mask() != 0
    }

    /// The actions of the binding `trigger` fires right now (device, real and
    /// virtual modifiers considered), if any.
    fn pointer_chain(&self, trigger: PointerTrigger) -> Option<std::rc::Rc<[NavAction]>> {
        let mods = self.seat.get_keyboard().map(|k| k.modifier_state()).unwrap_or_default();
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let facts = device_facts(&self.devices, device);
        self.find_in_views(&mods, |m, v| self.config.bindings.find_pointer(facts.as_ref(), trigger, m, v))
            .map(|b| b.chain.clone())
    }

    /// The first hit of `find` over the modifier views the held virtual modifiers allow
    /// (see `InputBindings::mod_views`).
    pub(crate) fn find_in_views<T>(&self, mods: &smithay::input::keyboard::ModifiersState, mut find: impl FnMut(&smithay::input::keyboard::ModifiersState, u64) -> Option<T>) -> Option<T> {
        let vmask = self.gestures.active_mask();
        let also = self.gestures.also_active();
        crate::input_bindings::InputBindings::mod_views(mods, vmask, &also).iter().find_map(|(m, v)| find(m, *v))
    }

    /// Whether a bar module sits under `pos`.
    pub(crate) fn bar_module_at(&self, pos: Point<f64, Logical>) -> bool {
        self.output_at(pos).is_some_and(|o| {
            self.space
                .output_geometry(&o)
                .is_some_and(|geo| self.bar_runtime.module_at(&o.name(), (pos.x - geo.loc.x as f64, pos.y - geo.loc.y as f64)))
        })
    }

    /// A button went down with no grab active. True when a binding took the
    /// press (and so the client must not see it, nor its release).
    pub(crate) fn pointer_press(&mut self, button: u32) -> bool {
        if !self.config.bindings.has_pointer() {
            return false;
        }
        let Some(pointer) = self.seat.get_pointer() else { return false };
        let pos = pointer.current_location();
        if self.bar_module_at(pos) && !self.pointer_modifier_held() {
            return false;
        }
        let code = button as u16;
        if let Some(chain) = self.pointer_chain(PointerTrigger::Drag(code))
            && self.start_pointer_drag(button, &chain, pos)
        {
            return true;
        }
        let Some(chain) = self.pointer_chain(PointerTrigger::Click(code)) else { return false };
        // The binding acts on the window clicked, like any click would.
        if let Some(id) = self.window_id_at(pos) {
            self.focus_by_id(id);
            self.ipc_dirty = true;
        }
        self.pointer_clicks_consumed.insert(button);
        self.dispatch_chain_with(&chain, PointerWarp::Stay);
        true
    }

    /// A release whose press a click binding took.
    pub(crate) fn pointer_release_consumed(&mut self, button: u32) -> bool {
        self.pointer_clicks_consumed.remove(&button)
    }

    /// One axis event, reduced to the bound directions. Returns which axes a
    /// binding consumed (horizontal, vertical); those must not reach the client.
    pub(crate) fn pointer_scroll(&mut self, wheel: bool, horizontal: AxisReading, vertical: AxisReading) -> (bool, bool) {
        let distance = f64::from(self.config.bindings.timing.scroll_distance);
        let mut consumed = (false, false);
        for (axis, reading) in [(Axis::Horizontal, horizontal), (Axis::Vertical, vertical)] {
            let (amount, unit) = scroll_measure(reading.v120, reading.amount, wheel, distance);
            let slot = usize::from(axis == Axis::Vertical);
            if amount == 0.0 {
                // A finger lifting ends the stroke; so does any stop.
                if reading.amount == Some(0.0) {
                    self.scroll_accumulators[slot].reset();
                }
                continue;
            }
            let direction = match (axis, amount > 0.0) {
                (Axis::Horizontal, true) => ScrollDirection::Right,
                (Axis::Horizontal, false) => ScrollDirection::Left,
                (_, true) => ScrollDirection::Down,
                (_, false) => ScrollDirection::Up,
            };
            let Some(chain) = self.pointer_chain(PointerTrigger::Scroll(direction)) else {
                self.scroll_accumulators[slot].reset();
                continue;
            };
            if axis == Axis::Horizontal {
                consumed.0 = true;
            } else {
                consumed.1 = true;
            }
            let notches = self.scroll_accumulators[slot].feed(amount, unit);
            for _ in 0..notches.unsigned_abs().min(8) {
                self.dispatch_chain_with(&chain, PointerWarp::Stay);
            }
        }
        consumed
    }

    /// Where the grid has `id`: monitor id, column, row.
    fn grid_slot(&self, id: u32) -> Option<(u32, usize, usize)> {
        self.workspace.monitors.iter().find_map(|m| m.locate(id).map(|(col, row)| (m.id, col, row)))
    }

    fn start_pointer_drag(&mut self, button: u32, chain: &[NavAction], pos: Point<f64, Logical>) -> bool {
        let Some(kind) = chain.iter().find_map(|a| match a {
            NavAction::SwapWindow => Some(DragKind::Swap),
            NavAction::MoveWindow => Some(DragKind::Move),
            _ => None,
        }) else {
            return false;
        };
        // Only a window in the grid can be dragged: fullscreen ones sit outside it.
        let Some(id) = self.window_id_at(pos) else { return false };
        let Some((monitor, col, row)) = self.grid_slot(id) else { return false };
        let Some(origin) = self.windows.get(&id).and_then(|w| self.space.element_geometry(w)) else { return false };
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard()) else { return false };
        self.focus_by_id(id);
        self.ipc_dirty = true;
        self.pointer_drag = Some(PointerDrag { id, kind, monitor, group: (col, row), origin, start: pos, pos, target: None });
        let serial = SERIAL_COUNTER.next_serial();
        pointer.set_grab(self, crate::grabs::WindowDragGrab { start_data: PointerStart { focus: None, button, location: pos } }, serial, Focus::Clear);
        keyboard.set_grab(self, crate::grabs::WindowDragKeyboardGrab { start_data: KeyboardStart { focus: None } }, serial);
        self.nudge_render();
        true
    }

    pub(crate) fn pointer_drag_active(&self) -> bool {
        self.pointer_drag.is_some()
    }

    /// The pointer moved during a drag: carry the ghost, retarget the drop.
    pub(crate) fn pointer_drag_motion(&mut self, pos: Point<f64, Logical>) {
        let Some(id) = self.pointer_drag.as_ref().map(|d| d.id) else { return };
        let target = self.drag_target_at(id, pos);
        if let Some(drag) = self.pointer_drag.as_mut() {
            drag.pos = pos;
            drag.target = target;
        }
        self.nudge_render();
    }

    /// What dropping window `dragged` at `pos` would land on.
    fn drag_target_at(&self, dragged: u32, pos: Point<f64, Logical>) -> Option<DropTarget> {
        if let Some(hit) = self.window_id_at(pos) {
            if hit == dragged {
                return None;
            }
            let (monitor, col, row) = self.grid_slot(hit)?;
            let rect = self.space.element_geometry(self.windows.get(&hit)?)?;
            return Some(DropTarget::Window { id: hit, monitor, col, row, rect });
        }
        // Empty ground: a visible column whose active group holds nothing.
        let output = self.output_at(pos)?;
        let monitor_id = output.user_data().get::<MonitorId>()?.0;
        let monitor = self.workspace.monitor(monitor_id)?;
        let bounds = self.output_bounds_for(monitor_id)?;
        if pos.y < f64::from(bounds.y) || pos.y >= f64::from(bounds.y + bounds.height) {
            return None;
        }
        let band = monitor.band();
        let slot = band_slot_at(bounds, monitor.visible_columns(), pos.x)?;
        let col = band.start + slot;
        if col >= band.end {
            return None;
        }
        let column = monitor.columns().get(col)?;
        let row = column.active_row();
        if column.groups().get(row)?.layout.is_some() {
            return None;
        }
        let r = slot_rect(bounds, monitor.visible_columns(), slot);
        let rect = Rectangle::new(Point::from((r.x as i32, r.y as i32)), Size::from((r.width as i32, r.height as i32)));
        Some(DropTarget::EmptyGroup { monitor: monitor_id, col, row, rect })
    }

    /// The button let go: queue what the drop means. The grab releases itself.
    pub(crate) fn pointer_drag_release(&mut self) {
        let Some(drag) = self.pointer_drag.take() else { return };
        if let Some(edit) = edit_for_drop(&drag, drag.target)
            && self.pointer_drag_edits.len() < DRAG_EDITS_MAX
        {
            self.pointer_drag_edits.push(edit);
        }
        self.nudge_render();
    }

    /// Escape, or the grab was taken away: drop the drag without a drop.
    pub(crate) fn pointer_drag_abort(&mut self) {
        if self.pointer_drag.take().is_some() {
            self.nudge_render();
        }
    }

    /// Runs the queued drops; called with no grab handling an event. The queue
    /// is taken first, so an edit can never queue another into this run.
    pub(crate) fn run_pointer_drag_edits(&mut self) {
        let edits = std::mem::take(&mut self.pointer_drag_edits);
        if edits.is_empty() {
            return;
        }
        for edit in edits {
            match edit {
                DragEdit::Swap { a, b } => {
                    self.swap_windows_in_model(a, b);
                }
                DragEdit::Move { id, monitor, to } => {
                    let name = self
                        .space
                        .outputs()
                        .find(|o| o.user_data().get::<MonitorId>().is_some_and(|m| m.0 == monitor))
                        .map(|o| o.name());
                    if let Some(name) = name {
                        self.move_window_in_model(&name, id, to);
                    }
                }
            }
        }
        self.focus_active_window();
        self.ipc_dirty = true;
        self.nudge_render();
    }

    /// Windows `a` and `b` trade places in the grid, wherever each is; focus
    /// follows `a` to its new spot. Uses only the model's own accessors: each
    /// group is taken out of its slot, rewritten, and put back.
    fn swap_windows_in_model(&mut self, a: u32, b: u32) -> bool {
        use crate::model::grid::Group;
        let (Some((ma, ca, ra)), Some((mb, cb, rb))) = (self.grid_slot(a), self.grid_slot(b)) else { return false };
        let take = |this: &mut Self, monitor: u32, col: usize, row: usize| -> Option<Group> {
            let m = this.workspace.monitor_mut(monitor)?;
            m.set_active_slot(col, row).then(|| std::mem::replace(m.active_group_mut(), Group::empty()))
        };
        let put = |this: &mut Self, monitor: u32, col: usize, row: usize, group: Group| {
            if let Some(m) = this.workspace.monitor_mut(monitor)
                && m.set_active_slot(col, row)
            {
                *m.active_group_mut() = group;
            }
        };
        let swapped = if (ma, ca, ra) == (mb, cb, rb) {
            let Some(mut group) = take(self, ma, ca, ra) else { return false };
            let ok = crate::pointer_drag::swap_within_group(&mut group, a, b);
            put(self, ma, ca, ra, group);
            ok
        } else {
            let Some(mut ga) = take(self, ma, ca, ra) else { return false };
            let Some(mut gb) = take(self, mb, cb, rb) else {
                put(self, ma, ca, ra, ga);
                return false;
            };
            let ok = crate::pointer_drag::swap_across_groups(&mut ga, &mut gb, a, b);
            put(self, ma, ca, ra, ga);
            put(self, mb, cb, rb, gb);
            ok
        };
        if !swapped {
            return false;
        }
        self.set_active_monitor(mb);
        if let Some(m) = self.workspace.monitor_mut(mb) {
            m.focus_window(a);
        }
        self.apply_layout();
        true
    }
}

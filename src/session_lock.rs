//! ext-session-lock-v1: a client such as `swaylock` locks the session, and
//! until it says `unlock_and_destroy` nothing but its lock surfaces is drawn
//! and nothing but those surfaces receives input.
//!
//! Enforcement points, so a reviewer can check them all from here:
//! - rendering: `compose::compose_output_elements` returns
//!   `lock_output_elements` instead of the scene, which covers every live
//!   output, screencopy and the portal's monitor capture; the portal's window
//!   capture returns `cover_element` (portal/capture.rs).
//! - direct scanout: `udev::fullscreen_scanout_target` yields `None`.
//! - input: `process_input_event` and `handle_key` hand every event to
//!   `locked_input_event`/`locked_key`; `dispatch_chain_with`,
//!   `dispatch_nav_with`, `inject_key` and IPC `focus_window` refuse to act.
//! - focus: `lock_enforce_focus` runs before every locked input event and
//!   after any keyboard focus change made while locked (`focus_changed`).
//!
//! The session stays locked if the locker dies: only the confirmed locker's
//! own `unlock_and_destroy` unlocks, and a new locker may take over.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement,
};
use smithay::backend::renderer::element::{Kind, RenderElement};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::utils::{send_frames_surface_tree, under_from_surface_tree};
use smithay::desktop::{PopupKind, PopupManager, WindowSurfaceType};
use smithay::input::keyboard::{FilterResult, Keycode};
use smithay::input::pointer::{AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, SERIAL_COUNTER};
use smithay::wayland::session_lock::{
    LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
};

use crate::compose::{ComposeOptions, CursorMode, WrapMode};
use crate::cursor::RubixRenderElement;
use crate::focus::KeyboardFocusTarget;
use crate::rounding::GlesAccess;
use crate::state::{ClientState, RubixState};

/// Which lock object owns the session. Generic over the lock handle so the
/// policy is testable without a Wayland display.
#[derive(Debug)]
pub(crate) struct LockBook<T> {
    /// Survives the locker's death: an abandoned session stays locked.
    pub(crate) locked: bool,
    locker: Option<T>,
    /// Lock objects sent `finished` because another locker was alive. Kept to
    /// recognise their `unlock_and_destroy`, which smithay forwards to
    /// `unlock` after posting the protocol error.
    rejected: Vec<T>,
}

impl<T> Default for LockBook<T> {
    fn default() -> Self {
        Self { locked: false, locker: None, rejected: Vec::new() }
    }
}

impl<T: PartialEq> LockBook<T> {
    /// A new lock request: true when `lock` now owns the session. Refused only
    /// while a live locker holds it; an abandoned lock is taken over.
    pub(crate) fn request(&mut self, lock: T, alive: impl Fn(&T) -> bool) -> bool {
        self.rejected.retain(|r| alive(r));
        if self.locker.as_ref().is_some_and(&alive) {
            self.rejected.push(lock);
            return false;
        }
        self.locker = Some(lock);
        self.locked = true;
        true
    }

    /// `unlock_and_destroy` arrived from some lock object; true when the
    /// session is now unlocked. smithay does not say which object sent it, but
    /// it kills a refused locker's client for that request just before calling
    /// here, so a refused lock whose client is `killed` (and not yet cleaned
    /// up, hence still `alive`) is the sender and the request is ignored. A
    /// refused client killed for another reason in the same dispatch keeps the
    /// session locked, which is the safe way to be wrong.
    pub(crate) fn unlock(&mut self, alive: impl Fn(&T) -> bool, killed: impl Fn(&T) -> bool) -> bool {
        if !self.locked || self.rejected.iter().any(|r| alive(r) && killed(r)) {
            return false;
        }
        self.locked = false;
        self.locker = None;
        true
    }

    pub(crate) fn locker(&self) -> Option<&T> {
        self.locker.as_ref()
    }

    /// Locked with no locker, as after a crashed locker: the boot-locked
    /// session, until the first client takes the lock and unlocks it.
    pub(crate) fn start_locked(&mut self) {
        self.locked = true;
    }
}

/// Respawn delays for the boot locker: 0.5s, doubling to 8s, back to 0.5s
/// once a locker has survived 30s.
#[derive(Debug)]
pub(crate) struct RespawnBackoff {
    next: std::time::Duration,
}

impl RespawnBackoff {
    const MIN: std::time::Duration = std::time::Duration::from_millis(500);
    const MAX: std::time::Duration = std::time::Duration::from_secs(8);
    const STABLE: std::time::Duration = std::time::Duration::from_secs(30);

    pub(crate) fn new() -> Self {
        Self { next: Self::MIN }
    }

    /// The wait before respawning a locker that ran for `ran_for` before exiting.
    pub(crate) fn delay_after(&mut self, ran_for: std::time::Duration) -> std::time::Duration {
        if ran_for >= Self::STABLE {
            self.next = Self::MIN;
        }
        let delay = self.next;
        self.next = (delay * 2).min(Self::MAX);
        delay
    }
}

/// `rubix --start-locked`: the session boots locked and `[lock] command` runs
/// as the locker until the first unlock.
pub(crate) struct BootLock {
    backoff: RespawnBackoff,
    exits: smithay::reexports::calloop::channel::Sender<std::time::Duration>,
    /// Set by `main` when startup commands are held back; `Some(display)`
    /// runs them on the first unlock.
    pub(crate) deferred_startup: Option<Option<u32>>,
}

pub(crate) struct SessionLock {
    manager: SessionLockManagerState,
    book: LockBook<ExtSessionLockV1>,
    surfaces: Vec<(Output, LockSurface)>,
    /// The output whose lock surface takes the keyboard; follows clicks.
    focus_output: Option<Output>,
    /// Per-output cover, kept so its id (and so damage) is stable across frames.
    covers: RefCell<HashMap<String, SolidColorBuffer>>,
    /// `Some` from boot until the first unlock when started with `--start-locked`.
    pub(crate) boot: Option<BootLock>,
}

impl SessionLock {
    pub(crate) fn new(dh: &DisplayHandle) -> Self {
        Self {
            manager: SessionLockManagerState::new::<RubixState, _>(dh, |_| true),
            book: LockBook::default(),
            surfaces: Vec::new(),
            focus_output: None,
            covers: RefCell::new(HashMap::new()),
            boot: None,
        }
    }

    pub(crate) fn is_locked(&self) -> bool {
        self.book.locked
    }

    fn surface_for(&self, output: &Output) -> Option<&LockSurface> {
        self.surfaces.iter().find(|(o, s)| o == output && s.alive()).map(|(_, s)| s)
    }
}

fn client_killed(lock: &ExtSessionLockV1) -> bool {
    lock.client()
        .and_then(|c| c.get_data::<ClientState>().map(|d| d.killed.load(Ordering::Relaxed)))
        .unwrap_or(false)
}

impl SessionLockHandler for RubixState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock.manager
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        let lock = confirmation.ext_session_lock().clone();
        let fresh = !self.session_lock.book.locked;
        if !self.session_lock.book.request(lock, |l| l.is_alive()) {
            tracing::warn!("session lock refused: another locker holds the session");
            return;
        }
        if fresh {
            tracing::info!("session locked");
            self.lock_engage();
        } else {
            tracing::info!("session lock taken over by a new locker");
        }
        confirmation.lock();
        self.nudge_render();
    }

    fn unlock(&mut self) {
        if !self.session_lock.book.unlock(|l| l.is_alive(), client_killed) {
            tracing::warn!("session unlock ignored: not from the lock that owns the session");
            return;
        }
        tracing::info!("session unlocked");
        if let Some(boot) = self.session_lock.boot.take() {
            if let Some(display) = boot.deferred_startup {
                crate::run_startup_commands(self, display);
            }
        }
        self.session_lock.surfaces.clear();
        self.session_lock.focus_output = None;
        self.focus_active_window();
        let pos = self.pointer_location;
        let under = self.surface_under(pos);
        if let Some(pointer) = self.seat.get_pointer() {
            let time = self.start_time.elapsed().as_millis() as u32;
            pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
        }
        self.ipc_dirty = true;
        self.nudge_render();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let owner = self.session_lock.book.locker().and_then(|l| l.client());
        if owner.is_none() || surface.wl_surface().client() != owner {
            tracing::warn!("ignoring a lock surface from a client that does not hold the lock");
            return;
        }
        let Some(output) = Output::from_resource(&wl_output) else { return };
        configure_lock_surface(self, &output, &surface);
        output.enter(surface.wl_surface());
        self.session_lock.surfaces.retain(|(o, s)| o != &output && s.alive());
        self.session_lock.surfaces.push((output, surface));
        self.lock_enforce_focus();
        self.nudge_render();
    }
}

fn configure_lock_surface(state: &RubixState, output: &Output, surface: &LockSurface) {
    let Some(geo) = state.space.output_geometry(output) else { return };
    let size = Size::<u32, Logical>::from((geo.size.w.max(1) as u32, geo.size.h.max(1) as u32));
    surface.with_pending_state(|s| s.size = Some(size));
}

impl RubixState {
    /// The session just went from unlocked to locked: drop everything that
    /// could act or deliver input on its own afterwards.
    fn lock_engage(&mut self) {
        self.session_lock.focus_output = self.active_monitor_output();
        self.lock_enforce_focus();
        // Withheld typing keys replay into `locked_key` (the lock surface or
        // nowhere) and pending gesture fires are dropped.
        self.gesture_reset();
        self.reset_analog_points();
        self.pointer_drag_abort();
        self.menu_close();
        self.menu_release_grabs();
        if let Some(pointer) = self.seat.get_pointer() {
            let time = self.start_time.elapsed().as_millis() as u32;
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
            let pos = self.pointer_location;
            let under = self.lock_surface_under(pos);
            pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
        }
        self.ipc_dirty = true;
    }

    /// `--start-locked`: lock before any output exists, so the first frame on
    /// every output is already the lock cover. Call before the backend starts.
    pub(crate) fn start_locked(&mut self) {
        use smithay::reexports::calloop::channel;
        let (tx, rx) = channel::channel::<std::time::Duration>();
        let inserted = self.loop_handle.insert_source(rx, |event, _, data: &mut RubixState| {
            if let channel::Event::Msg(ran_for) = event {
                data.boot_locker_exited(ran_for);
            }
        });
        if let Err(e) = inserted {
            tracing::error!("boot lock: failed to watch the locker: {e}");
        }
        self.session_lock.book.start_locked();
        self.session_lock.boot = Some(BootLock { backoff: RespawnBackoff::new(), exits: tx, deferred_startup: None });
    }

    /// Run `[lock] command`; its exit (or a failed spawn) is reported on the
    /// boot lock's channel with how long it ran.
    pub(crate) fn boot_locker_spawn(&mut self) {
        let Some(boot) = &self.session_lock.boot else { return };
        let tx = boot.exits.clone();
        let command = self.config.lock.command.trim().to_string();
        if command.is_empty() {
            tracing::error!("boot lock: [lock] command is empty; the session stays locked with no locker");
            return;
        }
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(&command);
        if let Some(n) = self.xdisplay {
            cmd.env("DISPLAY", format!(":{n}"));
        }
        cmd.envs(self.theme_env.iter().cloned());
        crate::detach_stdio(&mut cmd);
        let started = std::time::Instant::now();
        match cmd.spawn() {
            Ok(mut child) => {
                tracing::info!("boot lock: locker started: {command}");
                std::thread::spawn(move || {
                    let _ = child.wait();
                    let _ = tx.send(started.elapsed());
                });
            }
            Err(e) => {
                tracing::warn!("boot lock: failed to spawn locker: {e}");
                let _ = tx.send(std::time::Duration::ZERO);
            }
        }
    }

    /// The locker process ended. The respawn always waits out the backoff,
    /// and re-checks the lock state when it fires: a locker that unlocked
    /// and then exited must not be respawned.
    fn boot_locker_exited(&mut self, ran_for: std::time::Duration) {
        if !self.session_lock.book.locked {
            return;
        }
        let Some(boot) = &mut self.session_lock.boot else { return };
        let delay = boot.backoff.delay_after(ran_for);
        tracing::warn!("boot lock: locker exited after {ran_for:?} without unlocking; respawning in {delay:?}");
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
        let _ = self.loop_handle.insert_source(timer, |_, _, data: &mut RubixState| {
            if data.session_lock.boot.is_some() && data.session_lock.book.locked {
                data.boot_locker_spawn();
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }

    /// Re-size every lock surface to its output, after an output changed size.
    pub(crate) fn lock_reconfigure(&mut self) {
        for (output, surface) in &self.session_lock.surfaces {
            configure_lock_surface(self, output, surface);
            surface.send_configure();
        }
    }

    fn lock_focus_surface(&self) -> Option<WlSurface> {
        let lock = &self.session_lock;
        lock.focus_output
            .as_ref()
            .and_then(|o| lock.surface_for(o))
            .or_else(|| self.active_monitor_output().and_then(|o| lock.surface_for(&o)))
            .or_else(|| lock.surfaces.iter().map(|(_, s)| s).find(|s| s.alive()))
            .map(|s| s.wl_surface().clone())
    }

    /// While locked, the keyboard belongs to a lock surface (or to nothing
    /// until one exists) and no grab may redirect it.
    pub(crate) fn lock_enforce_focus(&mut self) {
        if !self.session_lock.is_locked() {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let target = self.lock_focus_surface().map(KeyboardFocusTarget::Wayland);
        if keyboard.current_focus() != target {
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    /// Called from `focus_changed`: something moved keyboard focus while
    /// locked (a window mapping, an activation request); put it back once
    /// the current dispatch is done.
    pub(crate) fn lock_focus_changed(&mut self) {
        if self.session_lock.is_locked() {
            self.loop_handle.insert_idle(|data| data.lock_enforce_focus());
        }
    }

    /// A lock surface died (usually with its client): drop it, and say so if
    /// the locker is gone and the session is now held by the cover alone.
    pub(crate) fn lock_surface_destroyed(&mut self) {
        if !self.session_lock.is_locked() {
            return;
        }
        self.loop_handle.insert_idle(|data| {
            let lock = &mut data.session_lock;
            let before = lock.surfaces.len();
            lock.surfaces.retain(|(_, s)| s.alive());
            let dropped = lock.surfaces.len() < before;
            if dropped && lock.book.locked && !lock.book.locker().is_some_and(|l| l.is_alive()) {
                tracing::warn!("session locker exited without unlocking; session stays locked");
            }
        });
    }

    fn lock_surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.output_at(pos)?;
        let geo = self.space.output_geometry(&output)?;
        let surface = self.session_lock.surface_for(&output)?;
        // Popups sit above the lock surface, topmost first.
        for (popup, offset) in lock_popups(surface.wl_surface()).into_iter().rev() {
            let origin = geo.loc + offset - popup.geometry().loc;
            if let Some((s, loc)) = under_from_surface_tree(popup.wl_surface(), pos, origin, WindowSurfaceType::ALL) {
                return Some((s, loc.to_f64()));
            }
        }
        under_from_surface_tree(surface.wl_surface(), pos, geo.loc, WindowSurfaceType::ALL)
            .map(|(s, loc)| (s, loc.to_f64()))
    }

    /// A popup with no parent yet, opened by the locker while locked, hangs off
    /// the lock surface: ext-session-lock surfaces have no xdg_surface for the
    /// client to name as parent. Called before the popup is tracked.
    pub(crate) fn lock_adopt_popup(&self, popup: &smithay::wayland::shell::xdg::PopupSurface) {
        if !self.session_lock.is_locked() || popup.get_parent_surface().is_some() {
            return;
        }
        let locker_client = self.session_lock.book.locker().and_then(|l| l.client());
        if locker_client.is_none() || popup.wl_surface().client() != locker_client {
            return;
        }
        let Some(parent) = self.lock_focus_surface() else { return };
        smithay::wayland::compositor::with_states(popup.wl_surface(), |states| {
            if let Some(data) = states.data_map.get::<smithay::wayland::shell::xdg::XdgPopupSurfaceData>() {
                data.lock().unwrap().parent = Some(parent);
            }
        });
    }

    /// Place a popup rooted on a lock surface inside that surface's output.
    /// Returns false when `root` is not a lock surface.
    pub(crate) fn unconstrain_lock_popup(&self, popup: &smithay::wayland::shell::xdg::PopupSurface, root: &WlSurface) -> bool {
        let Some((output, _)) = self.session_lock.surfaces.iter().find(|(_, s)| s.wl_surface() == root) else {
            return false;
        };
        let Some(geo) = self.space.output_geometry(output) else { return true };
        // Resolved outside with_pending_state: see the deadlock note in unconstrain_popup.
        let coords = smithay::desktop::get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        let target = Rectangle::<i32, Logical>::new(Point::from((0, 0)) - coords, geo.size);
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
        true
    }

    /// One key edge while locked: VT switching is the only thing the
    /// compositor keeps; everything else goes to the focused lock surface.
    pub(crate) fn locked_key(&mut self, key_code: Keycode, key_state: KeyState, time: u32) {
        self.lock_enforce_focus();
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let vt = keyboard.input::<i32, _>(self, key_code, key_state, SERIAL_COUNTER.next_serial(), time, |_, _, handle| {
            let sym = handle.modified_sym().raw();
            match crate::input::vt_for_keysym(sym) {
                Some(vt) => FilterResult::Intercept(vt),
                None => FilterResult::Forward,
            }
        });
        if key_state == KeyState::Pressed {
            if let Some(vt) = vt {
                self.pending_vt = Some(vt);
            }
        }
    }

    fn locked_pointer_to(&mut self, pos: Point<f64, Logical>, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else { return };
        let from = self.pointer_location;
        self.pointer_location = pos;
        self.nudge_pointer_move(from, pos);
        let under = self.lock_surface_under(pos);
        pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
    }

    /// Every input event while locked. No bindings, gestures, typing stage,
    /// pointer bindings, bar or focus-follows-mouse: the lock surface or nothing.
    pub(crate) fn locked_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.lock_enforce_focus();
        if let Some(pointer) = self.seat.get_pointer() {
            if pointer.is_grabbed() {
                let time = self.start_time.elapsed().as_millis() as u32;
                pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
            }
        }
        match event {
            InputEvent::Keyboard { event, .. } => {
                let time = Event::time_msec(&event);
                let key_state = event.state();
                let node = smithay::backend::input::Device::id(&Event::device(&event));
                // Key-to-key remaps only; a remap's release must reach XKB or
                // the remapped key stays held for the password prompt.
                let key_code = self.remap_key(node, event.key_code(), key_state == KeyState::Pressed);
                self.locked_key(key_code, key_state, time);
            }
            InputEvent::PointerMotion { event, .. } => {
                let pos = self.clamp_to_outputs(self.pointer_location + event.delta());
                self.locked_pointer_to(pos, event.time_msec());
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let output = self.output_at(self.pointer_location).or_else(|| self.space.outputs().next().cloned());
                let Some(geo) = output.and_then(|o| self.space.output_geometry(&o)) else { return };
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                self.locked_pointer_to(pos, event.time_msec());
            }
            InputEvent::PointerButton { event, .. } => {
                let pressed = event.state() == ButtonState::Pressed;
                if pressed {
                    self.pointer_buttons_down += 1;
                } else {
                    self.pointer_buttons_down = self.pointer_buttons_down.saturating_sub(1);
                }
                let pos = self.pointer_location;
                // Re-target first: the pointer may still point at whatever it
                // was over before the lock, or at a since-replaced surface.
                self.locked_pointer_to(pos, event.time_msec());
                if pressed {
                    if let Some(output) = self.output_at(pos).filter(|o| self.session_lock.surface_for(o).is_some()) {
                        self.session_lock.focus_output = Some(output);
                        self.lock_enforce_focus();
                    }
                }
                let Some(pointer) = self.seat.get_pointer() else { return };
                pointer.button(
                    self,
                    &ButtonEvent {
                        button: event.button_code(),
                        state: event.state(),
                        serial: SERIAL_COUNTER.next_serial(),
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                let Some(pointer) = self.seat.get_pointer() else { return };
                let mut frame = AxisFrame::new(event.time_msec()).source(event.source());
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let v120 = event.amount_v120(axis);
                    let amount = event.amount(axis).unwrap_or_else(|| v120.unwrap_or(0.0) * 15.0 / 120.0);
                    if amount != 0.0 {
                        frame = frame.value(axis, amount);
                        if let Some(discrete) = v120 {
                            frame = frame.v120(axis, discrete as i32);
                        }
                    } else if event.source() == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}

/// Live popups rooted on `root`, parents before children, with their offset
/// from the root's origin.
fn lock_popups(root: &WlSurface) -> Vec<(PopupKind, Point<i32, Logical>)> {
    PopupManager::popups_for_surface(root).filter(|(p, _)| p.alive()).collect()
}

/// Frame callbacks for this output's lock surface, so the locker can animate
/// (swaylock redraws its indicator on frame callbacks).
pub(crate) fn send_lock_frames(state: &RubixState, output: &Output, elapsed: std::time::Duration) {
    if let Some(surface) = state.session_lock.surface_for(output) {
        let surfaces = std::iter::once(surface.wl_surface().clone())
            .chain(lock_popups(surface.wl_surface()).into_iter().map(|(p, _)| p.wl_surface().clone()));
        for surface in surfaces {
            send_frames_surface_tree(&surface, output, elapsed, Some(std::time::Duration::ZERO), |_, _| {
                Some(output.clone())
            });
        }
    }
}

/// The configured lock color as a full-size element of `size` physical pixels.
pub(crate) fn cover_element<R>(state: &RubixState, key: &str, size: Size<i32, Physical>) -> RubixRenderElement<R>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    let c = state.config.lock.color;
    let mut covers = state.session_lock.covers.borrow_mut();
    let buffer = covers
        .entry(key.to_owned())
        .and_modify(|b| b.update((size.w, size.h), c))
        .or_insert_with(|| SolidColorBuffer::new((size.w, size.h), c));
    RubixRenderElement::Solid(SolidColorRenderElement::from_buffer(
        buffer,
        Point::<i32, Physical>::from((0, 0)),
        1.0,
        1.0,
        Kind::Unspecified,
    ))
}

/// Everything `output` shows while locked, top first: the cursor, the lock
/// surface (if the locker gave this output one yet), then the cover color.
pub(crate) fn lock_output_elements<R>(
    state: &RubixState,
    renderer: &mut R,
    output: &Output,
    opts: &ComposeOptions<'_>,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    let mut elements = Vec::new();
    let Some(geo) = state.space.output_geometry(output) else { return elements };

    // Only the compositor's own cursor or one the locker set; another
    // client's cursor surface is not drawn over the lock screen.
    let locker_client = state.session_lock.book.locker().and_then(|l| l.client());
    let status = match &state.cursor_status {
        CursorImageStatus::Surface(s) if s.client() != locker_client || locker_client.is_none() => {
            CursorImageStatus::default_named()
        }
        other => other.clone(),
    };
    let cursor = match opts.cursor {
        CursorMode::Hidden => Vec::new(),
        CursorMode::Global => {
            crate::cursor::pointer_render_elements(renderer, &status, state.pointer_location, opts.scale)
        }
        CursorMode::OutputLocal if geo.to_f64().contains(state.pointer_location) => {
            let local = state.pointer_location - geo.loc.to_f64();
            crate::cursor::pointer_render_elements(renderer, &status, local, opts.scale)
        }
        CursorMode::OutputLocal => Vec::new(),
    };
    elements.extend(crate::compose::wrap_chrome(cursor, &opts.wrap, opts.scale, state.sdr_white_nits));

    if let Some(lock_surface) = state.session_lock.surface_for(output) {
        let root = lock_surface.wl_surface();
        // Topmost popup first, then the lock surface itself.
        let mut layers: Vec<(WlSurface, Point<i32, Logical>)> = lock_popups(root)
            .into_iter()
            .rev()
            .map(|(p, offset)| (p.wl_surface().clone(), offset - p.geometry().loc))
            .collect();
        layers.push((root.clone(), Point::from((0, 0))));
        for (surface, loc) in &layers {
            let elems: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
                renderer,
                surface,
                loc.to_physical_precise_round(opts.scale),
                Scale::from(opts.scale),
                1.0,
                Kind::Unspecified,
            );
            for e in elems {
                elements.push(match &opts.wrap {
                    WrapMode::Sdr { tonemap: true } => {
                        crate::rounding::tonemap_sdr_element(renderer, surface, e, opts.scale, state.sdr_white_nits)
                    }
                    WrapMode::Sdr { tonemap: false } | WrapMode::HdrComposite { round: None, .. } => {
                        RubixRenderElement::Surface(e)
                    }
                    WrapMode::HdrComposite { round: Some(shaders), .. } => {
                        RubixRenderElement::Rounded(crate::rounding::RoundedElement::with_program(
                            e,
                            shaders,
                            crate::rounding::RoundMode::Decode(crate::color_management::surface_decode_kind(surface)),
                            Scale::from(opts.scale),
                            state.sdr_white_nits,
                        ))
                    }
                });
            }
        }
    }

    let size = geo.size.to_physical_precise_round(opts.scale);
    let cover = cover_element(state, &output.name(), size);
    elements.extend(crate::compose::wrap_chrome(vec![cover], &opts.wrap, opts.scale, state.sdr_white_nits));
    elements
}

#[cfg(test)]
#[path = "session_lock_tests.rs"]
mod tests;

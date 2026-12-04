use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    desktop::WindowSurface,
    input::{
        keyboard::{
            keysyms::{
                KEY_Hyper_R, KEY_ISO_Level3_Shift, KEY_ISO_Level5_Shift, KEY_Shift_L,
                KEY_Escape, KEY_XF86Switch_VT_1, KEY_XF86Switch_VT_12,
            },
            xkb::{self, Keysym},
            FilterResult, ModifiersState,
        },
        pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent},
    },
    utils::SERIAL_COUNTER,
    wayland::{
        compositor::RegionAttributes,
        pointer_constraints::{PointerConstraint, with_pointer_constraint},
    },
};

use serde::{Deserialize, Serialize};

use std::rc::Rc;

use crate::focus::KeyboardFocusTarget;
use crate::state::{PointerWarp, RubixState, Transition};
use crate::model::grid::{Direction, RevealKind};

/// A Rubix navigation chord. Bound to a chord in `config.toml`, where the value
/// is this variant's exact name -- serde deserializes it straight into the enum,
/// so there is no chord-name translation table in code. The direction is baked
/// into the variant name; the motion sign is derived once at the dispatch site.
/// `Serialize` is the wire format `Reply::Chord` and the listen-mode editor
/// consume (see ipc.rs's `broadcast_chord`) -- unit variants serialize as
/// their bare name and `Spawn` as `{"Spawn":"cmd"}`, the same vocabulary
/// `input.toml` already uses on the way in. No `rename_all`/`rename`: the
/// exact Rust identifier IS the config syntax, so any attribute here would
/// silently fork the two.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum NavAction {
    ScrollColumnDown,   // scroll rows within the active column
    ScrollColumnUp,     //  "
    RotateColumnsRight, // rotate whole columns
    RotateColumnsLeft,  //  "
    RotateActiveGroupsRight, // rotate only each column's active group across columns
    RotateActiveGroupsLeft,  //  "
    // Promote the focused window into a brand-new column on one side of the
    // active one, widening the visible band so it stays on screen.
    MoveToNewColumnLeft,
    MoveToNewColumnRight,
    // Split the focused window out of its group into a brand-new group just
    // above/below it in the same column. No-op when it is alone in its group.
    MoveToNewGroupUp,
    MoveToNewGroupDown,
    // Move the cursor to the next monitor, wrapping; and carry the focused
    // window over to it. Order is the model's monitor list (output discovery
    // order), not spatial left-to-right.
    FocusNextMonitor,
    MoveWindowToNextMonitor,
    // Trade the active group with the one next to it, cursor following the group
    // that moved. Does not wrap, and horizontal swaps stay inside the visible band.
    SwapGroupUp,
    SwapGroupDown,
    SwapGroupLeft,
    SwapGroupRight,
    MoveActiveColumnRight, // move the active_column pointer through the list of visible columns
    MoveActiveColumnLeft,  // without actually mutating the list.
    NewGroup,           // insert a fresh empty group after the active one and make it active
    Spawn(String),                 // Spawn a new command.
    Quit,               // stop the compositor (the only in-session exit on the TTY backend)
    IncrementVisibleColumns,
    DecrementVisibleColumns,
    FlipSplitDirection,
    MoveFocusedWindowUp,
    MoveFocusedWindowDown,
    MoveFocusedWindowLeft,
    MoveFocusedWindowRight,
    // Move focus to the nearest window in a direction, crossing group and column
    // divides and wrapping at the edges. Unlike the Move/Rotate/Scroll chords
    // these navigate the WHOLE cube, so they can reach a window that is off
    // screen -- the compositor then scrolls or rotates to bring it into view.
    FocusWindowUp,
    FocusWindowDown,
    FocusWindowLeft,
    FocusWindowRight,
    ToggleMaximize,        // the focused window's group as a temporary stack at monitor size; releases when focus leaves the group
    // Stack the focused window's group (every window takes the group's whole
    // rect, the focused one on top), or unstack it. Persists until toggled.
    ToggleStack,
    // Focus the next/previous window in the stack's order. Not applicable on an
    // unstacked group or at either end of the stack (no wrap), so a binding
    // list falls through to its next action.
    StackNext,
    StackPrev,
    // As StackNext/StackPrev, but past either end of the stack they wrap to the
    // other. Still not applicable on an unstacked group (or a one-window stack),
    // so a binding list falls through.
    StackNextWrapping,
    StackPrevWrapping,
    // Drag actions, valid only as the value of a drag trigger ("M5+LeftDrag"):
    // the window under the pointer follows it as a ghost; dropped on another
    // window it trades places with it (SwapWindow) or joins its group
    // (MoveWindow), dropped on an empty group it moves there. Escape or a drop
    // on nothing cancels. Bound to anything else they do nothing.
    SwapWindow,
    MoveWindow,
    FocusFullscreen,   // return to a fullscreen window (they sit outside the grid)
    ToggleFullscreen,  // put the focused window into fullscreen, or take it out; works whether or not the client asked
    RemoveWindow,      // close (politely) then unconditionally detach the focused window
    ToggleFocusFollowsMouse, // flip hover-to-focus live; config re-seeds it on save
    ToggleMouseFollowsFocus, // flip warp-on-focus live; config re-seeds it on save
    IncreaseSdrWhite,
    DecreaseSdrWhite,
    ToggleHdr,
    RecoverGpu,        // retry GPU context-loss recovery after it gave up (or force a device rebuild)
    // Lock the focused window's effects: forces full opacity with no backdrop
    // blur/refraction regardless of decoration rules, and lets border rules
    // match on the lock for a distinct border. Per window, toggled again to
    // release; not persisted across a restart. See
    // `RubixState::toggle_window_effects_lock`.
    ToggleEffectsLock,
    // Open or close the map view grown out of the active output's minimap.
    ToggleMap,
    // Open or close the learn overlay: press any key on any device to see what it does and
    // assign it (learn.rs). Keep `ACTIONS` in learn.rs in step with this enum.
    ToggleLearn,
    // Alt+Tab-style cycling in the map, most recently used first; releasing the
    // chord's modifiers commits. MapCycleBack steps the other way.
    MapCycle,
    MapCycleBack,
    // Layer control, by the layer's name (`{ ToggleLayer = "game" }`). A manual
    // choice overrides the layer's automatic condition until that condition
    // next changes; see `layers.rs`. An unknown name is reported and ignored.
    ToggleLayer(String),
    EnableLayer(String),
    DisableLayer(String),
    // Send a key to the focused client as if typed: `{ EmitKey = "grave" }`,
    // `{ EmitKey = "Control+x" }` (Super/Alt/Ctrl/Shift, then an evdev key
    // name). Press and release, with the modifiers around it; it never passes
    // back through the bindings.
    EmitKey(String),
    // Does nothing. Binds a gesture key so it is consumed without an effect.
    NoOp,
    // Set a control of a peripheral addon (device_control.rs, docs/specs/device-control.md):
    // `{ DeviceControl = { device = "tartarus_pro", control = "analog_mode", value = "Toggle" } }`.
    // `value` is a literal for the control's kind, or Toggle / Next / Prev / Invoke. Not
    // applicable when the addon, device or control is absent or the value does not fit its
    // kind, so a fallback chain moves on.
    DeviceControl { device: String, control: String, value: serde_json::Value },
}

/// A key event as it reached the pipeline (after remapping), kept so it can be
/// run through again once the typing engine or an `also` modifier has decided.
#[derive(Clone, Debug)]
pub(crate) struct ReplayKey {
    pub code: smithay::input::keyboard::Keycode,
    pub state: KeyState,
    pub time: u32,
    pub device: Option<crate::devices::EventDevice>,
}

/// Per-press adjustment for the IncreaseSdrWhite/DecreaseSdrWhite chords, in
/// nits. Tunable; the resolved value is always clamped to [80, 300] (mirrors
/// hdr_shaders::SDR_WHITE_NITS's doc comment and Config::resolve's clamp).
const SDR_WHITE_STEP: f32 = 10.0;

/// The outcome of the keyboard filter: either a config-bound navigation action,
/// or a VT switch. VT switching is a backend/session concern (only the udev
/// backend owns a session), so the filter can't act on it directly -- it stashes
/// the target VT in [`RubixState::pending_vt`] for the backend's input source to
/// consume. Resolving the chord here reuses the seat's live xkb state (the
/// keymap turns Ctrl+Alt+Fn into an `XF86Switch_VT_n` keysym) instead of
/// re-deriving modifiers in the backend.
enum KeyAction {
    /// A binding's actions in order; the first that applies runs.
    Chain(Rc<[NavAction]>),
    SwitchVt(i32),
    /// The key belongs to the gesture engine: not forwarded, nothing to run here.
    Consumed,
}

/// Render a chord the same way `config::parse_chord` reads one, so a
/// listen-mode editor can feed what it sees straight back into
/// `input.toml`/`triggers.toml`: modifier tokens in a fixed order (Super,
/// Control, Alt, Shift), joined with `+`, ending in the xkb keysym name for
/// the resolved (modified) symbol -- e.g. Shift+1 comes out `Super+Control+
/// Shift+exclam`, not `Super+Control+Shift+1`, because `handle.modified_sym`
/// already applied Shift before this runs.
/// True for the keysyms that are themselves modifiers.
///
/// keyd sends a Tartarus chord as three separate presses -- Super down, Control
/// down, then the key -- and the first two arrive with the modifier state
/// already set. They pass the echo gate in `process_input_event` and would be
/// reported as `Super+Super_L` and `Super+Control+Control_L`. A modifier press
/// is not a chord: it can match no bind, so echoing it makes a listen-mode UI
/// announce two misses before every real chord.
/// Ctrl+Alt+Fn resolves (via xkb) to an XF86Switch_VT_n keysym. These are
/// contiguous, so the VT number is the offset + 1.
pub(crate) fn vt_for_keysym(sym: u32) -> Option<i32> {
    (KEY_XF86Switch_VT_1..=KEY_XF86Switch_VT_12).contains(&sym).then(|| (sym - KEY_XF86Switch_VT_1 + 1) as i32)
}

fn is_modifier_keysym(sym: u32) -> bool {
    // Shift_L (0xffe1) through Hyper_R (0xffee) is one contiguous block
    // covering shift/control/caps/meta/alt/super/hyper. The ISO level shifts
    // sit outside it.
    (KEY_Shift_L..=KEY_Hyper_R).contains(&sym)
        || sym == KEY_ISO_Level3_Shift
        || sym == KEY_ISO_Level5_Shift
}

fn format_chord(mods: &ModifiersState, keysym: Keysym) -> String {
    let mut chord = String::new();
    if mods.logo {
        chord.push_str("Super+");
    }
    if mods.ctrl {
        chord.push_str("Control+");
    }
    if mods.alt {
        chord.push_str("Alt+");
    }
    if mods.shift {
        chord.push_str("Shift+");
    }
    chord.push_str(&xkb::keysym_get_name(keysym));
    chord
}

impl RubixState {
    /// A libinput node appeared. Logs once per logical device, when its first
    /// node arrives; later nodes of the same device are debug-level.
    pub fn device_added(&mut self, info: crate::devices::NodeInfo) {
        let node = info.node.clone();
        let added = self.devices.add_node(info);
        let profile = self.devices.get(added.device).and_then(|d| {
            self.device_profiles.find(d.vendor, d.product, &d.name).map(|p| p.name.clone())
        });
        let Some(device) = self.devices.get_mut(added.device) else { return };
        device.profile = profile;
        if added.became_physical {
            self.pending_ipc_events.push(crate::ipc::IpcEvent::DeviceAdded { device: (&*device).into() });
        }
        if added.new_device {
            self.pending_ipc_events.push(crate::ipc::IpcEvent::DeviceAdded { device: (&*device).into() });
            tracing::info!(
                "input device #{} '{}' {:04x}:{:04x} profile={} (first node {})",
                device.id,
                device.name,
                device.vendor,
                device.product,
                device.profile.as_deref().unwrap_or("none"),
                node,
            );
        } else {
            tracing::debug!("input device #{} gained node {} (nodes={})", device.id, node, device.nodes.len());
        }
    }

    fn gesture_now(&self) -> u64 {
        self.gesture_epoch.elapsed().as_millis() as u64
    }

    fn queue_gesture_fires(&mut self, fires: Vec<crate::gesture::Fire>) {
        for fire in fires {
            let (binding, depth) = match (fire.peak, self.depth_tiers.get(&fire.key)) {
                (Some(peak), Some(tiers)) => match tiers.select(fire.gesture, peak) {
                    Some(hit) => hit,
                    None => continue,
                },
                _ => (fire.binding, 0),
            };
            if let Some(chain) = self.config.bindings.gesture_chain(binding).map(<[NavAction]>::to_vec) {
                if self.ipc_events_wanted {
                    let name = if depth > 0 { format!("{:?}@{depth}", fire.gesture) } else { format!("{:?}", fire.gesture) };
                    self.note_binding_fired(fire.key, name, chain.clone());
                }
                self.pending_gesture_fires.push(chain);
            }
        }
    }

    /// Queue the `binding_fired` event for IPC subscribers.
    fn note_binding_fired(&mut self, key: crate::gesture::KeyId, gesture: String, actions: Vec<NavAction>) {
        let key_name = crate::evdev_keys::key_name(key.code).map_or_else(|| key.code.to_string(), str::to_owned);
        let device = (key.device != 0).then_some(key.device);
        self.pending_ipc_events.push(crate::ipc::IpcEvent::BindingFired { device, key: key_name, gesture, actions });
    }

    /// Forget the cached actuation points and the engine's per-point state:
    /// the bindings in force are about to differ (layer change, config reload).
    pub(crate) fn reset_analog_points(&mut self) {
        self.analog.reset_points();
        self.analog_points.clear();
    }

    /// One depth sample (0..=100) for an analog key from the raw evdev node
    /// `node`: feed the threshold engine and run what it fires, through the
    /// same fallback-chain dispatch as every other binding.
    pub(crate) fn analog_sample(&mut self, node: &str, code: u16, depth: u8) {
        let device = self.devices.for_node(node).map(|d| d.id);
        let key = crate::gesture::KeyId { device: device.unwrap_or(0), code };
        self.gestures.note_depth(key, depth);
        self.learn_note_depth(key, depth);
        self.note_input_depth(device, code, depth);
        let mut fires = Vec::new();
        let mut held_points: Rc<[crate::analog::Point]> = Rc::from([]);
        if self.config.bindings.is_analog_key(code) && !self.learn_open() && !self.capture_suppresses(device, code) {
            let mods = self.seat.get_keyboard().map(|k| k.modifier_state()).unwrap_or_default();
            let vmask = self.gestures.active_mask();
            let also = self.gestures.also_active();
            let fresh = !self.analog_points.get(&key).is_some_and(|c| c.mods == mods && c.vmask == vmask && c.also == also);
            if fresh {
                let facts = crate::input_bindings::device_facts(&self.devices, device);
                let points = self.config.bindings.analog_points(facts.as_ref(), code, &mods, vmask, &also);
                self.analog.prune(key, &points);
                self.analog_points.insert(key, CachedPoints { mods, vmask, also, points: points.into() });
            }
            let points = Rc::clone(&self.analog_points[&key].points);
            self.analog.update_stable(key, depth, &points, &mut fires);
            held_points = points;
        } else {
            self.analog.update(key, depth, &[], &mut fires);
        }
        self.analog.hold_sample(key, depth, self.gesture_now(), &held_points);
        self.run_hold_fires();
        self.run_analog_fires(fires);
        self.rearm_gesture_timer();
    }

    fn run_analog_fires(&mut self, fires: Vec<crate::analog::AnalogFire>) {
        for fire in fires {
            let Some(chain) = self.config.bindings.analog_chain(fire.binding).map(<[NavAction]>::to_vec) else { continue };
            if self.ipc_events_wanted {
                self.note_binding_fired(fire.key, format!("{}@{}", fire.edge.name(), fire.depth), chain.clone());
            }
            self.dispatch_chain(&chain);
        }
    }

    /// Fire the `Hold@N` points whose dwell has completed. A fired hold owns
    /// its press: the key's digital gestures are cancelled for it.
    fn run_hold_fires(&mut self) {
        let now = self.gesture_now();
        let mut fires = Vec::new();
        for key in self.analog.hold_keys() {
            if let Some(cached) = self.analog_points.get(&key) {
                self.analog.hold_tick(key, now, &cached.points, &mut fires);
            }
        }
        for fire in &fires {
            self.gestures.cancel_press(fire.key);
        }
        self.run_analog_fires(fires);
    }

    /// The earliest moment a `Hold@N` dwell completes.
    fn hold_next_deadline(&self) -> Option<u64> {
        self.analog.hold_keys().into_iter().filter_map(|k| self.analog.hold_deadline(k, &self.analog_points.get(&k)?.points)).min()
    }

    /// Does the node the event came from carry an analog axis for this key?
    /// Per node: a sibling node with the same vendor:product but no ABS gets no
    /// samples, so its keys carry no depth.
    pub(crate) fn key_has_axis(&self, node: Option<&str>, code: u16) -> bool {
        node.and_then(|n| self.analog_open.get(n)).is_some_and(|o| o.has_key(code))
    }

    /// Run the gestures recognized so far, in order.
    fn run_gesture_fires(&mut self) {
        for chain in std::mem::take(&mut self.pending_gesture_fires) {
            self.dispatch_chain(&chain);
        }
    }

    /// Feed the gesture engine one key edge; true when the engine owns the key.
    /// A press first counts as other input for held gesture keys (so a held
    /// virtual modifier is active for this very key), then, if the key is itself
    /// a gesture key for this device, starts its own gesture.
    fn gesture_filter(&mut self, code: u16, pressed: bool, mods: &smithay::input::keyboard::ModifiersState) -> bool {
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let key = crate::gesture::KeyId { device: device.unwrap_or(0), code };
        if !pressed && self.analog.hold_release(key) {
            self.rearm_gesture_timer();
        }
        if self.gestures.is_idle() && (!pressed || !self.config.bindings.is_gesture_key(code)) {
            return false;
        }
        let now = self.gesture_now();
        let mut fires = Vec::new();
        let consumed = if pressed {
            self.gestures.other_input(now, Some(key), &mut fires);
            let facts = crate::input_bindings::device_facts(&self.devices, device);
            let also = self.gestures.also_active();
            let axis = self.key_has_axis(self.input_device.as_ref().map(|d| d.node.as_str()), code);
            let setup = self.config.bindings.key_setup(facts.as_ref(), code, mods, self.gestures.active_mask(), &also, axis);
            match setup {
                Some((cfg, tiers)) => {
                    if tiers.is_empty() {
                        self.depth_tiers.remove(&key);
                    } else {
                        self.depth_tiers.insert(key, tiers);
                    }
                    self.gestures.key_down(now, key, cfg, &mut fires);
                    true
                }
                None => false,
            }
        } else {
            self.gestures.key_up(now, key, &mut fires)
        };
        self.queue_gesture_fires(fires);
        self.rearm_gesture_timer();
        consumed
    }

    /// Pointer input arrived: held gesture keys become holds.
    fn gesture_other_input(&mut self) {
        if !self.typing.is_idle() {
            let mut out = Vec::new();
            self.typing.pointer_input(self.gesture_now(), &mut out);
            self.typing_actions.extend(out);
        }
        if self.gestures.is_idle() {
            self.run_typing_actions();
            return;
        }
        let mut fires = Vec::new();
        self.gestures.other_input(self.gesture_now(), None, &mut fires);
        // A held `also` modifier is real from the first pointer input on.
        for code in self.gestures.assert_also(None) {
            self.typing_actions.push(crate::typing::Action::Key { code, pressed: true });
        }
        self.queue_gesture_fires(fires);
        self.rearm_gesture_timer();
        self.run_typing_actions();
        self.run_gesture_fires();
    }

    /// Config reload: forget every in-flight gesture without firing it.
    pub(crate) fn gesture_reset(&mut self) {
        self.gestures.reset();
        self.depth_tiers.clear();
        self.scroll_accumulators = Default::default();
        self.pending_gesture_fires.clear();
        let mut out = Vec::new();
        self.typing.reset(&mut out);
        self.typing_actions.extend(out);
        self.flush_also_releases();
        self.rearm_gesture_timer();
        self.run_typing_actions();
    }

    /// Let go, at the seat, of real modifiers asserted for virtual ones that ended.
    fn flush_also_releases(&mut self) {
        for code in self.gestures.take_also_releases() {
            self.typing_actions.push(crate::typing::Action::Key { code, pressed: false });
        }
    }

    fn next_typing_token(&mut self) -> u64 {
        self.typing_token += 1;
        self.typing_token
    }

    /// Hold the key event being filtered, to be run through again with `token`.
    fn withhold_key(&mut self, token: u64) {
        if let Some(rk) = self.key_in_flight.clone() {
            self.typing_held.insert(token, rk);
        }
    }

    /// The typing stage: true when the engine took the key (withheld it or
    /// settled it by actions); false lets the event go on to the pipeline now.
    fn typing_filter(&mut self, code: u16, pressed: bool) -> bool {
        if !self.config.bindings.has_typing() && self.typing.is_idle() {
            return false;
        }
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let key = crate::gesture::KeyId { device: device.unwrap_or(0), code };
        let cfg = if pressed {
            let facts = crate::input_bindings::device_facts(&self.devices, device);
            self.config.bindings.typing_key(facts.as_ref(), code)
        } else {
            None
        };
        let token = self.next_typing_token();
        let mut out = Vec::new();
        let verdict = self.typing.key(self.gesture_now(), key, pressed, cfg, token, &mut out);
        self.typing_actions.extend(out);
        self.rearm_gesture_timer();
        if verdict == crate::typing::Verdict::Consume {
            self.withhold_key(token);
        }
        verdict == crate::typing::Verdict::Consume
    }

    /// A key goes down while a held virtual modifier carries an `also` real
    /// modifier: press that first, then run this key (withheld here) again.
    fn also_filter(&mut self, code: u16) -> bool {
        if self.gestures.is_idle() {
            return false;
        }
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let key = crate::gesture::KeyId { device: device.unwrap_or(0), code };
        let codes = self.gestures.assert_also(Some(key));
        if codes.is_empty() {
            return false;
        }
        let token = self.next_typing_token();
        self.withhold_key(token);
        self.typing_actions.extend(codes.into_iter().map(|code| crate::typing::Action::Key { code, pressed: true }));
        self.typing_actions.push(crate::typing::Action::Deliver(token));
        true
    }

    /// Run what the typing stage decided, in order. Replays never come back
    /// here, so one pass over the list is the whole job; a reload or layer
    /// change a replay causes appends to the list and is picked up by the loop.
    pub(crate) fn run_typing_actions(&mut self) {
        if self.typing_running {
            return;
        }
        self.typing_running = true;
        while !self.typing_actions.is_empty() {
            for action in std::mem::take(&mut self.typing_actions) {
                match action {
                    crate::typing::Action::Deliver(token) => self.replay_key(token),
                    crate::typing::Action::Key { code, pressed } => self.inject_key(code, pressed),
                    crate::typing::Action::Alt(alt, device) => self.run_typing_alt(&alt, device),
                }
            }
        }
        self.typing_running = false;
        if self.typing.is_idle() {
            self.typing_held.clear();
        }
    }

    /// A long press's alternate: a compositor binding for the chord wins, as it
    /// would for a typed chord; with none, the chord goes to the client.
    fn run_typing_alt(&mut self, alt: &crate::emit_key::EmitKey, device: u32) {
        match self.typing_alt_binding(alt, device) {
            Some(chain) => self.dispatch_chain(&chain),
            None => self.emit_parsed_key(alt),
        }
    }

    /// The chain the binding tables hold for `alt` right now, found the way
    /// `key_filter` finds one: held modifiers plus the chord's own, the keysym
    /// XKB gives that key under them, the same layers and device tables.
    fn typing_alt_binding(&mut self, alt: &crate::emit_key::EmitKey, device: u32) -> Option<Rc<[NavAction]>> {
        let keyboard = self.seat.get_keyboard()?;
        let mut mods = keyboard.modifier_state();
        for &m in &alt.mods {
            match m {
                125 => mods.logo = true,
                56 => mods.alt = true,
                29 => mods.ctrl = true,
                42 => mods.shift = true,
                _ => {}
            }
        }
        let sym = keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // Safety: the lock is held and the keymap outlives this call.
            let (keymap, live) = unsafe { (xkb.keymap(), xkb.state()) };
            let mut probe = xkb::State::new(keymap);
            probe.update_mask(
                live.serialize_mods(xkb::STATE_MODS_DEPRESSED),
                live.serialize_mods(xkb::STATE_MODS_LATCHED),
                live.serialize_mods(xkb::STATE_MODS_LOCKED),
                0,
                0,
                live.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
            );
            for &m in &alt.mods {
                probe.update_key(xkb::Keycode::new(m as u32 + 8), xkb::KeyDirection::Down);
            }
            probe.key_get_one_sym(xkb::Keycode::new(alt.code as u32 + 8)).raw()
        });
        let facts = crate::input_bindings::device_facts(&self.devices, Some(device));
        self.find_in_views(&mods, |m, v| self.config.bindings.find_keybind(&self.config.keybinds, facts.as_ref(), m, v, sym))
            .map(|kb| kb.chain.clone())
    }

    /// Run a withheld key event through the pipeline now.
    fn replay_key(&mut self, token: u64) {
        let Some(rk) = self.typing_held.remove(&token) else { return };
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        self.input_device = rk.device.clone();
        if rk.state == KeyState::Pressed {
            let device = rk.device.as_ref().and_then(|d| d.device).unwrap_or(0);
            let key = crate::gesture::KeyId { device, code: rk.code.raw().saturating_sub(8) as u16 };
            for code in self.gestures.assert_also(Some(key)) {
                self.inject_key(code, true);
            }
            // The press already updated XKB when it first arrived; take that
            // back so the pass below is the only one (modifier keys count presses).
            keyboard.input_intercept(self, rk.code, KeyState::Released, |_, _, _| ());
        }
        self.typing_replay = true;
        self.handle_key(rk.code, rk.state, rk.time);
        self.typing_replay = false;
    }

    /// Keep one calloop timer aimed at the engine's earliest double-tap deadline.
    fn rearm_gesture_timer(&mut self) {
        let want = [self.gestures.next_deadline(), self.typing.next_deadline(), self.hold_next_deadline()].into_iter().flatten().min();
        if self.gesture_timer.map(|(_, at)| at) == want {
            return;
        }
        if let Some((token, _)) = self.gesture_timer.take() {
            self.loop_handle.remove(token);
        }
        let Some(at) = want else { return };
        let delay = std::time::Duration::from_millis(at.saturating_sub(self.gesture_now()));
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(delay);
        if let Ok(token) = self.loop_handle.insert_source(timer, |_, _, data| {
            data.gesture_timer = None;
            let mut fires = Vec::new();
            data.gestures.tick(data.gesture_now(), &mut fires);
            data.queue_gesture_fires(fires);
            data.run_hold_fires();
            let mut out = Vec::new();
            data.typing.tick(data.gesture_now(), &mut out);
            data.typing_actions.extend(out);
            data.rearm_gesture_timer();
            data.run_typing_actions();
            data.run_gesture_fires();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            self.gesture_timer = Some((token, at));
        }
    }

    pub fn device_removed(&mut self, node: &str) {
        self.held_remaps.forget_source(node);
        if let Some(removed) = self.devices.remove_node(node) {
            if removed.device_gone {
                self.gestures.forget_device(removed.device);
                self.analog.forget_device(removed.device);
                self.analog_points.retain(|k, _| k.device != removed.device);
                self.pending_ipc_events.push(crate::ipc::IpcEvent::DeviceRemoved { id: removed.device });
                let mut out = Vec::new();
                self.typing.forget_device(self.gesture_now(), removed.device, &mut out);
                self.typing_actions.extend(out);
                self.flush_also_releases();
                self.rearm_gesture_timer();
                self.run_typing_actions();
                tracing::info!("input device #{} removed", removed.device);
            } else {
                tracing::debug!("input node {node} removed from device #{}", removed.device);
            }
        }
    }

    /// After a profile reload, point every logical device at its current profile.
    pub(crate) fn rematch_device_profiles(&mut self) {
        let ids: Vec<u32> = self.devices.all().iter().map(|d| d.id).collect();
        for id in ids {
            let profile = self.devices.get(id).and_then(|d| {
                self.device_profiles.find(d.vendor, d.product, &d.name).map(|p| p.name.clone())
            });
            if let Some(device) = self.devices.get_mut(id) {
                device.profile = profile;
            }
        }
    }

    pub(crate) fn tag_button_device(&mut self, node: String, code: u16, pressed: bool) {
        let device = self.devices.for_node_mut(&node).map(|d| {
            if pressed {
                d.seen_keys.insert(code);
            }
            d.id
        });
        self.input_device = Some(crate::devices::EventDevice { node, device });
    }

    /// Tag a scroll event's device, so per-device pointer bindings can match it.
    /// Not a key: nothing is recorded as seen.
    fn tag_axis_device(&mut self, node: String) {
        let device = self.devices.for_node_mut(&node).map(|d| d.id);
        self.input_device = Some(crate::devices::EventDevice { node, device });
    }

    /// Tag the event's device for later stages and return the key code to feed
    /// XKB: the remapped one on press, the one actually pressed on release.
    pub(crate) fn remap_key(&mut self, node: String, code: smithay::input::keyboard::Keycode, pressed: bool) -> smithay::input::keyboard::Keycode {
        // xkb keycodes are evdev codes offset by 8.
        let evdev = code.raw().saturating_sub(8) as u16;
        let remapping = !(self.config.remap.is_empty() && self.held_remaps.is_empty() && !self.config.bindings.layer_remap_active());
        let mut device_id = None;
        let mut target = code;
        match self.devices.for_node_mut(&node) {
            Some(d) => {
                if pressed {
                    d.seen_keys.insert(evdev);
                }
                device_id = Some(d.id);
                if remapping {
                    let ident = crate::remap::DeviceIdent { vendor: d.vendor, product: d.product, name: &d.name };
                    let (remap, bindings) = (&self.config.remap, &self.config.bindings);
                    let to = self.held_remaps.translate(&node, evdev, pressed, |c| bindings.resolve_remap(remap, Some(&ident), c));
                    target = smithay::input::keyboard::Keycode::new(to as u32 + 8);
                }
            }
            None if remapping => {
                let (remap, bindings) = (&self.config.remap, &self.config.bindings);
                let to = self.held_remaps.translate(&node, evdev, pressed, |c| bindings.resolve_remap(remap, None, c));
                target = smithay::input::keyboard::Keycode::new(to as u32 + 8);
            }
            None => {}
        }
        self.input_device = Some(crate::devices::EventDevice { node, device: device_id });
        target
    }

    /// The binding filter for one key edge, before fates: see `key_filter_tracked`.
    fn key_filter(&mut self, key_state: KeyState, mods: &ModifiersState, handle: smithay::input::keyboard::KeysymHandle<'_>) -> FilterResult<KeyAction> {
        let sym = handle.modified_sym().raw();
        if let Some(vt) = vt_for_keysym(sym) {
            return FilterResult::Intercept(KeyAction::SwitchVt(vt));
        }
        let pressed = key_state == KeyState::Pressed;
        let code = handle.raw_code().raw().saturating_sub(8) as u16;
        if let Some(node) = self.input_device.as_ref().map(|d| d.node.as_str()).filter(|n| self.key_has_axis(Some(n), code)) {
            let node = node.to_owned();
            self.analog_drain(&node);
        }
        // A window drag owns the keyboard: only Escape (which cancels it)
        // reaches the drag grab; no binding runs half-way through a drag.
        // Releases still take the normal path so no key sticks.
        if pressed && self.pointer_drag_active() {
            return if sym == KEY_Escape { FilterResult::Forward } else { FilterResult::Intercept(KeyAction::Consumed) };
        }
        // Typing keys decide tap or hold before anything else sees them; a key
        // they withheld comes back through here with `typing_replay` set.
        if !self.typing_replay && (self.typing_filter(code, pressed) || (pressed && self.also_filter(code))) {
            return FilterResult::Intercept(KeyAction::Consumed);
        }
        if self.gesture_filter(code, pressed, mods) {
            return FilterResult::Intercept(KeyAction::Consumed);
        }
        let device = self.input_device.as_ref().and_then(|d| d.device);
        let facts = crate::input_bindings::device_facts(&self.devices, device);
        let matched_kb = self.find_in_views(mods, |m, v| self.config.bindings.find_keybind(&self.config.keybinds, facts.as_ref(), m, v, sym));
        // An open bar menu owns plain keys; a chord closes it and runs normally.
        if self.menu_is_open() {
            // Ctrl+j/k/n/p/u edit the map's search instead of ending the grab.
            let map_edit = self.map_is_open()
                && mods.ctrl
                && !mods.alt
                && !mods.logo
                && matched_kb.is_none()
                && char::from_u32(sym).is_some_and(crate::bar_map::is_ctrl_map_char);
            let chord = !map_edit
                && (matched_kb.is_some()
                    || ((mods.logo || mods.ctrl || mods.alt) && !is_modifier_keysym(sym)));
            if key_state != KeyState::Pressed || !chord {
                return FilterResult::Forward;
            }
            // The map's own keybind toggles it from dispatch_nav instead.
            let toggles_map = self.map_is_open()
                && matched_kb.is_some_and(|kb| matches!(kb.action, NavAction::ToggleMap | NavAction::MapCycle | NavAction::MapCycleBack));
            if !toggles_map {
                self.bar_runtime.popup.grabs_stale = true;
            }
        }

        // SECURITY: chord-echo is IPC-visible to any process that can
        // open the socket (see `Request::SubscribeChords`), so it must
        // never carry ordinary typing. Gate on the *modifier self*,
        // not on whether a bind matched -- an unbound Super+X is still
        // a deliberate chord and safe to report; a bare letter or
        // Shift+letter is prose and must never reach this branch. Only
        // the press edge is echoed (release is swallowed by the
        // `key_state == Pressed` check below the filter), and the
        // string is only built once the gate passes, so ordinary typing
        // never allocates here.
        if key_state == KeyState::Pressed
            && (mods.logo || mods.ctrl || mods.alt)
            && !is_modifier_keysym(sym)
        {
            let chord = format_chord(mods, handle.modified_sym());
            self.pending_chords.push((chord, matched_kb.map(|kb| kb.action.clone())));
        }

        if key_state == KeyState::Pressed && matched_kb.is_some_and(|kb| matches!(kb.action, NavAction::MapCycle | NavAction::MapCycleBack)) {
            self.bar_runtime.popup.cycle_mods = Some(crate::bar_map::ModMask { ctrl: mods.ctrl, alt: mods.alt, logo: mods.logo, shift: mods.shift });
        }

        match matched_kb {
            Some(kb) => FilterResult::Intercept(KeyAction::Chain(kb.chain.clone())),
            None => FilterResult::Forward,
        }
    }

    /// `key_filter`, with each key's release following what its press did: a key
    /// the compositor kept stays kept, one the client saw is released to it,
    /// whatever layers or modifiers have changed since. The filter still runs on
    /// releases for the gesture engine's bookkeeping.
    fn key_filter_tracked(&mut self, key_state: KeyState, mods: &ModifiersState, handle: smithay::input::keyboard::KeysymHandle<'_>) -> FilterResult<KeyAction> {
        let device = self.input_device.as_ref().and_then(|d| d.device).unwrap_or(0);
        let fate_key = (device, handle.raw_code().raw().saturating_sub(8) as u16);
        let result = self.key_filter(key_state, mods, handle);
        let consumed = matches!(result, FilterResult::Intercept(_));
        if key_state == KeyState::Pressed {
            self.key_fates.press(fate_key, consumed);
            return result;
        }
        match (self.key_fates.release(fate_key, consumed), result) {
            (true, FilterResult::Intercept(action)) => FilterResult::Intercept(action),
            (true, _) => FilterResult::Intercept(KeyAction::Consumed),
            (false, _) => FilterResult::Forward,
        }
    }

    /// One key edge through the filter and its aftermath: the client, the
    /// gesture engine, bindings. Also how withheld keys are run again.
    fn handle_key(&mut self, key_code: smithay::input::keyboard::Keycode, key_state: KeyState, time: u32) {
        // Typing-stage replays come back through here too.
        if self.session_lock.is_locked() {
            self.locked_key(key_code, key_state, time);
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        // The filter intercepts our Super chords on BOTH press and release
        // (so the client never sees an orphaned edge) and returns the resolved
        // NavAction. Everything else forwards to the focused client unchanged.
        let action = self.seat.get_keyboard().expect("keyboard added to seat at startup").input::<KeyAction, _>(
            self,
            key_code,
            key_state,
            serial,
            time,
            |state, mods, handle| state.key_filter_tracked(key_state, mods, handle),
        );

        self.flush_also_releases();
        self.run_gesture_fires();

        if std::mem::take(&mut self.bar_runtime.popup.grabs_stale) {
            self.menu_close();
            self.menu_release_grabs();
        }
        self.run_map_commit();

        // Act on the press edge only; the release was swallowed above purely
        // to keep the client's key state consistent.
        if key_state == KeyState::Pressed {
            match action {
                Some(KeyAction::Chain(chain)) => self.dispatch_chain(&chain),
                // Backend-neutral hand-off: the udev input source picks this
                // up after the event and calls `session.change_vt`. winit has
                // no session, so it simply never reads the field.
                Some(KeyAction::SwitchVt(vt)) => self.pending_vt = Some(vt),
                Some(KeyAction::Consumed) | None => {}
            }
        }
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        // Single activity signal, computed once, feeding two independent
        // consumers below: phase-1's screen wake, and phase-2's idle timer /
        // ext-idle-notify (`notify_activity` bumps `last_activity`, pings
        // ext-idle-notify listeners, and re-arms the idle timeout -- see
        // state.rs). `InputEvent::DeviceAdded`/`DeviceRemoved` never reach
        // here -- the udev libinput source filters those out before calling
        // `process_input_event` (see src/udev.rs) specifically so a hotplug
        // counts as neither a wake nor idle-timer activity.
        let is_activity = matches!(
            &event,
            InputEvent::Keyboard { .. }
                | InputEvent::PointerMotion { .. }
                | InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis { .. }
        );

        if is_activity {
            self.notify_activity(crate::state::ActivitySource::Input);
        }

        // Keyboard/pointer-button *presses* that cause the wake are consumed
        // (returned early, never forwarded) so waking never types a character
        // into whatever had focus or clicks whatever was under the cursor.
        // Motion and axis events, and button/key releases, fall through to the
        // normal dispatch below unchanged.
        //
        // Phase 3 policy: wake turns ON EVERY output that is off, regardless
        // of which one (or why) -- `set_screen_power(true, None)` is "all
        // outputs", not just whichever one the cursor happens to be over. A
        // user must never end up unable to recover a dark panel from the
        // keyboard just because it was a client's `set_mode(Off)` that put
        // it there, not the idle timer.
        if self.any_output_off() && is_activity {
            self.set_screen_power(true, None);

            let consume_press = match &event {
                InputEvent::Keyboard { event, .. } => event.state() == KeyState::Pressed,
                InputEvent::PointerButton { event, .. } => event.state() == ButtonState::Pressed,
                _ => false,
            };
            if consume_press {
                return;
            }
        }

        if self.session_lock.is_locked() {
            self.locked_input_event(event);
            return;
        }

        // The learn overlay takes every device: buttons are keys to learn, motion and scrolling
        // go nowhere, and a release of something pressed before it opened is let through.
        if self.learn_open() {
            match &event {
                InputEvent::PointerButton { event, .. } => {
                    let node = smithay::backend::input::Device::id(&Event::device(event));
                    if self.learn_takes_button(node, event.button_code() as u16, event.state() == ButtonState::Pressed) {
                        return;
                    }
                }
                InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } | InputEvent::PointerAxis { .. } => return,
                _ => {}
            }
        }

        // Pointer input is "other input" for a held gesture key, so a virtual
        // modifier can qualify clicks and scrolls (batch 3's pointer bindings).
        // Plain motion is not; motion while a button is down is.
        match &event {
            InputEvent::PointerButton { event, .. } => {
                if event.state() == ButtonState::Pressed {
                    self.pointer_buttons_down += 1;
                    self.gesture_other_input();
                } else {
                    self.pointer_buttons_down = self.pointer_buttons_down.saturating_sub(1);
                }
            }
            InputEvent::PointerAxis { event, .. } => {
                let moved = [Axis::Horizontal, Axis::Vertical]
                    .into_iter()
                    .any(|a| event.amount(a).is_some_and(|v| v != 0.0) || event.amount_v120(a).is_some_and(|v| v != 0.0));
                if moved {
                    self.gesture_other_input();
                }
            }
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } if self.pointer_buttons_down > 0 => {
                self.gesture_other_input();
            }
            _ => {}
        }

        match event {
            InputEvent::Keyboard { event, .. } => {
                let time = Event::time_msec(&event);
                let key_state = event.state();
                let node = smithay::backend::input::Device::id(&Event::device(&event));
                let physical = event.key_code();
                let key_code = self.remap_key(node, physical, key_state == KeyState::Pressed);
                self.note_input_key(physical.raw().saturating_sub(8) as u16, key_state == KeyState::Pressed);
                if self.learn_open() && self.learn_takes_key(physical, key_code, key_state) {
                    return;
                }
                if self.capture_takes_key(physical, key_code, key_state) {
                    return;
                }
                self.key_in_flight = Some(ReplayKey { code: key_code, state: key_state, time, device: self.input_device.clone() });
                self.handle_key(key_code, key_state, time);
                self.key_in_flight = None;
                self.run_typing_actions();
            }
            // Relative motion (udev/libinput mice): mirrors the absolute arm
            // below, but the new location is accumulated from a delta instead
            // of read off the device directly. Multi-monitor: the proposed
            // position is accepted as-is when it lands inside some output's
            // geometry (crossing freely between adjacent heads); otherwise it
            // is clamped per-axis to the geometry of whichever output the
            // pointer is currently in, so the cursor stops at that head's
            // edge where there's no neighbour.
            //
            // Pointer constraints (lock/confine): when a client locks the pointer,
            // motion is still received but the pointer stays visually at the lock
            // position while the client gets raw relative deltas via relative_pointer.
            // When confined, motion is clamped to the confine region.
            InputEvent::PointerMotion { event, .. } => {
                let delta = event.delta();
                let pointer = self.seat.get_pointer().expect("pointer added to seat at startup");
                let serial = SERIAL_COUNTER.next_serial();
                let origin = self.pointer_location;

                // Constraints belong to the surface the pointer is *over*, not to
                // whatever holds keyboard focus, so they are evaluated against
                // `surface_under` -- which also hands back the surface's top-left
                // in global coords, needed to test the constraint region.
                let under = self.surface_under(origin);

                // Only an *active* constraint applies. Honouring an inactive one
                // pins the cursor while the client -- never having been sent
                // `locked`/`confined` -- still believes it is free, and nothing
                // ever releases it. That was the frozen-cursor bug.
                let mut locked = false;
                let mut confined = false;
                let mut confine_region: Option<RegionAttributes> = None;
                if let Some((surface, surface_loc)) = under.as_ref() {
                    with_pointer_constraint(surface, &pointer, |constraint| {
                        let Some(constraint) = constraint else { return };
                        if !constraint.is_active() {
                            return;
                        }
                        // A constraint carrying a region only binds while the
                        // pointer is actually inside that region.
                        let point = (origin - *surface_loc).to_i32_round();
                        if !constraint.region().is_none_or(|r| r.contains(point)) {
                            return;
                        }
                        match &*constraint {
                            PointerConstraint::Locked(_) => locked = true,
                            PointerConstraint::Confined(confine) => {
                                confined = true;
                                confine_region = confine.region().cloned();
                            }
                        }
                    });
                }

                // Relative motion goes out first and unconditionally: a locked
                // client (an FPS turning its camera) has nothing else to drive
                // from. Unaccelerated deltas are passed through as the protocol
                // intends rather than duplicating the accelerated ones.
                pointer.relative_motion(
                    self,
                    under.clone(),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel: event.delta_unaccel(),
                        utime: event.time(),
                    },
                );

                // Locked: the cursor does not move at all, and no absolute motion
                // is sent for the duration of the lock.
                if locked {
                    pointer.frame(self);
                    return;
                }

                let loc = self.clamp_to_outputs(origin + delta);
                let new_under = if loc == origin { under.clone() } else { self.surface_under(loc) };

                // Confined: reject outright any motion that would leave the
                // constraining surface or its region. The previous code clamped
                // to the whole output here, which confined nothing.
                if confined {
                    if let Some((surface, surface_loc)) = under.as_ref() {
                        if new_under.as_ref().map(|(s, _)| s) != Some(surface) {
                            pointer.frame(self);
                            return;
                        }
                        if let Some(region) = confine_region {
                            if !region.contains((loc - *surface_loc).to_i32_round()) {
                                pointer.frame(self);
                                return;
                            }
                        }
                    }
                }

                self.pointer_location = loc;
                self.nudge_pointer_move(origin, loc);

                pointer.motion(
                    self,
                    new_under.clone(),
                    &MotionEvent {
                        location: loc,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);

                self.focus_follows_pointer(loc);
                if !pointer.is_grabbed() {
                    self.bar_hover(loc);
                }

                // Moving into a constraint's region arms it: a client may create
                // the constraint while the pointer sits outside the region, and
                // `new_constraint` declines to activate in that case.
                if let Some((surface, surface_loc)) = new_under {
                    with_pointer_constraint(&surface, &pointer, |constraint| {
                        let Some(constraint) = constraint else { return };
                        if constraint.is_active() {
                            return;
                        }
                        let point = (loc - surface_loc).to_i32_round();
                        if constraint.region().is_none_or(|r| r.contains(point)) {
                            constraint.activate();
                        }
                    });
                }
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                // Absolute devices (touchscreens/tablets) report position
                // relative to a single mapped output; multi-monitor absolute
                // input is rare on this setup, so this stays minimal: prefer
                // the output under the current pointer location, falling
                // back to the first known output.
                let output = self
                    .output_at(self.pointer_location)
                    .or_else(|| self.space.outputs().next().cloned());
                let Some(output) = output else { return; };

                let Some(output_geo) = self.space.output_geometry(&output) else { return; };

                let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();
                // Keep the single source of truth in sync with the relative
                // path above -- the cursor renderer (src/cursor.rs) reads
                // `pointer_location` regardless of which input path moved it.
                let moved_from = self.pointer_location;
                self.pointer_location = pos;
                self.nudge_pointer_move(moved_from, pos);

                let serial = SERIAL_COUNTER.next_serial();

                let pointer = self.seat.get_pointer().expect("pointer added to seat at startup");

                let under = self.surface_under(pos);

                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);

                self.focus_follows_pointer(pos);
                if !pointer.is_grabbed() {
                    self.bar_hover(pos);
                }
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().expect("pointer added to seat at startup");
                let keyboard = self.seat.get_keyboard().expect("keyboard added to seat at startup");

                let serial = SERIAL_COUNTER.next_serial();

                let button = event.button_code();

                let button_state = event.state();
                let node = smithay::backend::input::Device::id(&Event::device(&event));
                self.tag_button_device(node, button as u16, button_state == ButtonState::Pressed);
                self.note_input_key(button as u16, button_state == ButtonState::Pressed);
                if self.capture_takes_button(button as u16, button_state == ButtonState::Pressed) {
                    return;
                }

                // Pointer bindings: a bound press (and its release) is the binding's,
                // never the client's. A drag's own release goes on to its grab below.
                if button_state == ButtonState::Released {
                    if self.pointer_release_consumed(button) {
                        return;
                    }
                } else if !pointer.is_grabbed() && self.pointer_press(button) {
                    return;
                }

                if !pointer.is_grabbed() {
                    let pos = pointer.current_location();
                    if self.bar_module_at(pos) {
                        if button_state == ButtonState::Pressed {
                            use crate::bar_modules::{ClickButton, ModuleEvent};
                            let which = match button {
                                0x110 => Some(ClickButton::Left),
                                0x111 => Some(ClickButton::Right),
                                0x112 => Some(ClickButton::Middle),
                                _ => None,
                            };
                            if let Some(which) = which {
                                self.bar_pointer_event(pos, |x, y| ModuleEvent::Click { button: which, x, y });
                            }
                        }
                        return;
                    }
                }

                if ButtonState::Pressed == button_state && !pointer.is_grabbed() {
                    if let Some(id) = self.window_id_at(pointer.current_location()) {
                        // Routed through focus_by_id rather than setting seat
                        // focus inline: clicking has to sync active_monitor and
                        // move the model cursor exactly the way every other
                        // focus route does, or clicking a window on the second
                        // head leaves nav chords driving the first.
                        self.focus_by_id(id);
                        // Keyboard focus moved; push a fresh snapshot so the bar
                        // tracks click-to-focus, not just nav chords.
                        self.ipc_dirty = true;
                    } else if self.surface_under(pointer.current_location()).is_none() {
                        // No toplevel *and* no layer surface under the pointer: a
                        // genuine empty-desktop click, so drop keyboard focus. A
                        // click that landed on a (non-keyboard) layer surface --
                        // e.g. a mako notification or the bar -- must NOT steal
                        // focus from the active window, so it's excluded here.
                        self.space.elements().for_each(|window| {
                            // A menu lives in `space` too, but it is not a
                            // focusable entity -- writing `_NET_WM_STATE_FOCUSED`
                            // to one is what dismisses it, so it never reaches
                            // `set_activated`.
                            if crate::state::is_unmanaged(window) {
                                return;
                            }
                            window.set_activated(false);
                            let Some(toplevel) = window.toplevel() else { return; };
                            toplevel.send_pending_configure();
                        });
                        keyboard.set_focus(self, Option::<KeyboardFocusTarget>::None, serial);
                        self.ipc_dirty = true;
                    }
                };

                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
                self.run_map_commit();
                self.run_pointer_drag_edits();

                if let Some((pos, button)) = self.bar_runtime.popup.press_pass.take() {
                    use crate::bar_modules::{ClickButton, ModuleEvent};
                    let which = match button {
                        0x110 => Some(ClickButton::Left),
                        0x111 => Some(ClickButton::Right),
                        0x112 => Some(ClickButton::Middle),
                        _ => None,
                    };
                    if let Some(which) = which {
                        self.bar_pointer_event(pos.into(), |x, y| ModuleEvent::Click { button: which, x, y });
                    }
                }
            }
            InputEvent::PointerAxis { event, .. } => {
                let source = event.source();
                let node = smithay::backend::input::Device::id(&Event::device(&event));
                self.tag_axis_device(node);
                if source == AxisSource::Wheel && self.capture_takes_scroll() {
                    return;
                }

                let mut horizontal_amount = event
                    .amount(Axis::Horizontal)
                    .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
                let mut vertical_amount = event
                    .amount(Axis::Vertical)
                    .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
                let mut horizontal_amount_discrete = event.amount_v120(Axis::Horizontal);
                let mut vertical_amount_discrete = event.amount_v120(Axis::Vertical);
                let readings = (
                    crate::pointer_input::AxisReading { v120: horizontal_amount_discrete, amount: event.amount(Axis::Horizontal) },
                    crate::pointer_input::AxisReading { v120: vertical_amount_discrete, amount: event.amount(Axis::Vertical) },
                );
                let mut finger_stop = (
                    source == AxisSource::Finger && event.amount(Axis::Horizontal) == Some(0.0),
                    source == AxisSource::Finger && event.amount(Axis::Vertical) == Some(0.0),
                );

                let pointer = self.seat.get_pointer().expect("pointer added to seat at startup");
                let pos = pointer.current_location();
                let on_bar = self.bar_module_at(pos);
                if self.menu_is_open() {
                    match self.menu_outside(pos) {
                        crate::bar_popup::MenuOutside::Inside => return,
                        crate::bar_popup::MenuOutside::Away => {
                            self.menu_close();
                            self.menu_release_grabs();
                            return;
                        }
                        crate::bar_popup::MenuOutside::Bar { same } => {
                            self.menu_close();
                            self.menu_release_grabs();
                            if same {
                                return;
                            }
                        }
                    }
                }
                // Pointer bindings: a bound direction is the binding's, never the
                // client's. Over a bar module only with a modifier held, so plain
                // scrolling there keeps its module behavior.
                if self.config.bindings.has_pointer() && !pointer.is_grabbed() && (!on_bar || self.pointer_modifier_held()) {
                    let (eat_h, eat_v) = self.pointer_scroll(source == AxisSource::Wheel, readings.0, readings.1);
                    if eat_h {
                        (horizontal_amount, horizontal_amount_discrete, finger_stop.0) = (0.0, None, false);
                    }
                    if eat_v {
                        (vertical_amount, vertical_amount_discrete, finger_stop.1) = (0.0, None, false);
                    }
                    if (eat_h || eat_v) && horizontal_amount == 0.0 && vertical_amount == 0.0 && !finger_stop.0 && !finger_stop.1 {
                        return;
                    }
                }
                if on_bar {
                    // One step is 15 units (a wheel notch, see the fallback above).
                    self.bar_scroll += vertical_amount;
                    while self.bar_scroll.abs() >= 15.0 {
                        let up = self.bar_scroll < 0.0;
                        self.bar_scroll -= if up { -15.0 } else { 15.0 };
                        self.bar_pointer_event(pos, |x, y| crate::bar_modules::ModuleEvent::Scroll { up, x, y });
                    }
                    return;
                }
                self.bar_scroll = 0.0;
                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(discrete) = horizontal_amount_discrete {
                        frame = frame.v120(Axis::Horizontal, discrete as i32);
                    }
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(discrete) = vertical_amount_discrete {
                        frame = frame.v120(Axis::Vertical, discrete as i32);
                    }
                }
                if finger_stop.0 {
                    frame = frame.stop(Axis::Horizontal);
                }
                if finger_stop.1 {
                    frame = frame.stop(Axis::Vertical);
                }
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }

    /// Hand a pointer event to the bar module under the global point `pos`.
    /// True when a module was there, so the event must not reach windows.
    pub(crate) fn bar_pointer_event(
        &mut self,
        pos: smithay::utils::Point<f64, smithay::utils::Logical>,
        make: impl FnOnce(f32, f32) -> crate::bar_modules::ModuleEvent,
    ) -> bool {
        use crate::bar_modules::ModuleAction;
        let Some(output) = self.output_at(pos) else { return false };
        let Some(geo) = self.space.output_geometry(&output) else { return false };
        let local = (pos.x - geo.loc.x as f64, pos.y - geo.loc.y as f64);
        let Some(action) = self.bar_runtime.dispatch(&output.name(), local, make) else { return false };
        match action {
            Some(ModuleAction::Spawn(command)) => self.spawn_command(&command),
            Some(ModuleAction::FocusCell { col, row }) => {
                if let Some(id) = output.user_data().get::<crate::state::MonitorId>().map(|m| m.0) {
                    self.focus_group_at(id, col, row);
                }
            }
            Some(ModuleAction::RotateColumns { right }) => {
                // The pointer is already where the user wants it.
                let action = if right { NavAction::RotateColumnsRight } else { NavAction::RotateColumnsLeft };
                self.dispatch_nav_with(action, PointerWarp::Stay);
            }
            Some(ModuleAction::OpenMenu { source, items, user }) => {
                self.open_bar_menu(&output.name(), (geo.loc.x as f64, geo.loc.y as f64), local, source, items, user);
            }
            Some(ModuleAction::OpenMap) => {
                if let Some((anchor, side)) = self.bar_runtime.module_anchor(&output.name(), local) {
                    self.open_map(&output.name(), (geo.loc.x as f64, geo.loc.y as f64), anchor, side);
                }
            }
            Some(ModuleAction::Tray(request)) => {
                self.tray_request(&output.name(), (geo.loc.x as f64, geo.loc.y as f64), local, request);
            }
            None => {}
        }
        self.dismiss_tooltip();
        self.nudge_render();
        true
    }

    /// Run a shell command detached: the keybind spawn path, also used by bar module clicks.
    pub(crate) fn spawn_command(&self, command: &str) {
        // Set DISPLAY explicitly from the live XWayland display number so
        // spawned X11 clients find the server regardless of when XWayland
        // became ready or what stale value the inherited env holds. None
        // until XWayland signals Ready -- native-Wayland clients don't
        // need it anyway (they use WAYLAND_DISPLAY).
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(command);
        if let Some(n) = self.xdisplay {
            cmd.env("DISPLAY", format!(":{n}"));
        }
        // Newly launched apps pick up the current wallpaper theme
        // this way; see `RubixState::theme_env`.
        cmd.envs(self.theme_env.iter().cloned());
        crate::detach_stdio(&mut cmd);
        match cmd.spawn() {
            Ok(mut child) => {
                // Nothing in the compositor handles SIGCHLD, so a child
                // left unreaped sits as a zombie for the life of the
                // session, holding a pid slot each time. Every keybind
                // spawn came through here unreaped: 428 zombies after a
                // fortnight's uptime, 308 of them pactl from the volume
                // binds and 32 rofi from the launcher. Same posture as
                // `spawn_detached_shell` -- reap on a throwaway thread,
                // so the compositor thread never waits on user commands.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => tracing::warn!("spawn failed for {command:?}: {e}"),
        }
    }

    /// Apply a navigation chord to the model, then re-tile. Step 1 proves the
    /// interception path only -- the model is still a single Group, so this just
    /// confirms the chord reached us (and never reached the client). Steps 2-3
    /// promote the model to a Monitor and wire scroll/rotate/move here.
    /// Run the first action of a binding's chain that applies. Most actions
    /// always do; `StackNext`/`StackPrev` do not on an unstacked group or at
    /// either end of a stack, which is what lets a binding fall through to
    /// directional focus.
    pub(crate) fn dispatch_chain(&mut self, chain: &[NavAction]) {
        self.dispatch_chain_with(chain, PointerWarp::Follow);
    }

    /// `dispatch_chain`, with the caller deciding whether mouse-follows-focus applies.
    pub(crate) fn dispatch_chain_with(&mut self, chain: &[NavAction], warp: PointerWarp) {
        if self.session_lock.is_locked() {
            return;
        }
        let applies = |action: &NavAction| match action {
            NavAction::StackNext => self.stack_neighbor(true).is_some(),
            NavAction::StackPrev => self.stack_neighbor(false).is_some(),
            NavAction::StackNextWrapping => self.stack_neighbor_wrapping(true).is_some(),
            NavAction::StackPrevWrapping => self.stack_neighbor_wrapping(false).is_some(),
            NavAction::DeviceControl { device, control, value } => self.device_controls.applies(device, control, value),
            _ => true,
        };
        if let Some(action) = crate::stack::first_applicable(chain, applies).cloned() {
            self.dispatch_nav_with(action, warp);
        }
    }

    /// Inject a key through the seat keyboard with a pass-everything filter, so
    /// it reaches the focused client (or the active grab) without re-entering
    /// the binding filter. Called from dispatch, never from inside a filter.
    fn emit_key(&mut self, text: &str) {
        match crate::emit_key::EmitKey::parse(text) {
            Ok(key) => self.emit_parsed_key(&key),
            Err(e) => tracing::warn!("{e}; ignoring"),
        }
    }

    fn emit_parsed_key(&mut self, key: &crate::emit_key::EmitKey) {
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let held = keyboard.modifier_state();
        let is_down = |code: u16| match code {
            29 => held.ctrl,
            42 => held.shift,
            56 => held.alt,
            125 => held.logo,
            _ => false,
        };
        for (code, pressed) in key.sequence(is_down) {
            self.inject_key(code, pressed);
        }
    }

    /// One key edge straight to the seat (client or active grab), bypassing
    /// the binding filter.
    fn inject_key(&mut self, code: u16, pressed: bool) {
        if self.session_lock.is_locked() {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let state = if pressed { KeyState::Pressed } else { KeyState::Released };
        let time = std::time::Duration::from(smithay::utils::Clock::<smithay::utils::Monotonic>::new().now()).as_millis() as u32;
        keyboard.input::<(), _>(
            self,
            smithay::input::keyboard::Keycode::new(code as u32 + 8),
            state,
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    pub(crate) fn dispatch_nav(&mut self, action: NavAction) {
        self.dispatch_nav_with(action, PointerWarp::Follow);
    }

    /// `dispatch_nav`, with the caller deciding whether mouse-follows-focus
    /// applies: a pointer-driven action leaves the pointer where it is.
    pub(crate) fn dispatch_nav_with(&mut self, action: NavAction, warp: PointerWarp) {
        // Bindings, gestures, analog points and IPC `action` all land here.
        // Quit stays available while locked: a locker uses it to hand the
        // seat to another session. It cannot unlock anything.
        if matches!(action, NavAction::Quit) {
            tracing::info!("quit requested; stopping event loop");
            self.loop_signal.stop();
            return;
        }
        if self.session_lock.is_locked() {
            return;
        }
        if matches!(action, NavAction::ToggleMap) {
            self.toggle_map();
            return;
        }
        if matches!(action, NavAction::ToggleLearn) {
            self.toggle_learn();
            return;
        }
        if matches!(action, NavAction::MapCycle | NavAction::MapCycleBack) {
            self.map_cycle(matches!(action, NavAction::MapCycleBack));
            return;
        }
        if let NavAction::EmitKey(text) = &action {
            self.emit_key(text);
            return;
        }
        if matches!(action, NavAction::NoOp) {
            return;
        }
        if let NavAction::DeviceControl { device, control, value } = &action {
            self.device_controls.run(device, control, value);
            return;
        }
        let layer_op = match &action {
            NavAction::ToggleLayer(name) => Some((crate::layers::LayerOp::Toggle, name)),
            NavAction::EnableLayer(name) => Some((crate::layers::LayerOp::Enable, name)),
            NavAction::DisableLayer(name) => Some((crate::layers::LayerOp::Disable, name)),
            _ => None,
        };
        if let Some((op, name)) = layer_op {
            self.layer_manual(op, name);
            return;
        }
        // Captured before dispatch so the tail can tell whether this action
        // actually moved focus -- a Spawn or an SDR-white nudge must not warp
        // the pointer just because dispatch_nav ran.
        let focus_before = self.focused_window_id();
        // Focus identity alone is not enough: a move action carries the focused
        // window to a new slot without ever changing which window is focused, so
        // the pointer has to follow the geometry too.
        let origin_before = focus_before.and_then(|id| self.settled_window_location(id));

        // Motion actions reposition the active column/group, so keyboard focus
        // should follow to whatever now sits in the active slot. Spawn does not
        // (its focus is a separate on-map concern).
        // RemoveWindow belongs here too: it evicts the focused window, so seat
        // focus is left pointing at a dead surface unless something moves it to
        // whatever the model now considers active in that slot.
        let refocus = matches!(
            action,
            NavAction::RotateColumnsLeft
                | NavAction::RotateColumnsRight
                | NavAction::RotateActiveGroupsLeft
                | NavAction::RotateActiveGroupsRight
                | NavAction::ScrollColumnUp
                | NavAction::ScrollColumnDown
                | NavAction::MoveActiveColumnLeft
                | NavAction::MoveActiveColumnRight
                | NavAction::NewGroup
                | NavAction::RemoveWindow
                | NavAction::FocusWindowUp
                | NavAction::FocusWindowDown
                | NavAction::FocusWindowLeft
                | NavAction::FocusWindowRight
                | NavAction::SwapGroupUp
                | NavAction::SwapGroupDown
                | NavAction::SwapGroupLeft
                | NavAction::SwapGroupRight
                | NavAction::FocusNextMonitor
                | NavAction::MoveWindowToNextMonitor
        );

        match action {
            NavAction::RotateColumnsLeft => {
                self.pending_transition = Some(Transition::Rotate { right: false });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.rotate_columns(-1); }
            },
            NavAction::RotateColumnsRight => {
                self.pending_transition = Some(Transition::Rotate { right: true });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.rotate_columns(1); }
            },
            NavAction::RotateActiveGroupsLeft => {
                self.pending_transition = Some(Transition::Rotate { right: false });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.rotate_active_groups(-1); }
            },
            NavAction::RotateActiveGroupsRight => {
                self.pending_transition = Some(Transition::Rotate { right: true });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.rotate_active_groups(1); }
            },
            NavAction::ScrollColumnUp => {
                self.pending_transition = Some(Transition::Scroll { down: false });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.scroll_active_column(-1); }
            },
            NavAction::ScrollColumnDown => {
                self.pending_transition = Some(Transition::Scroll { down: true });
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.scroll_active_column(1); }
            },
            NavAction::ToggleFocusFollowsMouse => {
                self.focus_follows_mouse = !self.focus_follows_mouse;
                tracing::info!("focus follows mouse: {}", self.focus_follows_mouse);
                // Takes effect on the next pointer motion rather than adopting
                // whatever happens to sit under a stationary cursor -- turning it
                // on should not itself move focus.
            }
            NavAction::ToggleMouseFollowsFocus => {
                self.mouse_follows_focus = !self.mouse_follows_focus;
                tracing::info!("mouse follows focus: {}", self.mouse_follows_focus);
                // Takes effect on the next focus change rather than warping
                // immediately -- turning it on should not itself move the pointer.
            }
            NavAction::MoveToNewColumnLeft => self.move_focused_window_to_new_column(true),
            NavAction::MoveToNewColumnRight => self.move_focused_window_to_new_column(false),
            NavAction::MoveToNewGroupUp => self.move_focused_window_to_new_group(false),
            NavAction::MoveToNewGroupDown => self.move_focused_window_to_new_group(true),
            NavAction::FocusNextMonitor => self.focus_monitor_by_offset(1),
            NavAction::MoveWindowToNextMonitor => self.move_focused_window_to_monitor(1),
            NavAction::SwapGroupUp => self.swap_active_group_by_direction(Direction::Up),
            NavAction::SwapGroupDown => self.swap_active_group_by_direction(Direction::Down),
            NavAction::SwapGroupLeft => self.swap_active_group_by_direction(Direction::Left),
            NavAction::SwapGroupRight => self.swap_active_group_by_direction(Direction::Right),
            NavAction::MoveActiveColumnLeft => {
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.move_active_column(-1); }
            },
            NavAction::MoveActiveColumnRight => {
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.move_active_column(1); }
            },
            NavAction::NewGroup => {
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.grow_active_column(); }
            },
            NavAction::Spawn(command) => self.spawn_command(&command),
            NavAction::Quit => {}
            NavAction::IncrementVisibleColumns => {
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.zoom_visible_columns(1); }
            },
            NavAction::DecrementVisibleColumns => {
                if let Some(monitor) = self.workspace.active_monitor_mut() { monitor.zoom_visible_columns(-1); }
            },
            NavAction::ToggleMaximize => self.toggle_maximize(),
            NavAction::ToggleStack => self.toggle_stack(),
            NavAction::StackNext => {
                if let Some(id) = self.stack_neighbor(true) {
                    self.focus_window_by_id(id);
                }
            }
            NavAction::StackPrev => {
                if let Some(id) = self.stack_neighbor(false) {
                    self.focus_window_by_id(id);
                }
            }
            NavAction::StackNextWrapping => {
                if let Some(id) = self.stack_neighbor_wrapping(true) {
                    self.focus_window_by_id(id);
                }
            }
            NavAction::StackPrevWrapping => {
                if let Some(id) = self.stack_neighbor_wrapping(false) {
                    self.focus_window_by_id(id);
                }
            }
            NavAction::FocusFullscreen => self.focus_next_fullscreen(),
            NavAction::ToggleFullscreen => {
                if let Some(id) = self.focused_window_id() {
                    self.toggle_window_fullscreen(id);
                }
            },
            NavAction::FlipSplitDirection => self.flip_focused_parent_split_direction(),
            NavAction::MoveFocusedWindowUp => self.move_focused_window_by_direction(Direction::Up),
            NavAction::MoveFocusedWindowDown => self.move_focused_window_by_direction(Direction::Down),
            NavAction::MoveFocusedWindowLeft => self.move_focused_window_by_direction(Direction::Left),
            NavAction::MoveFocusedWindowRight => self.move_focused_window_by_direction(Direction::Right),
            NavAction::FocusWindowUp => self.focus_window_by_direction(Direction::Up),
            NavAction::FocusWindowDown => self.focus_window_by_direction(Direction::Down),
            NavAction::FocusWindowLeft => self.focus_window_by_direction(Direction::Left),
            NavAction::FocusWindowRight => self.focus_window_by_direction(Direction::Right),
            NavAction::RemoveWindow => match self.focused_window_id() {
                Some(id) => {
                    // Ask nicely first -- send_close/close are requests, not
                    // guarantees, which is exactly why the eviction below is
                    // unconditional: a dead or unresponsive client must not be
                    // able to keep its frame on screen (window 74, the
                    // undismissable blank box left behind by the 2026-08-25
                    // XWayland crash, is what this exists to fix).
                    if let Some(window) = self.windows.get(&id) {
                        if let Some(toplevel) = window.toplevel() {
                            toplevel.send_close();
                        } else if let Some(x11) = window.x11_surface() {
                            let _ = x11.close();
                        }
                    }
                    self.remove_window_by_id(id);
                    tracing::info!("window {id} removed via RemoveWindow ({} tracked)", self.windows.len());
                }
                // Nothing focused means the cursor is parked on an empty group --
                // focus_active_window clears the seat there. So the same chord
                // prunes the empty slot, and the column with it when that was
                // the column's last group. The refocus tail below then re-seats
                // focus on whatever the cursor lands on.
                None => {
                    if let Some(monitor) = self.workspace.active_monitor_mut() {
                        if monitor.remove_active_group() {
                            tracing::info!("empty group removed via RemoveWindow");
                        }
                    }
                }
            },
            NavAction::IncreaseSdrWhite => {
                self.sdr_white_nits = (self.sdr_white_nits + SDR_WHITE_STEP).clamp(80.0, 300.0);
                // apply_layout below doesn't touch geometry for this action, so
                // the udev backend (which renders on demand) would otherwise
                // stay on the last-painted frame until something else dirties
                // the screen -- force one now, same as screencopy's nudge.
                self.nudge_render();
            },
            NavAction::DecreaseSdrWhite => {
                self.sdr_white_nits = (self.sdr_white_nits - SDR_WHITE_STEP).clamp(80.0, 300.0);
                self.nudge_render();
            },
            NavAction::ToggleHdr => {
                // toggle_hdr does its own render scheduling; don't also fall
                // through to apply_layout for geometry it doesn't need.
                self.toggle_hdr();
            },
            NavAction::RecoverGpu => {
                if let Some(udev) = self.udev_handle.clone() {
                    crate::udev::recover_gpu(&udev, self);
                }
            },
            NavAction::ToggleEffectsLock => {
                if let Some(id) = self.focused_window_id() {
                    self.toggle_window_effects_lock(id);
                }
            },
            // Drag actions act through a drag trigger's grab, never as a plain dispatch.
            NavAction::SwapWindow | NavAction::MoveWindow => {}
            NavAction::ToggleMap | NavAction::MapCycle | NavAction::MapCycleBack | NavAction::ToggleLearn => {}
            NavAction::ToggleLayer(_) | NavAction::EnableLayer(_) | NavAction::DisableLayer(_) => {}
            NavAction::EmitKey(_) | NavAction::NoOp | NavAction::DeviceControl { .. } => {}
        }
        self.apply_layout();
        if refocus {
            self.focus_active_window();
        }
        let focus_after = self.focused_window_id();
        let moved = focus_after != focus_before
            || focus_after.and_then(|id| self.settled_window_location(id)) != origin_before;
        if moved {
            self.warp_pointer_to_focused_window(warp);
        }
        self.ipc_dirty = true;
    }

    /// Focus a specific window by id: raise it, mark it the sole activated
    /// toplevel, and set seat keyboard focus to its surface. No-op if the id
    /// isn't tracked or has no surface yet. This is the generic primitive --
    /// `focus_active_window` wraps it with the model-derived active id, on-map
    /// handlers pass the freshly-created id, and directional-move chords will
    /// pass the destination id.
    pub(crate) fn focus_by_id(&mut self, id: u32) {
        self.focus_by_id_raising(id, true);
    }

    /// As `focus_by_id`, but leaves the stacking order alone.
    ///
    /// Focus and raise are independent: focus decides who gets keys, raise
    /// decides who paints on top. Click-to-focus and explicit activation raise
    /// because the user gestured at the window; hover must not, or sweeping the
    /// pointer across the screen reshuffles z-order with no gesture behind it.
    /// Matches sway, whose focus-follows-mouse likewise does not raise.
    pub(crate) fn focus_by_id_without_raising(&mut self, id: u32) {
        self.focus_by_id_raising(id, false);
    }

    fn focus_by_id_raising(&mut self, id: u32, raise: bool) {
        let Some(window) = self.windows.get(&id).cloned() else { return; };
        // Captured before focus moves: which fullscreen windows `apply_layout`
        // shows depends on what is focused, so focus changing that set
        // changes the layout even though the grid is untouched.
        let previous_focus = self.focused_window_id();
        let visible_fullscreen_before = self.visible_fullscreen_set(previous_focus);
        // X11 windows focus as their X11Surface so input focus is actually
        // driven (XSetInputFocus/WM_TAKE_FOCUS); wayland windows as wl_surface.
        let Some(target) = KeyboardFocusTarget::from_window(&window) else { return; };

        // The window's own head becomes the active one, so nav chords act on
        // what the user just selected rather than wherever the cursor was left.
        // A fullscreen window is outside the grid, so its monitor is the one
        // whose output it owns.
        if self.fullscreen_windows.contains(&id) {
            if let Some(owned) = self.fullscreen_output_for(id) {
                if let Some(monitor_id) = owned.user_data().get::<crate::state::MonitorId>().map(|m| m.0) {
                    self.set_active_monitor(monitor_id);
                }
                // Focusing it makes it the one that wins a shared output.
                self.place_fullscreen(id, owned.name());
            }
        } else if let Some(monitor_id) = self.workspace.get_monitor_id_by_window_id(id) {
            self.set_active_monitor(monitor_id);
        }

        // Reveal, THEN move the cursor. Order matters: the Swapped branch
        // relocates the group, and focus_window resolves coordinates through
        // locate, so running it second is what makes it read the post-swap
        // position. Fullscreen windows sit outside the grid, so both calls find
        // nothing and no-op -- focus still lands, which is how a hidden X11
        // fullscreen client gets restored.
        let revealed = self.workspace.active_monitor_mut().and_then(|monitor| {
            let kind = monitor.reveal_window(id);
            monitor.focus_window(id);
            kind
        });

        // Arm the transition BEFORE any apply_layout -- that call consumes
        // pending_transition via take(), so arming afterwards animates nothing.
        match revealed {
            Some(RevealKind::Scrolled { down }) => {
                self.pending_transition = Some(Transition::Scroll { down });
            }
            // Reaching an off-screen column spins the whole cube, so every
            // visible column slides -- the same motion the RotateColumns chords
            // produce, not a single group appearing in place.
            Some(RevealKind::Rotated { right }) => {
                self.pending_transition = Some(Transition::Rotate { right });
            }
            // A far jump traded two non-adjacent groups: the arriving one grows
            // in place while the displaced one shrinks away.
            Some(RevealKind::Swapped) => {
                self.pending_transition = Some(Transition::Reveal);
            }
            Some(RevealKind::AlreadyVisible) | None => {}
        }

        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat.get_keyboard().expect("keyboard added to seat at startup");
        if raise {
            self.space.raise_element(&window, true);
        }
        self.space.elements().for_each(|w| {
            if crate::state::is_unmanaged(w) {
                return;
            }
            w.set_activated(w == &window);
            let Some(toplevel) = w.toplevel() else { return; };
            toplevel.send_pending_configure();
        });
        // A Globally Active X11 client (WM_HINTS input=False plus WM_TAKE_FOCUS)
        // never has focus forced on it -- smithay only offers, and the client
        // takes focus by its own XSetInputFocus. A client that believes it is
        // iconified declines that offer, and hiding is exactly what Rubix just
        // did to it. So make the window viewable again BEFORE offering focus;
        // offering first is offering to a client that is certain to refuse, and
        // the refusal is silent.
        if self.iconified.remove(&id) {
            if let Some(WindowSurface::X11(x11)) = self.windows.get(&id).map(|w| w.underlying_surface()) {
                let _ = x11.set_hidden(false);
                let _ = x11.set_mapped(true);
            }
        }
        keyboard.set_focus(self, Some(target), serial);
        self.reconcile_focus_state();

        // Re-lay-out when the reveal restructured something, OR when focus
        // changed which fullscreen windows are shown.
        //
        // The reveal half: AlreadyVisible and None leave the grid byte-identical,
        // and an unconditional apply_layout here would take the snap path --
        // whose first act is settle_tweens() -- immediately after nav dispatch
        // armed and started an animation, killing every nav transition on the
        // focus_active_window that follows it.
        //
        // The fullscreen half: fullscreen windows are out of the grid, so the
        // reveal is always a no-op for them and the test above never fires. But
        // `apply_layout` decides their visibility from focus (per output), so
        // focus arriving at one is precisely when it may need a layout pass. Any
        // client that requested fullscreen before its first commit hits this: the
        // map path lays out first and focuses second, so the window is unfocused
        // at layout time, gets no rect, and never reaches the Space -- invisible
        // until some unrelated event happens to run a layout. Leaving one matters
        // for the mirror reason: its rect has to stop being emitted.
        //
        // Deliberately narrower than "anything is fullscreen". That version would
        // settle tweens on every focus change while a game sat unfocused in the
        // background, killing nav animation for the whole session.
        let crossed_fullscreen = self.fullscreen_windows.contains(&id)
            || previous_focus.is_some_and(|prev| self.fullscreen_windows.contains(&prev))
            || self.visible_fullscreen_set(Some(id)) != visible_fullscreen_before;
        if crossed_fullscreen
            || matches!(revealed, Some(RevealKind::Scrolled { .. }) | Some(RevealKind::Rotated { .. }) | Some(RevealKind::Swapped))
        {
            self.apply_layout();
        }
    }

    /// Move keyboard focus to the model's current active window, mirroring the
    /// pointer-click focus path. Derived fresh from the model each call --
    /// `active_window` walks active_column -> active_row -> first leaf, so it
    /// always tracks the latest nav. A `None` target (empty active band) clears
    /// focus; nav chords still work because the input filter intercepts them
    /// regardless of who holds focus.
    pub(crate) fn focus_active_window(&mut self) {
        match self.workspace.active_monitor().and_then(|m| m.active_window()) {
            Some(id) => self.focus_by_id(id),
            None => {
                let serial = SERIAL_COUNTER.next_serial();
                let keyboard = self.seat.get_keyboard().expect("keyboard added to seat at startup");
                self.space.elements().for_each(|w| {
                    if crate::state::is_unmanaged(w) {
                        return;
                    }
                    w.set_activated(false);
                    let Some(toplevel) = w.toplevel() else { return; };
                    toplevel.send_pending_configure();
                });
                keyboard.set_focus(self, Option::<KeyboardFocusTarget>::None, serial);
                // Focus went nowhere -- rotating onto an empty group takes this
                // branch, never `focus_by_id`, so this is the only place the
                // reconcile can happen for it.
                self.reconcile_focus_state();
            }
        }
    }
}

/// The actuation points resolved for one analog key, with the inputs they
/// were resolved under: a sample reuses them while those are unchanged.
pub(crate) struct CachedPoints {
    mods: smithay::input::keyboard::ModifiersState,
    vmask: u64,
    also: Vec<(u8, u16)>,
    points: Rc<[crate::analog::Point]>,
}

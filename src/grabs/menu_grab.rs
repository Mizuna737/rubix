use crate::bar_map::{is_ctrl_map_char, MapKey};
use crate::bar_popup::{MenuOutside, NavKey};
use crate::RubixState;
use smithay::{
    backend::input::{ButtonState, KeyState},
    input::{
        keyboard::{
            keysyms::{KEY_BackSpace, KEY_Delete, KEY_Down, KEY_Escape, KEY_KP_Enter, KEY_Left, KEY_Return, KEY_Right, KEY_Up},
            GrabStartData as KeyboardGrabStartData, KeyboardGrab, KeyboardInnerHandle, Keycode,
        },
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
            PointerInnerHandle, RelativeMotionEvent,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Serial},
};

/// Holds the pointer while a bar menu is open: no client sees it, motion
/// highlights menu rows, and every press is the menu's. A press outside closes
/// it: on a bar module it is replayed to that module, elsewhere it goes nowhere.
pub struct MenuPointerGrab {
    pub start_data: PointerGrabStartData<RubixState>,
}

impl PointerGrab<RubixState> for MenuPointerGrab {
    fn motion(
        &mut self,
        data: &mut RubixState,
        handle: &mut PointerInnerHandle<'_, RubixState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        data.menu_pointer_motion(event.location);
    }

    fn relative_motion(
        &mut self,
        data: &mut RubixState,
        handle: &mut PointerInnerHandle<'_, RubixState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }

    fn button(
        &mut self,
        data: &mut RubixState,
        handle: &mut PointerInnerHandle<'_, RubixState>,
        event: &ButtonEvent,
    ) {
        let pos = handle.current_location();
        if event.state != ButtonState::Pressed {
            if data.menu_pointer_release(pos, event.button) {
                if let Some(keyboard) = data.seat.get_keyboard() {
                    keyboard.unset_grab(data);
                }
                handle.unset_grab(self, data, event.serial, event.time, true);
            }
            return;
        }
        if let MenuOutside::Bar { same } = data.menu_outside(pos) {
            data.menu_close();
            if let Some(keyboard) = data.seat.get_keyboard() {
                keyboard.unset_grab(data);
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
            if !same {
                data.bar_runtime.popup.press_pass = Some(((pos.x, pos.y), event.button));
            }
            return;
        }
        if data.menu_pointer_press(pos, event.button) {
            if let Some(keyboard) = data.seat.get_keyboard() {
                keyboard.unset_grab(data);
            }
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(&mut self, _data: &mut RubixState, _handle: &mut PointerInnerHandle<'_, RubixState>, _details: AxisFrame) {}

    fn frame(&mut self, data: &mut RubixState, handle: &mut PointerInnerHandle<'_, RubixState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GestureSwipeBeginEvent) {}
    fn gesture_swipe_update(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GestureSwipeUpdateEvent) {}
    fn gesture_swipe_end(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GestureSwipeEndEvent) {}
    fn gesture_pinch_begin(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GesturePinchBeginEvent) {}
    fn gesture_pinch_update(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GesturePinchUpdateEvent) {}
    fn gesture_pinch_end(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GesturePinchEndEvent) {}
    fn gesture_hold_begin(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GestureHoldBeginEvent) {}
    fn gesture_hold_end(&mut self, _: &mut RubixState, _: &mut PointerInnerHandle<'_, RubixState>, _: &GestureHoldEndEvent) {}

    fn start_data(&self) -> &PointerGrabStartData<RubixState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RubixState) {
        data.menu_abort();
    }
}

/// Holds the keyboard while a bar menu is open: arrows, Enter and Escape drive
/// the menu and every other key is swallowed. Client focus is untouched, so
/// closing the menu leaves focus where it was.
pub struct MenuKeyboardGrab {
    pub start_data: KeyboardGrabStartData<RubixState>,
}

impl KeyboardGrab<RubixState> for MenuKeyboardGrab {
    #[allow(non_upper_case_globals)]
    fn input(
        &mut self,
        data: &mut RubixState,
        handle: &mut KeyboardInnerHandle<'_, RubixState>,
        keycode: Keycode,
        state: KeyState,
        modifiers: Option<smithay::input::keyboard::ModifiersState>,
        serial: Serial,
        time: u32,
    ) {
        if !data.menu_is_open() {
            handle.unset_grab(self, data, serial, false);
            return;
        }
        if let Some(m) = modifiers {
            if data.map_modifiers_changed(m.ctrl, m.alt, m.logo, m.shift) {
                if let Some(pointer) = data.seat.get_pointer() {
                    pointer.unset_grab(data, serial, time);
                }
                handle.unset_grab(self, data, serial, false);
                return;
            }
        }
        if state != KeyState::Pressed {
            return;
        }
        let sym = handle.keysym_handle(keycode).modified_sym();
        let nav = match sym.raw() {
            KEY_Up => Some(NavKey::Up),
            KEY_Down => Some(NavKey::Down),
            KEY_Left => Some(NavKey::Left),
            KEY_Right => Some(NavKey::Right),
            KEY_Return | KEY_KP_Enter => Some(NavKey::Enter),
            KEY_Escape => Some(NavKey::Escape),
            _ => None,
        };
        let ctrl_only = modifiers.is_some_and(|m| m.ctrl && !m.alt && !m.logo);
        let closed = match nav {
            Some(key) => data.menu_key(key),
            None if sym.raw() == KEY_BackSpace => data.menu_map_key(MapKey::Backspace),
            None if sym.raw() == KEY_Delete => data.menu_map_key(MapKey::Delete),
            None if ctrl_only => match sym.key_char().filter(|c| is_ctrl_map_char(*c)) {
                Some(c) => data.menu_map_key(MapKey::Ctrl(c)),
                None => return,
            },
            None => {
                let plain = modifiers.is_none_or(|m| !m.ctrl && !m.alt && !m.logo);
                match sym.key_char().filter(|c| plain && !c.is_control()) {
                    Some(c) => data.menu_char(c),
                    None => return,
                }
            }
        };
        if closed {
            if let Some(pointer) = data.seat.get_pointer() {
                pointer.unset_grab(data, serial, time);
            }
            handle.unset_grab(self, data, serial, false);
        }
    }

    fn set_focus(
        &mut self,
        data: &mut RubixState,
        handle: &mut KeyboardInnerHandle<'_, RubixState>,
        focus: Option<<RubixState as smithay::input::SeatHandler>::KeyboardFocus>,
        serial: Serial,
    ) {
        handle.set_focus(data, focus, serial);
    }

    fn start_data(&self) -> &KeyboardGrabStartData<RubixState> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut RubixState) {}
}

//! Pointer bindings: scroll, click and drag triggers in the same tables as
//! keybinds. The pure parts only -- trigger parsing, matching and scroll
//! accumulation; `pointer_input.rs` wires them into the input path.
//!
//! Syntax: `"[mods+]<Trigger>"`, mods real (`Super`, `Alt`, `Ctrl`, `Shift`) or
//! declared virtual modifiers, and the trigger one of
//!   ScrollUp ScrollDown ScrollLeft ScrollRight
//!   LeftClick RightClick MiddleClick SideClick ExtraClick   (Middle, Side, Extra work bare)
//!   LeftDrag RightDrag MiddleDrag SideDrag ExtraDrag
//!   a raw evdev button name (`btn_forward`, `btn_task`) for a click
//! Bare `Left` and `Right` stay the arrow keys, so those two clicks always
//! carry the `Click` suffix.

use smithay::input::keyboard::ModifiersState;

use crate::evdev_keys::key_code;
use crate::input::NavAction;
use crate::input_bindings::VirtualMods;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerTrigger {
    Scroll(ScrollDirection),
    /// Fires on press; the matching release is consumed too.
    Click(u16),
    /// Starts a compositor drag grab on press.
    Drag(u16),
}

#[derive(Clone, Debug)]
pub struct PointerBinding {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub vmods: u64,
    pub trigger: PointerTrigger,
    pub chain: Vec<NavAction>,
    /// For the cheat sheet and learn UI in a later batch.
    #[allow(dead_code)]
    pub description: Option<String>,
}

impl PointerBinding {
    pub fn matches(&self, trigger: PointerTrigger, mods: &ModifiersState, vmask: u64) -> bool {
        self.trigger == trigger
            && self.logo == mods.logo
            && self.alt == mods.alt
            && self.ctrl == mods.ctrl
            && self.shift == mods.shift
            && self.vmods == vmask
    }
}

/// A parsed pointer trigger, before its actions are attached.
#[derive(Debug, PartialEq, Eq)]
pub struct ParsedPointer {
    pub logo: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub vmods: u64,
    pub trigger: PointerTrigger,
}

fn named_button(name: &str) -> Option<u16> {
    match name {
        "left" => Some(BTN_LEFT),
        "right" => Some(BTN_RIGHT),
        "middle" => Some(BTN_MIDDLE),
        "side" => Some(BTN_SIDE),
        "extra" => Some(BTN_EXTRA),
        _ => None,
    }
}

/// The trigger a final chord token names, if it names a pointer one. Lowercased.
fn trigger_token(token: &str) -> Option<PointerTrigger> {
    use ScrollDirection::*;
    match token {
        "scrollup" => return Some(PointerTrigger::Scroll(Up)),
        "scrolldown" => return Some(PointerTrigger::Scroll(Down)),
        "scrollleft" => return Some(PointerTrigger::Scroll(Left)),
        "scrollright" => return Some(PointerTrigger::Scroll(Right)),
        "middle" | "side" | "extra" => return named_button(token).map(PointerTrigger::Click),
        _ => {}
    }
    if let Some(button) = token.strip_suffix("click").and_then(named_button) {
        return Some(PointerTrigger::Click(button));
    }
    if let Some(button) = token.strip_suffix("drag").and_then(named_button) {
        return Some(PointerTrigger::Drag(button));
    }
    // Raw button names; keys (`f17`) are not pointer triggers.
    key_code(token).filter(|c| (0x100..0x160).contains(c) && token.starts_with("btn_")).map(PointerTrigger::Click)
}

/// Parse a chord whose last token is a pointer trigger. `None` when it is not
/// one (a plain keybind); `Some(Err)` when it is but is malformed.
pub fn parse_pointer_trigger(text: &str, vmods: &VirtualMods) -> Option<Result<ParsedPointer, String>> {
    let tokens: Vec<&str> = text.split('+').map(str::trim).collect();
    let trigger = trigger_token(&tokens.last()?.to_ascii_lowercase())?;
    let mut parsed = ParsedPointer { logo: false, alt: false, ctrl: false, shift: false, vmods: 0, trigger };
    for token in &tokens[..tokens.len() - 1] {
        match crate::emit_key::RealMod::parse(token) {
            Some(crate::emit_key::RealMod::Logo) => parsed.logo = true,
            Some(crate::emit_key::RealMod::Alt) => parsed.alt = true,
            Some(crate::emit_key::RealMod::Ctrl) => parsed.ctrl = true,
            Some(crate::emit_key::RealMod::Shift) => parsed.shift = true,
            None => match vmods.bit(token) {
                Some(bit) => parsed.vmods |= 1u64 << bit,
                None => return Some(Err(format!("unknown modifier '{token}' in '{text}'"))),
            },
        }
    }
    Some(Ok(parsed))
}

/// The drag actions a drag trigger accepts.
pub fn is_drag_action(action: &NavAction) -> bool {
    matches!(action, NavAction::SwapWindow | NavAction::MoveWindow)
}

/// One axis of scroll input, reduced to whole actions.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollAccumulator {
    rest: f64,
}

impl ScrollAccumulator {
    /// Add `amount` and return how many whole `unit`s have built up, signed
    /// like `amount`. The remainder is kept; a change of direction drops it, so
    /// reversing the wheel never owes the old direction a notch.
    pub fn feed(&mut self, amount: f64, unit: f64) -> i32 {
        if unit.is_nan() || unit <= 0.0 || amount == 0.0 || !amount.is_finite() {
            return 0;
        }
        if self.rest != 0.0 && (self.rest < 0.0) != (amount < 0.0) {
            self.rest = 0.0;
        }
        self.rest += amount;
        let whole = (self.rest / unit).trunc();
        self.rest -= whole * unit;
        whole as i32
    }

    pub fn reset(&mut self) {
        self.rest = 0.0;
    }
}

/// How one axis event measures: wheels report v120 steps (120 per notch);
/// finger and continuous sources report distance, so a notch is `distance`
/// of it. A wheel from an old libinput has only the 15-per-notch amount.
pub fn scroll_measure(v120: Option<f64>, amount: Option<f64>, wheel: bool, distance: f64) -> (f64, f64) {
    match (v120, amount) {
        (Some(v), _) => (v, 120.0),
        (None, Some(a)) if wheel => (a * 8.0, 120.0),
        (None, Some(a)) => (a, distance),
        (None, None) => (0.0, distance),
    }
}

#[cfg(test)]
#[path = "pointer_bindings_tests.rs"]
mod tests;

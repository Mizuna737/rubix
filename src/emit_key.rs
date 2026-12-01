//! `{ EmitKey = "Control+x" }`: a key (with modifiers) sent to the focused
//! client as if typed. This module is the pure part: parsing the text and
//! laying out the press/release sequence. Injection lives in `input.rs`.

use crate::evdev_keys::key_code;

const LEFT_CTRL: u16 = 29;
const LEFT_SHIFT: u16 = 42;
const LEFT_ALT: u16 = 56;
const LEFT_META: u16 = 125;

/// The left modifier key a `Super`/`Alt`/`Ctrl`/`Shift` token stands for.
pub fn modifier_code(token: &str) -> Option<u16> {
    match token.to_ascii_lowercase().as_str() {
        "super" | "logo" | "mod4" | "meta" => Some(LEFT_META),
        "alt" | "mod1" => Some(LEFT_ALT),
        "ctrl" | "control" => Some(LEFT_CTRL),
        "shift" => Some(LEFT_SHIFT),
        _ => None,
    }
}

/// One parsed `EmitKey` value: modifier key codes, then the key itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmitKey {
    pub mods: Vec<u16>,
    pub code: u16,
}

impl EmitKey {
    /// `"grave"`, `"Control+x"`, `"Super+Shift+f1"`: modifiers (Super, Alt,
    /// Ctrl/Control, Shift) then one evdev key name, as in `[remap]`.
    pub fn parse(text: &str) -> Result<EmitKey, String> {
        let mut mods = Vec::new();
        let mut code = None;
        for token in text.split('+').map(str::trim) {
            match modifier_code(token) {
                Some(m) => {
                    if !mods.contains(&m) {
                        mods.push(m);
                    }
                }
                None => {
                    let Some(c) = key_code(token) else {
                        return Err(format!("EmitKey '{text}': unknown key '{token}'"));
                    };
                    if code.replace(c).is_some() {
                        return Err(format!("EmitKey '{text}' names more than one key"));
                    }
                }
            }
        }
        let code = code.ok_or_else(|| format!("EmitKey '{text}' names no key"))?;
        Ok(EmitKey { mods, code })
    }

    /// Key edges to inject, `(evdev code, pressed)`, in order. A modifier in
    /// `already_down` is neither pressed nor released here, so a physically held
    /// Shift is not let go by the injected key.
    pub fn sequence(&self, already_down: impl Fn(u16) -> bool) -> Vec<(u16, bool)> {
        let ours: Vec<u16> = self.mods.iter().copied().filter(|&m| !already_down(m)).collect();
        let mut out: Vec<(u16, bool)> = ours.iter().map(|&m| (m, true)).collect();
        out.push((self.code, true));
        out.push((self.code, false));
        out.extend(ours.iter().rev().map(|&m| (m, false)));
        out
    }
}

#[cfg(test)]
#[path = "emit_key_tests.rs"]
mod tests;

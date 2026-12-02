//! Per-key gesture recognition: tap, long tap, double tap, and hold as a
//! virtual modifier. Pure logic -- events and timestamps in, decisions out --
//! so it runs without a compositor. `input.rs` feeds it and executes what it
//! decides.
//!
//! The engine never sees bindings, only a [`KeyCfg`] snapshot taken when a key
//! goes down: which gestures that key is bound to (as opaque ids handed back
//! in [`Fire`]), whether it is a virtual modifier, and its thresholds. A key
//! only waits for what it is bound to: a tap fires on release unless the key
//! also has a double-tap binding, in which case it waits out the window.
//!
//! Time is milliseconds on any monotonic clock the caller picks. Every entry
//! point first expires elapsed deadlines, so a late timer never reorders
//! anything. Long tap needs no timer: it is decided at release.

use std::collections::{HashMap, HashSet};

pub type Ms = u64;

/// A physical key: the logical device it came from (0 when unidentified) and
/// its evdev code after remapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyId {
    pub device: u32,
    pub code: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    Tap,
    LongTap,
    DoubleTap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyCfg {
    /// Bit index of the virtual modifier this key acts as while held.
    pub modifier: Option<u8>,
    /// Real modifier key (evdev code) asserted at the seat while the virtual
    /// modifier is held and other input arrives (`[modifiers] "5" = { name =
    /// "M5", also = "Super" }`).
    pub also: Option<u16>,
    pub tap: Option<u32>,
    pub long_tap: Option<u32>,
    pub double_tap: Option<u32>,
    pub long_tap_ms: Ms,
    pub double_tap_ms: Ms,
    /// The key has an analog axis: its presses carry a peak depth.
    pub axis: bool,
}

/// A recognized gesture; `binding` is the id the key's [`KeyCfg`] carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fire {
    pub key: KeyId,
    pub gesture: Gesture,
    pub binding: u32,
    /// Deepest analog depth of the press(es) that made the gesture (the
    /// shallower of the two taps for a double tap); None for a key without an axis.
    pub peak: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Down, nothing else has happened yet.
    Pending,
    /// Other input arrived: the key is its virtual modifier until released.
    Modifier,
    /// Other input arrived and the key has no modifier role: it does nothing.
    Spent,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    key: KeyId,
    cfg: KeyCfg,
    deadline: Ms,
    peak: u8,
}

#[derive(Debug)]
struct Held {
    key: KeyId,
    down_at: Ms,
    cfg: KeyCfg,
    phase: Phase,
    /// Deepest analog depth since this press began (see `note_depth`).
    peak: u8,
    /// A tap of this same key still inside its double-tap window when this
    /// press began. Resolved to a double tap, or flushed as a plain tap.
    first_tap: Option<Pending>,
    /// `cfg.also` has been pressed at the seat and is owed a release.
    also_down: bool,
}

#[derive(Default)]
pub struct GestureEngine {
    held: Vec<Held>,
    /// Latest analog depth per key. A press starts its peak from here, so a
    /// sample that arrived just before the key event still counts.
    depth: HashMap<KeyId, u8>,
    pending: Vec<Pending>,
    /// Keys whose press the engine consumed, so their release is consumed too
    /// whatever the config says by then. Survives `reset`.
    consumed: HashSet<KeyId>,
    /// Real modifiers asserted for a virtual one that has since let go, waiting
    /// for the caller to release them at the seat.
    also_released: Vec<u16>,
}

fn fire_tap(p: &Pending, out: &mut Vec<Fire>) {
    if let Some(binding) = p.cfg.tap {
        out.push(Fire { key: p.key, gesture: Gesture::Tap, binding, peak: p.cfg.axis.then_some(p.peak) });
    }
}

impl GestureEngine {
    /// One analog depth sample (0..=100) for a key. Raises the peak of the
    /// key's press in flight; samples after its release change nothing.
    pub fn note_depth(&mut self, key: KeyId, depth: u8) {
        self.depth.insert(key, depth);
        for h in self.held.iter_mut().filter(|h| h.key == key) {
            h.peak = h.peak.max(depth);
        }
    }

    /// Nothing tracked at all: lets the caller skip the engine on plain typing.
    pub fn is_idle(&self) -> bool {
        self.held.is_empty() && self.pending.is_empty() && self.consumed.is_empty()
    }

    /// Bit mask of the virtual modifiers currently held.
    pub fn active_mask(&self) -> u64 {
        self.held
            .iter()
            .filter(|h| h.phase == Phase::Modifier)
            .filter_map(|h| h.cfg.modifier)
            .fold(0, |mask, bit| mask | 1u64 << bit)
    }

    /// `active_mask` plus keys still down with a modifier role that no other input has promoted yet.
    pub fn held_mask(&self) -> u64 {
        self.held.iter().filter_map(|h| h.cfg.modifier).fold(0, |mask, bit| mask | 1u64 << bit)
    }

    /// Real modifiers to press now for held virtual modifiers with an `also`,
    /// other than `except`'s own. The caller presses them before the input that
    /// triggered this, and later gets them back from `take_also_releases`.
    pub fn assert_also(&mut self, except: Option<KeyId>) -> Vec<u16> {
        let mut codes = Vec::new();
        for h in self.held.iter_mut().filter(|h| Some(h.key) != except && !h.also_down) {
            if let Some(code) = h.cfg.also.filter(|_| h.cfg.modifier.is_some()) {
                h.also_down = true;
                codes.push(code);
            }
        }
        codes
    }

    /// (virtual modifier bit, real modifier code) of the asserted `also`s.
    pub fn also_active(&self) -> Vec<(u8, u16)> {
        self.held.iter().filter(|h| h.also_down).filter_map(|h| Some((h.cfg.modifier?, h.cfg.also?))).collect()
    }

    /// Real modifiers whose virtual modifier let go since the last call.
    pub fn take_also_releases(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.also_released)
    }

    fn release_also(&mut self, held: &Held) {
        if let (true, Some(code)) = (held.also_down, held.cfg.also) {
            self.also_released.push(code);
        }
    }

    /// The earliest moment `tick` has something to do.
    pub fn next_deadline(&self) -> Option<Ms> {
        self.pending
            .iter()
            .map(|p| p.deadline)
            .chain(self.held.iter().filter_map(|h| h.first_tap.map(|p| p.deadline)))
            .min()
    }

    pub fn tick(&mut self, now: Ms, out: &mut Vec<Fire>) {
        self.expire(now, out);
    }

    fn expire(&mut self, now: Ms, out: &mut Vec<Fire>) {
        let mut due: Vec<Pending> = Vec::new();
        self.pending.retain(|p| {
            if p.deadline <= now {
                due.push(*p);
                false
            } else {
                true
            }
        });
        for h in &mut self.held {
            if h.first_tap.is_some_and(|p| p.deadline <= now) {
                due.extend(h.first_tap.take());
            }
        }
        due.sort_by_key(|p| (p.deadline, p.key.device, p.key.code));
        for p in &due {
            fire_tap(p, out);
        }
    }

    pub fn key_down(&mut self, now: Ms, key: KeyId, cfg: KeyCfg, out: &mut Vec<Fire>) {
        self.expire(now, out);
        self.consumed.insert(key);
        if self.held.iter().any(|h| h.key == key) {
            return;
        }
        let first_tap = self.pending.iter().position(|p| p.key == key).map(|i| self.pending.remove(i));
        let cfg = first_tap.map_or(cfg, |p| p.cfg);
        let peak = self.depth.get(&key).copied().unwrap_or(0);
        self.held.push(Held { key, down_at: now, cfg, phase: Phase::Pending, peak, first_tap, also_down: false });
    }

    /// Input other than `except`'s own press arrived (another key, a click, a
    /// scroll, a drag). Every undecided held key becomes a hold, and taps
    /// waiting out a double-tap window are settled as plain taps first, so
    /// their action lands before whatever the input does.
    pub fn other_input(&mut self, now: Ms, except: Option<KeyId>, out: &mut Vec<Fire>) {
        self.expire(now, out);
        let mut flushed = Vec::new();
        self.pending.retain(|p| {
            if Some(p.key) == except {
                true
            } else {
                flushed.push(*p);
                false
            }
        });
        for h in &mut self.held {
            if Some(h.key) == except || h.phase != Phase::Pending {
                continue;
            }
            flushed.extend(h.first_tap.take());
            h.phase = if h.cfg.modifier.is_some() { Phase::Modifier } else { Phase::Spent };
        }
        flushed.sort_by_key(|p| (p.deadline, p.key.device, p.key.code));
        for p in &flushed {
            fire_tap(p, out);
        }
    }

    /// Returns true when the release belongs to a press the engine consumed.
    pub fn key_up(&mut self, now: Ms, key: KeyId, out: &mut Vec<Fire>) -> bool {
        self.expire(now, out);
        let consumed = self.consumed.remove(&key);
        let Some(i) = self.held.iter().position(|h| h.key == key) else { return consumed };
        let held = self.held.remove(i);
        self.release_also(&held);
        if held.phase != Phase::Pending {
            return consumed;
        }
        let cfg = held.cfg;
        let long = now.saturating_sub(held.down_at) >= cfg.long_tap_ms;
        let peak = cfg.axis.then_some(held.peak);
        if long {
            if let Some(first) = &held.first_tap {
                fire_tap(first, out);
            }
            if let Some(binding) = cfg.long_tap {
                out.push(Fire { key, gesture: Gesture::LongTap, binding, peak });
                return consumed;
            }
        }
        // A press held past the threshold with no LongTap bound counts as a tap.
        match held.first_tap.filter(|_| !long) {
            Some(first) => {
                if let Some(binding) = first.cfg.double_tap {
                    let peak = peak.map(|p| p.min(first.peak));
                    out.push(Fire { key, gesture: Gesture::DoubleTap, binding, peak });
                }
            }
            None if cfg.double_tap.is_some() => {
                self.pending.push(Pending { key, cfg, deadline: now + cfg.double_tap_ms, peak: held.peak });
            }
            None => {
                if let Some(binding) = cfg.tap {
                    out.push(Fire { key, gesture: Gesture::Tap, binding, peak });
                }
            }
        }
        consumed
    }

    /// An analog `Hold@N` fired for this press: it is the press's action, so
    /// the release fires no Tap, LongTap or DoubleTap. The key keeps its
    /// virtual-modifier role if it has one, and a tap of it that was waiting
    /// out a double-tap window settles as a plain tap at its deadline.
    pub fn cancel_press(&mut self, key: KeyId) {
        let Some(h) = self.held.iter_mut().find(|h| h.key == key) else { return };
        self.pending.extend(h.first_tap.take());
        if h.phase == Phase::Pending {
            h.phase = if h.cfg.modifier.is_some() { Phase::Modifier } else { Phase::Spent };
        }
    }

    /// Drop all in-flight gesture state without firing anything: held virtual
    /// modifiers let go, taps waiting on a window are forgotten. Used on config
    /// reload, where the snapshots in flight describe bindings that are gone.
    /// Keys already consumed stay consumed until released.
    pub fn reset(&mut self) {
        for held in std::mem::take(&mut self.held) {
            self.release_also(&held);
        }
        self.pending.clear();
    }

    pub fn forget_device(&mut self, device: u32) {
        for held in std::mem::take(&mut self.held) {
            if held.key.device == device {
                self.release_also(&held);
            } else {
                self.held.push(held);
            }
        }
        self.pending.retain(|p| p.key.device != device);
        self.consumed.retain(|k| k.device != device);
        self.depth.retain(|k, _| k.device != device);
    }
}

#[cfg(test)]
#[path = "gesture_tests.rs"]
mod tests;

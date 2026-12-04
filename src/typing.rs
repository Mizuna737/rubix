//! Typing-grade tap/hold: keys that must reach the client promptly (home-row
//! mods, letters with a long-press alternate) without the per-key delay or the
//! lost key repeat the gesture engine would impose. Pure logic -- events and
//! timestamps in, decisions out -- like `gesture.rs`; `input.rs` feeds it and
//! executes what it decides.
//!
//! A typing key is one of two kinds:
//!
//! * [`TypingKind::HoldTap`]: tap types the key, hold presses another key (a
//!   modifier) for as long as the physical key is down. Resolution follows
//!   QMK's "permissive hold" with a tapping term: hold when another key is
//!   pressed *and released* while this one is down, or when it is held past the
//!   term; tap when it is released first, or when another key is merely pressed
//!   and this one is released before that one (a quick roll: A down, B down,
//!   A up, B up types `ab`, in order).
//! * [`TypingKind::Long`]: tap types the key, a press held past the term sends
//!   an alternate chord instead (`x` long = Ctrl+x). A second key going down
//!   settles it as a tap at once, so rolls type in order.
//!
//! Typing streak (QMK's "flow tap", keyd's `overloadi` idle time): a typing
//! key pressed within `streak_ms` of the previous key press is a plain tap
//! immediately. The press goes out at once, so fast typing is never delayed and
//! a held key autorepeats (the client repeats from the held press; the
//! compositor forwards a real press now and the real release later).
//!
//! The one case that cannot repeat is a typing key pressed after a pause and
//! still undecided: its press is withheld until the decision, so a tap of it is
//! delivered as press-then-release at release time. That is the price of being
//! able to tell a tap from a hold; the streak bypass covers fast typing, and
//! holding past the term makes the key a modifier or alternate, never a repeat.
//!
//! While one key is undecided, every later key event is buffered in order and
//! handed back (as [`Action::Deliver`]) once the decision is made, so a hold's
//! modifier always lands before the keys it modifies.
//!
//! Key identity is [`KeyId`] (device + remapped evdev code), time is
//! milliseconds on any monotonic clock the caller picks.

use std::collections::{HashMap, VecDeque};

use crate::emit_key::EmitKey;
use crate::gesture::{KeyId, Ms};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypingKind {
    /// Held: press this evdev key (a modifier) until the physical key is up.
    HoldTap { hold: u16 },
    /// Held past the term: send this chord once.
    Long { alt: EmitKey },
}

/// One typing key's behavior, thresholds resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypingCfg {
    pub kind: TypingKind,
    /// How long the key may stay undecided before it counts as held.
    pub term_ms: Ms,
    /// A press this soon after the previous key press is a tap, undelayed.
    pub streak_ms: Ms,
    /// Permissive hold only counts once the key has been down this long.
    pub dwell_ms: Ms,
}

/// A typing key as configured: kind plus per-key threshold overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypingSpec {
    pub kind: TypingKind,
    /// Overrides the kind's default term (`tapping_term_ms` / `long_ms`).
    pub term_ms: Option<Ms>,
    pub streak_ms: Option<Ms>,
    pub dwell_ms: Option<Ms>,
}

/// `[typing]` defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypingTiming {
    pub tapping_term_ms: Ms,
    pub long_ms: Ms,
    pub streak_ms: Ms,
    pub dwell_ms: Ms,
}

pub const DEFAULT_TAPPING_TERM_MS: Ms = 150;
pub const DEFAULT_LONG_MS: Ms = 200;
pub const DEFAULT_STREAK_MS: Ms = 100;
pub const DEFAULT_DWELL_MS: Ms = 0;

impl Default for TypingTiming {
    fn default() -> Self {
        TypingTiming { tapping_term_ms: DEFAULT_TAPPING_TERM_MS, long_ms: DEFAULT_LONG_MS, streak_ms: DEFAULT_STREAK_MS, dwell_ms: DEFAULT_DWELL_MS }
    }
}

impl TypingTiming {
    pub fn cfg(&self, spec: &TypingSpec) -> TypingCfg {
        let default_term = match spec.kind {
            TypingKind::HoldTap { .. } => self.tapping_term_ms,
            TypingKind::Long { .. } => self.long_ms,
        };
        TypingCfg {
            kind: spec.kind.clone(),
            term_ms: spec.term_ms.unwrap_or(default_term),
            streak_ms: spec.streak_ms.unwrap_or(self.streak_ms),
            dwell_ms: spec.dwell_ms.unwrap_or(self.dwell_ms),
        }
    }
}

/// What the caller must do, in order, after an engine call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Run a buffered key event (its token) through the normal key pipeline now.
    Deliver(u64),
    /// Press or release a real key straight at the seat (a hold's modifier).
    Key { code: u16, pressed: bool },
    /// Type a chord once (a long press's alternate), from the key on this device.
    Alt(EmitKey, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not the engine's business right now: let the event through the normal
    /// pipeline immediately.
    Pass,
    /// The engine took the event; anything for the pipeline comes as `Action`s.
    Consume,
}

#[derive(Clone, Debug)]
struct Ev {
    key: KeyId,
    pressed: bool,
    token: u64,
    at: Ms,
    /// Typing config for a press of a typing key (looked up on arrival).
    cfg: Option<TypingCfg>,
    /// Time since the previous key press, when this event arrived.
    gap: Option<Ms>,
}

#[derive(Debug)]
struct Undecided {
    ev: Ev,
    cfg: TypingCfg,
}

/// What a decided, still-down typing key does when it is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// Released: let go of this held modifier key.
    Hold(u16),
    /// Its alternate (or a reset) already ran: the release is swallowed.
    Spent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resolution {
    Plain,
    Hold,
    Alt,
}

enum Outcome {
    Deliver,
    Eaten,
    Undecided,
}

#[derive(Default)]
pub struct TypingEngine {
    undecided: Option<Undecided>,
    /// Events after the undecided key's press, oldest first.
    queue: VecDeque<Ev>,
    fates: HashMap<KeyId, Fate>,
    last_press: Option<Ms>,
}

impl TypingEngine {
    /// Nothing buffered, undecided or owed a release.
    pub fn is_idle(&self) -> bool {
        self.undecided.is_none() && self.queue.is_empty() && self.fates.is_empty()
    }

    pub fn next_deadline(&self) -> Option<Ms> {
        self.undecided.as_ref().map(|u| u.ev.at + u.cfg.term_ms)
    }

    pub fn tick(&mut self, now: Ms, out: &mut Vec<Action>) {
        self.advance(now, out);
    }

    /// One key edge. `cfg` is the typing config when this is a press of a
    /// typing key; `token` identifies the event for [`Action::Deliver`].
    pub fn key(&mut self, now: Ms, key: KeyId, pressed: bool, cfg: Option<TypingCfg>, token: u64, out: &mut Vec<Action>) -> Verdict {
        self.advance(now, out);
        let gap = self.last_press.map(|p| now.saturating_sub(p));
        if pressed {
            self.last_press = Some(now);
        }
        let ev = Ev { key, pressed, token, at: now, cfg, gap };
        let blocked = self.undecided.is_some();
        let owed = !pressed && self.queue.iter().any(|q| q.pressed && q.key == key);
        if blocked && (owed || self.undecided.as_ref().is_some_and(|u| u.ev.key == key) || pressed) {
            self.queue.push_back(ev);
            self.advance(now, out);
            return Verdict::Consume;
        }
        match self.process(ev, out) {
            Outcome::Deliver => Verdict::Pass,
            Outcome::Eaten | Outcome::Undecided => Verdict::Consume,
        }
    }

    /// A click, scroll or drag arrived: a held-or-tapped question becomes held.
    pub fn pointer_input(&mut self, now: Ms, out: &mut Vec<Action>) {
        self.advance(now, out);
        if let Some(u) = &self.undecided {
            let res = match u.cfg.kind {
                TypingKind::HoldTap { .. } => Resolution::Hold,
                TypingKind::Long { .. } => Resolution::Plain,
            };
            self.resolve(res, out);
            self.advance(now, out);
        }
    }

    /// Settle everything without waiting: the undecided key and the buffer
    /// become plain taps, held modifiers are let go (their physical release is
    /// then swallowed). For config reloads and layer changes.
    pub fn reset(&mut self, out: &mut Vec<Action>) {
        loop {
            if self.undecided.is_some() {
                self.resolve(Resolution::Plain, out);
            } else if let Some(ev) = self.queue.pop_front() {
                if let Outcome::Deliver = self.process(ev.clone(), out) {
                    out.push(Action::Deliver(ev.token));
                }
            } else {
                break;
            }
        }
        let mut held: Vec<(KeyId, u16)> =
            self.fates.iter().filter_map(|(k, f)| if let Fate::Hold(c) = f { Some((*k, *c)) } else { None }).collect();
        held.sort_by_key(|(k, _)| (k.device, k.code));
        for (key, code) in held {
            out.push(Action::Key { code, pressed: false });
            self.fates.insert(key, Fate::Spent);
        }
    }

    pub fn forget_device(&mut self, now: Ms, device: u32, out: &mut Vec<Action>) {
        let mut gone: Vec<(KeyId, Fate)> = self.fates.iter().filter(|(k, _)| k.device == device).map(|(k, f)| (*k, *f)).collect();
        gone.sort_by_key(|(k, _)| k.code);
        for (key, fate) in gone {
            if let Fate::Hold(code) = fate {
                out.push(Action::Key { code, pressed: false });
            }
            self.fates.remove(&key);
        }
        if self.undecided.as_ref().is_some_and(|u| u.ev.key.device == device) {
            self.undecided = None;
        }
        self.queue.retain(|e| e.key.device != device);
        self.advance(now, out);
    }

    fn process(&mut self, ev: Ev, out: &mut Vec<Action>) -> Outcome {
        if ev.pressed {
            let Some(cfg) = ev.cfg.clone() else { return Outcome::Deliver };
            if ev.gap.is_some_and(|g| g < cfg.streak_ms) {
                return Outcome::Deliver;
            }
            self.undecided = Some(Undecided { ev, cfg });
            return Outcome::Undecided;
        }
        match self.fates.remove(&ev.key) {
            Some(Fate::Hold(code)) => {
                out.push(Action::Key { code, pressed: false });
                Outcome::Eaten
            }
            Some(Fate::Spent) => Outcome::Eaten,
            None => Outcome::Deliver,
        }
    }

    fn advance(&mut self, now: Ms, out: &mut Vec<Action>) {
        loop {
            if self.undecided.is_none() {
                let Some(ev) = self.queue.pop_front() else { return };
                if let Outcome::Deliver = self.process(ev.clone(), out) {
                    out.push(Action::Deliver(ev.token));
                }
                continue;
            }
            let Some(res) = self.check(now) else { return };
            self.resolve(res, out);
        }
    }

    /// Whether the undecided key can be settled by what is buffered or by time.
    fn check(&self, now: Ms) -> Option<Resolution> {
        let u = self.undecided.as_ref()?;
        let deadline = u.ev.at + u.cfg.term_ms;
        for (i, e) in self.queue.iter().enumerate() {
            let settled = if !e.pressed && e.key == u.ev.key {
                Some(Resolution::Plain)
            } else {
                match u.cfg.kind {
                    TypingKind::HoldTap { .. } if !e.pressed
                        && e.at.saturating_sub(u.ev.at) >= u.cfg.dwell_ms
                        && self.queue.iter().take(i).any(|p| p.pressed && p.key == e.key) =>
                    {
                        Some(Resolution::Hold)
                    }
                    TypingKind::Long { .. } if e.pressed => Some(Resolution::Plain),
                    _ => None,
                }
            };
            if let Some(res) = settled {
                if e.at < deadline {
                    return Some(res);
                }
                break;
            }
        }
        if now < deadline {
            return None;
        }
        Some(match u.cfg.kind {
            TypingKind::HoldTap { .. } => Resolution::Hold,
            TypingKind::Long { .. } => Resolution::Alt,
        })
    }

    fn resolve(&mut self, res: Resolution, out: &mut Vec<Action>) {
        let Some(u) = self.undecided.take() else { return };
        match (res, u.cfg.kind) {
            (Resolution::Hold, TypingKind::HoldTap { hold }) => {
                out.push(Action::Key { code: hold, pressed: true });
                self.fates.insert(u.ev.key, Fate::Hold(hold));
            }
            (Resolution::Alt, TypingKind::Long { alt }) => {
                out.push(Action::Alt(alt, u.ev.key.device));
                self.fates.insert(u.ev.key, Fate::Spent);
            }
            _ => out.push(Action::Deliver(u.ev.token)),
        }
    }
}

#[cfg(test)]
#[path = "typing_tests.rs"]
mod tests;

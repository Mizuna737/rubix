//! The bar's draw list and the tween engine that animates between draw lists.
//!
//! Pure data and pure functions: no renderer, no compositor state. A module
//! describes only its current state as a `BarScene`; `SceneTween` diffs each
//! new scene against the last one and animates the difference. This is the
//! surface v2 Lua will build, so it stays plain data.
//!
//! Colors are display sRGB, non-premultiplied, the same space the cap's fill
//! uses. The renderer converts to the destination's space (src/bar.rs).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::hdr_shaders::SDR_WHITE_NITS;

/// Stable within one module. A module reuses a key for the same logical item
/// from scene to scene; that is what lets the diff tween instead of replace.
pub(crate) type ItemKey = u64;

pub(crate) type Rgba = [f32; 4];

/// `c` with its alpha scaled by `a`.
pub(crate) fn with_alpha(mut c: Rgba, a: f32) -> Rgba {
    c[3] *= a;
    c
}

/// `rgb` at full opacity.
pub(crate) fn opaque(rgb: [f32; 3]) -> Rgba {
    [rgb[0], rgb[1], rgb[2], 1.0]
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Curve {
    /// Reachable through `AnimHint` once modules (and v2 Lua) set hints.
    #[allow(dead_code)]
    Linear,
    /// Cubic ease-out, the curve window tweens use.
    EaseOut,
}

impl Curve {
    fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Curve::Linear => t,
            Curve::EaseOut => 1.0 - (1.0 - t).powi(3),
        }
    }
}

/// Unset fields take the global `[animation]` duration and `EaseOut`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AnimHint {
    pub duration: Option<Duration>,
    pub curve: Option<Curve>,
    /// Where a (re)started tween begins instead of the item's current rect,
    /// so a wrapping cell can enter from beyond the far edge.
    pub from_rect: Option<LocalRect>,
    /// Alpha a (re)started tween begins at; a new key defaults to 0.
    pub from_alpha: Option<f32>,
    /// Alpha the item settles at; 0 makes a ghost that slides out and vanishes.
    pub to_alpha: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LocalRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl LocalRect {
    pub(crate) fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    fn lerp(self, to: Self, e: f32) -> Self {
        let l = |a: f32, b: f32| a + (b - a) * e;
        Self { x: l(self.x, to.x), y: l(self.y, to.y), w: l(self.w, to.w), h: l(self.h, to.h) }
    }

    pub(crate) fn within(&self, bounds: &LocalRect) -> bool {
        self.x >= bounds.x - 0.01
            && self.y >= bounds.y - 0.01
            && self.x + self.w <= bounds.x + bounds.w + 0.01
            && self.y + self.h <= bounds.y + bounds.h + 0.01
    }

    pub(crate) fn clamped_to(&self, bounds: &LocalRect) -> Option<LocalRect> {
        let x0 = self.x.max(bounds.x);
        let y0 = self.y.max(bounds.y);
        let x1 = (self.x + self.w).min(bounds.x + bounds.w);
        let y1 = (self.y + self.h).min(bounds.y + bounds.h);
        (x1 > x0 && y1 > y0).then(|| LocalRect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

/// A font handle resolved through `text.rs`. `None` family is the system
/// monospace face.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FontStyle {
    pub family: Option<String>,
    pub size: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ItemKind {
    /// `radii` are top-left, top-right, bottom-right, bottom-left. `nits`, when
    /// set, is the peak channel's luminance on an HDR output; SDR outputs and
    /// `None` use the color as given.
    Shape { radii: [f32; 4], color: Rgba, nits: Option<f32> },
    /// A soft-edged rect: coverage falls off over `softness` px on each side
    /// of the rect's edge, so it lights up to `softness` px outside `rect`.
    /// Drawn and tweened already; the first user is phase 3's edge signals.
    /// `taper` > 0 turns the rect into a lens: full thickness at the center of
    /// its long axis, shrinking smoothly to nothing at both ends.
    Glow { radii: [f32; 4], color: Rgba, softness: f32, taper: f32, nits: Option<f32> },
    /// A hollow rounded rect: only the ring `width` px thick inside `rect`.
    Outline { radii: [f32; 4], color: Rgba, width: f32, nits: Option<f32> },
    Text { text: String, font: FontStyle, color: Rgba },
    /// A round-capped stroke `width` px thick. `from` and `to` are relative to the item's rect
    /// origin and the rect is the stroke's bounding box grown by half the width; build it with
    /// `ItemKind::line`.
    Line { from: (f32, f32), to: (f32, f32), width: f32, color: Rgba, nits: Option<f32> },
    /// A `bar_icons::register` key plus the edge, in logical px, to rasterize it at (times the
    /// output scale). Drawn at the item's rect.
    Icon { image: u64, size: f32 },
}

impl ItemKind {
    /// A stroke from `a` to `b` in module-local coordinates, with the rect it needs. `None` for a
    /// non-finite point or a width that is not positive, so a degenerate rect draws nothing.
    pub(crate) fn line(a: (f32, f32), b: (f32, f32), width: f32, color: Rgba, nits: Option<f32>) -> Option<(LocalRect, ItemKind)> {
        if ![a.0, a.1, b.0, b.1, width].iter().all(|v| v.is_finite()) || width <= 0.0 {
            return None;
        }
        let half = width / 2.0;
        let (x0, y0) = (a.0.min(b.0) - half, a.1.min(b.1) - half);
        let rect = LocalRect::new(x0, y0, (a.0 - b.0).abs() + width, (a.1 - b.1).abs() + width);
        let kind = ItemKind::Line { from: (a.0 - x0, a.1 - y0), to: (b.0 - x0, b.1 - y0), width, color, nits };
        Some((rect, kind))
    }

    /// Whether one kind can morph into the other. Text with a different string
    /// and different variants crossfade instead.
    fn morphs_into(&self, other: &ItemKind) -> bool {
        match (self, other) {
            (ItemKind::Shape { .. }, ItemKind::Shape { .. })
            | (ItemKind::Glow { .. }, ItemKind::Glow { .. })
            | (ItemKind::Outline { .. }, ItemKind::Outline { .. })
            | (ItemKind::Line { .. }, ItemKind::Line { .. }) => true,
            (ItemKind::Text { text: a, font: fa, .. }, ItemKind::Text { text: b, font: fb, .. }) => {
                a == b && fa == fb
            }
            (ItemKind::Icon { image: a, .. }, ItemKind::Icon { image: b, .. }) => a == b,
            _ => false,
        }
    }

    fn lerp(&self, to: &ItemKind, e: f32, white: f32) -> ItemKind {
        let color = |a: Rgba, b: Rgba| [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * e);
        let radii = |a: [f32; 4], b: [f32; 4]| [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * e);
        // `None` stands for the bar's white when the other end has a luminance.
        let nits = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (None, None) => None,
            _ => {
                let (a, b) = (a.unwrap_or(white), b.unwrap_or(white));
                Some(a + (b - a) * e)
            }
        };
        match (self, to) {
            (
                ItemKind::Shape { radii: ra, color: ca, nits: na },
                ItemKind::Shape { radii: rb, color: cb, nits: nb },
            ) => ItemKind::Shape { radii: radii(*ra, *rb), color: color(*ca, *cb), nits: nits(*na, *nb) },
            (
                ItemKind::Glow { radii: ra, color: ca, softness: sa, taper: ta, nits: na },
                ItemKind::Glow { radii: rb, color: cb, softness: sb, taper: tb, nits: nb },
            ) => ItemKind::Glow {
                radii: radii(*ra, *rb),
                color: color(*ca, *cb),
                softness: sa + (sb - sa) * e,
                taper: ta + (tb - ta) * e,
                nits: nits(*na, *nb),
            },
            (
                ItemKind::Outline { radii: ra, color: ca, width: wa, nits: na },
                ItemKind::Outline { radii: rb, color: cb, width: wb, nits: nb },
            ) => ItemKind::Outline {
                radii: radii(*ra, *rb),
                color: color(*ca, *cb),
                width: wa + (wb - wa) * e,
                nits: nits(*na, *nb),
            },
            (
                ItemKind::Line { from: fa, to: ta, width: wa, color: ca, nits: na },
                ItemKind::Line { from: fb, to: tb, width: wb, color: cb, nits: nb },
            ) => ItemKind::Line {
                from: (fa.0 + (fb.0 - fa.0) * e, fa.1 + (fb.1 - fa.1) * e),
                to: (ta.0 + (tb.0 - ta.0) * e, ta.1 + (tb.1 - ta.1) * e),
                width: wa + (wb - wa) * e,
                color: color(*ca, *cb),
                nits: nits(*na, *nb),
            },
            (ItemKind::Text { color: ca, .. }, ItemKind::Text { text, font, color: cb }) => {
                ItemKind::Text { text: text.clone(), font: font.clone(), color: color(*ca, *cb) }
            }
            _ => to.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SceneItem {
    pub key: ItemKey,
    /// In the module's local coordinates (x right, y down), logical px.
    pub rect: LocalRect,
    pub kind: ItemKind,
    pub anim: AnimHint,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BarScene {
    /// Back to front.
    pub items: Vec<SceneItem>,
}

impl BarScene {
    pub(crate) fn push(&mut self, key: ItemKey, rect: LocalRect, kind: ItemKind) {
        self.items.push(SceneItem { key, rect, kind, anim: AnimHint::default() });
    }

    pub(crate) fn push_hinted(&mut self, key: ItemKey, rect: LocalRect, kind: ItemKind, anim: AnimHint) {
        self.items.push(SceneItem { key, rect, kind, anim });
    }

    pub(crate) fn push_text(&mut self, key: ItemKey, rect: LocalRect, text: &str, font: &FontStyle, color: Rgba) {
        self.push(key, rect, ItemKind::Text { text: text.to_owned(), font: font.clone(), color });
    }

    /// A rounded fill with a 1 px outline over it, at `key` and `key + 1`.
    pub(crate) fn push_panel(&mut self, key: ItemKey, rect: LocalRect, radius: f32, fill: Rgba, border: Rgba, hint: AnimHint) {
        self.push_hinted(key, rect, ItemKind::Shape { radii: [radius; 4], color: fill, nits: None }, hint);
        self.push_hinted(key + 1, rect, ItemKind::Outline { radii: [radius; 4], color: border, width: 1.0, nits: None }, hint);
    }

    pub(crate) fn translate(&mut self, dx: f32, dy: f32) {
        for item in &mut self.items {
            item.rect.x += dx;
            item.rect.y += dy;
            if let Some(from) = &mut item.anim.from_rect {
                from.x += dx;
                from.y += dy;
            }
        }
    }

    /// Keeps the scene inside `bounds`. Shapes and glows are cut to it; text
    /// and icons cannot be cut, so one that does not fit whole is dropped.
    pub(crate) fn clip_to(&mut self, bounds: &LocalRect) {
        self.items.retain_mut(|item| match item.kind {
            ItemKind::Shape { .. } | ItemKind::Glow { .. } | ItemKind::Outline { .. } => match item.rect.clamped_to(bounds) {
                Some(r) => {
                    item.rect = r;
                    true
                }
                // A wrap ghost ends beyond the strip by design; it stays while
                // it starts inside, and `SceneTween::clip` cuts it as it slides.
                None => item.anim.from_rect.is_some_and(|f| f.clamped_to(bounds).is_some()),
            },
            ItemKind::Text { .. } | ItemKind::Icon { .. } | ItemKind::Line { .. } => item.rect.within(bounds),
        });
    }
}

/// One item's state at an instant: what the renderer draws.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Visual {
    pub rect: LocalRect,
    pub kind: ItemKind,
    pub alpha: f32,
}

impl Visual {
    fn lerp(&self, to: &Visual, e: f32, white: f32) -> Visual {
        Visual {
            rect: self.rect.lerp(to.rect, e),
            kind: self.kind.lerp(&to.kind, e, white),
            alpha: self.alpha + (to.alpha - self.alpha) * e,
        }
    }
}

/// A visual with the id its render element is cached under. A key keeps its
/// id for as long as it lives; a fading-out copy gets its own.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drawn {
    pub id: u64,
    pub visual: Visual,
}

struct Entry {
    id: u64,
    key: ItemKey,
    /// A copy of a replaced text run, fading out beside its successor.
    ghost: bool,
    /// Its key left the scene; removed once faded.
    leaving: bool,
    from: Visual,
    to: Visual,
    start: Instant,
    dur: Duration,
    curve: Curve,
}

impl Entry {
    fn progress(&self, now: Instant) -> f32 {
        if self.dur.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32()).clamp(0.0, 1.0)
    }

    fn visual_at(&self, now: Instant, white: f32) -> Visual {
        let t = self.progress(now);
        if t >= 1.0 {
            return self.to.clone();
        }
        self.from.lerp(&self.to, self.curve.apply(t), white)
    }
}

/// Tween state for one module's scene. Diffed per key.
pub(crate) struct SceneTween {
    /// What a `nits: None` end means when tweened against a `Some`: the bar's
    /// white. The runtime keeps it in step with `[bar] white_nits`.
    pub white_nits: f32,
    /// Cuts shapes, glows and outlines at draw time, so an item sliding past
    /// the module's edge is clipped there rather than drawn over its neighbors.
    pub clip: Option<LocalRect>,
    entries: Vec<Entry>,
    drawn: Vec<Drawn>,
    next_id: u64,
    /// The clip and white `drawn` was last rebuilt for once every animation had
    /// finished; `step` has nothing to redo while those still hold.
    settled: Option<(Option<LocalRect>, f32)>,
}

impl Default for SceneTween {
    fn default() -> Self {
        Self { white_nits: SDR_WHITE_NITS, clip: None, entries: Vec::new(), drawn: Vec::new(), next_id: 0, settled: None }
    }
}

impl SceneTween {
    fn mint(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Diff `scene` against the last one and start the animations it implies:
    /// moved, resized or recolored keys tween; new keys fade in; gone keys fade
    /// out; a key whose text changed crossfades. An unchanged target never
    /// restarts a running animation.
    pub(crate) fn apply(&mut self, now: Instant, scene: &BarScene, default_dur: Duration) {
        if scene.items.is_empty() && self.entries.is_empty() {
            return;
        }
        self.settled = None;
        let mut under: Vec<Entry> = Vec::new();
        let mut by_key: HashMap<ItemKey, Entry> = HashMap::new();
        for e in std::mem::take(&mut self.entries) {
            if e.ghost {
                under.push(e);
            } else {
                by_key.insert(e.key, e);
            }
        }
        let mut live: Vec<Entry> = Vec::with_capacity(scene.items.len());
        let mut seen: HashSet<ItemKey> = HashSet::new();
        for item in &scene.items {
            if !seen.insert(item.key) {
                continue;
            }
            let dur = item.anim.duration.unwrap_or(default_dur);
            let curve = item.anim.curve.unwrap_or(Curve::EaseOut);
            let target = Visual { rect: item.rect, kind: item.kind.clone(), alpha: item.anim.to_alpha.unwrap_or(1.0) };
            let start = |v: Visual, default_alpha: Option<f32>| Visual {
                rect: item.anim.from_rect.unwrap_or(v.rect),
                kind: v.kind,
                alpha: item.anim.from_alpha.or(default_alpha).unwrap_or(v.alpha),
            };
            let Some(old) = by_key.remove(&item.key) else {
                let id = self.mint();
                let from = start(target.clone(), Some(0.0));
                live.push(Entry { id, key: item.key, ghost: false, leaving: false, from, to: target, start: now, dur, curve });
                continue;
            };
            let cur = old.visual_at(now, self.white_nits);
            if !cur.kind.morphs_into(&target.kind) {
                let ghost_id = self.mint();
                under.push(Entry {
                    id: ghost_id,
                    key: item.key,
                    ghost: true,
                    leaving: true,
                    to: Visual { alpha: 0.0, ..cur.clone() },
                    from: cur.clone(),
                    start: now,
                    dur,
                    curve,
                });
                let id = self.mint();
                let from = start(Visual { rect: cur.rect, kind: target.kind.clone(), alpha: 0.0 }, Some(0.0));
                live.push(Entry { id, key: item.key, ghost: false, leaving: false, from, to: target, start: now, dur, curve });
            } else if !old.leaving && old.to == target && old.dur == dur && old.curve == curve {
                live.push(old);
            } else {
                live.push(Entry { id: old.id, key: item.key, ghost: false, leaving: false, from: start(cur, None), to: target, start: now, dur, curve });
            }
        }
        let mut gone: Vec<Entry> = by_key.into_values().collect();
        gone.sort_by_key(|e| e.id);
        for e in gone {
            if e.leaving {
                under.push(e);
                continue;
            }
            let cur = e.visual_at(now, self.white_nits);
            under.push(Entry {
                to: Visual { alpha: 0.0, ..cur.clone() },
                from: cur,
                leaving: true,
                start: now,
                ..e
            });
        }
        under.extend(live);
        self.entries = under;
        self.refresh(now);
    }

    /// Advance to `now`: settle finished animations, drop faded-out entries and
    /// rebuild what gets drawn. True while any animation is still running.
    pub(crate) fn step(&mut self, now: Instant) -> bool {
        if self.settled == Some((self.clip, self.white_nits)) {
            return false;
        }
        let mut live = false;
        self.entries.retain_mut(|e| {
            if e.progress(now) < 1.0 {
                live = true;
                return true;
            }
            if e.ghost || e.leaving {
                return false;
            }
            e.from = e.to.clone();
            true
        });
        self.refresh(now);
        self.settled = (!live).then_some((self.clip, self.white_nits));
        live
    }

    fn refresh(&mut self, now: Instant) {
        let clip = self.clip;
        self.drawn = self
            .entries
            .iter()
            .filter_map(|e| {
                let mut visual = e.visual_at(now, self.white_nits);
                if let (Some(bounds), ItemKind::Shape { .. } | ItemKind::Glow { .. } | ItemKind::Outline { .. }) = (&clip, &visual.kind) {
                    visual.rect = visual.rect.clamped_to(bounds)?;
                }
                Some(Drawn { id: e.id, visual })
            })
            .collect();
    }

    /// Back to front.
    pub(crate) fn drawn(&self) -> &[Drawn] {
        &self.drawn
    }
}

#[cfg(test)]
#[path = "bar_scene_tests.rs"]
mod tests;

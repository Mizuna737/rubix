//! Stack-switch animation: the pure parts. The timeline of one switch (and how
//! a second switch retargets it), which face is drawn at which angle, and the
//! perspective projection the shader inverts per pixel. Nothing here touches
//! the compositor, so the maths is testable without one; `state.rs` drives the
//! timeline and `rounding.rs` draws it.

use std::f32::consts::FRAC_PI_2;
use std::time::{Duration, Instant};

use crate::config::{Easing, StackSwitch};

/// Which of the animation's two windows a face belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Face {
    A,
    B,
}

/// One face to draw: which window, its turn angle in radians (0 is flat to the
/// screen), and where its vertical hinge sits as a fraction of half the window
/// width from the centre (0 is the centre line, -1 the left edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FaceDraw {
    pub face: Face,
    pub theta: f32,
    pub pivot: f32,
}

/// One in-flight switch between two windows of a stack.
///
/// `x` is the single progress coordinate. For a flip it runs 0 (A flat) to 1
/// (edge-on) to 2 (B flat); for a swing it runs 0 (A closed over B) to 1 (A
/// open). The animation moves `x` from `x0` to `x1`, so a retarget is just a
/// new `x1` from wherever `x` currently is: nothing jumps.
#[derive(Clone, Debug)]
pub(crate) struct StackAnim {
    pub style: StackSwitch,
    pub a: u32,
    pub b: u32,
    pub x0: f32,
    pub x1: f32,
    pub start: Instant,
    pub duration: Duration,
    /// +1 when the switch moved later in the stack's order, -1 earlier.
    pub dir: f32,
}

fn span(style: StackSwitch) -> f32 {
    match style {
        StackSwitch::Swing => 1.0,
        _ => 2.0,
    }
}

pub(crate) fn ease(easing: Easing, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match easing {
        Easing::Linear => t,
        Easing::EaseOut => 1.0 - (1.0 - t).powi(3),
        Easing::EaseInOut => {
            if t < 0.5 {
                4.0 * t * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            }
        }
    }
}

/// +1 when `to` sits after `from` in walk order, -1 when before. Same answer
/// for a StackNext/StackPrev step and a focus jump, so both rotate alike.
pub(crate) fn switch_direction(order: &[u32], from: u32, to: u32) -> f32 {
    let pos = |id| order.iter().position(|&m| m == id);
    match (pos(from), pos(to)) {
        (Some(f), Some(t)) if t < f => -1.0,
        _ => 1.0,
    }
}

impl StackAnim {
    /// `style` must be Flip or Swing.
    pub(crate) fn new(style: StackSwitch, a: u32, b: u32, dir: f32, now: Instant, duration: Duration) -> Self {
        StackAnim { style, a, b, x0: 0.0, x1: span(style), start: now, duration, dir }
    }

    pub(crate) fn x_at(&self, now: Instant, easing: Easing) -> f32 {
        let t = self.progress(now);
        self.x0 + (self.x1 - self.x0) * ease(easing, t)
    }

    fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub(crate) fn finished(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }

    /// The window that is on top once the animation lands.
    pub(crate) fn target(&self) -> u32 {
        if self.x1 <= 0.0 { self.a } else { self.b }
    }

    /// Point the animation at `target` from wherever it is. A target that is
    /// neither face replaces the face that is not currently showing, so the
    /// visible window keeps turning without a jump and no second animation
    /// starts. `base` is the full-switch duration; a short hop takes
    /// proportionally less.
    pub(crate) fn retarget(&mut self, target: u32, now: Instant, easing: Easing, base: Duration) {
        let x = self.x_at(now, easing);
        let full = span(self.style);
        if target == self.a {
            self.x1 = 0.0;
        } else if target == self.b {
            self.x1 = full;
        } else if self.style == StackSwitch::Flip && x >= 1.0 {
            self.a = target;
            self.x1 = 0.0;
        } else {
            self.b = target;
            self.x1 = full;
        }
        self.x0 = x;
        self.start = now;
        self.duration = base.mul_f32(((self.x1 - x).abs() / full).clamp(0.0, 1.0));
    }

    /// What to draw at progress `x`, back to front.
    pub(crate) fn faces(&self, x: f32) -> Vec<FaceDraw> {
        match self.style {
            StackSwitch::Swing => {
                let mut out = vec![FaceDraw { face: Face::B, theta: 0.0, pivot: 0.0 }];
                if x < 1.0 {
                    out.push(FaceDraw { face: Face::A, theta: -self.dir * x * FRAC_PI_2, pivot: -self.dir });
                }
                out
            }
            _ if x < 1.0 => vec![FaceDraw { face: Face::A, theta: self.dir * x * FRAC_PI_2, pivot: 0.0 }],
            _ => vec![FaceDraw { face: Face::B, theta: self.dir * (x - 2.0) * FRAC_PI_2, pivot: 0.0 }],
        }
    }
}

/// Camera distance in pixels for a window whose larger side (including any
/// overhang) is `extent`. The floor keeps the camera clear of the swing radius
/// so no corner ever reaches or passes it.
pub(crate) fn camera_distance(perspective: f32, extent: f32) -> f32 {
    perspective.clamp(1.5, 20.0) * extent.max(1.0)
}

/// Brightness factor for a face turned by `theta`.
pub(crate) fn dim_factor(theta: f32, dim: f32) -> f32 {
    (1.0 - dim.clamp(0.0, 1.0) * theta.sin().abs()).clamp(0.0, 1.0)
}

/// A point of the window plane, in pixels from the window centre, projected to
/// the screen (pixels from the same centre). The plane is turned by `theta`
/// about the vertical axis at `pivot`; the camera sits `d` in front of the
/// screen plane on the window's centre line. `None` if the point reaches the
/// camera plane.
pub(crate) fn project(u: f32, v: f32, theta: f32, pivot: f32, d: f32) -> Option<(f32, f32)> {
    let rel = u - pivot;
    let x = pivot + rel * theta.cos();
    let z = rel * theta.sin();
    let depth = d + z;
    if depth <= 1e-3 {
        return None;
    }
    let k = d / depth;
    Some((x * k, v * k))
}

/// The inverse of [`project`]: which plane point (pixels from the window
/// centre) lands on screen offset `(sx, sy)`, by intersecting the view ray with
/// the turned plane. `None` when the ray misses it (edge-on) or hits it behind
/// the camera. This is exactly what the fragment shader does per pixel.
#[cfg(test)]
pub(crate) fn unproject(sx: f32, sy: f32, theta: f32, pivot: f32, d: f32) -> Option<(f32, f32)> {
    let (s, c) = theta.sin_cos();
    let den = d * c - sx * s;
    if den.abs() < 1e-6 {
        return None;
    }
    let lambda = (d * c - pivot * s) / den;
    if lambda <= 0.0 || !lambda.is_finite() {
        return None;
    }
    let x = lambda * sx;
    let z = -d * (1.0 - lambda);
    let u = (x - pivot) * c + z * s + pivot;
    Some((u, lambda * sy))
}

/// Screen bounds `(min_x, min_y, max_x, max_y)` of the plane rect
/// `[l, t, r, b]` (pixels from the window centre) after the turn. A projected
/// rect is convex, so its corners bound it.
pub(crate) fn projected_bounds(rect: [f32; 4], theta: f32, pivot: f32, d: f32) -> Option<[f32; 4]> {
    let [l, t, r, b] = rect;
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for (u, v) in [(l, t), (r, t), (r, b), (l, b)] {
        let (sx, sy) = project(u, v, theta, pivot, d)?;
        out = [out[0].min(sx), out[1].min(sy), out[2].max(sx), out[3].max(sy)];
    }
    Some(out)
}

#[cfg(test)]
#[path = "stack_anim_tests.rs"]
mod tests;

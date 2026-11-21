//! Geometry of the cap, the compositor-drawn frame around the screen edges.
//! Pure: no renderer, no state.
//!
//! The cap is the screen rect minus a rounded "hole". A `Full` edge pulls the
//! hole's matching side in by its thickness; `Corner` and `None` edges leave
//! it at the screen edge. Corners of the hole are rounded wherever a `Full`
//! edge meets another cap edge, so a `Corner` lip is just the sliver left
//! between the inner curve and the screen edge.
//!
//! The drawable area comes back as disjoint rects (`pieces`) rather than one
//! output-sized quad, so the renderer never shades the empty middle and
//! translucent fills never double-blend where pieces meet.

use smithay::utils::{Logical, Rectangle};

use crate::config::{BarEdge, BarEdgeMode};
use crate::model::geometry::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct BarInsets {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CapEdges {
    pub top: BarEdge,
    pub bottom: BarEdge,
    pub left: BarEdge,
    pub right: BarEdge,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CapGeometry {
    /// Everything inside this rect is outside the cap (modulo `radii`).
    pub hole: Rectangle<i32, Logical>,
    /// Hole corner radii in logical px, order top-left, top-right,
    /// bottom-right, bottom-left. Already clamped to fit the hole.
    pub radii: [i32; 4],
    /// Disjoint rects that together cover every pixel the cap can touch.
    pub pieces: Vec<Rectangle<i32, Logical>>,
}

/// Modes in `[top, bottom, left, right]` order with every `Corner` that has no
/// perpendicular `Full` neighbour downgraded to `None`.
pub(crate) fn effective_modes(modes: [BarEdgeMode; 4]) -> [BarEdgeMode; 4] {
    use BarEdgeMode::*;
    let [top, bottom, left, right] = modes;
    let horizontal_full = left == Full || right == Full;
    let vertical_full = top == Full || bottom == Full;
    let fix = |mode: BarEdgeMode, neighbour_full: bool| {
        if mode == Corner && !neighbour_full { None } else { mode }
    };
    [
        fix(top, horizontal_full),
        fix(bottom, horizontal_full),
        fix(left, vertical_full),
        fix(right, vertical_full),
    ]
}

/// The screen space each `Full` edge reserves. `Corner` lips reserve nothing.
pub(crate) fn reserved_insets(edges: &CapEdges) -> BarInsets {
    let inset = |e: &BarEdge| if e.mode == BarEdgeMode::Full { e.thickness } else { 0 };
    BarInsets {
        top: inset(&edges.top),
        bottom: inset(&edges.bottom),
        left: inset(&edges.left),
        right: inset(&edges.right),
    }
}

/// `bounds` shrunk by `insets`, saturating so oversized insets collapse to an
/// empty rect instead of wrapping.
pub(crate) fn apply_insets(bounds: Rect, insets: BarInsets) -> Rect {
    let left = insets.left.min(bounds.width);
    let top = insets.top.min(bounds.height);
    Rect {
        x: bounds.x.saturating_add(left),
        y: bounds.y.saturating_add(top),
        width: bounds.width.saturating_sub(left).saturating_sub(insets.right),
        height: bounds.height.saturating_sub(top).saturating_sub(insets.bottom),
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
    Rectangle::new((x, y).into(), (w, h).into())
}

/// `None` when nothing would be drawn: no `Full` edge, or an empty output.
pub(crate) fn cap_geometry(
    width: i32,
    height: i32,
    edges: &CapEdges,
    inner_radius: u32,
) -> Option<CapGeometry> {
    if width <= 0 || height <= 0 {
        return None;
    }
    use BarEdgeMode::{Corner, Full};
    let [top_mode, bottom_mode, left_mode, right_mode] = effective_modes([
        edges.top.mode,
        edges.bottom.mode,
        edges.left.mode,
        edges.right.mode,
    ]);
    if [top_mode, bottom_mode, left_mode, right_mode].iter().all(|m| *m == BarEdgeMode::None) {
        return None;
    }

    let insets = reserved_insets(edges);
    let top = (insets.top as i32).min(height);
    let bottom = (insets.bottom as i32).min(height - top);
    let left = (insets.left as i32).min(width);
    let right = (insets.right as i32).min(width - left);
    let hole = rect(left, top, width - left - right, height - top - bottom);
    let (hx0, hy0, hx1, hy1) = (hole.loc.x, hole.loc.y, hole.loc.x + hole.size.w, hole.loc.y + hole.size.h);

    let mut pieces = Vec::new();
    let mut push = |r: Rectangle<i32, Logical>| {
        if r.size.w > 0 && r.size.h > 0 {
            pieces.push(r);
        }
    };
    if top_mode == Full {
        push(rect(0, 0, width, top));
    }
    if bottom_mode == Full {
        push(rect(0, height - bottom, width, bottom));
    }
    if left_mode == Full {
        push(rect(0, top, left, height - top - bottom));
    }
    if right_mode == Full {
        push(rect(width - right, top, right, height - top - bottom));
    }

    let max_radius = (hole.size.w.min(hole.size.h) / 2).max(0);
    let radius = (inner_radius.min(i32::MAX as u32) as i32).min(max_radius);
    let mut radii = [0; 4];
    // (vertical edge, horizontal edge, is-right, is-bottom) per hole corner.
    let corners = [
        (top_mode, edges.top, left_mode, edges.left, false, false),
        (top_mode, edges.top, right_mode, edges.right, true, false),
        (bottom_mode, edges.bottom, right_mode, edges.right, true, true),
        (bottom_mode, edges.bottom, left_mode, edges.left, false, true),
    ];
    for (i, (vmode, vedge, hmode, hedge, is_right, is_bottom)) in corners.into_iter().enumerate() {
        let rounded = matches!((vmode, hmode), (Full, Full) | (Full, Corner) | (Corner, Full));
        if !rounded || radius <= 0 {
            continue;
        }
        radii[i] = radius;
        // A lip is the corner box cut short along the Corner edge's own axis,
        // anchored at the Full edge it grows from.
        let (mut w, mut h) = (radius, radius);
        if vmode == Full && hmode == Corner {
            h = hedge.lip_length.map_or(radius, |l| (l.min(radius as u32)) as i32);
        } else if vmode == Corner && hmode == Full {
            w = vedge.lip_length.map_or(radius, |l| (l.min(radius as u32)) as i32);
        }
        let x = if is_right { hx1 - w } else { hx0 };
        let y = if is_bottom { hy1 - h } else { hy0 };
        push(rect(x, y, w, h));
    }

    Some(CapGeometry { hole, radii, pieces })
}

#[cfg(test)]
#[path = "bar_geometry_tests.rs"]
mod tests;

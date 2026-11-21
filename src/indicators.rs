//! Geometry of the offscreen indicator lines. Pure: no renderer, no state.

use crate::model::geometry::Rect;
use crate::model::grid::Monitor;

/// Which indicator a rect belongs to. Top/Bottom carry the column id so a line
/// keeps its identity while its column rotates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum IndicatorKey {
    Top(u32),
    Bottom(u32),
    LeftEdge,
    RightEdge,
}

impl IndicatorKey {
    /// Tween-map key for the column lines (edges are never tweened). Shares
    /// `plan_transition`'s `u32` id space, which is separate from window ids.
    pub(crate) fn line_code(self) -> Option<u32> {
        match self {
            IndicatorKey::Top(id) => Some(id.wrapping_mul(2)),
            IndicatorKey::Bottom(id) => Some(id.wrapping_mul(2).wrapping_add(1)),
            _ => None,
        }
    }

    pub(crate) fn from_line_code(code: u32) -> IndicatorKey {
        if code & 1 == 0 { IndicatorKey::Top(code / 2) } else { IndicatorKey::Bottom(code / 2) }
    }
}

/// Lines centered in the outer gap. Band x-spans repeat `Monitor::compute_layout`'s
/// integer arithmetic exactly, so a line lines up with the window edge above it.
pub(crate) fn indicator_rects(
    monitor: &Monitor,
    band: std::ops::Range<usize>,
    bounds: Rect,
    outer_gap: u32,
    width: u32,
) -> Vec<(IndicatorKey, Rect)> {
    let mut rects = Vec::new();
    let visible = band.len();
    if visible == 0 || width == 0 {
        return rects;
    }
    let band_y = bounds.y.saturating_add(outer_gap);
    let band_height = bounds.height.saturating_sub(2 * outer_gap);
    let half_gap_low = outer_gap / 2;
    let half_gap_high = outer_gap - half_gap_low;
    let top_y = (bounds.y + outer_gap / 2).saturating_sub(width / 2);
    let bottom_y = (bounds.y + bounds.height)
        .saturating_sub(outer_gap / 2)
        .saturating_sub(width / 2);

    for (i, column) in monitor.columns().iter().enumerate().skip(band.start).take(visible) {
        let i = i - band.start;
        let groups = column.groups();
        let active = column.active_row();
        // Empty groups count: they are real slots the user made and can scroll to.
        let above = active > 0;
        let below = active + 1 < groups.len();
        if !above && !below {
            continue;
        }
        let usize_width = bounds.width as usize;
        let x_left = bounds.x + (i * usize_width / visible) as u32;
        let x_right = bounds.x + ((i + 1) * usize_width / visible) as u32;
        let left_inset = if i == 0 { outer_gap } else { half_gap_high };
        let right_inset = if i == visible - 1 { outer_gap } else { half_gap_low };
        let x = x_left + left_inset;
        let band_width = (x_right - x_left).saturating_sub(left_inset + right_inset);
        if above {
            rects.push((IndicatorKey::Top(column.id()), Rect { x, y: top_y, width: band_width, height: width }));
        }
        if below {
            rects.push((IndicatorKey::Bottom(column.id()), Rect { x, y: bottom_y, width: band_width, height: width }));
        }
    }

    let left = band.start > 0;
    let right = band.end < monitor.columns().len();
    if left {
        let x = (bounds.x + outer_gap / 2).saturating_sub(width / 2);
        rects.push((IndicatorKey::LeftEdge, Rect { x, y: band_y, width, height: band_height }));
    }
    if right {
        let x = (bounds.x + bounds.width)
            .saturating_sub(outer_gap / 2)
            .saturating_sub(width / 2);
        rects.push((IndicatorKey::RightEdge, Rect { x, y: band_y, width, height: band_height }));
    }
    rects
}

#[cfg(test)]
#[path = "indicators_tests.rs"]
mod tests;

//! Slot layout along one edge's axis. Pure and axis-agnostic: the same
//! numbers lay out a horizontal edge (x) and a vertical one (y).
//!
//! Three slots share the edge: `start` flush to one end, `end` flush to the
//! other, `center` centered on the edge's midpoint. The center slot is placed
//! first and never moves to make room; when slots collide the side slots give
//! way, and a slot that still does not fit shrinks its modules.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orientation {
    Horizontal,
    Vertical,
}

/// Where one module sits along the axis, from the edge's near end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Span {
    pub offset: f32,
    pub length: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SlotLayout {
    pub start: Vec<Span>,
    pub center: Vec<Span>,
    pub end: Vec<Span>,
}

fn extent(sizes: &[f32], spacing: f32) -> f32 {
    if sizes.is_empty() {
        return 0.0;
    }
    sizes.iter().sum::<f32>() + spacing * (sizes.len() - 1) as f32
}

/// `sizes` shrunk so the slot fits `avail`. Spacing shrinks first only when it
/// alone would overflow.
fn fit(sizes: &[f32], spacing: f32, avail: f32) -> (Vec<f32>, f32) {
    let avail = avail.max(0.0);
    if extent(sizes, spacing) <= avail {
        return (sizes.to_vec(), spacing);
    }
    let gaps = (sizes.len() - 1) as f32;
    let spacing = if gaps > 0.0 { spacing.min(avail / gaps) } else { spacing };
    let room = (avail - spacing * gaps).max(0.0);
    let total: f32 = sizes.iter().sum();
    let factor = if total > 0.0 { room / total } else { 0.0 };
    (sizes.iter().map(|s| s * factor).collect(), spacing)
}

fn place(sizes: &[f32], spacing: f32, from: f32) -> Vec<Span> {
    let mut at = from;
    sizes
        .iter()
        .map(|&length| {
            let span = Span { offset: at, length };
            at += length + spacing;
            span
        })
        .collect()
}

/// `length` is the edge's extent along its axis; `edge_padding` keeps both ends
/// clear; `spacing` separates modules in a slot and the slots from each other.
/// Sizes are each module's requested extent, and the result is in the same order.
pub(crate) fn layout_slots(
    length: f32,
    edge_padding: f32,
    spacing: f32,
    start: &[f32],
    center: &[f32],
    end: &[f32],
) -> SlotLayout {
    let mid = length / 2.0;
    let lo = edge_padding.min(mid);
    let hi = (length - edge_padding).max(mid);
    let inner = hi - lo;

    let (center_sizes, center_gap) = fit(center, spacing, inner);
    let center_len = extent(&center_sizes, center_gap);
    let center_lo = mid - center_len / 2.0;
    let center_hi = mid + center_len / 2.0;

    let slot_gap = |a: &[f32], b: &[f32]| if a.is_empty() || b.is_empty() { 0.0 } else { spacing };
    let (start_room, end_room) = if center.is_empty() {
        let (s, e) = (extent(start, spacing), extent(end, spacing));
        let free = inner - slot_gap(start, end);
        if s + e <= free || s + e <= 0.0 {
            (s, e)
        } else {
            let share = free.max(0.0) * s / (s + e);
            (share, free.max(0.0) - share)
        }
    } else {
        (
            center_lo - lo - slot_gap(start, center),
            hi - center_hi - slot_gap(center, end),
        )
    };

    let (start_sizes, start_gap) = fit(start, spacing, start_room);
    let (end_sizes, end_gap) = fit(end, spacing, end_room);
    let end_len = extent(&end_sizes, end_gap);

    SlotLayout {
        start: place(&start_sizes, start_gap, lo),
        center: place(&center_sizes, center_gap, center_lo),
        end: place(&end_sizes, end_gap, hi - end_len),
    }
}

#[cfg(test)]
#[path = "bar_layout_tests.rs"]
mod tests;

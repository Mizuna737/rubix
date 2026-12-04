//! Group stacking: the pure parts. Which window a stack shows, where it steps,
//! how the stored stacked set follows the real groups around, and where the
//! indicator marks sit. Nothing here touches the compositor, so the edges are
//! testable without one; `state.rs` wires it into `apply_layout`.

use std::collections::HashSet;

use crate::config::{StackAlign, StackEdge, StackIndicatorConfig, StackPlacement};
use crate::model::geometry::Rect;

/// One stacked group as the last layout pass saw it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StackView {
    pub monitor: u32,
    /// The rect every member was given.
    pub rect: Rect,
    /// Members in walk order (the split tree, depth first).
    pub order: Vec<u32>,
    /// The member on top.
    pub top: u32,
    /// The stack is a maximize, not a persistent stack.
    pub maximized: bool,
}

/// The window one step from `current` in walk order, or `None` at either end
/// (the stack does not wrap) or when `current` is not in it.
pub(crate) fn stack_step(order: &[u32], current: u32, forward: bool) -> Option<u32> {
    let at = order.iter().position(|&id| id == current)?;
    let next = if forward { at.checked_add(1)? } else { at.checked_sub(1)? };
    order.get(next).copied()
}

/// As `stack_step`, but past either end it wraps to the other. `None` when
/// `current` is not in the stack or the stack has nothing else to step to.
pub(crate) fn stack_step_wrapping(order: &[u32], current: u32, forward: bool) -> Option<u32> {
    let at = order.iter().position(|&id| id == current)?;
    if order.len() < 2 {
        return None;
    }
    let next = if forward { (at + 1) % order.len() } else { (at + order.len() - 1) % order.len() };
    order.get(next).copied()
}

/// The member shown on top: the most recently focused one, falling back to the
/// first in walk order for a group nothing in has held focus. `recent` is most
/// recent first, as `FocusHistory::recent` yields it, so closing the top window
/// (which removes it from the history) hands the slot to the next most recent.
pub(crate) fn stack_top(order: &[u32], mut recent: impl Iterator<Item = u32>) -> Option<u32> {
    recent.find(|id| order.contains(id)).or_else(|| order.first().copied())
}

/// The members of a stack that are not drawn: everything but the top.
pub(crate) fn hidden_members(order: &[u32], top: u32) -> impl Iterator<Item = u32> + '_ {
    order.iter().copied().filter(move |id| *id != top)
}

/// Carry the stored stacked sets over to the groups as they are now.
///
/// A group has no id of its own, so a stacked group is remembered as the set of
/// windows it held. Each set follows the group that holds most of its members:
/// a window that joined the group is picked up, one that left or closed is
/// dropped, and a set whose windows all vanished disappears. Two sets landing
/// on one group merge, and a tie goes to the earlier group.
pub(crate) fn reconcile_stack_sets(sets: &[HashSet<u32>], groups: &[Vec<u32>]) -> Vec<HashSet<u32>> {
    let mut out: Vec<HashSet<u32>> = Vec::new();
    for set in sets {
        let best = groups
            .iter()
            .enumerate()
            .map(|(i, g)| (g.iter().filter(|id| set.contains(id)).count(), i))
            .filter(|(n, _)| *n > 0)
            .max_by_key(|(n, i)| (*n, std::cmp::Reverse(*i)));
        let Some((_, i)) = best else { continue };
        let members: HashSet<u32> = groups[i].iter().copied().collect();
        if !out.contains(&members) {
            out.push(members);
        }
    }
    out
}

/// A maximize holds while focus stays inside the maximized window's group, and
/// releases the moment it leaves, or nothing is focused.
pub(crate) fn maximize_survives(group: &[u32], focused: Option<u32>) -> bool {
    focused.is_some_and(|id| group.contains(&id))
}

/// The first action in a binding's chain that applies, which is the one to run.
pub(crate) fn first_applicable<T>(chain: &[T], applies: impl Fn(&T) -> bool) -> Option<&T> {
    chain.iter().find(|a| applies(a))
}

/// A mark's rect in logical coordinates; may sit off the left or top of the
/// output, hence signed.
pub(crate) type MarkRect = (i32, i32, u32, u32);

/// One mark per window along the configured edge of `group`, in walk order.
///
/// `gap_half` is half the gap between groups: `Gap` placement centers the marks
/// that far outside the edge, like the offscreen indicator lines sit centered
/// in the gap. Marks that would overrun the edge shrink to fit.
pub(crate) fn mark_rects(group: Rect, cfg: &StackIndicatorConfig, gap_half: u32, count: usize) -> Vec<MarkRect> {
    if count == 0 {
        return Vec::new();
    }
    let horizontal = matches!(cfg.edge, StackEdge::Top | StackEdge::Bottom);
    let edge_len = if horizontal { group.width } else { group.height } as i64;
    let thick = cfg.mark_thickness.max(1) as i64;
    let spacing = cfg.spacing as i64;
    let n = count as i64;
    let mut len = cfg.mark_length.max(1) as i64;
    if n * len + (n - 1) * spacing > edge_len {
        len = ((edge_len - (n - 1) * spacing) / n).max(1);
    }
    let total = n * len + (n - 1) * spacing;
    let start = match cfg.align {
        StackAlign::Start => 0,
        StackAlign::Center => (edge_len - total) / 2,
        StackAlign::End => edge_len - total,
    }
    .max(0);

    let (gx, gy, gw, gh) = (group.x as i64, group.y as i64, group.width as i64, group.height as i64);
    let off = cfg.offset as i64;
    let half = gap_half as i64;
    // Where the band of marks starts across the edge. Positive `offset` is outward.
    let across = match (cfg.edge, cfg.placement) {
        (StackEdge::Top, StackPlacement::Gap) => gy - half - thick / 2 - off,
        (StackEdge::Top, StackPlacement::Inside) => gy - off,
        (StackEdge::Bottom, StackPlacement::Gap) => gy + gh + half - thick / 2 + off,
        (StackEdge::Bottom, StackPlacement::Inside) => gy + gh - thick + off,
        (StackEdge::Left, StackPlacement::Gap) => gx - half - thick / 2 - off,
        (StackEdge::Left, StackPlacement::Inside) => gx - off,
        (StackEdge::Right, StackPlacement::Gap) => gx + gw + half - thick / 2 + off,
        (StackEdge::Right, StackPlacement::Inside) => gx + gw - thick + off,
    };
    let along_origin = if horizontal { gx } else { gy };
    (0..n)
        .map(|i| {
            let along = along_origin + start + i * (len + spacing);
            if horizontal {
                (along as i32, across as i32, len as u32, thick as u32)
            } else {
                (across as i32, along as i32, thick as u32, len as u32)
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "stack_tests.rs"]
mod tests;

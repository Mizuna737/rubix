//! Window drags started by a pointer binding (`"M5+LeftDrag" = "SwapWindow"`):
//! the pure parts. What a drop means, which column slot a point is in, and how
//! two windows trade places in the grid's split trees. The grab, rendering and
//! deferral live in `pointer_input.rs` and `grabs/drag_grab.rs`.

use smithay::utils::{Logical, Point, Rectangle};

use crate::model::geometry::Rect;
use crate::model::grid::Group;
use crate::model::tiling::TilingNode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragKind {
    /// Dropped on a window, the two trade places.
    Swap,
    /// Dropped on a window, the dragged one joins its group.
    Move,
}

/// What the pointer is over while dragging.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropTarget {
    Window { id: u32, monitor: u32, col: usize, row: usize, rect: Rectangle<i32, Logical> },
    EmptyGroup { monitor: u32, col: usize, row: usize, rect: Rectangle<i32, Logical> },
}

/// A drag in progress. Everything here is plain data the grab updates; the
/// model is only touched later, by a queued [`DragEdit`].
#[derive(Clone, Debug)]
pub struct PointerDrag {
    pub id: u32,
    pub kind: DragKind,
    pub monitor: u32,
    pub group: (usize, usize),
    /// The dragged window's rect when the drag began; the ghost keeps its size.
    pub origin: Rectangle<i32, Logical>,
    pub start: Point<f64, Logical>,
    pub pos: Point<f64, Logical>,
    pub target: Option<DropTarget>,
}

impl PointerDrag {
    /// The ghost: the window's outline carried along with the pointer.
    pub fn ghost(&self) -> Rectangle<i32, Logical> {
        let moved = self.pos - self.start;
        Rectangle::new(
            Point::from((self.origin.loc.x + moved.x.round() as i32, self.origin.loc.y + moved.y.round() as i32)),
            self.origin.size,
        )
    }
}

/// A model change a drop asks for. Queued, because the pointer grab holds the
/// input locks while it handles the release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragEdit {
    Swap { a: u32, b: u32 },
    Move { id: u32, monitor: u32, to: (usize, usize) },
}

/// What dropping `drag` on `target` does. `None` is a cancel: nothing under
/// the pointer, the window's own spot, or somewhere the move cannot reach.
pub fn edit_for_drop(drag: &PointerDrag, target: Option<DropTarget>) -> Option<DragEdit> {
    match target? {
        DropTarget::Window { id, monitor, col, row, .. } => {
            if id == drag.id {
                return None;
            }
            match drag.kind {
                DragKind::Swap => Some(DragEdit::Swap { a: drag.id, b: id }),
                // The model moves within one monitor; and a move onto its own group is nothing.
                DragKind::Move if monitor == drag.monitor && (col, row) != drag.group => {
                    Some(DragEdit::Move { id: drag.id, monitor, to: (col, row) })
                }
                DragKind::Move => None,
            }
        }
        DropTarget::EmptyGroup { monitor, col, row, .. } => {
            (monitor == drag.monitor && (col, row) != drag.group).then_some(DragEdit::Move { id: drag.id, monitor, to: (col, row) })
        }
    }
}

/// The column slot (index within the visible band) holding global x, tiled the
/// way `Monitor::compute_layout` divides `bounds`.
pub fn band_slot_at(bounds: Rect, visible: usize, x: f64) -> Option<usize> {
    if visible == 0 || bounds.width == 0 || x < bounds.x as f64 || x >= (bounds.x + bounds.width) as f64 {
        return None;
    }
    (0..visible).find(|&i| x < slot_x(bounds, visible, i + 1) as f64)
}

fn slot_x(bounds: Rect, visible: usize, edge: usize) -> u32 {
    bounds.x + (edge * bounds.width as usize / visible) as u32
}

/// The full-height strip one band slot occupies.
pub fn slot_rect(bounds: Rect, visible: usize, slot: usize) -> Rect {
    let (left, right) = (slot_x(bounds, visible, slot), slot_x(bounds, visible, slot + 1));
    Rect { x: left, y: bounds.y, width: right - left, height: bounds.height }
}

/// Rename the leaf `from` to `to` in a group, and its remembered active window.
fn rename_leaf(group: &mut Group, from: u32, to: u32) -> bool {
    let renamed = group.layout.as_mut().and_then(|node| node.find_window_mut(from)).map(|leaf| *leaf = TilingNode::new(to)).is_some();
    if renamed && group.active_window == Some(from) {
        group.active_window = Some(to);
    }
    renamed
}

/// Trade the two windows' places when they sit in different groups: each
/// group gets the other's window in the same leaf.
pub fn swap_across_groups(a_group: &mut Group, b_group: &mut Group, a: u32, b: u32) -> bool {
    if a_group.layout.as_ref().and_then(|n| n.find_window(a)).is_none() || b_group.layout.as_ref().and_then(|n| n.find_window(b)).is_none() {
        return false;
    }
    rename_leaf(a_group, a, b) && rename_leaf(b_group, b, a)
}

/// Trade the two windows' places inside one group.
pub fn swap_within_group(group: &mut Group, a: u32, b: u32) -> bool {
    const PLACEHOLDER: u32 = u32::MAX;
    let present = |g: &Group, id| g.layout.as_ref().and_then(|n| n.find_window(id)).is_some();
    if a == b || !present(group, a) || !present(group, b) {
        return false;
    }
    rename_leaf(group, a, PLACEHOLDER) && rename_leaf(group, b, a) && rename_leaf(group, PLACEHOLDER, b)
}

#[cfg(test)]
#[path = "pointer_drag_tests.rs"]
mod tests;

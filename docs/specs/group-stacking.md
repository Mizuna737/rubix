# Group stacking, and maximize as a temporary stack

Status: design agreed 2026-11-30 with Max. Replaces the `Group` -> `Monitor`
maximize cycle.

## Product

### Stack
- `ToggleStack` stacks the focused window's group: every window in the group
  takes the group's whole rect, and the focused window is on top. Pressing it
  again unstacks the group, and every window goes back to its tile.
- Stacked is a persistent state of the group. It survives focus moving away,
  rotation, scrolling and group swaps. Whatever was last focused in the group
  stays on top after you leave. This is "promote": no separate state for it.
- The walk order is the group's split tree, depth first, so it is stable.
  Recency belongs to Tab in the map, not to the stack.
- `StackNext` and `StackPrev` focus the next or previous window in that order.
  - At either end they do not wrap: they report "not applicable", so a
    fallback binding (below) moves on to the neighboring group.
  - On an unstacked group they also report "not applicable".
- A window that opens in a stacked group, or moves into one, goes on top.
- When the top window closes, the group's most recently focused remaining
  window takes its place (use `FocusHistory`).
- A group with one window can be stacked; it looks the same, and the flag
  stays in case more windows join.
- Mouse: clicks and focus-follows-mouse only reach the top window, which
  falls out of stacking order.

### Maximize
- `ToggleMaximize` is a temporary stack at monitor size: the focused window's
  group is stacked and the stack fills the monitor's work area (outer gap
  kept, as today).
- It releases when focus leaves the group, and only then. Walking the stack
  with `StackNext`/`StackPrev` keeps it, and so does `Spawn` or any other
  action that doesn't move focus out of the group. This fixes volume keys
  dropping maximize.
- Releasing removes only the temporary part: a group that was stacked before
  maximize goes back to its normal stack; one that wasn't goes back to tiles.
- Pressing it again while maximized restores (same release).
- `ToggleMaximizeReverse` is removed; the cycle no longer exists.
- Fullscreen is unchanged.

### Stack indicator
- A stacked group shows where the user is in the stack: one mark per window
  in walk order, with the visible window's mark lit. Hidden windows must
  never be invisible to the user.
- The visual layer is never hardcoded, like every other Rubix visual. Where
  and how the marks show is user configurable and hot reloadable: placement
  (which edge of the group's rect, inside the border or in the gap), mark
  shape and size, spacing, colors (from the theme palette), and
  on/off. Follow the conventions of the existing `[indicators]` config.
- The minimap and the map view mark stacked groups.

## Bindings: fallback chains
- A binding may be a list of actions. Rubix runs them in order and stops at
  the first one that applies. Each action reports whether it applied.
- Most actions always apply. `StackNext`/`StackPrev` don't on an unstacked
  group or at the end of the stack.
- This keeps every Rubix function single-purpose; overloading happens in the
  binding, not the function. Example:

  ```toml
  "F14" = ["StackNext", "FocusWindowRight"]
  ```

## Architecture
- Stacking is an override in `apply_layout`, like maximize today: no tree
  surgery, nothing in `src/model/` changes. Unstacking clears a flag.
- Group identity has to survive rotation and swaps, so key the stacked set by
  something stable (for example the group's window set, or a group id if the
  model has one); pick what the code supports and document it.
- Stack order on screen: raise the top window of every visible stacked group.

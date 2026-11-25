# Built-in bar ("the cap") — product and design

Status: design agreed 2026-11-20. Nothing is built yet. Today's `src/bar.rs` is a
131-line placeholder that this replaces. Waybar (`contrib/waybar/`) is deleted
when phase 7 lands.

## Product

### Shape
- The cap is one continuous shape drawn by the compositor along the screen
  edges. Each of the four edges (top, bottom, left, right) is configured on its
  own:
  - `none`: nothing on this edge.
  - `corner`: a lip that runs from an adjacent `full` edge just far enough to
    finish the inner curve, then stops. Valid only next to a `full` edge.
  - `full`: the edge runs its whole length, carries its own module list, and
    reserves screen space.
- Max's default: top `full`, left and right `corner`, bottom `none`. A top+left
  launcher setup is top `full` and left `full`. A bottom bar is bottom `full`.
- Where two `full` edges meet, the screen corner is filled and the inner curve
  wraps around it.
- The inner edge is a rounded curve. By default it sits concentric with the
  window border radius offset by the outer gap, so windows look nested inside
  the cap.
- Every dimension is configurable:
  - each edge's thickness
  - each `corner` lip's length
  - the inner corner radius
  - whether the inner radius follows the windows or is set explicitly
- A `corner` lip reserves nothing; it sits in the outer gap.

### Material
- The cap uses the same material as window decorations: `opacity`,
  `backdrop_blur`, `refract` and `backdrop_tonemap`.
- It is HDR-aware like the windows rather than wrapped as SDR chrome.
- What sits behind the cap is the wallpaper, because it lives in the reserved
  zone and the outer gap. The window backdrop path therefore applies unchanged.
- It is hidden on a monitor while a window on that monitor is fullscreen.

### Modules
- Each monitor has its own module lists, as `[bar.output."<name>"]`. A default
  list covers any monitor that isn't named.
- Every `full` edge has start, center and end slots. These are left/center/right
  on a horizontal edge and top/center/bottom on a vertical one.
- **Native modules:** clock, cpu, memory, network, volume and the minimap.
- **Custom command modules** read waybar's JSON-line protocol (`text`, `tooltip`,
  `class`, `percentage`), so the existing `waStatus`, `vramArbiter` and
  `wearRetrain` scripts run unchanged. They can also emit an optional `menu`
  field; picking an item runs its command. Lua replaces this layer in v2.
- **Tray:** the compositor acts as the StatusNotifierItem host. Tray apps such
  as Teams, Vesktop and gestureControl keep their own menus, which arrive over
  DBus (dbusmenu).
- **Styling** is a fixed set of knobs: font, padding, spacing, an optional pill
  behind each module, and a color mapping for each custom-module `class`.
  Colors come from `rubixTheme`. There is no CSS. Lua takes over in v2.

### Minimap
- Layout ("stacked columns"):
  - each column is a vertical stack of small cells, one per group
  - each stack is offset so the column's active group sits on a shared center
    row, which is therefore exactly what is on screen
  - groups above or below the active one sit above or below it in the stack
  - a frame around the center row marks the visible band
  - a column with a single group is just one dot on the center row
- Depth: by default, as many groups above and below as fit in the bar's
  thickness. A config knob caps it lower. A stack that is cut off fades at its
  tip, meaning there is more.
- Cells:

  | Cell state | Look |
  |---|---|
  | Has windows | filled |
  | Empty | hollow outline |
  | Focused | accent color |
  | Urgent | pulses |

  Window counts and app names go in the tooltip, not the cells.
- Motion uses the same transitions as the windows:
  - a scroll slides that column's stack through the center row
  - a rotate slides the columns sideways, wrapping through the band edges
- On a vertical `full` edge the picture is transposed: columns run along the
  edge and stacks run across it.
- Clicking a cell focuses that group.
- v1 shows one monitor's grid. A view across monitors, or of the whole cube,
  comes later.

### Edge signals
- When a lip is present, the left and right offscreen-column indicators move
  into the lip as a glow on the side that has columns offscreen. This is an
  experiment: if it doesn't read well, we revert to the outer-gap lines.
- The outer-gap lines remain whenever the lip is absent or the cap is off. The
  top and bottom group lines stay where they are.

### Popups
- **Tooltips:** drawn by the compositor, on hover.
- **Drop-down menus:**
  - one menu system drawn by the compositor
  - submenus, separators, check and radio items, icons and disabled items
  - keyboard navigation
  - while open, the menu grabs the pointer and keyboard; a click outside
    dismisses it
  - the tray and custom modules both feed this same menu system
- **Out of v1:** calendar-style or mini-app popups.

## Architecture

### Draw list — frozen for v2; Lua builds these
- A module returns a `BarScene`: a list of keyed items in coordinates local to
  the module.
  - `Shape`: a rect with corner radii and a color, plus an optional material
    flag.
  - `Text`: a shaped run from `text.rs`, with a color.
  - `Icon`: an image handle (tray pixmap, theme icon or file) and a size.
  - `Glow`: a soft edge used by the edge signals and highlights.
- Colors use the existing abs10k convention.
- Each item carries a stable key. The compositor diffs each new scene against
  the last one:
  - an item whose key moved, resized or changed color is tweened to its new
    state
  - a new key fades or slides in
  - a key that is gone fades or slides out
- Optional per-item hints set the duration and curve. Modules describe only the
  current state; animation comes from the diff. This generalizes the indicator
  `LineTween` machinery.
- One backend pass converts a scene into render elements for each renderer
  type. This is the constraint set on 2026-08-22.

### Module trait
- A module reports its size request along the bar's axis, so the same module
  works horizontally and vertically.
- `scene()` returns the module's current `BarScene`.
- `next_tick()` returns an optional deadline for the module's next redraw.
- `event()` receives clicks, scrolls, hovers and menu picks.
- The module receives read-only compositor state: grid, transitions, theme and
  output.

### Repaint scheduler
- Each output gets a calloop timer, set to the earliest `next_tick` across its
  modules.
- Bar damage is tracked separately from window damage, so the clock ticks with
  no client committing anything.

### Popup layer
- An overlay owned by the compositor, drawn above everything else, holding
  tooltips and menus.
- It takes a pointer and keyboard grab while a menu is open.
- Menus come from a single `MenuModel` that the tray (dbusmenu), custom modules
  and later Lua all produce.

### Tray
- **Protocols:** StatusNotifierWatcher plus host over zbus (already a dependency
  through the portal) and a dbusmenu client.
- **Actions:** `Activate`, `SecondaryActivate`, `Scroll`, and the menu.
- **Icons:** from `IconPixmap`, or from `IconName` through an icon-theme lookup.

### Cap rendering
- An SDF shader for the cap outline: the `full` edges, the `corner` lips and the inner
  curve. It extends `RoundShaders`.
- The shader samples the backdrop buffer the same way the window decoration
  material does.

## Phases
Status 2026-11-25: phases 0–8 are done, waybar is deleted, and the bar is the
daily driver. Remaining items are the map extras (close a window from the map,
drag to move) and edit mode.

0. **Freeze review.** Max reviews the draw list and module trait before any
   module code exists.
1. **The cap itself.** Shape, material and HDR, per-output config, and space
   reservation for `full` edges, on any of the four edges. No modules yet.
2. **The module system.** Layout along both axes, the repaint scheduler and the
   scene-diff tween engine, with the clock, cpu and memory modules as the first
   ones.
3. **Minimap and edge signals.**
4. **Interaction and popups.** Hit-testing, tooltips and the menu layer, driven
   first by a test menu.
5. **Remaining modules.** Custom command modules (including `menu`), network and
   volume.
6. **Tray.** SNI, dbusmenu and icons, plugged into the menu layer from phase 4.
7. **Cutover.** A parity pass on DP-3, then waybar is deleted.

## Ownership
- Minimap: Max sets what it shows and how it maps to the grid. Those decisions
  are recorded above. Claude builds the drawing and the animation hookup.

## Map view (phase 8, after the tray)
The minimap expands into a full map: a built-in switcher and launcher that
replaces rofi's Alt+Tab and launcher.
- **Opening:** clicking the minimap or a keybind opens it. It grows out of the
  minimap, the cells tweening up into full panels through the same keyed scene
  engine, and reverses on close.
- **Placement:** it is anchored to the minimap and grows away from the minimap's
  edge, so it works for a minimap on any edge, side or corner. Its size is
  configurable per output.
- **Layout:** the minimap's stacked columns at a readable size. Each group
  panel lists its windows as icon + title, with the focused one highlighted.
  Empty groups are hollow slots, the visible band is framed, and the active row
  sits on the center line.
- **Navigation:**
  - Tab cycles windows most-recent-first, and releasing the modifier commits.
  - The arrow keys switch to spatial navigation, mirroring the grid keybinds:
    left/right between columns, up/down between groups and windows.
  - Committing focuses the window through the normal reveal transition.
  - Recent-first ordering needs a focus history; build it to be shared with v1
    nav-history.
- **Search** works like Max's rofi launcher:
  - typing filters both open windows and launchable apps (desktop entries)
  - open windows rank first, then apps
  - matching windows stay lit in the map and the rest dim
  - Enter focuses the window or launches the app
- **Launching into the highlighted group:** when a launch is committed from
  the map, the highlighted group (a window's group or an empty group) is made
  active first, then the app is spawned, so the new window opens where the
  user was pointing rather than in the previously active group. Explicit
  window placement rules still apply on top.
- **Possible extras:** close a window from the map; pick a window up and drop it
  on another cell to move it.
- **Prerequisites:** icon-theme lookup (built for the tray in phase 6), and
  read-only window titles and app ids from the grid.

## Edit mode (later)
- An in-place layout editor for the bar:
  - drag modules between edges and slots
  - add modules from a palette of known built-ins and defined custom instances
  - remove modules by dragging them off the bar
- The result is written back to the user's `bar.toml` module tables, preserving
  comments and formatting (e.g. with `toml_edit`), so the file stays the single
  source of truth and hand edits keep working.

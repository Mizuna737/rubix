//! The map view: the minimap grown into a full panel that lists every window.
//!
//! It opens from the minimap (a click on its empty area or frame, or the `ToggleMap`
//! keybind), grows away from the edge the minimap sits on, and morphs out of the minimap's
//! cells through the same keyed scene engine the bar uses: a panel's key is its cell's key
//! plus a map namespace, and while the map opens each panel's `AnimHint::from_rect` is the
//! cell's rect. The layout and the navigation rules are pure; the compositor side at the
//! bottom owns the grabs and the commit.

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::bar_geometry::EdgeSide;
use crate::bar_minimap::{layout_cells, palette_color, strip_length, ColumnSnap, Metrics, Snapshot, FRAME_PAD};
use crate::bar_modules::TextMetrics;
use crate::bar_popup::{clamp_into, place_beside, MenuItem, MenuItemKind, MenuOutside, NavKey, PopupColors, MARGIN};
use crate::bar_status::with_user_items;
use crate::bar_scene::{AnimHint, BarScene, FontStyle, ItemKind, LocalRect, Rgba};
use crate::config::{BarMapConfig, BarMapKeys, BarMenuEntry, BarMinimapConfig};
use crate::state::{PointerWarp, RubixState};

const PANEL_W: f32 = 260.0;
const MIN_SCALE: f32 = 0.6;
const PANEL_GAP: f32 = 8.0;
const MAX_PANEL_H: f32 = 0.6;
const PANEL_PAD: f32 = 6.0;
const MAP_PAD: f32 = 10.0;
const MIN_MAP: f32 = 120.0;
const STRIP_GAP: f32 = 8.0;
const STRIP_ENTRY_W: f32 = 220.0;
const STRIP_MIN_ENTRY_W: f32 = 120.0;
const STRIP_SIDE_W: f32 = 240.0;
const FADE: f32 = 0.4;
const MAP_RADIUS: f32 = 12.0;
const PANEL_RADIUS: f32 = 8.0;
const ROW_RADIUS: f32 = 5.0;
const ICON_GAP: f32 = 6.0;
const TILE_RADIUS: f32 = 3.0;
const MIN_TEXT_W: f32 = 24.0;
const ROW_PAD_X: f32 = 6.0;
const ELLIPSIS: &str = "\u{2026}";

const K_PANEL: u64 = 1 << 60;
const K_WIN: u64 = 1 << 59;
const K_MISC: u64 = 1 << 58;
const K_BG: u64 = K_MISC;
const K_FRAME: u64 = K_MISC + 8;
const K_STRIP: u64 = K_MISC + 16;
const K_STRIP_LABEL: u64 = K_MISC + 24;
const K_GROUP_SEL: u64 = K_MISC + 32;
const K_SIDE: u64 = K_MISC + (1 << 40);

const SIDE_GAP: f32 = 4.0;
const SIDE_PAD: f32 = 6.0;
const SIDE_PAD_X: f32 = 8.0;
const SIDE_MARK_W: f32 = 16.0;
const SIDE_ROW_PAD_Y: f32 = 4.0;
const SIDE_SEP_H: f32 = 7.0;

// ---- data ----

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ColData {
    pub id: u32,
    pub active: usize,
    /// Per group, top to bottom: its window ids.
    pub groups: Vec<Vec<u32>>,
}

/// Everything the map reads from the model, as plain ids.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MapData {
    pub cols: Vec<ColData>,
    pub band: Range<usize>,
    pub focus_col: usize,
    /// Fullscreen windows owned by this output, outside the grid.
    pub fullscreen: Vec<u32>,
    pub focused: Option<u32>,
    /// One column slot of the real output (usable width / visible columns, usable height), in pixels.
    pub slot: (f32, f32),
    /// Every tiled window's rect inside its group's slot, as the compositor would tile it
    /// (x, y, w, h). Computed for all groups, on screen or not.
    pub rects: HashMap<u32, [f32; 4]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WindowInfo {
    pub app_id: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MapInputs {
    pub data: MapData,
    pub windows: HashMap<u32, WindowInfo>,
}

/// Reads the grid and window identities of `output` out of the compositor state.
pub(crate) fn collect_inputs(state: &RubixState, output: &str, grid: Option<&crate::model::grid::Monitor>) -> MapInputs {
    let mut windows = HashMap::new();
    let mut note = |id: u32| {
        let (app_id, title) = state.window_identity(id);
        windows.insert(id, WindowInfo { app_id, title });
    };
    let mut data = MapData { focused: state.focused_window_id(), ..MapData::default() };
    if let Some(m) = grid {
        data.band = m.band();
        data.focus_col = m.active_column();
        let slots = m.visible_columns().max(1) as u32;
        if let Some(b) = state.output_bounds_for(m.id) {
            data.slot = ((b.width / slots) as f32, b.height as f32);
        }
        for c in m.columns() {
            let groups: Vec<Vec<u32>> = c.groups().iter().map(|g| g.window_ids()).collect();
            groups.iter().flatten().for_each(|&id| note(id));
            for g in c.groups() {
                data.rects.extend(slot_rects(g.layout.as_ref(), data.slot, state.config.outer_gap, state.config.inner_gap));
            }
            data.cols.push(ColData { id: c.id(), active: c.active_row(), groups });
        }
    }
    let mut full: Vec<u32> = state
        .fullscreen_windows
        .iter()
        .copied()
        .filter(|id| state.windows.contains_key(id))
        .filter(|id| state.fullscreen_output_for(*id).is_some_and(|o| o.name() == output))
        .collect();
    full.sort_unstable();
    full.iter().for_each(|&id| note(id));
    data.fullscreen = full;
    MapInputs { data, windows }
}

/// Where each window of a group's split tree sits inside one column slot, tiled exactly as
/// `Monitor::compute_layout` tiles the active group of a column (the same edge inset and
/// `geometry::compute_layout`), but against a virtual rect at the origin.
pub(crate) fn slot_rects(
    layout: Option<&crate::model::tiling::TilingNode>,
    slot: (f32, f32),
    outer_gap: u32,
    inner_gap: u32,
) -> Vec<(u32, [f32; 4])> {
    use crate::model::geometry::{compute_layout, Rect};
    let Some(layout) = layout else { return Vec::new() };
    let (sw, sh) = (slot.0.max(0.0) as u32, slot.1.max(0.0) as u32);
    let side = outer_gap / 2;
    let bounds = Rect { x: side, y: outer_gap, width: sw.saturating_sub(2 * side), height: sh.saturating_sub(2 * outer_gap) };
    compute_layout(layout, bounds, inner_gap)
        .into_iter()
        .map(|(id, r)| (id, [r.x as f32, r.y as f32, r.width as f32, r.height as f32]))
        .collect()
}

/// A window's slot rect scaled into its group's `panel` on the map.
pub(crate) fn scale_into_panel(panel: LocalRect, slot: (f32, f32), r: [f32; 4]) -> LocalRect {
    let (kx, ky) = (panel.w / slot.0.max(1.0), panel.h / slot.1.max(1.0));
    LocalRect::new(panel.x + r[0] * kx, panel.y + r[1] * ky, (r[2] * kx).max(1.0), (r[3] * ky).max(1.0))
}

/// The slot the panels mimic; a 16:9 stand-in until the output reports one.
fn slot_of(data: &MapData) -> (f32, f32) {
    if data.slot.0 >= 1.0 && data.slot.1 >= 1.0 { data.slot } else { (640.0, 360.0) }
}

// ---- navigation ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    Up,
    Down,
    Left,
    Right,
}

/// The direction from the grid toward the fullscreen strip: the strip sits on the map's far
/// side, away from the edge the minimap is on.
pub(crate) fn strip_dir(side: EdgeSide) -> Dir {
    match side {
        EdgeSide::Top => Dir::Down,
        EdgeSide::Bottom => Dir::Up,
        EdgeSide::Left => Dir::Right,
        EdgeSide::Right => Dir::Left,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loc {
    Tile { c: usize, g: usize, w: usize },
    Full(usize),
}

fn locate(data: &MapData, id: u32) -> Option<Loc> {
    for (c, col) in data.cols.iter().enumerate() {
        for (g, group) in col.groups.iter().enumerate() {
            if let Some(w) = group.iter().position(|&x| x == id) {
                return Some(Loc::Tile { c, g, w });
            }
        }
    }
    data.fullscreen.iter().position(|&x| x == id).map(Loc::Full)
}

/// Where the selection starts when it names nothing: the focused window, else the first one.
pub(crate) fn default_selection(data: &MapData) -> Option<u32> {
    data.focused
        .filter(|&id| locate(data, id).is_some())
        .or_else(|| data.cols.iter().flat_map(|c| c.groups.iter().flatten()).next().copied())
        .or_else(|| data.fullscreen.first().copied())
}

/// Whether a menu entry can be picked: not a separator, and it runs something.
pub(crate) fn entry_selectable(e: &BarMenuEntry) -> bool {
    !e.separator && (e.exec.is_some() || e.exec_off.is_some())
}

/// What the selection rests on: a window rect of the map, an empty group, or a side-panel entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MapSelection {
    Window(u32),
    /// An empty group: (index into `MapData::cols`, row).
    Group(usize, usize),
    Item(usize),
}

impl MapSelection {
    /// The group the selection sits in, as (column, row), for a window or an empty group.
    pub(crate) fn group(self, data: &MapData) -> Option<(usize, usize)> {
        match self {
            MapSelection::Window(id) => match locate(data, id)? {
                Loc::Tile { c, g, .. } => Some((c, g)),
                Loc::Full(_) => None,
            },
            MapSelection::Group(c, r) => Some((c, r)),
            MapSelection::Item(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NavTarget {
    pub sel: MapSelection,
    pub rect: LocalRect,
}

/// Everything the selection can move to, at the rects the map draws: window rects and empty
/// group panels (as far as the grid shows them), the fullscreen strip's entries, the side panel's selectable rows.
pub(crate) fn nav_targets(layout: &MapLayout) -> Vec<NavTarget> {
    let mut out = Vec::new();
    for panel in &layout.panels {
        if !panel.filled {
            if let Some(rect) = panel.rect.clamped_to(&layout.grid) {
                out.push(NavTarget { sel: MapSelection::Group(panel.col, panel.row), rect });
            }
        }
        for row in &panel.rows {
            if let Some(rect) = row.rect.clamped_to(&layout.grid) {
                out.push(NavTarget { sel: MapSelection::Window(row.id), rect });
            }
        }
    }
    for row in layout.strip.iter().flat_map(|s| &s.rows) {
        out.push(NavTarget { sel: MapSelection::Window(row.id), rect: row.rect });
    }
    if let Some(sp) = &layout.side_panel {
        for (i, row) in sp.rows.iter().enumerate().filter(|(_, r)| r.selectable) {
            out.push(NavTarget { sel: MapSelection::Item(i), rect: row.rect });
        }
    }
    out
}

/// The target nearest `cur` in `dir`: its center must lie strictly in the direction's
/// half-plane and no further across than along (a diagonal never beats a straight neighbour); the least distance along the direction wins, then the least offset across it,
/// then the lowest id. `None` when nothing lies that way (no wrap).
pub(crate) fn pick_direction(targets: &[NavTarget], cur: MapSelection, dir: Dir) -> Option<MapSelection> {
    let center = |r: &LocalRect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let (cx, cy) = center(&targets.iter().find(|t| t.sel == cur)?.rect);
    let q = |v: f32| (v * 100.0).round() as i64;
    targets
        .iter()
        .filter(|t| t.sel != cur)
        .filter_map(|t| {
            let (x, y) = center(&t.rect);
            let (dx, dy) = (x - cx, y - cy);
            let (along, across) = match dir {
                Dir::Right => (dx, dy.abs()),
                Dir::Left => (-dx, dy.abs()),
                Dir::Down => (dy, dx.abs()),
                Dir::Up => (-dy, dx.abs()),
            };
            (q(along) > 0 && q(along) >= q(across)).then_some((q(along), q(across), t.sel))
        })
        .min()
        .map(|(_, _, sel)| sel)
}

/// A raw key as the grab delivers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapKey {
    Nav(NavKey),
    Char(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapCommand {
    Move(Dir),
    Commit,
    Close,
    StartSearch,
    EndSearch,
    SearchChar(char),
    None,
}

/// What a key means under a key scheme, given whether search mode is active.
pub(crate) fn map_command(keys: BarMapKeys, searching: bool, key: MapKey) -> MapCommand {
    match key {
        MapKey::Nav(NavKey::Up) => MapCommand::Move(Dir::Up),
        MapKey::Nav(NavKey::Down) => MapCommand::Move(Dir::Down),
        MapKey::Nav(NavKey::Left) => MapCommand::Move(Dir::Left),
        MapKey::Nav(NavKey::Right) => MapCommand::Move(Dir::Right),
        MapKey::Nav(NavKey::Enter) => if searching { MapCommand::EndSearch } else { MapCommand::Commit },
        MapKey::Nav(NavKey::Escape) => if searching { MapCommand::EndSearch } else { MapCommand::Close },
        MapKey::Char(c) => match keys {
            BarMapKeys::Arrows => MapCommand::SearchChar(c),
            BarMapKeys::Vim if searching => MapCommand::SearchChar(c),
            BarMapKeys::Vim => match c {
                'h' => MapCommand::Move(Dir::Left),
                'j' => MapCommand::Move(Dir::Down),
                'k' => MapCommand::Move(Dir::Up),
                'l' => MapCommand::Move(Dir::Right),
                '/' => MapCommand::StartSearch,
                _ => MapCommand::None,
            },
        },
    }
}

// ---- layout ----

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowLayout {
    pub id: u32,
    pub rect: LocalRect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelLayout {
    /// The matching minimap cell's key.
    pub key: u64,
    pub rect: LocalRect,
    pub filled: bool,
    /// Where the group sits in `MapData::cols`.
    pub col: usize,
    pub row: usize,
    pub fade: f32,
    pub rows: Vec<RowLayout>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StripLayout {
    pub rect: LocalRect,
    pub label: LocalRect,
    pub rows: Vec<RowLayout>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MapLayout {
    pub rect: LocalRect,
    /// Where the columns are drawn and clipped.
    pub grid: LocalRect,
    pub scale: f32,
    pub panels: Vec<PanelLayout>,
    pub frame: Option<LocalRect>,
    pub strip: Option<StripLayout>,
    /// Columns cut off before the first and after the last shown one.
    pub clipped: (bool, bool),
    /// The minimap's menu items, beside the map.
    pub side_panel: Option<SidePanel>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SideRow {
    pub rect: LocalRect,
    pub selectable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SidePanel {
    pub rect: LocalRect,
    /// Which way from the map the panel sits (Left or Right).
    pub dir: Dir,
    pub items: Vec<MenuItem>,
    /// One per item, same order.
    pub rows: Vec<SideRow>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MapHit {
    Row(u32),
    /// An empty group's panel: (column, row).
    Group(usize, usize),
    /// A selectable row of the side panel: index into the minimap's menu entries.
    Item(usize),
    Inside,
    Outside,
}

impl MapLayout {
    pub(crate) fn hit(&self, x: f32, y: f32) -> MapHit {
        let inside = |r: &LocalRect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        if let Some(sp) = self.side_panel.as_ref().filter(|sp| inside(&sp.rect)) {
            return sp.rows.iter().position(|r| r.selectable && inside(&r.rect)).map_or(MapHit::Inside, MapHit::Item);
        }
        if !inside(&self.rect) {
            return MapHit::Outside;
        }
        for panel in &self.panels {
            for row in &panel.rows {
                if row.rect.clamped_to(&self.grid).is_some_and(|r| inside(&r)) {
                    return MapHit::Row(row.id);
                }
            }
        }
        for panel in self.panels.iter().filter(|p| !p.filled) {
            if panel.rect.clamped_to(&self.grid).is_some_and(|r| inside(&r)) {
                return MapHit::Group(panel.col, panel.row);
            }
        }
        if let Some(row) = self.strip.iter().flat_map(|s| &s.rows).find(|r| inside(&r.rect)) {
            return MapHit::Row(row.id);
        }
        MapHit::Inside
    }
}

pub(crate) struct LayoutParams<'a> {
    pub data: &'a MapData,
    pub selected: Option<u32>,
    /// A selected empty group, which then anchors the column window instead of `selected`.
    pub group: Option<(usize, usize)>,
    pub anchor: LocalRect,
    pub side: EdgeSide,
    pub out: (f32, f32),
    pub cfg: &'a BarMapConfig,
}

/// The `shown` columns to draw out of `n`, around `anchor`, clamped to the ends.
pub(crate) fn col_window(n: usize, shown: usize, anchor: usize) -> Range<usize> {
    let shown = shown.clamp(1, n.max(1)).min(n);
    let start = anchor.saturating_sub(shown / 2).min(n - shown);
    start..start + shown
}

/// Which `cap` of `n` rows to draw, keeping the selected one in view.
pub(crate) fn visible_range(n: usize, cap: usize, selected: Option<usize>) -> Range<usize> {
    let cap = cap.max(1);
    if n <= cap {
        return 0..n;
    }
    let s = selected.unwrap_or(0).min(n - 1);
    let start = if s >= cap { s + 1 - cap } else { 0 };
    start..start + cap
}

/// Where the map sits: grows away from the minimap's edge, centered on the minimap along it,
/// kept on the output.
pub(crate) fn place_map(anchor: LocalRect, side: EdgeSide, size: (f32, f32), out: (f32, f32)) -> LocalRect {
    let (w, h) = size;
    let (x, y) = place_beside(anchor, side, w, h, true);
    let (x, y) = clamp_into(x, y, w, h, out);
    LocalRect::new(x, y, w, h)
}

pub(crate) fn layout_map(p: &LayoutParams) -> MapLayout {
    let (ow, oh) = p.out;
    let fit = |want: f32, avail: f32| want.min(avail - 2.0 * MARGIN).max(MIN_MAP.min(avail - 2.0 * MARGIN)).max(1.0);
    let w = fit(p.cfg.width.unwrap_or(ow * 0.6), ow);
    let h = fit(p.cfg.height.unwrap_or(oh * 0.5), oh);
    let rect = place_map(p.anchor, p.side, (w, h), p.out);
    let inner = LocalRect::new(rect.x + MAP_PAD, rect.y + MAP_PAD, (rect.w - 2.0 * MAP_PAD).max(1.0), (rect.h - 2.0 * MAP_PAD).max(1.0));
    let row_base = p.cfg.row_height;
    let dir = strip_dir(p.side);
    let sel = p.selected.and_then(|id| locate(p.data, id));

    let (grid, strip_rect) = if p.data.fullscreen.is_empty() {
        (inner, None)
    } else {
        match dir {
            Dir::Down | Dir::Up => {
                let t = (row_base * 2.0 + 2.0 * PANEL_PAD).min(inner.h / 2.0);
                let rest = (inner.h - t - STRIP_GAP).max(1.0);
                if dir == Dir::Down {
                    (LocalRect::new(inner.x, inner.y, inner.w, rest), Some(LocalRect::new(inner.x, inner.y + inner.h - t, inner.w, t)))
                } else {
                    (LocalRect::new(inner.x, inner.y + t + STRIP_GAP, inner.w, rest), Some(LocalRect::new(inner.x, inner.y, inner.w, t)))
                }
            }
            Dir::Left | Dir::Right => {
                let t = STRIP_SIDE_W.min(inner.w / 3.0);
                let rest = (inner.w - t - STRIP_GAP).max(1.0);
                if dir == Dir::Right {
                    (LocalRect::new(inner.x, inner.y, rest, inner.h), Some(LocalRect::new(inner.x + inner.w - t, inner.y, t, inner.h)))
                } else {
                    (LocalRect::new(inner.x + t + STRIP_GAP, inner.y, rest, inner.h), Some(LocalRect::new(inner.x, inner.y, t, inner.h)))
                }
            }
        }
    };

    let mut layout = MapLayout { rect, grid, scale: 1.0, panels: Vec::new(), frame: None, strip: None, clipped: (false, false), side_panel: None };
    layout_grid(p, &mut layout, sel);
    layout.strip = strip_rect.map(|r| layout_strip(p, r, dir, sel));
    layout
}

/// Which side of the screen the panel goes on: away from the center, right when equal.
fn side_dir(map: LocalRect, out_w: f32) -> Dir {
    if map.x + map.w / 2.0 < out_w / 2.0 { Dir::Left } else { Dir::Right }
}

/// The user's menu items as a narrow list attached to the map, kept on the output.
pub(crate) fn layout_side_panel(
    map: LocalRect,
    user: &[BarMenuEntry],
    out: (f32, f32),
    measure: &dyn Fn(&str) -> (f32, f32),
) -> Option<SidePanel> {
    if user.is_empty() {
        return None;
    }
    let items = with_user_items(Vec::new(), user);
    let row_h = measure("Ag").1 + 2.0 * SIDE_ROW_PAD_Y;
    let text_w = items.iter().map(|i| measure(&i.label).0).fold(0.0_f32, f32::max);
    let w = text_w + 2.0 * SIDE_PAD_X + SIDE_MARK_W;
    let heights: Vec<f32> = items.iter().map(|i| if i.kind == MenuItemKind::Separator { SIDE_SEP_H } else { row_h }).collect();
    let h = heights.iter().sum::<f32>() + 2.0 * SIDE_PAD;
    let dir = side_dir(map, out.0);
    let x = if dir == Dir::Right { map.x + map.w + SIDE_GAP } else { map.x - SIDE_GAP - w };
    let (x, y) = clamp_into(x, map.y, w, h, out);
    let mut row_y = y + SIDE_PAD;
    let rows = items
        .iter()
        .zip(&heights)
        .map(|(item, &rh)| {
            let rect = LocalRect::new(x, row_y, w, rh);
            row_y += rh;
            SideRow { rect, selectable: item.enabled && item.kind != MenuItemKind::Separator }
        })
        .collect();
    Some(SidePanel { rect: LocalRect::new(x, y, w, h), dir, items, rows })
}

fn layout_grid(p: &LayoutParams, layout: &mut MapLayout, sel: Option<Loc>) {
    let data = p.data;
    let n = data.cols.len();
    if n == 0 {
        return;
    }
    let grid = layout.grid;
    let avail_w = (grid.w - 2.0 * FRAME_PAD).max(1.0);
    let cap = p.cfg.max_columns.unwrap_or(n).clamp(1, n);
    let fit_scale = ((avail_w + PANEL_GAP) / cap as f32 - PANEL_GAP) / PANEL_W;
    let scale = fit_scale.clamp(MIN_SCALE, 1.0);
    let panel_w = PANEL_W * scale;
    let cols_fit = (((avail_w + PANEL_GAP) / (panel_w + PANEL_GAP)).floor() as usize).clamp(1, cap);
    let sel_cell = p.group.filter(|&(c, r)| data.cols.get(c).is_some_and(|col| r < col.groups.len())).or(match sel {
        Some(Loc::Tile { c, g, .. }) => Some((c, g)),
        _ => None,
    });
    let anchor_col = sel_cell.map_or(data.focus_col, |(c, _)| c).min(n - 1);
    let range = col_window(n, cols_fit, anchor_col);

    let slot = slot_of(data);
    let aspect = slot.1 / slot.0;
    let panel_h = (panel_w * aspect).min(((grid.h - 2.0 * FRAME_PAD) * MAX_PANEL_H).max(1.0));
    let panel_w = panel_h / aspect;
    let scale = (panel_w / PANEL_W).clamp(MIN_SCALE, 1.0);
    let m = Metrics { along: panel_w, across: panel_h, gap: PANEL_GAP, extent: grid.h, max_depth: None };
    let depth = m.depth_limit() as i64;

    let columns: Vec<ColumnSnap> = data.cols[range.clone()]
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let mut active = col.active.min(col.groups.len().saturating_sub(1));
            if let Some((_, sg)) = sel_cell.filter(|(sc, _)| *sc == range.start + i) {
                if (sg as i64 - active as i64).abs() > depth {
                    active = sg;
                }
            }
            ColumnSnap { id: col.id, filled: col.groups.iter().map(|g| !g.is_empty()).collect(), active }
        })
        .collect();
    let band = data.band.start.max(range.start)..data.band.end.min(range.end);
    let snap = Snapshot {
        columns,
        band: if band.start < band.end { band.start - range.start..band.end - range.start } else { 0..0 },
        focus_col: 0,
    };
    let total = strip_length(range.len(), &m);
    let x0 = grid.x + ((grid.w - total) / 2.0).max(0.0);
    layout.scale = scale;
    layout.clipped = (range.start > 0, range.end < n);

    for cell in layout_cells(&snap, &m) {
        let col_idx = range.start + cell.col;
        let col = &data.cols[col_idx];
        let row = (cell.key & 0xF_FFFF) as usize;
        let group = &col.groups[row];
        let rect = LocalRect::new(x0 + cell.along, grid.y + cell.across, panel_w, panel_h);
        let mut fade = if cell.tip { FADE } else { 1.0 };
        if (cell.col == 0 && layout.clipped.0) || (cell.col + 1 == range.len() && layout.clipped.1) {
            fade = fade.min(FADE);
        }
        let rows = group
            .iter()
            .map(|&id| RowLayout { id, rect: scale_into_panel(rect, slot, data.rects.get(&id).copied().unwrap_or([0.0, 0.0, slot.0, slot.1])) })
            .collect();
        layout.panels.push(PanelLayout { key: cell.key, rect, filled: !group.is_empty(), col: col_idx, row, fade, rows });
    }

    if !snap.band.is_empty() {
        let along = x0 + FRAME_PAD + snap.band.start as f32 * (panel_w + PANEL_GAP) - FRAME_PAD;
        let a_len = snap.band.len() as f32 * panel_w + (snap.band.len() - 1) as f32 * PANEL_GAP + 2.0 * FRAME_PAD;
        layout.frame = Some(LocalRect::new(along, grid.y + m.center_across() - FRAME_PAD, a_len, panel_h + 2.0 * FRAME_PAD));
    }
}

fn layout_strip(p: &LayoutParams, rect: LocalRect, dir: Dir, sel: Option<Loc>) -> StripLayout {
    let row_h = p.cfg.row_height;
    let full = &p.data.fullscreen;
    let label = LocalRect::new(rect.x + PANEL_PAD, rect.y + PANEL_PAD, (rect.w - 2.0 * PANEL_PAD).max(1.0), row_h);
    let sel_idx = match sel {
        Some(Loc::Full(i)) => Some(i),
        _ => None,
    };
    let rows = match dir {
        Dir::Up | Dir::Down => {
            let avail = (rect.w - 2.0 * PANEL_PAD).max(1.0);
            let fit = (((avail + STRIP_GAP) / (STRIP_MIN_ENTRY_W + STRIP_GAP)).floor() as usize).max(1);
            let shown = visible_range(full.len(), fit, sel_idx);
            let count = shown.len().max(1) as f32;
            let w = (((avail + STRIP_GAP) / count) - STRIP_GAP).min(STRIP_ENTRY_W).max(1.0);
            shown
                .clone()
                .enumerate()
                .map(|(i, fi)| RowLayout {
                    id: full[fi],
                    rect: LocalRect::new(label.x + i as f32 * (w + STRIP_GAP), label.y + label.h, w, row_h),
                })
                .collect()
        }
        Dir::Left | Dir::Right => {
            let avail = (rect.h - 2.0 * PANEL_PAD - label.h).max(1.0);
            let fit = ((avail / row_h).floor() as usize).max(1);
            let shown = visible_range(full.len(), fit, sel_idx);
            shown
                .clone()
                .enumerate()
                .map(|(i, fi)| RowLayout {
                    id: full[fi],
                    rect: LocalRect::new(label.x, label.y + label.h + i as f32 * row_h, label.w, row_h),
                })
                .collect()
        }
    };
    StripLayout { rect, label, rows }
}

// ---- text ----

/// `text` cut with an ellipsis so it measures no wider than `max_w`.
pub(crate) fn truncate_to(text: &str, max_w: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= max_w {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let build = |n: usize| {
        let mut s: String = chars[..n].iter().collect();
        s.truncate(s.trim_end().len());
        s.push_str(ELLIPSIS);
        s
    };
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&build(mid)) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    build(lo)
}

fn row_label(info: Option<&WindowInfo>) -> String {
    let non_empty = |s: &Option<String>| s.as_deref().filter(|s| !s.is_empty()).map(str::to_owned);
    info.and_then(|i| non_empty(&i.title).or_else(|| non_empty(&i.app_id))).unwrap_or_else(|| "Untitled".to_owned())
}

thread_local! {
    static ICONS: std::cell::RefCell<HashMap<String, Option<u64>>> = std::cell::RefCell::new(HashMap::new());
}

/// The icon-theme icon for an app id, looked up once per id.
fn app_icon(app_id: &str) -> Option<u64> {
    if app_id.is_empty() {
        return None;
    }
    ICONS.with(|cache| {
        if let Some(found) = cache.borrow().get(app_id) {
            return *found;
        }
        let lower = app_id.to_lowercase();
        let found = [app_id, lower.as_str()]
            .into_iter()
            .find_map(|name| crate::bar_tray::menu_icon(Some(name), None))
            .map(|icon| icon.0);
        cache.borrow_mut().insert(app_id.to_owned(), found);
        found
    })
}

// ---- scenes ----

pub(crate) struct SceneParams<'a> {
    pub layout: &'a MapLayout,
    pub data: &'a MapData,
    pub windows: &'a HashMap<u32, WindowInfo>,
    pub selected: Option<u32>,
    /// The highlighted side-panel entry; the window highlight is off while it is set.
    pub panel_sel: Option<usize>,
    /// The highlighted empty group (column, row); the window highlight is off while it is set.
    pub group_sel: Option<(usize, usize)>,
    pub anchor: LocalRect,
    /// The minimap's cells, output-local, keyed like `PanelLayout::key`.
    pub cells: &'a [(u64, LocalRect)],
    pub colors: &'a PopupColors,
    pub focus: Rgba,
    pub minimap: &'a BarMinimapConfig,
    pub cfg: &'a BarMapConfig,
    /// The map is still growing out of the minimap: panels carry their `from_rect`.
    pub opening: bool,
    pub text: &'a dyn TextMetrics,
}

fn alpha(mut c: Rgba, a: f32) -> Rgba {
    c[3] *= a;
    c
}

fn cell_rect(cells: &[(u64, LocalRect)], key: u64, fallback: LocalRect) -> LocalRect {
    cells.iter().find(|(k, _)| *k == key).map_or(fallback, |(_, r)| *r)
}

fn panel_kind(panel: &PanelLayout, colors: &PopupColors) -> ItemKind {
    if panel.filled {
        ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.text, 0.10 * panel.fade), nits: None }
    } else {
        ItemKind::Outline { radii: [PANEL_RADIUS; 4], color: alpha(colors.text, 0.4 * panel.fade), width: 1.0, nits: None }
    }
}

fn background(scene: &mut BarScene, key: u64, rect: LocalRect, colors: &PopupColors, hint: AnimHint) {
    scene.push_hinted(key, rect, ItemKind::Shape { radii: [MAP_RADIUS; 4], color: colors.surface, nits: None }, hint);
    scene.push_hinted(key + 1, rect, ItemKind::Outline { radii: [MAP_RADIUS; 4], color: colors.border, width: 1.0, nits: None }, hint);
}

pub(crate) fn map_scene(p: &SceneParams) -> BarScene {
    let colors = p.colors;
    let layout = p.layout;
    let mut scene = BarScene::default();
    let grow = |from: LocalRect| {
        if p.opening {
            AnimHint { from_rect: Some(from), from_alpha: Some(0.0), ..AnimHint::default() }
        } else {
            AnimHint::default()
        }
    };
    background(&mut scene, K_BG, layout.rect, colors, grow(p.anchor));

    let mut grid = BarScene::default();
    for panel in &layout.panels {
        let hint = if p.opening {
            AnimHint { from_rect: Some(cell_rect(p.cells, panel.key, p.anchor)), from_alpha: Some(0.5), ..AnimHint::default() }
        } else {
            AnimHint::default()
        };
        grid.push_hinted(K_PANEL | panel.key, panel.rect, panel_kind(panel, colors), hint);
    }
    if let Some(panel) = layout.panels.iter().find(|pn| !pn.filled && p.group_sel == Some((pn.col, pn.row))) {
        grid.push_hinted(
            K_GROUP_SEL,
            panel.rect,
            ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.accent, 0.35 * panel.fade), nits: None },
            AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() },
        );
    }
    if let Some(frame) = layout.frame {
        grid.push(K_FRAME, frame, ItemKind::Outline { radii: [FRAME_PAD + 1.0; 4], color: colors.text, width: 1.0, nits: p.minimap.band_nits });
    }
    for panel in &layout.panels {
        for row in &panel.rows {
            window_row(&mut grid, p, row, panel.fade, layout.scale, true);
        }
    }
    grid.clip_to(&layout.grid);
    scene.items.extend(grid.items);

    if let Some(strip) = &layout.strip {
        let mut s = BarScene::default();
        s.push_hinted(
            K_STRIP,
            strip.rect,
            ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.text, 0.10), nits: None },
            grow(p.anchor),
        );
        let font = FontStyle { family: colors.font.family.clone(), size: colors.font.size };
        let label = "Fullscreen";
        let (lw, lh) = p.text.measure(label, &font);
        s.push(
            K_STRIP_LABEL,
            LocalRect::new(strip.label.x + ROW_PAD_X, strip.label.y + (strip.label.h - lh) / 2.0, lw, lh),
            ItemKind::Text { text: label.to_owned(), font, color: colors.muted },
        );
        for row in &strip.rows {
            window_row(&mut s, p, row, 1.0, 1.0, false);
        }
        s.clip_to(&strip.rect);
        scene.items.extend(s.items);
    }
    if let Some(sp) = &layout.side_panel {
        side_panel_scene(&mut scene, sp, p, grow(p.anchor));
    }
    scene
}

fn side_panel_scene(scene: &mut BarScene, sp: &SidePanel, p: &SceneParams, hint: AnimHint) {
    let colors = p.colors;
    background(scene, K_SIDE, sp.rect, colors, hint);
    let line_h = p.text.measure("Ag", &colors.font).1;
    if let Some(r) = p.panel_sel.and_then(|i| sp.rows.get(i)).map(|r| r.rect) {
        scene.push_hinted(
            K_SIDE + 2,
            LocalRect::new(r.x + 3.0, r.y, r.w - 6.0, r.h),
            ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(colors.accent, 0.35), nits: None },
            AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() },
        );
    }
    for (i, (item, row)) in sp.items.iter().zip(&sp.rows).enumerate() {
        let (key, r) = (K_SIDE + 16 + i as u64 * 4, row.rect);
        if item.kind == MenuItemKind::Separator {
            scene.push(
                key,
                LocalRect::new(r.x + SIDE_PAD_X, r.y + r.h / 2.0, r.w - 2.0 * SIDE_PAD_X, 1.0),
                ItemKind::Shape { radii: [0.0; 4], color: alpha(colors.border, 0.6), nits: None },
            );
            continue;
        }
        let color = if item.enabled { colors.text } else { colors.muted };
        let y = r.y + (r.h - line_h) / 2.0;
        if item.kind == (MenuItemKind::Check { checked: true }) {
            let mark = "\u{2713}";
            let (mw, mh) = p.text.measure(mark, &colors.font);
            scene.push(key + 1, LocalRect::new(r.x + SIDE_PAD_X, y, mw, mh), ItemKind::Text { text: mark.to_owned(), font: colors.font.clone(), color });
        }
        let (lw, lh) = p.text.measure(&item.label, &colors.font);
        scene.push(
            key,
            LocalRect::new(r.x + SIDE_PAD_X + SIDE_MARK_W, y, lw, lh),
            ItemKind::Text { text: item.label.clone(), font: colors.font.clone(), color },
        );
    }
}

fn window_row(scene: &mut BarScene, p: &SceneParams, row: &RowLayout, fade: f32, scale: f32, tile: bool) {
    let colors = p.colors;
    let base = K_WIN | ((row.id as u64) << 4);
    let r = row.rect;
    let focused = p.data.focused == Some(row.id);
    if tile {
        scene.push(
            base | 4,
            LocalRect::new(r.x + 1.0, r.y + 1.0, (r.w - 2.0).max(1.0), (r.h - 2.0).max(1.0)),
            ItemKind::Shape { radii: [TILE_RADIUS; 4], color: alpha(colors.text, 0.12 * fade), nits: None },
        );
    }
    if focused {
        scene.push(
            base | 3,
            LocalRect::new(r.x, r.y + 1.0, r.w, r.h - 2.0),
            ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(p.focus, 0.28 * fade), nits: p.minimap.focus_nits },
        );
    }
    if p.selected == Some(row.id) {
        scene.push_hinted(
            base | 2,
            LocalRect::new(r.x, r.y + 1.0, r.w, r.h - 2.0),
            ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(colors.accent, 0.35 * fade), nits: None },
            AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() },
        );
    }
    let plan = plan_row(r, p.windows.get(&row.id), scale, p.cfg.icon_size, colors, p.text);
    if let Some((key, rect, size)) = plan.icon {
        scene.push(base | 1, rect, ItemKind::Icon { image: key, size });
    }
    if let Some((label, rect, font)) = plan.text {
        let color = if focused { p.focus } else { colors.text };
        scene.push(base, rect, ItemKind::Text { text: label, font, color: alpha(color, fade) });
    }
}

struct RowPlan {
    icon: Option<(u64, LocalRect, f32)>,
    text: Option<(String, LocalRect, FontStyle)>,
    /// The whole title is on screen, untruncated.
    complete: bool,
}

/// What a window rect shows: its icon and title when they fit, the title cut with an ellipsis
/// or dropped when the rect is too small.
fn plan_row(r: LocalRect, info: Option<&WindowInfo>, scale: f32, icon_size: f32, colors: &PopupColors, text: &dyn TextMetrics) -> RowPlan {
    let icon_size = (icon_size * scale).min(r.h - 2.0).max(1.0);
    let mut x = r.x + ROW_PAD_X;
    let mut icon = None;
    if r.w >= icon_size + 2.0 * ROW_PAD_X && r.h >= icon_size + 2.0 {
        if let Some(key) = info.and_then(|i| i.app_id.as_deref()).and_then(app_icon) {
            icon = Some((key, LocalRect::new(x, r.y + (r.h - icon_size) / 2.0, icon_size, icon_size), icon_size));
            x += icon_size + ICON_GAP;
        }
    }
    let font = FontStyle { family: colors.font.family.clone(), size: colors.font.size * scale };
    let max_w = r.x + r.w - ROW_PAD_X - x;
    let full = row_label(info);
    let (_, th) = text.measure(&full, &font);
    if max_w < MIN_TEXT_W || th > r.h {
        return RowPlan { icon, text: None, complete: false };
    }
    let label = truncate_to(&full, max_w, &|t| text.measure(t, &font).0);
    let (tw, th) = text.measure(&label, &font);
    let complete = label == full;
    RowPlan { icon, text: Some((label, LocalRect::new(x, r.y + (r.h - th) / 2.0, tw, th), font)), complete }
}

/// The hover tooltip body for a window whose title is truncated or hidden: full title, then app id.
fn tip_body(info: Option<&WindowInfo>) -> String {
    let title = row_label(info);
    match info.and_then(|i| i.app_id.as_deref()).filter(|a| !a.is_empty() && *a != title) {
        Some(app) => format!("{title}\n{app}"),
        None => title,
    }
}

/// The map folding back into the minimap: the background and every panel shrink to their
/// cell's rect and fade, on the same timing as the way out.
pub(crate) fn closing_scene(last: &MapLayout, anchor: LocalRect, cells: &[(u64, LocalRect)], colors: &PopupColors) -> BarScene {
    let gone = AnimHint { to_alpha: Some(0.0), ..AnimHint::default() };
    let mut scene = BarScene::default();
    background(&mut scene, K_BG, anchor, colors, gone);
    if last.side_panel.is_some() {
        background(&mut scene, K_SIDE, anchor, colors, gone);
    }
    for panel in &last.panels {
        scene.push_hinted(K_PANEL | panel.key, cell_rect(cells, panel.key, anchor), panel_kind(panel, colors), gone);
    }
    scene
}

// ---- state ----

pub(crate) struct MapState {
    pub output: String,
    /// The output's origin in global coordinates.
    pub origin: (f64, f64),
    /// The minimap module's rect when the map opened: what a click on the minimap is matched against.
    pub anchor: LocalRect,
    pub side: EdgeSide,
    pub selected: Option<u32>,
    pub opened: Instant,
    pub closing: Option<Instant>,
    /// From the last step; hit-testing and keys read these.
    pub layout: Option<MapLayout>,
    pub data: MapData,
    /// The window rect the pointer rests on, and since when (tooltip delay).
    pub hover: Option<(u32, Instant)>,
    /// From the last step: the hovered window's full title, set only when the rect cuts it.
    pub tip: Option<(LocalRect, String)>,
    /// The minimap's menu entries, shown in the side panel; synced from the config each step.
    pub user: Vec<BarMenuEntry>,
    /// The highlighted side-panel entry. While set, the keyboard navigates the panel.
    pub panel_sel: Option<usize>,
    /// The selected empty group (column, row); the selection is this, `panel_sel` or `selected`, in that order.
    pub group_sel: Option<(usize, usize)>,
    /// From the config, refreshed each step.
    pub keys: BarMapKeys,
    /// Search mode (8b): printable keys go to `search_input`.
    pub searching: bool,
    /// The status probes have been started for this opening.
    pub probed: bool,
}

impl MapState {
    pub(crate) fn selection(&self) -> Option<MapSelection> {
        self.panel_sel
            .map(MapSelection::Item)
            .or(self.group_sel.map(|(c, r)| MapSelection::Group(c, r)))
            .or(self.selected.map(MapSelection::Window))
    }

    fn select(&mut self, sel: MapSelection) {
        (self.panel_sel, self.group_sel) = (None, None);
        match sel {
            MapSelection::Window(id) => self.selected = Some(id),
            MapSelection::Group(c, r) => self.group_sel = Some((c, r)),
            MapSelection::Item(i) => self.panel_sel = Some(i),
        }
    }
}

pub(crate) struct StepInputs<'a> {
    pub inputs: &'a MapInputs,
    pub anchor: LocalRect,
    pub side: EdgeSide,
    pub cells: &'a [(u64, LocalRect)],
    pub minimap: &'a BarMinimapConfig,
    pub cfg: &'a BarMapConfig,
    pub menu: &'a [BarMenuEntry],
    pub colors: &'a PopupColors,
    pub palette: &'a crate::bar_modules::BarPalette,
    pub text: &'a dyn TextMetrics,
    pub out: (f32, f32),
    pub now: Instant,
    pub duration: Duration,
}

/// Rebuilds the map's scene for this frame. `None` once a closing map has finished folding away.
pub(crate) fn step_map(map: &mut MapState, s: &StepInputs) -> Option<BarScene> {
    map.data = s.inputs.data.clone();
    if let Some(closed) = map.closing {
        map.hover = None;
        map.tip = None;
        if s.now >= closed + s.duration {
            return None;
        }
        let last = map.layout.as_ref()?;
        return Some(closing_scene(last, s.anchor, s.cells, s.colors));
    }
    if map.selected.is_none_or(|id| locate(&map.data, id).is_none()) {
        map.selected = default_selection(&map.data);
    }
    map.keys = s.cfg.keys;
    if map.user.as_slice() != s.menu {
        map.user = s.menu.to_vec();
    }
    if !map.probed {
        map.probed = true;
        map.user.iter().for_each(BarMenuEntry::probe);
    }
    if map.group_sel.is_some_and(|(c, r)| map.data.cols.get(c).and_then(|col| col.groups.get(r)).is_none_or(|g| !g.is_empty())) {
        map.group_sel = None;
    }
    if map.panel_sel.is_some_and(|i| !map.user.get(i).is_some_and(entry_selectable)) {
        map.panel_sel = None;
    }
    let mut layout = layout_map(&LayoutParams {
        data: &map.data,
        selected: map.selected,
        group: map.group_sel,
        anchor: s.anchor,
        side: s.side,
        out: s.out,
        cfg: s.cfg,
    });
    layout.side_panel = layout_side_panel(layout.rect, &map.user, s.out, &|t| s.text.measure(t, &s.colors.font));
    let scene = map_scene(&SceneParams {
        layout: &layout,
        data: &map.data,
        windows: &s.inputs.windows,
        selected: if map.panel_sel.is_some() || map.group_sel.is_some() { None } else { map.selected },
        panel_sel: map.panel_sel,
        group_sel: map.group_sel,
        anchor: s.anchor,
        cells: s.cells,
        colors: s.colors,
        focus: palette_color(s.minimap.focus_color, s.palette),
        minimap: s.minimap,
        cfg: s.cfg,
        opening: s.now < map.opened + s.duration,
        text: s.text,
    });
    map.tip = map.hover.and_then(|(id, _)| {
        let (_, rect) = layout.panels.iter().flat_map(|p| &p.rows).find(|r| r.id == id).map(|r| (r.id, r.rect))?;
        let rect = rect.clamped_to(&layout.grid)?;
        let info = s.inputs.windows.get(&id);
        let plan = plan_row(rect, info, layout.scale, s.cfg.icon_size, s.colors, s.text);
        (!plan.complete).then(|| (rect, tip_body(info)))
    });
    map.layout = Some(layout);
    Some(scene)
}

/// What the map commits to once its grabs are released.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CommitTarget {
    Window(u32),
    /// An empty group on `output`: (column index, row).
    Group { output: String, col: usize, row: usize },
}

// ---- compositor side ----

const BTN_LEFT: u32 = 0x110;

impl RubixState {
    /// Open and not already folding away: the map owns the keyboard and pointer.
    pub(crate) fn map_is_open(&self) -> bool {
        self.bar_runtime.popup.map.as_ref().is_some_and(|m| m.closing.is_none())
    }

    /// The `ToggleMap` keybind: close the map, or open it on the active output's first minimap.
    pub(crate) fn toggle_map(&mut self) {
        if self.map_is_open() {
            self.menu_close();
            self.menu_release_grabs();
            return;
        }
        let Some(output) = self.active_monitor_output() else { return };
        let Some(geo) = self.space.output_geometry(&output) else { return };
        let name = output.name();
        let Some((anchor, side)) = self.bar_runtime.minimap_anchor(&name) else { return };
        self.open_map(&name, (geo.loc.x as f64, geo.loc.y as f64), anchor, side);
    }

    /// Open the map on `output`, grown from the minimap at `anchor`, and take the pointer and keyboard.
    pub(crate) fn open_map(&mut self, output: &str, origin: (f64, f64), anchor: LocalRect, side: EdgeSide) {
        use smithay::input::{keyboard::GrabStartData as KeyboardStart, pointer::Focus, pointer::GrabStartData as PointerStart};
        use smithay::utils::{Point, SERIAL_COUNTER};
        if self.map_is_open() || self.menu_is_open() {
            return;
        }
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard()) else { return };
        // Start on the model's active slot: the focused window, or the active
        // group itself when that group is empty.
        let empty_active = self
            .space
            .outputs()
            .find(|o| o.name() == output)
            .and_then(|o| o.user_data().get::<crate::state::MonitorId>().map(|m| m.0))
            .and_then(|id| self.workspace.monitor(id))
            .and_then(|m| {
                let col = m.active_column();
                let row = m.columns().get(col)?.active_row();
                let empty = m.columns()[col].groups().get(row)?.window_ids().is_empty();
                empty.then_some((col, row))
            });
        let selected = if empty_active.is_some() { None } else { self.focused_window_id() };
        let popup = &mut self.bar_runtime.popup;
        popup.hover = None;
        popup.map = Some(MapState {
            output: output.to_owned(),
            origin,
            anchor,
            side,
            selected,
            opened: Instant::now(),
            closing: None,
            layout: None,
            data: MapData::default(),
            hover: None,
            tip: None,
            user: Vec::new(),
            panel_sel: None,
            group_sel: empty_active,
            keys: BarMapKeys::default(),
            searching: false,
            probed: false,
        });
        let serial = SERIAL_COUNTER.next_serial();
        let location = Point::from((origin.0 + (anchor.x + anchor.w / 2.0) as f64, origin.1 + (anchor.y + anchor.h / 2.0) as f64));
        pointer.set_grab(
            self,
            crate::grabs::MenuPointerGrab { start_data: PointerStart { focus: None, button: BTN_LEFT, location } },
            serial,
            Focus::Clear,
        );
        keyboard.set_grab(self, crate::grabs::MenuKeyboardGrab { start_data: KeyboardStart { focus: None } }, serial);
        self.nudge_render();
    }

    /// Start folding the map back into the minimap. The grabs are the caller's to release.
    pub(crate) fn map_begin_close(&mut self) {
        if let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) {
            map.closing = Some(Instant::now());
        }
        self.nudge_render();
    }

    /// Hard stop, for when the grabs were taken away from under the map.
    pub(crate) fn map_abort(&mut self) {
        // A closing map is still folding away: its grabs letting go is the expected end.
        if self.bar_runtime.popup.map.take_if(|m| m.closing.is_none()).is_some() {
            self.nudge_render();
        }
    }

    fn map_hit(&self, global: smithay::utils::Point<f64, smithay::utils::Logical>) -> MapHit {
        let Some(map) = self.bar_runtime.popup.map.as_ref().filter(|m| m.closing.is_none()) else { return MapHit::Outside };
        let Some(layout) = map.layout.as_ref() else { return MapHit::Outside };
        layout.hit((global.x - map.origin.0) as f32, (global.y - map.origin.1) as f32)
    }

    pub(crate) fn map_pointer_motion(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>) {
        let hit = self.map_hit(global);
        let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) else { return };
        let over = if let MapHit::Row(id) = hit { Some(id) } else { None };
        let mut redraw = false;
        if map.hover.map(|(id, _)| id) != over {
            map.hover = over.map(|id| (id, Instant::now()));
            redraw = true;
        }
        if let Some(id) = over.filter(|&id| map.selected != Some(id)) {
            map.selected = Some(id);
            redraw = true;
        }
        let (group_sel, panel_sel) = match hit {
            MapHit::Row(_) => (None, None),
            MapHit::Group(c, r) => (Some((c, r)), None),
            MapHit::Item(i) => (None, Some(i)),
            _ => (map.group_sel, map.panel_sel),
        };
        if (group_sel, panel_sel) != (map.group_sel, map.panel_sel) {
            (map.group_sel, map.panel_sel) = (group_sel, panel_sel);
            redraw = true;
        }
        if redraw {
            self.nudge_render();
        }
    }

    pub(crate) fn map_outside(&self, global: smithay::utils::Point<f64, smithay::utils::Logical>) -> MenuOutside {
        let Some(map) = self.bar_runtime.popup.map.as_ref() else { return MenuOutside::Away };
        if self.map_hit(global) != MapHit::Outside {
            return MenuOutside::Inside;
        }
        let Some(output) = self.output_at(global) else { return MenuOutside::Away };
        let Some(geo) = self.space.output_geometry(&output) else { return MenuOutside::Away };
        let name = output.name();
        let local = (global.x - geo.loc.x as f64, global.y - geo.loc.y as f64);
        match self.bar_runtime.module_anchor(&name, local) {
            Some((rect, _)) => MenuOutside::Bar { same: name == map.output && rect == map.anchor },
            None => MenuOutside::Away,
        }
    }

    /// A press while the map is open. True when the map closed.
    pub(crate) fn map_pointer_press(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>, button: u32) -> bool {
        match self.map_hit(global) {
            MapHit::Outside => {
                self.map_begin_close();
                true
            }
            MapHit::Row(id) if button == BTN_LEFT => {
                self.bar_runtime.popup.map_commit = Some((CommitTarget::Window(id), PointerWarp::Follow));
                self.map_begin_close();
                true
            }
            MapHit::Group(col, row) if button == BTN_LEFT => {
                let output = self.bar_runtime.popup.map.as_ref().map(|m| m.output.clone()).unwrap_or_default();
                self.bar_runtime.popup.map_commit = Some((CommitTarget::Group { output, col, row }, PointerWarp::Stay));
                self.map_begin_close();
                true
            }
            MapHit::Item(i) if button == BTN_LEFT => self.map_activate_item(i),
            _ => false,
        }
    }

    /// Runs side-panel entry `i`. A toggle (an entry with a status) keeps the map open and
    /// its check follows the re-probe; any other entry closes the map. True when it closed.
    fn map_activate_item(&mut self, i: usize) -> bool {
        let Some(entry) = self.bar_runtime.popup.map.as_ref().and_then(|m| m.user.get(i)).cloned() else { return false };
        self.activate_user_entry(Some(&entry));
        if entry.is_stateful() {
            self.nudge_render();
            return false;
        }
        self.map_begin_close();
        true
    }

    /// A key while the map is open. True when the map closed.
    pub(crate) fn map_key(&mut self, key: MapKey) -> bool {
        let Some(map) = self.bar_runtime.popup.map.as_mut() else { return false };
        map.hover = None;
        match map_command(map.keys, map.searching, key) {
            MapCommand::Close => {
                self.map_begin_close();
                true
            }
            MapCommand::Commit => {
                let sel = map.selection();
                match sel {
                    Some(MapSelection::Item(i)) => return self.map_activate_item(i),
                    Some(MapSelection::Window(id)) => {
                        self.bar_runtime.popup.map_commit = Some((CommitTarget::Window(id), PointerWarp::Follow));
                    }
                    Some(MapSelection::Group(..)) => {
                        if let Some((col, row)) = sel.and_then(|s| s.group(&map.data)) {
                            let output = map.output.clone();
                            self.bar_runtime.popup.map_commit = Some((CommitTarget::Group { output, col, row }, PointerWarp::Stay));
                        }
                    }
                    None => {}
                }
                self.map_begin_close();
                true
            }
            MapCommand::Move(dir) => {
                let cur = map.selection();
                let next = match (cur, map.layout.as_ref()) {
                    (Some(cur), Some(layout)) => pick_direction(&nav_targets(layout), cur, dir),
                    (None, _) => default_selection(&map.data).map(MapSelection::Window),
                    _ => None,
                };
                if let Some(next) = next.filter(|n| Some(*n) != cur) {
                    map.select(next);
                    self.nudge_render();
                }
                false
            }
            MapCommand::StartSearch => {
                map.searching = true;
                false
            }
            MapCommand::EndSearch => {
                map.searching = false;
                false
            }
            MapCommand::SearchChar(c) => {
                self.search_input(c);
                false
            }
            MapCommand::None => false,
        }
    }

    /// Search typing lands here; the search itself arrives with 8b.
    fn search_input(&mut self, _c: char) {}

    /// Focus the window the map committed to. Runs once the grabs are released: the keyboard
    /// grab holds the keyboard lock while it handles a key, and a warp is skipped under a grab.
    pub(crate) fn run_map_commit(&mut self) {
        let Some((target, warp)) = self.bar_runtime.popup.map_commit.take() else { return };
        match target {
            CommitTarget::Window(id) => {
                if !self.windows.contains_key(&id) {
                    return;
                }
                self.focus_by_id(id);
                self.warp_pointer_to_focused_window(warp);
            }
            CommitTarget::Group { output, col, row } => {
                let monitor = self
                    .space
                    .outputs()
                    .find(|o| o.name() == output)
                    .and_then(|o| o.user_data().get::<crate::state::MonitorId>().map(|m| m.0));
                let Some(monitor) = monitor else { return };
                self.focus_group_at(monitor, col, row);
            }
        }
        self.ipc_dirty = true;
    }
}

#[cfg(test)]
#[path = "bar_map_tests.rs"]
mod tests;

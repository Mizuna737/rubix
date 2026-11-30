//! The map view: the minimap grown into a full panel that lists every window.
//!
//! It opens from the minimap (a click on its empty area or frame, or the `ToggleMap`
//! keybind), grows away from the edge the minimap sits on, and morphs out of the minimap's
//! cells through the same keyed scene engine the bar uses: a panel's key is its cell's key
//! plus a map namespace, and while the map opens each panel's `AnimHint::from_rect` is the
//! cell's rect. The layout and the navigation rules are pure; the compositor side at the
//! bottom owns the grabs and the commit.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::bar_geometry::EdgeSide;
use crate::bar_minimap::{cell_key, palette_color, FRAME_PAD};
use crate::bar_modules::TextMetrics;
use crate::bar_popup::{clamp_into, place_beside, MenuItem, MenuItemKind, MenuOutside, NavKey, PopupColors, MARGIN};
use crate::bar_status::with_user_items;
use crate::bar_scene::{AnimHint, BarScene, FontStyle, ItemKind, LocalRect, Rgba};
use crate::config::{BarMapConfig, BarMapKeys, BarMenuEntry, BarMinimapConfig, SearchSource};
use crate::map_search::{self, ResultKind, SearchResult, SearchWindow};
use crate::state::{PointerWarp, RubixState};

const PANEL_W: f32 = 260.0;
const PANEL_GAP: f32 = 8.0;
const PANEL_PAD: f32 = 6.0;
const MAP_PAD: f32 = 10.0;
const MIN_MAP: f32 = 120.0;
const STRIP_GAP: f32 = 8.0;
const STRIP_ENTRY_W: f32 = 220.0;
const STRIP_MIN_ENTRY_W: f32 = 120.0;
const STRIP_SIDE_W: f32 = 240.0;
const MAP_RADIUS: f32 = 12.0;
const PANEL_RADIUS: f32 = 8.0;
const ROW_RADIUS: f32 = 5.0;
const ICON_GAP: f32 = 6.0;
const TILE_RADIUS: f32 = 3.0;
const MIN_TEXT_W: f32 = 24.0;
const ROW_PAD_X: f32 = 6.0;
/// Smallest icon drawn; below it the icon is dropped (the tooltip names the window).
const MIN_ICON: f32 = 4.0;
const ELLIPSIS: &str = "\u{2026}";

const K_PANEL: u64 = 1 << 60;
const K_WIN: u64 = 1 << 59;
const K_STACK: u64 = 1 << 57;
const K_MISC: u64 = 1 << 58;
const K_BG: u64 = K_MISC;
const K_FRAME: u64 = K_MISC + 8;
const K_STRIP: u64 = K_MISC + 16;
const K_STRIP_LABEL: u64 = K_MISC + 24;
const K_GROUP_SEL: u64 = K_MISC + 32;
const K_SIDE: u64 = K_MISC + (1 << 40);
const K_SEARCH: u64 = K_MISC + (2 << 40);

const K_MARK: u64 = K_MISC + (3 << 40);
const K_DRAG: u64 = K_MISC + (4 << 40);
/// What a marked (cut or close) window shrinks to.
const MARK_SCALE: f32 = 0.7;
const CLOSE_BTN: f32 = 16.0;
const CLOSE_COLOR: Rgba = [0.90, 0.28, 0.28, 1.0];
/// Pointer travel before a press on a window becomes a drag.
const DRAG_SLOP: f64 = 6.0;
/// How long the "can't duplicate" notice stays up.
pub(crate) const NOTICE_FOR: Duration = Duration::from_millis(1800);

const SIDE_GAP: f32 = 4.0;
const SIDE_PAD: f32 = 6.0;
const SIDE_PAD_X: f32 = 8.0;
const SIDE_MARK_W: f32 = 16.0;
const SIDE_ROW_PAD_Y: f32 = 4.0;
const SIDE_SEP_H: f32 = 7.0;

const SEARCH_W: f32 = 340.0;
const SEARCH_GAP: f32 = 6.0;
/// What a window or group that does not match the search keeps of its opacity.
const DIM: f32 = 0.3;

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
    /// Every window that sits in a stacked group.
    pub stacked: std::collections::HashSet<u32>,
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
    /// Every window on every output, for search; filled only while a query is typed.
    pub search_windows: Vec<SearchWindow>,
}

/// Reads the grid and window identities of `output` out of the compositor state.
pub(crate) fn collect_inputs(state: &RubixState, output: &str, grid: Option<&crate::model::grid::Monitor>, search: bool) -> MapInputs {
    let mut windows = HashMap::new();
    let mut note = |id: u32| {
        let (app_id, title) = state.window_identity(id);
        windows.insert(id, WindowInfo { app_id, title });
    };
    let mut data = MapData {
        focused: state.focused_window_id(),
        stacked: state.stacked.iter().flatten().copied().collect(),
        ..MapData::default()
    };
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
    let mut search_windows = Vec::new();
    if search {
        let mut ids: Vec<u32> = state.windows.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let (app_id, title) = state.window_identity(id);
            search_windows.push(SearchWindow { id, title, app_id });
        }
    }
    MapInputs { data, windows, search_windows }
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
            out.push(NavTarget { sel: MapSelection::Group(panel.col, panel.row), rect: panel.rect });
        }
        for row in &panel.rows {
            out.push(NavTarget { sel: MapSelection::Window(row.id), rect: row.rect });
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
    Backspace,
    /// A printable key held with Ctrl alone (only `is_ctrl_map_char` ones reach the map).
    Ctrl(char),
    Delete,
}

/// The Ctrl chords the map answers to: the search's j/n next result, k/p previous, u clear,
/// and the edit chords x cut, c copy, v paste, z undo.
pub(crate) fn is_ctrl_map_char(c: char) -> bool {
    matches!(c, 'j' | 'k' | 'n' | 'p' | 'u' | 'x' | 'c' | 'v' | 'z')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapCommand {
    Move(Dir),
    Commit,
    Close,
    StartSearch,
    /// Leave typing mode, keeping the query.
    EndSearch,
    /// Clear the query and leave search.
    CancelSearch,
    ClearQuery,
    Backspace,
    /// Move the result selection by this many rows.
    ResultMove(i32),
    SearchChar(char),
    MarkClose,
    MarkCut,
    MarkCopy,
    Paste,
    Undo,
    None,
}

/// What a key means under a key scheme. `searching` is typing mode (always on in `Arrows`
/// once the first character is typed or the map opens into search); `has_query` is a
/// non-empty query, whose result list takes Up/Down and Enter.
pub(crate) fn map_command(keys: BarMapKeys, searching: bool, has_query: bool, key: MapKey) -> MapCommand {
    let vim = keys == BarMapKeys::Vim;
    // Vim's normal mode drives the map even with a query kept; the result
    // list only takes keys while typing.
    let in_results = has_query && (searching || !vim);
    match key {
        MapKey::Nav(NavKey::Up) => if in_results { MapCommand::ResultMove(-1) } else { MapCommand::Move(Dir::Up) },
        MapKey::Nav(NavKey::Down) => if in_results { MapCommand::ResultMove(1) } else { MapCommand::Move(Dir::Down) },
        MapKey::Nav(NavKey::Left) => if searching && has_query { MapCommand::None } else { MapCommand::Move(Dir::Left) },
        MapKey::Nav(NavKey::Right) => if searching && has_query { MapCommand::None } else { MapCommand::Move(Dir::Right) },
        MapKey::Nav(NavKey::Enter) => if vim && searching && !has_query { MapCommand::EndSearch } else { MapCommand::Commit },
        MapKey::Nav(NavKey::Escape) => match (vim, searching, has_query) {
            (true, true, _) => MapCommand::EndSearch,
            (false, _, true) => MapCommand::CancelSearch,
            _ => MapCommand::Close,
        },
        MapKey::Backspace => if searching { MapCommand::Backspace } else { MapCommand::None },
        MapKey::Ctrl(c) if searching => match c {
            'u' => MapCommand::ClearQuery,
            'j' | 'n' => MapCommand::ResultMove(1),
            'k' | 'p' => MapCommand::ResultMove(-1),
            _ => MapCommand::None,
        },
        MapKey::Ctrl(c) if !vim => match c {
            'x' => MapCommand::MarkCut,
            'c' => MapCommand::MarkCopy,
            'v' => MapCommand::Paste,
            'z' => MapCommand::Undo,
            _ => MapCommand::None,
        },
        MapKey::Ctrl(_) => MapCommand::None,
        MapKey::Delete => if !vim && !searching { MapCommand::MarkClose } else { MapCommand::None },
        MapKey::Char(c) => match keys {
            BarMapKeys::Arrows => MapCommand::SearchChar(c),
            BarMapKeys::Vim if searching => MapCommand::SearchChar(c),
            BarMapKeys::Vim => match c {
                'h' => MapCommand::Move(Dir::Left),
                'j' => MapCommand::Move(Dir::Down),
                'k' => MapCommand::Move(Dir::Up),
                'l' => MapCommand::Move(Dir::Right),
                '/' => MapCommand::StartSearch,
                'd' => MapCommand::MarkClose,
                'x' => MapCommand::MarkCut,
                'c' => MapCommand::MarkCopy,
                'p' => MapCommand::Paste,
                'z' => MapCommand::Undo,
                _ => MapCommand::None,
            },
        },
    }
}

/// One undoable step of a map session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndoAction {
    Close(u32),
    Cut(u32),
    /// A window moved out of `from` (column, row); undoing moves it back.
    Move { id: u32, from: (usize, usize) },
}

/// What the map session has marked: windows to close when it ends, the cut and copied
/// window, and the undo stack. Marks die with the map.
#[derive(Debug, Default)]
pub(crate) struct MapMarks {
    pub close: HashSet<u32>,
    pub cut: Option<u32>,
    pub copied: Option<u32>,
    undo: Vec<UndoAction>,
}

impl MapMarks {
    pub(crate) fn mark_close(&mut self, id: u32) {
        if self.close.insert(id) {
            self.undo.push(UndoAction::Close(id));
        }
    }

    /// A cut replaces a copy.
    pub(crate) fn mark_cut(&mut self, id: u32) {
        self.copied = None;
        if self.cut.replace(id) != Some(id) {
            self.undo.push(UndoAction::Cut(id));
        }
    }

    /// A copy replaces a cut; not undoable.
    pub(crate) fn mark_copy(&mut self, id: u32) {
        self.cut = None;
        self.copied = Some(id);
    }

    /// `id` was moved out of `from`: the cut is spent and the move can be undone.
    pub(crate) fn record_move(&mut self, id: u32, from: (usize, usize)) {
        if self.cut == Some(id) {
            self.cut = None;
        }
        self.undo.push(UndoAction::Move { id, from });
    }

    /// Pops the latest step that still has an effect. A close or cut is un-marked here; a
    /// move is returned for the caller to reverse.
    pub(crate) fn undo(&mut self) -> Option<UndoAction> {
        while let Some(action) = self.undo.pop() {
            match action {
                UndoAction::Close(id) => {
                    if self.close.remove(&id) {
                        return Some(action);
                    }
                }
                UndoAction::Cut(id) => {
                    if self.cut == Some(id) {
                        self.cut = None;
                        return Some(action);
                    }
                }
                UndoAction::Move { .. } => return Some(action),
            }
        }
        None
    }

    /// Forgets windows that are gone.
    pub(crate) fn retain(&mut self, alive: impl Fn(u32) -> bool) {
        self.close.retain(|&id| alive(id));
        self.cut = self.cut.filter(|&id| alive(id));
        self.copied = self.copied.filter(|&id| alive(id));
        self.undo.retain(|a| match *a {
            UndoAction::Close(id) | UndoAction::Cut(id) | UndoAction::Move { id, .. } => alive(id),
        });
    }
}

/// Queued map edits cap; a burst of keys can't grow the queue without bound.
const MAP_EDITS_MAX: usize = 8;

/// A model change the map asks for while a grab holds the input locks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MapEdit {
    Move { id: u32, from: (usize, usize), to: (usize, usize) },
    UndoMove { id: u32, from: (usize, usize) },
}

/// A window being dragged: the pointer in output-local pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DragState {
    pub id: u32,
    pub pos: (f32, f32),
}

/// The group panel under a point (column, row), whether or not it holds windows.
pub(crate) fn drop_target(layout: &MapLayout, x: f32, y: f32) -> Option<(usize, usize)> {
    layout
        .panels
        .iter()
        .find(|p| x >= p.rect.x && x < p.rect.x + p.rect.w && y >= p.rect.y && y < p.rect.y + p.rect.h)
        .map(|p| (p.col, p.row))
}

/// The × button in a highlighted window rect's upper-right corner; `None` when the rect is too small.
pub(crate) fn close_button_rect(r: LocalRect) -> Option<LocalRect> {
    let s = CLOSE_BTN.min(r.h - 4.0).min(r.w / 2.0);
    (s >= 8.0).then(|| LocalRect::new(r.x + r.w - s - 2.0, r.y + 2.0, s, s))
}

fn shrink_about_center(r: LocalRect, k: f32) -> LocalRect {
    LocalRect::new(r.x + r.w * (1.0 - k) / 2.0, r.y + r.h * (1.0 - k) / 2.0, r.w * k, r.h * k)
}

/// Strokes of a mark on `r`: an X through it, plus a dashed edge when `dashed`. A fixed number of
/// strokes, built with `ItemKind::line`, which refuses non-finite or empty input, so a zero-size
/// or NaN rect yields none.
fn mark_strokes(r: LocalRect, dashed: bool, color: Rgba) -> Vec<(LocalRect, ItemKind)> {
    const DASHES: usize = 6;
    let width = (r.w.min(r.h) * 0.07).clamp(2.0, 4.0);
    let (x0, y0, x1, y1) = (r.x + r.w * 0.18, r.y + r.h * 0.18, r.x + r.w * 0.82, r.y + r.h * 0.82);
    let mut out: Vec<Option<(LocalRect, ItemKind)>> = vec![
        ItemKind::line((x0, y0), (x1, y1), width, color, None),
        ItemKind::line((x0, y1), (x1, y0), width, color, None),
    ];
    if dashed {
        let (l, t, rt, b) = (r.x, r.y, r.x + r.w, r.y + r.h);
        let edges = [((l, t), (rt, t)), ((l, b), (rt, b)), ((l, t), (l, b)), ((rt, t), (rt, b))];
        for (from, to) in edges {
            for i in 0..DASHES {
                let at = |f: f32| (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
                let (s, e) = ((i as f32 + 0.2) / DASHES as f32, (i as f32 + 0.8) / DASHES as f32);
                out.push(ItemKind::line(at(s), at(e), 1.5, color, None));
            }
        }
    }
    out.into_iter().flatten().collect()
}

/// The group a launch goes to: the one the selection sits in, else the output's active group.
pub(crate) fn launch_group(sel: Option<MapSelection>, data: &MapData) -> Option<(usize, usize)> {
    sel.and_then(|s| s.group(data))
        .or_else(|| data.cols.get(data.focus_col).map(|c| (data.focus_col, c.active)))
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
    /// Where the columns are drawn.
    pub grid: LocalRect,
    pub scale: f32,
    pub panels: Vec<PanelLayout>,
    pub frame: Option<LocalRect>,
    pub strip: Option<StripLayout>,
    /// The minimap's menu items, beside the map.
    pub side_panel: Option<SidePanel>,
    pub search: Option<SearchPanel>,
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

/// The search field with its result rows, a panel beside the map.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchPanel {
    pub rect: LocalRect,
    pub field: LocalRect,
    /// One per listed result.
    pub rows: Vec<LocalRect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MapHit {
    /// A row of the search result list.
    Result(usize),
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
        if let Some(sp) = self.search.as_ref().filter(|sp| inside(&sp.rect)) {
            return sp.rows.iter().position(inside).map_or(MapHit::Inside, MapHit::Result);
        }
        if let Some(sp) = self.side_panel.as_ref().filter(|sp| inside(&sp.rect)) {
            return sp.rows.iter().position(|r| r.selectable && inside(&r.rect)).map_or(MapHit::Inside, MapHit::Item);
        }
        if !inside(&self.rect) {
            return MapHit::Outside;
        }
        for panel in &self.panels {
            for row in &panel.rows {
                if inside(&row.rect) {
                    return MapHit::Row(row.id);
                }
            }
        }
        for panel in self.panels.iter().filter(|p| !p.filled) {
            if inside(&panel.rect) {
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
    pub anchor: LocalRect,
    pub side: EdgeSide,
    pub out: (f32, f32),
    pub cfg: &'a BarMapConfig,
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

    let mut layout = MapLayout { rect, grid, scale: 1.0, panels: Vec::new(), frame: None, strip: None, side_panel: None, search: None };
    layout_grid(p, &mut layout);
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

/// The search panel beside the map, on the side the user's side panel does not use.
pub(crate) fn layout_search(
    map: LocalRect,
    side_panel: Option<&SidePanel>,
    rows: usize,
    row_h: f32,
    field_h: f32,
    out: (f32, f32),
) -> SearchPanel {
    let w = SEARCH_W.min(out.0 - 2.0 * MARGIN).max(1.0);
    let h = 2.0 * SIDE_PAD + field_h + if rows > 0 { SEARCH_GAP + rows as f32 * row_h } else { 0.0 };
    let base = side_dir(map, out.0);
    let dir = match side_panel {
        Some(sp) if sp.dir == base => if base == Dir::Right { Dir::Left } else { Dir::Right },
        _ => base,
    };
    let x = if dir == Dir::Right { map.x + map.w + SIDE_GAP } else { map.x - SIDE_GAP - w };
    let (x, y) = clamp_into(x, map.y, w, h, out);
    let field = LocalRect::new(x + SIDE_PAD, y + SIDE_PAD, w - 2.0 * SIDE_PAD, field_h);
    let top = field.y + field_h + SEARCH_GAP;
    let rows = (0..rows).map(|i| LocalRect::new(x + SIDE_PAD, top + i as f32 * row_h, w - 2.0 * SIDE_PAD, row_h)).collect();
    SearchPanel { rect: LocalRect::new(x, y, w, h), field, rows }
}

fn layout_grid(p: &LayoutParams, layout: &mut MapLayout) {
    let data = p.data;
    let n = data.cols.len();
    if n == 0 {
        return;
    }
    let grid = layout.grid;
    let active = |col: &ColData| col.active.min(col.groups.len().saturating_sub(1));
    // Every column's active group sits on one center line, so the stack's extent is the most
    // groups any column has above it plus the most any has below it, plus the line itself.
    let above = data.cols.iter().map(active).max().unwrap_or(0);
    let below = data.cols.iter().map(|c| c.groups.len().saturating_sub(1 + active(c))).max().unwrap_or(0);
    let rows = above + 1 + below;

    let slot = slot_of(data);
    let aspect = slot.1 / slot.0;
    let avail_w = (grid.w - 2.0 * FRAME_PAD).max(1.0);
    let avail_h = (grid.h - 2.0 * FRAME_PAD).max(1.0);
    let w_cap = (avail_w - (n - 1) as f32 * PANEL_GAP) / n as f32;
    let h_cap = (avail_h - (rows - 1) as f32 * PANEL_GAP) / rows as f32;
    // Everything fits, however small that makes the panels: nothing is cut off.
    let panel_w = PANEL_W.min(w_cap).min(h_cap / aspect).max(1.0);
    let panel_h = panel_w * aspect;
    let scale = panel_w / PANEL_W;
    layout.scale = scale;

    let total_w = n as f32 * panel_w + (n - 1) as f32 * PANEL_GAP + 2.0 * FRAME_PAD;
    let total_h = rows as f32 * panel_h + (rows - 1) as f32 * PANEL_GAP;
    let x0 = grid.x + ((grid.w - total_w) / 2.0).max(0.0);
    let y0 = grid.y + ((grid.h - total_h) / 2.0).max(0.0);
    let center_y = y0 + above as f32 * (panel_h + PANEL_GAP);

    for (c, col) in data.cols.iter().enumerate() {
        let act = active(col);
        for (row, group) in col.groups.iter().enumerate() {
            let offset = row as f32 - act as f32;
            let rect = LocalRect::new(
                x0 + FRAME_PAD + c as f32 * (panel_w + PANEL_GAP),
                center_y + offset * (panel_h + PANEL_GAP),
                panel_w,
                panel_h,
            );
            let rows = group
                .iter()
                .map(|&id| RowLayout { id, rect: scale_into_panel(rect, slot, data.rects.get(&id).copied().unwrap_or([0.0, 0.0, slot.0, slot.1])) })
                .collect();
            layout.panels.push(PanelLayout { key: cell_key(col.id, row), rect, filled: !group.is_empty(), col: c, row, fade: 1.0, rows });
        }
    }

    let band = data.band.start.min(n)..data.band.end.min(n);
    if band.start < band.end {
        let along = x0 + FRAME_PAD + band.start as f32 * (panel_w + PANEL_GAP) - FRAME_PAD;
        let a_len = band.len() as f32 * panel_w + (band.len() - 1) as f32 * PANEL_GAP + 2.0 * FRAME_PAD;
        layout.frame = Some(LocalRect::new(along, center_y - FRAME_PAD, a_len, panel_h + 2.0 * FRAME_PAD));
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
    /// While searching: the windows that match; everything else dims. `None` leaves the map lit.
    pub lit: Option<&'a HashSet<u32>>,
    pub search: Option<SearchView<'a>>,
    pub marks: &'a MapMarks,
    pub drag: Option<DragView>,
}

/// A drag in progress, for the scene: the window, the pointer, the highlighted drop group.
#[derive(Clone, Copy)]
pub(crate) struct DragView {
    pub id: u32,
    pub pos: (f32, f32),
    pub target: Option<(usize, usize)>,
}

/// What the search panel shows.
pub(crate) struct SearchView<'a> {
    pub query: &'a str,
    pub results: &'a [SearchResult],
    pub sel: usize,
}

impl SceneParams<'_> {
    fn dim(&self, id: u32) -> f32 {
        match self.lit {
            Some(lit) if !lit.contains(&id) => DIM,
            _ => 1.0,
        }
    }

    fn panel_fade(&self, panel: &PanelLayout) -> f32 {
        match self.lit {
            Some(lit) if panel.rows.iter().all(|r| !lit.contains(&r.id)) => panel.fade * DIM,
            _ => panel.fade,
        }
    }
}

fn alpha(mut c: Rgba, a: f32) -> Rgba {
    c[3] *= a;
    c
}

fn cell_rect(cells: &[(u64, LocalRect)], key: u64, fallback: LocalRect) -> LocalRect {
    cells.iter().find(|(k, _)| *k == key).map_or(fallback, |(_, r)| *r)
}

fn panel_kind(panel: &PanelLayout, colors: &PopupColors, fade: f32) -> ItemKind {
    if panel.filled {
        ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.text, 0.10 * fade), nits: None }
    } else {
        ItemKind::Outline { radii: [PANEL_RADIUS; 4], color: alpha(colors.text, 0.4 * fade), width: 1.0, nits: None }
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
        grid.push_hinted(K_PANEL | panel.key, panel.rect, panel_kind(panel, colors, p.panel_fade(panel)), hint);
        if panel.rows.first().is_some_and(|r| p.data.stacked.contains(&r.id)) {
            // A stacked group wears a second outline, like cards piled up.
            let grow = 2.0;
            grid.push(
                K_STACK | panel.key,
                LocalRect::new(panel.rect.x - grow, panel.rect.y - grow, panel.rect.w + 2.0 * grow, panel.rect.h + 2.0 * grow),
                ItemKind::Outline { radii: [PANEL_RADIUS + grow; 4], color: alpha(colors.accent, 0.8 * p.panel_fade(panel)), width: 1.0, nits: None },
            );
        }
    }
    if let Some(panel) = layout.panels.iter().find(|pn| !pn.filled && p.group_sel == Some((pn.col, pn.row))) {
        grid.push_hinted(
            K_GROUP_SEL,
            panel.rect,
            ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.accent, 0.35 * p.panel_fade(panel)), nits: None },
            AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() },
        );
    }
    if let Some(frame) = layout.frame {
        grid.push(K_FRAME, frame, ItemKind::Outline { radii: [FRAME_PAD + 1.0; 4], color: colors.text, width: 1.0, nits: p.minimap.band_nits });
    }
    for panel in &layout.panels {
        for row in &panel.rows {
            window_row(&mut grid, p, row, panel.fade * p.dim(row.id), layout.scale, true);
        }
    }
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
            window_row(&mut s, p, row, p.dim(row.id), 1.0, false);
        }
        s.clip_to(&strip.rect);
        scene.items.extend(s.items);
    }
    if let Some(sp) = &layout.side_panel {
        side_panel_scene(&mut scene, sp, p, grow(p.anchor));
    }
    if let (Some(panel), Some(view)) = (&layout.search, &p.search) {
        search_scene(&mut scene, panel, view, p);
    }
    if let Some(d) = &p.drag {
        drag_scene(&mut scene, d, p);
    }
    scene
}

fn search_scene(scene: &mut BarScene, panel: &SearchPanel, view: &SearchView, p: &SceneParams) {
    let colors = p.colors;
    let snap = AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() };
    background(scene, K_SEARCH, panel.rect, colors, AnimHint::default());
    let f = panel.field;
    scene.push_hinted(K_SEARCH + 2, f, ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(colors.text, 0.10), nits: None }, snap);
    let line_h = p.text.measure("Ag", &colors.font).1;
    let ty = f.y + (f.h - line_h) / 2.0;
    let max_w = (f.w - 2.0 * SIDE_PAD_X - 2.0).max(1.0);
    let mut caret_x = f.x + SIDE_PAD_X;
    if view.query.is_empty() {
        let hint = "Search windows, apps, commands";
        let (w, h) = p.text.measure(hint, &colors.font);
        scene.push_hinted(K_SEARCH + 3, LocalRect::new(caret_x + 4.0, ty, w.min(max_w), h), ItemKind::Text { text: hint.to_owned(), font: colors.font.clone(), color: colors.muted }, snap);
    } else {
        // Over-long queries show their tail, where the caret is.
        let tail: String = view.query.chars().rev().take(256).collect::<Vec<_>>().into_iter().rev().collect();
        let mut start = 0;
        let chars: Vec<(usize, char)> = tail.char_indices().collect();
        while start < chars.len() && p.text.measure(&tail[chars[start].0..], &colors.font).0 > max_w {
            start += 1;
        }
        let shown = &tail[chars.get(start).map_or(tail.len(), |c| c.0)..];
        let (w, h) = p.text.measure(shown, &colors.font);
        scene.push_hinted(K_SEARCH + 3, LocalRect::new(caret_x, ty, w, h), ItemKind::Text { text: shown.to_owned(), font: colors.font.clone(), color: colors.text }, snap);
        caret_x += w;
    }
    scene.push_hinted(K_SEARCH + 4, LocalRect::new(caret_x + 1.0, ty, 1.5, line_h), ItemKind::Shape { radii: [0.0; 4], color: colors.accent, nits: None }, snap);
    if let Some(r) = panel.rows.get(view.sel) {
        scene.push_hinted(K_SEARCH + 5, *r, ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(colors.accent, 0.35), nits: None }, snap);
    }
    let icon_size = p.cfg.icon_size.min(panel.rows.first().map_or(p.cfg.icon_size, |r| r.h - 4.0)).max(1.0);
    for (i, (result, r)) in view.results.iter().zip(&panel.rows).enumerate() {
        let key = K_SEARCH + 16 + i as u64 * 8;
        let mut x = r.x + SIDE_PAD_X;
        if let Some(icon) = result.icon.as_deref().and_then(app_icon) {
            scene.push_hinted(key + 1, LocalRect::new(x, r.y + (r.h - icon_size) / 2.0, icon_size, icon_size), ItemKind::Icon { image: icon, size: icon_size }, snap);
        }
        x += icon_size + ICON_GAP;
        let tag = result.tag();
        let (tw, th) = p.text.measure(tag, &colors.font);
        let tag_x = r.x + r.w - SIDE_PAD_X - tw;
        scene.push_hinted(key + 2, LocalRect::new(tag_x, r.y + (r.h - th) / 2.0, tw, th), ItemKind::Text { text: tag.to_owned(), font: colors.font.clone(), color: colors.muted }, snap);
        let name_w = (tag_x - ICON_GAP - x).max(MIN_TEXT_W);
        let name = truncate_to(&result.name, name_w, &|t| p.text.measure(t, &colors.font).0);
        let (nw, nh) = p.text.measure(&name, &colors.font);
        scene.push_hinted(key, LocalRect::new(x, r.y + (r.h - nh) / 2.0, nw, nh), ItemKind::Text { text: name, font: colors.font.clone(), color: colors.text }, snap);
    }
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
    let closing = p.marks.close.contains(&row.id);
    let cut = p.marks.cut == Some(row.id);
    let r = if closing || cut { shrink_about_center(row.rect, MARK_SCALE) } else { row.rect };
    let fade = if p.drag.is_some_and(|d| d.id == row.id) { fade * 0.5 } else { fade };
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
    let mark = K_MARK + ((row.id as u64) << 8);
    let dot = |scene: &mut BarScene, key: u64, rect: LocalRect, color: Rgba| {
        scene.push(key, rect, ItemKind::Shape { radii: [rect.w.min(rect.h) / 2.0; 4], color, nits: None });
    };
    if closing || cut {
        let color = alpha(if closing { CLOSE_COLOR } else { colors.accent }, fade);
        for (i, (rect, kind)) in mark_strokes(r, cut, color).into_iter().enumerate() {
            scene.push(mark + i as u64, rect, kind);
        }
    }
    if p.marks.copied == Some(row.id) {
        let b = 14.0_f32;
        if r.w >= 2.0 * b && r.h >= 2.0 * b {
            let badge = LocalRect::new(r.x + 3.0, r.y + 3.0, b, b);
            dot(scene, mark + 200, badge, alpha(colors.accent, 0.9 * fade));
            let (tw, th) = p.text.measure("+", &colors.font);
            scene.push(
                mark + 201,
                LocalRect::new(badge.x + (b - tw) / 2.0, badge.y + (b - th) / 2.0, tw, th),
                ItemKind::Text { text: "+".to_owned(), font: colors.font.clone(), color: alpha(colors.surface, fade) },
            );
        }
    }
    if p.selected == Some(row.id) && !closing {
        if let Some(btn) = close_button_rect(row.rect) {
            let snap = AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() };
            scene.push_hinted(
                mark + 210,
                btn,
                ItemKind::Shape { radii: [btn.w / 2.0; 4], color: alpha(CLOSE_COLOR, 0.9 * fade), nits: None },
                snap,
            );
            let (tw, th) = p.text.measure("\u{d7}", &colors.font);
            scene.push_hinted(
                mark + 211,
                LocalRect::new(btn.x + (btn.w - tw) / 2.0, btn.y + (btn.h - th) / 2.0, tw, th),
                ItemKind::Text { text: "\u{d7}".to_owned(), font: colors.font.clone(), color: [1.0, 1.0, 1.0, fade] },
                snap,
            );
        }
    }
}

/// The drop-target highlight and the ghost that follows the pointer, above everything.
fn drag_scene(scene: &mut BarScene, d: &DragView, p: &SceneParams) {
    let colors = p.colors;
    let snap = AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() };
    if let Some(panel) = p.layout.panels.iter().find(|pn| Some((pn.col, pn.row)) == d.target) {
        scene.push_hinted(
            K_DRAG,
            panel.rect,
            ItemKind::Shape { radii: [PANEL_RADIUS; 4], color: alpha(colors.accent, 0.25), nits: None },
            snap,
        );
    }
    let Some(row) = p
        .layout
        .panels
        .iter()
        .flat_map(|pn| &pn.rows)
        .chain(p.layout.strip.iter().flat_map(|s| &s.rows))
        .find(|r| r.id == d.id)
    else {
        return;
    };
    let (w, h) = (row.rect.w.clamp(60.0, 180.0), row.rect.h.clamp(20.0, 40.0));
    let ghost = LocalRect::new(d.pos.0 - w / 2.0, d.pos.1 - h / 2.0, w, h);
    scene.push_hinted(K_DRAG + 2, ghost, ItemKind::Shape { radii: [ROW_RADIUS; 4], color: alpha(colors.accent, 0.55), nits: None }, snap);
    let label = truncate_to(&row_label(p.windows.get(&d.id)), w - 2.0 * ROW_PAD_X, &|t| p.text.measure(t, &colors.font).0);
    let (tw, th) = p.text.measure(&label, &colors.font);
    scene.push_hinted(
        K_DRAG + 3,
        LocalRect::new(ghost.x + (w - tw) / 2.0, ghost.y + (h - th) / 2.0, tw, th),
        ItemKind::Text { text: label, font: colors.font.clone(), color: colors.text },
        snap,
    );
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
    if icon_size >= MIN_ICON && r.w >= icon_size + 2.0 * ROW_PAD_X && r.h >= icon_size + 2.0 {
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
        scene.push_hinted(K_PANEL | panel.key, cell_rect(cells, panel.key, anchor), panel_kind(panel, colors, panel.fade), gone);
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
    /// The search text. Non-empty shows the result list and dims the map.
    pub query: String,
    pub results: Vec<SearchResult>,
    /// Index into `results` of the highlighted row; always 0 after the query changes.
    pub result_sel: usize,
    /// Windows that match the query (before the result cap); `None` while the query is empty
    /// or windows are not a source.
    pub lit: Option<HashSet<u32>>,
    /// What `results` was ranked for: query, catalog version, window list hash.
    pub ranked_for: Option<(String, u64, u64)>,
    /// The group a launch goes to, captured when the search started.
    pub launch_group: Option<(usize, usize)>,
    /// From the config, refreshed each step.
    pub terminal: String,
    pub use_history: bool,
    /// Cycle mode (8c): the windows Tab steps through, snapshot when it started. Spatial
    /// navigation, or a new opening, ends it.
    pub cycle: Option<Vec<u32>>,
    /// The modifiers of the chord that started cycling: releasing all of them commits.
    pub release_mods: Option<ModMask>,
    pub marks: MapMarks,
    /// A left press on a window rect: the window and the global pointer position. It commits on
    /// release unless the pointer travelled past `DRAG_SLOP`.
    pub press: Option<(u32, (f64, f64))>,
    pub drag: Option<DragState>,
    /// The group panel under a drag.
    pub drop: Option<(usize, usize)>,
    /// A transient tooltip-style message at a rect, and when it was raised.
    pub notice: Option<(LocalRect, String, Instant)>,
}

impl MapState {
    pub(crate) fn selection(&self) -> Option<MapSelection> {
        self.panel_sel
            .map(MapSelection::Item)
            .or(self.group_sel.map(|(c, r)| MapSelection::Group(c, r)))
            .or(self.selected.map(MapSelection::Window))
    }

    /// The search panel is up: typing mode, or a query kept after leaving it.
    pub(crate) fn search_visible(&self) -> bool {
        self.searching || !self.query.is_empty()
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
    map.terminal = s.cfg.terminal.clone();
    map.use_history = s.cfg.history;
    update_results(map, s);
    {
        let data = &map.data;
        map.marks.retain(|id| locate(data, id).is_some());
    }
    if map.notice.as_ref().is_some_and(|(_, _, at)| s.now >= *at + NOTICE_FOR) {
        map.notice = None;
    }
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
        anchor: s.anchor,
        side: s.side,
        out: s.out,
        cfg: s.cfg,
    });
    layout.side_panel = layout_side_panel(layout.rect, &map.user, s.out, &|t| s.text.measure(t, &s.colors.font));
    if map.search_visible() {
        let line_h = s.text.measure("Ag", &s.colors.font).1;
        let field_h = line_h + 2.0 * SIDE_ROW_PAD_Y;
        let row_h = (line_h + 2.0 * SIDE_ROW_PAD_Y).max(s.cfg.icon_size + 6.0);
        layout.search = Some(layout_search(layout.rect, layout.side_panel.as_ref(), map.results.len(), row_h, field_h, s.out));
    }
    let searching_results = !map.query.is_empty();
    let result_window = match map.results.get(map.result_sel).map(|r| &r.kind) {
        Some(ResultKind::Window(id)) if searching_results => Some(*id),
        _ => None,
    };
    let scene = map_scene(&SceneParams {
        layout: &layout,
        data: &map.data,
        windows: &s.inputs.windows,
        selected: if searching_results {
            result_window
        } else if map.panel_sel.is_some() || map.group_sel.is_some() {
            None
        } else {
            map.selected
        },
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
        lit: map.lit.as_ref(),
        search: map.search_visible().then(|| SearchView { query: &map.query, results: &map.results, sel: map.result_sel }),
        marks: &map.marks,
        drag: map.drag.map(|d| DragView { id: d.id, pos: d.pos, target: map.drop }),
    });
    map.tip = map.hover.and_then(|(id, _)| {
        let (_, rect) = layout.panels.iter().flat_map(|p| &p.rows).find(|r| r.id == id).map(|r| (r.id, r.rect))?;
        let info = s.inputs.windows.get(&id);
        let plan = plan_row(rect, info, layout.scale, s.cfg.icon_size, s.colors, s.text);
        (!plan.complete).then(|| (rect, tip_body(info)))
    });
    map.layout = Some(layout);
    Some(scene)
}

/// Re-ranks the search results when the query, the catalog or the window list changed.
fn update_results(map: &mut MapState, s: &StepInputs) {
    if map.query.is_empty() {
        map.results.clear();
        map.lit = None;
        map.ranked_for = None;
        map.result_sel = 0;
        return;
    }
    let (version, apps, commands) = map_search::catalog();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.inputs.search_windows.iter().for_each(|w| (w.id, &w.title, &w.app_id).hash(&mut hasher));
    let key = (map.query.clone(), version, hasher.finish());
    if map.ranked_for.as_ref() == Some(&key) {
        return;
    }
    let history = if s.cfg.history { map_search::history_snapshot() } else { map_search::History::default() };
    let ranked = map_search::rank(&map.query, &s.cfg.search_sources, &s.inputs.search_windows, &apps, &commands, &history, s.cfg.max_results);
    map.lit = s.cfg.search_sources.contains(&SearchSource::Windows).then_some(ranked.windows);
    let selected = map.results.get(map.result_sel).map(|r| r.kind.clone());
    map.results = ranked.results;
    // A re-rank for the same query (a rescan landed, a title changed) keeps the highlighted
    // result where it still is; a new query starts at the top.
    let same_query = map.ranked_for.as_ref().is_some_and(|(q, _, _)| *q == key.0);
    map.result_sel = selected
        .filter(|_| same_query)
        .and_then(|k| map.results.iter().position(|r| r.kind == k))
        .unwrap_or(0);
    map.ranked_for = Some(key);
}

/// Modifier keys, as held or as recorded from a chord.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModMask {
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub shift: bool,
}

impl ModMask {
    fn any(self) -> bool {
        self.ctrl || self.alt || self.logo || self.shift
    }

    /// Whether `held` still has any of the modifiers in `self`.
    fn overlaps(self, held: ModMask) -> bool {
        (self.ctrl && held.ctrl) || (self.alt && held.alt) || (self.logo && held.logo) || (self.shift && held.shift)
    }
}

/// The Tab cycle: windows that held focus for `dwell`, most recent first, kept only if the
/// map shows them (tiled or fullscreen on this output); then every shown window the history
/// lacks, in map order.
pub(crate) fn cycle_list(settled: &[u32], data: &MapData) -> Vec<u32> {
    let shown: Vec<u32> = data.cols.iter().flat_map(|c| c.groups.iter().flatten()).chain(&data.fullscreen).copied().collect();
    let mut out: Vec<u32> = Vec::new();
    for &id in settled.iter().filter(|id| shown.contains(id)) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    for id in shown {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// The window after (or before) `cur` in the cycle, wrapping. A `cur` outside the list
/// enters at the first (last) entry.
pub(crate) fn cycle_step(list: &[u32], cur: Option<u32>, back: bool) -> Option<u32> {
    let n = list.len();
    if n == 0 {
        return None;
    }
    let next = match cur.and_then(|c| list.iter().position(|&id| id == c)) {
        Some(i) if back => (i + n - 1) % n,
        Some(i) => (i + 1) % n,
        None if back => n - 1,
        None => 0,
    };
    Some(list[next])
}

/// Where cycling starts: the previously used window, or the only one.
pub(crate) fn cycle_start(list: &[u32]) -> Option<u32> {
    list.get(1).or(list.first()).copied()
}

/// What the map commits to once its grabs are released.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CommitTarget {
    Window(u32),
    /// An empty group on `output`: (column index, row).
    Group { output: String, col: usize, row: usize },
    /// Start `command` in `group` (column, row) of `output`'s grid, or in the active group.
    Launch { output: String, group: Option<(usize, usize)>, command: String, kind: ResultKind },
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
        crate::map_search::refresh_catalog();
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
            query: String::new(),
            results: Vec::new(),
            result_sel: 0,
            lit: None,
            ranked_for: None,
            launch_group: None,
            terminal: String::new(),
            use_history: true,
            cycle: None,
            release_mods: None,
            marks: MapMarks::default(),
            press: None,
            drag: None,
            drop: None,
            notice: None,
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
    /// Every window marked for close gets the same polite close request as the `RemoveWindow` keybind.
    pub(crate) fn map_begin_close(&mut self) {
        let mut doomed: Vec<u32> = Vec::new();
        if let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) {
            map.closing = Some(Instant::now());
            (map.press, map.drag, map.drop) = (None, None, None);
            doomed = map.marks.close.drain().collect();
        }
        doomed.sort_unstable();
        doomed.into_iter().for_each(|id| self.close_window(id));
        self.nudge_render();
    }

    /// Hard stop, for when the grabs were taken away from under the map.
    pub(crate) fn map_abort(&mut self) {
        // A closing map is still folding away: its grabs letting go is the expected end.
        if let Some(map) = self.bar_runtime.popup.map.take_if(|m| m.closing.is_none()) {
            let mut doomed: Vec<u32> = map.marks.close.into_iter().collect();
            doomed.sort_unstable();
            doomed.into_iter().for_each(|id| self.close_window(id));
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
        if let Some((id, (px, py))) = map.press {
            let local = ((global.x - map.origin.0) as f32, (global.y - map.origin.1) as f32);
            if map.drag.is_none() && (global.x - px).hypot(global.y - py) > DRAG_SLOP {
                map.drag = Some(DragState { id, pos: local });
                map.selected = Some(id);
                (map.group_sel, map.panel_sel, map.hover) = (None, None, None);
            }
            if let Some(drag) = map.drag.as_mut() {
                drag.pos = local;
                map.drop = map.layout.as_ref().and_then(|l| drop_target(l, local.0, local.1));
                self.nudge_render();
                return;
            }
        }
        let over = if let MapHit::Row(id) = hit { Some(id) } else { None };
        let mut redraw = false;
        if let MapHit::Result(i) = hit {
            if map.result_sel != i {
                map.result_sel = i;
                redraw = true;
            }
        }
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
                let Some(map) = self.bar_runtime.popup.map.as_mut() else { return false };
                let (x, y) = ((global.x - map.origin.0) as f32, (global.y - map.origin.1) as f32);
                let button_rect = map
                    .layout
                    .as_ref()
                    .and_then(|l| l.panels.iter().flat_map(|p| &p.rows).chain(l.strip.iter().flat_map(|s| &s.rows)).find(|r| r.id == id))
                    .and_then(|r| close_button_rect(r.rect));
                if button_rect.is_some_and(|b| x >= b.x && x < b.x + b.w && y >= b.y && y < b.y + b.h) {
                    map.marks.mark_close(id);
                } else {
                    map.press = Some((id, (global.x, global.y)));
                }
                self.nudge_render();
                false
            }
            MapHit::Group(col, row) if button == BTN_LEFT => {
                let output = self.bar_runtime.popup.map.as_ref().map(|m| m.output.clone()).unwrap_or_default();
                self.bar_runtime.popup.map_commit = Some((CommitTarget::Group { output, col, row }, PointerWarp::Stay));
                self.map_begin_close();
                true
            }
            MapHit::Item(i) if button == BTN_LEFT => self.map_activate_item(i),
            MapHit::Result(i) if button == BTN_LEFT => self.map_commit_result(i),
            _ => false,
        }
    }

    /// A left release: a press on a window that never became a drag commits it; a drag drops
    /// the window on the group under the pointer. True when the map closed.
    pub(crate) fn map_pointer_release(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>, button: u32) -> bool {
        if button != BTN_LEFT {
            return false;
        }
        let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) else { return false };
        let Some((id, _)) = map.press.take() else { return false };
        if map.drag.take().is_none() {
            self.bar_runtime.popup.map_commit = Some((CommitTarget::Window(id), PointerWarp::Follow));
            self.map_begin_close();
            return true;
        }
        map.drop = None;
        let local = ((global.x - map.origin.0) as f32, (global.y - map.origin.1) as f32);
        let target = map.layout.as_ref().and_then(|l| drop_target(l, local.0, local.1));
        if let Some(to) = target {
            self.map_move_window(id, to);
        }
        self.nudge_render();
        false
    }

    /// Queues moving window `id` into group `to` (column, row). The model move re-focuses and
    /// re-lays out, which takes the keyboard and pointer locks the map's grabs are holding while
    /// they handle an event, so `run_map_edits` performs it once the grabs have returned. A move
    /// onto the window's own group does nothing.
    fn map_move_window(&mut self, id: u32, to: (usize, usize)) -> bool {
        let Some(map) = self.bar_runtime.popup.map.as_ref() else { return false };
        let Some(from) = MapSelection::Window(id).group(&map.data) else { return false };
        if from == to || self.bar_runtime.popup.map_edits.len() >= MAP_EDITS_MAX {
            return false;
        }
        self.bar_runtime.popup.map_edits.push(MapEdit::Move { id, from, to });
        true
    }

    /// Runs the queued map edits; called with no grab handling an event. The queue is taken first,
    /// so an edit can never queue another one into this run.
    pub(crate) fn run_map_edits(&mut self) {
        let edits = std::mem::take(&mut self.bar_runtime.popup.map_edits);
        for edit in edits {
            let Some(map) = self.bar_runtime.popup.map.as_ref() else { return };
            let output = map.output.clone();
            match edit {
                MapEdit::Move { id, from, to } => {
                    if self.move_window_in_model(&output, id, to) {
                        if let Some(map) = self.bar_runtime.popup.map.as_mut() {
                            map.marks.record_move(id, from);
                        }
                    }
                }
                MapEdit::UndoMove { id, from } => {
                    self.move_window_in_model(&output, id, from);
                }
            }
        }
        self.nudge_render();
    }

    /// The model side of a map move: `move_window_to_group`, then the reveal, focus and layout
    /// the keyboard move (`move_focused_window_by_direction`) runs after it.
    pub(crate) fn move_window_in_model(&mut self, output: &str, id: u32, (col, row): (usize, usize)) -> bool {
        use crate::model::{geometry::Rect, grid::RevealKind, tiling::SplitDirection};
        use crate::state::Transition;
        let Some(monitor_id) = self
            .space
            .outputs()
            .find(|o| o.name() == output)
            .and_then(|o| o.user_data().get::<crate::state::MonitorId>().map(|m| m.0))
        else {
            return false;
        };
        let Some(monitor) = self.workspace.monitor(monitor_id) else { return false };
        if monitor.locate(id).is_none() || monitor.columns().get(col).and_then(|c| c.groups().get(row)).is_none() {
            return false;
        }
        let split = monitor
            .find_first_leaf_id(col, row)
            .and_then(|target| self.window_rect(target))
            .map(Rect::longer_axis)
            .unwrap_or(SplitDirection::Horizontal);
        self.set_active_monitor(monitor_id);
        let Some(monitor) = self.workspace.monitor_mut(monitor_id) else { return false };
        monitor.move_window_to_group(id, col, row, split);
        let revealed = monitor.locate(id).and_then(|(c, r)| {
            let kind = monitor.reveal_slot(c, r, None).map(|(kind, _, _)| kind);
            monitor.focus_window(id);
            kind
        });
        match revealed {
            Some(RevealKind::Scrolled { down }) => self.pending_transition = Some(Transition::Scroll { down }),
            Some(RevealKind::Rotated { right }) => self.pending_transition = Some(Transition::Rotate { right }),
            Some(RevealKind::Swapped) => self.pending_transition = Some(Transition::Reveal),
            Some(RevealKind::AlreadyVisible) | None => {}
        }
        self.apply_layout();
        self.ipc_dirty = true;
        true
    }

    /// Marks the selected window (a no-op unless a window is selected).
    fn map_mark_selected(&mut self, command: MapCommand) {
        let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) else { return };
        let Some(MapSelection::Window(id)) = map.selection() else { return };
        match command {
            MapCommand::MarkClose => map.marks.mark_close(id),
            MapCommand::MarkCut => map.marks.mark_cut(id),
            MapCommand::MarkCopy => map.marks.mark_copy(id),
            _ => return,
        }
        self.nudge_render();
    }

    /// Paste onto the selected group: moves the cut window there, or launches the copied
    /// window's app into it.
    fn map_paste(&mut self) {
        let Some(map) = self.bar_runtime.popup.map.as_ref().filter(|m| m.closing.is_none()) else { return };
        let Some(to) = map.selection().and_then(|s| s.group(&map.data)) else { return };
        let (cut, copied) = (map.marks.cut, map.marks.copied);
        if let Some(id) = cut {
            self.map_move_window(id, to);
        } else if let Some(id) = copied {
            self.map_launch_copy(id, to);
        }
        self.nudge_render();
    }

    /// Starts a new instance of `id`'s app in group `to`; the map stays open. An app with no
    /// desktop entry raises a notice instead.
    fn map_launch_copy(&mut self, id: u32, (col, row): (usize, usize)) {
        let (app_id, _) = self.window_identity(id);
        let (_, apps, _) = map_search::catalog();
        let entry = app_id.as_deref().and_then(|a| map_search::match_app(a, &apps));
        let Some(map) = self.bar_runtime.popup.map.as_mut() else { return };
        let Some(entry) = entry else {
            let rect = map
                .layout
                .as_ref()
                .and_then(|l| l.panels.iter().flat_map(|p| &p.rows).chain(l.strip.iter().flat_map(|s| &s.rows)).find(|r| r.id == id))
                .map(|r| r.rect);
            if let Some(rect) = rect {
                map.notice = Some((rect, format!("can't duplicate {}", app_id.as_deref().unwrap_or("this window")), Instant::now()));
            }
            return;
        };
        let kind = ResultKind::App { id: entry.id.clone(), exec: entry.exec.clone(), terminal: entry.terminal };
        let Some(command) = map_search::launch_command(&kind, &map.terminal) else { return };
        let output = map.output.clone();
        // Deferred like a move: focusing the group takes the keyboard lock the grab holds.
        self.bar_runtime.popup.map_commit =
            Some((CommitTarget::Launch { output, group: Some((col, row)), command, kind }, PointerWarp::Stay));
    }

    /// Pops one undo step: un-marks a close or cut, or moves a pasted window back.
    fn map_undo(&mut self) {
        let Some(map) = self.bar_runtime.popup.map.as_mut().filter(|m| m.closing.is_none()) else { return };
        if let Some(UndoAction::Move { id, from }) = map.marks.undo() {
            if self.bar_runtime.popup.map_edits.len() < MAP_EDITS_MAX {
                self.bar_runtime.popup.map_edits.push(MapEdit::UndoMove { id, from });
            }
        }
        self.nudge_render();
    }

    /// Commits the selection (Enter, or the modifier release of a cycle). True: the map closed.
    fn map_commit_selection(&mut self) -> bool {
        let Some(map) = self.bar_runtime.popup.map.as_ref() else { return false };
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

    /// The keyboard modifiers changed while the map is open. Commits a cycle once every
    /// modifier of its chord is up. True when the map closed.
    pub(crate) fn map_modifiers_changed(&mut self, ctrl: bool, alt: bool, logo: bool, shift: bool) -> bool {
        let Some(map) = self.bar_runtime.popup.map.as_ref().filter(|m| m.closing.is_none()) else { return false };
        let Some(mask) = map.release_mods else { return false };
        if mask.overlaps(ModMask { ctrl, alt, logo, shift }) {
            return false;
        }
        // A side-panel row under the pointer is not something to run by letting go of a key.
        if matches!(map.selection(), Some(MapSelection::Item(_))) {
            self.map_begin_close();
            return true;
        }
        self.map_commit_selection()
    }

    /// The `MapCycle`/`MapCycleBack` keybinds: open the map in cycle mode, or advance it.
    pub(crate) fn map_cycle(&mut self, back: bool) {
        let chord = self.bar_runtime.popup.cycle_mods.take().filter(|m| m.any());
        if !self.map_is_open() {
            let Some(output) = self.active_monitor_output() else { return };
            let Some(geo) = self.space.output_geometry(&output) else { return };
            let name = output.name();
            let Some((anchor, side)) = self.bar_runtime.minimap_anchor(&name) else { return };
            self.open_map(&name, (geo.loc.x as f64, geo.loc.y as f64), anchor, side);
        } else if self.bar_runtime.popup.map.as_ref().is_some_and(|m| m.cycle.is_some()) {
            if let Some(map) = self.bar_runtime.popup.map.as_mut() {
                if let Some(list) = map.cycle.as_ref() {
                    if let Some(id) = cycle_step(list, map.selected.filter(|_| map.group_sel.is_none() && map.panel_sel.is_none()), back) {
                        map.select(MapSelection::Window(id));
                    }
                }
                map.release_mods = map.release_mods.or(chord);
            }
            self.nudge_render();
            return;
        }
        let Some(output) = self.bar_runtime.popup.map.as_ref().filter(|m| m.closing.is_none()).map(|m| m.output.clone()) else { return };
        let list = self.map_cycle_snapshot(&output);
        let Some(map) = self.bar_runtime.popup.map.as_mut() else { return };
        // A window the history lacks is reachable too, so a one-entry list selects itself.
        let first = if back { list.last().copied() } else { cycle_start(&list) };
        if let Some(id) = first {
            map.select(MapSelection::Window(id));
        }
        map.searching = false;
        map.query.clear();
        map.cycle = Some(list);
        map.release_mods = chord;
        self.nudge_render();
    }

    /// The cycle list for `output`, read from the model now.
    fn map_cycle_snapshot(&self, output: &str) -> Vec<u32> {
        let grid = self
            .space
            .outputs()
            .find(|o| o.name() == output)
            .and_then(|o| o.user_data().get::<crate::state::MonitorId>().map(|m| m.0))
            .and_then(|id| self.workspace.monitor(id));
        let data = collect_inputs(self, output, grid, false).data;
        let dwell = Duration::from_millis(self.config.bar.for_output(output).map.cycle_dwell_ms);
        let settled: Vec<u32> = self.focus_history.settled(dwell).map(|e| e.id).collect();
        cycle_list(&settled, &data)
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
        // Cycle mode takes only Escape, Enter and the arrows (and hjkl); typing is ignored.
        if map.cycle.is_some() && matches!(key, MapKey::Char(_) | MapKey::Backspace | MapKey::Ctrl(_) | MapKey::Delete) {
            let vim_move = map.keys == BarMapKeys::Vim && matches!(key, MapKey::Char('h' | 'j' | 'k' | 'l'));
            if !vim_move {
                return false;
            }
        }
        let command = map_command(map.keys, map.searching, !map.query.is_empty(), key);
        match command {
            MapCommand::Close => {
                self.map_begin_close();
                true
            }
            MapCommand::Commit if !map.query.is_empty() && (map.searching || map.keys != BarMapKeys::Vim) => {
                let i = map.result_sel;
                self.map_commit_result(i)
            }
            MapCommand::Commit => self.map_commit_selection(),
            MapCommand::Move(dir) => {
                map.cycle = None;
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
                map.launch_group = launch_group(map.selection(), &map.data);
                map.searching = true;
                self.nudge_render();
                false
            }
            MapCommand::EndSearch => {
                map.searching = false;
                self.nudge_render();
                false
            }
            MapCommand::CancelSearch => {
                map.searching = false;
                map.query.clear();
                self.nudge_render();
                false
            }
            MapCommand::ClearQuery => {
                map.query.clear();
                self.nudge_render();
                false
            }
            MapCommand::Backspace => {
                map.query.pop();
                map.result_sel = 0;
                self.nudge_render();
                false
            }
            MapCommand::ResultMove(by) => {
                let n = map.results.len() as i32;
                if n > 0 {
                    map.result_sel = (map.result_sel as i32 + by).rem_euclid(n) as usize;
                    self.nudge_render();
                }
                false
            }
            MapCommand::SearchChar(c) => {
                if !map.searching {
                    map.launch_group = launch_group(map.selection(), &map.data);
                    map.searching = true;
                }
                map.query.push(c);
                map.result_sel = 0;
                self.nudge_render();
                false
            }
            MapCommand::MarkClose | MapCommand::MarkCut | MapCommand::MarkCopy => {
                self.map_mark_selected(command);
                false
            }
            MapCommand::Paste => {
                self.map_paste();
                false
            }
            MapCommand::Undo => {
                self.map_undo();
                false
            }
            MapCommand::None => false,
        }
    }

    /// Commits search result `i`: a window is focused; an app or command starts in the group
    /// the search began on. True when the map closed.
    fn map_commit_result(&mut self, i: usize) -> bool {
        let Some(map) = self.bar_runtime.popup.map.as_ref() else { return false };
        let Some(result) = map.results.get(i) else { return false };
        let commit = match &result.kind {
            ResultKind::Window(id) => (CommitTarget::Window(*id), PointerWarp::Follow),
            kind => {
                let Some(command) = map_search::launch_command(kind, &map.terminal) else { return false };
                let target = CommitTarget::Launch { output: map.output.clone(), group: map.launch_group, command, kind: kind.clone() };
                (target, PointerWarp::Stay)
            }
        };
        self.bar_runtime.popup.map_commit = Some(commit);
        self.map_begin_close();
        true
    }

    /// Focus the window the map committed to. Runs once the grabs are released: the keyboard
    /// grab holds the keyboard lock while it handles a key, and a warp is skipped under a grab.
    pub(crate) fn run_map_commit(&mut self) {
        self.run_map_edits();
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
            CommitTarget::Launch { output, group, command, kind } => {
                let monitor = self
                    .space
                    .outputs()
                    .find(|o| o.name() == output)
                    .and_then(|o| o.user_data().get::<crate::state::MonitorId>().map(|m| m.0));
                if let (Some(monitor), Some((col, row))) = (monitor, group) {
                    self.focus_group_at(monitor, col, row);
                }
                self.spawn_command(&command);
                if self.config.bar.for_output(&output).map.history {
                    map_search::record_launch(&kind);
                }
            }
        }
        self.ipc_dirty = true;
    }
}

#[cfg(test)]
#[path = "bar_map_tests.rs"]
mod tests;

//! The minimap bar module: every column as a vertical stack of group cells,
//! each stack slid so its active group sits on one shared center row (exactly
//! what is on screen), with a frame around the visible band.
//!
//! The layout is pure and works in "abstract" coordinates, `along` the edge and
//! `across` it. A top or bottom edge maps along to x and across to y; a left or
//! right edge transposes that, so columns run down the edge and stacks run
//! across it. Clicking a cell is meant to focus its group; hit-testing is
//! phase 4, so nothing sends the module events yet.

use std::ops::Range;
use std::time::Instant;

use crate::bar_layout::Orientation;
use crate::bar_modules::{BarModule, ClickButton, EdgeInfo, ModuleAction, ModuleContext, ModuleEvent};
use crate::bar_scene::{AnimHint, BarScene, ItemKind, LocalRect, Rgba};
use crate::config::{BarMinimapConfig, BarPaletteColor};
use crate::model::grid::Monitor;
use crate::model::traits::CountWindows;
use crate::state::Transition;

/// Space between the band frame and the cells it surrounds, and the margin the
/// strip keeps at both ends so the frame is never clipped.
pub(crate) const FRAME_PAD: f32 = 2.0;
const FRAME_WIDTH: f32 = 1.0;
const GLOW_SOFTNESS: f32 = 3.0;
const TIP_ALPHA: f32 = 0.4;

const KEY_FRAME: u64 = 1 << 61;
const KEY_GLOW: u64 = (1 << 61) + 1;
const GHOST: u64 = 1 << 62;
/// Set on the key of the extra outline a stacked group's cell wears.
const STACK_RING: u64 = 1 << 60;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ColumnSnap {
    pub id: u32,
    /// Per group, top to bottom: whether it holds windows.
    pub filled: Vec<bool>,
    /// Per group, top to bottom: whether it is stacked.
    pub stacked: Vec<bool>,
    pub active: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    pub columns: Vec<ColumnSnap>,
    pub band: Range<usize>,
    /// The column holding keyboard focus.
    pub focus_col: usize,
}

pub(crate) fn snapshot_of(grid: Option<&Monitor>, stacked: &std::collections::HashSet<u32>) -> Snapshot {
    let Some(m) = grid else { return Snapshot::default() };
    Snapshot {
        columns: m
            .columns()
            .iter()
            .map(|c| ColumnSnap {
                id: c.id(),
                filled: c.groups().iter().map(|g| g.count_windows() > 0).collect(),
                stacked: c.groups().iter().map(|g| g.window_ids().first().is_some_and(|id| stacked.contains(id))).collect(),
                active: c.active_row(),
            })
            .collect(),
        band: m.band(),
        focus_col: m.active_column(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Metrics {
    pub along: f32,
    pub across: f32,
    pub gap: f32,
    /// The bar's thickness: the room a stack has across the edge.
    pub extent: f32,
    pub max_depth: Option<usize>,
}

impl Metrics {
    fn pitch_along(&self) -> f32 {
        self.along + self.gap
    }

    fn pitch_across(&self) -> f32 {
        self.across + self.gap
    }

    /// Across-position of the center row's cells.
    pub(crate) fn center_across(&self) -> f32 {
        (self.extent - self.across) / 2.0
    }

    /// How many groups fit above (and below) the center row, capped by `max_depth`.
    pub(crate) fn depth_limit(&self) -> usize {
        // Count a row that only partly fits: it is clipped at the bar edge
        // rather than dropped, so larger cells still show their neighbors.
        // Row k's near edge sits k pitches out minus half a cell; it shows if
        // that edge is inside the bar.
        let reach = (self.extent + self.across) / 2.0;
        let fit = ((reach / self.pitch_across()).ceil() as usize).saturating_sub(1);
        self.max_depth.map_or(fit, |d| d.min(fit))
    }
}

pub(crate) fn palette_color(color: BarPaletteColor, palette: &crate::bar_modules::BarPalette) -> Rgba {
    match color {
        BarPaletteColor::Foreground => palette.text,
        BarPaletteColor::Accent => palette.accent,
        BarPaletteColor::Muted => palette.muted,
        BarPaletteColor::Glow => palette.glow,
        BarPaletteColor::Fixed(c) => [c.r(), c.g(), c.b(), c.a()],
    }
}

/// Each drawn cell's rect in module-local coordinates, keyed like the scene's items: where the
/// map view's panels grow from.
pub(crate) fn cell_rects(grid: Option<&Monitor>, cfg: &BarMinimapConfig, edge: &EdgeInfo) -> Vec<(u64, LocalRect)> {
    let m = Metrics {
        along: cfg.cell_width,
        across: cfg.cell_height,
        gap: cfg.cell_gap,
        extent: edge.thickness,
        max_depth: cfg.max_depth.map(|d| d as usize),
    };
    layout_cells(&snapshot_of(grid, &Default::default()), &m)
        .iter()
        .map(|c| (c.key, to_local(edge.orientation, c.along, c.across, m.along, m.across)))
        .collect()
}

/// Along-extent of the whole strip of `columns` columns, frame margin included.
pub(crate) fn strip_length(columns: usize, m: &Metrics) -> f32 {
    if columns == 0 {
        return 0.0;
    }
    columns as f32 * m.along + (columns - 1) as f32 * m.gap + 2.0 * FRAME_PAD
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cell {
    pub key: u64,
    pub col: usize,
    /// Rows below the column's active one (negative: above).
    pub offset: i32,
    pub filled: bool,
    /// Cut off by the depth limit with more groups beyond: drawn faded.
    pub tip: bool,
    pub along: f32,
    pub across: f32,
}

pub(crate) fn cell_key(col_id: u32, row: usize) -> u64 {
    ((col_id as u64) << 20) | (row as u64 & 0xF_FFFF)
}

/// Every drawn cell, columns left to right, each stack shifted so its active
/// group lands on the center row.
pub(crate) fn layout_cells(snap: &Snapshot, m: &Metrics) -> Vec<Cell> {
    let depth = m.depth_limit() as i32;
    let center = m.center_across();
    let mut cells = Vec::new();
    for (i, col) in snap.columns.iter().enumerate() {
        let along = FRAME_PAD + i as f32 * m.pitch_along();
        let active = col.active.min(col.filled.len().saturating_sub(1)) as i32;
        let n = col.filled.len() as i32;
        for (r, &filled) in col.filled.iter().enumerate() {
            let offset = r as i32 - active;
            if offset.abs() > depth {
                continue;
            }
            let more = (offset < 0 && r > 0) || (offset > 0 && r as i32 + 1 < n);
            cells.push(Cell {
                key: cell_key(col.id, r),
                col: i,
                offset,
                filled,
                tip: offset != 0 && offset.abs() == depth && more,
                along,
                across: center + offset as f32 * m.pitch_across(),
            });
        }
    }
    cells
}

/// A rect in abstract (along, across) terms, turned into the module's local x/y.
pub(crate) fn to_local(orientation: Orientation, along: f32, across: f32, a_len: f32, c_len: f32) -> LocalRect {
    match orientation {
        Orientation::Horizontal => LocalRect::new(along, across, a_len, c_len),
        Orientation::Vertical => LocalRect::new(across, along, c_len, a_len),
    }
}

/// The along-shift that takes a column which wraps through the strip's ends
/// from `from` to `to` without crossing the middle, mirroring
/// `RubixState::plan_rotate_move`: `Some(wrap_delta)` when the straight move
/// opposes the rotation (`right`: content moves toward larger along).
pub(crate) fn wrap_delta(from: f32, to: f32, right: bool, strip: f32) -> Option<f32> {
    let long = to - from;
    let wraps = if right { long < -0.01 } else { long > 0.01 };
    wraps.then(|| if long > 0.0 { long - strip } else { long + strip })
}

struct Motion {
    until: Instant,
    transition: Option<Transition>,
}

pub(crate) struct MinimapModule {
    cfg: BarMinimapConfig,
    snap: Snapshot,
    prev: Option<Snapshot>,
    motion: Option<Motion>,
    hover: Option<(f32, f32)>,
}

impl MinimapModule {
    pub(crate) fn new(cfg: BarMinimapConfig) -> Self {
        Self { cfg, snap: Snapshot::default(), prev: None, motion: None, hover: None }
    }

    fn metrics(&self, thickness: f32) -> Metrics {
        Metrics {
            along: self.cfg.cell_width,
            across: self.cfg.cell_height,
            gap: self.cfg.cell_gap,
            extent: thickness,
            max_depth: self.cfg.max_depth.map(|d| d as usize),
        }
    }

    fn focus_color(&self, ctx: &ModuleContext) -> Rgba {
        palette_color(self.cfg.focus_color, &ctx.palette)
    }

    /// The drawn cell under a module-local point.
    fn cell_at(&self, x: f32, y: f32, edge: &EdgeInfo) -> Option<Cell> {
        let m = self.metrics(edge.thickness);
        let (along, across) = match edge.orientation {
            Orientation::Horizontal => (x, y),
            Orientation::Vertical => (y, x),
        };
        layout_cells(&self.snap, &m).into_iter().find(|c| {
            (c.along..c.along + m.along).contains(&along) && (c.across..c.across + m.across).contains(&across)
        })
    }

    fn cell_kind(&self, cell: &Cell, snap: &Snapshot, ctx: &ModuleContext, m: &Metrics) -> ItemKind {
        let focused = cell.col == snap.focus_col && cell.offset == 0;
        let in_band = snap.band.contains(&cell.col);
        let lit = cell.offset == 0 && in_band;
        let mut color: Rgba = if focused { self.focus_color(ctx) } else { ctx.palette.text };
        if !focused {
            color[3] *= if lit { self.cfg.on_screen_opacity } else { self.cfg.offscreen_opacity };
        }
        if cell.tip {
            color[3] *= TIP_ALPHA;
        }
        let nits = if focused {
            self.cfg.focus_nits
        } else if lit {
            self.cfg.band_nits
        } else {
            None
        };
        let radii = [m.along.min(m.across) * 0.3; 4];
        if cell.filled {
            ItemKind::Shape { radii, color, nits }
        } else {
            ItemKind::Outline { radii, color, width: 1.0, nits }
        }
    }
}

/// Most window lines the tooltip lists before it counts the rest.
const TOOLTIP_LINES: usize = 8;

/// "Title (app id)" for one window, as the map names it: the title, else the app id.
fn window_line(identity: Option<&(Option<String>, Option<String>)>) -> String {
    let non_empty = |s: &Option<String>| s.as_deref().filter(|s| !s.is_empty()).map(str::to_owned);
    let (app, title) = identity.map_or((None, None), |(a, t)| (non_empty(a), non_empty(t)));
    match (title, app) {
        (Some(t), Some(a)) if t != a => format!("{t} ({a})"),
        (Some(t), _) => t,
        (None, Some(a)) => a,
        (None, None) => "Untitled".to_owned(),
    }
}

fn group_tooltip(col: usize, row: usize, lines: &[String]) -> String {
    let count = lines.len();
    let mut out = format!("Column {}, row {}: {} window{}", col + 1, row + 1, count, if count == 1 { "" } else { "s" });
    for line in lines.iter().take(TOOLTIP_LINES) {
        out.push('\n');
        out.push_str(line);
    }
    if count > TOOLTIP_LINES {
        out.push_str(&format!("\n\u{2026}and {} more", count - TOOLTIP_LINES));
    }
    out
}

impl BarModule for MinimapModule {
    fn tick(&mut self, ctx: &ModuleContext) {
        let now = snapshot_of(ctx.grid, ctx.stacked);
        if now == self.snap {
            return;
        }
        if self.snap.columns.is_empty() {
            self.snap = now;
            return;
        }
        self.prev = Some(std::mem::replace(&mut self.snap, now));
        self.motion = Some(Motion { until: ctx.now + ctx.anim_duration, transition: ctx.transition });
    }

    fn wants_grid(&self) -> bool {
        true
    }

    fn minimap_config(&self) -> Option<&BarMinimapConfig> {
        Some(&self.cfg)
    }

    fn event(&mut self, event: &ModuleEvent, edge: &EdgeInfo) -> Option<ModuleAction> {
        if let ModuleEvent::Hover { x, y } = *event {
            self.hover = Some((x, y));
            return None;
        }
        if let ModuleEvent::Scroll { up, .. } = *event {
            return Some(ModuleAction::RotateColumns { right: up == self.cfg.reverse_scroll });
        }
        if let ModuleEvent::Click { button: ClickButton::Right, .. } = *event {
            return Some(ModuleAction::OpenMap);
        }
        let ModuleEvent::Click { button: ClickButton::Left, x, y } = *event else { return None };
        let hit = self.cell_at(x, y, edge)?;
        let col = self.snap.columns.get(hit.col)?;
        let active = col.active.min(col.filled.len().saturating_sub(1)) as i32;
        let row = usize::try_from(active + hit.offset).ok()?;
        Some(ModuleAction::FocusCell { col: hit.col, row })
    }

    fn tooltip(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> Option<String> {
        let (x, y) = self.hover?;
        let hit = self.cell_at(x, y, edge)?;
        let col = self.snap.columns.get(hit.col)?;
        let active = col.active.min(col.filled.len().saturating_sub(1)) as i32;
        let row = usize::try_from(active + hit.offset).ok()?;
        let ids = ctx.grid?.columns().get(hit.col)?.groups().get(row)?.window_ids();
        let lines: Vec<String> = ids.iter().map(|id| window_line(ctx.windows.get(id))).collect();
        Some(group_tooltip(hit.col, row, &lines))
    }

    fn size_request(&self, _ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        strip_length(self.snap.columns.len(), &self.metrics(edge.thickness))
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, _length: f32) -> BarScene {
        let mut scene = BarScene::default();
        let snap = &self.snap;
        if snap.columns.is_empty() {
            return scene;
        }
        let m = self.metrics(edge.thickness);
        let o = edge.orientation;
        let cells = layout_cells(snap, &m);

        if !snap.band.is_empty() {
            let along = FRAME_PAD + snap.band.start as f32 * m.pitch_along() - FRAME_PAD;
            let a_len = snap.band.len() as f32 * m.along + (snap.band.len() - 1) as f32 * m.gap + 2.0 * FRAME_PAD;
            let across = m.center_across() - FRAME_PAD;
            let c_len = m.across + 2.0 * FRAME_PAD;
            let radii = [FRAME_PAD + 1.0; 4];
            if self.cfg.glow {
                let mut color = ctx.palette.accent;
                color[3] *= 0.5;
                scene.push(
                    KEY_GLOW,
                    to_local(o, along + GLOW_SOFTNESS, across + GLOW_SOFTNESS, (a_len - 2.0 * GLOW_SOFTNESS).max(1.0), (c_len - 2.0 * GLOW_SOFTNESS).max(1.0)),
                    ItemKind::Glow { radii, color, softness: GLOW_SOFTNESS, taper: 0.0, nits: self.cfg.band_nits },
                );
            }
            scene.push(
                KEY_FRAME,
                to_local(o, along, across, a_len, c_len),
                ItemKind::Outline { radii, color: ctx.palette.text, width: FRAME_WIDTH, nits: self.cfg.band_nits },
            );
        }

        let motion = self.motion.as_ref().filter(|mo| ctx.now < mo.until);
        let prev_cells: Vec<Cell> = match (&self.prev, motion) {
            (Some(p), Some(_)) => layout_cells(p, &m),
            _ => Vec::new(),
        };
        let transition = motion.and_then(|mo| mo.transition);
        let strip = self.snap.columns.len() as f32 * m.pitch_along();
        let local = |c: &Cell, shift_along: f32, shift_across: f32| {
            to_local(o, c.along + shift_along, c.across + shift_across, m.along, m.across)
        };

        for cell in &cells {
            let kind = self.cell_kind(cell, snap, ctx, &m);
            let before = prev_cells.iter().find(|p| p.key == cell.key);
            let mut hint = AnimHint::default();
            match (transition, before) {
                (Some(Transition::Rotate { right }), Some(p)) => {
                    if let Some(w) = wrap_delta(p.along, cell.along, right, strip) {
                        hint.from_rect = Some(local(cell, -w, 0.0));
                        hint.from_alpha = Some(0.0);
                        let prev_snap = self.prev.as_ref().unwrap_or(snap);
                        let ghost_kind = self.cell_kind(p, prev_snap, ctx, &m);
                        scene.push_hinted(
                            cell.key | GHOST,
                            local(p, w, 0.0),
                            ghost_kind,
                            AnimHint { from_rect: Some(local(p, 0.0, 0.0)), from_alpha: Some(1.0), to_alpha: Some(0.0), ..AnimHint::default() },
                        );
                    }
                }
                (Some(Transition::Scroll { down }), None) if self.column_scrolled(cell.col) => {
                    let dir = if down { 1.0 } else { -1.0 };
                    hint.from_rect = Some(local(cell, 0.0, dir * m.pitch_across()));
                    hint.from_alpha = Some(0.0);
                }
                _ => {}
            }
            if snap.columns.get(cell.col).and_then(|c| c.stacked.get(self.group_row(snap, cell))).copied().unwrap_or(false) {
                // A stacked group wears a second outline, like cards piled up.
                let (color, radii) = match &kind {
                    ItemKind::Shape { radii, color, .. } | ItemKind::Outline { radii, color, .. } => (*color, *radii),
                    _ => ([0.0; 4], [0.0; 4]),
                };
                let ring = local(cell, 0.0, 0.0);
                let grow = 1.5;
                scene.push(
                    cell.key | STACK_RING,
                    LocalRect::new(ring.x - grow, ring.y - grow, ring.w + 2.0 * grow, ring.h + 2.0 * grow),
                    ItemKind::Outline { radii: radii.map(|r| r + grow), color, width: 1.0, nits: None },
                );
            }
            scene.push_hinted(cell.key, local(cell, 0.0, 0.0), kind, hint);
        }

        if let (Some(Transition::Scroll { down }), Some(prev_snap)) = (transition, self.prev.as_ref()) {
            let dir = if down { -1.0 } else { 1.0 };
            for p in &prev_cells {
                let Some(col) = prev_snap.columns.get(p.col) else { continue };
                let scrolled = self.snap.columns.iter().find(|c| c.id == col.id).is_some_and(|c| c.active != col.active);
                if !scrolled || cells.iter().any(|c| c.key == p.key) {
                    continue;
                }
                scene.push_hinted(
                    p.key | GHOST,
                    local(p, 0.0, dir * m.pitch_across()),
                    self.cell_kind(p, prev_snap, ctx, &m),
                    AnimHint { from_rect: Some(local(p, 0.0, 0.0)), from_alpha: Some(1.0), to_alpha: Some(0.0), ..AnimHint::default() },
                );
            }
        }
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        None
    }
}

impl MinimapModule {
    /// The group row a drawn cell stands for.
    fn group_row(&self, snap: &Snapshot, cell: &Cell) -> usize {
        let Some(col) = snap.columns.get(cell.col) else { return usize::MAX };
        let active = col.active.min(col.filled.len().saturating_sub(1)) as i32;
        usize::try_from(active + cell.offset).unwrap_or(usize::MAX)
    }

    /// Whether the column at current index `col` has a different active group than before.
    fn column_scrolled(&self, col: usize) -> bool {
        let (Some(prev), Some(now)) = (self.prev.as_ref(), self.snap.columns.get(col)) else { return false };
        prev.columns.iter().find(|c| c.id == now.id).is_some_and(|c| c.active != now.active)
    }
}

#[cfg(test)]
#[path = "bar_minimap_tests.rs"]
mod tests;

//! The popup layer: tooltips and drop-down menus, drawn by the compositor above
//! everything (windows included) from the same draw list the bar uses.
//!
//! The menu data (`MenuItem`, `MenuStack`) is plain data and pure logic, so the
//! tray's dbusmenu and (later) Lua can produce the same items. Layout and scene
//! building are pure functions of that data plus a text measurer; the runtime
//! owns when they run.

use std::time::{Duration, Instant};

use crate::bar_geometry::EdgeSide;
use crate::bar_scene::{AnimHint, BarScene, FontStyle, ItemKind, LocalRect, Rgba};
use crate::bar_status::USER_ID_BASE;

/// How long the pointer rests on a module before its tooltip appears.
pub(crate) const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// How long the pointer rests on a submenu parent before it opens.
const SUBMENU_DELAY: Duration = Duration::from_millis(250);

const GAP: f32 = 6.0;
pub(crate) const MARGIN: f32 = 4.0;
const RADIUS: f32 = 8.0;
const PAD: f32 = 6.0;
const ROW_PAD_X: f32 = 8.0;
const ROW_PAD_Y: f32 = 4.0;
const MARK_W: f32 = 16.0;
const ARROW_W: f32 = 14.0;
const SEP_H: f32 = 7.0;
/// Space between a row's icon and its label.
const ICON_GAP: f32 = 6.0;
const MIN_WIDTH: f32 = 120.0;
const TIP_PAD_X: f32 = 10.0;
const TIP_PAD_Y: f32 = 6.0;
const SUBMENU_OVERLAP: f32 = 2.0;
/// Nesting bound for menus read from untrusted JSON.
pub(crate) const MAX_NEST: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuItemKind {
    Normal,
    Separator,
    Check { checked: bool },
    Radio { checked: bool },
}

/// An image registered with `bar_icons::register`, drawn left of a menu row's label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IconRef(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuItem {
    pub id: i32,
    pub label: String,
    pub kind: MenuItemKind,
    pub enabled: bool,
    pub children: Vec<MenuItem>,
    pub icon: Option<IconRef>,
}

impl MenuItem {
    fn selectable(&self) -> bool {
        self.enabled && self.kind != MenuItemKind::Separator
    }

    fn opens_submenu(&self) -> bool {
        self.selectable() && !self.children.is_empty()
    }
}

/// Who receives an activation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuSource {
    /// A custom command module; the item's `exec` is looked up by id in its latest output.
    Custom { instance: String },
    /// The volume module; item ids index the sink list it offered.
    Volume,
    /// The network module's Wi-Fi items; ids are `bar_network::ID_*` or index its access-point list.
    Network,
    /// A menu made only of the user's stateful entries.
    None,
    /// A tray item's dbusmenu: `service` is the item's bus name, `menu` its dbusmenu object path.
    /// Item ids are the dbusmenu ids.
    Tray { service: String, menu: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuOutcome {
    Stay,
    /// Close the whole stack.
    Close,
    /// An item was activated: close the stack and tell its source.
    Pick(i32),
}

fn replace_in(items: &mut [MenuItem], id: i32, children: Vec<MenuItem>) -> bool {
    for item in items {
        if item.id == id {
            item.children = children;
            return true;
        }
        if replace_in(&mut item.children, id, children.clone()) {
            return true;
        }
    }
    false
}

fn next_selectable(items: &[MenuItem], from: Option<usize>, down: bool) -> Option<usize> {
    let n = items.len() as isize;
    if n == 0 {
        return None;
    }
    let start = match (from, down) {
        (Some(i), _) => i as isize,
        (None, true) => -1,
        (None, false) => n,
    };
    (1..=n)
        .map(|step| (start + if down { step } else { -step }).rem_euclid(n) as usize)
        .find(|&i| items[i].selectable())
}

/// The open levels of a menu. `levels[d]` is the highlighted row of level `d`;
/// level `d + 1` shows the children of that row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuStack {
    root: Vec<MenuItem>,
    levels: Vec<Option<usize>>,
    /// When the pointer came to rest on a submenu parent in the deepest level.
    rest: Option<Instant>,
}

impl MenuStack {
    pub(crate) fn new(root: Vec<MenuItem>) -> Self {
        Self { root, levels: vec![None], rest: None }
    }

    pub(crate) fn depth(&self) -> usize {
        self.levels.len()
    }

    /// Sets the check mark of the root item `id`. True when it changed.
    pub(crate) fn set_checked(&mut self, id: i32, on: bool) -> bool {
        let Some(item) = self.root.iter_mut().find(|i| i.id == id) else { return false };
        match &mut item.kind {
            MenuItemKind::Check { checked } if *checked != on => {
                *checked = on;
                true
            }
            _ => false,
        }
    }

    /// Ids of the rows whose submenus are open, outermost first.
    pub(crate) fn open_parents(&self) -> Vec<i32> {
        (0..self.levels.len().saturating_sub(1))
            .filter_map(|d| self.highlight_at(d).and_then(|h| self.items_at(d).get(h)).map(|i| i.id))
            .collect()
    }

    /// Replaces the children of item `parent` (0 replaces the root, as dbusmenu's root id does)
    /// and keeps the highlighted rows that still exist, found again by id.
    pub(crate) fn replace_children(&mut self, parent: i32, children: Vec<MenuItem>) -> bool {
        let path: Vec<Option<i32>> = (0..self.levels.len())
            .map(|d| self.highlight_at(d).and_then(|h| self.items_at(d).get(h)).map(|i| i.id))
            .collect();
        let before = self.root.clone();
        if parent == 0 {
            self.root = children;
        } else if !replace_in(&mut self.root, parent, children) {
            return false;
        }
        if self.root == before {
            return false;
        }
        let mut levels = Vec::new();
        let mut items: &[MenuItem] = &self.root;
        for (d, id) in path.iter().enumerate() {
            let index = id.and_then(|id| items.iter().position(|i| i.id == id));
            levels.push(index);
            match index {
                Some(i) if d + 1 < path.len() && items[i].opens_submenu() => items = &items[i].children,
                _ => break,
            }
        }
        self.levels = levels;
        self.rest = None;
        true
    }

    pub(crate) fn items_at(&self, depth: usize) -> &[MenuItem] {
        let mut items: &[MenuItem] = &self.root;
        for level in self.levels.iter().take(depth) {
            let Some(item) = level.and_then(|h| items.get(h)) else { return &[] };
            items = &item.children;
        }
        items
    }

    pub(crate) fn highlight_at(&self, depth: usize) -> Option<usize> {
        self.levels.get(depth).copied().flatten()
    }

    fn open_submenu(&mut self) -> bool {
        let depth = self.levels.len() - 1;
        let Some(item) = self.highlight_at(depth).and_then(|h| self.items_at(depth).get(h)) else { return false };
        if !item.opens_submenu() {
            return false;
        }
        let first = next_selectable(&item.children, None, true);
        self.levels.push(first);
        self.rest = None;
        true
    }

    pub(crate) fn key(&mut self, key: NavKey) -> MenuOutcome {
        self.rest = None;
        let depth = self.levels.len() - 1;
        match key {
            NavKey::Up | NavKey::Down => {
                let next = next_selectable(self.items_at(depth), self.levels[depth], key == NavKey::Down);
                if next.is_some() {
                    self.levels[depth] = next;
                }
            }
            NavKey::Right => {
                self.open_submenu();
            }
            NavKey::Left | NavKey::Escape => {
                if depth == 0 {
                    return MenuOutcome::Close;
                }
                self.levels.pop();
            }
            NavKey::Enter => {
                let Some(item) = self.highlight_at(depth).and_then(|h| self.items_at(depth).get(h)) else {
                    return MenuOutcome::Stay;
                };
                if item.opens_submenu() {
                    self.open_submenu();
                } else if item.selectable() {
                    return MenuOutcome::Pick(item.id);
                }
            }
        }
        MenuOutcome::Stay
    }

    /// A pointer motion: `hit` is the topmost level under the pointer and its row. Selects an
    /// enabled row; a separator, a disabled row or nowhere clears that level's selection
    /// (nowhere: the deepest level's). A submenu parent opens once the pointer has rested.
    pub(crate) fn pointer(&mut self, hit: Option<(usize, Option<usize>)>, now: Instant) {
        let Some((depth, row)) = hit else {
            let last = self.levels.len() - 1;
            self.levels[last] = None;
            self.rest = None;
            return;
        };
        if depth >= self.levels.len() {
            return;
        }
        let row = row.filter(|&r| self.items_at(depth).get(r).is_some_and(MenuItem::selectable));
        if self.levels[depth] == row {
            return;
        }
        self.levels.truncate(depth + 1);
        self.levels[depth] = row;
        self.rest = row.filter(|&r| self.items_at(depth)[r].opens_submenu()).map(|_| now);
    }

    /// When the pointer's rest on a submenu parent opens it, if one is waiting.
    pub(crate) fn rest_due(&self) -> Option<Instant> {
        self.rest.map(|since| since + SUBMENU_DELAY)
    }

    /// Opens the submenu the pointer has rested on, with nothing selected in it.
    pub(crate) fn open_rested(&mut self, now: Instant) {
        if self.rest_due().is_some_and(|due| now >= due) {
            self.rest = None;
            self.levels.push(None);
        }
    }

    pub(crate) fn click(&mut self, depth: usize, row: usize) -> MenuOutcome {
        let Some(item) = self.items_at(depth).get(row) else { return MenuOutcome::Stay };
        if !item.selectable() {
            return MenuOutcome::Stay;
        }
        if item.opens_submenu() {
            if self.levels[depth] != Some(row) || self.levels.len() == depth + 1 {
                self.levels.truncate(depth + 1);
                self.levels[depth] = Some(row);
                self.levels.push(None);
            }
            self.rest = None;
            return MenuOutcome::Stay;
        }
        MenuOutcome::Pick(item.id)
    }
}

// ---- layout ----

pub(crate) struct LevelLayout {
    pub rect: LocalRect,
    /// One rect per item, full level width, in output-local px.
    pub rows: Vec<LocalRect>,
}

#[derive(Default)]
pub(crate) struct MenuLayout {
    pub levels: Vec<LevelLayout>,
}

impl MenuLayout {
    /// The topmost level under the point, and the row in it, if any.
    pub(crate) fn hit(&self, x: f32, y: f32) -> Option<(usize, Option<usize>)> {
        let inside = |r: &LocalRect| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let (depth, level) = self.levels.iter().enumerate().rev().find(|(_, l)| inside(&l.rect))?;
        Some((depth, level.rows.iter().position(inside)))
    }
}

/// Width of the icon column of a level: the text height plus a gap, or nothing when no row has an icon.
fn icon_column(items: &[MenuItem], line_h: f32) -> f32 {
    if items.iter().any(|i| i.icon.is_some()) { line_h + ICON_GAP } else { 0.0 }
}

pub(crate) fn clamp_into(x: f32, y: f32, w: f32, h: f32, out: (f32, f32)) -> (f32, f32) {
    (
        x.min(out.0 - MARGIN - w).max(MARGIN),
        y.min(out.1 - MARGIN - h).max(MARGIN),
    )
}

/// Where a popup of size `w` x `h` goes next to `anchor`: inward from the bar's
/// edge, centered on the anchor across the edge's axis when `centered`.
pub(crate) fn place_beside(anchor: LocalRect, side: EdgeSide, w: f32, h: f32, centered: bool) -> (f32, f32) {
    let along_x = if centered { anchor.x + (anchor.w - w) / 2.0 } else { anchor.x };
    let along_y = if centered { anchor.y + (anchor.h - h) / 2.0 } else { anchor.y };
    match side {
        EdgeSide::Top => (along_x, anchor.y + anchor.h + GAP),
        EdgeSide::Bottom => (along_x, anchor.y - GAP - h),
        EdgeSide::Left => (anchor.x + anchor.w + GAP, along_y),
        EdgeSide::Right => (anchor.x - GAP - w, along_y),
    }
}

pub(crate) fn layout_menu(
    stack: &MenuStack,
    anchor: LocalRect,
    side: EdgeSide,
    out: (f32, f32),
    measure: &dyn Fn(&str) -> (f32, f32),
) -> MenuLayout {
    let line_h = measure("Ag").1;
    let row_h = line_h + 2.0 * ROW_PAD_Y;
    let mut layout = MenuLayout::default();
    for depth in 0..stack.depth() {
        let items = stack.items_at(depth);
        if items.is_empty() {
            break;
        }
        let text_w = items.iter().map(|i| measure(&i.label).0).fold(0.0_f32, f32::max);
        let w = (text_w + 2.0 * ROW_PAD_X + MARK_W + ARROW_W + icon_column(items, line_h)).max(MIN_WIDTH);
        let heights: Vec<f32> =
            items.iter().map(|i| if i.kind == MenuItemKind::Separator { SEP_H } else { row_h }).collect();
        let h = heights.iter().sum::<f32>() + 2.0 * PAD;
        let parent = if depth > 0 { layout.levels.last().zip(stack.highlight_at(depth - 1)) } else { None };
        let (x, y) = match parent {
            Some((parent, row)) => {
                let row_y = parent.rows.get(row).map_or(parent.rect.y, |r| r.y);
                let right = parent.rect.x + parent.rect.w - SUBMENU_OVERLAP;
                let x = if right + w > out.0 - MARGIN { parent.rect.x - w + SUBMENU_OVERLAP } else { right };
                (x, row_y - PAD)
            }
            None => place_beside(anchor, side, w, h, false),
        };
        let (x, y) = clamp_into(x, y, w, h, out);
        let mut row_y = y + PAD;
        let rows = heights
            .iter()
            .map(|&rh| {
                let r = LocalRect::new(x, row_y, w, rh);
                row_y += rh;
                r
            })
            .collect();
        layout.levels.push(LevelLayout { rect: LocalRect::new(x, y, w, h), rows });
    }
    layout
}

// ---- scenes ----

pub(crate) struct PopupColors {
    pub surface: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub font: FontStyle,
}

fn panel(scene: &mut BarScene, key: u64, rect: LocalRect, colors: &PopupColors) {
    scene.push(key, rect, ItemKind::Shape { radii: [RADIUS; 4], color: colors.surface, nits: None });
    scene.push(key + 1, rect, ItemKind::Outline { radii: [RADIUS; 4], color: colors.border, width: 1.0, nits: None });
}

fn text(scene: &mut BarScene, key: u64, x: f32, y: f32, size: (f32, f32), label: &str, color: Rgba, colors: &PopupColors) {
    scene.push(
        key,
        LocalRect::new(x, y, size.0, size.1),
        ItemKind::Text { text: label.to_owned(), font: colors.font.clone(), color },
    );
}

pub(crate) fn tooltip_scene(
    body: &str,
    anchor: LocalRect,
    side: EdgeSide,
    out: (f32, f32),
    colors: &PopupColors,
    measure: &dyn Fn(&str) -> (f32, f32),
) -> BarScene {
    let lines: Vec<&str> = body.lines().collect();
    let line_h = measure("Ag").1;
    let text_w = lines.iter().map(|l| measure(l).0).fold(0.0_f32, f32::max);
    let (w, h) = (text_w + 2.0 * TIP_PAD_X, lines.len() as f32 * line_h + 2.0 * TIP_PAD_Y);
    let (x, y) = place_beside(anchor, side, w, h, true);
    let (x, y) = clamp_into(x, y, w, h, out);
    let mut scene = BarScene::default();
    panel(&mut scene, 1, LocalRect::new(x, y, w, h), colors);
    for (i, line) in lines.iter().enumerate() {
        let size = (measure(line).0, line_h);
        text(&mut scene, 10 + i as u64, x + TIP_PAD_X, y + TIP_PAD_Y + i as f32 * line_h, size, line, colors.text, colors);
    }
    scene
}

pub(crate) fn menu_scene(
    layout: &MenuLayout,
    stack: &MenuStack,
    colors: &PopupColors,
    measure: &dyn Fn(&str) -> (f32, f32),
) -> BarScene {
    let mut scene = BarScene::default();
    let line_h = measure("Ag").1;
    for (depth, level) in layout.levels.iter().enumerate() {
        let base = (depth as u64 + 1) << 32;
        panel(&mut scene, base, level.rect, colors);
        let items = stack.items_at(depth);
        let icon_col = icon_column(items, line_h);
        if let Some(r) = stack.highlight_at(depth).and_then(|h| level.rows.get(h)) {
            let mut color = colors.accent;
            color[3] *= 0.3;
            let rect = LocalRect::new(r.x + 3.0, r.y, r.w - 6.0, r.h);
            scene.push_hinted(base + 2, rect, ItemKind::Shape { radii: [5.0; 4], color, nits: None }, AnimHint { duration: Some(Duration::ZERO), ..AnimHint::default() });
        }
        for (i, (item, row)) in items.iter().zip(&level.rows).enumerate() {
            let key = base + 100 + i as u64 * 4;
            if item.kind == MenuItemKind::Separator {
                let mut color = colors.border;
                color[3] *= 0.6;
                scene.push(key, LocalRect::new(row.x + ROW_PAD_X, row.y + row.h / 2.0, row.w - 2.0 * ROW_PAD_X, 1.0), ItemKind::Shape { radii: [0.0; 4], color, nits: None });
                continue;
            }
            let color = if item.enabled { colors.text } else { colors.muted };
            let y = row.y + (row.h - line_h) / 2.0;
            let mark = match item.kind {
                MenuItemKind::Check { checked: true } => Some("\u{2713}"),
                MenuItemKind::Radio { checked: true } => Some("\u{2022}"),
                _ => None,
            };
            if let Some(mark) = mark {
                text(&mut scene, key + 1, row.x + ROW_PAD_X, y, (measure(mark).0, line_h), mark, color, colors);
            }
            let mut label_x = row.x + ROW_PAD_X + MARK_W;
            if let Some(icon) = item.icon {
                let rect = LocalRect::new(label_x, y, line_h, line_h);
                scene.push(key + 3, rect, ItemKind::Icon { image: icon.0, size: line_h });
            }
            label_x += icon_col;
            text(&mut scene, key, label_x, y, (measure(&item.label).0, line_h), &item.label, color, colors);
            if !item.children.is_empty() {
                let arrow = "\u{203A}";
                let aw = measure(arrow).0;
                text(&mut scene, key + 2, row.x + row.w - ROW_PAD_X - aw, y, (aw, line_h), arrow, color, colors);
            }
        }
    }
    scene
}

// ---- state ----

/// The module the pointer is resting on, for the tooltip.
pub(crate) struct Hover {
    pub output: String,
    pub module: usize,
    pub since: Instant,
    /// The delay has passed; the tooltip may show.
    pub elapsed: bool,
    /// A click hid the tooltip; it stays hidden until the pointer leaves the module.
    pub dismissed: bool,
}

const CHECK_INTERVAL: Duration = Duration::from_millis(250);

pub(crate) struct MenuState {
    pub output: String,
    pub source: MenuSource,
    /// The user's entries, indexed by `id - USER_ID_BASE`.
    pub user: Vec<crate::config::BarMenuEntry>,
    pub stack: MenuStack,
    pub anchor: LocalRect,
    pub side: EdgeSide,
    /// The output's origin in global coordinates.
    pub origin: (f64, f64),
    /// From the last step; hit-testing reads it.
    pub layout: Option<MenuLayout>,
    /// When the user entries' check marks were last refreshed.
    pub checked_at: Option<Instant>,
}

/// A tray menu being fetched: where to open it when it arrives.
pub(crate) struct TrayPending {
    pub token: u64,
    pub output: String,
    pub origin: (f64, f64),
    pub local: (f64, f64),
}

#[derive(Default)]
pub(crate) struct PopupLayer {
    pub tray_pending: Option<TrayPending>,
    /// The tray menu whose signals the bus thread is listening to.
    pub tray_open: Option<(String, String)>,
    /// Submenu parent ids already announced with `AboutToShow`.
    pub tray_asked: Vec<i32>,
    pub hover: Option<Hover>,
    pub menu: Option<MenuState>,
    pub surface: Rgba,
    /// A press that closed the menu on another bar module: replayed to that module once the
    /// pointer grab has let go (global position, button code).
    pub press_pass: Option<((f64, f64), u32)>,
    /// A chord arrived while the menu was open; the menu closes and the grabs go once the keyboard filter returns.
    pub grabs_stale: bool,
    pub map: Option<crate::bar_map::MapState>,
    /// The window or group the map committed to, focused once the grabs are released.
    pub map_commit: Option<(crate::bar_map::CommitTarget, crate::state::PointerWarp)>,
    /// Moves the map asked for, run once the grabs are released.
    pub map_edits: Vec<crate::bar_map::MapEdit>,
    /// Modifiers held by the MapCycle chord that just fired, stashed by the keyboard filter.
    pub cycle_mods: Option<crate::bar_map::ModMask>,
    /// The learn overlay, while it is open (learn_runtime.rs).
    pub learn: Option<crate::learn::LearnState>,
}

/// Where a point falls relative to the open menu.
pub(crate) enum MenuOutside {
    Inside,
    /// On a bar module; `same` when it is the module that owns the menu.
    Bar { same: bool },
    Away,
}

// ---- compositor side ----

const BTN_LEFT: u32 = 0x110;

impl crate::state::RubixState {
    /// The pointer moved (global coordinates) with no grab: track the module it rests on.
    pub(crate) fn bar_hover(&mut self, pos: smithay::utils::Point<f64, smithay::utils::Logical>) {
        if self.bar_runtime.popup.hover.is_none() && !self.bar_runtime.has_hit_rects() {
            return;
        }
        let output = self.output_at(pos);
        let geo = output.as_ref().and_then(|o| self.space.output_geometry(o));
        let name = output.filter(|_| geo.is_some()).map(|o| o.name());
        let local = geo.map_or((0.0, 0.0), |g| (pos.x - g.loc.x as f64, pos.y - g.loc.y as f64));
        if self.bar_runtime.hover(name.as_deref(), local, Instant::now()) {
            self.nudge_render();
        }
    }

    /// A click hides the tooltip until the pointer leaves the module.
    pub(crate) fn dismiss_tooltip(&mut self) {
        if let Some(hover) = self.bar_runtime.popup.hover.as_mut() {
            hover.dismissed = true;
        }
    }

    pub(crate) fn menu_is_open(&self) -> bool {
        self.bar_runtime.popup.menu.is_some() || self.map_is_open()
    }

    /// Open `items` next to the module under `local` on `output`, and take the pointer and
    /// keyboard until the menu closes.
    pub(crate) fn open_bar_menu(
        &mut self,
        output: &str,
        origin: (f64, f64),
        local: (f64, f64),
        source: MenuSource,
        items: Vec<MenuItem>,
        user: Vec<crate::config::BarMenuEntry>,
    ) {
        use smithay::input::{keyboard::GrabStartData as KeyboardStart, pointer::Focus, pointer::GrabStartData as PointerStart};
        use smithay::utils::{Point, SERIAL_COUNTER};
        let Some((anchor, side)) = self.bar_runtime.module_anchor(output, local) else { return };
        if items.is_empty() {
            return;
        }
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard()) else { return };
        self.bar_runtime.popup.hover = None;
        for entry in &user {
            entry.probe();
        }
        self.bar_runtime.popup.menu = Some(MenuState {
            output: output.to_owned(),
            source,
            user,
            stack: MenuStack::new(items),
            anchor,
            side,
            origin,
            layout: None,
            checked_at: None,
        });
        let serial = SERIAL_COUNTER.next_serial();
        let location = Point::from((origin.0 + local.0, origin.1 + local.1));
        pointer.set_grab(
            self,
            crate::grabs::MenuPointerGrab { start_data: PointerStart { focus: None, button: BTN_LEFT, location } },
            serial,
            Focus::Clear,
        );
        keyboard.set_grab(self, crate::grabs::MenuKeyboardGrab { start_data: KeyboardStart { focus: None } }, serial);
        self.nudge_render();
    }

    /// Apply an outcome; true when the menu is closed and the grabs should go.
    fn menu_apply(&mut self, outcome: MenuOutcome) -> bool {
        let closed = match outcome {
            MenuOutcome::Stay => false,
            MenuOutcome::Close => {
                self.bar_runtime.popup.menu = None;
                true
            }
            MenuOutcome::Pick(id) => {
                if let Some(menu) = self.bar_runtime.popup.menu.take() {
                    match usize::try_from(id - USER_ID_BASE).ok().filter(|_| id >= USER_ID_BASE) {
                        Some(i) => self.activate_user_entry(menu.user.get(i)),
                        None => self.activate_menu_item(&menu.source, id),
                    }
                }
                true
            }
        };
        self.nudge_render();
        closed
    }

    /// Runs the entry's command for its current state, then re-checks the state shortly after.
    pub(crate) fn activate_user_entry(&mut self, entry: Option<&crate::config::BarMenuEntry>) {
        let Some(entry) = entry else { return };
        let home = std::env::var("HOME").unwrap_or_default();
        if let Some(command) = entry.command() {
            self.spawn_command(&crate::bar_custom::expand_tilde(command, &home));
        }
        if entry.interface.is_none() {
            if let Some(status) = &entry.status {
                crate::bar_status::probe_later(status, crate::bar_status::REPROBE_DELAY);
            }
        }
    }

    /// Patches the open menu's check marks with probe results that arrived since it opened.
    pub(crate) fn refresh_menu_checks(&mut self) {
        let Some(menu) = self.bar_runtime.popup.menu.as_mut() else { return };
        let now = Instant::now();
        if menu.checked_at.is_some_and(|at| now.duration_since(at) < CHECK_INTERVAL) {
            return;
        }
        menu.checked_at = Some(now);
        let mut changed = false;
        for (i, entry) in menu.user.iter().enumerate().filter(|(_, e)| e.is_stateful()) {
            changed |= menu.stack.set_checked(USER_ID_BASE + i as i32, entry.is_on());
        }
        if changed {
            self.nudge_render();
        }
    }

    /// A tray click: items get their call at the screen position; a menu request is fetched off
    /// thread and opened by `poll_tray_menu` when it arrives.
    pub(crate) fn tray_request(&mut self, output: &str, origin: (f64, f64), local: (f64, f64), request: crate::bar_tray::TrayRequest) {
        let (x, y) = ((origin.0 + local.0).round() as i32, (origin.1 + local.1).round() as i32);
        let token = crate::bar_tray::next_token();
        if request.click == crate::bar_tray::TrayClick::Menu {
            self.bar_runtime.popup.tray_pending = Some(TrayPending { token, output: output.to_owned(), origin, local });
        }
        if crate::bar_dbusmenu::guarded("sending a tray request", || crate::bar_tray::run_request(&request, x, y, token)).is_none() {
            self.bar_runtime.popup.tray_pending = None;
        }
    }

    /// Opens or updates tray menus the bus thread finished, and keeps it told which menu is open.
    pub(crate) fn poll_tray_menu(&mut self) {
        for result in crate::bar_tray::take_menu_results() {
            match result {
                crate::bar_tray::MenuResult::Open { token, service, menu, items } => {
                    let pending = self.bar_runtime.popup.tray_pending.take_if(|p| p.token == token);
                    if let Some(p) = pending {
                        let source = MenuSource::Tray { service: service.clone(), menu: menu.clone() };
                        self.open_bar_menu(&p.output, p.origin, p.local, source, items, Vec::new());
                    }
                    if !self.menu_is_open() {
                        crate::bar_tray::menu_close(&service, &menu);
                    }
                }
                crate::bar_tray::MenuResult::Update { service, menu, parent, items } => {
                    let source = MenuSource::Tray { service, menu };
                    if let Some(open) = self.bar_runtime.popup.menu.as_mut().filter(|m| m.source == source) {
                        if open.stack.replace_children(parent, items) {
                            self.nudge_render();
                        }
                    }
                }
            }
        }
        let popup = &mut self.bar_runtime.popup;
        let current = match popup.menu.as_ref().map(|m| &m.source) {
            Some(MenuSource::Tray { service, menu }) => Some((service.clone(), menu.clone())),
            _ => None,
        };
        if popup.tray_open != current {
            if let Some((service, menu)) = &popup.tray_open {
                crate::bar_tray::menu_close(service, menu);
            }
            popup.tray_open = current;
            popup.tray_asked.clear();
        }
        if let (Some((service, menu)), Some(open)) = (popup.tray_open.as_ref(), popup.menu.as_ref()) {
            for id in open.stack.open_parents() {
                if !popup.tray_asked.contains(&id) {
                    popup.tray_asked.push(id);
                    crate::bar_tray::menu_about_to_show(service, menu, id);
                }
            }
        }
    }

    fn activate_menu_item(&mut self, source: &MenuSource, id: i32) {
        match source {
            MenuSource::None => {}
            MenuSource::Tray { service, menu } => crate::bar_tray::menu_click(service, menu, id),
            MenuSource::Network => crate::bar_network::activate(id),
            MenuSource::Volume => {
                let sinks = crate::bar_audio::snapshot().sinks;
                if let Some(sink) = usize::try_from(id).ok().and_then(|i| sinks.get(i)) {
                    crate::bar_audio::set_default_sink(&sink.name);
                }
            }
            MenuSource::Custom { instance } => {
                let exec = self.bar_custom.feeds.latest(instance).and_then(|o| o.menu_execs.get(&id)).cloned();
                if let Some(exec) = exec {
                    let home = std::env::var("HOME").unwrap_or_default();
                    self.spawn_command(&crate::bar_custom::expand_tilde(&exec, &home));
                }
            }
        }
    }

    /// Where a global point falls in the open menu.
    fn menu_hit(&self, global: smithay::utils::Point<f64, smithay::utils::Logical>) -> Option<(usize, Option<usize>)> {
        let menu = self.bar_runtime.popup.menu.as_ref()?;
        let (x, y) = ((global.x - menu.origin.0) as f32, (global.y - menu.origin.1) as f32);
        menu.layout.as_ref()?.hit(x, y)
    }

    pub(crate) fn menu_pointer_motion(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>) {
        if self.map_is_open() {
            return self.map_pointer_motion(global);
        }
        let hit = self.menu_hit(global);
        if let Some(menu) = self.bar_runtime.popup.menu.as_mut() {
            menu.stack.pointer(hit, Instant::now());
            self.nudge_render();
        }
    }

    pub(crate) fn menu_outside(&self, global: smithay::utils::Point<f64, smithay::utils::Logical>) -> MenuOutside {
        if self.map_is_open() {
            return self.map_outside(global);
        }
        let Some(menu) = self.bar_runtime.popup.menu.as_ref() else { return MenuOutside::Away };
        if self.menu_hit(global).is_some() {
            return MenuOutside::Inside;
        }
        let Some(output) = self.output_at(global) else { return MenuOutside::Away };
        let Some(geo) = self.space.output_geometry(&output) else { return MenuOutside::Away };
        let name = output.name();
        let local = (global.x - geo.loc.x as f64, global.y - geo.loc.y as f64);
        match self.bar_runtime.module_anchor(&name, local) {
            Some((rect, _)) => MenuOutside::Bar { same: name == menu.output && rect == menu.anchor },
            None => MenuOutside::Away,
        }
    }

    /// Close the menu without picking anything. The grabs are the caller's to release.
    pub(crate) fn menu_close(&mut self) {
        if self.map_is_open() {
            return self.map_begin_close();
        }
        self.menu_apply(MenuOutcome::Close);
    }

    /// Let go of both menu grabs from outside either of them.
    pub(crate) fn menu_release_grabs(&mut self) {
        use smithay::utils::SERIAL_COUNTER;
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(pointer) = self.seat.get_pointer().filter(|p| p.is_grabbed()) {
            pointer.unset_grab(self, serial, 0);
        }
        if let Some(keyboard) = self.seat.get_keyboard().filter(|k| k.is_grabbed()) {
            keyboard.unset_grab(self);
        }
    }

    /// A button press while the menu is open. True when the menu closed.
    pub(crate) fn menu_pointer_press(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>, button: u32) -> bool {
        if self.map_is_open() {
            return self.map_pointer_press(global, button);
        }
        let outcome = match (self.menu_hit(global), self.bar_runtime.popup.menu.as_mut()) {
            (_, None) => MenuOutcome::Close,
            (None, Some(_)) => MenuOutcome::Close,
            (Some((depth, Some(row))), Some(menu)) if button == BTN_LEFT => menu.stack.click(depth, row),
            _ => MenuOutcome::Stay,
        };
        self.menu_apply(outcome)
    }

    /// A button release while the menu is open: only the map cares (a click on a window
    /// commits on release, a drag drops). True when the map closed.
    pub(crate) fn menu_pointer_release(&mut self, global: smithay::utils::Point<f64, smithay::utils::Logical>, button: u32) -> bool {
        self.map_is_open() && self.map_pointer_release(global, button)
    }

    /// A key press while the menu is open. True when the menu closed.
    pub(crate) fn menu_key(&mut self, key: NavKey) -> bool {
        if self.map_is_open() {
            return self.map_key(crate::bar_map::MapKey::Nav(key));
        }
        let outcome = self.bar_runtime.popup.menu.as_mut().map_or(MenuOutcome::Close, |m| m.stack.key(key));
        self.menu_apply(outcome)
    }

    /// A printable key while the menu is open. True when the menu closed.
    pub(crate) fn menu_char(&mut self, c: char) -> bool {
        self.map_is_open() && self.map_key(crate::bar_map::MapKey::Char(c))
    }

    /// An editing key (Backspace, a Ctrl chord) while the map is open. True when the map closed.
    pub(crate) fn menu_map_key(&mut self, key: crate::bar_map::MapKey) -> bool {
        self.map_is_open() && self.map_key(key)
    }

    /// The pointer grab was taken away from under the menu.
    pub(crate) fn menu_abort(&mut self) {
        self.map_abort();
        if self.bar_runtime.popup.menu.take().is_some() {
            self.nudge_render();
        }
    }
}

#[cfg(test)]
#[path = "bar_popup_tests.rs"]
mod tests;

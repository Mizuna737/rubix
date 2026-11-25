use super::*;

fn col(id: u32, active: usize, groups: &[&[u32]]) -> ColData {
    ColData { id, active, groups: groups.iter().map(|g| g.to_vec()).collect() }
}

fn data(cols: Vec<ColData>, fullscreen: Vec<u32>) -> MapData {
    let n = cols.len();
    MapData { cols, band: 0..n, focus_col: 0, fullscreen, focused: None, ..MapData::default() }
}

fn cfg() -> BarMapConfig {
    BarMapConfig { width: Some(1000.0), height: Some(500.0), max_columns: None, row_height: 26.0, icon_size: 18.0, keys: BarMapKeys::Arrows }
}

fn params<'a>(d: &'a MapData, c: &'a BarMapConfig, side: EdgeSide, anchor: LocalRect) -> LayoutParams<'a> {
    LayoutParams { data: d, selected: None, group: None, anchor, side, out: (1920.0, 1080.0), cfg: c }
}

#[test]
fn the_map_grows_away_from_the_minimap_edge_and_centers_on_it() {
    let anchor = LocalRect::new(900.0, 0.0, 120.0, 30.0);
    let top = place_map(anchor, EdgeSide::Top, (400.0, 300.0), (1920.0, 1080.0));
    assert!(top.y >= anchor.y + anchor.h);
    assert!((top.x + top.w / 2.0 - (anchor.x + anchor.w / 2.0)).abs() < 0.01);

    let bottom_anchor = LocalRect::new(900.0, 1050.0, 120.0, 30.0);
    let bottom = place_map(bottom_anchor, EdgeSide::Bottom, (400.0, 300.0), (1920.0, 1080.0));
    assert!(bottom.y + bottom.h <= bottom_anchor.y);

    let left_anchor = LocalRect::new(0.0, 400.0, 30.0, 120.0);
    let left = place_map(left_anchor, EdgeSide::Left, (400.0, 300.0), (1920.0, 1080.0));
    assert!(left.x >= left_anchor.x + left_anchor.w);
    let right_anchor = LocalRect::new(1890.0, 400.0, 30.0, 120.0);
    let right = place_map(right_anchor, EdgeSide::Right, (400.0, 300.0), (1920.0, 1080.0));
    assert!(right.x + right.w <= right_anchor.x);
}

#[test]
fn the_map_is_clamped_on_screen() {
    let anchor = LocalRect::new(0.0, 0.0, 60.0, 30.0);
    let r = place_map(anchor, EdgeSide::Top, (400.0, 300.0), (1920.0, 1080.0));
    assert!(r.x >= MARGIN);
    let far = LocalRect::new(1880.0, 0.0, 60.0, 30.0);
    let r = place_map(far, EdgeSide::Top, (400.0, 300.0), (1920.0, 1080.0));
    assert!(r.x + r.w <= 1920.0 - MARGIN + 0.01);
}

#[test]
fn the_default_size_is_a_share_of_the_output() {
    let d = data(vec![col(1, 0, &[&[1]])], vec![]);
    let mut c = cfg();
    c.width = None;
    c.height = None;
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert!((l.rect.w - 1920.0 * 0.6).abs() < 0.01);
    assert!((l.rect.h - 1080.0 * 0.5).abs() < 0.01);
}

#[test]
fn the_active_group_of_every_column_sits_on_the_center_line() {
    let d = data(vec![col(1, 1, &[&[1], &[2], &[3]]), col(2, 0, &[&[4], &[5]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    let center = |key: u64| l.panels.iter().find(|p| p.key == key).map(|p| p.rect.y + p.rect.h / 2.0).unwrap();
    let (a, b) = (center(crate::bar_minimap::cell_key(1, 1)), center(crate::bar_minimap::cell_key(2, 0)));
    assert!((a - b).abs() < 0.01);
    let above = center(crate::bar_minimap::cell_key(1, 0));
    assert!(above < a);
    let x = |key: u64| l.panels.iter().find(|p| p.key == key).unwrap().rect.x;
    assert!(x(crate::bar_minimap::cell_key(2, 0)) > x(crate::bar_minimap::cell_key(1, 1)));
}

#[test]
fn panels_shrink_to_a_floor_then_far_columns_are_clipped_and_faded() {
    let cols: Vec<ColData> = (0..12).map(|i| col(i + 1, 0, &[&[i + 1]])).collect();
    let d = data(cols, vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert!((l.scale - MIN_SCALE).abs() < 0.001);
    assert!(l.panels.len() < 12);
    assert!(l.clipped.1 && !l.clipped.0);
    let right = l.grid.x + l.grid.w + 0.01;
    assert!(l.panels.iter().all(|p| p.rect.x + p.rect.w <= right));
    assert!(l.panels.last().unwrap().fade < 1.0);
}

#[test]
fn a_few_columns_keep_full_size() {
    let d = data(vec![col(1, 0, &[&[1]]), col(2, 0, &[&[2]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert!((l.scale - 1.0).abs() < 0.001);
    assert_eq!(l.clipped, (false, false));
}

#[test]
fn max_columns_caps_how_many_are_shown() {
    let cols: Vec<ColData> = (0..6).map(|i| col(i + 1, 0, &[&[i + 1]])).collect();
    let d = data(cols, vec![]);
    let mut c = cfg();
    c.max_columns = Some(2);
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert_eq!(l.panels.len(), 2);
}

#[test]
fn the_column_window_follows_its_anchor_and_stays_in_range() {
    assert_eq!(col_window(10, 4, 0), 0..4);
    assert_eq!(col_window(10, 4, 5), 3..7);
    assert_eq!(col_window(10, 4, 9), 6..10);
    assert_eq!(col_window(3, 8, 1), 0..3);
}

#[test]
fn a_tall_group_scrolls_to_keep_the_selection_visible() {
    assert_eq!(visible_range(3, 5, Some(2)), 0..3);
    assert_eq!(visible_range(10, 4, Some(0)), 0..4);
    assert_eq!(visible_range(10, 4, Some(7)), 4..8);
    assert_eq!(visible_range(10, 4, Some(99)), 6..10);
}

#[test]
fn the_fullscreen_strip_takes_the_far_side() {
    let d = data(vec![col(1, 0, &[&[1]])], vec![9]);
    let c = cfg();
    let top = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    let strip = top.strip.as_ref().unwrap();
    assert!(strip.rect.y >= top.grid.y + top.grid.h);
    assert_eq!(strip.rows[0].id, 9);
    let left = layout_map(&params(&d, &c, EdgeSide::Left, LocalRect::new(0.0, 400.0, 30.0, 120.0)));
    assert!(left.strip.as_ref().unwrap().rect.x >= left.grid.x + left.grid.w);
    let none = layout_map(&params(&data(vec![col(1, 0, &[&[1]])], vec![]), &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert!(none.strip.is_none());
}

#[test]
fn hit_testing_finds_rows_and_the_outside() {
    let d = data(vec![col(1, 0, &[&[7]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    let row = l.panels[0].rows[0].rect;
    assert_eq!(l.hit(row.x + 2.0, row.y + 2.0), MapHit::Row(7));
    assert_eq!(l.hit(l.rect.x + 1.0, l.rect.y + 1.0), MapHit::Inside);
    assert_eq!(l.hit(0.0, 1070.0), MapHit::Outside);
}

#[test]
fn truncation_fits_the_width_with_an_ellipsis() {
    let measure = |t: &str| t.chars().count() as f32 * 10.0;
    assert_eq!(truncate_to("short", 100.0, &measure), "short");
    let cut = truncate_to("a very long window title", 100.0, &measure);
    assert!(measure(&cut) <= 100.0);
    assert!(cut.ends_with(ELLIPSIS));
    assert_eq!(truncate_to("anything", 5.0, &measure), ELLIPSIS);
}

#[test]
fn the_selection_starts_on_the_focused_window_else_the_first() {
    let mut d = data(vec![col(1, 0, &[&[1], &[2]])], vec![9]);
    assert_eq!(default_selection(&d), Some(1));
    d.focused = Some(2);
    assert_eq!(default_selection(&d), Some(2));
    d.focused = Some(9);
    assert_eq!(default_selection(&d), Some(9));
    d.focused = Some(99);
    assert_eq!(default_selection(&d), Some(1));
}

#[test]
fn window_rects_scale_from_the_slot_into_the_panel() {
    let panel = LocalRect::new(100.0, 50.0, 200.0, 100.0);
    let r = scale_into_panel(panel, (1000.0, 500.0), [500.0, 250.0, 250.0, 125.0]);
    assert_eq!((r.x, r.y, r.w, r.h), (200.0, 100.0, 50.0, 25.0));
}

#[test]
fn a_split_tree_tiles_into_the_slot_with_its_ratio() {
    use crate::model::tiling::{SplitDirection, TilingNode};
    let tree = TilingNode::Split {
        split_direction: SplitDirection::Horizontal,
        split_ratio: 0.5,
        left_child: Box::new(TilingNode::Leaf { window_id: 1 }),
        right_child: Box::new(TilingNode::Leaf { window_id: 2 }),
    };
    let rects = slot_rects(Some(&tree), (1000.0, 500.0), 0, 0);
    assert_eq!(rects, vec![(1, [0.0, 0.0, 500.0, 500.0]), (2, [500.0, 0.0, 500.0, 500.0])]);
    assert!(slot_rects(None, (1000.0, 500.0), 0, 0).is_empty());
}

#[test]
fn panels_take_the_slot_aspect_ratio() {
    let mut d = data(vec![col(1, 0, &[&[1]])], vec![]);
    d.slot = (800.0, 600.0);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    let r = l.panels[0].rect;
    assert!((r.w / r.h - 800.0 / 600.0).abs() < 0.01);
}

fn target(id: u32, x: f32, y: f32, w: f32, h: f32) -> NavTarget {
    NavTarget { sel: MapSelection::Window(id), rect: LocalRect::new(x, y, w, h) }
}

fn pick(t: &[NavTarget], from: u32, dir: Dir) -> Option<u32> {
    match pick_direction(t, MapSelection::Window(from), dir) {
        Some(MapSelection::Window(id)) => Some(id),
        _ => None,
    }
}

#[test]
fn a_move_within_a_group_goes_to_the_neighbouring_rect() {
    let t = [target(1, 0.0, 0.0, 100.0, 100.0), target(2, 100.0, 0.0, 100.0, 50.0), target(3, 100.0, 50.0, 100.0, 50.0)];
    assert_eq!(pick(&t, 1, Dir::Right), Some(2), "equal distance along, the smaller offset across wins");
    assert_eq!(pick(&t, 2, Dir::Down), Some(3));
    assert_eq!(pick(&t, 3, Dir::Left), Some(1));
}

#[test]
fn a_move_crosses_into_the_next_group_and_column() {
    let t = [
        target(1, 0.0, 0.0, 100.0, 60.0),
        target(2, 0.0, 80.0, 100.0, 60.0),
        target(3, 120.0, 0.0, 100.0, 60.0),
    ];
    assert_eq!(pick(&t, 1, Dir::Down), Some(2));
    assert_eq!(pick(&t, 2, Dir::Up), Some(1));
    assert_eq!(pick(&t, 1, Dir::Right), Some(3));
    assert_eq!(pick(&t, 2, Dir::Right), Some(3), "the next column, even a row above");
}

#[test]
fn nothing_in_the_direction_stays_put() {
    let t = [target(1, 0.0, 0.0, 100.0, 60.0), target(2, 120.0, 0.0, 100.0, 60.0)];
    assert_eq!(pick(&t, 2, Dir::Right), None);
    assert_eq!(pick(&t, 1, Dir::Left), None);
    assert_eq!(pick(&t, 1, Dir::Up), None, "same row: a center level with the current one is not above it");
    assert_eq!(pick(&t, 9, Dir::Right), None, "a selection that is not drawn");
}

#[test]
fn a_tie_goes_to_the_lowest_id() {
    let t = [target(5, 0.0, 100.0, 100.0, 60.0), target(8, 200.0, 0.0, 100.0, 60.0), target(3, 200.0, 200.0, 100.0, 60.0)];
    assert_eq!(pick(&t, 5, Dir::Right), Some(3));
}

#[test]
fn the_side_panel_joins_the_search() {
    let mut t = vec![target(1, 0.0, 0.0, 100.0, 60.0)];
    t.push(NavTarget { sel: MapSelection::Item(0), rect: LocalRect::new(120.0, 0.0, 80.0, 20.0) });
    t.push(NavTarget { sel: MapSelection::Item(2), rect: LocalRect::new(120.0, 40.0, 80.0, 20.0) });
    assert_eq!(pick_direction(&t, MapSelection::Window(1), Dir::Right), Some(MapSelection::Item(0)));
    assert_eq!(pick_direction(&t, MapSelection::Item(0), Dir::Down), Some(MapSelection::Item(2)));
    assert_eq!(pick_direction(&t, MapSelection::Item(2), Dir::Down), None);
    assert_eq!(pick_direction(&t, MapSelection::Item(2), Dir::Left), Some(MapSelection::Window(1)));
}

#[test]
fn the_arrows_scheme_reserves_printable_keys_for_search() {
    let k = |key| map_command(BarMapKeys::Arrows, false, key);
    assert_eq!(k(MapKey::Nav(NavKey::Left)), MapCommand::Move(Dir::Left));
    assert_eq!(k(MapKey::Nav(NavKey::Enter)), MapCommand::Commit);
    assert_eq!(k(MapKey::Nav(NavKey::Escape)), MapCommand::Close);
    assert_eq!(k(MapKey::Char('h')), MapCommand::SearchChar('h'));
    assert_eq!(k(MapKey::Char('/')), MapCommand::SearchChar('/'));
}

#[test]
fn the_vim_scheme_moves_on_hjkl_and_searches_after_a_slash() {
    let k = |searching, key| map_command(BarMapKeys::Vim, searching, key);
    assert_eq!(k(false, MapKey::Char('h')), MapCommand::Move(Dir::Left));
    assert_eq!(k(false, MapKey::Char('j')), MapCommand::Move(Dir::Down));
    assert_eq!(k(false, MapKey::Char('k')), MapCommand::Move(Dir::Up));
    assert_eq!(k(false, MapKey::Char('l')), MapCommand::Move(Dir::Right));
    assert_eq!(k(false, MapKey::Nav(NavKey::Down)), MapCommand::Move(Dir::Down), "arrows still work");
    assert_eq!(k(false, MapKey::Char('/')), MapCommand::StartSearch);
    assert_eq!(k(false, MapKey::Char('x')), MapCommand::None);
    assert_eq!(k(false, MapKey::Nav(NavKey::Escape)), MapCommand::Close);
    assert_eq!(k(true, MapKey::Char('h')), MapCommand::SearchChar('h'), "hjkl type letters while searching");
    assert_eq!(k(true, MapKey::Nav(NavKey::Escape)), MapCommand::EndSearch);
    assert_eq!(k(true, MapKey::Nav(NavKey::Enter)), MapCommand::EndSearch);
}

#[test]
fn an_empty_group_is_a_target_and_reports_its_group() {
    let t = [
        NavTarget { sel: MapSelection::Window(1), rect: LocalRect::new(0.0, 0.0, 100.0, 60.0) },
        NavTarget { sel: MapSelection::Group(0, 1), rect: LocalRect::new(0.0, 80.0, 100.0, 60.0) },
    ];
    assert_eq!(pick_direction(&t, MapSelection::Window(1), Dir::Down), Some(MapSelection::Group(0, 1)));
    assert_eq!(pick_direction(&t, MapSelection::Group(0, 1), Dir::Up), Some(MapSelection::Window(1)));
    let d = data(vec![col(1, 0, &[&[1, 2], &[]])], vec![9]);
    assert_eq!(MapSelection::Window(2).group(&d), Some((0, 0)));
    assert_eq!(MapSelection::Group(0, 1).group(&d), Some((0, 1)));
    assert_eq!(MapSelection::Window(9).group(&d), None, "fullscreen windows are outside the grid");
    assert_eq!(MapSelection::Item(0).group(&d), None);
}

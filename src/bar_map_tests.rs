use super::*;

fn col(id: u32, active: usize, groups: &[&[u32]]) -> ColData {
    ColData { id, active, groups: groups.iter().map(|g| g.to_vec()).collect() }
}

fn data(cols: Vec<ColData>, fullscreen: Vec<u32>) -> MapData {
    let n = cols.len();
    MapData { cols, band: 0..n, focus_col: 0, fullscreen, focused: None, ..MapData::default() }
}

fn cfg() -> BarMapConfig {
    BarMapConfig { width: Some(1000.0), height: Some(500.0), row_height: 26.0, icon_size: 18.0, keys: BarMapKeys::Arrows, terminal: "kitty".into(), max_results: 12, search_sources: vec![SearchSource::Windows, SearchSource::Apps, SearchSource::Commands], history: true, cycle_dwell_ms: 400 }
}

fn params<'a>(d: &'a MapData, c: &'a BarMapConfig, side: EdgeSide, anchor: LocalRect) -> LayoutParams<'a> {
    LayoutParams { data: d, selected: None, anchor, side, out: (1920.0, 1080.0), cfg: c }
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

fn assert_all_inside(l: &MapLayout) {
    let g = l.grid;
    for p in &l.panels {
        assert!(p.rect.x >= g.x - 0.01 && p.rect.x + p.rect.w <= g.x + g.w + 0.01, "panel x {:?} outside {:?}", p.rect, g);
        assert!(p.rect.y >= g.y - 0.01 && p.rect.y + p.rect.h <= g.y + g.h + 0.01, "panel y {:?} outside {:?}", p.rect, g);
        assert_eq!(p.fade, 1.0);
    }
}

#[test]
fn a_wide_grid_scales_every_column_to_fit() {
    let cols: Vec<ColData> = (0..12).map(|i| col(i + 1, 0, &[&[i + 1]])).collect();
    let d = data(cols, vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert_eq!(l.panels.len(), 12);
    assert!(l.scale < 0.6, "no floor: it keeps shrinking, scale {}", l.scale);
    assert_all_inside(&l);
}

#[test]
fn a_tall_stack_scales_every_group_to_fit() {
    let groups: Vec<Vec<u32>> = (0..20).map(|i| vec![i + 1]).collect();
    let refs: Vec<&[u32]> = groups.iter().map(Vec::as_slice).collect();
    let d = data(vec![col(1, 7, &refs)], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert_eq!(l.panels.len(), 20);
    assert_all_inside(&l);
    let center = |r: usize| l.panels.iter().find(|p| p.row == r).map(|p| p.rect.y).unwrap();
    assert!(center(0) < center(7) && center(7) < center(19), "order kept around the active row");
}

#[test]
fn a_wide_and_tall_grid_fits_with_off_center_actives() {
    let d = data(vec![col(1, 0, &[&[1], &[2], &[3], &[4], &[5], &[6]]), col(2, 5, &[&[7], &[8], &[9], &[10], &[11], &[12]]), col(3, 2, &[&[13]]), col(4, 0, &[&[14]]), col(5, 0, &[&[15]]), col(6, 0, &[&[16]]), col(7, 0, &[&[17]]), col(8, 0, &[&[18]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert_eq!(l.panels.len(), 6 + 6 + 1 + 5);
    assert_all_inside(&l);
}

#[test]
fn every_panel_and_window_is_a_navigation_target() {
    let groups: Vec<Vec<u32>> = (0..15).map(|i| vec![i + 1]).collect();
    let refs: Vec<&[u32]> = groups.iter().map(Vec::as_slice).collect();
    let d = data(vec![col(1, 0, &refs)], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    let targets = nav_targets(&l);
    assert!((1..=15).all(|id| targets.iter().any(|t| t.sel == MapSelection::Window(id))));
    let last = l.panels.last().unwrap().rows[0].rect;
    assert_eq!(l.hit(last.x + last.w / 2.0, last.y + last.h / 2.0), MapHit::Row(15));
}

#[test]
fn a_few_columns_keep_full_size() {
    let d = data(vec![col(1, 0, &[&[1]]), col(2, 0, &[&[2]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    assert!((l.scale - 1.0).abs() < 0.001);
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
    let k = |searching, has_query, key| map_command(BarMapKeys::Arrows, searching, has_query, key);
    assert_eq!(k(false, false, MapKey::Nav(NavKey::Left)), MapCommand::Move(Dir::Left));
    assert_eq!(k(false, false, MapKey::Nav(NavKey::Down)), MapCommand::Move(Dir::Down));
    assert_eq!(k(false, false, MapKey::Nav(NavKey::Enter)), MapCommand::Commit);
    assert_eq!(k(false, false, MapKey::Nav(NavKey::Escape)), MapCommand::Close);
    assert_eq!(k(false, false, MapKey::Char('h')), MapCommand::SearchChar('h'));
    assert_eq!(k(false, false, MapKey::Char('/')), MapCommand::SearchChar('/'));
    assert_eq!(k(false, false, MapKey::Backspace), MapCommand::None, "nothing to edit before typing");
}

#[test]
fn arrows_search_keys_pick_commit_edit_and_escape_in_steps() {
    let k = |searching, has_query, key| map_command(BarMapKeys::Arrows, searching, has_query, key);
    assert_eq!(k(true, true, MapKey::Nav(NavKey::Down)), MapCommand::ResultMove(1));
    assert_eq!(k(true, true, MapKey::Nav(NavKey::Up)), MapCommand::ResultMove(-1));
    assert_eq!(k(true, true, MapKey::Ctrl('j')), MapCommand::ResultMove(1));
    assert_eq!(k(true, true, MapKey::Ctrl('n')), MapCommand::ResultMove(1));
    assert_eq!(k(true, true, MapKey::Ctrl('k')), MapCommand::ResultMove(-1));
    assert_eq!(k(true, true, MapKey::Ctrl('p')), MapCommand::ResultMove(-1));
    assert_eq!(k(true, true, MapKey::Ctrl('u')), MapCommand::ClearQuery);
    assert_eq!(k(true, true, MapKey::Backspace), MapCommand::Backspace);
    assert_eq!(k(true, true, MapKey::Char('j')), MapCommand::SearchChar('j'), "hjkl are text");
    assert_eq!(k(true, true, MapKey::Nav(NavKey::Enter)), MapCommand::Commit);
    assert_eq!(k(true, true, MapKey::Nav(NavKey::Escape)), MapCommand::CancelSearch, "clears a query first");
    assert_eq!(k(true, false, MapKey::Nav(NavKey::Escape)), MapCommand::Close, "then closes");
    assert_eq!(k(true, false, MapKey::Nav(NavKey::Down)), MapCommand::Move(Dir::Down), "no query, the map moves");
    assert_eq!(k(false, false, MapKey::Ctrl('n')), MapCommand::None);
}

#[test]
fn the_vim_scheme_moves_on_hjkl_and_searches_after_a_slash() {
    let k = |searching, key| map_command(BarMapKeys::Vim, searching, false, key);
    assert_eq!(k(false, MapKey::Char('h')), MapCommand::Move(Dir::Left));
    assert_eq!(k(false, MapKey::Char('j')), MapCommand::Move(Dir::Down));
    assert_eq!(k(false, MapKey::Char('k')), MapCommand::Move(Dir::Up));
    assert_eq!(k(false, MapKey::Char('l')), MapCommand::Move(Dir::Right));
    assert_eq!(k(false, MapKey::Nav(NavKey::Down)), MapCommand::Move(Dir::Down), "arrows still work");
    assert_eq!(k(false, MapKey::Char('/')), MapCommand::StartSearch);
    assert_eq!(k(false, MapKey::Char('q')), MapCommand::None);
    assert_eq!(k(false, MapKey::Nav(NavKey::Escape)), MapCommand::Close);
    assert_eq!(k(true, MapKey::Char('h')), MapCommand::SearchChar('h'), "hjkl type letters while searching");
    assert_eq!(k(true, MapKey::Nav(NavKey::Escape)), MapCommand::EndSearch);
    assert_eq!(k(true, MapKey::Nav(NavKey::Enter)), MapCommand::EndSearch, "nothing typed, nothing to commit");
    assert_eq!(k(true, MapKey::Backspace), MapCommand::Backspace);
}

#[test]
fn vim_search_with_a_query_commits_and_escape_keeps_the_query() {
    let k = |searching, key| map_command(BarMapKeys::Vim, searching, true, key);
    assert_eq!(k(true, MapKey::Nav(NavKey::Enter)), MapCommand::Commit);
    assert_eq!(k(true, MapKey::Nav(NavKey::Escape)), MapCommand::EndSearch);
    assert_eq!(k(true, MapKey::Nav(NavKey::Down)), MapCommand::ResultMove(1));
    assert_eq!(k(true, MapKey::Ctrl('u')), MapCommand::ClearQuery);
    assert_eq!(k(false, MapKey::Nav(NavKey::Enter)), MapCommand::Commit, "commits the map selection");
    assert_eq!(k(false, MapKey::Nav(NavKey::Down)), MapCommand::Move(Dir::Down), "arrows move in the map");
    assert_eq!(k(false, MapKey::Char('/')), MapCommand::StartSearch, "re-enters the kept search");
    assert_eq!(k(false, MapKey::Nav(NavKey::Escape)), MapCommand::Close);
    assert_eq!(k(false, MapKey::Char('j')), MapCommand::Move(Dir::Down), "back to navigating the map");
}

#[test]
fn a_launch_targets_the_highlighted_group_or_the_active_one() {
    let mut d = data(vec![col(1, 0, &[&[1, 2]]), col(2, 1, &[&[3], &[]])], vec![9]);
    d.focus_col = 1;
    assert_eq!(launch_group(Some(MapSelection::Window(1)), &d), Some((0, 0)));
    assert_eq!(launch_group(Some(MapSelection::Group(1, 1)), &d), Some((1, 1)));
    assert_eq!(launch_group(Some(MapSelection::Window(9)), &d), Some((1, 1)), "fullscreen: the active group");
    assert_eq!(launch_group(None, &d), Some((1, 1)));
    assert_eq!(launch_group(None, &MapData::default()), None);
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

#[test]
fn the_cycle_list_follows_history_then_map_order() {
    let d = data(vec![col(1, 0, &[&[1, 2], &[3]]), col(2, 0, &[&[4]])], vec![9]);
    // 7 is on another output, 3 repeats; 2 and 4 are missing from the history.
    assert_eq!(cycle_list(&[4, 7, 9, 3, 4], &d), vec![4, 9, 3, 1, 2]);
    assert_eq!(cycle_list(&[], &d), vec![1, 2, 3, 4, 9]);
}

#[test]
fn a_single_window_cycles_to_itself() {
    let d = data(vec![col(1, 0, &[&[5]])], vec![]);
    let list = cycle_list(&[5], &d);
    assert_eq!(list, vec![5]);
    assert_eq!(cycle_start(&list), Some(5));
    assert_eq!(cycle_step(&list, Some(5), false), Some(5));
    assert_eq!(cycle_step(&[], None, false), None);
}

#[test]
fn cycling_starts_on_the_previous_window_and_wraps() {
    let list = [10, 20, 30];
    assert_eq!(cycle_start(&list), Some(20));
    assert_eq!(cycle_step(&list, Some(30), false), Some(10));
    assert_eq!(cycle_step(&list, Some(10), true), Some(30));
    assert_eq!(cycle_step(&list, Some(20), false), Some(30));
    assert_eq!(cycle_step(&list, Some(99), false), Some(10));
    assert_eq!(cycle_step(&list, None, true), Some(30));
}

#[test]
fn edit_keys_map_in_both_schemes_and_stay_out_of_typing() {
    let vim = |searching, key| map_command(BarMapKeys::Vim, searching, false, key);
    assert_eq!(vim(false, MapKey::Char('d')), MapCommand::MarkClose);
    assert_eq!(vim(false, MapKey::Char('x')), MapCommand::MarkCut);
    assert_eq!(vim(false, MapKey::Char('c')), MapCommand::MarkCopy);
    assert_eq!(vim(false, MapKey::Char('p')), MapCommand::Paste);
    assert_eq!(vim(false, MapKey::Char('z')), MapCommand::Undo);
    assert_eq!(vim(true, MapKey::Char('d')), MapCommand::SearchChar('d'));
    assert_eq!(vim(false, MapKey::Delete), MapCommand::None);
    let arrows = |searching, key| map_command(BarMapKeys::Arrows, searching, false, key);
    assert_eq!(arrows(false, MapKey::Delete), MapCommand::MarkClose);
    assert_eq!(arrows(false, MapKey::Ctrl('x')), MapCommand::MarkCut);
    assert_eq!(arrows(false, MapKey::Ctrl('c')), MapCommand::MarkCopy);
    assert_eq!(arrows(false, MapKey::Ctrl('v')), MapCommand::Paste);
    assert_eq!(arrows(false, MapKey::Ctrl('z')), MapCommand::Undo);
    assert_eq!(arrows(false, MapKey::Char('d')), MapCommand::SearchChar('d'));
    assert_eq!(arrows(true, MapKey::Delete), MapCommand::None);
    assert_eq!(arrows(true, MapKey::Ctrl('z')), MapCommand::None);
    assert_eq!(arrows(true, MapKey::Ctrl('u')), MapCommand::ClearQuery);
}

#[test]
fn undo_unmarks_close_and_cut_and_hands_back_moves() {
    let mut m = MapMarks::default();
    m.mark_close(1);
    m.mark_close(1);
    m.mark_cut(2);
    m.mark_cut(2);
    m.record_move(2, (0, 1));
    assert_eq!(m.cut, None, "a move spends the cut");
    assert_eq!(m.undo(), Some(UndoAction::Move { id: 2, from: (0, 1) }));
    assert_eq!(m.undo(), Some(UndoAction::Close(1)), "the spent cut and the duplicate marks are skipped");
    assert!(m.close.is_empty());
    assert_eq!(m.undo(), None);
}

#[test]
fn cut_and_copy_replace_each_other_and_copy_is_not_undoable() {
    let mut m = MapMarks::default();
    m.mark_cut(1);
    m.mark_copy(2);
    assert_eq!((m.cut, m.copied), (None, Some(2)));
    m.mark_cut(3);
    assert_eq!((m.cut, m.copied), (Some(3), None));
    assert_eq!(m.undo(), Some(UndoAction::Cut(3)));
    assert_eq!(m.cut, None);
    assert_eq!(m.undo(), None, "the replaced cut and the copy leave nothing to undo");
}

#[test]
fn marks_of_vanished_windows_are_forgotten() {
    let mut m = MapMarks::default();
    m.mark_close(1);
    m.mark_cut(2);
    m.record_move(3, (0, 0));
    m.retain(|id| id == 3);
    assert!(m.close.is_empty() && m.cut.is_none());
    assert_eq!(m.undo(), Some(UndoAction::Move { id: 3, from: (0, 0) }));
    assert_eq!(m.undo(), None);
}

#[test]
fn drop_target_is_the_panel_under_the_pointer() {
    let d = data(vec![col(1, 0, &[&[1], &[]]), col(2, 0, &[&[2]])], vec![]);
    let c = cfg();
    let l = layout_map(&params(&d, &c, EdgeSide::Top, LocalRect::new(900.0, 0.0, 120.0, 30.0)));
    for p in &l.panels {
        let (cx, cy) = (p.rect.x + p.rect.w / 2.0, p.rect.y + p.rect.h / 2.0);
        assert_eq!(drop_target(&l, cx, cy), Some((p.col, p.row)));
    }
    assert_eq!(drop_target(&l, -50.0, -50.0), None);
}

#[test]
fn mark_strokes_are_bounded_and_skip_degenerate_rects() {
    let c = [1.0; 4];
    for r in [
        LocalRect::new(0.0, 0.0, 0.0, 0.0),
        LocalRect::new(f32::NAN, 0.0, 10.0, 10.0),
        LocalRect::new(0.0, 0.0, f32::INFINITY, 10.0),
        LocalRect::new(0.0, 0.0, -5.0, 3.0),
    ] {
        assert!(mark_strokes(r, true, c).len() <= 26);
    }
    assert!(mark_strokes(LocalRect::new(f32::NAN, 0.0, 10.0, 10.0), true, c).is_empty());
    assert_eq!(mark_strokes(LocalRect::new(0.0, 0.0, 100.0, 80.0), true, c).len(), 26);
    assert_eq!(mark_strokes(LocalRect::new(0.0, 0.0, 100.0, 80.0), false, c).len(), 2);
}

    use super::*;

    fn leaf_group(id: u32) -> Group {
        Group::new(TilingNode::Leaf { window_id: id }, id)
    }

    fn split_group(left: u32, right: u32) -> Group {
        use super::super::tiling::SplitDirection;
        Group::new(TilingNode::Split {
            split_direction: SplitDirection::Horizontal,
            split_ratio: 0.5,
            left_child: Box::new(TilingNode::Leaf { window_id: left }),
            right_child: Box::new(TilingNode::Leaf { window_id: right }),
        }, left)
    }

    #[test]
    fn removing_last_window_empties_the_group() {
        // a group holding a single leaf: removing it must leave the group empty,
        // not leave the dead leaf in place. This is the RemoveMe backstop.
        let mut g = leaf_group(1);
        assert!(g.remove_window(1));
        assert!(g.layout.is_none());
        assert_eq!(g.count_windows(), 0);
    }

    #[test]
    fn removing_one_of_two_windows_keeps_the_group_populated() {
        // group with split(1, 2): removing 2 collapses to bare leaf(1), group stays Some.
        let mut g = split_group(1, 2);
        assert!(g.remove_window(2));
        assert!(g.layout.is_some());
        assert_eq!(g.count_windows(), 1);
    }

    #[test]
    fn removing_missing_window_reports_not_found() {
        let mut g = leaf_group(1);
        assert!(!g.remove_window(99));
        assert!(g.layout.is_some());
        assert_eq!(g.count_windows(), 1);
    }

    #[test]
    fn removing_from_an_empty_group_reports_not_found() {
        let mut g = leaf_group(1);
        g.remove_window(1); // now empty
        assert!(!g.remove_window(1));
        assert!(g.layout.is_none());
    }
    #[test]
    fn scroll_wraps_every_direction() {
        let mut col = Column::new(50);
        for i in 1..=3 {
            col.add_group(leaf_group(i));
        }
        col.scroll_column(-1);
        assert_eq!(col.active_row, 2);
        col.scroll_column(3);
        assert_eq!(col.active_row, 2);
        col.scroll_column(7);
        assert_eq!(col.active_row, 0);
        col.scroll_column(-7);
        assert_eq!(col.active_row, 2);
    }
    fn active_window(col: &Column) -> u32 {
        match &col.groups[col.active_row].layout {
            Some(TilingNode::Leaf { window_id }) => *window_id,
            _ => panic!("test columns are single leaves"),
        }
    }
    #[test]
    fn rotate_active_groups_moves_only_active_groups_across_columns() {
        // Zero seeded columns: the loop below builds the exact 3-column grid
        // the test drives; Monitor::new(1, 3) would seed 3 empty decoys ahead
        // of them.
        let mut mon = Monitor::new(1, 0);
        for i in 1..=3 { let mut c = Column::new(50); c.add_group(leaf_group(i)); mon.add_column(c); }
        mon.rotate_active_groups(-1);
        // trace your bubble on [1,2,3] to lock the direction, then assert all three:
        // swap(0,1) -> [2,1,3], swap(1,2) -> [2,3,1]   ==> a LEFT rotation
        assert_eq!(active_window(&mon.columns[0]), 2);
        assert_eq!(active_window(&mon.columns[1]), 3);
        assert_eq!(active_window(&mon.columns[2]), 1);
  }

    // Two rows per column: [[1,2],[3,4],[5,6]], each column parked on row 0.
    fn three_by_two() -> Monitor {
        let mut mon = Monitor::new(1, 0);
        for i in 0..3u32 {
            let mut c = Column::new(50);
            c.add_group(leaf_group(2 * i + 1));
            c.add_group(leaf_group(2 * i + 2));
            c.active_row = 0;
            mon.add_column(c);
        }
        mon
    }
    fn row_ids(col: &Column) -> Vec<u32> {
        col.groups.iter().map(|g| match &g.layout {
            Some(TilingNode::Leaf { window_id }) => *window_id,
            _ => panic!("test columns are single leaves"),
        }).collect()
    }

    #[test]
    fn rotate_columns_carries_every_row_of_each_column() {
        // A B -> B A
        // C D -> D C   (the whole column moves, not just the active row)
        let mut mon = Monitor::new(1, 0);
        for (top, bottom) in [(1, 3), (2, 4)] {
            let mut c = Column::new(50);
            c.add_group(leaf_group(top));
            c.add_group(leaf_group(bottom));
            c.active_row = 0;
            mon.add_column(c);
        }
        mon.rotate_columns(1);
        assert_eq!(row_ids(&mon.columns[0]), vec![2, 4]);
        assert_eq!(row_ids(&mon.columns[1]), vec![1, 3]);
    }

    #[test]
    fn rotate_columns_positive_motion_moves_content_right() {
        let mut mon = three_by_two();
        mon.rotate_columns(1);
        assert_eq!(row_ids(&mon.columns[0]), vec![5, 6], "the last column wraps to the front");
        assert_eq!(row_ids(&mon.columns[1]), vec![1, 2]);
        assert_eq!(row_ids(&mon.columns[2]), vec![3, 4]);
        mon.rotate_columns(-1);
        assert_eq!(row_ids(&mon.columns[0]), vec![1, 2], "-1 undoes +1");
    }

    #[test]
    fn rotate_columns_matches_rotate_active_groups_direction() {
        let mut whole = three_by_two();
        let mut active = three_by_two();
        whole.rotate_columns(1);
        active.rotate_active_groups(1);
        for c in 0..3 {
            assert_eq!(active_window(&whole.columns[c]), active_window(&active.columns[c]));
        }
    }

    #[test]
    fn rotate_columns_wraps_motion_larger_than_the_column_count() {
        let mut mon = three_by_two();
        mon.rotate_columns(4); // 4 mod 3 = 1
        assert_eq!(row_ids(&mon.columns[0]), vec![5, 6]);
        let mut mon = three_by_two();
        mon.rotate_columns(-3); // a full turn
        assert_eq!(row_ids(&mon.columns[0]), vec![1, 2]);
    }

    #[test]
    fn rotate_columns_keeps_each_columns_active_row() {
        let mut mon = three_by_two();
        mon.columns[2].active_row = 1;
        mon.rotate_columns(1);
        assert_eq!(mon.columns[0].active_row, 1, "active_row travels with its column");
        assert_eq!(active_window(&mon.columns[0]), 6);
    }

    // ---- add_window ----
    fn empty_group() -> Group {
        Group::empty()
    }

    // is `id` present anywhere in the group's tree?
    fn has_window(g: &Group, id: u32) -> bool {
        g.layout.as_ref().is_some_and(|n| n.find_window(id).is_some())
    }

    #[test]
    fn add_to_empty_group_seeds_the_root_leaf() {
        // First window into an empty group becomes the bare root. focused_id is
        // irrelevant here (no tree to search), so a nonsense value must still work.
        let mut g = empty_group();
        g.add_window(SplitDirection::Horizontal, 1, 999);
        assert!(g.layout.is_some());
        assert_eq!(g.count_windows(), 1);
        assert!(has_window(&g, 1));
    }

    #[test]
    fn add_splits_the_focused_leaf() {
        // group holding leaf(1); add 2 focused on 1 -> both present, count 2.
        let mut g = leaf_group(1);
        g.add_window(SplitDirection::Horizontal, 2, 1);
        assert_eq!(g.count_windows(), 2);
        assert!(has_window(&g, 1));
        assert!(has_window(&g, 2));
    }

    #[test]
    fn add_splits_the_focused_leaf_deep_in_the_tree() {
        // split(1, 2); add 3 focused on 2 -> split(1, split(2, 3)). The unfocused
        // sibling (window 1) must be left structurally untouched at the root's left.
        let mut g = split_group(1, 2);
        g.add_window(SplitDirection::Horizontal, 3, 2);
        assert_eq!(g.count_windows(), 3);
        assert!(has_window(&g, 3));
        match g.layout.as_ref().unwrap() {
            TilingNode::Split { left_child, .. } => {
                assert!(matches!(**left_child, TilingNode::Leaf { window_id: 1 }));
            }
            _ => panic!("root should still be a split"),
        }
    }

    #[test]
    fn add_with_an_unfocused_target_splits_the_first_leaf() {
        // focused_id isn't in this group's tree -> fall back to splitting the
        // leftmost leaf rather than dropping. This is the old leak, now closed:
        // group holds leaf(1); add 2 focused on a nonexistent 99 -> both present.
        let mut g = leaf_group(1);
        g.add_window(SplitDirection::Horizontal, 2, 99);
        assert_eq!(g.count_windows(), 2);
        assert!(has_window(&g, 1));
        assert!(has_window(&g, 2));
    }

    #[test]
    fn add_with_no_focus_targets_the_leftmost_leaf() {
        // split(1, 2); spawn with no focus (id 0 is never a real window) -> the
        // new window splits the leftmost leaf (1), giving split(split(1, 3), 2).
        // The right sibling (2) must be left structurally untouched.
        let mut g = split_group(1, 2);
        g.add_window(SplitDirection::Horizontal, 3, 0);
        assert_eq!(g.count_windows(), 3);
        assert!(has_window(&g, 3));
        match g.layout.as_ref().unwrap() {
            TilingNode::Split { left_child, right_child, .. } => {
                assert!(matches!(**right_child, TilingNode::Leaf { window_id: 2 }));
                match &**left_child {
                    TilingNode::Split { left_child: ll, right_child: lr, .. } => {
                        assert!(matches!(**ll, TilingNode::Leaf { window_id: 1 }));
                        assert!(matches!(**lr, TilingNode::Leaf { window_id: 3 }));
                    }
                    _ => panic!("left child should have become split(1, 3)"),
                }
            }
            _ => panic!("root should be a split"),
        }
    }

    // ---- grow_active_column ----

    #[test]
    fn grow_appends_after_the_only_row_and_activates_the_new_group() {
        // Single-group column (active_row 0 == last row): grow adds a second
        // group and jumps active_row to it. The new group is empty; the existing
        // window is left untouched at row 0.
        // Zero seeded columns: this test builds the single column it inspects
        // itself, so Monitor::new(0, 1) would leave a decoy seeded column at
        // index 0 ahead of the one built below.
        let mut mon = Monitor::new(0, 0);
        let mut c = Column::new(0);
        c.add_group(leaf_group(1));
        mon.add_column(c);

        mon.grow_active_column();

        let col = &mon.columns[0];
        assert_eq!(col.groups.len(), 2);
        assert_eq!(col.active_row, 1);
        assert!(col.groups[1].layout.is_none(), "new group starts empty");
        assert!(has_window(&col.groups[0], 1), "existing window stays at row 0");
    }

    #[test]
    fn grow_from_a_non_last_row_inserts_in_place_not_at_the_end() {
        // Column [g1, g2, g3] with the middle row active. Grow must insert the
        // fresh group directly *after* the active row (row 2) and activate it --
        // not append after g3. g3 shifts down to row 3, untouched. This is the
        // positional-insert guarantee that scroll(1) relies on to be correct.
        // Zero seeded columns, same reasoning as the test above.
        let mut mon = Monitor::new(0, 0);
        let mut c = Column::new(0);
        for i in 1..=3 { c.add_group(leaf_group(i)); }
        mon.add_column(c);
        mon.columns[0].active_row = 1;

        mon.grow_active_column();

        let col = &mon.columns[0];
        assert_eq!(col.groups.len(), 4);
        assert_eq!(col.active_row, 2, "the new group is now active");
        assert!(col.groups[2].layout.is_none(), "row 2 is the fresh empty group");
        assert!(has_window(&col.groups[1], 2), "the grown-from group stays at row 1");
        assert!(has_window(&col.groups[3], 3), "the row below shifted down, not overwritten");
    }

    // ---- add_window threads the split direction through to the node ----
    // Every add_window test above uses Horizontal and never inspects the axis,
    // so a dropped or hardcoded direction here would go unnoticed. These pin it.
    fn group_axis(g: &Group) -> Option<SplitDirection> {
        match g.layout.as_ref()? {
            TilingNode::Split { split_direction, .. } => Some(*split_direction),
            _ => None,
        }
    }

    #[test]
    fn add_window_honors_a_vertical_split() {
        // leaf(1) + add 2 focused on 1, Vertical -> the group's root becomes a
        // Vertical split, proving the direction survives the grid->tiling hop.
        let mut g = leaf_group(1);
        g.add_window(SplitDirection::Vertical, 2, 1);
        assert_eq!(g.count_windows(), 2);
        assert!(matches!(group_axis(&g), Some(SplitDirection::Vertical)));
    }

    #[test]
    fn seeding_an_empty_group_ignores_direction_and_makes_no_split() {
        // The first window into an empty group is a bare leaf regardless of the
        // requested direction -- nothing to split yet, so no axis applies.
        let mut g = empty_group();
        g.add_window(SplitDirection::Vertical, 1, 0);
        assert!(matches!(g.layout.as_ref(), Some(TilingNode::Leaf { window_id: 1 })));
        assert!(group_axis(&g).is_none());
    }

    // ---- directional move across the group grid ----
    // Build a monitor from a column spec: each inner slice lists the window id
    // in each group's single leaf (rows top-to-bottom); `active_rows` seeds each
    // column's cursor. Enough to exercise ragged-grid row selection. Columns
    // here are always non-empty -- the empty-group cases are built by hand below.
    fn monitor_from(columns: &[&[u32]], active_rows: &[usize]) -> Monitor {
        // Monitor::new pre-seeds `visible_columns` empty columns; that would
        // interleave decoys ahead of the hand-built columns below, so start
        // from zero seeded columns and set visible_columns directly once the
        // real columns are in place.
        let mut mon = Monitor::new(0, 0);
        for (ci, ids) in columns.iter().enumerate() {
            let mut col = Column::new(0);
            for &id in ids.iter() {
                col.add_group(leaf_group(id));
            }
            col.active_row = active_rows[ci];
            mon.add_column(col);
        }
        mon.visible_columns = columns.len().max(1);
        mon
    }

    #[test]
    fn find_column_and_row_locates_a_window_in_a_ragged_grid() {
        // window 4 lives in column 1, row 2 -- the finder must return exactly that.
        let mon = monitor_from(&[&[1], &[2, 3, 4]], &[0, 0]);
        assert_eq!(mon.find_column_and_row_by_window_id(4), Some((1, 2)));
        assert_eq!(mon.find_column_and_row_by_window_id(1), Some((0, 0)));
        assert_eq!(mon.find_column_and_row_by_window_id(99), None);
    }

    #[test]
    fn direction_up_down_walk_rows_within_the_column() {
        // single column [1,2,3]; window 2 (row 1) resolves to row 0 up / row 2 down.
        let mon = monitor_from(&[&[1, 2, 3]], &[0]);
        assert_eq!(mon.find_group_by_direction(2, Direction::Up), Some((0, 0)));
        assert_eq!(mon.find_group_by_direction(2, Direction::Down), Some((0, 2)));
    }

    #[test]
    fn vertical_moves_no_op_at_the_column_edges() {
        // top row can't go up, bottom row can't go down -- both None, no wrap.
        let mon = monitor_from(&[&[1, 2, 3]], &[0]);
        assert_eq!(mon.find_group_by_direction(1, Direction::Up), None);
        assert_eq!(mon.find_group_by_direction(3, Direction::Down), None);
    }

    #[test]
    fn horizontal_moves_no_op_at_the_outer_columns() {
        // lone column: nothing to the left or right of window 1.
        let mon = monitor_from(&[&[1]], &[0]);
        assert_eq!(mon.find_group_by_direction(1, Direction::Left), None);
        assert_eq!(mon.find_group_by_direction(1, Direction::Right), None);
    }

    #[test]
    fn horizontal_move_lands_in_the_destination_columns_active_row() {
        // The ragged-grid contract: moving across columns ignores the *source*
        // row and targets the destination column's active_row. Column 1's cursor
        // sits on row 2, so Right from column 0 lands at (1, 2) -- not (1, 0),
        // and not a clamp of the source row.
        let mon = monitor_from(&[&[1], &[2, 3, 4]], &[0, 2]);
        assert_eq!(mon.find_group_by_direction(1, Direction::Right), Some((1, 2)));
        // Left from the deep column resolves against the shallow column's
        // active_row (0), which is in-bounds even though source row 2 has no
        // counterpart in column 0.
        assert_eq!(mon.find_group_by_direction(4, Direction::Left), Some((0, 0)));
    }

    #[test]
    fn find_group_by_direction_reports_none_for_a_missing_window() {
        let mon = monitor_from(&[&[1, 2]], &[0]);
        assert_eq!(mon.find_group_by_direction(99, Direction::Down), None);
    }

    #[test]
    fn move_window_into_an_empty_group_relocates_and_moves_the_cursor() {
        // column 0: [leaf(1)]; column 1: [empty group]. Move 1 into (1, 0).
        let mut mon = Monitor::new(0, 2);
        let mut c0 = Column::new(0);
        c0.add_group(leaf_group(1));
        mon.add_column(c0);
        let mut c1 = Column::new(0);
        c1.add_group(empty_group());
        mon.add_column(c1);

        mon.move_window_to_group(1, 1, 0, SplitDirection::Horizontal);

        assert!(!has_window(&mon.columns[0].groups[0], 1), "source no longer holds it");
        assert!(mon.columns[0].groups[0].layout.is_none(), "emptied source is kept, not pruned");
        assert!(has_window(&mon.columns[1].groups[0], 1), "landed in the destination group");
        assert!(
            matches!(mon.columns[1].groups[0].layout.as_ref(), Some(TilingNode::Leaf { window_id: 1 })),
            "seeding an empty group makes a bare leaf, no split"
        );
        assert_eq!(mon.active_column, 1, "cursor followed to the destination column");
        assert_eq!(mon.columns[1].active_row, 0, "cursor followed to the destination row");
    }

    #[test]
    fn move_window_into_a_populated_group_splits_along_the_given_axis() {
        // column 0: [leaf(1)]; column 1: [leaf(2)]. Move 1 into (1, 0) Vertical:
        // the destination leaf(2) splits vertically to hold both windows, and the
        // axis is exactly the one handed to move_window_to_group (policy decides
        // it upstream; the model only threads it through).
        // Zero seeded columns: this test builds and indexes the exact two
        // columns it moves between, so Monitor::new(0, 2) would put decoy
        // seeded columns ahead of c0/c1.
        let mut mon = Monitor::new(0, 0);
        let mut c0 = Column::new(0);
        c0.add_group(leaf_group(1));
        mon.add_column(c0);
        let mut c1 = Column::new(0);
        c1.add_group(leaf_group(2));
        mon.add_column(c1);

        mon.move_window_to_group(1, 1, 0, SplitDirection::Vertical);

        let dest = &mon.columns[1].groups[0];
        assert!(has_window(dest, 1));
        assert!(has_window(dest, 2));
        assert_eq!(dest.count_windows(), 2);
        assert!(matches!(group_axis(dest), Some(SplitDirection::Vertical)));
    }

    // ---- gaps: outer (column<->edge/neighbour) and their composition with inner ----
    // Half-seam contract: monitor edges and inter-column seams both measure exactly
    // outer_gap (each column claims half of every shared seam). These tests pin the
    // seam arithmetic, the single-column edge case, the odd-value no-lost-pixel
    // guarantee, and that outer + inner gaps compose without interfering.
    use super::super::geometry::Rect;
    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect { x, y, width, height }
    }
    fn find(layout: &[(u32, Rect)], id: u32) -> Rect {
        layout.iter().find(|(i, _)| *i == id).expect("window id present in layout").1
    }

    #[test]
    fn outer_gap_makes_every_seam_and_edge_uniform_across_three_columns() {
        // 900px / 3 = 300px bands; outer_gap 30 => half-seam 15 either side of each
        // internal divider, full 30 at the monitor edges. All spacing reads as 30.
        let mon = monitor_from(&[&[1], &[2], &[3]], &[0, 0, 0]);
        let layout = mon.compute_layout(rect(0, 0, 900, 600), 30, 0);
        let (c0, c1, c2) = (find(&layout, 1), find(&layout, 2), find(&layout, 3));

        assert_eq!(c0, rect(30, 30, 255, 540));
        assert_eq!(c1, rect(315, 30, 270, 540));
        assert_eq!(c2, rect(615, 30, 255, 540));

        // left edge, right edge, and both internal seams all equal outer_gap
        assert_eq!(c0.x, 30);
        assert_eq!(900 - (c2.x + c2.width), 30);
        assert_eq!(c1.x - (c0.x + c0.width), 30);
        assert_eq!(c2.x - (c1.x + c1.width), 30);
        // vertical edges too
        assert_eq!(c0.y, 30);
        assert_eq!(600 - (c0.y + c0.height), 30);
    }

    #[test]
    fn single_column_inherits_outer_gap_on_all_four_edges() {
        // The lone-column case Max flagged: one leaf, no seams, so it's simply
        // inset by outer_gap on every side -- no smart-gaps special-case needed.
        let mon = monitor_from(&[&[1]], &[0]);
        let layout = mon.compute_layout(rect(0, 0, 800, 600), 20, 0);
        assert_eq!(find(&layout, 1), rect(20, 20, 760, 560));
    }

    #[test]
    fn odd_outer_gap_keeps_the_seam_exact_with_no_lost_pixel() {
        // outer_gap 15 is odd: half_low=7, half_high=8. The seam must still sum to
        // exactly 15 (7 from one column + 8 from its neighbour), not 14 -- this is
        // the whole reason for the low/high split rather than a bare /2.
        let mon = monitor_from(&[&[1], &[2]], &[0, 0]);
        let layout = mon.compute_layout(rect(0, 0, 600, 400), 15, 0);
        let (c0, c1) = (find(&layout, 1), find(&layout, 2));
        assert_eq!(c1.x - (c0.x + c0.width), 15); // seam exact despite odd gap
        assert_eq!(c0.x, 15);                     // left edge
        assert_eq!(600 - (c1.x + c1.width), 15);  // right edge
    }

    #[test]
    fn outer_and_inner_gaps_compose_in_a_split_column() {
        // Left column holds an h-split(1|2); right column a lone leaf 3. The inner
        // gap lives inside column 0's split; the outer gap sits between the columns.
        // Neither should perturb the other's arithmetic.
        // Zero seeded columns, then set visible_columns directly: this test
        // drives compute_layout, which reads visible_columns, so it still
        // needs it set to 2 -- just without decoy seeded columns ahead of
        // c0/c1 the way Monitor::new(0, 2) would produce.
        let mut mon = Monitor::new(0, 0);
        let mut c0 = Column::new(0);
        c0.add_group(split_group(1, 2));
        mon.add_column(c0);
        let mut c1 = Column::new(0);
        c1.add_group(leaf_group(3));
        mon.add_column(c1);
        mon.visible_columns = 2;

        let layout = mon.compute_layout(rect(0, 0, 800, 600), 20, 10);
        let (w1, w2, w3) = (find(&layout, 1), find(&layout, 2), find(&layout, 3));

        // column 0 bounds (20,20,370,560); split usable 360 -> 180 each, 10px seam
        assert_eq!(w1, rect(20, 20, 180, 560));
        assert_eq!(w2, rect(210, 20, 180, 560));
        // column 1 lone leaf, inset by outer_gap
        assert_eq!(w3, rect(410, 20, 370, 560));
        // inner seam inside column 0 = inner_gap; outer seam between columns = outer_gap
        assert_eq!(w2.x - (w1.x + w1.width), 10);
        assert_eq!(w3.x - (w2.x + w2.width), 20);
    }

    // ---- active_window: the group's focus cursor ----
    //
    // These assert the FIELD directly rather than going through
    // Monitor::active_window(). That accessor self-heals -- a stale id fails its
    // find_window filter and falls back to find_first_leaf_id -- so it reports a
    // plausible answer even when the field is unmaintained. Only reading
    // Group::active_window can catch a mutation site that forgot to update it.

    #[test]
    fn empty_group_has_no_active_window() {
        assert_eq!(Group::empty().active_window, None);
    }

    #[test]
    fn add_window_makes_the_new_window_active() {
        // New windows take focus in the compositor, so the model must agree the
        // moment they land -- otherwise every window open re-opens the exact
        // focus/active divergence this cursor exists to close.
        let mut g = leaf_group(1);
        g.add_window(SplitDirection::Horizontal, 2, 1);
        assert_eq!(g.active_window, Some(2));
    }

    #[test]
    fn add_window_into_an_empty_group_makes_it_active() {
        let mut g = empty_group();
        g.add_window(SplitDirection::Horizontal, 7, 999);
        assert_eq!(g.active_window, Some(7));
    }

    #[test]
    fn try_add_window_makes_the_new_window_active() {
        let mut g = leaf_group(1);
        assert!(g.try_add_window(SplitDirection::Horizontal, 2, 1));
        assert_eq!(g.active_window, Some(2));
    }

    #[test]
    fn refused_try_add_window_leaves_the_active_window_alone() {
        // focused_id isn't in this tree, so try_add declines. Monitor::add_window
        // walks every group calling this, so the decline path runs against most
        // groups on the monitor -- it must not disturb their cursors in passing.
        let mut g = leaf_group(1);
        assert!(!g.try_add_window(SplitDirection::Horizontal, 2, 99));
        assert_eq!(g.active_window, Some(1));
    }

    #[test]
    fn removing_the_active_window_inherits_the_survivor() {
        // split(1, 2) with 2 active; removing 2 collapses to leaf(1), so the
        // cursor must move to 1 rather than dangle on the dead id.
        let mut g = split_group(1, 2);
        g.active_window = Some(2);
        assert!(g.remove_window(2));
        assert_eq!(g.active_window, Some(1));
    }

    #[test]
    fn removing_the_active_window_inherits_its_sibling_not_the_first_leaf() {
        // split(1, split(2, 3)) with 2 active. Removing 2 collapses only the
        // inner split, so the cursor belongs on 3 -- 2's sibling. Answering with
        // the group's first leaf would throw focus to 1, across the group.
        let mut g = split_group(1, 2);
        g.add_window(SplitDirection::Horizontal, 3, 2);
        g.active_window = Some(2);
        assert!(g.remove_window(2));
        assert_eq!(g.active_window, Some(3));
    }

    #[test]
    fn removing_a_background_window_leaves_the_active_window_alone() {
        // 1 stays active while 2 closes from another pane. Reassigning
        // unconditionally would yank focus on every unrelated close.
        let mut g = split_group(1, 2);
        g.active_window = Some(1);
        assert!(g.remove_window(2));
        assert_eq!(g.active_window, Some(1));
    }

    #[test]
    fn removing_the_last_window_clears_the_active_window() {
        // The RemoveMe path: no survivor exists, so the cursor has to go to None.
        // An empty group is a legal place to stand (rotating onto an empty band),
        // so this is a real state, not an error.
        let mut g = leaf_group(1);
        assert!(g.remove_window(1));
        assert_eq!(g.active_window, None);
        assert!(g.layout.is_none());
    }

    // ---- Monitor::active_window projects the group cursor ----

    fn single_group_monitor(group: Group) -> Monitor {
        // visible_columns 0 so Monitor::new seeds no decoy columns ahead of ours.
        let mut mon = Monitor::new(1, 0);
        let mut col = Column::new(50);
        col.add_group(group);
        mon.add_column(col);
        mon
    }

    #[test]
    fn monitor_active_window_reports_the_group_cursor_not_the_first_leaf() {
        // The point of the whole merge: split(1, 2) with 2 active must answer 2.
        // Pre-merge this returned 1 unconditionally, which is what let seat focus
        // and the model disagree after a click on the second pane.
        let mut mon = single_group_monitor(split_group(1, 2));
        mon.columns[0].groups[0].active_window = Some(2);
        assert_eq!(mon.active_window(), Some(2));
    }

    #[test]
    fn monitor_active_window_falls_back_when_the_cursor_goes_stale() {
        // Defensive: a mutation site that fails to maintain the field degrades to
        // the old first-leaf answer instead of handing out a dead window id.
        let mut mon = single_group_monitor(split_group(1, 2));
        mon.columns[0].groups[0].active_window = Some(99);
        assert_eq!(mon.active_window(), Some(1));
    }

    #[test]
    fn monitor_active_window_is_none_on_an_empty_group() {
        let mon = single_group_monitor(Group::empty());
        assert_eq!(mon.active_window(), None);
    }

    // ---- locate / focus_window / reveal_window ----
    //
    // Fixture for this section: four columns of three single-window groups,
    // ids laid out column-major, with only the first three columns visible.
    //
    //      col 0     col 1     col 2   | col 3  (off-screen)
    //   r0   1         4         7     |  10
    //   r1   2         5         8     |  11
    //   r2   3         6         9     |  12
    //
    // Column 2 is the LAST visible one and column 3 the FIRST off-screen one,
    // so the pair straddles the `col < visible_columns` boundary.

    fn monitor_with_visible(columns: &[&[u32]], visible: usize) -> Monitor {
        let mut mon = monitor_from(columns, &vec![0; columns.len()]);
        mon.visible_columns = visible;
        mon
    }

    fn four_by_three() -> Monitor {
        monitor_with_visible(&[&[1, 2, 3], &[4, 5, 6], &[7, 8, 9], &[10, 11, 12]], 3)
    }

    // Ids compute_layout actually emits -- i.e. what is on screen.
    fn laid_out_ids(mon: &Monitor) -> Vec<u32> {
        mon.compute_layout(rect(0, 0, 900, 600), 0, 0)
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    #[test]
    fn locate_round_trips_every_coordinate_in_the_grid() {
        let mon = four_by_three();
        assert_eq!(mon.locate(1), Some((0, 0)));
        assert_eq!(mon.locate(6), Some((1, 2)));
        assert_eq!(mon.locate(7), Some((2, 0)));
        assert_eq!(mon.locate(12), Some((3, 2)));
    }

    #[test]
    fn locate_finds_a_window_nested_deep_in_a_split() {
        // locate searches the tree, not just first leaves, so focus_window can
        // rely on it to prove membership before writing a group's cursor.
        let mut mon = four_by_three();
        mon.columns[1].groups[2].add_window(SplitDirection::Horizontal, 99, 6);
        assert_eq!(mon.locate(99), Some((1, 2)));
    }

    #[test]
    fn locate_returns_none_for_an_unknown_window() {
        let mon = four_by_three();
        assert_eq!(mon.locate(999), None);
    }

    #[test]
    fn focus_window_sets_all_three_coordinates() {
        let mut mon = four_by_three();
        assert!(mon.focus_window(6));
        assert_eq!(mon.active_column, 1);
        assert_eq!(mon.columns[1].active_row, 2);
        assert_eq!(mon.columns[1].groups[2].active_window, Some(6));
        assert_eq!(mon.active_window(), Some(6));
    }

    #[test]
    fn focus_window_targets_the_named_leaf_not_the_groups_first() {
        // The divergence the sprint exists to close: focusing the second pane of
        // a split must leave the model agreeing rather than snapping back to the
        // first leaf the way the old active_window() did.
        let mut mon = four_by_three();
        mon.columns[0].groups[0].add_window(SplitDirection::Horizontal, 50, 1);
        assert!(mon.focus_window(1));
        assert_eq!(mon.active_window(), Some(1));
    }

    #[test]
    fn focus_window_on_an_unknown_id_changes_nothing() {
        let mut mon = four_by_three();
        mon.focus_window(6);
        assert!(!mon.focus_window(999));
        assert_eq!(mon.active_column, 1);
        assert_eq!(mon.columns[1].active_row, 2);
        assert_eq!(mon.active_window(), Some(6));
    }

    #[test]
    fn focus_window_alone_can_park_the_cursor_off_screen() {
        // Documented hazard, pinned so it stays deliberate: focus_window is pure
        // cursor movement, so on its own it can point active_column past
        // visible_columns -- focused, and never emitted by compute_layout. Any
        // caller that might target an off-screen window has to reveal first.
        let mut mon = four_by_three();
        assert!(mon.focus_window(10));
        assert_eq!(mon.active_column, 3);
        assert_eq!(mon.active_window(), Some(10));
        assert!(!laid_out_ids(&mon).contains(&10), "focus_window must not reveal");
    }

    #[test]
    fn reveal_is_a_noop_for_a_window_already_on_screen() {
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(1), Some(RevealKind::AlreadyVisible)));
        assert_eq!(mon.active_column, 0);
        assert_eq!(mon.columns[0].active_row, 0);
    }

    #[test]
    fn reveal_scrolls_a_visible_column_without_moving_the_cursor() {
        // The focus-neutral branch: bringing another row of a visible column into
        // view touches that column's active_row and nothing else, which is what
        // makes reveal safe to call on its own for attention requests.
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(6), Some(RevealKind::Scrolled { down: true })));
        assert_eq!(mon.columns[1].active_row, 2);
        assert_eq!(mon.active_column, 0);
        assert_eq!(mon.active_window(), Some(1));
        assert!(laid_out_ids(&mon).contains(&6));
    }

    #[test]
    fn reveal_scroll_direction_follows_the_row_it_moves_toward() {
        // `down` feeds Transition::Scroll, so it has to track the actual travel
        // rather than a fixed sense.
        let mut mon = four_by_three();
        mon.columns[1].active_row = 2;
        assert!(matches!(mon.reveal_window(4), Some(RevealKind::Scrolled { down: false })));
        assert_eq!(mon.columns[1].active_row, 0);
    }

    #[test]
    fn the_last_visible_column_scrolls_rather_than_rotating() {
        // Boundary guard for `col < visible_columns`: index visible_columns - 1
        // is still on screen, so it must take the scroll branch and the group
        // must not move. An off-by-one here would spin the whole cube whenever
        // the rightmost visible column changed rows.
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(9), Some(RevealKind::Scrolled { down: true })));
        assert_eq!(mon.locate(9), Some((2, 2)));
    }

    #[test]
    fn the_first_offscreen_column_rotates_into_the_visible_band() {
        // Other side of the same boundary: index == visible_columns is the first
        // column compute_layout drops, and it is by far the most common reveal
        // target. With `<=` it would have taken the scroll branch and stayed
        // invisible.
        //
        // Rotation lands it in the RIGHTMOST visible column, not the active one:
        // the cube spins just far enough to bring it on screen, so it enters from
        // the edge it was hiding behind.
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert_eq!(mon.locate(10), Some((2, 0)));
        assert_eq!(mon.locate(1), Some((3, 0)), "the leftmost active group wraps to the end");
        assert_eq!(mon.locate(4), Some((0, 0)), "every other active group shifts one column left");
        assert!(laid_out_ids(&mon).contains(&10));
    }

    #[test]
    fn reveal_scrolls_the_target_column_before_rotating_it() {
        // rotate_columns carries the whole column, rows included, so the target
        // keeps its row. The pre-scroll is what makes that row the one on screen:
        // window 12 sits at (3, 2), whose column is parked on row 0 -- without
        // it, column 3 would arrive showing 10.
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(12), Some(RevealKind::Rotated { .. })));
        assert_eq!(mon.locate(12), Some((2, 2)));
        assert_eq!(mon.columns[2].active_row, 2);
        assert!(laid_out_ids(&mon).contains(&12));
    }

    #[test]
    fn reveal_rotation_reports_the_slot_the_group_landed_in() {
        // reveal_slot's coordinates are the contract for empty destinations,
        // which have no window id to re-locate afterwards. They must name where
        // the group ENDED, not where it was asked for.
        let mut mon = four_by_three();
        let (kind, col, row) = mon.reveal_slot(3, 2, Some(Direction::Right)).expect("slot exists");
        assert!(matches!(kind, RevealKind::Rotated { .. }));
        assert_eq!((col, row), (2, 2));
        assert_eq!(mon.locate(12), Some((col, row)));
    }

    #[test]
    fn reveal_in_band_scroll_follows_travel_not_index_order() {
        // Wrapping down from the last group to the first: indices say "up", the
        // press said down.
        let mut mon = monitor_from(&[&[1, 2]], &[1]);
        assert_eq!(mon.reveal_slot(0, 0, Some(Direction::Down)), Some((RevealKind::Scrolled { down: true }, 0, 0)));
        let mut mon = monitor_from(&[&[1, 2]], &[0]);
        assert_eq!(mon.reveal_slot(0, 1, Some(Direction::Up)), Some((RevealKind::Scrolled { down: false }, 0, 1)));
        // No travel: index comparison.
        let mut mon = monitor_from(&[&[1, 2]], &[1]);
        assert_eq!(mon.reveal_slot(0, 0, None), Some((RevealKind::Scrolled { down: false }, 0, 0)));
        let mut mon = monitor_from(&[&[1, 2]], &[0]);
        assert_eq!(mon.reveal_slot(0, 1, None), Some((RevealKind::Scrolled { down: true }, 0, 1)));
    }

    #[test]
    fn reveal_travelling_right_enters_from_the_right_edge() {
        // A rightward step should slide the target in from the side it was
        // hiding behind, so it lands in the LAST visible column.
        let mut mon = four_by_three();
        assert_eq!(mon.reveal_slot(3, 0, Some(Direction::Right)), Some((RevealKind::Rotated { right: false }, 2, 0)));
        assert_eq!(mon.locate(10), Some((2, 0)));
    }

    #[test]
    fn reveal_travelling_left_wraps_the_last_column_into_the_first_slot() {
        // The wrap case: stepping Left off column 0 targets the LAST column.
        // Rotation is cyclic, so that is one step to the RIGHT, not a long spin
        // back across the cube -- and it enters at slot 0, the edge the user
        // was travelling toward.
        let mut mon = four_by_three();
        assert_eq!(mon.reveal_slot(3, 0, Some(Direction::Left)), Some((RevealKind::Rotated { right: true }, 0, 0)));
        assert_eq!(mon.locate(10), Some((0, 0)));
    }

    #[test]
    fn reveal_without_a_direction_takes_the_cheaper_rotation() {
        // Activation requests and clicks carry no sense of travel. Four columns
        // with two visible: the band is 1..3, so column 3 is one step left from
        // the right edge, and column 0 is one step right from the left edge.
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4]], 2);
        assert_eq!(mon.reveal_slot(3, 0, None), Some((RevealKind::Rotated { right: false }, 2, 0)));
        assert_eq!(mon.locate(4), Some((2, 0)));
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4]], 2);
        assert_eq!(mon.reveal_slot(0, 0, None), Some((RevealKind::Rotated { right: true }, 1, 0)));
        assert_eq!(mon.locate(1), Some((1, 0)));
    }

    #[test]
    fn a_distant_column_swaps_instead_of_spinning() {
        // Six columns, two visible: the band is 2..4. Column 0 is two steps
        // right of the left edge and three left of the right edge, so the
        // cheapest rotation is still more than one. Spinning that far drags
        // every other column across the screen for what the user experienced as
        // a jump to one window, so it trades places instead.
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5], &[6]], 2);
        assert_eq!(mon.reveal_slot(0, 0, None), Some((RevealKind::Swapped, 2, 0)));
        assert_eq!(mon.locate(1), Some((2, 0)));
        assert_eq!(mon.locate(3), Some((0, 0)), "the displaced group takes the vacated slot");
        assert!(laid_out_ids(&mon).contains(&1));
    }

    #[test]
    fn every_single_nav_step_stays_within_one_rotation() {
        // The property that keeps ordinary navigation out of the swap branch:
        // whichever way you travel, the first off-screen column in that
        // direction is exactly one rotation away.
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5], &[6]], 3);
        // Six columns, three visible: the band is 1..4.
        assert!(matches!(mon.reveal_slot(4, 0, Some(Direction::Right)), Some((RevealKind::Rotated { .. }, ..))));
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5], &[6]], 3);
        assert!(matches!(mon.reveal_slot(0, 0, Some(Direction::Left)), Some((RevealKind::Rotated { .. }, ..))));
    }

    #[test]
    fn reveal_slot_rejects_coordinates_outside_the_grid() {
        let mut mon = four_by_three();
        assert!(mon.reveal_slot(9, 0, None).is_none());
        assert!(mon.reveal_slot(0, 9, None).is_none());
    }

    #[test]
    fn reveal_is_focus_neutral_even_when_it_rotates() {
        // Every branch touches active_row and group placement, never
        // active_column -- which is what lets attention requests reveal a window
        // without stealing the cursor.
        let mut mon = four_by_three();
        assert!(mon.focus_window(2));
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert_eq!(mon.active_column, 0, "reveal must not move the cursor");
    }

    #[test]
    fn set_active_slot_points_the_cursor_at_an_empty_group() {
        let mut mon = four_by_three();
        mon.columns[2].groups.push(Group::empty());
        assert!(mon.set_active_slot(2, 3));
        assert_eq!(mon.active_column, 2);
        assert_eq!(mon.columns[2].active_row, 3);
        assert_eq!(mon.active_window(), None, "an empty slot focuses nothing");
    }

    #[test]
    fn set_active_slot_rejects_coordinates_outside_the_grid() {
        let mut mon = four_by_three();
        assert!(!mon.set_active_slot(9, 0));
        assert!(!mon.set_active_slot(0, 9));
        assert_eq!(mon.active_column, 0);
    }

    #[test]
    fn rotation_seeds_a_column_with_no_groups_instead_of_panicking() {
        // rotate_columns indexes groups[active_row] on EVERY column, so one with
        // none at all is an index panic -- a wider blast radius than the old swap,
        // which only touched two columns. seed_empty_columns is what keeps it safe.
        let mut mon = four_by_three();
        mon.columns[0].groups.clear();
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert_eq!(mon.locate(10), Some((2, 0)));
        assert!(!mon.columns[0].groups.is_empty(), "the empty column is seeded, not skipped");
    }

    #[test]
    fn reveal_returns_none_for_an_unknown_window() {
        let mut mon = four_by_three();
        assert!(mon.reveal_window(999).is_none());
        assert_eq!(mon.active_column, 0);
    }

    #[test]
    fn reveal_then_focus_puts_an_offscreen_window_on_screen_and_under_the_cursor() {
        // The composition the plumbing performs, in the order it must happen.
        // reveal relocates the group, so focus_window runs second to pick up the
        // post-rotation coordinates from locate; reversing them would write the
        // pre-rotation column and leave the cursor pointing at whatever spun into
        // its place.
        let mut mon = four_by_three();
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert!(mon.focus_window(10));
        assert_eq!(mon.active_column, 2);
        assert_eq!(mon.active_window(), Some(10));
        assert!(laid_out_ids(&mon).contains(&10));
    }

    #[test]
    fn reveal_then_focus_is_the_invariant_for_every_window_in_the_grid() {
        // Sweep the whole fixture: after the pair, seat-side focus (which reads
        // active_window) always names the requested window AND that window is
        // always on screen. This is the invariant the merge is built on, so it
        // is worth asserting exhaustively rather than at sampled coordinates.
        for id in 1..=12u32 {
            let mut mon = four_by_three();
            assert!(mon.reveal_window(id).is_some(), "reveal failed for {id}");
            assert!(mon.focus_window(id), "focus failed for {id}");
            assert_eq!(mon.active_window(), Some(id), "cursor wrong for {id}");
            assert!(laid_out_ids(&mon).contains(&id), "{id} not on screen");
        }
    }

    #[test]
    fn reveal_survives_an_active_column_outside_the_visible_range() {
        // Regression from the swap era: reveal assumed active_column <
        // visible_columns, which move_active_column's rem_euclid used to
        // guarantee. Two things broke that: DecrementVisibleColumns shrinks the
        // visible range without clamping active_column, and focus_window sets it
        // with no bound at all. Rotation is immune -- it never reads
        // active_column -- but the case is worth keeping pinned.
        let mut mon = four_by_three();
        mon.visible_columns = 2;   // band is now 1..3
        mon.active_column = 0;     // pointing at a column outside it
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert!(laid_out_ids(&mon).contains(&10), "revealed window must be on screen");
    }

    #[test]
    fn rotation_seeds_every_empty_column_it_passes_through() {
        // Rotation carries groups across the whole row of columns, so seeding
        // just the source and destination is not enough.
        let mut mon = four_by_three();
        mon.visible_columns = 2;
        mon.active_column = 0;
        mon.columns[1].groups.clear();
        assert!(matches!(mon.reveal_window(10), Some(RevealKind::Rotated { .. })));
        assert!(laid_out_ids(&mon).contains(&10));
    }

    // ---- visible-band cursor clamping ----
    // compute_layout emits columns[0..visible_columns), so active_column has to stay
    // inside that band or nav drives a column that is not on screen.

    #[test]
    fn shrinking_the_visible_band_pulls_the_cursor_back_on_screen() {
        let mut mon = monitor_from(&[&[1], &[2], &[3]], &[0, 0, 0]);
        mon.active_column = 2;
        mon.increment_visible_columns(-1);
        assert_eq!(mon.visible_columns, 2);
        assert_eq!(
            mon.active_column, 1,
            "cursor must not sit on a column compute_layout no longer emits"
        );
    }

    #[test]
    fn shrinking_leaves_an_already_visible_cursor_alone() {
        let mut mon = monitor_from(&[&[1], &[2], &[3]], &[0, 0, 0]);
        mon.active_column = 0;
        mon.increment_visible_columns(-1);
        assert_eq!(mon.active_column, 0);
    }

    #[test]
    fn growing_the_visible_band_never_moves_the_cursor() {
        let mut mon = monitor_from(&[&[1], &[2], &[3]], &[0, 0, 0]);
        mon.increment_visible_columns(-2);
        assert_eq!(mon.active_column, 1, "band is 1..2, so the cursor was pulled to column 1");
        mon.increment_visible_columns(2);
        assert_eq!(mon.visible_columns, 3);
        assert_eq!(
            mon.active_column, 1,
            "widening reveals columns; it does not chase the cursor"
        );
    }

    #[test]
    fn collapsing_to_one_column_leaves_the_cursor_addressable() {
        let mut mon = monitor_from(&[&[1], &[2], &[3]], &[0, 0, 0]);
        mon.active_column = 2;
        mon.increment_visible_columns(-5);
        assert_eq!(mon.visible_columns, 1, "band clamps to 1, never 0");
        assert_eq!(mon.active_column, 1, "the band is 1..2");
        assert_eq!(
            mon.active_window(),
            Some(2),
            "the cursor must address the one visible column"
        );
    }

    // ---- swap_active_group ----

    #[test]
    fn swapping_up_trades_rows_and_keeps_the_cursor_on_the_slot() {
        // The cursor stays put, so the group that swapped in becomes active.
        let mut mon = four_by_three();
        mon.columns[0].active_row = 1;      // group holding window 2
        assert!(mon.swap_active_group(Direction::Up));
        assert_eq!(mon.locate(2), Some((0, 0)));
        assert_eq!(mon.locate(1), Some((0, 1)), "the displaced group takes the vacated row");
        assert_eq!(mon.columns[0].active_row, 1);
        assert_eq!(mon.active_window(), Some(1), "the displaced group is now under the cursor");
    }

    #[test]
    fn swapping_right_trades_columns_at_their_active_rows() {
        // Horizontal swaps hit the destination column's ACTIVE row -- the group
        // actually on screen beside you, not the one sharing your row index.
        let mut mon = four_by_three();
        mon.columns[1].active_row = 2;      // column 1 is showing window 6
        assert!(mon.swap_active_group(Direction::Right));
        assert_eq!(mon.locate(1), Some((1, 2)));
        assert_eq!(mon.locate(6), Some((0, 0)));
        assert_eq!(mon.active_column, 0);
        assert_eq!(mon.active_window(), Some(6));
    }

    #[test]
    fn swapping_left_trades_columns_in_the_other_order() {
        // The split_at_mut halves swap roles depending on which column is lower;
        // getting the row pairing backwards here reads the wrong group out.
        let mut mon = four_by_three();
        assert!(mon.focus_window(4));       // column 1, row 0
        assert!(mon.swap_active_group(Direction::Left));
        assert_eq!(mon.locate(4), Some((0, 0)));
        assert_eq!(mon.locate(1), Some((1, 0)));
        assert_eq!(mon.active_column, 1);
        assert_eq!(mon.active_window(), Some(1));
    }

    #[test]
    fn swapping_does_not_wrap_at_an_edge() {
        // Unlike directional focus: flinging a group across the whole cube is
        // not what "trade with the one beside me" means.
        let mut mon = four_by_three();
        assert!(!mon.swap_active_group(Direction::Up), "row 0 has nothing above");
        assert!(!mon.swap_active_group(Direction::Left), "column 0 has nothing left");
        assert_eq!(mon.locate(1), Some((0, 0)), "a refused swap changes nothing");
    }

    #[test]
    fn swapping_right_stops_at_the_visible_band() {
        // Sending your own group off screen and following it there is never the
        // intent, so horizontal swaps are capped to what is drawn.
        let mut mon = four_by_three();       // 4 columns, 3 visible
        mon.active_column = 2;               // last visible column
        assert!(!mon.swap_active_group(Direction::Right));
        assert_eq!(mon.locate(7), Some((2, 0)));
        assert_eq!(mon.active_column, 2);
    }

    #[test]
    fn swapping_works_against_an_empty_group() {
        // Trading into an empty slot is the useful case: it is how a group gets
        // moved somewhere there is room for it.
        let mut mon = four_by_three();
        mon.columns[0].groups.push(Group::empty());
        mon.columns[0].active_row = 2;      // window 3, empty row 3 below
        assert!(mon.swap_active_group(Direction::Down));
        assert_eq!(mon.locate(3), Some((0, 3)));
        assert_eq!(mon.columns[0].active_row, 2);
        assert_eq!(mon.active_window(), None, "the empty group swapped in under the cursor");
    }

    // ---- move_window_to_new_column ----

    #[test]
    fn promoting_to_the_right_inserts_after_the_active_column() {
        let mut mon = four_by_three();
        let visible_before = mon.visible_columns();
        mon.move_window_to_new_column(1, false);
        assert_eq!(mon.locate(1), Some((1, 0)));
        assert_eq!(mon.active_column, 1, "the cursor lands on the new column");
        assert_eq!(mon.active_window(), Some(1));
        assert_eq!(mon.visible_columns(), visible_before + 1, "the band widens to keep it drawn");
        assert!(laid_out_ids(&mon).contains(&1));
    }

    #[test]
    fn promoting_to_the_left_inserts_before_the_active_column() {
        let mut mon = four_by_three();
        assert!(mon.focus_window(4));        // column 1
        mon.move_window_to_new_column(4, true);
        assert_eq!(mon.locate(4), Some((1, 0)), "inserted at the old index, pushing column 1 right");
        // (2, 1), not (2, 0): detaching 4 empties row 0 rather than pruning it
        // (see Monitor::remove_window's TODO), so 5 keeps its row index while the
        // whole column shifts one to the right. RemoveWindow on that empty row is
        // what cleans it up.
        assert_eq!(mon.locate(5), Some((2, 1)), "the column it displaced shifts right");
        assert_eq!(mon.active_column, 1);
        assert_eq!(mon.active_window(), Some(4));
        assert!(laid_out_ids(&mon).contains(&4));
    }

    #[test]
    fn promoting_leaves_the_source_group_populated() {
        // Column 0 holds 1/2/3 in separate rows, so pulling 1 out must not
        // disturb the other two.
        let mut mon = four_by_three();
        mon.move_window_to_new_column(1, false);
        assert_eq!(mon.locate(2), Some((0, 1)));
        assert_eq!(mon.locate(3), Some((0, 2)));
    }

    // ---- zoom_visible_columns ----

    fn seven_singles(visible: usize) -> Monitor {
        monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5], &[6], &[7]], visible)
    }

    #[test]
    fn zooming_in_rotates_an_edge_column_just_back_on_screen() {
        let mut mon = seven_singles(3);          // band 2..5
        assert!(mon.focus_window(5));            // column 4, right edge
        mon.zoom_visible_columns(-1);            // band 2..4
        assert_eq!(mon.band(), 2..4);
        assert_eq!(mon.locate(5), Some((3, 0)), "one step, to the new right edge");
        assert_eq!(mon.active_column, 3);
        assert_eq!(mon.active_window(), Some(5));
    }

    #[test]
    fn zooming_in_leaves_a_column_that_stays_on_screen_alone() {
        let mut mon = seven_singles(3);
        assert!(mon.focus_window(3));            // column 2, still in band 2..4
        mon.zoom_visible_columns(-1);
        assert_eq!(mon.locate(1), Some((0, 0)), "no rotation");
        assert_eq!(mon.active_window(), Some(3));
    }

    #[test]
    fn zooming_in_from_three_moves_the_middle_column_left_for_any_column_count() {
        for len in 3..=8 {
            let cols: Vec<Vec<u32>> = (1..=len).map(|id| vec![id]).collect();
            let refs: Vec<&[u32]> = cols.iter().map(|c| c.as_slice()).collect();
            let mut mon = monitor_with_visible(&refs, 3);
            let middle = mon.band().start + 1;
            assert!(mon.focus_window(middle as u32 + 1));
            mon.zoom_visible_columns(-1);
            assert_eq!(mon.active_column, mon.band().start, "len {len}");
            assert_eq!(mon.active_window(), Some(middle as u32 + 1), "len {len}");
            mon.zoom_visible_columns(-1);
            mon.zoom_visible_columns(1);
            assert_eq!(mon.active_column, mon.band().start, "len {len}: 1 -> 2");
        }
    }

    #[test]
    fn zooming_out_centers_the_cursor_column() {
        let mut mon = seven_singles(2);          // band 2..4
        assert!(mon.focus_window(4));            // column 3
        mon.zoom_visible_columns(1);             // band 2..5, middle slot 3
        assert_eq!(mon.locate(4), Some((3, 0)));
        assert_eq!(mon.active_window(), Some(4));

        mon.zoom_visible_columns(1);             // band 1..5, even: left of center = 2
        assert_eq!(mon.band(), 1..5);
        assert_eq!(mon.locate(4), Some((2, 0)));
        assert_eq!(mon.active_column, 2);
        assert_eq!(mon.active_window(), Some(4));
    }

    #[test]
    fn zooming_past_the_limits_changes_nothing() {
        let mut mon = seven_singles(7);
        assert!(mon.focus_window(7));
        mon.zoom_visible_columns(1);
        assert_eq!(mon.locate(7), Some((6, 0)));
        let mut mon = seven_singles(1);
        assert!(mon.focus_window(4));
        mon.zoom_visible_columns(-1);
        assert_eq!(mon.locate(4), Some((3, 0)));
    }

    // ---- moving a window out of the band ----

    // The sequence move_focused_window_by_direction runs: carry the window into
    // an off-band column, then reveal it with the travel direction.
    #[test]
    fn a_window_moved_off_the_band_is_rotated_back_into_view() {
        // 5 columns, 3 visible: band 1..4, column 4 hidden on the right.
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5]], 3);
        assert_eq!(mon.band(), 1..4);
        assert!(mon.focus_window(4));
        mon.move_window_to_group(4, 4, 0, SplitDirection::Horizontal);
        let (col, row) = mon.locate(4).unwrap();
        assert!(!mon.band().contains(&col), "precondition: the move lands off screen");

        let kind = mon.reveal_slot(col, row, Some(Direction::Right)).map(|(k, _, _)| k);
        assert!(mon.focus_window(4));
        assert_eq!(kind, Some(RevealKind::Rotated { right: false }));
        let (col, _) = mon.locate(4).unwrap();
        assert_eq!(col, mon.band().end - 1, "lands at the band's right edge");
        assert_eq!(mon.active_column, col);
        assert_eq!(mon.active_window(), Some(4));
        assert!(laid_out_ids(&mon).contains(&4));
    }

    #[test]
    fn a_window_moved_off_the_left_of_the_band_lands_at_its_left_edge() {
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3], &[4], &[5]], 3);
        assert!(mon.focus_window(2));
        mon.move_window_to_group(2, 0, 0, SplitDirection::Horizontal);
        let (col, row) = mon.locate(2).unwrap();
        let kind = mon.reveal_slot(col, row, Some(Direction::Left)).map(|(k, _, _)| k);
        assert!(mon.focus_window(2));
        assert_eq!(kind, Some(RevealKind::Rotated { right: true }));
        assert_eq!(mon.locate(2).unwrap().0, mon.band().start);
        assert_eq!(mon.active_window(), Some(2));
    }

    // ---- move_window_to_new_group ----

    // four_by_three with 99 split into the middle group of column 1, beside 5.
    fn four_by_three_with_pair() -> Monitor {
        let mut mon = four_by_three();
        mon.columns[1].groups[1].add_window(SplitDirection::Horizontal, 99, 5);
        assert!(mon.focus_window(99));
        mon
    }

    #[test]
    fn splitting_down_inserts_below_and_activates_the_new_group() {
        let mut mon = four_by_three_with_pair();
        mon.move_window_to_new_group(99, true);
        assert_eq!(mon.locate(99), Some((1, 2)));
        assert_eq!(mon.locate(5), Some((1, 1)), "the source group keeps its row");
        assert_eq!(mon.locate(6), Some((1, 3)), "rows below shift down");
        assert_eq!(mon.active_column, 1);
        assert_eq!(mon.columns[1].active_row, 2);
        assert_eq!(mon.active_window(), Some(99));
    }

    #[test]
    fn splitting_up_inserts_above_and_pushes_the_source_down() {
        let mut mon = four_by_three_with_pair();
        mon.move_window_to_new_group(99, false);
        assert_eq!(mon.locate(99), Some((1, 1)));
        assert_eq!(mon.locate(5), Some((1, 2)), "the source group shifts below the new one");
        assert_eq!(mon.locate(4), Some((1, 0)), "rows above are untouched");
        assert_eq!(mon.columns[1].active_row, 1);
        assert_eq!(mon.active_window(), Some(99));
    }

    #[test]
    fn splitting_a_lone_window_is_a_no_op() {
        let mut mon = four_by_three();
        assert!(mon.focus_window(5));
        mon.move_window_to_new_group(5, true);
        assert_eq!(mon.columns[1].groups.len(), 3, "no empty group left behind");
        assert_eq!(mon.locate(5), Some((1, 1)));
        assert_eq!(mon.columns[1].active_row, 1);
    }

    #[test]
    fn splitting_an_unknown_window_is_a_no_op() {
        let mut mon = four_by_three();
        mon.move_window_to_new_group(999, true);
        assert_eq!(mon.columns[1].groups.len(), 3);
    }

    #[test]
    fn splitting_targets_the_windows_column_not_the_cursor() {
        let mut mon = four_by_three_with_pair();
        assert!(mon.focus_window(1));        // cursor parked on column 0
        mon.move_window_to_new_group(99, true);
        assert_eq!(mon.locate(99), Some((1, 2)));
        assert_eq!(mon.columns[0].groups.len(), 3, "the cursor's column is untouched");
        assert_eq!(mon.active_column, 1, "the cursor follows the split window");
    }

    // ---- remove_active_group ----

    #[test]
    fn removing_an_empty_group_prunes_the_row() {
        let mut mon = four_by_three();
        mon.columns[0].groups.push(Group::empty());
        mon.columns[0].active_row = 3;
        assert!(mon.remove_active_group());
        assert_eq!(mon.columns[0].groups.len(), 3);
        assert_eq!(mon.columns[0].active_row, 2, "the cursor clamps back into range");
    }

    #[test]
    fn removing_the_last_group_prunes_the_column() {
        let mut mon = monitor_with_visible(&[&[1], &[2], &[3]], 3);
        mon.columns.insert(1, Column::new(0));
        mon.columns[1].add_group(Group::empty());
        mon.active_column = 1;
        assert!(mon.remove_active_group());
        assert_eq!(mon.columns.len(), 3);
        assert_eq!(mon.locate(2), Some((1, 0)), "the columns behind it close up");
    }

    #[test]
    fn pruning_a_column_shrinks_the_visible_band() {
        // visible_columns must never exceed the number of columns, or
        // compute_layout emits slots that do not exist.
        let mut mon = monitor_with_visible(&[&[1], &[2]], 2);
        mon.columns.push(Column::new(0));
        mon.columns[2].add_group(Group::empty());
        mon.increment_visible_columns(1);
        assert_eq!(mon.visible_columns(), 3);
        mon.active_column = 2;
        assert!(mon.remove_active_group());
        assert_eq!(mon.columns.len(), 2);
        assert_eq!(mon.visible_columns(), 2);
        assert!(mon.active_column < mon.visible_columns());
    }

    #[test]
    fn removing_refuses_a_group_that_holds_windows() {
        // A keypress must not be able to delete windows out from under the user;
        // the window path handles those.
        let mut mon = four_by_three();
        assert!(!mon.remove_active_group());
        assert_eq!(mon.locate(1), Some((0, 0)));
    }

    #[test]
    fn removing_keeps_the_last_empty_group_of_the_last_column() {
        // The resting state of an empty monitor. Pruning it would leave the
        // cursor pointing at nothing and every active_* accessor indexing an
        // empty Vec.
        let mut mon = monitor_with_visible(&[&[1]], 1);
        mon.columns[0].groups.clear();
        mon.columns[0].add_group(Group::empty());
        assert!(!mon.remove_active_group());
        assert_eq!(mon.columns.len(), 1);
        assert_eq!(mon.columns[0].groups.len(), 1);
    }

    // ---- multi-monitor ----

    fn two_head_workspace() -> Workspace {
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 1);
        ws.ensure_monitor(1, 1);
        ws.set_active_monitor(0);
        ws.monitors[0].add_window(SplitDirection::Horizontal, 1, 0);
        ws.monitors[1].add_window(SplitDirection::Horizontal, 2, 0);
        ws
    }

    #[test]
    fn monitor_offset_wraps_in_both_directions() {
        let ws = two_head_workspace();
        assert_eq!(ws.monitor_id_by_offset(1), Some(1));
        assert_eq!(ws.monitor_id_by_offset(-1), Some(1), "two heads: next and previous coincide");
        assert_eq!(ws.monitor_id_by_offset(2), Some(0), "a full lap comes back home");
    }

    #[test]
    fn monitor_offset_is_none_on_a_single_head() {
        // The chord has to no-op rather than cycling the one monitor onto itself
        // and firing a pointless refocus + layout pass.
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 1);
        assert_eq!(ws.monitor_id_by_offset(1), None);
    }

    #[test]
    fn moving_a_window_across_heads_detaches_and_reseats_it() {
        let mut ws = two_head_workspace();
        assert!(ws.move_window_to_monitor(1, 1, SplitDirection::Horizontal));
        assert_eq!(ws.get_monitor_id_by_window_id(1), Some(1), "window followed to head 1");
        assert_eq!(ws.monitors[0].count_windows(), 0, "source head gives it up");
        assert_eq!(ws.monitors[1].count_windows(), 2);
        assert_eq!(ws.active_monitor_id(), 1, "the cursor follows the window");
        assert_eq!(ws.active_monitor().and_then(|m| m.active_window()), Some(1));
    }

    #[test]
    fn moving_a_window_to_the_head_it_is_already_on_is_a_noop() {
        let mut ws = two_head_workspace();
        assert!(!ws.move_window_to_monitor(1, 0, SplitDirection::Horizontal));
        assert_eq!(ws.monitors[0].count_windows(), 1);
        assert_eq!(ws.active_monitor_id(), 0);
    }

    #[test]
    fn moving_an_unknown_window_changes_nothing() {
        let mut ws = two_head_workspace();
        assert!(!ws.move_window_to_monitor(999, 1, SplitDirection::Horizontal));
        assert_eq!(ws.active_monitor_id(), 0, "a refused move must not drag the cursor");
        assert_eq!(ws.monitors[1].count_windows(), 1);
    }

    #[test]
    fn moving_into_an_empty_head_seeds_its_group() {
        // active_window() is None over there, so add_window falls through to
        // seeding the group rather than splitting a leaf that is not present.
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 1);
        ws.ensure_monitor(1, 1);
        ws.set_active_monitor(0);
        ws.monitors[0].add_window(SplitDirection::Horizontal, 1, 0);
        assert!(ws.move_window_to_monitor(1, 1, SplitDirection::Horizontal));
        assert_eq!(ws.monitors[1].active_window(), Some(1));
        assert_eq!(ws.monitors[0].count_windows(), 0);
    }

    // ---- migrate_monitor_windows ----

    fn column_ids(mon: &Monitor, col: usize) -> Vec<Vec<u32>> {
        mon.columns[col].groups.iter().map(|g| g.window_ids()).collect()
    }

    #[test]
    fn migrated_windows_stack_as_new_rows_in_the_active_column_in_source_order() {
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 2);
        ws.ensure_monitor(1, 2);
        ws.set_active_monitor(1);
        ws.monitors[0].add_window(SplitDirection::Horizontal, 1, 0);
        // Source: column 0 holds 10 then 11 (two rows), column 1 holds 12.
        ws.monitors[1] = monitor_from(&[&[10, 11], &[12]], &[0, 0]);
        ws.monitors[1].id = 1;

        let moved = ws.migrate_monitor_windows(1, 0, None);

        assert_eq!(moved, vec![10, 11, 12]);
        assert_eq!(column_ids(&ws.monitors[0], 0), vec![vec![1], vec![10], vec![11], vec![12]]);
        assert_eq!(ws.monitors[1].count_windows(), 0);
        assert_eq!(ws.monitors[0].count_windows(), 4);
    }

    #[test]
    fn migration_targets_the_destinations_active_column() {
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 2);
        ws.ensure_monitor(1, 1);
        ws.monitors[0].active_column = 1;
        ws.monitors[1].add_window(SplitDirection::Horizontal, 5, 0);

        ws.migrate_monitor_windows(1, 0, None);

        assert_eq!(column_ids(&ws.monitors[0], 1), vec![vec![5]], "filled the empty active group in place");
        assert_eq!(ws.monitors[0].active_column(), 1);
        assert!(ws.monitors[0].columns[0].groups.iter().all(|g| g.layout.is_none()));
    }

    #[test]
    fn migration_keeps_the_cursor_on_a_migrated_focused_window() {
        let mut ws = two_head_workspace();
        ws.monitors[1].grow_active_column();
        ws.monitors[1].add_window(SplitDirection::Horizontal, 3, 0);
        ws.migrate_monitor_windows(1, 0, Some(2));
        assert_eq!(ws.monitors[0].active_window(), Some(2));
    }

    #[test]
    fn migrating_an_empty_monitor_changes_nothing() {
        let mut ws = Workspace::new();
        ws.ensure_monitor(0, 1);
        ws.ensure_monitor(1, 1);
        ws.monitors[0].add_window(SplitDirection::Horizontal, 1, 0);
        assert!(ws.migrate_monitor_windows(1, 0, None).is_empty());
        assert_eq!(column_ids(&ws.monitors[0], 0), vec![vec![1]]);
    }

    #[test]
    fn migrating_a_monitor_onto_itself_is_a_noop() {
        let mut ws = two_head_workspace();
        assert!(ws.migrate_monitor_windows(0, 0, None).is_empty());
        assert_eq!(ws.monitors[0].count_windows(), 1);
    }

    #[test]
    fn migrating_to_an_unknown_monitor_leaves_the_source_alone() {
        let mut ws = two_head_workspace();
        assert!(ws.migrate_monitor_windows(1, 9, None).is_empty());
        assert_eq!(ws.monitors[1].count_windows(), 1);
    }

    // ---- centered band ----

    fn numbered(n: usize, visible: usize) -> Monitor {
        let cols: Vec<Vec<u32>> = (0..n).map(|i| vec![i as u32 + 1]).collect();
        let refs: Vec<&[u32]> = cols.iter().map(|c| c.as_slice()).collect();
        let mut mon = monitor_with_visible(&refs, visible);
        mon.active_column = mon.band().start;
        mon
    }

    fn in_band(mon: &Monitor) -> bool {
        mon.band().contains(&mon.active_column)
    }

    #[test]
    fn band_is_centered_with_the_extra_column_on_the_right() {
        for (n, v, expect) in [(5, 3, 1..4), (4, 3, 0..3), (6, 3, 1..4), (3, 3, 0..3), (7, 1, 3..4), (7, 2, 2..4)] {
            assert_eq!(numbered(n, v).band(), expect, "{n} columns, {v} visible");
        }
    }

    #[test]
    fn band_is_defensive_when_visible_exceeds_the_column_count() {
        assert_eq!(numbered(2, 5).band(), 0..2);
        assert_eq!(numbered(0, 3).band(), 0..0);
    }

    #[test]
    fn compute_layout_draws_exactly_the_band_in_slot_order() {
        let mon = numbered(5, 3);
        let layout = mon.compute_layout(rect(0, 0, 900, 600), 0, 0);
        let ids: Vec<u32> = layout.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec![2, 3, 4]);
        let xs: Vec<u32> = layout.iter().map(|(_, r)| r.x).collect();
        assert_eq!(xs, vec![0, 300, 600], "leftmost slot is band.start");
    }

    #[test]
    fn edge_insets_follow_slots_not_column_indices() {
        let mon = numbered(5, 3);
        let layout = mon.compute_layout(rect(0, 0, 900, 600), 20, 0);
        assert_eq!(layout[0].1.x, 20, "first slot takes the outer gap");
        assert_eq!(layout[2].1.x + layout[2].1.width, 900 - 20, "last slot takes the outer gap");
    }

    #[test]
    fn cursor_stays_in_band_after_growing_and_pruning_columns() {
        let mut mon = numbered(5, 3);
        mon.active_column = 3;
        mon.grow_columns(0);
        assert!(in_band(&mon));
        mon.grow_columns(0);
        assert!(in_band(&mon));
        // Prune the empty seeded columns by parking the cursor on them.
        while mon.columns.len() > 5 {
            mon.active_column = mon.columns.iter().position(|c| c.groups[0].layout.is_none()).unwrap();
            mon.columns[mon.active_column].active_row = 0;
            assert!(mon.remove_active_group());
            assert!(in_band(&mon));
        }
    }

    #[test]
    fn cursor_stays_in_band_across_increment_and_decrement() {
        let mut mon = numbered(7, 5);
        for change in [-1, -1, -1, 1, 1, 2, -3] {
            mon.increment_visible_columns(change);
            assert!(in_band(&mon), "after {change}: cursor {} band {:?}", mon.active_column, mon.band());
        }
    }

    #[test]
    fn moving_a_window_to_a_new_column_lands_it_in_the_band_under_the_cursor() {
        for to_left in [true, false] {
            for cursor in 1..4 {
                let mut mon = numbered(5, 3);
                mon.active_column = cursor;
                let id = mon.columns[cursor].groups[0].window_ids()[0];
                mon.columns[cursor].groups[0].add_window(SplitDirection::Horizontal, 99, id);
                mon.move_window_to_new_column(99, to_left);
                assert!(in_band(&mon));
                assert_eq!(mon.active_window(), Some(99));
                assert_eq!(mon.visible_columns(), 4);
            }
        }
    }

    #[test]
    fn move_active_column_wraps_within_a_centered_band() {
        let mut mon = numbered(5, 3);
        mon.active_column = 3;
        mon.move_active_column(1);
        assert_eq!(mon.active_column, 1, "wraps past the right edge to band.start");
        mon.move_active_column(-1);
        assert_eq!(mon.active_column, 3, "wraps past the left edge to band.end - 1");
        mon.move_active_column(1);
        mon.move_active_column(1);
        assert_eq!(mon.active_column, 2);
    }

    #[test]
    fn horizontal_swap_is_refused_at_both_band_edges() {
        let mut mon = numbered(5, 3);
        mon.active_column = 1;
        assert!(!mon.swap_active_group(Direction::Left), "column 0 is offscreen");
        assert_eq!(mon.locate(1), Some((0, 0)));
        mon.active_column = 3;
        assert!(!mon.swap_active_group(Direction::Right), "column 4 is offscreen");
        assert_eq!(mon.locate(5), Some((4, 0)));
        mon.active_column = 2;
        assert!(mon.swap_active_group(Direction::Left));
        assert_eq!(mon.locate(3), Some((1, 0)));
    }

    #[test]
    fn reveal_of_a_column_left_of_the_band_rotates_it_to_the_left_edge() {
        let mut mon = numbered(5, 3);
        assert_eq!(mon.reveal_slot(0, 0, Some(Direction::Left)), Some((RevealKind::Rotated { right: true }, 1, 0)));
        assert_eq!(mon.locate(1), Some((1, 0)));
        assert!(laid_out_ids(&mon).contains(&1));
    }

    #[test]
    fn reveal_of_a_column_right_of_the_band_rotates_it_to_the_right_edge() {
        let mut mon = numbered(5, 3);
        assert_eq!(mon.reveal_slot(4, 0, Some(Direction::Right)), Some((RevealKind::Rotated { right: false }, 3, 0)));
        assert_eq!(mon.locate(5), Some((3, 0)));
        assert!(laid_out_ids(&mon).contains(&5));
    }

    #[test]
    fn reveal_of_a_column_inside_the_band_is_already_visible() {
        let mut mon = numbered(5, 3);
        assert_eq!(mon.reveal_slot(1, 0, None), Some((RevealKind::AlreadyVisible, 1, 0)));
    }

    #[test]
    fn a_far_reveal_swaps_into_the_band_from_either_side() {
        let mut mon = numbered(7, 3);
        let (kind, dest, _) = mon.reveal_slot(0, 0, None).unwrap();
        assert_eq!(kind, RevealKind::Swapped);
        assert!(mon.band().contains(&dest));
        let mut mon = numbered(7, 3);
        let (kind, dest, _) = mon.reveal_slot(6, 0, None).unwrap();
        assert_eq!(kind, RevealKind::Swapped);
        assert!(mon.band().contains(&dest));
    }

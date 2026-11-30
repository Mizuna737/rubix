use super::*;

fn set(ids: &[u32]) -> HashSet<u32> {
    ids.iter().copied().collect()
}

#[test]
fn walk_steps_in_order_and_stops_at_both_ends() {
    let order = [4, 7, 9];
    assert_eq!(stack_step(&order, 4, true), Some(7));
    assert_eq!(stack_step(&order, 7, true), Some(9));
    assert_eq!(stack_step(&order, 9, true), None);
    assert_eq!(stack_step(&order, 9, false), Some(7));
    assert_eq!(stack_step(&order, 4, false), None);
}

#[test]
fn walk_from_a_window_outside_the_stack_is_not_applicable() {
    assert_eq!(stack_step(&[1, 2], 5, true), None);
    assert_eq!(stack_step(&[], 1, false), None);
}

#[test]
fn a_one_window_stack_has_nowhere_to_step() {
    assert_eq!(stack_step(&[3], 3, true), None);
    assert_eq!(stack_step(&[3], 3, false), None);
}

#[derive(Debug, PartialEq)]
enum A {
    StackNext,
    Right,
    Spawn,
}

#[test]
fn chain_runs_the_first_action_that_applies() {
    let chain = [A::StackNext, A::Right];
    assert_eq!(first_applicable(&chain, |_| true), Some(&A::StackNext));
    assert_eq!(first_applicable(&chain, |a| *a != A::StackNext), Some(&A::Right));
}

#[test]
fn chain_with_nothing_applicable_runs_nothing() {
    let chain = [A::StackNext, A::Spawn];
    assert_eq!(first_applicable(&chain, |_| false), None);
    assert_eq!(first_applicable::<A>(&[], |_| true), None);
}

#[test]
fn maximize_survives_inside_the_group_and_releases_on_leaving() {
    let group = [1, 2, 3];
    assert!(maximize_survives(&group, Some(1)));
    assert!(maximize_survives(&group, Some(3)));
    assert!(!maximize_survives(&group, Some(9)));
    assert!(!maximize_survives(&group, None));
}

#[test]
fn top_is_the_most_recently_focused_member() {
    let order = [1, 2, 3];
    assert_eq!(stack_top(&order, [9, 3, 1].into_iter()), Some(3));
}

#[test]
fn closing_the_top_hands_it_to_the_next_most_recent_member() {
    let order = [1, 2, 3];
    // History most recent first; the closed top (3) has been removed from it.
    assert_eq!(stack_top(&order, [9, 1, 2].into_iter()), Some(1));
}

#[test]
fn top_without_any_focus_history_is_the_first_in_walk_order() {
    assert_eq!(stack_top(&[5, 6], [9].into_iter()), Some(5));
    assert_eq!(stack_top(&[], [9].into_iter()), None);
}

#[test]
fn stacked_set_follows_its_group_through_joins_and_leaves() {
    let sets = [set(&[1, 2])];
    // Window 3 joined, 2 left.
    let groups = vec![vec![1, 3], vec![2, 8]];
    assert_eq!(reconcile_stack_sets(&sets, &groups), vec![set(&[1, 3])]);
}

#[test]
fn stacked_set_with_no_surviving_member_disappears() {
    assert!(reconcile_stack_sets(&[set(&[1, 2])], &[vec![5, 6]]).is_empty());
}

#[test]
fn two_sets_on_one_group_merge_and_ties_go_to_the_earlier_group() {
    let groups = vec![vec![1, 2], vec![3, 4]];
    assert_eq!(reconcile_stack_sets(&[set(&[1]), set(&[2])], &groups), vec![set(&[1, 2])]);
    assert_eq!(reconcile_stack_sets(&[set(&[1, 3])], &groups), vec![set(&[1, 2])]);
}

#[test]
fn only_the_top_member_stays_visible() {
    assert_eq!(hidden_members(&[4, 7, 9], 7).collect::<Vec<_>>(), vec![4, 9]);
    assert_eq!(hidden_members(&[3], 3).count(), 0);
}

#[test]
fn wrapping_step_walks_around_the_stack() {
    let order = [4, 7, 9];
    assert_eq!(stack_step_wrapping(&order, 4, true), Some(7));
    assert_eq!(stack_step_wrapping(&order, 9, true), Some(4), "wraps forward");
    assert_eq!(stack_step_wrapping(&order, 4, false), Some(9), "wraps backward");
    assert_eq!(stack_step_wrapping(&order, 7, false), Some(4));
}

#[test]
fn wrapping_step_is_not_applicable_without_somewhere_else_to_go() {
    assert_eq!(stack_step_wrapping(&[4], 4, true), None, "a one-window stack stays put");
    assert_eq!(stack_step_wrapping(&[4, 7], 5, true), None, "not in the stack");
    assert_eq!(stack_step_wrapping(&[], 4, false), None);
}

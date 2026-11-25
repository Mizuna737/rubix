use super::*;

fn node(id: i32, props: Props, children: Vec<Node>) -> Node {
    Node { id, props, children }
}

fn labeled(label: &str) -> Props {
    Props { label: Some(label.to_owned()), ..Props::default() }
}

fn items(nodes: &[Node]) -> Vec<MenuItem> {
    convert(nodes, &|_| None)
}

#[test]
fn mnemonic_markers_are_stripped() {
    assert_eq!(strip_mnemonic("_File"), "File");
    assert_eq!(strip_mnemonic("Save _As"), "Save As");
    assert_eq!(strip_mnemonic("snake__case"), "snake_case");
    assert_eq!(strip_mnemonic("trailing_"), "trailing");
    assert_eq!(strip_mnemonic("plain"), "plain");
}

#[test]
fn invisible_items_are_dropped_and_defaults_apply() {
    let hidden = Props { visible: Some(false), ..labeled("Hidden") };
    let off = Props { enabled: Some(false), ..labeled("_Off") };
    let out = items(&[node(1, hidden, vec![]), node(2, off, vec![]), node(3, labeled("On"), vec![])]);
    assert_eq!(out.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(out[0].label, "Off");
    assert!(!out[0].enabled);
    assert!(out[1].enabled);
}

#[test]
fn separators_keep_their_id_and_are_not_selectable() {
    let sep = Props { kind: Some("separator".into()), ..Props::default() };
    let out = items(&[node(4, sep, vec![])]);
    assert_eq!(out[0].kind, MenuItemKind::Separator);
    assert_eq!(out[0].id, 4);
    assert!(!out[0].enabled);
}

#[test]
fn toggle_types_map_to_check_and_radio() {
    let check = Props { toggle_type: Some("checkmark".into()), toggle_state: Some(1), ..labeled("c") };
    let unchecked = Props { toggle_type: Some("checkmark".into()), toggle_state: Some(0), ..labeled("u") };
    let indeterminate = Props { toggle_type: Some("checkmark".into()), toggle_state: Some(-1), ..labeled("i") };
    let radio = Props { toggle_type: Some("radio".into()), toggle_state: Some(1), ..labeled("r") };
    let out = items(&[node(1, check, vec![]), node(2, unchecked, vec![]), node(3, indeterminate, vec![]), node(4, radio, vec![])]);
    assert_eq!(out[0].kind, MenuItemKind::Check { checked: true });
    assert_eq!(out[1].kind, MenuItemKind::Check { checked: false });
    assert_eq!(out[2].kind, MenuItemKind::Check { checked: false });
    assert_eq!(out[3].kind, MenuItemKind::Radio { checked: true });
}

#[test]
fn submenus_nest_and_drop_invisible_children() {
    let parent = Props { children_display: Some("submenu".into()), ..labeled("_More") };
    let hidden = Props { visible: Some(false), ..labeled("x") };
    let tree = node(
        10,
        parent,
        vec![node(11, labeled("A"), vec![]), node(12, hidden, vec![]), node(13, Props { children_display: Some("submenu".into()), ..labeled("B") }, vec![node(14, labeled("deep"), vec![])])],
    );
    let out = items(&[tree]);
    assert_eq!(out[0].label, "More");
    let kids = &out[0].children;
    assert_eq!(kids.iter().map(|i| i.id).collect::<Vec<_>>(), vec![11, 13]);
    assert_eq!(kids[1].children[0].label, "deep");
}

#[test]
fn nesting_is_capped() {
    let mut tree = node(0, labeled("leaf"), vec![]);
    for id in 1..=(MAX_NEST as i32 + 4) {
        tree = node(id, labeled("n"), vec![tree]);
    }
    let out = items(&[tree]);
    let mut depth = 0;
    let mut level = &out;
    while let Some(first) = level.first() {
        depth += 1;
        level = &first.children;
    }
    assert_eq!(depth, MAX_NEST);
}

#[test]
fn icons_come_from_the_resolver() {
    let named = Props { icon_name: Some("edit-copy".into()), ..labeled("Copy") };
    let out = convert(&[node(1, named, vec![]), node(2, labeled("Plain"), vec![])], &|p| p.icon_name.as_ref().map(|_| IconRef(7)));
    assert_eq!(out[0].icon, Some(IconRef(7)));
    assert_eq!(out[1].icon, None);
}

/// Reads real menus from the live session bus: `RUBIX_LIVE_MENUS="svc|path;svc|path" cargo test live_menus -- --ignored --nocapture`.
#[test]
#[ignore]
fn live_menus() {
    let targets = std::env::var("RUBIX_LIVE_MENUS").unwrap_or_default();
    async_io::block_on(async {
        let conn = Connection::session().await.unwrap();
        for target in targets.split(';').filter(|t| !t.is_empty()) {
            let Some((service, path)) = target.split_once('|') else { continue };
            let _ = about_to_show(&conn, service, path, 0).await;
            let node = get_layout(&conn, service, path, 0).await;
            println!("{target}: layout {}", if node.is_some() { "ok" } else { "NONE" });
            let Some(node) = node else { continue };
            let out = std::panic::catch_unwind(|| convert(&node.children, &|p| crate::bar_tray::menu_icon(p.icon_name.as_deref(), p.icon_data.as_deref())));
            match out {
                Ok(items) => {
                    let ui = std::panic::catch_unwind(|| {
                        use crate::bar_popup::{layout_menu, menu_scene, MenuStack, NavKey, PopupColors};
                        let measure = |t: &str| (t.chars().count() as f32 * 7.0, 16.0);
                        let colors = PopupColors { surface: [0.0; 4], border: [0.0; 4], text: [1.0; 4], muted: [1.0; 4], accent: [1.0; 4], font: crate::bar_scene::FontStyle { family: None, size: 14.0 } };
                        let mut stack = MenuStack::new(items.clone());
                        for side in crate::bar_geometry::EdgeSide::ALL {
                            let layout = layout_menu(&stack, crate::bar_scene::LocalRect::new(100.0, 0.0, 24.0, 32.0), side, (1920.0, 1080.0), &measure);
                            let _ = menu_scene(&layout, &stack, &colors, &measure);
                        }
                        for key in [NavKey::Down, NavKey::Down, NavKey::Right, NavKey::Up, NavKey::Left, NavKey::Enter, NavKey::Escape] {
                            let _ = stack.key(key);
                        }
                        stack.pointer(Some((0, Some(1))), std::time::Instant::now());
                        stack.replace_children(0, items.clone());
                        stack.replace_children(0, Vec::new());
                    });
                    println!("{target}: ui {}", if ui.is_ok() { "ok" } else { "PANIC" });
                    println!("{target}: {} items {:?}", items.len(), items.iter().map(|i| (&i.label, i.children.len(), i.icon.is_some())).collect::<Vec<_>>());
                }
                Err(_) => println!("{target}: PANIC in convert"),
            }
        }
    });
}

#[test]
fn a_panicking_conversion_yields_no_menu() {
    let nodes = [node(1, labeled("x"), vec![])];
    assert!(convert_guarded(&nodes, &|_| panic!("icon resolver blew up")).is_none());
    assert_eq!(convert_guarded(&nodes, &|_| None).map(|i| i.len()), Some(1));
}

use super::*;

const CONFIG: &str = r#"
[modifiers]
"f17" = "M5"

[keybinds]
"Super+Return" = { Spawn = "kitty" }
"f13:Tap" = "ToggleMap"
"M5+x:Tap" = "StackNext"

[keybinds.device."1532:0244"]
"1:Tap" = { Spawn = "notify-send one" }
"Shift+1:LongTap" = ["StackNext", { Spawn = "x" }]
"F13:Tap" = "NoOp"
"f13:Tap" = "ToggleStack"
"1:Press@30" = "NoOp"

[keybinds.device."name:other"]
"1:Tap" = "NoOp"

[layer.game.keybinds]
"1:Tap" = { action = "ToggleMap", description = "map" }

[layer.game.keybinds.device."1532:0244"]
"1:DoubleTap" = "NoOp"

[typing]
tapping_term_ms = 160

[typing.device."1532:0244"]
"1" = { hold = "Shift" }
"a" = { hold = "Alt", tapping_term_ms = 200 }

[typing.device."name:other"]
"1" = { long = "f1" }

[remap.device."1532:0244"]
leftshift = "f13"

[layer.game.remap.device."1532:0244"]
"2" = "1"

[modifiers.device."1532:0244"]
"f13" = { name = "M7", also = "Super" }
"#;

fn raw() -> toml::Table {
    toml::from_str(CONFIG).unwrap()
}

fn prov() -> Provenance {
    let mut p = Provenance::new();
    for (key, file) in [
        ("keybinds", "input.toml"),
        ("keybinds.device.1532:0244", "tartarus.toml"),
        ("keybinds.device.1532:0244.1:Tap", "tartarus.toml"),
        ("keybinds.device.1532:0244.Shift+1:LongTap", "tartarus.toml"),
        ("keybinds.device.1532:0244.f13:Tap", "tartarus.toml"),
        ("layer.game.keybinds.1:Tap", "game.toml"),
        ("typing.device.1532:0244", "typing.toml"),
        ("typing.device.1532:0244.1", "typing.toml"),
        ("typing.device.1532:0244.a", "typing.toml"),
        ("remap.device.1532:0244", "dev.toml"),
        ("remap.device.1532:0244.leftshift", "dev.toml"),
        ("layer.game.remap.device.1532:0244.2", "game.toml"),
        ("modifiers.device.1532:0244", "dev.toml"),
        ("modifiers.device.1532:0244.f13", "dev.toml"),
        ("keybinds.f13:Tap", "input.toml"),
    ] {
        p.insert(key.into(), PathBuf::from(file));
    }
    p
}

fn tartarus(sel: &str) -> bool {
    sel == "1532:0244"
}

fn query(names: &[&str], vmod: Option<&str>) -> KeyQuery {
    KeyQuery { names: names.iter().map(|s| s.to_string()).collect(), vmod: vmod.map(str::to_owned) }
}

fn game(passthrough: bool) -> Vec<LayerRef> {
    vec![LayerRef { name: "game".into(), passthrough }]
}

#[test]
fn chain_is_layers_then_device_then_global_and_skips_other_devices() {
    let chain = scope_chain(&raw(), &game(false), &tartarus);
    let labels: Vec<_> = chain.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["layer game, device 1532:0244", "layer game", "device 1532:0244", "global"]);
}

#[test]
fn a_passthrough_layer_ends_the_chain() {
    let chain = scope_chain(&raw(), &game(true), &tartarus);
    assert_eq!(chain.last().map(|s| s.label.as_str()), Some("layer game"));
    assert_eq!(chain.len(), 2);
}

#[test]
fn rows_carry_scope_file_and_shadowing() {
    let raw = raw();
    let chain = scope_chain(&raw, &game(false), &tartarus);
    let rows = collect_rows(&raw, &prov(), &chain, &query(&["1"], None));
    let tap: Vec<_> = rows.iter().filter(|r| r.group == Group::Tap).collect();
    assert_eq!(tap.len(), 2);
    assert_eq!(tap[0].scope, "layer game");
    assert_eq!(tap[0].summary, "map");
    assert_eq!(tap[0].source.as_ref().unwrap().file, PathBuf::from("game.toml"));
    assert!(!tap[0].shadowed);
    assert_eq!(tap[1].scope, "device 1532:0244");
    assert!(tap[1].shadowed);
    assert!(rows.iter().any(|r| r.group == Group::DoubleTap && r.scope.contains("device")));
    assert!(rows.iter().any(|r| r.group == Group::Analog && r.trigger == "1:Press@30"));
    let long = rows.iter().find(|r| r.group == Group::LongTap).unwrap();
    assert_eq!(long.chord, "Shift+1");
    assert_eq!(long.summary, "StackNext / Spawn x");
    assert!(rows.iter().all(|r| r.group != Group::Typing), "typing rows come from collect_entry_rows");
}

#[test]
fn spellings_of_one_trigger_collide_and_the_hold_key_finds_its_chords() {
    let raw = raw();
    let chain = scope_chain(&raw, &[], &tartarus);
    let rows = collect_rows(&raw, &prov(), &chain, &query(&["f13"], Some("M5")));
    let f13: Vec<_> = rows.iter().filter(|r| r.group == Group::Tap).collect();
    assert_eq!(f13.len(), 3);
    assert!(f13.iter().filter(|r| r.shadowed).count() == 2);
    let hold = rows.iter().find(|r| r.group == Group::Hold).unwrap();
    assert_eq!(hold.trigger, "M5+x:Tap");
    assert!(!hold.editable);
}

#[test]
fn device_table_is_found_with_its_file() {
    let (table, file) = device_table(&raw(), &prov(), &tartarus).unwrap();
    assert_eq!(table, ["keybinds", "device", "1532:0244"]);
    assert_eq!(file, PathBuf::from("tartarus.toml"));
    assert!(device_table(&raw(), &prov(), &|_| false).is_none());
    assert_eq!(global_table(&prov()).unwrap().1, PathBuf::from("input.toml"));
}

#[test]
fn standard_slots_fill_only_the_gaps() {
    let raw = raw();
    let chain = scope_chain(&raw, &[], &tartarus);
    let rows = collect_rows(&raw, &prov(), &chain, &query(&["1"], None));
    let rows = with_standard_slots(rows, standard_triggers(None, "1"));
    let tap = rows.iter().filter(|r| r.group == Group::Tap).count();
    let long = rows.iter().filter(|r| r.group == Group::LongTap && r.source.is_none()).count();
    let double = rows.iter().filter(|r| r.group == Group::DoubleTap).count();
    assert_eq!((tap, long, double), (1, 1, 1));
    let unbound = rows.iter().find(|r| r.source.is_none() && r.group == Group::DoubleTap).unwrap();
    assert_eq!(unbound.trigger, "1:DoubleTap");
}

#[test]
fn button_slots_use_pointer_names() {
    assert_eq!(standard_triggers(Some(0x113), "btn_side"), [("SideClick".to_owned(), Group::Pointer), ("SideDrag".to_owned(), Group::Pointer)]);
    assert_eq!(standard_triggers(Some(0x115), "btn_forward"), [("btn_forward".to_owned(), Group::Pointer)]);
    assert!(button_names(0x113, "btn_side").contains(&"side".to_owned()));
}

#[test]
fn values_read_naturally_and_descriptions_survive_edits() {
    let v: toml::Value = toml::from_str("a = { Spawn = \"x y\" }").map(|t: toml::Table| t["a"].clone()).unwrap();
    assert_eq!(describe_value(&v), "Spawn x y");
    let described: toml::Value = toml::from_str("a = { action = \"NoOp\", description = \"quiet\" }").map(|t: toml::Table| t["a"].clone()).unwrap();
    let merged = keep_description(Some(&described), toml::Value::String("ToggleMap".into()));
    assert_eq!(merged["action"].as_str(), Some("ToggleMap"));
    assert_eq!(merged["description"].as_str(), Some("quiet"));
    assert_eq!(keep_description(None, toml::Value::String("A".into())), toml::Value::String("A".into()));
}

#[test]
fn trigger_identity_ignores_alias_order_and_case() {
    let a = parse_trigger("Ctrl+Shift+F13:Tap").unwrap();
    let b = parse_trigger("shift+control+f13:Tap").unwrap();
    assert_eq!(a.identity(), b.identity());
    assert_eq!(a.chord_label(), "Control+Shift+F13");
    assert_ne!(a.identity(), parse_trigger("Ctrl+Shift+F13:LongTap").unwrap().identity());
    assert!(parse_trigger("").is_none());
}

const LEFTSHIFT: u16 = 42;
const F13: u16 = 183;
const KEY_1: u16 = 2;
const KEY_A: u16 = 30;

fn sel<'a>(physical: u16, code: u16, name: &'a str) -> KeySel<'a> {
    KeySel { physical, code, key_name: name, sym_name: None, button: false, axis: false }
}

#[test]
fn remap_then_role_then_typing_then_bindings_for_a_remapped_key() {
    let rows = build_rows(&raw(), &prov(), &[], &tartarus, &sel(LEFTSHIFT, F13, "f13"));
    let groups: Vec<_> = rows.iter().map(|r| r.group).collect();
    let first_binding = groups.iter().position(|g| *g >= Group::Tap).unwrap();
    assert_eq!(&groups[..first_binding], [Group::Remap, Group::Role, Group::Typing], "remap, role, typing slot, then bindings");
    let remap = &rows[0];
    assert_eq!((remap.summary.as_str(), remap.scope.as_str()), ("\u{2192} f13", "device 1532:0244"));
    assert_eq!(remap.source.as_ref().unwrap().file, PathBuf::from("dev.toml"));
    assert_eq!(rows[1].summary, "M7, also holds Super");
    assert!(rows[2].source.is_none() && rows[2].editable, "f13 has no typing key: an empty slot");
    assert!(rows.iter().any(|r| r.group == Group::Tap && r.summary == "ToggleStack"), "the bindings are those of f13, the remapped key");
    assert!(rows.iter().all(|r| r.group != Group::Tap || r.chord.eq_ignore_ascii_case("f13")));
}

#[test]
fn typing_rows_show_effective_timings_and_mark_key_overrides() {
    let rows = build_rows(&raw(), &prov(), &[], &tartarus, &sel(KEY_A, KEY_A, "a"));
    let typing = rows.iter().find(|r| r.group == Group::Typing).unwrap();
    assert_eq!(typing.summary, "hold = Alt  term 200ms (key), streak 100ms, dwell 0ms");
    let rows = build_rows(&raw(), &prov(), &[], &tartarus, &sel(KEY_1, KEY_1, "1"));
    let typing = rows.iter().find(|r| r.group == Group::Typing).unwrap();
    assert_eq!(typing.summary, "hold = Shift  term 160ms, streak 100ms, dwell 0ms", "[typing] defaults apply");
    assert_eq!(typing.source.as_ref().unwrap().table, ["typing", "device", "1532:0244"]);
}

#[test]
fn a_layer_remap_comes_first_and_a_passthrough_layer_turns_typing_off_but_not_remaps() {
    let rows = build_rows(&raw(), &prov(), &game(true), &tartarus, &sel(KEY_1, KEY_1, "1"));
    let typing: Vec<_> = rows.iter().filter(|r| r.group == Group::Typing).collect();
    assert_eq!(typing.len(), 1);
    assert!(typing[0].summary.starts_with("off in layer game (would be hold = Shift"), "{}", typing[0].summary);
    assert!(!typing[0].editable);
    let rows = build_rows(&raw(), &prov(), &game(true), &tartarus, &sel(3, 3, "2"));
    let remap = rows.iter().find(|r| r.group == Group::Remap && r.source.is_some()).unwrap();
    assert_eq!((remap.scope.as_str(), remap.summary.as_str()), ("layer game, device 1532:0244", "\u{2192} 1"));
}

#[test]
fn new_entries_go_to_the_devices_table_in_the_file_that_holds_it() {
    let (table, file) = entry_table(&raw(), &prov(), &tartarus, Group::Remap).unwrap();
    assert_eq!((table.join("."), file), ("remap.device.1532:0244".to_owned(), PathBuf::from("dev.toml")));
    let (table, file) = entry_table(&raw(), &prov(), &tartarus, Group::Typing).unwrap();
    assert_eq!((table.join("."), file), ("typing.device.1532:0244".to_owned(), PathBuf::from("typing.toml")));
    let (table, _) = entry_table(&raw(), &prov(), &tartarus, Group::Role).unwrap();
    assert_eq!(table.join("."), "modifiers.device.1532:0244");
    assert!(entry_table(&raw(), &prov(), &|_| false, Group::Remap).is_none());
}

/// With RUBIX_TEST_CONFIG_DIR set, reads that real directory and prints what the learn
/// overlay would list for a Tartarus key, a keyboard key and the mouse; skipped otherwise.
#[test]
fn real_config_rows_read_back_with_their_files() {
    let Ok(dir) = std::env::var("RUBIX_TEST_CONFIG_DIR") else { return };
    let dir = PathBuf::from(dir);
    let files = crate::config::config_loader_files_for_tests(&dir);
    let (table, prov) = files.expect("merges");
    let chain = scope_chain(&table, &[], &|sel| sel == "1532:0244");
    let rows = collect_rows(&table, &prov, &chain, &query(&["1"], None));
    let rows = with_standard_slots(rows, standard_triggers(None, "1"));
    for row in &rows {
        println!("{:?} {} [{}] {} -> {}", row.group, row.trigger, row.scope, row.source.as_ref().map_or(String::new(), |s| s.file.display().to_string()), row.summary);
    }
    assert!(rows.iter().any(|r| r.group == Group::Tap && r.source.as_ref().is_some_and(|s| s.file.ends_with("tartarusDevice.toml"))), "T1 tap should come from tartarusDevice.toml");
    let (table_path, file) = device_table(&table, &prov, &|sel| sel == "1532:0244").expect("tartarus has a table");
    println!("new tartarus bindings go to {table_path:?} in {}", file.display());

    use crate::evdev_keys::key_code;
    let show = |label: &str, device: &str, key: &str, layers: &[LayerRef]| {
        let applies = |sel: &str| sel == device;
        let physical = key_code(key).expect("key");
        let chain = scope_chain_full(&table, layers, &applies);
        let remapped = collect_entry_rows(&table, &prov, &chain, physical, physical).into_iter().find(|r| r.group == Group::Remap && !r.shadowed && r.source.is_some());
        let target = remapped.as_ref().and_then(|r| r.current.as_ref()).and_then(toml::Value::as_str).and_then(key_code).unwrap_or(physical);
        let name = crate::evdev_keys::key_name(target).unwrap_or("?");
        println!("== {label}: {device} key {key} -> {name}");
        for row in build_rows(&table, &prov, layers, &applies, &sel(physical, target, name)) {
            let file = row.source.as_ref().map_or(String::new(), |s| s.file.display().to_string());
            println!("  {:<9} {:<28} [{}] {file}", row.group.label(), if row.summary.is_empty() { "(unset)" } else { &row.summary }, row.scope);
        }
    };
    show("keyboard", "3554:fa09", "1", &[]);
    show("keyboard", "3554:fa09", "a", &[]);
    show("keyboard", "3554:fa09", "capslock", &[]);
    show("tartarus", "1532:0244", "leftshift", &[]);
    show("tartarus, game layer", "1532:0244", "leftshift", &game(true));
    show("keyboard, game layer", "3554:fa09", "a", &game(true));
}

#[test]
fn depth_suffixes_group_with_their_plain_gesture_and_axis_keys_offer_a_new_slot() {
    assert_eq!(parse_trigger("1:Tap@40").unwrap().suffix.as_deref(), Some("Tap@40"));
    assert!(parse_trigger("1:Tap@0").unwrap().suffix.is_none());
    assert_eq!(depth_slot("LongTap@60", "1"), Some(("1:LongTap@60".to_owned(), Group::LongTap)));
    assert_eq!(depth_slot("Press@30", "1"), Some(("1:Press@30".to_owned(), Group::Analog)));
    assert!(depth_slot("Tap", "1").is_none() && depth_slot("Hold@5", "1") == Some(("1:Hold@5".to_owned(), Group::Analog)) && depth_slot("Tap@101", "1").is_none());
    let mut with_axis = sel(KEY_1, KEY_1, "1");
    with_axis.axis = true;
    let rows = build_rows(&raw(), &prov(), &[], &tartarus, &with_axis);
    assert!(rows.iter().any(|r| r.group == Group::Analog && r.trigger.is_empty()));
    let rows = build_rows(&raw(), &prov(), &[], &tartarus, &sel(KEY_1, KEY_1, "1"));
    assert!(!rows.iter().any(|r| r.trigger.is_empty()));
}

#[test]
fn scroll_rows_gather_device_and_global_bindings_and_offer_the_missing_slots() {
    let raw: toml::Table = toml::from_str(
        r#"
        [keybinds]
        "Super+ScrollUp" = "ToggleMap"
        [keybinds.device."1b1c:2b00"]
        "M5+ScrollDown" = "StackNextWrapping"
        "M5+ScrollUp" = "StackPrevWrapping"
        "#,
    )
    .unwrap();
    let mut prov = Provenance::new();
    for key in ["keybinds.Super+ScrollUp", "keybinds.device.1b1c:2b00.M5+ScrollDown", "keybinds.device.1b1c:2b00.M5+ScrollUp"] {
        prov.insert(key.into(), PathBuf::from("input.toml"));
    }
    let mouse = |sel: &str| sel == "1b1c:2b00";
    let bound = |rows: &[Row]| rows.iter().filter(|r| r.source.is_some()).map(|r| r.trigger.clone()).collect::<Vec<_>>();

    let rows = build_scroll_rows(&raw, &prov, &[], &mouse, false);
    assert_eq!(bound(&rows).len(), 3);
    assert!(rows.iter().all(|r| r.group == Group::Pointer));
    let slots: Vec<&str> = rows.iter().filter(|r| r.source.is_none()).map(|r| r.trigger.as_str()).collect();
    assert_eq!(slots, ["ScrollUp", "ScrollDown"]);
    assert!(rows.iter().any(|r| r.scope == "global" && r.trigger == "Super+ScrollUp"));

    let wide = build_scroll_rows(&raw, &prov, &[], &mouse, true);
    assert_eq!(wide.iter().filter(|r| r.source.is_none()).count(), 4);
    let other = build_scroll_rows(&raw, &prov, &[], &|_| false, false);
    assert_eq!(bound(&other), ["Super+ScrollUp"]);
}

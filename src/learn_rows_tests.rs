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

[typing.device."1532:0244"]
"1" = { hold = "Shift" }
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
    let typing = rows.iter().find(|r| r.group == Group::Typing).unwrap();
    assert_eq!(typing.summary, "hold = Shift");
    assert!(!typing.editable);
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
}

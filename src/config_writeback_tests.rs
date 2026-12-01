use super::*;

fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn spawn(cmd: &str) -> toml::Value {
    let mut t = toml::Table::new();
    t.insert("Spawn".into(), toml::Value::String(cmd.into()));
    toml::Value::Table(t)
}

const SAMPLE: &str = r#"# top comment
[keybinds]
"Super+Return" = { Spawn = "kitty" } # terminal

[keybinds.device."1532:0244"]
# thumb key
"1:Tap" = 'old'   # keep me
"2:Tap" = "NoOp"

[gestures]
long_tap_ms = 220
"#;

#[test]
fn replaces_in_place_keeping_comments_and_neighbors() {
    let (out, changed) = edit_text(SAMPLE, &path(&["keybinds", "device", "1532:0244"]), &Edit::Set { key: "1:Tap", value: &toml::Value::String("ToggleMap".into()) }).unwrap();
    assert!(changed);
    assert!(out.contains("\"1:Tap\" = \"ToggleMap\"   # keep me"), "{out}");
    assert!(out.contains("# thumb key") && out.contains("# top comment") && out.contains("# terminal"));
    assert!(out.contains("\"2:Tap\" = \"NoOp\""));
    assert!(out.contains("long_tap_ms = 220"));
}

#[test]
fn inserts_into_the_named_table_only() {
    let (out, _) = edit_text(SAMPLE, &path(&["keybinds", "device", "1532:0244"]), &Edit::Set { key: "3:LongTap", value: &spawn("notify-send hi") }).unwrap();
    let parsed: toml::Table = toml::from_str(&out).unwrap();
    let device = parsed["keybinds"]["device"]["1532:0244"].as_table().unwrap();
    assert_eq!(device["3:LongTap"]["Spawn"].as_str(), Some("notify-send hi"));
    assert!(parsed["keybinds"].as_table().unwrap().get("3:LongTap").is_none());
    assert!(out.find("3:LongTap").unwrap() > out.find("[keybinds.device").unwrap());
    assert!(out.find("3:LongTap").unwrap() < out.find("[gestures]").unwrap());
}

#[test]
fn removes_a_key_and_reports_a_missing_one() {
    let table = path(&["keybinds", "device", "1532:0244"]);
    let (out, changed) = edit_text(SAMPLE, &table, &Edit::Remove { key: "2:Tap" }).unwrap();
    assert!(changed && !out.contains("2:Tap") && out.contains("1:Tap"));
    let (same, changed) = edit_text(SAMPLE, &table, &Edit::Remove { key: "9:Tap" }).unwrap();
    assert!(!changed && same == SAMPLE);
}

#[test]
fn creates_missing_tables_with_a_single_header() {
    let (out, _) = edit_text("", &path(&["keybinds", "device", "046d:c52b"]), &Edit::Set { key: "f13:Tap", value: &toml::Value::String("ToggleLearn".into()) }).unwrap();
    assert_eq!(out.trim(), "[keybinds.device.\"046d:c52b\"]\n\"f13:Tap\" = \"ToggleLearn\"");
}

#[test]
fn chains_round_trip_as_arrays() {
    let chain = toml::Value::Array(vec![toml::Value::String("StackNext".into()), spawn("x y")]);
    let (out, _) = edit_text("[keybinds]\n", &path(&["keybinds"]), &Edit::Set { key: "F5", value: &chain }).unwrap();
    let parsed: toml::Table = toml::from_str(&out).unwrap();
    assert_eq!(parsed["keybinds"]["F5"], chain);
}

#[test]
fn a_non_table_on_the_path_is_an_error() {
    let err = edit_text("keybinds = 3\n", &path(&["keybinds", "device"]), &Edit::Remove { key: "x" }).unwrap_err();
    assert!(matches!(err, WritebackError::NotATable(_)));
}

#[test]
fn creates_a_new_file_and_edits_an_existing_one() {
    let dir = std::env::temp_dir().join(format!("rubixWriteback{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let table = path(&["keybinds", "device", "1532:0244"]);
    let first = apply_to_new_file(&dir, "razerTartarus", "Created for Razer Tartarus", &table, &Edit::Set { key: "1:Tap", value: &toml::Value::String("NoOp".into()) }).unwrap();
    assert_eq!(first, dir.join("razerTartarus.toml"));
    apply_to_new_file(&dir, "razerTartarus", "ignored", &table, &Edit::Set { key: "2:Tap", value: &toml::Value::String("NoOp".into()) }).unwrap();
    let text = std::fs::read_to_string(&first).unwrap();
    assert!(text.starts_with("# Created for Razer Tartarus"));
    assert_eq!(text.matches("[keybinds.device").count(), 1);
    assert!(text.contains("1:Tap") && text.contains("2:Tap"));
    assert!(apply_to_file(&first, &table, &Edit::Remove { key: "1:Tap" }).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn names_become_camel_case_stems() {
    assert_eq!(camel_case("Razer Tartarus Pro"), "razerTartarusPro");
    assert_eq!(camel_case("  USB-Keyboard  "), "usbKeyboard");
    assert_eq!(camel_case("!!!"), "device");
    assert_eq!(file_stem("myDevice.toml").as_deref(), Some("myDevice"));
    assert_eq!(file_stem("../evil"), None);
    assert_eq!(file_stem(".hidden"), None);
    assert_eq!(file_stem("  "), None);
}

const ENTRIES: &str = r#"[remap.device."1532:0244"]
leftshift = "f13" # T16
capslock = "f20"

[typing.device."3554:fa09"]
# home row
a = { hold = "Shift" } # keep
"1" = { long = "f1", streak_ms = 150 }

[modifiers.device."1b1c:2b00"]
"1" = "M1"
"#;

fn inline(text: &str) -> toml::Value {
    toml::from_str::<toml::Table>(&format!("v = {text}")).unwrap()["v"].clone()
}

#[test]
fn remap_typing_and_role_entries_land_in_their_own_tables_with_comments_kept() {
    let (out, _) = edit_text(ENTRIES, &path(&["remap", "device", "1532:0244"]), &Edit::Set { key: "leftshift", value: &toml::Value::String("f14".into()) }).unwrap();
    assert!(out.contains("leftshift = \"f14\" # T16"), "{out}");
    let (out, _) = edit_text(&out, &path(&["remap", "device", "1532:0244"]), &Edit::Set { key: "tab", value: &toml::Value::String("f15".into()) }).unwrap();
    let (out, _) = edit_text(&out, &path(&["typing", "device", "3554:fa09"]), &Edit::Set { key: "a", value: &inline("{ long = \"esc\" }") }).unwrap();
    assert!(out.contains("a = { long = \"esc\" } # keep") && out.contains("# home row"), "{out}");
    let (out, _) = edit_text(&out, &path(&["typing", "device", "3554:fa09"]), &Edit::Remove { key: "1" }).unwrap();
    let (out, _) = edit_text(&out, &path(&["modifiers", "device", "1b1c:2b00"]), &Edit::Set { key: "5", value: &inline("{ name = \"M5\", also = \"Super\" }") }).unwrap();
    let parsed: toml::Table = toml::from_str(&out).unwrap();
    assert_eq!(parsed["remap"]["device"]["1532:0244"]["tab"].as_str(), Some("f15"));
    assert!(parsed["typing"]["device"]["3554:fa09"].as_table().unwrap().get("1").is_none());
    assert_eq!(parsed["modifiers"]["device"]["1b1c:2b00"]["5"]["also"].as_str(), Some("Super"));
    assert_eq!(parsed["modifiers"]["device"]["1b1c:2b00"]["1"].as_str(), Some("M1"));
}

#[test]
fn a_new_device_table_is_created_for_an_entry() {
    let (out, _) = edit_text("[gestures]\nlong_tap_ms = 1\n", &path(&["remap", "device", "1234:abcd"]), &Edit::Set { key: "capslock", value: &toml::Value::String("f24".into()) }).unwrap();
    assert!(out.contains("[remap.device.\"1234:abcd\"]") && out.contains("capslock = \"f24\""), "{out}");
}

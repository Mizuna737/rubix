use super::*;

fn ok(_: &str) -> bool {
    true
}

fn app(id: &str, name: &str) -> DesktopEntry {
    DesktopEntry { id: id.into(), name: name.into(), generic_name: None, keywords: Vec::new(), exec: name.to_lowercase(), icon: None, terminal: false, startup_wm_class: None }
}

fn win(id: u32, title: &str) -> SearchWindow {
    SearchWindow { id, title: Some(title.into()), app_id: None }
}

const ALL: [SearchSource; 3] = [SearchSource::Windows, SearchSource::Apps, SearchSource::Commands];

#[test]
fn field_codes_are_stripped_and_percent_percent_survives() {
    assert_eq!(strip_field_codes("firefox %u"), "firefox");
    assert_eq!(strip_field_codes("app --icon %i %c %k %F %f %U"), "app --icon");
    assert_eq!(strip_field_codes("printf 100%% %f"), "printf 100%");
}

#[test]
fn a_desktop_entry_parses_its_main_group_only() {
    let text = "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\nGenericName=Web Browser\n\
                Keywords=internet;www;\nExec=firefox %u\nIcon=firefox\nTerminal=false\n\n\
                [Desktop Action new-window]\nName=New Window\nExec=firefox --new-window\n";
    let e = parse_desktop("firefox.desktop", text, &ok).unwrap();
    assert_eq!((e.name.as_str(), e.exec.as_str()), ("Firefox", "firefox"));
    assert_eq!(e.generic_name.as_deref(), Some("Web Browser"));
    assert_eq!(e.keywords, ["internet", "www"]);
    assert_eq!(e.icon.as_deref(), Some("firefox"));
    assert!(!e.terminal);
}

#[test]
fn hidden_and_foreign_entries_are_skipped() {
    let base = "[Desktop Entry]\nName=X\nExec=x\n";
    assert!(parse_desktop("a", &format!("{base}Type=Application\nNoDisplay=true\n"), &ok).is_none());
    assert!(parse_desktop("a", &format!("{base}Type=Application\nHidden=true\n"), &ok).is_none());
    assert!(parse_desktop("a", &format!("{base}Type=Link\n"), &ok).is_none());
    assert!(parse_desktop("a", &format!("{base}Type=Application\nTryExec=nope\n"), &|_| false).is_none());
    assert!(parse_desktop("a", &format!("{base}Type=Application\nTryExec=yes\n"), &ok).is_some());
}

#[test]
fn a_terminal_app_launches_in_the_configured_terminal() {
    let text = "[Desktop Entry]\nType=Application\nName=Htop\nExec=htop\nTerminal=true\n";
    let e = parse_desktop("htop.desktop", text, &ok).unwrap();
    assert!(e.terminal);
    let kind = ResultKind::App { id: e.id, exec: e.exec, terminal: e.terminal };
    assert_eq!(launch_command(&kind, "kitty").as_deref(), Some("kitty -e htop"));
    assert_eq!(launch_command(&ResultKind::Command("ls".into()), "kitty").as_deref(), Some("ls"));
}

#[test]
fn data_dirs_resolve_in_precedence_order() {
    let dirs = app_dirs(Some("/h/share"), Some("/a:/b:/a"), Some("/home/u"));
    assert_eq!(dirs, [PathBuf::from("/h/share/applications"), "/a/applications".into(), "/b/applications".into()]);
    let fallback = app_dirs(None, None, Some("/home/u"));
    assert_eq!(fallback[0], PathBuf::from("/home/u/.local/share/applications"));
    assert_eq!(fallback[1], PathBuf::from("/usr/local/share/applications"));
}

#[test]
fn windows_rank_before_apps_before_commands() {
    let r = rank("fire", &ALL, &[win(1, "Firefox tab")], &[app("f.desktop", "Firefox")], &["firewalld".to_string()], &History::default(), 12);
    let tags: Vec<_> = r.results.iter().map(SearchResult::tag).collect();
    assert_eq!(tags, ["window", "app", "run"]);
    assert_eq!(r.windows, HashSet::from([1]));
}

#[test]
fn source_order_is_the_config_order() {
    let order = [SearchSource::Commands, SearchSource::Apps, SearchSource::Windows];
    let r = rank("fire", &order, &[win(1, "Firefox")], &[app("f.desktop", "Firefox")], &["firewalld".to_string()], &History::default(), 12);
    let tags: Vec<_> = r.results.iter().map(SearchResult::tag).collect();
    assert_eq!(tags, ["run", "app", "window"]);
}

#[test]
fn a_better_match_beats_launch_count_and_count_beats_name() {
    let apps = [app("a.desktop", "Zed"), app("c.desktop", "Aardvark Zed")];
    let mut history = History::default();
    history.apps.insert("c.desktop".into(), 50);
    let r = rank("zed", &[SearchSource::Apps], &[], &apps, &[], &history, 12);
    assert_eq!(r.results[0].name, "Zed", "a prefix match outranks a heavily used word-start match");

    let twins = [app("a.desktop", "Terminal"), app("b.desktop", "Terminal")];
    let mut history = History::default();
    history.apps.insert("b.desktop".into(), 3);
    let r = rank("term", &[SearchSource::Apps], &[], &twins, &[], &history, 12);
    let ids: Vec<_> = r.results.iter().map(|x| match &x.kind { ResultKind::App { id, .. } => id.as_str(), _ => "" }).collect();
    assert_eq!(ids, ["b.desktop", "a.desktop"]);
}

#[test]
fn equal_scores_and_counts_fall_back_to_the_name() {
    let r = rank("ab", &[SearchSource::Commands], &[], &[], &["abz".to_string(), "aby".to_string()], &History::default(), 12);
    let names: Vec<_> = r.results.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["aby", "abz"]);
}

#[test]
fn a_blank_query_matches_nothing_and_the_cap_applies() {
    assert!(rank("  ", &ALL, &[win(1, "x")], &[], &[], &History::default(), 12).results.is_empty());
    let cmds: Vec<String> = (0..20).map(|i| format!("tool{i}")).collect();
    let r = rank("tool", &[SearchSource::Commands], &[], &[], &cmds, &History::default(), 5);
    assert_eq!(r.results.len(), 5);
}

#[test]
fn matching_is_case_insensitive_and_subsequence_based() {
    let r = rank("FFX", &[SearchSource::Apps], &[], &[app("f.desktop", "Firefox")], &[], &History::default(), 12);
    assert_eq!(r.results.len(), 1);
}

#[test]
fn history_round_trips_through_toml() {
    let mut h = History::default();
    h.apps.insert("a.desktop".into(), 2);
    h.commands.insert("ls".into(), 1);
    let back: History = toml::from_str(&toml::to_string(&h).unwrap()).unwrap();
    assert_eq!(back, h);
}

#[test]
fn app_ids_match_desktop_ids_before_window_classes() {
    let mut firefox = app("org.mozilla.firefox.desktop", "Firefox");
    firefox.startup_wm_class = Some("firefox".into());
    let mut other = app("browser.desktop", "Other");
    other.startup_wm_class = Some("Navigator".into());
    let entries = vec![other, firefox];
    assert_eq!(match_app("ORG.Mozilla.Firefox", &entries).map(|e| e.name.as_str()), Some("Firefox"));
    assert_eq!(match_app("navigator", &entries).map(|e| e.name.as_str()), Some("Other"));
    assert!(match_app("kitty", &entries).is_none());
    assert!(match_app("", &entries).is_none());
}

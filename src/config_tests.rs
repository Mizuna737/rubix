    use super::*;

    // The built-in default must always parse and resolve fully. This guards the
    // TOML variant strings against drift from the NavAction enum: a rename that
    // desyncs the two would be silently dropped by resolve()'s filter_map, so we
    // assert every bind survives rather than trusting the count implicitly.
    #[test]
    fn default_config_parses_and_resolves_every_bind() {
        let raw: RawConfig = default_raw_config();
        let bind_count = raw.keybinds.len();
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.visible_columns, 3);
        assert_eq!(cfg.keybinds.len(), bind_count, "a keybind was dropped during resolution");
        assert_eq!(bind_count, 30);
    }

    // The defaults read off disk as four separate files must resolve to
    // exactly what the embedded, in-memory merge produces. Guards the split
    // itself: a section landing in the wrong file, or a key lost between
    // them, shows up here rather than on someone's desktop.
    #[test]
    fn default_parts_on_disk_match_the_embedded_merge() {
        let dir = std::env::temp_dir().join(format!(
            "rubix-config-noop-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        for (name, text) in DEFAULT_PARTS {
            std::fs::write(dir.join(name), text).expect("write config part");
        }

        let files = config_loader::discover_config_files(&dir);
        let (table, _) = config_loader::merge_all(&dir, &files).expect("merge succeeds");
        let raw = config_loader::deserialize_merged(table).expect("deserializes");
        let via_loader = Config::resolve(raw);

        let direct = Config::resolve(default_raw_config());

        assert_eq!(via_loader.visible_columns, direct.visible_columns);
        assert_eq!(via_loader.outer_gap, direct.outer_gap);
        assert_eq!(via_loader.inner_gap, direct.inner_gap);
        assert_eq!(via_loader.animation_duration, direct.animation_duration);
        assert_eq!(via_loader.startup, direct.startup);
        assert_eq!(via_loader.sdr_white_nits, direct.sdr_white_nits);
        assert_eq!(via_loader.focus_follows_mouse, direct.focus_follows_mouse);
        assert_eq!(via_loader.outputs.len(), direct.outputs.len());
        assert_eq!(via_loader.wallpaper, direct.wallpaper);
        assert_eq!(via_loader.idle, direct.idle);
        assert_eq!(via_loader.keybinds.len(), direct.keybinds.len());
        assert_eq!(via_loader.decoration.border_width, direct.decoration.border_width);
        assert_eq!(via_loader.decoration.corner_radius, direct.decoration.corner_radius);
        assert_eq!(via_loader.decoration.rules.len(), direct.decoration.rules.len());
        assert_eq!(via_loader.decoration.backdrop_luminance_nits, direct.decoration.backdrop_luminance_nits);
        // Keybinds come from a `HashMap`, so insertion/iteration order is not
        // guaranteed to match between two independent parses of the same
        // text -- compare as a sorted multiset of resolved chords instead.
        let sort_key = |k: &Keybind| (k.mods.logo, k.mods.alt, k.mods.ctrl, k.mods.shift, k.keysym);
        let mut via_sorted: Vec<_> = via_loader.keybinds.iter().map(sort_key).collect();
        let mut direct_sorted: Vec<_> = direct.keybinds.iter().map(sort_key).collect();
        via_sorted.sort();
        direct_sorted.sort();
        assert_eq!(via_sorted, direct_sorted);

        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- wallpaper ----

    // A config predating [wallpaper] must keep working, drawing nothing rather
    // than failing to parse.
    // `inhibit_when_fullscreen` round-trips and defaults to `true` when
    // `[idle]` (or just the key) is omitted -- a fresh install must keep a
    // fullscreen game from being blanked mid-session with no config edits.
    #[test]
    fn idle_inhibit_when_fullscreen_defaults_true_when_idle_section_omitted() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [idle] still parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.idle.inhibit_when_fullscreen);
    }

    #[test]
    fn idle_inhibit_when_fullscreen_defaults_true_when_key_omitted() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [idle]
            enabled = true
            screen_off_seconds = 300
        "#;
        let raw: RawConfig = toml::from_str(text).expect("[idle] without the key still parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.idle.inhibit_when_fullscreen);
    }

    #[test]
    fn idle_inhibit_when_fullscreen_round_trips_false() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [idle]
            inhibit_when_fullscreen = false
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config parses");
        let cfg = Config::resolve(raw);
        assert!(!cfg.idle.inhibit_when_fullscreen);
    }

    #[test]
    fn config_omitting_wallpaper_section_draws_none() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [wallpaper] still parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.wallpaper.path, None);
        assert_eq!(cfg.wallpaper.mode, crate::wallpaper::WallpaperMode::Fill);
    }

    // The mode strings are the PascalCase Rust variant names, matched by serde
    // with no rename -- the same rule the rest of this config follows.
    #[test]
    fn wallpaper_mode_matches_the_rust_variant_names() {
        for (text, expected) in [
            ("Fill", crate::wallpaper::WallpaperMode::Fill),
            ("Fit", crate::wallpaper::WallpaperMode::Fit),
            ("Stretch", crate::wallpaper::WallpaperMode::Stretch),
            ("Center", crate::wallpaper::WallpaperMode::Center),
        ] {
            let toml_text = format!(
                "[layout]\nvisible_columns = 3\n[keybinds]\n[wallpaper]\nmode = \"{text}\"\n"
            );
            let raw: RawConfig = toml::from_str(&toml_text).expect("mode parses");
            assert_eq!(Config::resolve(raw).wallpaper.mode, expected, "{text}");
        }
    }

    // A wallpaper path is the first config value a user naturally writes with a
    // tilde; leaving it unexpanded produces a literal "~" directory lookup that
    // fails with a confusing message.
    #[test]
    fn wallpaper_paths_expand_a_leading_tilde() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [wallpaper]
            path = "~/pictures/a.avif"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            wallpaper = "~/pictures/b.avif"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config parses");
        let cfg = Config::resolve(raw);
        let home = std::env::var("HOME").expect("HOME must be set for this test");
        assert_eq!(
            cfg.wallpaper.path,
            Some(PathBuf::from(&home).join("pictures/a.avif")),
        );
        assert_eq!(
            cfg.outputs[0].wallpaper,
            Some(PathBuf::from(&home).join("pictures/b.avif")),
        );
    }

    // A tilde anywhere but the front is a legal filename character, not a home
    // directory -- expanding it would break a path that was already correct.
    #[test]
    fn only_a_leading_tilde_is_expanded() {
        assert_eq!(expand_tilde("/a/~b.avif".into()), PathBuf::from("/a/~b.avif"));
        assert_eq!(expand_tilde("~notauser/a.avif".into()), PathBuf::from("~notauser/a.avif"));
    }

    // An output that names no wallpaper falls back to the global one; the
    // per-output key exists to override, not to be mandatory.
    #[test]
    fn an_output_may_omit_its_wallpaper() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [[output]]
            name = "DP-3"
            position = [0, 0]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config parses");
        assert_eq!(Config::resolve(raw).outputs[0].wallpaper, None);
    }

    // ---- input ----

    #[test]
    fn config_omitting_input_section_defaults_focus_follows_mouse_off() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [input] still parses");
        let cfg = Config::resolve(raw);
        assert!(!cfg.focus_follows_mouse, "click-to-focus is the default");
    }

    #[test]
    fn input_section_enables_focus_follows_mouse() {
        let text = r#"
            [layout]
            visible_columns = 3

            [input]
            focus_follows_mouse = true

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with [input] parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.focus_follows_mouse);
    }

    #[test]
    fn config_omitting_input_section_defaults_mouse_follows_focus_off() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [input] still parses");
        let cfg = Config::resolve(raw);
        assert!(!cfg.mouse_follows_focus, "warp-on-focus is opt-in");
    }

    #[test]
    fn input_section_enables_mouse_follows_focus() {
        let text = r#"
            [layout]
            visible_columns = 3

            [input]
            mouse_follows_focus = true

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with [input] parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.mouse_follows_focus);
    }

    // ---- animation duration ----

    #[test]
    fn default_config_resolves_animation_duration_to_250ms() {
        let raw: RawConfig = default_raw_config();
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.animation_duration, std::time::Duration::from_millis(250));
    }

    #[test]
    fn config_omitting_animation_section_defaults_to_250ms() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [animation] still parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.animation_duration, std::time::Duration::from_millis(250));
    }

    #[test]
    fn stack_switch_defaults_to_flip_and_clamps_its_knobs() {
        let cfg = Config::resolve(default_raw_config());
        assert_eq!(cfg.stack_animation.stack_switch, StackSwitch::Flip);
        let text = r#"
            [layout]
            visible_columns = 3

            [animation]
            stack_switch = "None"
            stack_easing = "Linear"
            stack_perspective = 0.1
            stack_dim = 4.0

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("stack knobs parse");
        let cfg = Config::resolve(raw).stack_animation;
        assert_eq!((cfg.stack_switch, cfg.easing), (StackSwitch::None, Easing::Linear));
        assert_eq!((cfg.perspective, cfg.dim), (1.5, 1.0));
    }

    #[test]
    fn chord_parses_modifiers_and_keysym() {
        let kb = parse_chord("Alt+Return", vec![NavAction::MoveToNewColumnRight], &Default::default()).unwrap();
        assert!(kb.mods.alt && !kb.mods.logo && !kb.mods.ctrl && !kb.mods.shift);
        assert_eq!(kb.keysym, keysym_from_name("Return", KEYSYM_NO_FLAGS).raw());
    }

    #[test]
    fn unknown_key_drops_the_bind() {
        assert!(parse_chord("Alt+Nonsense", vec![NavAction::MoveToNewColumnRight], &Default::default()).is_none());
    }

    #[test]
    fn a_binding_may_be_one_action_or_a_list_in_order() {
        let text = r#"
            [layout]
            visible_columns = 3
            [keybinds]
            "Alt+a" = "StackNext"
            "Alt+b" = ["StackNext", "FocusWindowRight"]
            "Alt+c" = { Spawn = "kitty" }
            "Alt+d" = [{ Spawn = "kitty" }]
        "#;
        let cfg = Config::resolve(toml::from_str(text).expect("parses"));
        let chain = |chord: &str| {
            let sym = keysym_from_name(&chord[4..], KEYSYM_NO_FLAGS).raw();
            cfg.keybinds.iter().find(|k| k.keysym == sym).expect("bound").chain.len()
        };
        assert_eq!((chain("Alt+a"), chain("Alt+b"), chain("Alt+c"), chain("Alt+d")), (1, 2, 1, 1));
    }

    // ---- per-output visible_columns ----

    #[test]
    fn output_visible_columns_present_and_absent() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [[output]]
            name = "DP-1"
            position = [0, 0]
            visible_columns = 1

            [[output]]
            name = "DP-3"
            position = [3840, 0]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs[0].visible_columns, Some(1));
        assert_eq!(cfg.outputs[1].visible_columns, None, "absent falls back to the global at bind time");
        assert_eq!(cfg.visible_columns, 3);
    }

    #[test]
    fn invalid_output_visible_columns_fails_parse_like_the_global() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]

            [[output]]
            name = "DP-1"
            position = [0, 0]
            visible_columns = -1
        "#;
        assert!(toml::from_str::<RawConfig>(text).is_err());
    }

    // ---- output config ----

    #[test]
    fn two_output_entries_resolve_with_position_and_mode() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            mode = "1920x1080"
            primary = true

            [[output]]
            name = "HDMI-A-1"
            position = [1920, 0]
            mode = "1280x400"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with [[output]] parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs.len(), 2);

        let dp3 = cfg.outputs.iter().find(|o| o.name == "DP-3").unwrap();
        assert_eq!(dp3.position, (0, 0));
        assert_eq!(dp3.mode, Some((1920, 1080)));
        assert!(dp3.primary);

        let hdmi = cfg.outputs.iter().find(|o| o.name == "HDMI-A-1").unwrap();
        assert_eq!(hdmi.position, (1920, 0));
        assert_eq!(hdmi.mode, Some((1280, 400)));
        assert!(!hdmi.primary);
    }

    #[test]
    fn config_omitting_output_section_resolves_to_empty_vec() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [[output]] still parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.outputs.is_empty());
    }

    #[test]
    fn malformed_output_mode_is_dropped_without_failing_parse() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            mode = "not-a-mode"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config still parses despite bad mode string");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs.len(), 1);
        assert_eq!(cfg.outputs[0].mode, None);
    }

    #[test]
    fn transform_string_270_resolves_to_270() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "HDMI-A-1"
            position = [0, 0]
            transform = "270"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with transform parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs[0].transform, Transform::_270);
    }

    #[test]
    fn transform_aliases_left_and_right_map_to_90_and_270() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            transform = "left"

            [[output]]
            name = "HDMI-A-1"
            position = [1920, 0]
            transform = "right"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with transform aliases parses");
        let cfg = Config::resolve(raw);
        let dp3 = cfg.outputs.iter().find(|o| o.name == "DP-3").unwrap();
        assert_eq!(dp3.transform, Transform::_90);
        let hdmi = cfg.outputs.iter().find(|o| o.name == "HDMI-A-1").unwrap();
        assert_eq!(hdmi.transform, Transform::_270);
    }

    #[test]
    fn omitted_transform_defaults_to_normal() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without transform still parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs[0].transform, Transform::Normal);
    }

    #[test]
    fn garbage_transform_falls_back_to_normal_without_failing_parse() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            transform = "sideways"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config still parses despite bad transform string");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.outputs[0].transform, Transform::Normal);
    }

    // ---- hdr ----

    #[test]
    fn output_with_hdr_true_resolves_to_hdr_true() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
            hdr = true
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config with hdr parses");
        let cfg = Config::resolve(raw);
        assert!(cfg.outputs[0].hdr);
    }

    #[test]
    fn output_omitting_hdr_defaults_to_false() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"

            [[output]]
            name = "DP-3"
            position = [0, 0]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without hdr still parses");
        let cfg = Config::resolve(raw);
        assert!(!cfg.outputs[0].hdr);
    }

    // ---- hot-reload event filtering ----

    use calloop_notify::notify::{
        event::{CreateKind, DataChange, EventKind, MetadataKind, ModifyKind, RemoveKind},
        Event,
    };

    fn event(kind: EventKind, path: &str) -> Event {
        Event::new(kind).add_path(PathBuf::from(path))
    }

    #[test]
    fn reload_fires_on_content_write_to_any_toml_file() {
        let e = event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), "/cfg/nested/other.toml");
        assert!(should_reload(&e));
    }

    #[test]
    fn reload_fires_on_create_of_a_toml_file() {
        let e = event(EventKind::Create(CreateKind::File), "/cfg/config.toml");
        assert!(should_reload(&e));
    }

    // Deletion matters too: a file that vanished mid-session should not keep
    // contributing stale settings to the next reload.
    #[test]
    fn reload_fires_on_deletion_of_a_toml_file() {
        let e = event(EventKind::Remove(RemoveKind::File), "/cfg/config.toml");
        assert!(should_reload(&e));
    }

    // The atime-feedback guard: our own read bumps access time, surfacing as a
    // metadata-only Modify. Reacting to it would loop, so it must be dropped.
    #[test]
    fn reload_ignores_bare_metadata_touch() {
        let e = event(EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)), "/cfg/config.toml");
        assert!(!should_reload(&e));
    }

    // Only `*.toml` is config -- an unrelated file dropped in the (now
    // recursively watched) directory must not trigger a reload.
    #[test]
    fn reload_ignores_events_for_non_toml_files() {
        let e = event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), "/cfg/notes.md");
        assert!(!should_reload(&e));
    }

    // ---- decoration ----

    #[test]
    fn backdrop_luminance_nits_defaults_to_live_sdr_white_nits() {
        // The fallback is window white, and it must track the *clamped*
        // `sdr_white_nits` rather than the raw key.
        let text = r#"
            sdr_white_nits = 250.0

            [layout]
            visible_columns = 3

            [keybinds]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.sdr_white_nits, 250.0);
        assert_eq!(cfg.decoration.backdrop_luminance_nits, 250.0);
    }

    #[test]
    fn backdrop_luminance_nits_parses_and_clamps() {
        // The floor sits far below `sdr_white_nits`'s own [80, 300] because a
        // useful backdrop ceiling is expected to be well under window white.
        let deco = decoration_from("backdrop_luminance_nits = 40.0\n");
        assert_eq!(deco.backdrop_luminance_nits, 40.0);
        let low = decoration_from("backdrop_luminance_nits = 1.0\n");
        assert_eq!(low.backdrop_luminance_nits, 10.0);
        let high = decoration_from("backdrop_luminance_nits = 999999.0\n");
        assert_eq!(high.backdrop_luminance_nits, 10000.0);
    }

    fn decoration_from(toml_body: &str) -> DecorationConfig {
        let raw: RawDecoration = toml::from_str(toml_body).expect("decoration section parses");
        resolve_decoration(raw, crate::hdr_shaders::SDR_WHITE_NITS)
    }

    #[test]
    fn config_omitting_decoration_section_gets_the_built_in_border_defaults() {
        let raw: RawConfig = default_raw_config();
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.decoration.border_width, 2);
        assert!(cfg.decoration.active.color != cfg.decoration.inactive.color);
    }

    #[test]
    fn hex_colors_parse_in_all_three_lengths() {
        let long = parse_color("#8040c0").expect("6-digit parses");
        assert!((long.r() - 0x80 as f32 / 255.0).abs() < 1e-6);
        assert!((long.b() - 0xc0 as f32 / 255.0).abs() < 1e-6);
        assert_eq!(long.a(), 1.0, "6 digits means fully opaque");

        // Each digit doubles: #84c is #8844cc, not a truncation of #8040c0.
        assert_eq!(parse_color("#84c"), parse_color("#8844cc"));

        let with_alpha = parse_color("#8040c080").expect("8-digit parses");
        assert!(with_alpha.a() < 1.0, "the 8th digit pair is alpha");
    }

    #[test]
    fn the_leading_hash_is_optional() {
        assert_eq!(parse_color("89b4fa"), parse_color("#89b4fa"));
    }

    #[test]
    fn malformed_colors_are_rejected_rather_than_silently_accepted() {
        assert!(parse_color("#12345").is_none(), "5 digits is not a color");
        assert!(parse_color("#gggggg").is_none(), "non-hex digits");
        assert!(parse_color("").is_none());
    }

    #[test]
    fn an_unparseable_color_falls_back_instead_of_failing_the_whole_config() {
        let deco = decoration_from(r##"active_color = "not-a-color""##);
        assert_eq!(deco.active.color, parse_color("#89b4fa").unwrap());
    }

    // Zero means "no opinion", not "make the border black" -- see resolve_luminance.
    #[test]
    fn non_positive_luminance_is_read_as_no_opinion() {
        let deco = decoration_from("active_luminance_nits = 0.0\ninactive_luminance_nits = -5.0");
        assert_eq!(deco.active.luminance_nits, None);
        assert_eq!(deco.inactive.luminance_nits, None);
    }

    #[test]
    fn a_window_matching_no_rule_takes_the_section_defaults() {
        let deco = decoration_from(r##"
            active_color = "#111111"
            inactive_color = "#222222"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
        "##);
        let style = deco.style_for(Some("firefox"), None, true, false);
        assert_eq!(style.color, parse_color("#111111").unwrap());
    }

    #[test]
    fn app_id_matching_is_case_insensitive_and_substring() {
        let deco = decoration_from(r##"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
        "##);
        let style = deco.style_for(Some("org.SIGNAL.Desktop"), None, true, false);
        assert_eq!(style.color, parse_color("#333333").unwrap());
    }

    #[test]
    fn a_rule_setting_only_active_does_not_take_over_the_inactive_style() {
        let deco = decoration_from(r##"
            inactive_color = "#222222"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
        "##);
        let inactive = deco.style_for(Some("signal"), None, false, false);
        assert_eq!(
            inactive.color,
            parse_color("#222222").unwrap(),
            "an active-only rule must fall through for the unfocused case"
        );
    }

    // Rules accumulate in file order, so a later rule wins for the fields it
    // names -- the "broad rule, narrow exception" shape.
    #[test]
    fn a_later_matching_rule_overrides_an_earlier_one() {
        let deco = decoration_from(r##"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
            [[rule]]
            app_id = "signal"
            active_color = "#444444"
        "##);
        assert_eq!(
            deco.style_for(Some("signal"), None, true, false).color,
            parse_color("#444444").unwrap()
        );
    }

    #[test]
    fn a_later_rule_leaves_fields_it_does_not_name_alone() {
        let deco = decoration_from(r##"
            [[rule]]
            active_color = "#333333"
            active_opacity = 0.5
            [[rule]]
            app_id = "signal"
            active_opacity = 1.0
        "##);
        let style = deco.style_for(Some("signal"), None, true, false);
        assert_eq!(style.opacity, 1.0, "the narrow rule pins opacity back");
        assert_eq!(
            style.color,
            parse_color("#333333").unwrap(),
            "and leaves the broad rule's colour in place"
        );
    }

    #[test]
    fn a_rule_with_both_matchers_requires_both_to_match() {
        let deco = decoration_from(r##"
            active_color = "#111111"
            [[rule]]
            app_id = "firefox"
            title = "youtube"
            active_color = "#333333"
        "##);
        assert_eq!(
            deco.style_for(Some("firefox"), Some("YouTube - Home"), true, false).color,
            parse_color("#333333").unwrap()
        );
        assert_eq!(
            deco.style_for(Some("firefox"), Some("Hacker News"), true, false).color,
            parse_color("#111111").unwrap(),
            "title must also match"
        );
    }

    #[test]
    fn a_rule_with_no_matchers_acts_as_a_catch_all() {
        let deco = decoration_from(r##"
            active_color = "#111111"
            [[rule]]
            active_color = "#333333"
        "##);
        assert_eq!(
            deco.style_for(None, None, true, false).color,
            parse_color("#333333").unwrap()
        );
    }

    #[test]
    fn a_rule_matcher_does_not_match_a_window_with_no_app_id() {
        let deco = decoration_from(r##"
            active_color = "#111111"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
        "##);
        assert_eq!(
            deco.style_for(None, None, true, false).color,
            parse_color("#111111").unwrap()
        );
    }

    #[test]
    fn per_rule_luminance_is_carried_through_to_the_resolved_style() {
        let deco = decoration_from(r##"
            [[rule]]
            app_id = "signal"
            active_color = "#333333"
            active_luminance_nits = 600.0
        "##);
        assert_eq!(deco.style_for(Some("signal"), None, true, false).luminance_nits, Some(600.0));
    }

    // ---- opacity ----

    #[test]
    fn opacity_defaults_to_fully_opaque() {
        let deco = decoration_from("");
        assert_eq!(deco.active.opacity, 1.0);
        assert_eq!(deco.inactive.opacity, 1.0);
    }

    #[test]
    fn opacity_is_clamped_into_range() {
        let deco = decoration_from("active_opacity = 1.7\ninactive_opacity = -0.4");
        assert_eq!(deco.active.opacity, 1.0);
        assert_eq!(deco.inactive.opacity, 0.0);
    }

    #[test]
    fn a_nan_opacity_falls_back_to_opaque_rather_than_poisoning_the_blend() {
        let deco = decoration_from("active_opacity = nan");
        assert_eq!(deco.active.opacity, 1.0);
    }

    #[test]
    fn focused_and_unfocused_opacity_are_independent() {
        let deco = decoration_from("active_opacity = 1.0\ninactive_opacity = 0.85");
        assert_eq!(deco.style_for(None, None, true, false).opacity, 1.0);
        assert_eq!(deco.style_for(None, None, false, false).opacity, 0.85);
    }

    #[test]
    fn a_rule_can_set_opacity_per_class() {
        let deco = decoration_from(r##"
            active_opacity = 1.0
            [[rule]]
            app_id = "alacritty"
            active_color = "#89b4fa"
            active_opacity = 0.9
        "##);
        assert_eq!(deco.style_for(Some("Alacritty"), None, true, false).opacity, 0.9);
        assert_eq!(deco.style_for(Some("firefox"), None, true, false).opacity, 1.0);
    }

    // Each field of a rule stands on its own: a rule may set opacity without
    // also having to decide the window's border colour. This is the specific
    // trap the override rework removed.
    #[test]
    fn a_rule_can_set_opacity_without_naming_a_colour() {
        let deco = decoration_from(r##"
            active_opacity = 1.0
            active_color = "#111111"
            [[rule]]
            app_id = "alacritty"
            active_opacity = 0.5
        "##);
        let style = deco.style_for(Some("alacritty"), None, true, false);
        assert_eq!(style.opacity, 0.5);
        assert_eq!(
            style.color,
            parse_color("#111111").unwrap(),
            "an opacity-only rule must not disturb the colour"
        );
    }

    // The case Max actually wants: dim everything, then exempt video by title.
    #[test]
    fn a_title_rule_can_exempt_one_window_from_a_global_dim() {
        let deco = decoration_from(r##"
            active_opacity = 0.95
            inactive_opacity = 0.85
            [[rule]]
            title = "youtube"
            active_opacity = 1.0
            inactive_opacity = 1.0
        "##);
        assert_eq!(
            deco.style_for(Some("firefox"), Some("YouTube - Home"), false, false).opacity,
            1.0
        );
        assert_eq!(
            deco.style_for(Some("firefox"), Some("Hacker News"), false, false).opacity,
            0.85
        );
    }

    #[test]
    fn a_rule_inherits_section_opacity_when_it_sets_only_a_colour() {
        let deco = decoration_from(r##"
            active_opacity = 0.8
            [[rule]]
            app_id = "alacritty"
            active_color = "#89b4fa"
        "##);
        assert_eq!(deco.style_for(Some("alacritty"), None, true, false).opacity, 0.8);
    }

    // ---- backdrop (frosted glass) ----

    #[test]
    fn backdrop_knobs_default_to_off_and_radius_defaults_to_32() {
        let deco = decoration_from("");
        assert!(!deco.active.backdrop_tonemap);
        assert!(!deco.inactive.backdrop_tonemap);
        assert!(!deco.active.backdrop_blur);
        assert!(!deco.inactive.backdrop_blur);
        assert_eq!(deco.backdrop_blur_radius, 32);
    }

    #[test]
    fn backdrop_knobs_parse_and_focus_states_are_independent() {
        let deco = decoration_from(
            "active_backdrop_tonemap = true\ninactive_backdrop_blur = true\nbackdrop_blur_radius = 48",
        );
        assert!(deco.active.backdrop_tonemap);
        assert!(!deco.inactive.backdrop_tonemap);
        assert!(!deco.active.backdrop_blur);
        assert!(deco.inactive.backdrop_blur);
        assert_eq!(deco.backdrop_blur_radius, 48);
    }

    #[test]
    fn backdrop_blur_radius_is_global_not_per_rule() {
        // There is deliberately no `active_backdrop_blur_radius` /
        // `[[decoration.rule]]`-level radius key -- only the section-level one.
        let deco = decoration_from(
            r##"
            backdrop_blur_radius = 64
            [[rule]]
            app_id = "obsidian"
            active_backdrop_blur = true
            "##,
        );
        assert_eq!(deco.backdrop_blur_radius, 64, "radius stays a single global value");
        assert!(deco.style_for(Some("obsidian"), None, true, false).backdrop_blur);
    }

    #[test]
    fn a_rule_can_enable_backdrop_tonemap_and_blur_independently() {
        let deco = decoration_from(
            r##"
            [[rule]]
            app_id = "obsidian"
            active_backdrop_tonemap = true
            "##,
        );
        let style = deco.style_for(Some("obsidian"), None, true, false);
        assert!(style.backdrop_tonemap);
        assert!(!style.backdrop_blur, "blur was never asked for by this rule");
    }

    // The same trap opacity-only rules avoid: setting one backdrop field must
    // not disturb the other, nor anything unrelated the rule didn't name.
    #[test]
    fn a_rule_setting_only_backdrop_blur_does_not_disturb_other_fields() {
        let deco = decoration_from(
            r##"
            active_color = "#111111"
            active_opacity = 0.8
            [[rule]]
            app_id = "obsidian"
            active_backdrop_blur = true
            "##,
        );
        let style = deco.style_for(Some("obsidian"), None, true, false);
        assert!(style.backdrop_blur);
        assert!(!style.backdrop_tonemap);
        assert_eq!(style.color, parse_color("#111111").unwrap());
        assert_eq!(style.opacity, 0.8);
    }

    #[test]
    fn a_later_rule_can_turn_backdrop_tonemap_back_off() {
        let deco = decoration_from(
            r##"
            [[rule]]
            title = "glass"
            active_backdrop_tonemap = true
            [[rule]]
            title = "glass"
            active_backdrop_tonemap = false
            "##,
        );
        assert!(!deco.style_for(None, Some("glass pane"), true, false).backdrop_tonemap);
    }

    // ---- effects lock ----

    #[test]
    fn effects_lock_forces_opacity_blur_and_refract_off_over_a_matching_rule() {
        let deco = decoration_from(
            r##"
            [[rule]]
            app_id = "obsidian"
            active_backdrop_blur = true
            active_refract = true
            active_opacity = 0.8
            "##,
        );
        let locked = deco.style_for(Some("obsidian"), None, true, true);
        assert_eq!(locked.opacity, 1.0);
        assert!(!locked.backdrop_blur);
        assert!(!locked.refract);

        // Same window unlocked keeps the rule's values.
        let unlocked = deco.style_for(Some("obsidian"), None, true, false);
        assert_eq!(unlocked.opacity, 0.8);
        assert!(unlocked.backdrop_blur);
        assert!(unlocked.refract);
    }

    #[test]
    fn effects_locked_rule_with_no_matcher_sets_border_colour_only_on_locked_windows() {
        let deco = decoration_from(
            r##"
            [[rule]]
            effects_locked = true
            active_color = "#ff0000"
            "##,
        );
        assert_eq!(
            deco.style_for(Some("anything"), None, true, true).color,
            parse_color("#ff0000").unwrap()
        );
        assert_ne!(
            deco.style_for(Some("anything"), None, true, false).color,
            parse_color("#ff0000").unwrap()
        );
    }

    #[test]
    fn a_locked_rule_setting_opacity_still_resolves_to_fully_opaque() {
        let deco = decoration_from(
            r##"
            [[rule]]
            effects_locked = true
            active_opacity = 0.5
            "##,
        );
        assert_eq!(deco.style_for(Some("anything"), None, true, true).opacity, 1.0);
    }

    #[test]
    fn effects_locked_rule_combines_with_app_id_as_and_not_or() {
        let deco = decoration_from(
            r##"
            [[rule]]
            app_id = "obsidian"
            effects_locked = true
            active_color = "#ff0000"
            "##,
        );
        // Right app, not locked: no match.
        assert_ne!(
            deco.style_for(Some("obsidian"), None, true, false).color,
            parse_color("#ff0000").unwrap()
        );
        // Locked, wrong app: no match.
        assert_ne!(
            deco.style_for(Some("firefox"), None, true, true).color,
            parse_color("#ff0000").unwrap()
        );
        // Both: matches.
        assert_eq!(
            deco.style_for(Some("obsidian"), None, true, true).color,
            parse_color("#ff0000").unwrap()
        );
    }

    #[test]
    fn effects_locked_false_rule_applies_only_to_unlocked_windows() {
        let deco = decoration_from(
            r##"
            [[rule]]
            effects_locked = false
            active_color = "#00ff00"
            "##,
        );
        assert_eq!(
            deco.style_for(Some("anything"), None, true, false).color,
            parse_color("#00ff00").unwrap()
        );
        assert_ne!(
            deco.style_for(Some("anything"), None, true, true).color,
            parse_color("#00ff00").unwrap()
        );
    }

    #[test]
    fn style_override_apply_sets_backdrop_fields_independently() {
        let mut style = WindowStyle {
            color: parse_color("#111111").unwrap(),
            luminance_nits: None,
            glow_margin: 0,
            glow_falloff: 2.0,
            opacity: 1.0,
            backdrop_tonemap: false,
            backdrop_blur: false,
            refract: false,
            effect: BorderEffect::None,
            effect_speed: 1.0,
            effect_luminance_nits: None,
            effect_depth: 0.6,
            effect_fps: 24,
            effect_settle_ms: 0,
            dash_length: 12.0,
            dash_gap: 8.0,
            focus_fade_ms: 0,
            sweep: None,
            handoff: None,
        };
        let before = style.clone();
        let over = StyleOverride { backdrop_blur: Some(true), ..StyleOverride::default() };
        over.apply(&mut style);
        assert!(style.backdrop_blur, "the named field must change");
        assert!(!style.backdrop_tonemap, "an unset field must not change");
        assert_eq!(style.color, before.color);
        assert_eq!(style.opacity, before.opacity);
        assert_eq!(style.glow_margin, before.glow_margin);
    }

    // ---- diagnostics ----

    #[test]
    fn config_omitting_diagnostics_section_defaults_to_osd() {
        let text = r#"
            [layout]
            visible_columns = 3

            [keybinds]
            "Alt+h" = "RotateColumnsLeft"
        "#;
        let raw: RawConfig = toml::from_str(text).expect("config without [diagnostics] parses");
        let cfg = Config::resolve(raw);
        assert_eq!(cfg.diagnostics.config_errors, ConfigErrorSink::Osd);
        assert!(cfg.diagnostics.wants_osd());
        assert!(!cfg.diagnostics.wants_ipc());
    }

    #[test]
    fn diagnostics_section_selects_the_sink() {
        for (value, expected) in [
            ("Osd", ConfigErrorSink::Osd),
            ("Ipc", ConfigErrorSink::Ipc),
            ("Both", ConfigErrorSink::Both),
            ("Silent", ConfigErrorSink::Silent),
        ] {
            let text = format!(
                r#"
                [diagnostics]
                config_errors = "{value}"

                [layout]
                visible_columns = 3

                [keybinds]
                "Alt+h" = "RotateColumnsLeft"
                "#
            );
            let raw: RawConfig = toml::from_str(&text).expect("config with [diagnostics] parses");
            let cfg = Config::resolve(raw);
            assert_eq!(cfg.diagnostics.config_errors, expected, "sink {value}");
        }
    }

    #[test]
    fn both_sink_wants_each_channel_and_silent_wants_neither() {
        assert!(ConfigErrorSink::Both.osd() && ConfigErrorSink::Both.ipc());
        assert!(!ConfigErrorSink::Silent.osd() && !ConfigErrorSink::Silent.ipc());
        assert!(ConfigErrorSink::Osd.osd() && !ConfigErrorSink::Osd.ipc());
        assert!(ConfigErrorSink::Ipc.ipc() && !ConfigErrorSink::Ipc.osd());
    }

    // A typo'd chord is the motivating case: it drops the bind, and used to do so
    // with nothing but a log line. The diagnostic has to actually be collected.
    #[test]
    fn a_dropped_bind_is_collected_as_a_diagnostic() {
        let _ = take_config_diagnostics();
        assert!(parse_chord("Alt+nosuchkey", vec![NavAction::RotateColumnsLeft], &Default::default()).is_none());
        let problems = take_config_diagnostics();
        assert_eq!(problems.len(), 1, "the dropped bind must be reported");
        assert!(
            problems[0].contains("nosuchkey") && problems[0].contains("Alt+nosuchkey"),
            "diagnostic should name the offending key and chord: {:?}",
            problems[0]
        );
    }

    #[test]
    fn taking_diagnostics_drains_them() {
        let _ = take_config_diagnostics();
        note_config_problem("first".to_string());
        note_config_problem("second".to_string());
        assert_eq!(take_config_diagnostics(), vec!["first", "second"]);
        assert!(
            take_config_diagnostics().is_empty(),
            "a second drain must not repeat the same problems"
        );
    }

    #[test]
    fn a_clean_config_produces_no_diagnostics() {
        let _ = take_config_diagnostics();
        let raw: RawConfig = default_raw_config();
        let _ = Config::resolve(raw);
        assert!(
            take_config_diagnostics().is_empty(),
            "the shipped default config must not warn about itself"
        );
    }

    // ---- theme ----

    fn theme_from(toml_body: &str) -> ThemeConfig {
        let raw: RawTheme = toml::from_str(toml_body).expect("theme section parses");
        resolve_theme(raw, crate::hdr_shaders::SDR_WHITE_NITS)
    }

    #[test]
    fn theme_is_disabled_and_unopinionated_by_default() {
        let theme = ThemeConfig::default();
        assert!(!theme.enable);
        assert!(theme.opacity.is_none());
        assert!(theme.backdrop_cap_nits.is_none());
        assert!(theme.backdrop_blurred.is_none());
        assert_eq!(theme.target_lc, crate::theme::LC_BODY);
        // An explicitly configured `active_color` must survive turning theming
        // on: overriding a colour the user typed, without being asked, is worse
        // than leaving the border alone.
        assert!(!theme.apply_to_borders);
    }

    #[test]
    fn borders_follow_the_wallpaper_only_when_asked() {
        assert!(theme_from("apply_to_borders = true\n").apply_to_borders);
        assert!(!theme_from("enable = true\n").apply_to_borders);
    }

    #[test]
    fn theme_output_path_expands_tilde() {
        let theme = theme_from("output_path = \"~/somewhere/theme.json\"\n");
        assert!(!theme.output_path.to_string_lossy().starts_with('~'), "{:?}", theme.output_path);
        assert!(theme.output_path.ends_with("somewhere/theme.json"), "{:?}", theme.output_path);
    }

    #[test]
    fn theme_target_lc_clamps_to_the_apca_range() {
        let low = theme_from("target_lc = -10.0\n");
        assert_eq!(low.target_lc, 0.0);
        let high = theme_from("target_lc = 999.0\n");
        assert_eq!(high.target_lc, 106.0);
    }

    #[test]
    fn worst_case_opacity_is_the_lower_of_active_and_inactive() {
        // A more transparent window shows more wallpaper, so it binds the
        // theme harder -- the solve must key off whichever is lower.
        let deco = decoration_from("active_opacity = 0.95\ninactive_opacity = 0.75\n");
        let (opacity, _, _) = worst_case_backdrop_params(&deco);
        assert_eq!(opacity, 0.75);
    }

    #[test]
    fn an_uncapped_style_beats_a_capped_one_for_the_worst_case_backdrop() {
        // Only inactive tonemaps; active leaves the backdrop uncapped, which
        // is strictly worse (more of the raw wallpaper can bleed through) and
        // must win regardless of which style is "lower".
        let deco = decoration_from(
            "active_backdrop_tonemap = false\ninactive_backdrop_tonemap = true\nbackdrop_luminance_nits = 40.0\n",
        );
        let (_, cap, _) = worst_case_backdrop_params(&deco);
        assert!(cap.is_none(), "an uncapped style must win over a capped one, got {cap:?}");
    }

    #[test]
    fn both_styles_capped_takes_the_higher_of_the_two_ceilings() {
        let deco = decoration_from(
            "active_backdrop_tonemap = true\ninactive_backdrop_tonemap = true\nbackdrop_luminance_nits = 40.0\n",
        );
        let (_, cap, _) = worst_case_backdrop_params(&deco);
        // Both styles share one global `backdrop_luminance_nits`, so this
        // pins the case where they agree rather than diverge.
        assert_eq!(cap, Some(40.0));
    }

    #[test]
    fn blur_is_the_worst_case_only_when_both_styles_blur() {
        // A sharp backdrop keeps a small bright highlight at full strength
        // (see theme.rs's p95/p99 note), so ANY unblurred style is the worse
        // case and must win.
        let deco = decoration_from("active_backdrop_blur = true\ninactive_backdrop_blur = false\n");
        let (_, _, blurred) = worst_case_backdrop_params(&deco);
        assert!(!blurred);
    }

    #[test]
    fn an_explicit_theme_override_wins_over_the_derived_worst_case() {
        let deco = decoration_from("active_opacity = 0.95\ninactive_opacity = 0.75\n");
        let theme = ThemeConfig { opacity: Some(0.5), ..ThemeConfig::default() };
        let params = theme.solve_params(&deco);
        assert_eq!(params.opacity, 0.5, "an explicit override must not be overridden by the derived value");
    }

    #[test]
    fn an_absent_theme_override_falls_back_to_the_derived_worst_case() {
        let deco = decoration_from("active_opacity = 0.95\ninactive_opacity = 0.75\n");
        let params = ThemeConfig::default().solve_params(&deco);
        assert_eq!(params.opacity, 0.75);
    }

    // ---- border effects ----

    #[test]
    fn effect_fields_parse_at_the_section_level() {
        let deco = decoration_from(
            r##"
            active_effect = "Breathing"
            inactive_effect = "Pulse"
            effect_speed = 2.0
            active_effect_luminance_nits = 700.0
            effect_depth = 0.3
            effect_fps = 30
            "##,
        );
        assert_eq!(deco.active.effect, BorderEffect::Breathing);
        assert_eq!(deco.inactive.effect, BorderEffect::Pulse);
        assert_eq!(deco.active.effect_speed, 2.0);
        assert_eq!(deco.inactive.effect_speed, 2.0, "effect_speed is shared across both states");
        assert_eq!(deco.active.effect_luminance_nits, Some(700.0));
        assert_eq!(deco.inactive.effect_luminance_nits, None);
        assert_eq!(deco.active.effect_depth, 0.3);
        assert_eq!(deco.active.effect_fps, 30);
    }

    #[test]
    fn effect_fields_parse_at_the_rule_level_with_pascal_case_variants() {
        let deco = decoration_from(
            r##"
            [[rule]]
            app_id = "signal"
            active_effect = "GradientFlow"
            inactive_effect = "Comet"
            "##,
        );
        let active = deco.style_for(Some("signal"), None, true, false);
        let inactive = deco.style_for(Some("signal"), None, false, false);
        assert_eq!(active.effect, BorderEffect::GradientFlow);
        assert_eq!(inactive.effect, BorderEffect::Comet);
    }

    // A rule's active_effect must override the section default while leaving
    // every other field -- colour, opacity, glow -- exactly where the section
    // left it. Mirrors the existing "a rule setting only X" tests above.
    #[test]
    fn a_rules_active_effect_overrides_the_section_default_leaving_other_fields_untouched() {
        let deco = decoration_from(
            r##"
            active_color = "#111111"
            active_opacity = 0.8
            active_effect = "Pulse"
            [[rule]]
            app_id = "signal"
            active_effect = "Comet"
            "##,
        );
        let style = deco.style_for(Some("signal"), None, true, false);
        assert_eq!(style.effect, BorderEffect::Comet);
        assert_eq!(style.color, parse_color("#111111").unwrap());
        assert_eq!(style.opacity, 0.8);
    }

    #[test]
    fn any_effect_is_false_when_nothing_names_an_effect() {
        let deco = decoration_from("active_color = \"#111111\"\n");
        assert!(!deco.any_effect);
    }

    #[test]
    fn any_effect_is_true_when_only_a_rule_names_one() {
        let deco = decoration_from(
            r##"
            [[rule]]
            app_id = "signal"
            active_effect = "Pulse"
            "##,
        );
        assert!(deco.any_effect);
    }

    #[test]
    fn any_effect_is_true_when_the_section_default_names_one() {
        let deco = decoration_from("active_effect = \"Breathing\"\n");
        assert!(deco.any_effect);
    }

    #[test]
    fn border_fx_keys_default_to_off() {
        let deco = decoration_from("");
        assert_eq!(deco.active.focus_fade_ms, 0);
        assert_eq!(deco.active.effect_settle_ms, 0);
        assert!(deco.sharing.is_none());
        assert!(!deco.focus_sweep.enabled);
        assert_eq!((deco.active.dash_length, deco.active.dash_gap), (12.0, 8.0));
    }

    #[test]
    fn fade_settle_and_dashes_resolve_at_top_level_stacked_and_in_rules() {
        let deco = decoration_from(
            r#"
            focus_fade_ms = 150
            effect_settle_ms = 3000
            dash_length = 6.0
            stacked_focus_fade_ms = 0
            stacked_dash_gap = 3.0
            active_effect = "Dashes"

            [[rule]]
            app_id = "term"
            effect_settle_ms = 500
            dash_gap = 2.0
            "#,
        );
        assert_eq!(deco.inactive.focus_fade_ms, 150);
        assert_eq!(deco.active.effect_settle_ms, 3000);
        assert_eq!(deco.active.effect, BorderEffect::Dashes);
        assert_eq!(deco.stacked_active.focus_fade_ms, Some(0));
        assert_eq!(deco.stacked_active.dash_gap, Some(3.0));
        let term = deco.style_for(Some("term"), None, true, false);
        assert_eq!((term.effect_settle_ms, term.dash_gap, term.dash_length), (500, 2.0, 6.0));
        assert!(deco.any_effect);
    }

    #[test]
    fn sharing_table_overrides_and_counts_as_an_effect() {
        let deco = decoration_from(
            r##"
            [sharing]
            color = "#ff8800"
            effect = "Breathing"
            effect_speed = 0.3
            include_monitor_shares = true
            "##,
        );
        let sharing = deco.sharing.as_ref().expect("table present");
        assert!(sharing.include_monitor_shares);
        let mut style = deco.style_for(None, None, false, false);
        let before = style.clone();
        sharing.style.apply(&mut style);
        assert_eq!(style.effect, BorderEffect::Breathing);
        assert_eq!(style.color, parse_color("#ff8800").unwrap());
        assert_eq!(style.opacity, before.opacity, "unnamed fields keep what the window had");
        assert!(deco.any_effect);
    }

    #[test]
    fn focus_sweep_resolves_with_clamps() {
        let deco = decoration_from(
            "[focus_sweep]\nenabled = true\nstyle = \"Single\"\nlength = 9.0\nmin_interval_ms = 80\n",
        );
        let sweep = &deco.focus_sweep;
        assert!(sweep.enabled);
        assert_eq!(sweep.style, SweepStyle::Single);
        assert_eq!(sweep.length, 0.5);
        assert_eq!((sweep.duration_ms, sweep.min_interval_ms), (450, 80));
        assert_eq!(sweep.easing, Easing::EaseOut);
        assert!(!sweep.handoff);
        assert_eq!(sweep.grow_ms, 300);
    }

    #[test]
    fn effect_speed_clamps_a_zero_up_to_the_floor() {
        let deco = decoration_from("effect_speed = 0.0\n");
        assert_eq!(deco.active.effect_speed, 0.01);
    }

    #[test]
    fn effect_fps_clamps_a_zero_up_to_one() {
        let deco = decoration_from("effect_fps = 0\n");
        assert_eq!(deco.active.effect_fps, 1);
    }

    #[test]
    fn effect_depth_clamps_above_one_down_to_one() {
        let deco = decoration_from("effect_depth = 2.0\n");
        assert_eq!(deco.active.effect_depth, 1.0);
    }

    // ---- window placement rules ----

    /// Parses a `[[rule]]`-only TOML fragment (no `[layout]`/`[keybinds]`
    /// noise) straight into resolved `WindowRule`s, the same
    /// `RawWindowRule -> WindowRule` path `Config::resolve` takes, at a given
    /// `visible_columns` (for the column-bounds check).
    fn window_rules_from(toml_body: &str, visible_columns: usize) -> Vec<WindowRule> {
        #[derive(Deserialize)]
        struct RuleFile {
            #[serde(default)]
            rule: Vec<RawWindowRule>,
        }
        let file: RuleFile = toml::from_str(toml_body).expect("rule fragment parses");
        resolve_window_rules(file.rule, visible_columns)
    }

    #[test]
    fn a_window_rule_matches_app_id_by_case_insensitive_substring() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "dashboard"
            output = "HDMI-A-1"
            "##,
            3,
        );
        assert!(rules[0].matches(Some("Dashboard"), None));
        assert!(!rules[0].matches(Some("firefox"), None));
    }

    #[test]
    fn a_window_rule_with_both_matchers_requires_both_to_match() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "firefox"
            title = "youtube"
            output = "DP-3"
            "##,
            3,
        );
        assert!(rules[0].matches(Some("firefox"), Some("YouTube - Home")));
        assert!(!rules[0].matches(Some("firefox"), Some("Hacker News")), "title must also match");
    }

    #[test]
    fn a_window_rule_matcher_does_not_match_a_window_with_no_app_id() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "dashboard"
            output = "HDMI-A-1"
            "##,
            3,
        );
        assert!(!rules[0].matches(None, None));
    }

    #[test]
    fn a_later_window_rule_overrides_only_the_fields_it_names() {
        // Mirrors `DecorationConfig::style_for`'s accumulation: a narrow rule
        // pins one field back without having to restate the others.
        let raw: Vec<RawWindowRule> = {
            #[derive(Deserialize)]
            struct RuleFile {
                rule: Vec<RawWindowRule>,
            }
            let file: RuleFile = toml::from_str(
                r##"
                [[rule]]
                app_id = "dashboard"
                output = "HDMI-A-1"
                column = 0
                row = 0

                [[rule]]
                app_id = "dashboard"
                row = 1
                "##,
            )
            .expect("rule fragment parses");
            file.rule
        };
        let rules = resolve_window_rules(raw, 3);

        let mut placement = WindowPlacement::default();
        for rule in &rules {
            if rule.matches(Some("dashboard"), None) {
                if rule.output.is_some() {
                    placement.output = rule.output.clone();
                }
                if rule.column.is_some() {
                    placement.column = rule.column;
                }
                if rule.row.is_some() {
                    placement.row = rule.row;
                }
            }
        }
        assert_eq!(placement.output, Some("HDMI-A-1".to_string()), "unnamed field keeps the earlier rule's value");
        assert_eq!(placement.column, Some(0), "unnamed field keeps the earlier rule's value");
        assert_eq!(placement.row, Some(1), "the later rule's named field wins");
    }

    #[test]
    fn an_out_of_range_column_is_reported_and_dropped_rather_than_clamped() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "dashboard"
            column = 5
            row = 0
            "##,
            3,
        );
        assert_eq!(rules[0].column, None, "an out-of-range column must not silently clamp");
        assert_eq!(rules[0].row, Some(0), "row is unaffected by the column check");
    }

    #[test]
    fn a_row_past_the_sanity_cap_is_reported_and_dropped() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "dashboard"
            column = 0
            row = 999
            "##,
            3,
        );
        assert_eq!(rules[0].column, Some(0), "column is unaffected by the row check");
        assert_eq!(rules[0].row, None, "a row far past any reasonable grid must not silently clamp");
    }

    #[test]
    fn an_in_range_column_and_row_both_survive_validation() {
        let rules = window_rules_from(
            r##"
            [[rule]]
            app_id = "dashboard"
            column = 2
            row = 4
            "##,
            3,
        );
        assert_eq!(rules[0].column, Some(2));
        assert_eq!(rules[0].row, Some(4));
    }

    // Regression: the wallpaper theme used to repaint every border after the
    // rules ran, so a lock-scoped rule's colour never reached the screen.
    #[test]
    fn rule_colour_wins_over_theme_colour() {
        let mut deco = DecorationConfig::default();
        let red = Color32F::new(1.0, 0.0, 0.0, 1.0);
        let themed = Color32F::new(0.1, 0.2, 0.9, 1.0);
        deco.rules.push(BorderRule {
            app_id: None,
            title: None,
            effects_locked: Some(true),
            active: StyleOverride { color: Some(red), ..Default::default() },
            inactive: StyleOverride { color: Some(red), ..Default::default() },
        });
        assert_eq!(deco.style_for_themed(None, None, true, true, Some(themed)).color, red);
        assert_eq!(deco.style_for_themed(None, None, false, true, Some(themed)).color, red);
        let unlocked = deco.style_for_themed(None, None, true, false, Some(themed)).color;
        assert_eq!((unlocked.r(), unlocked.g(), unlocked.b()), (themed.r(), themed.g(), themed.b()));
        assert_eq!(unlocked.a(), deco.active.color.a());
    }

    #[test]
    fn indicators_default_when_section_absent() {
        let text = r#"
            [layout]
            visible_columns = 3
            [keybinds]
        "#;
        let raw: RawConfig = toml::from_str(text).expect("parses without [indicators]");
        let cfg = Config::resolve(raw);
        assert!(cfg.indicators.enabled);
        assert_eq!(cfg.indicators.width, 2);
        assert_eq!(cfg.indicators.color, Color32F::new(1.0, 1.0, 1.0, 1.0));
    }

    #[test]
    fn indicators_custom_values_parse() {
        let text = r##"
            [layout]
            visible_columns = 3
            [keybinds]
            [indicators]
            enabled = false
            width = 4
            color = "#ff0000"
        "##;
        let raw: RawConfig = toml::from_str(text).expect("parses [indicators]");
        let cfg = Config::resolve(raw);
        assert!(!cfg.indicators.enabled);
        assert_eq!(cfg.indicators.width, 4);
        assert_eq!(cfg.indicators.color, Color32F::new(1.0, 0.0, 0.0, 1.0));
    }

// ---- bar (the cap) ----

fn bar_config(extra: &str) -> Config {
    let text = format!(
        r#"
        [layout]
        visible_columns = 3

        [keybinds]
        "Alt+h" = "RotateColumnsLeft"

        {extra}
        "#
    );
    let raw: RawConfig = toml::from_str(&text).expect("bar config parses");
    Config::resolve(raw)
}

#[test]
fn bar_is_off_by_default_and_reserves_nothing() {
    let cfg = bar_config("");
    assert!(!cfg.bar.enabled);
    assert_eq!(cfg.bar.insets_for("DP-3"), crate::bar_geometry::BarInsets::default());
}

#[test]
fn bar_default_shape_is_top_full_with_side_corners() {
    let cfg = bar_config("[bar]\nenabled = true");
    let d = &cfg.bar.defaults;
    assert_eq!(
        [d.top.mode, d.bottom.mode, d.left.mode, d.right.mode],
        [BarEdgeMode::Full, BarEdgeMode::None, BarEdgeMode::Corner, BarEdgeMode::Corner]
    );
    assert_eq!(d.inner_radius, None, "follows the windows unless set");
    assert_eq!(d.material.opacity, 1.0);
    assert_eq!(
        cfg.bar.insets_for("DP-3"),
        crate::bar_geometry::BarInsets { top: 32, bottom: 0, left: 0, right: 0 }
    );
}

#[test]
fn bar_parses_every_knob() {
    let cfg = bar_config(
        r##"
        [bar]
        enabled = true
        top = "Full"
        left = "Full"
        right = "Corner"
        left_thickness = 48
        right_lip_length = 9
        inner_radius = 14
        color = "#ff0000"
        opacity = 0.5
        backdrop_blur = true
        backdrop_tonemap = true
        refract = true
        "##,
    );
    let d = &cfg.bar.defaults;
    assert_eq!(d.left.thickness, 48);
    assert_eq!(d.right.mode, BarEdgeMode::Corner);
    assert_eq!(d.right.lip_length, Some(9));
    assert_eq!(d.inner_radius, Some(14));
    assert_eq!(d.color, Some(Color32F::new(1.0, 0.0, 0.0, 1.0)));
    assert_eq!(
        d.material,
        BarMaterial { opacity: 0.5, backdrop_tonemap: true, backdrop_blur: true, refract: true }
    );
    assert!(cfg.bar.wants_blur());
}

#[test]
fn bar_rings_parse_in_order_and_prune_when_empty() {
    let cfg = bar_config(
        r##"
        [bar]
        enabled = true
        [bar.modules.top]
        end = ["rings.usage", "rings.empty"]
        [bar.rings.usage]
        icon = "~/mark.svg"
        icon_color = "original"
        [[bar.rings.usage.ring]]
        exec = "outer"
        color = "#ff0000"
        [[bar.rings.usage.ring]]
        exec = "inner"
        [bar.rings.empty]
        ring_width = 3
        "##,
    );
    let rings = &cfg.bar.module_configs.rings;
    let usage = &rings["usage"];
    assert_eq!(usage.rings.iter().map(|r| r.exec.as_str()).collect::<Vec<_>>(), ["outer", "inner"]);
    assert_eq!(usage.icon_color, BarIconColor::Original);
    assert!(!rings.contains_key("empty"));
    assert_eq!(cfg.bar.defaults.modules.top.end, ["rings.usage"]);
}

#[test]
fn bar_output_override_inherits_unset_keys() {
    let cfg = bar_config(
        r#"
        [bar]
        enabled = true
        top_thickness = 40
        opacity = 0.9

        [bar.output."HDMI-A-1"]
        top = "None"
        bottom = "Full"
        bottom_thickness = 24
        "#,
    );
    let other = cfg.bar.for_output("DP-3");
    assert_eq!(other.top.mode, BarEdgeMode::Full);
    let hdmi = cfg.bar.for_output("HDMI-A-1");
    assert_eq!(hdmi.top.mode, BarEdgeMode::None);
    assert_eq!(hdmi.bottom.mode, BarEdgeMode::Full);
    assert_eq!(hdmi.bottom.thickness, 24);
    assert_eq!(hdmi.top.thickness, 40, "unset keys fall through to [bar]");
    assert_eq!(hdmi.material.opacity, 0.9);
    assert_eq!(
        cfg.bar.insets_for("HDMI-A-1"),
        crate::bar_geometry::BarInsets { top: 0, bottom: 24, left: 0, right: 0 }
    );
    assert_eq!(cfg.bar.insets_for("DP-3").top, 40);
}

#[test]
fn bar_corner_without_a_full_neighbour_becomes_none_with_a_warning() {
    let _ = take_config_diagnostics();
    let cfg = bar_config(
        r#"
        [bar]
        enabled = true
        top = "None"
        left = "Corner"
        right = "Full"
        bottom = "None"
        "#,
    );
    assert_eq!(cfg.bar.defaults.left.mode, BarEdgeMode::None);
    assert_eq!(cfg.bar.defaults.right.mode, BarEdgeMode::Full);
    let problems = take_config_diagnostics();
    assert!(
        problems.iter().any(|p| p.contains("left") && p.contains("Corner")),
        "expected a warning naming the left edge, got {problems:?}"
    );
}

#[test]
fn bar_override_warning_names_the_output() {
    let _ = take_config_diagnostics();
    let _ = bar_config(
        r#"
        [bar]
        enabled = true

        [bar.output."DP-1"]
        top = "None"
        "#,
    );
    let problems = take_config_diagnostics();
    assert!(problems.iter().any(|p| p.contains("DP-1")), "got {problems:?}");
}

#[test]
fn bar_unparseable_color_warns_and_falls_back_to_theme() {
    let _ = take_config_diagnostics();
    let cfg = bar_config("[bar]\nenabled = true\ncolor = \"not a color\"");
    assert_eq!(cfg.bar.defaults.color, None);
    assert!(take_config_diagnostics().iter().any(|p| p.contains("bar color")));
}

#[test]
fn bar_thickness_is_floored_and_opacity_clamped() {
    let cfg = bar_config("[bar]\nenabled = true\ntop_thickness = 0\nopacity = 7.0");
    assert_eq!(cfg.bar.defaults.top.thickness, 1);
    assert_eq!(cfg.bar.defaults.material.opacity, 1.0);
}

#[test]
fn bar_reservation_key_ignores_color_but_tracks_thickness_and_edges() {
    let a = bar_config("[bar]\nenabled = true");
    let recolored = bar_config("[bar]\nenabled = true\ncolor = \"#00ff00\"\nopacity = 0.5");
    assert_eq!(a.bar.reservation_key(), recolored.bar.reservation_key());
    let thicker = bar_config("[bar]\nenabled = true\ntop_thickness = 50");
    assert_ne!(a.bar.reservation_key(), thicker.bar.reservation_key());
    let moved = bar_config("[bar]\nenabled = true\ntop = \"None\"\nbottom = \"Full\"");
    assert_ne!(a.bar.reservation_key(), moved.bar.reservation_key());
    let override_changed = bar_config("[bar]\nenabled = true\n[bar.output.\"X\"]\nleft = \"Full\"");
    assert_ne!(a.bar.reservation_key(), override_changed.bar.reservation_key());
    let disabled = bar_config("");
    assert_ne!(a.bar.reservation_key(), disabled.bar.reservation_key());
}

#[test]
fn bar_reference_toml_parses_and_matches_the_defaults() {
    let text = include_str!("../config/default/bar.toml");
    let table: toml::Table = toml::from_str(text).expect("bar.toml parses");
    let raw: RawConfig = toml::from_str(&format!(
        "[layout]\nvisible_columns = 3\n[keybinds]\n\"Alt+h\" = \"RotateColumnsLeft\"\n{}",
        toml::to_string(&table).unwrap()
    ))
    .expect("bar.toml deserializes");
    let cfg = Config::resolve(raw);
    assert_eq!(cfg.bar.defaults, bar_config("").bar.defaults, "reference file documents the built-in defaults");
}

#[test]
fn bar_modules_default_to_a_clock_with_cpu_and_memory_on_top() {
    let cfg = bar_config("[bar]\nenabled = true");
    let m = &cfg.bar.defaults.modules;
    assert_eq!(m.top.center, ["clock"]);
    assert_eq!(m.top.end, ["cpu", "memory"]);
    assert!(m.top.start.is_empty());
    assert_eq!(m.left, BarSlots::default());
    assert_eq!(m.bottom, BarSlots::default());
}

#[test]
fn bar_module_lists_parse_per_edge_and_slot() {
    let cfg = bar_config(
        r#"
        [bar]
        enabled = true
        modules = { top = { start = ["cpu"], center = [], end = ["clock"] }, left = { center = ["clock"] } }
        "#,
    );
    let m = &cfg.bar.defaults.modules;
    assert_eq!(m.top, BarSlots { start: vec!["cpu".into()], center: vec![], end: vec!["clock".into()] });
    assert_eq!(m.left.center, ["clock"]);
    assert_eq!(m.bottom, BarSlots::default());
}

#[test]
fn bar_output_override_replaces_only_the_edges_it_names() {
    let cfg = bar_config(
        r#"
        [bar]
        enabled = true
        modules = { top = { center = ["clock"] }, left = { center = ["cpu"] } }
        [bar.output."DP-3".modules]
        top = { end = ["memory"] }
        "#,
    );
    let dp3 = &cfg.bar.for_output("DP-3").modules;
    assert_eq!(dp3.top, BarSlots { start: vec![], center: vec![], end: vec!["memory".into()] }, "replaced wholesale");
    assert_eq!(dp3.left.center, ["cpu"], "unnamed edges inherit");
    let other = &cfg.bar.for_output("HDMI-A-1").modules;
    assert_eq!(other.top.center, ["clock"]);
}

#[test]
fn bar_unknown_module_is_skipped_with_a_warning() {
    let _ = take_config_diagnostics();
    let cfg = bar_config("[bar]\nenabled = true\nmodules = { top = { center = [\"clock\", \"nope\"] } }");
    assert_eq!(cfg.bar.defaults.modules.top.center, ["clock"]);
    let problems = take_config_diagnostics();
    assert!(problems.iter().any(|p| p.contains("unknown module") && p.contains("nope")), "{problems:?}");
}

#[test]
fn bar_style_defaults_and_overrides() {
    let cfg = bar_config("[bar]\nenabled = true");
    let s = &cfg.bar.defaults.style;
    assert_eq!(s.font, None);
    assert_eq!(s.font_size, 14.0);
    assert_eq!((s.padding, s.spacing, s.edge_padding), (4.0, 6.0, 10.0));
    assert!(s.text_color.is_none() && s.accent.is_none() && s.pill.is_none());

    let cfg = bar_config(
        r##"
        [bar]
        enabled = true
        font = "Inter"
        font_size = 12
        padding = 2
        text_color = "#ff0000"
        accent = "#00ff00"
        pill_color = "#000000"
        pill_radius = 5
        [bar.output."DP-3"]
        font_size = 20
        "##,
    );
    let s = &cfg.bar.defaults.style;
    assert_eq!(s.font.as_deref(), Some("Inter"));
    assert_eq!(s.font_size, 12.0);
    assert_eq!(s.text_color, Some(Color32F::new(1.0, 0.0, 0.0, 1.0)));
    assert_eq!(s.accent, Some(Color32F::new(0.0, 1.0, 0.0, 1.0)));
    let pill = s.pill.expect("pill_color turns the pill on");
    assert_eq!((pill.radius, pill.padding), (5.0, 4.0));
    let dp3 = &cfg.bar.for_output("DP-3").style;
    assert_eq!(dp3.font_size, 20.0);
    assert_eq!(dp3.font.as_deref(), Some("Inter"), "inherits what it does not name");
}

#[test]
fn bar_style_rejects_nonsense_numbers_and_colors() {
    let _ = take_config_diagnostics();
    let cfg = bar_config("[bar]\nenabled = true\nfont_size = 0\nspacing = -3\ntext_color = \"blurple\"");
    let s = &cfg.bar.defaults.style;
    assert_eq!(s.font_size, 1.0, "clamped, never zero");
    assert_eq!(s.spacing, 0.0);
    assert!(s.text_color.is_none());
    assert!(take_config_diagnostics().iter().any(|p| p.contains("text_color")));
}

#[test]
fn bar_module_tables_parse_with_defaults() {
    let cfg = bar_config("[bar]\nenabled = true");
    let m = &cfg.bar.module_configs;
    assert_eq!(m.clock.format, "%A, %B %-d%o   %-I:%M %p");
    assert_eq!(m.cpu.interval_ms, 2000);
    assert_eq!(m.cpu.format, "\u{2699} {usage}%");
    assert_eq!(m.memory.format, "\u{25A6} {used}G");
    assert!(m.cpu.level_bar && m.memory.level_bar);

    let cfg = bar_config(
        "[bar]\nenabled = true\n[bar.clock]\nformat = \"%H:%M:%S\"\n[bar.cpu]\ninterval_ms = 10\nlevel_bar = false\n[bar.memory]\nformat = \"{percentage}%\"",
    );
    let m = &cfg.bar.module_configs;
    assert_eq!(m.clock.format, "%H:%M:%S");
    assert_eq!(m.cpu.interval_ms, 100, "floored so sampling cannot spin");
    assert!(!m.cpu.level_bar);
    assert_eq!(m.memory.format, "{percentage}%");
}

#[test]
fn bar_modules_do_not_change_what_a_reload_relayouts() {
    let a = bar_config("[bar]\nenabled = true");
    let b = bar_config("[bar]\nenabled = true\nmodules = { top = { center = [] } }\nfont_size = 30");
    assert_eq!(a.bar.reservation_key(), b.bar.reservation_key());
}

#[test]
fn bar_reference_file_matches_the_built_in_defaults() {
    let text = include_str!("../config/default/bar.toml");
    let table: toml::Table = toml::from_str(text).expect("bar.toml parses");
    let problems = config_loader::check_unknown_keys(&table, &config_loader::Provenance::new());
    assert!(problems.is_empty(), "{problems:?}");
    let reference = bar_config(text);
    let builtin = bar_config("");
    assert_eq!(reference.bar.defaults, builtin.bar.defaults);
    assert_eq!(reference.bar.module_configs, builtin.bar.module_configs);
}

#[test]
fn stacked_style_overrides_only_what_it_names() {
    let mut deco = DecorationConfig::default();
    deco.inactive.opacity = 0.8;
    deco.stacked_inactive = StyleOverride { glow_margin: Some(6), ..Default::default() };
    let plain = deco.style_for_stacked(None, None, false, false, None, false);
    let stacked = deco.style_for_stacked(None, None, false, false, None, true);
    assert_eq!(plain, deco.style_for(None, None, false, false));
    assert_eq!(stacked.glow_margin, 6);
    assert_eq!(stacked.opacity, 0.8);
    assert_eq!(stacked.color, plain.color);
    let focused = deco.style_for_stacked(None, None, true, false, None, true);
    assert_eq!(focused, deco.style_for(None, None, true, false));
}

// ---- per-device bindings and gestures ----

    fn bindings_cfg(extra: &str) -> Config {
        let text = format!("[layout]\nvisible_columns = 3\n{extra}");
        Config::resolve(toml::from_str(&text).expect("parses"))
    }

    fn facts(vendor: u16, product: u16, name: &'static str, profile: Option<&'static str>) -> crate::input_bindings::DeviceFacts<'static> {
        crate::input_bindings::DeviceFacts { ident: crate::remap::DeviceIdent { vendor, product, name }, profile }
    }

    fn action_of(cfg: &Config, device: Option<&crate::input_bindings::DeviceFacts>, mods: &ModifiersState, vmask: u64, key: &str) -> Option<NavAction> {
        let sym = keysym_from_name(key, KEYSYM_NO_FLAGS).raw();
        cfg.bindings.find_keybind(&cfg.keybinds, device, mods, vmask, sym).map(|kb| kb.action.clone())
    }

    #[test]
    fn a_device_binding_beats_the_global_one_and_other_devices_see_global() {
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "Alt+a" = "StackNext"
            "Alt+b" = "StackPrev"
            [keybinds.device."1532:0244"]
            "Alt+a" = "FocusWindowLeft"
        "#,
        );
        let alt = ModifiersState { alt: true, ..Default::default() };
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let other = facts(0x046d, 0xc52b, "Some Keyboard", None);
        assert!(matches!(action_of(&cfg, Some(&tartarus), &alt, 0, "a"), Some(NavAction::FocusWindowLeft)));
        assert!(matches!(action_of(&cfg, Some(&other), &alt, 0, "a"), Some(NavAction::StackNext)));
        assert!(matches!(action_of(&cfg, None, &alt, 0, "a"), Some(NavAction::StackNext)));
        assert!(matches!(action_of(&cfg, Some(&tartarus), &alt, 0, "b"), Some(NavAction::StackPrev)), "unshadowed global still applies");
    }

    #[test]
    fn device_selectors_rank_id_then_name_then_profile() {
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            [keybinds.device."Razer Tartarus V2"]
            "Alt+a" = "StackNext"
            "Alt+b" = "StackNext"
            "Alt+c" = "StackNext"
            [keybinds.device."name:tartarus"]
            "Alt+a" = "StackPrev"
            "Alt+b" = "StackPrev"
            [keybinds.device."1532:0244"]
            "Alt+a" = "FocusWindowLeft"
        "#,
        );
        let alt = ModifiersState { alt: true, ..Default::default() };
        let d = facts(0x1532, 0x0244, "Razer Tartarus V2", Some("Razer Tartarus V2"));
        assert!(matches!(action_of(&cfg, Some(&d), &alt, 0, "a"), Some(NavAction::FocusWindowLeft)));
        assert!(matches!(action_of(&cfg, Some(&d), &alt, 0, "b"), Some(NavAction::StackPrev)));
        assert!(matches!(action_of(&cfg, Some(&d), &alt, 0, "c"), Some(NavAction::StackNext)));
    }

    #[test]
    fn virtual_modifiers_must_match_exactly_in_chords() {
        let cfg = bindings_cfg(
            r#"
            [modifiers]
            "f17" = "M5"
            [keybinds]
            "M5+Alt+x" = "StackNext"
            "Alt+x" = "StackPrev"
        "#,
        );
        let alt = ModifiersState { alt: true, ..Default::default() };
        let m5 = 1u64 << cfg.bindings.mods.bit("M5").unwrap();
        assert!(matches!(action_of(&cfg, None, &alt, m5, "x"), Some(NavAction::StackNext)));
        assert!(matches!(action_of(&cfg, None, &alt, 0, "x"), Some(NavAction::StackPrev)));
    }

    #[test]
    fn bindings_take_a_description_without_disturbing_the_other_forms() {
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "Alt+a" = { action = "StackNext", description = "next in stack" }
            "Alt+b" = { action = ["StackNext", "FocusWindowRight"], description = "chain" }
            "Alt+c" = { action = { Spawn = "kitty" } }
            "Alt+d" = { Spawn = "kitty" }
            "Alt+e" = ["StackNext", "FocusWindowRight"]
            "Alt+f" = "StackNext"
        "#,
        );
        assert_eq!(cfg.keybinds.len(), 6);
        let by = |k: &str| {
            let sym = keysym_from_name(k, KEYSYM_NO_FLAGS).raw();
            cfg.keybinds.iter().find(|kb| kb.keysym == sym).unwrap()
        };
        assert_eq!(by("a").description.as_deref(), Some("next in stack"));
        assert_eq!((by("b").chain.len(), by("c").chain.len(), by("e").chain.len()), (2, 1, 2));
        assert!(by("d").description.is_none() && by("f").description.is_none());
    }

    #[test]
    fn depth_qualified_gestures_resolve_by_peak_and_need_an_axis() {
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "f19:Tap" = "StackNext"
            "f19:Tap@40" = "StackPrev"
            "f19:Tap@70" = "Quit"
            "f20:Tap@50" = "Quit"
        "#,
        );
        let none = ModifiersState::default();
        let code = |n: &str| crate::evdev_keys::key_code(n).unwrap();
        let name = |id: u32| cfg.bindings.gesture_chain(id).map(|c| c[0].clone());
        let (setup, tiers) = cfg.bindings.key_setup(None, code("f19"), &none, 0, &[], true).unwrap();
        assert!(setup.axis && !tiers.is_empty());
        assert!(matches!(tiers.select(crate::gesture::Gesture::Tap, 10).and_then(|(id, _)| name(id)), Some(NavAction::StackNext)));
        assert!(matches!(tiers.select(crate::gesture::Gesture::Tap, 55).and_then(|(id, _)| name(id)), Some(NavAction::StackPrev)));
        assert!(matches!(tiers.select(crate::gesture::Gesture::Tap, 90).and_then(|(id, _)| name(id)), Some(NavAction::Quit)));
        let (plain, no_tiers) = cfg.bindings.key_setup(None, code("f19"), &none, 0, &[], false).unwrap();
        assert!(no_tiers.is_empty() && !plain.axis);
        assert!(matches!(name(plain.tap.unwrap()), Some(NavAction::StackNext)), "without an axis only the plain binding exists");
        assert!(cfg.bindings.key_setup(None, code("f20"), &none, 0, &[], false).is_none(), "an @N-only key without an axis is not a gesture key");
        let (only, tiers) = cfg.bindings.key_setup(None, code("f20"), &none, 0, &[], true).unwrap();
        assert!(only.tap.is_some() && tiers.select(crate::gesture::Gesture::Tap, 20).is_none());
        assert!(tiers.select(crate::gesture::Gesture::Tap, 50).is_some());
    }

    #[test]
    fn gesture_bindings_resolve_with_device_precedence_and_per_key_timing() {
        let cfg = bindings_cfg(
            r#"
            [gestures]
            long_tap_ms = 300
            [gestures.key."f19"]
            double_tap_ms = 120
            [modifiers]
            "f17" = "M5"
            [keybinds]
            "f19:Tap" = "StackNext"
            "f19:LongTap" = "StackPrev"
            "M5+f19:Tap" = "FocusWindowLeft"
            [keybinds.device."1532:0244"]
            "f19:Tap" = "FocusWindowRight"
            "f19:DoubleTap" = "Quit"
        "#,
        );
        let none = ModifiersState::default();
        let code = crate::evdev_keys::key_code("f19").unwrap();
        let chain = |id: Option<u32>| id.and_then(|i| cfg.bindings.gesture_chain(i)).map(|c| c[0].clone());
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let on_device = cfg.bindings.key_cfg(Some(&tartarus), code, &none, 0).unwrap();
        assert!(matches!(chain(on_device.tap), Some(NavAction::FocusWindowRight)));
        assert!(matches!(chain(on_device.long_tap), Some(NavAction::StackPrev)), "falls through to global");
        assert!(matches!(chain(on_device.double_tap), Some(NavAction::Quit)));
        assert_eq!((on_device.long_tap_ms, on_device.double_tap_ms), (300, 120));
        let elsewhere = cfg.bindings.key_cfg(None, code, &none, 0).unwrap();
        assert!(matches!(chain(elsewhere.tap), Some(NavAction::StackNext)));
        assert!(elsewhere.double_tap.is_none(), "another device's gesture does not apply");
        let m5 = 1u64 << cfg.bindings.mods.bit("M5").unwrap();
        let held = cfg.bindings.key_cfg(None, code, &none, m5).unwrap();
        assert!(matches!(chain(held.tap), Some(NavAction::FocusWindowLeft)));
        let f17 = cfg.bindings.key_cfg(None, crate::evdev_keys::key_code("f17").unwrap(), &none, 0).unwrap();
        assert_eq!(f17.modifier, cfg.bindings.mods.bit("M5"));
        assert!(cfg.bindings.key_cfg(None, crate::evdev_keys::key_code("a").unwrap(), &none, 0).is_none(), "plain keys are never gesture keys");
    }

    #[test]
    fn a_bad_gesture_trigger_or_selector_drops_only_itself() {
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "Alt+a" = "StackNext"
            "f19:Hold" = "StackNext"
            [keybinds.device."zz:yy"]
            "Alt+b" = "StackNext"
        "#,
        );
        assert_eq!(cfg.keybinds.len(), 1);
        assert!(cfg.bindings.global_gestures.is_empty() && cfg.bindings.devices.is_empty());
    }

    fn kb_action(cfg: &Config, facts: Option<&crate::input_bindings::DeviceFacts>, key: &str) -> Option<NavAction> {
        let sym = keysym_from_name(key, KEYSYM_NO_FLAGS).raw();
        let alt = ModifiersState { alt: true, ..Default::default() };
        cfg.bindings.find_keybind(&cfg.keybinds, facts, &alt, 0, sym).map(|kb| kb.chain[0].clone())
    }

    fn activate(cfg: &mut Config, names: &[&str]) {
        let idx = names.iter().map(|n| cfg.bindings.layers().iter().position(|l| l.name == *n).unwrap()).collect();
        cfg.bindings.set_active_layers(idx);
    }

    #[test]
    fn layers_parse_and_beat_the_defaults_only_while_active() {
        let mut cfg = bindings_cfg(
            r#"
            [keybinds]
            "Alt+a" = "StackNext"
            "Alt+b" = "StackPrev"
            "Alt+z" = { ToggleLayer = "edit" }
            "Alt+y" = [{ EnableLayer = "edit" }, { DisableLayer = "game" }]
            [layer.game]
            passthrough = true
            when = [ { fullscreen = true, app_id = "steam" }, { title = "Doom" } ]
            [layer.game.keybinds]
            "Alt+a" = "Quit"
            [layer.edit]
            priority = 5
            [layer.edit.keybinds]
            "Alt+a" = "StackPrev"
            "Alt+c" = "Quit"
            [layer.edit.keybinds.device."1532:0244"]
            "Alt+a" = "FocusWindowLeft"
        "#,
        );
        let sorted: Vec<&str> = cfg.bindings.layers().iter().map(|l| l.name.as_str()).collect();
        assert_eq!(sorted, ["edit", "game"]);
        let game = &cfg.bindings.layers()[1];
        assert!(game.passthrough && game.when.len() == 2);
        assert!(matches!(kb_action(&cfg, None, "a"), Some(NavAction::StackNext)), "no layer active: defaults");
        assert!(matches!(kb_action(&cfg, None, "z"), Some(NavAction::ToggleLayer(n)) if n == "edit"));
        assert!(matches!(kb_action(&cfg, None, "y"), Some(NavAction::EnableLayer(n)) if n == "edit"));

        activate(&mut cfg, &["edit"]);
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        assert!(matches!(kb_action(&cfg, None, "a"), Some(NavAction::StackPrev)));
        assert!(matches!(kb_action(&cfg, Some(&tartarus), "a"), Some(NavAction::FocusWindowLeft)), "a layer's device table beats its own table");
        assert!(matches!(kb_action(&cfg, None, "b"), Some(NavAction::StackPrev)), "unbound in the layer: the defaults still apply");
        assert!(matches!(kb_action(&cfg, None, "c"), Some(NavAction::Quit)));

        activate(&mut cfg, &["game", "edit"]);
        assert!(matches!(kb_action(&cfg, None, "a"), Some(NavAction::Quit)), "earlier in the active list wins");
        assert!(kb_action(&cfg, None, "b").is_none(), "passthrough: unbound keys reach the client, not the defaults");
        assert!(kb_action(&cfg, None, "c").is_none(), "layers below a passthrough layer are skipped too");

        activate(&mut cfg, &["edit", "game"]);
        assert!(matches!(kb_action(&cfg, None, "c"), Some(NavAction::Quit)), "a higher layer is consulted before the barrier");
        assert!(kb_action(&cfg, None, "b").is_none());

        activate(&mut cfg, &[]);
        assert!(matches!(kb_action(&cfg, None, "a"), Some(NavAction::StackNext)));
    }

    #[test]
    fn a_passthrough_layer_drops_gesture_roles_and_pointer_bindings_it_does_not_declare() {
        let mut cfg = bindings_cfg(
            r#"
            [modifiers]
            "f17" = "M5"
            [keybinds]
            "f19:Tap" = "StackNext"
            "M5+ScrollUp" = "StackNext"
            [layer.raw]
            passthrough = true
            [layer.raw.keybinds]
            "f20:Tap" = "Quit"
            [layer.plain]
            [layer.plain.modifiers]
            "f18" = "M6"
        "#,
        );
        let code = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        let none = ModifiersState::default();
        assert!(cfg.bindings.is_gesture_key(code("f17")) && cfg.bindings.has_pointer());
        activate(&mut cfg, &["raw"]);
        assert!(!cfg.bindings.is_gesture_key(code("f17")) && !cfg.bindings.is_gesture_key(code("f19")));
        assert!(cfg.bindings.is_gesture_key(code("f20")), "the layer's own gesture key stays");
        assert!(!cfg.bindings.has_pointer());
        assert!(cfg.bindings.key_cfg(None, code("f17"), &none, 0).is_none());
        assert!(cfg.bindings.key_cfg(None, code("f19"), &none, 0).is_none());
        assert!(cfg.bindings.key_cfg(None, code("f20"), &none, 0).is_some_and(|c| c.tap.is_some()));
        let tap = cfg.bindings.key_cfg(None, code("f20"), &none, 0).unwrap().tap.unwrap();
        assert!(matches!(cfg.bindings.gesture_chain(tap), Some([NavAction::Quit])));

        activate(&mut cfg, &["plain"]);
        assert!(cfg.bindings.is_gesture_key(code("f17")) && cfg.bindings.is_gesture_key(code("f18")), "a non-passthrough layer adds roles");
        assert_eq!(cfg.bindings.modifier_for(None, code("f18")), cfg.bindings.mods.bit("M6"));
        assert!(cfg.bindings.has_pointer());
    }

    #[test]
    fn layer_remaps_stack_over_the_global_one_even_under_passthrough() {
        let mut cfg = bindings_cfg(
            r#"
            [keybinds]
            [remap.global]
            "capslock" = "esc"
            [layer.swap]
            passthrough = true
            [layer.swap.remap.global]
            "a" = "b"
        "#,
        );
        let code = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        assert!(!cfg.bindings.layer_remap_active());
        activate(&mut cfg, &["swap"]);
        assert!(cfg.bindings.layer_remap_active());
        let resolve = |k: &str| cfg.bindings.resolve_remap(&cfg.remap, None, code(k));
        assert_eq!(resolve("a"), code("b"));
        assert_eq!(resolve("capslock"), code("esc"), "the base remap still applies");
        assert_eq!(resolve("z"), code("z"));
    }

    #[test]
    fn window_matchers_share_the_decoration_rule_semantics_and_add_fullscreen() {
        use crate::config::{WindowFacts, WindowMatcher};
        let facts = |app: Option<&'static str>, title: Option<&'static str>, locked, fullscreen| WindowFacts { app_id: app, title, effects_locked: locked, fullscreen };
        let m = WindowMatcher { app_id: Some("STEAM".into()), fullscreen: Some(true), ..Default::default() };
        assert!(m.matches(&facts(Some("steam_app_123"), None, false, true)), "substring, case-insensitive");
        assert!(!m.matches(&facts(Some("steam_app_123"), None, false, false)));
        assert!(!m.matches(&facts(None, None, false, true)), "a set app_id needs an app id");
        assert!(WindowMatcher::default().matches(&facts(None, None, false, false)), "no fields: every window");
        let locked = WindowMatcher { effects_locked: Some(true), ..Default::default() };
        assert!(locked.matches(&facts(None, None, true, false)) && !locked.matches(&facts(None, None, false, false)));
    }

    fn pointer_chain_of(cfg: &Config, device: Option<&crate::input_bindings::DeviceFacts>, mods: &ModifiersState, vmask: u64, trigger: crate::pointer_bindings::PointerTrigger) -> Option<NavAction> {
        cfg.bindings.find_pointer(device, trigger, mods, vmask).map(|b| b.chain[0].clone())
    }

    #[test]
    fn pointer_bindings_resolve_with_device_precedence_and_exact_modifiers() {
        use crate::pointer_bindings::{PointerTrigger, ScrollDirection, BTN_MIDDLE};
        let cfg = bindings_cfg(
            r#"
            [modifiers]
            "f17" = "M5"
            [keybinds]
            "M5+ScrollDown" = "StackNextWrapping"
            "M5+ScrollUp" = ["StackPrevWrapping", "FocusWindowLeft"]
            "Super+Middle" = "ToggleMaximize"
            "M5+LeftDrag" = "SwapWindow"
            "Alt+Left" = "FocusWindowLeft"
            [keybinds.device."1532:0244"]
            "M5+ScrollDown" = "StackNext"
        "#,
        );
        let none = ModifiersState::default();
        let logo = ModifiersState { logo: true, ..Default::default() };
        let m5 = 1u64 << cfg.bindings.mods.bit("M5").unwrap();
        let down = PointerTrigger::Scroll(ScrollDirection::Down);
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let other = facts(0x046d, 0xc52b, "Some Mouse", None);
        assert!(matches!(pointer_chain_of(&cfg, Some(&other), &none, m5, down), Some(NavAction::StackNextWrapping)));
        assert!(matches!(pointer_chain_of(&cfg, Some(&tartarus), &none, m5, down), Some(NavAction::StackNext)));
        assert!(pointer_chain_of(&cfg, None, &none, 0, down).is_none(), "virtual modifier required");
        assert!(pointer_chain_of(&cfg, None, &logo, m5, down).is_none(), "modifiers match exactly");
        assert!(matches!(pointer_chain_of(&cfg, None, &logo, 0, PointerTrigger::Click(BTN_MIDDLE)), Some(NavAction::ToggleMaximize)));
        assert!(matches!(pointer_chain_of(&cfg, None, &none, m5, PointerTrigger::Drag(0x110)), Some(NavAction::SwapWindow)));
        assert_eq!(cfg.bindings.global_pointer.iter().find(|b| b.chain.len() == 2).map(|b| b.chain.len()), Some(2));
        let alt = ModifiersState { alt: true, ..Default::default() };
        assert!(matches!(action_of(&cfg, None, &alt, 0, "Left"), Some(NavAction::FocusWindowLeft)), "Left is still the arrow key");
        assert!(cfg.bindings.has_pointer());
        assert!(!bindings_cfg("[keybinds]\n\"Alt+a\" = \"StackNext\"\n").bindings.has_pointer());
    }

    #[test]
    fn drag_actions_and_drag_triggers_must_pair_up() {
        take_config_diagnostics();
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "Super+LeftDrag" = "StackNext"
            "Super+RightDrag" = "MoveWindow"
            "Super+Middle" = "SwapWindow"
        "#,
        );
        let problems = take_config_diagnostics();
        assert_eq!(cfg.bindings.global_pointer.len(), 2, "the drag trigger with no drag action is dropped");
        assert!(problems.iter().any(|p| p.contains("needs SwapWindow or MoveWindow")), "{problems:?}");
        assert!(problems.iter().any(|p| p.contains("only work on a drag trigger")), "{problems:?}");
    }

    #[test]
    fn per_device_modifiers_follow_the_keybind_precedence() {
        let cfg = bindings_cfg(
            r#"
            [modifiers]
            "f17" = "M5"
            "f18" = "M6"
            [modifiers.device."1532:0244"]
            "f17" = "M7"
            [modifiers.device."name:tartarus"]
            "f17" = "M8"
            "f19" = "M5"
            [keybinds]
        "#,
        );
        let f = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        let bit = |n: &str| cfg.bindings.mods.bit(n);
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let named = facts(0x1532, 0x9999, "Razer Tartarus Other", None);
        let other = facts(0x046d, 0xc52b, "Some Keyboard", None);
        assert_eq!(cfg.bindings.modifier_for(Some(&tartarus), f("f17")), bit("M7"), "id table beats name table and global");
        assert_eq!(cfg.bindings.modifier_for(Some(&named), f("f17")), bit("M8"), "name table beats global");
        assert_eq!(cfg.bindings.modifier_for(Some(&other), f("f17")), bit("M5"), "global elsewhere");
        assert_eq!(cfg.bindings.modifier_for(Some(&tartarus), f("f18")), bit("M6"), "unshadowed global role still applies");
        assert_eq!(cfg.bindings.modifier_for(Some(&other), f("f19")), None, "a device-only role stays on its device");
        assert_eq!(cfg.bindings.modifier_for(Some(&named), f("f19")), bit("M5"));
        assert!(cfg.bindings.is_gesture_key(f("f19")), "the cheap pre-check sees device-only roles");
        assert!(bit("M7").is_some() && bit("M8").is_some(), "names declared only per device are usable");
    }

    #[test]
    fn a_plain_chord_on_a_gesture_key_is_warned_about() {
        take_config_diagnostics();
        bindings_cfg(
            r#"
            [modifiers]
            "f17" = "M5"
            [keybinds]
            "Alt+F17" = "StackNext"
            "Alt+F18" = "StackNext"
            "F19:Tap" = "StackNext"
            "F19" = "StackPrev"
            [keybinds.device."1532:0244"]
            "Alt+F17" = "StackNext"
            "F20" = "StackNext"
        "#,
        );
        let problems = take_config_diagnostics();
        let shadowed: Vec<&String> = problems.iter().filter(|p| p.contains("never consulted")).collect();
        assert_eq!(shadowed.len(), 3, "{problems:?}");
        assert!(shadowed.iter().any(|p| p.contains("'Alt+F17'") && p.starts_with("keybinds:")));
        assert!(shadowed.iter().any(|p| p.contains("'F19'")));
        assert!(shadowed.iter().any(|p| p.contains("'Alt+F17'") && p.contains("1532:0244")));
    }

    #[test]
    fn scroll_distance_defaults_and_overrides() {
        assert_eq!(bindings_cfg("[keybinds]\n").bindings.timing.scroll_distance, 30);
        assert_eq!(bindings_cfg("[gestures]\nscroll_distance = 45\n[keybinds]\n").bindings.timing.scroll_distance, 45);
    }

    #[test]
    fn a_layer_when_entry_with_no_fields_is_rejected_but_its_siblings_stay() {
        let _ = take_config_diagnostics();
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            [layer.a]
            when = [ { }, { fullscreen = true } ]
            [layer.b]
            when = [ { } ]
        "#,
        );
        let problems = take_config_diagnostics();
        assert_eq!(problems.iter().filter(|p| p.contains("no fields")).count(), 2, "{problems:?}");
        let by = |n: &str| cfg.bindings.layers().iter().find(|l| l.name == n).unwrap();
        assert_eq!(by("a").when.len(), 1);
        assert!(by("b").when.is_empty(), "all entries rejected: manual only, never always-on");
    }

    #[test]
    fn emit_key_parses_in_a_binding_and_a_bad_one_drops_the_bind() {
        let _ = take_config_diagnostics();
        let cfg = bindings_cfg(
            r#"
            [keybinds]
            "Alt+a" = { EmitKey = "Control+x" }
            "Alt+b" = { EmitKey = "Control+nosuchkey" }
            "f19:Tap" = [{ EmitKey = "grave" }, "NoOp"]
        "#,
        );
        let problems = take_config_diagnostics();
        assert_eq!(problems.iter().filter(|p| p.contains("EmitKey")).count(), 1, "{problems:?}");
        assert!(matches!(kb_action(&cfg, None, "a"), Some(NavAction::EmitKey(t)) if t == "Control+x"));
        assert!(kb_action(&cfg, None, "b").is_none());
        assert_eq!(cfg.bindings.global_gestures.len(), 1);
    }

    #[test]
    fn device_control_parses_every_value_shape_and_a_miscased_keyword_drops_the_bind() {
        let _ = take_config_diagnostics();
        let cfg = bindings_cfg(
            r##"
            [keybinds]
            "Alt+a" = { DeviceControl = { device = "tartarus_pro", control = "analog_mode", value = "Toggle" } }
            "Alt+b" = { DeviceControl = { device = "m", control = "dpi", value = 800 } }
            "Alt+c" = { DeviceControl = { device = "m", control = "on", value = true } }
            "Alt+d" = { DeviceControl = { device = "m", control = "keys", value = { tab = "#ff0000" } } }
            "Alt+e" = { DeviceControl = { device = "m", control = "dpi", value = "next" } }
            "Alt+f" = [{ DeviceControl = { device = "m", control = "dpi", value = "Next" } }, "NoOp"]
        "##,
        );
        let problems = take_config_diagnostics();
        assert_eq!(problems.iter().filter(|p| p.contains("DeviceControl")).count(), 1, "{problems:?}");
        let value = |key| match kb_action(&cfg, None, key) {
            Some(NavAction::DeviceControl { value, .. }) => value,
            other => panic!("{key}: {other:?}"),
        };
        assert_eq!(value("a"), serde_json::json!("Toggle"));
        assert_eq!(value("b"), serde_json::json!(800));
        assert_eq!(value("c"), serde_json::json!(true));
        assert_eq!(value("d"), serde_json::json!({"tab": "#ff0000"}));
        assert!(kb_action(&cfg, None, "e").is_none());
        let written = toml::Value::try_from(NavAction::DeviceControl { device: "m".into(), control: "dpi".into(), value: serde_json::json!(800) });
        assert!(written.is_ok(), "{written:?}");
    }

    #[test]
    fn gesture_timing_by_device_sits_between_the_global_value_and_a_per_key_override() {
        let cfg = bindings_cfg(
            r#"
            [gestures]
            long_tap_ms = 250
            [gestures.device."1532:0244"]
            long_tap_ms = 220
            [gestures.key."f19"]
            long_tap_ms = 400
            [keybinds]
        "#,
        );
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let mouse = facts(0x1b1c, 0x2b00, "Corsair", None);
        let t = &cfg.bindings.timing;
        let code = |n: &str| crate::evdev_keys::key_code(n).unwrap();
        assert_eq!(t.for_key(Some(&tartarus), code("a")), (220, 200));
        assert_eq!(t.for_key(Some(&mouse), code("a")), (250, 200));
        assert_eq!(t.for_key(None, code("a")), (250, 200));
        assert_eq!(t.for_key(Some(&tartarus), code("f19")).0, 400);
    }

    #[test]
    fn typing_keys_resolve_with_device_precedence_defaults_and_opt_outs() {
        use crate::typing::{TypingKind, TypingTiming};
        let cfg = bindings_cfg(
            r#"
            [typing]
            streak_ms = 90
            [typing.global]
            a = { hold = "Shift" }
            e = { long = "esc", long_ms = 300 }
            [typing.device."1b1c:1b3e"]
            a = { hold = "Alt", tapping_term_ms = 200 }
            e = {}
            [layer.game]
            passthrough = true
            [layer.game.typing.global]
            a = {}
            [keybinds]
        "#,
        );
        let f = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        let kb = facts(0x1b1c, 0x1b3e, "Corsair K70", None);
        let other = facts(0x046d, 0xc52b, "Some Keyboard", None);
        assert!(cfg.bindings.has_typing());
        let a = cfg.bindings.typing_key(Some(&other), f("a")).unwrap();
        assert_eq!((a.kind, a.term_ms, a.streak_ms), (TypingKind::HoldTap { hold: 42 }, 150, 90));
        let a = cfg.bindings.typing_key(Some(&kb), f("a")).unwrap();
        assert_eq!((a.kind, a.term_ms), (TypingKind::HoldTap { hold: 56 }, 200));
        let e = cfg.bindings.typing_key(Some(&other), f("e")).unwrap();
        assert_eq!(e.term_ms, 300);
        assert!(matches!(e.kind, TypingKind::Long { .. }));
        assert!(cfg.bindings.typing_key(Some(&kb), f("e")).is_none(), "{{}} opts a key out under a device table");
        assert!(cfg.bindings.typing_key(Some(&other), f("z")).is_none());
        assert_eq!(cfg.bindings.typing_timing, TypingTiming { streak_ms: 90, ..TypingTiming::default() });
    }

    #[test]
    fn a_passthrough_layer_switches_typing_keys_off() {
        let mut cfg = bindings_cfg(
            r#"
            [typing.global]
            a = { hold = "Shift" }
            [layer.game]
            passthrough = true
            [keybinds]
        "#,
        );
        let a = crate::evdev_keys::key_code("a").unwrap();
        assert!(cfg.bindings.typing_key(None, a).is_some());
        cfg.bindings.set_active_layers(vec![0]);
        assert!(cfg.bindings.typing_key(None, a).is_none());
        assert!(!cfg.bindings.has_typing());
    }

    #[test]
    fn typing_problems_are_reported_and_bad_keys_dropped() {
        let _ = take_config_diagnostics();
        let cfg = bindings_cfg(
            r#"
            [typing.global]
            a = { hold = "Shift", long = "x" }
            b = { hold = "nonsense" }
            c = { long = "Control+nonsense" }
            nonsense = { hold = "Shift" }
            d = { hold = "Ctrl" }
            [keybinds]
        "#,
        );
        let problems = take_config_diagnostics();
        assert_eq!(problems.len(), 4, "{problems:?}");
        let f = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        assert!(cfg.bindings.typing_key(None, f("a")).is_none());
        assert!(cfg.bindings.typing_key(None, f("d")).is_some());
    }

    #[test]
    fn a_modifier_role_can_assert_a_real_modifier() {
        let cfg = bindings_cfg(
            r#"
            [modifiers]
            "5" = { name = "M5", also = "Super" }
            "6" = "M6"
            [modifiers.device."1532:0244"]
            "5" = { name = "M5", also = "Alt" }
            [keybinds]
        "#,
        );
        let f = |k: &str| crate::evdev_keys::key_code(k).unwrap();
        let tartarus = facts(0x1532, 0x0244, "Razer Tartarus V2", None);
        let other = facts(0x046d, 0xc52b, "Some Keyboard", None);
        let bit = cfg.bindings.mods.bit("M5").unwrap();
        assert_eq!(cfg.bindings.modifier_role(Some(&other), f("5")), Some((bit, Some(125))));
        assert_eq!(cfg.bindings.modifier_role(Some(&tartarus), f("5")), Some((bit, Some(56))));
        assert_eq!(cfg.bindings.modifier_role(Some(&other), f("6")).map(|r| r.1), Some(None));
        let key = cfg.bindings.key_cfg(Some(&other), f("5"), &Default::default(), 0).unwrap();
        assert_eq!((key.modifier, key.also), (Some(bit), Some(125)));
    }

    #[test]
    fn also_views_accept_either_spelling() {
        use crate::input_bindings::InputBindings;
        let mods = smithay::input::keyboard::ModifiersState { logo: true, ..Default::default() };
        let views = InputBindings::mod_views(&mods, 1 << 3, &[(3, 125)]);
        assert_eq!(views.len(), 3);
        assert!(views.iter().any(|(m, v)| m.logo && *v == 1 << 3), "as held");
        assert!(views.iter().any(|(m, v)| !m.logo && *v == 1 << 3), "M5+x");
        assert!(views.iter().any(|(m, v)| m.logo && *v == 0), "Super+x");
        assert_eq!(InputBindings::mod_views(&mods, 0, &[]).len(), 1);
    }

    #[test]
    fn learn_table_overrides_defaults_and_bad_values_fall_back() {
        let _ = take_config_diagnostics();
        let text = "[layout]\nvisible_columns = 3\n[keybinds]\n[learn]\nwidth = 0.5\nmax_rows = 1\nhighlight_color = \"#ff0000\"\npanel_color = \"bogus\"\noutput = \"All\"\n";
        let cfg = Config::resolve(toml::from_str::<RawConfig>(text).expect("parses"));
        assert_eq!(cfg.learn.width, 0.5);
        assert_eq!(cfg.learn.max_rows, 3, "a list needs a few rows");
        assert_eq!(cfg.learn.output, LearnOutput::All);
        assert!(matches!(cfg.learn.highlight_color, LearnColor::Palette(BarPaletteColor::Fixed(_))));
        assert_eq!(cfg.learn.panel_color, LearnColor::Surface);
        assert!(take_config_diagnostics().iter().any(|m| m.contains("learn.panel_color")));
        assert_eq!(Config::resolve(default_raw_config()).learn, LearnConfig::default());
    }

    /// Set RUBIX_TEST_CONFIG_DIR to a real config directory to check that it
    /// loads without a single problem; skipped otherwise.
    #[test]
    fn a_real_config_directory_loads_clean() {
        let Ok(dir) = std::env::var("RUBIX_TEST_CONFIG_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let _ = take_config_diagnostics();
        let files = config_loader::discover_config_files(&dir);
        assert!(!files.is_empty(), "no *.toml under {dir:?}");
        let (table, prov) = config_loader::merge_all(&dir, &files).expect("merges");
        for msg in config_loader::check_unknown_keys(&table, &prov) {
            note_config_problem(msg);
        }
        let raw = config_loader::deserialize_merged(table).expect("deserializes");
        let cfg = Config::resolve(raw);
        let problems = take_config_diagnostics();
        println!(
            "real config: {} files, {} chords, {} device tables, {} layers: {:?}",
            files.len(),
            cfg.keybinds.len(),
            cfg.bindings.devices.len(),
            cfg.bindings.layers().len(),
            cfg.bindings.layers().iter().map(|l| &l.name).collect::<Vec<_>>(),
        );
        assert!(problems.is_empty(), "{problems:#?}");
    }

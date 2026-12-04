//! Multi-file TOML config discovery and merge.
//!
//! Rubix's config directory (`~/.config/rubix`, itself typically a stow
//! symlink into the dotfiles repo) is walked recursively for config files,
//! which are parsed and deep-merged at the `toml::Table` level before being
//! deserialized into `RawConfig` exactly once. See `config.rs`'s `load` and
//! `reload` for how this plugs in.
//!
//! Deserializing once (rather than per-file, then merging structs) is
//! deliberate: it keeps `RawConfig`'s `#[serde(default)]` attributes and
//! every test that already exercises it authoritative, instead of requiring
//! every field to become `Option` and hand-writing struct-level merge logic.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::RawConfig;

/// Extensions the discovery walk picks up. A slice (not a single constant)
/// so a future extension (e.g. a `.lua` scripting-layer config) can be added
/// here without redesigning the walker itself.
const CONFIG_EXTENSIONS: &[&str] = &["toml"];

pub(super) fn has_config_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| CONFIG_EXTENSIONS.contains(&e))
}

/// Recursively find every config file under `root`, returned as paths
/// relative to `root`, sorted bytewise by that relative path.
///
/// Bytewise, not `Path`'s own `Ord` and not locale-collated: the order is
/// semantically load-bearing (see [`merge_all`]'s array-of-tables
/// concatenation), so it must be deterministic and locale-independent.
///
/// Symlinks are followed -- `~/.config/rubix` is itself typically a stow
/// symlink into the dotfiles repo, so a walker that refuses symlinks would
/// find nothing at all -- with cycle detection via the canonicalised real
/// paths of the *current descent's ancestors* (not every directory visited
/// anywhere in the tree: two sibling symlinks that happen to point at the
/// same real directory are not a cycle, and both must still be walked).
pub(super) fn discover_config_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut ancestors = Vec::new();
    if let Ok(real_root) = root.canonicalize() {
        ancestors.push(real_root);
    }
    walk(root, root, &mut found, &mut ancestors);
    found.sort_by(|a, b| path_bytes(a).cmp(path_bytes(b)));
    found
}

fn path_bytes(path: &Path) -> &[u8] {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes()
}

fn walk(root: &Path, dir: &Path, found: &mut Vec<PathBuf>, ancestors: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        // `metadata` (not `symlink_metadata`) follows symlinks, so a
        // symlinked file or directory is treated as whatever it points to.
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            // Device profiles (`devices/*.toml`) are data, not config: see device_profile.rs.
            if dir == root && path.file_name().is_some_and(|n| n == "devices") {
                continue;
            }
            let Ok(real) = path.canonicalize() else { continue };
            if ancestors.contains(&real) {
                continue; // this directory is its own ancestor via a symlink -- cycle
            }
            ancestors.push(real);
            walk(root, &path, found, ancestors);
            ancestors.pop();
        } else if meta.is_file() && has_config_extension(&path) && let Ok(rel) = path.strip_prefix(root) {
            found.push(rel.to_path_buf());
        }
    }
}

/// Key path (dotted, with `[i]` segments for array-of-tables entries) -> the
/// file that supplied it. Lets both the conflict error and the unknown-key
/// report name an actual file instead of just a key.
pub(super) type Provenance = HashMap<String, PathBuf>;

/// Everything that can go wrong loading/merging the config tree, each naming
/// the offending file(s) so the caller can report exactly what to fix.
#[derive(Debug)]
pub(super) enum LoadError {
    NoFiles,
    Io { file: PathBuf, error: std::io::Error },
    Parse { file: PathBuf, error: toml::de::Error },
    Conflict { key: String, first: PathBuf, second: PathBuf },
    Deserialize(toml::de::Error),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::NoFiles => write!(f, "no config files found"),
            LoadError::Io { file, error } => write!(f, "failed to read {} ({error})", file.display()),
            LoadError::Parse { file, error } => write!(f, "failed to parse {} ({error})", file.display()),
            LoadError::Conflict { key, first, second } => write!(
                f,
                "config key '{key}' is set in both {} and {}",
                first.display(),
                second.display()
            ),
            LoadError::Deserialize(error) => write!(f, "merged config does not match schema ({error})"),
        }
    }
}

/// Parse every file in `files` (relative to `root`, in the order given -- the
/// caller is responsible for having sorted it, see [`discover_config_files`])
/// and deep-merge them into one `toml::Table`, alongside a [`Provenance`] map
/// recording which file supplied each key path.
///
/// Merge semantics, in order of precedence:
/// - tables merge recursively;
/// - arrays of tables (`[[decoration.rule]]`, `[[output]]`) concatenate,
///   earlier-sorted files first -- load-bearing, since rule/output order is
///   documented as applying in file order;
/// - anything else two files both set (a scalar, or the same key as
///   incompatible types) is a hard error naming both files. Silent
///   last-wins is deliberately not supported.
pub(super) fn merge_all(root: &Path, files: &[PathBuf]) -> Result<(toml::Table, Provenance), LoadError> {
    if files.is_empty() {
        return Err(LoadError::NoFiles);
    }
    let mut acc = toml::Table::new();
    let mut prov = Provenance::new();
    for rel in files {
        let full = root.join(rel);
        let text = std::fs::read_to_string(&full).map_err(|e| LoadError::Io { file: rel.clone(), error: e })?;
        let table: toml::Table =
            toml::from_str(&text).map_err(|e| LoadError::Parse { file: rel.clone(), error: e })?;
        merge_into(&mut acc, &mut prov, table, rel, &mut Vec::new())?;
    }
    Ok((acc, prov))
}

/// Merge already-parsed tables, labelled by the name they should be reported
/// under. Used for the built-in defaults, which are embedded rather than read
/// from disk -- concatenating their text instead would be wrong, since a bare
/// top-level key following another file's `[section]` header silently parses
/// as a member of that section.
pub(super) fn merge_parsed(
    parts: &[(&str, toml::Table)],
) -> Result<(toml::Table, Provenance), LoadError> {
    let mut acc = toml::Table::new();
    let mut prov = Provenance::new();
    for (name, table) in parts {
        let rel = PathBuf::from(name);
        merge_into(&mut acc, &mut prov, table.clone(), &rel, &mut Vec::new())?;
    }
    Ok((acc, prov))
}

fn merge_into(
    acc: &mut toml::Table,
    prov: &mut Provenance,
    incoming: toml::Table,
    file: &Path,
    path: &mut Vec<String>,
) -> Result<(), LoadError> {
    for (k, v) in incoming {
        path.push(k.clone());
        let key_path = path.join(".");
        match acc.remove(&k) {
            None => {
                record_provenance(&v, prov, path, file);
                acc.insert(k, v);
            }
            Some(toml::Value::Table(mut existing_table)) => {
                let Some(incoming_table) = as_table(v) else {
                    let first = prov.get(&key_path).cloned().unwrap_or_else(|| file.to_path_buf());
                    path.pop();
                    return Err(LoadError::Conflict { key: key_path, first, second: file.to_path_buf() });
                };
                merge_into(&mut existing_table, prov, incoming_table, file, path)?;
                acc.insert(k, toml::Value::Table(existing_table));
            }
            Some(toml::Value::Array(mut existing_arr)) if is_table_array_compatible(&existing_arr) => {
                match v {
                    toml::Value::Array(incoming_arr) if is_table_array_compatible(&incoming_arr) => {
                        let start = existing_arr.len();
                        for (i, item) in incoming_arr.into_iter().enumerate() {
                            let mut ipath = path.clone();
                            ipath.push(format!("[{}]", start + i));
                            record_provenance(&item, prov, &ipath, file);
                            existing_arr.push(item);
                        }
                        acc.insert(k, toml::Value::Array(existing_arr));
                    }
                    _ => {
                        let first = prov.get(&key_path).cloned().unwrap_or_else(|| file.to_path_buf());
                        path.pop();
                        return Err(LoadError::Conflict { key: key_path, first, second: file.to_path_buf() });
                    }
                }
            }
            Some(_existing) => {
                let first = prov.get(&key_path).cloned().unwrap_or_else(|| file.to_path_buf());
                path.pop();
                return Err(LoadError::Conflict { key: key_path, first, second: file.to_path_buf() });
            }
        }
        path.pop();
    }
    Ok(())
}

fn as_table(v: toml::Value) -> Option<toml::Table> {
    match v {
        toml::Value::Table(t) => Some(t),
        _ => None,
    }
}

/// Empty arrays count as compatible (vacuously) so an explicit `x = []` in
/// one file doesn't block a later file's `[[x]] ...` entries from
/// concatenating onto it.
fn is_table_array_compatible(arr: &[toml::Value]) -> bool {
    arr.iter().all(|v| matches!(v, toml::Value::Table(_)))
}

fn record_provenance(value: &toml::Value, prov: &mut Provenance, path: &[String], file: &Path) {
    prov.insert(path.join("."), file.to_path_buf());
    match value {
        toml::Value::Table(t) => {
            for (k, v) in t {
                let mut p = path.to_vec();
                p.push(k.clone());
                record_provenance(v, prov, &p, file);
            }
        }
        toml::Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                if matches!(v, toml::Value::Table(_)) {
                    let mut p = path.to_vec();
                    p.push(format!("[{i}]"));
                    record_provenance(v, prov, &p, file);
                }
            }
        }
        _ => {}
    }
}

/// Deserialize the merged table into `RawConfig` exactly once, so every
/// `#[serde(default)]` and existing test on `RawConfig` stays authoritative.
pub(super) fn deserialize_merged(table: toml::Table) -> Result<RawConfig, LoadError> {
    RawConfig::deserialize(toml::Value::Table(table)).map_err(LoadError::Deserialize)
}

// ---- unknown-key reporting ----

/// A minimal shadow of `RawConfig`'s shape, hand-kept in sync with it, used
/// only to name unrecognised keys (and the file that set them) without
/// making `RawConfig` itself do double duty as a schema description.
enum Schema {
    Table(&'static [(&'static str, Schema)]),
    ArrayOfTables(&'static [(&'static str, Schema)]),
    /// `[keybinds]`: a user-defined map (chord -> action), not a fixed set
    /// of keys -- its contents must never be reported as unknown.
    FreeForm,
    /// A table of named tables that all share one shape (`[bar.custom.<name>]`).
    Keyed(&'static [(&'static str, Schema)]),
    Leaf,
}

// These lists stand in for `#[serde(deny_unknown_fields)]`, which is
// deliberately absent (see `deserialize_merged`), and they are hand-maintained.
// Adding a field to a `Raw*` struct in `config.rs` without adding it here does
// not break the setting -- serde still reads it, and it works -- it just makes
// the compositor report "unknown config key" on every single load. A config
// that works while complaining about itself is a confusing thing to hand
// someone, and it shipped exactly that way once. `the_schema_matches_the_raw_
// structs` in the tests below now fails instead.
const RULE_SCHEMA: &[(&str, Schema)] = &[
    ("app_id", Schema::Leaf),
    ("title", Schema::Leaf),
    ("effects_locked", Schema::Leaf),
    ("active_color", Schema::Leaf),
    ("inactive_color", Schema::Leaf),
    ("active_luminance_nits", Schema::Leaf),
    ("inactive_luminance_nits", Schema::Leaf),
    ("active_glow_margin", Schema::Leaf),
    ("inactive_glow_margin", Schema::Leaf),
    ("glow_falloff", Schema::Leaf),
    ("active_opacity", Schema::Leaf),
    ("inactive_opacity", Schema::Leaf),
    ("active_backdrop_tonemap", Schema::Leaf),
    ("inactive_backdrop_tonemap", Schema::Leaf),
    ("active_backdrop_blur", Schema::Leaf),
    ("inactive_backdrop_blur", Schema::Leaf),
    ("active_refract", Schema::Leaf),
    ("inactive_refract", Schema::Leaf),
    ("active_effect", Schema::Leaf),
    ("inactive_effect", Schema::Leaf),
    ("effect_speed", Schema::Leaf),
    ("active_effect_luminance_nits", Schema::Leaf),
    ("inactive_effect_luminance_nits", Schema::Leaf),
    ("effect_depth", Schema::Leaf),
    ("effect_fps", Schema::Leaf),
    ("effect_settle_ms", Schema::Leaf),
    ("dash_length", Schema::Leaf),
    ("dash_gap", Schema::Leaf),
    ("focus_fade_ms", Schema::Leaf),
];

const WINDOW_RULE_SCHEMA: &[(&str, Schema)] = &[
    ("app_id", Schema::Leaf),
    ("title", Schema::Leaf),
    ("output", Schema::Leaf),
    ("column", Schema::Leaf),
    ("row", Schema::Leaf),
];

const OUTPUT_SCHEMA: &[(&str, Schema)] = &[
    ("name", Schema::Leaf),
    ("position", Schema::Leaf),
    ("mode", Schema::Leaf),
    ("primary", Schema::Leaf),
    ("transform", Schema::Leaf),
    ("hdr", Schema::Leaf),
    ("wallpaper", Schema::Leaf),
    ("visible_columns", Schema::Leaf),
];

const DECORATION_SCHEMA: &[(&str, Schema)] = &[
    ("border_width", Schema::Leaf),
    ("corner_radius", Schema::Leaf),
    ("active_color", Schema::Leaf),
    ("inactive_color", Schema::Leaf),
    ("active_luminance_nits", Schema::Leaf),
    ("inactive_luminance_nits", Schema::Leaf),
    ("active_glow_margin", Schema::Leaf),
    ("inactive_glow_margin", Schema::Leaf),
    ("glow_falloff", Schema::Leaf),
    ("active_opacity", Schema::Leaf),
    ("inactive_opacity", Schema::Leaf),
    ("obscured_opacity", Schema::Leaf),
    ("obscured_threshold", Schema::Leaf),
    ("active_backdrop_tonemap", Schema::Leaf),
    ("inactive_backdrop_tonemap", Schema::Leaf),
    ("active_backdrop_blur", Schema::Leaf),
    ("inactive_backdrop_blur", Schema::Leaf),
    ("backdrop_blur_radius", Schema::Leaf),
    ("backdrop_luminance_nits", Schema::Leaf),
    ("active_refract", Schema::Leaf),
    ("inactive_refract", Schema::Leaf),
    ("refract_strength", Schema::Leaf),
    ("refract_facet_size", Schema::Leaf),
    ("refract_dispersion", Schema::Leaf),
    ("active_effect", Schema::Leaf),
    ("inactive_effect", Schema::Leaf),
    ("effect_speed", Schema::Leaf),
    ("active_effect_luminance_nits", Schema::Leaf),
    ("inactive_effect_luminance_nits", Schema::Leaf),
    ("effect_depth", Schema::Leaf),
    ("effect_fps", Schema::Leaf),
    ("stacked_active_color", Schema::Leaf),
    ("stacked_active_luminance_nits", Schema::Leaf),
    ("stacked_active_glow_margin", Schema::Leaf),
    ("stacked_active_opacity", Schema::Leaf),
    ("stacked_active_backdrop_tonemap", Schema::Leaf),
    ("stacked_active_backdrop_blur", Schema::Leaf),
    ("stacked_active_refract", Schema::Leaf),
    ("stacked_active_effect", Schema::Leaf),
    ("stacked_active_effect_luminance_nits", Schema::Leaf),
    ("stacked_inactive_color", Schema::Leaf),
    ("stacked_inactive_luminance_nits", Schema::Leaf),
    ("stacked_inactive_glow_margin", Schema::Leaf),
    ("stacked_inactive_opacity", Schema::Leaf),
    ("stacked_inactive_backdrop_tonemap", Schema::Leaf),
    ("stacked_inactive_backdrop_blur", Schema::Leaf),
    ("stacked_inactive_refract", Schema::Leaf),
    ("stacked_inactive_effect", Schema::Leaf),
    ("stacked_inactive_effect_luminance_nits", Schema::Leaf),
    ("stacked_glow_falloff", Schema::Leaf),
    ("stacked_effect_speed", Schema::Leaf),
    ("stacked_effect_depth", Schema::Leaf),
    ("stacked_effect_fps", Schema::Leaf),
    ("effect_settle_ms", Schema::Leaf),
    ("dash_length", Schema::Leaf),
    ("dash_gap", Schema::Leaf),
    ("focus_fade_ms", Schema::Leaf),
    ("stacked_effect_settle_ms", Schema::Leaf),
    ("stacked_dash_length", Schema::Leaf),
    ("stacked_dash_gap", Schema::Leaf),
    ("stacked_focus_fade_ms", Schema::Leaf),
    ("sharing", Schema::Table(SHARING_SCHEMA)),
    ("focus_sweep", Schema::Table(FOCUS_SWEEP_SCHEMA)),
    ("rule", Schema::ArrayOfTables(RULE_SCHEMA)),
];

const SHARING_SCHEMA: &[(&str, Schema)] = &[
    ("color", Schema::Leaf),
    ("luminance_nits", Schema::Leaf),
    ("glow_margin", Schema::Leaf),
    ("glow_falloff", Schema::Leaf),
    ("effect", Schema::Leaf),
    ("effect_speed", Schema::Leaf),
    ("effect_luminance_nits", Schema::Leaf),
    ("effect_depth", Schema::Leaf),
    ("effect_fps", Schema::Leaf),
    ("dash_length", Schema::Leaf),
    ("dash_gap", Schema::Leaf),
    ("include_monitor_shares", Schema::Leaf),
];

const FOCUS_SWEEP_SCHEMA: &[(&str, Schema)] = &[
    ("enabled", Schema::Leaf),
    ("style", Schema::Leaf),
    ("duration_ms", Schema::Leaf),
    ("length", Schema::Leaf),
    ("color", Schema::Leaf),
    ("nits", Schema::Leaf),
    ("easing", Schema::Leaf),
    ("min_interval_ms", Schema::Leaf),
    ("handoff", Schema::Leaf),
    ("grow_ms", Schema::Leaf),
];

const WALLPAPER_SCHEMA: &[(&str, Schema)] = &[
    ("path", Schema::Leaf),
    ("mode", Schema::Leaf),
    ("luminance_scale", Schema::Leaf),
    ("interval_seconds", Schema::Leaf),
    ("shuffle", Schema::Leaf),
    ("sdr_reference_nits", Schema::Leaf),
];

const IDLE_SCHEMA: &[(&str, Schema)] = &[
    ("enabled", Schema::Leaf),
    ("screen_off_seconds", Schema::Leaf),
    ("inhibit_when_fullscreen", Schema::Leaf),
];
const FULLSCREEN_SCHEMA: &[(&str, Schema)] =
    &[("overlay_above", Schema::Leaf), ("above_namespaces", Schema::Leaf), ("sdr_mode", Schema::Leaf)];
const LOCK_SCHEMA: &[(&str, Schema)] = &[("color", Schema::Leaf), ("command", Schema::Leaf)];
const LAYOUT_SCHEMA: &[(&str, Schema)] =
    &[("visible_columns", Schema::Leaf), ("outer_gap", Schema::Leaf), ("inner_gap", Schema::Leaf)];
const ANIMATION_SCHEMA: &[(&str, Schema)] = &[
    ("duration_ms", Schema::Leaf),
    ("stack_switch", Schema::Leaf),
    ("stack_duration_ms", Schema::Leaf),
    ("stack_easing", Schema::Leaf),
    ("stack_perspective", Schema::Leaf),
    ("stack_dim", Schema::Leaf),
];
const INPUT_SCHEMA: &[(&str, Schema)] =
    &[("focus_follows_mouse", Schema::Leaf), ("mouse_follows_focus", Schema::Leaf)];
const REMAP_SCHEMA: &[(&str, Schema)] = &[("global", Schema::FreeForm), ("device", Schema::FreeForm)];
const LAYER_WHEN_SCHEMA: &[(&str, Schema)] = &[
    ("app_id", Schema::Leaf),
    ("title", Schema::Leaf),
    ("effects_locked", Schema::Leaf),
    ("fullscreen", Schema::Leaf),
];
const TYPING_TABLES_SCHEMA: &[(&str, Schema)] = &[("global", Schema::FreeForm), ("device", Schema::FreeForm)];
const TYPING_SCHEMA: &[(&str, Schema)] = &[
    ("tapping_term_ms", Schema::Leaf),
    ("long_ms", Schema::Leaf),
    ("streak_ms", Schema::Leaf),
    ("dwell_ms", Schema::Leaf),
    ("global", Schema::FreeForm),
    ("device", Schema::FreeForm),
];
const LAYER_SCHEMA: &[(&str, Schema)] = &[
    ("priority", Schema::Leaf),
    ("passthrough", Schema::Leaf),
    ("when", Schema::ArrayOfTables(LAYER_WHEN_SCHEMA)),
    ("keybinds", Schema::FreeForm),
    ("modifiers", Schema::FreeForm),
    ("typing", Schema::Table(TYPING_TABLES_SCHEMA)),
    ("remap", Schema::Table(REMAP_SCHEMA)),
];
const GESTURES_SCHEMA: &[(&str, Schema)] =
    &[("long_tap_ms", Schema::Leaf), ("double_tap_ms", Schema::Leaf), ("scroll_distance", Schema::Leaf), ("key", Schema::FreeForm), ("device", Schema::FreeForm)];
const ANALOG_SCHEMA: &[(&str, Schema)] = &[("hysteresis", Schema::Leaf), ("hold_ms", Schema::Leaf), ("key", Schema::FreeForm)];
const DIAGNOSTICS_SCHEMA: &[(&str, Schema)] = &[("config_errors", Schema::Leaf), ("watchdog_secs", Schema::Leaf)];
const THEME_SCHEMA: &[(&str, Schema)] = &[
    ("enable", Schema::Leaf),
    ("output_path", Schema::Leaf),
    ("on_change", Schema::Leaf),
    ("target_lc", Schema::Leaf),
    ("opacity", Schema::Leaf),
    ("backdrop_cap_nits", Schema::Leaf),
    ("backdrop_blurred", Schema::Leaf),
    ("apply_to_borders", Schema::Leaf),
];

const BAR_SLOTS_SCHEMA: &[(&str, Schema)] =
    &[("start", Schema::Leaf), ("center", Schema::Leaf), ("end", Schema::Leaf)];

const BAR_MODULES_SCHEMA: &[(&str, Schema)] = &[
    ("top", Schema::Table(BAR_SLOTS_SCHEMA)),
    ("bottom", Schema::Table(BAR_SLOTS_SCHEMA)),
    ("left", Schema::Table(BAR_SLOTS_SCHEMA)),
    ("right", Schema::Table(BAR_SLOTS_SCHEMA)),
];

const BAR_MENU_SCHEMA: &[(&str, Schema)] = &[
    ("label", Schema::Leaf),
    ("exec", Schema::Leaf),
    ("status", Schema::Leaf),
    ("exec_off", Schema::Leaf),
    ("separator", Schema::Leaf),
];

const BAR_VPN_SCHEMA: &[(&str, Schema)] = &[
    ("name", Schema::Leaf),
    ("status", Schema::Leaf),
    ("connect", Schema::Leaf),
    ("disconnect", Schema::Leaf),
    ("interface", Schema::Leaf),
];

const BAR_CLOCK_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),("format", Schema::Leaf), ("menu", Schema::ArrayOfTables(BAR_MENU_SCHEMA))];
const BAR_PERCENT_SCHEMA: &[(&str, Schema)] =
    &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("min_chars", Schema::Leaf),
    ("interval_ms", Schema::Leaf),
    ("format", Schema::Leaf),
    ("level_bar", Schema::Leaf),
    ("level_bar_nits", Schema::Leaf),
    ("level_bar_nits_track", Schema::Leaf),
    ("emphasis_above", Schema::Leaf),
    ("emphasis_color", Schema::Leaf),
    ("menu", Schema::ArrayOfTables(BAR_MENU_SCHEMA)),
];

const BAR_TRAY_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("slots", Schema::Leaf),
    ("icon_size", Schema::Leaf),
    ("hidden", Schema::Leaf),
];

const BAR_LAYERS_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("show_when_empty", Schema::Leaf),
    ("empty_label", Schema::Leaf),
    ("separator", Schema::Leaf),
    ("labels", Schema::FreeForm),
    ("colors", Schema::FreeForm),
];

const BAR_VOLUME_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("step", Schema::Leaf),
    ("max_volume", Schema::Leaf),
    ("show_percent", Schema::Leaf),
    ("muted_color", Schema::Leaf),
    ("level_bar_nits", Schema::Leaf),
    ("level_bar_nits_track", Schema::Leaf),
    ("menu", Schema::ArrayOfTables(BAR_MENU_SCHEMA)),
];

const BAR_NETWORK_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("interval_ms", Schema::Leaf),
    ("ignore_interfaces", Schema::Leaf),
    ("show_rates", Schema::Leaf),
    ("level_bar_nits", Schema::Leaf),
    ("level_bar_nits_track", Schema::Leaf),
    ("muted_color", Schema::Leaf),
    ("on_click", Schema::Leaf),
    ("status_interval_s", Schema::Leaf),
    ("vpn", Schema::ArrayOfTables(BAR_VPN_SCHEMA)),
    ("menu", Schema::ArrayOfTables(BAR_MENU_SCHEMA)),
];

const BAR_CUSTOM_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("min_chars", Schema::Leaf),
    ("exec", Schema::Leaf),
    ("icon", Schema::Leaf),
    ("icon_color", Schema::Leaf),
    ("on_click", Schema::Leaf),
    ("on_click_right", Schema::Leaf),
    ("on_click_middle", Schema::Leaf),
    ("on_scroll_up", Schema::Leaf),
    ("on_scroll_down", Schema::Leaf),
    ("level_bar", Schema::Leaf),
    ("level_bar_nits", Schema::Leaf),
    ("level_bar_nits_track", Schema::Leaf),
    ("emphasis_above", Schema::Leaf),
    ("emphasis_color", Schema::Leaf),
    ("classes", Schema::Leaf),
];

const BAR_RINGS_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("icon", Schema::Leaf),
    ("icon_color", Schema::Leaf),
    ("ring_width", Schema::Leaf),
    ("ring_gap", Schema::Leaf),
    ("on_click", Schema::Leaf),
    ("on_click_right", Schema::Leaf),
    ("on_click_middle", Schema::Leaf),
    ("on_scroll_up", Schema::Leaf),
    ("on_scroll_down", Schema::Leaf),
    ("ring", Schema::ArrayOfTables(BAR_RING_SCHEMA)),
];

const BAR_RING_SCHEMA: &[(&str, Schema)] = &[
    ("exec", Schema::Leaf),
    ("color", Schema::Leaf),
    ("nits", Schema::Leaf),
    ("nits_track", Schema::Leaf),
    ("emphasis_above", Schema::Leaf),
    ("emphasis_color", Schema::Leaf),
    ("classes", Schema::Leaf),
];

const BAR_MINIMAP_SCHEMA: &[(&str, Schema)] = &[
    ("size", Schema::Leaf),
    ("min_size", Schema::Leaf),
    ("max_size", Schema::Leaf),
    ("max_depth", Schema::Leaf),
    ("cell_width", Schema::Leaf),
    ("cell_height", Schema::Leaf),
    ("cell_gap", Schema::Leaf),
    ("band_nits", Schema::Leaf),
    ("focus_nits", Schema::Leaf),
    ("glow", Schema::Leaf),
    ("focus_color", Schema::Leaf),
    ("on_screen_opacity", Schema::Leaf),
    ("offscreen_opacity", Schema::Leaf),
    ("reverse_scroll", Schema::Leaf),
    ("menu", Schema::ArrayOfTables(BAR_MENU_SCHEMA)),
];

const BAR_MAP_SCHEMA: &[(&str, Schema)] = &[
    ("width", Schema::Leaf),
    ("height", Schema::Leaf),
    ("row_height", Schema::Leaf),
    ("icon_size", Schema::Leaf),
    ("keys", Schema::Leaf),
    ("terminal", Schema::Leaf),
    ("max_results", Schema::Leaf),
    ("search_sources", Schema::Leaf),
    ("history", Schema::Leaf),
    ("cycle_dwell_ms", Schema::Leaf),
];

const BAR_SCHEMA: &[(&str, Schema)] = &[
    ("enabled", Schema::Leaf),
    ("top", Schema::Leaf),
    ("bottom", Schema::Leaf),
    ("left", Schema::Leaf),
    ("right", Schema::Leaf),
    ("top_thickness", Schema::Leaf),
    ("bottom_thickness", Schema::Leaf),
    ("left_thickness", Schema::Leaf),
    ("right_thickness", Schema::Leaf),
    ("top_lip_length", Schema::Leaf),
    ("bottom_lip_length", Schema::Leaf),
    ("left_lip_length", Schema::Leaf),
    ("right_lip_length", Schema::Leaf),
    ("inner_radius", Schema::Leaf),
    ("color", Schema::Leaf),
    ("opacity", Schema::Leaf),
    ("backdrop_tonemap", Schema::Leaf),
    ("backdrop_blur", Schema::Leaf),
    ("refract", Schema::Leaf),
    ("modules", Schema::Table(BAR_MODULES_SCHEMA)),
    ("font", Schema::Leaf),
    ("font_size", Schema::Leaf),
    ("padding", Schema::Leaf),
    ("spacing", Schema::Leaf),
    ("edge_padding", Schema::Leaf),
    ("text_color", Schema::Leaf),
    ("accent", Schema::Leaf),
    ("pill_color", Schema::Leaf),
    ("pill_radius", Schema::Leaf),
    ("pill_padding", Schema::Leaf),
    ("edge_glow", Schema::Leaf),
    ("edge_glow_nits", Schema::Leaf),
    ("edge_glow_length", Schema::Leaf),
    ("map", Schema::Table(BAR_MAP_SCHEMA)),
    ("clock", Schema::Table(BAR_CLOCK_SCHEMA)),
    ("cpu", Schema::Table(BAR_PERCENT_SCHEMA)),
    ("memory", Schema::Table(BAR_PERCENT_SCHEMA)),
    ("minimap", Schema::Table(BAR_MINIMAP_SCHEMA)),
    ("volume", Schema::Table(BAR_VOLUME_SCHEMA)),
    ("network", Schema::Table(BAR_NETWORK_SCHEMA)),
    ("tray", Schema::Table(BAR_TRAY_SCHEMA)),
    ("layers", Schema::Table(BAR_LAYERS_SCHEMA)),
    ("custom", Schema::Keyed(BAR_CUSTOM_SCHEMA)),
    ("rings", Schema::Keyed(BAR_RINGS_SCHEMA)),
    // Keyed by connector name, so the keys cannot be listed.
    ("output", Schema::FreeForm),
];

const INDICATORS_SCHEMA: &[(&str, Schema)] =
    &[("enabled", Schema::Leaf), ("width", Schema::Leaf), ("color", Schema::Leaf)];

const STACK_INDICATOR_SCHEMA: &[(&str, Schema)] = &[
    ("enabled", Schema::Leaf),
    ("edge", Schema::Leaf),
    ("placement", Schema::Leaf),
    ("align", Schema::Leaf),
    ("mark_length", Schema::Leaf),
    ("mark_thickness", Schema::Leaf),
    ("spacing", Schema::Leaf),
    ("offset", Schema::Leaf),
    ("active_color", Schema::Leaf),
    ("inactive_color", Schema::Leaf),
    ("active_opacity", Schema::Leaf),
    ("inactive_opacity", Schema::Leaf),
];

const LEARN_SCHEMA: &[(&str, Schema)] = &[
    ("role_color", Schema::Leaf),
    ("meter_color", Schema::Leaf),
    ("meter_peak_color", Schema::Leaf),
    ("meter_thickness", Schema::Leaf),
    ("remap_label", Schema::Leaf),
    ("modifier_label", Schema::Leaf),
    ("typing_label", Schema::Leaf),
    ("output", Schema::Leaf),
    ("width", Schema::Leaf),
    ("height", Schema::Leaf),
    ("align_x", Schema::Leaf),
    ("align_y", Schema::Leaf),
    ("padding", Schema::Leaf),
    ("corner_radius", Schema::Leaf),
    ("border_width", Schema::Leaf),
    ("picture_fraction", Schema::Leaf),
    ("key_size", Schema::Leaf),
    ("key_gap", Schema::Leaf),
    ("key_radius", Schema::Leaf),
    ("row_padding", Schema::Leaf),
    ("max_rows", Schema::Leaf),
    ("font", Schema::Leaf),
    ("font_size", Schema::Leaf),
    ("title_scale", Schema::Leaf),
    ("backdrop_color", Schema::Leaf),
    ("backdrop_opacity", Schema::Leaf),
    ("panel_color", Schema::Leaf),
    ("border_color", Schema::Leaf),
    ("text_color", Schema::Leaf),
    ("muted_color", Schema::Leaf),
    ("key_color", Schema::Leaf),
    ("key_opacity", Schema::Leaf),
    ("highlight_color", Schema::Leaf),
    ("highlight_opacity", Schema::Leaf),
];

const ROOT_SCHEMA: &[(&str, Schema)] = &[
    ("layout", Schema::Table(LAYOUT_SCHEMA)),
    ("animation", Schema::Table(ANIMATION_SCHEMA)),
    ("input", Schema::Table(INPUT_SCHEMA)),
    ("remap", Schema::Table(REMAP_SCHEMA)),
    ("modifiers", Schema::FreeForm),
    ("gestures", Schema::Table(GESTURES_SCHEMA)),
    ("analog", Schema::Table(ANALOG_SCHEMA)),
    ("typing", Schema::Table(TYPING_SCHEMA)),
    ("layer", Schema::Keyed(LAYER_SCHEMA)),
    ("diagnostics", Schema::Table(DIAGNOSTICS_SCHEMA)),
    ("decoration", Schema::Table(DECORATION_SCHEMA)),
    ("sdr_white_nits", Schema::Leaf),
    ("keybinds", Schema::FreeForm),
    ("startup", Schema::Leaf),
    ("output", Schema::ArrayOfTables(OUTPUT_SCHEMA)),
    ("rule", Schema::ArrayOfTables(WINDOW_RULE_SCHEMA)),
    ("wallpaper", Schema::Table(WALLPAPER_SCHEMA)),
    ("idle", Schema::Table(IDLE_SCHEMA)),
    ("fullscreen", Schema::Table(FULLSCREEN_SCHEMA)),
    ("lock", Schema::Table(LOCK_SCHEMA)),
    ("theme", Schema::Table(THEME_SCHEMA)),
    ("bar", Schema::Table(BAR_SCHEMA)),
    ("indicators", Schema::Table(INDICATORS_SCHEMA)),
    ("stack_indicator", Schema::Table(STACK_INDICATOR_SCHEMA)),
    ("learn", Schema::Table(LEARN_SCHEMA)),
];

/// Report every key in `table` that `RawConfig` does not recognise, naming
/// the key's full dotted path and the file `prov` says supplied it.
///
/// Never fatal: an unknown key is reported here and then simply dropped by
/// `deserialize_merged` (via `#[serde(deny_unknown_fields)]`'s *absence* --
/// serde silently ignores it), the same as it silently did before this
/// existed. The whole point is turning that silence into a report.
pub(super) fn check_unknown_keys(table: &toml::Table, prov: &Provenance) -> Vec<String> {
    let mut out = Vec::new();
    check_table(table, ROOT_SCHEMA, &mut Vec::new(), prov, &mut out);
    out
}

fn check_table(
    table: &toml::Table,
    schema: &'static [(&'static str, Schema)],
    path: &mut Vec<String>,
    prov: &Provenance,
    out: &mut Vec<String>,
) {
    for (k, v) in table {
        path.push(k.clone());
        match schema.iter().find(|(name, _)| *name == k) {
            None => {
                let key_path = path.join(".");
                let file = prov
                    .get(&key_path)
                    .map(|f| f.display().to_string())
                    .unwrap_or_else(|| "<unknown file>".to_string());
                out.push(format!("unknown config key '{key_path}' in {file}"));
            }
            Some((_, Schema::Table(sub))) => {
                if let toml::Value::Table(t) = v {
                    check_table(t, sub, path, prov, out);
                }
            }
            Some((_, Schema::Keyed(sub))) => {
                if let toml::Value::Table(entries) = v {
                    for (name, entry) in entries {
                        if let toml::Value::Table(t) = entry {
                            path.push(name.clone());
                            check_table(t, sub, path, prov, out);
                            path.pop();
                        }
                    }
                }
            }
            Some((_, Schema::ArrayOfTables(sub))) => {
                if let toml::Value::Array(arr) = v {
                    for (i, item) in arr.iter().enumerate() {
                        if let toml::Value::Table(t) = item {
                            path.push(format!("[{i}]"));
                            check_table(t, sub, path, prov, out);
                            path.pop();
                        }
                    }
                }
            }
            Some((_, Schema::FreeForm)) | Some((_, Schema::Leaf)) => {}
        }
        path.pop();
    }
}

#[cfg(test)]
#[path = "config_loader_tests.rs"]
mod tests;

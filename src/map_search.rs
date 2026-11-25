//! Search and launch for the map view: where the candidates come from, how a query ranks
//! them, and the launch history that breaks ties.
//!
//! Desktop entries and `$PATH` executables are scanned on a worker thread and cached
//! (rescanned when a directory's mtime changes), so the compositor's main thread never
//! touches those directories. Everything from `parse_desktop` through `rank` is pure.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use serde::{Deserialize, Serialize};

use crate::config::SearchSource;

// ---- desktop entries ----

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DesktopEntry {
    /// The desktop file id ("org.mozilla.firefox.desktop"), the key of the launch history.
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub keywords: Vec<String>,
    /// `Exec` with the field codes removed.
    pub exec: String,
    pub icon: Option<String>,
    pub terminal: bool,
    pub startup_wm_class: Option<String>,
}

/// Removes the `Exec` field codes (`%f %F %u %U %i %c %k`, plus the deprecated ones) and
/// turns `%%` into `%`.
pub(crate) fn strip_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some(_) | None => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The `[Desktop Entry]` group of a `.desktop` file as a launchable entry. `None` for
/// entries that must not be listed: `NoDisplay`, `Hidden`, a type other than `Application`,
/// no `Name` or `Exec`, or a `TryExec` that `try_exec_ok` rejects.
pub(crate) fn parse_desktop(id: &str, text: &str, try_exec_ok: &dyn Fn(&str) -> bool) -> Option<DesktopEntry> {
    let mut in_entry = false;
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            // First one wins; localized keys (`Name[de]`) never match a plain key.
            fields.entry(key.trim()).or_insert_with(|| value.trim());
        }
    }
    let flag = |key: &str| fields.get(key).is_some_and(|v| *v == "true");
    if fields.get("Type").copied() != Some("Application") || flag("NoDisplay") || flag("Hidden") {
        return None;
    }
    if fields.get("TryExec").is_some_and(|t| !t.is_empty() && !try_exec_ok(t)) {
        return None;
    }
    let name = fields.get("Name").filter(|n| !n.is_empty())?.to_string();
    let exec = strip_field_codes(fields.get("Exec")?);
    if exec.is_empty() {
        return None;
    }
    let text_of = |key: &str| fields.get(key).filter(|v| !v.is_empty()).map(|v| v.to_string());
    Some(DesktopEntry {
        id: id.to_owned(),
        name,
        generic_name: text_of("GenericName"),
        keywords: fields
            .get("Keywords")
            .map(|k| k.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default(),
        exec,
        icon: text_of("Icon"),
        terminal: flag("Terminal"),
        startup_wm_class: text_of("StartupWMClass"),
    })
}

/// The entry that launches the app behind `app_id`: its desktop id (without `.desktop`) or
/// `StartupWMClass` equals the id, ignoring case. A desktop id match beats a class match.
pub(crate) fn match_app<'a>(app_id: &str, entries: &'a [DesktopEntry]) -> Option<&'a DesktopEntry> {
    if app_id.is_empty() {
        return None;
    }
    let by_id = entries.iter().find(|e| e.id.strip_suffix(".desktop").unwrap_or(&e.id).eq_ignore_ascii_case(app_id));
    by_id.or_else(|| entries.iter().find(|e| e.startup_wm_class.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(app_id))))
}

/// `$XDG_DATA_HOME/applications` then `$XDG_DATA_DIRS/*/applications`, earliest first.
pub(crate) fn app_dirs(data_home: Option<&str>, data_dirs: Option<&str>, home: Option<&str>) -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::new();
    match data_home.filter(|d| !d.is_empty()) {
        Some(dir) => bases.push(PathBuf::from(dir)),
        None => bases.extend(home.map(|h| Path::new(h).join(".local/share"))),
    }
    let dirs = data_dirs.filter(|d| !d.is_empty()).unwrap_or("/usr/local/share:/usr/share");
    bases.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    let mut seen = HashSet::new();
    bases.into_iter().filter(|b| seen.insert(b.clone())).map(|b| b.join("applications")).collect()
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn path_dirs() -> Vec<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut seen = HashSet::new();
    std::env::split_paths(&path).filter(|d| !d.as_os_str().is_empty() && seen.insert(d.clone())).collect()
}

fn try_exec_ok(target: &str) -> bool {
    if target.contains('/') {
        return is_executable(Path::new(target));
    }
    path_dirs().iter().any(|d| is_executable(&d.join(target)))
}

fn scan_apps_dir(base: &Path, dir: &Path, depth: u32, seen: &mut HashSet<String>, out: &mut Vec<DesktopEntry>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            if depth < 3 {
                scan_apps_dir(base, &path, depth + 1, seen, out);
            }
            continue;
        }
        if path.extension().is_none_or(|e| e != "desktop") {
            continue;
        }
        let Ok(rel) = path.strip_prefix(base) else { continue };
        let id = rel.to_string_lossy().replace('/', "-");
        // A hidden entry in an earlier directory still shadows a later one of the same id.
        if !seen.insert(id.clone()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        out.extend(parse_desktop(&id, &text, &try_exec_ok));
    }
}

fn scan_apps(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for dir in dirs {
        scan_apps_dir(dir, dir, 0, &mut seen, &mut out);
    }
    out
}

fn scan_commands(dirs: &[PathBuf]) -> Vec<String> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(dir) else { continue };
        for entry in read.flatten() {
            let Ok(name) = entry.file_name().into_string() else { continue };
            if is_executable(&entry.path()) && seen.insert(name.clone()) {
                out.push(name);
            }
        }
    }
    out
}

// ---- catalog cache ----

type Signature = Vec<(PathBuf, Option<SystemTime>)>;

struct Cache {
    version: u64,
    signature: Option<Signature>,
    apps: Option<Arc<Vec<DesktopEntry>>>,
    commands: Option<Arc<Vec<String>>>,
    loading: bool,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { version: 0, signature: None, apps: None, commands: None, loading: false });

fn signature(dirs: &[PathBuf]) -> Signature {
    dirs.iter().map(|d| (d.clone(), std::fs::metadata(d).and_then(|m| m.modified()).ok())).collect()
}

/// Starts a worker that (re)scans the desktop entries and `$PATH` when a directory's mtime
/// changed since the last scan. Returns at once.
pub(crate) fn refresh_catalog() {
    {
        let mut cache = CACHE.lock().unwrap();
        if cache.loading {
            return;
        }
        cache.loading = true;
    }
    std::thread::spawn(|| {
        let env = |k: &str| std::env::var(k).ok();
        let mut dirs = app_dirs(env("XDG_DATA_HOME").as_deref(), env("XDG_DATA_DIRS").as_deref(), env("HOME").as_deref());
        let app_count = dirs.len();
        dirs.extend(path_dirs());
        let sig = signature(&dirs);
        let fresh = CACHE.lock().unwrap().signature.as_ref() == Some(&sig);
        if fresh {
            CACHE.lock().unwrap().loading = false;
            return;
        }
        let apps = scan_apps(&dirs[..app_count]);
        let commands = scan_commands(&dirs[app_count..]);
        let mut cache = CACHE.lock().unwrap();
        cache.signature = Some(sig);
        cache.apps = Some(Arc::new(apps));
        cache.commands = Some(Arc::new(commands));
        cache.version += 1;
        cache.loading = false;
    });
}

/// The cached catalog and its version (bumped on every rescan); empty until the first scan lands.
pub(crate) fn catalog() -> (u64, Arc<Vec<DesktopEntry>>, Arc<Vec<String>>) {
    let cache = CACHE.lock().unwrap();
    (cache.version, cache.apps.clone().unwrap_or_default(), cache.commands.clone().unwrap_or_default())
}

// ---- history ----

/// Launch counts per desktop id and per command: the secondary sort key.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct History {
    #[serde(default)]
    pub apps: BTreeMap<String, u32>,
    #[serde(default)]
    pub commands: BTreeMap<String, u32>,
}

static HISTORY: Mutex<Option<History>> = Mutex::new(None);

fn history_path() -> Option<PathBuf> {
    let base = match std::env::var("XDG_CACHE_HOME").ok().filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(&std::env::var("HOME").ok()?).join(".cache"),
    };
    Some(base.join("rubix/launch_history.toml"))
}

fn load_history() -> History {
    history_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_history(history: &History) {
    let Some(path) = history_path() else { return };
    let Ok(text) = toml::to_string(history) else { return };
    let tmp = path.with_extension("toml.tmp");
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)
    };
    if let Err(err) = write() {
        tracing::warn!("launch history not saved: {err}");
    }
}

/// A copy of the launch history, read from disk the first time.
pub(crate) fn history_snapshot() -> History {
    HISTORY.lock().unwrap().get_or_insert_with(load_history).clone()
}

/// Counts one launch of `kind`'s item and writes the history out atomically.
pub(crate) fn record_launch(kind: &ResultKind) {
    let mut guard = HISTORY.lock().unwrap();
    let history = guard.get_or_insert_with(load_history);
    match kind {
        ResultKind::App { id, .. } => *history.apps.entry(id.clone()).or_insert(0) += 1,
        ResultKind::Command(name) => *history.commands.entry(name.clone()).or_insert(0) += 1,
        ResultKind::Window(_) => return,
    }
    save_history(history);
}

// ---- ranking ----

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ResultKind {
    Window(u32),
    App { id: String, exec: String, terminal: bool },
    Command(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchResult {
    pub kind: ResultKind,
    pub name: String,
    /// The icon-theme name or path to look up: an app id for a window.
    pub icon: Option<String>,
}

impl SearchResult {
    pub(crate) fn tag(&self) -> &'static str {
        match self.kind {
            ResultKind::Window(_) => "window",
            ResultKind::App { .. } => "app",
            ResultKind::Command(_) => "run",
        }
    }
}

/// An open window as the search sees it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchWindow {
    pub id: u32,
    pub title: Option<String>,
    pub app_id: Option<String>,
}

pub(crate) struct Ranked {
    pub results: Vec<SearchResult>,
    /// Every window that matched, before the result cap.
    pub windows: HashSet<u32>,
}

struct Scorer {
    matcher: Matcher,
    pattern: Pattern,
    buf: Vec<char>,
}

impl Scorer {
    fn new(query: &str) -> Scorer {
        let mut config = Config::DEFAULT;
        config.prefer_prefix = true;
        Scorer {
            matcher: Matcher::new(config),
            pattern: Pattern::new(query, CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy),
            buf: Vec::new(),
        }
    }

    /// The best score over `fields`; `None` when none of them matches.
    fn best<'a>(&mut self, fields: impl IntoIterator<Item = &'a str>) -> Option<u32> {
        fields
            .into_iter()
            .filter(|f| !f.is_empty())
            .filter_map(|f| self.pattern.score(Utf32Str::new(f, &mut self.buf), &mut self.matcher))
            .max()
    }
}

/// Matches `query` against the sources, in `sources` order (rank order). Within a source:
/// score, then launch count, then name. A blank query matches nothing.
pub(crate) fn rank(
    query: &str,
    sources: &[SearchSource],
    windows: &[SearchWindow],
    apps: &[DesktopEntry],
    commands: &[String],
    history: &History,
    max: usize,
) -> Ranked {
    let mut out = Ranked { results: Vec::new(), windows: HashSet::new() };
    if query.trim().is_empty() {
        return out;
    }
    let mut scorer = Scorer::new(query);
    let mut seen = HashSet::new();
    for source in sources.iter().filter(|s| seen.insert(**s)) {
        let mut scored: Vec<(u32, u32, SearchResult)> = Vec::new();
        match source {
            SearchSource::Windows => {
                for w in windows {
                    let (title, app) = (w.title.as_deref().unwrap_or(""), w.app_id.as_deref().unwrap_or(""));
                    let Some(score) = scorer.best([title, app]) else { continue };
                    out.windows.insert(w.id);
                    let name = [title, app].into_iter().find(|s| !s.is_empty()).unwrap_or("Untitled").to_owned();
                    scored.push((score, 0, SearchResult { kind: ResultKind::Window(w.id), name, icon: w.app_id.clone() }));
                }
            }
            SearchSource::Apps => {
                for a in apps {
                    let fields = [a.name.as_str()].into_iter().chain(a.generic_name.as_deref()).chain(a.keywords.iter().map(String::as_str));
                    let Some(score) = scorer.best(fields) else { continue };
                    let uses = history.apps.get(&a.id).copied().unwrap_or(0);
                    let kind = ResultKind::App { id: a.id.clone(), exec: a.exec.clone(), terminal: a.terminal };
                    scored.push((score, uses, SearchResult { kind, name: a.name.clone(), icon: a.icon.clone() }));
                }
            }
            SearchSource::Commands => {
                for c in commands {
                    let Some(score) = scorer.best([c.as_str()]) else { continue };
                    let uses = history.commands.get(c).copied().unwrap_or(0);
                    scored.push((score, uses, SearchResult { kind: ResultKind::Command(c.clone()), name: c.clone(), icon: None }));
                }
            }
        }
        scored.sort_by(|a, b| (Reverse(a.0), Reverse(a.1), &a.2.name).cmp(&(Reverse(b.0), Reverse(b.1), &b.2.name)));
        out.results.extend(scored.into_iter().map(|(_, _, r)| r));
    }
    out.results.truncate(max);
    out
}

/// The shell command that launches a result. `None` for a window.
pub(crate) fn launch_command(kind: &ResultKind, terminal: &str) -> Option<String> {
    match kind {
        ResultKind::Window(_) => None,
        ResultKind::App { exec, terminal: true, .. } => Some(format!("{terminal} -e {exec}")),
        ResultKind::App { exec, .. } => Some(exec.clone()),
        ResultKind::Command(name) => Some(name.clone()),
    }
}

#[cfg(test)]
#[path = "map_search_tests.rs"]
mod tests;

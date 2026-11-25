//! Stateful menu items shared by every built-in bar module: an entry with a
//! `status` command (exit 0 = on) becomes a check item whose state comes from
//! a probe run off the compositor thread, and whose activation runs `exec`
//! (or `exec_off` while on) and re-probes shortly after.
//!
//! Probes are short-lived `sh -c` workers with a hard timeout. Results land in
//! a shared cache and bump `version`, which re-ticks modules that display the
//! state and wakes the render loop.

use std::collections::HashMap;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::bar_popup::{MenuItem, MenuItemKind};
use crate::config::BarMenuEntry;

/// Menu item ids at or above this belong to the user's stateful entries; the
/// offset from it indexes the entry list the menu was opened with.
pub(crate) const USER_ID_BASE: i32 = 1_000_000;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long after an activation the status is checked again.
pub(crate) const REPROBE_DELAY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Probe {
    on: Option<bool>,
    running: bool,
    finished: Option<Instant>,
}

static PROBES: Mutex<Option<HashMap<String, Probe>>> = Mutex::new(None);
static VERSION: AtomicU64 = AtomicU64::new(0);

/// Bumps whenever a probe finishes or a backend publishes new state.
pub(crate) fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}

/// Marks displayed state as changed and wakes the render loop.
pub(crate) fn bump() {
    VERSION.fetch_add(1, Ordering::Release);
    crate::bar_audio::wake();
}

/// The last known state of a status command; `None` until its first probe finishes.
pub(crate) fn cached(command: &str) -> Option<bool> {
    PROBES.lock().ok()?.as_ref()?.get(command)?.on
}

/// Runs the probe now unless one is already in flight.
pub(crate) fn probe(command: &str) {
    if !begin(command) {
        return;
    }
    let command = command.to_owned();
    let spawned = std::thread::Builder::new().name("bar-probe".into()).spawn({
        let command = command.clone();
        move || {
            let on = run_status(&command);
            finish(&command, on);
        }
    });
    if spawned.is_err() {
        finish(&command, None);
    }
}

/// Probes when the last result is older than `interval` (or there is none).
pub(crate) fn probe_if_stale(command: &str, interval: Duration) {
    let stale = PROBES
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(command)).and_then(|p| p.finished))
        .is_none_or(|t| t.elapsed() >= interval);
    if stale {
        probe(command);
    }
}

/// Probes once after `delay`, off the compositor thread.
pub(crate) fn probe_later(command: &str, delay: Duration) {
    let command = command.to_owned();
    let _ = std::thread::Builder::new().name("bar-probe".into()).spawn(move || {
        std::thread::sleep(delay);
        probe(&command);
    });
}

fn begin(command: &str) -> bool {
    let Ok(mut guard) = PROBES.lock() else { return false };
    let probe = guard.get_or_insert_with(HashMap::new).entry(command.to_owned()).or_default();
    if probe.running {
        return false;
    }
    probe.running = true;
    true
}

fn finish(command: &str, on: Option<bool>) {
    if let Ok(mut guard) = PROBES.lock() {
        if let Some(probe) = guard.get_or_insert_with(HashMap::new).get_mut(command) {
            probe.running = false;
            probe.finished = Some(Instant::now());
            if on.is_some() {
                probe.on = on;
            }
        }
    }
    bump();
}

/// `Some(true)` for exit 0, `Some(false)` for any other exit, `None` for a
/// spawn failure or timeout (the last known state is kept).
fn run_status(command: &str) -> Option<bool> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                // SAFETY: signalling the child's own process group, created above.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// `*` and `?` wildcards, matching the whole text.
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Whether any interface matching `pattern` exists and is not down. Tunnels
/// report operstate "unknown", which counts as up.
fn interface_up(pattern: &str) -> bool {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else { return false };
    dir.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        glob_match(pattern, &name)
            && std::fs::read_to_string(e.path().join("operstate")).map(|s| s.trim() != "down").unwrap_or(false)
    })
}

impl BarMenuEntry {
    pub(crate) fn is_stateful(&self) -> bool {
        !self.separator && (self.status.is_some() || self.interface.is_some())
    }

    /// The state right now: the interface check is cheap and read directly, a
    /// status command is read from the probe cache.
    pub(crate) fn is_on(&self) -> bool {
        if let Some(pattern) = &self.interface {
            return interface_up(pattern);
        }
        self.status.as_deref().and_then(cached).unwrap_or(false)
    }

    /// Starts the probe for a status command (not needed for an interface check).
    pub(crate) fn probe(&self) {
        if self.interface.is_none() {
            if let Some(status) = &self.status {
                probe(status);
            }
        }
    }

    /// The command activating this entry runs, given its state now.
    pub(crate) fn command(&self) -> Option<&str> {
        if self.is_stateful() && self.is_on() {
            if let Some(off) = &self.exec_off {
                return Some(off);
            }
        }
        self.exec.as_deref()
    }
}

/// Appends the user's entries to `base` (a separator between when both exist),
/// with ids `USER_ID_BASE + index into user`.
pub(crate) fn with_user_items(mut base: Vec<MenuItem>, user: &[BarMenuEntry]) -> Vec<MenuItem> {
    if !base.is_empty() && !user.is_empty() {
        base.push(separator_item());
    }
    for (i, entry) in user.iter().enumerate() {
        if entry.separator {
            base.push(separator_item());
            continue;
        }
        base.push(MenuItem {
            id: USER_ID_BASE + i as i32,
            label: entry.label.clone(),
            kind: if entry.is_stateful() { MenuItemKind::Check { checked: entry.is_on() } } else { MenuItemKind::Normal },
            enabled: entry.exec.is_some() || entry.exec_off.is_some(),
            children: Vec::new(),
            icon: None,
        });
    }
    base
}

pub(crate) fn separator_item() -> MenuItem {
    MenuItem { id: -1, label: String::new(), kind: MenuItemKind::Separator, enabled: false, children: Vec::new(), icon: None }
}

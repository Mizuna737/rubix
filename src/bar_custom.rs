//! Custom command modules: long-lived commands that print waybar-style JSON
//! lines, one process per instance shared by every output that lists it.
//!
//! The host owns the children and their pipes. Stdout and stderr are read
//! non-blocking through calloop sources (no thread per module); the only threads
//! are short-lived ones that reap a killed child so the compositor never waits
//! on a user command.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

use crate::bar_popup::{MenuItem, MenuItemKind, MAX_NEST};
use crate::state::RubixState;

/// Module lists name an instance as `custom.<name>`, matching its
/// `[bar.custom.<name>]` table.
pub(crate) const CUSTOM_PREFIX: &str = "custom.";
/// Module lists name a rings module as `rings.<name>`, matching `[bar.rings.<name>]`.
pub(crate) const RINGS_PREFIX: &str = "rings.";

/// The feed instance behind ring `index` of rings module `name`.
pub(crate) fn ring_instance(name: &str, index: usize) -> String {
    format!("{RINGS_PREFIX}{name}.{index}")
}

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
const STDERR_BURST: u32 = 5;
const STDERR_WINDOW: Duration = Duration::from_secs(10);
const MAX_LINE: usize = 1 << 20;
const KILL_GRACE: Duration = Duration::from_secs(2);

/// One line of a command's output.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CustomOutput {
    pub text: String,
    pub tooltip: Option<String>,
    pub classes: Vec<String>,
    /// 0..=100.
    pub percentage: Option<f32>,
    pub alt: Option<String>,
    /// The right-click menu; item ids run in reading order from 0.
    pub menu: Vec<MenuItem>,
    /// `exec` of each menu item that has one, by item id.
    pub menu_execs: BTreeMap<i32, String>,
}

/// `[{label, exec?, enabled?, checked?, radio?, separator?, children?}]`. Non-objects are
/// skipped; nesting past `MAX_NEST` is dropped.
fn parse_menu(value: &serde_json::Value, depth: usize, next_id: &mut i32, execs: &mut BTreeMap<i32, String>) -> Vec<MenuItem> {
    let (serde_json::Value::Array(entries), true) = (value, depth < MAX_NEST) else { return Vec::new() };
    let mut items = Vec::new();
    for entry in entries {
        let serde_json::Value::Object(map) = entry else { continue };
        let flag = |key: &str| map.get(key).and_then(|v| v.as_bool());
        let id = *next_id;
        *next_id += 1;
        let item = if flag("separator") == Some(true) {
            MenuItem { id, label: String::new(), kind: MenuItemKind::Separator, enabled: false, children: Vec::new(), icon: None }
        } else {
            let kind = match (flag("radio"), flag("checked")) {
                (Some(true), checked) => MenuItemKind::Radio { checked: checked.unwrap_or(false) },
                (_, Some(checked)) => MenuItemKind::Check { checked },
                _ => MenuItemKind::Normal,
            };
            if let Some(exec) = map.get("exec").and_then(|v| v.as_str()).filter(|e| !e.trim().is_empty()) {
                execs.insert(id, exec.to_owned());
            }
            MenuItem {
                id,
                label: map.get("label").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
                kind,
                enabled: flag("enabled").unwrap_or(true),
                children: map.get("children").map(|c| parse_menu(c, depth + 1, next_id, execs)).unwrap_or_default(),
                icon: map.get("icon").and_then(|v| v.as_str()).and_then(|name| crate::bar_tray::menu_icon(Some(name), None)),
            }
        };
        items.push(item);
    }
    items
}

/// A line that is a JSON object is read field by field (unknown fields ignored,
/// missing ones empty); any other non-blank line is taken as plain text.
pub(crate) fn parse_line(line: &str) -> Option<CustomOutput> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let plain = || CustomOutput { text: line.to_owned(), ..CustomOutput::default() };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(line) else {
        return Some(plain());
    };
    let string = |key: &str| map.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let classes = match map.get("class") {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    let mut menu_execs = BTreeMap::new();
    let menu = map.get("menu").map(|m| parse_menu(m, 0, &mut 0, &mut menu_execs)).unwrap_or_default();
    Some(CustomOutput {
        text: string("text").unwrap_or_default(),
        tooltip: string("tooltip"),
        classes,
        percentage: map.get("percentage").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0) as f32),
        alt: string("alt"),
        menu,
        menu_execs,
    })
}

struct Feed {
    latest: Option<CustomOutput>,
    version: u64,
}

/// What modules read: the latest output of each running instance.
#[derive(Default)]
pub(crate) struct CustomFeeds {
    feeds: HashMap<String, Feed>,
}

impl CustomFeeds {
    pub(crate) fn latest(&self, instance: &str) -> Option<&CustomOutput> {
        self.feeds.get(instance)?.latest.as_ref()
    }

    /// Bumps with every new line, so a module can tell it must redraw.
    pub(crate) fn version(&self, instance: &str) -> u64 {
        self.feeds.get(instance).map_or(0, |f| f.version)
    }
}

/// A non-blocking pipe end with its partial-line buffer.
struct Pipe {
    fd: OwnedFd,
    buf: Vec<u8>,
}

impl AsFd for Pipe {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Pipe {
    fn new(fd: OwnedFd) -> std::io::Result<Self> {
        let raw = fd.as_raw_fd();
        // SAFETY: plain fcntl calls on a descriptor this struct owns.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            if flags < 0 || libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(Self { fd, buf: Vec::new() })
    }

    /// Reads what is available (bounded per call; the source is level-triggered)
    /// and returns the complete lines plus whether the pipe has closed.
    fn drain(&mut self) -> (Vec<String>, bool) {
        let mut eof = false;
        let mut chunk = [0u8; 4096];
        for _ in 0..16 {
            // SAFETY: `chunk` is a valid writable buffer of the length passed.
            let n = unsafe { libc::read(self.fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
            if n > 0 {
                self.buf.extend_from_slice(&chunk[..n as usize]);
                continue;
            }
            if n == 0 {
                eof = true;
            } else {
                let err = std::io::Error::last_os_error();
                match err.kind() {
                    std::io::ErrorKind::Interrupted => continue,
                    std::io::ErrorKind::WouldBlock => {}
                    _ => eof = true,
                }
            }
            break;
        }
        let mut lines = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            lines.push(String::from_utf8_lossy(&line[..pos]).trim_end_matches('\r').to_owned());
        }
        if eof && !self.buf.is_empty() {
            lines.push(String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned());
        } else if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
        (lines, eof)
    }
}

struct RateLimit {
    window_start: Instant,
    count: u32,
    suppressed: u32,
}

impl RateLimit {
    /// Whether to log this line, and how many were dropped in the window that just ended.
    fn admit(&mut self, now: Instant) -> (bool, u32) {
        let mut report = 0;
        if now.duration_since(self.window_start) >= STDERR_WINDOW {
            report = self.suppressed;
            self.window_start = now;
            self.count = 0;
            self.suppressed = 0;
        }
        if self.count < STDERR_BURST {
            self.count += 1;
            (true, report)
        } else {
            self.suppressed += 1;
            (false, report)
        }
    }
}

struct Instance {
    exec: String,
    child: Option<Child>,
    stdout: Option<RegistrationToken>,
    stderr: Option<RegistrationToken>,
    restart: Option<RegistrationToken>,
    backoff: Duration,
    started: Instant,
    stderr_limit: RateLimit,
}

pub(crate) struct CustomHost {
    handle: LoopHandle<'static, RubixState>,
    instances: HashMap<String, Instance>,
    pub(crate) feeds: CustomFeeds,
    /// Output count the wanted set was last reconciled for; cleared on a bar config reload.
    pub(crate) wanted_for: Option<usize>,
}

/// Instance name -> command, for every `custom.<name>` listed on a Full edge of
/// an output that exists, whose `[bar.custom.<name>]` is defined.
pub(crate) fn wanted_instances(state: &RubixState) -> BTreeMap<String, String> {
    let mut wanted = BTreeMap::new();
    if !state.config.bar.enabled {
        return wanted;
    }
    for output in state.space.outputs() {
        let cfg = state.config.bar.for_output(&output.name());
        let edges = cfg.edges();
        for side in crate::bar_geometry::EdgeSide::ALL {
            if edges.get(side).mode != crate::config::BarEdgeMode::Full {
                continue;
            }
            let slots = cfg.modules.for_edge(side);
            for name in slots.start.iter().chain(&slots.center).chain(&slots.end) {
                if let Some(rings_name) = name.strip_prefix(RINGS_PREFIX) {
                    if let Some(rings) = state.config.bar.module_configs.rings.get(rings_name) {
                        for (i, ring) in rings.rings.iter().enumerate() {
                            wanted.insert(ring_instance(rings_name, i), ring.exec.clone());
                        }
                    }
                    continue;
                }
                let Some(instance) = name.strip_prefix(CUSTOM_PREFIX) else { continue };
                if let Some(custom) = state.config.bar.module_configs.custom.get(instance) {
                    wanted.insert(instance.to_owned(), custom.exec.clone());
                }
            }
        }
    }
    wanted
}

/// `~` at the start of a word becomes `$HOME`.
pub(crate) fn expand_tilde(exec: &str, home: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut prev_space = true;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '~' && prev_space && chars.peek().is_none_or(|n| *n == '/' || n.is_whitespace()) {
            out.push_str(home);
        } else {
            out.push(c);
        }
        prev_space = c.is_whitespace();
    }
    out
}

fn kill_group(pid: u32, signal: libc::c_int) {
    // SAFETY: signalling a process group this host created with `process_group(0)`.
    unsafe {
        libc::kill(-(pid as libc::pid_t), signal);
    }
}

/// Ask the child's whole group to stop and wait for it on a throwaway thread,
/// escalating to SIGKILL, so the compositor thread never blocks and no zombie stays.
fn terminate_and_reap(mut child: Child) {
    let pid = child.id();
    kill_group(pid, libc::SIGTERM);
    std::thread::spawn(move || {
        let deadline = Instant::now() + KILL_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                Ok(None) => break,
            }
        }
        kill_group(pid, libc::SIGKILL);
        let _ = child.wait();
    });
}

impl CustomHost {
    pub(crate) fn new(handle: LoopHandle<'static, RubixState>) -> Self {
        Self { handle, instances: HashMap::new(), feeds: CustomFeeds::default(), wanted_for: None }
    }

    /// Start missing instances; stop ones no longer wanted or whose command changed.
    pub(crate) fn reconcile(&mut self, wanted: &BTreeMap<String, String>) {
        let stale: Vec<String> = self
            .instances
            .iter()
            .filter(|(name, inst)| wanted.get(*name) != Some(&inst.exec))
            .map(|(name, _)| name.clone())
            .collect();
        for name in stale {
            self.remove(&name);
        }
        for (name, exec) in wanted {
            if !self.instances.contains_key(name) {
                self.instances.insert(
                    name.clone(),
                    Instance {
                        exec: exec.clone(),
                        child: None,
                        stdout: None,
                        stderr: None,
                        restart: None,
                        backoff: BACKOFF_MIN,
                        started: Instant::now(),
                        stderr_limit: RateLimit { window_start: Instant::now(), count: 0, suppressed: 0 },
                    },
                );
                self.feeds.feeds.entry(name.clone()).or_insert(Feed { latest: None, version: 0 });
                self.start(name);
            }
        }
    }

    fn remove(&mut self, name: &str) {
        let Some(mut inst) = self.instances.remove(name) else { return };
        self.feeds.feeds.remove(name);
        for token in [inst.stdout.take(), inst.stderr.take(), inst.restart.take()].into_iter().flatten() {
            self.handle.remove(token);
        }
        if let Some(child) = inst.child.take() {
            terminate_and_reap(child);
        }
    }

    fn start(&mut self, name: &str) {
        let Some(inst) = self.instances.get_mut(name) else { return };
        let home = std::env::var("HOME").unwrap_or_default();
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(expand_tilde(&inst.exec, &home))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // SAFETY: prctl is async-signal-safe, which is all pre_exec may call.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                tracing::warn!("bar custom.{name}: spawn failed: {e}");
                self.schedule_restart(name);
                return;
            }
        };
        let pipes = (|| -> std::io::Result<(Pipe, Pipe)> {
            let out = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
            let err = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
            Ok((Pipe::new(OwnedFd::from(out))?, Pipe::new(OwnedFd::from(err))?))
        })();
        let (out, err) = match pipes {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("bar custom.{name}: pipe setup failed: {e}");
                terminate_and_reap(child);
                self.schedule_restart(name);
                return;
            }
        };
        let out_name = name.to_owned();
        let stdout = self.handle.insert_source(Generic::new(out, Interest::READ, Mode::Level), move |_, pipe, data: &mut RubixState| {
            // SAFETY: the pipe is never dropped out from under the source.
            let (lines, eof) = unsafe { pipe.get_mut() }.drain();
            if data.bar_custom.on_lines(&out_name, &lines) {
                data.nudge_render();
            }
            if eof {
                data.bar_custom.on_exit(&out_name);
                return Ok(PostAction::Remove);
            }
            Ok(PostAction::Continue)
        });
        let err_name = name.to_owned();
        let stderr = self.handle.insert_source(Generic::new(err, Interest::READ, Mode::Level), move |_, pipe, data: &mut RubixState| {
            // SAFETY: as above.
            let (lines, eof) = unsafe { pipe.get_mut() }.drain();
            data.bar_custom.on_stderr(&err_name, &lines);
            if eof {
                data.bar_custom.on_stderr_closed(&err_name);
                return Ok(PostAction::Remove);
            }
            Ok(PostAction::Continue)
        });
        match (stdout, stderr) {
            (Ok(stdout), Ok(stderr)) => {
                let inst = self.instances.get_mut(name).expect("instance exists");
                inst.child = Some(child);
                inst.stdout = Some(stdout);
                inst.stderr = Some(stderr);
                inst.started = Instant::now();
            }
            (a, b) => {
                tracing::warn!("bar custom.{name}: failed to register pipe sources");
                for token in [a.ok(), b.ok()].into_iter().flatten() {
                    self.handle.remove(token);
                }
                terminate_and_reap(child);
                self.schedule_restart(name);
            }
        }
    }

    /// Applies the last parseable line. True when the output changed.
    fn on_lines(&mut self, name: &str, lines: &[String]) -> bool {
        let Some(output) = lines.iter().rev().find_map(|l| parse_line(l)) else { return false };
        let Some(feed) = self.feeds.feeds.get_mut(name) else { return false };
        if feed.latest.as_ref() == Some(&output) {
            return false;
        }
        feed.latest = Some(output);
        feed.version += 1;
        true
    }

    fn on_stderr(&mut self, name: &str, lines: &[String]) {
        let Some(inst) = self.instances.get_mut(name) else { return };
        for line in lines.iter().filter(|l| !l.trim().is_empty()) {
            let (allowed, suppressed) = inst.stderr_limit.admit(Instant::now());
            if suppressed > 0 {
                tracing::warn!("bar custom.{name}: {suppressed} stderr lines suppressed");
            }
            if allowed {
                tracing::warn!("bar custom.{name}: {line}");
            }
        }
    }

    fn on_stderr_closed(&mut self, name: &str) {
        if let Some(inst) = self.instances.get_mut(name) {
            inst.stderr = None;
        }
    }

    /// The command's stdout closed: reap it and restart after the backoff. The
    /// last output stays on screen.
    fn on_exit(&mut self, name: &str) {
        let Some(inst) = self.instances.get_mut(name) else { return };
        inst.stdout = None;
        if let Some(token) = inst.stderr.take() {
            self.handle.remove(token);
        }
        if let Some(child) = inst.child.take() {
            terminate_and_reap(child);
        }
        if inst.started.elapsed() >= BACKOFF_MAX {
            inst.backoff = BACKOFF_MIN;
        }
        tracing::warn!("bar custom.{name}: command exited; restarting in {:?}", inst.backoff);
        self.schedule_restart(name);
    }

    fn schedule_restart(&mut self, name: &str) {
        let Some(inst) = self.instances.get_mut(name) else { return };
        let delay = inst.backoff;
        inst.backoff = (inst.backoff * 2).min(BACKOFF_MAX);
        let restart_name = name.to_owned();
        let token = self.handle.insert_source(Timer::from_duration(delay), move |_, _, data: &mut RubixState| {
            data.bar_custom.restart(&restart_name);
            TimeoutAction::Drop
        });
        match token {
            Ok(token) => inst.restart = Some(token),
            Err(e) => tracing::warn!("bar custom.{name}: failed to schedule restart: {e}"),
        }
    }

    fn restart(&mut self, name: &str) {
        if let Some(inst) = self.instances.get_mut(name) {
            inst.restart = None;
        }
        self.start(name);
    }
}

impl Drop for CustomHost {
    fn drop(&mut self) {
        for inst in self.instances.values_mut() {
            if let Some(mut child) = inst.child.take() {
                kill_group(child.id(), libc::SIGKILL);
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
#[path = "bar_custom_tests.rs"]
mod tests;

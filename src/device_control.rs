//! Rubix as a client of the device-control protocol (`docs/specs/device-control.md`):
//! peripheral addons expose controls on `$XDG_RUNTIME_DIR/rubix/devices/*.sock`, and the
//! `DeviceControl` binding action sets them.
//!
//! All socket I/O is blocking and lives on background threads, so the compositor loop
//! never waits on an addon:
//! - a manager thread rescans the socket directory (woken early by a directory watch) and
//!   starts one reader thread per live addon, so addons that start later, restart or
//!   vanish are picked up without Rubix noticing anything but a channel message;
//! - a reader thread connects, subscribes, lists, then forwards every event;
//! - a writer thread per addon owns a second connection and sends sets and invokes in
//!   order, so a key press never blocks and two quick presses cannot reorder.
//!
//! Threads talk to the loop through one calloop channel of [`Update`]s; the loop keeps a
//! cache ([`DeviceControls`]) that dispatch, the IPC and the learn overlay read.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use rubix_device_kit::client::{discover_in, watch_discovery_in, AddonSocket, Client};
use rubix_device_kit::{Control, ControlKind, DeviceDescriptor, Error as KitError, Message};
use serde_json::Value as Json;

use crate::state::RubixState;

/// The value keywords of a `DeviceControl` action.
pub(crate) const KEYWORDS: [&str; 4] = ["Toggle", "Next", "Prev", "Invoke"];

/// What a resolved action asks the addon to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    Set(Json),
    Invoke,
}

/// A request for an addon's writer thread.
#[derive(Debug)]
pub(crate) struct Command {
    pub device: String,
    pub control: String,
    pub op: Op,
}

/// What the background threads tell the loop. `generation` tells a reconnect's messages
/// from a dead connection's late ones.
#[derive(Debug)]
pub(crate) enum Update {
    Up { addon: String, generation: u64, devices: Vec<DeviceDescriptor>, commands: mpsc::Sender<Command> },
    Down { addon: String, generation: u64 },
    Event { addon: String, generation: u64, event: Message },
}

// ---- keyword resolution (pure) ----

/// A load-time complaint about an action's value, or `None` when it is fine. Whether the
/// addon, device and control exist is deliberately not checked: the addon may be absent.
pub(crate) fn value_problem(device: &str, control: &str, value: &Json) -> Option<String> {
    if device.trim().is_empty() || control.trim().is_empty() {
        return Some("DeviceControl needs a device and a control".to_owned());
    }
    match value {
        Json::Null => Some("DeviceControl needs a value".to_owned()),
        Json::String(s) => KEYWORDS
            .iter()
            .find(|k| k.eq_ignore_ascii_case(s) && *k != s)
            .map(|k| format!("DeviceControl value '{s}' looks like the keyword {k}; keywords are case-sensitive")),
        _ => None,
    }
}

/// A number as JSON, integral when it is one (addons may deserialize integers only).
fn number(n: f64) -> Json {
    if n.fract() == 0.0 && n.abs() < 9e15 { Json::from(n as i64) } else { Json::from(n) }
}

fn index_of(options: &[rubix_device_kit::ControlOption], current: &Json) -> Option<usize> {
    current.as_str().and_then(|c| options.iter().position(|o| o.id == c))
}

/// What `value` does to `control`, or `None` when it cannot apply: the control is read
/// only, a keyword does not fit the kind, or a literal has the wrong shape.
pub(crate) fn resolve(control: &Control, value: &Json) -> Option<Op> {
    if !control.writable {
        return None;
    }
    let keyword = value.as_str().filter(|s| KEYWORDS.contains(s));
    match (&control.kind, keyword) {
        (ControlKind::Trigger, Some("Invoke")) => Some(Op::Invoke),
        (ControlKind::Trigger, _) | (_, Some("Invoke")) => None,
        (ControlKind::Toggle, Some("Toggle")) => Some(Op::Set(Json::Bool(!control.value.as_bool().unwrap_or(false)))),
        (ControlKind::Toggle, None) => value.is_boolean().then(|| Op::Set(value.clone())),
        (ControlKind::Choice { options }, Some(step @ ("Next" | "Prev"))) => {
            let n = options.len();
            if n == 0 {
                return None;
            }
            let next = step == "Next";
            let at = match (index_of(options, &control.value), next) {
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
                (None, true) => 0,
                (None, false) => n - 1,
            };
            Some(Op::Set(Json::String(options[at].id.clone())))
        }
        (ControlKind::Choice { options }, None) => {
            let id = value.as_str()?;
            options.iter().any(|o| o.id == id).then(|| Op::Set(value.clone()))
        }
        (ControlKind::Range { min, max, step, .. }, Some(dir @ ("Next" | "Prev"))) => {
            let now = control.value.as_f64().unwrap_or(*min);
            let moved = if dir == "Next" { now + step } else { now - step };
            Some(Op::Set(number(moved.clamp(*min, *max))))
        }
        (ControlKind::Range { .. }, None) => value.is_number().then(|| Op::Set(value.clone())),
        (ControlKind::Color, None) => value.is_string().then(|| Op::Set(value.clone())),
        (ControlKind::KeyColors { .. } | ControlKind::KeyRanges { .. }, None) => value.is_object().then(|| Op::Set(value.clone())),
        _ => None,
    }
}

/// Text typed in the learn overlay as an action value: `true`/`false`, a number, a JSON
/// object, or a string (keywords, option ids, colors).
pub(crate) fn parse_value_text(text: &str) -> Json {
    let text = text.trim();
    match text {
        "true" => return Json::Bool(true),
        "false" => return Json::Bool(false),
        _ => {}
    }
    if let Ok(n) = text.parse::<f64>() {
        if n.is_finite() {
            return number(n);
        }
    }
    if text.starts_with('{') {
        if let Ok(v @ Json::Object(_)) = serde_json::from_str(text) {
            return v;
        }
    }
    Json::String(text.to_owned())
}

// ---- the cache ----

struct AddonCache {
    generation: u64,
    devices: Vec<DeviceDescriptor>,
    commands: mpsc::Sender<Command>,
}

/// Descriptors and values of every connected addon, plus the way to send them commands.
#[derive(Default)]
pub(crate) struct DeviceControls {
    addons: BTreeMap<String, AddonCache>,
}

impl DeviceControls {
    pub(crate) fn apply(&mut self, update: Update) {
        match update {
            Update::Up { addon, generation, devices, commands } => {
                if self.addons.get(&addon).is_some_and(|a| a.generation > generation) {
                    return;
                }
                tracing::info!("device-control addon {addon} connected ({} devices)", devices.len());
                self.addons.insert(addon, AddonCache { generation, devices, commands });
            }
            Update::Down { addon, generation } => {
                if self.addons.get(&addon).is_some_and(|a| a.generation == generation) {
                    tracing::info!("device-control addon {addon} disconnected");
                    self.addons.remove(&addon);
                }
            }
            Update::Event { addon, generation, event } => {
                let Some(cache) = self.addons.get_mut(&addon).filter(|a| a.generation == generation) else { return };
                apply_event(&mut cache.devices, event);
            }
        }
    }

    fn find(&self, device: &str, control: &str) -> Option<(&AddonCache, &Control)> {
        self.addons.values().find_map(|a| {
            let c = a.devices.iter().find(|d| d.info.device == device)?.controls.iter().find(|c| c.control == control)?;
            Some((a, c))
        })
    }

    /// Whether the action can run now: the control exists and the value fits its kind.
    pub(crate) fn applies(&self, device: &str, control: &str, value: &Json) -> bool {
        self.find(device, control).is_some_and(|(_, c)| resolve(c, value).is_some())
    }

    /// Send the action to the addon without waiting. The cache takes the new value at
    /// once, so a second press before the addon's `value_changed` steps from it; the
    /// event then confirms or corrects it. Returns whether anything was sent.
    pub(crate) fn run(&mut self, device: &str, control: &str, value: &Json) -> bool {
        let Some((cache, c)) = self.find(device, control) else { return false };
        let Some(op) = resolve(c, value) else { return false };
        let sent = cache.commands.send(Command { device: device.to_owned(), control: control.to_owned(), op: op.clone() }).is_ok();
        let scalar = matches!(c.kind, ControlKind::Toggle | ControlKind::Choice { .. } | ControlKind::Range { .. } | ControlKind::Color);
        if let (true, true, Op::Set(new)) = (sent, scalar, op) {
            for a in self.addons.values_mut() {
                let found = a.devices.iter_mut().filter(|d| d.info.device == device).flat_map(|d| d.controls.iter_mut()).find(|c| c.control == control);
                if let Some(c) = found {
                    c.value = new;
                    break;
                }
            }
        }
        sent
    }

    /// Every connected addon's devices, by addon name.
    pub(crate) fn snapshot(&self) -> Vec<(String, Vec<DeviceDescriptor>)> {
        self.addons.iter().map(|(name, a)| (name.clone(), a.devices.clone())).collect()
    }

    /// Every device, for the learn overlay.
    pub(crate) fn all_devices(&self) -> Vec<DeviceDescriptor> {
        self.addons.values().flat_map(|a| a.devices.iter().cloned()).collect()
    }
}

fn apply_event(devices: &mut Vec<DeviceDescriptor>, event: Message) {
    match event {
        Message::DeviceAdded(d) => match devices.iter_mut().find(|x| x.info.device == d.info.device) {
            Some(slot) => *slot = d,
            None => devices.push(d),
        },
        Message::DeviceRemoved { device } => devices.retain(|d| d.info.device != device),
        Message::ValueChanged { device, control, value } => {
            let found = devices.iter_mut().filter(|d| d.info.device == device).flat_map(|d| d.controls.iter_mut()).find(|c| c.control == control);
            if let Some(c) = found {
                c.value = value;
            }
        }
        Message::ControlsChanged { device, controls } => {
            if let Some(d) = devices.iter_mut().find(|d| d.info.device == device) {
                d.controls = controls;
            }
        }
        _ => {}
    }
}

// ---- threads ----

type Sink = Arc<dyn Fn(Update) -> bool + Send + Sync>;

const CLIENT_NAME: &str = "rubix";

/// Start the manager thread for `dir`; `sink` hands each update to the loop and returns
/// false once the loop is gone.
fn spawn_manager(dir: PathBuf, sink: Sink) {
    let spawned = std::thread::Builder::new().name("deviceControl".into()).spawn(move || manager(&dir, &sink));
    if let Err(e) = spawned {
        tracing::warn!("device control: could not start its thread: {e}");
    }
}

fn manager(dir: &Path, sink: &Sink) {
    let watch = watch_discovery_in(dir).map_err(|e| tracing::warn!("device control: not watching {}: {e}", dir.display())).ok();
    let mut readers: HashMap<String, std::thread::JoinHandle<()>> = HashMap::new();
    let mut generation = 0u64;
    loop {
        for socket in discover_in(dir) {
            if readers.get(&socket.addon).is_some_and(|h| !h.is_finished()) {
                continue;
            }
            readers.remove(&socket.addon);
            generation += 1;
            let (sink, name) = (sink.clone(), socket.addon.clone());
            let g = generation;
            if let Ok(h) = std::thread::Builder::new().name(format!("deviceControl:{name}")).spawn(move || reader(socket, g, &sink)) {
                readers.insert(name, h);
            }
        }
        // A failed connect (stale socket, addon mid-start) is retried on the next tick.
        match &watch {
            Some(w) => {
                let _ = w.events.recv_timeout(Duration::from_secs(1));
                while w.events.try_recv().is_ok() {}
            }
            None => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}

fn reader(socket: AddonSocket, generation: u64, sink: &Sink) {
    let Ok(mut client) = Client::connect(&socket.path, CLIENT_NAME) else { return };
    // Subscribe before listing: events that arrive in between are queued by the client
    // and replayed on top of the list, which they only ever refresh.
    if client.subscribe().is_err() {
        return;
    }
    let Ok(devices) = client.list_devices() else { return };
    let (commands, rx) = mpsc::channel();
    let path = socket.path.clone();
    if std::thread::Builder::new().name(format!("deviceControlWrite:{}", socket.addon)).spawn(move || writer(&path, rx)).is_err() {
        return;
    }
    let addon = socket.addon;
    if !sink(Update::Up { addon: addon.clone(), generation, devices, commands }) {
        return;
    }
    loop {
        match client.next_event(Some(Duration::from_secs(30))) {
            Ok(Some(event)) => {
                if !sink(Update::Event { addon: addon.clone(), generation, event }) {
                    return;
                }
            }
            Ok(None) => {}
            Err(_) => break,
        }
    }
    sink(Update::Down { addon, generation });
}

/// Runs until the loop drops the cache's sender (the addon went away).
fn writer(path: &Path, commands: mpsc::Receiver<Command>) {
    let mut client: Option<Client> = None;
    for cmd in commands {
        for _attempt in 0..2 {
            if client.is_none() {
                client = Client::connect(path, CLIENT_NAME).ok();
            }
            let Some(c) = client.as_mut() else { break };
            let result = match &cmd.op {
                Op::Set(value) => c.set(&cmd.device, &cmd.control, value.clone(), true),
                Op::Invoke => c.invoke(&cmd.device, &cmd.control),
            };
            match result {
                Ok(()) => break,
                Err(KitError::Remote(message)) => {
                    tracing::warn!("device control {}/{}: {message}", cmd.device, cmd.control);
                    break;
                }
                Err(_) => client = None,
            }
        }
    }
}

/// Wire the channel into the event loop and start discovering addons.
pub(crate) fn init(event_loop: &smithay::reexports::calloop::EventLoop<'static, RubixState>) {
    use smithay::reexports::calloop::channel;
    let (tx, rx) = channel::channel::<Update>();
    let inserted = event_loop.handle().insert_source(rx, |event, _, data: &mut RubixState| {
        if let channel::Event::Msg(update) = event {
            data.device_controls.apply(update);
            if data.learn_open() {
                data.learn_refresh_controls();
            }
        }
    });
    if inserted.is_err() {
        tracing::warn!("device control channel failed; addon controls are unavailable");
        return;
    }
    // `Mutex` only for `Sync`: the sink is shared across the manager's reader threads.
    let tx = std::sync::Mutex::new(tx);
    let sink: Sink = Arc::new(move |u| tx.lock().is_ok_and(|tx| tx.send(u).is_ok()));
    spawn_manager(rubix_device_kit::devices_dir(), sink);
}

#[cfg(test)]
#[path = "device_control_tests.rs"]
mod tests;

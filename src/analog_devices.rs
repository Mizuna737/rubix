//! Raw evdev access for analog devices.
//!
//! libinput ignores devices that report only ABS axes, so an analog addon's
//! uinput device never reaches `udev.rs`'s libinput source. Rubix finds such
//! devices itself: a node qualifies when its vendor:product and name match a
//! device profile that declares `[[axis]]` entries. Candidates are read from
//! sysfs (no open needed), then opened through the session (logind or seatd
//! hand over an fd for any seat input node, which is also how libinput gets
//! its devices; with no session, as under winit, a plain open is tried and
//! needs read access to `/dev/input`).
//!
//! Each opened node is a calloop source that reads whatever is pending and
//! never blocks. Hotplug watches `/dev/input` with inotify and rescans, which
//! is idempotent: new nodes open, vanished ones close. A VT switch closes all
//! of them and a rescan on return reopens them.

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};

use crate::analog::normalize;
use crate::state::RubixState;

/// Opens an input node through the session; None when it could not.
pub type SessionOpen = Box<dyn FnMut(&Path) -> Option<OwnedFd>>;

/// How long a node with keys waits for libinput to claim it before analog
/// opens it anyway (libinput ignores some, e.g. joysticks).
const LIBINPUT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
struct Axis {
    abs_code: u16,
    key_code: u16,
    min: i32,
    max: i32,
}

pub struct OpenAnalog {
    token: RegistrationToken,
    /// A dup of the source's fd: same open file description, so reads from
    /// either side consume the one queue.
    fd: OwnedFd,
    axes: Vec<Axis>,
}

impl OpenAnalog {
    pub fn has_key(&self, code: u16) -> bool {
        self.axes.iter().any(|a| a.key_code == code)
    }
}

#[derive(Debug)]
struct Candidate {
    node: String,
    path: PathBuf,
    vendor: u16,
    product: u16,
    name: String,
}

const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const SYN_DROPPED: u16 = 3;

/// `EVIOCGABS(abs)`: `_IOR('E', 0x40 + abs, struct input_absinfo)`.
fn eviocgabs(abs: u16) -> libc::c_ulong {
    (2 << 30) | (std::mem::size_of::<AbsInfo>() as libc::c_ulong) << 16 | (0x45 << 8) | (0x40 + abs as libc::c_ulong)
}

#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

fn abs_info(fd: &OwnedFd, abs: u16) -> Option<AbsInfo> {
    let mut info = AbsInfo::default();
    // SAFETY: EVIOCGABS writes one input_absinfo into the buffer.
    let rc = unsafe { libc::ioctl(fd.as_raw_fd(), eviocgabs(abs), &mut info as *mut AbsInfo) };
    (rc >= 0).then_some(info)
}

fn read_sysfs(node: &str, file: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/input/{node}/device/{file}")).ok().map(|s| s.trim().to_owned())
}

/// Every `eventN` node with at least one ABS axis, per sysfs.
fn candidates() -> Vec<Candidate> {
    let Ok(entries) = std::fs::read_dir("/sys/class/input") else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let node = entry.file_name().to_string_lossy().into_owned();
        if !node.strip_prefix("event").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        // devtmpfs drops the node before sysfs forgets the device.
        if !Path::new("/dev/input").join(&node).exists() {
            continue;
        }
        let has_abs = read_sysfs(&node, "capabilities/abs")
            .is_some_and(|caps| caps.split_whitespace().any(|w| u64::from_str_radix(w, 16).is_ok_and(|v| v != 0)));
        if !has_abs {
            continue;
        }
        let id = |file: &str| read_sysfs(&node, file).and_then(|v| u16::from_str_radix(&v, 16).ok());
        let (Some(vendor), Some(product)) = (id("id/vendor"), id("id/product")) else { continue };
        let name = read_sysfs(&node, "name").unwrap_or_default();
        out.push(Candidate { path: Path::new("/dev/input").join(&node), node, vendor, product, name });
    }
    out.sort_by(|a, b| a.node.cmp(&b.node));
    out
}

/// Drain whatever the node has pending. Returns false when it is gone.
fn read_events(fd: &OwnedFd, axes: &[Axis], samples: &mut Vec<(u16, u8)>) -> bool {
    const BATCH: usize = 32;
    let size = std::mem::size_of::<libc::input_event>();
    // SAFETY: input_event is plain old data; zeroed is a valid value.
    let mut buf: [libc::input_event; BATCH] = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: the buffer is BATCH events long and read writes at most that many bytes.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), size * BATCH) };
        if n < 0 {
            return std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        }
        if n == 0 {
            return false;
        }
        for ev in &buf[..n as usize / size] {
            match (ev.type_, ev.code) {
                (EV_ABS, code) => {
                    if let Some(axis) = axes.iter().find(|a| a.abs_code == code) {
                        samples.push((axis.key_code, normalize(ev.value, axis.min, axis.max)));
                    }
                }
                (EV_SYN, SYN_DROPPED) => {
                    for axis in axes {
                        if let Some(info) = abs_info(fd, axis.abs_code) {
                            samples.push((axis.key_code, normalize(info.value, axis.min, axis.max)));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl RubixState {
    fn open_analog_node(&mut self, c: &Candidate) -> Option<OwnedFd> {
        // logind hands a device to one TakeDevice per session: taking a node
        // that also has keys would lock libinput out of it whenever we get there
        // first. Open those directly (the seat ACL allows it) and leave the
        // session open to axis-only nodes libinput never claims.
        let plain = || {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY)
                .open(&c.path)
                .ok()
                .map(OwnedFd::from)
        };
        let has_keys = read_sysfs(&c.node, "capabilities/key")
            .is_some_and(|caps| caps.split_whitespace().any(|w| u64::from_str_radix(w, 16).is_ok_and(|v| v != 0)));
        let opened = if has_keys { plain() } else { self.analog_session.as_mut().and_then(|open| open(&c.path)).or_else(plain) };
        if opened.is_none() && self.analog_warned.insert(c.node.clone()) {
            tracing::warn!("analog: could not open {} ({} {:04x}:{:04x})", c.path.display(), c.name, c.vendor, c.product);
        }
        opened
    }

    /// Open the analog nodes that appeared and close the ones that left.
    pub fn analog_rescan(&mut self) {
        let found = candidates();
        let gone: Vec<String> = self.analog_open.keys().filter(|n| !found.iter().any(|c| &c.node == *n)).cloned().collect();
        for node in gone {
            self.analog_close(&node);
        }
        self.analog_seen.retain(|n, _| found.iter().any(|c| &c.node == n));
        self.analog_warned.retain(|n| found.iter().any(|c| &c.node == n));
        for c in found {
            if self.analog_open.contains_key(&c.node) {
                continue;
            }
            let Some(profile) = self.device_profiles.axes_for(c.vendor, c.product, &c.name).cloned() else { continue };
            // A node with keys is libinput's to open first: the inotify event
            // can beat libinput's udev hotplug, and opening it here would
            // starve libinput of the keyboard. Wait for its DeviceAdded (which
            // rescans), or the grace period if libinput never takes it.
            let has_keys = read_sysfs(&c.node, "capabilities/key")
                .is_some_and(|caps| caps.split_whitespace().any(|w| u64::from_str_radix(w, 16).is_ok_and(|v| v != 0)));
            if has_keys && self.devices.for_node(&c.node).is_none() {
                let waited = self.analog_seen.entry(c.node.clone()).or_insert_with(std::time::Instant::now).elapsed();
                if waited < LIBINPUT_GRACE {
                    self.analog_schedule_retry(LIBINPUT_GRACE - waited);
                    continue;
                }
            }
            let Some(fd) = self.open_analog_node(&c) else { continue };
            let axes: Vec<Axis> = profile
                .axes
                .iter()
                .filter_map(|a| {
                    let info = abs_info(&fd, a.abs_code)?;
                    Some(Axis { abs_code: a.abs_code, key_code: a.key_code, min: info.minimum, max: info.maximum })
                })
                .collect();
            if axes.is_empty() {
                tracing::debug!("analog: {} matches profile '{}' but reports none of its axes", c.node, profile.name);
                continue;
            }
            let node = c.node.clone();
            let Ok(drain_fd) = fd.try_clone() else { continue };
            let drain_axes = axes.clone();
            let source = Generic::new(fd, Interest::READ, Mode::Level);
            let inserted = self.loop_handle.insert_source(source, move |_, fd, data: &mut RubixState| {
                let mut samples = Vec::new();
                // SAFETY: the fd is owned by this source and outlives the call.
                let alive = read_events(unsafe { fd.get_mut() }, &axes, &mut samples);
                for (key_code, depth) in samples {
                    data.analog_sample(&node, key_code, depth);
                }
                if alive {
                    return Ok(PostAction::Continue);
                }
                data.analog_forget(&node);
                Ok(PostAction::Remove)
            });
            let token = match inserted {
                Ok(token) => token,
                Err(e) => {
                    tracing::warn!("analog: could not watch {}: {e}", c.node);
                    continue;
                }
            };
            // The same physical device may already be known through libinput
            // (its digital keys): join that logical device rather than split it.
            let group = crate::devices::usb_group(&c.node).unwrap_or_else(|| {
                self.devices.all().iter().find(|d| d.vendor == c.vendor && d.product == c.product).map_or(u64::MAX, |d| d.group)
            });
            self.analog_open.insert(c.node.clone(), OpenAnalog { token, fd: drain_fd, axes: drain_axes });
            tracing::info!("analog: opened {} '{}' {:04x}:{:04x} with {} axes", c.node, c.name, c.vendor, c.product, profile.axes.len());
            let virtual_node = crate::devices::is_virtual_node(&c.node);
            self.device_added(crate::devices::NodeInfo {
                node: c.node,
                vendor: c.vendor,
                product: c.product,
                name: c.name,
                group,
                keyboard: false,
                pointer: false,
                typing_keys: false,
                virtual_node,
            });
        }
    }

    fn analog_schedule_retry(&mut self, delay: std::time::Duration) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        if self.analog_retry_pending {
            return;
        }
        self.analog_retry_pending = true;
        let _ = self.loop_handle.insert_source(Timer::from_duration(delay), |_, _, data: &mut RubixState| {
            data.analog_retry_pending = false;
            data.analog_rescan();
            TimeoutAction::Drop
        });
    }

    /// Apply the depth samples already queued on `node` ahead of a key edge
    /// from it, so a fast tap's peak is not lost to loop wakeup ordering.
    pub(crate) fn analog_drain(&mut self, node: &str) {
        let Some(open) = self.analog_open.get(node) else { return };
        let mut samples = Vec::new();
        read_events(&open.fd, &open.axes, &mut samples);
        for (key_code, depth) in samples {
            self.analog_sample(node, key_code, depth);
        }
    }

    /// A node's source removed itself (read failed): drop the bookkeeping only.
    fn analog_forget(&mut self, node: &str) {
        if self.analog_open.remove(node).is_some() {
            self.device_removed(node);
        }
    }

    fn analog_close(&mut self, node: &str) {
        if let Some(open) = self.analog_open.remove(node) {
            self.loop_handle.remove(open.token);
            self.device_removed(node);
        }
    }

    /// VT switch away: give every node back.
    pub fn analog_close_all(&mut self) {
        let nodes: Vec<String> = self.analog_open.keys().cloned().collect();
        for node in nodes {
            self.analog_close(&node);
        }
    }

    /// Watch `/dev/input` so plugging an analog device in (or out) takes effect
    /// at once. Best-effort: without it a rescan still happens on VT return.
    pub fn analog_init(&mut self, session_open: Option<SessionOpen>) {
        use calloop_notify::notify::event::EventKind;
        use calloop_notify::notify::{RecursiveMode, Watcher};
        use calloop_notify::NotifySource;
        self.analog_session = session_open;
        match NotifySource::new() {
            Ok(mut source) => match source.watch(Path::new("/dev/input"), RecursiveMode::NonRecursive) {
                Ok(()) => {
                    let _ = self.loop_handle.insert_source(source, |event, _, data: &mut RubixState| {
                        if matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_)) {
                            data.analog_rescan();
                        }
                    });
                }
                Err(e) => tracing::warn!("analog: cannot watch /dev/input ({e}); devices are found at startup only"),
            },
            Err(e) => tracing::warn!("analog: cannot create a watcher ({e}); devices are found at startup only"),
        }
        self.analog_rescan();
    }
}

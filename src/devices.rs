//! The input device registry: every libinput node, grouped into the logical
//! device the user thinks of (the Tartarus exposes several nodes).
//!
//! Pure bookkeeping, fed by the libinput `DeviceAdded`/`DeviceRemoved` events
//! in `udev.rs`. Nodes join one logical device when libinput reports the same
//! device group and the same vendor:product.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::remap::DeviceIdent;

/// One evdev node as libinput reports it.
#[derive(Clone, Debug)]
pub struct NodeInfo {
    /// libinput sysname, e.g. `event7`; identifies the node in events.
    pub node: String,
    pub vendor: u16,
    pub product: u16,
    pub name: String,
    /// libinput device-group identity; nodes of one physical device share it.
    pub group: u64,
    pub keyboard: bool,
    pub pointer: bool,
    /// Has a key in the typing range (see `has_typing_keys`), not just media/power keys.
    pub typing_keys: bool,
    /// The node lives under `/devices/virtual/` (uinput, keyd, ...), not on a bus.
    pub virtual_node: bool,
}

/// Whether an evdev node sits under `/devices/virtual/` in sysfs.
pub fn is_virtual_node(sysname: &str) -> bool {
    std::fs::canonicalize(format!("/sys/class/input/{sysname}")).is_ok_and(|p| p.starts_with("/sys/devices/virtual/"))
}

/// A group id for nodes that share one USB device (every interface of a Tartarus), derived
/// from sysfs so it is the same whichever of libinput or the analog scan reports a node first
/// and whichever libinput group object it hands out. None off USB (virtual, Bluetooth, PS/2).
pub fn usb_group(sysname: &str) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let path = std::fs::canonicalize(format!("/sys/class/input/{sysname}")).ok()?;
    usb_device_dir(&path).map(|dir| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        dir.hash(&mut hasher);
        hasher.finish()
    })
}

/// The path of the USB device above a sysfs input node: the parent of the `1-6:1.0`-style
/// interface directory.
fn usb_device_dir(path: &std::path::Path) -> Option<&std::path::Path> {
    path.ancestors().find(|a| {
        a.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.split_once(':').is_some_and(|(dev, iface)| dev.contains('-') && dev.bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'.') && iface.contains('.'))
        })
    })?.parent()
}

/// A key in `KEY_ESC..=KEY_DELETE` (codes 1..=111): letters, digits, function, keypad and
/// navigation keys. Media, volume and power keys (113 and up) do not count.
pub fn has_typing_keys(mut has_key: impl FnMut(u16) -> bool) -> bool {
    (1..=111u16).any(&mut has_key)
}

/// Whether the sysfs `capabilities/rel` bitmap (space-separated hex words, most significant
/// first, 64 bits each on this platform) has a bit set.
pub fn rel_bit(caps: &str, bit: usize) -> bool {
    let words: Vec<&str> = caps.split_whitespace().collect();
    let Some(word) = words.len().checked_sub(1 + bit / 64).and_then(|i| words.get(i)) else { return false };
    u64::from_str_radix(word, 16).is_ok_and(|w| w >> (bit % 64) & 1 == 1)
}

/// Whether an evdev node reports a vertical and a horizontal wheel (REL_WHEEL / REL_HWHEEL,
/// or their high-resolution twins).
pub fn wheel_axes(sysname: &str) -> (bool, bool) {
    let Ok(caps) = std::fs::read_to_string(format!("/sys/class/input/{sysname}/device/capabilities/rel")) else { return (false, false) };
    (rel_bit(&caps, 8) || rel_bit(&caps, 11), rel_bit(&caps, 6) || rel_bit(&caps, 12))
}

/// Whether a device belongs in the app's main list: virtual devices that did not join a
/// physical one never do; otherwise a matched profile, typing keys or a pointer qualify.
pub fn is_relevant(physical: bool, has_profile: bool, typing_keys: bool, pointer: bool) -> bool {
    physical && (has_profile || typing_keys || pointer)
}

#[derive(Clone, Debug)]
pub struct LogicalDevice {
    pub id: u32,
    pub vendor: u16,
    pub product: u16,
    /// The shortest node name (ties: alphabetical), which is the bare product
    /// name rather than "... Keyboard" / "... Consumer Control".
    pub name: String,
    pub group: u64,
    pub nodes: Vec<String>,
    pub keyboard: bool,
    pub pointer: bool,
    /// A node reports a vertical / horizontal scroll wheel.
    pub wheel: bool,
    pub hwheel: bool,
    pub typing_keys: bool,
    /// At least one node is a real bus device; false for a purely virtual device.
    pub physical: bool,
    /// Display name of the matched profile, if any (set by `set_profile_names`).
    pub profile: Option<String>,
    /// Keys and buttons seen from this device: the fallback key list for
    /// devices with no profile.
    pub seen_keys: BTreeSet<u16>,
    node_names: Vec<(String, String)>,
}

impl LogicalDevice {
    pub fn ident(&self) -> DeviceIdent<'_> {
        DeviceIdent { vendor: self.vendor, product: self.product, name: &self.name }
    }

    fn refresh_name(&mut self) {
        if let Some((_, name)) = self
            .node_names
            .iter()
            .min_by(|(_, a), (_, b)| a.len().cmp(&b.len()).then_with(|| a.cmp(b)))
        {
            self.name = name.clone();
        }
    }
}

pub struct NodeAdded {
    pub device: u32,
    pub new_device: bool,
    /// A virtual-only device just gained its physical node: its listing changed.
    pub became_physical: bool,
}

pub struct NodeRemoved {
    pub device: u32,
    pub device_gone: bool,
}

#[derive(Default)]
pub struct DeviceRegistry {
    devices: Vec<LogicalDevice>,
    next_id: u32,
}

impl DeviceRegistry {
    pub fn add_node(&mut self, info: NodeInfo) -> NodeAdded {
        // A node announced twice (resume) must not be counted twice.
        // The analog scan may have claimed it before libinput: keep what libinput knows.
        if let Some(existing) = self.devices.iter_mut().find(|d| d.nodes.contains(&info.node)) {
            existing.keyboard |= info.keyboard;
            existing.pointer |= info.pointer;
            existing.typing_keys |= info.typing_keys;
            return NodeAdded { device: existing.id, new_device: false, became_physical: false };
        }
        let same_ids = |d: &LogicalDevice| d.vendor == info.vendor && d.product == info.product;
        // A virtual node (tartarusControl's uinput twin) joins the physical device with
        // the same ids; a physical node adopts a virtual-only device that got here first.
        // Two identical physical devices stay apart: only their own group joins them.
        let found = self.devices.iter().position(|d| same_ids(d) && d.group == info.group).or_else(|| {
            if info.virtual_node {
                self.devices.iter().position(|d| same_ids(d) && d.physical)
            } else {
                self.devices.iter().position(|d| same_ids(d) && !d.physical)
            }
        });
        match found {
            Some(index) => {
                let device = &mut self.devices[index];
                let became_physical = !device.physical && !info.virtual_node;
                if became_physical {
                    device.physical = true;
                    device.group = info.group;
                }
                let (wheel, hwheel) = wheel_axes(&info.node);
                device.wheel |= wheel;
                device.hwheel |= hwheel;
                device.nodes.push(info.node.clone());
                device.node_names.push((info.node, info.name));
                device.keyboard |= info.keyboard;
                device.pointer |= info.pointer;
                device.typing_keys |= info.typing_keys;
                device.refresh_name();
                NodeAdded { device: device.id, new_device: false, became_physical }
            }
            None => {
                self.next_id += 1;
                let (wheel, hwheel) = wheel_axes(&info.node);
                self.devices.push(LogicalDevice {
                    id: self.next_id,
                    vendor: info.vendor,
                    product: info.product,
                    name: info.name.clone(),
                    group: info.group,
                    nodes: vec![info.node.clone()],
                    keyboard: info.keyboard,
                    pointer: info.pointer,
                    wheel,
                    hwheel,
                    typing_keys: info.typing_keys,
                    physical: !info.virtual_node,
                    profile: None,
                    seen_keys: BTreeSet::new(),
                    node_names: vec![(info.node, info.name)],
                });
                NodeAdded { device: self.next_id, new_device: true, became_physical: false }
            }
        }
    }

    pub fn remove_node(&mut self, node: &str) -> Option<NodeRemoved> {
        let index = self.devices.iter().position(|d| d.nodes.iter().any(|n| n == node))?;
        let device = &mut self.devices[index];
        device.nodes.retain(|n| n != node);
        device.node_names.retain(|(n, _)| n != node);
        let id = device.id;
        if device.nodes.is_empty() {
            self.devices.remove(index);
            return Some(NodeRemoved { device: id, device_gone: true });
        }
        device.refresh_name();
        Some(NodeRemoved { device: id, device_gone: false })
    }

    pub fn for_node(&self, node: &str) -> Option<&LogicalDevice> {
        self.devices.iter().find(|d| d.nodes.iter().any(|n| n == node))
    }

    pub fn for_node_mut(&mut self, node: &str) -> Option<&mut LogicalDevice> {
        self.devices.iter_mut().find(|d| d.nodes.iter().any(|n| n == node))
    }

    pub fn get(&self, id: u32) -> Option<&LogicalDevice> {
        self.devices.iter().find(|d| d.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut LogicalDevice> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    pub fn all(&self) -> &[LogicalDevice] {
        &self.devices
    }
}

/// What later pipeline stages need to know about the device behind an event.
#[derive(Clone, Debug)]
pub struct EventDevice {
    pub node: String,
    pub device: Option<u32>,
}

#[derive(Clone, Serialize)]
pub struct DeviceView {
    pub id: u32,
    pub name: String,
    pub vendor_product: String,
    pub profile: Option<String>,
    pub nodes: Vec<String>,
    pub keyboard: bool,
    pub pointer: bool,
    pub wheel: bool,
    pub hwheel: bool,
    /// Keys and buttons seen so far, by config name (code number when unnamed).
    pub seen_keys: Vec<String>,
    /// Shown in the app's main list: see `is_relevant`.
    pub relevant: bool,
}

impl From<&LogicalDevice> for DeviceView {
    fn from(d: &LogicalDevice) -> Self {
        DeviceView {
            id: d.id,
            name: d.name.clone(),
            vendor_product: format!("{:04x}:{:04x}", d.vendor, d.product),
            profile: d.profile.clone(),
            nodes: d.nodes.clone(),
            keyboard: d.keyboard,
            pointer: d.pointer,
            wheel: d.wheel,
            hwheel: d.hwheel,
            relevant: is_relevant(d.physical, d.profile.is_some(), d.typing_keys, d.pointer),
            seen_keys: d
                .seen_keys
                .iter()
                .map(|c| crate::evdev_keys::key_name(*c).map_or_else(|| c.to_string(), str::to_owned))
                .collect(),
        }
    }
}

#[cfg(test)]
#[path = "devices_tests.rs"]
mod tests;

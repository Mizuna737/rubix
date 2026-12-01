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
        if let Some(existing) = self.devices.iter().find(|d| d.nodes.contains(&info.node)) {
            return NodeAdded { device: existing.id, new_device: false };
        }
        let found = self
            .devices
            .iter_mut()
            .find(|d| d.group == info.group && d.vendor == info.vendor && d.product == info.product);
        match found {
            Some(device) => {
                device.nodes.push(info.node.clone());
                device.node_names.push((info.node, info.name));
                device.keyboard |= info.keyboard;
                device.pointer |= info.pointer;
                device.refresh_name();
                NodeAdded { device: device.id, new_device: false }
            }
            None => {
                self.next_id += 1;
                self.devices.push(LogicalDevice {
                    id: self.next_id,
                    vendor: info.vendor,
                    product: info.product,
                    name: info.name.clone(),
                    group: info.group,
                    nodes: vec![info.node.clone()],
                    keyboard: info.keyboard,
                    pointer: info.pointer,
                    profile: None,
                    seen_keys: BTreeSet::new(),
                    node_names: vec![(info.node, info.name)],
                });
                NodeAdded { device: self.next_id, new_device: true }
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
#[allow(dead_code)] // read by the gesture and binding stages in batch 2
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
    /// Keys and buttons seen so far, by config name (code number when unnamed).
    pub seen_keys: Vec<String>,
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

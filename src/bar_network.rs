//! The network module: the primary interface's state, addresses, link speed
//! and rates read from /proc and /sys (no daemon needed), optional Wi-Fi
//! details and controls from `bar_network_wifi`, and VPN toggles built on the
//! stateful menu items of `bar_status`.

use std::time::{Duration, Instant};

use crate::bar_layout::Orientation;
use crate::bar_modules::{
    color32_to_rgba, text_item_colored, BarModule, ClickButton, EdgeInfo, LevelBarGlow, ModuleAction,
    ModuleContext, ModuleEvent, KEY_FILL, KEY_TRACK,
};
use crate::bar_network_wifi::{backend, WifiState};
use crate::bar_popup::{MenuItem, MenuItemKind, MenuSource};
use crate::bar_scene::{BarScene, ItemKind, LocalRect};
use crate::bar_status::{probe_if_stale, separator_item, with_user_items};
use crate::config::{BarMenuEntry, BarNetworkConfig};

pub(crate) const ID_WIFI_TOGGLE: i32 = 1;
pub(crate) const ID_RESCAN: i32 = 2;
const ID_NETWORKS: i32 = 3;
/// Access-point menu ids: this plus the index in the Wi-Fi snapshot's list.
const ID_AP_BASE: i32 = 100;

const KEY_ICON: u64 = 20;
const KEY_BADGE: u64 = 21;
const KEY_LABEL: u64 = 22;
const KEY_RATES: u64 = 23;
const GAP: f32 = 6.0;
const VERTICAL_GAP: f32 = 2.0;
const BAR_LENGTH_H: f32 = 40.0;
const BAR_LENGTH_V: f32 = 36.0;
const BAR_THICKNESS: f32 = 4.0;
const MUTED_ALPHA: f32 = 0.6;
const ICON_WIRED: &str = "\u{f0200}";
const ICON_WIFI: &str = "\u{f05a9}";
const ICON_OFF: &str = "\u{f05aa}";
const ICON_LOCK: &str = "\u{f033e}";
/// Widest rates text, so the module's width does not follow the numbers.
const RATES_WIDEST: &str = "\u{2193}000.0M \u{2191}000.0M";

// ---- pure parsers ----

/// Interfaces that are never the primary one.
fn builtin_ignored(name: &str) -> bool {
    name == "lo" || ["docker", "br-", "virbr", "veth"].iter().any(|p| name.starts_with(p))
}

pub(crate) fn is_ignored(name: &str, extra: &[String]) -> bool {
    builtin_ignored(name) || extra.iter().any(|g| crate::bar_status::glob_match(g, name))
}

/// The interface of the default IPv4 route with the lowest metric, from
/// `/proc/net/route`, skipping ignored interfaces. Ties go to the name that sorts first.
pub(crate) fn default_route_interface(text: &str, extra: &[String]) -> Option<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let (iface, dest, flags, metric, mask) = (f.first()?, f.get(1)?, f.get(3)?, f.get(6)?, f.get(7)?);
            let up = u32::from_str_radix(flags, 16).ok()? & 1 != 0;
            let default = u32::from_str_radix(dest, 16).ok()? == 0 && u32::from_str_radix(mask, 16).ok()? == 0;
            if !(up && default && !is_ignored(iface, extra)) {
                return None;
            }
            Some((metric.parse::<u32>().ok()?, iface.to_string()))
        })
        .min()
        .map(|(_, iface)| iface)
}

/// Bytes per second between two counter reads; 0 when the counter went backwards
/// (interface reset) or no time passed.
pub(crate) fn rate_between(prev: u64, cur: u64, secs: f32) -> f32 {
    match cur.checked_sub(prev) {
        Some(delta) if secs > 0.0 => delta as f32 / secs,
        _ => 0.0,
    }
}

pub(crate) fn format_rate(bytes_per_s: f32) -> String {
    const K: f32 = 1024.0;
    let v = bytes_per_s.max(0.0);
    if v < K {
        format!("{}B", v.round() as u32)
    } else if v < K * K {
        format!("{}K", (v / K).round() as u32)
    } else if v < K * K * K {
        format!("{:.1}M", v / (K * K))
    } else {
        format!("{:.1}G", v / (K * K * K))
    }
}

// ---- sysfs ----

#[derive(Clone, Debug, PartialEq)]
struct Link {
    name: String,
    wireless: bool,
    up: bool,
    speed_mbps: Option<u32>,
    addrs: Vec<String>,
    /// Link quality from /sys when no Wi-Fi daemon reports one, percent.
    sys_signal: Option<u8>,
}

fn sys_read(name: &str, file: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/net/{name}/{file}")).ok().map(|s| s.trim().to_owned())
}

fn is_up(name: &str) -> bool {
    match sys_read(name, "operstate").as_deref() {
        Some("up") => true,
        Some("unknown") => sys_read(name, "carrier").as_deref() == Some("1"),
        _ => false,
    }
}

fn find_primary(extra: &[String]) -> Option<String> {
    if let Some(name) = std::fs::read_to_string("/proc/net/route").ok().and_then(|t| default_route_interface(&t, extra)) {
        return Some(name);
    }
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !is_ignored(n, extra) && is_up(n))
        .collect();
    names.sort();
    names.into_iter().next()
}

fn read_link(name: String) -> Link {
    let wireless = std::path::Path::new(&format!("/sys/class/net/{name}/wireless")).exists();
    let speed_mbps = sys_read(&name, "speed").and_then(|s| s.parse::<i64>().ok()).filter(|s| *s > 0).map(|s| s as u32);
    let sys_signal = wireless
        .then(|| std::fs::read_to_string(format!("/sys/class/net/{name}/wireless/link")).ok())
        .flatten()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(|q| (q * 100 / 70).min(100) as u8);
    Link { up: is_up(&name), addrs: interface_addresses(&name), wireless, speed_mbps, sys_signal, name }
}

fn counters(name: &str) -> Option<(u64, u64)> {
    let read = |file: &str| sys_read(name, &format!("statistics/{file}"))?.parse::<u64>().ok();
    Some((read("rx_bytes")?, read("tx_bytes")?))
}

/// Global IPv4 and IPv6 addresses of `name` (link-local IPv6 left out).
fn interface_addresses(name: &str) -> Vec<String> {
    use std::ffi::CStr;
    use std::net::{Ipv4Addr, Ipv6Addr};
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list we only read until freeifaddrs; every
    // pointer is null-checked and the sockaddr casts follow the family tag.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || CStr::from_ptr(ifa.ifa_name).to_string_lossy() != name {
                continue;
            }
            match (*ifa.ifa_addr).sa_family as i32 {
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    out.push(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).to_string());
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let addr = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    if addr.segments()[0] & 0xffc0 != 0xfe80 {
                        out.push(addr.to_string());
                    }
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    out
}

// ---- menu activation ----

/// Runs a Wi-Fi menu item.
pub(crate) fn activate(id: i32) {
    let wifi = backend();
    match id {
        ID_WIFI_TOGGLE => wifi.set_enabled(!wifi.snapshot().enabled),
        ID_RESCAN => wifi.rescan(),
        id if id >= ID_AP_BASE => {
            let state = wifi.snapshot();
            if let Some(ap) = usize::try_from(id - ID_AP_BASE).ok().and_then(|i| state.aps.get(i)) {
                wifi.activate(&ap.ssid, &ap.path);
            }
        }
        _ => {}
    }
}

// ---- module ----

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Icon,
    Badge,
    Bar,
    Label,
    Rates,
}

struct Counters {
    name: String,
    rx: u64,
    tx: u64,
    at: Instant,
}

pub(crate) struct NetworkModule {
    cfg: BarNetworkConfig,
    menu: Vec<BarMenuEntry>,
    vpn: Vec<BarMenuEntry>,
    vpn_on: Vec<bool>,
    link: Option<Link>,
    counters: Option<Counters>,
    rx_rate: f32,
    tx_rate: f32,
    wifi: WifiState,
    sampled: Option<Instant>,
    due: Option<Instant>,
}

impl NetworkModule {
    pub(crate) fn new(cfg: BarNetworkConfig, menu: Vec<BarMenuEntry>) -> Self {
        crate::bar_network_wifi::ensure_started();
        let vpn = cfg
            .vpn
            .iter()
            .map(|v| BarMenuEntry {
                label: v.name.clone(),
                exec: v.connect.clone(),
                status: v.status.clone(),
                exec_off: v.disconnect.clone(),
                separator: false,
                interface: v.interface.clone(),
            })
            .collect::<Vec<_>>();
        Self {
            vpn_on: vec![false; vpn.len()],
            cfg,
            menu,
            vpn,
            link: None,
            counters: None,
            rx_rate: 0.0,
            tx_rate: 0.0,
            wifi: WifiState::default(),
            sampled: None,
            due: None,
        }
    }

    fn connected(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.up)
    }

    fn wireless(&self) -> bool {
        self.connected() && self.link.as_ref().is_some_and(|l| l.wireless)
    }

    fn vpn_active(&self) -> bool {
        self.vpn_on.iter().any(|on| *on)
    }

    fn signal(&self) -> Option<u8> {
        self.wireless().then(|| self.wifi.strength.or(self.link.as_ref().and_then(|l| l.sys_signal))).flatten()
    }

    fn ssid(&self) -> Option<&str> {
        self.wireless().then_some(self.wifi.active_ssid.as_deref()).flatten()
    }

    fn icon(&self) -> &'static str {
        match (&self.link, self.connected()) {
            (Some(l), true) if l.wireless => ICON_WIFI,
            (Some(_), true) => ICON_WIRED,
            _ => ICON_OFF,
        }
    }

    fn rates_text(&self) -> Option<String> {
        (self.cfg.show_rates && self.connected())
            .then(|| format!("\u{2193}{} \u{2191}{}", format_rate(self.rx_rate), format_rate(self.tx_rate)))
    }

    fn colors(&self, ctx: &ModuleContext) -> (crate::bar_scene::Rgba, crate::bar_scene::Rgba) {
        if self.connected() {
            (ctx.palette.text, ctx.palette.accent)
        } else {
            let mut c = self.cfg.muted_color.map_or(ctx.palette.muted, color32_to_rgba);
            c[3] *= MUTED_ALPHA;
            (c, c)
        }
    }

    /// The horizontal edge's parts left to right, with their widths.
    fn horizontal_parts(&self, ctx: &ModuleContext) -> Vec<(Part, f32)> {
        let mut parts = vec![(Part::Icon, ctx.text.measure(ICON_WIFI, ctx.font).0)];
        if self.vpn_active() {
            parts.push((Part::Badge, ctx.text.measure(ICON_LOCK, ctx.font).0));
        }
        if self.signal().is_some() {
            parts.push((Part::Bar, BAR_LENGTH_H));
        }
        if let Some(ssid) = self.ssid().filter(|s| !s.is_empty()) {
            parts.push((Part::Label, ctx.text.measure(ssid, ctx.font).0));
        }
        if self.cfg.show_rates {
            parts.push((Part::Rates, ctx.text.measure(RATES_WIDEST, ctx.font).0));
        }
        parts
    }

    fn level(&self) -> Option<f32> {
        self.signal().map(|s| (s as f32 / 100.0).clamp(0.0, 1.0))
    }

    fn rows(&self) -> Vec<MenuItem> {
        let mut items = Vec::new();
        let state = &self.wifi;
        if !state.available {
            return items;
        }
        items.push(MenuItem {
            id: ID_WIFI_TOGGLE,
            label: "Wi-Fi".to_owned(),
            kind: MenuItemKind::Check { checked: state.enabled },
            enabled: true,
            children: Vec::new(),
            icon: None,
        });
        if state.enabled {
            if !state.aps.is_empty() {
                let children = state
                    .aps
                    .iter()
                    .enumerate()
                    .map(|(i, ap)| MenuItem {
                        id: ID_AP_BASE + i as i32,
                        label: if ap.secured { format!("{} {ICON_LOCK}", ap.ssid) } else { ap.ssid.clone() },
                        kind: MenuItemKind::Radio { checked: ap.active },
                        enabled: true,
                        children: Vec::new(),
                        icon: None,
                    })
                    .collect();
                items.push(MenuItem {
                    id: ID_NETWORKS,
                    label: "Networks".to_owned(),
                    kind: MenuItemKind::Normal,
                    enabled: true,
                    children,
                    icon: None,
                });
            }
            items.push(MenuItem {
                id: ID_RESCAN,
                label: "Rescan".to_owned(),
                kind: MenuItemKind::Normal,
                enabled: true,
                children: Vec::new(),
                icon: None,
            });
        }
        items
    }
}

impl BarModule for NetworkModule {
    fn tick(&mut self, ctx: &ModuleContext) {
        self.wifi = backend().snapshot();
        for (on, entry) in self.vpn_on.iter_mut().zip(&self.vpn) {
            if let (None, Some(status)) = (&entry.interface, &entry.status) {
                probe_if_stale(status, Duration::from_secs(self.cfg.status_interval_s));
            }
            *on = entry.is_on();
        }
        let interval = Duration::from_millis(self.cfg.interval_ms);
        self.due = Some(ctx.now + interval);
        // Wake-ups from backend events re-tick too; sampling that often would shrink the rate window.
        if self.sampled.is_some_and(|t| ctx.now.saturating_duration_since(t) < interval * 3 / 4) {
            return;
        }
        self.sampled = Some(ctx.now);
        self.link = find_primary(&self.cfg.ignore_interfaces).map(read_link);
        let Some(name) = self.link.as_ref().map(|l| l.name.clone()) else {
            self.counters = None;
            self.rx_rate = 0.0;
            self.tx_rate = 0.0;
            return;
        };
        let Some((rx, tx)) = counters(&name) else { return };
        if let Some(prev) = self.counters.as_ref().filter(|c| c.name == name) {
            let secs = ctx.now.saturating_duration_since(prev.at).as_secs_f32();
            self.rx_rate = rate_between(prev.rx, rx, secs);
            self.tx_rate = rate_between(prev.tx, tx, secs);
        } else {
            self.rx_rate = 0.0;
            self.tx_rate = 0.0;
        }
        self.counters = Some(Counters { name, rx, tx, at: ctx.now });
    }

    fn uses_status(&self) -> bool {
        true
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        self.due
    }

    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        match edge.orientation {
            Orientation::Horizontal => {
                let parts = self.horizontal_parts(ctx);
                parts.iter().map(|(_, w)| w).sum::<f32>() + GAP * parts.len().saturating_sub(1) as f32
            }
            Orientation::Vertical => {
                let mut h = ctx.text.measure(ICON_WIFI, ctx.font).1;
                if self.vpn_active() {
                    h += VERTICAL_GAP + ctx.text.measure(ICON_LOCK, ctx.font).1;
                }
                if self.signal().is_some() {
                    h += VERTICAL_GAP + BAR_LENGTH_V;
                }
                h
            }
        }
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        let mut scene = BarScene::default();
        let (text_color, bar_color) = self.colors(ctx);
        let icon = self.icon();
        let icon_size = ctx.text.measure(icon, ctx.font);
        let lock_size = ctx.text.measure(ICON_LOCK, ctx.font);
        let level = self.level();
        let radii = [BAR_THICKNESS / 2.0; 4];
        let mut track = ctx.palette.muted;
        track[3] *= 0.3;
        let nits = level.and_then(|l| LevelBarGlow::new(self.cfg.level_bar_nits, self.cfg.level_bar_nits_track).nits_at(l, ctx.palette.white_nits));
        match edge.orientation {
            Orientation::Horizontal => {
                let mut x = 0.0;
                for (part, width) in self.horizontal_parts(ctx) {
                    match part {
                        Part::Icon => text_item_colored(&mut scene, KEY_ICON, x, (edge.thickness - icon_size.1) / 2.0, icon_size, icon.to_owned(), ctx, text_color),
                        Part::Badge => text_item_colored(&mut scene, KEY_BADGE, x, (edge.thickness - lock_size.1) / 2.0, lock_size, ICON_LOCK.to_owned(), ctx, ctx.palette.accent),
                        Part::Bar => {
                            let by = (edge.thickness - BAR_THICKNESS) / 2.0;
                            scene.push(KEY_TRACK, LocalRect::new(x, by, BAR_LENGTH_H, BAR_THICKNESS), ItemKind::Shape { radii, color: track, nits: None });
                            scene.push(KEY_FILL, LocalRect::new(x, by, BAR_LENGTH_H * level.unwrap_or(0.0), BAR_THICKNESS), ItemKind::Shape { radii, color: bar_color, nits });
                        }
                        Part::Label => {
                            let text = self.ssid().unwrap_or_default().to_owned();
                            let size = ctx.text.measure(&text, ctx.font);
                            text_item_colored(&mut scene, KEY_LABEL, x, (edge.thickness - size.1) / 2.0, size, text, ctx, text_color);
                        }
                        Part::Rates => {
                            let text = self.rates_text().unwrap_or_default();
                            let size = ctx.text.measure(&text, ctx.font);
                            text_item_colored(&mut scene, KEY_RATES, x, (edge.thickness - size.1) / 2.0, size, text, ctx, text_color);
                        }
                    }
                    x += width + GAP;
                }
            }
            Orientation::Vertical => {
                let mut y = ((length - self.size_request(ctx, edge)) / 2.0).max(0.0);
                text_item_colored(&mut scene, KEY_ICON, (edge.thickness - icon_size.0) / 2.0, y, icon_size, icon.to_owned(), ctx, text_color);
                y += icon_size.1;
                if self.vpn_active() {
                    y += VERTICAL_GAP;
                    text_item_colored(&mut scene, KEY_BADGE, (edge.thickness - lock_size.0) / 2.0, y, lock_size, ICON_LOCK.to_owned(), ctx, ctx.palette.accent);
                    y += lock_size.1;
                }
                if let Some(level) = level {
                    y += VERTICAL_GAP;
                    let bx = (edge.thickness - BAR_THICKNESS) / 2.0;
                    scene.push(KEY_TRACK, LocalRect::new(bx, y, BAR_THICKNESS, BAR_LENGTH_V), ItemKind::Shape { radii, color: track, nits: None });
                    let fill = BAR_LENGTH_V * level;
                    scene.push(KEY_FILL, LocalRect::new(bx, y + BAR_LENGTH_V - fill, BAR_THICKNESS, fill), ItemKind::Shape { radii, color: bar_color, nits });
                }
            }
        }
        scene
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        let mut lines = Vec::new();
        match self.link.as_ref().filter(|l| l.up) {
            None => lines.push("Disconnected".to_owned()),
            Some(link) => {
                lines.push(format!("{} ({})", link.name, if link.wireless { "Wi-Fi" } else { "wired" }));
                lines.extend(link.addrs.iter().cloned());
                if link.wireless {
                    match (self.ssid(), self.signal()) {
                        (Some(ssid), Some(s)) => lines.push(format!("{ssid}, signal {s}%")),
                        (None, Some(s)) => lines.push(format!("Signal {s}%")),
                        (Some(ssid), None) => lines.push(ssid.to_owned()),
                        (None, None) => {}
                    }
                } else if let Some(speed) = link.speed_mbps {
                    lines.push(format!("Link speed {speed} Mb/s"));
                }
                lines.push(format!("\u{2193}{} \u{2191}{}", format_rate(self.rx_rate), format_rate(self.tx_rate)));
            }
        }
        for (entry, on) in self.vpn.iter().zip(&self.vpn_on) {
            lines.push(format!("VPN {}: {}", entry.label, if *on { "on" } else { "off" }));
        }
        Some(lines.join("\n"))
    }

    fn event(&mut self, event: &ModuleEvent, _edge: &EdgeInfo) -> Option<ModuleAction> {
        match event {
            ModuleEvent::Click { button: ClickButton::Left, .. } => {
                let home = std::env::var("HOME").unwrap_or_default();
                self.cfg.on_click.as_ref().map(|c| ModuleAction::Spawn(crate::bar_custom::expand_tilde(c, &home)))
            }
            ModuleEvent::Click { button: ClickButton::Right, .. } => {
                self.wifi = backend().snapshot();
                // One id space for the toggles and the user's items: index into this list.
                let user: Vec<BarMenuEntry> = self.vpn.iter().chain(&self.menu).cloned().collect();
                let mut stateful = with_user_items(Vec::new(), &user);
                let own = stateful.split_off(self.vpn.len().min(stateful.len()));
                let mut groups = vec![stateful, self.rows(), own];
                groups.retain(|g| !g.is_empty());
                let mut items = Vec::new();
                for group in groups {
                    if !items.is_empty() {
                        items.push(separator_item());
                    }
                    items.extend(group);
                }
                (!items.is_empty()).then(|| ModuleAction::OpenMenu { source: MenuSource::Network, items, user })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "bar_network_tests.rs"]
mod tests;

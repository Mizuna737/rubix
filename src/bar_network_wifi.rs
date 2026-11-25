//! Wi-Fi for the network module, behind `WifiBackend` so another daemon (iwd)
//! can be added beside NetworkManager. Nothing else in the bar knows about
//! D-Bus: the module reads `WifiState` and sends three commands.
//!
//! The NetworkManager backend runs on its own thread (blocking zbus on the
//! system bus) and publishes snapshots; when NetworkManager is not on the bus
//! it publishes `available = false` and stays quiet, rechecking occasionally.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use zbus::blocking::{fdo::DBusProxy, Connection, Proxy};
use zbus::names::BusName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AccessPoint {
    pub ssid: String,
    /// 0..=100
    pub strength: u8,
    pub secured: bool,
    pub path: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WifiState {
    /// A Wi-Fi device is managed by the daemon; false hides every Wi-Fi feature.
    pub available: bool,
    pub enabled: bool,
    pub active_ssid: Option<String>,
    pub strength: Option<u8>,
    /// One row per SSID, strongest first.
    pub aps: Vec<AccessPoint>,
}

pub(crate) trait WifiBackend: Sync {
    fn snapshot(&self) -> WifiState;
    fn set_enabled(&self, on: bool);
    fn rescan(&self);
    /// Connects to the access point: a saved connection for its SSID if there
    /// is one, otherwise a new one (open networks only; no secret agent).
    fn activate(&self, ssid: &str, path: &str);
}

pub(crate) fn backend() -> &'static dyn WifiBackend {
    static NM: NetworkManager = NetworkManager;
    &NM
}

/// Starts the backend thread the first time a network module exists.
pub(crate) fn ensure_started() {
    NetworkManager::start();
}

/// One row per SSID (the strongest), hidden SSIDs dropped, strongest first,
/// ties broken by name.
pub(crate) fn sort_access_points(mut aps: Vec<AccessPoint>) -> Vec<AccessPoint> {
    aps.retain(|a| !a.ssid.is_empty());
    aps.sort_by(|a, b| b.strength.cmp(&a.strength).then_with(|| a.ssid.cmp(&b.ssid)));
    let mut seen = std::collections::HashSet::new();
    aps.retain(|a| seen.insert(a.ssid.clone()));
    aps
}

// ---- NetworkManager ----

const NM_NAME: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const NM_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const DEVICE_TYPE_WIFI: u32 = 2;
const POLL: Duration = Duration::from_secs(5);
const AFTER_COMMAND: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(30);

enum Command {
    SetEnabled(bool),
    Rescan,
    Activate { ssid: String, path: String },
}

static SHARED: Mutex<WifiState> = Mutex::new(WifiState { available: false, enabled: false, active_ssid: None, strength: None, aps: Vec::new() });
static COMMANDS: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
static START: Once = Once::new();

struct NetworkManager;

impl NetworkManager {
    fn start() {
        START.call_once(|| {
            let (tx, rx) = mpsc::channel();
            let _ = COMMANDS.set(tx);
            if std::thread::Builder::new().name("bar-wifi".into()).spawn(move || run(rx)).is_err() {
                tracing::warn!("bar wifi thread failed to start");
            }
        });
    }

    fn send(command: Command) {
        if let Some(tx) = COMMANDS.get() {
            let _ = tx.send(command);
        }
    }
}

impl WifiBackend for NetworkManager {
    fn snapshot(&self) -> WifiState {
        SHARED.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set_enabled(&self, on: bool) {
        Self::send(Command::SetEnabled(on));
    }

    fn rescan(&self) {
        Self::send(Command::Rescan);
    }

    fn activate(&self, ssid: &str, path: &str) {
        Self::send(Command::Activate { ssid: ssid.to_owned(), path: path.to_owned() });
    }
}

fn publish(state: WifiState) {
    if let Ok(mut shared) = SHARED.lock() {
        if *shared == state {
            return;
        }
        *shared = state;
    }
    crate::bar_status::bump();
}

fn run(commands: mpsc::Receiver<Command>) {
    loop {
        if serve(&commands) {
            return;
        }
        publish(WifiState::default());
        // Commands sent while the daemon is away are dropped.
        match commands.recv_timeout(RETRY) {
            Err(RecvTimeoutError::Disconnected) => return,
            _ => while commands.try_recv().is_ok() {},
        }
    }
}

/// Serves until the daemon goes away (false) or the channel closes (true).
fn serve(commands: &mpsc::Receiver<Command>) -> bool {
    let Ok(conn) = Connection::system() else { return false };
    let owned = BusName::try_from(NM_NAME)
        .ok()
        .zip(DBusProxy::new(&conn).ok())
        .and_then(|(name, bus)| bus.name_has_owner(name).ok())
        .unwrap_or(false);
    if !owned {
        return false;
    }
    let mut wait = POLL;
    loop {
        match read_state(&conn) {
            Some((state, _)) => publish(state),
            None => return false,
        }
        match commands.recv_timeout(wait) {
            Ok(command) => {
                if let Err(e) = handle(&conn, command) {
                    tracing::debug!("wifi command failed: {e}");
                }
                wait = AFTER_COMMAND;
            }
            Err(RecvTimeoutError::Timeout) => wait = POLL,
            Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

fn proxy<'a>(conn: &'a Connection, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(conn, NM_NAME, path, interface)
}

/// The Wi-Fi device's object path and the published state; None when the daemon stopped answering.
fn read_state(conn: &Connection) -> Option<(WifiState, Option<String>)> {
    let nm = proxy(conn, NM_PATH, NM_NAME).ok()?;
    let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).ok()?;
    let enabled: bool = nm.get_property("WirelessEnabled").unwrap_or(false);
    let device = devices.iter().find(|d| {
        proxy(conn, d.as_str(), NM_DEVICE).and_then(|p| p.get_property::<u32>("DeviceType")).is_ok_and(|t| t == DEVICE_TYPE_WIFI)
    });
    let Some(device) = device else { return Some((WifiState::default(), None)) };
    let wireless = proxy(conn, device.as_str(), NM_WIRELESS).ok()?;
    let active: Option<OwnedObjectPath> = wireless.get_property("ActiveAccessPoint").ok();
    let active = active.map(|p| p.to_string()).filter(|p| p != "/");
    let paths: Vec<OwnedObjectPath> = wireless.call("GetAllAccessPoints", &()).unwrap_or_default();
    let mut aps = Vec::new();
    for path in &paths {
        let Ok(ap) = proxy(conn, path.as_str(), NM_AP) else { continue };
        let (Ok(ssid), Ok(strength)) = (ap.get_property::<Vec<u8>>("Ssid"), ap.get_property::<u8>("Strength")) else { continue };
        let flags: u32 = ap.get_property("Flags").unwrap_or(0);
        let wpa: u32 = ap.get_property("WpaFlags").unwrap_or(0);
        let rsn: u32 = ap.get_property("RsnFlags").unwrap_or(0);
        aps.push(AccessPoint {
            ssid: String::from_utf8_lossy(&ssid).into_owned(),
            strength: strength.min(100),
            secured: flags & 1 != 0 || wpa != 0 || rsn != 0,
            path: path.to_string(),
            active: active.as_deref() == Some(path.as_str()),
        });
    }
    let current = aps.iter().find(|a| a.active).cloned();
    let state = WifiState {
        available: true,
        enabled,
        active_ssid: current.as_ref().map(|a| a.ssid.clone()),
        strength: current.map(|a| a.strength),
        aps: sort_access_points(aps),
    };
    Some((state, Some(device.to_string())))
}

fn handle(conn: &Connection, command: Command) -> zbus::Result<()> {
    let nm = proxy(conn, NM_PATH, NM_NAME)?;
    match command {
        Command::SetEnabled(on) => nm.set_property("WirelessEnabled", on).map_err(zbus::Error::from),
        Command::Rescan => {
            let Some((_, Some(device))) = read_state(conn) else { return Ok(()) };
            let wireless = proxy(conn, &device, NM_WIRELESS)?;
            wireless.call::<_, _, ()>("RequestScan", &(HashMap::<String, Value>::new(),))
        }
        Command::Activate { ssid, path } => {
            let Some((_, Some(device))) = read_state(conn) else { return Ok(()) };
            let device = OwnedObjectPath::try_from(device)?;
            let ap = OwnedObjectPath::try_from(path)?;
            match saved_connection(conn, &ssid) {
                Some(saved) => nm.call::<_, _, OwnedObjectPath>("ActivateConnection", &(saved, device, ap)).map(|_| ()),
                None => nm
                    .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                        "AddAndActivateConnection",
                        &(HashMap::<String, HashMap<String, Value>>::new(), device, ap),
                    )
                    .map(|_| ()),
            }
        }
    }
}

/// A saved Wi-Fi connection whose SSID is `ssid`.
fn saved_connection(conn: &Connection, ssid: &str) -> Option<OwnedObjectPath> {
    let settings = proxy(conn, "/org/freedesktop/NetworkManager/Settings", NM_SETTINGS).ok()?;
    let saved: Vec<OwnedObjectPath> = settings.call("ListConnections", &()).ok()?;
    saved.into_iter().find(|path| {
        let Ok(connection) = proxy(conn, path.as_str(), NM_CONNECTION) else { return false };
        let Ok(all) = connection.call::<_, _, HashMap<String, HashMap<String, OwnedValue>>>("GetSettings", &()) else { return false };
        all.get("802-11-wireless")
            .and_then(|w| w.get("ssid"))
            .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
            .is_some_and(|bytes| bytes == ssid.as_bytes())
    })
}

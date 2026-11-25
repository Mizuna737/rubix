//! The bar's system tray: a StatusNotifierItem host (and the watcher, when no
//! one else owns the name) on its own thread, plus the `tray` module that
//! draws the items as icons.
//!
//! One thread runs a zbus connection under `async_io::block_on`. Everything
//! that happens on the bus (registrations, name changes, an item's `New*`
//! signals, calls from the bar) is funneled into one channel and handled in
//! order, so the item list has a single writer. Each change publishes the
//! whole list into a static and bumps `bar_status`, which wakes the render
//! loop and re-ticks modules that `uses_status`. Nothing here blocks or
//! panics the compositor; no session bus just means an empty tray.
//!
//! Watcher or host only: the thread builds the connection with the watcher
//! interface served, then asks for `org.kde.StatusNotifierWatcher` with
//! DoNotQueue. Owning it makes this process the watcher; if another process
//! (a stopgap waybar tray) has it, this process registers a host with that
//! watcher and mirrors its item list and signals. When that watcher's name
//! vanishes, the thread tries to take the name over.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use futures_lite::{FutureExt, StreamExt};
use zbus::fdo::{self, DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::message::Type as MessageType;
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{interface, Connection, MatchRule, MessageStream};

use crate::bar_icons::{argb_to_rgba, best_pixmap, IconSource};
use crate::bar_layout::Orientation;
use crate::bar_dbusmenu;
use crate::bar_modules::{BarModule, ClickButton, EdgeInfo, ModuleAction, ModuleContext, ModuleEvent};
use crate::bar_popup::{IconRef, MenuItem};
use crate::bar_scene::{BarScene, ItemKind, LocalRect};
use crate::config::BarTrayConfig;

const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const DEFAULT_ITEM_PATH: &str = "/StatusNotifierItem";
/// How long one item's property read or method call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
/// Edge used to look up themed icons; the renderer scales to what is drawn.
const LOOKUP_SIZE: u16 = 64;
/// Gap between the icon and the bar's edges when the size is left to fit.
const FIT_MARGIN: f32 = 4.0;
/// Width of the marker at an end of the tray that has icons scrolled out of view.
const MORE_MARKER: f32 = 2.0;

// ---- data ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Status {
    Passive,
    #[default]
    Active,
    NeedsAttention,
}

impl Status {
    fn parse(s: &str) -> Self {
        match s {
            "Passive" => Self::Passive,
            "NeedsAttention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

/// An ARGB32 image as the item sent it (bytes A, R, G, B per pixel).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Pixmap {
    pub width: i32,
    pub height: i32,
    pub argb: Vec<u8>,
}

/// An item's icon: a resolved file if its name resolved, else pixmaps.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct IconSpec {
    pub file: Option<PathBuf>,
    pub pixmaps: Vec<Pixmap>,
}

impl IconSpec {
    fn is_empty(&self) -> bool {
        self.file.is_none() && self.pixmaps.is_empty()
    }

    /// The registry key for this icon at about `target` pixels.
    fn register(&self, target: u32) -> Option<u64> {
        if let Some(path) = &self.file {
            return Some(crate::bar_icons::register(IconSource::File(path.clone())));
        }
        let sizes: Vec<(i32, i32)> = self.pixmaps.iter().map(|p| (p.width, p.height)).collect();
        let pixmap = &self.pixmaps[best_pixmap(&sizes, target)?];
        let (w, h) = (pixmap.width as usize, pixmap.height as usize);
        if w.checked_mul(h)?.checked_mul(4)? != pixmap.argb.len() {
            return None;
        }
        Some(crate::bar_icons::register(IconSource::Raw {
            width: pixmap.width as u32,
            height: pixmap.height as u32,
            rgba: argb_to_rgba(&pixmap.argb),
        }))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TrayItem {
    /// Bus name the item registered under (unique or well-known).
    pub service: String,
    pub path: String,
    /// Registration sequence, the primary sort key.
    pub order: u64,
    pub id: String,
    pub title: String,
    pub status: Status,
    pub icon: IconSpec,
    pub attention: IconSpec,
    pub tooltip_title: String,
    pub tooltip_text: String,
    pub item_is_menu: bool,
    /// The dbusmenu object path; empty when the item has none.
    pub menu: String,
}

static STATE: Mutex<Vec<TrayItem>> = Mutex::new(Vec::new());
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();
static START: Once = Once::new();

/// Starts the tray thread the first time a tray module exists.
pub(crate) fn ensure_started() {
    START.call_once(|| {
        let (tx, rx) = async_channel::unbounded();
        let _ = EVENTS.set(tx.clone());
        let spawned = std::thread::Builder::new().name("bar-tray".into()).spawn(move || {
            async_io::block_on(async move {
                if let Err(e) = run(rx, tx).await {
                    tracing::info!("bar tray unavailable: {e}");
                }
            });
        });
        if spawned.is_err() {
            tracing::warn!("bar tray thread failed to start");
        }
    });
}

fn snapshot() -> Vec<TrayItem> {
    STATE.lock().map(|s| s.clone()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug)]
enum Call {
    Activate(i32, i32),
    SecondaryActivate(i32, i32),
    ContextMenu(i32, i32),
}

fn send(event: Event) {
    if let Some(tx) = EVENTS.get() {
        let _ = tx.try_send(event);
    }
}

/// What a click on a tray icon asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayClick {
    Activate,
    Secondary,
    /// The item's own context menu, drawn by the app.
    ContextMenu,
    /// The item's dbusmenu, drawn by the bar.
    Menu,
}

/// A click the compositor finishes: it knows the screen position and the anchor.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrayRequest {
    pub service: String,
    pub path: String,
    pub menu: String,
    pub click: TrayClick,
}

/// An item has a dbusmenu worth asking for.
fn has_menu(menu: &str) -> bool {
    !menu.is_empty() && menu != "/" && menu != "/NO_DBUSMENU"
}

/// Runs a request at screen position `(x, y)`. `token` identifies a `Menu` request's answer.
pub(crate) fn run_request(req: &TrayRequest, x: i32, y: i32, token: u64) {
    let (service, path) = (req.service.clone(), req.path.clone());
    match req.click {
        TrayClick::Activate => send(Event::Call { service, path, call: Call::Activate(x, y) }),
        TrayClick::Secondary => send(Event::Call { service, path, call: Call::SecondaryActivate(x, y) }),
        TrayClick::ContextMenu => send(Event::Call { service, path, call: Call::ContextMenu(x, y) }),
        TrayClick::Menu => send(Event::OpenMenu { token, service, path, menu: req.menu.clone(), x, y }),
    }
}

// ---- menu results ----

/// What the bus thread hands the compositor about tray menus.
pub(crate) enum MenuResult {
    Open { token: u64, service: String, menu: String, items: Vec<MenuItem> },
    /// The children of item `parent` (0 is the whole menu) changed.
    Update { service: String, menu: String, parent: i32, items: Vec<MenuItem> },
}

static RESULTS: Mutex<VecDeque<MenuResult>> = Mutex::new(VecDeque::new());
static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn next_token() -> u64 {
    TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn take_menu_results() -> Vec<MenuResult> {
    RESULTS.lock().map(|mut r| r.drain(..).collect()).unwrap_or_default()
}

fn push_result(result: MenuResult) {
    if let Ok(mut results) = RESULTS.lock() {
        results.push_back(result);
    }
    crate::bar_status::bump();
}

/// A submenu is about to open: the menu may want to refresh it.
pub(crate) fn menu_about_to_show(service: &str, menu: &str, id: i32) {
    send(Event::MenuAboutToShow { service: service.to_owned(), menu: menu.to_owned(), id });
}

/// The menu closed (or was never shown): stop listening to it.
pub(crate) fn menu_close(service: &str, menu: &str) {
    send(Event::MenuClose { service: service.to_owned(), menu: menu.to_owned() });
}

pub(crate) fn menu_click(service: &str, menu: &str, id: i32) {
    send(Event::MenuClick { service: service.to_owned(), menu: menu.to_owned(), id });
}

/// A registered icon for a menu row from an icon name (or absolute path) and/or PNG bytes.
pub(crate) fn menu_icon(name: Option<&str>, data: Option<&[u8]>) -> Option<IconRef> {
    if let Some(path) = name.filter(|n| !n.is_empty()).and_then(|n| resolve_icon(n, "")) {
        return Some(IconRef(crate::bar_icons::register(IconSource::File(path))));
    }
    let rgba = image::load_from_memory(data.filter(|d| !d.is_empty())?).ok()?.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(IconRef(crate::bar_icons::register(IconSource::Raw { width, height, rgba: rgba.into_raw() })))
}

// ---- bus thread ----

enum Event {
    /// An item announced itself (to our watcher, or to the one we mirror).
    Register { service: String, path: String, announce: bool },
    /// The mirrored watcher says an item went away.
    Unregister { service: String, path: String },
    NameOwner { name: String, new_owner: String },
    ItemSignal { sender: String, path: String, member: String },
    Call { service: String, path: String, call: Call },
    OpenMenu { token: u64, service: String, path: String, menu: String, x: i32, y: i32 },
    /// The fetched menu is ready: remember it as the open one and publish it.
    MenuReady { token: u64, service: String, menu: String, items: Vec<MenuItem> },
    MenuAboutToShow { service: String, menu: String, id: i32 },
    MenuClose { service: String, menu: String },
    MenuClick { service: String, menu: String, id: i32 },
    /// A dbusmenu signal for the open menu: `parent` is the subtree to re-read.
    MenuSignal { service: String, menu: String, parent: i32, revision: Option<u32> },
    /// A signal-driven re-read finished (or failed): the next one may start.
    MenuRefreshDone { service: String, menu: String },
    MenuUpdate { service: String, menu: String, parent: i32, items: Vec<MenuItem> },
}

struct Watcher {
    registered: Arc<Mutex<Vec<String>>>,
    hosts: Arc<Mutex<Vec<String>>>,
    events: Sender<Event>,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<()> {
        let sender = header.sender().map(|s| s.to_string());
        let Some((service, path)) = split_item(service, sender.as_deref()) else {
            return Err(fdo::Error::InvalidArgs(format!("not a status notifier item: {service}")));
        };
        let _ = self.events.send(Event::Register { service, path, announce: true }).await;
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        service: &str,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> fdo::Result<()> {
        let new = {
            let mut hosts = self.hosts.lock().map_err(|_| fdo::Error::Failed("poisoned".into()))?;
            let new = !hosts.iter().any(|h| h == service);
            if new {
                hosts.push(service.to_owned());
            }
            new
        };
        if new {
            let _ = Self::status_notifier_host_registered(&emitter).await;
        }
        Ok(())
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.registered.lock().map(|r| r.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        self.hosts.lock().map(|h| !h.is_empty()).unwrap_or(false)
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(emitter: &SignalEmitter<'_>, service: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_unregistered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// `RegisterStatusNotifierItem`'s argument is a bus name, an object path (then
/// the sender is the service), or `name/path`.
fn split_item(arg: &str, sender: Option<&str>) -> Option<(String, String)> {
    if arg.starts_with('/') {
        return Some((sender?.to_owned(), arg.to_owned()));
    }
    match arg.split_once('/') {
        Some((name, rest)) if !name.is_empty() => Some((name.to_owned(), format!("/{rest}"))),
        Some(_) => None,
        None if arg.is_empty() => None,
        None => Some((arg.to_owned(), DEFAULT_ITEM_PATH.to_owned())),
    }
}

enum Signal {
    HostRegistered,
    ItemRegistered(String),
    ItemUnregistered(String),
}

struct Entry {
    service: String,
    path: String,
    /// Unique name of the service, to match signals' senders.
    owner: String,
    item: TrayItem,
}

struct Core {
    conn: Connection,
    dbus: DBusProxy<'static>,
    entries: Vec<Entry>,
    next_order: u64,
    watcher_mode: bool,
    registered: Arc<Mutex<Vec<String>>>,
    hosts: Arc<Mutex<Vec<String>>>,
    host_name: String,
    /// The menu the compositor has open; dropping it stops the signal listener.
    open_menu: Option<OpenMenu>,
}

struct OpenMenu {
    service: String,
    menu: String,
    _listener: zbus::Task<()>,
    /// A signal-driven re-read is running; further signals only set `dirty`.
    refreshing: bool,
    dirty: bool,
    revision: u32,
}

async fn run(events: Receiver<Event>, tx: Sender<Event>) -> zbus::Result<()> {
    let registered = Arc::new(Mutex::new(Vec::new()));
    let hosts = Arc::new(Mutex::new(Vec::new()));
    let watcher = Watcher { registered: registered.clone(), hosts: hosts.clone(), events: tx.clone() };
    let conn = zbus::connection::Builder::session()?.serve_at(WATCHER_PATH, watcher)?.build().await?;
    let dbus = DBusProxy::new(&conn).await?;

    forward(&conn, MatchRule::builder().msg_type(MessageType::Signal).interface("org.freedesktop.DBus")?.member("NameOwnerChanged")?.build(), &tx, |m| {
        let (name, _old, new): (String, String, String) = m.body().deserialize().ok()?;
        Some(Event::NameOwner { name, new_owner: new })
    })
    .await;
    forward(&conn, MatchRule::builder().msg_type(MessageType::Signal).interface(ITEM_IFACE)?.build(), &tx, |m| {
        let header = m.header();
        Some(Event::ItemSignal {
            sender: header.sender()?.to_string(),
            path: header.path()?.to_string(),
            member: header.member()?.to_string(),
        })
    })
    .await;
    forward(&conn, MatchRule::builder().msg_type(MessageType::Signal).interface(WATCHER_NAME)?.path(WATCHER_PATH)?.build(), &tx, |m| {
        let member = m.header().member()?.to_string();
        let entry: String = m.body().deserialize().ok()?;
        let (service, path) = split_item(&entry, None)?;
        match member.as_str() {
            "StatusNotifierItemRegistered" => Some(Event::Register { service, path, announce: false }),
            "StatusNotifierItemUnregistered" => Some(Event::Unregister { service, path }),
            _ => None,
        }
    })
    .await;

    let host_name = format!("org.freedesktop.StatusNotifierHost-{}-rubix", std::process::id());
    let mut core = Core {
        conn,
        dbus,
        entries: Vec::new(),
        next_order: 0,
        watcher_mode: false,
        registered,
        hosts,
        host_name,
        open_menu: None,
    };
    if let Err(e) = core.conn.request_name(core.host_name.as_str()).await {
        tracing::debug!("tray host name not taken: {e}");
    }
    core.become_watcher_or_host().await;

    while let Ok(event) = events.recv().await {
        // A bad event must not end the tray thread.
        let handled = std::panic::AssertUnwindSafe(core.handle(event)).catch_unwind().await;
        if handled.is_err() {
            tracing::warn!("tray: panic while handling an event; ignored");
        }
    }
    Ok(())
}

/// Spawns a task that turns messages matching `rule` into events.
async fn forward(
    conn: &Connection,
    rule: MatchRule<'static>,
    tx: &Sender<Event>,
    map: impl Fn(&zbus::Message) -> Option<Event> + Send + 'static,
) {
    let Ok(mut stream) = MessageStream::for_match_rule(rule, conn, None).await else { return };
    let tx = tx.clone();
    conn.executor()
        .spawn(
            async move {
                while let Some(Ok(message)) = stream.next().await {
                    if let Some(event) = map(&message) {
                        if tx.send(event).await.is_err() {
                            break;
                        }
                    }
                }
            },
            "tray-forward",
        )
        .detach();
}

async fn timed<T>(f: impl std::future::Future<Output = T>) -> Option<T> {
    futures_lite::future::or(async { Some(f.await) }, async {
        async_io::Timer::after(CALL_TIMEOUT).await;
        None
    })
    .await
}

impl Core {
    /// Owns the watcher name if free; otherwise registers with the owner and
    /// mirrors its items.
    async fn become_watcher_or_host(&mut self) {
        let flags = RequestNameFlags::DoNotQueue.into();
        let owned = matches!(
            self.conn.request_name_with_flags(WATCHER_NAME, flags).await,
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner)
        );
        if owned {
            self.watcher_mode = true;
            if let Ok(mut hosts) = self.hosts.lock() {
                if !hosts.contains(&self.host_name) {
                    hosts.push(self.host_name.clone());
                }
            }
            if let Ok(mut registered) = self.registered.lock() {
                *registered = self.entries.iter().map(|e| format!("{}{}", e.service, e.path)).collect();
            }
            self.emit_watcher(Signal::HostRegistered).await;
            return;
        }
        self.watcher_mode = false;
        let Some(list) = self.mirror_watcher().await else { return };
        for entry in list {
            if let Some((service, path)) = split_item(&entry, None) {
                self.add(service, path, false).await;
            }
        }
    }

    /// Registers as a host with the watcher that owns the name and reads its item list.
    async fn mirror_watcher(&self) -> Option<Vec<String>> {
        let proxy = zbus::Proxy::new(&self.conn, WATCHER_NAME, WATCHER_PATH, WATCHER_NAME).await.ok()?;
        timed(proxy.call_method("RegisterStatusNotifierHost", &(self.host_name.as_str(),))).await?.ok()?;
        timed(proxy.get_property::<Vec<String>>("RegisteredStatusNotifierItems")).await?.ok()
    }

    async fn emit_watcher(&self, signal: Signal) {
        let Ok(emitter) = SignalEmitter::new(&self.conn, WATCHER_PATH) else { return };
        let _ = match &signal {
            Signal::HostRegistered => Watcher::status_notifier_host_registered(&emitter).await,
            Signal::ItemRegistered(entry) => Watcher::status_notifier_item_registered(&emitter, entry).await,
            Signal::ItemUnregistered(entry) => Watcher::status_notifier_item_unregistered(&emitter, entry).await,
        };
    }

    async fn handle(&mut self, event: Event) {
        match event {
            Event::Register { service, path, announce } => self.add(service, path, announce).await,
            Event::Unregister { service, path } => {
                if !self.watcher_mode {
                    self.remove(&service, &path).await;
                }
            }
            Event::NameOwner { name, new_owner } => {
                if !new_owner.is_empty() {
                    return;
                }
                if name == WATCHER_NAME && !self.watcher_mode {
                    self.become_watcher_or_host().await;
                }
                let gone: Vec<(String, String)> = self
                    .entries
                    .iter()
                    .filter(|e| e.service == name || e.owner == name)
                    .map(|e| (e.service.clone(), e.path.clone()))
                    .collect();
                for (service, path) in gone {
                    self.remove(&service, &path).await;
                }
            }
            Event::ItemSignal { sender, path, member } => {
                let Some(index) = self.entries.iter().position(|e| e.owner == sender && e.path == path) else { return };
                if !matches!(
                    member.as_str(),
                    "NewIcon" | "NewAttentionIcon" | "NewOverlayIcon" | "NewStatus" | "NewTitle" | "NewToolTip" | "NewIconThemePath"
                ) {
                    return;
                }
                // The signals carry no value (NewStatus excepted), so re-read the item.
                let (service, order) = (self.entries[index].service.clone(), self.entries[index].item.order);
                if let Some(item) = read_item(&self.conn, &service, &path, order).await {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.owner == sender && e.path == path) {
                        entry.item = item;
                        self.publish();
                    }
                }
            }
            Event::Call { service, path, call } => self.spawn_call(service, path, call),
            Event::OpenMenu { token, service, path, menu, x, y } => self.spawn_open_menu(token, service, path, menu, (x, y)),
            Event::MenuReady { token, service, menu, items } => {
                let listener = self.listen(&service, &menu).await;
                self.open_menu = listener.map(|_listener| OpenMenu { service: service.clone(), menu: menu.clone(), _listener, refreshing: false, dirty: false, revision: 0 });
                push_result(MenuResult::Open { token, service, menu, items });
            }
            Event::MenuAboutToShow { service, menu, id } => {
                if self.is_open(&service, &menu) {
                    self.spawn_refresh(service, menu, id, true);
                }
            }
            Event::MenuClose { service, menu } => {
                if self.is_open(&service, &menu) {
                    self.open_menu = None;
                }
            }
            Event::MenuClick { service, menu, id } => {
                let conn = self.conn.clone();
                conn.clone().executor().spawn(async move { bar_dbusmenu::clicked(&conn, &service, &menu, id).await }, "tray-menu-click").detach();
            }
            Event::MenuSignal { service, menu, parent, revision } => {
                let Some(open) = self.open_menu.as_mut().filter(|o| o.service == service && o.menu == menu) else { return };
                if let Some(r) = revision {
                    if r <= open.revision {
                        return;
                    }
                    open.revision = r;
                }
                if open.refreshing {
                    open.dirty = true;
                } else {
                    open.refreshing = true;
                    self.spawn_refresh(service, menu, parent, false);
                }
            }
            Event::MenuRefreshDone { service, menu } => {
                let Some(open) = self.open_menu.as_mut().filter(|o| o.service == service && o.menu == menu) else { return };
                if std::mem::take(&mut open.dirty) {
                    self.spawn_refresh(service, menu, 0, false);
                } else {
                    open.refreshing = false;
                }
            }
            Event::MenuUpdate { service, menu, parent, items } => {
                if self.is_open(&service, &menu) {
                    push_result(MenuResult::Update { service, menu, parent, items });
                }
            }
        }
    }

    fn is_open(&self, service: &str, menu: &str) -> bool {
        self.open_menu.as_ref().is_some_and(|o| o.service == service && o.menu == menu)
    }

    /// Listens to `LayoutUpdated` and `ItemsPropertiesUpdated` of one menu until the task is dropped.
    async fn listen(&self, service: &str, menu: &str) -> Option<zbus::Task<()>> {
        let rule = MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(service.to_owned())
            .ok()?
            .interface(bar_dbusmenu::IFACE)
            .ok()?
            .path(menu.to_owned())
            .ok()?
            .build();
        let mut stream = MessageStream::for_match_rule(rule, &self.conn, None).await.ok()?;
        let events = EVENTS.get()?.clone();
        let (service, menu) = (service.to_owned(), menu.to_owned());
        Some(self.conn.executor().spawn(
            async move {
                while let Some(Ok(message)) = stream.next().await {
                    let header = message.header();
                    let (parent, revision) = match header.member().map(|m| m.as_str()) {
                        Some("LayoutUpdated") => message.body().deserialize::<(u32, i32)>().map_or((0, None), |(r, parent)| (parent, Some(r))),
                        Some("ItemsPropertiesUpdated") => (0, None),
                        _ => continue,
                    };
                    let event = Event::MenuSignal { service: service.clone(), menu: menu.clone(), parent, revision };
                    if events.send(event).await.is_err() {
                        break;
                    }
                }
            },
            "tray-menu-signals",
        ))
    }

    /// Re-reads the subtree under `parent` (after `AboutToShow` when `ask`, and only if it says the
    /// layout changed) and reports it as an update.
    fn spawn_refresh(&self, service: String, menu: String, parent: i32, ask: bool) {
        let conn = self.conn.clone();
        conn.clone()
            .executor()
            .spawn(
                async move {
                    let items = async {
                        if ask && bar_dbusmenu::about_to_show(&conn, &service, &menu, parent).await != Some(true) {
                            return None;
                        }
                        let node = bar_dbusmenu::get_layout(&conn, &service, &menu, parent).await?;
                        let items = bar_dbusmenu::convert_guarded(&node.children, &|p| menu_icon(p.icon_name.as_deref(), p.icon_data.as_deref()))?;
                        (parent != 0 || !items.is_empty()).then_some(items)
                    }
                    .await;
                    if let Some(items) = items {
                        send(Event::MenuUpdate { service: service.clone(), menu: menu.clone(), parent, items });
                    }
                    if !ask {
                        send(Event::MenuRefreshDone { service, menu });
                    }
                },
                "tray-menu-refresh",
            )
            .detach();
    }

    /// Fetches the item's menu; on failure asks the item to show its own.
    fn spawn_open_menu(&self, token: u64, service: String, path: String, menu: String, at: (i32, i32)) {
        let conn = self.conn.clone();
        conn.clone()
            .executor()
            .spawn(
                async move {
                    let mut items = Vec::new();
                    // Electron's indicators fill the menu on the first layout after AboutToShow,
                    // and can answer an empty root before that: retry once.
                    for attempt in 0..2 {
                        if attempt > 0 {
                            async_io::Timer::after(Duration::from_millis(100)).await;
                        }
                        let _ = bar_dbusmenu::about_to_show(&conn, &service, &menu, 0).await;
                        if let Some(node) = bar_dbusmenu::get_layout(&conn, &service, &menu, 0).await {
                            items = bar_dbusmenu::convert_guarded(&node.children, &|p| menu_icon(p.icon_name.as_deref(), p.icon_data.as_deref())).unwrap_or_default();
                        }
                        if !items.is_empty() {
                            break;
                        }
                    }
                    if items.is_empty() {
                        send(Event::Call { service, path, call: Call::ContextMenu(at.0, at.1) });
                    } else {
                        send(Event::MenuReady { token, service, menu, items });
                    }
                },
                "tray-menu-open",
            )
            .detach();
    }

    async fn add(&mut self, service: String, path: String, announce: bool) {
        if self.entries.iter().any(|e| e.service == service && e.path == path) {
            return;
        }
        let Ok(name) = BusName::try_from(service.as_str()) else { return };
        let Ok(owner) = self.dbus.get_name_owner(name).await else { return };
        let order = self.next_order;
        self.next_order += 1;
        let item = read_item(&self.conn, &service, &path, order)
            .await
            .unwrap_or_else(|| TrayItem { service: service.clone(), path: path.clone(), order, id: service.clone(), ..Default::default() });
        self.entries.push(Entry { service: service.clone(), path: path.clone(), owner: owner.to_string(), item });
        if self.watcher_mode {
            let entry = format!("{service}{path}");
            if let Ok(mut registered) = self.registered.lock() {
                if !registered.contains(&entry) {
                    registered.push(entry.clone());
                }
            }
            if announce {
                self.emit_watcher(Signal::ItemRegistered(entry.clone())).await;
            }
        }
        self.publish();
    }

    async fn remove(&mut self, service: &str, path: &str) {
        let before = self.entries.len();
        self.entries.retain(|e| !(e.service == service && e.path == path));
        if self.entries.len() == before {
            return;
        }
        if self.watcher_mode {
            let entry = format!("{service}{path}");
            if let Ok(mut registered) = self.registered.lock() {
                registered.retain(|r| *r != entry);
            }
            self.emit_watcher(Signal::ItemUnregistered(entry.clone())).await;
        }
        self.publish();
    }

    fn publish(&self) {
        if let Ok(mut state) = STATE.lock() {
            *state = self.entries.iter().map(|e| e.item.clone()).collect();
        }
        crate::bar_status::bump();
    }

    fn spawn_call(&self, service: String, path: String, what: Call) {
        let conn = self.conn.clone();
        conn.clone()
            .executor()
            .spawn(
                async move {
                    let (method, x, y) = match what {
                        Call::Activate(x, y) => ("Activate", x, y),
                        Call::SecondaryActivate(x, y) => ("SecondaryActivate", x, y),
                        Call::ContextMenu(x, y) => ("ContextMenu", x, y),
                    };
                    let args = (x, y);
                    let send = conn.call_method(Some(service.as_str()), path.as_str(), Some(ITEM_IFACE), method, &args);
                    if let Some(Err(e)) = timed(send).await {
                        tracing::debug!("tray {method} on {service}{path} failed: {e}");
                    }
                },
                "tray-call",
            )
            .detach();
    }
}

fn prop<T: TryFrom<OwnedValue>>(props: &HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    T::try_from(props.get(name)?.try_clone().ok()?).ok()
}

type RawPixmaps = Vec<(i32, i32, Vec<u8>)>;

fn pixmaps(raw: Option<RawPixmaps>) -> Vec<Pixmap> {
    raw.unwrap_or_default().into_iter().map(|(width, height, argb)| Pixmap { width, height, argb }).collect()
}

/// Reads every property of one item. `None` when the item does not answer.
async fn read_item(conn: &Connection, service: &str, path: &str, order: u64) -> Option<TrayItem> {
    let props_proxy = fdo::PropertiesProxy::builder(conn).destination(service.to_owned()).ok()?.path(path.to_owned()).ok()?.build().await.ok()?;
    let props = timed(props_proxy.get_all(zbus::names::InterfaceName::from_static_str_unchecked(ITEM_IFACE))).await?.ok()?;

    let theme_path: String = prop(&props, "IconThemePath").unwrap_or_default();
    let icon_name: String = prop(&props, "IconName").unwrap_or_default();
    let attention_name: String = prop(&props, "AttentionIconName").unwrap_or_default();
    let tooltip: Option<(String, RawPixmaps, String, String)> = prop(&props, "ToolTip");
    let (tooltip_title, tooltip_text) = tooltip.map(|t| (t.2, strip_markup(&t.3))).unwrap_or_default();
    let menu: Option<OwnedObjectPath> = prop(&props, "Menu");
    let status: String = prop(&props, "Status").unwrap_or_default();
    Some(TrayItem {
        service: service.to_owned(),
        path: path.to_owned(),
        order,
        id: prop(&props, "Id").unwrap_or_default(),
        title: prop(&props, "Title").unwrap_or_default(),
        status: Status::parse(&status),
        icon: IconSpec { file: resolve_icon(&icon_name, &theme_path), pixmaps: pixmaps(prop(&props, "IconPixmap")) },
        attention: IconSpec { file: resolve_icon(&attention_name, &theme_path), pixmaps: pixmaps(prop(&props, "AttentionIconPixmap")) },
        tooltip_title,
        tooltip_text,
        item_is_menu: prop(&props, "ItemIsMenu").unwrap_or(false),
        menu: menu.map(|m| m.to_string()).unwrap_or_default(),
    })
}

/// Tooltip text may carry a small HTML subset; drop the tags.
fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_owned()
}

// ---- icon lookup ----

/// Resolves an icon name to a file: an absolute path as is, then the item's
/// own `IconThemePath`, then the user's GTK icon theme (hicolor as the
/// fallback), by freedesktop icon-theme lookup.
fn resolve_icon(name: &str, theme_path: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return Path::new(name).is_file().then(|| PathBuf::from(name));
    }
    if !theme_path.is_empty() {
        if let Some(found) = find_in_theme_dir(Path::new(theme_path), name) {
            return Some(found);
        }
    }
    let theme = gtk_icon_theme();
    freedesktop_icons::lookup(name)
        .with_theme(&theme)
        .with_size(LOOKUP_SIZE)
        .with_cache()
        .find()
        .or_else(|| freedesktop_icons::lookup(name).with_size(LOOKUP_SIZE).with_cache().find())
}

fn gtk_icon_theme() -> String {
    static THEME: OnceLock<String> = OnceLock::new();
    THEME
        .get_or_init(|| {
            let home = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")));
            home.and_then(|dir| std::fs::read_to_string(dir.join("gtk-3.0/settings.ini")).ok())
                .and_then(|text| parse_icon_theme(&text))
                .unwrap_or_else(|| "hicolor".to_owned())
        })
        .clone()
}

fn parse_icon_theme(ini: &str) -> Option<String> {
    ini.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "gtk-icon-theme-name").then(|| value.trim().trim_matches('"').to_owned()).filter(|v| !v.is_empty())
    })
}

/// A theme directory an item ships: flat (`name.png`) or hicolor-shaped
/// (`hicolor/48x48/apps/name.png`), searched a few levels down. SVG wins;
/// otherwise the raster nearest `LOOKUP_SIZE`.
fn find_in_theme_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut best: Option<(u32, PathBuf)> = None;
    let mut stack = vec![(dir.to_owned(), 0u32)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&current) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth < 4 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if path.file_stem().and_then(|s| s.to_str()) != Some(name) {
                continue;
            }
            let rank = match path.extension().and_then(|e| e.to_str()) {
                Some("svg") => 0,
                Some("png") => {
                    let edge = path.parent().and_then(|p| p.parent()).and_then(|p| p.file_name()).and_then(|n| n.to_str()).and_then(|n| n.split('x').next()).and_then(|n| n.parse::<i64>().ok()).unwrap_or(0);
                    1 + (edge - LOOKUP_SIZE as i64).unsigned_abs() as u32
                }
                _ => continue,
            };
            if best.as_ref().is_none_or(|(r, p)| (rank, &path) < (*r, p)) {
                best = Some((rank, path));
            }
        }
    }
    best.map(|(_, p)| p)
}

// ---- module ----

pub(crate) struct TrayModule {
    cfg: BarTrayConfig,
    /// Visible items in display order.
    items: Vec<TrayItem>,
    /// Index of the first item shown; the window is `cfg.slots` long.
    offset: usize,
    hover: Option<usize>,
    spacing: std::cell::Cell<f32>,
}

impl TrayModule {
    pub(crate) fn new(cfg: BarTrayConfig) -> Self {
        ensure_started();
        Self { cfg, items: Vec::new(), offset: 0, hover: None, spacing: std::cell::Cell::new(0.0) }
    }

    fn slots(&self) -> usize {
        self.cfg.slots.max(1)
    }

    fn max_offset(&self) -> usize {
        self.items.len().saturating_sub(self.slots())
    }

    fn icon_size(&self, edge: &EdgeInfo) -> f32 {
        let fit = (edge.thickness - 2.0 * FIT_MARGIN).max(8.0);
        self.cfg.icon_size.unwrap_or(fit).clamp(1.0, edge.thickness.max(1.0))
    }

    /// The items in the window, with their index in the full list.
    fn window(&self) -> impl Iterator<Item = (usize, &TrayItem)> {
        self.items.iter().enumerate().skip(self.offset).take(self.slots())
    }

    fn item_at(&self, x: f32, y: f32, edge: &EdgeInfo) -> Option<usize> {
        let along = match edge.orientation {
            Orientation::Horizontal => x,
            Orientation::Vertical => y,
        };
        let shown = self.items.len().saturating_sub(self.offset).min(self.slots());
        hit_index(along, self.icon_size(edge), self.spacing.get(), shown).map(|i| i + self.offset)
    }
}

/// Items sit from the start of the module, `size` long with `spacing` between.
fn hit_index(along: f32, size: f32, spacing: f32, count: usize) -> Option<usize> {
    if along < 0.0 {
        return None;
    }
    let pitch = size + spacing.max(0.0);
    let index = (along / pitch).floor() as usize;
    (index < count && along - index as f32 * pitch <= size).then_some(index)
}

fn visible(mut items: Vec<TrayItem>, hidden: &[String]) -> Vec<TrayItem> {
    items.retain(|i| {
        i.status != Status::Passive
            && !hidden.iter().any(|h| h.eq_ignore_ascii_case(&i.id) || (!i.title.is_empty() && h.eq_ignore_ascii_case(&i.title)))
    });
    items.sort_by(|a, b| (a.order, &a.id).cmp(&(b.order, &b.id)));
    items
}

fn item_key(item: &TrayItem) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&item.service, &item.path).hash(&mut hasher);
    // Keeps clear of the runtime's pill key and the ghost/glow bits.
    hasher.finish() & ((1 << 40) - 1)
}

/// Keys for the "more icons this way" markers, outside the item key range.
const KEY_MORE_START: u64 = 1 << 41;
const KEY_MORE_END: u64 = (1 << 41) + 1;

impl BarModule for TrayModule {
    fn tick(&mut self, _ctx: &ModuleContext) {
        self.items = visible(snapshot(), &self.cfg.hidden);
        self.offset = self.offset.min(self.max_offset());
        if self.hover.is_some_and(|h| h >= self.items.len()) {
            self.hover = None;
        }
    }

    fn uses_status(&self) -> bool {
        true
    }

    /// Always `slots` icons wide, so neighbors never move as apps come and go.
    fn size_request(&self, ctx: &ModuleContext, edge: &EdgeInfo) -> f32 {
        self.spacing.set(ctx.spacing);
        let n = self.slots() as f32;
        n * self.icon_size(edge) + (n - 1.0) * ctx.spacing.max(0.0)
    }

    fn scene(&self, ctx: &ModuleContext, edge: &EdgeInfo, length: f32) -> BarScene {
        self.spacing.set(ctx.spacing);
        let mut scene = BarScene::default();
        let size = self.icon_size(edge);
        let pitch = size + ctx.spacing.max(0.0);
        let across = (edge.thickness - size) / 2.0;
        let place = |along: f32, extent: f32, thickness: f32, cross: f32| match edge.orientation {
            Orientation::Horizontal => LocalRect::new(along, cross, extent, thickness),
            Orientation::Vertical => LocalRect::new(cross, along, thickness, extent),
        };
        for (slot, (_, item)) in self.window().enumerate() {
            let rect = place(slot as f32 * pitch, size, size, across);
            let spec = if item.status == Status::NeedsAttention && !item.attention.is_empty() { &item.attention } else { &item.icon };
            // Pixmaps are picked for twice the size so a scaled output stays sharp.
            match spec.register((size * 2.0).ceil() as u32) {
                Some(image) => scene.push(item_key(item), rect, ItemKind::Icon { image, size }),
                None => {
                    let mut color = ctx.palette.muted;
                    color[3] *= 0.5;
                    scene.push(item_key(item), rect, ItemKind::Shape { radii: [size / 2.0; 4], color, nits: None });
                }
            }
        }
        let marker = size / 2.0;
        let mark = |scene: &mut BarScene, key: u64, along: f32| {
            let mut color = ctx.palette.accent;
            color[3] *= 0.8;
            scene.push(key, place(along, MORE_MARKER, marker, (edge.thickness - marker) / 2.0), ItemKind::Shape { radii: [MORE_MARKER / 2.0; 4], color, nits: None });
        };
        if self.offset > 0 {
            mark(&mut scene, KEY_MORE_START, 0.0);
        }
        if self.offset < self.max_offset() {
            mark(&mut scene, KEY_MORE_END, (length - MORE_MARKER).max(0.0));
        }
        scene
    }

    fn next_tick(&self, _ctx: &ModuleContext) -> Option<Instant> {
        None
    }

    fn tooltip(&self, _ctx: &ModuleContext, _edge: &EdgeInfo) -> Option<String> {
        let item = self.items.get(self.hover?)?;
        let head = [&item.tooltip_title, &item.title, &item.id].into_iter().find(|s| !s.is_empty())?;
        if !item.tooltip_title.is_empty() && !item.tooltip_text.is_empty() {
            return Some(format!("{head}\n{}", item.tooltip_text));
        }
        Some(head.clone())
    }

    fn event(&mut self, event: &ModuleEvent, edge: &EdgeInfo) -> Option<ModuleAction> {
        let (x, y) = match *event {
            ModuleEvent::Click { x, y, .. } | ModuleEvent::Scroll { x, y, .. } | ModuleEvent::Hover { x, y } => (x, y),
        };
        let index = self.item_at(x, y, edge);
        match *event {
            ModuleEvent::Hover { .. } => self.hover = index,
            // The wheel moves the window through the list; it never reaches the apps.
            ModuleEvent::Scroll { up, .. } => {
                self.offset = if up { self.offset.saturating_sub(1) } else { (self.offset + 1).min(self.max_offset()) };
            }
            ModuleEvent::Click { button, .. } => {
                let item = self.items.get(index?)?;
                let click = match button {
                    ClickButton::Left if !item.item_is_menu => TrayClick::Activate,
                    ClickButton::Left | ClickButton::Right if has_menu(&item.menu) => TrayClick::Menu,
                    ClickButton::Left | ClickButton::Right => TrayClick::ContextMenu,
                    ClickButton::Middle => TrayClick::Secondary,
                };
                let menu = if has_menu(&item.menu) { item.menu.clone() } else { String::new() };
                return Some(ModuleAction::Tray(TrayRequest { service: item.service.clone(), path: item.path.clone(), menu, click }));
            }
        }
        None
    }
}

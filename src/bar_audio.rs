//! Audio backend for the bar's volume module: one thread talks to PulseAudio
//! (or PipeWire through pipewire-pulse), publishes the default sink's state
//! into a shared snapshot, and takes commands over a channel. The compositor
//! is woken through a calloop channel; nothing here blocks or panics it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::subscribe::InterestMaskSet;
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::volume::{ChannelVolumes, Volume};
use smithay::reexports::calloop::channel::Sender;

const RETRY: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Sink {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AudioState {
    pub available: bool,
    /// Average over the channels, percent of nominal (may exceed 100).
    pub volume: f32,
    pub muted: bool,
    pub description: String,
    pub default_sink: String,
    pub sinks: Vec<Sink>,
}

#[derive(Debug)]
enum Command {
    SetVolume(f32),
    ToggleMute,
    SetDefault(String),
}

static SHARED: Mutex<AudioState> = Mutex::new(AudioState {
    available: false,
    volume: 0.0,
    muted: false,
    description: String::new(),
    default_sink: String::new(),
    sinks: Vec::new(),
});
static VERSION: AtomicU64 = AtomicU64::new(0);
static WAKE: OnceLock<Sender<()>> = OnceLock::new();
static COMMANDS: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
static START: Once = Once::new();

/// Hands over the calloop sender the audio thread pings after each update.
pub(crate) fn install_wake(sender: Sender<()>) {
    let _ = WAKE.set(sender);
}

/// Starts the audio thread the first time a volume module exists.
pub(crate) fn ensure_started() {
    START.call_once(|| {
        let (tx, rx) = mpsc::channel();
        let _ = COMMANDS.set(tx);
        if std::thread::Builder::new().name("bar-audio".into()).spawn(move || run(rx)).is_err() {
            tracing::warn!("bar audio thread failed to start");
        }
    });
}

/// Wakes the render loop from any thread.
pub(crate) fn wake() {
    if let Some(wake) = WAKE.get() {
        let _ = wake.send(());
    }
}

pub(crate) fn version() -> u64 {
    VERSION.load(Ordering::Acquire)
}

pub(crate) fn snapshot() -> AudioState {
    SHARED.lock().map(|s| s.clone()).unwrap_or_default()
}

fn send(command: Command) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(command);
    }
}

pub(crate) fn set_volume(percent: f32) {
    send(Command::SetVolume(percent));
}

pub(crate) fn toggle_mute() {
    send(Command::ToggleMute);
}

pub(crate) fn set_default_sink(name: &str) {
    send(Command::SetDefault(name.to_owned()));
}

fn publish(state: AudioState) {
    if let Ok(mut shared) = SHARED.lock() {
        if *shared == state {
            return;
        }
        *shared = state;
    }
    VERSION.fetch_add(1, Ordering::Release);
    if let Some(wake) = WAKE.get() {
        let _ = wake.send(());
    }
}

fn run(commands: mpsc::Receiver<Command>) {
    loop {
        serve(&commands);
        publish(AudioState::default());
        let deadline = Instant::now() + RETRY;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match commands.recv_timeout(left) {
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[derive(Default)]
struct Local {
    state: AudioState,
    channels: u8,
    /// Newest volume target not yet sent; only one set-volume is in flight.
    pending: Option<f32>,
    in_flight: bool,
}

/// One connection's lifetime: returns when the server goes away or fails.
fn serve(commands: &mpsc::Receiver<Command>) {
    let Some(mut mainloop) = Mainloop::new() else { return };
    let Some(context) = Context::new(&mainloop, "rubix") else { return };
    let context = Rc::new(RefCell::new(context));
    if context.borrow_mut().connect(None, FlagSet::NOFLAGS, None).is_err() {
        return;
    }
    let started = Instant::now();
    loop {
        if !matches!(mainloop.iterate(false), IterateResult::Success(_)) {
            return;
        }
        match context.borrow().get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => return,
            _ => {}
        }
        if started.elapsed() > CONNECT_TIMEOUT {
            return;
        }
        std::thread::sleep(POLL);
    }

    let local = Rc::new(RefCell::new(Local::default()));
    {
        let (ctx, loc) = (context.clone(), local.clone());
        let mut c = context.borrow_mut();
        c.set_subscribe_callback(Some(Box::new(move |_, _, _| refresh(&ctx, &loc))));
        c.subscribe(InterestMaskSet::SINK | InterestMaskSet::SERVER, |_| {});
    }
    refresh(&context, &local);

    loop {
        // Drain every ready event so chained queries (server info, then sink
        // list) finish without a poll sleep between them.
        loop {
            match mainloop.iterate(false) {
                IterateResult::Success(0) => break,
                IterateResult::Success(_) => {}
                _ => return,
            }
        }
        if !matches!(context.borrow().get_state(), State::Ready) {
            return;
        }
        match commands.recv_timeout(POLL) {
            Ok(command) => {
                apply(&context, &local, command);
                while let Ok(next) = commands.try_recv() {
                    apply(&context, &local, next);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn apply(context: &Rc<RefCell<Context>>, local: &Rc<RefCell<Local>>, command: Command) {
    let (name, muted, channels) = {
        let l = local.borrow();
        (l.state.default_sink.clone(), l.state.muted, l.channels)
    };
    match command {
        Command::SetVolume(percent) if !name.is_empty() && channels > 0 => {
            local.borrow_mut().pending = Some(percent);
            send_pending(context, local);
        }
        Command::ToggleMute if !name.is_empty() => {
            context.borrow().introspect().set_sink_mute_by_name(&name, !muted, None);
        }
        Command::SetDefault(sink) => {
            context.borrow_mut().set_default_sink(&sink, |_| {});
        }
        _ => {}
    }
}

fn send_pending(context: &Rc<RefCell<Context>>, local: &Rc<RefCell<Local>>) {
    let (name, channels, percent) = {
        let mut l = local.borrow_mut();
        if l.in_flight {
            return;
        }
        let Some(percent) = l.pending.take() else { return };
        l.in_flight = true;
        (l.state.default_sink.clone(), l.channels, percent)
    };
    let raw = (percent.max(0.0) / 100.0 * Volume::NORMAL.0 as f32).round() as u32;
    let mut volumes = ChannelVolumes::default();
    volumes.set(channels, Volume(raw));
    let (ctx, loc) = (context.clone(), local.clone());
    context.borrow().introspect().set_sink_volume_by_name(
        &name,
        &volumes,
        Some(Box::new(move |_| {
            loc.borrow_mut().in_flight = false;
            send_pending(&ctx, &loc);
        })),
    );
}

/// Re-reads the default sink and the sink list, then publishes.
fn refresh(context: &Rc<RefCell<Context>>, local: &Rc<RefCell<Local>>) {
    let (ctx, loc) = (context.clone(), local.clone());
    context.borrow().introspect().get_server_info(move |info| {
        let default = info.default_sink_name.as_deref().unwrap_or_default().to_owned();
        let rows: Rc<RefCell<Vec<(Sink, f32, bool, u8)>>> = Rc::default();
        let loc = loc.clone();
        ctx.borrow().introspect().get_sink_info_list(move |item| match item {
            ListResult::Item(s) => {
                let sink = Sink {
                    name: s.name.as_deref().unwrap_or_default().to_owned(),
                    description: s.description.as_deref().unwrap_or_default().to_owned(),
                };
                let volume = s.volume.avg().0 as f32 / Volume::NORMAL.0 as f32 * 100.0;
                rows.borrow_mut().push((sink, volume, s.mute, s.volume.len()));
            }
            ListResult::End => {
                let rows = rows.borrow();
                let current = rows.iter().find(|r| r.0.name == default);
                let mut l = loc.borrow_mut();
                l.channels = current.map_or(0, |r| r.3);
                l.state = AudioState {
                    available: true,
                    volume: current.map_or(0.0, |r| r.1),
                    muted: current.is_some_and(|r| r.2),
                    description: current.map(|r| r.0.description.clone()).unwrap_or_default(),
                    default_sink: default.clone(),
                    sinks: rows.iter().map(|r| r.0.clone()).collect(),
                };
                publish(l.state.clone());
            }
            ListResult::Error => {}
        });
    });
}

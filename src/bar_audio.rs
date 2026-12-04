//! Audio backend for the bar's volume module: one thread talks to PulseAudio
//! (or PipeWire through pipewire-pulse), publishes the default sink's state
//! into a shared snapshot, and takes commands over a channel. The compositor
//! is woken through a calloop channel; nothing here blocks or panics it.

use std::cell::RefCell;
use std::rc::Rc;
use std::os::raw::{c_ulong, c_void};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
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
/// Write end of the self-pipe that wakes the audio thread's blocking poll.
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);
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
        let mut fds = [-1i32; 2];
        // SAFETY: plain pipe2 into a two-element array.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            tracing::warn!("bar audio wake pipe failed");
            return;
        }
        WAKE_FD.store(fds[1], Ordering::Release);
        let read_fd = fds[0];
        if std::thread::Builder::new().name("bar-audio".into()).spawn(move || run(rx, read_fd)).is_err() {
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
        let fd = WAKE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            // SAFETY: writes one byte from a live stack value; a full pipe already means awake.
            unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
        }
    }
}

/// Poll function for the pulse mainloop: the stock one plus the wake pipe, so a
/// blocking iterate returns as soon as a command is queued.
extern "C" fn poll_with_wake(
    ufds: *mut libc::pollfd,
    nfds: c_ulong,
    timeout: i32,
    userdata: *mut c_void,
) -> i32 {
    let wake_fd = userdata as isize as i32;
    let n = nfds as usize;
    // SAFETY: pulse hands a valid array of nfds entries.
    let given = unsafe { std::slice::from_raw_parts_mut(ufds, n) };
    let mut all: Vec<libc::pollfd> = Vec::with_capacity(n + 1);
    all.extend_from_slice(given);
    all.push(libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 });
    // SAFETY: all is a valid pollfd array of its length.
    let ret = unsafe { libc::poll(all.as_mut_ptr(), all.len() as libc::nfds_t, timeout) };
    if ret < 0 {
        return ret;
    }
    given.copy_from_slice(&all[..n]);
    if all[n].revents != 0 {
        let mut sink = [0u8; 64];
        // SAFETY: nonblocking read into a local buffer.
        while unsafe { libc::read(wake_fd, sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
        return ret - 1;
    }
    ret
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

fn run(commands: mpsc::Receiver<Command>, wake_fd: i32) {
    loop {
        serve(&commands, wake_fd);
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
fn serve(commands: &mpsc::Receiver<Command>, wake_fd: i32) {
    let Some(mut mainloop) = Mainloop::new() else { return };
    mainloop.set_poll_func((poll_with_wake, wake_fd as isize as *mut c_void));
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
        loop {
            match commands.try_recv() {
                Ok(command) => apply(&context, &local, command),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if !matches!(mainloop.iterate(true), IterateResult::Success(_)) {
            return;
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

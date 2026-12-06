#![allow(irrefutable_let_patterns)]

mod handlers;
mod watchdog;
mod bar;
mod bar_audio;
mod bar_custom;
mod bar_rings;
mod bar_geometry;
mod bar_icons;
mod bar_layers;
mod bar_layout;
mod bar_map;
mod map_search;
mod bar_minimap;
mod bar_modules;
mod bar_network;
mod bar_network_wifi;
mod bar_status;
mod bar_tray;
mod bar_dbusmenu;
mod bar_popup;
mod bar_runtime;
mod bar_scene;

mod color_management;
mod compose;
mod config;
mod config_writeback;
mod learn;
mod learn_rows;
mod learn_runtime;
mod learn_scene;
mod cursor;
mod border_fx;
mod decoration;
mod device_profile;
mod devices;
mod emit_key;
mod evdev_keys;
mod key_fates;
mod remap;
mod analog;
mod analog_devices;
mod depth_gesture;
mod device_control;
mod gesture;
mod typing;
mod input_bindings;
mod input_ipc;
mod layers;
mod layer_runtime;
mod pointer_bindings;
mod pointer_drag;
mod pointer_input;
mod edid;
mod color_math;
mod wallpaper;
mod focus;
mod grabs;
mod hdr;
mod hdr_shaders;
mod indicators;
mod input;
mod ipc;
mod model;
mod output_power;
mod palette;
mod theme;
mod portal;
mod rounding;
mod foreign_toplevel;
mod screencopy;
mod session_lock;
mod stack;
mod stack_anim;
mod state;
mod text;
mod udev;
mod winit;

use smithay::reexports::{
    calloop::{EventLoop, LoopHandle},
    wayland_server::{Display, DisplayHandle},
};
use smithay::xwayland::{X11Wm, XWayland, XWaylandEvent};
use std::process::Stdio;
pub use state::RubixState;

static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

static GREETER_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `rubix --greeter`: compositor for a login greeter. Set once in `main`
/// before the config is read; every session-only subsystem checks it.
pub(crate) fn greeter_mode() -> bool {
    GREETER_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// What `main` was asked to start, after the client subcommands are ruled out.
#[derive(Debug, PartialEq)]
enum Launch {
    /// A normal session, optionally spawning one command (`-c`, nested dev).
    Session(Option<String>),
    /// `--start-locked`: a normal session that boots locked; see `session_lock`.
    StartLocked,
    /// `--greeter -- <command> [args...]`: run the command, exit when it does.
    Greeter(Vec<String>),
    Help,
}

const USAGE: &str = "usage: rubix [-c|--command <cmd>]
       rubix --start-locked
       rubix --greeter -- <command> [args...]
       rubix screen on|off|toggle|status [OUTPUT]
       rubix idle poke
       rubix palette ...
       rubix theme ...";

/// `None` for anything that is not a known launch form, so a mistyped
/// subcommand prints usage instead of starting a second compositor.
fn parse_launch(args: &[String]) -> Option<Launch> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => Some(Launch::Session(None)),
        ["-c" | "--command", command] => Some(Launch::Session(Some(command.to_string()))),
        ["--start-locked"] => Some(Launch::StartLocked),
        ["-h" | "--help"] => Some(Launch::Help),
        ["--greeter", rest @ ..] => {
            let command = rest.strip_prefix(&["--"]).unwrap_or(rest);
            (!command.is_empty()).then(|| Launch::Greeter(command.iter().map(|a| a.to_string()).collect()))
        }
        _ => None,
    }
}

/// Spawn the greeter and stop the event loop when it exits, whatever its
/// status, so greetd can start the chosen session right away.
fn spawn_greeter(
    event_loop: &EventLoop<RubixState>,
    command: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    use smithay::reexports::calloop::channel;
    // No XWayland runs here; an inherited DISPLAY would point at someone else's.
    let mut child = std::process::Command::new(&command[0])
        .args(&command[1..])
        .env_remove("DISPLAY")
        .spawn()
        .map_err(|e| format!("greeter: failed to spawn {:?}: {e}", command[0]))?;
    tracing::info!("startup: greeter {:?} spawned at {:.3}s", command[0], since_start());
    let (tx, rx) = channel::channel::<std::io::Result<std::process::ExitStatus>>();
    event_loop
        .handle()
        .insert_source(rx, |event, _, data: &mut RubixState| {
            if let channel::Event::Msg(status) = event {
                match status {
                    Ok(status) => tracing::info!("greeter exited ({status}) at {:.3}s; shutting down", since_start()),
                    Err(e) => tracing::warn!("greeter wait failed ({e}); shutting down"),
                }
                data.loop_signal.stop();
            }
        })
        .map_err(|e| format!("greeter: failed to register exit watch: {e}"))?;
    std::thread::Builder::new()
        .name("greeter-wait".into())
        .spawn(move || {
            let _ = tx.send(child.wait());
        })?;
    Ok(())
}

/// Seconds since `main` started, for the `startup:` timeline log lines.
pub(crate) fn since_start() -> f64 {
    PROCESS_START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Which rendering/input backend to drive.
enum Backend {
    /// Nested window under a host compositor (winit) -- dev/testing.
    Winit,
    /// Direct DRM/KMS + libinput on a bare TTY (Track B).
    Udev,
}

/// Pick a backend. An explicit `RUBIX_BACKEND=winit|udev|tty` wins; otherwise run
/// nested when a host display is present (`WAYLAND_DISPLAY`/`DISPLAY` set) and drive
/// the TTY when it isn't. Detection runs before `init_winit` clobbers
/// `WAYLAND_DISPLAY` with our own socket, so it sees the host environment.
/// Give a user-facing child `/dev/null` for stdin/stdout/stderr. Rubix's own stdout and
/// stderr are usually a pipe into the session's log tee, and any descendant that outlives
/// Rubix (a launcher's logger, a game's helper) would keep that pipe open and stall the
/// session script waiting for EOF.
pub(crate) fn detach_stdio(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
}

/// Spawn a fire-and-forget child and reap it on a throwaway thread.
///
/// Nothing in the compositor handles SIGCHLD, so a child left unwaited sits as a
/// zombie holding a pid slot for the life of the session. The keybind spawn path
/// leaked 428 of them over a fortnight before it was fixed; the callers here leak
/// far more slowly (a couple per XWayland start, one per startup command), but
/// XWayland can restart, so they accumulate too. Same posture as
/// `spawn_detached_shell` in state.rs -- never block the compositor thread on a
/// user command.
fn spawn_reaped(mut cmd: std::process::Command) {
    detach_stdio(&mut cmd);
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("spawn failed: {e}"),
    }
}

fn detect_backend() -> Backend {
    match std::env::var("RUBIX_BACKEND").as_deref() {
        Ok("winit") => Backend::Winit,
        Ok("udev") | Ok("tty") => Backend::Udev,
        _ => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var_os("DISPLAY").is_some()
            {
                Backend::Winit
            } else {
                Backend::Udev
            }
        }
    }
}

/// Watch the user config file for live keybind reload. Best-effort: any failure
/// (no config dir, watcher creation, or registering the watch) logs and leaves
/// the compositor running with its startup binds -- hot-reload is a convenience,
/// never a hard dependency.
fn init_config_watch(event_loop: &EventLoop<RubixState>) {
    use calloop_notify::notify::{RecursiveMode, Watcher};
    use calloop_notify::NotifySource;

    // Create the config directory when it is missing, so a from-scratch
    // install gets hot-reload the moment the user writes their first file
    // rather than only after a restart. Watching the parent instead does not
    // actually achieve that: a non-recursive watch on the parent cannot see a
    // file created inside a newly-created subdirectory, and going recursive on
    // `~/.config` would react to every other application's `.toml`.
    if let Some(dir) = crate::config::config_dir()
        && !dir.exists()
        && let Err(e) = std::fs::create_dir_all(&dir)
    {
        tracing::debug!("could not create config dir {dir:?} ({e}); hot-reload inactive");
    }
    let Some(dir) = crate::config::config_watch_target() else {
        tracing::debug!("no user config to watch; hot-reload inactive");
        return;
    };

    let mut source = match NotifySource::new() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("could not create config watcher ({e}); hot-reload disabled");
            return;
        }
    };

    // Recursive: config files can live in nested subdirectories, not just
    // directly under the root.
    if let Err(e) = source.watch(&dir, RecursiveMode::Recursive) {
        tracing::warn!("config watch failed on {dir:?} ({e}); hot-reload disabled");
        return;
    }

    let registered = event_loop.handle().insert_source(source, move |event, _, data| {
        // Logged before filtering so a live save shows the raw kind + paths --
        // the ground truth for tuning `should_reload` (run with RUST_LOG=rubix=debug).
        tracing::debug!("fs event: {event:?}");
        if crate::config::should_reload(&event) {
            // Debounced rather than reloaded inline -- one save produces a
            // burst of events, the first of which usually sees a truncated
            // file. See `RubixState::schedule_config_reload`.
            data.schedule_config_reload();
        }
    });

    match registered {
        Ok(_) => tracing::info!("watching {dir:?} for config changes"),
        Err(e) => tracing::warn!("failed to register config watch source ({e}); hot-reload disabled"),
    }
}

/// Spawn XWayland and wire up the `X11Wm` once it signals readiness.
/// Best-effort: any failure to spawn just logs and leaves X11 app support
/// off for this run -- XWayland is a convenience layer, never a hard
/// dependency for the wayland-native compositor to start. Also the respawn
/// path: `XwmHandler::disconnected` (xwayland.rs) calls this again after
/// evicting the dead server's windows, so it takes a bare `LoopHandle`
/// rather than the `EventLoop` itself -- that's all a respawn from deep in
/// an event callback has access to.
/// Returns the X display number reserved at spawn: its listening sockets
/// exist from this point, so X clients may connect (and block) before Ready.
pub(crate) fn init_xwayland(loop_handle: &LoopHandle<'static, RubixState>, display_handle: &DisplayHandle) -> Option<u32> {
    // Append, not truncate -- tracing already holds the same path open for
    // its own writer (see `open_log_file`), and a respawn must not stomp on
    // what it already wrote.
    let stderr = log_file_path()
        .and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
        .map_or(Stdio::null(), Stdio::from);
    let (xwayland, xclient) = match XWayland::spawn(
        display_handle,
        None,
        std::iter::empty::<(String, String)>(),
        std::iter::empty::<String>(),
        true,
        Stdio::null(),
        stderr,
        |_| {},
    ) {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!("failed to spawn XWayland ({e}); X11 app support disabled");
            return None;
        }
    };
    let reserved_display = xwayland.display_number();

    let loop_handle = loop_handle.clone();
    let display_handle = display_handle.clone();
    let registered = loop_handle.clone().insert_source(xwayland, move |event, _, data| match event {
        XWaylandEvent::Ready { x11_socket, display_number } => {
            match X11Wm::start_wm(loop_handle.clone(), &display_handle, x11_socket, xclient.clone()) {
                Ok(wm) => {
                    data.xwm = Some(wm);
                    // Stored, not exported: `Ready` fires mid-event-loop with the
                    // libinput/render threads alive, so a global set_var here would
                    // be UB (edition 2024 marks it unsafe for exactly that reason).
                    // Spawned clients get DISPLAY set explicitly from xdisplay at
                    // spawn time (see NavAction::Spawn in input.rs).
                    data.xdisplay = Some(display_number);
                    tracing::info!("startup: XWayland ready on :{display_number} at {:.3}s", since_start());

                    // Pushed on EVERY Ready, respawns included: the startup
                    // command's `import-environment` only ever runs once, so a
                    // respawn onto a new display number (Xwayland is spawned
                    // with -terminate, so this is routine) left every session
                    // unit pointing at a dead server: teams-for-notif restarted
                    // 1320 times overnight against a stale DISPLAY=:0.
                    push_display_env(display_number);
                    // A clean Ready means the new server is up and stable enough
                    // to have started the WM -- forgive whatever rapid-exit count
                    // a prior crash burst left behind, so it doesn't count against
                    // a later, unrelated crash burst hours from now.
                    data.xwayland_respawn_attempts = 0;
                }
                Err(e) => {
                    tracing::warn!("failed to start X11 WM on XWayland :{display_number} ({e})");
                }
            }
        }
        XWaylandEvent::Error => {
            tracing::warn!("XWayland failed to start");
        }
    });

    match registered {
        Ok(_) => {
            tracing::info!("XWayland spawn requested on :{reserved_display}");
            Some(reserved_display)
        }
        Err(e) => {
            tracing::warn!("failed to register XWayland source ({e}); X11 app support disabled");
            None
        }
    }
}

/// Point the systemd --user manager and D-Bus activation at X display `n`.
/// A subprocess, not set_var: this runs mid-event-loop with other threads
/// alive, where a global set_var is UB.
fn push_display_env(n: u32) {
    let display = format!("DISPLAY=:{n}");
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["--user", "set-environment", &display]);
    spawn_reaped(cmd);
    // Same value for D-Bus-activated services (portals, and anything else
    // launched by activation rather than by unit).
    let mut cmd = std::process::Command::new("dbus-update-activation-environment");
    cmd.args(["--systemd", &display]);
    spawn_reaped(cmd);
}

/// Run the configured `startup` commands, once, right after the Wayland socket
/// is published. Not tied to XWayland Ready: DISPLAY is known at spawn, and a
/// respawn must never relaunch the whole session over itself. The startup
/// wallpaper's theme is usually still decoding, so `theme_env` is often empty
/// here; the theme file and `on_change` hook still follow when it lands.
pub(crate) fn run_startup_commands(data: &RubixState, display: Option<u32>) {
    for command in &data.config.startup {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(command);
        if let Some(n) = display {
            cmd.env("DISPLAY", format!(":{n}"));
        }
        cmd.envs(data.theme_env.iter().cloned());
        spawn_reaped(cmd);
        tracing::info!("startup: ran startup command at {:.3}s: {command}", since_start());
    }
}

/// `$XDG_CACHE_HOME/rubix/rubix.log` (or `~/.cache/rubix/rubix.log`), creating
/// the directory. `None` if neither env var is set or the directory can't be
/// created. Shared by `open_log_file` (truncates, for tracing's own writer at
/// startup) and Xwayland's stderr redirect (appends, so respawns don't
/// clobber what tracing already wrote to the same file).
fn log_file_path() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?
        .join("rubix");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("rubix.log"))
}

/// Open `$XDG_CACHE_HOME/rubix/rubix.log` (or `~/.cache/rubix/rubix.log`).
/// Returns `None` if neither env var is set or the file can't be created --
/// logging then falls back to stderr only. On the TTY backend stderr scrolls
/// off an unreachable console, so the file is the only way to see what
/// happened; this makes a log exist without the user having to redirect.
fn open_log_file() -> Option<std::fs::File> {
    let path = log_file_path()?;
    let marker = running_marker(&path);
    // A marker left behind means the last session never reached a clean
    // exit: panic, kill, freeze or hard reset. Its log is the evidence, so it
    // is copied somewhere rotation never touches before anything else.
    if marker.exists() && path.exists() {
        let crashes = path.with_file_name("crashes");
        if std::fs::create_dir_all(&crashes).is_ok() {
            let secs = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            let _ = std::fs::copy(&path, crashes.join(format!("rubix-{}.log", local_stamp(secs))));
        }
    }
    for n in (1..LOG_GENERATIONS).rev() {
        let from = path.with_extension(format!("log.{n}"));
        if from.exists() {
            let _ = std::fs::rename(&from, path.with_extension(format!("log.{}", n + 1)));
        }
    }
    if path.exists() {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let _ = std::fs::write(&marker, std::process::id().to_string());
    // Append mode, so Xwayland's stderr (appended to the same file) lands
    // after our lines instead of being overwritten at our write offset.
    std::fs::File::create(&path).ok()?;
    std::fs::OpenOptions::new().append(true).open(path).ok()
}

/// Rotated `rubix.log.N` files kept besides the live one.
const LOG_GENERATIONS: usize = 10;

/// Exists while a session runs; removed on a clean exit.
fn running_marker(log: &std::path::Path) -> std::path::PathBuf {
    log.with_file_name("rubix.running")
}

/// Remove the running marker so the next start does not file this session as
/// a crash.
fn mark_clean_exit() {
    if let Some(path) = log_file_path() {
        let _ = std::fs::remove_file(running_marker(&path));
    }
}

/// `YYYYMMDD-HHMMSS` in local time, for crash log names.
fn local_stamp(secs: i64) -> String {
    let t = secs as libc::time_t;
    // SAFETY: `tm` is plain data that localtime_r fully overwrites on success.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return secs.to_string();
    }
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

// `rubix screen ...` -- a tight `hyprctl`/`niri msg`-style client for
// `zwlr_output_power_v1` (via `ipc::Request::SetScreenPower`/`ScreenStatus`),
// NOT a general CLI framework. Lives in main.rs (not a submodule) because it
// is intercepted at the very top of `main`, before ANYTHING else -- tracing
// init, the event loop, backend bring-up -- so `rubix screen off` run from a
// shell inside an already-running session talks to that session over IPC
// instead of booting a second compositor. `-c`/`--command` is unaffected: it
// stays exactly where it was, parsed after full bring-up (see below).

/// `rubix screen on|off|toggle|status [OUTPUT]`. `None` if `args` isn't a
/// `screen` invocation at all (caller falls through to normal startup);
/// `Some(exit_code)` otherwise, which the caller must `std::process::exit`
/// immediately -- this never returns into compositor bring-up.
/// `rubix palette PATH [--scale F] [--sdr-white-nits F]` -- decode a wallpaper
/// and print the palette extracted from it as JSON, then exit.
///
/// Runs entirely offline: no socket, no renderer, no compositor. That is the
/// point -- a palette can be checked against the real wallpaper library, and
/// the extraction tuned, without restarting a session to look at the result.
/// Like `handle_screen_subcommand` this must run before any backend bring-up.
fn handle_palette_subcommand(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("palette") {
        return None;
    }
    let rest = &args[1..];
    let Some(path) = rest.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("usage: rubix palette PATH [--scale F] [--sdr-white-nits F]");
        return Some(2);
    };

    let mut scale = 1.0f32;
    let mut sdr_white_nits = crate::config::default_sdr_white_nits();
    let mut iter = rest[1..].iter();
    while let Some(flag) = iter.next() {
        let Some(value) = iter.next().and_then(|v| v.parse::<f32>().ok()) else {
            eprintln!("rubix palette: {flag} needs a numeric value");
            return Some(2);
        };
        match flag.as_str() {
            "--scale" => scale = value,
            "--sdr-white-nits" => sdr_white_nits = value,
            other => {
                eprintln!("rubix palette: unknown flag {other}");
                return Some(2);
            }
        }
    }

    let palette = match crate::wallpaper::palette_for_file(
        std::path::Path::new(path),
        scale,
        sdr_white_nits,
    ) {
        Ok(palette) => palette,
        Err(e) => {
            eprintln!("rubix palette: {e}");
            return Some(1);
        }
    };

    let swatches: Vec<serde_json::Value> = palette
        .swatches
        .iter()
        .map(|s| {
            serde_json::json!({
                "preview": crate::palette::preview_hex(s.abs10k, sdr_white_nits),
                "weight": s.weight,
                "intensity": s.intensity,
                // Peak channel in cd/m^2 -- the number that says whether this
                // swatch is a highlight or a midtone, which no sRGB hex can.
                "peak_nits": s.abs10k.iter().copied().fold(0.0f32, f32::max) * 10_000.0,
                "abs10k": s.abs10k,
            })
        })
        .collect();
    let out = serde_json::json!({
        "path": path,
        "scale": scale,
        "sdr_white_nits": sdr_white_nits,
        "intensity_p50": palette.intensity_p50,
        "intensity_p95": palette.intensity_p95,
        "intensity_p99": palette.intensity_p99,
        "swatches": swatches,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    Some(0)
}

fn handle_theme_subcommand(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("theme") {
        return None;
    }
    let rest = &args[1..];
    let Some(path) = rest.first().filter(|a| !a.starts_with("--")) else {
        eprintln!(
            "usage: rubix theme PATH [--scale F] [--sdr-white-nits F] [--opacity F] \
             [--backdrop-cap-nits F|none] [--sharp] [--target-lc F]"
        );
        return Some(2);
    };

    let mut scale = 0.15f32;
    let mut params = crate::theme::ThemeParams {
        sdr_white_nits: crate::config::default_sdr_white_nits(),
        ..crate::theme::ThemeParams::default()
    };
    let mut iter = rest[1..].iter();
    while let Some(flag) = iter.next() {
        // `--sharp` is the only boolean flag; every other flag takes a value.
        if flag == "--sharp" {
            params.backdrop_blurred = false;
            continue;
        }
        let Some(raw) = iter.next() else {
            eprintln!("rubix theme: {flag} needs a value");
            return Some(2);
        };
        match flag.as_str() {
            "--scale" => match raw.parse::<f32>() {
                Ok(v) => scale = v,
                Err(_) => {
                    eprintln!("rubix theme: --scale needs a numeric value");
                    return Some(2);
                }
            },
            "--sdr-white-nits" => match raw.parse::<f32>() {
                Ok(v) => params.sdr_white_nits = v,
                Err(_) => {
                    eprintln!("rubix theme: --sdr-white-nits needs a numeric value");
                    return Some(2);
                }
            },
            "--opacity" => match raw.parse::<f32>() {
                Ok(v) => params.opacity = v,
                Err(_) => {
                    eprintln!("rubix theme: --opacity needs a numeric value");
                    return Some(2);
                }
            },
            "--backdrop-cap-nits" => {
                if raw == "none" {
                    params.backdrop_cap_nits = None;
                } else {
                    match raw.parse::<f32>() {
                        Ok(v) => params.backdrop_cap_nits = Some(v),
                        Err(_) => {
                            eprintln!("rubix theme: --backdrop-cap-nits needs a numeric value or 'none'");
                            return Some(2);
                        }
                    }
                }
            }
            "--target-lc" => match raw.parse::<f32>() {
                Ok(v) => params.target_lc = v,
                Err(_) => {
                    eprintln!("rubix theme: --target-lc needs a numeric value");
                    return Some(2);
                }
            },
            other => {
                eprintln!("rubix theme: unknown flag {other}");
                return Some(2);
            }
        }
    }

    let palette = match crate::wallpaper::palette_for_file(
        std::path::Path::new(path),
        scale,
        params.sdr_white_nits,
    ) {
        Ok(palette) => palette,
        Err(e) => {
            eprintln!("rubix theme: {e}");
            return Some(1);
        }
    };

    let Some(theme) = crate::theme::solve(&palette, &params) else {
        eprintln!("rubix theme: could not solve a theme (no accent swatch in palette)");
        return Some(1);
    };

    let colour_json = |c: &crate::theme::ThemeColor| {
        serde_json::json!({
            "hex": crate::palette::preview_hex(c.abs10k, params.sdr_white_nits),
            "abs10k": c.abs10k,
            "lc": c.lc,
        })
    };
    let ansi_names = ["red", "green", "yellow", "blue", "magenta", "cyan"];
    let ansi_json: serde_json::Map<String, serde_json::Value> = ansi_names
        .iter()
        .zip(theme.ansi.iter())
        .map(|(name, c)| (name.to_string(), colour_json(c)))
        .collect();

    let out = serde_json::json!({
        "path": path,
        "scale": scale,
        "sdr_white_nits": params.sdr_white_nits,
        "opacity": params.opacity,
        "backdrop_cap_nits": params.backdrop_cap_nits,
        "backdrop_blurred": params.backdrop_blurred,
        "target_lc": params.target_lc,
        "background": colour_json(&theme.background),
        "surface": colour_json(&theme.surface),
        "foreground": colour_json(&theme.foreground),
        "muted": colour_json(&theme.muted),
        "accent": colour_json(&theme.accent),
        "border": colour_json(&theme.border),
        "glow": colour_json(&theme.glow),
        "ansi": ansi_json,
        "effective_background": theme.effective_background,
        "met_targets": theme.met_targets,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    Some(0)
}

fn handle_screen_subcommand(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("screen") {
        return None;
    }
    let rest = &args[1..];
    let Some(action) = rest.first().map(String::as_str) else {
        eprintln!("usage: rubix screen on|off|toggle|status [OUTPUT]");
        return Some(2);
    };
    let output = rest.get(1).cloned();

    let Some(socket_path) = resolve_rubix_socket() else {
        eprintln!("rubix screen: no rubix*.sock found in $XDG_RUNTIME_DIR -- is the compositor running?");
        return Some(1);
    };
    let mut stream = match std::os::unix::net::UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rubix screen: failed to connect to {}: {e}", socket_path.display());
            return Some(1);
        }
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));

    let code = match action {
        "on" | "off" => {
            let on = action == "on";
            if !send_screen_power(&mut stream, on, output.as_deref()) {
                1
            } else {
                println!("{} {}", if on { "on" } else { "off" }, output.as_deref().unwrap_or("(all outputs)"));
                0
            }
        }
        "toggle" => {
            let Some(status) = fetch_screen_status(&mut stream) else { return Some(1) };
            let on = match &output {
                Some(name) => match status.iter().find(|(n, _)| n == name) {
                    Some((_, currently_on)) => !*currently_on,
                    None => {
                        eprintln!("rubix screen: no such output: {name}");
                        return Some(1);
                    }
                },
                // Toggle-ALL converges rather than flips per-output: if
                // anything is still lit, turn everything off; only once
                // EVERY output is already off does it turn everything back
                // on. A plain per-output XOR has no well-defined "next
                // state" on a mixed multi-monitor setup (some on, some off).
                None => !status.iter().any(|(_, on)| *on),
            };
            if !send_screen_power(&mut stream, on, output.as_deref()) {
                1
            } else {
                println!("{}", if on { "on" } else { "off" });
                0
            }
        }
        "status" => {
            let Some(status) = fetch_screen_status(&mut stream) else { return Some(1) };
            let rows: Vec<_> = match &output {
                Some(name) => status.into_iter().filter(|(n, _)| n == name).collect(),
                None => status,
            };
            if let Some(name) = &output {
                if rows.is_empty() {
                    eprintln!("rubix screen: no such output: {name}");
                    return Some(1);
                }
            }
            for (name, on) in rows {
                println!("{name}\t{}", if on { "on" } else { "off" });
            }
            0
        }
        other => {
            eprintln!("rubix screen: unknown action '{other}' (expected on|off|toggle|status)");
            2
        }
    };
    Some(code)
}

fn handle_idle_subcommand(args: &[String]) -> Option<i32> {
    if args.first().map(String::as_str) != Some("idle") {
        return None;
    }
    if args.get(1).map(String::as_str) != Some("poke") {
        eprintln!("usage: rubix idle poke");
        return Some(2);
    }

    let Some(socket_path) = resolve_rubix_socket() else {
        eprintln!("rubix idle: no rubix*.sock found in $XDG_RUNTIME_DIR -- is the compositor running?");
        return Some(1);
    };
    let mut stream = match std::os::unix::net::UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rubix idle: failed to connect to {}: {e}", socket_path.display());
            return Some(1);
        }
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(3)));

    use std::io::Write;
    if let Err(e) = stream.write_all(b"{\"type\":\"notify_activity\"}\n") {
        eprintln!("rubix idle: write failed: {e}");
        return Some(1);
    }
    match read_ipc_reply(&mut stream) {
        Some(reply) if reply.get("type").and_then(|t| t.as_str()) == Some("error") => {
            let msg = reply.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
            eprintln!("rubix idle: compositor returned an error: {msg}");
            Some(1)
        }
        Some(_) => Some(0),
        None => {
            eprintln!("rubix idle: no reply from compositor (timed out or connection closed)");
            Some(1)
        }
    }
}

/// Locate Rubix's IPC socket. External IPC clients (e.g. `~/Scripts` tools)
/// resolve it the same way, so the CLI agrees with every other IPC client
/// about which socket a running session actually bound: prefer the
/// display-agnostic `rubix.sock`, else the most recently modified
/// `rubix-<n>.sock`.
fn resolve_rubix_socket() -> Option<std::path::PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let plain = std::path::PathBuf::from(&runtime_dir).join("rubix.sock");
    if plain.exists() {
        return Some(plain);
    }
    let mut best: Option<(std::path::PathBuf, std::time::SystemTime)> = None;
    for entry in std::fs::read_dir(&runtime_dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("rubix-") || !name.ends_with(".sock") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        let is_newer = best.as_ref().map(|(_, t)| modified > *t).unwrap_or(true);
        if is_newer {
            best = Some((entry.path(), modified));
        }
    }
    best.map(|(p, _)| p)
}

/// Send `set_screen_power` and confirm the compositor answered `Ok` (not
/// `Error`, and not silence -- a closed connection or a timed-out read both
/// count as failure). `true` on success.
fn send_screen_power(stream: &mut std::os::unix::net::UnixStream, on: bool, output: Option<&str>) -> bool {
    use std::io::Write;
    let request = serde_json::json!({ "type": "set_screen_power", "on": on, "output": output });
    let mut line = request.to_string();
    line.push('\n');
    if let Err(e) = stream.write_all(line.as_bytes()) {
        eprintln!("rubix screen: write failed: {e}");
        return false;
    }
    match read_ipc_reply(stream) {
        Some(reply) if reply.get("type").and_then(|t| t.as_str()) == Some("error") => {
            let msg = reply.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
            eprintln!("rubix screen: compositor returned an error: {msg}");
            false
        }
        Some(_) => true,
        None => {
            eprintln!("rubix screen: no reply from compositor (timed out or connection closed)");
            false
        }
    }
}

/// Send `screen_status` and parse the `outputs` array back into `(name, on)`
/// pairs. `None` on any failure (already logged to stderr).
fn fetch_screen_status(stream: &mut std::os::unix::net::UnixStream) -> Option<Vec<(String, bool)>> {
    use std::io::Write;
    if let Err(e) = stream.write_all(b"{\"type\":\"screen_status\"}\n") {
        eprintln!("rubix screen: write failed: {e}");
        return None;
    }
    let reply = match read_ipc_reply(stream) {
        Some(r) => r,
        None => {
            eprintln!("rubix screen: no reply from compositor (timed out or connection closed)");
            return None;
        }
    };
    if reply.get("type").and_then(|t| t.as_str()) == Some("error") {
        let msg = reply.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error");
        eprintln!("rubix screen: compositor returned an error: {msg}");
        return None;
    }
    let Some(outputs) = reply.get("outputs").and_then(|o| o.as_array()) else {
        eprintln!("rubix screen: unexpected reply from compositor: {reply}");
        return None;
    };
    Some(
        outputs
            .iter()
            .filter_map(|o| {
                let name = o.get("name")?.as_str()?.to_string();
                let on = o.get("on")?.as_bool()?;
                Some((name, on))
            })
            .collect(),
    )
}

/// Read one newline-delimited JSON reply line off the socket.
fn read_ipc_reply(stream: &mut std::os::unix::net::UnixStream) -> Option<serde_json::Value> {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    if line.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&line).ok()
}

/// Logs every panic (message, location, backtrace) through tracing so it lands in `rubix.log`,
/// then runs the previous hook, which keeps its stderr output.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(
            "panic on thread '{}': {info}\n{backtrace}",
            thread.name().unwrap_or("<unnamed>")
        );
        previous(info);
    }));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // MUST be the very first thing in `main`, before tracing init / event
    // loop / backend bring-up -- see the module doc above
    // `handle_screen_subcommand`. `-c`/`--command` (below, after full
    // bring-up) is untouched by this.
    since_start();
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = handle_screen_subcommand(&cli_args) {
        std::process::exit(code);
    }
    if let Some(code) = handle_idle_subcommand(&cli_args) {
        std::process::exit(code);
    }
    if let Some(code) = handle_palette_subcommand(&cli_args) {
        std::process::exit(code);
    }
    if let Some(code) = handle_theme_subcommand(&cli_args) {
        std::process::exit(code);
    }
    let launch = match parse_launch(&cli_args) {
        Some(Launch::Help) => {
            println!("{USAGE}");
            return Ok(());
        }
        Some(launch) => launch,
        None => {
            eprintln!("rubix: unrecognized arguments {cli_args:?}\n{USAGE}");
            std::process::exit(2);
        }
    };
    if matches!(launch, Launch::Greeter(_)) {
        GREETER_MODE.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    use tracing_subscriber::fmt::writer::MakeWriterExt;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    // Always tee to a file (survives the TTY), plus stderr for nested dev runs.
    match open_log_file() {
        Some(file) => {
            let writer = std::sync::Mutex::new(file).and(std::io::stderr);
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(writer)
                .init();
        }
        None => {
            tracing_subscriber::fmt().with_env_filter(filter).init();
        }
    }

    install_panic_hook();

    let mut event_loop: EventLoop<RubixState> = EventLoop::try_new()?;

    let display: Display<RubixState> = Display::new()?;
    let config = crate::config::Config::load();
    let start_locked = matches!(launch, Launch::StartLocked);
    if start_locked && config.lock.command.trim().is_empty() {
        tracing::error!("--start-locked needs [lock] command; refusing to boot an unlocked session");
        eprintln!("rubix: --start-locked needs [lock] command in the config");
        mark_clean_exit();
        std::process::exit(1);
    }
    let mut data = RubixState::new(&mut event_loop, display, config);
    // Before any backend exists, so no frame precedes the lock.
    if start_locked {
        data.start_locked();
    }

    // Problems noticed while parsing the config above. Deliberately deferred
    // rather than reported inline: at this point neither sink can receive
    // anything. The notification daemon is usually itself in the `startup` list
    // (fired once the socket is published, below), and no IPC client has had a
    // chance to connect, let alone subscribe. Reporting now would mean the one
    // diagnostic a user most needs -- "your config did not parse" -- is the one
    // guaranteed to be dropped. A few seconds is enough for both sinks to exist.
    let mut startup_problems = crate::config::take_config_diagnostics();
    // Set before the first `resolve` below so a config that starts with
    // `[theme] enable = true` gets its palette extracted on the very first
    // decode, instead of only from the next wallpaper change.
    data.wallpaper.set_theme_params(data.theme_params());
    // Slideshow plumbing: a channel for images decoded on worker threads, and
    // the timer that asks for the next swap. Both are inert when the wallpaper
    // is a single file.
    {
        use smithay::reexports::calloop::channel;
        let (tx, rx) = channel::channel();
        if event_loop
            .handle()
            .insert_source(rx, |event, _, data: &mut RubixState| {
                if let channel::Event::Msg(message) = event {
                    if let Some(problem) = data.wallpaper.receive_prefetch(message) {
                        data.report_config_diagnostics(vec![problem]);
                    }
                    data.nudge_paced_all();
                }
            })
            .is_ok()
        {
            data.wallpaper.set_decode_channel(tx);
        } else {
            // Without the channel the slideshow still runs; each swap just
            // decodes inline and hitches for a frame or two.
            tracing::warn!("wallpaper decode channel failed; slideshow will decode inline");
        }
    }
    // Decoded on a worker so it overlaps backend bring-up instead of delaying
    // it; outputs show the background colour until it lands. Path problems
    // join the config problems above and ride the same deferred report.
    data.wallpaper.set_cap_blur(data.config.bar.wants_blur());
    startup_problems.extend(data.wallpaper.resolve_in_background(
        &data.config.wallpaper,
        &data.config.outputs,
        &data.config.decoration,
    ));
    {
        use smithay::reexports::calloop::channel;
        let (tx, rx) = channel::channel::<()>();
        let inserted = event_loop.handle().insert_source(rx, |event, _, data: &mut RubixState| {
            if let channel::Event::Msg(()) = event {
                data.nudge_render();
            }
        });
        if inserted.is_ok() {
            crate::bar_audio::install_wake(tx);
        }
    }
    data.rearm_wallpaper_timer();
    if !startup_problems.is_empty() {
        let mut pending = Some(startup_problems);
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_secs(5),
        );
        let _ = event_loop
            .handle()
            .insert_source(timer, move |_, _, data: &mut RubixState| {
                if let Some(problems) = pending.take() {
                    data.report_config_diagnostics(problems);
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            });
    }

    match detect_backend() {
        Backend::Winit => {
            tracing::info!("starting winit (nested) backend");
            crate::winit::init_winit(&mut event_loop, &mut data)?;
            data.analog_init(None);
        }
        Backend::Udev => {
            tracing::info!("starting udev (TTY/DRM) backend");
            crate::udev::init_udev(&mut event_loop, &mut data)?;
        }
    }
    tracing::info!(
        "startup: backend up, socket {} published at {:.3}s",
        data.socket_name.to_string_lossy(),
        since_start()
    );

    // Session-only subsystems. The greeter gets none of them: no X11, no
    // session environment pushes or autostart (startup is also emptied in
    // `Config::resolve`, with idle blanking and the theme hook), no portal
    // and no device-control addons. Its tray module is refused in
    // `bar_modules::build_module`.
    let greeter = match &launch {
        Launch::Greeter(command) => Some(command),
        _ => None,
    };
    if let Some(command) = greeter {
        spawn_greeter(&event_loop, command)?;
    } else {
        let reserved_display = init_xwayland(&event_loop.handle(), &data.display_handle);
        if let Some(n) = reserved_display {
            push_display_env(n);
        }
        // Before the first dispatch, which renders the first frame and can
        // block for seconds on a cold GL shader cache.
        if let Some(boot) = &mut data.session_lock.boot {
            // Held until the first unlock: startup commands launch the
            // user's session services, which belong behind the login.
            boot.deferred_startup = Some(reserved_display);
        } else {
            run_startup_commands(&data, reserved_display);
        }
        if start_locked {
            data.boot_locker_spawn();
        }
    }

    init_config_watch(&event_loop);

    crate::screencopy::init(&data.display_handle);

    crate::foreign_toplevel::init(&data.display_handle);

    let ipc_clients = crate::ipc::init_ipc(&event_loop, data.xdisplay);

    if greeter.is_none() {
        crate::portal::init_portal(&event_loop);
        crate::device_control::init(&event_loop);
    }

    // Optional startup command for nested dev (`rubix -c <cmd>`). No default
    // spawn: launchers (rofi via Super+space) and the config `startup` hook
    // cover normal session bring-up, so an empty desktop is the right default.
    if let Launch::Session(Some(command)) = &launch {
        let mut cmd = std::process::Command::new(command);
        cmd.envs(data.theme_env.iter().cloned());
        spawn_reaped(cmd);
    }

    // After every dispatch cycle: refresh the space (enter/leave bookkeeping),
    // clean up dead popups, and -- critically -- flush queued events out to
    // clients. Without the flush, a client's opening registry roundtrip never
    // completes, so it blocks before ever creating a window (the winit backend
    // got away with flushing only in its Redraw handler; the udev render loop
    // doesn't, so this backend-neutral flush is what lets clients start at all).
    watchdog::set_secs(data.config.diagnostics.watchdog_secs);
    watchdog::start();
    // A bounded timeout wakes an idle loop so the watchdog heartbeat keeps beating.
    event_loop.run(Some(std::time::Duration::from_secs(1)), &mut data, move |data| {
        watchdog::pet();
        data.ipc_events_wanted = ipc_clients.as_ref().is_some_and(crate::ipc::events_wanted);
        if let Some(clients) = &ipc_clients {
            let (devices, depth) = crate::ipc::input_watch(clients);
            data.input_ipc.set_watch(devices, depth);
        }
        data.capture_expire();
        data.space.refresh();
        data.popups.cleanup();
        let _ = data.display_handle.flush_clients();
        // Before the snapshot below, so a layer change it causes is in it.
        if data.layers_dirty || data.ipc_dirty {
            // Focus, layout and window-set changes restyle borders and move windows
            // without any client committing.
            data.nudge_paced_all();
            data.layers_dirty = false;
            data.layers_sync(false);
        }
        if std::mem::take(&mut data.ipc_dirty) {
            if let Some(clients) = &ipc_clients {
                crate::ipc::broadcast_snapshot(data, clients);
            }
            // Same signal, second audience: the status bar over IPC, window
            // lists (rofi, taskbars) over wlr-foreign-toplevel.
            crate::foreign_toplevel::refresh(data);
            // The flush above already ran this iteration, so the events these
            // two just queued would otherwise sit in their buffers until the
            // next loop wake-up -- an idle compositor may not have one for a
            // while, which shows up as a status bar or window list lagging the
            // cube by a keystroke. (Announcing toplevels to a newly bound
            // manager is NOT handled here; that has to happen synchronously in
            // the bind handler -- see foreign_toplevel::bind.)
            let _ = data.display_handle.flush_clients();
        }
        // Separate from the snapshot push above: config problems are discrete
        // events tied to one edit, not cube state, so they are neither coalesced
        // nor gated on `ipc_dirty`.
        if !data.pending_config_errors.is_empty() {
            let problems = std::mem::take(&mut data.pending_config_errors);
            if let Some(clients) = &ipc_clients {
                crate::ipc::broadcast_config_errors(clients, &problems);
            }
        }
        // Drains `WallpaperManager`'s dirty flag, so this fires exactly once
        // per solved theme -- on startup, on a config reload, on `set_wallpaper`
        // over IPC, and on every slideshow advance -- never on every frame.
        if let Some((path, theme)) = data.wallpaper.take_theme_update() {
            data.apply_theme_update(&path, &theme, ipc_clients.as_ref());
            data.nudge_paced_all();
        }
        // State events for addons: drained every cycle, one line each, in order.
        if !data.pending_ipc_events.is_empty() {
            let events = std::mem::take(&mut data.pending_ipc_events);
            if let Some(clients) = &ipc_clients {
                crate::ipc::broadcast_events(clients, events);
            }
        }
        if !data.input_ipc.results.is_empty() {
            let results = std::mem::take(&mut data.input_ipc.results);
            if let Some(clients) = &ipc_clients {
                crate::ipc::send_capture_results(clients, results);
            }
        }
        if let Some(clients) = &ipc_clients {
            let events = std::mem::take(&mut data.input_ipc.events);
            crate::ipc::broadcast_input(clients, events);
        }
        // Chord echo: drained every cycle like the other discrete IPC events
        // above, not coalesced -- a listen-mode editor needs one message per
        // physical chord, not a collapsed summary of a burst.
        if !data.pending_chords.is_empty() {
            let chords = std::mem::take(&mut data.pending_chords);
            if let Some(clients) = &ipc_clients {
                for (chord, action) in &chords {
                    crate::ipc::broadcast_chord(clients, chord, action.as_ref());
                }
            }
        }
    })?;

    tracing::info!("event loop stopped at {:.3}s; exiting", since_start());
    mark_clean_exit();
    Ok(())
}

#[cfg(test)]
mod launch_tests {
    use super::{parse_launch, Launch};

    fn parse(args: &[&str]) -> Option<Launch> {
        parse_launch(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn known_forms_parse_and_unknown_ones_do_not() {
        assert_eq!(parse(&[]), Some(Launch::Session(None)));
        assert_eq!(parse(&["-c", "kitty"]), Some(Launch::Session(Some("kitty".into()))));
        assert_eq!(
            parse(&["--greeter", "--", "regreet", "--x"]),
            Some(Launch::Greeter(vec!["regreet".into(), "--x".into()]))
        );
        assert_eq!(parse(&["--greeter", "regreet"]), Some(Launch::Greeter(vec!["regreet".into()])));
        assert_eq!(parse(&["--greeter", "--"]), None);
        assert_eq!(parse(&["--greeter"]), None);
        assert_eq!(parse(&["--start-locked"]), Some(Launch::StartLocked));
        assert_eq!(parse(&["--start-locked", "-c", "x"]), None);
        assert_eq!(parse(&["-c"]), None);
        assert_eq!(parse(&["outputs"]), None);
        assert_eq!(parse(&["--bogus"]), None);
    }
}

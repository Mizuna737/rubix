use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

use smithay::reexports::wayland_server::Resource as _;
use smithay::{
    desktop::{layer_map_for_output, LayerSurface, PopupManager, Space, Window, WindowSurface, WindowSurfaceType},
    input::{
        pointer::CursorImageStatus,
        Seat, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_protocols_wlr::output_power_management::v1::server::zwlr_output_power_v1::ZwlrOutputPowerV1,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{Logical, Point, Rectangle},
    wayland::{
        color::management::ColorManagementState,
        presentation::PresentationState,
        compositor::{CompositorClientState, CompositorState},
        dmabuf::{DmabufGlobal, DmabufState},
        output::OutputManagerState,
        pointer_constraints::{PointerConstraintsState, with_pointer_constraint},
        seat::WaylandFocus,
        relative_pointer::RelativePointerManagerState,
        selection::{data_device::DataDeviceState, wlr_data_control::DataControlState},
        shell::kde::decoration::KdeDecorationState,
        shell::wlr_layer::{Layer as WlrLayer, WlrLayerShellState},
        shell::xdg::decoration::XdgDecorationState,
        shell::xdg::XdgShellState,
        shm::ShmState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{xwm::WmWindowType, X11Surface, X11Wm},
};

use crate::{
    config::Config,
    input::NavAction,
    model::{
        geometry::Rect,
        grid::Workspace,
        tiling::SplitDirection,
    },
};

/// Where a fullscreen window lives: the output it owns and when it last became
/// (or was focused as) the fullscreen window there.
#[derive(Clone, Debug)]
pub(crate) struct FullscreenPlacement {
    pub(crate) output: String,
    pub(crate) stamp: u64,
}

// Stashed in an Output's user-data map at bind time (`bind_output_monitor`) so
// any code holding an `Output` can recover which model `Monitor` it drives,
// without a name-based lookup back through config.
#[derive(Clone, Copy)]
pub(crate) struct MonitorId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pos {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TweenKind { Enter, Leave, Move }

// The exiting "ghost" trajectory for a wrapping rotate Move: a second copy of
// the same surface, drawn only for the duration of the tween, sliding off the
// near edge while the Space-mapped copy slides in from the far edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GhostTrack {
    from: Pos,
    to: Pos,
}

// The scale channel of a tween, used only by Reveal. `None` means "draw at
// native size", which is every tween the slide transitions produce -- keeping
// it optional is what lets Scroll/Rotate stay on the cheap Space-mapped path
// while Reveal alone takes the render-time rescale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScaleTrack {
    from: f32,
    to: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PulseEdge {
    Left,
    Right,
    Top,
    Bottom,
    All,
}

impl PulseEdge {
    pub(crate) const VALID: &'static str = "left, right, top, bottom, all";

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// A short-lived screen-edge glow. Expiry depends only on elapsed time, so a
/// pulse can never keep frames flowing past `MAX_DURATION`.
#[derive(Clone, Debug)]
pub(crate) struct FeedbackPulse {
    pub output: String,
    pub edge: PulseEdge,
    pub intensity: f32,
    pub start: Instant,
    pub duration: std::time::Duration,
}

impl FeedbackPulse {
    pub(crate) const MAX_DURATION: std::time::Duration = std::time::Duration::from_millis(1000);

    pub(crate) fn new(
        output: String,
        edge: PulseEdge,
        intensity: f32,
        duration: std::time::Duration,
        start: Instant,
    ) -> Self {
        // NaN fails every comparison, so map it to 0 explicitly.
        let intensity = if intensity.is_nan() { 0.0 } else { intensity.clamp(0.0, 1.0) };
        Self { output, edge, intensity, start, duration: duration.min(Self::MAX_DURATION) }
    }

    pub(crate) fn is_active(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) < self.duration
    }

    /// Eased intensity: blooms to full at once and fades with a cubic ease-out.
    pub(crate) fn current_intensity(&self, now: Instant) -> f32 {
        if !self.is_active(now) {
            return 0.0;
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32();
        self.intensity * (1.0 - RubixState::ease(t))
    }
}

/// One indicator-line tween: the shared `Tween` plus the line's size, which a
/// position-only tween does not carry.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineTween {
    tween: Tween,
    size: (u32, u32),
}

/// A column line to draw this frame, produced by `step_animations`. `ghost` is
/// the wrapped copy leaving the near edge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LineDraw {
    pub monitor: u32,
    pub key: crate::indicators::IndicatorKey,
    pub pos: Pos,
    pub size: (u32, u32),
    pub ghost: bool,
}

/// One stack switch in flight, with where its windows sit.
#[derive(Clone, Debug)]
pub(crate) struct StackAnimEntry {
    pub(crate) anim: crate::stack_anim::StackAnim,
    pub(crate) rect: Rect,
}

/// A window drawn mid stack switch this frame, built by `step_animations`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FlipDraw {
    pub(crate) id: u32,
    pub(crate) rect: Rect,
    pub(crate) theta: f32,
    /// Hinge position as a fraction of half the window width from its centre.
    pub(crate) pivot: f32,
    pub(crate) perspective: f32,
    pub(crate) dim: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tween {
    kind: TweenKind,
    from: Pos,
    to: Pos,
    start: Instant,
    ghost: Option<GhostTrack>,
    scale: Option<ScaleTrack>,
}

// The kind of spatial-nav transition that just happened. Carries the slide
// axis/sign, which cannot be recovered from a set diff.
/// Whether a focus change may warp the pointer under mouse-follows-focus.
/// Pointer-driven focus changes pass `Stay`: the pointer is already where the
/// user put it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerWarp {
    Follow,
    Stay,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Transition {
    Scroll { down: bool },
    // `right`: content moves right (rotate_columns with positive motion).
    // The direction is carried because geometry alone cannot say which way a
    // 2-column swap went: both windows move exactly width/2.
    Rotate { right: bool },
    // A reveal swap: the group traded into the active slot grows from nothing
    // while the displaced group shrinks away, both in place. Nothing slides,
    // because the two groups are not adjacent -- the displaced one is going to
    // a column that is off-screen by definition, so there is no edge to travel
    // toward that would read as motion rather than a glitch.
    Reveal,
}

/// The maximize state: a temporary stack of one window's group, filling the
/// monitor's work area.
///
/// Compositor-only state: unlike fullscreen this involves no client protocol
/// negotiation, no connector or scanout involvement. Every window in the group
/// keeps its grid slot -- only the rect `apply_layout` hands them changes -- and
/// it releases itself when focus leaves the group (see
/// [`crate::stack::maximize_survives`]).
///
/// `was_stacked` records whether the group was already a persistent stack
/// before maximizing, so releasing removes only the temporary part: a group
/// that was stacked returns to its normal stack, one that was not to its tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaximizeState {
    None,
    Active { window: u32, was_stacked: bool },
}

impl MaximizeState {
    /// The window this applies to, if any. The common question -- every caller
    /// outside `apply_layout` cares *whether* a window is blown up.
    pub(crate) fn window(self) -> Option<u32> {
        match self {
            MaximizeState::None => None,
            MaximizeState::Active { window, .. } => Some(window),
        }
    }
}

// The client's DnD icon surface, tracked while a drag is in progress.
// `offset` accumulates the surface's buffer deltas as the client re-attaches
// (handlers/compositor.rs `commit`) so the icon stays put under the cursor
// instead of drifting -- same trick the cursor hotspot uses for the same
// reason.
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
}

/// Which subsystem last stamped `RubixState::last_activity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivitySource {
    Input,
    Ipc,
}

pub struct RubixState {
    pub start_time: std::time::Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,

    pub space: Space<Window>,
    pub loop_signal: LoopSignal,

    // Backend-neutral VT-switch request. The keyboard filter sets this when it
    // sees an XF86Switch_VT chord; the udev input source consumes it and calls
    // `session.change_vt` (the session lives in the backend, not here). winit
    // never reads it. `Option` so a single chord fires exactly one switch.
    pub pending_vt: Option<i32>,

    // Chords resolved (and modifier-gated -- see input.rs::process_input_event)
    // since the last drain, for main.rs's run-loop callback to hand off to
    // `ipc::broadcast_chord`. Same hand-off shape as `pending_vt`: the input
    // filter doesn't hold the IPC `ClientRegistry`, so it stashes here instead
    // of threading the registry into the input path. A `Vec` (not `Option`,
    // unlike `pending_vt`) because more than one gated chord can land between
    // two dispatch-cycle wake-ups.
    pub pending_chords: Vec<(String, Option<NavAction>)>,

    // User configuration (keybinds + layout), resolved at startup.
    pub config: Config,

    // Live SDR-white-nits value the HDR encode pass reads each frame
    // (render_surface_hdr, threaded through render_surface). Seeded from
    // `config.sdr_white_nits` in `new` and re-seeded in `reload_config`, but
    // also adjustable independently at runtime via the IncreaseSdrWhite /
    // DecreaseSdrWhite keybinds (input.rs dispatch_nav) without touching the
    // config struct. Always in [80, 300].
    pub sdr_white_nits: f32,

    // Rubix model + translation registry.
    // `workspace` is the pure tiling model, one Monitor per bound output;
    // `windows` maps its synthetic u32 ids to live Smithay handles; `next_id`
    // mints those ids (starts at 1 -- 0 is TilingNode::remove_window's
    // transient placeholder, never real).
    pub workspace: Workspace,
    pub windows: HashMap<u32, Window>,
    /// Windows that held keyboard focus, most recent last.
    pub focus_history: crate::model::focus_history::FocusHistory,
    pub next_id: u32,

    // Wayland toplevels that have been created (initial configure sent) but
    // never committed a buffer yet -- e.g. a headless clipboard reader that
    // creates a toplevel just to read the selection and exits before mapping.
    // Kept OUT of `windows` so the model/focus/IPC never see them; promoted to
    // `windows` on first buffer commit (see xdg_shell::handle_commit).
    pub(crate) unmapped: HashMap<u32, Window>,
    /// Reverse index: wl_surface -> id for every entry of `windows` and `unmapped`.
    /// Kept in sync by `track_window_surface` / `forget_window_surface`; an X11
    /// window joins it when XWayland associates its surface.
    surface_ids: HashMap<smithay::reexports::wayland_server::backend::ObjectId, u32>,

    // Set by any mutation that changes cube state (nav dispatch, window
    // map/unmap). The run-loop callback in main.rs checks-and-clears this once
    // per dispatch cycle to coalesce a burst of mutations into a single IPC
    // subscriber push (see ipc.rs).
    pub ipc_dirty: bool,

    // Config problems waiting to go out to IPC subscribers. Drained by the
    // run-loop callback in main.rs alongside the snapshot broadcast, because the
    // client registry lives there rather than on the state. Only ever populated
    // when the resolved sink includes Ipc.
    pub pending_config_errors: Vec<String>,
    /// Decoded wallpapers and their per-output assignment. Populated from
    /// config at startup and on reload, and mutable at runtime over IPC.
    /// See src/wallpaper.rs.
    pub wallpaper: crate::wallpaper::WallpaperManager,

    /// Env vars set on every process spawned from here on, carrying the
    /// latest solved theme (`RUBIX_THEME`/`RUBIX_BACKGROUND`/
    /// `RUBIX_FOREGROUND`/`RUBIX_ACCENT`). Empty when `[theme] enable` is
    /// false. Only affects processes started AFTER a theme change -- an
    /// already-running app needs the file or the IPC event instead, since its
    /// environment cannot be rewritten from outside it. See
    /// `apply_theme_update` and the `NavAction::Spawn`/startup spawn sites.
    pub theme_env: Vec<(String, String)>,

    /// The most recently solved theme, kept whole. `theme_env` and
    /// `theme_border_colors` are derivatives of this and are computed once
    /// at solve time; this is the source they came from, for consumers that
    /// need a role we did not pre-derive -- compositor-drawn chrome asking
    /// for `foreground` or `surface` in abs10k. `None` until the first
    /// wallpaper is themed, and whenever `[theme] enable` is false.
    pub(crate) theme: Option<crate::theme::Theme>,

    /// Border colours from the last solved theme, as `(focused, unfocused)`.
    /// `None` when theming is off, `[theme] apply_to_borders` is false, or no
    /// wallpaper has been themed yet -- in all of which cases the configured
    /// `active_color` / `inactive_color` stand.
    ///
    /// Two roles rather than one shade of a single colour: the focused border
    /// uses `glow`, which is picked to contrast with the wallpaper, while the
    /// unfocused one uses `border`, which is on-hue and muted so it recedes.
    /// Focus stays legible through that chroma gap and the glow margin, so
    /// theming the unfocused ring costs nothing.
    ///
    /// Stored as display sRGB because that is what `WindowStyle::color` is; the
    /// HDR luminance scaling happens later in `decoration::resolved_color`.
    pub(crate) theme_border_colors:
        Option<(smithay::backend::renderer::Color32F, smithay::backend::renderer::Color32F)>,

    /// Rasterizer for compositor-drawn text. `RefCell` because the render
    /// path composes from `&RubixState` while the rasterizer must mutate its
    /// own cache -- the alternative is widening every compose signature to
    /// `&mut` for one cache insert. Single-threaded: the compositor's event
    /// loop is the only borrower, and the only borrow site is the bar.
    pub(crate) text: std::cell::RefCell<crate::text::TextRenderer>,

    /// Persistent per-output line buffers for the offscreen indicators. Reused
    /// by index so element ids stay stable and damage tracking only sees real
    /// changes. `RefCell` for the same reason as `text`: compose takes `&self`.
    pub(crate) indicator_buffers: std::cell::RefCell<
        HashMap<
            String,
            HashMap<(crate::indicators::IndicatorKey, bool), smithay::backend::renderer::element::solid::SolidColorBuffer>,
        >,
    >,
    /// Top/Bottom indicator lines as last laid out, per monitor id, keyed by
    /// `IndicatorKey::line_code`. The "current" side when a Rotate plans line tweens.
    line_laid: HashMap<u32, HashMap<u32, Rect>>,
    /// In-flight line tweens keyed by (monitor id, line code). Separate from
    /// window `animations`: line codes are not window ids.
    line_tweens: HashMap<(u32, u32), LineTween>,
    /// Lines to draw this frame while `line_tweens` is non-empty; rebuilt by
    /// `step_animations`.
    pub(crate) line_draw: Vec<LineDraw>,

    /// Built-in bar modules and their animated draw lists, stepped alongside
    /// the line tweens.
    pub(crate) bar_runtime: crate::bar_runtime::BarRuntime,
    /// The shared custom-command processes behind `custom.<name>` bar modules.
    pub(crate) bar_custom: crate::bar_custom::CustomHost,

    // wlr-foreign-toplevel-management: bound managers plus what each window's
    // handles were last told, so `foreign_toplevel::refresh` can send deltas.
    pub(crate) foreign_toplevel: crate::foreign_toplevel::ForeignToplevelState,

    // Last tiling area we laid out into. When a layer surface (bar) changes its
    // exclusive zone, the reserved area shifts; comparing against this lets the
    // layer-commit path reflow existing windows exactly once per change instead
    // of every frame the bar repaints.
    pub reserved_bounds: Option<Rect>,

    animations: HashMap<u32, Tween>,
    pub(crate) feedback_pulse: Option<FeedbackPulse>,
    pub(crate) pending_transition: Option<Transition>,
    // The transition the last animated layout ran, handed once to the bar so the
    // minimap and edge glows move the way the windows did.
    bar_transition: Option<Transition>,
    /// Vertical scroll accumulated over the bar, in 15-unit steps.
    pub(crate) bar_scroll: f64,
    // The exiting-ghost render positions for the in-flight frame, rebuilt fresh
    // by `step_animations` each call. Consumed by the backends right after, to
    // inject a second draw of the wrapping surface. Not Space state.
    pub(crate) active_ghosts: Vec<(u32, Pos)>,
    // Windows mid-Reveal: (id, top-left position, current scale). Rendered
    // outside the Space, wrapped in RescaleRenderElement -- the Space renders
    // in one region-wide call that cannot scale individual elements, so a
    // scaling window has to be unmapped and drawn by hand, the same way
    // rotation ghosts are.
    pub(crate) active_scales: Vec<(u32, Pos, f32)>,
    // Stack switches in flight (at most one per stack) and the windows they
    // draw this frame. The incoming top stays mapped in the Space so it keeps
    // taking input; the renderer skips it there and draws it from `active_flips`.
    pub(crate) stack_anims: Vec<StackAnimEntry>,
    pub(crate) active_flips: Vec<FlipDraw>,
    // Bumped every frame a switch is drawn, so the damage tracker sees the
    // turning windows as changed.
    pub(crate) flip_serial: usize,

    // Windows currently in fullscreen state (bypass normal tiling).
    pub(crate) fullscreen_windows: HashSet<u32>,
    // Which output each fullscreen window owns, plus a recency stamp used to
    // pick the winner when several share one. Keyed like `fullscreen_windows`
    // and kept in lockstep with it; the output is an `Output::name`, so a
    // hotplugged-away head degrades to `select_fullscreen_output`'s fallbacks
    // instead of dangling.
    pub(crate) fullscreen_outputs: HashMap<u32, FullscreenPlacement>,
    pub(crate) fullscreen_stamp: u64,
    // Latest geometry an X11 client asked for in a ConfigureRequest, keyed by
    // the X11 window id (the request can predate the window's entry in
    // `windows`). Wine/Proton parks a game on its target monitor this way
    // around setting _NET_WM_STATE_FULLSCREEN.
    pub(crate) x11_requested_geometry: HashMap<u32, Rectangle<i32, Logical>>,

    // Windows with an effects lock: forced to full opacity with no backdrop
    // blur/refraction regardless of decoration rules, and matchable by border
    // rules for a distinct locked-state border. Per window, not per client --
    // toggled by NavAction::ToggleEffectsLock, cleared on destroy, never
    // persisted (this set starts empty every run).
    pub(crate) effects_locked_windows: HashSet<u32>,

    // Clocks for border fades, sweeps and settling, plus which windows the
    // ScreenCast portal is capturing. See `border_fx`.
    pub(crate) border_fx: crate::border_fx::BorderFx,
    // The portal's live-session registry, shared with its zbus thread; set when
    // the first stream starts. Read by `refresh_sharing`.
    pub(crate) screencast_captures: Option<crate::portal::screencast::ActiveCaptures>,

    // X11 windows last reported to their client as iconified. Only what the
    // client was told -- `sync_x11_iconic` diffs against it so an unchanged
    // layout pass sends no property writes.
    pub(crate) iconified: HashSet<u32>,

    // An X11 window that was focused at map time before its `wl_surface` had
    // been associated, so the focus never resolved. `surface_associated`
    // consumes this to complete the handover once the surface exists.
    pub(crate) pending_x11_focus: Option<u32>,

    // How far the focused window is currently blown up, if at all. See
    // [`MaximizeState`].
    pub(crate) maximized: MaximizeState,
    /// Persistent stacked groups, each remembered as the set of windows it held
    /// (a group has no id of its own); kept in step with the real groups by
    /// `apply_layout` via [`crate::stack::reconcile_stack_sets`]. A maximize adds
    /// its group here for as long as it lasts.
    pub(crate) stacked: Vec<HashSet<u32>>,
    /// The stacked groups the last layout pass produced, for the indicator and
    /// the stack walk.
    pub(crate) stack_views: Vec<crate::stack::StackView>,
    /// Mark buffers for the stack indicator, keyed by (output, mark index) so a
    /// mark keeps its element identity between frames.
    pub(crate) stack_buffers: std::cell::RefCell<HashMap<(String, usize), smithay::backend::renderer::element::solid::SolidColorBuffer>>,

    // Track the last configured geometry and fullscreen state for each window
    // to avoid redundant configure resends when layout is recomputed but geometry
    // hasn't changed (prevents flicker during exclusive fullscreen scanout).
    last_configured: HashMap<u32, (Rect, bool)>,

    // Smithay State
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    // Server-side decoration negotiation (see handlers/decoration.rs). Both
    // protocols are advertised because toolkits are split between them; both
    // answer `ServerSide` unconditionally. `xdg_decoration_state` is never
    // read after construction -- the global lives as long as the state does,
    // and the handler works off the toplevel, not the state -- but dropping it
    // would destroy the global.
    #[allow(dead_code)]
    pub xdg_decoration_state: XdgDecorationState,
    pub kde_decoration_state: KdeDecorationState,
    /// KDE decoration objects already told the (constant) mode; see handlers/decoration.rs.
    pub kde_decorations_announced: Vec<smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::OrgKdeKwinServerDecoration>,
    pub layer_shell_state: WlrLayerShellState,
    pub xwayland_shell_state: XWaylandShellState,
    // None until XWaylandEvent::Ready fires and X11Wm::start_wm succeeds.
    pub xwm: Option<X11Wm>,
    // Display number (e.g. `1` for `:1`), stored for logging/env once XWayland is ready.
    pub xdisplay: Option<u32>,
    // Crash-loop guard for XWayland respawn: an immediate, repeated exit (bad
    // config, missing binary) must not spin the event loop respawning it
    // forever. Reset to 0 on the next successful `Ready`.
    pub(crate) xwayland_respawn_attempts: u32,
    pub(crate) xwayland_last_exit: Option<std::time::Instant>,
    pub shm_state: ShmState,
    pub viewporter_state: ViewporterState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<RubixState>,
    pub data_device_state: DataDeviceState,
    pub data_control_state: DataControlState,
    pub popups: PopupManager,
    pub dmabuf_state: DmabufState,
    // Created lazily once the udev backend knows the primary GPU's render
    // formats (in `device_added`); stays None on winit.
    pub dmabuf_global: Option<DmabufGlobal>,
    // Handle back into the udev backend's renderer, so `DmabufHandler::dmabuf_imported`
    // (which fires on `RubixState`) can reach `GpuManager::single_renderer` to
    // validate an imported dmabuf. None on winit.
    pub(crate) udev_handle: Option<std::rc::Rc<std::cell::RefCell<crate::udev::UdevData>>>,
    // EGL context loss recovery (see `udev::render`'s `ContextLost` arm and
    // `udev::recover_from_context_loss`). `render` holds `udev.borrow_mut()`
    // across its whole body, so it cannot call the device teardown/rebuild
    // functions itself -- it only records what needs recovering here, and a
    // calloop timer (armed once the borrow has dropped) does the actual work.
    /// The device pending a context-loss recovery, if any: its node, the
    /// devnode path to rebuild it from, and the `BackendData::generation` it
    /// was recorded against. The path is carried here (not re-read from
    /// `BackendData`) because a failed recovery attempt already ran
    /// `device_removed`, which drops the `BackendData` entry -- the next
    /// retry has nowhere else to find it. The generation is what lets
    /// `recover_from_context_loss` recognize a hotplug that already tore
    /// this node down and rebuilt it while recovery was pending, and treat
    /// that as a no-op instead of tearing the fresh backend down again. Set
    /// by `render`, cleared once `recover_from_context_loss` either succeeds
    /// or finds the case above.
    pub(crate) pending_gpu_recovery: Option<(smithay::backend::drm::DrmNode, std::path::PathBuf, u64)>,
    /// Consecutive failed recovery attempts for the pending node, driving the
    /// backoff delay before the next retry. Reset to 0 on the first
    /// successful frame after a recovery. There is no attempt cap -- see
    /// `recover_from_context_loss`'s doc comment for why.
    pub(crate) gpu_recovery_failures: u32,

    // Pointer constraints: allows clients to lock or confine the pointer.
    // Used by games for mouselook/aim functionality.
    pub pointer_constraints_state: PointerConstraintsState,
    // Relative pointer: allows clients to receive raw pointer deltas when locked.
    pub relative_pointer_manager_state: RelativePointerManagerState,

    pub seat: Seat<Self>,

    // Single source of truth for the software cursor's logical position, kept
    // in sync by BOTH input paths (relative + absolute) in `input.rs`. The
    // cursor render element (src/cursor.rs) reads this each frame.
    pub pointer_location: Point<f64, Logical>,
    // Where `bind_output_monitor` last centred the pointer; equal to
    // `pointer_location` only while nothing has moved it since.
    pointer_seeded_at: Option<Point<f64, Logical>>,
    // The client-requested cursor image (named/surface/hidden), set by the
    // `SeatHandler::cursor_image` callback in handlers/mod.rs.
    pub cursor_status: CursorImageStatus,
    // The drag icon surface for an in-progress DnD session, set by
    // `WaylandDndGrabHandler::dnd_requested` (handlers/mod.rs) and cleared on
    // `dropped`/`cancelled` (handlers/xwayland.rs). `None` outside a drag --
    // the overwhelmingly common case, so the render path must stay
    // allocation-free when this is `None`.
    pub dnd_icon: Option<DndIcon>,
    // Surface-local position a pointer-locking client says it is drawing its own
    // cursor at. Recorded while the lock is active so the real pointer can be
    // warped there when the lock ends (handlers/pointer_constraints.rs).
    pub(crate) cursor_position_hint: Option<(WlSurface, Point<f64, Logical>)>,
    // Live focus-follows-mouse flag. Seeded from `config.focus_follows_mouse`
    // and re-seeded by `reload_config`, but flippable on its own via the
    // ToggleFocusFollowsMouse keybind -- same seed/live split as sdr_white_nits.
    pub(crate) focus_follows_mouse: bool,
    // Live mouse-follows-focus flag. Seeded from `config.mouse_follows_focus`
    // and re-seeded by `reload_config`, but flippable on its own via the
    // ToggleMouseFollowsFocus keybind -- same seed/live split as
    // focus_follows_mouse.
    pub(crate) mouse_follows_focus: bool,

    // wlr-screencopy captures awaiting the next presented frame. Pushed by the
    // frame `copy` handler (screencopy.rs), drained by each backend's render
    // path via `screencopy::fulfill_pending` right after it presents.
    pub(crate) pending_screencopy: Vec<crate::screencopy::PendingScreencopy>,

    // Names of outputs currently running the HDR pipeline, mirrored from
    // `SurfaceData::hdr`.
    //
    // Exists because `ColorManagementHandler::description_for_output` runs
    // during protocol dispatch and must not block on the udev RefCell -- it used
    // to `try_borrow` and report SDR on failure, which silently handed clients
    // an sRGB description for an HDR output. gamescope read that as
    // uMaxLum/uRefLum = 80 (sRGB's reference white), concluded there was no
    // headroom, and refused to expose HDR to the game. A cache cannot fail that
    // way: it is either current or it is a bug with a visible cause.
    pub(crate) hdr_outputs: HashSet<String>,

    /// What each connected display says its luminance range is, from its EDID's
    /// CTA-861 HDR Static Metadata Block (see `crate::edid`).
    ///
    /// Separate from `hdr_outputs` on purpose, and not a sync hazard: whether an
    /// output is *running* HDR is dynamic (`toggle_hdr` flips it), while what the
    /// panel is *capable* of is fixed for as long as it stays plugged in. Keyed
    /// by output name, populated on connect and dropped on disconnect. A missing
    /// entry means the display said nothing usable, and callers fall back to
    /// `HdrLuminance::FALLBACK`.
    pub(crate) hdr_luminance: HashMap<String, crate::edid::HdrLuminance>,

    // wp_presentation: lets clients learn when a frame actually hit the
    // display, which is what VK_KHR_present_wait / present_id are built on and
    // what video players use for frame pacing. Feedback is collected per frame
    // in `udev::render_surface` and fired from the DRM page-flip handler
    // (`udev::frame_finish`) -- advertising the global without that would hang
    // any client that waits on a `presented` event.
    //
    // Never read: holding it IS its purpose. `PresentationState` owns the
    // global's `GlobalId`, so dropping this field would tear `wp_presentation`
    // back down mid-session.
    #[allow(dead_code)]
    pub(crate) presentation_state: PresentationState,

    // HDR Phase 1b: wp_color_management_v1 state (advertised TFs/primaries,
    // known image-description identities). See `color_management::init`.
    pub(crate) color_management_state: ColorManagementState,

    // Loop handle stashed so `ColorManagementHandler::schedule_image_description_info`
    // can defer `wp_image_description_info_v1`'s events to an idle callback
    // (required -- see that impl's doc comment). Cloned from `event_loop.handle()`
    // at construction; calloop's `LoopHandle` is itself a cheap `Rc`-backed clone.
    pub(crate) loop_handle: LoopHandle<'static, RubixState>,

    // ---- Idle timer / idle-inhibit / ext-idle-notify (Phase 2) ----
    //
    // `last_activity` is the single clock all three consult: `notify_activity`
    // (called from `input.rs::process_input_event` for every keyboard/pointer
    // event, screen on or off) stamps it, `idle_notifier_state.notify_activity`
    // pings ext-idle-notify listeners off the same call, and `rearm_idle_timer`
    // computes the next timeout's delay from it -- one signal feeding every
    // consumer, not a second parallel clock.
    pub(crate) last_activity: std::time::Instant,
    // Who stamped `last_activity` last. Not a second clock: it only tags the
    // one above so IPC subscribers can tell a camera-presence ping from a
    // physical keypress. A change of source sets `ipc_dirty`.
    pub(crate) last_activity_source: ActivitySource,
    // The pending idle-timeout calloop timer, if one is armed. `None` while
    // disarmed (screen already off, idle disabled/`screen_off_seconds == 0`,
    // or an inhibitor is held) -- see `rearm_idle_timer`.
    pub(crate) idle_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    /// Coalesces a burst of filesystem events into one reload. See
    /// `schedule_config_reload`.
    pub(crate) config_reload_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    /// Every input node libinput has announced, grouped into logical devices.
    pub devices: crate::devices::DeviceRegistry,
    /// Built-in plus user device profiles; re-read on config reload.
    pub device_profiles: crate::device_profile::DeviceProfiles,
    /// Remap bookkeeping for held keys, so releases undo what was pressed.
    pub(crate) held_remaps: crate::remap::HeldKeys,
    pub(crate) key_fates: crate::key_fates::KeyFates,
    /// The device behind the key/button event currently being processed, for
    /// the later pipeline stages (bindings, gestures). `None` for sources the
    /// registry does not know (winit).
    pub(crate) input_device: Option<crate::devices::EventDevice>,
    /// Per-key gesture recognition (tap, long tap, double tap, hold); see gesture.rs.
    pub(crate) gestures: crate::gesture::GestureEngine,
    /// Zero of the gesture clock, a monotonic millisecond count.
    pub(crate) gesture_epoch: Instant,
    /// Armed for the engine's next double-tap deadline, with the deadline it was armed for.
    pub(crate) gesture_timer: Option<(smithay::reexports::calloop::RegistrationToken, u64)>,
    /// Recognized gestures waiting to run: filled inside the keyboard filter,
    /// which cannot dispatch, and drained right after it.
    pub(crate) pending_gesture_fires: Vec<Vec<crate::input::NavAction>>,
    /// Depth tiers captured when each analog key last went down (see depth_gesture.rs).
    pub(crate) depth_tiers: HashMap<crate::gesture::KeyId, crate::depth_gesture::DepthTiers>,
    /// Typing-grade tap/hold (home-row mods and friends); see typing.rs.
    pub(crate) typing: crate::typing::TypingEngine,
    /// Decisions of the typing engine (and `also` modifier presses) waiting to
    /// run: produced inside the keyboard filter, run right after it.
    pub(crate) typing_actions: Vec<crate::typing::Action>,
    /// Key events the engine took and may hand back, by token.
    pub(crate) typing_held: std::collections::HashMap<u64, crate::input::ReplayKey>,
    pub(crate) typing_token: u64,
    /// Set while a withheld key event is run through the pipeline again.
    pub(crate) typing_replay: bool,
    pub(crate) typing_running: bool,
    // Analog depth: the threshold engine, the raw evdev nodes it reads, and how
    // to open one (None under winit: a plain open). See analog_devices.rs.
    pub(crate) analog: crate::analog::AnalogEngine,
    pub(crate) analog_open: HashMap<String, crate::analog_devices::OpenAnalog>,
    pub(crate) analog_points: HashMap<crate::gesture::KeyId, crate::input::CachedPoints>,
    pub(crate) analog_session: Option<crate::analog_devices::SessionOpen>,
    pub(crate) analog_seen: HashMap<String, std::time::Instant>,
    pub(crate) analog_warned: std::collections::HashSet<String>,
    pub(crate) analog_retry_pending: bool,
    // Events for `subscribe_events` clients, drained each loop cycle (ipc.rs).
    pub(crate) pending_ipc_events: Vec<crate::ipc::IpcEvent>,
    // Whether any client is subscribed to `pending_ipc_events`; refreshed every loop cycle.
    pub(crate) ipc_events_wanted: bool,
    // rubixInput's capture, key/depth stream and their queues (input_ipc.rs).
    pub(crate) input_ipc: crate::input_ipc::InputIpc,
    // The last solved theme as published over IPC, for `get_theme`.
    pub(crate) last_theme_json: Option<serde_json::Value>,
    /// Peripheral addons' controls and values, kept current by `device_control`'s threads.
    pub(crate) device_controls: crate::device_control::DeviceControls,
    /// The key event being filtered right now, for withholding it.
    pub(crate) key_in_flight: Option<crate::input::ReplayKey>,
    /// Pointer buttons currently down, so motion while dragging counts as input
    /// for a held virtual modifier.
    pub(crate) pointer_buttons_down: u32,
    /// Buttons whose press a click binding took, so the release is taken too.
    pub(crate) pointer_clicks_consumed: HashSet<u32>,
    /// Scroll left over between events, horizontal then vertical.
    pub(crate) scroll_accumulators: [crate::pointer_bindings::ScrollAccumulator; 2],
    /// The window drag a pointer binding started, while its grab runs.
    pub(crate) pointer_drag: Option<crate::pointer_drag::PointerDrag>,
    /// Drops waiting to change the grid; see pointer_input.rs.
    pub(crate) pointer_drag_edits: Vec<crate::pointer_drag::DragEdit>,
    /// Which binding layers are on; see `layers.rs` and `layer_runtime.rs`.
    pub(crate) layer_state: crate::layers::LayerState,
    /// Set when something layers depend on may have changed; drained by the run loop.
    pub(crate) layers_dirty: bool,
    /// Fires when the next slideshow image is due. `None` when the wallpaper is
    /// a single file, so a static desktop arms no timer at all.
    pub(crate) wallpaper_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    // Surfaces currently holding a live `zwp_idle_inhibitor_v1`. A `HashSet`
    // rather than a count: a client destroying its *wl_surface* without ever
    // sending the inhibitor's `destroy` request (crash, or just sloppy
    // teardown order) must still release cleanly -- see
    // `CompositorHandler::destroyed` in handlers/compositor.rs, which purges
    // by surface identity.
    pub(crate) idle_inhibitors: HashSet<WlSurface>,
    // Mirrors `!idle_inhibitors.is_empty()`, kept as its own field (rather
    // than recomputed) so `sync_idle_inhibited` can short-circuit on no
    // change instead of always re-pushing to `idle_notifier_state`.
    pub(crate) idle_inhibited: bool,
    // Never read after construction, same reasoning as `presentation_state`
    // above: holding it IS its purpose (owns the `zwp_idle_inhibit_manager_v1`
    // global's `GlobalId` -- dropping this would tear the global down).
    #[allow(dead_code)]
    pub(crate) idle_inhibit_manager_state: smithay::wayland::idle_inhibit::IdleInhibitManagerState,
    pub(crate) idle_notifier_state: smithay::wayland::idle_notify::IdleNotifierState<RubixState>,
    /// ext-session-lock-v1; see src/session_lock.rs.
    pub(crate) session_lock: crate::session_lock::SessionLock,

    // ---- Screen power / wlr-output-power-management-v1 (Phase 3) ----
    //
    // Authoritative power state moved to per-output (`udev::SurfaceData::
    // power_off`) in Phase 3 -- a single `screen_off: bool` here could not
    // represent "DP-3 off, HDMI-A-1 on". `any_output_off`/`all_outputs_off`
    // below derive their answer by reading every surface fresh each call, so
    // there is no second copy that could drift from the per-output truth.
    // Semantics (deliberately asymmetric, see `input.rs`/`rearm_idle_timer`):
    //   - wake-on-input turns ON every output that is off, regardless of why.
    //   - the idle timer disarms only once EVERY output is off.
    /// Bound `zwlr_output_power_v1` control objects, one per output at most
    /// (see output_power.rs's module doc for the one-object-per-output rule
    /// and its crash-safety guarantee).
    pub(crate) output_power: HashMap<String, ZwlrOutputPowerV1>,
}

/// Move `window` to `loc` in the space. A window already mapped is relocated in place:
/// `map_element` would remove and re-append it, re-stacking it above everything on every
/// animation frame.
fn place_window(space: &mut Space<Window>, window: &Window, loc: (i32, i32)) {
    if space.element_location(window).is_some() {
        space.relocate_element(window, loc);
    } else {
        space.map_element(window.clone(), loc, false);
    }
}

impl RubixState {
    pub fn new(event_loop: &mut EventLoop<'static, Self>, display: Display<Self>, config: Config) -> Self {
        let start_time = std::time::Instant::now();

        let dh = display.handle();
        let loop_handle = event_loop.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let session_lock = crate::session_lock::SessionLock::new(&dh);
        // CLOCK_MONOTONIC: matches the clock DRM reports page-flip timestamps
        // against, so the times we hand clients need no conversion.
        let presentation_state =
            PresentationState::new::<RubixState>(&dh, <Monotonic as ClockSource>::ID as u32);
        let color_management_state = crate::color_management::init(&dh);
        let idle_inhibit_manager_state =
            smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Self>(&dh);
        let idle_notifier_state =
            smithay::wayland::idle_notify::IdleNotifierState::<Self>::new(&dh, loop_handle.clone());
        crate::output_power::init(&dh);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&dh);
        let relative_pointer_manager_state = RelativePointerManagerState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let kde_decoration_state =
            KdeDecorationState::new::<Self>(&dh, crate::handlers::RUBIX_KDE_DEFAULT_MODE);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        // wlr-data-control: lets headless clients (wl-paste, clipse, etc.) read/write
        // the clipboard without creating a real toplevel. No primary-selection support.
        let data_control_state = DataControlState::new::<Self, _>(&dh, None, |_| true);
        let popups = PopupManager::default();

        // A seat is a group of keyboards, pointer and touch devices.
        // A seat typically has a pointer and maintains a keyboard focus and a pointer focus.
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "winit");

        // Notify clients that we have a keyboard, for the sake of the example we assume that keyboard is always present.
        // You may want to track keyboard hot-plug in real compositor.
        seat.add_keyboard(Default::default(), 200, 25).unwrap();

        // Notify clients that we have a pointer (mouse)
        // Here we assume that there is always pointer plugged in
        seat.add_pointer();

        // A space represents a two-dimensional plane. Windows and Outputs can be mapped onto it.
        //
        // Windows get a position and stacking order through mapping.
        // Outputs become views of a part of the Space and can be rendered via Space::render_output.
        let space = Space::default();

        let socket_name = Self::init_wayland_listener(display, event_loop);

        // Get the loop signal, used to stop the event loop
        let loop_signal = event_loop.get_signal();

        // No output is mapped into `space` yet at construction time (the
        // winit/udev backends map their output right after `RubixState::new`
        // returns), so this always takes the `(0.0, 0.0)` branch today. The
        // `space.outputs()` lookup is kept anyway so this stays correct if
        // that ordering ever changes.
        let pointer_location = space
            .outputs()
            .next()
            .and_then(|o| space.output_geometry(o))
            .map(|geo| {
                Point::<f64, Logical>::from((
                    geo.loc.x as f64 + geo.size.w as f64 / 2.0,
                    geo.loc.y as f64 + geo.size.h as f64 / 2.0,
                ))
            })
            .unwrap_or_else(|| (0.0, 0.0).into());

        // Monitors are created lazily, one per bound output, in
        // `bind_output_monitor` once each backend's output-connect path maps
        // an Output into `space` (see udev.rs/winit.rs). Empty at construction.
        let workspace = Workspace::new();

        let sdr_white_nits = config.sdr_white_nits.clamp(80.0, 300.0);
        let focus_follows_mouse = config.focus_follows_mouse;
        let mouse_follows_focus = config.mouse_follows_focus;

        let mut state = Self {
            start_time,
            display_handle: dh,

            space,
            loop_signal,
            pending_vt: None,
            pending_chords: Vec::new(),
            socket_name,

            config,
            sdr_white_nits,

            workspace,
            windows: HashMap::new(),
            focus_history: Default::default(),
            next_id: 1,
            unmapped: HashMap::new(),
            surface_ids: HashMap::new(),
            ipc_dirty: false,
            pending_config_errors: Vec::new(),
            wallpaper: crate::wallpaper::WallpaperManager::default(),
            theme_env: Vec::new(),
            theme: None,
            theme_border_colors: None,
            text: std::cell::RefCell::new(crate::text::TextRenderer::new()),
            indicator_buffers: std::cell::RefCell::new(HashMap::new()),
            line_laid: HashMap::new(),
            line_tweens: HashMap::new(),
            bar_runtime: Default::default(),
            bar_custom: crate::bar_custom::CustomHost::new(loop_handle.clone()),
            line_draw: Vec::new(),
            wallpaper_timer: None,
            config_reload_timer: None,
            devices: Default::default(),
            device_profiles: {
                let (profiles, problems) = crate::device_profile::DeviceProfiles::load(crate::config::config_dir().as_deref());
                for problem in problems {
                    tracing::warn!("{problem}");
                }
                profiles
            },
            held_remaps: Default::default(),
            key_fates: Default::default(),
            input_device: None,
            gestures: Default::default(),
            gesture_epoch: Instant::now(),
            gesture_timer: None,
            pending_gesture_fires: Vec::new(),
            depth_tiers: HashMap::new(),
            typing: Default::default(),
            typing_actions: Vec::new(),
            typing_held: Default::default(),
            typing_token: 0,
            typing_replay: false,
            typing_running: false,
            analog: Default::default(),
            analog_open: HashMap::new(),
            analog_points: HashMap::new(),
            analog_session: None,
            analog_seen: HashMap::new(),
            analog_warned: std::collections::HashSet::new(),
            analog_retry_pending: false,
            pending_ipc_events: Vec::new(),
            ipc_events_wanted: false,
            input_ipc: Default::default(),
            last_theme_json: None,
            device_controls: Default::default(),
            key_in_flight: None,
            pointer_buttons_down: 0,
            pointer_clicks_consumed: HashSet::new(),
            scroll_accumulators: Default::default(),
            pointer_drag: None,
            pointer_drag_edits: Vec::new(),
            layer_state: Default::default(),
            layers_dirty: true,
            foreign_toplevel: Default::default(),
            reserved_bounds: None,
            animations: HashMap::new(),
            feedback_pulse: None,
            pending_transition: None,
            bar_transition: None,
            bar_scroll: 0.0,
            active_ghosts: Vec::new(),
            active_scales: Vec::new(),
            stack_anims: Vec::new(),
            active_flips: Vec::new(),
            flip_serial: 0,
            fullscreen_windows: HashSet::new(),
            fullscreen_outputs: HashMap::new(),
            fullscreen_stamp: 0,
            x11_requested_geometry: HashMap::new(),
            effects_locked_windows: HashSet::new(),
            border_fx: crate::border_fx::BorderFx::new(start_time),
            screencast_captures: None,
            iconified: HashSet::new(),
            pending_x11_focus: None,
            maximized: MaximizeState::None,
            stacked: Vec::new(),
            stack_views: Vec::new(),
            stack_buffers: std::cell::RefCell::new(HashMap::new()),
            last_configured: HashMap::new(),

            compositor_state,
            viewporter_state,
            xdg_shell_state,
            xdg_decoration_state,
            kde_decoration_state,
            kde_decorations_announced: Vec::new(),
            layer_shell_state,
            xwayland_shell_state,
            xwm: None,
            xdisplay: None,
            xwayland_respawn_attempts: 0,
            xwayland_last_exit: None,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            data_control_state,
            popups,
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            udev_handle: None,
            pending_gpu_recovery: None,
            gpu_recovery_failures: 0,
            pointer_constraints_state,
            relative_pointer_manager_state,
            seat,

            pointer_location,
            pointer_seeded_at: None,
            cursor_status: CursorImageStatus::default_named(),
            dnd_icon: None,
            cursor_position_hint: None,
            focus_follows_mouse,
            mouse_follows_focus,
            pending_screencopy: Vec::new(),

            hdr_outputs: HashSet::new(),
            hdr_luminance: HashMap::new(),
            presentation_state,
            color_management_state,
            loop_handle,

            last_activity: start_time,
            last_activity_source: ActivitySource::Input,
            idle_timer: None,
            idle_inhibitors: HashSet::new(),
            idle_inhibited: false,
            idle_inhibit_manager_state,
            idle_notifier_state,
            session_lock,
            output_power: HashMap::new(),
        };
        // Arm the idle timer from a cold start too -- a session nobody has
        // touched yet should still blank at `screen_off_seconds`, not only
        // after the first real activity re-arms it.
        state.rearm_idle_timer();
        state
    }

    /// Force a repaint so a queued screencopy capture is serviced. The udev
    /// backend renders on demand (VBlank/timer) and would otherwise stay idle
    /// until something else dirties the screen, leaving the client (e.g. grim)
    /// blocked forever; winit repaints continuously and needs no nudge.
    pub(crate) fn nudge_render(&self) {
        if let Some(udev) = &self.udev_handle {
            crate::udev::nudge_all_renders(udev);
        }
    }

    /// Repaint the outputs the pointer left and entered: the cursor sprite is part of
    /// the frame, and an idle output renders nothing on its own.
    pub(crate) fn nudge_pointer_move(&self, from: Point<f64, Logical>, to: Point<f64, Logical>) {
        let Some(udev) = &self.udev_handle else { return };
        let outputs: Vec<Output> = [from, to].iter().filter_map(|p| self.output_at(*p)).collect();
        if outputs.is_empty() {
            crate::udev::nudge_paced(udev, None);
        } else {
            crate::udev::nudge_paced(udev, Some(&outputs));
        }
    }

    /// Live A/B toggle of HDR on every HDR-capable output; see
    /// `crate::udev::toggle_hdr`. Notifies bound `wp_color_management_output_v1`
    /// objects for the toggled outputs afterward, so HDR-aware clients
    /// (browsers) re-query `description_for_output` and flip HDR detection
    /// without a page reload. `udev::toggle_hdr` returns the toggled outputs
    /// rather than us re-borrowing `udev` here -- avoids a second borrow
    /// alongside `self.color_management_state`.
    pub(crate) fn toggle_hdr(&mut self) {
        // Clone the `Rc` (not a borrow of `self`) first so the subsequent
        // `&mut self.color_management_state` below doesn't conflict with a
        // live `&self.udev_handle` borrow.
        let Some(udev) = self.udev_handle.clone() else {
            return;
        };
        // The new per-output state comes back with the outputs so `hdr_outputs`
        // stays in step without a second udev borrow. That cache is what
        // `description_for_output` reads, so letting it drift would hand clients
        // the wrong description for the rest of the session.
        for (output, is_hdr) in crate::udev::toggle_hdr(&udev) {
            if is_hdr {
                self.hdr_outputs.insert(output.name());
            } else {
                self.hdr_outputs.remove(&output.name());
            }
            self.color_management_state.output_description_changed(&output);
        }
    }

    /// True if `name` is a known udev output that is currently powered off.
    /// `false` (not "unknown") for a name that doesn't match anything --
    /// callers that need to distinguish "off" from "no such output" (there
    /// are none today) would need a different signature. Always `false` on
    /// winit (no real CRTCs to power down).
    pub(crate) fn output_is_off(&self, name: &str) -> bool {
        self.output_power_status().into_iter().any(|(n, off)| n == name && off)
    }

    /// True if AT LEAST ONE known output is currently powered off. Drives
    /// wake-on-input (`input.rs`): per the Phase 3 policy, input wakes EVERY
    /// off output regardless of why it was off, so the wake check only needs
    /// to know "is there anything to wake at all".
    pub(crate) fn any_output_off(&self) -> bool {
        match &self.udev_handle {
            Some(udev) => crate::udev::with_power_flags(udev, |flags| any_flag(flags)),
            None => false,
        }
    }

    /// True only if EVERY known output is currently powered off. Drives the
    /// idle timer's disarm guard (`idle_timer_delay`'s `screen_off` param) --
    /// per the Phase 3 policy, the timer keeps counting down as long as any
    /// output is still lit, since its job (blank everything) isn't done yet.
    /// `false` -- not vacuously `true` -- when there are no known outputs at
    /// all (nothing has connected yet, or winit): there is nothing to call
    /// "blanked" in that case.
    pub(crate) fn all_outputs_off(&self) -> bool {
        match &self.udev_handle {
            Some(udev) => crate::udev::with_power_flags(udev, |flags| all_flag(flags)),
            None => false,
        }
    }

    /// Every known output's current power state, `(name, is_off)`. Backs the
    /// three predicates above and `ipc::Request::ScreenStatus`. On winit
    /// (`udev_handle` is `None`) this lists every mapped output as always on
    /// -- there are no real CRTCs to power down there, matching Phase 1/2's
    /// blanket no-op semantics for that backend.
    pub(crate) fn output_power_status(&self) -> Vec<(String, bool)> {
        let Some(udev) = &self.udev_handle else {
            return self.space.outputs().map(|o| (o.name(), false)).collect();
        };
        crate::udev::output_power_status(udev)
    }

    /// DPMS-equivalent screen power for one output (`output_name = Some(name)`)
    /// or every output (`output_name = None` -- the idle timer's and the CLI's
    /// "all" case), driven by `ipc::Request::SetScreenPower`, `input.rs`'s wake
    /// hook, and `output_power.rs`'s own `set_mode` handler. No-op on winit --
    /// `udev_handle` is `None` there, so there are no real CRTCs to power down.
    /// See `crate::udev::set_screen_power` for the actual DRM atomic-commit
    /// work; per-output truth lives entirely there (`SurfaceData::power_off`),
    /// never duplicated here.
    ///
    /// Returns the outputs that actually transitioned (matches
    /// `udev::set_screen_power`'s return) -- empty means every targeted
    /// output already matched `on`, in which case this deliberately skips
    /// re-arming the idle timer and emitting a `mode` event: a no-op request
    /// must produce no observable side effect.
    pub(crate) fn set_screen_power(&mut self, on: bool, output_name: Option<&str>) -> Vec<(Output, bool)> {
        let Some(udev) = self.udev_handle.clone() else {
            return Vec::new();
        };
        let changed = crate::udev::set_screen_power(&udev, on, output_name);
        if changed.is_empty() {
            return changed;
        }

        if on {
            // Any power-on -- input wake, an explicit IPC/CLI call, or a
            // client's own `set_mode(on)` -- restarts the idle countdown.
            // Without this, waking a stale-idle session could have the timer
            // fire again on the very next tick.
            self.last_activity = std::time::Instant::now();
        }
        // Re-arm unconditionally, not just on wake: turning an output off
        // might now mean every output is off (see `idle_timer_delay`'s
        // `all_outputs_off` guard), in which case this cancels the timer;
        // otherwise it's a cheap recompute against the (possibly still
        // ticking) elapsed time, same as the idle-inhibit-release path.
        self.rearm_idle_timer();

        // wlr-output-power: tell every bound client about every transition,
        // regardless of what caused it -- see output_power.rs's module doc
        // for why this has to be unconditional here rather than left to
        // individual call sites to remember.
        crate::output_power::notify_power_changed(self, &changed);
        changed
    }

    /// Single activity signal for the idle subsystem: called from
    /// `input.rs::process_input_event` for every keyboard/pointer event
    /// (screen on or off). Stamps `last_activity`, pings ext-idle-notify
    /// listeners, and re-arms the idle timeout -- the one clock phase-1's
    /// wake hook, the idle timer, and ext-idle-notify all read.
    pub(crate) fn notify_activity(&mut self, source: ActivitySource) {
        self.last_activity = std::time::Instant::now();
        if self.last_activity_source != source {
            tracing::info!("activity source changed: {:?} -> {:?}", self.last_activity_source, source);
            self.last_activity_source = source;
            self.ipc_dirty = true;
        }
        let seat = self.seat.clone();
        self.idle_notifier_state.notify_activity(&seat);
        // An armed timer stays put: its fire handler re-checks `last_activity` and
        // re-arms for the remainder, so only a disarmed timer needs a fresh look.
        if self.idle_timer.is_none() {
            self.rearm_idle_timer();
        }
    }

    /// (Re)arm the idle-timeout calloop timer against the current config and
    /// `last_activity`, first dropping whatever was previously armed. Refuses
    /// to arm (leaves `idle_timer` as `None`) while the screen is already
    /// off, idle is disabled or timed out to `0`, or an inhibitor is held --
    /// `idle_timer_delay` holds that policy as a pure function so it's
    /// unit-testable without a real calloop loop (see state_tests.rs).
    ///
    /// Computing the delay from *elapsed* time since `last_activity`, rather
    /// than always arming the full timeout, is what makes config hot-reload
    /// correct: `reload_config` calls this after swapping in a new
    /// `screen_off_seconds`, and if the session has already been idle longer
    /// than the new (shorter) timeout, this arms a near-immediate fire
    /// instead of waiting out a full fresh timeout.
    pub(crate) fn rearm_idle_timer(&mut self) {
        if let Some(token) = self.idle_timer.take() {
            self.loop_handle.remove(token);
        }
        let Some(delay) = idle_timer_delay(
            self.all_outputs_off(),
            self.idle_inhibited,
            !self.fullscreen_windows.is_empty(),
            &self.config.idle,
            self.last_activity.elapsed(),
        ) else {
            return;
        };
        let loop_handle = self.loop_handle.clone();
        let timer = if delay.is_zero() {
            smithay::reexports::calloop::timer::Timer::immediate()
        } else {
            smithay::reexports::calloop::timer::Timer::from_duration(delay)
        };
        let token = loop_handle.insert_source(timer, move |_, _, data| {
            // Activity since arming pushed the deadline out (notify_activity leaves
            // the timer armed): wait out the remainder instead of blanking early.
            data.idle_timer = None;
            let timeout = std::time::Duration::from_secs(data.config.idle.screen_off_seconds);
            if data.last_activity.elapsed() < timeout {
                data.rearm_idle_timer();
                return smithay::reexports::calloop::timer::TimeoutAction::Drop;
            }
            // Guarded again here (not just at arm time): an inhibitor taken
            // out, the screen already turned off some other way, or a window
            // going fullscreen, between arming and firing must not blank it
            // a second time / redundantly / at all.
            let fullscreen_suppresses =
                !data.fullscreen_windows.is_empty() && data.config.idle.inhibit_when_fullscreen;
            if !data.all_outputs_off() && !data.idle_inhibited && !fullscreen_suppresses {
                tracing::info!(
                    "idle timeout ({}s) reached; powering every output off",
                    data.config.idle.screen_off_seconds,
                );
                data.set_screen_power(false, None);
            }
            data.idle_timer = None;
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        self.idle_timer = token.ok();
    }

    /// Reload the config a short while after filesystem activity stops.
    ///
    /// A single save is not a single event. Editors truncate before writing, so
    /// the first inotify event routinely arrives while the file is zero bytes
    /// -- which parses as "TOML parse error at line 1, column 1" and, now that
    /// config problems are surfaced on screen, produced a notification on every
    /// save. Several more events follow as the write completes, each of which
    /// used to trigger its own full reload (and, with a slideshow configured,
    /// its own synchronous image decode).
    ///
    /// Re-arming on each event means the reload happens once, after the writing
    /// has stopped.
    pub(crate) fn schedule_config_reload(&mut self) {
        if let Some(token) = self.config_reload_timer.take() {
            self.loop_handle.remove(token);
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            std::time::Duration::from_millis(250),
        );
        let token = self.loop_handle.insert_source(timer, move |_, _, data| {
            data.config_reload_timer = None;
            data.reload_config();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        self.config_reload_timer = token.ok();
    }

    /// Arm (or disarm) the slideshow timer to match the wallpaper's schedule.
    ///
    /// Deliberately not driven off the render loop: a static desktop produces
    /// no frames, so a slideshow hung off rendering would never advance on an
    /// idle screen -- which is exactly when it is most visible.
    pub(crate) fn rearm_wallpaper_timer(&mut self) {
        if let Some(token) = self.wallpaper_timer.take() {
            self.loop_handle.remove(token);
        }
        let Some(next_at) = self.wallpaper.next_slideshow_at() else {
            return;
        };
        let delay = next_at.saturating_duration_since(Instant::now());
        let timer = if delay.is_zero() {
            smithay::reexports::calloop::timer::Timer::immediate()
        } else {
            smithay::reexports::calloop::timer::Timer::from_duration(delay)
        };
        let token = self.loop_handle.insert_source(timer, move |_, _, data| {
            if data.wallpaper.advance_slideshow(Instant::now()) {
                // Nothing else marks the output damaged: the wallpaper is not a
                // client surface, so no commit arrives to trigger a repaint.
                data.nudge_render();
            }
            data.wallpaper_timer = None;
            // Re-armed rather than repeating on a fixed interval: a swap that
            // had to wait on a slow decode reschedules itself sooner, and a
            // config reload can change the interval underneath us.
            data.rearm_wallpaper_timer();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
        self.wallpaper_timer = token.ok();
    }

    /// Recompute `idle_inhibited` from `idle_inhibitors` and, on change,
    /// propagate it to `idle_notifier_state` (so ext-idle-notify clients --
    /// swayidle, hypridle -- observe the same inhibit state Rubix itself
    /// acts on) and either cancel or restart the idle timer.
    pub(crate) fn sync_idle_inhibited(&mut self) {
        let inhibited = !self.idle_inhibitors.is_empty();
        if inhibited == self.idle_inhibited {
            return;
        }
        self.idle_inhibited = inhibited;
        self.idle_notifier_state.set_is_inhibited(inhibited);
        if inhibited {
            if let Some(token) = self.idle_timer.take() {
                self.loop_handle.remove(token);
            }
        } else {
            // Inhibitor released: count idle time from now, not from
            // whatever `last_activity` was before the inhibitor was taken --
            // otherwise releasing a long-held inhibitor could blank the
            // screen instantly.
            self.last_activity = std::time::Instant::now();
            self.rearm_idle_timer();
        }
    }

    fn init_wayland_listener(
        display: Display<RubixState>,
        event_loop: &mut EventLoop<RubixState>,
    ) -> OsString {
        // Creates a new listening socket, automatically choosing the next available `wayland` socket name.
        let listening_socket = ListeningSocketSource::new_auto().unwrap();

        // Get the name of the listening socket.
        // Clients will connect to this socket.
        let socket_name = listening_socket.socket_name().to_os_string();

        let loop_handle = event_loop.handle();

        loop_handle
            .insert_source(listening_socket, move |client_stream, _, state| {
                // Inside the callback, you should insert the client into the display.
                //
                // You may also associate some data with the client when inserting the client.
                state
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                    .unwrap();
            })
            .expect("Failed to init the wayland event source.");

        // You also need to add the display itself to the event loop, so that client events will be processed by wayland-server.
        loop_handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: we don't drop the display
                    unsafe {
                        display.get_mut().dispatch_clients(state).unwrap();
                    }
                    Ok(PostAction::Continue)
                },
            )
            .unwrap();

        socket_name
    }

    /// The output whose geometry contains this global point, if any. `None`
    /// when there are no outputs, or the point falls in a dead zone between
    /// heads (a gap left by non-adjacent placement in config).
    pub(crate) fn output_at(&self, point: Point<f64, Logical>) -> Option<Output> {
        self.space
            .outputs()
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .map(|geo| geo.to_f64().contains(point))
                    .unwrap_or(false)
            })
            .cloned()
    }

    /// Resolve the surface (and its global position) under the pointer, honouring
    /// the layer-shell stacking order: overlay/top layer surfaces sit *above* the
    /// tiled windows, bottom/background *below* -- the same z-order the render
    /// paths build. Without the layer hit-test the space's toplevels were the only
    /// thing the pointer could ever land on, so layer clients (mako notifications,
    /// the bar) never received pointer enter/button events and couldn't be clicked.
    /// `(app_id, title)` for a window, whichever shell it came from.
    ///
    /// Wayland reads xdg-toplevel surface state; X11 maps `class` -> app_id and
    /// `title` -> title, which is the convention every taskbar expects. Empty
    /// X11 strings become `None` rather than `Some("")` so consumers can treat a
    /// missing identity uniformly. Shared by the IPC snapshot and the
    /// foreign-toplevel list so a window is named the same way everywhere.
    /// Record `window`'s surface in the reverse index; call after inserting it into
    /// `windows` or `unmapped`. A window with no surface yet (X11 before association)
    /// is picked up later by `track_window_surface` again.
    pub(crate) fn track_window_surface(&mut self, id: u32, window: &Window) {
        if let Some(surface) = window.wl_surface() {
            self.surface_ids.insert(surface.id(), id);
        }
    }

    pub(crate) fn track_surface(&mut self, surface: &WlSurface, id: u32) {
        self.surface_ids.insert(surface.id(), id);
    }

    pub(crate) fn forget_window_surface(&mut self, id: u32) {
        self.surface_ids.retain(|_, v| *v != id);
    }

    /// Id of the mapped window whose surface is `surface`.
    pub(crate) fn window_id_for_surface(&self, surface: &WlSurface) -> Option<u32> {
        let id = *self.surface_ids.get(&surface.id())?;
        self.windows.contains_key(&id).then_some(id)
    }

    /// Id of the staged (never committed a buffer) toplevel whose surface is `surface`.
    pub(crate) fn unmapped_id_for_surface(&self, surface: &WlSurface) -> Option<u32> {
        let id = *self.surface_ids.get(&surface.id())?;
        self.unmapped.contains_key(&id).then_some(id)
    }

    /// Id under which `window` is tracked in `windows`. Falls back to a scan for a
    /// window the index cannot see yet (an X11 window not yet associated with a surface).
    pub(crate) fn window_id_for_window(&self, window: &Window) -> Option<u32> {
        if let Some(surface) = window.wl_surface() {
            if let Some(id) = self.window_id_for_surface(&surface) {
                return (self.windows.get(&id) == Some(window)).then_some(id);
            }
        }
        self.windows.iter().find_map(|(id, w)| (w == window).then_some(*id))
    }

    pub(crate) fn window_identity(&self, id: u32) -> (Option<String>, Option<String>) {
        self.with_window_identity(id, |app_id, title| (app_id.map(str::to_owned), title.map(str::to_owned)))
    }

    /// `window_identity` without the copies: runs `f` on borrowed app id and title
    /// (under the toplevel's lock for Wayland windows, so keep `f` short).
    pub(crate) fn with_window_identity<R>(
        &self,
        id: u32,
        f: impl FnOnce(Option<&str>, Option<&str>) -> R,
    ) -> R {
        let Some(window) = self.windows.get(&id) else {
            return f(None, None);
        };
        match window.underlying_surface() {
            WindowSurface::Wayland(toplevel) => {
                smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
                    let attrs = states
                        .data_map
                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                        .map(|d| d.lock().unwrap());
                    match attrs {
                        Some(attrs) => f(attrs.app_id.as_deref(), attrs.title.as_deref()),
                        None => f(None, None),
                    }
                })
            }
            WindowSurface::X11(x11) => {
                let (class, title) = (x11.class(), x11.title());
                f((!class.is_empty()).then_some(class.as_str()), (!title.is_empty()).then_some(title.as_str()))
            }
        }
    }

    /// Global top-left of the mapped window backing `surface`, for turning
    /// surface-local client coordinates back into compositor space.
    pub(crate) fn window_location(&self, surface: &WlSurface) -> Option<Point<f64, Logical>> {
        let window = self.windows.get(&self.window_id_for_surface(surface)?)?;
        self.space.element_location(window).map(|loc| loc.to_f64())
    }

    /// Hold a proposed pointer position inside the output layout.
    ///
    /// Any point landing on some output is accepted as-is, so the cursor crosses
    /// freely between adjacent heads; otherwise it is clamped per-axis to the
    /// output it is currently on, stopping it at that head's edge where there is
    /// no neighbour.
    pub(crate) fn clamp_to_outputs(&self, proposed: Point<f64, Logical>) -> Point<f64, Logical> {
        if self.output_at(proposed).is_some() {
            return proposed;
        }
        let current = self
            .output_at(self.pointer_location)
            .or_else(|| self.space.outputs().next().cloned());
        let Some(current) = current else { return self.pointer_location };
        let Some(geo) = self.space.output_geometry(&current) else { return self.pointer_location };

        let mut clamped = proposed;
        clamped.x = clamped.x.clamp(geo.loc.x as f64, (geo.loc.x + geo.size.w) as f64);
        clamped.y = clamped.y.clamp(geo.loc.y as f64, (geo.loc.y + geo.size.h) as f64);
        clamped
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        // Prefer the output whose geometry actually contains the pointer; fall
        // back to the first known output for a point in a dead zone between
        // heads (gaps from non-adjacent placement), so behaviour never
        // regresses versus the single-output case.
        let output = match self.output_at(pos) {
            Some(output) => output,
            None => self.space.outputs().next()?.clone(),
        };
        let output = &output;
        let insets = self.config.bar.insets_for(&output.name());
        let output_loc = self.space.output_geometry(output).map(|g| g.loc).unwrap_or_default();
        let layers = layer_map_for_output(output);
        // layer_geometry / layer_under work in output-local coords; shift the global
        // pointer position into that space, and shift results back out.
        let local = pos - output_loc.to_f64();

        let hit_layer = |layer: &LayerSurface| -> Option<(WlSurface, Point<f64, Logical>)> {
            let base = crate::bar::layer_geometry_in(insets, &layers, layer)?.loc.to_f64() + output_loc.to_f64();
            layer
                .surface_under(pos - base, WindowSurfaceType::ALL)
                .map(|(s, p)| (s, p.to_f64() + base))
        };

        // Above the tiled windows.
        let layer_under = |kind: WlrLayer| crate::bar::layer_under(insets, &layers, kind, local);
        if let Some(layer) = layer_under(WlrLayer::Overlay).or_else(|| layer_under(WlrLayer::Top))
        {
            if let Some(hit) = hit_layer(layer) {
                return Some(hit);
            }
        }

        // The tiled windows themselves.
        if let Some((window, location)) = self.space.element_under(pos) {
            if let Some(hit) = window
                .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + location).to_f64()))
            {
                return Some(hit);
            }
        }

        // Below the tiled windows.
        if let Some(layer) = layer_under(WlrLayer::Bottom).or_else(|| layer_under(WlrLayer::Background))
        {
            if let Some(hit) = hit_layer(layer) {
                return Some(hit);
            }
        }

        None
    }

    /// Bind a freshly-mapped Output to a model Monitor: idempotently create/get
    /// the Monitor whose id matches the output's `[[output]]` config entry (by
    /// name), stash that id in the Output's user-data so later lookups
    /// (`output_bounds_for`, remove-on-disconnect) can go the other way, and
    /// make it the active monitor if none is active yet (first head connected
    /// wins). Unconfigured outputs (e.g. winit's nested "winit" name, or a
    /// hotplugged head with no matching entry) get an id appended above the
    /// configured range rather than colliding with a configured id.
    pub(crate) fn bind_output_monitor(&mut self, output: &Output) {
        let name = output.name();
        let id = self
            .config
            .outputs
            .iter()
            .position(|o| o.name == name)
            .map(|i| i as u32)
            .unwrap_or_else(|| {
                let base = self.config.outputs.len() as u32;
                base + self
                    .workspace
                    .monitors
                    .iter()
                    .filter(|m| m.id >= base)
                    .count() as u32
            });
        let visible_columns = self
            .config
            .outputs
            .iter()
            .find(|o| o.name == name)
            .and_then(|o| o.visible_columns)
            .unwrap_or(self.config.visible_columns);
        self.workspace.ensure_monitor(id, visible_columns);
        output.user_data().insert_if_missing(|| MonitorId(id));
        // The configured primary output claims active focus even if another head
        // bound first (connectors can enumerate in any order); otherwise the first
        // output to bind seeds it.
        let is_primary = self
            .config
            .outputs
            .iter()
            .find(|o| o.name == name)
            .map(|o| o.primary)
            .unwrap_or(false);
        if is_primary || self.workspace.active_monitor().is_none() {
            self.set_active_monitor(id);
        }
        self.seed_pointer_on(output, is_primary);
    }

    /// Start the pointer on the primary output even when another head bound
    /// first (connectors enumerate in any order), so windows and the lock
    /// surface do not open on a secondary strip. Only until the pointer has
    /// moved or a window has focus: a later hotplug never yanks it.
    fn seed_pointer_on(&mut self, output: &Output, is_primary: bool) {
        let untouched = self.pointer_seeded_at.is_none_or(|p| p == self.pointer_location);
        if !untouched || self.focused_window_id().is_some() {
            return;
        }
        if !is_primary && self.pointer_seeded_at.is_some() {
            return;
        }
        let Some(geo) = self.space.output_geometry(output) else { return };
        let center = Point::<f64, Logical>::from((
            geo.loc.x as f64 + geo.size.w as f64 / 2.0,
            geo.loc.y as f64 + geo.size.h as f64 / 2.0,
        ));
        self.pointer_location = center;
        self.pointer_seeded_at = Some(center);
    }

    /// The configured primary output when connected, else the first output.
    pub(crate) fn primary_output_name(&self) -> Option<String> {
        self.config
            .outputs
            .iter()
            .filter(|o| o.primary)
            .find_map(|o| self.space.outputs().find(|s| s.name() == o.name))
            .or_else(|| self.space.outputs().next())
            .map(|o| o.name())
    }

    /// Make `id` the active monitor and tell the bar about it.
    ///
    /// Wraps `Workspace::set_active_monitor` purely to pair it with `ipc_dirty`:
    /// which head is active is part of what the status bar renders, and
    /// `Workspace` cannot set the flag itself (it has no reach into
    /// `RubixState`). Every caller was setting it by hand, which worked but put
    /// the burden on each new call site to remember. Go through this one.
    pub(crate) fn set_active_monitor(&mut self, id: u32) {
        if self.workspace.active_monitor_id() == id {
            return;
        }
        self.workspace.set_active_monitor(id);
        self.ipc_dirty = true;
    }

    /// An output went away: fold its workspace monitor into a surviving one so
    /// no window is left on a head nobody can see. Call after the output has
    /// been unmapped from `space`.
    ///
    /// Tiles move to new rows of the destination's active column (see
    /// `Workspace::migrate_monitor_windows`). Fullscreen windows live outside
    /// the grid, so their owned output is retargeted here rather than left to
    /// `fullscreen_output_for`'s fallback chain. A maximize that belonged to a
    /// migrated tile is dropped: its rect was sized for the vanished head.
    /// The emptied monitor entry stays so a reconnect binds to it again.
    pub(crate) fn output_disconnected_migrate(&mut self, gone: &Output) {
        let name = gone.name();
        let Some(src_id) = gone.user_data().get::<MonitorId>().map(|m| m.0) else { return };
        let remaining: Vec<String> = self.space.outputs().map(|o| o.name()).filter(|n| *n != name).collect();
        let primary = self.config.outputs.iter().find(|o| o.primary).map(|o| o.name.as_str());
        let Some(dest_name) = select_migration_target(primary, &remaining) else { return };
        let Some(dest_id) = self
            .space
            .outputs()
            .find(|o| o.name() == dest_name)
            .and_then(|o| o.user_data().get::<MonitorId>().map(|m| m.0))
        else {
            return;
        };

        let focused = self.focused_window_id();
        let migrated = self.workspace.migrate_monitor_windows(src_id, dest_id, focused);
        if self.maximized.window().is_some_and(|w| migrated.contains(&w)) {
            self.release_maximize();
        }
        let stranded: Vec<u32> = self
            .fullscreen_outputs
            .iter()
            .filter(|(_, p)| p.output == name)
            .map(|(id, _)| *id)
            .collect();
        for id in stranded {
            self.place_fullscreen(id, dest_name.clone());
        }
        if self.workspace.active_monitor_id() == src_id || self.workspace.active_monitor().is_none() {
            self.set_active_monitor(dest_id);
        }
        self.apply_layout();
        self.ipc_dirty = true;
    }

    /// Solve inputs for the theme, or `None` when `[theme] enable` is false --
    /// the single gate that also stops `WallpaperManager` from extracting a
    /// palette at all (see `WallpaperManager::set_theme_params`).
    pub(crate) fn theme_params(&self) -> Option<crate::theme::ThemeParams> {
        self.config.theme.enable.then(|| self.config.theme.solve_params(&self.config.decoration))
    }

    /// The last solved theme, or `None` when theming is disabled or no
    /// wallpaper has been themed yet. Callers must have a fallback: a
    /// compositor that has not solved a theme still has to draw.
    pub(crate) fn theme(&self) -> Option<&crate::theme::Theme> {
        self.theme.as_ref()
    }

    /// Emit a freshly solved theme to every configured surface: the JSON file
    /// (atomically), IPC subscribers, and the environment newly spawned
    /// children inherit.
    ///
    /// Called once per theme change -- the caller drains
    /// `WallpaperManager::take_theme_update`, so this never runs on every
    /// frame or every wallpaper-lifecycle tick, only when the solved theme
    /// actually changed.
    pub(crate) fn apply_theme_update(
        &mut self,
        wallpaper_path: &std::path::Path,
        theme: &crate::theme::Theme,
        registry: Option<&crate::ipc::ClientRegistry>,
    ) {
        let sdr_white_nits = self.config.theme.sdr_white_nits;
        let json = theme_json(wallpaper_path, theme, sdr_white_nits);

        if let Err(e) = write_theme_file(&self.config.theme.output_path, &json) {
            tracing::warn!("theme: failed to write {}: {e}", self.config.theme.output_path.display());
        }

        self.theme = Some(theme.clone());

        // Only affects processes started from here on -- see the doc comment
        // on `theme_env` itself.
        self.theme_env = vec![
            ("RUBIX_THEME".to_string(), self.config.theme.output_path.display().to_string()),
            ("RUBIX_BACKGROUND".to_string(), crate::palette::preview_hex(theme.background.abs10k, sdr_white_nits)),
            ("RUBIX_FOREGROUND".to_string(), crate::palette::preview_hex(theme.foreground.abs10k, sdr_white_nits)),
            ("RUBIX_ACCENT".to_string(), crate::palette::preview_hex(theme.accent.abs10k, sdr_white_nits)),
        ];

        // The glow is picked to contrast with the wallpaper rather than to
        // recede into it, so it is the one theme colour that belongs on a
        // border. Cleared rather than left stale when the option is off, so
        // toggling it back to the configured colour takes effect on reload.
        self.theme_border_colors = self.config.theme.apply_to_borders.then(|| {
            // Alpha is the user's, not the theme's: each style's alpha is how
            // that border's strength is dialled in, and replacing it would
            // silently undo that tuning. So each role keeps the alpha of the
            // style it is replacing.
            let themed = |colour: &crate::theme::ThemeColor, alpha: f32| {
                let [r, g, b] =
                    crate::theme::abs10k_to_display_srgb(colour.abs10k, sdr_white_nits);
                smithay::backend::renderer::Color32F::new(r, g, b, alpha)
            };
            (
                themed(&theme.glow, self.config.decoration.active.color.a()),
                themed(&theme.border, self.config.decoration.inactive.color.a()),
            )
        });

        self.last_theme_json = Some(json.clone());
        if let Some(registry) = registry {
            crate::ipc::broadcast_theme_changed(registry, &json);
        }

        // Detached, like `notify_config_problems` below: `on_change` is user
        // config and may be slow, hang, or simply be wrong, and none of that
        // may ever block the compositor thread.
        if let Some(command) = &self.config.theme.on_change {
            spawn_detached_shell(command);
        }
    }

    /// Surface config problems through the configured sink.
    ///
    /// `note_config_problem` has already logged every one of these; this is the
    /// half that reaches someone who is not tailing the journal. `Silent` is
    /// therefore not "no diagnostics" -- it restores exactly the old behavior,
    /// log line and all.
    pub fn report_config_diagnostics(&mut self, problems: Vec<String>) {
        if problems.is_empty() {
            return;
        }
        if self.config.diagnostics.wants_ipc() {
            // Drained by the run-loop callback in main.rs, which owns the client
            // registry. Deliberately does NOT set `ipc_dirty`: cube state did not
            // change, and a config typo should not force a snapshot push.
            self.pending_config_errors.extend_from_slice(&problems);
        }
        if self.config.diagnostics.wants_osd() {
            Self::notify_config_problems(&problems);
        }
    }

    /// Fire a desktop notification for config problems. Best-effort by design.
    ///
    /// `notify-send` may not be installed, and a notification daemon may not be
    /// running -- notably at startup, where the daemon is usually itself in the
    /// `startup` list and so races this. A failure here must never take the
    /// compositor down or block the event loop, hence fire-and-forget.
    fn notify_config_problems(problems: &[String]) {
        const MAX_LINES: usize = 6;
        let shown = problems.len().min(MAX_LINES);
        let mut body = problems[..shown]
            .iter()
            .map(|p| escape_markup(p))
            .collect::<Vec<_>>()
            .join("\n");
        if problems.len() > shown {
            body.push_str(&format!(
                "\n... and {} more (see the log)",
                problems.len() - shown
            ));
        }
        let summary = if problems.len() == 1 {
            "Rubix: config problem".to_string()
        } else {
            format!("Rubix: {} config problems", problems.len())
        };
        // Args are passed directly, never through `sh -c`, so a config value
        // echoed back into the message cannot turn into a shell command.
        let mut notify = std::process::Command::new("notify-send");
        notify
            .arg("--app-name=rubix")
            .arg("--urgency=normal")
            .arg("--icon=dialog-warning")
            .arg(summary)
            .arg(body);
        crate::detach_stdio(&mut notify);
        let spawned = notify.spawn();
        match spawned {
            Ok(mut child) => {
                // Nothing in the compositor handles SIGCHLD, so an unreaped
                // notify-send would sit as a zombie for the life of the session.
                // Rare per event, but it accumulates across an editing session.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => tracing::warn!("could not run notify-send for config problems: {e}"),
        }
    }

    /// Reload device profiles from disk and re-point devices and analog state at them.
    pub(crate) fn reload_device_profiles(&mut self) -> Vec<String> {
        let (profiles, problems) = crate::device_profile::DeviceProfiles::load(crate::config::config_dir().as_deref());
        self.device_profiles = profiles;
        self.rematch_device_profiles();
        // New profiles may declare axes for devices already plugged in, and the
        // points in force came from the old bindings.
        self.reset_analog_points();
        self.analog_rescan();
        problems
    }

    /// Hot-reload keybinds from the user config file. Only the keybind set is
    /// swapped; `visible_columns` is structural (it seeds the monitor's fixed
    /// column slots at startup), so a live change is logged and ignored until a
    /// restart. On a parse failure `Config::reload` returns `None` and the
    /// current binds stay in place (keep-last-good). The swap is live on the
    /// next keypress -- `process_input_event` reads `config.keybinds` fresh each
    /// time, so no re-registration is needed.
    pub fn reload_config(&mut self) {
        crate::cursor::reset_cursor_env();
        let reloaded = Config::reload();
        // Drained here, not inside the `Some` arm: a config that fails to parse
        // outright is the single most important case to surface, and that is
        // exactly the case where `reload` returns None.
        let mut problems = crate::config::take_config_diagnostics();
        let Some(new) = reloaded else {
            self.report_config_diagnostics(problems);
            return;
        };
        if new.visible_columns != self.config.visible_columns {
            tracing::info!(
                "config visible_columns {} -> {} needs a restart to take effect; keeping {}",
                self.config.visible_columns,
                new.visible_columns,
                self.config.visible_columns,
            );
        }
        for o in &new.outputs {
            let old = self.config.outputs.iter().find(|p| p.name == o.name);
            if old.is_some_and(|p| p.visible_columns != o.visible_columns) {
                tracing::info!(
                    "config visible_columns for output {} changed; needs a restart to take effect",
                    o.name,
                );
            }
        }
        let count = new.keybinds.len();
        self.config.keybinds = new.keybinds;
        // In-flight gestures describe bindings that are about to be replaced:
        // drop them (held virtual modifiers let go, nothing fires) before the swap.
        self.gesture_reset();
        self.config.bindings = new.bindings;
        // The new bindings start with no layer active: bring them in line with
        // the surviving manual/automatic state and re-evaluate the matchers.
        self.layers_dirty = true;
        self.layers_sync(true);
        // Held keys keep the target recorded at press time, so swapping the
        // table mid-press cannot strand a key.
        self.config.remap = new.remap;
        problems.extend(self.reload_device_profiles());
        self.config.animation_duration = new.animation_duration;
        if new.stack_animation.stack_switch == crate::config::StackSwitch::None {
            self.stack_anims.clear();
            self.active_flips.clear();
        }
        self.config.stack_animation = new.stack_animation;
        // Gaps are per-frame layout inputs, not structural like visible_columns --
        // safe to swap live. Swapping them is not enough to SEE them, though:
        // the geometry pass only runs when something asks for it, and a repaint
        // redraws the existing rectangles rather than recomputing them. So a
        // gap edit used to sit invisible in the config until an unrelated event
        // -- opening or moving a window -- happened to re-tile. Remembered here
        // and acted on below, once every field is swapped.
        let gaps_changed =
            new.outer_gap != self.config.outer_gap || new.inner_gap != self.config.inner_gap;
        self.config.outer_gap = new.outer_gap;
        self.config.inner_gap = new.inner_gap;
        self.config.outputs = new.outputs;
        self.config.sdr_white_nits = new.sdr_white_nits;
        // Re-seed the live runtime value too (already clamped by resolve()),
        // so a plain config-file edit takes effect immediately without
        // needing a keybind nudge -- matches the gaps' live-swap behavior.
        self.sdr_white_nits = self.config.sdr_white_nits;
        // Decoration is the safest field here to swap live: borders are drawn
        // outside the client rect, so even a width change moves no window and
        // needs no re-layout -- the next frame simply draws a different ring.
        // Covers colors, rules and per-rule luminance in one go.
        self.config.decoration = new.decoration;
        self.config.indicators = new.indicators;
        self.config.stack_indicator = new.stack_indicator;
        self.config.learn = new.learn;
        self.learn_config_reloaded();
        // Only a change in what the cap reserves moves tiled windows; a color
        // or material edit just repaints.
        let bar_reservation_changed = new.bar.reservation_key() != self.config.bar.reservation_key();
        self.config.bar = new.bar;
        self.bar_custom.wanted_for = None;
        self.config.focus_follows_mouse = new.focus_follows_mouse;
        self.config.mouse_follows_focus = new.mouse_follows_focus;
        // Swapped before the report below, so an edit that changes the sink is
        // itself announced through the sink it just asked for.
        self.config.diagnostics = new.diagnostics;
        crate::watchdog::set_secs(new.diagnostics.watchdog_secs);
        // Re-seeded like sdr_white_nits: a config edit wins over a runtime
        // toggle, so saving the file is always the way back to a known state.
        self.focus_follows_mouse = self.config.focus_follows_mouse;
        self.mouse_follows_focus = self.config.mouse_follows_focus;
        // Live like the rest: a changed `screen_off_seconds` (or `enabled`)
        // re-arms the idle timer immediately, computed against the same
        // `last_activity` -- so shortening the timeout below the current idle
        // duration fires it almost immediately rather than waiting a full
        // fresh interval, and disabling it (or setting `0`) cancels outright.
        self.config.idle = new.idle;
        self.rearm_idle_timer();
        // Wallpapers resolve from both `[wallpaper]` and each `[[output]]`, so
        // this runs after both are swapped in. Decode failures join the config
        // problems already collected and go out through the same sink.
        self.config.wallpaper = new.wallpaper;
        // Swapped before `resolve` below, so a `[theme]` edit (including
        // turning it on or off) takes effect on the SAME reload that touches
        // the wallpaper, rather than lagging one edit behind.
        self.config.theme = new.theme;
        self.wallpaper.set_theme_params(self.theme_params());
        self.wallpaper.set_cap_blur(self.config.bar.wants_blur());
        problems.extend(
            self.wallpaper
                .resolve(&self.config.wallpaper, &self.config.outputs, &self.config.decoration),
        );
        // The interval, or the presence of a slideshow at all, may have changed.
        self.rearm_wallpaper_timer();
        tracing::info!("reloaded config: {count} keybinds active");
        // Last, so every field is already swapped and the report goes out through
        // the sink this edit asked for.
        self.report_config_diagnostics(problems);
        // Re-tile only when the geometry inputs actually moved. Unconditional
        // would resize every window on every config save -- including edits
        // that touch nothing geometric, like a colour -- and a resize round-trip
        // is visible churn in clients that redraw on configure.
        if gaps_changed || bar_reservation_changed {
            self.apply_layout();
        }
        // Force a repaint so an sdr_white_nits edit is visible immediately,
        // same reasoning as the keybind path in dispatch_nav below.
        self.nudge_render();
    }

    /// Mint the next synthetic window id. Monotonic, never reused within a run.
    pub fn next_window_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Reconcile the model onto the Space. Runs the pure geometry pass over the
    /// active group's tree, unmaps any owned window that fell out of the visible
    /// set (hiding scrolled-away or rotated-out groups), then for each computed
    /// rectangle pushes position (via `map_element`) and size (via an xdg
    /// configure) onto the live window. Idempotent -- call it after every model
    /// mutation; re-mapping a window at an unchanged rect is a no-op and
    /// `send_pending_configure` only emits when the pending size actually differs.
    /// The `Output` backing the active monitor, if it still exists.
    ///
    /// Used as the fallback when a surface asks for its preferred image
    /// description before it has been mapped and so has no output yet.
    pub(crate) fn active_monitor_output(&self) -> Option<Output> {
        let monitor_id = self.workspace.active_monitor_id();
        self.space
            .outputs()
            .find(|o| o.user_data().get::<MonitorId>().is_some_and(|m| m.0 == monitor_id))
            .cloned()
    }

    pub(crate) fn output_bounds_for(&self, monitor_id: u32) -> Option<Rect> {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| o.user_data().get::<MonitorId>().is_some_and(|m| m.0 == monitor_id))
            .cloned()
        else {
            return None;
        };
        let Some(output_geo) = self.space.output_geometry(&output) else {
            return None;
        };
        // Reserve space for exclusive layer surfaces (e.g. waybar). The layer map
        // computes this during `arrange()` (run on every layer commit); its
        // non-exclusive zone is the output-local rect left over after subtracting
        // each anchored bar's exclusive_zone. Tiling into it keeps windows from
        // overlapping the bar. `zone.loc` carries the top/left inset, so offset
        // it by the output's global position.
        let zone = smithay::desktop::layer_map_for_output(&output).non_exclusive_zone();
        let mut bounds = Rect {
            x: (output_geo.loc.x + zone.loc.x).max(0) as u32,
            y: (output_geo.loc.y + zone.loc.y).max(0) as u32,
            width: zone.size.w.max(0) as u32,
            height: zone.size.h.max(0) as u32,
        };
        // The compositor-drawn cap (src/bar.rs) has no layer surface, so
        // `non_exclusive_zone()` above knows nothing about it -- each Full
        // edge's thickness has to be subtracted by hand, alongside the
        // layer-shell zone rather than instead of it.
        let insets = self.config.bar.insets_for(&output.name());
        bounds = crate::bar_geometry::apply_insets(bounds, insets);
        Some(bounds)
    }
    
    pub fn window_rect(&self, id: u32) -> Option<Rect> {
        let monitor = self.workspace.active_monitor()?;
        let bounds = self.output_bounds_for(monitor.id)?;
        monitor
            .compute_layout(bounds, self.config.outer_gap, self.config.inner_gap)
            .into_iter()
            .find(|(wid, _)| *wid == id)
            .map(|(_, rect)| rect)
    }

    fn ease(t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }

    // Position-only interpolation, signed -- no clamp, no size (tweens carry
    // only a top-left position; size is configured once, up front).
    fn lerp_scale(track: ScaleTrack, t: f32) -> f32 {
        track.from + (track.to - track.from) * t
    }

    fn lerp_pos(from: Pos, to: Pos, t: f32) -> Pos {
        let lerp = |a: i32, b: i32| (a as f32 + (b - a) as f32 * t).round() as i32;
        Pos { x: lerp(from.x, to.x), y: lerp(from.y, to.y) }
    }

    /// Plan the tween set for a transition. PURE -- caller supplies current
    /// on-screen positions (read from Space) and the target layout. `bounds`
    /// gives the off-screen slide distance (height for Scroll, width for
    /// Rotate). Endpoints are signed `Pos` -- an off-screen coordinate above
    /// or left of the origin is a plain negative number, not clamped.
    fn plan_transition(
        current: &HashMap<u32, Pos>,
        targets: &[(u32, Rect)],
        transition: Transition,
        bounds: Rect,
        now: Instant,
    ) -> HashMap<u32, Tween> {
        let targets_map: HashMap<u32, Pos> = targets
            .iter()
            .map(|(id, r)| (*id, Pos { x: r.x as i32, y: r.y as i32 }))
            .collect();
        let mut tweens: HashMap<u32, Tween> = HashMap::new();

        // Enter: in targets only
        for &(id, rect) in targets {
            if !current.contains_key(&id) {
                let target = Pos { x: rect.x as i32, y: rect.y as i32 };
                let from = Self::enter_from(transition, target, bounds);
                let scale = matches!(transition, Transition::Reveal)
                    .then_some(ScaleTrack { from: 0.0, to: 1.0 });
                tweens.insert(id, Tween { kind: TweenKind::Enter, from, to: target, start: now, ghost: None, scale });
            }
        }

        // Leave: in current only
        for (&id, &cur) in current {
            if !targets_map.contains_key(&id) {
                let to = Self::leave_to(transition, cur, bounds);
                let scale = matches!(transition, Transition::Reveal)
                    .then_some(ScaleTrack { from: 1.0, to: 0.0 });
                tweens.insert(id, Tween { kind: TweenKind::Leave, from: cur, to, start: now, ghost: None, scale });
            }
        }

        // Move: in both. Rotate wraps a window whose straight-across delta is
        // longer than the shorter cross-edge path; Scroll never wraps.
        for (&id, &cur) in current {
            if let Some(&target) = targets_map.get(&id) {
                let tween = match transition {
                    Transition::Rotate { right } => Self::plan_rotate_move(cur, target, right, bounds, now),
                    // Reveal only swaps two groups; every other visible column
                    // holds still, so its windows get a degenerate Move rather
                    // than a scale.
                    Transition::Scroll { .. } | Transition::Reveal => {
                        Tween { kind: TweenKind::Move, from: cur, to: target, start: now, ghost: None, scale: None }
                    }
                };
                tweens.insert(id, tween);
            }
        }

        tweens
    }

    /// Plan a single Rotate Move, detecting a band-wrap. A window wraps iff its
    /// straight-across move opposes the rotation direction (`right`: content
    /// moves right): that is the window carried off one edge and re-entering at
    /// the other. A window moving with the rotation slides straight, and a
    /// zero delta stays put. Direction, not distance, decides, so a 2-column
    /// swap (both deltas exactly width/2) still wraps one window instead of
    /// crossing both through the middle.
    fn plan_rotate_move(orig_from: Pos, orig_to: Pos, right: bool, bounds: Rect, now: Instant) -> Tween {
        let long_delta = orig_to.x - orig_from.x;
        let wraps = if right { long_delta < 0 } else { long_delta > 0 };
        if wraps {
            let wrap_delta = if long_delta > 0 {
                long_delta - bounds.width as i32
            } else {
                long_delta + bounds.width as i32
            };
            // Space-mapped copy enters from the far edge and lands at the real
            // destination -- LOAD-BEARING: this copy must end at `orig_to`
            // because the next transition reads `current` from
            // `space.element_location`, and focus/input hit-testing use the
            // Space location.
            let from = Pos { x: orig_to.x - wrap_delta, y: orig_to.y };
            let to = orig_to;
            // Ghost copy exits off the near edge, starting where the window is now.
            let ghost = Some(GhostTrack {
                from: orig_from,
                to: Pos { x: orig_from.x + wrap_delta, y: orig_from.y },
            });
            Tween { kind: TweenKind::Move, from, to, start: now, ghost, scale: None }
        } else {
            Tween { kind: TweenKind::Move, from: orig_from, to: orig_to, start: now, ghost: None, scale: None }
        }
    }

    /// Off-screen starting position for an Enter tween, by transition kind.
    fn enter_from(transition: Transition, target: Pos, bounds: Rect) -> Pos {
        match transition {
            // down == true (content moves up): enter from BELOW.
            // down == false (content moves down): enter from ABOVE.
            Transition::Scroll { down } => {
                let dy = bounds.height as i32;
                Pos { x: target.x, y: if down { target.y + dy } else { target.y - dy } }
            }
            // Rotating right: entering windows come from off-screen LEFT.
            Transition::Rotate { right } => {
                let dx = bounds.width as i32;
                Pos { x: if right { target.x - dx } else { target.x + dx }, y: target.y }
            }
            // Grows in place: start and end are the same point.
            Transition::Reveal => target,
        }
    }

    /// Off-screen ending position for a Leave tween, by transition kind.
    fn leave_to(transition: Transition, cur: Pos, bounds: Rect) -> Pos {
        match transition {
            // down == true (content moves up): leave to TOP.
            // down == false (content moves down): leave to BOTTOM.
            Transition::Scroll { down } => {
                let dy = bounds.height as i32;
                Pos { x: cur.x, y: if down { cur.y - dy } else { cur.y + dy } }
            }
            // Rotating right: leaving windows exit off-screen RIGHT.
            Transition::Rotate { right } => {
                let dx = bounds.width as i32;
                Pos { x: if right { cur.x + dx } else { cur.x - dx }, y: cur.y }
            }
            // Shrinks in place: start and end are the same point.
            Transition::Reveal => cur,
        }
    }

    /// Settle in-flight tweens so Space is a clean baseline. Leave any windows
    /// still owned in `self.windows` mapped at their final rect; unmapping only
    /// for Leave tweens (windows that fell out of the visible set).
    fn settle_tweens(&mut self) {
        // Lines settle like windows: straight to their final spot, which is what
        // `line_laid` already holds.
        self.line_tweens.clear();
        self.line_draw.clear();
        let done: Vec<u32> = self.animations.keys().copied().collect();
        for id in done {
            if let Some(tween) = self.animations.remove(&id) {
                if let Some(window) = self.windows.get(&id) {
                    match tween.kind {
                        TweenKind::Leave => {
                            self.space.unmap_elem(window);
                        }
                        _ => {
                            place_window(&mut self.space, window, (tween.to.x, tween.to.y));
                        }
                    }
                }
            }
        }
    }

    /// How long until the next border-effect tick, or `None` if no visible
    /// window has a live effect.
    ///
    /// Separate from `step_animations`'s window tweens because the two run at
    /// different rates: a tween wants every vblank, an effect wants its own
    /// `effect_fps`. Driving effects off the vblank would wake the compositor
    /// 165 times a second to produce 24 distinct frames.
    ///
    /// Returns the SHORTEST interval across live effects -- with mixed rates
    /// the fastest one sets the cadence and the slower ones quantise
    /// themselves out via `RingInputs`.
    pub(crate) fn border_tick_interval(
        &self,
        output: &smithay::output::Output,
    ) -> Option<std::time::Duration> {
        if !self.config.decoration.any_effect && !self.border_fx.any_live() {
            return None;
        }
        let mut fastest: Option<u32> = None;
        for (id, window) in &self.windows {
            if self.fullscreen_windows.contains(id) {
                continue;
            }
            // Only windows drawn on this output can want it repainted: the
            // tick used to be global, so every output (the strip included)
            // re-rendered at the effect rate for any animated window anywhere,
            // even ones scrolled out of view.
            if !self.space.outputs_for_element(window).contains(output) {
                continue;
            }
            // Menus and tooltips carry no border, so nothing about them can
            // want an animation tick.
            if self.windows.get(id).is_some_and(is_unmanaged) {
                continue;
            }
            // `covered = 0.0` rather than the real per-output occlusion
            // fraction: that map is built per-output in the render path, and
            // computing it here would duplicate that work just to decide
            // whether to schedule a wakeup at all. The consequence is that a
            // fully-obscured animated window still schedules ticks even
            // though `style_for_window` will refuse to animate it once
            // `covered` is known at draw time -- a cheap wakeup with no
            // resulting damage, not a correctness problem.
            let style = crate::decoration::style_for_window(self, *id, 0.0);
            // A fade or sweep samples at the fx rate whatever the effect does.
            if self.border_fx.is_live(*id) {
                fastest = Some(fastest.map_or(crate::border_fx::FX_HZ as u32, |f| f.max(crate::border_fx::FX_HZ as u32)));
            }
            if !style.effect_animates() {
                continue;
            }
            fastest = Some(fastest.map_or(style.effect_fps, |f| f.max(style.effect_fps)));
        }
        fastest.map(|fps| std::time::Duration::from_secs_f64(1.0 / fps.max(1) as f64))
    }

    /// Advance every active tween one frame. Returns true while any tween is live.
    /// Touches nothing when `self.animations` is empty (otherwise the udev backend
    /// never idles).
    pub fn step_animations(&mut self) -> bool {
        // Cleared FIRST, before the empty-animations guard below: otherwise the
        // last wrap's ghost would leak forever, since the guard returns early
        // on every subsequent idle frame and the list never gets rebuilt.
        self.active_ghosts.clear();
        self.active_scales.clear();
        self.step_border_fx();
        let pulse_live = self.step_feedback_pulse(Instant::now());
        let lines_live = self.step_line_tweens() | self.step_bar() | self.step_stack_anims();
        if self.animations.is_empty() { return pulse_live || lines_live; }
        let duration_secs = self.config.animation_duration.as_secs_f32();
        let now = Instant::now();
        let mut done: Vec<u32> = Vec::new();
        for (id, tween) in self.animations.iter() {
            let t = (now - tween.start).as_secs_f32() / duration_secs;
            let e = Self::ease(t);
            let pos = Self::lerp_pos(tween.from, tween.to, e);
            match tween.scale {
                // Scaling window: kept OUT of the Space for the duration, or
                // render_elements_for_region would draw a second copy at full
                // size underneath the scaled one. Re-mapped on completion below
                // (Enter) or left unmapped for good (Leave).
                Some(track) => {
                    if let Some(window) = self.windows.get(id) {
                        self.space.unmap_elem(window);
                    }
                    self.active_scales.push((*id, pos, Self::lerp_scale(track, e)));
                }
                None => {
                    if let Some(window) = self.windows.get(id) {
                        place_window(&mut self.space, window, (pos.x, pos.y));
                    }
                }
            }
            if let Some(g) = tween.ghost {
                let gpos = Self::lerp_pos(g.from, g.to, e);
                self.active_ghosts.push((*id, gpos));
            }
            if t >= 1.0 { done.push(*id); }
        }
        for id in done {
            if let Some(tween) = self.animations.remove(&id) {
                if let Some(window) = self.windows.get(&id) {
                    match tween.kind {
                        TweenKind::Leave => { self.space.unmap_elem(window); }
                        _ => { place_window(&mut self.space, window, (tween.to.x, tween.to.y)); }
                    }
                }
            }
        }
        !self.animations.is_empty() || pulse_live || lines_live
    }

    /// Advance every stack switch and rebuild `active_flips`. True while any
    /// is still turning. Runs on the same per-output frame clock as the other
    /// tweens: while it returns true the backends keep rendering.
    fn step_stack_anims(&mut self) -> bool {
        self.active_flips.clear();
        if self.stack_anims.is_empty() {
            return false;
        }
        let now = Instant::now();
        let cfg = self.config.stack_animation.clone();
        self.flip_serial = self.flip_serial.wrapping_add(1);
        self.stack_anims.retain(|e| !e.anim.finished(now));
        for entry in &self.stack_anims {
            let x = entry.anim.x_at(now, cfg.easing);
            for face in entry.anim.faces(x) {
                let id = match face.face {
                    crate::stack_anim::Face::A => entry.anim.a,
                    crate::stack_anim::Face::B => entry.anim.b,
                };
                self.active_flips.push(FlipDraw {
                    id,
                    rect: entry.rect,
                    theta: face.theta,
                    pivot: face.pivot,
                    perspective: cfg.perspective,
                    dim: cfg.dim,
                });
            }
        }
        !self.stack_anims.is_empty()
    }

    /// Whether `id` is one of the two windows of a running stack switch.
    pub(crate) fn stack_anim_owns(&self, id: u32) -> bool {
        self.stack_anims.iter().any(|e| e.anim.a == id || e.anim.b == id)
    }

    /// Start, retarget or drop stack-switch animations after `apply_layout`
    /// rebuilt `stack_views`. `old` is the previous pass's views. A stack whose
    /// switch is already running is retargeted rather than given a second
    /// animation. Skipped (so the swap stays instant) when the switch is not a
    /// plain top change: a maximize toggle, a moved rect, a layout transition,
    /// a fullscreen member, or a window whose surface is gone.
    fn plan_stack_switches(&mut self, old: &[crate::stack::StackView]) {
        let cfg = self.config.stack_animation.clone();
        if cfg.stack_switch == crate::config::StackSwitch::None {
            self.stack_anims.clear();
            return;
        }
        let now = Instant::now();
        let views = &self.stack_views;
        self.stack_anims
            .retain(|e| views.iter().any(|v| v.order.contains(&e.anim.a) && v.order.contains(&e.anim.b)));
        let animate_path = self.pending_transition.is_some();
        for view in &self.stack_views {
            if let Some(entry) = self.stack_anims.iter_mut().find(|e| view.order.contains(&e.anim.a)) {
                entry.rect = view.rect;
                if entry.anim.target() != view.top {
                    entry.anim.retarget(view.top, now, cfg.easing, cfg.duration);
                }
                continue;
            }
            if animate_path || view.maximized || view.order.len() < 2 {
                continue;
            }
            let Some(prev) = old.iter().find(|o| {
                o.monitor == view.monitor
                    && o.rect == view.rect
                    && !o.maximized
                    && o.top != view.top
                    && view.order.contains(&o.top)
            }) else {
                continue;
            };
            let shown = |id: u32| {
                self.windows.get(&id).is_some_and(|w| self.space.element_location(w).is_some())
                    && !self.fullscreen_windows.contains(&id)
            };
            if !shown(prev.top) || !self.windows.contains_key(&view.top) || self.fullscreen_windows.contains(&view.top) {
                continue;
            }
            let dir = crate::stack_anim::switch_direction(&view.order, prev.top, view.top);
            self.stack_anims.push(StackAnimEntry {
                anim: crate::stack_anim::StackAnim::new(cfg.stack_switch, prev.top, view.top, dir, now, cfg.duration),
                rect: view.rect,
            });
        }
    }

    /// Give a hidden stack member the stack's rect so a buffer of the right
    /// size is waiting when it is revealed. Same configure as the snap path, and
    /// recorded in `last_configured` so the reveal does not resend it.
    fn configure_hidden_member(&mut self, id: u32, rect: Rect) {
        let Some(window) = self.windows.get(&id).cloned() else { return };
        if self.last_configured.get(&id).is_some_and(|(last, fs)| *last == rect && !*fs) {
            return;
        }
        match window.underlying_surface() {
            WindowSurface::Wayland(toplevel) => {
                toplevel.with_pending_state(|state| {
                    state.size = Some((rect.width as i32, rect.height as i32).into());
                    state.states.set(xdg_toplevel::State::TiledLeft);
                    state.states.set(xdg_toplevel::State::TiledRight);
                    state.states.set(xdg_toplevel::State::TiledTop);
                    state.states.set(xdg_toplevel::State::TiledBottom);
                    state.states.unset(xdg_toplevel::State::Fullscreen);
                });
                toplevel.send_pending_configure();
            }
            WindowSurface::X11(x11) => {
                let _ = x11.configure(Some(Rectangle::new(
                    (rect.x as i32, rect.y as i32).into(),
                    (rect.width as i32, rect.height as i32).into(),
                )));
            }
        }
        self.last_configured.insert(id, (rect, false));
    }

    /// Tick due bar modules and advance their tweens. True while any runs.
    fn step_bar(&mut self) -> bool {
        // Taken out so the runtime can read the rest of the state while it mutates itself.
        let transition = self.bar_transition.take();
        self.refresh_menu_checks();
        if crate::bar_dbusmenu::guarded("polling tray menus", || self.poll_tray_menu()).is_none() {
            self.menu_abort();
        }
        let outputs = self.space.outputs().count();
        if self.bar_custom.wanted_for != Some(outputs) {
            let wanted = crate::bar_custom::wanted_instances(self);
            self.bar_custom.reconcile(&wanted);
            self.bar_custom.wanted_for = Some(outputs);
        }
        let mut runtime = std::mem::take(&mut self.bar_runtime);
        let live = runtime.step_all(self, transition);
        self.bar_runtime = runtime;
        live
    }

    /// The column-line rects the last layout produced for monitor `id`.
    pub(crate) fn line_laid_for(&self, id: u32) -> Option<&HashMap<u32, Rect>> {
        self.line_laid.get(&id)
    }

    /// How long until `output`'s bar modules next need a render with no client
    /// committing, when no timer for that is already pending. The udev render
    /// loop arms one calloop timer from this after each frame.
    pub(crate) fn bar_wake_delay(&mut self, output: &str) -> Option<Duration> {
        self.bar_runtime.wake_delay(output, Instant::now())
    }

    /// Rebuild `line_draw` for this frame and drop finished line tweens. True
    /// while any is live.
    fn step_line_tweens(&mut self) -> bool {
        self.line_draw.clear();
        if self.line_tweens.is_empty() { return false; }
        let duration_secs = self.config.animation_duration.as_secs_f32();
        let now = Instant::now();
        let mut done: Vec<(u32, u32)> = Vec::new();
        let mut draw: Vec<LineDraw> = Vec::new();
        for (&(monitor, code), lt) in self.line_tweens.iter() {
            let t = (now - lt.tween.start).as_secs_f32() / duration_secs;
            let e = Self::ease(t);
            let key = crate::indicators::IndicatorKey::from_line_code(code);
            draw.push(LineDraw { monitor, key, pos: Self::lerp_pos(lt.tween.from, lt.tween.to, e), size: lt.size, ghost: false });
            if let Some(g) = lt.tween.ghost {
                draw.push(LineDraw { monitor, key, pos: Self::lerp_pos(g.from, g.to, e), size: lt.size, ghost: true });
            }
            if t >= 1.0 { done.push((monitor, code)); }
        }
        for k in done {
            self.line_tweens.remove(&k);
        }
        // Finished tweens fall back to the static rect, which is exactly their
        // end position; only still-live ones keep a drawn entry.
        if self.line_tweens.is_empty() {
            draw.clear();
        }
        self.line_draw = draw;
        !self.line_tweens.is_empty()
    }

    /// Plan line tweens for a Rotate on `monitor_id`. PURE over its inputs:
    /// `old` is what was laid out before, `new` what the layout now says. Reuses
    /// `plan_transition`, so lines wrap, enter and leave exactly like windows.
    fn plan_line_tweens(
        old: &HashMap<u32, Rect>,
        new: &HashMap<u32, Rect>,
        transition: Transition,
        bounds: Rect,
        now: Instant,
    ) -> HashMap<u32, LineTween> {
        if !matches!(transition, Transition::Rotate { .. }) {
            return HashMap::new();
        }
        let current: HashMap<u32, Pos> = old.iter().map(|(c, r)| (*c, Pos { x: r.x as i32, y: r.y as i32 })).collect();
        let mut targets: Vec<(u32, Rect)> = new.iter().map(|(c, r)| (*c, *r)).collect();
        targets.sort_by_key(|(c, _)| *c);
        Self::plan_transition(&current, &targets, transition, bounds, now)
            .into_iter()
            .map(|(code, tween)| {
                let r = new.get(&code).or_else(|| old.get(&code)).copied().unwrap_or(Rect { x: 0, y: 0, width: 1, height: 1 });
                (code, LineTween { tween, size: (r.width, r.height) })
            })
            .collect()
    }

    /// Drops the pulse once expired; true while it is still live.
    fn step_feedback_pulse(&mut self, now: Instant) -> bool {
        match &self.feedback_pulse {
            Some(p) if p.is_active(now) => true,
            Some(_) => {
                self.feedback_pulse = None;
                false
            }
            None => false,
        }
    }

    /// Insert `id` into the active monitor's grid by splitting the focused
    /// window -- the same rule new windows follow in `xdg_shell::new_toplevel`
    /// and `xwayland::map_window_request`.
    pub(crate) fn insert_into_grid(&mut self, id: u32) {
        let focused_id = self.focused_window_id();
        let direction = focused_id
            .and_then(|fid| self.window_rect(fid))
            .map(Rect::longer_axis)
            .unwrap_or(SplitDirection::Horizontal);
        if let Some(monitor) = self.workspace.active_monitor_mut() {
            monitor.add_window(direction, id, focused_id.unwrap_or(0));
        }
    }

    /// Enter or leave exclusive fullscreen for `id`.
    ///
    /// A fullscreen window LEAVES the tiling grid rather than keeping a slot
    /// that `compute_layout` keeps filling. Holding a slot meant the window only
    /// stopped being drawn once its entire column scrolled off screen, which
    /// never happens when every column already fits -- navigating away from a
    /// game did nothing. Out of the grid the remaining windows reflow into the
    /// whole layout, and `apply_layout` becomes the only thing deciding whether
    /// the fullscreen window is on screen.
    ///
    /// Re-insertion splits the focused window, so a window does not necessarily
    /// return to the slot it left; restoring exactly needs an insert-at-slot API
    /// the model doesn't have yet.
    /// Ask a window to close, the polite way for each shell.
    ///
    /// This is a request, not a teardown: the client decides (it may put up a
    /// "save changes?" dialog and never close). Rubix's own bookkeeping is
    /// driven by the resulting unmap, not from here.
    pub(crate) fn close_window(&mut self, id: u32) {
        let Some(window) = self.windows.get(&id) else { return };
        match window.underlying_surface() {
            WindowSurface::Wayland(toplevel) => toplevel.send_close(),
            WindowSurface::X11(x11) => {
                let _ = x11.close();
            }
        }
    }

    pub fn set_window_fullscreen(&mut self, id: u32, fullscreen: bool) {
        self.set_window_fullscreen_on(id, fullscreen, None, None);
    }

    /// As `set_window_fullscreen`, with what the client said about which
    /// monitor it wants: an output name (xdg `set_fullscreen(output)`) and/or
    /// the rect it last asked for (X11). Both are ignored when leaving
    /// fullscreen. See `select_fullscreen_output` for the resolution order.
    pub(crate) fn set_window_fullscreen_on(
        &mut self,
        id: u32,
        fullscreen: bool,
        hint: Option<&str>,
        requested: Option<Rectangle<i32, Logical>>,
    ) {
        if fullscreen {
            let output = self.resolve_fullscreen_output(id, hint, requested);
            if !self.fullscreen_windows.insert(id) {
                // Already fullscreen: only an explicit hint moves it.
                if (hint.is_some() || requested.is_some())
                    && let Some(name) = output
                {
                    self.place_fullscreen(id, name);
                }
                return;
            }
            if let Some(name) = output {
                self.place_fullscreen(id, name);
            }
            // A destroyed window may have been on any monitor, and
            // `remove_window` is id-based and a no-op when absent.
            for monitor in &mut self.workspace.monitors {
                let _ = monitor.remove_window(id);
            }
        } else {
            if !self.fullscreen_windows.remove(&id) {
                return;
            }
            self.fullscreen_outputs.remove(&id);
            // The request described where the game wanted to be fullscreen; a
            // later compositor-initiated fullscreen must not replay it.
            if let Some(WindowSurface::X11(x11)) = self.windows.get(&id).map(|w| w.underlying_surface()) {
                self.x11_requested_geometry.remove(&x11.window_id());
            }
            self.insert_into_grid(id);
        }
        // `idle_timer_delay` reads `fullscreen_windows`, so entering
        // fullscreen must cancel a pending blank immediately (not wait for
        // the next unrelated input event to re-evaluate it), and leaving
        // fullscreen must re-arm one on the same terms as any other activity.
        self.rearm_idle_timer();
    }

    /// A client asking for fullscreen is user intent (a game launching from a
    /// launcher on the same monitor): take focus so the per-output visibility
    /// rule doesn't hide it behind whatever held focus there. If focus didn't
    /// resolve (X11 `wl_surface` not associated yet), leave the intent for
    /// `surface_associated`, as the map path does.
    pub(crate) fn focus_fullscreen_requester(&mut self, id: u32) {
        self.focus_by_id(id);
        if self.focused_window_id() != Some(id) {
            self.pending_x11_focus = Some(id);
        }
    }

    /// Record `id` as owning the output called `name`, stamped as the most
    /// recent fullscreen window.
    pub(crate) fn place_fullscreen(&mut self, id: u32, name: String) {
        self.fullscreen_stamp += 1;
        self.fullscreen_outputs.insert(id, FullscreenPlacement { output: name, stamp: self.fullscreen_stamp });
    }

    pub(crate) fn output_geometries(&self) -> Vec<(String, Rectangle<i32, Logical>)> {
        self.space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o).map(|geo| (o.name(), geo)))
            .collect()
    }

    /// Name of the output a window going fullscreen should own; see
    /// `select_fullscreen_output`. `None` only when there are no outputs.
    pub(crate) fn resolve_fullscreen_output(
        &self,
        id: u32,
        hint: Option<&str>,
        requested: Option<Rectangle<i32, Logical>>,
    ) -> Option<String> {
        let location = self.windows.get(&id).and_then(|w| self.space.element_location(w));
        let active = self.active_monitor_output().map(|o| o.name());
        select_fullscreen_output(hint, requested, location, active.as_deref(), &self.output_geometries())
    }

    /// The output a fullscreen window currently owns. Re-resolved through
    /// `select_fullscreen_output` rather than trusted, so an output that has
    /// since disappeared falls back to the window's location, then the active
    /// monitor, then the first output.
    pub(crate) fn fullscreen_output_for(&self, id: u32) -> Option<Output> {
        let stored = self.fullscreen_outputs.get(&id).map(|p| p.output.as_str());
        let name = self.resolve_fullscreen_output(id, stored, None)?;
        self.space.outputs().find(|o| o.name() == name).cloned()
    }

    /// Whether `id` is fullscreen and owns `output`.
    pub(crate) fn is_fullscreen_on(&self, id: u32, output: &Output) -> bool {
        self.fullscreen_windows.contains(&id)
            && self.fullscreen_output_for(id).is_some_and(|o| o.name() == output.name())
    }

    /// The output a window is on: a fullscreen window's owned output, else its
    /// tile's monitor, else wherever it sits in the space.
    fn output_name_of_window(&self, id: u32) -> Option<String> {
        if self.fullscreen_windows.contains(&id) {
            return self.fullscreen_output_for(id).map(|o| o.name());
        }
        self.workspace
            .get_monitor_id_by_window_id(id)
            .and_then(|mid| {
                self.space
                    .outputs()
                    .find(|o| o.user_data().get::<MonitorId>().is_some_and(|m| m.0 == mid))
                    .cloned()
            })
            .or_else(|| {
                let loc = self.windows.get(&id).and_then(|w| self.space.element_location(w))?;
                self.output_at(loc.to_f64())
            })
            .map(|o| o.name())
    }

    /// The fullscreen windows that should be on screen if `focused` holds
    /// keyboard focus. See `visible_fullscreen_ids`.
    pub(crate) fn visible_fullscreen_set(&self, focused: Option<u32>) -> HashSet<u32> {
        let entries: Vec<(u32, String, u64)> = self
            .fullscreen_windows
            .iter()
            .filter(|id| self.windows.contains_key(id))
            .filter_map(|id| {
                let name = self.fullscreen_output_for(*id)?.name();
                let stamp = self.fullscreen_outputs.get(id).map_or(0, |p| p.stamp);
                Some((*id, name, stamp))
            })
            .collect();
        if entries.is_empty() {
            return HashSet::new();
        }
        let focused_output = focused.and_then(|id| self.output_name_of_window(id).map(|name| (id, name)));
        visible_fullscreen_ids(&entries, focused_output.as_ref().map(|(id, name)| (*id, name.as_str())))
    }

    /// Put the focused window into fullscreen, or take it out, on the
    /// compositor's own initiative rather than a client's `fullscreen_request`.
    ///
    /// This is what recovers a game that `reconcile_focus_state` left fullscreen
    /// but hidden after focus moved away: the client never has to ask again, the
    /// compositor just puts it back. A no-op for an `id` the layout no longer
    /// knows about -- a chord can fire against a stale focused id.
    pub(crate) fn toggle_window_fullscreen(&mut self, id: u32) {
        if !self.windows.contains_key(&id) {
            return;
        }
        let was_fullscreen = self.fullscreen_windows.contains(&id);
        self.set_window_fullscreen(id, !was_fullscreen);
        self.apply_layout();
        self.ipc_dirty = true;
    }

    /// Flip the effects lock on one window: forces full opacity with no
    /// backdrop blur/refraction (see `DecorationConfig::style_for`) and makes
    /// it matchable by border rules for a distinct border, until toggled off
    /// again or the window is destroyed (see `remove_window_by_id`).
    ///
    /// Purely a decoration change -- no geometry moves, so `apply_layout`
    /// would be a no-op here. `nudge_render` is the actual redraw trigger: it
    /// schedules an immediate render pass, which re-resolves every window's
    /// style (picking up the new lock state) and, because the border ring
    /// cache compares resolved style inputs frame to frame (see
    /// `decoration::RING_CACHE`), rebuilds and damages the ring the moment
    /// something about it actually changed.
    pub(crate) fn toggle_window_effects_lock(&mut self, id: u32) {
        if !self.effects_locked_windows.remove(&id) {
            self.effects_locked_windows.insert(id);
        }
        self.ipc_dirty = true;
        self.nudge_render();
    }

    /// Maximize the focused window's group to the monitor's work area, or
    /// restore it if it already is.
    ///
    /// A temporary stack, not tree surgery: every window of the group is handed
    /// the work-area rect by `apply_layout` and the focused one is on top, so
    /// releasing is just clearing state. An earlier sketch *promoted* the window
    /// to the front of its split tree, which mutates the layout permanently --
    /// un-maximizing would leave it sitting in its new position.
    pub fn toggle_maximize(&mut self) {
        if self.maximized.window().is_some() {
            self.release_maximize();
            self.apply_layout();
            self.ipc_dirty = true;
            return;
        }
        let Some(id) = self.focused_window_id() else {
            return;
        };
        self.set_maximized(id);
    }

    /// Maximize `id`'s group, unless `id` is fullscreen or not in the grid.
    pub(crate) fn set_maximized(&mut self, id: u32) {
        // Fullscreen already owns the whole output; maximizing under it would be
        // a no-op the user can't see, and un-maximizing later would look random.
        if self.fullscreen_windows.contains(&id) {
            return;
        }
        let group = self.group_window_ids(id);
        if group.is_empty() {
            return;
        }
        if self.maximized.window().is_some() {
            self.release_maximize();
        }
        let was_stacked = self.stacked.iter().any(|set| set.contains(&id));
        if !was_stacked {
            self.stacked.push(group.into_iter().collect());
        }
        self.maximized = MaximizeState::Active { window: id, was_stacked };
        self.apply_layout();
        self.ipc_dirty = true;
    }

    /// End a maximize, removing only its temporary stack. The caller re-lays out.
    pub(crate) fn release_maximize(&mut self) {
        let MaximizeState::Active { window, was_stacked } = self.maximized else {
            return;
        };
        self.maximized = MaximizeState::None;
        if !was_stacked {
            self.stacked.retain(|set| !set.contains(&window));
        }
    }

    /// Stack the focused window's group, or unstack it. During a maximize this
    /// decides what the group returns to when the maximize releases.
    pub fn toggle_stack(&mut self) {
        let Some(id) = self.focused_window_id() else {
            return;
        };
        if let MaximizeState::Active { window, was_stacked } = self.maximized
            && self.group_window_ids(window).contains(&id)
        {
            self.maximized = MaximizeState::Active { window, was_stacked: !was_stacked };
            self.ipc_dirty = true;
            return;
        }
        if self.stacked.iter().any(|set| set.contains(&id)) {
            self.stacked.retain(|set| !set.contains(&id));
        } else {
            let group = self.group_window_ids(id);
            if group.is_empty() {
                return;
            }
            self.stacked.push(group.into_iter().collect());
        }
        self.apply_layout();
        self.ipc_dirty = true;
    }

    /// The window `StackNext`/`StackPrev` would focus, or `None` when the
    /// focused window is not in a stack or is at its end. This is what the
    /// bindings' fallback chain asks to decide whether the action applies.
    pub(crate) fn stack_neighbor(&self, forward: bool) -> Option<u32> {
        let focused = self.focused_window_id()?;
        let view = self.stack_views.iter().find(|v| v.order.contains(&focused))?;
        crate::stack::stack_step(&view.order, focused, forward)
    }

    /// `stack_neighbor` for the wrapping actions: past either end of the stack it
    /// continues at the other. `None` outside a stack, or in a one-window one.
    pub(crate) fn stack_neighbor_wrapping(&self, forward: bool) -> Option<u32> {
        let focused = self.focused_window_id()?;
        let view = self.stack_views.iter().find(|v| v.order.contains(&focused))?;
        crate::stack::stack_step_wrapping(&view.order, focused, forward)
    }

    /// Whether the stack top shown by the last layout pass no longer matches
    /// who should be on top -- focus moved inside a stack, or its top closed.
    fn stack_top_stale(&self) -> bool {
        self.stack_views.iter().any(|v| {
            crate::stack::stack_top(&v.order, self.focus_history.recent().map(|e| e.id)) != Some(v.top)
        })
    }

    /// Every window sharing the group that holds `id`, including `id` itself.
    ///
    /// Empty when the window is not in the grid at all -- fullscreen windows are
    /// detached from it, so this is also the "not tiled" answer.
    fn group_window_ids(&self, id: u32) -> Vec<u32> {
        for monitor in &self.workspace.monitors {
            let Some((col, row)) = monitor.locate(id) else {
                continue;
            };
            return monitor
                .columns()
                .get(col)
                .and_then(|c| c.groups().get(row))
                .map(|g| g.window_ids())
                .unwrap_or_default();
        }
        Vec::new()
    }

    /// Focus a fullscreen window, cycling if there is more than one.
    ///
    /// Fullscreen windows are outside the grid, so `focus_active_window` -- which
    /// walks active_column -> active_row -> first leaf -- can never land on one.
    /// Without this there is no way back to a game once you navigate off it. The
    /// real answer is a focus-by-id path the launcher can drive; this is the
    /// keyboard escape hatch until that exists.
    pub fn focus_next_fullscreen(&mut self) {
        let mut ids: Vec<u32> = self
            .fullscreen_windows
            .iter()
            .copied()
            .filter(|id| self.windows.contains_key(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        // Sorted so "next" is stable across calls -- HashSet iteration order is
        // not, and cycling that would revisit windows at random.
        ids.sort_unstable();

        let current = self.focused_window_id();
        let next = current
            .and_then(|cur| ids.iter().position(|id| *id == cur))
            .map(|pos| ids[(pos + 1) % ids.len()])
            .unwrap_or(ids[0]);
        self.focus_by_id(next);
    }

    /// Whether the currently keyboard-focused window is fullscreen and the
    /// pointer is on its output.
    ///
    /// Thin wrapper over `fullscreen_veto` -- see there for why the predicate
    /// itself is a free function.
    pub(crate) fn focused_window_is_fullscreen(&self, pointer: Point<f64, Logical>) -> bool {
        if self.fullscreen_windows.is_empty() {
            return false;
        }
        let focused = self.focused_window_id();
        let focused_output = focused.and_then(|id| self.output_name_of_window(id));
        let pointer_output = self.output_at(pointer).map(|o| o.name());
        fullscreen_veto(&self.fullscreen_windows, focused, focused_output.as_deref(), pointer_output.as_deref())
    }

    /// Give keyboard focus to the window now under the pointer, if
    /// focus-follows-mouse is on and nothing vetoes it.
    ///
    /// Driven from pointer *motion* only, never from a window arriving under a
    /// stationary cursor -- matching sway, and avoiding focus lurching around
    /// on its own during a rotate animation.
    pub(crate) fn focus_follows_pointer(&mut self, pos: Point<f64, Logical>) {
        if !self.focus_follows_mouse {
            return;
        }
        // A grab owns the pointer for the length of a drag or resize; moving
        // focus mid-drag pulls the grab out from under itself.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            return;
        }
        // Suspended only while the *focused* window is fullscreen: a hover must
        // not pull keyboard focus out of a fullscreen window the user is
        // actually in (a game with a captured pointer). A backgrounded
        // fullscreen window no longer needs this protection -- it stays
        // fullscreen but hidden since focus loss no longer un-fullscreens it.
        if self.focused_window_is_fullscreen(pos) {
            return;
        }
        // `element_under` only sees space elements, i.e. real toplevels, so
        // layer-shell surfaces are structurally excluded: hovering the bar or
        // rofi must never take the keyboard away from them.
        let Some(id) = self.window_id_at(pos) else { return };
        if self.focused_window_id() == Some(id) {
            return;
        }
        // Focus without raising: hover is not a gesture at the window, so it
        // must not reorder the stack. See focus_by_id_without_raising.
        self.focus_by_id_without_raising(id);
        self.ipc_dirty = true;
    }

    /// Move the pointer to the centre of the focused window, if
    /// mouse-follows-focus is on and nothing vetoes it.
    ///
    /// Called only from the keyboard/IPC focus-change sites, never from
    /// `focus_follows_pointer` itself -- warping in response to a hover would
    /// re-centre the cursor under itself every time it moved, which is not a
    /// feedback loop so much as a cursor that cannot leave the window it is on.
    /// Where a window will come to rest, which is not where the Space says it is.
    ///
    /// `apply_layout` only *plans* a tween; it does not run it. Asked right
    /// after a nav action, `space.element_location` therefore reports where the
    /// window *was* -- or, for a scaling tween, nothing at all, since
    /// `step_animations` unmaps the element from the Space for the duration of
    /// the flight. The tween's destination is the only settled answer.
    pub(crate) fn settled_window_location(&self, id: u32) -> Option<Point<i32, Logical>> {
        self.animations
            .get(&id)
            .map(|tween| Point::<i32, Logical>::from((tween.to.x, tween.to.y)))
            .or_else(|| {
                let window = self.windows.get(&id)?;
                self.space.element_location(window)
            })
    }

    pub(crate) fn warp_pointer_to_focused_window(&mut self, warp: PointerWarp) {
        if !self.mouse_follows_focus || warp == PointerWarp::Stay {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else { return };
        // A grab owns the pointer for the length of a drag or popup; warping
        // mid-grab pulls the grab out from under itself. Same reasoning as the
        // guard in `focus_follows_pointer`.
        if pointer.is_grabbed() {
            return;
        }
        let Some(id) = self.focused_window_id() else { return };
        let Some(window) = self.windows.get(&id) else { return };
        // A game holding a pointer lock or confinement must never be
        // teleported out from under itself.
        if let Some(surface) = window.wl_surface() {
            let locked = with_pointer_constraint(&surface, &pointer, |constraint| {
                constraint.is_some_and(|c| c.is_active())
            });
            if locked {
                return;
            }
        }

        let Some(loc) = self.settled_window_location(id) else { return };
        let size = window.geometry().size;
        let window_rect = Rectangle::new(loc, size);

        let outputs: Vec<Rectangle<i32, Logical>> =
            self.space.outputs().filter_map(|o| self.space.output_geometry(o)).collect();

        let Some(raw_target) = mouse_follows_focus_target(window_rect, &outputs, self.pointer_location) else {
            return;
        };
        let target = self.clamp_to_outputs(raw_target);

        self.pointer_location = target;
        let under = self.surface_under(target);
        let time = smithay::utils::Clock::<smithay::utils::Monotonic>::new().now().as_millis();
        pointer.motion(
            self,
            under,
            &smithay::input::pointer::MotionEvent {
                location: target,
                serial: smithay::utils::SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
    }

    /// The window under a point, as a Rubix id. Resolved through the Space so
    /// subsurfaces and popups map to their owning toplevel.
    ///
    /// Override-redirect X11 windows -- menus, tooltips, comboboxes -- answer
    /// `None`. This is a *focus* question, and an OR window is not a focusable
    /// entity: it is the X11 equivalent of an xdg popup, which reaches this
    /// function folded into its parent rather than as an id of its own. Taking
    /// focus for one is self-defeating, since the toplevel that owns the menu
    /// then reads as unfocused and dismisses it -- Steam's dropdowns vanishing
    /// the moment they were clicked. Pointer events are unaffected: they follow
    /// `surface_under`, which still resolves the OR surface directly.
    pub(crate) fn window_id_at(&self, pos: Point<f64, Logical>) -> Option<u32> {
        let (window, _) = self.space.element_under(pos)?;
        if is_unmanaged(window) {
            return None;
        }
        self.window_id_for_window(window)
    }

    /// Deactivate the pointer constraint on every window except `keep`.
    ///
    /// The protocol releases a constraint when its surface loses *pointer* focus,
    /// but a locked pointer cannot move, so pointer focus never changes on its
    /// own: navigate away from a game that holds a lock and the cursor stays
    /// frozen on it forever. Keyboard focus moving off the window is the signal
    /// we actually get, so the release is driven from there.
    pub(crate) fn release_pointer_constraints(&mut self, keep: Option<u32>) {
        let Some(pointer) = self.seat.get_pointer() else { return };
        let surfaces: Vec<WlSurface> = self
            .windows
            .iter()
            .filter(|(id, _)| Some(**id) != keep)
            .filter_map(|(_, window)| window.wl_surface().map(|s| s.into_owned()))
            .collect();

        for surface in surfaces {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                if let Some(constraint) = constraint {
                    if constraint.is_active() {
                        constraint.deactivate();
                    }
                }
            });
        }
    }

    /// Reconcile focus-dependent window state after keyboard focus moves.
    ///
    /// Maximize releases when focus leaves its group. Fullscreen does not release on focus change, for
    /// either client type: a window that loses focus while fullscreen stays
    /// fullscreen and is merely hidden (it gets no rect from `apply_layout`), so
    /// `FocusFullscreen` and `ToggleFullscreen` can bring it back and direct
    /// scanout resumes on the next frame. A hidden Wayland toplevel leaves the
    /// `Space` and so stops receiving frame callbacks on its own, which is why
    /// no X11-style iconify is needed on that path.
    pub(crate) fn reconcile_focus_state(&mut self) {
        let focused = self.focused_window_id();
        let mut dirty = false;

        self.release_pointer_constraints(focused);

        if let Some(anchor) = self.maximized.window()
            && !crate::stack::maximize_survives(&self.group_window_ids(anchor), focused)
        {
            self.release_maximize();
            dirty = true;
        }
        // The window on top of a stack is the one focus last touched, so a focus
        // move inside a stack (or its top closing) changes what should show.
        if self.stack_top_stale() {
            dirty = true;
        }

        if dirty {
            self.apply_layout();
            self.ipc_dirty = true;
        }
    }

    /// Tell X11 clients whether the grid is currently showing them.
    ///
    /// An X11 client will not accept being un-fullscreened: drop
    /// `_NET_WM_STATE_FULLSCREEN` and a game sets it straight back (Against the
    /// Storm re-asserted ~3s later, taking the output with it). `WM_STATE =
    /// IconicState` is a state it will respect, because the correct response to
    /// being minimized is to stop rather than to argue. Hiding it is done by
    /// unmapping the frame ourselves rather than by asking the client to iconify
    /// itself: a client that reads IconicState and unmaps its own window in
    /// response is treated as withdrawn, and a withdrawn window cannot be
    /// recovered.
    ///
    /// Driven by visibility rather than by the nav paths, since the grid hides
    /// windows several ways -- scrolling past `visible_columns`, a non-active
    /// row, a new window displacing one -- and all of them owe the client the
    /// same notification.
    fn sync_x11_iconic(&mut self, visible: &HashSet<u32>) {
        // `self.iconified` tracks what each client was last told, so a layout
        // pass that changes nothing doesn't spray redundant property writes.
        let mut changed: Vec<(u32, bool)> = Vec::new();
        let pending_x11_focus = self.pending_x11_focus;
        for (id, window) in &self.windows {
            if let WindowSurface::X11(x11) = window.underlying_surface() {
                // Override-redirect windows own their own geometry and never
                // appear in `targets`, so a visibility diff would read as
                // "always hidden" and try to iconify a menu or tooltip. They
                // also have no frame to unmap -- `set_mapped` rejects them
                // outright.
                if is_unmanaged_x11(x11) {
                    continue;
                }
                // A window that maps already fullscreen is focused before its
                // `wl_surface` is associated (see `pending_x11_focus`'s doc
                // comment), so the focus does not resolve yet and this pass
                // would otherwise see it as unfocused and hide it. Iconifying
                // here unmaps its frame, the client reads that as a withdraw
                // and unmaps itself, and `surface_associated` never gets the
                // chance to finish the handover -- the window is gone for
                // good. Hold the iconify decision until focus has actually
                // resolved.
                if pending_x11_focus == Some(*id) {
                    continue;
                }
                let hidden = !visible.contains(id);
                if self.iconified.contains(id) != hidden {
                    if hidden {
                        // Unmap the FRAME, then set the property. The frame is
                        // what leaves the screen, and the client's own window is
                        // never unmapped, so XWayland delivers no UnmapNotify
                        // for it. That is the whole point: smithay reads a
                        // client unmap as a withdraw and responds by destroying
                        // the frame and detaching the wl_surface, which strands
                        // the window with nothing left to map back. Setting the
                        // property alone invites exactly that -- a game reads
                        // IconicState, unmaps itself, and is gone for good.
                        //
                        // `set_mapped(false)` writes WithdrawnState, so
                        // `set_hidden` runs second to land WM_STATE on
                        // IconicState. It still writes, because `mapped_onto` is
                        // only cleared by a real UnmapNotify, which this path no
                        // longer provokes.
                        let _ = x11.set_mapped(false);
                        let _ = x11.set_hidden(true);
                    } else {
                        // Clear the property first: `set_mapped` chooses
                        // NormalState vs IconicState by reading
                        // _NET_WM_STATE_HIDDEN back out, so a stale HIDDEN here
                        // would restore the frame still flagged iconic.
                        let _ = x11.set_hidden(false);
                        let _ = x11.set_mapped(true);
                    }
                    changed.push((*id, hidden));
                }
            }
        }

        for (id, hidden) in changed {
            if hidden {
                tracing::info!("window {id} iconified (hidden by layout)");
                self.iconified.insert(id);
            } else {
                self.iconified.remove(&id);
            }
        }
    }

    // Evict a window from every place its id can linger: the tiling model, the
    // registry, the render space, and the fullscreen/iconified sets. Shared by
    // both destroy paths (xdg_shell::toplevel_destroyed, xwayland's
    // remove_x11_window) and the eviction Change 3/Change 4 need, so there is
    // one place that knows the full teardown instead of four that might drift.
    // Deliberately does NOT call `apply_layout`/set `ipc_dirty` -- callers that
    // evict a batch (the Xwayland-crash sweep) need exactly one re-tile for the
    // whole batch, not one per window.
    /// Evicts `id` and does the bookkeeping every destroy path repeats. A caller
    /// skips the re-tile (`relayout = false`) when the window never owned a slot.
    pub(crate) fn finish_window_removed(&mut self, id: u32, relayout: bool) {
        self.remove_window_by_id(id);
        if relayout {
            self.apply_layout();
        }
        self.ipc_dirty = true;
    }

    pub(crate) fn remove_window_by_id(&mut self, id: u32) {
        self.focus_history.remove(id);
        // A window may be on any monitor, not just the active one --
        // remove_window is id-based and a no-op when absent, so sweeping all
        // monitors is safe.
        for monitor in &mut self.workspace.monitors {
            monitor.remove_window(id);
        }
        if let Some(win) = self.windows.remove(&id) {
            self.space.unmap_elem(&win);
        }
        self.forget_window_surface(id);
        self.fullscreen_windows.remove(&id);
        self.fullscreen_outputs.remove(&id);
        self.effects_locked_windows.remove(&id);
        self.iconified.remove(&id);
    }

    /// Sends the tiled/fullscreen size configure for one window. `sync_fullscreen_prop`
    /// also updates `_NET_WM_STATE_FULLSCREEN` on X11 clients (snap path only; the
    /// animate path has never touched it).
    fn configure_window(window: &Window, rect: &Rect, is_fullscreen: bool, sync_fullscreen_prop: bool) {
        match window.underlying_surface() {
            WindowSurface::Wayland(toplevel) => {
                toplevel.with_pending_state(|state| {
                    state.size = Some((rect.width as i32, rect.height as i32).into());
                    if is_fullscreen {
                        state.states.set(xdg_toplevel::State::Fullscreen);
                        state.states.unset(xdg_toplevel::State::TiledLeft);
                        state.states.unset(xdg_toplevel::State::TiledRight);
                        state.states.unset(xdg_toplevel::State::TiledTop);
                        state.states.unset(xdg_toplevel::State::TiledBottom);
                    } else {
                        state.states.set(xdg_toplevel::State::TiledLeft);
                        state.states.set(xdg_toplevel::State::TiledRight);
                        state.states.set(xdg_toplevel::State::TiledTop);
                        state.states.set(xdg_toplevel::State::TiledBottom);
                        state.states.unset(xdg_toplevel::State::Fullscreen);
                    }
                });
                toplevel.send_pending_configure();
            }
            WindowSurface::X11(x11) => {
                // Set before the configure so a client reading the property on the
                // configure event already sees the new value.
                if sync_fullscreen_prop {
                    let _ = x11.set_fullscreen(is_fullscreen);
                }
                // X11 configure carries position AND size in one rect.
                let _ = x11.configure(Some(Rectangle::new(
                    (rect.x as i32, rect.y as i32).into(),
                    (rect.width as i32, rect.height as i32).into(),
                )));
            }
        }
    }

    pub fn apply_layout(&mut self) {
        let mut targets: Vec<(u32, Rect)> = Vec::new();
        let mut new_lines: HashMap<u32, HashMap<u32, Rect>> = HashMap::new();
        let mut bounds_by_monitor: HashMap<u32, Rect> = HashMap::new();
        for monitor in &self.workspace.monitors {
            if let Some(bounds) = self.output_bounds_for(monitor.id) {
                bounds_by_monitor.insert(monitor.id, bounds);
                targets.extend(monitor.compute_layout(bounds, self.config.outer_gap, self.config.inner_gap));
                let lines = crate::indicators::indicator_rects(
                    monitor,
                    monitor.band(),
                    bounds,
                    self.config.outer_gap,
                    self.config.indicators.width,
                );
                new_lines.insert(
                    monitor.id,
                    lines.into_iter().filter_map(|(k, r)| k.line_code().map(|c| (c, r))).collect(),
                );
            }
        }
        let old_lines = std::mem::replace(&mut self.line_laid, new_lines);

        // Stacking: keep every window's grid slot, but hand every member of a
        // stacked group the group's whole rect. Only applies while the group is
        // actually on screen -- one scrolled out of view has no entries to
        // override and stays out of view. A maximize is the same override with
        // the monitor's work area as the rect. Overwriting entries is why none
        // of this disturbs the grid.
        let groups: Vec<(u32, Vec<u32>)> = self
            .workspace
            .monitors
            .iter()
            .flat_map(|m| {
                m.columns().iter().flat_map(move |c| c.groups().iter().map(move |g| (m.id, g.window_ids())))
            })
            .filter(|(_, ids)| !ids.is_empty())
            .collect();
        let group_ids: Vec<Vec<u32>> = groups.iter().map(|(_, ids)| ids.clone()).collect();
        self.stacked = crate::stack::reconcile_stack_sets(&self.stacked, &group_ids);
        let maximized = self.maximized.window();
        let mut stack_views = Vec::new();
        let mut hidden_by_stack: HashSet<u32> = HashSet::new();
        let mut hidden_rects: Vec<(u32, Rect)> = Vec::new();
        for (monitor_id, ids) in &groups {
            if !self.stacked.iter().any(|set| set.contains(&ids[0])) {
                continue;
            }
            let is_maximized = maximized.is_some_and(|w| ids.contains(&w));
            let rect = if is_maximized {
                bounds_by_monitor.get(monitor_id).map(|bounds| {
                    let gap = self.config.outer_gap;
                    Rect {
                        x: bounds.x + gap,
                        y: bounds.y + gap,
                        width: bounds.width.saturating_sub(2 * gap),
                        height: bounds.height.saturating_sub(2 * gap),
                    }
                })
            } else {
                group_bounds(&targets, ids)
            };
            // A group with no entry is off screen.
            let Some(rect) = rect.filter(|_| targets.iter().any(|(tid, _)| ids.contains(tid))) else { continue };
            for entry in targets.iter_mut().filter(|(tid, _)| ids.contains(tid)) {
                entry.1 = rect;
            }
            let top = crate::stack::stack_top(ids, self.focus_history.recent().map(|e| e.id)).unwrap_or(ids[0]);
            for id in crate::stack::hidden_members(ids, top) {
                hidden_by_stack.insert(id);
                hidden_rects.push((id, rect));
            }
            stack_views.push(crate::stack::StackView {
                monitor: *monitor_id,
                rect,
                order: ids.clone(),
                top,
                maximized: is_maximized,
            });
        }
        let old_stack_views = std::mem::replace(&mut self.stack_views, stack_views);
        self.plan_stack_switches(&old_stack_views);

        // Fullscreen windows are OUT of the grid (`set_window_fullscreen`), so
        // `compute_layout` never emits them and their rect comes from here --
        // the full geometry of the output each one owns. Visibility is per
        // output (`visible_fullscreen_ids`): navigating to a tiled window on
        // the SAME output leaves the fullscreen game behind, while focus on
        // another monitor leaves it showing. Anything left out is reported
        // iconic below.
        let mut visible_fullscreen: Vec<u32> = self.visible_fullscreen_set(self.focused_window_id()).into_iter().collect();
        visible_fullscreen.sort_unstable();
        for id in visible_fullscreen {
            let Some(output) = self.fullscreen_output_for(id) else { continue };
            if let Some(bounds) = self.space.output_geometry(&output) {
                let rect = Rect {
                    x: bounds.loc.x as u32,
                    y: bounds.loc.y as u32,
                    width: bounds.size.w as u32,
                    height: bounds.size.h as u32,
                };
                // Normally there is no entry to override, since the window
                // left the grid on going fullscreen. The override still
                // covers the transient case where a client requests
                // fullscreen in the same pass its tiled entry was built.
                if let Some(entry) = targets.iter_mut().find(|(tid, _)| *tid == id) {
                    entry.1 = rect;
                } else {
                    targets.push((id, rect));
                }
            }
        }

        // The non-top members of a stack are not shown at all, the same as a
        // fullscreen window that lost focus: leaving `targets` unmaps them from
        // the Space (no surface, backdrop, border or shadow is drawn, no pointer
        // hit, no frame callbacks) and iconifies X11 clients below.
        targets.retain(|(id, _)| !hidden_by_stack.contains(id));
        // With a switch animation on, hidden members are kept at the stack's
        // size so the one that comes up next has a buffer that already fits.
        if self.config.stack_animation.stack_switch != crate::config::StackSwitch::None {
            for (id, rect) in hidden_rects {
                self.configure_hidden_member(id, rect);
            }
        }

        // Whatever `targets` holds now is exactly what the grid intends to show,
        // on both the snap and the animate path, so this is the one place that
        // knows which X11 clients just became (in)visible.
        let visible: HashSet<u32> = targets.iter().map(|(id, _)| *id).collect();
        self.sync_x11_iconic(&visible);

        let transition = self.pending_transition.take();
        if transition.is_some() {
            self.bar_transition = transition;
        }
        match transition {
            None => {
                // SNAP PATH — byte-for-byte today's behavior.
                // Settle in-flight animations first (safety): for each tween,
                // if Leave -> unmap; else map_element at tween.to. Clear the map.
                self.settle_tweens();

                let stale: Vec<Window> = self
                    .windows
                    .iter()
                    .filter(|(id, _)| !visible.contains(id))
                    .map(|(_, window)| window.clone())
                    .collect();
                for window in stale {
                    self.space.unmap_elem(&window);
                }

                for (id, rect) in targets {
                    let Some(window) = self.windows.get(&id).cloned() else {
                        continue;
                    };

                    let is_fullscreen = self.fullscreen_windows.contains(&id);

                    // Check if geometry or fullscreen state has actually changed since last configure.
                    // This gates redundant configure resends during reflows of unrelated windows,
                    // preventing spurious swapchain recreations that cause flicker during exclusive
                    // fullscreen scanout.
                    let state_changed = self.last_configured.get(&id)
                        .map(|(last_rect, last_fullscreen)| {
                            last_rect != &rect || *last_fullscreen != is_fullscreen
                        })
                        .unwrap_or(true);

                    if state_changed {
                        Self::configure_window(&window, &rect, is_fullscreen, true);
                        self.last_configured.insert(id, (rect.clone(), is_fullscreen));
                    }

                    // `relocate_element` for a window already in the Space:
                    // `map_element` removes and re-appends it, which silently
                    // makes every layout pass a full re-stack in `targets`
                    // order. Menus and tooltips live in the same Space and are
                    // deliberately not in `targets`, so a re-stack buries them
                    // behind the window they belong to. Geometry updates have
                    // no business reordering anything; the explicit
                    // `raise_element` calls below still own stacking.
                    if self.space.element_location(&window).is_some() {
                        self.space.relocate_element(&window, (rect.x as i32, rect.y as i32));
                    } else {
                        self.space.map_element(window, (rect.x as i32, rect.y as i32), false);
                    }
                }
            }
            Some(transition) => {
                // ANIMATE PATH
                // Nav dispatch (the only source of a pending_transition) always
                // mutates the ACTIVE monitor, so the active monitor's bounds are
                // the correct off-screen reference frame for this tween -- not an
                // approximation. If the active monitor has no bound output (or
                // there's no active monitor), settle in-flight tweens and bail,
                // matching the prior no-output early-return.
                let Some(bounds) = self
                    .workspace
                    .active_monitor()
                    .and_then(|m| bounds_by_monitor.get(&m.id).cloned())
                else {
                    self.settle_tweens();
                    return;
                };
                let active_monitor_id = self.workspace.active_monitor().map(|m| m.id);

                // 1. Settle in-flight tweens first so Space is a clean baseline.
                self.settle_tweens();

                // 2. Build current positions from windows still mapped in Space.
                let mut current: HashMap<u32, Pos> = HashMap::new();
                for (id, window) in &self.windows {
                    if let Some(loc) = self.space.element_location(window) {
                        current.insert(*id, Pos { x: loc.x, y: loc.y });
                    }
                }
                // Stack members that just became hidden vanish at once rather
                // than sliding away, and a top taking over from a sibling that
                // was showing swaps in place instead of entering from off
                // screen. A stack entering view as a whole still tweens.
                for view in &self.stack_views {
                    let shown_before = view.order.iter().any(|m| current.contains_key(m));
                    if !shown_before || current.contains_key(&view.top) {
                        continue;
                    }
                    if let Some((_, r)) = targets.iter().find(|(t, _)| *t == view.top) {
                        current.insert(view.top, Pos { x: r.x as i32, y: r.y as i32 });
                    }
                }
                for id in &hidden_by_stack {
                    current.remove(id);
                    if let Some(window) = self.windows.get(id).cloned() {
                        self.space.unmap_elem(&window);
                    }
                }

                // 3. For every target id: send the size configure.
                for (id, rect) in &targets {
                    let Some(window) = self.windows.get(id).cloned() else {
                        continue;
                    };

                    let is_fullscreen = self.fullscreen_windows.contains(id);

                    Self::configure_window(&window, rect, is_fullscreen, false);
                }

                // 4-6. Plan tweens, map enter/move at from-position, store.
                let plan = Self::plan_transition(&current, &targets, transition, bounds, Instant::now());
                for (id, tween) in &plan {
                    if let Some(window) = self.windows.get(id).cloned() {
                        // Scaling tweens are drawn outside the Space for their
                        // whole run, so they must not be mapped here either --
                        // otherwise the window paints once at full size in the
                        // frame between planning and the first step_animations.
                        if tween.scale.is_some() {
                            self.space.unmap_elem(&window);
                            continue;
                        }
                        match tween.kind {
                            TweenKind::Enter | TweenKind::Move => {
                                self.space.map_element(window, (tween.from.x, tween.from.y), false);
                            }
                            TweenKind::Leave => {
                                // Leave it mapped where it is; step_animations unmaps at completion.
                            }
                        }
                    }
                }
                self.animations = plan;

                // Column lines of the active monitor ride the same transition.
                if let Some(mid) = active_monitor_id {
                    let empty = HashMap::new();
                    let line_plan = Self::plan_line_tweens(
                        old_lines.get(&mid).unwrap_or(&empty),
                        self.line_laid.get(&mid).unwrap_or(&empty),
                        transition,
                        bounds,
                        Instant::now(),
                    );
                    self.line_tweens = line_plan.into_iter().map(|(c, lt)| ((mid, c), lt)).collect();
                }
            }
        }

        // A stacked group's members overlap each other (and a maximized one
        // its neighbours' tiles), so stack order decides which one shows.
        // Raising the top one within `Space` puts it above every other toplevel
        // and no higher: layer-shell Top/Overlay (the bar, notifications) are
        // composited from separate lists that always sit in front of space
        // elements, so this cannot paint over them. Raised before fullscreen so
        // that if both somehow apply at once, fullscreen still wins the top slot.
        // A maximized group goes last so it ends up above any other stack.
        let mut tops: Vec<(bool, u32)> = self.stack_views.iter().map(|v| (v.maximized, v.top)).collect();
        tops.sort();
        for (_, id) in tops {
            if let Some(window) = self.windows.get(&id).cloned() {
                self.space.raise_element(&window, false);
            }
        }

        // A fullscreen window must be topmost in the Space stack or a tiled
        // window rendered above it kills primary-plane promotion. Raise after
        // both the SNAP and ANIMATE paths have finished mapping.
        for id in self.fullscreen_windows.iter().copied().collect::<Vec<_>>() {
            if let Some(window) = self.windows.get(&id).cloned() {
                self.space.raise_element(&window, false);
            }
        }
        self.nudge_paced_all();
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

/// Where the pointer should land for a window occupying `window_rect`, given
/// the output layout and where the pointer is now. `None` means "do not warp".
///
/// Whether hover focus must be suppressed: `focused` is fullscreen AND the
/// pointer is on that window's own output.
///
/// Split out of `focus_follows_pointer`'s veto (via `focused_window_is_fullscreen`)
/// as a free function over plain data -- same reason as `mouse_follows_focus_target`
/// below: it is the only part of that veto with a decision in it, and it must
/// be testable without constructing a compositor. Per output because a
/// fullscreen window now owns one monitor rather than the whole desktop:
/// hovering a window on another monitor is an ordinary focus change.
fn fullscreen_veto(
    fullscreen_windows: &HashSet<u32>,
    focused: Option<u32>,
    focused_output: Option<&str>,
    pointer_output: Option<&str>,
) -> bool {
    focused.is_some_and(|id| fullscreen_windows.contains(&id))
        && (focused_output.is_none() || focused_output == pointer_output)
}

/// Which output a window going fullscreen should own, first match wins:
/// the client's named output (xdg `set_fullscreen(output)`), the output holding
/// the centre of the rect it asked for (Wine/Proton parks the window on the
/// target monitor), the output at the window's current location, the active
/// output, then the first output. Names that are not in `outputs` are skipped,
/// so a hot-unplugged head falls through. `None` only when `outputs` is empty.
pub(crate) fn select_fullscreen_output(
    hint: Option<&str>,
    requested: Option<Rectangle<i32, Logical>>,
    location: Option<Point<i32, Logical>>,
    active: Option<&str>,
    outputs: &[(String, Rectangle<i32, Logical>)],
) -> Option<String> {
    let known = |name: &str| outputs.iter().any(|(n, _)| n == name);
    hint.filter(|n| known(n))
        .map(str::to_owned)
        .or_else(|| requested.and_then(|r| output_containing_center(r, outputs)))
        .or_else(|| location.and_then(|p| outputs.iter().find(|(_, g)| g.contains(p)).map(|(n, _)| n.clone())))
        .or_else(|| active.filter(|n| known(n)).map(str::to_owned))
        .or_else(|| outputs.first().map(|(n, _)| n.clone()))
}

/// Where an unplugged output's windows go: the configured primary when it is
/// still connected, else the first remaining output. `None` when nothing
/// remains, in which case the model is left alone.
pub(crate) fn select_migration_target(primary: Option<&str>, remaining: &[String]) -> Option<String> {
    primary
        .filter(|p| remaining.iter().any(|n| n == p))
        .map(str::to_owned)
        .or_else(|| remaining.first().cloned())
}

/// The output whose geometry contains the centre of `rect`, if any.
pub(crate) fn output_containing_center(
    rect: Rectangle<i32, Logical>,
    outputs: &[(String, Rectangle<i32, Logical>)],
) -> Option<String> {
    let centre = Point::<i32, Logical>::from((rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2));
    outputs.iter().find(|(_, g)| g.contains(centre)).map(|(n, _)| n.clone())
}

/// Which fullscreen windows should be on screen. `entries` is
/// `(id, owned output, recency stamp)`; `focused` is the focused window and the
/// output it is on.
///
/// Per output: if the focused window is on that output, only it may show (a
/// fullscreen focused window wins its output; a tiled one hides the fullscreen
/// windows there). Otherwise the most recently stamped fullscreen window wins,
/// ties broken by the higher id so the choice never depends on set order.
/// Focus on a different output never hides anything.
pub(crate) fn visible_fullscreen_ids(entries: &[(u32, String, u64)], focused: Option<(u32, &str)>) -> HashSet<u32> {
    let mut outputs: Vec<&str> = entries.iter().map(|(_, o, _)| o.as_str()).collect();
    outputs.sort_unstable();
    outputs.dedup();
    outputs
        .into_iter()
        .filter_map(|output| {
            let mut here = entries.iter().filter(|(_, o, _)| o == output);
            match focused {
                Some((fid, foutput)) if foutput == output => here.find(|(id, _, _)| *id == fid).map(|(id, _, _)| *id),
                _ => here.max_by_key(|(id, _, stamp)| (*stamp, *id)).map(|(id, _, _)| *id),
            }
        })
        .collect()
}

/// Whether a connector colour-state change may be staged now.
///
/// `since_fullscreen_gone` is how long ago the last exclusive-fullscreen
/// window disappeared from this output, or `None` if one is still up or none
/// has gone recently.
///
/// A fullscreen game releases hundreds of megabytes over the seconds after it
/// exits, and a colour-state change staged into that window forces a swapchain
/// reallocation that can take the EGL context down -- which is exactly what
/// happened on 2026-09-04, via a *manual* HDR toggle eight seconds after the
/// game quit. The gate is therefore on how recently fullscreen went away, not
/// on which code path is asking: a keybind, a config reload and the automatic
/// desktop transition are all equally capable of killing the GPU here.
pub(crate) fn color_state_change_ready(
    since_fullscreen_gone: Option<Duration>,
    settle: Duration,
) -> bool {
    match since_fullscreen_gone {
        Some(elapsed) => elapsed >= settle,
        None => true,
    }
}

/// Whether context-loss recovery should keep retrying.
///
/// A GPU whose `device_added` keeps returning `EINVAL` is not coming back
/// without a reboot; retrying every 5s forever just fills the log and keeps
/// hammering a dead device. Giving up deliberately leaves the session running
/// -- input and IPC do not depend on DRM -- so the user can still exit cleanly.
pub(crate) fn gpu_recovery_exhausted(failures: u32, limit: u32) -> bool {
    failures >= limit
}

/// A free function over plain rectangles, deliberately: it is the only part of
/// mouse-follows-focus with interesting logic, and it must be testable without
/// constructing a compositor.
fn mouse_follows_focus_target(
    window_rect: Rectangle<i32, Logical>,
    outputs: &[Rectangle<i32, Logical>],
    pointer: Point<f64, Logical>,
) -> Option<Point<f64, Logical>> {
    // Already inside: warping here would yank a cursor that was already in the
    // right place, on every rotate that happens to leave it there.
    if window_rect.to_f64().contains(pointer) {
        return None;
    }
    // Under the cube a focused window can be rotated entirely off-screen
    // (see grid_tests.rs::focus_window_alone_can_park_the_cursor_off_screen);
    // warping to a point on no output is nonsense, so pick the visible portion
    // -- the intersection with the largest area -- and skip entirely if there
    // is none.
    let visible = outputs
        .iter()
        .filter_map(|output| window_rect.intersection(*output))
        .max_by_key(|rect| rect.size.w as i64 * rect.size.h as i64)?;
    if visible.size.w <= 0 || visible.size.h <= 0 {
        return None;
    }
    Some(Point::from((
        visible.loc.x as f64 + visible.size.w as f64 / 2.0,
        visible.loc.y as f64 + visible.size.h as f64 / 2.0,
    )))
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// Set the moment the client is disconnected or killed for a protocol
    /// error, before its objects are cleaned up; see `session_lock::LockBook::unlock`.
    pub killed: std::sync::atomic::AtomicBool,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {
        self.killed.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

use smithay::utils::{ClockSource, Monotonic};

/// Pure policy backing `RubixState::any_output_off`: true if any listed
/// output is off. Split out (mirroring `idle_timer_delay` below) so the
/// any/all distinction between wake-on-input and the idle timer's disarm
/// guard is unit-testable without a real udev backend -- see state_tests.rs.
fn any_flag(mut flags: impl Iterator<Item = bool>) -> bool {
    flags.any(|off| off)
}

#[cfg(test)]
fn any_off(statuses: &[(String, bool)]) -> bool {
    any_flag(statuses.iter().map(|(_, off)| *off))
}

/// Pure policy backing `RubixState::all_outputs_off`. Deliberately `false`,
/// not vacuously `true`, on an empty list -- see that method's doc comment.
fn all_flag(flags: impl Iterator<Item = bool>) -> bool {
    let mut seen = false;
    for off in flags {
        if !off {
            return false;
        }
        seen = true;
    }
    seen
}

#[cfg(test)]
fn all_off(statuses: &[(String, bool)]) -> bool {
    all_flag(statuses.iter().map(|(_, off)| *off))
}

/// Pure policy for `RubixState::rearm_idle_timer`: given the current guard
/// conditions and how long it's been since the last activity, how much
/// longer (if any) the idle timer should wait before firing. `None` means
/// stay disarmed. Split out purely so this decision is unit-testable without
/// a real calloop event loop -- see state_tests.rs.
///
/// `fullscreen_active` && `idle.inhibit_when_fullscreen` disarms the same as
/// a real idle-inhibit lock -- see `IdleConfig::inhibit_when_fullscreen`'s
/// doc comment for why a fullscreen window needs this even though it may
/// hold no inhibitor of its own.
fn idle_timer_delay(
    screen_off: bool,
    idle_inhibited: bool,
    fullscreen_active: bool,
    idle: &crate::config::IdleConfig,
    elapsed: std::time::Duration,
) -> Option<std::time::Duration> {
    if screen_off
        || idle_inhibited
        || (fullscreen_active && idle.inhibit_when_fullscreen)
        || !idle.enabled
        || idle.screen_off_seconds == 0
    {
        return None;
    }
    let timeout = std::time::Duration::from_secs(idle.screen_off_seconds);
    Some(timeout.saturating_sub(elapsed))
}

/// Bounding box of every on-screen tile belonging to `ids`.
///
/// This is how the `Group` maximize stage gets its rect, and it reads the
/// already-computed `targets` rather than recomputing the column band. The two
/// are identical by construction: a group's split tree fills its band exactly,
/// because `inner_gap` only carves seams *between* leaves and never insets the
/// outer edge -- so the union of the leaves is the band. Deriving it this way
/// means the stage cannot drift from the gap arithmetic in `compute_layout`,
/// which is fiddly enough that a second copy would eventually disagree.
///
/// `None` when the group has no tiles in `targets`, which is exactly the case
/// where it is scrolled off screen and must not be blown up.
/// True for an X11 surface that is chrome rather than a window: a menu,
/// tooltip, combobox, drag icon or notification.
///
/// Two things put a surface in this class, and a compositor has to honour
/// both. Override-redirect is the explicit one -- the client has told the
/// window manager to keep its hands off. `_NET_WM_WINDOW_TYPE` is the one
/// that is easy to miss: a client may map an ordinary *managed* window and
/// declare it a menu by type alone, which is exactly what Steam's menu-bar
/// dropdowns (Steam, View, Friends, Games, Help) do. Judging by
/// override-redirect alone, those reached the normal toplevel path, took a
/// tile and took focus, and Steam dismissed them on the spot.
///
/// These are tracked in `RubixState::windows` so they render and can be swept
/// on destroy, but they are not windows in any sense the rest of the
/// compositor means. They are the X11 spelling of an xdg popup -- which is
/// never a `Window` at all, only part of the parent's surface tree -- so
/// anywhere that reasons about "the windows the user has", they have to be
/// filtered back out: tiling, focus, decoration, occlusion, iconification,
/// taskbar protocols, screencast sources.
pub(crate) fn is_unmanaged_x11(x11: &X11Surface) -> bool {
    x11.is_override_redirect()
        || matches!(
            x11.window_type(),
            Some(
                WmWindowType::DropdownMenu
                    | WmWindowType::PopupMenu
                    | WmWindowType::Menu
                    | WmWindowType::Tooltip
                    | WmWindowType::Combo
                    | WmWindowType::Dnd
                    | WmWindowType::Notification
            )
        )
}

/// [`is_unmanaged_x11`] for a mapped `Window`. Always false for a Wayland
/// toplevel: an xdg popup never becomes a `Window` in the first place.
pub(crate) fn is_unmanaged(window: &Window) -> bool {
    window.x11_surface().is_some_and(is_unmanaged_x11)
}

pub(crate) fn group_bounds(targets: &[(u32, Rect)], ids: &[u32]) -> Option<Rect> {
    targets
        .iter()
        .filter(|(id, _)| ids.contains(id))
        .fold(None, |acc: Option<Rect>, (_, rect)| {
            Some(match acc {
                None => *rect,
                Some(union) => {
                    let x = union.x.min(rect.x);
                    let y = union.y.min(rect.y);
                    let right = (union.x + union.width).max(rect.x + rect.width);
                    let bottom = (union.y + union.height).max(rect.y + rect.height);
                    Rect { x, y, width: right - x, height: bottom - y }
                }
            })
        })
}

/// Escape the three characters Pango treats as markup.
///
/// Most notification daemons parse the body as Pango markup. Config diagnostics
/// quote the offending value back at the user verbatim, so an unbalanced `<` in a
/// config string would otherwise swallow the rest of the message -- the failure
/// mode being that the notification explaining a typo is itself mangled by it.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Every colour role as hex + `abs10k` + achieved `Lc`, matching exactly what
/// `rubix theme` prints on stdout (see `handle_theme_subcommand` in main.rs)
/// so a file watcher and a CLI invocation agree on one shape.
fn theme_json(wallpaper_path: &std::path::Path, theme: &crate::theme::Theme, sdr_white_nits: f32) -> serde_json::Value {
    let colour = |c: &crate::theme::ThemeColor| {
        serde_json::json!({
            "hex": crate::palette::preview_hex(c.abs10k, sdr_white_nits),
            "abs10k": c.abs10k,
            "lc": c.lc,
        })
    };
    let ansi_names = ["red", "green", "yellow", "blue", "magenta", "cyan"];
    let ansi: serde_json::Map<String, serde_json::Value> =
        ansi_names.iter().zip(theme.ansi.iter()).map(|(name, c)| (name.to_string(), colour(c))).collect();
    serde_json::json!({
        "wallpaper": wallpaper_path.display().to_string(),
        "background": colour(&theme.background),
        "surface": colour(&theme.surface),
        "foreground": colour(&theme.foreground),
        "muted": colour(&theme.muted),
        "accent": colour(&theme.accent),
        "border": colour(&theme.border),
        "glow": colour(&theme.glow),
        "ansi": ansi,
        "effective_background": theme.effective_background,
        "met_targets": theme.met_targets,
    })
}

/// Write `json` to `path` atomically: a temp file in the SAME directory (so
/// the rename stays on one filesystem and is therefore atomic), then
/// `rename` over the final name. A consumer polling or watching `path` never
/// observes a half-written file.
fn write_theme_file(path: &std::path::Path, json: &serde_json::Value) -> std::io::Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "theme output_path has no parent directory",
        ));
    };
    std::fs::create_dir_all(dir)?;
    // PID-suffixed so two rubix processes (or a stale one that never exited)
    // sharing an output_path cannot race each other's temp file.
    let tmp = dir.join(format!(".theme.json.{}.tmp", std::process::id()));
    let write_result = std::fs::write(&tmp, serde_json::to_vec_pretty(json).unwrap_or_default());
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return write_result;
    }
    std::fs::rename(&tmp, path)
}

/// Run a shell command detached, same posture as `notify_config_problems`:
/// never blocks the compositor thread, and the child is reaped on a
/// throwaway thread rather than left as a zombie for the life of the
/// session. `on_change` is user config and may be slow or simply wrong --
/// none of that may ever reach the render loop.
fn spawn_detached_shell(command: &str) {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg(command);
    crate::detach_stdio(&mut cmd);
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("theme: on_change command failed to spawn: {e}"),
    }
}

//! TTY / DRM backend (Track B).
//!
//! Drives the compositor directly on a bare TTY: LibSeat session, udev device
//! discovery, DRM/KMS scanout over GBM buffers, an EGL/GLES context feeding the
//! same `Space` the winit backend renders, libinput input, and VT switching.
//! Structured for N outputs (a per-DRM-node device map, a per-CRTC surface map)
//! but first-light targets a single monitor.
//!
//! ## State threading (why the `Rc<RefCell<UdevData>>`)
//!
//! Unlike the winit backend -- which moves *all* its backend state into a single
//! event-source closure -- the udev backend has several long-lived calloop
//! sources (the libseat session notifier, the udev monitor, and one DRM VBlank
//! source per device) that each need shared mutable access to the *same* backend
//! state (session, GPU manager, per-device backend map). A single moved closure
//! can't serve them all, and genericizing `RubixState<B>` the way anvil does
//! (`AnvilState<UdevData>`) would spill backend bounds through every Wayland
//! delegate in `handlers.rs` -- a rewrite for a payoff we don't need with two
//! backends.
//!
//! Instead the backend state lives behind an `Rc<RefCell<UdevData>>`. Each source
//! closure captures its own clone; the clones keep the allocation alive for the
//! loop's lifetime. Every callback still receives `&mut RubixState` directly
//! (space/seat) *plus* its own `udev.borrow_mut()` -- disjoint
//! allocations, safe to hold at once. This is panic-free only because calloop
//! dispatches sources non-reentrantly and Rubix never renders synchronously from
//! input (render lives solely on the VBlank/Timer path), so two `udev` borrows
//! can never overlap.
//!
//! The compositor logic (device_added, connector_connected, render, frame_finish)
//! is written as free functions taking `(&mut UdevData, &mut RubixState, ...)`
//! rather than methods: they need disjoint mutable borrows of the GPU manager and
//! the per-device map at once (to hold a renderer and a surface simultaneously),
//! which the borrow checker only grants across direct field access.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Buffer as _, Fourcc, Modifier};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::compositor::{FrameError, FrameFlags, PrimaryPlaneElement};
use smithay::backend::drm::{
    Colorspace, ConnectorColorState, DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata,
    DrmEventTime, DrmNode,
    DrmSurface, NodeType,
};
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::damage::{Error as OutputDamageTrackerError, OutputDamageTracker};
use smithay::backend::renderer::element::texture::TextureRenderElement;
use smithay::backend::renderer::element::utils::select_dmabuf_feedback;
use smithay::backend::renderer::utils::{with_renderer_surface_state, DamageBag};
use smithay::backend::renderer::element::{
    Id, Kind, RenderElementPresentationState,
    RenderElementStates, RenderingReason, default_primary_scanout_output_compare,
};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, Uniform};
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::multigpu::{GpuManager, MultiRenderer};
use smithay::backend::renderer::{Bind, ImportDma, Offscreen, Renderer};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent};
use smithay::backend::SwapBuffersError;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback;
use smithay::wayland::presentation::Refresh;
use smithay::desktop::utils::surface_presentation_feedback_flags_from_states;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Buffer as BufferCoords;
use smithay::utils::{Clock, Monotonic, Time};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::desktop::space::SpaceRenderElements;
use smithay::desktop::utils::{
    surface_primary_scanout_output, update_surface_primary_scanout_output, OutputPresentationFeedback,
};
use smithay::desktop::{layer_map_for_output, Space, Window};
use smithay::output::{Mode as WlMode, Output, PhysicalProperties, Subpixel};
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};
use smithay::wayland::seat::WaylandFocus;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, RegistrationToken};
use smithay::reexports::drm::control::{connector, crtc, Device as ControlDevice, ModeTypeFlags};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use smithay::reexports::drm::Device as BaseDrmDevice;
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{
    Buffer as BufferCoord, DeviceFd, Physical, Point, Rectangle, Size, Transform,
};

use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use crate::color_management::{surface_decode_kind, DecodeKind};
use crate::rounding::RoundMode;
use crate::cursor::RubixRenderElement;
use crate::hdr_shaders::{compile_hdr_shaders, sdr_solid_transform, HdrShaders};
use crate::RubixState;

// The four `DrmOutputManager`/`DrmOutput` generics never vary in this backend:
//   A = GbmAllocator<DrmDeviceFd>          (scanout buffer allocator)
//   F = GbmFramebufferExporter<DrmDeviceFd> (turns buffers into DRM framebuffers)
//   U = Option<OutputPresentationFeedback>  (per-frame user data; None for now)
//   G = DrmDeviceFd                         (AsFd for the gbm cursor device)
// Aliasing them here avoids anvil's repetition at every use site.
type RubixDrmOutputManager = DrmOutputManager<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;
type RubixDrmOutput = DrmOutput<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;
/// The multi-GPU renderer, both slots the same GBM/GLES backend. For Rubix's
/// single GPU the render and target node are identical, so this is always the
/// zero-copy `single_renderer` case; the alias keeps the door open for N GPUs.
pub(crate) type RubixRenderer<'a> =
    MultiRenderer<'a, 'a, GbmGlesBackend<GlesRenderer, DrmDeviceFd>, GbmGlesBackend<GlesRenderer, DrmDeviceFd>>;

/// 10-bit-capable formats first, then 8-bit. `initialize_output` walks these in
/// order picking the first the hardware accepts. NVIDIA + others fall back to
/// 8-bit; listing 10-bit first is free future HDR headroom (see roadmap).
const SUPPORTED_FORMATS: &[Fourcc] = &[
    Fourcc::Abgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr8888,
    Fourcc::Argb8888,
];

/// HDR Phase 2's linear intermediate: the offscreen an `hdr = true` output's
/// decode pass renders into before the encode pass scans it back out through
/// [`SUPPORTED_FORMATS`]. Fallback-preference order, mirroring
/// `hdr_offscreen_probe.rs`'s own candidate list (Phase 0 finding: both bind
/// fine on this machine's NVIDIA stack; kept as a fallback for other
/// hardware). **Never a scanout format** -- `SUPPORTED_FORMATS` above stays
/// untouched; this list is the linear intermediate only, bound via
/// `Offscreen::<GlesTexture>::create_buffer`, never handed to
/// `initialize_output`.
const HDR_OFFSCREEN_FORMATS: &[Fourcc] = &[Fourcc::Abgr16161616f, Fourcc::Argb16161616f];

/// Consecutive failed connector colour-state stage attempts allowed for one
/// desired value before `render_surface` gives up and stops retrying every
/// frame (~half a second of frames -- long enough to ride out a transient
/// allocation failure, short enough not to spam). See
/// `SurfaceData::color_state_failures`.
const COLOR_STATE_FAILURE_LIMIT: u32 = 30;

/// How long after an exclusive-fullscreen window disappears a connector
/// colour-state change must wait before it is staged to DRM. The 2026-09-04
/// postmortem's observed gap (a manual HDR toggle) was 8s; this window
/// comfortably exceeds it. See `state::color_state_change_ready`.
const FULLSCREEN_COLOR_SETTLE: Duration = Duration::from_secs(10);

/// Consecutive `device_added` recovery failures allowed for one lost GPU
/// before `render`'s context-loss handler stops rescheduling
/// `schedule_gpu_recovery` and gives up (~50s across `gpu_recovery_backoff`'s
/// curve). See `state::gpu_recovery_exhausted`.
const GPU_RECOVERY_ATTEMPT_LIMIT: u32 = 12;

/// Backend-wide state, shared across calloop sources via `Rc<RefCell<_>>`.
/// `pub(crate)` (and the `gpus`/`primary_gpu` fields below) so `RubixState`'s
/// `DmabufHandler` impl (handlers/dmabuf.rs) can reach the renderer through
/// `RubixState::udev_handle`; the rest stays private to this module.
pub(crate) struct UdevData {
    /// Seat session -- owns the VT, brokers DRM/input device fds.
    session: LibSeatSession,
    /// The primary render GPU. For a single-GPU box this is the only node.
    pub(crate) primary_gpu: DrmNode,
    /// Multi-GPU renderer registry (one node registered per DRM device).
    pub(crate) gpus: GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    /// One entry per DRM device (GPU), keyed by its primary node.
    ///
    /// `pub(crate)` so `color_management.rs`'s `description_for_output` can
    /// walk it read-only to find an output's live `hdr` state.
    pub(crate) backends: HashMap<DrmNode, BackendData>,
    /// Loop handle for inserting per-device VBlank sources and frame timers from
    /// inside the udev/device callbacks.
    loop_handle: LoopHandle<'static, RubixState>,
    /// Whether we currently own the VT. Set false on `PauseSession` (VT switched
    /// away): the DRM device is paused, so rendering would only produce rejected
    /// page-flips. `render` bails while inactive and stops rescheduling; the
    /// `ActivateSession` handler re-kicks the render loop on return.
    active: bool,
    /// Monotonic counter stamped into each `BackendData::generation` at
    /// `device_added`. Lets `recover_from_context_loss` tell "this node's
    /// backend is still the one that lost its context" from "a hotplug
    /// already tore this down and rebuilt it while our recovery timer was
    /// pending" -- the latter is a fresh, working backend and must not be
    /// torn down a second time.
    next_device_generation: u64,
    /// Seat fds whose `Session::close` was deferred because something still
    /// held a clone when `device_removed` ran. Retried by `release_seat_fd`.
    stale_seat_fds: Vec<(PathBuf, DeviceFd)>,
}

/// Per-DRM-device state: the output manager (owns the DRM device + allocator),
/// the connector scanner, and the live per-CRTC surfaces.
pub(crate) struct BackendData {
    /// Manages DRM outputs (scanout, damage, plane assignment) for this device.
    drm_output_manager: RubixDrmOutputManager,
    /// Scans connectors→CRTCs on hotplug/probe.
    drm_scanner: DrmScanner,
    /// Live outputs on this device, keyed by CRTC.
    ///
    /// `pub(crate)` -- see `UdevData::backends`.
    pub(crate) surfaces: HashMap<crtc::Handle, SurfaceData>,
    /// The EGL render node backing this device (== primary_gpu on single-GPU).
    render_node: DrmNode,
    /// calloop token for this device's DRM VBlank source, removed on unplug.
    registration_token: RegistrationToken,
    /// The devnode `device_added` was called with. Exists purely so
    /// `recover_from_context_loss` can replay a full `device_removed` +
    /// `device_added` without re-deriving where this device came from --
    /// nothing else reads it.
    path: PathBuf,
    /// Stamped from `UdevData::next_device_generation` at `device_added`.
    /// See that field's doc comment.
    generation: u64,
    /// The fd the seat session handed out for this device. Held only so
    /// `device_removed` can give it back via `Session::close` once every other
    /// clone is gone; see `release_seat_fd`.
    session_fd: DeviceFd,
}

/// Per-CRTC (per-monitor) state: the smithay `Output`, its global, and the
/// `DrmOutput` we scan out through.
pub(crate) struct SurfaceData {
    /// Whether a flip has completed yet, so the first one is logged.
    presented_once: bool,
    /// The logical output mapped into the space.
    ///
    /// `pub(crate)` -- see `UdevData::backends`.
    pub(crate) output: Output,
    /// Wayland global for the output, destroyed on disconnect.
    global: Option<GlobalId>,
    /// The DRM scanout target (wraps a DrmCompositor internally).
    drm_output: RubixDrmOutput,
    /// Frame interval derived from the mode refresh, for scheduling repaint.
    frame_duration: Duration,
    /// HDR Phase 2: whether this output composites through the linear 16F
    /// pipeline (`render_surface`'s HDR branch). This is the *live* state --
    /// `toggle_hdr` flips it at runtime (gated by `hdr_capable` below) to A/B
    /// HDR vs SDR on the same output without a config-edit + TTY restart.
    ///
    /// `pub(crate)` -- see `UdevData::backends`.
    pub(crate) hdr: bool,
    /// Fixed at `connector_connected` from `OutputConfig::hdr`: whether this
    /// output may ever use HDR. Never changes live -- it's the gate that
    /// keeps `toggle_hdr` from trying to enable HDR on a non-HDR-capable
    /// output (e.g. the HDMI strip).
    hdr_capable: bool,
    /// HDR Phase 2 shader cache. Compiled once (lazily, on this output's
    /// first HDR frame) via `compile_hdr_shaders` and never recompiled.
    /// Cached HERE (per-output) rather than on `UdevData`: `render_surface`
    /// already holds `&mut SurfaceData` exclusively while `renderer: &mut
    /// RubixRenderer<'_>` only borrows `UdevData::gpus` -- caching on the
    /// whole `UdevData` would need a second live borrow of it alongside the
    /// renderer's, which the caller (`render()`, udev.rs:809-844) can't grant
    /// (the renderer is acquired via `udev_data.gpus...` while `backend`/
    /// `surface` borrow `udev_data.backends` -- disjoint fields, but a bare
    /// `&mut UdevData` here would re-merge them). `None` only until the first
    /// successful compile; `Some` forever after (compile failure is handled
    /// by returning an `Err` from `ensure_hdr_resources` and falling back to
    /// SDR for that frame, WITHOUT caching a failure -- see there).
    hdr_shaders: Option<HdrShaders>,
    /// HDR Phase 2 linear offscreen + its damage tracker, sized to the
    /// output's current mode. Re-created only when the mode size changes
    /// (`ensure_hdr_resources`'s resize check) -- never per frame.
    hdr_offscreen: Option<HdrOffscreen>,
    /// Stable id for the encode element, minted once per surface.
    hdr_encode_id: Id,
    /// Damage accumulated into the offscreen, handed to the encode element so
    /// `render_frame` re-encodes and re-scans-out only what changed.
    hdr_encode_damage: DamageBag<i32, BufferCoords>,
    /// The SDR-white value the offscreen was last composited at.
    ///
    /// Element damage cannot see this. `sdr_white_nits` is a uniform on the
    /// decode shader, so changing it alters every pixel of the offscreen while
    /// leaving every element bit-identical -- the brightness keybind would move
    /// nothing on screen until something else happened to cause damage.
    hdr_last_nits: Option<f32>,
    /// Connector color state currently staged on this output. `render_surface`
    /// is the sole owner: it computes the desired mode each frame and only
    /// touches DRM on a transition, so nothing else may call
    /// `set_hdr_output_properties` / `set_sdr_output_properties` directly.
    /// `None` at bringup so the first frame always applies.
    applied_connector_hdr: Option<bool>,
    /// Whether an exclusive-fullscreen window currently owns this output.
    /// Used only to detect the moment fullscreen goes away, to arm
    /// `fullscreen_gone_at` below.
    applied_connector_fullscreen: bool,
    /// Decode kind of the fullscreen scanout target last frame, to log changes.
    last_fullscreen_kind: Option<DecodeKind>,
    /// When the last exclusive-fullscreen window stopped owning this output.
    /// `None` while one is up, or once the settle window has been consumed.
    /// Colour-state changes are held off until this is `FULLSCREEN_COLOR_SETTLE`
    /// old -- see `state::color_state_change_ready`.
    fullscreen_gone_at: Option<std::time::Instant>,
    /// Whether the last colour-state deferral has already been logged, so the
    /// "holding hdr" message fires once per deferral instead of once per
    /// frame. Cleared whenever a stage is attempted.
    color_state_deferred: bool,
    /// Consecutive failed connector colour-state stages for this surface.
    /// Reset to 0 whenever a stage succeeds or `desired_connector_hdr`
    /// changes. Exists because a failed stage no longer updates
    /// `applied_connector_hdr` (so the next frame retries) and an output
    /// whose driver is refusing allocations would otherwise retry at frame
    /// rate forever.
    color_state_failures: u32,
    /// The `desired_connector_hdr` that `color_state_failures` is counting
    /// against. When the desired value changes, the failure budget resets --
    /// a new intent deserves a fresh set of attempts.
    color_state_failed_for: Option<bool>,
    /// When `render` last ran for this output; paces `nudge_paced` so a client
    /// re-committing from its frame callback cannot spin the pipeline.
    last_render: Instant,
    /// Ongoing run of transient (non-context-loss) render failures on this
    /// output; see `transient_failure_step`.
    transient_failures: Option<TransientStreak>,
    /// When a flip was last queued and not yet acked by its VBlank. The VBlank
    /// renders again by itself, so a content nudge arriving meanwhile is redundant.
    flip_pending_since: Option<Instant>,
    /// The armed `FLIP_WATCHDOG` timer for this output, if any. At most one at a time;
    /// it re-arms itself while a flip is still pending when it fires.
    flip_watchdog: Option<RegistrationToken>,
    /// Consecutive watchdog firings with no completed flip in between. Reset by a VBlank
    /// that acks a frame; reaching `FLIP_STALLS_BEFORE_REBUILD` escalates to a device rebuild.
    flip_stalls: u32,
    /// Authoritative per-output screen power state (Phase 3 -- was a single
    /// `RubixState::screen_off` global in Phase 1, moved here so one output
    /// can be off while another stays lit). `true` = CRTC atomically disabled
    /// (`set_screen_power`'s off path). `RubixState::any_output_off`/
    /// `all_outputs_off` derive their answer by reading this across every
    /// surface rather than tracking a second, independently-mutable copy.
    pub(crate) power_off: bool,
    /// Whether the previous frame's primary-plane scanout attempt promoted
    /// (direct scanout) or fell back to composite. Tracked so the
    /// direct-scanout diagnostic in `render_surface` logs only on change.
    last_scanout_promoted: Option<bool>,
    /// Which window was the fullscreen scanout candidate on the previous frame.
    ///
    /// Paired with `last_scanout_promoted` so the diagnostic fires when the
    /// *candidate* changes too, not only when promotion flips. Without it a
    /// second fullscreen client that fails exactly like the first logs nothing
    /// -- the flag is already `Some(false)` -- and that silence is
    /// indistinguishable from the diagnostic never running at all.
    last_scanout_candidate: Option<u32>,
    /// The two dmabuf feedback objects clients on this output should pick
    /// between (see `select_dmabuf_feedback`): `render_feedback` names only
    /// the primary GPU's render-optimal formats/modifiers; `scanout_feedback`
    /// additionally advertises a `Scanout`-flagged tranche naming the CRTC's
    /// plane formats (intersected with what we can also render, so there's
    /// always a fallback). `None` if building it at bringup failed (e.g. no
    /// renderer for the primary GPU) -- feedback is then simply not sent and
    /// clients fall back to the default global's formats (udev.rs ~495).
    dmabuf_feedback: Option<SurfaceDmabufFeedback>,
    /// The primary plane's raw advertised format set, captured at bringup.
    ///
    /// Deliberately NOT the intersection with render formats that
    /// `get_surface_dmabuf_feedback` builds its tranche from: this exists to
    /// answer "would KMS accept this buffer on the primary plane at all", and
    /// narrowing it first would make a format the plane genuinely supports look
    /// unsupported just because we can't render from it. Diagnostic only --
    /// nothing in the render path reads it.
    primary_plane_formats: FormatSet,
}

/// The pair of dmabuf feedback objects sent to a surface depending on whether
/// its buffer, this frame, ended up being scanned out directly or composited
/// (`select_dmabuf_feedback` decides which). See `get_surface_dmabuf_feedback`.
pub(crate) struct SurfaceDmabufFeedback {
    render_feedback: DmabufFeedback,
    scanout_feedback: DmabufFeedback,
    /// Format count of the `Scanout`-flagged tranche, cached at construction
    /// time (`DmabufFeedback` exposes no public accessor for this) purely
    /// for the Deliverable-3 diagnostic below -- lets a missing/empty
    /// tranche be told apart from a client that just ignored it.
    scanout_format_count: usize,
}

/// Builds the render/scanout feedback pair for one CRTC's surface, mirroring
/// anvil's `get_surface_dmabuf_feedback` (`anvil/src/udev.rs:697-758`).
///
/// Anvil threads a separate `render_node: Option<DrmNode>` because it
/// supports rendering on one GPU and scanning out on another. Rubix has a
/// single primary GPU (`RubixState`/`UdevData::primary_gpu`), so that branch
/// collapses: `all_render_formats` is just the primary GPU's dmabuf formats,
/// and the render-feedback builder needs no secondary preference tranche.
/// `scanout_node` is kept as its own parameter (rather than reusing
/// `primary_gpu`) because it's the CRTC's own device node, which is what the
/// plane-format tranche's fallback-render tranche should be keyed to -- see
/// anvil's `node` argument at the call site.
fn get_surface_dmabuf_feedback(
    primary_gpu: DrmNode,
    scanout_node: DrmNode,
    gpus: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    surface: &DrmSurface,
) -> Option<SurfaceDmabufFeedback> {
    let all_render_formats = gpus.single_renderer(&primary_gpu).ok()?.dmabuf_formats();

    let planes = surface.planes().clone();

    // Limit the scan-out tranche to formats we can also render from, so a
    // render fallback always exists if a given buffer turns out not to be
    // scannable (mirrors anvil's comment at udev.rs:718-721).
    let planes_formats = surface
        .plane_info()
        .formats
        .iter()
        .copied()
        .chain(planes.overlay.into_iter().flat_map(|p| p.formats))
        .collect::<FormatSet>()
        .intersection(&all_render_formats)
        .copied()
        .collect::<FormatSet>();

    let scanout_format_count = planes_formats.iter().count();

    let builder = DmabufFeedbackBuilder::new(primary_gpu.dev_id(), all_render_formats.clone());
    let render_feedback = builder.clone().build().ok()?;

    let scanout_feedback = builder
        .add_preference_tranche(
            surface.device_fd().dev_id().ok()?,
            Some(zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout),
            planes_formats,
        )
        .add_preference_tranche(scanout_node.dev_id(), None, all_render_formats)
        .build()
        .ok()?;

    Some(SurfaceDmabufFeedback {
        render_feedback,
        scanout_feedback,
        scanout_format_count,
    })
}

/// HDR Phase 2's per-output linear intermediate: a 16F `GlesTexture` the
/// decode pass renders into and the encode pass samples back out of, plus
/// the `OutputDamageTracker` that drives the decode pass.
///
/// The encode element originally minted a fresh `Id::new()` every frame, on the
/// reasoning that the offscreen's content is fully re-rendered each frame and a
/// persistent id would make `DrmCompositor` see an unchanged element and report
/// *empty* damage, leaving scanout backbuffers black. That is true only if the
/// element reports no damage of its own -- and it was far more expensive than it
/// looked: a brand-new element every frame fabricates full-output damage, which
/// queues a flip, whose VBlank schedules another render, so the HDR path could
/// never go idle. It cost roughly 4x the GPU of the SDR path on a still desktop.
///
/// It now carries a stable `SurfaceData::hdr_encode_id` plus a real
/// `DamageBag`, so the encode reports exactly what changed and an idle desktop
/// stops compositing. See `encode_pass`.
struct HdrOffscreen {
    texture: GlesTexture,
    /// Buffer-space size the texture was created at (mode.size verbatim --
    /// see `ensure_hdr_resources`'s resize check for why not
    /// `current_transform().transform_size(mode.size)`).
    size: Size<i32, BufferCoord>,
    /// Drives the decode pass (`OutputDamageTracker::new`, `Transform::
    /// Normal`, matching the same physical/untransformed convention the
    /// scene `elements` are already built in -- see `screencopy.rs`'s
    /// `copy_output` for the proven prior art of this exact "re-render into
    /// an offscreen of output size" pattern).
    damage_tracker: OutputDamageTracker,
}

impl HdrOffscreen {
    /// Forget what the offscreen was last known to hold, so the next decode
    /// pass repaints and reports the whole output.
    fn reset_tracker(&mut self) {
        self.damage_tracker = OutputDamageTracker::new(
            Size::<i32, Physical>::from((self.size.w, self.size.h)),
            1.0,
            Transform::Normal,
        );
    }
}

/// Entry point for the TTY/DRM backend. Mirrors `winit::init_winit`'s signature
/// so `main` can dispatch to either behind [`crate::Backend`].
pub fn init_udev(
    event_loop: &mut smithay::reexports::calloop::EventLoop<'static, RubixState>,
    data: &mut RubixState,
) -> Result<(), Box<dyn std::error::Error>> {
    // ---- session ----
    let (session, notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();
    tracing::info!("acquired libseat session on {seat_name}");

    // ---- primary GPU discovery ----
    // Prefer the seat's designated primary GPU, resolved to its render node;
    // fall back to the first enumerable GPU. Panics only if the box has no GPU.
    let primary = primary_gpu(&seat_name)?
        .and_then(|path| {
            DrmNode::from_path(path)
                .ok()?
                .node_with_type(NodeType::Render)?
                .ok()
        })
        .unwrap_or_else(|| {
            all_gpus(&seat_name)
                .expect("failed to enumerate GPUs")
                .into_iter()
                .find_map(|path| DrmNode::from_path(path).ok())
                .expect("no GPU found")
        });
    tracing::info!("primary GPU: {primary}");

    // ---- GPU manager ----
    let gpus = GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High))?;

    let udev = Rc::new(RefCell::new(UdevData {
        session,
        primary_gpu: primary,
        gpus,
        backends: HashMap::new(),
        loop_handle: event_loop.handle(),
        active: true,
        next_device_generation: 0,
        stale_seat_fds: Vec::new(),
    }));

    // Give `RubixState` a handle back into the renderer, so `DmabufHandler::dmabuf_imported`
    // (which fires on `RubixState`, not `UdevData`) can validate imported buffers.
    data.udev_handle = Some(udev.clone());

    // ---- udev device monitor ----
    let udev_backend = UdevBackend::new(&seat_name)?;

    // Enumerate devices already present at startup (the monitor only reports
    // *changes* from here on, not the initial set).
    for (device_id, path) in udev_backend.device_list() {
        if let Ok(node) = DrmNode::from_dev_id(device_id) {
            if let Err(e) = device_added(&udev, data, node, path) {
                tracing::warn!("skipping device {node} ({path:?}): {e}");
            }
        }
    }

    {
        let udev = udev.clone();
        event_loop
            .handle()
            .insert_source(udev_backend, move |event, _, data| match event {
                UdevEvent::Added { device_id, path } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        if let Err(e) = device_added(&udev, data, node, &path) {
                            tracing::warn!("device_added({node}) failed: {e}");
                        }
                    }
                }
                UdevEvent::Changed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        device_changed(&udev, data, node, false);
                    }
                }
                UdevEvent::Removed { device_id } => {
                    if let Ok(node) = DrmNode::from_dev_id(device_id) {
                        device_removed(&udev, data, node);
                    }
                }
            })
            .map_err(|e| format!("failed to register udev source: {e}"))?;
    }

    // ---- libinput ----
    let mut libinput_context = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(
        udev.borrow().session.clone().into(),
    );
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|_| "failed to assign libinput seat")?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let udev_for_input = udev.clone();
    event_loop
        .handle()
        .insert_source(libinput_backend, move |event, _, data| {
            // Filter out the session-add/removed device events smithay surfaces;
            // Rubix's `process_input_event` handles the rest exactly as winit.
            match &event {
                InputEvent::DeviceAdded { device } => {
                    use smithay::reexports::input::{AsRaw, DeviceCapability};
                    data.device_added(crate::devices::NodeInfo {
                        node: device.sysname().to_owned(),
                        // libinput reports the ids as u32; USB ids always fit in 16 bits.
                        vendor: device.id_vendor() as u16,
                        product: device.id_product() as u16,
                        name: device.name().into_owned(),
                        group: crate::devices::usb_group(device.sysname()).unwrap_or(device.device_group().as_raw() as usize as u64),
                        keyboard: device.has_capability(DeviceCapability::Keyboard),
                        pointer: device.has_capability(DeviceCapability::Pointer),
                        typing_keys: crate::devices::has_typing_keys(|k| device.keyboard_has_key(u32::from(k)).unwrap_or(false)),
                        virtual_node: crate::devices::is_virtual_node(device.sysname()),
                    });
                    // A node whose open was deferred until libinput claimed it.
                    data.analog_rescan();
                    return;
                }
                InputEvent::DeviceRemoved { device } => {
                    data.device_removed(device.sysname());
                    return;
                }
                _ => {}
            }
            data.process_input_event(event);
            // A VT-switch chord sets `pending_vt` inside `process_input_event`
            // (it has the xkb state); only the backend owns the session, so we
            // perform the actual switch here. Without this the compositor holds
            // DRM master forever and Ctrl+Alt+Fn is swallowed -- trapping the TTY.
            if let Some(vt) = data.pending_vt.take() {
                tracing::info!("switching to VT {vt}");
                if let Err(e) = udev_for_input.borrow_mut().session.change_vt(vt) {
                    tracing::error!("failed to switch to VT {vt}: {e}");
                }
            }
        })
        .map_err(|e| format!("failed to register libinput source: {e}"))?;

    // ---- session VT-switch notifier ----
    {
        let udev = udev.clone();
        let mut libinput_context = libinput_context;
        event_loop
            .handle()
            .insert_source(notifier, move |event, _, data| match event {
                SessionEvent::PauseSession => {
                    tracing::info!("session paused (VT switched away)");
                    libinput_context.suspend();
                    // Analog nodes are session fds too: hand them back.
                    data.analog_close_all();
                    let mut guard = udev.borrow_mut();
                    guard.active = false;
                    for backend in guard.backends.values_mut() {
                        backend.drm_output_manager.pause();
                    }
                }
                SessionEvent::ActivateSession => {
                    tracing::info!("session activated (VT switched back)");
                    if let Err(e) = libinput_context.resume() {
                        tracing::error!("failed to resume libinput: {e:?}");
                    }
                    data.analog_rescan();
                    let nodes: Vec<(DrmNode, Vec<crtc::Handle>)> = {
                        let mut guard = udev.borrow_mut();
                        guard.active = true;
                        for backend in guard.backends.values_mut() {
                            if let Err(e) = backend.drm_output_manager.lock().activate(false) {
                                tracing::error!("failed to reactivate DRM: {e}");
                            }
                        }
                        guard
                            .backends
                            .iter()
                            .map(|(n, b)| (*n, b.surfaces.keys().copied().collect()))
                            .collect()
                    };
                    // Re-render every surface on the next loop turn.
                    for (node, crtcs) in nodes {
                        for crtc in crtcs {
                            schedule_render(&udev, node, crtc, Duration::ZERO);
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to register session notifier: {e}"))?;
    }

    // ---- analog evdev nodes (libinput ignores axis-only devices) ----
    {
        let mut session = udev.borrow().session.clone();
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
        data.analog_init(Some(Box::new(move |path| session.open(path, flags).ok())));
    }

    // Publish our socket so spawned clients connect to us, not a host compositor.
    // XDG_SESSION_TYPE=wayland steers Chromium/Electron `auto` backend detection
    // onto Wayland -- it keys off the session type, not WAYLAND_DISPLAY, and would
    // otherwise inherit `tty` from the TTY launch and land on XWayland.
    // SAFETY: set once at startup before any client threads exist (see winit).
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &data.socket_name);
        std::env::set_var("XDG_SESSION_TYPE", "wayland");
    }

    tracing::info!("udev backend up ({} device(s))", udev.borrow().backends.len());
    Ok(())
}

/// A DRM device appeared (or was present at startup): open it through the
/// session, build its GBM allocator + DRM output manager, register a VBlank
/// source, then scan its connectors.
fn device_added(
    udev: &Rc<RefCell<UdevData>>,
    data: &mut RubixState,
    node: DrmNode,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut guard = udev.borrow_mut();
    let udev_data = &mut *guard;

    // Open the device fd through the session (so VT-switch can revoke it).
    release_stale_seat_fds(udev_data);
    let opened = udev_data.session.open(
        path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    );
    let session_fd = match opened {
        Ok(fd) => DeviceFd::from(fd),
        // The seat refuses a second open of a device it still counts as ours. When a
        // previous teardown could not give the fd back, that fd is still open and valid:
        // adopt it rather than leave the GPU unrecoverable.
        Err(e) => match udev_data.stale_seat_fds.iter().position(|(p, _)| p == path) {
            Some(i) => {
                tracing::warn!("seat refused to reopen {}: {e}; reusing the fd it still holds", path.display());
                udev_data.stale_seat_fds.swap_remove(i).1
            }
            None => return Err(e.into()),
        },
    };
    let fd = DrmDeviceFd::new(session_fd.clone());

    let (drm, drm_notifier) = DrmDevice::new(fd.clone(), true)?;
    let gbm = GbmDevice::new(fd)?;

    // EGL: find the render node backing this device.
    let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_device = EGLDevice::device_for_display(&egl_display)?;
    let render_node = egl_device
        .try_get_render_node()
        .ok()
        .flatten()
        .unwrap_or(node);
    udev_data.gpus.as_mut().add_node(render_node, gbm.clone())?;

    // Query the render formats from a renderer on this node.
    let render_formats = udev_data
        .gpus
        .single_renderer(&render_node)?
        .as_mut()
        .egl_context()
        .dmabuf_render_formats()
        .clone();

    // Advertise zwp_linux_dmabuf_v1 once, seeded with the primary GPU's render
    // formats, so GPU-accelerated Wayland clients can hand us dmabuf buffers
    // instead of falling back to SHM. Only the primary node's formats are
    // published; secondary GPUs (if any) aren't wired into the dmabuf path yet.
    if data.dmabuf_global.is_none() && render_node == udev_data.primary_gpu {
        // Advertise dmabuf v4 with *default feedback* naming the primary render
        // node as the main device. XWayland (and other feedback-aware clients)
        // read this to discover the GPU and enable glamor/DRI3 -- without it,
        // XWayland reports "dri3 extension not supported" and GPU-accelerated X
        // clients (Chromium/Electron, games) can't create a presentation surface,
        // so they never paint. v3-and-lower clients still receive the format list
        // from the main tranche, so native dmabuf clients are unaffected.
        let feedback = DmabufFeedbackBuilder::new(render_node.dev_id(), render_formats.clone())
            .build()
            .expect("failed to build dmabuf default feedback");
        let global = data
            .dmabuf_state
            .create_global_with_default_feedback::<RubixState>(&data.display_handle, &feedback);
        data.dmabuf_global = Some(global);
        tracing::info!(
            "advertised zwp_linux_dmabuf_v1 with default feedback ({} formats, main device {})",
            render_formats.iter().count(),
            render_node.dev_id(),
        );
    }

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let framebuffer_exporter = GbmFramebufferExporter::new(gbm.clone(), render_node.into());

    let drm_output_manager = DrmOutputManager::new(
        drm,
        allocator,
        framebuffer_exporter,
        Some(gbm),
        SUPPORTED_FORMATS.iter().copied(),
        render_formats,
    );

    // VBlank source for this device. Each flip completion lands here as
    // DrmEvent::VBlank(crtc); we finish the frame and schedule the next.
    let udev_for_vblank = udev.clone();
    let registration_token = udev_data
        .loop_handle
        .insert_source(drm_notifier, move |event, metadata, _data| match event {
            DrmEvent::VBlank(crtc) => {
                frame_finish(&udev_for_vblank, node, crtc, metadata);
            }
            DrmEvent::Error(error) => {
                tracing::error!("DRM error on {node}: {error:?}");
            }
        })
        .map_err(|e| format!("failed to register DRM VBlank source: {e}"))?;

    let generation = udev_data.next_device_generation;
    udev_data.next_device_generation += 1;
    udev_data.backends.insert(
        node,
        BackendData {
            drm_output_manager,
            drm_scanner: DrmScanner::new(),
            surfaces: HashMap::new(),
            render_node,
            registration_token,
            path: path.to_path_buf(),
            generation,
            session_fd,
        },
    );

    drop(guard);
    device_changed(udev, data, node, true);
    Ok(())
}

/// Logs a loop-blocking step that took long enough to be a visible stall, so a
/// freeze reports which phase caused it.
const SLOW_STEP: Duration = Duration::from_millis(50);

fn log_if_slow(what: &str, started: Instant) {
    let elapsed = started.elapsed();
    if elapsed >= SLOW_STEP {
        tracing::info!("slow step: {what} took {} ms", elapsed.as_millis());
    }
}

/// `get_connector` with the forced probe turned off. The scanner always forces
/// one per connector per uevent, which re-reads EDID over DDC; on NVIDIA with
/// the flaky HDMI strip that blocks the whole loop for seconds. The kernel has
/// already re-probed by the time the hotplug uevent reaches us.
struct CachedProbeDevice<'a>(&'a DrmDevice);

impl AsFd for CachedProbeDevice<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl BaseDrmDevice for CachedProbeDevice<'_> {}
impl ControlDevice for CachedProbeDevice<'_> {
    fn get_connector(
        &self,
        handle: connector::Handle,
        _force_probe: bool,
    ) -> std::io::Result<connector::Info> {
        self.0.get_connector(handle, false)
    }
}

/// Re-scan a device's connectors, creating/tearing down outputs to match.
/// `force_probe` is for the first scan of a device, whose connectors the kernel
/// may not have probed yet; later scans follow a hotplug uevent and must not.
fn device_changed(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState, node: DrmNode, force_probe: bool) {
    let scan_start = Instant::now();
    let scan = {
        let mut guard = udev.borrow_mut();
        let Some(backend) = guard.backends.get_mut(&node) else {
            return;
        };
        let device = backend.drm_output_manager.device();
        let result = if force_probe {
            backend.drm_scanner.scan_connectors(device)
        } else {
            backend.drm_scanner.scan_connectors(&CachedProbeDevice(device))
        };
        match result {
            Ok(scan) => scan,
            Err(e) => {
                tracing::warn!("connector scan failed on {node}: {e}");
                return;
            }
        }
    };
    log_if_slow("connector scan", scan_start);

    for event in scan {
        let step_start = Instant::now();
        match event {
            DrmScanEvent::Connected {
                connector,
                crtc: Some(crtc),
            } => {
                connector_connected(udev, data, node, connector, crtc);
                log_if_slow("connector connected handler", step_start);
            }
            DrmScanEvent::Disconnected {
                crtc: Some(crtc), ..
            } => {
                connector_disconnected(udev, data, node, crtc);
                log_if_slow("connector disconnected handler", step_start);
            }
            _ => {}
        }
    }
    log_if_slow("device change total", scan_start);
}

/// A DRM device went away: tear down its outputs, drop it from the renderer, and
/// remove its VBlank source.
fn device_removed(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState, node: DrmNode) {
    let crtcs: Vec<crtc::Handle> = {
        let guard = udev.borrow();
        match guard.backends.get(&node) {
            Some(b) => b.surfaces.keys().copied().collect(),
            None => return,
        }
    };
    for crtc in crtcs {
        connector_disconnected(udev, data, node, crtc);
    }

    let mut guard = udev.borrow_mut();
    let udev_data = &mut *guard;
    if let Some(backend) = udev_data.backends.remove(&node) {
        let render_node = backend.render_node;
        let token = backend.registration_token;
        let session_fd = backend.session_fd.clone();
        let path = backend.path.clone();
        // Drop the DRM/GBM/allocator clones of the fd before trying to hand it
        // back to the seat.
        drop(backend);
        udev_data.gpus.as_mut().remove_node(&render_node);
        // `remove_node` only flags the manager for re-enumeration; the GlesRenderer it
        // enumerated (whose EGLDisplay owns a GbmDevice, hence an fd clone) stays alive in
        // `GpuManager::devices` until something enumerates again. Do it now.
        if let Err(e) = udev_data.gpus.devices() {
            tracing::warn!("failed to drop the renderer for {render_node}: {e}");
        }
        udev_data.loop_handle.remove(token);
        release_seat_fd(udev_data, path, session_fd);
        tracing::info!("removed DRM device {node}");
    }
}

/// Hand a DRM device fd back to the seat session.
///
/// `LibSeatSession::open` records the libseat device in a map keyed by raw fd,
/// and only `Session::close` releases it with seatd/logind -- merely dropping
/// the fd does not. Without this, the seat still considers the device open by
/// this client, so reopening the same path (`device_added` during context-loss
/// recovery) fails with EINVAL until the process restarts.
///
/// `Session::close` needs the sole owner of the fd, so it only runs once every
/// other clone (DrmDevice, GBM, EGL display, renderer) has dropped; otherwise
/// the fd is parked in `stale_seat_fds` and retried.
fn release_seat_fd(udev_data: &mut UdevData, path: PathBuf, fd: DeviceFd) {
    let owned: Result<OwnedFd, DeviceFd> = fd.try_into();
    match owned {
        Ok(owned) => {
            if let Err(e) = udev_data.session.close(owned) {
                tracing::warn!("failed to release DRM device fd to the seat: {e}");
            }
        }
        Err(fd) => {
            tracing::warn!("DRM device fd is still referenced elsewhere; deferring seat release");
            udev_data.stale_seat_fds.push((path, fd));
        }
    }
}

fn release_stale_seat_fds(udev_data: &mut UdevData) {
    for (path, fd) in std::mem::take(&mut udev_data.stale_seat_fds) {
        release_seat_fd(udev_data, path, fd);
    }
}

/// Recover from `SwapBuffersError::ContextLost` on `node` (see `render`'s
/// error arm, which records the request, and the module docs there on why it
/// cannot run inline). Driven by a calloop timer armed once `render`'s
/// `udev.borrow_mut()` guard has dropped -- `device_removed`/`device_added`
/// both borrow it again, so calling them from inside `render` would panic on
/// a double borrow.
///
/// This is a full `device_removed` + `device_added` replay, not a
/// DRM-surfaces-only rebuild: `device_removed` drops `node` from
/// `GpuManager` (`gpus.as_mut().remove_node`), which is what forces the next
/// `single_renderer()`/`renderer()` call on this node to build a fresh EGL
/// context. Rebuilding just the surfaces would re-attach the same dead
/// context and recover nothing.
///
/// Tears down and rebuilds *every* output on this device, including ones
/// that were rendering fine -- a lost EGL context is per-device, not
/// per-CRTC, so there is no finer-grained recovery available.
///
/// Retries up to `GPU_RECOVERY_ATTEMPT_LIMIT` times at the `gpu_recovery_backoff`
/// curve, then gives up and stops rescheduling (see `state::gpu_recovery_exhausted`)
/// -- a device that never comes back would otherwise retry forever, filling the
/// log and hammering a dead device while leaving the user with a black screen
/// and no way out short of the power button. Giving up does not stop the
/// compositor or touch the session: input and IPC do not depend on DRM, so the
/// user can still exit cleanly. A later genuine hotplug still goes through
/// `device_added`/`device_changed` and resets `gpu_recovery_failures`,
/// re-arming recovery.
fn recover_from_context_loss(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState, node: DrmNode) {
    let Some((_, path, recorded_generation)) = data.pending_gpu_recovery.clone() else {
        // Already resolved by an earlier call this episode (shouldn't
        // normally fire twice, but a stray extra timer would land here).
        return;
    };

    // A genuine hotplug can race a pending recovery -- the incident this
    // fixes logged one at the same moment as the context loss. If `node`'s
    // current `BackendData` carries a *different* generation than the one
    // this recovery was recorded against, a hotplug already tore this node
    // down and rebuilt it (via the udev monitor's own `Removed`/`Added`
    // handling, not this function) while the timer was pending -- that
    // backend is fresh and working, so treat this as a no-op rather than
    // tearing it down a second time.
    let superseded = udev
        .borrow()
        .backends
        .get(&node)
        .is_some_and(|backend| backend.generation != recorded_generation);
    if superseded {
        tracing::info!("context-loss recovery for {node} skipped: already rebuilt by a hotplug");
        data.pending_gpu_recovery = None;
        data.gpu_recovery_failures = 0;
        return;
    }

    tracing::info!(
        "recovering {node} from lost EGL context (attempt {})",
        data.gpu_recovery_failures + 1
    );
    device_removed(udev, data, node);
    match device_added(udev, data, node, &path) {
        Ok(()) => {
            tracing::info!("recovered {node} from lost EGL context");
            data.pending_gpu_recovery = None;
            data.gpu_recovery_failures = 0;
        }
        Err(e) => {
            data.gpu_recovery_failures = data.gpu_recovery_failures.saturating_add(1);
            if crate::state::gpu_recovery_exhausted(data.gpu_recovery_failures, GPU_RECOVERY_ATTEMPT_LIMIT) {
                tracing::error!(
                    "context-loss recovery for {node} gave up after {} attempts: {e}. \
                     The GPU is not recoverable without a reboot. The compositor is \
                     still running and input still works -- invoke the RecoverGpu \
                     action (over the IPC socket or a binding) to try again, or press \
                     the key bound to Quit to exit cleanly to a TTY.",
                    data.gpu_recovery_failures,
                );
                // Deliberately no `schedule_gpu_recovery` here: giving up must not
                // stop the compositor, VT-switch, or take any action on its own --
                // it only stops rescheduling. A later real hotplug still goes
                // through `device_added`/`device_changed` and resets
                // `gpu_recovery_failures` above, re-arming recovery.
                data.pending_gpu_recovery = Some((node, path, recorded_generation));
                return;
            }
            let delay = gpu_recovery_backoff(data.gpu_recovery_failures);
            tracing::error!(
                "context-loss recovery for {node} failed: {e} -- retrying in {delay:?} \
                 (attempt {} of {GPU_RECOVERY_ATTEMPT_LIMIT})",
                data.gpu_recovery_failures,
            );
            // Keep the pending record (with its path) alive for the retry --
            // `device_removed` above already dropped `node`'s `BackendData`,
            // so this is the only place left that remembers where to rebuild
            // it from. The generation carried forward is stale (the entry is
            // gone), but harmless: the next call's `superseded` check only
            // matters when a backend for `node` actually exists.
            data.pending_gpu_recovery = Some((node, path, recorded_generation));
            schedule_gpu_recovery(udev, node, delay);
        }
    }
}

/// How long transient render failures may persist before the device is
/// rebuilt anyway.
const TRANSIENT_REBUILD_AFTER: Duration = Duration::from_secs(10);
const TRANSIENT_LOG_EVERY: Duration = Duration::from_secs(5);

/// A run of consecutive transient render failures on one output.
#[derive(Debug, Clone, Copy)]
struct TransientStreak {
    since: Instant,
    last_logged: Instant,
    count: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum TransientVerdict {
    Retry { delay: Duration, log: bool },
    Rebuild,
}

/// Account one more transient failure: retry delay (100ms doubling to 1s), and
/// whether to log it (first of the streak, then every `TRANSIENT_LOG_EVERY`).
/// `Rebuild` once the streak has outlasted `TRANSIENT_REBUILD_AFTER`.
fn transient_failure_step(streak: &mut Option<TransientStreak>, now: Instant) -> TransientVerdict {
    let first = streak.is_none();
    let s = streak.get_or_insert(TransientStreak { since: now, last_logged: now, count: 0 });
    s.count = s.count.saturating_add(1);
    if now.duration_since(s.since) >= TRANSIENT_REBUILD_AFTER {
        return TransientVerdict::Rebuild;
    }
    let log = first || now.duration_since(s.last_logged) >= TRANSIENT_LOG_EVERY;
    if log {
        s.last_logged = now;
    }
    let delay = Duration::from_millis(100u64 << (s.count - 1).min(4)).min(Duration::from_secs(1));
    TransientVerdict::Retry { delay, log }
}

/// `FrameError` -> `SwapBuffersError`, except that buffer allocation / dmabuf
/// export / framebuffer export failures are transient. Smithay maps them to
/// `ContextLost`, but a GBM allocation failing under VRAM pressure leaves the
/// EGL context intact, and a rebuild would only allocate more.
fn classify_frame_error<A, B, F>(err: FrameError<A, B, F>) -> SwapBuffersError
where
    A: std::error::Error + Send + Sync + 'static,
    B: std::error::Error + Send + Sync + 'static,
    F: std::error::Error + Send + Sync + 'static,
{
    match err {
        FrameError::Allocator(e) => SwapBuffersError::TemporaryFailure(Box::new(e)),
        FrameError::AsDmabufError(e) => SwapBuffersError::TemporaryFailure(Box::new(e)),
        FrameError::FramebufferExport(e) => SwapBuffersError::TemporaryFailure(Box::new(e)),
        other => other.into(),
    }
}

/// The `RecoverGpu` action: re-arm context-loss recovery by hand. Resets the
/// failure count; if recovery had given up it is rescheduled immediately, and
/// if none was pending the first backend is rebuilt. A retry already in flight
/// is left alone (a second timer would double every later retry).
pub(crate) fn recover_gpu(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState) {
    let exhausted = data.pending_gpu_recovery.is_some()
        && crate::state::gpu_recovery_exhausted(data.gpu_recovery_failures, GPU_RECOVERY_ATTEMPT_LIMIT);
    data.gpu_recovery_failures = 0;
    let node = match &data.pending_gpu_recovery {
        Some((node, _, _)) if exhausted => *node,
        Some(_) => {
            tracing::info!("RecoverGpu: a recovery attempt is already in flight");
            return;
        }
        None => {
            let guard = udev.borrow();
            let Some((node, backend)) = guard.backends.iter().min_by_key(|(n, _)| n.dev_id()) else {
                tracing::warn!("RecoverGpu: no GPU backend to recover");
                return;
            };
            data.pending_gpu_recovery = Some((*node, backend.path.clone(), backend.generation));
            *node
        }
    };
    tracing::info!("RecoverGpu: re-arming recovery for {node}");
    schedule_gpu_recovery(udev, node, Duration::ZERO);
}

/// Backoff delay for the Nth (1-indexed) consecutive context-loss recovery
/// failure on a device: 250ms, 500ms, 1s, 2s, 4s, then held at a 5s ceiling.
/// The ceiling is what stops an unrecoverable device from spinning a tight
/// teardown/rebuild loop; `GPU_RECOVERY_ATTEMPT_LIMIT` is what stops it
/// spinning at all; see `recover_from_context_loss`.
fn gpu_recovery_backoff(failures: u32) -> Duration {
    match failures {
        0 => Duration::from_millis(250),
        1 => Duration::from_millis(500),
        2 => Duration::from_secs(1),
        3 => Duration::from_secs(2),
        4 => Duration::from_secs(4),
        _ => Duration::from_secs(5),
    }
}

/// Arm a one-shot timer that attempts `recover_from_context_loss(node)` after
/// `delay`. Mirrors `schedule_render`'s pattern (own `udev` clone, reaches
/// `&mut RubixState` through calloop's shared data) so the borrow discipline
/// stays in the same shape as every other udev entry point.
fn schedule_gpu_recovery(udev: &Rc<RefCell<UdevData>>, node: DrmNode, delay: Duration) {
    let loop_handle = udev.borrow().loop_handle.clone();
    let udev = udev.clone();
    let timer = if delay.is_zero() { Timer::immediate() } else { Timer::from_duration(delay) };
    if let Err(e) = loop_handle.insert_source(timer, move |_, _, data| {
        recover_from_context_loss(&udev, data, node);
        TimeoutAction::Drop
    }) {
        tracing::warn!("failed to schedule context-loss recovery for {node}: {e}");
    }
}

/// A connector came up on a CRTC: pick its preferred mode, build a smithay
/// `Output`, map it into the space, initialize the `DrmOutput`, and kick the
/// first render.
fn connector_connected(
    udev: &Rc<RefCell<UdevData>>,
    data: &mut RubixState,
    node: DrmNode,
    connector: connector::Info,
    crtc: crtc::Handle,
) {
    let mut guard = udev.borrow_mut();
    let udev_data = &mut *guard;
    let Some(backend) = udev_data.backends.get_mut(&node) else {
        return;
    };

    let output_name = format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    );
    tracing::info!("connector {output_name} connected on {node}");

    // Preferred mode, else the first advertised. If config pins a mode for this
    // connector, prefer the DRM mode matching those dimensions when one exists;
    // otherwise fall through to the same preferred/first selection.
    let output_config = data
        .config
        .outputs
        .iter()
        .find(|o| o.name == output_name);
    let output_hdr = output_config.map(|o| o.hdr).unwrap_or(false);
    let drm_mode = *output_config
        .and_then(|o| o.mode)
        .and_then(|(w, h)| {
            connector
                .modes()
                .iter()
                .find(|m| m.size() == (w as u16, h as u16))
        })
        .unwrap_or_else(|| {
            connector
                .modes()
                .iter()
                .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
                .unwrap_or_else(|| &connector.modes()[0])
        });
    let wl_mode = WlMode::from(drm_mode);

    // Position: explicit config entry wins; otherwise auto-layout left-to-right
    // by summing the widths of outputs already mapped into the space, so an
    // unconfigured connector never collides at the same origin as another.
    let position = match output_config {
        Some(o) => o.position,
        None => {
            let x: i32 = data
                .space
                .outputs()
                .map(|o| data.space.output_geometry(o).map_or(0, |geo| geo.size.w))
                .sum();
            (x, 0)
        }
    };

    let (phys_w, phys_h) = connector.size().unwrap_or((0, 0));
    let output = Output::new(
        output_name,
        PhysicalProperties {
            size: (phys_w as i32, phys_h as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "Rubix".into(),
            model: "DRM".into(),
            // `display-info` (EDID name/serial parsing) is disabled -- see the
            // `default-features = false` comment on `smithay-drm-extras` in
            // Cargo.toml -- so there's no EDID serial to read here.
            serial_number: "Unknown".into(),
        },
    );
    let global = output.create_global::<RubixState>(&data.display_handle);
    output.set_preferred(wl_mode);
    let transform = output_config.map(|o| o.transform).unwrap_or(Transform::Normal);
    output.change_current_state(Some(wl_mode), Some(transform), None, Some(position.into()));
    data.space.map_output(&output, position);
    data.bind_output_monitor(&output);

    // NVIDIA breaks with overlay planes assigned -- clear them before init.
    let mut planes = backend
        .drm_output_manager
        .device()
        .planes(&crtc)
        .expect("failed to query planes");
    if let Ok(driver) = backend.drm_output_manager.device().get_driver() {
        let name = driver.name().to_string_lossy().to_lowercase();
        let desc = driver.description().to_string_lossy().to_lowercase();
        if name.contains("nvidia") || desc.contains("nvidia") {
            tracing::info!("NVIDIA driver: clearing overlay planes on {crtc:?}");
            planes.overlay = vec![];
        }
    }

    // Acquire a renderer to initialize the output's swapchain against.
    let mut renderer = udev_data
        .gpus
        .single_renderer(&backend.render_node)
        .expect("failed to get renderer for output init");

    let drm_output = match backend.drm_output_manager.lock().initialize_output::<
        _,
        SpaceRenderElements<RubixRenderer<'_>, <Window as smithay::backend::renderer::element::AsRenderElements<RubixRenderer<'_>>>::RenderElement>,
    >(
        crtc,
        drm_mode,
        &[connector.handle()],
        &output,
        Some(planes),
        &mut renderer,
        &DrmOutputRenderElements::default(),
    ) {
        Ok(o) => o,
        Err(e) => {
            tracing::error!("failed to initialize output on {crtc:?}: {e}");
            return;
        }
    };

    // Per-surface dmabuf scanout tranche (Spec B): tells this output's client
    // how to allocate a buffer the display controller can scan out directly,
    // as opposed to the render-optimal-only formats the default global
    // (above, in `device_added`) advertises. Built once here, at bringup,
    // inside `with_compositor` so `compositor.surface()` (the live
    // `DrmSurface`, with its negotiated plane formats) is reachable -- same
    // accessor anvil uses at udev.rs:1035-1045.
    let dmabuf_feedback = drm_output.with_compositor(|compositor| {
        get_surface_dmabuf_feedback(
            udev_data.primary_gpu,
            node,
            &mut udev_data.gpus,
            compositor.surface(),
        )
    });
    if dmabuf_feedback.is_none() {
        tracing::warn!(
            "failed to build dmabuf scanout feedback for {}; clients on this output will only see \
             render-optimal formats",
            output.name(),
        );
    }

    // Same accessor, kept separately and unintersected -- see the field's doc.
    let primary_plane_formats = drm_output
        .with_compositor(|compositor| compositor.surface().plane_info().formats.clone());

    // `wl_mode.refresh` is in mHz (60_000 == 60 Hz, matching winit.rs), so the
    // frame period is 1000 / refresh seconds. The guard avoids a `from_secs_f64`
    // panic (inf) on a degenerate mode that reports no refresh.
    let frame_duration = if wl_mode.refresh > 0 {
        Duration::from_secs_f64(1_000.0 / wl_mode.refresh as f64)
    } else {
        Duration::from_secs_f64(1.0 / 60.0)
    };

    // HDR groundwork: gated per-output, default off. Only reached when the
    // config explicitly opts this connector in.
    if output_hdr {
        // Diagnostic only: confirm the connector actually negotiated a
        // 10-bit scanout format -- PQ over 8-bit bands severely. Does not
        // change SUPPORTED_FORMATS or negotiation; just logs what was
        // chosen so the user can check the journal.
        let scanout_format = drm_output.format();
        if matches!(scanout_format, Fourcc::Abgr8888 | Fourcc::Argb8888) {
            tracing::warn!(
                "HDR output {}: negotiated 8-bit scanout format {scanout_format:?} \
                 (10-bit was offered) -- PQ will band",
                output.name(),
            );
        } else {
            tracing::info!(
                "HDR output {}: negotiated scanout format = {scanout_format:?}",
                output.name(),
            );
        }
        set_hdr_output_properties(&drm_output);
    }

    let cached_output_name = output.name();
    backend.surfaces.insert(
        crtc,
        SurfaceData {
            output,
            global: Some(global),
            drm_output,
            frame_duration,
            hdr: output_hdr,
            hdr_capable: output_hdr,
            hdr_shaders: None,
            hdr_offscreen: None,
            hdr_encode_id: Id::new(),
            hdr_encode_damage: DamageBag::default(),
            hdr_last_nits: None,
            applied_connector_hdr: None,
            applied_connector_fullscreen: false,
            last_fullscreen_kind: None,
            fullscreen_gone_at: None,
            color_state_deferred: false,
            color_state_failures: 0,
            color_state_failed_for: None,
            last_render: Instant::now(),
            transient_failures: None,
            flip_pending_since: None,
            flip_watchdog: None,
            flip_stalls: 0,
            power_off: false,
            presented_once: false,
            last_scanout_promoted: None,
            last_scanout_candidate: None,
            dmabuf_feedback,
            primary_plane_formats,
        },
    );

    // What this panel can actually do, straight off its EDID. Cached before the
    // first frame because a client can query `description_for_output` at any
    // time, and this is what decides the `target_luminance` it is told.
    match crate::edid::read_edid(backend.drm_output_manager.device(), connector.handle())
        .as_deref()
        .and_then(crate::edid::hdr_luminance)
    {
        Some(lum) => {
            tracing::info!(
                "{cached_output_name}: EDID reports peak {} cd/m2, frame-average {} cd/m2, \
                 black {} (0.0001 cd/m2)",
                lum.max_cd_m2,
                lum.max_frame_average_cd_m2,
                lum.min_0001_cd_m2,
            );
            data.hdr_luminance.insert(cached_output_name.clone(), lum);
        }
        None => {
            data.hdr_luminance.remove(&cached_output_name);
            if output_hdr {
                // Only worth saying when we are about to advertise HDR anyway:
                // an SDR output having no HDR block is entirely unremarkable.
                tracing::warn!(
                    "{cached_output_name}: HDR enabled but the EDID carries no usable HDR \
                     static metadata; advertising the {} cd/m2 fallback, which may overstate \
                     this display",
                    crate::edid::HdrLuminance::FALLBACK.max_cd_m2,
                );
            }
        }
    }

    // Keep the description cache in step from the moment the output exists --
    // a client can query `description_for_output` before the first frame.
    if output_hdr {
        data.hdr_outputs.insert(cached_output_name.clone());
    } else {
        data.hdr_outputs.remove(&cached_output_name);
    }

    drop(guard);
    // First frame on the next loop turn (also does the initial tiling pass).
    data.apply_layout();
    schedule_render(udev, node, crtc, Duration::ZERO);
}

/// HDR Phase 1, Tier 3: apply the `Colorspace` and `HDR_OUTPUT_METADATA`
/// connector properties for an output opted into HDR (`OutputConfig::hdr`).
///
/// BLOCKED: Smithay 0.7's `DrmSurface`/`DrmCompositor`/`DrmOutput` (see
/// `smithay-0.7.0/src/backend/drm/{surface,compositor,output}/mod.rs`) expose
/// no API to add arbitrary connector properties to the atomic commit they
/// drive. `AtomicDrmSurface` (`surface/atomic.rs`) hardcodes exactly one
/// connector property per commit (`CRTC_ID`) via a private `connector_props`
/// map built inside `commit()`/`page_flip()`; there is no builder, callback,
/// or extension point for `Colorspace`/`HDR_OUTPUT_METADATA`.
///
/// The lower layer (`drm-rs`'s `Device` trait, already in scope here as
/// `BaseDrmDevice`) *does* expose `create_property_blob` and `set_property`
/// directly on the device fd. But calling those here would mean issuing a
/// legacy `DRM_IOCTL_MODE_OBJ_SETPROPERTY` outside Smithay's atomic commit
/// cycle: on atomic-only KMS drivers (nouveau/amdgpu/i915, i.e. anything
/// Rubix targets) the kernel does not accept out-of-band single-property
/// sets for objects under atomic control, and even where it did, the next
/// `AtomicDrmSurface::commit()` recomputes its own tracked connector property
/// set with no knowledge of ours -- a race with undefined ordering against
/// Smithay's internal state, not a supported integration. That is the
/// "fighting the commit cycle" case the spec calls out to stop at.
///
/// What full integration needs from Smithay: either (a) a public hook to
/// register extra `(connector, property_name, value)` entries that
/// `AtomicDrmSurface`/`DrmCompositor` folds into every atomic commit/test
/// alongside its own managed properties, or (b) upstream support for
/// `Colorspace`/`HDR_OUTPUT_METADATA` as first-class `DrmOutput` config,
/// mirroring how `use_vrr`/`VRR_ENABLED` is already handled internally.
/// Neither exists in 0.7. Revisit if/when Smithay grows one (see
/// smithay#tracking-hdr upstream, or a version bump) -- or when this project
/// decides a raw parallel (non-atomic) property poke is an acceptable risk.
///
/// Probes the connector's colorspace/HDR-metadata/max-bpc support through the
/// `DrmCompositor` (the only path that can fold these properties into its
/// atomic commit -- see `RubixDrmOutput::with_compositor`) and, if supported,
/// stages `crate::hdr::default_hdr_color_state()` for the next commit via
/// `use_color_state`. Never panics: any missing support or fork-call error is
/// logged and the output is left on its current (SDR) color state.
///
/// Returns `true` if the desired HDR color state is now staged (or was
/// already the pending state), `false` if staging did not happen for any
/// reason. The caller uses this to decide whether it may record the state as
/// applied -- see the postmortem at the top of this module's HDR section.
fn set_hdr_output_properties(drm_output: &RubixDrmOutput) -> bool {
    drm_output.with_compositor(|comp| {
        let Some(conn) = comp.current_connectors().into_iter().next() else {
            tracing::warn!("HDR: output has no connectors attached; leaving HDR unset");
            return false;
        };

        let colorspaces = match comp.supported_colorspaces(conn) {
            Ok(cs) => cs,
            Err(e) => {
                tracing::warn!("HDR: failed to query supported colorspaces for {conn:?}: {e}");
                return false;
            }
        };
        if !colorspaces.contains(&Colorspace::Bt2020Rgb) {
            tracing::warn!(
                "HDR requested for {conn:?} but BT.2020 RGB colorspace is unsupported \
                 (supported: {colorspaces:?}); leaving output SDR"
            );
            return false;
        }

        match comp.hdr_metadata_supported(conn) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    "HDR requested for {conn:?} but HDR_OUTPUT_METADATA is unsupported; \
                     leaving output SDR"
                );
                return false;
            }
            Err(e) => {
                tracing::warn!("HDR: failed to query HDR metadata support for {conn:?}: {e}");
                return false;
            }
        }

        let mut desired = crate::hdr::default_hdr_color_state();
        match comp.max_bpc_range(conn) {
            Ok(Some(range)) => {
                if let Some(max_bpc) = desired.max_bpc {
                    if max_bpc > *range.end() {
                        tracing::info!(
                            "HDR: clamping max_bpc {max_bpc} to connector {conn:?} range end {}",
                            range.end()
                        );
                        desired.max_bpc = Some(*range.end());
                    }
                }
            }
            Ok(None) => {
                tracing::info!(
                    "HDR: {conn:?} exposes no max bpc range; proceeding without a bpc request"
                );
                desired.max_bpc = None;
            }
            Err(e) => {
                tracing::warn!("HDR: failed to query max bpc range for {conn:?}: {e}");
                return false;
            }
        }

        if comp.pending_color_state() != desired {
            match comp.use_color_state(desired) {
                Ok(()) => {
                    tracing::info!("HDR: staged BT.2020/HDR color state for {conn:?}");
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        "HDR: failed to stage color state for {conn:?}: {e}; leaving output SDR"
                    );
                    false
                }
            }
        } else {
            true
        }
    })
}

/// Revert a connector to the SDR default color state (`Colorspace::Default`
/// i.e. sRGB/BT.709, no HDR metadata, no max_bpc request). Mirrors
/// `set_hdr_output_properties`'s `with_compositor` shape. `use_color_state`
/// stages for the next atomic commit and is safe to call repeatedly at
/// runtime -- no re-init needed.
///
/// Returns `true` if the SDR default color state is now staged (or was
/// already the pending state), `false` if the revert failed.
fn set_sdr_output_properties(drm_output: &RubixDrmOutput) -> bool {
    drm_output.with_compositor(|comp| {
        let desired = ConnectorColorState::default();
        if comp.pending_color_state() != desired {
            match comp.use_color_state(desired) {
                Ok(()) => {
                    tracing::info!("HDR: reverted connector to SDR default color state");
                    true
                }
                Err(e) => {
                    tracing::warn!("HDR: failed to revert to SDR color state: {e}");
                    false
                }
            }
        } else {
            true
        }
    })
}

/// Toggle live HDR on/off on every HDR-capable output. Flips `SurfaceData::hdr`
/// and stages the corresponding connector color state (HDR or SDR default),
/// then forces a repaint so the staged state actually reaches the next atomic
/// commit. Outputs that were never HDR-capable (`hdr_capable == false`, e.g. a
/// non-HDR HDMI strip) are left untouched.
///
/// Borrow discipline matches `nudge_all_renders`: mutate surfaces and collect
/// `(DrmNode, crtc::Handle)` targets inside a short `udev.borrow_mut()`, then
/// drop the borrow before calling `schedule_render` (which re-borrows `udev`
/// for the loop handle).
///
/// Returns the toggled outputs so the caller (`RubixState::toggle_hdr`) can
/// notify their bound `wp_color_management_output_v1` objects
/// (`ColorManagementState::output_description_changed`) to re-query
/// `description_for_output` -- without needing a second borrow of `udev`
/// alongside `self.color_management_state`.
pub(crate) fn toggle_hdr(udev: &Rc<RefCell<UdevData>>) -> Vec<(Output, bool)> {
    let (targets, outputs): (Vec<(DrmNode, crtc::Handle)>, Vec<(Output, bool)>) = {
        let mut guard = udev.borrow_mut();
        let mut targets = Vec::new();
        let mut outputs = Vec::new();
        for (node, backend) in guard.backends.iter_mut() {
            for (crtc, surface) in backend.surfaces.iter_mut() {
                if !surface.hdr_capable {
                    continue;
                }
                // `render_surface` is the sole owner of connector color state
                // (see `SurfaceData::applied_connector_hdr`); this only flips
                // the logical flag and schedules a render below, which picks
                // the transition up on the next frame.
                surface.hdr = !surface.hdr;
                tracing::info!(
                    "HDR toggle: {} is now {}",
                    surface.output.name(),
                    if surface.hdr { "HDR" } else { "SDR" }
                );

                targets.push((*node, *crtc));
                outputs.push((surface.output.clone(), surface.hdr));
            }
        }
        (targets, outputs)
    };

    if targets.is_empty() {
        tracing::info!("HDR toggle: no HDR-capable output");
        return outputs;
    }

    for (node, crtc) in targets {
        schedule_render(udev, node, crtc, Duration::ZERO);
    }

    outputs
}

/// How long a vanished output gets to come back before its windows are moved
/// to a surviving monitor. See `connector_disconnected`.
const OUTPUT_MIGRATION_GRACE: Duration = Duration::from_secs(5);

/// A connector on a CRTC went away: unmap and drop its output.
fn connector_disconnected(
    udev: &Rc<RefCell<UdevData>>,
    data: &mut RubixState,
    node: DrmNode,
    crtc: crtc::Handle,
) {
    let mut guard = udev.borrow_mut();
    let loop_handle = guard.loop_handle.clone();
    let Some(backend) = guard.backends.get_mut(&node) else {
        return;
    };
    let Some(mut surface) = backend.surfaces.remove(&crtc) else {
        return;
    };

    data.space.unmap_output(&surface.output);
    // A panel waking from a screen-power off can drop its connector for a
    // couple of seconds (the HDMI strip does on every screen-on, ~2.3s), and
    // migrating on that blip strands its windows on the primary for good.
    // Fold the monitor away only if the output is still gone after the grace
    // period; a reconnect under the same name rebinds the monitor entry, which
    // `output_disconnected_migrate` would otherwise have emptied.
    let output = surface.output.clone();
    let deferred = guard.loop_handle.insert_source(
        Timer::from_duration(OUTPUT_MIGRATION_GRACE),
        move |_, _, data| {
            let name = output.name();
            if data.space.outputs().any(|o| o.name() == name) {
                tracing::info!("{name} reconnected within the grace period; its windows stay put");
            } else {
                data.output_disconnected_migrate(&output);
            }
            TimeoutAction::Drop
        },
    );
    if let Err(e) = deferred {
        tracing::warn!("failed to defer window migration off {}: {e}; migrating now", surface.output.name());
        data.output_disconnected_migrate(&surface.output);
    }
    if let Some(token) = surface.flip_watchdog.take() {
        loop_handle.remove(token);
    }
    if let Some(global) = surface.global {
        data.display_handle.remove_global::<RubixState>(global);
    }
    // wlr-output-power: any live `zwlr_output_power_v1` bound to this output
    // is now dangling hardware -- fail it per protocol ("The output
    // disappeared") rather than leaving it silently stale.
    crate::output_power::output_removed(data, &surface.output.name());
    // Both description caches are keyed by output name, so a stale entry would
    // be inherited by whatever reconnects under that name next -- an SDR display
    // plugged into the port an HDR one just left would be described as HDR, with
    // the departed panel's luminance range. Neither was being cleaned before.
    let name = surface.output.name();
    data.hdr_outputs.remove(&name);
    data.hdr_luminance.remove(&name);
    tracing::info!("connector on {crtc:?} disconnected from {node}");
}

/// Render one surface's frame: build render elements from the space, scan them
/// out through the `DrmOutput`, and either queue the flip (on damage) or arm a
/// retry timer (idle). Frame callbacks fire to keep clients animating.
fn render(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState, node: DrmNode, crtc: crtc::Handle) {
    let mut guard = udev.borrow_mut();
    let udev_data = &mut *guard;

    // Paused (VT switched away): the DRM device rejects page-flips, so rendering
    // just errors. Bail without rescheduling -- ActivateSession restarts the loop.
    if !udev_data.active {
        return;
    }

    let primary = udev_data.primary_gpu;

    let Some(backend) = udev_data.backends.get_mut(&node) else {
        return;
    };
    let render_node = backend.render_node;

    // Screen powered off (see `set_screen_power`): this CRTC is disabled, so
    // there is nothing to scan out and no reason to keep rendering into a dark
    // panel. Checked per-surface (not against a global flag) -- one output
    // being off must not stop a still-lit output from rendering. Bail without
    // rescheduling -- the render loop for this crtc stays fully quiet until
    // `set_screen_power(.., true)` wakes it back up with its own
    // `schedule_render` call.
    let powered_off = backend.surfaces.get(&crtc).is_some_and(|s| s.power_off);
    if powered_off && data.pending_screencopy.is_empty() {
        return;
    }

    // Acquire the renderer (zero-copy on single GPU; copy across GPUs otherwise).
    let mut renderer = if primary == render_node {
        udev_data.gpus.single_renderer(&render_node)
    } else {
        let format = match backend.surfaces.get(&crtc) {
            Some(s) => s.drm_output.format(),
            None => return,
        };
        udev_data.gpus.renderer(&primary, &render_node, format)
    }
    .expect("failed to acquire renderer");

    let Some(surface) = backend.surfaces.get_mut(&crtc) else {
        return;
    };

    // A capture of a dark output still gets its frame (offscreen only, no
    // commit); otherwise grim blocks until the screen wakes.
    if powered_off {
        let sc_output = surface.output.clone();
        crate::screencopy::fulfill_pending(data, &mut renderer, &sc_output);
        return;
    }

    let animating = data.step_animations();
    // Read alongside `step_animations`, before the surface `guard` is
    // dropped: `border_tick_interval` takes `&self` on `RubixState`, and
    // reading it later would fight the same borrow discipline this whole
    // function already respects for `surface`/`guard`.
    let border_tick = data.border_tick_interval(&surface.output);

    surface.last_render = Instant::now();
    let result = render_surface(surface, &mut renderer, data);
    if matches!(result, Ok(true)) {
        // Stamped only by the first frame queued behind a flip: refreshing it on every
        // queued frame would let a flip that never completes look fresh forever.
        if surface.flip_pending_since.is_none() {
            surface.flip_pending_since = Some(Instant::now());
        }
        if surface.flip_watchdog.is_none() {
            surface.flip_watchdog =
                arm_flip_watchdog(&udev_data.loop_handle, udev, node, crtc, FLIP_WATCHDOG);
        }
    }

    // Service any screencopy captures against the frame we just rendered, using
    // this surface's live renderer (re-renders into its own offscreen buffer).
    if !data.pending_screencopy.is_empty() {
        let sc_output = surface.output.clone();
        crate::screencopy::fulfill_pending(data, &mut renderer, &sc_output);
    }

    // Set when this call is the *first* to observe context loss on `node`
    // (as opposed to a repeat while recovery is already pending) -- that is
    // the signal to arm the recovery timer below, once `guard` has dropped.
    let mut trigger_recovery = false;
    let mut heartbeat = false;

    let mut retry_delay: Option<Duration> = None;

    if !matches!(result, Err(_)) {
        if let Some(streak) = surface.transient_failures.take() {
            tracing::info!(
                "render on {crtc:?} recovered after {} transient failures over {:?}",
                streak.count,
                streak.since.elapsed(),
            );
        }
    }

    let reschedule = match result {
        Ok(true) => {
            // Damage submitted; the flip's VBlank will schedule the next frame.
            // A successful frame also means any prior recovery is behind us:
            // reset the backoff counter so the next episode starts fresh.
            if data.gpu_recovery_failures != 0 {
                data.gpu_recovery_failures = 0;
            }
            false
        }
        Ok(false) => {
            // Nothing to draw -- no flip, so nothing wakes us. Content changes arrive as
            // nudges (commits, input, model changes); this is only the safety net below.
            heartbeat = true;
            false
        }
        Err(ref err) => {
            // A `TemporaryFailure` (including buffer-allocation failures, see
            // `classify_frame_error`) keeps the device and retries with
            // backoff; only a streak that outlasts `TRANSIENT_REBUILD_AFTER`
            // is promoted to a rebuild, since the GL reset status is not
            // queried to tell a genuinely dead context apart.
            let mut lost = matches!(err, SwapBuffersError::ContextLost(_));
            if matches!(err, SwapBuffersError::TemporaryFailure(_)) {
                match transient_failure_step(&mut surface.transient_failures, Instant::now()) {
                    TransientVerdict::Retry { delay, log } => {
                        if log {
                            let streak = surface.transient_failures.as_ref();
                            tracing::warn!(
                                "render error on {crtc:?}: {err} (transient, {} so far, retrying in {delay:?})",
                                streak.map_or(0, |s| s.count),
                            );
                        }
                        retry_delay = Some(delay);
                    }
                    TransientVerdict::Rebuild => {
                        tracing::warn!(
                            "render on {crtc:?} has failed transiently for over {TRANSIENT_REBUILD_AFTER:?}: {err} -- rebuilding {node}"
                        );
                        lost = true;
                    }
                }
            }
            if lost {
                // The EGL context behind this device is gone -- a page-flip
                // that took the context with it, a driver reset, a flaky
                // panel dropping mid-modeset. Smithay's own error text says
                // "it needs to be recreated"; previously nothing did, and the
                // output stayed wedged on its last frame until the user
                // rebooted (445 repeats of this exact log in one incident,
                // three minutes, no recovery attempt). `render` is holding
                // `udev.borrow_mut()` right now, and every recovery function
                // (`device_removed`/`device_added`) borrows it again, so
                // recovery cannot happen here -- only recorded. A calloop
                // timer armed after `drop(guard)` below does the actual work.
                // Logged once per episode (not per frame): the old code hit
                // this every retry with nothing changing between them.
                if data.pending_gpu_recovery.as_ref().map(|(n, _, _)| *n) != Some(node) {
                    tracing::warn!(
                        "render error on {crtc:?}: {err} -- scheduling context-loss recovery for {node}"
                    );
                    data.pending_gpu_recovery = Some((node, backend.path.clone(), backend.generation));
                    trigger_recovery = true;
                } else {
                    tracing::debug!("render error on {crtc:?}: {err} (recovery already pending)");
                }
            } else if !matches!(err, SwapBuffersError::TemporaryFailure(_)) {
                tracing::warn!("render error on {crtc:?}: {err}");
            }
            !lost
        }
    };

    let reschedule = reschedule
        || (animating && !matches!(&result, Ok(true)))
        || (border_tick.is_some() && !matches!(&result, Ok(true)));

    let frame_duration = surface.frame_duration;
    let output = surface.output.clone();
    send_frames(&data.space, &output, data.start_time.elapsed());
    crate::session_lock::send_lock_frames(data, &output, data.start_time.elapsed());

    drop(guard);

    if trigger_recovery {
        // `guard` is dropped now, so the recovery timer's callback is free to
        // call `device_removed`/`device_added` (both re-borrow `udev`). Armed
        // at the start of the backoff sequence -- `gpu_recovery_failures` is
        // still whatever it was before this episode (0 for a fresh one).
        schedule_gpu_recovery(udev, node, gpu_recovery_backoff(data.gpu_recovery_failures));
    }

    if heartbeat && !reschedule {
        schedule_render(udev, node, crtc, IDLE_HEARTBEAT);
    }

    if reschedule {
        // A window tween wants the next vblank; a border effect wants only its
        // own tick. When both are live the tween's rate wins, since it is
        // always the faster of the two.
        let delay = match retry_delay {
            Some(delay) => delay,
            None if animating => frame_duration,
            None => border_tick.unwrap_or(frame_duration),
        };
        schedule_render(udev, node, crtc, delay);
    }

    // Bar modules (the clock) change with no client committing, and an idle
    // output renders nothing on its own: arm a render for the earliest module
    // deadline. `bar_wake_delay` hands one out only when none is pending.
    if let Some(delay) = data.bar_wake_delay(&output.name()) {
        schedule_render(udev, node, crtc, delay);
    }
}

/// The plain z-ordered element list for `output`: what the SDR path hands to
/// `render_frame` and the HDR fast path decodes with one renderer-wide program.
fn build_sdr_elements<'a>(
    state: &RubixState,
    renderer: &mut RubixRenderer<'a>,
    output: &Output,
    hdr_output: bool,
    sdr_tonemap: bool,
    suppress_chrome: bool,
) -> Vec<RubixRenderElement<RubixRenderer<'a>>> {
    // Rounding needs to know which texture program each window element would
    // otherwise be drawn with, because there is only one program slot per draw.
    // On an `hdr = true` output this whole element list is drawn by
    // `hdr_decode_pass` with the SDR decode installed renderer-wide, so a
    // rounded element must use the rounding variant of *that* decode rather
    // than the plain one. (The HDR-content path does its own, per-window
    // tagging in `gather_hdr_composite_elements`.)
    let space_mode = if hdr_output {
        crate::rounding::SpaceMode::Fixed(RoundMode::Decode(DecodeKind::Sdr))
    } else if sdr_tonemap {
        crate::rounding::SpaceMode::TonemapSdr
    } else {
        crate::rounding::SpaceMode::Fixed(RoundMode::Plain)
    };

    // Ghost + reveal-tween elements are built inside compose from
    // `active_ghosts`/`active_scales` (populated by `step_animations` right
    // before this call, same frame), between top/overlay and the space. See
    // `tween_elements` for the coordinate-space caveat.
    crate::compose::compose_output_elements(
        state,
        renderer,
        output,
        crate::compose::ComposeOptions {
            scale: 1.0,
            space_mode,
            wrap: crate::compose::WrapMode::Sdr { tonemap: sdr_tonemap },
            include_wallpaper: true,
            include_tweens: true,
            cursor: crate::compose::CursorMode::OutputLocal,
            suppress_chrome,
        },
    )
}

/// The pure scan-out step, factored out so `render` can hold disjoint borrows of
/// the GPU manager (via `renderer`) and the surface at once. Returns whether a
/// flip was queued (i.e. there was damage to present).
fn render_surface(
    surface: &mut SurfaceData,
    renderer: &mut RubixRenderer<'_>,
    state: &mut RubixState,
) -> Result<bool, SwapBuffersError> {
    // Z-order, top-to-bottom: overlay -> top -> ghosts -> tiled windows (space)
    // -> bottom -> background. `space_render_elements` was dropped in favor of
    // building this by hand: as of smithay 0.7 (wayland_frontend feature) it
    // already folds an output's LayerMap into its result (desktop/space/mod.rs
    // ~L599-656), which would double-render every layer surface if combined
    // with our own pass below. `Space::render_elements_for_region` gives the
    // space's contribution alone.

    // Cheap (no renderer work), computed once and reused for cursor
    // suppression, chrome clearing, connector color state, and the HDR
    // composite bypass below.
    let fullscreen_kind = fullscreen_scanout_target(state, &surface.output, surface.hdr_capable);
    if fullscreen_kind != surface.last_fullscreen_kind {
        tracing::info!(
            "fullscreen decode kind on {}: {:?} -> {:?}",
            surface.output.name(),
            surface.last_fullscreen_kind,
            fullscreen_kind,
        );
        surface.last_fullscreen_kind = fullscreen_kind;
    }

    // An SDR output showing HDR content is the same problem a capture has: the
    // destination is 8-bit sRGB with no linear working space to convert in, so
    // the source's transfer function has to be undone and tone-mapped per
    // surface. The realistic case is one HDR wallpaper spanning a mixed set of
    // monitors, only some of them HDR-capable. Without this the SDR head draws
    // PQ texels as though they were sRGB -- the washed-out grey failure.
    //
    // Only for `!surface.hdr`: an HDR output has the linear pipeline and does
    // this properly through the decode/encode passes instead.
    let has_hdr_content = output_has_hdr_content(state, &surface.output);
    let sdr_tonemap = sdr_tonemap_needed(surface.hdr, has_hdr_content);

    // Track when exclusive fullscreen last went away, independent of whether a
    // colour change is wanted right now -- a manual HDR toggle seconds later
    // must still be held off. Runs every frame, before the "is a change
    // wanted" block below, so this clock is maintained even on frames where
    // `desired_connector_hdr` hasn't moved.
    if fullscreen_kind.is_some() {
        surface.fullscreen_gone_at = None;
    } else if surface.applied_connector_fullscreen && surface.fullscreen_gone_at.is_none() {
        surface.fullscreen_gone_at = Some(std::time::Instant::now());
    }

    // Connector color state follows the exclusive-fullscreen window's own
    // declared transfer function; on the desktop (no exclusive fullscreen) it
    // follows `surface.hdr` as before. `render_surface` is the sole owner of
    // connector color state -- see `SurfaceData::applied_connector_hdr` --
    // so the transition is only staged to DRM when it actually changes.
    //
    // KeepHdr: an SDR fullscreen window on an HDR output is composited through the normal
    // sRGB -> PQ path instead of switching the connector, so there is no modeset and no
    // blink. It also means the window cannot be scanned out: the connector stays PQ.
    let keep_hdr_for_sdr = surface.hdr
        && surface.hdr_capable
        && matches!(fullscreen_kind, Some(DecodeKind::Sdr))
        && state.config.fullscreen.sdr_mode == crate::config::FullscreenSdrMode::KeepHdr;
    let desired_connector_hdr = match fullscreen_kind {
        // Exclusive fullscreen: the connector follows the content. Matched on
        // Sdr explicitly and everything else via the catch-all, rather than a
        // guard on is_hdr() -- guard arms do not count toward exhaustiveness,
        // so a future DecodeKind would compile silently into the wrong branch.
        Some(DecodeKind::Sdr) => keep_hdr_for_sdr,
        Some(_) => surface.hdr_capable && surface.hdr,
        // Desktop: today's behaviour.
        None => surface.hdr,
    };
    if surface.applied_connector_hdr != Some(desired_connector_hdr) {
        let reason = match fullscreen_kind {
            Some(DecodeKind::Sdr) if keep_hdr_for_sdr => "fullscreen-sdr-kept-hdr",
            Some(DecodeKind::Sdr) => "fullscreen-sdr",
            Some(_) => "fullscreen-hdr",
            None => "desktop",
        };

        let since_fullscreen_gone = surface.fullscreen_gone_at.map(|t| t.elapsed());

        // A new intent deserves a fresh budget. Without this, a value that
        // exhausted its attempts leaves its successor with exactly one --
        // and, because the give-up warning only fires on the `==` edge, that
        // successor would then be abandoned silently.
        if surface
            .color_state_failed_for
            .is_some_and(|failed| failed != desired_connector_hdr)
        {
            surface.color_state_failures = 0;
            surface.color_state_failed_for = None;
        }

        let under_failure_limit = surface.color_state_failed_for != Some(desired_connector_hdr)
            || surface.color_state_failures < COLOR_STATE_FAILURE_LIMIT;

        if under_failure_limit
            && crate::state::color_state_change_ready(since_fullscreen_gone, FULLSCREEN_COLOR_SETTLE)
        {
            surface.color_state_deferred = false;
            let staged = if desired_connector_hdr {
                set_hdr_output_properties(&surface.drm_output)
            } else {
                set_sdr_output_properties(&surface.drm_output)
            };
            if staged {
                // Idle desktop: nothing else would damage this frame, and an empty frame
                // never commits the staged state.
                surface.drm_output.with_compositor(|comp| comp.reset_buffer_ages());
                if let Some(offscreen) = surface.hdr_offscreen.as_mut() {
                    offscreen.reset_tracker();
                }
                surface.applied_connector_hdr = Some(desired_connector_hdr);
                surface.applied_connector_fullscreen = fullscreen_kind.is_some();
                surface.fullscreen_gone_at = None;
                surface.color_state_failures = 0;
                surface.color_state_failed_for = None;
                tracing::info!(
                    "connector color state on {}: hdr = {desired_connector_hdr} ({reason})",
                    surface.output.name(),
                );
            } else {
                surface.color_state_failed_for = Some(desired_connector_hdr);
                surface.color_state_failures = surface.color_state_failures.saturating_add(1);
                if surface.color_state_failures == COLOR_STATE_FAILURE_LIMIT {
                    tracing::warn!(
                        "connector color state on {}: giving up on hdr = {desired_connector_hdr} \
                         after {COLOR_STATE_FAILURE_LIMIT} failed attempts ({reason}); \
                         output stays on its current color state",
                        surface.output.name(),
                    );
                }
            }
        } else if under_failure_limit && !surface.color_state_deferred {
            surface.color_state_deferred = true;
            tracing::info!(
                "connector color state on {}: holding hdr = {desired_connector_hdr} ({reason}) \
                 until {}s after fullscreen teardown",
                surface.output.name(),
                FULLSCREEN_COLOR_SETTLE.as_secs(),
            );
        }
    } else {
        // Desired flipped back to the currently-applied value (e.g. a game
        // alt-tabbing in and out during the debounce window) -- nothing
        // pending to drop.
        surface.color_state_deferred = false;
        // The applied colour state is unchanged but its provenance is not: a
        // fullscreen window can go away without changing the desired value
        // (fullscreen HDR -> HDR desktop). Left stale, this would debounce
        // every later desktop transition as though it were leaving fullscreen.
        surface.applied_connector_fullscreen = fullscreen_kind.is_some();
    }

    // HDR Phase 2/1b: `hdr == true` outputs composite through a linear-light
    // 16F offscreen instead of drawing `elements` straight to scanout
    // (below). On ANY failure (shader compile, offscreen bind, either render
    // call) the HDR path returns `Err` and touches nothing further -- fall
    // through to the exact same `render_frame` call every non-HDR output
    // takes, degrading this one frame to SDR rather than panicking the
    // session. The non-HDR path below is intentionally untouched byte-for-
    // byte by this branch: most outputs (e.g. HDMI-A-1) never enter it.
    //
    // Phase 1b: when at least one HDR-declared surface contributes to this
    // output, the fast single-pass decode (below, unchanged since Phase 2)
    // can no longer be used -- it applies one shader override to every
    // surface. `output_has_hdr_content` is a cheap per-window check (no
    // renderer work) run first so the common case (no HDR content anywhere,
    // e.g. every normal desktop frame) takes the exact proven fast path with
    // zero extra cost. Only when it's actually needed is the more expensive
    // per-window gather (`gather_hdr_composite_elements`) done and per-element
    // programs used instead of the one renderer-wide decode.
    // The HDR composite path renders into a 16F offscreen and hands
    // `render_frame` a single texture element, which makes direct scanout
    // structurally impossible. Under exclusive fullscreen the connector
    // color state has already been set above to follow the content directly
    // (`desired_connector_hdr`), so bypassing this path is correct, not just
    // an optimization:
    //   - HDR game on an HDR output: connector stays PQ/BT.2020, the client
    //     buffer is already PQ/BT.2020, no shader touches it -- an identity
    //     pass, strictly better than the composite round trip.
    //   - SDR game on an HDR output: connector drops to SDR default
    //     (sRGB/BT.709) above, so the 8-bit client buffer is interpreted
    //     correctly. HDR returns automatically on leaving fullscreen.
    //   - Non-HDR output: unchanged either way.
    // Note: `surface_decode_kind` does not recognise HLG, so HLG content maps to
    // `DecodeKind::Sdr` -- an HLG fullscreen client drives the connector to SDR.
    // Acceptable: it degrades to today's behaviour rather than misrendering.
    //
    // Which fullscreen kinds may SKIP the HDR composite pass is a correctness
    // question, not an optimisation: bypassing means the client's buffer is
    // scanned out as-is, which is only right when it is ALREADY in the
    // connector's encoding.
    //   - Sdr        -> connector was just driven to SDR; sRGB buffer matches. Skip.
    //   - HdrPq      -> connector is BT.2020/PQ; the buffer already is BT.2020/PQ. Skip.
    //   - WindowsScrgb -> connector is BT.2020/PQ but the buffer is LINEAR BT.709
    //                   extended-range. Handing that to a PQ connector unconverted
    //                   would misrender badly. It MUST go through decode+encode.
    //   - Sdr under KeepHdr -> connector stays PQ but the buffer is sRGB: same, it MUST go
    //                   through decode+encode.
    //   - HdrPq with mixed-kind surfaces (Wine: untagged root + tagged Vulkan
    //                   subsurface) -> the untagged root would reach a plane of a PQ
    //                   connector unconverted, beside a composited remainder (black
    //                   screen). Composite the whole window instead.
    let mixed_tree = fullscreen_kind.is_some()
        && fullscreen_candidate_surface(state, &surface.output)
            .is_some_and(|s| crate::color_management::surface_tree_mixed_decode(&s));
    let fullscreen_needs_conversion =
        matches!(fullscreen_kind, Some(DecodeKind::WindowsScrgb)) || keep_hdr_for_sdr || mixed_tree;
    if surface.hdr && (fullscreen_kind.is_none() || fullscreen_needs_conversion) {
        // `DrmOutput::render_frame` cannot say whether anything changed on this
        // path: it only ever sees the finished offscreen as one texture
        // element. So the decode pass itself reports the damage: the list is
        // built once and rendered through the offscreen's own damage tracker,
        // which draws only what changed (opaque-culled) and returns the
        // damage that drives both the encode pass and the "nothing changed"
        // early return. An idle desktop costs a geometry walk, and an
        // animated border costs its edge strips, not a full 4K redraw.
        //
        // Elements carry their own decode program when HDR content is present
        // (each draws through its own `RoundedElement`, so z-order is kept
        // exactly and there is no per-run program swap to partition for);
        // otherwise one SDR decode is installed for the whole pass.
        if fullscreen_kind.is_some() {
            let candidate = fullscreen_candidate_id(state, &surface.output);
            if surface.last_scanout_promoted != Some(false)
                || surface.last_scanout_candidate != candidate
            {
                surface.last_scanout_promoted = Some(false);
                surface.last_scanout_candidate = candidate;
                tracing::info!(
                    "direct-scanout on {}: promoted = false (composited: fullscreen = {fullscreen_kind:?}, mixed surface kinds = {mixed_tree}, keep_hdr_for_sdr = {keep_hdr_for_sdr})",
                    surface.output.name(),
                );
            }
        }
        let hdr_elements = if has_hdr_content {
            gather_hdr_composite_elements(
                state,
                renderer,
                &surface.output,
                1.0,
                sdr_tonemap,
                fullscreen_kind.is_some(),
            )
        } else {
            build_sdr_elements(
                state,
                renderer,
                &surface.output,
                true,
                sdr_tonemap,
                fullscreen_kind.is_some(),
            )
        };
        // A change in SDR white repaints everything, for the reason on
        // `hdr_last_nits`.
        let nits_changed = surface.hdr_last_nits != Some(state.sdr_white_nits);
        let hdr_result = match ensure_hdr_resources(surface, renderer) {
            Ok(shaders) => hdr_decode_pass(
                surface,
                renderer,
                &shaders,
                &hdr_elements,
                state.sdr_white_nits,
                has_hdr_content,
                nits_changed,
            )
            .and_then(|(damage, render_states)| {
                // The plain path below does this from its own frame states;
                // without it here, a surface shown only on an HDR output has no
                // primary scan-out output, take_frame_feedback skips it, and
                // its wp_presentation_feedback never gets presented. Each one
                // is discarded by the next commit, except the last: a Vulkan
                // swapchain rebuilt while that one is pending waits forever
                // (Enshrouded's HDR switch, black screen).
                for window in state.space.elements() {
                    window.with_surfaces(|wl_surface, states| {
                        update_surface_primary_scanout_output(
                            wl_surface,
                            &surface.output,
                            states,
                            None,
                            &render_states,
                            default_primary_scanout_output_compare,
                        );
                    });
                }
                for layer in layer_map_for_output(&surface.output).layers() {
                    layer.with_surfaces(|wl_surface, states| {
                        update_surface_primary_scanout_output(
                            wl_surface,
                            &surface.output,
                            states,
                            None,
                            &render_states,
                            default_primary_scanout_output_compare,
                        );
                    });
                }
                let Some(damage) = damage else {
                    // Nothing changed. No flip, so the caller arms a heartbeat
                    // instead of being woken by a VBlank -- the render loop
                    // comes to rest. Presentation feedback is deliberately left
                    // alone: it is only taken when a frame is actually being
                    // built, and taking it just to discard it would destroy
                    // callbacks a later frame will honour.
                    return Ok(false);
                };
                // Buffer coordinates for the encode element. The offscreen is
                // the output's own size at scale 1, so this is a relabel, not a
                // transform.
                surface.hdr_encode_damage.add(damage.iter().map(|r| {
                    Rectangle::<i32, BufferCoords>::new(
                        (r.loc.x, r.loc.y).into(),
                        (r.size.w, r.size.h).into(),
                    )
                }));
                surface.hdr_last_nits = Some(state.sdr_white_nits);
                // Taken only now that there is a frame to present; kept in an
                // Option so a failure inside `encode_pass` still leaves
                // something to discard -- see the `.take()` there.
                let mut hdr_feedback = Some(take_frame_feedback(state, &surface.output, None));
                let presented = encode_pass(surface, renderer, &shaders, &mut hdr_feedback);
                // Anything still here was never queued. Discard explicitly: the
                // SDR fallback below builds its own, and a silently dropped
                // callback leaves the client waiting forever.
                if let Some(mut leftover) = hdr_feedback.take() {
                    leftover.discarded();
                }
                presented
            }),
            Err(err) => Err(err),
        };
        match hdr_result {
            Ok(presented) => return Ok(presented),
            Err(err) => {
                tracing::warn!(
                    "HDR pipeline failed on {:?}, falling back to SDR for this frame: {err}",
                    surface.output.name()
                );
            }
        }
    }
    // The SDR path below leaves the HDR offscreen untouched (fullscreen bypass
    // or a failed frame), so its damage tracker would go on believing the
    // offscreen still shows the last composite. Start over on the next one.
    if surface.hdr {
        if let Some(offscreen) = surface.hdr_offscreen.as_mut() {
            offscreen.reset_tracker();
        }
    }

    let elements =
        build_sdr_elements(state, renderer, &surface.output, surface.hdr, sdr_tonemap, fullscreen_kind.is_some());

    // Let the primary plane take a fullscreen buffer whose format differs from
    // the swapchain's.
    //
    // `FrameFlags::DEFAULT` permits primary-plane scanout only for an element
    // matching the swapchain slot's format exactly (compositor/mod.rs:3019). On
    // an HDR-capable output we negotiate a 10-bit slot (AB30), so every ordinary
    // 8-bit client buffer -- XR24, which is what SDR clients overwhelmingly
    // allocate -- fails that equality and is composited without scanout ever
    // being attempted. It surfaces as `Rendering { reason: None }`, which reads
    // like "not a candidate" rather than "rejected", and is how the HDR work
    // silently made direct scanout unreachable for SDR fullscreen clients.
    //
    // Scoped to frames with a fullscreen target on purpose. A fullscreen client
    // owns the output, and the connector has already been driven to match its
    // decode kind by this point, so adopting its buffer format on the plane is
    // the intended outcome. Granting it on ordinary desktop frames would let any
    // client's format reconfigure the plane -- churn for no gain, since a
    // multi-window desktop composites regardless.
    let frame_flags = if keep_hdr_for_sdr || (surface.hdr && fullscreen_needs_conversion) {
        // Only reached when the HDR composite failed this frame. The connector is PQ, so
        // an sRGB buffer on a plane would be misread; only the cursor plane is safe.
        FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT
    } else if fullscreen_kind.is_some() {
        FrameFlags::DEFAULT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY
    } else {
        FrameFlags::DEFAULT
    };

    let frame = surface
        .drm_output
        .render_frame(renderer, &elements, [0.1, 0.1, 0.1, 1.0], frame_flags)
        .map_err(|err| match err {
            smithay::backend::drm::compositor::RenderFrameError::PrepareFrame(e) => {
                classify_frame_error(e)
            }
            smithay::backend::drm::compositor::RenderFrameError::RenderFrame(
                OutputDamageTrackerError::Rendering(e),
            ) => SwapBuffersError::from(e),
            other => {
                SwapBuffersError::TemporaryFailure(Box::new(std::io::Error::other(format!("{other:?}"))))
            }
        })?;

    // Scanout diagnostic: log whether primary-plane promotion actually
    // happened, only on change so it's silent in steady state. Runs before
    // the `is_empty` early return below, or a promotion change on an empty
    // frame would be missed.
    let promoted = matches!(frame.primary_element, PrimaryPlaneElement::Element(_));
    let candidate = fullscreen_candidate_id(state, &surface.output);
    if surface.last_scanout_promoted != Some(promoted) || surface.last_scanout_candidate != candidate
    {
        surface.last_scanout_promoted = Some(promoted);
        surface.last_scanout_candidate = candidate;
        let output_name = surface.output.name();
        let element_count = elements.len();
        // `tagged` distinguishes "client says it is SDR" from "client said
        // nothing", which `fullscreen_kind` collapses. The one-shot warning in
        // color_management only ever reports the FIRST frame, and image
        // descriptions are created asynchronously -- so a first-frame miss
        // proves nothing, and silence afterwards was reading as failure twice
        // over. This line fires on every candidate change, so a client that
        // tags late shows up here.
        let tagged = fullscreen_candidate_surface(state, &surface.output)
            .map(|s| crate::color_management::surface_description_present(&s));
        tracing::info!(
            "direct-scanout on {output_name}: promoted = {promoted} ({element_count} elements,              fullscreen = {fullscreen_kind:?}, candidate tagged = {tagged:?})",
        );
        if !promoted && fullscreen_kind.is_some() {
            for (id, st) in frame.states.states.iter() {
                tracing::info!("  element {id:?}: {:?}", st.presentation_state);
            }
            // Spec B: distinguish "client never got a scanout tranche to
            // allocate against" from "client got one and ignored it" --
            // otherwise a missing/empty tranche and a stubborn client look
            // identical in the log above.
            match surface.dmabuf_feedback.as_ref() {
                Some(fb) => tracing::info!(
                    "  dmabuf scanout tranche: {} format(s)",
                    fb.scanout_format_count,
                ),
                None => tracing::info!("  dmabuf scanout feedback: none built for this output"),
            }
            log_scanout_format_mismatch(state, surface, &frame.states);
        }
    }

    // Spec B: keep each surface's primary-scanout-output tracking current
    // with *this* frame's `RenderElementStates`, then tell it which dmabuf
    // feedback (render-optimal vs scanout-capable) to allocate against next.
    // Mirrors anvil's `update_primary_scanout_output` + `post_repaint`
    // (`state.rs:1079-1110`, `906-962`) in the same two-step order: the
    // compare fn needs this frame's states, and `select_dmabuf_feedback`
    // needs the primary-scanout-output write to have already landed.
    //
    // Placement: inline here, not threaded out to the `send_frame` loop in
    // `render()` (udev.rs ~1040-1073) -- `render_surface` already owns `&mut
    // RubixState` (`state`) and `&mut SurfaceData` (`surface`) as disjoint
    // parameters, so this needs no new borrow and no change to
    // `render_surface`'s `Result<bool, _>` return type, which the HDR
    // early-returns above depend on. Feedback is sent only from this, the
    // plain `render_frame` path: the HDR composite path
    // (`hdr_decode_pass`) already returned above, and its output is
    // a single opaque texture element that can never be scanned out, so
    // there's nothing meaningful to select between there.
    // Windows and layer surfaces are different types with the same two calls.
    macro_rules! update_scanout_feedback {
        ($surf:expr) => {
            $surf.with_surfaces(|wl_surface, states| {
                update_surface_primary_scanout_output(
                    wl_surface,
                    &surface.output,
                    states,
                    None,
                    &frame.states,
                    default_primary_scanout_output_compare,
                );
            });
            if let Some(fb) = surface.dmabuf_feedback.as_ref() {
                $surf.send_dmabuf_feedback(&surface.output, surface_primary_scanout_output, |wl_surface, _| {
                    select_dmabuf_feedback(wl_surface, &frame.states, &fb.render_feedback, &fb.scanout_feedback)
                });
            }
        };
    }
    for window in state.space.elements() {
        update_scanout_feedback!(window);
    }
    for layer in layer_map_for_output(&surface.output).layers() {
        update_scanout_feedback!(layer);
    }

    if frame.is_empty {
        return Ok(false);
    }

    // Collected AFTER render_frame so the element states describe this frame,
    // and handed to queue_frame as the flip's user data -- it comes back in
    // `frame_finish` when the page flip completes.
    let feedback = take_frame_feedback(state, &surface.output, Some(&frame.states));
    surface
        .drm_output
        .queue_frame(Some(feedback))
        .map_err(classify_frame_error)?;
    Ok(true)
}

/// The fullscreen window that exclusively covers `output`, plus the decode
/// kind it declares, if any. Stricter than the old origin-point test: the
/// window's bbox must actually contain the whole output geometry, which is
/// the same condition `DrmCompositor` requires for primary-plane promotion.
/// Cheap -- no renderer work, just `Space`/surface-state lookups.
/// Frame callbacks for every window and layer surface on `output`, so clients
/// keep producing content. Layer surfaces (bars, wallpapers) need them too, or
/// they paint their first buffer and freeze.
pub(crate) fn send_frames(space: &Space<Window>, output: &Output, elapsed: Duration) {
    space.elements().for_each(|window| {
        window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()))
    });
    let map = layer_map_for_output(output);
    for layer in map.layers() {
        layer.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
    }
}

/// Gather this frame's presentation-feedback callbacks for `output`.
///
/// Every surface that contributed to the frame and whose primary scan-out
/// output is this one hands over its pending `wp_presentation_feedback`
/// requests; they are fired later, from the DRM page-flip handler, once the
/// frame has actually reached the display.
///
/// The `ZeroCopy` flag is set per surface from the render-element states, so a
/// directly-scanned-out buffer is reported as such -- that is real information
/// for a client doing frame pacing, not decoration.
fn take_frame_feedback(
    state: &RubixState,
    output: &Output,
    render_states: Option<&RenderElementStates>,
) -> OutputPresentationFeedback {
    let mut feedback = OutputPresentationFeedback::new(output);
    let flags = |surface: &WlSurface, _: &_| match render_states {
        Some(states) => surface_presentation_feedback_flags_from_states(surface, None, states),
        // The HDR paths composite everything into the 16F offscreen and
        // re-encode, so no client buffer is ever scanned out directly --
        // claiming ZeroCopy there would be a lie.
        None => wp_presentation_feedback::Kind::empty(),
    };
    for window in state.space.elements() {
        window.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, flags);
    }
    for layer in layer_map_for_output(output).layers() {
        layer.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, flags);
    }
    feedback
}

/// The `WlSurface` of the fullscreen scanout candidate on `output`.
///
/// Companion to [`fullscreen_candidate_id`]; the diagnostic needs the surface
/// itself to ask whether it carries a color-management description.
fn fullscreen_candidate_surface(
    state: &RubixState,
    output: &Output,
) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
    let id = fullscreen_candidate_id(state, output)?;
    state
        .windows
        .get(&id)
        .and_then(|w| w.wl_surface())
        .map(|s| s.into_owned())
}

/// The window id `fullscreen_scanout_target` would pick for `output`.
///
/// Same ownership (fullscreen ON this output) and containment tests, returning
/// the identity rather than the decode kind, so the diagnostic can tell "a different client is the candidate now" from
/// "the same one is still failing".
fn fullscreen_candidate_id(state: &RubixState, output: &Output) -> Option<u32> {
    let output_geo = state.space.output_geometry(output)?;
    state.fullscreen_windows.iter().copied().find(|id| {
        state.is_fullscreen_on(*id, output)
            && state
                .windows
                .get(id)
                .and_then(|window| state.space.element_bbox(window))
                .is_some_and(|bbox| bbox.contains_rect(output_geo))
    })
}

fn fullscreen_scanout_target(state: &RubixState, output: &Output, hdr_capable: bool) -> Option<DecodeKind> {
    // The lock screen composites; no window's buffer may reach a plane.
    if state.session_lock.is_locked() {
        return None;
    }
    let output_geo = state.space.output_geometry(output)?;
    state.fullscreen_windows.iter().find_map(|id| {
        if !state.is_fullscreen_on(*id, output) {
            return None;
        }
        let window = state.windows.get(id)?;
        let bbox = state.space.element_bbox(window)?;
        if !bbox.contains_rect(output_geo) {
            return None;
        }
        let kind = window
            .wl_surface()
            .map(|s| surface_decode_kind(&s))
            .unwrap_or(DecodeKind::Sdr);
        // An HDR-capable output landing on the SDR path is the case worth
        // explaining: it is either genuinely SDR content, or an HDR client that
        // was never given a way to tag itself. Only the latter is a bug, and
        // they are identical from here without asking.
        if hdr_capable && !kind.is_hdr() {
            if let Some(surface) = window.wl_surface() {
                crate::color_management::note_untagged_fullscreen(&surface, &output.name());
            }
        }
        Some(kind)
    })
}

/// Cheap pre-check: does any window contributing to `output` currently
/// declare an HDR (ST 2084 PQ) color-management description? No renderer
/// work -- just `Space`/surface-state lookups -- so it's safe to run on
/// every frame of every `hdr = true` output, including the common case where
/// the answer is "no" (plain desktop use). Layer-shell surfaces, ghosts, and
/// the cursor never carry HDR content (compositor/shell chrome), so only
/// space windows need checking. Filters by output-region bbox overlap, same
/// as `Space::render_elements_for_region`, so a window tiled on a DIFFERENT
/// output doesn't wrongly force this one onto the slow path.
/// Whether this output has to tone-map HDR surfaces down to sRGB itself.
///
/// True only for an output that is **not** HDR-capable but has HDR content on
/// it. An HDR output does the conversion properly through its linear pipeline
/// (decode into the 16F offscreen, encode to PQ), and an SDR output with no HDR
/// content has nothing to convert -- both take the plain program.
///
/// Split out from `render_surface` purely to pin the truth table: the failure
/// mode of getting it backwards is silent, and looks like a plausible colour
/// shift rather than an error.
pub(crate) fn sdr_tonemap_needed(output_is_hdr: bool, has_hdr_content: bool) -> bool {
    !output_is_hdr && has_hdr_content
}

pub(crate) fn output_has_hdr_content(state: &RubixState, output: &Output) -> bool {
    // The compositor's own wallpaper counts, and is checked first because it is
    // the cheapest test and the most likely source of HDR content on an
    // otherwise ordinary desktop -- see src/wallpaper.rs.
    if state.wallpaper.output_has_hdr(&output.name()) {
        return true;
    }
    let Some(region) = state.space.output_geometry(output) else {
        return false;
    };
    let window_is_hdr = state.space.elements().any(|window| {
        state
            .space
            .element_bbox(window)
            .is_some_and(|bbox| region.overlaps(bbox))
            && window
                .wl_surface()
                .is_some_and(|s| surface_decode_kind(&s).is_hdr())
    });
    if window_is_hdr {
        return true;
    }
    // Layer surfaces can declare HDR too. A wallpaper tool on the background
    // layer is the realistic case -- an HDR wallpaper needs no toolkit support
    // beyond what mpv-style players already have -- but a bar or overlay that
    // grows color management gets the same treatment for free. Layers are
    // per-output by construction, so no region test is needed.
    let map = layer_map_for_output(output);
    map.layers()
        .any(|layer| surface_decode_kind(layer.wl_surface()).is_hdr())
}

/// Element gather for HDR Phase 1b's composite pass: same front-to-back
/// z-order as `render_surface`'s plain `elements` (cursor, overlay, top,
/// ghosts, scaled, space, backdrops, bottom, background, wallpaper). Unlike
/// the per-window gather this replaces, no element is tagged for a
/// caller-side partition any more -- `hdr_decode_pass` installs
/// nothing itself, so every element here must already carry its own decode
/// program (see `RoundedElement`), installed via `draw`'s
/// `gles.override_default_tex_program` call.
///
/// Space windows and their backdrop quads, the cursor, the four layer-shell
/// layers and the wallpaper are all assembled by
/// `crate::compose::compose_output_elements` with `SpaceMode::HdrComposite`
/// and `WrapMode::HdrComposite`, which resolves each window to
/// `RoundMode::Decode(its own DecodeKind)`, each backdrop to `hdr_pass:
/// true`, the cursor and layer surfaces to `Decode(Sdr)`/their own declared
/// kind respectively (`surface_decode_kind`) -- since a layer surface that
/// declares a transfer function, an HDR wallpaper tool on the background
/// layer being the real case, has made a statement about its content this
/// pass must not ignore -- and the wallpaper to the `DecodeKind` its own
/// `element()` call returns. Only ghost + reveal-tween elements are gathered
/// here, ahead of the call, because `SpaceMode::HdrComposite` makes
/// `decorate_window`'s `needs_program` unconditional -- every tween element
/// already carries its own program and must not be re-wrapped.
fn gather_hdr_composite_elements<'a>(
    state: &RubixState,
    renderer: &mut RubixRenderer<'a>,
    output: &Output,
    scale: f64,
    wallpaper_sdr_tonemap: bool,
    suppress_chrome: bool,
) -> Vec<RubixRenderElement<RubixRenderer<'a>>> {
    // Compiled once, before anything below borrows the renderer again.
    // `None` means rounding is off or its shaders failed to build -- on this
    // pass that is not merely cosmetic, since `RoundedElement` is also the
    // only program installer available. An element that would have needed a
    // non-Sdr decode draws through whatever program the previous element
    // left active instead, which can misrender colour badly. There is no
    // better fallback than drawing unwrapped, and `round_shaders` has
    // already logged the compile failure once.
    let round = crate::rounding::round_shaders(renderer.as_mut());

    // Ghost + reveal-tween elements are built inside compose: under
    // `SpaceMode::HdrComposite` each resolves to its own declared `DecodeKind`
    // the same way an ordinary window does (a ghost or reveal copy of an HDR
    // client must decode as HDR too), and `decorate_window`'s `needs_program`
    // is unconditional, so they already carry their program and are not
    // re-wrapped.
    let elements = crate::compose::compose_output_elements(
        state,
        renderer,
        output,
        crate::compose::ComposeOptions {
            scale,
            space_mode: crate::rounding::SpaceMode::HdrComposite,
            wrap: crate::compose::WrapMode::HdrComposite { round: &round, wallpaper_sdr_tonemap },
            include_wallpaper: true,
            cursor: crate::compose::CursorMode::OutputLocal,
            include_tweens: true,
            suppress_chrome,
        },
    );
    crate::decoration::prune_ring_cache(state);
    elements
}

/// Shared HDR resource prep for the decode pass: compile the two remaining HDR
/// shaders once (cached on `SurfaceData::hdr_shaders` forever after) and
/// (re)allocate the linear 16F offscreen when the output's mode size has
/// changed (or on first use) -- never per frame either way. Any failure
/// (compile or bind) returns `Err` and leaves `surface.hdr_offscreen`/
/// `hdr_shaders` exactly as they were (pre-first-success: stays `None` so
/// the next frame retries from scratch; failure after caching once: caches
/// stay warm, this frame's HDR pass is just skipped).
fn ensure_hdr_resources(
    surface: &mut SurfaceData,
    renderer: &mut RubixRenderer<'_>,
) -> Result<HdrShaders, String> {
    if surface.hdr_shaders.is_none() {
        let gles: &mut GlesRenderer = renderer.as_mut();
        let shaders =
            compile_hdr_shaders(gles).map_err(|e| format!("HDR shader compile failed: {e:?}"))?;
        surface.hdr_shaders = Some(shaders);
    }
    let shaders = surface.hdr_shaders.clone().expect("just set above");

    let mode = surface
        .output
        .current_mode()
        .ok_or_else(|| "output has no mode".to_string())?;
    let phys_size = Size::<i32, BufferCoord>::from((mode.size.w, mode.size.h));
    let needs_resize = surface
        .hdr_offscreen
        .as_ref()
        .map(|o| o.size != phys_size)
        .unwrap_or(true);
    if needs_resize {
        // Drop the stale target first so its GL resources are released
        // before asking the driver for a new one of a different size.
        surface.hdr_offscreen = None;
        let mut bind_errors = Vec::new();
        for &fourcc in HDR_OFFSCREEN_FORMATS {
            match Offscreen::<GlesTexture>::create_buffer(renderer, fourcc, phys_size) {
                Ok(texture) => {
                    surface.hdr_offscreen = Some(HdrOffscreen {
                        texture,
                        size: phys_size,
                        // `Transform::Normal`, not `surface.output
                        // .current_transform()`: `elements` are already built
                        // in the same plain physical space `drm_output
                        // .render_frame` (the encode call below) expects and
                        // re-transforms internally on its own -- baking the
                        // output's transform in here too would rotate/flip
                        // twice. Mirrors `screencopy.rs::copy_output`'s
                        // proven "re-render into an offscreen of output
                        // size" pattern (screencopy.rs:343-354).
                        damage_tracker: OutputDamageTracker::new(
                            Size::<i32, Physical>::from((mode.size.w, mode.size.h)),
                            1.0,
                            Transform::Normal,
                        ),
                    });
                    break;
                }
                Err(e) => bind_errors.push(format!("{fourcc:?}: {e:?}")),
            }
        }
        if surface.hdr_offscreen.is_none() {
            return Err(format!("HDR offscreen bind failed: {}", bind_errors.join("; ")));
        }
    }
    Ok(shaders)
}

/// Shared HDR encode pass for both decode paths: the linear 16F offscreen,
/// wrapped as a single fullscreen `RubixRenderElement::Texture`, goes through
/// the SAME `drm_output.render_frame` call the non-HDR path uses, with the
/// renderer-global override set to the (Phase 1b: now bare-PQ, no uniforms)
/// encode shader. Stable `Id` plus an explicit `DamageBag`, so the encode
/// reports exactly the region that changed rather than fabricating full-output
/// damage every frame (see `HdrOffscreen`'s doc for what that used to cost).
/// `FrameFlags::empty()` forces GL composition so the
/// encode shader can't be bypassed by direct-scanout promotion (see
/// `compositor/mod.rs:2880-2911`'s scanout-eligibility check).
fn encode_pass(
    surface: &mut SurfaceData,
    renderer: &mut RubixRenderer<'_>,
    shaders: &HdrShaders,
    feedback: &mut Option<OutputPresentationFeedback>,
) -> Result<bool, String> {
    let texture = {
        let offscreen = surface.hdr_offscreen.as_ref().expect("just ensured above");
        offscreen.texture.clone()
    };
    let gles: &mut GlesRenderer = renderer.as_mut();
    let context_id = gles.context_id();
    // Stable id plus real damage, so `render_frame` re-encodes and re-scans-out
    // only what changed. A fresh `Id` here -- which is what this did -- makes
    // the element brand new every frame, which fabricates full-output damage,
    // which queues a flip, whose VBlank schedules another render: the HDR path
    // could never go idle.
    let texture_element = TextureRenderElement::from_texture_with_damage(
        surface.hdr_encode_id.clone(),
        context_id,
        Point::<f64, Physical>::from((0.0, 0.0)),
        texture,
        1,
        Transform::Normal,
        None,
        None,
        None,
        None,
        surface.hdr_encode_damage.snapshot(),
        Kind::Unspecified,
    );
    // Phase 1b: the encode shader dropped `sdr_white_nits` (moved into the
    // SDR decode) -- no uniforms now.
    gles.set_default_tex_program_override(Some((shaders.encode.clone(), Vec::new())));
    let encode_elements = [RubixRenderElement::Texture(texture_element)];
    let render_result =
        surface
            .drm_output
            .render_frame(gles, &encode_elements, [0.0, 0.0, 0.0, 1.0], FrameFlags::empty());
    {
        let gles: &mut GlesRenderer = renderer.as_mut();
        gles.set_default_tex_program_override(None);
    }
    let frame = render_result.map_err(|e| format!("HDR encode render_frame: {e:?}"))?;
    if frame.is_empty {
        return Ok(false);
    }
    // `.take()`, so an error before this point leaves the feedback with the
    // caller to discard. Dropping it silently would destroy the callbacks with
    // neither a `presented` nor a `discarded` event, leaving the client waiting.
    surface
        .drm_output
        .queue_frame(feedback.take())
        .map_err(|e| format!("HDR encode queue_frame: {e:?}"))?;
    Ok(true)
}

/// The decode half of the HDR pipeline: `elements` -> linear 16F offscreen,
/// through the offscreen's own damage tracker (age 1, since the texture
/// persists between frames). Returns the damage the tracker found, `None` when
/// nothing changed (nothing was drawn). `force_full` repaints everything.
///
/// Solids are never HDR, so one renderer-wide solid-color transform
/// (`sdr_solid_transform`, live nits) serves the whole pass. Texture programs
/// come one of two ways:
/// - `per_element_programs`: HDR content is present, so no single decode fits.
///   Every element is a `RoundedElement` (or a shader-supplying type like
///   `BorderRing`) built by `gather_hdr_composite_elements`, and installs its
///   own program inside its own `draw`; this function installs none.
/// - otherwise the SDR decode (carrying `sdr_white_nits`) is set renderer-wide
///   around the render call.
/// Both renderer-wide overrides are cleared afterwards, win or lose, so they
/// never leak into the next frame or other outputs sharing this renderer.
///
/// Any failure resets the tracker: it records the new element state before
/// drawing, so after an error it would claim an offscreen that was not updated.
fn hdr_decode_pass<'a>(
    surface: &mut SurfaceData,
    renderer: &mut RubixRenderer<'a>,
    shaders: &HdrShaders,
    elements: &[RubixRenderElement<RubixRenderer<'a>>],
    sdr_white_nits: f32,
    per_element_programs: bool,
    force_full: bool,
) -> Result<(Option<Vec<Rectangle<i32, Physical>>>, RenderElementStates), String> {
    {
        let gles: &mut GlesRenderer = renderer.as_mut();
        if !per_element_programs {
            gles.set_default_tex_program_override(Some((
                shaders.decode_sdr.clone(),
                vec![Uniform::new("sdr_white_nits", sdr_white_nits)],
            )));
        }
        gles.set_solid_color_transform(Some(Box::new(sdr_solid_transform(sdr_white_nits))));
    }
    let offscreen = surface.hdr_offscreen.as_mut().expect("just ensured above");
    if force_full {
        offscreen.reset_tracker();
    }
    let result: Result<(Option<Vec<Rectangle<i32, Physical>>>, RenderElementStates), String> = (|| {
        let mut fb = renderer
            .bind(&mut offscreen.texture)
            .map_err(|e| format!("HDR offscreen bind: {e:?}"))?;
        offscreen
            .damage_tracker
            .render_output(renderer, &mut fb, 1, elements, [0.0, 0.0, 0.0, 1.0])
            .map(|r| (r.damage.filter(|d| !d.is_empty()).cloned(), r.states))
            .map_err(|e| format!("HDR decode render_output: {e:?}"))
    })();
    {
        let gles: &mut GlesRenderer = renderer.as_mut();
        gles.set_default_tex_program_override(None);
        gles.set_solid_color_transform(None);
    }
    if result.is_err() {
        offscreen.reset_tracker();
    }
    result
}

/// VBlank handler: a queued flip completed. Ack it to the `DrmOutput`, then
/// schedule the next frame (throttled to just under the refresh interval).
fn frame_finish(
    udev: &Rc<RefCell<UdevData>>,
    node: DrmNode,
    crtc: crtc::Handle,
    metadata: &mut Option<DrmEventMetadata>,
) {
    let frame_duration = {
        let mut guard = udev.borrow_mut();
        let Some(backend) = guard.backends.get_mut(&node) else {
            return;
        };
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        let frame_duration = surface.frame_duration;
        match surface.drm_output.frame_submitted() {
            Ok(feedback) => {
                surface.flip_pending_since = None;
                if feedback.is_some() {
                    surface.flip_stalls = 0;
                }
                if !surface.presented_once {
                    surface.presented_once = true;
                    tracing::info!(
                        "startup: first frame presented on {} at {:.3}s",
                        surface.output.name(),
                        crate::since_start()
                    );
                }
                // wp_presentation: the frame is on screen now, so every callback
                // collected for it gets its `presented` event.
                //
                // Times come from the DRM event where the driver supplied one --
                // that is the actual scanout timestamp on CLOCK_MONOTONIC, which
                // is the clock the global was created with, so no conversion. A
                // driver that reports no time forces the fallback below; using
                // "now" there is a small lie, but a far smaller one than never
                // answering, which would hang any client on VK_KHR_present_wait.
                if let Some(mut feedback) = feedback.flatten() {
                    let (time, flags, seq) = match metadata.as_ref().map(|m| (m.time, m.sequence)) {
                        Some((DrmEventTime::Monotonic(time), seq)) => (
                            Time::<Monotonic>::from(time),
                            wp_presentation_feedback::Kind::Vsync
                                | wp_presentation_feedback::Kind::HwClock
                                | wp_presentation_feedback::Kind::HwCompletion,
                            seq,
                        ),
                        // Realtime, or no metadata at all: the driver's clock is
                        // not the one this global was created with, so read our
                        // own instead of converting. The Vsync flag still holds;
                        // HwClock/HwCompletion do not, and are not claimed.
                        other => (
                            Clock::<Monotonic>::new().now(),
                            wp_presentation_feedback::Kind::Vsync,
                            other.map(|(_, seq)| seq).unwrap_or(0),
                        ),
                    };
                    feedback.presented(time, Refresh::Fixed(frame_duration), seq as u64, flags);
                }
            }
            Err(e) => tracing::warn!("frame_submitted error on {crtc:?}: {e}"),
        }
        frame_duration
    };

    // Repaint a touch before the next scanout so the buffer is ready in time.
    let delay = frame_duration.mul_f64(0.6);
    schedule_render(udev, node, crtc, delay);
}

/// How long a queued flip may go without its VBlank before the surface is declared stalled.
/// The NVIDIA kernel driver gives up on a flip after about 3 s and then never delivers the
/// event, which leaves the output frozen with nothing scheduled to notice.
const FLIP_WATCHDOG: Duration = Duration::from_secs(1);

/// Stalls in a row (no flip completing between them) after which resetting the one surface
/// is judged hopeless and the whole device is rebuilt.
const FLIP_STALLS_BEFORE_REBUILD: u32 = 3;

fn arm_flip_watchdog(
    loop_handle: &LoopHandle<'static, RubixState>,
    udev: &Rc<RefCell<UdevData>>,
    node: DrmNode,
    crtc: crtc::Handle,
    delay: Duration,
) -> Option<RegistrationToken> {
    let udev = udev.clone();
    match loop_handle.insert_source(Timer::from_duration(delay), move |_, _, data| {
        flip_watchdog_fired(&udev, data, node, crtc);
        TimeoutAction::Drop
    }) {
        Ok(token) => Some(token),
        Err(e) => {
            tracing::warn!("failed to arm flip watchdog for {crtc:?}: {e}");
            None
        }
    }
}

/// The watchdog timer for `crtc` expired. If its flip is still unacked, smithay's
/// `DrmCompositor` is stuck holding a `pending_frame` that `frame_submitted` alone will never
/// clear (the VBlank that calls it is not coming), and every further `queue_frame` only
/// parks behind it. `reset_state` re-reads the CRTC from the kernel and forces the next
/// frame to be a full one; `frame_submitted` then retires the stale pending frame itself.
fn flip_watchdog_fired(udev: &Rc<RefCell<UdevData>>, data: &mut RubixState, node: DrmNode, crtc: crtc::Handle) {
    let rebuild;
    {
        let mut guard = udev.borrow_mut();
        let udev_data = &mut *guard;
        let loop_handle = udev_data.loop_handle.clone();
        let Some(backend) = udev_data.backends.get_mut(&node) else {
            return;
        };
        let (path, generation) = (backend.path.clone(), backend.generation);
        let Some(surface) = backend.surfaces.get_mut(&crtc) else {
            return;
        };
        surface.flip_watchdog = None;
        let Some(since) = surface.flip_pending_since else {
            return;
        };
        let age = since.elapsed();
        if age < FLIP_WATCHDOG {
            surface.flip_watchdog = arm_flip_watchdog(&loop_handle, udev, node, crtc, FLIP_WATCHDOG - age);
            return;
        }

        surface.flip_pending_since = None;
        surface.flip_stalls += 1;
        if surface.flip_stalls == 1 {
            tracing::warn!(
                "page flip on {} ({crtc:?}) not acknowledged after {age:?}; resetting the surface",
                surface.output.name(),
            );
        } else {
            tracing::debug!("page flip on {crtc:?} stalled again ({} in a row)", surface.flip_stalls);
        }
        surface.drm_output.with_compositor(|comp| {
            comp.reset_buffer_ages();
            if let Err(e) = comp.reset_state() {
                tracing::warn!("reset_state on {crtc:?} after a stalled flip failed: {e}");
            }
        });
        if let Err(e) = surface.drm_output.frame_submitted() {
            tracing::warn!("retiring the stalled frame on {crtc:?} failed: {e}");
        }
        if let Some(offscreen) = surface.hdr_offscreen.as_mut() {
            offscreen.reset_tracker();
        }

        rebuild = surface.flip_stalls >= FLIP_STALLS_BEFORE_REBUILD;
        if rebuild {
            if data.pending_gpu_recovery.is_some() {
                return;
            }
            tracing::warn!(
                "{crtc:?} stalled {} page flips in a row -- rebuilding {node}",
                surface.flip_stalls,
            );
            data.pending_gpu_recovery = Some((node, path, generation));
        }
    }
    if rebuild {
        schedule_gpu_recovery(udev, node, gpu_recovery_backoff(data.gpu_recovery_failures));
    } else {
        schedule_render(udev, node, crtc, Duration::ZERO);
    }
}

/// How long an output with nothing to draw waits before rendering anyway. Redraws are
/// event-driven; this only bounds the damage of a state change that forgot to nudge.
const IDLE_HEARTBEAT: Duration = Duration::from_secs(1);

/// Request a repaint of `outputs` (`None` = every live CRTC) without letting a burst of
/// requests run the pipeline faster than the refresh rate: skipped while a queued flip's
/// VBlank is about to render anyway, otherwise delayed until `last_render` + 0.6 frame --
/// the same lead the VBlank handler uses. Content nudges (client commits, pointer motion,
/// model changes) go through here; rare one-shot triggers use `nudge_all_renders`.
pub(crate) fn nudge_paced(udev: &Rc<RefCell<UdevData>>, outputs: Option<&[Output]>) {
    let now = Instant::now();
    let targets: Vec<(DrmNode, crtc::Handle, Duration)> = {
        let Ok(guard) = udev.try_borrow() else { return };
        guard
            .backends
            .iter()
            .flat_map(|(node, backend)| backend.surfaces.iter().map(move |(crtc, s)| (*node, *crtc, s)))
            .filter(|(_, _, s)| !s.power_off)
            .filter(|(_, _, s)| outputs.is_none_or(|list| list.contains(&s.output)))
            .filter(|(_, _, s)| {
                !s.flip_pending_since.is_some_and(|t| now.duration_since(t) < s.frame_duration * 4)
            })
            .map(|(node, crtc, s)| {
                let due = s.last_render + s.frame_duration.mul_f64(0.6);
                (node, crtc, due.saturating_duration_since(now))
            })
            .collect()
    };
    for (node, crtc, delay) in targets {
        schedule_render(udev, node, crtc, delay);
    }
}

/// Force an immediate repaint of every live CRTC. Used by screencopy: a capture
/// must produce the *next* frame even when the screen is idle, or the client
/// blocks forever. Collect the (node, crtc) targets under a short borrow, then
/// schedule outside it -- `schedule_render` re-borrows `udev` for the loop handle.
pub(crate) fn nudge_all_renders(udev: &Rc<RefCell<UdevData>>) {
    let targets: Vec<(DrmNode, crtc::Handle)> = {
        // Already borrowed means we are inside a render pass (e.g. a bar menu
        // opening from step_animations). That pass draws the change itself and
        // keeps rendering while animations run, so there is nothing to nudge.
        let Ok(guard) = udev.try_borrow() else { return };
        guard
            .backends
            .iter()
            .flat_map(|(node, backend)| backend.surfaces.keys().map(move |crtc| (*node, *crtc)))
            .collect()
    };
    for (node, crtc) in targets {
        schedule_render(udev, node, crtc, Duration::ZERO);
    }
}

/// Power one output (`output_name = Some(name)`), or every output
/// (`output_name = None`, the idle timer's and CLI's "all" case), on this
/// backend on or off. This is a real DPMS-equivalent (the panel is OLED -- a
/// black-filled framebuffer left it lit), not a software blank: off
/// atomically disables the CRTC via `DrmCompositor::clear` (resets every
/// plane, disables the connectors, disables the crtc -- `ACTIVE=0` -- in one
/// atomic commit); on resets the swapchain's buffer ages (forcing full damage
/// on the next frame instead of trusting stale age tracking against a panel
/// that was just dark) and clears the surface's cached `applied_connector_hdr`
/// (plus the HDR offscreen's damage tracker), which makes `render_surface` treat the next
/// frame as a color-state change and re-run
/// `set_hdr_output_properties`/`set_sdr_output_properties` through its normal
/// compare-and-apply path -- no separate resume path, same one the initial
/// modeset and the HDR toggle already use. `DrmCompositor::clear`'s own doc
/// comment: "Calling queue_frame will re-enable", which is exactly what the
/// scheduled render below does.
///
/// Per-surface `power_off` (see `SurfaceData`) is the sole authority on power
/// state -- idempotent by construction: a surface already in the requested
/// state is skipped and does not appear in the returned list. Callers
/// (`RubixState::set_screen_power`) use an empty return to know nothing
/// actually changed, so they don't re-arm the idle timer or emit a spurious
/// wlr-output-power `mode` event for a no-op call.
pub(crate) fn set_screen_power(
    udev: &Rc<RefCell<UdevData>>,
    on: bool,
    output_name: Option<&str>,
) -> Vec<(Output, bool)> {
    let mut changed: Vec<(Output, bool)> = Vec::new();
    let mut wake_targets: Vec<(DrmNode, crtc::Handle)> = Vec::new();
    {
        let mut guard = udev.borrow_mut();
        for (node, backend) in guard.backends.iter_mut() {
            for (crtc, surface) in backend.surfaces.iter_mut() {
                if let Some(name) = output_name {
                    if surface.output.name() != name {
                        continue;
                    }
                }
                // Pulled out as a pure function (`power_transition`, below)
                // purely so this decision is unit-testable without a real
                // DRM device -- see the `#[cfg(test)] mod tests` at the
                // bottom of this file.
                let Some(new_power_off) = power_transition(surface.power_off, on) else {
                    continue;
                };
                if on {
                    surface.drm_output.with_compositor(|comp| comp.reset_buffer_ages());
                    surface.applied_connector_hdr = None;
                    surface.applied_connector_fullscreen = false;
                    surface.fullscreen_gone_at = None;
                    surface.color_state_deferred = false;
                    surface.color_state_failures = 0;
                    surface.color_state_failed_for = None;
                    // The HDR offscreen's damage tracker is separate from the
                    // swapchain buffer ages reset above. It survived the blank
                    // still believing the last frame's elements are on screen, so
                    // it would report nothing to do and skip the encode on the
                    // first frame back. A fresh tracker reports full damage.
                    if let Some(offscreen) = surface.hdr_offscreen.as_mut() {
                        offscreen.reset_tracker();
                    }
                    surface.power_off = new_power_off;
                    wake_targets.push((*node, *crtc));
                } else {
                    if let Err(e) = surface.drm_output.with_compositor(|comp| comp.clear()) {
                        tracing::warn!("screen power off: failed to clear {crtc:?}: {e}");
                        continue;
                    }
                    surface.power_off = new_power_off;
                }
                changed.push((surface.output.clone(), surface.power_off));
            }
        }
    }

    for (node, crtc) in wake_targets {
        schedule_render(udev, node, crtc, Duration::ZERO);
    }
    changed
}

/// Pure per-output power-transition policy: given the surface's current
/// `power_off` and the requested `on`, should anything change, and to what?
/// `None` means "already in the requested state" -- the idempotent no-op
/// path `set_screen_power` uses to skip a surface without touching DRM or
/// reporting a spurious transition. `on` and `power_off` are meant to be
/// logical opposites when matched (`on = true` <=> `power_off = false`), so
/// a mismatch is exactly the "needs to change" case.
fn power_transition(currently_off: bool, on: bool) -> Option<bool> {
    let matches_already = currently_off != on;
    if matches_already {
        None
    } else {
        Some(!on)
    }
}

/// Every known output's `(name, is_off)`, read fresh from `SurfaceData::
/// power_off` -- the single per-output source of truth `set_screen_power`
/// above writes to. Backs `RubixState::output_power_status`
/// (`any_output_off`/`all_outputs_off`/`output_is_off`) and
/// `ipc::Request::ScreenStatus`.
pub(crate) fn output_power_status(udev: &Rc<RefCell<UdevData>>) -> Vec<(String, bool)> {
    udev.borrow()
        .backends
        .values()
        .flat_map(|backend| backend.surfaces.values())
        .map(|surface| (surface.output.name(), surface.power_off))
        .collect()
}

/// Every known output's `power_off` flag, without cloning names. The flags are
/// handed to `f` as an iterator because they borrow the `UdevData` cell.
pub(crate) fn with_power_flags<R>(
    udev: &Rc<RefCell<UdevData>>,
    f: impl FnOnce(&mut dyn Iterator<Item = bool>) -> R,
) -> R {
    let data = udev.borrow();
    let mut flags = data
        .backends
        .values()
        .flat_map(|backend| backend.surfaces.values())
        .map(|surface| surface.power_off);
    f(&mut flags)
}

/// Arm a one-shot timer that renders `(node, crtc)` after `delay`. All render
/// entry points funnel through here so the borrow discipline stays in one place.
/// The timer closure captures its own `udev` clone and reaches `&mut RubixState`
/// directly through the loop's shared calloop data, exactly like every other source.
fn schedule_render(udev: &Rc<RefCell<UdevData>>, node: DrmNode, crtc: crtc::Handle, delay: Duration) {
    // At most one pending render timer per output, immediate or delayed. Every render reschedules
    // itself while animating or border-ticking, and the vblank handler, bar wakes and nudges each
    // schedule their own, so letting them stack spawned extra self-perpetuating render loops that
    // never died (a border tick never stops) and piled up renders per vblank. An earlier request
    // replaces the pending timer; a later or equal one is dropped. Anything dropped is
    // re-requested by the render that fires first, which recomputes its own wakes.
    let key = (node, crtc);
    let due = Instant::now() + delay;
    let pending = PENDING_RENDER.with_borrow(|p| p.get(&key).map(|(at, _)| *at));
    let loop_handle = udev.borrow().loop_handle.clone();
    match render_coalesce(pending, due) {
        RenderCoalesce::Keep => return,
        RenderCoalesce::Replace => {
            if let Some((_, token)) = PENDING_RENDER.with_borrow_mut(|p| p.remove(&key)) {
                loop_handle.remove(token);
            }
        }
        RenderCoalesce::Arm => {}
    }
    let udev = udev.clone();
    let timer = if delay.is_zero() {
        Timer::immediate()
    } else {
        Timer::from_duration(delay)
    };
    match loop_handle.insert_source(timer, move |_, _, data| {
        PENDING_RENDER.with_borrow_mut(|p| p.remove(&key));
        let render_start = Instant::now();
        render(&udev, data, node, crtc);
        log_if_slow("render", render_start);
        TimeoutAction::Drop
    }) {
        Ok(token) => {
            PENDING_RENDER.with_borrow_mut(|p| p.insert(key, (due, token)));
        }
        Err(e) => tracing::warn!("failed to schedule render for {crtc:?}: {e}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RenderCoalesce {
    Arm,
    Replace,
    Keep,
}

/// Pure decision for `schedule_render`: given the pending timer's due time (if any) and the
/// requested one, arm fresh, replace the pending timer, or keep it.
fn render_coalesce(pending: Option<Instant>, due: Instant) -> RenderCoalesce {
    match pending {
        None => RenderCoalesce::Arm,
        Some(at) if due < at => RenderCoalesce::Replace,
        Some(_) => RenderCoalesce::Keep,
    }
}

thread_local! {
    /// The one pending render timer per output (due time and its loop token); see `schedule_render`.
    static PENDING_RENDER: RefCell<std::collections::HashMap<(DrmNode, crtc::Handle), (Instant, RegistrationToken)>> = RefCell::new(std::collections::HashMap::new());
}

/// Why the primary plane refused the fullscreen buffer, as far as its format
/// can explain it.
///
/// The `presentation_state` lines above say promotion *failed*; they don't say
/// whether KMS could ever have accepted the buffer. That splits into two very
/// different bugs and this is what tells them apart:
///
/// - **format/modifier not in the plane's set** -- the client allocated
///   something this plane cannot scan out. The fix is upstream of KMS, in what
///   the dmabuf tranche advertised or what the client chose to ignore.
/// - **format/modifier IS in the set** -- KMS refused the atomic test for some
///   other reason (buffer size vs mode, position, scaling, an overlapping
///   element forcing composite, a plane property mismatch). Nothing about the
///   format needs changing and the search should move elsewhere.
///
/// A linear-modifier buffer is called out specially: `Linear` on a GPU that
/// wants a tiled/compressed modifier is the single most common way a client
/// lands a format that is technically listed but practically never promoted.
///
/// Diagnostic only, and only on a promotion *change* under a fullscreen target,
/// so it cannot spam a steady-state frame loop.
fn log_scanout_format_mismatch(state: &RubixState, surface: &SurfaceData, states: &RenderElementStates) {
    let Some(output_geo) = state.space.output_geometry(&surface.output) else {
        return;
    };
    for id in state.fullscreen_windows.iter() {
        let Some(window) = state.windows.get(id) else { continue };
        // Same ownership and containment tests `fullscreen_scanout_target`
        // uses, so this reports on exactly the surface that was the promotion
        // candidate.
        if !state.is_fullscreen_on(*id, &surface.output) {
            continue;
        }
        if !state.space.element_bbox(window).is_some_and(|bbox| bbox.contains_rect(output_geo)) {
            continue;
        }
        let Some(wl_surface) = window.wl_surface() else { continue };

        // Which dmabuf feedback this surface is being handed, and why.
        //
        // This is the bootstrap question. `select_dmabuf_feedback` only serves
        // the *scanout* tranche when the element is already `ZeroCopy`, or is
        // `Rendering` with reason `ScanoutFailed`/`FormatUnsupported`. Any other
        // state -- notably `Skipped`, and `Rendering { reason: None }` -- gets
        // the render-optimal feedback naming every format the GPU can draw into,
        // compressed modifiers included.
        //
        // If the fullscreen candidate is in one of those states, it is never
        // told the scanout formats, so it keeps allocating a buffer KMS cannot
        // take, so it is never promoted, so it is never told. That deadlock is
        // invisible in the format lines below -- they show the wrong buffer
        // without showing why the client had no way to know better.
        match states.element_render_state(Id::from(&*wl_surface)) {
            Some(st) => {
                let (tranche, why) = match st.presentation_state {
                    RenderElementPresentationState::ZeroCopy => ("scanout", "already promoted"),
                    RenderElementPresentationState::Rendering {
                        reason: Some(RenderingReason::ScanoutFailed),
                    } => ("scanout", "scanout was attempted and refused"),
                    RenderElementPresentationState::Rendering {
                        reason: Some(RenderingReason::FormatUnsupported),
                    } => ("scanout", "format rejected up front"),
                    RenderElementPresentationState::Rendering { reason: None } => {
                        ("render (DEADLOCK)", "composited without ever attempting scanout")
                    }
                    RenderElementPresentationState::Skipped => {
                        ("render (DEADLOCK)", "element skipped this frame")
                    }
                };
                tracing::info!(
                    "  window {id} element state: {:?} -> served the {tranche} tranche ({why})",
                    st.presentation_state,
                );
            }
            None => tracing::info!(
                "  window {id}: NO element render state -- surface contributed no element this \
                 frame, so it receives the default (render) feedback",
            ),
        }

        let dmabuf = with_renderer_surface_state(&wl_surface, |st| {
            st.buffer()
                .and_then(|buffer| get_dmabuf(buffer).ok().cloned())
        })
        .flatten();

        let Some(dmabuf) = dmabuf else {
            tracing::info!("  window {id}: no dmabuf attached (shm buffer -- never scannable)");
            continue;
        };

        let format = dmabuf.format();
        let supported = surface.primary_plane_formats.contains(&format);
        tracing::info!(
            "  window {id} buffer: {:?} / {:?} ({}x{}) -- primary plane supports this pair: {supported}",
            format.code,
            format.modifier,
            dmabuf.width(),
            dmabuf.height(),
        );

        if !supported {
            // Narrow it further: a listed fourcc with the wrong modifier is a
            // different (and much more likely) failure than an unlistable fourcc.
            let code_listed = surface
                .primary_plane_formats
                .iter()
                .any(|f| f.code == format.code);
            if code_listed {
                let mods: Vec<_> = surface
                    .primary_plane_formats
                    .iter()
                    .filter(|f| f.code == format.code)
                    .map(|f| f.modifier)
                    .collect();
                tracing::info!(
                    "    fourcc IS supported; the modifier is not. Plane accepts {:?} for {:?}",
                    mods,
                    format.code,
                );
            } else {
                tracing::info!("    fourcc {:?} is not on the primary plane at all", format.code);
            }
        } else if format.modifier == Modifier::Linear {
            tracing::info!(
                "    NOTE: linear modifier. Listed, but rarely promotable in practice -- \
                 if the atomic test is refusing this, the client wanting a tiled modifier \
                 is the likelier fix than anything in KMS.",
            );
        }
    }
}

#[cfg(test)]
mod sdr_tonemap_tests {
    use super::sdr_tonemap_needed;

    // The case this exists for: one HDR wallpaper spanning a mixed monitor set.
    // The SDR head must convert; the HDR head must not.
    #[test]
    fn sdr_output_with_hdr_content_converts() {
        assert!(sdr_tonemap_needed(false, true));
    }

    // An HDR output has a linear working space and does this properly through
    // its decode/encode passes. Tone-mapping here as well would crush the
    // highlights twice and defeat the entire point of the HDR pipeline.
    #[test]
    fn hdr_output_never_tone_maps_on_this_path() {
        assert!(!sdr_tonemap_needed(true, true));
        assert!(!sdr_tonemap_needed(true, false));
    }

    // Nothing to convert: the overwhelmingly common case, and it must stay on
    // exactly the path it has always taken.
    #[test]
    fn sdr_output_without_hdr_content_is_untouched() {
        assert!(!sdr_tonemap_needed(false, false));
    }
}

#[cfg(test)]
mod transient_failure_tests {
    use super::{transient_failure_step, TransientVerdict, TRANSIENT_REBUILD_AFTER};
    use std::time::{Duration, Instant};

    #[test]
    fn backoff_grows_to_one_second_and_logs_sparsely() {
        let t0 = Instant::now();
        let mut streak = None;
        let mut delays = Vec::new();
        let mut logs = 0;
        for i in 0..7u64 {
            match transient_failure_step(&mut streak, t0 + Duration::from_millis(i * 100)) {
                TransientVerdict::Retry { delay, log } => {
                    delays.push(delay.as_millis());
                    logs += log as u32;
                }
                TransientVerdict::Rebuild => panic!("rebuilt too early"),
            }
        }
        assert_eq!(delays, vec![100, 200, 400, 800, 1000, 1000, 1000]);
        assert_eq!(logs, 1);
    }

    #[test]
    fn periodic_log_and_rebuild_after_threshold() {
        let t0 = Instant::now();
        let mut streak = None;
        transient_failure_step(&mut streak, t0);
        assert!(matches!(
            transient_failure_step(&mut streak, t0 + Duration::from_secs(5)),
            TransientVerdict::Retry { log: true, .. }
        ));
        assert_eq!(
            transient_failure_step(&mut streak, t0 + TRANSIENT_REBUILD_AFTER),
            TransientVerdict::Rebuild
        );
    }
}

#[cfg(test)]
mod power_transition_tests {
    use super::power_transition;

    #[test]
    fn already_on_and_requesting_on_is_a_noop() {
        assert_eq!(power_transition(false, true), None);
    }

    #[test]
    fn already_off_and_requesting_off_is_a_noop() {
        assert_eq!(power_transition(true, false), None);
    }

    #[test]
    fn off_requesting_on_transitions_to_powered_on() {
        assert_eq!(power_transition(true, true), Some(false));
    }

    #[test]
    fn on_requesting_off_transitions_to_powered_off() {
        assert_eq!(power_transition(false, false), Some(true));
    }
}

#[cfg(test)]
mod render_coalesce_tests {
    use super::{render_coalesce, RenderCoalesce};
    use std::time::{Duration, Instant};

    #[test]
    fn decides_arm_replace_keep() {
        let now = Instant::now();
        let later = now + Duration::from_millis(10);
        assert_eq!(render_coalesce(None, later), RenderCoalesce::Arm);
        assert_eq!(render_coalesce(Some(later), now), RenderCoalesce::Replace);
        assert_eq!(render_coalesce(Some(now), later), RenderCoalesce::Keep);
        assert_eq!(render_coalesce(Some(now), now), RenderCoalesce::Keep);
    }
}

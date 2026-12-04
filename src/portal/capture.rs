//! Portal-local capture helper: render a [`CaptureTarget`] (a whole monitor or
//! a single window) into a CPU-side `Xrgb8888` buffer.
//!
//! Adapted from `screencopy.rs`'s `fulfill_pending`/`copy_output` render->readback
//! pattern (`create_buffer` -> `bind` -> `OutputDamageTracker::render_output` ->
//! `copy_framebuffer` -> `map_texture`), but reading back into an owned `Vec<u8>`
//! instead of a client's `wl_shm` buffer, and offering a whole-window variant
//! that renders a `Window`'s own element list at its natural size rather than
//! cropping a region out of an output. This module builds its own element
//! lists but shares the offscreen render/readback tail with `screencopy.rs`
//! via `screencopy::render_to_cpu`.
//!
//! `Xrgb8888` is a deliberate match for the M2 PipeWire format
//! (`SPA_VIDEO_FORMAT_BGRx`): both are 4 bytes/px with B,G,R,X byte order in
//! little-endian memory, so no pixel-format conversion is needed between a
//! captured frame and the negotiated PipeWire buffer -- only the GL
//! bottom-up/top-down flip (same caveat `screencopy.rs` documents) is handled
//! here.

use std::sync::{Arc, Mutex};

use smithay::wayland::seat::WaylandFocus;
use smithay::{
    backend::{
        renderer::{
            element::{surface::WaylandSurfaceRenderElement, AsRenderElements, RenderElement},
            gles::GlesRenderbuffer,
            Bind, ExportMem, ImportAll, ImportMem, Offscreen, Renderer, Texture,
        },
    },
    utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Scale, Size},
};

use crate::cursor::RubixRenderElement;
pub(crate) use crate::screencopy::OffscreenCache;
use crate::state::RubixState;

/// Shared latest-frame slot: the capture cadence (loop thread) writes into it,
/// the PipeWire `process` callback (pw thread) reads out of it. `Arc<FrameBuffer>`
/// so a read is one atomic clone, not a byte copy -- the actual per-cycle copy
/// into the dequeued PipeWire buffer happens on the pw thread, once, in
/// `pipewire_stream::process`.
pub type FrameSlot = Arc<Mutex<Option<Arc<FrameBuffer>>>>;

/// What a session streams. Monitors are identified by output *name* (not the
/// `Output` object itself) so this stays plain `Send + Sync` data shareable
/// with the zbus thread's session registry without dragging smithay's `Output`
/// across the thread boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureTarget {
    Monitor(String),
    Window(u32),
}

/// One captured frame, CPU-side, `Xrgb8888` (== `BGRx` byte order), top-down.
#[derive(Clone)]
pub struct FrameBuffer {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

/// Resolve a target's current physical size, without rendering anything.
/// `Start` uses this to advertise the stream's `size` and to size the
/// PipeWire buffers; the capture timer uses it to detect a resize (window
/// moved/resized, output mode change) between captures.
pub fn target_size(state: &RubixState, target: &CaptureTarget) -> Option<(u32, u32)> {
    match target {
        CaptureTarget::Monitor(name) => {
            let output = state.space.outputs().find(|o| &o.name() == name)?;
            let mode = output.current_mode()?;
            let size = output.current_transform().transform_size(mode.size);
            Some((size.w.max(1) as u32, size.h.max(1) as u32))
        }
        CaptureTarget::Window(id) => {
            let window = state.windows.get(id)?;
            let size = window.geometry().size;
            Some((size.w.max(1) as u32, size.h.max(1) as u32))
        }
    }
}

/// Render `target` and read it back into an owned, top-down `Xrgb8888` buffer.
///
/// `cache` is the session's persistent offscreen + damage tracker. With
/// `skip_if_undamaged`, a frame identical to the previous one returns `Ok(None)`
/// (callers pass it only once a first full frame has been delivered).
pub fn capture_frame<R>(
    state: &RubixState,
    renderer: &mut R,
    target: &CaptureTarget,
    cache: &mut Option<OffscreenCache>,
    skip_if_undamaged: bool,
) -> Result<Option<FrameBuffer>, String>
where
    R: Renderer + ImportAll + ImportMem + ExportMem + Offscreen<GlesRenderbuffer> + Bind<GlesRenderbuffer>,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
    R: crate::rounding::GlesAccess,
{
    match target {
        CaptureTarget::Monitor(name) => {
            capture_monitor(state, renderer, name, cache, skip_if_undamaged)
        }
        CaptureTarget::Window(id) => {
            capture_window(state, renderer, *id, cache, skip_if_undamaged)
        }
    }
}

/// Mirrors `screencopy::build_elements`'s output-wide walk (layers, top to
/// bottom, then mapped windows), minus cursor overlay -- portal consumers
/// don't get the compositor's software cursor composited in.
fn capture_monitor<R>(
    state: &RubixState,
    renderer: &mut R,
    output_name: &str,
    cache: &mut Option<OffscreenCache>,
    skip_if_undamaged: bool,
) -> Result<Option<FrameBuffer>, String>
where
    R: Renderer + ImportAll + ImportMem + ExportMem + Offscreen<GlesRenderbuffer> + Bind<GlesRenderbuffer>,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
    R: crate::rounding::GlesAccess,
{
    let output = state
        .space
        .outputs()
        .find(|o| o.name() == output_name)
        .ok_or_else(|| format!("output {output_name:?} no longer present"))?
        .clone();

    let mode = output.current_mode().ok_or("output has no mode")?;
    let phys = output.current_transform().transform_size(mode.size);
    let scale = 1.0_f64;

    // HDR Phase 4a -- see `screencopy::build_elements` for the reasoning. Gated
    // on an HDR surface actually being present, so an all-SDR screenshare is
    // byte-for-byte the path it always took.
    let tonemap = crate::udev::output_has_hdr_content(state, &output);
    let space_mode = if tonemap {
        crate::rounding::SpaceMode::TonemapSdr
    } else {
        crate::rounding::SpaceMode::Fixed(crate::rounding::RoundMode::Plain)
    };

    let elements = crate::compose::compose_output_elements(
        state,
        renderer,
        &output,
        crate::compose::ComposeOptions {
            scale,
            space_mode,
            wrap: crate::compose::WrapMode::Sdr { tonemap },
            include_wallpaper: false,
            cursor: crate::compose::CursorMode::Hidden,
            suppress_chrome: false,
            include_tweens: false,
        },
    );

    render_and_readback(renderer, cache, skip_if_undamaged, phys, &elements)
}

/// Renders a single window's own surface tree at its natural size,
/// position/stacking/occlusion independent: the offscreen is sized to the
/// window's *geometry* (its logical content rect, which may crop CSD
/// shadows/negative subsurface offsets), and the surface tree's origin is
/// shifted so that geometry's top-left lands at (0, 0) in the capture --
/// exactly mirroring how `Space::render_elements_for_region` derives
/// `render_location = position - geometry.loc` for mapped windows.
fn capture_window<R>(
    state: &RubixState,
    renderer: &mut R,
    id: u32,
    cache: &mut Option<OffscreenCache>,
    skip_if_undamaged: bool,
) -> Result<Option<FrameBuffer>, String>
where
    R: Renderer + ImportAll + ImportMem + ExportMem + Offscreen<GlesRenderbuffer> + Bind<GlesRenderbuffer>,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
    R: crate::rounding::GlesAccess,
{
    let window = state.windows.get(&id).ok_or_else(|| format!("window {id} not found"))?.clone();
    let geo = window.geometry();
    let scale = 1.0_f64;

    let phys = Size::<i32, Physical>::from((geo.size.w.max(1), geo.size.h.max(1)));
    if state.session_lock.is_locked() {
        let cover = crate::session_lock::cover_element(state, "portal-window", phys);
        return render_and_readback(renderer, cache, skip_if_undamaged, phys, &[cover]);
    }
    let origin: Point<i32, smithay::utils::Logical> = Point::from((0, 0)) - geo.loc;
    let loc = origin.to_physical_precise_round(scale);

    let surface_elems: Vec<WaylandSurfaceRenderElement<R>> =
        window.render_elements(renderer, loc, Scale::from(scale), 1.0);
    // HDR Phase 4a. This is the single most likely capture to carry HDR content
    // -- "share just the game window" -- and it is the one where getting it
    // wrong is most visible, since there is no SDR desktop around it to compare
    // against. `tonemap_sdr_element` returns SDR surfaces untouched.
    let surface = window.wl_surface().map(|s| s.into_owned());
    let elements: Vec<RubixRenderElement<R>> = surface_elems
        .into_iter()
        .map(|e| match &surface {
            Some(surface) => crate::rounding::tonemap_sdr_element(
                renderer,
                surface,
                e,
                scale,
                state.sdr_white_nits,
            ),
            None => RubixRenderElement::Surface(e),
        })
        .collect();

    render_and_readback(renderer, cache, skip_if_undamaged, phys, &elements)
}

/// Render `elements` through the shared offscreen helper and copy the readback
/// straight into an owned top-down buffer (one pass, rows reversed only when
/// the GL readback is bottom-up; see `screencopy::source_row`).
fn render_and_readback<R>(
    renderer: &mut R,
    cache: &mut Option<OffscreenCache>,
    skip_if_undamaged: bool,
    phys: Size<i32, Physical>,
    elements: &[RubixRenderElement<R>],
) -> Result<Option<FrameBuffer>, String>
where
    R: Renderer + ImportAll + ImportMem + ExportMem + Offscreen<GlesRenderbuffer> + Bind<GlesRenderbuffer>,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
    R: crate::rounding::GlesAccess,
{
    let width = phys.w.max(0) as u32;
    let height = phys.h.max(0) as u32;
    let stride = width * 4;
    let region = Rectangle::<i32, BufferCoord>::new(Point::from((0, 0)), (phys.w, phys.h).into());

    crate::screencopy::render_to_cpu(
        renderer,
        cache,
        phys,
        smithay::utils::Transform::Normal,
        elements,
        [0.0, 0.0, 0.0, 1.0],
        region,
        skip_if_undamaged,
        "portal",
        |src, mapping_flipped| {
            let row = stride as usize;
            let rows = height as usize;
            let mut data = vec![0u8; row * rows];
            for y in 0..rows {
                let s = crate::screencopy::source_row(y, rows, mapping_flipped) * row;
                let d = y * row;
                if s + row <= src.len() {
                    data[d..d + row].copy_from_slice(&src[s..s + row]);
                }
            }
            Ok(FrameBuffer { data, width, height, stride })
        },
    )
}

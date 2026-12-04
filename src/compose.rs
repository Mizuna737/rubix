//! Single shared per-output render-element assembly, replacing five duplicated
//! copies (`src/udev.rs` x2, `src/winit.rs`, `src/screencopy.rs`,
//! `src/portal/capture.rs`) of the same layer-bucketing + space + cursor +
//! wallpaper ordering. All five are now converted. `WrapMode::HdrComposite`
//! is the abs10k composite pass: it installs no pass-wide decode program, so
//! every element must be wrapped with its own.

use smithay::backend::renderer::element::{
    surface::WaylandSurfaceRenderElement, AsRenderElements, RenderElement,
};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::layer_map_for_output;
use smithay::utils::Scale;

use crate::color_management::DecodeKind;
use crate::cursor::{dnd_icon_render_elements, pointer_render_elements, RubixRenderElement};
use crate::rounding::{GlesAccess, SpaceMode};
use crate::state::RubixState;

pub(crate) enum CursorMode {
    /// No cursor element (portal capture).
    Hidden,
    /// Drawn at the raw global pointer location. Correct only where the output
    /// is assumed to be a single head at the origin (winit, screencopy).
    Global,
    /// Drawn only when the pointer is over this output, translated into the
    /// output's local space. Without the translation every extra monitor
    /// redraws a phantom cursor at the global coordinate.
    OutputLocal,
}

/// How each layer-shell and wallpaper element is wrapped before it enters the
/// list. The HDR composite pass installs no pass-wide program, so an element
/// without its own draws through whatever the previous one left in the slot --
/// which is why this is a mode rather than a bool.
pub(crate) enum WrapMode<'a> {
    /// Ordinary SDR output and capture destinations. `tonemap` tone-maps HDR
    /// surfaces and the wallpaper down; false passes them through unwrapped.
    Sdr { tonemap: bool },
    /// The abs10k composite pass: every element carries its own decode program.
    HdrComposite {
        round: &'a Option<crate::rounding::RoundShaders>,
        /// Forwarded to `space_elements`. The wallpaper element itself is always
        /// requested untone-mapped on this pass and wrapped with its own decode below.
        wallpaper_sdr_tonemap: bool,
    },
}

/// Wraps a bare element with its own decode program when rounding shaders are
/// available, matching by variant since there is no enum slot for "a
/// `RoundedElement` around the whole enum" (and adding one would be
/// self-referential). Used by the HDR composite pass for the cursor and the
/// wallpaper, both of which are already a `RubixRenderElement` rather than a
/// bare surface element by the time they need wrapping.
fn wrap_decode<R>(
    elem: RubixRenderElement<R>,
    round: &Option<crate::rounding::RoundShaders>,
    kind: DecodeKind,
    scale: f64,
    sdr_white_nits: f32,
) -> RubixRenderElement<R>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    match (round, elem) {
        (Some(shaders), RubixRenderElement::Surface(inner)) => {
            RubixRenderElement::Rounded(crate::rounding::RoundedElement::with_program(
                inner,
                shaders,
                crate::rounding::RoundMode::Decode(kind),
                Scale::from(scale),
                sdr_white_nits,
            ))
        }
        (Some(shaders), RubixRenderElement::Memory(inner)) => {
            RubixRenderElement::RoundedMemory(crate::rounding::RoundedElement::with_program(
                inner,
                shaders,
                crate::rounding::RoundMode::Decode(kind),
                Scale::from(scale),
                sdr_white_nits,
            ))
        }
        // Compositor-drawn solid chrome (the bar background). Without this arm
        // a solid rect reaches the HDR composite pass carrying no program and
        // draws through whatever the previous element left in the slot --
        // correct on SDR, wrong on the HDR output, and silent on both.
        (Some(shaders), RubixRenderElement::Solid(inner)) => {
            RubixRenderElement::RoundedSolid(crate::rounding::RoundedElement::with_program(
                inner,
                shaders,
                crate::rounding::RoundMode::Decode(kind),
                Scale::from(scale),
                sdr_white_nits,
            ))
        }
        (_, other) => other,
    }
}

/// Compositor chrome (bar, popups, cursor, indicators...) is never client HDR
/// content, so on the composite pass it takes `Decode(Sdr)` at `white` nits; the
/// SDR pass leaves it untouched.
pub(crate) fn wrap_chrome<R>(
    elems: Vec<RubixRenderElement<R>>,
    wrap: &WrapMode<'_>,
    scale: f64,
    white: f32,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    match wrap {
        WrapMode::HdrComposite { round, .. } => {
            elems.into_iter().map(|e| wrap_decode(e, round, DecodeKind::Sdr, scale, white)).collect()
        }
        WrapMode::Sdr { .. } => elems,
    }
}

/// A logical rect as physical pixels relative to `origin`. Both corners round
/// independently so neighbours keep a shared edge; each side is at least 1px.
fn physical_rect(
    origin: smithay::utils::Point<i32, smithay::utils::Logical>,
    (x, y, w, h): (i32, i32, i32, i32),
    scale: f64,
) -> smithay::utils::Rectangle<i32, smithay::utils::Physical> {
    use smithay::utils::{Point, Rectangle, Size};
    let x0 = ((x - origin.x) as f64 * scale).round() as i32;
    let y0 = ((y - origin.y) as f64 * scale).round() as i32;
    let x1 = ((x + w - origin.x) as f64 * scale).round() as i32;
    let y1 = ((y + h - origin.y) as f64 * scale).round() as i32;
    Rectangle::new(Point::from((x0, y0)), Size::from(((x1 - x0).max(1), (y1 - y0).max(1))))
}

pub(crate) struct ComposeOptions<'a> {
    pub scale: f64,
    pub space_mode: SpaceMode,
    /// How layer-shell and wallpaper elements are wrapped before entering the
    /// list.
    pub wrap: WrapMode<'a>,
    /// Ghost and reveal-tween windows (see `rounding::tween_elements`). Only the
    /// live outputs draw them; captures show the settled scene.
    pub include_tweens: bool,
    /// False only for portal capture, which appends no wallpaper today.
    pub include_wallpaper: bool,
    pub cursor: CursorMode,
    /// Exclusive fullscreen: drop layer-shell top/overlay (bar the `[fullscreen]`
    /// exceptions) and animation tweens.
    /// Anything above the candidate element is fatal to primary-plane promotion.
    pub suppress_chrome: bool,
}

/// Whether a layer surface still draws over an exclusive fullscreen window.
fn above_fullscreen(state: &RubixState, layer: &smithay::desktop::LayerSurface) -> bool {
    use smithay::wayland::shell::wlr_layer::Layer;
    let cfg = &state.config.fullscreen;
    match layer.layer() {
        Layer::Overlay if cfg.overlay_above => true,
        Layer::Top | Layer::Overlay => cfg.above_namespaces.iter().any(|n| n == layer.namespace()),
        Layer::Background | Layer::Bottom => true,
    }
}

pub(crate) fn compose_output_elements<R>(
    state: &RubixState,
    renderer: &mut R,
    output: &smithay::output::Output,
    opts: ComposeOptions<'_>,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    if state.session_lock.is_locked() {
        return crate::session_lock::lock_output_elements(state, renderer, output, &opts);
    }

    // Two separate locals, not one: on `HdrComposite` the pass forwards the
    // caller's flag to `space_elements` but always asks `wallpaper.element`
    // for the untone-mapped image, since this pass installs its own
    // per-element decode instead of a tone-map program. On `Sdr` both are
    // the same `tonemap` bool.
    let (space_tonemap, wallpaper_tonemap) = match opts.wrap {
        WrapMode::Sdr { tonemap } => (tonemap, tonemap),
        WrapMode::HdrComposite { wallpaper_sdr_tonemap, .. } => (wallpaper_sdr_tonemap, false),
    };

    // Exclusive fullscreen drops tweens anyway, so skip building them.
    let (mut tweens, mut tween_backdrops) = if opts.include_tweens && !opts.suppress_chrome {
        crate::rounding::tween_elements(
            state,
            renderer,
            output,
            opts.scale,
            opts.space_mode,
            space_tonemap,
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let mut background: Vec<RubixRenderElement<R>> = Vec::new();
    let mut bottom: Vec<RubixRenderElement<R>> = Vec::new();
    let mut top: Vec<RubixRenderElement<R>> = Vec::new();
    let mut overlay: Vec<RubixRenderElement<R>> = Vec::new();
    {
        use smithay::wayland::shell::wlr_layer::Layer;
        let map = layer_map_for_output(output);
        for layer in map.layers() {
            let Some(geo) = crate::bar::layer_geometry(state, output, &map, layer) else { continue };
            if opts.suppress_chrome && !above_fullscreen(state, layer) {
                continue;
            }
            let loc = geo.loc.to_physical_precise_round(opts.scale);
            let elems = layer.render_elements::<WaylandSurfaceRenderElement<R>>(
                renderer,
                loc,
                Scale::from(opts.scale),
                1.0,
            );
            let surface = layer.wl_surface().clone();
            let elems: Vec<RubixRenderElement<R>> = match opts.wrap {
                WrapMode::Sdr { tonemap: true } => elems
                    .into_iter()
                    .map(|e| {
                        crate::rounding::tonemap_sdr_element(
                            renderer,
                            &surface,
                            e,
                            opts.scale,
                            state.sdr_white_nits,
                        )
                    })
                    .collect(),
                WrapMode::Sdr { tonemap: false } => {
                    elems.into_iter().map(RubixRenderElement::Surface).collect()
                }
                // This pass installs no pass-wide program, so every layer
                // surface must carry its own -- and its *own declared* kind
                // via `surface_decode_kind`, not a fixed one, since an HDR
                // wallpaper tool on the background layer has made a
                // statement about its content this pass must not ignore.
                WrapMode::HdrComposite { round, .. } => {
                    let kind = crate::color_management::surface_decode_kind(&surface);
                    match round {
                        Some(shaders) => elems
                            .into_iter()
                            .map(|e| {
                                RubixRenderElement::Rounded(
                                    crate::rounding::RoundedElement::with_program(
                                        e,
                                        shaders,
                                        crate::rounding::RoundMode::Decode(kind),
                                        Scale::from(opts.scale),
                                        state.sdr_white_nits,
                                    ),
                                )
                            })
                            .collect(),
                        None => elems.into_iter().map(RubixRenderElement::Surface).collect(),
                    }
                }
            };
            match layer.layer() {
                Layer::Background => background.extend(elems),
                Layer::Bottom => bottom.extend(elems),
                Layer::Top => top.extend(elems),
                Layer::Overlay => overlay.extend(elems),
            }
        }
    }

    let (space_elements, backdrop_elements) = crate::rounding::space_elements(
        state,
        renderer,
        output,
        opts.scale,
        opts.space_mode,
        space_tonemap,
    );

    // Compositor-drawn cap: above every window and animation, below
    // layer-shell top/overlay (notifications, launchers still draw over it).
    let mut bar = crate::bar::bar_elements(
        state,
        renderer,
        output,
        opts.scale,
        opts.space_mode,
        space_tonemap,
    );
    // The cap's own elements carry their programs (a masked backdrop quad, a
    // pixel shader in the destination's color space), so the wrap below is
    // a no-op for them.
    // Text decodes at the theme's fixed white, not the live SDR brightness.
    let bar_white = state.config.theme.sdr_white_nits;
    bar = wrap_chrome(bar, &opts.wrap, opts.scale, bar_white);

    // Tooltips and menus: compositor chrome above windows, layer surfaces and the bar.
    let mut popups = crate::bar::popup_elements(state, renderer, output, opts.scale, opts.space_mode);
    popups = wrap_chrome(popups, &opts.wrap, opts.scale, bar_white);

    // Exclusive fullscreen: chrome above the game (layer-shell top/overlay,
    // animation ghosts/reveal-tweens, the bar) must not render, both because
    // it would be incorrect (a bar shouldn't paint over a fullscreen game)
    // and because anything above the candidate element in the final list is
    // fatal to primary-plane promotion. `bottom`/`background` are left as
    // built -- they're culled by `DrmCompositor`'s opaque short-circuit and
    // are the fallback if promotion fails for some other reason. The layer
    // surfaces `[fullscreen]` names were kept above and do block promotion
    // while they have content, which is the point: they must stay visible.
    if opts.suppress_chrome {
        tweens.clear();
        tween_backdrops.clear();
        bar.clear();
        popups.clear();
    }

    // Cursor built last (it also needs `renderer`), same "collect before the
    // combined render call" discipline as the ghost/layer lists above so the
    // mutable borrow is released before the combined render call.
    // Only the output the pointer is actually over draws it, and the location is
    // translated into that output's local space (subtract its geometry origin) --
    // otherwise every output redraws the cursor at the raw global coordinate,
    // producing a phantom cursor per extra monitor.
    //
    // The cursor is NOT suppressed under exclusive fullscreen. `DrmCompositor`
    // assigns it to the hardware cursor plane from this element list
    // (`FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT`), so a cursor element does not
    // land in `primary_plane_elements` and does not block primary-plane
    // promotion. There is no separate hw-cursor path to fall back on: dropping
    // these elements drops the cursor outright, everywhere, for as long as any
    // fullscreen window covers the output.
    let cursor_elements = match opts.cursor {
        CursorMode::Hidden => Vec::new(),
        CursorMode::Global => pointer_render_elements(
            renderer,
            &state.cursor_status,
            state.pointer_location,
            opts.scale,
        ),
        CursorMode::OutputLocal => {
            let output_geo = state.space.output_geometry(output);
            match output_geo {
                Some(geo) if geo.to_f64().contains(state.pointer_location) => {
                    let local = state.pointer_location - geo.loc.to_f64();
                    pointer_render_elements(renderer, &state.cursor_status, local, opts.scale)
                }
                _ => Vec::new(),
            }
        }
    };
    // The cursor is compositor chrome, never client HDR content, so it is
    // always wrapped `Decode(Sdr)` on the HDR composite pass -- same as
    // every other non-content element here.
    let cursor_elements = wrap_chrome(cursor_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // DnD ghost icon, built right after the cursor and with exactly the same
    // per-output/translation rules (see the cursor block above): it must
    // appear only on the one output the pointer is actually over, translated
    // into that output's local space, and not at all under `CursorMode::Hidden`
    // (portal capture) -- getting either wrong paints a phantom icon on every
    // extra monitor, same failure mode the cursor comment warns about.
    // `dnd_icon` is `None` outside a drag (the overwhelming common case), so
    // this is a field check away from a no-op in the hot path -- kept a
    // separate Vec/variable rather than folded into `cursor_elements` because
    // that one can be promoted to the hardware cursor plane
    // (`ALLOW_CURSOR_PLANE_SCANOUT`), and a client surface tree must not land
    // there.
    let dnd_icon_elements = match (&opts.cursor, state.dnd_icon.as_ref()) {
        (CursorMode::Hidden, _) | (_, None) => Vec::new(),
        (CursorMode::Global, Some(icon)) => dnd_icon_render_elements(
            renderer,
            &icon.surface,
            icon.offset,
            state.pointer_location,
            opts.scale,
        ),
        (CursorMode::OutputLocal, Some(icon)) => {
            let output_geo = state.space.output_geometry(output);
            match output_geo {
                Some(geo) if geo.to_f64().contains(state.pointer_location) => {
                    let local = state.pointer_location - geo.loc.to_f64();
                    dnd_icon_render_elements(renderer, &icon.surface, icon.offset, local, opts.scale)
                }
                _ => Vec::new(),
            }
        }
    };
    // The icon is compositor-mediated chrome on this pass (it never reaches
    // the client's own HDR content pipeline), so it gets the same `Decode(Sdr)`
    // wrap as the cursor -- otherwise it comes out colour-mangled on an HDR
    // output.
    let dnd_icon_elements = wrap_chrome(dnd_icon_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // Edge glow: above windows and bar, below the pointer. Compositor chrome,
    // so the same `Decode(Sdr)` wrap as the cursor.
    let pulse_elements = pulse_glow_elements::<R>(state, output, opts.scale);
    let pulse_elements = wrap_chrome(pulse_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // Offscreen indicators: lines in the outer gap, just above the windows.
    let indicator_elements = indicator_elements::<R>(state, output, &opts);
    let indicator_elements = wrap_chrome(indicator_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // Stack marks: one per window of each stacked group, above the windows.
    let stack_elements = stack_indicator_elements::<R>(state, output, &opts);
    let stack_elements = wrap_chrome(stack_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // A window drag's ghost and drop highlight: above every window and menu,
    // below the cursor. Compositor chrome, so the same `Decode(Sdr)` wrap.
    let drag_elements = drag_ghost_elements::<R>(state, output, &opts);
    let drag_elements = wrap_chrome(drag_elements, &opts.wrap, opts.scale, state.sdr_white_nits);

    // Cursor prepended -- front of the Vec is topmost, and it must draw above
    // everything else, including overlay layers. The DnD icon goes directly
    // after it (under the cursor, above everything else) and is never merged
    // into `cursor_elements` -- see the comment on `dnd_icon_elements` above.
    let mut elements: Vec<RubixRenderElement<R>> = Vec::new();
    elements.extend(cursor_elements);
    elements.extend(dnd_icon_elements);
    elements.extend(drag_elements);
    elements.extend(popups);
    elements.extend(pulse_elements);
    elements.extend(overlay);
    elements.extend(top);
    elements.extend(bar);
    elements.extend(tweens);
    elements.extend(tween_backdrops);
    elements.extend(stack_elements);
    elements.extend(indicator_elements);
    elements.extend(space_elements);
    // Per-window backdrop quads (see src/wallpaper.rs). Deliberately below
    // every window rather than interleaved per-window: the quad is opaque
    // within its window's rect, so it occludes not just the wallpaper but
    // anything else physically below that rect at this point in the list --
    // layer-shell `bottom`/`background`, and (accepted simplification) any
    // other window stacked further down that happens to overlap the same
    // screen area. Frost only ever applies over wallpaper, never over another
    // window's own content.
    elements.extend(backdrop_elements);
    elements.extend(bottom);
    elements.extend(background);
    // Last, so it sits under every client. Only wrapped in a tone-map program
    // when this output is SDR and the image is not -- an HDR output installs
    // its decode for the whole pass instead. See src/wallpaper.rs.
    if opts.include_wallpaper
        && let Some(region) = state.space.output_geometry(output)
        && let Some((kind, wallpaper)) = state.wallpaper.element(
            renderer,
            &output.name(),
            region.size,
            opts.scale,
            wallpaper_tonemap,
        )
    {
        let wallpaper = match opts.wrap {
            WrapMode::HdrComposite { round, .. } => {
                wrap_decode(wallpaper, round, kind, opts.scale, state.sdr_white_nits)
            }
            WrapMode::Sdr { .. } => wallpaper,
        };
        elements.push(wallpaper);
    }
    elements
}

fn indicator_elements<R>(
    state: &RubixState,
    output: &smithay::output::Output,
    opts: &ComposeOptions<'_>,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
{
    use crate::indicators::IndicatorKey;
    use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
    use smithay::backend::renderer::element::Kind;
    use smithay::backend::renderer::Color32F;
    use smithay::utils::{Physical, Point};

    let cfg = &state.config.indicators;
    // A maximized group hides the grid entirely.
    if !cfg.enabled || opts.suppress_chrome || state.maximized.window().is_some() {
        return Vec::new();
    }
    let Some(monitor_id) = output.user_data().get::<crate::state::MonitorId>().map(|m| m.0) else {
        return Vec::new();
    };
    let (Some(monitor), Some(bounds), Some(geo)) = (
        state.workspace.monitor(monitor_id),
        state.output_bounds_for(monitor_id),
        state.space.output_geometry(output),
    ) else {
        return Vec::new();
    };

    let rects = crate::indicators::indicator_rects(monitor, monitor.band(), bounds, state.config.outer_gap, cfg.width);
    // (key, ghost, x, y, w, h) in logical coordinates; possibly off-screen.
    let mut lines: Vec<(IndicatorKey, bool, i32, i32, u32, u32)> = Vec::new();
    // A side of the cap that glows in place of its lines draws none of them.
    let glow = state.bar_runtime.edge_glow_active(&output.name());
    let glows = |key: IndicatorKey| match key {
        IndicatorKey::Top(_) => glow[0],
        IndicatorKey::Bottom(_) => glow[1],
        IndicatorKey::LeftEdge => glow[2],
        IndicatorKey::RightEdge => glow[3],
    };
    let tweened: Vec<&crate::state::LineDraw> =
        state.line_draw.iter().filter(|d| d.monitor == monitor_id && !glows(d.key)).collect();
    for (key, r) in &rects {
        if glows(*key) {
            continue;
        }
        let is_column_line = matches!(key, IndicatorKey::Top(_) | IndicatorKey::Bottom(_));
        if is_column_line && !tweened.is_empty() {
            continue;
        }
        lines.push((*key, false, r.x as i32, r.y as i32, r.width, r.height));
    }
    for d in &tweened {
        lines.push((d.key, d.ghost, d.pos.x, d.pos.y, d.size.0, d.size.1));
    }

    let c = cfg.color;
    let color = Color32F::new(c.r() * c.a(), c.g() * c.a(), c.b() * c.a(), c.a());

    let mut all = state.indicator_buffers.borrow_mut();
    let buffers = all.entry(output.name()).or_default();
    // Prune buffers for lines no longer drawn; they are recreated on demand.
    buffers.retain(|k, _| lines.iter().any(|l| (l.0, l.1) == *k));
    let mut out = Vec::with_capacity(lines.len());
    for (key, ghost, lx, ly, lw, lh) in lines {
        let r = physical_rect(geo.loc, (lx, ly, lw as i32, lh as i32), opts.scale);
        let (x0, y0, w, h) = (r.loc.x, r.loc.y, r.size.w, r.size.h);
        // Sized in physical pixels and drawn at scale 1.0 so the geometry is
        // exactly what was rounded above.
        let buffer = buffers
            .entry((key, ghost))
            .and_modify(|b| b.update((w, h), color))
            .or_insert_with(|| SolidColorBuffer::new((w, h), color));
        out.push(RubixRenderElement::Solid(SolidColorRenderElement::from_buffer(
            buffer,
            Point::<i32, Physical>::from((x0, y0)),
            1.0,
            1.0,
            Kind::Unspecified,
        )));
    }
    out
}

/// The stack indicator: one solid mark per window of every stacked group on
/// this output, the visible window's mark lit. Where and how they draw is all
/// `[stack_indicator]` config; this only resolves colors and converts to
/// physical pixels.
fn stack_indicator_elements<R>(
    state: &RubixState,
    output: &smithay::output::Output,
    opts: &ComposeOptions<'_>,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
{
    use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
    use smithay::backend::renderer::element::Kind;
    use smithay::backend::renderer::Color32F;
    use smithay::utils::{Physical, Point};

    let cfg = &state.config.stack_indicator;
    if !cfg.enabled || opts.suppress_chrome {
        return Vec::new();
    }
    let Some(monitor_id) = output.user_data().get::<crate::state::MonitorId>().map(|m| m.0) else {
        return Vec::new();
    };
    let Some(geo) = state.space.output_geometry(output) else { return Vec::new() };
    let maximized = state.stack_views.iter().any(|v| v.monitor == monitor_id && v.maximized);
    if !state.stack_views.iter().any(|v| v.monitor == monitor_id) {
        // Nothing to mark: only drop marks left over from a stack that just went away.
        let mut buffers = state.stack_buffers.borrow_mut();
        if !buffers.is_empty() {
            let name = output.name();
            buffers.retain(|(n, _), _| *n != name);
        }
        return Vec::new();
    }
    let name = output.name();
    let palette = crate::bar_runtime::bar_palette(
        state.theme(),
        &state.config.bar.for_output(&name).style,
        state.config.theme.sdr_white_nits,
    );
    let tint = |color, opacity: f32| {
        let c = crate::bar_minimap::palette_color(color, &palette);
        let a = c[3] * opacity;
        Color32F::new(c[0] * a, c[1] * a, c[2] * a, a)
    };
    let active = tint(cfg.active_color, cfg.active_opacity);
    let inactive = tint(cfg.inactive_color, cfg.inactive_opacity);
    let gap_half = state.config.inner_gap / 2;

    let mut buffers = state.stack_buffers.borrow_mut();
    let mut out = Vec::new();
    let mut index = 0usize;
    // A maximize covers the monitor, so it is the only stack worth marking.
    for view in state.stack_views.iter().filter(|v| v.monitor == monitor_id && (v.maximized || !maximized)) {
        let rects = crate::stack::mark_rects(view.rect, cfg, gap_half, view.order.len());
        for (id, (x, y, w, h)) in view.order.iter().zip(rects) {
            let color = if *id == view.top { active } else { inactive };
            let r = physical_rect(geo.loc, (x as i32, y as i32, w as i32, h as i32), opts.scale);
            let (x0, y0, size) = (r.loc.x, r.loc.y, (r.size.w, r.size.h));
            let buffer = buffers
                .entry((name.clone(), index))
                .and_modify(|b| b.update(size, color))
                .or_insert_with(|| SolidColorBuffer::new(size, color));
            out.push(RubixRenderElement::Solid(SolidColorRenderElement::from_buffer(
                buffer,
                Point::<i32, Physical>::from((x0, y0)),
                1.0,
                1.0,
                Kind::Unspecified,
            )));
            index += 1;
        }
    }
    buffers.retain(|(n, i), _| *n != name || *i < index);
    out
}

/// The ghost of a window being dragged by a pointer binding and the highlight
/// on the drop target: translucent fills with solid outlines, in the stack
/// indicator's active color. Empty unless a drag is running.
fn drag_ghost_elements<R>(
    state: &RubixState,
    output: &smithay::output::Output,
    opts: &ComposeOptions<'_>,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
{
    use crate::pointer_drag::DropTarget;
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    use smithay::backend::renderer::element::{Id, Kind};
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::backend::renderer::Color32F;
    use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

    let Some(drag) = state.pointer_drag.as_ref() else { return Vec::new() };
    if opts.suppress_chrome {
        return Vec::new();
    }
    let Some(geo) = state.space.output_geometry(output) else { return Vec::new() };
    let palette = crate::bar_runtime::bar_palette(
        state.theme(),
        &state.config.bar.for_output(&output.name()).style,
        state.config.theme.sdr_white_nits,
    );
    let base = crate::bar_minimap::palette_color(state.config.stack_indicator.active_color, &palette);
    let tint = |alpha: f32| Color32F::new(base[0] * alpha, base[1] * alpha, base[2] * alpha, alpha);
    let to_physical = |r: Rectangle<i32, Logical>| -> Rectangle<i32, Physical> {
        physical_rect(geo.loc, (r.loc.x, r.loc.y, r.size.w, r.size.h), opts.scale)
    };
    let solid = |rect: Rectangle<i32, Physical>, color: Color32F| {
        RubixRenderElement::Solid(SolidColorRenderElement::new(Id::new(), rect, CommitCounter::default(), color, Kind::Unspecified))
    };
    let thickness = ((2.0 * opts.scale).round() as i32).max(1);
    // Front of the Vec is topmost: outlines first, fills behind them.
    let mut out = Vec::new();
    let mut boxed = |rect: Rectangle<i32, Logical>, line: f32, fill: f32, width: i32| {
        let r = to_physical(rect);
        let (x, y, w, h) = (r.loc.x, r.loc.y, r.size.w, r.size.h);
        let t = width.min(w / 2).min(h / 2).max(1);
        for (bx, by, bw, bh) in [(x, y, w, t), (x, y + h - t, w, t), (x, y + t, t, h - 2 * t), (x + w - t, y + t, t, h - 2 * t)] {
            if bw > 0 && bh > 0 {
                out.push(solid(Rectangle::new(Point::from((bx, by)), Size::from((bw, bh))), tint(line)));
            }
        }
        out.push(solid(r, tint(fill)));
    };
    boxed(drag.ghost(), 0.9, 0.12, thickness);
    if let Some(target) = drag.target {
        let rect = match target {
            DropTarget::Window { rect, .. } | DropTarget::EmptyGroup { rect, .. } => rect,
        };
        boxed(rect, 0.9, 0.2, thickness * 2);
    }
    out
}

const PULSE_BANDS: i32 = 12;
const PULSE_BAND_LOGICAL_PX: i32 = 6;
const PULSE_COLOR: [f32; 3] = [1.0, 1.0, 1.0];

/// The pulse glow as stacked solid bands of falling alpha along each edge.
/// `BorderRingElement` is a rounded ring around a window-sized hole and cannot
/// express an output-sized one-sided gradient, so this reuses `Solid` instead of
/// adding a shader stage.
fn pulse_glow_elements<R>(
    state: &RubixState,
    output: &smithay::output::Output,
    scale: f64,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
{
    use crate::state::PulseEdge;
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    use smithay::backend::renderer::element::{Id, Kind};
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::backend::renderer::Color32F;
    use smithay::utils::{Physical, Point, Rectangle, Size};

    let Some(pulse) = state.feedback_pulse.as_ref() else { return Vec::new() };
    let now = std::time::Instant::now();
    if !pulse.is_active(now) || output.name() != pulse.output {
        return Vec::new();
    }
    let level = pulse.current_intensity(now);
    if level <= 0.0 {
        return Vec::new();
    }
    let Some(geo) = state.space.output_geometry(output) else { return Vec::new() };
    let size = geo.size.to_f64().to_physical_precise_round::<_, i32>(scale);
    let band = ((PULSE_BAND_LOGICAL_PX as f64 * scale).round() as i32).max(1);

    let edges: &[PulseEdge] = match pulse.edge {
        PulseEdge::All => &[PulseEdge::Left, PulseEdge::Right, PulseEdge::Top, PulseEdge::Bottom],
        PulseEdge::Left => &[PulseEdge::Left],
        PulseEdge::Right => &[PulseEdge::Right],
        PulseEdge::Top => &[PulseEdge::Top],
        PulseEdge::Bottom => &[PulseEdge::Bottom],
    };

    let mut out = Vec::new();
    // Each band is a full strip from its edge inward to the band's inner
    // boundary, so overlapping alphas accumulate toward the edge.
    for i in 0..PULSE_BANDS {
        let depth = band * (PULSE_BANDS - i);
        let falloff = 1.0 - i as f32 / PULSE_BANDS as f32;
        let alpha = (level * falloff * falloff / PULSE_BANDS as f32 * 3.0).min(1.0);
        let color = Color32F::new(
            PULSE_COLOR[0] * alpha,
            PULSE_COLOR[1] * alpha,
            PULSE_COLOR[2] * alpha,
            alpha,
        );
        for edge in edges {
            let (loc, sz) = match edge {
                PulseEdge::Left => ((0, 0), (depth.min(size.w), size.h)),
                PulseEdge::Right => ((size.w - depth.min(size.w), 0), (depth.min(size.w), size.h)),
                PulseEdge::Top => ((0, 0), (size.w, depth.min(size.h))),
                _ => ((0, size.h - depth.min(size.h)), (size.w, depth.min(size.h))),
            };
            out.push(RubixRenderElement::Solid(SolidColorRenderElement::new(
                Id::new(),
                Rectangle::<i32, Physical>::new(Point::from(loc), Size::from(sz)),
                CommitCounter::default(),
                color,
                Kind::Unspecified,
            )));
        }
    }
    out
}

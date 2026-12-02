//! The compositor-drawn cap: a frame along the screen edges, drawn as an SDF
//! so the inner curves are anti-aliased. Geometry lives in
//! `src/bar_geometry.rs`; the config is `[bar]` in `src/config.rs` and
//! `config/default/bar.toml`.
//!
//! The material is the window decoration material, taken through the same
//! paths: a wallpaper-sampled backdrop quad (blur, tone-map and refraction via
//! `Wallpaper::backdrop_element`) with a translucent color fill over it. Both
//! halves are masked by the one distance field in `rounding::CAP_SDF_GLSL`.

use std::cell::RefCell;
use std::collections::HashMap;

use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::{Kind, RenderElement};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Color32F, ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::{LayerMap, LayerSurface};
use smithay::output::Output;
use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone};
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

use crate::bar_geometry::{cap_geometry, BarInsets, CapGeometry};
use crate::bar_scene::{Drawn, ItemKind, Rgba, Visual};
use crate::config::BarMaterial;
use crate::cursor::RubixRenderElement;
use crate::decoration::BorderRingElement;
use crate::rounding::{CapMask, GlesAccess, Refraction, RoundMode, SpaceMode, CAP_SDF_GLSL};
use crate::state::RubixState;
use crate::theme::abs10k_to_display_srgb;

/// Used until a theme has been solved, or when theming is off. Plain display
/// sRGB, the space `abs10k_to_display_srgb` produces.
const FALLBACK_COLOR: [f32; 3] = [0.12, 0.12, 0.14];

const CAP_FILL_MAIN: &str = r#"
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

uniform vec4 rubix_color;

void main() {
    float a = rubixCapCoverage(v_coords * size + rubix_cap_origin);
    gl_FragColor = vec4(rubix_color.rgb * rubix_color.a * a, rubix_color.a * a) * alpha;
}
"#;

#[derive(PartialEq, Clone, Copy)]
struct FillInputs {
    area: Rectangle<i32, Logical>,
    color: (f32, f32, f32, f32),
    opacity: f32,
    mask: CapMask,
}


const SHAPE_MAIN: &str = r#"
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

uniform vec4 rubix_color;
uniform vec4 rubix_rect;
uniform vec4 rubix_radii;
uniform float rubix_soft;
uniform float rubix_stroke;
uniform float rubix_taper;
uniform vec4 rubix_line;
uniform float rubix_line_w;

void main() {
    vec2 p = v_coords * size;
    vec2 center = (rubix_rect.xy + rubix_rect.zw) * 0.5;
    vec2 half_size = (rubix_rect.zw - rubix_rect.xy) * 0.5;
    vec2 q0 = p - center;
    float r = q0.x < 0.0
        ? (q0.y < 0.0 ? rubix_radii.x : rubix_radii.w)
        : (q0.y < 0.0 ? rubix_radii.y : rubix_radii.z);
    r = min(r, min(half_size.x, half_size.y));
    vec2 q = abs(q0) - half_size + r;
    float d = min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
    float fade = 1.0;
    if (rubix_line_w > 0.0) {
        vec2 a0 = rubix_line.xy;
        vec2 ab = rubix_line.zw - a0;
        float t = clamp(dot(p - a0, ab) / max(dot(ab, ab), 0.0001), 0.0, 1.0);
        d = length(p - (a0 + ab * t)) - rubix_line_w * 0.5;
    } else if (rubix_taper > 0.0) {
        bool horizontal = half_size.x >= half_size.y;
        float along = horizontal ? q0.x : q0.y;
        float across = horizontal ? q0.y : q0.x;
        float long_half = horizontal ? half_size.x : half_size.y;
        float short_half = horizontal ? half_size.y : half_size.x;
        float s = clamp(abs(along) / max(long_half, 0.001), 0.0, 1.0);
        float lens = sqrt(1.0 - s * s);
        float k = mix(1.0, lens, clamp(rubix_taper, 0.0, 1.0));
        d = abs(across) - short_half * k;
        fade = clamp(lens * 4.0, 0.0, 1.0);
    }
    float a = rubix_soft > 0.0
        ? 1.0 - smoothstep(-rubix_soft, rubix_soft, d)
        : clamp(0.5 - d, 0.0, 1.0);
    if (rubix_stroke > 0.0) {
        a *= 1.0 - clamp(0.5 - (d + rubix_stroke), 0.0, 1.0);
    }
    a *= fade;
    gl_FragColor = vec4(rubix_color.rgb * rubix_color.a * a, rubix_color.a * a) * alpha;
}
"#;

#[derive(PartialEq, Clone, Copy)]
struct ShapeInputs {
    area: Rectangle<i32, Logical>,
    color: (f32, f32, f32, f32),
    alpha: f32,
    rect: (f32, f32, f32, f32),
    radii: (f32, f32, f32, f32),
    soft: f32,
    stroke: f32,
    taper: f32,
    line: (f32, f32, f32, f32),
    line_w: f32,
}

thread_local! {
    // One fill element per (output, piece), reused while its inputs are
    // unchanged: `PixelShaderElement::new` mints a fresh `Id`, and an id that
    // changes every frame fully damages its area every frame. Same reasoning
    // as the border ring cache in decoration.rs.
    static FILL_CACHE: RefCell<HashMap<(String, usize), (FillInputs, PixelShaderElement)>> =
        RefCell::new(HashMap::new());

    // Module shapes and glows, keyed by (output, module index, drawn id). Same
    // reasoning as FILL_CACHE: an element that keeps its inputs keeps its Id, so
    // a static bar adds no damage.
    static SHAPE_CACHE: RefCell<HashMap<(String, usize, u64), (ShapeInputs, PixelShaderElement)>> =
        RefCell::new(HashMap::new());
    static SHAPE_PROGRAM: RefCell<Option<Option<GlesPixelProgram>>> = const { RefCell::new(None) };

    // Compiled once; a failure is remembered so it warns once, not per frame.
    static FILL_PROGRAM: RefCell<Option<Option<GlesPixelProgram>>> = const { RefCell::new(None) };
}

fn fill_program(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    FILL_PROGRAM.with_borrow_mut(|cache| {
        cache
            .get_or_insert_with(|| {
                // The precision statement must precede the SDF block's float uniforms.
                let source = format!("precision highp float;\n{CAP_SDF_GLSL}{CAP_FILL_MAIN}");
                match renderer.compile_custom_pixel_shader(
                    source,
                    &[
                        UniformName::new("rubix_color", UniformType::_4f),
                        UniformName::new("rubix_cap_on", UniformType::_1f),
                        UniformName::new("rubix_cap_hole", UniformType::_4f),
                        UniformName::new("rubix_cap_radii", UniformType::_4f),
                        UniformName::new("rubix_cap_origin", UniformType::_2f),
                    ],
                ) {
                    Ok(program) => Some(program),
                    Err(e) => {
                        tracing::warn!("cap shader compile failed, the cap is not drawn: {e:?}");
                        None
                    }
                }
            })
            .clone()
    })
}

/// Hole bounds and radii in output-physical pixels, shared by every piece.
fn physical_mask(geometry: &CapGeometry, scale: f64) -> ([f32; 4], [f32; 4]) {
    let px = |v: i32| (v as f64 * scale).round() as f32;
    let hole = geometry.hole;
    (
        [
            px(hole.loc.x),
            px(hole.loc.y),
            px(hole.loc.x + hole.size.w),
            px(hole.loc.y + hole.size.h),
        ],
        geometry.radii.map(px),
    )
}

/// Whether a translucent cap should show a processed backdrop at all. Mirrors
/// the window rule: nothing to see through at full opacity, and nothing to
/// process when no backdrop knob is on.
fn wants_backdrop(material: &BarMaterial) -> bool {
    material.opacity < 1.0 && (material.backdrop_tonemap || material.backdrop_blur || material.refract)
}


fn shape_program(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    SHAPE_PROGRAM.with_borrow_mut(|cache| {
        cache
            .get_or_insert_with(|| {
                let source = format!("precision highp float;\n{SHAPE_MAIN}");
                match renderer.compile_custom_pixel_shader(
                    source,
                    &[
                        UniformName::new("rubix_color", UniformType::_4f),
                        UniformName::new("rubix_rect", UniformType::_4f),
                        UniformName::new("rubix_radii", UniformType::_4f),
                        UniformName::new("rubix_soft", UniformType::_1f),
                        UniformName::new("rubix_stroke", UniformType::_1f),
                        UniformName::new("rubix_taper", UniformType::_1f),
                        UniformName::new("rubix_line", UniformType::_4f),
                        UniformName::new("rubix_line_w", UniformType::_1f),
                    ],
                ) {
                    Ok(program) => Some(program),
                    Err(e) => {
                        tracing::warn!("bar shape shader compile failed, module shapes are not drawn: {e:?}");
                        None
                    }
                }
            })
            .clone()
    })
}

/// Pixel-shader inputs for a shape or glow, or `None` when it would draw nothing.
/// The element's area is the rect grown to whole pixels (plus the glow's reach);
/// the exact rect goes to the shader so a tween moves smoothly between pixels.
fn shape_inputs(visual: &Visual, color: Color32F, scale: f64) -> Option<ShapeInputs> {
    let mut line = ((0.0, 0.0), (0.0, 0.0), 0.0);
    let (radii, soft, stroke, taper) = match &visual.kind {
        ItemKind::Shape { radii, .. } => (*radii, 0.0, 0.0, 0.0),
        ItemKind::Glow { radii, softness, taper, .. } => (*radii, softness.max(0.0), 0.0, *taper),
        ItemKind::Outline { radii, width, .. } => (*radii, 0.0, width.max(0.0), 0.0),
        ItemKind::Line { from, to, width, .. } => {
            let finite = [from.0, from.1, to.0, to.1, *width].iter().all(|v| v.is_finite());
            if !finite || *width <= 0.0 {
                return None;
            }
            line = (*from, *to, *width);
            ([0.0; 4], 0.0, 0.0, 0.0)
        }
        _ => return None,
    };
    let r = visual.rect;
    if ![r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) {
        return None;
    }
    let alpha = visual.alpha.clamp(0.0, 1.0);
    if r.w <= 0.0 || r.h <= 0.0 || alpha <= 0.0 || color.a() <= 0.0 {
        return None;
    }
    let margin = soft.ceil() + 1.0;
    let (x0, y0) = ((r.x - margin).floor() as i32, (r.y - margin).floor() as i32);
    let (x1, y1) = (((r.x + r.w + margin).ceil()) as i32, ((r.y + r.h + margin).ceil()) as i32);
    let s = scale as f32;
    let local = |v: f32, origin: i32| (v - origin as f32) * s;
    Some(ShapeInputs {
        area: Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()),
        color: (color.r(), color.g(), color.b(), color.a()),
        alpha,
        rect: (local(r.x, x0), local(r.y, y0), local(r.x + r.w, x0), local(r.y + r.h, y0)),
        radii: (radii[0] * s, radii[1] * s, radii[2] * s, radii[3] * s),
        soft: soft * s,
        stroke: stroke * s,
        taper,
        line: ((r.x + line.0 .0 - x0 as f32) * s, (r.y + line.0 .1 - y0 as f32) * s, (r.x + line.1 .0 - x0 as f32) * s, (r.y + line.1 .1 - y0 as f32) * s),
        line_w: line.2 * s,
    })
}

/// Colors sit at the theme's fixed white (config.theme.sdr_white_nits), never the live SDR brightness.
/// `nits` lifts the color's peak channel from that white to that luminance on
/// an HDR output (never below it); it is ignored on SDR.
fn rgba_to_color(c: Rgba, nits: Option<f32>, hdr: bool, bar_white_nits: f32) -> Color32F {
    let base = Color32F::new(c[0], c[1], c[2], c[3]);
    if hdr {
        let white = nits.map_or(bar_white_nits, |n| n.clamp(bar_white_nits, 10000.0));
        crate::hdr_shaders::srgb_to_bt2020_abs10k(base, white)
    } else {
        base
    }
}

/// The modules' render elements for one output, front of the Vec topmost.
fn module_elements<R>(
    state: &RubixState,
    renderer: &mut R,
    output_name: &str,
    scale: f64,
    hdr: bool,
    bar_white_nits: f32,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    draw_list_elements(state, renderer, output_name, state.bar_runtime.drawn(output_name), scale, hdr, bar_white_nits)
}

/// The popup layer's render elements for one output (tooltip, then menu above it), front of
/// the Vec topmost. Empty when nothing is showing or fading.
pub(crate) fn popup_elements<R>(
    state: &RubixState,
    renderer: &mut R,
    output: &Output,
    scale: f64,
    mode: SpaceMode,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    let name = output.name();
    // Its own cache key, so it never prunes the bar's shapes (and the bar never prunes its).
    let cache_name = format!("{name}#popup");
    let hdr = matches!(mode, SpaceMode::Fixed(RoundMode::Decode(_)) | SpaceMode::HdrComposite);
    let white = state.config.theme.sdr_white_nits;
    draw_list_elements(state, renderer, &cache_name, state.bar_runtime.popup_drawn(&name), scale, hdr, white)
}

fn draw_list_elements<'a, R>(
    state: &RubixState,
    renderer: &mut R,
    output_name: &str,
    lists: impl Iterator<Item = (usize, &'a [Drawn])>,
    scale: f64,
    hdr: bool,
    bar_white_nits: f32,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    let mut out: Vec<RubixRenderElement<R>> = Vec::new();
    let mut live_shapes: Vec<(usize, u64)> = Vec::new();
    let program = shape_program(renderer.gles_renderer());
    for (module, drawn) in lists {
        for d in drawn {
            let v = &d.visual;
            match &v.kind {
                ItemKind::Shape { color, nits, .. }
                | ItemKind::Glow { color, nits, .. }
                | ItemKind::Outline { color, nits, .. }
                | ItemKind::Line { color, nits, .. } => {
                    let Some(program) = program.as_ref() else { continue };
                    let dest = rgba_to_color(*color, *nits, hdr, bar_white_nits);
                    let Some(inputs) = shape_inputs(v, dest, scale) else { continue };
                    live_shapes.push((module, d.id));
                    let element = SHAPE_CACHE.with_borrow_mut(|cache| {
                        let key = (output_name.to_owned(), module, d.id);
                        if let Some((cached, element)) = cache.get(&key) {
                            if *cached == inputs {
                                return element.clone();
                            }
                        }
                        let element = PixelShaderElement::new(
                            program.clone(),
                            inputs.area,
                            None,
                            inputs.alpha,
                            vec![
                                Uniform::new("rubix_color", inputs.color),
                                Uniform::new("rubix_rect", inputs.rect),
                                Uniform::new("rubix_radii", inputs.radii),
                                Uniform::new("rubix_soft", inputs.soft),
                                Uniform::new("rubix_stroke", inputs.stroke),
                                Uniform::new("rubix_taper", inputs.taper),
                                Uniform::new("rubix_line", inputs.line),
                                Uniform::new("rubix_line_w", inputs.line_w),
                            ],
                            Kind::Unspecified,
                        );
                        cache.insert(key, (inputs, element.clone()));
                        element
                    });
                    out.push(RubixRenderElement::BorderRing(BorderRingElement::new(element)));
                }
                ItemKind::Text { text, font, color } => {
                    let alpha = v.alpha.clamp(0.0, 1.0) * color[3];
                    if alpha <= 0.0 {
                        continue;
                    }
                    let rgb = [color[0], color[1], color[2]].map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
                    let Some(run) = state.text.borrow_mut().render(
                        text,
                        font.family.as_deref(),
                        font.size * scale as f32,
                        [rgb[0], rgb[1], rgb[2], 255],
                    ) else {
                        continue;
                    };
                    let loc = Point::<f64, Physical>::from((
                        (v.rect.x as f64 * scale + run.ink_offset.0 as f64).round(),
                        (v.rect.y as f64 * scale + run.ink_offset.1 as f64).round(),
                    ));
                    let logical = Size::<i32, Logical>::from((
                        (run.ink_size.0 as f64 / scale).round().max(1.0) as i32,
                        (run.ink_size.1 as f64 / scale).round().max(1.0) as i32,
                    ));
                    match MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        loc,
                        &run.buffer,
                        Some(alpha),
                        None,
                        Some(logical),
                        Kind::Unspecified,
                    ) {
                        Ok(element) => out.push(RubixRenderElement::Memory(element)),
                        Err(e) => tracing::warn!("bar text import failed: {e:?}"),
                    }
                }
                ItemKind::Icon { image, size } => {
                    let alpha = v.alpha.clamp(0.0, 1.0);
                    if alpha <= 0.0 || v.rect.w <= 0.0 || v.rect.h <= 0.0 {
                        continue;
                    }
                    let px = (size.max(1.0) as f64 * scale).round().max(1.0) as u32;
                    let Some(buffer) = crate::bar_icons::texture(*image, px) else { continue };
                    let loc = Point::<f64, Physical>::from((
                        (v.rect.x as f64 * scale).round(),
                        (v.rect.y as f64 * scale).round(),
                    ));
                    let logical = Size::<i32, Logical>::from((
                        (v.rect.w as f64).round().max(1.0) as i32,
                        (v.rect.h as f64).round().max(1.0) as i32,
                    ));
                    match MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        loc,
                        &buffer,
                        Some(alpha),
                        None,
                        Some(logical),
                        Kind::Unspecified,
                    ) {
                        Ok(element) => out.push(RubixRenderElement::Memory(element)),
                        Err(e) => tracing::warn!("bar icon import failed: {e:?}"),
                    }
                }
            }
        }
    }
    SHAPE_CACHE.with_borrow_mut(|cache| {
        cache.retain(|(o, m, id), _| o != output_name || live_shapes.contains(&(*m, *id)));
    });
    out.reverse();
    out
}

/// Where a layer surface moves to stay inside the cap's reserved band. smithay
/// arranges layers against the whole output, with no notion of the cap, so a
/// surface anchored to an edge the cap reserves is pushed inward by that
/// edge's thickness, the same way tiled windows are kept clear of it.
///
/// A surface that asks for exclusive zone -1 ignores other surfaces' zones and
/// stays where it asked. One anchored to both ends of an axis spans it, so it
/// does not move along that axis.
pub(crate) fn layer_offset(anchor: Anchor, zone: ExclusiveZone, insets: BarInsets) -> (i32, i32) {
    if matches!(zone, ExclusiveZone::DontCare) {
        return (0, 0);
    }
    let axis = |near: bool, far: bool, near_inset: u32, far_inset: u32| match (near, far) {
        (true, false) => near_inset as i32,
        (false, true) => -(far_inset as i32),
        _ => 0,
    };
    (
        axis(anchor.contains(Anchor::LEFT), anchor.contains(Anchor::RIGHT), insets.left, insets.right),
        axis(anchor.contains(Anchor::TOP), anchor.contains(Anchor::BOTTOM), insets.top, insets.bottom),
    )
}

/// Offset for `layer` on `output`, from its own anchor and zone.
fn layer_shift(insets: BarInsets, layer: &LayerSurface) -> Point<i32, Logical> {
    if insets == BarInsets::default() {
        return Point::default();
    }
    let data = layer.cached_state();
    let (x, y) = layer_offset(data.anchor, data.exclusive_zone, insets);
    Point::from((x, y))
}

/// `LayerMap::layer_geometry`, moved clear of the cap. Output-local.
pub(crate) fn layer_geometry(
    state: &RubixState,
    output: &Output,
    map: &LayerMap,
    layer: &LayerSurface,
) -> Option<Rectangle<i32, Logical>> {
    layer_geometry_in(state.config.bar.insets_for(&output.name()), map, layer)
}

/// `layer_geometry` with the output's insets already resolved, for callers
/// that test several layers in a row.
pub(crate) fn layer_geometry_in(
    insets: BarInsets,
    map: &LayerMap,
    layer: &LayerSurface,
) -> Option<Rectangle<i32, Logical>> {
    let mut geo = map.layer_geometry(layer)?;
    geo.loc += layer_shift(insets, layer);
    Some(geo)
}

/// `LayerMap::layer_under`, honoring the same shift. `point` is output-local.
pub(crate) fn layer_under<'a>(
    insets: BarInsets,
    map: &'a LayerMap,
    kind: smithay::wayland::shell::wlr_layer::Layer,
    point: Point<f64, Logical>,
) -> Option<&'a LayerSurface> {
    map.layers_on(kind).rev().find(|layer| {
        let Some(placed) = map.layer_geometry(layer) else { return false };
        let mut bbox = layer.bbox_with_popups();
        bbox.loc += placed.loc - layer.geometry().loc + layer_shift(insets, layer);
        bbox.to_f64().contains(point)
    })
}

/// The cap's render elements for one output; empty when it is disabled, draws
/// nothing on this output, or has no usable geometry. Front of the Vec is
/// topmost: the color fill, then the backdrop it sits over.
pub(crate) fn bar_elements<R>(
    state: &RubixState,
    renderer: &mut R,
    output: &Output,
    scale: f64,
    mode: SpaceMode,
    wallpaper_sdr_tonemap: bool,
) -> Vec<RubixRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem + GlesAccess,
    R::TextureId: Texture + Clone + Send + 'static,
    RubixRenderElement<R>: RenderElement<R>,
{
    if !state.config.bar.enabled {
        return Vec::new();
    }
    let Some(output_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let name = output.name();
    let cfg = state.config.bar.for_output(&name);
    let deco = &state.config.decoration;
    let inner_radius = cfg
        .inner_radius
        .unwrap_or(deco.corner_radius.saturating_add(state.config.outer_gap));
    let Some(geometry) = cap_geometry(output_geo.size.w, output_geo.size.h, &cfg.edges(), inner_radius)
    else {
        FILL_CACHE.with_borrow_mut(|cache| cache.retain(|(o, _), _| *o != name));
        return Vec::new();
    };
    FILL_CACHE.with_borrow_mut(|cache| {
        cache.retain(|(o, i), _| *o != name || *i < geometry.pieces.len())
    });

    let hdr = matches!(mode, SpaceMode::Fixed(RoundMode::Decode(_)) | SpaceMode::HdrComposite);
    let material = cfg.material;
    let base = cfg.color.unwrap_or_else(|| {
        let [r, g, b] = match state.theme() {
            Some(theme) => abs10k_to_display_srgb(theme.surface.abs10k, state.config.theme.sdr_white_nits),
            None => FALLBACK_COLOR,
        };
        Color32F::new(r, g, b, 1.0)
    });
    // Handed to the shader already in the destination's space, like the
    // border ring: linear BT.2020 at absolute nits on the HDR pass, sRGB
    // elsewhere.
    let color = if hdr {
        crate::hdr_shaders::srgb_to_bt2020_abs10k(base, state.config.theme.sdr_white_nits)
    } else {
        base
    };

    let (hole, radii) = physical_mask(&geometry, scale);
    let mask_for = |piece: &Rectangle<i32, Logical>| {
        let origin = piece.loc.to_physical_precise_round::<_, i32>(scale);
        CapMask { hole, radii, origin: (origin.x as f32, origin.y as f32) }
    };

    let mut elements: Vec<RubixRenderElement<R>> = module_elements(state, renderer, &name, scale, hdr, state.config.theme.sdr_white_nits);

    if material.opacity > 0.0 && color.a() > 0.0 {
        if let Some(program) = fill_program(renderer.gles_renderer()) {
            for (index, piece) in geometry.pieces.iter().enumerate() {
                let mask = mask_for(piece);
                let inputs = FillInputs {
                    area: *piece,
                    color: (color.r(), color.g(), color.b(), color.a()),
                    opacity: material.opacity,
                    mask,
                };
                let inner = FILL_CACHE.with_borrow_mut(|cache| {
                    let key = (name.clone(), index);
                    if let Some((cached, element)) = cache.get(&key) {
                        if *cached == inputs {
                            return element.clone();
                        }
                    }
                    let element = PixelShaderElement::new(
                        program.clone(),
                        inputs.area,
                        None,
                        inputs.opacity,
                        vec![
                            Uniform::new("rubix_color", inputs.color),
                            Uniform::new("rubix_cap_on", 1.0_f32),
                            Uniform::new(
                                "rubix_cap_hole",
                                (mask.hole[0], mask.hole[1], mask.hole[2], mask.hole[3]),
                            ),
                            Uniform::new(
                                "rubix_cap_radii",
                                (mask.radii[0], mask.radii[1], mask.radii[2], mask.radii[3]),
                            ),
                            Uniform::new("rubix_cap_origin", mask.origin),
                        ],
                        Kind::Unspecified,
                    );
                    cache.insert(key, (inputs, element.clone()));
                    element
                });
                elements.push(RubixRenderElement::BorderRing(BorderRingElement::new(inner)));
            }
        }
    }

    if wants_backdrop(&material) {
        let tonemap = material.backdrop_tonemap || wallpaper_sdr_tonemap;
        let hdr_pass = matches!(mode, SpaceMode::HdrComposite);
        let refraction = if material.refract {
            Refraction {
                strength: deco.refract_strength * scale as f32,
                facet_size: deco.refract_facet_size * scale as f32,
                dispersion: deco.refract_dispersion,
                // Filled in by `backdrop_element`, which owns the crop.
                uv_origin: (0.0, 0.0),
                uv_per_px: (0.0, 0.0),
            }
        } else {
            Refraction::NONE
        };
        for piece in &geometry.pieces {
            if let Some((_, quad)) = state.wallpaper.backdrop_element(
                renderer,
                &name,
                output_geo.size,
                *piece,
                scale,
                tonemap,
                material.backdrop_blur,
                hdr_pass,
                state.sdr_white_nits,
                refraction,
                Some(mask_for(piece)),
            ) {
                elements.push(quad);
            }
        }
    }

    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_only_when_translucent_and_a_knob_is_on() {
        let mut m = BarMaterial { opacity: 1.0, backdrop_tonemap: false, backdrop_blur: true, refract: false };
        assert!(!wants_backdrop(&m), "opaque cap has nothing behind it to show");
        m.opacity = 0.8;
        assert!(wants_backdrop(&m));
        m.backdrop_blur = false;
        assert!(!wants_backdrop(&m), "no backdrop knob on means the plain wallpaper shows through");
    }

    const TOP_BAR: BarInsets = BarInsets { top: 32, bottom: 0, left: 0, right: 0 };

    #[test]
    fn top_anchored_layers_move_below_the_cap() {
        let notification = Anchor::TOP | Anchor::RIGHT;
        assert_eq!(layer_offset(notification, ExclusiveZone::Neutral, TOP_BAR), (0, 32));
        assert_eq!(layer_offset(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, ExclusiveZone::Exclusive(20), TOP_BAR), (0, 32));
    }

    #[test]
    fn exclusive_zone_minus_one_ignores_the_cap() {
        assert_eq!(layer_offset(Anchor::TOP, ExclusiveZone::DontCare, TOP_BAR), (0, 0));
    }

    #[test]
    fn layers_on_unreserved_or_spanned_axes_stay_put() {
        assert_eq!(layer_offset(Anchor::BOTTOM | Anchor::RIGHT, ExclusiveZone::Neutral, TOP_BAR), (0, 0));
        assert_eq!(layer_offset(Anchor::empty(), ExclusiveZone::Neutral, TOP_BAR), (0, 0), "centered");
        assert_eq!(layer_offset(Anchor::TOP | Anchor::BOTTOM, ExclusiveZone::Neutral, TOP_BAR), (0, 0), "spans the axis");
    }

    #[test]
    fn layers_follow_every_reserving_edge() {
        let all = BarInsets { top: 32, bottom: 28, left: 40, right: 50 };
        assert_eq!(layer_offset(Anchor::BOTTOM | Anchor::LEFT, ExclusiveZone::Neutral, all), (40, -28));
        assert_eq!(layer_offset(Anchor::RIGHT, ExclusiveZone::Exclusive(5), all), (-50, 0));
        assert_eq!(layer_offset(Anchor::TOP | Anchor::LEFT, ExclusiveZone::Neutral, BarInsets::default()), (0, 0));
    }

    #[test]
    fn physical_mask_scales_hole_and_radii() {
        let geometry = CapGeometry {
            hole: Rectangle::<i32, Logical>::new((0, 30).into(), (1000, 570).into()),
            radii: [16, 16, 0, 0],
            pieces: vec![],
            lips: vec![],
        };
        let (hole, radii) = physical_mask(&geometry, 2.0);
        assert_eq!(hole, [0.0, 60.0, 2000.0, 1200.0]);
        assert_eq!(radii, [32.0, 32.0, 0.0, 0.0]);
    }

    #[test]
    fn shape_inputs_grow_the_area_to_whole_pixels_and_keep_the_exact_rect() {
        use crate::bar_scene::LocalRect;
        let v = Visual {
            rect: LocalRect::new(10.5, 4.25, 20.0, 6.0),
            kind: ItemKind::Shape { radii: [3.0; 4], color: [1.0; 4], nits: None },
            alpha: 0.5,
        };
        let i = shape_inputs(&v, Color32F::new(1.0, 1.0, 1.0, 1.0), 2.0).expect("drawn");
        assert_eq!(i.area, Rectangle::<i32, Logical>::new((9, 3).into(), (23, 9).into()));
        assert_eq!(i.rect, (3.0, 2.5, 43.0, 14.5));
        assert_eq!(i.radii.0, 6.0);
        assert_eq!(i.soft, 0.0);
        assert_eq!(i.alpha, 0.5);
    }

    #[test]
    fn glow_reaches_its_softness_beyond_the_rect() {
        use crate::bar_scene::LocalRect;
        let v = Visual {
            rect: LocalRect::new(10.0, 10.0, 4.0, 4.0),
            kind: ItemKind::Glow { radii: [0.0; 4], color: [1.0; 4], softness: 6.0, taper: 0.0, nits: None },
            alpha: 1.0,
        };
        let i = shape_inputs(&v, Color32F::new(1.0, 1.0, 1.0, 1.0), 1.0).expect("drawn");
        assert!(i.area.loc.x <= 10 - 6 && i.area.loc.y <= 10 - 6);
        assert!(i.area.loc.x + i.area.size.w >= 14 + 6);
        assert_eq!(i.soft, 6.0);
    }

    #[test]
    fn invisible_shapes_make_no_element() {
        use crate::bar_scene::LocalRect;
        let mut v = Visual {
            rect: LocalRect::new(0.0, 0.0, 4.0, 4.0),
            kind: ItemKind::Shape { radii: [0.0; 4], color: [1.0; 4], nits: None },
            alpha: 0.0,
        };
        let white = Color32F::new(1.0, 1.0, 1.0, 1.0);
        assert!(shape_inputs(&v, white, 1.0).is_none());
        v.alpha = 1.0;
        v.rect.w = 0.0;
        assert!(shape_inputs(&v, white, 1.0).is_none());
    }
}

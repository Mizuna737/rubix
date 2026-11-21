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

use smithay::backend::renderer::element::{Kind, RenderElement};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Color32F, ImportAll, ImportMem, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{Logical, Rectangle};

use crate::bar_geometry::{cap_geometry, CapGeometry};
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

thread_local! {
    // One fill element per (output, piece), reused while its inputs are
    // unchanged: `PixelShaderElement::new` mints a fresh `Id`, and an id that
    // changes every frame fully damages its area every frame. Same reasoning
    // as the border ring cache in decoration.rs.
    static FILL_CACHE: RefCell<HashMap<(String, usize), (FillInputs, PixelShaderElement)>> =
        RefCell::new(HashMap::new());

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
            Some(theme) => abs10k_to_display_srgb(theme.surface.abs10k, state.sdr_white_nits),
            None => FALLBACK_COLOR,
        };
        Color32F::new(r, g, b, 1.0)
    });
    // Handed to the shader already in the destination's space, like the
    // border ring: linear BT.2020 at absolute nits on the HDR pass, sRGB
    // elsewhere.
    let color = if hdr {
        crate::hdr_shaders::srgb_to_bt2020_abs10k(base, state.sdr_white_nits)
    } else {
        base
    };

    let (hole, radii) = physical_mask(&geometry, scale);
    let mask_for = |piece: &Rectangle<i32, Logical>| {
        let origin = piece.loc.to_physical_precise_round::<_, i32>(scale);
        CapMask { hole, radii, origin: (origin.x as f32, origin.y as f32) }
    };

    let mut elements: Vec<RubixRenderElement<R>> = Vec::new();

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

    #[test]
    fn physical_mask_scales_hole_and_radii() {
        let geometry = CapGeometry {
            hole: Rectangle::<i32, Logical>::new((0, 30).into(), (1000, 570).into()),
            radii: [16, 16, 0, 0],
            pieces: vec![],
        };
        let (hole, radii) = physical_mask(&geometry, 2.0);
        assert_eq!(hole, [0.0, 60.0, 2000.0, 1200.0]);
        assert_eq!(radii, [32.0, 32.0, 0.0, 0.0]);
    }
}

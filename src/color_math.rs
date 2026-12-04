//! CPU-side transfer functions (sRGB, SMPTE ST 2084 PQ) and the lookup tables
//! built from them.
//!
//! The shaders carry their own GLSL copies; this is the one Rust home. The
//! blur and palette passes touch tens of millions of samples, so they go
//! through the 8/10-bit tables below rather than calling `powf` per sample.

use std::sync::OnceLock;

const PQ_M1: f64 = 0.1593017578125;
const PQ_M2: f64 = 78.84375;
const PQ_C1: f64 = 0.8359375;
const PQ_C2: f64 = 18.8515625;
const PQ_C3: f64 = 18.6875;

/// PQ unit value (1.0 == 10000 cd/m^2) -> PQ signal 0..1, unclamped above.
fn pq_encode_unit(value: f64) -> f64 {
    let ym = value.max(0.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym)).powf(PQ_M2)
}

/// Inverse of [`pq_encode_unit`].
fn pq_decode_unit(signal: f64) -> f64 {
    let ep = signal.max(0.0).powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = PQ_C2 - PQ_C3 * ep;
    if den <= 0.0 {
        return 1.0;
    }
    (num / den).powf(1.0 / PQ_M1)
}

/// PQ signal (0..1) -> luminance in cd/m^2.
pub(crate) fn pq_eotf(signal: f64) -> f64 {
    pq_decode_unit(signal) * 10000.0
}

/// Luminance in cd/m^2 -> PQ signal (0..1).
pub(crate) fn pq_oetf(nits: f64) -> f64 {
    pq_encode_unit((nits / 10000.0).clamp(0.0, 1.0))
}

/// Linear (1.0 == 10000 cd/m^2) to PQ code 0..1.
pub(crate) fn pq_encode(value: f32) -> f32 {
    pq_encode_unit(value as f64) as f32
}

/// Inverse of [`pq_encode`].
pub(crate) fn pq_decode(code: f32) -> f32 {
    pq_decode_unit(code as f64) as f32
}

pub(crate) fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub(crate) fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

pub(crate) fn srgb_to_linear_f32(v: f32) -> f32 {
    srgb_to_linear(v as f64) as f32
}

pub(crate) fn linear_to_srgb_f32(v: f32) -> f32 {
    linear_to_srgb(v as f64) as f32
}

/// 10-bit PQ code -> luminance in cd/m^2.
pub(crate) fn pq_decode_lut() -> &'static [f32; 1024] {
    static LUT: OnceLock<[f32; 1024]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|code| pq_eotf(code as f64 / 1023.0) as f32))
}

/// Luminance in cd/m^2 -> nearest 10-bit PQ code. Equivalent to
/// `round(pq_oetf(nits) * 1023)` up to float ties: PQ is monotonic, so the
/// code is the count of midpoints (in luminance) at or below the input.
pub(crate) fn pq_encode_code(nits: f32) -> u32 {
    static MIDPOINTS: OnceLock<[f32; 1023]> = OnceLock::new();
    let midpoints = MIDPOINTS
        .get_or_init(|| std::array::from_fn(|c| pq_eotf((c as f64 + 0.5) / 1023.0) as f32));
    midpoints.partition_point(|&m| m <= nits) as u32
}

/// 8-bit sRGB code -> linear light 0..1.
pub(crate) fn srgb_decode_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|code| srgb_to_linear(code as f64 / 255.0) as f32))
}

/// Linear light (clamped to 0..1) -> nearest 8-bit sRGB code.
pub(crate) fn srgb_encode_code(linear: f32) -> u8 {
    static MIDPOINTS: OnceLock<[f32; 255]> = OnceLock::new();
    let midpoints = MIDPOINTS
        .get_or_init(|| std::array::from_fn(|c| srgb_to_linear((c as f64 + 0.5) / 255.0) as f32));
    midpoints.partition_point(|&m| m <= linear.clamp(0.0, 1.0)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_luts_match_the_direct_formula_for_every_code() {
        for code in 0..1024u32 {
            let nits = pq_eotf(code as f64 / 1023.0);
            assert_eq!(pq_decode_lut()[code as usize], nits as f32);
            assert_eq!(pq_encode_code(nits as f32), code, "round trip at code {code}");
        }
        // Between codes, the table encode agrees with the old per-sample formula.
        for i in 0..20_000 {
            let nits = (i as f32 / 20_000.0).powi(3) * 10_000.0;
            let old = (pq_oetf(nits as f64) * 1023.0).round().clamp(0.0, 1023.0) as i64;
            let new = pq_encode_code(nits) as i64;
            assert!((old - new).abs() <= 1, "{nits}: {old} vs {new}");
        }
        assert_eq!(pq_encode_code(-5.0), 0);
        assert_eq!(pq_encode_code(1.0e9), 1023);
    }

    #[test]
    fn srgb_luts_match_the_direct_formula_for_every_code() {
        for code in 0..256usize {
            let linear = srgb_to_linear(code as f64 / 255.0);
            assert_eq!(srgb_decode_lut()[code], linear as f32);
            assert_eq!(srgb_encode_code(linear as f32) as usize, code, "round trip at {code}");
        }
        for i in 0..20_000 {
            let v = i as f32 / 19_999.0;
            let old = (linear_to_srgb(v as f64) * 255.0).round().clamp(0.0, 255.0) as i64;
            let new = srgb_encode_code(v) as i64;
            assert!((old - new).abs() <= 1, "{v}: {old} vs {new}");
        }
        assert_eq!(srgb_encode_code(-1.0), 0);
        assert_eq!(srgb_encode_code(2.0), 255);
    }
}

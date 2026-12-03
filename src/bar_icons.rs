//! Icon images for the bar: a registry the modules put sources into (the draw
//! list carries only the key), and a renderer-side cache of rasterized
//! textures. Reusable by anything that draws `ItemKind::Icon`.
//!
//! Sources are a file (SVG through resvg, PNG/JPEG through the `image`
//! crate) or raw straight-alpha RGBA pixels. A source is rasterized to a
//! square, premultiplied buffer at `size * scale`, fitted and centered, once
//! per (key, pixel size).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use image::imageops::{self, FilterType};
use image::RgbaImage;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{MemoryBuffer, MemoryRenderBuffer};
use smithay::utils::Transform;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) enum IconSource {
    File(PathBuf),
    /// A file whose coverage is kept and whose color is replaced by `rgba` (straight alpha), so a
    /// monochrome icon follows the theme.
    Tinted { path: PathBuf, rgba: [u8; 4] },
    /// Straight (non-premultiplied) RGBA.
    Raw { width: u32, height: u32, rgba: Vec<u8> },
}

/// Bounds the registry and the texture cache; both refill from live scenes.
const REGISTRY_LIMIT: usize = 1024;
const CACHE_LIMIT: usize = 256;
/// Nothing drawn in a bar needs more than this; keeps a hostile size request cheap.
const MAX_PX: u32 = 512;

static REGISTRY: Mutex<Option<HashMap<u64, Arc<IconSource>>>> = Mutex::new(None);

#[derive(Default)]
struct Textures {
    map: HashMap<(u64, u32), (u64, Option<MemoryRenderBuffer>)>,
    clock: u64,
}

impl Textures {
    fn get(&mut self, key: (u64, u32)) -> Option<Option<MemoryRenderBuffer>> {
        self.clock += 1;
        let entry = self.map.get_mut(&key)?;
        entry.0 = self.clock;
        Some(entry.1.clone())
    }

    /// Full, it drops the half used least recently rather than every icon on screen.
    fn insert(&mut self, key: (u64, u32), buffer: Option<MemoryRenderBuffer>) {
        if self.map.len() >= CACHE_LIMIT {
            let mut stamps: Vec<u64> = self.map.values().map(|v| v.0).collect();
            let (_, cutoff, _) = stamps.select_nth_unstable(CACHE_LIMIT / 2);
            let cutoff = *cutoff;
            self.map.retain(|_, v| v.0 >= cutoff);
        }
        self.clock += 1;
        self.map.insert(key, (self.clock, buffer));
    }
}

thread_local! {
    static TEXTURES: RefCell<Textures> = RefCell::new(Textures::default());
    /// Keys whose file already failed to load, so each is reported once.
    static WARNED: RefCell<std::collections::HashSet<u64>> = RefCell::new(Default::default());
}

fn warn_once(key: u64, source: Option<&IconSource>) {
    let Some(IconSource::File(path) | IconSource::Tinted { path, .. }) = source else { return };
    if WARNED.with_borrow_mut(|w| w.insert(key)) {
        tracing::warn!("bar icon {} could not be loaded; drawing nothing", path.display());
    }
}

/// Stores `source` and returns the key an `ItemKind::Icon` names it by. The
/// key is a hash of the content, so an unchanged icon keeps its key (and its
/// scene item morphs) while a changed one crossfades.
pub(crate) fn register(source: IconSource) -> u64 {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    let key = hasher.finish();
    if let Ok(mut guard) = REGISTRY.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() >= REGISTRY_LIMIT && !map.contains_key(&key) {
            map.clear();
        }
        map.entry(key).or_insert_with(|| Arc::new(source));
    }
    key
}

fn source(key: u64) -> Option<Arc<IconSource>> {
    REGISTRY.lock().ok()?.as_ref()?.get(&key).cloned()
}

/// The texture for `key` at `px` by `px` physical pixels, rasterized on first
/// use. The buffer is shared on every call, so its element id (and therefore
/// damage tracking) is stable until the source or size changes.
pub(crate) fn texture(key: u64, px: u32) -> Option<MemoryRenderBuffer> {
    let px = px.clamp(1, MAX_PX);
    TEXTURES.with_borrow_mut(|cache| {
        if let Some(hit) = cache.get((key, px)) {
            return hit;
        }
        let src = source(key);
        let bgra = src.as_deref().and_then(|s| rasterize(s, px));
        if bgra.is_none() {
            warn_once(key, src.as_deref());
        }
        let buffer = bgra.map(|bgra| {
            MemoryRenderBuffer::from_memory(
                MemoryBuffer::from_slice(&bgra, Fourcc::Argb8888, (px as i32, px as i32)),
                1,
                Transform::Normal,
                None,
            )
        });
        cache.insert((key, px), buffer.clone());
        buffer
    })
}

/// Premultiplied Argb8888 (little-endian B, G, R, A) pixels, `px` square.
fn rasterize(source: &IconSource, px: u32) -> Option<Vec<u8>> {
    let premultiplied_rgba = match source {
        IconSource::File(path) | IconSource::Tinted { path, .. } => {
            let data = std::fs::read(path).ok()?;
            let svg = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
            if svg {
                rasterize_svg(&data, px)?
            } else {
                let img = image::load_from_memory(&data).ok()?.to_rgba8();
                fit(premultiply(img), px)
            }
        }
        IconSource::Raw { width, height, rgba } => {
            let img = RgbaImage::from_raw(*width, *height, rgba.clone())?;
            fit(premultiply(img), px)
        }
    };
    let premultiplied_rgba = match source {
        IconSource::Tinted { rgba, .. } => tint(premultiplied_rgba, *rgba),
        _ => premultiplied_rgba,
    };
    Some(rgba_to_argb8888(&premultiplied_rgba))
}

/// Replaces the color of premultiplied pixels with `color`, keeping their coverage.
pub(crate) fn tint(mut premultiplied: Vec<u8>, color: [u8; 4]) -> Vec<u8> {
    for p in premultiplied.chunks_exact_mut(4) {
        let a = p[3] as u32 * color[3] as u32 / 255;
        for i in 0..3 {
            p[i] = (color[i] as u32 * a / 255) as u8;
        }
        p[3] = a as u8;
    }
    premultiplied
}

fn rasterize_svg(data: &[u8], px: u32) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let scale = (px as f32 / size.width()).min(px as f32 / size.height());
    let dx = (px as f32 - size.width() * scale) / 2.0;
    let dy = (px as f32 - size.height() * scale) / 2.0;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(px, px)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap.take())
}

fn premultiply(mut img: RgbaImage) -> RgbaImage {
    for p in img.pixels_mut() {
        let a = p.0[3] as u32;
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    img
}

/// Scales a premultiplied image to fit a `px` square, centered on transparent.
fn fit(img: RgbaImage, px: u32) -> Vec<u8> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return vec![0; (px * px * 4) as usize];
    }
    let scale = (px as f32 / w as f32).min(px as f32 / h as f32);
    let (nw, nh) = (((w as f32 * scale).round() as u32).clamp(1, px), ((h as f32 * scale).round() as u32).clamp(1, px));
    let scaled = if (nw, nh) == (w, h) { img } else { imageops::resize(&img, nw, nh, FilterType::CatmullRom) };
    let mut canvas = RgbaImage::new(px, px);
    imageops::replace(&mut canvas, &scaled, ((px - nw) / 2) as i64, ((px - nh) / 2) as i64);
    canvas.into_raw()
}

fn rgba_to_argb8888(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()
}

/// StatusNotifierItem pixmaps are ARGB32 in network byte order (bytes A, R, G,
/// B per pixel); this returns straight RGBA. A trailing partial pixel is dropped.
pub(crate) fn argb_to_rgba(argb: &[u8]) -> Vec<u8> {
    argb.chunks_exact(4).flat_map(|p| [p[1], p[2], p[3], p[0]]).collect()
}

/// The index of the pixmap to use for a `target`-pixel icon: the smallest one
/// at least that big, else the largest. Malformed sizes are skipped; ties go
/// to the earliest.
pub(crate) fn best_pixmap(sizes: &[(i32, i32)], target: u32) -> Option<usize> {
    let edge = |s: &(i32, i32)| (s.0 > 0 && s.1 > 0).then(|| s.0.max(s.1) as u32);
    let valid = || sizes.iter().enumerate().filter_map(|(i, s)| edge(s).map(|e| (i, e)));
    valid()
        .filter(|(_, e)| *e >= target)
        .min_by_key(|(i, e)| (*e, *i))
        .or_else(|| valid().max_by_key(|(i, e)| (*e, std::cmp::Reverse(*i))))
        .map(|(i, _)| i)
}

#[cfg(test)]
#[path = "bar_icons_tests.rs"]
mod tests;

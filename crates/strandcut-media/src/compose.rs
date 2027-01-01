//! CPU multi-track compositing + audio mixing (pure functions, no
//! libav dependency, so both builds share the math and the unit
//! tests; spec section 5: plan -> composite, CPU compositor is the
//! correctness fallback — wgpu is later work).
//!
//! Canvas: the timeline's width/height/fps (default 1920x1080@30
//! from `Project::new`; the model already carried these fields).
//! Fit rule: CONTAIN — a clip is scaled preserving aspect to fit
//! entirely inside the canvas and centered; leftover canvas is
//! black (letterbox/pillarbox). A vertical 1080x1920 clip on a
//! 1920x1080 canvas therefore renders 608x1080 centered with black
//! side bars; nothing is ever cropped or stretched.
//!
//! Layer order: callers pass layers bottom-to-top (the app/export
//! iterate tracks in reverse: track 0 is the TOP of the stack,
//! matching the Titles track sitting at index 0 and the old
//! single-track preview taking the first visible track).
//! `visible=false` tracks are excluded by the caller; `muted`
//! tracks are excluded from mixing by the caller.
//!
//! Blending: non-premultiplied RGBA8 alpha-over. Effective alpha =
//! (src_alpha/255) * clip_opacity. The canvas starts opaque black,
//! so the result is always opaque (alpha 255), which is what both
//! the preview and the H.264 encoder want. Scaling is bilinear.
//!
//! P1: a layer also carries evaluated keyframe transform
//! (scale about the contain-fit rect center, offset as a fraction
//! of canvas size; the rect may extend past the canvas and is
//! clipped) and the clip's effect chain is applied to the layer
//! frame before compositing ([`apply_effects`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use strandcut_core::{parse_cube, CubeLut, Effect, EffectKind};

use crate::decode::RgbaFrame;

/// Destination rectangle of a contained clip inside the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FitRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Contain-fit `src_w x src_h` into `canvas_w x canvas_h`,
/// centered. Degenerate inputs yield a zero rect.
pub fn fit_rect(src_w: u32, src_h: u32, canvas_w: u32, canvas_h: u32) -> FitRect {
    if src_w == 0 || src_h == 0 || canvas_w == 0 || canvas_h == 0 {
        return FitRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }
    let scale = (canvas_w as f64 / src_w as f64).min(canvas_h as f64 / src_h as f64);
    let width = ((src_w as f64 * scale).round() as u32).clamp(1, canvas_w);
    let height = ((src_h as f64 * scale).round() as u32).clamp(1, canvas_h);
    FitRect {
        x: (canvas_w - width) / 2,
        y: (canvas_h - height) / 2,
        width,
        height,
    }
}

/// Preview canvas size for a timeline canvas: cap width at 960
/// (the existing preview cap), keep aspect, even height.
pub fn preview_canvas_dimensions(canvas_w: u32, canvas_h: u32) -> (u32, u32) {
    crate::decode::preview_dimensions(canvas_w, canvas_h)
}

/// One compositing layer: a decoded frame plus its evaluated
/// clip properties at the render instant (opacity, keyframe
/// scale/offset). Effects are applied to the frame beforehand
/// via [`apply_effects`].
#[derive(Debug, Clone, Copy)]
pub struct Layer<'a> {
    pub frame: &'a RgbaFrame,
    pub opacity: f64,
    /// Scale about the contain-fit rect center (1.0 = contain).
    pub scale: f64,
    /// Offset as a fraction of canvas width/height.
    pub offset_x: f64,
    pub offset_y: f64,
}

impl<'a> Layer<'a> {
    pub fn new(frame: &'a RgbaFrame, opacity: f64) -> Self {
        Layer {
            frame,
            opacity,
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

/// Apply a clip's effect chain (in order) to a layer frame.
/// Disabled/neutral effects are an exact pass-through: when no
/// effect is active the input is returned borrowed, zero-copy.
/// Blur radius is in px at 1080p reference height, scaled by
/// frame height so preview (≤960 wide) and full-res export blur
/// by the same visual amount. Alpha is never touched (color
/// effects on RGB only; blur likewise, so alpha edges stay
/// crisp — a documented simplification).
///
/// The color effects (grade/curves/LUT/vignette/wheels/HSL,
/// study #10/#11) are the same code path for preview,
/// playback and libav export, so all three agree pixel for
/// pixel. A LUT effect whose file is missing or unparsable
/// is an explicit error (never a silent pass-through); the
/// caller surfaces it (export aborts, preview shows it).
pub fn apply_effects<'a>(
    frame: &'a RgbaFrame,
    effects: &[Effect],
) -> Result<Cow<'a, RgbaFrame>, String> {
    if !effects.iter().any(Effect::is_active) {
        return Ok(Cow::Borrowed(frame));
    }
    let mut out = frame.clone();
    for effect in effects.iter().filter(|e| e.is_active()) {
        match effect.kind {
            EffectKind::Brightness => {
                let delta = (effect.value * 255.0) as f32;
                for px in out.data.as_chunks_mut::<4>().0 {
                    for channel in &mut px[..3] {
                        *channel = (*channel as f32 + delta).clamp(0.0, 255.0).round() as u8;
                    }
                }
            }
            EffectKind::Contrast => {
                let factor = effect.value as f32;
                for px in out.data.as_chunks_mut::<4>().0 {
                    for channel in &mut px[..3] {
                        *channel = ((*channel as f32 - 128.0) * factor + 128.0)
                            .clamp(0.0, 255.0)
                            .round() as u8;
                    }
                }
            }
            EffectKind::Saturation => {
                let factor = effect.value as f32;
                for px in out.data.as_chunks_mut::<4>().0 {
                    let gray = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
                    for channel in &mut px[..3] {
                        *channel = (gray + (*channel as f32 - gray) * factor)
                            .clamp(0.0, 255.0)
                            .round() as u8;
                    }
                }
            }
            EffectKind::Blur => {
                let radius = (effect.value * out.height as f64 / 1080.0).round().max(1.0) as u32;
                box_blur(&mut out, radius);
            }
            EffectKind::Grade => apply_grade(&mut out, effect),
            EffectKind::Curves => apply_curves(&mut out, effect),
            EffectKind::Lut => apply_lut(&mut out, effect)?,
            EffectKind::Vignette => apply_vignette(&mut out, effect),
            EffectKind::ColorWheels => apply_wheels(&mut out, effect),
            EffectKind::HslSecondary => apply_hsl_secondary(&mut out, effect),
        }
    }
    Ok(Cow::Owned(out))
}

fn write_rgb(px: &mut [u8; 4], rgb: [f32; 3]) {
    for c in 0..3 {
        px[c] = (rgb[c].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

fn read_rgb(px: &[u8; 4]) -> [f32; 3] {
    [
        px[0] as f32 / 255.0,
        px[1] as f32 / 255.0,
        px[2] as f32 / 255.0,
    ]
}

fn luma709(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Basic correction (study #10). Order: exposure (EV) ->
/// temperature/tint channel gains -> luma-weighted
/// shadows/highlights/blacks/whites offsets -> contrast
/// about mid gray -> saturation about Rec.709 luma. All
/// parameters are offsets neutral at 0 (saturation -1 is
/// grayscale, contrast -1 is flat mid gray).
fn apply_grade(frame: &mut RgbaFrame, effect: &Effect) {
    let p = effect.all_params();
    let (exposure, contrast, highlights, shadows, whites, blacks, temperature, tint, saturation) = (
        p[0] as f32,
        p[1] as f32,
        p[2] as f32,
        p[3] as f32,
        p[4] as f32,
        p[5] as f32,
        p[6] as f32,
        p[7] as f32,
        p[8] as f32,
    );
    let exposure_gain = 2f32.powf(exposure);
    let temp_r = 1.0 + 0.25 * temperature;
    let temp_b = 1.0 - 0.25 * temperature;
    let tint_g = 1.0 - 0.2 * tint;
    let tint_rb = 1.0 + 0.05 * tint;
    for px in frame.data.as_chunks_mut::<4>().0 {
        let mut rgb = read_rgb(px);
        rgb[0] *= exposure_gain * temp_r * tint_rb;
        rgb[1] *= exposure_gain * tint_g;
        rgb[2] *= exposure_gain * temp_b * tint_rb;
        let y = luma709(rgb).clamp(0.0, 1.0);
        let shadow_w = (1.0 - y) * (1.0 - y);
        let highlight_w = y * y;
        let black_w = shadow_w * shadow_w * shadow_w;
        let white_w = highlight_w * highlight_w * highlight_w;
        let offset = shadows * 0.35 * shadow_w
            + highlights * 0.35 * highlight_w
            + blacks * 0.3 * black_w
            + whites * 0.3 * white_w;
        for channel in &mut rgb {
            *channel += offset;
            *channel = (*channel - 0.5) * (1.0 + contrast) + 0.5;
        }
        let gray = luma709(rgb);
        for channel in &mut rgb {
            *channel = gray + (*channel - gray) * (1.0 + saturation);
        }
        write_rgb(px, rgb);
    }
}

/// RGB curves through 256-entry LUTs: master first, then
/// the per-channel curve, blended by the mix parameter.
fn apply_curves(frame: &mut RgbaFrame, effect: &Effect) {
    let Some(curve) = &effect.curve else {
        return;
    };
    let mix = effect.value as f32;
    let master = curve.build_lut(strandcut_core::CURVE_MASTER);
    let channels = [
        curve.build_lut(strandcut_core::CURVE_RED),
        curve.build_lut(strandcut_core::CURVE_GREEN),
        curve.build_lut(strandcut_core::CURVE_BLUE),
    ];
    for px in frame.data.as_chunks_mut::<4>().0 {
        for c in 0..3 {
            let curved = channels[c][master[px[c] as usize] as usize] as f32;
            px[c] = (px[c] as f32 * (1.0 - mix) + curved * mix)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

/// Parsed-LUT cache keyed by path, invalidated by mtime +
/// length so editing the .cube file takes effect without a
/// restart. Shared by preview/playback/export.
type LutCache = Mutex<HashMap<PathBuf, (u64, u64, Arc<CubeLut>)>>;

fn lut_cache() -> &'static LutCache {
    static CACHE: OnceLock<LutCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Load (and cache) a `.cube` LUT file. Explicit errors for
/// missing/unreadable/unparsable files — a LUT effect never
/// silently passes through.
pub fn load_cube_lut(path: &Path) -> Result<Arc<CubeLut>, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("LUT file {} cannot be read: {e}", path.display()))?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let len = metadata.len();
    if let Ok(cache) = lut_cache().lock() {
        if let Some((cached_mtime, cached_len, lut)) = cache.get(path) {
            if *cached_mtime == mtime && *cached_len == len {
                return Ok(lut.clone());
            }
        }
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("LUT file {} cannot be read: {e}", path.display()))?;
    let lut = parse_cube(&text)
        .map_err(|e| format!("LUT file {} is not a valid .cube: {e}", path.display()))?;
    let lut = Arc::new(lut);
    if let Ok(mut cache) = lut_cache().lock() {
        cache.insert(path.to_path_buf(), (mtime, len, lut.clone()));
    }
    Ok(lut)
}

fn apply_lut(frame: &mut RgbaFrame, effect: &Effect) -> Result<(), String> {
    let Some(path) = effect.lut_path.as_deref() else {
        return Ok(());
    };
    let lut = load_cube_lut(Path::new(path))?;
    let intensity = effect.value as f32;
    for px in frame.data.as_chunks_mut::<4>().0 {
        let rgb = read_rgb(px);
        let mapped = lut.sample(rgb);
        write_rgb(
            px,
            [
                rgb[0] * (1.0 - intensity) + mapped[0] * intensity,
                rgb[1] * (1.0 - intensity) + mapped[1] * intensity,
                rgb[2] * (1.0 - intensity) + mapped[2] * intensity,
            ],
        );
    }
    Ok(())
}

/// Vignette: radial falloff from `midpoint` (normalized
/// radius, 1 = corner) over a feather width; negative
/// amount darkens toward the corners, positive brightens.
fn apply_vignette(frame: &mut RgbaFrame, effect: &Effect) {
    let amount = effect.param(0) as f32;
    let midpoint = effect.param(1) as f32;
    let feather = effect.param(2) as f32;
    let (w, h) = (frame.width as f32, frame.height as f32);
    if w == 0.0 || h == 0.0 {
        return;
    }
    let aspect = w / h;
    let corner = (aspect * aspect + 1.0).sqrt();
    let width = 0.1 + feather * 0.9;
    for y in 0..frame.height {
        let dy = (y as f32 + 0.5) / h * 2.0 - 1.0;
        for x in 0..frame.width {
            let dx = ((x as f32 + 0.5) / w * 2.0 - 1.0) * aspect;
            let r = (dx * dx + dy * dy).sqrt() / corner;
            let t = ((r - midpoint) / width).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            let factor = 1.0 + amount * smooth;
            let i = ((y * frame.width + x) * 4) as usize;
            for c in 0..3 {
                frame.data[i + c] = (frame.data[i + c] as f32 * factor)
                    .clamp(0.0, 255.0)
                    .round() as u8;
            }
        }
    }
}

/// Lift/gamma/gain per channel (ASC-CDL-shaped):
/// out = clamp(in * gain + lift) ^ (1 / gamma).
fn apply_wheels(frame: &mut RgbaFrame, effect: &Effect) {
    let p = effect.all_params();
    for px in frame.data.as_chunks_mut::<4>().0 {
        let mut rgb = read_rgb(px);
        for c in 0..3 {
            let lift = p[c] as f32;
            let gamma = p[3 + c] as f32;
            let gain = p[6 + c] as f32;
            rgb[c] = (rgb[c] * gain + lift).max(0.0).powf(1.0 / gamma);
        }
        write_rgb(px, rgb);
    }
}

fn rgb_to_hsl(rgb: [f32; 3]) -> (f32, f32, f32) {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    let l = (max + min) / 2.0;
    if (max - min).abs() < 1e-9 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == rgb[0] {
        ((rgb[1] - rgb[2]) / d).rem_euclid(6.0)
    } else if max == rgb[1] {
        (rgb[2] - rgb[0]) / d + 2.0
    } else {
        (rgb[0] - rgb[1]) / d + 4.0
    } / 6.0;
    (h.rem_euclid(1.0), s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s <= 0.0 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)]
}

/// HSL secondary: pixels whose hue falls in the selected
/// band (soft edges, gated by saturation so grays are
/// untouched) get hue/saturation/luminance shifts scaled
/// by the band weight.
fn apply_hsl_secondary(frame: &mut RgbaFrame, effect: &Effect) {
    let center = effect.param(0) as f32;
    let width = effect.param(1) as f32;
    let hue_shift = effect.param(2) as f32;
    let sat_shift = effect.param(3) as f32;
    let lum_shift = effect.param(4) as f32;
    for px in frame.data.as_chunks_mut::<4>().0 {
        let rgb = read_rgb(px);
        let (h, s, l) = rgb_to_hsl(rgb);
        let distance = (h - center).abs();
        let distance = distance.min(1.0 - distance);
        let half = width / 2.0;
        let band = if distance <= half {
            1.0
        } else {
            (1.0 - (distance - half) / (half + 0.02)).clamp(0.0, 1.0)
        };
        let weight = band * (s * 3.0).clamp(0.0, 1.0);
        if weight <= 0.0 {
            continue;
        }
        let out = hsl_to_rgb(
            (h + hue_shift * weight).rem_euclid(1.0),
            (s * (1.0 + sat_shift * weight)).clamp(0.0, 1.0),
            (l * (1.0 + lum_shift * weight)).clamp(0.0, 1.0),
        );
        write_rgb(px, out);
    }
}

/// Separable box blur over RGB (alpha preserved), edge-clamped.
/// Two passes (horizontal + vertical) of a sliding-window mean;
/// radius 1 ≈ 3px kernel. A single box pass is visibly boxy on
/// gradients vs gaussian, acceptable for the P1 basic pack and
/// fast (O(w*h) regardless of radius).
fn box_blur(frame: &mut RgbaFrame, radius: u32) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let r = radius as usize;
    let mut tmp = frame.data.clone();
    // Horizontal.
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for dx in x.saturating_sub(r)..=(x + r).min(w - 1) {
                let i = (y * w + dx) * 4;
                for c in 0..3 {
                    sum[c] += frame.data[i + c] as u32;
                }
                count += 1;
            }
            let o = (y * w + x) * 4;
            for c in 0..3 {
                tmp[o + c] = (sum[c] / count) as u8;
            }
        }
    }
    // Vertical (from tmp back into frame).
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for dy in y.saturating_sub(r)..=(y + r).min(h - 1) {
                let i = (dy * w + x) * 4;
                for c in 0..3 {
                    sum[c] += tmp[i + c] as u32;
                }
                count += 1;
            }
            let o = (y * w + x) * 4;
            for c in 0..3 {
                frame.data[o + c] = (sum[c] / count) as u8;
            }
        }
    }
}

/// Composite `layers` (bottom-to-top) onto an opaque black
/// `canvas_w x canvas_h` canvas. Returns packed RGBA8.
pub fn composite(canvas_w: u32, canvas_h: u32, layers: &[Layer<'_>]) -> RgbaFrame {
    let mut data = vec![0u8; (canvas_w as usize) * (canvas_h as usize) * 4];
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    for layer in layers {
        blend_layer(&mut data, canvas_w, canvas_h, layer);
    }
    RgbaFrame {
        width: canvas_w,
        height: canvas_h,
        data,
        pts_secs: 0.0,
    }
}

fn blend_layer(canvas: &mut [u8], canvas_w: u32, canvas_h: u32, layer: &Layer<'_>) {
    let opacity = layer.opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let src = layer.frame;
    let fit = fit_rect(src.width, src.height, canvas_w, canvas_h);
    if fit.width == 0 || fit.height == 0 {
        return;
    }
    // Keyframe transform: scale the contain rect about its
    // center, then offset by a fraction of the canvas. The
    // resulting rect is signed and may extend past the canvas;
    // the bilinear path clips to the canvas. Identity transform
    // keeps the fast path below.
    let scale = if layer.scale.is_finite() && layer.scale > 0.0 {
        layer.scale
    } else {
        1.0
    };
    let rect_w = (fit.width as f64 * scale).round().max(1.0);
    let rect_h = (fit.height as f64 * scale).round().max(1.0);
    let center_x = fit.x as f64 + fit.width as f64 / 2.0 + layer.offset_x * canvas_w as f64;
    let center_y = fit.y as f64 + fit.height as f64 / 2.0 + layer.offset_y * canvas_h as f64;
    let rect_x = center_x - rect_w / 2.0;
    let rect_y = center_y - rect_h / 2.0;
    let identity = scale == 1.0 && layer.offset_x == 0.0 && layer.offset_y == 0.0;
    let rect = fit;
    // Fast path: layer already at rect size (the common preview
    // case: 1080p decoded to 960x540 on a 960x540 canvas) —
    // direct per-pixel blend, no resampling math.
    if identity && src.width == rect.width && src.height == rect.height {
        let opacity_f = opacity as f32;
        for dy in 0..rect.height {
            let src_row = (dy * src.width * 4) as usize;
            let dst_row = (((rect.y + dy) * canvas_w + rect.x) * 4) as usize;
            for dx in 0..rect.width as usize {
                let si = src_row + dx * 4;
                let eff_a = (src.data[si + 3] as f32 / 255.0) * opacity_f;
                if eff_a <= 0.0 {
                    continue;
                }
                let di = dst_row + dx * 4;
                if eff_a >= 1.0 {
                    canvas[di..di + 3].copy_from_slice(&src.data[si..si + 3]);
                } else {
                    for c in 0..3 {
                        canvas[di + c] = (src.data[si + c] as f32 * eff_a
                            + canvas[di + c] as f32 * (1.0 - eff_a))
                            .round() as u8;
                    }
                }
                canvas[di + 3] = 255;
            }
        }
        return;
    }
    let x_scale = src.width as f64 / rect_w;
    let y_scale = src.height as f64 / rect_h;
    // Canvas-space clip of the transformed rect.
    let clip_x0 = rect_x.floor().max(0.0) as u32;
    let clip_y0 = rect_y.floor().max(0.0) as u32;
    let clip_x1 = ((rect_x + rect_w).ceil() as i64).clamp(0, canvas_w as i64) as u32;
    let clip_y1 = ((rect_y + rect_h).ceil() as i64).clamp(0, canvas_h as i64) as u32;
    for canvas_y in clip_y0..clip_y1 {
        let dy = canvas_y as f64 - rect_y;
        // Pixel-center mapping into source space.
        let sy = ((dy + 0.5) * y_scale - 0.5).clamp(0.0, (src.height - 1) as f64);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(src.height - 1);
        let fy = (sy - y0 as f64) as f32;
        for canvas_x in clip_x0..clip_x1 {
            let dx = canvas_x as f64 - rect_x;
            let sx = ((dx + 0.5) * x_scale - 0.5).clamp(0.0, (src.width - 1) as f64);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(src.width - 1);
            let fx = (sx - x0 as f64) as f32;
            let mut sample = [0f32; 4];
            for (cx, cy, weight) in [
                (x0, y0, (1.0 - fx) * (1.0 - fy)),
                (x1, y0, fx * (1.0 - fy)),
                (x0, y1, (1.0 - fx) * fy),
                (x1, y1, fx * fy),
            ] {
                let px = src.pixel(cx, cy);
                for c in 0..4 {
                    sample[c] += px[c] as f32 * weight;
                }
            }
            let eff_a = (sample[3] / 255.0) * opacity as f32;
            if eff_a <= 0.0 {
                continue;
            }
            let idx = ((canvas_y * canvas_w + canvas_x) * 4) as usize;
            for c in 0..3 {
                canvas[idx + c] =
                    (sample[c] * eff_a + canvas[idx + c] as f32 * (1.0 - eff_a)).round() as u8;
            }
            canvas[idx + 3] = 255;
        }
    }
}

/// Sum `src` into `dst` at sample offset `offset` (interleaved
/// samples; the caller aligns by timeline position). Out-of-range
/// parts are clipped.
pub fn mix_into(dst: &mut [f32], src: &[f32], offset: usize) {
    for (i, sample) in src.iter().enumerate() {
        if let Some(slot) = dst.get_mut(offset + i) {
            *slot += sample;
        }
    }
}

/// Like [`mix_into`], with a per-frame gain (keyframed volume /
/// transition fade). `gain_at` receives the frame index within
/// `dst` (0 = first frame of the destination buffer); callers map
/// that to timeline time. `channels` is the interleave factor.
pub fn mix_into_with_gain(
    dst: &mut [f32],
    src: &[f32],
    offset: usize,
    channels: usize,
    mut gain_at: impl FnMut(usize) -> f64,
) {
    mix_into_with_stereo_gain(dst, src, offset, channels, |frame| {
        let gain = gain_at(frame);
        (gain, gain)
    })
}

/// Mixer pan law (balance): center is unity on both sides,
/// hard pan silences the opposite side. Returns (left,
/// right) multipliers for pan in -1..=1.
pub fn pan_gains(pan: f64) -> (f64, f64) {
    let pan = pan.clamp(-1.0, 1.0);
    if pan < 0.0 {
        (1.0, 1.0 + pan)
    } else {
        (1.0 - pan, 1.0)
    }
}

/// Like [`mix_into_with_gain`], with separate left/right
/// gains per frame (track pan). Channel parity picks the
/// side (even = left, odd = right, matching `bus_peaks`);
/// a mono bus uses the average of the two gains. `gain_at`
/// is called once per audio frame, not once per sample.
pub fn mix_into_with_stereo_gain(
    dst: &mut [f32],
    src: &[f32],
    offset: usize,
    channels: usize,
    mut gain_at: impl FnMut(usize) -> (f64, f64),
) {
    let channels = channels.max(1);
    let mut gains = (0.0f64, 0.0f64);
    let mut current_frame = usize::MAX;
    for (i, sample) in src.iter().enumerate() {
        let index = offset + i;
        let Some(slot) = dst.get_mut(index) else {
            continue;
        };
        let frame = index / channels;
        if frame != current_frame {
            gains = gain_at(frame);
            current_frame = frame;
        }
        let gain = if channels == 1 {
            (gains.0 + gains.1) / 2.0
        } else if index % channels % 2 == 0 {
            gains.0
        } else {
            gains.1
        };
        *slot += sample * gain as f32;
    }
}

/// Soft limiter applied to the mixed bus: linear up to 0.9, then a
/// exponential knee asymptoting to 1.0, so two full-scale tracks sum
/// without hard clipping harmonics. Single-track material below
/// 0.9 passes through bit-exact.
pub fn soft_clip(sample: f32) -> f32 {
    let a = sample.abs();
    if a <= 0.9 {
        sample
    } else {
        sample.signum() * (1.0 - 0.1 * (-(a - 0.9) / 0.1).exp())
    }
}

/// Apply [`soft_clip`] in place to a mixed buffer.
pub fn soft_clip_in_place(samples: &mut [f32]) {
    for sample in samples.iter_mut() {
        *sample = soft_clip(*sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> RgbaFrame {
        RgbaFrame {
            width,
            height,
            data: rgba.repeat((width * height) as usize),
            pts_secs: 0.0,
        }
    }

    #[test]
    fn fit_rect_contain_letterbox_and_pillarbox() {
        // Same aspect: fills.
        assert_eq!(
            fit_rect(1920, 1080, 960, 540),
            FitRect {
                x: 0,
                y: 0,
                width: 960,
                height: 540
            }
        );
        // Vertical clip on landscape canvas: pillarbox.
        let rect = fit_rect(1080, 1920, 1920, 1080);
        assert_eq!(rect.height, 1080);
        assert_eq!(rect.width, 608); // 1080 * 1080/1920 = 607.5 -> 608
        assert_eq!(rect.x, (1920 - 608) / 2);
        assert_eq!(rect.y, 0);
        // 4:3 on 16:9: side bars.
        let rect = fit_rect(640, 480, 960, 540);
        assert_eq!((rect.width, rect.height), (720, 540));
        assert_eq!(rect.x, 120);
        // Degenerate.
        assert_eq!(fit_rect(0, 10, 100, 100).width, 0);
    }

    #[test]
    fn composite_half_opacity_over_blue() {
        let blue = solid(4, 4, [0, 0, 255, 255]);
        let red = solid(4, 4, [255, 0, 0, 255]);
        let out = composite(4, 4, &[Layer::new(&blue, 1.0), Layer::new(&red, 0.5)]);
        let [r, g, b, a] = out.pixel(2, 2);
        assert!((r as i32 - 128).abs() <= 1, "r={r}");
        assert_eq!(g, 0);
        assert!((b as i32 - 128).abs() <= 1, "b={b}");
        assert_eq!(a, 255);
    }

    #[test]
    fn composite_alpha_png_and_opacity_boundaries() {
        let blue = solid(4, 4, [0, 0, 255, 255]);
        // Half-alpha green (like a PNG overlay): alpha-over uses
        // src alpha even at clip opacity 1.
        let green = solid(4, 4, [0, 255, 0, 128]);
        let out = composite(4, 4, &[Layer::new(&blue, 1.0), Layer::new(&green, 1.0)]);
        let [r, g, b, _] = out.pixel(1, 1);
        assert_eq!(r, 0);
        assert!((g as i32 - 128).abs() <= 1, "g={g}");
        assert!((b as i32 - 127).abs() <= 1, "b={b}");

        // Opacity 0: top layer invisible. Opacity 1 opaque: covers.
        let red = solid(4, 4, [255, 0, 0, 255]);
        let out = composite(4, 4, &[Layer::new(&blue, 1.0), Layer::new(&red, 0.0)]);
        assert_eq!(out.pixel(1, 1), [0, 0, 255, 255]);
        let out = composite(4, 4, &[Layer::new(&blue, 1.0), Layer::new(&red, 1.0)]);
        assert_eq!(out.pixel(1, 1), [255, 0, 0, 255]);

        // No layers: opaque black (gap frame).
        let out = composite(2, 2, &[]);
        assert_eq!(out.pixel(0, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn composite_letterbox_bars_are_black() {
        // Vertical red clip on landscape canvas.
        let red = solid(2, 4, [255, 0, 0, 255]);
        let out = composite(8, 4, &[Layer::new(&red, 1.0)]);
        assert_eq!(out.pixel(0, 2), [0, 0, 0, 255]); // left bar
        assert_eq!(out.pixel(7, 2), [0, 0, 0, 255]); // right bar
        assert_eq!(out.pixel(4, 2), [255, 0, 0, 255]); // center
    }

    #[test]
    fn composite_scale_and_offset_transform() {
        // 4x4 red on 8x8 canvas: contain rect is 8x8; scale 0.5
        // shrinks to 4x4 centered, corners stay black.
        let red = solid(4, 4, [255, 0, 0, 255]);
        let layer = Layer {
            scale: 0.5,
            ..Layer::new(&red, 1.0)
        };
        let out = composite(8, 8, &[layer]);
        assert_eq!(out.pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(out.pixel(4, 4), [255, 0, 0, 255]);
        assert_eq!(out.pixel(2, 2), [255, 0, 0, 255]);
        assert_eq!(out.pixel(7, 7), [0, 0, 0, 255]);
        // Scale 2 overflows the canvas and clips (still all red).
        let layer = Layer {
            scale: 2.0,
            ..Layer::new(&red, 1.0)
        };
        let out = composite(8, 8, &[layer]);
        assert_eq!(out.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(out.pixel(7, 7), [255, 0, 0, 255]);
        // Offset +0.5 canvas width at scale 0.5: rect moves to
        // the right half; left half black, right edge red.
        let layer = Layer {
            scale: 0.5,
            offset_x: 0.5,
            ..Layer::new(&red, 1.0)
        };
        let out = composite(8, 8, &[layer]);
        assert_eq!(out.pixel(1, 4), [0, 0, 0, 255]);
        assert_eq!(out.pixel(7, 4), [255, 0, 0, 255]);
        // Offset fully off-canvas: nothing drawn, no panic.
        let layer = Layer {
            offset_x: 2.0,
            ..Layer::new(&red, 1.0)
        };
        let out = composite(8, 8, &[layer]);
        assert_eq!(out.pixel(4, 4), [0, 0, 0, 255]);
    }

    #[test]
    fn effects_neutral_identity_and_directions() {
        let frame = solid(4, 4, [100, 150, 200, 255]);
        // No effects / neutral / disabled: borrowed, identical.
        assert!(matches!(
            apply_effects(&frame, &[]).unwrap(),
            Cow::Borrowed(_)
        ));
        let neutral = [Effect::new(EffectKind::Saturation)];
        assert!(matches!(
            apply_effects(&frame, &neutral).unwrap(),
            Cow::Borrowed(_)
        ));
        let mut disabled = Effect::new(EffectKind::Brightness);
        disabled.value = 0.5;
        disabled.enabled = false;
        assert!(matches!(
            apply_effects(&frame, &[disabled]).unwrap(),
            Cow::Borrowed(_)
        ));

        // Brightness up/down moves every channel.
        let bright = [Effect {
            value: 0.2,
            ..Effect::new(EffectKind::Brightness)
        }];
        let out = apply_effects(&frame, &bright).unwrap();
        assert!(out.pixel(0, 0)[0] > 100 && out.pixel(0, 0)[2] > 200);
        // Contrast >1 pushes away from mid gray.
        let contrast = [Effect {
            value: 2.0,
            ..Effect::new(EffectKind::Contrast)
        }];
        let out = apply_effects(&frame, &contrast).unwrap();
        assert!(out.pixel(0, 0)[0] < 100, "dark gets darker");
        assert!(out.pixel(0, 0)[2] > 200, "bright gets brighter");
        // Saturation 0 = gray (all channels equal).
        let gray = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        }];
        let out = apply_effects(&frame, &gray).unwrap();
        let [r, g, b, a] = out.pixel(0, 0);
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert_eq!(a, 255);
        // Chain order matters: brightness then saturation-0 is
        // still gray; saturation-0 then brightness is gray+delta.
        let chain = [bright[0].clone(), gray[0].clone()];
        let out = apply_effects(&frame, &chain).unwrap();
        let [r, g, b, _] = out.pixel(0, 0);
        assert_eq!((r, g), (g, b));
    }

    #[test]
    fn blur_reduces_checkerboard_variance() {
        // 16x16 black/white checkerboard, alpha 128 preserved.
        let mut data = Vec::new();
        for y in 0..16u32 {
            for x in 0..16u32 {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                data.extend_from_slice(&[v, v, v, 128]);
            }
        }
        let frame = RgbaFrame {
            width: 16,
            height: 16,
            data,
            pts_secs: 0.0,
        };
        let variance = |f: &RgbaFrame| -> f64 {
            let values: Vec<f64> = f.data.iter().step_by(4).map(|v| *v as f64).collect();
            let mean = values.iter().sum::<f64>() / values.len() as f64;
            values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64
        };
        // Blur value is px at 1080p reference; a 1080-tall frame
        // would be needed for radius=value, so use a tall frame
        // trick instead: value 20 on 16px height scales to
        // round(20*16/1080)=0 -> clamped to radius 1.
        let blur = [Effect {
            value: 20.0,
            ..Effect::new(EffectKind::Blur)
        }];
        let out = apply_effects(&frame, &blur).unwrap();
        assert!(
            variance(&out) < variance(&frame) * 0.5,
            "blurred variance {} vs original {}",
            variance(&out),
            variance(&frame)
        );
        assert_eq!(out.pixel(8, 8)[3], 128, "alpha preserved");
    }

    #[test]
    fn mix_with_gain_scales_per_frame() {
        let mut bus = vec![0.0f32; 4]; // 2 stereo frames
        mix_into_with_gain(&mut bus, &[1.0, 1.0, 1.0, 1.0], 0, 2, |frame| {
            if frame == 0 {
                0.5
            } else {
                0.25
            }
        });
        assert_eq!(bus, vec![0.5, 0.5, 0.25, 0.25]);
    }

    #[test]
    fn mix_sums_and_soft_clips() {
        let mut bus = vec![0.0f32; 6];
        mix_into(&mut bus, &[0.5, -0.5, 0.25], 0);
        mix_into(&mut bus, &[0.5, 0.5], 1);
        assert_eq!(bus, vec![0.5, 0.0, 0.75, 0.0, 0.0, 0.0]);
        // Offset clipping.
        mix_into(&mut bus, &[1.0, 1.0, 1.0], 5);
        assert_eq!(bus[5], 1.0);

        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-0.9), -0.9);
        let hot = soft_clip(2.0);
        assert!(hot > 0.99 && hot <= 1.0, "hot={hot}");
        let warm = soft_clip(1.2);
        assert!(warm > 0.99 && warm < 1.0, "warm={warm}");
        assert!(soft_clip(-2.0) < -0.99);
    }

    #[test]
    fn composite_degenerate_and_clamped_inputs() {
        // No layers: opaque black canvas.
        let out = composite(3, 2, &[]);
        assert_eq!((out.width, out.height), (3, 2));
        assert!(out.data.chunks(4).all(|px| px == [0, 0, 0, 255]));
        // Zero canvas.
        let out = composite(0, 0, &[]);
        assert!(out.data.is_empty());
        let red = solid(4, 4, [255, 0, 0, 255]);
        // Opacity 0 / negative: invisible. Opacity > 1 clamps.
        for opacity in [0.0, -1.0] {
            let out = composite(4, 4, &[Layer::new(&red, opacity)]);
            assert_eq!(out.pixel(2, 2), [0, 0, 0, 255], "opacity {opacity}");
        }
        let out = composite(4, 4, &[Layer::new(&red, 2.0)]);
        assert_eq!(out.pixel(2, 2), [255, 0, 0, 255]);
        // Zero-size layer frame is skipped, not a panic.
        let empty = RgbaFrame {
            width: 0,
            height: 0,
            data: Vec::new(),
            pts_secs: 0.0,
        };
        let out = composite(4, 4, &[Layer::new(&empty, 1.0)]);
        assert_eq!(out.pixel(0, 0), [0, 0, 0, 255]);
        // Invalid scale falls back to contain (1.0).
        for scale in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            let mut layer = Layer::new(&red, 1.0);
            layer.scale = scale;
            let out = composite(4, 4, &[layer]);
            assert_eq!(out.pixel(2, 2), [255, 0, 0, 255], "scale {scale}");
        }
        // Fully offset off-canvas: nothing drawn.
        let mut layer = Layer::new(&red, 1.0);
        layer.offset_x = 5.0;
        let out = composite(4, 4, &[layer]);
        assert!(out.data.chunks(4).all(|px| px == [0, 0, 0, 255]));
        // Partially offset: drawn part clipped to canvas.
        let mut layer = Layer::new(&red, 1.0);
        layer.offset_x = 0.5;
        let out = composite(4, 4, &[layer]);
        assert_eq!(out.pixel(0, 2), [0, 0, 0, 255]);
        assert_eq!(out.pixel(3, 2), [255, 0, 0, 255]);
        // fit_rect degenerate + preview canvas delegation.
        assert_eq!(
            fit_rect(10, 10, 0, 100),
            FitRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0
            }
        );
        assert_eq!(preview_canvas_dimensions(1920, 1080), (960, 540));
        assert_eq!(preview_canvas_dimensions(640, 360), (640, 360));
    }

    #[test]
    fn effects_exact_values_and_mix_edges() {
        let frame = solid(2, 2, [100, 150, 200, 77]);
        // Brightness +0.2 = +51 per channel, alpha untouched.
        let bright = [Effect {
            value: 0.2,
            ..Effect::new(EffectKind::Brightness)
        }];
        let out = apply_effects(&frame, &bright).unwrap();
        assert_eq!(out.pixel(0, 0), [151, 201, 251, 77]);
        // Brightness clamps at 255 / 0.
        let max = [Effect {
            value: 1.0,
            ..Effect::new(EffectKind::Brightness)
        }];
        assert_eq!(
            apply_effects(&frame, &max).unwrap().pixel(0, 0),
            [255, 255, 255, 77]
        );
        let min = [Effect {
            value: -1.0,
            ..Effect::new(EffectKind::Brightness)
        }];
        assert_eq!(
            apply_effects(&frame, &min).unwrap().pixel(0, 0),
            [0, 0, 0, 77]
        );
        // Contrast 0 collapses to mid gray 128.
        let flat = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Contrast)
        }];
        assert_eq!(
            apply_effects(&frame, &flat).unwrap().pixel(0, 0),
            [128, 128, 128, 77]
        );
        // Saturation 0 gray = Rec.601 luma of (100,150,200).
        let gray = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        }];
        let luma = (0.299f32 * 100.0 + 0.587 * 150.0 + 0.114 * 200.0).round() as u8;
        assert_eq!(
            apply_effects(&frame, &gray).unwrap().pixel(0, 0),
            [luma, luma, luma, 77]
        );
        // mix_into fully out of range is a no-op.
        let mut bus = vec![1.0f32; 2];
        mix_into(&mut bus, &[5.0, 5.0], 10);
        assert_eq!(bus, vec![1.0, 1.0]);
        // Gain with channels=0 treats samples as mono frames.
        let mut bus = vec![0.0f32; 3];
        mix_into_with_gain(&mut bus, &[1.0, 1.0, 1.0], 1, 0, |frame| frame as f64);
        assert_eq!(bus, vec![0.0, 1.0, 2.0]);
        // Soft clip in place + exact knee value at 1.0:
        // 1 - 0.1*exp(-1).
        let mut samples = vec![0.5f32, 1.0, -1.0];
        soft_clip_in_place(&mut samples);
        assert_eq!(samples[0], 0.5);
        let knee = 1.0 - 0.1 * (-1.0f32).exp();
        assert!((samples[1] - knee).abs() < 1e-6, "{samples:?}");
        assert!((samples[2] + knee).abs() < 1e-6, "{samples:?}");
        assert_eq!(soft_clip(0.9), 0.9);
        assert_eq!(soft_clip(0.0), 0.0);
    }
    fn graded(frame: &RgbaFrame, sets: &[(usize, f64)]) -> RgbaFrame {
        let mut effect = Effect::new(EffectKind::Grade);
        for &(index, value) in sets {
            effect.set_param(index, value);
        }
        apply_effects(frame, &[effect]).unwrap().into_owned()
    }

    #[test]
    fn grade_directions() {
        let frame = solid(2, 2, [100, 120, 140, 255]);
        // Exposure +1 EV doubles (clamped).
        let out = graded(&frame, &[(0, 1.0)]);
        assert_eq!(out.pixel(0, 0), [200, 240, 255, 255]);
        // Temperature warms: R up, B down.
        let out = graded(&frame, &[(6, 1.0)]);
        assert!(out.pixel(0, 0)[0] > 100 && out.pixel(0, 0)[2] < 140);
        // Tint + reduces green relative to red.
        let out = graded(&frame, &[(7, 1.0)]);
        assert!(out.pixel(0, 0)[1] < 120);
        // Shadows lift dark pixels more than bright ones.
        let dark = solid(2, 2, [20, 20, 20, 255]);
        let bright = solid(2, 2, [230, 230, 230, 255]);
        let dark_lift = graded(&dark, &[(3, 1.0)]).pixel(0, 0)[0] as i32 - 20;
        let bright_lift = graded(&bright, &[(3, 1.0)]).pixel(0, 0)[0] as i32 - 230;
        assert!(dark_lift > bright_lift + 20, "{dark_lift} vs {bright_lift}");
        // Highlights pull bright down, barely touch dark.
        let bright_drop = 230 - graded(&bright, &[(2, -1.0)]).pixel(0, 0)[0] as i32;
        let dark_drop = 20 - graded(&dark, &[(2, -1.0)]).pixel(0, 0)[0] as i32;
        assert!(bright_drop > dark_drop + 20);
        // Blacks lift the deepest tones; whites raise brights.
        assert!(graded(&dark, &[(5, 1.0)]).pixel(0, 0)[0] > 40);
        assert!(graded(&bright, &[(4, -1.0)]).pixel(0, 0)[0] < 210);
        // Contrast -1 flattens toward mid gray; saturation
        // -1 grayscales.
        let out = graded(&frame, &[(1, -1.0)]);
        assert_eq!(out.pixel(0, 0), [128, 128, 128, 255]);
        let out = graded(&frame, &[(8, -1.0)]);
        let [r, g, b, _] = out.pixel(0, 0);
        assert_eq!((r, g), (g, b));
        // Neutral grade is borrowed pass-through.
        assert!(matches!(
            apply_effects(&frame, &[Effect::new(EffectKind::Grade)]).unwrap(),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn curves_lut_vignette_wheels_hsl() {
        let frame = solid(4, 4, [100, 150, 200, 255]);
        // Master curve lifting midtones.
        let mut curves = Effect::new(EffectKind::Curves);
        curves.curve.as_mut().unwrap().master = vec![(0.0, 0.0), (0.5, 0.75), (1.0, 1.0)];
        let out = apply_effects(&frame, &[curves.clone()]).unwrap();
        assert!(out.pixel(0, 0)[0] > 100);
        // Mix 0 = identity even with a curve.
        curves.set_param(0, 0.0);
        assert!(matches!(
            apply_effects(&frame, &[curves]).unwrap(),
            Cow::Borrowed(_)
        ));
        // LUT: missing file is an explicit error, never a
        // silent pass-through.
        let mut lut = Effect::new(EffectKind::Lut);
        lut.lut_path = Some("/nonexistent/look.cube".into());
        let err = apply_effects(&frame, &[lut.clone()]).unwrap_err();
        assert!(err.contains("LUT"), "{err}");
        // Real .cube file (invert 1D) applies + caches.
        let dir = std::env::temp_dir().join(format!("strandcut-lut-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("invert.cube");
        std::fs::write(&path, "LUT_1D_SIZE 2\n1 1 1\n0 0 0\n").unwrap();
        lut.lut_path = Some(path.to_string_lossy().into_owned());
        let out = apply_effects(&frame, &[lut.clone()]).unwrap();
        assert_eq!(out.pixel(0, 0), [155, 105, 55, 255]);
        // Intensity 0.5 blends halfway.
        lut.set_param(0, 0.5);
        let out = apply_effects(&frame, &[lut]).unwrap();
        assert!((out.pixel(0, 0)[0] as i32 - 128).abs() <= 1);
        let _ = std::fs::remove_dir_all(&dir);
        // Vignette darkens corners, center untouched.
        let big = solid(32, 32, [200, 200, 200, 255]);
        let mut vignette = Effect::new(EffectKind::Vignette);
        vignette.set_param(0, -1.0);
        let out = apply_effects(&big, &[vignette]).unwrap();
        assert!(out.pixel(0, 0)[0] < 120, "corner {}", out.pixel(0, 0)[0]);
        assert_eq!(out.pixel(16, 16)[0], 200);
        // Wheels: gain R doubles red; lift raises blacks.
        let mut wheels = Effect::new(EffectKind::ColorWheels);
        wheels.set_param(6, 2.0);
        let out = apply_effects(&frame, &[wheels]).unwrap();
        assert_eq!(out.pixel(0, 0)[0], 200);
        let mut wheels = Effect::new(EffectKind::ColorWheels);
        wheels.set_param(0, 0.25);
        wheels.set_param(1, 0.25);
        wheels.set_param(2, 0.25);
        let black = solid(2, 2, [0, 0, 0, 255]);
        let out = apply_effects(&black, &[wheels]).unwrap();
        assert_eq!(out.pixel(0, 0)[0], 64);
        // HSL secondary: red band desaturated, blue kept.
        let red = solid(2, 2, [220, 30, 30, 255]);
        let blue = solid(2, 2, [30, 30, 220, 255]);
        let mut hsl = Effect::new(EffectKind::HslSecondary);
        hsl.set_param(0, 0.0); // red center
        hsl.set_param(3, -1.0); // desaturate
        let out_red = apply_effects(&red, &[hsl.clone()]).unwrap();
        let [r, g, b, _] = out_red.pixel(0, 0);
        assert!(
            (r as i32 - g as i32).abs() < 40,
            "red desaturated: {r} {g} {b}"
        );
        let out_blue = apply_effects(&blue, &[hsl]).unwrap();
        assert_eq!(out_blue.pixel(0, 0), [30, 30, 220, 255]);
    }

    #[test]
    fn pan_gains_and_stereo_mix() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        assert_eq!(pan_gains(-1.0), (1.0, 0.0));
        assert_eq!(pan_gains(1.0), (0.0, 1.0));
        assert_eq!(pan_gains(-0.5), (1.0, 0.5));
        assert_eq!(pan_gains(2.0), (0.0, 1.0)); // clamped
        let mut bus = vec![0.0f32; 4];
        mix_into_with_stereo_gain(&mut bus, &[1.0, 1.0, 1.0, 1.0], 0, 2, |_| (0.5, 0.25));
        assert_eq!(bus, vec![0.5, 0.25, 0.5, 0.25]);
        // Mono bus averages.
        let mut bus = vec![0.0f32; 2];
        mix_into_with_stereo_gain(&mut bus, &[1.0, 1.0], 0, 1, |_| (1.0, 0.0));
        assert_eq!(bus, vec![0.5, 0.5]);
        // Gain callback runs once per audio frame, not per sample.
        let mut calls = 0usize;
        let mut bus = vec![0.0f32; 8];
        mix_into_with_stereo_gain(&mut bus, &[1.0; 8], 0, 2, |frame| {
            calls += 1;
            (frame as f64, 0.0)
        });
        assert_eq!(calls, 4);
        assert_eq!(bus, vec![0.0, 0.0, 1.0, 0.0, 2.0, 0.0, 3.0, 0.0]);
    }

    /// Golden-frame check (study #18): a fixed synthetic
    /// frame through the full color chain + composite must
    /// hash to the recorded value. Any pixel-math change
    /// must update the golden deliberately (and say so in
    /// the changelog), never silently.
    #[test]
    fn golden_color_chain_frame() {
        // 64x48 gradient + color patches.
        let (w, h) = (64u32, 48u32);
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let r = (x * 255 / (w - 1)) as u8;
                let g = (y * 255 / (h - 1)) as u8;
                let b = ((x + y) * 255 / (w + h - 2)) as u8;
                data.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let frame = RgbaFrame {
            width: w,
            height: h,
            data,
            pts_secs: 0.0,
        };
        let mut grade = Effect::new(EffectKind::Grade);
        for (i, v) in [(0, 0.3), (1, 0.2), (2, -0.4), (3, 0.5), (6, 0.3), (8, 0.2)] {
            grade.set_param(i, v);
        }
        let mut curves = Effect::new(EffectKind::Curves);
        curves.curve.as_mut().unwrap().master = vec![(0.0, 0.05), (0.5, 0.55), (1.0, 0.95)];
        curves.curve.as_mut().unwrap().red = vec![(0.0, 0.0), (1.0, 0.9)];
        let mut wheels = Effect::new(EffectKind::ColorWheels);
        wheels.set_param(2, 0.05);
        wheels.set_param(4, 1.1);
        wheels.set_param(6, 1.05);
        let mut hsl = Effect::new(EffectKind::HslSecondary);
        hsl.set_param(0, 0.33);
        hsl.set_param(2, 0.05);
        hsl.set_param(3, 0.3);
        let mut vignette = Effect::new(EffectKind::Vignette);
        vignette.set_param(0, -0.6);
        let chain = vec![grade, curves, wheels, hsl, vignette];
        let effected = apply_effects(&frame, &chain).unwrap().into_owned();
        let composited = composite(w, h, &[Layer::new(&effected, 0.9)]);
        // FNV-1a 64 over RGBA bytes.
        let hash = |bytes: &[u8]| {
            let mut hash = 0xcbf29ce484222325u64;
            for byte in bytes {
                hash ^= *byte as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
            hash
        };
        assert_eq!(hash(&effected.data), GOLDEN_EFFECTED);
        assert_eq!(hash(&composited.data), GOLDEN_COMPOSITED);
    }

    const GOLDEN_EFFECTED: u64 = 9183404999012011435;
    const GOLDEN_COMPOSITED: u64 = 5446226088971573297;
}

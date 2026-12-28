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

use strandcut_core::{Effect, EffectKind};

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
pub fn apply_effects<'a>(frame: &'a RgbaFrame, effects: &[Effect]) -> Cow<'a, RgbaFrame> {
    if !effects.iter().any(Effect::is_active) {
        return Cow::Borrowed(frame);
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
        }
    }
    Cow::Owned(out)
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
    gain_at: impl Fn(usize) -> f64,
) {
    let channels = channels.max(1);
    for (i, sample) in src.iter().enumerate() {
        if let Some(slot) = dst.get_mut(offset + i) {
            let frame = (offset + i) / channels;
            *slot += sample * gain_at(frame) as f32;
        }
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
        assert!(matches!(apply_effects(&frame, &[]), Cow::Borrowed(_)));
        let neutral = [Effect::new(EffectKind::Saturation)];
        assert!(matches!(apply_effects(&frame, &neutral), Cow::Borrowed(_)));
        let mut disabled = Effect::new(EffectKind::Brightness);
        disabled.value = 0.5;
        disabled.enabled = false;
        assert!(matches!(
            apply_effects(&frame, &[disabled]),
            Cow::Borrowed(_)
        ));

        // Brightness up/down moves every channel.
        let bright = [Effect {
            value: 0.2,
            ..Effect::new(EffectKind::Brightness)
        }];
        let out = apply_effects(&frame, &bright);
        assert!(out.pixel(0, 0)[0] > 100 && out.pixel(0, 0)[2] > 200);
        // Contrast >1 pushes away from mid gray.
        let contrast = [Effect {
            value: 2.0,
            ..Effect::new(EffectKind::Contrast)
        }];
        let out = apply_effects(&frame, &contrast);
        assert!(out.pixel(0, 0)[0] < 100, "dark gets darker");
        assert!(out.pixel(0, 0)[2] > 200, "bright gets brighter");
        // Saturation 0 = gray (all channels equal).
        let gray = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        }];
        let out = apply_effects(&frame, &gray);
        let [r, g, b, a] = out.pixel(0, 0);
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert_eq!(a, 255);
        // Chain order matters: brightness then saturation-0 is
        // still gray; saturation-0 then brightness is gray+delta.
        let chain = [bright[0], gray[0]];
        let out = apply_effects(&frame, &chain);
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
        let out = apply_effects(&frame, &blur);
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
        let out = apply_effects(&frame, &bright);
        assert_eq!(out.pixel(0, 0), [151, 201, 251, 77]);
        // Brightness clamps at 255 / 0.
        let max = [Effect {
            value: 1.0,
            ..Effect::new(EffectKind::Brightness)
        }];
        assert_eq!(apply_effects(&frame, &max).pixel(0, 0), [255, 255, 255, 77]);
        let min = [Effect {
            value: -1.0,
            ..Effect::new(EffectKind::Brightness)
        }];
        assert_eq!(apply_effects(&frame, &min).pixel(0, 0), [0, 0, 0, 77]);
        // Contrast 0 collapses to mid gray 128.
        let flat = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Contrast)
        }];
        assert_eq!(
            apply_effects(&frame, &flat).pixel(0, 0),
            [128, 128, 128, 77]
        );
        // Saturation 0 gray = Rec.601 luma of (100,150,200).
        let gray = [Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        }];
        let luma = (0.299f32 * 100.0 + 0.587 * 150.0 + 0.114 * 200.0).round() as u8;
        assert_eq!(
            apply_effects(&frame, &gray).pixel(0, 0),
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
}

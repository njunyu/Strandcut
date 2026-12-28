//! Video scopes (FilmCraft study #12 / adaptation #8):
//! RGB+luma histogram and a luma waveform, both as count
//! grids computed from the composited Program frame.
//!
//! The counting-grid design (bin every sampled pixel, cap
//! the sample count by striding) follows the approach in
//! FilmCraft's `crates/scopes`; the implementation here is
//! original (see NOTICE). Rendering the grids to RGBA
//! images also lives here so it is unit-testable; the GUI
//! runs the computation on a background worker
//! (`strandcut-app::scopes_worker`) and only paints results.

use crate::decode::RgbaFrame;

/// Histogram bins per channel.
pub const HISTOGRAM_BINS: usize = 256;
/// Waveform grid columns (image x is folded into these).
pub const WAVEFORM_COLS: usize = 256;
/// Waveform grid rows (luma levels, row 0 = black).
pub const WAVEFORM_ROWS: usize = 256;
/// Sample cap: frames larger than this are strided so a
/// scope update stays a few milliseconds even at 4K.
pub const SCOPE_MAX_SAMPLES: usize = 262_144;

/// Count grids for one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeData {
    /// Per-channel histogram counts [R, G, B, luma].
    pub histogram: [[u32; HISTOGRAM_BINS]; 4],
    /// Waveform counts, row-major [row * WAVEFORM_COLS +
    /// col], row 0 = black (luma 0).
    pub waveform: Vec<u32>,
    /// Pixels actually sampled (after striding).
    pub sampled: u32,
    /// Source frame size the grids were computed from.
    pub frame_width: u32,
    pub frame_height: u32,
}

/// Compute histogram + waveform count grids from a frame.
/// Stride is chosen so at most [`SCOPE_MAX_SAMPLES`]
/// pixels are sampled (both axes share the stride).
pub fn compute_scopes(frame: &RgbaFrame) -> ScopeData {
    let mut data = ScopeData {
        histogram: [[0; HISTOGRAM_BINS]; 4],
        waveform: vec![0; WAVEFORM_COLS * WAVEFORM_ROWS],
        sampled: 0,
        frame_width: frame.width,
        frame_height: frame.height,
    };
    if frame.width == 0 || frame.height == 0 {
        return data;
    }
    let pixels = frame.width as usize * frame.height as usize;
    let stride = ((pixels as f64 / SCOPE_MAX_SAMPLES as f64).sqrt().ceil() as usize).max(1);
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let i = (y * w + x) * 4;
            let (r, g, b) = (
                frame.data[i] as usize,
                frame.data[i + 1] as usize,
                frame.data[i + 2] as usize,
            );
            // Rec.709 luma, rounded.
            let luma = ((2126 * r + 7152 * g + 722 * b + 5000) / 10000).min(255);
            data.histogram[0][r] += 1;
            data.histogram[1][g] += 1;
            data.histogram[2][b] += 1;
            data.histogram[3][luma] += 1;
            let col = x * WAVEFORM_COLS / w;
            data.waveform[luma * WAVEFORM_COLS + col] += 1;
            data.sampled += 1;
            x += stride;
        }
        y += stride;
    }
    data
}

/// Render the histogram as an RGBA image: R/G/B channels
/// additively blended over a dark background, log-scaled
/// heights (a linear scale hides everything but the peak
/// bin in real footage). Luma is drawn as a faint white
/// underlay.
pub fn render_histogram(data: &ScopeData, width: u32, height: u32) -> RgbaFrame {
    let mut frame = blank(width, height);
    if width == 0 || height == 0 || data.sampled == 0 {
        return frame;
    }
    let max_count = data
        .histogram
        .iter()
        .flat_map(|channel| channel.iter())
        .max()
        .copied()
        .unwrap_or(1)
        .max(1) as f32;
    let log_max = (1.0 + max_count).ln();
    let channel_colors = [
        [255u8, 70, 70],
        [70, 255, 70],
        [90, 120, 255],
        [200, 200, 200],
    ];
    // Luma first (underlay), then R, G, B additive.
    for channel in [3usize, 0, 1, 2] {
        let color = channel_colors[channel];
        let alpha = if channel == 3 { 0.35 } else { 0.75 };
        for x in 0..width {
            let bin = x as usize * HISTOGRAM_BINS / width as usize;
            let count = data.histogram[channel][bin] as f32;
            if count <= 0.0 {
                continue;
            }
            let frac = (1.0 + count).ln() / log_max;
            let bar = (frac * height as f32).round() as u32;
            for row in 0..bar.min(height) {
                let y = height - 1 - row;
                let i = ((y * width + x) * 4) as usize;
                for c in 0..3 {
                    let added = color[c] as f32 * alpha;
                    frame.data[i + c] = (frame.data[i + c] as f32 + added).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    frame
}

/// Render the waveform as an RGBA image: luma density per
/// image column, log-scaled green intensity on dark
/// background, white (255) at the top, black at the
/// bottom, with faint graticule lines at 0/25/50/75/100%.
pub fn render_waveform(data: &ScopeData, width: u32, height: u32) -> RgbaFrame {
    let mut frame = blank(width, height);
    if width == 0 || height == 0 || data.sampled == 0 {
        return frame;
    }
    let max_count = data.waveform.iter().max().copied().unwrap_or(1).max(1) as f32;
    let log_max = (1.0 + max_count).ln();
    for y in 0..height {
        // Image row -> luma level (top = 255).
        let luma = (height - 1 - y) as usize * WAVEFORM_ROWS / height as usize;
        for x in 0..width {
            let col = x as usize * WAVEFORM_COLS / width as usize;
            let count = data.waveform[luma * WAVEFORM_COLS + col] as f32;
            if count <= 0.0 {
                continue;
            }
            let intensity = ((1.0 + count).ln() / log_max * 255.0) as u8;
            let i = ((y * width + x) * 4) as usize;
            frame.data[i] = intensity / 4;
            frame.data[i + 1] = intensity;
            frame.data[i + 2] = intensity / 3;
        }
    }
    // Graticule at 0/25/50/75/100% luma.
    for percent in [0u32, 25, 50, 75, 100] {
        let y = height - 1 - (percent * (height - 1) / 100);
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            for c in 0..3 {
                frame.data[i + c] = frame.data[i + c].max(48);
            }
        }
    }
    frame
}

fn blank(width: u32, height: u32) -> RgbaFrame {
    let mut data = vec![0u8; width as usize * height as usize * 4];
    for px in data.as_chunks_mut::<4>().0 {
        px[0] = 16;
        px[1] = 16;
        px[2] = 16;
        px[3] = 255;
    }
    RgbaFrame {
        width,
        height,
        data,
        pts_secs: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, pixels: &[[u8; 4]]) -> RgbaFrame {
        RgbaFrame {
            width,
            height,
            data: pixels.concat(),
            pts_secs: 0.0,
        }
    }

    #[test]
    fn histogram_and_waveform_counts() {
        // 2x2: black, white, red, green.
        let f = frame(
            2,
            2,
            &[
                [0, 0, 0, 255],
                [255, 255, 255, 255],
                [255, 0, 0, 255],
                [0, 255, 0, 255],
            ],
        );
        let data = compute_scopes(&f);
        assert_eq!(data.sampled, 4);
        assert_eq!(data.histogram[0][255], 2); // white + red
        assert_eq!(data.histogram[0][0], 2);
        assert_eq!(data.histogram[3][0], 1); // black luma
        assert_eq!(data.histogram[3][255], 1); // white luma
                                               // Waveform: black pixel at col 0 row 0, white at
                                               // col 128 row 255.
        assert_eq!(data.waveform[0], 1);
        assert_eq!(data.waveform[255 * WAVEFORM_COLS + 128], 1);
        // Empty frame: zero grids, renders blank.
        let empty = compute_scopes(&frame(0, 0, &[]));
        assert_eq!(empty.sampled, 0);
        assert_eq!(
            render_histogram(&empty, 8, 8).pixel(0, 0),
            [16, 16, 16, 255]
        );
        assert_eq!(render_waveform(&empty, 8, 8).pixel(0, 0), [16, 16, 16, 255]);
    }

    #[test]
    fn striding_caps_samples() {
        let big = RgbaFrame {
            width: 1920,
            height: 1080,
            data: vec![128; 1920 * 1080 * 4],
            pts_secs: 0.0,
        };
        let data = compute_scopes(&big);
        assert!(
            data.sampled as usize <= SCOPE_MAX_SAMPLES,
            "{}",
            data.sampled
        );
        assert_eq!(data.histogram[3][128], data.sampled);
    }

    #[test]
    fn renders_are_nonblank_and_sized() {
        let mut pixels = Vec::new();
        for i in 0..64u8 {
            pixels.push([i * 4, 255 - i * 4, 128, 255]);
        }
        let data = compute_scopes(&frame(64, 1, &pixels));
        let hist = render_histogram(&data, 128, 64);
        assert_eq!((hist.width, hist.height), (128, 64));
        assert!(hist.data.iter().any(|v| *v > 100));
        let wave = render_waveform(&data, 128, 64);
        assert!(wave.data.chunks(4).any(|px| px[1] > 100));
        // Zero-size renders do not panic.
        assert!(render_histogram(&data, 0, 0).data.is_empty());
        assert!(render_waveform(&data, 0, 10).data.is_empty());
    }
}

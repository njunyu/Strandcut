//! AI upscaling pipeline: Real-ESRGAN general-x4v3
//! (SRVGGNetCompact, BSD-3-Clause weights) ONNX run
//! in-process through `ort` load-dynamic, same runtime
//! discovery as MODNet matting (see matte.rs). The model
//! is user-downloaded (catalog id
//! `realesr-general-x4v3`, ~5 MB), never bundled; the
//! ONNX conversion source is documented in catalog.rs.
//!
//! The network is natively 4x. A 2x request runs the 4x
//! model and bilinear-downsamples the result, which is
//! sharper than a plain bilinear 2x and avoids shipping
//! a second model. Alpha is never fed to the network:
//! RGB is upscaled by the model, alpha is bilinear-
//! resized alongside so transparent (matted) media
//! keeps its alpha.
//!
//! Large frames are tiled: 256 px cores with a 16 px
//! overlap, feather-blended in the overlap zone, so
//! inference memory stays bounded regardless of input
//! size. CPU inference is slow (measured in docs/ai.md);
//! video upscaling is a background job with progress +
//! cancel, and output resolution is capped explicitly
//! instead of silently shrinking the request.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::captions::ffmpeg_binary;
use crate::catalog::ai_model;
use crate::engines::{engine_threads, ensure_onnxruntime_from, find_onnxruntime};
use crate::matte::{
    check_cancel, drain_stderr, probe_media, resize_plane_bilinear, run_ffmpeg_stdin,
    run_ffmpeg_stdout, tail_text,
};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};

/// Catalog id of the upscaling model this pipeline runs.
pub const UPSCALE_MODEL_ID: &str = "realesr-general-x4v3";
/// Native network scale.
pub const UPSCALE_NATIVE_SCALE: u32 = 4;
/// Long-side cap for upscaled video output. 1080p at 2x
/// lands exactly on it; 4x of anything above 960 px is
/// refused explicitly (CPU time and file size explode).
pub const UPSCALE_MAX_VIDEO_LONG_SIDE: u32 = 3840;
/// Long-side cap for upscaled still images.
pub const UPSCALE_MAX_IMAGE_LONG_SIDE: u32 = 8192;
/// Tile core size (input px) and overlap for bounded
/// inference memory.
const TILE_CORE: u32 = 256;
const TILE_OVERLAP: u32 = 16;

/// Requested upscale factor. The network is 4x; 2x is
/// the 4x result downsampled (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpscaleScale {
    #[default]
    X2,
    X4,
}

impl UpscaleScale {
    pub fn factor(&self) -> u32 {
        match self {
            UpscaleScale::X2 => 2,
            UpscaleScale::X4 => 4,
        }
    }

    pub fn parse(text: &str) -> Option<UpscaleScale> {
        match text.trim().to_ascii_lowercase().as_str() {
            "2" | "2x" | "x2" => Some(UpscaleScale::X2),
            "4" | "4x" | "x4" => Some(UpscaleScale::X4),
            _ => None,
        }
    }
}

/// Tile plan for one frame: `(core_x, core_y, core_w,
/// core_h)` rectangles covering the frame exactly, each
/// at most `TILE_CORE` per side. The inference window
/// expands each core by `TILE_OVERLAP` (clamped to the
/// frame) and feather-blends the overlap. Pure and
/// unit-tested.
pub fn tile_cores(width: u32, height: u32) -> Vec<(u32, u32, u32, u32)> {
    let mut tiles = Vec::new();
    let mut y = 0;
    while y < height {
        let h = TILE_CORE.min(height - y);
        let mut x = 0;
        while x < width {
            let w = TILE_CORE.min(width - x);
            tiles.push((x, y, w, h));
            x += w;
        }
        y += h;
    }
    tiles
}

/// Feather weight for a pixel at offset `pos` inside an
/// expanded tile window of length `len` whose core spans
/// `[core_start, core_start + core_len)`: 1 inside the
/// core, ramping linearly to 0 at the window edge.
/// Pixels at the frame edge (window clamped, core starts
/// at 0) keep weight 1 so borders never darken.
fn feather(pos: u32, core_start: u32, core_len: u32, len: u32) -> f32 {
    if pos < core_start {
        // Left/top overlap: ramp over the overlap width.
        (pos + 1) as f32 / (core_start + 1) as f32
    } else if pos >= core_start + core_len {
        let past = pos - (core_start + core_len);
        let overlap = len - (core_start + core_len);
        1.0 - (past + 1) as f32 / (overlap + 1) as f32
    } else {
        1.0
    }
}

/// PSNR in dB between two equal-length RGB(A) byte
/// buffers (alpha ignored when `channels == 4`).
/// Returns `f64::INFINITY` for identical buffers. Used
/// by the end-to-end verification to compare the model
/// output against naive bilinear upscaling.
pub fn psnr_db(a: &[u8], b: &[u8], channels: usize) -> f64 {
    let pixels = (a.len().min(b.len())) / channels.max(1);
    if pixels == 0 {
        return f64::INFINITY;
    }
    let mut squared = 0.0f64;
    for i in 0..pixels {
        for channel in 0..3.min(channels) {
            let diff = a[i * channels + channel] as f64 - b[i * channels + channel] as f64;
            squared += diff * diff;
        }
    }
    let mse = squared / (pixels * 3.min(channels)) as f64;
    if mse <= 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }
}

/// Loaded Real-ESRGAN session (ort load-dynamic, shared
/// runtime init with the matte pipeline).
pub struct UpscaleEngine {
    session: ort::session::Session,
}

impl UpscaleEngine {
    /// Load the model from the models directory. Errors
    /// explicitly when the model is not downloaded or no
    /// ONNX Runtime library is found.
    pub fn load(models_dir: &Path) -> Result<Self, String> {
        Self::load_with_runtime(models_dir, find_onnxruntime())
    }

    /// [`UpscaleEngine::load`] with an injected runtime
    /// discovery result (`None` = no library found), so
    /// the missing/corrupt-model and missing-runtime
    /// errors are hermetically testable.
    pub(crate) fn load_with_runtime(
        models_dir: &Path,
        runtime: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        let model = ai_model(UPSCALE_MODEL_ID).expect("catalog contains upscale model");
        match ai_model_status(models_dir, model) {
            ModelStatus::Ready => {}
            ModelStatus::Missing => {
                return Err(format!(
                    "Real-ESRGAN upscale model is not downloaded yet ({}); \
                     download it first",
                    model.size_label()
                ))
            }
            ModelStatus::Corrupt { .. } => {
                return Err("Real-ESRGAN model file is corrupt (size mismatch); \
                     delete and re-download"
                    .to_string())
            }
        }
        let env = ensure_onnxruntime_from(runtime)?;
        let model_path = ai_model_file_path(models_dir, model, "realesr-general-x4v3.onnx");
        let mut builder = ort::session::Session::builder(&env)
            .map_err(|e| e.to_string())
            .and_then(|builder| {
                builder
                    .with_intra_threads(engine_threads())
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| {
                format!(
                    "cannot load Real-ESRGAN model {}: {e}",
                    model_path.display()
                )
            })?;
        let session = builder.commit_from_file(&model_path).map_err(|e| {
            format!(
                "cannot load Real-ESRGAN model {}: {e}",
                model_path.display()
            )
        })?;
        Ok(UpscaleEngine { session })
    }

    /// Run the 4x network on one RGB tile window
    /// (`width * height` RGBA bytes, alpha ignored).
    /// Returns 3 f32 planes at 4x in [0, 1] (unclamped
    /// network output; clamping happens at blend time).
    fn run_tile(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<Vec<f32>, String> {
        let pixels = width as usize * height as usize;
        let mut input = Vec::with_capacity(3 * pixels);
        for channel in 0..3 {
            input.extend((0..pixels).map(|i| rgba[i * 4 + channel] as f32 / 255.0));
        }
        let tensor =
            ort::value::Tensor::from_array(([1usize, 3, height as usize, width as usize], input))
                .map_err(|e| format!("Real-ESRGAN input tensor failed: {e}"))?;
        let outputs = self
            .session
            .run(ort::inputs![tensor])
            .map_err(|e| format!("Real-ESRGAN inference failed: {e}"))?;
        let (_shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("Real-ESRGAN output unreadable: {e}"))?;
        let expected = 3 * pixels * 16;
        if data.len() != expected {
            return Err(format!(
                "Real-ESRGAN output has {} values, expected {expected} \
                 for {width}x{height} at 4x",
                data.len()
            ));
        }
        Ok(data.to_vec())
    }

    /// Upscale one RGBA frame by `scale` (2 or 4).
    /// Returns `(rgba, out_width, out_height)`. Tiled
    /// with feather blending; alpha bilinear-resized.
    pub fn upscale_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        scale: UpscaleScale,
        cancel: &AtomicBool,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        upscale_rgba_with(rgba, width, height, scale, cancel, &mut |tile, w, h| {
            self.run_tile(tile, w, h)
        })
    }
}

/// [`UpscaleEngine::upscale_rgba`] with the per-tile
/// network run injected: `run_tile` receives a tile
/// window's RGBA bytes and dimensions and returns 3 f32
/// planes at 4x. Tiling, feather blending, alpha
/// handling and the 2x downsample are real and
/// hermetically testable; only the `ort` session call
/// itself needs the model.
pub(crate) fn upscale_rgba_with(
    rgba: &[u8],
    width: u32,
    height: u32,
    scale: UpscaleScale,
    cancel: &AtomicBool,
    run_tile: &mut impl FnMut(&[u8], u32, u32) -> Result<Vec<f32>, String>,
) -> Result<(Vec<u8>, u32, u32), String> {
    if width == 0 || height == 0 {
        return Err("upscale frame has zero dimensions".to_string());
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return Err(format!(
            "upscale frame buffer too small: {} bytes for {width}x{height} RGBA",
            rgba.len()
        ));
    }
    let native = UPSCALE_NATIVE_SCALE;
    let (full_w, full_h) = (width * native, height * native);
    // Accumulate 4x RGB planes + weights, feathered.
    let plane = full_w as usize * full_h as usize;
    let mut accum = vec![0.0f32; 3 * plane];
    let mut weights = vec![0.0f32; plane];
    for (core_x, core_y, core_w, core_h) in tile_cores(width, height) {
        check_cancel(cancel, "upscale")?;
        let win_x = core_x.saturating_sub(TILE_OVERLAP);
        let win_y = core_y.saturating_sub(TILE_OVERLAP);
        let win_end_x = (core_x + core_w + TILE_OVERLAP).min(width);
        let win_end_y = (core_y + core_h + TILE_OVERLAP).min(height);
        let (win_w, win_h) = (win_end_x - win_x, win_end_y - win_y);
        // Extract the window as its own RGBA buffer.
        let mut window = Vec::with_capacity(win_w as usize * win_h as usize * 4);
        for row in win_y..win_end_y {
            let start = (row as usize * width as usize + win_x as usize) * 4;
            window.extend_from_slice(&rgba[start..start + win_w as usize * 4]);
        }
        let tile_out = run_tile(&window, win_w, win_h)?;
        let tile_plane = (win_w * native) as usize * (win_h * native) as usize;
        for out_y in 0..win_h * native {
            let in_y = out_y / native;
            let wy = feather(in_y, core_y - win_y, core_h, win_h);
            let dst_y = (win_y * native + out_y) as usize;
            for out_x in 0..win_w * native {
                let in_x = out_x / native;
                let weight = wy * feather(in_x, core_x - win_x, core_w, win_w);
                if weight <= 0.0 {
                    continue;
                }
                let dst = dst_y * full_w as usize + (win_x * native + out_x) as usize;
                let src = out_y as usize * (win_w * native) as usize + out_x as usize;
                weights[dst] += weight;
                for channel in 0..3 {
                    accum[channel * plane + dst] += tile_out[channel * tile_plane + src] * weight;
                }
            }
        }
    }
    // Normalize + clamp into RGBA bytes at 4x, with
    // bilinear alpha.
    let alpha_plane: Vec<f32> = (0..width as usize * height as usize)
        .map(|i| rgba[i * 4 + 3] as f32)
        .collect();
    let alpha_full = resize_plane_bilinear(&alpha_plane, width, height, full_w, full_h);
    let mut full = vec![0u8; plane * 4];
    for i in 0..plane {
        let weight = weights[i].max(f32::EPSILON);
        for channel in 0..3 {
            let value = accum[channel * plane + i] / weight;
            full[i * 4 + channel] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        full[i * 4 + 3] = alpha_full[i].clamp(0.0, 255.0).round() as u8;
    }
    if scale == UpscaleScale::X4 {
        return Ok((full, full_w, full_h));
    }
    // 2x: bilinear-downsample the 4x result per plane.
    let (out_w, out_h) = (width * 2, height * 2);
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    for channel in 0..4 {
        let plane_in: Vec<f32> = (0..plane).map(|i| full[i * 4 + channel] as f32).collect();
        let plane_out = resize_plane_bilinear(&plane_in, full_w, full_h, out_w, out_h);
        for (i, value) in plane_out.iter().enumerate() {
            out[i * 4 + channel] = value.clamp(0.0, 255.0).round() as u8;
        }
    }
    Ok((out, out_w, out_h))
}

fn check_output_cap(width: u32, height: u32, scale: UpscaleScale, cap: u32) -> Result<(), String> {
    let out_long = width.max(height) * scale.factor();
    if out_long > cap {
        return Err(format!(
            "upscale output would be {}x{} (long side {out_long}px), above the \
             {cap}px cap; use a smaller scale or a lower-resolution clip",
            width * scale.factor(),
            height * scale.factor()
        ));
    }
    Ok(())
}

/// Upscale one image file to a PNG at 2x/4x. Decoded by
/// ffmpeg at native size (autorotate applied); output
/// long side capped at [`UPSCALE_MAX_IMAGE_LONG_SIDE`]
/// with an explicit error above it. Returns output
/// `(width, height)`; `progress` receives stage strings.
#[allow(clippy::too_many_arguments)]
pub fn upscale_image_file(
    models_dir: &Path,
    input: &Path,
    output_png: &Path,
    scale: UpscaleScale,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<(u32, u32), String> {
    upscale_image_file_with(input, output_png, scale, cancel, progress, &mut || {
        let mut engine = UpscaleEngine::load(models_dir)?;
        Ok(Box::new(
            move |rgba: &[u8],
                  width: u32,
                  height: u32,
                  scale: UpscaleScale,
                  cancel: &AtomicBool| {
                engine.upscale_rgba(rgba, width, height, scale, cancel)
            },
        ) as UpscaleFn)
    })
}

/// Frame upscaling as loaded by [`UpscaleEngine`] in
/// production and faked in tests.
pub(crate) type UpscaleFn = Box<
    dyn for<'a, 'b> FnMut(
        &'a [u8],
        u32,
        u32,
        UpscaleScale,
        &'b AtomicBool,
    ) -> Result<(Vec<u8>, u32, u32), String>,
>;

/// [`upscale_image_file`] with engine loading injected
/// (called at the upscaling stage, after decode,
/// preserving the public error ordering).
#[allow(clippy::too_many_arguments)]
pub(crate) fn upscale_image_file_with(
    input: &Path,
    output_png: &Path,
    scale: UpscaleScale,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
    load_upscaler: &mut impl FnMut() -> Result<UpscaleFn, String>,
) -> Result<(u32, u32), String> {
    check_cancel(cancel, "upscale")?;
    let probe = probe_media(input)?;
    check_output_cap(
        probe.width,
        probe.height,
        scale,
        UPSCALE_MAX_IMAGE_LONG_SIDE,
    )?;
    progress("decoding".to_string());
    let mut decode = Command::new(ffmpeg_binary());
    decode.args(["-v", "error", "-i"]).arg(input).args([
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    let mut rgba = run_ffmpeg_stdout(decode, cancel, "ffmpeg image decode")?;
    let expected = probe.width as usize * probe.height as usize * 4;
    if rgba.len() < expected {
        return Err(format!(
            "ffmpeg decoded {} bytes, expected {expected} for {}x{} RGBA",
            rgba.len(),
            probe.width,
            probe.height
        ));
    }
    rgba.truncate(expected);
    check_cancel(cancel, "upscale")?;
    progress("upscaling".to_string());
    let mut upscaler = load_upscaler()?;
    let (out, out_w, out_h) = upscaler(&rgba, probe.width, probe.height, scale, cancel)?;
    check_cancel(cancel, "upscale")?;
    if let Some(parent) = output_png.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    progress("encoding".to_string());
    let mut encode = Command::new(ffmpeg_binary());
    encode
        .args([
            "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s",
        ])
        .arg(format!("{out_w}x{out_h}"))
        .args(["-r", "1", "-i", "pipe:0", "-frames:v", "1"])
        .arg(output_png);
    if let Err(message) = run_ffmpeg_stdin(encode, &out, cancel, "ffmpeg PNG encode") {
        let _ = std::fs::remove_file(output_png);
        return Err(message);
    }
    progress("done".to_string());
    Ok((out_w, out_h))
}

/// Result of [`upscale_video_segment`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpscaleVideoInfo {
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    /// Mean inference+blend time per frame (excludes
    /// ffmpeg decode/encode).
    pub seconds_per_frame: f64,
}

/// Upscale a video segment to an MP4 (libx264 CRF18
/// yuv420p + AAC audio when the source has audio).
///
/// Frames decode at native size (evened), upscale one
/// by one, and pipe into the encoder; memory stays
/// bounded (two input frames + one output frame).
/// Output long side is capped at
/// [`UPSCALE_MAX_VIDEO_LONG_SIDE`] with an explicit
/// error. `progress` receives percent strings; cancel
/// kills both ffmpeg processes and deletes the partial
/// output. Alpha is flattened (yuv420p) — upscale a
/// matted clip only if a black background is intended;
/// the GUI says so.
#[allow(clippy::too_many_arguments)]
pub fn upscale_video_segment(
    models_dir: &Path,
    input: &Path,
    output_mp4: &Path,
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    scale: UpscaleScale,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<UpscaleVideoInfo, String> {
    upscale_video_segment_with(
        input,
        output_mp4,
        start_secs,
        duration_secs,
        fps,
        scale,
        cancel,
        progress,
        &mut || {
            let mut engine = UpscaleEngine::load(models_dir)?;
            Ok(Box::new(
                move |rgba: &[u8],
                      width: u32,
                      height: u32,
                      scale: UpscaleScale,
                      cancel: &AtomicBool| {
                    engine.upscale_rgba(rgba, width, height, scale, cancel)
                },
            ) as UpscaleFn)
        },
    )
}

/// [`upscale_video_segment`] with engine loading
/// injected (called after probe/cap check, before
/// decoding, as in the public path).
#[allow(clippy::too_many_arguments)]
pub(crate) fn upscale_video_segment_with(
    input: &Path,
    output_mp4: &Path,
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    scale: UpscaleScale,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
    load_upscaler: &mut impl FnMut() -> Result<UpscaleFn, String>,
) -> Result<UpscaleVideoInfo, String> {
    if !start_secs.is_finite() || start_secs < 0.0 {
        return Err(format!(
            "upscale segment start must be >= 0, got {start_secs}"
        ));
    }
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(format!(
            "upscale segment duration must be > 0, got {duration_secs}"
        ));
    }
    if !fps.is_finite() || fps <= 0.0 || fps > 120.0 {
        return Err(format!(
            "upscale segment fps must be in (0, 120], got {fps}"
        ));
    }
    check_cancel(cancel, "upscale")?;
    let probe = probe_media(input)?;
    // Even input dims for yuv420p; scale factor is even
    // so the output stays even.
    let width = (probe.width & !1).max(2);
    let height = (probe.height & !1).max(2);
    check_output_cap(width, height, scale, UPSCALE_MAX_VIDEO_LONG_SIDE)?;
    let mut upscaler = load_upscaler()?;
    if let Some(parent) = output_mp4.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let (out_w, out_h) = (width * scale.factor(), height * scale.factor());
    let frame_bytes = width as usize * height as usize * 4;
    let estimated_frames = ((duration_secs * fps).round() as u64).max(1);

    let mut decode = Command::new(ffmpeg_binary());
    decode
        .args(["-v", "error", "-ss"])
        .arg(format!("{start_secs:.3}"))
        .arg("-i")
        .arg(input)
        .args(["-t"])
        .arg(format!("{duration_secs:.3}"))
        .args([
            "-vf",
            &format!("fps={fps:.3},scale={width}:{height}"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut decoder = decode
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg decode (is ffmpeg installed?): {e}"))?;
    let (decode_tail, decode_drain) = drain_stderr(&mut decoder);
    let mut decoder_stdout = decoder.stdout.take().expect("stdout piped");
    let (frame_sender, frame_receiver) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
    let frame_reader = std::thread::spawn(move || loop {
        let mut frame = vec![0u8; frame_bytes];
        let mut filled = 0;
        while filled < frame_bytes {
            match decoder_stdout.read(&mut frame[filled..]) {
                Ok(0) => return,
                Ok(n) => filled += n,
                Err(_) => return,
            }
        }
        if frame_sender.send(frame).is_err() {
            return;
        }
    });

    let mut encode = Command::new(ffmpeg_binary());
    encode
        .args([
            "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s",
        ])
        .arg(format!("{out_w}x{out_h}"))
        .args(["-r"])
        .arg(format!("{fps:.3}"))
        .args(["-i", "pipe:0"]);
    if probe.has_audio {
        encode
            .args(["-ss"])
            .arg(format!("{start_secs:.3}"))
            .args(["-t"])
            .arg(format!("{duration_secs:.3}"))
            .arg("-i")
            .arg(input);
    }
    encode.args(["-map", "0:v:0"]);
    if probe.has_audio {
        encode.args(["-map", "1:a:0"]);
    }
    encode.args([
        "-c:v", "libx264", "-preset", "medium", "-crf", "18", "-pix_fmt", "yuv420p",
    ]);
    if probe.has_audio {
        encode.args(["-c:a", "aac", "-b:a", "160k"]);
    }
    encode
        .args(["-t"])
        .arg(format!("{duration_secs:.3}"))
        .arg(output_mp4)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut encoder = match encode.spawn() {
        Ok(encoder) => encoder,
        Err(e) => {
            let _ = decoder.kill();
            let _ = decoder.wait();
            drop(frame_receiver);
            let _ = frame_reader.join();
            let _ = decode_drain.join();
            return Err(format!(
                "cannot start ffmpeg encode (is ffmpeg installed?): {e}"
            ));
        }
    };
    let (encode_tail, encode_drain) = drain_stderr(&mut encoder);
    let mut encoder_stdin = encoder.stdin.take().expect("stdin piped");

    let mut frames: u64 = 0;
    let mut upscale_seconds = 0.0f64;
    let mut last_percent = -1i64;
    let mut failure: Option<String> = None;
    'frames: loop {
        if cancel.load(Ordering::Relaxed) {
            failure = Some("upscale cancelled".to_string());
            break;
        }
        match encoder.try_wait() {
            Ok(Some(status)) if !status.success() => {
                failure = Some(format!(
                    "ffmpeg encode failed ({status}): {}",
                    tail_text(&encode_tail)
                ));
                break;
            }
            _ => {}
        }
        let frame = match frame_receiver.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(frame) => frame,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue 'frames,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break 'frames,
        };
        let started = std::time::Instant::now();
        let (out, _, _) = match upscaler(&frame, width, height, scale, cancel) {
            Ok(result) => result,
            Err(message) => {
                failure = Some(message);
                break;
            }
        };
        upscale_seconds += started.elapsed().as_secs_f64();
        if let Err(e) = encoder_stdin.write_all(&out) {
            failure = Some(format!(
                "ffmpeg encode pipe broke: {e} ({})",
                tail_text(&encode_tail)
            ));
            break;
        }
        frames += 1;
        let percent = ((frames * 100) / estimated_frames).min(99) as i64;
        if percent != last_percent {
            last_percent = percent;
            progress(format!("{percent}%"));
        }
    }

    if let Some(message) = failure {
        let _ = decoder.kill();
        let _ = encoder.kill();
        drop(encoder_stdin);
        // Unblock a frame reader stuck sending into the
        // bounded channel (decoder outran the failure).
        drop(frame_receiver);
        let _ = decoder.wait();
        let _ = encoder.wait();
        let _ = frame_reader.join();
        let _ = decode_drain.join();
        let _ = encode_drain.join();
        let _ = std::fs::remove_file(output_mp4);
        return Err(message);
    }

    drop(encoder_stdin);
    let decode_status = decoder.wait();
    let encode_status = loop {
        match encoder.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = encoder.kill();
                    let _ = encoder.wait();
                    let _ = frame_reader.join();
                    let _ = decode_drain.join();
                    let _ = encode_drain.join();
                    let _ = std::fs::remove_file(output_mp4);
                    return Err("upscale cancelled".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => break Err(e),
        }
    };
    let _ = frame_reader.join();
    let _ = decode_drain.join();
    let _ = encode_drain.join();
    match (decode_status, encode_status) {
        (Ok(decode), Ok(encode)) if decode.success() && encode.success() => {}
        (Ok(decode), _) if !decode.success() => {
            let _ = std::fs::remove_file(output_mp4);
            return Err(format!(
                "ffmpeg decode failed ({decode}): {}",
                tail_text(&decode_tail)
            ));
        }
        (_, Ok(encode)) => {
            let _ = std::fs::remove_file(output_mp4);
            return Err(format!(
                "ffmpeg encode failed ({encode}): {}",
                tail_text(&encode_tail)
            ));
        }
        (Err(e), _) | (_, Err(e)) => {
            let _ = std::fs::remove_file(output_mp4);
            return Err(format!("upscale failed: {e}"));
        }
    }
    if frames == 0 {
        let _ = std::fs::remove_file(output_mp4);
        return Err(format!(
            "no frames decoded from {} at {start_secs:.3}s for {duration_secs:.3}s \
             (segment outside the media?)",
            input.display()
        ));
    }
    progress("100%".to_string());
    Ok(UpscaleVideoInfo {
        width: out_w,
        height: out_h,
        frames,
        seconds_per_frame: upscale_seconds / frames as f64,
    })
}

#[cfg(test)]
mod tests;

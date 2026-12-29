//! Background-removal (portrait matting) pipeline: MODNet
//! quantized ONNX run in-process through `ort` in
//! load-dynamic mode against a user-placed ONNX Runtime
//! library (see [`crate::engines::find_onnxruntime`]; the
//! sherpa-onnx archive's `lib/libonnxruntime.so` doubles
//! as that library). The model is user-downloaded
//! (catalog id `modnet`, ~7 MB), never bundled.
//!
//! `ort` is pinned to `=2.0.0-rc.10` with only `std` +
//! `load-dynamic` features: no bundled/downloaded runtime
//! binaries, no ndarray (tensors are built from
//! `(shape, Vec<f32>)`). Inference is CPU-only; measured
//! on a 4-core machine at ~0.19 s/frame for Fast (256) and
//! ~0.6 s/frame for Quality (512), so video matting is a
//! background job with progress + cancel, not realtime.
//!
//! Image/video IO goes through ffmpeg/ffprobe subprocesses
//! (same discovery as captions: `STRANDCUT_FFMPEG` /
//! `STRANDCUT_FFPROBE` env, else PATH). Frames are capped
//! at 1280 px on the long side before matting — MODNet
//! alpha detail does not benefit from more, and the cap
//! bounds memory and encode time.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::captions::ffmpeg_binary;
use crate::catalog::ai_model;
use crate::engines::{engine_threads, ensure_onnxruntime_from, find_onnxruntime};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};

/// Catalog id of the matting model this pipeline runs.
pub const MATTE_MODEL_ID: &str = "modnet";
/// Long-side cap for decoded frames before matting.
pub const MATTE_MAX_LONG_SIDE: u32 = 1280;
/// Long-side cap for the MODNet input tensor itself, so
/// extreme panoramas cannot blow up inference time; the
/// short side then lands below the quality target.
const MATTE_MAX_INPUT_LONG_SIDE: u32 = 1024;

/// Inference resolution tier. Higher = finer hair/edge
/// alpha, slower per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatteQuality {
    /// Short side 256 (~0.19 s/frame measured).
    Fast,
    /// Short side 384.
    #[default]
    Balanced,
    /// Short side 512 (~0.6 s/frame measured).
    Quality,
}

impl MatteQuality {
    pub fn short_side(&self) -> u32 {
        match self {
            MatteQuality::Fast => 256,
            MatteQuality::Balanced => 384,
            MatteQuality::Quality => 512,
        }
    }

    pub fn parse(text: &str) -> Option<MatteQuality> {
        match text.trim().to_ascii_lowercase().as_str() {
            "fast" => Some(MatteQuality::Fast),
            "balanced" => Some(MatteQuality::Balanced),
            "quality" => Some(MatteQuality::Quality),
            _ => None,
        }
    }
}

/// Bilinear resize of a single f32 plane, half-pixel
/// (align-corners-off) convention matching typical
/// image-resize behavior. Pure and unit-tested; used for
/// both the MODNet input planes and the alpha upsample.
pub fn resize_plane_bilinear(
    src: &[f32],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<f32> {
    let (sw, sh, dw, dh) = (
        src_w as usize,
        src_h as usize,
        dst_w as usize,
        dst_h as usize,
    );
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh {
        return vec![0.0; dw * dh];
    }
    if sw == dw && sh == dh {
        return src[..sw * sh].to_vec();
    }
    let x_ratio = sw as f32 / dw as f32;
    let y_ratio = sh as f32 / dh as f32;
    let mut dst = vec![0.0f32; dw * dh];
    for dy in 0..dh {
        let src_y = ((dy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = src_y.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = src_y - y0 as f32;
        for dx in 0..dw {
            let src_x = ((dx as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = src_x.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = src_x - x0 as f32;
            let top = src[y0 * sw + x0] * (1.0 - fx) + src[y0 * sw + x1] * fx;
            let bottom = src[y1 * sw + x0] * (1.0 - fx) + src[y1 * sw + x1] * fx;
            dst[dy * dw + dx] = top * (1.0 - fy) + bottom * fy;
        }
    }
    dst
}

/// Write `alpha` (one byte per pixel) into the alpha
/// channel of an RGBA buffer in place. Extra bytes on
/// either side are ignored.
pub fn apply_alpha(rgba: &mut [u8], alpha: &[u8]) {
    for (pixel, a) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(alpha.iter()) {
        pixel[3] = *a;
    }
}

/// MODNet input dimensions for a frame: short side scaled
/// to the quality target, both sides rounded to a multiple
/// of 32 (MODNet downsamples 32x; non-multiples misalign
/// its skip connections), long side capped.
fn matte_input_dims(width: u32, height: u32, quality: MatteQuality) -> (u32, u32) {
    let short = width.min(height).max(1) as f64;
    let mut scale = quality.short_side() as f64 / short;
    let long = width.max(height) as f64 * scale;
    if long > MATTE_MAX_INPUT_LONG_SIDE as f64 {
        scale *= MATTE_MAX_INPUT_LONG_SIDE as f64 / long;
    }
    let round32 = |value: f64| ((value / 32.0).round() as u32).max(1) * 32;
    (
        round32(width as f64 * scale),
        round32(height as f64 * scale),
    )
}

/// Loaded MODNet session. `ort`'s dynamic runtime is
/// initialized once per process on first load (the first
/// library found wins; a failed initialization is sticky
/// and reported on every later load — restart after
/// fixing the library placement).
pub struct MatteEngine {
    session: ort::session::Session,
}

impl MatteEngine {
    /// Load the MODNet model from the models directory.
    /// Errors explicitly when the model is not downloaded
    /// or no ONNX Runtime library is found.
    pub fn load(models_dir: &Path) -> Result<Self, String> {
        Self::load_with_runtime(models_dir, find_onnxruntime())
    }

    /// [`MatteEngine::load`] with an injected runtime
    /// discovery result (`None` = no library found), so
    /// the missing/corrupt-model and missing-runtime
    /// errors are hermetically testable.
    pub(crate) fn load_with_runtime(
        models_dir: &Path,
        runtime: Option<PathBuf>,
    ) -> Result<Self, String> {
        let model = ai_model(MATTE_MODEL_ID).expect("catalog contains matte model");
        match ai_model_status(models_dir, model) {
            ModelStatus::Ready => {}
            ModelStatus::Missing => {
                return Err(format!(
                    "MODNet background-removal model is not downloaded yet ({}); \
                     download it first",
                    model.size_label()
                ))
            }
            ModelStatus::Corrupt { .. } => {
                return Err(
                    "MODNet model file is corrupt (size mismatch); delete and re-download"
                        .to_string(),
                )
            }
        }
        let env = ensure_onnxruntime_from(runtime)?;
        let model_path = ai_model_file_path(models_dir, model, "modnet_quantized.onnx");
        let mut builder = ort::session::Session::builder(&env)
            .map_err(|e| e.to_string())
            .and_then(|builder| {
                builder
                    .with_intra_threads(engine_threads())
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| format!("cannot load MODNet model {}: {e}", model_path.display()))?;
        let session = builder
            .commit_from_file(&model_path)
            .map_err(|e| format!("cannot load MODNet model {}: {e}", model_path.display()))?;
        Ok(MatteEngine { session })
    }

    /// Foreground alpha (0..=255 per pixel, row-major,
    /// `width * height` bytes) for one RGBA frame. The
    /// frame's own alpha channel is ignored.
    pub fn matte_alpha(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        quality: MatteQuality,
    ) -> Result<Vec<u8>, String> {
        let session = &mut self.session;
        matte_alpha_with(
            rgba,
            width,
            height,
            quality,
            &mut |input, input_w, input_h| {
                let tensor = ort::value::Tensor::from_array((
                    [1usize, 3, input_h as usize, input_w as usize],
                    input.to_vec(),
                ))
                .map_err(|e| format!("MODNet input tensor failed: {e}"))?;
                let outputs = session
                    .run(ort::inputs![tensor])
                    .map_err(|e| format!("MODNet inference failed: {e}"))?;
                let (_shape, data) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| format!("MODNet output unreadable: {e}"))?;
                Ok(data.to_vec())
            },
        )
    }
}

/// [`MatteEngine::matte_alpha`] with the network run
/// injected: `run` receives the normalized NCHW input
/// plane data and its dimensions and returns the raw
/// alpha plane at input resolution. Everything around
/// the inference (validation, normalization, resizing,
/// clamping) is real and hermetically testable; only
/// the `ort` session call itself needs the model.
pub(crate) fn matte_alpha_with(
    rgba: &[u8],
    width: u32,
    height: u32,
    quality: MatteQuality,
    run: &mut impl FnMut(&[f32], u32, u32) -> Result<Vec<f32>, String>,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("matte frame has zero dimensions".to_string());
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return Err(format!(
            "matte frame buffer too small: {} bytes for {width}x{height} RGBA",
            rgba.len()
        ));
    }
    let (input_w, input_h) = matte_input_dims(width, height, quality);
    // NCHW f32, MODNet normalization (pixel-127.5)/127.5.
    let mut input = Vec::with_capacity(3 * input_w as usize * input_h as usize);
    for channel in 0..3 {
        let plane: Vec<f32> = (0..width as usize * height as usize)
            .map(|i| (rgba[i * 4 + channel] as f32 - 127.5) / 127.5)
            .collect();
        input.extend(resize_plane_bilinear(
            &plane, width, height, input_w, input_h,
        ));
    }
    let data = run(&input, input_w, input_h)?;
    let expected_out = input_w as usize * input_h as usize;
    if data.len() != expected_out {
        return Err(format!(
            "MODNet output has {} values, expected {expected_out} for {input_w}x{input_h}",
            data.len()
        ));
    }
    let alpha = resize_plane_bilinear(&data, input_w, input_h, width, height);
    Ok(alpha
        .iter()
        .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect())
}

/// ffprobe binary: `STRANDCUT_FFPROBE` override, else PATH
/// (mirrors the `STRANDCUT_FFMPEG` convention).
pub fn ffprobe_binary() -> PathBuf {
    ffprobe_binary_from(strandcut_core::diag::env_var_os("STRANDCUT_FFPROBE"))
}

/// [`ffprobe_binary`] over an injected env value.
pub(crate) fn ffprobe_binary_from(env_value: Option<std::ffi::OsString>) -> PathBuf {
    env_value
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffprobe"))
}

pub(crate) struct Probe {
    /// Display dimensions (rotation applied, as ffmpeg's
    /// autorotate will decode them).
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) has_audio: bool,
}

pub(crate) fn probe_media(input: &Path) -> Result<Probe, String> {
    probe_media_with(input, &ffprobe_binary())
}

/// [`probe_media`] with an injected ffprobe binary
/// (hermetic in tests: rotation parsing, failure modes).
pub(crate) fn probe_media_with(input: &Path, ffprobe: &Path) -> Result<Probe, String> {
    let output = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-read_intervals",
            "%+#1",
            "-show_frames",
            "-show_entries",
            "stream=width,height:stream_tags=rotate",
            "-show_entries",
            "frame_side_data=rotation",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start ffprobe (is ffmpeg installed?): {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffprobe cannot read {}: {}",
            input.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut width = None;
    let mut height = None;
    let mut rotation: i64 = 0;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "width" if width.is_none() => width = value.trim().parse().ok(),
                "height" if height.is_none() => height = value.trim().parse().ok(),
                // Frame side-data rotation (EXIF/display
                // matrix) wins over the legacy rotate tag.
                "rotation" => rotation = value.trim().parse().unwrap_or(0),
                "TAG:rotate" if rotation == 0 => rotation = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    let (mut width, mut height) = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => return Err(format!("no video stream found in {}", input.display())),
    };
    if rotation.unsigned_abs() % 180 == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let audio = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=index",
            "-of",
            "csv=p=0",
        ])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot start ffprobe (is ffmpeg installed?): {e}"))?;
    let has_audio =
        audio.status.success() && !String::from_utf8_lossy(&audio.stdout).trim().is_empty();
    Ok(Probe {
        width,
        height,
        has_audio,
    })
}

/// Scale dimensions down to the long-side cap, preserving
/// aspect. `even` rounds down to even (yuva420p chroma).
pub(crate) fn capped_dims(width: u32, height: u32, cap: u32, even: bool) -> (u32, u32) {
    let long = width.max(height).max(1) as f64;
    let scale = (cap as f64 / long).min(1.0);
    let mut w = ((width as f64 * scale).round() as u32).max(1);
    let mut h = ((height as f64 * scale).round() as u32).max(1);
    if even {
        w = (w & !1).max(2);
        h = (h & !1).max(2);
    }
    (w, h)
}

pub(crate) fn check_cancel(cancel: &AtomicBool, what: &str) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err(format!("{what} cancelled"))
    } else {
        Ok(())
    }
}

/// Drain a child's stderr into a shared tail buffer.
pub(crate) fn drain_stderr(
    child: &mut Child,
) -> (Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let tail = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&tail);
    let stderr = child.stderr.take().expect("stderr piped");
    let handle = std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let mut tail = sink.lock().unwrap();
                    tail.push(line.trim_end().to_string());
                    if tail.len() > 8 {
                        tail.remove(0);
                    }
                }
            }
        }
    });
    (tail, handle)
}

pub(crate) fn tail_text(tail: &Arc<Mutex<Vec<String>>>) -> String {
    tail.lock().unwrap().join(" | ")
}

/// Run ffmpeg capturing stdout bytes, honoring cancel.
pub(crate) fn run_ffmpeg_stdout(
    mut command: Command,
    cancel: &AtomicBool,
    what: &str,
) -> Result<Vec<u8>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {what} (is ffmpeg installed?): {e}"))?;
    let (tail, drain) = drain_stderr(&mut child);
    let mut stdout = child.stdout.take().expect("stdout piped");
    let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    let _ = drain.join();
                    return Err(format!("{what} cancelled"));
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => return Err(format!("{what} failed: {e}")),
        }
    };
    let _ = reader.join();
    let _ = drain.join();
    let bytes = receiver.recv().unwrap_or_default();
    if status.success() {
        Ok(bytes)
    } else {
        Err(format!("{what} failed ({status}): {}", tail_text(&tail)))
    }
}

/// Run ffmpeg feeding `bytes` to its stdin, honoring
/// cancel while it finishes.
pub(crate) fn run_ffmpeg_stdin(
    mut command: Command,
    bytes: &[u8],
    cancel: &AtomicBool,
    what: &str,
) -> Result<(), String> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {what} (is ffmpeg installed?): {e}"))?;
    let (tail, drain) = drain_stderr(&mut child);
    let mut stdin = child.stdin.take().expect("stdin piped");
    let payload = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&payload);
        // stdin drops here, signalling EOF.
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::Relaxed) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer.join();
                    let _ = drain.join();
                    return Err(format!("{what} cancelled"));
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => return Err(format!("{what} failed: {e}")),
        }
    };
    let _ = writer.join();
    let _ = drain.join();
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed ({status}): {}", tail_text(&tail)))
    }
}

/// Matte one image file to a transparent PNG. The image
/// is decoded by ffmpeg (autorotate applied), capped at
/// 1280 px on the long side, matted, and encoded as RGBA
/// PNG. Returns the output `(width, height)`. `progress`
/// receives stage strings (`"decoding"`, `"matting"`,
/// `"encoding"`, `"done"`).
pub fn matte_image_file(
    models_dir: &Path,
    input: &Path,
    output_png: &Path,
    quality: MatteQuality,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<(u32, u32), String> {
    matte_image_file_with(input, output_png, quality, cancel, progress, &mut || {
        let mut engine = MatteEngine::load(models_dir)?;
        Ok(Box::new(
            move |rgba: &[u8], width: u32, height: u32, quality: MatteQuality| {
                engine.matte_alpha(rgba, width, height, quality)
            },
        ) as AlphaFn)
    })
}

/// Alpha computation for one frame, as loaded by
/// [`MatteEngine`] in production and faked in tests.
pub(crate) type AlphaFn =
    Box<dyn for<'a> FnMut(&'a [u8], u32, u32, MatteQuality) -> Result<Vec<u8>, String>>;

/// [`matte_image_file`] with engine loading injected:
/// `load_alpha` is called at the matting stage (after
/// decode), preserving the public error ordering, and
/// the returned function computes each frame's alpha.
#[allow(clippy::too_many_arguments)]
pub(crate) fn matte_image_file_with(
    input: &Path,
    output_png: &Path,
    quality: MatteQuality,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
    load_alpha: &mut impl FnMut() -> Result<AlphaFn, String>,
) -> Result<(u32, u32), String> {
    check_cancel(cancel, "background removal")?;
    let probe = probe_media(input)?;
    let (width, height) = capped_dims(probe.width, probe.height, MATTE_MAX_LONG_SIDE, false);
    progress("decoding".to_string());
    let mut decode = Command::new(ffmpeg_binary());
    decode.args(["-v", "error", "-i"]).arg(input).args([
        "-frames:v",
        "1",
        "-vf",
        &format!("scale={width}:{height}"),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "pipe:1",
    ]);
    let mut rgba = run_ffmpeg_stdout(decode, cancel, "ffmpeg image decode")?;
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return Err(format!(
            "ffmpeg decoded {} bytes, expected {expected} for {width}x{height} RGBA",
            rgba.len()
        ));
    }
    rgba.truncate(expected);
    check_cancel(cancel, "background removal")?;
    progress("matting".to_string());
    let mut alpha_fn = load_alpha()?;
    let alpha = alpha_fn(&rgba, width, height, quality)?;
    apply_alpha(&mut rgba, &alpha);
    check_cancel(cancel, "background removal")?;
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
        .arg(format!("{width}x{height}"))
        .args(["-r", "1", "-i", "pipe:0", "-frames:v", "1"])
        .arg(output_png);
    if let Err(message) = run_ffmpeg_stdin(encode, &rgba, cancel, "ffmpeg PNG encode") {
        let _ = std::fs::remove_file(output_png);
        return Err(message);
    }
    progress("done".to_string());
    Ok((width, height))
}

/// Result of [`matte_video_segment`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatteVideoInfo {
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    /// Mean MODNet inference+resize time per frame
    /// (excludes ffmpeg decode/encode).
    pub seconds_per_frame: f64,
}

/// Matte a video segment to a transparent WebM (VP9
/// yuva420p + Opus audio when the source has audio).
///
/// Frames are decoded by ffmpeg at `fps`, capped at
/// 1280 px long side with even dimensions, matted one by
/// one, and piped into the encoder; memory stays bounded
/// (two frames in flight). The original segment audio is
/// muxed from a second seeked input; sources without
/// audio produce a video-only file. `progress` receives
/// percent strings (`"42%"`) estimated from
/// `duration_secs * fps` frames. Cancel kills both
/// ffmpeg processes and deletes the partial output.
///
/// Encoder choices: `-auto-alt-ref 0` is required for VP9
/// alpha (alt-ref frames drop the alpha plane), `-b:v 0
/// -crf 24` is constant-quality, `-deadline good
/// -cpu-used 4` balances encode speed against size for an
/// interactive background job. `alpha_mode=1` stream
/// metadata marks the Matroska AlphaMode element.
///
/// Decoding caveat for callers: ffmpeg's native VP9
/// decoder ignores the alpha plane (reports yuv420p);
/// the libvpx-vp9 decoder (`-c:v libvpx-vp9`) exposes
/// yuva420p. Verified against the produced file.
#[allow(clippy::too_many_arguments)]
pub fn matte_video_segment(
    models_dir: &Path,
    input: &Path,
    output_webm: &Path,
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    quality: MatteQuality,
    cancel: &AtomicBool,
    progress: impl FnMut(String),
) -> Result<MatteVideoInfo, String> {
    matte_video_segment_with(
        input,
        output_webm,
        start_secs,
        duration_secs,
        fps,
        quality,
        cancel,
        progress,
        &mut || {
            let mut engine = MatteEngine::load(models_dir)?;
            Ok(Box::new(
                move |rgba: &[u8], width: u32, height: u32, quality: MatteQuality| {
                    engine.matte_alpha(rgba, width, height, quality)
                },
            ) as AlphaFn)
        },
    )
}

/// [`matte_video_segment`] with engine loading injected
/// (called after probe, before decoding, as in the
/// public path).
#[allow(clippy::too_many_arguments)]
pub(crate) fn matte_video_segment_with(
    input: &Path,
    output_webm: &Path,
    start_secs: f64,
    duration_secs: f64,
    fps: f64,
    quality: MatteQuality,
    cancel: &AtomicBool,
    mut progress: impl FnMut(String),
    load_alpha: &mut impl FnMut() -> Result<AlphaFn, String>,
) -> Result<MatteVideoInfo, String> {
    if !start_secs.is_finite() || start_secs < 0.0 {
        return Err(format!(
            "matte segment start must be >= 0, got {start_secs}"
        ));
    }
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err(format!(
            "matte segment duration must be > 0, got {duration_secs}"
        ));
    }
    if !fps.is_finite() || fps <= 0.0 || fps > 120.0 {
        return Err(format!("matte segment fps must be in (0, 120], got {fps}"));
    }
    check_cancel(cancel, "background removal")?;
    let probe = probe_media(input)?;
    let (width, height) = capped_dims(probe.width, probe.height, MATTE_MAX_LONG_SIDE, true);
    let mut alpha_fn = load_alpha()?;
    if let Some(parent) = output_webm.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
    }
    let frame_bytes = width as usize * height as usize * 4;
    let estimated_frames = ((duration_secs * fps).round() as u64).max(1);

    // Decoder: seeked input -> fps/scale -> raw RGBA pipe.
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
    // Bounded channel: at most two decoded frames buffered.
    let (frame_sender, frame_receiver) = std::sync::mpsc::sync_channel::<Vec<u8>>(2);
    let frame_reader = std::thread::spawn(move || {
        loop {
            let mut frame = vec![0u8; frame_bytes];
            let mut filled = 0;
            while filled < frame_bytes {
                match decoder_stdout.read(&mut frame[filled..]) {
                    Ok(0) => return, // EOF (partial frame dropped)
                    Ok(n) => filled += n,
                    Err(_) => return,
                }
            }
            if frame_sender.send(frame).is_err() {
                return;
            }
        }
    });

    // Encoder: raw RGBA pipe (+ seeked original audio) ->
    // VP9 alpha WebM.
    let mut encode = Command::new(ffmpeg_binary());
    encode
        .args([
            "-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s",
        ])
        .arg(format!("{width}x{height}"))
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
        "-c:v",
        "libvpx-vp9",
        "-pix_fmt",
        "yuva420p",
        "-auto-alt-ref",
        "0",
        "-b:v",
        "0",
        "-crf",
        "24",
        "-deadline",
        "good",
        "-cpu-used",
        "4",
        "-metadata:s:v:0",
        "alpha_mode=1",
    ]);
    if probe.has_audio {
        encode.args(["-c:a", "libopus", "-b:a", "128k"]);
    }
    encode
        .args(["-t"])
        .arg(format!("{duration_secs:.3}"))
        .arg(output_webm)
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
    let mut matte_seconds = 0.0f64;
    let mut last_percent = -1i64;
    let mut failure: Option<String> = None;
    'frames: loop {
        if cancel.load(Ordering::Relaxed) {
            failure = Some("background removal cancelled".to_string());
            break;
        }
        // Encoder died early (bad codec, disk full, ...):
        // surface its stderr instead of blocking on stdin.
        match encoder.try_wait() {
            Ok(Some(status)) if !status.success() => {
                failure = Some(format!(
                    "ffmpeg VP9 encode failed ({status}): {}",
                    tail_text(&encode_tail)
                ));
                break;
            }
            _ => {}
        }
        let mut frame = match frame_receiver.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(frame) => frame,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue 'frames,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break 'frames,
        };
        let started = std::time::Instant::now();
        let alpha = match alpha_fn(&frame, width, height, quality) {
            Ok(alpha) => alpha,
            Err(message) => {
                failure = Some(message);
                break;
            }
        };
        matte_seconds += started.elapsed().as_secs_f64();
        apply_alpha(&mut frame, &alpha);
        if let Err(e) = encoder_stdin.write_all(&frame) {
            failure = Some(format!(
                "ffmpeg VP9 encode pipe broke: {e} ({})",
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
        let _ = std::fs::remove_file(output_webm);
        return Err(message);
    }

    // Clean EOF: close encoder input and let both
    // processes finish (VP9 flush can take a while;
    // cancel still applies).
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
                    let _ = std::fs::remove_file(output_webm);
                    return Err("background removal cancelled".to_string());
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
            let _ = std::fs::remove_file(output_webm);
            return Err(format!(
                "ffmpeg decode failed ({decode}): {}",
                tail_text(&decode_tail)
            ));
        }
        (_, Ok(encode)) => {
            let _ = std::fs::remove_file(output_webm);
            return Err(format!(
                "ffmpeg VP9 encode failed ({encode}): {}",
                tail_text(&encode_tail)
            ));
        }
        (Err(e), _) | (_, Err(e)) => {
            let _ = std::fs::remove_file(output_webm);
            return Err(format!("background removal failed: {e}"));
        }
    }
    if frames == 0 {
        let _ = std::fs::remove_file(output_webm);
        return Err(format!(
            "no frames decoded from {} at {start_secs:.3}s for {duration_secs:.3}s \
             (segment outside the media?)",
            input.display()
        ));
    }
    progress("100%".to_string());
    Ok(MatteVideoInfo {
        width,
        height,
        frames,
        seconds_per_frame: matte_seconds / frames as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_tiers() {
        assert_eq!(MatteQuality::Fast.short_side(), 256);
        assert_eq!(MatteQuality::Balanced.short_side(), 384);
        assert_eq!(MatteQuality::Quality.short_side(), 512);
        assert_eq!(MatteQuality::parse("fast"), Some(MatteQuality::Fast));
        assert_eq!(MatteQuality::parse("nope"), None);
    }

    #[test]
    fn input_dims_multiple_of_32() {
        // Portrait 640x564 at each tier.
        assert_eq!(matte_input_dims(640, 564, MatteQuality::Fast), (288, 256));
        assert_eq!(
            matte_input_dims(640, 564, MatteQuality::Balanced),
            (448, 384)
        );
        assert_eq!(
            matte_input_dims(640, 564, MatteQuality::Quality),
            (576, 512)
        );
        // Square and extreme panorama (long-side cap).
        assert_eq!(
            matte_input_dims(512, 512, MatteQuality::Quality),
            (512, 512)
        );
        let (w, h) = matte_input_dims(1280, 100, MatteQuality::Quality);
        assert!(w <= 1024 + 32 && w % 32 == 0 && h % 32 == 0, "{w}x{h}");
        // Tiny frames still produce a valid tensor size.
        let (w, h) = matte_input_dims(3, 2, MatteQuality::Fast);
        assert!(w >= 32 && h >= 32 && w % 32 == 0 && h % 32 == 0);
    }

    #[test]
    fn bilinear_resize_pure() {
        // Identity.
        let src = vec![0.0, 1.0, 2.0, 3.0];
        assert_eq!(resize_plane_bilinear(&src, 2, 2, 2, 2), src);
        // 2x2 -> 1x1 samples the center: mean of four.
        let out = resize_plane_bilinear(&src, 2, 2, 1, 1);
        assert!((out[0] - 1.5).abs() < 1e-6, "{out:?}");
        // 1x1 -> 3x3 is constant.
        assert_eq!(resize_plane_bilinear(&[7.0], 1, 1, 3, 3), vec![7.0; 9]);
        // Horizontal gradient upscale keeps endpoints and
        // interpolates the middle.
        let out = resize_plane_bilinear(&[0.0, 10.0], 2, 1, 4, 1);
        assert_eq!(out[0], 0.0);
        assert_eq!(out[3], 10.0);
        assert!(out[1] > 0.0 && out[1] < out[2] && out[2] < 10.0, "{out:?}");
        // Degenerate input yields zeros, not a panic.
        assert_eq!(resize_plane_bilinear(&[], 0, 0, 2, 2), vec![0.0; 4]);
    }

    #[test]
    fn apply_alpha_writes_channel() {
        let mut rgba = vec![10, 20, 30, 255, 40, 50, 60, 255];
        apply_alpha(&mut rgba, &[0, 128]);
        assert_eq!(rgba, vec![10, 20, 30, 0, 40, 50, 60, 128]);
        // Short alpha leaves the rest untouched.
        let mut rgba = vec![1, 2, 3, 255, 5, 6, 7, 255];
        apply_alpha(&mut rgba, &[9]);
        assert_eq!(rgba[3], 9);
        assert_eq!(rgba[7], 255);
    }

    #[test]
    fn capped_dims_rules() {
        assert_eq!(capped_dims(640, 564, 1280, false), (640, 564));
        assert_eq!(capped_dims(3840, 2160, 1280, true), (1280, 720));
        assert_eq!(capped_dims(641, 563, 1280, true), (640, 562));
        assert_eq!(capped_dims(100, 4000, 1280, false), (32, 1280));
    }

    #[test]
    fn load_missing_model_is_explicit() {
        let err = MatteEngine::load(Path::new("/nonexistent-models"))
            .err()
            .expect("missing model must error");
        assert!(err.contains("not downloaded"), "{err}");
    }

    #[test]
    fn quality_parse_variants_and_default() {
        assert_eq!(MatteQuality::default(), MatteQuality::Balanced);
        assert_eq!(
            MatteQuality::parse(" Balanced "),
            Some(MatteQuality::Balanced)
        );
        assert_eq!(MatteQuality::parse("QUALITY"), Some(MatteQuality::Quality));
        assert_eq!(MatteQuality::parse(""), None);
        assert_eq!(ffprobe_binary_from(None), PathBuf::from("ffprobe"));
        assert_eq!(
            ffprobe_binary_from(Some("/opt/ff/ffprobe".into())),
            PathBuf::from("/opt/ff/ffprobe")
        );
    }

    #[test]
    fn resize_and_alpha_more_cases() {
        // Downscale 4x1 -> 2x1 averages pairs (half-pixel).
        let out = resize_plane_bilinear(&[0.0, 10.0, 20.0, 30.0], 4, 1, 2, 1);
        assert_eq!(out, vec![5.0, 25.0]);
        // Short source buffer yields zeros of dst size.
        assert_eq!(resize_plane_bilinear(&[1.0], 4, 4, 2, 2), vec![0.0; 4]);
        // Zero dst yields empty.
        assert!(resize_plane_bilinear(&[1.0], 1, 1, 0, 3).is_empty());
        // Extra alpha bytes ignored; trailing partial pixel
        // untouched.
        let mut rgba = vec![1, 2, 3, 255, 9];
        apply_alpha(&mut rgba, &[7, 8, 9]);
        assert_eq!(rgba, vec![1, 2, 3, 7, 9]);
        // capped_dims: even rounding never below 2, portrait cap.
        assert_eq!(capped_dims(3, 3, 1280, true), (2, 2));
        assert_eq!(capped_dims(100, 4000, 1280, true), (32, 1280));
        assert_eq!(capped_dims(0, 0, 1280, false), (1, 1));
        // check_cancel both ways.
        assert!(check_cancel(&AtomicBool::new(false), "job").is_ok());
        assert_eq!(
            check_cancel(&AtomicBool::new(true), "job").unwrap_err(),
            "job cancelled"
        );
    }

    #[test]
    fn matte_alpha_with_fake_network() {
        // 64x64 solid (255, 0, 127): input dims for Fast
        // are 256x256; capture the normalized tensor.
        let rgba: Vec<u8> = (0..64 * 64).flat_map(|_| [255, 0, 127, 42]).collect();
        let mut seen: Option<(usize, u32, u32, f32, f32, f32)> = None;
        let alpha = matte_alpha_with(
            &rgba,
            64,
            64,
            MatteQuality::Fast,
            &mut |input, input_w, input_h| {
                let plane = (input_w * input_h) as usize;
                seen = Some((
                    input.len(),
                    input_w,
                    input_h,
                    input[0],
                    input[plane],
                    input[2 * plane],
                ));
                Ok(vec![0.5; plane])
            },
        )
        .unwrap();
        let (len, input_w, input_h, r, g, b) = seen.unwrap();
        assert_eq!((input_w, input_h), (256, 256));
        assert_eq!(len, 3 * 256 * 256);
        // (pixel - 127.5) / 127.5 normalization.
        assert!((r - 1.0).abs() < 1e-6, "{r}");
        assert!((g + 1.0).abs() < 1e-6, "{g}");
        assert!((b - (-0.5 / 127.5)).abs() < 1e-6, "{b}");
        // Constant 0.5 alpha -> 128 everywhere, frame size.
        assert_eq!(alpha.len(), 64 * 64);
        assert!(alpha.iter().all(|a| *a == 128));

        // Out-of-range network output clamps to 0/255.
        let alpha = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut |_, w, h| {
            let mut plane = vec![2.0; (w * h) as usize];
            plane[0] = -1.0;
            Ok(plane)
        })
        .unwrap();
        assert!(alpha.iter().all(|a| *a == 255 || *a == 0));

        // Validation and network errors are explicit.
        let mut run = |_: &[f32], _: u32, _: u32| Ok(vec![0.0; 4]);
        assert!(matte_alpha_with(&rgba, 0, 64, MatteQuality::Fast, &mut run)
            .unwrap_err()
            .contains("zero dimensions"));
        assert!(
            matte_alpha_with(&rgba[..100], 64, 64, MatteQuality::Fast, &mut run)
                .unwrap_err()
                .contains("buffer too small")
        );
        // Wrong-size output plane.
        let err = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut run).unwrap_err();
        assert!(err.contains("MODNet output has 4 values"), "{err}");
        // Inference failure propagates verbatim.
        let err = matte_alpha_with(&rgba, 64, 64, MatteQuality::Fast, &mut |_, _, _| {
            Err("MODNet inference failed: boom".to_string())
        })
        .unwrap_err();
        assert_eq!(err, "MODNet inference failed: boom");
    }

    #[test]
    fn load_corrupt_and_ready_without_runtime() {
        use crate::test_support::{place_ready_ai_model, sparse_file, temp_dir};
        let dir = temp_dir("matte-load");
        let model = ai_model(MATTE_MODEL_ID).unwrap();
        // Corrupt: present but wrong size.
        sparse_file(&dir.join("modnet_quantized.onnx"), 10);
        let err = MatteEngine::load_with_runtime(&dir, None)
            .err()
            .expect("corrupt model must error");
        assert!(err.contains("corrupt"), "{err}");
        // Ready model but no ONNX Runtime: explicit
        // placement error, before any session attempt.
        place_ready_ai_model(&dir, model);
        let err = MatteEngine::load_with_runtime(&dir, None)
            .err()
            .expect("missing runtime must error");
        assert_eq!(err, crate::engines::ONNXRUNTIME_MISSING);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn probe_media_with_fake_ffprobe() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("probe");
        let input = dir.join("in.mp4");
        std::fs::write(&input, b"fake").unwrap();
        // Rotation side-data swaps dimensions; audio present.
        let rotated = write_script(
            &dir,
            "ffprobe-rot",
            "case \"$*\" in *stream=index*) echo 1;; *) printf 'width=1920\\nheight=1080\\nrotation=-90\\n';; esac",
        );
        let probe = probe_media_with(&input, &rotated).unwrap();
        assert_eq!((probe.width, probe.height), (1080, 1920));
        assert!(probe.has_audio);
        // Legacy rotate tag, no audio stream.
        let tagged = write_script(
            &dir,
            "ffprobe-tag",
            "case \"$*\" in *stream=index*) ;; *) printf 'width=640\\nheight=480\\nTAG:rotate=90\\n';; esac",
        );
        let probe = probe_media_with(&input, &tagged).unwrap();
        assert_eq!((probe.width, probe.height), (480, 640));
        assert!(!probe.has_audio);
        // 180 rotation keeps dimensions; first width wins.
        let flat = write_script(
            &dir,
            "ffprobe-flat",
            "case \"$*\" in *stream=index*) echo 1;; *) printf 'width=640\\nwidth=999\\nheight=480\\nrotation=180\\n';; esac",
        );
        let probe = probe_media_with(&input, &flat).unwrap();
        assert_eq!((probe.width, probe.height), (640, 480));
        // No video stream / zero dims.
        let audio_only = write_script(
            &dir,
            "ffprobe-audio",
            "case \"$*\" in *stream=index*) echo 0;; *) printf 'codec_type=audio\\n';; esac",
        );
        let err = probe_media_with(&input, &audio_only).err().unwrap();
        assert!(err.contains("no video stream"), "{err}");
        // ffprobe failure carries stderr; missing binary too.
        let failing = write_script(&dir, "ffprobe-fail", "echo 'Invalid data' >&2; exit 1");
        let err = probe_media_with(&input, &failing).err().unwrap();
        assert!(err.contains("ffprobe cannot read"), "{err}");
        assert!(err.contains("Invalid data"), "{err}");
        let err = probe_media_with(&input, &dir.join("no-ffprobe"))
            .err()
            .unwrap();
        assert!(err.contains("cannot start ffprobe"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_media_real_files() {
        use crate::test_support::{ffmpeg_available, make_mp4, make_png, make_wav, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("probe-real");
        let video = make_mp4(&dir, "v.mp4", 160, 120, 10, 0.5, true);
        let probe = probe_media(&video).unwrap();
        assert_eq!((probe.width, probe.height), (160, 120));
        assert!(probe.has_audio);
        let silent = make_mp4(&dir, "s.mp4", 160, 120, 10, 0.5, false);
        assert!(!probe_media(&silent).unwrap().has_audio);
        let image = make_png(&dir, "i.png", 64, 48);
        let probe = probe_media(&image).unwrap();
        assert_eq!((probe.width, probe.height), (64, 48));
        // Audio-only and corrupt inputs error explicitly.
        let wav = make_wav(&dir, "a.wav", 44_100, 0.5);
        assert!(probe_media(&wav).is_err());
        let corrupt = dir.join("c.mp4");
        std::fs::write(&corrupt, b"not media at all").unwrap();
        assert!(probe_media(&corrupt).is_err());
        assert!(probe_media(&dir.join("gone.mp4")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ffmpeg_pipe_helpers_with_fake_scripts() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("ffmpeg-pipes");
        let cancel = AtomicBool::new(false);
        // Stdout capture success + failure tail + cancel.
        let ok = write_script(&dir, "ff-ok", "printf 'raw-bytes'; echo note >&2");
        let bytes = run_ffmpeg_stdout(Command::new(&ok), &cancel, "decode").unwrap();
        assert_eq!(bytes, b"raw-bytes");
        let fail = write_script(&dir, "ff-fail", "echo 'codec missing' >&2; exit 2");
        let err = run_ffmpeg_stdout(Command::new(&fail), &cancel, "decode").unwrap_err();
        assert!(err.contains("decode failed"), "{err}");
        assert!(err.contains("codec missing"), "{err}");
        let slow = write_script(&dir, "ff-slow", "exec sleep 30");
        let cancelled = AtomicBool::new(true);
        let err = run_ffmpeg_stdout(Command::new(&slow), &cancelled, "decode").unwrap_err();
        assert_eq!(err, "decode cancelled");
        let err =
            run_ffmpeg_stdout(Command::new(dir.join("no-ff")), &cancel, "decode").unwrap_err();
        assert!(err.contains("cannot start decode"), "{err}");

        // Stdin feeding: script echoes what it received to
        // a file; failure and cancel paths mirror stdout.
        let sink = dir.join("sink.bin");
        let cat = write_script(&dir, "ff-cat", &format!("cat > {}", sink.display()));
        run_ffmpeg_stdin(Command::new(&cat), b"payload-123", &cancel, "encode").unwrap();
        assert_eq!(std::fs::read(&sink).unwrap(), b"payload-123");
        let err = run_ffmpeg_stdin(Command::new(&fail), b"x", &cancel, "encode").unwrap_err();
        assert!(err.contains("encode failed"), "{err}");
        let err = run_ffmpeg_stdin(Command::new(&slow), b"x", &cancelled, "encode").unwrap_err();
        assert_eq!(err, "encode cancelled");
        let err =
            run_ffmpeg_stdin(Command::new(dir.join("no-ff")), b"x", &cancel, "encode").unwrap_err();
        assert!(err.contains("cannot start encode"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn const_alpha(value: u8) -> AlphaFn {
        Box::new(
            move |_rgba: &[u8], width: u32, height: u32, _quality: MatteQuality| {
                Ok(vec![value; width as usize * height as usize])
            },
        )
    }

    #[test]
    fn matte_image_file_fake_alpha_real_ffmpeg() {
        use crate::test_support::{ffmpeg_available, make_png, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("matte-image");
        let input = make_png(&dir, "in.png", 80, 60);
        let output = dir.join("nested/out.png");
        let cancel = AtomicBool::new(false);
        let mut stages = Vec::new();
        let (width, height) = matte_image_file_with(
            &input,
            &output,
            MatteQuality::Fast,
            &cancel,
            |stage| stages.push(stage),
            &mut || Ok(const_alpha(128)),
        )
        .unwrap();
        assert_eq!((width, height), (80, 60));
        assert_eq!(stages, vec!["decoding", "matting", "encoding", "done"]);
        // Output PNG decodes with the matted alpha applied.
        let probe = probe_media(&output).unwrap();
        assert_eq!((probe.width, probe.height), (80, 60));
        let decoded = Command::new(crate::captions::ffmpeg_binary())
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args([
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        assert_eq!(decoded.stdout.len(), 80 * 60 * 4);
        assert!(
            decoded.stdout.chunks(4).all(|px| px[3] == 128),
            "alpha 128 applied to every pixel"
        );

        // Alpha failure propagates; loader failure too.
        let err = matte_image_file_with(
            &input,
            &dir.join("x.png"),
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || {
                Ok(Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| {
                    Err("inference boom".to_string())
                }) as AlphaFn)
            },
        )
        .unwrap_err();
        assert_eq!(err, "inference boom");
        let err = matte_image_file_with(
            &input,
            &dir.join("x.png"),
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Err("model missing".to_string()),
        )
        .unwrap_err();
        assert_eq!(err, "model missing");

        // Cancel before start, corrupt input, missing model
        // through the public entry.
        let cancelled = AtomicBool::new(true);
        let err = matte_image_file_with(
            &input,
            &dir.join("x.png"),
            MatteQuality::Fast,
            &cancelled,
            |_| {},
            &mut || Ok(const_alpha(0)),
        )
        .unwrap_err();
        assert_eq!(err, "background removal cancelled");
        let corrupt = dir.join("bad.png");
        std::fs::write(&corrupt, b"not a png").unwrap();
        assert!(matte_image_file_with(
            &corrupt,
            &dir.join("x.png"),
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(0)),
        )
        .is_err());
        let err = matte_image_file(
            &dir.join("no-models"),
            &input,
            &dir.join("x.png"),
            MatteQuality::Fast,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("not downloaded"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matte_video_segment_fake_alpha_real_ffmpeg() {
        use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("matte-video");
        let cancel = AtomicBool::new(false);
        // With audio: 0.5s at 10fps, odd-ish dims evened.
        let input = make_mp4(&dir, "in.mp4", 160, 120, 10, 0.5, true);
        let output = dir.join("out.webm");
        let mut progress = Vec::new();
        let info = matte_video_segment_with(
            &input,
            &output,
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |percent| progress.push(percent),
            &mut || Ok(const_alpha(200)),
        )
        .unwrap();
        assert_eq!((info.width, info.height), (160, 120));
        assert!(info.frames >= 4, "frames {}", info.frames);
        assert!(info.seconds_per_frame >= 0.0);
        assert_eq!(progress.last().map(String::as_str), Some("100%"));
        assert!(output.is_file() && std::fs::metadata(&output).unwrap().len() > 0);
        let probe = probe_media(&output).unwrap();
        assert_eq!((probe.width, probe.height), (160, 120));
        assert!(probe.has_audio, "source audio muxed into WebM");

        // Without audio.
        let silent = make_mp4(&dir, "silent.mp4", 96, 96, 10, 0.4, false);
        let silent_out = dir.join("silent.webm");
        let info = matte_video_segment_with(
            &silent,
            &silent_out,
            0.0,
            0.4,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(255)),
        )
        .unwrap();
        assert!(info.frames >= 3);
        assert!(!probe_media(&silent_out).unwrap().has_audio);

        // Alpha failure mid-stream deletes partial output.
        let fail_out = dir.join("fail.webm");
        let err = matte_video_segment_with(
            &input,
            &fail_out,
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || {
                Ok(Box::new(|_: &[u8], _: u32, _: u32, _: MatteQuality| {
                    Err("alpha boom".to_string())
                }) as AlphaFn)
            },
        )
        .unwrap_err();
        assert_eq!(err, "alpha boom");
        assert!(!fail_out.exists());

        // Segment beyond the media: no frames error.
        let err = matte_video_segment_with(
            &input,
            &dir.join("beyond.webm"),
            30.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(0)),
        )
        .unwrap_err();
        assert!(
            err.contains("no frames") || err.contains("decode failed"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matte_video_parameter_validation() {
        let cancel = AtomicBool::new(false);
        for (start, duration, fps, needle) in [
            (-1.0, 1.0, 30.0, "start must be >= 0"),
            (f64::NAN, 1.0, 30.0, "start must be >= 0"),
            (0.0, 0.0, 30.0, "duration must be > 0"),
            (0.0, -1.0, 30.0, "duration must be > 0"),
            (0.0, 1.0, 0.0, "fps must be in (0, 120]"),
            (0.0, 1.0, 121.0, "fps must be in (0, 120]"),
            (0.0, 1.0, f64::INFINITY, "fps must be in (0, 120]"),
        ] {
            let err = matte_video_segment(
                Path::new("/nonexistent-models"),
                Path::new("/nonexistent.mp4"),
                Path::new("/nonexistent.webm"),
                start,
                duration,
                fps,
                MatteQuality::Fast,
                &cancel,
                |_| {},
            )
            .unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
        // Cancelled before probe.
        let cancelled = AtomicBool::new(true);
        let err = matte_video_segment_with(
            Path::new("/nonexistent.mp4"),
            Path::new("/nonexistent.webm"),
            0.0,
            1.0,
            30.0,
            MatteQuality::Fast,
            &cancelled,
            |_| {},
            &mut || Ok(const_alpha(0)),
        )
        .unwrap_err();
        assert_eq!(err, "background removal cancelled");
    }

    #[test]
    fn matte_more_failure_paths() {
        use crate::test_support::{ffmpeg_available, make_mp4, make_png, temp_dir};
        assert!(!ffprobe_binary().as_os_str().is_empty());
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("matte-failures");
        let cancel = AtomicBool::new(false);
        let image = make_png(&dir, "in.png", 64, 48);
        // Encode failure: output path is a directory.
        let out_dir = dir.join("out.png");
        std::fs::create_dir_all(&out_dir).unwrap();
        let err = matte_image_file_with(
            &image,
            &out_dir,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(128)),
        )
        .unwrap_err();
        assert!(err.contains("ffmpeg PNG encode failed"), "{err}");
        // Output parent is a regular file: create_dir_all
        // failure is explicit.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let err = matte_image_file_with(
            &image,
            &blocker.join("out.png"),
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(128)),
        )
        .unwrap_err();
        assert!(err.contains("cannot create"), "{err}");

        let video = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.5, false);
        // Public video entry with missing model.
        let err = matte_video_segment(
            &dir.join("no-models"),
            &video,
            &dir.join("out.webm"),
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("not downloaded"), "{err}");
        // Video output parent is a file.
        let err = matte_video_segment_with(
            &video,
            &blocker.join("out.webm"),
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || Ok(const_alpha(0)),
        )
        .unwrap_err();
        assert!(err.contains("cannot create"), "{err}");
        // Cancel raised mid-stream by the alpha function:
        // partial output deleted, explicit cancel error.
        let cancel_mid = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancel_mid);
        let out = dir.join("cancel-mid.webm");
        let err = matte_video_segment_with(
            &video,
            &out,
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel_mid,
            |_| {},
            &mut || {
                let flag = Arc::clone(&cancel_flag);
                Ok(Box::new(
                    move |_rgba: &[u8], width: u32, height: u32, _q: MatteQuality| {
                        flag.store(true, Ordering::Relaxed);
                        Ok(vec![0u8; width as usize * height as usize])
                    },
                ) as AlphaFn)
            },
        )
        .unwrap_err();
        assert_eq!(err, "background removal cancelled");
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ffmpeg_pipe_helpers_slow_child() {
        use crate::test_support::{temp_dir, write_script};
        let dir = temp_dir("ffmpeg-pipes-slow");
        let cancel = AtomicBool::new(false);
        let slow = write_script(&dir, "ff-slow-ok", "sleep 0.3; printf 'done'");
        let bytes = run_ffmpeg_stdout(Command::new(&slow), &cancel, "decode").unwrap();
        assert_eq!(bytes, b"done");
        let sink = dir.join("sink.bin");
        let slow_cat = write_script(
            &dir,
            "ff-slow-cat",
            &format!("sleep 0.3; cat > {}", sink.display()),
        );
        run_ffmpeg_stdin(Command::new(&slow_cat), b"payload", &cancel, "encode").unwrap();
        assert_eq!(std::fs::read(&sink).unwrap(), b"payload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matte_video_encoder_dies_early() {
        use crate::test_support::{ffmpeg_available, make_mp4, temp_dir};
        if !ffmpeg_available() {
            return;
        }
        let dir = temp_dir("matte-encoder-died");
        let video = make_mp4(&dir, "in.mp4", 96, 96, 10, 0.5, false);
        // Output path is a directory: the VP9 encoder
        // exits immediately; a slow alpha function lets
        // the frame loop observe the dead encoder (or the
        // broken pipe) instead of hanging.
        let out_dir = dir.join("out.webm");
        std::fs::create_dir_all(&out_dir).unwrap();
        let cancel = AtomicBool::new(false);
        let err = matte_video_segment_with(
            &video,
            &out_dir,
            0.0,
            0.5,
            10.0,
            MatteQuality::Fast,
            &cancel,
            |_| {},
            &mut || {
                Ok(
                    Box::new(|_rgba: &[u8], width: u32, height: u32, _q: MatteQuality| {
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        Ok(vec![0u8; width as usize * height as usize])
                    }) as AlphaFn,
                )
            },
        )
        .unwrap_err();
        assert!(
            err.contains("VP9 encode failed") || err.contains("pipe broke"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

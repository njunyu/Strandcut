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
mod tests;

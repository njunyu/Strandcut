//! ONNX Runtime (`ort`) glue for Real-ESRGAN upscaling and
//! MODNet matting. This module is the only place where the
//! dynamically loaded `onnxruntime` library and downloaded
//! model files are touched. CI has neither the models nor the
//! runtime DLL, so these lines cannot be exercised by tests;
//! every surrounding stage (tiling, feathering, resize,
//! ffmpeg IO, validation, cancellation) is injected via
//! `upscale_rgba_with` / `matte_alpha_with` / `*_with` and
//! covered by unit tests. Excluded from the line-coverage
//! gate as platform glue (see scripts/coverage.sh).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::catalog::ai_model;
use crate::engines::{engine_threads, ensure_onnxruntime_from, find_onnxruntime};
use crate::matte::{
    matte_alpha_with, matte_image_file_with, matte_video_segment_with, AlphaFn, MatteQuality,
    MatteVideoInfo, MATTE_MODEL_ID,
};
use crate::models::{ai_model_file_path, ai_model_status, ModelStatus};
use crate::upscale::{
    upscale_image_file_with, upscale_rgba_with, upscale_video_segment_with, UpscaleFn,
    UpscaleScale, UpscaleVideoInfo, UPSCALE_MODEL_ID,
};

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

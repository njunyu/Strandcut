//! Strandcut local AI infrastructure.
//!
//! Features: auto-captions (whisper.cpp speech recognition
//! -> subtitle track), text-to-speech (Kokoro via
//! sherpa-onnx), speech denoise (DPDFNet via sherpa-onnx),
//! background removal (MODNet via ONNX Runtime), AI
//! upscaling (Real-ESRGAN via ONNX Runtime), vocal/
//! accompaniment separation (Spleeter / UVR MDX-Net via
//! sherpa-onnx) and video
//! stabilization (FFmpeg vidstab two-pass). The
//! model catalog, download manager and engine-discovery
//! rules here are the shared infrastructure every AI
//! feature plugs into; see docs/ai.md for the selection
//! research and roadmap.
//!
//! Rules that hold for every AI feature:
//! - Models are never bundled or committed; the user
//!   confirms a download from the official source, verified
//!   by pinned size + SHA-256, stored in the per-user data
//!   directory, deletable at any time.
//! - Inference runs locally (subprocess engines, or ONNX
//!   Runtime loaded dynamically from a user-placed
//!   library), offline after the model download. No
//!   accounts, no uploads.
//! - Missing engine/model or offline download fails with an
//!   explicit error, never a silent fallback.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

pub mod captions;
pub mod catalog;
pub mod denoise;
pub mod engines;
pub mod matte;
pub mod models;
pub mod net;
mod ort_glue;
pub mod separate;
mod sha256;
pub mod stabilize;
#[cfg(test)]
#[allow(dead_code)] // helpers used by unix-only tests are dead on Windows
pub(crate) mod test_support;
pub mod tts;
pub mod upscale;

pub use captions::{
    extract_wav, find_whisper_cli, generate_captions, parse_whisper_progress, plan_audio,
    segment_cues, transcribe_wav, AudioPlan, CaptionLanguage, CaptionRequest, CaptionScope,
    WHISPER_CLI_MISSING,
};
pub use catalog::{
    ai_model, speech_model, AiModel, ModelFile, SpeechModel, AI_MODELS, DEFAULT_MODEL_ID,
    SPEECH_MODELS,
};
pub use denoise::{
    attenuation_limit_db_for_strength, denoise_wav, DENOISE_MODEL_ID, DENOISE_SAMPLE_RATE,
};
pub use engines::{find_onnxruntime, find_sherpa_binary, ONNXRUNTIME_MISSING, SHERPA_MISSING};
pub use matte::{
    apply_alpha, ffprobe_binary, matte_image_file, matte_video_segment, resize_plane_bilinear,
    MatteEngine, MatteQuality, MatteVideoInfo, MATTE_MAX_LONG_SIDE, MATTE_MODEL_ID,
};
pub use models::{
    ai_model_file_path, ai_model_status, delete_ai_model, delete_model, download_ai_model,
    download_model, model_path, model_status, models_dir, verify_model_file, DownloadPhase,
    ModelStatus,
};
pub use net::{fetch_latest_release, LatestRelease, LATEST_RELEASE_API};
pub use separate::{separate_wav, SeparationTier, SEPARATION_BINARY, SEPARATION_SAMPLE_RATE};
pub use stabilize::{
    smoothing_for_strength, stabilize_video_segment, vidstab_available, StabilizeInfo,
    StabilizeMode, StabilizeParams, VIDSTAB_MISSING,
};
pub use tts::{
    parse_tts_progress, synthesize_tts, wav_info, wav_info_from_bytes, TtsVoice, WavInfo,
    TTS_MAX_SID, TTS_MODEL_ID, TTS_VOICES,
};
pub use upscale::{
    psnr_db, tile_cores, upscale_image_file, upscale_video_segment, UpscaleEngine, UpscaleScale,
    UpscaleVideoInfo, UPSCALE_MAX_IMAGE_LONG_SIDE, UPSCALE_MAX_VIDEO_LONG_SIDE, UPSCALE_MODEL_ID,
};

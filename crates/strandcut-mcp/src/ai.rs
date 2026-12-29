//! Local-AI MCP tools. Same pipelines and landing
//! semantics as the GUI AI panel, with one deliberate
//! difference: an MCP server NEVER downloads a model.
//! Downloading hundreds of megabytes is a user decision
//! made in the GUI panel or via `strandcut models
//! download <id>`; here a missing model/engine is an
//! explicit, actionable tool error.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde_json::{json, Value};
use strandcut_core::ClipKind;

use crate::state::{generated_file, McpState, ToolResult};
use crate::Progress;

/// Where the models live, or an actionable error.
fn models_dir() -> Result<PathBuf, String> {
    strandcut_ai::models_dir()
        .ok_or_else(|| "no per-user data directory for AI models on this system".into())
}

fn speech_model_ready(model_id: &str) -> Result<PathBuf, String> {
    let model = strandcut_ai::speech_model(model_id).ok_or_else(|| {
        format!("unknown speech model '{model_id}' (tiny|base|small|large-v3-turbo)")
    })?;
    let dir = models_dir()?;
    match strandcut_ai::model_status(&dir, model) {
        strandcut_ai::ModelStatus::Ready => Ok(strandcut_ai::model_path(&dir, model)),
        strandcut_ai::ModelStatus::Missing => Err(format!(
            "speech model '{}' ({}) is not downloaded. MCP never downloads models; \
             download it first in the Strandcut GUI auto-captions panel or with \
             `strandcut models download {}`",
            model.id,
            model.size_label(),
            model.id
        )),
        strandcut_ai::ModelStatus::Corrupt { .. } => Err(format!(
            "speech model '{}' is corrupt (size mismatch); delete and re-download it \
             with `strandcut models delete {}` then `strandcut models download {}`",
            model.id, model.id, model.id
        )),
    }
}

fn ai_model_ready(model_id: &str) -> Result<PathBuf, String> {
    let model =
        strandcut_ai::ai_model(model_id).ok_or_else(|| format!("unknown AI model '{model_id}'"))?;
    let dir = models_dir()?;
    match strandcut_ai::ai_model_status(&dir, model) {
        strandcut_ai::ModelStatus::Ready => Ok(dir),
        strandcut_ai::ModelStatus::Missing => Err(format!(
            "model '{}' ({}) is not downloaded. MCP never downloads models; \
             download it first in the Strandcut GUI AI panel or with \
             `strandcut models download {}`",
            model.id,
            model.size_label(),
            model.id
        )),
        strandcut_ai::ModelStatus::Corrupt { .. } => Err(format!(
            "model '{}' is corrupt (size mismatch); delete and re-download it \
             with `strandcut models delete {}` then `strandcut models download {}`",
            model.id, model.id, model.id
        )),
    }
}

fn status_str(status: strandcut_ai::ModelStatus) -> &'static str {
    match status {
        strandcut_ai::ModelStatus::Ready => "downloaded",
        strandcut_ai::ModelStatus::Missing => "not_downloaded",
        strandcut_ai::ModelStatus::Corrupt { .. } => "corrupt",
    }
}

/// Model + engine inventory so a client can check readiness
/// before calling an AI tool (and tell the user exactly
/// what to download/install when something is missing).
pub fn ai_models_status() -> ToolResult {
    let dir = models_dir()?;
    let mut models: Vec<Value> = strandcut_ai::SPEECH_MODELS
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "label": model.label,
                "kind": "speech_recognition",
                "size_bytes": model.size_bytes,
                "status": status_str(strandcut_ai::model_status(&dir, model)),
                "download_command": format!("strandcut models download {}", model.id),
            })
        })
        .collect();
    models.extend(strandcut_ai::AI_MODELS.iter().map(|model| {
        json!({
            "id": model.id,
            "label": model.label,
            "kind": "ai_tool",
            "size_bytes": model.total_size(),
            "status": status_str(strandcut_ai::ai_model_status(&dir, model)),
            "download_command": format!("strandcut models download {}", model.id),
        })
    }));
    let engine = |found: Option<PathBuf>, missing: &str| match found {
        Some(path) => json!({ "available": true, "path": path.display().to_string() }),
        None => json!({ "available": false, "hint": missing }),
    };
    Ok(json!({
        "models_dir": dir.display().to_string(),
        "models": models,
        "engines": {
            "whisper_cli": engine(strandcut_ai::find_whisper_cli(), strandcut_ai::WHISPER_CLI_MISSING),
            "sherpa_onnx_tts": engine(
                strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-tts"),
                strandcut_ai::SHERPA_MISSING,
            ),
            "sherpa_onnx_denoiser": engine(
                strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-denoiser"),
                strandcut_ai::SHERPA_MISSING,
            ),
            "sherpa_onnx_source_separation": engine(
                strandcut_ai::find_sherpa_binary(strandcut_ai::SEPARATION_BINARY),
                strandcut_ai::SHERPA_MISSING,
            ),
            "onnxruntime": engine(strandcut_ai::find_onnxruntime(), strandcut_ai::ONNXRUNTIME_MISSING),
            "vidstab": if strandcut_ai::vidstab_available() {
                json!({ "available": true })
            } else {
                json!({ "available": false, "hint": strandcut_ai::VIDSTAB_MISSING })
            },
        },
        "note": "MCP tools never download models; use the GUI AI panel or the download_command shown per model.",
    }))
}

impl McpState {
    pub fn ai_auto_captions(
        &mut self,
        model_id: &str,
        language: strandcut_ai::CaptionLanguage,
        clip_id: Option<u64>,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        self.project()?;
        if strandcut_ai::find_whisper_cli().is_none() {
            return Err(strandcut_ai::WHISPER_CLI_MISSING.to_string());
        }
        let model_path = speech_model_ready(model_id)?;
        let project = self.project()?.clone();
        let timeline = project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .clone();
        let scope = match clip_id {
            Some(id) => strandcut_ai::CaptionScope::Clip(id),
            None => strandcut_ai::CaptionScope::Timeline,
        };
        let cancel = AtomicBool::new(false);
        let cues = {
            let mut report = |phase: &str, pct: u8| {
                if progress.cancelled() {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let (fraction, message) = match phase {
                    "extract" => (Some(pct as f64 / 100.0 * 0.1), "extracting audio"),
                    _ => (Some(0.1 + pct as f64 / 100.0 * 0.9), "recognizing speech"),
                };
                progress.report(fraction, message);
            };
            strandcut_ai::generate_captions(
                &strandcut_ai::CaptionRequest {
                    project: &project,
                    timeline: &timeline,
                    scope,
                    media_base: &self.media_base(),
                    model_path: &model_path,
                    language,
                },
                &cancel,
                &mut report,
            )?
        };
        let cue_count = cues.len();
        let mut result = self.subtitles_import_cues(&cues)?;
        result["recognized_cues"] = json!(cue_count);
        result["model"] = json!(model_id);
        result["language"] = json!(language.code());
        Ok(result)
    }

    pub fn ai_tts_voiceover(
        &mut self,
        text: &str,
        voice_sid: i32,
        speed: f64,
        start_secs: f64,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        self.project()?;
        if strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-tts").is_none() {
            return Err(strandcut_ai::SHERPA_MISSING.to_string());
        }
        let dir = ai_model_ready(strandcut_ai::TTS_MODEL_ID)?;
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let out = generated_file(&generated_dir, "voiceover", "wav");
        let cancel = AtomicBool::new(false);
        let duration = {
            let mut report = |message: String| {
                if progress.cancelled() {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let fraction = message
                    .trim_end_matches('%')
                    .parse::<f64>()
                    .ok()
                    .map(|pct| pct / 100.0);
                progress.report(fraction, "synthesizing voiceover");
            };
            strandcut_ai::synthesize_tts(&dir, text, voice_sid, speed, &out, &cancel, &mut report)?
        };
        let clip_id = self.add_voiceover_clip(&out, start_secs, "")?;
        Ok(json!({
            "clip": self.clip_json_by_id(clip_id)?,
            "file": out.display().to_string(),
            "duration_secs": duration,
            "voice_sid": voice_sid,
            "speed": speed,
        }))
    }

    pub fn ai_denoise_clip(
        &mut self,
        clip_id: u64,
        strength: f64,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        let (clip, source) = self.clip_media_source(clip_id)?;
        if clip.kind == ClipKind::Image {
            return Err("denoise needs a video or audio clip".into());
        }
        if strandcut_ai::find_sherpa_binary("sherpa-onnx-offline-denoiser").is_none() {
            return Err(strandcut_ai::SHERPA_MISSING.to_string());
        }
        let dir = ai_model_ready(strandcut_ai::DENOISE_MODEL_ID)?;
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let stem = file_stem(&source);
        let raw = generated_file(&generated_dir, "denoise-in", "wav");
        let clean = generated_file(&generated_dir, "denoise-out", "wav");
        let cancel = AtomicBool::new(false);
        let sync_cancel = |progress: &mut dyn Progress| {
            if progress.cancelled() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        };
        progress.report(Some(0.05), "extracting audio");
        // Poll cancellation at phase boundaries: the ffmpeg
        // phases below only watch the shared flag, so a
        // cancel queued before (or during) extraction must
        // be folded into it here, not after the denoise.
        sync_cancel(progress);
        run_ffmpeg(
            &[
                os("-v"),
                os("error"),
                os("-y"),
                os("-i"),
                osp(&source),
                os("-vn"),
                os("-ac"),
                os("1"),
                os("-ar"),
                os("48000"),
                osp(&raw),
            ],
            &cancel,
        )
        .map_err(|e| {
            if e == "cancelled" {
                e
            } else {
                format!("no usable audio in {}: {e}", source.display())
            }
        })?;
        let denoised = {
            let mut report = |_message: String| {
                sync_cancel(progress);
                progress.report(Some(0.5), "denoising");
            };
            strandcut_ai::denoise_wav(&dir, &raw, &clean, strength, &cancel, &mut report)
        };
        let _ = std::fs::remove_file(&raw);
        denoised?;
        progress.report(Some(0.9), "muxing denoised audio");
        sync_cancel(progress);
        let out = if clip.kind == ClipKind::Video {
            let out = generated_file(&generated_dir, &format!("{stem}-denoised"), "mp4");
            run_ffmpeg(
                &[
                    os("-v"),
                    os("error"),
                    os("-y"),
                    os("-i"),
                    osp(&source),
                    os("-i"),
                    osp(&clean),
                    os("-map"),
                    os("0:v:0"),
                    os("-map"),
                    os("1:a:0"),
                    os("-c:v"),
                    os("copy"),
                    os("-c:a"),
                    os("aac"),
                    os("-shortest"),
                    osp(&out),
                ],
                &cancel,
            )?;
            let _ = std::fs::remove_file(&clean);
            out
        } else {
            let out = generated_file(&generated_dir, &format!("{stem}-denoised"), "wav");
            std::fs::rename(&clean, &out)
                .map_err(|e| format!("cannot move denoised audio: {e}"))?;
            out
        };
        // Full-source replacement: source_in carries over.
        self.replace_clip_media(clip_id, &out, false)?;
        Ok(json!({
            "clip": self.clip_json_by_id(clip_id)?,
            "file": out.display().to_string(),
            "strength": strength,
        }))
    }

    /// Separate a clip's audio into vocals + accompaniment
    /// stems on their own tracks (one undo step, original
    /// optionally muted). Extracts the clip's source span
    /// to 44.1 kHz stereo first; stems inherit the clip's
    /// speed/volume so they stay aligned.
    pub fn ai_separate_clip(
        &mut self,
        clip_id: u64,
        tier: strandcut_ai::SeparationTier,
        mute_original: bool,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        let (clip, source) = self.clip_media_source(clip_id)?;
        if clip.kind == ClipKind::Image {
            return Err("separation needs a video or audio clip".into());
        }
        if strandcut_ai::find_sherpa_binary(strandcut_ai::SEPARATION_BINARY).is_none() {
            return Err(strandcut_ai::SHERPA_MISSING.to_string());
        }
        let dir = ai_model_ready(tier.model_id())?;
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let stem = file_stem(&source);
        let raw = generated_file(&generated_dir, "separate-in", "wav");
        let vocals = generated_file(&generated_dir, &format!("{stem}-vocals"), "wav");
        let accompaniment = generated_file(&generated_dir, &format!("{stem}-accompaniment"), "wav");
        let cancel = AtomicBool::new(false);
        let sync_cancel = |progress: &mut dyn Progress| {
            if progress.cancelled() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        };
        progress.report(Some(0.05), "extracting audio");
        sync_cancel(progress);
        let span = clip.source_span_secs();
        run_ffmpeg(
            &[
                os("-v"),
                os("error"),
                os("-y"),
                os("-ss"),
                os(&format!("{:.6}", clip.source_in_secs)),
                os("-i"),
                osp(&source),
                os("-t"),
                os(&format!("{span:.6}")),
                os("-vn"),
                os("-ac"),
                os("2"),
                os("-ar"),
                os("44100"),
                osp(&raw),
            ],
            &cancel,
        )
        .map_err(|e| {
            if e == "cancelled" {
                e
            } else {
                format!("no usable audio in {}: {e}", source.display())
            }
        })?;
        let separated = {
            let mut report = |message: String| {
                sync_cancel(progress);
                let fraction = parse_percent(&message).map(|pct| 0.1 + pct * 0.85);
                progress.report(fraction, "separating vocals and accompaniment");
            };
            strandcut_ai::separate_wav(
                &dir,
                tier,
                &raw,
                &vocals,
                &accompaniment,
                &cancel,
                &mut report,
            )
        };
        let _ = std::fs::remove_file(&raw);
        separated?;
        let (vocals_id, accompaniment_id) =
            self.add_separated_clips(clip_id, &vocals, &accompaniment, mute_original)?;
        Ok(json!({
            "vocals_clip": self.clip_json_by_id(vocals_id)?,
            "accompaniment_clip": self.clip_json_by_id(accompaniment_id)?,
            "vocals_file": vocals.display().to_string(),
            "accompaniment_file": accompaniment.display().to_string(),
            "tier": tier.id(),
            "muted_original": mute_original,
        }))
    }

    pub fn ai_remove_background(
        &mut self,
        clip_id: u64,
        quality: strandcut_ai::MatteQuality,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        let (clip, source) = self.clip_media_source(clip_id)?;
        if clip.kind != ClipKind::Image && clip.kind != ClipKind::Video {
            return Err("background removal needs a video or image clip".into());
        }
        if strandcut_ai::find_onnxruntime().is_none() {
            return Err(strandcut_ai::ONNXRUNTIME_MISSING.to_string());
        }
        let dir = ai_model_ready(strandcut_ai::MATTE_MODEL_ID)?;
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let stem = file_stem(&source);
        let cancel = AtomicBool::new(false);
        let mut report = |message: String| {
            if progress.cancelled() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            progress.report(parse_percent(&message), "removing background");
        };
        let (out, detail) = if clip.kind == ClipKind::Image {
            let out = generated_file(&generated_dir, &format!("{stem}-matte"), "png");
            let (width, height) =
                strandcut_ai::matte_image_file(&dir, &source, &out, quality, &cancel, &mut report)?;
            (out, json!({ "width": width, "height": height }))
        } else {
            let out = generated_file(&generated_dir, &format!("{stem}-matte"), "webm");
            let info = strandcut_ai::matte_video_segment(
                &dir,
                &source,
                &out,
                clip.source_in_secs,
                clip.source_span_secs(),
                self.timeline_fps(),
                quality,
                &cancel,
                &mut report,
            )?;
            (
                out,
                json!({
                    "width": info.width,
                    "height": info.height,
                    "frames": info.frames,
                    "seconds_per_frame": info.seconds_per_frame,
                }),
            )
        };
        self.replace_clip_media(clip_id, &out, true)?;
        Ok(json!({
            "clip": self.clip_json_by_id(clip_id)?,
            "file": out.display().to_string(),
            "detail": detail,
        }))
    }

    pub fn ai_upscale_clip(
        &mut self,
        clip_id: u64,
        scale: strandcut_ai::UpscaleScale,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        let (clip, source) = self.clip_media_source(clip_id)?;
        if clip.kind != ClipKind::Image && clip.kind != ClipKind::Video {
            return Err("upscale needs a video or image clip".into());
        }
        if strandcut_ai::find_onnxruntime().is_none() {
            return Err(strandcut_ai::ONNXRUNTIME_MISSING.to_string());
        }
        let dir = ai_model_ready(strandcut_ai::UPSCALE_MODEL_ID)?;
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let stem = file_stem(&source);
        let cancel = AtomicBool::new(false);
        let mut report = |message: String| {
            if progress.cancelled() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            progress.report(parse_percent(&message), "upscaling");
        };
        let (out, detail) = if clip.kind == ClipKind::Image {
            let out = generated_file(
                &generated_dir,
                &format!("{stem}-upscale{}x", scale.factor()),
                "png",
            );
            let (width, height) =
                strandcut_ai::upscale_image_file(&dir, &source, &out, scale, &cancel, &mut report)?;
            (out, json!({ "width": width, "height": height }))
        } else {
            let out = generated_file(
                &generated_dir,
                &format!("{stem}-upscale{}x", scale.factor()),
                "mp4",
            );
            let info = strandcut_ai::upscale_video_segment(
                &dir,
                &source,
                &out,
                clip.source_in_secs,
                clip.source_span_secs(),
                self.timeline_fps(),
                scale,
                &cancel,
                &mut report,
            )?;
            (
                out,
                json!({
                    "width": info.width,
                    "height": info.height,
                    "frames": info.frames,
                    "seconds_per_frame": info.seconds_per_frame,
                }),
            )
        };
        self.replace_clip_media(clip_id, &out, true)?;
        Ok(json!({
            "clip": self.clip_json_by_id(clip_id)?,
            "file": out.display().to_string(),
            "scale": scale.factor(),
            "detail": detail,
        }))
    }

    pub fn ai_stabilize_clip(
        &mut self,
        clip_id: u64,
        params: strandcut_ai::StabilizeParams,
        progress: &mut dyn Progress,
    ) -> ToolResult {
        let (clip, source) = self.clip_media_source(clip_id)?;
        if clip.kind != ClipKind::Video {
            return Err("stabilization needs a video clip".into());
        }
        if !strandcut_ai::vidstab_available() {
            return Err(strandcut_ai::VIDSTAB_MISSING.to_string());
        }
        let generated_dir = self.generated_media_dir();
        std::fs::create_dir_all(&generated_dir)
            .map_err(|e| format!("cannot create {}: {e}", generated_dir.display()))?;
        let stem = file_stem(&source);
        let out = generated_file(&generated_dir, &format!("{stem}-stabilized"), "mp4");
        let cancel = AtomicBool::new(false);
        let info = {
            let mut report = |message: String| {
                if progress.cancelled() {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                progress.report(parse_percent(&message), "stabilizing");
            };
            strandcut_ai::stabilize_video_segment(
                &source,
                &out,
                clip.source_in_secs,
                clip.source_span_secs(),
                self.timeline_fps(),
                params,
                &cancel,
                &mut report,
            )?
        };
        self.replace_clip_media(clip_id, &out, true)?;
        Ok(json!({
            "clip": self.clip_json_by_id(clip_id)?,
            "file": out.display().to_string(),
            "detail": {
                "width": info.width,
                "height": info.height,
                "frames": info.frames,
            },
        }))
    }
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_string())
}

fn parse_percent(message: &str) -> Option<f64> {
    message
        .trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .map(|pct| (pct / 100.0).clamp(0.0, 1.0))
}

fn os(s: &str) -> std::ffi::OsString {
    std::ffi::OsString::from(s)
}

fn osp(p: &Path) -> std::ffi::OsString {
    p.as_os_str().to_os_string()
}

/// Run one ffmpeg command to completion, killing it when
/// `cancel` flips (checked while waiting).
fn run_ffmpeg(args: &[std::ffi::OsString], cancel: &AtomicBool) -> Result<(), String> {
    let mut child = std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run ffmpeg: {e}"))?;
    loop {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err);
                }
                let tail: String = err
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                return Err(format!("ffmpeg failed: {}", tail.trim()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(format!("ffmpeg wait failed: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_stem_and_parse_percent() {
        assert_eq!(file_stem(Path::new("/")), "clip");
        assert_eq!(file_stem(Path::new("a/b.mp4")), "b");
        assert_eq!(parse_percent("50%"), Some(0.5));
        assert_eq!(parse_percent(" 25 "), Some(0.25));
        assert_eq!(parse_percent("150%"), Some(1.0));
        assert_eq!(parse_percent("decoding"), None);
        assert_eq!(parse_percent(""), None);
    }

    #[test]
    fn unknown_model_ids_are_explicit() {
        let err = speech_model_ready("nope").unwrap_err();
        assert!(err.contains("unknown speech model 'nope'"), "{err}");
        assert!(err.contains("tiny|base|small|large-v3-turbo"), "{err}");
        let err = ai_model_ready("nope").unwrap_err();
        assert!(err.contains("unknown AI model 'nope'"), "{err}");
        assert_eq!(status_str(strandcut_ai::ModelStatus::Ready), "downloaded");
        assert_eq!(
            status_str(strandcut_ai::ModelStatus::Missing),
            "not_downloaded"
        );
        assert_eq!(
            status_str(strandcut_ai::ModelStatus::Corrupt { actual_bytes: 3 }),
            "corrupt"
        );
    }

    #[test]
    fn run_ffmpeg_honours_preset_cancel() {
        // The cancel flag is checked while waiting, so a
        // flag set before spawn still kills the child and
        // reports cancellation rather than success.
        if std::process::Command::new(strandcut_ai::captions::ffmpeg_binary())
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| !status.success())
            .unwrap_or(true)
        {
            return;
        }
        let cancel = AtomicBool::new(true);
        let err = run_ffmpeg(&[os("-version")], &cancel).unwrap_err();
        assert_eq!(err, "cancelled");
    }
}

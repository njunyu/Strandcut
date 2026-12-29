//! Coverage integration tests for the local-AI MCP tools
//! (ai.rs). Isolation rules:
//!
//! - `STRANDCUT_MODELS_DIR` always points at an empty temp
//!   directory, so no real model is ever read and nothing
//!   can be downloaded (the MCP server never downloads;
//!   these tests also assert the guidance errors say so).
//! - Engine discovery is pointed at fake engine files /
//!   scripts in a temp directory (`STRANDCUT_WHISPER_CLI`,
//!   `STRANDCUT_SHERPA_DIR`, `STRANDCUT_ONNXRUNTIME`), or
//!   at nothing with an empty `PATH` for the
//!   engine-missing paths. The fake sherpa/whisper scripts
//!   implement the real subprocess file contract (write
//!   the WAV/SRT the pipeline expects) so the landing
//!   paths — voiceover track, source swap, subtitle
//!   import — run for real. Model files are sparse files
//!   of the exact catalog size, which is precisely what
//!   the status check verifies.
//! - Env vars are process-global, so every test here
//!   holds one mutex for its whole run.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use common::*;
use serde_json::{json, Value};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 5] = [
    "STRANDCUT_MODELS_DIR",
    "STRANDCUT_WHISPER_CLI",
    "STRANDCUT_SHERPA_DIR",
    "STRANDCUT_ONNXRUNTIME",
    "PATH",
];

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
    dir: PathBuf,
    models: PathBuf,
    engines: PathBuf,
}

impl EnvGuard {
    fn new(tag: &str) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = ENV_VARS
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        let dir = temp_dir(tag);
        let models = dir.join("models");
        let engines = dir.join("engines");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir_all(&engines).unwrap();
        std::env::set_var("STRANDCUT_MODELS_DIR", &models);
        EnvGuard {
            _lock: lock,
            saved,
            dir,
            models,
            engines,
        }
    }

    fn exe_name(name: &str) -> String {
        if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        }
    }

    /// Engine files exist (discovery succeeds) but are not
    /// runnable: the model checks must fire before any
    /// attempt to execute them.
    fn fake_engine_files(&self) {
        let whisper = self.engines.join(Self::exe_name("whisper-cli"));
        std::fs::write(&whisper, b"fake").unwrap();
        for name in [
            "sherpa-onnx-offline-tts",
            "sherpa-onnx-offline-denoiser",
            "sherpa-onnx-offline-source-separation",
        ] {
            std::fs::write(self.engines.join(Self::exe_name(name)), b"fake").unwrap();
        }
        let ort = self.engines.join("libonnxruntime.so");
        std::fs::write(&ort, b"fake").unwrap();
        std::env::set_var("STRANDCUT_WHISPER_CLI", &whisper);
        std::env::set_var("STRANDCUT_SHERPA_DIR", &self.engines);
        std::env::set_var("STRANDCUT_ONNXRUNTIME", &ort);
    }

    /// No engine anywhere discovery looks: env overrides
    /// point at missing files and PATH is an empty dir.
    fn no_engines(&self) {
        std::env::set_var("STRANDCUT_WHISPER_CLI", self.dir.join("no-whisper-cli"));
        std::env::set_var("STRANDCUT_SHERPA_DIR", self.dir.join("no-sherpa"));
        std::env::set_var(
            "STRANDCUT_ONNXRUNTIME",
            self.dir.join("no-libonnxruntime.so"),
        );
        std::env::set_var("PATH", &self.dir);
    }

    /// Sparse file of exactly `size` bytes in the models
    /// dir: status checks verify size, so this reads as a
    /// downloaded model without storing real weights.
    fn place_model_file(&self, relative: &str, size: u64) {
        let path = self.models.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(size).unwrap();
    }

    fn place_speech_model(&self) {
        // ggml-base-q5_1.bin, catalog size.
        self.place_model_file("ggml-base-q5_1.bin", 59_707_625);
    }

    fn place_tts_model(&self) {
        for (name, size) in [
            ("model.int8.onnx", 114_261_456),
            ("voices.bin", 53_790_720),
            ("tokens.txt", 1_111),
            ("lexicon-us-en.txt", 5_956_885),
            ("lexicon-zh.txt", 2_122_145),
            ("date-zh.fst", 59_154),
            ("number-zh.fst", 64_482),
            ("phone-zh.fst", 88_630),
        ] {
            self.place_model_file(&format!("kokoro-int8-multi-lang-v1_1/{name}"), size);
        }
    }

    fn place_denoise_model(&self) {
        self.place_model_file("dpdfnet2_48khz_hr.onnx", 10_596_848);
    }

    fn place_matte_model(&self) {
        self.place_model_file("modnet_quantized.onnx", 6_632_188);
    }

    fn place_upscale_model(&self) {
        self.place_model_file("realesr-general-x4v3.onnx", 4_871_181);
    }

    fn place_separation_models(&self) {
        self.place_model_file(
            "sherpa-onnx-spleeter-2stems-fp16/vocals.fp16.onnx",
            19_681_017,
        );
        self.place_model_file(
            "sherpa-onnx-spleeter-2stems-fp16/accompaniment.fp16.onnx",
            19_681_024,
        );
        self.place_model_file("UVR-MDX-NET-Voc_FT.onnx", 66_762_795);
    }

    /// Install a runnable fake engine script (unix only).
    #[cfg(unix)]
    fn install_script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.engines.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

fn model_status<'a>(status: &'a Value, id: &str) -> &'a str {
    status["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == id)
        .unwrap_or_else(|| panic!("model {id} in {status}"))["status"]
        .as_str()
        .unwrap()
}

#[test]
fn ai_models_status_isolated() {
    let env = EnvGuard::new("ai-status");
    env.fake_engine_files();
    let mut client = Client::new();

    // Empty models dir: everything not_downloaded, fake
    // engines reported available with their paths.
    let status = client.call("ai_models_status", json!({}));
    assert_eq!(status["models_dir"], path_str(&env.models));
    for id in [
        "tiny",
        "base",
        "small",
        "large-v3-turbo",
        "kokoro-int8-multi-lang-v1_1",
        "dpdfnet-48k",
        "modnet",
        "realesr-general-x4v3",
        "spleeter-2stems-fp16",
        "uvr-mdx-net-voc-ft",
    ] {
        assert_eq!(model_status(&status, id), "not_downloaded", "{id}");
    }
    assert_eq!(status["engines"]["whisper_cli"]["available"], true);
    assert_eq!(status["engines"]["sherpa_onnx_tts"]["available"], true);
    assert_eq!(status["engines"]["sherpa_onnx_denoiser"]["available"], true);
    assert_eq!(
        status["engines"]["sherpa_onnx_source_separation"]["available"],
        true
    );
    assert_eq!(status["engines"]["onnxruntime"]["available"], true);
    assert!(status["engines"]["whisper_cli"]["path"]
        .as_str()
        .unwrap()
        .contains("whisper-cli"));

    // Wrong-size files read as corrupt; exact-size sparse
    // files read as downloaded.
    std::fs::write(env.models.join("ggml-tiny-q5_1.bin"), b"short").unwrap();
    std::fs::write(env.models.join("modnet_quantized.onnx"), b"short").unwrap();
    env.place_speech_model();
    env.place_denoise_model();
    let status = client.call("ai_models_status", json!({}));
    assert_eq!(model_status(&status, "tiny"), "corrupt");
    assert_eq!(model_status(&status, "modnet"), "corrupt");
    assert_eq!(model_status(&status, "base"), "downloaded");
    assert_eq!(model_status(&status, "dpdfnet-48k"), "downloaded");
    assert_eq!(model_status(&status, "small"), "not_downloaded");

    // No engines: hints explain placement, models unchanged.
    env.no_engines();
    let status = client.call("ai_models_status", json!({}));
    for engine in [
        "whisper_cli",
        "sherpa_onnx_tts",
        "sherpa_onnx_denoiser",
        "sherpa_onnx_source_separation",
        "onnxruntime",
    ] {
        assert_eq!(status["engines"][engine]["available"], false, "{engine}");
        assert!(
            !status["engines"][engine]["hint"]
                .as_str()
                .unwrap()
                .is_empty(),
            "{engine} hint"
        );
    }
    assert!(status["engines"]["whisper_cli"]["hint"]
        .as_str()
        .unwrap()
        .contains("STRANDCUT_WHISPER_CLI"));
    assert!(status["engines"]["sherpa_onnx_tts"]["hint"]
        .as_str()
        .unwrap()
        .contains("STRANDCUT_SHERPA_DIR"));
    assert!(status["engines"]["onnxruntime"]["hint"]
        .as_str()
        .unwrap()
        .contains("STRANDCUT_ONNXRUNTIME"));
    // vidstab availability depends on the host ffmpeg and
    // is cached per process; only its shape is asserted.
    assert!(status["engines"]["vidstab"]["available"].is_boolean());
}

/// Project with one video, one audio and one image clip,
/// plus a title; returns (client, clip ids by kind).
fn project_with_clips(media: &Media) -> (Client, Value, Value, Value, Value) {
    let mut client = Client::new();
    client.new_project("AI");
    let video =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    let audio_import = client.call(
        "media_import",
        json!({ "path": path_str(&media.audio), "append_clip": false }),
    );
    let audio = client.call(
        "media_add_clip",
        json!({ "media_id": audio_import["media"]["media_id"], "start_secs": 10.0 }),
    );
    let image_import = client.call(
        "media_import",
        json!({ "path": path_str(&media.image), "append_clip": false }),
    );
    let image = client.call(
        "media_add_clip",
        json!({ "media_id": image_import["media"]["media_id"], "start_secs": 20.0, "duration_secs": 2.0 }),
    );
    let title = client.call(
        "title_add",
        json!({ "text": "T", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    (client, video, audio, image, title)
}

#[test]
fn ai_missing_model_guidance_never_downloads() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-missing-model");
    env.fake_engine_files();
    let (mut client, video, _audio, image, _title) = project_with_clips(media);

    // Every model-backed tool refuses with the download
    // command and the never-downloads note; the empty
    // models dir stays empty (nothing was fetched).
    let cases: [(&str, Value, &str); 7] = [
        (
            "ai_auto_captions",
            json!({}),
            "strandcut models download base",
        ),
        (
            "ai_tts_voiceover",
            json!({ "text": "hello", "start_secs": 0.0 }),
            "strandcut models download kokoro-int8-multi-lang-v1_1",
        ),
        (
            "ai_denoise_clip",
            json!({ "clip_id": video["clip_id"] }),
            "strandcut models download dpdfnet-48k",
        ),
        (
            "ai_remove_background",
            json!({ "clip_id": image["clip_id"] }),
            "strandcut models download modnet",
        ),
        (
            "ai_upscale_clip",
            json!({ "clip_id": image["clip_id"] }),
            "strandcut models download realesr-general-x4v3",
        ),
        (
            "ai_separate_clip",
            json!({ "clip_id": video["clip_id"] }),
            "strandcut models download spleeter-2stems-fp16",
        ),
        (
            "ai_separate_clip",
            json!({ "clip_id": video["clip_id"], "tier": "uvr" }),
            "strandcut models download uvr-mdx-net-voc-ft",
        ),
    ];
    for (tool, args, needle) in cases {
        let message = client.expect_tool_err(tool, args, needle);
        assert!(message.contains("not downloaded"), "{tool}: {message}");
        assert!(
            message.contains("MCP never downloads models"),
            "{tool}: {message}"
        );
    }
    // A non-default speech tier names its own download.
    client.expect_tool_err(
        "ai_auto_captions",
        json!({ "model": "small", "language": "zh" }),
        "strandcut models download small",
    );
    assert_eq!(
        std::fs::read_dir(&env.models).unwrap().count(),
        0,
        "no model files appeared"
    );
    // Timeline unchanged by the refusals.
    assert_eq!(all_clips(&client.snapshot()).len(), 4);

    // Corrupt models get the delete + re-download guidance.
    std::fs::write(env.models.join("ggml-base-q5_1.bin"), b"short").unwrap();
    std::fs::write(env.models.join("modnet_quantized.onnx"), b"short").unwrap();
    let message = client.expect_tool_err("ai_auto_captions", json!({}), "corrupt");
    assert!(
        message.contains("strandcut models delete base"),
        "{message}"
    );
    let message = client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": image["clip_id"] }),
        "corrupt",
    );
    assert!(
        message.contains("strandcut models delete modnet"),
        "{message}"
    );
}

#[test]
fn ai_missing_engine_guidance() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-missing-engine");
    // Clips first (media import needs ffprobe on PATH),
    // then hide every engine.
    let (mut client, video, _audio, image, _title) = project_with_clips(media);
    env.no_engines();

    client.expect_tool_err("ai_auto_captions", json!({}), "whisper-cli");
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hello", "start_secs": 0.0 }),
        "sherpa-onnx engine not found",
    );
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": video["clip_id"] }),
        "sherpa-onnx engine not found",
    );
    client.expect_tool_err(
        "ai_separate_clip",
        json!({ "clip_id": video["clip_id"] }),
        "sherpa-onnx engine not found",
    );
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": image["clip_id"] }),
        "ONNX Runtime library (>= 1.17) not found",
    );
    client.expect_tool_err(
        "ai_upscale_clip",
        json!({ "clip_id": image["clip_id"] }),
        "ONNX Runtime library (>= 1.17) not found",
    );
}

#[test]
fn ai_clip_kind_and_lookup_errors() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-kind-errors");
    env.fake_engine_files();
    let (mut client, video, audio, image, title) = project_with_clips(media);
    let subtitle = client.call(
        "subtitle_add",
        json!({ "text": "cue", "start_secs": 0.0, "duration_secs": 1.0 }),
    );

    // Unknown clip ids.
    for tool in [
        "ai_denoise_clip",
        "ai_separate_clip",
        "ai_remove_background",
        "ai_upscale_clip",
        "ai_stabilize_clip",
    ] {
        client.expect_tool_err(tool, json!({ "clip_id": 999_999 }), "timeline_snapshot");
    }
    // Title/subtitle clips have no media source.
    for tool in [
        "ai_denoise_clip",
        "ai_separate_clip",
        "ai_remove_background",
        "ai_upscale_clip",
        "ai_stabilize_clip",
    ] {
        client.expect_tool_err(
            tool,
            json!({ "clip_id": title["clip_id"] }),
            "no media source",
        );
        client.expect_tool_err(
            tool,
            json!({ "clip_id": subtitle["clip_id"] }),
            "no media source",
        );
    }
    // Wrong-kind media clips, refused before engine/model.
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": image["clip_id"] }),
        "denoise needs a video or audio clip",
    );
    client.expect_tool_err(
        "ai_separate_clip",
        json!({ "clip_id": image["clip_id"] }),
        "separation needs a video or audio clip",
    );
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": audio["clip_id"] }),
        "background removal needs a video or image clip",
    );
    client.expect_tool_err(
        "ai_upscale_clip",
        json!({ "clip_id": audio["clip_id"] }),
        "upscale needs a video or image clip",
    );
    client.expect_tool_err(
        "ai_stabilize_clip",
        json!({ "clip_id": audio["clip_id"] }),
        "stabilization needs a video clip",
    );
    client.expect_tool_err(
        "ai_stabilize_clip",
        json!({ "clip_id": image["clip_id"] }),
        "stabilization needs a video clip",
    );
    // Right-kind clips get past the kind check to the
    // model check (video for matte/upscale/stabilize is
    // covered elsewhere; denoise video reaches the model).
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": video["clip_id"], "quality": "fast" }),
        "not downloaded",
    );
    client.expect_tool_err(
        "ai_upscale_clip",
        json!({ "clip_id": video["clip_id"], "scale": "4" }),
        "not downloaded",
    );

    // No project open: captions/TTS say so first.
    let mut fresh = Client::new();
    fresh.expect_tool_err("ai_auto_captions", json!({}), "no project is open");
    fresh.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hi", "start_secs": 0.0 }),
        "no project is open",
    );
}

#[cfg(unix)]
fn install_fake_whisper(env: &EnvGuard) {
    let whisper = env.install_script(
        "whisper-cli",
        "#!/bin/sh\n\
         out=\"\"\n\
         while [ $# -gt 0 ]; do\n\
         \x20 case \"$1\" in -of) out=\"$2\"; shift 2;; *) shift;; esac\n\
         done\n\
         echo 'whisper_print_progress_callback: progress =  50%' >&2\n\
         printf '1\\n00:00:00,000 --> 00:00:01,000\\nrecognized one\\n\\n2\\n00:00:01,500 --> 00:00:02,500\\nrecognized two\\n' > \"$out.srt\"\n\
         echo 'whisper_print_progress_callback: progress = 100%' >&2\n",
    );
    std::env::set_var("STRANDCUT_WHISPER_CLI", whisper);
}

#[cfg(unix)]
fn install_fake_sherpa(env: &EnvGuard, tts_fixture_wav: &Path) {
    env.install_script(
        "sherpa-onnx-offline-tts",
        &format!(
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
             \x20 case \"$arg\" in --output-filename=*) out=\"${{arg#--output-filename=}}\";; esac\n\
             done\n\
             echo 'progress=0.5'\n\
             cp '{}' \"$out\"\n\
             echo 'progress=1.0'\n",
            tts_fixture_wav.display()
        ),
    );
    env.install_script(
        "sherpa-onnx-offline-denoiser",
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
         \x20 case \"$arg\" in\n\
         \x20   --input-wav=*) in=\"${arg#--input-wav=}\";;\n\
         \x20   --output-wav=*) out=\"${arg#--output-wav=}\";;\n\
         \x20 esac\n\
         done\n\
         cp \"$in\" \"$out\"\n",
    );
    env.install_script(
        "sherpa-onnx-offline-source-separation",
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
         \x20 case \"$arg\" in\n\
         \x20   --input-wav=*) in=\"${arg#--input-wav=}\";;\n\
         \x20   --output-vocals-wav=*) v=\"${arg#--output-vocals-wav=}\";;\n\
         \x20   --output-accompaniment-wav=*) a=\"${arg#--output-accompaniment-wav=}\";;\n\
         \x20 esac\n\
         done\n\
         cp \"$in\" \"$v\"; cp \"$in\" \"$a\"\n",
    );
    std::env::set_var("STRANDCUT_SHERPA_DIR", &env.engines);
}

#[cfg(unix)]
#[test]
fn ai_auto_captions_lands_cues() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-captions");
    install_fake_whisper(&env);
    env.place_speech_model();
    let mut client = Client::new();
    client.new_project("Captions");
    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    // Existing cue overlapping the second recognized cue.
    client.call(
        "subtitle_add",
        json!({ "text": "existing", "start_secs": 2.0, "duration_secs": 1.0 }),
    );

    let result = client.call(
        "ai_auto_captions",
        json!({ "model": "base", "language": "en" }),
    );
    assert_eq!(result["recognized_cues"], 2);
    assert_eq!(result["added"], 1);
    assert_eq!(result["skipped_overlapping"], 1);
    assert_eq!(result["model"], "base");
    assert_eq!(result["language"], "en");
    let snapshot = client.snapshot();
    let subtitles = track_by_name(&snapshot, "Subtitles");
    let texts: Vec<&str> = subtitles["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|clip| clip["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["recognized one", "existing"]);

    // Clip-scoped recognition with auto language; the
    // first cue now overlaps, so nothing is added.
    let result = client.call(
        "ai_auto_captions",
        json!({ "clip_id": clip["clip_id"], "language": "auto" }),
    );
    assert_eq!(result["recognized_cues"], 2);
    assert_eq!(result["added"], 0);
    assert_eq!(result["language"], "auto");

    // Unknown clip scope is an explicit error.
    let (_, message) = client.call_err(
        "ai_auto_captions",
        json!({ "clip_id": 999_999, "language": "zh" }),
    );
    assert!(!message.is_empty());
}

#[cfg(unix)]
#[test]
fn ai_tts_voiceover_lands_on_voiceover_track() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-tts");
    install_fake_sherpa(&env, &media.audio);
    env.place_tts_model();
    let mut client = Client::new();
    client.new_project("TTS");

    // Unsaved project: generated file under the data dir
    // (parent of the models dir) in generated/.
    let result = client.call(
        "ai_tts_voiceover",
        json!({ "text": "你好世界", "start_secs": 1.0, "voice_sid": 3, "speed": 1.0 }),
    );
    assert_eq!(result["voice_sid"], 3);
    assert_eq!(result["speed"], 1.0);
    assert_approx(
        result["duration_secs"].as_f64().unwrap(),
        3.0,
        "tts duration",
    );
    let file = result["file"].as_str().unwrap().to_string();
    assert!(Path::new(&file).is_file(), "{file}");
    assert!(
        file.contains("generated"),
        "unsaved project generated dir: {file}"
    );
    let clip = &result["clip"];
    assert_eq!(clip["kind"], "audio");
    assert_eq!(clip["start_secs"], 1.0);
    assert_approx(
        clip["duration_secs"].as_f64().unwrap(),
        3.0,
        "voiceover clip",
    );
    let snapshot = client.snapshot();
    let voiceover = track_by_name(&snapshot, "Voiceover");
    assert_eq!(voiceover["clips"].as_array().unwrap().len(), 1);
    // Voiceover track is created at the bottom.
    let tracks = snapshot["tracks"].as_array().unwrap();
    assert_eq!(tracks.last().unwrap()["name"], "Voiceover");
    assert_eq!(client.info()["dirty"], true);

    // Overlapping voiceover placement is refused with the
    // conflicting clip named; negative position too.
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "again", "start_secs": 2.0 }),
        "would overlap clip",
    );
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "again", "start_secs": -1.0 }),
        "must be finite and >= 0",
    );
    // Parameter validation inside the pipeline.
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "   ", "start_secs": 10.0 }),
        "TTS text is empty",
    );
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hi", "start_secs": 10.0, "voice_sid": 999 }),
        "speaker id",
    );
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hi", "start_secs": 10.0, "speed": 3.0 }),
        "TTS speed",
    );

    // A second, non-overlapping voiceover reuses the track;
    // undo removes it as one step.
    let result = client.call(
        "ai_tts_voiceover",
        json!({ "text": "second line", "start_secs": 5.0, "voice_sid": 58, "speed": 1.5 }),
    );
    assert_eq!(result["clip"]["start_secs"], 5.0);
    assert_eq!(
        track_by_name(&client.snapshot(), "Voiceover")["clips"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    client.call("history_undo", json!({}));
    assert_eq!(
        track_by_name(&client.snapshot(), "Voiceover")["clips"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Saved project: generated media beside the project.
    let project_path = env.dir.join("saved.strandcut.json");
    client.call("project_save", json!({ "path": path_str(&project_path) }));
    let result = client.call(
        "ai_tts_voiceover",
        json!({ "text": "saved project line", "start_secs": 10.0 }),
    );
    let file = result["file"].as_str().unwrap();
    assert!(
        file.contains("saved.strandcut-media"),
        "saved project generated dir: {file}"
    );
}

#[cfg(unix)]
#[test]
fn ai_denoise_swaps_source_for_video_and_audio() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-denoise");
    install_fake_sherpa(&env, &media.audio);
    env.place_denoise_model();
    let (mut client, video, audio, _image, _title) = project_with_clips(media);
    let original_media_id = video["media_id"].as_u64().unwrap();

    // Video clip: denoised audio muxed back into an MP4,
    // source swapped, original library entry kept.
    let result = client.call(
        "ai_denoise_clip",
        json!({ "clip_id": video["clip_id"], "strength": 60.0 }),
    );
    assert_eq!(result["strength"], 60.0);
    let file = result["file"].as_str().unwrap().to_string();
    assert!(file.ends_with(".mp4"), "{file}");
    assert!(file.contains("denoised"), "{file}");
    assert!(Path::new(&file).is_file());
    assert_ne!(
        result["clip"]["media_id"].as_u64().unwrap(),
        original_media_id
    );
    assert_eq!(result["clip"]["kind"], "video");
    let list = client.call("media_list", json!({}));
    assert!(
        list["media"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["media_id"].as_u64() == Some(original_media_id)),
        "original library entry kept"
    );
    // Undo restores the original source.
    client.call("history_undo", json!({}));
    let snapshot = client.snapshot();
    assert_eq!(
        clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap())["media_id"],
        original_media_id
    );
    client.call("history_redo", json!({}));

    // Audio clip: denoised WAV replaces the source.
    let result = client.call("ai_denoise_clip", json!({ "clip_id": audio["clip_id"] }));
    assert_eq!(result["strength"], 80.0, "default strength");
    let file = result["file"].as_str().unwrap();
    assert!(file.ends_with(".wav"), "{file}");
    assert_eq!(result["clip"]["kind"], "audio");
}

#[cfg(unix)]
#[test]
fn ai_separate_lands_stems_mutes_and_undoes() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-separate");
    install_fake_sherpa(&env, &media.audio);
    env.place_separation_models();
    let (mut client, video, audio, _image, _title) = project_with_clips(media);

    // Default tier + mute: stems land aligned on new
    // Vocals (above) / Accompaniment tracks, original muted.
    let result = client.call("ai_separate_clip", json!({ "clip_id": video["clip_id"] }));
    assert_eq!(result["tier"], "spleeter");
    assert_eq!(result["muted_original"], true);
    for key in ["vocals_clip", "accompaniment_clip"] {
        assert_eq!(result[key]["kind"], "audio", "{key}");
        assert_eq!(result[key]["start_secs"], video["start_secs"], "{key}");
        assert_eq!(
            result[key]["duration_secs"], video["duration_secs"],
            "{key}"
        );
    }
    assert!(result["vocals_clip"]["name"]
        .as_str()
        .unwrap()
        .ends_with(" vocals"));
    assert!(Path::new(result["vocals_file"].as_str().unwrap()).is_file());
    assert!(Path::new(result["accompaniment_file"].as_str().unwrap()).is_file());
    let snapshot = client.snapshot();
    let track_names: Vec<&str> = snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let vocals_at = track_names.iter().position(|n| *n == "Vocals").unwrap();
    let acc_at = track_names
        .iter()
        .position(|n| *n == "Accompaniment")
        .unwrap();
    assert!(
        vocals_at < acc_at,
        "vocals above accompaniment: {track_names:?}"
    );
    let original = clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap());
    assert_eq!(original["p1"]["volume"], 0.0, "original muted: {original}");

    // Re-separating the same range overlaps the stems:
    // explicit error, nothing changes.
    client.expect_tool_err(
        "ai_separate_clip",
        json!({ "clip_id": video["clip_id"] }),
        "would overlap clip",
    );

    // One undo removes both stems and un-mutes.
    client.call("history_undo", json!({}));
    let snapshot = client.snapshot();
    assert_eq!(
        track_by_name(&snapshot, "Vocals")["clips"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let original = clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap());
    assert!(
        original["p1"].get("volume").is_none(),
        "un-muted: {original}"
    );
    client.call("history_redo", json!({}));

    // UVR tier without muting, on the audio clip.
    let result = client.call(
        "ai_separate_clip",
        json!({ "clip_id": audio["clip_id"], "tier": "uvr", "mute_original": false }),
    );
    assert_eq!(result["tier"], "uvr");
    assert_eq!(result["muted_original"], false);
    assert_eq!(result["vocals_clip"]["start_secs"], audio["start_secs"]);
    let snapshot = client.snapshot();
    let original = clip_by_id(&snapshot, audio["clip_id"].as_u64().unwrap());
    assert!(
        original["p1"].get("volume").is_none(),
        "not muted: {original}"
    );
    assert_eq!(
        track_by_name(&snapshot, "Vocals")["clips"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn ai_matte_upscale_with_unloadable_runtime_error_explicitly() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-ort");
    env.fake_engine_files();
    env.place_matte_model();
    env.place_upscale_model();
    let (mut client, video, _audio, image, _title) = project_with_clips(media);

    // Models are "downloaded" (exact size) and a runtime
    // file exists, but it is not a real ONNX Runtime: the
    // tools must fail explicitly, never silently pass the
    // clip through unprocessed, and leave the clip alone.
    // ort panics on an unloadable library; strandcut-ai
    // converts that into an explicit tool error.
    for (tool, args) in [
        (
            "ai_remove_background",
            json!({ "clip_id": image["clip_id"], "quality": "quality" }),
        ),
        (
            "ai_remove_background",
            json!({ "clip_id": video["clip_id"], "quality": "balanced" }),
        ),
        (
            "ai_upscale_clip",
            json!({ "clip_id": image["clip_id"], "scale": "2" }),
        ),
        (
            "ai_upscale_clip",
            json!({ "clip_id": video["clip_id"], "scale": "4" }),
        ),
    ] {
        let (code, message) = client.call_err(tool, args);
        assert_eq!(code, None, "{tool} tool error, not protocol: {message}");
        assert!(
            message.contains("cannot load ONNX Runtime"),
            "{tool}: {message}"
        );
    }
    // The session survives the failing tool.
    assert_eq!(client.info()["name"], "AI");
    let snapshot = client.snapshot();
    assert_eq!(
        clip_by_id(&snapshot, image["clip_id"].as_u64().unwrap())["media_id"],
        image["media_id"]
    );
    assert_eq!(
        clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap())["media_id"],
        video["media_id"]
    );
}

#[test]
fn ai_stabilize_real_or_explicit_missing() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-stabilize");
    env.fake_engine_files();
    let (mut client, video, _audio, _image, _title) = project_with_clips(media);
    // Shorten the segment so a real vidstab run is quick.
    client.call(
        "clip_trim",
        json!({ "clip_id": video["clip_id"], "duration_secs": 1.0 }),
    );

    for (strength, mode) in [(50.0, "crop"), (80.0, "black")] {
        let response = client.call_raw(
            "ai_stabilize_clip",
            json!({ "clip_id": video["clip_id"], "strength": strength, "mode": mode }),
        );
        assert!(response.get("error").is_none(), "{response}");
        let result = &response["result"];
        if result["isError"] == true {
            // Host ffmpeg without libvidstab: explicit
            // guidance, no silent pass-through.
            let message = result["structuredContent"]["error"].as_str().unwrap();
            assert!(message.contains("vidstab"), "{message}");
            return;
        }
        let structured = &result["structuredContent"];
        let file = structured["file"].as_str().unwrap();
        assert!(file.contains("stabilized"), "{file}");
        assert!(Path::new(file).is_file());
        assert_eq!(structured["detail"]["width"], 320);
        assert_eq!(structured["detail"]["height"], 240);
        assert!(structured["detail"]["frames"].as_u64().unwrap() > 0);
        assert_eq!(structured["clip"]["kind"], "video");
        assert_ne!(structured["clip"]["media_id"], video["media_id"]);
    }
}

#[cfg(unix)]
#[test]
fn ai_tts_cancellation_via_progress_checkpoint() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-cancel");
    // Slow fake engine: reports progress, then sleeps far
    // longer than the test is willing to wait. The queued
    // cancellation must kill it at the progress checkpoint.
    // `exec` so the sleeper IS the child process: killing
    // it closes the pipes (a grandchild would hold them).
    env.install_script(
        "sherpa-onnx-offline-tts",
        "#!/bin/sh\necho 'progress=0.5'\nexec sleep 30\n",
    );
    std::env::set_var("STRANDCUT_SHERPA_DIR", &env.engines);
    env.place_tts_model();
    let _ = media;

    let mut server = strandcut_mcp::Server::new();
    let mut pending = std::collections::VecDeque::new();
    let mut out = Vec::new();
    server.handle_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        &mut |m| out.push(m),
        None,
        &mut pending,
    );
    server.handle_line(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"project_new","arguments":{"name":"Cancel"}}}"#,
        &mut |m| out.push(m),
        None,
        &mut pending,
    );
    assert_eq!(out.len(), 2);

    // Queue the cancellation (and a ping behind it) before
    // the long call starts, as a client would mid-call.
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    sender
        .send(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#
                .to_string(),
        )
        .unwrap();
    sender
        .send(r#"{"jsonrpc":"2.0","id":100,"method":"ping"}"#.to_string())
        .unwrap();

    let started = std::time::Instant::now();
    let mut out = Vec::new();
    server.handle_line(
        r#"{"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"ai_tts_voiceover","arguments":{"text":"hello","start_secs":0.0},"_meta":{"progressToken":"p"}}}"#,
        &mut |m| out.push(m),
        Some(&receiver),
        &mut pending,
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "cancellation interrupted the engine: {:?}",
        started.elapsed()
    );
    let response = out.last().unwrap();
    assert_eq!(response["id"], 99);
    assert_eq!(response["result"]["isError"], true, "{response}");
    let message = response["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap();
    assert!(message.contains("cancel"), "{message}");
    // The queued ping was preserved for the main loop.
    assert_eq!(pending.len(), 1);
    let line = pending.pop_front().unwrap();
    let mut out = Vec::new();
    server.handle_line(&line, &mut |m| out.push(m), None, &mut pending);
    assert_eq!(out[0]["id"], 100);
    assert_eq!(out[0]["result"], json!({}));
}

#[cfg(unix)]
#[test]
fn ai_denoise_clip_without_audio_fails_explicitly() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("ai-denoise-silent");
    install_fake_sherpa(&env, &media.audio);
    env.place_denoise_model();
    // Silent video (no audio stream): extraction must fail
    // with guidance instead of producing a silent swap.
    let silent = env.dir.join("silent.mp4");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            silent.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let mut client = Client::new();
    client.new_project("Silent");
    // Save first so generated media lands in the temp dir.
    client.call(
        "project_save",
        json!({ "path": path_str(&env.dir.join("silent.strandcut.json")) }),
    );
    let clip = client.call("media_import", json!({ "path": path_str(&silent) }))["clip"].clone();
    assert_eq!(clip["kind"], "video");
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": clip["clip_id"] }),
        "no usable audio",
    );
    // Clip source unchanged.
    let snapshot = client.snapshot();
    assert_eq!(
        clip_by_id(&snapshot, clip["clip_id"].as_u64().unwrap())["media_id"],
        clip["media_id"]
    );
}

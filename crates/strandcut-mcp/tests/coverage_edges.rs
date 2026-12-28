//! Edge/error-branch integration tests for the MCP
//! session (state.rs / ai.rs / lib.rs): filesystem fault
//! injection (parent is a file, target is a directory),
//! crafted project files (no tracks, Titles-only, missing
//! media, stale `next_id`), missing per-user data
//! directory, blocked generated-media directory, fake
//! engine failures, and cancellation/progress behaviour
//! through the real JSON-RPC entry point.
//!
//! Isolation mirrors coverage_ai.rs: models/engines live
//! in a temp dir, model files are sparse exact-size
//! files, fake engines are scripts implementing the real
//! subprocess contract, nothing is ever downloaded, and
//! every test holds one mutex because env vars are
//! process-global.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use common::*;
use serde_json::{json, Value};
use strandcut_mcp::{McpState, NullProgress, Progress};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 10] = [
    "STRANDCUT_MODELS_DIR",
    "STRANDCUT_WHISPER_CLI",
    "STRANDCUT_SHERPA_DIR",
    "STRANDCUT_ONNXRUNTIME",
    "STRANDCUT_FFMPEG",
    "HOME",
    "XDG_DATA_HOME",
    "APPDATA",
    "USERPROFILE",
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
        std::env::set_var("STRANDCUT_WHISPER_CLI", dir.join("no-whisper-cli"));
        std::env::set_var("STRANDCUT_SHERPA_DIR", dir.join("no-sherpa"));
        std::env::set_var("STRANDCUT_ONNXRUNTIME", dir.join("no-libonnxruntime.so"));
        std::env::remove_var("STRANDCUT_FFMPEG");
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
    /// runnable libraries/binaries.
    fn fake_engine_files(&self) {
        let whisper = self.engines.join(Self::exe_name("whisper-cli"));
        std::fs::write(&whisper, b"fake").unwrap();
        for name in ["sherpa-onnx-offline-tts", "sherpa-onnx-offline-denoiser"] {
            std::fs::write(self.engines.join(Self::exe_name(name)), b"fake").unwrap();
        }
        let ort = self.engines.join("libonnxruntime.so");
        std::fs::write(&ort, b"fake").unwrap();
        std::env::set_var("STRANDCUT_WHISPER_CLI", &whisper);
        std::env::set_var("STRANDCUT_SHERPA_DIR", &self.engines);
        std::env::set_var("STRANDCUT_ONNXRUNTIME", &ort);
    }

    /// No per-user data directory anywhere models_dir()
    /// looks, and no models-dir override.
    fn no_data_dir(&self) {
        for name in [
            "STRANDCUT_MODELS_DIR",
            "HOME",
            "XDG_DATA_HOME",
            "APPDATA",
            "USERPROFILE",
        ] {
            std::env::remove_var(name);
        }
    }

    fn place_sparse(&self, relative: &str, size: u64) {
        let path = self.models.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(size).unwrap();
    }

    #[cfg(unix)] // only unix fake-engine tests use it; dead on Windows
    fn place_speech_model(&self, id: &str) {
        let model = strandcut_ai::speech_model(id).unwrap();
        self.place_sparse(model.file_name, model.size_bytes);
    }

    fn place_ai_model(&self, id: &str) {
        let model = strandcut_ai::ai_model(id).unwrap();
        for file in model.files {
            self.place_sparse(file.file_name, file.size_bytes);
        }
    }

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
         printf '1\\n00:00:00,000 --> 00:00:01,000\\nrecognized one\\n' > \"$out.srt\"\n\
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
    std::env::set_var("STRANDCUT_SHERPA_DIR", &env.engines);
}

/// 48 kHz mono WAV: what denoise extraction produces and
/// the denoiser input check requires.
#[cfg(unix)]
fn make_wav_48k(dir: &Path) -> PathBuf {
    let path = dir.join("tone48.wav");
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-ar",
            "48000",
            "-ac",
            "1",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

/// Write a crafted project file and return its path.
fn write_project(dir: &Path, name: &str, project: Value) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, project.to_string()).unwrap();
    path
}

/// One timeline (id 1) with the given tracks/media.
fn crafted_project(tracks: Value, media: Value, next_id: u64) -> Value {
    json!({
        "format_version": 1,
        "name": "Crafted",
        "media": media,
        "timelines": [{
            "id": 1,
            "name": "Timeline",
            "width": 320,
            "height": 240,
            "fps": 30.0,
            "tracks": tracks,
        }],
        "active_timeline_id": 1,
        "next_id": next_id,
    })
}

fn open_crafted(client: &mut Client, path: &Path) {
    client.call(
        "project_open",
        json!({ "path": path_str(path), "discard_changes": true }),
    );
}

/// Project with one video clip and one image clip.
fn project_with_video_and_image(media: &Media) -> (Client, Value, Value) {
    let mut client = Client::new();
    client.new_project("Edges");
    let video =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    let image_import = client.call(
        "media_import",
        json!({ "path": path_str(&media.image), "append_clip": false }),
    );
    let image = client.call(
        "media_add_clip",
        json!({ "media_id": image_import["media"]["media_id"], "start_secs": 10.0, "duration_secs": 2.0 }),
    );
    (client, video, image)
}

/// Send one tools/call (id 99, with a progress token)
/// while `queued` lines are already waiting on the input
/// channel, as a client pipelining mid-call would.
#[cfg(unix)] // only unix fake-engine tests use it; dead on Windows
fn call_queued(
    client: &mut Client,
    name: &str,
    arguments: Value,
    queued: Vec<String>,
) -> (Vec<Value>, VecDeque<String>) {
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    for line in queued {
        sender.send(line).unwrap();
    }
    drop(sender);
    let line = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
            "_meta": { "progressToken": "p" },
        },
    })
    .to_string();
    let mut out = Vec::new();
    let mut pending = VecDeque::new();
    client
        .server
        .handle_line(&line, &mut |m| out.push(m), Some(&receiver), &mut pending);
    (out, pending)
}

#[cfg(unix)] // only unix fake-engine tests use it; dead on Windows
fn cancel_line(request_id: u64) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": request_id },
    })
    .to_string()
}

/// The id-99 response from a queued call, asserting it is
/// a tool error whose message contains `needle`.
#[cfg(unix)] // only unix fake-engine tests use it; dead on Windows
fn expect_queued_tool_err(out: &[Value], needle: &str) -> String {
    let response = out
        .iter()
        .find(|message| message["id"] == 99)
        .unwrap_or_else(|| panic!("response id 99 in {out:?}"));
    assert_eq!(response["result"]["isError"], true, "{response}");
    let message = response["result"]["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        message.contains(needle),
        "error should contain {needle:?}: {message}"
    );
    message
}

#[test]
fn direct_state_and_style_edges() {
    let _env = EnvGuard::new("direct");
    // NullProgress is the documented test sink.
    let mut progress = NullProgress;
    progress.report(Some(0.25), "working");
    assert!(!progress.cancelled());

    // Direct state API with no project open.
    let mut state = McpState::new();
    assert!(state.clip_json_by_id(1).unwrap_err().contains("no project"));
    assert!(state
        .media_import(Path::new("/nonexistent.mp4"), true)
        .unwrap_err()
        .contains("no project"));
    assert!(state.undo().unwrap_err().contains("no project"));
    assert!(state.redo().unwrap_err().contains("no project"));

    // Unknown clip id names the recovery tool.
    state.project_new("Direct", true).unwrap();
    let err = state.clip_json_by_id(999).unwrap_err();
    assert!(err.contains("timeline_snapshot"), "{err}");

    // Center alignment/anchor round-trip through title_add.
    let mut client = Client::new();
    client.new_project("Style");
    let title = client.call(
        "title_add",
        json!({
            "text": "Centered",
            "start_secs": 0.0,
            "duration_secs": 1.0,
            "style": { "align": "center", "anchor": "center" },
        }),
    );
    assert_eq!(title["text_style"]["align"], "center");
    assert_eq!(title["text_style"]["anchor"], "center");
}

#[test]
fn save_and_subtitle_export_filesystem_errors() {
    let env = EnvGuard::new("fs-errors");
    let mut client = Client::new();
    client.new_project("FS");
    client.call(
        "subtitle_add",
        json!({ "text": "cue", "start_secs": 0.0, "duration_secs": 1.0 }),
    );

    // Parent path is a regular file: cannot create it.
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    client.expect_tool_err(
        "project_save",
        json!({ "path": path_str(&blocker.join("x.strandcut.json")) }),
        "cannot create",
    );
    client.expect_tool_err(
        "subtitles_export",
        json!({ "path": path_str(&blocker.join("x.srt")) }),
        "cannot create",
    );

    // Target is an existing directory (overwrite allowed):
    // the atomic save / write itself fails explicitly.
    let target_dir = env.dir.join("a-directory");
    std::fs::create_dir_all(&target_dir).unwrap();
    let (_, message) = client.call_err(
        "project_save",
        json!({ "path": path_str(&target_dir), "overwrite": true }),
    );
    assert!(!message.is_empty());
    client.expect_tool_err(
        "subtitles_export",
        json!({ "path": path_str(&target_dir), "format": "srt", "overwrite": true }),
        "cannot write",
    );
    // Still dirty after the failed saves.
    assert_eq!(client.info()["dirty"], true);

    // Save for real, delete the file, then save elsewhere:
    // the same-file check falls back to absolute spelling.
    let first = env.dir.join("first.strandcut.json");
    client.call("project_save", json!({ "path": path_str(&first) }));
    assert_eq!(client.info()["dirty"], false);
    std::fs::remove_file(&first).unwrap();
    let second = env.dir.join("second.strandcut.json");
    client.call("project_save", json!({ "path": path_str(&second) }));
    assert!(second.is_file());
    // Saving again to the current path needs no overwrite.
    client.call("project_save", json!({}));
}

#[test]
fn open_broken_project_preserves_session() {
    let env = EnvGuard::new("broken-open");
    let mut client = Client::new();
    client.new_project("Keep Me");
    client.call(
        "title_add",
        json!({ "text": "T", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    client.call(
        "project_save",
        json!({ "path": path_str(&env.dir.join("keep.strandcut.json")) }),
    );

    // No active timeline, and an active id that does not
    // exist: both are rejected and the open session (name,
    // clips, path) is untouched.
    let timeline = json!({
        "id": 1, "name": "T", "width": 320, "height": 240, "fps": 30.0, "tracks": [],
    });
    for (name, project) in [
        (
            "no-active.strandcut.json",
            json!({ "name": "Broken", "timelines": [timeline.clone()] }),
        ),
        (
            "missing-active.strandcut.json",
            json!({
                "name": "Broken",
                "timelines": [timeline],
                "active_timeline_id": 999,
            }),
        ),
    ] {
        let path = write_project(&env.dir, name, project);
        client.expect_tool_err(
            "project_open",
            json!({ "path": path_str(&path), "discard_changes": true }),
            "active timeline",
        );
        assert_eq!(client.info()["name"], "Keep Me");
        assert_eq!(all_clips(&client.snapshot()).len(), 1);
        // The launch-argument path rejects it too.
        let err = McpState::open_initial(&path).err().unwrap();
        assert!(err.contains("active timeline"), "{err}");
        // And serve_stdio fails fast instead of serving a
        // half-open session.
        let err = strandcut_mcp::serve_stdio(Some(&path)).unwrap_err();
        assert!(err.contains("active timeline"), "{err}");
    }
}

#[test]
fn crafted_project_media_and_track_edges() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("crafted");
    let mut client = Client::new();

    // No tracks at all: appending an import fails after
    // registering the media item, which stays listed.
    let path = write_project(
        &env.dir,
        "no-tracks.strandcut.json",
        crafted_project(json!([]), json!([]), 100),
    );
    open_crafted(&mut client, &path);
    client.expect_tool_err(
        "media_import",
        json!({ "path": path_str(&media.video) }),
        "timeline has no tracks",
    );
    let list = client.call("media_list", json!({}));
    assert_eq!(list["media"].as_array().unwrap().len(), 1);

    // Only a Titles track: the default-track search falls
    // back to it and is then refused explicitly.
    let path = write_project(
        &env.dir,
        "titles-only.strandcut.json",
        crafted_project(
            json!([{ "id": 2, "name": "Titles", "clips": [] }]),
            json!([{
                "id": 50, "path": "nowhere.mp4", "kind": "video",
                "duration_secs": 4.0, "width": 320, "height": 240,
            }]),
            100,
        ),
    );
    open_crafted(&mut client, &path);
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": 50 }),
        "cannot go on the Titles track",
    );

    // Media without a duration cannot be placed by
    // default, but an explicit duration works.
    let path = write_project(
        &env.dir,
        "no-duration.strandcut.json",
        crafted_project(
            json!([{ "id": 2, "name": "V1", "clips": [] }]),
            json!([{ "id": 50, "path": "/", "kind": "video" }]),
            100,
        ),
    );
    open_crafted(&mut client, &path);
    // A root media path displays as the fallback name.
    let list = client.call("media_list", json!({}));
    assert_eq!(list["media"][0]["name"], "clip");
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": 50 }),
        "could not determine duration",
    );
    let clip = client.call(
        "media_add_clip",
        json!({ "media_id": 50, "duration_secs": 2.0 }),
    );
    assert_eq!(clip["duration_secs"], 2.0);
    assert_eq!(clip["name"], "clip");

    // Clip referencing a media item that does not exist.
    let path = write_project(
        &env.dir,
        "missing-media.strandcut.json",
        crafted_project(
            json!([{
                "id": 2, "name": "V1",
                "clips": [{
                    "id": 10, "kind": "video", "media_id": 999, "name": "ghost",
                    "start_secs": 0.0, "duration_secs": 2.0,
                }],
            }]),
            json!([]),
            100,
        ),
    );
    open_crafted(&mut client, &path);
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": 10 }),
        "media item 999 not found",
    );
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": 10 }),
        "media item 999 not found",
    );
}

#[test]
fn subtitles_import_duplicate_id_is_explicit() {
    let env = EnvGuard::new("dup-subs");
    // Stale next_id collides with the existing subtitle
    // clip id: the batch import must fail and roll back.
    let path = write_project(
        &env.dir,
        "dup.strandcut.json",
        crafted_project(
            json!([
                {
                    "id": 2, "name": "Subtitles",
                    "clips": [{
                        "id": 20, "kind": "subtitle", "name": "old",
                        "start_secs": 10.0, "duration_secs": 1.0, "text": "old",
                    }],
                },
                { "id": 3, "name": "V1", "clips": [] },
            ]),
            json!([]),
            20,
        ),
    );
    let mut client = Client::new();
    open_crafted(&mut client, &path);
    let srt = env.dir.join("cues.srt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nnew cue\n").unwrap();
    client.expect_tool_err(
        "subtitles_import",
        json!({ "path": path_str(&srt) }),
        "already exists",
    );
    let snapshot = client.snapshot();
    assert_eq!(
        track_by_name(&snapshot, "Subtitles")["clips"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn relative_stored_media_and_generated_dir_stem() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("relative");
    install_fake_sherpa(&env, &media.audio);
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");

    // Media beside the project file is stored relative.
    let copied = env.dir.join("clip.mp4");
    std::fs::copy(&media.video, &copied).unwrap();
    let mut client = Client::new();
    client.new_project("Relative");
    client.call(
        "project_save",
        json!({ "path": path_str(&env.dir.join("proj.strandcut.json")) }),
    );
    let imported = client.call(
        "media_import",
        json!({ "path": path_str(&copied), "append_clip": false }),
    );
    assert_eq!(imported["media"]["path"], "clip.mp4");

    // A project file without the .strandcut.json suffix
    // still gets a <stem>.strandcut-media generated dir.
    client.call(
        "project_save",
        json!({ "path": path_str(&env.dir.join("plain.json")) }),
    );
    let result = client.call(
        "ai_tts_voiceover",
        json!({ "text": "hello", "start_secs": 0.0 }),
    );
    let file = result["file"].as_str().unwrap();
    assert!(file.contains("plain.strandcut-media"), "{file}");
    assert!(Path::new(file).is_file());
}

#[test]
fn no_data_directory_errors() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("no-data-dir");
    env.fake_engine_files();
    let (mut client, video, image) = project_with_video_and_image(media);

    env.no_data_dir();
    // Unsaved projects generate into the temp fallback.
    let mut fresh = Client::new();
    fresh.new_project("Unsaved");
    assert_eq!(
        fresh.server.state_mut().generated_media_dir(),
        std::env::temp_dir().join("strandcut-generated")
    );

    let needle = "no per-user data directory";
    client.expect_tool_err("ai_models_status", json!({}), needle);
    client.expect_tool_err("ai_auto_captions", json!({}), needle);
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hello", "start_secs": 0.0 }),
        needle,
    );
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": video["clip_id"] }),
        needle,
    );
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": image["clip_id"] }),
        needle,
    );
    client.expect_tool_err(
        "ai_upscale_clip",
        json!({ "clip_id": image["clip_id"] }),
        needle,
    );
}

#[test]
fn generated_dir_blocked_errors() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("gen-blocked");
    env.fake_engine_files();
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");
    env.place_ai_model("dpdfnet-48k");
    env.place_ai_model("modnet");
    env.place_ai_model("realesr-general-x4v3");
    let (mut client, video, image) = project_with_video_and_image(media);
    client.call(
        "project_save",
        json!({ "path": path_str(&env.dir.join("gen.strandcut.json")) }),
    );
    // The generated-media directory path is a regular file.
    std::fs::write(env.dir.join("gen.strandcut-media"), b"blocker").unwrap();

    let needle = "cannot create";
    client.expect_tool_err(
        "ai_tts_voiceover",
        json!({ "text": "hello", "start_secs": 20.0 }),
        needle,
    );
    client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": video["clip_id"] }),
        needle,
    );
    client.expect_tool_err(
        "ai_remove_background",
        json!({ "clip_id": image["clip_id"] }),
        needle,
    );
    client.expect_tool_err(
        "ai_upscale_clip",
        json!({ "clip_id": image["clip_id"] }),
        needle,
    );
    // Stabilize needs no model; with vidstab present it
    // hits the same blocked directory, without it the
    // explicit vidstab guidance fires first.
    let (_, message) = client.call_err("ai_stabilize_clip", json!({ "clip_id": video["clip_id"] }));
    assert!(
        message.contains("cannot create") || message.contains("vidstab"),
        "{message}"
    );
    // Nothing landed on the timeline.
    assert_eq!(all_clips(&client.snapshot()).len(), 2);
}

#[cfg(unix)]
#[test]
fn ai_engine_failure_edges() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("engine-fail");
    install_fake_sherpa(&env, &media.audio);
    env.place_ai_model("dpdfnet-48k");
    let (mut client, video, _image) = project_with_video_and_image(media);
    let original_media_id = video["media_id"].clone();

    // Denoiser engine exits nonzero: explicit failure,
    // clip source unchanged.
    env.install_script(
        "sherpa-onnx-offline-denoiser",
        "#!/bin/sh\necho denoiser-boom >&2\nexit 1\n",
    );
    let (_, message) = client.call_err("ai_denoise_clip", json!({ "clip_id": video["clip_id"] }));
    assert!(message.contains("denoiser-boom"), "{message}");

    // Denoiser succeeds but the mux ffmpeg fails.
    install_fake_sherpa(&env, &media.audio);
    let wav48 = make_wav_48k(&env.dir);
    let fake_ffmpeg = env.install_script(
        "fake-ffmpeg",
        &format!(
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
             \x20 if [ \"$arg\" = \"-map\" ]; then echo mux-boom >&2; exit 1; fi\n\
             done\n\
             for last; do :; done\n\
             cp '{}' \"$last\"\n",
            wav48.display()
        ),
    );
    std::env::set_var("STRANDCUT_FFMPEG", &fake_ffmpeg);
    let (_, message) = client.call_err("ai_denoise_clip", json!({ "clip_id": video["clip_id"] }));
    assert!(message.contains("mux-boom"), "{message}");

    // ffmpeg cannot even be spawned for extraction.
    std::env::set_var("STRANDCUT_FFMPEG", env.dir.join("no-ffmpeg"));
    let message = client.expect_tool_err(
        "ai_denoise_clip",
        json!({ "clip_id": video["clip_id"] }),
        "cannot run ffmpeg",
    );
    assert!(message.contains("no usable audio"), "{message}");
    std::env::remove_var("STRANDCUT_FFMPEG");

    let snapshot = client.snapshot();
    assert_eq!(
        clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap())["media_id"],
        original_media_id
    );
}

#[cfg(unix)]
#[test]
fn stabilize_segment_failure_is_explicit() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("stab-fail");
    let (mut client, video, _image) = project_with_video_and_image(media);
    // Fake ffmpeg that advertises vidstab filters (so the
    // availability check passes) but fails every pass.
    let fake_ffmpeg = env.install_script(
        "fake-ffmpeg",
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
         \x20 if [ \"$arg\" = \"-filters\" ]; then\n\
         \x20   echo ' .. vidstabdetect V->V x'\n\
         \x20   echo ' .. vidstabtransform V->V x'\n\
         \x20   exit 0\n\
         \x20 fi\n\
         done\n\
         echo detect-boom >&2\n\
         exit 1\n",
    );
    std::env::set_var("STRANDCUT_FFMPEG", &fake_ffmpeg);
    let (_, message) = client.call_err("ai_stabilize_clip", json!({ "clip_id": video["clip_id"] }));
    assert!(
        message.contains("detect-boom") || message.contains("vidstab"),
        "{message}"
    );
    std::env::remove_var("STRANDCUT_FFMPEG");
}

#[cfg(unix)]
#[test]
fn captions_import_failure_is_explicit() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("captions-dup");
    install_fake_whisper(&env);
    env.place_speech_model("base");
    // Stale next_id collides with the existing subtitle
    // clip: recognition succeeds, landing the cues fails.
    let path = write_project(
        &env.dir,
        "captions.strandcut.json",
        crafted_project(
            json!([
                {
                    "id": 2, "name": "Subtitles",
                    "clips": [{
                        "id": 20, "kind": "subtitle", "name": "old",
                        "start_secs": 10.0, "duration_secs": 1.0, "text": "old",
                    }],
                },
                {
                    "id": 3, "name": "V1",
                    "clips": [{
                        "id": 10, "kind": "video", "media_id": 50, "name": "clip",
                        "start_secs": 0.0, "duration_secs": 4.0,
                    }],
                },
            ]),
            json!([{
                "id": 50, "path": path_str(&media.video), "kind": "video",
                "duration_secs": 4.0, "width": 320, "height": 240,
            }]),
            20,
        ),
    );
    let mut client = Client::new();
    open_crafted(&mut client, &path);
    client.expect_tool_err("ai_auto_captions", json!({}), "already exists");
}

#[cfg(unix)]
#[test]
fn tts_progress_notifications_are_monotonic() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("tts-progress");
    // Engine reports 50%, then backwards to 40%, then 100%:
    // the client must only see monotonic progress.
    env.install_script(
        "sherpa-onnx-offline-tts",
        &format!(
            "#!/bin/sh\n\
             for arg in \"$@\"; do\n\
             \x20 case \"$arg\" in --output-filename=*) out=\"${{arg#--output-filename=}}\";; esac\n\
             done\n\
             echo 'progress=0.5'\n\
             echo 'progress=0.4'\n\
             cp '{}' \"$out\"\n\
             echo 'progress=1.0'\n",
            media.audio.display()
        ),
    );
    std::env::set_var("STRANDCUT_SHERPA_DIR", &env.engines);
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");
    let mut client = Client::new();
    client.new_project("Progress");
    let (out, pending) = call_queued(
        &mut client,
        "ai_tts_voiceover",
        json!({ "text": "hello", "start_secs": 0.0 }),
        Vec::new(),
    );
    assert!(pending.is_empty());
    let fractions: Vec<f64> = out
        .iter()
        .filter(|message| message["method"] == "notifications/progress")
        .map(|message| message["params"]["progress"].as_f64().unwrap())
        .collect();
    assert_eq!(fractions, [0.5, 1.0], "{out:?}");
    let response = out.iter().find(|message| message["id"] == 99).unwrap();
    assert_eq!(response["result"]["isError"], false, "{response}");
}

#[cfg(unix)]
#[test]
fn cancellation_at_ai_phase_boundaries() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("cancel-edges");
    // Fake ONNX Runtime file for matte/upscale discovery,
    // runnable fake whisper/sherpa scripts on top.
    env.fake_engine_files();
    install_fake_whisper(&env);
    install_fake_sherpa(&env, &media.audio);
    env.place_speech_model("base");
    env.place_ai_model("dpdfnet-48k");
    env.place_ai_model("modnet");
    env.place_ai_model("realesr-general-x4v3");
    let (mut client, video, image) = project_with_video_and_image(media);
    let video_id = video["clip_id"].clone();
    let image_id = image["clip_id"].clone();

    // Captions: malformed line + another request's cancel
    // are preserved in the pending queue; this request's
    // cancel (and the disconnect behind it) stops the run
    // at the first progress checkpoint.
    let (out, pending) = call_queued(
        &mut client,
        "ai_auto_captions",
        json!({}),
        vec![
            "this is not json".to_string(),
            cancel_line(8),
            cancel_line(99),
        ],
    );
    expect_queued_tool_err(&out, "cancel");
    assert_eq!(pending.len(), 2, "{pending:?}");
    assert_eq!(pending[0], "this is not json");

    // Denoise with the cancel already queued: extraction
    // must not run at all.
    let (out, _) = call_queued(
        &mut client,
        "ai_denoise_clip",
        json!({ "clip_id": video_id }),
        vec![cancel_line(99)],
    );
    let message = expect_queued_tool_err(&out, "cancel");
    assert_eq!(message, "cancelled");

    // Matte/upscale/stabilize poll cancellation in their
    // progress report closures.
    for (tool, clip_id) in [
        ("ai_remove_background", &image_id),
        ("ai_upscale_clip", &image_id),
        ("ai_stabilize_clip", &video_id),
    ] {
        let (out, _) = call_queued(
            &mut client,
            tool,
            json!({ "clip_id": clip_id }),
            vec![cancel_line(99)],
        );
        let response = out.iter().find(|message| message["id"] == 99).unwrap();
        assert_eq!(response["result"]["isError"], true, "{tool}: {response}");
        let message = response["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap();
        assert!(
            message.contains("cancel") || message.contains("vidstab"),
            "{tool}: {message}"
        );
    }
    // Session still healthy after the cancellations.
    assert_eq!(client.info()["name"], "Edges");
}

#[cfg(unix)]
#[test]
fn denoise_cancel_during_extraction() {
    let Some(media) = media() else { return };
    let env = EnvGuard::new("denoise-delayed-cancel");
    install_fake_sherpa(&env, &media.audio);
    env.place_ai_model("dpdfnet-48k");
    let (mut client, video, _image) = project_with_video_and_image(media);
    // Extraction takes long enough for the cancel to land
    // mid-phase; it is picked up at the denoise checkpoint.
    let wav48 = make_wav_48k(&env.dir);
    let fake_ffmpeg = env.install_script(
        "slow-ffmpeg",
        &format!(
            "#!/bin/sh\n\
             for last; do :; done\n\
             sleep 1\n\
             cp '{}' \"$last\"\n",
            wav48.display()
        ),
    );
    std::env::set_var("STRANDCUT_FFMPEG", &fake_ffmpeg);

    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let _ = sender.send(cancel_line(99));
    });
    let line = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {
            "name": "ai_denoise_clip",
            "arguments": { "clip_id": video["clip_id"] },
            "_meta": { "progressToken": "p" },
        },
    })
    .to_string();
    let mut out = Vec::new();
    let mut pending = VecDeque::new();
    client
        .server
        .handle_line(&line, &mut |m| out.push(m), Some(&receiver), &mut pending);
    canceller.join().unwrap();
    std::env::remove_var("STRANDCUT_FFMPEG");
    expect_queued_tool_err(&out, "cancel");
}

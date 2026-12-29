//! Coverage tests for the CLI command surface beyond
//! `cli_commands.rs`: AI success paths with fake engines
//! (whisper-cli / sherpa scripts implementing the real
//! subprocess file contract, sparse exact-size model files
//! in an isolated `STRANDCUT_MODELS_DIR`), model
//! download/delete state handling, export flag matrix, and
//! argument-validation errors for every subcommand.
//!
//! Hermetic rules: model/engine env vars always point into
//! a temp dir, downloads are only exercised where they fail
//! before any network access (models dir is a regular file,
//! so `create_dir_all` errors first — the catalog URLs are
//! hard-coded official hosts and not injectable), and every
//! test holds one mutex because env vars (and `PATH`) are
//! process-global.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 7] = [
    "STRANDCUT_MODELS_DIR",
    "STRANDCUT_WHISPER_CLI",
    "STRANDCUT_SHERPA_DIR",
    "STRANDCUT_ONNXRUNTIME",
    "STRANDCUT_FFMPEG",
    "STRANDCUT_FFPROBE",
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
        // Engine overrides point at missing files by default
        // so a host-installed engine can never leak in; PATH
        // stays real (ffmpeg/ffprobe discovery needs it)
        // unless a test explicitly empties it.
        std::env::set_var("STRANDCUT_WHISPER_CLI", dir.join("no-whisper-cli"));
        std::env::set_var("STRANDCUT_SHERPA_DIR", dir.join("no-sherpa"));
        std::env::set_var("STRANDCUT_ONNXRUNTIME", dir.join("no-libonnxruntime.so"));
        std::env::remove_var("STRANDCUT_FFMPEG");
        std::env::remove_var("STRANDCUT_FFPROBE");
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

    fn no_engines(&self) {
        std::env::set_var("STRANDCUT_WHISPER_CLI", self.dir.join("no-whisper-cli"));
        std::env::set_var("STRANDCUT_SHERPA_DIR", self.dir.join("no-sherpa"));
        std::env::set_var(
            "STRANDCUT_ONNXRUNTIME",
            self.dir.join("no-libonnxruntime.so"),
        );
        std::env::set_var("PATH", &self.dir);
    }

    /// Sparse exact-size file: the status check verifies
    /// size, so this reads as a downloaded model.
    fn place_sparse(&self, relative: &str, size: u64) {
        let path = self.models.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(size).unwrap();
    }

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
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn run(parts: &[&str]) -> Result<(), String> {
    strandcut_cli::run(&args(parts))
}

fn run_err(parts: &[&str], needle: &str) -> String {
    let err = run(parts).unwrap_err();
    assert!(
        err.contains(needle),
        "expected error containing {needle:?}, got {err:?} for {parts:?}"
    );
    err
}

fn s(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-cli-cov-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ffmpeg(ffmpeg_args: &[&str], output: &Path) {
    let result = Command::new("ffmpeg")
        .args(ffmpeg_args)
        .arg(output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "ffmpeg {ffmpeg_args:?} -> {}: {}",
        output.display(),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 2s 320x240 video with a sine audio track.
fn make_video(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-shortest",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
        &path,
    );
    path
}

/// 2s silent video (no audio stream).
fn make_silent_video(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
        &path,
    );
    path
}

fn make_wav(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-ar",
            "48000",
            "-ac",
            "1",
        ],
        &path,
    );
    path
}

fn make_png(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=64x48",
            "-frames:v",
            "1",
        ],
        &path,
    );
    path
}

fn media_clip(
    id: u64,
    media_id: u64,
    kind: strandcut_core::ClipKind,
    start: f64,
    duration: f64,
) -> strandcut_core::Clip {
    strandcut_core::Clip {
        id,
        kind,
        media_id: Some(media_id),
        name: format!("clip-{id}"),
        start_secs: start,
        duration_secs: duration,
        source_in_secs: 0.0,
        text: None,
        text_style: None,
        opacity: 1.0,
        p1: Default::default(),
    }
}

/// Project with one video clip (id 100) on Track 1,
/// optionally a Titles track on top; 320x240 canvas.
fn project_with_video(dir: &Path, video: &Path, with_titles: bool) -> PathBuf {
    let mut project = strandcut_core::Project::new("cov");
    project.timelines[0].width = 320;
    project.timelines[0].height = 240;
    project.media.push(strandcut_core::MediaItem {
        id: 900,
        path: s(video),
        kind: strandcut_core::MediaKind::Video,
        duration_secs: Some(2.0),
        width: Some(320),
        height: Some(240),
    });
    project.timelines[0].tracks[0].clips.push(media_clip(
        100,
        900,
        strandcut_core::ClipKind::Video,
        0.0,
        2.0,
    ));
    if with_titles {
        let mut titles = strandcut_core::Track::new(901, "Titles");
        titles.clips.push(strandcut_core::Clip {
            id: 101,
            kind: strandcut_core::ClipKind::Text,
            media_id: None,
            name: "Title".into(),
            start_secs: 0.0,
            duration_secs: 1.0,
            source_in_secs: 0.0,
            text: Some("Title".into()),
            text_style: Some(strandcut_core::TextStyle::default()),
            opacity: 1.0,
            p1: Default::default(),
        });
        project.timelines[0].tracks.insert(0, titles);
    }
    project.next_id = 1000;
    let path = dir.join("project.strandcut.json");
    strandcut_core::save_project_atomic(&project, &path).unwrap();
    path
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
fn install_fake_sherpa(env: &EnvGuard, fixture_wav: &Path) {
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
            fixture_wav.display()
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

#[test]
fn mcp_and_misc_argument_errors() {
    let env = EnvGuard::new("misc");
    // mcp: too many args, and a missing project errors
    // before stdio serving starts.
    run_err(
        &["mcp", "a.strandcut.json", "extra"],
        "usage: strandcut mcp",
    );
    let missing = env.dir.join("missing.strandcut.json");
    assert!(run(&["mcp", &s(&missing)]).is_err());
    // new without a name defaults; unwritable target errors.
    let project = env.dir.join("plain.strandcut.json");
    run(&["new", &s(&project)]).unwrap();
    let loaded = strandcut_core::load_project(&project).unwrap();
    assert_eq!(loaded.name, "Untitled");
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(run(&["new", &s(&blocker.join("x.strandcut.json")), "X"]).is_err());
    // diagnostics to an unwritable path errors.
    assert!(run(&["diagnostics", &s(&blocker.join("diag.txt"))]).is_err());
    // info over a project with a second timeline.
    let mut two = strandcut_core::Project::new("two");
    let timeline_id = two.alloc_id();
    two.timelines.push(strandcut_core::Timeline::new(
        timeline_id,
        "Second",
        1280,
        720,
        25.0,
    ));
    let two_path = env.dir.join("two.strandcut.json");
    strandcut_core::save_project_atomic(&two, &two_path).unwrap();
    run(&["info", &s(&two_path)]).unwrap();
}

#[test]
fn probe_audio_and_image_branches() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("probe");
    let wav = make_wav(&env.dir, "tone.wav");
    run(&["probe", &s(&wav)]).unwrap();
    let png = make_png(&env.dir, "still.png");
    run(&["probe", &s(&png)]).unwrap();
    let info = strandcut_media::probe_file(&wav).unwrap();
    assert!(info.has_audio && !info.has_video);
    assert!((info.duration_secs.unwrap() - 2.0).abs() < 0.1);
}

#[cfg(unix)]
#[test]
fn captions_success_insert_srt_and_overlap_skip() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("captions");
    install_fake_whisper(&env);
    env.place_speech_model("base");
    let video = make_video(&env.dir, "clip.mp4");
    // Titles on top: the Subtitles track is created below it.
    let project = project_with_video(&env.dir, &video, true);
    let srt = env.dir.join("out.srt");
    run(&[
        "captions",
        &s(&project),
        "--model",
        "base",
        "--language",
        "en",
        "--srt",
        &s(&srt),
    ])
    .unwrap();
    let srt_text = std::fs::read_to_string(&srt).unwrap();
    assert!(srt_text.contains("recognized one"), "{srt_text}");
    assert!(srt_text.contains("recognized two"), "{srt_text}");
    let loaded = strandcut_core::load_project(&project).unwrap();
    let names: Vec<&str> = loaded.timelines[0]
        .tracks
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(names, ["Titles", "Subtitles", "Track 1"]);
    let subtitles = &loaded.timelines[0].tracks[1];
    assert_eq!(subtitles.clips.len(), 2);
    assert_eq!(subtitles.clips[0].text.as_deref(), Some("recognized one"));
    assert_eq!(subtitles.clips[0].start_secs, 0.0);
    assert_eq!(subtitles.clips[0].duration_secs, 1.0);
    assert_eq!(subtitles.clips[1].start_secs, 1.5);

    // Re-run clip-scoped: both cues overlap existing ones,
    // so nothing is added (project file still rewritten).
    run(&[
        "captions",
        &s(&project),
        "--clip",
        "100",
        "--language",
        "zh",
    ])
    .unwrap();
    let loaded = strandcut_core::load_project(&project).unwrap();
    assert_eq!(loaded.timelines[0].tracks[1].clips.len(), 2);

    // --srt-only with an SRT path writes the file and does
    // not touch the project; without a path it prints.
    let srt2 = env.dir.join("only.srt");
    run(&["captions", &s(&project), "--srt-only", "--srt", &s(&srt2)]).unwrap();
    assert!(std::fs::read_to_string(&srt2)
        .unwrap()
        .contains("recognized two"));
    run(&["captions", &s(&project), "--srt-only"]).unwrap();
    // SRT write to an unwritable path is an explicit error.
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    run_err(
        &[
            "captions",
            &s(&project),
            "--srt-only",
            "--srt",
            &s(&blocker.join("x.srt")),
        ],
        "cannot write",
    );

    // No Titles track: Subtitles is created on top.
    let plain_dir = env.dir.join("plain");
    std::fs::create_dir_all(&plain_dir).unwrap();
    let plain = project_with_video(&plain_dir, &video, false);
    run(&["captions", &s(&plain)]).unwrap();
    let loaded = strandcut_core::load_project(&plain).unwrap();
    assert_eq!(loaded.timelines[0].tracks[0].name, "Subtitles");
    assert_eq!(loaded.timelines[0].tracks[0].clips.len(), 2);
}

#[test]
fn captions_argument_and_model_errors() {
    let env = EnvGuard::new("captions-err");
    run_err(&["captions"], "usage: strandcut captions");
    let project = env.dir.join("p.strandcut.json");
    run(&["new", &s(&project), "P"]).unwrap();
    run_err(
        &["captions", &s(&project), "--bogus"],
        "unknown captions flag",
    );
    run_err(
        &["captions", &s(&project), "--model"],
        "--model needs a value",
    );
    run_err(
        &["captions", &s(&project), "--language"],
        "--language needs a value",
    );
    run_err(
        &["captions", &s(&project), "--clip"],
        "--clip needs a value",
    );
    run_err(&["captions", &s(&project), "--srt"], "--srt needs a value");
    run_err(
        &["captions", &s(&project), "--model", "huge"],
        "unknown --model 'huge'",
    );
    run_err(
        &["captions", &s(&project), "--language", "fr"],
        "unknown --language 'fr'",
    );
    run_err(
        &["captions", &s(&project), "--clip", "abc"],
        "--clip 'abc' is not a clip id",
    );
    // Missing model without --download: explicit guidance,
    // nothing fetched.
    let err = run_err(&["captions", &s(&project)], "is not downloaded");
    assert!(err.contains("--download"), "{err}");
    assert_eq!(std::fs::read_dir(&env.models).unwrap().count(), 0);
    // Corrupt (wrong-size) model: same explicit refusal.
    let model = strandcut_ai::speech_model("base").unwrap();
    std::fs::write(env.models.join(model.file_name), b"short").unwrap();
    run_err(&["captions", &s(&project)], "is not downloaded");
    // --download with the models dir as a regular file
    // fails in create_dir_all, before any network access
    // (catalog URLs are hard-coded, not injectable).
    let file_dir = env.dir.join("models-file");
    std::fs::write(&file_dir, b"x").unwrap();
    std::env::set_var("STRANDCUT_MODELS_DIR", &file_dir);
    run_err(
        &["captions", &s(&project), "--download"],
        "cannot create models dir",
    );
    std::env::set_var("STRANDCUT_MODELS_DIR", &env.models);
    // Ready model but no whisper engine anywhere.
    env.place_speech_model("base");
    env.no_engines();
    let err = run(&["captions", &s(&project)]).unwrap_err();
    assert!(err.contains("whisper"), "{err}");
    // Ready model, missing project file.
    let missing = env.dir.join("missing.strandcut.json");
    assert!(run(&["captions", &s(&missing)]).is_err());
    // Project without an active timeline.
    let mut orphan = strandcut_core::Project::new("orphan");
    orphan.active_timeline_id = None;
    let orphan_path = env.dir.join("orphan.strandcut.json");
    strandcut_core::save_project_atomic(&orphan, &orphan_path).unwrap();
    assert!(run(&["captions", &s(&orphan_path)]).is_err());
}

#[cfg(unix)]
#[test]
fn captions_whisper_failure_is_explicit() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("captions-fail");
    let whisper = env.install_script(
        "whisper-cli",
        "#!/bin/sh\necho 'model exploded' >&2\nexit 3\n",
    );
    std::env::set_var("STRANDCUT_WHISPER_CLI", whisper);
    env.place_speech_model("tiny");
    let video = make_video(&env.dir, "clip.mp4");
    let project = project_with_video(&env.dir, &video, false);
    let err = run(&["captions", &s(&project), "--model", "tiny"]).unwrap_err();
    assert!(!err.is_empty());
    // Project untouched: no Subtitles track was created.
    let loaded = strandcut_core::load_project(&project).unwrap();
    assert_eq!(loaded.timelines[0].tracks.len(), 1);
}

#[test]
fn models_list_download_ready_and_delete() {
    let env = EnvGuard::new("models");
    // Mixed states: base ready, tiny corrupt, modnet ready.
    env.place_speech_model("base");
    let tiny = strandcut_ai::speech_model("tiny").unwrap();
    std::fs::write(env.models.join(tiny.file_name), b"short").unwrap();
    env.place_ai_model("modnet");
    env.fake_engine_files();
    run(&["models"]).unwrap();
    run(&["models", "list"]).unwrap();
    // No engines anywhere: list still succeeds, reporting
    // NOT FOUND lines.
    env.no_engines();
    run(&["models", "list"]).unwrap();
    env.fake_engine_files();

    // Download of an already-ready AI model is a no-network
    // success (ensure_ai_model short-circuits).
    run(&["models", "download", "modnet"]).unwrap();
    // Unknown ids and missing delete id are explicit.
    run_err(&["models", "download", "nope"], "unknown model 'nope'");
    run_err(&["models", "delete"], "usage: strandcut models delete");
    run_err(&["models", "delete", "nope"], "unknown model 'nope'");
    run_err(&["models", "frobnicate"], "unknown models command");

    // Speech download cannot be pointed at a local server
    // (hard-coded official URL); with the models dir as a
    // regular file it fails before any network access.
    // Same for the default-id download and an AI download
    // that is not ready yet.
    let file_dir = env.dir.join("models-file");
    std::fs::write(&file_dir, b"x").unwrap();
    std::env::set_var("STRANDCUT_MODELS_DIR", &file_dir);
    run_err(&["models", "download", "tiny"], "cannot create models dir");
    run_err(&["models", "download"], "cannot create models dir");
    run_err(
        &["models", "download", "dpdfnet-48k"],
        "cannot create models dir",
    );
    std::env::set_var("STRANDCUT_MODELS_DIR", &env.models);

    // Delete removes the model file and any .part; deleting
    // a missing model is fine.
    let base = strandcut_ai::speech_model("base").unwrap();
    let part = env.models.join(format!("{}.part", base.file_name));
    std::fs::write(&part, b"partial").unwrap();
    run(&["models", "delete", "base"]).unwrap();
    assert!(!env.models.join(base.file_name).exists());
    assert!(!part.exists());
    run(&["models", "delete", "base"]).unwrap();
    // AI model delete removes every catalog file.
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");
    run(&["models", "delete", "kokoro-int8-multi-lang-v1_1"]).unwrap();
    let kokoro = strandcut_ai::ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
    for file in kokoro.files {
        assert!(
            !env.models.join(file.file_name).exists(),
            "{}",
            file.file_name
        );
    }
    run(&["models", "delete", "modnet"]).unwrap();
    assert_eq!(
        strandcut_ai::ai_model_status(&env.models, strandcut_ai::ai_model("modnet").unwrap()),
        strandcut_ai::ModelStatus::Missing
    );
}

#[cfg(unix)]
#[test]
fn tts_and_denoise_success_with_fake_sherpa() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("sherpa");
    let fixture = make_wav(&env.dir, "fixture.wav");
    install_fake_sherpa(&env, &fixture);
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");
    env.place_ai_model("dpdfnet-48k");

    let out = env.dir.join("voice.wav");
    run(&[
        "tts",
        "你好世界",
        &s(&out),
        "--voice",
        "58",
        "--speed",
        "1.5",
    ])
    .unwrap();
    let info = strandcut_ai::wav_info(&out).unwrap();
    assert_eq!(info.sample_rate, 48_000);
    assert!((info.duration_secs - 2.0).abs() < 0.05);
    // Default voice/speed.
    let out2 = env.dir.join("voice2.wav");
    run(&["tts", "hello", &s(&out2)]).unwrap();
    assert!(out2.is_file());

    // Denoise a video (audio extracted first) and a WAV.
    let video = make_video(&env.dir, "clip.mp4");
    let denoised = env.dir.join("denoised.wav");
    run(&["denoise", &s(&video), &s(&denoised), "--strength", "60"]).unwrap();
    let info = strandcut_ai::wav_info(&denoised).unwrap();
    assert_eq!(info.sample_rate, 48_000);
    assert!((info.duration_secs - 2.0).abs() < 0.1);
    let denoised2 = env.dir.join("denoised2.wav");
    run(&["denoise", &s(&fixture), &s(&denoised2)]).unwrap();
    assert!(denoised2.is_file());
}

#[test]
fn tts_and_denoise_argument_and_input_errors() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("sherpa-err");
    env.place_ai_model("kokoro-int8-multi-lang-v1_1");
    env.place_ai_model("dpdfnet-48k");
    env.fake_engine_files();
    let out = env.dir.join("out.wav");
    run_err(&["tts"], "usage: strandcut tts");
    run_err(&["tts", "hello"], "usage: strandcut tts");
    run_err(&["tts", "hello", &s(&out), "--bogus"], "unknown tts flag");
    run_err(
        &["tts", "hello", &s(&out), "--voice"],
        "--voice needs a value",
    );
    run_err(
        &["tts", "hello", &s(&out), "--speed"],
        "--speed needs a value",
    );
    run_err(
        &["tts", "hello", &s(&out), "--voice", "abc"],
        "--voice 'abc' is not a speaker id",
    );
    run_err(
        &["tts", "hello", &s(&out), "--speed", "fast"],
        "--speed 'fast' is not a number",
    );
    // Pipeline validation (model ready, engine file present
    // but never executed for these).
    run_err(&["tts", "   ", &s(&out)], "TTS text is empty");
    run_err(&["tts", "hello", &s(&out), "--voice", "999"], "speaker id");
    run_err(&["tts", "hello", &s(&out), "--speed", "3"], "TTS speed");
    // --download with an unusable models dir fails before
    // the network (ensure_ai_model download branch).
    let file_dir = env.dir.join("models-file");
    std::fs::write(&file_dir, b"x").unwrap();
    std::env::set_var("STRANDCUT_MODELS_DIR", &file_dir);
    run_err(
        &["tts", "hello", &s(&out), "--download"],
        "cannot create models dir",
    );
    std::env::set_var("STRANDCUT_MODELS_DIR", &env.models);

    run_err(&["denoise"], "usage: strandcut denoise");
    run_err(&["denoise", "in.wav"], "usage: strandcut denoise");
    run_err(
        &["denoise", "in.wav", &s(&out), "--bogus"],
        "unknown denoise flag",
    );
    run_err(
        &["denoise", "in.wav", &s(&out), "--strength"],
        "--strength needs a value",
    );
    run_err(
        &["denoise", "in.wav", &s(&out), "--strength", "loud"],
        "--strength 'loud' is not a number",
    );
    // Silent video: ffmpeg extraction fails explicitly.
    let silent = make_silent_video(&env.dir, "silent.mp4");
    run_err(&["denoise", &s(&silent), &s(&out)], "no usable audio");
    // Missing input file: same explicit extraction error.
    run_err(
        &["denoise", &s(&env.dir.join("missing.wav")), &s(&out)],
        "no usable audio",
    );
    // Non-finite strength reaches the pipeline validation
    // after extraction of a real WAV.
    let wav = make_wav(&env.dir, "tone.wav");
    run_err(
        &["denoise", &s(&wav), &s(&out), "--strength", "NaN"],
        "denoise strength",
    );
}

#[cfg(unix)]
#[test]
fn separate_success_both_tiers_with_fake_sherpa() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("separate");
    let fixture = make_wav(&env.dir, "fixture.wav");
    install_fake_sherpa(&env, &fixture);
    env.place_ai_model("spleeter-2stems-fp16");
    env.place_ai_model("uvr-mdx-net-voc-ft");
    // Default tier (spleeter) on a video: audio extracted
    // to 44.1 kHz stereo first.
    let video = make_video(&env.dir, "clip.mp4");
    let vocals = env.dir.join("vocals.wav");
    let acc = env.dir.join("acc.wav");
    run(&["separate", &s(&video), &s(&vocals), &s(&acc)]).unwrap();
    for stem in [&vocals, &acc] {
        let info = strandcut_ai::wav_info(stem).unwrap();
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.channels, 2);
        assert!((info.duration_secs - 2.0).abs() < 0.1);
    }
    // UVR tier on a mono WAV (duplicated to stereo).
    let vocals2 = env.dir.join("vocals2.wav");
    let acc2 = env.dir.join("acc2.wav");
    run(&[
        "separate",
        &s(&fixture),
        &s(&vocals2),
        &s(&acc2),
        "--tier",
        "uvr",
    ])
    .unwrap();
    assert!(vocals2.is_file() && acc2.is_file());
    // models list/download/delete know the new ids.
    run(&["models", "list"]).unwrap();
    run(&["models", "delete", "spleeter-2stems-fp16"]).unwrap();
    assert_eq!(
        strandcut_ai::ai_model_status(
            &env.models,
            strandcut_ai::ai_model("spleeter-2stems-fp16").unwrap()
        ),
        strandcut_ai::ModelStatus::Missing
    );
    // Without --download a missing tier model is explicit.
    run_err(
        &["separate", &s(&fixture), &s(&vocals), &s(&acc)],
        "is not downloaded; re-run with --download",
    );
}

#[test]
fn separate_argument_and_input_errors() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("separate-err");
    env.place_ai_model("spleeter-2stems-fp16");
    env.place_ai_model("uvr-mdx-net-voc-ft");
    env.fake_engine_files();
    let vocals = env.dir.join("v.wav");
    let acc = env.dir.join("a.wav");
    run_err(&["separate"], "usage: strandcut separate");
    run_err(&["separate", "in.wav"], "usage: strandcut separate");
    run_err(
        &["separate", "in.wav", &s(&vocals)],
        "usage: strandcut separate",
    );
    run_err(
        &["separate", "in.wav", &s(&vocals), &s(&acc), "--bogus"],
        "unknown separate flag",
    );
    run_err(
        &["separate", "in.wav", &s(&vocals), &s(&acc), "--tier"],
        "--tier needs a value",
    );
    run_err(
        &[
            "separate",
            "in.wav",
            &s(&vocals),
            &s(&acc),
            "--tier",
            "demucs",
        ],
        "unknown --tier 'demucs' (spleeter|uvr)",
    );
    let silent = make_silent_video(&env.dir, "silent.mp4");
    run_err(
        &["separate", &s(&silent), &s(&vocals), &s(&acc)],
        "no usable audio",
    );
    run_err(
        &[
            "separate",
            &s(&env.dir.join("missing.wav")),
            &s(&vocals),
            &s(&acc),
        ],
        "no usable audio",
    );
    // Unknown model id lists the separation models too.
    run_err(
        &["models", "download", "nope"],
        "spleeter-2stems-fp16|uvr-mdx-net-voc-ft",
    );
}

#[test]
fn matte_and_upscale_validation_and_engine_errors() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("ort");
    env.place_ai_model("modnet");
    env.place_ai_model("realesr-general-x4v3");
    env.fake_engine_files();
    let png = make_png(&env.dir, "still.png");
    let video = make_video(&env.dir, "clip.mp4");
    let wav = make_wav(&env.dir, "tone.wav");
    let out_png = env.dir.join("out.png");

    run_err(&["matte"], "usage: strandcut matte");
    run_err(&["matte", &s(&png)], "usage: strandcut matte");
    run_err(
        &["matte", &s(&png), &s(&out_png), "--bogus"],
        "unknown matte flag",
    );
    run_err(
        &["matte", &s(&png), &s(&out_png), "--quality"],
        "--quality needs a value",
    );
    run_err(
        &["matte", &s(&png), &s(&out_png), "--quality", "ultra"],
        "unknown --quality 'ultra'",
    );
    for flag in ["--start", "--duration", "--fps"] {
        run_err(
            &["matte", &s(&png), &s(&out_png), flag, "soon"],
            &format!("{flag} is not a number"),
        );
        run_err(
            &["matte", &s(&png), &s(&out_png), flag],
            &format!("{flag} needs a value"),
        );
    }
    run_err(&["upscale"], "usage: strandcut upscale");
    run_err(&["upscale", &s(&png)], "usage: strandcut upscale");
    run_err(
        &["upscale", &s(&png), &s(&out_png), "--bogus"],
        "unknown upscale flag",
    );
    run_err(
        &["upscale", &s(&png), &s(&out_png), "--scale"],
        "--scale needs a value",
    );
    run_err(
        &["upscale", &s(&png), &s(&out_png), "--scale", "3"],
        "unknown --scale '3'",
    );
    for flag in ["--start", "--duration", "--fps"] {
        run_err(
            &["upscale", &s(&png), &s(&out_png), flag, "soon"],
            &format!("{flag} is not a number"),
        );
    }

    // Audio input is refused by kind for both commands.
    run_err(
        &["matte", &s(&wav), &s(&out_png)],
        "matte needs an image or video input",
    );
    run_err(
        &["upscale", &s(&wav), &s(&out_png)],
        "upscale needs an image or video input",
    );
    // Missing input: probe error.
    assert!(run(&["matte", &s(&env.dir.join("missing.png")), &s(&out_png)]).is_err());
    assert!(run(&["upscale", &s(&env.dir.join("missing.mp4")), &s(&out_png)]).is_err());

    // Image and video inputs with ready models but an
    // unloadable ONNX Runtime: explicit engine error, no
    // silent pass-through output. (Real inference needs a
    // real runtime + weights, which tests never download.)
    for quality in ["fast", "balanced", "quality"] {
        let err = run(&["matte", &s(&png), &s(&out_png), "--quality", quality]).unwrap_err();
        assert!(err.contains("ONNX Runtime"), "{quality}: {err}");
    }
    let out_webm = env.dir.join("out.webm");
    let err = run(&[
        "matte",
        &s(&video),
        &s(&out_webm),
        "--start",
        "0.5",
        "--duration",
        "1",
        "--fps",
        "10",
    ])
    .unwrap_err();
    assert!(err.contains("ONNX Runtime"), "{err}");
    assert!(!out_webm.exists());
    for scale in ["2", "4"] {
        let err = run(&["upscale", &s(&png), &s(&out_png), "--scale", scale]).unwrap_err();
        assert!(err.contains("ONNX Runtime"), "{scale}: {err}");
    }
    let out_mp4 = env.dir.join("up.mp4");
    let err = run(&[
        "upscale",
        &s(&video),
        &s(&out_mp4),
        "--scale",
        "4",
        "--start",
        "0",
        "--duration",
        "1",
        "--fps",
        "10",
    ])
    .unwrap_err();
    assert!(err.contains("ONNX Runtime"), "{err}");
    assert!(!out_mp4.exists());
}

#[test]
fn stabilize_real_vidstab_and_errors() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("stabilize");
    let video = make_video(&env.dir, "clip.mp4");
    let wav = make_wav(&env.dir, "tone.wav");
    let out = env.dir.join("stable.mp4");

    run_err(&["stabilize"], "usage: strandcut stabilize");
    run_err(&["stabilize", &s(&video)], "usage: strandcut stabilize");
    run_err(
        &["stabilize", &s(&video), &s(&out), "--bogus"],
        "unknown stabilize flag",
    );
    run_err(
        &["stabilize", &s(&video), &s(&out), "--mode"],
        "--mode needs a value",
    );
    run_err(
        &["stabilize", &s(&video), &s(&out), "--mode", "zoom"],
        "unknown --mode 'zoom'",
    );
    for flag in ["--strength", "--start", "--duration", "--fps"] {
        run_err(
            &["stabilize", &s(&video), &s(&out), flag, "soon"],
            &format!("{flag} is not a number"),
        );
        run_err(
            &["stabilize", &s(&video), &s(&out), flag],
            &format!("{flag} needs a value"),
        );
    }
    run_err(
        &["stabilize", &s(&wav), &s(&out)],
        "stabilize needs a video input",
    );
    assert!(run(&["stabilize", &s(&env.dir.join("missing.mp4")), &s(&out)]).is_err());

    // Real vidstab two-pass on the small clip when the host
    // ffmpeg has libvidstab; otherwise the explicit
    // missing-filter guidance (never a silent copy).
    for (strength, mode) in [("50", "crop"), ("80", "black")] {
        let result = run(&[
            "stabilize",
            &s(&video),
            &s(&out),
            "--strength",
            strength,
            "--mode",
            mode,
            "--start",
            "0",
            "--duration",
            "1",
            "--fps",
            "10",
        ]);
        match result {
            Ok(()) => {
                let info = strandcut_media::probe_file(&out).unwrap();
                assert_eq!((info.width, info.height), (Some(320), Some(240)));
                assert!(info.duration_secs.unwrap() > 0.5);
            }
            Err(err) => assert!(err.contains("vidstab"), "{err}"),
        }
    }
    // Defaults (strength/mode/start/duration/fps inferred).
    match run(&["stabilize", &s(&video), &s(&out)]) {
        Ok(()) => assert!(out.is_file()),
        Err(err) => assert!(err.contains("vidstab"), "{err}"),
    }
}

#[test]
fn export_flag_matrix_and_errors() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("export");
    let video = make_video(&env.dir, "clip.mp4");
    let project_path = project_with_video(&env.dir, &video, false);
    // Add a subtitle cue so subtitle modes have content.
    let mut project = strandcut_core::load_project(&project_path).unwrap();
    let mut subtitles = strandcut_core::Track::new(902, "Subtitles");
    subtitles.clips.push(strandcut_core::Clip {
        id: 102,
        kind: strandcut_core::ClipKind::Subtitle,
        media_id: None,
        name: "cue".into(),
        start_secs: 0.0,
        duration_secs: 1.0,
        source_in_secs: 0.0,
        text: Some("hello subs".into()),
        text_style: Some(strandcut_core::TextStyle::subtitle_default()),
        opacity: 1.0,
        p1: Default::default(),
    });
    project.timelines[0].tracks.insert(0, subtitles);
    strandcut_core::save_project_atomic(&project, &project_path).unwrap();
    let p = s(&project_path);

    // Every flag at once, embed subtitles, no audio.
    let out = env.dir.join("all.mp4");
    run(&[
        "export",
        &p,
        &s(&out),
        "--no-audio",
        "--resolution",
        "720p",
        "--fps",
        "24",
        "--crf",
        "28",
        "--encoder",
        "software",
        "--codec",
        "h264",
        "--subtitles",
        "embed",
        "--audio-bitrate",
        "96",
    ])
    .unwrap();
    let info = strandcut_media::probe_file(&out).unwrap();
    assert!(info.has_video);
    assert!(!info.has_audio, "--no-audio drops the audio stream");
    assert!(std::fs::metadata(&out).unwrap().len() > 0);

    // Canvas resolution/fps, HEVC via the h265 alias, no
    // subtitles. A host ffmpeg without libx265 must fail
    // explicitly naming the encoder, never substitute.
    let out = env.dir.join("hevc.mp4");
    match run(&[
        "export",
        &p,
        &s(&out),
        "--resolution",
        "canvas",
        "--fps",
        "canvas",
        "--codec",
        "h265",
        "--subtitles",
        "none",
        "--audio-bitrate",
        "128",
    ]) {
        Ok(()) => assert!(strandcut_media::probe_file(&out).unwrap().has_audio),
        Err(err) => assert!(err.contains("libx265") || err.contains("hevc"), "{err}"),
    }
    // 1080p + AV1 + both subtitle modes.
    let out = env.dir.join("av1.mp4");
    match run(&[
        "export",
        &p,
        &s(&out),
        "--resolution",
        "1080p",
        "--codec",
        "av1",
        "--subtitles",
        "both",
    ]) {
        Ok(()) => assert!(out.is_file()),
        Err(err) => assert!(err.contains("libsvtav1") || err.contains("av1"), "{err}"),
    }
    // 4k + burn-in subtitles (font discovery may fail
    // explicitly on minimal hosts).
    let out = env.dir.join("burn.mp4");
    match run(&[
        "export",
        &p,
        &s(&out),
        "--resolution",
        "4k",
        "--subtitles",
        "burn",
        "--crf",
        "12",
    ]) {
        Ok(()) => assert!(out.is_file()),
        Err(err) => assert!(!err.is_empty()),
    }
    // Hardware encoder names parse; combined with an
    // out-of-range CRF the validation error fires before
    // any encoder is probed (hermetic on GPU-less hosts).
    for encoder in ["nvenc", "qsv", "amf"] {
        run_err(
            &["export", &p, &s(&out), "--encoder", encoder, "--crf", "99"],
            "CRF 99",
        );
    }
    // Plain hardware-encoder export: explicit error in the
    // default build / without the GPU, success only where
    // the hardware path genuinely works.
    match run(&["export", &p, &s(&out), "--encoder", "nvenc"]) {
        Ok(()) => assert!(out.is_file()),
        Err(err) => assert!(!err.is_empty()),
    }

    // Argument errors: missing values, unknown values,
    // non-numbers, unknown flags, range validation.
    run_err(&["export"], "usage: strandcut export");
    run_err(&["export", &p], "usage: strandcut export");
    for flag in [
        "--resolution",
        "--fps",
        "--crf",
        "--encoder",
        "--codec",
        "--subtitles",
        "--audio-bitrate",
    ] {
        run_err(
            &["export", &p, &s(&out), flag],
            &format!("{flag} needs a value"),
        );
    }
    run_err(
        &["export", &p, &s(&out), "--resolution", "480p"],
        "unknown --resolution '480p'",
    );
    run_err(
        &["export", &p, &s(&out), "--encoder", "cuda"],
        "unknown --encoder 'cuda'",
    );
    run_err(
        &["export", &p, &s(&out), "--codec", "vp9"],
        "unknown --codec 'vp9'",
    );
    run_err(
        &["export", &p, &s(&out), "--subtitles", "sidecar"],
        "unknown --subtitles 'sidecar'",
    );
    run_err(
        &["export", &p, &s(&out), "--fps", "fast"],
        "--fps 'fast' is not a number",
    );
    run_err(
        &["export", &p, &s(&out), "--crf", "high"],
        "--crf 'high' is not a whole number",
    );
    run_err(
        &["export", &p, &s(&out), "--audio-bitrate", "loud"],
        "--audio-bitrate 'loud' is not a whole number",
    );
    run_err(&["export", &p, &s(&out), "--bogus"], "unknown export flag");
    run_err(&["export", &p, &s(&out), "--fps", "0"], "export fps 0");
    run_err(
        &["export", &p, &s(&out), "--audio-bitrate", "8"],
        "audio bitrate 8kbps",
    );
    // Missing project and project without an active timeline.
    assert!(run(&[
        "export",
        &s(&env.dir.join("missing.strandcut.json")),
        &s(&out)
    ])
    .is_err());
    let mut orphan = strandcut_core::Project::new("orphan");
    orphan.active_timeline_id = None;
    let orphan_path = env.dir.join("orphan.strandcut.json");
    strandcut_core::save_project_atomic(&orphan, &orphan_path).unwrap();
    run_err(
        &["export", &s(&orphan_path), &s(&out)],
        "project has no active timeline",
    );
}

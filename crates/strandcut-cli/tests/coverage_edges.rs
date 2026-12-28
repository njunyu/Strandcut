//! Edge/error-branch tests for the CLI command surface:
//! missing per-user data directory, missing-model
//! guidance, model delete failures, download progress
//! for already-ready files (the one missing file is
//! pointed at a dead local proxy, so no network traffic
//! ever leaves the machine), `--download` with an
//! already-ready model, ffmpeg spawn failure, raw
//! streams without a duration, stabilize pass failure,
//! captions save failure, and the binary entry point's
//! exit-code mapping.
//!
//! Hermetic rules mirror coverage_cli.rs: model/engine
//! env vars point into a temp dir, model files are sparse
//! exact-size files, fake engines are scripts, and every
//! test holds one mutex because env vars are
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

const ENV_VARS: [&str; 16] = [
    "STRANDCUT_MODELS_DIR",
    "STRANDCUT_WHISPER_CLI",
    "STRANDCUT_SHERPA_DIR",
    "STRANDCUT_ONNXRUNTIME",
    "STRANDCUT_FFMPEG",
    "STRANDCUT_FFPROBE",
    "HOME",
    "XDG_DATA_HOME",
    "APPDATA",
    "USERPROFILE",
    "PATH",
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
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

fn run(parts: &[&str]) -> Result<(), String> {
    strandcut_cli::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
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
        "strandcut-cli-edges-{tag}-{}-{}",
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
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn ffmpeg(args: &[&str], output: &Path) {
    let result = Command::new("ffmpeg")
        .args(args)
        .arg(output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "ffmpeg {args:?} -> {}: {}",
        output.display(),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn make_video(dir: &Path) -> PathBuf {
    let path = dir.join("clip.mp4");
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=2",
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

#[cfg(unix)]
fn make_wav(dir: &Path) -> PathBuf {
    let path = dir.join("tone.wav");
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

#[cfg(unix)]
fn make_png(dir: &Path) -> PathBuf {
    let path = dir.join("still.png");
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

/// Raw H.264 elementary stream: ffprobe reports no
/// duration for it.
fn make_raw_h264(dir: &Path) -> PathBuf {
    let path = dir.join("raw.h264");
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "h264",
        ],
        &path,
    );
    path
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
             cp '{}' \"$out\"\n",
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
    std::env::set_var("STRANDCUT_SHERPA_DIR", &env.engines);
}

#[test]
fn no_data_directory_and_missing_model_guidance() {
    let env = EnvGuard::new("no-data-dir");
    let out_wav = s(&env.dir.join("out.wav"));
    let out_png = s(&env.dir.join("out.png"));

    env.no_data_dir();
    let needle = "no per-user data directory";
    run_err(&["models"], needle);
    run_err(&["models", "list"], needle);
    run_err(&["captions", "whatever.strandcut.json"], needle);
    run_err(&["tts", "hello", &out_wav], needle);
    run_err(&["denoise", "in.wav", &out_wav], needle);
    run_err(&["matte", "in.png", &out_png], needle);
    run_err(&["upscale", "in.png", &out_png], needle);

    // Models dir back, but empty: every AI command names
    // the missing model and the --download remedy, and
    // flag parsing for matte/upscale runs before the
    // model check.
    std::env::set_var("STRANDCUT_MODELS_DIR", &env.models);
    let err = run_err(&["tts", "hello", &out_wav], "kokoro-int8-multi-lang-v1_1");
    assert!(err.contains("--download"), "{err}");
    assert!(err.contains("not downloaded"), "{err}");
    run_err(&["denoise", "in.wav", &out_wav], "dpdfnet-48k");
    run_err(
        &[
            "matte",
            "in.png",
            &out_png,
            "--quality",
            "fast",
            "--start",
            "0",
            "--duration",
            "1",
            "--fps",
            "12",
        ],
        "modnet",
    );
    run_err(
        &[
            "upscale",
            "in.png",
            &out_png,
            "--scale",
            "4",
            "--start",
            "0.5",
            "--duration",
            "1",
            "--fps",
            "12",
        ],
        "realesr-general-x4v3",
    );
    // Nothing was downloaded or written.
    assert_eq!(std::fs::read_dir(&env.models).unwrap().count(), 0);
    assert!(!Path::new(&out_wav).exists());
}

#[test]
fn models_delete_failures_and_corrupt_list() {
    let env = EnvGuard::new("models-delete");
    env.fake_engine_files();
    // Corrupt (wrong-size) speech and AI models list fine.
    let tiny = strandcut_ai::speech_model("tiny").unwrap();
    std::fs::write(env.models.join(tiny.file_name), b"short").unwrap();
    std::fs::write(env.models.join("modnet_quantized.onnx"), b"short").unwrap();
    run(&["models", "list"]).unwrap();

    // A directory where the model file should be cannot
    // be removed as a file: delete fails explicitly for
    // both speech and AI models.
    std::fs::remove_file(env.models.join(tiny.file_name)).unwrap();
    std::fs::create_dir_all(env.models.join(tiny.file_name)).unwrap();
    run_err(&["models", "delete", "tiny"], "cannot delete");
    std::fs::remove_file(env.models.join("modnet_quantized.onnx")).unwrap();
    std::fs::create_dir_all(env.models.join("modnet_quantized.onnx")).unwrap();
    run_err(&["models", "delete", "modnet"], "cannot delete");

    // Deleting a model that was never downloaded is fine.
    run(&["models", "delete", "base"]).unwrap();
    run(&["models", "delete", "dpdfnet-48k"]).unwrap();
}

#[test]
fn download_ready_files_progress_then_dead_proxy() {
    let env = EnvGuard::new("download-progress");
    // Every Kokoro file except the last is already ready:
    // the download reports progress for the ready files,
    // then reaches the missing one. All proxy variables
    // point at a dead local port, so the fetch fails
    // locally — no traffic leaves the machine and no
    // model is downloaded.
    let model = strandcut_ai::ai_model("kokoro-int8-multi-lang-v1_1").unwrap();
    let (last, ready) = model.files.split_last().unwrap();
    for file in ready {
        env.place_sparse(file.file_name, file.size_bytes);
    }
    for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
        std::env::set_var(name, "http://127.0.0.1:9");
    }
    std::env::remove_var("NO_PROXY");
    std::env::remove_var("no_proxy");
    let err = run_err(
        &["models", "download", "kokoro-int8-multi-lang-v1_1"],
        "download failed",
    );
    assert!(!err.is_empty());
    // Ready files untouched, missing file still missing,
    // no partial file left behind.
    for file in ready {
        assert_eq!(
            std::fs::metadata(env.models.join(file.file_name))
                .unwrap()
                .len(),
            file.size_bytes
        );
    }
    assert!(!env.models.join(last.file_name).exists());
    assert!(!env.models.join(format!("{}.part", last.file_name)).exists());

    // Speech download through the same dead proxy fails
    // explicitly instead of hanging or faking success.
    run_err(&["models", "download", "tiny"], "download failed");
    assert!(!env.models.join("ggml-tiny-q5_1.bin").exists());
}

#[cfg(unix)]
#[test]
fn download_flag_with_ready_models_and_ffmpeg_spawn_failure() {
    if !ffmpeg_available() {
        return;
    }
    let env = EnvGuard::new("download-ready");
    let wav = make_wav(&env.dir);
    let png = make_png(&env.dir);
    install_fake_sherpa(&env, &wav);
    env.fake_engine_files();
    install_fake_sherpa(&env, &wav);
    env.place_ai_model("dpdfnet-48k");
    env.place_ai_model("modnet");
    env.place_ai_model("realesr-general-x4v3");

    // --download with the model already present is a
    // no-network success for denoise...
    let denoised = env.dir.join("denoised.wav");
    run(&[
        "denoise",
        &s(&wav),
        &s(&denoised),
        "--strength",
        "60",
        "--download",
    ])
    .unwrap();
    assert!(denoised.is_file());

    // ...and gets matte/upscale past the model check to
    // the (fake, unloadable) ONNX Runtime error.
    run_err(
        &[
            "matte",
            &s(&png),
            &s(&env.dir.join("matte.png")),
            "--download",
        ],
        "cannot load ONNX Runtime",
    );
    run_err(
        &[
            "upscale",
            &s(&png),
            &s(&env.dir.join("up.png")),
            "--scale",
            "2",
            "--start",
            "0",
            "--duration",
            "1",
            "--fps",
            "12",
            "--download",
        ],
        "cannot load ONNX Runtime",
    );

    // ffmpeg cannot be spawned for the extraction phase.
    std::env::set_var("STRANDCUT_FFMPEG", env.dir.join("no-ffmpeg"));
    run_err(
        &["denoise", &s(&wav), &s(&env.dir.join("never.wav"))],
        "cannot run ffmpeg",
    );
    std::env::remove_var("STRANDCUT_FFMPEG");
}

#[test]
fn raw_stream_duration_and_stabilize_failures() {
    if !ffmpeg_available() {
        return;
    }
    let env = EnvGuard::new("raw-duration");
    env.fake_engine_files();
    env.place_ai_model("modnet");
    env.place_ai_model("realesr-general-x4v3");
    let raw = make_raw_h264(&env.dir);
    let video = make_video(&env.dir);

    // No duration in the raw stream and none passed:
    // matte/upscale/stabilize all refuse explicitly
    // instead of guessing a segment length.
    let needle = "could not determine video duration";
    run_err(&["matte", &s(&raw), &s(&env.dir.join("m.webm"))], needle);
    run_err(&["upscale", &s(&raw), &s(&env.dir.join("u.mp4"))], needle);
    run_err(&["stabilize", &s(&raw), &s(&env.dir.join("s.mp4"))], needle);
    // With an explicit duration the same input gets past
    // the duration check (to the fake runtime / real
    // vidstab, either of which may fail on a raw stream).
    let err = run(&[
        "matte",
        &s(&raw),
        &s(&env.dir.join("m.webm")),
        "--duration",
        "1",
    ])
    .unwrap_err();
    assert!(!err.contains(needle), "{err}");

    // Stabilize pass failure via a fake ffmpeg that
    // advertises vidstab but fails every pass.
    #[cfg(unix)]
    {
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
        let err = run_err(
            &["stabilize", &s(&video), &s(&env.dir.join("stab.mp4"))],
            "detect-boom",
        );
        assert!(!err.is_empty());
        std::env::remove_var("STRANDCUT_FFMPEG");
    }
}

#[cfg(unix)]
#[test]
fn captions_save_failure_keeps_project() {
    if !ffmpeg_available() {
        return;
    }
    let env = EnvGuard::new("captions-save-fail");
    let video = make_video(&env.dir);
    // Fake whisper + ready speech model.
    let whisper = env.install_script(
        "whisper-cli",
        "#!/bin/sh\n\
         out=\"\"\n\
         while [ $# -gt 0 ]; do\n\
         \x20 case \"$1\" in -of) out=\"$2\"; shift 2;; *) shift;; esac\n\
         done\n\
         printf '1\\n00:00:00,000 --> 00:00:01,000\\nrecognized\\n' > \"$out.srt\"\n",
    );
    std::env::set_var("STRANDCUT_WHISPER_CLI", whisper);
    env.place_speech_model("base");

    // Project with the video clip.
    let mut project = strandcut_core::Project::new("captions");
    project.timelines[0].width = 320;
    project.timelines[0].height = 240;
    project.media.push(strandcut_core::MediaItem {
        id: 900,
        path: s(&video),
        kind: strandcut_core::MediaKind::Video,
        duration_secs: Some(2.0),
        width: Some(320),
        height: Some(240),
    });
    project.timelines[0].tracks[0]
        .clips
        .push(strandcut_core::Clip {
            id: 100,
            kind: strandcut_core::ClipKind::Video,
            media_id: Some(900),
            name: "clip".into(),
            start_secs: 0.0,
            duration_secs: 2.0,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        });
    project.next_id = 1000;
    let project_path = env.dir.join("project.strandcut.json");
    strandcut_core::save_project_atomic(&project, &project_path).unwrap();
    let before = std::fs::read_to_string(&project_path).unwrap();

    // Block the atomic save's temp sibling with a
    // directory: recognition succeeds, saving fails, and
    // the project file is byte-identical afterwards.
    std::fs::create_dir_all(env.dir.join("project.strandcut.json.tmp")).unwrap();
    let err = run(&["captions", &s(&project_path)]).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(std::fs::read_to_string(&project_path).unwrap(), before);
}

#[test]
fn binary_entry_exit_codes() {
    let _env = EnvGuard::new("binary-entry");
    let binary = env!("CARGO_BIN_EXE_strandcut");
    // Unknown command: error on stderr, failure exit.
    let output = Command::new(binary).arg("frobnicate").output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error:"), "{stderr}");
    assert!(stderr.contains("unknown command 'frobnicate'"), "{stderr}");
    // --version and --help succeed.
    for flag in ["--version", "--help"] {
        let output = Command::new(binary).arg(flag).output().unwrap();
        assert!(output.status.success(), "{flag}");
        assert!(!output.stdout.is_empty(), "{flag}");
    }
}

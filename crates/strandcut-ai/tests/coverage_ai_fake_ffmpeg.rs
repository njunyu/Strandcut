//! Coverage tests that need process-level environment
//! control, so they live in their own test binary:
//! `vidstab_available` caches its probe in a `OnceLock`,
//! and engine/model discovery reads env vars. A fake
//! ffmpeg that *claims* libvidstab filters lets the
//! stabilize pipeline run hermetically and reach the
//! between-passes cancel, no-frames, and frame-count
//! fallback branches that a real ffmpeg does not produce
//! deterministically. No model is ever downloaded; the
//! only network-shaped input is none at all.
//!
//! Every test holds one mutex and sets the env it needs
//! before touching the library, since env is
//! process-global and the vidstab probe is cached.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use strandcut_ai::{
    find_onnxruntime, find_sherpa_binary, find_whisper_cli, generate_captions, models_dir,
    vidstab_available, CaptionLanguage, CaptionRequest, CaptionScope,
};
#[cfg(unix)]
use strandcut_ai::{stabilize_video_segment, StabilizeParams};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 10] = [
    "STRANDCUT_FFMPEG",
    "STRANDCUT_FFPROBE",
    "STRANDCUT_MODELS_DIR",
    "STRANDCUT_SHERPA_DIR",
    "STRANDCUT_ONNXRUNTIME",
    "STRANDCUT_WHISPER_CLI",
    "XDG_DATA_HOME",
    "APPDATA",
    "HOME",
    "USERPROFILE",
];

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
    dir: PathBuf,
}

impl EnvGuard {
    fn new(tag: &str) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = ENV_VARS
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        EnvGuard {
            _lock: lock,
            saved,
            dir: temp_dir(tag),
        }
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

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-ai-fake-ffmpeg-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn real_ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
        && Command::new("ffprobe")
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
}

/// Tiny real MP4 for ffprobe (the stabilize probe step);
/// the passes themselves run the fake ffmpeg.
#[cfg(unix)]
fn make_input(dir: &Path) -> PathBuf {
    let path = dir.join("in.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=96x96:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

/// Fake ffmpeg: reports libvidstab filters, then behaves
/// per `mode` on the transform pass:
/// - `no-frames`: reports frame=0 and writes a stub output
/// - `fallback`: writes output, reports no frame count
///
/// The detect pass always reports half-way progress.
#[cfg(unix)]
fn write_fake_ffmpeg(dir: &Path, mode: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let transform = match mode {
        "no-frames" => "echo 'frame=0'; printf 'stub' > \"$out\"",
        "fallback" => "printf 'fake-mp4-bytes' > \"$out\"",
        other => panic!("unknown mode {other}"),
    };
    let path = dir.join(format!("ffmpeg-{mode}"));
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             pass=''; out=''\n\
             for a in \"$@\"; do\n\
             case \"$a\" in\n\
             -filters) echo ' .. vidstabdetect V->V fake'; echo ' .. vidstabtransform V->V fake'; exit 0;;\n\
             *vidstabdetect*) pass=detect;;\n\
             *vidstabtransform*) pass=transform;;\n\
             esac\n\
             out=\"$a\"\n\
             done\n\
             if [ \"$pass\" = detect ]; then echo 'out_time_us=500000'; exit 0; fi\n\
             if [ \"$pass\" = transform ]; then {transform}; exit 0; fi\n\
             exit 1\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn stabilize_fake_ffmpeg_no_frames_fallback_and_between_pass_cancel() {
    if !real_ffmpeg_available() {
        eprintln!("ffmpeg/ffprobe not available; skipping fake-ffmpeg stabilize");
        return;
    }
    let env = EnvGuard::new("stabilize");
    let input = make_input(&env.dir);
    let cancel = AtomicBool::new(false);

    // Pass 2 succeeds but reports zero frames: explicit
    // no-frames error, stub output removed.
    let fake = write_fake_ffmpeg(&env.dir, "no-frames");
    std::env::set_var("STRANDCUT_FFMPEG", &fake);
    assert!(vidstab_available(), "fake ffmpeg claims libvidstab");
    let output = env.dir.join("no-frames.mp4");
    let err = stabilize_video_segment(
        &input,
        &output,
        0.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("no frames stabilized"), "{err}");
    assert!(!output.exists(), "stub output removed");

    // Pass 2 writes output but reports no frame count:
    // frames fall back to duration * fps.
    let fake = write_fake_ffmpeg(&env.dir, "fallback");
    std::env::set_var("STRANDCUT_FFMPEG", &fake);
    let output = env.dir.join("fallback.mp4");
    let mut progress = Vec::new();
    let info = stabilize_video_segment(
        &input,
        &output,
        0.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |percent| progress.push(percent),
    )
    .unwrap();
    assert_eq!((info.width, info.height), (96, 96));
    assert_eq!(info.frames, 10, "duration*fps fallback");
    assert_eq!(progress.last().map(String::as_str), Some("100%"));

    // Bare relative output name: no parent dir to create.
    let relative = PathBuf::from(format!(
        "strandcut-stabilize-relative-{}.mp4",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&relative);
    let info = stabilize_video_segment(
        &input,
        &relative,
        0.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(info.frames, 10);
    assert!(relative.is_file());
    let _ = std::fs::remove_file(&relative);

    // Cancel raised from the pass-1 progress callback is
    // honored between passes: pass 2 never runs, no output.
    let cancel = AtomicBool::new(false);
    let output = env.dir.join("cancel-between.mp4");
    let err = stabilize_video_segment(
        &input,
        &output,
        0.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |percent| {
            if percent == "25%" {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap_err();
    assert_eq!(err, "video stabilization cancelled");
    assert!(!output.exists());
}

#[test]
fn models_dir_userprofile_fallback_and_engine_discovery_env() {
    let env = EnvGuard::new("discovery");
    // HOME unset: USERPROFILE is the home fallback.
    std::env::remove_var("STRANDCUT_MODELS_DIR");
    std::env::remove_var("XDG_DATA_HOME");
    std::env::remove_var("APPDATA");
    std::env::remove_var("HOME");
    std::env::set_var("USERPROFILE", env.dir.join("profile"));
    let dir = models_dir();
    if cfg!(target_os = "linux") {
        assert_eq!(
            dir,
            Some(
                env.dir
                    .join("profile")
                    .join(".local/share/strandcut/models")
            )
        );
    } else if cfg!(target_os = "macos") {
        assert_eq!(
            dir,
            Some(
                env.dir
                    .join("profile")
                    .join("Library/Application Support/Strandcut/models")
            )
        );
    } else {
        // Windows keys off APPDATA only.
        assert_eq!(dir, None);
    }
    // Explicit override wins over everything.
    std::env::set_var("STRANDCUT_MODELS_DIR", env.dir.join("portable"));
    assert_eq!(models_dir(), Some(env.dir.join("portable")));
    std::env::remove_var("STRANDCUT_MODELS_DIR");

    // Sherpa dir env: binary + archive lib/ layout.
    let sherpa = env.dir.join("sherpa");
    std::fs::create_dir_all(sherpa.join("lib")).unwrap();
    let binary_name = if cfg!(windows) {
        "sherpa-onnx-offline-tts.exe"
    } else {
        "sherpa-onnx-offline-tts"
    };
    std::fs::write(sherpa.join(binary_name), b"fake").unwrap();
    std::fs::write(sherpa.join("lib/libonnxruntime.so"), b"fake").unwrap();
    std::env::set_var("STRANDCUT_SHERPA_DIR", &sherpa);
    std::env::remove_var("STRANDCUT_ONNXRUNTIME");
    assert_eq!(
        find_sherpa_binary("sherpa-onnx-offline-tts"),
        Some(sherpa.join(binary_name))
    );
    assert_eq!(
        find_onnxruntime(),
        Some(sherpa.join("lib/libonnxruntime.so"))
    );
    // Explicit runtime file wins over the sherpa layout.
    let explicit = env.dir.join("my-onnxruntime.so");
    std::fs::write(&explicit, b"fake").unwrap();
    std::env::set_var("STRANDCUT_ONNXRUNTIME", &explicit);
    assert_eq!(find_onnxruntime(), Some(explicit));

    // Whisper CLI env hit.
    let whisper = env.dir.join("whisper-cli");
    std::fs::write(&whisper, b"fake").unwrap();
    std::env::set_var("STRANDCUT_WHISPER_CLI", &whisper);
    assert_eq!(find_whisper_cli(), Some(whisper));
}

#[test]
fn generate_captions_missing_whisper_is_explicit() {
    let env = EnvGuard::new("captions-missing");
    // Env points at a nonexistent file and PATH is empty:
    // discovery misses and the pipeline errors explicitly
    // before extracting anything.
    std::env::set_var("STRANDCUT_WHISPER_CLI", env.dir.join("no-whisper"));
    let saved_path = std::env::var_os("PATH");
    std::env::set_var("PATH", &env.dir);
    let project = strandcut_core::Project::new("captions");
    let timeline = project.timelines[0].clone();
    let request = CaptionRequest {
        project: &project,
        timeline: &timeline,
        scope: CaptionScope::Timeline,
        media_base: &env.dir,
        model_path: &env.dir.join("model.bin"),
        language: CaptionLanguage::Auto,
    };
    let cancel = AtomicBool::new(false);
    let result = generate_captions(&request, &cancel, &mut |_, _| {});
    match saved_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    // A whisper-cli beside the test executable would also
    // be a legitimate hit; only assert the missing-engine
    // error when discovery really misses.
    if find_whisper_cli().is_none() {
        assert_eq!(result.unwrap_err(), strandcut_ai::WHISPER_CLI_MISSING);
    }
}

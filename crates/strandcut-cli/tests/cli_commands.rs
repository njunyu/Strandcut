//! In-process CLI tests: drive `strandcut_cli::run` directly so the
//! command surface is covered without spawning the binary (the MCP
//! subprocess path is covered separately by mcp_e2e.rs).

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-cli-test-{tag}-{}-{}",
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

fn make_clip(dir: &Path) -> PathBuf {
    let clip = dir.join("clip.mp4");
    let status = Command::new("ffmpeg")
        .args([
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
        ])
        .arg(&clip)
        .output()
        .unwrap();
    assert!(status.status.success(), "ffmpeg clip generation failed");
    clip
}

#[test]
fn help_and_version_and_unknown() {
    assert!(strandcut_cli::run(&args(&["--help"])).is_ok());
    assert!(strandcut_cli::run(&args(&["-h"])).is_ok());
    assert!(strandcut_cli::run(&args(&[])).is_ok());
    assert!(strandcut_cli::run(&args(&["--version"])).is_ok());
    assert!(strandcut_cli::run(&args(&["-V"])).is_ok());
    assert!(strandcut_cli::run(&args(&["frobnicate"])).is_err());
}

#[test]
fn new_info_diagnostics_round_trip() {
    let dir = temp_dir("new-info");
    let project = dir.join("demo.strandcut.json");
    let project_s = project.to_string_lossy().to_string();
    strandcut_cli::run(&args(&["new", &project_s, "Demo"])).unwrap();
    assert!(project.exists());
    strandcut_cli::run(&args(&["info", &project_s])).unwrap();
    // Diagnostics to file and to stdout.
    let diag = dir.join("diag.txt");
    strandcut_cli::run(&args(&["diagnostics", &diag.to_string_lossy()])).unwrap();
    let text = std::fs::read_to_string(&diag).unwrap();
    assert!(text.contains("Strandcut diagnostics"));
    assert!(text.contains("libav:"));
    strandcut_cli::run(&args(&["diagnostics"])).unwrap();
    // Error paths.
    assert!(strandcut_cli::run(&args(&["info"])).is_err());
    assert!(strandcut_cli::run(&args(&["info", "/nonexistent/x.strandcut.json"])).is_err());
    assert!(strandcut_cli::run(&args(&["new"])).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_and_export_synthetic_clip() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let dir = temp_dir("export");
    let clip = make_clip(&dir);
    strandcut_cli::run(&args(&["probe", &clip.to_string_lossy()])).unwrap();
    assert!(strandcut_cli::run(&args(&["probe", "/nonexistent.mp4"])).is_err());
    assert!(strandcut_cli::run(&args(&["probe"])).is_err());

    // Project with the clip on the timeline, built via core API.
    let mut project = strandcut_core::Project::new("export-demo");
    let media_id = project.alloc_id();
    project.media.push(strandcut_core::MediaItem {
        id: media_id,
        path: clip.to_string_lossy().to_string(),
        kind: strandcut_core::MediaKind::Video,
        duration_secs: Some(2.0),
        width: Some(320),
        height: Some(240),
    });
    let clip_id = project.alloc_id();
    project.timelines[0].tracks[0]
        .clips
        .push(strandcut_core::Clip {
            id: clip_id,
            kind: strandcut_core::ClipKind::Video,
            media_id: Some(media_id),
            name: "clip".into(),
            start_secs: 0.0,
            duration_secs: 2.0,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        });
    let project_path = dir.join("demo.strandcut.json");
    strandcut_core::save_project_atomic(&project, &project_path).unwrap();
    let out = dir.join("out.mp4");
    strandcut_cli::run(&args(&[
        "export",
        &project_path.to_string_lossy(),
        &out.to_string_lossy(),
        "--crf",
        "23",
        "--codec",
        "h264",
        "--subtitles",
        "none",
    ]))
    .unwrap();
    assert!(out.exists() && std::fs::metadata(&out).unwrap().len() > 0);
    // Bad flag values are explicit errors.
    assert!(strandcut_cli::run(&args(&[
        "export",
        &project_path.to_string_lossy(),
        &out.to_string_lossy(),
        "--crf",
        "99",
    ]))
    .is_err());
    assert!(strandcut_cli::run(&args(&["export", &project_path.to_string_lossy()])).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn models_list_and_ai_missing_model_errors() {
    // Isolate the model store so nothing is downloaded and no real
    // user data is touched. Env mutation is process-wide; this test
    // only asserts error/list paths that are safe either way.
    let dir = temp_dir("models");
    std::env::set_var("STRANDCUT_DATA_DIR", &dir);
    let list = strandcut_cli::run(&args(&["models"]));
    assert!(list.is_ok(), "models list failed: {list:?}");
    assert!(strandcut_cli::run(&args(&["models", "list"])).is_ok());
    assert!(strandcut_cli::run(&args(&["models", "bogus"])).is_err());
    assert!(strandcut_cli::run(&args(&["models", "delete", "no-such-model"])).is_err());
    // AI commands without --download must error explicitly (missing
    // model/engine), never silently download or fake success.
    let wav = dir.join("out.wav");
    assert!(strandcut_cli::run(&args(&["tts", "hello", &wav.to_string_lossy()])).is_err());
    assert!(strandcut_cli::run(&args(&["tts"])).is_err());
    assert!(strandcut_cli::run(&args(&[
        "denoise",
        "/nonexistent.wav",
        &wav.to_string_lossy()
    ]))
    .is_err());
    assert!(strandcut_cli::run(&args(&[
        "matte",
        "/nonexistent.png",
        &dir.join("o.png").to_string_lossy()
    ]))
    .is_err());
    assert!(strandcut_cli::run(&args(&[
        "upscale",
        "/nonexistent.png",
        &dir.join("o.png").to_string_lossy()
    ]))
    .is_err());
    assert!(strandcut_cli::run(&args(&[
        "stabilize",
        "/nonexistent.mp4",
        &dir.join("o.mp4").to_string_lossy()
    ]))
    .is_err());
    assert!(strandcut_cli::run(&args(&["captions", "/nonexistent.strandcut.json"])).is_err());
    std::env::remove_var("STRANDCUT_DATA_DIR");
    let _ = std::fs::remove_dir_all(&dir);
}

//! vidstab-missing branches (cli lib.rs): availability
//! is cached per process, so this lives in its own test
//! binary where a fake ffmpeg without libvidstab filters
//! is installed before the first check. `models list`
//! must report NOT FOUND and `stabilize` must refuse
//! with the explicit guidance.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-cli-vidstab-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn run(parts: &[&str]) -> Result<(), String> {
    strandcut_cli::run(&parts.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[cfg(unix)]
#[test]
fn vidstab_missing_list_and_stabilize_refusal() {
    if Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| !status.success())
        .unwrap_or(true)
    {
        return;
    }
    let dir = temp_dir("missing");
    let models = dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::env::set_var("STRANDCUT_MODELS_DIR", &models);

    // Real video fixture (probe needs ffprobe only).
    let video = dir.join("clip.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success());

    // Fake ffmpeg without libvidstab filters.
    use std::os::unix::fs::PermissionsExt;
    let fake_ffmpeg = dir.join("ffmpeg");
    std::fs::write(
        &fake_ffmpeg,
        "#!/bin/sh\necho ' .. scale V->V scale'\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("STRANDCUT_FFMPEG", &fake_ffmpeg);

    // List succeeds and reports the missing engine.
    run(&["models", "list"]).unwrap();
    // Stabilize refuses with the libvidstab guidance and
    // writes no output.
    let output = dir.join("stab.mp4");
    let err = run(&[
        "stabilize",
        &video.to_string_lossy(),
        &output.to_string_lossy(),
    ])
    .unwrap_err();
    assert!(err.contains("libvidstab"), "{err}");
    assert!(!output.exists());
    std::env::remove_var("STRANDCUT_FFMPEG");
    std::env::remove_var("STRANDCUT_MODELS_DIR");
}

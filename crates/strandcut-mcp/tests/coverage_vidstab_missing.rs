//! vidstab-missing branches (ai.rs): `vidstab_available`
//! is cached per process, so this lives in its own test
//! binary where a fake ffmpeg without libvidstab filters
//! is installed before the first availability check. The
//! status tool must report the hint and stabilize must
//! refuse explicitly — never silently pass through.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use common::*;
#[cfg(unix)]
use serde_json::json;

#[cfg(unix)]
#[test]
fn vidstab_missing_status_and_stabilize_refusal() {
    let Some(media) = media() else { return };
    let dir = temp_dir("vidstab-missing");
    let models = dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::env::set_var("STRANDCUT_MODELS_DIR", &models);

    let mut client = Client::new();
    client.new_project("NoVidstab");
    let video =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();

    // Fake ffmpeg: runs, but lists no vidstab filters.
    use std::os::unix::fs::PermissionsExt;
    let fake_ffmpeg = dir.join("ffmpeg");
    std::fs::write(
        &fake_ffmpeg,
        "#!/bin/sh\necho ' .. scale V->V scale'\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("STRANDCUT_FFMPEG", &fake_ffmpeg);

    let status = client.call("ai_models_status", json!({}));
    assert_eq!(status["engines"]["vidstab"]["available"], false);
    let hint = status["engines"]["vidstab"]["hint"].as_str().unwrap();
    assert!(hint.contains("libvidstab"), "{hint}");

    let message = client.expect_tool_err(
        "ai_stabilize_clip",
        json!({ "clip_id": video["clip_id"] }),
        "libvidstab",
    );
    assert!(message.contains("STRANDCUT_FFMPEG"), "{message}");
    // Clip untouched by the refusal.
    let snapshot = client.snapshot();
    assert_eq!(
        clip_by_id(&snapshot, video["clip_id"].as_u64().unwrap())["media_id"],
        video["media_id"]
    );
    std::env::remove_var("STRANDCUT_FFMPEG");
    std::env::remove_var("STRANDCUT_MODELS_DIR");
}

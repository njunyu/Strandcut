//! Stabilization with no ffmpeg at all: the vidstab probe
//! caches in a `OnceLock`, so this scenario needs its own
//! test binary (process) with `STRANDCUT_FFMPEG` pointing
//! at a nonexistent file before the first probe. The
//! result must be the explicit [`VIDSTAB_MISSING`] error,
//! never a silent unstabilized copy.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::Path;
use std::sync::atomic::AtomicBool;

use strandcut_ai::{stabilize_video_segment, vidstab_available, StabilizeParams, VIDSTAB_MISSING};

#[test]
fn stabilize_without_ffmpeg_is_explicit_missing_error() {
    std::env::set_var("STRANDCUT_FFMPEG", "/nonexistent/strandcut-no-such-ffmpeg");
    assert!(!vidstab_available());
    let cancel = AtomicBool::new(false);
    let output = std::env::temp_dir().join(format!(
        "strandcut-stabilize-no-ffmpeg-{}.mp4",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&output);
    let err = stabilize_video_segment(
        Path::new("/nonexistent/in.mp4"),
        &output,
        0.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert_eq!(err, VIDSTAB_MISSING);
    assert!(!output.exists(), "nothing written without libvidstab");
    // Parameter validation still fires before the probe.
    let err = stabilize_video_segment(
        Path::new("/nonexistent/in.mp4"),
        &output,
        -1.0,
        1.0,
        10.0,
        StabilizeParams::default(),
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.contains("start must be >= 0"), "{err}");
}

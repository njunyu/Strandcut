//! Stabilization with an ffmpeg that exists but fails to
//! run (broken install / wrong architecture): the vidstab
//! probe caches in a `OnceLock`, so this scenario needs
//! its own test binary (process) with `STRANDCUT_FFMPEG`
//! pointing at a fake ffmpeg before the first probe. The
//! result must be the explicit [`VIDSTAB_MISSING`] error,
//! never a silent unstabilized copy.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;

#[cfg(unix)]
use strandcut_ai::{stabilize_video_segment, vidstab_available, StabilizeParams, VIDSTAB_MISSING};

#[cfg(unix)]
#[test]
fn stabilize_with_broken_ffmpeg_is_explicit_missing_error() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("strandcut-ffmpeg-broken-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Fake ffmpeg that fails every invocation.
    let fake = dir.join("ffmpeg");
    std::fs::write(
        &fake,
        "#!/bin/sh\necho 'ffmpeg: error while loading shared libraries' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("STRANDCUT_FFMPEG", &fake);
    assert!(!vidstab_available());
    let cancel = AtomicBool::new(false);
    let output = dir.join("out.mp4");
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
    let _ = std::fs::remove_dir_all(&dir);
}

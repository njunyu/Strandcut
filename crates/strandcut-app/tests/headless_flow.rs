//! Headless end-to-end smoke of the GUI session logic (no window):
//! synthesize a video with ffmpeg, then drive the exact `Session`
//! operations the toolbar/timeline call — import, scrub/preview-frame
//! extraction, split, save/reopen, export — and verify the output
//! with ffprobe. Skips (passes with a note) when ffmpeg is absent so
//! CI without FFmpeg stays green; the logic is covered by unit tests
//! regardless.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::{Path, PathBuf};
use std::process::Command;

use strandcut_app::preview::{FrameCache, FrameKey};
use strandcut_app::session::Session;

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run(cmd: &mut Command) {
    let output = cmd.output().expect("spawn command");
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Extract one frame as raw RGB24 bytes.
fn extract_frame_rgb(video: &Path, at_secs: f64, width: u32, height: u32) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &at_secs.to_string(), "-i"])
        .arg(video)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .expect("spawn ffmpeg frame extract");
    assert!(output.status.success(), "frame extract failed");
    assert_eq!(output.stdout.len(), (width * height * 3) as usize);
    output.stdout
}

/// Pixels that differ strongly from the solid background color.
fn non_background_pixels(rgb: &[u8], bg: [i32; 3]) -> usize {
    rgb.as_chunks::<3>()
        .0
        .iter()
        .filter(|px| {
            (i32::from(px[0]) - bg[0]).abs() > 60
                || (i32::from(px[1]) - bg[1]).abs() > 60
                || (i32::from(px[2]) - bg[2]).abs() > 60
        })
        .count()
}

fn probe_duration(path: &Path) -> f64 {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("spawn ffprobe");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("duration parses")
}

#[test]
fn import_split_preview_export_flow() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping headless flow test");
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("strandcut-app-flow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.mp4");
    // 4s 320x240 test pattern + sine tone, like the spec's synthetic
    // media library (section 9).
    run(Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&source));

    // New project -> import (probe + AddClip command).
    let mut session = Session::new_project("flow");
    session.set_canvas(320, 240, 30.0).unwrap();
    let project_path = dir.join("flow.strandcut.json");
    session.save_as(&project_path).unwrap();
    let clip_id = session.import_media(&source).unwrap();
    assert!((session.duration_secs() - 4.0).abs() < 0.2);
    assert_eq!(session.selected_clip, Some(clip_id));
    // Media under the project dir is stored relative.
    assert_eq!(session.project().media[0].path, "source.mp4");

    // Scrub to 1.5s: preview source maps to the same source time,
    // and a frame extracts to a real PNG.
    session.playhead_secs = 1.5;
    let preview = session.preview_source_at(1.5).expect("clip at playhead");
    assert!((preview.source_time_secs - 1.5).abs() < 1e-9);
    let mut cache = FrameCache::with_dir(dir.join("frames")).unwrap();
    let key = FrameKey::new(preview.media_id, preview.source_time_secs);
    let frame = cache.get_or_extract(key, &preview.path).unwrap();
    let png = std::fs::read(&frame).unwrap();
    assert_eq!(&png[..4], b"\x89PNG", "extracted frame is a PNG");
    // Second request is a cache hit (same path, no re-extract).
    assert_eq!(cache.get_or_extract(key, &preview.path).unwrap(), frame);

    // Split at the playhead, then undo/redo through the command layer.
    let right = session.split_at_playhead().unwrap();
    assert_ne!(right, clip_id);
    assert!((session.duration_secs() - 4.0).abs() < 0.2);
    assert!(session.undo().unwrap());
    assert!(session.redo().unwrap());

    // Save + reopen keeps clips and selection-independent state.
    session.save().unwrap();
    let reopened = Session::open(&project_path).unwrap();
    assert!((reopened.duration_secs() - 4.0).abs() < 0.2);
    assert_eq!(reopened.project().media.len(), 1);

    // Export MP4 and verify duration with ffprobe.
    let output = dir.join("out.mp4");
    reopened.export_mp4(&output).unwrap();
    let duration = probe_duration(&output);
    assert!(
        (duration - 4.0).abs() < 0.25,
        "exported duration {duration}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn title_burn_in_export_flow() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping title burn-in test");
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("strandcut-title-flow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("solid.mp4");
    // 4s solid blue 640x360 + tone: any title pixels stand out.
    run(Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=640x360:rate=30:duration=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=4",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&source));

    let mut session = Session::new_project("title-flow");
    session.set_canvas(640, 360, 30.0).unwrap();
    session.save_as(&dir.join("title.strandcut.json")).unwrap();
    session.import_media(&source).unwrap();

    // Baseline export without title.
    let plain = dir.join("plain.mp4");
    session.export_mp4(&plain).unwrap();

    // Add a title with every character that breaks naive drawtext
    // escaping, styled large/yellow, then export again.
    session.playhead_secs = 0.5;
    let title_id = session
        .add_title_at_playhead("你好 Strandcut: 100% [test]")
        .unwrap();
    session.selected_clip = Some(title_id);
    session
        .update_selected_title(
            "你好 Strandcut: 100% [test]".into(),
            strandcut_core::TextStyle {
                font_size_px: 64.0,
                color: "#FFCC00".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let titled = dir.join("titled.mp4");
    session.export_mp4(&titled).unwrap();
    let duration = probe_duration(&titled);
    assert!((duration - 4.0).abs() < 0.25, "titled duration {duration}");

    // Frame inside the title window (1.5s): titled export must have
    // many non-blue pixels, plain export (nearly) none. If no font
    // exists on this machine the export above would have errored
    // (FontNotFound) rather than silently dropping the title.
    let bg = [0, 0, 255];
    let plain_px = non_background_pixels(&extract_frame_rgb(&plain, 1.5, 640, 360), bg);
    let titled_px = non_background_pixels(&extract_frame_rgb(&titled, 1.5, 640, 360), bg);
    assert!(
        titled_px > 500,
        "title pixels in exported frame: {titled_px} (plain {plain_px})"
    );
    assert!(
        plain_px < 50,
        "plain frame should be solid blue, got {plain_px} off pixels"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn probe_stream(path: &Path) -> String {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("spawn ffprobe");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Canvas settings + export settings end to end: match canvas to
/// an odd-sized source (floors to even), then export a 4K canvas
/// at the 1080 tier / 24fps / CRF 28 and verify output geometry
/// and frame rate. Runs through whichever exporter the build
/// selects (subprocess scale/fps mapping in the default build,
/// libav frame-by-frame in the libav build).
#[test]
fn canvas_and_export_settings_flow() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping settings flow test");
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("strandcut-app-settings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // Odd-sized source (yuv444p allows odd dims): match floors.
    let odd = dir.join("odd.mp4");
    run(Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=321x241:rate=25:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv444p",
        ])
        .arg(&odd));
    let mut session = Session::new_project("settings");
    session
        .save_as(&dir.join("settings.strandcut.json"))
        .unwrap();
    session.import_media(&odd).unwrap();
    let matched = session.match_canvas_to_first_media().unwrap();
    assert_eq!(matched, (320, 240, 25.0));
    assert_eq!(session.canvas(), (320, 240, 25.0));
    // Canvas change is undoable. Undo restores the pre-match
    // canvas, which the first-clip auto-match already sized to
    // the source (320x240, keeping the default 30 fps).
    assert!(session.undo().unwrap());
    assert_eq!(session.canvas(), (320, 240, 30.0));

    // 720p source on a 4K canvas, exported at the 1080 tier.
    let source = dir.join("source720.mp4");
    run(Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=1280x720:rate=30:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&source));
    let mut session = Session::new_project("settings-export");
    session
        .save_as(&dir.join("settings-export.strandcut.json"))
        .unwrap();
    session.import_media(&source).unwrap();
    session.set_canvas(3840, 2160, 30.0).unwrap();
    session
        .set_export_preferences(strandcut_core::ExportPreferences {
            resolution: strandcut_core::ExportResolution::P1080,
            fps: Some(24.0),
            crf: 28,
            audio_bitrate_kbps: 96,
            ..Default::default()
        })
        .unwrap();
    // Preferences persist through save/reopen.
    session.save().unwrap();
    let reopened = Session::open(&dir.join("settings-export.strandcut.json")).unwrap();
    assert_eq!(reopened.export_preferences().crf, 28);
    assert_eq!(
        reopened.export_preferences().resolution,
        strandcut_core::ExportResolution::P1080
    );

    let output = dir.join("scaled.mp4");
    session.export_mp4(&output).unwrap();
    assert_eq!(probe_stream(&output), "1920,1080,24/1");
    let duration = probe_duration(&output);
    assert!((duration - 2.0).abs() < 0.25, "duration {duration}");

    let _ = std::fs::remove_dir_all(&dir);
}

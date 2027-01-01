//! Edge/error-path coverage for the subprocess exporter:
//! error Display text, flatten rejects/skips, subtitle
//! detection, font discovery, drawtext placement variants,
//! silent speed args, and run_export failure injection via a
//! fake `ffmpeg` on PATH. Every test asserts real behavior.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::{Path, PathBuf};

#[cfg(unix)]
use strandcut_core::SubtitleExportMode;
use strandcut_core::{
    Clip, ClipKind, MediaItem, MediaKind, Project, TextAlign, TextStyle, TimelineId, TitleAnchor,
    Track,
};
use strandcut_export::{
    build_ffmpeg_args, drawtext_filter, flatten_burn_text, flatten_subtitle_cues, flatten_timeline,
    has_subtitles, run_export, ExportError, ExportSegment, ExportSettings, ExportTitle,
};
#[cfg(unix)]
use strandcut_export::{discover_font, font_candidates};

const BAD_TL: TimelineId = 999_999;

#[cfg(unix)]
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "strandcut-export-edges-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Project with one media clip [0,3) on the first track.
fn project_with_media() -> (Project, TimelineId) {
    let mut project = Project::new("export-edges");
    let timeline_id = project.active_timeline_id.unwrap();
    let media_id = project.alloc_id();
    project.media.push(MediaItem {
        id: media_id,
        path: "a.mp4".into(),
        kind: MediaKind::Video,
        duration_secs: Some(10.0),
        width: None,
        height: None,
    });
    let mut clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 3.0);
    clip.media_id = Some(media_id);
    project.timelines[0].tracks[0].clips.push(clip);
    (project, timeline_id)
}

fn add_track_clip(project: &mut Project, track_name: &str, mut clip: Clip) {
    if !project.timelines[0]
        .tracks
        .iter()
        .any(|t| t.name == track_name)
    {
        let track_id = project.alloc_id();
        project.timelines[0]
            .tracks
            .push(Track::new(track_id, track_name));
    }
    clip.id = project.alloc_id();
    project.timelines[0]
        .tracks
        .iter_mut()
        .find(|t| t.name == track_name)
        .unwrap()
        .clips
        .push(clip);
}

fn text_clip(kind: ClipKind, start: f64, duration: f64, text: Option<&str>) -> Clip {
    let mut clip = Clip::basic(0, kind, start, duration);
    clip.text = text.map(str::to_string);
    clip
}

#[test]
fn export_error_display_names_every_variant() {
    assert_eq!(
        ExportError::EmptyTimeline.to_string(),
        "nothing to export: no media clips on a visible track"
    );
    assert_eq!(
        ExportError::MissingMedia(42).to_string(),
        "clip references missing media item 42"
    );
    assert_eq!(
        ExportError::FontNotFound("tried /x".into()).to_string(),
        "cannot burn titles, no font file found: tried /x"
    );
    let spawn = ExportError::Spawn(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no ffmpeg",
    ));
    assert_eq!(
        spawn.to_string(),
        "could not run ffmpeg (is FFmpeg installed?): no ffmpeg"
    );
    assert_eq!(
        ExportError::Failed("boom".into()).to_string(),
        "ffmpeg export failed: boom"
    );
    assert_eq!(ExportError::Cancelled.to_string(), "export cancelled");
    assert_eq!(
        ExportError::EncoderUnavailable("use software".into()).to_string(),
        "use software"
    );
    assert_eq!(
        ExportError::Render("mux".into()).to_string(),
        "export render failed: mux"
    );
    assert_eq!(
        ExportError::UnsupportedP1("keyframes".into()).to_string(),
        "keyframes"
    );
}

#[test]
fn flatten_rejects_unknown_timeline_and_missing_media_skips_unlinked() {
    let (mut project, tl) = project_with_media();
    assert!(matches!(
        flatten_timeline(&project, BAD_TL),
        Err(ExportError::EmptyTimeline)
    ));

    // A media clip with no media link is skipped, not exported.
    project.timelines[0].tracks[0]
        .clips
        .push(Clip::basic(777, ClipKind::Video, 3.0, 2.0));
    let segments = flatten_timeline(&project, tl).unwrap();
    assert_eq!(segments.len(), 1);

    // A clip pointing at media that is not in the library is an
    // explicit error naming the id.
    let mut dangling = Clip::basic(778, ClipKind::Video, 5.0, 2.0);
    dangling.media_id = Some(4242);
    project.timelines[0].tracks[0].clips.push(dangling);
    assert!(matches!(
        flatten_timeline(&project, tl),
        Err(ExportError::MissingMedia(4242))
    ));

    // run_export surfaces the same rejects before spawning ffmpeg.
    let err = run_export(
        &project,
        BAD_TL,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::EmptyTimeline), "{err}");
    let err = run_export(
        &project,
        tl,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::MissingMedia(4242)), "{err}");
}

#[test]
fn flatten_text_and_cues_unknown_empty_and_subtitle_default_style() {
    let (mut project, tl) = project_with_media();
    let segments = flatten_timeline(&project, tl).unwrap();

    // Unknown timeline: empty, not an error (burn/cue helpers).
    assert!(flatten_burn_text(&project, BAD_TL, &segments, true).is_empty());
    assert!(flatten_subtitle_cues(&project, BAD_TL, &segments).is_empty());

    // Blank title and blank subtitle are skipped; a subtitle
    // without an explicit style burns with the subtitle default.
    add_track_clip(
        &mut project,
        "Titles",
        text_clip(ClipKind::Text, 0.0, 2.0, Some("   ")),
    );
    add_track_clip(
        &mut project,
        "Titles",
        text_clip(ClipKind::Text, 0.0, 2.0, None),
    );
    add_track_clip(
        &mut project,
        "Subtitles",
        text_clip(ClipKind::Subtitle, 0.5, 1.0, Some("")),
    );
    add_track_clip(
        &mut project,
        "Subtitles",
        text_clip(ClipKind::Subtitle, 1.0, 1.0, Some("你好")),
    );

    let burn = flatten_burn_text(&project, tl, &segments, true);
    assert_eq!(burn.len(), 1, "{burn:?}");
    assert_eq!(burn[0].text, "你好");
    assert_eq!(burn[0].style, TextStyle::subtitle_default());
    // Subtitles default to no box background (AGENTS §6).
    assert!(!burn[0].style.box_background);

    let cues = flatten_subtitle_cues(&project, tl, &segments);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_secs, cues[0].end_secs), (1.0, 2.0));

    // Cues from different tracks come back sorted by start.
    add_track_clip(
        &mut project,
        "Subtitles 2",
        text_clip(ClipKind::Subtitle, 0.25, 0.5, Some("earlier")),
    );
    let cues = flatten_subtitle_cues(&project, tl, &segments);
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0].text, "earlier");
    assert_eq!(cues[1].text, "你好");
}

#[test]
fn has_subtitles_visible_hidden_blank_and_unknown() {
    let (mut project, tl) = project_with_media();
    assert!(!has_subtitles(&project, tl));
    assert!(!has_subtitles(&project, BAD_TL));

    // A title clip does not count.
    add_track_clip(
        &mut project,
        "Titles",
        text_clip(ClipKind::Text, 0.0, 2.0, Some("hi")),
    );
    assert!(!has_subtitles(&project, tl));

    // Blank subtitle text does not count.
    add_track_clip(
        &mut project,
        "Subtitles",
        text_clip(ClipKind::Subtitle, 0.0, 1.0, Some("  ")),
    );
    assert!(!has_subtitles(&project, tl));

    add_track_clip(
        &mut project,
        "Subtitles",
        text_clip(ClipKind::Subtitle, 1.0, 1.0, Some("cue")),
    );
    assert!(has_subtitles(&project, tl));

    // Hiding the subtitle track hides the cues from export.
    project.timelines[0]
        .tracks
        .iter_mut()
        .find(|t| t.name == "Subtitles")
        .unwrap()
        .visible = false;
    assert!(!has_subtitles(&project, tl));
}

#[test]
fn drawtext_align_anchor_variants() {
    let title = |align, anchor| ExportTitle {
        text: "t".into(),
        start_secs: 0.0,
        end_secs: 1.0,
        style: TextStyle {
            align,
            anchor,
            ..Default::default()
        },
        text_file: Some(PathBuf::from("/tmp/t.txt")),
        offset_x: 0.0,
        offset_y: 0.0,
    };
    let font = Path::new("/fonts/test.ttf");
    let filter = drawtext_filter(&title(TextAlign::Left, TitleAnchor::Top), font);
    assert!(filter.contains(":x=w*0.05:y=h*0.06:"), "{filter}");
    let filter = drawtext_filter(&title(TextAlign::Right, TitleAnchor::Center), font);
    assert!(
        filter.contains(":x=w-text_w-w*0.05:y=(h-text_h)/2:"),
        "{filter}"
    );
    let filter = drawtext_filter(&title(TextAlign::Center, TitleAnchor::Bottom), font);
    assert!(
        filter.contains(":x=(w-text_w)/2:y=h-text_h-h*0.08:"),
        "{filter}"
    );
}

#[test]
fn build_args_speed_without_audio_and_hardware_encoder() {
    let segments = vec![
        ExportSegment {
            source_path: "a.mp4".into(),
            source_in_secs: 0.0,
            duration_secs: 2.0,
            timeline_start_secs: 0.0,
            speed: 2.0,
        },
        ExportSegment {
            source_path: "b.mp4".into(),
            source_in_secs: 0.0,
            duration_secs: 2.0,
            timeline_start_secs: 2.0,
            speed: 1.0,
        },
    ];
    // Silent export with a speed change: video retimed, no audio
    // labels anywhere in the filter graph.
    let settings = ExportSettings {
        include_audio: false,
        ..Default::default()
    };
    let args = build_ffmpeg_args(
        &segments,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    );
    let joined = args.join(" ");
    assert!(joined.contains("[0:v]setpts=PTS/2.000000[v0]"), "{joined}");
    assert!(joined.contains("[1:v]null[v1]"), "{joined}");
    assert!(joined.contains("concat=n=2:v=1:a=0[v]"), "{joined}");
    assert!(!joined.contains("atempo"), "{joined}");
    assert!(!joined.contains("[a]"), "{joined}");
    assert!(!joined.contains("-c:a"), "{joined}");

    // Hardware encoder names reach the args without a CRF (the
    // libav exporter is what actually honors them; run_export
    // rejects them on this path).
    let settings = ExportSettings {
        encoder: strandcut_core::ExportEncoder::Nvenc,
        ..Default::default()
    };
    let args = build_ffmpeg_args(
        &segments[..1],
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    );
    let joined = args.join(" ");
    assert!(joined.contains("-c:v h264_nvenc"), "{joined}");
    assert!(!joined.contains("-crf"), "{joined}");
}

/// The only test in this binary that touches process env
/// (STRANDCUT_FONT / PATH), so parallel tests cannot race it:
/// every other test here either is pure or fails before
/// font discovery / ffmpeg spawn.
#[cfg(unix)]
#[test]
fn font_discovery_and_run_export_failure_injection() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("env");
    let saved_font = std::env::var_os("STRANDCUT_FONT");
    let saved_path = std::env::var_os("PATH");

    // Explicit configured font that exists wins.
    let font_file = dir.join("font.ttf");
    std::fs::write(&font_file, b"not really a font").unwrap();
    let settings = ExportSettings {
        font_path: Some(font_file.clone()),
        ..Default::default()
    };
    assert_eq!(discover_font(&settings).unwrap(), font_file);

    // STRANDCUT_FONT pointing at an existing file is honored;
    // pointing nowhere is an explicit error naming the value.
    std::env::set_var("STRANDCUT_FONT", &font_file);
    assert_eq!(
        discover_font(&ExportSettings::default()).unwrap(),
        font_file
    );
    let missing = dir.join("missing.ttf");
    std::env::set_var("STRANDCUT_FONT", &missing);
    let err = discover_font(&ExportSettings::default()).unwrap_err();
    assert!(matches!(err, ExportError::FontNotFound(_)), "{err}");
    assert!(err.to_string().contains("STRANDCUT_FONT="), "{err}");
    assert!(err.to_string().contains("missing.ttf"), "{err}");

    // No override: a system candidate when one exists on this
    // machine, otherwise an error listing what was tried.
    std::env::remove_var("STRANDCUT_FONT");
    match discover_font(&ExportSettings::default()) {
        Ok(found) => assert!(font_candidates().contains(&found), "{found:?}"),
        Err(err) => {
            assert!(matches!(err, ExportError::FontNotFound(_)), "{err}");
            assert!(err.to_string().contains("tried"), "{err}");
        }
    }

    // --- run_export against a fake ffmpeg on PATH ---
    // Title + subtitle (burn+embed) so the temp title/subtitle
    // files are written before ffmpeg runs.
    let (mut project, tl) = project_with_media();
    add_track_clip(
        &mut project,
        "Titles",
        text_clip(ClipKind::Text, 0.0, 2.0, Some("标题")),
    );
    add_track_clip(
        &mut project,
        "Subtitles",
        text_clip(ClipKind::Subtitle, 0.5, 1.0, Some("字幕")),
    );
    let settings = ExportSettings {
        font_path: Some(font_file.clone()),
        subtitle_mode: SubtitleExportMode::Both,
        ..Default::default()
    };
    let output = dir.join("out.mp4");

    let fake_bin = dir.join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let write_fake_ffmpeg = |script: &str| {
        let path = fake_bin.join("ffmpeg");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    std::env::set_var("PATH", &fake_bin);

    // Unknown encoder in stderr maps to EncoderUnavailable.
    write_fake_ffmpeg("#!/bin/sh\necho \"Unknown encoder 'libx264'\" >&2\nexit 1\n");
    let err = run_export(&project, tl, &dir, &output, &settings).unwrap_err();
    assert!(matches!(err, ExportError::EncoderUnavailable(_)), "{err}");
    assert!(err.to_string().contains("libx264"), "{err}");
    assert!(
        err.to_string().contains("not found in this FFmpeg build"),
        "{err}"
    );

    // Any other non-zero exit maps to Failed with the stderr tail.
    write_fake_ffmpeg("#!/bin/sh\necho 'disk full while writing' >&2\nexit 3\n");
    let err = run_export(&project, tl, &dir, &output, &settings).unwrap_err();
    assert!(matches!(err, ExportError::Failed(_)), "{err}");
    assert!(err.to_string().contains("disk full"), "{err}");

    // No ffmpeg on PATH at all maps to Spawn.
    std::fs::remove_file(fake_bin.join("ffmpeg")).unwrap();
    let err = run_export(&project, tl, &dir, &output, &settings).unwrap_err();
    assert!(matches!(err, ExportError::Spawn(_)), "{err}");
    assert!(err.to_string().contains("could not run ffmpeg"), "{err}");

    // A fake ffmpeg that succeeds completes the export (temp
    // title/subtitle files written and cleaned up by run_export).
    write_fake_ffmpeg("#!/bin/sh\nexit 0\n");
    run_export(&project, tl, &dir, &output, &settings).unwrap();

    match saved_font {
        Some(value) => std::env::set_var("STRANDCUT_FONT", value),
        None => std::env::remove_var("STRANDCUT_FONT"),
    }
    match saved_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

//! Tests for export (moved from inline mod tests, engineering batch A).
use super::*;
use strandcut_core::{Clip, MediaItem, MediaKind};

fn project_with_two_clips() -> (Project, TimelineId) {
    let mut project = Project::new("export-test");
    let timeline_id = project.active_timeline_id.unwrap();
    for (name, path) in [("a", "a.mp4"), ("b", "b.mp4")] {
        let media_id = project.alloc_id();
        project.media.push(MediaItem {
            id: media_id,
            path: path.into(),
            kind: MediaKind::Video,
            duration_secs: Some(10.0),
            width: None,
            height: None,
        });
        let clip_id = project.alloc_id();
        let start = if name == "a" { 0.0 } else { 3.0 };
        project.timelines[0].tracks[0].clips.push(Clip {
            id: clip_id,
            kind: ClipKind::Video,
            media_id: Some(media_id),
            name: name.into(),
            start_secs: start,
            duration_secs: 3.0,
            source_in_secs: 1.5,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        });
    }
    (project, timeline_id)
}

#[test]
fn flatten_and_build_args() {
    let (project, timeline_id) = project_with_two_clips();
    let segments = flatten_timeline(&project, timeline_id).unwrap();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].source_path, "a.mp4");
    assert_eq!(segments[0].source_in_secs, 1.5);

    let args = build_ffmpeg_args(
        &segments,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(
        joined.contains("-ss 1.500000 -t 3.000000 -i /proj/a.mp4"),
        "{joined}"
    );
    assert!(joined.contains("concat=n=2:v=1:a=1[v][a]"), "{joined}");
    assert!(joined.contains("-c:v libx264"), "{joined}");
    assert!(joined.ends_with("/proj/out.mp4"), "{joined}");
}

#[test]
fn subprocess_args_map_export_settings() {
    let (project, timeline_id) = project_with_two_clips();
    let segments = flatten_timeline(&project, timeline_id).unwrap();
    let settings = ExportSettings {
        crf: 24,
        output_width: Some(1280),
        output_height: Some(720),
        fps: Some(24.0),
        audio_bitrate_kbps: 96,
        ..Default::default()
    };
    let args = build_ffmpeg_args(
        &segments,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(
        joined.contains("[v]scale=1280:720:flags=lanczos,fps=24[vout]"),
        "{joined}"
    );
    assert!(joined.contains("-map [vout]"), "{joined}");
    assert!(joined.contains("-b:a 96k"), "{joined}");
    assert!(joined.contains("-c:v libx264 -crf 24"), "{joined}");

    // Default settings keep source size/fps (no scale/fps
    // filter) but still pin CRF and audio bitrate.
    let args = build_ffmpeg_args(
        &segments,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(!joined.contains("scale="), "{joined}");
    assert!(joined.contains("-crf 18"), "{joined}");
    assert!(joined.contains("-b:a 160k"), "{joined}");
}

#[test]
fn from_preferences_resolves_against_canvas() {
    use strandcut_core::ExportResolution;
    let prefs = ExportPreferences {
        resolution: ExportResolution::P720,
        fps: Some(24.0),
        crf: 26,
        encoder: VideoEncoder::Nvenc,
        audio_bitrate_kbps: 128,
        codec: strandcut_core::ExportCodec::H264,
        container: ExportContainer::Mp4,
        pixel_format: ExportPixelFormat::Yuv420p,
        subtitles: strandcut_core::SubtitleExportMode::Burn,
    };
    // Portrait canvas at the 720 tier -> 720x1280.
    let settings = ExportSettings::from_preferences(&prefs, (1080, 1920, 30.0));
    assert_eq!(settings.output_width, Some(720));
    assert_eq!(settings.output_height, Some(1280));
    assert_eq!(settings.fps, Some(24.0));
    assert_eq!(settings.crf, 26);
    assert_eq!(settings.encoder, VideoEncoder::Nvenc);
    assert_eq!(settings.audio_bitrate_kbps, 128);

    // Default preferences pin nothing (canvas/source behavior).
    let settings =
        ExportSettings::from_preferences(&ExportPreferences::default(), (1920, 1080, 30.0));
    assert_eq!(settings.output_width, None);
    assert_eq!(settings.fps, None);
}

#[test]
fn subprocess_export_rejects_hardware_encoder_explicitly() {
    let (project, timeline_id) = project_with_two_clips();
    let settings = ExportSettings {
        encoder: VideoEncoder::Nvenc,
        ..Default::default()
    };
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::EncoderUnavailable(_)), "{err}");
}

#[test]
fn hardware_encoder_names() {
    assert_eq!(VideoEncoder::Nvenc.ffmpeg_name(), "h264_nvenc");
    assert_eq!(VideoEncoder::QuickSync.ffmpeg_name(), "h264_qsv");
    assert_eq!(VideoEncoder::Amf.ffmpeg_name(), "h264_amf");
}

fn add_title(project: &mut Project, start: f64, duration: f64, text: &str) {
    // Titles live on their own track above the media track.
    if project.timelines[0].tracks.len() < 2 {
        let track_id = project.alloc_id();
        project.timelines[0]
            .tracks
            .insert(0, strandcut_core::Track::new(track_id, "Titles"));
    }
    let clip_id = project.alloc_id();
    project.timelines[0].tracks[0].clips.push(Clip {
        id: clip_id,
        kind: ClipKind::Text,
        media_id: None,
        name: "title".into(),
        start_secs: start,
        duration_secs: duration,
        source_in_secs: 0.0,
        text: Some(text.into()),
        text_style: Some(strandcut_core::TextStyle {
            font_size_px: 64.0,
            color: "#FFCC00".into(),
            ..Default::default()
        }),
        opacity: 1.0,
        p1: Default::default(),
    });
}

#[test]
fn titles_map_through_gap_compression() {
    // Media clips at [0,3) and [3,6) in the fixture; move the
    // second to [5,8) leaving a 2s gap, title spans [2,6).
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[1].start_secs = 5.0;
    add_title(&mut project, 2.0, 4.0, "你好: 100%\n第二行");
    // Title entirely over the gap [3.2, 4.8): must not appear.
    add_title(&mut project, 3.2, 1.6, "gap only");

    let segments = flatten_timeline(&project, timeline_id).unwrap();
    let titles = flatten_titles(&project, timeline_id, &segments);
    // [2,3) on segment 1 -> export [2,3); [5,6) on segment 2
    // (export offset 3) -> export [3,4).
    assert_eq!(titles.len(), 2, "{titles:?}");
    assert_eq!((titles[0].start_secs, titles[0].end_secs), (2.0, 3.0));
    assert_eq!((titles[1].start_secs, titles[1].end_secs), (3.0, 4.0));
    assert_eq!(titles[0].style.font_size_px, 64.0);
}

#[test]
fn drawtext_filter_uses_textfile_and_escapes_paths() {
    // Windows-style paths: drive colon and backslashes escaped.
    assert_eq!(
        escape_filter_path(Path::new(r"C:\Windows\Fonts\msyh.ttc")),
        r"'C\:/Windows/Fonts/msyh.ttc'"
    );
    assert_eq!(
        escape_filter_path(Path::new("/tmp/it's.txt")),
        r#"'/tmp/it'\\\''s.txt'"#
    );
    let title = ExportTitle {
        // Every character that breaks inline drawtext text=.
        text: "It's 100%: [a],b;c\\d\n第二行".into(),
        start_secs: 1.0,
        end_secs: 3.5,
        style: strandcut_core::TextStyle {
            font_size_px: 64.0,
            color: "#FFCC00".into(),
            ..Default::default()
        },
        text_file: Some(PathBuf::from(r"C:\Users\a b\title-0.txt")),
        offset_x: 0.0,
        offset_y: 0.0,
    };
    let filter = drawtext_filter(&title, Path::new(r"C:\Windows\Fonts\msyh.ttc"));
    assert!(
        filter.contains(r"fontfile='C\:/Windows/Fonts/msyh.ttc'"),
        "{filter}"
    );
    assert!(
        filter.contains(r"textfile='C\:/Users/a b/title-0.txt'"),
        "{filter}"
    );
    assert!(filter.contains("expansion=none"), "{filter}");
    assert!(filter.contains("fontsize=64"), "{filter}");
    assert!(filter.contains("fontcolor=0xFFCC00"), "{filter}");
    assert!(
        filter.contains(r"enable='between(t\,1.000\,3.500)'"),
        "{filter}"
    );
    // Raw title text never enters the filter graph.
    assert!(!filter.contains("100%"), "{filter}");

    // Full arg list chains drawtext after concat and maps [vout].
    let (mut project, timeline_id) = project_with_two_clips();
    add_title(&mut project, 0.0, 3.0, "hi");
    let segments = flatten_timeline(&project, timeline_id).unwrap();
    let mut titles = flatten_titles(&project, timeline_id, &segments);
    titles[0].text_file = Some(PathBuf::from("/tmp/title-0.txt"));
    let args = build_ffmpeg_args_with_titles(
        &segments,
        &titles,
        Some(Path::new("/fonts/NotoSansCJK-Regular.ttc")),
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(
        joined.contains("concat=n=2:v=1:a=1[v][a];[v]drawtext="),
        "{joined}"
    );
    assert!(
        joined.contains("[vout] -map [a]") || joined.contains("-map [vout]"),
        "{joined}"
    );
}

#[test]
fn missing_font_with_titles_is_an_error_not_silent_drop() {
    let (mut project, timeline_id) = project_with_two_clips();
    add_title(&mut project, 0.0, 3.0, "hi");
    let settings = ExportSettings {
        font_path: Some(PathBuf::from("/nonexistent/font.ttf")),
        ..Default::default()
    };
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::FontNotFound(_)), "{err}");
}

#[test]
fn subprocess_export_rejects_p1_features_explicitly() {
    use strandcut_core::{
        Effect, EffectKind, Keyframe, KeyframeProperty, Transition, TransitionKind,
    };
    // Keyframes.
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[1]
        .p1
        .keyframes
        .upsert(KeyframeProperty::Opacity, Keyframe::new(0.0, 0.0));
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::UnsupportedP1(_)), "{err}");
    assert!(err.to_string().contains("keyframes"), "{err}");
    assert!(err.to_string().contains("libav"), "{err}");

    // Transition + active effect + volume are named too.
    let (mut project, timeline_id) = project_with_two_clips();
    let clip = &mut project.timelines[0].tracks[0].clips[1];
    clip.p1.transition_in = Some(Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    });
    clip.p1.effects.push(Effect {
        value: 0.0,
        ..Effect::new(EffectKind::Saturation)
    });
    clip.p1.volume = 0.5;
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    let message = err.to_string();
    assert!(message.contains("transitions"), "{message}");
    assert!(message.contains("effects"), "{message}");
    assert!(message.contains("clip volume"), "{message}");

    // Track mixer state + muted flattened track are
    // refused by name (batch 6).
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].pan = -0.5;
    project.timelines[0].tracks[0].muted = true;
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    let message = err.to_string();
    assert!(message.contains("track mixer (gain/pan/solo)"), "{message}");
    assert!(message.contains("muted export track"), "{message}");

    // Active grade effect (multi-param) is refused as
    // effects; neutral grade passes through.
    let (mut project, timeline_id) = project_with_two_clips();
    let mut grade = Effect::new(EffectKind::Grade);
    grade.set_param(0, 0.5);
    project.timelines[0].tracks[0].clips[0]
        .p1
        .effects
        .push(grade);
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("effects"), "{err}");

    // Neutral/disabled effect alone does not block export
    // (it is an exact pass-through).
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[0]
        .p1
        .effects
        .push(Effect::new(EffectKind::Blur));
    // Export proceeds to flatten/ffmpeg; with nonexistent
    // media it fails as Spawn/Failed, not UnsupportedP1.
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(!matches!(err, ExportError::UnsupportedP1(_)), "{err}");
}

fn add_subtitle(project: &mut Project, start: f64, duration: f64, text: &str) {
    if !project.timelines[0]
        .tracks
        .iter()
        .any(|t| t.name == "Subtitles")
    {
        let track_id = project.alloc_id();
        project.timelines[0]
            .tracks
            .insert(0, strandcut_core::Track::new(track_id, "Subtitles"));
    }
    let clip_id = project.alloc_id();
    let track = project.timelines[0]
        .tracks
        .iter_mut()
        .find(|t| t.name == "Subtitles")
        .unwrap();
    track.clips.push(Clip {
        id: clip_id,
        kind: ClipKind::Subtitle,
        media_id: None,
        name: "cue".into(),
        start_secs: start,
        duration_secs: duration,
        source_in_secs: 0.0,
        text: Some(text.into()),
        text_style: Some(strandcut_core::TextStyle::subtitle_default()),
        opacity: 1.0,
        p1: Default::default(),
    });
}

#[test]
fn subprocess_args_speed_codec_and_embed() {
    // Constant 2x on first clip: input -t reads source span
    // (3s timeline x2 = 6s source), setpts/atempo retime.
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[0].p1.speed = 2.0;
    add_subtitle(&mut project, 0.5, 1.0, "你好字幕");
    let segments = flatten_timeline(&project, timeline_id).unwrap();
    assert_eq!(segments[0].speed, 2.0);
    // Subtitle cue maps through gap compression (no gap here).
    let cues = flatten_subtitle_cues(&project, timeline_id, &segments);
    assert_eq!(cues.len(), 1);
    assert_eq!((cues[0].start_secs, cues[0].end_secs), (0.5, 1.5));
    let burn = flatten_burn_text(&project, timeline_id, &segments, true);
    assert_eq!(burn.len(), 1);
    assert!(!burn[0].style.box_background);
    assert!(flatten_burn_text(&project, timeline_id, &segments, false).is_empty());

    let settings = ExportSettings {
        codec: ExportCodec::Hevc,
        subtitle_mode: SubtitleExportMode::Both,
        ..Default::default()
    };
    let mut burn = burn;
    burn[0].text_file = Some(PathBuf::from("/tmp/sub-0.txt"));
    let args = build_ffmpeg_args_full(
        &segments,
        &burn,
        Some(Path::new("/fonts/NotoSansCJK-Regular.ttc")),
        Some(Path::new("/tmp/subs.srt")),
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(joined.contains("-t 6.000000 -i /proj/a.mp4"), "{joined}");
    assert!(joined.contains("[0:v]setpts=PTS/2.000000[v0]"), "{joined}");
    assert!(joined.contains("[0:a]atempo=2.000000[a0]"), "{joined}");
    assert!(joined.contains("[1:v]null[v1]"), "{joined}");
    assert!(!joined.contains("box=1"), "{joined}");
    assert!(joined.contains("-map 2:s -c:s mov_text"), "{joined}");
    assert!(
        joined.contains("-c:v libx265 -crf 18 -preset medium -tag:v hvc1"),
        "{joined}"
    );

    // AV1: libsvtav1, CRF mapped +12, preset 8, no hvc1.
    let settings = ExportSettings {
        codec: ExportCodec::Av1,
        ..Default::default()
    };
    let args = build_ffmpeg_args(
        &segments,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &settings,
    );
    let joined = args.join(" ").replace('\\', "/");
    assert!(
        joined.contains("-c:v libsvtav1 -crf 30 -preset 8"),
        "{joined}"
    );
    assert!(!joined.contains("hvc1"), "{joined}");

    // atempo decomposition stays inside 0.5..=2.0 factors.
    assert_eq!(atempo_chain(4.0), "atempo=2.0,atempo=2.000000");
    assert_eq!(atempo_chain(0.25), "atempo=0.5,atempo=0.500000");
    assert_eq!(atempo_chain(1.5), "atempo=1.500000");
}

#[test]
fn subprocess_export_rejects_speed_curve_but_not_constant() {
    use strandcut_core::{Keyframe, KeyframeProperty};
    // Curve -> explicit UnsupportedP1 naming speed curves.
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[0]
        .p1
        .keyframes
        .upsert(KeyframeProperty::Speed, Keyframe::new(0.0, 1.0));
    project.timelines[0].tracks[0].clips[0]
        .p1
        .keyframes
        .upsert(KeyframeProperty::Speed, Keyframe::new(1.0, 2.0));
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::UnsupportedP1(_)), "{err}");
    assert!(err.to_string().contains("speed curves"), "{err}");

    // Constant speed proceeds (fails later on missing media,
    // not as UnsupportedP1).
    let (mut project, timeline_id) = project_with_two_clips();
    project.timelines[0].tracks[0].clips[0].p1.speed = 2.0;
    let err = run_export(
        &project,
        timeline_id,
        Path::new("/proj"),
        Path::new("/proj/out.mp4"),
        &ExportSettings::default(),
    )
    .unwrap_err();
    assert!(!matches!(err, ExportError::UnsupportedP1(_)), "{err}");
}

/// Default-build subprocess path end-to-end (guarded on
/// ffmpeg presence): 2x constant speed, subtitle burn+embed,
/// HEVC hvc1; then AV1. Synthetic 320x240 media only.
#[test]
fn subprocess_export_speed_subtitles_and_codecs_end_to_end() {
    use std::process::Command as Proc;
    if Proc::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "strandcut-subprocess-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let media = dir.join("blue.mp4");
    let status = Proc::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=320x240:rate=30:duration=2",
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
        .arg(&media)
        .status()
        .unwrap();
    assert!(status.success());

    let mut project = Project::new("subprocess-e2e");
    let timeline_id = project.active_timeline_id.unwrap();
    let media_id = project.alloc_id();
    project.media.push(MediaItem {
        id: media_id,
        path: media.to_string_lossy().into_owned(),
        kind: MediaKind::Video,
        duration_secs: Some(2.0),
        width: Some(320),
        height: Some(240),
    });
    let mut clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 1.0);
    clip.media_id = Some(media_id);
    clip.p1.speed = 2.0;
    project.timelines[0].tracks[0].clips.push(clip);
    add_subtitle(&mut project, 0.1, 0.8, "你好字幕 Subtitle");

    let probe = |path: &Path| -> String {
        let out = Proc::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,codec_name,codec_tag_string",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    // HEVC + burn + embed.
    let output = dir.join("hevc.mp4");
    let settings = ExportSettings {
        codec: ExportCodec::Hevc,
        subtitle_mode: SubtitleExportMode::Both,
        ..Default::default()
    };
    run_export(&project, timeline_id, &dir, &output, &settings).unwrap();
    let text = probe(&output);
    assert!(text.contains("hevc,video,hvc1"), "{text}");
    assert!(text.contains("mov_text,subtitle"), "{text}");
    let duration: f64 = text
        .lines()
        .filter_map(|l| l.trim().parse::<f64>().ok())
        .next_back()
        .unwrap_or(0.0);
    assert!((duration - 1.0).abs() < 0.2, "duration {duration}: {text}");
    let extract = Proc::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args(["-map", "0:s:0", "-f", "srt", "-"])
        .output()
        .unwrap();
    assert!(extract.status.success());
    assert!(String::from_utf8_lossy(&extract.stdout).contains("你好字幕 Subtitle"));

    // AV1 + no subtitles.
    let output = dir.join("av1.mp4");
    let settings = ExportSettings {
        codec: ExportCodec::Av1,
        subtitle_mode: SubtitleExportMode::None,
        ..Default::default()
    };
    match run_export(&project, timeline_id, &dir, &output, &settings) {
        Ok(()) => {
            let text = probe(&output);
            assert!(text.contains("av1,video"), "{text}");
            assert!(!text.contains("mov_text"), "{text}");
        }
        Err(ExportError::EncoderUnavailable(message)) => {
            eprintln!("AV1 encoder unavailable here: {message}");
        }
        Err(error) => panic!("AV1 subprocess export failed: {error}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn empty_timeline_errors() {
    let project = Project::new("empty");
    let timeline_id = project.active_timeline_id.unwrap();
    assert!(matches!(
        flatten_timeline(&project, timeline_id),
        Err(ExportError::EmptyTimeline)
    ));
}

//! Tests for libav_export (moved from inline mod tests, engineering batch A).
use super::*;
use std::process::Command as ProcCommand;
use strandcut_core::{MediaItem, MediaKind, TextStyle, Track};

fn ffmpeg_ok() -> bool {
    ProcCommand::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn temp_path(tag: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "strandcut-libav-export-{tag}-{}-{}.{ext}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn make_color_media(tag: &str, color: &str, freq: u32) -> PathBuf {
    let path = temp_path(tag, "mp4");
    let status = ProcCommand::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c={color}:size=320x240:rate=30:duration=2"),
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={freq}:duration=2"),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn make_alpha_png() -> PathBuf {
    let path = temp_path("alpha", "png");
    let status = ProcCommand::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=green@0.5:size=320x240,format=rgba",
            "-frames:v",
            "1",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

/// Canvas 320x240@30. Tracks top->bottom: Titles, red
/// (opacity 0.5, 880Hz), alpha PNG, blue (440Hz). Clips at
/// [offset, offset+2).
fn project_fixture(offset: f64, mute_red: bool) -> (Project, TimelineId, Vec<PathBuf>) {
    let blue = make_color_media("blue", "blue", 440);
    let red = make_color_media("red", "red", 880);
    let png = make_alpha_png();
    let mut project = Project::new("libav-export-test");
    let timeline_id = project.active_timeline_id.unwrap();
    project.timelines[0].width = 320;
    project.timelines[0].height = 240;
    project.timelines[0].fps = 30.0;
    project.timelines[0].tracks.clear();
    let mut files = vec![blue.clone(), red.clone(), png.clone()];
    let add_media = |project: &mut Project, path: &Path, kind: MediaKind| {
        let id = project.alloc_id();
        project.media.push(MediaItem {
            id,
            path: path.to_string_lossy().into_owned(),
            kind,
            duration_secs: Some(2.0),
            width: Some(320),
            height: Some(240),
        });
        id
    };
    let blue_id = add_media(&mut project, &blue, MediaKind::Video);
    let red_id = add_media(&mut project, &red, MediaKind::Video);
    let png_id = add_media(&mut project, &png, MediaKind::Image);
    let mk_clip =
        |project: &mut Project, kind: ClipKind, media_id: Option<u64>, opacity: f64| -> Clip {
            Clip {
                id: project.alloc_id(),
                kind,
                media_id,
                name: "clip".into(),
                start_secs: offset,
                duration_secs: 2.0,
                source_in_secs: 0.0,
                text: None,
                text_style: None,
                opacity,
                p1: Default::default(),
            }
        };
    // Bottom: blue.
    let mut track = Track::new(project.alloc_id(), "Blue");
    let clip = mk_clip(&mut project, ClipKind::Video, Some(blue_id), 1.0);
    track.clips.push(clip);
    project.timelines[0].tracks.push(track);
    // Alpha PNG.
    let mut track = Track::new(project.alloc_id(), "Overlay");
    let clip = mk_clip(&mut project, ClipKind::Image, Some(png_id), 1.0);
    track.clips.push(clip);
    project.timelines[0].tracks.insert(0, track);
    // Red half opacity.
    let mut track = Track::new(project.alloc_id(), "Red");
    track.muted = mute_red;
    let clip = mk_clip(&mut project, ClipKind::Video, Some(red_id), 0.5);
    track.clips.push(clip);
    project.timelines[0].tracks.insert(0, track);
    // Title on top.
    let mut track = Track::new(project.alloc_id(), "Titles");
    let mut clip = mk_clip(&mut project, ClipKind::Text, None, 1.0);
    clip.text = Some("你好 Strandcut: 100%".into());
    clip.text_style = Some(TextStyle {
        font_size_px: 36.0,
        color: "#FFCC00".into(),
        ..Default::default()
    });
    track.clips.push(clip);
    project.timelines[0].tracks.insert(0, track);
    files.push(temp_path("out", "mp4"));
    (project, timeline_id, files)
}

fn goertzel(samples: &[f32], rate: f64, freq: f64) -> f64 {
    let n = samples.len() as f64;
    let k = (n * freq / rate).round();
    let omega = 2.0 * std::f64::consts::PI * k / n;
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in samples {
        let s0 = x as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

fn exported_audio_powers(path: &Path) -> (f64, f64, f64) {
    let mut decoder = LibavDecoder::open(path).unwrap();
    decoder.set_want_video(false);
    decoder.set_audio_output(48_000, 2);
    let mut mono = Vec::new();
    while let Some(chunk) = decoder.next_audio_chunk().unwrap() {
        for frame in chunk.samples.as_chunks::<2>().0 {
            mono.push(frame[0]);
        }
    }
    assert!(mono.len() > 48_000, "audio samples {}", mono.len());
    (
        goertzel(&mono, 48_000.0, 440.0),
        goertzel(&mono, 48_000.0, 880.0),
        goertzel(&mono, 48_000.0, 660.0),
    )
}

#[test]
fn libav_export_composites_mixes_and_burns_title() {
    if !ffmpeg_ok() {
        return;
    }
    // 0.5s leading gap -> black frames + silence, total 2.5s.
    let (project, timeline_id, files) = project_fixture(0.5, false);
    let output = files.last().unwrap().clone();
    let cancel = AtomicBool::new(false);
    let mut progress_values = Vec::new();
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &ExportSettings::default(),
        &mut |f| progress_values.push(f),
        &cancel,
    )
    .unwrap();
    assert!(progress_values.len() > 10);
    assert!(progress_values.windows(2).all(|w| w[1] >= w[0]));
    assert_eq!(*progress_values.last().unwrap(), 1.0);

    let mut decoder = LibavDecoder::open(&output).unwrap();
    assert!(decoder.has_video() && decoder.has_audio());
    let duration = decoder.duration_secs().unwrap();
    assert!((duration - 2.5).abs() < 0.15, "duration {duration}");

    // Gap frame is black.
    let gap = decoder.frame_at(0.25).unwrap().unwrap();
    assert_eq!((gap.width, gap.height), (320, 240));
    let [r, g, b, _] = gap.pixel(160, 60);
    assert!(r < 25 && g < 25 && b < 25, "gap pixel {r},{g},{b}");

    // Composite center-top: blue -> green@0.5 -> red@0.5.
    // The lavfi color source stores the PNG premultiplied
    // (0,128,0,127), so green lands at ~32 after both
    // blends; blue showing through (64) proves alpha-over.
    let frame = decoder.frame_at(1.5).unwrap().unwrap();
    let [r, g, b, _] = frame.pixel(160, 60);
    assert!(
        (r as i32 - 128).abs() < 30 && (g as i32 - 32).abs() < 25 && (b as i32 - 64).abs() < 30,
        "composite pixel {r},{g},{b}"
    );
    // Title: yellow-ish pixels in the bottom band.
    let mut yellow = 0usize;
    for y in 170..240 {
        for x in 0..320 {
            let [r, g, b, _] = frame.pixel(x, y);
            if r > 180 && g > 130 && b < 110 {
                yellow += 1;
            }
        }
    }
    assert!(yellow > 100, "title yellow pixels {yellow}");

    // Both tones present in the mix.
    let (p440, p880, p660) = exported_audio_powers(&output);
    assert!(p440 > p660 * 20.0, "440 power {p440} vs 660 {p660}");
    assert!(p880 > p660 * 20.0, "880 power {p880} vs 660 {p660}");
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn libav_export_muted_track_excluded_and_cancel_removes_partial() {
    if !ffmpeg_ok() {
        return;
    }
    let (project, timeline_id, files) = project_fixture(0.0, true);
    let output = files.last().unwrap().clone();
    let cancel = AtomicBool::new(false);
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &ExportSettings::default(),
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    let (p440, p880, p660) = exported_audio_powers(&output);
    assert!(p440 > p660 * 20.0, "440 power {p440} vs 660 {p660}");
    assert!(p880 < p440 * 0.05, "muted 880 leaked: {p880} vs 440 {p440}");

    // Cancel after the first progress tick: error + no file.
    let cancel = AtomicBool::new(false);
    let err = run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &ExportSettings::default(),
        &mut |_| cancel.store(true, Ordering::SeqCst),
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(err, ExportError::Cancelled), "{err}");
    assert!(!output.exists(), "partial file left behind");
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn libav_export_honors_portrait_canvas_tier_fps_and_crf() {
    if !ffmpeg_ok() {
        return;
    }
    let (mut project, timeline_id, files) = project_fixture(0.0, false);
    // Portrait canvas; export preferences: 720 tier (short
    // side 720 -> 720x1280), 24fps override, CRF 28.
    project.timelines[0].width = 1080;
    project.timelines[0].height = 1920;
    project.timelines[0].fps = 30.0;
    let prefs = strandcut_core::ExportPreferences {
        resolution: strandcut_core::ExportResolution::P720,
        fps: Some(24.0),
        crf: 28,
        audio_bitrate_kbps: 96,
        ..Default::default()
    };
    let settings = ExportSettings::from_preferences(&prefs, (1080, 1920, 30.0));
    let output = files.last().unwrap().clone();
    let cancel = AtomicBool::new(false);
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &settings,
        &mut |_| {},
        &cancel,
    )
    .unwrap();

    // ffprobe: output geometry, frame rate, duration.
    let probe = ProcCommand::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(&output)
        .output()
        .unwrap();
    assert!(probe.status.success());
    let text = String::from_utf8_lossy(&probe.stdout).to_string();
    assert!(text.contains("720,1280,24/1"), "ffprobe: {text}");
    let duration: f64 = text
        .lines()
        .filter_map(|line| line.trim().parse::<f64>().ok())
        .next_back()
        .unwrap_or(0.0);
    assert!((duration - 2.0).abs() < 0.2, "duration {duration}: {text}");
    for file in files {
        let _ = std::fs::remove_file(file);
    }
}
/// P1: crossfade transition (ghost freeze past source end),
/// volume keyframe fade-out, opacity/scale keyframes and a
/// saturation-0 effect, verified by exported pixels/audio.
#[test]
fn libav_export_p1_transition_keyframes_and_effects() {
    use strandcut_core::{
        Effect, EffectKind, Keyframe, KeyframeProperty, Transition, TransitionKind,
    };
    if !ffmpeg_ok() {
        return;
    }
    let blue = make_color_media("p1blue", "blue", 440);
    let red = make_color_media("p1red", "red", 880);
    let output = temp_path("p1out", "mp4");
    let output2 = temp_path("p1out2", "mp4");

    let build = |with_transition: bool| -> (Project, TimelineId) {
        let mut project = Project::new("p1-export-test");
        let timeline_id = project.active_timeline_id.unwrap();
        project.timelines[0].width = 320;
        project.timelines[0].height = 240;
        project.timelines[0].fps = 30.0;
        project.timelines[0].tracks.clear();
        let add_media = |project: &mut Project, path: &Path| {
            let id = project.alloc_id();
            project.media.push(MediaItem {
                id,
                path: path.to_string_lossy().into_owned(),
                kind: MediaKind::Video,
                duration_secs: Some(2.0),
                width: Some(320),
                height: Some(240),
            });
            id
        };
        let blue_id = add_media(&mut project, &blue);
        let red_id = add_media(&mut project, &red);
        let mut track = Track::new(project.alloc_id(), "Track 1");
        let mut blue_clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 2.0);
        blue_clip.media_id = Some(blue_id);
        // Volume keyframes: full -> silent across the clip.
        blue_clip.p1.keyframes.volume = vec![Keyframe::new(0.0, 1.0), Keyframe::new(1.0, 0.0)];
        track.clips.push(blue_clip);
        let mut red_clip = Clip::basic(project.alloc_id(), ClipKind::Video, 2.0, 2.0);
        red_clip.media_id = Some(red_id);
        if with_transition {
            red_clip.p1.transition_in = Some(Transition {
                kind: TransitionKind::Crossfade,
                duration_secs: 1.0,
            });
        }
        track.clips.push(red_clip);
        project.timelines[0].tracks.push(track);
        (project, timeline_id)
    };

    // --- Transition + volume keyframes ---
    let (project, timeline_id) = build(true);
    let cancel = AtomicBool::new(false);
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &ExportSettings::default(),
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    let mut decoder = LibavDecoder::open(&output).unwrap();
    let duration = decoder.duration_secs().unwrap();
    assert!((duration - 4.0).abs() < 0.15, "duration {duration}");
    // Before the seam: blue. Midpoint 2.5: 50/50 purple
    // (ghost blue frozen past its source end). After: red.
    let frame = decoder.frame_at(1.0).unwrap().unwrap();
    let [r, _, b, _] = frame.pixel(160, 120);
    assert!(b > 180 && r < 60, "pre-seam {r},{b}");
    let frame = decoder.frame_at(2.5).unwrap().unwrap();
    let [r, g, b, _] = frame.pixel(160, 120);
    assert!(
        (r as i32 - 128).abs() < 35 && (b as i32 - 128).abs() < 35 && g < 60,
        "crossfade midpoint {r},{g},{b}"
    );
    let frame = decoder.frame_at(3.5).unwrap().unwrap();
    let [r, _, b, _] = frame.pixel(160, 120);
    assert!(r > 180 && b < 60, "post-transition {r},{b}");

    // Audio windows: early 440 (volume ~1), late 880 with
    // 440 faded out by the volume keyframe + transition.
    let mut audio = LibavDecoder::open(&output).unwrap();
    audio.set_want_video(false);
    audio.set_audio_output(48_000, 2);
    let mut mono = Vec::new();
    while let Some(chunk) = audio.next_audio_chunk().unwrap() {
        for frame in chunk.samples.as_chunks::<2>().0 {
            mono.push(frame[0]);
        }
    }
    let window = |from: f64, to: f64| &mono[(from * 48_000.0) as usize..(to * 48_000.0) as usize];
    let early_440 = goertzel(window(0.1, 0.6), 48_000.0, 440.0);
    let early_880 = goertzel(window(0.1, 0.6), 48_000.0, 880.0);
    assert!(
        early_440 > early_880 * 20.0,
        "early {early_440} vs {early_880}"
    );
    let late_440 = goertzel(window(3.2, 3.8), 48_000.0, 440.0);
    let late_880 = goertzel(window(3.2, 3.8), 48_000.0, 880.0);
    assert!(late_880 > late_440 * 20.0, "late {late_880} vs {late_440}");
    // Volume keyframe: RMS late in the blue clip (1.6-1.9,
    // gain ~0.1) far below early (0.1-0.4, gain ~0.9).
    let rms = |samples: &[f32]| {
        (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    };
    assert!(
        rms(window(1.6, 1.9)) < rms(window(0.1, 0.4)) * 0.35,
        "volume fade rms {} vs {}",
        rms(window(1.6, 1.9)),
        rms(window(0.1, 0.4))
    );

    // --- Opacity/scale keyframes + saturation 0 ---
    let (mut project, timeline_id) = build(false);
    // Move red above blue (own track, same span as blue is
    // not possible here: red is [2,4); instead overlap by
    // moving it to [0,2) on a top track).
    let red_clip = project.timelines[0].tracks[0].clips.remove(1);
    let mut top = Track::new(project.alloc_id(), "Top");
    let mut red_clip = red_clip;
    red_clip.start_secs = 0.0;
    red_clip.p1.keyframes.opacity = vec![Keyframe::new(0.0, 0.0), Keyframe::new(1.0, 1.0)];
    red_clip.p1.keyframes.scale = vec![Keyframe::new(0.0, 0.5), Keyframe::new(1.0, 0.5)];
    red_clip.p1.effects.push(Effect {
        value: 0.0,
        ..Effect::new(EffectKind::Saturation)
    });
    top.clips.push(red_clip);
    project.timelines[0].tracks.insert(0, top);
    let _ = KeyframeProperty::Opacity; // (enum referenced for clarity)
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output2,
        &ExportSettings::default(),
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    let mut decoder = LibavDecoder::open(&output2).unwrap();
    // Early: opacity ~0.05, center still blue.
    let frame = decoder.frame_at(0.1).unwrap().unwrap();
    let [r, _, b, _] = frame.pixel(160, 120);
    assert!(b > 150 && r < 80, "opacity fade start {r},{b}");
    // Late: opacity ~0.95, scale 0.5, saturation 0: center
    // gray (desaturated red), corner still blue.
    let frame = decoder.frame_at(1.9).unwrap().unwrap();
    let [r, g, b, _] = frame.pixel(160, 120);
    assert!(
        (r as i32 - g as i32).abs() < 25 && (g as i32 - b as i32).abs() < 25 && r > 40,
        "desaturated center {r},{g},{b}"
    );
    let [r, _, b, _] = frame.pixel(8, 8);
    assert!(b > 150 && r < 80, "scale corner {r},{b}");

    for file in [blue, red, output, output2] {
        let _ = std::fs::remove_file(file);
    }
}

fn probe_streams(path: &Path) -> String {
    let probe = ProcCommand::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,codec_tag_string",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(probe.status.success());
    String::from_utf8_lossy(&probe.stdout).to_string()
}

/// P1 remainder: subtitle burn+embed, 2x speed (duration
/// halved, pitch preserved), HEVC hvc1, AV1 encode.
#[test]
fn libav_export_subtitles_speed_and_codecs() {
    use strandcut_core::SubtitleExportMode;
    if !ffmpeg_ok() {
        return;
    }
    let blue = make_color_media("subspeed", "blue", 440);
    let mut project = Project::new("subtitle-speed-codec-test");
    let timeline_id = project.active_timeline_id.unwrap();
    project.timelines[0].width = 320;
    project.timelines[0].height = 240;
    project.timelines[0].fps = 30.0;
    project.timelines[0].tracks.clear();
    let media_id = project.alloc_id();
    project.media.push(MediaItem {
        id: media_id,
        path: blue.to_string_lossy().into_owned(),
        kind: MediaKind::Video,
        duration_secs: Some(2.0),
        width: Some(320),
        height: Some(240),
    });
    // 2s source at 2x = 1s timeline.
    let mut clip = Clip::basic(project.alloc_id(), ClipKind::Video, 0.0, 1.0);
    clip.media_id = Some(media_id);
    clip.p1.speed = 2.0;
    let mut track = Track::new(project.alloc_id(), "Track 1");
    track.clips.push(clip);
    project.timelines[0].tracks.push(track);
    // Subtitle cue over most of the clip.
    let mut cue = Clip::basic(project.alloc_id(), ClipKind::Subtitle, 0.1, 0.8);
    cue.text = Some("你好字幕 Subtitle".into());
    cue.text_style = Some(TextStyle::subtitle_default());
    let mut track = Track::new(project.alloc_id(), "Subtitles");
    track.clips.push(cue);
    project.timelines[0].tracks.insert(0, track);

    let cancel = AtomicBool::new(false);
    let output = temp_path("subboth", "mp4");
    let settings = ExportSettings {
        subtitle_mode: SubtitleExportMode::Both,
        ..Default::default()
    };
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &output,
        &settings,
        &mut |_| {},
        &cancel,
    )
    .unwrap();

    // Duration halved by 2x speed.
    let mut decoder = LibavDecoder::open(&output).unwrap();
    let duration = decoder.duration_secs().unwrap();
    assert!((duration - 1.0).abs() < 0.15, "duration {duration}");
    // Burned subtitle: near-white pixels in the bottom band
    // over the blue background (dark box + white text).
    let frame = decoder.frame_at(0.5).unwrap().unwrap();
    let mut white = 0usize;
    for y in 180..240 {
        for x in 0..320 {
            let [r, g, b, _] = frame.pixel(x, y);
            if r > 200 && g > 200 && b > 200 {
                white += 1;
            }
        }
    }
    assert!(white > 50, "subtitle white pixels {white}");
    // Embedded mov_text stream present and extractable.
    let streams = probe_streams(&output);
    assert!(
        streams.contains("mov_text,subtitle,tx3g"),
        "streams: {streams}"
    );
    let extract = ProcCommand::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args(["-map", "0:s:0", "-f", "srt", "-"])
        .output()
        .unwrap();
    assert!(extract.status.success());
    let srt = String::from_utf8_lossy(&extract.stdout).to_string();
    assert!(srt.contains("你好字幕 Subtitle"), "extracted srt: {srt}");
    // Pitch preserved: 440Hz dominates, not shifted to 880.
    let mut audio = LibavDecoder::open(&output).unwrap();
    audio.set_want_video(false);
    audio.set_audio_output(48_000, 2);
    let mut mono = Vec::new();
    while let Some(chunk) = audio.next_audio_chunk().unwrap() {
        for frame in chunk.samples.as_chunks::<2>().0 {
            mono.push(frame[0]);
        }
    }
    assert!(mono.len() > 24_000, "audio samples {}", mono.len());
    let p440 = goertzel(&mono, 48_000.0, 440.0);
    let p880 = goertzel(&mono, 48_000.0, 880.0);
    assert!(
        p440 > p880 * 10.0,
        "pitch shifted? 440 {p440} vs 880 {p880}"
    );

    // HEVC: codec_name=hevc with hvc1 tag.
    let hevc_out = temp_path("hevc", "mp4");
    let settings = ExportSettings {
        codec: ExportCodec::Hevc,
        subtitle_mode: SubtitleExportMode::None,
        ..Default::default()
    };
    run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &hevc_out,
        &settings,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    let streams = probe_streams(&hevc_out);
    assert!(streams.contains("hevc,video,hvc1"), "streams: {streams}");

    // AV1 (libsvtav1): verify when the encoder exists in
    // this FFmpeg build; report timing for the record.
    let av1_out = temp_path("av1", "mp4");
    let settings = ExportSettings {
        codec: ExportCodec::Av1,
        subtitle_mode: SubtitleExportMode::None,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    match run_export_libav(
        &project,
        timeline_id,
        Path::new("."),
        &av1_out,
        &settings,
        &mut |_| {},
        &cancel,
    ) {
        Ok(()) => {
            eprintln!("AV1 export of 1s 320x240@30 took {:?}", started.elapsed());
            let streams = probe_streams(&av1_out);
            assert!(streams.contains("av1,video"), "streams: {streams}");
        }
        Err(ExportError::EncoderUnavailable(message)) => {
            eprintln!("AV1 encoder unavailable here: {message}");
        }
        Err(error) => panic!("AV1 export failed: {error}"),
    }

    for file in [blue, output, hevc_out, av1_out] {
        let _ = std::fs::remove_file(file);
    }
}

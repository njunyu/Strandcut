use super::*;
use strandcut_core::{MediaItem, MediaKind, Track};

fn project_with_clips() -> (Project, Timeline) {
    let mut project = Project::new("test");
    project.media.push(MediaItem {
        id: 1,
        path: "voice.mp4".into(),
        kind: MediaKind::Video,
        duration_secs: Some(30.0),
        width: None,
        height: None,
    });
    project.media.push(MediaItem {
        id: 2,
        path: "music.mp3".into(),
        kind: MediaKind::Audio,
        duration_secs: Some(30.0),
        width: None,
        height: None,
    });
    let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
    let mut track = Track::new(20, "V1");
    let mut clip = Clip::basic(30, ClipKind::Video, 2.0, 4.0);
    clip.media_id = Some(1);
    clip.source_in_secs = 5.0;
    track.clips.push(clip);
    let mut muted = Track::new(21, "Muted");
    muted.muted = true;
    let mut music = Clip::basic(31, ClipKind::Audio, 0.0, 10.0);
    music.media_id = Some(2);
    muted.clips.push(music);
    timeline.tracks = vec![track, muted];
    (project, timeline)
}

#[test]
fn timeline_plan_excludes_muted_and_delays_to_position() {
    let (project, timeline) = project_with_clips();
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert_eq!(plan.clip_count, 1);
    assert_eq!(plan.inputs, vec![PathBuf::from("/media/voice.mp4")]);
    assert!(plan
        .filter_complex
        .contains("atrim=start=5.000000:end=9.000000"));
    assert!(plan.filter_complex.contains("adelay=2000:all=1"));
    assert!(plan.filter_complex.contains("aresample=16000"));
}

#[test]
fn clip_scope_includes_muted_clip_and_speed_maps_time() {
    let (mut project, mut timeline) = project_with_clips();
    // 2x speed: 4s timeline consumes 8s of source.
    timeline.tracks[0].clips[0].p1.speed = 2.0;
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Clip(30),
        Path::new("/media"),
    )
    .unwrap();
    assert!(plan
        .filter_complex
        .contains("atrim=start=5.000000:end=13.000000"));
    assert!(plan.filter_complex.contains("atempo=2.000000"));
    // Muted clip explicitly selected still recognizes.
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Clip(31),
        Path::new("/media"),
    )
    .unwrap();
    assert_eq!(plan.clip_count, 1);
    project.media.clear();
    assert!(plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media")
    )
    .is_err());
}

#[test]
fn volume_applied_and_curve_segments() {
    let (project, mut timeline) = project_with_clips();
    timeline.tracks[0].clips[0].p1.volume = 0.5;
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert!(plan.filter_complex.contains("volume=0.5000"));
    assert_eq!(plan.inputs.len(), 1);
    // Speed curve -> segmented chains.
    timeline.tracks[0].clips[0].p1.keyframes.speed = vec![
        strandcut_core::Keyframe {
            fraction: 0.0,
            value: 1.0,
            easing: Default::default(),
            bezier: None,
        },
        strandcut_core::Keyframe {
            fraction: 1.0,
            value: 2.0,
            easing: Default::default(),
            bezier: None,
        },
    ];
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert_eq!(plan.inputs.len(), 2);
    assert!(plan.filter_complex.contains("amix=inputs=2"));
}

#[test]
fn segmentation_splits_long_chinese_and_english() {
    let cues = vec![SubtitleCue {
        start_secs: 0.0,
        end_secs: 12.0,
        text:
            "这是一个很长的中文句子，需要被切分成多条字幕才能正常阅读。后面还有第二句话继续说明。"
                .into(),
    }];
    let out = segment_cues(&cues);
    assert!(out.len() >= 2, "{out:?}");
    for cue in &out {
        assert!(
            cue.end_secs - cue.start_secs <= MAX_CUE_SECS + 0.01,
            "{cue:?}"
        );
        assert!(display_width(&cue.text) <= MAX_CUE_WIDTH, "{cue:?}");
    }
    assert_eq!(out.first().unwrap().start_secs, 0.0);
    assert!((out.last().unwrap().end_secs - 12.0).abs() < 0.01);
    // Contiguous, no gaps/overlaps introduced.
    for pair in out.windows(2) {
        assert!((pair[0].end_secs - pair[1].start_secs).abs() < 0.01);
    }

    let cues = vec![SubtitleCue {
        start_secs: 1.0,
        end_secs: 3.0,
        text: "Short cue.".into(),
    }];
    assert_eq!(segment_cues(&cues).len(), 1);
}

#[test]
fn progress_line_parsing() {
    assert_eq!(
        parse_whisper_progress("whisper_print_progress_callback: progress =  42%"),
        Some(42)
    );
    assert_eq!(
        parse_whisper_progress("whisper_init_from_file: loading"),
        None
    );
    assert_eq!(parse_whisper_progress("progress = 0%"), Some(0));
    assert_eq!(parse_whisper_progress("progress = 100%"), Some(100));
    // Out-of-range / digit-less values are not progress.
    assert_eq!(parse_whisper_progress("progress = 101%"), None);
    assert_eq!(parse_whisper_progress("progress = %"), None);
    assert_eq!(parse_whisper_progress("progress = -5%"), None);
}

#[test]
fn language_codes_and_parse() {
    assert_eq!(CaptionLanguage::default(), CaptionLanguage::Auto);
    assert_eq!(CaptionLanguage::Auto.code(), "auto");
    assert_eq!(CaptionLanguage::Zh.code(), "zh");
    assert_eq!(CaptionLanguage::En.code(), "en");
    assert_eq!(
        CaptionLanguage::parse(" AUTO "),
        Some(CaptionLanguage::Auto)
    );
    assert_eq!(CaptionLanguage::parse("zh-cn"), Some(CaptionLanguage::Zh));
    assert_eq!(CaptionLanguage::parse("Chinese"), Some(CaptionLanguage::Zh));
    assert_eq!(CaptionLanguage::parse("english"), Some(CaptionLanguage::En));
    assert_eq!(CaptionLanguage::parse("fr"), None);
    assert_eq!(CaptionLanguage::parse(""), None);
}

#[test]
fn atempo_chain_extremes() {
    assert_eq!(atempo_chain(1.0), "atempo=1.000000");
    assert_eq!(atempo_chain(2.0), "atempo=2.000000");
    assert_eq!(atempo_chain(4.0), "atempo=2.0,atempo=2.000000");
    assert_eq!(atempo_chain(3.0), "atempo=2.0,atempo=1.500000");
    assert_eq!(atempo_chain(0.5), "atempo=0.500000");
    assert_eq!(atempo_chain(0.25), "atempo=0.5,atempo=0.500000");
    assert_eq!(atempo_chain(0.4), "atempo=0.5,atempo=0.800000");
}

#[test]
fn plan_exclusions_and_errors() {
    let (mut project, mut timeline) = project_with_clips();
    // Hidden track excluded like muted; title/image/
    // subtitle clips and clips without media excluded.
    timeline.tracks[0].visible = false;
    let mut extra = Track::new(22, "Extra");
    for (id, kind) in [
        (40, ClipKind::Text),
        (41, ClipKind::Image),
        (42, ClipKind::Subtitle),
        (43, ClipKind::Audio), // no media_id
    ] {
        extra.clips.push(Clip::basic(id, kind, 0.0, 2.0));
    }
    timeline.tracks.push(extra);
    let err = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap_err();
    assert!(err.contains("no audible clips"), "{err}");

    // Clip scope: unknown id and non-audio clip errors.
    let err = plan_audio(
        &project,
        &timeline,
        CaptionScope::Clip(999),
        Path::new("/media"),
    )
    .unwrap_err();
    assert!(!err.is_empty());
    let err = plan_audio(
        &project,
        &timeline,
        CaptionScope::Clip(40),
        Path::new("/media"),
    )
    .unwrap_err();
    assert!(err.contains("no audio to recognize"), "{err}");
    // Media item deleted after clip creation.
    project.media.retain(|item| item.id != 1);
    let err = plan_audio(
        &project,
        &timeline,
        CaptionScope::Clip(30),
        Path::new("/media"),
    )
    .unwrap_err();
    assert!(err.contains("no audio to recognize"), "{err}");
}

#[test]
fn plan_absolute_path_volume_keyframes_and_duration_floor() {
    let (mut project, mut timeline) = project_with_clips();
    project.media[0].path = "/elsewhere/voice.mp4".into();
    timeline.tracks.truncate(1);
    timeline.tracks[0].clips[0].duration_secs = 0.05;
    timeline.tracks[0].clips[0].start_secs = 0.0;
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    // Absolute stored path ignores the media base.
    assert_eq!(plan.inputs, vec![PathBuf::from("/elsewhere/voice.mp4")]);
    // Duration padded to the 0.1s floor.
    assert_eq!(plan.duration_secs, 0.1);

    // Volume keyframes segment the clip like a speed
    // curve; volume clamps to 2.0.
    timeline.tracks[0].clips[0].duration_secs = 6.0;
    timeline.tracks[0].clips[0].p1.keyframes.volume = vec![
        strandcut_core::Keyframe {
            fraction: 0.0,
            value: 3.0,
            easing: Default::default(),
            bezier: None,
        },
        strandcut_core::Keyframe {
            fraction: 1.0,
            value: 3.0,
            easing: Default::default(),
            bezier: None,
        },
    ];
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert_eq!(plan.inputs.len(), 3);
    assert!(plan.filter_complex.contains("amix=inputs=3:normalize=0"));
    assert!(
        plan.filter_complex.contains("volume=2.0000"),
        "{}",
        plan.filter_complex
    );
    assert_eq!(plan.duration_secs, 6.0);
}

#[test]
fn plan_multiple_clips_mix() {
    let (project, mut timeline) = project_with_clips();
    timeline.tracks[1].muted = false;
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert_eq!(plan.clip_count, 2);
    assert_eq!(plan.inputs.len(), 2);
    assert!(plan.filter_complex.contains("[seg0][seg1]amix=inputs=2"));
    assert_eq!(plan.duration_secs, 10.0);
}

#[test]
fn segmentation_edge_cases() {
    // Empty / whitespace cues dropped, inner whitespace
    // normalized, very short cue extended to MIN_CUE_SECS.
    let cues = vec![
        SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "   ".into(),
        },
        SubtitleCue {
            start_secs: 1.0,
            end_secs: 1.2,
            text: "  hello\n  world ".into(),
        },
    ];
    let out = segment_cues(&cues);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].text, "hello world");
    assert!((out[0].end_secs - 1.6).abs() < 1e-9);
    assert!(segment_cues(&[]).is_empty());

    // Long English: splits at sentence punctuation and
    // keeps every piece within the width/duration caps.
    let text = "This is the first sentence of a rather long passage. \
                    Here comes the second sentence with more words in it. \
                    And finally a third sentence to push it over the limit.";
    let out = segment_cues(&[SubtitleCue {
        start_secs: 0.0,
        end_secs: 15.0,
        text: text.into(),
    }]);
    assert!(out.len() >= 3, "{out:?}");
    for cue in &out {
        assert!(display_width(&cue.text) <= MAX_CUE_WIDTH, "{cue:?}");
        assert!(
            cue.end_secs - cue.start_secs <= MAX_CUE_SECS + 0.01,
            "{cue:?}"
        );
    }
    // No words lost.
    let joined = out
        .iter()
        .map(|cue| cue.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        joined,
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    );

    // One huge unbroken word: hard character cut.
    let out = segment_cues(&[SubtitleCue {
        start_secs: 0.0,
        end_secs: 4.0,
        text: "x".repeat(100),
    }]);
    assert!(out.len() >= 3, "{out:?}");
    assert_eq!(out.iter().map(|cue| cue.text.len()).sum::<usize>(), 100);

    // Display width: CJK counts double.
    assert_eq!(display_width("abc"), 3);
    assert_eq!(display_width("中文a"), 5);
    assert_eq!(display_width(""), 0);
}

#[test]
fn whisper_discovery_order() {
    use crate::test_support::temp_dir;
    let root = temp_dir("whisper-discovery");
    let exe_dir = root.join("exe");
    let path_dir = root.join("pathbin");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::create_dir_all(&path_dir).unwrap();
    let name = if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    };
    let path_var = std::env::join_paths([&path_dir]).unwrap();
    let find =
        |env: Option<&Path>| find_whisper_cli_in(env, Some(&exe_dir), Some(path_var.as_os_str()));
    assert_eq!(find(None), None);
    std::fs::write(path_dir.join(name), b"fake").unwrap();
    assert_eq!(find(None), Some(path_dir.join(name)));
    std::fs::write(exe_dir.join(name), b"fake").unwrap();
    assert_eq!(find(None), Some(exe_dir.join(name)));
    // Env wins when it points at a real file; a stale
    // env path falls through to the other locations.
    let env_cli = root.join("my-whisper");
    std::fs::write(&env_cli, b"fake").unwrap();
    assert_eq!(find(Some(&env_cli)), Some(env_cli));
    assert_eq!(find(Some(&root.join("gone"))), Some(exe_dir.join(name)));
    assert_eq!(find_whisper_cli_in(None, None, None), None);
    // ffmpeg binary env override vs PATH default.
    assert_eq!(ffmpeg_binary_from(None), PathBuf::from("ffmpeg"));
    assert_eq!(
        ffmpeg_binary_from(Some("/opt/ff/bin/ffmpeg".into())),
        PathBuf::from("/opt/ff/bin/ffmpeg")
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wav_duration_probe() {
    use crate::test_support::{temp_dir, wav_bytes};
    let dir = temp_dir("wav-duration");
    let path = dir.join("a.wav");
    // 16 kHz mono 16-bit, 1s of data.
    std::fs::write(&path, wav_bytes(16_000, 1, 16, 32_000)).unwrap();
    assert!((wav_duration_secs(&path).unwrap() - 1.0).abs() < 1e-9);
    // Non-RIFF, truncated, missing, zero byte rate.
    std::fs::write(&path, b"NOPE not a wav, but long enough to read..").unwrap();
    assert_eq!(wav_duration_secs(&path), None);
    std::fs::write(&path, b"RIFF").unwrap();
    assert_eq!(wav_duration_secs(&path), None);
    assert_eq!(wav_duration_secs(&dir.join("gone.wav")), None);
    let mut bytes = wav_bytes(16_000, 1, 16, 32_000);
    bytes[28..32].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(wav_duration_secs(&path), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn transcribe_with_fake_whisper() {
    use crate::test_support::{temp_dir, write_script};
    let dir = temp_dir("transcribe");
    let wav = dir.join("audio.wav");
    std::fs::write(&wav, b"fake wav").unwrap();
    let model = dir.join("model.bin");
    let args_file = dir.join("args.txt");
    let whisper = write_script(
            &dir,
            "whisper-cli",
            &format!(
                "echo \"$@\" > {}\n\
                 echo 'whisper_print_progress_callback: progress =  50%' >&2\n\
                 out=''; prev=''\n\
                 for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
                 printf '1\\n00:00:00,500 --> 00:00:02,000\\nHello world\\n\\n2\\n00:00:02,500 --> 00:00:04,000\\nSecond cue\\n' > \"$out.srt\"\n\
                 echo 'whisper_print_progress_callback: progress = 100%' >&2",
                args_file.display()
            ),
        );
    let cancel = AtomicBool::new(false);
    let mut progress = Vec::new();
    let cues = transcribe_wav(
        &whisper,
        &model,
        &wav,
        CaptionLanguage::Zh,
        4,
        &cancel,
        &mut |percent| progress.push(percent),
    )
    .unwrap();
    assert_eq!(cues.len(), 2, "{cues:?}");
    assert_eq!(cues[0].text, "Hello world");
    assert!((cues[0].start_secs - 0.5).abs() < 1e-9);
    assert!((cues[1].end_secs - 4.0).abs() < 1e-9);
    assert_eq!(progress, vec![50, 100]);
    // Engine invocation carries model/language/threads/SRT.
    let args = std::fs::read_to_string(&args_file).unwrap();
    assert!(args.contains(&format!("-m {}", model.display())), "{args}");
    assert!(args.contains("-l zh"), "{args}");
    assert!(args.contains("-t 4"), "{args}");
    assert!(args.contains("-osrt"), "{args}");
    // The intermediate SRT is cleaned up.
    assert!(!wav.with_extension("whisper.srt").exists());

    // Failing engine: stderr tail surfaces.
    let failing = write_script(
        &dir,
        "whisper-fail",
        "echo 'error: failed to load model' >&2; exit 1",
    );
    let err = transcribe_wav(
        &failing,
        &model,
        &wav,
        CaptionLanguage::Auto,
        1,
        &cancel,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(err.contains("whisper-cli recognition failed"), "{err}");
    assert!(err.contains("failed to load model"), "{err}");

    // Exit 0 but no SRT written: explicit error.
    let silent = write_script(&dir, "whisper-silent", "exit 0");
    let err = transcribe_wav(
        &silent,
        &model,
        &wav,
        CaptionLanguage::En,
        0,
        &cancel,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(err.contains("produced no SRT output"), "{err}");

    // Cancel kills a hung engine; missing binary spawns error.
    let slow = write_script(&dir, "whisper-slow", "exec sleep 30");
    let cancelled = AtomicBool::new(true);
    let err = transcribe_wav(
        &slow,
        &model,
        &wav,
        CaptionLanguage::Auto,
        1,
        &cancelled,
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(err, "whisper-cli recognition cancelled");
    let err = transcribe_wav(
        &dir.join("no-whisper"),
        &model,
        &wav,
        CaptionLanguage::Auto,
        1,
        &cancel,
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        err.contains("cannot start whisper-cli recognition"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extract_wav_real_ffmpeg() {
    use crate::test_support::{ffmpeg_available, make_wav, temp_dir};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("extract");
    let source = make_wav(&dir, "voice.wav", 44_100, 3.0);
    let plan = AudioPlan {
        inputs: vec![source],
        filter_complex: "[0:a]atrim=start=0.000000:end=2.000000,asetpts=PTS-STARTPTS,\
                 aresample=16000,atempo=1.000000,volume=1.0000,adelay=500:all=1[seg0];\
                 [seg0]anull[mix]"
            .into(),
        duration_secs: 2.5,
        clip_count: 1,
    };
    let output = dir.join("out.wav");
    let cancel = AtomicBool::new(false);
    extract_wav_with(&plan, &output, Path::new("ffmpeg"), &cancel).unwrap();
    let duration = wav_duration_secs(&output).unwrap();
    assert!((duration - 2.5).abs() < 0.05, "duration {duration}");
    // Missing input media: ffmpeg failure is explicit.
    let bad_plan = AudioPlan {
        inputs: vec![dir.join("gone.wav")],
        ..plan.clone()
    };
    let err = extract_wav_with(&bad_plan, &output, Path::new("ffmpeg"), &cancel).unwrap_err();
    assert!(err.contains("ffmpeg audio extraction failed"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn extract_wav_fake_ffmpeg_failures() {
    use crate::test_support::{temp_dir, write_script};
    let dir = temp_dir("extract-fake");
    let plan = AudioPlan {
        inputs: vec![dir.join("in.wav")],
        filter_complex: "[0:a]anull[mix]".into(),
        duration_secs: 1.0,
        clip_count: 1,
    };
    let cancel = AtomicBool::new(false);
    let failing = write_script(&dir, "ffmpeg-fail", "echo 'bad filter' >&2; exit 1");
    let err = extract_wav_with(&plan, &dir.join("o.wav"), &failing, &cancel).unwrap_err();
    assert!(err.contains("bad filter"), "{err}");
    let slow = write_script(&dir, "ffmpeg-slow", "exec sleep 30");
    let cancelled = AtomicBool::new(true);
    let err = extract_wav_with(&plan, &dir.join("o.wav"), &slow, &cancelled).unwrap_err();
    assert_eq!(err, "ffmpeg audio extraction cancelled");
    let err =
        extract_wav_with(&plan, &dir.join("o.wav"), &dir.join("no-ffmpeg"), &cancel).unwrap_err();
    assert!(
        err.contains("cannot start ffmpeg audio extraction"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn generate_captions_end_to_end_fake_whisper() {
    use crate::test_support::{ffmpeg_available, make_wav, temp_dir, write_script};
    if !ffmpeg_available() {
        return;
    }
    let dir = temp_dir("generate");
    make_wav(&dir, "voice.wav", 44_100, 3.0);
    let mut project = Project::new("test");
    project.media.push(MediaItem {
        id: 1,
        path: "voice.wav".into(),
        kind: MediaKind::Audio,
        duration_secs: Some(3.0),
        width: None,
        height: None,
    });
    let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
    let mut track = Track::new(20, "A1");
    let mut clip = Clip::basic(30, ClipKind::Audio, 0.0, 3.0);
    clip.media_id = Some(1);
    track.clips.push(clip);
    timeline.tracks = vec![track];
    let model = dir.join("model.bin");
    let request = CaptionRequest {
        project: &project,
        timeline: &timeline,
        scope: CaptionScope::Timeline,
        media_base: &dir,
        model_path: &model,
        language: CaptionLanguage::En,
    };
    let cancel = AtomicBool::new(false);

    // Missing engine is reported before any extraction.
    let err = generate_captions_with(&request, None, Path::new("ffmpeg"), &cancel, &mut |_, _| {})
        .unwrap_err();
    assert_eq!(err, WHISPER_CLI_MISSING);

    // Full pipeline: real ffmpeg extraction, fake
    // whisper recognition, segmentation.
    let whisper = write_script(
        &dir,
        "whisper-cli",
        "echo 'whisper_print_progress_callback: progress =  80%' >&2\n\
             out=''; prev=''\n\
             for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
             printf '1\\n00:00:00,250 --> 00:00:01,750\\nRecognized speech here\\n' > \"$out.srt\"",
    );
    let mut phases = Vec::new();
    let cues = generate_captions_with(
        &request,
        Some(&whisper),
        Path::new("ffmpeg"),
        &cancel,
        &mut |phase, percent| phases.push((phase.to_string(), percent)),
    )
    .unwrap();
    assert_eq!(cues.len(), 1, "{cues:?}");
    assert_eq!(cues[0].text, "Recognized speech here");
    assert!((cues[0].start_secs - 0.25).abs() < 1e-9);
    assert_eq!(phases.first().unwrap(), &("extract".to_string(), 0));
    assert!(phases.contains(&("extract".to_string(), 100)));
    assert!(phases.contains(&("recognize".to_string(), 80)));

    // Empty recognition is an explicit error, not an
    // empty subtitle track.
    let empty = write_script(
        &dir,
        "whisper-empty",
        "out=''; prev=''\n\
             for a in \"$@\"; do if [ \"$prev\" = '-of' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n\
             : > \"$out.srt\"",
    );
    let err = generate_captions_with(
        &request,
        Some(&empty),
        Path::new("ffmpeg"),
        &cancel,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(err.contains("no speech recognized"), "{err}");

    // Extraction failure (media file gone) propagates.
    std::fs::remove_file(dir.join("voice.wav")).unwrap();
    let err = generate_captions_with(
        &request,
        Some(&whisper),
        Path::new("ffmpeg"),
        &cancel,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(err.contains("ffmpeg audio extraction failed"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn public_wrappers_and_zero_duration_clip() {
    use crate::test_support::{ffmpeg_available, make_wav, temp_dir};
    // Discovery wrappers read the real env/exe/PATH:
    // whatever they return must be consistent.
    if let Some(cli) = find_whisper_cli() {
        assert!(cli.is_file(), "{cli:?}");
    }
    assert!(!ffmpeg_binary().as_os_str().is_empty());
    // Zero-duration clip: single segment, speed falls
    // back to 1.0 instead of dividing by zero.
    let (project, mut timeline) = project_with_clips();
    timeline.tracks.truncate(1);
    timeline.tracks[0].clips[0].duration_secs = 0.0;
    let plan = plan_audio(
        &project,
        &timeline,
        CaptionScope::Timeline,
        Path::new("/media"),
    )
    .unwrap();
    assert!(plan.filter_complex.contains("atempo=1.000000"));
    if !ffmpeg_available() {
        return;
    }
    // extract_wav public entry (ffmpeg from env/PATH).
    let dir = temp_dir("public-extract");
    let source = make_wav(&dir, "voice.wav", 44_100, 1.0);
    let plan = AudioPlan {
        inputs: vec![source],
        filter_complex: "[0:a]aresample=16000[seg0];[seg0]anull[mix]".into(),
        duration_secs: 1.0,
        clip_count: 1,
    };
    let cancel = AtomicBool::new(false);
    let output = dir.join("out.wav");
    extract_wav(&plan, &output, &cancel).unwrap();
    assert!(wav_duration_secs(&output).unwrap() > 0.9);
    // generate_captions public entry: with no whisper
    // installed this is WHISPER_CLI_MISSING; with one
    // installed the fake model path fails recognition.
    // Either way an explicit error, never empty cues.
    let mut project = Project::new("test");
    project.media.push(MediaItem {
        id: 1,
        path: "voice.wav".into(),
        kind: MediaKind::Audio,
        duration_secs: Some(1.0),
        width: None,
        height: None,
    });
    let mut timeline = Timeline::new(10, "Main", 1920, 1080, 30.0);
    let mut track = Track::new(20, "A1");
    let mut clip = Clip::basic(30, ClipKind::Audio, 0.0, 1.0);
    clip.media_id = Some(1);
    track.clips.push(clip);
    timeline.tracks = vec![track];
    let request = CaptionRequest {
        project: &project,
        timeline: &timeline,
        scope: CaptionScope::Timeline,
        media_base: &dir,
        model_path: &dir.join("no-model.bin"),
        language: CaptionLanguage::Auto,
    };
    let err = generate_captions(&request, &cancel, &mut |_, _| {}).unwrap_err();
    assert!(!err.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

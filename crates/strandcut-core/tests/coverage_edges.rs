//! Edge/error-path coverage for the core crate: command
//! validation branches, label/name tables, diagnostics IO
//! failures, project-io failures and subtitle entities.
//! Every test asserts real behavior (error variant, unchanged
//! project, exact value), not just that code ran.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::path::{Path, PathBuf};

use strandcut_core::diag::{self, LogLevel};
use strandcut_core::{
    effective_transition, load_project, migrate_project, parse_subtitles, save_project_atomic,
    Clip, ClipKind, ClipP1, Command, CoreError, Easing, Editor, Effect, EffectKind, ExportCodec,
    ExportEncoder, ExportPreferences, Keyframe, KeyframeProperty, MediaKind, Project,
    ProjectIoError, SubtitleFormat, TextStyle, TimelineId, Track, TrackId, Transition,
    TransitionKind,
};

const BAD_TL: TimelineId = 999_999;

fn editor_with_two_tracks() -> (Editor, TimelineId, TrackId, TrackId) {
    let mut project = Project::new("edges");
    let timeline_id = project.active_timeline_id.unwrap();
    let track1 = project.timelines[0].tracks[0].id;
    let track2 = project.alloc_id();
    project.timelines[0]
        .tracks
        .push(Track::new(track2, "Track 2"));
    (Editor::new(project), timeline_id, track1, track2)
}

fn clip(id: u64, start: f64, duration: f64) -> Clip {
    let mut clip = Clip::basic(id, ClipKind::Video, start, duration);
    clip.name = format!("clip-{id}");
    clip
}

fn add(editor: &mut Editor, tl: TimelineId, track: TrackId, clip: Clip) {
    editor
        .execute(Command::AddClip {
            timeline_id: tl,
            track_id: track,
            clip,
        })
        .unwrap();
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "strandcut-core-edges-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn command_builders_reject_unknown_timeline_and_clip() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    assert!(matches!(
        Command::split_clip(&editor.project, BAD_TL, 100, 2.0, 200),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        Command::split_clip(&editor.project, tl, 999, 2.0, 200),
        Err(CoreError::ClipNotFound(999))
    ));
    assert!(matches!(
        Command::ripple_delete(&editor.project, BAD_TL, 100),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        Command::ripple_delete(&editor.project, tl, 999),
        Err(CoreError::ClipNotFound(999))
    ));
}

#[test]
fn add_remove_reject_duplicate_missing_and_unknown_track() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    let before = editor.project.clone();

    // Duplicate clip id on the same track.
    let err = editor
        .execute(Command::AddClip {
            timeline_id: tl,
            track_id: track,
            clip: clip(100, 10.0, 2.0),
        })
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    // Unknown timeline / track.
    assert!(matches!(
        editor.execute(Command::AddClip {
            timeline_id: BAD_TL,
            track_id: track,
            clip: clip(101, 10.0, 2.0),
        }),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(Command::AddClip {
            timeline_id: tl,
            track_id: 999_998,
            clip: clip(101, 10.0, 2.0),
        }),
        Err(CoreError::TrackNotFound(999_998))
    ));
    // Removing a clip that is not there.
    assert!(matches!(
        editor.execute(Command::RemoveClip {
            timeline_id: tl,
            track_id: track,
            clip: clip(999, 0.0, 1.0),
        }),
        Err(CoreError::ClipNotFound(999))
    ));
    assert!(matches!(
        editor.execute(Command::RemoveClip {
            timeline_id: BAD_TL,
            track_id: track,
            clip: clip(100, 0.0, 4.0),
        }),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert_eq!(editor.project, before);
    // None of the failures created an undo step.
    assert!(editor.undo().unwrap());
    assert!(!editor.can_undo());
}

#[test]
fn move_trim_reject_unknown_targets_and_overlap() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    add(&mut editor, tl, track, clip(101, 4.0, 4.0));
    let before = editor.project.clone();

    let mv = |timeline_id, clip_id, to_track_id| Command::MoveClip {
        timeline_id,
        clip_id,
        from_track_id: track,
        to_track_id,
        from_start_secs: 0.0,
        to_start_secs: 20.0,
    };
    assert!(matches!(
        editor.execute(mv(BAD_TL, 100, track)),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(mv(tl, 999, track)),
        Err(CoreError::ClipNotFound(999))
    ));
    assert!(matches!(
        editor.execute(mv(tl, 100, 999_998)),
        Err(CoreError::TrackNotFound(999_998))
    ));

    let trim = |timeline_id, clip_id, new| Command::TrimClip {
        timeline_id,
        clip_id,
        old: (0.0, 4.0, 0.0),
        new,
    };
    assert!(matches!(
        editor.execute(trim(BAD_TL, 100, (0.0, 2.0, 0.0))),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(trim(tl, 999, (0.0, 2.0, 0.0))),
        Err(CoreError::ClipNotFound(999))
    ));
    // Trimming clip 100 into clip 101 overlaps.
    assert!(matches!(
        editor.execute(trim(tl, 100, (0.0, 6.0, 0.0))),
        Err(CoreError::Overlap { clip_id: 100, .. })
    ));
    assert_eq!(editor.project, before);
}

#[test]
fn split_unsplit_reject_missing_invalid_and_overlapping_halves() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    add(&mut editor, tl, track, clip(101, 4.0, 4.0));
    let before = editor.project.clone();

    let split = |original: Clip, left: Clip, right: Clip| Command::SplitClip {
        timeline_id: tl,
        track_id: track,
        original,
        left,
        right,
    };
    // Original not on the track.
    assert!(matches!(
        editor.execute(split(
            clip(999, 0.0, 4.0),
            clip(999, 0.0, 2.0),
            clip(200, 2.0, 2.0)
        )),
        Err(CoreError::ClipNotFound(999))
    ));
    // Left half with zero duration is invalid.
    assert!(matches!(
        editor.execute(split(
            clip(100, 0.0, 4.0),
            clip(100, 0.0, 0.0),
            clip(200, 0.0, 4.0)
        )),
        Err(CoreError::Invalid(_))
    ));
    // Right half reaching into clip 101 overlaps the rest.
    assert!(matches!(
        editor.execute(split(
            clip(100, 0.0, 4.0),
            clip(100, 0.0, 2.0),
            clip(200, 2.0, 4.0)
        )),
        Err(CoreError::Overlap { clip_id: 200, .. })
    ));
    // Unknown timeline.
    assert!(matches!(
        editor.execute(Command::SplitClip {
            timeline_id: BAD_TL,
            track_id: track,
            original: clip(100, 0.0, 4.0),
            left: clip(100, 0.0, 2.0),
            right: clip(200, 2.0, 2.0),
        }),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    // Unsplit when the halves are not both on the track.
    let err = editor
        .execute(Command::UnsplitClip {
            timeline_id: tl,
            track_id: track,
            original: clip(100, 0.0, 4.0),
            left: clip(100, 0.0, 2.0),
            right: clip(200, 2.0, 2.0),
        })
        .unwrap_err();
    assert!(err.to_string().contains("not both on the track"), "{err}");
    assert_eq!(editor.project, before);
}

#[test]
fn ripple_rejects_stale_duplicate_overlapping_and_invalid_results() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 2.0));
    add(&mut editor, tl, track, clip(101, 2.0, 2.0));
    add(&mut editor, tl, track, clip(102, 4.0, 2.0));
    let before = editor.project.clone();

    let ripple = |clip: Clip, shifted: Vec<(u64, f64, f64)>| Command::RippleDeleteClip {
        timeline_id: tl,
        track_id: track,
        clip,
        shifted,
    };
    // Deleting a clip that is not on the track.
    assert!(matches!(
        editor.execute(ripple(clip(999, 0.0, 2.0), vec![])),
        Err(CoreError::ClipNotFound(999))
    ));
    // Unknown timeline.
    assert!(matches!(
        editor.execute(Command::RippleDeleteClip {
            timeline_id: BAD_TL,
            track_id: track,
            clip: clip(100, 0.0, 2.0),
            shifted: vec![],
        }),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    // Stale recorded position for a shifted clip.
    let err = editor
        .execute(ripple(clip(100, 0.0, 2.0), vec![(101, 3.0, 1.0)]))
        .unwrap_err();
    assert!(err.to_string().contains("ripple state stale"), "{err}");
    // Shifted clip that does not exist.
    assert!(matches!(
        editor.execute(ripple(clip(100, 0.0, 2.0), vec![(999, 2.0, 0.0)])),
        Err(CoreError::ClipNotFound(999))
    ));
    // Result would overlap: 101 shifts to [3,5), into 102 [4,6).
    assert!(matches!(
        editor.execute(ripple(clip(100, 0.0, 2.0), vec![(101, 2.0, 3.0)])),
        Err(CoreError::Overlap { .. })
    ));
    // Result would be invalid: 101 shifts to a negative start.
    assert!(matches!(
        editor.execute(ripple(clip(100, 0.0, 2.0), vec![(101, 2.0, -1.0)])),
        Err(CoreError::Invalid(_))
    ));
    // Un-ripple while the clip still exists is a duplicate.
    let err = editor
        .execute(Command::UnrippleDeleteClip {
            timeline_id: tl,
            track_id: track,
            clip: clip(100, 0.0, 2.0),
            shifted: vec![],
        })
        .unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(editor.project, before);

    // A direct un-ripple after a real ripple restores everything.
    let cmd = Command::ripple_delete(&editor.project, tl, 100).unwrap();
    editor.execute(cmd).unwrap();
    editor
        .execute(Command::UnrippleDeleteClip {
            timeline_id: tl,
            track_id: track,
            clip: clip(100, 0.0, 2.0),
            shifted: vec![(101, 2.0, 0.0), (102, 4.0, 2.0)],
        })
        .unwrap();
    let timeline = editor.project.timeline(tl).unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 2.0);
    assert_eq!(timeline.find_clip(102).unwrap().1.start_secs, 4.0);
}

#[test]
fn title_opacity_canvas_reject_unknown_and_keep_name_on_empty_first_line() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    let mut title = clip(100, 0.0, 3.0);
    title.kind = ClipKind::Text;
    title.name = "keep-me".into();
    title.text = Some("old".into());
    add(&mut editor, tl, track, title);

    let update = |timeline_id, clip_id, new_text: Option<String>| Command::UpdateTitle {
        timeline_id,
        clip_id,
        old_text: Some("old".into()),
        new_text,
        old_style: None,
        new_style: None,
    };
    assert!(matches!(
        editor.execute(update(BAD_TL, 100, Some("x".into()))),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(update(tl, 999, Some("x".into()))),
        Err(CoreError::ClipNotFound(999))
    ));
    // Empty first line: text changes, timeline label does not.
    editor
        .execute(update(tl, 100, Some("\nsecond line".into())))
        .unwrap();
    let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
    assert_eq!(c.text.as_deref(), Some("\nsecond line"));
    assert_eq!(c.name, "keep-me");
    // Clearing the text also keeps the label.
    editor.execute(update(tl, 100, None)).unwrap();
    let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
    assert_eq!(c.text, None);
    assert_eq!(c.name, "keep-me");

    let opacity = |timeline_id, clip_id| Command::SetOpacity {
        timeline_id,
        clip_id,
        old_opacity: 1.0,
        new_opacity: 0.5,
    };
    assert!(matches!(
        editor.execute(opacity(BAD_TL, 100)),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(opacity(tl, 999)),
        Err(CoreError::ClipNotFound(999))
    ));
    assert!(matches!(
        editor.execute(Command::SetCanvas {
            timeline_id: BAD_TL,
            old: (1920, 1080, 30.0),
            new: (1280, 720, 30.0),
        }),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
}

#[test]
fn p1_speed_swap_reject_unknown_targets_and_invalid_state() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    add(&mut editor, tl, track, clip(101, 4.0, 4.0));
    let before = editor.project.clone();

    let p1 = |timeline_id, clip_id, new: ClipP1| Command::UpdateClipP1 {
        timeline_id,
        clip_id,
        old: ClipP1::default(),
        new,
    };
    assert!(matches!(
        editor.execute(p1(BAD_TL, 100, ClipP1::default())),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(p1(tl, 999, ClipP1::default())),
        Err(CoreError::ClipNotFound(999))
    ));
    let bad_volume = ClipP1 {
        volume: 3.0,
        ..Default::default()
    };
    let err = editor.execute(p1(tl, 100, bad_volume)).unwrap_err();
    assert!(err.to_string().contains("volume"), "{err}");

    let speed = |timeline_id, clip_id, new: (f64, ClipP1)| Command::SetClipSpeed {
        timeline_id,
        clip_id,
        old: (4.0, ClipP1::default()),
        new,
    };
    assert!(matches!(
        editor.execute(speed(BAD_TL, 100, (2.0, ClipP1::default()))),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(speed(tl, 999, (2.0, ClipP1::default()))),
        Err(CoreError::ClipNotFound(999))
    ));
    let bad_speed = ClipP1 {
        speed: 99.0,
        ..Default::default()
    };
    assert!(editor.execute(speed(tl, 100, (2.0, bad_speed))).is_err());
    // Slowing down grows the clip into its neighbour: overlap.
    let slow = ClipP1 {
        speed: 0.5,
        ..Default::default()
    };
    assert!(matches!(
        editor.execute(speed(tl, 100, (8.0, slow))),
        Err(CoreError::Overlap { clip_id: 100, .. })
    ));

    let swap = |timeline_id, clip_id| Command::SwapClipMedia {
        timeline_id,
        clip_id,
        old: (None, "clip-100".into(), 0.0),
        new: (None, "renamed".into(), 0.0),
    };
    assert!(matches!(
        editor.execute(swap(BAD_TL, 100)),
        Err(CoreError::TimelineNotFound(BAD_TL))
    ));
    assert!(matches!(
        editor.execute(swap(tl, 999)),
        Err(CoreError::ClipNotFound(999))
    ));
    assert_eq!(editor.project, before);
}

#[test]
fn amend_false_paths_leave_undo_stack_untouched() {
    // Empty stack: every amend declines.
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    assert!(!editor.amend_last_set_opacity(tl, 100, 0.5));
    assert!(!editor.amend_last_update_clip_p1(tl, 100, ClipP1::default()));
    assert!(!editor.amend_last_set_clip_speed(tl, 100, 2.0, ClipP1::default()));

    // Batch step (len != 1): every amend declines.
    editor
        .execute_batch(vec![
            Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(100, 0.0, 4.0),
            },
            Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(101, 4.0, 4.0),
            },
        ])
        .unwrap();
    assert!(!editor.amend_last_set_opacity(tl, 100, 0.5));
    assert!(!editor.amend_last_update_clip_p1(tl, 100, ClipP1::default()));
    assert!(!editor.amend_last_set_clip_speed(tl, 100, 2.0, ClipP1::default()));

    // Single step of the wrong kind / wrong clip declines.
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    assert!(!editor.amend_last_set_opacity(tl, 100, 0.5));
    assert!(!editor.amend_last_update_clip_p1(tl, 100, ClipP1::default()));
    assert!(!editor.amend_last_set_clip_speed(tl, 100, 2.0, ClipP1::default()));
    editor
        .execute(Command::SetOpacity {
            timeline_id: tl,
            clip_id: 100,
            old_opacity: 1.0,
            new_opacity: 0.6,
        })
        .unwrap();
    assert!(!editor.amend_last_set_opacity(tl, 999, 0.5));
    assert!(!editor.amend_last_set_opacity(BAD_TL, 100, 0.5));
    assert!(!editor.amend_last_update_clip_p1(tl, 100, ClipP1::default()));
    assert!(!editor.amend_last_set_clip_speed(tl, 100, 2.0, ClipP1::default()));

    // Matching step but the clip vanished outside the command
    // layer: amend declines AND the stored inverse is untouched,
    // so after restoring the clip undo/redo still land on the
    // executed values (1.0 / 0.6), not the amended 0.25.
    let removed = editor.project.timelines[0].tracks[0].clips.remove(0);
    assert!(!editor.amend_last_set_opacity(tl, 100, 0.25));
    editor.project.timelines[0].tracks[0].clips.push(removed);
    assert!(editor.undo().unwrap());
    let opacity = |e: &Editor| {
        e.project
            .timeline(tl)
            .unwrap()
            .find_clip(100)
            .unwrap()
            .1
            .opacity
    };
    assert_eq!(opacity(&editor), 1.0);
    assert!(editor.redo().unwrap());
    assert_eq!(opacity(&editor), 0.6);

    // Same guarantee for the P1 and speed amends.
    let state = ClipP1 {
        volume: 0.5,
        ..Default::default()
    };
    editor
        .execute(Command::UpdateClipP1 {
            timeline_id: tl,
            clip_id: 100,
            old: ClipP1::default(),
            new: state,
        })
        .unwrap();
    let removed = editor.project.timelines[0].tracks[0].clips.remove(0);
    let amended = ClipP1 {
        volume: 0.25,
        ..Default::default()
    };
    assert!(!editor.amend_last_update_clip_p1(tl, 100, amended));
    editor.project.timelines[0].tracks[0].clips.push(removed);
    assert!(editor.undo().unwrap());
    assert!(editor.redo().unwrap());
    assert_eq!(
        editor
            .project
            .timeline(tl)
            .unwrap()
            .find_clip(100)
            .unwrap()
            .1
            .p1
            .volume,
        0.5
    );

    let fast = ClipP1 {
        speed: 2.0,
        ..Default::default()
    };
    editor
        .execute(Command::SetClipSpeed {
            timeline_id: tl,
            clip_id: 100,
            old: (4.0, ClipP1::default()),
            new: (2.0, fast.clone()),
        })
        .unwrap();
    let removed = editor.project.timelines[0].tracks[0].clips.remove(0);
    assert!(!editor.amend_last_set_clip_speed(tl, 100, 1.0, fast));
    editor.project.timelines[0].tracks[0].clips.push(removed);
    assert!(editor.undo().unwrap());
    assert!(editor.redo().unwrap());
    let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
    assert_eq!(c.duration_secs, 2.0);
}

#[test]
fn undo_redo_failure_preserves_the_step() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));

    // Break the inverse (clip removed outside the command layer):
    // undo errors but the step survives for a retry.
    let removed = editor.project.timelines[0].tracks[0].clips.remove(0);
    assert!(matches!(editor.undo(), Err(CoreError::ClipNotFound(100))));
    assert!(editor.can_undo());
    editor.project.timelines[0].tracks[0].clips.push(removed);
    assert!(editor.undo().unwrap());
    assert!(editor.project.timeline(tl).unwrap().tracks[0]
        .clips
        .is_empty());

    // Break the redo the same way (clip re-inserted by hand).
    editor.project.timelines[0].tracks[0]
        .clips
        .push(clip(100, 0.0, 4.0));
    assert!(editor.redo().is_err());
    assert!(editor.can_redo());
    editor.project.timelines[0].tracks[0].clips.clear();
    assert!(editor.redo().unwrap());
    assert_eq!(
        editor.project.timeline(tl).unwrap().tracks[0].clips.len(),
        1
    );
}

#[test]
fn codec_labels_encoder_names_and_mapped_crf() {
    assert_eq!(ExportCodec::H264.label(), "H.264");
    assert_eq!(ExportCodec::Hevc.label(), "HEVC");
    assert_eq!(ExportCodec::Av1.label(), "AV1");
    let names = [
        (ExportEncoder::Software, ["libx264", "libx265", "libsvtav1"]),
        (
            ExportEncoder::Nvenc,
            ["h264_nvenc", "hevc_nvenc", "av1_nvenc"],
        ),
        (
            ExportEncoder::QuickSync,
            ["h264_qsv", "hevc_qsv", "av1_qsv"],
        ),
        (ExportEncoder::Amf, ["h264_amf", "hevc_amf", "av1_amf"]),
    ];
    for (encoder, expected) in names {
        for (codec, name) in [ExportCodec::H264, ExportCodec::Hevc, ExportCodec::Av1]
            .into_iter()
            .zip(expected)
        {
            assert_eq!(encoder.ffmpeg_name_for(codec), name);
        }
    }
    for (codec, crf) in [
        (ExportCodec::H264, 18),
        (ExportCodec::Hevc, 18),
        (ExportCodec::Av1, 30),
    ] {
        let prefs = ExportPreferences {
            codec,
            ..Default::default()
        };
        assert_eq!(prefs.mapped_crf(), crf);
    }
}

#[test]
fn clip_validation_and_source_time_edges() {
    let (mut editor, tl, track, _) = editor_with_two_tracks();

    // Opacity out of range is rejected at add time.
    let mut bad = clip(100, 0.0, 4.0);
    bad.opacity = 1.5;
    let err = editor
        .execute(Command::AddClip {
            timeline_id: tl,
            track_id: track,
            clip: bad,
        })
        .unwrap_err();
    assert!(err.to_string().contains("opacity"), "{err}");

    // Text outline out of range, via clip style and via title update.
    let mut bad = clip(100, 0.0, 4.0);
    bad.kind = ClipKind::Text;
    bad.text_style = Some(TextStyle {
        outline_px: 99.0,
        ..Default::default()
    });
    let err = editor
        .execute(Command::AddClip {
            timeline_id: tl,
            track_id: track,
            clip: bad,
        })
        .unwrap_err();
    assert!(err.to_string().contains("outline"), "{err}");

    // Invalid P1 state on the clip itself.
    let mut bad = clip(100, 0.0, 4.0);
    bad.p1.volume = -1.0;
    assert!(editor
        .execute(Command::AddClip {
            timeline_id: tl,
            track_id: track,
            clip: bad,
        })
        .is_err());
    assert!(!editor.can_undo());

    // Source-time mapping before the clip start extrapolates at
    // the start speed; timeline_time_at_source inverts it.
    let mut sped = clip(100, 10.0, 4.0);
    sped.source_in_secs = 5.0;
    sped.p1.speed = 2.0;
    assert_eq!(sped.source_time_at(9.0), 3.0);
    assert_eq!(sped.source_time_at(12.0), 9.0);
    // Bisection inverse: exact up to float error.
    assert!((sped.timeline_time_at_source(9.0) - 12.0).abs() < 1e-9);
    assert_eq!(sped.timeline_time_at_source(3.0), 9.0);
    assert_eq!(sped.timeline_time_at_source(5.0), 10.0);
}

#[test]
fn p1_labels_validation_and_mapping_edges() {
    assert_eq!(KeyframeProperty::Opacity.label(), "opacity");
    assert_eq!(KeyframeProperty::Scale.label(), "scale");
    assert_eq!(KeyframeProperty::OffsetX.label(), "offset x");
    assert_eq!(KeyframeProperty::OffsetY.label(), "offset y");
    assert_eq!(KeyframeProperty::Volume.label(), "volume");
    assert_eq!(KeyframeProperty::Speed.label(), "speed");
    assert_eq!(Easing::Linear.label(), "linear");
    assert_eq!(Easing::EaseIn.label(), "ease-in");
    assert_eq!(Easing::EaseOut.label(), "ease-out");
    assert_eq!(Easing::EaseInOut.label(), "ease-in-out");
    assert_eq!(TransitionKind::Crossfade.label(), "crossfade");
    assert_eq!(TransitionKind::DipToBlack.label(), "dip to black");
    assert_eq!(EffectKind::Brightness.label(), "brightness");
    assert_eq!(EffectKind::Contrast.label(), "contrast");
    assert_eq!(EffectKind::Saturation.label(), "saturation");
    assert_eq!(EffectKind::Blur.label(), "blur");

    // Volume / keyframe / effect validation, each named.
    let p1 = ClipP1 {
        volume: f64::NAN,
        ..Default::default()
    };
    assert!(p1.validate(4.0).unwrap_err().to_string().contains("volume"));

    let mut p1 = ClipP1::default();
    p1.keyframes.opacity = vec![Keyframe::new(0.5, 0.5), Keyframe::new(0.25, 0.5)];
    assert!(p1.validate(4.0).unwrap_err().to_string().contains("sorted"));

    let mut p1 = ClipP1::default();
    p1.effects.push(Effect {
        value: 99.0,
        ..Effect::new(EffectKind::Blur)
    });
    assert!(p1.validate(4.0).unwrap_err().to_string().contains("blur"));

    // Effect JSON without `enabled` defaults to enabled.
    let effect: Effect = serde_json::from_str(r#"{"kind":"blur","value":5.0}"#).unwrap();
    assert!(effect.enabled);
    assert!(effect.is_active());

    // Split remapping at the very edges (unvalidated fractions
    // outside 0..=1 still remap into range instead of dividing
    // by zero).
    let keyframes = strandcut_core::ClipKeyframes {
        opacity: vec![Keyframe::new(-0.5, 0.0), Keyframe::new(1.5, 1.0)],
        ..Default::default()
    };
    let (left, _) = keyframes.split_at(0.0);
    assert_eq!(left.opacity[0].fraction, 0.0);
    let (_, right) = keyframes.split_at(1.0);
    assert_eq!(right.opacity.last().unwrap().fraction, 1.0);

    // Inverse source mapping edges.
    let p1 = ClipP1 {
        speed: 2.0,
        ..Default::default()
    };
    assert_eq!(p1.fraction_at_source_offset(0.0, 1.0), 0.0);
    assert_eq!(p1.fraction_at_source_offset(-1.0, 1.0), 0.0);
    assert_eq!(p1.fraction_at_source_offset(4.0, -2.0), -0.25);
    assert_eq!(p1.fraction_at_source_offset(4.0, 0.0), 0.0);
}

#[test]
fn effective_transition_gap_and_oversize_are_inert() {
    let transition = Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    };
    let mut incoming = clip(101, 4.0, 4.0);
    incoming.p1.transition_in = Some(transition);

    // No previous clip at all.
    assert_eq!(effective_transition(&[&incoming], &incoming), None);
    // Previous clip ends before a gap.
    let previous = clip(100, 0.0, 2.0);
    assert_eq!(
        effective_transition(&[&previous, &incoming], &incoming),
        None
    );
    // Adjacent but the transition is longer than the previous clip.
    let short_previous = clip(100, 3.5, 0.5);
    assert_eq!(
        effective_transition(&[&short_previous, &incoming], &incoming),
        None
    );
    // Adjacent and fits both: effective.
    let previous = clip(100, 0.0, 4.0);
    assert_eq!(
        effective_transition(&[&previous, &incoming], &incoming),
        Some(transition)
    );
}

#[test]
fn project_io_failure_paths_and_migration_repairs() {
    let dir = temp_dir("project-io");
    let project = Project::new("io-edges");

    // Unsupported version: variant + Display text.
    let mut future = project.clone();
    future.format_version = strandcut_core::PROJECT_FORMAT_VERSION + 1;
    let err = migrate_project(future).unwrap_err();
    assert!(matches!(err, ProjectIoError::UnsupportedVersion(v) if v == 2));
    assert!(
        err.to_string()
            .contains("unsupported project format version 2"),
        "{err}"
    );

    // Loading a missing file and a malformed file.
    let err = load_project(&dir.join("missing.strandcut.json")).unwrap_err();
    assert!(matches!(err, ProjectIoError::Io(_)));
    assert!(err.to_string().contains("project file I/O error"), "{err}");
    let bad = dir.join("bad.strandcut.json");
    std::fs::write(&bad, "{not json").unwrap();
    let err = load_project(&bad).unwrap_err();
    assert!(matches!(err, ProjectIoError::Json(_)));
    assert!(err.to_string().contains("not valid JSON"), "{err}");

    // Save under a path whose parent is a regular file: the temp
    // write fails and nothing is created.
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let err = save_project_atomic(&project, &blocker.join("p.strandcut.json")).unwrap_err();
    assert!(matches!(err, ProjectIoError::Io(_)));

    // Rename onto a non-empty directory fails; the temp sibling
    // is cleaned up and the directory is untouched.
    let dest = dir.join("dest.strandcut.json");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("keep.txt"), "keep").unwrap();
    let err = save_project_atomic(&project, &dest).unwrap_err();
    assert!(matches!(err, ProjectIoError::Io(_)));
    assert!(dest.join("keep.txt").exists());
    assert!(!dir.join("dest.strandcut.json.tmp").exists());

    // Migration: media ids count toward the next_id repair, and
    // an already-large next_id is left alone.
    let json = r#"{
        "name": "ancient",
        "media": [{"id": 42, "path": "a.mp4", "kind": "video"}],
        "timelines": [{
            "id": 7, "name": "Timeline 1", "width": 1920, "height": 1080,
            "fps": 30.0, "tracks": []
        }],
        "next_id": 100
    }"#;
    let ancient: Project = serde_json::from_str(json).unwrap();
    let migrated = migrate_project(ancient).unwrap();
    assert_eq!(migrated.next_id, 100);
    assert_eq!(migrated.format_version, 1);

    let json = json.replace("\"next_id\": 100", "\"next_id\": 3");
    let ancient: Project = serde_json::from_str(&json).unwrap();
    let migrated = migrate_project(ancient).unwrap();
    assert_eq!(migrated.next_id, 43);
    // Media survived migration.
    assert_eq!(migrated.media[0].kind, MediaKind::Video);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subtitle_format_from_path_and_entities() {
    assert_eq!(
        SubtitleFormat::from_path(Path::new("movie.vtt")),
        Some(SubtitleFormat::WebVtt)
    );
    assert_eq!(
        SubtitleFormat::from_path(Path::new("movie.VTT")),
        Some(SubtitleFormat::WebVtt)
    );
    assert_eq!(
        SubtitleFormat::from_path(Path::new("movie.srt")),
        Some(SubtitleFormat::Srt)
    );
    assert_eq!(SubtitleFormat::from_path(Path::new("movie.txt")), None);
    assert_eq!(SubtitleFormat::WebVtt.extension(), "vtt");

    let parsed = parse_subtitles(
        "1\n00:00:01,000 --> 00:00:02,000\n&lt;hi&gt; &quot;there&quot; &amp; welcome\n",
    );
    assert_eq!(parsed.cues.len(), 1);
    assert_eq!(parsed.cues[0].text, "<hi> \"there\" & welcome");
}

#[test]
fn diag_levels_and_append_log_io_failures() {
    for (level, name) in [
        (LogLevel::Error, "error"),
        (LogLevel::Warn, "warn"),
        (LogLevel::Info, "info"),
        (LogLevel::Debug, "debug"),
    ] {
        let line = diag::format_log_line(7, level, "test", "msg");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["level"], name);
    }

    let dir = temp_dir("diag-io");

    // Log dir path is a regular file: create_dir_all fails.
    let file_dir = dir.join("not-a-dir");
    std::fs::write(&file_dir, "x").unwrap();
    assert!(diag::append_log(&file_dir, LogLevel::Info, "t", "m").is_err());

    // Active log path is a directory: open fails.
    let blocked = dir.join("blocked");
    std::fs::create_dir_all(blocked.join("strandcut.log")).unwrap();
    assert!(diag::append_log(&blocked, LogLevel::Info, "t", "m").is_err());

    // Rotation shift failure: .2 is a non-empty directory and
    // .3 already exists as a non-empty directory, so renaming
    // .2 -> .3 fails.
    let shifting = dir.join("shifting");
    for name in ["strandcut.log.2", "strandcut.log.3"] {
        std::fs::create_dir_all(shifting.join(name)).unwrap();
        std::fs::write(shifting.join(name).join("keep"), "k").unwrap();
    }
    std::fs::write(
        shifting.join("strandcut.log"),
        "x".repeat((diag::LOG_MAX_BYTES as usize) + 1),
    )
    .unwrap();
    assert!(diag::append_log(&shifting, LogLevel::Info, "t", "m").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

/// The only test in this binary that touches process env /
/// the panic hook, so parallel tests cannot race it (other
/// tests here use explicit paths only).
#[test]
fn diag_env_log_diagnostics_and_panic_hook() {
    let dir = temp_dir("diag-env");
    let saved: Vec<(&str, Option<String>)> = ["STRANDCUT_DATA_DIR", "HOME", "XDG_DATA_HOME"]
        .into_iter()
        .map(|key| (key, std::env::var(key).ok()))
        .collect();

    std::env::set_var("STRANDCUT_DATA_DIR", &dir);
    assert_eq!(diag::user_data_dir(), Some(dir.clone()));
    assert_eq!(diag::log_dir(), Some(dir.join("logs")));

    // Empty log file is reported as such.
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    std::fs::write(dir.join("logs").join("strandcut.log"), "").unwrap();
    let report = diag::diagnostics_report(&[]);
    assert!(report.contains("(log empty)"), "{report}");

    // log() appends through the env-resolved directory.
    diag::log(LogLevel::Info, "edges", "hello-diag");
    let report = diag::diagnostics_report(&[("libav", "off")]);
    assert!(report.contains("hello-diag"), "{report}");
    assert!(report.contains("libav: off"), "{report}");

    // Panic hook records &str, String and non-string payloads.
    diag::install_panic_hook();
    let _ = std::panic::catch_unwind(|| panic!("boom-str"));
    let _ = std::panic::catch_unwind(|| panic!("{}", "boom-string".to_string()));
    let _ = std::panic::catch_unwind(|| std::panic::panic_any(42_i32));
    let log_text = std::fs::read_to_string(dir.join("logs").join("strandcut.log")).unwrap();
    assert!(log_text.contains("boom-str"), "{log_text}");
    assert!(log_text.contains("boom-string"), "{log_text}");
    assert!(log_text.contains("non-string panic payload"), "{log_text}");
    assert!(log_text.contains("\"target\":\"panic\""), "{log_text}");

    // No resolvable data directory: log() no-ops, the report
    // says so instead of failing.
    if cfg!(target_os = "linux") {
        std::env::set_var("STRANDCUT_DATA_DIR", "");
        std::env::remove_var("HOME");
        std::env::remove_var("XDG_DATA_HOME");
        assert_eq!(diag::user_data_dir(), None);
        diag::log(LogLevel::Error, "edges", "nowhere");
        let report = diag::diagnostics_report(&[]);
        assert!(
            report.contains("(no user data directory resolved)"),
            "{report}"
        );
    }

    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn split_rejects_duplicate_half_ids_from_stale_next_id() {
    // Regression: SplitClip apply did not check id collisions, so a
    // hand-edited project with a stale next_id could mint a second
    // clip with an id already on the track.
    let (mut editor, tl, track, _) = editor_with_two_tracks();
    add(&mut editor, tl, track, clip(100, 0.0, 4.0));
    add(&mut editor, tl, track, clip(101, 4.0, 4.0));
    let before = editor.project.clone();
    // Right half reuses clip 101's id (stale allocator).
    assert!(matches!(
        editor.execute(Command::SplitClip {
            timeline_id: tl,
            track_id: track,
            original: clip(100, 0.0, 4.0),
            left: clip(100, 0.0, 2.0),
            right: clip(101, 2.0, 2.0),
        }),
        Err(CoreError::Invalid(_))
    ));
    // Both halves sharing one id is likewise rejected.
    assert!(matches!(
        editor.execute(Command::SplitClip {
            timeline_id: tl,
            track_id: track,
            original: clip(100, 0.0, 4.0),
            left: clip(100, 0.0, 2.0),
            right: clip(100, 2.0, 2.0),
        }),
        Err(CoreError::Invalid(_))
    ));
    assert_eq!(editor.project, before, "rejected splits must not mutate");
}

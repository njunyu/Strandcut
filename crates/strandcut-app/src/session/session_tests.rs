use super::*;
use strandcut_core::Track;

/// Session whose timeline has two tracks and two clips on track 1
/// ([0,4) media 900, [4,8) media 901) plus one on track 2.
fn session_with_clips() -> Session {
    let mut session = Session::new_project("test");
    let project = &mut session.editor.project;
    for (media_id, path) in [(900, "a.mp4"), (901, "b.mp4")] {
        project.media.push(MediaItem {
            id: media_id,
            path: path.into(),
            kind: MediaKind::Video,
            duration_secs: Some(10.0),
            width: None,
            height: None,
        });
    }
    let track2 = project.alloc_id();
    project.timelines[0]
        .tracks
        .push(Track::new(track2, "Track 2"));
    let clip = |id, media_id, start, source_in| Clip {
        id,
        kind: ClipKind::Video,
        media_id: Some(media_id),
        name: format!("clip-{id}"),
        start_secs: start,
        duration_secs: 4.0,
        source_in_secs: source_in,
        text: None,
        text_style: None,
        opacity: 1.0,
        p1: Default::default(),
    };
    project.timelines[0].tracks[0]
        .clips
        .push(clip(100, 900, 0.0, 1.0));
    project.timelines[0].tracks[0]
        .clips
        .push(clip(101, 901, 4.0, 0.0));
    project.timelines[0].tracks[1]
        .clips
        .push(clip(102, 900, 2.0, 0.0));
    session
}

#[test]
fn p1_keyframe_effect_transition_ops_with_undo() {
    let mut session = session_with_clips();
    // Clip 101 [4,8) adjacent after 100 [0,4) on track 1.
    session.selected_clip = Some(101);
    session.playhead_secs = 4.0;
    // Add opacity keyframe at head (captures evaluated 1.0),
    // then slider-edit at playhead writes that keyframe.
    assert!(session
        .add_keyframe_at_playhead(KeyframeProperty::Opacity)
        .unwrap());
    assert!(session
        .set_selected_property(KeyframeProperty::Opacity, 0.0)
        .unwrap());
    session.playhead_secs = 8.0;
    assert!(session
        .add_keyframe_at_playhead(KeyframeProperty::Opacity)
        .unwrap());
    // Replacing the tail keyframe value via slider at t=8.
    assert!(session
        .set_selected_property(KeyframeProperty::Opacity, 1.0)
        .unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert!((clip.evaluated_at(4.0).opacity - 0.0).abs() < 1e-9);
    assert!((clip.evaluated_at(6.0).opacity - 0.5).abs() < 1e-9);
    assert!((clip.evaluated_at(8.0).opacity - 1.0).abs() < 1e-9);
    // Scale slider creates a keyframe (no static field).
    session.playhead_secs = 6.0;
    assert!(session
        .set_selected_property(KeyframeProperty::Scale, 2.0)
        .unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert!((clip.evaluated_at(6.0).scale - 2.0).abs() < 1e-9);
    // Delete keyframe near playhead.
    assert!(session
        .delete_keyframe_near_playhead(KeyframeProperty::Scale)
        .unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert!(clip.p1.keyframes.scale.is_empty());
    // Effects: add, set value, toggle, remove.
    assert!(session.add_effect(EffectKind::Saturation).unwrap());
    assert!(session.set_effect(0, Some(0.0), None).unwrap());
    assert!(session.set_effect(0, None, Some(false)).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.p1.effects.len(), 1);
    assert!(!clip.p1.effects[0].enabled);
    assert!(session.remove_effect(0).unwrap());
    // Transition: adjacent previous clip exists.
    assert!(session
        .set_selected_transition_kind(Some(TransitionKind::Crossfade), 1.0)
        .unwrap());
    // Too long for the previous clip (4s) is rejected.
    assert!(session
        .set_selected_transition_kind(Some(TransitionKind::Crossfade), 5.0)
        .is_err());
    // Preview sources inside the window: ghost 100 below
    // incoming 101, complementary weights at midpoint 4.5.
    let sources = session.preview_sources_at(4.5);
    let track0: Vec<_> = sources.iter().filter(|s| s.track_index == 0).collect();
    assert_eq!(track0.len(), 2, "{sources:?}");
    assert_eq!(track0[0].clip_id, 100);
    // Video weights: ghost opaque, incoming alpha 0.5.
    assert!((track0[0].transition_weight - 1.0).abs() < 1e-9);
    // Ghost source time runs into the handle: 1.0 + 4.5.
    assert!((track0[0].source_time_secs - 5.5).abs() < 1e-9);
    assert_eq!(track0[1].clip_id, 101);
    assert!((track0[1].transition_weight - 0.5).abs() < 1e-9);
    // Playback segments carry the ghost render end.
    let segments = session.playback_segments();
    let outgoing = segments.iter().find(|s| s.clip_id == 100).unwrap();
    assert!((outgoing.render_end_secs() - 5.0).abs() < 1e-9);
    assert!((outgoing.transition_weight_at(4.5) - 1.0).abs() < 1e-9);
    assert!((outgoing.transition_audio_weight_at(4.5) - 0.5).abs() < 1e-9);
    // Undo the transition; ghost disappears.
    assert!(session.undo().unwrap());
    let sources = session.preview_sources_at(4.5);
    assert_eq!(sources.iter().filter(|s| s.track_index == 0).count(), 1);
    // Transition on the first clip (no previous) errors.
    session.selected_clip = Some(100);
    assert!(session
        .set_selected_transition_kind(Some(TransitionKind::DipToBlack), 1.0)
        .is_err());
}

#[test]
fn legacy_color_effects_stay_adjustable_after_browser_removal() {
    // Single-entry #14 compatibility: a project saved
    // when the effects browser still offered color
    // entries carries brightness/grade in the clip
    // chain. The browser no longer offers them, but
    // loading must not drop them and the inspector
    // chain operations (adjust / toggle / remove, the
    // session methods behind its callbacks) must keep
    // working on them.
    let mut session = session_with_clips();
    {
        let clip = &mut session.editor.project.timelines[0].tracks[0].clips[0];
        let mut brightness = Effect::new(EffectKind::Brightness);
        brightness.set_param(0, 0.2);
        let mut grade = Effect::new(EffectKind::Grade);
        grade.set_param(0, 0.5); // exposure EV
        grade.set_param(1, 0.25); // contrast
        clip.p1.effects = vec![brightness, grade];
    }
    // Round-trip through project JSON, as opening the
    // old file would.
    let json = serde_json::to_string(&session.editor.project).unwrap();
    assert!(json.contains("\"brightness\""));
    assert!(json.contains("\"grade\""));
    let loaded: Project = serde_json::from_str(&json).unwrap();
    session.editor.project = loaded;
    session.selected_clip = Some(100);
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.p1.effects.len(), 2);
    assert_eq!(clip.p1.effects[0].kind, EffectKind::Brightness);
    assert!((clip.p1.effects[0].param(0) - 0.2).abs() < 1e-9);
    assert_eq!(clip.p1.effects[1].kind, EffectKind::Grade);
    assert!((clip.p1.effects[1].param(1) - 0.25).abs() < 1e-9);
    // Inspector chain: adjust a parameter, toggle
    // enabled, remove — none of it silently dropped.
    assert!(session.set_effect_param(0, 0, -0.3).unwrap());
    assert!(session.set_effect_param(1, 8, 0.4).unwrap()); // saturation
    assert!(session.set_effect(0, None, Some(false)).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert!((clip.p1.effects[0].param(0) + 0.3).abs() < 1e-9);
    assert!(!clip.p1.effects[0].enabled);
    assert!((clip.p1.effects[1].param(8) - 0.4).abs() < 1e-9);
    assert!(session.remove_effect(1).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.p1.effects.len(), 1);
    assert_eq!(clip.p1.effects[0].kind, EffectKind::Brightness);
    // Undo restores the removed grade effect.
    assert!(session.undo().unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.p1.effects.len(), 2);
}

#[test]
fn library_items_and_append_media_clip() {
    let mut session = session_with_clips();
    let items = session.library_items();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name, "a");
    assert_eq!(items[0].kind, MediaKind::Video);
    // Append media 900: lands after clip 101 ([4,8)) on the
    // first track, full 10s duration, selected, undoable.
    let clip_id = session.append_media_clip(900).unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.id, clip_id);
    assert_eq!(clip.start_secs, 8.0);
    assert_eq!(clip.duration_secs, 10.0);
    assert!(session.undo().unwrap());
    assert!(session
        .project()
        .active_timeline()
        .unwrap()
        .find_clip(clip_id)
        .is_err());
    // Unknown media id errors instead of panicking.
    assert!(session.append_media_clip(424242).is_err());
}

#[test]
fn clip_at_uses_half_open_intervals() {
    let session = session_with_clips();
    assert_eq!(session.clip_at(0, 0.0), Some(100));
    assert_eq!(session.clip_at(0, 3.99), Some(100));
    assert_eq!(session.clip_at(0, 4.0), Some(101));
    assert_eq!(session.clip_at(0, 8.0), None);
    assert_eq!(session.clip_at(1, 3.0), Some(102));
    assert_eq!(session.clip_at(9, 1.0), None);
}

#[test]
fn preview_source_maps_playhead_to_source_time() {
    let session = session_with_clips();
    // Track 1 wins over track 2 (topmost visible first); clip 100
    // starts at source_in 1.0, so playhead 2.5 -> source 3.5.
    let source = session.preview_source_at(2.5).unwrap();
    assert_eq!(source.clip_id, 100);
    assert_eq!(source.media_id, 900);
    assert!((source.source_time_secs - 3.5).abs() < 1e-9);
    assert!(source.path.ends_with("a.mp4"));
    // Past the end: placeholder (None), not an error.
    assert!(session.preview_source_at(99.0).is_none());
}

#[test]
fn split_and_delete_go_through_commands_with_undo() {
    let mut session = session_with_clips();
    session.playhead_secs = 6.0;
    session.selected_clip = Some(101);
    let right = session.split_at_playhead().unwrap();
    assert_eq!(session.duration_secs(), 8.0);
    assert_eq!(session.selected_clip, Some(right));
    assert!(session.is_dirty());

    session.delete_selected().unwrap();
    assert_eq!(session.duration_secs(), 6.0);
    assert_eq!(session.selected_clip, None);

    assert!(session.undo().unwrap()); // un-delete
    assert!(session.undo().unwrap()); // un-split
    assert_eq!(session.duration_secs(), 8.0);
    assert!(session.redo().unwrap());
    assert!(session.redo().unwrap());
    assert_eq!(session.duration_secs(), 6.0);
}

#[test]
fn split_without_clip_under_playhead_errors() {
    let mut session = session_with_clips();
    session.playhead_secs = 50.0;
    assert!(session.split_at_playhead().is_err());
    assert!(session.delete_selected().is_err());
}

#[test]
fn stored_media_path_relativizes_under_project_dir() {
    let project = Path::new("/home/user/proj/demo.strandcut.json");
    // Stored paths use native separators; normalize for the
    // assertion so it holds on Windows too.
    let norm = |s: String| s.replace('\\', "/");
    assert_eq!(
        norm(stored_media_path(
            Some(project),
            Path::new("/home/user/proj/media/a.mp4")
        )),
        "media/a.mp4"
    );
    assert_eq!(
        norm(stored_media_path(
            Some(project),
            Path::new("/elsewhere/a.mp4")
        )),
        "/elsewhere/a.mp4"
    );
    assert_eq!(
        norm(stored_media_path(None, Path::new("/x/a.mp4"))),
        "/x/a.mp4"
    );
}

#[test]
fn ripple_delete_selected_shifts_and_undoes() {
    let mut session = session_with_clips();
    // Track 1: [0,4) 100, [4,8) 101. Ripple-delete 100.
    session.selected_clip = Some(100);
    session.ripple_delete_selected().unwrap();
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 0.0);
    // Track 2 clip untouched.
    assert_eq!(timeline.find_clip(102).unwrap().1.start_secs, 2.0);
    assert_eq!(session.selected_clip, None);
    assert!(session.undo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 0.0);
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
    assert!(session.ripple_delete_selected().is_err()); // no selection
}

#[test]
fn title_add_edit_overlay_and_preview_skips_text() {
    let mut session = session_with_clips();
    session.playhead_secs = 1.0;
    let title_id = session.add_title_at_playhead("你好").unwrap();
    // Titles track created on top.
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.tracks[0].name, TITLE_TRACK_NAME);
    assert_eq!(session.selected_clip, Some(title_id));
    // Overlay lookup + preview still finds the media clip below.
    assert_eq!(session.title_at(2.0).unwrap().id, title_id);
    assert!(session.title_at(5.0).is_none());
    assert_eq!(session.preview_source_at(2.0).unwrap().clip_id, 100);
    // Overlapping second title is rejected.
    session.playhead_secs = 2.0;
    assert!(session.add_title_at_playhead("overlap").is_err());
    // Edit text/style through the command layer.
    session.selected_clip = Some(title_id);
    let style = TextStyle {
        font_size_px: 72.0,
        color: "#FFCC00".into(),
        ..Default::default()
    };
    session
        .update_selected_title("新标题".into(), style)
        .unwrap();
    let title = session.title_at(2.0).unwrap();
    assert_eq!(title.text.as_deref(), Some("新标题"));
    assert_eq!(title.title_style().font_size_px, 72.0);
    assert!(session.undo().unwrap());
    assert_eq!(session.title_at(2.0).unwrap().text.as_deref(), Some("你好"));
}

#[test]
fn drag_move_and_trim_commit_as_single_undo_steps() {
    let mut session = session_with_clips();
    // Track 1: 100 [0,4) src_in 1, 101 [4,8). Track 2: 102 [2,6).
    // Move 101 within track 1 to 10.
    assert!(session.move_clip(101, 0, 10.0).unwrap());
    assert!(session.is_dirty());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 10.0);
    // No-op move: no undo step.
    assert!(!session.move_clip(101, 0, 10.0).unwrap());
    // Cross-track move 101 -> track 2 at 8 (after 102 [2,6)).
    assert!(session.move_clip(101, 1, 8.0).unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.tracks[1].clips.len(), 2);
    // Overlapping drop rejected by core, state unchanged.
    assert!(session.move_clip(101, 1, 3.0).is_err());
    // Trim 100 left edge: [0,4) src 1 -> [0.5,4) src 1.5.
    assert!(session.trim_clip(100, (0.5, 3.5, 1.5)).unwrap());
    // No-op trim.
    assert!(!session.trim_clip(100, (0.5, 3.5, 1.5)).unwrap());

    // Three undos revert trim, cross-track move, move — in order.
    assert!(session.undo().unwrap());
    assert!(session.undo().unwrap());
    assert!(session.undo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 0.0);
    assert_eq!(timeline.find_clip(100).unwrap().1.source_in_secs, 1.0);
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
    assert_eq!(timeline.tracks[0].clips.len(), 2);
    // Redo all three.
    assert!(session.redo().unwrap());
    assert!(session.redo().unwrap());
    assert!(session.redo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 8.0);
    assert_eq!(timeline.tracks[1].clips.len(), 2);
}

#[test]
fn drag_cross_track_legality_enforced_in_session() {
    let mut session = session_with_clips();
    session.playhead_secs = 20.0;
    let title_id = session.add_title_at_playhead("T").unwrap();
    // Titles track is now row 0; media rows shifted down.
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.tracks[0].name, TITLE_TRACK_NAME);
    // Title cannot move to a media track.
    assert!(session.move_clip(title_id, 1, 30.0).is_err());
    // Media cannot move onto the Titles track.
    assert!(session.move_clip(100, 0, 30.0).is_err());
    // Title moves within the Titles track fine.
    assert!(session.move_clip(title_id, 0, 25.0).unwrap());
    assert!(session.undo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(title_id).unwrap().1.start_secs, 20.0);
}

#[test]
fn subtitle_add_import_overlap_skip_export_and_undo() {
    let mut session = session_with_clips();
    session.playhead_secs = 1.0;
    let cue_id = session.add_subtitle_at_playhead("第一句").unwrap();
    // Subtitles track created (no Titles track yet -> on top).
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.tracks[0].name, SUBTITLE_TRACK_NAME);
    assert_eq!(session.selected_clip, Some(cue_id));
    assert_eq!(session.subtitle_at(2.0).unwrap().id, cue_id);
    assert!(session.subtitle_at(3.5).is_none());
    // Preview still finds media below the subtitle track.
    assert_eq!(session.preview_source_at(2.0).unwrap().clip_id, 100);
    // Overlapping add rejected.
    session.playhead_secs = 2.0;
    assert!(session.add_subtitle_at_playhead("overlap").is_err());

    // Import: one overlapping the existing cue [1,3), one
    // overlapping an earlier imported cue, two clean.
    let cues = vec![
        strandcut_core::SubtitleCue {
            start_secs: 2.0,
            end_secs: 4.0,
            text: "overlap existing".into(),
        },
        strandcut_core::SubtitleCue {
            start_secs: 4.0,
            end_secs: 5.0,
            text: "second".into(),
        },
        strandcut_core::SubtitleCue {
            start_secs: 4.5,
            end_secs: 5.5,
            text: "overlap imported".into(),
        },
        strandcut_core::SubtitleCue {
            start_secs: 6.0,
            end_secs: 7.0,
            text: "third\n两行".into(),
        },
    ];
    let (added, skipped) = session.import_subtitle_cues(&cues).unwrap();
    assert_eq!((added, skipped), (2, 2));
    let exported = session.subtitle_cues();
    assert_eq!(exported.len(), 3);
    assert_eq!(exported[0].text, "第一句");
    assert_eq!(exported[2].text, "third\n两行");
    // Import is ONE undo step.
    assert!(session.undo().unwrap());
    assert_eq!(session.subtitle_cues().len(), 1);
    assert!(session.redo().unwrap());
    assert_eq!(session.subtitle_cues().len(), 3);
    // Edit a cue through the title editor path.
    session.selected_clip = Some(cue_id);
    session
        .update_selected_title(
            "改过的字幕".into(),
            strandcut_core::TextStyle::subtitle_default(),
        )
        .unwrap();
    assert_eq!(session.subtitle_cues()[0].text, "改过的字幕");
    // Subtitle clip cannot move to a media track.
    let media_row = session
        .project()
        .active_timeline()
        .unwrap()
        .tracks
        .iter()
        .position(|t| t.name != SUBTITLE_TRACK_NAME && t.name != TITLE_TRACK_NAME)
        .unwrap();
    assert!(session.move_clip(cue_id, media_row, 10.0).is_err());
}

#[test]
fn set_selected_speed_rescales_coalesces_and_rejects_overlap() {
    let mut session = session_with_clips();
    // Clip 100 [0,4) src_in 1, next clip at 4: slowing to
    // 0.5x would grow to 8s and overlap -> explicit error.
    session.selected_clip = Some(100);
    let err = session.set_selected_speed(0.5).unwrap_err();
    assert!(err.contains("overlap"), "{err}");
    // 2x: duration halves, source span preserved (4s).
    assert!(session.set_selected_speed(2.0).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.duration_secs, 2.0);
    assert_eq!(clip.p1.speed, 2.0);
    assert!((clip.source_span_secs() - 4.0).abs() < 1e-9);
    assert!((clip.source_time_at(1.0) - 3.0).abs() < 1e-9);
    // Slider coalescing: immediate second edit amends the
    // same undo step (back to 1x restores 4s).
    assert!(session.set_selected_speed(1.0).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.duration_secs, 4.0);
    assert!(session.undo().unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.duration_secs, 4.0);
    assert_eq!(clip.p1.speed, 1.0);
    // No further undo for the coalesced edit.
    assert!(!session.can_undo() || session.undo().unwrap());
    // Speed on a subtitle clip errors explicitly.
    session.playhead_secs = 1.0;
    let cue_id = session.add_subtitle_at_playhead("cue").unwrap();
    session.selected_clip = Some(cue_id);
    assert!(session.set_selected_speed(2.0).is_err());
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "strandcut-session-{tag}-{}-{}",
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
fn legacy_scrubline_project_opens_and_saves_as_strandcut() {
    let dir = temp_dir("legacy-ext");
    let old_path = dir.join("demo.scrubline.json");
    let mut session = session_with_clips();
    session.save_as(&old_path).unwrap();
    assert!(old_path.exists());
    let mut reopened = Session::open(&old_path).unwrap();
    let saved = reopened.save().unwrap();
    assert_eq!(saved, dir.join("demo.strandcut.json"));
    assert!(saved.exists());
    assert_eq!(reopened.project_path.as_deref(), Some(saved.as_path()));
    assert_eq!(
        ensure_project_extension(&dir.join("x.scrubline.json")),
        dir.join("x.strandcut.json")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn autosave_debounce_recovery_offer_and_manual_save_clears() {
    let dir = temp_dir("autosave");
    let project_path = dir.join("demo.strandcut.json");
    let mut session = session_with_clips();
    session.set_data_dir_override(dir.join("data"));
    session.save_as(&project_path).unwrap();
    assert!(!session.is_dirty());

    // Edit -> dirty; autosave not due immediately, due
    // after the ~1s quiet interval. Snapshot IO runs on
    // the worker: flush before asserting files.
    session.selected_clip = Some(100);
    session.delete_selected().unwrap();
    assert!(session.is_dirty());
    let now = Instant::now();
    assert!(!session.autosave_if_due(now).unwrap());
    assert!(session
        .autosave_if_due(now + std::time::Duration::from_secs(3))
        .unwrap());
    assert!(session.flush_autosave().unwrap().is_ok());
    let recovery = crate::autosave::recovery_path_for(&project_path);
    assert!(recovery.exists(), "legacy mirror written");
    let journal = session.journal_dir().unwrap();
    assert_eq!(crate::autosave::list_snapshots(&journal).len(), 1);
    // Still dirty (project file not saved), no rewrite until edit.
    assert!(session.is_dirty());
    assert!(!session
        .autosave_if_due(now + std::time::Duration::from_secs(60))
        .unwrap());

    // Simulate crash (drop without clean shutdown: the
    // lock file stays, holder gone) + reopen: recovery
    // offered, accept restores the post-delete state.
    std::thread::sleep(std::time::Duration::from_millis(20));
    crate::autosave::write_recovery(session.project(), &recovery).unwrap();
    drop(session);
    let mut reopened = Session::open(&project_path).unwrap();
    reopened.set_data_dir_override(dir.join("data"));
    assert_eq!(reopened.pending_recovery(), Some(recovery.as_path()));
    // While the offer is pending, autosave writes nothing
    // (it must not overwrite the offered snapshot).
    reopened.playhead_secs = 0.0;
    assert!(!reopened
        .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
        .unwrap());
    reopened.accept_recovery().unwrap();
    assert!(reopened.is_dirty());
    assert!(reopened
        .project()
        .active_timeline()
        .unwrap()
        .find_clip(100)
        .is_err());
    // Manual save clears journal + legacy mirror.
    reopened.save().unwrap();
    assert!(!reopened.is_dirty());
    assert!(!recovery.exists());
    assert!(crate::autosave::list_snapshots(&journal).is_empty());

    // Dismiss path: legacy-only recovery (older build, no
    // journal) is still offered; dismiss deletes it.
    std::thread::sleep(std::time::Duration::from_millis(20));
    crate::autosave::write_recovery(reopened.project(), &recovery).unwrap();
    drop(reopened);
    let mut reopened2 = Session::open(&project_path).unwrap();
    reopened2.set_data_dir_override(dir.join("data"));
    assert_eq!(reopened2.pending_recovery(), Some(recovery.as_path()));
    reopened2.dismiss_recovery().unwrap();
    assert!(!recovery.exists());
    assert!(reopened2.pending_recovery().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn untitled_autosave_and_recovery_offer() {
    let dir = temp_dir("untitled");
    let mut session = Session::new_project("untitled");
    session.set_data_dir_override(dir.clone());
    assert!(session.pending_recovery().is_none());
    session.playhead_secs = 0.0;
    session.add_title_at_playhead("draft").unwrap();
    let now = Instant::now();
    assert!(session
        .autosave_if_due(now + std::time::Duration::from_secs(3))
        .unwrap());
    assert!(session.flush_autosave().unwrap().is_ok());
    let recovery = crate::autosave::untitled_recovery_path(&dir);
    assert!(recovery.exists());

    // Crash (drop) + restart offers the untitled draft.
    drop(session);
    let mut restarted = Session::new_project("untitled");
    restarted.set_data_dir_override(dir.clone());
    assert_eq!(restarted.pending_recovery(), Some(recovery.as_path()));
    restarted.accept_recovery().unwrap();
    assert!(restarted.is_dirty());
    assert_eq!(
        restarted.title_at(1.0).unwrap().text.as_deref(),
        Some("draft")
    );
    // Save As clears the untitled journal + legacy slot.
    restarted
        .save_as(&dir.join("saved.strandcut.json"))
        .unwrap();
    assert!(!recovery.exists());
    assert!(!restarted.is_dirty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn journal_live_owner_clean_shutdown_and_pending_preservation() {
    let dir = temp_dir("journal-live");
    let data = dir.join("data");
    // Session A edits + autosaves (claims the slot).
    let mut a = Session::new_project("a");
    a.set_data_dir_override(data.clone());
    a.add_title_at_playhead("draft").unwrap();
    assert!(a
        .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
        .unwrap());
    assert!(a.flush_autosave().unwrap().is_ok());
    let journal = a.journal_dir().unwrap();
    assert!(crate::autosave::lock_is_live(&journal));

    // Session B (same slot, A alive): no recovery offer,
    // and its autosave fails explicitly instead of racing.
    let mut b = Session::new_project("b");
    b.set_data_dir_override(data.clone());
    assert!(
        b.pending_recovery().is_none(),
        "live owner suppresses offer"
    );
    b.add_title_at_playhead("other").unwrap();
    let err = b
        .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
        .unwrap_err();
    assert_eq!(err, crate::autosave::JOURNAL_LOCKED_ERROR);
    // Reported once per edit: immediate retry is quiet.
    assert!(!b
        .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
        .unwrap());
    drop(b);

    // Clean shutdown with dirty work discarded: journal +
    // legacy cleared, lock file removed, nothing offered.
    a.shutdown_clean();
    a.shutdown_clean(); // idempotent
    assert!(crate::autosave::list_snapshots(&journal).is_empty());
    assert!(!journal.join(crate::autosave::JOURNAL_LOCK_NAME).exists());
    let mut c = Session::new_project("c");
    c.set_data_dir_override(data.clone());
    assert!(c.pending_recovery().is_none());

    // Undecided offer survives a clean exit: crash, start,
    // close without deciding, start again -> re-offered.
    c.add_title_at_playhead("keep").unwrap();
    assert!(c
        .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
        .unwrap());
    assert!(c.flush_autosave().unwrap().is_ok());
    drop(c); // crash
    let mut d = Session::new_project("d");
    d.set_data_dir_override(data.clone());
    assert!(d.pending_recovery().is_some());
    d.shutdown_clean(); // clean exit, still undecided
    assert_eq!(
        crate::autosave::journal_meta_state(&journal).as_deref(),
        Some("pending")
    );
    let mut e = Session::new_project("e");
    e.set_data_dir_override(data.clone());
    assert!(e.pending_recovery().is_some(), "offer preserved");
    e.dismiss_recovery().unwrap();
    assert!(crate::autosave::list_snapshots(&journal).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn autosave_config_clamps_prunes_and_failure_retries_are_bounded() {
    let dir = temp_dir("journal-config");
    let data = dir.join("data");
    let mut session = Session::new_project("cfg");
    session.set_data_dir_override(data);
    assert_eq!(session.autosave_config(), (1, 5));
    session.set_autosave_config(0, 0);
    assert_eq!(session.autosave_config(), (1, 1));
    session.set_autosave_config(999_999, 999);
    assert_eq!(session.autosave_config(), (3600, 50));
    session.set_autosave_config(1, 2);

    // Ring honors the configured version count.
    for text in ["one", "two", "three"] {
        session.playhead_secs = session.duration_secs();
        session.add_title_at_playhead(text).unwrap();
        assert!(session
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
            .unwrap());
        assert!(session.flush_autosave().unwrap().is_ok());
    }
    let journal = session.journal_dir().unwrap();
    assert_eq!(crate::autosave::list_snapshots(&journal).len(), 2);
    // Shrinking the ring prunes via the worker.
    session.set_autosave_config(1, 1);
    session.flush_autosave();
    assert_eq!(crate::autosave::list_snapshots(&journal).len(), 1);
    // Poll with nothing queued is quiet.
    assert!(session.poll_autosave_result().is_none());

    // Legacy mirror blocked: snapshot job fails, debounce
    // re-arms for a bounded number of retries, then stops
    // until the next edit. Journal snapshot still lands.
    let legacy = session.recovery_target().unwrap();
    std::fs::remove_file(&legacy).unwrap();
    std::fs::create_dir_all(&legacy).unwrap();
    session.playhead_secs = session.duration_secs();
    session.add_title_at_playhead("retry").unwrap();
    for attempt in 0..4 {
        assert!(
            session
                .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
                .unwrap(),
            "attempt {attempt} queued"
        );
        assert!(session.flush_autosave().unwrap().is_err());
    }
    assert!(
        !session
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
            .unwrap(),
        "retry budget exhausted until next edit"
    );
    assert!(session.is_dirty());
    std::fs::remove_dir_all(&legacy).unwrap();
    session.shutdown_clean();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dialog_path_helpers() {
    assert_eq!(
        ensure_project_extension(Path::new("/p/demo")),
        PathBuf::from("/p/demo.strandcut.json")
    );
    assert_eq!(
        ensure_project_extension(Path::new("/p/demo.strandcut.json")),
        PathBuf::from("/p/demo.strandcut.json")
    );
    assert_eq!(
        ensure_mp4_extension(Path::new("/p/out")),
        PathBuf::from("/p/out.mp4")
    );
    assert_eq!(
        ensure_mp4_extension(Path::new("/p/out.MP4")),
        PathBuf::from("/p/out.MP4")
    );
    assert_eq!(clip_display_name(Path::new("/m/my clip.mp4")), "my clip");
}

#[test]
fn set_canvas_undoable_dirty_and_validated() {
    let mut session = Session::new_project("test");
    assert_eq!(session.canvas(), (1920, 1080, 30.0));
    assert!(!session.is_dirty());
    // Unchanged: no-op, no dirty, no undo step.
    assert!(!session.set_canvas(1920, 1080, 30.0).unwrap());
    assert!(!session.is_dirty());
    assert!(!session.can_undo());
    // Change: applied, dirty, one undo step.
    assert!(session.set_canvas(1080, 1920, 24.0).unwrap());
    assert_eq!(session.canvas(), (1080, 1920, 24.0));
    assert!(session.is_dirty());
    assert!(session.undo().unwrap());
    assert_eq!(session.canvas(), (1920, 1080, 30.0));
    assert!(session.redo().unwrap());
    assert_eq!(session.canvas(), (1080, 1920, 24.0));
    // Odd dims rejected, canvas untouched.
    assert!(session.set_canvas(1079, 1920, 24.0).is_err());
    assert_eq!(session.canvas(), (1080, 1920, 24.0));
}

#[test]
fn export_preferences_persist_in_project_and_mark_dirty() {
    let mut session = Session::new_project("test");
    assert_eq!(session.export_preferences(), ExportPreferences::default());
    let prefs = ExportPreferences {
        resolution: strandcut_core::ExportResolution::P720,
        fps: Some(24.0),
        crf: 26,
        ..Default::default()
    };
    assert!(session.set_export_preferences(prefs.clone()).unwrap());
    assert!(session.is_dirty());
    assert_eq!(session.export_preferences(), prefs);
    // Same value again: no-op.
    assert!(!session.set_export_preferences(prefs).unwrap());
    // Invalid CRF rejected.
    let bad = ExportPreferences {
        crf: 40,
        ..Default::default()
    };
    assert!(session.set_export_preferences(bad).is_err());
}

#[test]
fn match_canvas_without_video_media_errors() {
    let mut session = Session::new_project("test");
    assert!(session.match_canvas_to_first_media().is_err());
    assert_eq!(session.canvas(), (1920, 1080, 30.0));
}

fn ffmpeg_available() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|bin| {
        std::process::Command::new(bin)
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

fn run_ffmpeg(args: &[&str], output: &Path) {
    let status = std::process::Command::new("ffmpeg")
        .arg("-y")
        .args(args)
        .arg(output)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg synth failed for {output:?}");
}

/// 1s sine wav (TTS stand-in).
fn synth_wav(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    run_ffmpeg(
        &["-f", "lavfi", "-i", "sine=frequency=440:duration=1"],
        &path,
    );
    path
}

/// 2s test-pattern mp4 with audio (denoise/matting stand-in).
fn synth_mp4(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    run_ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=2",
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
        ],
        &path,
    );
    path
}

#[test]
fn voiceover_lands_on_bottom_track_reuses_it_and_undoes() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping voiceover test");
        return;
    }
    let dir = temp_dir("voiceover");
    let wav = synth_wav(&dir, "tts-1.wav");
    let mut session = session_with_clips();
    assert_eq!(session.project().timelines[0].tracks.len(), 2);

    let clip_id = session.add_voiceover_clip(&wav, 2.0, "VO line 1").unwrap();
    let timeline = &session.project().timelines[0];
    // New Voiceover track at the bottom (end of the list).
    assert_eq!(timeline.tracks.len(), 3);
    let track = timeline.tracks.last().unwrap();
    assert_eq!(track.name, VOICEOVER_TRACK_NAME);
    assert_eq!(track.clips.len(), 1);
    let clip = &track.clips[0];
    assert_eq!(clip.id, clip_id);
    assert_eq!(clip.kind, ClipKind::Audio);
    assert_eq!(clip.name, "VO line 1");
    assert_eq!(clip.start_secs, 2.0);
    assert!(
        (clip.duration_secs - 1.0).abs() < 0.1,
        "{}",
        clip.duration_secs
    );
    assert!(clip.media_id.is_some());
    assert_eq!(session.selected_clip, Some(clip_id));
    assert!(session.is_dirty());
    // Library entry registered for the generated file.
    assert_eq!(session.project().media.len(), 3);

    // Second voiceover reuses the track; empty name falls
    // back to the file stem.
    let wav2 = synth_wav(&dir, "tts-2.wav");
    session.add_voiceover_clip(&wav2, 4.0, "").unwrap();
    let timeline = &session.project().timelines[0];
    assert_eq!(timeline.tracks.len(), 3);
    let track = timeline.tracks.last().unwrap();
    assert_eq!(track.clips.len(), 2);
    assert!(track.clips.iter().any(|c| c.name == "tts-2"));

    // Undo removes clips one step at a time; the (now empty)
    // Voiceover track stays — track creation is not a
    // command (known limitation, same as Titles).
    assert!(session.undo().unwrap());
    assert!(session.undo().unwrap());
    let track = session.project().timelines[0].tracks.last().unwrap();
    assert_eq!(track.name, VOICEOVER_TRACK_NAME);
    assert!(track.clips.is_empty());
    assert!(session.redo().unwrap());
    assert_eq!(
        session.project().timelines[0]
            .tracks
            .last()
            .unwrap()
            .clips
            .len(),
        1
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn voiceover_overlap_and_bad_position_rejected_without_moving() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping voiceover overlap test");
        return;
    }
    let dir = temp_dir("voiceover-overlap");
    let wav = synth_wav(&dir, "tts.wav");
    let mut session = session_with_clips();
    session.add_voiceover_clip(&wav, 2.0, "VO").unwrap();
    let media_len = session.project().media.len();

    // Overlapping placement: error, existing clip unmoved,
    // no orphan library entry, no extra clip.
    assert!(session.add_voiceover_clip(&wav, 2.5, "VO 2").is_err());
    let track = session.project().timelines[0].tracks.last().unwrap();
    assert_eq!(track.clips.len(), 1);
    assert_eq!(track.clips[0].start_secs, 2.0);
    assert_eq!(session.project().media.len(), media_len);

    // Adjacent (touching) placement is fine.
    session.add_voiceover_clip(&wav, 3.0, "VO 2").unwrap();
    assert_eq!(
        session.project().timelines[0]
            .tracks
            .last()
            .unwrap()
            .clips
            .len(),
        2
    );

    // Negative / NaN positions rejected before probing.
    assert!(session.add_voiceover_clip(&wav, -1.0, "x").is_err());
    assert!(session.add_voiceover_clip(&wav, f64::NAN, "x").is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn separated_stems_land_aligned_mute_and_undo() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping separation test");
        return;
    }
    let dir = temp_dir("separated");
    let vocals = synth_wav(&dir, "a-vocals.wav");
    let acc = synth_wav(&dir, "a-accompaniment.wav");
    let mut session = session_with_clips();
    // Give clip 100 a speed + volume the stems inherit.
    {
        let clip = &mut session.editor.project.timelines[0].tracks[0].clips[0];
        clip.p1.speed = 2.0;
        clip.p1.volume = 0.5;
    }
    let (vocals_id, acc_id) = session
        .add_separated_clips(100, &vocals, &acc, true, "人声", "伴奏")
        .unwrap();
    let timeline = &session.project().timelines[0];
    let names: Vec<&str> = timeline.tracks.iter().map(|t| t.name.as_str()).collect();
    let vocals_at = names.iter().position(|n| *n == VOCALS_TRACK_NAME).unwrap();
    let acc_at = names
        .iter()
        .position(|n| *n == ACCOMPANIMENT_TRACK_NAME)
        .unwrap();
    assert!(vocals_at < acc_at, "vocals above accompaniment: {names:?}");
    let vocals_clip = &timeline.tracks[vocals_at].clips[0];
    assert_eq!(vocals_clip.id, vocals_id);
    assert_eq!(vocals_clip.name, "clip-100 人声");
    assert_eq!(vocals_clip.start_secs, 0.0);
    assert_eq!(vocals_clip.duration_secs, 4.0);
    assert_eq!(vocals_clip.p1.speed, 2.0);
    assert_eq!(vocals_clip.p1.volume, 0.5);
    let acc_clip = &timeline.tracks[acc_at].clips[0];
    assert_eq!(acc_clip.id, acc_id);
    assert_eq!(acc_clip.name, "clip-100 伴奏");
    // Original muted; display order puts stems last.
    assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.0);
    let order = display_track_order(timeline);
    assert_eq!(order[order.len() - 2], vocals_at);
    assert_eq!(order[order.len() - 1], acc_at);
    assert_eq!(session.selected_clip, Some(vocals_id));

    // Re-separating the same range overlaps: explicit
    // error, no new clips.
    let err = session
        .add_separated_clips(100, &vocals, &acc, true, "vocals", "accompaniment")
        .unwrap_err();
    assert!(err.contains("would overlap clip"), "{err}");

    // One undo removes both stems and un-mutes; redo
    // reapplies the whole batch.
    assert!(session.undo().unwrap());
    let timeline = &session.project().timelines[0];
    assert!(timeline.tracks[vocals_at].clips.is_empty());
    assert!(timeline.tracks[acc_at].clips.is_empty());
    assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.5);
    assert!(session.redo().unwrap());
    let timeline = &session.project().timelines[0];
    assert_eq!(timeline.tracks[vocals_at].clips.len(), 1);
    assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.0);

    // Unknown original clip and silent stem file error.
    assert!(session
        .add_separated_clips(999, &vocals, &acc, false, "v", "a")
        .is_err());
    let silent = dir.join("silent.wav");
    std::fs::write(&silent, b"not audio").unwrap();
    assert!(session
        .add_separated_clips(101, &silent, &acc, false, "v", "a")
        .is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn replace_selected_media_undo_restores_original() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping replace-media test");
        return;
    }
    let dir = temp_dir("replace-media");
    let generated = synth_mp4(&dir, "a-denoised.mp4");
    let mut session = session_with_clips();
    // Clip 100 [0,4) on media 900 ("a.mp4"), source_in 1.0.
    session.selected_clip = Some(100);

    // Keep source_in: full-length replacement.
    session.replace_selected_media(&generated, false).unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    let new_media_id = clip.media_id.unwrap();
    assert_ne!(new_media_id, 900);
    assert_eq!(clip.name, "a-denoised");
    assert_eq!(clip.source_in_secs, 1.0);
    assert_eq!((clip.start_secs, clip.duration_secs), (0.0, 4.0));
    assert_eq!(clip.kind, ClipKind::Video);
    assert!(session.is_dirty());
    // Original library entry untouched.
    assert!(session.project().media.iter().any(|m| m.id == 900));
    // Selected-media info resolves the new file absolutely.
    let (info_clip, info_path) = session.selected_media_info().unwrap();
    assert_eq!(info_clip.id, 100);
    assert_eq!(info_path, generated);

    // One undo restores original media, name and source_in.
    assert!(session.undo().unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.media_id, Some(900));
    assert_eq!(clip.name, "clip-100");
    assert_eq!(clip.source_in_secs, 1.0);
    assert!(session.redo().unwrap());
    assert_eq!(
        session.selected_clip().unwrap().1.media_id,
        Some(new_media_id)
    );

    // Reset source_in: generated file trimmed to clip span.
    session.replace_selected_media(&generated, true).unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.source_in_secs, 0.0);
    assert!(session.undo().unwrap());
    assert_eq!(session.selected_clip().unwrap().1.source_in_secs, 1.0);

    // Title/subtitle selection and no selection error out.
    session.playhead_secs = 10.0;
    let title_id = session.add_title_at_playhead("hello").unwrap();
    session.selected_clip = Some(title_id);
    assert_eq!(session.selected_clip_text().as_deref(), Some("hello"));
    assert!(session.selected_media_info().is_none());
    assert!(session.replace_selected_media(&generated, false).is_err());
    session.selected_clip = None;
    assert!(session.selected_clip_text().is_none());
    assert!(session.replace_selected_media(&generated, false).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn generated_media_dir_saved_and_untitled() {
    let dir = temp_dir("generated-dir");

    // Untitled: generated/ under the (overridden) data dir,
    // and the getter does not create it.
    let mut session = Session::new_project("untitled");
    session.set_data_dir_override(dir.clone());
    assert_eq!(session.generated_media_dir(), dir.join("generated"));
    assert!(!dir.join("generated").exists());

    // Saved: <stem>.strandcut-media beside the project file
    // (only the .strandcut.json suffix is stripped).
    session.save_as(&dir.join("demo.strandcut.json")).unwrap();
    assert_eq!(
        session.generated_media_dir(),
        dir.join("demo.strandcut-media")
    );
    assert!(!dir.join("demo.strandcut-media").exists());
    session
        .save_as(&dir.join("my.proj.strandcut.json"))
        .unwrap();
    assert_eq!(
        session.generated_media_dir(),
        dir.join("my.proj.strandcut-media")
    );

    let _ = std::fs::remove_dir_all(&dir);
}
#[test]
fn display_order_media_first_then_named_tracks() {
    let mut session = Session::new_project("test");
    session.add_title_at_playhead("t").unwrap();
    session.add_subtitle_at_playhead("s").unwrap();
    let timeline = session.project().active_timeline().unwrap();
    let names: Vec<&str> = display_track_order(timeline)
        .iter()
        .map(|&i| timeline.tracks[i].name.as_str())
        .collect();
    // Media track pinned top; titles/subtitles below even
    // though model order keeps titles first for compositing.
    assert_eq!(names.first().copied(), Some("Track 1"));
    assert_eq!(names[1], TITLE_TRACK_NAME);
    assert_eq!(names[2], SUBTITLE_TRACK_NAME);
}

#[test]
fn toggle_track_flag_undoable() {
    let mut session = Session::new_project("test");
    let flags = |s: &Session| {
        let t = &s.project().active_timeline().unwrap().tracks[0];
        (t.visible, t.muted)
    };
    assert_eq!(flags(&session), (true, false));
    session.toggle_track_flag(0, true).unwrap();
    assert_eq!(flags(&session), (false, false));
    session.toggle_track_flag(0, false).unwrap();
    assert_eq!(flags(&session), (false, true));
    assert!(session.undo().unwrap());
    assert_eq!(flags(&session), (false, false));
    assert!(session.undo().unwrap());
    assert_eq!(flags(&session), (true, false));
    assert!(session.toggle_track_flag(99, true).is_err());
}
#[test]
fn markers_qw_nudge_and_history_session_ops() {
    let mut session = session_with_clips();
    // Markers: add at playhead + explicit, navigate, edit, delete.
    session.playhead_secs = 2.0;
    let m1 = session
        .add_marker_at_playhead("intro".into(), "#FFCC00".into())
        .unwrap();
    let m2 = session
        .add_marker(6.0, 1.0, "outro".into(), "#33CCFF".into())
        .unwrap();
    assert_eq!(session.markers().len(), 2);
    assert_eq!(session.next_marker_time(), Some(6.0));
    assert_eq!(session.prev_marker_time(), None);
    session.playhead_secs = 6.0;
    assert_eq!(session.prev_marker_time(), Some(2.0));
    assert_eq!(session.next_marker_time(), None);
    let mut edited = session.markers()[0].clone();
    edited.name = "opening".into();
    edited.duration_secs = 0.5;
    session.update_marker(edited).unwrap();
    assert_eq!(session.markers()[0].name, "opening");
    // No-op update creates no history step.
    let steps = session.history().len();
    let same = session.markers()[0].clone();
    session.update_marker(same).unwrap();
    assert_eq!(session.history().len(), steps);
    session.delete_marker(m2).unwrap();
    assert_eq!(session.markers().len(), 1);
    assert!(session.delete_marker(m2).is_err());
    assert!(session.undo().unwrap());
    assert_eq!(session.markers().len(), 2);
    let _ = m1;

    // Q: select clip 100 [0,4) source_in 1, playhead 1.
    session.selected_clip = Some(100);
    session.playhead_secs = 1.0;
    session.ripple_trim_selected_head().unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(
        (clip.start_secs, clip.duration_secs, clip.source_in_secs),
        (0.0, 3.0, 2.0)
    );
    // Clip 101 shifted 4 -> 3; track 2 untouched.
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 3.0);
    assert_eq!(timeline.find_clip(102).unwrap().1.start_secs, 2.0);
    assert!(session.undo().unwrap());
    // W: tail to playhead 3.
    session.playhead_secs = 3.0;
    session.ripple_trim_selected_tail().unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!((clip.start_secs, clip.duration_secs), (0.0, 3.0));
    assert!(session.undo().unwrap());
    // Playhead outside / too-close trims are explicit errors.
    session.playhead_secs = 9.0;
    assert!(session.ripple_trim_selected_head().is_err());
    session.playhead_secs = 3.95;
    assert!(session.ripple_trim_selected_head().is_err());
    session.selected_clip = None;
    assert!(session.ripple_trim_selected_tail().is_err());

    // Nudge: clip 102 [2,6) on track 2, +-1 frame at 30fps.
    session.selected_clip = Some(102);
    assert!(session.nudge_selected(1).unwrap());
    let start = session.selected_clip().unwrap().1.start_secs;
    assert!((start - (2.0 + 1.0 / 30.0)).abs() < 1e-9);
    assert!(session.nudge_selected(-1).unwrap());
    assert!(!session.nudge_selected(0).unwrap());
    // Nudge into the neighbour / before 0 fails explicitly.
    session.selected_clip = Some(100);
    assert!(session.nudge_selected(-1).is_err());
    assert!(session.nudge_selected(30).is_err()); // into clip 101

    // History jump through the session.
    let total = session.history().len();
    assert!(total > 0);
    assert_eq!(session.jump_to_history(0).unwrap(), total);
    assert!(session.markers().is_empty());
    assert_eq!(session.jump_to_history(total).unwrap(), total);
    assert_eq!(session.markers().len(), 2);
    assert!(session.jump_to_history(total + 1).is_err());
}
#[test]
fn source_monitor_marks_patch_and_three_point_edits() {
    let mut session = session_with_clips();
    // No source yet: marks and edits fail explicitly.
    assert!(session.mark_source_in().is_err());
    assert!(session.insert_source_at_playhead().is_err());
    let item = session.select_source_media(900).unwrap();
    assert_eq!(item.name, "a");
    assert!(session.source.source_active);
    assert_eq!(session.source_duration_secs(), Some(10.0));
    assert_eq!(session.source_range().unwrap(), (0.0, 10.0));
    // Mark in at 2, out at 5; re-marking in past out clears out.
    session.set_source_position(2.0);
    session.mark_source_in().unwrap();
    session.set_source_position(5.0);
    session.mark_source_out().unwrap();
    assert_eq!(session.source_range().unwrap(), (2.0, 5.0));
    session.set_source_position(6.0);
    session.mark_source_in().unwrap();
    assert_eq!(session.source.out_secs, None);
    session.clear_source_marks();
    session.set_source_position(2.0);
    session.mark_source_in().unwrap();
    session.set_source_position(5.0);
    session.mark_source_out().unwrap();
    // Playback advances to the out mark and stops.
    session.set_source_position(4.5);
    session.source.playing = true;
    assert!(session.advance_source_playback(0.25));
    assert!(!session.advance_source_playback(1.0));
    assert_eq!(session.source.position_secs, 5.0);
    assert!(!session.source.playing);
    // Patch: default first media track; cycle to Track 2 and back.
    assert_eq!(session.target_track_name(true), "Track 1");
    assert_eq!(session.cycle_target_track(true).unwrap(), "Track 2");
    assert_eq!(session.target_track_name(true), "Track 2");
    assert_eq!(session.cycle_target_track(true).unwrap(), "Track 1");
    // Insert 3s range at playhead 4 on Track 1: 101 shifts to 7.
    session.playhead_secs = 4.0;
    let inserted = session.insert_source_at_playhead().unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.id, inserted);
    assert_eq!(
        (clip.start_secs, clip.duration_secs, clip.source_in_secs),
        (4.0, 3.0, 2.0)
    );
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 7.0);
    assert!(session.undo().unwrap());
    // Overwrite at 4 replaces [4,7) of clip 101.
    session.overwrite_source_at_playhead().unwrap();
    let timeline = session.project().active_timeline().unwrap();
    let (_, tail) = timeline.find_clip(101).unwrap();
    assert_eq!(
        (tail.start_secs, tail.duration_secs, tail.source_in_secs),
        (7.0, 1.0, 3.0)
    );
    assert!(session.undo().unwrap());
    // Append lands at the end of the target track (8).
    session.append_source().unwrap();
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(clip.start_secs, 8.0);
    assert!(session.undo().unwrap());
    // Switching source resets marks/position.
    session.select_source_media(901).unwrap();
    assert_eq!(session.source.in_secs, None);
    assert_eq!(session.source.position_secs, 0.0);
    assert!(session.select_source_media(999).is_err());
}

#[test]
fn lift_extract_program_range_and_selected_clip() {
    let mut session = session_with_clips();
    // Neither program range nor selection: explicit error.
    assert!(session.lift_range().is_err());
    // Selected clip lift leaves a gap; extract closes it.
    session.selected_clip = Some(100);
    session.lift_range().unwrap();
    let timeline = session.project().active_timeline().unwrap();
    assert!(timeline.find_clip(100).is_err());
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
    assert!(session.undo().unwrap());
    session.selected_clip = Some(100);
    session.extract_range().unwrap();
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 0.0);
    assert!(session.undo().unwrap());
    // Program range [2,6) on the video target track.
    session.playhead_secs = 2.0;
    session.mark_program_in();
    session.playhead_secs = 6.0;
    session.mark_program_out();
    assert_eq!(session.program_range(), Some((2.0, 6.0)));
    session.extract_range().unwrap();
    let timeline = session.project().active_timeline().unwrap();
    let (_, left) = timeline.find_clip(100).unwrap();
    assert_eq!((left.start_secs, left.duration_secs), (0.0, 2.0));
    let (_, right) = timeline.find_clip(101).unwrap();
    assert_eq!(
        (right.start_secs, right.duration_secs, right.source_in_secs),
        (2.0, 2.0, 2.0)
    );
    assert!(session.undo().unwrap());
    session.clear_program_marks();
    assert_eq!(session.program_range(), None);
    // Marking in past out clears the out mark.
    session.playhead_secs = 6.0;
    session.mark_program_out();
    session.playhead_secs = 7.0;
    session.mark_program_in();
    assert_eq!(session.source.program_out_secs, None);
}

#[test]
fn trim_tools_and_track_lock_via_session() {
    let mut session = session_with_clips();
    assert!(session.roll_selected(1.0).is_err());
    session.selected_clip = Some(100);
    assert!(session.roll_selected(1.0).unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.find_clip(100).unwrap().1.duration_secs, 5.0);
    assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 5.0);
    assert!(session.undo().unwrap());
    session.selected_clip = Some(101);
    assert!(session.slip_selected(1.0).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.source_in_secs, 1.0);
    assert!(session.undo().unwrap());
    // Slide needs both neighbours: 101 has prev only on track 1
    // (100,101 then nothing) -> explicit error.
    assert!(session.slide_selected(1.0).is_err());
    // Rate-stretch 101 4s -> 2s.
    assert!(session.rate_stretch_selected(2.0).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!((clip.duration_secs, clip.p1.speed), (2.0, 2.0));
    assert!(session.undo().unwrap());
    assert!(!session.roll_selected(0.0).unwrap());
    // Lock track 1 (index 0): edits + slider paths reject.
    assert!(session.toggle_track_lock(0, false).unwrap());
    session.selected_clip = Some(100);
    assert!(session.roll_selected(1.0).unwrap_err().contains("locked"));
    assert!(session
        .set_selected_opacity(0.5)
        .unwrap_err()
        .contains("locked"));
    assert!(session
        .set_selected_speed(2.0)
        .unwrap_err()
        .contains("locked"));
    // Sync-lock toggle is independent.
    assert!(session.toggle_track_lock(0, true).unwrap());
    assert!(!session.toggle_track_lock(0, false).unwrap());
    // Unlocked again: roll works.
    assert!(session.roll_selected(1.0).unwrap());
    assert!(session.toggle_track_lock(99, false).is_err());
}

#[test]
fn color_sections_create_edit_remove_with_undo() {
    let mut session = session_with_clips();
    session.selected_clip = Some(100);
    // First slider touch creates the Grade effect.
    assert!(session.set_color_param(EffectKind::Grade, 0, 0.5).unwrap());
    let effect = session.color_effect(EffectKind::Grade).unwrap();
    assert_eq!(effect.param(0), 0.5);
    assert!(effect.is_active());
    // Out-of-range param index is a no-op, value clamps.
    assert!(!session.set_color_param(EffectKind::Grade, 99, 1.0).unwrap());
    assert!(session.set_color_param(EffectKind::Grade, 0, 99.0).unwrap());
    assert_eq!(
        session.color_effect(EffectKind::Grade).unwrap().param(0),
        2.0
    );
    // Disable, then reset removes the section effect.
    assert!(session.set_color_enabled(EffectKind::Grade, false).unwrap());
    assert!(!session.color_effect(EffectKind::Grade).unwrap().enabled);
    assert!(session.remove_color_effect(EffectKind::Grade).unwrap());
    assert!(session.color_effect(EffectKind::Grade).is_none());
    assert!(!session.remove_color_effect(EffectKind::Grade).unwrap());
    // Disabling a missing section does not create it.
    assert!(!session
        .set_color_enabled(EffectKind::Vignette, false)
        .unwrap());
    assert!(session.color_effect(EffectKind::Vignette).is_none());
    // Rapid same-clip edits coalesce into one undo step
    // (slider-drag coalescing): one undo returns to no effects.
    assert!(session.undo().unwrap());
    assert!(session.color_effect(EffectKind::Grade).is_none());
    assert!(session.redo().unwrap());
    assert!(session.color_effect(EffectKind::Grade).is_none());
}

#[test]
fn curve_channel_and_lut_paths_validate() {
    let mut session = session_with_clips();
    session.selected_clip = Some(100);
    assert!(session.selected_curve().is_identity());
    assert!(session
        .set_curve_channel(1, vec![(1.0, 0.9), (0.0, 0.1), (0.5, 0.7)])
        .unwrap());
    let curve = session.selected_curve();
    assert_eq!(curve.channel(1), &vec![(0.0, 0.1), (0.5, 0.7), (1.0, 0.9)]);
    // Reset stores identity again.
    assert!(session.set_curve_channel(1, Vec::new()).unwrap());
    assert!(session.selected_curve().is_identity());
    // Bad LUT path fails explicitly, adds nothing.
    let missing = Path::new("/nonexistent/nope.cube");
    assert!(session.set_color_lut(missing).is_err());
    assert!(session.add_lut_effect(missing).is_err());
    assert!(session.color_effect(EffectKind::Lut).is_none());
    // Real .cube: set + clear + browser-add.
    let dir = std::env::temp_dir().join("strandcut-session-lut-test");
    std::fs::create_dir_all(&dir).unwrap();
    let cube = dir.join("identity.cube");
    std::fs::write(
        &cube,
        "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
    )
    .unwrap();
    assert!(session.set_color_lut(&cube).unwrap());
    assert!(session
        .color_effect(EffectKind::Lut)
        .unwrap()
        .lut_path
        .is_some());
    assert!(session.clear_color_lut().unwrap());
    assert!(!session.clear_color_lut().unwrap());
    assert!(session.add_lut_effect(&cube).unwrap());
    let (_, clip) = session.selected_clip().unwrap();
    assert_eq!(
        clip.p1
            .effects
            .iter()
            .filter(|e| e.kind == EffectKind::Lut)
            .count(),
        2
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn easing_selector_edits_nearest_keyframe() {
    let mut session = session_with_clips();
    session.selected_clip = Some(100);
    session.playhead_secs = 0.0;
    // No keyframe yet: selector reports none, set is false.
    assert!(session
        .selected_keyframe_easing(KeyframeProperty::Opacity)
        .is_none());
    assert!(!session
        .set_keyframe_easing(KeyframeProperty::Opacity, Easing::Bezier, None)
        .unwrap());
    assert!(session
        .add_keyframe_at_playhead(KeyframeProperty::Opacity)
        .unwrap());
    let (_, easing, _) = session
        .selected_keyframe_easing(KeyframeProperty::Opacity)
        .unwrap();
    assert_eq!(easing, Easing::Linear);
    assert!(session
        .set_keyframe_easing(
            KeyframeProperty::Opacity,
            Easing::Bezier,
            Some([0.1, 0.2, 0.3, 1.4]),
        )
        .unwrap());
    let (_, easing, handles) = session
        .selected_keyframe_easing(KeyframeProperty::Opacity)
        .unwrap();
    assert_eq!(easing, Easing::Bezier);
    assert_eq!(handles, Some([0.1, 0.2, 0.3, 1.4]));
    // Add + easing edit coalesce (same clip, rapid):
    // one undo removes the keyframe entirely.
    assert!(session.undo().unwrap());
    assert!(session
        .selected_keyframe_easing(KeyframeProperty::Opacity)
        .is_none());
}

#[test]
fn track_mix_commands_and_playback_audibility() {
    // dB conversion round-trip + silence floor.
    assert_eq!(db_to_gain(MIXER_DB_MIN), 0.0);
    assert_eq!(gain_to_db(0.0), MIXER_DB_MIN);
    assert!((gain_to_db(1.0)).abs() < 1e-9);
    assert!((db_to_gain(gain_to_db(0.5)) - 0.5).abs() < 1e-9);
    assert!((gain_to_db(db_to_gain(12.0)) - 12.0).abs() < 1e-9);

    let mut session = session_with_clips();
    // Unchanged mix is a no-op; bad index errors.
    assert!(!session.set_track_mix(0, 1.0, 0.0, false).unwrap());
    assert!(session.set_track_mix(99, 1.0, 0.0, false).is_err());
    // Solo track 1 (index 1): track 0 segments go inaudible,
    // gain/pan ride along on the segment snapshot.
    assert!(session.set_track_mix(1, 0.5, -0.5, true).unwrap());
    let segments = session.playback_segments();
    let solo_seg = segments.iter().find(|s| s.track_index == 1).unwrap();
    assert!(!solo_seg.muted);
    assert_eq!((solo_seg.gain, solo_seg.pan), (0.5, -0.5));
    assert!(segments
        .iter()
        .filter(|s| s.track_index == 0)
        .all(|s| s.muted));
    // Drag coalescing: rapid second edit amends one undo step.
    assert!(session.set_track_mix(1, 0.25, -0.5, true).unwrap());
    assert!(session.undo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(
        (timeline.tracks[1].gain, timeline.tracks[1].solo),
        (1.0, false)
    );
    assert!(session.redo().unwrap());
    let timeline = session.project().active_timeline().unwrap();
    assert_eq!(timeline.tracks[1].gain, 0.25);
}

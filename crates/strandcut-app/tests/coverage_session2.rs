//! Coverage tests for `session` fault branches the happy
//! paths in `coverage_app.rs` cannot reach: projects with
//! no / dangling active timeline (hand-edited or corrupt
//! project files load without validation, so every session
//! operation must error explicitly instead of panicking),
//! recovery/autosave/save IO failures, orphan/no-media
//! preview clips, transition ghosts whose other side has
//! no media, id-collision command failures (stale
//! `next_id` in a hand-edited file), and NaN slider values.
//!
//! Every test holds one mutex: the recovery tests point
//! XDG/APPDATA/HOME env vars at temp dirs, and env is
//! process-global.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use strandcut_app::session::{PlaybackSegment, Session};
use strandcut_core::{
    Clip, ClipKind, EffectKind, KeyframeProperty, MediaItem, MediaKind, Project, SubtitleCue,
    TextStyle, Track, Transition, TransitionKind,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 5] = ["XDG_DATA_HOME", "APPDATA", "HOME", "USERPROFILE", "PATH"];

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
    dir: PathBuf,
}

impl EnvGuard {
    fn new(tag: &str) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = ENV_VARS
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        let dir = temp_dir(tag);
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        std::env::set_var("APPDATA", dir.join("appdata"));
        std::env::set_var("HOME", dir.join("home"));
        std::env::set_var("USERPROFILE", dir.join("home"));
        EnvGuard {
            _lock: lock,
            saved,
            dir,
        }
    }

    fn clear_user_dirs(&self) {
        for var in ["XDG_DATA_HOME", "APPDATA", "HOME", "USERPROFILE"] {
            std::env::set_var(var, "");
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-session2-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ffprobe_available() -> bool {
    Command::new("ffprobe")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Minimal 48 kHz mono WAV with `data_len` bytes of silence,
/// written by hand so the fixture needs no ffmpeg encode
/// (ffprobe still reads it like a real TTS output).
fn write_wav(dir: &Path, name: &str, data_len: usize) -> PathBuf {
    let path = dir.join(name);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes()); // byte rate
    bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(data_len as u32).to_le_bytes());
    bytes.resize(bytes.len() + data_len, 0);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn clip(id: u64, kind: ClipKind, media_id: Option<u64>, start: f64, duration: f64) -> Clip {
    let mut clip = Clip::basic(id, kind, start, duration);
    clip.media_id = media_id;
    clip.name = format!("clip-{id}");
    clip
}

fn media(id: u64, path: &str, kind: MediaKind, duration: Option<f64>) -> MediaItem {
    MediaItem {
        id,
        path: path.into(),
        kind,
        duration_secs: duration,
        width: Some(320),
        height: Some(240),
    }
}

/// Save `project` under `dir` and reopen it as a session.
fn open_project(dir: &Path, name: &str, project: &Project) -> (Session, PathBuf) {
    let path = dir.join(format!("{name}.strandcut.json"));
    strandcut_core::save_project_atomic(project, &path).unwrap();
    (Session::open(&path).unwrap(), path)
}

/// Project with one media item and one clip, but the given
/// active-timeline pointer (None / dangling).
fn broken_active_project(active: Option<u64>) -> Project {
    let mut project = Project::new("broken");
    project
        .media
        .push(media(900, "a.mp4", MediaKind::Video, Some(10.0)));
    project.timelines[0].tracks.push(Track::new(910, "Titles"));
    project.timelines[0].tracks[0]
        .clips
        .push(clip(100, ClipKind::Video, Some(900), 0.0, 4.0));
    project.active_timeline_id = active;
    project.next_id = 2000;
    project
}

#[test]
fn session_without_active_timeline_errors_explicitly() {
    let env = EnvGuard::new("no-active");
    let (mut session, _) = open_project(&env.dir, "orphan", &broken_active_project(None));
    session.selected_clip = Some(100);
    session.playhead_secs = 1.0;
    // Queries fall back / return None, never panic.
    assert_eq!(session.clip_at(0, 1.0), None);
    assert!(session.selected_clip().is_none());
    assert!(session.selected_media_info().is_none());
    assert!(session.preview_source_at(1.0).is_none());
    assert!(session.title_at(1.0).is_none());
    assert!(session.subtitle_at(1.0).is_none());
    // Every edit reports the missing timeline.
    let no_timeline = "project has no active timeline";
    assert_eq!(session.append_media_clip(900).unwrap_err(), no_timeline);
    assert_eq!(session.set_selected_opacity(0.5).unwrap_err(), no_timeline);
    assert_eq!(session.split_at_playhead().unwrap_err(), no_timeline);
    assert_eq!(session.delete_selected().unwrap_err(), no_timeline);
    assert_eq!(session.ripple_delete_selected().unwrap_err(), no_timeline);
    assert_eq!(session.add_title_at_playhead("t").unwrap_err(), no_timeline);
    assert_eq!(
        session
            .update_selected_title("t".into(), TextStyle::default())
            .unwrap_err(),
        no_timeline
    );
    assert_eq!(
        session.add_subtitle_at_playhead("c").unwrap_err(),
        no_timeline
    );
    assert_eq!(
        session
            .import_subtitle_cues(&[SubtitleCue {
                start_secs: 0.0,
                end_secs: 1.0,
                text: "cue".into(),
            }])
            .unwrap_err(),
        no_timeline
    );
    assert_eq!(session.set_selected_speed(2.0).unwrap_err(), no_timeline);
    assert_eq!(session.move_clip(100, 0, 1.0).unwrap_err(), no_timeline);
    assert_eq!(
        session.trim_clip(100, (0.0, 2.0, 0.0)).unwrap_err(),
        no_timeline
    );
    assert_eq!(
        session
            .replace_selected_media(Path::new("/nonexistent.wav"), true)
            .unwrap_err(),
        no_timeline
    );
    // Selection-dependent P1 ops see no selection (the clip
    // is unreachable without an active timeline).
    assert_eq!(
        session.add_effect(EffectKind::Blur).unwrap_err(),
        "no clip selected"
    );
    assert!(!session.is_dirty());
    // Voiceover probes the file first, then hits the same
    // missing-timeline error and registers nothing.
    if ffprobe_available() {
        let wav = write_wav(&env.dir, "voice.wav", 96_000);
        assert_eq!(
            session.add_voiceover_clip(&wav, 0.0, "").unwrap_err(),
            no_timeline
        );
        assert_eq!(session.library_items().len(), 1, "no orphan media entry");
    }
}

#[test]
fn session_dangling_active_timeline_errors_explicitly() {
    let env = EnvGuard::new("dangling");
    let (mut session, _) = open_project(&env.dir, "dangling", &broken_active_project(Some(9999)));
    session.selected_clip = Some(100);
    session.playhead_secs = 1.0;
    // timeline_id() itself succeeds (the id is present);
    // resolving it is what fails, everywhere.
    assert_eq!(session.timeline_id().unwrap(), 9999);
    assert_eq!(session.clip_at(0, 1.0), None);
    assert!(session.selected_clip().is_none());
    assert!(session.preview_source_at(1.0).is_none());
    assert!(session.title_at(1.0).is_none());
    assert!(session.subtitle_at(1.0).is_none());
    for err in [
        session.append_media_clip(900).unwrap_err(),
        session.split_at_playhead().unwrap_err(),
        session.add_title_at_playhead("t").unwrap_err(),
        session.add_subtitle_at_playhead("c").unwrap_err(),
        session.move_clip(100, 0, 1.0).unwrap_err(),
        session.trim_clip(100, (0.0, 2.0, 0.0)).unwrap_err(),
        session.ripple_delete_selected().unwrap_err(),
    ] {
        assert!(err.contains("9999"), "timeline id in error: {err}");
    }
    assert!(session
        .import_subtitle_cues(&[SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "cue".into(),
        }])
        .unwrap_err()
        .contains("9999"));
    assert!(session.set_canvas(640, 480, 30.0).is_err());
    if ffprobe_available() {
        let wav = write_wav(&env.dir, "voice.wav", 96_000);
        assert!(session
            .add_voiceover_clip(&wav, 0.0, "")
            .unwrap_err()
            .contains("9999"));
        assert_eq!(session.library_items().len(), 1, "no orphan media entry");
    }
    assert!(!session.is_dirty());
}

#[test]
fn session_recovery_io_failures_keep_the_offer() {
    let env = EnvGuard::new("recovery-io");
    // A leftover untitled recovery in the per-user data dir
    // is offered by a fresh untitled session at startup.
    let data_dir = env.dir.join("data").join("strandcut");
    let untitled = strandcut_app::autosave::untitled_recovery_path(&data_dir);
    strandcut_app::autosave::write_recovery(&Project::new("crashed"), &untitled).unwrap();
    // On macOS/Windows the data dir differs; only assert the
    // startup offer where the env layout matches Linux XDG.
    if cfg!(target_os = "linux") {
        let mut fresh = Session::new_project("fresh");
        assert_eq!(fresh.pending_recovery(), Some(untitled.as_path()));
        fresh.accept_recovery().unwrap();
        assert_eq!(fresh.project().name, "crashed");
        assert!(fresh.pending_recovery().is_none());
    }
    let _ = std::fs::remove_file(&untitled);

    // Corrupt recovery: accept errors, the offer stays
    // pending (so it can still be dismissed), and the
    // in-memory project is untouched.
    let (mut session, path) = open_project(&env.dir, "demo", &Project::new("demo"));
    let recovery = strandcut_app::autosave::recovery_path_for(&path);
    std::thread::sleep(Duration::from_millis(5));
    std::fs::write(&recovery, b"not json {").unwrap();
    let mut reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.pending_recovery(), Some(recovery.as_path()));
    assert!(reopened.accept_recovery().is_err());
    assert_eq!(
        reopened.pending_recovery(),
        Some(recovery.as_path()),
        "failed accept must not consume the offer"
    );
    assert_eq!(reopened.project().name, "demo");
    // Dismiss deletes the corrupt file and clears the offer.
    reopened.dismiss_recovery().unwrap();
    assert!(!recovery.exists());
    assert!(reopened.pending_recovery().is_none());

    // Dismiss whose delete fails (recovery path is a
    // directory) errors and likewise keeps the offer.
    std::thread::sleep(Duration::from_millis(5));
    std::fs::create_dir_all(&recovery).unwrap();
    let mut reopened = Session::open(&path).unwrap();
    assert!(reopened.pending_recovery().is_some());
    assert!(reopened.dismiss_recovery().is_err());
    assert!(reopened.pending_recovery().is_some());
    std::fs::remove_dir_all(&recovery).unwrap();
    reopened.dismiss_recovery().unwrap();
    assert!(reopened.pending_recovery().is_none());

    // set_data_dir_override on a saved session does not
    // invent an untitled-recovery offer; on an untitled
    // session with no recovery file it stays quiet too.
    session.set_data_dir_override(env.dir.join("override"));
    assert!(session.pending_recovery().is_none());
    let mut untitled_session = Session::new_project("plain");
    untitled_session.set_data_dir_override(env.dir.join("empty-override"));
    assert!(untitled_session.pending_recovery().is_none());
}

#[test]
fn session_autosave_and_save_io_failures_keep_state() {
    let env = EnvGuard::new("save-io");
    let (mut session, path) = open_project(&env.dir, "demo", &Project::new("demo"));
    session.add_title_at_playhead("draft").unwrap();
    assert!(session.is_dirty());
    // Legacy mirror blocked by a directory: the worker
    // snapshot job errors (journal snapshot still lands),
    // stays dirty, and the debounce re-arms for a retry.
    let recovery = strandcut_app::autosave::recovery_path_for(&path);
    std::fs::create_dir_all(&recovery).unwrap();
    let due = Instant::now() + Duration::from_secs(10);
    assert!(session.autosave_if_due(due).unwrap());
    assert!(session.flush_autosave().unwrap().is_err());
    assert!(session.is_dirty());
    assert!(session.autosave_if_due(due).unwrap(), "failure retries");
    assert!(session.flush_autosave().unwrap().is_err());
    std::fs::remove_dir_all(&recovery).unwrap();
    assert!(session.autosave_if_due(due).unwrap());
    assert!(session.flush_autosave().unwrap().is_ok());
    assert!(recovery.exists());

    // Manual save whose target became a directory errors
    // and keeps the dirty flag + project path.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(&path).unwrap();
    assert!(session.save().is_err());
    assert!(session.is_dirty());
    assert_eq!(session.project_path.as_deref(), Some(path.as_path()));
    std::fs::remove_dir_all(&path).unwrap();
    assert_eq!(session.save().unwrap(), path);
    assert!(!session.is_dirty());
    assert!(!recovery.exists(), "manual save clears recovery");

    // Save-as from a homeless untitled session (no user
    // data dir, so no old recovery slot to clear) works.
    env.clear_user_dirs();
    let mut homeless = Session::new_project("homeless");
    assert!(homeless.recovery_target().is_none());
    let target = env.dir.join("homeless.strandcut.json");
    homeless.save_as(&target).unwrap();
    assert_eq!(homeless.project_path.as_deref(), Some(target.as_path()));
}

#[test]
fn session_generated_media_dir_fallbacks() {
    let env = EnvGuard::new("gen-dir");
    let mut session = Session::new_project("gen");
    // File name is exactly the suffix: the stem is empty,
    // so the display-name fallback names the folder.
    session.project_path = Some(PathBuf::from(".strandcut.json"));
    assert_eq!(
        session.generated_media_dir(),
        PathBuf::from(".strandcut.strandcut-media")
    );
    // Root path: no file name and no parent.
    session.project_path = Some(PathBuf::from("/"));
    assert_eq!(
        session.generated_media_dir(),
        PathBuf::from("./clip.strandcut-media")
    );
    // Ordinary saved project beside its file.
    session.project_path = Some(env.dir.join("demo.strandcut.json"));
    assert_eq!(
        session.generated_media_dir(),
        env.dir.join("demo.strandcut-media")
    );
}

#[test]
fn session_match_canvas_missing_size_and_fps_fallback() {
    if !ffprobe_available() {
        eprintln!("ffprobe not available; skipping match-canvas test");
        return;
    }
    let env = EnvGuard::new("match-canvas");
    // The library claims a video, but the file on disk is
    // audio-only: probing yields no size/fps, so the stored
    // library dimensions (or their absence) decide.
    write_wav(&env.dir, "voice.wav", 96_000);
    let build = |width: Option<u32>, height: Option<u32>| {
        let mut project = Project::new("match");
        project.timelines[0].fps = 24.0;
        project.media.push(MediaItem {
            id: 900,
            path: "voice.wav".into(),
            kind: MediaKind::Video,
            duration_secs: Some(1.0),
            width,
            height,
        });
        project.next_id = 2000;
        open_project(&env.dir, "match", &project).0
    };
    let mut session = build(None, None);
    assert_eq!(
        session.match_canvas_to_first_media().unwrap_err(),
        "voice.wav has no video size"
    );
    let mut session = build(Some(321), None);
    assert_eq!(
        session.match_canvas_to_first_media().unwrap_err(),
        "voice.wav has no video size"
    );
    // Stored odd size floors to even; missing fps falls
    // back to the current canvas fps.
    let mut session = build(Some(321), Some(241));
    assert_eq!(
        session.match_canvas_to_first_media().unwrap(),
        (320, 240, 24.0)
    );
    assert_eq!(session.canvas(), (320, 240, 24.0));
}

/// Rich timeline: valid / orphan / no-media / image /
/// zero-duration-media clips for preview queries.
fn preview_project() -> Project {
    let mut project = Project::new("preview");
    project
        .media
        .push(media(900, "a.mp4", MediaKind::Video, Some(10.0)));
    project
        .media
        .push(media(901, "b.mp4", MediaKind::Video, Some(10.0)));
    let mut image = media(902, "c.png", MediaKind::Image, None);
    image.width = Some(64);
    image.height = Some(48);
    project.media.push(image);
    project
        .media
        .push(media(905, "zero.mp4", MediaKind::Video, Some(0.0)));
    let mut main = Track::new(912, "Track 1");
    main.clips
        .push(clip(100, ClipKind::Video, Some(900), 0.0, 4.0));
    let mut second = clip(105, ClipKind::Video, Some(901), 4.0, 4.0);
    second.p1.transition_in = Some(Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    });
    main.clips.push(second);
    main.clips
        .push(clip(106, ClipKind::Image, Some(902), 8.0, 5.0));
    main.clips
        .push(clip(108, ClipKind::Video, Some(9999), 13.0, 1.0));
    main.clips.push(clip(109, ClipKind::Video, None, 14.0, 1.0));
    main.clips
        .push(clip(112, ClipKind::Video, Some(905), 15.0, 2.0));
    project.timelines[0].tracks = vec![main];
    project.next_id = 2000;
    project
}

#[test]
fn session_preview_orphan_no_media_and_transition_weights() {
    let env = EnvGuard::new("preview-orphan");
    let (mut session, _) = open_project(&env.dir, "preview", &preview_project());
    // Orphan (media entry gone) and no-media clips preview
    // as nothing, on both the single- and multi-track path.
    assert!(session.preview_source_at(13.5).is_none());
    assert!(session.preview_source_at(14.5).is_none());
    assert!(session.preview_sources_at(13.5).is_empty());
    assert!(session.preview_sources_at(14.5).is_empty());
    // Image clip: source pinned to 0, no duration clamp.
    let image = &session.preview_sources_at(9.0)[0];
    assert_eq!(image.clip_id, 106);
    assert_eq!(image.source_time_secs, 0.0);
    // Zero-duration media: no clamp to a negative freeze.
    let zero = &session.preview_sources_at(16.0)[0];
    assert_eq!(zero.clip_id, 112);
    assert_eq!(zero.source_time_secs, 1.0);
    // Selected orphan / no-media: no media info, no source
    // duration limit.
    session.selected_clip = Some(108);
    assert!(session.selected_media_info().is_none());
    let orphan = session.selected_clip().unwrap().1;
    assert_eq!(session.clip_source_duration(&orphan), None);
    session.selected_clip = Some(109);
    assert!(session.selected_media_info().is_none());
    let no_media = session.selected_clip().unwrap().1;
    assert_eq!(session.clip_source_duration(&no_media), None);

    // Transition weights outside both windows are 1.0.
    let mut segment = PlaybackSegment::from_clip(
        clip(1, ClipKind::Video, Some(900), 4.0, 4.0),
        PathBuf::from("a.mp4"),
        0,
        false,
    );
    segment.transition_in = Some(Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    });
    segment.transition_out = Some(Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    });
    assert_eq!(segment.transition_weight_at(3.0), 1.0, "before in-window");
    assert_eq!(segment.transition_weight_at(6.0), 1.0, "between windows");
    assert_eq!(segment.transition_audio_weight_at(6.0), 1.0);
    assert_eq!(segment.transition_weight_at(9.5), 1.0, "after out-window");
    assert!((segment.transition_audio_weight_at(8.5) - 0.5).abs() < 1e-9);
}

#[test]
fn session_preview_ghost_with_missing_media_on_either_side() {
    let env = EnvGuard::new("preview-ghost");
    // Incoming clip is an orphan: only the outgoing ghost
    // renders inside the transition window.
    let mut project = preview_project();
    project.timelines[0].tracks[0].clips[1].media_id = Some(9999);
    let (session, _) = open_project(&env.dir, "ghost-in", &project);
    let sources = session.preview_sources_at(4.5);
    assert_eq!(sources.len(), 1, "{sources:?}");
    assert_eq!(sources[0].clip_id, 100, "ghost still renders");
    // Outgoing clip has no media: only the incoming clip
    // renders, with its transition weight.
    let mut project = preview_project();
    project.timelines[0].tracks[0].clips[0].media_id = None;
    let (session, _) = open_project(&env.dir, "ghost-out", &project);
    let sources = session.preview_sources_at(4.5);
    assert_eq!(sources.len(), 1, "{sources:?}");
    assert_eq!(sources[0].clip_id, 105);
    assert!((sources[0].transition_weight - 0.5).abs() < 1e-9);
}

#[test]
fn session_keyframe_delete_nearest_of_many_and_property_paths() {
    let env = EnvGuard::new("keyframes");
    let (mut session, _) = open_project(&env.dir, "keys", &preview_project());
    session.selected_clip = Some(100); // [0,4)
                                       // Static opacity through the property slider (no
                                       // keyframes yet) edits the clip opacity directly.
    assert!(session
        .set_selected_property(KeyframeProperty::Opacity, 0.5)
        .unwrap());
    assert_eq!(session.selected_clip().unwrap().1.opacity, 0.5);
    // Two scale keyframes, then delete the one nearest the
    // playhead; the far one survives.
    session.playhead_secs = 1.0;
    assert!(session
        .add_keyframe_at_playhead(KeyframeProperty::Scale)
        .unwrap());
    session.playhead_secs = 3.0;
    assert!(session
        .add_keyframe_at_playhead(KeyframeProperty::Scale)
        .unwrap());
    session.playhead_secs = 2.95;
    assert!(session
        .delete_keyframe_near_playhead(KeyframeProperty::Scale)
        .unwrap());
    let (_, selected) = session.selected_clip().unwrap();
    let fractions: Vec<f64> = selected
        .p1
        .keyframes
        .track(KeyframeProperty::Scale)
        .iter()
        .map(|k| k.fraction)
        .collect();
    assert_eq!(fractions, vec![0.25]);
    // Nothing within 2% of the playhead now: no-op.
    assert!(!session
        .delete_keyframe_near_playhead(KeyframeProperty::Scale)
        .unwrap());
    // Zero-duration clip: the playhead fraction is 0, and
    // the keyframe edit either lands at fraction 0 or
    // errors explicitly — never panics or divides by zero.
    let mut project = preview_project();
    project.timelines[0].tracks[0]
        .clips
        .push(clip(120, ClipKind::Video, Some(900), 20.0, 0.0));
    let (mut session, _) = open_project(&env.dir, "zero-clip", &project);
    session.selected_clip = Some(120);
    session.playhead_secs = 20.0;
    match session.add_keyframe_at_playhead(KeyframeProperty::Scale) {
        Ok(_) => {
            let (_, selected) = session.selected_clip().unwrap();
            assert_eq!(
                selected.p1.keyframes.track(KeyframeProperty::Scale)[0].fraction,
                0.0
            );
        }
        Err(err) => assert!(!err.is_empty()),
    }
}

#[test]
fn session_transition_with_multiple_previous_clips() {
    let env = EnvGuard::new("transition-prev");
    let (mut session, _) = open_project(&env.dir, "trans", &preview_project());
    // Clip 106 [8,13) has two earlier clips on the track;
    // the adjacent one (105, ending at 8) is the seam.
    session.selected_clip = Some(106);
    assert!(session
        .set_selected_transition(Some(Transition {
            kind: TransitionKind::Crossfade,
            duration_secs: 1.0,
        }))
        .unwrap());
    assert!(session
        .selected_clip()
        .unwrap()
        .1
        .p1
        .transition_in
        .is_some());
    // Longer than the previous clip: explicit error, the
    // existing transition is kept.
    let err = session
        .set_selected_transition(Some(Transition {
            kind: TransitionKind::Crossfade,
            duration_secs: 99.0,
        }))
        .unwrap_err();
    assert!(err.contains("longer than the previous clip"), "{err}");
    assert_eq!(
        session
            .selected_clip()
            .unwrap()
            .1
            .p1
            .transition_in
            .unwrap()
            .duration_secs,
        1.0
    );
}

#[test]
fn session_command_failures_from_stale_next_id_and_nan() {
    let env = EnvGuard::new("cmd-fail");
    // Stale next_id (hand-edited file): allocating a clip
    // id that already exists makes the command layer
    // reject the edit; the project stays unchanged.
    let mut project = preview_project();
    project.next_id = 100; // clip 100 already exists
    let (mut session, _) = open_project(&env.dir, "stale-append", &project);
    let before = session.project().timelines[0].tracks[0].clips.len();
    assert!(session.append_media_clip(900).is_err());
    assert_eq!(session.project().timelines[0].tracks[0].clips.len(), before);

    // Split whose right half would overlap a clip that
    // already (invalidly, hand-edited file) overlaps the
    // original: the command layer rejects it unchanged.
    let mut project = preview_project();
    project.timelines[0].tracks[0]
        .clips
        .push(clip(130, ClipKind::Video, Some(900), 6.0, 4.0));
    let (mut session, _) = open_project(&env.dir, "overlap-split", &project);
    session.selected_clip = Some(105);
    session.playhead_secs = 5.0;
    assert!(session.split_at_playhead().is_err());
    assert_eq!(session.selected_clip, Some(105), "selection kept");
    let (_, selected) = session.selected_clip().unwrap();
    assert_eq!(selected.duration_secs, 4.0, "clip unsplit");

    // NaN slider values error explicitly via command
    // validation and change nothing.
    let (mut session, _) = open_project(&env.dir, "nan", &preview_project());
    session.selected_clip = Some(100);
    let err = session.set_selected_opacity(f64::NAN).unwrap_err();
    assert!(err.contains("opacity"), "{err}");
    assert_eq!(session.selected_clip().unwrap().1.opacity, 1.0);
    assert!(session.set_selected_speed(f64::NAN).is_err());
    assert_eq!(session.selected_clip().unwrap().1.duration_secs, 4.0);
    assert!(!session.is_dirty());

    // Invalid title style is rejected by the command layer.
    let mut project = Project::new("title-style");
    let mut titles = Track::new(910, "Titles");
    let mut title = clip(101, ClipKind::Text, None, 0.0, 3.0);
    title.text = Some("hello".into());
    title.text_style = Some(TextStyle::default());
    titles.clips.push(title);
    project.timelines[0].tracks = vec![titles];
    project.next_id = 2000;
    let (mut session, _) = open_project(&env.dir, "title-style", &project);
    session.selected_clip = Some(101);
    let bad_style = TextStyle {
        font_size_px: 1.0,
        ..Default::default()
    };
    let err = session
        .update_selected_title("new".into(), bad_style)
        .unwrap_err();
    assert!(err.contains("font size"), "{err}");
    assert_eq!(session.selected_clip_text().as_deref(), Some("hello"));

    // A cue with end <= start fails the import batch and
    // adds nothing (not even the valid cue before it).
    let (mut session, _) = open_project(&env.dir, "bad-cues", &preview_project());
    let cues = [
        SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "fine".into(),
        },
        SubtitleCue {
            start_secs: 5.0,
            end_secs: 5.0,
            text: "zero length".into(),
        },
    ];
    assert!(session.import_subtitle_cues(&cues).is_err());
    assert!(session.subtitle_cues().is_empty(), "batch rolled back");
}

#[test]
fn session_voiceover_and_replace_faults() {
    if !ffprobe_available() {
        eprintln!("ffprobe not available; skipping voiceover faults");
        return;
    }
    let env = EnvGuard::new("voiceover-faults");
    let (mut session, _) = open_project(&env.dir, "vo", &preview_project());
    // Audio stream present but zero duration: explicit
    // error, nothing registered or placed.
    let empty = write_wav(&env.dir, "empty.wav", 0);
    let err = session.add_voiceover_clip(&empty, 0.0, "").unwrap_err();
    assert!(err.contains("could not determine duration"), "{err}");
    assert_eq!(session.library_items().len(), 4);
    // Replace with a missing file: probe error, clip kept.
    session.selected_clip = Some(100);
    assert!(session
        .replace_selected_media(&env.dir.join("missing.wav"), true)
        .is_err());
    assert_eq!(session.selected_clip().unwrap().1.media_id, Some(900));

    // Voiceover whose allocated clip id collides with the
    // existing voiceover clip (stale next_id): the AddClip
    // command rejects it and no clip is placed.
    let mut project = preview_project();
    let mut voice = Track::new(920, "Voiceover");
    voice
        .clips
        .push(clip(500, ClipKind::Audio, Some(900), 30.0, 1.0));
    project.timelines[0].tracks.push(voice);
    // add_media_item allocates 499, the clip would get 500.
    project.next_id = 499;
    let (mut session, _) = open_project(&env.dir, "vo-stale", &project);
    let wav = write_wav(&env.dir, "voice.wav", 96_000);
    assert!(session.add_voiceover_clip(&wav, 40.0, "").is_err());
    let timeline = session.project().active_timeline().unwrap();
    let voice_track = timeline
        .tracks
        .iter()
        .find(|t| t.name == "Voiceover")
        .unwrap();
    assert_eq!(voice_track.clips.len(), 1, "no clip placed on failure");
}

//! Coverage tests for the app library beyond the unit
//! tests and `headless_flow.rs`: session query/playback
//! surfaces, P1 editing error paths, canvas/export
//! settings, subtitle import/export, autosave/recovery
//! state machine, i18n error mapping and language
//! resolution branches, preview frame cache, and the
//! small pure helpers (settings/geometry/playback).
//!
//! Note: the AI panel and proxy toggle live in `main.rs`
//! (excluded from coverage); their library-side seams are
//! `session` (voiceover/replace/generated dir) and
//! `i18n::proxy_badge`, covered here.
//!
//! Every test holds one mutex: several tests point
//! XDG/APPDATA/HOME/locale env vars at temp dirs, and env
//! is process-global.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use strandcut_app::i18n::{self, Key, Lang, LangPref};
use strandcut_app::preview::{FrameCache, FrameKey, ScrubDebouncer};
use strandcut_app::session::{
    clip_display_name, effective_transition_in, ensure_mp4_extension, ensure_project_extension,
    export_project_mp4, export_project_mp4_progress, resolve_media_path, stored_media_path,
    PlaybackSegment, Session,
};
use strandcut_core::{
    Clip, ClipKind, EffectKind, ExportCodec, ExportEncoder, ExportPreferences, ExportResolution,
    KeyframeProperty, MediaItem, MediaKind, Project, SubtitleCue, SubtitleExportMode, TextStyle,
    Track, TransitionKind,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const ENV_VARS: [&str; 10] = [
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "APPDATA",
    "HOME",
    "USERPROFILE",
    "LC_ALL",
    "LC_MESSAGES",
    "LANG",
    "LANGUAGE",
    "PATH",
];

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
        // Per-user dirs land in the temp tree on every OS:
        // Linux XDG, Windows APPDATA, macOS HOME.
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        std::env::set_var("APPDATA", dir.join("appdata"));
        std::env::set_var("HOME", dir.join("home"));
        std::env::set_var("USERPROFILE", dir.join("home"));
        for var in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
            std::env::remove_var(var);
        }
        EnvGuard {
            _lock: lock,
            saved,
            dir,
        }
    }

    fn clear_user_dirs(&self) {
        for var in [
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "APPDATA",
            "HOME",
            "USERPROFILE",
        ] {
            std::env::set_var(var, "");
        }
    }

    fn restore_user_dirs(&self) {
        std::env::set_var("XDG_DATA_HOME", self.dir.join("data"));
        std::env::set_var("XDG_CONFIG_HOME", self.dir.join("config"));
        std::env::set_var("APPDATA", self.dir.join("appdata"));
        std::env::set_var("HOME", self.dir.join("home"));
        std::env::set_var("USERPROFILE", self.dir.join("home"));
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
        "strandcut-app-cov-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn ffmpeg_available() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ffmpeg(ffmpeg_args: &[&str], output: &Path) {
    let result = Command::new("ffmpeg")
        .args(ffmpeg_args)
        .arg(output)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "ffmpeg {ffmpeg_args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn make_video(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-shortest",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
        ],
        &path,
    );
    path
}

fn make_wav(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-ar",
            "48000",
            "-ac",
            "1",
        ],
        &path,
    );
    path
}

fn clip(id: u64, kind: ClipKind, media_id: Option<u64>, start: f64, duration: f64) -> Clip {
    let mut clip = Clip::basic(id, kind, start, duration);
    clip.media_id = media_id;
    clip.name = format!("clip-{id}");
    clip
}

fn text_clip(id: u64, kind: ClipKind, start: f64, duration: f64, text: &str) -> Clip {
    let mut clip = clip(id, kind, None, start, duration);
    clip.text = Some(text.to_string());
    clip.text_style = Some(if kind == ClipKind::Subtitle {
        TextStyle::subtitle_default()
    } else {
        TextStyle::default()
    });
    clip
}

/// Rich crafted project (see module docs): Titles /
/// Subtitles / Track 1 / hidden muted Track 2, a
/// transition seam at 4s, image/audio/orphan/no-media
/// clips. Saved and reopened through `Session::open`.
fn crafted_session(dir: &Path) -> (Session, PathBuf) {
    let mut project = Project::new("crafted");
    project.timelines[0].width = 320;
    project.timelines[0].height = 240;
    project.timelines[0].fps = 30.0;
    for (id, path, kind, duration, width, height) in [
        (
            900,
            "a.mp4",
            MediaKind::Video,
            Some(10.0),
            Some(320),
            Some(240),
        ),
        (
            901,
            "b.mp4",
            MediaKind::Video,
            Some(10.0),
            Some(320),
            Some(240),
        ),
        (902, "c.png", MediaKind::Image, None, Some(64), Some(48)),
        (903, "d.wav", MediaKind::Audio, Some(5.0), None, None),
    ] {
        project.media.push(MediaItem {
            id,
            path: path.into(),
            kind,
            duration_secs: duration,
            width,
            height,
        });
    }
    let mut titles = Track::new(910, "Titles");
    titles
        .clips
        .push(text_clip(101, ClipKind::Text, 0.0, 3.0, "Hello title"));
    let mut subtitles = Track::new(911, "Subtitles");
    subtitles
        .clips
        .push(text_clip(102, ClipKind::Subtitle, 0.0, 2.0, "cue one"));
    subtitles
        .clips
        .push(text_clip(103, ClipKind::Subtitle, 4.0, 2.0, "cue two"));
    subtitles
        .clips
        .push(text_clip(104, ClipKind::Subtitle, 8.0, 1.0, "   "));
    let mut main = Track::new(912, "Track 1");
    let mut first = clip(100, ClipKind::Video, Some(900), 0.0, 4.0);
    first.source_in_secs = 1.0;
    main.clips.push(first);
    let mut second = clip(105, ClipKind::Video, Some(901), 4.0, 4.0);
    second.p1.transition_in = Some(strandcut_core::Transition {
        kind: TransitionKind::Crossfade,
        duration_secs: 1.0,
    });
    main.clips.push(second);
    main.clips
        .push(clip(106, ClipKind::Image, Some(902), 8.0, 5.0));
    main.clips
        .push(clip(107, ClipKind::Audio, Some(903), 13.0, 2.0));
    main.clips
        .push(clip(108, ClipKind::Video, Some(9999), 15.0, 1.0));
    main.clips.push(clip(109, ClipKind::Video, None, 16.0, 1.0));
    let mut hidden = Track::new(913, "Track 2");
    hidden.visible = false;
    hidden.muted = true;
    hidden
        .clips
        .push(clip(110, ClipKind::Video, Some(900), 0.0, 4.0));
    project.timelines[0].tracks = vec![titles, subtitles, main, hidden];
    project.next_id = 2000;
    let path = dir.join("crafted.strandcut.json");
    strandcut_core::save_project_atomic(&project, &path).unwrap();
    (Session::open(&path).unwrap(), path)
}

#[test]
fn session_queries_playback_and_preview_sources() {
    let env = EnvGuard::new("queries");
    let (mut session, path) = crafted_session(&env.dir);
    assert_eq!(session.project().name, "crafted");
    assert_eq!(session.canvas(), (320, 240, 30.0));
    assert_eq!(session.fps(), 30.0);
    assert_eq!(session.duration_secs(), 17.0);
    assert!(!session.is_dirty());
    assert!(!session.can_undo() && !session.can_redo());
    assert_eq!(
        session.timeline_id().unwrap(),
        session.project().timelines[0].id
    );
    assert_eq!(session.media_base(), env.dir);
    assert_eq!(
        session.generated_media_dir(),
        env.dir.join("crafted.strandcut-media")
    );
    assert_eq!(
        session.recovery_target(),
        Some(env.dir.join("crafted.strandcut.json.autosave"))
    );
    assert!(session.pending_recovery().is_none());
    assert_eq!(
        session.accept_recovery().unwrap_err(),
        "no recovery pending"
    );
    session.dismiss_recovery().unwrap();

    // Library / media resolution.
    let items = session.library_items();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].name, "a");
    assert_eq!(items[2].kind, MediaKind::Image);
    assert_eq!(items[3].duration_secs, Some(5.0));
    let media_items = session.media_items();
    assert_eq!(media_items.len(), 4);
    assert_eq!(media_items[0].1, env.dir.join("a.mp4"));
    assert_eq!(media_items[0].2, Some(320));
    assert_eq!(session.media_path(902), Some(env.dir.join("c.png")));
    assert_eq!(session.media_path(4242), None);

    // Selection queries.
    assert!(session.selected_clip().is_none());
    assert!(session.selected_clip_text().is_none());
    assert!(session.selected_media_info().is_none());
    assert!(session.selected_evaluated().is_none());
    session.selected_clip = Some(101);
    assert_eq!(session.selected_clip_text().as_deref(), Some("Hello title"));
    assert!(
        session.selected_media_info().is_none(),
        "title has no media"
    );
    session.selected_clip = Some(100);
    let (selected, media_path) = session.selected_media_info().unwrap();
    assert_eq!(selected.id, 100);
    assert!(media_path.is_absolute() && media_path.ends_with("a.mp4"));
    session.selected_clip = Some(9999);
    assert!(session.selected_clip().is_none());
    session.selected_clip = None;

    // Preview sources: media under playhead, image pinned
    // to source 0, ghost+incoming inside the transition.
    let source = session.preview_source_at(2.5).unwrap();
    assert_eq!((source.clip_id, source.track_index), (100, 2));
    assert!((source.source_time_secs - 3.5).abs() < 1e-9);
    assert_eq!(
        session.preview_source_at(9.0).unwrap().source_time_secs,
        0.0
    );
    assert_eq!(session.preview_source_at(14.0).unwrap().clip_id, 107);
    assert!(session.preview_source_at(99.0).is_none());
    let sources = session.preview_sources_at(4.5);
    assert_eq!(sources.len(), 2, "{sources:?}");
    assert_eq!(sources[0].clip_id, 100, "ghost below incoming");
    assert!((sources[0].transition_weight - 1.0).abs() < 1e-9);
    assert_eq!(sources[1].clip_id, 105);
    assert!((sources[1].transition_weight - 0.5).abs() < 1e-9);
    // Hidden track never contributes.
    assert!(session
        .preview_sources_at(1.0)
        .iter()
        .all(|s| s.track_index == 2));

    // Playback segments exclude text/subtitle/hidden/
    // orphan/no-media clips.
    let segments = session.playback_segments();
    let ids: Vec<u64> = segments.iter().map(|s| s.clip_id).collect();
    assert_eq!(ids, [100, 105, 106, 107]);
    let outgoing = &segments[0];
    assert_eq!(outgoing.end_secs(), 4.0);
    assert_eq!(outgoing.render_end_secs(), 5.0);
    assert_eq!(outgoing.source_end_secs(), 5.0);
    assert!((outgoing.transition_weight_at(4.5) - 1.0).abs() < 1e-9);
    assert!((outgoing.transition_audio_weight_at(4.5) - 0.5).abs() < 1e-9);
    assert_eq!(outgoing.transition_weight_at(2.0), 1.0);
    let incoming = &segments[1];
    assert!(incoming.transition_in.is_some());
    assert!((incoming.transition_weight_at(4.5) - 0.5).abs() < 1e-9);
    assert!((incoming.transition_audio_weight_at(4.5) - 0.5).abs() < 1e-9);
    assert_eq!(incoming.render_end_secs(), 8.0);
    // from_clip + effective_transition_in seams.
    let solo = PlaybackSegment::from_clip(
        clip(1, ClipKind::Video, Some(900), 2.0, 3.0),
        PathBuf::from("a.mp4"),
        0,
        true,
    );
    assert!(solo.muted && solo.transition_in.is_none());
    assert_eq!(solo.end_secs(), 5.0);
    let timeline = session.project().active_timeline().unwrap();
    let sorted = timeline.tracks[2].clips_sorted();
    let second = sorted.iter().find(|c| c.id == 105).unwrap();
    assert!(effective_transition_in(&sorted, second).is_some());
    let first = sorted.iter().find(|c| c.id == 100).unwrap();
    assert!(effective_transition_in(&sorted, first).is_none());

    // Spans, source durations, overlays, cues.
    assert_eq!(session.all_clip_spans().len(), 11);
    assert_eq!(session.track_clip_spans(2).len(), 6);
    assert!(session.track_clip_spans(99).is_empty());
    let find = |id: u64| {
        session
            .project()
            .active_timeline()
            .unwrap()
            .find_clip(id)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(session.clip_source_duration(&find(100)), Some(10.0));
    assert_eq!(session.clip_source_duration(&find(107)), Some(5.0));
    assert_eq!(session.clip_source_duration(&find(106)), None);
    assert_eq!(session.clip_source_duration(&find(101)), None);
    assert_eq!(session.clip_source_duration(&find(102)), None);
    assert_eq!(session.clip_source_duration(&find(108)), None);
    assert_eq!(session.title_at(1.0).unwrap().id, 101);
    assert!(session.title_at(3.0).is_none());
    assert_eq!(session.subtitle_at(5.0).unwrap().id, 103);
    assert!(session.subtitle_at(3.0).is_none());
    let cues = session.subtitle_cues();
    assert_eq!(cues.len(), 2, "blank cue filtered: {cues:?}");
    assert_eq!(cues[0].text, "cue one");
    assert_eq!(cues[1].start_secs, 4.0);

    // Clone is independent.
    let cloned = session.project_clone();
    assert_eq!(cloned.name, "crafted");
    assert_eq!(cloned.media.len(), 4);
    assert_eq!(session.project_path.as_deref(), Some(path.as_path()));
}

#[test]
fn session_path_helpers_edge_cases() {
    let _env = EnvGuard::new("paths");
    assert_eq!(
        clip_display_name(Path::new("/x/movie.final.mp4")),
        "movie.final"
    );
    assert_eq!(clip_display_name(Path::new("/")), "clip");
    assert_eq!(
        ensure_project_extension(Path::new("/x/demo")),
        PathBuf::from("/x/demo.strandcut.json")
    );
    assert_eq!(
        ensure_project_extension(Path::new("/x/demo.STRANDCUT.JSON")),
        PathBuf::from("/x/demo.STRANDCUT.JSON")
    );
    assert_eq!(
        ensure_project_extension(Path::new("/x/demo.strandcut.json")),
        PathBuf::from("/x/demo.strandcut.json")
    );
    assert_eq!(
        ensure_mp4_extension(Path::new("/x/out")),
        PathBuf::from("/x/out.mp4")
    );
    assert_eq!(
        ensure_mp4_extension(Path::new("/x/out.MP4")),
        PathBuf::from("/x/out.MP4")
    );
    assert_eq!(
        ensure_mp4_extension(Path::new("/x/out.mov")),
        PathBuf::from("/x/out.mp4")
    );
    let project = Path::new("/home/u/proj/demo.strandcut.json");
    assert_eq!(
        stored_media_path(Some(project), Path::new("/home/u/proj")),
        "/home/u/proj",
        "empty relative path stays absolute"
    );
    assert_eq!(
        resolve_media_path(Path::new("/base"), "rel/a.mp4"),
        PathBuf::from("/base/rel/a.mp4")
    );
    assert_eq!(
        resolve_media_path(Path::new("/base"), "/abs/a.mp4"),
        PathBuf::from("/abs/a.mp4")
    );
}

#[test]
fn session_no_selection_errors() {
    let env = EnvGuard::new("no-selection");
    let (mut session, _) = crafted_session(&env.dir);
    session.selected_clip = None;
    for err in [
        session.set_selected_opacity(0.5).unwrap_err(),
        session
            .add_keyframe_at_playhead(KeyframeProperty::Scale)
            .unwrap_err(),
        session
            .delete_keyframe_near_playhead(KeyframeProperty::Scale)
            .unwrap_err(),
        session
            .set_selected_property(KeyframeProperty::Volume, 0.5)
            .unwrap_err(),
        session.add_effect(EffectKind::Blur).unwrap_err(),
        session.remove_effect(0).unwrap_err(),
        session.set_effect(0, Some(1.0), None).unwrap_err(),
        session.set_selected_transition(None).unwrap_err(),
        session.set_selected_transition_kind(None, 1.0).unwrap_err(),
        session.delete_selected().unwrap_err(),
        session.ripple_delete_selected().unwrap_err(),
        session
            .update_selected_title("x".into(), TextStyle::default())
            .unwrap_err(),
        session.set_selected_speed(2.0).unwrap_err(),
        session
            .replace_selected_media(Path::new("/nonexistent.wav"), true)
            .unwrap_err(),
    ] {
        assert_eq!(err, "no clip selected");
    }
    assert!(!session.undo().unwrap());
    assert!(!session.redo().unwrap());
    assert!(!session.is_dirty());
}

#[test]
fn session_opacity_property_keyframe_effect_transition() {
    let env = EnvGuard::new("p1");
    let (mut session, _) = crafted_session(&env.dir);
    session.selected_clip = Some(100);
    session.playhead_secs = 2.0;
    // Opacity: no-op, edit, coalesced slider edit, clamp.
    assert!(!session.set_selected_opacity(1.0).unwrap());
    assert!(session.set_selected_opacity(0.5).unwrap());
    assert!(session.set_selected_opacity(0.25).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.opacity, 0.25);
    assert!(session.undo().unwrap(), "coalesced drag is one undo step");
    assert_eq!(session.selected_clip().unwrap().1.opacity, 1.0);
    assert!(session.can_redo());
    assert!(session.redo().unwrap());
    assert_eq!(session.selected_clip().unwrap().1.opacity, 0.25);
    assert!(session.set_selected_opacity(2.0).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.opacity, 1.0);

    // Static volume vs keyframed properties.
    assert!(session
        .set_selected_property(KeyframeProperty::Volume, 0.5)
        .unwrap());
    assert!(!session
        .set_selected_property(KeyframeProperty::Volume, 0.5)
        .unwrap());
    assert!(session
        .set_selected_property(KeyframeProperty::OffsetX, 0.25)
        .unwrap());
    assert!(session
        .set_selected_property(KeyframeProperty::OffsetY, -0.5)
        .unwrap());
    assert!(session
        .set_selected_property(KeyframeProperty::Scale, 2.0)
        .unwrap());
    let evaluated = session.selected_evaluated().unwrap();
    assert!((evaluated.volume - 0.5).abs() < 1e-9);
    assert!((evaluated.offset_x - 0.25).abs() < 1e-9);
    assert!((evaluated.offset_y + 0.5).abs() < 1e-9);
    assert!((evaluated.scale - 2.0).abs() < 1e-9);

    // Add a keyframe for every property at the playhead;
    // re-adding the same value is a no-op.
    for property in [
        KeyframeProperty::Opacity,
        KeyframeProperty::Scale,
        KeyframeProperty::OffsetX,
        KeyframeProperty::OffsetY,
        KeyframeProperty::Volume,
        KeyframeProperty::Speed,
    ] {
        let _ = session.add_keyframe_at_playhead(property).unwrap();
    }
    assert!(!session
        .add_keyframe_at_playhead(KeyframeProperty::Scale)
        .unwrap());
    // Delete near playhead: far fraction misses, near hits.
    session.playhead_secs = 3.9;
    assert!(!session
        .delete_keyframe_near_playhead(KeyframeProperty::Scale)
        .unwrap());
    session.playhead_secs = 2.0;
    assert!(session
        .delete_keyframe_near_playhead(KeyframeProperty::Scale)
        .unwrap());
    assert!(session
        .selected_clip()
        .unwrap()
        .1
        .p1
        .keyframes
        .scale
        .is_empty());

    // Effects: add/set/toggle/remove + out-of-range no-ops.
    assert!(session.add_effect(EffectKind::Brightness).unwrap());
    assert!(session.add_effect(EffectKind::Blur).unwrap());
    assert!(session.set_effect(0, Some(99.0), None).unwrap());
    let (_, selected) = session.selected_clip().unwrap();
    let (min, max) = EffectKind::Brightness.value_range();
    assert!(selected.p1.effects[0].value >= min && selected.p1.effects[0].value <= max);
    assert!(session.set_effect(1, None, Some(false)).unwrap());
    assert!(!session.selected_clip().unwrap().1.p1.effects[1].enabled);
    assert!(!session.set_effect(9, Some(1.0), None).unwrap());
    assert!(!session.remove_effect(9).unwrap());
    assert!(session.remove_effect(0).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.p1.effects.len(), 1);

    // Transitions: first clip has no previous; clear/set/
    // too-long/invalid on the seam clip.
    let err = session
        .set_selected_transition_kind(Some(TransitionKind::Crossfade), 1.0)
        .unwrap_err();
    assert!(err.contains("previous clip"), "{err}");
    session.selected_clip = Some(105);
    assert!(session.set_selected_transition(None).unwrap());
    assert!(!session.set_selected_transition(None).unwrap());
    assert!(session
        .set_selected_transition_kind(Some(TransitionKind::DipToBlack), 0.5)
        .unwrap());
    let err = session
        .set_selected_transition_kind(Some(TransitionKind::Crossfade), 5.0)
        .unwrap_err();
    assert!(err.contains("longer than the previous clip"), "{err}");
    assert!(session
        .set_selected_transition_kind(Some(TransitionKind::Crossfade), 0.01)
        .is_err());
}

#[test]
fn session_canvas_and_export_preferences() {
    let env = EnvGuard::new("canvas");
    let (mut session, _) = crafted_session(&env.dir);
    assert!(!session.set_canvas(320, 240, 30.0).unwrap());
    let err = session.set_canvas(321, 240, 30.0).unwrap_err();
    assert!(err.contains("odd"), "{err}");
    assert!(session.set_canvas(640, 480, 25.0).unwrap());
    assert_eq!(session.canvas(), (640, 480, 25.0));
    assert!(session.is_dirty());
    assert!(session.undo().unwrap());
    assert_eq!(session.canvas(), (320, 240, 30.0));
    assert!(session.redo().unwrap());
    assert_eq!(session.canvas(), (640, 480, 25.0));
    // No video in library -> match error (fresh project).
    let mut fresh = Session::new_project("fresh");
    fresh.set_data_dir_override(env.dir.join("data-override"));
    assert_eq!(
        fresh.match_canvas_to_first_media().unwrap_err(),
        "no video in the media library to match"
    );
    // Crafted media paths do not exist -> probe error.
    assert!(session.match_canvas_to_first_media().is_err());

    // Export preferences: default, no-op, invalid, change,
    // persistence through save/reopen.
    let defaults = session.export_preferences();
    assert_eq!(defaults, ExportPreferences::default());
    assert!(!session.set_export_preferences(defaults.clone()).unwrap());
    let mut invalid = defaults.clone();
    invalid.crf = 99;
    assert!(session.set_export_preferences(invalid).is_err());
    let prefs = ExportPreferences {
        resolution: ExportResolution::P720,
        fps: Some(24.0),
        crf: 28,
        encoder: ExportEncoder::Software,
        audio_bitrate_kbps: 96,
        codec: ExportCodec::Hevc,
        subtitles: SubtitleExportMode::Embed,
        ..Default::default()
    };
    assert!(session.set_export_preferences(prefs.clone()).unwrap());
    assert_eq!(session.export_preferences(), prefs);
    let saved = env.dir.join("prefs.strandcut.json");
    session.save_as(&saved).unwrap();
    assert!(!session.is_dirty());
    let reopened = Session::open(&saved).unwrap();
    assert_eq!(reopened.export_preferences(), prefs);
    assert_eq!(reopened.canvas(), (640, 480, 25.0));
}

#[test]
fn session_subtitle_import_export_and_title_errors() {
    let env = EnvGuard::new("subtitles");
    let (mut session, _) = crafted_session(&env.dir);
    let long_text = "a very long subtitle cue that exceeds forty characters easily";
    let cues = vec![
        SubtitleCue {
            start_secs: 1.0,
            end_secs: 3.0,
            text: "overlaps existing".into(),
        },
        SubtitleCue {
            start_secs: 6.0,
            end_secs: 7.0,
            text: "new cue".into(),
        },
        SubtitleCue {
            start_secs: 6.5,
            end_secs: 7.5,
            text: "overlaps imported".into(),
        },
        SubtitleCue {
            start_secs: 20.0,
            end_secs: 21.0,
            text: long_text.into(),
        },
    ];
    assert_eq!(session.import_subtitle_cues(&cues).unwrap(), (2, 2));
    let exported = session.subtitle_cues();
    assert_eq!(exported.len(), 4);
    assert_eq!(exported[2].text, "new cue");
    let srt = strandcut_core::serialize_subtitles(&exported, strandcut_core::SubtitleFormat::Srt);
    assert!(srt.contains("new cue") && srt.contains("-->"), "{srt}");
    let vtt =
        strandcut_core::serialize_subtitles(&exported, strandcut_core::SubtitleFormat::WebVtt);
    assert!(vtt.starts_with("WEBVTT"), "{vtt}");
    // Imported clip name is the truncated first line.
    let long_clip = session
        .project()
        .active_timeline()
        .unwrap()
        .tracks
        .iter()
        .flat_map(|t| t.clips.iter())
        .find(|c| c.start_secs == 20.0)
        .unwrap();
    assert_eq!(long_clip.name.chars().count(), 40);
    // One undo removes the whole import batch.
    assert!(session.undo().unwrap());
    assert_eq!(session.subtitle_cues().len(), 2);
    assert_eq!(session.import_subtitle_cues(&[]).unwrap(), (0, 0));
    assert_eq!(
        session
            .import_subtitle_cues(&[SubtitleCue {
                start_secs: 0.5,
                end_secs: 1.5,
                text: "overlap".into(),
            }])
            .unwrap(),
        (0, 1)
    );

    // Add subtitle/title at playhead: overlap errors and
    // success past the end.
    session.playhead_secs = 1.0;
    assert!(session.add_subtitle_at_playhead("overlap").is_err());
    assert!(session.add_title_at_playhead("overlap").is_err());
    session.playhead_secs = 30.0;
    let cue_id = session
        .add_subtitle_at_playhead("late cue\nsecond line")
        .unwrap();
    assert_eq!(session.selected_clip, Some(cue_id));
    assert_eq!(session.subtitle_at(31.0).unwrap().id, cue_id);
    session.playhead_secs = 40.0;
    let title_id = session.add_title_at_playhead("late title").unwrap();
    assert_eq!(session.title_at(41.0).unwrap().id, title_id);
    // Update title on a media clip errors; on a subtitle ok.
    session.selected_clip = Some(100);
    assert_eq!(
        session
            .update_selected_title("x".into(), TextStyle::default())
            .unwrap_err(),
        "selected clip is not a title"
    );
    session.selected_clip = Some(cue_id);
    session
        .update_selected_title("edited cue".into(), TextStyle::subtitle_default())
        .unwrap();
    assert_eq!(session.selected_clip_text().as_deref(), Some("edited cue"));
}

#[test]
fn session_move_trim_speed_split_errors() {
    let env = EnvGuard::new("move-trim");
    let (mut session, _) = crafted_session(&env.dir);
    // Track indices: 0 Titles, 1 Subtitles, 2 Track 1, 3 Track 2.
    assert!(!session.move_clip(100, 2, 0.0).unwrap(), "no-op move");
    assert!(session.move_clip(9999, 2, 0.0).is_err());
    assert_eq!(
        session.move_clip(100, 99, 0.0).unwrap_err(),
        "target track does not exist"
    );
    assert!(session
        .move_clip(101, 2, 20.0)
        .unwrap_err()
        .contains("title clips cannot go on the Track 1 track"));
    assert!(session
        .move_clip(102, 2, 20.0)
        .unwrap_err()
        .contains("subtitle clips cannot go on the Track 1 track"));
    assert!(session
        .move_clip(100, 0, 20.0)
        .unwrap_err()
        .contains("media clips cannot go on the Titles track"));
    assert!(session
        .move_clip(100, 1, 20.0)
        .unwrap_err()
        .contains("media clips cannot go on the Subtitles track"));
    // Cross-track media move + undo.
    assert!(session.move_clip(107, 3, 20.0).unwrap());
    assert_eq!(session.selected_clip, Some(107));
    assert!(session.undo().unwrap());
    let (_, audio) = session
        .project()
        .active_timeline()
        .unwrap()
        .find_clip(107)
        .unwrap();
    assert_eq!(audio.start_secs, 13.0);

    // Trim: no-op, unknown, overlap, success.
    assert!(!session.trim_clip(100, (0.0, 4.0, 1.0)).unwrap());
    assert!(session.trim_clip(9999, (0.0, 1.0, 0.0)).is_err());
    assert!(
        session.trim_clip(100, (0.0, 5.0, 1.0)).is_err(),
        "overlaps 105"
    );
    assert!(session.trim_clip(107, (13.0, 1.0, 0.0)).unwrap());
    assert_eq!(session.selected_clip, Some(107));

    // Speed: kind errors, rescale + coalesce, no-op,
    // slower-would-overlap.
    for id in [101, 102, 106] {
        session.selected_clip = Some(id);
        assert_eq!(
            session.set_selected_speed(2.0).unwrap_err(),
            "speed applies to video/audio clips"
        );
    }
    session.selected_clip = Some(100);
    assert!(session.set_selected_speed(2.0).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.duration_secs, 2.0);
    assert!(session.set_selected_speed(1.0).unwrap());
    assert_eq!(session.selected_clip().unwrap().1.duration_secs, 4.0);
    assert!(!session.set_selected_speed(1.0).unwrap());
    session.selected_clip = Some(105);
    assert_eq!(
        session.set_selected_speed(0.5).unwrap_err(),
        "slower speed would overlap the next clip"
    );

    // Split fallback: nothing selected, clip under playhead.
    session.selected_clip = None;
    session.playhead_secs = 6.0;
    let right = session.split_at_playhead().unwrap();
    assert_eq!(session.selected_clip, Some(right));
    assert!(session.undo().unwrap());
    // Delete + ripple with a selection.
    session.selected_clip = Some(109);
    session.delete_selected().unwrap();
    assert_eq!(session.selected_clip, None);
    session.selected_clip = Some(108);
    session.ripple_delete_selected().unwrap();
    assert!(session
        .project()
        .active_timeline()
        .unwrap()
        .find_clip(108)
        .is_err());
}

#[test]
fn session_save_open_autosave_recovery_state_machine() {
    let env = EnvGuard::new("recovery");
    // Untitled session: recovery/generated dirs under the
    // (temp) per-user data dir; save without path errors.
    let mut session = Session::new_project("untitled");
    assert!(session.pending_recovery().is_none());
    let target = session.recovery_target().unwrap();
    assert!(
        target.ends_with("untitled.strandcut.json.autosave"),
        "{target:?}"
    );
    assert!(session.generated_media_dir().ends_with("generated"));
    assert_eq!(
        session.save().unwrap_err(),
        "project has no path yet; use Save As"
    );
    // Autosave: clean -> false; dirty but inside debounce
    // -> false; past debounce -> writes once.
    assert!(!session.autosave_if_due(Instant::now()).unwrap());
    session.playhead_secs = 0.0;
    session.add_title_at_playhead("draft").unwrap();
    assert!(!session.autosave_if_due(Instant::now()).unwrap());
    assert!(session
        .autosave_if_due(Instant::now() + Duration::from_secs(10))
        .unwrap());
    // Snapshot IO is on the worker thread: flush to land it.
    assert!(session.flush_autosave().unwrap().is_ok());
    assert!(target.exists());
    assert!(!session
        .autosave_if_due(Instant::now() + Duration::from_secs(20))
        .unwrap());
    // Save-as clears the untitled recovery slot.
    let project_path = env.dir.join("saved.strandcut.json");
    session.save_as(&project_path).unwrap();
    assert!(!target.exists());
    assert!(!session.is_dirty());
    // Edit + autosave beside the project, then manual save
    // clears it.
    session.playhead_secs = 10.0;
    session.add_title_at_playhead("second").unwrap();
    assert!(session
        .autosave_if_due(Instant::now() + Duration::from_secs(10))
        .unwrap());
    assert!(session.flush_autosave().unwrap().is_ok());
    let beside = env.dir.join("saved.strandcut.json.autosave");
    assert!(beside.exists());
    assert_eq!(session.save().unwrap(), project_path);
    assert!(!beside.exists());
    // Save-as to an unwritable path errors, state kept.
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(session.save_as(&blocker.join("x.strandcut.json")).is_err());
    assert_eq!(
        session.project_path.as_deref(),
        Some(project_path.as_path())
    );
    // Open missing errors.
    assert!(Session::open(&env.dir.join("missing.strandcut.json")).is_err());

    // Recovery offer on open: newer recovery file wins the
    // offer; accept loads it dirty, dismiss deletes it.
    let mut recovered = Project::new("recovered-name");
    recovered.timelines[0].width = 640;
    std::thread::sleep(Duration::from_millis(5));
    strandcut_app::autosave::write_recovery(&recovered, &beside).unwrap();
    // Crash simulation: the old session must be gone, or its
    // live journal lock would (correctly) suppress the offer.
    drop(session);
    let mut reopened = Session::open(&project_path).unwrap();
    assert_eq!(reopened.pending_recovery(), Some(beside.as_path()));
    reopened.accept_recovery().unwrap();
    assert_eq!(reopened.project().name, "recovered-name");
    assert!(reopened.is_dirty());
    assert!(reopened.pending_recovery().is_none());
    let mut reopened = Session::open(&project_path).unwrap();
    assert!(reopened.pending_recovery().is_some());
    reopened.dismiss_recovery().unwrap();
    assert!(!beside.exists());
    assert!(reopened.pending_recovery().is_none());

    // Untitled recovery via the data-dir override hook.
    let override_dir = env.dir.join("override-data");
    std::fs::create_dir_all(&override_dir).unwrap();
    let untitled = strandcut_app::autosave::untitled_recovery_path(&override_dir);
    strandcut_app::autosave::write_recovery(&Project::new("crashed"), &untitled).unwrap();
    let mut fresh = Session::new_project("fresh");
    fresh.set_data_dir_override(override_dir.clone());
    assert_eq!(fresh.pending_recovery(), Some(untitled.as_path()));
    assert_eq!(fresh.recovery_target(), Some(untitled.clone()));
    assert_eq!(fresh.generated_media_dir(), override_dir.join("generated"));
    fresh.accept_recovery().unwrap();
    assert_eq!(fresh.project().name, "crashed");

    // No user data dir at all: recovery target is None,
    // generated media falls back to temp, autosave is a
    // quiet no-op even when dirty and due.
    env.clear_user_dirs();
    let mut homeless = Session::new_project("homeless");
    assert!(homeless.recovery_target().is_none());
    assert!(homeless
        .generated_media_dir()
        .ends_with("strandcut-generated"));
    homeless.add_title_at_playhead("x").unwrap();
    assert!(!homeless
        .autosave_if_due(Instant::now() + Duration::from_secs(10))
        .unwrap());
    env.restore_user_dirs();
}

#[test]
fn session_import_voiceover_replace_with_real_media() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("import");
    let video = make_video(&env.dir, "clip.mp4");
    let wav = make_wav(&env.dir, "voice.wav");
    let png = env.dir.join("still.png");
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:size=64x48",
            "-frames:v",
            "1",
        ],
        &png,
    );
    let silent = env.dir.join("silent.mp4");
    ffmpeg(
        &[
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=10:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
        &silent,
    );

    let mut session = Session::new_project("import");
    session.set_data_dir_override(env.dir.join("data-override"));
    let project_path = env.dir.join("import.strandcut.json");
    session.save_as(&project_path).unwrap();
    assert!(session.import_media(&env.dir.join("missing.mp4")).is_err());
    let video_clip = session.import_media(&video).unwrap();
    assert_eq!(session.selected_clip, Some(video_clip));
    assert!((session.duration_secs() - 2.0).abs() < 0.2);
    // Match canvas to the imported video.
    assert_eq!(
        session.match_canvas_to_first_media().unwrap(),
        (320, 240, 30.0)
    );
    // A still PNG probes as Image only when ffprobe reports
    // a near-zero duration (host-dependent); otherwise the
    // import fails explicitly instead of guessing.
    match session.import_media(&png) {
        Ok(image_clip) => {
            let (_, image) = session.selected_clip().unwrap();
            assert_eq!(image.id, image_clip);
            assert_eq!(image.kind, ClipKind::Image);
            assert_eq!(image.duration_secs, 5.0);
        }
        Err(err) => assert!(err.contains("could not determine duration"), "{err}"),
    }
    let audio_clip = session.import_media(&wav).unwrap();
    let (_, audio) = session.selected_clip().unwrap();
    assert_eq!(audio.id, audio_clip);
    assert_eq!(audio.kind, ClipKind::Audio);
    // Append from the library; unknown media errors.
    let video_media = session.library_items()[0].media_id;
    let appended = session.append_media_clip(video_media).unwrap();
    assert_ne!(appended, video_clip);
    assert!(session.append_media_clip(424242).is_err());

    // Voiceover placement validation + success + overlap.
    assert!(session
        .add_voiceover_clip(&wav, -1.0, "")
        .unwrap_err()
        .contains("finite"));
    assert!(session.add_voiceover_clip(&wav, f64::NAN, "").is_err());
    assert!(session
        .add_voiceover_clip(&silent, 0.0, "")
        .unwrap_err()
        .contains("no audio stream"));
    assert!(session
        .add_voiceover_clip(&env.dir.join("missing.wav"), 0.0, "")
        .is_err());
    let voice = session.add_voiceover_clip(&wav, 20.0, "").unwrap();
    let (_, voice_clip) = session.selected_clip().unwrap();
    assert_eq!(voice_clip.id, voice);
    assert_eq!(voice_clip.name, "voice", "empty name falls back to stem");
    assert_eq!(
        session
            .project()
            .active_timeline()
            .unwrap()
            .tracks
            .last()
            .unwrap()
            .name,
        "Voiceover"
    );
    assert!(session
        .add_voiceover_clip(&wav, 21.0, "overlap")
        .unwrap_err()
        .contains("would overlap clip"));
    session
        .add_voiceover_clip(&wav, 30.0, "second line")
        .unwrap();
    assert_eq!(session.selected_clip().unwrap().1.name, "second line");

    // Replace selected media: title refused, video swapped
    // with/without source-in reset, undo restores.
    session.playhead_secs = 40.0;
    let title = session.add_title_at_playhead("t").unwrap();
    session.selected_clip = Some(title);
    assert!(session
        .replace_selected_media(&video, true)
        .unwrap_err()
        .contains("no media to replace"));
    session.selected_clip = Some(video_clip);
    let original_media = session.selected_clip().unwrap().1.media_id;
    session.replace_selected_media(&silent, true).unwrap();
    let (_, swapped) = session.selected_clip().unwrap();
    assert_ne!(swapped.media_id, original_media);
    assert_eq!(swapped.source_in_secs, 0.0);
    assert!(session.undo().unwrap());
    assert_eq!(session.selected_clip().unwrap().1.media_id, original_media);
    session.replace_selected_media(&silent, false).unwrap();
    assert_ne!(session.selected_clip().unwrap().1.media_id, original_media);
}

#[test]
fn session_append_errors_for_durationless_and_trackless() {
    let env = EnvGuard::new("append-err");
    // Video media without a probed duration cannot append.
    let mut project = Project::new("nodur");
    project.media.push(MediaItem {
        id: 900,
        path: "x.mp4".into(),
        kind: MediaKind::Video,
        duration_secs: None,
        width: None,
        height: None,
    });
    project.next_id = 1000;
    let path = env.dir.join("nodur.strandcut.json");
    strandcut_core::save_project_atomic(&project, &path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert!(session
        .append_media_clip(900)
        .unwrap_err()
        .contains("could not determine duration"));
    // Image media appends with the default still duration.
    let mut project = Project::new("still");
    project.media.push(MediaItem {
        id: 900,
        path: "x.png".into(),
        kind: MediaKind::Image,
        duration_secs: None,
        width: Some(64),
        height: Some(48),
    });
    project.next_id = 1000;
    let path = env.dir.join("still.strandcut.json");
    strandcut_core::save_project_atomic(&project, &path).unwrap();
    let mut session = Session::open(&path).unwrap();
    session.append_media_clip(900).unwrap();
    let (_, still) = session.selected_clip().unwrap();
    assert_eq!(still.kind, ClipKind::Image);
    assert_eq!(still.duration_secs, 5.0);
    // Timeline with no tracks at all.
    let mut trackless = Project::new("trackless");
    trackless.timelines[0].tracks.clear();
    trackless.media.push(MediaItem {
        id: 900,
        path: "x.png".into(),
        kind: MediaKind::Image,
        duration_secs: None,
        width: Some(64),
        height: Some(48),
    });
    trackless.next_id = 1000;
    let path = env.dir.join("trackless.strandcut.json");
    strandcut_core::save_project_atomic(&trackless, &path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert_eq!(
        session.append_media_clip(900).unwrap_err(),
        "timeline has no tracks"
    );
    // No active timeline: duration/fps/canvas fall back,
    // timeline_id and edits error explicitly.
    let mut orphan = Project::new("orphan");
    orphan.active_timeline_id = None;
    let path = env.dir.join("orphan.strandcut.json");
    strandcut_core::save_project_atomic(&orphan, &path).unwrap();
    let mut session = Session::open(&path).unwrap();
    assert_eq!(session.duration_secs(), 0.0);
    assert_eq!(session.fps(), 30.0);
    assert_eq!(session.canvas(), (1920, 1080, 30.0));
    assert!(session.playback_segments().is_empty());
    assert!(session.preview_sources_at(0.0).is_empty());
    assert!(session.all_clip_spans().is_empty());
    assert!(session.track_clip_spans(0).is_empty());
    assert!(session.subtitle_cues().is_empty());
    assert_eq!(
        session.timeline_id().unwrap_err(),
        "project has no active timeline"
    );
    assert!(session.set_canvas(640, 480, 30.0).is_err());
    assert!(session.export_mp4(&env.dir.join("x.mp4")).is_err());
}

#[test]
fn session_export_mp4_and_progress() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("export");
    let video = make_video(&env.dir, "clip.mp4");
    let mut session = Session::new_project("export");
    session.set_data_dir_override(env.dir.join("data-override"));
    session
        .save_as(&env.dir.join("export.strandcut.json"))
        .unwrap();
    session.import_media(&video).unwrap();
    session.set_canvas(320, 240, 30.0).unwrap();
    let out = env.dir.join("out.mp4");
    session.export_mp4(&out).unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() > 0);
    // Free-function export with progress + cancel handle.
    let project = session.project_clone();
    let timeline_id = session.timeline_id().unwrap();
    let mut progress = Vec::new();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let out2 = env.dir.join("out2.mp4");
    export_project_mp4_progress(
        &project,
        timeline_id,
        &env.dir,
        &out2,
        &mut |fraction| progress.push(fraction),
        &cancel,
    )
    .unwrap();
    assert_eq!(progress.last(), Some(&1.0));
    let out3 = env.dir.join("out3.mp4");
    export_project_mp4(&project, timeline_id, &env.dir, &out3).unwrap();
    assert!(out3.is_file());
    // Hardware encoder preference: explicit error in the
    // default build (never a silent software substitute).
    let mut prefs = session.export_preferences();
    prefs.encoder = ExportEncoder::Nvenc;
    session.set_export_preferences(prefs).unwrap();
    match session.export_mp4(&env.dir.join("hw.mp4")) {
        Ok(()) => {} // libav build with a real GPU
        Err(err) => assert!(!err.is_empty()),
    }
    // Empty timeline export errors.
    let empty = Session::new_project("empty");
    assert!(empty.export_mp4(&env.dir.join("empty.mp4")).is_err());
}

#[test]
fn i18n_language_resolution_and_preferences_env() {
    let env = EnvGuard::new("i18n-env");
    assert_eq!(LangPref::En.resolve(), Lang::En);
    assert_eq!(LangPref::Zh.resolve(), Lang::Zh);
    // System resolution follows locale env, most specific
    // first; LANGUAGE is a colon list.
    std::env::set_var("LC_ALL", "zh_CN.UTF-8");
    std::env::set_var("LANG", "en_US.UTF-8");
    assert_eq!(LangPref::System.resolve(), Lang::Zh);
    assert_eq!(i18n::system_lang(), Lang::Zh);
    let candidates = i18n::system_locale_candidates();
    assert_eq!(candidates[0], "zh_CN.UTF-8");
    assert!(candidates.contains(&"en_US.UTF-8".to_string()));
    std::env::remove_var("LC_ALL");
    std::env::set_var("LC_MESSAGES", "en_GB.UTF-8");
    std::env::set_var("LANGUAGE", "zh_TW:en_US");
    assert_eq!(i18n::system_lang(), Lang::En);
    let candidates = i18n::system_locale_candidates();
    assert!(candidates.contains(&"zh_TW".to_string()));
    assert!(candidates.contains(&"en_US".to_string()));
    for var in ["LC_MESSAGES", "LANG", "LANGUAGE"] {
        std::env::remove_var(var);
    }
    #[cfg(not(windows))]
    {
        assert!(i18n::system_locale_candidates().is_empty());
        assert_eq!(i18n::system_lang(), Lang::En);
    }

    // Config dir / preferences path / save+load round trip
    // through the real env-fed wrappers (temp XDG/APPDATA).
    let config_dir = i18n::user_config_dir().unwrap();
    assert!(config_dir.starts_with(&env.dir), "{config_dir:?}");
    let prefs_path = i18n::preferences_path().unwrap();
    assert!(prefs_path.ends_with("preferences.txt"));
    i18n::save_language_preference(LangPref::Zh).unwrap();
    assert_eq!(i18n::load_language_preference(), LangPref::Zh);
    i18n::save_language_preference(LangPref::En).unwrap();
    assert_eq!(i18n::load_language_preference(), LangPref::En);
    // No config dir: load falls back, save errors explicitly.
    env.clear_user_dirs();
    #[cfg(not(windows))]
    {
        assert!(i18n::user_config_dir().is_none());
        assert!(i18n::preferences_path().is_none());
        assert_eq!(i18n::load_language_preference(), LangPref::System);
        assert_eq!(
            i18n::save_language_preference(LangPref::Zh).unwrap_err(),
            "no config directory"
        );
    }
    env.restore_user_dirs();

    // Parse variants and combo fallbacks.
    assert_eq!(LangPref::parse(" AUTO "), Some(LangPref::System));
    assert_eq!(LangPref::parse("English"), Some(LangPref::En));
    assert_eq!(LangPref::parse("zh-CN"), Some(LangPref::Zh));
    assert_eq!(LangPref::parse("chinese"), Some(LangPref::Zh));
    assert_eq!(LangPref::parse("fr"), None);
    assert_eq!(LangPref::from_combo_index(0), LangPref::System);
    assert_eq!(LangPref::from_combo_index(99), LangPref::System);
    assert_eq!(LangPref::from_combo_index(-1), LangPref::System);
    // Invalid first language line does not stop the scan.
    assert_eq!(
        i18n::parse_language_preference("language=xx\nlanguage=zh\n"),
        LangPref::Zh
    );
    assert_eq!(
        i18n::parse_language_preference("language =\nfoo=bar\n"),
        LangPref::System
    );
    // Save to a path whose parent is a file errors.
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(i18n::save_language_preference_to(&blocker.join("p.txt"), LangPref::Zh).is_err());
    // Save with no parent component (relative file name).
    let relative = Path::new("strandcut-i18n-relative-test.txt");
    i18n::save_language_preference_to(relative, LangPref::Zh).unwrap();
    assert_eq!(i18n::load_language_preference_from(relative), LangPref::Zh);
    let _ = std::fs::remove_file(relative);
}

#[test]
fn i18n_labels_badges_and_table() {
    let _env = EnvGuard::new("i18n-labels");
    for key in Key::ALL {
        assert!(!i18n::tr(Lang::En, *key).is_empty(), "{key:?} en");
        assert!(!i18n::tr(Lang::Zh, *key).is_empty(), "{key:?} zh");
    }
    assert_eq!(
        i18n::trf(Lang::En, Key::Saved, &["/tmp/a.json", "extra"]),
        "Saved /tmp/a.json"
    );
    assert!(i18n::trf(Lang::Zh, Key::Saved, &[]).contains("{0}"));
    // Track display names.
    assert_eq!(i18n::track_display_name(Lang::En, "Titles"), "Titles");
    assert_eq!(i18n::track_display_name(Lang::En, "Subtitles"), "Subtitles");
    assert_eq!(i18n::track_display_name(Lang::Zh, "Track 12"), "轨道 12");
    assert_eq!(i18n::track_display_name(Lang::Zh, "Track "), "Track ");
    assert_eq!(i18n::track_display_name(Lang::Zh, "Track A"), "Track A");
    assert_eq!(i18n::track_display_name(Lang::Zh, "B-roll"), "B-roll");
    // Proxy badges (the proxy toggle's library seam).
    assert_eq!(i18n::proxy_badge(Lang::Zh, "proxy…"), "代理生成中…");
    assert_eq!(i18n::proxy_badge(Lang::Zh, "proxy"), "代理");
    assert_eq!(i18n::proxy_badge(Lang::En, "proxy failed"), "proxy failed");
    assert_eq!(i18n::proxy_badge(Lang::Zh, "original"), "original");
    // Effect labels.
    assert_eq!(i18n::effect_label(Lang::Zh, "brightness"), "亮度");
    assert_eq!(i18n::effect_label(Lang::Zh, "contrast"), "对比度");
    assert_eq!(i18n::effect_label(Lang::Zh, "saturation"), "饱和度");
    assert_eq!(i18n::effect_label(Lang::Zh, "blur"), "模糊");
    assert_eq!(i18n::effect_label(Lang::Zh, "sharpen"), "sharpen");
}

#[test]
fn i18n_localize_error_all_branches() {
    let _env = EnvGuard::new("i18n-errors");
    // Every exact-match message maps to Chinese.
    for english in [
        "no clip selected",
        "no recovery pending",
        "no video in the media library to match",
        "project has no active timeline",
        "project has no path yet; use Save As",
        "timeline has no tracks",
        "no clip under the playhead to split",
        "selected clip is not a title",
        "speed applies to video/audio clips",
        "slower speed would overlap the next clip",
        "target track does not exist",
        "Width must be a whole number",
        "Height must be a whole number",
        "Frame rate must be a number",
        "transition needs a previous clip ending exactly at this clip's start",
    ] {
        let mapped = i18n::localize_error(Lang::Zh, english);
        assert_ne!(mapped, english, "{english}");
        assert_eq!(i18n::localize_error(Lang::En, english), english);
    }
    // Canvas errors: fps range, dim odd/range for both
    // dims, unknown subject and malformed text pass through.
    assert_eq!(
        i18n::localize_error(
            Lang::Zh,
            "canvas fps 0 out of range 1..=240 (width/height even, 16..=7680; fps 1..=240)"
        ),
        "画布帧率 0 超出范围 1..=240"
    );
    assert!(i18n::localize_error(Lang::Zh, "canvas height 1079 is odd; x").contains("高度"));
    assert!(
        i18n::localize_error(Lang::Zh, "canvas width 8 out of range 16..=7680").contains("宽度")
    );
    assert!(
        i18n::localize_error(Lang::Zh, "canvas height 8000 out of range 16..=7680")
            .contains("高度")
    );
    assert_eq!(
        i18n::localize_error(Lang::Zh, "canvas depth 3 is odd"),
        "canvas depth 3 is odd"
    );
    assert_eq!(
        i18n::localize_error(Lang::Zh, "canvas width"),
        "canvas width"
    );
    assert_eq!(
        i18n::localize_error(Lang::Zh, "canvas width 100 sideways"),
        "canvas width 100 sideways"
    );
    // Invalid-edit wrapper recurses.
    assert_eq!(
        i18n::localize_error(Lang::Zh, "invalid edit: no clip selected"),
        "无效编辑：未选中片段"
    );
    // Not-found ids for every entity kind.
    assert_eq!(
        i18n::localize_error(Lang::Zh, "clip 7 not found"),
        "找不到片段 7"
    );
    assert!(i18n::localize_error(Lang::Zh, "track 8 not found").contains('8'));
    assert!(i18n::localize_error(Lang::Zh, "timeline 9 not found").contains('9'));
    assert!(i18n::localize_error(Lang::Zh, "media item 10 not found").contains("10"));
    assert_eq!(
        i18n::localize_error(Lang::Zh, "clip 7 was moved"),
        "clip 7 was moved"
    );
    // Path-bearing messages keep the path.
    let mapped = i18n::localize_error(Lang::Zh, "/media/a.mp4 has no video size");
    assert!(mapped.contains("/media/a.mp4"), "{mapped}");
    let mapped = i18n::localize_error(Lang::Zh, "could not determine duration of /media/b.wav");
    assert!(mapped.contains("/media/b.wav"), "{mapped}");
    // Transition too long + malformed variants.
    assert!(i18n::localize_error(
        Lang::Zh,
        "transition 2.00s is longer than the previous clip (1.00s)"
    )
    .contains("2.00"));
    assert_eq!(
        i18n::localize_error(Lang::Zh, "transition is broken"),
        "transition is broken"
    );
    // Track-kind placement errors for all three kinds.
    for english in [
        "title clips cannot go on the Track 1 track",
        "subtitle clips cannot go on the Titles track",
        "media clips cannot go on the Subtitles track",
    ] {
        assert_ne!(
            i18n::localize_error(Lang::Zh, english),
            english,
            "{english}"
        );
    }
    assert_eq!(
        i18n::localize_error(Lang::Zh, "title clips cannot go elsewhere"),
        "title clips cannot go elsewhere"
    );
    // Unmapped text passes through unchanged.
    let raw = "ffmpeg exited with code 1: /dev/null";
    assert_eq!(i18n::localize_error(Lang::Zh, raw), raw);
}

#[test]
fn preview_frame_cache_hit_miss_clear_and_failure() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let env = EnvGuard::new("preview");
    let video = make_video(&env.dir, "clip.mp4");
    let cache_dir = env.dir.join("cache");
    let mut cache = FrameCache::with_dir(cache_dir.clone()).unwrap();
    let key = FrameKey::new(900, 1.04);
    assert_eq!(key.source_ms, 1000);
    assert_eq!(key.source_time_secs(), 1.0);
    assert!(cache.cached(key).is_none());
    let frame = cache.get_or_extract(key, &video).unwrap();
    assert!(frame.is_file() && std::fs::metadata(&frame).unwrap().len() > 0);
    assert_eq!(cache.cached(key), Some(frame.as_path()));
    // Cache hit does not touch the source again.
    let moved = env.dir.join("moved.mp4");
    std::fs::rename(&video, &moved).unwrap();
    assert_eq!(cache.get_or_extract(key, &video).unwrap(), frame);
    std::fs::rename(&moved, &video).unwrap();
    // Clear drops files and entries; re-extract works.
    cache.clear();
    assert!(cache.cached(key).is_none());
    assert!(!frame.exists());
    let frame = cache.get_or_extract(key, &video).unwrap();
    assert!(frame.is_file());
    // Missing source: explicit extraction error, not cached.
    let bad_key = FrameKey::new(901, 0.0);
    let err = cache
        .get_or_extract(bad_key, &env.dir.join("missing.mp4"))
        .unwrap_err();
    assert!(err.contains("preview frame extraction failed"), "{err}");
    assert!(cache.cached(bad_key).is_none());
    drop(cache);
    assert!(!cache_dir.exists(), "drop removes the cache dir");
    // Default cache dir under temp; with_dir on a file errors.
    let default_cache = FrameCache::new().unwrap();
    assert!(default_cache.cached(key).is_none());
    drop(default_cache);
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(FrameCache::with_dir(blocker.join("sub")).is_err());
    // Debouncer: poll with nothing pending, pending cleared
    // by an immediate request after the interval.
    let t0 = Instant::now();
    let mut debouncer = ScrubDebouncer::new(Duration::from_millis(80));
    assert_eq!(debouncer.poll(t0), None);
    assert!(!debouncer.has_pending());
    let k = |ms| FrameKey {
        media_id: 1,
        source_ms: ms,
    };
    assert_eq!(debouncer.request(k(0), t0), Some(k(0)));
    assert_eq!(
        debouncer.request(k(100), t0 + Duration::from_millis(10)),
        None
    );
    assert!(debouncer.has_pending());
    assert_eq!(
        debouncer.request(k(200), t0 + Duration::from_millis(100)),
        Some(k(200))
    );
    assert!(!debouncer.has_pending());
}

#[test]
fn settings_geometry_playback_autosave_helpers() {
    let env = EnvGuard::new("helpers");
    use strandcut_app::{autosave, geometry, playback, settings};
    // Settings formatting + panel clamping.
    assert_eq!(settings::format_fps(30.0), "30");
    assert_eq!(settings::format_fps(29.97), "29.97");
    assert_eq!(settings::format_fps(23.976), "23.98");
    assert_eq!(settings::format_bytes(0), "0 KB");
    let clamped = settings::export_preferences_from_panel(99, 99, 20, 99, 99, 99, 99);
    assert_eq!(clamped.resolution, ExportResolution::P2160);
    assert_eq!(clamped.fps, Some(60.0));
    assert_eq!(clamped.encoder, ExportEncoder::Amf);
    assert_eq!(clamped.audio_bitrate_kbps, 320);
    // Out-of-range indices clamp to the last entry of each table
    // (the codec table ends with MPEG-4 since the AV1 addition).
    assert_eq!(clamped.codec, ExportCodec::Mpeg4);
    assert_eq!(clamped.subtitles, SubtitleExportMode::None);
    assert_eq!(
        settings::estimate_export_bytes(-1.0, 1920, 1080, 30.0, 18, 160, ExportCodec::H264),
        0
    );
    // Geometry branches.
    assert_eq!(geometry::follow_scroll_offset(5.0, 6.0, 0.0), 5.0);
    assert_eq!(geometry::follow_scroll_offset(0.0, 5.0, 10.0), 0.0);
    assert!((geometry::follow_scroll_offset(0.0, 9.5, 10.0) - 8.5).abs() < 1e-9);
    assert!((geometry::follow_scroll_offset(10.0, 5.0, 10.0) - 4.0).abs() < 1e-9);
    assert_eq!(geometry::scrollbar_thumb(0.0, 5.0, 10.0, 800.0), None);
    assert_eq!(geometry::scrollbar_thumb(0.0, 50.0, 0.0, 800.0), None);
    let (thumb_x, thumb_width) = geometry::scrollbar_thumb(10.0, 50.0, 10.0, 800.0).unwrap();
    assert!(thumb_width >= 24.0 && thumb_x > geometry::TRACK_HEADER_WIDTH_PX);
    let offset = geometry::scroll_offset_for_thumb_x(thumb_x, 50.0, 10.0, 800.0);
    assert!((offset - 10.0).abs() < 0.5, "{offset}");
    assert_eq!(
        geometry::content_width_px(10.0, 50.0),
        geometry::TRACK_HEADER_WIDTH_PX + 500.0 + 120.0
    );
    assert_eq!(geometry::content_height_px(0), geometry::RULER_HEIGHT_PX);
    assert_eq!(
        geometry::content_height_px(2),
        geometry::track_row_y(1) + geometry::TRACK_HEIGHT_PX + geometry::TRACK_GAP_PX
    );
    assert_eq!(geometry::ruler_tick_step_secs(1000.0), 0.1);
    assert_eq!(geometry::ruler_tick_step_secs(0.1), 300.0);
    assert_eq!(geometry::format_timecode(3661.5, 30.0), "01:01:01:15");
    assert_eq!(geometry::format_timecode(1.0, 0.0), "00:00:01:00");
    assert_eq!(geometry::format_timecode(-5.0, f64::NAN), "00:00:00:00");
    // Playback clocks.
    let t0 = Instant::now();
    let mut clock = playback::PlaybackClock::default();
    assert!(!clock.is_running());
    clock.start(2.0, t0);
    assert!(clock.is_running());
    assert!((clock.pause(t0 + Duration::from_secs(1)) - 3.0).abs() < 1e-9);
    assert!(!clock.is_running());
    let mut audio = playback::AudioClock::new(0);
    audio.anchor(7.0, 1000);
    assert_eq!(
        audio.position(999_999),
        7.0,
        "zero sample rate stays anchored"
    );
    // Autosave helpers against the env-fed data dir.
    let data_dir = autosave::user_data_dir().unwrap();
    assert!(data_dir.starts_with(&env.dir), "{data_dir:?}");
    let blocker = env.dir.join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    assert!(autosave::write_recovery(&Project::new("x"), &blocker.join("r.autosave")).is_err());
    assert!(
        autosave::clear_recovery(&env.dir).is_err(),
        "directory is not removable as file"
    );
    assert!(autosave::clear_recovery(&env.dir.join("missing.autosave")).is_ok());
    assert!(!autosave::recovery_is_newer(
        &env.dir.join("missing.strandcut.json")
    ));
}

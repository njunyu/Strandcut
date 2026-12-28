//! Property tests (deterministic, fixed seeds — see
//! tests/common/mod.rs and docs/quality.md):
//!
//! - random legal command sequences undo all the way back to the
//!   initial project and redo all the way to the final project
//!   (deep equality; clip storage order canonicalized, see
//!   `common::canonical` for why);
//! - random projects survive a JSON round-trip exactly;
//! - random subtitle cues survive SRT/WebVTT serialize→parse
//!   (millisecond-exact times, verbatim text).
//!
//! A deliberately illegal command is injected occasionally: it
//! must be rejected and leave the project untouched with no undo
//! step created.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use common::{
    canonical, random_clip, random_p1, random_project, random_text_style, Rng, TEXT_POOL,
};
use strandcut_core::{
    parse_subtitles, serialize_subtitles, Clip, ClipKind, Command, Editor, MediaItem, MediaKind,
    Project, SubtitleCue, SubtitleFormat, Track,
};

/// Project with 3 tracks, a small media library and (optionally)
/// seeded clips of every flavour. Ids for generated clips come
/// from an external counter so `project.next_id` never moves
/// during a sequence (undo cannot restore an allocator bump, and
/// the property is about edit commands, not id allocation).
fn seeded_editor(rng: &mut Rng, with_clips: bool) -> (Editor, u64, Vec<u64>, Vec<u64>) {
    let mut project = Project::new("property");
    let timeline_id = project.active_timeline_id.unwrap();
    let mut track_ids = vec![project.timelines[0].tracks[0].id];
    for name in ["Track 2", "Subtitles"] {
        let track_id = project.alloc_id();
        project.timelines[0].tracks.push(Track::new(track_id, name));
        track_ids.push(track_id);
    }
    let mut media_ids = Vec::new();
    for (path, kind) in [
        ("a.mp4", MediaKind::Video),
        ("b.wav", MediaKind::Audio),
        ("c.png", MediaKind::Image),
    ] {
        let media_id = project.alloc_id();
        project.media.push(MediaItem {
            id: media_id,
            path: path.to_string(),
            kind,
            duration_secs: Some(60.0),
            width: Some(1920),
            height: Some(1080),
        });
        media_ids.push(media_id);
    }
    if with_clips {
        let mut next_seed_id = 500u64;
        for (track_index, starts) in [(0usize, [0.0, 5.0]), (1, [1.0, 6.0]), (2, [0.5, 4.5])] {
            for start in starts {
                let duration = rng.quarters(4, 12);
                let clip = random_clip(rng, next_seed_id, start, duration, &media_ids);
                next_seed_id += 1;
                project.timelines[0].tracks[track_index].clips.push(clip);
            }
        }
    }
    (Editor::new(project), timeline_id, track_ids, media_ids)
}

fn all_clips(editor: &Editor) -> Vec<(u64, Clip)> {
    editor.project.timelines[0]
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip.clone())))
        .collect()
}

/// A start time on `track_id` where a clip of `duration` fits
/// without overlapping (ignoring `exclude_id`). Appending after
/// the last clip always works, so this never fails.
fn free_start(
    rng: &mut Rng,
    editor: &Editor,
    track_id: u64,
    duration: f64,
    exclude_id: Option<u64>,
) -> f64 {
    let track = editor.project.timelines[0].track(track_id).unwrap();
    let intervals: Vec<(f64, f64)> = track
        .clips
        .iter()
        .filter(|clip| Some(clip.id) != exclude_id)
        .map(|clip| (clip.start_secs, clip.end_secs()))
        .collect();
    let fits = |start: f64| {
        start >= 0.0
            && intervals
                .iter()
                .all(|(s, e)| start + duration <= *s || start >= *e)
    };
    for _ in 0..16 {
        let base = if intervals.is_empty() || rng.chance(25) {
            0.0
        } else {
            rng.pick(&intervals).1
        };
        let candidate = base + rng.quarters(0, 8);
        if fits(candidate) {
            return candidate;
        }
    }
    intervals.iter().map(|(_, e)| *e).fold(0.0, f64::max)
}

/// Always-legal no-op-ish step for generator fallbacks
/// (canvas set to its current value; undoable, no state change).
fn fallback_command(editor: &Editor, timeline_id: u64) -> Command {
    let timeline = &editor.project.timelines[0];
    Command::SetCanvas {
        timeline_id,
        old: (timeline.width, timeline.height, timeline.fps),
        new: (timeline.width, timeline.height, timeline.fps),
    }
}

/// Build one random legal command (or a batch). Returns the
/// commands to execute as ONE undo step.
#[allow(clippy::too_many_arguments)]
fn random_step(
    rng: &mut Rng,
    editor: &Editor,
    timeline_id: u64,
    track_ids: &[u64],
    media_ids: &[u64],
    next_clip_id: &mut u64,
) -> Vec<Command> {
    let clips = all_clips(editor);
    let mut add_clip = |rng: &mut Rng, editor: &Editor| {
        let track_id = *rng.pick(track_ids);
        let duration = rng.quarters(1, 24);
        let start = free_start(rng, editor, track_id, duration, None);
        let clip = random_clip(rng, *next_clip_id, start, duration, media_ids);
        *next_clip_id += 1;
        Command::AddClip {
            timeline_id,
            track_id,
            clip,
        }
    };

    let roll = rng.below(100);
    match roll {
        // Add (also the fallback when a precondition is missing).
        0..=14 => vec![add_clip(rng, editor)],
        // Three-point + trim-tool group + sync-lock toggle
        // (adaptation #3/#4/#13). Builders that reject (no
        // neighbour, source limit) fall back to an add; tracks
        // whose clips carry transitions are skipped where a
        // trimmed piece could outgrow its transition.
        15..=24 => {
            let track_id = *rng.pick(track_ids);
            let track = editor.project.timelines[0].track(track_id).unwrap();
            let track_has_transition = track.clips.iter().any(|c| c.p1.transition_in.is_some());
            match rng.below(8) {
                0 => {
                    // Insert at a random quarter point.
                    let duration = rng.quarters(1, 12);
                    let start = rng.quarters(0, 64);
                    let straddle_ok = track.clips.iter().all(|c| {
                        !(c.start_secs < start && start < c.end_secs())
                            || c.p1
                                .transition_in
                                .map(|t| start - c.start_secs >= t.duration_secs)
                                .unwrap_or(true)
                    });
                    if !straddle_ok {
                        return vec![fallback_command(editor, timeline_id)];
                    }
                    let clip = random_clip(rng, *next_clip_id, start, duration, media_ids);
                    *next_clip_id += 1;
                    let split_id = *next_clip_id;
                    *next_clip_id += 1;
                    match Command::insert_clip(
                        &editor.project,
                        timeline_id,
                        track_id,
                        clip,
                        split_id,
                    ) {
                        Ok(command) => vec![command],
                        Err(_) => vec![fallback_command(editor, timeline_id)],
                    }
                }
                1 if !track_has_transition => {
                    let duration = rng.quarters(1, 12);
                    let start = rng.quarters(0, 64);
                    let clip = random_clip(rng, *next_clip_id, start, duration, media_ids);
                    *next_clip_id += 1;
                    let split_id = *next_clip_id;
                    *next_clip_id += 1;
                    match Command::overwrite_clip(
                        &editor.project,
                        timeline_id,
                        track_id,
                        clip,
                        split_id,
                    ) {
                        Ok(command) => vec![command],
                        Err(_) => vec![fallback_command(editor, timeline_id)],
                    }
                }
                2 if !track_has_transition => {
                    let start = rng.quarters(0, 64);
                    let end = start + rng.quarters(1, 16);
                    let split_id = *next_clip_id;
                    *next_clip_id += 1;
                    let built = if rng.chance(50) {
                        Command::lift_range(
                            &editor.project,
                            timeline_id,
                            track_id,
                            start,
                            end,
                            split_id,
                        )
                    } else if editor.project.timelines[0]
                        .tracks
                        .iter()
                        .any(|t| t.sync_lock)
                    {
                        // Sync-shift overlap cases are unit-tested;
                        // keep the random sequence always-legal.
                        Command::lift_range(
                            &editor.project,
                            timeline_id,
                            track_id,
                            start,
                            end,
                            split_id,
                        )
                    } else {
                        Command::extract_range(
                            &editor.project,
                            timeline_id,
                            track_id,
                            start,
                            end,
                            split_id,
                        )
                    };
                    match built {
                        Ok(command) => vec![command],
                        Err(_) => vec![fallback_command(editor, timeline_id)],
                    }
                }
                3..=6 if !clips.is_empty() => {
                    let (_, clip) = rng.pick(&clips).clone();
                    if clip.p1.transition_in.is_some() {
                        return vec![fallback_command(editor, timeline_id)];
                    }
                    let delta = rng.quarters(-4, 4);
                    let built = match rng.below(4) {
                        0 => Command::roll_edit(&editor.project, timeline_id, clip.id, delta),
                        1 => Command::slip_clip(&editor.project, timeline_id, clip.id, delta),
                        2 => Command::slide_clip(&editor.project, timeline_id, clip.id, delta),
                        _ => Command::rate_stretch_clip(
                            &editor.project,
                            timeline_id,
                            clip.id,
                            (clip.duration_secs + delta).max(0.25),
                        ),
                    };
                    match built {
                        Ok(command) => {
                            // Rate-stretch into a neighbour is a
                            // legal-build/illegal-apply case; the
                            // sequence needs always-legal steps.
                            let mut probe = editor.project.clone();
                            if command.apply(&mut probe).is_ok() {
                                vec![command]
                            } else {
                                vec![fallback_command(editor, timeline_id)]
                            }
                        }
                        Err(_) => vec![fallback_command(editor, timeline_id)],
                    }
                }
                _ => {
                    // Sync-lock toggle (never `locked`: locking
                    // mid-sequence would make later steps and
                    // undo-all fail by design; unit tests cover it).
                    let track = editor.project.timelines[0].track(track_id).unwrap();
                    vec![Command::SetTrackLock {
                        timeline_id,
                        track_id,
                        old: (track.locked, track.sync_lock),
                        new: (track.locked, !track.sync_lock),
                    }]
                }
            }
        }

        25..=34 if !clips.is_empty() => {
            let (track_id, clip) = rng.pick(&clips).clone();
            vec![Command::RemoveClip {
                timeline_id,
                track_id,
                clip,
            }]
        }
        35..=49 if !clips.is_empty() => {
            let (from_track_id, clip) = rng.pick(&clips).clone();
            let to_track_id = *rng.pick(track_ids);
            let to_start = free_start(rng, editor, to_track_id, clip.duration_secs, Some(clip.id));
            vec![Command::MoveClip {
                timeline_id,
                clip_id: clip.id,
                from_track_id,
                to_track_id,
                from_start_secs: clip.start_secs,
                to_start_secs: to_start,
            }]
        }
        50..=59 if !clips.is_empty() => {
            let (track_id, clip) = rng.pick(&clips).clone();
            let track = editor.project.timelines[0].track(track_id).unwrap();
            let prev_end = track
                .clips
                .iter()
                .filter(|other| other.id != clip.id && other.end_secs() <= clip.start_secs)
                .map(|other| other.end_secs())
                .fold(0.0, f64::max);
            let next_start = track
                .clips
                .iter()
                .filter(|other| other.id != clip.id && other.start_secs >= clip.end_secs())
                .map(|other| other.start_secs)
                .fold(f64::INFINITY, f64::min);
            // The transition-in must still fit the trimmed clip.
            let min_duration = clip
                .p1
                .transition_in
                .map(|transition| (transition.duration_secs * 4.0).ceil() / 4.0)
                .unwrap_or(0.25)
                .max(0.25);
            let latest_start = (clip.end_secs() - min_duration).min(next_start - min_duration);
            // Neighbour times may be off the quarter grid after a
            // speed change; require an actual grid point to exist.
            let lo_step = (prev_end * 4.0).ceil() as i64;
            let hi_step = (latest_start * 4.0).floor() as i64;
            if hi_step < lo_step {
                return vec![add_clip(rng, editor)];
            }
            let start_steps = rng.range_i64(lo_step, hi_step);
            let new_start = start_steps as f64 / 4.0;
            let max_end = if next_start.is_finite() {
                next_start
            } else {
                clip.end_secs() + 4.0
            };
            let end_steps = rng.range_i64(
                ((new_start + min_duration) * 4.0).ceil() as i64,
                (max_end * 4.0).floor() as i64,
            );
            let new_duration = end_steps as f64 / 4.0 - new_start;
            vec![Command::TrimClip {
                timeline_id,
                clip_id: clip.id,
                old: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
                new: (new_start, new_duration, rng.quarters(0, 32)),
            }]
        }
        60..=67 => {
            // Split: both halves must still validate (the left
            // half keeps the transition-in, so it must stay at
            // least that long).
            let splittable: Vec<&(u64, Clip)> = clips
                .iter()
                .filter(|(_, clip)| clip.duration_secs >= 0.5)
                .collect();
            if splittable.is_empty() {
                return vec![add_clip(rng, editor)];
            }
            let (_, clip) = (*rng.pick(&splittable)).clone();
            let min_left = clip
                .p1
                .transition_in
                .map(|transition| transition.duration_secs)
                .unwrap_or(0.25)
                .max(0.25);
            let lo = clip.start_secs + min_left;
            let hi = clip.end_secs() - 0.25;
            let lo_step = (lo * 4.0).ceil() as i64;
            let hi_step = (hi * 4.0).floor() as i64;
            if hi_step < lo_step {
                return vec![add_clip(rng, editor)];
            }
            let at = rng.quarters(lo_step, hi_step);
            let command =
                Command::split_clip(&editor.project, timeline_id, clip.id, at, *next_clip_id)
                    .expect("split point chosen inside the clip");
            *next_clip_id += 1;
            vec![command]
        }
        68..=73 if !clips.is_empty() => {
            let (_, clip) = rng.pick(&clips).clone();
            vec![
                Command::ripple_delete(&editor.project, timeline_id, clip.id).expect("clip exists"),
            ]
        }
        74..=79 if !clips.is_empty() => {
            let (_, clip) = rng.pick(&clips).clone();
            vec![Command::SetOpacity {
                timeline_id,
                clip_id: clip.id,
                old_opacity: clip.opacity,
                new_opacity: *rng.pick(&[0.0, 0.2, 0.5, 0.85, 1.0]),
            }]
        }
        80..=84 => {
            let titles: Vec<&(u64, Clip)> = clips
                .iter()
                .filter(|(_, clip)| matches!(clip.kind, ClipKind::Text | ClipKind::Subtitle))
                .collect();
            if titles.is_empty() {
                return vec![add_clip(rng, editor)];
            }
            let (_, clip) = (*rng.pick(&titles)).clone();
            vec![Command::UpdateTitle {
                timeline_id,
                clip_id: clip.id,
                old_text: clip.text.clone(),
                new_text: Some(rng.pick(TEXT_POOL).to_string()),
                old_style: clip.text_style.clone(),
                new_style: rng.chance(70).then(|| random_text_style(rng)),
            }]
        }
        85..=89 if !clips.is_empty() => {
            let (_, clip) = rng.pick(&clips).clone();
            vec![Command::UpdateClipP1 {
                timeline_id,
                clip_id: clip.id,
                old: clip.p1.clone(),
                new: random_p1(rng, clip.duration_secs),
            }]
        }
        90..=92 => {
            let timeline = &editor.project.timelines[0];
            vec![Command::SetCanvas {
                timeline_id,
                old: (timeline.width, timeline.height, timeline.fps),
                new: (
                    *rng.pick(&[1920, 1080, 1280, 3840]),
                    *rng.pick(&[1080, 1920, 720, 2160]),
                    *rng.pick(&[24.0, 29.97, 30.0, 60.0]),
                ),
            }]
        }
        93..=95 => {
            // Constant-speed change preserving the source span;
            // only for clips without a speed curve, and only when
            // the resized clip still fits its gap and transition.
            let candidates: Vec<&(u64, Clip)> = clips
                .iter()
                .filter(|(_, clip)| clip.p1.keyframes.speed.is_empty())
                .collect();
            if candidates.is_empty() {
                return vec![add_clip(rng, editor)];
            }
            let (track_id, clip) = (*rng.pick(&candidates)).clone();
            let new_speed = *rng.pick(&[0.25, 0.5, 1.0, 1.5, 2.0, 4.0]);
            let new_duration = clip.duration_secs * clip.p1.speed / new_speed;
            let track = editor.project.timelines[0].track(track_id).unwrap();
            let next_start = track
                .clips
                .iter()
                .filter(|other| other.id != clip.id && other.start_secs >= clip.end_secs())
                .map(|other| other.start_secs)
                .fold(f64::INFINITY, f64::min);
            let transition_fits = clip
                .p1
                .transition_in
                .map(|transition| transition.duration_secs <= new_duration)
                .unwrap_or(true);
            if clip.start_secs + new_duration > next_start || !transition_fits {
                return vec![add_clip(rng, editor)];
            }
            let mut new_p1 = clip.p1.clone();
            new_p1.speed = new_speed;
            vec![Command::SetClipSpeed {
                timeline_id,
                clip_id: clip.id,
                old: (clip.duration_secs, clip.p1.clone()),
                new: (new_duration, new_p1),
            }]
        }
        96..=97 => {
            let media_clips: Vec<&(u64, Clip)> = clips
                .iter()
                .filter(|(_, clip)| {
                    matches!(
                        clip.kind,
                        ClipKind::Video | ClipKind::Audio | ClipKind::Image
                    )
                })
                .collect();
            if media_clips.is_empty() {
                return vec![add_clip(rng, editor)];
            }
            let (_, clip) = (*rng.pick(&media_clips)).clone();
            vec![Command::SwapClipMedia {
                timeline_id,
                clip_id: clip.id,
                old: (clip.media_id, clip.name.clone(), clip.source_in_secs),
                new: (
                    rng.chance(80).then(|| *rng.pick(media_ids)),
                    format!("swapped-{}", rng.below(1000)),
                    rng.quarters(0, 16),
                ),
            }]
        }
        // Batch: two adds on two different tracks as one undo step.
        _ => {
            let mut commands = Vec::new();
            let mut tracks = track_ids.to_vec();
            rng.shuffle(&mut tracks);
            for track_id in tracks.into_iter().take(2) {
                let duration = rng.quarters(1, 16);
                let start = free_start(rng, editor, track_id, duration, None);
                let clip = random_clip(rng, *next_clip_id, start, duration, media_ids);
                *next_clip_id += 1;
                commands.push(Command::AddClip {
                    timeline_id,
                    track_id,
                    clip,
                });
            }
            commands
        }
    }
}

/// One deliberately illegal command; must be rejected cleanly.
fn illegal_step(
    rng: &mut Rng,
    editor: &Editor,
    timeline_id: u64,
    next_clip_id: &mut u64,
) -> Command {
    let clips = all_clips(editor);
    let (track_id, clip) = rng.pick(&clips).clone();
    match rng.below(3) {
        // Overlapping add on top of an existing clip.
        0 => {
            let mut overlapping = clip.clone();
            overlapping.id = *next_clip_id;
            *next_clip_id += 1;
            Command::AddClip {
                timeline_id,
                track_id,
                clip: overlapping,
            }
        }
        1 => Command::SetOpacity {
            timeline_id,
            clip_id: clip.id,
            old_opacity: clip.opacity,
            new_opacity: 1.5,
        },
        _ => Command::MoveClip {
            timeline_id,
            clip_id: clip.id,
            from_track_id: track_id,
            to_track_id: track_id,
            from_start_secs: clip.start_secs,
            to_start_secs: -1.0,
        },
    }
}

fn run_sequence(seed: u64, with_clips: bool, literal: bool) {
    let mut rng = Rng::new(seed);
    let (mut editor, timeline_id, track_ids, media_ids) = seeded_editor(&mut rng, with_clips);
    let initial = editor.project.clone();
    let mut next_clip_id = 100_000u64;
    let mut applied_steps = 0usize;

    for step in 0..80 {
        let before = editor.project.clone();
        if rng.chance(5) && !all_clips(&editor).is_empty() {
            let command = illegal_step(&mut rng, &editor, timeline_id, &mut next_clip_id);
            let result = editor.execute(command.clone());
            assert!(
                result.is_err(),
                "seed {seed} step {step}: illegal command accepted: {command:?}"
            );
            assert_eq!(
                canonical(editor.project.clone()),
                canonical(before),
                "seed {seed} step {step}: rejected command mutated the project"
            );
            continue;
        }
        let commands = random_step(
            &mut rng,
            &editor,
            timeline_id,
            &track_ids,
            &media_ids,
            &mut next_clip_id,
        );
        editor
            .execute_batch(commands.clone())
            .unwrap_or_else(|error| {
                panic!("seed {seed} step {step}: legal command rejected: {error} ({commands:?})")
            });
        applied_steps += 1;
    }
    assert!(
        applied_steps >= 60,
        "seed {seed}: only {applied_steps} steps applied; generator is not exercising edits"
    );
    let final_state = editor.project.clone();

    // Undo everything: back to the initial project exactly.
    let mut undone = 0usize;
    while editor.undo().expect("undo must not fail") {
        undone += 1;
    }
    assert_eq!(undone, applied_steps, "seed {seed}: undo step count");
    assert!(!editor.can_undo());
    if literal {
        assert_eq!(editor.project, initial, "seed {seed}: undo-all (literal)");
    } else {
        assert_eq!(
            canonical(editor.project.clone()),
            canonical(initial.clone()),
            "seed {seed}: undo-all must restore the initial project"
        );
    }

    // Redo everything: back to the final project exactly.
    let mut redone = 0usize;
    while editor.redo().expect("redo must not fail") {
        redone += 1;
    }
    assert_eq!(redone, applied_steps, "seed {seed}: redo step count");
    assert!(!editor.can_redo());
    if literal {
        assert_eq!(
            editor.project, final_state,
            "seed {seed}: redo-all (literal)"
        );
    } else {
        assert_eq!(
            canonical(editor.project.clone()),
            canonical(final_state),
            "seed {seed}: redo-all must restore the final project"
        );
    }

    // A second full undo cycle (inverses of inverses) also lands
    // exactly on the initial project.
    while editor.undo().expect("second undo cycle") {}
    assert_eq!(
        canonical(editor.project.clone()),
        canonical(initial),
        "seed {seed}: second undo-all"
    );
}

#[test]
fn property_command_sequence_undo_redo_roundtrip() {
    for seed in 1..=40u64 {
        run_sequence(seed, true, false);
    }
}

#[test]
fn property_command_sequence_from_empty_undo_redo_literal() {
    // Starting from empty tracks, even literal Vec-order equality
    // holds after undo-all / redo-all.
    for seed in 101..=120u64 {
        run_sequence(seed, false, true);
    }
}

#[test]
fn property_project_json_roundtrip() {
    for seed in 1..=500u64 {
        let mut rng = Rng::new(seed.wrapping_mul(0xA24B_AED5));
        let project = random_project(&mut rng);
        for json in [
            serde_json::to_string(&project).expect("serialize"),
            serde_json::to_string_pretty(&project).expect("serialize pretty"),
        ] {
            let back: Project = serde_json::from_str(&json)
                .unwrap_or_else(|error| panic!("seed {seed}: reload failed: {error}\n{json}"));
            assert_eq!(
                back, project,
                "seed {seed}: JSON round-trip changed the project"
            );
        }
    }
}

#[test]
fn property_subtitle_serialize_parse_roundtrip() {
    // Text lines avoid the constructs the parser strips by design
    // (<tags>, {\an8}, &entities;) and blank lines (block split);
    // stripping is covered by unit tests. Everything else —
    // Chinese, punctuation, multi-line — must survive verbatim.
    const LINES: &[&str] = &[
        "你好，世界",
        "第二行字幕",
        "Hello, Strandcut!",
        "数字 123 与符号 #@$%",
        "a < b 比较",
        "{普通花括号}",
        "尾随标点。。。",
        "emoji 🎬 测试",
    ];
    for seed in 1..=200u64 {
        let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9));
        let mut cues = Vec::new();
        let mut cursor_ms = rng.range_i64(0, 5000);
        for _ in 0..1 + rng.below(12) {
            let duration_ms = rng.range_i64(1, 8000);
            let line_count = 1 + rng.below(3);
            let text = (0..line_count)
                .map(|_| *rng.pick(LINES))
                .collect::<Vec<_>>()
                .join("\n");
            cues.push(SubtitleCue {
                start_secs: cursor_ms as f64 / 1000.0,
                end_secs: (cursor_ms + duration_ms) as f64 / 1000.0,
                text,
            });
            cursor_ms += duration_ms + rng.range_i64(0, 5000);
        }
        for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
            let text = serialize_subtitles(&cues, format);
            let back = parse_subtitles(&text);
            assert_eq!(back.skipped, 0, "seed {seed} {format:?}: {text}");
            assert_eq!(back.cues.len(), cues.len(), "seed {seed} {format:?}");
            for (want, got) in cues.iter().zip(&back.cues) {
                // Times are millisecond-quantized on disk; the
                // generator uses exact milliseconds, so the
                // tolerance is pure float-representation slack.
                assert!(
                    (want.start_secs - got.start_secs).abs() <= 0.001,
                    "seed {seed}: start {} vs {}",
                    want.start_secs,
                    got.start_secs
                );
                assert!(
                    (want.end_secs - got.end_secs).abs() <= 0.001,
                    "seed {seed}: end {} vs {}",
                    want.end_secs,
                    got.end_secs
                );
                assert_eq!(want.text, got.text, "seed {seed} {format:?}");
            }
            // Serializing the parsed cues again is a fixed point.
            assert_eq!(
                serialize_subtitles(&back.cues, format),
                text,
                "seed {seed} {format:?}: re-serialize not idempotent"
            );
        }
    }
}

#[test]
fn property_subtitle_sub_millisecond_times_round_to_nearest_ms() {
    // Documented tolerance: SRT/WebVTT carry millisecond
    // precision, so sub-ms cue times round to the nearest ms
    // (error <= 0.5 ms) instead of surviving exactly.
    let mut rng = Rng::new(42);
    for _ in 0..200 {
        let start = rng.rounded(0.0, 3600.0) + rng.below(1000) as f64 / 1_000_000.0;
        let cue = SubtitleCue {
            start_secs: start,
            end_secs: start + 1.234_567,
            text: "容差".to_string(),
        };
        for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
            let back = parse_subtitles(&serialize_subtitles(std::slice::from_ref(&cue), format));
            assert_eq!(back.cues.len(), 1);
            assert!((back.cues[0].start_secs - cue.start_secs).abs() <= 0.000_5 + 1e-9);
            assert!((back.cues[0].end_secs - cue.end_secs).abs() <= 0.000_5 + 1e-9);
        }
    }
}

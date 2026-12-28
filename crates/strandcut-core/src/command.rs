//! The edit-command layer: every edit is a typed [`Command`] that is
//! validated before it is applied and that knows its own inverse, so
//! undo/redo, batch edits (one undo step) and future API/MCP driving
//! all share this single path (spec sections 3 and 4.8).

use crate::model::{
    validate_track_mix, Clip, ClipId, ClipKind, Marker, MediaId, Project, TextStyle, TimelineId,
    TrackId,
};

/// Mixer state triple swapped by [`Command::SetTrackMix`]:
/// (gain linear, pan -1..=1, solo).
pub type TrackMix = (f64, f64, bool);
use crate::p1::{ClipP1, SPEED_MAX, SPEED_MIN};

/// A clip's full P1 state (volume/keyframes/effects/transition),
/// the unit [`Command::UpdateClipP1`] swaps atomically.
pub type ClipP1State = ClipP1;
use crate::{CoreError, Result};

/// Placement triple used by trim commands: (start, duration, source_in).
pub type ClipPlacement = (f64, f64, f64);

/// Media-source triple swapped by [`Command::SwapClipMedia`]:
/// (media_id, clip name, source_in_secs).
pub type ClipMediaRef = (Option<MediaId>, String, f64);

/// One clip shifted by an insert/extract edit, possibly on a
/// sync-locked track other than the edit's target track.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackShift {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub from_start_secs: f64,
    pub to_start_secs: f64,
}

/// The effect of clearing a timeline range on one track
/// (overwrite / lift / extract): clips fully inside the range
/// are `removed`, clips straddling an edge are `trimmed`
/// (old, new) pairs, and a clip spanning the whole range
/// leaves its tail as an `added` split-off piece. The inverse
/// edit swaps removed/added and each trimmed pair, restoring
/// the track exactly.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RangeClear {
    pub removed: Vec<Clip>,
    pub trimmed: Vec<(Clip, Clip)>,
    pub added: Vec<Clip>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    AddClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
    },
    /// Inverse of `AddClip`; carries the full clip so undo can restore it.
    RemoveClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
    },
    /// Move a clip to a new start time and/or track (drag move in
    /// the GUI; same-track when `from_track_id == to_track_id`).
    /// Validated against the TARGET track before mutating, so an
    /// overlapping or otherwise illegal drop leaves the project
    /// unchanged and creates no undo step.
    MoveClip {
        timeline_id: TimelineId,
        clip_id: ClipId,
        from_track_id: TrackId,
        to_track_id: TrackId,
        from_start_secs: f64,
        to_start_secs: f64,
    },
    TrimClip {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old: ClipPlacement,
        new: ClipPlacement,
    },
    /// Replace `original` with its two halves `left` + `right`.
    /// Build with [`Command::split_clip`], which computes the halves.
    SplitClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        original: Clip,
        left: Clip,
        right: Clip,
    },
    /// Inverse of `SplitClip`.
    UnsplitClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        original: Clip,
        left: Clip,
        right: Clip,
    },
    /// Ripple delete: remove `clip` and shift every later clip on the
    /// SAME track left by exactly the deleted clip's duration, so
    /// pre-existing gaps after the deleted clip are preserved (only
    /// the deleted duration is closed). `shifted` records
    /// (clip_id, from_start, to_start) for each moved clip.
    /// Cross-track ripple / linked-subtitle following (spec 4.2
    /// acceptance mentions linked subtitles) is a P0 TODO: the model
    /// has no clip-linking yet, so other tracks are untouched.
    /// Build with [`Command::ripple_delete`].
    RippleDeleteClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        shifted: Vec<(ClipId, f64, f64)>,
    },
    /// Inverse of `RippleDeleteClip`: shift clips back right and
    /// restore the deleted clip, as one undo step.
    UnrippleDeleteClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        shifted: Vec<(ClipId, f64, f64)>,
    },
    /// Edit a title clip's text and/or style as one undo step.
    UpdateTitle {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old_text: Option<String>,
        new_text: Option<String>,
        old_style: Option<TextStyle>,
        new_style: Option<TextStyle>,
    },
    /// Set a clip's compositing opacity (0..=1) as one undo step.
    SetOpacity {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old_opacity: f64,
        new_opacity: f64,
    },
    /// Change the timeline canvas (width, height, fps) as one
    /// undo step. Validated with `validate_canvas` (even dims,
    /// bounded range) before mutating. Title position/font-size
    /// semantics are canvas-relative and do not change meaning:
    /// font size stays in canvas pixels, anchors stay bands.
    SetCanvas {
        timeline_id: TimelineId,
        old: (u32, u32, f64),
        new: (u32, u32, f64),
    },
    /// Replace a clip's whole P1 state (static volume, keyframe
    /// tracks, effect chain, transition-in) as one undo step.
    /// Session-level operations (add/remove/move keyframe, edit
    /// effect, set transition, volume slider) all build this by
    /// cloning the current state and mutating the clone, so every
    /// P1 edit shares validation + undo. Validated before
    /// mutating; a rejected edit creates no undo step.
    UpdateClipP1 {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old: ClipP1State,
        new: ClipP1State,
    },
    /// Set a clip's constant speed, rescaling its timeline
    /// duration so the SOURCE SPAN is preserved (2x speed =
    /// half the timeline duration, same source material).
    /// Carries (duration_secs, p1) old/new so the speed slider
    /// is one undo step; validated against neighbours (a
    /// slower clip grows and may not overlap the next clip).
    SetClipSpeed {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old: (f64, ClipP1State),
        new: (f64, ClipP1State),
    },
    /// Point a clip at a different media-library item (local-AI
    /// denoise / background removal write a NEW file and swap it
    /// in; the original file and its library entry stay put, so
    /// one undo restores the original source exactly). Only
    /// (media_id, name, source_in_secs) change: start, duration,
    /// kind, opacity and the whole P1 state (speed included) are
    /// untouched. Validated before mutating: the clip must exist,
    /// a `Some` new media_id must exist in `project.media`, and
    /// the new source_in must be finite and >= 0.
    SwapClipMedia {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old: ClipMediaRef,
        new: ClipMediaRef,
    },
    /// Set a track's visible/muted switches (track-header eye /
    /// speaker toggles in the GUI) as one undo step. The flags
    /// already existed in the model and drive compositing/mixing;
    /// this gives them the same command path as every other edit.
    SetTrackFlags {
        timeline_id: TimelineId,
        track_id: TrackId,
        old: (bool, bool),
        new: (bool, bool),
    },
    /// Add a sequence marker (study #3). Inverse is
    /// `RemoveMarker` carrying the same marker.
    AddMarker {
        timeline_id: TimelineId,
        marker: Marker,
    },
    /// Inverse of `AddMarker`; carries the full marker so undo
    /// restores it exactly (name/color/duration included).
    RemoveMarker {
        timeline_id: TimelineId,
        marker: Marker,
    },
    /// Replace a marker's fields (time/duration/name/color) as
    /// one undo step. The id never changes.
    UpdateMarker {
        timeline_id: TimelineId,
        old: Marker,
        new: Marker,
    },
    /// Ripple trim (Q/W, study #6): trim one edge of a clip to
    /// a new placement and shift every later clip on the SAME
    /// track by the same delta, closing/opening the gap exactly
    /// like ripple delete. `shifted` records
    /// (clip_id, from_start, to_start). The inverse swaps
    /// old/new and each shifted pair. Build with
    /// [`Command::ripple_trim_head`] / [`Command::ripple_trim_tail`].
    RippleTrimClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip_id: ClipId,
        old: ClipPlacement,
        new: ClipPlacement,
        shifted: Vec<(ClipId, f64, f64)>,
    },
    /// Three-point insert edit (adaptation #3): `clip` lands
    /// at its start time on the target track; every later clip
    /// on the target track — and on sync-locked tracks —
    /// shifts right by the clip's duration (`shifted`). A
    /// clip straddling the insert point is split: `split` is
    /// (original, left piece, right piece already shifted).
    /// Build with [`Command::insert_clip`].
    InsertClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        shifted: Vec<TrackShift>,
        split: Option<(Clip, Clip, Clip)>,
    },
    /// Inverse of `InsertClip`.
    UninsertClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        shifted: Vec<TrackShift>,
        split: Option<(Clip, Clip, Clip)>,
    },
    /// Three-point overwrite edit: `clip` replaces whatever
    /// occupied its range on the target track (`clear` records
    /// removed/trimmed/split-off clips for the inverse).
    /// Nothing else moves. Build with
    /// [`Command::overwrite_clip`].
    OverwriteClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        clear: RangeClear,
    },
    /// Inverse of `OverwriteClip`.
    UnoverwriteClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        clear: RangeClear,
    },
    /// Lift a range off the target track, leaving a gap
    /// (nothing shifts). Build with [`Command::lift_range`].
    LiftRange {
        timeline_id: TimelineId,
        track_id: TrackId,
        clear: RangeClear,
    },
    /// Inverse of `LiftRange`.
    UnliftRange {
        timeline_id: TimelineId,
        track_id: TrackId,
        clear: RangeClear,
    },
    /// Extract a range from the target track and close the
    /// gap: later clips on the target track — and on
    /// sync-locked tracks — shift left by the range duration
    /// (`shifted`). Build with [`Command::extract_range`].
    ExtractRange {
        timeline_id: TimelineId,
        track_id: TrackId,
        clear: RangeClear,
        shifted: Vec<TrackShift>,
    },
    /// Inverse of `ExtractRange`.
    UnextractRange {
        timeline_id: TimelineId,
        track_id: TrackId,
        clear: RangeClear,
        shifted: Vec<TrackShift>,
    },
    /// Rolling edit (adaptation #4): the edit point between
    /// two adjacent clips moves; the left clip's tail and the
    /// right clip's head (start + source_in) move together,
    /// total duration unchanged. `old`/`new` are
    /// (left placement, right placement). Build with
    /// [`Command::roll_edit`].
    RollEdit {
        timeline_id: TimelineId,
        track_id: TrackId,
        left_clip_id: ClipId,
        right_clip_id: ClipId,
        old: (ClipPlacement, ClipPlacement),
        new: (ClipPlacement, ClipPlacement),
    },
    /// Slip edit: a clip's source window moves inside the
    /// source media; timeline placement is unchanged. Build
    /// with [`Command::slip_clip`].
    SlipClip {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old_source_in_secs: f64,
        new_source_in_secs: f64,
    },
    /// Slide edit: a clip moves along the track while its
    /// adjacent neighbours' facing edges follow (previous
    /// tail, next head), so no gap or overlap opens.
    /// `changes` is (clip_id, old placement, new placement)
    /// for previous / clip / next. Build with
    /// [`Command::slide_clip`].
    SlideClip {
        timeline_id: TimelineId,
        track_id: TrackId,
        changes: Vec<(ClipId, ClipPlacement, ClipPlacement)>,
    },
    /// Rate-stretch edit: the clip's timeline duration
    /// changes and its constant speed rescales so the source
    /// span is preserved (speed curve cleared, like the speed
    /// slider). Carries (duration, p1) old/new like
    /// `SetClipSpeed` but labels as its own edit. Build with
    /// [`Command::rate_stretch_clip`].
    RateStretchClip {
        timeline_id: TimelineId,
        clip_id: ClipId,
        old: (f64, ClipP1State),
        new: (f64, ClipP1State),
    },
    /// Set a track's locked / sync-lock switches (track
    /// header icons) as one undo step. This command itself is
    /// always allowed on a locked track (it is how you
    /// unlock); every clip edit on a locked track is rejected
    /// with [`CoreError::TrackLocked`].
    SetTrackLock {
        timeline_id: TimelineId,
        track_id: TrackId,
        old: (bool, bool),
        new: (bool, bool),
    },
    /// Set a track's mixer state (gain/pan/solo, adaptation
    /// #10) as one undo step. Like the visible/muted flags
    /// this is a view/mix switch, not a clip edit, so it is
    /// allowed on a locked track. Validated before mutating.
    SetTrackMix {
        timeline_id: TimelineId,
        track_id: TrackId,
        old: TrackMix,
        new: TrackMix,
    },
}

impl Command {
    /// Build a split of the clip under `at_secs` (timeline time). The
    /// right half gets `new_clip_id` and its `source_in_secs` advances
    /// by the left half's duration, keeping both halves in sync with
    /// the source. Total duration is preserved exactly.
    pub fn split_clip(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        at_secs: f64,
        new_clip_id: ClipId,
    ) -> Result<Command> {
        let timeline = project.timeline(timeline_id)?;
        let (track_id, clip) = timeline.find_clip(clip_id)?;
        if at_secs <= clip.start_secs || at_secs >= clip.end_secs() {
            return Err(CoreError::Invalid(format!(
                "split point {at_secs} is outside clip {clip_id} ({}..{})",
                clip.start_secs,
                clip.end_secs()
            )));
        }
        let left_duration = at_secs - clip.start_secs;
        let mut left = clip.clone();
        left.duration_secs = left_duration;
        let mut right = clip.clone();
        right.id = new_clip_id;
        right.start_secs = at_secs;
        right.duration_secs = clip.duration_secs - left_duration;
        // Source continuity under speed: the right half starts
        // where the left half's SOURCE consumption ended (the
        // speed integral), not left_duration timeline seconds.
        right.source_in_secs = clip.source_in_secs
            + clip
                .p1
                .source_offset_at_fraction(clip.duration_secs, left_duration / clip.duration_secs);
        // Keyframes are clip fractions: remap into each half with
        // the split-point value pinned on both sides (continuous
        // animation). Effects/volume copy to both halves. The
        // transition-in stays with the left half (it belongs to
        // the seam before the original clip); the new seam gets
        // no transition.
        let (left_keyframes, right_keyframes) = clip
            .p1
            .keyframes
            .split_at(left_duration / clip.duration_secs);
        left.p1.keyframes = left_keyframes;
        right.p1.keyframes = right_keyframes;
        right.p1.transition_in = None;
        Ok(Command::SplitClip {
            timeline_id,
            track_id,
            original: clip.clone(),
            left,
            right,
        })
    }

    /// Build a ripple delete of `clip_id`: the clip is removed and
    /// every clip starting at or after its end on the same track
    /// shifts left by exactly its duration.
    pub fn ripple_delete(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
    ) -> Result<Command> {
        let timeline = project.timeline(timeline_id)?;
        let (track_id, clip) = timeline.find_clip(clip_id)?;
        let track = timeline.track(track_id)?;
        let shifted = track
            .clips
            .iter()
            .filter(|c| c.id != clip_id && c.start_secs >= clip.end_secs())
            .map(|c| (c.id, c.start_secs, c.start_secs - clip.duration_secs))
            .collect();
        Ok(Command::RippleDeleteClip {
            timeline_id,
            track_id,
            clip: clip.clone(),
            shifted,
        })
    }

    /// Build a Q ripple trim: the material before `to_secs`
    /// (strictly inside the clip) is removed from the sequence:
    /// source_in advances by the speed-integral offset, the
    /// clip keeps its timeline start with a shorter duration,
    /// and later clips on the same track shift left by the
    /// trimmed amount, closing the gap.
    pub fn ripple_trim_head(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        to_secs: f64,
    ) -> Result<Command> {
        let timeline = project.timeline(timeline_id)?;
        let (track_id, clip) = timeline.find_clip(clip_id)?;
        if to_secs <= clip.start_secs || to_secs >= clip.end_secs() {
            return Err(CoreError::Invalid(format!(
                "ripple trim head {to_secs} is outside clip {clip_id} ({}..{})",
                clip.start_secs,
                clip.end_secs()
            )));
        }
        let delta = to_secs - clip.start_secs;
        let new = (
            clip.start_secs,
            clip.duration_secs - delta,
            clip.source_in_secs
                + clip
                    .p1
                    .source_offset_at_fraction(clip.duration_secs, delta / clip.duration_secs),
        );
        Ok(Self::ripple_trim(
            project,
            timeline_id,
            track_id,
            clip,
            new,
            -delta,
        ))
    }

    /// Build a W ripple trim: the clip tail moves to `to_secs`
    /// (strictly inside the clip) and later clips on the same
    /// track shift left by the trimmed amount.
    pub fn ripple_trim_tail(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        to_secs: f64,
    ) -> Result<Command> {
        let timeline = project.timeline(timeline_id)?;
        let (track_id, clip) = timeline.find_clip(clip_id)?;
        if to_secs <= clip.start_secs || to_secs >= clip.end_secs() {
            return Err(CoreError::Invalid(format!(
                "ripple trim tail {to_secs} is outside clip {clip_id} ({}..{})",
                clip.start_secs,
                clip.end_secs()
            )));
        }
        let delta = clip.end_secs() - to_secs;
        let new = (
            clip.start_secs,
            to_secs - clip.start_secs,
            clip.source_in_secs,
        );
        Ok(Self::ripple_trim(
            project,
            timeline_id,
            track_id,
            clip,
            new,
            -delta,
        ))
    }

    fn ripple_trim(
        project: &Project,
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: &Clip,
        new: ClipPlacement,
        shift: f64,
    ) -> Command {
        let track = project
            .timeline(timeline_id)
            .and_then(|t| t.track(track_id))
            .expect("clip located by caller");
        let shifted = track
            .clips
            .iter()
            .filter(|c| c.id != clip.id && c.start_secs >= clip.end_secs())
            .map(|c| (c.id, c.start_secs, c.start_secs + shift))
            .collect();
        Command::RippleTrimClip {
            timeline_id,
            track_id,
            clip_id: clip.id,
            old: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
            new,
            shifted,
        }
    }

    /// Build a three-point insert edit: `clip` (its
    /// `start_secs` is the insert point, typically the
    /// playhead) lands on `track_id`; later clips on the
    /// target and sync-locked tracks shift right by its
    /// duration; a straddling clip splits, its right piece
    /// taking `split_clip_id`. Locked tracks are rejected at
    /// apply time, not here, so the builder stays a pure
    /// computation over the project.
    pub fn insert_clip(
        project: &Project,
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        split_clip_id: ClipId,
    ) -> Result<Command> {
        clip.validate()?;
        let timeline = project.timeline(timeline_id)?;
        let target = timeline.track(track_id)?;
        if target.clips.iter().any(|c| c.id == clip.id) {
            return Err(CoreError::Invalid(format!(
                "clip {} already exists on track {track_id}",
                clip.id
            )));
        }
        let at = clip.start_secs;
        let delta = clip.duration_secs;
        let mut split = None;
        for existing in target.clips_sorted() {
            if existing.start_secs < at && at < existing.end_secs() {
                if split_clip_id == clip.id || target.clips.iter().any(|c| c.id == split_clip_id) {
                    return Err(CoreError::Invalid(format!(
                        "split clip id {split_clip_id} already in use on track {track_id}"
                    )));
                }
                let mut left = existing.clone();
                left.duration_secs = at - existing.start_secs;
                let mut right = existing.clone();
                right.id = split_clip_id;
                right.start_secs = at + delta;
                right.duration_secs = existing.end_secs() - at;
                right.source_in_secs = existing.source_time_at(at);
                right.p1.transition_in = None;
                split = Some((existing.clone(), left, right));
            }
        }
        let mut shifted = Vec::new();
        for track in &timeline.tracks {
            if track.id != track_id && !track.sync_lock {
                continue;
            }
            for existing in &track.clips {
                if existing.start_secs >= at {
                    shifted.push(TrackShift {
                        track_id: track.id,
                        clip_id: existing.id,
                        from_start_secs: existing.start_secs,
                        to_start_secs: existing.start_secs + delta,
                    });
                }
            }
        }
        Ok(Command::InsertClip {
            timeline_id,
            track_id,
            clip,
            shifted,
            split,
        })
    }

    /// Build a three-point overwrite edit: `clip` replaces
    /// its range on `track_id`. A clip spanning the whole
    /// range leaves a split-off tail taking `split_clip_id`.
    pub fn overwrite_clip(
        project: &Project,
        timeline_id: TimelineId,
        track_id: TrackId,
        clip: Clip,
        split_clip_id: ClipId,
    ) -> Result<Command> {
        clip.validate()?;
        let timeline = project.timeline(timeline_id)?;
        let target = timeline.track(track_id)?;
        if target.clips.iter().any(|c| c.id == clip.id) {
            return Err(CoreError::Invalid(format!(
                "clip {} already exists on track {track_id}",
                clip.id
            )));
        }
        let clear = range_clear(target, clip.start_secs, clip.end_secs(), split_clip_id)?;
        Ok(Command::OverwriteClip {
            timeline_id,
            track_id,
            clip,
            clear,
        })
    }

    /// Build a lift of `[start_secs, end_secs)` off
    /// `track_id`, leaving a gap.
    pub fn lift_range(
        project: &Project,
        timeline_id: TimelineId,
        track_id: TrackId,
        start_secs: f64,
        end_secs: f64,
        split_clip_id: ClipId,
    ) -> Result<Command> {
        validate_range(start_secs, end_secs)?;
        let timeline = project.timeline(timeline_id)?;
        let target = timeline.track(track_id)?;
        let clear = range_clear(target, start_secs, end_secs, split_clip_id)?;
        Ok(Command::LiftRange {
            timeline_id,
            track_id,
            clear,
        })
    }

    /// Build an extract of `[start_secs, end_secs)` from
    /// `track_id`, closing the gap on the target and
    /// sync-locked tracks.
    pub fn extract_range(
        project: &Project,
        timeline_id: TimelineId,
        track_id: TrackId,
        start_secs: f64,
        end_secs: f64,
        split_clip_id: ClipId,
    ) -> Result<Command> {
        validate_range(start_secs, end_secs)?;
        let timeline = project.timeline(timeline_id)?;
        let target = timeline.track(track_id)?;
        let mut clear = range_clear(target, start_secs, end_secs, split_clip_id)?;
        let delta = end_secs - start_secs;
        // Pieces starting at the range end — the split-off
        // tail of a spanning clip and head-trimmed clips —
        // move to the range start when the gap closes, flush
        // against the trimmed left piece.
        for piece in &mut clear.added {
            piece.start_secs -= delta;
        }
        for (_, trimmed) in &mut clear.trimmed {
            if (trimmed.start_secs - end_secs).abs() <= 1e-9 {
                trimmed.start_secs -= delta;
            }
        }
        let mut shifted = Vec::new();
        for track in &timeline.tracks {
            if track.id != track_id && !track.sync_lock {
                continue;
            }
            for existing in &track.clips {
                if existing.start_secs >= end_secs {
                    shifted.push(TrackShift {
                        track_id: track.id,
                        clip_id: existing.id,
                        from_start_secs: existing.start_secs,
                        to_start_secs: existing.start_secs - delta,
                    });
                }
            }
        }
        Ok(Command::ExtractRange {
            timeline_id,
            track_id,
            clear,
            shifted,
        })
    }

    /// Build a rolling edit: move the edit point after
    /// `left_clip_id` by `delta_secs` (positive = later).
    /// Requires an adjacent right neighbour; source limits
    /// are checked when the media duration is known.
    pub fn roll_edit(
        project: &Project,
        timeline_id: TimelineId,
        left_clip_id: ClipId,
        delta_secs: f64,
    ) -> Result<Command> {
        if !delta_secs.is_finite() {
            return Err(CoreError::Invalid("roll delta must be finite".into()));
        }
        let timeline = project.timeline(timeline_id)?;
        let (track_id, left) = timeline.find_clip(left_clip_id)?;
        let track = timeline.track(track_id)?;
        let right = track
            .clips
            .iter()
            .find(|c| (c.start_secs - left.end_secs()).abs() <= 1e-9)
            .ok_or_else(|| {
                CoreError::Invalid(format!(
                    "roll needs an adjacent clip after clip {left_clip_id}"
                ))
            })?
            .clone();
        let left = left.clone();
        let new_left_duration = left.duration_secs + delta_secs;
        let new_right_duration = right.duration_secs - delta_secs;
        if new_left_duration <= 0.0 || new_right_duration <= 0.0 {
            return Err(CoreError::Invalid(format!(
                "roll by {delta_secs}s would erase a clip (left {}s, right {}s)",
                left.duration_secs, right.duration_secs
            )));
        }
        let new_right_source_in = right.source_time_at(right.start_secs + delta_secs);
        if new_right_source_in < -1e-9 {
            return Err(CoreError::Invalid(format!(
                "roll by {delta_secs}s runs past the head of clip {}'s source",
                right.id
            )));
        }
        check_source_end(project, &left, left.end_secs() + delta_secs)?;
        Ok(Command::RollEdit {
            timeline_id,
            track_id,
            left_clip_id: left.id,
            right_clip_id: right.id,
            old: (
                (left.start_secs, left.duration_secs, left.source_in_secs),
                (right.start_secs, right.duration_secs, right.source_in_secs),
            ),
            new: (
                (left.start_secs, new_left_duration, left.source_in_secs),
                (
                    right.start_secs + delta_secs,
                    new_right_duration,
                    new_right_source_in.max(0.0),
                ),
            ),
        })
    }

    /// Build a slip edit: move `clip_id`'s source window by
    /// `delta_source_secs` (positive = later material).
    pub fn slip_clip(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        delta_source_secs: f64,
    ) -> Result<Command> {
        if !delta_source_secs.is_finite() {
            return Err(CoreError::Invalid("slip delta must be finite".into()));
        }
        let timeline = project.timeline(timeline_id)?;
        let (_, clip) = timeline.find_clip(clip_id)?;
        if clip.kind != ClipKind::Video && clip.kind != ClipKind::Audio {
            return Err(CoreError::Invalid(
                "slip applies to video/audio clips".into(),
            ));
        }
        let new_source_in = clip.source_in_secs + delta_source_secs;
        if new_source_in < -1e-9 {
            return Err(CoreError::Invalid(format!(
                "slip by {delta_source_secs}s runs past the head of the source"
            )));
        }
        let new_source_in = new_source_in.max(0.0);
        if let Some(duration) = media_duration(project, clip) {
            if new_source_in + clip.source_span_secs() > duration + 1e-9 {
                return Err(CoreError::Invalid(format!(
                    "slip by {delta_source_secs}s runs past the end of the source ({duration}s)"
                )));
            }
        }
        Ok(Command::SlipClip {
            timeline_id,
            clip_id,
            old_source_in_secs: clip.source_in_secs,
            new_source_in_secs: new_source_in,
        })
    }

    /// Build a slide edit: move `clip_id` by `delta_secs`
    /// while its adjacent neighbours' facing edges follow.
    /// Requires both neighbours, flush against the clip.
    pub fn slide_clip(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        delta_secs: f64,
    ) -> Result<Command> {
        if !delta_secs.is_finite() {
            return Err(CoreError::Invalid("slide delta must be finite".into()));
        }
        let timeline = project.timeline(timeline_id)?;
        let (track_id, clip) = timeline.find_clip(clip_id)?;
        let track = timeline.track(track_id)?;
        let prev = track
            .clips
            .iter()
            .find(|c| (c.end_secs() - clip.start_secs).abs() <= 1e-9)
            .cloned()
            .ok_or_else(|| {
                CoreError::Invalid(format!(
                    "slide needs an adjacent clip before clip {clip_id}"
                ))
            })?;
        let next = track
            .clips
            .iter()
            .find(|c| (c.start_secs - clip.end_secs()).abs() <= 1e-9)
            .cloned()
            .ok_or_else(|| {
                CoreError::Invalid(format!("slide needs an adjacent clip after clip {clip_id}"))
            })?;
        let clip = clip.clone();
        let new_prev_duration = prev.duration_secs + delta_secs;
        let new_next_duration = next.duration_secs - delta_secs;
        if new_prev_duration <= 0.0 || new_next_duration <= 0.0 {
            return Err(CoreError::Invalid(format!(
                "slide by {delta_secs}s would erase a neighbour (prev {}s, next {}s)",
                prev.duration_secs, next.duration_secs
            )));
        }
        let new_next_source_in = next.source_time_at(next.start_secs + delta_secs);
        if new_next_source_in < -1e-9 {
            return Err(CoreError::Invalid(format!(
                "slide by {delta_secs}s runs past the head of clip {}'s source",
                next.id
            )));
        }
        check_source_end(project, &prev, prev.end_secs() + delta_secs)?;
        let placement = |c: &Clip| (c.start_secs, c.duration_secs, c.source_in_secs);
        Ok(Command::SlideClip {
            timeline_id,
            track_id,
            changes: vec![
                (
                    prev.id,
                    placement(&prev),
                    (prev.start_secs, new_prev_duration, prev.source_in_secs),
                ),
                (
                    clip.id,
                    placement(&clip),
                    (
                        clip.start_secs + delta_secs,
                        clip.duration_secs,
                        clip.source_in_secs,
                    ),
                ),
                (
                    next.id,
                    placement(&next),
                    (
                        next.start_secs + delta_secs,
                        new_next_duration,
                        new_next_source_in.max(0.0),
                    ),
                ),
            ],
        })
    }

    /// Build a rate-stretch edit: `clip_id` takes
    /// `new_duration_secs` on the timeline, constant speed
    /// rescaled to preserve the source span. Rejected when
    /// the implied speed leaves the supported range (the
    /// apply step additionally rejects overlapping the next
    /// clip, so stretching slower into a neighbour fails
    /// explicitly instead of silently rippling).
    pub fn rate_stretch_clip(
        project: &Project,
        timeline_id: TimelineId,
        clip_id: ClipId,
        new_duration_secs: f64,
    ) -> Result<Command> {
        if !new_duration_secs.is_finite() || new_duration_secs <= 0.0 {
            return Err(CoreError::Invalid(format!(
                "rate-stretch duration {new_duration_secs} must be finite and > 0"
            )));
        }
        let timeline = project.timeline(timeline_id)?;
        let (_, clip) = timeline.find_clip(clip_id)?;
        if clip.kind != ClipKind::Video && clip.kind != ClipKind::Audio {
            return Err(CoreError::Invalid(
                "rate stretch applies to video/audio clips".into(),
            ));
        }
        let speed = clip.source_span_secs() / new_duration_secs;
        if !(SPEED_MIN..=SPEED_MAX).contains(&speed) {
            return Err(CoreError::Invalid(format!(
                "rate stretch to {new_duration_secs}s needs {speed:.2}x speed, outside {SPEED_MIN}..={SPEED_MAX}"
            )));
        }
        let mut new_state = clip.p1.clone();
        new_state.speed = speed;
        new_state.keyframes.speed.clear();
        Ok(Command::RateStretchClip {
            timeline_id,
            clip_id,
            old: (clip.duration_secs, clip.p1.clone()),
            new: (new_duration_secs, new_state),
        })
    }

    /// Stable history label key for this command (study #7).
    /// The GUI localizes the key; core stays language-free.
    /// Inverse commands label as the edit they represent when
    /// executed directly (e.g. a user-driven remove), while the
    /// Editor records the label of the originally executed step
    /// so undo/redo entries keep the original edit's name.
    pub fn label(&self) -> &'static str {
        match self {
            Command::AddClip { .. } => "add_clip",
            Command::RemoveClip { .. } => "delete_clip",
            Command::MoveClip { .. } => "move_clip",
            Command::TrimClip { .. } => "trim_clip",
            Command::SplitClip { .. } => "split_clip",
            Command::UnsplitClip { .. } => "split_clip",
            Command::RippleDeleteClip { .. } => "ripple_delete_clip",
            Command::UnrippleDeleteClip { .. } => "ripple_delete_clip",
            Command::UpdateTitle { .. } => "update_title",
            Command::SetOpacity { .. } => "set_opacity",
            Command::SetCanvas { .. } => "set_canvas",
            Command::UpdateClipP1 { .. } => "update_clip_properties",
            Command::SetClipSpeed { .. } => "set_clip_speed",
            Command::SwapClipMedia { .. } => "swap_clip_media",
            Command::SetTrackFlags { .. } => "set_track_flags",
            Command::AddMarker { .. } => "add_marker",
            Command::RemoveMarker { .. } => "delete_marker",
            Command::UpdateMarker { .. } => "update_marker",
            Command::RippleTrimClip { .. } => "ripple_trim_clip",
            Command::InsertClip { .. } | Command::UninsertClip { .. } => "insert_clip",
            Command::OverwriteClip { .. } | Command::UnoverwriteClip { .. } => "overwrite_clip",
            Command::LiftRange { .. } | Command::UnliftRange { .. } => "lift_range",
            Command::ExtractRange { .. } | Command::UnextractRange { .. } => "extract_range",
            Command::RollEdit { .. } => "roll_edit",
            Command::SlipClip { .. } => "slip_clip",
            Command::SlideClip { .. } => "slide_clip",
            Command::RateStretchClip { .. } => "rate_stretch_clip",
            Command::SetTrackLock { .. } => "set_track_lock",
            Command::SetTrackMix { .. } => "set_track_mix",
        }
    }

    /// Apply the command, returning its inverse for the undo stack.
    /// On error the project is left unchanged.
    pub fn apply(&self, project: &mut Project) -> Result<Command> {
        match self {
            Command::AddClip {
                timeline_id,
                track_id,
                clip,
            } => {
                ensure_track_unlocked(project, *timeline_id, *track_id)?;
                let track = project.timeline_mut(*timeline_id)?.track_mut(*track_id)?;
                if track.clips.iter().any(|c| c.id == clip.id) {
                    return Err(CoreError::Invalid(format!(
                        "clip {} already exists on track {track_id}",
                        clip.id
                    )));
                }
                track.check_no_overlap(clip)?;
                track.clips.push(clip.clone());
                Ok(Command::RemoveClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                })
            }
            Command::RemoveClip {
                timeline_id,
                track_id,
                clip,
            } => {
                ensure_track_unlocked(project, *timeline_id, *track_id)?;
                let track = project.timeline_mut(*timeline_id)?.track_mut(*track_id)?;
                let pos = track
                    .clips
                    .iter()
                    .position(|c| c.id == clip.id)
                    .ok_or(CoreError::ClipNotFound(clip.id))?;
                let removed = track.clips.remove(pos);
                Ok(Command::AddClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: removed,
                })
            }
            Command::MoveClip {
                timeline_id,
                clip_id,
                from_track_id,
                to_track_id,
                from_start_secs,
                to_start_secs,
            } => {
                let timeline = project.timeline_mut(*timeline_id)?;
                let (actual_track_id, current) = timeline.find_clip(*clip_id)?;
                if actual_track_id != *from_track_id {
                    return Err(CoreError::Invalid(format!(
                        "move state stale: clip {clip_id} is on track {actual_track_id}, expected {from_track_id}"
                    )));
                }
                for locked_check in [*from_track_id, *to_track_id] {
                    if timeline.track(locked_check)?.locked {
                        return Err(CoreError::TrackLocked(locked_check));
                    }
                }
                // Validate the moved clip against the target track
                // (excluding itself) before mutating anything.
                let mut moved = current.clone();
                moved.start_secs = *to_start_secs;
                moved.validate()?;
                let target = timeline.track(*to_track_id)?;
                if target
                    .clips
                    .iter()
                    .any(|other| other.id != *clip_id && moved.overlaps(other))
                {
                    return Err(CoreError::Overlap {
                        track_id: *to_track_id,
                        clip_id: *clip_id,
                    });
                }
                if from_track_id == to_track_id {
                    let track = timeline.track_mut(*to_track_id)?;
                    let slot = track
                        .clips
                        .iter_mut()
                        .find(|c| c.id == *clip_id)
                        .expect("clip located above");
                    slot.start_secs = *to_start_secs;
                } else {
                    let source = timeline.track_mut(*from_track_id)?;
                    let pos = source
                        .clips
                        .iter()
                        .position(|c| c.id == *clip_id)
                        .expect("clip located above");
                    let mut clip = source.clips.remove(pos);
                    clip.start_secs = *to_start_secs;
                    timeline.track_mut(*to_track_id)?.clips.push(clip);
                }
                Ok(Command::MoveClip {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    from_track_id: *to_track_id,
                    to_track_id: *from_track_id,
                    from_start_secs: *to_start_secs,
                    to_start_secs: *from_start_secs,
                })
            }
            Command::TrimClip {
                timeline_id,
                clip_id,
                old,
                new,
            } => {
                ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, current) = timeline.find_clip(*clip_id)?;
                let mut trimmed = current.clone();
                trimmed.start_secs = new.0;
                trimmed.duration_secs = new.1;
                trimmed.source_in_secs = new.2;
                let track = timeline.track_mut(track_id)?;
                track.check_no_overlap(&trimmed)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.start_secs = new.0;
                slot.duration_secs = new.1;
                slot.source_in_secs = new.2;
                Ok(Command::TrimClip {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old: *new,
                    new: *old,
                })
            }
            Command::SplitClip {
                timeline_id,
                track_id,
                original,
                left,
                right,
            } => {
                ensure_track_unlocked(project, *timeline_id, *track_id)?;
                let track = project.timeline_mut(*timeline_id)?.track_mut(*track_id)?;
                let pos = track
                    .clips
                    .iter()
                    .position(|c| c.id == original.id)
                    .ok_or(CoreError::ClipNotFound(original.id))?;
                // Validate both halves against the rest of the track
                // before mutating anything.
                let rest: Vec<Clip> = track
                    .clips
                    .iter()
                    .filter(|c| c.id != original.id)
                    .cloned()
                    .collect();
                if left.id == right.id {
                    return Err(CoreError::Invalid(format!(
                        "split halves share clip id {}",
                        left.id
                    )));
                }
                for half in [left, right] {
                    half.validate()?;
                    // A stale next_id (hand-edited project) must not
                    // mint a duplicate clip id, same as AddClip.
                    if rest.iter().any(|c| c.id == half.id) {
                        return Err(CoreError::Invalid(format!(
                            "clip {} already exists on track {track_id}",
                            half.id
                        )));
                    }
                    if rest.iter().any(|c| half.overlaps(c)) {
                        return Err(CoreError::Overlap {
                            track_id: *track_id,
                            clip_id: half.id,
                        });
                    }
                }
                track.clips.remove(pos);
                track.clips.push(left.clone());
                track.clips.push(right.clone());
                Ok(Command::UnsplitClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    original: original.clone(),
                    left: left.clone(),
                    right: right.clone(),
                })
            }
            Command::UnsplitClip {
                timeline_id,
                track_id,
                original,
                left,
                right,
            } => {
                ensure_track_unlocked(project, *timeline_id, *track_id)?;
                let track = project.timeline_mut(*timeline_id)?.track_mut(*track_id)?;
                if !track.clips.iter().any(|c| c.id == left.id)
                    || !track.clips.iter().any(|c| c.id == right.id)
                {
                    return Err(CoreError::Invalid(
                        "unsplit halves are not both on the track".into(),
                    ));
                }
                track.clips.retain(|c| c.id != left.id && c.id != right.id);
                track.clips.push(original.clone());
                Ok(Command::SplitClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    original: original.clone(),
                    left: left.clone(),
                    right: right.clone(),
                })
            }
            Command::RippleDeleteClip {
                timeline_id,
                track_id,
                clip,
                shifted,
            } => {
                apply_ripple(project, *timeline_id, *track_id, clip, shifted, true)?;
                Ok(Command::UnrippleDeleteClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    shifted: shifted.clone(),
                })
            }
            Command::UnrippleDeleteClip {
                timeline_id,
                track_id,
                clip,
                shifted,
            } => {
                apply_ripple(project, *timeline_id, *track_id, clip, shifted, false)?;
                Ok(Command::RippleDeleteClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    shifted: shifted.clone(),
                })
            }
            Command::UpdateTitle {
                timeline_id,
                clip_id,
                old_text,
                new_text,
                old_style,
                new_style,
            } => {
                ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, current) = timeline.find_clip(*clip_id)?;
                if current.kind != ClipKind::Text && current.kind != ClipKind::Subtitle {
                    return Err(CoreError::Invalid(format!(
                        "clip {clip_id} is not a title clip"
                    )));
                }
                if let Some(style) = new_style {
                    style.validate()?;
                }
                let track = timeline.track_mut(track_id)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.text = new_text.clone();
                slot.text_style = new_style.clone();
                // Keep the timeline label in sync with the title text.
                if let Some(text) = new_text {
                    let first_line = text.lines().next().unwrap_or("").trim();
                    if !first_line.is_empty() {
                        slot.name = first_line.chars().take(40).collect();
                    }
                }
                Ok(Command::UpdateTitle {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old_text: new_text.clone(),
                    new_text: old_text.clone(),
                    old_style: new_style.clone(),
                    new_style: old_style.clone(),
                })
            }
            Command::SetOpacity {
                timeline_id,
                clip_id,
                old_opacity,
                new_opacity,
            } => {
                if !new_opacity.is_finite() || !(0.0..=1.0).contains(new_opacity) {
                    return Err(CoreError::Invalid(format!(
                        "opacity {new_opacity} out of range 0..=1"
                    )));
                }
                let track_id = ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(track_id)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.opacity = *new_opacity;
                Ok(Command::SetOpacity {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old_opacity: *new_opacity,
                    new_opacity: *old_opacity,
                })
            }
            Command::SetCanvas {
                timeline_id,
                old,
                new,
            } => {
                crate::model::validate_canvas(new.0, new.1, new.2)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                timeline.width = new.0;
                timeline.height = new.1;
                timeline.fps = new.2;
                Ok(Command::SetCanvas {
                    timeline_id: *timeline_id,
                    old: *new,
                    new: *old,
                })
            }
            Command::UpdateClipP1 {
                timeline_id,
                clip_id,
                old,
                new,
            } => {
                ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, current) = timeline.find_clip(*clip_id)?;
                new.validate(current.duration_secs)?;
                let track = timeline.track_mut(track_id)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.p1 = new.clone();
                Ok(Command::UpdateClipP1 {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old: new.clone(),
                    new: old.clone(),
                })
            }
            Command::SetClipSpeed {
                timeline_id,
                clip_id,
                old,
                new,
            } => {
                ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, current) = timeline.find_clip(*clip_id)?;
                new.1.validate(new.0)?;
                let mut resized = current.clone();
                resized.duration_secs = new.0;
                resized.p1 = new.1.clone();
                let track = timeline.track_mut(track_id)?;
                track.check_no_overlap(&resized)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.duration_secs = new.0;
                slot.p1 = new.1.clone();
                Ok(Command::SetClipSpeed {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old: new.clone(),
                    new: old.clone(),
                })
            }
            Command::SwapClipMedia {
                timeline_id,
                clip_id,
                old,
                new,
            } => {
                // Validate everything before mutating, so a
                // rejected swap leaves the project unchanged and
                // creates no undo step.
                if !new.2.is_finite() || new.2 < 0.0 {
                    return Err(CoreError::Invalid(format!(
                        "clip {clip_id} source_in must be finite and >= 0"
                    )));
                }
                if let Some(media_id) = new.0 {
                    project.media_item(media_id)?;
                }
                let track_id = ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(track_id)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.media_id = new.0;
                slot.name = new.1.clone();
                slot.source_in_secs = new.2;
                Ok(Command::SwapClipMedia {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old: new.clone(),
                    new: old.clone(),
                })
            }
            Command::SetTrackFlags {
                timeline_id,
                track_id,
                old,
                new,
            } => {
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(*track_id)?;
                track.visible = new.0;
                track.muted = new.1;
                Ok(Command::SetTrackFlags {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    old: *new,
                    new: *old,
                })
            }
            Command::AddMarker {
                timeline_id,
                marker,
            } => {
                marker.validate()?;
                let timeline = project.timeline_mut(*timeline_id)?;
                if timeline.markers.iter().any(|m| m.id == marker.id) {
                    return Err(CoreError::Invalid(format!(
                        "marker {} already exists on timeline {timeline_id}",
                        marker.id
                    )));
                }
                timeline.markers.push(marker.clone());
                Ok(Command::RemoveMarker {
                    timeline_id: *timeline_id,
                    marker: marker.clone(),
                })
            }
            Command::RemoveMarker {
                timeline_id,
                marker,
            } => {
                let timeline = project.timeline_mut(*timeline_id)?;
                let pos = timeline
                    .markers
                    .iter()
                    .position(|m| m.id == marker.id)
                    .ok_or(CoreError::MarkerNotFound(marker.id))?;
                let removed = timeline.markers.remove(pos);
                Ok(Command::AddMarker {
                    timeline_id: *timeline_id,
                    marker: removed,
                })
            }
            Command::UpdateMarker {
                timeline_id,
                old,
                new,
            } => {
                if old.id != new.id {
                    return Err(CoreError::Invalid(format!(
                        "marker update changes id {} -> {}",
                        old.id, new.id
                    )));
                }
                new.validate()?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let slot = timeline
                    .markers
                    .iter_mut()
                    .find(|m| m.id == new.id)
                    .ok_or(CoreError::MarkerNotFound(new.id))?;
                *slot = new.clone();
                Ok(Command::UpdateMarker {
                    timeline_id: *timeline_id,
                    old: new.clone(),
                    new: old.clone(),
                })
            }
            Command::RippleTrimClip {
                timeline_id,
                track_id,
                clip_id,
                old,
                new,
                shifted,
            } => {
                apply_ripple_trim(
                    project,
                    *timeline_id,
                    *track_id,
                    *clip_id,
                    *old,
                    *new,
                    shifted,
                )?;
                Ok(Command::RippleTrimClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip_id: *clip_id,
                    old: *new,
                    new: *old,
                    shifted: shifted
                        .iter()
                        .map(|(id, from, to)| (*id, *to, *from))
                        .collect(),
                })
            }
            Command::InsertClip {
                timeline_id,
                track_id,
                clip,
                shifted,
                split,
            } => {
                apply_insert(project, *timeline_id, *track_id, clip, shifted, split, true)?;
                Ok(Command::UninsertClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    shifted: shifted.clone(),
                    split: split.clone(),
                })
            }
            Command::UninsertClip {
                timeline_id,
                track_id,
                clip,
                shifted,
                split,
            } => {
                apply_insert(
                    project,
                    *timeline_id,
                    *track_id,
                    clip,
                    shifted,
                    split,
                    false,
                )?;
                Ok(Command::InsertClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    shifted: shifted.clone(),
                    split: split.clone(),
                })
            }
            Command::OverwriteClip {
                timeline_id,
                track_id,
                clip,
                clear,
            } => {
                apply_range_edit(project, *timeline_id, *track_id, clear, Some(clip), true)?;
                Ok(Command::UnoverwriteClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    clear: clear.clone(),
                })
            }
            Command::UnoverwriteClip {
                timeline_id,
                track_id,
                clip,
                clear,
            } => {
                apply_range_edit(project, *timeline_id, *track_id, clear, Some(clip), false)?;
                Ok(Command::OverwriteClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clip: clip.clone(),
                    clear: clear.clone(),
                })
            }
            Command::LiftRange {
                timeline_id,
                track_id,
                clear,
            } => {
                apply_range_edit(project, *timeline_id, *track_id, clear, None, true)?;
                Ok(Command::UnliftRange {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clear: clear.clone(),
                })
            }
            Command::UnliftRange {
                timeline_id,
                track_id,
                clear,
            } => {
                apply_range_edit(project, *timeline_id, *track_id, clear, None, false)?;
                Ok(Command::LiftRange {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clear: clear.clone(),
                })
            }
            Command::ExtractRange {
                timeline_id,
                track_id,
                clear,
                shifted,
            } => {
                apply_extract(project, *timeline_id, *track_id, clear, shifted, true)?;
                Ok(Command::UnextractRange {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clear: clear.clone(),
                    shifted: shifted.clone(),
                })
            }
            Command::UnextractRange {
                timeline_id,
                track_id,
                clear,
                shifted,
            } => {
                apply_extract(project, *timeline_id, *track_id, clear, shifted, false)?;
                Ok(Command::ExtractRange {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    clear: clear.clone(),
                    shifted: shifted.clone(),
                })
            }
            Command::RollEdit {
                timeline_id,
                track_id,
                left_clip_id,
                right_clip_id,
                old,
                new,
            } => {
                apply_placement_changes(
                    project,
                    *timeline_id,
                    *track_id,
                    &[
                        (*left_clip_id, old.0, new.0),
                        (*right_clip_id, old.1, new.1),
                    ],
                )?;
                Ok(Command::RollEdit {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    left_clip_id: *left_clip_id,
                    right_clip_id: *right_clip_id,
                    old: *new,
                    new: *old,
                })
            }
            Command::SlipClip {
                timeline_id,
                clip_id,
                old_source_in_secs,
                new_source_in_secs,
            } => {
                if !new_source_in_secs.is_finite() || *new_source_in_secs < 0.0 {
                    return Err(CoreError::Invalid(format!(
                        "slip source_in {new_source_in_secs} must be finite and >= 0"
                    )));
                }
                let track_id = ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(track_id)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                if (slot.source_in_secs - old_source_in_secs).abs() > 1e-9 {
                    return Err(CoreError::Invalid(format!(
                        "slip state stale: clip {clip_id} source_in {}, expected {old_source_in_secs}",
                        slot.source_in_secs
                    )));
                }
                slot.source_in_secs = *new_source_in_secs;
                Ok(Command::SlipClip {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old_source_in_secs: *new_source_in_secs,
                    new_source_in_secs: *old_source_in_secs,
                })
            }
            Command::SlideClip {
                timeline_id,
                track_id,
                changes,
            } => {
                apply_placement_changes(project, *timeline_id, *track_id, changes)?;
                Ok(Command::SlideClip {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    changes: changes
                        .iter()
                        .map(|(id, old, new)| (*id, *new, *old))
                        .collect(),
                })
            }
            Command::RateStretchClip {
                timeline_id,
                clip_id,
                old,
                new,
            } => {
                let track_id = ensure_clip_unlocked(project, *timeline_id, *clip_id)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let (_, current) = timeline.find_clip(*clip_id)?;
                new.1.validate(new.0)?;
                let mut resized = current.clone();
                resized.duration_secs = new.0;
                resized.p1 = new.1.clone();
                let track = timeline.track_mut(track_id)?;
                track.check_no_overlap(&resized)?;
                let slot = track
                    .clips
                    .iter_mut()
                    .find(|c| c.id == *clip_id)
                    .expect("clip located above");
                slot.duration_secs = new.0;
                slot.p1 = new.1.clone();
                Ok(Command::RateStretchClip {
                    timeline_id: *timeline_id,
                    clip_id: *clip_id,
                    old: new.clone(),
                    new: old.clone(),
                })
            }
            Command::SetTrackLock {
                timeline_id,
                track_id,
                old,
                new,
            } => {
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(*track_id)?;
                track.locked = new.0;
                track.sync_lock = new.1;
                Ok(Command::SetTrackLock {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    old: *new,
                    new: *old,
                })
            }
            Command::SetTrackMix {
                timeline_id,
                track_id,
                old,
                new,
            } => {
                validate_track_mix(new.0, new.1)?;
                let timeline = project.timeline_mut(*timeline_id)?;
                let track = timeline.track_mut(*track_id)?;
                track.gain = new.0;
                track.pan = new.1;
                track.solo = new.2;
                Ok(Command::SetTrackMix {
                    timeline_id: *timeline_id,
                    track_id: *track_id,
                    old: *new,
                    new: *old,
                })
            }
        }
    }
}

/// Reject a clip edit on a locked track (adaptation #13).
fn ensure_track_unlocked(
    project: &Project,
    timeline_id: TimelineId,
    track_id: TrackId,
) -> Result<()> {
    let track = project.timeline(timeline_id)?.track(track_id)?;
    if track.locked {
        return Err(CoreError::TrackLocked(track_id));
    }
    Ok(())
}

/// Reject a clip edit when the clip's track is locked;
/// returns the clip's track id.
fn ensure_clip_unlocked(
    project: &Project,
    timeline_id: TimelineId,
    clip_id: ClipId,
) -> Result<TrackId> {
    let timeline = project.timeline(timeline_id)?;
    let (track_id, _) = timeline.find_clip(clip_id)?;
    ensure_track_unlocked(project, timeline_id, track_id)?;
    Ok(track_id)
}

fn validate_range(start_secs: f64, end_secs: f64) -> Result<()> {
    if !start_secs.is_finite()
        || !end_secs.is_finite()
        || start_secs < 0.0
        || end_secs <= start_secs
    {
        return Err(CoreError::Invalid(format!(
            "range {start_secs}..{end_secs} must be finite with 0 <= start < end"
        )));
    }
    Ok(())
}

/// Source-media duration for a clip, when the library knows
/// it (video/audio only; titles/images have no source limit).
fn media_duration(project: &Project, clip: &Clip) -> Option<f64> {
    if clip.kind != ClipKind::Video && clip.kind != ClipKind::Audio {
        return None;
    }
    clip.media_id
        .and_then(|id| project.media_item(id).ok())
        .and_then(|media| media.duration_secs)
        .filter(|d| *d > 0.0)
}

/// Reject extending `clip`'s tail to timeline time
/// `new_end_secs` when that runs past the known source end.
fn check_source_end(project: &Project, clip: &Clip, new_end_secs: f64) -> Result<()> {
    if let Some(duration) = media_duration(project, clip) {
        if clip.source_time_at(new_end_secs) > duration + 1e-9 {
            return Err(CoreError::Invalid(format!(
                "edit runs past the end of clip {}'s source ({duration}s)",
                clip.id
            )));
        }
    }
    Ok(())
}

/// Compute clearing `[start_secs, end_secs)` off `track`:
/// fully-inside clips removed, edge straddlers trimmed, a
/// whole-range spanner trimmed to its left piece plus a
/// split-off tail piece (`split_clip_id`, starting at the
/// range end; extract shifts it left afterwards).
fn range_clear(
    track: &crate::model::Track,
    start_secs: f64,
    end_secs: f64,
    split_clip_id: ClipId,
) -> Result<RangeClear> {
    let mut clear = RangeClear::default();
    for clip in track.clips_sorted() {
        if clip.end_secs() <= start_secs || clip.start_secs >= end_secs {
            continue;
        }
        if clip.start_secs >= start_secs && clip.end_secs() <= end_secs {
            clear.removed.push(clip.clone());
        } else if clip.start_secs < start_secs && clip.end_secs() > end_secs {
            if track.clips.iter().any(|c| c.id == split_clip_id) {
                return Err(CoreError::Invalid(format!(
                    "split clip id {split_clip_id} already in use on track {}",
                    track.id
                )));
            }
            let mut left = clip.clone();
            left.duration_secs = start_secs - clip.start_secs;
            let mut tail = clip.clone();
            tail.id = split_clip_id;
            tail.start_secs = end_secs;
            tail.duration_secs = clip.end_secs() - end_secs;
            tail.source_in_secs = clip.source_time_at(end_secs);
            tail.p1.transition_in = None;
            clear.trimmed.push((clip.clone(), left));
            clear.added.push(tail);
        } else if clip.start_secs < start_secs {
            let mut trimmed = clip.clone();
            trimmed.duration_secs = start_secs - clip.start_secs;
            clear.trimmed.push((clip.clone(), trimmed));
        } else {
            let mut trimmed = clip.clone();
            trimmed.start_secs = end_secs;
            trimmed.duration_secs = clip.end_secs() - end_secs;
            trimmed.source_in_secs = clip.source_time_at(end_secs);
            clear.trimmed.push((clip.clone(), trimmed));
        }
    }
    Ok(clear)
}

/// Validate a simulated track: every clip legal, no overlaps.
fn validate_simulated(track_id: TrackId, clips: &[Clip]) -> Result<()> {
    for candidate in clips {
        candidate.validate()?;
        if clips
            .iter()
            .any(|other| other.id != candidate.id && candidate.overlaps(other))
        {
            return Err(CoreError::Overlap {
                track_id,
                clip_id: candidate.id,
            });
        }
    }
    Ok(())
}

fn placement_of(clip: &Clip) -> ClipPlacement {
    (clip.start_secs, clip.duration_secs, clip.source_in_secs)
}

fn placement_matches(clip: &Clip, placement: ClipPlacement) -> bool {
    (clip.start_secs - placement.0).abs() <= 1e-9
        && (clip.duration_secs - placement.1).abs() <= 1e-9
        && (clip.source_in_secs - placement.2).abs() <= 1e-9
}

/// Simulate clearing (forward) or restoring (reverse) a
/// range on one track's clip list. `extra` is the overwrite
/// clip travelling with the clear. Stale records (a removed
/// clip missing, a trimmed clip not at its recorded
/// placement, an added id already present) are rejected
/// before anything mutates.
fn simulate_range_clear(
    clips: &[Clip],
    clear: &RangeClear,
    extra: Option<&Clip>,
    forward: bool,
) -> Result<Vec<Clip>> {
    let (remove, restore): (&[Clip], &[Clip]) = if forward {
        (&clear.removed, &clear.added)
    } else {
        (&clear.added, &clear.removed)
    };
    let mut result: Vec<Clip> = Vec::with_capacity(clips.len() + restore.len() + 1);
    for existing in clips {
        if remove.iter().any(|c| c.id == existing.id)
            || (!forward && extra.map(|c| c.id) == Some(existing.id))
        {
            continue;
        }
        let mut moved = existing.clone();
        if let Some((old, new)) = clear.trimmed.iter().find(|(o, _)| o.id == existing.id) {
            let (expected, target) = if forward { (old, new) } else { (new, old) };
            if !placement_matches(existing, placement_of(expected)) {
                return Err(CoreError::Invalid(format!(
                    "range edit state stale: clip {} at {:?}, expected {:?}",
                    existing.id,
                    placement_of(existing),
                    placement_of(expected)
                )));
            }
            moved.start_secs = target.start_secs;
            moved.duration_secs = target.duration_secs;
            moved.source_in_secs = target.source_in_secs;
        }
        result.push(moved);
    }
    for gone in remove {
        if !clips.iter().any(|c| c.id == gone.id) {
            return Err(CoreError::ClipNotFound(gone.id));
        }
    }
    if !forward {
        if let Some(extra) = extra {
            if !clips.iter().any(|c| c.id == extra.id) {
                return Err(CoreError::ClipNotFound(extra.id));
            }
        }
    }
    for trimmed in &clear.trimmed {
        if !result.iter().any(|c| c.id == trimmed.0.id) {
            return Err(CoreError::ClipNotFound(trimmed.0.id));
        }
    }
    for piece in restore {
        if result.iter().any(|c| c.id == piece.id) {
            return Err(CoreError::Invalid(format!(
                "clip {} already exists on the track",
                piece.id
            )));
        }
        result.push(piece.clone());
    }
    if forward {
        if let Some(extra) = extra {
            if result.iter().any(|c| c.id == extra.id) {
                return Err(CoreError::Invalid(format!(
                    "clip {} already exists on the track",
                    extra.id
                )));
            }
            result.push(extra.clone());
        }
    }
    Ok(result)
}

/// Apply shifted starts to simulated per-track clip lists,
/// checking each clip still sits at its recorded position.
fn simulate_shifts(
    simulated: &mut std::collections::HashMap<TrackId, Vec<Clip>>,
    shifted: &[TrackShift],
    forward: bool,
) -> Result<()> {
    for shift in shifted {
        let clips = simulated
            .get_mut(&shift.track_id)
            .ok_or(CoreError::TrackNotFound(shift.track_id))?;
        let slot = clips
            .iter_mut()
            .find(|c| c.id == shift.clip_id)
            .ok_or(CoreError::ClipNotFound(shift.clip_id))?;
        let (expected, target) = if forward {
            (shift.from_start_secs, shift.to_start_secs)
        } else {
            (shift.to_start_secs, shift.from_start_secs)
        };
        if (slot.start_secs - expected).abs() > 1e-9 {
            return Err(CoreError::Invalid(format!(
                "shift state stale: clip {} at {}, expected {expected}",
                shift.clip_id, slot.start_secs
            )));
        }
        slot.start_secs = target;
    }
    Ok(())
}

/// Commit simulated clip lists after validating every
/// affected track whole. Locked affected tracks (target or
/// sync-locked) reject the edit before any simulation.
fn commit_simulated(
    project: &mut Project,
    timeline_id: TimelineId,
    simulated: std::collections::HashMap<TrackId, Vec<Clip>>,
) -> Result<()> {
    for (track_id, clips) in &simulated {
        ensure_track_unlocked(project, timeline_id, *track_id)?;
        validate_simulated(*track_id, clips)?;
    }
    let timeline = project.timeline_mut(timeline_id)?;
    for (track_id, clips) in simulated {
        timeline.track_mut(track_id)?.clips = clips;
    }
    Ok(())
}

/// Seed a simulation map with clones of the named tracks.
fn seed_simulation(
    project: &Project,
    timeline_id: TimelineId,
    track_ids: &[TrackId],
) -> Result<std::collections::HashMap<TrackId, Vec<Clip>>> {
    let timeline = project.timeline(timeline_id)?;
    let mut simulated = std::collections::HashMap::new();
    for track_id in track_ids {
        simulated.insert(*track_id, timeline.track(*track_id)?.clips.clone());
    }
    Ok(simulated)
}

fn affected_tracks(track_id: TrackId, shifted: &[TrackShift]) -> Vec<TrackId> {
    let mut ids = vec![track_id];
    for shift in shifted {
        if !ids.contains(&shift.track_id) {
            ids.push(shift.track_id);
        }
    }
    ids
}

/// Insert (forward) / uninsert (reverse) apply: simulate the
/// target + sync-locked tracks whole, validate, commit.
fn apply_insert(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    clip: &Clip,
    shifted: &[TrackShift],
    split: &Option<(Clip, Clip, Clip)>,
    forward: bool,
) -> Result<()> {
    let mut simulated = seed_simulation(project, timeline_id, &affected_tracks(track_id, shifted))?;
    if forward {
        simulate_shifts(&mut simulated, shifted, true)?;
        let target = simulated.get_mut(&track_id).expect("seeded above");
        if let Some((original, left, right)) = split {
            let pos = target
                .iter()
                .position(|c| c.id == original.id)
                .ok_or(CoreError::ClipNotFound(original.id))?;
            target.remove(pos);
            target.push(left.clone());
            target.push(right.clone());
        }
        if target.iter().any(|c| c.id == clip.id) {
            return Err(CoreError::Invalid(format!(
                "clip {} already exists on track {track_id}",
                clip.id
            )));
        }
        target.push(clip.clone());
    } else {
        let target = simulated.get_mut(&track_id).expect("seeded above");
        let pos = target
            .iter()
            .position(|c| c.id == clip.id)
            .ok_or(CoreError::ClipNotFound(clip.id))?;
        target.remove(pos);
        if let Some((original, left, right)) = split {
            if !target.iter().any(|c| c.id == left.id) || !target.iter().any(|c| c.id == right.id) {
                return Err(CoreError::Invalid(
                    "insert split pieces are not both on the track".into(),
                ));
            }
            target.retain(|c| c.id != left.id && c.id != right.id);
            target.push(original.clone());
        }
        simulate_shifts(&mut simulated, shifted, false)?;
    }
    commit_simulated(project, timeline_id, simulated)
}

/// Overwrite/lift (forward) and their inverses: range clear
/// plus the optional overwrite clip, one track.
fn apply_range_edit(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    clear: &RangeClear,
    extra: Option<&Clip>,
    forward: bool,
) -> Result<()> {
    let mut simulated = seed_simulation(project, timeline_id, &[track_id])?;
    let result = simulate_range_clear(&simulated[&track_id], clear, extra, forward)?;
    simulated.insert(track_id, result);
    commit_simulated(project, timeline_id, simulated)
}

/// Extract (forward) / unextract (reverse): range clear on
/// the target track plus gap-closing shifts on the target
/// and sync-locked tracks, simulated and committed whole.
fn apply_extract(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    clear: &RangeClear,
    shifted: &[TrackShift],
    forward: bool,
) -> Result<()> {
    let mut simulated = seed_simulation(project, timeline_id, &affected_tracks(track_id, shifted))?;
    if forward {
        let result = simulate_range_clear(&simulated[&track_id], clear, None, true)?;
        simulated.insert(track_id, result);
        simulate_shifts(&mut simulated, shifted, true)?;
    } else {
        simulate_shifts(&mut simulated, shifted, false)?;
        let result = simulate_range_clear(&simulated[&track_id], clear, None, false)?;
        simulated.insert(track_id, result);
    }
    commit_simulated(project, timeline_id, simulated)
}

/// Roll/slide apply: placement changes on one track,
/// stale-checked against the recorded old placements.
fn apply_placement_changes(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    changes: &[(ClipId, ClipPlacement, ClipPlacement)],
) -> Result<()> {
    let mut simulated = seed_simulation(project, timeline_id, &[track_id])?;
    let clips = simulated.get_mut(&track_id).expect("seeded above");
    for (clip_id, old, new) in changes {
        let slot = clips
            .iter_mut()
            .find(|c| c.id == *clip_id)
            .ok_or(CoreError::ClipNotFound(*clip_id))?;
        if !placement_matches(slot, *old) {
            return Err(CoreError::Invalid(format!(
                "trim state stale: clip {clip_id} at {:?}, expected {old:?}",
                placement_of(slot)
            )));
        }
        slot.start_secs = new.0;
        slot.duration_secs = new.1;
        slot.source_in_secs = new.2;
    }
    commit_simulated(project, timeline_id, simulated)
}

/// Shared ripple apply. `forward=true` deletes `clip` and moves each
/// shifted clip from->to; `forward=false` is the exact inverse.
/// The whole resulting track is validated (no overlap, legal times,
/// shifted clips still at their recorded positions) BEFORE any
/// mutation, so a rejected ripple leaves the project unchanged and
/// creates no undo step.
fn apply_ripple(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    clip: &Clip,
    shifted: &[(ClipId, f64, f64)],
    forward: bool,
) -> Result<()> {
    ensure_track_unlocked(project, timeline_id, track_id)?;
    let track = project.timeline_mut(timeline_id)?.track_mut(track_id)?;
    // Simulate the resulting track first.
    let mut result: Vec<Clip> = Vec::with_capacity(track.clips.len());
    if forward {
        if !track.clips.iter().any(|c| c.id == clip.id) {
            return Err(CoreError::ClipNotFound(clip.id));
        }
    } else if track.clips.iter().any(|c| c.id == clip.id) {
        return Err(CoreError::Invalid(format!(
            "clip {} already exists on track {track_id}",
            clip.id
        )));
    }
    for existing in &track.clips {
        if forward && existing.id == clip.id {
            continue;
        }
        let mut moved = existing.clone();
        if let Some((_, from, to)) = shifted.iter().find(|(id, _, _)| *id == existing.id) {
            let (expected, target) = if forward { (*from, *to) } else { (*to, *from) };
            if (existing.start_secs - expected).abs() > 1e-9 {
                return Err(CoreError::Invalid(format!(
                    "ripple state stale: clip {} at {}, expected {expected}",
                    existing.id, existing.start_secs
                )));
            }
            moved.start_secs = target;
        }
        result.push(moved);
    }
    // Every shifted clip must have been found.
    for (id, _, _) in shifted {
        if !result.iter().any(|c| c.id == *id) {
            return Err(CoreError::ClipNotFound(*id));
        }
    }
    if !forward {
        result.push(clip.clone());
    }
    for candidate in &result {
        candidate.validate()?;
        if result
            .iter()
            .any(|other| other.id != candidate.id && candidate.overlaps(other))
        {
            return Err(CoreError::Overlap {
                track_id,
                clip_id: candidate.id,
            });
        }
    }
    track.clips = result;
    Ok(())
}

/// Ripple-trim apply: simulate the resulting track (trimmed
/// clip at `new`, shifted clips at their targets), validate it
/// whole, then commit. A stale record (clip not at `old`, a
/// shifted clip not at its `from`) is rejected before any
/// mutation, so a failed trim creates no undo step.
fn apply_ripple_trim(
    project: &mut Project,
    timeline_id: TimelineId,
    track_id: TrackId,
    clip_id: ClipId,
    old: ClipPlacement,
    new: ClipPlacement,
    shifted: &[(ClipId, f64, f64)],
) -> Result<()> {
    ensure_track_unlocked(project, timeline_id, track_id)?;
    let track = project.timeline_mut(timeline_id)?.track_mut(track_id)?;
    let current = track
        .clips
        .iter()
        .find(|c| c.id == clip_id)
        .ok_or(CoreError::ClipNotFound(clip_id))?;
    if (current.start_secs - old.0).abs() > 1e-9
        || (current.duration_secs - old.1).abs() > 1e-9
        || (current.source_in_secs - old.2).abs() > 1e-9
    {
        return Err(CoreError::Invalid(format!(
            "ripple trim state stale: clip {clip_id} at ({}, {}, {}), expected {old:?}",
            current.start_secs, current.duration_secs, current.source_in_secs
        )));
    }
    let mut result: Vec<Clip> = Vec::with_capacity(track.clips.len());
    for existing in &track.clips {
        let mut moved = existing.clone();
        if existing.id == clip_id {
            moved.start_secs = new.0;
            moved.duration_secs = new.1;
            moved.source_in_secs = new.2;
        } else if let Some((_, from, to)) = shifted.iter().find(|(id, _, _)| *id == existing.id) {
            if (existing.start_secs - from).abs() > 1e-9 {
                return Err(CoreError::Invalid(format!(
                    "ripple trim state stale: clip {} at {}, expected {from}",
                    existing.id, existing.start_secs
                )));
            }
            moved.start_secs = *to;
        }
        result.push(moved);
    }
    for (id, _, _) in shifted {
        if !result.iter().any(|c| c.id == *id) {
            return Err(CoreError::ClipNotFound(*id));
        }
    }
    for candidate in &result {
        candidate.validate()?;
        if result
            .iter()
            .any(|other| other.id != candidate.id && candidate.overlaps(other))
        {
            return Err(CoreError::Overlap {
                track_id,
                clip_id: candidate.id,
            });
        }
    }
    track.clips = result;
    Ok(())
}

/// Owns the project plus undo/redo stacks. One stack entry is one undo
/// step; a batch executed via [`Editor::execute_batch`] is a single
/// step even though it contains many commands (spec section 3).
/// One undo step: the inverse commands plus the history label
/// key of the edit as originally executed (study #7). The
/// label travels with the step across undo/redo so the History
/// panel always names the edit, not its inverse.
#[derive(Debug, Clone)]
struct HistoryStep {
    label: &'static str,
    command_count: usize,
    commands: Vec<Command>,
}

/// One row of [`Editor::history`]: a step label key plus
/// whether it is currently applied (below/at the current
/// position) or undone (redoable, above it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub label: &'static str,
    pub command_count: usize,
    pub applied: bool,
}

#[derive(Debug)]
pub struct Editor {
    pub project: Project,
    undo_stack: Vec<HistoryStep>,
    redo_stack: Vec<HistoryStep>,
}

impl Editor {
    pub fn new(project: Project) -> Self {
        Editor {
            project,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn execute(&mut self, command: Command) -> Result<()> {
        self.execute_batch(vec![command])
    }

    /// Apply commands in order as one undo step. If any command fails,
    /// the ones already applied in this batch are rolled back and the
    /// project is left as it was.
    pub fn execute_batch(&mut self, commands: Vec<Command>) -> Result<()> {
        // Step label: the shared command label, or "batch" for
        // a mixed multi-command step (subtitle import etc.).
        let label = match commands.first() {
            Some(first) if commands.iter().all(|c| c.label() == first.label()) => first.label(),
            Some(_) => "batch",
            None => "batch",
        };
        let command_count = commands.len();
        let mut inverses: Vec<Command> = Vec::with_capacity(commands.len());
        for command in &commands {
            match command.apply(&mut self.project) {
                Ok(inverse) => inverses.push(inverse),
                Err(err) => {
                    for inverse in inverses.iter().rev() {
                        // Rollback of a just-applied command cannot fail
                        // in a consistent model; ignore defensively.
                        let _ = inverse.apply(&mut self.project);
                    }
                    return Err(err);
                }
            }
        }
        inverses.reverse();
        self.undo_stack.push(HistoryStep {
            label,
            command_count,
            commands: inverses,
        });
        self.redo_stack.clear();
        Ok(())
    }

    /// Amend the top undo step if it is a single SetOpacity for
    /// `clip_id`: the clip's current opacity becomes `opacity`
    /// (direct mutation, no new undo step) and the stored inverse
    /// is updated so undo still returns to the pre-drag value and
    /// redo lands on the final drag value. Returns false when the
    /// top step is anything else (caller executes a fresh
    /// command). This is how an opacity slider drag stays one
    /// undo step while previewing live.
    pub fn amend_last_set_opacity(
        &mut self,
        timeline_id: TimelineId,
        clip_id: ClipId,
        opacity: f64,
    ) -> bool {
        // Verify the top step AND the target clip before touching
        // anything: a failed amend must leave the undo stack
        // exactly as it was (the caller falls back to a fresh
        // command based on the false return).
        let matches_top = matches!(
            self.undo_stack.last(),
            Some(step) if step.commands.len() == 1 && matches!(
                &step.commands[0],
                Command::SetOpacity { timeline_id: tl, clip_id: id, .. }
                    if *tl == timeline_id && *id == clip_id
            )
        );
        if !matches_top || !self.clip_exists(timeline_id, clip_id) {
            return false;
        }
        if let Some(step) = self.undo_stack.last_mut() {
            if let Command::SetOpacity { old_opacity, .. } = &mut step.commands[0] {
                *old_opacity = opacity;
            }
        }
        if let Ok(timeline) = self.project.timeline_mut(timeline_id) {
            if let Ok((track_id, _)) = timeline.find_clip(clip_id) {
                if let Ok(track) = timeline.track_mut(track_id) {
                    if let Some(slot) = track.clips.iter_mut().find(|c| c.id == clip_id) {
                        slot.opacity = opacity;
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Amend the top undo step if it is a single UpdateClipP1 for
    /// `clip_id`: the clip's current P1 state becomes `state`
    /// (direct mutation, no new undo step) and the stored inverse
    /// is updated so undo returns to the pre-drag state and redo
    /// lands on the final drag state. Same slider-drag coalescing
    /// as [`Editor::amend_last_set_opacity`], for volume/effect/
    /// keyframe-value sliders.
    pub fn amend_last_update_clip_p1(
        &mut self,
        timeline_id: TimelineId,
        clip_id: ClipId,
        state: ClipP1State,
    ) -> bool {
        // Same no-touch-on-failure rule as amend_last_set_opacity.
        let matches_top = matches!(
            self.undo_stack.last(),
            Some(step) if step.commands.len() == 1 && matches!(
                &step.commands[0],
                Command::UpdateClipP1 { timeline_id: tl, clip_id: id, .. }
                    if *tl == timeline_id && *id == clip_id
            )
        );
        if !matches_top || !self.clip_exists(timeline_id, clip_id) {
            return false;
        }
        if let Some(step) = self.undo_stack.last_mut() {
            if let Command::UpdateClipP1 { old, .. } = &mut step.commands[0] {
                *old = state.clone();
            }
        }
        if let Ok(timeline) = self.project.timeline_mut(timeline_id) {
            if let Ok((track_id, _)) = timeline.find_clip(clip_id) {
                if let Ok(track) = timeline.track_mut(track_id) {
                    if let Some(slot) = track.clips.iter_mut().find(|c| c.id == clip_id) {
                        slot.p1 = state;
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Amend the top undo step if it is a single SetClipSpeed
    /// for `clip_id` (speed-slider drag coalescing, same
    /// pattern as the opacity/P1 amends). The caller has
    /// already validated the new duration against neighbours.
    pub fn amend_last_set_clip_speed(
        &mut self,
        timeline_id: TimelineId,
        clip_id: ClipId,
        duration_secs: f64,
        state: ClipP1State,
    ) -> bool {
        // Same no-touch-on-failure rule as amend_last_set_opacity.
        let matches_top = matches!(
            self.undo_stack.last(),
            Some(step) if step.commands.len() == 1 && matches!(
                &step.commands[0],
                Command::SetClipSpeed { timeline_id: tl, clip_id: id, .. }
                    if *tl == timeline_id && *id == clip_id
            )
        );
        if !matches_top || !self.clip_exists(timeline_id, clip_id) {
            return false;
        }
        if let Some(step) = self.undo_stack.last_mut() {
            if let Command::SetClipSpeed { old, .. } = &mut step.commands[0] {
                *old = (duration_secs, state.clone());
            }
        }
        if let Ok(timeline) = self.project.timeline_mut(timeline_id) {
            if let Ok((track_id, _)) = timeline.find_clip(clip_id) {
                if let Ok(track) = timeline.track_mut(track_id) {
                    if let Some(slot) = track.clips.iter_mut().find(|c| c.id == clip_id) {
                        slot.duration_secs = duration_secs;
                        slot.p1 = state;
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Amend the top undo step if it is a single SetTrackMix
    /// for `track_id` (mixer fader/pan drag coalescing, same
    /// pattern as the opacity/P1 amends).
    pub fn amend_last_set_track_mix(
        &mut self,
        timeline_id: TimelineId,
        track_id: TrackId,
        mix: TrackMix,
    ) -> bool {
        let matches_top = matches!(
            self.undo_stack.last(),
            Some(step) if step.commands.len() == 1 && matches!(
                &step.commands[0],
                Command::SetTrackMix { timeline_id: tl, track_id: id, .. }
                    if *tl == timeline_id && *id == track_id
            )
        );
        if !matches_top || validate_track_mix(mix.0, mix.1).is_err() {
            return false;
        }
        let Ok(timeline) = self.project.timeline_mut(timeline_id) else {
            return false;
        };
        let Ok(track) = timeline.track_mut(track_id) else {
            return false;
        };
        track.gain = mix.0;
        track.pan = mix.1;
        track.solo = mix.2;
        if let Some(step) = self.undo_stack.last_mut() {
            if let Command::SetTrackMix { old, .. } = &mut step.commands[0] {
                *old = mix;
            }
        }
        true
    }

    fn clip_exists(&self, timeline_id: TimelineId, clip_id: ClipId) -> bool {
        self.project
            .timeline(timeline_id)
            .map(|timeline| timeline.find_clip(clip_id).is_ok())
            .unwrap_or(false)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> Result<bool> {
        // Clone the step and only pop it once every inverse has
        // applied: a failed undo (project mutated outside the
        // command layer) must not silently drop the undo step,
        // and commands already applied within the step are
        // rolled back so the project is left as it was.
        let Some(step) = self.undo_stack.last().cloned() else {
            return Ok(false);
        };
        let mut redo_commands = Vec::with_capacity(step.commands.len());
        for command in &step.commands {
            match command.apply(&mut self.project) {
                Ok(inverse) => redo_commands.push(inverse),
                Err(err) => {
                    for inverse in redo_commands.iter().rev() {
                        let _ = inverse.apply(&mut self.project);
                    }
                    return Err(err);
                }
            }
        }
        self.undo_stack.pop();
        redo_commands.reverse();
        self.redo_stack.push(HistoryStep {
            label: step.label,
            command_count: step.command_count,
            commands: redo_commands,
        });
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool> {
        // Same preserve-and-roll-back-on-failure rule as undo.
        let Some(step) = self.redo_stack.last().cloned() else {
            return Ok(false);
        };
        let mut undo_commands = Vec::with_capacity(step.commands.len());
        for command in &step.commands {
            match command.apply(&mut self.project) {
                Ok(inverse) => undo_commands.push(inverse),
                Err(err) => {
                    for inverse in undo_commands.iter().rev() {
                        let _ = inverse.apply(&mut self.project);
                    }
                    return Err(err);
                }
            }
        }
        self.redo_stack.pop();
        undo_commands.reverse();
        self.undo_stack.push(HistoryStep {
            label: step.label,
            command_count: step.command_count,
            commands: undo_commands,
        });
        Ok(true)
    }

    /// Chronological history for the History panel (study #7):
    /// applied steps first (oldest to newest), then undone
    /// steps in the order redo would reapply them. The current
    /// position is the count of applied entries.
    pub fn history(&self) -> Vec<HistoryEntry> {
        self.undo_stack
            .iter()
            .map(|step| HistoryEntry {
                label: step.label,
                command_count: step.command_count,
                applied: true,
            })
            .chain(self.redo_stack.iter().rev().map(|step| HistoryEntry {
                label: step.label,
                command_count: step.command_count,
                applied: false,
            }))
            .collect()
    }

    /// Number of currently applied history steps.
    pub fn history_position(&self) -> usize {
        self.undo_stack.len()
    }

    /// Jump to an absolute history position (0 = before every
    /// step, `history().len()` = all steps applied) by undoing
    /// or redoing as needed. Returns how many steps moved. A
    /// failing step stops the jump with the error; steps that
    /// already moved stay moved (each step itself is atomic),
    /// and no step is dropped.
    pub fn jump_to_history(&mut self, position: usize) -> Result<usize> {
        let total = self.undo_stack.len() + self.redo_stack.len();
        if position > total {
            return Err(CoreError::Invalid(format!(
                "history position {position} beyond {total} steps"
            )));
        }
        let mut moved = 0;
        while self.undo_stack.len() > position {
            self.undo()?;
            moved += 1;
        }
        while self.undo_stack.len() < position {
            self.redo()?;
            moved += 1;
        }
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipKind, Track};

    fn clip(id: ClipId, start: f64, duration: f64) -> Clip {
        Clip {
            id,
            kind: ClipKind::Video,
            media_id: None,
            name: format!("clip-{id}"),
            start_secs: start,
            duration_secs: duration,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        }
    }

    /// Project with one timeline (id from Project::new) + second track.
    fn editor_with_two_tracks() -> (Editor, TimelineId, TrackId, TrackId) {
        let mut project = Project::new("test");
        let timeline_id = project.active_timeline_id.unwrap();
        let track1 = project.timelines[0].tracks[0].id;
        let track2 = project.alloc_id();
        project.timelines[0]
            .tracks
            .push(Track::new(track2, "Track 2"));
        (Editor::new(project), timeline_id, track1, track2)
    }

    fn add(editor: &mut Editor, tl: TimelineId, track: TrackId, c: Clip) {
        editor
            .execute(Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: c,
            })
            .unwrap();
    }

    #[test]
    fn add_move_trim_and_undo_redo() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track, clip(101, 4.0, 4.0));

        editor
            .execute(Command::MoveClip {
                timeline_id: tl,
                clip_id: 101,
                from_track_id: track,
                to_track_id: track,
                from_start_secs: 4.0,
                to_start_secs: 10.0,
            })
            .unwrap();
        editor
            .execute(Command::TrimClip {
                timeline_id: tl,
                clip_id: 100,
                old: (0.0, 4.0, 0.0),
                new: (1.0, 3.0, 1.0),
            })
            .unwrap();

        let timeline = editor.project.timeline(tl).unwrap();
        let (_, c100) = timeline.find_clip(100).unwrap();
        assert_eq!(
            (c100.start_secs, c100.duration_secs, c100.source_in_secs),
            (1.0, 3.0, 1.0)
        );
        assert_eq!(timeline.duration_secs(), 14.0);

        assert!(editor.undo().unwrap()); // un-trim
        assert!(editor.undo().unwrap()); // un-move
        let timeline = editor.project.timeline(tl).unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
        assert_eq!(timeline.find_clip(100).unwrap().1.duration_secs, 4.0);

        assert!(editor.redo().unwrap()); // re-move
        assert_eq!(
            editor
                .project
                .timeline(tl)
                .unwrap()
                .find_clip(101)
                .unwrap()
                .1
                .start_secs,
            10.0
        );
    }

    #[test]
    fn overlapping_edit_is_rejected_and_project_unchanged() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        let err = editor
            .execute(Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(101, 2.0, 4.0),
            })
            .unwrap_err();
        assert!(matches!(err, CoreError::Overlap { .. }));
        assert_eq!(
            editor.project.timeline(tl).unwrap().tracks[0].clips.len(),
            1
        );
        // The failed command must not create an undo step: one undo
        // removes the only successful add.
        assert!(editor.undo().unwrap());
        assert!(!editor.can_undo());
    }

    #[test]
    fn split_preserves_duration_and_source_offset_then_undoes() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        let mut original = clip(100, 2.0, 6.0);
        original.source_in_secs = 10.0;
        add(&mut editor, tl, track, original);

        let split = Command::split_clip(&editor.project, tl, 100, 5.0, 200).unwrap();
        editor.execute(split).unwrap();

        let timeline = editor.project.timeline(tl).unwrap();
        let (_, left) = timeline.find_clip(100).unwrap();
        let (_, right) = timeline.find_clip(200).unwrap();
        assert_eq!(left.duration_secs + right.duration_secs, 6.0);
        assert_eq!(right.start_secs, 5.0);
        assert_eq!(right.source_in_secs, 13.0);

        assert!(editor.undo().unwrap());
        let timeline = editor.project.timeline(tl).unwrap();
        assert_eq!(timeline.tracks[0].clips.len(), 1);
        assert_eq!(timeline.find_clip(100).unwrap().1.duration_secs, 6.0);
    }

    #[test]
    fn split_outside_clip_is_invalid() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        assert!(matches!(
            Command::split_clip(&editor.project, tl, 100, 4.0, 200),
            Err(CoreError::Invalid(_))
        ));
    }

    fn starts(editor: &Editor, tl: TimelineId, track_index: usize) -> Vec<(ClipId, f64)> {
        let mut v: Vec<(ClipId, f64)> = editor.project.timeline(tl).unwrap().tracks[track_index]
            .clips
            .iter()
            .map(|c| (c.id, c.start_secs))
            .collect();
        v.sort_by_key(|(id, _)| *id);
        v
    }

    #[test]
    fn ripple_delete_middle_shifts_later_clips_and_undoes_as_one_step() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 2.0));
        add(&mut editor, tl, track, clip(101, 2.0, 3.0));
        // Pre-existing 2s gap before clip 102: ripple must close only
        // the deleted 3s, preserving that gap (102: 7 -> 4, gap 2..4).
        add(&mut editor, tl, track, clip(102, 7.0, 2.0));
        add(&mut editor, tl, track, clip(103, 9.0, 1.0));
        // Other track untouched (same-track ripple only).
        add(&mut editor, tl, track2, clip(200, 5.0, 2.0));

        let cmd = Command::ripple_delete(&editor.project, tl, 101).unwrap();
        editor.execute(cmd).unwrap();
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (102, 4.0), (103, 6.0)]
        );
        assert_eq!(starts(&editor, tl, 1), vec![(200, 5.0)]);

        // One undo restores the clip AND every shifted position.
        assert!(editor.undo().unwrap());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 2.0), (102, 7.0), (103, 9.0)]
        );
        assert!(editor.redo().unwrap());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (102, 4.0), (103, 6.0)]
        );
    }

    #[test]
    fn ripple_delete_head_and_tail() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 2.0));
        add(&mut editor, tl, track, clip(101, 2.0, 2.0));
        add(&mut editor, tl, track, clip(102, 4.0, 2.0));

        // Tail: nothing shifts.
        let cmd = Command::ripple_delete(&editor.project, tl, 102).unwrap();
        editor.execute(cmd).unwrap();
        assert_eq!(starts(&editor, tl, 0), vec![(100, 0.0), (101, 2.0)]);
        assert!(editor.undo().unwrap());

        // Head: everything shifts to 0.
        let cmd = Command::ripple_delete(&editor.project, tl, 100).unwrap();
        editor.execute(cmd).unwrap();
        assert_eq!(starts(&editor, tl, 0), vec![(101, 0.0), (102, 2.0)]);
        assert!(editor.undo().unwrap());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 2.0), (102, 4.0)]
        );
    }

    #[test]
    fn ripple_delete_missing_clip_errors_without_undo_step() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 2.0));
        assert!(Command::ripple_delete(&editor.project, tl, 999).is_err());
        // Stale shift record is rejected and changes nothing.
        let stale = Command::RippleDeleteClip {
            timeline_id: tl,
            track_id: track,
            clip: clip(100, 0.0, 2.0),
            shifted: vec![(100, 0.0, -2.0)],
        };
        assert!(editor.execute(stale).is_err());
        assert_eq!(starts(&editor, tl, 0), vec![(100, 0.0)]);
        assert!(editor.undo().unwrap()); // only the add
        assert!(!editor.can_undo());
    }

    #[test]
    fn set_opacity_undo_redo_validation_and_amend() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        // Invalid opacity rejected, no undo step.
        assert!(editor
            .execute(Command::SetOpacity {
                timeline_id: tl,
                clip_id: 100,
                old_opacity: 1.0,
                new_opacity: 1.5,
            })
            .is_err());
        editor
            .execute(Command::SetOpacity {
                timeline_id: tl,
                clip_id: 100,
                old_opacity: 1.0,
                new_opacity: 0.6,
            })
            .unwrap();
        // Slider drag amend: final value, still one undo step.
        assert!(editor.amend_last_set_opacity(tl, 100, 0.25));
        assert_eq!(
            editor
                .project
                .timeline(tl)
                .unwrap()
                .find_clip(100)
                .unwrap()
                .1
                .opacity,
            0.25
        );
        assert!(editor.undo().unwrap());
        assert_eq!(
            editor
                .project
                .timeline(tl)
                .unwrap()
                .find_clip(100)
                .unwrap()
                .1
                .opacity,
            1.0
        );
        assert!(editor.redo().unwrap());
        assert_eq!(
            editor
                .project
                .timeline(tl)
                .unwrap()
                .find_clip(100)
                .unwrap()
                .1
                .opacity,
            0.25
        );
    }

    #[test]
    fn update_title_text_and_style_with_undo_and_validation() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        let mut title = clip(100, 0.0, 3.0);
        title.kind = ClipKind::Text;
        title.text = Some("Old".into());
        add(&mut editor, tl, track, title);
        add(&mut editor, tl, track, clip(101, 3.0, 2.0));

        let style = TextStyle {
            font_size_px: 64.0,
            color: "#FFCC00".into(),
            ..Default::default()
        };
        editor
            .execute(Command::UpdateTitle {
                timeline_id: tl,
                clip_id: 100,
                old_text: Some("Old".into()),
                new_text: Some("你好\n世界".into()),
                old_style: None,
                new_style: Some(style),
            })
            .unwrap();
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!(c.text.as_deref(), Some("你好\n世界"));
        assert_eq!(c.title_style().font_size_px, 64.0);
        assert_eq!(c.name, "你好");

        assert!(editor.undo().unwrap());
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!(c.text.as_deref(), Some("Old"));
        assert!(c.text_style.is_none());
        assert!(editor.redo().unwrap());

        // Invalid color and non-title clip are rejected, no undo step.
        let bad = Command::UpdateTitle {
            timeline_id: tl,
            clip_id: 100,
            old_text: None,
            new_text: Some("x".into()),
            old_style: None,
            new_style: Some(TextStyle {
                color: "red".into(),
                ..Default::default()
            }),
        };
        assert!(editor.execute(bad).is_err());
        let not_title = Command::UpdateTitle {
            timeline_id: tl,
            clip_id: 101,
            old_text: None,
            new_text: Some("x".into()),
            old_style: None,
            new_style: None,
        };
        assert!(editor.execute(not_title).is_err());
    }

    #[test]
    fn move_clip_across_tracks_with_undo_and_overlap_rejection() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track2, clip(200, 8.0, 4.0));

        // Cross-track move: clip lands on track 2 at the new start.
        editor
            .execute(Command::MoveClip {
                timeline_id: tl,
                clip_id: 100,
                from_track_id: track,
                to_track_id: track2,
                from_start_secs: 0.0,
                to_start_secs: 2.0,
            })
            .unwrap();
        let timeline = editor.project.timeline(tl).unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().0, track2);
        assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 2.0);
        assert!(timeline.tracks[0].clips.is_empty());

        // One undo returns it to the original track and position.
        assert!(editor.undo().unwrap());
        let timeline = editor.project.timeline(tl).unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().0, track);
        assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 0.0);
        assert!(editor.redo().unwrap());

        // Overlapping drop on the target track is rejected and the
        // project is unchanged (no extra undo step).
        let err = editor.execute(Command::MoveClip {
            timeline_id: tl,
            clip_id: 100,
            from_track_id: track2,
            to_track_id: track2,
            from_start_secs: 2.0,
            to_start_secs: 9.0, // overlaps clip 200 [8,12)
        });
        assert!(matches!(err, Err(CoreError::Overlap { .. })));
        assert_eq!(
            editor
                .project
                .timeline(tl)
                .unwrap()
                .find_clip(100)
                .unwrap()
                .1
                .start_secs,
            2.0
        );
        // Stale from-track is rejected too.
        assert!(editor
            .execute(Command::MoveClip {
                timeline_id: tl,
                clip_id: 100,
                from_track_id: track,
                to_track_id: track,
                from_start_secs: 2.0,
                to_start_secs: 0.0,
            })
            .is_err());
        // Negative start rejected by validation.
        assert!(editor
            .execute(Command::MoveClip {
                timeline_id: tl,
                clip_id: 100,
                from_track_id: track2,
                to_track_id: track2,
                from_start_secs: 2.0,
                to_start_secs: -1.0,
            })
            .is_err());
    }

    #[test]
    fn batch_is_one_undo_step_and_rolls_back_on_failure() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        editor
            .execute_batch(vec![
                Command::AddClip {
                    timeline_id: tl,
                    track_id: track,
                    clip: clip(100, 0.0, 2.0),
                },
                Command::AddClip {
                    timeline_id: tl,
                    track_id: track2,
                    clip: clip(101, 0.0, 2.0),
                },
            ])
            .unwrap();
        assert!(editor.undo().unwrap());
        let timeline = editor.project.timeline(tl).unwrap();
        assert!(timeline.tracks.iter().all(|t| t.clips.is_empty()));
        assert!(!editor.can_undo());

        // Second command overlaps the first -> whole batch rolled back.
        let err = editor.execute_batch(vec![
            Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(100, 0.0, 4.0),
            },
            Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(101, 2.0, 4.0),
            },
        ]);
        assert!(err.is_err());
        assert!(editor.project.timeline(tl).unwrap().tracks[0]
            .clips
            .is_empty());
    }

    #[test]
    fn update_clip_p1_undo_redo_validation_and_amend() {
        use crate::p1::{
            Effect, EffectKind, Keyframe, KeyframeProperty, Transition, TransitionKind,
        };
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        let mut state = ClipP1State::default();
        state
            .keyframes
            .upsert(KeyframeProperty::Opacity, Keyframe::new(0.0, 0.0));
        state.effects.push(Effect {
            value: 0.0,
            ..Effect::new(EffectKind::Saturation)
        });
        state.transition_in = Some(Transition {
            kind: TransitionKind::Crossfade,
            duration_secs: 1.0,
        });
        editor
            .execute(Command::UpdateClipP1 {
                timeline_id: tl,
                clip_id: 100,
                old: ClipP1State::default(),
                new: state.clone(),
            })
            .unwrap();
        // Slider amend: volume drag coalesces into the same step.
        let mut amended = state.clone();
        amended.volume = 0.5;
        assert!(editor.amend_last_update_clip_p1(tl, 100, amended));
        assert!(editor.undo().unwrap());
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!(c.p1, ClipP1State::default());
        assert!(editor.redo().unwrap());
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!(c.p1.volume, 0.5);
        assert_eq!(c.p1.keyframes.opacity.len(), 1);

        // Invalid state (transition longer than clip) rejected,
        // no undo step, state unchanged.
        let mut bad = c.p1.clone();
        bad.transition_in = Some(Transition {
            kind: TransitionKind::DipToBlack,
            duration_secs: 9.0,
        });
        assert!(editor
            .execute(Command::UpdateClipP1 {
                timeline_id: tl,
                clip_id: 100,
                old: c.p1.clone(),
                new: bad,
            })
            .is_err());
        assert!(editor.undo().unwrap()); // the P1 step
        assert!(editor.undo().unwrap()); // the add
        assert!(!editor.can_undo());
    }

    #[test]
    fn split_remaps_keyframes_and_keeps_transition_on_left() {
        use crate::p1::{Keyframe, KeyframeProperty, Transition, TransitionKind};
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        let mut original = clip(100, 0.0, 4.0);
        original
            .p1
            .keyframes
            .upsert(KeyframeProperty::Opacity, Keyframe::new(0.0, 0.0));
        original
            .p1
            .keyframes
            .upsert(KeyframeProperty::Opacity, Keyframe::new(1.0, 1.0));
        original.p1.transition_in = Some(Transition {
            kind: TransitionKind::Crossfade,
            duration_secs: 1.0,
        });
        add(&mut editor, tl, track, original);
        let split = Command::split_clip(&editor.project, tl, 100, 1.0, 200).unwrap();
        editor.execute(split).unwrap();
        let timeline = editor.project.timeline(tl).unwrap();
        let (_, left) = timeline.find_clip(100).unwrap();
        let (_, right) = timeline.find_clip(200).unwrap();
        // Opacity at the cut (t=1, fraction 0.25) is 0.25 on both.
        assert!((left.evaluated_at(1.0).opacity - 0.25).abs() < 1e-9);
        assert!((right.evaluated_at(1.0).opacity - 0.25).abs() < 1e-9);
        assert!((right.evaluated_at(4.0).opacity - 1.0).abs() < 1e-9);
        assert!(left.p1.transition_in.is_some());
        assert!(right.p1.transition_in.is_none());
        // Trim keeps fractions: animation stretches with duration.
        editor
            .execute(Command::TrimClip {
                timeline_id: tl,
                clip_id: 200,
                old: (1.0, 3.0, 1.0),
                new: (1.0, 1.5, 1.0),
            })
            .unwrap();
        let (_, right) = editor.project.timeline(tl).unwrap().find_clip(200).unwrap();
        assert!((right.evaluated_at(2.5).opacity - 1.0).abs() < 1e-9);
        assert!((right.evaluated_at(1.75).opacity - 0.625).abs() < 1e-9);
    }

    #[test]
    fn set_canvas_is_one_undo_step_and_validates() {
        let (mut editor, tl, _, _) = editor_with_two_tracks();
        let old = {
            let t = editor.project.timeline(tl).unwrap();
            (t.width, t.height, t.fps)
        };
        editor
            .execute(Command::SetCanvas {
                timeline_id: tl,
                old,
                new: (1080, 1920, 24.0),
            })
            .unwrap();
        let t = editor.project.timeline(tl).unwrap();
        assert_eq!((t.width, t.height, t.fps), (1080, 1920, 24.0));
        assert!(editor.undo().unwrap());
        let t = editor.project.timeline(tl).unwrap();
        assert_eq!((t.width, t.height, t.fps), old);
        assert!(editor.redo().unwrap());
        let t = editor.project.timeline(tl).unwrap();
        assert_eq!((t.width, t.height, t.fps), (1080, 1920, 24.0));

        // Odd dimensions are rejected without an undo step or a
        // mutated canvas.
        let err = editor.execute(Command::SetCanvas {
            timeline_id: tl,
            old: (1080, 1920, 24.0),
            new: (1079, 1920, 24.0),
        });
        assert!(err.is_err());
        let t = editor.project.timeline(tl).unwrap();
        assert_eq!((t.width, t.height, t.fps), (1080, 1920, 24.0));
    }

    /// Editor whose library holds media 900 (original) and 901
    /// (AI-generated replacement), with clip 100 [2,6) on media
    /// 900 at source_in 1.5.
    fn editor_with_swappable_clip() -> (Editor, TimelineId) {
        use crate::model::{MediaItem, MediaKind};
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        for (id, path) in [(900, "orig.mp4"), (901, "orig-denoised.mp4")] {
            editor.project.media.push(MediaItem {
                id,
                path: path.into(),
                kind: MediaKind::Video,
                duration_secs: Some(10.0),
                width: None,
                height: None,
            });
        }
        let mut original = clip(100, 2.0, 4.0);
        original.media_id = Some(900);
        original.name = "orig".into();
        original.source_in_secs = 1.5;
        add(&mut editor, tl, track, original);
        (editor, tl)
    }

    fn clip_media(editor: &Editor, tl: TimelineId) -> ClipMediaRef {
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        (c.media_id, c.name.clone(), c.source_in_secs)
    }

    #[test]
    fn swap_clip_media_undo_redo_keeps_placement() {
        let (mut editor, tl) = editor_with_swappable_clip();
        editor
            .execute(Command::SwapClipMedia {
                timeline_id: tl,
                clip_id: 100,
                old: (Some(900), "orig".into(), 1.5),
                new: (Some(901), "orig-denoised".into(), 0.0),
            })
            .unwrap();
        assert_eq!(
            clip_media(&editor, tl),
            (Some(901), "orig-denoised".to_string(), 0.0)
        );
        // Placement untouched by the swap.
        let (_, c) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!((c.start_secs, c.duration_secs), (2.0, 4.0));

        // One undo restores the original source exactly; redo
        // re-applies the generated one.
        assert!(editor.undo().unwrap());
        assert_eq!(
            clip_media(&editor, tl),
            (Some(900), "orig".to_string(), 1.5)
        );
        assert!(editor.redo().unwrap());
        assert_eq!(
            clip_media(&editor, tl),
            (Some(901), "orig-denoised".to_string(), 0.0)
        );

        // Swapping to no media (None) is legal too.
        editor
            .execute(Command::SwapClipMedia {
                timeline_id: tl,
                clip_id: 100,
                old: (Some(901), "orig-denoised".into(), 0.0),
                new: (None, "generated".into(), 0.25),
            })
            .unwrap();
        assert_eq!(
            clip_media(&editor, tl),
            (None, "generated".to_string(), 0.25)
        );
        assert!(editor.undo().unwrap());
        assert_eq!(clip_media(&editor, tl).0, Some(901));
    }

    #[test]
    fn swap_clip_media_rejects_unknown_media_and_bad_source_in() {
        let (mut editor, tl) = editor_with_swappable_clip();
        let before = editor.project.clone();

        // Unknown media id: rejected, project byte-identical.
        let err = editor.execute(Command::SwapClipMedia {
            timeline_id: tl,
            clip_id: 100,
            old: (Some(900), "orig".into(), 1.5),
            new: (Some(999), "nope".into(), 0.0),
        });
        assert!(matches!(err, Err(CoreError::MediaNotFound(999))));
        assert_eq!(editor.project, before);

        // Negative / non-finite source_in and a missing clip are
        // rejected the same way.
        for (clip_id, source_in) in [(100, -0.5), (100, f64::NAN), (999, 0.0)] {
            let err = editor.execute(Command::SwapClipMedia {
                timeline_id: tl,
                clip_id,
                old: (Some(900), "orig".into(), 1.5),
                new: (Some(901), "orig-denoised".into(), source_in),
            });
            assert!(err.is_err(), "clip {clip_id} source_in {source_in}");
            assert_eq!(editor.project, before);
        }

        // No rejected swap created an undo step: one undo removes
        // the only successful edit (the clip add).
        assert!(editor.undo().unwrap());
        assert!(!editor.can_undo());
    }
    #[test]
    fn marker_add_update_delete_undo_redo_and_validation() {
        let (mut editor, tl, _track, _) = editor_with_two_tracks();
        let mut marker = crate::model::Marker::new(500, 2.5);
        marker.name = "intro".into();
        marker.duration_secs = 1.5;
        marker.color = "#33CCFF".into();
        editor
            .execute(Command::AddMarker {
                timeline_id: tl,
                marker: marker.clone(),
            })
            .unwrap();
        // Duplicate id and invalid fields rejected, no undo step.
        assert!(editor
            .execute(Command::AddMarker {
                timeline_id: tl,
                marker: marker.clone(),
            })
            .is_err());
        let mut bad = crate::model::Marker::new(501, -1.0);
        assert!(editor
            .execute(Command::AddMarker {
                timeline_id: tl,
                marker: bad.clone(),
            })
            .is_err());
        bad.time_secs = 1.0;
        bad.color = "red".into();
        assert!(editor
            .execute(Command::AddMarker {
                timeline_id: tl,
                marker: bad,
            })
            .is_err());
        let mut edited = marker.clone();
        edited.time_secs = 3.0;
        edited.name = "verse".into();
        edited.duration_secs = 0.0;
        editor
            .execute(Command::UpdateMarker {
                timeline_id: tl,
                old: marker.clone(),
                new: edited.clone(),
            })
            .unwrap();
        assert_eq!(
            editor.project.timeline(tl).unwrap().marker(500).unwrap(),
            &edited
        );
        // Id change and missing marker are rejected.
        let mut renamed_id = edited.clone();
        renamed_id.id = 999;
        assert!(editor
            .execute(Command::UpdateMarker {
                timeline_id: tl,
                old: edited.clone(),
                new: renamed_id,
            })
            .is_err());
        assert!(matches!(
            editor.execute(Command::RemoveMarker {
                timeline_id: tl,
                marker: crate::model::Marker::new(999, 0.0),
            }),
            Err(CoreError::MarkerNotFound(999))
        ));
        editor
            .execute(Command::RemoveMarker {
                timeline_id: tl,
                marker: edited.clone(),
            })
            .unwrap();
        assert!(editor.project.timeline(tl).unwrap().markers.is_empty());
        // Undo walks back delete -> update -> add; redo reapplies.
        assert!(editor.undo().unwrap());
        assert_eq!(
            editor.project.timeline(tl).unwrap().marker(500).unwrap(),
            &edited
        );
        assert!(editor.undo().unwrap());
        assert_eq!(
            editor.project.timeline(tl).unwrap().marker(500).unwrap(),
            &marker
        );
        assert!(editor.undo().unwrap());
        assert!(editor.project.timeline(tl).unwrap().markers.is_empty());
        assert!(!editor.can_undo());
        assert!(editor.redo().unwrap());
        assert_eq!(editor.project.timeline(tl).unwrap().markers.len(), 1);
    }

    #[test]
    fn marker_navigation_and_sorting() {
        let (mut editor, tl, _track, _) = editor_with_two_tracks();
        for (id, time) in [(502, 8.0), (500, 2.0), (501, 5.0), (503, 5.0)] {
            editor
                .execute(Command::AddMarker {
                    timeline_id: tl,
                    marker: crate::model::Marker::new(id, time),
                })
                .unwrap();
        }
        let timeline = editor.project.timeline(tl).unwrap();
        let sorted: Vec<u64> = timeline.markers_sorted().iter().map(|m| m.id).collect();
        assert_eq!(sorted, vec![500, 501, 503, 502]);
        assert_eq!(timeline.next_marker_after(0.0).unwrap().id, 500);
        // Sitting on a marker jumps to the following one.
        assert_eq!(timeline.next_marker_after(5.0).unwrap().id, 502);
        assert!(timeline.next_marker_after(8.0).is_none());
        assert_eq!(timeline.prev_marker_before(8.0).unwrap().id, 503);
        assert!(timeline.prev_marker_before(2.0).is_none());
        assert_eq!(timeline.marker(501).unwrap().end_secs(), 5.0);
    }

    #[test]
    fn ripple_trim_head_and_tail_shift_later_clips() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        let mut head = clip(100, 0.0, 4.0);
        head.source_in_secs = 10.0;
        add(&mut editor, tl, track, head);
        add(&mut editor, tl, track, clip(101, 5.0, 2.0)); // 1s gap
        add(&mut editor, tl, track, clip(102, 7.0, 2.0));
        add(&mut editor, tl, track2, clip(200, 5.0, 2.0));

        // Q: head material before 1.5 removed; clip keeps its
        // start, duration shrinks, later clips shift -1.5.
        let cmd = Command::ripple_trim_head(&editor.project, tl, 100, 1.5).unwrap();
        editor.execute(cmd).unwrap();
        let timeline = editor.project.timeline(tl).unwrap();
        let (_, c100) = timeline.find_clip(100).unwrap();
        assert_eq!(
            (c100.start_secs, c100.duration_secs, c100.source_in_secs),
            (0.0, 2.5, 11.5)
        );
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 3.5), (102, 5.5)]
        );
        assert_eq!(starts(&editor, tl, 1), vec![(200, 5.0)]);
        assert!(editor.undo().unwrap());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 5.0), (102, 7.0)]
        );
        assert!(editor.redo().unwrap());
        assert!(editor.undo().unwrap());

        // W: tail 4 -> 3, later clips shift -1.
        let cmd = Command::ripple_trim_tail(&editor.project, tl, 100, 3.0).unwrap();
        editor.execute(cmd).unwrap();
        let (_, c100) = editor.project.timeline(tl).unwrap().find_clip(100).unwrap();
        assert_eq!((c100.start_secs, c100.duration_secs), (0.0, 3.0));
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 4.0), (102, 6.0)]
        );
        assert!(editor.undo().unwrap());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 5.0), (102, 7.0)]
        );

        // Outside the clip (incl. exact edges) is invalid.
        assert!(Command::ripple_trim_head(&editor.project, tl, 100, 0.0).is_err());
        assert!(Command::ripple_trim_head(&editor.project, tl, 100, 4.0).is_err());
        assert!(Command::ripple_trim_tail(&editor.project, tl, 100, 9.0).is_err());
        assert!(Command::ripple_trim_tail(&editor.project, tl, 999, 1.0).is_err());
        // Stale shifted record rejected, nothing moves, no step.
        let stale = Command::RippleTrimClip {
            timeline_id: tl,
            track_id: track,
            clip_id: 100,
            old: (0.0, 4.0, 10.0),
            new: (0.0, 3.0, 10.0),
            shifted: vec![(101, 99.0, 98.0)],
        };
        assert!(editor.execute(stale).is_err());
        assert_eq!(
            starts(&editor, tl, 0),
            vec![(100, 0.0), (101, 5.0), (102, 7.0)]
        );
    }

    #[test]
    fn history_labels_positions_and_jump() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        editor
            .execute(Command::AddMarker {
                timeline_id: tl,
                marker: crate::model::Marker::new(500, 1.0),
            })
            .unwrap();
        // Mixed batch labels as "batch" with its command count.
        editor
            .execute_batch(vec![
                Command::SetOpacity {
                    timeline_id: tl,
                    clip_id: 100,
                    old_opacity: 1.0,
                    new_opacity: 0.5,
                },
                Command::AddMarker {
                    timeline_id: tl,
                    marker: crate::model::Marker::new(501, 2.0),
                },
            ])
            .unwrap();
        // A failed command creates no history entry.
        assert!(editor
            .execute(Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(101, 1.0, 4.0),
            })
            .is_err());
        let history = editor.history();
        assert_eq!(
            history.iter().map(|e| e.label).collect::<Vec<_>>(),
            vec!["add_clip", "add_marker", "batch"]
        );
        assert_eq!(history[2].command_count, 2);
        assert!(history.iter().all(|e| e.applied));
        assert_eq!(editor.history_position(), 3);

        // Jump to before the batch: opacity restored, marker 501 gone.
        assert_eq!(editor.jump_to_history(2).unwrap(), 1);
        let timeline = editor.project.timeline(tl).unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().1.opacity, 1.0);
        assert_eq!(timeline.markers.len(), 1);
        let history = editor.history();
        assert_eq!(history.len(), 3);
        assert!(history[0].applied && history[1].applied && !history[2].applied);

        // Jump to the start, then back to the end.
        assert_eq!(editor.jump_to_history(0).unwrap(), 2);
        assert!(editor.project.timeline(tl).unwrap().tracks[0]
            .clips
            .is_empty());
        assert_eq!(editor.jump_to_history(3).unwrap(), 3);
        assert_eq!(editor.project.timeline(tl).unwrap().markers.len(), 2);
        // Same position is a no-op; beyond the end is an error.
        assert_eq!(editor.jump_to_history(3).unwrap(), 0);
        assert!(editor.jump_to_history(4).is_err());
        assert_eq!(editor.history_position(), 3);
    }
    fn spans(editor: &Editor, tl: TimelineId, track: TrackId) -> Vec<(ClipId, f64, f64, f64)> {
        editor
            .project
            .timeline(tl)
            .unwrap()
            .track(track)
            .unwrap()
            .clips_sorted()
            .iter()
            .map(|c| (c.id, c.start_secs, c.duration_secs, c.source_in_secs))
            .collect()
    }

    /// Timelines with clips sorted by id (storage order is
    /// insertion order, not document semantics).
    fn canonical(editor: &Editor) -> Vec<crate::model::Timeline> {
        let mut timelines = editor.project.timelines.clone();
        for timeline in &mut timelines {
            for track in &mut timeline.tracks {
                track.clips.sort_by_key(|c| c.id);
            }
        }
        timelines
    }

    fn canonical_project(project: &Project) -> Vec<crate::model::Timeline> {
        let mut timelines = project.timelines.clone();
        for timeline in &mut timelines {
            for track in &mut timeline.tracks {
                track.clips.sort_by_key(|c| c.id);
            }
        }
        timelines
    }

    #[test]
    fn insert_shifts_splits_syncs_and_undoes() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track, clip(101, 4.0, 4.0));
        add(&mut editor, tl, track2, clip(200, 6.0, 2.0));
        // Sync-lock track 2 so its later clip follows.
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track2,
                old: (false, false),
                new: (false, true),
            })
            .unwrap();
        let before = editor.project.clone();
        // Insert 2s at t=2: clip 100 splits, 101 and sync 200 shift +2.
        let command =
            Command::insert_clip(&editor.project, tl, track, clip(300, 2.0, 2.0), 301).unwrap();
        assert_eq!(command.label(), "insert_clip");
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 2.0, 0.0),
                (300, 2.0, 2.0, 0.0),
                (301, 4.0, 2.0, 2.0),
                (101, 6.0, 4.0, 0.0),
            ]
        );
        assert_eq!(spans(&editor, tl, track2), vec![(200, 8.0, 2.0, 0.0)]);
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        editor.redo().unwrap();
        assert_eq!(spans(&editor, tl, track2), vec![(200, 8.0, 2.0, 0.0)]);
        // Insert at a boundary: no split, everything at/after shifts.
        editor.undo().unwrap();
        let command =
            Command::insert_clip(&editor.project, tl, track, clip(302, 4.0, 1.0), 303).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 4.0, 0.0),
                (302, 4.0, 1.0, 0.0),
                (101, 5.0, 4.0, 0.0)
            ]
        );
        // Duplicate clip id / split id rejected by the builder.
        assert!(
            Command::insert_clip(&editor.project, tl, track, clip(100, 9.0, 1.0), 304).is_err()
        );
        assert!(
            Command::insert_clip(&editor.project, tl, track, clip(305, 1.0, 1.0), 101).is_err()
        );
        assert!(
            Command::insert_clip(&editor.project, tl, track, clip(306, -1.0, 1.0), 307).is_err()
        );
    }

    #[test]
    fn overwrite_lift_extract_and_undo() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track, clip(101, 4.0, 4.0));
        add(&mut editor, tl, track, clip(102, 8.0, 4.0));
        add(&mut editor, tl, track2, clip(200, 10.0, 2.0));
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track2,
                old: (false, false),
                new: (false, true),
            })
            .unwrap();
        let before = editor.project.clone();
        // Overwrite [3,9): 100 tail-trimmed, 101 removed, 102 head-trimmed.
        let command =
            Command::overwrite_clip(&editor.project, tl, track, clip(300, 3.0, 6.0), 301).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 3.0, 0.0),
                (300, 3.0, 6.0, 0.0),
                (102, 9.0, 3.0, 1.0)
            ]
        );
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        // Overwrite inside one spanning clip: split-off tail piece.
        let command =
            Command::overwrite_clip(&editor.project, tl, track, clip(302, 1.0, 2.0), 303).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 1.0, 0.0),
                (302, 1.0, 2.0, 0.0),
                (303, 3.0, 1.0, 3.0),
                (101, 4.0, 4.0, 0.0),
                (102, 8.0, 4.0, 0.0),
            ]
        );
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        // Lift [4,8) leaves a gap; nothing shifts.
        let command = Command::lift_range(&editor.project, tl, track, 4.0, 8.0, 304).unwrap();
        assert_eq!(command.label(), "lift_range");
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![(100, 0.0, 4.0, 0.0), (102, 8.0, 4.0, 0.0)]
        );
        assert_eq!(spans(&editor, tl, track2), vec![(200, 10.0, 2.0, 0.0)]);
        editor.undo().unwrap();
        // Extract [4,8) closes the gap on target + sync track.
        let command = Command::extract_range(&editor.project, tl, track, 4.0, 8.0, 305).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![(100, 0.0, 4.0, 0.0), (102, 4.0, 4.0, 0.0)]
        );
        assert_eq!(spans(&editor, tl, track2), vec![(200, 6.0, 2.0, 0.0)]);
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        editor.redo().unwrap();
        editor.undo().unwrap();
        // Extract inside a spanning clip: tail piece closes flush.
        let command = Command::extract_range(&editor.project, tl, track, 1.0, 3.0, 306).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 1.0, 0.0),
                (306, 1.0, 1.0, 3.0),
                (101, 2.0, 4.0, 0.0),
                (102, 6.0, 4.0, 0.0),
            ]
        );
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        // Invalid ranges rejected by builders.
        assert!(Command::lift_range(&editor.project, tl, track, 8.0, 8.0, 307).is_err());
        assert!(Command::extract_range(&editor.project, tl, track, -1.0, 2.0, 307).is_err());
        assert!(Command::lift_range(&editor.project, tl, track, 0.0, f64::NAN, 307).is_err());
    }

    #[test]
    fn roll_slip_slide_rate_stretch_and_limits() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        // Media with a known 10s source for limit checks.
        editor.project.media.push(crate::model::MediaItem {
            id: 900,
            path: "a.mp4".into(),
            kind: crate::model::MediaKind::Video,
            duration_secs: Some(10.0),
            width: Some(1920),
            height: Some(1080),
        });
        let mut a = clip(100, 0.0, 4.0);
        a.media_id = Some(900);
        a.source_in_secs = 2.0;
        let mut b = clip(101, 4.0, 4.0);
        b.media_id = Some(900);
        b.source_in_secs = 1.0;
        let mut c = clip(102, 8.0, 4.0);
        c.media_id = Some(900);
        c.source_in_secs = 0.0;
        add(&mut editor, tl, track, a);
        add(&mut editor, tl, track, b);
        add(&mut editor, tl, track, c);
        let before = editor.project.clone();
        // Roll edit point 100|101 by +1.
        let command = Command::roll_edit(&editor.project, tl, 100, 1.0).unwrap();
        assert_eq!(command.label(), "roll_edit");
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 5.0, 2.0),
                (101, 5.0, 3.0, 2.0),
                (102, 8.0, 4.0, 0.0),
            ]
        );
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        // Roll past a clip / past source head / past source end.
        assert!(Command::roll_edit(&editor.project, tl, 100, 4.0).is_err());
        assert!(Command::roll_edit(&editor.project, tl, 100, -2.0).is_err());
        assert!(Command::roll_edit(&editor.project, tl, 102, 1.0).is_err()); // no neighbour
        assert!(Command::roll_edit(&editor.project, tl, 100, f64::INFINITY).is_err());
        // Slip 101 by +2 (source 1..5 -> 3..7 of 10), then limits.
        let command = Command::slip_clip(&editor.project, tl, 101, 2.0).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(spans(&editor, tl, track)[1], (101, 4.0, 4.0, 3.0));
        editor.undo().unwrap();
        assert!(Command::slip_clip(&editor.project, tl, 101, -2.0).is_err());
        assert!(Command::slip_clip(&editor.project, tl, 101, 6.0).is_err());
        // Slide 101 by +1: neighbours' facing edges follow.
        let command = Command::slide_clip(&editor.project, tl, 101, 1.0).unwrap();
        editor.execute(command).unwrap();
        assert_eq!(
            spans(&editor, tl, track),
            vec![
                (100, 0.0, 5.0, 2.0),
                (101, 5.0, 4.0, 1.0),
                (102, 9.0, 3.0, 1.0),
            ]
        );
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        assert!(Command::slide_clip(&editor.project, tl, 100, 1.0).is_err());
        assert!(Command::slide_clip(&editor.project, tl, 102, 1.0).is_err());
        assert!(Command::slide_clip(&editor.project, tl, 101, 4.0).is_err());
        // Rate-stretch 102 (last clip) 4s -> 2s = 2x speed.
        let command = Command::rate_stretch_clip(&editor.project, tl, 102, 2.0).unwrap();
        assert_eq!(command.label(), "rate_stretch_clip");
        editor.execute(command).unwrap();
        let (_, stretched) = editor.project.timeline(tl).unwrap().find_clip(102).unwrap();
        assert_eq!(stretched.duration_secs, 2.0);
        assert_eq!(stretched.p1.speed, 2.0);
        assert_eq!(stretched.source_span_secs(), 4.0);
        editor.undo().unwrap();
        assert_eq!(canonical(&editor), canonical_project(&before));
        // Stretching slower into the next clip fails at apply,
        // no undo step; absurd speeds fail at build.
        let depth = editor.history_position();
        let command = Command::rate_stretch_clip(&editor.project, tl, 100, 6.0).unwrap();
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.history_position(), depth);
        assert!(Command::rate_stretch_clip(&editor.project, tl, 100, 0.5).is_err());
        assert!(Command::rate_stretch_clip(&editor.project, tl, 100, 0.0).is_err());
        // Slip/rate-stretch reject title clips explicitly.
        let mut title = clip(103, 12.0, 2.0);
        title.kind = ClipKind::Text;
        add(&mut editor, tl, track, title);
        assert!(Command::slip_clip(&editor.project, tl, 103, 1.0).is_err());
        assert!(Command::rate_stretch_clip(&editor.project, tl, 103, 1.0).is_err());
    }

    #[test]
    fn locked_track_rejects_edits_explicitly() {
        let (mut editor, tl, track, track2) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track, clip(101, 4.0, 4.0));
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track,
                old: (false, false),
                new: (true, false),
            })
            .unwrap();
        let depth = editor.history_position();
        let before = editor.project.clone();
        let attempts: Vec<Command> = vec![
            Command::AddClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(102, 8.0, 2.0),
            },
            Command::RemoveClip {
                timeline_id: tl,
                track_id: track,
                clip: clip(100, 0.0, 4.0),
            },
            Command::MoveClip {
                timeline_id: tl,
                clip_id: 100,
                from_track_id: track,
                to_track_id: track2,
                from_start_secs: 0.0,
                to_start_secs: 0.0,
            },
            Command::TrimClip {
                timeline_id: tl,
                clip_id: 100,
                old: (0.0, 4.0, 0.0),
                new: (0.0, 3.0, 0.0),
            },
            Command::SetOpacity {
                timeline_id: tl,
                clip_id: 100,
                old_opacity: 1.0,
                new_opacity: 0.5,
            },
            Command::insert_clip(&editor.project, tl, track, clip(103, 2.0, 1.0), 104).unwrap(),
            Command::overwrite_clip(&editor.project, tl, track, clip(105, 2.0, 1.0), 106).unwrap(),
            Command::lift_range(&editor.project, tl, track, 0.0, 4.0, 107).unwrap(),
            Command::extract_range(&editor.project, tl, track, 0.0, 4.0, 108).unwrap(),
            Command::roll_edit(&editor.project, tl, 100, 1.0).unwrap(),
            Command::slip_clip(&editor.project, tl, 100, 1.0).unwrap(),
            Command::rate_stretch_clip(&editor.project, tl, 100, 2.0).unwrap(),
        ];
        for attempt in attempts {
            let label = attempt.label();
            match editor.execute(attempt) {
                Err(CoreError::TrackLocked(id)) => assert_eq!(id, track, "{label}"),
                other => panic!("{label} on locked track: {other:?}"),
            }
        }
        // Nothing mutated, no undo steps created.
        assert_eq!(editor.project, before);
        assert_eq!(editor.history_position(), depth);
        // View switches still work on a locked track.
        editor
            .execute(Command::SetTrackFlags {
                timeline_id: tl,
                track_id: track,
                old: (true, false),
                new: (false, false),
            })
            .unwrap();
        // Unlock, then edits work again; lock state undoes.
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track,
                old: (true, false),
                new: (false, true),
            })
            .unwrap();
        let track_state = editor.project.timeline(tl).unwrap().track(track).unwrap();
        assert!(!track_state.locked && track_state.sync_lock);
        editor
            .execute(Command::TrimClip {
                timeline_id: tl,
                clip_id: 100,
                old: (0.0, 4.0, 0.0),
                new: (0.0, 3.0, 0.0),
            })
            .unwrap();
        // A sync-locked but locked track blocks insert shifts.
        add(&mut editor, tl, track2, clip(200, 6.0, 2.0));
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track,
                old: (false, true),
                new: (false, true),
            })
            .unwrap();
        editor
            .execute(Command::SetTrackLock {
                timeline_id: tl,
                track_id: track2,
                old: (false, false),
                new: (true, true),
            })
            .unwrap();
        // track is sync-locked; inserting on track2 is locked itself.
        let command =
            Command::insert_clip(&editor.project, tl, track2, clip(300, 0.0, 1.0), 301).unwrap();
        assert!(matches!(
            editor.execute(command),
            Err(CoreError::TrackLocked(id)) if id == track2
        ));
    }

    #[test]
    fn stale_range_and_trim_records_rejected_unchanged() {
        let (mut editor, tl, track, _) = editor_with_two_tracks();
        add(&mut editor, tl, track, clip(100, 0.0, 4.0));
        add(&mut editor, tl, track, clip(101, 4.0, 4.0));
        add(&mut editor, tl, track, clip(102, 8.0, 4.0));
        // Build a lift, then move a clip so the record is stale.
        let lift = Command::lift_range(&editor.project, tl, track, 3.0, 5.0, 200).unwrap();
        editor
            .execute(Command::MoveClip {
                timeline_id: tl,
                clip_id: 102,
                from_track_id: track,
                to_track_id: track,
                from_start_secs: 8.0,
                to_start_secs: 12.0,
            })
            .unwrap();
        // 102 is outside the lift range, so it still applies;
        // move 100 instead and the trimmed record goes stale.
        editor.undo().unwrap();
        editor
            .execute(Command::TrimClip {
                timeline_id: tl,
                clip_id: 100,
                old: (0.0, 4.0, 0.0),
                new: (0.0, 3.5, 0.0),
            })
            .unwrap();
        let before = editor.project.clone();
        let depth = editor.history_position();
        assert!(editor.execute(lift).is_err());
        assert_eq!(editor.project, before);
        assert_eq!(editor.history_position(), depth);
        // Stale roll record likewise.
        let roll = Command::RollEdit {
            timeline_id: tl,
            track_id: track,
            left_clip_id: 100,
            right_clip_id: 101,
            old: ((0.0, 4.0, 0.0), (4.0, 4.0, 0.0)),
            new: ((0.0, 5.0, 0.0), (5.0, 3.0, 1.0)),
        };
        assert!(editor.execute(roll).is_err());
        assert_eq!(editor.project, before);
    }
    #[test]
    fn set_track_mix_validates_amends_and_undoes() {
        let (mut editor, tl, track, _track2) = editor_with_two_tracks();
        let mix_of = |editor: &Editor| {
            let t = editor.project.timeline(tl).unwrap().track(track).unwrap();
            (t.gain, t.pan, t.solo)
        };
        assert_eq!(mix_of(&editor), (1.0, 0.0, false));
        // Invalid values rejected, no undo step.
        let depth = editor.history_position();
        assert!(editor
            .execute(Command::SetTrackMix {
                timeline_id: tl,
                track_id: track,
                old: (1.0, 0.0, false),
                new: (9.0, 0.0, false),
            })
            .is_err());
        assert_eq!(editor.history_position(), depth);
        editor
            .execute(Command::SetTrackMix {
                timeline_id: tl,
                track_id: track,
                old: (1.0, 0.0, false),
                new: (0.5, -0.5, true),
            })
            .unwrap();
        assert_eq!(mix_of(&editor), (0.5, -0.5, true));
        assert_eq!(
            Command::SetTrackMix {
                timeline_id: tl,
                track_id: track,
                old: (1.0, 0.0, false),
                new: (0.5, -0.5, true),
            }
            .label(),
            "set_track_mix"
        );
        // Fader drag amends the same undo step.
        assert!(editor.amend_last_set_track_mix(tl, track, (0.25, -0.5, true)));
        assert_eq!(mix_of(&editor), (0.25, -0.5, true));
        // Amend rejects invalid values and wrong tracks.
        assert!(!editor.amend_last_set_track_mix(tl, track, (99.0, 0.0, false)));
        assert!(!editor.amend_last_set_track_mix(tl, 9999, (1.0, 0.0, false)));
        // One undo returns to the pre-drag state.
        assert!(editor.undo().unwrap());
        assert_eq!(mix_of(&editor), (1.0, 0.0, false));
        assert!(editor.redo().unwrap());
        assert_eq!(mix_of(&editor), (0.25, -0.5, true));
    }
}

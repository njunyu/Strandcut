//! The edit-command layer: every edit is a typed [`Command`] that is
//! validated before it is applied and that knows its own inverse, so
//! undo/redo, batch edits (one undo step) and future API/MCP driving
//! all share this single path (spec sections 3 and 4.8).

use crate::model::{
    Clip, ClipId, ClipKind, Marker, MediaId, Project, TextStyle, TimelineId, TrackId,
};
use crate::p1::ClipP1;

/// A clip's full P1 state (volume/keyframes/effects/transition),
/// the unit [`Command::UpdateClipP1`] swaps atomically.
pub type ClipP1State = ClipP1;
use crate::{CoreError, Result};

/// Placement triple used by trim commands: (start, duration, source_in).
pub type ClipPlacement = (f64, f64, f64);

/// Media-source triple swapped by [`Command::SwapClipMedia`]:
/// (media_id, clip name, source_in_secs).
pub type ClipMediaRef = (Option<MediaId>, String, f64);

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
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, _) = timeline.find_clip(*clip_id)?;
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
                let timeline = project.timeline_mut(*timeline_id)?;
                let (track_id, _) = timeline.find_clip(*clip_id)?;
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
        }
    }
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
}

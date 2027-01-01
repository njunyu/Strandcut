//! Session impl split (engineering batch A): timeline.
use super::*;

impl Session {
    /// Split at the playhead: the selected clip if the playhead is
    /// inside it, otherwise the clip under the playhead on any track.
    /// Returns the new right-hand clip id.
    pub fn split_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let at = self.playhead_secs;
        let target = match self.selected_clip() {
            Some((_, clip)) if at > clip.start_secs && at < clip.end_secs() => Some(clip.id),
            _ => {
                let timeline = self
                    .editor
                    .project
                    .active_timeline()
                    .map_err(|e| e.to_string())?;
                timeline
                    .tracks
                    .iter()
                    .flat_map(|t| t.clips.iter())
                    .find(|c| at > c.start_secs && at < c.end_secs())
                    .map(|c| c.id)
            }
        }
        .ok_or_else(|| "no clip under the playhead to split".to_string())?;
        let new_clip_id = self.editor.project.alloc_id();
        let command =
            Command::split_clip(&self.editor.project, timeline_id, target, at, new_clip_id)
                .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(new_clip_id);
        self.mark_dirty();
        Ok(new_clip_id)
    }

    pub fn delete_selected(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        self.editor
            .execute(Command::RemoveClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = None;
        self.mark_dirty();
        Ok(())
    }

    /// Ripple-delete the selected clip: later clips on the same
    /// track shift left by its duration (one undo step). Other
    /// tracks are untouched (cross-track/linked ripple is a TODO
    /// until clip linking exists).
    pub fn ripple_delete_selected(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let clip_id = self
            .selected_clip
            .ok_or_else(|| "no clip selected".to_string())?;
        let command = Command::ripple_delete(&self.editor.project, timeline_id, clip_id)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = None;
        self.mark_dirty();
        Ok(())
    }

    /// Add a title clip at the playhead on the Titles track
    /// (created on top on first use; track creation itself is not
    /// yet a core command, same known limitation as the media
    /// library). Default duration 3s, default style. Fails if it
    /// would overlap an existing title.
    pub fn add_title_at_playhead(&mut self, text: &str) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let track_id = self.ensure_named_track(TITLE_TRACK_NAME, 0)?;
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Text,
            media_id: None,
            name: text.lines().next().unwrap_or("Title").trim().to_string(),
            start_secs: self.playhead_secs.max(0.0),
            duration_secs: TITLE_CLIP_DURATION_SECS,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(TextStyle::default()),
            opacity: 1.0,
            p1: Default::default(),
        };
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Edit the selected title's text/style (one undo step).
    pub fn update_selected_title(&mut self, text: String, style: TextStyle) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind != ClipKind::Text && clip.kind != ClipKind::Subtitle {
            return Err("selected clip is not a title".to_string());
        }
        self.editor
            .execute(Command::UpdateTitle {
                timeline_id,
                clip_id: clip.id,
                old_text: clip.text.clone(),
                new_text: Some(text),
                old_style: clip.text_style.clone(),
                new_style: Some(style),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Title clip under `time_secs` (topmost visible track first),
    /// for the preview overlay.
    pub fn title_at(&self, time_secs: f64) -> Option<Clip> {
        let timeline = self.editor.project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind == ClipKind::Text && time_secs >= c.start_secs && time_secs < c.end_secs()
            }) {
                return Some(clip.clone());
            }
        }
        None
    }

    /// Add a new numbered track to the active timeline.
    pub fn add_track(&mut self) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let id = self.editor.project.alloc_id();
        let timeline = self
            .editor
            .project
            .timeline_mut(timeline_id)
            .map_err(|e| e.to_string())?;
        let next_num = timeline.tracks.len() + 1;
        let name = format!("Track {next_num}");
        timeline.tracks.push(strandcut_core::Track::new(id, &name));
        self.mark_dirty();
        Ok(id)
    }

    /// Add a subtitle cue at the playhead on the Subtitles
    /// track (created below Titles on first use). Default
    /// 2s, subtitle style. Fails on overlap.
    pub fn add_subtitle_at_playhead(&mut self, text: &str) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        // Subtitles sit below Titles when both exist.
        let insert_index = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if timeline.tracks.first().map(|t| t.name.as_str()) == Some(TITLE_TRACK_NAME) {
                1
            } else {
                0
            }
        };
        let track_id = self.ensure_named_track(SUBTITLE_TRACK_NAME, insert_index)?;
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Subtitle,
            media_id: None,
            name: text.lines().next().unwrap_or("Subtitle").trim().to_string(),
            start_secs: self.playhead_secs.max(0.0),
            duration_secs: SUBTITLE_CLIP_DURATION_SECS,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(TextStyle::subtitle_default()),
            opacity: 1.0,
            p1: Default::default(),
        };
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Import parsed subtitle cues onto the Subtitles track
    /// as ONE undo step. Cues overlapping an existing subtitle
    /// (or an earlier imported cue) are skipped and counted —
    /// one track cannot overlap, and silently shifting cue
    /// timing would desync dialogue. Returns (added, skipped).
    pub fn import_subtitle_cues(
        &mut self,
        cues: &[strandcut_core::SubtitleCue],
    ) -> Result<(usize, usize), String> {
        let timeline_id = self.timeline_id()?;
        let insert_index = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if timeline.tracks.first().map(|t| t.name.as_str()) == Some(TITLE_TRACK_NAME) {
                1
            } else {
                0
            }
        };
        let track_id = self.ensure_named_track(SUBTITLE_TRACK_NAME, insert_index)?;
        let mut occupied: Vec<(f64, f64)> = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .track(track_id)
                .map_err(|e| e.to_string())?
                .clips
                .iter()
                .map(|c| (c.start_secs, c.end_secs()))
                .collect()
        };
        let mut commands = Vec::new();
        let mut skipped = 0usize;
        for cue in cues {
            if occupied
                .iter()
                .any(|(start, end)| cue.start_secs < *end && *start < cue.end_secs)
            {
                skipped += 1;
                continue;
            }
            occupied.push((cue.start_secs, cue.end_secs));
            let clip_id = self.editor.project.alloc_id();
            commands.push(Command::AddClip {
                timeline_id,
                track_id,
                clip: Clip {
                    id: clip_id,
                    kind: ClipKind::Subtitle,
                    media_id: None,
                    name: cue
                        .text
                        .lines()
                        .next()
                        .unwrap_or("Subtitle")
                        .trim()
                        .chars()
                        .take(40)
                        .collect(),
                    start_secs: cue.start_secs,
                    duration_secs: cue.end_secs - cue.start_secs,
                    source_in_secs: 0.0,
                    text: Some(cue.text.clone()),
                    text_style: Some(TextStyle::subtitle_default()),
                    opacity: 1.0,
                    p1: Default::default(),
                },
            });
        }
        let added = commands.len();
        if added > 0 {
            self.editor
                .execute_batch(commands)
                .map_err(|e| e.to_string())?;
            self.mark_dirty();
        }
        Ok((added, skipped))
    }

    /// Subtitle cue under `time_secs` (preview overlay).
    pub fn subtitle_at(&self, time_secs: f64) -> Option<Clip> {
        let timeline = self.editor.project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind == ClipKind::Subtitle
                    && time_secs >= c.start_secs
                    && time_secs < c.end_secs()
            }) {
                return Some(clip.clone());
            }
        }
        None
    }

    /// All subtitle cues on visible tracks, sorted (SRT/VTT
    /// export + counts).
    pub fn subtitle_cues(&self) -> Vec<strandcut_core::SubtitleCue> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        let mut cues: Vec<strandcut_core::SubtitleCue> = timeline
            .tracks
            .iter()
            .filter(|t| t.visible)
            .flat_map(|t| t.clips.iter())
            .filter(|c| c.kind == ClipKind::Subtitle)
            .filter_map(|c| {
                c.text.clone().filter(|t| !t.trim().is_empty()).map(|text| {
                    strandcut_core::SubtitleCue {
                        start_secs: c.start_secs,
                        end_secs: c.end_secs(),
                        text,
                    }
                })
            })
            .collect();
        cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        cues
    }

    /// Set the selected clip's constant speed: timeline
    /// duration rescales so the source span is preserved
    /// (2x = half duration), speed curve cleared. One undo
    /// step; slider drags coalesce. Errors (no change) when
    /// the grown clip would overlap the next clip — ripple
    /// shifting neighbours is deliberately not implicit.
    pub fn set_selected_speed(&mut self, speed: f64) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind == ClipKind::Text
            || clip.kind == ClipKind::Subtitle
            || clip.kind == ClipKind::Image
        {
            return Err("speed applies to video/audio clips".to_string());
        }
        let speed = speed.clamp(strandcut_core::SPEED_MIN, strandcut_core::SPEED_MAX);
        let span = clip.source_span_secs();
        let new_duration = span / speed;
        if (speed - clip.p1.speed).abs() < 1e-9 && !clip.p1.has_speed_curve() {
            return Ok(false);
        }
        let mut new_state = clip.p1.clone();
        new_state.speed = speed;
        new_state.keyframes.speed.clear();
        // Validate against neighbours before coalescing
        // (amend bypasses command validation).
        {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (track_id, _) = timeline.find_clip(clip.id).map_err(|e| e.to_string())?;
            let track = timeline.track(track_id).map_err(|e| e.to_string())?;
            let mut resized = clip.clone();
            resized.duration_secs = new_duration;
            track
                .check_no_overlap(&resized)
                .map_err(|_| "slower speed would overlap the next clip".to_string())?;
        }
        let now = Instant::now();
        let coalesce = self
            .last_speed_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self.editor.amend_last_set_clip_speed(
                timeline_id,
                clip.id,
                new_duration,
                new_state.clone(),
            )
        {
            self.last_speed_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_speed_edit = Some((clip.id, now));
        self.editor
            .execute(Command::SetClipSpeed {
                timeline_id,
                clip_id: clip.id,
                old: (clip.duration_secs, clip.p1.clone()),
                new: (new_duration, new_state),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Commit a drag move as ONE core `MoveClip` command (one undo
    /// step), possibly across tracks. No-op (returns false, no undo
    /// step, not dirty) when the clip ends where it started — a
    /// click or an Esc-cancelled drag must not dirty the project.
    pub fn move_clip(
        &mut self,
        clip_id: ClipId,
        to_track_index: usize,
        to_start_secs: f64,
    ) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let (from_track_id, to_track_id, from_start_secs) = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (from_track_id, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            let to_track = timeline
                .tracks
                .get(to_track_index)
                .ok_or_else(|| "target track does not exist".to_string())?;
            // Cross-track legality (titles <-> Titles track only),
            // enforced here as well as in the drag preview so no
            // caller can bypass it.
            if !crate::drag::track_accepts(
                clip.kind,
                &to_track.name,
                TITLE_TRACK_NAME,
                SUBTITLE_TRACK_NAME,
            ) {
                return Err(format!(
                    "{} clips cannot go on the {} track",
                    match clip.kind {
                        ClipKind::Text => "title",
                        ClipKind::Subtitle => "subtitle",
                        _ => "media",
                    },
                    to_track.name
                ));
            }
            (from_track_id, to_track.id, clip.start_secs)
        };
        if from_track_id == to_track_id && (to_start_secs - from_start_secs).abs() < 1e-9 {
            return Ok(false);
        }
        self.editor
            .execute(Command::MoveClip {
                timeline_id,
                clip_id,
                from_track_id,
                to_track_id,
                from_start_secs,
                to_start_secs,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(true)
    }

    /// Commit a drag trim as ONE core `TrimClip` command.
    /// `new` is (start, duration, source_in). No-op when unchanged.
    pub fn trim_clip(&mut self, clip_id: ClipId, new: (f64, f64, f64)) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let old = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            (clip.start_secs, clip.duration_secs, clip.source_in_secs)
        };
        if (new.0 - old.0).abs() < 1e-9
            && (new.1 - old.1).abs() < 1e-9
            && (new.2 - old.2).abs() < 1e-9
        {
            return Ok(false);
        }
        self.editor
            .execute(Command::TrimClip {
                timeline_id,
                clip_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(true)
    }

    /// Sequence markers on the active timeline, time-sorted.
    pub fn markers(&self) -> Vec<Marker> {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.markers_sorted().into_iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Add a marker at an explicit time (one undo step).
    pub fn add_marker(
        &mut self,
        time_secs: f64,
        duration_secs: f64,
        name: String,
        color: String,
    ) -> Result<MarkerId, String> {
        let timeline_id = self.timeline_id()?;
        let marker = Marker {
            id: self.editor.project.alloc_id(),
            time_secs,
            duration_secs,
            name,
            color,
        };
        let marker_id = marker.id;
        self.editor
            .execute(Command::AddMarker {
                timeline_id,
                marker,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(marker_id)
    }

    /// Add a point marker at the playhead (GUI M key / tray).
    pub fn add_marker_at_playhead(
        &mut self,
        name: String,
        color: String,
    ) -> Result<MarkerId, String> {
        self.add_marker(self.playhead_secs.max(0.0), 0.0, name, color)
    }

    /// Replace a marker's fields (one undo step; id fixed).
    pub fn update_marker(&mut self, new: Marker) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let old = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(new.id)
            .map_err(|e| e.to_string())?
            .clone();
        if old == new {
            return Ok(());
        }
        self.editor
            .execute(Command::UpdateMarker {
                timeline_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    pub fn delete_marker(&mut self, marker_id: MarkerId) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let marker = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(marker_id)
            .map_err(|e| e.to_string())?
            .clone();
        self.editor
            .execute(Command::RemoveMarker {
                timeline_id,
                marker,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Time of the next marker after the playhead, if any.
    pub fn next_marker_time(&self) -> Option<f64> {
        self.editor
            .project
            .active_timeline()
            .ok()?
            .next_marker_after(self.playhead_secs)
            .map(|m| m.time_secs)
    }

    /// Time of the previous marker before the playhead, if any.
    pub fn prev_marker_time(&self) -> Option<f64> {
        self.editor
            .project
            .active_timeline()
            .ok()?
            .prev_marker_before(self.playhead_secs)
            .map(|m| m.time_secs)
    }

    /// Q: ripple-trim the selected clip's head to the playhead
    /// (material before the playhead leaves the sequence, later
    /// same-track clips shift left). One undo step. The
    /// playhead must be strictly inside the selected clip and
    /// at least the minimum clip duration must remain.
    pub fn ripple_trim_selected_head(&mut self) -> Result<(), String> {
        self.ripple_trim_selected(true)
    }

    /// W: ripple-trim the selected clip's tail to the playhead.
    pub fn ripple_trim_selected_tail(&mut self) -> Result<(), String> {
        self.ripple_trim_selected(false)
    }

    pub(crate) fn ripple_trim_selected(&mut self, head: bool) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let at = self.playhead_secs;
        if at <= clip.start_secs || at >= clip.end_secs() {
            return Err("playhead is not inside the selected clip".to_string());
        }
        let remaining = if head {
            clip.end_secs() - at
        } else {
            at - clip.start_secs
        };
        if remaining < crate::drag::MIN_CLIP_DURATION_SECS {
            return Err(format!(
                "ripple trim would leave {remaining:.3}s, below the {:.1}s minimum clip duration",
                crate::drag::MIN_CLIP_DURATION_SECS
            ));
        }
        let command = if head {
            Command::ripple_trim_head(&self.editor.project, timeline_id, clip.id, at)
        } else {
            Command::ripple_trim_tail(&self.editor.project, timeline_id, clip.id, at)
        }
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// ,/. : nudge the selected clip by whole frames at the
    /// canvas frame rate (one undo step). Overlap or a negative
    /// start is an explicit error; nothing moves.
    pub fn nudge_selected(&mut self, frames: i32) -> Result<bool, String> {
        if frames == 0 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let to_start = clip.start_secs + frames as f64 / self.fps();
        if to_start < 0.0 {
            return Err("nudge would move the clip before 0".to_string());
        }
        self.editor
            .execute(Command::MoveClip {
                timeline_id,
                clip_id: clip.id,
                from_track_id: track_id,
                to_track_id: track_id,
                from_start_secs: clip.start_secs,
                to_start_secs: to_start,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Rolling edit on the selected clip's tail edit point.
    pub fn roll_selected(&mut self, delta_secs: f64) -> Result<bool, String> {
        if delta_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::roll_edit(&self.editor.project, timeline_id, clip_id, delta_secs)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Slip the selected clip's source window.
    pub fn slip_selected(&mut self, delta_source_secs: f64) -> Result<bool, String> {
        if delta_source_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::slip_clip(
            &self.editor.project,
            timeline_id,
            clip_id,
            delta_source_secs,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Slide the selected clip along its track.
    pub fn slide_selected(&mut self, delta_secs: f64) -> Result<bool, String> {
        if delta_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::slide_clip(&self.editor.project, timeline_id, clip_id, delta_secs)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Rate-stretch the selected clip to a new duration.
    pub fn rate_stretch_selected(&mut self, new_duration_secs: f64) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if (new_duration_secs - clip.duration_secs).abs() < 1e-9 {
            return Ok(false);
        }
        let command = Command::rate_stretch_clip(
            &self.editor.project,
            timeline_id,
            clip.id,
            new_duration_secs,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Toggle a track's locked (sync=false) or sync-lock
    /// (sync=true) switch from the track header, one undo
    /// step. Returns the new switch value.
    pub fn toggle_track_lock(&mut self, track_index: usize, sync: bool) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.locked, track.sync_lock);
        let new = if sync {
            (old.0, !old.1)
        } else {
            (!old.0, old.1)
        };
        let track_id = track.id;
        self.editor
            .execute(Command::SetTrackLock {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(if sync { new.1 } else { new.0 })
    }

    /// Slider-amend paths mutate directly, bypassing command
    /// validation; guard them with the same locked-track
    /// rejection the command layer applies.
    pub(crate) fn ensure_selected_unlocked(&self) -> Result<(), String> {
        let Some((track_id, _)) = self.selected_clip() else {
            return Ok(());
        };
        let timeline = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?;
        let track = timeline.track(track_id).map_err(|e| e.to_string())?;
        if track.locked {
            return Err(format!("track {} is locked; unlock it to edit", track.id));
        }
        Ok(())
    }
}

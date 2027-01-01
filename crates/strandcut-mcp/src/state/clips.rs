//! McpState impl split (engineering batch A): clips.
use super::*;

impl McpState {
    pub fn timeline_snapshot_json(&self) -> ToolResult {
        let project = self.project()?;
        let timeline = project.active_timeline().map_err(|e| e.to_string())?;
        let tracks: Vec<Value> = timeline
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                json!({
                    "id": track.id,
                    "index": index,
                    "name": track.name,
                    "visible": track.visible,
                    "muted": track.muted,
                    "clips": track.clips_sorted().iter().map(|clip| clip_json(clip, track.id)).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(json!({
            "timeline_id": timeline.id,
            "name": timeline.name,
            "canvas": {
                "width": timeline.width,
                "height": timeline.height,
                "fps": timeline.fps,
            },
            "duration_secs": timeline.duration_secs(),
            "dirty": self.dirty,
            "tracks": tracks,
            "markers": timeline.markers_sorted().iter().map(|m| marker_json(m)).collect::<Vec<_>>(),
        }))
    }

    pub fn clip_json_by_id(&self, clip_id: ClipId) -> ToolResult {
        let timeline = self
            .project()?
            .active_timeline()
            .map_err(|e| e.to_string())?;
        let (track_id, clip) = timeline
            .find_clip(clip_id)
            .map_err(|e| format!("{e}; call timeline_snapshot to list current clip ids"))?;
        Ok(clip_json(clip, track_id))
    }

    pub(crate) fn ensure_named_track(
        &mut self,
        name: &str,
        insert_index: usize,
    ) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let existing = {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .tracks
                .iter()
                .find(|t| t.name == name)
                .map(|t| t.id)
        };
        match existing {
            Some(id) => Ok(id),
            None => {
                let id = self.editor_mut()?.project.alloc_id();
                let timeline = self
                    .editor_mut()?
                    .project
                    .timeline_mut(timeline_id)
                    .map_err(|e| e.to_string())?;
                let at = insert_index.min(timeline.tracks.len());
                timeline.tracks.insert(at, Track::new(id, name));
                Ok(id)
            }
        }
    }

    pub(crate) fn subtitle_track(&mut self) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let insert_index = {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if timeline.tracks.first().map(|t| t.name.as_str()) == Some(TITLE_TRACK_NAME) {
                1
            } else {
                0
            }
        };
        self.ensure_named_track(SUBTITLE_TRACK_NAME, insert_index)
    }

    // ---- clip edits ------------------------------------------

    pub(crate) fn execute(&mut self, command: Command) -> Result<(), String> {
        self.editor_mut()?
            .execute(command)
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Batch variant: one undo step for the whole batch,
    /// rolled back atomically on failure.
    pub(crate) fn execute_batch(&mut self, commands: Vec<Command>) -> Result<(), String> {
        self.editor_mut()?
            .execute_batch(commands)
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    pub(crate) fn find_clip(&self, clip_id: ClipId) -> Result<(TrackId, Clip), String> {
        let timeline = self
            .project()?
            .active_timeline()
            .map_err(|e| e.to_string())?;
        let (track_id, clip) = timeline
            .find_clip(clip_id)
            .map_err(|e| format!("{e}; call timeline_snapshot to list current clip ids"))?;
        Ok((track_id, clip.clone()))
    }

    pub fn clip_move(
        &mut self,
        clip_id: ClipId,
        to_track_id: Option<TrackId>,
        to_start_secs: f64,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let (from_track_id, clip) = self.find_clip(clip_id)?;
        let to_track_id = to_track_id.unwrap_or(from_track_id);
        {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let to_track = timeline
                .track(to_track_id)
                .map_err(|e| format!("{e}; call timeline_snapshot to list track ids"))?;
            if !track_accepts(clip.kind, &to_track.name) {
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
        }
        self.execute(Command::MoveClip {
            timeline_id,
            clip_id,
            from_track_id,
            to_track_id,
            from_start_secs: clip.start_secs,
            to_start_secs,
        })?;
        self.clip_json_by_id(clip_id)
    }

    /// Trim by any subset of (start, duration, source_in);
    /// omitted fields keep their current values. Note the
    /// core placement triple is absolute, not delta-based.
    pub fn clip_trim(
        &mut self,
        clip_id: ClipId,
        start_secs: Option<f64>,
        duration_secs: Option<f64>,
        source_in_secs: Option<f64>,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self.find_clip(clip_id)?;
        let old = (clip.start_secs, clip.duration_secs, clip.source_in_secs);
        let new = (
            start_secs.unwrap_or(old.0),
            duration_secs.unwrap_or(old.1),
            source_in_secs.unwrap_or(old.2),
        );
        self.execute(Command::TrimClip {
            timeline_id,
            clip_id,
            old,
            new,
        })?;
        self.clip_json_by_id(clip_id)
    }

    pub fn clip_split(&mut self, clip_id: ClipId, at_secs: f64) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let new_clip_id = self.editor_mut()?.project.alloc_id();
        let command = Command::split_clip(
            &self.editor()?.project,
            timeline_id,
            clip_id,
            at_secs,
            new_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.execute(command)?;
        Ok(json!({
            "left": self.clip_json_by_id(clip_id)?,
            "right": self.clip_json_by_id(new_clip_id)?,
        }))
    }

    pub fn clip_delete(&mut self, clip_id: ClipId, ripple: bool) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        if ripple {
            let command = Command::ripple_delete(&self.editor()?.project, timeline_id, clip_id)
                .map_err(|e| e.to_string())?;
            let shifted = match &command {
                Command::RippleDeleteClip { shifted, .. } => shifted.len(),
                _ => 0,
            };
            self.execute(command)?;
            Ok(json!({
                "deleted_clip_id": clip_id,
                "ripple": true,
                "shifted_clips": shifted,
            }))
        } else {
            let (track_id, clip) = self.find_clip(clip_id)?;
            self.execute(Command::RemoveClip {
                timeline_id,
                track_id,
                clip,
            })?;
            Ok(json!({ "deleted_clip_id": clip_id, "ripple": false }))
        }
    }

    pub fn clip_set_opacity(&mut self, clip_id: ClipId, opacity: f64) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self.find_clip(clip_id)?;
        self.execute(Command::SetOpacity {
            timeline_id,
            clip_id,
            old_opacity: clip.opacity,
            new_opacity: opacity,
        })?;
        self.clip_json_by_id(clip_id)
    }

    /// Constant speed, source span preserved (2x = half the
    /// timeline duration), same semantics as the GUI slider.
    pub fn clip_set_speed(&mut self, clip_id: ClipId, speed: f64) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self.find_clip(clip_id)?;
        if matches!(
            clip.kind,
            ClipKind::Text | ClipKind::Subtitle | ClipKind::Image
        ) {
            return Err("speed applies to video/audio clips".into());
        }
        if !speed.is_finite()
            || !(strandcut_core::SPEED_MIN..=strandcut_core::SPEED_MAX).contains(&speed)
        {
            return Err(format!(
                "speed must be {}..={}, got {speed}",
                strandcut_core::SPEED_MIN,
                strandcut_core::SPEED_MAX
            ));
        }
        let new_duration = clip.source_span_secs() / speed;
        let mut new_state = clip.p1.clone();
        new_state.speed = speed;
        new_state.keyframes.speed.clear();
        self.execute(Command::SetClipSpeed {
            timeline_id,
            clip_id,
            old: (clip.duration_secs, clip.p1.clone()),
            new: (new_duration, new_state),
        })?;
        self.clip_json_by_id(clip_id)
    }
}

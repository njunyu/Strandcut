//! Session impl split (engineering batch A): source.
use super::*;

impl Session {
    // --- Source monitor + three-point editing (#2/#3) ---

    /// Load a library item into the Source monitor. Switching
    /// items resets position/marks; re-selecting the same
    /// item keeps them.
    pub fn select_source_media(&mut self, media_id: MediaId) -> Result<LibraryItem, String> {
        let item = self
            .library_items()
            .into_iter()
            .find(|item| item.media_id == media_id)
            .ok_or_else(|| format!("media item {media_id} not found"))?;
        if self.source.media_id != Some(media_id) {
            self.source.media_id = Some(media_id);
            self.source.position_secs = 0.0;
            self.source.in_secs = None;
            self.source.out_secs = None;
            self.source.playing = false;
        }
        self.source.source_active = true;
        Ok(item)
    }

    pub fn source_item(&self) -> Option<LibraryItem> {
        let media_id = self.source.media_id?;
        self.library_items()
            .into_iter()
            .find(|item| item.media_id == media_id)
    }

    /// Source duration for scrubbing/marks. Images use the
    /// default still-clip length; unknown durations stay
    /// `None` (marks still work, a full-range edit without an
    /// out mark then fails explicitly).
    pub fn source_duration_secs(&self) -> Option<f64> {
        let item = self.source_item()?;
        match item.kind {
            MediaKind::Image => Some(IMAGE_CLIP_DURATION_SECS),
            _ => item.duration_secs.filter(|d| *d > 0.0),
        }
    }

    pub fn set_source_position(&mut self, secs: f64) {
        let max = self.source_duration_secs().unwrap_or(f64::MAX);
        self.source.position_secs = secs.clamp(0.0, max);
    }

    /// Advance source playback by `elapsed` seconds; returns
    /// false when playback hit the out mark / source end and
    /// stopped. Silent preview (no audio path for source).
    pub fn advance_source_playback(&mut self, elapsed: f64) -> bool {
        if !self.source.playing {
            return false;
        }
        let end = self
            .source
            .out_secs
            .or_else(|| self.source_duration_secs())
            .unwrap_or(f64::MAX);
        self.source.position_secs += elapsed.max(0.0);
        if self.source.position_secs >= end {
            self.source.position_secs = end;
            self.source.playing = false;
            return false;
        }
        true
    }

    pub fn mark_source_in(&mut self) -> Result<(), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        self.source.in_secs = Some(self.source.position_secs);
        if self
            .source
            .out_secs
            .map(|out| out <= self.source.position_secs)
            == Some(true)
        {
            self.source.out_secs = None;
        }
        Ok(())
    }

    pub fn mark_source_out(&mut self) -> Result<(), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        self.source.out_secs = Some(self.source.position_secs);
        if self
            .source
            .in_secs
            .map(|inn| inn >= self.source.position_secs)
            == Some(true)
        {
            self.source.in_secs = None;
        }
        Ok(())
    }

    pub fn clear_source_marks(&mut self) {
        self.source.in_secs = None;
        self.source.out_secs = None;
    }

    /// Effective source range: marks, defaulting to the whole
    /// source. Errors explicitly when the duration is unknown
    /// and no out mark is set, or the range is empty.
    pub fn source_range(&self) -> Result<(f64, f64), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        let start = self.source.in_secs.unwrap_or(0.0);
        let end = match self.source.out_secs {
            Some(out) => out,
            None => self
                .source_duration_secs()
                .ok_or_else(|| "source duration unknown; mark an out point first".to_string())?,
        };
        if end <= start {
            return Err(format!("source range {start}..{end} is empty"));
        }
        Ok((start, end))
    }

    pub fn mark_program_in(&mut self) {
        self.source.program_in_secs = Some(self.playhead_secs);
        if self
            .source
            .program_out_secs
            .map(|out| out <= self.playhead_secs)
            == Some(true)
        {
            self.source.program_out_secs = None;
        }
    }

    pub fn mark_program_out(&mut self) {
        self.source.program_out_secs = Some(self.playhead_secs);
        if self
            .source
            .program_in_secs
            .map(|inn| inn >= self.playhead_secs)
            == Some(true)
        {
            self.source.program_in_secs = None;
        }
    }

    pub fn clear_program_marks(&mut self) {
        self.source.program_in_secs = None;
        self.source.program_out_secs = None;
    }

    pub fn program_range(&self) -> Option<(f64, f64)> {
        match (self.source.program_in_secs, self.source.program_out_secs) {
            (Some(start), Some(end)) if end > start => Some((start, end)),
            _ => None,
        }
    }

    /// Tracks a media clip may land on (not Titles/Subtitles).
    pub(crate) fn media_track_ids(&self) -> Vec<(TrackId, String)> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .iter()
            .filter(|t| t.name != TITLE_TRACK_NAME && t.name != SUBTITLE_TRACK_NAME)
            .map(|t| (t.id, t.name.clone()))
            .collect()
    }

    /// Patch/target track for a media kind: the patched track
    /// when it still exists and accepts media, else the first
    /// media track (the pre-patch append behaviour).
    pub fn target_track_id(&self, kind: MediaKind) -> Result<TrackId, String> {
        let candidates = self.media_track_ids();
        let patched = match kind {
            MediaKind::Audio => self.source.audio_target_track,
            _ => self.source.video_target_track,
        };
        if let Some(track_id) = patched {
            if candidates.iter().any(|(id, _)| *id == track_id) {
                return Ok(track_id);
            }
        }
        candidates
            .first()
            .map(|(id, _)| *id)
            .ok_or_else(|| "timeline has no media track".to_string())
    }

    /// Cycle the video/audio patch to the next media track;
    /// returns the new target track's name for the status bar.
    pub fn cycle_target_track(&mut self, video: bool) -> Result<String, String> {
        let candidates = self.media_track_ids();
        if candidates.is_empty() {
            return Err("timeline has no media track".into());
        }
        let kind = if video {
            MediaKind::Video
        } else {
            MediaKind::Audio
        };
        let current = self.target_track_id(kind)?;
        let index = candidates
            .iter()
            .position(|(id, _)| *id == current)
            .unwrap_or(0);
        let (next_id, next_name) = &candidates[(index + 1) % candidates.len()];
        if video {
            self.source.video_target_track = Some(*next_id);
        } else {
            self.source.audio_target_track = Some(*next_id);
        }
        Ok(next_name.clone())
    }

    /// Target track display name for the patch buttons.
    pub fn target_track_name(&self, video: bool) -> String {
        let kind = if video {
            MediaKind::Video
        } else {
            MediaKind::Audio
        };
        let Ok(track_id) = self.target_track_id(kind) else {
            return String::new();
        };
        self.media_track_ids()
            .into_iter()
            .find(|(id, _)| *id == track_id)
            .map(|(_, name)| name)
            .unwrap_or_default()
    }

    /// Build the clip a three-point edit would place at
    /// `start_secs` from the source range, plus its target
    /// track. Ids are allocated here; a rejected edit leaves
    /// a gap in the id sequence (same as append).
    pub(crate) fn build_source_clip(
        &mut self,
        start_secs: f64,
    ) -> Result<(Clip, TrackId, ClipId), String> {
        let item = self
            .source_item()
            .ok_or_else(|| "no source media selected".to_string())?;
        let (range_start, range_end) = self.source_range()?;
        let track_id = self.target_track_id(item.kind)?;
        let clip_id = self.editor.project.alloc_id();
        let split_clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: match item.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            },
            media_id: Some(item.media_id),
            name: item.name.clone(),
            start_secs,
            duration_secs: range_end - range_start,
            source_in_secs: range_start,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        Ok((clip, track_id, split_clip_id))
    }

    /// Insert edit: source range at the playhead on the
    /// patched target track, later clips shifting right.
    pub fn insert_source_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let (clip, track_id, split_clip_id) = self.build_source_clip(self.playhead_secs)?;
        let clip_id = clip.id;
        let command = Command::insert_clip(
            &self.editor.project,
            timeline_id,
            track_id,
            clip,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Overwrite edit: source range replaces the playhead
    /// range on the patched target track.
    pub fn overwrite_source_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let (clip, track_id, split_clip_id) = self.build_source_clip(self.playhead_secs)?;
        let clip_id = clip.id;
        let command = Command::overwrite_clip(
            &self.editor.project,
            timeline_id,
            track_id,
            clip,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Append the source range at the end of the patched
    /// target track (the library click's old behaviour, now
    /// an explicit Source-monitor action).
    pub fn append_source(&mut self) -> Result<ClipId, String> {
        let item = self
            .source_item()
            .ok_or_else(|| "no source media selected".to_string())?;
        let track_id = self.target_track_id(item.kind)?;
        let timeline_id = self.timeline_id()?;
        let end = self
            .editor
            .project
            .timeline(timeline_id)
            .map_err(|e| e.to_string())?
            .track(track_id)
            .map_err(|e| e.to_string())?
            .clips
            .iter()
            .map(|c| c.end_secs())
            .fold(0.0, f64::max);
        let (clip, _, _) = self.build_source_clip(end)?;
        let clip_id = clip.id;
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

    /// Range + track lift/extract act on: the program in/out
    /// range on the video target track when marked, else the
    /// selected clip's range on its own track.
    pub(crate) fn lift_extract_target(&self) -> Result<(TrackId, f64, f64), String> {
        if let Some((start, end)) = self.program_range() {
            return Ok((self.target_track_id(MediaKind::Video)?, start, end));
        }
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "mark a program range or select a clip first".to_string())?;
        Ok((track_id, clip.start_secs, clip.end_secs()))
    }

    /// Lift the program range / selected clip, leaving a gap.
    pub fn lift_range(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, start, end) = self.lift_extract_target()?;
        let split_clip_id = self.editor.project.alloc_id();
        let command = Command::lift_range(
            &self.editor.project,
            timeline_id,
            track_id,
            start,
            end,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.drop_stale_selection();
        self.mark_dirty();
        Ok(())
    }

    /// Extract the program range / selected clip, closing
    /// the gap (sync-locked tracks follow).
    pub fn extract_range(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, start, end) = self.lift_extract_target()?;
        let split_clip_id = self.editor.project.alloc_id();
        let command = Command::extract_range(
            &self.editor.project,
            timeline_id,
            track_id,
            start,
            end,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.drop_stale_selection();
        self.mark_dirty();
        Ok(())
    }

    // --- Trim tool group (#4) ---

    pub(crate) fn selected_clip_id(&self) -> Result<ClipId, String> {
        self.selected_clip
            .ok_or_else(|| "no clip selected".to_string())
    }
}

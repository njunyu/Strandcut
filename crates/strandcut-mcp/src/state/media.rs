//! McpState impl split (engineering batch A): media.
use super::*;

impl McpState {
    // ---- snapshots -------------------------------------------

    pub fn media_list_json(&self) -> ToolResult {
        let project = self.project()?;
        let items: Vec<Value> = project.media.iter().map(media_item_json).collect();
        Ok(json!({ "media": items }))
    }

    // ---- media library & clip placement ----------------------

    pub(crate) fn add_media_item(
        &mut self,
        path: &Path,
        info: &strandcut_media::MediaInfo,
    ) -> MediaId {
        let stored = stored_media_path(self.project_path.as_deref(), path);
        let editor = self.editor.as_mut().expect("project checked by caller");
        let media_id = editor.project.alloc_id();
        editor.project.media.push(MediaItem {
            id: media_id,
            path: stored,
            kind: info.kind,
            duration_secs: info.duration_secs,
            width: info.width,
            height: info.height,
        });
        media_id
    }

    /// Probe a file and register it in the media library.
    /// With `append`, also place a clip for it (the GUI
    /// import behavior); otherwise library-only.
    pub fn media_import(&mut self, path: &Path, append: bool) -> ToolResult {
        self.editor()?;
        if !path.exists() {
            return Err(format!(
                "media file {} does not exist; pass an absolute path to an \
                 existing video, audio, or image file",
                path.display()
            ));
        }
        let info = strandcut_media::probe_file(path).map_err(|e| {
            format!(
                "cannot probe {}: {e}; is it a supported media file and is \
                 FFmpeg available?",
                path.display()
            )
        })?;
        // Images probe with no duration; give them the GUI's
        // still-image classification by extension so a PNG
        // does not land as a zero-length video.
        let info = classify_image_by_extension(path, info);
        let media_id = self.add_media_item(path, &info);
        self.mark_dirty();
        let media = media_item_json(
            self.project()?
                .media_item(media_id)
                .map_err(|e| e.to_string())?,
        );
        let mut result = json!({
            "media": media,
            "probe": {
                "kind": kind_str(info.kind),
                "duration_secs": info.duration_secs,
                "width": info.width,
                "height": info.height,
                "fps": info.fps,
                "has_video": info.has_video,
                "has_audio": info.has_audio,
            },
        });
        if append {
            let clip = self.add_media_clip(media_id, None, None, None, 0.0)?;
            result["clip"] = clip;
        }
        Ok(result)
    }

    /// Place a clip for a library item. Defaults mirror the
    /// GUI: first media track, appended at its end, full
    /// source duration (5s for images).
    pub fn add_media_clip(
        &mut self,
        media_id: MediaId,
        track_id: Option<TrackId>,
        start_secs: Option<f64>,
        duration_secs: Option<f64>,
        source_in_secs: f64,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let media = self
            .project()?
            .media_item(media_id)
            .map_err(|e| format!("{e}; call media_list to see library ids"))?
            .clone();
        let (track_id, append_start) = {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let track = match track_id {
                Some(id) => timeline
                    .track(id)
                    .map_err(|e| format!("{e}; call timeline_snapshot to list track ids"))?,
                None => timeline
                    .tracks
                    .iter()
                    .find(|t| {
                        t.name != TITLE_TRACK_NAME
                            && t.name != SUBTITLE_TRACK_NAME
                            && t.name != VOICEOVER_TRACK_NAME
                    })
                    .or_else(|| timeline.tracks.first())
                    .ok_or_else(|| "timeline has no tracks".to_string())?,
            };
            if track.name == TITLE_TRACK_NAME || track.name == SUBTITLE_TRACK_NAME {
                return Err(format!(
                    "media clips cannot go on the {} track; pick a media track \
                     from timeline_snapshot",
                    track.name
                ));
            }
            let end = track.clips.iter().map(|c| c.end_secs()).fold(0.0, f64::max);
            (track.id, end)
        };
        let duration_secs = match duration_secs {
            Some(d) => d,
            None => match media.kind {
                MediaKind::Image => IMAGE_CLIP_DURATION_SECS,
                _ => media
                    .duration_secs
                    .filter(|d| *d > 0.0)
                    .ok_or_else(|| format!("could not determine duration of {}", media.path))?,
            },
        };
        let clip_id = self.editor_mut()?.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: match media.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            },
            media_id: Some(media_id),
            name: clip_display_name(Path::new(&media.path)),
            start_secs: start_secs.unwrap_or(append_start),
            duration_secs,
            source_in_secs,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        self.execute(Command::AddClip {
            timeline_id,
            track_id,
            clip,
        })?;
        self.clip_json_by_id(clip_id)
    }

    pub fn track_add(&mut self, name: &str, index: Option<usize>) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let track_id = self.editor_mut()?.project.alloc_id();
        let timeline = self
            .editor_mut()?
            .project
            .timeline_mut(timeline_id)
            .map_err(|e| e.to_string())?;
        let at = index
            .unwrap_or(timeline.tracks.len())
            .min(timeline.tracks.len());
        timeline.tracks.insert(at, Track::new(track_id, name));
        self.mark_dirty();
        Ok(json!({ "track_id": track_id, "index": at, "name": name }))
    }

    // ---- AI landing helpers (shared with ai.rs) ---------------

    /// Land a generated voiceover wav on the Voiceover track
    /// (created at the bottom on first use), one undo step.
    pub(crate) fn add_voiceover_clip(
        &mut self,
        path: &Path,
        at_secs: f64,
        name: &str,
    ) -> Result<ClipId, String> {
        if !at_secs.is_finite() || at_secs < 0.0 {
            return Err(format!(
                "voiceover position {at_secs} must be finite and >= 0"
            ));
        }
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        if !info.has_audio {
            return Err(format!("{} has no audio stream", path.display()));
        }
        let duration_secs = info
            .duration_secs
            .filter(|d| *d > 0.0)
            .ok_or_else(|| format!("could not determine duration of {}", path.display()))?;
        let timeline_id = self.timeline_id()?;
        {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if let Some(track) = timeline
                .tracks
                .iter()
                .find(|t| t.name == VOICEOVER_TRACK_NAME)
            {
                let end_secs = at_secs + duration_secs;
                if let Some(other) = track
                    .clips
                    .iter()
                    .find(|c| at_secs < c.end_secs() && c.start_secs < end_secs)
                {
                    return Err(format!(
                        "voiceover at {at_secs:.2}s would overlap clip {} \
                         ({:.2}..{:.2}s) on the {VOICEOVER_TRACK_NAME} track; \
                         pick another start_secs",
                        other.id,
                        other.start_secs,
                        other.end_secs()
                    ));
                }
            }
        }
        let media_id = self.add_media_item(path, &info);
        let track_id = self.ensure_named_track(VOICEOVER_TRACK_NAME, usize::MAX)?;
        let clip_id = self.editor_mut()?.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Audio,
            media_id: Some(media_id),
            name: if name.trim().is_empty() {
                clip_display_name(path)
            } else {
                name.to_string()
            },
            start_secs: at_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        self.execute(Command::AddClip {
            timeline_id,
            track_id,
            clip,
        })?;
        Ok(clip_id)
    }

    /// Land separated vocals/accompaniment wavs on their
    /// own tracks (Vocals above Accompaniment, created at
    /// the bottom on first use), aligned to the original
    /// clip's start/duration and inheriting its speed and
    /// volume (static + keyframed) so retimed clips stay in
    /// sync; optionally mute the original (volume 0,
    /// volume keyframes cleared). The whole landing is one
    /// undo step. Overlap on either stem track is an
    /// explicit error before anything mutates.
    pub(crate) fn add_separated_clips(
        &mut self,
        original_clip_id: ClipId,
        vocals_path: &Path,
        accompaniment_path: &Path,
        mute_original: bool,
    ) -> Result<(ClipId, ClipId), String> {
        let timeline_id = self.timeline_id()?;
        let (_, original) = self.find_clip(original_clip_id)?;
        for (path, track_name) in [
            (vocals_path, VOCALS_TRACK_NAME),
            (accompaniment_path, ACCOMPANIMENT_TRACK_NAME),
        ] {
            let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
            if !info.has_audio {
                return Err(format!("{} has no audio stream", path.display()));
            }
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if let Some(track) = timeline.tracks.iter().find(|t| t.name == track_name) {
                if let Some(other) = track.clips.iter().find(|c| {
                    original.start_secs < c.end_secs() && c.start_secs < original.end_secs()
                }) {
                    return Err(format!(
                        "separation of clip {original_clip_id} ({:.2}..{:.2}s) would overlap clip {} ({:.2}..{:.2}s) on the {track_name} track; move or delete that clip first",
                        original.start_secs,
                        original.end_secs(),
                        other.id,
                        other.start_secs,
                        other.end_secs()
                    ));
                }
            }
        }
        let vocals_info = strandcut_media::probe_file(vocals_path).map_err(|e| e.to_string())?;
        let acc_info =
            strandcut_media::probe_file(accompaniment_path).map_err(|e| e.to_string())?;
        let vocals_media = self.add_media_item(vocals_path, &vocals_info);
        let acc_media = self.add_media_item(accompaniment_path, &acc_info);
        // Accompaniment first at the very bottom, then
        // Vocals inserted above it (both append below any
        // existing tracks, Voiceover included).
        let acc_track = self.ensure_named_track(ACCOMPANIMENT_TRACK_NAME, usize::MAX)?;
        let vocals_index = {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .tracks
                .iter()
                .position(|t| t.id == acc_track)
                .unwrap_or(timeline.tracks.len())
        };
        let vocals_track = self.ensure_named_track(VOCALS_TRACK_NAME, vocals_index)?;
        let stem_p1 = |original: &Clip| {
            let mut p1 = strandcut_core::ClipP1::default();
            p1.volume = original.p1.volume;
            p1.speed = original.p1.speed;
            p1.keyframes.volume = original.p1.keyframes.volume.clone();
            p1.keyframes.speed = original.p1.keyframes.speed.clone();
            p1
        };
        let vocals_id = self.editor_mut()?.project.alloc_id();
        let acc_id = self.editor_mut()?.project.alloc_id();
        let stem_clip = |id, media_id, suffix: &str| Clip {
            id,
            kind: ClipKind::Audio,
            media_id: Some(media_id),
            name: format!("{} {suffix}", original.name),
            start_secs: original.start_secs,
            duration_secs: original.duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: stem_p1(&original),
        };
        let mut commands = vec![
            Command::AddClip {
                timeline_id,
                track_id: vocals_track,
                clip: stem_clip(vocals_id, vocals_media, "vocals"),
            },
            Command::AddClip {
                timeline_id,
                track_id: acc_track,
                clip: stem_clip(acc_id, acc_media, "accompaniment"),
            },
        ];
        if mute_original {
            let mut muted = original.p1.clone();
            muted.volume = 0.0;
            muted.keyframes.volume.clear();
            if muted != original.p1 {
                commands.push(Command::UpdateClipP1 {
                    timeline_id,
                    clip_id: original_clip_id,
                    old: original.p1.clone(),
                    new: muted,
                });
            }
        }
        self.execute_batch(commands)?;
        Ok((vocals_id, acc_id))
    }

    /// Swap a media clip's source to a generated file (AI
    /// denoise/matte/upscale/stabilize), one undo step; the
    /// original file and library entry stay untouched.
    pub(crate) fn replace_clip_media(
        &mut self,
        clip_id: ClipId,
        path: &Path,
        reset_source_in: bool,
    ) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self.find_clip(clip_id)?;
        if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
            return Err("title/subtitle clips have no media source to replace".into());
        }
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        let info = classify_image_by_extension(path, info);
        let media_id = self.add_media_item(path, &info);
        let new_source_in = if reset_source_in {
            0.0
        } else {
            clip.source_in_secs
        };
        self.execute(Command::SwapClipMedia {
            timeline_id,
            clip_id,
            old: (clip.media_id, clip.name.clone(), clip.source_in_secs),
            new: (Some(media_id), clip_display_name(path), new_source_in),
        })
    }

    /// (clip snapshot, absolute source path) for AI tools.
    pub(crate) fn clip_media_source(&self, clip_id: ClipId) -> Result<(Clip, PathBuf), String> {
        let (_, clip) = self.find_clip(clip_id)?;
        let media_id = clip
            .media_id
            .ok_or_else(|| format!("clip {clip_id} has no media source"))?;
        let media = self
            .project()?
            .media_item(media_id)
            .map_err(|e| e.to_string())?;
        let path = resolve_media_path(&self.media_base(), &media.path);
        let path = std::path::absolute(&path).unwrap_or(path);
        Ok((clip, path))
    }
}

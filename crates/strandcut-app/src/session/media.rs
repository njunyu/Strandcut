//! Session impl split (engineering batch A): media.
use super::*;

impl Session {
    /// Import one media file: probe it, add it to the media library
    /// and append a clip at the end of the first track. The clip add
    /// is a core command (undoable). The media-library entry itself
    /// is not yet a command in core, so undoing the import removes
    /// the clip but leaves the library entry — noted as a P0 TODO in
    /// the README.
    pub fn import_media(&mut self, path: &Path) -> Result<ClipId, String> {
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        let media_id = self.add_media_item(path, &info);
        self.append_media_clip(media_id)
    }

    /// Register a probed file in the media library (path stored
    /// relative to the project dir when under it). Library entry
    /// creation is not a core command (known limitation, same as
    /// track creation): undoing the clip edit that follows leaves
    /// the entry behind.
    pub(crate) fn add_media_item(
        &mut self,
        path: &Path,
        info: &strandcut_media::MediaInfo,
    ) -> MediaId {
        let media_id = self.editor.project.alloc_id();
        self.editor.project.media.push(MediaItem {
            id: media_id,
            path: stored_media_path(self.project_path.as_deref(), path),
            kind: info.kind,
            duration_secs: info.duration_secs,
            width: info.width,
            height: info.height,
        });
        media_id
    }

    /// Media-library rows for the library pane: id, display
    /// name, kind and probed duration/dimensions, in import
    /// order.
    pub fn library_items(&self) -> Vec<LibraryItem> {
        self.editor
            .project
            .media
            .iter()
            .map(|media| LibraryItem {
                media_id: media.id,
                name: clip_display_name(Path::new(&media.path)),
                kind: media.kind,
                duration_secs: media.duration_secs,
                width: media.width,
                height: media.height,
            })
            .collect()
    }

    /// Append a clip for an existing library item at the end of
    /// the first non-title track (library-pane click). Undoable
    /// like every timeline edit.
    pub fn append_media_clip(&mut self, media_id: MediaId) -> Result<ClipId, String> {
        let media = self
            .editor
            .project
            .media_item(media_id)
            .map_err(|e| e.to_string())?
            .clone();
        let timeline_id = self.timeline_id()?;
        let (track_id, start_secs) = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            // Media goes on the first non-title track (the Titles
            // track, when present, sits on top).
            let track = timeline
                .tracks
                .iter()
                .find(|t| {
                    t.name != TITLE_TRACK_NAME
                        && t.name != SUBTITLE_TRACK_NAME
                        && t.name != VOICEOVER_TRACK_NAME
                })
                .or_else(|| timeline.tracks.first())
                .ok_or_else(|| "timeline has no tracks".to_string())?;
            let end = track.clips.iter().map(|c| c.end_secs()).fold(0.0, f64::max);
            (track.id, end)
        };
        let duration_secs = match media.kind {
            MediaKind::Image => IMAGE_CLIP_DURATION_SECS,
            _ => media
                .duration_secs
                .filter(|d| *d > 0.0)
                .ok_or_else(|| format!("could not determine duration of {}", media.path))?,
        };
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: match media.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            },
            media_id: Some(media_id),
            name: clip_display_name(Path::new(&media.path)),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        let timeline_was_empty = self
            .editor
            .project
            .timeline(timeline_id)
            .map(|tl| tl.tracks.iter().all(|t| t.clips.is_empty()))
            .unwrap_or(false);
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        // Auto-match canvas dimensions on the very first visual
        // clip added to an empty timeline so vertical footage
        // fills the preview without black bars.
        if timeline_was_empty && matches!(media.kind, MediaKind::Video | MediaKind::Image) {
            if let (Some(w), Some(h)) = (media.width, media.height) {
                if w > 0 && h > 0 {
                    let (old_w, old_h, fps) = self.canvas();
                    // Floor to even first: odd source dims (e.g.
                    // 321x241 captures) would be rejected by canvas
                    // validation and the match would silently no-op.
                    let (w, h) = (even_floor_dim(w), even_floor_dim(h));
                    if old_w != w || old_h != h {
                        let _ = self.set_canvas(w, h, fps);
                    }
                }
            }
        }
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Clip containing `time_secs` on track row `track_index`
    /// (half-open interval, so a boundary belongs to the right clip).
    pub fn clip_at(&self, track_index: usize, time_secs: f64) -> Option<ClipId> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let track = timeline.tracks.get(track_index)?;
        track
            .clips
            .iter()
            .find(|c| time_secs >= c.start_secs && time_secs < c.end_secs())
            .map(|c| c.id)
    }

    pub fn selected_clip(&self) -> Option<(TrackId, Clip)> {
        let clip_id = self.selected_clip?;
        let timeline = self.editor.project.active_timeline().ok()?;
        let (track_id, clip) = timeline.find_clip(clip_id).ok()?;
        Some((track_id, clip.clone()))
    }

    /// Text of the selected clip (title/subtitle), if it has any.
    /// The TTS flow reads the selected cue/title text from here.
    pub fn selected_clip_text(&self) -> Option<String> {
        self.selected_clip().and_then(|(_, clip)| clip.text)
    }

    /// Selected clip snapshot plus its source file as an absolute
    /// path (relative stored paths resolved against the project
    /// dir, then made absolute without touching the filesystem,
    /// so a missing source still yields its would-be location).
    /// `None` when nothing is selected, the clip has no media
    /// (title/subtitle), or its media entry is gone. The AI
    /// denoise / background-removal flows read source_in /
    /// duration / speed off the clip snapshot.
    pub fn selected_media_info(&self) -> Option<(Clip, PathBuf)> {
        let (_, clip) = self.selected_clip()?;
        let path = self.media_path(clip.media_id?)?;
        let path = std::path::absolute(&path).unwrap_or(path);
        Some((clip, path))
    }

    /// Land a generated voiceover file (local-AI TTS wav) on the
    /// timeline at `at_secs`: probe it, register it in the media
    /// library, and `AddClip` an audio clip on the "Voiceover"
    /// track (created at the BOTTOM of the track list on first
    /// use, reused afterwards; track creation itself is not a
    /// core command, same known limitation as Titles). The new
    /// clip becomes the selection. One undo step for the clip.
    ///
    /// Overlap with an existing voiceover clip is an error and
    /// nothing is moved or shifted to make room — the caller
    /// picks another position. `name` labels the clip; empty
    /// falls back to the file stem.
    pub fn add_voiceover_clip(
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
        // Overlap pre-check against the existing Voiceover track
        // (if any) BEFORE registering media / creating anything,
        // so a rejected placement leaves no orphan library entry;
        // the AddClip command below still validates for real.
        {
            let timeline = self
                .editor
                .project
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
                         ({:.2}..{:.2}s) on the {VOICEOVER_TRACK_NAME} track",
                        other.id,
                        other.start_secs,
                        other.end_secs()
                    ));
                }
            }
        }
        let media_id = self.add_media_item(path, &info);
        // Bottom of the track list = end of `tracks`.
        let track_id = self.ensure_named_track(VOICEOVER_TRACK_NAME, usize::MAX)?;
        let clip_id = self.editor.project.alloc_id();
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

    /// Land separated vocals/accompaniment wavs (local-AI
    /// separation) on their own tracks aligned to the
    /// original clip: same start/duration, inheriting its
    /// speed and volume (static + keyframed) so retimed
    /// clips stay in sync; optionally mute the original
    /// (volume 0, volume keyframes cleared, clip kept).
    /// One undo step for the whole landing; the vocals clip
    /// becomes the selection. Stem-track overlap with an
    /// existing clip is an explicit error before anything
    /// mutates. `vocals_suffix`/`accompaniment_suffix` are
    /// the localized clip-name suffixes. Mirrors the MCP
    /// `add_separated_clips` semantics.
    pub fn add_separated_clips(
        &mut self,
        original_clip_id: ClipId,
        vocals_path: &Path,
        accompaniment_path: &Path,
        mute_original: bool,
        vocals_suffix: &str,
        accompaniment_suffix: &str,
    ) -> Result<(ClipId, ClipId), String> {
        let timeline_id = self.timeline_id()?;
        let original = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .find_clip(original_clip_id)
                .map(|(_, clip)| clip.clone())
                .map_err(|e| e.to_string())?
        };
        for (path, track_name) in [
            (vocals_path, VOCALS_TRACK_NAME),
            (accompaniment_path, ACCOMPANIMENT_TRACK_NAME),
        ] {
            let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
            if !info.has_audio {
                return Err(format!("{} has no audio stream", path.display()));
            }
            let timeline = self
                .editor
                .project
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
        // Accompaniment at the very bottom, Vocals above it.
        let acc_track = self.ensure_named_track(ACCOMPANIMENT_TRACK_NAME, usize::MAX)?;
        let vocals_index = {
            let timeline = self
                .editor
                .project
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
        let vocals_id = self.editor.project.alloc_id();
        let acc_id = self.editor.project.alloc_id();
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
                clip: stem_clip(vocals_id, vocals_media, vocals_suffix),
            },
            Command::AddClip {
                timeline_id,
                track_id: acc_track,
                clip: stem_clip(acc_id, acc_media, accompaniment_suffix),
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
        self.editor
            .execute_batch(commands)
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(vocals_id);
        self.mark_dirty();
        Ok((vocals_id, acc_id))
    }

    /// Replace the selected media clip's source with a generated
    /// file (local-AI denoise / background removal): probe the
    /// new file, register it in the library, and swap the clip's
    /// (media_id, name, source_in) via `Command::SwapClipMedia`
    /// as ONE undo step — undo restores the original source, and
    /// the original file/library entry are never touched. Clip
    /// start, duration, kind, speed and the whole P1 state are
    /// unchanged; the clip keeps its name replaced by the new
    /// file's stem. `reset_source_in` starts the new source at
    /// 0 (generated file already trimmed to the clip span);
    /// otherwise the clip's current source_in carries over
    /// (generated file is a full-length replacement).
    ///
    /// Errors when nothing is selected or the selected clip is
    /// a title/subtitle (no media source to replace).
    pub fn replace_selected_media(
        &mut self,
        path: &Path,
        reset_source_in: bool,
    ) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
            return Err("selected clip is a title/subtitle and has no media to replace".into());
        }
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        let media_id = self.add_media_item(path, &info);
        let new_source_in = if reset_source_in {
            0.0
        } else {
            clip.source_in_secs
        };
        self.editor
            .execute(Command::SwapClipMedia {
                timeline_id,
                clip_id: clip.id,
                old: (clip.media_id, clip.name.clone(), clip.source_in_secs),
                new: (Some(media_id), clip_display_name(path), new_source_in),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Preview source at the playhead: the topmost visible track's
    /// media clip under the playhead. (P0 single-track preview; the
    /// production renderer composites all tracks, spec 4.6/5.)
    pub fn preview_source_at(&self, time_secs: f64) -> Option<PreviewSource> {
        let project = &self.editor.project;
        let timeline = project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind != ClipKind::Text
                    && c.kind != ClipKind::Subtitle
                    && time_secs >= c.start_secs
                    && time_secs < c.end_secs()
            }) {
                let media_id = clip.media_id?;
                let media = project.media_item(media_id).ok()?;
                let path = resolve_media_path(&self.media_base(), &media.path);
                return Some(PreviewSource {
                    clip_id: clip.id,
                    media_id,
                    track_index: timeline
                        .tracks
                        .iter()
                        .position(|t| t.id == track.id)
                        .unwrap_or(0),
                    kind: clip.kind,
                    clip: clip.clone(),
                    transition_weight: 1.0,
                    path,
                    source_time_secs: if clip.kind == ClipKind::Image {
                        0.0
                    } else {
                        clip.source_time_at(time_secs)
                    },
                });
            }
        }
        None
    }

    /// All media-library items with resolved paths and probed
    /// dimensions (proxy manager input: it decides by size which
    /// ones need proxies). Export never uses proxy paths; this
    /// is only for preview/playback resolution in the GUI.
    pub fn media_items(&self) -> Vec<(MediaId, PathBuf, Option<u32>, Option<u32>)> {
        let media_base = self.media_base();
        self.editor
            .project
            .media
            .iter()
            .map(|media| {
                (
                    media.id,
                    resolve_media_path(&media_base, &media.path),
                    media.width,
                    media.height,
                )
            })
            .collect()
    }

    /// Resolved original path for one media item, if present.
    pub fn media_path(&self, media_id: MediaId) -> Option<PathBuf> {
        let media = self.editor.project.media_item(media_id).ok()?;
        Some(resolve_media_path(&self.media_base(), &media.path))
    }

    /// Remove an imported media item from the library when no
    /// clip on any timeline still references it.
    pub fn remove_media_asset(&mut self, media_id: MediaId) -> Result<(), String> {
        let in_use = self.editor.project.timelines.iter().any(|tl| {
            tl.tracks
                .iter()
                .any(|t| t.clips.iter().any(|c| c.media_id == Some(media_id)))
        });
        if in_use {
            return Err("media is used on the timeline; remove its clips first".to_string());
        }
        let before = self.editor.project.media.len();
        self.editor.project.media.retain(|m| m.id != media_id);
        if self.editor.project.media.len() == before {
            return Err("media item not found".to_string());
        }
        self.mark_dirty();
        Ok(())
    }

    /// All clip spans on every track (drag snap/collision input).
    pub fn all_clip_spans(&self) -> Vec<crate::drag::ClipSpan> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .map(|c| crate::drag::ClipSpan {
                clip_id: c.id,
                start_secs: c.start_secs,
                end_secs: c.end_secs(),
            })
            .collect()
    }

    /// Clip spans on one track row (drag collision input).
    pub fn track_clip_spans(&self, track_index: usize) -> Vec<crate::drag::ClipSpan> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .get(track_index)
            .map(|t| {
                t.clips
                    .iter()
                    .map(|c| crate::drag::ClipSpan {
                        clip_id: c.id,
                        start_secs: c.start_secs,
                        end_secs: c.end_secs(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Source-media duration for a clip, when known (trim limit).
    /// Titles and images have no source limit (`None`).
    pub fn clip_source_duration(&self, clip: &Clip) -> Option<f64> {
        if clip.kind == ClipKind::Text
            || clip.kind == ClipKind::Subtitle
            || clip.kind == ClipKind::Image
        {
            return None;
        }
        let media_id = clip.media_id?;
        self.editor
            .project
            .media_item(media_id)
            .ok()
            .and_then(|m| m.duration_secs)
    }
}

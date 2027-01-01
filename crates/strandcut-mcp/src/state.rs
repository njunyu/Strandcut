//! One MCP editing session: a core [`Editor`] plus the
//! project path and dirty flag, mirroring the GUI session's
//! semantics (same track conventions, same generated-media
//! placement, same undo rules) without the Slint shell.
//!
//! Every timeline mutation goes through core commands, so
//! MCP edits are validated and undoable exactly like GUI
//! edits. The two known non-command creations (media-library
//! entries, named tracks) behave the same as in the GUI:
//! undoing the clip edit that follows leaves them behind.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use strandcut_core::{
    load_project, parse_subtitles, save_project_atomic, serialize_subtitles, Clip, ClipId,
    ClipKind, Command, Editor, ExportPreferences, Marker, MarkerId, MediaId, MediaItem, MediaKind,
    Project, SubtitleCue, SubtitleFormat, TextStyle, TimelineId, Track, TrackId,
};

pub const TITLE_TRACK_NAME: &str = "Titles";
pub const SUBTITLE_TRACK_NAME: &str = "Subtitles";
pub const VOICEOVER_TRACK_NAME: &str = "Voiceover";
pub const VOCALS_TRACK_NAME: &str = "Vocals";
pub const ACCOMPANIMENT_TRACK_NAME: &str = "Accompaniment";
pub const IMAGE_CLIP_DURATION_SECS: f64 = 5.0;
pub const TITLE_CLIP_DURATION_SECS: f64 = 3.0;
pub const SUBTITLE_CLIP_DURATION_SECS: f64 = 2.0;

pub type ToolResult = Result<Value, String>;

/// The session an MCP server process drives. At most one
/// project is open; `project_new` / `project_open` replace
/// it (refusing to drop unsaved changes unless the caller
/// explicitly discards them).
#[derive(Default)]
pub struct McpState {
    editor: Option<Editor>,
    project_path: Option<PathBuf>,
    dirty: bool,
}

impl McpState {
    pub fn new() -> Self {
        McpState::default()
    }

    /// Start with a project already open (the
    /// `strandcut mcp <project>` launch argument).
    pub fn open_initial(path: &Path) -> Result<Self, String> {
        let project = load_project(path).map_err(|e| e.to_string())?;
        // A project file without a usable active timeline
        // cannot drive a session; reject it up front instead
        // of opening a session every tool then fails on.
        project.active_timeline().map_err(|e| {
            format!(
                "cannot open project {}: {e}; the project file has no usable \
                 active timeline",
                path.display()
            )
        })?;
        Ok(McpState {
            editor: Some(Editor::new(project)),
            project_path: Some(path.to_path_buf()),
            dirty: false,
        })
    }

    pub fn has_project(&self) -> bool {
        self.editor.is_some()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    pub(crate) fn editor(&self) -> Result<&Editor, String> {
        self.editor
            .as_ref()
            .ok_or_else(|| "no project is open; call project_new or project_open first".into())
    }

    pub(crate) fn editor_mut(&mut self) -> Result<&mut Editor, String> {
        self.editor
            .as_mut()
            .ok_or_else(|| "no project is open; call project_new or project_open first".into())
    }

    pub fn project(&self) -> Result<&Project, String> {
        Ok(&self.editor()?.project)
    }

    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn guard_discard(&self, discard_changes: bool) -> Result<(), String> {
        if self.editor.is_some() && self.dirty && !discard_changes {
            return Err(
                "the open project has unsaved changes; call project_save first, \
                 or pass discard_changes: true to drop them"
                    .into(),
            );
        }
        Ok(())
    }

    // ---- project lifecycle -----------------------------------

    pub fn project_new(&mut self, name: &str, discard_changes: bool) -> ToolResult {
        self.guard_discard(discard_changes)?;
        self.editor = Some(Editor::new(Project::new(name)));
        self.project_path = None;
        self.dirty = false;
        self.info_json()
    }

    pub fn project_open(&mut self, path: &Path, discard_changes: bool) -> ToolResult {
        self.guard_discard(discard_changes)?;
        let project = load_project(path).map_err(|e| {
            format!(
                "cannot open project {}: {e}; check the path exists and is a \
                 .strandcut.json project file",
                path.display()
            )
        })?;
        // Validate before committing: a failed open must
        // leave the current session untouched, exactly like
        // a load failure above.
        project.active_timeline().map_err(|e| {
            format!(
                "cannot open project {}: {e}; the project file has no usable \
                 active timeline",
                path.display()
            )
        })?;
        self.editor = Some(Editor::new(project));
        self.project_path = Some(path.to_path_buf());
        self.dirty = false;
        self.info_json()
    }

    /// Save to `path`, or to the current project path when
    /// `path` is `None`. Writing over an existing file that
    /// is not the current project file requires
    /// `overwrite: true` — an MCP client must say so
    /// explicitly before clobbering someone else's file.
    pub fn project_save(&mut self, path: Option<&Path>, overwrite: bool) -> ToolResult {
        let target = match path {
            Some(path) => path.to_path_buf(),
            // Saving an opened pre-rename `.scrubline.json` project
            // writes the new `.strandcut.json` name.
            None => strandcut_core::canonical_project_path(&self.project_path.clone().ok_or_else(
                || "project has no path yet; pass a path to project_save".to_string(),
            )?),
        };
        let same_as_current = self
            .project_path
            .as_deref()
            .map(|current| same_file(current, &target))
            .unwrap_or(false);
        if target.exists() && !same_as_current && !overwrite {
            return Err(format!(
                "{} already exists; pass overwrite: true to replace it",
                target.display()
            ));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        let project = self.project()?.clone();
        save_project_atomic(&project, &target).map_err(|e| e.to_string())?;
        self.project_path = Some(target.clone());
        self.dirty = false;
        Ok(json!({
            "path": target.display().to_string(),
            "dirty": false,
        }))
    }

    pub fn info_json(&self) -> ToolResult {
        let editor = self.editor()?;
        let project = &editor.project;
        let timeline = project.active_timeline().map_err(|e| e.to_string())?;
        Ok(json!({
            "name": project.name,
            "format_version": project.format_version,
            "path": self.project_path.as_ref().map(|p| p.display().to_string()),
            "dirty": self.dirty,
            "can_undo": editor.can_undo(),
            "can_redo": editor.can_redo(),
            "media_count": project.media.len(),
            "active_timeline_id": timeline.id,
            "timeline": {
                "id": timeline.id,
                "name": timeline.name,
                "canvas": {
                    "width": timeline.width,
                    "height": timeline.height,
                    "fps": timeline.fps,
                },
                "duration_secs": timeline.duration_secs(),
                "track_count": timeline.tracks.len(),
                "marker_count": timeline.markers.len(),
                "clip_count": timeline.tracks.iter().map(|t| t.clips.len()).sum::<usize>(),
            },
            "export_settings": export_preferences_json(&project.export_settings),
        }))
    }

    pub fn timeline_id(&self) -> Result<TimelineId, String> {
        self.project()?
            .active_timeline_id
            .ok_or_else(|| "project has no active timeline".into())
    }

    /// Directory relative media paths resolve against.
    pub fn media_base(&self) -> PathBuf {
        self.project_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Where local-AI generated files land: beside the
    /// project (`<stem>.strandcut-media/`) for saved
    /// projects so stored paths stay relative; the per-user
    /// data dir's `generated/` for unsaved ones. Same rule
    /// as the GUI session.
    pub fn generated_media_dir(&self) -> PathBuf {
        match &self.project_path {
            Some(project_path) => {
                let file_name = project_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let stem = file_name
                    .strip_suffix(".strandcut.json")
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| clip_display_name(project_path));
                let parent = project_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                parent.join(format!("{stem}.strandcut-media"))
            }
            None => {
                match strandcut_ai::models_dir().and_then(|d| d.parent().map(Path::to_path_buf)) {
                    Some(data_dir) => data_dir.join("generated"),
                    None => std::env::temp_dir().join("strandcut-generated"),
                }
            }
        }
    }

    // ---- snapshots -------------------------------------------

    pub fn media_list_json(&self) -> ToolResult {
        let project = self.project()?;
        let items: Vec<Value> = project.media.iter().map(media_item_json).collect();
        Ok(json!({ "media": items }))
    }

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

    // ---- media library & clip placement ----------------------

    fn add_media_item(&mut self, path: &Path, info: &strandcut_media::MediaInfo) -> MediaId {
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

    fn ensure_named_track(&mut self, name: &str, insert_index: usize) -> Result<TrackId, String> {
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

    fn subtitle_track(&mut self) -> Result<TrackId, String> {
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

    fn find_clip(&self, clip_id: ClipId) -> Result<(TrackId, Clip), String> {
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

    // ---- titles & subtitles ----------------------------------

    pub fn title_add(
        &mut self,
        text: &str,
        start_secs: f64,
        duration_secs: f64,
        style: Option<TextStyle>,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let track_id = self.ensure_named_track(TITLE_TRACK_NAME, 0)?;
        let clip_id = self.editor_mut()?.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Text,
            media_id: None,
            name: first_line_name(text, "Title"),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(style.unwrap_or_default()),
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

    pub fn subtitle_add(&mut self, text: &str, start_secs: f64, duration_secs: f64) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let track_id = self.subtitle_track()?;
        let clip_id = self.editor_mut()?.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Subtitle,
            media_id: None,
            name: first_line_name(text, "Subtitle"),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(TextStyle::subtitle_default()),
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

    /// Edit a title/subtitle clip's text and/or style fields
    /// (merged over the current style) as one undo step.
    pub fn text_update(
        &mut self,
        clip_id: ClipId,
        text: Option<String>,
        style_patch: Option<&Value>,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self.find_clip(clip_id)?;
        if clip.kind != ClipKind::Text && clip.kind != ClipKind::Subtitle {
            return Err(format!(
                "clip {clip_id} is a {} clip, not a title/subtitle",
                clip_kind_str(clip.kind)
            ));
        }
        let new_text = text.or_else(|| clip.text.clone());
        let new_style = match style_patch {
            Some(patch) => Some(merge_text_style(&clip.title_style(), patch)?),
            None => clip.text_style.clone(),
        };
        self.execute(Command::UpdateTitle {
            timeline_id,
            clip_id,
            old_text: clip.text.clone(),
            new_text,
            old_style: clip.text_style.clone(),
            new_style,
        })?;
        self.clip_json_by_id(clip_id)
    }

    /// Import SRT/WebVTT cues onto the Subtitles track as
    /// one undo step; cues overlapping an existing subtitle
    /// are skipped and counted (never silently retimed).
    pub fn subtitles_import_cues(&mut self, cues: &[SubtitleCue]) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let track_id = self.subtitle_track()?;
        let mut occupied: Vec<(f64, f64)> = {
            let timeline = self
                .project()?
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
            let clip_id = self.editor_mut()?.project.alloc_id();
            commands.push(Command::AddClip {
                timeline_id,
                track_id,
                clip: Clip {
                    id: clip_id,
                    kind: ClipKind::Subtitle,
                    media_id: None,
                    name: first_line_name(&cue.text, "Subtitle"),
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
            self.editor_mut()?
                .execute_batch(commands)
                .map_err(|e| e.to_string())?;
            self.mark_dirty();
        }
        Ok(json!({ "added": added, "skipped_overlapping": skipped }))
    }

    pub fn subtitles_import_file(&mut self, path: &Path) -> ToolResult {
        self.editor()?;
        let text = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "cannot read subtitle file {}: {e}; pass an existing .srt/.vtt path",
                path.display()
            )
        })?;
        let parsed = parse_subtitles(&text);
        let mut result = self.subtitles_import_cues(&parsed.cues)?;
        result["parsed_cues"] = json!(parsed.cues.len());
        result["skipped_unparseable"] = json!(parsed.skipped);
        Ok(result)
    }

    pub fn subtitle_cues(&self) -> Result<Vec<SubtitleCue>, String> {
        let timeline = self
            .project()?
            .active_timeline()
            .map_err(|e| e.to_string())?;
        let mut cues: Vec<SubtitleCue> = timeline
            .tracks
            .iter()
            .filter(|t| t.visible)
            .flat_map(|t| t.clips.iter())
            .filter(|c| c.kind == ClipKind::Subtitle)
            .filter_map(|c| {
                c.text
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .map(|text| SubtitleCue {
                        start_secs: c.start_secs,
                        end_secs: c.end_secs(),
                        text,
                    })
            })
            .collect();
        cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        Ok(cues)
    }

    pub fn subtitles_export(
        &self,
        path: &Path,
        format: SubtitleFormat,
        overwrite: bool,
    ) -> ToolResult {
        let cues = self.subtitle_cues()?;
        if path.exists() && !overwrite {
            return Err(format!(
                "{} already exists; pass overwrite: true to replace it",
                path.display()
            ));
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        std::fs::write(path, serialize_subtitles(&cues, format))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(json!({
            "path": path.display().to_string(),
            "format": format.extension(),
            "cue_count": cues.len(),
        }))
    }

    // ---- canvas, history -------------------------------------

    pub fn canvas_set(&mut self, width: u32, height: u32, fps: f64) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let old = {
            let timeline = self
                .project()?
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            (timeline.width, timeline.height, timeline.fps)
        };
        if old != (width, height, fps) {
            self.execute(Command::SetCanvas {
                timeline_id,
                old,
                new: (width, height, fps),
            })?;
        }
        Ok(json!({ "canvas": { "width": width, "height": height, "fps": fps } }))
    }

    // ---- markers (study #3) ----------------------------------

    pub fn marker_list_json(&self) -> ToolResult {
        let timeline = self
            .project()?
            .active_timeline()
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "markers": timeline.markers_sorted().iter().map(|m| marker_json(m)).collect::<Vec<_>>(),
        }))
    }

    pub fn marker_add(
        &mut self,
        time_secs: f64,
        duration_secs: f64,
        name: String,
        color: String,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let marker = Marker {
            id: self.editor_mut()?.project.alloc_id(),
            time_secs,
            duration_secs,
            name,
            color,
        };
        let marker_id = marker.id;
        self.execute(Command::AddMarker {
            timeline_id,
            marker,
        })?;
        Ok(json!({ "marker": self.marker_json_by_id(marker_id)?, "dirty": self.dirty }))
    }

    /// Partial update: `None` fields keep current values.
    pub fn marker_update(
        &mut self,
        marker_id: MarkerId,
        time_secs: Option<f64>,
        duration_secs: Option<f64>,
        name: Option<String>,
        color: Option<String>,
    ) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let old = self.find_marker(marker_id)?;
        let mut new = old.clone();
        if let Some(v) = time_secs {
            new.time_secs = v;
        }
        if let Some(v) = duration_secs {
            new.duration_secs = v;
        }
        if let Some(v) = name {
            new.name = v;
        }
        if let Some(v) = color {
            new.color = v;
        }
        if new != old {
            self.execute(Command::UpdateMarker {
                timeline_id,
                old,
                new,
            })?;
        }
        Ok(json!({ "marker": self.marker_json_by_id(marker_id)?, "dirty": self.dirty }))
    }

    pub fn marker_delete(&mut self, marker_id: MarkerId) -> ToolResult {
        let timeline_id = self.timeline_id()?;
        let marker = self.find_marker(marker_id)?;
        self.execute(Command::RemoveMarker {
            timeline_id,
            marker,
        })?;
        Ok(json!({ "deleted_marker_id": marker_id, "dirty": self.dirty }))
    }

    fn find_marker(&self, marker_id: MarkerId) -> Result<Marker, String> {
        self.project()?
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(marker_id)
            .cloned()
            .map_err(|e| format!("{e}; call marker_list to list current marker ids"))
    }

    fn marker_json_by_id(&self, marker_id: MarkerId) -> ToolResult {
        Ok(marker_json(&self.find_marker(marker_id)?))
    }

    pub fn undo(&mut self) -> ToolResult {
        let did = self.editor_mut()?.undo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
        }
        Ok(json!({
            "undone": did,
            "can_undo": self.editor()?.can_undo(),
            "can_redo": self.editor()?.can_redo(),
            "dirty": self.dirty,
        }))
    }

    pub fn redo(&mut self) -> ToolResult {
        let did = self.editor_mut()?.redo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
        }
        Ok(json!({
            "redone": did,
            "can_undo": self.editor()?.can_undo(),
            "can_redo": self.editor()?.can_redo(),
            "dirty": self.dirty,
        }))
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

    pub(crate) fn timeline_fps(&self) -> f64 {
        self.project()
            .and_then(|p| {
                p.active_timeline()
                    .map(|t| t.fps)
                    .map_err(|e| e.to_string())
            })
            .unwrap_or(30.0)
    }
}

// ---- JSON shaping -------------------------------------------

pub fn kind_str(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Image => "image",
    }
}

pub fn clip_kind_str(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Video => "video",
        ClipKind::Audio => "audio",
        ClipKind::Image => "image",
        ClipKind::Text => "title",
        ClipKind::Subtitle => "subtitle",
    }
}

fn media_item_json(media: &MediaItem) -> Value {
    json!({
        "media_id": media.id,
        "path": media.path,
        "name": clip_display_name(Path::new(&media.path)),
        "kind": kind_str(media.kind),
        "duration_secs": media.duration_secs,
        "width": media.width,
        "height": media.height,
    })
}

pub fn marker_json(marker: &Marker) -> Value {
    json!({
        "marker_id": marker.id,
        "time_secs": marker.time_secs,
        "duration_secs": marker.duration_secs,
        "end_secs": marker.end_secs(),
        "name": marker.name,
        "color": marker.color,
    })
}

pub fn clip_json(clip: &Clip, track_id: TrackId) -> Value {
    json!({
        "clip_id": clip.id,
        "track_id": track_id,
        "kind": clip_kind_str(clip.kind),
        "name": clip.name,
        "media_id": clip.media_id,
        "start_secs": clip.start_secs,
        "duration_secs": clip.duration_secs,
        "end_secs": clip.end_secs(),
        "source_in_secs": clip.source_in_secs,
        "source_span_secs": clip.source_span_secs(),
        "speed": clip.p1.speed,
        "opacity": clip.opacity,
        "text": clip.text,
        "text_style": clip.text_style.as_ref().map(|s| serde_json::to_value(s).unwrap_or(Value::Null)),
        "p1": serde_json::to_value(&clip.p1).unwrap_or(Value::Null),
    })
}

pub fn export_preferences_json(prefs: &ExportPreferences) -> Value {
    json!({
        "resolution": match prefs.resolution {
            strandcut_core::ExportResolution::Canvas => "canvas",
            strandcut_core::ExportResolution::P720 => "720p",
            strandcut_core::ExportResolution::P1080 => "1080p",
            strandcut_core::ExportResolution::P2160 => "4k",
        },
        "fps": prefs.fps,
        "crf": prefs.crf,
        "encoder": match prefs.encoder {
            strandcut_core::ExportEncoder::Software => "software",
            strandcut_core::ExportEncoder::Nvenc => "nvenc",
            strandcut_core::ExportEncoder::QuickSync => "qsv",
            strandcut_core::ExportEncoder::Amf => "amf",
        },
        "codec": match prefs.codec {
            strandcut_core::ExportCodec::H264 => "h264",
            strandcut_core::ExportCodec::Hevc => "hevc",
            strandcut_core::ExportCodec::Av1 => "av1",
            strandcut_core::ExportCodec::Vp9 => "vp9",
            strandcut_core::ExportCodec::ProRes => "prores",
            strandcut_core::ExportCodec::Mpeg4 => "mpeg4",
        },
        "subtitles": match prefs.subtitles {
            strandcut_core::SubtitleExportMode::Burn => "burn",
            strandcut_core::SubtitleExportMode::Embed => "embed",
            strandcut_core::SubtitleExportMode::Both => "both",
            strandcut_core::SubtitleExportMode::None => "none",
        },
        "audio_bitrate_kbps": prefs.audio_bitrate_kbps,
    })
}

/// Merge a partial style object over the current style.
/// Unknown keys are an error so typos do not pass silently.
pub fn merge_text_style(current: &TextStyle, patch: &Value) -> Result<TextStyle, String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "style must be an object".to_string())?;
    let mut style = current.clone();
    for (key, value) in obj {
        match key.as_str() {
            "font_size_px" => {
                style.font_size_px = value
                    .as_f64()
                    .ok_or_else(|| "style.font_size_px must be a number".to_string())?;
            }
            "color" => {
                style.color = value
                    .as_str()
                    .ok_or_else(|| "style.color must be a #RRGGBB string".to_string())?
                    .to_string();
            }
            "align" => {
                style.align = match value.as_str() {
                    Some("left") => strandcut_core::TextAlign::Left,
                    Some("center") => strandcut_core::TextAlign::Center,
                    Some("right") => strandcut_core::TextAlign::Right,
                    _ => return Err("style.align must be left|center|right".into()),
                };
            }
            "anchor" => {
                style.anchor = match value.as_str() {
                    Some("top") => strandcut_core::TitleAnchor::Top,
                    Some("center") => strandcut_core::TitleAnchor::Center,
                    Some("bottom") => strandcut_core::TitleAnchor::Bottom,
                    _ => return Err("style.anchor must be top|center|bottom".into()),
                };
            }
            "outline_px" => {
                style.outline_px = value
                    .as_f64()
                    .ok_or_else(|| "style.outline_px must be a number".to_string())?;
            }
            "box_background" => {
                style.box_background = value
                    .as_bool()
                    .ok_or_else(|| "style.box_background must be a boolean".to_string())?;
            }
            other => {
                return Err(format!(
                    "unknown style field '{other}' (font_size_px|color|align|anchor|\
                     outline_px|box_background)"
                ))
            }
        }
    }
    Ok(style)
}

fn track_accepts(kind: ClipKind, track_name: &str) -> bool {
    match kind {
        ClipKind::Text => track_name == TITLE_TRACK_NAME,
        ClipKind::Subtitle => track_name == SUBTITLE_TRACK_NAME,
        _ => track_name != TITLE_TRACK_NAME && track_name != SUBTITLE_TRACK_NAME,
    }
}

fn first_line_name(text: &str, fallback: &str) -> String {
    let name: String = text
        .lines()
        .next()
        .unwrap_or(fallback)
        .trim()
        .chars()
        .take(40)
        .collect();
    if name.is_empty() {
        fallback.to_string()
    } else {
        name
    }
}

/// ffprobe reports some still images with a bogus duration;
/// known image extensions win (same rule as the CLI).
fn classify_image_by_extension(
    path: &Path,
    mut info: strandcut_media::MediaInfo,
) -> strandcut_media::MediaInfo {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".tif", ".tiff",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        info.kind = MediaKind::Image;
    }
    info
}

pub fn clip_display_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "clip".to_string())
}

pub fn stored_media_path(project_path: Option<&Path>, media_path: &Path) -> String {
    if let Some(parent) = project_path.and_then(Path::parent) {
        // Compare absolute forms so a relative project path
        // still relativizes media under it.
        let parent_abs = std::path::absolute(parent).unwrap_or_else(|_| parent.to_path_buf());
        let media_abs =
            std::path::absolute(media_path).unwrap_or_else(|_| media_path.to_path_buf());
        if let Ok(relative) = media_abs.strip_prefix(&parent_abs) {
            if !relative.as_os_str().is_empty() {
                return relative.to_string_lossy().into_owned();
            }
        }
    }
    media_path.to_string_lossy().into_owned()
}

pub fn resolve_media_path(media_base: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        media_base.join(path)
    }
}

/// Same-file check tolerant of relative/absolute spellings
/// (canonicalize when possible, absolute-path compare
/// otherwise). Used by the overwrite guards.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    };
    canon(a) == canon(b)
}

/// Unique generated-file path: `<stem>-<unix_secs>.<ext>`,
/// suffixed until free (same scheme as the GUI).
pub fn generated_file(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut path = dir.join(format!("{stem}-{stamp}.{ext}"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: u64, kind: ClipKind, start_secs: f64, duration_secs: f64) -> Clip {
        Clip {
            id,
            kind,
            media_id: None,
            name: format!("clip-{id}"),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        }
    }

    fn state_with(project: Project) -> McpState {
        McpState {
            editor: Some(Editor::new(project)),
            project_path: None,
            dirty: false,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "strandcut-mcp-state-test-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal 48 kHz mono WAV with `data_len` silent bytes.
    fn write_wav(path: &Path, data_len: usize) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&96_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data_len as u32).to_le_bytes());
        bytes.resize(bytes.len() + data_len, 0);
        std::fs::write(path, bytes).unwrap();
    }

    fn ffprobe_available() -> bool {
        std::process::Command::new("ffprobe")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[test]
    fn pure_path_helpers() {
        assert_eq!(clip_display_name(Path::new("/")), "clip");
        assert_eq!(clip_display_name(Path::new("..")), "clip");
        assert_eq!(clip_display_name(Path::new("a/b.mp4")), "b");
        assert_eq!(clip_display_name(Path::new("a/dir/")), "dir");
        // Media under the project dir relativizes; the dir
        // itself and outside paths stay as given.
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("proj/c.mp4")
            ),
            "c.mp4"
        );
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("proj")
            ),
            "proj"
        );
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("else/c.mp4")
            ),
            "else/c.mp4"
        );
        assert_eq!(stored_media_path(None, Path::new("x.mp4")), "x.mp4");
        // Nonexistent paths compare by absolute spelling.
        assert!(same_file(
            Path::new("nope/x.json"),
            Path::new("./nope/x.json")
        ));
        assert!(!same_file(
            Path::new("nope/x.json"),
            Path::new("nope/y.json")
        ));
        // A root project path has no parent or file name:
        // generated media falls back to ./clip.strandcut-media.
        let mut state = McpState::new();
        state.project_path = Some(PathBuf::from("/"));
        assert_eq!(
            state.generated_media_dir(),
            PathBuf::from(".").join("clip.strandcut-media")
        );
        state.project_path = Some(PathBuf::from("/tmp/plain.json"));
        assert_eq!(
            state.generated_media_dir(),
            PathBuf::from("/tmp/plain.strandcut-media")
        );
    }

    #[test]
    fn merge_text_style_center_and_unknown() {
        let style = merge_text_style(
            &TextStyle::default(),
            &json!({ "align": "center", "anchor": "center" }),
        )
        .unwrap();
        assert_eq!(style.align, strandcut_core::TextAlign::Center);
        assert_eq!(style.anchor, strandcut_core::TitleAnchor::Center);
        let err = merge_text_style(&TextStyle::default(), &json!({ "bogus": 1 })).unwrap_err();
        assert!(err.contains("unknown style field 'bogus'"), "{err}");
    }

    #[test]
    fn no_active_timeline_defensive_errors() {
        // project_open rejects such files, but the session
        // methods must still fail explicitly, never panic,
        // if a broken project ever reaches them.
        let mut project = Project::new("broken");
        project.timelines[0]
            .tracks
            .first_mut()
            .unwrap()
            .clips
            .push(clip(10, ClipKind::Video, 0.0, 2.0));
        project.active_timeline_id = None;
        let mut state = state_with(project);
        assert!(state
            .info_json()
            .unwrap_err()
            .contains("no active timeline"));
        assert!(state
            .timeline_id()
            .unwrap_err()
            .contains("no active timeline"));
        assert!(state.timeline_snapshot_json().is_err());
        assert!(state.clip_json_by_id(10).is_err());
        assert!(state.subtitle_cues().is_err());
        assert_eq!(state.timeline_fps(), 30.0);
        assert!(state.clip_move(10, None, 1.0).is_err());
        assert!(state.clip_trim(10, Some(0.0), None, None).is_err());
        assert!(state.clip_split(10, 1.0).is_err());
        assert!(state.clip_set_speed(10, 2.0).is_err());
        assert!(state.title_add("T", 0.0, 1.0, None).is_err());
        assert!(state.subtitle_add("S", 0.0, 1.0).is_err());
        assert!(state.text_update(10, Some("x".into()), None).is_err());
        assert!(state.canvas_set(1280, 720, 30.0).is_err());
        assert!(state.ensure_named_track("Titles", 0).is_err());
        assert!(state.subtitle_track().is_err());
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "cue".into(),
        };
        assert!(state.subtitles_import_cues(&[cue]).is_err());
        assert!(state
            .replace_clip_media(10, Path::new("/nonexistent.mp4"), true)
            .is_err());
    }

    #[test]
    fn missing_active_timeline_defensive_errors() {
        let mut project = Project::new("broken");
        project.media.push(MediaItem {
            id: 50,
            path: "clip.mp4".into(),
            kind: MediaKind::Video,
            duration_secs: Some(2.0),
            width: Some(320),
            height: Some(240),
        });
        let mut video = clip(10, ClipKind::Video, 0.0, 2.0);
        video.media_id = Some(50);
        project.timelines[0].tracks[0].clips.push(video);
        project.active_timeline_id = Some(999);
        project.next_id = 100;
        let mut state = state_with(project);
        assert_eq!(state.timeline_id().unwrap(), 999);
        for err in [
            state.track_add("V2", None).unwrap_err(),
            state.title_add("T", 0.0, 1.0, None).unwrap_err(),
            state.subtitle_add("S", 0.0, 1.0).unwrap_err(),
            state.canvas_set(1280, 720, 30.0).unwrap_err(),
            state.add_media_clip(50, None, None, None, 0.0).unwrap_err(),
            state.clip_move(10, None, 1.0).unwrap_err(),
        ] {
            assert!(err.contains("not found"), "{err}");
        }
        assert!(state.ensure_named_track("Titles", 0).is_err());
        assert!(state.subtitle_track().is_err());
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "cue".into(),
        };
        assert!(state.subtitles_import_cues(&[cue]).is_err());
        // The clip's media source lookup also fails cleanly.
        assert!(state.clip_media_source(10).is_err());
        // And with no project at all.
        assert!(McpState::new().find_clip(10).is_err());
    }

    #[test]
    fn execute_and_history_failures() {
        // execute with no project open.
        let mut state = McpState::new();
        let err = state
            .execute(Command::SetCanvas {
                timeline_id: 1,
                old: (1920, 1080, 30.0),
                new: (1280, 720, 30.0),
            })
            .unwrap_err();
        assert!(err.contains("no project is open"), "{err}");

        // Undo whose inverse no longer applies (project
        // mutated outside the command layer) errors and
        // keeps the undo step.
        let mut state = McpState::new();
        state.project_new("History", true).unwrap();
        state.title_add("T", 0.0, 1.0, None).unwrap();
        state.editor.as_mut().unwrap().project.timelines[0].tracks[0]
            .clips
            .clear();
        assert!(state.undo().is_err());
        assert!(state.editor().unwrap().can_undo());

        // Redo into a track that no longer exists errors.
        let mut state = McpState::new();
        state.project_new("History", true).unwrap();
        state.title_add("T", 0.0, 1.0, None).unwrap();
        state.undo().unwrap();
        state.editor.as_mut().unwrap().project.timelines[0]
            .tracks
            .clear();
        assert!(state.redo().is_err());
        assert!(state.editor().unwrap().can_redo());
    }

    #[test]
    fn split_ripple_and_text_update_execute_failures() {
        // Overlapping crafted clips: splitting A would put
        // its right half over B.
        let mut project = Project::new("overlap");
        project.timelines[0].tracks[0].clips = vec![
            clip(10, ClipKind::Video, 0.0, 4.0),
            clip(11, ClipKind::Video, 2.0, 4.0),
        ];
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.clip_split(10, 1.0).unwrap_err();
        assert!(err.contains("overlap"), "{err}");
        // The failed split left both clips in place.
        assert_eq!(
            state.timeline_snapshot_json().unwrap()["tracks"][0]["clips"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Ripple-deleting A shifts C left over stationary B.
        let mut project = Project::new("ripple");
        project.timelines[0].tracks[0].clips = vec![
            clip(10, ClipKind::Video, 0.0, 2.0),
            clip(11, ClipKind::Video, 1.0, 2.0),
            clip(12, ClipKind::Video, 4.0, 2.0),
        ];
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.clip_delete(10, true).unwrap_err();
        assert!(err.contains("overlap"), "{err}");

        // A style patch merge accepts but validation rejects.
        let mut state = McpState::new();
        state.project_new("Style", true).unwrap();
        let title = state.title_add("T", 0.0, 1.0, None).unwrap();
        let title_id = title["clip_id"].as_u64().unwrap();
        let err = state
            .text_update(title_id, None, Some(&json!({ "font_size_px": 1.0 })))
            .unwrap_err();
        assert!(err.contains("font size"), "{err}");
    }

    #[test]
    fn subtitles_import_duplicate_id_rolls_back() {
        let mut state = McpState::new();
        state.project_new("Subs", true).unwrap();
        let existing = state.subtitle_add("old", 10.0, 1.0).unwrap();
        let existing_id = existing["clip_id"].as_u64().unwrap();
        // Force the next allocated id to collide with the
        // existing subtitle clip (stale next_id in a file).
        state.editor.as_mut().unwrap().project.next_id = existing_id;
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "new".into(),
        };
        let err = state.subtitles_import_cues(&[cue]).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        // Only the pre-existing cue remains.
        let cues = state.subtitle_cues().unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "old");
    }

    #[test]
    fn voiceover_landing_name_and_probe_errors() {
        if !ffprobe_available() {
            return;
        }
        let dir = temp_dir("voiceover");
        let wav = dir.join("voice.wav");
        write_wav(&wav, 96_000);
        let mut state = McpState::new();
        state.project_new("VO", true).unwrap();
        // Explicit name wins over the file stem.
        let clip_id = state.add_voiceover_clip(&wav, 0.0, "My Voice").unwrap();
        assert_eq!(state.clip_json_by_id(clip_id).unwrap()["name"], "My Voice");
        // Empty name falls back to the file stem, on the
        // same Voiceover track.
        let clip_id = state.add_voiceover_clip(&wav, 2.0, "  ").unwrap();
        assert_eq!(state.clip_json_by_id(clip_id).unwrap()["name"], "voice");

        // Zero-length WAV: audio stream but no duration.
        let zero = dir.join("zero.wav");
        write_wav(&zero, 0);
        let err = state.add_voiceover_clip(&zero, 5.0, "").unwrap_err();
        assert!(err.contains("could not determine duration"), "{err}");
        // A still image has no audio stream at all.
        let png = dir.join("still.png");
        std::fs::write(
            &png,
            [
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
                0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
                0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
                0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();
        let err = state.add_voiceover_clip(&png, 5.0, "").unwrap_err();
        assert!(err.contains("no audio stream"), "{err}");
        // Missing file is a probe error, not a panic.
        assert!(state
            .add_voiceover_clip(&dir.join("nope.wav"), 5.0, "")
            .is_err());

        // Voiceover landing on a broken timeline fails
        // after probing, before touching the project.
        let mut project = Project::new("broken");
        project.active_timeline_id = Some(999);
        let mut broken = state_with(project);
        let err = broken.add_voiceover_clip(&wav, 0.0, "").unwrap_err();
        assert!(err.contains("timeline 999 not found"), "{err}");
        let mut project = Project::new("broken");
        project.active_timeline_id = None;
        let mut broken = state_with(project);
        assert!(broken.add_voiceover_clip(&wav, 0.0, "").is_err());

        // Stale next_id: the voiceover clip id collides
        // with an existing Voiceover-track clip, so the
        // landing command fails explicitly.
        let mut project = Project::new("dup-voiceover");
        let mut voiceover = Track::new(90, VOICEOVER_TRACK_NAME);
        voiceover.clips.push(clip(101, ClipKind::Audio, 10.0, 1.0));
        project.timelines[0].tracks.push(voiceover);
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.add_voiceover_clip(&wav, 0.0, "").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
    }

    #[test]
    fn replace_clip_media_guards() {
        if !ffprobe_available() {
            return;
        }
        let dir = temp_dir("replace");
        let wav = dir.join("new.wav");
        write_wav(&wav, 96_000);
        let mut state = McpState::new();
        state.project_new("Replace", true).unwrap();
        let title = state.title_add("T", 0.0, 1.0, None).unwrap();
        let title_id = title["clip_id"].as_u64().unwrap();
        // Title/subtitle clips have no media source to swap.
        let err = state.replace_clip_media(title_id, &wav, true).unwrap_err();
        assert!(err.contains("no media source to replace"), "{err}");
        // Unknown clip id.
        assert!(state.replace_clip_media(999_999, &wav, true).is_err());

        // Video clip + missing replacement file: probe error.
        let mut project = Project::new("video");
        project.timelines[0].tracks[0]
            .clips
            .push(clip(10, ClipKind::Video, 0.0, 2.0));
        project.next_id = 100;
        let mut state = state_with(project);
        assert!(state
            .replace_clip_media(10, &dir.join("nope.mp4"), true)
            .is_err());
        // The same clip has no media_id: source lookup says so.
        let err = state.clip_media_source(10).unwrap_err();
        assert!(err.contains("no media source"), "{err}");
    }

    #[test]
    fn captions_on_broken_timeline_error() {
        // Engine + model ready, but no active timeline:
        // auto-captions must fail on the timeline, not run
        // the recognizer. Env vars are process-global; this
        // is the only unit test that touches them.
        let dir = temp_dir("captions-broken");
        let models = dir.join("models");
        std::fs::create_dir_all(&models).unwrap();
        let whisper = dir.join("whisper-cli");
        std::fs::write(&whisper, b"fake").unwrap();
        let model = strandcut_ai::speech_model("base").unwrap();
        let file = std::fs::File::create(models.join(model.file_name)).unwrap();
        file.set_len(model.size_bytes).unwrap();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> =
            ["STRANDCUT_MODELS_DIR", "STRANDCUT_WHISPER_CLI"]
                .iter()
                .map(|name| (*name, std::env::var_os(name)))
                .collect();
        std::env::set_var("STRANDCUT_MODELS_DIR", &models);
        std::env::set_var("STRANDCUT_WHISPER_CLI", &whisper);

        let mut project = Project::new("broken");
        project.active_timeline_id = None;
        let mut state = state_with(project);
        let mut progress = crate::NullProgress;
        let err = state
            .ai_auto_captions(
                "base",
                strandcut_ai::CaptionLanguage::Auto,
                None,
                &mut progress,
            )
            .unwrap_err();
        assert!(err.contains("no active timeline"), "{err}");

        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
    #[test]
    fn marker_tools_add_list_update_delete_undo() {
        let mut state = state_with(Project::new("markers"));
        let added = state
            .marker_add(2.5, 1.0, "intro".into(), "#33CCFF".into())
            .unwrap();
        let marker_id = added["marker"]["marker_id"].as_u64().unwrap();
        assert_eq!(added["marker"]["end_secs"], 3.5);
        state
            .marker_add(0.5, 0.0, String::new(), "#FFCC00".into())
            .unwrap();
        let list = state.marker_list_json().unwrap();
        let markers = list["markers"].as_array().unwrap();
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0]["time_secs"], 0.5); // time-sorted
                                                  // Snapshot + info carry markers too.
        let snapshot = state.timeline_snapshot_json().unwrap();
        assert_eq!(snapshot["markers"].as_array().unwrap().len(), 2);
        assert_eq!(state.info_json().unwrap()["timeline"]["marker_count"], 2);
        // Partial update keeps other fields; invalid color fails
        // without an undo step.
        let updated = state
            .marker_update(marker_id, None, None, Some("opening".into()), None)
            .unwrap();
        assert_eq!(updated["marker"]["name"], "opening");
        assert_eq!(updated["marker"]["time_secs"], 2.5);
        assert!(state
            .marker_update(marker_id, None, None, None, Some("red".into()))
            .is_err());
        assert!(state
            .marker_update(999_999, None, None, None, None)
            .is_err());
        assert!(state
            .marker_add(-1.0, 0.0, String::new(), "#FFCC00".into())
            .is_err());
        // Delete + undo restores.
        state.marker_delete(marker_id).unwrap();
        assert_eq!(
            state.marker_list_json().unwrap()["markers"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(state.marker_delete(marker_id).is_err());
        state.undo().unwrap();
        assert_eq!(
            state.marker_list_json().unwrap()["markers"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

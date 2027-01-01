//! Session impl split (engineering batch A): project.
use super::*;

impl Session {
    pub fn project(&self) -> &Project {
        &self.editor.project
    }

    /// Set the active timeline's canvas (export/preview size and
    /// frame rate) through the command layer: one undo step,
    /// validated (even dims, bounded range), marks dirty so
    /// autosave picks it up. Returns false when unchanged.
    /// Title position/font-size semantics are canvas-relative
    /// (font size in canvas pixels, anchor bands), so a canvas
    /// change does not reinterpret existing titles.
    pub fn set_canvas(&mut self, width: u32, height: u32, fps: f64) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let old = self.canvas();
        if old == (width, height, fps) {
            return Ok(false);
        }
        self.editor
            .execute(Command::SetCanvas {
                timeline_id,
                old,
                new: (width, height, fps),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Toggle a track's visible (eye) or muted (speaker) switch
    /// from the track header, as one undoable command.
    pub fn toggle_track_flag(&mut self, track_index: usize, visible: bool) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.visible, track.muted);
        let new = if visible {
            (!old.0, old.1)
        } else {
            (old.0, !old.1)
        };
        let track_id = track.id;
        self.editor
            .execute(Command::SetTrackFlags {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Match the canvas to the first video item in the media
    /// library (resolution + frame rate, probed fresh so fps is
    /// available even though the library stores only size).
    /// Odd source dimensions floor to even. One undo step via
    /// [`Session::set_canvas`].
    pub fn match_canvas_to_first_media(&mut self) -> Result<(u32, u32, f64), String> {
        let media = self
            .editor
            .project
            .media
            .iter()
            .find(|m| m.kind == MediaKind::Video)
            .ok_or_else(|| "no video in the media library to match".to_string())?
            .clone();
        let path = resolve_media_path(&self.media_base(), &media.path);
        let info = strandcut_media::probe_file(&path).map_err(|e| e.to_string())?;
        let width = info
            .width
            .or(media.width)
            .ok_or_else(|| format!("{} has no video size", media.path))?;
        let height = info
            .height
            .or(media.height)
            .ok_or_else(|| format!("{} has no video size", media.path))?;
        let fps = info.fps.unwrap_or_else(|| self.canvas().2);
        let canvas = (even_floor_dim(width), even_floor_dim(height), fps);
        self.set_canvas(canvas.0, canvas.1, canvas.2)?;
        Ok(canvas)
    }

    /// Last-used export settings (persisted in the project file).
    pub fn export_preferences(&self) -> ExportPreferences {
        self.editor.project.export_settings.clone()
    }

    /// Store export settings in the project (marks dirty so the
    /// next save/autosave persists them; not an undoable edit —
    /// settings, not timeline content). Returns false when
    /// unchanged.
    pub fn set_export_preferences(&mut self, prefs: ExportPreferences) -> Result<bool, String> {
        prefs.validate().map_err(|e| e.to_string())?;
        if self.editor.project.export_settings == prefs {
            return Ok(false);
        }
        self.editor.project.export_settings = prefs;
        self.mark_dirty();
        Ok(true)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn can_undo(&self) -> bool {
        self.editor.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.editor.can_redo()
    }

    pub fn timeline_id(&self) -> Result<TimelineId, String> {
        self.editor
            .project
            .active_timeline_id
            .ok_or_else(|| "project has no active timeline".to_string())
    }

    pub fn duration_secs(&self) -> f64 {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.duration_secs())
            .unwrap_or(0.0)
    }

    pub fn fps(&self) -> f64 {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.fps)
            .unwrap_or(30.0)
    }

    /// Directory relative media paths resolve against.
    pub fn media_base(&self) -> PathBuf {
        self.project_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Where local-AI generated files (TTS voiceover, denoised /
    /// matted replacements) should be written so they land on the
    /// timeline via [`Session::add_voiceover_clip`] /
    /// [`Session::replace_selected_media`]:
    ///
    /// - saved project: `<stem>.strandcut-media` NEXT TO the
    ///   project file, where `<stem>` is the file name without
    ///   the `.strandcut.json` suffix (`demo.strandcut.json` ->
    ///   `demo.strandcut-media/`; other names lose only their
    ///   final extension). Beside the project means the stored
    ///   media path stays relative and the folder travels with
    ///   the project.
    /// - unsaved project: `generated/` inside the per-user data
    ///   dir (same dir as untitled recovery, honoring
    ///   `set_data_dir_override`); if no data dir can be
    ///   determined from the environment, a `strandcut-generated`
    ///   folder in the system temp dir.
    ///
    /// Only computes the path — it does NOT create the directory;
    /// the writer must `create_dir_all` it before writing.
    pub fn generated_media_dir(&self) -> PathBuf {
        match &self.project_path {
            Some(project_path) => {
                let file_name = project_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let stem = file_name
                    .strip_suffix(".strandcut.json")
                    .or_else(|| file_name.strip_suffix(".scrubline.json"))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| clip_display_name(project_path));
                let parent = project_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                parent.join(format!("{stem}.strandcut-media"))
            }
            None => match self.user_data_dir() {
                Some(data_dir) => data_dir.join("generated"),
                None => std::env::temp_dir().join("strandcut-generated"),
            },
        }
    }

    pub fn save(&mut self) -> Result<PathBuf, String> {
        let old_path = self
            .project_path
            .clone()
            .ok_or_else(|| "project has no path yet; use Save As".to_string())?;
        // A queued snapshot must land before the clear below,
        // or it would resurrect the recovery after the save.
        self.flush_autosave();
        // Pre-rename `.scrubline.json` projects save under the new
        // `.strandcut.json` name; the old file is left in place.
        let path = strandcut_core::canonical_project_path(&old_path);
        save_project_atomic(&self.editor.project, &path).map_err(|e| e.to_string())?;
        let renamed = path != old_path;
        if renamed {
            // Journal slot is keyed by path: clear + release
            // the old slot before switching identity.
            let _ = self.clear_recovery_slots();
            self.release_journal_lock();
            self.project_path = Some(path.clone());
        }
        self.dirty = false;
        self.last_edit = None;
        self.pending_recovery = None;
        // Manual save supersedes journal + legacy (both names).
        let _ = autosave::clear_recovery(&autosave::recovery_path_for(&old_path));
        let _ = self.clear_recovery_slots();
        Ok(path)
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        self.flush_autosave();
        save_project_atomic(&self.editor.project, path).map_err(|e| e.to_string())?;
        // Clear recovery slots for the old identity (untitled
        // slot or previous path), then switch and clear the
        // new path's slots (this save supersedes them).
        let old_journal = self.journal_dir();
        let _ = self.clear_recovery_slots();
        self.project_path = Some(path.to_path_buf());
        if self.journal_dir() != old_journal {
            self.release_journal_lock_for(old_journal);
        }
        let _ = self.clear_recovery_slots();
        self.dirty = false;
        self.last_edit = None;
        self.pending_recovery = None;
        Ok(())
    }

    pub(crate) fn release_journal_lock_for(&mut self, dir: Option<PathBuf>) {
        if let (Some(lock), Some(dir)) = (self.journal_lock.take(), dir) {
            autosave::release_session_lock(&dir, lock);
        }
    }

    /// Find or create a named track at `insert_index` (track
    /// creation itself is not a core command, same known
    /// limitation as Titles/media library).
    pub(crate) fn ensure_named_track(
        &mut self,
        name: &str,
        insert_index: usize,
    ) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let existing = {
            let timeline = self
                .editor
                .project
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
                let id = self.editor.project.alloc_id();
                let timeline = self
                    .editor
                    .project
                    .timeline_mut(timeline_id)
                    .map_err(|e| e.to_string())?;
                let index = insert_index.min(timeline.tracks.len());
                timeline
                    .tracks
                    .insert(index, strandcut_core::Track::new(id, name));
                Ok(id)
            }
        }
    }

    /// History rows for the History panel (oldest first).
    pub fn history(&self) -> Vec<HistoryEntry> {
        self.editor.history()
    }

    /// Jump to an absolute history position; returns steps moved.
    pub fn jump_to_history(&mut self, position: usize) -> Result<usize, String> {
        let moved = self
            .editor
            .jump_to_history(position)
            .map_err(|e| e.to_string())?;
        if moved > 0 {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(moved)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        let did = self.editor.undo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(did)
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        let did = self.editor.redo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(did)
    }

    pub(crate) fn drop_stale_selection(&mut self) {
        if self.selected_clip.is_some() && self.selected_clip().is_none() {
            self.selected_clip = None;
        }
    }

    /// Export the active timeline to MP4 via strandcut-export.
    /// Audio is included only when every exported source actually has
    /// an audio stream (probed here), so silent screen recordings do
    /// not fail the concat filter's `[i:a]` inputs.
    pub fn export_mp4(&self, output: &Path) -> Result<(), String> {
        export_project_mp4(
            &self.editor.project,
            self.timeline_id()?,
            &self.media_base(),
            output,
        )
    }

    /// Clone of the project for background export.
    pub fn project_clone(&self) -> Project {
        self.editor.project.clone()
    }
}

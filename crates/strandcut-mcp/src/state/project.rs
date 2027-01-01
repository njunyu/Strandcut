//! McpState impl split (engineering batch A): project.
use super::*;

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

    pub(crate) fn guard_discard(&self, discard_changes: bool) -> Result<(), String> {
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

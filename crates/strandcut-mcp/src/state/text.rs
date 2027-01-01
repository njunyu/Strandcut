//! McpState impl split (engineering batch A): text.
use super::*;

impl McpState {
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
}

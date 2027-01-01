//! McpState impl split (engineering batch A): markers.
use super::*;

impl McpState {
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

    pub(crate) fn find_marker(&self, marker_id: MarkerId) -> Result<Marker, String> {
        self.project()?
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(marker_id)
            .cloned()
            .map_err(|e| format!("{e}; call marker_list to list current marker ids"))
    }

    pub(crate) fn marker_json_by_id(&self, marker_id: MarkerId) -> ToolResult {
        Ok(marker_json(&self.find_marker(marker_id)?))
    }
}

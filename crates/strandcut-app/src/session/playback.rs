//! Session impl split (engineering batch A): playback.
use super::*;

impl Session {
    /// All media clips on visible tracks (multi-track playback /
    /// compositing input), bottom-to-top compositing order is
    /// reverse track_index. Titles are excluded (Slint overlay in
    /// preview; burned in on export). Paths are originals; the GUI
    /// resolves proxies before handing segments to the player.
    pub fn playback_segments(&self) -> Vec<PlaybackSegment> {
        let project = &self.editor.project;
        let Ok(timeline) = project.active_timeline() else {
            return Vec::new();
        };
        let media_base = self.media_base();
        let mut segments = Vec::new();
        for (track_index, track) in timeline.tracks.iter().enumerate() {
            if !track.visible {
                continue;
            }
            let sorted = track.clips_sorted();
            for clip in &sorted {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    continue;
                }
                let Some(media_id) = clip.media_id else {
                    continue;
                };
                let Ok(media) = project.media_item(media_id) else {
                    continue;
                };
                // Outgoing transition: the NEXT clip's effective
                // transition-in makes this segment render into
                // the ghost window past its end.
                let transition_out = sorted
                    .iter()
                    .find(|next| {
                        next.id != clip.id && (next.start_secs - clip.end_secs()).abs() <= 0.001
                    })
                    .and_then(|next| effective_transition_in(&sorted, next));
                segments.push(PlaybackSegment {
                    clip_id: clip.id,
                    media_id,
                    path: resolve_media_path(&media_base, &media.path),
                    start_secs: clip.start_secs,
                    duration_secs: clip.duration_secs,
                    source_in_secs: clip.source_in_secs,
                    track_index,
                    kind: clip.kind,
                    clip: (*clip).clone(),
                    transition_in: effective_transition_in(&sorted, clip),
                    transition_out,
                    muted: !timeline.track_audible(track),
                    gain: track.gain,
                    pan: track.pan,
                });
            }
        }
        segments.sort_by(|a, b| {
            a.start_secs
                .total_cmp(&b.start_secs)
                .then(a.track_index.cmp(&b.track_index))
        });
        segments
    }

    /// Every visible track's media clip under `time_secs`, in
    /// BOTTOM-to-TOP compositing order (highest track_index first),
    /// for the multi-track scrub preview.
    pub fn preview_sources_at(&self, time_secs: f64) -> Vec<PreviewSource> {
        let project = &self.editor.project;
        let Ok(timeline) = project.active_timeline() else {
            return Vec::new();
        };
        let mut sources = Vec::new();
        for (track_index, track) in timeline.tracks.iter().enumerate().rev() {
            if !track.visible {
                continue;
            }
            let sorted = track.clips_sorted();
            // Clips rendering at this instant on this track: the
            // clip under the playhead plus, inside a transition
            // window, the outgoing ghost clip (rendered from its
            // source handle, clamped to the media end = freeze).
            let mut track_sources: Vec<PreviewSource> = Vec::new();
            for clip in &sorted {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    continue;
                }
                let transition_in = effective_transition_in(&sorted, clip);
                let in_window = transition_in
                    .map(|t| {
                        time_secs >= clip.start_secs
                            && time_secs < clip.start_secs + t.duration_secs
                    })
                    .unwrap_or(false);
                // Incoming / normal clip under the playhead.
                if time_secs >= clip.start_secs && time_secs < clip.end_secs() {
                    if let Some(source) = self.preview_source_for(
                        project,
                        track_index,
                        clip,
                        time_secs,
                        transition_in
                            .filter(|_| in_window)
                            .map(|t| {
                                t.kind
                                    .video_weights((time_secs - clip.start_secs) / t.duration_secs)
                                    .1
                            })
                            .unwrap_or(1.0),
                    ) {
                        track_sources.push(source);
                    }
                }
                // Outgoing ghost: this clip ended at the seam and
                // the next clip's transition window is running.
                if time_secs >= clip.end_secs() {
                    if let Some(next) = sorted.iter().find(|next| {
                        next.id != clip.id && (next.start_secs - clip.end_secs()).abs() <= 0.001
                    }) {
                        if let Some(transition) = effective_transition_in(&sorted, next) {
                            if time_secs < next.start_secs + transition.duration_secs {
                                let progress =
                                    (time_secs - next.start_secs) / transition.duration_secs;
                                if let Some(source) = self.preview_source_for(
                                    project,
                                    track_index,
                                    clip,
                                    time_secs,
                                    transition.kind.video_weights(progress).0,
                                ) {
                                    // Ghost renders BELOW the
                                    // incoming clip on the same
                                    // track.
                                    track_sources.insert(0, source);
                                }
                            }
                        }
                    }
                }
            }
            sources.extend(track_sources);
        }
        sources
    }

    pub(crate) fn preview_source_for(
        &self,
        project: &Project,
        track_index: usize,
        clip: &Clip,
        time_secs: f64,
        transition_weight: f64,
    ) -> Option<PreviewSource> {
        let media_id = clip.media_id?;
        let media = project.media_item(media_id).ok()?;
        let mut source_time_secs = if clip.kind == ClipKind::Image {
            0.0
        } else {
            clip.source_time_at(time_secs)
        };
        // Freeze at the media end when a transition handle runs
        // past the source (or the clip itself overruns it).
        if let Some(duration) = media.duration_secs {
            if duration > 0.0 {
                source_time_secs = source_time_secs.min((duration - 0.001).max(0.0));
            }
        }
        Some(PreviewSource {
            clip_id: clip.id,
            media_id,
            track_index,
            kind: clip.kind,
            clip: clip.clone(),
            transition_weight,
            path: resolve_media_path(&self.media_base(), &media.path),
            source_time_secs: source_time_secs.max(0.0),
        })
    }

    /// Timeline canvas (width, height, fps); default 1920x1080@30.
    pub fn canvas(&self) -> (u32, u32, f64) {
        self.editor
            .project
            .active_timeline()
            .map(|t| (t.width, t.height, t.fps))
            .unwrap_or((1920, 1080, 30.0))
    }
}

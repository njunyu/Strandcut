//! Split from main.rs (engineering batch A): pointer domain.
use super::*;

/// Hit-test a clip block at (x, y): (track row, clip, grab zone).
/// The right edge of the last clip on a row stays grabbable even
/// though the half-open time interval excludes its end point.
pub(crate) fn clip_hit(
    st: &AppState,
    x_px: f32,
    y_px: f32,
) -> Option<(usize, strandcut_core::Clip, GrabZone)> {
    if x_px < geometry::TRACK_HEADER_WIDTH_PX {
        return None;
    }
    let timeline = st.session.project().active_timeline().ok()?;
    let row = geometry::track_index_at_y(y_px, timeline.tracks.len())?;
    let track_index = *strandcut_app::session::display_track_order(timeline).get(row)?;
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
    let track = &timeline.tracks[track_index];
    let clip = track
        .clips
        .iter()
        .find(|c| time >= c.start_secs && time < c.end_secs())
        .or_else(|| {
            track.clips.iter().find(|c| {
                let end_x = geometry::time_to_x(c.end_secs(), st.px_per_sec, st.scroll_offset_secs);
                (x_px - end_x).abs() <= drag::TRIM_EDGE_PX && time >= c.start_secs
            })
        })?
        .clone();
    let (clip_x, _, clip_width, _) = geometry::clip_rect(
        clip.start_secs,
        clip.duration_secs,
        row,
        st.px_per_sec,
        st.scroll_offset_secs,
    );
    Some((track_index, clip, drag::grab_zone(x_px, clip_x, clip_width)))
}

/// Scrub the playhead to a pointer x (ruler / empty-area drag).
pub(crate) fn scrub_to(window: &MainWindow, st: &mut AppState, x_px: f32) {
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs)
        .clamp(0.0, st.session.duration_secs().max(0.0));
    st.session.playhead_secs = time;
    #[cfg(feature = "libav")]
    if st.playing {
        if let Some(player) = &mut st.player {
            player.seek(time, Instant::now());
        }
    }
    refresh(window, st);
    update_preview(window, st);
}

/// Scrollbar strip geometry check + thumb, if currently shown.
pub(crate) fn scrollbar_thumb(st: &AppState) -> Option<(f32, f32)> {
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    geometry::scrollbar_thumb(
        st.scroll_offset_secs,
        st.session.duration_secs(),
        viewport,
        st.viewport_width_px,
    )
}

pub(crate) fn pointer_down(window: &MainWindow, st: &mut AppState, x_px: f32, y_px: f32) {
    // Scrollbar strip (bottom 12px) wins over clip hit-testing.
    let track_count = st
        .session
        .project()
        .active_timeline()
        .map(|t| t.tracks.len())
        .unwrap_or(0);
    let content_height = geometry::content_height_px(track_count);
    if x_px >= geometry::TRACK_HEADER_WIDTH_PX && y_px >= content_height {
        if let Some((thumb_x, thumb_width)) = scrollbar_thumb(st) {
            // Click outside the thumb pages it to the click first.
            let grab_dx = if x_px >= thumb_x && x_px <= thumb_x + thumb_width {
                x_px - thumb_x
            } else {
                let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
                st.scroll_offset_secs = geometry::scroll_offset_for_thumb_x(
                    x_px - thumb_width / 2.0,
                    st.session.duration_secs(),
                    viewport,
                    st.viewport_width_px,
                );
                thumb_width / 2.0
            };
            if st.playing {
                st.follow_playhead = false;
            }
            st.pointer = PointerMode::Scrollbar {
                grab_dx_px: grab_dx,
            };
            refresh(window, st);
            return;
        }
    }
    match clip_hit(st, x_px, y_px) {
        Some((track_index, clip, zone)) => {
            // Press on a clip selects it; the playhead does not
            // move (scrubbing is the ruler/empty area's job). The
            // drag itself starts past the movement threshold.
            st.session.selected_clip = Some(clip.id);
            if st.click_seek {
                scrub_to(window, st, x_px);
            }
            let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
            st.pointer = PointerMode::Clip(Box::new(ClipDrag {
                clip_id: clip.id,
                kind: match st.tool {
                    ToolMode::Selection => match zone {
                        GrabZone::Body => DragKind::Move,
                        GrabZone::LeftEdge => DragKind::TrimLeft,
                        GrabZone::RightEdge => DragKind::TrimRight,
                    },
                    ToolMode::Roll => DragKind::Roll,
                    ToolMode::Slip => DragKind::Slip,
                    ToolMode::Slide => DragKind::Slide,
                    ToolMode::RateStretch => DragKind::RateStretch,
                },
                active: false,
                press_x_px: x_px,
                press_y_px: y_px,
                orig_track_index: track_index,
                orig: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
                grab_offset_secs: time - clip.start_secs,
                source_duration_secs: st.session.clip_source_duration(&clip),
                orig_p1: clip.p1.clone(),
                preview_track_index: track_index,
                preview: (clip.start_secs, clip.duration_secs, clip.source_in_secs),
                snap_line_secs: None,
                tool_delta_secs: 0.0,
                tool_raw_delta_secs: 0.0,
                preview_overrides: Vec::new(),
            }));
            refresh(window, st);
        }
        None => {
            st.pointer = PointerMode::Scrub;
            scrub_to(window, st, x_px);
        }
    }
}

pub(crate) fn pointer_move(
    window: &MainWindow,
    st: &mut AppState,
    x_px: f32,
    y_px: f32,
    alt: bool,
) {
    match st.pointer.clone() {
        PointerMode::Idle => {
            // Hover: trim-edge cursor over clip edges.
            let cursor = match clip_hit(st, x_px, y_px) {
                Some((_, _, GrabZone::LeftEdge | GrabZone::RightEdge)) => 1,
                _ => 0,
            };
            window.set_timeline_cursor(cursor);
        }
        PointerMode::Scrub => scrub_to(window, st, x_px),
        PointerMode::Scrollbar { grab_dx_px } => {
            let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
            st.scroll_offset_secs = geometry::scroll_offset_for_thumb_x(
                x_px - grab_dx_px,
                st.session.duration_secs(),
                viewport,
                st.viewport_width_px,
            );
            refresh(window, st);
        }
        PointerMode::Clip(mut drag_state) => {
            if !drag_state.active {
                let dx = x_px - drag_state.press_x_px;
                let dy = y_px - drag_state.press_y_px;
                if (dx * dx + dy * dy).sqrt() < drag::DRAG_THRESHOLD_PX {
                    return;
                }
                drag_state.active = true;
                // Dragging is an edit: stop playback (the player's
                // segment snapshot is about to be invalidated).
                stop_playback(window, st);
            }
            update_drag_preview(st, &mut drag_state, x_px, y_px, alt);
            let (start, duration, _) = drag_state.preview;
            let status = match drag_state.kind {
                DragKind::Move => i18n::trf(
                    st.lang,
                    Key::MoveStatus,
                    &[
                        &format!("{start:.2}"),
                        &format!("{duration:.2}"),
                        if drag_state.preview_track_index != drag_state.orig_track_index {
                            i18n::tr(st.lang, Key::OtherTrack)
                        } else {
                            ""
                        },
                    ],
                ),
                DragKind::TrimLeft | DragKind::TrimRight => i18n::trf(
                    st.lang,
                    Key::TrimStatus,
                    &[
                        &format!("{start:.2}"),
                        &format!("{:.2}", start + duration),
                        &format!("{duration:.2}"),
                    ],
                ),
                DragKind::Roll => i18n::trf(
                    st.lang,
                    Key::Rolled,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::Slip => i18n::trf(
                    st.lang,
                    Key::Slipped,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::Slide => i18n::trf(
                    st.lang,
                    Key::Slid,
                    &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                ),
                DragKind::RateStretch => {
                    i18n::trf(st.lang, Key::RateStretched, &[&format!("{duration:.2}")])
                }
            };
            st.pointer = PointerMode::Clip(drag_state);
            window.set_timeline_cursor(2);
            refresh(window, st);
            set_status(window, status);
        }
    }
}

/// Resolve the drag preview placement from the pointer position
/// (snap + collision/source clamping in `drag.rs`). Alt or the
/// tray snapping toggle disables snapping. The model is untouched until pointer-up.
pub(crate) fn update_drag_preview(
    st: &AppState,
    drag_state: &mut ClipDrag,
    x_px: f32,
    y_px: f32,
    alt: bool,
) {
    let time = geometry::x_to_time(x_px, st.px_per_sec, st.scroll_offset_secs);
    let snap_threshold = if alt || !st.snap_enabled {
        0.0
    } else {
        (drag::SNAP_THRESHOLD_PX / st.px_per_sec) as f64
    };
    let candidates = drag::snap_candidates(
        st.session.playhead_secs,
        &st.session.all_clip_spans(),
        drag_state.clip_id,
    );
    match drag_state.kind {
        DragKind::Move => {
            // Target row: the row under the pointer if it accepts
            // this clip kind, else keep the last legal row (the
            // clip visually bounces off illegal rows).
            if let Ok(timeline) = st.session.project().active_timeline() {
                if let Some(row) = geometry::track_index_at_y(y_px, timeline.tracks.len()) {
                    let row = strandcut_app::session::display_track_order(timeline)
                        .get(row)
                        .copied()
                        .unwrap_or(row);
                    let kind = timeline
                        .find_clip(drag_state.clip_id)
                        .map(|(_, c)| c.kind)
                        .unwrap_or(ClipKind::Video);
                    if drag::track_accepts(
                        kind,
                        &timeline.tracks[row].name,
                        strandcut_app::session::TITLE_TRACK_NAME,
                        strandcut_app::session::SUBTITLE_TRACK_NAME,
                    ) {
                        drag_state.preview_track_index = row;
                    }
                }
            }
            let target_spans: Vec<drag::ClipSpan> = st
                .session
                .track_clip_spans(drag_state.preview_track_index)
                .into_iter()
                .filter(|span| span.clip_id != drag_state.clip_id)
                .collect();
            let resolution = drag::resolve_move_start(
                time - drag_state.grab_offset_secs,
                drag_state.orig.1,
                &target_spans,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = (resolution.start_secs, drag_state.orig.1, drag_state.orig.2);
            drag_state.snap_line_secs = resolution.snap_line_secs;
        }
        DragKind::TrimLeft => {
            let spans = st.session.track_clip_spans(drag_state.orig_track_index);
            let (prev_end, _) = drag::neighbour_bounds(
                &spans,
                drag_state.clip_id,
                drag_state.orig.0,
                drag_state.orig.0 + drag_state.orig.1,
            );
            let (placement, snap_line) = drag::resolve_trim_left_with_speed(
                drag_state.orig,
                time,
                prev_end,
                drag_state.source_duration_secs.is_some(),
                &drag_state.orig_p1,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = placement;
            drag_state.snap_line_secs = snap_line;
        }
        DragKind::TrimRight => {
            let spans = st.session.track_clip_spans(drag_state.orig_track_index);
            let (_, next_start) = drag::neighbour_bounds(
                &spans,
                drag_state.clip_id,
                drag_state.orig.0,
                drag_state.orig.0 + drag_state.orig.1,
            );
            let (placement, snap_line) = drag::resolve_trim_right_with_speed(
                drag_state.orig,
                time,
                next_start,
                drag_state.source_duration_secs,
                &drag_state.orig_p1,
                &candidates,
                snap_threshold,
            );
            drag_state.preview = placement;
            drag_state.snap_line_secs = snap_line;
        }
        DragKind::Roll | DragKind::Slip | DragKind::Slide | DragKind::RateStretch => {
            // Trim tool group (#4): delta from the press point,
            // clamped so preview and commit agree; the core
            // command revalidates source limits exactly.
            let press_time = drag_state.orig.0 + drag_state.grab_offset_secs;
            let raw_delta = time - press_time;
            drag_state.tool_raw_delta_secs = raw_delta;
            drag_state.snap_line_secs = None;
            drag_state.preview_overrides.clear();
            let timeline = st.session.project().active_timeline().ok();
            let track_clips: Vec<strandcut_core::Clip> = timeline
                .and_then(|t| t.tracks.get(drag_state.orig_track_index))
                .map(|track| {
                    track
                        .clips_sorted()
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let orig_end = drag_state.orig.0 + drag_state.orig.1;
            let prev = track_clips
                .iter()
                .find(|c| (c.end_secs() - drag_state.orig.0).abs() <= 1e-9)
                .cloned();
            let next = track_clips
                .iter()
                .find(|c| (c.start_secs - orig_end).abs() <= 1e-9)
                .cloned();
            let min_dur = drag::MIN_CLIP_DURATION_SECS;
            match drag_state.kind {
                DragKind::Roll => {
                    let (min_delta, max_delta) = match &next {
                        Some(next) => (
                            (-(drag_state.orig.1 - min_dur)).max(-next.source_in_secs),
                            next.duration_secs - min_dur,
                        ),
                        None => (0.0, 0.0),
                    };
                    let delta = drag::clamp_tool_delta(raw_delta, min_delta, max_delta);
                    drag_state.tool_delta_secs = delta;
                    if let Some(next) = &next {
                        let (left, right) = drag::roll_preview(
                            drag_state.orig,
                            (next.start_secs, next.duration_secs, next.source_in_secs),
                            delta,
                        );
                        drag_state.preview = left;
                        drag_state.preview_overrides = vec![(next.id, right)];
                    } else {
                        drag_state.preview = drag_state.orig;
                    }
                }
                DragKind::Slip => {
                    let span = drag_state.orig_p1.source_span_secs(drag_state.orig.1);
                    let max_delta = drag_state
                        .source_duration_secs
                        .map(|duration| duration - drag_state.orig.2 - span)
                        .unwrap_or(f64::MAX);
                    let delta = drag::clamp_tool_delta(raw_delta, -drag_state.orig.2, max_delta);
                    drag_state.tool_delta_secs = delta;
                    drag_state.preview = drag::slip_preview(drag_state.orig, delta);
                }
                DragKind::Slide => {
                    let (min_delta, max_delta) = match (&prev, &next) {
                        (Some(prev), Some(next)) => (
                            (-(prev.duration_secs - min_dur)).max(-next.source_in_secs),
                            next.duration_secs - min_dur,
                        ),
                        _ => (0.0, 0.0),
                    };
                    let delta = drag::clamp_tool_delta(raw_delta, min_delta, max_delta);
                    drag_state.tool_delta_secs = delta;
                    if let (Some(prev), Some(next)) = (&prev, &next) {
                        let (prev_p, clip_p, next_p) = drag::slide_preview(
                            (prev.start_secs, prev.duration_secs, prev.source_in_secs),
                            drag_state.orig,
                            (next.start_secs, next.duration_secs, next.source_in_secs),
                            delta,
                        );
                        drag_state.preview = clip_p;
                        drag_state.preview_overrides = vec![(prev.id, prev_p), (next.id, next_p)];
                    } else {
                        drag_state.preview = drag_state.orig;
                    }
                }
                DragKind::RateStretch => {
                    // Slower stretch may not overlap the next
                    // clip (core rejects); clamp flush to it.
                    let spans = st.session.track_clip_spans(drag_state.orig_track_index);
                    let (_, next_start) = drag::neighbour_bounds(
                        &spans,
                        drag_state.clip_id,
                        drag_state.orig.0,
                        orig_end,
                    );
                    let max_delta = next_start.map(|start| start - orig_end).unwrap_or(f64::MAX);
                    let delta = drag::clamp_tool_delta(
                        raw_delta,
                        -(drag_state.orig.1 - min_dur),
                        max_delta,
                    );
                    drag_state.tool_delta_secs = delta;
                    drag_state.preview = drag::rate_stretch_preview(drag_state.orig, delta);
                }
                _ => unreachable!(),
            }
        }
    }
}

pub(crate) fn pointer_up(window: &MainWindow, st: &mut AppState, x_px: f32, y_px: f32, alt: bool) {
    let mode = std::mem::replace(&mut st.pointer, PointerMode::Idle);
    window.set_timeline_cursor(0);
    match mode {
        PointerMode::Clip(mut drag_state) if drag_state.active => {
            // Final resolve at the release point, then commit as
            // ONE command (one undo step, dirty + autosave debounce
            // start here — never during the drag).
            update_drag_preview(st, &mut drag_state, x_px, y_px, alt);
            // Trim tools commit the clamped delta; a fully
            // clamped drag (missing neighbour) commits the raw
            // delta so the core error surfaces explicitly.
            let tool_delta = if drag_state.tool_delta_secs.abs() < 1e-9
                && drag_state.tool_raw_delta_secs.abs() >= 1e-9
            {
                drag_state.tool_raw_delta_secs
            } else {
                drag_state.tool_delta_secs
            };
            let result = match drag_state.kind {
                DragKind::Move => st.session.move_clip(
                    drag_state.clip_id,
                    drag_state.preview_track_index,
                    drag_state.preview.0,
                ),
                DragKind::TrimLeft | DragKind::TrimRight => {
                    st.session.trim_clip(drag_state.clip_id, drag_state.preview)
                }
                DragKind::Roll => st.session.roll_selected(tool_delta),
                DragKind::Slip => st.session.slip_selected(tool_delta),
                DragKind::Slide => st.session.slide_selected(tool_delta),
                DragKind::RateStretch => st.session.rate_stretch_selected(drag_state.preview.1),
            };
            match result {
                Ok(true) => {
                    after_edit(window, st);
                    set_status(
                        window,
                        match drag_state.kind {
                            DragKind::Roll => i18n::trf(
                                st.lang,
                                Key::Rolled,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::Slip => i18n::trf(
                                st.lang,
                                Key::Slipped,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::Slide => i18n::trf(
                                st.lang,
                                Key::Slid,
                                &[&format!("{:+.2}", drag_state.tool_delta_secs)],
                            ),
                            DragKind::RateStretch => i18n::trf(
                                st.lang,
                                Key::RateStretched,
                                &[&format!("{:.2}", drag_state.preview.1)],
                            ),
                            DragKind::Move => i18n::tr(st.lang, Key::ClipMoved).to_string(),
                            _ => i18n::tr(st.lang, Key::ClipTrimmed).to_string(),
                        },
                    );
                }
                Ok(false) => refresh(window, st),
                Err(message) => {
                    refresh(window, st);
                    set_status(window, i18n::localize_error(st.lang, &message));
                }
            }
        }
        // Click-select (below threshold), scrub end, scrollbar end:
        // selection/playhead/offset already applied live.
        _ => refresh(window, st),
    }
}

/// Esc / pointer-cancel: drop any in-progress drag preview; the
/// model was never touched, so there is nothing to roll back.
pub(crate) fn cancel_pointer(window: &MainWindow, st: &mut AppState) {
    let was_dragging = matches!(&st.pointer, PointerMode::Clip(d) if d.active);
    st.pointer = PointerMode::Idle;
    window.set_timeline_cursor(0);
    refresh(window, st);
    if was_dragging {
        set_status(window, i18n::tr(st.lang, Key::DragCancelled));
    }
}

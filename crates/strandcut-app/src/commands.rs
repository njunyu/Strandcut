//! Split from main.rs (engineering batch A): commands domain.
use super::*;

/// Execute a registry command by invoking the matching GUI
/// callback (the same entry the buttons use).
pub(crate) fn dispatch_command(window: &MainWindow, id: &str) {
    match id {
        "file.new" => window.invoke_new_project(),
        "file.open" => window.invoke_open_project(),
        "file.save" => window.invoke_save_project(),
        "file.home" => window.invoke_go_home(),
        "file.import_media" => window.invoke_import_media(),
        "file.export_video" => window.invoke_open_export_settings(),
        "file.canvas" => window.invoke_open_canvas_settings(),
        "app.settings" => window.invoke_toggle_settings(),
        "edit.undo" => window.invoke_undo(),
        "edit.redo" => window.invoke_redo(),
        "edit.split" => window.invoke_split_clip(),
        "edit.delete" => window.invoke_delete_clip(),
        "edit.ripple_delete" => window.invoke_delete_clip(),
        "edit.add_title" => window.invoke_add_title(),
        "edit.add_subtitle" => window.invoke_add_subtitle(),
        "edit.import_subtitles" => window.invoke_import_subtitles(),
        "edit.export_subtitles" => window.invoke_export_subtitles(),
        "edit.cancel" => window.invoke_cancel_drag(),
        "edit.ripple_trim_head" => window.invoke_ripple_trim_head(),
        "edit.ripple_trim_tail" => window.invoke_ripple_trim_tail(),
        "edit.nudge_left" => window.invoke_nudge_left(),
        "edit.nudge_right" => window.invoke_nudge_right(),
        "edit.insert" => window.invoke_insert_edit(),
        "edit.overwrite" => window.invoke_overwrite_edit(),
        "edit.lift" => window.invoke_lift_range(),
        "edit.extract" => window.invoke_extract_range(),
        "edit.mark_in" => window.invoke_program_mark_in(),
        "edit.mark_out" => window.invoke_program_mark_out(),
        "edit.clear_marks" => window.invoke_program_clear_marks(),
        "source.mark_in" => window.invoke_program_mark_in(),
        "source.mark_out" => window.invoke_program_mark_out(),
        "source.clear_marks" => window.invoke_program_clear_marks(),
        "source.play_pause" => window.invoke_play_pause(),
        "tool.selection" => window.invoke_select_tool(0),
        "tool.roll" => window.invoke_select_tool(1),
        "tool.slip" => window.invoke_select_tool(2),
        "tool.slide" => window.invoke_select_tool(3),
        "tool.rate_stretch" => window.invoke_select_tool(4),
        "playback.play_pause" => window.invoke_play_pause(),
        "playback.shuttle_reverse" => window.invoke_shuttle_j(),
        "playback.shuttle_stop" => window.invoke_shuttle_k(),
        "playback.shuttle_forward" => window.invoke_shuttle_l(),
        "playback.jump_start" => window.invoke_jump_to_start(),
        "playback.jump_end" => window.invoke_jump_to_end(),
        "marker.add" => window.invoke_add_marker(),
        "marker.next" => window.invoke_next_marker(),
        "marker.prev" => window.invoke_prev_marker(),
        "marker.list" => window.invoke_open_markers(),
        "history.panel" => window.invoke_open_history(),
        "view.toggle_snap" => window.invoke_toggle_snap(),
        "view.zoom_in" => window.invoke_zoom_in(),
        "view.zoom_out" => window.invoke_zoom_out(),
        "view.fit" => window.invoke_fit_zoom(window.get_timeline_width()),
        "ai.auto_captions" => window.invoke_open_ai_captions(),
        "ai.tts_voiceover" => window.invoke_open_ai_tool(0),
        "ai.denoise_clip" => window.invoke_open_ai_tool(1),
        "ai.remove_background" => window.invoke_open_ai_tool(2),
        "ai.upscale_clip" => window.invoke_open_ai_tool(3),
        "ai.stabilize_clip" => window.invoke_open_ai_tool(4),
        "ai.separate_clip" => window.invoke_open_ai_tool(5),
        _ => {}
    }
}

/// Reset scroll/drag state (new/open/recovered project).
pub(crate) fn reset_view(st: &mut AppState) {
    st.scroll_offset_secs = 0.0;
    st.pointer = PointerMode::Idle;
    st.follow_playhead = true;
    st.shuttle.set_rate(0.0);
    st.selected_marker = None;
    st.shown_source_frame = None;
    st.pending_frames.clear();
    st.last_program_frame = None;
    st.scopes_frame_sig = 0;
    st.has_scopes = false;
    st.curve_selected_point = None;
    st.mixer_levels.clear();
}

/// Zoom by `factor`, anchored on the playhead when it is visible.
pub(crate) fn zoom_by(window: &MainWindow, st: &mut AppState, factor: f32) {
    let new_px = geometry::zoomed_px_per_sec(st.px_per_sec, factor);
    st.scroll_offset_secs = geometry::zoom_scroll_offset(
        st.scroll_offset_secs,
        st.px_per_sec,
        new_px,
        st.session.playhead_secs,
        st.viewport_width_px,
    );
    st.px_per_sec = new_px;
    refresh(window, st);
}

/// Home/End: move the playhead and scroll it into view.
pub(crate) fn jump_playhead(window: &MainWindow, st: &mut AppState, secs: f64) {
    st.session.playhead_secs = secs.clamp(0.0, st.session.duration_secs().max(0.0));
    let viewport = geometry::viewport_secs(st.viewport_width_px, st.px_per_sec);
    st.scroll_offset_secs =
        geometry::follow_scroll_offset(st.scroll_offset_secs, st.session.playhead_secs, viewport);
    #[cfg(feature = "libav")]
    if st.playing {
        let playhead = st.session.playhead_secs;
        if let Some(player) = &mut st.player {
            player.seek(playhead, Instant::now());
        }
    }
    refresh(window, st);
    update_preview(window, st);
}

/// Wheel over the timeline. Shift+wheel or a dominant horizontal
/// delta (trackpad) scrolls; plain wheel zooms at the playhead.
/// Slint reports wheel-up / swipe-right as positive deltas, so
/// scrolling right (offset grows) subtracts the delta.
pub(crate) fn timeline_scroll(
    window: &MainWindow,
    st: &mut AppState,
    delta_x: f32,
    delta_y: f32,
    shift: bool,
) {
    if shift || delta_x.abs() > delta_y.abs() {
        let delta = if delta_x.abs() > delta_y.abs() {
            delta_x
        } else {
            delta_y
        };
        st.scroll_offset_secs -= (delta / st.px_per_sec) as f64;
        if st.playing {
            // Manual scroll during playback: stop following until
            // the next Play press.
            st.follow_playhead = false;
        }
        refresh(window, st);
    } else if delta_y != 0.0 {
        // ~1.16x per wheel notch (120px), clamped per event.
        let factor = (1.0013f32).powf(delta_y).clamp(0.5, 2.0);
        zoom_by(window, st, factor);
    }
}

pub(crate) fn save(window: &MainWindow, st: &mut AppState) {
    if st.session.project_path.is_some() {
        match st.session.save() {
            Ok(path) => {
                record_recent_for_session(st);
                refresh(window, st);
                set_status(
                    window,
                    i18n::trf(st.lang, Key::Saved, &[&path.display().to_string()]),
                );
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
        return;
    }
    let picked = rfd::FileDialog::new()
        .set_title(i18n::tr(st.lang, Key::DialogSave))
        .add_filter(i18n::tr(st.lang, Key::FilterProject), &["json"])
        .set_file_name("untitled.strandcut.json")
        .save_file();
    if let Some(path) = picked {
        let path = ensure_project_extension(&path);
        match st.session.save_as(&path) {
            Ok(()) => {
                record_recent_for_session(st);
                refresh(window, st);
                set_status(
                    window,
                    i18n::trf(st.lang, Key::Saved, &[&path.display().to_string()]),
                );
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    }
}

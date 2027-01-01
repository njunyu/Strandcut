//! Callback wiring: timeline domain.
use super::*;

/// Wire the timeline callbacks.
pub(crate) fn wire_timeline(window: &MainWindow, state: &Shared) {
    macro_rules! on {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move || {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                #[allow(clippy::redundant_closure_call)]
                ($body)(&window, &mut st);
            });
        }};
    }
    // Track-header lock / sync-lock toggles (undoable).
    for sync in [false, true] {
        let weak = window.as_weak();
        let state = state.clone();
        let handler = move |index: i32| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.toggle_track_lock(index.max(0) as usize, sync) {
                Ok(on) => {
                    after_edit(&window, &mut st);
                    set_status(
                        &window,
                        i18n::tr(
                            st.lang,
                            match (sync, on) {
                                (false, true) => Key::TrackLockedOn,
                                (false, false) => Key::TrackLockedOff,
                                (true, true) => Key::TrackSyncOn,
                                (true, false) => Key::TrackSyncOff,
                            },
                        ),
                    );
                }
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        };
        if sync {
            window.on_toggle_track_sync_lock(handler);
        } else {
            window.on_toggle_track_lock(handler);
        }
    }

    on!(on_add_marker, |window: &MainWindow, st: &mut AppState| {
        add_marker_at_playhead(window, st);
    });

    on!(on_prev_marker, |window: &MainWindow, st: &mut AppState| {
        jump_to_marker(window, st, false);
    });

    on!(on_next_marker, |window: &MainWindow, st: &mut AppState| {
        jump_to_marker(window, st, true);
    });

    on!(
        on_open_markers,
        |_window: &MainWindow, _st: &mut AppState| {
            // Marker popup removed; keep callback as a no-op for keymap compatibility.
        }
    );

    on!(on_open_history, |window: &MainWindow, st: &mut AppState| {
        window.set_history_panel_visible(true);
        refresh(window, st);
    });

    on!(
        on_delete_marker,
        |window: &MainWindow, st: &mut AppState| {
            let Some(marker_id) = st.selected_marker else {
                return;
            };
            match st.session.delete_marker(marker_id) {
                Ok(()) => {
                    st.selected_marker = None;
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::MarkerDeleted));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(on_add_track, |window: &MainWindow, st: &mut AppState| {
        match st.session.add_track() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::AddTrack));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_split_clip, |window: &MainWindow, st: &mut AppState| {
        match st.session.split_at_playhead() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::SplitDone));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_delete_clip, |window: &MainWindow, st: &mut AppState| {
        // Unified delete: if a timeline keyframe diamond is selected,
        // delete all property keyframes at that timestamp (Option A).
        if let Some((clip_id, fraction)) = st.selected_keyframe.take() {
            match st.session.delete_keyframes_at(clip_id, fraction) {
                Ok(true) => {
                    after_edit(window, st);
                    set_status(
                        window,
                        if st.lang == Lang::Zh {
                            "已删除关键帧"
                        } else {
                            "Keyframe deleted"
                        },
                    );
                    return;
                }
                Ok(false) => {
                    // Keyframe no longer present; fall through to clip delete.
                }
                Err(message) => {
                    set_status(window, i18n::localize_error(st.lang, &message));
                    return;
                }
            }
        }
        match st.session.delete_selected() {
            Ok(()) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Deleted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_keyframe(move |clip_id, fraction| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let cid: strandcut_core::ClipId = clip_id as u64;
            let frac = (fraction as f64).clamp(0.0, 1.0);
            if let Some((start, duration)) = st.session.select_clip_by_id(cid) {
                st.selected_keyframe = Some((cid, frac));
                st.session.playhead_secs = start + frac * duration;
                window.set_inspector_section(2);
                st.layout.active_mut().inspector_section = 2;
                refresh(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_move_keyframe(move |clip_id, old_frac, delta_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let cid: strandcut_core::ClipId = clip_id as u64;
            let old = (old_frac as f64).clamp(0.0, 1.0);
            if let Some((start, duration)) = st.session.select_clip_by_id(cid) {
                if duration > 1e-6 && st.px_per_sec > 0.0 {
                    let delta_secs = (delta_px as f64) / (st.px_per_sec as f64);
                    let mut new_frac = (old + delta_secs / duration).clamp(0.0, 1.0);
                    // Snap dragged keyframe to the playhead within 8px when snapping is on.
                    if st.snap_enabled {
                        let playhead_frac =
                            ((st.session.playhead_secs - start) / duration).clamp(0.0, 1.0);
                        let snap_tol = (8.0 / st.px_per_sec as f64) / duration;
                        if (new_frac - playhead_frac).abs() <= snap_tol {
                            new_frac = playhead_frac;
                        }
                    }
                    if let Ok(true) = st.session.move_keyframes_at(cid, old, new_frac) {
                        st.selected_keyframe = Some((cid, new_frac));
                        st.session.playhead_secs = start + new_frac * duration;
                        after_edit(&window, &mut st);
                    }
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_step_keyframe(move |dir| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((_, clip)) = st.session.selected_clip() else {
                return;
            };
            let current = st
                .selected_keyframe
                .filter(|(cid, _)| *cid == clip.id)
                .map(|(_, f)| f)
                .unwrap_or_else(|| {
                    if clip.duration_secs > 1e-6 {
                        ((st.session.playhead_secs - clip.start_secs) / clip.duration_secs)
                            .clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                });
            if let Some((start, duration, target)) = st.session.step_keyframe(clip.id, current, dir)
            {
                st.selected_keyframe = Some((clip.id, target));
                st.session.playhead_secs = start + target * duration;
                window.set_inspector_section(2);
                st.layout.active_mut().inspector_section = 2;
                refresh(&window, &mut st);
            }
        });
    }

    on!(
        on_clear_selection,
        |window: &MainWindow, st: &mut AppState| {
            if st.selected_keyframe.is_some() {
                st.selected_keyframe = None;
            } else {
                st.session.clear_selection();
            }
            refresh(window, st);
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_drag_overlay(move |dx_frac, dy_frac| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let (mut ox, mut oy) = if dx_frac == 0.0 && dy_frac == 0.0 {
                (0.0, 0.0)
            } else if let Some((_, clip)) = st.session.selected_clip() {
                let eval = clip.evaluated_at(st.session.playhead_secs);
                (
                    (eval.offset_x + dx_frac as f64).clamp(-0.5, 0.5),
                    (eval.offset_y + dy_frac as f64).clamp(-0.5, 0.5),
                )
            } else {
                return;
            };
            // Magnetic center-axis snap when dragging near the middle of the canvas.
            if ox.abs() < 0.025 {
                ox = 0.0;
            }
            if oy.abs() < 0.025 {
                oy = 0.0;
            }
            let _ = st
                .session
                .set_selected_property(KeyframeProperty::OffsetX, ox);
            let _ = st
                .session
                .set_selected_property(KeyframeProperty::OffsetY, oy);
            after_edit(&window, &mut st);
        });
    }

    on!(on_add_title, |window: &MainWindow, st: &mut AppState| {
        match st
            .session
            .add_title_at_playhead(i18n::tr(st.lang, Key::TitleDefault))
        {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::TitleAdded));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_add_subtitle, |window: &MainWindow, st: &mut AppState| {
        match st
            .session
            .add_subtitle_at_playhead(i18n::tr(st.lang, Key::SubtitleDefault))
        {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::SubtitleAdded));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_toggle_snap, |window: &MainWindow, st: &mut AppState| {
        st.snap_enabled = !st.snap_enabled;
        window.set_snap_enabled(st.snap_enabled);
        let _ = i18n::save_pref("snap", if st.snap_enabled { "1" } else { "0" });
    });

    // Track-header eye toggle (undoable command). Mute
    // toggling lives in the mixer only (single-entry #10);
    // the track header shows a read-only muted indicator.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_toggle_track_visible(move |index: i32| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.toggle_track_flag(index.max(0) as usize, true) {
                Ok(()) => after_edit(&window, &mut st),
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        });
    }

    on!(on_zoom_in, |window: &MainWindow, st: &mut AppState| {
        zoom_by(window, st, 1.25);
    });

    on!(on_zoom_out, |window: &MainWindow, st: &mut AppState| {
        zoom_by(window, st, 0.8);
    });

    on!(on_jump_to_end, |window: &MainWindow, st: &mut AppState| {
        let end = st.session.duration_secs();
        jump_playhead(window, st, end);
    });

    on!(on_cancel_drag, |window: &MainWindow, st: &mut AppState| {
        cancel_pointer(window, st);
    });

    // Argument-carrying callbacks are wired manually.
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_marker(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let markers = st.session.markers();
            if let Some(marker) = markers.get(index.max(0) as usize) {
                st.selected_marker = Some(marker.id);
                let time = marker.time_secs;
                jump_playhead(&window, &mut st, time);
                refresh(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_marker(move |name, time_text, duration_text, color_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(marker_id) = st.selected_marker else {
                return;
            };
            let parsed = (
                time_text.trim().parse::<f64>(),
                duration_text.trim().parse::<f64>(),
            );
            let (Ok(time_secs), Ok(duration_secs)) = parsed else {
                set_status(&window, i18n::tr(st.lang, Key::MarkerBadNumber));
                return;
            };
            if !time_secs.is_finite()
                || time_secs < 0.0
                || !duration_secs.is_finite()
                || duration_secs < 0.0
            {
                set_status(&window, i18n::tr(st.lang, Key::MarkerBadNumber));
                return;
            }
            let color = MARKER_COLORS
                .get(color_index.max(0) as usize)
                .copied()
                .unwrap_or(MARKER_COLORS[0]);
            let marker = Marker {
                id: marker_id,
                time_secs,
                duration_secs,
                name: name.to_string(),
                color: color.to_string(),
            };
            match st.session.update_marker(marker) {
                Ok(()) => {
                    after_edit(&window, &mut st);
                    set_status(&window, i18n::tr(st.lang, Key::MarkerUpdated));
                }
                Err(message) => {
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_history_jump(move |position| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.jump_to_history(position.max(0) as usize) {
                Ok(moved) => {
                    after_edit(&window, &mut st);
                    set_status(
                        &window,
                        i18n::trf(st.lang, Key::HistoryJumped, &[&moved.to_string()]),
                    );
                }
                Err(message) => {
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_fit_zoom(move |width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.viewport_width_px = width_px;
            let duration = st.session.duration_secs().max(1.0);
            let available = (width_px - geometry::TRACK_HEADER_WIDTH_PX - 24.0).max(80.0);
            st.px_per_sec = (available / duration as f32)
                .clamp(geometry::MIN_PX_PER_SEC, geometry::MAX_PX_PER_SEC);
            st.scroll_offset_secs = 0.0;
            refresh(&window, &mut st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_resized(move |width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if (st.viewport_width_px - width_px).abs() > 0.5 {
                st.viewport_width_px = width_px;
                refresh(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_down(move |x_px, y_px, _alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_down(&window, &mut st, x_px, y_px);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_move(move |x_px, y_px, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_move(&window, &mut st, x_px, y_px, alt);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_up(move |x_px, y_px, alt| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            pointer_up(&window, &mut st, x_px, y_px, alt);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_pointer_cancel(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            cancel_pointer(&window, &mut st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_timeline_scroll(move |delta_x, delta_y, shift, width_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.viewport_width_px = width_px;
            timeline_scroll(&window, &mut st, delta_x, delta_y, shift);
        });
    }
}

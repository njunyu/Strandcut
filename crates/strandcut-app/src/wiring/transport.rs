//! Callback wiring: transport domain.
use super::*;

/// Wire the transport callbacks.
pub(crate) fn wire_transport(window: &MainWindow, state: &Shared) {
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
    on!(on_undo, |window: &MainWindow, st: &mut AppState| {
        match st.session.undo() {
            Ok(true) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Undone));
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingUndo)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_redo, |window: &MainWindow, st: &mut AppState| {
        match st.session.redo() {
            Ok(true) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Redone));
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingRedo)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_play_pause, |window: &MainWindow, st: &mut AppState| {
        if st.playing {
            stop_playback(window, st);
            update_preview(window, st);
        } else {
            start_normal_playback(window, st);
        }
    });

    on!(on_shuttle_j, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'j');
    });

    on!(on_shuttle_k, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'k');
    });

    on!(on_shuttle_l, |window: &MainWindow, st: &mut AppState| {
        shuttle_press(window, st, 'l');
    });

    on!(
        on_ripple_trim_head,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.ripple_trim_selected_head() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RippleTrimmedHead));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_ripple_trim_tail,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.ripple_trim_selected_tail() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::RippleTrimmedTail));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(on_nudge_left, |window: &MainWindow, st: &mut AppState| {
        nudge(window, st, -1);
    });

    on!(on_nudge_right, |window: &MainWindow, st: &mut AppState| {
        nudge(window, st, 1);
    });

    // ---- Three-point editing / trim tools ----
    on!(
        on_program_activate,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.source_active = false;
            refresh_source_monitor(window, st);
        }
    );

    on!(
        on_program_mark_in,
        |window: &MainWindow, st: &mut AppState| {
            st.session.mark_program_in();
            refresh_source_monitor(window, st);
            let at = format!("{:.2}", st.session.playhead_secs);
            set_status(window, i18n::trf(st.lang, Key::MarkedIn, &[&at]));
        }
    );

    on!(
        on_program_mark_out,
        |window: &MainWindow, st: &mut AppState| {
            st.session.mark_program_out();
            refresh_source_monitor(window, st);
            let at = format!("{:.2}", st.session.playhead_secs);
            set_status(window, i18n::trf(st.lang, Key::MarkedOut, &[&at]));
        }
    );

    on!(
        on_program_clear_marks,
        |window: &MainWindow, st: &mut AppState| {
            st.session.clear_program_marks();
            refresh_source_monitor(window, st);
            set_status(window, i18n::tr(st.lang, Key::MarksCleared));
        }
    );

    on!(on_insert_edit, |window: &MainWindow, st: &mut AppState| {
        st.session.source.playing = false;
        match st.session.insert_source_at_playhead() {
            Ok(_) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Inserted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(
        on_overwrite_edit,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.playing = false;
            match st.session.overwrite_source_at_playhead() {
                Ok(_) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Overwritten));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_append_source,
        |window: &MainWindow, st: &mut AppState| {
            st.session.source.playing = false;
            match st.session.append_source() {
                Ok(_) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Appended));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(on_lift_range, |window: &MainWindow, st: &mut AppState| {
        match st.session.lift_range() {
            Ok(()) => {
                after_edit(window, st);
                set_status(window, i18n::tr(st.lang, Key::Lifted));
            }
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(
        on_extract_range,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.extract_range() {
                Ok(()) => {
                    after_edit(window, st);
                    set_status(window, i18n::tr(st.lang, Key::Extracted));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_cycle_video_target,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.cycle_target_track(true) {
                Ok(name) => {
                    refresh(window, st);
                    let name = i18n::track_display_name(st.lang, &name);
                    set_status(window, i18n::trf(st.lang, Key::PatchVideo, &[&name]));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    on!(
        on_cycle_audio_target,
        |window: &MainWindow, st: &mut AppState| {
            match st.session.cycle_target_track(false) {
                Ok(name) => {
                    refresh(window, st);
                    let name = i18n::track_display_name(st.lang, &name);
                    set_status(window, i18n::trf(st.lang, Key::PatchAudio, &[&name]));
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    );

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_select_tool(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.tool = ToolMode::from_index(index);
            window.set_tool_index(st.tool.index());
            let label = registry_command(st.tool.registry_id())
                .map(|meta| meta.label(ui_lang(st.lang)))
                .unwrap_or_default();
            set_status(&window, i18n::trf(st.lang, Key::ToolSet, &[label]));
        });
    }

    on!(
        on_jump_to_start,
        |window: &MainWindow, st: &mut AppState| {
            jump_playhead(window, st, 0.0);
        }
    );
}

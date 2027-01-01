//! Callback wiring: p1 domain.
use super::*;

/// Wire the p1 callbacks.
pub(crate) fn wire_p1(window: &MainWindow, state: &Shared) {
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
    macro_rules! p1_callback1 {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let result: Result<bool, String> = $body(&mut st, a);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => set_status(&window, i18n::tr(st.lang, Key::NothingToChange)),
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    macro_rules! p1_callback {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a, b| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let result: Result<bool, String> = $body(&mut st, a, b);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => {}
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    macro_rules! edit_callback {
        ($method:ident, $body:expr) => {{
            let weak = window.as_weak();
            let state = state.clone();
            window.$method(move |a, b, c| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                #[allow(clippy::redundant_closure_call)]
                let result: Result<bool, String> = ($body)(&mut st, a, b, c);
                match result {
                    Ok(true) => {
                        refresh(&window, &mut st);
                        update_preview(&window, &mut st);
                    }
                    Ok(false) => {}
                    Err(message) => {
                        refresh(&window, &mut st);
                        set_status(&window, i18n::localize_error(st.lang, &message));
                    }
                }
            });
        }};
    }
    p1_callback1!(on_add_keyframe, |st: &mut AppState, index: i32| {
        st.session
            .add_keyframe_at_playhead(property_from_index(index))
    });

    p1_callback1!(on_delete_keyframe, |st: &mut AppState, index: i32| {
        st.session
            .delete_keyframe_near_playhead(property_from_index(index))
    });

    p1_callback1!(on_remove_effect, |st: &mut AppState, index: i32| {
        st.session.remove_effect(index.max(0) as usize)
    });

    edit_callback!(
        on_color_set_param,
        |st: &mut AppState, section: i32, param: i32, value: f32| {
            match color_section_kind(section) {
                Some(kind) => st
                    .session
                    .set_color_param(kind, param.max(0) as usize, value as f64),
                None => Ok(false),
            }
        }
    );

    p1_callback!(
        on_color_set_enabled,
        |st: &mut AppState, section: i32, enabled: bool| {
            match color_section_kind(section) {
                Some(kind) => st.session.set_color_enabled(kind, enabled),
                None => Ok(false),
            }
        }
    );

    p1_callback1!(on_color_add, |st: &mut AppState, section: i32| {
        match color_section_kind(section) {
            Some(kind) => st.session.set_color_enabled(kind, true),
            None => Ok(false),
        }
    });

    p1_callback1!(on_color_remove, |st: &mut AppState, section: i32| {
        match color_section_kind(section) {
            Some(kind) => st.session.remove_color_effect(kind),
            None => Ok(false),
        }
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_color_toggle_section(move |section| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some(flag) = st.color_expanded.get_mut(section.max(0) as usize) {
                *flag = !*flag;
            }
            refresh_color_pane(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_curve_channel_changed(move |channel| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.curve_channel = (channel.max(0) as usize).min(3);
            st.curve_selected_point = None;
            refresh_color_pane(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_curve_select_point(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.curve_selected_point = Some(index.max(0) as usize);
            refresh_color_pane(&window, &st);
        });
    }

    p1_callback!(on_curve_add_point, |st: &mut AppState, x: f32, y: f32| {
        let mut points = curve_editor_points(st);
        points.push(((x as f64).clamp(0.0, 1.0), (y as f64).clamp(0.0, 1.0)));
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        st.curve_selected_point = points
            .iter()
            .position(|(px, _)| (*px - x as f64).abs() < 1e-9);
        let channel = st.curve_channel;
        st.session.set_curve_channel(channel, points)
    });

    edit_callback!(
        on_curve_move_point,
        |st: &mut AppState, index: i32, x: f32, y: f32| {
            let mut points = curve_editor_points(st);
            let index = index.max(0) as usize;
            if index >= points.len() {
                return Ok(false);
            }
            // Endpoints keep x = 0/1; interior points stay
            // between their neighbours (no reordering).
            let (min_x, max_x) = if index == 0 {
                (0.0, 0.0)
            } else if index + 1 == points.len() {
                (1.0, 1.0)
            } else {
                (points[index - 1].0 + 0.001, points[index + 1].0 - 0.001)
            };
            points[index] = ((x as f64).clamp(min_x, max_x), (y as f64).clamp(0.0, 1.0));
            st.curve_selected_point = Some(index);
            let channel = st.curve_channel;
            st.session.set_curve_channel(channel, points)
        }
    );

    on!(
        on_curve_delete_point,
        |window: &MainWindow, st: &mut AppState| {
            let points = curve_editor_points(st);
            match st.curve_selected_point {
                Some(index) if index > 0 && index + 1 < points.len() => {
                    let mut points = points;
                    points.remove(index);
                    st.curve_selected_point = None;
                    let channel = st.curve_channel;
                    match st.session.set_curve_channel(channel, points) {
                        Ok(true) => {
                            refresh(window, st);
                            update_preview(window, st);
                        }
                        Ok(false) => {}
                        Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
                    }
                }
                _ => set_status(window, i18n::tr(st.lang, Key::CurveEndpointKeep)),
            }
        }
    );

    on!(on_curve_reset, |window: &MainWindow, st: &mut AppState| {
        st.curve_selected_point = None;
        let channel = st.curve_channel;
        match st.session.set_curve_channel(channel, Vec::new()) {
            Ok(true) => {
                refresh(window, st);
                update_preview(window, st);
            }
            Ok(false) => {}
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    on!(on_lut_choose, |window: &MainWindow, st: &mut AppState| {
        let picked = rfd::FileDialog::new()
            .set_title(i18n::tr(st.lang, Key::DialogLut))
            .add_filter(i18n::tr(st.lang, Key::FilterCube), &["cube"])
            .pick_file();
        if let Some(path) = picked {
            match st.session.set_color_lut(&path) {
                Ok(_) => {
                    refresh(window, st);
                    update_preview(window, st);
                    set_status(
                        window,
                        i18n::trf(st.lang, Key::LutApplied, &[&path.display().to_string()]),
                    );
                }
                Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
            }
        }
    });

    on!(on_lut_clear, |window: &MainWindow, st: &mut AppState| {
        match st.session.clear_color_lut() {
            Ok(true) => {
                refresh(window, st);
                update_preview(window, st);
            }
            Ok(false) => set_status(window, i18n::tr(st.lang, Key::NothingToChange)),
            Err(message) => set_status(window, i18n::localize_error(st.lang, &message)),
        }
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_effect_search(move |query| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.effect_query = query.to_string();
            refresh_effect_browser(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_effect_category(move |category| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.effect_category = category.clamp(0, 2);
            refresh_effect_browser(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_browser_apply(move |def_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some(def) = effect_defs().get(def_index.max(0) as usize) else {
                return;
            };
            // LUT needs a file first; cancelling adds nothing.
            let result = if def.kind == EffectKind::Lut {
                match rfd::FileDialog::new()
                    .set_title(i18n::tr(st.lang, Key::DialogLut))
                    .add_filter(i18n::tr(st.lang, Key::FilterCube), &["cube"])
                    .pick_file()
                {
                    Some(path) => st.session.add_lut_effect(&path),
                    None => return,
                }
            } else {
                st.session.add_effect(def.kind)
            };
            match result {
                Ok(_) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                    set_status(
                        &window,
                        i18n::trf(st.lang, Key::EffectApplied, &[def_label(st.lang, def)]),
                    );
                }
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }
}

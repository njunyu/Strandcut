//! Callback wiring: inspector domain.
use super::*;

/// Wire the inspector callbacks.
pub(crate) fn wire_inspector(window: &MainWindow, state: &Shared) {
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
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_opacity(move |value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st
                .session
                .set_selected_property(KeyframeProperty::Opacity, value as f64)
            {
                Ok(true) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                }
                Ok(false) => {}
                Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
            }
        });
    }

    {
        // Constant speed slider/presets: span-preserving,
        // coalesced in the session; overlap errors surface.
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_speed(move |value| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            match st.session.set_selected_speed(value as f64) {
                Ok(true) => {
                    after_edit(&window, &mut st);
                    if let Some((_, clip)) = st.session.selected_clip() {
                        set_status(
                            &window,
                            i18n::trf(
                                st.lang,
                                Key::SpeedSet,
                                &[
                                    &format!("{:.2}", clip.p1.speed),
                                    &format!("{:.2}", clip.duration_secs),
                                ],
                            ),
                        );
                    }
                }
                Ok(false) => {}
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    p1_callback!(
        on_set_property,
        |st: &mut AppState, index: i32, value: f32| {
            st.session
                .set_selected_property(property_from_index(index), value as f64)
        }
    );

    p1_callback!(
        on_set_transition,
        |st: &mut AppState, index: i32, duration: f32| {
            let kind = match index {
                1 => Some(TransitionKind::Crossfade),
                2 => Some(TransitionKind::DipToBlack),
                _ => None,
            };
            st.session
                .set_selected_transition_kind(kind, (duration as f64).clamp(0.05, 10.0))
        }
    );

    // Generated chain-row slider: (effect, param, value)
    // needs a 3-arg callback, wired explicitly below.
    p1_callback!(
        on_toggle_effect,
        |st: &mut AppState, index: i32, enabled: bool| {
            st.session
                .set_effect(index.max(0) as usize, None, Some(enabled))
        }
    );

    edit_callback!(
        on_set_effect_param,
        |st: &mut AppState, effect: i32, param: i32, value: f32| {
            st.session
                .set_effect_param(effect.max(0) as usize, param.max(0) as usize, value as f64)
        }
    );

    // Mixer strips: fader/pan drags coalesce in the session
    // (one undo step); mute reuses the track flag command.
    p1_callback!(
        on_mixer_set_gain_db,
        |st: &mut AppState, track: i32, db: f32| {
            let index = track.max(0) as usize;
            let Some((pan, solo)) = track_mix_of(st, index) else {
                return Ok(false);
            };
            st.session
                .set_track_mix(index, db_to_gain(db as f64), pan, solo)
        }
    );

    p1_callback!(
        on_mixer_set_pan,
        |st: &mut AppState, track: i32, pan: f32| {
            let index = track.max(0) as usize;
            let Some((gain, solo)) = track_gain_solo_of(st, index) else {
                return Ok(false);
            };
            st.session
                .set_track_mix(index, gain, (pan as f64).clamp(-1.0, 1.0), solo)
        }
    );

    p1_callback1!(on_mixer_toggle_mute, |st: &mut AppState, track: i32| {
        st.session
            .toggle_track_flag(track.max(0) as usize, false)
            .map(|_| true)
    });

    p1_callback1!(on_mixer_toggle_solo, |st: &mut AppState, track: i32| {
        let index = track.max(0) as usize;
        let Some((gain, pan, solo)) = track_mix_full_of(st, index) else {
            return Ok(false);
        };
        st.session.set_track_mix(index, gain, pan, !solo)
    });

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_keyframe_property_changed(move |_index| {
            let Some(window) = weak.upgrade() else { return };
            let st = state.borrow();
            refresh_easing(&window, &st);
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_easing(move |index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let property = property_from_index(window.get_keyframe_property_index());
            let easing = Easing::ALL
                .get(index.max(0) as usize)
                .copied()
                .unwrap_or(Easing::Linear);
            // Keep existing bezier handles when switching to
            // Bezier; seed defaults when there are none.
            let handles = st
                .session
                .selected_keyframe_easing(property)
                .and_then(|(_, _, handles)| handles);
            let result = st.session.set_keyframe_easing(
                property,
                easing,
                if easing == Easing::Bezier {
                    Some(handles.unwrap_or(BEZIER_DEFAULT_HANDLES))
                } else {
                    handles
                },
            );
            match result {
                Ok(true) => {
                    refresh(&window, &mut st);
                    update_preview(&window, &mut st);
                }
                Ok(false) => refresh(&window, &mut st),
                Err(message) => {
                    refresh(&window, &mut st);
                    set_status(&window, i18n::localize_error(st.lang, &message));
                }
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_bezier_move(move |handle, x, y| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let property = property_from_index(window.get_keyframe_property_index());
            let mut handles = st
                .session
                .selected_keyframe_easing(property)
                .and_then(|(_, _, handles)| handles)
                .unwrap_or(BEZIER_DEFAULT_HANDLES);
            let slot = if handle == 0 { 0 } else { 2 };
            handles[slot] = (x as f64).clamp(0.0, 1.0);
            handles[slot + 1] = (y as f64).clamp(-1.0, 2.0);
            match st
                .session
                .set_keyframe_easing(property, Easing::Bezier, Some(handles))
            {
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
    }
}

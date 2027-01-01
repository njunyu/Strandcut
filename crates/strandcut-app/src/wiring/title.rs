//! Callback wiring: title domain.
use super::*;

/// Wire the title callbacks.
pub(crate) fn wire_title(window: &MainWindow, state: &Shared) {
    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_apply_title(
            move |text, font_size, _color_index, anchor_index, _bg_index| {
                let Some(window) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                let (existing_style, is_subtitle) = st
                    .session
                    .selected_clip()
                    .map(|(_, clip)| (clip.title_style(), clip.kind == ClipKind::Subtitle))
                    .unwrap_or_default();
                let style = TextStyle {
                    font_size_px: f64::from(font_size),
                    anchor: match anchor_index {
                        0 => TitleAnchor::Top,
                        1 => TitleAnchor::Center,
                        _ => TitleAnchor::Bottom,
                    },
                    ..existing_style
                };
                match st.session.update_selected_title(text.to_string(), style) {
                    Ok(()) => {
                        after_edit(&window, &mut st);
                        set_status(
                            &window,
                            i18n::tr(
                                st.lang,
                                if is_subtitle {
                                    Key::SubtitleUpdated
                                } else {
                                    Key::TitleUpdated
                                },
                            ),
                        );
                    }
                    Err(message) => set_status(&window, i18n::localize_error(st.lang, &message)),
                }
            },
        );
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_color_hsv(move |is_bg, h, s, v, a| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            let (r, g, b) = strandcut_app::palette::hsv_to_rgb(h, s, v);
            if is_bg {
                let alpha = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
                style.box_background = alpha > 0;
                style.background_color = if alpha > 0 {
                    Some(strandcut_app::palette::format_hex_rgba(r, g, b, alpha))
                } else {
                    None
                };
            } else {
                style.color = strandcut_app::palette::format_hex_rgb(r, g, b);
            }
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_color_hex(move |is_bg, hex| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            if is_bg {
                let current_alpha = style
                    .background_color
                    .as_deref()
                    .and_then(strandcut_app::palette::parse_hex_rgba)
                    .map(|(_, _, _, a)| a)
                    .unwrap_or(180);
                let parsed = strandcut_app::palette::parse_hex_rgba(hex.as_str());
                let Some((r, g, b, a)) = parsed else {
                    set_status(
                        &window,
                        if st.lang == Lang::Zh {
                            "无效颜色值（格式 #RRGGBB 或 #RRGGBBAA）"
                        } else {
                            "Invalid hex color (#RRGGBB or #RRGGBBAA)"
                        },
                    );
                    return;
                };
                let hex_str = hex.trim().trim_start_matches('#');
                let out_a = if hex_str.len() == 8 { a } else { current_alpha };
                style.box_background = out_a > 0;
                style.background_color = if out_a > 0 {
                    Some(strandcut_app::palette::format_hex_rgba(r, g, b, out_a))
                } else {
                    None
                };
            } else {
                let Some(norm) = strandcut_app::palette::normalize_hex(hex.as_str(), Some(255))
                else {
                    set_status(
                        &window,
                        if st.lang == Lang::Zh {
                            "无效颜色值（格式 #RRGGBB）"
                        } else {
                            "Invalid hex color (#RRGGBB)"
                        },
                    );
                    return;
                };
                style.color = norm;
            }
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_toggle_title_bg_none(move || {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.box_background = false;
            style.background_color = None;
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_align(move |align_index| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.align = match align_index {
                0 => TextAlign::Left,
                2 => TextAlign::Right,
                _ => TextAlign::Center,
            };
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }

    {
        let weak = window.as_weak();
        let state = state.clone();
        window.on_set_title_outline(move |outline_px| {
            let Some(window) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((text, mut style)) = st.session.selected_clip().and_then(|(_, clip)| {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    Some((clip.text.clone().unwrap_or_default(), clip.title_style()))
                } else {
                    None
                }
            }) else {
                return;
            };
            style.outline_px = f64::from(outline_px.clamp(0.0, 10.0));
            if st.session.update_selected_title(text, style).is_ok() {
                after_edit(&window, &mut st);
            }
        });
    }
}

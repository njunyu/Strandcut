//! Split from main.rs (engineering batch A): color_audio domain.
use super::*;

pub(crate) fn color_section_kind(section: i32) -> Option<EffectKind> {
    COLOR_SECTIONS
        .get(section.max(0) as usize)
        .map(|(kind, _)| *kind)
}

/// Curve-editor points for the current channel (identity
/// channels show the two endpoints so dragging can start).
pub(crate) fn curve_editor_points(st: &AppState) -> Vec<(f64, f64)> {
    let curve = st.session.selected_curve();
    let points = curve.channel(st.curve_channel);
    if points.is_empty() {
        vec![(0.0, 0.0), (1.0, 1.0)]
    } else {
        points.clone()
    }
}

/// Sampled SVG path for the current curve channel
/// (0..100 viewbox, y flipped).
pub(crate) fn curve_path_commands(st: &AppState) -> String {
    let curve = st.session.selected_curve();
    let mut path = String::new();
    for i in 0..=64 {
        let x = i as f64 / 64.0;
        let y = curve.evaluate(st.curve_channel, x).clamp(0.0, 1.0);
        path.push_str(&format!(
            "{}{:.1} {:.1} ",
            if i == 0 { "M " } else { "L " },
            x * 100.0,
            (1.0 - y) * 100.0
        ));
    }
    path
}

/// Color pane rows: six section headers; expanded sections
/// add parameter sliders (LUT file row / curve editor
/// included). No selected clip = one honest note row.
pub(crate) fn refresh_color_pane(window: &MainWindow, st: &AppState) {
    window.set_curve_channel(st.curve_channel as i32);
    let mut rows: Vec<ColorRowView> = Vec::new();
    if st.session.selected_clip().is_none() {
        rows.push(ColorRowView {
            kind: 4,
            section: 0,
            param_index: -1,
            label: i18n::tr(st.lang, Key::ColorNoClip).into(),
            value: 0.0,
            minimum: 0.0,
            maximum: 1.0,
            value_text: "".into(),
            enabled: false,
            has_effect: false,
            expanded: false,
        });
        window.set_color_rows(ModelRc::new(VecModel::from(rows)));
        window.set_curve_points(ModelRc::new(VecModel::from(Vec::<CurvePointView>::new())));
        return;
    }
    for (section, (kind, title_key)) in COLOR_SECTIONS.iter().enumerate() {
        let effect = st.session.color_effect(*kind);
        let expanded = st.color_expanded[section];
        rows.push(ColorRowView {
            kind: 0,
            section: section as i32,
            param_index: -1,
            label: i18n::tr(st.lang, *title_key).into(),
            value: 0.0,
            minimum: 0.0,
            maximum: 1.0,
            value_text: "".into(),
            enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
            has_effect: effect.is_some(),
            expanded,
        });
        if !expanded {
            continue;
        }
        if *kind == EffectKind::Lut {
            let label = match effect.as_ref().and_then(|e| e.lut_path.clone()) {
                Some(path) => path,
                None => i18n::tr(st.lang, Key::LutNone).to_string(),
            };
            rows.push(ColorRowView {
                kind: 3,
                section: section as i32,
                param_index: -1,
                label: label.into(),
                value: 0.0,
                minimum: 0.0,
                maximum: 1.0,
                value_text: "".into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect
                    .as_ref()
                    .map(|e| e.lut_path.is_some())
                    .unwrap_or(false),
                expanded: true,
            });
        }
        if *kind == EffectKind::Curves {
            rows.push(ColorRowView {
                kind: 2,
                section: section as i32,
                param_index: -1,
                label: "".into(),
                value: 0.0,
                minimum: 0.0,
                maximum: 1.0,
                value_text: "".into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect.is_some(),
                expanded: true,
            });
        }
        for (param_index, param) in kind.def().params.iter().enumerate() {
            let value = effect
                .as_ref()
                .map(|e| e.param(param_index))
                .unwrap_or(param.neutral);
            rows.push(ColorRowView {
                kind: 1,
                section: section as i32,
                param_index: param_index as i32,
                label: match st.lang {
                    Lang::En => param.label_en,
                    Lang::Zh => param.label_zh,
                }
                .into(),
                value: value as f32,
                minimum: param.min as f32,
                maximum: param.max as f32,
                value_text: param_value_text(value).into(),
                enabled: effect.as_ref().map(|e| e.enabled).unwrap_or(false),
                has_effect: effect.is_some(),
                expanded: true,
            });
        }
    }
    window.set_color_rows(ModelRc::new(VecModel::from(rows)));
    let points: Vec<CurvePointView> = curve_editor_points(st)
        .into_iter()
        .enumerate()
        .map(|(index, (x, y))| CurvePointView {
            x: x as f32,
            y: y as f32,
            index: index as i32,
            selected: st.curve_selected_point == Some(index),
        })
        .collect();
    window.set_curve_points(ModelRc::new(VecModel::from(points)));
    window.set_curve_path(curve_path_commands(st).into());
}

/// Mixer strips in display-track order (model index kept
/// for callbacks), levels from the decaying display map.
pub(crate) fn refresh_mixer(window: &MainWindow, st: &AppState) {
    let mut strips = Vec::new();
    if let Ok(timeline) = st.session.project().active_timeline() {
        for &index in &display_track_order(timeline) {
            let track = &timeline.tracks[index];
            let (left, right) = st.mixer_levels.get(&index).copied().unwrap_or((0.0, 0.0));
            strips.push(MixerStripView {
                track_index: index as i32,
                label: i18n::track_display_name(st.lang, &track.name).into(),
                gain_db: gain_to_db(track.gain) as f32,
                pan: track.pan as f32,
                muted: track.muted,
                solo: track.solo,
                level_left: left,
                level_right: right,
                has_level: left > 0.001 || right > 0.001,
            });
        }
    }
    window.set_mixer_strips(ModelRc::new(VecModel::from(strips)));
}

/// (pan, solo) of a model track, for mixer callbacks that
/// change only the fader.
pub(crate) fn track_mix_of(st: &AppState, index: usize) -> Option<(f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.pan, track.solo))
}

/// (gain, solo) of a model track (pan callback).
pub(crate) fn track_gain_solo_of(st: &AppState, index: usize) -> Option<(f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.gain, track.solo))
}

/// (gain, pan, solo) of a model track (solo callback).
pub(crate) fn track_mix_full_of(st: &AppState, index: usize) -> Option<(f64, f64, bool)> {
    let timeline = st.session.project().active_timeline().ok()?;
    let track = timeline.tracks.get(index)?;
    Some((track.gain, track.pan, track.solo))
}

/// Easing selector state for the inspector's current
/// keyframe property.
pub(crate) fn refresh_easing(window: &MainWindow, st: &AppState) {
    let property = property_from_index(window.get_keyframe_property_index());
    match st.session.selected_keyframe_easing(property) {
        Some((_, easing, handles)) => {
            window.set_has_keyframe_easing(true);
            window.set_easing_index(
                Easing::ALL.iter().position(|e| *e == easing).unwrap_or(0) as i32,
            );
            let handles = handles.unwrap_or(BEZIER_DEFAULT_HANDLES);
            window.set_bezier_x1(handles[0] as f32);
            window.set_bezier_y1(handles[1] as f32);
            window.set_bezier_x2(handles[2] as f32);
            window.set_bezier_y2(handles[3] as f32);
            window.set_bezier_path(bezier_path_commands(handles).into());
        }
        None => {
            window.set_has_keyframe_easing(false);
            window.set_easing_index(0);
        }
    }
}

/// Sampled cubic-bezier easing path (0..100 viewbox).
pub(crate) fn bezier_path_commands(handles: [f64; 4]) -> String {
    let mut path = String::new();
    for i in 0..=48 {
        let x = i as f64 / 48.0;
        let y = cubic_bezier_ease(handles, x).clamp(0.0, 1.0);
        path.push_str(&format!(
            "{}{:.1} {:.1} ",
            if i == 0 { "M " } else { "L " },
            x * 100.0,
            (1.0 - y) * 100.0
        ));
    }
    path
}

/// Keyframe property by inspector picker index (shared by
/// callbacks and the easing refresh).
pub(crate) fn property_from_index(index: i32) -> KeyframeProperty {
    match index {
        1 => KeyframeProperty::Scale,
        2 => KeyframeProperty::OffsetX,
        3 => KeyframeProperty::OffsetY,
        4 => KeyframeProperty::Volume,
        5 => KeyframeProperty::Speed,
        _ => KeyframeProperty::Opacity,
    }
}

/// Scopes note for the current build/state (honest: the
/// default build has no composited frame to measure).
pub(crate) fn scopes_note(st: &AppState) -> &'static str {
    if st.has_scopes {
        ""
    } else if cfg!(feature = "libav") {
        i18n::tr(st.lang, Key::ScopesNoFrame)
    } else {
        i18n::tr(st.lang, Key::ScopesNoteDefaultBuild)
    }
}

/// Cheap frame signature for scopes de-duplication.
pub(crate) fn frame_signature(frame: &RgbaFrame) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    let step = (frame.data.len() / 4096).max(1);
    for byte in frame.data.iter().step_by(step) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash ^ ((frame.width as u64) << 32) ^ frame.height as u64
}

/// Record the latest composited Program frame; in the
/// Color workspace, queue it for scope computation
/// (background worker, latest-wins). Only the libav build
/// produces composited frames.
#[cfg_attr(not(feature = "libav"), allow(dead_code))]
pub(crate) fn note_program_frame(st: &mut AppState, frame: RgbaFrame) {
    let signature = frame_signature(&frame);
    if st.layout.current == strandcut_app::layout::WS_COLOR
        && signature != st.scopes_frame_sig
        && st.scopes_worker.request(frame.clone())
    {
        st.scopes_frame_sig = signature;
    }
    st.last_program_frame = Some(frame);
}

/// Poll the scopes worker; paint finished grids.
pub(crate) fn poll_scopes(window: &MainWindow, st: &mut AppState) {
    // Entering Color with a frame already on screen:
    // request scopes for it once.
    if st.layout.current == strandcut_app::layout::WS_COLOR && !st.has_scopes {
        if let Some(frame) = &st.last_program_frame {
            let signature = frame_signature(frame);
            if signature != st.scopes_frame_sig && st.scopes_worker.request(frame.clone()) {
                st.scopes_frame_sig = signature;
            }
        }
    }
    if let Some(result) = st.scopes_worker.poll() {
        let to_image = |frame: &RgbaFrame| {
            slint::Image::from_rgba8(
                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &frame.data,
                    frame.width,
                    frame.height,
                ),
            )
        };
        window.set_scopes_histogram_image(to_image(&result.histogram));
        window.set_scopes_waveform_image(to_image(&result.waveform));
        window.set_has_scopes(true);
        st.has_scopes = true;
        window.set_scopes_sampled_label(
            i18n::trf(
                st.lang,
                Key::ScopesSampled,
                &[
                    &result.data.sampled.to_string(),
                    &result.data.frame_width.to_string(),
                    &result.data.frame_height.to_string(),
                ],
            )
            .into(),
        );
        window.set_t_scopes_note("".into());
    }
}

pub(crate) fn refresh_playhead(window: &MainWindow, st: &AppState) {
    window.set_playhead_x(geometry::time_to_x(
        st.session.playhead_secs,
        st.px_per_sec,
        st.scroll_offset_secs,
    ));
    window
        .set_timecode(geometry::format_timecode(st.session.playhead_secs, st.session.fps()).into());
    refresh_overlay(window, st);
}

/// Title overlay for the playhead position. Font size is in
/// canvas pixels, scaled to the preview by canvas height
/// (approximation; export burns at full canvas resolution).
pub(crate) fn refresh_overlay(window: &MainWindow, st: &AppState) {
    let (canvas_w, canvas_h, _) = st.session.canvas();
    window.set_canvas_width(canvas_w.max(1) as f32);
    window.set_canvas_height(canvas_h.max(1) as f32);
    match st.session.title_at(st.session.playhead_secs) {
        Some(clip) => {
            let style = clip.title_style();
            let eval = clip.evaluated_at(st.session.playhead_secs);
            window.set_has_overlay(true);
            window.set_overlay_text(clip.text.clone().unwrap_or_default().into());
            window.set_overlay_font_size_px(style.font_size_px as f32);
            window.set_overlay_color(parse_hex_color(&style.color));
            window.set_overlay_opacity(eval.opacity as f32);
            window.set_overlay_offset_x(eval.offset_x as f32);
            window.set_overlay_offset_y(eval.offset_y as f32);
            window.set_overlay_anchor(match style.anchor {
                TitleAnchor::Top => 0,
                TitleAnchor::Center => 1,
                TitleAnchor::Bottom => 2,
            });
            window.set_overlay_align(match style.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            });
            window.set_overlay_has_bg(style.box_background);
            window.set_overlay_bg_color(parse_hex_color_rgba(
                style.background_color.as_deref().unwrap_or("#00000080"),
            ));
        }
        None => window.set_has_overlay(false),
    }
    // Subtitle cue overlay: full style, keyframes, and optional custom background
    // matching the real video canvas rect 1:1 with export.
    match st.session.subtitle_at(st.session.playhead_secs) {
        Some(clip) => {
            let style = clip.title_style();
            let eval = clip.evaluated_at(st.session.playhead_secs);
            window.set_has_subtitle_overlay(true);
            window.set_subtitle_overlay_text(clip.text.clone().unwrap_or_default().into());
            window.set_subtitle_overlay_font_size_px(style.font_size_px as f32);
            window.set_subtitle_overlay_color(parse_hex_color(&style.color));
            window.set_subtitle_overlay_opacity(eval.opacity as f32);
            window.set_subtitle_overlay_offset_x(eval.offset_x as f32);
            window.set_subtitle_overlay_offset_y(eval.offset_y as f32);
            window.set_subtitle_overlay_anchor(match style.anchor {
                TitleAnchor::Top => 0,
                TitleAnchor::Center => 1,
                TitleAnchor::Bottom => 2,
            });
            window.set_subtitle_overlay_align(match style.align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            });
            window.set_subtitle_overlay_has_bg(style.box_background);
            window.set_subtitle_overlay_bg_color(parse_hex_color_rgba(
                style.background_color.as_deref().unwrap_or("#00000080"),
            ));
        }
        None => window.set_has_subtitle_overlay(false),
    }
}

pub(crate) fn rgba_image_from_pixels(width: u32, height: u32, bytes: &[u8]) -> slint::Image {
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    buffer.make_mut_bytes().copy_from_slice(bytes);
    slint::Image::from_rgba8(buffer)
}

pub(crate) fn sync_title_color_pickers(window: &MainWindow, style: &TextStyle) {
    // Text color picker
    let (fr, fg, fb, _) =
        strandcut_app::palette::parse_hex_rgba(&style.color).unwrap_or((255, 255, 255, 255));
    let (fh, fs, fv) = strandcut_app::palette::rgb_to_hsv(fr, fg, fb);
    window.set_title_fg_color(slint::Color::from_rgb_u8(fr, fg, fb));
    window.set_title_fg_hex(strandcut_app::palette::format_hex_rgb(fr, fg, fb).into());
    window.set_title_fg_hue(fh);
    window.set_title_fg_sat(fs);
    window.set_title_fg_val(fv);
    let fg_sv = strandcut_app::palette::build_sv_square_pixels(fh, 48);
    window.set_title_fg_sv_image(rgba_image_from_pixels(48, 48, &fg_sv));

    // Background color picker
    window.set_title_bg_enabled(style.box_background);
    let bg_hex = style.background_color.as_deref().unwrap_or("#00000080");
    let (br, bg, bb, ba) = strandcut_app::palette::parse_hex_rgba(bg_hex).unwrap_or((0, 0, 0, 128));
    let (bh, bs, bv) = strandcut_app::palette::rgb_to_hsv(br, bg, bb);
    window.set_title_bg_color(slint::Color::from_argb_u8(ba, br, bg, bb));
    window.set_title_bg_hex(strandcut_app::palette::format_hex_rgba(br, bg, bb, ba).into());
    window.set_title_bg_hue(bh);
    window.set_title_bg_sat(bs);
    window.set_title_bg_val(bv);
    window.set_title_bg_alpha(f32::from(ba) / 255.0);
    let bg_sv = strandcut_app::palette::build_sv_square_pixels(bh, 48);
    window.set_title_bg_sv_image(rgba_image_from_pixels(48, 48, &bg_sv));
}

pub(crate) fn parse_hex_color_rgba(hex: &str) -> slint::Color {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 8 {
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(0);
        let a = u8::from_str_radix(&hex[6..8], 16).unwrap_or(128);
        slint::Color::from_argb_u8(a, r, g, b)
    } else {
        let c = parse_hex_color(hex);
        slint::Color::from_argb_u8(165, c.red(), c.green(), c.blue())
    }
}

pub(crate) fn parse_hex_color(hex: &str) -> slint::Color {
    let hex = hex.trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).unwrap_or(0xFF_FFFF);
    slint::Color::from_rgb_u8(
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    )
}

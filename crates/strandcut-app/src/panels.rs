//! Split from main.rs (engineering batch A): panels domain.
use super::*;

/// Fill the canvas panel from the session's current canvas.
pub(crate) fn populate_canvas_panel(window: &MainWindow, st: &AppState) {
    let (width, height, fps) = st.session.canvas();
    window.set_canvas_preset_index(
        strandcut_app::settings::canvas_preset_index(width, height) as i32,
    );
    window.set_canvas_width_text(width.to_string().into());
    window.set_canvas_height_text(height.to_string().into());
    window.set_canvas_fps_text(strandcut_app::settings::format_fps(fps).into());
    window.set_canvas_fps_index(
        strandcut_app::settings::FPS_PRESETS
            .iter()
            .position(|&preset| (preset - fps).abs() < 1e-9)
            .unwrap_or(2) as i32,
    );
    window.set_canvas_error("".into());
}

/// Rough size estimate line for the export panel (labeled rough:
/// CRF is a quality target, not a bitrate).
pub(crate) fn refresh_export_estimate(window: &MainWindow, st: &AppState) {
    let prefs = st.session.export_preferences();
    let (canvas_w, canvas_h, canvas_fps) = st.session.canvas();
    let (width, height) = prefs.resolved_dimensions(canvas_w, canvas_h);
    let fps = prefs.resolved_fps(canvas_fps);
    let duration = st.session.duration_secs();
    let bytes = strandcut_app::settings::estimate_export_bytes(
        duration,
        width,
        height,
        fps,
        prefs.crf,
        prefs.audio_bitrate_kbps,
        prefs.codec,
    );
    window.set_export_estimate(
        i18n::trf(
            st.lang,
            Key::ExportEstimate,
            &[
                &width.to_string(),
                &height.to_string(),
                &strandcut_app::settings::format_fps(fps),
                &strandcut_app::settings::format_bytes(bytes),
            ],
        )
        .into(),
    );
}

/// Fill the export panel from the project's persisted preferences.
pub(crate) fn populate_export_panel(window: &MainWindow, st: &AppState) {
    let prefs = st.session.export_preferences();
    let (resolution, fps, encoder, audio, codec, subtitles) =
        strandcut_app::settings::export_combo_indices(&prefs);
    window.set_export_resolution_index(resolution as i32);
    window.set_export_fps_index(fps as i32);
    window.set_export_crf(prefs.crf as f32);
    window.set_export_encoder_index(encoder as i32);
    window.set_export_audio_index(audio as i32);
    window.set_export_codec_index(codec as i32);
    window
        .set_export_container_index(strandcut_app::settings::export_container_index(&prefs) as i32);
    window.set_export_pix_fmt_index(strandcut_app::settings::export_pixel_format_index(&prefs) as i32);
    window.set_is_zh(st.lang == Lang::Zh);
    window.set_export_subtitle_index(subtitles as i32);
    // Hardware encoders are a libav-build feature. In the
    // default build the choice is disabled and explained, never
    // silently ignored; a hardware encoder persisted by a libav
    // build makes the subprocess exporter fail explicitly.
    #[cfg(feature = "libav")]
    {
        window.set_export_encoder_enabled(true);
        window.set_export_note(i18n::tr(st.lang, Key::ExportNoteLibav).into());
    }
    #[cfg(not(feature = "libav"))]
    {
        window.set_export_encoder_enabled(false);
        window.set_export_note(i18n::tr(st.lang, Key::ExportNoteDefault).into());
    }
    refresh_export_estimate(window, st);
}

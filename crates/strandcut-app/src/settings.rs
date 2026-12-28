//! Canvas / export settings panel logic (pure, headless-tested).
//!
//! The Slint panels in `ui/app.slint` are dumb views: preset
//! tables, text parsing/validation, combo-box index mapping and
//! the rough file-size estimate live here so they can be unit
//! tested without a display. Validation rules themselves
//! (even dimensions, ranges) live in strandcut-core next to the
//! model (`validate_canvas`, `ExportPreferences::validate`).

use strandcut_core::{
    validate_canvas, ExportCodec, ExportEncoder, ExportPreferences, ExportResolution,
    SubtitleExportMode, CANVAS_MAX_DIM, CANVAS_MAX_FPS, CANVAS_MIN_DIM, CANVAS_MIN_FPS,
};

/// Canvas presets offered in the panel: (label, width, height).
/// Index 0 in the combo box is "Custom" (not in this table).
pub const CANVAS_PRESETS: [(&str, u32, u32); 5] = [
    ("1920×1080 (1080p)", 1920, 1080),
    ("1280×720 (720p)", 1280, 720),
    ("3840×2160 (4K)", 3840, 2160),
    ("1080×1920 (vertical)", 1080, 1920),
    ("1080×1080 (square)", 1080, 1080),
];

/// Frame-rate presets; the panel also accepts a typed custom fps.
pub const FPS_PRESETS: [f64; 5] = [24.0, 25.0, 30.0, 50.0, 60.0];

/// Combo-box index for a canvas size: 0 = Custom, 1.. = preset.
pub fn canvas_preset_index(width: u32, height: u32) -> usize {
    CANVAS_PRESETS
        .iter()
        .position(|&(_, w, h)| w == width && h == height)
        .map(|i| i + 1)
        .unwrap_or(0)
}

/// Parse and validate the canvas panel's text fields. Errors are
/// human-readable panel messages; nothing is applied on error.
/// Odd dimensions are REJECTED with an explanation (not silently
/// rounded): the user typed them, so they should see the fix.
pub fn parse_canvas_input(
    width_text: &str,
    height_text: &str,
    fps_text: &str,
) -> Result<(u32, u32, f64), String> {
    let parse_dim = |label: &str, text: &str| -> Result<u32, String> {
        text.trim()
            .parse::<u32>()
            .map_err(|_| format!("{label} must be a whole number"))
    };
    let width = parse_dim("Width", width_text)?;
    let height = parse_dim("Height", height_text)?;
    let fps: f64 = fps_text
        .trim()
        .parse()
        .map_err(|_| "Frame rate must be a number".to_string())?;
    validate_canvas(width, height, fps).map_err(|e| {
        // Core messages are precise; restate the bounds for the panel.
        format!(
            "{e} (width/height even, {CANVAS_MIN_DIM}..={CANVAS_MAX_DIM}; \
             fps {CANVAS_MIN_FPS}..={CANVAS_MAX_FPS})"
        )
    })?;
    Ok((width, height, fps))
}

/// Export resolution combo entries, in panel order.
pub const EXPORT_RESOLUTIONS: [ExportResolution; 4] = [
    ExportResolution::Canvas,
    ExportResolution::P720,
    ExportResolution::P1080,
    ExportResolution::P2160,
];

/// Export fps combo entries: `None` = follow canvas.
pub const EXPORT_FPS_CHOICES: [Option<f64>; 6] = [
    None,
    Some(24.0),
    Some(25.0),
    Some(30.0),
    Some(50.0),
    Some(60.0),
];

/// Export encoder combo entries, in panel order.
pub const EXPORT_ENCODERS: [ExportEncoder; 4] = [
    ExportEncoder::Software,
    ExportEncoder::Nvenc,
    ExportEncoder::QuickSync,
    ExportEncoder::Amf,
];

/// Export audio-bitrate combo entries (kbps), in panel order.
pub const EXPORT_AUDIO_KBPS: [u32; 5] = [96, 128, 160, 192, 320];

/// Export codec combo entries, in panel order.
pub const EXPORT_CODECS: [ExportCodec; 3] =
    [ExportCodec::H264, ExportCodec::Hevc, ExportCodec::Av1];

/// Export subtitle-mode combo entries, in panel order
/// (burn-in first: the default that never drops subtitles).
pub const EXPORT_SUBTITLE_MODES: [SubtitleExportMode; 4] = [
    SubtitleExportMode::Burn,
    SubtitleExportMode::Embed,
    SubtitleExportMode::Both,
    SubtitleExportMode::None,
];

fn index_of<T: PartialEq>(table: &[T], value: &T) -> usize {
    table.iter().position(|v| v == value).unwrap_or(0)
}

/// Combo indices reflecting a preferences value (for opening the
/// panel). A persisted fps/bitrate outside the preset tables
/// (e.g. set via CLI) falls back to index 0 in the panel; the
/// stored value itself is untouched until the user changes it.
pub fn export_combo_indices(
    prefs: &ExportPreferences,
) -> (usize, usize, usize, usize, usize, usize) {
    (
        index_of(&EXPORT_RESOLUTIONS, &prefs.resolution),
        index_of(&EXPORT_FPS_CHOICES, &prefs.fps),
        index_of(&EXPORT_ENCODERS, &prefs.encoder),
        index_of(&EXPORT_AUDIO_KBPS, &prefs.audio_bitrate_kbps),
        index_of(&EXPORT_CODECS, &prefs.codec),
        index_of(&EXPORT_SUBTITLE_MODES, &prefs.subtitles),
    )
}

/// Build preferences from panel combo indices + CRF slider.
/// Out-of-range indices clamp to the first entry (Slint should
/// never produce them; this is belt-and-braces, not a path).
#[allow(clippy::too_many_arguments)]
pub fn export_preferences_from_panel(
    resolution_index: usize,
    fps_index: usize,
    crf: u8,
    encoder_index: usize,
    audio_index: usize,
    codec_index: usize,
    subtitle_index: usize,
) -> ExportPreferences {
    let pick = |index: usize, len: usize| index.min(len - 1);
    ExportPreferences {
        resolution: EXPORT_RESOLUTIONS[pick(resolution_index, EXPORT_RESOLUTIONS.len())],
        fps: EXPORT_FPS_CHOICES[pick(fps_index, EXPORT_FPS_CHOICES.len())],
        crf,
        encoder: EXPORT_ENCODERS[pick(encoder_index, EXPORT_ENCODERS.len())],
        audio_bitrate_kbps: EXPORT_AUDIO_KBPS[pick(audio_index, EXPORT_AUDIO_KBPS.len())],
        codec: EXPORT_CODECS[pick(codec_index, EXPORT_CODECS.len())],
        subtitles: EXPORT_SUBTITLE_MODES[pick(subtitle_index, EXPORT_SUBTITLE_MODES.len())],
    }
}

/// ROUGH export file-size estimate in bytes. CRF is a quality
/// target, not a bitrate: actual size depends heavily on content
/// motion/detail, so this is an order-of-magnitude guide only
/// (the panel labels it "rough estimate"). Model: bits per pixel
/// 0.10 at CRF 23, doubling every 6 CRF steps lower.
pub fn estimate_export_bytes(
    duration_secs: f64,
    width: u32,
    height: u32,
    fps: f64,
    crf: u8,
    audio_bitrate_kbps: u32,
    codec: ExportCodec,
) -> u64 {
    if duration_secs <= 0.0 {
        return 0;
    }
    // HEVC/AV1 reach the same quality at a fraction of the
    // H.264 bitrate (core size factors; still a rough guide).
    let bpp = 0.10 * codec.size_factor() * 2f64.powf((23.0 - crf as f64) / 6.0);
    let video_bps = width as f64 * height as f64 * fps * bpp;
    let audio_bps = audio_bitrate_kbps as f64 * 1000.0;
    (duration_secs * (video_bps + audio_bps) / 8.0) as u64
}

/// Autosave quiet-interval choices (seconds), Settings panel
/// order. The persisted preference is the seconds value; a
/// hand-edited value outside the table maps to the nearest
/// choice for display (the stored value is untouched until
/// the user picks).
pub const AUTOSAVE_INTERVAL_CHOICES: [i32; 6] = [1, 2, 5, 10, 30, 60];

/// Journal ring-size choices, Settings panel order.
pub const AUTOSAVE_VERSION_CHOICES: [i32; 5] = [1, 3, 5, 10, 20];

fn nearest_index(table: &[i32], value: i32) -> usize {
    table
        .iter()
        .enumerate()
        .min_by_key(|(_, choice)| (value - *choice).abs())
        .map(|(index, _)| index)
        .unwrap_or(0)
}

pub fn autosave_interval_index(secs: i32) -> usize {
    nearest_index(&AUTOSAVE_INTERVAL_CHOICES, secs)
}

pub fn autosave_versions_index(versions: i32) -> usize {
    nearest_index(&AUTOSAVE_VERSION_CHOICES, versions)
}

/// Frame rate without trailing zeros (30, 29.97).
pub fn format_fps(fps: f64) -> String {
    if (fps - fps.round()).abs() < 1e-9 {
        format!("{}", fps.round() as i64)
    } else {
        format!("{fps:.2}")
    }
}

/// Human-readable byte size for the estimate label.
pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", b / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_presets_cover_required_sizes() {
        let sizes: Vec<(u32, u32)> = CANVAS_PRESETS.iter().map(|&(_, w, h)| (w, h)).collect();
        for required in [
            (1920, 1080),
            (1280, 720),
            (3840, 2160),
            (1080, 1920),
            (1080, 1080),
        ] {
            assert!(sizes.contains(&required), "missing {required:?}");
            assert!(validate_canvas(required.0, required.1, 30.0).is_ok());
        }
        assert_eq!(canvas_preset_index(1920, 1080), 1);
        assert_eq!(canvas_preset_index(1080, 1920), 4);
        assert_eq!(canvas_preset_index(1366, 768), 0); // custom
    }

    #[test]
    fn parse_canvas_input_validates() {
        assert_eq!(
            parse_canvas_input("1920", "1080", "30").unwrap(),
            (1920, 1080, 30.0)
        );
        assert_eq!(
            parse_canvas_input(" 1080 ", "1920", "29.97").unwrap(),
            (1080, 1920, 29.97)
        );
        // Odd dimensions rejected with explanation.
        let err = parse_canvas_input("1919", "1080", "30").unwrap_err();
        assert!(err.contains("odd"), "{err}");
        // Out of range / non-numeric / empty.
        assert!(parse_canvas_input("8", "1080", "30").is_err());
        assert!(parse_canvas_input("1920", "1080", "0").is_err());
        assert!(parse_canvas_input("abc", "1080", "30").is_err());
        assert!(parse_canvas_input("", "1080", "30").is_err());
        assert!(parse_canvas_input("1920", "1080", "fast").is_err());
        assert!(parse_canvas_input("-1920", "1080", "30").is_err());
    }

    #[test]
    fn export_panel_index_round_trip() {
        let prefs = ExportPreferences {
            resolution: ExportResolution::P1080,
            fps: Some(50.0),
            crf: 22,
            encoder: ExportEncoder::QuickSync,
            audio_bitrate_kbps: 192,
            codec: ExportCodec::Av1,
            subtitles: SubtitleExportMode::Both,
        };
        let (r, f, e, a, c, sub) = export_combo_indices(&prefs);
        assert_eq!((r, f, e, a, c, sub), (2, 4, 2, 3, 2, 2));
        assert_eq!(export_preferences_from_panel(r, f, 22, e, a, c, sub), prefs);
        // Defaults map to first entries (audio 160 = index 2).
        assert_eq!(
            export_combo_indices(&ExportPreferences::default()),
            (0, 0, 0, 2, 0, 0)
        );
    }

    #[test]
    fn autosave_choice_indices_round_trip_and_snap_nearest() {
        for (index, secs) in AUTOSAVE_INTERVAL_CHOICES.iter().enumerate() {
            assert_eq!(autosave_interval_index(*secs), index);
        }
        for (index, versions) in AUTOSAVE_VERSION_CHOICES.iter().enumerate() {
            assert_eq!(autosave_versions_index(*versions), index);
        }
        assert_eq!(autosave_interval_index(1), 0, "default ~1s debounce");
        assert_eq!(autosave_versions_index(5), 2, "default ring size");
        assert_eq!(autosave_interval_index(7), 2, "nearest choice (5s)");
        assert_eq!(autosave_interval_index(10_000), 5);
        assert_eq!(autosave_versions_index(0), 0);
    }

    #[test]
    fn estimate_is_monotonic_in_crf_and_resolution() {
        let base = estimate_export_bytes(60.0, 1920, 1080, 30.0, 18, 160, ExportCodec::H264);
        assert!(base > 0);
        // Lower CRF (better quality) -> bigger file.
        assert!(estimate_export_bytes(60.0, 1920, 1080, 30.0, 12, 160, ExportCodec::H264) > base);
        assert!(estimate_export_bytes(60.0, 1920, 1080, 30.0, 32, 160, ExportCodec::H264) < base);
        // Bigger frame / longer duration -> bigger file.
        assert!(estimate_export_bytes(60.0, 3840, 2160, 30.0, 18, 160, ExportCodec::H264) > base);
        assert!(estimate_export_bytes(120.0, 1920, 1080, 30.0, 18, 160, ExportCodec::H264) > base);
        assert_eq!(
            estimate_export_bytes(0.0, 1920, 1080, 30.0, 18, 160, ExportCodec::H264),
            0
        );
        // HEVC/AV1 estimates shrink vs H.264 at the same CRF.
        assert!(estimate_export_bytes(60.0, 1920, 1080, 30.0, 18, 160, ExportCodec::Hevc) < base);
        assert!(
            estimate_export_bytes(60.0, 1920, 1080, 30.0, 18, 160, ExportCodec::Av1)
                < estimate_export_bytes(60.0, 1920, 1080, 30.0, 18, 160, ExportCodec::Hevc)
        );
        assert_eq!(format_bytes(500_000), "500 KB");
        assert_eq!(format_bytes(12_300_000), "12.3 MB");
        assert_eq!(format_bytes(1_500_000_000), "1.50 GB");
    }
}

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
pub const EXPORT_CODECS: [ExportCodec; 6] = [
    ExportCodec::H264,
    ExportCodec::Hevc,
    ExportCodec::Av1,
    ExportCodec::Vp9,
    ExportCodec::ProRes,
    ExportCodec::Mpeg4,
];

/// Export container combo entries, in panel order.
pub const EXPORT_CONTAINERS: [strandcut_core::ExportContainer; 8] =
    strandcut_core::ExportContainer::ALL;

/// Export pixel-format combo entries, in panel order.
pub const EXPORT_PIXEL_FORMATS: [strandcut_core::ExportPixelFormat; 3] =
    strandcut_core::ExportPixelFormat::ALL;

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

pub fn export_container_index(prefs: &ExportPreferences) -> usize {
    index_of(&EXPORT_CONTAINERS, &prefs.container)
}

pub fn export_pixel_format_index(prefs: &ExportPreferences) -> usize {
    index_of(&EXPORT_PIXEL_FORMATS, &prefs.pixel_format)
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
        container: strandcut_core::ExportContainer::Mp4,
        pixel_format: strandcut_core::ExportPixelFormat::Yuv420p,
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

/// Model-card categories (settings plan batch 2): the 8
/// catalog models keep one global index protocol
/// (0..3 whisper tiers, 4 Kokoro, 5..7 enhance) and group
/// into Transcriber / Voice / Enhance. Denoise (index 5)
/// belongs to Enhance, not Voice: it is a speech-enhancement
/// model, and Voice holds only the TTS model.
pub const MODEL_CATEGORY_TRANSCRIBER: usize = 0;
pub const MODEL_CATEGORY_VOICE: usize = 1;
pub const MODEL_CATEGORY_ENHANCE: usize = 2;

/// Settings-page category index (3/4/5) for a model-card
/// category, matching the left rail order.
pub fn model_settings_category(category: usize) -> i32 {
    3 + category.min(MODEL_CATEGORY_ENHANCE) as i32
}

/// Settings-page category for an AI tool's model
/// (single-entry #9 jump target): TTS (0) -> Voice,
/// denoise/matte/upscale (1..3) -> Enhance. Stabilize (4)
/// has no downloadable model, so it has no jump target.
pub fn ai_tool_settings_category(tool: i32) -> Option<i32> {
    match tool {
        0 => Some(model_settings_category(MODEL_CATEGORY_VOICE)),
        1..=3 | 5 => Some(model_settings_category(MODEL_CATEGORY_ENHANCE)),
        _ => None,
    }
}

/// Card category for a global model index, or `None` when
/// the index is outside the 10-model catalog.
pub fn model_card_category(global_index: usize) -> Option<usize> {
    let speech = strandcut_ai::SPEECH_MODELS.len();
    let total = speech + strandcut_ai::AI_MODELS.len();
    if global_index >= total {
        None
    } else if global_index < speech {
        Some(MODEL_CATEGORY_TRANSCRIBER)
    } else if global_index == speech {
        // AI_MODELS[0] is Kokoro TTS (catalog order).
        Some(MODEL_CATEGORY_VOICE)
    } else {
        Some(MODEL_CATEGORY_ENHANCE)
    }
}

/// Resolve a persisted `caption_model=` id to a whisper
/// tier index. Unknown/empty ids fall back to the catalog
/// default tier — the stored value itself is left alone
/// until the user picks again.
pub fn caption_model_index(id: &str) -> usize {
    strandcut_ai::SPEECH_MODELS
        .iter()
        .position(|model| model.id == id)
        .unwrap_or_else(|| {
            strandcut_ai::SPEECH_MODELS
                .iter()
                .position(|model| model.id == strandcut_ai::DEFAULT_MODEL_ID)
                .unwrap_or(0)
        })
}

/// Catalog id for a whisper tier index (clamped), the value
/// persisted as `caption_model=`.
pub fn caption_model_id(index: usize) -> &'static str {
    let index = index.min(strandcut_ai::SPEECH_MODELS.len() - 1);
    strandcut_ai::SPEECH_MODELS[index].id
}

/// Relative speed tier for a whisper card's segment bar:
/// 4 = fastest (tiny) .. 1 = slowest (large-v3-turbo),
/// 0 = no bar (non-transcriber models). Relative only —
/// small/large speeds are not measured (docs/ai.md).
pub fn model_speed_tier(global_index: usize) -> i32 {
    let speech = strandcut_ai::SPEECH_MODELS.len();
    if global_index < speech {
        (speech - global_index) as i32
    } else {
        0
    }
}

/// Footer summary over `(ready, size_bytes)` per catalog
/// model: installed count + disk bytes of ready models
/// only (missing/corrupt files do not count as installed).
pub fn installed_model_summary(models: &[(bool, u64)]) -> (usize, u64) {
    models
        .iter()
        .filter(|(ready, _)| *ready)
        .fold((0, 0), |(count, bytes), (_, size)| {
            (count + 1, bytes + size)
        })
}

/// Disk label for the footer summary, whole MB like the
/// catalog size labels (0 installed reads "0 MB").
pub fn format_model_disk(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_000_000.0)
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

/// Automation (MCP HTTP) port bounds: unprivileged ports
/// only, so enabling never needs admin rights.
pub const MCP_PORT_MIN: u16 = 1024;
pub const MCP_PORT_MAX: u16 = 65535;

/// Parse the automation port field. `None` = invalid
/// input; the caller changes nothing and says so.
pub fn parse_mcp_port(text: &str) -> Option<u16> {
    let port: u16 = text.trim().parse().ok()?;
    (MCP_PORT_MIN..=MCP_PORT_MAX)
        .contains(&port)
        .then_some(port)
}

/// The automation endpoint shown in Settings (loopback
/// only; the address itself is not configurable).
pub fn mcp_endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

/// Parse a release version (`0.1.2`, tag form `v0.1.2`)
/// into numeric segments. Strandcut versioning is
/// 0.1.x with patch rolling into minor at 100
/// (docs/release.md), so comparison is purely numeric
/// per segment — `0.1.99 < 0.2.0`, `0.1.10 > 0.1.9`.
/// One or two segments pad with zeros; anything else
/// (prerelease suffixes, empty segments, non-digits) is
/// `None` so the caller can say the tag was not
/// recognized instead of guessing.
pub fn parse_version(text: &str) -> Option<[u64; 3]> {
    let text = text.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut segments = [0u64; 3];
    let mut count = 0;
    for part in text.split('.') {
        if count >= 3 || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        segments[count] = part.parse().ok()?;
        count += 1;
    }
    (count > 0).then_some(segments)
}

/// What a manual update check concluded, comparing the
/// running version against the latest release tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateVerdict {
    /// Latest release is newer: offer the download page.
    Available,
    /// Running the latest published release.
    UpToDate,
    /// Running version is ahead of the latest release
    /// (development build): say so, do not offer a
    /// "downgrade" as an update.
    CurrentNewer,
    /// Either side did not parse as a numeric version.
    Unrecognized,
}

pub fn update_verdict(current: &str, latest_tag: &str) -> UpdateVerdict {
    match (parse_version(current), parse_version(latest_tag)) {
        (Some(current), Some(latest)) => match latest.cmp(&current) {
            std::cmp::Ordering::Greater => UpdateVerdict::Available,
            std::cmp::Ordering::Equal => UpdateVerdict::UpToDate,
            std::cmp::Ordering::Less => UpdateVerdict::CurrentNewer,
        },
        _ => UpdateVerdict::Unrecognized,
    }
}

/// Format unix seconds as `YYYY-MM-DD HH:MM UTC` for
/// the "last checked" line. UTC is labeled as such —
/// no timezone database is pulled in for one timestamp,
/// and a mislabeled local time would be a false claim.
/// Civil-from-days conversion (Howard Hinnant's
/// algorithm), exact for all dates.
pub fn format_unix_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60
    )
}

/// Extract the version token from the first line of
/// `ffmpeg -version` output (`ffmpeg version 7.1.1-...`
/// -> `7.1.1-...`). `None` when the line does not have
/// that shape; the caller then reports the engine as
/// not found / unrecognized rather than inventing one.
pub fn parse_ffmpeg_version(first_line: &str) -> Option<String> {
    let rest = first_line.trim().strip_prefix("ffmpeg version ")?;
    let token = rest.split_whitespace().next()?;
    (!token.is_empty()).then(|| token.to_string())
}

/// Real system facts for Settings > About (batch 4).
/// Gathered in `main.rs` (compile-time cfg, subprocess
/// probe); assembly into display rows / copyable text is
/// pure here. Missing facts stay `None` and render as
/// an explicit "not found" / omitted row — never filled
/// with a plausible-looking value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemInfo {
    pub version: String,
    /// `release` or `debug` (compile-time profile).
    pub build_profile: String,
    /// Target triple, e.g. `x86_64-pc-windows-msvc`.
    pub target: String,
    /// FFmpeg version token from `ffmpeg -version`, or
    /// `None` when the engine was not found.
    pub ffmpeg_version: Option<String>,
    /// Linked-libav preview/export build flavour.
    pub libav: bool,
    pub os: String,
    pub arch: String,
    /// `available_parallelism`, `None` when the OS does
    /// not report it.
    pub threads: Option<usize>,
    pub project_format_version: u32,
    /// rustc version line captured by build.rs, `None`
    /// when the probe failed (row omitted).
    pub rustc: Option<String>,
}

/// Row labels + localized value words for
/// [`system_info_entries`]. The GUI passes the current
/// language; the copy-to-clipboard text passes English
/// so a pasted bug report is stable across UI languages
/// (same convention as `diag::diagnostics_report`).
#[derive(Debug, Clone, Copy)]
pub struct SystemInfoLabels<'a> {
    pub application: &'a str,
    pub build: &'a str,
    pub renderer: &'a str,
    pub ffmpeg: &'a str,
    pub libav: &'a str,
    pub operating_system: &'a str,
    pub processor: &'a str,
    pub project_format: &'a str,
    pub toolchain: &'a str,
    pub not_found: &'a str,
    pub on: &'a str,
    pub off: &'a str,
    /// Unit word after the thread count ("threads"/"线程").
    pub threads: &'a str,
    pub unknown: &'a str,
}

/// English labels for the copyable system-info text.
pub const SYSTEM_INFO_LABELS_EN: SystemInfoLabels<'static> = SystemInfoLabels {
    application: "Application",
    build: "Build",
    renderer: "Renderer",
    ffmpeg: "FFmpeg",
    libav: "Linked libav",
    operating_system: "Operating system",
    processor: "Processor",
    project_format: "Project format version",
    toolchain: "Toolchain",
    not_found: "not found",
    on: "on",
    off: "off",
    threads: "threads",
    unknown: "unknown",
};

/// Display rows (label, value) for the About page and,
/// with English labels, the copyable text — one assembly
/// path so the two cannot drift. Renderer is stated as
/// the Slint toolkit only; no GPU/backend model is
/// claimed (the plan's honesty rule).
pub fn system_info_entries(info: &SystemInfo, labels: &SystemInfoLabels) -> Vec<(String, String)> {
    let mut entries = vec![
        (
            labels.application.to_string(),
            format!("Strandcut {}", info.version),
        ),
        (
            labels.build.to_string(),
            format!("{} ({})", info.build_profile, info.target),
        ),
        (labels.renderer.to_string(), "Slint".to_string()),
        (
            labels.ffmpeg.to_string(),
            info.ffmpeg_version
                .clone()
                .unwrap_or_else(|| labels.not_found.to_string()),
        ),
        (
            labels.libav.to_string(),
            if info.libav { labels.on } else { labels.off }.to_string(),
        ),
        (
            labels.operating_system.to_string(),
            format!("{} {}", info.os, info.arch),
        ),
        (
            labels.processor.to_string(),
            match info.threads {
                Some(threads) => format!("{} · {threads} {}", info.arch, labels.threads),
                None => format!("{} · {}", info.arch, labels.unknown),
            },
        ),
        (
            labels.project_format.to_string(),
            info.project_format_version.to_string(),
        ),
    ];
    if let Some(rustc) = &info.rustc {
        entries.push((labels.toolchain.to_string(), rustc.clone()));
    }
    entries
}

/// Copyable system-info text (English `label: value`
/// lines, no paths or usernames — docs/privacy.md
/// diagnostics constraint).
pub fn system_info_text(info: &SystemInfo) -> String {
    let mut out = String::from("Strandcut system information\n");
    for (label, value) in system_info_entries(info, &SYSTEM_INFO_LABELS_EN) {
        out.push_str(&format!("{label}: {value}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_tool_settings_category_jump_targets() {
        // Single-entry #9: panel jump lands on the model
        // category that owns the tool's model.
        assert_eq!(ai_tool_settings_category(0), Some(4)); // voice
        assert_eq!(ai_tool_settings_category(1), Some(5)); // enhance
        assert_eq!(ai_tool_settings_category(2), Some(5));
        assert_eq!(ai_tool_settings_category(3), Some(5));
        assert_eq!(ai_tool_settings_category(4), None); // stabilize
        assert_eq!(ai_tool_settings_category(5), Some(5)); // separate -> enhance
        assert_eq!(ai_tool_settings_category(99), None);
        assert_eq!(
            model_settings_category(MODEL_CATEGORY_TRANSCRIBER),
            3,
            "captions jump to transcriber"
        );
    }

    #[test]
    fn mcp_port_parsing_and_endpoint() {
        assert_eq!(parse_mcp_port("7420"), Some(7420));
        assert_eq!(parse_mcp_port(" 1024 "), Some(1024));
        assert_eq!(parse_mcp_port("65535"), Some(65535));
        assert_eq!(parse_mcp_port("1023"), None);
        assert_eq!(parse_mcp_port("65536"), None);
        assert_eq!(parse_mcp_port("0"), None);
        assert_eq!(parse_mcp_port(""), None);
        assert_eq!(parse_mcp_port("abc"), None);
        assert_eq!(parse_mcp_port("74.20"), None);
        assert_eq!(mcp_endpoint(7420), "http://127.0.0.1:7420/mcp");
    }

    #[test]
    fn version_parsing_and_update_verdict() {
        assert_eq!(parse_version("0.1.1"), Some([0, 1, 1]));
        assert_eq!(parse_version("v0.1.2"), Some([0, 1, 2]));
        assert_eq!(parse_version(" 0.2 "), Some([0, 2, 0]));
        assert_eq!(parse_version("1"), Some([1, 0, 0]));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("v"), None);
        assert_eq!(parse_version("0.1.x"), None);
        assert_eq!(parse_version("0.1.2-beta"), None);
        assert_eq!(parse_version("0..1"), None);
        assert_eq!(parse_version("0.1.2.3"), None);
        assert_eq!(parse_version("-0.1.2"), None);
        // Numeric per segment: patch rollover at 100 and
        // two-digit patches compare as numbers, not text.
        assert_eq!(update_verdict("0.1.1", "v0.1.2"), UpdateVerdict::Available);
        assert_eq!(update_verdict("0.1.99", "v0.2.0"), UpdateVerdict::Available);
        assert_eq!(update_verdict("0.1.9", "v0.1.10"), UpdateVerdict::Available);
        assert_eq!(update_verdict("0.1.1", "v0.1.1"), UpdateVerdict::UpToDate);
        assert_eq!(update_verdict("0.1.1", "0.1.1"), UpdateVerdict::UpToDate);
        assert_eq!(
            update_verdict("0.2.0", "v0.1.99"),
            UpdateVerdict::CurrentNewer
        );
        assert_eq!(
            update_verdict("0.1.1", "nightly"),
            UpdateVerdict::Unrecognized
        );
        assert_eq!(update_verdict("dev", "v0.1.2"), UpdateVerdict::Unrecognized);
    }

    #[test]
    fn unix_utc_formatting() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_unix_utc(86_399), "1970-01-01 23:59 UTC");
        // 2026-12-29 14:06:32 UTC.
        assert_eq!(format_unix_utc(1_798_553_192), "2026-12-29 14:06 UTC");
        // Leap day.
        assert_eq!(format_unix_utc(1_709_164_800), "2024-02-29 00:00 UTC");
        assert_eq!(format_unix_utc(1_709_251_200), "2024-03-01 00:00 UTC");
    }

    #[test]
    fn ffmpeg_version_line_parsing() {
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version 7.1.1 Copyright (c) 2000-2025"),
            Some("7.1.1".to_string())
        );
        assert_eq!(
            parse_ffmpeg_version("ffmpeg version n7.1-2-gabc123"),
            Some("n7.1-2-gabc123".to_string())
        );
        assert_eq!(parse_ffmpeg_version("ffmpeg version"), None);
        assert_eq!(parse_ffmpeg_version("ffprobe version 7.1"), None);
        assert_eq!(parse_ffmpeg_version(""), None);
    }

    #[test]
    fn system_info_entries_and_copy_text() {
        let info = SystemInfo {
            version: "0.1.1".to_string(),
            build_profile: "release".to_string(),
            target: "x86_64-pc-windows-msvc".to_string(),
            ffmpeg_version: Some("7.1.1".to_string()),
            libav: true,
            os: "windows".to_string(),
            arch: "x86_64".to_string(),
            threads: Some(8),
            project_format_version: 1,
            rustc: Some("rustc 1.93.0".to_string()),
        };
        let entries = system_info_entries(&info, &SYSTEM_INFO_LABELS_EN);
        assert_eq!(entries.len(), 9);
        assert_eq!(entries[0], ("Application".into(), "Strandcut 0.1.1".into()));
        assert_eq!(
            entries[1],
            ("Build".into(), "release (x86_64-pc-windows-msvc)".into())
        );
        assert_eq!(entries[3], ("FFmpeg".into(), "7.1.1".into()));
        assert_eq!(entries[4], ("Linked libav".into(), "on".into()));
        assert_eq!(entries[6].1, "x86_64 · 8 threads");
        let text = system_info_text(&info);
        assert!(text.starts_with("Strandcut system information\n"));
        assert!(text.contains("Toolchain: rustc 1.93.0\n"));

        // Missing facts are explicit / omitted, never invented.
        let sparse = SystemInfo {
            ffmpeg_version: None,
            libav: false,
            threads: None,
            rustc: None,
            ..info
        };
        let entries = system_info_entries(&sparse, &SYSTEM_INFO_LABELS_EN);
        assert_eq!(entries.len(), 8, "no toolchain row without a probe");
        assert_eq!(entries[3].1, "not found");
        assert_eq!(entries[4].1, "off");
        assert_eq!(entries[6].1, "x86_64 · unknown");
        assert!(!system_info_text(&sparse).contains("Toolchain"));
    }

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
            container: strandcut_core::ExportContainer::Mp4,
            pixel_format: strandcut_core::ExportPixelFormat::Yuv420p,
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

    #[test]
    fn model_cards_group_all_ten_catalog_models() {
        // Global index protocol: 0..3 whisper, 4 Kokoro,
        // 5 denoise, 6 matte, 7 upscale, 8 Spleeter,
        // 9 UVR. Denoise/separation are Enhance.
        let expected = [
            MODEL_CATEGORY_TRANSCRIBER,
            MODEL_CATEGORY_TRANSCRIBER,
            MODEL_CATEGORY_TRANSCRIBER,
            MODEL_CATEGORY_TRANSCRIBER,
            MODEL_CATEGORY_VOICE,
            MODEL_CATEGORY_ENHANCE,
            MODEL_CATEGORY_ENHANCE,
            MODEL_CATEGORY_ENHANCE,
            MODEL_CATEGORY_ENHANCE,
            MODEL_CATEGORY_ENHANCE,
        ];
        for (index, category) in expected.iter().enumerate() {
            assert_eq!(model_card_category(index), Some(*category), "index {index}");
        }
        assert_eq!(model_card_category(10), None);
        assert_eq!(model_card_category(usize::MAX), None);
        // The grouping rests on catalog order; pin it by id
        // so a reorder fails here instead of misgrouping.
        assert_eq!(strandcut_ai::AI_MODELS[0].id, strandcut_ai::TTS_MODEL_ID);
        assert_eq!(
            strandcut_ai::AI_MODELS[1].id,
            strandcut_ai::DENOISE_MODEL_ID
        );
        assert_eq!(strandcut_ai::AI_MODELS[2].id, strandcut_ai::MATTE_MODEL_ID);
        assert_eq!(
            strandcut_ai::AI_MODELS[3].id,
            strandcut_ai::UPSCALE_MODEL_ID
        );
        assert_eq!(strandcut_ai::AI_MODELS[4].id, "spleeter-2stems-fp16");
        assert_eq!(strandcut_ai::AI_MODELS[5].id, "uvr-mdx-net-voc-ft");
        assert_eq!(model_settings_category(MODEL_CATEGORY_TRANSCRIBER), 3);
        assert_eq!(model_settings_category(MODEL_CATEGORY_VOICE), 4);
        assert_eq!(model_settings_category(MODEL_CATEGORY_ENHANCE), 5);
        assert_eq!(model_settings_category(99), 5);
    }

    #[test]
    fn caption_model_id_index_round_trip_and_fallback() {
        for (index, model) in strandcut_ai::SPEECH_MODELS.iter().enumerate() {
            assert_eq!(caption_model_index(model.id), index);
            assert_eq!(caption_model_id(index), model.id);
        }
        let default = caption_model_index(strandcut_ai::DEFAULT_MODEL_ID);
        assert_eq!(caption_model_id(default), "base");
        assert_eq!(caption_model_index(""), default);
        assert_eq!(caption_model_index("nope"), default);
        assert_eq!(caption_model_index("SMALL"), default, "ids are exact");
        assert_eq!(caption_model_id(usize::MAX), "large-v3-turbo");
    }

    #[test]
    fn model_speed_tiers_and_installed_summary() {
        assert_eq!(model_speed_tier(0), 4, "tiny fastest");
        assert_eq!(model_speed_tier(1), 3);
        assert_eq!(model_speed_tier(2), 2);
        assert_eq!(model_speed_tier(3), 1, "large slowest");
        assert_eq!(model_speed_tier(4), 0, "no bar outside transcriber");
        assert_eq!(model_speed_tier(7), 0);
        assert_eq!(installed_model_summary(&[]), (0, 0));
        assert_eq!(
            installed_model_summary(&[(true, 32_000_000), (false, 60_000_000), (true, 7_000_000)]),
            (2, 39_000_000)
        );
        assert_eq!(format_model_disk(0), "0 MB");
        assert_eq!(format_model_disk(39_000_000), "39 MB");
        // Whole catalog installed: the footer total.
        let all: Vec<(bool, u64)> = strandcut_ai::SPEECH_MODELS
            .iter()
            .map(|m| (true, m.size_bytes))
            .chain(
                strandcut_ai::AI_MODELS
                    .iter()
                    .map(|m| (true, m.total_size())),
            )
            .collect();
        let (count, bytes) = installed_model_summary(&all);
        assert_eq!(count, 10);
        assert_eq!(format_model_disk(bytes), "1161 MB");
    }
}

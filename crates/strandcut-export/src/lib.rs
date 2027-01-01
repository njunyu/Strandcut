//! Timeline export.
//!
//! P0 TRANSITIONAL IMPLEMENTATION: export flattens the first visible
//! track's media clips (in timeline order, honoring trim/source-in)
//! into a single `ffmpeg` subprocess invocation using the concat
//! filter, H.264 + AAC in MP4. This proves the import -> edit ->
//! export loop end to end on any machine with FFmpeg installed.
//!
//! Titles are burned in with drawtext chained after the concat
//! (text via temp `textfile=`, system CJK font discovery). Per spec
//! section 5, the production exporter renders frame by frame
//! in-process over linked libav* (flatten -> plan -> composite ->
//! encode), which is what makes effects, transitions, multi-track
//! compositing and preview/export frame identity possible.
//! Hardware encoding (NVENC / Quick Sync / AMF with software fallback,
//! spec 6.4) is already modeled in [`VideoEncoder`] so the command
//! builder and its tests cover the encoder names now; probing which
//! encoders the local FFmpeg actually has is a P0 follow-up.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

use std::path::{Path, PathBuf};
use std::process::Command;

use strandcut_core::{
    ClipKind, ExportCodec, ExportContainer, ExportEncoder, ExportPixelFormat, ExportPreferences,
    Project, SubtitleCue, SubtitleExportMode, TextAlign, TextStyle, TimelineId, TitleAnchor,
};

#[cfg(feature = "libav")]
pub mod libav_export;
#[cfg(feature = "libav")]
pub use libav_export::run_export_libav;

/// H.264 encoder choice (defined in core so it can persist in
/// the project file's export preferences). Hardware variants are
/// honored only by the libav exporter; the subprocess exporter
/// rejects them explicitly (see [`run_export`]).
pub type VideoEncoder = ExportEncoder;

/// Runtime export settings, resolved from the project's
/// [`ExportPreferences`] plus the timeline canvas (see
/// [`ExportSettings::from_preferences`]).
#[derive(Debug, Clone)]
pub struct ExportSettings {
    pub encoder: VideoEncoder,
    /// Include the clips' audio (AAC). Set false for silent sources;
    /// P0 does not yet probe per-clip audio presence.
    pub include_audio: bool,
    /// Font file for burning titles. `None` = discover a system font
    /// (see [`discover_font`]); if titles exist and no font is found
    /// the export FAILS with [`ExportError::FontNotFound`] instead of
    /// silently dropping the titles.
    pub font_path: Option<PathBuf>,
    /// CRF in x264 scale (lower = better quality, larger
    /// file), mapped per codec at encode time
    /// (`ExportPreferences::mapped_crf` semantics: x265 same
    /// scale, SVT-AV1 +12).
    pub crf: u8,
    /// Resolved output size; `None` = canvas size (libav) / source
    /// size (subprocess concat, which has no canvas concept).
    pub output_width: Option<u32>,
    pub output_height: Option<u32>,
    /// Resolved output frame rate; `None` = canvas fps (libav) /
    /// source fps (subprocess).
    pub fps: Option<f64>,
    /// AAC bitrate in kbps, both exporters.
    pub audio_bitrate_kbps: u32,
    /// Video codec (H.264 / HEVC / AV1 / VP9 / ProRes / MPEG-4).
    /// Software encoder probed by name; missing = explicit
    /// error, never a silent codec substitution.
    pub codec: ExportCodec,
    /// Output container format (MP4 / MOV / MKV / WebM / AVI / GIF / MP3 / WAV).
    pub container: ExportContainer,
    /// Output pixel format / bit-depth.
    pub pixel_format: ExportPixelFormat,
    /// Subtitle-track handling: burn-in / embed (when container supports) /
    /// both / none.
    pub subtitle_mode: SubtitleExportMode,
}

impl Default for ExportSettings {
    fn default() -> Self {
        ExportSettings {
            encoder: VideoEncoder::Software,
            include_audio: true,
            font_path: None,
            crf: 18,
            output_width: None,
            output_height: None,
            fps: None,
            audio_bitrate_kbps: 160,
            codec: ExportCodec::H264,
            container: ExportContainer::Mp4,
            pixel_format: ExportPixelFormat::Yuv420p,
            subtitle_mode: SubtitleExportMode::Burn,
        }
    }
}

impl ExportSettings {
    /// Resolve persisted preferences against a timeline canvas.
    /// Output size/fps are only pinned when the preferences ask
    /// for something other than the canvas, so the subprocess
    /// exporter's historical "source size/fps" behavior is kept
    /// for default settings.
    pub fn from_preferences(prefs: &ExportPreferences, canvas: (u32, u32, f64)) -> Self {
        let (width, height) = prefs.resolved_dimensions(canvas.0, canvas.1);
        let scaled = (width, height) != (canvas.0, canvas.1);
        ExportSettings {
            encoder: prefs.encoder,
            crf: prefs.crf,
            output_width: scaled.then_some(width),
            output_height: scaled.then_some(height),
            fps: prefs.fps,
            audio_bitrate_kbps: prefs.audio_bitrate_kbps,
            codec: prefs.codec,
            container: prefs.container,
            pixel_format: prefs.pixel_format,
            subtitle_mode: prefs.subtitles,
            ..Default::default()
        }
    }
}

/// One flattened segment ready for the concat filter.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportSegment {
    pub source_path: String,
    pub source_in_secs: f64,
    pub duration_secs: f64,
    /// Where the clip sits on the timeline. Concat lays segments out
    /// back-to-back, so timeline gaps are compressed away; title
    /// timing is mapped through this (see [`flatten_titles`]).
    pub timeline_start_secs: f64,
    /// Constant clip speed (1.0 = realtime). `duration_secs`
    /// is TIMELINE duration; the source span read is
    /// `duration_secs * speed`. Speed CURVES cannot be mapped
    /// to setpts/atempo and are rejected in `run_export`.
    pub speed: f64,
}

/// One title to burn in, timed in EXPORT time (after gap
/// compression). `text_file` is filled by `run_export`, which writes
/// the raw title text to a temp file: drawtext `textfile=` sidesteps
/// the whole filter-escaping minefield (colons, quotes, `%`,
/// brackets, newlines, CJK all pass through verbatim — verified
/// against ffmpeg; inline `text=` breaks on a bare `%`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExportTitle {
    pub text: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub style: TextStyle,
    pub text_file: Option<PathBuf>,
    /// Static horizontal offset as fraction of canvas width (-0.5..0.5).
    /// Zero for `libav_export` pre-renders (compositor applies per-frame).
    pub offset_x: f64,
    /// Static vertical offset as fraction of canvas height (-0.5..0.5).
    /// Zero for `libav_export` pre-renders (compositor applies per-frame).
    pub offset_y: f64,
}

#[derive(Debug)]
pub enum ExportError {
    /// Timeline has no exportable media clips on a visible track.
    EmptyTimeline,
    /// A clip references media that is not in the project library.
    MissingMedia(u64),
    /// Titles exist but no usable font file was found; carries the
    /// paths that were tried. Export refuses to drop titles silently.
    FontNotFound(String),
    Spawn(std::io::Error),
    /// ffmpeg exited non-zero; carries its stderr tail.
    Failed(String),
    /// User cancelled the libav export; partial file removed.
    Cancelled,
    /// Selected encoder missing/unopenable in this FFmpeg build;
    /// message names the fallback. Never silently substituted.
    EncoderUnavailable(String),
    /// libav render/encode/mux failure.
    Render(String),
    /// The project uses P1 features (keyframes / transitions /
    /// effects / clip volume) the subprocess concat exporter
    /// cannot represent. Refused explicitly — never silently
    /// dropped — with a pointer to the libav build.
    UnsupportedP1(String),
}

impl std::fmt::Display for ExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExportError::EmptyTimeline => {
                write!(f, "nothing to export: no media clips on a visible track")
            }
            ExportError::MissingMedia(id) => {
                write!(f, "clip references missing media item {id}")
            }
            ExportError::FontNotFound(msg) => {
                write!(f, "cannot burn titles, no font file found: {msg}")
            }
            ExportError::Spawn(e) => {
                write!(f, "could not run ffmpeg (is FFmpeg installed?): {e}")
            }
            ExportError::Failed(msg) => write!(f, "ffmpeg export failed: {msg}"),
            ExportError::Cancelled => write!(f, "export cancelled"),
            ExportError::EncoderUnavailable(msg) => write!(f, "{msg}"),
            ExportError::Render(msg) => write!(f, "export render failed: {msg}"),
            ExportError::UnsupportedP1(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ExportError {}

pub type Result<T> = std::result::Result<T, ExportError>;

/// Flatten a timeline into export segments: media clips (video/audio/
/// image) on the first visible track that has any, sorted by start.
/// Multi-track compositing arrives with the real render layer; P0
/// export is deliberately single-track concat.
pub fn flatten_timeline(project: &Project, timeline_id: TimelineId) -> Result<Vec<ExportSegment>> {
    let timeline = project
        .timeline(timeline_id)
        .map_err(|_| ExportError::EmptyTimeline)?;
    for track in timeline.tracks.iter().filter(|t| t.visible) {
        let mut segments = Vec::new();
        for clip in track.clips_sorted() {
            if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                continue;
            }
            let Some(media_id) = clip.media_id else {
                continue;
            };
            let media = project
                .media_item(media_id)
                .map_err(|_| ExportError::MissingMedia(media_id))?;
            segments.push(ExportSegment {
                source_path: media.path.clone(),
                source_in_secs: clip.source_in_secs,
                duration_secs: clip.duration_secs,
                timeline_start_secs: clip.start_secs,
                speed: clip.p1.speed,
            });
        }
        if !segments.is_empty() {
            return Ok(segments);
        }
    }
    Err(ExportError::EmptyTimeline)
}

/// Collect title clips from ALL visible tracks and map their
/// timeline intervals into export time. Concat compresses gaps, so a
/// title interval is intersected with each exported segment's
/// timeline interval and re-based onto that segment's export offset;
/// a title spanning a gap becomes one burn-in window per segment it
/// overlaps, and a title over a pure gap (no media under it) does
/// not appear in the export at all.
pub fn flatten_titles(
    project: &Project,
    timeline_id: TimelineId,
    segments: &[ExportSegment],
) -> Vec<ExportTitle> {
    flatten_burn_text(project, timeline_id, segments, false)
}

/// Like [`flatten_titles`], optionally including subtitle
/// cues (burn-in mode). Subtitle style defaults to the
/// readable bottom-centred subtitle style.
pub fn flatten_burn_text(
    project: &Project,
    timeline_id: TimelineId,
    segments: &[ExportSegment],
    include_subtitles: bool,
) -> Vec<ExportTitle> {
    let Ok(timeline) = project.timeline(timeline_id) else {
        return Vec::new();
    };
    // Export offset of each segment (back-to-back layout).
    let mut offsets = Vec::with_capacity(segments.len());
    let mut acc = 0.0;
    for segment in segments {
        offsets.push(acc);
        acc += segment.duration_secs;
    }
    let mut titles = Vec::new();
    for track in timeline.tracks.iter().filter(|t| t.visible) {
        for clip in track.clips_sorted() {
            if clip.kind != ClipKind::Text
                && !(include_subtitles && clip.kind == ClipKind::Subtitle)
            {
                continue;
            }
            let Some(text) = clip.text.clone().filter(|t| !t.trim().is_empty()) else {
                continue;
            };
            for (segment, offset) in segments.iter().zip(&offsets) {
                let seg_start = segment.timeline_start_secs;
                let seg_end = seg_start + segment.duration_secs;
                let start = clip.start_secs.max(seg_start);
                let end = clip.end_secs().min(seg_end);
                if end > start {
                    let evaluated = clip.evaluated_at(start);
                    titles.push(ExportTitle {
                        text: text.clone(),
                        start_secs: offset + (start - seg_start),
                        end_secs: offset + (end - seg_start),
                        style: if clip.kind == ClipKind::Subtitle && clip.text_style.is_none() {
                            TextStyle::subtitle_default()
                        } else {
                            clip.title_style()
                        },
                        text_file: None,
                        offset_x: evaluated.offset_x,
                        offset_y: evaluated.offset_y,
                    });
                }
            }
        }
    }
    titles.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    titles
}

/// Subtitle cues in EXPORT time (gap-compressed like titles),
/// for embedding as a mov_text stream. A cue spanning a gap
/// becomes one cue per segment it overlaps; a cue over a pure
/// gap does not appear (same rule as burn-in).
pub fn flatten_subtitle_cues(
    project: &Project,
    timeline_id: TimelineId,
    segments: &[ExportSegment],
) -> Vec<SubtitleCue> {
    let Ok(timeline) = project.timeline(timeline_id) else {
        return Vec::new();
    };
    let mut offsets = Vec::with_capacity(segments.len());
    let mut acc = 0.0;
    for segment in segments {
        offsets.push(acc);
        acc += segment.duration_secs;
    }
    let mut cues = Vec::new();
    for track in timeline.tracks.iter().filter(|t| t.visible) {
        for clip in track.clips_sorted() {
            if clip.kind != ClipKind::Subtitle {
                continue;
            }
            let Some(text) = clip.text.clone().filter(|t| !t.trim().is_empty()) else {
                continue;
            };
            for (segment, offset) in segments.iter().zip(&offsets) {
                let seg_start = segment.timeline_start_secs;
                let seg_end = seg_start + segment.duration_secs;
                let start = clip.start_secs.max(seg_start);
                let end = clip.end_secs().min(seg_end);
                if end > start {
                    cues.push(SubtitleCue {
                        start_secs: offset + (start - seg_start),
                        end_secs: offset + (end - seg_start),
                        text: text.clone(),
                    });
                }
            }
        }
    }
    cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    cues
}

/// True when the timeline has any subtitle cue on a visible
/// track (export mode decisions / font discovery).
pub fn has_subtitles(project: &Project, timeline_id: TimelineId) -> bool {
    project
        .timeline(timeline_id)
        .map(|timeline| {
            timeline.tracks.iter().filter(|t| t.visible).any(|track| {
                track.clips.iter().any(|clip| {
                    clip.kind == ClipKind::Subtitle
                        && !clip.text.as_deref().map(str::trim).unwrap_or("").is_empty()
                })
            })
        })
        .unwrap_or(false)
}

/// Candidate system font paths per OS, CJK-capable first (titles are
/// commonly Chinese for this project's users). Pure data so the
/// Windows list is testable from Linux.
pub fn font_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        // %WINDIR%\Fonts; msyh = Microsoft YaHei, simhei = SimHei.
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts = windir.join("Fonts");
        vec![
            fonts.join("msyh.ttc"),
            fonts.join("msyhbd.ttc"),
            fonts.join("simhei.ttf"),
            fonts.join("simsun.ttc"),
            fonts.join("arial.ttf"),
            fonts.join("segoeui.ttf"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
            PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
            PathBuf::from("/System/Library/Fonts/Helvetica.ttc"),
        ]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        vec![
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
            PathBuf::from("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf"),
        ]
    }
}

/// Resolve the font to burn titles with: explicit setting, then
/// `STRANDCUT_FONT` env override, then system candidates. An
/// explicitly configured but missing font is an error, not a
/// fallback, so misconfiguration is visible.
pub fn discover_font(settings: &ExportSettings) -> Result<PathBuf> {
    if let Some(path) = &settings.font_path {
        if path.is_file() {
            return Ok(path.clone());
        }
        return Err(ExportError::FontNotFound(format!(
            "configured font {} does not exist",
            path.display()
        )));
    }
    if let Some(path) = strandcut_core::diag::env_var_os("STRANDCUT_FONT") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(ExportError::FontNotFound(format!(
            "STRANDCUT_FONT={} does not exist",
            path.display()
        )));
    }
    let candidates = font_candidates();
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    Err(ExportError::FontNotFound(format!(
        "tried {} (set STRANDCUT_FONT to a .ttf/.ttc path)",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// Escape a file path for use as an ffmpeg filter option value
/// (fontfile=/textfile=). Filter option values are parsed twice,
/// so the portable form is single-quoted with the drive colon
/// escaped: `fontfile='C\:/Windows/Fonts/msyh.ttc'` (the
/// unquoted `C\:/...` form is a parse error on Windows). An
/// apostrophe is written as close-quote + `\\'` + reopen-quote,
/// the same two-level escaping as stabilize's filter paths.
/// Pure function, unit-tested with Windows-style paths.
pub fn escape_filter_path(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let mut escaped = String::with_capacity(normalized.len() + 2);
    escaped.push('\'');
    for ch in normalized.chars() {
        match ch {
            ':' => escaped.push_str("\\:"),
            '\'' => escaped.push_str("'\\\\\\''"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('\'');
    escaped
}

/// One drawtext filter for a title. Pure function.
pub fn drawtext_filter(title: &ExportTitle, font_path: &Path) -> String {
    let style = &title.style;
    let base_x = match style.align {
        TextAlign::Left => "w*0.05",
        TextAlign::Center => "(w-text_w)/2",
        TextAlign::Right => "w-text_w-w*0.05",
    };
    let x = if title.offset_x.abs() > 1e-4 {
        format!("{base_x}+w*{:.4}", title.offset_x)
    } else {
        base_x.to_string()
    };
    let base_y = match style.anchor {
        TitleAnchor::Top => "h*0.06",
        TitleAnchor::Center => "(h-text_h)/2",
        TitleAnchor::Bottom => "h-text_h-h*0.08",
    };
    let y = if title.offset_y.abs() > 1e-4 {
        format!("{base_y}+h*{:.4}", title.offset_y)
    } else {
        base_y.to_string()
    };
    let color = style.color.trim_start_matches('#');
    let text_file = title
        .text_file
        .as_deref()
        .map(escape_filter_path)
        .unwrap_or_default();
    let box_part = if style.box_background {
        match style.background_color.as_deref() {
            Some(bg) => {
                let hex = bg.trim_start_matches('#');
                if hex.len() == 8 {
                    let rgb = &hex[0..6];
                    let alpha = u8::from_str_radix(&hex[6..8], 16).unwrap_or(180) as f32 / 255.0;
                    format!(":box=1:boxcolor=0x{rgb}@{alpha:.2}:boxborderw=8")
                } else {
                    format!(":box=1:boxcolor=0x{hex}@0.65:boxborderw=8")
                }
            }
            None => ":box=1:boxcolor=black@0.5:boxborderw=8".to_string(),
        }
    } else {
        String::new()
    };
    format!(
        concat!(
            "drawtext=fontfile={}:textfile={}:expansion=none:fontsize={:.0}:fontcolor=0x{}:",
            "borderw={:.0}:bordercolor=black@0.6{}:x={}:y={}:enable='between(t\\,{:.3}\\,{:.3})'"
        ),
        escape_filter_path(font_path),
        text_file,
        style.font_size_px,
        color,
        style.outline_px,
        box_part,
        x,
        y,
        title.start_secs,
        title.end_secs,
    )
}

/// Build the ffmpeg argument list for a concat export. Pure function:
/// the exact command is unit-tested, and `run_export` only spawns it.
/// Relative media paths are resolved against `media_base` (typically
/// the project file's directory) so projects stay portable.
pub fn build_ffmpeg_args(
    segments: &[ExportSegment],
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
) -> Vec<String> {
    build_ffmpeg_args_with_titles(segments, &[], None, media_base, output, settings)
}

/// atempo filter chain for a speed factor. Older ffmpeg
/// limited atempo to 0.5..=2.0 per instance, so decompose
/// into factors inside that range (pitch-preserving WSOLA,
/// same family as the libav path's stretcher).
pub fn atempo_chain(speed: f64) -> String {
    let mut remaining = speed.clamp(0.25, 4.0);
    let mut parts = Vec::new();
    while remaining > 2.0 {
        parts.push("atempo=2.0".to_string());
        remaining /= 2.0;
    }
    while remaining < 0.5 {
        parts.push("atempo=0.5".to_string());
        remaining /= 0.5;
    }
    parts.push(format!("atempo={remaining:.6}"));
    parts.join(",")
}

/// Like [`build_ffmpeg_args`], plus drawtext burn-in for `titles`
/// (each must already carry its `text_file`; `font_path` is required
/// when titles is non-empty). Pure function.
pub fn build_ffmpeg_args_with_titles(
    segments: &[ExportSegment],
    titles: &[ExportTitle],
    font_path: Option<&Path>,
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
) -> Vec<String> {
    build_ffmpeg_args_full(
        segments, titles, font_path, None, media_base, output, settings,
    )
}

/// Full argument builder: burn-in titles/subtitles plus an
/// optional SRT file to embed as a mov_text stream.
/// Constant clip speed maps to setpts (video) + atempo
/// (audio, pitch-preserving); the input `-t` reads the
/// source span (timeline duration x speed).
#[allow(clippy::too_many_arguments)]
pub fn build_ffmpeg_args_full(
    segments: &[ExportSegment],
    titles: &[ExportTitle],
    font_path: Option<&Path>,
    subtitle_file: Option<&Path>,
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into()];
    for segment in segments {
        let path = resolve_path(media_base, &segment.source_path);
        args.push("-ss".into());
        args.push(format!("{:.6}", segment.source_in_secs));
        args.push("-t".into());
        args.push(format!("{:.6}", segment.duration_secs * segment.speed));
        args.push("-i".into());
        args.push(path.to_string_lossy().into_owned());
    }
    if let Some(subtitle_file) = subtitle_file {
        args.push("-i".into());
        args.push(subtitle_file.to_string_lossy().into_owned());
    }
    let n = segments.len();
    let any_speed = segments.iter().any(|s| (s.speed - 1.0).abs() > 1e-9);
    let mut filter = String::new();
    if any_speed {
        // Per-segment retime, then concat the retimed streams.
        for (i, segment) in segments.iter().enumerate() {
            if (segment.speed - 1.0).abs() > 1e-9 {
                filter.push_str(&format!("[{i}:v]setpts=PTS/{:.6}[v{i}];", segment.speed));
                if settings.include_audio {
                    filter.push_str(&format!("[{i}:a]{}[a{i}];", atempo_chain(segment.speed)));
                }
            } else {
                filter.push_str(&format!("[{i}:v]null[v{i}];"));
                if settings.include_audio {
                    filter.push_str(&format!("[{i}:a]anull[a{i}];"));
                }
            }
        }
        for i in 0..n {
            filter.push_str(&format!("[v{i}]"));
            if settings.include_audio {
                filter.push_str(&format!("[a{i}]"));
            }
        }
    } else {
        for i in 0..n {
            filter.push_str(&format!("[{i}:v]"));
            if settings.include_audio {
                filter.push_str(&format!("[{i}:a]"));
            }
        }
    }
    if settings.include_audio {
        filter.push_str(&format!("concat=n={n}:v=1:a=1[v][a]"));
    } else {
        filter.push_str(&format!("concat=n={n}:v=1:a=0[v]"));
    }
    // Title/subtitle burn-in chained after concat; output
    // label becomes [vout] when any text is present.
    // Resolution/fps settings chain AFTER drawtext so burned
    // text scales with the frame instead of staying at canvas
    // pixel size.
    let mut chain: Vec<String> = Vec::new();
    if !titles.is_empty() {
        let font = font_path.expect("font required when titles present");
        chain.extend(titles.iter().map(|t| drawtext_filter(t, font)));
    }
    if let (Some(w), Some(h)) = (settings.output_width, settings.output_height) {
        chain.push(format!("scale={w}:{h}:flags=lanczos"));
    }
    if let Some(fps) = settings.fps {
        chain.push(format!("fps={fps}"));
    }
    let video_label = if chain.is_empty() {
        "[v]".to_string()
    } else {
        filter.push_str(&format!(";[v]{}[vout]", chain.join(",")));
        "[vout]".to_string()
    };
    args.push("-filter_complex".into());
    args.push(filter);
    if settings.container.is_audio_only() {
        args.push("-vn".into());
        if settings.include_audio {
            args.push("-map".into());
            args.push("[a]".into());
            if let Some(acodec) = settings.container.default_audio_codec(settings.codec) {
                args.push("-c:a".into());
                args.push(acodec.into());
                if acodec != "pcm_s16le" {
                    args.push("-b:a".into());
                    args.push(format!("{}k", settings.audio_bitrate_kbps));
                }
            }
        }
        args.push(output.to_string_lossy().into_owned());
        return args;
    }
    args.push("-map".into());
    args.push(video_label);
    if settings.include_audio && settings.container != ExportContainer::Gif {
        if let Some(acodec) = settings.container.default_audio_codec(settings.codec) {
            args.push("-map".into());
            args.push("[a]".into());
            args.push("-c:a".into());
            args.push(acodec.into());
            if acodec != "pcm_s16le" {
                args.push("-b:a".into());
                args.push(format!("{}k", settings.audio_bitrate_kbps));
            }
        }
    }
    if subtitle_file.is_some() {
        if let Some(scodec) = settings.container.subtitle_codec() {
            args.push("-map".into());
            args.push(format!("{n}:s"));
            args.push("-c:s".into());
            args.push(scodec.into());
            args.push("-metadata:s:s:0".into());
            args.push("language=und".into());
        }
    }
    if settings.container == ExportContainer::Gif {
        args.push("-loop".into());
        args.push("0".into());
        args.push(output.to_string_lossy().into_owned());
        return args;
    }
    args.push("-c:v".into());
    args.push(settings.encoder.ffmpeg_name_for(settings.codec).into());
    if settings.pixel_format != ExportPixelFormat::Yuv420p {
        args.push("-pix_fmt".into());
        args.push(settings.pixel_format.ffmpeg_name().into());
    }
    if settings.encoder == VideoEncoder::Software {
        match settings.codec {
            ExportCodec::H264 => {
                args.push("-crf".into());
                args.push(mapped_crf(settings).to_string());
            }
            ExportCodec::Hevc => {
                args.push("-crf".into());
                args.push(mapped_crf(settings).to_string());
                args.push("-preset".into());
                args.push("medium".into());
                // hvc1 tag: required for HEVC playback in
                // Apple/QuickTime players (ffmpeg defaults to
                // hev1, which they refuse).
                args.push("-tag:v".into());
                args.push("hvc1".into());
            }
            ExportCodec::Av1 => {
                args.push("-crf".into());
                args.push(mapped_crf(settings).to_string());
                // SVT-AV1 preset 8: reasonable speed/quality
                // balance on desktop CPUs (lower = slower).
                args.push("-preset".into());
                args.push("8".into());
            }
            ExportCodec::Vp9 => {
                args.push("-crf".into());
                args.push(mapped_crf(settings).to_string());
                args.push("-b:v".into());
                args.push("0".into());
            }
            ExportCodec::ProRes => {
                let profile = if settings.pixel_format == ExportPixelFormat::Yuva444p10le {
                    "4" // ProRes 4444 with alpha
                } else {
                    "3" // ProRes 422 HQ
                };
                args.push("-profile:v".into());
                args.push(profile.into());
            }
            ExportCodec::Mpeg4 => {
                args.push("-q:v".into());
                args.push(
                    ((settings.crf.saturating_sub(10)) / 2)
                        .clamp(2, 15)
                        .to_string(),
                );
            }
        }
    }
    if settings.container.supports_faststart() {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    args.push(output.to_string_lossy().into_owned());
    args
}

/// Stored CRF (x264 scale) mapped to the codec's encoder CRF
/// (x265 same scale; SVT-AV1 +12). Mirrors
/// `ExportPreferences::mapped_crf` for runtime settings.
pub fn mapped_crf(settings: &ExportSettings) -> u8 {
    match settings.codec {
        ExportCodec::H264 | ExportCodec::Hevc => settings.crf,
        ExportCodec::Av1 | ExportCodec::Vp9 => settings.crf + 12,
        ExportCodec::ProRes | ExportCodec::Mpeg4 => settings.crf,
    }
}

fn resolve_path(base: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

/// Run the export with the system `ffmpeg`. Title text is written
/// verbatim to temp files for drawtext `textfile=` (see
/// [`ExportTitle`]); a missing font with titles present is an error
/// before ffmpeg even starts.
pub fn run_export(
    project: &Project,
    timeline_id: TimelineId,
    media_base: &Path,
    output: &Path,
    settings: &ExportSettings,
) -> Result<()> {
    // Hardware encoders are a libav-exporter feature; the
    // subprocess path refuses them explicitly rather than
    // silently substituting libx264 (CRF semantics differ too).
    if settings.encoder != VideoEncoder::Software {
        return Err(ExportError::EncoderUnavailable(format!(
            "encoder {} needs the libav build; \
             fall back to the Software encoder",
            settings.encoder.ffmpeg_name_for(settings.codec)
        )));
    }
    // P1 features cannot be mapped onto the concat filter graph
    // faithfully (keyframed transform/volume, transitions and
    // effect chains need frame-by-frame rendering). Refuse
    // explicitly instead of silently exporting without them.
    if let Ok(timeline) = project.timeline(timeline_id) {
        let mut features: Vec<&str> = Vec::new();
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            for clip in &track.clips {
                let kf = &clip.p1.keyframes;
                let has_keyframes = !kf.opacity.is_empty()
                    || !kf.scale.is_empty()
                    || !kf.offset_x.is_empty()
                    || !kf.offset_y.is_empty()
                    || !kf.volume.is_empty();
                if has_keyframes && !features.contains(&"keyframes") {
                    features.push("keyframes");
                }
                // Constant speed maps to setpts/atempo; a speed
                // CURVE does not (per-frame retiming needs the
                // libav renderer).
                if clip.p1.has_speed_curve() && !features.contains(&"speed curves") {
                    features.push("speed curves");
                }
                if clip.p1.transition_in.is_some() && !features.contains(&"transitions") {
                    features.push("transitions");
                }
                if clip.p1.effects.iter().any(|e| e.is_active()) && !features.contains(&"effects") {
                    features.push("effects");
                }
                if (clip.p1.volume - 1.0).abs() > 1e-9 && !features.contains(&"clip volume") {
                    features.push("clip volume");
                }
            }
        }
        // Track mixer state (gain/pan/solo, adaptation #10)
        // cannot be mapped onto the single-track concat
        // graph either; refuse rather than export a
        // different mix than the user hears.
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if ((track.gain - 1.0).abs() > 1e-9 || track.pan.abs() > 1e-9 || track.solo)
                && !features.contains(&"track mixer (gain/pan/solo)")
            {
                features.push("track mixer (gain/pan/solo)");
            }
        }
        // The flattened track itself muted: the concat graph
        // would still carry its audio. Refuse explicitly.
        if let Some(track) = timeline.tracks.iter().filter(|t| t.visible).find(|t| {
            t.clips
                .iter()
                .any(|c| c.kind != ClipKind::Text && c.kind != ClipKind::Subtitle)
        }) {
            if track.muted && !features.contains(&"muted export track") {
                features.push("muted export track");
            }
        }
        if !features.is_empty() {
            return Err(ExportError::UnsupportedP1(format!(
                "this project uses {} which the default-build exporter cannot render; \
                 export with the libav build (--features libav) instead",
                features.join(", ")
            )));
        }
    }
    let segments = flatten_timeline(project, timeline_id)?;
    let burn_subtitles = settings.subtitle_mode.burns();
    let mut titles = flatten_burn_text(project, timeline_id, &segments, burn_subtitles);
    let embed_cues = if settings.subtitle_mode.embeds() {
        flatten_subtitle_cues(project, timeline_id, &segments)
    } else {
        Vec::new()
    };
    let font_path = if titles.is_empty() {
        None
    } else {
        Some(discover_font(settings)?)
    };
    // Temp dir for title text files; cleaned up on every exit path.
    let tmp_dir = std::env::temp_dir().join(format!(
        "strandcut-export-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let result = (|| -> Result<()> {
        let mut subtitle_file: Option<PathBuf> = None;
        if !titles.is_empty() || !embed_cues.is_empty() {
            std::fs::create_dir_all(&tmp_dir).map_err(ExportError::Spawn)?;
            for (i, title) in titles.iter_mut().enumerate() {
                let path = tmp_dir.join(format!("title-{i}.txt"));
                std::fs::write(&path, &title.text).map_err(ExportError::Spawn)?;
                title.text_file = Some(path);
            }
            if !embed_cues.is_empty() {
                let path = tmp_dir.join("subtitles.srt");
                std::fs::write(
                    &path,
                    strandcut_core::serialize_subtitles(
                        &embed_cues,
                        strandcut_core::SubtitleFormat::Srt,
                    ),
                )
                .map_err(ExportError::Spawn)?;
                subtitle_file = Some(path);
            }
        }
        let args = build_ffmpeg_args_full(
            &segments,
            &titles,
            font_path.as_deref(),
            subtitle_file.as_deref(),
            media_base,
            output,
            settings,
        );
        let output_result = Command::new("ffmpeg")
            .args(&args)
            .output()
            .map_err(ExportError::Spawn)?;
        if !output_result.status.success() {
            let stderr = String::from_utf8_lossy(&output_result.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(600)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let tail = tail.trim().to_string();
            if tail.contains("Unknown encoder") {
                return Err(ExportError::EncoderUnavailable(format!(
                    "encoder {} not found in this FFmpeg build; \
                     choose another codec/encoder in export settings",
                    settings.encoder.ffmpeg_name_for(settings.codec)
                )));
            }
            return Err(ExportError::Failed(tail));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

#[cfg(test)]
mod export_tests;

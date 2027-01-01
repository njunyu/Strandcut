//! Document model: Project -> Timeline(s) -> Track(s) -> Clip(s),
//! plus the project's media library. Mirrors the shape described in
//! spec section 3 (multi-timeline project, untyped lanes with
//! visible/muted switches, typed clips), reduced to the P0 subset.

use serde::{Deserialize, Serialize};

use crate::p1::ClipP1;
use crate::{CoreError, Result};

pub type MediaId = u64;
pub type TimelineId = u64;
pub type TrackId = u64;
pub type ClipId = u64;
pub type MarkerId = u64;

/// Current on-disk project format version. Bump on breaking changes and
/// migrate in `project_io::migrate_project`. Policy: docs/project-format.md.
/// Version 0 means "pre-versioning" (field absent) and is migrated on load.
pub const PROJECT_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    Audio,
    Image,
}

/// One imported source file. `path` is stored as given (relative paths
/// stay relative) so projects remain portable across machines/drives;
/// a missing source file must not prevent opening the project
/// (spec 4.1), so probe metadata is all optional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: MediaId,
    pub path: String,
    pub kind: MediaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipKind {
    Video,
    Audio,
    Image,
    /// Title/text clip (P0 includes basic titles; styling grows in P1).
    Text,
    /// Subtitle cue clip on the dedicated Subtitles track:
    /// bottom-centred readable style, imported/exported as
    /// SRT/WebVTT, burned in or embedded (mov_text) on export.
    Subtitle,
}

/// Horizontal alignment of a title within the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Vertical anchor band of a title within the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TitleAnchor {
    Top,
    Center,
    #[default]
    Bottom,
}

/// Minimal, extensible title styling (P0). `font_size_px` is in
/// timeline-resolution pixels; `color` is `#RRGGBB`. Font family,
/// stroke/shadow and per-word styling arrive in P1 (spec 4.3), so
/// every field carries a serde default for forward/backward
/// compatibility of project files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    #[serde(default = "default_font_size_px")]
    pub font_size_px: f64,
    #[serde(default = "default_text_color")]
    pub color: String,
    #[serde(default)]
    pub align: TextAlign,
    #[serde(default)]
    pub anchor: TitleAnchor,
    /// Text outline width in canvas px (drawtext borderw).
    /// Default 2 (the pre-subtitle hard-coded value, so old
    /// projects render identically); subtitles use a heavier
    /// outline for readability over bright frames.
    #[serde(
        default = "default_outline_px",
        skip_serializing_if = "is_default_outline"
    )]
    pub outline_px: f64,
    /// Semi-transparent box behind the text (drawtext box=1).
    /// Both titles and subtitles default off (no background).
    #[serde(default, skip_serializing_if = "is_false")]
    pub box_background: bool,
    /// Optional custom background hex color (`#RRGGBB` or `#RRGGBBAA`).
    /// `None` = no background unless `box_background` is true (fallback black@0.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
}

fn default_outline_px() -> f64 {
    2.0
}

fn is_default_outline(outline_px: &f64) -> bool {
    *outline_px == 2.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_font_size_px() -> f64 {
    48.0
}

fn default_text_color() -> String {
    "#FFFFFF".to_string()
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle {
            font_size_px: default_font_size_px(),
            color: default_text_color(),
            align: TextAlign::default(),
            anchor: TitleAnchor::default(),
            outline_px: default_outline_px(),
            box_background: false,
            background_color: None,
        }
    }
}

impl TextStyle {
    /// Subtitle cue style: bottom-centred, smaller than a
    /// title, outline for readability; no background box by default.
    pub fn subtitle_default() -> Self {
        TextStyle {
            font_size_px: 40.0,
            color: "#FFFFFF".to_string(),
            align: TextAlign::Center,
            anchor: TitleAnchor::Bottom,
            outline_px: 3.0,
            box_background: false,
            background_color: None,
        }
    }
}

impl TextStyle {
    pub(crate) fn validate(&self) -> Result<()> {
        if !self.font_size_px.is_finite() || self.font_size_px < 6.0 || self.font_size_px > 512.0 {
            return Err(CoreError::Invalid(format!(
                "title font size {}px out of range 6..=512",
                self.font_size_px
            )));
        }
        if !self.outline_px.is_finite() || !(0.0..=16.0).contains(&self.outline_px) {
            return Err(CoreError::Invalid(format!(
                "text outline {}px out of range 0..=16",
                self.outline_px
            )));
        }
        let hex = self.color.strip_prefix('#').unwrap_or("");
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CoreError::Invalid(format!(
                "title color {:?} is not #RRGGBB",
                self.color
            )));
        }
        Ok(())
    }
}

/// A clip placed on a track. Times are seconds on the timeline;
/// `source_in_secs` is the offset into the source media where playback
/// starts, so trimming the head advances it instead of losing sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub kind: ClipKind,
    /// Source media; `None` for generated clips such as titles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<MediaId>,
    pub name: String,
    pub start_secs: f64,
    pub duration_secs: f64,
    #[serde(default)]
    pub source_in_secs: f64,
    /// Title text for `ClipKind::Text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Title styling for `ClipKind::Text`; `None` means defaults.
    /// Absent in project files written before titles landed, hence
    /// the serde default (backward compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_style: Option<TextStyle>,
    /// Layer opacity for compositing, 0.0 (invisible) ..= 1.0
    /// (opaque). Absent in older project files, hence the serde
    /// default; skipped on save when fully opaque so old files
    /// round-trip unchanged.
    #[serde(default = "default_opacity", skip_serializing_if = "is_opaque")]
    pub opacity: f64,
    /// P1 state: static volume, keyframes, effect chain,
    /// transition-in. Flattened so fields sit at clip level in
    /// JSON; all default/skip, so pre-P1 files load unchanged.
    #[serde(default, flatten)]
    pub p1: ClipP1,
}

fn default_opacity() -> f64 {
    1.0
}

fn is_opaque(opacity: &f64) -> bool {
    *opacity == 1.0
}

impl Clip {
    /// A plain clip with default P1 state (tests, importers).
    pub fn basic(id: ClipId, kind: ClipKind, start_secs: f64, duration_secs: f64) -> Self {
        Clip {
            id,
            kind,
            media_id: None,
            name: String::new(),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: ClipP1::default(),
        }
    }

    pub fn end_secs(&self) -> f64 {
        self.start_secs + self.duration_secs
    }

    pub fn overlaps(&self, other: &Clip) -> bool {
        self.start_secs < other.end_secs() && other.start_secs < self.end_secs()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !self.start_secs.is_finite() || self.start_secs < 0.0 {
            return Err(CoreError::Invalid(format!(
                "clip {} start must be finite and >= 0",
                self.id
            )));
        }
        if !self.duration_secs.is_finite() || self.duration_secs <= 0.0 {
            return Err(CoreError::Invalid(format!(
                "clip {} duration must be finite and > 0",
                self.id
            )));
        }
        if !self.source_in_secs.is_finite() || self.source_in_secs < 0.0 {
            return Err(CoreError::Invalid(format!(
                "clip {} source_in must be finite and >= 0",
                self.id
            )));
        }
        if !self.opacity.is_finite() || !(0.0..=1.0).contains(&self.opacity) {
            return Err(CoreError::Invalid(format!(
                "clip {} opacity {} out of range 0..=1",
                self.id, self.opacity
            )));
        }
        if let Some(style) = &self.text_style {
            style.validate()?;
        }
        self.p1.validate(self.duration_secs)?;
        Ok(())
    }

    /// Animatable properties evaluated at timeline time `t`
    /// (keyframe curves over static values; see `p1` module).
    pub fn evaluated_at(&self, t: f64) -> crate::p1::EvaluatedProps {
        crate::p1::EvaluatedProps::evaluate(
            &self.p1,
            self.opacity,
            self.start_secs,
            self.duration_secs,
            t,
        )
    }

    /// Source-media time shown at timeline time `t`, honoring
    /// clip speed (static + curve). Past the clip end (a
    /// transition ghost handle) extrapolates at the end speed;
    /// before the start at the start speed. Images/titles/
    /// subtitles have no source; callers special-case them.
    pub fn source_time_at(&self, t: f64) -> f64 {
        let fraction = if self.duration_secs > 0.0 {
            (t - self.start_secs) / self.duration_secs
        } else {
            0.0
        };
        if (0.0..=1.0).contains(&fraction) {
            self.source_in_secs
                + self
                    .p1
                    .source_offset_at_fraction(self.duration_secs, fraction)
        } else if fraction > 1.0 {
            self.source_in_secs
                + self.p1.source_span_secs(self.duration_secs)
                + (t - self.end_secs()) * self.p1.speed_at_fraction(1.0)
        } else {
            self.source_in_secs + (t - self.start_secs) * self.p1.speed_at_fraction(0.0)
        }
    }

    /// Source seconds this clip consumes (speed integral).
    pub fn source_span_secs(&self) -> f64 {
        self.p1.source_span_secs(self.duration_secs)
    }

    /// Inverse of [`Clip::source_time_at`]: timeline time at
    /// which source time `source_time` is shown.
    pub fn timeline_time_at_source(&self, source_time: f64) -> f64 {
        let fraction = self
            .p1
            .fraction_at_source_offset(self.duration_secs, source_time - self.source_in_secs);
        self.start_secs + fraction * self.duration_secs
    }

    /// Effective title style (defaults when unset).
    pub fn title_style(&self) -> TextStyle {
        self.text_style.clone().unwrap_or_default()
    }
}

/// An untyped editing lane: video, image, title and audio clips may be
/// stacked on any track (spec section 3). Clips on one track must not
/// overlap; layering is expressed by using more tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default)]
    pub muted: bool,
    /// Edit lock (FilmCraft adaptation #13): clip edits on a
    /// locked track are rejected explicitly by the command
    /// layer. View switches (visible/muted) and unlocking
    /// itself stay allowed. Absent in older project files;
    /// skipped on save when false so untouched projects
    /// round-trip unchanged.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// Sync lock: insert/extract edits shift this track's
    /// later clips together with the target track so sync is
    /// preserved. Same serde treatment as `locked`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sync_lock: bool,
    /// Mixer fader gain, linear (1.0 = unity; the GUI fader
    /// is in dB, -60..=+12). Adaptation #10. Absent in older
    /// project files; skipped on save when unity.
    #[serde(default = "default_true_f64", skip_serializing_if = "is_unity_f64")]
    pub gain: f64,
    /// Mixer pan/balance, -1 (full left) ..= 1 (full right),
    /// 0 = center. Balance law: the opposite channel is
    /// attenuated, center is unity (see
    /// `strandcut-media::compose::pan_gains`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pan: f64,
    /// Mixer solo: when any track is soloed, only soloed
    /// (and unmuted) tracks are audible. Mute wins over solo.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
    #[serde(default)]
    pub clips: Vec<Clip>,
}

fn default_true() -> bool {
    true
}

fn default_true_f64() -> f64 {
    1.0
}

fn is_unity_f64(value: &f64) -> bool {
    *value == 1.0
}

/// Mixer gain range (linear): silence .. +12 dB approx.
pub const TRACK_GAIN_MAX: f64 = 4.0;

impl Track {
    pub fn new(id: TrackId, name: impl Into<String>) -> Self {
        Track {
            id,
            name: name.into(),
            visible: true,
            muted: false,
            locked: false,
            sync_lock: false,
            gain: 1.0,
            pan: 0.0,
            solo: false,
            clips: Vec::new(),
        }
    }

    /// Clips sorted by timeline position (storage order is insertion
    /// order; rendering/export always consume them sorted).
    pub fn clips_sorted(&self) -> Vec<&Clip> {
        let mut clips: Vec<&Clip> = self.clips.iter().collect();
        clips.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        clips
    }

    /// Validate mixer fields (gain/pan ranges).
    pub fn validate_mix(&self) -> Result<()> {
        validate_track_mix(self.gain, self.pan)
    }

    pub fn check_no_overlap(&self, candidate: &Clip) -> Result<()> {
        candidate.validate()?;
        for other in &self.clips {
            if other.id != candidate.id && candidate.overlaps(other) {
                return Err(CoreError::Overlap {
                    track_id: self.id,
                    clip_id: candidate.id,
                });
            }
        }
        Ok(())
    }
}

/// Validate mixer gain/pan values (shared by the command
/// layer and session).
pub fn validate_track_mix(gain: f64, pan: f64) -> Result<()> {
    if !gain.is_finite() || !(0.0..=TRACK_GAIN_MAX).contains(&gain) {
        return Err(CoreError::Invalid(format!(
            "track gain {gain} out of range 0..={TRACK_GAIN_MAX}"
        )));
    }
    if !pan.is_finite() || !(-1.0..=1.0).contains(&pan) {
        return Err(CoreError::Invalid(format!(
            "track pan {pan} out of range -1..=1"
        )));
    }
    Ok(())
}

/// Default marker color (`#RRGGBB`), the first palette entry.
pub const MARKER_DEFAULT_COLOR: &str = "#FFCC00";
/// Marker name length cap (characters); longer names are
/// rejected at edit time instead of silently truncated.
pub const MARKER_NAME_MAX_CHARS: usize = 120;

/// A sequence-level marker (FilmCraft study #3): a named,
/// colored point or span on the timeline ruler, independent of
/// any clip. `duration_secs == 0` is a point marker; a positive
/// duration renders as a span. Markers do not affect export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: MarkerId,
    pub time_secs: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub duration_secs: f64,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_marker_color")]
    pub color: String,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

fn default_marker_color() -> String {
    MARKER_DEFAULT_COLOR.to_string()
}

impl Marker {
    pub fn new(id: MarkerId, time_secs: f64) -> Self {
        Marker {
            id,
            time_secs,
            duration_secs: 0.0,
            name: String::new(),
            color: default_marker_color(),
        }
    }

    pub fn end_secs(&self) -> f64 {
        self.time_secs + self.duration_secs
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if !self.time_secs.is_finite() || self.time_secs < 0.0 {
            return Err(CoreError::Invalid(format!(
                "marker {} time must be finite and >= 0",
                self.id
            )));
        }
        if !self.duration_secs.is_finite() || self.duration_secs < 0.0 {
            return Err(CoreError::Invalid(format!(
                "marker {} duration must be finite and >= 0",
                self.id
            )));
        }
        if self.name.chars().count() > MARKER_NAME_MAX_CHARS {
            return Err(CoreError::Invalid(format!(
                "marker {} name exceeds {MARKER_NAME_MAX_CHARS} characters",
                self.id
            )));
        }
        let hex = self.color.strip_prefix('#').unwrap_or("");
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CoreError::Invalid(format!(
                "marker {} color {:?} is not #RRGGBB",
                self.id, self.color
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub id: TimelineId,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    #[serde(default)]
    pub tracks: Vec<Track>,
    /// Sequence markers, storage order is insertion order;
    /// consumers sort by time. Absent in older project files,
    /// hence the serde default; skipped on save when empty so
    /// untouched projects round-trip unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
}

impl Timeline {
    pub fn new(id: TimelineId, name: impl Into<String>, width: u32, height: u32, fps: f64) -> Self {
        Timeline {
            id,
            name: name.into(),
            width,
            height,
            fps,
            tracks: Vec::new(),
            markers: Vec::new(),
        }
    }

    /// Markers sorted by time (then id, so equal-time markers
    /// have a stable order for prev/next navigation).
    pub fn markers_sorted(&self) -> Vec<&Marker> {
        let mut markers: Vec<&Marker> = self.markers.iter().collect();
        markers.sort_by(|a, b| {
            a.time_secs
                .total_cmp(&b.time_secs)
                .then_with(|| a.id.cmp(&b.id))
        });
        markers
    }

    pub fn marker(&self, marker_id: MarkerId) -> Result<&Marker> {
        self.markers
            .iter()
            .find(|m| m.id == marker_id)
            .ok_or(CoreError::MarkerNotFound(marker_id))
    }

    /// Next marker strictly after `time_secs` (with a small
    /// epsilon so sitting exactly on a marker jumps to the
    /// following one), or `None` past the last marker.
    pub fn next_marker_after(&self, time_secs: f64) -> Option<&Marker> {
        self.markers_sorted()
            .into_iter()
            .find(|m| m.time_secs > time_secs + 1e-9)
    }

    /// Previous marker strictly before `time_secs`.
    pub fn prev_marker_before(&self, time_secs: f64) -> Option<&Marker> {
        self.markers_sorted()
            .into_iter()
            .rev()
            .find(|m| m.time_secs < time_secs - 1e-9)
    }

    /// True when any track is soloed (mixer solo engaged).
    pub fn any_solo(&self) -> bool {
        self.tracks.iter().any(|t| t.solo)
    }

    /// Mixer audibility of one track: unmuted, and (no solo
    /// engaged or this track soloed). Mute wins over solo.
    /// Every mixing path (player, libav export) uses this;
    /// the subprocess exporter refuses solo/mixer state
    /// explicitly instead of approximating it.
    pub fn track_audible(&self, track: &Track) -> bool {
        !track.muted && (!self.any_solo() || track.solo)
    }

    /// End of the last clip across all tracks (0 for an empty timeline).
    pub fn duration_secs(&self) -> f64 {
        self.tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .map(|c| c.end_secs())
            .fold(0.0, f64::max)
    }

    pub fn track(&self, track_id: TrackId) -> Result<&Track> {
        self.tracks
            .iter()
            .find(|t| t.id == track_id)
            .ok_or(CoreError::TrackNotFound(track_id))
    }

    pub fn track_mut(&mut self, track_id: TrackId) -> Result<&mut Track> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or(CoreError::TrackNotFound(track_id))
    }

    /// Locate a clip anywhere on this timeline: (track_id, clip).
    pub fn find_clip(&self, clip_id: ClipId) -> Result<(TrackId, &Clip)> {
        for track in &self.tracks {
            if let Some(clip) = track.clips.iter().find(|c| c.id == clip_id) {
                return Ok((track.id, clip));
            }
        }
        Err(CoreError::ClipNotFound(clip_id))
    }
}

/// Canvas bounds shared by the GUI panel, the command layer and
/// the exporters. Width/height must be EVEN: H.264 yuv420p cannot
/// represent odd dimensions, so odd values are rejected at edit
/// time instead of failing (or silently resizing) at export.
pub const CANVAS_MIN_DIM: u32 = 16;
pub const CANVAS_MAX_DIM: u32 = 7680;
pub const CANVAS_MIN_FPS: f64 = 1.0;
pub const CANVAS_MAX_FPS: f64 = 240.0;

/// Validate a timeline canvas (width, height, fps).
pub fn validate_canvas(width: u32, height: u32, fps: f64) -> Result<()> {
    for (label, dim) in [("width", width), ("height", height)] {
        if !(CANVAS_MIN_DIM..=CANVAS_MAX_DIM).contains(&dim) {
            return Err(CoreError::Invalid(format!(
                "canvas {label} {dim} out of range {CANVAS_MIN_DIM}..={CANVAS_MAX_DIM}"
            )));
        }
        if dim % 2 != 0 {
            return Err(CoreError::Invalid(format!(
                "canvas {label} {dim} is odd; H.264 yuv420p needs even dimensions"
            )));
        }
    }
    if !fps.is_finite() || !(CANVAS_MIN_FPS..=CANVAS_MAX_FPS).contains(&fps) {
        return Err(CoreError::Invalid(format!(
            "canvas fps {fps} out of range {CANVAS_MIN_FPS}..={CANVAS_MAX_FPS}"
        )));
    }
    Ok(())
}

/// Largest even dimension not exceeding `dim`, clamped to the
/// canvas range. Used when matching the canvas to source media
/// (which may be odd-sized, e.g. 1919x1079 screen captures).
pub fn even_floor_dim(dim: u32) -> u32 {
    (dim & !1).clamp(CANVAS_MIN_DIM, CANVAS_MAX_DIM)
}

/// Video codec for export. Software encoders: libx264 /
/// libx265 / libsvtav1 (probed by name at export; a build
/// without the encoder fails explicitly, never substitutes).
/// CRF is stored once in x264 scale (12..=32) and mapped per
/// codec (see `ExportPreferences::mapped_crf`).
/// Output container format for export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportContainer {
    #[default]
    Mp4,
    Mov,
    Mkv,
    Webm,
    Avi,
    Gif,
    Mp3,
    Wav,
}

impl ExportContainer {
    pub const ALL: [ExportContainer; 8] = [
        ExportContainer::Mp4,
        ExportContainer::Mov,
        ExportContainer::Mkv,
        ExportContainer::Webm,
        ExportContainer::Avi,
        ExportContainer::Gif,
        ExportContainer::Mp3,
        ExportContainer::Wav,
    ];

    pub fn extension(&self) -> &'static str {
        match self {
            ExportContainer::Mp4 => "mp4",
            ExportContainer::Mov => "mov",
            ExportContainer::Mkv => "mkv",
            ExportContainer::Webm => "webm",
            ExportContainer::Avi => "avi",
            ExportContainer::Gif => "gif",
            ExportContainer::Mp3 => "mp3",
            ExportContainer::Wav => "wav",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ExportContainer::Mp4 => "MP4",
            ExportContainer::Mov => "MOV",
            ExportContainer::Mkv => "MKV",
            ExportContainer::Webm => "WebM",
            ExportContainer::Avi => "AVI",
            ExportContainer::Gif => "GIF",
            ExportContainer::Mp3 => "MP3 (Audio)",
            ExportContainer::Wav => "WAV (Audio)",
        }
    }

    pub fn is_audio_only(&self) -> bool {
        matches!(self, ExportContainer::Mp3 | ExportContainer::Wav)
    }

    pub fn supports_faststart(&self) -> bool {
        matches!(self, ExportContainer::Mp4 | ExportContainer::Mov)
    }

    /// FFmpeg subtitle codec for embedded subtitles, or `None` when the
    /// container only supports burn-in / no embedded subtitles.
    pub fn subtitle_codec(&self) -> Option<&'static str> {
        match self {
            ExportContainer::Mp4 | ExportContainer::Mov => Some("mov_text"),
            ExportContainer::Mkv => Some("srt"),
            ExportContainer::Webm => Some("webvtt"),
            ExportContainer::Avi
            | ExportContainer::Gif
            | ExportContainer::Mp3
            | ExportContainer::Wav => None,
        }
    }

    /// Whether `codec` is valid inside this container.
    pub fn supports_codec(&self, codec: ExportCodec) -> bool {
        match self {
            ExportContainer::Mp4 => matches!(
                codec,
                ExportCodec::H264 | ExportCodec::Hevc | ExportCodec::Av1
            ),
            ExportContainer::Mov => matches!(
                codec,
                ExportCodec::H264 | ExportCodec::Hevc | ExportCodec::ProRes
            ),
            ExportContainer::Mkv => matches!(
                codec,
                ExportCodec::H264 | ExportCodec::Hevc | ExportCodec::Av1 | ExportCodec::Vp9
            ),
            ExportContainer::Webm => matches!(codec, ExportCodec::Vp9 | ExportCodec::Av1),
            ExportContainer::Avi => matches!(codec, ExportCodec::H264 | ExportCodec::Mpeg4),
            ExportContainer::Gif | ExportContainer::Mp3 | ExportContainer::Wav => true,
        }
    }

    /// Default FFmpeg audio encoder for this container.
    pub fn default_audio_codec(&self, codec: ExportCodec) -> Option<&'static str> {
        match self {
            ExportContainer::Mp4 => Some("aac"),
            ExportContainer::Mov => Some(if codec == ExportCodec::ProRes {
                "pcm_s16le"
            } else {
                "aac"
            }),
            ExportContainer::Mkv => Some("aac"),
            ExportContainer::Webm => Some("libopus"),
            ExportContainer::Avi => Some("libmp3lame"),
            ExportContainer::Gif => None,
            ExportContainer::Mp3 => Some("libmp3lame"),
            ExportContainer::Wav => Some("pcm_s16le"),
        }
    }
}

/// Output pixel format / bit-depth for video export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportPixelFormat {
    #[default]
    Yuv420p,
    Yuv420p10le,
    Yuva444p10le,
}

impl ExportPixelFormat {
    pub const ALL: [ExportPixelFormat; 3] = [
        ExportPixelFormat::Yuv420p,
        ExportPixelFormat::Yuv420p10le,
        ExportPixelFormat::Yuva444p10le,
    ];

    pub fn ffmpeg_name(&self) -> &'static str {
        match self {
            ExportPixelFormat::Yuv420p => "yuv420p",
            ExportPixelFormat::Yuv420p10le => "yuv420p10le",
            ExportPixelFormat::Yuva444p10le => "yuva444p10le",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ExportPixelFormat::Yuv420p => "8-bit (yuv420p)",
            ExportPixelFormat::Yuv420p10le => "10-bit (yuv420p10le)",
            ExportPixelFormat::Yuva444p10le => "10-bit Alpha (ProRes 4444)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportCodec {
    #[default]
    H264,
    Hevc,
    Av1,
    Vp9,
    ProRes,
    Mpeg4,
}

impl ExportCodec {
    pub fn label(&self) -> &'static str {
        match self {
            ExportCodec::H264 => "H.264",
            ExportCodec::Hevc => "HEVC",
            ExportCodec::Av1 => "AV1",
            ExportCodec::Vp9 => "VP9",
            ExportCodec::ProRes => "ProRes",
            ExportCodec::Mpeg4 => "MPEG-4",
        }
    }

    /// Rough relative file size vs H.264 at the same stored
    /// CRF, for the export panel's labeled-rough estimate.
    pub fn size_factor(&self) -> f64 {
        match self {
            ExportCodec::H264 => 1.0,
            ExportCodec::Hevc => 0.55,
            ExportCodec::Av1 => 0.45,
            ExportCodec::Vp9 => 0.6,
            ExportCodec::ProRes => 4.5,
            ExportCodec::Mpeg4 => 1.35,
        }
    }
}

/// How subtitle-track cues are handled on video export.
/// Default burn-in, so adding subtitles never silently drops
/// them from the exported file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleExportMode {
    None,
    #[default]
    Burn,
    Embed,
    Both,
}

impl SubtitleExportMode {
    pub fn burns(&self) -> bool {
        matches!(self, SubtitleExportMode::Burn | SubtitleExportMode::Both)
    }
    pub fn embeds(&self) -> bool {
        matches!(self, SubtitleExportMode::Embed | SubtitleExportMode::Both)
    }
}

/// Encoder choice for export. Hardware variants map to FFmpeg
/// encoder names per codec; they are only honored by the
/// libav exporter (the default-build subprocess exporter
/// rejects them explicitly instead of silently substituting
/// software).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportEncoder {
    #[default]
    Software,
    Nvenc,
    QuickSync,
    Amf,
}

impl ExportEncoder {
    /// FFmpeg encoder name for H.264 (historical default).
    pub fn ffmpeg_name(&self) -> &'static str {
        self.ffmpeg_name_for(ExportCodec::H264)
    }

    /// FFmpeg encoder name for a codec. AV1 software is
    /// libsvtav1 (much faster than libaom at similar quality);
    /// hardware AV1 names exist on recent GPUs/drivers and are
    /// probed at export like the others.
    pub fn ffmpeg_name_for(&self, codec: ExportCodec) -> &'static str {
        match (self, codec) {
            (ExportEncoder::Software, ExportCodec::H264) => "libx264",
            (ExportEncoder::Software, ExportCodec::Hevc) => "libx265",
            (ExportEncoder::Software, ExportCodec::Av1) => "libsvtav1",
            (ExportEncoder::Software, ExportCodec::Vp9) => "libvpx-vp9",
            (ExportEncoder::Software, ExportCodec::ProRes) => "prores_ks",
            (ExportEncoder::Software, ExportCodec::Mpeg4) => "mpeg4",
            (ExportEncoder::Nvenc, ExportCodec::H264) => "h264_nvenc",
            (ExportEncoder::Nvenc, ExportCodec::Hevc) => "hevc_nvenc",
            (ExportEncoder::Nvenc, ExportCodec::Av1) => "av1_nvenc",
            (ExportEncoder::QuickSync, ExportCodec::H264) => "h264_qsv",
            (ExportEncoder::QuickSync, ExportCodec::Hevc) => "hevc_qsv",
            (ExportEncoder::QuickSync, ExportCodec::Av1) => "av1_qsv",
            (ExportEncoder::Amf, ExportCodec::H264) => "h264_amf",
            (ExportEncoder::Amf, ExportCodec::Hevc) => "hevc_amf",
            (ExportEncoder::Amf, ExportCodec::Av1) => "av1_amf",
            // Software-only codecs fall back to their named encoder string.
            (_, ExportCodec::Vp9) => "libvpx-vp9",
            (_, ExportCodec::ProRes) => "prores_ks",
            (_, ExportCodec::Mpeg4) => "mpeg4",
        }
    }
}

/// Export resolution tier. Tiers name the SHORT side target
/// (720p = short side 720), so a portrait 1080x1920 canvas at the
/// 720 tier exports 720x1280 and a square canvas exports square.
/// Tiers never upscale beyond the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExportResolution {
    #[default]
    Canvas,
    P720,
    P1080,
    P2160,
}

impl ExportResolution {
    /// Short-side pixel target, `None` for "follow the canvas".
    pub fn short_side(&self) -> Option<u32> {
        match self {
            ExportResolution::Canvas => None,
            ExportResolution::P720 => Some(720),
            ExportResolution::P1080 => Some(1080),
            ExportResolution::P2160 => Some(2160),
        }
    }
}

pub const EXPORT_CRF_MIN: u8 = 12;
pub const EXPORT_CRF_MAX: u8 = 32;
pub const EXPORT_AUDIO_KBPS_MIN: u32 = 32;
pub const EXPORT_AUDIO_KBPS_MAX: u32 = 512;

/// User-facing export settings, persisted in the project file so
/// reopening a project restores the last-used export setup
/// (per-project rather than app-global: a vertical short and a
/// 4K master in the same library want different defaults).
/// Absent in older project files, hence the serde default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPreferences {
    #[serde(default)]
    pub resolution: ExportResolution,
    /// `None` = follow the canvas frame rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// libx264 CRF (lower = better quality, larger file).
    #[serde(default = "default_export_crf")]
    pub crf: u8,
    #[serde(default)]
    pub encoder: ExportEncoder,
    #[serde(default = "default_export_audio_kbps")]
    pub audio_bitrate_kbps: u32,
    /// Video codec (absent in older project files = H.264).
    #[serde(default, skip_serializing_if = "is_h264")]
    pub codec: ExportCodec,
    /// Output container format (absent in older project files = MP4).
    #[serde(default, skip_serializing_if = "is_mp4")]
    pub container: ExportContainer,
    /// Output pixel format / bit-depth (absent = yuv420p).
    #[serde(default, skip_serializing_if = "is_yuv420p")]
    pub pixel_format: ExportPixelFormat,
    /// Subtitle handling on export (absent = burn-in).
    #[serde(default, skip_serializing_if = "is_burn")]
    pub subtitles: SubtitleExportMode,
}

fn is_h264(codec: &ExportCodec) -> bool {
    *codec == ExportCodec::H264
}

fn is_mp4(container: &ExportContainer) -> bool {
    *container == ExportContainer::Mp4
}

fn is_yuv420p(pix_fmt: &ExportPixelFormat) -> bool {
    *pix_fmt == ExportPixelFormat::Yuv420p
}

fn is_burn(mode: &SubtitleExportMode) -> bool {
    *mode == SubtitleExportMode::Burn
}

fn default_export_crf() -> u8 {
    18
}

fn default_export_audio_kbps() -> u32 {
    160
}

impl Default for ExportPreferences {
    fn default() -> Self {
        ExportPreferences {
            resolution: ExportResolution::Canvas,
            fps: None,
            crf: default_export_crf(),
            encoder: ExportEncoder::Software,
            audio_bitrate_kbps: default_export_audio_kbps(),
            codec: ExportCodec::H264,
            container: ExportContainer::Mp4,
            pixel_format: ExportPixelFormat::Yuv420p,
            subtitles: SubtitleExportMode::Burn,
        }
    }
}

impl ExportPreferences {
    pub fn validate(&self) -> Result<()> {
        if !(EXPORT_CRF_MIN..=EXPORT_CRF_MAX).contains(&self.crf) {
            return Err(CoreError::Invalid(format!(
                "export CRF {} out of range {EXPORT_CRF_MIN}..={EXPORT_CRF_MAX}",
                self.crf
            )));
        }
        if !(EXPORT_AUDIO_KBPS_MIN..=EXPORT_AUDIO_KBPS_MAX).contains(&self.audio_bitrate_kbps) {
            return Err(CoreError::Invalid(format!(
                "export audio bitrate {}kbps out of range \
                 {EXPORT_AUDIO_KBPS_MIN}..={EXPORT_AUDIO_KBPS_MAX}",
                self.audio_bitrate_kbps
            )));
        }
        if let Some(fps) = self.fps {
            if !fps.is_finite() || !(CANVAS_MIN_FPS..=CANVAS_MAX_FPS).contains(&fps) {
                return Err(CoreError::Invalid(format!(
                    "export fps {fps} out of range {CANVAS_MIN_FPS}..={CANVAS_MAX_FPS}"
                )));
            }
        }
        Ok(())
    }

    /// Output dimensions for a canvas: tier scaling keeps the
    /// canvas aspect, rounds to even, never upscales.
    pub fn resolved_dimensions(&self, canvas_w: u32, canvas_h: u32) -> (u32, u32) {
        let Some(short) = self.resolution.short_side() else {
            return (canvas_w, canvas_h);
        };
        let canvas_short = canvas_w.min(canvas_h);
        if canvas_short <= short {
            return (canvas_w, canvas_h);
        }
        let scale = short as f64 / canvas_short as f64;
        let even = |dim: u32| -> u32 {
            let scaled = (dim as f64 * scale).round() as u32;
            (scaled & !1).max(CANVAS_MIN_DIM)
        };
        (even(canvas_w), even(canvas_h))
    }

    /// Stored CRF (x264 scale 12..=32) mapped to the selected
    /// codec's encoder CRF: x265 uses the same scale; SVT-AV1
    /// CRF runs higher for equivalent quality (0..=63), mapped
    /// +12 (so the default 18 becomes 30, a sane AV1 quality).
    pub fn mapped_crf(&self) -> u8 {
        match self.codec {
            ExportCodec::H264 | ExportCodec::Hevc => self.crf,
            ExportCodec::Av1 | ExportCodec::Vp9 => self.crf + 12,
            ExportCodec::ProRes | ExportCodec::Mpeg4 => self.crf,
        }
    }

    /// Output frame rate for a canvas frame rate.
    pub fn resolved_fps(&self, canvas_fps: f64) -> f64 {
        self.fps.unwrap_or(canvas_fps)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Absent in pre-versioning files; defaults to 0 and is migrated
    /// to [`PROJECT_FORMAT_VERSION`] on load.
    #[serde(default)]
    pub format_version: u32,
    pub name: String,
    #[serde(default)]
    pub media: Vec<MediaItem>,
    #[serde(default)]
    pub timelines: Vec<Timeline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_timeline_id: Option<TimelineId>,
    /// Monotonic id source shared by all entity kinds; persisted so ids
    /// stay unique across save/load.
    #[serde(default)]
    pub next_id: u64,
    /// Last-used export settings. Absent in project files written
    /// before the export-settings panel; skipped on save when
    /// default so untouched projects round-trip unchanged.
    #[serde(default, skip_serializing_if = "ExportPreferences::is_default")]
    pub export_settings: ExportPreferences,
}

impl ExportPreferences {
    fn is_default(&self) -> bool {
        *self == ExportPreferences::default()
    }
}

impl Project {
    /// A new project with one 1920x1080 @ 30fps timeline holding a
    /// single empty track — the smallest useful starting point.
    pub fn new(name: impl Into<String>) -> Self {
        let mut project = Project {
            format_version: PROJECT_FORMAT_VERSION,
            name: name.into(),
            media: Vec::new(),
            timelines: Vec::new(),
            active_timeline_id: None,
            next_id: 1,
            export_settings: ExportPreferences::default(),
        };
        let timeline_id = project.alloc_id();
        let track_id = project.alloc_id();
        let mut timeline = Timeline::new(timeline_id, "Timeline 1", 1920, 1080, 30.0);
        timeline.tracks.push(Track::new(track_id, "Track 1"));
        project.timelines.push(timeline);
        project.active_timeline_id = Some(timeline_id);
        project
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn timeline(&self, timeline_id: TimelineId) -> Result<&Timeline> {
        self.timelines
            .iter()
            .find(|t| t.id == timeline_id)
            .ok_or(CoreError::TimelineNotFound(timeline_id))
    }

    pub fn timeline_mut(&mut self, timeline_id: TimelineId) -> Result<&mut Timeline> {
        self.timelines
            .iter_mut()
            .find(|t| t.id == timeline_id)
            .ok_or(CoreError::TimelineNotFound(timeline_id))
    }

    pub fn active_timeline(&self) -> Result<&Timeline> {
        let id = self
            .active_timeline_id
            .ok_or_else(|| CoreError::Invalid("project has no active timeline".into()))?;
        self.timeline(id)
    }

    pub fn media_item(&self, media_id: MediaId) -> Result<&MediaItem> {
        self.media
            .iter()
            .find(|m| m.id == media_id)
            .ok_or(CoreError::MediaNotFound(media_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canvas_validation_rejects_odd_and_out_of_range() {
        assert!(validate_canvas(1920, 1080, 30.0).is_ok());
        assert!(validate_canvas(1080, 1920, 29.97).is_ok());
        // Odd dims: yuv420p cannot represent them.
        assert!(validate_canvas(1919, 1080, 30.0).is_err());
        assert!(validate_canvas(1920, 1079, 30.0).is_err());
        assert!(validate_canvas(14, 1080, 30.0).is_err());
        assert!(validate_canvas(7682, 1080, 30.0).is_err());
        assert!(validate_canvas(1920, 1080, 0.0).is_err());
        assert!(validate_canvas(1920, 1080, 241.0).is_err());
        assert!(validate_canvas(1920, 1080, f64::NAN).is_err());
    }

    #[test]
    fn even_floor_dim_for_media_matching() {
        assert_eq!(even_floor_dim(1919), 1918);
        assert_eq!(even_floor_dim(1920), 1920);
        assert_eq!(even_floor_dim(1079), 1078);
        assert_eq!(even_floor_dim(8), CANVAS_MIN_DIM);
        assert_eq!(even_floor_dim(8000), CANVAS_MAX_DIM);
    }

    #[test]
    fn export_resolution_tiers_keep_aspect_and_never_upscale() {
        let prefs = |resolution| ExportPreferences {
            resolution,
            ..Default::default()
        };
        // Landscape.
        assert_eq!(
            prefs(ExportResolution::Canvas).resolved_dimensions(1920, 1080),
            (1920, 1080)
        );
        assert_eq!(
            prefs(ExportResolution::P720).resolved_dimensions(1920, 1080),
            (1280, 720)
        );
        assert_eq!(
            prefs(ExportResolution::P2160).resolved_dimensions(3840, 2160),
            (3840, 2160)
        );
        // Portrait canvas at the 720 tier: short side 720.
        assert_eq!(
            prefs(ExportResolution::P720).resolved_dimensions(1080, 1920),
            (720, 1280)
        );
        assert_eq!(
            prefs(ExportResolution::P1080).resolved_dimensions(1080, 1920),
            (1080, 1920)
        );
        // Square.
        assert_eq!(
            prefs(ExportResolution::P720).resolved_dimensions(1080, 1080),
            (720, 720)
        );
        // Never upscale a small canvas to a bigger tier.
        assert_eq!(
            prefs(ExportResolution::P1080).resolved_dimensions(1280, 720),
            (1280, 720)
        );
        // Odd scaled results round to even (1366x768 -> 720 tier:
        // 1366*720/768 = 1280.6 -> 1280).
        assert_eq!(
            prefs(ExportResolution::P720).resolved_dimensions(1366, 768),
            (1280, 720)
        );
    }

    #[test]
    fn export_preferences_validation_and_fps_resolution() {
        assert!(ExportPreferences::default().validate().is_ok());
        let mut prefs = ExportPreferences::default();
        assert_eq!(prefs.resolved_fps(30.0), 30.0);
        prefs.fps = Some(24.0);
        assert_eq!(prefs.resolved_fps(30.0), 24.0);
        prefs.crf = 11;
        assert!(prefs.validate().is_err());
        prefs.crf = 33;
        assert!(prefs.validate().is_err());
        prefs.crf = 18;
        prefs.audio_bitrate_kbps = 16;
        assert!(prefs.validate().is_err());
        prefs.audio_bitrate_kbps = 160;
        prefs.fps = Some(0.0);
        assert!(prefs.validate().is_err());
    }

    #[test]
    fn old_project_json_without_export_settings_loads_with_defaults() {
        // Project file as written before the export-settings panel.
        let json = r#"{
            "format_version": 1,
            "name": "old",
            "media": [],
            "timelines": [{
                "id": 1, "name": "Timeline 1",
                "width": 1920, "height": 1080, "fps": 30.0,
                "tracks": []
            }],
            "active_timeline_id": 1,
            "next_id": 2
        }"#;
        let project: Project = serde_json::from_str(json).unwrap();
        assert_eq!(project.export_settings, ExportPreferences::default());
        // Default settings are skipped on save (round-trip stable).
        let saved = serde_json::to_string(&project).unwrap();
        assert!(!saved.contains("export_settings"), "{saved}");

        // Non-default settings persist and reload.
        let mut project = project;
        project.export_settings = ExportPreferences {
            resolution: ExportResolution::P720,
            fps: Some(24.0),
            crf: 24,
            encoder: ExportEncoder::Nvenc,
            audio_bitrate_kbps: 96,
            codec: ExportCodec::Hevc,
            container: ExportContainer::Mov,
            pixel_format: ExportPixelFormat::Yuv420p10le,
            subtitles: SubtitleExportMode::Both,
        };
        let saved = serde_json::to_string(&project).unwrap();
        let back: Project = serde_json::from_str(&saved).unwrap();
        assert_eq!(back.export_settings, project.export_settings);
    }
    #[test]
    fn old_project_json_without_markers_loads_and_round_trips() {
        let json = r#"{
            "format_version": 1,
            "name": "old",
            "media": [],
            "timelines": [{
                "id": 1, "name": "Timeline 1",
                "width": 1920, "height": 1080, "fps": 30.0,
                "tracks": []
            }],
            "active_timeline_id": 1,
            "next_id": 2
        }"#;
        let project: Project = serde_json::from_str(json).unwrap();
        assert!(project.timelines[0].markers.is_empty());
        let saved = serde_json::to_string(&project).unwrap();
        assert!(!saved.contains("markers"), "{saved}");

        // Markers persist; a point marker omits duration, a
        // bare marker (id+time only) loads with defaults.
        let mut project = project;
        project.timelines[0].markers.push(Marker {
            id: 7,
            time_secs: 1.25,
            duration_secs: 2.0,
            name: "章节".into(),
            color: "#33CCFF".into(),
        });
        let saved = serde_json::to_string(&project).unwrap();
        let back: Project = serde_json::from_str(&saved).unwrap();
        assert_eq!(back.timelines[0].markers, project.timelines[0].markers);
        let bare: Marker = serde_json::from_str(r#"{"id": 9, "time_secs": 3.0}"#).unwrap();
        assert_eq!(bare.duration_secs, 0.0);
        assert_eq!(bare.color, MARKER_DEFAULT_COLOR);
        assert!(bare.name.is_empty());
        // Validation: name cap and color shape.
        let mut marker = Marker::new(1, 0.0);
        marker.name = "x".repeat(MARKER_NAME_MAX_CHARS + 1);
        assert!(marker.validate().is_err());
        marker.name = "x".repeat(MARKER_NAME_MAX_CHARS);
        assert!(marker.validate().is_ok());
        marker.duration_secs = -0.5;
        assert!(marker.validate().is_err());
    }
    #[test]
    fn track_mix_fields_default_skip_and_audibility() {
        // Old JSON without mixer fields loads neutral and
        // round-trips without writing them.
        let json = r#"{"id":1,"name":"Track 1","clips":[]}"#;
        let track: Track = serde_json::from_str(json).unwrap();
        assert_eq!((track.gain, track.pan, track.solo), (1.0, 0.0, false));
        let saved = serde_json::to_string(&track).unwrap();
        assert!(
            !saved.contains("gain") && !saved.contains("solo"),
            "{saved}"
        );
        // Non-neutral values persist.
        let mut track = track;
        track.gain = 0.5;
        track.pan = -0.25;
        track.solo = true;
        let back: Track = serde_json::from_str(&serde_json::to_string(&track).unwrap()).unwrap();
        assert_eq!(back, track);
        // Validation ranges.
        assert!(validate_track_mix(0.0, -1.0).is_ok());
        assert!(validate_track_mix(TRACK_GAIN_MAX, 1.0).is_ok());
        assert!(validate_track_mix(-0.1, 0.0).is_err());
        assert!(validate_track_mix(5.0, 0.0).is_err());
        assert!(validate_track_mix(1.0, 1.5).is_err());
        assert!(validate_track_mix(f64::NAN, 0.0).is_err());
        assert!(track.validate_mix().is_ok());
        // Audibility: mute wins, solo isolates.
        let mut timeline = Timeline::new(1, "T", 1920, 1080, 30.0);
        let mut a = Track::new(2, "A");
        let mut b = Track::new(3, "B");
        timeline.tracks = vec![a.clone(), b.clone()];
        assert!(timeline.track_audible(&timeline.tracks[0]));
        b.solo = true;
        timeline.tracks[1] = b.clone();
        assert!(!timeline.track_audible(&timeline.tracks[0]));
        assert!(timeline.track_audible(&timeline.tracks[1]));
        b.muted = true;
        timeline.tracks[1] = b;
        assert!(!timeline.track_audible(&timeline.tracks[1])); // mute wins
        a.muted = true;
        timeline.tracks[0] = a;
        assert!(!timeline.any_solo() || !timeline.track_audible(&timeline.tracks[0]));
    }
}

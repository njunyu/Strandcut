//! Strandcut core: the document model and the edit-command layer.
//!
//! Layering rule (spec section 2): this crate knows nothing about FFmpeg
//! or any window/UI. The GUI shell, the CLI and (later) the JSON-RPC / MCP
//! interfaces all edit a project exclusively through [`Command`]s executed
//! by an [`Editor`], so validation, undo/redo and automation share one
//! code path from day one.
//!
//! Time representation: document/API layer uses seconds as `f64`
//! (spec section 3). JSON serialization uses serde_json's
//! `float_roundtrip` feature so saved times do not drift across
//! save/load cycles. Exact rational frame time belongs to the future
//! render layer, not to this document model.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

mod command;
pub mod diag;
pub mod effects;
mod model;
pub mod p1;
mod project_io;
pub mod registry;
pub mod subtitle;

pub use command::{
    ClipMediaRef, ClipP1State, Command, Editor, HistoryEntry, RangeClear, TrackMix, TrackShift,
};
pub use effects::{
    effect_defs, monotone_cubic, parse_cube, CubeLut, CurveSet, EffectCategory, EffectDef,
    ParamDef, CURVE_BLUE, CURVE_GREEN, CURVE_MASTER, CURVE_RED,
};
pub use model::PROJECT_FORMAT_VERSION;
pub use model::{
    even_floor_dim, validate_canvas, validate_track_mix, Clip, ClipId, ClipKind, ExportCodec,
    ExportContainer, ExportEncoder, ExportPixelFormat, ExportPreferences, ExportResolution, Marker,
    MarkerId, MediaId, MediaItem, MediaKind, Project, SubtitleExportMode, TextAlign, TextStyle,
    Timeline, TimelineId, TitleAnchor, Track, TrackId, CANVAS_MAX_DIM, CANVAS_MAX_FPS,
    CANVAS_MIN_DIM, CANVAS_MIN_FPS, EXPORT_AUDIO_KBPS_MAX, EXPORT_AUDIO_KBPS_MIN, EXPORT_CRF_MAX,
    EXPORT_CRF_MIN, MARKER_DEFAULT_COLOR, MARKER_NAME_MAX_CHARS, TRACK_GAIN_MAX,
};
pub use p1::{
    cubic_bezier_ease, effective_transition, ClipKeyframes, ClipP1, Easing, Effect, EffectKind,
    EvaluatedProps, Keyframe, KeyframeProperty, Transition, TransitionKind, BEZIER_DEFAULT_HANDLES,
    SPEED_MAX, SPEED_MIN,
};
pub use project_io::{
    canonical_project_path, is_project_path, load_project, migrate_project, save_project_atomic,
    ProjectIoError, LEGACY_PROJECT_FILE_EXTENSION, PROJECT_FILE_EXTENSION,
};
pub use subtitle::{
    parse_subtitles, serialize as serialize_subtitles, ParsedSubtitles, SubtitleCue, SubtitleFormat,
};

use std::fmt;

/// Errors returned by model lookups and command validation.
#[derive(Debug, Clone, PartialEq)]
pub enum CoreError {
    TimelineNotFound(TimelineId),
    TrackNotFound(TrackId),
    ClipNotFound(ClipId),
    MediaNotFound(MediaId),
    MarkerNotFound(MarkerId),
    /// A clip would overlap another clip on the same track.
    Overlap {
        track_id: TrackId,
        clip_id: ClipId,
    },
    /// A clip edit targeted a locked track (adaptation #13).
    /// The edit is rejected whole; nothing is mutated and no
    /// undo step is created. Unlock the track to edit it
    /// (including undoing an edit made before locking).
    TrackLocked(TrackId),
    /// Structurally invalid edit (non-positive duration, split outside
    /// the clip, negative start, ...). The string is for humans/logs;
    /// callers should match on the variant, not the message.
    Invalid(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::TimelineNotFound(id) => write!(f, "timeline {id} not found"),
            CoreError::TrackNotFound(id) => write!(f, "track {id} not found"),
            CoreError::ClipNotFound(id) => write!(f, "clip {id} not found"),
            CoreError::MediaNotFound(id) => write!(f, "media item {id} not found"),
            CoreError::MarkerNotFound(id) => write!(f, "marker {id} not found"),
            CoreError::Overlap { track_id, clip_id } => {
                write!(
                    f,
                    "clip {clip_id} would overlap another clip on track {track_id}"
                )
            }
            CoreError::TrackLocked(id) => {
                write!(f, "track {id} is locked; unlock it to edit")
            }
            CoreError::Invalid(msg) => write!(f, "invalid edit: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {}

pub type Result<T> = std::result::Result<T, CoreError>;

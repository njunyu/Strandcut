//! GUI session state and edit wiring.
//!
//! `Session` owns the core [`Editor`] plus the shell-only state
//! (project path, selection, playhead) and exposes the operations the
//! toolbar/timeline call. It has no Slint dependency: every method is
//! exercised headlessly by unit/integration tests, and the window is
//! a thin view over it (spec section 2: the engine owns edit state,
//! the window is only a view). All timeline mutations go through core
//! commands, so undo/redo covers GUI edits exactly like CLI/API edits.

use std::path::{Path, PathBuf};
use std::time::Instant;

use strandcut_core::{
    even_floor_dim, load_project, save_project_atomic, Clip, ClipId, ClipKind, ClipP1, Command,
    CurveSet, Easing, Editor, Effect, EffectKind, ExportPreferences, HistoryEntry, Keyframe,
    KeyframeProperty, Marker, MarkerId, MediaId, MediaItem, MediaKind, Project, TextStyle,
    TimelineId, TrackId, Transition, TransitionKind,
};

/// Mixer fader range in dB (GUI) <-> linear gain (model).
pub const MIXER_DB_MIN: f64 = -60.0;
pub const MIXER_DB_MAX: f64 = 12.0;

/// Linear gain to fader dB (0 gain = MIXER_DB_MIN floor).
pub fn gain_to_db(gain: f64) -> f64 {
    if gain <= 0.0 {
        MIXER_DB_MIN
    } else {
        (20.0 * gain.log10()).clamp(MIXER_DB_MIN, MIXER_DB_MAX)
    }
}

/// Fader dB to linear gain (floor = silence).
pub fn db_to_gain(db: f64) -> f64 {
    if db <= MIXER_DB_MIN {
        0.0
    } else {
        10f64.powf(db.clamp(MIXER_DB_MIN, MIXER_DB_MAX) / 20.0)
    }
}

use crate::autosave;

/// Default clip length for still images (no intrinsic duration).
pub const IMAGE_CLIP_DURATION_SECS: f64 = 5.0;

/// Default title clip length when added at the playhead.
pub const TITLE_CLIP_DURATION_SECS: f64 = 3.0;

/// Name of the dedicated title track created on first title add.
/// (Tracks are untyped lanes; a named track keeps titles visually
/// separate from media, and export collects titles from all tracks.)
pub const TITLE_TRACK_NAME: &str = "Titles";

/// Name of the dedicated subtitle track (created on first
/// subtitle add/import, below Titles, above media).
pub const SUBTITLE_TRACK_NAME: &str = "Subtitles";

/// Default subtitle cue length when added at the playhead.
pub const SUBTITLE_CLIP_DURATION_SECS: f64 = 2.0;

/// Name of the dedicated voiceover track (created at the BOTTOM
/// of the track list on first AI-TTS clip; reused afterwards).
pub const VOICEOVER_TRACK_NAME: &str = "Voiceover";

/// Dedicated separation stem tracks (created at the bottom
/// on first separation, Vocals above Accompaniment).
pub const VOCALS_TRACK_NAME: &str = "Vocals";
pub const ACCOMPANIMENT_TRACK_NAME: &str = "Accompaniment";

/// Timeline DISPLAY order (model indices, top row first): media
/// tracks pinned at the top, then Titles, Subtitles, Voiceover,
/// Vocals, Accompaniment.
/// Display-only — compositing/mixing keep model order (index 0
/// topmost), so titles still render above video even though
/// their row sits below it. Stable within each group.
pub fn display_track_order(timeline: &strandcut_core::Timeline) -> Vec<usize> {
    fn rank(name: &str) -> usize {
        match name {
            TITLE_TRACK_NAME => 1,
            SUBTITLE_TRACK_NAME => 2,
            VOICEOVER_TRACK_NAME => 3,
            VOCALS_TRACK_NAME => 4,
            ACCOMPANIMENT_TRACK_NAME => 5,
            _ => 0,
        }
    }
    let mut order: Vec<usize> = (0..timeline.tracks.len()).collect();
    order.sort_by_key(|&i| rank(&timeline.tracks[i].name));
    order
}

/// One media-library row (library pane).
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryItem {
    pub media_id: MediaId,
    pub name: String,
    pub kind: MediaKind,
    pub duration_secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// What the preview should show at the playhead: a source file and
/// the time inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewSource {
    pub clip_id: ClipId,
    pub media_id: MediaId,
    pub track_index: usize,
    pub kind: ClipKind,
    /// Clip snapshot for P1 evaluation (keyframes/effects) at
    /// the render instant.
    pub clip: Clip,
    /// Transition weight at the requested time (1.0 outside a
    /// transition window; the outgoing ghost clip and the
    /// incoming clip carry complementary weights).
    pub transition_weight: f64,
    /// Resolved path (relative media paths resolved against the
    /// project directory).
    pub path: PathBuf,
    pub source_time_secs: f64,
}

/// One playable media segment on the preview track, for the
/// playback engine (libav player / wall-clock fallback).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSegment {
    pub clip_id: ClipId,
    pub media_id: MediaId,
    pub path: PathBuf,
    pub start_secs: f64,
    pub duration_secs: f64,
    pub source_in_secs: f64,
    /// Track row index; 0 is the TOP of the compositing stack.
    pub track_index: usize,
    pub kind: ClipKind,
    /// Clip snapshot for P1 evaluation (keyframes/effects/volume).
    pub clip: Clip,
    /// Effective transition INTO this segment (adjacent previous
    /// clip on the same track), if any.
    pub transition_in: Option<Transition>,
    /// Effective transition OUT of this segment into the next
    /// clip: this segment keeps rendering (source handle, then
    /// frozen last frame / silent audio) until
    /// `render_end_secs`.
    pub transition_out: Option<Transition>,
    /// Muted track: video still composites, audio excluded from mix.
    /// Effective audibility (mute + solo isolation, core
    /// `Timeline::track_audible`): true means excluded.
    pub muted: bool,
    /// Track mixer gain (linear) and pan (-1..=1), applied
    /// in the mix on top of clip volume.
    pub gain: f64,
    pub pan: f64,
}

impl PlaybackSegment {
    pub fn end_secs(&self) -> f64 {
        self.start_secs + self.duration_secs
    }
    /// End of rendering including the outgoing transition ghost
    /// window (== end_secs without one).
    pub fn render_end_secs(&self) -> f64 {
        self.end_secs() + self.transition_out.map(|t| t.duration_secs).unwrap_or(0.0)
    }
    pub fn source_end_secs(&self) -> f64 {
        // Source span honors clip speed (integral), so a 2x
        // clip of 2s timeline ends 4s into the source.
        self.source_in_secs + self.clip.source_span_secs()
    }
    /// Video transition weight at timeline time `t` (see
    /// TransitionKind::video_weights).
    pub fn transition_weight_at(&self, t: f64) -> f64 {
        self.transition_weight(t, true)
    }

    /// Audio transition weight (crossfade fades both sides).
    pub fn transition_audio_weight_at(&self, t: f64) -> f64 {
        self.transition_weight(t, false)
    }

    fn transition_weight(&self, t: f64, video: bool) -> f64 {
        let pick = |kind: TransitionKind, progress: f64| {
            if video {
                kind.video_weights(progress)
            } else {
                kind.weights(progress)
            }
        };
        if let Some(transition) = self.transition_in {
            if t >= self.start_secs && t < self.start_secs + transition.duration_secs {
                let progress = (t - self.start_secs) / transition.duration_secs;
                return pick(transition.kind, progress).1;
            }
        }
        if let Some(transition) = self.transition_out {
            if t >= self.end_secs() && t < self.render_end_secs() {
                let progress = (t - self.end_secs()) / transition.duration_secs;
                return pick(transition.kind, progress).0;
            }
        }
        1.0
    }
}

impl PlaybackSegment {
    /// Segment from a clip snapshot (no transitions; session
    /// fills those in for real playback, tests use this).
    pub fn from_clip(clip: Clip, path: PathBuf, track_index: usize, muted: bool) -> Self {
        PlaybackSegment {
            clip_id: clip.id,
            media_id: clip.media_id.unwrap_or(0),
            path,
            start_secs: clip.start_secs,
            duration_secs: clip.duration_secs,
            source_in_secs: clip.source_in_secs,
            track_index,
            kind: clip.kind,
            clip,
            transition_in: None,
            transition_out: None,
            muted,
            gain: 1.0,
            pan: 0.0,
        }
    }
}

/// The effective transition into `clip` (core rule; see
/// `strandcut_core::p1::effective_transition`).
pub fn effective_transition_in(track_clips_sorted: &[&Clip], clip: &Clip) -> Option<Transition> {
    strandcut_core::effective_transition(track_clips_sorted, clip)
}

/// Source-monitor state (FilmCraft adaptation #2/#3): the
/// library item loaded for preview, its position and in/out
/// marks, the program (sequence) in/out marks used by
/// lift/extract, and the patch/target tracks insert and
/// overwrite edits land on. Shell state only — not saved in
/// the project file, like selection and playhead.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceState {
    pub media_id: Option<MediaId>,
    pub position_secs: f64,
    pub in_secs: Option<f64>,
    pub out_secs: Option<f64>,
    pub playing: bool,
    /// True when the Source monitor is the active monitor
    /// (last clicked / library selection); Program otherwise.
    pub source_active: bool,
    pub video_target_track: Option<TrackId>,
    pub audio_target_track: Option<TrackId>,
    pub program_in_secs: Option<f64>,
    pub program_out_secs: Option<f64>,
}

#[derive(Debug)]
pub struct Session {
    editor: Editor,
    pub project_path: Option<PathBuf>,
    pub selected_clip: Option<ClipId>,
    pub playhead_secs: f64,
    /// Source-monitor / patch / program-mark state (#2/#3).
    pub source: SourceState,
    dirty: bool,
    /// When the last edit happened; drives autosave debounce.
    last_edit: Option<Instant>,
    /// Recovery snapshot awaiting the user's accept/dismiss
    /// decision (crash journal or legacy recovery file).
    pending_recovery: Option<PathBuf>,
    /// Override for the per-user data dir (tests): journal and
    /// untitled recovery live under it.
    data_dir_override: Option<PathBuf>,
    /// Autosave quiet interval (Settings; default ~1s).
    autosave_interval: std::time::Duration,
    /// Journal ring size (Settings; default 5).
    autosave_versions: usize,
    /// Held OS file lock on the journal slot, acquired at the
    /// first autosave and released on clean shutdown. Dropping
    /// the session without shutdown (crash) leaves the lock
    /// file behind with no holder: the next session offers
    /// recovery. See autosave.rs.
    journal_lock: Option<std::fs::File>,
    /// Background snapshot writer (spawned on first autosave).
    autosave_worker: Option<autosave::AutosaveWorker>,
    /// Consecutive autosave failures; bounded auto-retry.
    autosave_failures: u32,
    /// Last opacity-slider edit (clip, when) for drag coalescing.
    last_opacity_edit: Option<(ClipId, Instant)>,
    /// Last P1 slider edit (clip, when) for drag coalescing.
    last_p1_edit: Option<(ClipId, Instant)>,
    /// Last speed-slider edit (clip, when) for drag coalescing.
    last_speed_edit: Option<(ClipId, Instant)>,
    /// Last mixer fader/pan edit (track, when) for drag
    /// coalescing.
    last_mix_edit: Option<(TrackId, Instant)>,
}

/// Export a project snapshot to MP4. Free function so the GUI can
/// run it on a background thread with a cloned project while
/// editing continues.
///
/// Default build: single-track ffmpeg concat subprocess (audio
/// included only when every exported source has an audio stream,
/// so silent recordings do not fail the concat filter).
/// `libav` build: multi-track frame-by-frame render + libav
/// encoder with progress/cancel (see strandcut-export).
pub fn export_project_mp4(
    project: &Project,
    timeline_id: TimelineId,
    media_base: &Path,
    output: &Path,
) -> Result<(), String> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    export_project_mp4_progress(
        project,
        timeline_id,
        media_base,
        output,
        &mut |_| {},
        &cancel,
    )
}

/// Like [`export_project_mp4`], with progress fraction (0..=1;
/// only the libav exporter reports it — the subprocess exporter
/// calls progress once with 1.0 at the end) and cancellation
/// (libav only; partial file is removed).
pub fn export_project_mp4_progress(
    project: &Project,
    timeline_id: TimelineId,
    media_base: &Path,
    output: &Path,
    progress: &mut dyn FnMut(f64),
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    // Resolve the project's persisted export preferences
    // (resolution tier / fps / CRF / encoder / audio bitrate)
    // against the timeline canvas.
    let canvas = project
        .timeline(timeline_id)
        .map(|t| (t.width, t.height, t.fps))
        .unwrap_or((1920, 1080, 30.0));
    let resolved =
        strandcut_export::ExportSettings::from_preferences(&project.export_settings, canvas);
    #[cfg(feature = "libav")]
    {
        let settings = resolved;
        strandcut_export::run_export_libav(
            project,
            timeline_id,
            media_base,
            output,
            &settings,
            progress,
            cancel,
        )
        .map_err(|e| e.to_string())
    }
    #[cfg(not(feature = "libav"))]
    {
        let _ = cancel;
        let segments =
            strandcut_export::flatten_timeline(project, timeline_id).map_err(|e| e.to_string())?;
        let include_audio = segments.iter().all(|segment| {
            let path = resolve_media_path(media_base, &segment.source_path);
            strandcut_media::probe_file(&path)
                .map(|info| info.has_audio)
                .unwrap_or(false)
        });
        // Subprocess exporter maps resolution tier / fps / CRF /
        // audio bitrate onto ffmpeg args; a hardware encoder in
        // the preferences is rejected explicitly by run_export
        // (the panel disables that choice in this build).
        let settings = strandcut_export::ExportSettings {
            include_audio,
            ..resolved
        };
        strandcut_export::run_export(project, timeline_id, media_base, output, &settings)
            .map_err(|e| e.to_string())?;
        progress(1.0);
        Ok(())
    }
}

/// How a media path is stored in the project file: relative to the
/// project directory when the file lives under it (portable across
/// machines/drives, spec 4.1), absolute otherwise.
pub fn stored_media_path(project_path: Option<&Path>, media_path: &Path) -> String {
    if let Some(parent) = project_path.and_then(Path::parent) {
        if let Ok(relative) = media_path.strip_prefix(parent) {
            if !relative.as_os_str().is_empty() {
                return relative.to_string_lossy().into_owned();
            }
        }
    }
    media_path.to_string_lossy().into_owned()
}

pub fn resolve_media_path(media_base: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        media_base.join(path)
    }
}

/// Clip label from a file path: file stem, falling back to the full
/// file name, then a placeholder.
pub fn clip_display_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "clip".to_string())
}

/// Ensure a chosen project path carries the `.strandcut.json`
/// extension (dialogs on Windows return whatever the user typed).
pub fn ensure_project_extension(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.to_lowercase().ends_with(".strandcut.json") {
        path.to_path_buf()
    } else if name.to_lowercase().ends_with(".scrubline.json") {
        // Pre-rename name chosen in a save dialog: write new name.
        strandcut_core::canonical_project_path(path)
    } else {
        path.with_file_name(format!("{name}.strandcut.json"))
    }
}

/// Ensure an export path ends in the container's canonical extension.
pub fn ensure_extension_for_container(
    path: &Path,
    container: strandcut_core::ExportContainer,
) -> PathBuf {
    let ext = container.extension();
    if path
        .extension()
        .map(|e| e.eq_ignore_ascii_case(ext))
        .unwrap_or(false)
    {
        path.to_path_buf()
    } else {
        path.with_extension(ext)
    }
}

/// Ensure an export path ends in `.mp4`.
pub fn ensure_mp4_extension(path: &Path) -> PathBuf {
    ensure_extension_for_container(path, strandcut_core::ExportContainer::Mp4)
}

// --- Split impl blocks (engineering batch A) ---
mod media;
mod p1;
mod playback;
mod project;
mod recovery;
mod source;
mod timeline;

#[cfg(test)]
mod session_tests;

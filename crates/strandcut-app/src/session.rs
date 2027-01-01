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

impl Session {
    fn blank(editor: Editor, project_path: Option<PathBuf>) -> Self {
        let mut session = Session {
            editor,
            project_path,
            selected_clip: None,
            playhead_secs: 0.0,
            source: SourceState::default(),
            dirty: false,
            last_edit: None,
            pending_recovery: None,
            data_dir_override: None,
            autosave_interval: autosave::AUTOSAVE_DEBOUNCE,
            autosave_versions: autosave::AUTOSAVE_KEEP_VERSIONS,
            journal_lock: None,
            autosave_worker: None,
            autosave_failures: 0,
            last_opacity_edit: None,
            last_p1_edit: None,
            last_speed_edit: None,
            last_mix_edit: None,
        };
        session.refresh_recovery();
        session
    }

    pub fn new_project(name: impl Into<String>) -> Self {
        Session::blank(Editor::new(Project::new(name)), None)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let project = load_project(path).map_err(|e| e.to_string())?;
        Ok(Session::blank(
            Editor::new(project),
            Some(path.to_path_buf()),
        ))
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_edit = Some(Instant::now());
        self.autosave_failures = 0;
    }

    /// Recovery snapshot awaiting a decision, if any.
    pub fn pending_recovery(&self) -> Option<&Path> {
        self.pending_recovery.as_deref()
    }

    /// Re-probe journal + legacy recovery and (re)compute the
    /// pending offer. No-op while dirty, while an offer is
    /// already pending, or while this session holds the journal
    /// lock (its own snapshots are not a crash). Used at
    /// construction and after the previous session shut down
    /// cleanly in the same process (New/Open replacement).
    pub fn refresh_recovery(&mut self) {
        if self.dirty || self.pending_recovery.is_some() || self.journal_lock.is_some() {
            return;
        }
        self.pending_recovery = self.detect_recovery();
    }

    /// Newest recoverable snapshot, if one should be offered:
    /// journal snapshot from a dead session and/or the legacy
    /// recovery file (compat with older builds), whichever is
    /// newer, subject to newer-than-project for saved projects.
    /// A live journal owner suppresses every offer.
    fn detect_recovery(&self) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(dir) = self.journal_dir() {
            match autosave::probe_journal(&dir) {
                autosave::JournalProbe::LiveOwner => return None,
                autosave::JournalProbe::Recovery(snapshot) => candidates.push(snapshot),
                autosave::JournalProbe::None => {}
            }
        }
        if let Some(legacy) = self.recovery_target() {
            if legacy.exists() {
                candidates.push(legacy);
            }
        }
        if let Some(project_path) = &self.project_path {
            candidates.retain(|c| autosave::file_newer_than(c, project_path));
        }
        // Newest wins; on a tie prefer the legacy path (the
        // mirror beside the project is the friendlier label).
        candidates.sort_by_key(|c| {
            let mtime = std::fs::metadata(c).and_then(|m| m.modified()).ok();
            let is_legacy = self.recovery_target().as_deref() == Some(c.as_path());
            (mtime, is_legacy)
        });
        candidates.pop()
    }

    /// Accept the pending recovery: replace the project with
    /// the recovered one and mark dirty (not yet saved to the
    /// project path). Journal + legacy stay until the next
    /// manual save clears them, so accepting then crashing
    /// again re-offers the same snapshot.
    pub fn accept_recovery(&mut self) -> Result<(), String> {
        let recovery = self
            .pending_recovery
            .clone()
            .ok_or_else(|| "no recovery pending".to_string())?;
        // Load before consuming the offer: a corrupt recovery
        // file errors explicitly but stays pending, so the
        // user can still dismiss (delete) it in this session.
        let project = autosave::load_recovery(&recovery)?;
        self.pending_recovery = None;
        self.editor = Editor::new(project);
        self.selected_clip = None;
        self.playhead_secs = 0.0;
        self.mark_dirty();
        Ok(())
    }

    /// Dismiss the pending recovery and delete the journal
    /// snapshots + legacy mirror. A failed delete (or a live
    /// journal owner) keeps the offer pending.
    pub fn dismiss_recovery(&mut self) -> Result<(), String> {
        if self.pending_recovery.is_some() {
            self.flush_autosave();
            self.clear_recovery_slots()?;
            self.pending_recovery = None;
        }
        Ok(())
    }

    /// Delete journal snapshots/meta + legacy mirror for the
    /// current identity. Refuses (explicit error) when another
    /// live session owns the journal slot.
    fn clear_recovery_slots(&mut self) -> Result<(), String> {
        if let Some(dir) = self.journal_dir() {
            if self.journal_lock.is_none() && autosave::lock_is_live(&dir) {
                return Err(autosave::JOURNAL_LOCKED_ERROR.to_string());
            }
            autosave::clear_journal(&dir)?;
        }
        if let Some(legacy) = self.recovery_target() {
            autosave::clear_recovery(&legacy)?;
        }
        Ok(())
    }

    /// Per-user data dir (test override wins), shared by the
    /// journal, untitled recovery and generated media.
    fn user_data_dir(&self) -> Option<PathBuf> {
        match &self.data_dir_override {
            Some(dir) => Some(dir.clone()),
            None => autosave::user_data_dir(),
        }
    }

    fn untitled_recovery(&self) -> Option<PathBuf> {
        let data_dir = self.user_data_dir()?;
        Some(autosave::untitled_recovery_path(&data_dir))
    }

    /// Legacy recovery mirror target: beside the project file,
    /// or the untitled slot in the user data dir.
    pub fn recovery_target(&self) -> Option<PathBuf> {
        match &self.project_path {
            Some(path) => Some(autosave::recovery_path_for(path)),
            None => self.untitled_recovery(),
        }
    }

    /// Crash-journal slot directory for this session's project
    /// identity (None when no user data dir is determinable;
    /// autosave then falls back to the legacy mirror only).
    pub fn journal_dir(&self) -> Option<PathBuf> {
        self.user_data_dir()
            .map(|dir| autosave::journal_dir_for(&dir, self.project_path.as_deref()))
    }

    /// Test hook: point the data dir at a temp dir and
    /// re-check for a pending recovery there.
    pub fn set_data_dir_override(&mut self, dir: PathBuf) {
        self.flush_autosave();
        self.release_journal_lock();
        self.data_dir_override = Some(dir);
        if !self.dirty {
            self.pending_recovery = None;
            self.refresh_recovery();
        }
    }

    /// Autosave settings (Settings > General, persisted in
    /// preferences.txt by the shell): quiet interval in
    /// seconds (1..=3600) and journal versions kept (1..=50).
    /// Shrinking the ring prunes on the worker immediately.
    pub fn set_autosave_config(&mut self, interval_secs: u64, versions: usize) {
        self.autosave_interval = std::time::Duration::from_secs(interval_secs.clamp(1, 3600));
        self.autosave_versions = versions.clamp(1, 50);
        if let Some(dir) = self.journal_dir() {
            if dir.exists() {
                let worker = self
                    .autosave_worker
                    .get_or_insert_with(autosave::AutosaveWorker::spawn);
                let _ = worker.queue_prune(dir, self.autosave_versions);
            }
        }
    }

    /// Current (interval seconds, versions kept).
    pub fn autosave_config(&self) -> (u64, usize) {
        (self.autosave_interval.as_secs(), self.autosave_versions)
    }

    fn release_journal_lock(&mut self) {
        if let (Some(lock), Some(dir)) = (self.journal_lock.take(), self.journal_dir()) {
            autosave::release_session_lock(&dir, lock);
        }
    }

    /// Queue an autosave snapshot if dirty and the quiet
    /// interval has elapsed. Returns true when a snapshot was
    /// queued on the worker thread (completion arrives via
    /// [`Session::poll_autosave_result`]); serialization + IO
    /// never block the caller. While a recovery offer is
    /// pending nothing is written, so the offered snapshot
    /// cannot be overwritten before the user decides.
    /// `now` is injectable for tests.
    pub fn autosave_if_due(&mut self, now: Instant) -> Result<bool, String> {
        if !self.dirty || self.pending_recovery.is_some() {
            return Ok(false);
        }
        let Some(last_edit) = self.last_edit else {
            return Ok(false);
        };
        if now.duration_since(last_edit) < self.autosave_interval {
            return Ok(false);
        }
        let journal_dir = self.journal_dir();
        let legacy_target = self.recovery_target();
        if journal_dir.is_none() && legacy_target.is_none() {
            return Ok(false);
        }
        // First autosave claims the journal slot. A live owner
        // is an explicit error, reported once per edit (the
        // debounce timestamp is consumed so the GUI timer does
        // not spam it; the next edit retries).
        if let Some(dir) = &journal_dir {
            if self.journal_lock.is_none() {
                match autosave::acquire_session_lock(dir) {
                    Ok(lock) => self.journal_lock = Some(lock),
                    Err(error) => {
                        self.last_edit = None;
                        return Err(error);
                    }
                }
            }
        }
        let worker = self
            .autosave_worker
            .get_or_insert_with(autosave::AutosaveWorker::spawn);
        worker.queue_snapshot(
            self.editor.project.clone(),
            journal_dir,
            legacy_target,
            self.autosave_versions,
            self.project_path.clone(),
        )?;
        // Stay dirty (project file itself is not saved), but do
        // not rewrite until the next edit.
        self.last_edit = None;
        Ok(true)
    }

    fn note_autosave_results(
        &mut self,
        results: Vec<Result<PathBuf, String>>,
    ) -> Option<Result<PathBuf, String>> {
        let mut last = None;
        for result in results {
            match &result {
                Ok(_) => self.autosave_failures = 0,
                Err(_) => {
                    self.autosave_failures += 1;
                    // Bounded auto-retry (transient sync-client /
                    // antivirus locks): re-arm the debounce up
                    // to 3 times, then wait for the next edit.
                    if self.autosave_failures <= 3
                        && self.dirty
                        && self.pending_recovery.is_none()
                        && self.last_edit.is_none()
                    {
                        self.last_edit = Some(Instant::now());
                    }
                }
            }
            last = Some(result);
        }
        last
    }

    /// Latest finished autosave result, if any (GUI timer
    /// polls this for the status line).
    pub fn poll_autosave_result(&mut self) -> Option<Result<PathBuf, String>> {
        let results = self.autosave_worker.as_ref()?.poll();
        self.note_autosave_results(results)
    }

    /// Wait for queued autosave work to finish (manual save,
    /// dismiss, clean shutdown, tests) so a late snapshot can
    /// never resurrect a cleared recovery. Returns the latest
    /// snapshot result, if any was queued.
    pub fn flush_autosave(&mut self) -> Option<Result<PathBuf, String>> {
        let results = self.autosave_worker.as_ref()?.flush();
        self.note_autosave_results(results)
    }

    /// Clean-exit cleanup: flush the worker, then either clear
    /// journal + legacy (saved, or dirty work the user chose
    /// to discard) or, when a recovery offer is still
    /// undecided, mark the journal `pending` so the next start
    /// re-offers it. Releases and removes the session lock.
    /// Idempotent; the session stays usable afterwards (a
    /// later edit re-claims the slot).
    pub fn shutdown_clean(&mut self) {
        self.flush_autosave();
        if self.pending_recovery.is_some() {
            if let Some(dir) = self.journal_dir() {
                if autosave::newest_snapshot(&dir).is_some() {
                    let _ =
                        autosave::write_journal_meta(&dir, "pending", self.project_path.as_deref());
                }
            }
        } else {
            // Best-effort: a live other owner keeps its journal;
            // our own leftovers are cleared. Failures here must
            // not block exit — worst case the next start offers
            // a recovery the user can discard.
            let _ = self.clear_recovery_slots();
        }
        self.release_journal_lock();
    }

    pub fn project(&self) -> &Project {
        &self.editor.project
    }

    /// Set the active timeline's canvas (export/preview size and
    /// frame rate) through the command layer: one undo step,
    /// validated (even dims, bounded range), marks dirty so
    /// autosave picks it up. Returns false when unchanged.
    /// Title position/font-size semantics are canvas-relative
    /// (font size in canvas pixels, anchor bands), so a canvas
    /// change does not reinterpret existing titles.
    pub fn set_canvas(&mut self, width: u32, height: u32, fps: f64) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let old = self.canvas();
        if old == (width, height, fps) {
            return Ok(false);
        }
        self.editor
            .execute(Command::SetCanvas {
                timeline_id,
                old,
                new: (width, height, fps),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Toggle a track's visible (eye) or muted (speaker) switch
    /// from the track header, as one undoable command.
    pub fn toggle_track_flag(&mut self, track_index: usize, visible: bool) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.visible, track.muted);
        let new = if visible {
            (!old.0, old.1)
        } else {
            (old.0, !old.1)
        };
        let track_id = track.id;
        self.editor
            .execute(Command::SetTrackFlags {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Match the canvas to the first video item in the media
    /// library (resolution + frame rate, probed fresh so fps is
    /// available even though the library stores only size).
    /// Odd source dimensions floor to even. One undo step via
    /// [`Session::set_canvas`].
    pub fn match_canvas_to_first_media(&mut self) -> Result<(u32, u32, f64), String> {
        let media = self
            .editor
            .project
            .media
            .iter()
            .find(|m| m.kind == MediaKind::Video)
            .ok_or_else(|| "no video in the media library to match".to_string())?
            .clone();
        let path = resolve_media_path(&self.media_base(), &media.path);
        let info = strandcut_media::probe_file(&path).map_err(|e| e.to_string())?;
        let width = info
            .width
            .or(media.width)
            .ok_or_else(|| format!("{} has no video size", media.path))?;
        let height = info
            .height
            .or(media.height)
            .ok_or_else(|| format!("{} has no video size", media.path))?;
        let fps = info.fps.unwrap_or_else(|| self.canvas().2);
        let canvas = (even_floor_dim(width), even_floor_dim(height), fps);
        self.set_canvas(canvas.0, canvas.1, canvas.2)?;
        Ok(canvas)
    }

    /// Last-used export settings (persisted in the project file).
    pub fn export_preferences(&self) -> ExportPreferences {
        self.editor.project.export_settings.clone()
    }

    /// Store export settings in the project (marks dirty so the
    /// next save/autosave persists them; not an undoable edit —
    /// settings, not timeline content). Returns false when
    /// unchanged.
    pub fn set_export_preferences(&mut self, prefs: ExportPreferences) -> Result<bool, String> {
        prefs.validate().map_err(|e| e.to_string())?;
        if self.editor.project.export_settings == prefs {
            return Ok(false);
        }
        self.editor.project.export_settings = prefs;
        self.mark_dirty();
        Ok(true)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn can_undo(&self) -> bool {
        self.editor.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.editor.can_redo()
    }

    pub fn timeline_id(&self) -> Result<TimelineId, String> {
        self.editor
            .project
            .active_timeline_id
            .ok_or_else(|| "project has no active timeline".to_string())
    }

    pub fn duration_secs(&self) -> f64 {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.duration_secs())
            .unwrap_or(0.0)
    }

    pub fn fps(&self) -> f64 {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.fps)
            .unwrap_or(30.0)
    }

    /// Directory relative media paths resolve against.
    pub fn media_base(&self) -> PathBuf {
        self.project_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Where local-AI generated files (TTS voiceover, denoised /
    /// matted replacements) should be written so they land on the
    /// timeline via [`Session::add_voiceover_clip`] /
    /// [`Session::replace_selected_media`]:
    ///
    /// - saved project: `<stem>.strandcut-media` NEXT TO the
    ///   project file, where `<stem>` is the file name without
    ///   the `.strandcut.json` suffix (`demo.strandcut.json` ->
    ///   `demo.strandcut-media/`; other names lose only their
    ///   final extension). Beside the project means the stored
    ///   media path stays relative and the folder travels with
    ///   the project.
    /// - unsaved project: `generated/` inside the per-user data
    ///   dir (same dir as untitled recovery, honoring
    ///   `set_data_dir_override`); if no data dir can be
    ///   determined from the environment, a `strandcut-generated`
    ///   folder in the system temp dir.
    ///
    /// Only computes the path — it does NOT create the directory;
    /// the writer must `create_dir_all` it before writing.
    pub fn generated_media_dir(&self) -> PathBuf {
        match &self.project_path {
            Some(project_path) => {
                let file_name = project_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let stem = file_name
                    .strip_suffix(".strandcut.json")
                    .or_else(|| file_name.strip_suffix(".scrubline.json"))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| clip_display_name(project_path));
                let parent = project_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                parent.join(format!("{stem}.strandcut-media"))
            }
            None => match self.user_data_dir() {
                Some(data_dir) => data_dir.join("generated"),
                None => std::env::temp_dir().join("strandcut-generated"),
            },
        }
    }

    pub fn save(&mut self) -> Result<PathBuf, String> {
        let old_path = self
            .project_path
            .clone()
            .ok_or_else(|| "project has no path yet; use Save As".to_string())?;
        // A queued snapshot must land before the clear below,
        // or it would resurrect the recovery after the save.
        self.flush_autosave();
        // Pre-rename `.scrubline.json` projects save under the new
        // `.strandcut.json` name; the old file is left in place.
        let path = strandcut_core::canonical_project_path(&old_path);
        save_project_atomic(&self.editor.project, &path).map_err(|e| e.to_string())?;
        let renamed = path != old_path;
        if renamed {
            // Journal slot is keyed by path: clear + release
            // the old slot before switching identity.
            let _ = self.clear_recovery_slots();
            self.release_journal_lock();
            self.project_path = Some(path.clone());
        }
        self.dirty = false;
        self.last_edit = None;
        self.pending_recovery = None;
        // Manual save supersedes journal + legacy (both names).
        let _ = autosave::clear_recovery(&autosave::recovery_path_for(&old_path));
        let _ = self.clear_recovery_slots();
        Ok(path)
    }

    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        self.flush_autosave();
        save_project_atomic(&self.editor.project, path).map_err(|e| e.to_string())?;
        // Clear recovery slots for the old identity (untitled
        // slot or previous path), then switch and clear the
        // new path's slots (this save supersedes them).
        let old_journal = self.journal_dir();
        let _ = self.clear_recovery_slots();
        self.project_path = Some(path.to_path_buf());
        if self.journal_dir() != old_journal {
            self.release_journal_lock_for(old_journal);
        }
        let _ = self.clear_recovery_slots();
        self.dirty = false;
        self.last_edit = None;
        self.pending_recovery = None;
        Ok(())
    }

    fn release_journal_lock_for(&mut self, dir: Option<PathBuf>) {
        if let (Some(lock), Some(dir)) = (self.journal_lock.take(), dir) {
            autosave::release_session_lock(&dir, lock);
        }
    }

    /// Import one media file: probe it, add it to the media library
    /// and append a clip at the end of the first track. The clip add
    /// is a core command (undoable). The media-library entry itself
    /// is not yet a command in core, so undoing the import removes
    /// the clip but leaves the library entry — noted as a P0 TODO in
    /// the README.
    pub fn import_media(&mut self, path: &Path) -> Result<ClipId, String> {
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        let media_id = self.add_media_item(path, &info);
        self.append_media_clip(media_id)
    }

    /// Register a probed file in the media library (path stored
    /// relative to the project dir when under it). Library entry
    /// creation is not a core command (known limitation, same as
    /// track creation): undoing the clip edit that follows leaves
    /// the entry behind.
    fn add_media_item(&mut self, path: &Path, info: &strandcut_media::MediaInfo) -> MediaId {
        let media_id = self.editor.project.alloc_id();
        self.editor.project.media.push(MediaItem {
            id: media_id,
            path: stored_media_path(self.project_path.as_deref(), path),
            kind: info.kind,
            duration_secs: info.duration_secs,
            width: info.width,
            height: info.height,
        });
        media_id
    }

    /// Media-library rows for the library pane: id, display
    /// name, kind and probed duration/dimensions, in import
    /// order.
    pub fn library_items(&self) -> Vec<LibraryItem> {
        self.editor
            .project
            .media
            .iter()
            .map(|media| LibraryItem {
                media_id: media.id,
                name: clip_display_name(Path::new(&media.path)),
                kind: media.kind,
                duration_secs: media.duration_secs,
                width: media.width,
                height: media.height,
            })
            .collect()
    }

    /// Append a clip for an existing library item at the end of
    /// the first non-title track (library-pane click). Undoable
    /// like every timeline edit.
    pub fn append_media_clip(&mut self, media_id: MediaId) -> Result<ClipId, String> {
        let media = self
            .editor
            .project
            .media_item(media_id)
            .map_err(|e| e.to_string())?
            .clone();
        let timeline_id = self.timeline_id()?;
        let (track_id, start_secs) = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            // Media goes on the first non-title track (the Titles
            // track, when present, sits on top).
            let track = timeline
                .tracks
                .iter()
                .find(|t| {
                    t.name != TITLE_TRACK_NAME
                        && t.name != SUBTITLE_TRACK_NAME
                        && t.name != VOICEOVER_TRACK_NAME
                })
                .or_else(|| timeline.tracks.first())
                .ok_or_else(|| "timeline has no tracks".to_string())?;
            let end = track.clips.iter().map(|c| c.end_secs()).fold(0.0, f64::max);
            (track.id, end)
        };
        let duration_secs = match media.kind {
            MediaKind::Image => IMAGE_CLIP_DURATION_SECS,
            _ => media
                .duration_secs
                .filter(|d| *d > 0.0)
                .ok_or_else(|| format!("could not determine duration of {}", media.path))?,
        };
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: match media.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            },
            media_id: Some(media_id),
            name: clip_display_name(Path::new(&media.path)),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        let timeline_was_empty = self
            .editor
            .project
            .timeline(timeline_id)
            .map(|tl| tl.tracks.iter().all(|t| t.clips.is_empty()))
            .unwrap_or(false);
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        // Auto-match canvas dimensions on the very first visual
        // clip added to an empty timeline so vertical footage
        // fills the preview without black bars.
        if timeline_was_empty && matches!(media.kind, MediaKind::Video | MediaKind::Image) {
            if let (Some(w), Some(h)) = (media.width, media.height) {
                if w > 0 && h > 0 {
                    let (old_w, old_h, fps) = self.canvas();
                    if old_w != w || old_h != h {
                        let _ = self.set_canvas(w, h, fps);
                    }
                }
            }
        }
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Clip containing `time_secs` on track row `track_index`
    /// (half-open interval, so a boundary belongs to the right clip).
    pub fn clip_at(&self, track_index: usize, time_secs: f64) -> Option<ClipId> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let track = timeline.tracks.get(track_index)?;
        track
            .clips
            .iter()
            .find(|c| time_secs >= c.start_secs && time_secs < c.end_secs())
            .map(|c| c.id)
    }

    pub fn selected_clip(&self) -> Option<(TrackId, Clip)> {
        let clip_id = self.selected_clip?;
        let timeline = self.editor.project.active_timeline().ok()?;
        let (track_id, clip) = timeline.find_clip(clip_id).ok()?;
        Some((track_id, clip.clone()))
    }

    /// Text of the selected clip (title/subtitle), if it has any.
    /// The TTS flow reads the selected cue/title text from here.
    pub fn selected_clip_text(&self) -> Option<String> {
        self.selected_clip().and_then(|(_, clip)| clip.text)
    }

    /// Selected clip snapshot plus its source file as an absolute
    /// path (relative stored paths resolved against the project
    /// dir, then made absolute without touching the filesystem,
    /// so a missing source still yields its would-be location).
    /// `None` when nothing is selected, the clip has no media
    /// (title/subtitle), or its media entry is gone. The AI
    /// denoise / background-removal flows read source_in /
    /// duration / speed off the clip snapshot.
    pub fn selected_media_info(&self) -> Option<(Clip, PathBuf)> {
        let (_, clip) = self.selected_clip()?;
        let path = self.media_path(clip.media_id?)?;
        let path = std::path::absolute(&path).unwrap_or(path);
        Some((clip, path))
    }

    /// Land a generated voiceover file (local-AI TTS wav) on the
    /// timeline at `at_secs`: probe it, register it in the media
    /// library, and `AddClip` an audio clip on the "Voiceover"
    /// track (created at the BOTTOM of the track list on first
    /// use, reused afterwards; track creation itself is not a
    /// core command, same known limitation as Titles). The new
    /// clip becomes the selection. One undo step for the clip.
    ///
    /// Overlap with an existing voiceover clip is an error and
    /// nothing is moved or shifted to make room — the caller
    /// picks another position. `name` labels the clip; empty
    /// falls back to the file stem.
    pub fn add_voiceover_clip(
        &mut self,
        path: &Path,
        at_secs: f64,
        name: &str,
    ) -> Result<ClipId, String> {
        if !at_secs.is_finite() || at_secs < 0.0 {
            return Err(format!(
                "voiceover position {at_secs} must be finite and >= 0"
            ));
        }
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        if !info.has_audio {
            return Err(format!("{} has no audio stream", path.display()));
        }
        let duration_secs = info
            .duration_secs
            .filter(|d| *d > 0.0)
            .ok_or_else(|| format!("could not determine duration of {}", path.display()))?;
        let timeline_id = self.timeline_id()?;
        // Overlap pre-check against the existing Voiceover track
        // (if any) BEFORE registering media / creating anything,
        // so a rejected placement leaves no orphan library entry;
        // the AddClip command below still validates for real.
        {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if let Some(track) = timeline
                .tracks
                .iter()
                .find(|t| t.name == VOICEOVER_TRACK_NAME)
            {
                let end_secs = at_secs + duration_secs;
                if let Some(other) = track
                    .clips
                    .iter()
                    .find(|c| at_secs < c.end_secs() && c.start_secs < end_secs)
                {
                    return Err(format!(
                        "voiceover at {at_secs:.2}s would overlap clip {} \
                         ({:.2}..{:.2}s) on the {VOICEOVER_TRACK_NAME} track",
                        other.id,
                        other.start_secs,
                        other.end_secs()
                    ));
                }
            }
        }
        let media_id = self.add_media_item(path, &info);
        // Bottom of the track list = end of `tracks`.
        let track_id = self.ensure_named_track(VOICEOVER_TRACK_NAME, usize::MAX)?;
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Audio,
            media_id: Some(media_id),
            name: if name.trim().is_empty() {
                clip_display_name(path)
            } else {
                name.to_string()
            },
            start_secs: at_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Land separated vocals/accompaniment wavs (local-AI
    /// separation) on their own tracks aligned to the
    /// original clip: same start/duration, inheriting its
    /// speed and volume (static + keyframed) so retimed
    /// clips stay in sync; optionally mute the original
    /// (volume 0, volume keyframes cleared, clip kept).
    /// One undo step for the whole landing; the vocals clip
    /// becomes the selection. Stem-track overlap with an
    /// existing clip is an explicit error before anything
    /// mutates. `vocals_suffix`/`accompaniment_suffix` are
    /// the localized clip-name suffixes. Mirrors the MCP
    /// `add_separated_clips` semantics.
    pub fn add_separated_clips(
        &mut self,
        original_clip_id: ClipId,
        vocals_path: &Path,
        accompaniment_path: &Path,
        mute_original: bool,
        vocals_suffix: &str,
        accompaniment_suffix: &str,
    ) -> Result<(ClipId, ClipId), String> {
        let timeline_id = self.timeline_id()?;
        let original = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .find_clip(original_clip_id)
                .map(|(_, clip)| clip.clone())
                .map_err(|e| e.to_string())?
        };
        for (path, track_name) in [
            (vocals_path, VOCALS_TRACK_NAME),
            (accompaniment_path, ACCOMPANIMENT_TRACK_NAME),
        ] {
            let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
            if !info.has_audio {
                return Err(format!("{} has no audio stream", path.display()));
            }
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if let Some(track) = timeline.tracks.iter().find(|t| t.name == track_name) {
                if let Some(other) = track.clips.iter().find(|c| {
                    original.start_secs < c.end_secs() && c.start_secs < original.end_secs()
                }) {
                    return Err(format!(
                        "separation of clip {original_clip_id} ({:.2}..{:.2}s) would overlap clip {} ({:.2}..{:.2}s) on the {track_name} track; move or delete that clip first",
                        original.start_secs,
                        original.end_secs(),
                        other.id,
                        other.start_secs,
                        other.end_secs()
                    ));
                }
            }
        }
        let vocals_info = strandcut_media::probe_file(vocals_path).map_err(|e| e.to_string())?;
        let acc_info =
            strandcut_media::probe_file(accompaniment_path).map_err(|e| e.to_string())?;
        let vocals_media = self.add_media_item(vocals_path, &vocals_info);
        let acc_media = self.add_media_item(accompaniment_path, &acc_info);
        // Accompaniment at the very bottom, Vocals above it.
        let acc_track = self.ensure_named_track(ACCOMPANIMENT_TRACK_NAME, usize::MAX)?;
        let vocals_index = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .tracks
                .iter()
                .position(|t| t.id == acc_track)
                .unwrap_or(timeline.tracks.len())
        };
        let vocals_track = self.ensure_named_track(VOCALS_TRACK_NAME, vocals_index)?;
        let stem_p1 = |original: &Clip| {
            let mut p1 = strandcut_core::ClipP1::default();
            p1.volume = original.p1.volume;
            p1.speed = original.p1.speed;
            p1.keyframes.volume = original.p1.keyframes.volume.clone();
            p1.keyframes.speed = original.p1.keyframes.speed.clone();
            p1
        };
        let vocals_id = self.editor.project.alloc_id();
        let acc_id = self.editor.project.alloc_id();
        let stem_clip = |id, media_id, suffix: &str| Clip {
            id,
            kind: ClipKind::Audio,
            media_id: Some(media_id),
            name: format!("{} {suffix}", original.name),
            start_secs: original.start_secs,
            duration_secs: original.duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: stem_p1(&original),
        };
        let mut commands = vec![
            Command::AddClip {
                timeline_id,
                track_id: vocals_track,
                clip: stem_clip(vocals_id, vocals_media, vocals_suffix),
            },
            Command::AddClip {
                timeline_id,
                track_id: acc_track,
                clip: stem_clip(acc_id, acc_media, accompaniment_suffix),
            },
        ];
        if mute_original {
            let mut muted = original.p1.clone();
            muted.volume = 0.0;
            muted.keyframes.volume.clear();
            if muted != original.p1 {
                commands.push(Command::UpdateClipP1 {
                    timeline_id,
                    clip_id: original_clip_id,
                    old: original.p1.clone(),
                    new: muted,
                });
            }
        }
        self.editor
            .execute_batch(commands)
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(vocals_id);
        self.mark_dirty();
        Ok((vocals_id, acc_id))
    }

    /// Replace the selected media clip's source with a generated
    /// file (local-AI denoise / background removal): probe the
    /// new file, register it in the library, and swap the clip's
    /// (media_id, name, source_in) via `Command::SwapClipMedia`
    /// as ONE undo step — undo restores the original source, and
    /// the original file/library entry are never touched. Clip
    /// start, duration, kind, speed and the whole P1 state are
    /// unchanged; the clip keeps its name replaced by the new
    /// file's stem. `reset_source_in` starts the new source at
    /// 0 (generated file already trimmed to the clip span);
    /// otherwise the clip's current source_in carries over
    /// (generated file is a full-length replacement).
    ///
    /// Errors when nothing is selected or the selected clip is
    /// a title/subtitle (no media source to replace).
    pub fn replace_selected_media(
        &mut self,
        path: &Path,
        reset_source_in: bool,
    ) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
            return Err("selected clip is a title/subtitle and has no media to replace".into());
        }
        let info = strandcut_media::probe_file(path).map_err(|e| e.to_string())?;
        let media_id = self.add_media_item(path, &info);
        let new_source_in = if reset_source_in {
            0.0
        } else {
            clip.source_in_secs
        };
        self.editor
            .execute(Command::SwapClipMedia {
                timeline_id,
                clip_id: clip.id,
                old: (clip.media_id, clip.name.clone(), clip.source_in_secs),
                new: (Some(media_id), clip_display_name(path), new_source_in),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Preview source at the playhead: the topmost visible track's
    /// media clip under the playhead. (P0 single-track preview; the
    /// production renderer composites all tracks, spec 4.6/5.)
    pub fn preview_source_at(&self, time_secs: f64) -> Option<PreviewSource> {
        let project = &self.editor.project;
        let timeline = project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind != ClipKind::Text
                    && c.kind != ClipKind::Subtitle
                    && time_secs >= c.start_secs
                    && time_secs < c.end_secs()
            }) {
                let media_id = clip.media_id?;
                let media = project.media_item(media_id).ok()?;
                let path = resolve_media_path(&self.media_base(), &media.path);
                return Some(PreviewSource {
                    clip_id: clip.id,
                    media_id,
                    track_index: timeline
                        .tracks
                        .iter()
                        .position(|t| t.id == track.id)
                        .unwrap_or(0),
                    kind: clip.kind,
                    clip: clip.clone(),
                    transition_weight: 1.0,
                    path,
                    source_time_secs: if clip.kind == ClipKind::Image {
                        0.0
                    } else {
                        clip.source_time_at(time_secs)
                    },
                });
            }
        }
        None
    }

    /// All media-library items with resolved paths and probed
    /// dimensions (proxy manager input: it decides by size which
    /// ones need proxies). Export never uses proxy paths; this
    /// is only for preview/playback resolution in the GUI.
    pub fn media_items(&self) -> Vec<(MediaId, PathBuf, Option<u32>, Option<u32>)> {
        let media_base = self.media_base();
        self.editor
            .project
            .media
            .iter()
            .map(|media| {
                (
                    media.id,
                    resolve_media_path(&media_base, &media.path),
                    media.width,
                    media.height,
                )
            })
            .collect()
    }

    /// Resolved original path for one media item, if present.
    pub fn media_path(&self, media_id: MediaId) -> Option<PathBuf> {
        let media = self.editor.project.media_item(media_id).ok()?;
        Some(resolve_media_path(&self.media_base(), &media.path))
    }

    /// All media clips on visible tracks (multi-track playback /
    /// compositing input), bottom-to-top compositing order is
    /// reverse track_index. Titles are excluded (Slint overlay in
    /// preview; burned in on export). Paths are originals; the GUI
    /// resolves proxies before handing segments to the player.
    pub fn playback_segments(&self) -> Vec<PlaybackSegment> {
        let project = &self.editor.project;
        let Ok(timeline) = project.active_timeline() else {
            return Vec::new();
        };
        let media_base = self.media_base();
        let mut segments = Vec::new();
        for (track_index, track) in timeline.tracks.iter().enumerate() {
            if !track.visible {
                continue;
            }
            let sorted = track.clips_sorted();
            for clip in &sorted {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    continue;
                }
                let Some(media_id) = clip.media_id else {
                    continue;
                };
                let Ok(media) = project.media_item(media_id) else {
                    continue;
                };
                // Outgoing transition: the NEXT clip's effective
                // transition-in makes this segment render into
                // the ghost window past its end.
                let transition_out = sorted
                    .iter()
                    .find(|next| {
                        next.id != clip.id && (next.start_secs - clip.end_secs()).abs() <= 0.001
                    })
                    .and_then(|next| effective_transition_in(&sorted, next));
                segments.push(PlaybackSegment {
                    clip_id: clip.id,
                    media_id,
                    path: resolve_media_path(&media_base, &media.path),
                    start_secs: clip.start_secs,
                    duration_secs: clip.duration_secs,
                    source_in_secs: clip.source_in_secs,
                    track_index,
                    kind: clip.kind,
                    clip: (*clip).clone(),
                    transition_in: effective_transition_in(&sorted, clip),
                    transition_out,
                    muted: !timeline.track_audible(track),
                    gain: track.gain,
                    pan: track.pan,
                });
            }
        }
        segments.sort_by(|a, b| {
            a.start_secs
                .total_cmp(&b.start_secs)
                .then(a.track_index.cmp(&b.track_index))
        });
        segments
    }

    /// Every visible track's media clip under `time_secs`, in
    /// BOTTOM-to-TOP compositing order (highest track_index first),
    /// for the multi-track scrub preview.
    pub fn preview_sources_at(&self, time_secs: f64) -> Vec<PreviewSource> {
        let project = &self.editor.project;
        let Ok(timeline) = project.active_timeline() else {
            return Vec::new();
        };
        let mut sources = Vec::new();
        for (track_index, track) in timeline.tracks.iter().enumerate().rev() {
            if !track.visible {
                continue;
            }
            let sorted = track.clips_sorted();
            // Clips rendering at this instant on this track: the
            // clip under the playhead plus, inside a transition
            // window, the outgoing ghost clip (rendered from its
            // source handle, clamped to the media end = freeze).
            let mut track_sources: Vec<PreviewSource> = Vec::new();
            for clip in &sorted {
                if clip.kind == ClipKind::Text || clip.kind == ClipKind::Subtitle {
                    continue;
                }
                let transition_in = effective_transition_in(&sorted, clip);
                let in_window = transition_in
                    .map(|t| {
                        time_secs >= clip.start_secs
                            && time_secs < clip.start_secs + t.duration_secs
                    })
                    .unwrap_or(false);
                // Incoming / normal clip under the playhead.
                if time_secs >= clip.start_secs && time_secs < clip.end_secs() {
                    if let Some(source) = self.preview_source_for(
                        project,
                        track_index,
                        clip,
                        time_secs,
                        transition_in
                            .filter(|_| in_window)
                            .map(|t| {
                                t.kind
                                    .video_weights((time_secs - clip.start_secs) / t.duration_secs)
                                    .1
                            })
                            .unwrap_or(1.0),
                    ) {
                        track_sources.push(source);
                    }
                }
                // Outgoing ghost: this clip ended at the seam and
                // the next clip's transition window is running.
                if time_secs >= clip.end_secs() {
                    if let Some(next) = sorted.iter().find(|next| {
                        next.id != clip.id && (next.start_secs - clip.end_secs()).abs() <= 0.001
                    }) {
                        if let Some(transition) = effective_transition_in(&sorted, next) {
                            if time_secs < next.start_secs + transition.duration_secs {
                                let progress =
                                    (time_secs - next.start_secs) / transition.duration_secs;
                                if let Some(source) = self.preview_source_for(
                                    project,
                                    track_index,
                                    clip,
                                    time_secs,
                                    transition.kind.video_weights(progress).0,
                                ) {
                                    // Ghost renders BELOW the
                                    // incoming clip on the same
                                    // track.
                                    track_sources.insert(0, source);
                                }
                            }
                        }
                    }
                }
            }
            sources.extend(track_sources);
        }
        sources
    }

    fn preview_source_for(
        &self,
        project: &Project,
        track_index: usize,
        clip: &Clip,
        time_secs: f64,
        transition_weight: f64,
    ) -> Option<PreviewSource> {
        let media_id = clip.media_id?;
        let media = project.media_item(media_id).ok()?;
        let mut source_time_secs = if clip.kind == ClipKind::Image {
            0.0
        } else {
            clip.source_time_at(time_secs)
        };
        // Freeze at the media end when a transition handle runs
        // past the source (or the clip itself overruns it).
        if let Some(duration) = media.duration_secs {
            if duration > 0.0 {
                source_time_secs = source_time_secs.min((duration - 0.001).max(0.0));
            }
        }
        Some(PreviewSource {
            clip_id: clip.id,
            media_id,
            track_index,
            kind: clip.kind,
            clip: clip.clone(),
            transition_weight,
            path: resolve_media_path(&self.media_base(), &media.path),
            source_time_secs: source_time_secs.max(0.0),
        })
    }

    /// Timeline canvas (width, height, fps); default 1920x1080@30.
    pub fn canvas(&self) -> (u32, u32, f64) {
        self.editor
            .project
            .active_timeline()
            .map(|t| (t.width, t.height, t.fps))
            .unwrap_or((1920, 1080, 30.0))
    }

    /// Set the selected clip's compositing opacity (one undo
    /// step; no-op when unchanged so slider drags that return to
    /// the start do not dirty the project).
    pub fn set_selected_opacity(&mut self, opacity: f64) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let opacity = opacity.clamp(0.0, 1.0);
        if (opacity - clip.opacity).abs() < 1e-9 {
            return Ok(false);
        }
        // Slider drag: coalesce rapid edits on the same clip
        // into the existing undo step (live preview, one undo).
        let now = Instant::now();
        let coalesce = self
            .last_opacity_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_set_opacity(timeline_id, clip.id, opacity)
        {
            self.last_opacity_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_opacity_edit = Some((clip.id, now));
        self.editor
            .execute(Command::SetOpacity {
                timeline_id,
                clip_id: clip.id,
                old_opacity: clip.opacity,
                new_opacity: opacity,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Replace the selected clip's P1 state through the command
    /// layer (one undo step; rapid slider edits on the same clip
    /// coalesce into the existing step, like the opacity slider).
    /// No-op when unchanged.
    fn update_selected_p1(&mut self, new_state: ClipP1) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.p1 == new_state {
            return Ok(false);
        }
        new_state
            .validate(clip.duration_secs)
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        let coalesce = self
            .last_p1_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_update_clip_p1(timeline_id, clip.id, new_state.clone())
        {
            self.last_p1_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_p1_edit = Some((clip.id, now));
        self.editor
            .execute(Command::UpdateClipP1 {
                timeline_id,
                clip_id: clip.id,
                old: clip.p1.clone(),
                new: new_state,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Playhead position as a fraction of the selected clip
    /// (clamped), the keyframe coordinate.
    fn selected_playhead_fraction(&self, clip: &Clip) -> f64 {
        if clip.duration_secs > 0.0 {
            ((self.playhead_secs - clip.start_secs) / clip.duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Evaluated properties of the selected clip at the playhead
    /// (what the property sliders display).
    pub fn selected_evaluated(&self) -> Option<strandcut_core::EvaluatedProps> {
        let (_, clip) = self.selected_clip()?;
        Some(clip.evaluated_at(self.playhead_secs))
    }

    /// Add (or replace) a keyframe for `property` at the
    /// playhead, capturing the currently evaluated value so the
    /// picture does not jump. One undo step.
    pub fn add_keyframe_at_playhead(&mut self, property: KeyframeProperty) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let fraction = self.selected_playhead_fraction(&clip);
        let evaluated = clip.evaluated_at(self.playhead_secs);
        let value = match property {
            KeyframeProperty::Opacity => evaluated.opacity,
            KeyframeProperty::Scale => evaluated.scale,
            KeyframeProperty::OffsetX => evaluated.offset_x,
            KeyframeProperty::OffsetY => evaluated.offset_y,
            KeyframeProperty::Volume => evaluated.volume,
            KeyframeProperty::Speed => evaluated.speed,
        };
        let mut state = clip.p1.clone();
        // Preserve the easing of a keyframe being replaced.
        let existing = state
            .keyframes
            .track(property)
            .iter()
            .find(|k| (k.fraction - fraction).abs() < 1e-6)
            .copied();
        state.keyframes.upsert(
            property,
            Keyframe {
                fraction,
                value,
                easing: existing.map(|k| k.easing).unwrap_or_default(),
                bezier: existing.and_then(|k| k.bezier),
            },
        );
        self.update_selected_p1(state)
    }

    /// Delete the keyframe for `property` nearest the playhead
    /// (within 2% of clip duration). One undo step.
    pub fn delete_keyframe_near_playhead(
        &mut self,
        property: KeyframeProperty,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let fraction = self.selected_playhead_fraction(&clip);
        let nearest = clip
            .p1
            .keyframes
            .track(property)
            .iter()
            .min_by(|a, b| {
                (a.fraction - fraction)
                    .abs()
                    .total_cmp(&(b.fraction - fraction).abs())
            })
            .map(|k| k.fraction)
            .filter(|f| (f - fraction).abs() <= 0.02);
        let Some(fraction) = nearest else {
            return Ok(false);
        };
        let mut state = clip.p1.clone();
        state.keyframes.remove_at(property, fraction);
        self.update_selected_p1(state)
    }

    /// Delete keyframes across all properties on `clip_id` at `fraction`
    /// (unified timeline delete when a track diamond is selected).
    /// One undo step.
    pub fn delete_keyframes_at(&mut self, clip_id: ClipId, fraction: f64) -> Result<bool, String> {
        let clip = {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            clip.clone()
        };
        let mut state = clip.p1.clone();
        let mut removed = false;
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let matching: Vec<f64> = state
                .keyframes
                .track(property)
                .iter()
                .filter(|k| (k.fraction - fraction).abs() <= 0.005)
                .map(|k| k.fraction)
                .collect();
            for f in matching {
                state.keyframes.remove_at(property, f);
                removed = true;
            }
        }
        if !removed {
            return Ok(false);
        }
        self.selected_clip = Some(clip_id);
        self.update_selected_p1(state)
    }

    /// Select a clip by id and return its `(start_secs, duration_secs)`
    /// for jumping the playhead to a clicked keyframe diamond.
    pub fn select_clip_by_id(&mut self, clip_id: ClipId) -> Option<(f64, f64)> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let (_, clip) = timeline.find_clip(clip_id).ok()?;
        let span = (clip.start_secs, clip.duration_secs);
        self.selected_clip = Some(clip_id);
        Some(span)
    }

    /// Move all property keyframes on `clip_id` at `old_frac` to `new_frac`
    /// (preserving value, easing, and bezier handles). One undo step.
    pub fn move_keyframes_at(
        &mut self,
        clip_id: ClipId,
        old_frac: f64,
        new_frac: f64,
    ) -> Result<bool, String> {
        let target = new_frac.clamp(0.0, 1.0);
        if (target - old_frac).abs() < 1e-4 {
            return Ok(false);
        }
        let clip = {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            clip.clone()
        };
        let mut state = clip.p1.clone();
        let mut moved = false;
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let matching: Vec<Keyframe> = state
                .keyframes
                .track(property)
                .iter()
                .filter(|k| (k.fraction - old_frac).abs() <= 0.005)
                .copied()
                .collect();
            for mut kf in matching {
                state.keyframes.remove_at(property, kf.fraction);
                kf.fraction = target;
                state.keyframes.upsert(property, kf);
                moved = true;
            }
        }
        if !moved {
            return Ok(false);
        }
        self.selected_clip = Some(clip_id);
        self.update_selected_p1(state)
    }

    /// Return the previous (`dir < 0`) or next (`dir > 0`) unique keyframe
    /// fraction on `clip_id` relative to `current_frac`.
    pub fn step_keyframe(
        &self,
        clip_id: ClipId,
        current_frac: f64,
        dir: i32,
    ) -> Option<(f64, f64, f64)> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let (_, clip) = timeline.find_clip(clip_id).ok()?;
        let mut fracs: Vec<f64> = Vec::new();
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            for kf in clip.p1.keyframes.track(property) {
                if !fracs.iter().any(|f| (f - kf.fraction).abs() < 1e-4) {
                    fracs.push(kf.fraction);
                }
            }
        }
        fracs.sort_by(|a, b| a.total_cmp(b));
        let target = if dir < 0 {
            fracs.into_iter().rev().find(|f| *f < current_frac - 0.005)
        } else {
            fracs.into_iter().find(|f| *f > current_frac + 0.005)
        }?;
        Some((clip.start_secs, clip.duration_secs, target))
    }

    /// Clear the current clip selection.
    pub fn clear_selection(&mut self) {
        self.selected_clip = None;
    }

    /// Set an animatable property from a slider. When the
    /// property has keyframes (or has no static field: scale /
    /// offsets), the edit writes the keyframe at the playhead
    /// fraction; otherwise it edits the static value (opacity
    /// via its own command, volume via P1 state).
    pub fn set_selected_property(
        &mut self,
        property: KeyframeProperty,
        value: f64,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let (min, max) = property.value_range();
        let value = value.clamp(min, max);
        let has_keyframes = !clip.p1.keyframes.track(property).is_empty();
        match property {
            KeyframeProperty::Opacity if !has_keyframes => self.set_selected_opacity(value),
            KeyframeProperty::Volume if !has_keyframes => {
                let mut state = clip.p1.clone();
                state.volume = value;
                self.update_selected_p1(state)
            }
            _ => {
                let fraction = self.selected_playhead_fraction(&clip);
                let mut state = clip.p1.clone();
                let existing = state
                    .keyframes
                    .track(property)
                    .iter()
                    .find(|k| (k.fraction - fraction).abs() < 1e-6)
                    .copied();
                state.keyframes.upsert(
                    property,
                    Keyframe {
                        fraction,
                        value,
                        easing: existing.map(|k| k.easing).unwrap_or_default(),
                        bezier: existing.and_then(|k| k.bezier),
                    },
                );
                self.update_selected_p1(state)
            }
        }
    }

    /// Append an effect (neutral value) to the selected clip's
    /// chain. One undo step.
    pub fn add_effect(&mut self, kind: EffectKind) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        state.effects.push(Effect::new(kind));
        self.update_selected_p1(state)
    }

    /// Remove effect `index` from the selected clip's chain.
    pub fn remove_effect(&mut self, index: usize) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if index >= clip.p1.effects.len() {
            return Ok(false);
        }
        let mut state = clip.p1.clone();
        state.effects.remove(index);
        self.update_selected_p1(state)
    }

    /// Set effect `index`'s value and/or enabled flag (slider
    /// drags coalesce into one undo step).
    pub fn set_effect(
        &mut self,
        index: usize,
        value: Option<f64>,
        enabled: Option<bool>,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let Some(effect) = clip.p1.effects.get(index) else {
            return Ok(false);
        };
        let (min, max) = effect.kind.value_range();
        let mut state = clip.p1.clone();
        if let Some(value) = value {
            state.effects[index].set_param(0, value.clamp(min, max));
        }
        if let Some(enabled) = enabled {
            state.effects[index].enabled = enabled;
        }
        self.update_selected_p1(state)
    }

    /// Set one parameter of effect `index` (definition-table
    /// order; slider drags coalesce). Out-of-table indices
    /// are a no-op returning false.
    pub fn set_effect_param(
        &mut self,
        index: usize,
        param_index: usize,
        value: f64,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let Some(effect) = clip.p1.effects.get(index) else {
            return Ok(false);
        };
        let Some(def) = effect.kind.def().params.get(param_index) else {
            return Ok(false);
        };
        let value = value.clamp(def.min, def.max);
        let mut state = clip.p1.clone();
        state.effects[index].set_param(param_index, value);
        self.update_selected_p1(state)
    }

    /// Index of the first effect of `kind` on the selected
    /// clip (the instance the color workspace sections edit).
    pub fn color_effect_index(&self, kind: EffectKind) -> Option<usize> {
        let (_, clip) = self.selected_clip()?;
        clip.p1.effects.iter().position(|e| e.kind == kind)
    }

    /// The first effect of `kind` on the selected clip.
    pub fn color_effect(&self, kind: EffectKind) -> Option<Effect> {
        let (_, clip) = self.selected_clip()?;
        clip.p1.effects.iter().find(|e| e.kind == kind).cloned()
    }

    /// Mutate the first effect of `kind` on the selected
    /// clip, creating it (neutral) first when missing — the
    /// color-section edit path. One undo step (coalesced
    /// for slider drags via update_selected_p1).
    fn update_color_effect(
        &mut self,
        kind: EffectKind,
        mutate: impl FnOnce(&mut Effect),
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        let index = match state.effects.iter().position(|e| e.kind == kind) {
            Some(index) => index,
            None => {
                state.effects.push(Effect::new(kind));
                state.effects.len() - 1
            }
        };
        mutate(&mut state.effects[index]);
        self.update_selected_p1(state)
    }

    /// Set a color-section parameter (creates the effect
    /// when the section is first touched).
    pub fn set_color_param(
        &mut self,
        kind: EffectKind,
        param_index: usize,
        value: f64,
    ) -> Result<bool, String> {
        let Some(def) = kind.def().params.get(param_index) else {
            return Ok(false);
        };
        let value = value.clamp(def.min, def.max);
        self.update_color_effect(kind, |effect| effect.set_param(param_index, value))
    }

    /// Enable/disable a color section's effect (creates it
    /// neutral when missing and enabling).
    pub fn set_color_enabled(&mut self, kind: EffectKind, enabled: bool) -> Result<bool, String> {
        if !enabled && self.color_effect_index(kind).is_none() {
            return Ok(false);
        }
        self.update_color_effect(kind, |effect| effect.enabled = enabled)
    }

    /// Remove the first effect of `kind` (color-section
    /// reset). False when there is none.
    pub fn remove_color_effect(&mut self, kind: EffectKind) -> Result<bool, String> {
        match self.color_effect_index(kind) {
            Some(index) => self.remove_effect(index),
            None => Ok(false),
        }
    }

    /// Point the selected clip's LUT effect at a `.cube`
    /// file (created when missing). The file is parsed up
    /// front so a bad LUT fails here with an explicit
    /// error instead of at export time.
    pub fn set_color_lut(&mut self, path: &Path) -> Result<bool, String> {
        strandcut_media::compose::load_cube_lut(path)?;
        let path = path.to_string_lossy().into_owned();
        self.update_color_effect(EffectKind::Lut, |effect| {
            effect.lut_path = Some(path);
            effect.enabled = true;
        })
    }

    /// Clear the selected clip's LUT path (the effect stays
    /// in the chain, inactive). False when there is no LUT
    /// effect or no path to clear.
    pub fn clear_color_lut(&mut self) -> Result<bool, String> {
        match self.color_effect(EffectKind::Lut) {
            Some(effect) if effect.lut_path.is_some() => {
                self.update_color_effect(EffectKind::Lut, |effect| {
                    effect.lut_path = None;
                })
            }
            _ => Ok(false),
        }
    }

    /// Append a LUT effect for a chosen `.cube` file
    /// (effects-browser path; always a new chain entry).
    /// Parses the file first, like `set_color_lut`.
    pub fn add_lut_effect(&mut self, path: &Path) -> Result<bool, String> {
        strandcut_media::compose::load_cube_lut(path)?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        let mut effect = Effect::new(EffectKind::Lut);
        effect.lut_path = Some(path.to_string_lossy().into_owned());
        state.effects.push(effect);
        self.update_selected_p1(state)
    }

    /// The selected clip's curve set (identity when no
    /// Curves effect exists yet).
    pub fn selected_curve(&self) -> CurveSet {
        self.color_effect(EffectKind::Curves)
            .and_then(|effect| effect.curve)
            .unwrap_or_default()
    }

    /// Replace one curve channel's points (curve editor
    /// drag/add/delete all funnel here). Points are sorted
    /// and clamped; an identity channel stores empty.
    pub fn set_curve_channel(
        &mut self,
        channel: usize,
        points: Vec<(f64, f64)>,
    ) -> Result<bool, String> {
        let mut points: Vec<(f64, f64)> = points
            .into_iter()
            .map(|(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-9);
        if points.len() < 2 {
            points = Vec::new();
        }
        self.update_color_effect(EffectKind::Curves, |effect| {
            let curve = effect.curve.get_or_insert_with(CurveSet::default);
            *curve.channel_mut(channel) = points;
        })
    }

    /// The keyframe of `property` nearest the playhead
    /// (within 2% of clip duration, like delete), with its
    /// easing/handles — what the easing selector edits.
    pub fn selected_keyframe_easing(
        &self,
        property: KeyframeProperty,
    ) -> Option<(f64, Easing, Option<[f64; 4]>)> {
        let (_, clip) = self.selected_clip()?;
        let fraction = self.selected_playhead_fraction(&clip);
        clip.p1
            .keyframes
            .track(property)
            .iter()
            .min_by(|a, b| {
                (a.fraction - fraction)
                    .abs()
                    .total_cmp(&(b.fraction - fraction).abs())
            })
            .filter(|k| (k.fraction - fraction).abs() <= 0.02)
            .map(|k| (k.fraction, k.easing, k.bezier))
    }

    /// Set easing (+ bezier handles) on the keyframe of
    /// `property` nearest the playhead. False when there is
    /// no keyframe near the playhead.
    pub fn set_keyframe_easing(
        &mut self,
        property: KeyframeProperty,
        easing: Easing,
        bezier: Option<[f64; 4]>,
    ) -> Result<bool, String> {
        let Some((fraction, _, _)) = self.selected_keyframe_easing(property) else {
            return Ok(false);
        };
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        if let Some(keyframe) = state
            .keyframes
            .track_mut(property)
            .iter_mut()
            .find(|k| (k.fraction - fraction).abs() < 1e-9)
        {
            keyframe.easing = easing;
            keyframe.bezier = if easing == Easing::Bezier {
                Some(bezier.unwrap_or(strandcut_core::BEZIER_DEFAULT_HANDLES))
            } else {
                bezier
            };
        }
        self.update_selected_p1(state)
    }

    /// Set a track's mixer state (gain linear, pan, solo)
    /// as one undo step; fader/pan drags coalesce like the
    /// other sliders. Returns false when unchanged.
    pub fn set_track_mix(
        &mut self,
        track_index: usize,
        gain: f64,
        pan: f64,
        solo: bool,
    ) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.gain, track.pan, track.solo);
        let track_id = track.id;
        let new = (
            gain.clamp(0.0, strandcut_core::TRACK_GAIN_MAX),
            pan.clamp(-1.0, 1.0),
            solo,
        );
        if old == new {
            return Ok(false);
        }
        let now = Instant::now();
        let coalesce = self
            .last_mix_edit
            .map(|(id, at)| {
                id == track_id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_set_track_mix(timeline_id, track_id, new)
        {
            self.last_mix_edit = Some((track_id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_mix_edit = Some((track_id, now));
        self.editor
            .execute(Command::SetTrackMix {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Set or clear the selected clip's transition-in. Setting
    /// requires an adjacent previous clip on the same track
    /// (ending exactly at this clip's start) and a duration
    /// fitting both clips; otherwise an explanatory error and
    /// no change. One undo step.
    pub fn set_selected_transition(
        &mut self,
        transition: Option<Transition>,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if let Some(transition) = transition {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (track_id, _) = timeline.find_clip(clip.id).map_err(|e| e.to_string())?;
            let track = timeline.track(track_id).map_err(|e| e.to_string())?;
            let sorted = track.clips_sorted();
            let previous = sorted
                .iter()
                .filter(|c| c.id != clip.id && c.end_secs() <= clip.start_secs + 0.001)
                .max_by(|a, b| a.end_secs().total_cmp(&b.end_secs()))
                .copied();
            match previous {
                Some(previous) if (previous.end_secs() - clip.start_secs).abs() <= 0.001 => {
                    if transition.duration_secs > previous.duration_secs + 1e-9 {
                        return Err(format!(
                            "transition {:.2}s is longer than the previous clip ({:.2}s)",
                            transition.duration_secs, previous.duration_secs
                        ));
                    }
                }
                _ => {
                    return Err(
                        "transition needs a previous clip ending exactly at this clip's start"
                            .to_string(),
                    );
                }
            }
        }
        let mut state = clip.p1.clone();
        state.transition_in = transition;
        self.update_selected_p1(state)
    }

    /// Convenience for the GUI transition buttons.
    pub fn set_selected_transition_kind(
        &mut self,
        kind: Option<TransitionKind>,
        duration_secs: f64,
    ) -> Result<bool, String> {
        self.set_selected_transition(kind.map(|kind| Transition {
            kind,
            duration_secs,
        }))
    }

    /// Split at the playhead: the selected clip if the playhead is
    /// inside it, otherwise the clip under the playhead on any track.
    /// Returns the new right-hand clip id.
    pub fn split_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let at = self.playhead_secs;
        let target = match self.selected_clip() {
            Some((_, clip)) if at > clip.start_secs && at < clip.end_secs() => Some(clip.id),
            _ => {
                let timeline = self
                    .editor
                    .project
                    .active_timeline()
                    .map_err(|e| e.to_string())?;
                timeline
                    .tracks
                    .iter()
                    .flat_map(|t| t.clips.iter())
                    .find(|c| at > c.start_secs && at < c.end_secs())
                    .map(|c| c.id)
            }
        }
        .ok_or_else(|| "no clip under the playhead to split".to_string())?;
        let new_clip_id = self.editor.project.alloc_id();
        let command =
            Command::split_clip(&self.editor.project, timeline_id, target, at, new_clip_id)
                .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(new_clip_id);
        self.mark_dirty();
        Ok(new_clip_id)
    }

    pub fn delete_selected(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        self.editor
            .execute(Command::RemoveClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = None;
        self.mark_dirty();
        Ok(())
    }

    /// Ripple-delete the selected clip: later clips on the same
    /// track shift left by its duration (one undo step). Other
    /// tracks are untouched (cross-track/linked ripple is a TODO
    /// until clip linking exists).
    pub fn ripple_delete_selected(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let clip_id = self
            .selected_clip
            .ok_or_else(|| "no clip selected".to_string())?;
        let command = Command::ripple_delete(&self.editor.project, timeline_id, clip_id)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = None;
        self.mark_dirty();
        Ok(())
    }

    /// Add a title clip at the playhead on the Titles track
    /// (created on top on first use; track creation itself is not
    /// yet a core command, same known limitation as the media
    /// library). Default duration 3s, default style. Fails if it
    /// would overlap an existing title.
    pub fn add_title_at_playhead(&mut self, text: &str) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let track_id = self.ensure_named_track(TITLE_TRACK_NAME, 0)?;
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Text,
            media_id: None,
            name: text.lines().next().unwrap_or("Title").trim().to_string(),
            start_secs: self.playhead_secs.max(0.0),
            duration_secs: TITLE_CLIP_DURATION_SECS,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(TextStyle::default()),
            opacity: 1.0,
            p1: Default::default(),
        };
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Edit the selected title's text/style (one undo step).
    pub fn update_selected_title(&mut self, text: String, style: TextStyle) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind != ClipKind::Text && clip.kind != ClipKind::Subtitle {
            return Err("selected clip is not a title".to_string());
        }
        self.editor
            .execute(Command::UpdateTitle {
                timeline_id,
                clip_id: clip.id,
                old_text: clip.text.clone(),
                new_text: Some(text),
                old_style: clip.text_style.clone(),
                new_style: Some(style),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Title clip under `time_secs` (topmost visible track first),
    /// for the preview overlay.
    pub fn title_at(&self, time_secs: f64) -> Option<Clip> {
        let timeline = self.editor.project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind == ClipKind::Text && time_secs >= c.start_secs && time_secs < c.end_secs()
            }) {
                return Some(clip.clone());
            }
        }
        None
    }

    /// Find or create a named track at `insert_index` (track
    /// creation itself is not a core command, same known
    /// limitation as Titles/media library).
    fn ensure_named_track(&mut self, name: &str, insert_index: usize) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let existing = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .tracks
                .iter()
                .find(|t| t.name == name)
                .map(|t| t.id)
        };
        match existing {
            Some(id) => Ok(id),
            None => {
                let id = self.editor.project.alloc_id();
                let timeline = self
                    .editor
                    .project
                    .timeline_mut(timeline_id)
                    .map_err(|e| e.to_string())?;
                let index = insert_index.min(timeline.tracks.len());
                timeline
                    .tracks
                    .insert(index, strandcut_core::Track::new(id, name));
                Ok(id)
            }
        }
    }

    /// Remove an imported media item from the library when no
    /// clip on any timeline still references it.
    pub fn remove_media_asset(&mut self, media_id: MediaId) -> Result<(), String> {
        let in_use = self.editor.project.timelines.iter().any(|tl| {
            tl.tracks
                .iter()
                .any(|t| t.clips.iter().any(|c| c.media_id == Some(media_id)))
        });
        if in_use {
            return Err("media is used on the timeline; remove its clips first".to_string());
        }
        let before = self.editor.project.media.len();
        self.editor.project.media.retain(|m| m.id != media_id);
        if self.editor.project.media.len() == before {
            return Err("media item not found".to_string());
        }
        self.mark_dirty();
        Ok(())
    }

    /// Add a new numbered track to the active timeline.
    pub fn add_track(&mut self) -> Result<TrackId, String> {
        let timeline_id = self.timeline_id()?;
        let id = self.editor.project.alloc_id();
        let timeline = self
            .editor
            .project
            .timeline_mut(timeline_id)
            .map_err(|e| e.to_string())?;
        let next_num = timeline.tracks.len() + 1;
        let name = format!("Track {next_num}");
        timeline.tracks.push(strandcut_core::Track::new(id, &name));
        self.mark_dirty();
        Ok(id)
    }

    /// Add a subtitle cue at the playhead on the Subtitles
    /// track (created below Titles on first use). Default
    /// 2s, subtitle style. Fails on overlap.
    pub fn add_subtitle_at_playhead(&mut self, text: &str) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        // Subtitles sit below Titles when both exist.
        let insert_index = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if timeline.tracks.first().map(|t| t.name.as_str()) == Some(TITLE_TRACK_NAME) {
                1
            } else {
                0
            }
        };
        let track_id = self.ensure_named_track(SUBTITLE_TRACK_NAME, insert_index)?;
        let clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: ClipKind::Subtitle,
            media_id: None,
            name: text.lines().next().unwrap_or("Subtitle").trim().to_string(),
            start_secs: self.playhead_secs.max(0.0),
            duration_secs: SUBTITLE_CLIP_DURATION_SECS,
            source_in_secs: 0.0,
            text: Some(text.to_string()),
            text_style: Some(TextStyle::subtitle_default()),
            opacity: 1.0,
            p1: Default::default(),
        };
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Import parsed subtitle cues onto the Subtitles track
    /// as ONE undo step. Cues overlapping an existing subtitle
    /// (or an earlier imported cue) are skipped and counted —
    /// one track cannot overlap, and silently shifting cue
    /// timing would desync dialogue. Returns (added, skipped).
    pub fn import_subtitle_cues(
        &mut self,
        cues: &[strandcut_core::SubtitleCue],
    ) -> Result<(usize, usize), String> {
        let timeline_id = self.timeline_id()?;
        let insert_index = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            if timeline.tracks.first().map(|t| t.name.as_str()) == Some(TITLE_TRACK_NAME) {
                1
            } else {
                0
            }
        };
        let track_id = self.ensure_named_track(SUBTITLE_TRACK_NAME, insert_index)?;
        let mut occupied: Vec<(f64, f64)> = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            timeline
                .track(track_id)
                .map_err(|e| e.to_string())?
                .clips
                .iter()
                .map(|c| (c.start_secs, c.end_secs()))
                .collect()
        };
        let mut commands = Vec::new();
        let mut skipped = 0usize;
        for cue in cues {
            if occupied
                .iter()
                .any(|(start, end)| cue.start_secs < *end && *start < cue.end_secs)
            {
                skipped += 1;
                continue;
            }
            occupied.push((cue.start_secs, cue.end_secs));
            let clip_id = self.editor.project.alloc_id();
            commands.push(Command::AddClip {
                timeline_id,
                track_id,
                clip: Clip {
                    id: clip_id,
                    kind: ClipKind::Subtitle,
                    media_id: None,
                    name: cue
                        .text
                        .lines()
                        .next()
                        .unwrap_or("Subtitle")
                        .trim()
                        .chars()
                        .take(40)
                        .collect(),
                    start_secs: cue.start_secs,
                    duration_secs: cue.end_secs - cue.start_secs,
                    source_in_secs: 0.0,
                    text: Some(cue.text.clone()),
                    text_style: Some(TextStyle::subtitle_default()),
                    opacity: 1.0,
                    p1: Default::default(),
                },
            });
        }
        let added = commands.len();
        if added > 0 {
            self.editor
                .execute_batch(commands)
                .map_err(|e| e.to_string())?;
            self.mark_dirty();
        }
        Ok((added, skipped))
    }

    /// Subtitle cue under `time_secs` (preview overlay).
    pub fn subtitle_at(&self, time_secs: f64) -> Option<Clip> {
        let timeline = self.editor.project.active_timeline().ok()?;
        for track in timeline.tracks.iter().filter(|t| t.visible) {
            if let Some(clip) = track.clips.iter().find(|c| {
                c.kind == ClipKind::Subtitle
                    && time_secs >= c.start_secs
                    && time_secs < c.end_secs()
            }) {
                return Some(clip.clone());
            }
        }
        None
    }

    /// All subtitle cues on visible tracks, sorted (SRT/VTT
    /// export + counts).
    pub fn subtitle_cues(&self) -> Vec<strandcut_core::SubtitleCue> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        let mut cues: Vec<strandcut_core::SubtitleCue> = timeline
            .tracks
            .iter()
            .filter(|t| t.visible)
            .flat_map(|t| t.clips.iter())
            .filter(|c| c.kind == ClipKind::Subtitle)
            .filter_map(|c| {
                c.text.clone().filter(|t| !t.trim().is_empty()).map(|text| {
                    strandcut_core::SubtitleCue {
                        start_secs: c.start_secs,
                        end_secs: c.end_secs(),
                        text,
                    }
                })
            })
            .collect();
        cues.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        cues
    }

    /// Set the selected clip's constant speed: timeline
    /// duration rescales so the source span is preserved
    /// (2x = half duration), speed curve cleared. One undo
    /// step; slider drags coalesce. Errors (no change) when
    /// the grown clip would overlap the next clip — ripple
    /// shifting neighbours is deliberately not implicit.
    pub fn set_selected_speed(&mut self, speed: f64) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.kind == ClipKind::Text
            || clip.kind == ClipKind::Subtitle
            || clip.kind == ClipKind::Image
        {
            return Err("speed applies to video/audio clips".to_string());
        }
        let speed = speed.clamp(strandcut_core::SPEED_MIN, strandcut_core::SPEED_MAX);
        let span = clip.source_span_secs();
        let new_duration = span / speed;
        if (speed - clip.p1.speed).abs() < 1e-9 && !clip.p1.has_speed_curve() {
            return Ok(false);
        }
        let mut new_state = clip.p1.clone();
        new_state.speed = speed;
        new_state.keyframes.speed.clear();
        // Validate against neighbours before coalescing
        // (amend bypasses command validation).
        {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (track_id, _) = timeline.find_clip(clip.id).map_err(|e| e.to_string())?;
            let track = timeline.track(track_id).map_err(|e| e.to_string())?;
            let mut resized = clip.clone();
            resized.duration_secs = new_duration;
            track
                .check_no_overlap(&resized)
                .map_err(|_| "slower speed would overlap the next clip".to_string())?;
        }
        let now = Instant::now();
        let coalesce = self
            .last_speed_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self.editor.amend_last_set_clip_speed(
                timeline_id,
                clip.id,
                new_duration,
                new_state.clone(),
            )
        {
            self.last_speed_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_speed_edit = Some((clip.id, now));
        self.editor
            .execute(Command::SetClipSpeed {
                timeline_id,
                clip_id: clip.id,
                old: (clip.duration_secs, clip.p1.clone()),
                new: (new_duration, new_state),
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// All clip spans on every track (drag snap/collision input).
    pub fn all_clip_spans(&self) -> Vec<crate::drag::ClipSpan> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .map(|c| crate::drag::ClipSpan {
                clip_id: c.id,
                start_secs: c.start_secs,
                end_secs: c.end_secs(),
            })
            .collect()
    }

    /// Clip spans on one track row (drag collision input).
    pub fn track_clip_spans(&self, track_index: usize) -> Vec<crate::drag::ClipSpan> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .get(track_index)
            .map(|t| {
                t.clips
                    .iter()
                    .map(|c| crate::drag::ClipSpan {
                        clip_id: c.id,
                        start_secs: c.start_secs,
                        end_secs: c.end_secs(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Source-media duration for a clip, when known (trim limit).
    /// Titles and images have no source limit (`None`).
    pub fn clip_source_duration(&self, clip: &Clip) -> Option<f64> {
        if clip.kind == ClipKind::Text
            || clip.kind == ClipKind::Subtitle
            || clip.kind == ClipKind::Image
        {
            return None;
        }
        let media_id = clip.media_id?;
        self.editor
            .project
            .media_item(media_id)
            .ok()
            .and_then(|m| m.duration_secs)
    }

    /// Commit a drag move as ONE core `MoveClip` command (one undo
    /// step), possibly across tracks. No-op (returns false, no undo
    /// step, not dirty) when the clip ends where it started — a
    /// click or an Esc-cancelled drag must not dirty the project.
    pub fn move_clip(
        &mut self,
        clip_id: ClipId,
        to_track_index: usize,
        to_start_secs: f64,
    ) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let (from_track_id, to_track_id, from_start_secs) = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (from_track_id, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            let to_track = timeline
                .tracks
                .get(to_track_index)
                .ok_or_else(|| "target track does not exist".to_string())?;
            // Cross-track legality (titles <-> Titles track only),
            // enforced here as well as in the drag preview so no
            // caller can bypass it.
            if !crate::drag::track_accepts(
                clip.kind,
                &to_track.name,
                TITLE_TRACK_NAME,
                SUBTITLE_TRACK_NAME,
            ) {
                return Err(format!(
                    "{} clips cannot go on the {} track",
                    match clip.kind {
                        ClipKind::Text => "title",
                        ClipKind::Subtitle => "subtitle",
                        _ => "media",
                    },
                    to_track.name
                ));
            }
            (from_track_id, to_track.id, clip.start_secs)
        };
        if from_track_id == to_track_id && (to_start_secs - from_start_secs).abs() < 1e-9 {
            return Ok(false);
        }
        self.editor
            .execute(Command::MoveClip {
                timeline_id,
                clip_id,
                from_track_id,
                to_track_id,
                from_start_secs,
                to_start_secs,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(true)
    }

    /// Commit a drag trim as ONE core `TrimClip` command.
    /// `new` is (start, duration, source_in). No-op when unchanged.
    pub fn trim_clip(&mut self, clip_id: ClipId, new: (f64, f64, f64)) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let old = {
            let timeline = self
                .editor
                .project
                .timeline(timeline_id)
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            (clip.start_secs, clip.duration_secs, clip.source_in_secs)
        };
        if (new.0 - old.0).abs() < 1e-9
            && (new.1 - old.1).abs() < 1e-9
            && (new.2 - old.2).abs() < 1e-9
        {
            return Ok(false);
        }
        self.editor
            .execute(Command::TrimClip {
                timeline_id,
                clip_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(true)
    }

    /// Sequence markers on the active timeline, time-sorted.
    pub fn markers(&self) -> Vec<Marker> {
        self.editor
            .project
            .active_timeline()
            .map(|t| t.markers_sorted().into_iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Add a marker at an explicit time (one undo step).
    pub fn add_marker(
        &mut self,
        time_secs: f64,
        duration_secs: f64,
        name: String,
        color: String,
    ) -> Result<MarkerId, String> {
        let timeline_id = self.timeline_id()?;
        let marker = Marker {
            id: self.editor.project.alloc_id(),
            time_secs,
            duration_secs,
            name,
            color,
        };
        let marker_id = marker.id;
        self.editor
            .execute(Command::AddMarker {
                timeline_id,
                marker,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(marker_id)
    }

    /// Add a point marker at the playhead (GUI M key / tray).
    pub fn add_marker_at_playhead(
        &mut self,
        name: String,
        color: String,
    ) -> Result<MarkerId, String> {
        self.add_marker(self.playhead_secs.max(0.0), 0.0, name, color)
    }

    /// Replace a marker's fields (one undo step; id fixed).
    pub fn update_marker(&mut self, new: Marker) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let old = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(new.id)
            .map_err(|e| e.to_string())?
            .clone();
        if old == new {
            return Ok(());
        }
        self.editor
            .execute(Command::UpdateMarker {
                timeline_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    pub fn delete_marker(&mut self, marker_id: MarkerId) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let marker = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .marker(marker_id)
            .map_err(|e| e.to_string())?
            .clone();
        self.editor
            .execute(Command::RemoveMarker {
                timeline_id,
                marker,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// Time of the next marker after the playhead, if any.
    pub fn next_marker_time(&self) -> Option<f64> {
        self.editor
            .project
            .active_timeline()
            .ok()?
            .next_marker_after(self.playhead_secs)
            .map(|m| m.time_secs)
    }

    /// Time of the previous marker before the playhead, if any.
    pub fn prev_marker_time(&self) -> Option<f64> {
        self.editor
            .project
            .active_timeline()
            .ok()?
            .prev_marker_before(self.playhead_secs)
            .map(|m| m.time_secs)
    }

    /// Q: ripple-trim the selected clip's head to the playhead
    /// (material before the playhead leaves the sequence, later
    /// same-track clips shift left). One undo step. The
    /// playhead must be strictly inside the selected clip and
    /// at least the minimum clip duration must remain.
    pub fn ripple_trim_selected_head(&mut self) -> Result<(), String> {
        self.ripple_trim_selected(true)
    }

    /// W: ripple-trim the selected clip's tail to the playhead.
    pub fn ripple_trim_selected_tail(&mut self) -> Result<(), String> {
        self.ripple_trim_selected(false)
    }

    fn ripple_trim_selected(&mut self, head: bool) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let at = self.playhead_secs;
        if at <= clip.start_secs || at >= clip.end_secs() {
            return Err("playhead is not inside the selected clip".to_string());
        }
        let remaining = if head {
            clip.end_secs() - at
        } else {
            at - clip.start_secs
        };
        if remaining < crate::drag::MIN_CLIP_DURATION_SECS {
            return Err(format!(
                "ripple trim would leave {remaining:.3}s, below the {:.1}s minimum clip duration",
                crate::drag::MIN_CLIP_DURATION_SECS
            ));
        }
        let command = if head {
            Command::ripple_trim_head(&self.editor.project, timeline_id, clip.id, at)
        } else {
            Command::ripple_trim_tail(&self.editor.project, timeline_id, clip.id, at)
        }
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(())
    }

    /// ,/. : nudge the selected clip by whole frames at the
    /// canvas frame rate (one undo step). Overlap or a negative
    /// start is an explicit error; nothing moves.
    pub fn nudge_selected(&mut self, frames: i32) -> Result<bool, String> {
        if frames == 0 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let to_start = clip.start_secs + frames as f64 / self.fps();
        if to_start < 0.0 {
            return Err("nudge would move the clip before 0".to_string());
        }
        self.editor
            .execute(Command::MoveClip {
                timeline_id,
                clip_id: clip.id,
                from_track_id: track_id,
                to_track_id: track_id,
                from_start_secs: clip.start_secs,
                to_start_secs: to_start,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    // --- Source monitor + three-point editing (#2/#3) ---

    /// Load a library item into the Source monitor. Switching
    /// items resets position/marks; re-selecting the same
    /// item keeps them.
    pub fn select_source_media(&mut self, media_id: MediaId) -> Result<LibraryItem, String> {
        let item = self
            .library_items()
            .into_iter()
            .find(|item| item.media_id == media_id)
            .ok_or_else(|| format!("media item {media_id} not found"))?;
        if self.source.media_id != Some(media_id) {
            self.source.media_id = Some(media_id);
            self.source.position_secs = 0.0;
            self.source.in_secs = None;
            self.source.out_secs = None;
            self.source.playing = false;
        }
        self.source.source_active = true;
        Ok(item)
    }

    pub fn source_item(&self) -> Option<LibraryItem> {
        let media_id = self.source.media_id?;
        self.library_items()
            .into_iter()
            .find(|item| item.media_id == media_id)
    }

    /// Source duration for scrubbing/marks. Images use the
    /// default still-clip length; unknown durations stay
    /// `None` (marks still work, a full-range edit without an
    /// out mark then fails explicitly).
    pub fn source_duration_secs(&self) -> Option<f64> {
        let item = self.source_item()?;
        match item.kind {
            MediaKind::Image => Some(IMAGE_CLIP_DURATION_SECS),
            _ => item.duration_secs.filter(|d| *d > 0.0),
        }
    }

    pub fn set_source_position(&mut self, secs: f64) {
        let max = self.source_duration_secs().unwrap_or(f64::MAX);
        self.source.position_secs = secs.clamp(0.0, max);
    }

    /// Advance source playback by `elapsed` seconds; returns
    /// false when playback hit the out mark / source end and
    /// stopped. Silent preview (no audio path for source).
    pub fn advance_source_playback(&mut self, elapsed: f64) -> bool {
        if !self.source.playing {
            return false;
        }
        let end = self
            .source
            .out_secs
            .or_else(|| self.source_duration_secs())
            .unwrap_or(f64::MAX);
        self.source.position_secs += elapsed.max(0.0);
        if self.source.position_secs >= end {
            self.source.position_secs = end;
            self.source.playing = false;
            return false;
        }
        true
    }

    pub fn mark_source_in(&mut self) -> Result<(), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        self.source.in_secs = Some(self.source.position_secs);
        if self
            .source
            .out_secs
            .map(|out| out <= self.source.position_secs)
            == Some(true)
        {
            self.source.out_secs = None;
        }
        Ok(())
    }

    pub fn mark_source_out(&mut self) -> Result<(), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        self.source.out_secs = Some(self.source.position_secs);
        if self
            .source
            .in_secs
            .map(|inn| inn >= self.source.position_secs)
            == Some(true)
        {
            self.source.in_secs = None;
        }
        Ok(())
    }

    pub fn clear_source_marks(&mut self) {
        self.source.in_secs = None;
        self.source.out_secs = None;
    }

    /// Effective source range: marks, defaulting to the whole
    /// source. Errors explicitly when the duration is unknown
    /// and no out mark is set, or the range is empty.
    pub fn source_range(&self) -> Result<(f64, f64), String> {
        if self.source.media_id.is_none() {
            return Err("no source media selected".into());
        }
        let start = self.source.in_secs.unwrap_or(0.0);
        let end = match self.source.out_secs {
            Some(out) => out,
            None => self
                .source_duration_secs()
                .ok_or_else(|| "source duration unknown; mark an out point first".to_string())?,
        };
        if end <= start {
            return Err(format!("source range {start}..{end} is empty"));
        }
        Ok((start, end))
    }

    pub fn mark_program_in(&mut self) {
        self.source.program_in_secs = Some(self.playhead_secs);
        if self
            .source
            .program_out_secs
            .map(|out| out <= self.playhead_secs)
            == Some(true)
        {
            self.source.program_out_secs = None;
        }
    }

    pub fn mark_program_out(&mut self) {
        self.source.program_out_secs = Some(self.playhead_secs);
        if self
            .source
            .program_in_secs
            .map(|inn| inn >= self.playhead_secs)
            == Some(true)
        {
            self.source.program_in_secs = None;
        }
    }

    pub fn clear_program_marks(&mut self) {
        self.source.program_in_secs = None;
        self.source.program_out_secs = None;
    }

    pub fn program_range(&self) -> Option<(f64, f64)> {
        match (self.source.program_in_secs, self.source.program_out_secs) {
            (Some(start), Some(end)) if end > start => Some((start, end)),
            _ => None,
        }
    }

    /// Tracks a media clip may land on (not Titles/Subtitles).
    fn media_track_ids(&self) -> Vec<(TrackId, String)> {
        let Ok(timeline) = self.editor.project.active_timeline() else {
            return Vec::new();
        };
        timeline
            .tracks
            .iter()
            .filter(|t| t.name != TITLE_TRACK_NAME && t.name != SUBTITLE_TRACK_NAME)
            .map(|t| (t.id, t.name.clone()))
            .collect()
    }

    /// Patch/target track for a media kind: the patched track
    /// when it still exists and accepts media, else the first
    /// media track (the pre-patch append behaviour).
    pub fn target_track_id(&self, kind: MediaKind) -> Result<TrackId, String> {
        let candidates = self.media_track_ids();
        let patched = match kind {
            MediaKind::Audio => self.source.audio_target_track,
            _ => self.source.video_target_track,
        };
        if let Some(track_id) = patched {
            if candidates.iter().any(|(id, _)| *id == track_id) {
                return Ok(track_id);
            }
        }
        candidates
            .first()
            .map(|(id, _)| *id)
            .ok_or_else(|| "timeline has no media track".to_string())
    }

    /// Cycle the video/audio patch to the next media track;
    /// returns the new target track's name for the status bar.
    pub fn cycle_target_track(&mut self, video: bool) -> Result<String, String> {
        let candidates = self.media_track_ids();
        if candidates.is_empty() {
            return Err("timeline has no media track".into());
        }
        let kind = if video {
            MediaKind::Video
        } else {
            MediaKind::Audio
        };
        let current = self.target_track_id(kind)?;
        let index = candidates
            .iter()
            .position(|(id, _)| *id == current)
            .unwrap_or(0);
        let (next_id, next_name) = &candidates[(index + 1) % candidates.len()];
        if video {
            self.source.video_target_track = Some(*next_id);
        } else {
            self.source.audio_target_track = Some(*next_id);
        }
        Ok(next_name.clone())
    }

    /// Target track display name for the patch buttons.
    pub fn target_track_name(&self, video: bool) -> String {
        let kind = if video {
            MediaKind::Video
        } else {
            MediaKind::Audio
        };
        let Ok(track_id) = self.target_track_id(kind) else {
            return String::new();
        };
        self.media_track_ids()
            .into_iter()
            .find(|(id, _)| *id == track_id)
            .map(|(_, name)| name)
            .unwrap_or_default()
    }

    /// Build the clip a three-point edit would place at
    /// `start_secs` from the source range, plus its target
    /// track. Ids are allocated here; a rejected edit leaves
    /// a gap in the id sequence (same as append).
    fn build_source_clip(&mut self, start_secs: f64) -> Result<(Clip, TrackId, ClipId), String> {
        let item = self
            .source_item()
            .ok_or_else(|| "no source media selected".to_string())?;
        let (range_start, range_end) = self.source_range()?;
        let track_id = self.target_track_id(item.kind)?;
        let clip_id = self.editor.project.alloc_id();
        let split_clip_id = self.editor.project.alloc_id();
        let clip = Clip {
            id: clip_id,
            kind: match item.kind {
                MediaKind::Video => ClipKind::Video,
                MediaKind::Audio => ClipKind::Audio,
                MediaKind::Image => ClipKind::Image,
            },
            media_id: Some(item.media_id),
            name: item.name.clone(),
            start_secs,
            duration_secs: range_end - range_start,
            source_in_secs: range_start,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        Ok((clip, track_id, split_clip_id))
    }

    /// Insert edit: source range at the playhead on the
    /// patched target track, later clips shifting right.
    pub fn insert_source_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let (clip, track_id, split_clip_id) = self.build_source_clip(self.playhead_secs)?;
        let clip_id = clip.id;
        let command = Command::insert_clip(
            &self.editor.project,
            timeline_id,
            track_id,
            clip,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Overwrite edit: source range replaces the playhead
    /// range on the patched target track.
    pub fn overwrite_source_at_playhead(&mut self) -> Result<ClipId, String> {
        let timeline_id = self.timeline_id()?;
        let (clip, track_id, split_clip_id) = self.build_source_clip(self.playhead_secs)?;
        let clip_id = clip.id;
        let command = Command::overwrite_clip(
            &self.editor.project,
            timeline_id,
            track_id,
            clip,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Append the source range at the end of the patched
    /// target track (the library click's old behaviour, now
    /// an explicit Source-monitor action).
    pub fn append_source(&mut self) -> Result<ClipId, String> {
        let item = self
            .source_item()
            .ok_or_else(|| "no source media selected".to_string())?;
        let track_id = self.target_track_id(item.kind)?;
        let timeline_id = self.timeline_id()?;
        let end = self
            .editor
            .project
            .timeline(timeline_id)
            .map_err(|e| e.to_string())?
            .track(track_id)
            .map_err(|e| e.to_string())?
            .clips
            .iter()
            .map(|c| c.end_secs())
            .fold(0.0, f64::max);
        let (clip, _, _) = self.build_source_clip(end)?;
        let clip_id = clip.id;
        self.editor
            .execute(Command::AddClip {
                timeline_id,
                track_id,
                clip,
            })
            .map_err(|e| e.to_string())?;
        self.selected_clip = Some(clip_id);
        self.mark_dirty();
        Ok(clip_id)
    }

    /// Range + track lift/extract act on: the program in/out
    /// range on the video target track when marked, else the
    /// selected clip's range on its own track.
    fn lift_extract_target(&self) -> Result<(TrackId, f64, f64), String> {
        if let Some((start, end)) = self.program_range() {
            return Ok((self.target_track_id(MediaKind::Video)?, start, end));
        }
        let (track_id, clip) = self
            .selected_clip()
            .ok_or_else(|| "mark a program range or select a clip first".to_string())?;
        Ok((track_id, clip.start_secs, clip.end_secs()))
    }

    /// Lift the program range / selected clip, leaving a gap.
    pub fn lift_range(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, start, end) = self.lift_extract_target()?;
        let split_clip_id = self.editor.project.alloc_id();
        let command = Command::lift_range(
            &self.editor.project,
            timeline_id,
            track_id,
            start,
            end,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.drop_stale_selection();
        self.mark_dirty();
        Ok(())
    }

    /// Extract the program range / selected clip, closing
    /// the gap (sync-locked tracks follow).
    pub fn extract_range(&mut self) -> Result<(), String> {
        let timeline_id = self.timeline_id()?;
        let (track_id, start, end) = self.lift_extract_target()?;
        let split_clip_id = self.editor.project.alloc_id();
        let command = Command::extract_range(
            &self.editor.project,
            timeline_id,
            track_id,
            start,
            end,
            split_clip_id,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.drop_stale_selection();
        self.mark_dirty();
        Ok(())
    }

    // --- Trim tool group (#4) ---

    fn selected_clip_id(&self) -> Result<ClipId, String> {
        self.selected_clip
            .ok_or_else(|| "no clip selected".to_string())
    }

    /// Rolling edit on the selected clip's tail edit point.
    pub fn roll_selected(&mut self, delta_secs: f64) -> Result<bool, String> {
        if delta_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::roll_edit(&self.editor.project, timeline_id, clip_id, delta_secs)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Slip the selected clip's source window.
    pub fn slip_selected(&mut self, delta_source_secs: f64) -> Result<bool, String> {
        if delta_source_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::slip_clip(
            &self.editor.project,
            timeline_id,
            clip_id,
            delta_source_secs,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Slide the selected clip along its track.
    pub fn slide_selected(&mut self, delta_secs: f64) -> Result<bool, String> {
        if delta_secs.abs() < 1e-9 {
            return Ok(false);
        }
        let timeline_id = self.timeline_id()?;
        let clip_id = self.selected_clip_id()?;
        let command = Command::slide_clip(&self.editor.project, timeline_id, clip_id, delta_secs)
            .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Rate-stretch the selected clip to a new duration.
    pub fn rate_stretch_selected(&mut self, new_duration_secs: f64) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if (new_duration_secs - clip.duration_secs).abs() < 1e-9 {
            return Ok(false);
        }
        let command = Command::rate_stretch_clip(
            &self.editor.project,
            timeline_id,
            clip.id,
            new_duration_secs,
        )
        .map_err(|e| e.to_string())?;
        self.editor.execute(command).map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Toggle a track's locked (sync=false) or sync-lock
    /// (sync=true) switch from the track header, one undo
    /// step. Returns the new switch value.
    pub fn toggle_track_lock(&mut self, track_index: usize, sync: bool) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.locked, track.sync_lock);
        let new = if sync {
            (old.0, !old.1)
        } else {
            (!old.0, old.1)
        };
        let track_id = track.id;
        self.editor
            .execute(Command::SetTrackLock {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(if sync { new.1 } else { new.0 })
    }

    /// Slider-amend paths mutate directly, bypassing command
    /// validation; guard them with the same locked-track
    /// rejection the command layer applies.
    fn ensure_selected_unlocked(&self) -> Result<(), String> {
        let Some((track_id, _)) = self.selected_clip() else {
            return Ok(());
        };
        let timeline = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?;
        let track = timeline.track(track_id).map_err(|e| e.to_string())?;
        if track.locked {
            return Err(format!("track {} is locked; unlock it to edit", track.id));
        }
        Ok(())
    }

    /// History rows for the History panel (oldest first).
    pub fn history(&self) -> Vec<HistoryEntry> {
        self.editor.history()
    }

    /// Jump to an absolute history position; returns steps moved.
    pub fn jump_to_history(&mut self, position: usize) -> Result<usize, String> {
        let moved = self
            .editor
            .jump_to_history(position)
            .map_err(|e| e.to_string())?;
        if moved > 0 {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(moved)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        let did = self.editor.undo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(did)
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        let did = self.editor.redo().map_err(|e| e.to_string())?;
        if did {
            self.mark_dirty();
            self.drop_stale_selection();
        }
        Ok(did)
    }

    fn drop_stale_selection(&mut self) {
        if self.selected_clip.is_some() && self.selected_clip().is_none() {
            self.selected_clip = None;
        }
    }

    /// Export the active timeline to MP4 via strandcut-export.
    /// Audio is included only when every exported source actually has
    /// an audio stream (probed here), so silent screen recordings do
    /// not fail the concat filter's `[i:a]` inputs.
    pub fn export_mp4(&self, output: &Path) -> Result<(), String> {
        export_project_mp4(
            &self.editor.project,
            self.timeline_id()?,
            &self.media_base(),
            output,
        )
    }

    /// Clone of the project for background export.
    pub fn project_clone(&self) -> Project {
        self.editor.project.clone()
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use strandcut_core::Track;

    /// Session whose timeline has two tracks and two clips on track 1
    /// ([0,4) media 900, [4,8) media 901) plus one on track 2.
    fn session_with_clips() -> Session {
        let mut session = Session::new_project("test");
        let project = &mut session.editor.project;
        for (media_id, path) in [(900, "a.mp4"), (901, "b.mp4")] {
            project.media.push(MediaItem {
                id: media_id,
                path: path.into(),
                kind: MediaKind::Video,
                duration_secs: Some(10.0),
                width: None,
                height: None,
            });
        }
        let track2 = project.alloc_id();
        project.timelines[0]
            .tracks
            .push(Track::new(track2, "Track 2"));
        let clip = |id, media_id, start, source_in| Clip {
            id,
            kind: ClipKind::Video,
            media_id: Some(media_id),
            name: format!("clip-{id}"),
            start_secs: start,
            duration_secs: 4.0,
            source_in_secs: source_in,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        };
        project.timelines[0].tracks[0]
            .clips
            .push(clip(100, 900, 0.0, 1.0));
        project.timelines[0].tracks[0]
            .clips
            .push(clip(101, 901, 4.0, 0.0));
        project.timelines[0].tracks[1]
            .clips
            .push(clip(102, 900, 2.0, 0.0));
        session
    }

    #[test]
    fn p1_keyframe_effect_transition_ops_with_undo() {
        let mut session = session_with_clips();
        // Clip 101 [4,8) adjacent after 100 [0,4) on track 1.
        session.selected_clip = Some(101);
        session.playhead_secs = 4.0;
        // Add opacity keyframe at head (captures evaluated 1.0),
        // then slider-edit at playhead writes that keyframe.
        assert!(session
            .add_keyframe_at_playhead(KeyframeProperty::Opacity)
            .unwrap());
        assert!(session
            .set_selected_property(KeyframeProperty::Opacity, 0.0)
            .unwrap());
        session.playhead_secs = 8.0;
        assert!(session
            .add_keyframe_at_playhead(KeyframeProperty::Opacity)
            .unwrap());
        // Replacing the tail keyframe value via slider at t=8.
        assert!(session
            .set_selected_property(KeyframeProperty::Opacity, 1.0)
            .unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert!((clip.evaluated_at(4.0).opacity - 0.0).abs() < 1e-9);
        assert!((clip.evaluated_at(6.0).opacity - 0.5).abs() < 1e-9);
        assert!((clip.evaluated_at(8.0).opacity - 1.0).abs() < 1e-9);
        // Scale slider creates a keyframe (no static field).
        session.playhead_secs = 6.0;
        assert!(session
            .set_selected_property(KeyframeProperty::Scale, 2.0)
            .unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert!((clip.evaluated_at(6.0).scale - 2.0).abs() < 1e-9);
        // Delete keyframe near playhead.
        assert!(session
            .delete_keyframe_near_playhead(KeyframeProperty::Scale)
            .unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert!(clip.p1.keyframes.scale.is_empty());
        // Effects: add, set value, toggle, remove.
        assert!(session.add_effect(EffectKind::Saturation).unwrap());
        assert!(session.set_effect(0, Some(0.0), None).unwrap());
        assert!(session.set_effect(0, None, Some(false)).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.p1.effects.len(), 1);
        assert!(!clip.p1.effects[0].enabled);
        assert!(session.remove_effect(0).unwrap());
        // Transition: adjacent previous clip exists.
        assert!(session
            .set_selected_transition_kind(Some(TransitionKind::Crossfade), 1.0)
            .unwrap());
        // Too long for the previous clip (4s) is rejected.
        assert!(session
            .set_selected_transition_kind(Some(TransitionKind::Crossfade), 5.0)
            .is_err());
        // Preview sources inside the window: ghost 100 below
        // incoming 101, complementary weights at midpoint 4.5.
        let sources = session.preview_sources_at(4.5);
        let track0: Vec<_> = sources.iter().filter(|s| s.track_index == 0).collect();
        assert_eq!(track0.len(), 2, "{sources:?}");
        assert_eq!(track0[0].clip_id, 100);
        // Video weights: ghost opaque, incoming alpha 0.5.
        assert!((track0[0].transition_weight - 1.0).abs() < 1e-9);
        // Ghost source time runs into the handle: 1.0 + 4.5.
        assert!((track0[0].source_time_secs - 5.5).abs() < 1e-9);
        assert_eq!(track0[1].clip_id, 101);
        assert!((track0[1].transition_weight - 0.5).abs() < 1e-9);
        // Playback segments carry the ghost render end.
        let segments = session.playback_segments();
        let outgoing = segments.iter().find(|s| s.clip_id == 100).unwrap();
        assert!((outgoing.render_end_secs() - 5.0).abs() < 1e-9);
        assert!((outgoing.transition_weight_at(4.5) - 1.0).abs() < 1e-9);
        assert!((outgoing.transition_audio_weight_at(4.5) - 0.5).abs() < 1e-9);
        // Undo the transition; ghost disappears.
        assert!(session.undo().unwrap());
        let sources = session.preview_sources_at(4.5);
        assert_eq!(sources.iter().filter(|s| s.track_index == 0).count(), 1);
        // Transition on the first clip (no previous) errors.
        session.selected_clip = Some(100);
        assert!(session
            .set_selected_transition_kind(Some(TransitionKind::DipToBlack), 1.0)
            .is_err());
    }

    #[test]
    fn legacy_color_effects_stay_adjustable_after_browser_removal() {
        // Single-entry #14 compatibility: a project saved
        // when the effects browser still offered color
        // entries carries brightness/grade in the clip
        // chain. The browser no longer offers them, but
        // loading must not drop them and the inspector
        // chain operations (adjust / toggle / remove, the
        // session methods behind its callbacks) must keep
        // working on them.
        let mut session = session_with_clips();
        {
            let clip = &mut session.editor.project.timelines[0].tracks[0].clips[0];
            let mut brightness = Effect::new(EffectKind::Brightness);
            brightness.set_param(0, 0.2);
            let mut grade = Effect::new(EffectKind::Grade);
            grade.set_param(0, 0.5); // exposure EV
            grade.set_param(1, 0.25); // contrast
            clip.p1.effects = vec![brightness, grade];
        }
        // Round-trip through project JSON, as opening the
        // old file would.
        let json = serde_json::to_string(&session.editor.project).unwrap();
        assert!(json.contains("\"brightness\""));
        assert!(json.contains("\"grade\""));
        let loaded: Project = serde_json::from_str(&json).unwrap();
        session.editor.project = loaded;
        session.selected_clip = Some(100);
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.p1.effects.len(), 2);
        assert_eq!(clip.p1.effects[0].kind, EffectKind::Brightness);
        assert!((clip.p1.effects[0].param(0) - 0.2).abs() < 1e-9);
        assert_eq!(clip.p1.effects[1].kind, EffectKind::Grade);
        assert!((clip.p1.effects[1].param(1) - 0.25).abs() < 1e-9);
        // Inspector chain: adjust a parameter, toggle
        // enabled, remove — none of it silently dropped.
        assert!(session.set_effect_param(0, 0, -0.3).unwrap());
        assert!(session.set_effect_param(1, 8, 0.4).unwrap()); // saturation
        assert!(session.set_effect(0, None, Some(false)).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert!((clip.p1.effects[0].param(0) + 0.3).abs() < 1e-9);
        assert!(!clip.p1.effects[0].enabled);
        assert!((clip.p1.effects[1].param(8) - 0.4).abs() < 1e-9);
        assert!(session.remove_effect(1).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.p1.effects.len(), 1);
        assert_eq!(clip.p1.effects[0].kind, EffectKind::Brightness);
        // Undo restores the removed grade effect.
        assert!(session.undo().unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.p1.effects.len(), 2);
    }

    #[test]
    fn library_items_and_append_media_clip() {
        let mut session = session_with_clips();
        let items = session.library_items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "a");
        assert_eq!(items[0].kind, MediaKind::Video);
        // Append media 900: lands after clip 101 ([4,8)) on the
        // first track, full 10s duration, selected, undoable.
        let clip_id = session.append_media_clip(900).unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.id, clip_id);
        assert_eq!(clip.start_secs, 8.0);
        assert_eq!(clip.duration_secs, 10.0);
        assert!(session.undo().unwrap());
        assert!(session
            .project()
            .active_timeline()
            .unwrap()
            .find_clip(clip_id)
            .is_err());
        // Unknown media id errors instead of panicking.
        assert!(session.append_media_clip(424242).is_err());
    }

    #[test]
    fn clip_at_uses_half_open_intervals() {
        let session = session_with_clips();
        assert_eq!(session.clip_at(0, 0.0), Some(100));
        assert_eq!(session.clip_at(0, 3.99), Some(100));
        assert_eq!(session.clip_at(0, 4.0), Some(101));
        assert_eq!(session.clip_at(0, 8.0), None);
        assert_eq!(session.clip_at(1, 3.0), Some(102));
        assert_eq!(session.clip_at(9, 1.0), None);
    }

    #[test]
    fn preview_source_maps_playhead_to_source_time() {
        let session = session_with_clips();
        // Track 1 wins over track 2 (topmost visible first); clip 100
        // starts at source_in 1.0, so playhead 2.5 -> source 3.5.
        let source = session.preview_source_at(2.5).unwrap();
        assert_eq!(source.clip_id, 100);
        assert_eq!(source.media_id, 900);
        assert!((source.source_time_secs - 3.5).abs() < 1e-9);
        assert!(source.path.ends_with("a.mp4"));
        // Past the end: placeholder (None), not an error.
        assert!(session.preview_source_at(99.0).is_none());
    }

    #[test]
    fn split_and_delete_go_through_commands_with_undo() {
        let mut session = session_with_clips();
        session.playhead_secs = 6.0;
        session.selected_clip = Some(101);
        let right = session.split_at_playhead().unwrap();
        assert_eq!(session.duration_secs(), 8.0);
        assert_eq!(session.selected_clip, Some(right));
        assert!(session.is_dirty());

        session.delete_selected().unwrap();
        assert_eq!(session.duration_secs(), 6.0);
        assert_eq!(session.selected_clip, None);

        assert!(session.undo().unwrap()); // un-delete
        assert!(session.undo().unwrap()); // un-split
        assert_eq!(session.duration_secs(), 8.0);
        assert!(session.redo().unwrap());
        assert!(session.redo().unwrap());
        assert_eq!(session.duration_secs(), 6.0);
    }

    #[test]
    fn split_without_clip_under_playhead_errors() {
        let mut session = session_with_clips();
        session.playhead_secs = 50.0;
        assert!(session.split_at_playhead().is_err());
        assert!(session.delete_selected().is_err());
    }

    #[test]
    fn stored_media_path_relativizes_under_project_dir() {
        let project = Path::new("/home/user/proj/demo.strandcut.json");
        // Stored paths use native separators; normalize for the
        // assertion so it holds on Windows too.
        let norm = |s: String| s.replace('\\', "/");
        assert_eq!(
            norm(stored_media_path(
                Some(project),
                Path::new("/home/user/proj/media/a.mp4")
            )),
            "media/a.mp4"
        );
        assert_eq!(
            norm(stored_media_path(
                Some(project),
                Path::new("/elsewhere/a.mp4")
            )),
            "/elsewhere/a.mp4"
        );
        assert_eq!(
            norm(stored_media_path(None, Path::new("/x/a.mp4"))),
            "/x/a.mp4"
        );
    }

    #[test]
    fn ripple_delete_selected_shifts_and_undoes() {
        let mut session = session_with_clips();
        // Track 1: [0,4) 100, [4,8) 101. Ripple-delete 100.
        session.selected_clip = Some(100);
        session.ripple_delete_selected().unwrap();
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 0.0);
        // Track 2 clip untouched.
        assert_eq!(timeline.find_clip(102).unwrap().1.start_secs, 2.0);
        assert_eq!(session.selected_clip, None);
        assert!(session.undo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 0.0);
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
        assert!(session.ripple_delete_selected().is_err()); // no selection
    }

    #[test]
    fn title_add_edit_overlay_and_preview_skips_text() {
        let mut session = session_with_clips();
        session.playhead_secs = 1.0;
        let title_id = session.add_title_at_playhead("你好").unwrap();
        // Titles track created on top.
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.tracks[0].name, TITLE_TRACK_NAME);
        assert_eq!(session.selected_clip, Some(title_id));
        // Overlay lookup + preview still finds the media clip below.
        assert_eq!(session.title_at(2.0).unwrap().id, title_id);
        assert!(session.title_at(5.0).is_none());
        assert_eq!(session.preview_source_at(2.0).unwrap().clip_id, 100);
        // Overlapping second title is rejected.
        session.playhead_secs = 2.0;
        assert!(session.add_title_at_playhead("overlap").is_err());
        // Edit text/style through the command layer.
        session.selected_clip = Some(title_id);
        let style = TextStyle {
            font_size_px: 72.0,
            color: "#FFCC00".into(),
            ..Default::default()
        };
        session
            .update_selected_title("新标题".into(), style)
            .unwrap();
        let title = session.title_at(2.0).unwrap();
        assert_eq!(title.text.as_deref(), Some("新标题"));
        assert_eq!(title.title_style().font_size_px, 72.0);
        assert!(session.undo().unwrap());
        assert_eq!(session.title_at(2.0).unwrap().text.as_deref(), Some("你好"));
    }

    #[test]
    fn drag_move_and_trim_commit_as_single_undo_steps() {
        let mut session = session_with_clips();
        // Track 1: 100 [0,4) src_in 1, 101 [4,8). Track 2: 102 [2,6).
        // Move 101 within track 1 to 10.
        assert!(session.move_clip(101, 0, 10.0).unwrap());
        assert!(session.is_dirty());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 10.0);
        // No-op move: no undo step.
        assert!(!session.move_clip(101, 0, 10.0).unwrap());
        // Cross-track move 101 -> track 2 at 8 (after 102 [2,6)).
        assert!(session.move_clip(101, 1, 8.0).unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.tracks[1].clips.len(), 2);
        // Overlapping drop rejected by core, state unchanged.
        assert!(session.move_clip(101, 1, 3.0).is_err());
        // Trim 100 left edge: [0,4) src 1 -> [0.5,4) src 1.5.
        assert!(session.trim_clip(100, (0.5, 3.5, 1.5)).unwrap());
        // No-op trim.
        assert!(!session.trim_clip(100, (0.5, 3.5, 1.5)).unwrap());

        // Three undos revert trim, cross-track move, move — in order.
        assert!(session.undo().unwrap());
        assert!(session.undo().unwrap());
        assert!(session.undo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().1.start_secs, 0.0);
        assert_eq!(timeline.find_clip(100).unwrap().1.source_in_secs, 1.0);
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
        assert_eq!(timeline.tracks[0].clips.len(), 2);
        // Redo all three.
        assert!(session.redo().unwrap());
        assert!(session.redo().unwrap());
        assert!(session.redo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 8.0);
        assert_eq!(timeline.tracks[1].clips.len(), 2);
    }

    #[test]
    fn drag_cross_track_legality_enforced_in_session() {
        let mut session = session_with_clips();
        session.playhead_secs = 20.0;
        let title_id = session.add_title_at_playhead("T").unwrap();
        // Titles track is now row 0; media rows shifted down.
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.tracks[0].name, TITLE_TRACK_NAME);
        // Title cannot move to a media track.
        assert!(session.move_clip(title_id, 1, 30.0).is_err());
        // Media cannot move onto the Titles track.
        assert!(session.move_clip(100, 0, 30.0).is_err());
        // Title moves within the Titles track fine.
        assert!(session.move_clip(title_id, 0, 25.0).unwrap());
        assert!(session.undo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(title_id).unwrap().1.start_secs, 20.0);
    }

    #[test]
    fn subtitle_add_import_overlap_skip_export_and_undo() {
        let mut session = session_with_clips();
        session.playhead_secs = 1.0;
        let cue_id = session.add_subtitle_at_playhead("第一句").unwrap();
        // Subtitles track created (no Titles track yet -> on top).
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.tracks[0].name, SUBTITLE_TRACK_NAME);
        assert_eq!(session.selected_clip, Some(cue_id));
        assert_eq!(session.subtitle_at(2.0).unwrap().id, cue_id);
        assert!(session.subtitle_at(3.5).is_none());
        // Preview still finds media below the subtitle track.
        assert_eq!(session.preview_source_at(2.0).unwrap().clip_id, 100);
        // Overlapping add rejected.
        session.playhead_secs = 2.0;
        assert!(session.add_subtitle_at_playhead("overlap").is_err());

        // Import: one overlapping the existing cue [1,3), one
        // overlapping an earlier imported cue, two clean.
        let cues = vec![
            strandcut_core::SubtitleCue {
                start_secs: 2.0,
                end_secs: 4.0,
                text: "overlap existing".into(),
            },
            strandcut_core::SubtitleCue {
                start_secs: 4.0,
                end_secs: 5.0,
                text: "second".into(),
            },
            strandcut_core::SubtitleCue {
                start_secs: 4.5,
                end_secs: 5.5,
                text: "overlap imported".into(),
            },
            strandcut_core::SubtitleCue {
                start_secs: 6.0,
                end_secs: 7.0,
                text: "third\n两行".into(),
            },
        ];
        let (added, skipped) = session.import_subtitle_cues(&cues).unwrap();
        assert_eq!((added, skipped), (2, 2));
        let exported = session.subtitle_cues();
        assert_eq!(exported.len(), 3);
        assert_eq!(exported[0].text, "第一句");
        assert_eq!(exported[2].text, "third\n两行");
        // Import is ONE undo step.
        assert!(session.undo().unwrap());
        assert_eq!(session.subtitle_cues().len(), 1);
        assert!(session.redo().unwrap());
        assert_eq!(session.subtitle_cues().len(), 3);
        // Edit a cue through the title editor path.
        session.selected_clip = Some(cue_id);
        session
            .update_selected_title(
                "改过的字幕".into(),
                strandcut_core::TextStyle::subtitle_default(),
            )
            .unwrap();
        assert_eq!(session.subtitle_cues()[0].text, "改过的字幕");
        // Subtitle clip cannot move to a media track.
        let media_row = session
            .project()
            .active_timeline()
            .unwrap()
            .tracks
            .iter()
            .position(|t| t.name != SUBTITLE_TRACK_NAME && t.name != TITLE_TRACK_NAME)
            .unwrap();
        assert!(session.move_clip(cue_id, media_row, 10.0).is_err());
    }

    #[test]
    fn set_selected_speed_rescales_coalesces_and_rejects_overlap() {
        let mut session = session_with_clips();
        // Clip 100 [0,4) src_in 1, next clip at 4: slowing to
        // 0.5x would grow to 8s and overlap -> explicit error.
        session.selected_clip = Some(100);
        let err = session.set_selected_speed(0.5).unwrap_err();
        assert!(err.contains("overlap"), "{err}");
        // 2x: duration halves, source span preserved (4s).
        assert!(session.set_selected_speed(2.0).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.duration_secs, 2.0);
        assert_eq!(clip.p1.speed, 2.0);
        assert!((clip.source_span_secs() - 4.0).abs() < 1e-9);
        assert!((clip.source_time_at(1.0) - 3.0).abs() < 1e-9);
        // Slider coalescing: immediate second edit amends the
        // same undo step (back to 1x restores 4s).
        assert!(session.set_selected_speed(1.0).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.duration_secs, 4.0);
        assert!(session.undo().unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.duration_secs, 4.0);
        assert_eq!(clip.p1.speed, 1.0);
        // No further undo for the coalesced edit.
        assert!(!session.can_undo() || session.undo().unwrap());
        // Speed on a subtitle clip errors explicitly.
        session.playhead_secs = 1.0;
        let cue_id = session.add_subtitle_at_playhead("cue").unwrap();
        session.selected_clip = Some(cue_id);
        assert!(session.set_selected_speed(2.0).is_err());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-session-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn legacy_scrubline_project_opens_and_saves_as_strandcut() {
        let dir = temp_dir("legacy-ext");
        let old_path = dir.join("demo.scrubline.json");
        let mut session = session_with_clips();
        session.save_as(&old_path).unwrap();
        assert!(old_path.exists());
        let mut reopened = Session::open(&old_path).unwrap();
        let saved = reopened.save().unwrap();
        assert_eq!(saved, dir.join("demo.strandcut.json"));
        assert!(saved.exists());
        assert_eq!(reopened.project_path.as_deref(), Some(saved.as_path()));
        assert_eq!(
            ensure_project_extension(&dir.join("x.scrubline.json")),
            dir.join("x.strandcut.json")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autosave_debounce_recovery_offer_and_manual_save_clears() {
        let dir = temp_dir("autosave");
        let project_path = dir.join("demo.strandcut.json");
        let mut session = session_with_clips();
        session.set_data_dir_override(dir.join("data"));
        session.save_as(&project_path).unwrap();
        assert!(!session.is_dirty());

        // Edit -> dirty; autosave not due immediately, due
        // after the ~1s quiet interval. Snapshot IO runs on
        // the worker: flush before asserting files.
        session.selected_clip = Some(100);
        session.delete_selected().unwrap();
        assert!(session.is_dirty());
        let now = Instant::now();
        assert!(!session.autosave_if_due(now).unwrap());
        assert!(session
            .autosave_if_due(now + std::time::Duration::from_secs(3))
            .unwrap());
        assert!(session.flush_autosave().unwrap().is_ok());
        let recovery = crate::autosave::recovery_path_for(&project_path);
        assert!(recovery.exists(), "legacy mirror written");
        let journal = session.journal_dir().unwrap();
        assert_eq!(crate::autosave::list_snapshots(&journal).len(), 1);
        // Still dirty (project file not saved), no rewrite until edit.
        assert!(session.is_dirty());
        assert!(!session
            .autosave_if_due(now + std::time::Duration::from_secs(60))
            .unwrap());

        // Simulate crash (drop without clean shutdown: the
        // lock file stays, holder gone) + reopen: recovery
        // offered, accept restores the post-delete state.
        std::thread::sleep(std::time::Duration::from_millis(20));
        crate::autosave::write_recovery(session.project(), &recovery).unwrap();
        drop(session);
        let mut reopened = Session::open(&project_path).unwrap();
        reopened.set_data_dir_override(dir.join("data"));
        assert_eq!(reopened.pending_recovery(), Some(recovery.as_path()));
        // While the offer is pending, autosave writes nothing
        // (it must not overwrite the offered snapshot).
        reopened.playhead_secs = 0.0;
        assert!(!reopened
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
            .unwrap());
        reopened.accept_recovery().unwrap();
        assert!(reopened.is_dirty());
        assert!(reopened
            .project()
            .active_timeline()
            .unwrap()
            .find_clip(100)
            .is_err());
        // Manual save clears journal + legacy mirror.
        reopened.save().unwrap();
        assert!(!reopened.is_dirty());
        assert!(!recovery.exists());
        assert!(crate::autosave::list_snapshots(&journal).is_empty());

        // Dismiss path: legacy-only recovery (older build, no
        // journal) is still offered; dismiss deletes it.
        std::thread::sleep(std::time::Duration::from_millis(20));
        crate::autosave::write_recovery(reopened.project(), &recovery).unwrap();
        drop(reopened);
        let mut reopened2 = Session::open(&project_path).unwrap();
        reopened2.set_data_dir_override(dir.join("data"));
        assert_eq!(reopened2.pending_recovery(), Some(recovery.as_path()));
        reopened2.dismiss_recovery().unwrap();
        assert!(!recovery.exists());
        assert!(reopened2.pending_recovery().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untitled_autosave_and_recovery_offer() {
        let dir = temp_dir("untitled");
        let mut session = Session::new_project("untitled");
        session.set_data_dir_override(dir.clone());
        assert!(session.pending_recovery().is_none());
        session.playhead_secs = 0.0;
        session.add_title_at_playhead("draft").unwrap();
        let now = Instant::now();
        assert!(session
            .autosave_if_due(now + std::time::Duration::from_secs(3))
            .unwrap());
        assert!(session.flush_autosave().unwrap().is_ok());
        let recovery = crate::autosave::untitled_recovery_path(&dir);
        assert!(recovery.exists());

        // Crash (drop) + restart offers the untitled draft.
        drop(session);
        let mut restarted = Session::new_project("untitled");
        restarted.set_data_dir_override(dir.clone());
        assert_eq!(restarted.pending_recovery(), Some(recovery.as_path()));
        restarted.accept_recovery().unwrap();
        assert!(restarted.is_dirty());
        assert_eq!(
            restarted.title_at(1.0).unwrap().text.as_deref(),
            Some("draft")
        );
        // Save As clears the untitled journal + legacy slot.
        restarted
            .save_as(&dir.join("saved.strandcut.json"))
            .unwrap();
        assert!(!recovery.exists());
        assert!(!restarted.is_dirty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_live_owner_clean_shutdown_and_pending_preservation() {
        let dir = temp_dir("journal-live");
        let data = dir.join("data");
        // Session A edits + autosaves (claims the slot).
        let mut a = Session::new_project("a");
        a.set_data_dir_override(data.clone());
        a.add_title_at_playhead("draft").unwrap();
        assert!(a
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
            .unwrap());
        assert!(a.flush_autosave().unwrap().is_ok());
        let journal = a.journal_dir().unwrap();
        assert!(crate::autosave::lock_is_live(&journal));

        // Session B (same slot, A alive): no recovery offer,
        // and its autosave fails explicitly instead of racing.
        let mut b = Session::new_project("b");
        b.set_data_dir_override(data.clone());
        assert!(
            b.pending_recovery().is_none(),
            "live owner suppresses offer"
        );
        b.add_title_at_playhead("other").unwrap();
        let err = b
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
            .unwrap_err();
        assert_eq!(err, crate::autosave::JOURNAL_LOCKED_ERROR);
        // Reported once per edit: immediate retry is quiet.
        assert!(!b
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
            .unwrap());
        drop(b);

        // Clean shutdown with dirty work discarded: journal +
        // legacy cleared, lock file removed, nothing offered.
        a.shutdown_clean();
        a.shutdown_clean(); // idempotent
        assert!(crate::autosave::list_snapshots(&journal).is_empty());
        assert!(!journal.join(crate::autosave::JOURNAL_LOCK_NAME).exists());
        let mut c = Session::new_project("c");
        c.set_data_dir_override(data.clone());
        assert!(c.pending_recovery().is_none());

        // Undecided offer survives a clean exit: crash, start,
        // close without deciding, start again -> re-offered.
        c.add_title_at_playhead("keep").unwrap();
        assert!(c
            .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
            .unwrap());
        assert!(c.flush_autosave().unwrap().is_ok());
        drop(c); // crash
        let mut d = Session::new_project("d");
        d.set_data_dir_override(data.clone());
        assert!(d.pending_recovery().is_some());
        d.shutdown_clean(); // clean exit, still undecided
        assert_eq!(
            crate::autosave::journal_meta_state(&journal).as_deref(),
            Some("pending")
        );
        let mut e = Session::new_project("e");
        e.set_data_dir_override(data.clone());
        assert!(e.pending_recovery().is_some(), "offer preserved");
        e.dismiss_recovery().unwrap();
        assert!(crate::autosave::list_snapshots(&journal).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autosave_config_clamps_prunes_and_failure_retries_are_bounded() {
        let dir = temp_dir("journal-config");
        let data = dir.join("data");
        let mut session = Session::new_project("cfg");
        session.set_data_dir_override(data);
        assert_eq!(session.autosave_config(), (1, 5));
        session.set_autosave_config(0, 0);
        assert_eq!(session.autosave_config(), (1, 1));
        session.set_autosave_config(999_999, 999);
        assert_eq!(session.autosave_config(), (3600, 50));
        session.set_autosave_config(1, 2);

        // Ring honors the configured version count.
        for text in ["one", "two", "three"] {
            session.playhead_secs = session.duration_secs();
            session.add_title_at_playhead(text).unwrap();
            assert!(session
                .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
                .unwrap());
            assert!(session.flush_autosave().unwrap().is_ok());
        }
        let journal = session.journal_dir().unwrap();
        assert_eq!(crate::autosave::list_snapshots(&journal).len(), 2);
        // Shrinking the ring prunes via the worker.
        session.set_autosave_config(1, 1);
        session.flush_autosave();
        assert_eq!(crate::autosave::list_snapshots(&journal).len(), 1);
        // Poll with nothing queued is quiet.
        assert!(session.poll_autosave_result().is_none());

        // Legacy mirror blocked: snapshot job fails, debounce
        // re-arms for a bounded number of retries, then stops
        // until the next edit. Journal snapshot still lands.
        let legacy = session.recovery_target().unwrap();
        std::fs::remove_file(&legacy).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        session.playhead_secs = session.duration_secs();
        session.add_title_at_playhead("retry").unwrap();
        for attempt in 0..4 {
            assert!(
                session
                    .autosave_if_due(Instant::now() + std::time::Duration::from_secs(3))
                    .unwrap(),
                "attempt {attempt} queued"
            );
            assert!(session.flush_autosave().unwrap().is_err());
        }
        assert!(
            !session
                .autosave_if_due(Instant::now() + std::time::Duration::from_secs(60))
                .unwrap(),
            "retry budget exhausted until next edit"
        );
        assert!(session.is_dirty());
        std::fs::remove_dir_all(&legacy).unwrap();
        session.shutdown_clean();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dialog_path_helpers() {
        assert_eq!(
            ensure_project_extension(Path::new("/p/demo")),
            PathBuf::from("/p/demo.strandcut.json")
        );
        assert_eq!(
            ensure_project_extension(Path::new("/p/demo.strandcut.json")),
            PathBuf::from("/p/demo.strandcut.json")
        );
        assert_eq!(
            ensure_mp4_extension(Path::new("/p/out")),
            PathBuf::from("/p/out.mp4")
        );
        assert_eq!(
            ensure_mp4_extension(Path::new("/p/out.MP4")),
            PathBuf::from("/p/out.MP4")
        );
        assert_eq!(clip_display_name(Path::new("/m/my clip.mp4")), "my clip");
    }

    #[test]
    fn set_canvas_undoable_dirty_and_validated() {
        let mut session = Session::new_project("test");
        assert_eq!(session.canvas(), (1920, 1080, 30.0));
        assert!(!session.is_dirty());
        // Unchanged: no-op, no dirty, no undo step.
        assert!(!session.set_canvas(1920, 1080, 30.0).unwrap());
        assert!(!session.is_dirty());
        assert!(!session.can_undo());
        // Change: applied, dirty, one undo step.
        assert!(session.set_canvas(1080, 1920, 24.0).unwrap());
        assert_eq!(session.canvas(), (1080, 1920, 24.0));
        assert!(session.is_dirty());
        assert!(session.undo().unwrap());
        assert_eq!(session.canvas(), (1920, 1080, 30.0));
        assert!(session.redo().unwrap());
        assert_eq!(session.canvas(), (1080, 1920, 24.0));
        // Odd dims rejected, canvas untouched.
        assert!(session.set_canvas(1079, 1920, 24.0).is_err());
        assert_eq!(session.canvas(), (1080, 1920, 24.0));
    }

    #[test]
    fn export_preferences_persist_in_project_and_mark_dirty() {
        let mut session = Session::new_project("test");
        assert_eq!(session.export_preferences(), ExportPreferences::default());
        let prefs = ExportPreferences {
            resolution: strandcut_core::ExportResolution::P720,
            fps: Some(24.0),
            crf: 26,
            ..Default::default()
        };
        assert!(session.set_export_preferences(prefs.clone()).unwrap());
        assert!(session.is_dirty());
        assert_eq!(session.export_preferences(), prefs);
        // Same value again: no-op.
        assert!(!session.set_export_preferences(prefs).unwrap());
        // Invalid CRF rejected.
        let bad = ExportPreferences {
            crf: 40,
            ..Default::default()
        };
        assert!(session.set_export_preferences(bad).is_err());
    }

    #[test]
    fn match_canvas_without_video_media_errors() {
        let mut session = Session::new_project("test");
        assert!(session.match_canvas_to_first_media().is_err());
        assert_eq!(session.canvas(), (1920, 1080, 30.0));
    }

    fn ffmpeg_available() -> bool {
        ["ffmpeg", "ffprobe"].iter().all(|bin| {
            std::process::Command::new(bin)
                .arg("-version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
    }

    fn run_ffmpeg(args: &[&str], output: &Path) {
        let status = std::process::Command::new("ffmpeg")
            .arg("-y")
            .args(args)
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success(), "ffmpeg synth failed for {output:?}");
    }

    /// 1s sine wav (TTS stand-in).
    fn synth_wav(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        run_ffmpeg(
            &["-f", "lavfi", "-i", "sine=frequency=440:duration=1"],
            &path,
        );
        path
    }

    /// 2s test-pattern mp4 with audio (denoise/matting stand-in).
    fn synth_mp4(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        run_ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=30:duration=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ],
            &path,
        );
        path
    }

    #[test]
    fn voiceover_lands_on_bottom_track_reuses_it_and_undoes() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg not available; skipping voiceover test");
            return;
        }
        let dir = temp_dir("voiceover");
        let wav = synth_wav(&dir, "tts-1.wav");
        let mut session = session_with_clips();
        assert_eq!(session.project().timelines[0].tracks.len(), 2);

        let clip_id = session.add_voiceover_clip(&wav, 2.0, "VO line 1").unwrap();
        let timeline = &session.project().timelines[0];
        // New Voiceover track at the bottom (end of the list).
        assert_eq!(timeline.tracks.len(), 3);
        let track = timeline.tracks.last().unwrap();
        assert_eq!(track.name, VOICEOVER_TRACK_NAME);
        assert_eq!(track.clips.len(), 1);
        let clip = &track.clips[0];
        assert_eq!(clip.id, clip_id);
        assert_eq!(clip.kind, ClipKind::Audio);
        assert_eq!(clip.name, "VO line 1");
        assert_eq!(clip.start_secs, 2.0);
        assert!(
            (clip.duration_secs - 1.0).abs() < 0.1,
            "{}",
            clip.duration_secs
        );
        assert!(clip.media_id.is_some());
        assert_eq!(session.selected_clip, Some(clip_id));
        assert!(session.is_dirty());
        // Library entry registered for the generated file.
        assert_eq!(session.project().media.len(), 3);

        // Second voiceover reuses the track; empty name falls
        // back to the file stem.
        let wav2 = synth_wav(&dir, "tts-2.wav");
        session.add_voiceover_clip(&wav2, 4.0, "").unwrap();
        let timeline = &session.project().timelines[0];
        assert_eq!(timeline.tracks.len(), 3);
        let track = timeline.tracks.last().unwrap();
        assert_eq!(track.clips.len(), 2);
        assert!(track.clips.iter().any(|c| c.name == "tts-2"));

        // Undo removes clips one step at a time; the (now empty)
        // Voiceover track stays — track creation is not a
        // command (known limitation, same as Titles).
        assert!(session.undo().unwrap());
        assert!(session.undo().unwrap());
        let track = session.project().timelines[0].tracks.last().unwrap();
        assert_eq!(track.name, VOICEOVER_TRACK_NAME);
        assert!(track.clips.is_empty());
        assert!(session.redo().unwrap());
        assert_eq!(
            session.project().timelines[0]
                .tracks
                .last()
                .unwrap()
                .clips
                .len(),
            1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voiceover_overlap_and_bad_position_rejected_without_moving() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg not available; skipping voiceover overlap test");
            return;
        }
        let dir = temp_dir("voiceover-overlap");
        let wav = synth_wav(&dir, "tts.wav");
        let mut session = session_with_clips();
        session.add_voiceover_clip(&wav, 2.0, "VO").unwrap();
        let media_len = session.project().media.len();

        // Overlapping placement: error, existing clip unmoved,
        // no orphan library entry, no extra clip.
        assert!(session.add_voiceover_clip(&wav, 2.5, "VO 2").is_err());
        let track = session.project().timelines[0].tracks.last().unwrap();
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.clips[0].start_secs, 2.0);
        assert_eq!(session.project().media.len(), media_len);

        // Adjacent (touching) placement is fine.
        session.add_voiceover_clip(&wav, 3.0, "VO 2").unwrap();
        assert_eq!(
            session.project().timelines[0]
                .tracks
                .last()
                .unwrap()
                .clips
                .len(),
            2
        );

        // Negative / NaN positions rejected before probing.
        assert!(session.add_voiceover_clip(&wav, -1.0, "x").is_err());
        assert!(session.add_voiceover_clip(&wav, f64::NAN, "x").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separated_stems_land_aligned_mute_and_undo() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg not available; skipping separation test");
            return;
        }
        let dir = temp_dir("separated");
        let vocals = synth_wav(&dir, "a-vocals.wav");
        let acc = synth_wav(&dir, "a-accompaniment.wav");
        let mut session = session_with_clips();
        // Give clip 100 a speed + volume the stems inherit.
        {
            let clip = &mut session.editor.project.timelines[0].tracks[0].clips[0];
            clip.p1.speed = 2.0;
            clip.p1.volume = 0.5;
        }
        let (vocals_id, acc_id) = session
            .add_separated_clips(100, &vocals, &acc, true, "人声", "伴奏")
            .unwrap();
        let timeline = &session.project().timelines[0];
        let names: Vec<&str> = timeline.tracks.iter().map(|t| t.name.as_str()).collect();
        let vocals_at = names.iter().position(|n| *n == VOCALS_TRACK_NAME).unwrap();
        let acc_at = names
            .iter()
            .position(|n| *n == ACCOMPANIMENT_TRACK_NAME)
            .unwrap();
        assert!(vocals_at < acc_at, "vocals above accompaniment: {names:?}");
        let vocals_clip = &timeline.tracks[vocals_at].clips[0];
        assert_eq!(vocals_clip.id, vocals_id);
        assert_eq!(vocals_clip.name, "clip-100 人声");
        assert_eq!(vocals_clip.start_secs, 0.0);
        assert_eq!(vocals_clip.duration_secs, 4.0);
        assert_eq!(vocals_clip.p1.speed, 2.0);
        assert_eq!(vocals_clip.p1.volume, 0.5);
        let acc_clip = &timeline.tracks[acc_at].clips[0];
        assert_eq!(acc_clip.id, acc_id);
        assert_eq!(acc_clip.name, "clip-100 伴奏");
        // Original muted; display order puts stems last.
        assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.0);
        let order = display_track_order(timeline);
        assert_eq!(order[order.len() - 2], vocals_at);
        assert_eq!(order[order.len() - 1], acc_at);
        assert_eq!(session.selected_clip, Some(vocals_id));

        // Re-separating the same range overlaps: explicit
        // error, no new clips.
        let err = session
            .add_separated_clips(100, &vocals, &acc, true, "vocals", "accompaniment")
            .unwrap_err();
        assert!(err.contains("would overlap clip"), "{err}");

        // One undo removes both stems and un-mutes; redo
        // reapplies the whole batch.
        assert!(session.undo().unwrap());
        let timeline = &session.project().timelines[0];
        assert!(timeline.tracks[vocals_at].clips.is_empty());
        assert!(timeline.tracks[acc_at].clips.is_empty());
        assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.5);
        assert!(session.redo().unwrap());
        let timeline = &session.project().timelines[0];
        assert_eq!(timeline.tracks[vocals_at].clips.len(), 1);
        assert_eq!(timeline.tracks[0].clips[0].p1.volume, 0.0);

        // Unknown original clip and silent stem file error.
        assert!(session
            .add_separated_clips(999, &vocals, &acc, false, "v", "a")
            .is_err());
        let silent = dir.join("silent.wav");
        std::fs::write(&silent, b"not audio").unwrap();
        assert!(session
            .add_separated_clips(101, &silent, &acc, false, "v", "a")
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_selected_media_undo_restores_original() {
        if !ffmpeg_available() {
            eprintln!("ffmpeg not available; skipping replace-media test");
            return;
        }
        let dir = temp_dir("replace-media");
        let generated = synth_mp4(&dir, "a-denoised.mp4");
        let mut session = session_with_clips();
        // Clip 100 [0,4) on media 900 ("a.mp4"), source_in 1.0.
        session.selected_clip = Some(100);

        // Keep source_in: full-length replacement.
        session.replace_selected_media(&generated, false).unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        let new_media_id = clip.media_id.unwrap();
        assert_ne!(new_media_id, 900);
        assert_eq!(clip.name, "a-denoised");
        assert_eq!(clip.source_in_secs, 1.0);
        assert_eq!((clip.start_secs, clip.duration_secs), (0.0, 4.0));
        assert_eq!(clip.kind, ClipKind::Video);
        assert!(session.is_dirty());
        // Original library entry untouched.
        assert!(session.project().media.iter().any(|m| m.id == 900));
        // Selected-media info resolves the new file absolutely.
        let (info_clip, info_path) = session.selected_media_info().unwrap();
        assert_eq!(info_clip.id, 100);
        assert_eq!(info_path, generated);

        // One undo restores original media, name and source_in.
        assert!(session.undo().unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.media_id, Some(900));
        assert_eq!(clip.name, "clip-100");
        assert_eq!(clip.source_in_secs, 1.0);
        assert!(session.redo().unwrap());
        assert_eq!(
            session.selected_clip().unwrap().1.media_id,
            Some(new_media_id)
        );

        // Reset source_in: generated file trimmed to clip span.
        session.replace_selected_media(&generated, true).unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.source_in_secs, 0.0);
        assert!(session.undo().unwrap());
        assert_eq!(session.selected_clip().unwrap().1.source_in_secs, 1.0);

        // Title/subtitle selection and no selection error out.
        session.playhead_secs = 10.0;
        let title_id = session.add_title_at_playhead("hello").unwrap();
        session.selected_clip = Some(title_id);
        assert_eq!(session.selected_clip_text().as_deref(), Some("hello"));
        assert!(session.selected_media_info().is_none());
        assert!(session.replace_selected_media(&generated, false).is_err());
        session.selected_clip = None;
        assert!(session.selected_clip_text().is_none());
        assert!(session.replace_selected_media(&generated, false).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_media_dir_saved_and_untitled() {
        let dir = temp_dir("generated-dir");

        // Untitled: generated/ under the (overridden) data dir,
        // and the getter does not create it.
        let mut session = Session::new_project("untitled");
        session.set_data_dir_override(dir.clone());
        assert_eq!(session.generated_media_dir(), dir.join("generated"));
        assert!(!dir.join("generated").exists());

        // Saved: <stem>.strandcut-media beside the project file
        // (only the .strandcut.json suffix is stripped).
        session.save_as(&dir.join("demo.strandcut.json")).unwrap();
        assert_eq!(
            session.generated_media_dir(),
            dir.join("demo.strandcut-media")
        );
        assert!(!dir.join("demo.strandcut-media").exists());
        session
            .save_as(&dir.join("my.proj.strandcut.json"))
            .unwrap();
        assert_eq!(
            session.generated_media_dir(),
            dir.join("my.proj.strandcut-media")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn display_order_media_first_then_named_tracks() {
        let mut session = Session::new_project("test");
        session.add_title_at_playhead("t").unwrap();
        session.add_subtitle_at_playhead("s").unwrap();
        let timeline = session.project().active_timeline().unwrap();
        let names: Vec<&str> = display_track_order(timeline)
            .iter()
            .map(|&i| timeline.tracks[i].name.as_str())
            .collect();
        // Media track pinned top; titles/subtitles below even
        // though model order keeps titles first for compositing.
        assert_eq!(names.first().copied(), Some("Track 1"));
        assert_eq!(names[1], TITLE_TRACK_NAME);
        assert_eq!(names[2], SUBTITLE_TRACK_NAME);
    }

    #[test]
    fn toggle_track_flag_undoable() {
        let mut session = Session::new_project("test");
        let flags = |s: &Session| {
            let t = &s.project().active_timeline().unwrap().tracks[0];
            (t.visible, t.muted)
        };
        assert_eq!(flags(&session), (true, false));
        session.toggle_track_flag(0, true).unwrap();
        assert_eq!(flags(&session), (false, false));
        session.toggle_track_flag(0, false).unwrap();
        assert_eq!(flags(&session), (false, true));
        assert!(session.undo().unwrap());
        assert_eq!(flags(&session), (false, false));
        assert!(session.undo().unwrap());
        assert_eq!(flags(&session), (true, false));
        assert!(session.toggle_track_flag(99, true).is_err());
    }
    #[test]
    fn markers_qw_nudge_and_history_session_ops() {
        let mut session = session_with_clips();
        // Markers: add at playhead + explicit, navigate, edit, delete.
        session.playhead_secs = 2.0;
        let m1 = session
            .add_marker_at_playhead("intro".into(), "#FFCC00".into())
            .unwrap();
        let m2 = session
            .add_marker(6.0, 1.0, "outro".into(), "#33CCFF".into())
            .unwrap();
        assert_eq!(session.markers().len(), 2);
        assert_eq!(session.next_marker_time(), Some(6.0));
        assert_eq!(session.prev_marker_time(), None);
        session.playhead_secs = 6.0;
        assert_eq!(session.prev_marker_time(), Some(2.0));
        assert_eq!(session.next_marker_time(), None);
        let mut edited = session.markers()[0].clone();
        edited.name = "opening".into();
        edited.duration_secs = 0.5;
        session.update_marker(edited).unwrap();
        assert_eq!(session.markers()[0].name, "opening");
        // No-op update creates no history step.
        let steps = session.history().len();
        let same = session.markers()[0].clone();
        session.update_marker(same).unwrap();
        assert_eq!(session.history().len(), steps);
        session.delete_marker(m2).unwrap();
        assert_eq!(session.markers().len(), 1);
        assert!(session.delete_marker(m2).is_err());
        assert!(session.undo().unwrap());
        assert_eq!(session.markers().len(), 2);
        let _ = m1;

        // Q: select clip 100 [0,4) source_in 1, playhead 1.
        session.selected_clip = Some(100);
        session.playhead_secs = 1.0;
        session.ripple_trim_selected_head().unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(
            (clip.start_secs, clip.duration_secs, clip.source_in_secs),
            (0.0, 3.0, 2.0)
        );
        // Clip 101 shifted 4 -> 3; track 2 untouched.
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 3.0);
        assert_eq!(timeline.find_clip(102).unwrap().1.start_secs, 2.0);
        assert!(session.undo().unwrap());
        // W: tail to playhead 3.
        session.playhead_secs = 3.0;
        session.ripple_trim_selected_tail().unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!((clip.start_secs, clip.duration_secs), (0.0, 3.0));
        assert!(session.undo().unwrap());
        // Playhead outside / too-close trims are explicit errors.
        session.playhead_secs = 9.0;
        assert!(session.ripple_trim_selected_head().is_err());
        session.playhead_secs = 3.95;
        assert!(session.ripple_trim_selected_head().is_err());
        session.selected_clip = None;
        assert!(session.ripple_trim_selected_tail().is_err());

        // Nudge: clip 102 [2,6) on track 2, +-1 frame at 30fps.
        session.selected_clip = Some(102);
        assert!(session.nudge_selected(1).unwrap());
        let start = session.selected_clip().unwrap().1.start_secs;
        assert!((start - (2.0 + 1.0 / 30.0)).abs() < 1e-9);
        assert!(session.nudge_selected(-1).unwrap());
        assert!(!session.nudge_selected(0).unwrap());
        // Nudge into the neighbour / before 0 fails explicitly.
        session.selected_clip = Some(100);
        assert!(session.nudge_selected(-1).is_err());
        assert!(session.nudge_selected(30).is_err()); // into clip 101

        // History jump through the session.
        let total = session.history().len();
        assert!(total > 0);
        assert_eq!(session.jump_to_history(0).unwrap(), total);
        assert!(session.markers().is_empty());
        assert_eq!(session.jump_to_history(total).unwrap(), total);
        assert_eq!(session.markers().len(), 2);
        assert!(session.jump_to_history(total + 1).is_err());
    }
    #[test]
    fn source_monitor_marks_patch_and_three_point_edits() {
        let mut session = session_with_clips();
        // No source yet: marks and edits fail explicitly.
        assert!(session.mark_source_in().is_err());
        assert!(session.insert_source_at_playhead().is_err());
        let item = session.select_source_media(900).unwrap();
        assert_eq!(item.name, "a");
        assert!(session.source.source_active);
        assert_eq!(session.source_duration_secs(), Some(10.0));
        assert_eq!(session.source_range().unwrap(), (0.0, 10.0));
        // Mark in at 2, out at 5; re-marking in past out clears out.
        session.set_source_position(2.0);
        session.mark_source_in().unwrap();
        session.set_source_position(5.0);
        session.mark_source_out().unwrap();
        assert_eq!(session.source_range().unwrap(), (2.0, 5.0));
        session.set_source_position(6.0);
        session.mark_source_in().unwrap();
        assert_eq!(session.source.out_secs, None);
        session.clear_source_marks();
        session.set_source_position(2.0);
        session.mark_source_in().unwrap();
        session.set_source_position(5.0);
        session.mark_source_out().unwrap();
        // Playback advances to the out mark and stops.
        session.set_source_position(4.5);
        session.source.playing = true;
        assert!(session.advance_source_playback(0.25));
        assert!(!session.advance_source_playback(1.0));
        assert_eq!(session.source.position_secs, 5.0);
        assert!(!session.source.playing);
        // Patch: default first media track; cycle to Track 2 and back.
        assert_eq!(session.target_track_name(true), "Track 1");
        assert_eq!(session.cycle_target_track(true).unwrap(), "Track 2");
        assert_eq!(session.target_track_name(true), "Track 2");
        assert_eq!(session.cycle_target_track(true).unwrap(), "Track 1");
        // Insert 3s range at playhead 4 on Track 1: 101 shifts to 7.
        session.playhead_secs = 4.0;
        let inserted = session.insert_source_at_playhead().unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.id, inserted);
        assert_eq!(
            (clip.start_secs, clip.duration_secs, clip.source_in_secs),
            (4.0, 3.0, 2.0)
        );
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 7.0);
        assert!(session.undo().unwrap());
        // Overwrite at 4 replaces [4,7) of clip 101.
        session.overwrite_source_at_playhead().unwrap();
        let timeline = session.project().active_timeline().unwrap();
        let (_, tail) = timeline.find_clip(101).unwrap();
        assert_eq!(
            (tail.start_secs, tail.duration_secs, tail.source_in_secs),
            (7.0, 1.0, 3.0)
        );
        assert!(session.undo().unwrap());
        // Append lands at the end of the target track (8).
        session.append_source().unwrap();
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(clip.start_secs, 8.0);
        assert!(session.undo().unwrap());
        // Switching source resets marks/position.
        session.select_source_media(901).unwrap();
        assert_eq!(session.source.in_secs, None);
        assert_eq!(session.source.position_secs, 0.0);
        assert!(session.select_source_media(999).is_err());
    }

    #[test]
    fn lift_extract_program_range_and_selected_clip() {
        let mut session = session_with_clips();
        // Neither program range nor selection: explicit error.
        assert!(session.lift_range().is_err());
        // Selected clip lift leaves a gap; extract closes it.
        session.selected_clip = Some(100);
        session.lift_range().unwrap();
        let timeline = session.project().active_timeline().unwrap();
        assert!(timeline.find_clip(100).is_err());
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 4.0);
        assert!(session.undo().unwrap());
        session.selected_clip = Some(100);
        session.extract_range().unwrap();
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 0.0);
        assert!(session.undo().unwrap());
        // Program range [2,6) on the video target track.
        session.playhead_secs = 2.0;
        session.mark_program_in();
        session.playhead_secs = 6.0;
        session.mark_program_out();
        assert_eq!(session.program_range(), Some((2.0, 6.0)));
        session.extract_range().unwrap();
        let timeline = session.project().active_timeline().unwrap();
        let (_, left) = timeline.find_clip(100).unwrap();
        assert_eq!((left.start_secs, left.duration_secs), (0.0, 2.0));
        let (_, right) = timeline.find_clip(101).unwrap();
        assert_eq!(
            (right.start_secs, right.duration_secs, right.source_in_secs),
            (2.0, 2.0, 2.0)
        );
        assert!(session.undo().unwrap());
        session.clear_program_marks();
        assert_eq!(session.program_range(), None);
        // Marking in past out clears the out mark.
        session.playhead_secs = 6.0;
        session.mark_program_out();
        session.playhead_secs = 7.0;
        session.mark_program_in();
        assert_eq!(session.source.program_out_secs, None);
    }

    #[test]
    fn trim_tools_and_track_lock_via_session() {
        let mut session = session_with_clips();
        assert!(session.roll_selected(1.0).is_err());
        session.selected_clip = Some(100);
        assert!(session.roll_selected(1.0).unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.find_clip(100).unwrap().1.duration_secs, 5.0);
        assert_eq!(timeline.find_clip(101).unwrap().1.start_secs, 5.0);
        assert!(session.undo().unwrap());
        session.selected_clip = Some(101);
        assert!(session.slip_selected(1.0).unwrap());
        assert_eq!(session.selected_clip().unwrap().1.source_in_secs, 1.0);
        assert!(session.undo().unwrap());
        // Slide needs both neighbours: 101 has prev only on track 1
        // (100,101 then nothing) -> explicit error.
        assert!(session.slide_selected(1.0).is_err());
        // Rate-stretch 101 4s -> 2s.
        assert!(session.rate_stretch_selected(2.0).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!((clip.duration_secs, clip.p1.speed), (2.0, 2.0));
        assert!(session.undo().unwrap());
        assert!(!session.roll_selected(0.0).unwrap());
        // Lock track 1 (index 0): edits + slider paths reject.
        assert!(session.toggle_track_lock(0, false).unwrap());
        session.selected_clip = Some(100);
        assert!(session.roll_selected(1.0).unwrap_err().contains("locked"));
        assert!(session
            .set_selected_opacity(0.5)
            .unwrap_err()
            .contains("locked"));
        assert!(session
            .set_selected_speed(2.0)
            .unwrap_err()
            .contains("locked"));
        // Sync-lock toggle is independent.
        assert!(session.toggle_track_lock(0, true).unwrap());
        assert!(!session.toggle_track_lock(0, false).unwrap());
        // Unlocked again: roll works.
        assert!(session.roll_selected(1.0).unwrap());
        assert!(session.toggle_track_lock(99, false).is_err());
    }

    #[test]
    fn color_sections_create_edit_remove_with_undo() {
        let mut session = session_with_clips();
        session.selected_clip = Some(100);
        // First slider touch creates the Grade effect.
        assert!(session.set_color_param(EffectKind::Grade, 0, 0.5).unwrap());
        let effect = session.color_effect(EffectKind::Grade).unwrap();
        assert_eq!(effect.param(0), 0.5);
        assert!(effect.is_active());
        // Out-of-range param index is a no-op, value clamps.
        assert!(!session.set_color_param(EffectKind::Grade, 99, 1.0).unwrap());
        assert!(session.set_color_param(EffectKind::Grade, 0, 99.0).unwrap());
        assert_eq!(
            session.color_effect(EffectKind::Grade).unwrap().param(0),
            2.0
        );
        // Disable, then reset removes the section effect.
        assert!(session.set_color_enabled(EffectKind::Grade, false).unwrap());
        assert!(!session.color_effect(EffectKind::Grade).unwrap().enabled);
        assert!(session.remove_color_effect(EffectKind::Grade).unwrap());
        assert!(session.color_effect(EffectKind::Grade).is_none());
        assert!(!session.remove_color_effect(EffectKind::Grade).unwrap());
        // Disabling a missing section does not create it.
        assert!(!session
            .set_color_enabled(EffectKind::Vignette, false)
            .unwrap());
        assert!(session.color_effect(EffectKind::Vignette).is_none());
        // Rapid same-clip edits coalesce into one undo step
        // (slider-drag coalescing): one undo returns to no effects.
        assert!(session.undo().unwrap());
        assert!(session.color_effect(EffectKind::Grade).is_none());
        assert!(session.redo().unwrap());
        assert!(session.color_effect(EffectKind::Grade).is_none());
    }

    #[test]
    fn curve_channel_and_lut_paths_validate() {
        let mut session = session_with_clips();
        session.selected_clip = Some(100);
        assert!(session.selected_curve().is_identity());
        assert!(session
            .set_curve_channel(1, vec![(1.0, 0.9), (0.0, 0.1), (0.5, 0.7)])
            .unwrap());
        let curve = session.selected_curve();
        assert_eq!(curve.channel(1), &vec![(0.0, 0.1), (0.5, 0.7), (1.0, 0.9)]);
        // Reset stores identity again.
        assert!(session.set_curve_channel(1, Vec::new()).unwrap());
        assert!(session.selected_curve().is_identity());
        // Bad LUT path fails explicitly, adds nothing.
        let missing = Path::new("/nonexistent/nope.cube");
        assert!(session.set_color_lut(missing).is_err());
        assert!(session.add_lut_effect(missing).is_err());
        assert!(session.color_effect(EffectKind::Lut).is_none());
        // Real .cube: set + clear + browser-add.
        let dir = std::env::temp_dir().join("strandcut-session-lut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let cube = dir.join("identity.cube");
        std::fs::write(
            &cube,
            "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
        )
        .unwrap();
        assert!(session.set_color_lut(&cube).unwrap());
        assert!(session
            .color_effect(EffectKind::Lut)
            .unwrap()
            .lut_path
            .is_some());
        assert!(session.clear_color_lut().unwrap());
        assert!(!session.clear_color_lut().unwrap());
        assert!(session.add_lut_effect(&cube).unwrap());
        let (_, clip) = session.selected_clip().unwrap();
        assert_eq!(
            clip.p1
                .effects
                .iter()
                .filter(|e| e.kind == EffectKind::Lut)
                .count(),
            2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn easing_selector_edits_nearest_keyframe() {
        let mut session = session_with_clips();
        session.selected_clip = Some(100);
        session.playhead_secs = 0.0;
        // No keyframe yet: selector reports none, set is false.
        assert!(session
            .selected_keyframe_easing(KeyframeProperty::Opacity)
            .is_none());
        assert!(!session
            .set_keyframe_easing(KeyframeProperty::Opacity, Easing::Bezier, None)
            .unwrap());
        assert!(session
            .add_keyframe_at_playhead(KeyframeProperty::Opacity)
            .unwrap());
        let (_, easing, _) = session
            .selected_keyframe_easing(KeyframeProperty::Opacity)
            .unwrap();
        assert_eq!(easing, Easing::Linear);
        assert!(session
            .set_keyframe_easing(
                KeyframeProperty::Opacity,
                Easing::Bezier,
                Some([0.1, 0.2, 0.3, 1.4]),
            )
            .unwrap());
        let (_, easing, handles) = session
            .selected_keyframe_easing(KeyframeProperty::Opacity)
            .unwrap();
        assert_eq!(easing, Easing::Bezier);
        assert_eq!(handles, Some([0.1, 0.2, 0.3, 1.4]));
        // Add + easing edit coalesce (same clip, rapid):
        // one undo removes the keyframe entirely.
        assert!(session.undo().unwrap());
        assert!(session
            .selected_keyframe_easing(KeyframeProperty::Opacity)
            .is_none());
    }

    #[test]
    fn track_mix_commands_and_playback_audibility() {
        // dB conversion round-trip + silence floor.
        assert_eq!(db_to_gain(MIXER_DB_MIN), 0.0);
        assert_eq!(gain_to_db(0.0), MIXER_DB_MIN);
        assert!((gain_to_db(1.0)).abs() < 1e-9);
        assert!((db_to_gain(gain_to_db(0.5)) - 0.5).abs() < 1e-9);
        assert!((gain_to_db(db_to_gain(12.0)) - 12.0).abs() < 1e-9);

        let mut session = session_with_clips();
        // Unchanged mix is a no-op; bad index errors.
        assert!(!session.set_track_mix(0, 1.0, 0.0, false).unwrap());
        assert!(session.set_track_mix(99, 1.0, 0.0, false).is_err());
        // Solo track 1 (index 1): track 0 segments go inaudible,
        // gain/pan ride along on the segment snapshot.
        assert!(session.set_track_mix(1, 0.5, -0.5, true).unwrap());
        let segments = session.playback_segments();
        let solo_seg = segments.iter().find(|s| s.track_index == 1).unwrap();
        assert!(!solo_seg.muted);
        assert_eq!((solo_seg.gain, solo_seg.pan), (0.5, -0.5));
        assert!(segments
            .iter()
            .filter(|s| s.track_index == 0)
            .all(|s| s.muted));
        // Drag coalescing: rapid second edit amends one undo step.
        assert!(session.set_track_mix(1, 0.25, -0.5, true).unwrap());
        assert!(session.undo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(
            (timeline.tracks[1].gain, timeline.tracks[1].solo),
            (1.0, false)
        );
        assert!(session.redo().unwrap());
        let timeline = session.project().active_timeline().unwrap();
        assert_eq!(timeline.tracks[1].gain, 0.25);
    }
}

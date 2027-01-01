//! Session impl split (engineering batch A): recovery.
use super::*;

impl Session {
    pub(crate) fn blank(editor: Editor, project_path: Option<PathBuf>) -> Self {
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

    pub(crate) fn mark_dirty(&mut self) {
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
    pub(crate) fn detect_recovery(&self) -> Option<PathBuf> {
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
    pub(crate) fn clear_recovery_slots(&mut self) -> Result<(), String> {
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
    pub(crate) fn user_data_dir(&self) -> Option<PathBuf> {
        match &self.data_dir_override {
            Some(dir) => Some(dir.clone()),
            None => autosave::user_data_dir(),
        }
    }

    pub(crate) fn untitled_recovery(&self) -> Option<PathBuf> {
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

    pub(crate) fn release_journal_lock(&mut self) {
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

    pub(crate) fn note_autosave_results(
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
}

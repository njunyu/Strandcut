//! Autosave / crash-recovery journal (FilmCraft study tier 1 #4).
//!
//! Policy: after an edit, once editing has been quiet for the
//! configured interval ([`AUTOSAVE_DEBOUNCE`] by default, ~1s;
//! Settings > General), a dirty project snapshot is written by a
//! worker thread (serialization + IO never block the UI) to:
//!
//! 1. the crash journal in the per-user data directory:
//!    `<data>/journal/<slot>/autosave-<seq>.strandcut.json`,
//!    a rolling ring keeping the newest N versions (Settings).
//!    `<slot>` is `untitled` for never-saved projects, else a
//!    sanitized stem + hash of the project path, so two projects
//!    never share a journal. A `journal.txt` meta file records
//!    the slot state (`active`/`pending`) and project path.
//! 2. the legacy recovery file, kept as a mirror for
//!    compatibility both ways: beside the project as
//!    `<project>.strandcut.json.autosave`, or
//!    `untitled.strandcut.json.autosave` in the data directory.
//!    Older builds still find it, and a recovery file left by an
//!    older build (no journal at all) is still offered.
//!
//! Session liveness: the first autosave of a session creates
//! `<slot>/session.lock` and holds an OS exclusive file lock on
//! it (`File::try_lock`, flock/LockFileEx) until clean shutdown,
//! which clears the journal (unless a recovery offer is still
//! undecided — then the meta is marked `pending`) and removes
//! the lock file. At startup/open, a journal snapshot whose lock
//! is not held by a live process means the previous session
//! crashed (kill -9 included: the OS releases the lock, the file
//! stays) or left an undecided offer; it is offered through the
//! recovery banner (recover / discard), subject to the old rule
//! that a saved project's snapshot must be newer than the
//! project file. If another live session holds the lock, no
//! offer is made and this session's autosave fails explicitly
//! instead of racing the owner. A manual save clears journal +
//! legacy mirror. Writes reuse core's write-temp + atomic
//! rename, so a crash mid-autosave cannot leave a half-written
//! snapshot; a locked recovery file (sync client / antivirus on
//! Windows) fails the autosave attempt, not the edit.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, SystemTime};

use strandcut_core::{load_project, save_project_atomic, Project};

/// Default quiet period after the last edit before autosaving.
/// The Settings interval preference overrides it per session.
pub const AUTOSAVE_DEBOUNCE: Duration = Duration::from_secs(1);
/// Default number of journal snapshots kept in the ring.
pub const AUTOSAVE_KEEP_VERSIONS: usize = 5;

pub const RECOVERY_SUFFIX: &str = ".autosave";
pub const UNTITLED_RECOVERY_NAME: &str = "untitled.strandcut.json.autosave";
/// Pre-rename (Scrubline) untitled recovery name, still offered.
pub const LEGACY_UNTITLED_RECOVERY_NAME: &str = "untitled.scrubline.json.autosave";

pub const JOURNAL_DIR_NAME: &str = "journal";
pub const JOURNAL_LOCK_NAME: &str = "session.lock";
pub const JOURNAL_META_NAME: &str = "journal.txt";
const SNAPSHOT_PREFIX: &str = "autosave-";
const SNAPSHOT_SUFFIX: &str = ".strandcut.json";

/// Error when another live session owns the journal slot.
pub const JOURNAL_LOCKED_ERROR: &str =
    "another Strandcut session is using this project's autosave journal";

/// Recovery file path for a saved project: sibling with the
/// `.autosave` suffix appended to the full file name.
pub fn recovery_path_for(project_path: &Path) -> PathBuf {
    let mut name = project_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(RECOVERY_SUFFIX);
    project_path.with_file_name(name)
}

/// Per-user data directory for Strandcut, from environment values
/// passed in (pure function; `user_data_dir` feeds it real env).
/// `os` is `std::env::consts::OS`-style ("windows"/"macos"/other).
pub fn user_data_dir_from(
    os: &str,
    appdata: Option<&str>,
    xdg_data_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    match os {
        "windows" => appdata
            .filter(|s| !s.is_empty())
            .map(|appdata| PathBuf::from(appdata).join("Strandcut")),
        "macos" => home
            .filter(|s| !s.is_empty())
            .map(|home| PathBuf::from(home).join("Library/Application Support/Strandcut")),
        _ => {
            if let Some(xdg) = xdg_data_home.filter(|s| !s.is_empty()) {
                Some(PathBuf::from(xdg).join("strandcut"))
            } else {
                home.filter(|s| !s.is_empty())
                    .map(|home| PathBuf::from(home).join(".local/share/strandcut"))
            }
        }
    }
}

/// Real per-user data directory for this process.
pub fn user_data_dir() -> Option<PathBuf> {
    user_data_dir_from(
        std::env::consts::OS,
        std::env::var("APPDATA").ok().as_deref(),
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        std::env::var("HOME")
            .ok()
            .or_else(|| std::env::var("USERPROFILE").ok())
            .as_deref(),
    )
    .map(strandcut_core::diag::prefer_existing_user_dir)
}

/// Recovery file for an untitled project inside `data_dir`.
pub fn untitled_recovery_path(data_dir: &Path) -> PathBuf {
    let current = data_dir.join(UNTITLED_RECOVERY_NAME);
    if !current.exists() {
        let legacy = data_dir.join(LEGACY_UNTITLED_RECOVERY_NAME);
        if legacy.exists() {
            return legacy;
        }
    }
    current
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Is `candidate` strictly newer than `reference` (or does the
/// reference not exist)? Equal timestamps do not count.
pub fn file_newer_than(candidate: &Path, reference: &Path) -> bool {
    let Some(candidate_time) = modified(candidate) else {
        return false;
    };
    match modified(reference) {
        Some(reference_time) => candidate_time > reference_time,
        None => true,
    }
}

/// Is there a legacy recovery worth offering for this project
/// path? Yes when the recovery file exists and is newer than
/// the project file, or the project file is missing entirely.
pub fn recovery_is_newer(project_path: &Path) -> bool {
    file_newer_than(&recovery_path_for(project_path), project_path)
}

/// Write the recovery file atomically (creating parent dirs for
/// the untitled data-dir case).
pub fn write_recovery(project: &Project, recovery_path: &Path) -> Result<(), String> {
    if let Some(parent) = recovery_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    save_project_atomic(project, recovery_path).map_err(|e| e.to_string())
}

/// Load a recovery file's project.
pub fn load_recovery(recovery_path: &Path) -> Result<Project, String> {
    load_project(recovery_path).map_err(|e| e.to_string())
}

/// Remove a recovery file if present. Missing is fine; other
/// errors are reported but callers treat cleanup as best-effort.
pub fn clear_recovery(recovery_path: &Path) -> Result<(), String> {
    match std::fs::remove_file(recovery_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

// ---- Crash journal: slots, snapshots ring, session lock ----

/// Journal slot name for a project: `untitled`, or a sanitized
/// file stem plus an FNV-1a hash of the full path (stable
/// across runs, no crypto needed — it only separates slots).
pub fn journal_slot_name(project_path: Option<&Path>) -> String {
    let Some(path) = project_path else {
        return "untitled".to_string();
    };
    let stem = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = stem
        .strip_suffix(".strandcut.json")
        .or_else(|| stem.strip_suffix(".scrubline.json"))
        .unwrap_or(&stem);
    let mut sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    while sanitized.ends_with('-') {
        sanitized.pop();
    }
    if sanitized.is_empty() {
        sanitized = "project".to_string();
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{sanitized}-{hash:016x}")
}

/// Journal directory for a project inside the user data dir.
pub fn journal_dir_for(data_dir: &Path, project_path: Option<&Path>) -> PathBuf {
    data_dir
        .join(JOURNAL_DIR_NAME)
        .join(journal_slot_name(project_path))
}

fn snapshot_seq(name: &str) -> Option<u64> {
    name.strip_prefix(SNAPSHOT_PREFIX)?
        .strip_suffix(SNAPSHOT_SUFFIX)?
        .parse()
        .ok()
}

/// Journal snapshots in `dir`, oldest first (by sequence).
pub fn list_snapshots(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(seq) = snapshot_seq(&name) {
                found.push((seq, entry.path()));
            }
        }
    }
    found.sort();
    found.into_iter().map(|(_, path)| path).collect()
}

/// Newest journal snapshot in `dir`, if any.
pub fn newest_snapshot(dir: &Path) -> Option<PathBuf> {
    list_snapshots(dir).pop()
}

/// Delete all but the newest `keep` snapshots (keep >= 1).
/// Returns how many were removed.
pub fn prune_ring(dir: &Path, keep: usize) -> Result<usize, String> {
    let snapshots = list_snapshots(dir);
    let excess = snapshots.len().saturating_sub(keep.max(1));
    let mut removed = 0;
    for path in &snapshots[..excess] {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
        removed += 1;
    }
    Ok(removed)
}

/// Write the journal meta file (`state=active|pending` plus the
/// project path for diagnostics; never parsed for recovery
/// decisions beyond the state line).
pub fn write_journal_meta(
    dir: &Path,
    state: &str,
    project_path: Option<&Path>,
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path_text = project_path
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::write(
        dir.join(JOURNAL_META_NAME),
        format!("state={state}\nproject_path={path_text}\n"),
    )
    .map_err(|e| e.to_string())
}

/// Meta state line, if a readable meta file exists.
pub fn journal_meta_state(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(JOURNAL_META_NAME)).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("state="))
        .map(|value| value.trim().to_string())
}

/// Remove journal snapshots + meta (not the lock file: the
/// owning session releases that itself). Missing dir is fine.
pub fn clear_journal(dir: &Path) -> Result<(), String> {
    for path in list_snapshots(dir) {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    clear_recovery(&dir.join(JOURNAL_META_NAME))
}

/// Write one autosave snapshot: journal ring entry (pruned to
/// `keep`) plus the legacy recovery mirror, either of which may
/// be absent (no data dir / no legacy target). Returns the
/// journal snapshot path when written, else the legacy path.
/// The journal is written first, so a legacy-mirror failure
/// still leaves a recoverable snapshot (the error is reported
/// and the session retries, adding another ring version).
pub fn write_journal_snapshot(
    project: &Project,
    journal_dir: Option<&Path>,
    legacy_target: Option<&Path>,
    keep: usize,
    project_path: Option<&Path>,
) -> Result<PathBuf, String> {
    if journal_dir.is_none() && legacy_target.is_none() {
        return Err("no autosave target".to_string());
    }
    let mut written: Option<PathBuf> = None;
    if let Some(dir) = journal_dir {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let seq = list_snapshots(dir)
            .last()
            .and_then(|path| {
                path.file_name()
                    .and_then(|n| snapshot_seq(&n.to_string_lossy()))
            })
            .unwrap_or(0)
            + 1;
        let snapshot = dir.join(format!("{SNAPSHOT_PREFIX}{seq:012}{SNAPSHOT_SUFFIX}"));
        write_recovery(project, &snapshot)?;
        write_journal_meta(dir, "active", project_path)?;
        prune_ring(dir, keep)?;
        written = Some(snapshot);
    }
    if let Some(legacy) = legacy_target {
        write_recovery(project, legacy)?;
        if written.is_none() {
            written = Some(legacy.to_path_buf());
        }
    }
    Ok(written.expect("target checked above"))
}

enum LockState {
    Absent,
    /// Lock file exists but no live process holds it (crash).
    Dead,
    /// A live process holds it (or it cannot be inspected:
    /// conservative — never steal or delete another session's
    /// journal on an inspection error).
    Live,
}

/// `try_lock` with a bounded retry (10 x 5ms). flock locks
/// are duplicated across fork: a child process spawned by
/// another thread (ffmpeg extraction) briefly holds a
/// duplicate of every lock fd until exec closes it
/// (CLOEXEC), so a just-released journal lock can look live
/// for a few milliseconds. Retrying distinguishes that
/// transient duplicate from a genuinely live owner, which
/// is still holding the lock after the retry window. This
/// was the root cause of the intermittent
/// `untitled_autosave_and_recovery_offer` test failure
/// (~1 in 10 parallel runs) and could equally suppress a
/// recovery offer or fail a lock claim in the app when a
/// probe raced an ffmpeg spawn.
fn try_lock_briefly(file: &File) -> Result<(), std::fs::TryLockError> {
    let mut attempt = 0;
    loop {
        match file.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) if attempt < 9 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

fn lock_state(dir: &Path) -> LockState {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(JOURNAL_LOCK_NAME))
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockState::Absent,
        Err(_) => return LockState::Live,
    };
    match try_lock_briefly(&file) {
        Ok(()) => {
            let _ = file.unlock();
            LockState::Dead
        }
        Err(_) => LockState::Live,
    }
}

/// Is a live session holding this journal slot's lock?
pub fn lock_is_live(dir: &Path) -> bool {
    matches!(lock_state(dir), LockState::Live)
}

/// What startup/open finds in a journal slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalProbe {
    /// Another live session owns the slot: offer nothing.
    LiveOwner,
    /// Snapshot left by a dead session (crash / kill -9) or an
    /// undecided offer from a clean exit: offer the newest.
    Recovery(PathBuf),
    /// No snapshot to offer.
    None,
}

pub fn probe_journal(dir: &Path) -> JournalProbe {
    if lock_is_live(dir) {
        return JournalProbe::LiveOwner;
    }
    match newest_snapshot(dir) {
        Some(snapshot) => JournalProbe::Recovery(snapshot),
        None => JournalProbe::None,
    }
}

/// Acquire the session lock for a journal slot (creating the
/// directory + lock file). The returned file must be held for
/// the session's lifetime; dropping it (crash included)
/// releases the OS lock. Fails with [`JOURNAL_LOCKED_ERROR`]
/// when a live session already owns the slot.
pub fn acquire_session_lock(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(JOURNAL_LOCK_NAME))
        .map_err(|e| e.to_string())?;
    match try_lock_briefly(&file) {
        Ok(()) => {
            let _ = file.set_len(0);
            let _ = writeln!(file, "pid={}", std::process::id());
            Ok(file)
        }
        Err(std::fs::TryLockError::WouldBlock) => Err(JOURNAL_LOCKED_ERROR.to_string()),
        Err(std::fs::TryLockError::Error(e)) => Err(e.to_string()),
    }
}

/// Clean-exit lock release: unlock, close, remove the lock
/// file (best-effort; a leftover file with no holder reads as
/// a dead session, which only matters if a snapshot remains —
/// clean shutdown clears those or marks the offer pending).
pub fn release_session_lock(dir: &Path, file: File) {
    let _ = file.unlock();
    drop(file);
    let _ = std::fs::remove_file(dir.join(JOURNAL_LOCK_NAME));
}

// ---- Worker thread: snapshot IO off the UI thread ----

enum AutosaveJob {
    Snapshot {
        project: Box<Project>,
        journal_dir: Option<PathBuf>,
        legacy_target: Option<PathBuf>,
        keep: usize,
        project_path: Option<PathBuf>,
    },
    Prune {
        dir: PathBuf,
        keep: usize,
    },
    Barrier(Sender<()>),
}

/// Background autosave writer. Jobs run in queue order;
/// snapshot results are reported through `poll`/`flush`.
/// Dropping the worker drains queued jobs, then joins.
pub struct AutosaveWorker {
    tx: Option<Sender<AutosaveJob>>,
    rx: Receiver<Result<PathBuf, String>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for AutosaveWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutosaveWorker").finish_non_exhaustive()
    }
}

impl AutosaveWorker {
    pub fn spawn() -> Self {
        let (job_tx, job_rx) = channel::<AutosaveJob>();
        let (result_tx, result_rx) = channel::<Result<PathBuf, String>>();
        let handle = std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                match job {
                    AutosaveJob::Snapshot {
                        project,
                        journal_dir,
                        legacy_target,
                        keep,
                        project_path,
                    } => {
                        let result = write_journal_snapshot(
                            &project,
                            journal_dir.as_deref(),
                            legacy_target.as_deref(),
                            keep,
                            project_path.as_deref(),
                        );
                        let _ = result_tx.send(result);
                    }
                    AutosaveJob::Prune { dir, keep } => {
                        // Prune failure only grows the ring; log
                        // it (never silent) but do not surface
                        // it as an autosave failure.
                        if let Err(error) = prune_ring(&dir, keep) {
                            strandcut_core::diag::log(
                                strandcut_core::diag::LogLevel::Warn,
                                "autosave",
                                &format!("journal prune failed: {error}"),
                            );
                        }
                    }
                    AutosaveJob::Barrier(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        AutosaveWorker {
            tx: Some(job_tx),
            rx: result_rx,
            handle: Some(handle),
        }
    }

    fn send(&self, job: AutosaveJob) -> Result<(), String> {
        self.tx
            .as_ref()
            .expect("worker alive until drop")
            .send(job)
            .map_err(|_| "autosave worker stopped".to_string())
    }

    pub fn queue_snapshot(
        &self,
        project: Project,
        journal_dir: Option<PathBuf>,
        legacy_target: Option<PathBuf>,
        keep: usize,
        project_path: Option<PathBuf>,
    ) -> Result<(), String> {
        self.send(AutosaveJob::Snapshot {
            project: Box::new(project),
            journal_dir,
            legacy_target,
            keep,
            project_path,
        })
    }

    pub fn queue_prune(&self, dir: PathBuf, keep: usize) -> Result<(), String> {
        self.send(AutosaveJob::Prune { dir, keep })
    }

    /// All snapshot results finished so far, oldest first.
    pub fn poll(&self) -> Vec<Result<PathBuf, String>> {
        let mut results = Vec::new();
        while let Ok(result) = self.rx.try_recv() {
            results.push(result);
        }
        results
    }

    /// Wait until every queued job has run, then return all
    /// snapshot results not yet polled.
    pub fn flush(&self) -> Vec<Result<PathBuf, String>> {
        let (done_tx, done_rx) = channel::<()>();
        if self.send(AutosaveJob::Barrier(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
        self.poll()
    }
}

impl Drop for AutosaveWorker {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-autosave-{tag}-{}-{}",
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
    fn recovery_path_is_sibling_with_suffix() {
        assert_eq!(
            recovery_path_for(Path::new("/p/中文 项目.strandcut.json")),
            PathBuf::from("/p/中文 项目.strandcut.json.autosave")
        );
    }

    #[test]
    fn user_data_dir_per_os() {
        assert_eq!(
            user_data_dir_from("windows", Some(r"C:\Users\a\AppData\Roaming"), None, None),
            Some(PathBuf::from(r"C:\Users\a\AppData\Roaming").join("Strandcut"))
        );
        assert_eq!(
            user_data_dir_from("macos", None, None, Some("/Users/a")),
            Some(PathBuf::from(
                "/Users/a/Library/Application Support/Strandcut"
            ))
        );
        assert_eq!(
            user_data_dir_from("linux", None, Some("/xdg/data"), Some("/home/a")),
            Some(PathBuf::from("/xdg/data/strandcut"))
        );
        assert_eq!(
            user_data_dir_from("linux", None, None, Some("/home/a")),
            Some(PathBuf::from("/home/a/.local/share/strandcut"))
        );
        assert_eq!(user_data_dir_from("linux", None, None, None), None);
    }

    #[test]
    fn write_detect_recover_and_clear_cycle() {
        let dir = temp_dir("cycle");
        let project_path = dir.join("demo.strandcut.json");
        let recovery = recovery_path_for(&project_path);

        // No recovery yet.
        assert!(!recovery_is_newer(&project_path));

        // Save project, then autosave a newer edit.
        let mut project = Project::new("demo");
        save_project_atomic(&project, &project_path).unwrap();
        assert!(!recovery_is_newer(&project_path));
        // Ensure mtime ordering is observable on coarse filesystems.
        std::thread::sleep(Duration::from_millis(20));
        project.name = "demo-edited".into();
        write_recovery(&project, &recovery).unwrap();
        assert!(recovery_is_newer(&project_path));

        // Recovery loads back with the edited content.
        let recovered = load_recovery(&recovery).unwrap();
        assert_eq!(recovered.name, "demo-edited");

        // Manual save + clear: no longer offered.
        save_project_atomic(&recovered, &project_path).unwrap();
        clear_recovery(&recovery).unwrap();
        assert!(!recovery.exists());
        assert!(!recovery_is_newer(&project_path));
        // Clearing again is fine.
        clear_recovery(&recovery).unwrap();

        // Project file deleted but recovery present: offer it.
        write_recovery(&project, &recovery).unwrap();
        std::fs::remove_file(&project_path).unwrap();
        assert!(recovery_is_newer(&project_path));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn untitled_recovery_creates_data_dir() {
        let dir = temp_dir("untitled");
        let data_dir = dir.join("nested/data");
        let recovery = untitled_recovery_path(&data_dir);
        write_recovery(&Project::new("untitled"), &recovery).unwrap();
        assert!(recovery.exists());
        assert_eq!(load_recovery(&recovery).unwrap().name, "untitled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_slot_names_separate_projects() {
        assert_eq!(journal_slot_name(None), "untitled");
        let a = journal_slot_name(Some(Path::new("/p/demo.strandcut.json")));
        let b = journal_slot_name(Some(Path::new("/q/demo.strandcut.json")));
        assert!(a.starts_with("demo-"), "{a}");
        assert_ne!(a, b, "same stem, different paths, different slots");
        assert_eq!(
            a,
            journal_slot_name(Some(Path::new("/p/demo.strandcut.json"))),
            "stable across calls"
        );
        // Chinese / punctuation stems sanitize; empty falls back.
        let zh = journal_slot_name(Some(Path::new("/p/中文 项目!.strandcut.json")));
        assert!(zh.starts_with("project-") || !zh.contains(' '), "{zh}");
        let empty = journal_slot_name(Some(Path::new("/p/.strandcut.json")));
        assert!(empty.starts_with("project-"), "{empty}");
        let dir = journal_dir_for(Path::new("/data"), None);
        assert_eq!(dir, PathBuf::from("/data/journal/untitled"));
    }

    #[test]
    fn journal_ring_keeps_newest_n_and_mirrors_legacy() {
        let dir = temp_dir("ring");
        let journal = dir.join("journal/untitled");
        let legacy = dir.join(UNTITLED_RECOVERY_NAME);
        for n in 1..=4 {
            let project = Project::new(format!("v{n}"));
            let written =
                write_journal_snapshot(&project, Some(&journal), Some(&legacy), 3, None).unwrap();
            assert!(written.starts_with(&journal));
        }
        let snapshots = list_snapshots(&journal);
        assert_eq!(snapshots.len(), 3, "ring keeps newest 3");
        assert_eq!(load_recovery(&snapshots[0]).unwrap().name, "v2");
        assert_eq!(load_recovery(snapshots.last().unwrap()).unwrap().name, "v4");
        assert_eq!(newest_snapshot(&journal), snapshots.last().cloned());
        // Legacy mirror carries the newest content too.
        assert_eq!(load_recovery(&legacy).unwrap().name, "v4");
        assert_eq!(journal_meta_state(&journal).as_deref(), Some("active"));
        // Prune to 1, then clear everything.
        assert_eq!(prune_ring(&journal, 1).unwrap(), 2);
        assert_eq!(prune_ring(&journal, 0).unwrap(), 0, "keep clamps to 1");
        clear_journal(&journal).unwrap();
        assert!(list_snapshots(&journal).is_empty());
        assert_eq!(journal_meta_state(&journal), None);
        clear_journal(&journal).unwrap();
        clear_journal(&dir.join("missing")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn journal_snapshot_target_variants_and_failures() {
        let dir = temp_dir("targets");
        let project = Project::new("x");
        // Neither target: explicit error.
        assert!(write_journal_snapshot(&project, None, None, 5, None).is_err());
        // Legacy only (no data dir): writes beside project.
        let legacy = dir.join("demo.strandcut.json.autosave");
        let written = write_journal_snapshot(&project, None, Some(&legacy), 5, None).unwrap();
        assert_eq!(written, legacy);
        // Journal only (no legacy target).
        let journal = dir.join("journal/slot");
        let written = write_journal_snapshot(
            &project,
            Some(&journal),
            None,
            5,
            Some(Path::new("/p/demo.strandcut.json")),
        )
        .unwrap();
        assert!(written.exists());
        // Legacy mirror blocked by a directory: error reported,
        // but the journal snapshot still landed (recoverable).
        let blocked = dir.join("blocked.autosave");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(write_journal_snapshot(&project, Some(&journal), Some(&blocked), 5, None).is_err());
        assert_eq!(list_snapshots(&journal).len(), 2);
        // Journal dir blocked by a file: error, nothing written.
        let file = dir.join("afile");
        std::fs::write(&file, b"x").unwrap();
        assert!(write_journal_snapshot(&project, Some(&file), None, 5, None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_lock_liveness_and_probe() {
        let dir = temp_dir("lock");
        let journal = dir.join("journal/untitled");
        // No journal at all: nothing to offer, lock not live.
        assert_eq!(probe_journal(&journal), JournalProbe::None);
        assert!(!lock_is_live(&journal));
        // Snapshot without any lock (undecided offer / lock
        // file removed): offered.
        write_journal_snapshot(&Project::new("draft"), Some(&journal), None, 5, None).unwrap();
        assert!(matches!(probe_journal(&journal), JournalProbe::Recovery(_)));
        // Live owner: probe suppresses, second acquire fails.
        let lock = acquire_session_lock(&journal).unwrap();
        assert!(lock_is_live(&journal));
        assert_eq!(probe_journal(&journal), JournalProbe::LiveOwner);
        assert_eq!(
            acquire_session_lock(&journal).unwrap_err(),
            JOURNAL_LOCKED_ERROR
        );
        // Owner dies without cleanup (drop = crash / kill -9:
        // OS releases the lock, file stays): offered again.
        drop(lock);
        assert!(!lock_is_live(&journal));
        assert!(journal.join(JOURNAL_LOCK_NAME).exists());
        assert!(matches!(probe_journal(&journal), JournalProbe::Recovery(_)));
        // Clean release removes the lock file.
        let lock = acquire_session_lock(&journal).unwrap();
        release_session_lock(&journal, lock);
        assert!(!journal.join(JOURNAL_LOCK_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_writes_snapshots_and_prunes_off_thread() {
        let dir = temp_dir("worker");
        let journal = dir.join("journal/untitled");
        let legacy = dir.join(UNTITLED_RECOVERY_NAME);
        let worker = AutosaveWorker::spawn();
        assert!(worker.poll().is_empty());
        for n in 1..=3 {
            worker
                .queue_snapshot(
                    Project::new(format!("w{n}")),
                    Some(journal.clone()),
                    Some(legacy.clone()),
                    5,
                    None,
                )
                .unwrap();
        }
        let results = worker.flush();
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|r| r.is_ok()));
        assert_eq!(list_snapshots(&journal).len(), 3);
        assert_eq!(load_recovery(&legacy).unwrap().name, "w3");
        // Prune job runs in order; flush after it sees no
        // snapshot results.
        worker.queue_prune(journal.clone(), 1).unwrap();
        assert!(worker.flush().is_empty());
        assert_eq!(list_snapshots(&journal).len(), 1);
        // A failing snapshot reports through flush, worker
        // keeps running afterwards.
        let blocked = dir.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        worker
            .queue_snapshot(Project::new("bad"), None, Some(blocked), 5, None)
            .unwrap();
        let results = worker.flush();
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
        drop(worker);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

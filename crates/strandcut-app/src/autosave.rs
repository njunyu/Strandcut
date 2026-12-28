//! Autosave / crash recovery (P0).
//!
//! Policy: after an edit, once editing has been quiet for
//! [`AUTOSAVE_DEBOUNCE`] (2s), the project is written to a recovery
//! file. For a project with a path the recovery file sits NEXT TO
//! the project as `<project>.strandcut.json.autosave` — same
//! directory, so it inherits the project's filesystem behavior
//! (OneDrive sync, long/Chinese paths) and is easy to find/delete
//! by hand; the `.autosave` suffix keeps it out of the
//! `.strandcut.json` file association. Writes reuse core's
//! write-temp + atomic-rename, so a crash mid-autosave cannot leave
//! a half-written recovery file, and a locked recovery file (sync
//! client / antivirus on Windows) fails the autosave attempt, not
//! the edit. A manual save clears the recovery file.
//!
//! Untitled (never-saved) projects autosave into the per-user data
//! directory (`%APPDATA%\Strandcut` on Windows,
//! `~/Library/Application Support/Strandcut` on macOS,
//! `$XDG_DATA_HOME/strandcut` or `~/.local/share/strandcut` on
//! Linux) as `untitled.strandcut.json.autosave`.
//!
//! On open/startup, a recovery file NEWER than the project file
//! (or present while the project file is missing) is offered for
//! recovery; accepting it loads the recovered project and marks the
//! session dirty (it has not been saved to the project path yet).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use strandcut_core::{load_project, save_project_atomic, Project};

/// Quiet period after the last edit before autosaving.
pub const AUTOSAVE_DEBOUNCE: Duration = Duration::from_secs(2);

pub const RECOVERY_SUFFIX: &str = ".autosave";
pub const UNTITLED_RECOVERY_NAME: &str = "untitled.strandcut.json.autosave";
/// Pre-rename (Scrubline) untitled recovery name, still offered.
pub const LEGACY_UNTITLED_RECOVERY_NAME: &str = "untitled.scrubline.json.autosave";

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

/// Is there a recovery worth offering for this project path?
/// Yes when the recovery file exists and is newer than the project
/// file, or the project file is missing entirely. Equal timestamps
/// (manual save just cleared/rewrote) do not count.
pub fn recovery_is_newer(project_path: &Path) -> bool {
    let recovery = recovery_path_for(project_path);
    let Some(recovery_time) = modified(&recovery) else {
        return false;
    };
    match modified(project_path) {
        Some(project_time) => recovery_time > project_time,
        None => true,
    }
}

/// Write the recovery file atomically (creating parent dirs for the
/// untitled data-dir case).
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

/// Remove a recovery file if present. Missing is fine; other errors
/// are reported but callers treat cleanup as best-effort.
pub fn clear_recovery(recovery_path: &Path) -> Result<(), String> {
    match std::fs::remove_file(recovery_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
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
}

//! Project file persistence.
//!
//! Format choice: a single JSON document with the double extension
//! `.strandcut.json`. Rationale: JSON stays human-inspectable and
//! diff-friendly for an open-source project (and matches the spec's
//! JSON project file), while the `.strandcut` infix gives Windows file
//! association a distinct extension to register without inventing an
//! opaque container. Autosave/recovery (P0) will reuse the same atomic
//! write path with a sidecar suffix.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::model::{Project, PROJECT_FORMAT_VERSION};

pub const PROJECT_FILE_EXTENSION: &str = "strandcut.json";

/// Pre-rename (Scrubline) project extension. Old files still open;
/// saving writes the new extension (see [`canonical_project_path`]).
pub const LEGACY_PROJECT_FILE_EXTENSION: &str = "scrubline.json";

fn has_suffix_ci(path: &Path, suffix: &str) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase().ends_with(suffix))
        .unwrap_or(false)
}

/// True for both current and pre-rename project file names.
pub fn is_project_path(path: &Path) -> bool {
    has_suffix_ci(path, ".strandcut.json") || has_suffix_ci(path, ".scrubline.json")
}

/// Map a pre-rename `.scrubline.json` path to its `.strandcut.json`
/// sibling; other paths are returned unchanged.
pub fn canonical_project_path(path: &Path) -> PathBuf {
    if has_suffix_ci(path, ".scrubline.json") {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = &name[..name.len() - ".scrubline.json".len()];
        path.with_file_name(format!("{stem}.strandcut.json"))
    } else {
        path.to_path_buf()
    }
}

#[derive(Debug)]
pub enum ProjectIoError {
    Io(io::Error),
    Json(serde_json::Error),
    UnsupportedVersion(u32),
}

impl std::fmt::Display for ProjectIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProjectIoError::Io(e) => write!(f, "project file I/O error: {e}"),
            ProjectIoError::Json(e) => write!(f, "project file is not valid JSON: {e}"),
            ProjectIoError::UnsupportedVersion(v) => write!(
                f,
                "unsupported project format version {v} (this build reads up to {PROJECT_FORMAT_VERSION})"
            ),
        }
    }
}

impl std::error::Error for ProjectIoError {}

impl From<io::Error> for ProjectIoError {
    fn from(e: io::Error) -> Self {
        ProjectIoError::Io(e)
    }
}

impl From<serde_json::Error> for ProjectIoError {
    fn from(e: serde_json::Error) -> Self {
        ProjectIoError::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, ProjectIoError>;

/// Save via write-to-temp + atomic rename, so a crash, a locked file
/// (antivirus / OneDrive sync on Windows, spec 6.4) or a full disk
/// never leaves a half-written project behind.
pub fn save_project_atomic(project: &Project, path: &Path) -> Result<()> {
    let json = serde_json::to_string_pretty(project)?;
    let tmp_path = temp_sibling_path(path);
    fs::write(&tmp_path, json)?;
    // On Windows, rename over an existing file works via MoveFileEx
    // replace semantics in std; if the destination is locked this
    // errors and the original file is untouched.
    match fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            Err(ProjectIoError::Io(e))
        }
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

pub fn load_project(path: &Path) -> Result<Project> {
    let text = fs::read_to_string(path)?;
    let project: Project = serde_json::from_str(&text)?;
    migrate_project(project)
}

/// Bring a loaded project up to [`PROJECT_FORMAT_VERSION`].
///
/// Migration policy (docs/project-format.md): additive changes ride
/// on serde defaults and do not bump the version; a bump is only for
/// breaking changes, and each bump adds one step here. Files newer
/// than this build are rejected explicitly, never silently mangled.
pub fn migrate_project(mut project: Project) -> Result<Project> {
    if project.format_version > PROJECT_FORMAT_VERSION {
        return Err(ProjectIoError::UnsupportedVersion(project.format_version));
    }
    if project.format_version == 0 {
        // Pre-versioning files: fields added since ride on serde
        // defaults. The one repair needed is the id source: files
        // without `next_id` (or with a stale one) would allocate
        // colliding ids, so raise it past every existing id.
        let max_id = project
            .media
            .iter()
            .map(|m| m.id)
            .chain(project.timelines.iter().map(|t| t.id))
            .chain(
                project
                    .timelines
                    .iter()
                    .flat_map(|t| t.tracks.iter().map(|track| track.id)),
            )
            .chain(project.timelines.iter().flat_map(|t| {
                t.tracks
                    .iter()
                    .flat_map(|track| track.clips.iter().map(|clip| clip.id))
            }))
            .chain(
                project
                    .timelines
                    .iter()
                    .flat_map(|t| t.markers.iter().map(|marker| marker.id)),
            )
            .max()
            .unwrap_or(0);
        if project.next_id <= max_id {
            project.next_id = max_id + 1;
        }
        project.format_version = 1;
    }
    debug_assert_eq!(project.format_version, PROJECT_FORMAT_VERSION);
    Ok(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, ClipKind};

    #[test]
    fn json_round_trip_preserves_times_exactly() {
        let mut project = Project::new("round-trip");
        let clip_id = project.alloc_id();
        project.timelines[0].tracks[0].clips.push(Clip {
            id: clip_id,
            kind: ClipKind::Video,
            media_id: None,
            name: "a".into(),
            // A value with no exact binary representation: float_roundtrip
            // serialization must reproduce it bit-for-bit.
            start_secs: 0.1 + 0.2,
            duration_secs: 1.0 / 3.0,
            source_in_secs: 2.675,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        });
        let json = serde_json::to_string(&project).unwrap();
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(project, back);
    }

    #[test]
    fn old_project_json_without_title_style_still_loads() {
        // Project file as written before titles/autosave landed: clips
        // have no `text_style` field at all.
        let json = r#"{
            "format_version": 1,
            "name": "legacy",
            "media": [],
            "timelines": [{
                "id": 1, "name": "Timeline 1", "width": 1920, "height": 1080,
                "fps": 30.0,
                "tracks": [{
                    "id": 2, "name": "Track 1", "visible": true, "muted": false,
                    "clips": [
                        {"id": 3, "kind": "video", "name": "a",
                         "start_secs": 0.0, "duration_secs": 4.0},
                        {"id": 4, "kind": "text", "name": "t",
                         "start_secs": 0.0, "duration_secs": 3.0,
                         "text": "legacy title"}
                    ]
                }]
            }],
            "active_timeline_id": 1,
            "next_id": 5
        }"#;
        let project: Project = serde_json::from_str(json).unwrap();
        let clips = &project.timelines[0].tracks[0].clips;
        assert!(clips[0].text_style.is_none());
        // No opacity field either: defaults to fully opaque.
        assert_eq!(clips[0].opacity, 1.0);
        assert_eq!(clips[1].text.as_deref(), Some("legacy title"));
        // Unset style reads back as defaults.
        assert_eq!(clips[1].title_style().font_size_px, 48.0);
        assert_eq!(clips[1].title_style().color, "#FFFFFF");
    }

    #[test]
    fn atomic_save_and_load() {
        let dir = std::env::temp_dir().join(format!("strandcut-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("demo.{PROJECT_FILE_EXTENSION}"));
        let project = Project::new("demo");
        save_project_atomic(&project, &path).unwrap();
        // Overwrite (rename-over-existing) also works.
        save_project_atomic(&project, &path).unwrap();
        let loaded = load_project(&path).unwrap();
        assert_eq!(loaded.name, "demo");
        assert_eq!(loaded.timelines.len(), 1);
        assert!(!temp_sibling_path(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_versioning_project_migrates_and_repairs_next_id() {
        // No format_version, no next_id: version 0 on the way in.
        let json = r#"{
            "name": "ancient",
            "timelines": [{
                "id": 7, "name": "Timeline 1", "width": 1920, "height": 1080,
                "fps": 30.0,
                "tracks": [{
                    "id": 8, "name": "Track 1",
                    "clips": [{"id": 9, "kind": "video", "name": "a",
                               "start_secs": 0.0, "duration_secs": 4.0}]
                }]
            }]
        }"#;
        let project: Project = serde_json::from_str(json).unwrap();
        assert_eq!(project.format_version, 0);
        let migrated = migrate_project(project).unwrap();
        assert_eq!(migrated.format_version, PROJECT_FORMAT_VERSION);
        assert_eq!(migrated.next_id, 10);
    }

    #[test]
    fn legacy_scrubline_extension_opens_and_canonicalizes() {
        assert!(is_project_path(Path::new("/p/demo.scrubline.json")));
        assert!(is_project_path(Path::new("/p/demo.strandcut.json")));
        assert!(!is_project_path(Path::new("/p/demo.json")));
        assert_eq!(
            canonical_project_path(Path::new("/p/中文 demo.scrubline.json")),
            PathBuf::from("/p/中文 demo.strandcut.json")
        );
        assert_eq!(
            canonical_project_path(Path::new("/p/demo.strandcut.json")),
            PathBuf::from("/p/demo.strandcut.json")
        );
    }

    #[test]
    fn future_format_version_is_rejected_not_mangled() {
        let mut project = Project::new("from-the-future");
        project.format_version = PROJECT_FORMAT_VERSION + 1;
        match migrate_project(project) {
            Err(ProjectIoError::UnsupportedVersion(v)) => {
                assert_eq!(v, PROJECT_FORMAT_VERSION + 1)
            }
            other => panic!("expected UnsupportedVersion, got {other:?}"),
        }
    }
}

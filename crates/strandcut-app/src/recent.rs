//! Recent-projects list for the home page (home plan §2/§3).
//!
//! Stored as `recent-projects.json` in the per-user config
//! directory (next to `preferences.txt`), written atomically
//! (temp file + rename, same pattern as
//! `strandcut_core::save_project_atomic`). Entry metadata is a
//! *cache*, not truth: it is refreshed whenever a project is
//! opened or saved successfully, so the home page renders
//! without reading project files or probing media. A stale
//! entry (file edited externally) self-heals on next open; a
//! missing file stays listed (greyed by the UI) until the user
//! removes it — unplugging a drive must not lose records.
//!
//! Everything here is pure or path-parameterised so it is unit
//! testable headlessly; `main.rs` only wires it to the window.
//! Path comparison takes an explicit `windows` flag (callers
//! pass `cfg!(windows)`) so the Windows case-insensitive /
//! separator-unifying rules are testable on any platform.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use strandcut_core::{ClipKind, Project};

use crate::i18n::Lang;
use crate::session::{display_track_order, resolve_media_path};

/// Maximum entries kept; older ones drop off the end.
pub const RECENT_LIMIT: usize = 24;
/// On-disk format version. A file with any other version is
/// ignored and rebuilt (never blocks startup).
pub const RECENT_FORMAT_VERSION: u32 = 1;
/// File name inside the config directory.
pub const RECENT_FILE_NAME: &str = "recent-projects.json";

/// Cached cover-frame source for a project card: which media
/// file to extract from (absolute, resolved against the
/// project directory at record time) and at what source time.
/// `None` on an entry means "placeholder card" (pure
/// audio/title project, or no usable clip).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverRef {
    pub media_path: String,
    pub source_time_secs: f64,
}

/// One recent project. All metadata fields are cached at
/// open/save time; `path` is the only identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentEntry {
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub last_opened_unix: i64,
    #[serde(default)]
    pub canvas_width: u32,
    #[serde(default)]
    pub canvas_height: u32,
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<CoverRef>,
}

#[derive(Debug, Serialize)]
struct RecentFile<'a> {
    version: u32,
    entries: &'a [RecentEntry],
}

/// The recent list, most-recent first. Invariants (enforced by
/// every constructor/mutator): at most [`RECENT_LIMIT`]
/// entries, no duplicate paths under the platform's comparison
/// rules, no empty paths.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecentList {
    entries: Vec<RecentEntry>,
}

impl RecentList {
    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Insert `entry` at the front, removing any existing
    /// entry for the same path (dedupe + move-to-front), then
    /// truncate to [`RECENT_LIMIT`]. An entry with an empty
    /// path is ignored.
    pub fn upsert(&mut self, entry: RecentEntry, windows: bool) {
        if entry.path.trim().is_empty() {
            return;
        }
        let key = normalize_path_key(&entry.path, windows);
        self.entries
            .retain(|existing| normalize_path_key(&existing.path, windows) != key);
        self.entries.insert(0, entry);
        self.entries.truncate(RECENT_LIMIT);
    }

    /// Remove the entry for `path` (platform comparison
    /// rules). Returns whether anything was removed. This is
    /// the explicit user action; missing files are never
    /// auto-removed.
    pub fn remove(&mut self, path: &str, windows: bool) -> bool {
        let key = normalize_path_key(path, windows);
        let before = self.entries.len();
        self.entries
            .retain(|existing| normalize_path_key(&existing.path, windows) != key);
        self.entries.len() != before
    }

    /// Serialise to the on-disk JSON shape.
    pub fn to_json(&self) -> String {
        let file = RecentFile {
            version: RECENT_FORMAT_VERSION,
            entries: &self.entries,
        };
        // Serialising plain data cannot fail; fall back to an
        // empty list rather than panicking in GUI code.
        serde_json::to_string_pretty(&file)
            .unwrap_or_else(|_| "{\"version\":1,\"entries\":[]}".to_string())
    }

    fn sanitized(mut entries: Vec<RecentEntry>, windows: bool) -> RecentList {
        entries.retain(|entry| !entry.path.trim().is_empty());
        let mut seen: Vec<String> = Vec::new();
        entries.retain(|entry| {
            let key = normalize_path_key(&entry.path, windows);
            if seen.contains(&key) {
                false
            } else {
                seen.push(key);
                true
            }
        });
        for entry in &mut entries {
            if !entry.duration_secs.is_finite() || entry.duration_secs < 0.0 {
                entry.duration_secs = 0.0;
            }
            if let Some(cover) = &mut entry.cover {
                if cover.media_path.trim().is_empty() {
                    entry.cover = None;
                } else if !cover.source_time_secs.is_finite() || cover.source_time_secs < 0.0 {
                    cover.source_time_secs = 0.0;
                }
            }
        }
        entries.truncate(RECENT_LIMIT);
        RecentList { entries }
    }
}

/// Comparison key for a project path. Windows: separators
/// unified to `/` and case folded (NTFS is case-insensitive),
/// so `D:\Proj\Demo.strandcut.json` and
/// `d:/proj/demo.strandcut.json` are the same entry. Other
/// platforms: exact, except duplicate/trailing separators are
/// collapsed. A leading `//` (UNC) is preserved so it cannot
/// collide with a local `/` path. This is a dedupe key only —
/// the stored path is never rewritten.
pub fn normalize_path_key(path: &str, windows: bool) -> String {
    let unified: String = if windows {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    let unc = unified.starts_with("//");
    let mut key = String::with_capacity(unified.len());
    let mut last_was_sep = false;
    for ch in unified.chars() {
        if ch == '/' {
            if last_was_sep {
                continue;
            }
            last_was_sep = true;
        } else {
            last_was_sep = false;
        }
        key.push(ch);
    }
    if unc {
        key.insert(0, '/');
    }
    // Strip a trailing separator, but keep roots: "/", "//",
    // and a Windows drive root "c:/".
    while key.len() > 1 && key.ends_with('/') {
        let is_drive_root = key.len() == 3 && key.as_bytes()[1] == b':';
        if is_drive_root || key == "//" {
            break;
        }
        key.pop();
    }
    if windows {
        key.to_lowercase()
    } else {
        key
    }
}

/// Parse recent-file text. Fully tolerant: corrupt JSON, a
/// missing/mismatched version, or a non-array `entries` all
/// yield an empty list (rebuilt on next save, never an error
/// at startup). Individual malformed entries are dropped;
/// valid siblings survive.
pub fn parse_recent(text: &str, windows: bool) -> RecentList {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return RecentList::default();
    };
    if value.get("version").and_then(|v| v.as_u64()) != Some(RECENT_FORMAT_VERSION as u64) {
        return RecentList::default();
    }
    let Some(items) = value.get("entries").and_then(|v| v.as_array()) else {
        return RecentList::default();
    };
    let entries = items
        .iter()
        .filter_map(|item| serde_json::from_value::<RecentEntry>(item.clone()).ok())
        .collect();
    RecentList::sanitized(entries, windows)
}

/// `recent-projects.json` in the per-user config directory
/// (same directory as `preferences.txt`).
pub fn recent_projects_path() -> Option<PathBuf> {
    crate::i18n::user_config_dir().map(|dir| dir.join(RECENT_FILE_NAME))
}

/// Load from an explicit path; a missing or corrupt file is
/// an empty list, never an error.
pub fn load_recent_from(path: &Path) -> RecentList {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_recent(&text, cfg!(windows)),
        Err(_) => RecentList::default(),
    }
}

pub fn load_recent() -> RecentList {
    recent_projects_path()
        .map(|path| load_recent_from(&path))
        .unwrap_or_default()
}

/// Atomically write the list to `path` (temp sibling +
/// rename), creating the parent directory if needed. On
/// failure the previous file is untouched and the temp file
/// is cleaned up.
pub fn save_recent_to(path: &Path, list: &RecentList) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("recent projects dir: {e}"))?;
        }
    }
    let mut tmp_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    tmp_name.push(".tmp");
    let tmp_path = path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, list.to_json() + "\n")
        .map_err(|e| format!("recent projects write: {e}"))?;
    match std::fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(format!("recent projects rename: {e}"))
        }
    }
}

pub fn save_recent(list: &RecentList) -> Result<(), String> {
    let path = recent_projects_path().ok_or_else(|| "no config directory".to_string())?;
    save_recent_to(&path, list)
}

/// Record an opened/saved project in the file at `path`:
/// load, upsert (dedupe + front + cap), save back. Returns
/// the updated list for immediate UI refresh.
pub fn record_recent_at(
    path: &Path,
    entry: RecentEntry,
    windows: bool,
) -> Result<RecentList, String> {
    let mut list = load_recent_from(path);
    list.upsert(entry, windows);
    save_recent_to(path, &list)?;
    Ok(list)
}

/// Remove `project_path` from the file at `path` and save.
/// Returns whether an entry was removed; the file is only
/// rewritten when something changed.
pub fn remove_recent_at(path: &Path, project_path: &str, windows: bool) -> Result<bool, String> {
    let mut list = load_recent_from(path);
    if !list.remove(project_path, windows) {
        return Ok(false);
    }
    save_recent_to(path, &list)?;
    Ok(true)
}

/// True when the entry's project file is not (currently) a
/// readable file — the card greys out with a "file missing"
/// marker. Never auto-removes the entry.
pub fn entry_file_missing(entry: &RecentEntry) -> bool {
    !Path::new(&entry.path).is_file()
}

/// Pick the cover frame source for a project (home plan §3):
/// in the active timeline, in display order (video tracks on
/// top, see [`display_track_order`]), the first clip on a
/// visible track that is Video or Image and resolves to a
/// media item. The frame time is
/// `source_in + min(1.0, duration / 2)` to skip black first
/// frames. Pure audio/title projects (or clips whose media
/// is dangling) yield `None` → placeholder card.
pub fn pick_cover(project: &Project, media_base: &Path) -> Option<CoverRef> {
    let timeline = project.active_timeline().ok()?;
    for &track_index in &display_track_order(timeline) {
        let track = &timeline.tracks[track_index];
        if !track.visible {
            continue;
        }
        for clip in track.clips_sorted() {
            if clip.kind != ClipKind::Video && clip.kind != ClipKind::Image {
                continue;
            }
            let Some(media_id) = clip.media_id else {
                continue;
            };
            let Ok(media) = project.media_item(media_id) else {
                continue;
            };
            let duration = if clip.duration_secs.is_finite() {
                clip.duration_secs.max(0.0)
            } else {
                0.0
            };
            let source_in = if clip.source_in_secs.is_finite() {
                clip.source_in_secs.max(0.0)
            } else {
                0.0
            };
            return Some(CoverRef {
                media_path: resolve_media_path(media_base, &media.path)
                    .to_string_lossy()
                    .into_owned(),
                source_time_secs: source_in + (duration / 2.0).min(1.0),
            });
        }
    }
    None
}

/// Build the cache entry for a project that was just opened
/// or saved at `project_path`. Name comes from the project
/// (file stem fallback), canvas/duration from the active
/// timeline, cover from [`pick_cover`] with media resolved
/// against the project directory.
pub fn entry_from_project(project_path: &Path, project: &Project, now_unix: i64) -> RecentEntry {
    let media_base = project_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = if project.name.trim().is_empty() {
        // File name minus the double extension
        // (`.strandcut.json` / legacy `.scrubline.json`).
        let file_name = project_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        [".strandcut.json", ".scrubline.json", ".json"]
            .iter()
            .find_map(|suffix| file_name.strip_suffix(suffix))
            .unwrap_or(&file_name)
            .to_string()
    } else {
        project.name.clone()
    };
    let (canvas_width, canvas_height, duration_secs) = match project.active_timeline() {
        Ok(timeline) => (timeline.width, timeline.height, timeline.duration_secs()),
        Err(_) => (0, 0, 0.0),
    };
    RecentEntry {
        path: project_path.to_string_lossy().into_owned(),
        name,
        last_opened_unix: now_unix,
        canvas_width,
        canvas_height,
        duration_secs,
        cover: pick_cover(project, &media_base),
    }
}

/// Current unix time in seconds (0 if the clock is before the
/// epoch, which only affects the relative-time label).
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Bilingual relative-time label for a card: just now /
/// N minutes / N hours / N days ago, then a `YYYY-MM-DD`
/// date (UTC; at 30+ days the exact day boundary is not
/// worth a timezone dependency). Future timestamps (clock
/// skew) read as "just now".
pub fn format_relative_time(now_unix: i64, then_unix: i64, lang: Lang) -> String {
    let diff = now_unix.saturating_sub(then_unix);
    let (en, zh) = if diff < 60 {
        ("just now".to_string(), "刚刚".to_string())
    } else if diff < 3600 {
        let minutes = diff / 60;
        (
            if minutes == 1 {
                "1 minute ago".to_string()
            } else {
                format!("{minutes} minutes ago")
            },
            format!("{minutes} 分钟前"),
        )
    } else if diff < 86_400 {
        let hours = diff / 3600;
        (
            if hours == 1 {
                "1 hour ago".to_string()
            } else {
                format!("{hours} hours ago")
            },
            format!("{hours} 小时前"),
        )
    } else if diff < 30 * 86_400 {
        let days = diff / 86_400;
        (
            if days == 1 {
                "1 day ago".to_string()
            } else {
                format!("{days} days ago")
            },
            format!("{days} 天前"),
        )
    } else {
        let date = format_unix_date_utc(then_unix);
        (date.clone(), date)
    };
    match lang {
        Lang::En => en,
        Lang::Zh => zh,
    }
}

/// `YYYY-MM-DD` (UTC) for a unix timestamp, via the
/// civil-from-days algorithm — no date crate needed.
fn format_unix_date_utc(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    // Howard Hinnant's civil_from_days, shifted epoch 0000-03-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use strandcut_core::{Clip, MediaItem, MediaKind, Timeline, Track};

    fn entry(path: &str) -> RecentEntry {
        RecentEntry {
            path: path.to_string(),
            name: "demo".to_string(),
            last_opened_unix: 1_798_000_000,
            canvas_width: 1920,
            canvas_height: 1080,
            duration_secs: 46.2,
            cover: Some(CoverRef {
                media_path: "/media/clip.mp4".to_string(),
                source_time_secs: 1.0,
            }),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "strandcut-recent-test-{tag}-{}-{}",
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
    fn upsert_dedupes_moves_to_front_and_caps() {
        let mut list = RecentList::default();
        assert!(list.is_empty());
        for i in 0..30 {
            list.upsert(entry(&format!("/p/{i}.strandcut.json")), false);
        }
        assert_eq!(list.entries().len(), RECENT_LIMIT);
        // Newest first; the six oldest fell off.
        assert_eq!(list.entries()[0].path, "/p/29.strandcut.json");
        assert_eq!(list.entries()[23].path, "/p/6.strandcut.json");
        // Re-opening an existing entry moves it to the front
        // with fresh metadata, without duplicating.
        let mut refreshed = entry("/p/10.strandcut.json");
        refreshed.name = "renamed".to_string();
        list.upsert(refreshed, false);
        assert_eq!(list.entries().len(), RECENT_LIMIT);
        assert_eq!(list.entries()[0].path, "/p/10.strandcut.json");
        assert_eq!(list.entries()[0].name, "renamed");
        assert_eq!(
            list.entries()
                .iter()
                .filter(|e| e.path == "/p/10.strandcut.json")
                .count(),
            1
        );
        // Empty path is ignored.
        list.upsert(entry("  "), false);
        assert_eq!(list.entries().len(), RECENT_LIMIT);
    }

    #[test]
    fn windows_path_normalization() {
        // Case + separators unified on Windows.
        assert_eq!(
            normalize_path_key(r"D:\Projects\Demo.strandcut.json", true),
            "d:/projects/demo.strandcut.json"
        );
        assert_eq!(
            normalize_path_key("d:/projects/demo.strandcut.json", true),
            normalize_path_key(r"D:\PROJECTS\DEMO.STRANDCUT.JSON", true)
        );
        // Duplicate and trailing separators collapse; roots keep.
        assert_eq!(normalize_path_key(r"C:\\a\\\\b\\", true), "c:/a/b");
        assert_eq!(normalize_path_key("C:\\", true), "c:/");
        assert_eq!(
            normalize_path_key(r"\\server\share\demo.json", true),
            "//server/share/demo.json"
        );
        // Non-Windows: case and backslashes are significant.
        assert_eq!(
            normalize_path_key("/Home/Demo.strandcut.json", false),
            "/Home/Demo.strandcut.json"
        );
        assert_ne!(
            normalize_path_key("/a/B.json", false),
            normalize_path_key("/a/b.json", false)
        );
        assert_eq!(normalize_path_key("/a//b/", false), "/a/b");
        assert_eq!(normalize_path_key("/", false), "/");
        // Dedupe honours the flag end to end.
        let mut list = RecentList::default();
        list.upsert(entry(r"D:\Proj\Demo.strandcut.json"), true);
        list.upsert(entry("d:/proj/demo.strandcut.json"), true);
        assert_eq!(list.entries().len(), 1);
        assert_eq!(list.entries()[0].path, "d:/proj/demo.strandcut.json");
        // Removal too.
        assert!(list.remove(r"D:\PROJ\DEMO.STRANDCUT.JSON", true));
        assert!(list.is_empty());
        assert!(!list.remove(r"D:\PROJ\DEMO.STRANDCUT.JSON", true));
    }

    #[test]
    fn parse_tolerates_corruption() {
        // Not JSON, wrong version, missing version, entries
        // not an array: all empty, never an error.
        assert!(parse_recent("not json {", false).is_empty());
        assert!(parse_recent("", false).is_empty());
        assert!(parse_recent(r#"{"version":2,"entries":[]}"#, false).is_empty());
        assert!(parse_recent(r#"{"entries":[]}"#, false).is_empty());
        assert!(parse_recent(r#"{"version":1,"entries":{}}"#, false).is_empty());
        assert!(parse_recent(r#"{"version":1}"#, false).is_empty());
        // Malformed entries drop; valid siblings survive with
        // defaults for missing metadata.
        let list = parse_recent(
            r#"{"version":1,"entries":[
                {"path":"/p/a.strandcut.json"},
                {"name":"no path"},
                42,
                {"path":"   "},
                {"path":"/p/b.strandcut.json","duration_secs":-3,
                 "cover":{"media_path":"","source_time_secs":2.0}}
            ]}"#,
            false,
        );
        assert_eq!(list.entries().len(), 2);
        assert_eq!(list.entries()[0].path, "/p/a.strandcut.json");
        assert_eq!(list.entries()[0].name, "");
        assert_eq!(list.entries()[0].cover, None);
        // Negative duration clamped; empty cover dropped.
        assert_eq!(list.entries()[1].duration_secs, 0.0);
        assert_eq!(list.entries()[1].cover, None);
        // Duplicates in the file dedupe (first wins) and the
        // cap applies on load too.
        let mut text = String::from(r#"{"version":1,"entries":["#);
        for i in 0..30 {
            text.push_str(&format!(r#"{{"path":"/p/{i}.json"}},"#));
        }
        text.push_str(r#"{"path":"/p/0.json"}]}"#);
        let list = parse_recent(&text, false);
        assert_eq!(list.entries().len(), RECENT_LIMIT);
        assert_eq!(list.entries()[0].path, "/p/0.json");
    }

    #[test]
    fn json_round_trip_and_atomic_file_io() {
        let dir = temp_dir("io");
        // Parent dir is created; write is atomic (no .tmp left).
        let file = dir.join("nested/recent-projects.json");
        let mut list = RecentList::default();
        list.upsert(entry("/p/demo.strandcut.json"), false);
        let mut audio_only = entry("/p/podcast.strandcut.json");
        audio_only.cover = None;
        list.upsert(audio_only, false);
        save_recent_to(&file, &list).unwrap();
        assert!(!dir.join("nested/recent-projects.json.tmp").exists());
        let loaded = load_recent_from(&file);
        assert_eq!(loaded, list);
        // On-disk shape matches the plan (§2).
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"version\": 1"), "{text}");
        assert!(text.contains("\"last_opened_unix\": 1798000000"), "{text}");
        assert!(text.contains("\"canvas_width\": 1920"), "{text}");
        assert!(
            text.contains("\"media_path\": \"/media/clip.mp4\""),
            "{text}"
        );
        // Overwrite replaces cleanly.
        save_recent_to(&file, &RecentList::default()).unwrap();
        assert!(load_recent_from(&file).is_empty());
        // Missing file loads empty.
        assert!(load_recent_from(&dir.join("absent.json")).is_empty());
        // Corrupt file loads empty and is rebuilt on record.
        std::fs::write(&file, "{broken").unwrap();
        assert!(load_recent_from(&file).is_empty());
        let recorded = record_recent_at(&file, entry("/p/new.strandcut.json"), false).unwrap();
        assert_eq!(recorded.entries().len(), 1);
        assert_eq!(load_recent_from(&file), recorded);
        // Remove: hit rewrites, miss leaves the file alone.
        assert!(remove_recent_at(&file, "/p/new.strandcut.json", false).unwrap());
        assert!(load_recent_from(&file).is_empty());
        assert!(!remove_recent_at(&file, "/p/new.strandcut.json", false).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_failures_are_explicit_and_clean() {
        let dir = temp_dir("fail");
        // Parent path is a regular file: create_dir_all fails.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let err = save_recent_to(&blocker.join("recent.json"), &RecentList::default()).unwrap_err();
        assert!(err.contains("recent projects dir"), "{err}");
        // Destination is a non-empty directory: rename fails,
        // temp file is cleaned up, destination untouched.
        let dest = dir.join("recent-projects.json");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), b"x").unwrap();
        let err = save_recent_to(&dest, &RecentList::default()).unwrap_err();
        assert!(err.contains("recent projects rename"), "{err}");
        assert!(!dir.join("recent-projects.json.tmp").exists());
        assert!(dest.join("keep.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_path_and_missing_file_probe() {
        // Real config dir (read-only probe; nothing written).
        if let Some(path) = recent_projects_path() {
            assert!(path.ends_with(RECENT_FILE_NAME));
        }
        let _ = load_recent();
        assert!(now_unix() > 1_700_000_000);
        let dir = temp_dir("missing");
        let project = dir.join("demo.strandcut.json");
        assert!(entry_file_missing(&entry(&project.to_string_lossy())));
        std::fs::write(&project, b"{}").unwrap();
        assert!(!entry_file_missing(&entry(&project.to_string_lossy())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn media(id: u64, path: &str, kind: MediaKind) -> MediaItem {
        MediaItem {
            id,
            path: path.to_string(),
            kind,
            duration_secs: None,
            width: None,
            height: None,
        }
    }

    fn clip(id: u64, kind: ClipKind, start: f64, duration: f64, media_id: Option<u64>) -> Clip {
        let mut clip = Clip::basic(id, kind, start, duration);
        clip.media_id = media_id;
        clip
    }

    /// Project with the given tracks on its active timeline.
    fn project_with_tracks(tracks: Vec<Track>) -> Project {
        let mut project = Project::new("demo");
        project.media = vec![
            media(10, "clip-a.mp4", MediaKind::Video),
            media(11, "/abs/clip-b.mp4", MediaKind::Video),
            media(12, "still.png", MediaKind::Image),
            media(13, "voice.wav", MediaKind::Audio),
        ];
        let timeline_id = project.active_timeline_id.unwrap();
        let timeline = project.timeline_mut(timeline_id).unwrap();
        timeline.tracks = tracks;
        project
    }

    fn track(id: u64, name: &str, visible: bool, clips: Vec<Clip>) -> Track {
        let mut track = Track::new(id, name);
        track.visible = visible;
        track.clips = clips;
        track
    }

    #[test]
    fn cover_picks_first_visible_video_in_display_order() {
        // Display order: media tracks in model order (top
        // first), then Titles. The top track is hidden, the
        // Titles track holds a text clip, so the cover comes
        // from the second media track's earliest video clip —
        // not the image clip that starts later on it, and not
        // the audio clip before it.
        let mut video = clip(3, ClipKind::Video, 5.0, 8.0, Some(10));
        video.source_in_secs = 2.5;
        let project = project_with_tracks(vec![
            track(
                1,
                "Hidden",
                false,
                vec![clip(1, ClipKind::Video, 0.0, 8.0, Some(11))],
            ),
            track(
                2,
                "Video",
                true,
                vec![
                    clip(2, ClipKind::Audio, 0.0, 20.0, Some(13)),
                    clip(4, ClipKind::Image, 20.0, 5.0, Some(12)),
                    video,
                ],
            ),
            track(
                3,
                "Titles",
                true,
                vec![clip(5, ClipKind::Text, 0.0, 3.0, None)],
            ),
        ]);
        let cover = pick_cover(&project, Path::new("/projects/demo")).unwrap();
        // Relative media path resolved against the project
        // dir. Compare as paths: the joined string uses the
        // OS separator (backslashes on Windows).
        assert_eq!(
            Path::new(&cover.media_path),
            Path::new("/projects/demo/clip-a.mp4")
        );
        // source_in + min(1.0, 8/2) = 2.5 + 1.0.
        assert_eq!(cover.source_time_secs, 3.5);
    }

    #[test]
    fn cover_short_clip_and_image_and_dangling_media() {
        // Short clip: half its duration, not a full second.
        let mut short = clip(1, ClipKind::Video, 0.0, 0.8, Some(11));
        short.source_in_secs = 4.0;
        let project = project_with_tracks(vec![track(1, "V", true, vec![short])]);
        let cover = pick_cover(&project, Path::new("/p")).unwrap();
        assert_eq!(Path::new(&cover.media_path), Path::new("/abs/clip-b.mp4"));
        assert!((cover.source_time_secs - 4.4).abs() < 1e-9);
        // Dangling media id and media-less video clips are
        // skipped, falling through to the image clip.
        let project = project_with_tracks(vec![track(
            1,
            "V",
            true,
            vec![
                clip(1, ClipKind::Video, 0.0, 8.0, Some(999)),
                clip(2, ClipKind::Video, 8.0, 8.0, None),
                clip(3, ClipKind::Image, 16.0, 5.0, Some(12)),
            ],
        )]);
        let cover = pick_cover(&project, Path::new("/p")).unwrap();
        assert_eq!(Path::new(&cover.media_path), Path::new("/p/still.png"));
        assert_eq!(cover.source_time_secs, 1.0);
    }

    #[test]
    fn cover_none_for_audio_title_and_empty_projects() {
        // Pure audio + titles: placeholder.
        let project = project_with_tracks(vec![
            track(
                1,
                "Audio",
                true,
                vec![clip(1, ClipKind::Audio, 0.0, 30.0, Some(13))],
            ),
            track(
                2,
                "Titles",
                true,
                vec![clip(2, ClipKind::Text, 0.0, 3.0, None)],
            ),
        ]);
        assert_eq!(pick_cover(&project, Path::new("/p")), None);
        // No tracks at all.
        let project = project_with_tracks(vec![]);
        assert_eq!(pick_cover(&project, Path::new("/p")), None);
        // No active timeline.
        let mut project = project_with_tracks(vec![]);
        project.active_timeline_id = None;
        assert_eq!(pick_cover(&project, Path::new("/p")), None);
        // All video hidden: placeholder, not a hidden frame.
        let project = project_with_tracks(vec![track(
            1,
            "V",
            false,
            vec![clip(1, ClipKind::Video, 0.0, 8.0, Some(10))],
        )]);
        assert_eq!(pick_cover(&project, Path::new("/p")), None);
    }

    #[test]
    fn entry_from_project_caches_metadata() {
        let mut project = project_with_tracks(vec![track(
            1,
            "V",
            true,
            vec![clip(1, ClipKind::Video, 0.0, 46.2, Some(10))],
        )]);
        let entry = entry_from_project(
            Path::new("/projects/demo/demo.strandcut.json"),
            &project,
            1_798_000_000,
        );
        assert_eq!(entry.path, "/projects/demo/demo.strandcut.json");
        assert_eq!(entry.name, "demo");
        assert_eq!(entry.last_opened_unix, 1_798_000_000);
        assert_eq!((entry.canvas_width, entry.canvas_height), (1920, 1080));
        assert!((entry.duration_secs - 46.2).abs() < 1e-9);
        assert_eq!(
            Path::new(&entry.cover.unwrap().media_path),
            Path::new("/projects/demo/clip-a.mp4")
        );
        // Blank project name falls back to the file stem; a
        // timeline-less project caches zeroes, no cover.
        project.name = "  ".to_string();
        project.timelines = vec![Timeline::new(7, "T", 1280, 720, 30.0)];
        project.active_timeline_id = None;
        let entry = entry_from_project(Path::new("/x/my film.strandcut.json"), &project, 5);
        assert_eq!(entry.name, "my film");
        assert_eq!((entry.canvas_width, entry.canvas_height), (0, 0));
        assert_eq!(entry.duration_secs, 0.0);
        assert_eq!(entry.cover, None);
    }

    #[test]
    fn relative_time_bilingual_buckets() {
        let now = 1_798_000_000;
        let cases: [(i64, &str, &str); 12] = [
            (0, "just now", "刚刚"),
            (59, "just now", "刚刚"),
            (-3600, "just now", "刚刚"), // clock skew
            (60, "1 minute ago", "1 分钟前"),
            (45 * 60, "45 minutes ago", "45 分钟前"),
            (3600, "1 hour ago", "1 小时前"),
            (5 * 3600, "5 hours ago", "5 小时前"),
            (86_400, "1 day ago", "1 天前"),
            (4 * 86_400, "4 days ago", "4 天前"),
            (29 * 86_400, "29 days ago", "29 天前"),
            // 30+ days: absolute UTC date of the timestamp.
            (30 * 86_400, "2026-11-23", "2026-11-23"),
            (400 * 86_400, "2025-11-18", "2025-11-18"),
        ];
        for (age, en, zh) in cases {
            assert_eq!(
                format_relative_time(now, now - age, Lang::En),
                en,
                "age {age}"
            );
            assert_eq!(
                format_relative_time(now, now - age, Lang::Zh),
                zh,
                "age {age}"
            );
        }
        // Date conversion anchors (verified against `date -u`).
        assert_eq!(format_unix_date_utc(0), "1970-01-01");
        assert_eq!(format_unix_date_utc(1_700_000_000), "2023-11-14");
        assert_eq!(format_unix_date_utc(1_798_000_000), "2026-12-23");
        assert_eq!(format_unix_date_utc(-1), "1969-12-31");
    }
}

//! One MCP editing session: a core [`Editor`] plus the
//! project path and dirty flag, mirroring the GUI session's
//! semantics (same track conventions, same generated-media
//! placement, same undo rules) without the Slint shell.
//!
//! Every timeline mutation goes through core commands, so
//! MCP edits are validated and undoable exactly like GUI
//! edits. The two known non-command creations (media-library
//! entries, named tracks) behave the same as in the GUI:
//! undoing the clip edit that follows leaves them behind.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use strandcut_core::{
    load_project, parse_subtitles, save_project_atomic, serialize_subtitles, Clip, ClipId,
    ClipKind, Command, Editor, ExportPreferences, Marker, MarkerId, MediaId, MediaItem, MediaKind,
    Project, SubtitleCue, SubtitleFormat, TextStyle, TimelineId, Track, TrackId,
};

pub const TITLE_TRACK_NAME: &str = "Titles";
pub const SUBTITLE_TRACK_NAME: &str = "Subtitles";
pub const VOICEOVER_TRACK_NAME: &str = "Voiceover";
pub const VOCALS_TRACK_NAME: &str = "Vocals";
pub const ACCOMPANIMENT_TRACK_NAME: &str = "Accompaniment";
pub const IMAGE_CLIP_DURATION_SECS: f64 = 5.0;
pub const TITLE_CLIP_DURATION_SECS: f64 = 3.0;
pub const SUBTITLE_CLIP_DURATION_SECS: f64 = 2.0;

pub type ToolResult = Result<Value, String>;

/// The session an MCP server process drives. At most one
/// project is open; `project_new` / `project_open` replace
/// it (refusing to drop unsaved changes unless the caller
/// explicitly discards them).
#[derive(Default)]
pub struct McpState {
    editor: Option<Editor>,
    project_path: Option<PathBuf>,
    dirty: bool,
}

// ---- JSON shaping -------------------------------------------

pub fn kind_str(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Video => "video",
        MediaKind::Audio => "audio",
        MediaKind::Image => "image",
    }
}

pub fn clip_kind_str(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Video => "video",
        ClipKind::Audio => "audio",
        ClipKind::Image => "image",
        ClipKind::Text => "title",
        ClipKind::Subtitle => "subtitle",
    }
}

fn media_item_json(media: &MediaItem) -> Value {
    json!({
        "media_id": media.id,
        "path": media.path,
        "name": clip_display_name(Path::new(&media.path)),
        "kind": kind_str(media.kind),
        "duration_secs": media.duration_secs,
        "width": media.width,
        "height": media.height,
    })
}

pub fn marker_json(marker: &Marker) -> Value {
    json!({
        "marker_id": marker.id,
        "time_secs": marker.time_secs,
        "duration_secs": marker.duration_secs,
        "end_secs": marker.end_secs(),
        "name": marker.name,
        "color": marker.color,
    })
}

pub fn clip_json(clip: &Clip, track_id: TrackId) -> Value {
    json!({
        "clip_id": clip.id,
        "track_id": track_id,
        "kind": clip_kind_str(clip.kind),
        "name": clip.name,
        "media_id": clip.media_id,
        "start_secs": clip.start_secs,
        "duration_secs": clip.duration_secs,
        "end_secs": clip.end_secs(),
        "source_in_secs": clip.source_in_secs,
        "source_span_secs": clip.source_span_secs(),
        "speed": clip.p1.speed,
        "opacity": clip.opacity,
        "text": clip.text,
        "text_style": clip.text_style.as_ref().map(|s| serde_json::to_value(s).unwrap_or(Value::Null)),
        "p1": serde_json::to_value(&clip.p1).unwrap_or(Value::Null),
    })
}

pub fn export_preferences_json(prefs: &ExportPreferences) -> Value {
    json!({
        "resolution": match prefs.resolution {
            strandcut_core::ExportResolution::Canvas => "canvas",
            strandcut_core::ExportResolution::P720 => "720p",
            strandcut_core::ExportResolution::P1080 => "1080p",
            strandcut_core::ExportResolution::P2160 => "4k",
        },
        "fps": prefs.fps,
        "crf": prefs.crf,
        "encoder": match prefs.encoder {
            strandcut_core::ExportEncoder::Software => "software",
            strandcut_core::ExportEncoder::Nvenc => "nvenc",
            strandcut_core::ExportEncoder::QuickSync => "qsv",
            strandcut_core::ExportEncoder::Amf => "amf",
        },
        "codec": match prefs.codec {
            strandcut_core::ExportCodec::H264 => "h264",
            strandcut_core::ExportCodec::Hevc => "hevc",
            strandcut_core::ExportCodec::Av1 => "av1",
            strandcut_core::ExportCodec::Vp9 => "vp9",
            strandcut_core::ExportCodec::ProRes => "prores",
            strandcut_core::ExportCodec::Mpeg4 => "mpeg4",
        },
        "subtitles": match prefs.subtitles {
            strandcut_core::SubtitleExportMode::Burn => "burn",
            strandcut_core::SubtitleExportMode::Embed => "embed",
            strandcut_core::SubtitleExportMode::Both => "both",
            strandcut_core::SubtitleExportMode::None => "none",
        },
        "audio_bitrate_kbps": prefs.audio_bitrate_kbps,
    })
}

/// Merge a partial style object over the current style.
/// Unknown keys are an error so typos do not pass silently.
pub fn merge_text_style(current: &TextStyle, patch: &Value) -> Result<TextStyle, String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "style must be an object".to_string())?;
    let mut style = current.clone();
    for (key, value) in obj {
        match key.as_str() {
            "font_size_px" => {
                style.font_size_px = value
                    .as_f64()
                    .ok_or_else(|| "style.font_size_px must be a number".to_string())?;
            }
            "color" => {
                style.color = value
                    .as_str()
                    .ok_or_else(|| "style.color must be a #RRGGBB string".to_string())?
                    .to_string();
            }
            "align" => {
                style.align = match value.as_str() {
                    Some("left") => strandcut_core::TextAlign::Left,
                    Some("center") => strandcut_core::TextAlign::Center,
                    Some("right") => strandcut_core::TextAlign::Right,
                    _ => return Err("style.align must be left|center|right".into()),
                };
            }
            "anchor" => {
                style.anchor = match value.as_str() {
                    Some("top") => strandcut_core::TitleAnchor::Top,
                    Some("center") => strandcut_core::TitleAnchor::Center,
                    Some("bottom") => strandcut_core::TitleAnchor::Bottom,
                    _ => return Err("style.anchor must be top|center|bottom".into()),
                };
            }
            "outline_px" => {
                style.outline_px = value
                    .as_f64()
                    .ok_or_else(|| "style.outline_px must be a number".to_string())?;
            }
            "box_background" => {
                style.box_background = value
                    .as_bool()
                    .ok_or_else(|| "style.box_background must be a boolean".to_string())?;
            }
            other => {
                return Err(format!(
                    "unknown style field '{other}' (font_size_px|color|align|anchor|\
                     outline_px|box_background)"
                ))
            }
        }
    }
    Ok(style)
}

fn track_accepts(kind: ClipKind, track_name: &str) -> bool {
    match kind {
        ClipKind::Text => track_name == TITLE_TRACK_NAME,
        ClipKind::Subtitle => track_name == SUBTITLE_TRACK_NAME,
        _ => track_name != TITLE_TRACK_NAME && track_name != SUBTITLE_TRACK_NAME,
    }
}

fn first_line_name(text: &str, fallback: &str) -> String {
    let name: String = text
        .lines()
        .next()
        .unwrap_or(fallback)
        .trim()
        .chars()
        .take(40)
        .collect();
    if name.is_empty() {
        fallback.to_string()
    } else {
        name
    }
}

/// ffprobe reports some still images with a bogus duration;
/// known image extensions win (same rule as the CLI).
fn classify_image_by_extension(
    path: &Path,
    mut info: strandcut_media::MediaInfo,
) -> strandcut_media::MediaInfo {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if [
        ".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".tif", ".tiff",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        info.kind = MediaKind::Image;
    }
    info
}

pub fn clip_display_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "clip".to_string())
}

pub fn stored_media_path(project_path: Option<&Path>, media_path: &Path) -> String {
    if let Some(parent) = project_path.and_then(Path::parent) {
        // Compare absolute forms so a relative project path
        // still relativizes media under it.
        let parent_abs = std::path::absolute(parent).unwrap_or_else(|_| parent.to_path_buf());
        let media_abs =
            std::path::absolute(media_path).unwrap_or_else(|_| media_path.to_path_buf());
        if let Ok(relative) = media_abs.strip_prefix(&parent_abs) {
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

/// Same-file check tolerant of relative/absolute spellings
/// (canonicalize when possible, absolute-path compare
/// otherwise). Used by the overwrite guards.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()))
    };
    canon(a) == canon(b)
}

/// Unique generated-file path: `<stem>-<unix_secs>.<ext>`,
/// suffixed until free (same scheme as the GUI).
pub fn generated_file(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut path = dir.join(format!("{stem}-{stamp}.{ext}"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{stem}-{stamp}-{n}.{ext}"));
        n += 1;
    }
    path
}

// --- Split impl blocks (engineering batch A) ---
mod clips;
mod markers;
mod media;
mod project;
mod text;

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: u64, kind: ClipKind, start_secs: f64, duration_secs: f64) -> Clip {
        Clip {
            id,
            kind,
            media_id: None,
            name: format!("clip-{id}"),
            start_secs,
            duration_secs,
            source_in_secs: 0.0,
            text: None,
            text_style: None,
            opacity: 1.0,
            p1: Default::default(),
        }
    }

    fn state_with(project: Project) -> McpState {
        McpState {
            editor: Some(Editor::new(project)),
            project_path: None,
            dirty: false,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "strandcut-mcp-state-test-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal 48 kHz mono WAV with `data_len` silent bytes.
    fn write_wav(path: &Path, data_len: usize) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&96_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data_len as u32).to_le_bytes());
        bytes.resize(bytes.len() + data_len, 0);
        std::fs::write(path, bytes).unwrap();
    }

    fn ffprobe_available() -> bool {
        std::process::Command::new("ffprobe")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[test]
    fn pure_path_helpers() {
        assert_eq!(clip_display_name(Path::new("/")), "clip");
        assert_eq!(clip_display_name(Path::new("..")), "clip");
        assert_eq!(clip_display_name(Path::new("a/b.mp4")), "b");
        assert_eq!(clip_display_name(Path::new("a/dir/")), "dir");
        // Media under the project dir relativizes; the dir
        // itself and outside paths stay as given.
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("proj/c.mp4")
            ),
            "c.mp4"
        );
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("proj")
            ),
            "proj"
        );
        assert_eq!(
            stored_media_path(
                Some(Path::new("proj/demo.strandcut.json")),
                Path::new("else/c.mp4")
            ),
            "else/c.mp4"
        );
        assert_eq!(stored_media_path(None, Path::new("x.mp4")), "x.mp4");
        // Nonexistent paths compare by absolute spelling.
        assert!(same_file(
            Path::new("nope/x.json"),
            Path::new("./nope/x.json")
        ));
        assert!(!same_file(
            Path::new("nope/x.json"),
            Path::new("nope/y.json")
        ));
        // A root project path has no parent or file name:
        // generated media falls back to ./clip.strandcut-media.
        let mut state = McpState::new();
        state.project_path = Some(PathBuf::from("/"));
        assert_eq!(
            state.generated_media_dir(),
            PathBuf::from(".").join("clip.strandcut-media")
        );
        state.project_path = Some(PathBuf::from("/tmp/plain.json"));
        assert_eq!(
            state.generated_media_dir(),
            PathBuf::from("/tmp/plain.strandcut-media")
        );
    }

    #[test]
    fn merge_text_style_center_and_unknown() {
        let style = merge_text_style(
            &TextStyle::default(),
            &json!({ "align": "center", "anchor": "center" }),
        )
        .unwrap();
        assert_eq!(style.align, strandcut_core::TextAlign::Center);
        assert_eq!(style.anchor, strandcut_core::TitleAnchor::Center);
        let err = merge_text_style(&TextStyle::default(), &json!({ "bogus": 1 })).unwrap_err();
        assert!(err.contains("unknown style field 'bogus'"), "{err}");
    }

    #[test]
    fn no_active_timeline_defensive_errors() {
        // project_open rejects such files, but the session
        // methods must still fail explicitly, never panic,
        // if a broken project ever reaches them.
        let mut project = Project::new("broken");
        project.timelines[0]
            .tracks
            .first_mut()
            .unwrap()
            .clips
            .push(clip(10, ClipKind::Video, 0.0, 2.0));
        project.active_timeline_id = None;
        let mut state = state_with(project);
        assert!(state
            .info_json()
            .unwrap_err()
            .contains("no active timeline"));
        assert!(state
            .timeline_id()
            .unwrap_err()
            .contains("no active timeline"));
        assert!(state.timeline_snapshot_json().is_err());
        assert!(state.clip_json_by_id(10).is_err());
        assert!(state.subtitle_cues().is_err());
        assert_eq!(state.timeline_fps(), 30.0);
        assert!(state.clip_move(10, None, 1.0).is_err());
        assert!(state.clip_trim(10, Some(0.0), None, None).is_err());
        assert!(state.clip_split(10, 1.0).is_err());
        assert!(state.clip_set_speed(10, 2.0).is_err());
        assert!(state.title_add("T", 0.0, 1.0, None).is_err());
        assert!(state.subtitle_add("S", 0.0, 1.0).is_err());
        assert!(state.text_update(10, Some("x".into()), None).is_err());
        assert!(state.canvas_set(1280, 720, 30.0).is_err());
        assert!(state.ensure_named_track("Titles", 0).is_err());
        assert!(state.subtitle_track().is_err());
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "cue".into(),
        };
        assert!(state.subtitles_import_cues(&[cue]).is_err());
        assert!(state
            .replace_clip_media(10, Path::new("/nonexistent.mp4"), true)
            .is_err());
    }

    #[test]
    fn missing_active_timeline_defensive_errors() {
        let mut project = Project::new("broken");
        project.media.push(MediaItem {
            id: 50,
            path: "clip.mp4".into(),
            kind: MediaKind::Video,
            duration_secs: Some(2.0),
            width: Some(320),
            height: Some(240),
        });
        let mut video = clip(10, ClipKind::Video, 0.0, 2.0);
        video.media_id = Some(50);
        project.timelines[0].tracks[0].clips.push(video);
        project.active_timeline_id = Some(999);
        project.next_id = 100;
        let mut state = state_with(project);
        assert_eq!(state.timeline_id().unwrap(), 999);
        for err in [
            state.track_add("V2", None).unwrap_err(),
            state.title_add("T", 0.0, 1.0, None).unwrap_err(),
            state.subtitle_add("S", 0.0, 1.0).unwrap_err(),
            state.canvas_set(1280, 720, 30.0).unwrap_err(),
            state.add_media_clip(50, None, None, None, 0.0).unwrap_err(),
            state.clip_move(10, None, 1.0).unwrap_err(),
        ] {
            assert!(err.contains("not found"), "{err}");
        }
        assert!(state.ensure_named_track("Titles", 0).is_err());
        assert!(state.subtitle_track().is_err());
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "cue".into(),
        };
        assert!(state.subtitles_import_cues(&[cue]).is_err());
        // The clip's media source lookup also fails cleanly.
        assert!(state.clip_media_source(10).is_err());
        // And with no project at all.
        assert!(McpState::new().find_clip(10).is_err());
    }

    #[test]
    fn execute_and_history_failures() {
        // execute with no project open.
        let mut state = McpState::new();
        let err = state
            .execute(Command::SetCanvas {
                timeline_id: 1,
                old: (1920, 1080, 30.0),
                new: (1280, 720, 30.0),
            })
            .unwrap_err();
        assert!(err.contains("no project is open"), "{err}");

        // Undo whose inverse no longer applies (project
        // mutated outside the command layer) errors and
        // keeps the undo step.
        let mut state = McpState::new();
        state.project_new("History", true).unwrap();
        state.title_add("T", 0.0, 1.0, None).unwrap();
        state.editor.as_mut().unwrap().project.timelines[0].tracks[0]
            .clips
            .clear();
        assert!(state.undo().is_err());
        assert!(state.editor().unwrap().can_undo());

        // Redo into a track that no longer exists errors.
        let mut state = McpState::new();
        state.project_new("History", true).unwrap();
        state.title_add("T", 0.0, 1.0, None).unwrap();
        state.undo().unwrap();
        state.editor.as_mut().unwrap().project.timelines[0]
            .tracks
            .clear();
        assert!(state.redo().is_err());
        assert!(state.editor().unwrap().can_redo());
    }

    #[test]
    fn split_ripple_and_text_update_execute_failures() {
        // Overlapping crafted clips: splitting A would put
        // its right half over B.
        let mut project = Project::new("overlap");
        project.timelines[0].tracks[0].clips = vec![
            clip(10, ClipKind::Video, 0.0, 4.0),
            clip(11, ClipKind::Video, 2.0, 4.0),
        ];
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.clip_split(10, 1.0).unwrap_err();
        assert!(err.contains("overlap"), "{err}");
        // The failed split left both clips in place.
        assert_eq!(
            state.timeline_snapshot_json().unwrap()["tracks"][0]["clips"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Ripple-deleting A shifts C left over stationary B.
        let mut project = Project::new("ripple");
        project.timelines[0].tracks[0].clips = vec![
            clip(10, ClipKind::Video, 0.0, 2.0),
            clip(11, ClipKind::Video, 1.0, 2.0),
            clip(12, ClipKind::Video, 4.0, 2.0),
        ];
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.clip_delete(10, true).unwrap_err();
        assert!(err.contains("overlap"), "{err}");

        // A style patch merge accepts but validation rejects.
        let mut state = McpState::new();
        state.project_new("Style", true).unwrap();
        let title = state.title_add("T", 0.0, 1.0, None).unwrap();
        let title_id = title["clip_id"].as_u64().unwrap();
        let err = state
            .text_update(title_id, None, Some(&json!({ "font_size_px": 1.0 })))
            .unwrap_err();
        assert!(err.contains("font size"), "{err}");
    }

    #[test]
    fn subtitles_import_duplicate_id_rolls_back() {
        let mut state = McpState::new();
        state.project_new("Subs", true).unwrap();
        let existing = state.subtitle_add("old", 10.0, 1.0).unwrap();
        let existing_id = existing["clip_id"].as_u64().unwrap();
        // Force the next allocated id to collide with the
        // existing subtitle clip (stale next_id in a file).
        state.editor.as_mut().unwrap().project.next_id = existing_id;
        let cue = SubtitleCue {
            start_secs: 0.0,
            end_secs: 1.0,
            text: "new".into(),
        };
        let err = state.subtitles_import_cues(&[cue]).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        // Only the pre-existing cue remains.
        let cues = state.subtitle_cues().unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "old");
    }

    #[test]
    fn voiceover_landing_name_and_probe_errors() {
        if !ffprobe_available() {
            return;
        }
        let dir = temp_dir("voiceover");
        let wav = dir.join("voice.wav");
        write_wav(&wav, 96_000);
        let mut state = McpState::new();
        state.project_new("VO", true).unwrap();
        // Explicit name wins over the file stem.
        let clip_id = state.add_voiceover_clip(&wav, 0.0, "My Voice").unwrap();
        assert_eq!(state.clip_json_by_id(clip_id).unwrap()["name"], "My Voice");
        // Empty name falls back to the file stem, on the
        // same Voiceover track.
        let clip_id = state.add_voiceover_clip(&wav, 2.0, "  ").unwrap();
        assert_eq!(state.clip_json_by_id(clip_id).unwrap()["name"], "voice");

        // Zero-length WAV: audio stream but no duration.
        let zero = dir.join("zero.wav");
        write_wav(&zero, 0);
        let err = state.add_voiceover_clip(&zero, 5.0, "").unwrap_err();
        assert!(err.contains("could not determine duration"), "{err}");
        // A still image has no audio stream at all.
        let png = dir.join("still.png");
        std::fs::write(
            &png,
            [
                0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
                0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
                0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
                0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
                0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();
        let err = state.add_voiceover_clip(&png, 5.0, "").unwrap_err();
        assert!(err.contains("no audio stream"), "{err}");
        // Missing file is a probe error, not a panic.
        assert!(state
            .add_voiceover_clip(&dir.join("nope.wav"), 5.0, "")
            .is_err());

        // Voiceover landing on a broken timeline fails
        // after probing, before touching the project.
        let mut project = Project::new("broken");
        project.active_timeline_id = Some(999);
        let mut broken = state_with(project);
        let err = broken.add_voiceover_clip(&wav, 0.0, "").unwrap_err();
        assert!(err.contains("timeline 999 not found"), "{err}");
        let mut project = Project::new("broken");
        project.active_timeline_id = None;
        let mut broken = state_with(project);
        assert!(broken.add_voiceover_clip(&wav, 0.0, "").is_err());

        // Stale next_id: the voiceover clip id collides
        // with an existing Voiceover-track clip, so the
        // landing command fails explicitly.
        let mut project = Project::new("dup-voiceover");
        let mut voiceover = Track::new(90, VOICEOVER_TRACK_NAME);
        voiceover.clips.push(clip(101, ClipKind::Audio, 10.0, 1.0));
        project.timelines[0].tracks.push(voiceover);
        project.next_id = 100;
        let mut state = state_with(project);
        let err = state.add_voiceover_clip(&wav, 0.0, "").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
    }

    #[test]
    fn replace_clip_media_guards() {
        if !ffprobe_available() {
            return;
        }
        let dir = temp_dir("replace");
        let wav = dir.join("new.wav");
        write_wav(&wav, 96_000);
        let mut state = McpState::new();
        state.project_new("Replace", true).unwrap();
        let title = state.title_add("T", 0.0, 1.0, None).unwrap();
        let title_id = title["clip_id"].as_u64().unwrap();
        // Title/subtitle clips have no media source to swap.
        let err = state.replace_clip_media(title_id, &wav, true).unwrap_err();
        assert!(err.contains("no media source to replace"), "{err}");
        // Unknown clip id.
        assert!(state.replace_clip_media(999_999, &wav, true).is_err());

        // Video clip + missing replacement file: probe error.
        let mut project = Project::new("video");
        project.timelines[0].tracks[0]
            .clips
            .push(clip(10, ClipKind::Video, 0.0, 2.0));
        project.next_id = 100;
        let mut state = state_with(project);
        assert!(state
            .replace_clip_media(10, &dir.join("nope.mp4"), true)
            .is_err());
        // The same clip has no media_id: source lookup says so.
        let err = state.clip_media_source(10).unwrap_err();
        assert!(err.contains("no media source"), "{err}");
    }

    #[test]
    fn captions_on_broken_timeline_error() {
        // Engine + model ready, but no active timeline:
        // auto-captions must fail on the timeline, not run
        // the recognizer. Env vars are process-global; this
        // is the only unit test that touches them.
        let dir = temp_dir("captions-broken");
        let models = dir.join("models");
        std::fs::create_dir_all(&models).unwrap();
        let whisper = dir.join("whisper-cli");
        std::fs::write(&whisper, b"fake").unwrap();
        let model = strandcut_ai::speech_model("base").unwrap();
        let file = std::fs::File::create(models.join(model.file_name)).unwrap();
        file.set_len(model.size_bytes).unwrap();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> =
            ["STRANDCUT_MODELS_DIR", "STRANDCUT_WHISPER_CLI"]
                .iter()
                .map(|name| (*name, std::env::var_os(name)))
                .collect();
        std::env::set_var("STRANDCUT_MODELS_DIR", &models);
        std::env::set_var("STRANDCUT_WHISPER_CLI", &whisper);

        let mut project = Project::new("broken");
        project.active_timeline_id = None;
        let mut state = state_with(project);
        let mut progress = crate::NullProgress;
        let err = state
            .ai_auto_captions(
                "base",
                strandcut_ai::CaptionLanguage::Auto,
                None,
                &mut progress,
            )
            .unwrap_err();
        assert!(err.contains("no active timeline"), "{err}");

        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
    #[test]
    fn marker_tools_add_list_update_delete_undo() {
        let mut state = state_with(Project::new("markers"));
        let added = state
            .marker_add(2.5, 1.0, "intro".into(), "#33CCFF".into())
            .unwrap();
        let marker_id = added["marker"]["marker_id"].as_u64().unwrap();
        assert_eq!(added["marker"]["end_secs"], 3.5);
        state
            .marker_add(0.5, 0.0, String::new(), "#FFCC00".into())
            .unwrap();
        let list = state.marker_list_json().unwrap();
        let markers = list["markers"].as_array().unwrap();
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0]["time_secs"], 0.5); // time-sorted
                                                  // Snapshot + info carry markers too.
        let snapshot = state.timeline_snapshot_json().unwrap();
        assert_eq!(snapshot["markers"].as_array().unwrap().len(), 2);
        assert_eq!(state.info_json().unwrap()["timeline"]["marker_count"], 2);
        // Partial update keeps other fields; invalid color fails
        // without an undo step.
        let updated = state
            .marker_update(marker_id, None, None, Some("opening".into()), None)
            .unwrap();
        assert_eq!(updated["marker"]["name"], "opening");
        assert_eq!(updated["marker"]["time_secs"], 2.5);
        assert!(state
            .marker_update(marker_id, None, None, None, Some("red".into()))
            .is_err());
        assert!(state
            .marker_update(999_999, None, None, None, None)
            .is_err());
        assert!(state
            .marker_add(-1.0, 0.0, String::new(), "#FFCC00".into())
            .is_err());
        // Delete + undo restores.
        state.marker_delete(marker_id).unwrap();
        assert_eq!(
            state.marker_list_json().unwrap()["markers"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(state.marker_delete(marker_id).is_err());
        state.undo().unwrap();
        assert_eq!(
            state.marker_list_json().unwrap()["markers"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

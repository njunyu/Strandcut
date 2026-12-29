//! Coverage integration tests for the MCP session state
//! and tool dispatch (state.rs / tools.rs / lib.rs),
//! driven through the real JSON-RPC entry point with
//! synthetic ffmpeg media. AI tools live in
//! coverage_ai.rs (they need environment isolation).

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

mod common;

use common::*;
use serde_json::{json, Value};
use strandcut_mcp::{McpState, Server, LEGACY_PROTOCOL_VERSIONS, MODERN_PROTOCOL_VERSION};

#[test]
fn no_project_open_errors_are_actionable() {
    let mut client = Client::new();
    for (tool, args) in [
        ("project_info", json!({})),
        ("media_list", json!({})),
        ("timeline_snapshot", json!({})),
        ("history_undo", json!({})),
        ("history_redo", json!({})),
        ("track_add", json!({ "name": "V2" })),
        (
            "timeline_set_canvas",
            json!({ "width": 1280, "height": 720, "fps": 30.0 }),
        ),
        ("title_add", json!({ "text": "Hi", "start_secs": 0.0 })),
        ("subtitle_add", json!({ "text": "Hi", "start_secs": 0.0 })),
        ("media_add_clip", json!({ "media_id": 1 })),
        ("clip_delete", json!({ "clip_id": 1 })),
        ("subtitles_import", json!({ "path": "/nonexistent.srt" })),
        ("export_video", json!({ "path": "/tmp/never.mp4" })),
    ] {
        client.expect_tool_err(tool, args, "no project is open");
    }
    // Save with no project and no path complains about the
    // missing path first; with a path, about the project.
    client.expect_tool_err("project_save", json!({}), "no path yet");
    let dir = temp_dir("noproject");
    client.expect_tool_err(
        "project_save",
        json!({ "path": path_str(&dir.join("x.strandcut.json")) }),
        "no project is open",
    );
    // Subtitle export also needs a project (cue collection).
    client.expect_tool_err(
        "subtitles_export",
        json!({ "path": path_str(&dir.join("x.srt")) }),
        "no project is open",
    );
    // Direct state API agrees.
    let state = McpState::new();
    assert!(!state.has_project());
    assert!(!state.is_dirty());
    assert!(state.project_path().is_none());
    assert!(state.project().is_err());
    assert!(state.timeline_id().is_err());
    assert_eq!(state.media_base(), std::path::PathBuf::from("."));
    assert!(!state.generated_media_dir().as_os_str().is_empty());
}

#[test]
fn project_lifecycle_dirty_discard_save_open() {
    let dir = temp_dir("lifecycle");
    let mut client = Client::new();

    // Default name and shape.
    let info = client.call("project_new", json!({}));
    assert_eq!(info["name"], "Untitled");
    assert_eq!(info["dirty"], false);
    assert_eq!(info["path"], Value::Null);
    assert_eq!(info["can_undo"], false);
    assert_eq!(info["can_redo"], false);
    assert_eq!(info["media_count"], 0);
    assert_eq!(info["timeline"]["canvas"]["width"], 1920);
    assert_eq!(info["timeline"]["canvas"]["height"], 1080);
    assert_eq!(info["timeline"]["canvas"]["fps"], 30.0);
    assert_eq!(info["timeline"]["track_count"], 1);
    assert_eq!(info["timeline"]["clip_count"], 0);
    assert_eq!(info["timeline"]["duration_secs"], 0.0);
    assert!(info["format_version"].as_u64().unwrap() >= 1);
    assert_eq!(info["export_settings"]["codec"], "h264");
    assert_eq!(info["export_settings"]["encoder"], "software");
    assert_eq!(info["export_settings"]["resolution"], "canvas");
    assert_eq!(info["export_settings"]["subtitles"], "burn");

    // An edit marks dirty; replacing the project is refused
    // without discard_changes, allowed with it.
    client.call(
        "title_add",
        json!({ "text": "Hello", "start_secs": 0.0, "duration_secs": 2.0 }),
    );
    assert_eq!(client.info()["dirty"], true);
    client.expect_tool_err("project_new", json!({ "name": "Other" }), "unsaved changes");
    client.expect_tool_err(
        "project_open",
        json!({ "path": path_str(&dir.join("nope.strandcut.json")) }),
        "unsaved changes",
    );
    let info = client.call(
        "project_new",
        json!({ "name": "Second", "discard_changes": true }),
    );
    assert_eq!(info["name"], "Second");
    assert_eq!(info["dirty"], false);
    assert_eq!(info["timeline"]["clip_count"], 0);

    // Save: no path yet -> error; explicit nested path
    // creates parent directories and clears dirty.
    client.expect_tool_err("project_save", json!({}), "pass a path");
    client.call(
        "subtitle_add",
        json!({ "text": "cue", "start_secs": 1.0, "duration_secs": 1.5 }),
    );
    let project_path = dir.join("nested").join("demo.strandcut.json");
    let saved = client.call("project_save", json!({ "path": path_str(&project_path) }));
    assert_eq!(saved["dirty"], false);
    assert_eq!(saved["path"], path_str(&project_path));
    assert!(project_path.is_file());
    let info = client.info();
    assert_eq!(info["dirty"], false);
    assert_eq!(info["path"], path_str(&project_path));

    // Saving in place (no path) works once a path exists,
    // and re-saving to the same file needs no overwrite.
    client.call(
        "title_add",
        json!({ "text": "T", "start_secs": 5.0, "duration_secs": 1.0 }),
    );
    assert_eq!(client.info()["dirty"], true);
    let saved = client.call("project_save", json!({}));
    assert_eq!(saved["path"], path_str(&project_path));
    let saved = client.call("project_save", json!({ "path": path_str(&project_path) }));
    assert_eq!(saved["dirty"], false);

    // Writing over a *different* existing file is refused
    // without overwrite, allowed with it.
    let other = dir.join("other.strandcut.json");
    std::fs::write(&other, b"not a project").unwrap();
    client.expect_tool_err(
        "project_save",
        json!({ "path": path_str(&other) }),
        "already exists; pass overwrite: true",
    );
    let saved = client.call(
        "project_save",
        json!({ "path": path_str(&other), "overwrite": true }),
    );
    assert_eq!(saved["path"], path_str(&other));

    // Open: missing file and corrupt file are explicit
    // errors; the saved file round-trips name and clips.
    client.expect_tool_err(
        "project_open",
        json!({ "path": path_str(&dir.join("missing.strandcut.json")) }),
        "cannot open project",
    );
    let corrupt = dir.join("corrupt.strandcut.json");
    std::fs::write(&corrupt, b"{not json").unwrap();
    client.expect_tool_err(
        "project_open",
        json!({ "path": path_str(&corrupt) }),
        "cannot open project",
    );
    let info = client.call("project_open", json!({ "path": path_str(&project_path) }));
    assert_eq!(info["name"], "Second");
    assert_eq!(info["dirty"], false);
    assert_eq!(info["timeline"]["clip_count"], 2);
    let snapshot = client.snapshot();
    let clips = all_clips(&snapshot);
    let kinds: Vec<&str> = clips
        .iter()
        .map(|clip| clip["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"title"), "{kinds:?}");
    assert!(kinds.contains(&"subtitle"), "{kinds:?}");

    // Direct state API: open_initial + accessors.
    let state = McpState::open_initial(&project_path).unwrap();
    assert!(state.has_project());
    assert!(!state.is_dirty());
    assert_eq!(state.project_path(), Some(project_path.as_path()));
    assert_eq!(state.project().unwrap().name, "Second");
    assert!(state.timeline_id().is_ok());
    assert_eq!(
        state.media_base(),
        project_path.parent().unwrap().to_path_buf()
    );
    // Generated media for a saved project lands beside it.
    let generated = state.generated_media_dir();
    assert_eq!(
        generated.file_name().unwrap().to_string_lossy(),
        "demo.strandcut-media"
    );
    assert!(McpState::open_initial(&dir.join("missing.strandcut.json")).is_err());
}

#[test]
fn media_import_add_clip_and_errors() {
    let Some(media) = media() else { return };
    let mut client = Client::new();
    client.new_project("Media");

    // Import video with append: probe + clip placement.
    let imported = client.call("media_import", json!({ "path": path_str(&media.video) }));
    assert_eq!(imported["probe"]["kind"], "video");
    assert_eq!(imported["probe"]["width"], 320);
    assert_eq!(imported["probe"]["height"], 240);
    assert_eq!(imported["probe"]["has_video"], true);
    assert_eq!(imported["probe"]["has_audio"], true);
    assert_approx(
        imported["probe"]["duration_secs"].as_f64().unwrap(),
        4.0,
        "probe duration",
    );
    let video_media_id = imported["media"]["media_id"].as_u64().unwrap();
    assert_eq!(imported["media"]["kind"], "video");
    assert_eq!(imported["media"]["name"], "clip");
    let clip = &imported["clip"];
    assert_eq!(clip["kind"], "video");
    assert_eq!(clip["media_id"], video_media_id);
    assert_eq!(clip["start_secs"], 0.0);
    assert_approx(
        clip["duration_secs"].as_f64().unwrap(),
        4.0,
        "clip duration",
    );
    assert_eq!(clip["opacity"], 1.0);
    assert_eq!(clip["speed"], 1.0);
    assert_eq!(client.info()["dirty"], true);
    assert_eq!(client.info()["media_count"], 1);

    // Library-only import, then explicit placement.
    let imported = client.call(
        "media_import",
        json!({ "path": path_str(&media.audio), "append_clip": false }),
    );
    assert_eq!(imported["probe"]["kind"], "audio");
    assert_eq!(imported["probe"]["has_video"], false);
    assert!(imported.get("clip").is_none());
    let audio_media_id = imported["media"]["media_id"].as_u64().unwrap();

    let list = client.call("media_list", json!({}));
    let items = list["media"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["media_id"], video_media_id);
    assert_eq!(items[1]["kind"], "audio");

    // Default placement appends at the end of the track.
    let placed = client.call("media_add_clip", json!({ "media_id": audio_media_id }));
    assert_eq!(placed["kind"], "audio");
    assert_approx(placed["start_secs"].as_f64().unwrap(), 4.0, "append start");
    assert_approx(
        placed["duration_secs"].as_f64().unwrap(),
        3.0,
        "audio duration",
    );

    // Explicit track/start/duration/source_in on a new track.
    let track = client.call("track_add", json!({ "name": "B-roll" }));
    let track_id = track["track_id"].as_u64().unwrap();
    assert_eq!(track["name"], "B-roll");
    let placed = client.call(
        "media_add_clip",
        json!({
            "media_id": video_media_id,
            "track_id": track_id,
            "start_secs": 10.0,
            "duration_secs": 1.5,
            "source_in_secs": 0.5,
        }),
    );
    assert_eq!(placed["track_id"], track_id);
    assert_eq!(placed["start_secs"], 10.0);
    assert_eq!(placed["duration_secs"], 1.5);
    assert_eq!(placed["source_in_secs"], 0.5);
    assert_eq!(placed["end_secs"], 11.5);

    // Image import: still classification, 5s default clip.
    let imported = client.call("media_import", json!({ "path": path_str(&media.image) }));
    assert_eq!(imported["probe"]["kind"], "image");
    assert_eq!(imported["clip"]["kind"], "image");
    assert_eq!(imported["clip"]["duration_secs"], 5.0);
    // Appended after the audio clip on the first media track.
    assert_approx(
        imported["clip"]["start_secs"].as_f64().unwrap(),
        7.0,
        "image append start",
    );

    // Errors: missing file, unprobeable file, unknown ids,
    // overlap, media onto the Titles track, bad times.
    client.expect_tool_err(
        "media_import",
        json!({ "path": path_str(&media.dir.join("nope.mp4")) }),
        "does not exist",
    );
    let junk = media.dir.join("junk.mp4");
    std::fs::write(&junk, b"this is not media at all").unwrap();
    client.expect_tool_err(
        "media_import",
        json!({ "path": path_str(&junk) }),
        "cannot probe",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": 999_999 }),
        "media_list",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "track_id": 999_999 }),
        "timeline_snapshot",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "start_secs": 1.0, "duration_secs": 1.0 }),
        "overlap",
    );
    client.call(
        "title_add",
        json!({ "text": "T", "start_secs": 20.0, "duration_secs": 1.0 }),
    );
    let snapshot = client.snapshot();
    let titles_id = track_by_name(&snapshot, "Titles")["id"].as_u64().unwrap();
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "track_id": titles_id, "start_secs": 30.0 }),
        "cannot go on the Titles track",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "start_secs": -1.0, "duration_secs": 1.0 }),
        "start",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "start_secs": 30.0, "duration_secs": 0.0 }),
        "duration",
    );
    client.expect_tool_err(
        "media_add_clip",
        json!({ "media_id": video_media_id, "start_secs": 30.0, "source_in_secs": -0.5 }),
        "source_in",
    );
}

#[test]
fn clip_move_trim_split_delete_ripple() {
    let Some(media) = media() else { return };
    let mut client = Client::new();
    client.new_project("Edits");
    let first =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    let first_id = first["clip_id"].as_u64().unwrap();
    let second =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    let second_id = second["clip_id"].as_u64().unwrap();
    assert_approx(second["start_secs"].as_f64().unwrap(), 4.0, "second start");

    // Move within the track into free space; overlap and
    // unknown ids are refused, leaving state unchanged.
    let moved = client.call(
        "clip_move",
        json!({ "clip_id": second_id, "start_secs": 10.0 }),
    );
    assert_eq!(moved["start_secs"], 10.0);
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": second_id, "start_secs": 2.0 }),
        "overlap",
    );
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": 999_999, "start_secs": 0.0 }),
        "timeline_snapshot",
    );
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": first_id, "start_secs": 0.0, "track_id": 999_999 }),
        "timeline_snapshot",
    );
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": first_id, "start_secs": -2.0 }),
        "start",
    );

    // Move across tracks, and track-kind mismatches.
    let track = client.call("track_add", json!({ "name": "V2", "index": 0 }));
    assert_eq!(track["index"], 0);
    let v2_id = track["track_id"].as_u64().unwrap();
    let moved = client.call(
        "clip_move",
        json!({ "clip_id": second_id, "start_secs": 0.0, "track_id": v2_id }),
    );
    assert_eq!(moved["track_id"], v2_id);
    let title = client.call(
        "title_add",
        json!({ "text": "Title", "start_secs": 0.0, "duration_secs": 2.0 }),
    );
    let title_id = title["clip_id"].as_u64().unwrap();
    let titles_track_id = title["track_id"].as_u64().unwrap();
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": title_id, "start_secs": 5.0, "track_id": v2_id }),
        "title clips cannot go on the V2 track",
    );
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": first_id, "start_secs": 5.0, "track_id": titles_track_id }),
        "media clips cannot go on the Titles track",
    );
    let subtitle = client.call(
        "subtitle_add",
        json!({ "text": "cue", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    let subtitle_id = subtitle["clip_id"].as_u64().unwrap();
    client.expect_tool_err(
        "clip_move",
        json!({ "clip_id": subtitle_id, "start_secs": 5.0, "track_id": v2_id }),
        "subtitle clips cannot go on the V2 track",
    );

    // Trim: subsets of start/duration/source_in.
    let trimmed = client.call(
        "clip_trim",
        json!({ "clip_id": first_id, "duration_secs": 2.0 }),
    );
    assert_eq!(trimmed["duration_secs"], 2.0);
    assert_eq!(trimmed["start_secs"], 0.0);
    let trimmed = client.call(
        "clip_trim",
        json!({ "clip_id": first_id, "start_secs": 1.0, "source_in_secs": 1.0 }),
    );
    assert_eq!(trimmed["start_secs"], 1.0);
    assert_eq!(trimmed["source_in_secs"], 1.0);
    assert_eq!(trimmed["end_secs"], 3.0);
    client.expect_tool_err(
        "clip_trim",
        json!({ "clip_id": first_id, "duration_secs": 0.0 }),
        "duration",
    );
    client.expect_tool_err(
        "clip_trim",
        json!({ "clip_id": first_id, "source_in_secs": -1.0 }),
        "source_in",
    );
    client.expect_tool_err(
        "clip_trim",
        json!({ "clip_id": 999_999, "duration_secs": 1.0 }),
        "timeline_snapshot",
    );
    // Trimming into a neighbour overlaps.
    let third = client.call(
        "media_add_clip",
        json!({
            "media_id": first["media_id"],
            "track_id": first["track_id"],
            "start_secs": 3.0,
            "duration_secs": 1.0,
        }),
    );
    let third_id = third["clip_id"].as_u64().unwrap();
    client.expect_tool_err(
        "clip_trim",
        json!({ "clip_id": first_id, "duration_secs": 2.5 }),
        "overlap",
    );

    // Split: halves keep sync (right source_in advances);
    // boundary and outside splits are refused.
    let split = client.call("clip_split", json!({ "clip_id": first_id, "at_secs": 2.0 }));
    assert_eq!(split["left"]["clip_id"], first_id);
    assert_eq!(split["left"]["duration_secs"], 1.0);
    let right_id = split["right"]["clip_id"].as_u64().unwrap();
    assert_ne!(right_id, first_id);
    assert_eq!(split["right"]["start_secs"], 2.0);
    assert_eq!(split["right"]["duration_secs"], 1.0);
    assert_eq!(split["right"]["source_in_secs"], 2.0);
    client.expect_tool_err(
        "clip_split",
        json!({ "clip_id": first_id, "at_secs": 1.0 }),
        "split",
    );
    client.expect_tool_err(
        "clip_split",
        json!({ "clip_id": first_id, "at_secs": 99.0 }),
        "split",
    );
    client.expect_tool_err(
        "clip_split",
        json!({ "clip_id": 999_999, "at_secs": 1.0 }),
        "not found",
    );

    // Plain delete, then ripple delete shifts same-track
    // followers left and reports the count.
    let deleted = client.call("clip_delete", json!({ "clip_id": right_id }));
    assert_eq!(deleted["deleted_clip_id"], right_id);
    assert_eq!(deleted["ripple"], false);
    client.expect_tool_err(
        "clip_delete",
        json!({ "clip_id": right_id }),
        "timeline_snapshot",
    );
    // Track 1 now: first [1,2), third [3,4). Ripple-delete
    // first: third shifts by 1s to [2,3).
    let deleted = client.call(
        "clip_delete",
        json!({ "clip_id": first_id, "ripple": true }),
    );
    assert_eq!(deleted["ripple"], true);
    assert_eq!(deleted["shifted_clips"], 1);
    let snapshot = client.snapshot();
    assert_eq!(clip_by_id(&snapshot, third_id)["start_secs"], 2.0);
    // The V2 clip and title/subtitle are untouched.
    assert_eq!(clip_by_id(&snapshot, second_id)["start_secs"], 0.0);
    client.expect_tool_err(
        "clip_delete",
        json!({ "clip_id": 999_999, "ripple": true }),
        "not found",
    );
}

#[test]
fn clip_opacity_and_speed() {
    let Some(media) = media() else { return };
    let mut client = Client::new();
    client.new_project("OpacitySpeed");
    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    let clip_id = clip["clip_id"].as_u64().unwrap();

    let updated = client.call(
        "clip_set_opacity",
        json!({ "clip_id": clip_id, "opacity": 0.5 }),
    );
    assert_eq!(updated["opacity"], 0.5);
    let updated = client.call(
        "clip_set_opacity",
        json!({ "clip_id": clip_id, "opacity": 0.0 }),
    );
    assert_eq!(updated["opacity"], 0.0);
    for bad in [-0.1, 1.5] {
        client.expect_tool_err(
            "clip_set_opacity",
            json!({ "clip_id": clip_id, "opacity": bad }),
            "opacity",
        );
    }
    client.expect_tool_err(
        "clip_set_opacity",
        json!({ "clip_id": 999_999, "opacity": 0.5 }),
        "timeline_snapshot",
    );

    // 2x halves the timeline duration, source span kept.
    let updated = client.call(
        "clip_set_speed",
        json!({ "clip_id": clip_id, "speed": 2.0 }),
    );
    assert_eq!(updated["speed"], 2.0);
    assert_approx(
        updated["duration_secs"].as_f64().unwrap(),
        2.0,
        "2x duration",
    );
    assert_approx(
        updated["source_span_secs"].as_f64().unwrap(),
        4.0,
        "source span",
    );
    // Back to 1x, then 0.5x doubles it.
    let updated = client.call(
        "clip_set_speed",
        json!({ "clip_id": clip_id, "speed": 1.0 }),
    );
    assert_approx(
        updated["duration_secs"].as_f64().unwrap(),
        4.0,
        "1x duration",
    );
    let updated = client.call(
        "clip_set_speed",
        json!({ "clip_id": clip_id, "speed": 0.5 }),
    );
    assert_approx(
        updated["duration_secs"].as_f64().unwrap(),
        8.0,
        "0.5x duration",
    );
    for bad in [0.1, 4.5] {
        client.expect_tool_err(
            "clip_set_speed",
            json!({ "clip_id": clip_id, "speed": bad }),
            "speed must be",
        );
    }
    client.expect_tool_err(
        "clip_set_speed",
        json!({ "clip_id": 999_999, "speed": 1.0 }),
        "timeline_snapshot",
    );

    // Speed refuses title/subtitle/image clips; a slower
    // clip that would overlap its neighbour is refused.
    let title = client.call(
        "title_add",
        json!({ "text": "T", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    client.expect_tool_err(
        "clip_set_speed",
        json!({ "clip_id": title["clip_id"], "speed": 2.0 }),
        "speed applies to video/audio",
    );
    let subtitle = client.call(
        "subtitle_add",
        json!({ "text": "s", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    client.expect_tool_err(
        "clip_set_speed",
        json!({ "clip_id": subtitle["clip_id"], "speed": 2.0 }),
        "speed applies to video/audio",
    );
    let image = client.call(
        "media_import",
        json!({ "path": path_str(&media.image), "append_clip": false }),
    );
    let image_clip = client.call(
        "media_add_clip",
        json!({ "media_id": image["media"]["media_id"], "start_secs": 20.0, "duration_secs": 2.0 }),
    );
    client.expect_tool_err(
        "clip_set_speed",
        json!({ "clip_id": image_clip["clip_id"], "speed": 2.0 }),
        "speed applies to video/audio",
    );
    // Neighbour right after the (currently 8s) clip: slowing
    // to 0.25x would need 16s and overlap.
    client.call(
        "media_add_clip",
        json!({ "media_id": clip["media_id"], "start_secs": 8.0, "duration_secs": 1.0 }),
    );
    client.expect_tool_err(
        "clip_set_speed",
        json!({ "clip_id": clip_id, "speed": 0.25 }),
        "overlap",
    );
}

#[test]
fn titles_subtitles_and_text_update() {
    let mut client = Client::new();
    client.new_project("Text");

    // Subtitle first: its track is created at the top;
    // adding a title afterwards puts Titles above it.
    let subtitle = client.call(
        "subtitle_add",
        json!({ "text": "first cue\nsecond line", "start_secs": 0.0 }),
    );
    assert_eq!(subtitle["kind"], "subtitle");
    assert_eq!(subtitle["duration_secs"], 2.0, "subtitle default duration");
    assert_eq!(subtitle["name"], "first cue");
    assert_eq!(subtitle["text"], "first cue\nsecond line");
    let title = client.call(
        "title_add",
        json!({ "text": "Big Title", "start_secs": 0.0 }),
    );
    assert_eq!(title["kind"], "title");
    assert_eq!(title["duration_secs"], 3.0, "title default duration");
    let snapshot = client.snapshot();
    let names: Vec<&str> = snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Titles", "Subtitles", "Track 1"]);

    // Styled title: every style field merges.
    let styled = client.call(
        "title_add",
        json!({
            "text": "Styled",
            "start_secs": 5.0,
            "duration_secs": 2.0,
            "style": {
                "font_size_px": 72.0,
                "color": "#FF8800",
                "align": "left",
                "anchor": "top",
                "outline_px": 3.0,
                "box_background": true,
            },
        }),
    );
    let style = &styled["text_style"];
    assert_eq!(style["font_size_px"], 72.0);
    assert_eq!(style["color"], "#FF8800");
    assert_eq!(style["align"], "left");
    assert_eq!(style["anchor"], "top");
    assert_eq!(style["outline_px"], 3.0);
    assert_eq!(style["box_background"], true);

    // Overlap on the Titles track is refused.
    client.expect_tool_err(
        "title_add",
        json!({ "text": "clash", "start_secs": 1.0, "duration_secs": 1.0 }),
        "overlap",
    );
    client.expect_tool_err(
        "subtitle_add",
        json!({ "text": "clash", "start_secs": 1.0, "duration_secs": 1.0 }),
        "overlap",
    );
    // Bad style values are tool errors with guidance.
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "bogus": 1 } }),
        "unknown style field 'bogus'",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "align": "justify" } }),
        "style.align must be",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "anchor": "middle" } }),
        "style.anchor must be",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "font_size_px": "big" } }),
        "style.font_size_px must be a number",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "color": 42 } }),
        "style.color must be",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "outline_px": "thick" } }),
        "style.outline_px must be a number",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "box_background": "yes" } }),
        "style.box_background must be a boolean",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": "fancy" }),
        "style must be an object",
    );
    // Out-of-range style values fail core validation.
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "font_size_px": 1000.0 } }),
        "font size",
    );
    client.expect_tool_err(
        "title_add",
        json!({ "text": "x", "start_secs": 10.0, "style": { "color": "red" } }),
        "#RRGGBB",
    );

    // text_update: text only, style only, both; undoable.
    let title_id = title["clip_id"].as_u64().unwrap();
    let updated = client.call(
        "text_update",
        json!({ "clip_id": title_id, "text": "Renamed" }),
    );
    assert_eq!(updated["text"], "Renamed");
    let updated = client.call(
        "text_update",
        json!({ "clip_id": title_id, "style": { "align": "right", "anchor": "bottom", "color": "#00FF00" } }),
    );
    assert_eq!(updated["text"], "Renamed");
    assert_eq!(updated["text_style"]["align"], "right");
    assert_eq!(updated["text_style"]["anchor"], "bottom");
    assert_eq!(updated["text_style"]["color"], "#00FF00");
    let subtitle_id = subtitle["clip_id"].as_u64().unwrap();
    let updated = client.call(
        "text_update",
        json!({ "clip_id": subtitle_id, "text": "edited cue", "style": { "font_size_px": 40.0 } }),
    );
    assert_eq!(updated["text"], "edited cue");
    assert_eq!(updated["text_style"]["font_size_px"], 40.0);
    client.expect_tool_err(
        "text_update",
        json!({ "clip_id": title_id, "style": { "nope": true } }),
        "unknown style field",
    );
    client.expect_tool_err(
        "text_update",
        json!({ "clip_id": 999_999, "text": "x" }),
        "timeline_snapshot",
    );

    // Empty text falls back to a generic clip name; long
    // first lines are truncated for the name.
    let empty = client.call(
        "title_add",
        json!({ "text": "   ", "start_secs": 10.0, "duration_secs": 1.0 }),
    );
    assert_eq!(empty["name"], "Title");
    let long = client.call(
        "subtitle_add",
        json!({ "text": "a".repeat(80), "start_secs": 10.0, "duration_secs": 1.0 }),
    );
    assert_eq!(long["name"].as_str().unwrap().chars().count(), 40);
}

#[test]
fn text_update_rejects_media_clips() {
    let Some(media) = media() else { return };
    let mut client = Client::new();
    client.new_project("TextMedia");
    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    client.expect_tool_err(
        "text_update",
        json!({ "clip_id": clip["clip_id"], "text": "nope" }),
        "not a title/subtitle",
    );
}

#[test]
fn subtitles_import_export_roundtrip() {
    let dir = temp_dir("subs");
    let mut client = Client::new();
    client.new_project("Subs");
    // Existing cue at [1,2): the import must skip overlaps.
    client.call(
        "subtitle_add",
        json!({ "text": "existing", "start_secs": 1.0, "duration_secs": 1.0 }),
    );
    let srt = dir.join("in.srt");
    std::fs::write(
        &srt,
        "1\n00:00:00,000 --> 00:00:01,000\nhello <i>world</i>\n\n\
         2\n00:00:01,500 --> 00:00:02,500\noverlaps existing\n\n\
         3\nnot a timing line\nbroken block\n\n\
         4\n00:00:03,000 --> 00:00:04,500\nthird cue\n",
    )
    .unwrap();
    let result = client.call("subtitles_import", json!({ "path": path_str(&srt) }));
    assert_eq!(result["parsed_cues"], 3);
    assert_eq!(result["added"], 2);
    assert_eq!(result["skipped_overlapping"], 1);
    assert_eq!(result["skipped_unparseable"], 1);
    // Re-importing skips everything as overlapping now.
    let result = client.call("subtitles_import", json!({ "path": path_str(&srt) }));
    assert_eq!(result["added"], 0);
    assert_eq!(result["skipped_overlapping"], 3);
    // The batch import is one undo step (the empty second
    // import added no step): one undo removes both cues.
    let undone = client.call("history_undo", json!({}));
    assert_eq!(undone["undone"], true);
    assert_eq!(all_clips(&client.snapshot()).len(), 1);
    client.call("history_redo", json!({}));
    assert_eq!(all_clips(&client.snapshot()).len(), 3);
    client.expect_tool_err(
        "subtitles_import",
        json!({ "path": path_str(&dir.join("missing.srt")) }),
        "cannot read subtitle file",
    );

    // WebVTT import into a fresh project.
    client.new_project("SubsVtt");
    let vtt = dir.join("in.vtt");
    std::fs::write(
        &vtt,
        "WEBVTT\n\n00:00.500 --> 00:01.500\nvtt cue one\n\n00:02.000 --> 00:03.000\nvtt cue two\n",
    )
    .unwrap();
    let result = client.call("subtitles_import", json!({ "path": path_str(&vtt) }));
    assert_eq!(result["added"], 2);
    assert_eq!(result["skipped_overlapping"], 0);

    // Export SRT (format from extension) and check content.
    let out_srt = dir.join("out.srt");
    let result = client.call("subtitles_export", json!({ "path": path_str(&out_srt) }));
    assert_eq!(result["format"], "srt");
    assert_eq!(result["cue_count"], 2);
    let text = std::fs::read_to_string(&out_srt).unwrap();
    assert!(text.contains("vtt cue one"), "{text}");
    assert!(text.contains("00:00:00,500 --> 00:00:01,500"), "{text}");
    // Existing file needs overwrite.
    client.expect_tool_err(
        "subtitles_export",
        json!({ "path": path_str(&out_srt) }),
        "already exists; pass overwrite: true",
    );
    let result = client.call(
        "subtitles_export",
        json!({ "path": path_str(&out_srt), "overwrite": true }),
    );
    assert_eq!(result["cue_count"], 2);
    // Explicit format wins over a foreign extension, and
    // parent directories are created.
    let out_txt = dir.join("deep").join("subs.txt");
    let result = client.call(
        "subtitles_export",
        json!({ "path": path_str(&out_txt), "format": "vtt" }),
    );
    assert_eq!(result["format"], "vtt");
    let text = std::fs::read_to_string(&out_txt).unwrap();
    assert!(text.starts_with("WEBVTT"), "{text}");
    // Unknown extension without format is a param error.
    client.expect_invalid(
        "subtitles_export",
        json!({ "path": path_str(&dir.join("x.txt")) }),
        "cannot guess subtitle format",
    );
    client.expect_invalid(
        "subtitles_export",
        json!({ "path": path_str(&dir.join("x.srt")), "format": "ass" }),
        "'format' must be one of",
    );

    // Empty subtitle track exports zero cues.
    client.new_project("SubsEmpty");
    let empty = dir.join("empty.srt");
    let result = client.call("subtitles_export", json!({ "path": path_str(&empty) }));
    assert_eq!(result["cue_count"], 0);
}

#[test]
fn canvas_tracks_snapshot_and_history() {
    let mut client = Client::new();
    client.new_project("Canvas");

    // Canvas set + snapshot/info reflect it; same value is
    // a no-op that adds no undo step.
    let result = client.call(
        "timeline_set_canvas",
        json!({ "width": 1280, "height": 720, "fps": 24.0 }),
    );
    assert_eq!(result["canvas"]["width"], 1280);
    assert_eq!(result["canvas"]["fps"], 24.0);
    let snapshot = client.snapshot();
    assert_eq!(snapshot["canvas"]["width"], 1280);
    assert_eq!(snapshot["name"], "Timeline 1");
    assert_eq!(snapshot["dirty"], true);
    let result = client.call(
        "timeline_set_canvas",
        json!({ "width": 1280, "height": 720, "fps": 24.0 }),
    );
    assert_eq!(result["canvas"]["height"], 720);
    let undone = client.call("history_undo", json!({}));
    assert_eq!(undone["undone"], true);
    assert_eq!(client.snapshot()["canvas"]["width"], 1920);
    let undone = client.call("history_undo", json!({}));
    assert_eq!(undone["undone"], false);
    assert_eq!(undone["can_undo"], false);
    assert_eq!(undone["can_redo"], true);
    let redone = client.call("history_redo", json!({}));
    assert_eq!(redone["redone"], true);
    assert_eq!(client.snapshot()["canvas"]["width"], 1280);
    let redone = client.call("history_redo", json!({}));
    assert_eq!(redone["redone"], false);

    // Invalid canvases are refused by core validation.
    for (width, height, fps) in [
        (1279, 720, 24.0),
        (8, 720, 24.0),
        (1280, 720, 0.5),
        (1280, 720, 500.0),
    ] {
        let (_, message) = client.call_err(
            "timeline_set_canvas",
            json!({ "width": width, "height": height, "fps": fps }),
        );
        assert!(!message.is_empty(), "canvas {width}x{height}@{fps}");
    }
    assert_eq!(client.snapshot()["canvas"]["width"], 1280);

    // Track insertion positions and snapshot ordering.
    let bottom = client.call("track_add", json!({ "name": "Bottom" }));
    assert_eq!(bottom["index"], 1);
    let top = client.call("track_add", json!({ "name": "Top", "index": 0 }));
    assert_eq!(top["index"], 0);
    let clamped = client.call("track_add", json!({ "name": "Clamped", "index": 99 }));
    assert_eq!(clamped["index"], 3);
    let snapshot = client.snapshot();
    let names: Vec<&str> = snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Top", "Track 1", "Bottom", "Clamped"]);
    for (index, track) in snapshot["tracks"].as_array().unwrap().iter().enumerate() {
        assert_eq!(track["index"], index);
        assert_eq!(track["visible"], true);
        assert_eq!(track["muted"], false);
        assert!(track["clips"].as_array().unwrap().is_empty());
    }
    let info = client.info();
    assert_eq!(info["timeline"]["track_count"], 4);
    assert_eq!(info["active_timeline_id"], snapshot["timeline_id"]);

    // Undo/redo across a chain of edits; a fresh edit
    // clears the redo stack.
    client.new_project("History");
    let title = client.call(
        "title_add",
        json!({ "text": "one", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    client.call(
        "clip_set_opacity",
        json!({ "clip_id": title["clip_id"], "opacity": 0.25 }),
    );
    assert_eq!(client.info()["can_undo"], true);
    client.call("history_undo", json!({}));
    let snapshot = client.snapshot();
    assert_eq!(all_clips(&snapshot)[0]["opacity"], 1.0);
    client.call("history_undo", json!({}));
    assert!(all_clips(&client.snapshot()).is_empty());
    assert_eq!(client.info()["can_redo"], true);
    client.call("history_redo", json!({}));
    assert_eq!(all_clips(&client.snapshot()).len(), 1);
    // New edit clears redo (the opacity step is gone).
    client.call(
        "subtitle_add",
        json!({ "text": "cue", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    assert_eq!(client.info()["can_redo"], false);
    let redone = client.call("history_redo", json!({}));
    assert_eq!(redone["redone"], false);
}

#[test]
fn export_video_success_and_guards() {
    let Some(media) = media() else { return };
    let dir = temp_dir("export");
    let mut client = Client::new();
    client.new_project("Export");
    client.call(
        "timeline_set_canvas",
        json!({ "width": 320, "height": 240, "fps": 10.0 }),
    );

    // Empty timeline cannot export.
    client.expect_tool_err(
        "export_video",
        json!({ "path": path_str(&dir.join("empty.mp4")) }),
        "export failed",
    );

    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    client.call(
        "clip_trim",
        json!({ "clip_id": clip["clip_id"], "duration_secs": 1.0 }),
    );

    // Plain export with stored defaults.
    let out = dir.join("out.mp4");
    let result = client.call("export_video", json!({ "path": path_str(&out) }));
    assert_eq!(result["path"], path_str(&out));
    assert!(result["size_bytes"].as_u64().unwrap() > 0);
    assert_eq!(result["width"], 320);
    assert_eq!(result["height"], 240);
    assert_eq!(result["fps"], 10.0);
    assert_approx(
        result["timeline_duration_secs"].as_f64().unwrap(),
        1.0,
        "export duration",
    );
    assert_eq!(result["codec"], "h264");
    assert!(out.is_file());

    // Existing output needs overwrite; nested dirs created.
    client.expect_tool_err(
        "export_video",
        json!({ "path": path_str(&out) }),
        "already exists; pass overwrite: true",
    );
    let nested = dir.join("a").join("b").join("out.mp4");
    let result = client.call(
        "export_video",
        json!({ "path": path_str(&nested), "overwrite": false }),
    );
    assert!(result["size_bytes"].as_u64().unwrap() > 0);
    let result = client.call(
        "export_video",
        json!({ "path": path_str(&out), "overwrite": true, "include_audio": false }),
    );
    assert!(result["size_bytes"].as_u64().unwrap() > 0);

    // Parameter overrides + persist_preferences stores them
    // back into the project (dirty) for later exports.
    let result = client.call(
        "export_video",
        json!({
            "path": path_str(&dir.join("persist.mp4")),
            "resolution": "720p",
            "fps": 10.0,
            "crf": 28,
            "encoder": "software",
            "codec": "h264",
            "subtitles": "none",
            "audio_bitrate_kbps": 64,
            "include_audio": true,
            "persist_preferences": true,
        }),
    );
    assert_eq!(result["crf"], 28);
    assert_eq!(result["width"], 320, "720p tier never upscales");
    assert_eq!(result["dirty"], true);
    let settings = client.info()["export_settings"].clone();
    assert_eq!(settings["resolution"], "720p");
    assert_eq!(settings["crf"], 28);
    assert_eq!(settings["subtitles"], "none");
    assert_eq!(settings["audio_bitrate_kbps"], 64);
    assert_eq!(settings["fps"], 10.0);

    // Invalid preference values are explicit errors.
    for (args, needle) in [
        (json!({ "crf": 99 }), "CRF"),
        (json!({ "crf": 3 }), "CRF"),
        (json!({ "audio_bitrate_kbps": 8 }), "audio bitrate"),
        (json!({ "fps": 999.0 }), "fps"),
    ] {
        let mut args = args;
        args["path"] = json!(path_str(&dir.join("bad.mp4")));
        client.expect_tool_err("export_video", args, needle);
    }
    // Enum/type shape errors are protocol errors.
    client.expect_invalid(
        "export_video",
        json!({ "path": path_str(&dir.join("x.mp4")), "codec": "vp9" }),
        "'codec' must be one of",
    );
    client.expect_invalid(
        "export_video",
        json!({ "path": path_str(&dir.join("x.mp4")), "resolution": "480p" }),
        "'resolution' must be one of",
    );
    client.expect_invalid(
        "export_video",
        json!({ "path": path_str(&dir.join("x.mp4")), "encoder": "vaapi" }),
        "'encoder' must be one of",
    );
    client.expect_invalid(
        "export_video",
        json!({ "path": path_str(&dir.join("x.mp4")), "subtitles": "sidecar" }),
        "'subtitles' must be one of",
    );
    client.expect_invalid(
        "export_video",
        json!({ "path": path_str(&dir.join("x.mp4")), "include_audio": "yes" }),
        "'include_audio' must be a boolean",
    );

    // Exporting over the open project file is called out.
    let project_path = dir.join("proj.strandcut.json");
    client.call(
        "project_save",
        json!({ "path": path_str(&project_path), "overwrite": true }),
    );
    client.expect_tool_err(
        "export_video",
        json!({ "path": path_str(&project_path) }),
        "that is the open project file",
    );
}

#[test]
fn export_video_subtitle_modes_and_codecs() {
    let Some(media) = media() else { return };
    let dir = temp_dir("export-modes");
    let mut client = Client::new();
    client.new_project("ExportModes");
    client.call(
        "timeline_set_canvas",
        json!({ "width": 320, "height": 240, "fps": 10.0 }),
    );
    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    client.call(
        "clip_trim",
        json!({ "clip_id": clip["clip_id"], "duration_secs": 1.0 }),
    );
    client.call(
        "subtitle_add",
        json!({ "text": "burned cue", "start_secs": 0.0, "duration_secs": 1.0 }),
    );
    for mode in ["embed", "none", "burn", "both"] {
        let out = dir.join(format!("{mode}.mp4"));
        let result = client.call(
            "export_video",
            json!({ "path": path_str(&out), "subtitles": mode }),
        );
        assert!(result["size_bytes"].as_u64().unwrap() > 0, "{mode}");
    }
    // Resolution tiers above the canvas keep canvas size.
    for tier in ["canvas", "1080p", "4k"] {
        let out = dir.join(format!("{tier}.mp4"));
        let result = client.call(
            "export_video",
            json!({ "path": path_str(&out), "resolution": tier, "subtitles": "none" }),
        );
        assert_eq!(result["width"], 320, "{tier}");
    }
    // Hardware encoders are refused explicitly by the
    // default (non-libav) build or fail in ffmpeg; either
    // way it must not silently succeed as software. Only
    // assert the shape when it errors, since a libav build
    // with a GPU could legitimately succeed.
    let out = dir.join("nvenc.mp4");
    let response = client.call_raw(
        "export_video",
        json!({ "path": path_str(&out), "encoder": "nvenc", "subtitles": "none" }),
    );
    assert!(
        response.get("error").is_none(),
        "not a protocol error: {response}"
    );
    if response["result"]["isError"] == true {
        let message = response["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap();
        assert!(message.contains("export failed"), "{message}");
    } else {
        assert!(
            response["result"]["structuredContent"]["size_bytes"]
                .as_u64()
                .unwrap()
                > 0
        );
    }
}

const ALL_TOOLS: [&str; 36] = [
    "project_new",
    "project_open",
    "project_save",
    "project_info",
    "media_import",
    "media_list",
    "media_add_clip",
    "timeline_snapshot",
    "track_add",
    "timeline_set_canvas",
    "clip_move",
    "clip_trim",
    "clip_split",
    "clip_delete",
    "clip_set_opacity",
    "clip_set_speed",
    "title_add",
    "subtitle_add",
    "text_update",
    "subtitles_import",
    "subtitles_export",
    "export_video",
    "marker_add",
    "marker_list",
    "marker_update",
    "marker_delete",
    "history_undo",
    "history_redo",
    "ai_models_status",
    "ai_auto_captions",
    "ai_tts_voiceover",
    "ai_denoise_clip",
    "ai_separate_clip",
    "ai_remove_background",
    "ai_upscale_clip",
    "ai_stabilize_clip",
];

#[test]
fn tool_argument_validation() {
    let mut client = Client::new();
    client.new_project("Validation");

    // Unknown tool and unknown argument keys (every tool
    // rejects a typo'd key before doing anything).
    client.expect_invalid("no_such_tool", json!({}), "unknown tool");
    for tool in ALL_TOOLS {
        client.expect_invalid(
            tool,
            json!({ "bogus_arg": 1 }),
            "unknown argument 'bogus_arg'",
        );
    }

    // Missing required arguments.
    for (tool, key) in [
        ("project_open", "path"),
        ("media_import", "path"),
        ("media_add_clip", "media_id"),
        ("track_add", "name"),
        ("timeline_set_canvas", "width"),
        ("clip_move", "clip_id"),
        ("clip_trim", "clip_id"),
        ("clip_split", "clip_id"),
        ("clip_delete", "clip_id"),
        ("clip_set_opacity", "clip_id"),
        ("clip_set_speed", "clip_id"),
        ("title_add", "text"),
        ("subtitle_add", "text"),
        ("text_update", "clip_id"),
        ("subtitles_import", "path"),
        ("subtitles_export", "path"),
        ("export_video", "path"),
        ("ai_tts_voiceover", "text"),
        ("ai_denoise_clip", "clip_id"),
        ("ai_remove_background", "clip_id"),
        ("ai_upscale_clip", "clip_id"),
        ("ai_stabilize_clip", "clip_id"),
    ] {
        client.expect_invalid(
            tool,
            json!({}),
            &format!("missing required argument '{key}'"),
        );
    }
    // Second required argument surfaces once the first is set.
    client.expect_invalid(
        "clip_move",
        json!({ "clip_id": 1 }),
        "missing required argument 'start_secs'",
    );
    client.expect_invalid(
        "title_add",
        json!({ "text": "x" }),
        "missing required argument 'start_secs'",
    );
    client.expect_invalid(
        "ai_tts_voiceover",
        json!({ "text": "x" }),
        "missing required argument 'start_secs'",
    );
    client.expect_invalid(
        "timeline_set_canvas",
        json!({ "width": 1280, "height": 720 }),
        "missing required argument 'fps'",
    );

    // Wrong types per accessor kind.
    client.expect_invalid(
        "project_new",
        json!({ "name": 42 }),
        "'name' must be a string",
    );
    client.expect_invalid(
        "project_new",
        json!({ "discard_changes": "yes" }),
        "'discard_changes' must be a boolean",
    );
    client.expect_invalid(
        "clip_delete",
        json!({ "clip_id": -1 }),
        "'clip_id' must be a non-negative integer",
    );
    client.expect_invalid(
        "clip_delete",
        json!({ "clip_id": 1.5 }),
        "'clip_id' must be a non-negative integer",
    );
    client.expect_invalid(
        "clip_delete",
        json!({ "clip_id": "1" }),
        "'clip_id' must be a non-negative integer",
    );
    client.expect_invalid(
        "clip_move",
        json!({ "clip_id": 1, "start_secs": "soon" }),
        "'start_secs' must be a number",
    );
    client.expect_invalid(
        "clip_trim",
        json!({ "clip_id": 1, "duration_secs": "long" }),
        "'duration_secs' must be a finite number",
    );
    client.expect_invalid(
        "media_add_clip",
        json!({ "media_id": 1, "track_id": -2 }),
        "'track_id' must be a non-negative integer",
    );
    client.expect_invalid(
        "ai_tts_voiceover",
        json!({ "text": "x", "start_secs": 0.0, "voice_sid": 1.5 }),
        "'voice_sid' must be an integer",
    );
    client.expect_invalid(
        "track_add",
        json!({ "name": "V", "index": -1 }),
        "'index' must be a non-negative integer",
    );
    // Enum validation for the AI tools (before any engine
    // or model is consulted).
    client.expect_invalid(
        "ai_auto_captions",
        json!({ "model": "huge" }),
        "'model' must be one of",
    );
    client.expect_invalid(
        "ai_auto_captions",
        json!({ "language": "fr" }),
        "'language' must be one of",
    );
    client.expect_invalid(
        "ai_remove_background",
        json!({ "clip_id": 1, "quality": "ultra" }),
        "'quality' must be one of",
    );
    client.expect_invalid(
        "ai_upscale_clip",
        json!({ "clip_id": 1, "scale": "3" }),
        "'scale' must be one of",
    );
    client.expect_invalid(
        "ai_stabilize_clip",
        json!({ "clip_id": 1, "mode": "zoom" }),
        "'mode' must be one of",
    );

    // Explicit nulls are accepted for optional arguments.
    let info = client.call(
        "project_new",
        json!({ "name": null, "discard_changes": null }),
    );
    assert_eq!(info["name"], "Untitled");
    let clip = client.call(
        "title_add",
        json!({ "text": "x", "start_secs": 0.0, "duration_secs": null, "style": null }),
    );
    assert_eq!(clip["duration_secs"], 3.0);
    let updated = client.call(
        "text_update",
        json!({ "clip_id": clip["clip_id"], "text": null, "style": null }),
    );
    assert_eq!(updated["text"], "x");
}

#[test]
fn protocol_edges_and_modern_era() {
    let mut server = Server::default();
    let mut pending = std::collections::VecDeque::new();
    let mut run = |server: &mut Server, line: &str| {
        let mut out = Vec::new();
        server.handle_line(line, &mut |m| out.push(m), None, &mut pending);
        out
    };

    // Whitespace-only and notification lines are silent;
    // a response to a request we never sent is ignored.
    assert!(run(&mut server, "   ").is_empty());
    assert!(run(&mut server, r#"{"jsonrpc":"2.0","id":9,"result":{}}"#).is_empty());
    assert!(run(
        &mut server,
        r#"{"jsonrpc":"2.0","id":9,"error":{"code":1}}"#
    )
    .is_empty());
    // No method and no result/error: invalid request.
    let out = run(&mut server, r#"{"jsonrpc":"2.0","id":1}"#);
    assert_eq!(out[0]["error"]["code"], -32600);
    // Non-object message.
    let out = run(&mut server, r#""hello""#);
    assert_eq!(out[0]["error"]["code"], -32600);
    // Wrong jsonrpc version: error for requests, silent
    // for notifications.
    let out = run(&mut server, r#"{"jsonrpc":"1.0","id":2,"method":"ping"}"#);
    assert_eq!(out[0]["error"]["code"], -32600);
    assert!(run(&mut server, r#"{"jsonrpc":"1.0","method":"ping"}"#).is_empty());
    // Non-string method.
    let out = run(&mut server, r#"{"jsonrpc":"2.0","id":3,"method":42}"#);
    assert_eq!(out[0]["error"]["code"], -32600);
    assert!(run(&mut server, r#"{"jsonrpc":"2.0","method":42}"#).is_empty());
    // Float id is not a valid request id.
    let out = run(&mut server, r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#);
    assert_eq!(out[0]["error"]["code"], -32600);
    // String id round-trips.
    let out = run(
        &mut server,
        r#"{"jsonrpc":"2.0","id":"abc","method":"ping"}"#,
    );
    assert_eq!(out[0]["id"], "abc");
    assert_eq!(out[0]["result"], json!({}));
    // server/discover without modern metadata still answers.
    let out = run(
        &mut server,
        r#"{"jsonrpc":"2.0","id":4,"method":"server/discover"}"#,
    );
    let versions = out[0]["result"]["supportedVersions"].as_array().unwrap();
    assert_eq!(versions.len(), 1 + LEGACY_PROTOCOL_VERSIONS.len());
    assert_eq!(versions[0], MODERN_PROTOCOL_VERSION);
    assert_eq!(
        out[0]["result"]["capabilities"]["tools"]["listChanged"],
        false
    );

    // Modern era: ping carries resultType, initialize is
    // then refused, tools/call works with progress token.
    let meta = format!(
        r#"{{"io.modelcontextprotocol/protocolVersion":"{MODERN_PROTOCOL_VERSION}","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":"tok-1"}}"#
    );
    let out = run(
        &mut server,
        &format!(r#"{{"jsonrpc":"2.0","id":5,"method":"ping","params":{{"_meta":{meta}}}}}"#),
    );
    assert_eq!(out[0]["result"]["resultType"], "complete");
    let out = run(
        &mut server,
        r#"{"jsonrpc":"2.0","id":6,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    assert_eq!(out[0]["error"]["code"], -32600);
    assert!(out[0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("legacy handshake"));
    let out = run(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"project_new","arguments":{{"name":"Modern"}},"_meta":{meta}}}}}"#
        ),
    );
    assert_eq!(out[0]["result"]["isError"], false);
    assert_eq!(out[0]["result"]["resultType"], "complete");
    assert_eq!(out[0]["result"]["structuredContent"]["name"], "Modern");
    // state_mut exposes the same session.
    assert!(server.state_mut().has_project());
    // Tool error in modern era also carries resultType.
    let out = run(
        &mut server,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"clip_delete","arguments":{{"clip_id":999}},"_meta":{meta}}}}}"#
        ),
    );
    assert_eq!(out[0]["result"]["isError"], true);
    assert_eq!(out[0]["result"]["resultType"], "complete");

    // tools/call shape errors.
    let mut client = Client::new();
    let response = client.request("tools/call", json!([1, 2]));
    assert_eq!(response["error"]["code"], -32602);
    let response = client.request("tools/call", json!({ "arguments": {} }));
    assert_eq!(response["error"]["code"], -32602);
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("params.name"));
    let response = client.request(
        "tools/call",
        json!({ "name": "project_info", "arguments": [1] }),
    );
    assert_eq!(response["error"]["code"], -32602);
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("arguments must be an object"));
    // Missing arguments defaults to {}.
    client.new_project("NoArgs");
    let response = client.request("tools/call", json!({ "name": "project_info" }));
    assert_eq!(response["result"]["structuredContent"]["name"], "NoArgs");
    // tools/list shape: every tool has schema + annotations.
    let response = client.request("tools/list", json!({}));
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), ALL_TOOLS.len());
    for (tool, expected) in tools.iter().zip(ALL_TOOLS.iter()) {
        assert_eq!(tool["name"], *expected);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        assert!(tool["title"].as_str().unwrap().len() > 2);
    }
}

#[test]
fn modern_export_emits_progress_notifications() {
    let Some(media) = media() else { return };
    let dir = temp_dir("progress");
    let mut server = Server::new();
    let mut pending = std::collections::VecDeque::new();
    let meta = format!(
        r#"{{"io.modelcontextprotocol/protocolVersion":"{MODERN_PROTOCOL_VERSION}","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":7}}"#
    );
    let mut send = |server: &mut Server, id: i64, name: &str, args: Value| {
        let line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": args, "_meta": serde_json::from_str::<Value>(&meta).unwrap() },
        })
        .to_string();
        let mut out = Vec::new();
        server.handle_line(&line, &mut |m| out.push(m), None, &mut pending);
        out
    };
    send(&mut server, 1, "project_new", json!({ "name": "Progress" }));
    send(
        &mut server,
        2,
        "timeline_set_canvas",
        json!({ "width": 320, "height": 240, "fps": 10.0 }),
    );
    let out = send(
        &mut server,
        3,
        "media_import",
        json!({ "path": path_str(&media.video) }),
    );
    let clip_id = out[0]["result"]["structuredContent"]["clip"]["clip_id"].clone();
    send(
        &mut server,
        4,
        "clip_trim",
        json!({ "clip_id": clip_id, "duration_secs": 1.0 }),
    );
    let out = send(
        &mut server,
        5,
        "export_video",
        json!({ "path": path_str(&dir.join("out.mp4")) }),
    );
    let progress: Vec<&Value> = out
        .iter()
        .filter(|m| m["method"] == "notifications/progress")
        .collect();
    assert!(!progress.is_empty(), "progress emitted: {out:?}");
    for note in &progress {
        assert_eq!(note["params"]["progressToken"], 7);
        assert_eq!(note["params"]["total"], 1.0);
    }
    let fractions: Vec<f64> = progress
        .iter()
        .map(|n| n["params"]["progress"].as_f64().unwrap())
        .collect();
    assert_eq!(fractions[0], 0.0);
    assert_eq!(*fractions.last().unwrap(), 1.0);
    assert!(
        fractions.windows(2).all(|pair| pair[1] >= pair[0]),
        "monotonic progress: {fractions:?}"
    );
    let response = out.last().unwrap();
    assert_eq!(response["result"]["isError"], false);
}

#[test]
fn ai_models_status_structure() {
    // Environment-agnostic shape check; the isolated
    // status semantics are covered in coverage_ai.rs.
    let mut client = Client::new();
    let status = client.call("ai_models_status", json!({}));
    assert!(!status["models_dir"].as_str().unwrap().is_empty());
    let models = status["models"].as_array().unwrap();
    assert_eq!(models.len(), 10, "4 speech + 6 AI models");
    for model in models {
        assert!(model["id"].as_str().unwrap().len() > 2);
        assert!(["speech_recognition", "ai_tool"].contains(&model["kind"].as_str().unwrap()));
        assert!(model["size_bytes"].as_u64().unwrap() > 1_000_000);
        assert!(["downloaded", "not_downloaded", "corrupt"]
            .contains(&model["status"].as_str().unwrap()));
        assert_eq!(
            model["download_command"],
            format!(
                "strandcut models download {}",
                model["id"].as_str().unwrap()
            )
        );
    }
    for engine in [
        "whisper_cli",
        "sherpa_onnx_tts",
        "sherpa_onnx_denoiser",
        "sherpa_onnx_source_separation",
        "onnxruntime",
        "vidstab",
    ] {
        let entry = &status["engines"][engine];
        assert!(entry["available"].is_boolean(), "{engine}: {entry}");
        if entry["available"] == false {
            assert!(!entry["hint"].as_str().unwrap().is_empty(), "{engine}");
        }
    }
    assert!(status["note"].as_str().unwrap().contains("never download"));
}

#[test]
fn export_video_encoder_codec_variants() {
    let Some(media) = media() else { return };
    let dir = temp_dir("export-variants");
    let mut client = Client::new();
    client.new_project("Variants");
    client.call(
        "timeline_set_canvas",
        json!({ "width": 320, "height": 240, "fps": 10.0 }),
    );
    let clip =
        client.call("media_import", json!({ "path": path_str(&media.video) }))["clip"].clone();
    client.call(
        "clip_trim",
        json!({ "clip_id": clip["clip_id"], "duration_secs": 1.0 }),
    );
    // Every encoder/codec enum value reaches the exporter.
    // Hardware encoders and AV1 depend on the host ffmpeg
    // build, so success and an explicit export failure are
    // both acceptable; a silent software fallback is not
    // distinguishable here, but the reported codec/encoder
    // must match the request when it succeeds.
    for (encoder, codec) in [
        ("software", "hevc"),
        ("software", "av1"),
        ("qsv", "h264"),
        ("amf", "h264"),
        ("nvenc", "hevc"),
    ] {
        let out = dir.join(format!("{encoder}-{codec}.mp4"));
        let response = client.call_raw(
            "export_video",
            json!({
                "path": path_str(&out),
                "encoder": encoder,
                "codec": codec,
                "subtitles": "none",
            }),
        );
        assert!(
            response.get("error").is_none(),
            "{encoder}/{codec}: {response}"
        );
        let result = &response["result"];
        if result["isError"] == true {
            let message = result["structuredContent"]["error"].as_str().unwrap();
            assert!(
                message.contains("export failed"),
                "{encoder}/{codec}: {message}"
            );
        } else {
            assert_eq!(result["structuredContent"]["codec"], codec);
            assert!(result["structuredContent"]["size_bytes"].as_u64().unwrap() > 0);
        }
    }
}

#[test]
fn project_info_reports_stored_export_settings_variants() {
    let dir = temp_dir("export-settings-json");
    let mut client = Client::new();
    client.new_project("Settings");
    let project_path = dir.join("settings.strandcut.json");
    client.call("project_save", json!({ "path": path_str(&project_path) }));
    // Rewrite the stored export settings in the project
    // file (as a GUI session with other choices would),
    // reopen, and check project_info reports them.
    for (stored, expected) in [
        (
            json!({ "resolution": "p1080", "encoder": "quick_sync", "codec": "hevc", "subtitles": "embed", "crf": 20, "audio_bitrate_kbps": 128 }),
            json!({ "resolution": "1080p", "encoder": "qsv", "codec": "hevc", "subtitles": "embed" }),
        ),
        (
            json!({ "resolution": "p2160", "encoder": "amf", "codec": "av1", "subtitles": "both", "crf": 24, "audio_bitrate_kbps": 96 }),
            json!({ "resolution": "4k", "encoder": "amf", "codec": "av1", "subtitles": "both" }),
        ),
        (
            json!({ "resolution": "p720", "encoder": "nvenc", "codec": "h264", "subtitles": "none", "crf": 18, "audio_bitrate_kbps": 192 }),
            json!({ "resolution": "720p", "encoder": "nvenc", "codec": "h264", "subtitles": "none" }),
        ),
    ] {
        let mut project: Value =
            serde_json::from_str(&std::fs::read_to_string(&project_path).unwrap()).unwrap();
        project["export_settings"] = stored;
        std::fs::write(&project_path, project.to_string()).unwrap();
        let info = client.call(
            "project_open",
            json!({ "path": path_str(&project_path), "discard_changes": true }),
        );
        for key in ["resolution", "encoder", "codec", "subtitles"] {
            assert_eq!(info["export_settings"][key], expected[key], "{key}");
        }
    }
}

#[test]
fn marker_tools_roundtrip_via_protocol() {
    let mut client = Client::new();
    client.new_project("Markers");
    let added = client.call(
        "marker_add",
        json!({ "time_secs": 2.5, "duration_secs": 1.0, "name": "intro", "color": "#33CCFF" }),
    );
    let marker_id = added["marker"]["marker_id"].as_u64().unwrap();
    assert_eq!(added["marker"]["end_secs"], 3.5);
    // Defaults: point marker, default color, empty name.
    let bare = client.call("marker_add", json!({ "time_secs": 0.5 }));
    assert_eq!(bare["marker"]["duration_secs"], 0.0);
    assert_eq!(bare["marker"]["color"], "#FFCC00");
    let list = client.call("marker_list", json!({}));
    assert_eq!(list["markers"].as_array().unwrap().len(), 2);
    assert_eq!(list["markers"][0]["time_secs"], 0.5);
    let snapshot = client.call("timeline_snapshot", json!({}));
    assert_eq!(snapshot["markers"].as_array().unwrap().len(), 2);
    let updated = client.call(
        "marker_update",
        json!({ "marker_id": marker_id, "name": "opening" }),
    );
    assert_eq!(updated["marker"]["name"], "opening");
    assert_eq!(updated["marker"]["time_secs"], 2.5);
    client.expect_tool_err("marker_delete", json!({ "marker_id": 999999 }), "not found");
    client.call("marker_delete", json!({ "marker_id": marker_id }));
    let list = client.call("marker_list", json!({}));
    assert_eq!(list["markers"].as_array().unwrap().len(), 1);
    client.call("history_undo", json!({}));
    let list = client.call("marker_list", json!({}));
    assert_eq!(list["markers"].as_array().unwrap().len(), 2);
}

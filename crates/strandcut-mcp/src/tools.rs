//! Tool definitions (name, description, JSON Schema,
//! annotations) and dispatch. Tool names are Strandcut's
//! own design: `<area>_<verb>` over the session's project,
//! media library, timeline, clips, text, export, history
//! and local-AI pipelines.
//!
//! Error split (MCP semantics): malformed arguments and
//! unknown tools are protocol errors (`-32602`); a tool
//! that ran and failed returns a result with
//! `isError: true` and an actionable message.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde_json::{json, Map, Value};
use strandcut_core::{
    ExportCodec, ExportEncoder, ExportPreferences, ExportResolution, SubtitleExportMode,
    SubtitleFormat, TextStyle, MARKER_DEFAULT_COLOR,
};

use crate::state::{merge_text_style, same_file, McpState};
use crate::Progress;

/// Why a tools/call failed before/inside the tool.
pub enum CallError {
    /// Bad tool name or argument shape: JSON-RPC -32602.
    InvalidParams(String),
    /// The tool ran and failed: isError result.
    Tool(String),
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        CallError::Tool(message)
    }
}

type CallResult = Result<Value, CallError>;

fn invalid(message: impl Into<String>) -> CallError {
    CallError::InvalidParams(message.into())
}

// ---- argument accessors (shape errors = InvalidParams) ------

fn args_object(args: &Value) -> Result<&Map<String, Value>, CallError> {
    match args {
        Value::Object(map) => Ok(map),
        Value::Null => Err(invalid("arguments must be an object")),
        _ => Err(invalid("arguments must be an object")),
    }
}

fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, CallError> {
    match args.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(invalid(format!("'{key}' must be a string"))),
        None => Err(invalid(format!("missing required argument '{key}'"))),
    }
}

fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, CallError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(invalid(format!("'{key}' must be a string"))),
    }
}

fn req_f64(args: &Map<String, Value>, key: &str) -> Result<f64, CallError> {
    match args.get(key).and_then(Value::as_f64) {
        Some(v) if v.is_finite() => Ok(v),
        Some(_) => Err(invalid(format!("'{key}' must be a finite number"))),
        None if args.contains_key(key) => Err(invalid(format!("'{key}' must be a number"))),
        None => Err(invalid(format!("missing required argument '{key}'"))),
    }
}

fn opt_f64(args: &Map<String, Value>, key: &str) -> Result<Option<f64>, CallError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() => Ok(Some(n)),
            _ => Err(invalid(format!("'{key}' must be a finite number"))),
        },
    }
}

fn req_u64(args: &Map<String, Value>, key: &str) -> Result<u64, CallError> {
    match args.get(key).and_then(Value::as_u64) {
        Some(v) => Ok(v),
        None if args.contains_key(key) => {
            Err(invalid(format!("'{key}' must be a non-negative integer")))
        }
        None => Err(invalid(format!("missing required argument '{key}'"))),
    }
}

fn opt_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, CallError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(format!("'{key}' must be a non-negative integer"))),
    }
}

fn opt_i64(args: &Map<String, Value>, key: &str) -> Result<Option<i64>, CallError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| invalid(format!("'{key}' must be an integer"))),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str, default: bool) -> Result<bool, CallError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid(format!("'{key}' must be a boolean"))),
    }
}

fn opt_enum<'a>(
    args: &'a Map<String, Value>,
    key: &str,
    allowed: &[&str],
) -> Result<Option<&'a str>, CallError> {
    match opt_str(args, key)? {
        None => Ok(None),
        Some(value) if allowed.contains(&value) => Ok(Some(value)),
        Some(value) => Err(invalid(format!(
            "'{key}' must be one of {}, got '{value}'",
            allowed.join("|")
        ))),
    }
}

// ---- schema builders ------------------------------------------

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn s(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn n(description: &str) -> Value {
    json!({ "type": "number", "description": description })
}

fn i(description: &str) -> Value {
    json!({ "type": "integer", "minimum": 0, "description": description })
}

fn b(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn e(description: &str, values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values, "description": description })
}

fn style_schema() -> Value {
    json!({
        "type": "object",
        "description": "Partial text style, merged over the current style.",
        "properties": {
            "font_size_px": { "type": "number", "minimum": 6, "maximum": 512 },
            "color": { "type": "string", "pattern": "^#[0-9A-Fa-f]{6}$" },
            "align": { "type": "string", "enum": ["left", "center", "right"] },
            "anchor": { "type": "string", "enum": ["top", "center", "bottom"] },
            "outline_px": { "type": "number", "minimum": 0, "maximum": 16 },
            "box_background": { "type": "boolean" },
        },
        "additionalProperties": false,
    })
}

fn tool(
    name: &str,
    title: &str,
    description: &str,
    input_schema: Value,
    read_only: bool,
    destructive: bool,
) -> Value {
    // Command registry (core) is the single source for the
    // title and the summary sentence; the per-tool text here
    // carries only MCP-specific detail (arguments, failure
    // modes) appended after the registry description. A tool
    // without a registry row keeps its literal title/text
    // (the test below asserts that never happens).
    let (title, description) = match strandcut_core::registry::command_for_mcp_tool(name) {
        Some(meta) => (
            meta.label_en.to_string(),
            format!("{} {}", meta.description_en, description),
        ),
        None => (title.to_string(), description.to_string()),
    };
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "idempotentHint": read_only,
            "openWorldHint": false,
        },
    })
}

/// The full tool list, in a stable order.
pub fn tool_definitions() -> Vec<Value> {
    let clip_id = || i("Clip id from timeline_snapshot.");
    vec![
        tool(
            "project_new",
            "New project",
            "Create a new empty project (1920x1080@30, one track) and make it the open project. \
             Fails if the current project has unsaved changes unless discard_changes is true. \
             Side effect: replaces the session project; nothing is written to disk.",
            schema(
                json!({
                    "name": s("Project name. Default 'Untitled'."),
                    "discard_changes": b("Drop unsaved changes in the current project."),
                }),
                &[],
            ),
            false,
            true,
        ),
        tool(
            "project_open",
            "Open project",
            "Open a .strandcut.json project file as the session project. Fails if the current \
             project has unsaved changes unless discard_changes is true.",
            schema(
                json!({
                    "path": s("Path to the .strandcut.json project file."),
                    "discard_changes": b("Drop unsaved changes in the current project."),
                }),
                &["path"],
            ),
            false,
            true,
        ),
        tool(
            "project_save",
            "Save project",
            "Save the open project atomically (temp file + replace). Without path, saves to the \
             current project path. Writing over an existing file that is not the current project \
             file requires overwrite: true.",
            schema(
                json!({
                    "path": s("Destination .strandcut.json path. Omit to save in place."),
                    "overwrite": b("Allow replacing an existing file at path."),
                }),
                &[],
            ),
            false,
            true,
        ),
        tool(
            "project_info",
            "Project info",
            "Open project summary: name, path, dirty (unsaved changes) flag, undo/redo \
             availability, canvas, duration, counts, stored export settings.",
            schema(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "media_import",
            "Import media",
            "Probe a media file (video/audio/image) and add it to the project media library. \
             By default also appends a clip for it at the end of the first media track \
             (undoable). The library entry itself is not undoable.",
            schema(
                json!({
                    "path": s("Path to the media file (absolute recommended)."),
                    "append_clip": b("Also place a clip on the timeline. Default true."),
                }),
                &["path"],
            ),
            false,
            false,
        ),
        tool(
            "media_list",
            "List media library",
            "All media-library items with stable media_id values for media_add_clip.",
            schema(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "media_add_clip",
            "Add media clip",
            "Place a clip for a library item. Defaults: first media track, appended at the \
             track end, full source duration (5s for images). Undoable. Fails on overlap.",
            schema(
                json!({
                    "media_id": i("Library id from media_list."),
                    "track_id": i("Target track id. Default: first media track."),
                    "start_secs": n("Timeline start in seconds. Default: end of the track."),
                    "duration_secs": n("Timeline duration in seconds. Default: source duration."),
                    "source_in_secs": n("Offset into the source media. Default 0."),
                }),
                &["media_id"],
            ),
            false,
            false,
        ),
        tool(
            "timeline_snapshot",
            "Timeline snapshot",
            "Structured snapshot of the active timeline: canvas, duration, tracks in order \
             (index 0 is the top layer) and every clip with stable clip_id/track_id values \
             to reference in edit tools.",
            schema(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "track_add",
            "Add track",
            "Add an empty track. Index 0 is the top layer; default appends at the bottom. \
             Track creation is not undoable (same as the GUI).",
            schema(
                json!({
                    "name": s("Track name."),
                    "index": i("Insert position, 0 = top. Default: bottom."),
                }),
                &["name"],
            ),
            false,
            false,
        ),
        tool(
            "timeline_set_canvas",
            "Set canvas",
            "Set the timeline canvas (export/preview size and frame rate). Width/height must \
             be even, 16..=7680; fps 1..=240. Undoable.",
            schema(
                json!({
                    "width": i("Canvas width in pixels (even)."),
                    "height": i("Canvas height in pixels (even)."),
                    "fps": n("Frames per second."),
                }),
                &["width", "height", "fps"],
            ),
            false,
            false,
        ),
        tool(
            "clip_move",
            "Move clip",
            "Move a clip to a new start time and optionally another track. Titles only fit \
             the Titles track, subtitles only the Subtitles track, media never fits those. \
             Undoable; fails on overlap, leaving the project unchanged.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "start_secs": n("New timeline start in seconds."),
                    "track_id": i("Target track id. Default: same track."),
                }),
                &["clip_id", "start_secs"],
            ),
            false,
            false,
        ),
        tool(
            "clip_trim",
            "Trim clip",
            "Trim a clip by setting any subset of start/duration/source_in (absolute values, \
             omitted fields keep current values). Undoable; fails on overlap or invalid times.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "start_secs": n("New timeline start in seconds."),
                    "duration_secs": n("New timeline duration in seconds (> 0)."),
                    "source_in_secs": n("New offset into the source media (>= 0)."),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "clip_split",
            "Split clip",
            "Split a clip at a timeline time strictly inside it. Returns both halves; the \
             right half gets a new clip_id and its source offset advances so playback stays \
             in sync. Undoable.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "at_secs": n("Timeline time to split at."),
                }),
                &["clip_id", "at_secs"],
            ),
            false,
            false,
        ),
        tool(
            "clip_delete",
            "Delete clip",
            "Delete a clip. With ripple: true, later clips on the SAME track shift left by \
             the deleted duration (other tracks untouched). Undoable.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "ripple": b("Ripple-delete (close the gap on the same track). Default false."),
                }),
                &["clip_id"],
            ),
            false,
            true,
        ),
        tool(
            "clip_set_opacity",
            "Set clip opacity",
            "Set a clip's compositing opacity, 0 (invisible) to 1 (opaque). Undoable.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "opacity": { "type": "number", "minimum": 0, "maximum": 1 },
                }),
                &["clip_id", "opacity"],
            ),
            false,
            false,
        ),
        tool(
            "clip_set_speed",
            "Set clip speed",
            "Set a video/audio clip's constant speed (0.25..=4). The source span is \
             preserved: 2x halves the timeline duration. Audio stays pitch-preserved. \
             Undoable; fails if a slower clip would overlap the next clip.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "speed": { "type": "number", "minimum": 0.25, "maximum": 4 },
                }),
                &["clip_id", "speed"],
            ),
            false,
            false,
        ),
        tool(
            "title_add",
            "Add title",
            "Add a title clip on the Titles track (created on top on first use). \
             Default duration 3s. Undoable; fails on overlap with an existing title.",
            schema(
                json!({
                    "text": s("Title text (may contain newlines)."),
                    "start_secs": n("Timeline start in seconds."),
                    "duration_secs": n("Duration in seconds. Default 3."),
                    "style": style_schema(),
                }),
                &["text", "start_secs"],
            ),
            false,
            false,
        ),
        tool(
            "subtitle_add",
            "Add subtitle",
            "Add one subtitle cue on the Subtitles track (created below Titles on first \
             use), bottom-centred readable style. Default duration 2s. Undoable.",
            schema(
                json!({
                    "text": s("Cue text (may contain newlines)."),
                    "start_secs": n("Timeline start in seconds."),
                    "duration_secs": n("Duration in seconds. Default 2."),
                }),
                &["text", "start_secs"],
            ),
            false,
            false,
        ),
        tool(
            "text_update",
            "Edit title/subtitle",
            "Edit a title or subtitle clip's text and/or style fields (merged over the \
             current style) as one undo step.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "text": s("New text. Omit to keep."),
                    "style": style_schema(),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "subtitles_import",
            "Import subtitles",
            "Import an SRT or WebVTT file onto the Subtitles track as one undo step. Cues \
             overlapping an existing subtitle are skipped and counted, never retimed; \
             inline styling tags are stripped.",
            schema(
                json!({
                    "path": s("Path to the .srt/.vtt file."),
                }),
                &["path"],
            ),
            false,
            false,
        ),
        tool(
            "subtitles_export",
            "Export subtitles",
            "Write the subtitle track to an SRT or WebVTT file (format from the file \
             extension unless given). Existing files need overwrite: true.",
            schema(
                json!({
                    "path": s("Destination .srt/.vtt path."),
                    "format": e("Subtitle format. Default: from extension.", &["srt", "vtt"]),
                    "overwrite": b("Allow replacing an existing file."),
                }),
                &["path"],
            ),
            false,
            true,
        ),
        tool(
            "export_video",
            "Export video",
            "Export the active timeline to MP4 and wait for completion (progress \
             notifications when the client sends a progressToken). Parameters default to \
             the project's stored export settings; pass persist_preferences to store them \
             back. Existing output needs overwrite: true. The default build exports the \
             first visible track via ffmpeg and refuses keyframes/transitions/effects/\
             speed curves explicitly; the libav build renders multi-track frame by frame.",
            schema(
                json!({
                    "path": s("Destination .mp4 path."),
                    "overwrite": b("Allow replacing an existing file."),
                    "resolution": e("Resolution tier (short side, never upscales).", &["canvas", "720p", "1080p", "4k"]),
                    "fps": n("Output frame rate. Omit to follow the canvas."),
                    "crf": { "type": "integer", "minimum": 12, "maximum": 32, "description": "Quality (x264 scale; AV1 maps +12). Lower is better." },
                    "encoder": e("Encoder. Hardware encoders need the libav build and GPU.", &["software", "nvenc", "qsv", "amf"]),
                    "codec": e("Video codec.", &["h264", "hevc", "av1"]),
                    "subtitles": e("Subtitle handling.", &["burn", "embed", "both", "none"]),
                    "audio_bitrate_kbps": i("AAC bitrate in kbps (32..=512)."),
                    "include_audio": b("Include audio. Default: auto-detect from sources."),
                    "persist_preferences": b("Store these settings in the project (marks it dirty)."),
                }),
                &["path"],
            ),
            false,
            true,
        ),
        tool(
            "marker_add",
            "Add marker",
            "Add a sequence marker on the active timeline ruler (point marker, or a span \
             when duration_secs > 0). Markers are named/colored navigation points; they do \
             not affect export. Undoable. Returns the marker with its stable marker_id.",
            schema(
                json!({
                    "time_secs": n("Timeline time in seconds (>= 0)."),
                    "duration_secs": n("Span duration in seconds. Default 0 (point marker)."),
                    "name": s("Marker name. Default empty."),
                    "color": { "type": "string", "pattern": "^#[0-9A-Fa-f]{6}$", "description": "Marker color #RRGGBB. Default #FFCC00." },
                }),
                &["time_secs"],
            ),
            false,
            false,
        ),
        tool(
            "marker_list",
            "List markers",
            "All sequence markers on the active timeline, sorted by time, with stable \
             marker_id values for marker_update/marker_delete.",
            schema(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "marker_update",
            "Update marker",
            "Edit a marker's time/duration/name/color (omitted fields keep current \
             values) as one undo step.",
            schema(
                json!({
                    "marker_id": i("Marker id from marker_list."),
                    "time_secs": n("New timeline time in seconds (>= 0)."),
                    "duration_secs": n("New span duration in seconds (>= 0)."),
                    "name": s("New name."),
                    "color": { "type": "string", "pattern": "^#[0-9A-Fa-f]{6}$", "description": "New color #RRGGBB." },
                }),
                &["marker_id"],
            ),
            false,
            false,
        ),
        tool(
            "marker_delete",
            "Delete marker",
            "Delete a sequence marker. Undoable.",
            schema(
                json!({
                    "marker_id": i("Marker id from marker_list."),
                }),
                &["marker_id"],
            ),
            false,
            true,
        ),
        tool(
            "history_undo",
            "Undo",
            "Undo the last edit step (a batch import counts as one step).",
            schema(json!({}), &[]),
            false,
            false,
        ),
        tool(
            "history_redo",
            "Redo",
            "Redo the last undone edit step.",
            schema(json!({}), &[]),
            false,
            false,
        ),
        tool(
            "ai_models_status",
            "AI models status",
            "Local-AI readiness: every model's download status and size, plus engine \
             availability (whisper-cli, sherpa-onnx, ONNX Runtime, vidstab). MCP never \
             downloads models; missing ones must be fetched via the GUI or the \
             download_command shown.",
            schema(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "ai_auto_captions",
            "AI auto captions",
            "Transcribe speech locally (whisper.cpp) and add cues to the Subtitles track \
             as one undo step; overlapping cues are skipped and counted. Scope: whole \
             timeline mix, or one clip when clip_id is given. Requires the chosen model \
             downloaded and whisper-cli installed (see ai_models_status).",
            schema(
                json!({
                    "model": e("Whisper model tier. Default base; small+ recommended for Chinese.", &["tiny", "base", "small", "large-v3-turbo"]),
                    "language": e("Speech language. Default auto.", &["auto", "zh", "en"]),
                    "clip_id": i("Transcribe only this clip. Default: whole timeline."),
                }),
                &[],
            ),
            false,
            false,
        ),
        tool(
            "ai_tts_voiceover",
            "AI text-to-speech",
            "Synthesize speech locally (Kokoro) and place it on the Voiceover track at \
             start_secs as one undo step. Voices: 0/1/2 English female, 3 Chinese female, \
             58 Chinese male (any sid 0..=102). Requires the Kokoro model downloaded and \
             sherpa-onnx installed.",
            schema(
                json!({
                    "text": s("Text to speak."),
                    "start_secs": n("Timeline position in seconds."),
                    "voice_sid": { "type": "integer", "minimum": 0, "maximum": 102, "description": "Speaker id. Default 3 (Chinese female)." },
                    "speed": { "type": "number", "minimum": 0.5, "maximum": 2, "description": "Speaking speed. Default 1." },
                }),
                &["text", "start_secs"],
            ),
            false,
            false,
        ),
        tool(
            "ai_denoise_clip",
            "AI denoise clip",
            "Denoise a video/audio clip's speech locally (DPDFNet) and swap its source to \
             the cleaned file as one undo step; the original file is kept. Requires the \
             DPDFNet model downloaded and sherpa-onnx installed.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "strength": { "type": "number", "minimum": 0, "maximum": 100, "description": "Denoise strength. Default 80." },
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "ai_separate_clip",
            "AI separate vocals",
            "Separate a video/audio clip's sound into vocals and accompaniment locally \
             and land both stems on new Vocals/Accompaniment tracks aligned to the \
             clip (speed/volume inherited), as one undo step; the original clip is \
             muted by default (mute_original) but kept. tier spleeter is fast \
             (39 MB model, weaker quality); tier uvr is high quality (67 MB MDX-Net, \
             roughly realtime or slower on CPU). Requires the tier's model downloaded \
             and sherpa-onnx installed (see ai_models_status).",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "tier": e("Separation model tier. Default spleeter (fast).", &["spleeter", "uvr"]),
                    "mute_original": b("Mute the original clip after separation. Default true."),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "ai_remove_background",
            "AI remove background",
            "Remove a video/image clip's background locally (MODNet portrait matting): \
             image becomes an alpha PNG, video an alpha WebM segment; source swapped as \
             one undo step, original kept. CPU inference is slow for video. Requires the \
             MODNet model downloaded and ONNX Runtime installed.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "quality": e("Inference resolution tier. Default balanced.", &["fast", "balanced", "quality"]),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "ai_upscale_clip",
            "AI upscale clip",
            "Upscale a video/image clip 2x/4x locally (Real-ESRGAN) and swap its source \
             as one undo step; original kept. CPU inference is slow (seconds per frame \
             at 640px) — short clips only. Requires the model downloaded and ONNX \
             Runtime installed.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "scale": e("Upscale factor. Default 2.", &["2", "4"]),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
        tool(
            "ai_stabilize_clip",
            "Stabilize clip",
            "Stabilize a video clip (FFmpeg vidstab two-pass) and swap its source as one \
             undo step; original kept, audio preserved. No model download; needs an \
             FFmpeg build with libvidstab.",
            schema(
                json!({
                    "clip_id": clip_id(),
                    "strength": { "type": "number", "minimum": 0, "maximum": 100, "description": "Smoothing strength. Default 50." },
                    "mode": e("crop zooms to hide borders; black keeps the frame with black edges. Default crop.", &["crop", "black"]),
                }),
                &["clip_id"],
            ),
            false,
            false,
        ),
    ]
}

#[cfg(test)]
pub fn tool_names() -> Vec<&'static str> {
    // Kept in sync with tool_definitions by a unit test.
    vec![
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
    ]
}

/// Dispatch one tools/call. `progress` receives
/// (fraction, message) for long-running tools and reports
/// client cancellation.
pub fn call_tool(
    state: &mut McpState,
    name: &str,
    arguments: &Value,
    progress: &mut dyn Progress,
) -> CallResult {
    let args = args_object(arguments)?;
    // Reject unknown argument keys: schemas declare
    // additionalProperties: false, and a typo'd key that
    // silently does nothing is worse than an error.
    if let Some(definition) = tool_definitions()
        .iter()
        .find(|t| t["name"].as_str() == Some(name))
    {
        let allowed: Vec<&str> = definition["inputSchema"]["properties"]
            .as_object()
            .map(|props| props.keys().map(String::as_str).collect())
            .unwrap_or_default();
        for key in args.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(invalid(format!(
                    "unknown argument '{key}' for tool '{name}' (allowed: {})",
                    allowed.join(", ")
                )));
            }
        }
    }
    match name {
        "project_new" => Ok(state.project_new(
            opt_str(args, "name")?.unwrap_or("Untitled"),
            opt_bool(args, "discard_changes", false)?,
        )?),
        "project_open" => Ok(state.project_open(
            Path::new(req_str(args, "path")?),
            opt_bool(args, "discard_changes", false)?,
        )?),
        "project_save" => Ok(state.project_save(
            opt_str(args, "path")?.map(Path::new),
            opt_bool(args, "overwrite", false)?,
        )?),
        "project_info" => Ok(state.info_json()?),
        "media_import" => Ok(state.media_import(
            Path::new(req_str(args, "path")?),
            opt_bool(args, "append_clip", true)?,
        )?),
        "media_list" => Ok(state.media_list_json()?),
        "media_add_clip" => Ok(state.add_media_clip(
            req_u64(args, "media_id")?,
            opt_u64(args, "track_id")?,
            opt_f64(args, "start_secs")?,
            opt_f64(args, "duration_secs")?,
            opt_f64(args, "source_in_secs")?.unwrap_or(0.0),
        )?),
        "timeline_snapshot" => Ok(state.timeline_snapshot_json()?),
        "track_add" => Ok(state.track_add(
            req_str(args, "name")?,
            opt_u64(args, "index")?.map(|v| v as usize),
        )?),
        "timeline_set_canvas" => Ok(state.canvas_set(
            req_u64(args, "width")? as u32,
            req_u64(args, "height")? as u32,
            req_f64(args, "fps")?,
        )?),
        "clip_move" => Ok(state.clip_move(
            req_u64(args, "clip_id")?,
            opt_u64(args, "track_id")?,
            req_f64(args, "start_secs")?,
        )?),
        "clip_trim" => Ok(state.clip_trim(
            req_u64(args, "clip_id")?,
            opt_f64(args, "start_secs")?,
            opt_f64(args, "duration_secs")?,
            opt_f64(args, "source_in_secs")?,
        )?),
        "clip_split" => Ok(state.clip_split(req_u64(args, "clip_id")?, req_f64(args, "at_secs")?)?),
        "clip_delete" => {
            Ok(state.clip_delete(req_u64(args, "clip_id")?, opt_bool(args, "ripple", false)?)?)
        }
        "clip_set_opacity" => {
            Ok(state.clip_set_opacity(req_u64(args, "clip_id")?, req_f64(args, "opacity")?)?)
        }
        "clip_set_speed" => {
            Ok(state.clip_set_speed(req_u64(args, "clip_id")?, req_f64(args, "speed")?)?)
        }
        "title_add" => {
            let style = match args.get("style") {
                None | Some(Value::Null) => None,
                Some(patch) => Some(merge_text_style(&TextStyle::default(), patch)?),
            };
            Ok(state.title_add(
                req_str(args, "text")?,
                req_f64(args, "start_secs")?,
                opt_f64(args, "duration_secs")?.unwrap_or(crate::state::TITLE_CLIP_DURATION_SECS),
                style,
            )?)
        }
        "subtitle_add" => Ok(state.subtitle_add(
            req_str(args, "text")?,
            req_f64(args, "start_secs")?,
            opt_f64(args, "duration_secs")?.unwrap_or(crate::state::SUBTITLE_CLIP_DURATION_SECS),
        )?),
        "text_update" => Ok(state.text_update(
            req_u64(args, "clip_id")?,
            opt_str(args, "text")?.map(str::to_string),
            // Explicit null means "keep the style", same
            // as title_add's optional style.
            args.get("style").filter(|style| !style.is_null()),
        )?),
        "subtitles_import" => Ok(state.subtitles_import_file(Path::new(req_str(args, "path")?))?),
        "subtitles_export" => {
            let path = Path::new(req_str(args, "path")?);
            let format = match opt_enum(args, "format", &["srt", "vtt"])? {
                Some("srt") => SubtitleFormat::Srt,
                Some(_) => SubtitleFormat::WebVtt,
                None => SubtitleFormat::from_path(path).ok_or_else(|| {
                    invalid(
                        "cannot guess subtitle format from the path extension; \
                             pass format: \"srt\"|\"vtt\" or use a .srt/.vtt path",
                    )
                })?,
            };
            Ok(state.subtitles_export(path, format, opt_bool(args, "overwrite", false)?)?)
        }
        "export_video" => export_video(state, args, progress),
        "marker_add" => Ok(state.marker_add(
            req_f64(args, "time_secs")?,
            opt_f64(args, "duration_secs")?.unwrap_or(0.0),
            opt_str(args, "name")?.unwrap_or("").to_string(),
            opt_str(args, "color")?
                .unwrap_or(MARKER_DEFAULT_COLOR)
                .to_string(),
        )?),
        "marker_list" => Ok(state.marker_list_json()?),
        "marker_update" => Ok(state.marker_update(
            req_u64(args, "marker_id")?,
            opt_f64(args, "time_secs")?,
            opt_f64(args, "duration_secs")?,
            opt_str(args, "name")?.map(str::to_string),
            opt_str(args, "color")?.map(str::to_string),
        )?),
        "marker_delete" => Ok(state.marker_delete(req_u64(args, "marker_id")?)?),
        "history_undo" => Ok(state.undo()?),
        "history_redo" => Ok(state.redo()?),
        "ai_models_status" => Ok(crate::ai::ai_models_status()?),
        "ai_auto_captions" => {
            let language = match opt_enum(args, "language", &["auto", "zh", "en"])? {
                Some("zh") => strandcut_ai::CaptionLanguage::Zh,
                Some("en") => strandcut_ai::CaptionLanguage::En,
                _ => strandcut_ai::CaptionLanguage::Auto,
            };
            Ok(state.ai_auto_captions(
                opt_enum(args, "model", &["tiny", "base", "small", "large-v3-turbo"])?
                    .unwrap_or(strandcut_ai::DEFAULT_MODEL_ID),
                language,
                opt_u64(args, "clip_id")?,
                progress,
            )?)
        }
        "ai_tts_voiceover" => Ok(state.ai_tts_voiceover(
            req_str(args, "text")?,
            opt_i64(args, "voice_sid")?.unwrap_or(3) as i32,
            opt_f64(args, "speed")?.unwrap_or(1.0),
            req_f64(args, "start_secs")?,
            progress,
        )?),
        "ai_denoise_clip" => Ok(state.ai_denoise_clip(
            req_u64(args, "clip_id")?,
            opt_f64(args, "strength")?.unwrap_or(80.0),
            progress,
        )?),
        "ai_separate_clip" => {
            let tier = match opt_enum(args, "tier", &["spleeter", "uvr"])? {
                Some("uvr") => strandcut_ai::SeparationTier::Uvr,
                _ => strandcut_ai::SeparationTier::Spleeter,
            };
            Ok(state.ai_separate_clip(
                req_u64(args, "clip_id")?,
                tier,
                opt_bool(args, "mute_original", true)?,
                progress,
            )?)
        }
        "ai_remove_background" => {
            let quality = match opt_enum(args, "quality", &["fast", "balanced", "quality"])? {
                Some("fast") => strandcut_ai::MatteQuality::Fast,
                Some("quality") => strandcut_ai::MatteQuality::Quality,
                _ => strandcut_ai::MatteQuality::Balanced,
            };
            Ok(state.ai_remove_background(req_u64(args, "clip_id")?, quality, progress)?)
        }
        "ai_upscale_clip" => {
            let scale = match opt_enum(args, "scale", &["2", "4"])? {
                Some("4") => strandcut_ai::UpscaleScale::X4,
                _ => strandcut_ai::UpscaleScale::X2,
            };
            Ok(state.ai_upscale_clip(req_u64(args, "clip_id")?, scale, progress)?)
        }
        "ai_stabilize_clip" => {
            let params = strandcut_ai::StabilizeParams {
                strength: opt_f64(args, "strength")?.unwrap_or(50.0),
                mode: match opt_enum(args, "mode", &["crop", "black"])? {
                    Some("black") => strandcut_ai::StabilizeMode::BlackBorder,
                    _ => strandcut_ai::StabilizeMode::Crop,
                },
            };
            Ok(state.ai_stabilize_clip(req_u64(args, "clip_id")?, params, progress)?)
        }
        other => Err(invalid(format!(
            "unknown tool '{other}'; call tools/list for the available tools"
        ))),
    }
}

/// export_video: preferences start from the project's
/// stored export settings (the GUI panel values), tool
/// arguments override for this export only unless
/// persist_preferences stores them back.
fn export_video(
    state: &mut McpState,
    args: &Map<String, Value>,
    progress: &mut dyn Progress,
) -> CallResult {
    let output = PathBuf::from(req_str(args, "path")?);
    let overwrite = opt_bool(args, "overwrite", false)?;
    let project = state.project()?.clone();
    let timeline_id = project
        .active_timeline_id
        .ok_or_else(|| CallError::Tool("project has no active timeline".into()))?;
    let timeline = project
        .timeline(timeline_id)
        .map_err(|e| CallError::Tool(e.to_string()))?;
    let canvas = (timeline.width, timeline.height, timeline.fps);
    let duration_secs = timeline.duration_secs();

    let mut prefs: ExportPreferences = project.export_settings.clone();
    if let Some(resolution) = opt_enum(args, "resolution", &["canvas", "720p", "1080p", "4k"])? {
        prefs.resolution = match resolution {
            "720p" => ExportResolution::P720,
            "1080p" => ExportResolution::P1080,
            "4k" => ExportResolution::P2160,
            _ => ExportResolution::Canvas,
        };
    }
    if let Some(fps) = opt_f64(args, "fps")? {
        prefs.fps = Some(fps);
    }
    if let Some(crf) = opt_u64(args, "crf")? {
        prefs.crf = crf as u8;
    }
    if let Some(encoder) = opt_enum(args, "encoder", &["software", "nvenc", "qsv", "amf"])? {
        prefs.encoder = match encoder {
            "nvenc" => ExportEncoder::Nvenc,
            "qsv" => ExportEncoder::QuickSync,
            "amf" => ExportEncoder::Amf,
            _ => ExportEncoder::Software,
        };
    }
    if let Some(codec) = opt_enum(args, "codec", &["h264", "hevc", "av1"])? {
        prefs.codec = match codec {
            "hevc" => ExportCodec::Hevc,
            "av1" => ExportCodec::Av1,
            _ => ExportCodec::H264,
        };
    }
    if let Some(subtitles) = opt_enum(args, "subtitles", &["burn", "embed", "both", "none"])? {
        prefs.subtitles = match subtitles {
            "embed" => SubtitleExportMode::Embed,
            "both" => SubtitleExportMode::Both,
            "none" => SubtitleExportMode::None,
            _ => SubtitleExportMode::Burn,
        };
    }
    if let Some(kbps) = opt_u64(args, "audio_bitrate_kbps")? {
        prefs.audio_bitrate_kbps = kbps as u32;
    }
    prefs
        .validate()
        .map_err(|e| CallError::Tool(e.to_string()))?;

    if output.exists() && !overwrite {
        // Saving over the project file itself is never
        // intended; same guard as other writes.
        let hint = if state
            .project_path()
            .map(|p| same_file(p, &output))
            .unwrap_or(false)
        {
            " (that is the open project file)"
        } else {
            ""
        };
        return Err(CallError::Tool(format!(
            "{}{hint} already exists; pass overwrite: true to replace it",
            output.display()
        )));
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CallError::Tool(format!("cannot create {}: {e}", parent.display())))?;
        }
    }

    let media_base = state.media_base();
    let resolved = strandcut_export::ExportSettings::from_preferences(&prefs, canvas);
    let (out_width, out_height) = prefs.resolved_dimensions(canvas.0, canvas.1);
    let out_fps = prefs.resolved_fps(canvas.2);
    progress.report(Some(0.0), "exporting");
    let cancel = AtomicBool::new(false);

    #[cfg(feature = "libav")]
    {
        let settings = strandcut_export::ExportSettings {
            include_audio: opt_bool(args, "include_audio", true)?,
            ..resolved
        };
        let mut report = |fraction: f64| {
            if progress.cancelled() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            progress.report(Some(fraction), "exporting");
        };
        strandcut_export::run_export_libav(
            &project,
            timeline_id,
            &media_base,
            &output,
            &settings,
            &mut report,
            &cancel,
        )
        .map_err(|e| CallError::Tool(format!("export failed: {e}")))?;
    }
    #[cfg(not(feature = "libav"))]
    {
        let _ = &cancel;
        // Audio auto-detection mirrors the GUI: include it
        // only when every exported source has an audio
        // stream, so silent recordings do not fail the
        // concat filter. An explicit include_audio wins.
        let include_audio = match args.get("include_audio") {
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(invalid("'include_audio' must be a boolean")),
            None => {
                let segments = strandcut_export::flatten_timeline(&project, timeline_id)
                    .map_err(|e| CallError::Tool(format!("export failed: {e}")))?;
                segments.iter().all(|segment| {
                    let path = crate::state::resolve_media_path(&media_base, &segment.source_path);
                    strandcut_media::probe_file(&path)
                        .map(|info| info.has_audio)
                        .unwrap_or(false)
                })
            }
        };
        let settings = strandcut_export::ExportSettings {
            include_audio,
            ..resolved
        };
        strandcut_export::run_export(&project, timeline_id, &media_base, &output, &settings)
            .map_err(|e| CallError::Tool(format!("export failed: {e}")))?;
    }
    progress.report(Some(1.0), "export complete");

    if opt_bool(args, "persist_preferences", false)? {
        let editor = state.editor_mut()?;
        if editor.project.export_settings != prefs {
            editor.project.export_settings = prefs.clone();
            state.mark_dirty();
        }
    }
    let size_bytes = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "path": output.display().to_string(),
        "size_bytes": size_bytes,
        "width": out_width,
        "height": out_height,
        "fps": out_fps,
        "timeline_duration_secs": duration_secs,
        "codec": match prefs.codec {
            ExportCodec::H264 => "h264",
            ExportCodec::Hevc => "hevc",
            ExportCodec::Av1 => "av1",
            ExportCodec::Vp9 => "vp9",
            ExportCodec::ProRes => "prores",
            ExportCodec::Mpeg4 => "mpeg4",
        },
        "encoder": prefs.encoder.ffmpeg_name_for(prefs.codec),
        "crf": prefs.crf,
        "dirty": state.is_dirty(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_match_definitions() {
        let definitions = tool_definitions();
        let names: Vec<&str> = definitions
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, tool_names());
    }

    #[test]
    fn every_tool_comes_from_the_command_registry() {
        for tool in tool_definitions() {
            let name = tool["name"].as_str().unwrap();
            let meta = strandcut_core::registry::command_for_mcp_tool(name)
                .unwrap_or_else(|| panic!("{name} has no registry row"));
            assert_eq!(tool["title"].as_str().unwrap(), meta.label_en, "{name}");
            assert!(
                tool["description"]
                    .as_str()
                    .unwrap()
                    .starts_with(meta.description_en),
                "{name} description must start with the registry summary"
            );
        }
        // And every registry MCP row is a real tool.
        let names = tool_names();
        for meta in strandcut_core::registry::COMMANDS {
            if let Some(tool) = meta.mcp_tool {
                assert!(names.contains(&tool), "registry tool {tool} not exposed");
            }
        }
    }

    #[test]
    fn every_tool_has_valid_schema_shape() {
        for tool in tool_definitions() {
            let name = tool["name"].as_str().unwrap();
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{name}"
            );
            assert!(tool["description"].as_str().unwrap().len() > 30, "{name}");
            let schema = &tool["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}");
            assert_eq!(schema["additionalProperties"], false, "{name}");
            let properties = schema["properties"].as_object().unwrap();
            for required in schema["required"].as_array().unwrap() {
                assert!(
                    properties.contains_key(required.as_str().unwrap()),
                    "{name} required {} not in properties",
                    required
                );
            }
            for (key, prop) in properties {
                assert!(prop.get("type").is_some(), "{name}.{key} has no type");
            }
        }
    }
}

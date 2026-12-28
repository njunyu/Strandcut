//! Shared harness for the MCP coverage integration tests:
//! a tiny JSON-RPC client driving `Server::handle_line`
//! exactly as a legacy MCP client would, plus synthetic
//! media fixtures generated with ffmpeg (testsrc + sine).
//! Tests that need media skip themselves when ffmpeg is
//! unavailable, mirroring the other crates' convention.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use serde_json::{json, Value};
use strandcut_mcp::Server;

/// One MCP session over `handle_line`, legacy handshake
/// already completed.
pub struct Client {
    pub server: Server,
    next_id: i64,
    pending: VecDeque<String>,
}

impl Client {
    pub fn new() -> Self {
        let mut client = Client {
            server: Server::new(),
            next_id: 1,
            pending: VecDeque::new(),
        };
        let out = client.raw(
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"coverage","version":"0"}}}"#,
        );
        assert_eq!(out.len(), 1, "initialize answered once: {out:?}");
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-11-25");
        let out = client.raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert!(out.is_empty(), "notification is silent: {out:?}");
        client
    }

    /// Send one raw line, return every emitted message.
    pub fn raw(&mut self, line: &str) -> Vec<Value> {
        let mut out = Vec::new();
        self.server.handle_line(
            line,
            &mut |message| out.push(message),
            None,
            &mut self.pending,
        );
        out
    }

    /// Send one request object, return the single response.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let out = self.raw(&line);
        assert_eq!(out.len(), 1, "{method} answered once: {out:?}");
        assert_eq!(out[0]["id"], id, "{method} response id");
        out.into_iter().next().unwrap()
    }

    /// Full tools/call response (result or protocol error).
    pub fn call_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    /// Successful tool call: returns structuredContent.
    pub fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.call_raw(name, arguments);
        assert!(
            response.get("error").is_none(),
            "{name} protocol error: {response}"
        );
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{name} tool error: {result}");
        // The text content mirrors the structured content.
        let text = result["content"][0]["text"].as_str().unwrap();
        let reparsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            &reparsed, &result["structuredContent"],
            "{name} text mirror"
        );
        result["structuredContent"].clone()
    }

    /// Failed tool call, either flavour: returns
    /// (protocol error code if any, message).
    pub fn call_err(&mut self, name: &str, arguments: Value) -> (Option<i64>, String) {
        let response = self.call_raw(name, arguments);
        if let Some(error) = response.get("error") {
            return (
                error["code"].as_i64(),
                error["message"].as_str().unwrap_or_default().to_string(),
            );
        }
        let result = &response["result"];
        assert_eq!(result["isError"], true, "{name} should fail: {result}");
        let message = result["structuredContent"]["error"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            result["content"][0]["text"].as_str().unwrap_or_default(),
            message,
            "{name} error text mirror"
        );
        (None, message)
    }

    /// Tool-level failure (isError), message contains `needle`.
    pub fn expect_tool_err(&mut self, name: &str, arguments: Value, needle: &str) -> String {
        let (code, message) = self.call_err(name, arguments);
        assert_eq!(
            code, None,
            "{name} should be a tool error, got {code:?}: {message}"
        );
        assert!(
            message.contains(needle),
            "{name} error should contain {needle:?}: {message}"
        );
        message
    }

    /// Protocol-level failure (-32602), message contains `needle`.
    pub fn expect_invalid(&mut self, name: &str, arguments: Value, needle: &str) -> String {
        let (code, message) = self.call_err(name, arguments);
        assert_eq!(code, Some(-32602), "{name} should be -32602: {message}");
        assert!(
            message.contains(needle),
            "{name} error should contain {needle:?}: {message}"
        );
        message
    }

    pub fn new_project(&mut self, name: &str) -> Value {
        self.call(
            "project_new",
            json!({ "name": name, "discard_changes": true }),
        )
    }

    pub fn snapshot(&mut self) -> Value {
        self.call("timeline_snapshot", json!({}))
    }

    pub fn info(&mut self) -> Value {
        self.call("project_info", json!({}))
    }
}

/// All clips in a snapshot, flattened across tracks.
pub fn all_clips(snapshot: &Value) -> Vec<Value> {
    snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|track| track["clips"].as_array().unwrap().iter().cloned())
        .collect()
}

pub fn clip_by_id(snapshot: &Value, clip_id: u64) -> Value {
    all_clips(snapshot)
        .into_iter()
        .find(|clip| clip["clip_id"].as_u64() == Some(clip_id))
        .unwrap_or_else(|| panic!("clip {clip_id} in snapshot {snapshot}"))
}

pub fn track_by_name<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|track| track["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("track {name} in snapshot {snapshot}"))
}

pub fn assert_approx(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 0.05,
        "{what}: expected ~{expected}, got {actual}"
    );
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fresh empty temp directory, unique per call.
pub fn temp_dir(tag: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "strandcut-mcp-coverage-{}-{tag}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub struct Media {
    pub dir: PathBuf,
    /// 4s 320x240@10 testsrc video with a 440Hz sine track.
    pub video: PathBuf,
    /// 3s 880Hz sine WAV.
    pub audio: PathBuf,
    /// 320x240 red PNG.
    pub image: PathBuf,
}

fn ffmpeg_ok(args: &[&str]) -> bool {
    std::process::Command::new("ffmpeg")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Synthetic media, generated once per test binary.
/// `None` when ffmpeg (or libx264) is unavailable.
pub fn media() -> Option<&'static Media> {
    static MEDIA: OnceLock<Option<Media>> = OnceLock::new();
    MEDIA
        .get_or_init(|| {
            let dir = temp_dir("media");
            let video = dir.join("clip.mp4");
            let audio = dir.join("tone.wav");
            let image = dir.join("still.png");
            let video_ok = ffmpeg_ok(&[
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=320x240:rate=10:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=4",
                "-shortest",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                video.to_str().unwrap(),
            ]);
            let audio_ok = ffmpeg_ok(&[
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:duration=3",
                "-c:a",
                "pcm_s16le",
                audio.to_str().unwrap(),
            ]);
            let image_ok = ffmpeg_ok(&[
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:size=320x240",
                "-frames:v",
                "1",
                image.to_str().unwrap(),
            ]);
            if video_ok && audio_ok && image_ok {
                Some(Media {
                    dir,
                    video,
                    audio,
                    image,
                })
            } else {
                eprintln!("skipping media tests: ffmpeg fixtures unavailable");
                None
            }
        })
        .as_ref()
}

pub fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

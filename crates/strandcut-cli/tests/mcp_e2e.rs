//! End-to-end MCP test: spawn `strandcut mcp` as a
//! subprocess and drive it with a scripted JSON-RPC
//! client over stdio — legacy initialize handshake, then
//! project/media/timeline edits, export, save, reopen in
//! a fresh server (modern 2026-07-28 metadata), plus the
//! error paths (missing media file, export overwrite
//! policy). Needs ffmpeg/ffprobe on PATH (same assumption
//! as the export tests); skips cleanly without them.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    notifications: Vec<Value>,
}

impl Client {
    fn spawn(args: &[&str]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_strandcut"))
            .arg("mcp")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn strandcut mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            stdout,
            next_id: 0,
            notifications: Vec::new(),
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Send a request, return its response; notifications
    /// seen on the way are collected.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }));
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).unwrap();
            assert!(read > 0, "server closed stdout waiting for {method}");
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("non-JSON on stdout: {line:?} ({e})"));
            if message.get("method").is_some() {
                self.notifications.push(message);
                continue;
            }
            assert_eq!(message["id"], id, "response id mismatch: {message}");
            return message;
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    /// tools/call expecting success; returns structuredContent.
    fn call_ok(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.call(name, arguments);
        assert!(
            response.get("error").is_none(),
            "{name} protocol error: {response}"
        );
        let result = &response["result"];
        assert_eq!(result["isError"], false, "{name} failed: {result}");
        result["structuredContent"].clone()
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "server exit status {status}");
    }
}

fn have(program: &str) -> bool {
    Command::new(program)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn probe_duration_secs(path: &Path) -> f64 {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "ffprobe failed on {path:?}");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("ffprobe duration")
}

#[test]
fn mcp_end_to_end_edit_export_reopen() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("skipping: ffmpeg/ffprobe not on PATH");
        return;
    }
    let dir: PathBuf =
        std::env::temp_dir().join(format!("strandcut-mcp-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Synthetic 4s clip with audio.
    let media = dir.join("clip.mp4");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=30:duration=4",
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
        ])
        .arg(&media)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg fixture generation failed");

    let mut client = Client::spawn(&[]);
    // Legacy handshake.
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "mcp-e2e", "version": "0" },
        }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init["result"]["serverInfo"]["name"], "strandcut");
    client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let list = client.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.len() >= 30, "tool count {}", tools.len());
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
    }

    client.call_ok("project_new", json!({ "name": "MCP E2E" }));
    client.call_ok(
        "timeline_set_canvas",
        json!({ "width": 320, "height": 240, "fps": 30 }),
    );

    // Error path: importing a nonexistent file is an
    // isError result with an actionable message.
    let missing = client.call(
        "media_import",
        json!({ "path": dir.join("nope.mp4").to_string_lossy() }),
    );
    assert_eq!(missing["result"]["isError"], true);
    assert!(missing["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("does not exist"));

    let imported = client.call_ok("media_import", json!({ "path": media.to_string_lossy() }));
    let clip_id = imported["clip"]["clip_id"].as_u64().unwrap();
    assert!((imported["media"]["duration_secs"].as_f64().unwrap() - 4.0).abs() < 0.2);

    let title = client.call_ok(
        "title_add",
        json!({ "text": "Hello MCP", "start_secs": 0.5, "duration_secs": 2.0 }),
    );
    assert_eq!(title["kind"], "title");

    let split = client.call_ok("clip_split", json!({ "clip_id": clip_id, "at_secs": 2.0 }));
    assert_eq!(split["left"]["duration_secs"], 2.0);
    assert_eq!(split["right"]["start_secs"], 2.0);

    let snapshot = client.call_ok("timeline_snapshot", json!({}));
    let clip_count: usize = snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["clips"].as_array().unwrap().len())
        .sum();
    assert_eq!(clip_count, 3, "title + two halves: {snapshot}");
    assert!((snapshot["duration_secs"].as_f64().unwrap() - 4.0).abs() < 0.01);

    // Export with a progress token; expect progress
    // notifications and a real MP4 of ~4s.
    let output = dir.join("out.mp4");
    client.notifications.clear();
    let exported = client.request(
        "tools/call",
        json!({
            "name": "export_video",
            "arguments": { "path": output.to_string_lossy() },
            "_meta": { "progressToken": "export-1" },
        }),
    );
    assert_eq!(exported["result"]["isError"], false, "{exported}");
    assert_eq!(exported["result"]["structuredContent"]["width"], 320);
    assert!(
        client
            .notifications
            .iter()
            .any(|n| n["method"] == "notifications/progress"
                && n["params"]["progressToken"] == "export-1"),
        "expected progress notifications, got {:?}",
        client.notifications
    );
    let duration = probe_duration_secs(&output);
    assert!((duration - 4.0).abs() < 0.3, "export duration {duration}");

    // Overwrite policy: refused without the flag, allowed
    // with it.
    let refused = client.call("export_video", json!({ "path": output.to_string_lossy() }));
    assert_eq!(refused["result"]["isError"], true);
    assert!(refused["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("overwrite: true"));
    client.call_ok(
        "export_video",
        json!({ "path": output.to_string_lossy(), "overwrite": true }),
    );

    // Undo/redo through the history tools.
    let info = client.call_ok("project_info", json!({}));
    assert_eq!(info["dirty"], true);
    assert_eq!(info["can_undo"], true);
    client.call_ok("history_undo", json!({})); // undo split
    let snapshot = client.call_ok("timeline_snapshot", json!({}));
    let clip_count: usize = snapshot["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["clips"].as_array().unwrap().len())
        .sum();
    assert_eq!(clip_count, 2);
    client.call_ok("history_redo", json!({}));

    // Save, then verify dirty clears.
    let project_path = dir.join("demo.strandcut.json");
    client.call_ok(
        "project_save",
        json!({ "path": project_path.to_string_lossy() }),
    );
    let info = client.call_ok("project_info", json!({}));
    assert_eq!(info["dirty"], false);
    assert_eq!(info["path"], project_path.to_string_lossy().as_ref());

    // AI status is queryable without any model present.
    let ai = client.call_ok("ai_models_status", json!({}));
    assert!(ai["models"].as_array().unwrap().len() >= 6);
    assert!(ai["note"].as_str().unwrap().contains("never download"));

    client.shutdown();

    // Reopen in a fresh server via the launch argument,
    // speaking the modern protocol (no handshake).
    let mut client = Client::spawn(&[project_path.to_string_lossy().as_ref()]);
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "mcp-e2e", "version": "0" },
    });
    let discover = client.request("server/discover", json!({ "_meta": meta }));
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(discover["result"]["supportedVersions"][0], "2026-07-28");
    let info = client.request(
        "tools/call",
        json!({
            "name": "project_info",
            "arguments": {},
            "_meta": meta,
        }),
    );
    assert_eq!(info["result"]["resultType"], "complete");
    let info = &info["result"]["structuredContent"];
    assert_eq!(info["name"], "MCP E2E");
    assert_eq!(info["dirty"], false);
    assert_eq!(info["timeline"]["clip_count"], 3);
    let snapshot = client.call_ok("timeline_snapshot", json!({}));
    // Modern-era server also accepts legacy-shaped calls
    // after metadata was seen? No: era is modern, but a
    // request without _meta after discover is treated as
    // legacy-shaped and still served (documented leniency).
    assert_eq!(snapshot["tracks"].as_array().unwrap().len(), 2);
    client.shutdown();

    let _ = std::fs::remove_dir_all(&dir);
}

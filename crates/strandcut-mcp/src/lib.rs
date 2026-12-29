//! Strandcut MCP (Model Context Protocol) server.
//!
//! Transports: stdio (newline-delimited JSON-RPC 2.0;
//! stdout carries protocol messages only, diagnostics go
//! to stderr) and HTTP ([`http`], loopback-only POST /mcp
//! with bearer-token auth, embedded by the GUI's
//! Settings > Automation page). Both drive the same
//! [`Server`] session type.
//!
//! Protocol eras: this server is dual-era. Modern clients
//! (revision 2026-07-28) send per-request metadata in
//! `params._meta` and no handshake; legacy clients
//! (2025-11-25 and earlier) open with `initialize` +
//! `notifications/initialized`. `server/discover` is
//! answered in both cases so clients can probe. See
//! docs/mcp.md for the full contract and the rationale
//! for a hand-written thin layer instead of an SDK.
//!
//! Session: one project per server process, requests are
//! processed serially (the editor state is a single
//! mutable session). While a long tool call runs, incoming
//! lines are queued; `notifications/cancelled` for the
//! running request is picked up at progress checkpoints
//! and turns into cooperative cancellation.

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

mod ai;
pub mod http;
mod state;
mod tools;

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::mpsc::Receiver;

use serde_json::{json, Map, Value};

pub use state::McpState;

/// Latest (modern) protocol revision implemented.
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
/// Legacy revisions accepted via the initialize handshake,
/// newest first.
pub const LEGACY_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

const INSTRUCTIONS: &str = "Strandcut video editor. One project per server process. \
Start with project_new or project_open, import media with media_import, inspect with \
timeline_snapshot (stable clip_id/track_id values), edit with clip_*/title_*/subtitle_* \
tools (all undoable via history_undo), then export_video. Check project_info.dirty for \
unsaved changes; project_save persists. AI tools need models downloaded beforehand \
(ai_models_status); this server never downloads models. Times are seconds (float).";

/// Progress + cancellation channel handed to long-running
/// tools. `report` fraction is 0.0..=1.0 when known.
pub trait Progress {
    fn report(&mut self, fraction: Option<f64>, message: &str);
    fn cancelled(&mut self) -> bool;
}

/// A sink that drops progress (used in tests).
pub struct NullProgress;

impl Progress for NullProgress {
    fn report(&mut self, _fraction: Option<f64>, _message: &str) {}
    fn cancelled(&mut self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Era {
    /// Nothing seen yet.
    Undecided,
    /// Modern per-request metadata seen.
    Modern,
    /// Legacy initialize handshake completed (negotiated
    /// version kept for diagnostics).
    Legacy(String),
}

/// Transport context for one message: where outgoing
/// messages go, and (during a tool call) where queued
/// incoming lines accumulate.
struct Ctx<'a> {
    emit: &'a mut dyn FnMut(Value),
    input: Option<&'a Receiver<String>>,
    pending: &'a mut VecDeque<String>,
}

pub struct Server {
    state: McpState,
    era: Era,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

impl Server {
    pub fn new() -> Self {
        Server {
            state: McpState::new(),
            era: Era::Undecided,
        }
    }

    pub fn state_mut(&mut self) -> &mut McpState {
        &mut self.state
    }

    fn supported_versions() -> Vec<&'static str> {
        let mut versions = vec![MODERN_PROTOCOL_VERSION];
        versions.extend(LEGACY_PROTOCOL_VERSIONS);
        versions
    }

    fn server_info() -> Value {
        json!({
            "name": "strandcut",
            "title": "Strandcut",
            "version": env!("CARGO_PKG_VERSION"),
        })
    }

    fn capabilities() -> Value {
        json!({ "tools": { "listChanged": false } })
    }

    /// Handle one input line. Responses and notifications
    /// are passed to `emit` in order. Never panics on
    /// malformed input.
    pub fn handle_line(
        &mut self,
        line: &str,
        emit: &mut dyn FnMut(Value),
        input: Option<&Receiver<String>>,
        pending: &mut VecDeque<String>,
    ) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let mut ctx = Ctx {
            emit,
            input,
            pending,
        };
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                eprintln!("strandcut mcp: ignoring malformed JSON line: {error}");
                (ctx.emit)(error_response(
                    Value::Null,
                    -32700,
                    &format!("parse error: {error}"),
                    None,
                ));
                return;
            }
        };
        if message.is_array() {
            (ctx.emit)(error_response(
                Value::Null,
                -32600,
                "JSON-RPC batching is not supported by MCP",
                None,
            ));
            return;
        }
        let Some(object) = message.as_object() else {
            (ctx.emit)(error_response(
                Value::Null,
                -32600,
                "message must be a JSON object",
                None,
            ));
            return;
        };
        // A response to a request we never sent: ignore.
        if !object.contains_key("method") {
            if object.contains_key("result") || object.contains_key("error") {
                return;
            }
            (ctx.emit)(error_response(
                Value::Null,
                -32600,
                "message has no method",
                None,
            ));
            return;
        }
        let id = object.get("id").cloned();
        let is_notification = id.is_none();
        let id = id.unwrap_or(Value::Null);
        if !is_notification && !valid_id(&id) {
            (ctx.emit)(error_response(
                Value::Null,
                -32600,
                "request id must be a string or integer (not null)",
                None,
            ));
            return;
        }
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if !is_notification {
                (ctx.emit)(error_response(
                    id,
                    -32600,
                    "jsonrpc field must be \"2.0\"",
                    None,
                ));
            }
            return;
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            if !is_notification {
                (ctx.emit)(error_response(id, -32600, "method must be a string", None));
            }
            return;
        };
        let method = method.to_string();
        let params = object.get("params").cloned().unwrap_or(Value::Null);

        if is_notification {
            // Notifications never get a response. Unknown
            // ones (including notifications/cancelled for a
            // request that is not running) are ignored.
            return;
        }

        // Modern-era detection: per-request _meta.
        let meta = params
            .get("_meta")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let modern_version = meta
            .get(META_PROTOCOL_VERSION)
            .and_then(Value::as_str)
            .map(str::to_string);
        let modern = modern_version.is_some();
        if let Some(requested) = &modern_version {
            if requested != MODERN_PROTOCOL_VERSION {
                (ctx.emit)(error_response(
                    id,
                    -32022,
                    &format!("unsupported protocol version: {requested}"),
                    Some(json!({
                        "supported": Self::supported_versions(),
                        "requested": requested,
                    })),
                ));
                return;
            }
            if !meta.contains_key(META_CLIENT_CAPABILITIES) {
                (ctx.emit)(error_response(
                    id,
                    -32602,
                    &format!(
                        "missing required _meta field {META_CLIENT_CAPABILITIES} \
                         (protocol {MODERN_PROTOCOL_VERSION} requires per-request client capabilities)"
                    ),
                    None,
                ));
                return;
            }
            if self.era == Era::Undecided {
                self.era = Era::Modern;
            }
        }

        match method.as_str() {
            "server/discover" => {
                (ctx.emit)(result_response(
                    id,
                    json!({
                        "resultType": "complete",
                        "supportedVersions": Self::supported_versions(),
                        "capabilities": Self::capabilities(),
                        "instructions": INSTRUCTIONS,
                        "ttlMs": 3_600_000,
                        "cacheScope": "public",
                        "_meta": { META_SERVER_INFO: Self::server_info() },
                    }),
                ));
            }
            "initialize" => self.handle_initialize(id, &params, modern, &mut ctx),
            "ping" => {
                let mut result = Map::new();
                if modern {
                    result.insert("resultType".into(), json!("complete"));
                }
                (ctx.emit)(result_response(id, Value::Object(result)));
            }
            "tools/list" | "tools/call" => {
                if !modern && self.era == Era::Undecided {
                    (ctx.emit)(error_response(
                        id,
                        -32600,
                        "not initialized: send initialize (legacy clients) or include \
                         params._meta protocol metadata (2026-07-28 clients)",
                        None,
                    ));
                    return;
                }
                if method == "tools/list" {
                    let mut result = json!({ "tools": tools::tool_definitions() });
                    if modern {
                        result["resultType"] = json!("complete");
                        result["ttlMs"] = json!(3_600_000);
                        result["cacheScope"] = json!("public");
                    }
                    (ctx.emit)(result_response(id, result));
                } else {
                    self.handle_tools_call(id, &params, modern, &mut ctx);
                }
            }
            other => {
                (ctx.emit)(error_response(
                    id,
                    -32601,
                    &format!("method not found: {other}"),
                    None,
                ));
            }
        }
    }

    fn handle_initialize(&mut self, id: Value, params: &Value, modern: bool, ctx: &mut Ctx) {
        if modern || self.era == Era::Modern {
            (ctx.emit)(error_response(
                id,
                -32600,
                "initialize is a legacy handshake; this connection already uses \
                 protocol 2026-07-28 per-request metadata (use server/discover)",
                None,
            ));
            return;
        }
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let negotiated = if LEGACY_PROTOCOL_VERSIONS.contains(&requested) {
            requested.to_string()
        } else {
            // Answer with the latest legacy revision we
            // support; the client decides whether to proceed.
            LEGACY_PROTOCOL_VERSIONS[0].to_string()
        };
        self.era = Era::Legacy(negotiated.clone());
        (ctx.emit)(result_response(
            id,
            json!({
                "protocolVersion": negotiated,
                "capabilities": Self::capabilities(),
                "serverInfo": Self::server_info(),
                "instructions": INSTRUCTIONS,
            }),
        ));
    }

    fn handle_tools_call(&mut self, id: Value, params: &Value, modern: bool, ctx: &mut Ctx) {
        let Some(params) = params.as_object() else {
            (ctx.emit)(error_response(id, -32602, "params must be an object", None));
            return;
        };
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            (ctx.emit)(error_response(
                id,
                -32602,
                "params.name (tool name) is required",
                None,
            ));
            return;
        };
        let name = name.to_string();
        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
        if !arguments.is_object() {
            (ctx.emit)(error_response(
                id,
                -32602,
                "params.arguments must be an object",
                None,
            ));
            return;
        }
        let progress_token = params
            .get("_meta")
            .and_then(|meta| meta.get("progressToken"))
            .cloned()
            .filter(|token| token.is_string() || token.is_number());

        let mut sink = ProgressSink {
            token: progress_token,
            request_id: id.clone(),
            emit: ctx.emit,
            input: ctx.input,
            pending: ctx.pending,
            cancelled: false,
            last_reported: -1.0,
        };
        // A tool bug must not take the server down with the
        // session; report it as an internal error instead.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tools::call_tool(&mut self.state, &name, &arguments, &mut sink)
        }));
        drop(sink);
        match outcome {
            Ok(Ok(structured)) => {
                let text = serde_json::to_string_pretty(&structured)
                    .unwrap_or_else(|_| structured.to_string());
                let mut result = json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": structured,
                    "isError": false,
                });
                if modern {
                    result["resultType"] = json!("complete");
                }
                (ctx.emit)(result_response(id, result));
            }
            Ok(Err(tools::CallError::InvalidParams(message))) => {
                (ctx.emit)(error_response(id, -32602, &message, None));
            }
            Ok(Err(tools::CallError::Tool(message))) => {
                let mut result = json!({
                    "content": [{ "type": "text", "text": message }],
                    "structuredContent": { "error": message },
                    "isError": true,
                });
                if modern {
                    result["resultType"] = json!("complete");
                }
                (ctx.emit)(result_response(id, result));
            }
            Err(_) => {
                eprintln!("strandcut mcp: tool '{name}' panicked; session kept");
                (ctx.emit)(error_response(
                    id,
                    -32603,
                    &format!("internal error in tool '{name}' (see server stderr)"),
                    None,
                ));
            }
        }
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()
}

fn result_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// Progress sink for one tools/call: forwards progress
/// notifications (when the client supplied a token) and
/// polls the input queue for this request's cancellation.
struct ProgressSink<'a> {
    token: Option<Value>,
    request_id: Value,
    emit: &'a mut dyn FnMut(Value),
    input: Option<&'a Receiver<String>>,
    pending: &'a mut VecDeque<String>,
    cancelled: bool,
    last_reported: f64,
}

impl Progress for ProgressSink<'_> {
    fn report(&mut self, fraction: Option<f64>, message: &str) {
        let Some(token) = &self.token else {
            return;
        };
        let fraction = fraction.unwrap_or(0.0).clamp(0.0, 1.0);
        // Progress must increase monotonically; also avoid
        // flooding the client with per-frame updates.
        if fraction < self.last_reported || (fraction - self.last_reported < 0.01 && fraction < 1.0)
        {
            return;
        }
        self.last_reported = fraction;
        (self.emit)(json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": fraction,
                "total": 1.0,
                "message": message,
            },
        }));
    }

    fn cancelled(&mut self) -> bool {
        if self.cancelled {
            return true;
        }
        let Some(input) = self.input else {
            return false;
        };
        loop {
            match input.try_recv() {
                Ok(line) => {
                    if is_cancellation_for(&line, &self.request_id) {
                        self.cancelled = true;
                    } else {
                        self.pending.push_back(line);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // Client went away: stop long work.
                    self.cancelled = true;
                    break;
                }
            }
        }
        self.cancelled
    }
}

fn is_cancellation_for(line: &str, request_id: &Value) -> bool {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return false;
    };
    message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
        && message
            .get("params")
            .and_then(|params| params.get("requestId"))
            == Some(request_id)
}

/// Run the stdio server until stdin EOF. When
/// `initial_project` is given it is opened before the
/// first message; a failure there is fatal (stderr +
/// error return) so the client sees the process die
/// rather than a half-open session.
pub fn serve_stdio(initial_project: Option<&Path>) -> Result<(), String> {
    let mut server = Server::new();
    if let Some(path) = initial_project {
        server.state.project_open(path, true)?;
        eprintln!("strandcut mcp: opened {}", path.display());
    }
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        while let Some(Ok(line)) = lines.next() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let stdout = std::io::stdout();
    let mut writer = std::io::BufWriter::new(stdout.lock());
    let mut broken_pipe = false;
    let mut pending: VecDeque<String> = VecDeque::new();
    eprintln!(
        "strandcut mcp: serving on stdio (protocol {MODERN_PROTOCOL_VERSION} + legacy {})",
        LEGACY_PROTOCOL_VERSIONS.join(", ")
    );
    loop {
        let line = match pending.pop_front() {
            Some(line) => line,
            None => match receiver.recv() {
                Ok(line) => line,
                Err(_) => break, // stdin EOF
            },
        };
        {
            let mut emit = |message: Value| {
                if broken_pipe {
                    return;
                }
                let text = message.to_string();
                if writeln!(writer, "{text}").is_err() || writer.flush().is_err() {
                    broken_pipe = true;
                }
            };
            server.handle_line(&line, &mut emit, Some(&receiver), &mut pending);
        }
        if broken_pipe {
            eprintln!("strandcut mcp: stdout closed, exiting");
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(server: &mut Server, lines: &[&str]) -> Vec<Value> {
        let mut out = Vec::new();
        let mut pending = VecDeque::new();
        for line in lines {
            server.handle_line(line, &mut |message| out.push(message), None, &mut pending);
        }
        out
    }

    fn modern_meta() -> String {
        format!(
            r#"{{"{META_PROTOCOL_VERSION}":"{MODERN_PROTOCOL_VERSION}","{META_CLIENT_CAPABILITIES}":{{}},"progressToken":"p1"}}"#
        )
    }

    #[test]
    fn modern_discover_and_tools_list() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                &format!(
                    r#"{{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{{"_meta":{}}}}}"#,
                    modern_meta()
                ),
                &format!(
                    r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{"_meta":{}}}}}"#,
                    modern_meta()
                ),
            ],
        );
        assert_eq!(out.len(), 2);
        let discover = &out[0]["result"];
        assert_eq!(discover["resultType"], "complete");
        assert_eq!(discover["supportedVersions"][0], MODERN_PROTOCOL_VERSION);
        assert_eq!(discover["_meta"][META_SERVER_INFO]["name"], "strandcut");
        let tools = out[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), tools::tool_names().len());
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
        assert_eq!(out[1]["result"]["resultType"], "complete");
    }

    #[test]
    fn modern_unsupported_version_and_missing_capabilities() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2099-01-01","io.modelcontextprotocol/clientCapabilities":{}}}}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
            ],
        );
        assert_eq!(out[0]["error"]["code"], -32022);
        assert_eq!(out[0]["error"]["data"]["requested"], "2099-01-01");
        assert!(out[0]["error"]["data"]["supported"]
            .as_array()
            .unwrap()
            .contains(&json!(MODERN_PROTOCOL_VERSION)));
        assert_eq!(out[1]["error"]["code"], -32602);
    }

    #[test]
    fn legacy_handshake_then_tools() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            ],
        );
        assert_eq!(out.len(), 3, "notification must not be answered");
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(out[0]["result"]["serverInfo"]["name"], "strandcut");
        assert_eq!(out[1]["result"], json!({}));
        assert!(out[2]["result"]["tools"].is_array());
        assert!(out[2]["result"].get("resultType").is_none());
    }

    #[test]
    fn legacy_unknown_version_answers_latest_legacy() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
            ],
        );
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-11-25");
    }

    #[test]
    fn malformed_unknown_and_uninitialized() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                "this is not json",
                r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"no/such"}"#,
                r#"{"jsonrpc":"2.0","method":"notifications/unknown"}"#,
                r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
                "",
            ],
        );
        assert_eq!(out.len(), 5);
        assert_eq!(out[0]["error"]["code"], -32700);
        assert_eq!(out[0]["id"], Value::Null);
        assert_eq!(out[1]["error"]["code"], -32600);
        assert_eq!(out[2]["error"]["code"], -32600);
        assert_eq!(out[3]["error"]["code"], -32601);
        assert_eq!(out[4]["error"]["code"], -32600);
    }

    #[test]
    fn tool_call_error_semantics() {
        let mut server = Server::new();
        let out = run(
            &mut server,
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
                // Unknown tool: protocol error.
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
                // Missing argument: protocol error.
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"media_import","arguments":{}}}"#,
                // Unknown argument key: protocol error.
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"project_info","arguments":{"bogus":1}}}"#,
                // Tool ran and failed (no project open): isError.
                r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"project_info","arguments":{}}}"#,
                // Happy path.
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"project_new","arguments":{"name":"Demo"}}}"#,
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"project_info","arguments":{}}}"#,
            ],
        );
        assert_eq!(out[1]["error"]["code"], -32602);
        assert_eq!(out[2]["error"]["code"], -32602);
        assert_eq!(out[3]["error"]["code"], -32602);
        assert_eq!(out[4]["result"]["isError"], true);
        assert!(out[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("project_new"));
        assert_eq!(out[5]["result"]["isError"], false);
        assert_eq!(out[6]["result"]["structuredContent"]["name"], "Demo");
        assert_eq!(out[6]["result"]["structuredContent"]["dirty"], false);
    }

    #[test]
    fn null_progress_drops_reports() {
        let mut progress = NullProgress;
        progress.report(Some(0.5), "working");
        progress.report(None, "working");
        assert!(!progress.cancelled());
    }

    #[test]
    fn progress_sink_filters_non_monotonic_reports() {
        let mut emitted = Vec::new();
        let mut pending = VecDeque::new();
        {
            let mut sink = ProgressSink {
                token: Some(json!("tok")),
                request_id: json!(7),
                emit: &mut |message| emitted.push(message),
                input: None,
                pending: &mut pending,
                cancelled: false,
                last_reported: -1.0,
            };
            sink.report(Some(0.5), "half");
            sink.report(Some(0.4), "backwards");
            sink.report(Some(0.505), "barely moved");
            sink.report(Some(0.5), "duplicate");
            sink.report(Some(1.0), "done");
            assert!(!sink.cancelled());
        }
        let fractions: Vec<f64> = emitted
            .iter()
            .map(|message| message["params"]["progress"].as_f64().unwrap())
            .collect();
        assert_eq!(fractions, [0.5, 1.0]);
        assert!(emitted
            .iter()
            .all(|message| message["method"] == "notifications/progress"));
    }

    #[test]
    fn progress_sink_cancellation_drains_queue() {
        let (sender, receiver) = std::sync::mpsc::channel::<String>();
        // Malformed lines and other requests' cancellations
        // are queued for the main loop, not swallowed.
        sender.send("this is not json".to_string()).unwrap();
        sender
            .send(
                r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":8}}"#
                    .to_string(),
            )
            .unwrap();
        sender
            .send(
                r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#
                    .to_string(),
            )
            .unwrap();
        drop(sender);
        let mut pending = VecDeque::new();
        let mut sink = ProgressSink {
            token: None,
            request_id: json!(7),
            emit: &mut |_| panic!("no progress token, no emission"),
            input: Some(&receiver),
            pending: &mut pending,
            cancelled: false,
            last_reported: -1.0,
        };
        assert!(sink.cancelled());
        // Once cancelled, later polls short-circuit.
        assert!(sink.cancelled());
        drop(sink);
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0], "this is not json");
        assert!(pending[1].contains("\"requestId\":8"));
    }

    #[test]
    fn cancellation_matching_is_exact() {
        assert!(!is_cancellation_for("not json", &json!(7)));
        assert!(!is_cancellation_for(
            r#"{"jsonrpc":"2.0","method":"ping","id":7}"#,
            &json!(7)
        ));
        assert!(!is_cancellation_for(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"7"}}"#,
            &json!(7)
        ));
        assert!(is_cancellation_for(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#,
            &json!(7)
        ));
    }
}

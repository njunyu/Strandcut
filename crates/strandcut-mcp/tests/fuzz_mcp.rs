//! Fuzz harness for the MCP JSON-RPC entry point
//! (`Server::handle_line`): mutated request lines must never
//! panic, and every emitted message must be a well-formed
//! JSON-RPC 2.0 object (response with exactly one of
//! result/error, or a progress notification). Silence is the
//! correct answer for notifications and for responses to
//! requests we never sent.
//!
//! Deterministic mutation with fixed seeds, no new dependencies
//! (see docs/quality.md). Iteration count:
//! `STRANDCUT_FUZZ_ITERS` env var, default 2000.
//!
//! Seed requests only use side-effect-free tools
//! (project_new / project_info / timeline_snapshot /
//! history_undo): a mutated line must never be able to reach a
//! tool that touches the filesystem, so no seed carries a path
//! and the token pool contains no tool names.

// Test-only exemption: unix-only tests leave helpers/imports/variables
// unused on Windows; this does not mask production code warnings.
#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::collections::VecDeque;

use serde_json::Value;
use strandcut_mcp::{Server, MODERN_PROTOCOL_VERSION};

/// xorshift64* — same generator as strandcut-core's test common
/// module (duplicated: test helpers are not shared across crates).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15 | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn mutate(rng: &mut Rng, seed: &[u8], tokens: &[&[u8]]) -> Vec<u8> {
    const INTERESTING: &[u8] = b"{}[]\",:0123456789.eE+-truefalsn\\/ \n\t\x00\xff";
    let mut data = seed.to_vec();
    for _ in 0..=rng.below(4) {
        if data.is_empty() {
            data.extend_from_slice(rng.pick(tokens));
            continue;
        }
        match rng.below(7) {
            0 => {
                let pos = rng.below(data.len());
                data[pos] ^= 1u8 << rng.below(8);
            }
            1 => {
                let pos = rng.below(data.len());
                data[pos] = *rng.pick(INTERESTING);
            }
            2 => {
                let keep = rng.below(data.len());
                data.truncate(keep);
            }
            3 => {
                let pos = rng.below(data.len() + 1);
                let token = *rng.pick(tokens);
                data.splice(pos..pos, token.iter().copied());
            }
            4 => {
                let pos = rng.below(data.len() + 1);
                let count = 1 + rng.below(16);
                let bytes: Vec<u8> = (0..count).map(|_| rng.next_u64() as u8).collect();
                data.splice(pos..pos, bytes);
            }
            5 => {
                let start = rng.below(data.len());
                let end = (start + 1 + rng.below(32)).min(data.len());
                data.drain(start..end);
            }
            _ => {
                let start = rng.below(data.len());
                let end = (start + 1 + rng.below(64)).min(data.len());
                let slice: Vec<u8> = data[start..end].to_vec();
                let pos = rng.below(data.len() + 1);
                data.splice(pos..pos, slice);
            }
        }
        if data.len() > 16_384 {
            data.truncate(16_384);
        }
    }
    data
}

fn fuzz_iterations() -> usize {
    std::env::var("STRANDCUT_FUZZ_ITERS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(2000)
}

fn seed_lines() -> Vec<String> {
    let modern_meta = format!(
        r#"{{"io.modelcontextprotocol/protocolVersion":"{MODERN_PROTOCOL_VERSION}","io.modelcontextprotocol/clientCapabilities":{{}},"progressToken":"p1"}}"#
    );
    vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fuzz","version":"0"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list"}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"server/discover","params":{{"_meta":{modern_meta}}}}}"#
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"project_new","arguments":{{"name":"Fuzz 项目"}},"_meta":{modern_meta}}}}}"#
        ),
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"project_info","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"timeline_snapshot","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"history_undo","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"title_add","arguments":{"text":"你好","start_secs":0.0,"duration_secs":2.0}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"clip_set_opacity","arguments":{"clip_id":3,"opacity":0.5}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"title_add","arguments":{"text":"极端","start_secs":1e9,"duration_secs":1e-9}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"clip_set_opacity","arguments":{"clip_id":18446744073709551615,"opacity":1e2}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":9,"result":{"unexpected":true}}"#.to_string(),
    ]
}

const TOKENS: &[&[u8]] = &[
    b"null",
    b"{}",
    b"[]",
    b"\"method\":\"ping\",",
    b"\"id\":null,",
    b"\"id\":1e999,",
    b"\"jsonrpc\":\"1.0\",",
    b"\"params\":[],",
    b"\"arguments\":null,",
    b"[[[[[[[[[[",
    b"\\u00",
    b"99999999999999999999999999",
    b"\x00",
    "协议🎬".as_bytes(),
];

fn assert_well_formed(message: &Value, context: &str) {
    // Must serialize to valid JSON and parse back identically.
    let text = serde_json::to_string(message).expect("emitted message serializes");
    let reparsed: Value = serde_json::from_str(&text).expect("emitted message is valid JSON");
    assert_eq!(
        &reparsed, message,
        "{context}: JSON round-trip changed message"
    );

    let object = message
        .as_object()
        .unwrap_or_else(|| panic!("{context}: emitted message is not an object: {message}"));
    assert_eq!(
        object.get("jsonrpc").and_then(Value::as_str),
        Some("2.0"),
        "{context}: missing jsonrpc 2.0 in {message}"
    );
    if object.contains_key("method") {
        // Only progress notifications may be emitted unsolicited.
        assert_eq!(
            object["method"].as_str(),
            Some("notifications/progress"),
            "{context}: unexpected notification {message}"
        );
        return;
    }
    assert!(
        object.contains_key("id"),
        "{context}: response without id: {message}"
    );
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    assert!(
        has_result ^ has_error,
        "{context}: response must carry exactly one of result/error: {message}"
    );
    if has_error {
        let code = object["error"]["code"]
            .as_i64()
            .unwrap_or_else(|| panic!("{context}: error without integer code: {message}"));
        // -32603 is emitted only when a tool panicked and was
        // caught; in this harness that is a fuzz finding, not a
        // legitimate answer, so it must fail the test loudly
        // instead of hiding behind catch_unwind.
        assert_ne!(
            code, -32603,
            "{context}: tool panicked (internal error) for input above"
        );
    }
}

#[test]
fn fuzz_mcp_handle_line_never_panic() {
    let iterations = fuzz_iterations();
    let seeds = seed_lines();
    let mut rng = Rng::new(0x5EED_0010);
    // One long-lived server: era negotiation and session state
    // evolve across mutated lines, as on a real connection.
    // A fresh server is swapped in periodically so the
    // uninitialized paths keep being exercised too.
    let mut server = Server::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut responses = 0usize;
    let mut silent = 0usize;

    for iteration in 0..iterations {
        if iteration % 500 == 499 {
            server = Server::new();
            pending.clear();
        }
        let seed = rng.pick(&seeds).clone();
        let line = if iteration % 16 == 15 {
            // Pure random bytes through lossy UTF-8, like a
            // garbled transport line.
            let bytes: Vec<u8> = (0..rng.below(256)).map(|_| rng.next_u64() as u8).collect();
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            let mutated = mutate(&mut rng, seed.as_bytes(), TOKENS);
            String::from_utf8_lossy(&mutated).into_owned()
        };
        let mut emitted = Vec::new();
        server.handle_line(
            &line,
            &mut |message| emitted.push(message),
            None,
            &mut pending,
        );
        if emitted.is_empty() {
            silent += 1;
        }
        for message in &emitted {
            assert_well_formed(message, &format!("iteration {iteration}, input {line:?}"));
            responses += 1;
        }
    }
    // Sanity: the campaign must actually produce both answers
    // and silences, otherwise the seeds/mutations are broken.
    assert!(
        responses > 0,
        "no responses emitted in {iterations} iterations"
    );
    assert!(silent > 0, "no silent inputs in {iterations} iterations");
}

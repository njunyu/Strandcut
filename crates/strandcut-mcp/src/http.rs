//! HTTP transport for the MCP server (settings plan
//! batch 3): a hand-written minimal HTTP/1.1 listener on
//! `std::net::TcpListener`, no new dependencies (same
//! rationale as the hand-written protocol layer).
//!
//! Contract (docs/mcp.md has the user-facing version):
//! - Binds `127.0.0.1` only; the address is not
//!   configurable. Default port [`DEFAULT_PORT`].
//! - Only `POST /mcp` with `Content-Length` and
//!   `Content-Type: application/json`. One JSON-RPC
//!   message per request; the response is the single
//!   JSON-RPC response (`202` with no body for
//!   notifications). No SSE stream: `GET /mcp` is `405`,
//!   and progress notifications are dropped in this
//!   transport (only the final response is returned).
//! - Every request must carry
//!   `Authorization: Bearer <token>`; missing or wrong
//!   tokens get `401`. The token is compared in constant
//!   time and can be rotated live ([`HttpServer::set_token`],
//!   the old token stops working immediately).
//! - DNS-rebinding / CSRF defence: the `Host` header must
//!   be `127.0.0.1` or `localhost` (with the bound port
//!   when a port is present), and any non-empty `Origin`
//!   header is rejected — browsers always send `Origin`
//!   on POST fetches, non-browser MCP clients do not.
//! - The tool surface and session semantics are exactly
//!   the stdio ones: one [`Server`] session, requests
//!   processed serially on a worker thread. A client that
//!   disconnects mid-request cancels the running tool at
//!   its next progress checkpoint (the same cooperative
//!   cancellation as `notifications/cancelled` on stdio).
//! - [`HttpServer::shutdown_listener`] stops accepting
//!   and cuts open connections (in-flight tools get the
//!   cancellation signal); [`HttpServer::stop`] also joins
//!   the worker. Dropping the server does both, so callers
//!   that must not block (the GUI) stop it on a thread.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::Server;

/// Default automation port (settings plan decision).
pub const DEFAULT_PORT: u16 = 7420;

/// Request-head cap: method line + headers. Real MCP
/// clients send well under 2 KiB.
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Request-body cap. Subtitle imports are the largest
/// plausible payload; 16 MiB is generous headroom.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Overall deadline for receiving head + body.
const READ_DEADLINE: Duration = Duration::from_secs(30);
/// Socket timeout slice; loops re-check the shutdown flag
/// between slices so stopping never waits on a socket.
const IO_SLICE: Duration = Duration::from_millis(250);

/// Generate a fresh access token: 32 bytes from the OS
/// random source, hex-encoded (64 chars). Never falls
/// back to a weaker source — failure is an error the
/// caller must surface.
pub fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    os_random_bytes(&mut bytes)?;
    Ok(hex_encode(&bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(unix)]
fn os_random_bytes(buf: &mut [u8]) -> Result<(), String> {
    use std::io::Read as _;
    let mut file =
        std::fs::File::open("/dev/urandom").map_err(|e| format!("open /dev/urandom: {e}"))?;
    file.read_exact(buf)
        .map_err(|e| format!("read /dev/urandom: {e}"))
}

#[cfg(windows)]
fn os_random_bytes(buf: &mut [u8]) -> Result<(), String> {
    // BCryptGenRandom with the system-preferred RNG,
    // declared by hand so no new dependency is needed.
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            algorithm: *mut core::ffi::c_void,
            buffer: *mut u8,
            len: u32,
            flags: u32,
        ) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    let status = unsafe {
        BCryptGenRandom(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("BCryptGenRandom failed: status {status:#x}"))
    }
}

#[cfg(not(any(unix, windows)))]
fn os_random_bytes(_buf: &mut [u8]) -> Result<(), String> {
    Err("no OS random source on this platform".to_string())
}

/// Constant-time token comparison. An empty expected
/// token never matches (a server must not run tokenless;
/// [`HttpServer::start`] rejects empty tokens too).
pub fn token_matches(provided: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();
    // Fold the length difference in and always scan the
    // full expected length, so timing leaks neither the
    // match position nor (beyond total time) the length.
    let mut diff = (provided.len() ^ expected.len()) as u32;
    for (index, byte) in expected.iter().enumerate() {
        let other = provided.get(index).copied().unwrap_or(0);
        diff |= u32::from(byte ^ other);
    }
    diff == 0
}

/// A rejected request: HTTP status + human-readable
/// reason (returned as a JSON-RPC error body).
#[derive(Debug, Clone, PartialEq, Eq)]
struct HttpReject {
    status: u16,
    message: String,
}

impl HttpReject {
    fn new(status: u16, message: impl Into<String>) -> Self {
        HttpReject {
            status,
            message: message.into(),
        }
    }
}

/// Parsed request head (request line + headers with
/// lower-cased names, values trimmed).
#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestHead {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl RequestHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Parse the head bytes (without the trailing blank line).
/// Pure and headless-tested; socket reading lives in
/// `read_head`.
fn parse_head(bytes: &[u8]) -> Result<RequestHead, HttpReject> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| HttpReject::new(400, "request head is not valid UTF-8"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (method, target, version) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(method), Some(target), Some(version), None)
            if !method.is_empty() && !target.is_empty() =>
        {
            (method, target, version)
        }
        _ => return Err(HttpReject::new(400, "malformed request line")),
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpReject::new(400, "unsupported HTTP version"));
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpReject::new(400, "malformed header line"));
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(HttpReject::new(400, "malformed header line"));
        }
        headers.push((name, value.trim().to_string()));
    }
    Ok(RequestHead {
        method: method.to_string(),
        target: target.to_string(),
        headers,
    })
}

/// Host-header check (DNS-rebinding defence): only
/// `127.0.0.1` / `localhost`, and a port, when present,
/// must be the bound port.
fn host_allowed(host: &str, bound_port: u16) -> bool {
    let host = host.trim();
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => match port.parse::<u16>() {
            Ok(port) => (name, Some(port)),
            Err(_) => return false,
        },
        None => (host, None),
    };
    if port.is_some_and(|port| port != bound_port) {
        return false;
    }
    name.eq_ignore_ascii_case("127.0.0.1") || name.eq_ignore_ascii_case("localhost")
}

/// Validate a parsed head against the transport contract.
/// On success returns the body length to read. Check order
/// is deliberate: routing, then the browser-attack surface
/// (Host/Origin), then authentication, then body framing —
/// an unauthenticated probe learns nothing about framing.
fn validate_head(
    head: &RequestHead,
    bound_port: u16,
    expected_token: &str,
) -> Result<usize, HttpReject> {
    if head.target != "/mcp" {
        return Err(HttpReject::new(
            404,
            "not found: POST /mcp is the only endpoint",
        ));
    }
    if head.method != "POST" {
        return Err(HttpReject::new(
            405,
            "method not allowed: POST /mcp only (no SSE stream)",
        ));
    }
    match head.header("host") {
        None => return Err(HttpReject::new(400, "missing Host header")),
        Some(host) if !host_allowed(host, bound_port) => {
            return Err(HttpReject::new(
                403,
                "forbidden Host: this server only answers to 127.0.0.1/localhost",
            ));
        }
        Some(_) => {}
    }
    if head
        .header("origin")
        .is_some_and(|origin| !origin.trim().is_empty())
    {
        return Err(HttpReject::new(
            403,
            "forbidden Origin: browser requests are not accepted",
        ));
    }
    let authorized = head.header("authorization").is_some_and(|value| {
        let mut parts = value.splitn(2, ' ');
        matches!(parts.next(), Some(scheme) if scheme.eq_ignore_ascii_case("Bearer"))
            && parts
                .next()
                .is_some_and(|token| token_matches(token.trim(), expected_token))
    });
    if !authorized {
        return Err(HttpReject::new(
            401,
            "unauthorized: send Authorization: Bearer <token> (Settings > Automation)",
        ));
    }
    let content_type_ok = head.header("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    });
    if !content_type_ok {
        return Err(HttpReject::new(
            415,
            "unsupported media type: Content-Type must be application/json",
        ));
    }
    if head.header("transfer-encoding").is_some() {
        return Err(HttpReject::new(
            400,
            "chunked transfer encoding is not supported; send Content-Length",
        ));
    }
    let Some(length) = head.header("content-length") else {
        return Err(HttpReject::new(411, "Content-Length is required"));
    };
    let length: usize = length
        .trim()
        .parse()
        .map_err(|_| HttpReject::new(400, "invalid Content-Length"))?;
    if length > MAX_BODY_BYTES {
        return Err(HttpReject::new(
            413,
            format!("request body too large (limit {MAX_BODY_BYTES} bytes)"),
        ));
    }
    Ok(length)
}

/// The cancellation line sent into the worker when a
/// client disconnects (or the server stops) mid-request,
/// reusing the stdio cooperative-cancellation path.
fn cancellation_line(request_id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": request_id },
    })
    .to_string()
}

/// Extract the JSON-RPC id from a request body, for
/// cancellation. `None` for notifications and malformed
/// bodies (nothing to cancel).
fn request_id_of(body: &str) -> Option<Value> {
    let message: Value = serde_json::from_str(body).ok()?;
    message.get("id").cloned()
}

struct Job {
    body: String,
    cancel_rx: mpsc::Receiver<String>,
    reply: mpsc::Sender<Vec<Value>>,
}

struct Shared {
    token: Mutex<String>,
    connections: AtomicUsize,
    shutdown: AtomicBool,
}

/// A running HTTP MCP server. See the module docs for the
/// contract. Dropping it stops the server (joining the
/// worker), so GUI callers stop it on a thread.
pub struct HttpServer {
    port: u16,
    shared: Arc<Shared>,
    accept_thread: Option<std::thread::JoinHandle<()>>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    jobs: Option<mpsc::Sender<Job>>,
}

impl HttpServer {
    /// Bind `127.0.0.1:port` and start serving. Port 0
    /// picks an ephemeral port (tests); read the bound
    /// port back with [`HttpServer::port`]. A bind failure
    /// (e.g. port already in use) is returned as an error —
    /// never silently moved to another port.
    pub fn start(port: u16, token: String) -> Result<HttpServer, String> {
        if token.is_empty() {
            return Err("automation token must not be empty".to_string());
        }
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
        let bound_port = listener
            .local_addr()
            .map_err(|e| format!("cannot read bound address: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot set listener nonblocking: {e}"))?;
        let shared = Arc::new(Shared {
            token: Mutex::new(token),
            connections: AtomicUsize::new(0),
            shutdown: AtomicBool::new(false),
        });
        let (job_sender, job_receiver) = mpsc::channel::<Job>();
        let worker_thread = std::thread::Builder::new()
            .name("strandcut-mcp-http-worker".to_string())
            .spawn(move || worker_loop(job_receiver))
            .map_err(|e| format!("cannot spawn MCP worker thread: {e}"))?;
        let accept_shared = shared.clone();
        let accept_jobs = job_sender.clone();
        let accept_thread = std::thread::Builder::new()
            .name("strandcut-mcp-http-accept".to_string())
            .spawn(move || accept_loop(listener, accept_shared, accept_jobs, bound_port))
            .map_err(|e| format!("cannot spawn MCP accept thread: {e}"))?;
        Ok(HttpServer {
            port: bound_port,
            shared,
            accept_thread: Some(accept_thread),
            worker_thread: Some(worker_thread),
            jobs: Some(job_sender),
        })
    }

    /// The bound port (the requested one, or the ephemeral
    /// pick when started with port 0).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Currently open client connections (accepted and not
    /// yet finished), for the settings "connected" count.
    pub fn connection_count(&self) -> usize {
        self.shared.connections.load(Ordering::Relaxed)
    }

    /// Rotate the access token. The old token stops
    /// working immediately, including for connections that
    /// have not sent their request yet.
    pub fn set_token(&self, token: String) {
        *self.shared.token.lock().expect("token lock") = token;
    }

    /// Stop accepting new connections and cut the open
    /// ones (in-flight tools receive cancellation). The
    /// listener socket is closed before this returns, so
    /// the port can be rebound immediately; the worker may
    /// still be draining a cancelled tool until
    /// [`HttpServer::stop`] (or drop) joins it. Idempotent.
    pub fn shutdown_listener(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
    }

    /// Full stop: [`HttpServer::shutdown_listener`] plus
    /// joining the worker thread. Blocks until a running
    /// tool reaches a cancellation checkpoint (cooperative,
    /// like stdio cancellation).
    pub fn stop(mut self) {
        self.shutdown_listener();
        self.jobs.take();
        if let Some(thread) = self.worker_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.shutdown_listener();
        self.jobs.take();
        if let Some(thread) = self.worker_thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serial session worker: one [`Server`], one request at
/// a time, exactly like the stdio loop. Progress
/// notifications are collected and dropped by the
/// connection handler (only the response is returned).
fn worker_loop(jobs: mpsc::Receiver<Job>) {
    let mut server = Server::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    while let Ok(job) = jobs.recv() {
        let mut emitted = Vec::new();
        {
            let mut emit = |message: Value| emitted.push(message);
            server.handle_line(&job.body, &mut emit, Some(&job.cancel_rx), &mut pending);
        }
        // Queued lines can only be our own cancellation
        // notices for finished requests; drop them.
        pending.clear();
        let _ = job.reply.send(emitted);
    }
}

fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    jobs: mpsc::Sender<Job>,
    bound_port: u16,
) {
    while !shared.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let shared = shared.clone();
                let jobs = jobs.clone();
                // A failed spawn drops the stream, which the
                // client sees as a closed connection.
                let _ = std::thread::Builder::new()
                    .name("strandcut-mcp-http-conn".to_string())
                    .spawn(move || handle_connection(stream, shared, jobs, bound_port));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                eprintln!("strandcut mcp http: accept failed: {error}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    // Listener drops here: the port is free once the
    // accept thread is joined in shutdown_listener.
}

/// RAII connection counter.
struct ConnectionGuard(Arc<Shared>);

impl ConnectionGuard {
    fn new(shared: Arc<Shared>) -> Self {
        shared.connections.fetch_add(1, Ordering::Relaxed);
        ConnectionGuard(shared)
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::Relaxed);
    }
}

fn handle_connection(
    mut stream: TcpStream,
    shared: Arc<Shared>,
    jobs: mpsc::Sender<Job>,
    bound_port: u16,
) {
    let _guard = ConnectionGuard::new(shared.clone());
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(IO_SLICE));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let deadline = Instant::now() + READ_DEADLINE;
    let (head_bytes, mut buffered) = match read_head(&mut stream, &shared, deadline) {
        ReadOutcome::Head(head, rest) => (head, rest),
        // EOF / timeout / shutdown before a full head:
        // nothing sensible to answer, just close.
        ReadOutcome::Closed => return,
        ReadOutcome::Reject(reject) => {
            write_reject(&mut stream, &reject);
            return;
        }
    };
    let head = match parse_head(&head_bytes) {
        Ok(head) => head,
        Err(reject) => {
            write_reject(&mut stream, &reject);
            return;
        }
    };
    let expected_token = shared.token.lock().expect("token lock").clone();
    let body_len = match validate_head(&head, bound_port, &expected_token) {
        Ok(len) => len,
        Err(reject) => {
            write_reject(&mut stream, &reject);
            return;
        }
    };
    if head
        .header("expect")
        .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
        && stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err()
    {
        return;
    }
    let body = match read_body(&mut stream, &shared, deadline, &mut buffered, body_len) {
        Some(body) => body,
        None => return,
    };
    let Ok(body) = String::from_utf8(body) else {
        write_reject(
            &mut stream,
            &HttpReject::new(400, "request body is not valid UTF-8 JSON"),
        );
        return;
    };
    let request_id = request_id_of(&body);
    let (cancel_sender, cancel_receiver) = mpsc::channel::<String>();
    let (reply_sender, reply_receiver) = mpsc::channel::<Vec<Value>>();
    let job = Job {
        body,
        cancel_rx: cancel_receiver,
        reply: reply_sender,
    };
    if jobs.send(job).is_err() {
        write_reject(
            &mut stream,
            &HttpReject::new(503, "automation server is shutting down"),
        );
        return;
    }
    // Wait for the worker, watching for client disconnect
    // or server shutdown: either cancels the running tool
    // at its next checkpoint.
    let emitted = loop {
        match reply_receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(emitted) => break Some(emitted),
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let gone = shared.shutdown.load(Ordering::Relaxed) || peer_disconnected(&stream);
                if gone {
                    if let Some(id) = &request_id {
                        let _ = cancel_sender.send(cancellation_line(id));
                    }
                    // The client (or the server) is gone;
                    // the worker finishes the cancelled job
                    // on its own and its reply is dropped.
                    break None;
                }
            }
        }
    };
    let Some(emitted) = emitted else {
        return;
    };
    // Only the JSON-RPC response goes back; progress
    // notifications are dropped in this transport.
    let response = emitted
        .into_iter()
        .find(|message| message.get("id").is_some());
    match response {
        Some(message) => write_response(&mut stream, 200, &message.to_string()),
        // Notification: accepted, no body (streamable-HTTP
        // semantics).
        None => write_response(&mut stream, 202, ""),
    }
    let _ = stream.shutdown(Shutdown::Write);
}

enum ReadOutcome {
    /// Head bytes (without the blank line) + bytes already
    /// read past it (start of the body).
    Head(Vec<u8>, Vec<u8>),
    /// Connection closed / timed out / shutting down.
    Closed,
    Reject(HttpReject),
}

fn read_head(stream: &mut TcpStream, shared: &Shared, deadline: Instant) -> ReadOutcome {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find_head_end(&buffer) {
            if end > MAX_HEAD_BYTES {
                return ReadOutcome::Reject(HttpReject::new(431, "request head too large"));
            }
            let rest = buffer.split_off(end + 4);
            buffer.truncate(end);
            return ReadOutcome::Head(buffer, rest);
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return ReadOutcome::Reject(HttpReject::new(431, "request head too large"));
        }
        if shared.shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return ReadOutcome::Closed;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return ReadOutcome::Closed,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return ReadOutcome::Closed,
        }
    }
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// Read exactly `body_len` bytes (starting from what the
/// head read already buffered). `None` = connection lost,
/// timed out, or shutting down.
fn read_body(
    stream: &mut TcpStream,
    shared: &Shared,
    deadline: Instant,
    buffered: &mut Vec<u8>,
    body_len: usize,
) -> Option<Vec<u8>> {
    let mut body = std::mem::take(buffered);
    body.truncate(body_len);
    let mut chunk = [0u8; 16384];
    while body.len() < body_len {
        if shared.shutdown.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return None;
        }
        let want = (body_len - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) => return None,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return None,
        }
    }
    Some(body)
}

/// True when the peer has closed its side. A peek that
/// returns data means pipelined bytes (we answer one
/// request per connection; extra bytes are ignored, the
/// connection is still alive).
fn peer_disconnected(stream: &TcpStream) -> bool {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    let mut byte = [0u8; 1];
    let disconnected = match stream.peek(&mut byte) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut =>
        {
            false
        }
        Err(_) => true,
    };
    let _ = stream.set_read_timeout(Some(IO_SLICE));
    disconnected
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
        reason_phrase(status),
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    if status == 401 {
        head.push_str("WWW-Authenticate: Bearer\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn write_reject(stream: &mut TcpStream, reject: &HttpReject) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": { "code": -32000, "message": reject.message },
    })
    .to_string();
    write_response(stream, reject.status, &body);
    let _ = stream.shutdown(Shutdown::Write);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    const TOKEN: &str = "test-token-0123456789abcdef";

    fn head(method: &str, target: &str, headers: &[(&str, &str)]) -> RequestHead {
        RequestHead {
            method: method.to_string(),
            target: target.to_string(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        }
    }

    fn valid_head() -> RequestHead {
        head(
            "POST",
            "/mcp",
            &[
                ("host", "127.0.0.1:7420"),
                ("authorization", &format!("Bearer {TOKEN}")),
                ("content-type", "application/json"),
                ("content-length", "2"),
            ],
        )
    }

    #[test]
    fn generated_tokens_are_64_hex_and_unique() {
        let first = generate_token().unwrap();
        let second = generate_token().unwrap();
        assert_eq!(first.len(), 64);
        assert!(first
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(first, second);
        assert_eq!(hex_encode(&[0x00, 0xab, 0xff]), "00abff");
    }

    #[test]
    fn token_comparison_is_exact() {
        assert!(token_matches(TOKEN, TOKEN));
        assert!(!token_matches("test-token-0123456789abcdeg", TOKEN));
        assert!(!token_matches("short", TOKEN));
        assert!(!token_matches(&format!("{TOKEN}extra"), TOKEN));
        assert!(!token_matches("", TOKEN));
        assert!(!token_matches("", ""));
        assert!(!token_matches("anything", ""));
    }

    #[test]
    fn parse_head_reads_method_target_and_headers() {
        let parsed = parse_head(
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:7420\r\nContent-Length: 2\r\nX-Empty:\r\n",
        )
        .unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.target, "/mcp");
        assert_eq!(parsed.header("host"), Some("127.0.0.1:7420"));
        assert_eq!(parsed.header("content-length"), Some("2"));
        assert_eq!(parsed.header("x-empty"), Some(""));
        assert_eq!(parsed.header("origin"), None);
    }

    #[test]
    fn parse_head_rejects_malformed_input() {
        for raw in [
            &b""[..],
            b"POST /mcp\r\n",
            b"POST  HTTP/1.1\r\n",
            b"POST /mcp HTTP/9.9\r\n",
            b"POST /mcp HTTP/1.1 extra\r\n",
            b"POST /mcp HTTP/1.1\r\nno-colon-here\r\n",
            b"POST /mcp HTTP/1.1\r\n: value\r\n",
            b"POST /mcp HTTP/1.1\r\nHost: \xff\xfe\r\n",
        ] {
            let reject = parse_head(raw).unwrap_err();
            assert_eq!(reject.status, 400, "input: {raw:?}");
        }
    }

    #[test]
    fn host_check_allows_only_loopback_names() {
        assert!(host_allowed("127.0.0.1", 7420));
        assert!(host_allowed("127.0.0.1:7420", 7420));
        assert!(host_allowed("localhost", 7420));
        assert!(host_allowed("LOCALHOST:7420", 7420));
        assert!(!host_allowed("127.0.0.1:9999", 7420));
        assert!(!host_allowed("evil.example", 7420));
        assert!(!host_allowed("evil.example:7420", 7420));
        assert!(!host_allowed("127.0.0.1.evil.example", 7420));
        assert!(!host_allowed("0.0.0.0:7420", 7420));
        assert!(!host_allowed("[::1]:7420", 7420));
        assert!(!host_allowed("127.0.0.1:notaport", 7420));
        assert!(!host_allowed("", 7420));
    }

    #[test]
    fn validate_accepts_a_well_formed_request() {
        assert_eq!(validate_head(&valid_head(), 7420, TOKEN), Ok(2));
        // Bearer scheme and content type are
        // case-insensitive; charset parameters are fine.
        let mut head = valid_head();
        head.headers[1].1 = format!("bearer {TOKEN}");
        head.headers[2].1 = "Application/JSON; charset=utf-8".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN), Ok(2));
    }

    // Security list (settings plan batch 3): each rejection
    // is its own named test.
    #[test]
    fn security_missing_token_is_401() {
        let mut head = valid_head();
        head.headers.retain(|(name, _)| name != "authorization");
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 401);
    }

    #[test]
    fn security_wrong_token_is_401() {
        let mut head = valid_head();
        head.headers[1].1 = "Bearer wrong-token".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 401);
        // Right token, wrong scheme.
        head.headers[1].1 = format!("Basic {TOKEN}");
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 401);
    }

    #[test]
    fn security_bad_host_is_403() {
        let mut head = valid_head();
        head.headers[0].1 = "evil.example:7420".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 403);
        head.headers.retain(|(name, _)| name != "host");
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 400);
    }

    #[test]
    fn security_origin_header_is_403() {
        let mut head = valid_head();
        head.headers
            .push(("origin".to_string(), "https://evil.example".to_string()));
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 403);
        // An empty Origin carries no browser signal.
        head.headers.last_mut().unwrap().1 = "  ".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN), Ok(2));
    }

    #[test]
    fn validate_routing_and_framing() {
        let mut head = valid_head();
        head.target = "/other".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 404);
        head = valid_head();
        head.method = "GET".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 405);
        head = valid_head();
        head.headers[2].1 = "text/plain".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 415);
        head = valid_head();
        head.headers
            .push(("transfer-encoding".to_string(), "chunked".to_string()));
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 400);
        head = valid_head();
        head.headers.retain(|(name, _)| name != "content-length");
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 411);
        head = valid_head();
        head.headers[3].1 = "not-a-number".to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 400);
        head = valid_head();
        head.headers[3].1 = (MAX_BODY_BYTES + 1).to_string();
        assert_eq!(validate_head(&head, 7420, TOKEN).unwrap_err().status, 413);
    }

    #[test]
    fn cancellation_line_and_request_id_extraction() {
        assert_eq!(
            request_id_of(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#),
            Some(json!(7))
        );
        assert_eq!(
            request_id_of(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );
        assert_eq!(request_id_of("not json"), None);
        let line = cancellation_line(&json!(7));
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["method"], "notifications/cancelled");
        assert_eq!(parsed["params"]["requestId"], 7);
    }

    /// Send one raw request and read the full response
    /// (the server closes after answering).
    fn raw_request(port: u16, raw: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn post(port: u16, token: Option<&str>, body: &str) -> String {
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        raw_request(
            port,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    fn response_body(response: &str) -> Value {
        let (_, body) = response.split_once("\r\n\r\n").expect("head/body split");
        serde_json::from_str(body).expect("JSON body")
    }

    #[test]
    fn http_round_trip_shares_one_session() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        assert_ne!(port, 0);
        // Legacy handshake, then tools/list on a separate
        // connection: same session, like stdio.
        let init = post(
            port,
            Some(TOKEN),
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        );
        assert!(init.starts_with("HTTP/1.1 200"), "{init}");
        assert_eq!(
            response_body(&init)["result"]["protocolVersion"],
            "2025-11-25"
        );
        // Notification: 202, empty body.
        let note = post(
            port,
            Some(TOKEN),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        );
        assert!(note.starts_with("HTTP/1.1 202"), "{note}");
        assert!(
            note.ends_with(
                "Content-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n"
            ),
            "{note}"
        );
        let list = post(
            port,
            Some(TOKEN),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        );
        assert!(response_body(&list)["result"]["tools"].is_array());
        // Malformed JSON still gets a JSON-RPC parse error.
        let bad = post(port, Some(TOKEN), "not json");
        assert_eq!(response_body(&bad)["error"]["code"], -32700);
        server.stop();
    }

    #[test]
    fn security_http_rejections_over_the_wire() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        // No token / wrong token: 401 + challenge header.
        let no_token = post(port, None, ping);
        assert!(no_token.starts_with("HTTP/1.1 401"), "{no_token}");
        assert!(no_token.contains("WWW-Authenticate: Bearer"), "{no_token}");
        let wrong = post(port, Some("nope"), ping);
        assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
        // Bad Host (DNS rebinding shape): 403.
        let bad_host = raw_request(
            port,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: evil.example:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ping}",
                ping.len()
            ),
        );
        assert!(bad_host.starts_with("HTTP/1.1 403"), "{bad_host}");
        // Browser Origin: 403 even with the right token.
        let origin = raw_request(
            port,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ping}",
                ping.len()
            ),
        );
        assert!(origin.starts_with("HTTP/1.1 403"), "{origin}");
        // GET (SSE probe): 405. Unknown path: 404.
        let get = raw_request(
            port,
            &format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(get.starts_with("HTTP/1.1 405"), "{get}");
        let missing = raw_request(
            port,
            &format!("POST /nope HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\n\r\n"),
        );
        assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
        server.stop();
    }

    #[test]
    fn security_port_in_use_is_an_error_not_a_move() {
        let first = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = first.port();
        let second = HttpServer::start(port, TOKEN.to_string());
        let error = second.err().expect("second bind must fail");
        assert!(error.contains(&format!("127.0.0.1:{port}")), "{error}");
        // The first server is untouched.
        let ping = post(
            port,
            Some(TOKEN),
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        );
        assert!(ping.starts_with("HTTP/1.1 200"), "{ping}");
        first.stop();
        // After stopping, the port can be rebound at once.
        let rebound = HttpServer::start(port, TOKEN.to_string()).unwrap();
        rebound.stop();
    }

    #[test]
    fn security_stopped_server_refuses_connections() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        server.stop();
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn empty_token_is_rejected_at_start() {
        let error = HttpServer::start(0, String::new()).err().unwrap();
        assert!(error.contains("token"), "{error}");
    }

    #[test]
    fn token_rotation_invalidates_the_old_token() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        server.set_token("rotated-token".to_string());
        let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        assert!(post(port, Some(TOKEN), ping).starts_with("HTTP/1.1 401"));
        assert!(post(port, Some("rotated-token"), ping).starts_with("HTTP/1.1 200"));
        server.stop();
    }

    #[test]
    fn connection_count_tracks_open_connections() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        assert_eq!(server.connection_count(), 0);
        // Hold a connection open with a partial head.
        let mut held = TcpStream::connect(("127.0.0.1", port)).unwrap();
        held.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.connection_count() != 1 {
            assert!(Instant::now() < deadline, "count never reached 1");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(held);
        while server.connection_count() != 0 {
            assert!(Instant::now() < deadline, "count never returned to 0");
            std::thread::sleep(Duration::from_millis(10));
        }
        server.stop();
    }

    #[test]
    fn expect_100_continue_is_answered() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut interim = [0u8; 25];
        stream.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        stream.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        server.stop();
    }

    #[test]
    fn malformed_wire_input_is_400_and_short_body_closes() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        let garbage = raw_request(port, "GARBAGE\r\n\r\n");
        assert!(garbage.starts_with("HTTP/1.1 400"), "{garbage}");
        // Invalid UTF-8 body with valid auth: 400.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        stream.write_all(&[0xff, 0xfe]).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        // Body shorter than Content-Length, then the client
        // half-closes: server closes without a response.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{}}"
                )
                .as_bytes(),
            )
            .unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.is_empty(), "{response}");
        server.stop();
    }

    #[test]
    fn shutdown_listener_cuts_held_connections() {
        let mut server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        // A connection stuck mid-head must not block stop.
        let mut held = TcpStream::connect(("127.0.0.1", port)).unwrap();
        held.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        held.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.connection_count() != 1 {
            assert!(Instant::now() < deadline, "count never reached 1");
            std::thread::sleep(Duration::from_millis(10));
        }
        server.shutdown_listener();
        // New connections are refused once the listener is
        // down, and the held one is cut by stop().
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
        server.stop();
        let mut response = String::new();
        let _ = held.read_to_string(&mut response);
        assert!(response.is_empty(), "{response}");
    }

    #[test]
    fn oversized_head_is_431() {
        let server = HttpServer::start(0, TOKEN.to_string()).unwrap();
        let port = server.port();
        let filler = "x".repeat(MAX_HEAD_BYTES + 1024);
        let response = raw_request(
            port,
            &format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Filler: {filler}\r\n\r\n"),
        );
        assert!(response.starts_with("HTTP/1.1 431"), "{response}");
        server.stop();
    }
}

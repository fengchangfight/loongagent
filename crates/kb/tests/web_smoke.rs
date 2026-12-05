//! Purpose: Smoke the web surface end to end: HTTP status, sessions, a chat turn over SSE.
//!
//! # Contract
//! - **Serves:** the proof that the KB's web layer actually serves the spec §8 endpoints.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
//! - **Upstream:** nothing imports this file; it drives the built crate over a socket.
//! - **Downstream:** `loong_kb::web::spawn_on` (the test entry the server exposes).
//! - **Verify:** `cargo test -p loong-kb --test web_smoke`.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static N: AtomicU64 = AtomicU64::new(0);

/// Purpose: A fresh tempdir with two markdown files, indexed.
///
/// # Contract
/// - **Serves:** this file's tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** the tests.
/// - **Down:** `std::fs`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn seeded_root() -> PathBuf {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("loong-kb-web-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("tempdir");
    fs::write(
        root.join("rust.md"),
        "# Rust\n\nRust is a systems language for memory safety.\n",
    )
    .expect("write");
    fs::write(
        root.join("python.md"),
        "# Python\n\nPython is a dynamic scripting language.\n",
    )
    .expect("write");
    root
}

/// Purpose: One blocking HTTP GET against the running server; returns (status, body).
///
/// # Contract
/// - **Serves:** this file's tests; reads the full response on Connection: close.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** the tests.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_get(port: u16, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read");
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

/// Purpose: One blocking HTTP GET returning the raw bytes and the headers, for the icon.
///
/// # Contract
/// - **Serves:** the favicon test, which must compare binary bytes.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** this file's tests.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_get_raw(port: u16, path: &str) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read");
    // Split the head from the body on the raw bytes: a PNG cannot go through
    // String::from_utf8_lossy without being destroyed.
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("head/body separator");
    let head = String::from_utf8_lossy(&buf[..split]).to_string();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, buf[split + 4..].to_vec())
}

/// Purpose: One blocking HTTP POST with a JSON body; returns (status, body).
///
/// # Contract
/// - **Serves:** this file's tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** the tests.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_post(port: u16, path: &str) -> (u16, String) {
    http_post_json(port, path, "")
}

/// Purpose: The same POST with a body and its content type, for `/api/models/select`.
///
/// # Contract
/// - **Serves:** `http_post` and the model-selection test.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `http_post`, the tests.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_post_json(port: u16, path: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read");
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

/// Purpose: An empty model set — the §10 search-only mode, what most tests want.
/// Contract: this file's tests; no I/O.
fn empty_models() -> loong_kb::models::ModelSet {
    loong_kb::models::ModelSet::new(Vec::new(), None)
}

/// Purpose: A model set of named scripted adapters, selection on `selected`.
///
/// # Contract
/// - **Serves:** the model-bar tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `models_list_names_and_selection`, `model_selection_is_server_wide`.
/// - **Down:** `ScriptedModel`, `ModelSlot`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn scripted_models(names: &[&str], selected: Option<&str>) -> loong_kb::models::ModelSet {
    let slots = names
        .iter()
        .map(|n| loong_kb::models::ModelSlot {
            name: (*n).to_string(),
            model: std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                loong_providers::ScriptedModel::saying("ok"),
            )
                as Box<dyn loong_providers::Model>)),
        })
        .collect();
    loong_kb::models::ModelSet::new(slots, selected)
}

/// Purpose: A model that streams three deltas but refuses to finish until the test
/// says it saw the first one.
///
/// This is how the streaming test can fail *deterministically* instead of by
/// timing: a server that buffers deltas and replays them after the turn cannot
/// deliver `first` while this model is still inside `complete_streaming` — so
/// the wait for the gate never ends and the test times out with a clear message.
///
/// # Contract
/// - **Serves:** `streams_chunks_while_the_model_is_still_running`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
///   (chunks are forwarded while the model runs, not replayed afterwards).
/// - **Up:** the streaming test.
/// - **Down:** `loong_providers::Model`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
struct GateModel {
    /// The test sends on this after it has read the first chunk frame.
    gate: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl loong_providers::Model for GateModel {
    /// Purpose: Answer at once, streaming the answer in two deltas.
    /// Contract: the non-streaming path; forwards to `complete_streaming`'s text.
    fn complete(
        &mut self,
        _req: &loong_providers::CompletionRequest,
    ) -> Result<loong_providers::CompletionResponse, loong_providers::ModelError> {
        Ok(loong_providers::CompletionResponse {
            text: Some("first second".to_string()),
            tool_calls: Vec::new(),
            usage: loong_providers::Usage::default(),
        })
    }

    /// Purpose: Emit `first`, block until the test saw it, then finish with ` second`.
    ///
    /// # Contract
    /// - **Serves:** `streams_chunks_while_the_model_is_still_running`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `chat::run_turn`'s streaming path.
    /// - **Down:** `loong_providers::Model`.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    ///
    /// Blocks up to 20 s, so a buffering server fails the test instead of hanging
    /// it forever.
    fn complete_streaming(
        &mut self,
        _req: &loong_providers::CompletionRequest,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<loong_providers::CompletionResponse, loong_providers::ModelError> {
        on_delta("first");
        let gate = self.gate.lock().expect("gate");
        let _ = gate.recv_timeout(std::time::Duration::from_secs(20));
        on_delta(" second");
        Ok(loong_providers::CompletionResponse {
            text: Some("first second".to_string()),
            tool_calls: Vec::new(),
            usage: loong_providers::Usage::default(),
        })
    }
}

/// Purpose: A `ModelSet` holding one `GateModel`, plus the sender the test fires.
///
/// # Contract
/// - **Serves:** the streaming test.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `streams_chunks_while_the_model_is_still_running`.
/// - **Down:** `GateModel`, `ModelSlot`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn gate_model() -> (loong_kb::models::ModelSet, std::sync::mpsc::Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let model = GateModel {
        gate: std::sync::Arc::new(std::sync::Mutex::new(rx)),
    };
    let set = loong_kb::models::ModelSet::new(
        vec![loong_kb::models::ModelSlot {
            name: "gate".to_string(),
            model: std::sync::Arc::new(std::sync::Mutex::new(
                Box::new(model) as Box<dyn loong_providers::Model>
            )),
        }],
        None,
    );
    (set, tx)
}

/// Purpose: A model set whose adapter first expands the query, then cites chunk 1.
///
/// # Contract
/// - **Serves:** `history_keeps_the_file_a_citation_points_at`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
/// - **Up:** that test.
/// - **Down:** `ScriptedModel::new`, `ModelSlot`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn citing_models() -> loong_kb::models::ModelSet {
    let model = loong_providers::ScriptedModel::new(vec![
        loong_providers::CompletionResponse {
            text: Some(
                r#"{"rewritten":"memory safety","variants":["memory safety"],"titles":[]}"#
                    .to_string(),
            ),
            tool_calls: Vec::new(),
            usage: loong_providers::Usage::default(),
        },
        loong_providers::CompletionResponse {
            text: Some("Rust is a systems language for memory safety [1].".to_string()),
            tool_calls: Vec::new(),
            usage: loong_providers::Usage::default(),
        },
    ]);
    loong_kb::models::ModelSet::new(
        vec![loong_kb::models::ModelSlot {
            name: "citing".to_string(),
            model: std::sync::Arc::new(std::sync::Mutex::new(
                Box::new(model) as Box<dyn loong_providers::Model>
            )),
        }],
        None,
    )
}

/// Purpose: A minimal SSE client: connect, read events until the stream closes.
///
/// # Contract
/// - **Serves:** the streaming tests, which must see events *as they arrive*.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `streams_chunks_while_the_model_is_still_running`.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
struct SseClient {
    /// The HTTP connection; reads time out so a silent server fails the test.
    stream: TcpStream,
    /// Buffered data for parsing SSE events.
    buf: String,
}

impl SseClient {
    /// Purpose: Connect to `/api/sessions/{id}/events` and start reading events.
    /// # Contract
    /// - **Serves:** the streaming tests' connection step
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `SseClient::connect`'s callers
    /// - **Down:** `std::net::TcpStream`
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn connect(port: u16, session_id: &str) -> Self {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .expect("timeout");
        let req = format!(
            "GET /api/sessions/{session_id}/events HTTP/1.1\r\nHost: 127.0.0.1\r\n\
             Accept: text/event-stream\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).expect("request");
        Self {
            stream,
            buf: String::new(),
        }
    }

    /// Purpose: Read one SSE event, parsed as (event_type, data); panics on timeout or EOF.
    /// # Contract
    /// - **Serves:** the tests, to read one SSE event
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `SseClient`
    /// - **Down:** the server's events
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn recv_event(&mut self) -> (String, String) {
        loop {
            // Try to parse a complete event from the buffer.
            if let Some(pos) = self.buf.find("\n\n") {
                let event_text = self.buf[..pos].to_string();
                self.buf = self.buf[pos + 2..].to_string();
                let mut event_type = String::new();
                let mut data = String::new();
                for line in event_text.lines() {
                    if let Some(stripped) = line.strip_prefix("event: ") {
                        event_type = stripped.to_string();
                    } else if let Some(stripped) = line.strip_prefix("data: ") {
                        data = stripped.to_string();
                    }
                }
                if !event_type.is_empty() || !data.is_empty() {
                    return (event_type, data);
                }
                continue;
            }
            // Need more data.
            let mut chunk = [0u8; 4096];
            let read = self
                .stream
                .read(&mut chunk)
                .unwrap_or_else(|e| panic!("read event: {e}"));
            assert!(read > 0, "server closed the connection");
            self.buf.push_str(&String::from_utf8_lossy(&chunk[..read]));
        }
    }
}

/// Purpose: A minimal RFC6455 client: handshake, send one text frame, read text frames.
///
/// # Contract
/// - **Serves:** the streaming tests, which must see frames *as they arrive*.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `streams_chunks_while_the_model_is_still_running`.
/// - **Down:** `std::net::TcpStream`, base64-free fixed handshake key.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
struct WsClient {
    /// The upgraded socket; reads time out so a silent server fails the test.
    stream: TcpStream,
    /// Bytes read past the current frame's end.
    buf: Vec<u8>,
}

impl WsClient {
    /// Purpose: Connect to `/ws/{id}` and complete the upgrade.
    /// # Contract
    /// - **Serves:** the streaming tests' upgrade step
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `WsClient::connect`'s callers
    /// - **Down:** `std::net::TcpStream`
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn connect(port: u16, session_id: &str) -> Self {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .expect("timeout");
        // A fixed key is fine: the server does not verify the client's nonce here.
        let req = format!(
            "GET /ws/{session_id} HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).expect("handshake");
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("handshake read");
            buf.push(byte[0]);
        }
        let text = String::from_utf8_lossy(&buf).to_string();
        assert!(
            text.starts_with("HTTP/1.1 101"),
            "websocket upgrade failed: {text}"
        );
        Self {
            stream,
            buf: Vec::new(),
        }
    }

    /// Purpose: Send one masked text frame with the given JSON.
    /// # Contract
    /// - **Serves:** the tests, to send one JSON frame
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `WsClient`
    /// - **Down:** RFC6455 masking
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn send_json(&mut self, json: &str) {
        let payload = json.as_bytes();
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut frame = vec![0x81u8];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).expect("write frame");
    }

    /// Purpose: Read one text frame, parsed as JSON; panics on timeout, close, or non-text.
    /// # Contract
    /// - **Serves:** the tests, to read one JSON frame
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `WsClient`
    /// - **Down:** `serde_json`
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn recv_json(&mut self) -> serde_json::Value {
        loop {
            let (opcode, payload) = self.recv_frame();
            match opcode {
                1 => {
                    let s = String::from_utf8_lossy(&payload).to_string();
                    return serde_json::from_str(&s).expect("json frame");
                }
                8 => panic!("server closed the connection while a frame was expected"),
                _ => continue, // ping/pong/control frames are not the test's business
            }
        }
    }

    /// Purpose: Read one whole WebSocket frame, filling `buf` from the socket as needed.
    /// # Contract
    /// - **Serves:** `recv_json`
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `WsClient`
    /// - **Down:** the server's frames
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn recv_frame(&mut self) -> (u8, Vec<u8>) {
        /// Purpose: Read from the socket until `buf` holds at least `n` bytes.
        /// Contract: panics with the frame size on EOF, so a silent server is loud.
        fn need(client: &mut WsClient, n: usize) {
            let mut chunk = [0u8; 4096];
            while client.buf.len() < n {
                let read = client
                    .stream
                    .read(&mut chunk)
                    .unwrap_or_else(|e| panic!("read frame ({n} bytes needed): {e}"));
                assert!(read > 0, "server closed the connection");
                client.buf.extend_from_slice(&chunk[..read]);
            }
        }
        need(self, 2);
        let opcode = self.buf[0] & 0x0F;
        let len_byte = self.buf[1] & 0x7F;
        let (len, mut off) = match len_byte {
            126 => {
                need(self, 4);
                (
                    u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize,
                    4usize,
                )
            }
            127 => {
                need(self, 10);
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.buf[2..10]);
                (u64::from_be_bytes(b) as usize, 10usize)
            }
            n => (n as usize, 2usize),
        };
        off += len;
        need(self, off);
        let payload = self.buf[off - len..off].to_vec();
        self.buf.drain(..off);
        (opcode, payload)
    }
}

/// Purpose: The page no longer opens a WebSocket; SSE has replaced it.
///
/// The old WebSocket test checked the scheme derivation. With SSE, there is no
/// socket to open, so this test is replaced by `the_page_uses_event_source_not_websocket`.
/// Kept as a tombstone so the test history explains why the WebSocket check is gone.
#[test]
fn the_page_no_longer_uses_websocket() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");

    // The migration to SSE means no WebSocket constructor should appear.
    assert!(
        !body.contains("new WebSocket("),
        "the page must not use WebSocket after the SSE migration"
    );
}

/// Purpose: The SSE endpoint returns text/event-stream and sends events in SSE format.
///
/// SSE replaces WebSocket for server push: the browser opens an EventSource to
/// this URL and receives stage/chunk/answer_done events as the turn runs.
#[test]
fn sse_endpoint_returns_event_stream() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let sid = v["id"].as_str().expect("id").to_string();

    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("timeout");
    let req = format!(
        "GET /api/sessions/{sid}/events HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Accept: text/event-stream\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).expect("write");
    let mut buf = Vec::new();
    // Read until we have the headers.
    let mut headers_end = 0;
    while headers_end == 0 {
        let mut chunk = [0u8; 1024];
        let read = stream.read(&mut chunk).expect("read");
        assert!(read > 0, "server closed the connection");
        buf.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            headers_end = pos + 4;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..headers_end]).to_string();
    assert!(
        headers.contains("content-type: text/event-stream"),
        "must be event-stream: {headers}"
    );
    assert!(headers.contains("HTTP/1.1 200"), "must be 200: {headers}");
}

/// Purpose: The page uses EventSource, not WebSocket, for server push.
///
/// After the migration to SSE, the page must open an EventSource to receive
/// stage/chunk/answer_done events. This checks the served markup.
#[test]
fn the_page_uses_event_source_not_websocket() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");

    // Must use EventSource for server push.
    assert!(
        body.contains("new EventSource("),
        "the page must use EventSource for server push"
    );
    // Must NOT use WebSocket.
    assert!(
        !body.contains("new WebSocket("),
        "the page must not use WebSocket after the SSE migration"
    );
    // The EventSource URL must point to the session events endpoint.
    let call = body
        .split("new EventSource(")
        .nth(1)
        .expect("the page must open an EventSource")
        .split(')')
        .next()
        .unwrap_or_default();
    assert!(
        call.contains("/api/sessions/"),
        "the EventSource must address the session events endpoint: {call}"
    );
    assert!(
        call.contains("/events"),
        "the EventSource must address the events endpoint: {call}"
    );
}

/// Purpose: The tab and the header both show the icon, from one URL the server really answers.
///
/// A `link rel=icon` that 404s is invisible until you look at the tab and see a
/// blank page-shaped placeholder, so the bytes are fetched here too, not just the
/// markup asserted.
#[test]
fn the_page_and_the_tab_show_the_same_icon() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");

    for path in ["/favicon.png", "/favicon.ico"] {
        let (status, head, body) = http_get_raw(port, path);
        assert_eq!(status, 200, "{path} must be served: {head}");
        assert!(
            head.to_lowercase().contains("content-type: image/png"),
            "{path} must declare the image type: {head}"
        );
        assert!(
            body.starts_with(&[0x89, b'P', b'N', b'G']),
            "{path} must be the PNG itself, not a placeholder"
        );
    }

    let (_status, body) = http_get(port, "/");
    assert!(
        body.contains(r#"<link rel="icon""#) && body.contains("/favicon.png"),
        "the tab names the icon"
    );
    assert!(
        body.contains(r#"<img src="/favicon.png""#),
        "the header shows the icon beside the title"
    );
}

/// Purpose: `/api/status` reports the two indexed files.
#[test]
fn status_reports_indexed_files() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_get(port, "/api/status");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"files\":2"), "{body}");
}

/// Purpose: Creating a session returns an id; the session list includes it.
#[test]
fn sessions_create_and_list() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"id\""), "{body}");
    let (status, body) = http_get(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"id\""), "{body}");
}

/// Purpose: `/api/sessions?q=` narrows the list by transcript and says why a row matched.
///
/// The filter must find a word that only the *answer* contains — a title-only
/// match would miss it, which is the whole point of filtering by content — and
/// an unfiltered request must stay exactly as it was, snippet and all absent.
#[test]
fn session_search_narrows_the_list_and_says_why() {
    let root = seeded_root();
    let dir = root.join(".loongagent-kb/sessions");
    fs::create_dir_all(&dir).expect("sessions dir");
    fs::write(
        dir.join("a.jsonl"),
        "{\"role\":\"user\",\"content\":\"question about rust\",\"ts\":100}\n\
         {\"role\":\"assistant\",\"content\":\"Rust frees memory without a garbage collector\",\
         \"sources\":[],\"retrieved\":[],\"rewritten\":null,\"ts\":101}\n",
    )
    .expect("write a");
    fs::write(
        dir.join("b.jsonl"),
        "{\"role\":\"user\",\"content\":\"python question\",\"ts\":200}\n",
    )
    .expect("write b");
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");

    let (status, body) = http_get(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    let all: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(all.as_array().expect("array").len(), 2, "{body}");
    assert!(
        !body.contains("snippet"),
        "an unfiltered list is byte-for-byte what it was: {body}"
    );

    let (status, body) = http_get(port, "/api/sessions?q=garbage");
    assert_eq!(status, 200, "{body}");
    let hits: serde_json::Value = serde_json::from_str(&body).expect("json");
    let hits = hits.as_array().expect("array");
    assert_eq!(hits.len(), 1, "only the session that says it: {body}");
    assert_eq!(hits[0]["id"].as_str(), Some("a"), "{body}");
    let snippet = hits[0]["snippet"].as_str().expect("a snippet says why");
    assert!(snippet.starts_with("A: "), "the answer matched: {snippet}");
    assert!(snippet.contains("garbage"), "{snippet}");

    let (status, body) = http_get(port, "/api/sessions?q=nothing-matches-this");
    assert_eq!(status, 200, "{body}");
    let none: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert!(
        none.as_array().expect("array").is_empty(),
        "no false positives: {body}"
    );
}

/// Purpose: The sidebar ships the filter box and asks the list endpoint with its text.
#[test]
fn page_has_a_session_filter_box() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");
    assert!(
        body.contains("id=\"sess-q\""),
        "the filter box sits above the list"
    );
    assert!(body.contains("filter by content"), "and says what it does");
    assert!(
        body.contains("?q="),
        "typing asks the endpoint for a filter"
    );
    assert!(
        body.contains("snippet"),
        "a hit shows the line that matched"
    );
}

/// Purpose: `/api/chunk/{id}` returns the chunk's source location and text.
#[test]
fn chunk_endpoint_returns_source() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    // The server indexed on spawn; read the live database for a real chunk id.
    let db = root.join(".loongagent-kb/index.db");
    let conn = rusqlite::Connection::open(&db).expect("db");
    conn.pragma_update(None, "journal_mode", "WAL").ok();
    let id: i64 = conn
        .query_row("SELECT MIN(id) FROM chunks", [], |r| r.get(0))
        .expect("a chunk");
    let (status, body) = http_get(port, &format!("/api/chunk/{id}"));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("start_line"), "{body}");
    assert!(
        body.contains("rust.md") || body.contains("python.md"),
        "{body}"
    );
}

/// Purpose: `/` serves the chat page.
#[test]
fn index_page_serves() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_get(port, "/");
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("kb"),
        "page must mention kb: {}",
        &body[..200.min(body.len())]
    );
}

/// Purpose: The header can say where the knowledge base is: status carries the absolute root.
///
/// This is the data the page's path line renders (spec §8); without it the page
/// could only show a directory name or nothing.
#[test]
fn status_reports_the_kb_root() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_get(port, "/api/status");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        v["root"].as_str(),
        Some(root.display().to_string().as_str()),
        "{body}"
    );
    assert!(
        v["root"].as_str().unwrap().starts_with('/'),
        "absolute: {body}"
    );
}

/// Purpose: The page ships the path line and the model bar (spec §8).
#[test]
fn page_has_path_and_model_bar() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");
    assert!(body.contains("id=\"root\""), "path line present");
    assert!(body.contains("id=\"models\""), "model bar present");
    assert!(
        body.contains("elidePath"),
        "long paths elide, tooltip keeps all"
    );
    assert!(body.contains("/api/models/select"), "bar can switch models");
}

/// Purpose: `/api/models` lists the profile models in order with the selected one.
#[test]
fn models_list_names_and_selection() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(
        &root,
        0,
        scripted_models(&["k3", "deepseek-flash"], Some("deepseek-flash")),
    )
    .expect("spawn");
    let (status, body) = http_get(port, "/api/models");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let names: Vec<&str> = v["models"]
        .as_array()
        .expect("array")
        .iter()
        .map(|m| m["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["k3", "deepseek-flash"], "{body}");
    assert_eq!(v["selected"].as_str(), Some("deepseek-flash"), "{body}");
    assert_eq!(v["configured"].as_bool(), Some(true), "{body}");
}

/// Purpose: Selecting a model switches it for the whole server (spec §8: server-wide).
#[test]
fn model_selection_is_server_wide() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, scripted_models(&["k3", "deepseek-flash"], None))
        .expect("spawn");
    // Startup default is the first entry.
    let (_s, body) = http_get(port, "/api/models");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["selected"].as_str(), Some("k3"), "{body}");

    let (status, body) = http_post_json(port, "/api/models/select", r#"{"name":"deepseek-flash"}"#);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("deepseek-flash"), "{body}");

    // A separate request — i.e. another tab — sees the switch.
    let (_s, body) = http_get(port, "/api/models");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["selected"].as_str(), Some("deepseek-flash"), "{body}");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["model"].as_str(), Some("deepseek-flash"), "{body}");
}

/// Purpose: An unknown model name is refused and changes nothing (spec §8).
#[test]
fn unknown_model_selection_changes_nothing() {
    let root = seeded_root();
    let port =
        loong_kb::web::spawn_on(&root, 0, scripted_models(&["k3"], Some("k3"))).expect("spawn");
    let (_s, body) = http_post_json(port, "/api/models/select", r#"{"name":"nope"}"#);
    assert!(body.contains("error"), "{body}");
    let (_s, body) = http_get(port, "/api/models");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["selected"].as_str(), Some("k3"), "unchanged: {body}");
}

/// Purpose: With no configured model the bar hides and status says search-only (§10).
#[test]
fn no_models_is_search_only() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_s, body) = http_get(port, "/api/models");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"].as_array().map(|a| a.len()), Some(0), "{body}");
    assert_eq!(v["configured"].as_bool(), Some(false), "{body}");
    assert!(v["selected"].is_null(), "{body}");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["model_configured"].as_bool(), Some(false), "{body}");
}

/// Purpose: A turn reports progress the moment it starts, before any answer text.
///
/// The reported experience was "no sign of thinking, then the whole answer at
/// once". The first thing the page needs is a frame saying the turn began; this
/// asserts it arrives before any chunk.
#[test]
fn a_turn_announces_its_stage_before_answering() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, scripted_models(&["k3"], None)).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let sid = v["id"].as_str().expect("id").to_string();

    let mut ws = WsClient::connect(port, &sid);
    ws.send_json(r#"{"type":"user_message","content":"what does rust.md say?"}"#);

    let first = ws.recv_json();
    assert_eq!(
        first["type"].as_str(),
        Some("stage"),
        "the first frame must report progress, not an answer: {first}"
    );
    let stage = first["stage"].as_str().unwrap_or("");
    assert!(
        ["retrieving", "expanding", "answering"].contains(&stage),
        "known stage name: {first}"
    );
}

/// Purpose: Chunks reach the browser while the model is still generating (spec §8).
///
/// The model refuses to finish until this test has read the first chunk, so the
/// test can only pass if the server forwards deltas as they arrive. A server
/// that collects them and replays them at the end fails here by timeout.
#[test]
fn streams_chunks_while_the_model_is_still_running() {
    let root = seeded_root();
    let (models, gate) = gate_model();
    let port = loong_kb::web::spawn_on(&root, 0, models).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let sid = v["id"].as_str().expect("id").to_string();

    let mut ws = WsClient::connect(port, &sid);
    ws.send_json(r#"{"type":"user_message","content":"what does rust.md say?"}"#);

    // Read until the first chunk. The model is blocked inside complete_streaming
    // until we release it below, so only a live relay can produce this frame.
    let mut first_chunk = String::new();
    loop {
        let frame = ws.recv_json();
        match frame["type"].as_str() {
            Some("chunk") => {
                first_chunk = frame["delta"].as_str().unwrap_or("").to_string();
                break;
            }
            Some("stage") => continue,
            other => panic!("unexpected frame before the first chunk: {other:?} {frame}"),
        }
    }
    assert_eq!(first_chunk, "first", "the opening delta arrives live");

    // The model is still running; let it finish.
    gate.send(()).expect("release the model");

    let mut rest = String::new();
    let answer = loop {
        let frame = ws.recv_json();
        match frame["type"].as_str() {
            Some("chunk") => rest.push_str(frame["delta"].as_str().unwrap_or("")),
            Some("answer_done") => break frame["answer"].as_str().unwrap_or("").to_string(),
            Some("stage") => continue,
            other => panic!("unexpected frame after the first chunk: {other:?} {frame}"),
        }
    };
    assert_eq!(rest, " second", "the remaining delta arrives");
    assert_eq!(
        answer, "first second",
        "answer_done carries the validated final answer the page should show"
    );
}

/// Purpose: History keeps what each citation points at, so a reload still shows a file name.
///
/// The reported bug: after the first answer the chips read `[1] rust.md`, but an
/// F5 leaves only `[42]` — a chunk id with no file name. The live frame carries
/// `hits`, so it can label the chips; history carried only chunk ids and lost the
/// citation numbers, so a reloaded page has nothing to render. This pins the
/// contract the page needs: every assistant record names its sources.
#[test]
fn history_keeps_the_file_a_citation_points_at() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, citing_models()).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let sid = v["id"].as_str().expect("id").to_string();

    let mut ws = WsClient::connect(port, &sid);
    ws.send_json(r#"{"type":"user_message","content":"what about memory safety?"}"#);
    loop {
        let frame = ws.recv_json();
        if frame["type"].as_str() == Some("answer_done") {
            assert_eq!(frame["citations"][0].as_u64(), Some(1), "{frame}");
            break;
        }
    }

    // What a reloaded page fetches: the record must stand on its own.
    let (status, body) = http_get(port, &format!("/api/session/{sid}/history"));
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let assistant = v
        .as_array()
        .expect("array")
        .iter()
        .find(|r| r["role"].as_str() == Some("assistant"))
        .expect("an assistant record");
    let sources = assistant["sources"]
        .as_array()
        .unwrap_or_else(|| panic!("the record must name its sources: {assistant}"));
    assert_eq!(sources.len(), 1, "{assistant}");
    assert_eq!(
        sources[0]["n"].as_u64(),
        Some(1),
        "citation number: {assistant}"
    );
    assert_eq!(
        sources[0]["path"].as_str(),
        Some("rust.md"),
        "file name, not just an id: {assistant}"
    );
    assert!(
        sources[0]["chunk_id"].as_i64().is_some(),
        "still clickable: {assistant}"
    );
}

/// Purpose: `/api/scan_log` returns the scan history, newest first, for the board.
///
/// The server runs a startup scan on spawn, so the board has at least one row;
/// a manual sync adds another named `manual`.
#[test]
fn scan_log_reports_recent_scans() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_get(port, "/api/scan_log");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let entries = v["entries"].as_array().expect("entries array");
    assert!(!entries.is_empty(), "the startup scan is logged: {body}");
    assert_eq!(entries[0]["trigger"].as_str(), Some("startup"), "{body}");
    assert!(entries[0]["ts"].as_i64().unwrap_or(0) > 0, "{body}");

    // A manual sync appends a `manual` row, newest first.
    let (status, _body) = http_post(port, "/api/sync");
    assert_eq!(status, 200);
    let (_s, body) = http_get(port, "/api/scan_log");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let entries = v["entries"].as_array().expect("entries array");
    assert_eq!(entries[0]["trigger"].as_str(), Some("manual"), "{body}");
    assert!(entries.len() >= 2, "startup + manual: {body}");
}

/// Purpose: Status counts the files on disk, so the page can say how complete the index is.
///
/// Reporting `files` alone answers "how many are indexed" but not "how many
/// exist", and the difference is the question the user actually asked.
#[test]
fn status_compares_the_index_with_the_files_on_disk() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    // seeded_root writes two markdown files and the server scanned them.
    assert_eq!(v["files"].as_u64(), Some(2), "{body}");
    assert_eq!(v["on_disk"].as_u64(), Some(2), "{body}");
    assert_eq!(v["in_sync"].as_u64(), Some(2), "{body}");
    assert_eq!(v["pending"].as_u64(), Some(0), "{body}");
    assert_eq!(v["complete"].as_bool(), Some(true), "{body}");

    // A file appearing behind the server's back must show up as pending, with
    // its name, so the page can tell the user which one.
    std::fs::write(root.join("new-note.md"), "# New\n\nwritten after startup\n").expect("write");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["on_disk"].as_u64(), Some(3), "{body}");
    assert_eq!(v["pending"].as_u64(), Some(1), "{body}");
    assert_eq!(v["complete"].as_bool(), Some(false), "{body}");
    assert_eq!(
        v["pending_paths"][0].as_str(),
        Some("new-note.md"),
        "{body}"
    );
}

/// Purpose: A file that cannot be indexed is reported skipped, with its reason.
///
/// Otherwise it would sit in `pending` forever and the line would never read
/// complete, which is how a status indicator becomes noise.
#[test]
fn status_reports_unindexable_files_as_skipped() {
    let root = seeded_root();
    std::fs::write(root.join("binary.md"), [0xff, 0xfe, 0x00, 0x01]).expect("write");
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["skipped"].as_u64(), Some(1), "{body}");
    assert_eq!(v["pending"].as_u64(), Some(0), "{body}");
    assert_eq!(
        v["skipped_files"][0]["path"].as_str(),
        Some("binary.md"),
        "{body}"
    );
    assert!(
        v["skipped_files"][0]["reason"].as_str().unwrap_or("").len() > 3,
        "the reason must be readable: {body}"
    );
}

/// Purpose: `POST /api/sync` repairs the drift the status just reported.
#[test]
fn sync_indexes_a_pending_file_and_clears_the_warning() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    std::fs::write(root.join("late.md"), "# Late\n\nadded while serving\n").expect("write");
    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["pending"].as_u64(), Some(1), "{body}");

    let (status, body) = http_post(port, "/api/sync");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["added"].as_u64(), Some(1), "{body}");
    assert_eq!(v["complete"].as_bool(), Some(true), "{body}");

    let (_s, body) = http_get(port, "/api/status");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["in_sync"].as_u64(), Some(3), "{body}");
    assert_eq!(v["complete"].as_bool(), Some(true), "{body}");
}

/// Purpose: The page shows the completeness counts and offers the sync action.
///
/// Structural, because the page is static HTML: the status line must render
/// `in_sync/on_disk`, and the not-complete state must be a button that opens the
/// list and can run `POST /api/sync`.
#[test]
fn page_shows_index_completeness_and_can_sync() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");
    assert!(
        body.contains("s.in_sync") && body.contains("s.on_disk"),
        "the status line counts what is indexed against what exists"
    );
    assert!(
        body.contains("/api/sync"),
        "the warning comes with the action that fixes it"
    );
    assert!(
        body.contains("pending_paths"),
        "the page can say which files are not indexed"
    );
}

/// Purpose: A panel the page opens is a panel it can close again.
///
/// The history board (spec: scan-log, "a collapsible board panel") opened the
/// right column and left it open: no ×, no second click, no key, so the only way
/// back was a reload. All three panels now open through one head carrying the
/// close button, `history` toggles itself, and `Escape` folds the column back.
/// Structural, because the page is static HTML.
#[test]
fn page_can_close_the_panel_it_opens() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");
    assert!(
        body.contains("function closePanel") && body.contains("p.classList.remove(\"open\")"),
        "closing must hide the column, not only empty it"
    );
    assert!(
        body.contains("x.onclick = closePanel"),
        "the panel head carries a close button"
    );
    for kind in ["history", "status", "chunk"] {
        assert!(
            body.contains(&format!("openPanel(\"{kind}\"")),
            "the {kind} panel opens through the shared head, so it can be closed"
        );
    }
    assert!(
        body.contains("panelIs(\"history\")"),
        "clicking history a second time closes the board"
    );
    assert!(
        body.contains("\"Escape\"") && body.contains("closePanel()"),
        "Escape closes the panel without the mouse"
    );
}

/// Purpose: The page shows a thinking bubble immediately and handles stage frames.
///
/// Without this the page is silent between the click and the first token — the
/// exact complaint. Structural, because the page is static HTML.
#[test]
fn page_shows_thinking_before_the_first_token() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (_status, body) = http_get(port, "/");
    assert!(body.contains("thinking"), "page has a thinking indicator");
    assert!(body.contains("\"stage\""), "page reacts to stage frames");
    assert!(
        body.contains("answer_done") && body.contains("m.answer"),
        "page replaces the preview with the validated answer"
    );
    assert!(
        body.contains("rec.sources"),
        "a reloaded page labels chips from history, not from a bare citation number"
    );
    assert!(
        body.contains("onerror"),
        "a dropped connection must not leave the bubble spinning"
    );
    // The server tags SSE frames with an `event:` name, so the browser fires a
    // named event, not the default "message". The page must register a listener
    // for those named events on the EventSource, not rely on `onmessage` alone —
    // otherwise the turn finishes server-side but the bubble spins until an F5
    // (the "stuck thinking" bug). Pin both the registration and the event list
    // so it cannot regress.
    assert!(
        body.contains("evtSource.addEventListener("),
        "the page must addEventListener on the EventSource for named events"
    );
    assert!(
        body.contains("[\"stage\", \"chunk\", \"answer_done\", \"error\"]"),
        "the named event list must cover stage/chunk/answer_done/error"
    );
    // A pause between chunks (or the gap before the first token) must not read
    // as "finished": the bubble carries a spinner for the whole turn, and only
    // answer_done / error / a dropped connection removes it. Pin the CSS hook,
    // the toggle, and the removal paths so it cannot regress.
    assert!(
        body.contains(".msg.assistant.live") && body.contains("@keyframes spin"),
        "the bubble carries a spinner while the turn is live"
    );
    assert!(
        body.contains("setLive(current, false)"),
        "the spinner comes off when the turn ends, not when the text pauses"
    );
}

/// Purpose: A stand-in panel: fixed answers, and a record of what it was asked to adopt.
///
/// # Contract
/// - **Serves:** `the_model_panel_answers_from_the_setup`, `saving_a_model_reloads_the_bar`.
/// - **Design:** `docs/design/web-surface.md` §6;
///   `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** the two tests below.
/// - **Down:** `loong_config::setup::ModelSetup`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
struct StubPanel {
    /// What `adopt` was asked for: (provider, model names), in call order.
    adopted: std::sync::Mutex<Vec<(String, Vec<String>)>>,
}

impl loong_config::setup::ModelSetup for StubPanel {
    /// Purpose: One configured model, so the panel opens with a row it can turn off.
    /// Contract: `GET /api/model/configured`'s answer (web-surface.md §6).
    fn configured(&self) -> serde_json::Value {
        serde_json::json!({"models": [
            {"name": "k3", "provider": "moonshot", "context_window": 131072}
        ]})
    }

    /// Purpose: One provider that wants a key, as the panel's dropdown needs it.
    /// Contract: `GET /api/model/providers`'s answer (web-surface.md §6).
    fn providers(&self) -> serde_json::Value {
        serde_json::json!({"providers": [
            {"id": "moonshot", "label": "Moonshot", "needs_key": true, "key_env": "MOONSHOT_API_KEY"}
        ]})
    }

    /// Purpose: Two offered models, so the panel has unticked rows to tick.
    /// Contract: `POST /api/model/probe`'s answer; writes nothing (web-surface.md §6).
    fn probe(&self, provider: &str, _key: &str) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({
            "provider": provider,
            "label": "Moonshot",
            "models": [
                {"name": "k3", "context_window": 131072},
                {"name": "k4", "context_window": null}
            ],
            "curated": false,
            "summary": "Moonshot: 2 models"
        }))
    }

    /// Purpose: Accept any selection and answer with it; `boom` refuses, as a bad key would.
    ///
    /// # Contract
    /// - **Serves:** `saving_a_model_reloads_the_bar`.
    /// - **Design:** `docs/design/web-surface.md` §6 (`model.add`: the list given is the list on).
    /// - **Up:** `/api/model/add`.
    /// - **Down:** nothing; it records the call for the assertion.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    fn adopt(
        &self,
        provider: &str,
        _key: &str,
        models: &[(String, Option<u64>)],
    ) -> Result<serde_json::Value, String> {
        if provider == "boom" {
            return Err("the provider refused the key".to_string());
        }
        let names: Vec<String> = models.iter().map(|(name, _)| name.clone()).collect();
        self.adopted
            .lock()
            .expect("adopted")
            .push((provider.to_string(), names));
        Ok(serde_json::json!({
            "provider": provider,
            "label": "Moonshot",
            "models": models
                .iter()
                .map(|(name, ctx)| serde_json::json!({"name": name, "context_window": ctx}))
                .collect::<Vec<_>>()
        }))
    }
}

/// Purpose: The panel's three read endpoints answer from the surface it was given, and a
/// surface without one answers "nothing configured" instead of failing (spec §10).
#[test]
fn the_model_panel_answers_from_the_setup() {
    let root = seeded_root();
    let panel = std::sync::Arc::new(StubPanel {
        adopted: std::sync::Mutex::new(Vec::new()),
    });
    let port = loong_kb::web::spawn_guarded_with(
        &root,
        "127.0.0.1",
        0,
        empty_models(),
        None,
        loong_kb::Surface {
            setup: Some(panel.clone()),
            reload: None,
        },
    )
    .expect("spawn");

    let (status, body) = http_get(port, "/api/model/configured");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"][0]["name"].as_str(), Some("k3"), "{body}");
    assert_eq!(
        v["models"][0]["provider"].as_str(),
        Some("moonshot"),
        "{body}"
    );

    let (_s, body) = http_get(port, "/api/model/providers");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["providers"][0]["id"].as_str(), Some("moonshot"), "{body}");
    assert_eq!(
        v["providers"][0]["needs_key"].as_bool(),
        Some(true),
        "{body}"
    );

    let (_s, body) = http_post_json(
        port,
        "/api/model/probe",
        r#"{"provider":"moonshot","key":"sk-test"}"#,
    );
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"].as_array().expect("array").len(), 2, "{body}");
    assert_eq!(v["models"][1]["name"].as_str(), Some("k4"), "{body}");

    // Nothing was written by a read: probing is a question, not a save.
    assert!(panel.adopted.lock().expect("adopted").is_empty());

    // The page itself carries the panel and talks to exactly those endpoints: the
    // button must exist, and it must not reach for a route the server does not have.
    let (_s, page) = http_get(port, "/");
    for needed in [
        // The button is built by the script, so pin the assignment, not an attribute.
        "add-model",
        "/api/model/configured",
        "/api/model/providers",
        "/api/model/probe",
        "/api/model/add",
    ] {
        assert!(page.contains(needed), "the page is missing {needed}");
    }

    // No surface: the page gets empty lists, not an error page.
    let bare = seeded_root();
    let port = loong_kb::web::spawn_guarded_with(
        &bare,
        "127.0.0.1",
        0,
        empty_models(),
        None,
        loong_kb::Surface::default(),
    )
    .expect("spawn");
    let (status, body) = http_get(port, "/api/model/configured");
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"].as_array().expect("array").len(), 0, "{body}");
    let (_s, body) = http_post_json(port, "/api/model/add", r#"{"provider":"x","models":[]}"#);
    assert!(body.contains("error"), "{body}");
}

/// Purpose: Saving writes through the surface and reloads this server's own model set, so
/// the bar and the next turn read what the panel just wrote (spec §10).
#[test]
fn saving_a_model_reloads_the_bar() {
    let root = seeded_root();
    let panel = std::sync::Arc::new(StubPanel {
        adopted: std::sync::Mutex::new(Vec::new()),
    });
    let port = loong_kb::web::spawn_guarded_with(
        &root,
        "127.0.0.1",
        0,
        empty_models(),
        None,
        loong_kb::Surface {
            setup: Some(panel.clone()),
            reload: Some(std::sync::Arc::new(|| {
                Ok(vec![loong_kb::models::ModelSlot {
                    name: "k4".to_string(),
                    model: std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                        loong_providers::ScriptedModel::saying("ok"),
                    )
                        as Box<dyn loong_providers::Model>)),
                }])
            })),
        },
    )
    .expect("spawn");

    let (status, body) = http_post_json(
        port,
        "/api/model/add",
        r#"{"provider":"moonshot","key":"sk-test","models":[{"name":"k4","context_window":null}]}"#,
    );
    assert_eq!(status, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"][0].as_str(), Some("k4"), "{body}");
    assert_eq!(
        panel.adopted.lock().expect("adopted").as_slice(),
        &[("moonshot".to_string(), vec!["k4".to_string()])]
    );

    // Another request — i.e. the bar — reads the reloaded set.
    let (_s, body) = http_get(port, "/api/models");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["models"][0]["name"].as_str(), Some("k4"), "{body}");
    assert_eq!(v["selected"].as_str(), Some("k4"), "{body}");

    // A refusal is the surface's error text on a 200, which the page shows as-is.
    let (_s, body) = http_post_json(port, "/api/model/add", r#"{"provider":"boom","models":[]}"#);
    assert!(
        body.contains("the provider refused the key"),
        "the surface's reason must reach the page: {body}"
    );
}

/// Purpose: One blocking HTTP PUT with a JSON body; returns (status, body).
///
/// # Contract
/// - **Serves:** the note-save tests.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** `note_edit_round_trip_over_http`.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_put_json(port: u16, path: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let mut req = format!(
        "PUT {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    req.push_str(body);
    stream.write_all(req.as_bytes()).expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).expect("read");
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    (status, body)
}

/// Purpose: Extract a string-valued JSON field without rounding its contents.
///
/// # Contract
/// - **Serves:** the note-version HTTP tests.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `note_tree_and_editor_round_trip_over_http`.
/// - **Down:** nothing; ASCII field extraction.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn json_string_field(body: &str, field: &str) -> String {
    let needle = format!("\"{field}\":\"");
    let rest = body
        .split_once(&needle)
        .unwrap_or_else(|| panic!("{field} must be a JSON string: {body}"))
        .1;
    rest.split_once('"')
        .unwrap_or_else(|| panic!("{field} has a closing quote: {body}"))
        .0
        .to_string()
}

/// Purpose: A note keeps its exact version through read, save, and a second save.
#[test]
fn note_tree_and_editor_round_trip_over_http() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");

    let (status, body) = http_get(port, "/api/notes");
    assert_eq!(status, 200, "tree: {body}");
    assert!(body.contains("\"rust.md\""), "tree lists rust.md: {body}");

    let (status, body) = http_get(port, "/api/note?path=rust.md");
    assert_eq!(status, 200, "read: {body}");
    assert!(body.contains("systems language"), "read content: {body}");
    let mtime = json_string_field(&body, "mtime");
    assert!(mtime.parse::<i64>().expect("a numeric token") > 0);

    let save =
        format!(r##"{{"path":"rust.md","content":"# Rust\n\nedited\n","mtime":"{mtime}"}}"##);
    let (status, body) = http_put_json(port, "/api/note", &save);
    assert_eq!(status, 200, "save: {body}");
    let saved_mtime = json_string_field(&body, "mtime");
    assert_eq!(
        fs::read_to_string(root.join("rust.md")).expect("read file"),
        "# Rust\n\nedited\n"
    );

    // Reuse the token from the response, exactly as the browser does. This is
    // the case that used to produce a false conflict when nanoseconds crossed
    // JSON as a JavaScript Number.
    let second = format!(
        r##"{{"path":"rust.md","content":"# Rust\n\nedited again\n","mtime":"{saved_mtime}"}}"##
    );
    let (status, body) = http_put_json(port, "/api/note", &second);
    assert_eq!(status, 200, "save again with the returned token: {body}");
    let saved_mtime = json_string_field(&body, "mtime");

    // A different, stale token is refused and the disk keeps the newer text.
    let stale = format!(
        r##"{{"path":"rust.md","content":"# Rust\n\nstale\n","mtime":"{}"}}"##,
        saved_mtime.parse::<i64>().expect("numeric token") - 1
    );
    let (status, body) = http_put_json(port, "/api/note", &stale);
    assert_eq!(status, 409, "stale save: {body}");
    assert_eq!(json_string_field(&body, "mtime"), saved_mtime);
    assert!(
        body.contains("edited again"),
        "conflict offers the disk text: {body}"
    );
    assert_eq!(
        fs::read_to_string(root.join("rust.md")).expect("read file"),
        "# Rust\n\nedited again\n"
    );
}

/// Purpose: The editor bundle is served from the binary with an immutable cache header.
#[test]
fn vendor_assets_are_served_from_the_binary() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, head, body) = http_get_raw(port, "/vendor/toastui-editor-all.min.js");
    assert_eq!(status, 200, "vendor js: {head}");
    assert!(
        head.to_lowercase().contains("immutable"),
        "cache header: {head}"
    );
    assert!(
        head.to_lowercase().contains("javascript"),
        "content type: {head}"
    );
    assert!(
        body.len() > 100_000,
        "the bundle looks empty: {} bytes",
        body.len()
    );
    let (status, _head, _body) = http_get_raw(port, "/vendor/nope.js");
    assert_eq!(status, 404);
}

/// Purpose: `/files/` serves a note's bytes and refuses a path that leaves the root.
#[test]
fn files_route_serves_notes_and_refuses_traversal() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, head, body) = http_get_raw(port, "/files/rust.md");
    assert_eq!(status, 200, "serve: {head}");
    assert!(body.starts_with(b"# Rust"));
    for attack in ["/files/..%2Frust.md", "/files/%2E%2E%2Fsecret.png"] {
        let (status, _head, _body) = http_get_raw(port, attack);
        assert!(
            status == 400 || status == 404,
            "{attack} should be refused, got {status}"
        );
    }
}

/// Purpose: The ZIP route answers a downloadable archive.
#[test]
fn zip_route_answers_an_attachment() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, head, body) = http_get_raw(port, "/api/notes/zip");
    assert_eq!(status, 200, "zip: {head}");
    assert!(
        head.to_lowercase().contains("application/zip"),
        "type: {head}"
    );
    assert!(
        head.to_lowercase().contains("attachment"),
        "disposition: {head}"
    );
    // A local file header starts the archive.
    assert_eq!(&body[..4], b"PK\x03\x04", "zip signature");
}

/// Purpose: Search finds a seeded note by body text and refuses an empty query.
#[test]
fn search_finds_a_seeded_note() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let _ = http_post(port, "/api/sync");
    let (status, body) = http_get(port, "/api/search?q=scripting");
    assert_eq!(status, 200, "search: {body}");
    assert!(body.contains("python.md"), "search hit: {body}");
    let (status, body) = http_get(port, "/api/search?q=");
    assert_eq!(status, 400, "empty query: {body}");
    assert!(body.contains("error"), "empty query message: {body}");
}

/// Purpose: The page carries the tree, the note panel and the vendored editor, and no CDN.
#[test]
fn the_page_has_the_tree_the_panel_and_the_vendored_editor() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, body) = http_get(port, "/");
    assert_eq!(status, 200);
    for needed in [
        "id=\"tree\"",
        "id=\"tree-body\"",
        // The root is a directory with no row, so its +File / +Dir live in the toolbar.
        "id=\"tree-new-note\"",
        "id=\"tree-new-dir\"",
        "id=\"note-panel\"",
        "id=\"note-body\"",
        "id=\"note-dockbar\"",
        "/vendor/toastui-editor-all.min.js",
        "/vendor/toastui-editor.min.css",
    ] {
        assert!(body.contains(needed), "the page is missing {needed}");
    }
    // Self-contained: the editor ships in the binary, so nothing is fetched.
    assert!(
        !body.contains("uicdn.toast.com"),
        "the page must not load a CDN"
    );
    assert!(!body.contains("unpkg.com") && !body.contains("cdn.jsdelivr.net"));
}

/// Purpose: A note and a directory can be created at the root, where there is no row to click.
#[test]
fn notes_and_directories_can_be_created_at_the_root() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");

    let (status, body) = http_post_json(port, "/api/note/new", r#"{"dir":"","name":"top"}"#);
    assert_eq!(status, 200, "create at root: {body}");
    assert!(body.contains("\"path\":\"top.md\""), "created path: {body}");
    assert!(root.join("top.md").is_file(), "the file exists on disk");

    let (status, body) = http_post_json(port, "/api/note/dir", r#"{"dir":"","name":"topdir"}"#);
    assert_eq!(status, 200, "create dir at root: {body}");
    assert!(root.join("topdir").is_dir());

    let (status, body) = http_get(port, "/api/notes");
    assert_eq!(status, 200);
    assert!(
        body.contains("\"top.md\""),
        "the tree shows the new note: {body}"
    );
    assert!(
        body.contains("\"topdir\""),
        "the tree shows the new directory: {body}"
    );
}

/// Purpose: The text of one CSS rule from the page, by exact selector prefix.
///
/// # Contract
/// - **Serves:** `the_note_panel_is_white_in_every_mode`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** the CSS test.
/// - **Down:** nothing; string slicing.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn css_rule(page: &str, selector: &str) -> String {
    let at = page
        .find(&format!("{selector} {{"))
        .unwrap_or_else(|| panic!("the page has no rule for {selector}"));
    let rest = &page[at..];
    let end = rest.find('}').expect("a rule has a closing brace");
    rest[..end].to_string()
}

/// Purpose: The note panel is one white palette, so 源码 / 富文本 / 预览 cannot disagree.
#[test]
fn the_note_panel_is_white_in_every_mode() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, page) = http_get(port, "/");
    assert_eq!(status, 200);

    // The panel and its chrome are white, not the dark page theme.
    let panel = css_rule(&page, "#note-panel");
    assert!(panel.contains("background:#fff"), "panel: {panel}");
    assert!(
        !panel.contains("var(--bg)"),
        "the panel is still dark: {panel}"
    );
    for chrome in [
        "#note-head",
        "#note-body",
        "#note-dockbar",
        "#note-conflict",
    ] {
        let rule = css_rule(&page, chrome);
        assert!(
            rule.contains("#fff") || rule.contains("#fff8e6"),
            "{chrome} is not a light surface: {rule}"
        );
        assert!(
            !rule.contains("var(--bg)") && !rule.contains("var(--panel)"),
            "{chrome} still uses the dark theme: {rule}"
        );
    }
    // The viewer renders into #note-body with no surface of its own, so the
    // preview-mode rule is what keeps it white and padded.
    let preview = css_rule(&page, "#note-panel[data-mode=\"preview\"] #note-body");
    assert!(
        preview.contains("padding"),
        "the viewer needs padding: {preview}"
    );
    // And the mode reaches the panel from the script, not from a stale attribute.
    assert!(page.contains("$(\"#note-panel\").dataset.mode = noteMode"));
}

/// Purpose: A pasted image uses main.py's URL and eight-hex name, and that URL serves the bytes.
#[test]
fn pasted_image_uses_the_legacy_url_and_can_be_displayed() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let pixels = b"png-bytes";
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let head = "POST /api/note/image?dir=AI&content_type=image%2Fpng HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: image/png\r\nConnection: close\r\nContent-Length: ";
    stream
        .write_all(format!("{head}{}\r\n\r\n", pixels.len()).as_bytes())
        .expect("write head");
    stream.write_all(pixels).expect("write image");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let body = response.split("\r\n\r\n").nth(1).expect("JSON body");
    let url = json_string_field(body, "url");
    let name = url
        .strip_prefix("/AI/.attachment/")
        .expect("a root-relative attachment URL, without /files/");
    assert_eq!(name.len(), 12, "eight hex characters plus .png: {name}");
    assert!(name.ends_with(".png"), "{name}");
    assert!(name[..8].chars().all(|c| c.is_ascii_hexdigit()), "{name}");

    let (status, _, bytes) = http_get_raw(port, &url);
    assert_eq!(status, 200, "the legacy URL must display the image: {url}");
    assert_eq!(bytes, pixels);
    let (status, _, _) = http_get_raw(port, &format!("/files{url}"));
    assert_eq!(status, 200, "existing /files/… notes remain readable");

    let (_status, page) = http_get(port, "/");
    assert!(page.contains("a clipboard paste has no filename"));
    assert!(page.contains("/^(blob|image)(\\.[a-z0-9]+)?$/i"));
    assert!(!page.contains("const name = blob.name || \"image.png\""));
}

/// Purpose: Every inline script in the served page is valid JavaScript, not Rust syntax.
#[test]
fn the_served_inline_script_parses_as_javascript() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, page) = http_get(port, "/");
    assert_eq!(status, 200);
    let start = page
        .find("<script>")
        .map(|at| at + "<script>".len())
        .expect("an inline script");
    let end = page[start..].find("</script>").expect("script end") + start;
    let script = &page[start..end];
    let node = std::env::var("KB_TEST_NODE").unwrap_or_else(|_| "node".to_string());
    let mut child = std::process::Command::new(node)
        .arg("--check")
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("Node.js is available for the browser-script syntax check");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script.as_bytes())
        .expect("write script");
    let output = child.wait_with_output().expect("Node.js syntax check");
    assert!(
        output.status.success(),
        "the browser will reject this inline script:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Purpose: The exact root-level URL main.py writes must return image bytes to a preview.
#[test]
fn the_root_attachment_url_used_by_main_py_serves_an_image() {
    let root = seeded_root();
    std::fs::create_dir_all(root.join(".attachment")).expect("attachment directory");
    std::fs::write(root.join(".attachment/b28fc57c.png"), b"real png bytes").expect("image");
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, headers, bytes) = http_get_raw(port, "/.attachment/b28fc57c.png");
    assert_eq!(
        status,
        200,
        "the exact reported URL must not be an error page: {headers} / {}",
        String::from_utf8_lossy(&bytes)
    );
    let headers = headers.to_ascii_lowercase();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("content-type: image/png"),
        "{headers}"
    );
    assert_eq!(bytes, b"real png bytes");
}

/// Purpose: main.py's root-looking link still shows an image stored beside a nested note.
#[test]
fn a_legacy_root_attachment_link_finds_the_unique_nested_image() {
    let root = seeded_root();
    std::fs::create_dir_all(root.join("AI/.attachment")).expect("attachment directory");
    std::fs::write(root.join("AI/.attachment/b28fc57c.png"), b"nested png").expect("image");
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, headers, bytes) = http_get_raw(port, "/.attachment/b28fc57c.png");
    assert_eq!(
        status,
        200,
        "main.py used this exact URL for a nested note: {headers} / {}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(headers.contains("image/png"));
    assert_eq!(bytes, b"nested png");
}

/// Purpose: A root-looking legacy link must not guess between duplicate attachments or expose other files.
#[test]
fn a_legacy_attachment_link_refuses_duplicates_and_non_attachments() {
    let root = seeded_root();
    for directory in ["AI/.attachment", "literature/.attachment"] {
        std::fs::create_dir_all(root.join(directory)).expect("attachment directory");
        std::fs::write(root.join(directory).join("same.png"), directory.as_bytes()).expect("image");
    }
    let port = loong_kb::web::spawn_on(&root, 0, empty_models()).expect("spawn");
    let (status, _, _) = http_get_raw(port, "/.attachment/same.png");
    assert_eq!(status, 404, "a duplicate filename is ambiguous");
    let (status, _, _) = http_get_raw(port, "/rust.md");
    assert_eq!(
        status, 404,
        "the catch-all must not become a public file server"
    );
}

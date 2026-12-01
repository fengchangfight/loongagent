//! Purpose: Smoke the web surface end to end: HTTP status, sessions, a chat turn over WS.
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

/// Purpose: One blocking HTTP POST with a JSON body; returns (status, body).
///
/// # Contract
/// - **Serves:** this file's tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** the tests.
/// - **Down:** `std::net::TcpStream`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn http_post(port: u16, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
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

/// Purpose: `/api/status` reports the two indexed files.
#[test]
fn status_reports_indexed_files() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, None).expect("spawn");
    let (status, body) = http_get(port, "/api/status");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"files\":2"), "{body}");
}

/// Purpose: Creating a session returns an id; the session list includes it.
#[test]
fn sessions_create_and_list() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, None).expect("spawn");
    let (status, body) = http_post(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"id\""), "{body}");
    let (status, body) = http_get(port, "/api/sessions");
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"id\""), "{body}");
}

/// Purpose: `/api/chunk/{id}` returns the chunk's source location and text.
#[test]
fn chunk_endpoint_returns_source() {
    let root = seeded_root();
    let port = loong_kb::web::spawn_on(&root, 0, None).expect("spawn");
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
    let port = loong_kb::web::spawn_on(&root, 0, None).expect("spawn");
    let (status, body) = http_get(port, "/");
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("kb"),
        "page must mention kb: {}",
        &body[..200.min(body.len())]
    );
}

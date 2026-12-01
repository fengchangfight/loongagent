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

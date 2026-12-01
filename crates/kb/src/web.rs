//! Purpose: The KB's HTTP + WebSocket surface: sessions, status, model selection, chunk preview, cited chat.
//!
//! # Contract
//! - **Serves:** the browser page — the whole interactive KB experience.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
//! - **Upstream:** `crate::serve` (and tests) start it.
//! - **Downstream:** `crate::index::Index`, `crate::session::SessionStore`,
//!   `crate::models::ModelSet`, `crate::chat::run_turn`, axum.
//! - **Verify:** `cargo test -p loong-kb --test web_smoke`.
//!
//! One axum app, bound to 127.0.0.1 only. The page is a single self-contained
//! HTML file (`include_str!`); no build step, no JS dependencies. Chat runs
//! over a WebSocket: the client sends `{type:"user_message",content}`, the
//! server streams `{type:"chunk",delta}` then closes the turn with
//! `{type:"answer_done",citations,hits,rewritten}` or `{type:"error",message}`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path as AxumPath, State, WebSocketUpgrade};
use axum::response::Html;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;

use crate::chat;
use crate::index::{Index, KbError};
use crate::models::ModelSet;
use crate::session::SessionStore;
use loong_providers::Model;

/// Purpose: The shared state every handler reaches for.
///
/// # Contract
/// - **Serves:** axum handlers.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `app`.
/// - **Down:** `Index`, `SessionStore`, `ModelSet`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Clone)]
pub struct AppState {
    /// The KB root the server was started on; the page shows it and the status reports it.
    pub root: Arc<PathBuf>,
    /// The index; handlers take the mutex per request.
    pub index: Arc<Mutex<Index>>,
    /// The session store.
    pub sessions: Arc<SessionStore>,
    /// The profile's models and the server-wide selection (spec §8); empty = search-only.
    pub models: Arc<Mutex<ModelSet>>,
}

/// Purpose: The axum router for the KB surface.
///
/// # Contract
/// - **Serves:** `spawn_on` and `serve_with_model`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `spawn_on`.
/// - **Down:** the handlers below.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_page))
        // The icon: both paths, because the browser asks for /favicon.ico by
        // itself and the page should not be the only thing that knows the name.
        .route(FAVICON_PATH, get(icon))
        .route("/favicon.ico", get(icon))
        .route("/api/status", get(status))
        .route("/api/sync", axum::routing::post(sync))
        .route("/api/models", get(list_models))
        .route("/api/models/select", axum::routing::post(select_model))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/:id", delete(delete_session))
        .route("/api/session/:id/history", get(session_history))
        .route("/api/chunk/:id", get(chunk_preview))
        .route("/ws/:id", get(ws_chat))
        .with_state(state)
}

/// Purpose: Start the server on 127.0.0.1 in the background; return the port bound.
///
/// # Contract
/// - **Serves:** tests and `crate::serve`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
///   (loopback only). Port 0 asks the OS for a free port.
/// - **Up:** `crate::serve`, `web_smoke` tests.
/// - **Down:** `app`, tokio.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub fn spawn_on(root: &Path, port: u16, models: ModelSet) -> Result<u16, KbError> {
    let mut index = Index::open(root)?;
    index.sync_scan(root)?;
    let sessions = SessionStore::new(root)?;
    let state = AppState {
        root: Arc::new(root.to_path_buf()),
        index: Arc::new(Mutex::new(index)),
        sessions: Arc::new(sessions),
        models: Arc::new(Mutex::new(models)),
    };
    // A background multi-thread runtime owns the server for the process's life.
    let (tx, rx) = std::sync::mpsc::channel::<Result<u16, String>>();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(e.to_string()));
                return;
            }
        };
        rt.block_on(async move {
            let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                Ok(l) => l,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            let bound = match listener.local_addr() {
                Ok(a) => a.port(),
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };
            let _ = tx.send(Ok(bound));
            let _ = axum::serve(listener, app(state)).await;
        });
    });
    rx.recv()
        .map_err(|e| KbError(e.to_string()))?
        .map_err(KbError)
}

/// Purpose: The icon the tab and the header show, as the PNG bytes themselves.
///
/// # Contract
/// - **Serves:** `icon`, for `/favicon.png` and `/favicon.ico`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `icon`.
/// - **Down:** the file `assets/favicon.png`, compiled in by `include_bytes!`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub const FAVICON: &[u8] = include_bytes!("../assets/favicon.png");

/// Purpose: The path the page names in `<link rel="icon">`.
///
/// # Contract
/// - **Serves:** the page markup and `icon`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `router`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub const FAVICON_PATH: &str = "/favicon.png";

/// Purpose: Answer a request for the icon, whichever of the two paths asked.
///
/// Browsers ask for `/favicon.ico` on their own when a page names no icon (and
/// some ask anyway), so both paths answer the same bytes: the tab should not
/// depend on the page having been right about the path.
///
/// # Contract
/// - **Serves:** the browser's icon request; the page's `<link rel="icon">`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `router`.
/// - **Down:** `FAVICON`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn icon() -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "image/png")], FAVICON)
}

/// Purpose: Serve the single-page chat UI.
/// Contract: `GET /`; the page is self-contained.
async fn index_page() -> Html<&'static str> {
    Html(include_str!("../assets/kb.html"))
}

/// Purpose: `{root, files, chunks, on_disk, pending, skipped, orphaned, complete, …}`.
///
/// The counts alone cannot say whether the index is complete, so this walks the
/// files on disk and compares (spec §8, Status). `files`/`chunks` stay for the
/// old line; `files` is what is indexed, `on_disk` what exists.
///
/// # Contract
/// - **Serves:** the page's status line (`GET /api/status`).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** `Index::{stats, completeness}`, `ModelSet`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn status(State(state): State<AppState>) -> Json<serde_json::Value> {
    // The completeness walk is blocking I/O (one stat per file). Off the async
    // threads, or a slow disk would stall a streaming answer in another tab.
    let body = tokio::task::spawn_blocking(move || {
        let index = state.index.lock().expect("index");
        let stats = index.stats();
        let c = index.completeness(&state.root).unwrap_or_default();
        drop(index);
        let models = state.models.lock().expect("models");
        serde_json::json!({
            "root": state.root.display().to_string(),
            "files": stats.files,
            "chunks": stats.chunks,
            // How complete the index is: counted against the files on disk, not
            // guessed (spec §8, Status).
            "on_disk": c.on_disk,
            "in_sync": c.in_sync,
            "pending": c.pending,
            "pending_paths": c.pending_paths,
            "skipped": c.skipped,
            "skipped_files": c.skipped_files.iter().map(|s| serde_json::json!({
                "path": s.path,
                "reason": s.reason,
            })).collect::<Vec<_>>(),
            "orphaned": c.orphaned,
            "orphaned_paths": c.orphaned_paths,
            "complete": c.complete(),
            "indexing": false,
            "model_configured": !models.is_empty(),
            "model": models.selected_name(),
        })
    })
    .await;
    Json(body.unwrap_or_else(|_| serde_json::json!({ "error": "status task failed" })))
}

/// Purpose: Run one scan now, so a drifted index can be repaired from the page.
///
/// A warning the user cannot act on is a permanent worry, so the status line's
/// "not complete" state comes with this (spec §8, Status). It takes the same
/// index mutex a turn does, so it cannot interleave with one.
///
/// # Contract
/// - **Serves:** the page's "sync now" button (`POST /api/sync`).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** `Index::sync_scan`, `Index::completeness`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn sync(State(state): State<AppState>) -> Json<serde_json::Value> {
    // A full scan can take seconds at the §12 ceiling; on an async worker it
    // would stall every other request, including a streaming answer.
    let body = tokio::task::spawn_blocking(move || {
        let mut index = state.index.lock().expect("index");
        let report = match index.sync_scan(&state.root) {
            Ok(r) => r,
            Err(e) => return serde_json::json!({ "error": e.to_string() }),
        };
        let c = index.completeness(&state.root).unwrap_or_default();
        let stats = index.stats();
        serde_json::json!({
            "added": report.added,
            "updated": report.updated,
            "removed": report.removed,
            "skipped": report.skipped,
            "files": stats.files,
            "chunks": stats.chunks,
            "on_disk": c.on_disk,
            "in_sync": c.in_sync,
            "pending": c.pending,
            "complete": c.complete(),
        })
    })
    .await;
    Json(body.unwrap_or_else(|_| serde_json::json!({ "error": "sync task failed" })))
}

/// Purpose: The model bar's data: every profile model and the one selected.
///
/// # Contract
/// - **Serves:** the page's model bar (`GET /api/models`).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
///   (`{models:[{name}], selected}`).
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** `ModelSet::names`, `selected_name`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn list_models(State(state): State<AppState>) -> Json<serde_json::Value> {
    let models = state.models.lock().expect("models");
    let names: Vec<serde_json::Value> = models
        .names()
        .into_iter()
        .map(|name| serde_json::json!({ "name": name }))
        .collect();
    Json(serde_json::json!({
        "models": names,
        "selected": models.selected_name(),
        "configured": !models.is_empty(),
    }))
}

/// Purpose: The body of `POST /api/models/select`.
///
/// # Contract
/// - **Serves:** `select_model`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `select_model`.
/// - **Down:** serde.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct SelectBody {
    name: String,
}

/// Purpose: Switch the server-wide selected model; an unknown name changes nothing.
/// Contract: `POST /api/models/select {name}`; the choice is shared by every tab (spec §8).
async fn select_model(
    State(state): State<AppState>,
    Json(body): Json<SelectBody>,
) -> Json<serde_json::Value> {
    let mut models = state.models.lock().expect("models");
    match models.select(&body.name) {
        Ok(()) => Json(serde_json::json!({ "selected": models.selected_name() })),
        Err(e) => Json(serde_json::json!({ "error": e })),
    }
}

/// Purpose: The session list for the sidebar.
/// Contract: `GET /api/sessions`.
async fn list_sessions(State(state): State<AppState>) -> Json<serde_json::Value> {
    let sessions = state.sessions.list().unwrap_or_default();
    Json(serde_json::json!(sessions))
}

/// Purpose: Create a session and return its meta.
/// Contract: `POST /api/sessions`.
async fn create_session(State(state): State<AppState>) -> Json<serde_json::Value> {
    match state.sessions.create() {
        Ok(meta) => Json(serde_json::json!(meta)),
        Err(e) => Json(serde_json::json!({ "error": e.to_string() })),
    }
}

/// Purpose: Delete a session.
/// Contract: `DELETE /api/sessions/{id}`.
async fn delete_session(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Json<serde_json::Value> {
    match state.sessions.delete(&id) {
        Ok(()) => Json(serde_json::json!({ "ok": true })),
        Err(e) => Json(serde_json::json!({ "error": e.to_string() })),
    }
}

/// Purpose: A session's records for the history view.
/// Contract: `GET /api/session/{id}/history`.
async fn session_history(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Json<serde_json::Value> {
    let records = state.sessions.history(&id).unwrap_or_default();
    Json(serde_json::json!(records))
}

/// Purpose: One chunk's text and source lines, live from the file when possible.
///
/// # Contract
/// - **Serves:** `GET /api/chunk/:id` — reads the file at the recorded lines;
///   when the file changed under the index, falls back to the stored text with
///   `"stale": true` (spec §8).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `app`.
/// - **Down:** `Index::chunk_by_id`, `fs_read_lines`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn chunk_preview(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<i64>,
) -> Json<serde_json::Value> {
    let hit = {
        let index = state.index.lock().expect("index");
        index.chunk_by_id(id)
    };
    let Some(hit) = hit else {
        return Json(serde_json::json!({ "error": "no such chunk" }));
    };
    // Try the live file first: the lines the chunk recorded, re-read now.
    let live = fs_read_lines(&state.root, &hit.path, hit.start_line, hit.end_line);
    let (text, stale) = match live {
        Some(text) if !text.trim().is_empty() => (text, false),
        _ => (hit.text.clone(), true),
    };
    Json(serde_json::json!({
        "chunk_id": hit.chunk_id,
        "path": hit.path,
        "heading_path": hit.heading_path,
        "text": text,
        "start_line": hit.start_line,
        "end_line": hit.end_line,
        "stale": stale,
    }))
}

/// Purpose: Read lines `start..=end` (1-based, inclusive) from `<root>/<rel>`.
/// Contract: `chunk_preview`; `None` on any io failure.
fn fs_read_lines(root: &Path, rel: &str, start: u32, end: u32) -> Option<String> {
    let content = std::fs::read_to_string(root.join(rel)).ok()?;
    let lines: Vec<&str> = content.split('\n').collect();
    if start == 0 || start as usize > lines.len() {
        return None;
    }
    let s = (start - 1) as usize;
    let e = (end as usize).min(lines.len());
    Some(lines[s..e].join("\n"))
}

/// Purpose: The chat WebSocket: one turn per client message.
/// Contract: `WS /ws/{id}`; upgrades then runs `chat_loop`.
async fn ws_chat(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> axum::response::Response {
    ws.on_upgrade(move |socket| chat_loop(socket, state, id))
}

/// Purpose: The per-connection loop: read a question, stream the answer, repeat.
///
/// # Contract
/// - **Serves:** `ws_chat`; one turn at a time, the connection closes on error.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `ws_chat`.
/// - **Down:** `chat::run_turn` (via `spawn_blocking`).
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn chat_loop(mut socket: WebSocket, state: AppState, session_id: String) {
    /// Purpose: The client's one message shape; anything else is an error frame back.
    ///
    /// # Contract
    /// - **Serves:** `chat_loop`'s parse step.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `chat_loop`.
    /// - **Down:** serde.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    #[derive(Deserialize)]
    struct In {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        content: String,
    }
    while let Some(Ok(msg)) = futures::StreamExt::next(&mut socket).await {
        let Message::Text(text) = msg else { continue };
        let parsed: Result<In, _> = serde_json::from_str(&text);
        let Ok(input) = parsed else { continue };
        if input.kind != "user_message" {
            continue;
        }
        let state = state.clone();
        let sid = session_id.clone();
        let question = input.content.clone();
        // run_turn is blocking (sync model calls): run it off the async threads.
        // Frames must reach the browser *while* it runs (spec §8), so the blocking
        // side pushes events into a channel and this loop forwards them at once —
        // collecting them and replaying at the end is the bug this replaced.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<TurnEvent>(64);
        let task = tokio::task::spawn_blocking(move || {
            let index = state.index.lock().expect("index").clone_for_turn();
            let tx = tx;
            // A closed channel means the browser went away; the turn still runs to
            // completion so the session keeps a record of the answer.
            let emit = |evt: TurnEvent| {
                let _ = tx.blocking_send(evt);
            };
            // The selection is server-wide (spec §8): read it per turn, so a
            // switch made in another tab applies to the next question here.
            // Only this model is locked for the turn, never the set.
            let model_arc = state.models.lock().expect("models").selected_model();
            let mut guard = model_arc.as_ref().map(|m| m.lock().expect("model"));
            // One reborrow: MutexGuard → Box<dyn Model> → dyn Model.
            let model_ref: Option<&mut dyn Model> = match guard.as_mut() {
                Some(g) => {
                    let boxed: &mut Box<dyn Model> = &mut **g;
                    Some(boxed.as_mut())
                }
                None => None,
            };
            chat::run_turn(
                &index,
                &state.sessions,
                &sid,
                model_ref,
                &question,
                &mut |stage| emit(TurnEvent::Stage(stage.as_str().to_string())),
                &mut |delta| emit(TurnEvent::Delta(delta.to_string())),
            )
        });

        // Forward each event as it happens; the channel closes when run_turn returns.
        while let Some(evt) = rx.recv().await {
            let frame = match evt {
                TurnEvent::Stage(stage) => serde_json::json!({
                    "type": "stage",
                    "stage": stage,
                }),
                TurnEvent::Delta(delta) => serde_json::json!({
                    "type": "chunk",
                    "delta": delta,
                }),
            };
            if socket
                .send(Message::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                // Keep the turn running; stopping the forwarder is enough.
                break;
            }
        }
        let outcome = task.await;
        match outcome {
            Ok(Ok(turn)) => {
                let done = serde_json::json!({
                    "type": "answer_done",
                    // The validated answer: the page replaces the preview with it,
                    // so stripped citation markers cannot linger on screen.
                    "answer": turn.answer,
                    "citations": turn.citations,
                    // What each citation points at, number and file together. The
                    // page labels chips from this alone, so the live view and a
                    // reloaded one render the same way (spec §8, §9).
                    "sources": turn.citations.iter().filter_map(|n| {
                        turn.hits.get(n - 1).map(|h| serde_json::json!({
                            "n": n,
                            "chunk_id": h.chunk_id,
                            "path": h.path,
                            "heading_path": h.heading_path,
                        }))
                    }).collect::<Vec<_>>(),
                    "rewritten": turn.rewritten,
                    "had_hits": turn.had_hits,
                    "hits": turn.hits.iter().map(|h| serde_json::json!({
                        "chunk_id": h.chunk_id,
                        "path": h.path,
                        "heading_path": h.heading_path,
                        "start_line": h.start_line,
                        "end_line": h.end_line,
                    })).collect::<Vec<_>>(),
                });
                let _ = socket.send(Message::Text(done.to_string().into())).await;
            }
            Ok(Err(e)) => {
                let frame = serde_json::json!({ "type": "error", "message": e.to_string() });
                let _ = socket.send(Message::Text(frame.to_string().into())).await;
            }
            Err(_) => return,
        }
    }
}

/// Purpose: One progress event from the blocking turn to the async forwarding loop.
///
/// # Contract
/// - **Serves:** `chat_loop`; the reason a chunk is not replayed after the turn.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `chat_loop`'s `spawn_blocking` closure.
/// - **Down:** `chat::Stage`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
enum TurnEvent {
    /// A `stage` frame: which part of the turn is running.
    Stage(String),
    /// A `chunk` frame: answer text as the model wrote it.
    Delta(String),
}

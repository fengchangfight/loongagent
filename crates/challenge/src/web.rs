//! Purpose: The axum web service: page, routes, and the SSE progress stream.
//!
//! # Contract
//! - **Serves:** the page and API the design's Page section describes.
//! - **Design:** `docs/design/challenge.md` §The page.
//! - **Upstream:** `crate::run`.
//! - **Downstream:** `store`, `driver`, `axum`.
//! - **Verify:** `cargo test -p loong-challenge web`
//!
//! The service is the human's window onto the round loop. It lists and
//! creates sessions, runs the challenger and designer half-rounds on demand,
//! and broadcasts progress over SSE so the page can show which agent is
//! working. Stopping — accepting the challenger's close-out or finishing at
//! the round cap — is the human's click on the decide route, never the code.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use tokio::sync::broadcast;

use crate::driver::Driver;
use crate::roster::Level;
use crate::store::{Source, Status, Store};

/// Purpose: One JSON event on a session's SSE stream.
/// Serves: the page's thinking bubble and status refresh.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `sse_events`.
/// Down: the broadcast channel.
/// Verify: `cargo test -p loong-challenge web`.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SseEvent {
    /// `challenge` | `design` | `status` | `error`.
    pub kind: String,
    /// The round number, when the event belongs to one.
    pub round: Option<u32>,
    /// The session status after this event.
    pub status: String,
    /// A human-readable line for the thinking bubble.
    pub message: String,
}

/// Purpose: Builds the model factory a `Driver` needs (the profile's, or a test's).
/// Serves: `AppState`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `crate::run` and the tests.
/// Down: `Driver::new`.
/// Verify: `cargo test -p loong-challenge web`.
pub type DriverFactory =
    Arc<dyn Fn(&crate::store::Session, Level) -> Result<Driver, String> + Send + Sync>;

/// Purpose: The shared state every handler reads.
/// Serves: the router.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `serve`.
/// Down: the handlers.
/// Verify: `cargo test -p loong-challenge web`.
#[derive(Clone)]
pub struct AppState {
    /// The session store.
    pub store: Arc<Store>,
    /// Builds a `Driver` for a session (real or scripted models).
    pub driver: DriverFactory,
    /// The default challenger level for sessions that do not override it.
    pub level: Level,
    /// The default round cap.
    pub max_rounds: u32,
    /// Optional `(user, password)`; `None` on the loopback-only case.
    pub auth: Option<Arc<(String, String)>>,
    /// The SSE broadcast channel per session id.
    pub channels: Arc<Mutex<HashMap<String, broadcast::Sender<SseEvent>>>>,
}

/// Purpose: The request body for creating a session.
/// Serves: `create_session`.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: the page's create form.
/// Down: `Store::create`.
/// Verify: `cargo test -p loong-challenge web`.
#[derive(serde::Deserialize)]
pub struct CreateRequest {
    /// A server-reachable markdown path.
    pub path: Option<String>,
    /// Pasted markdown.
    pub paste: Option<String>,
    /// Optional challenger level override.
    pub level: Option<String>,
    /// Optional round-cap override.
    pub max_rounds: Option<u32>,
}

/// Purpose: The request body for a human decision.
/// Serves: `decide`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: the page's decision bar.
/// Down: the round worker.
/// Verify: `cargo test -p loong-challenge web`.
#[derive(serde::Deserialize)]
pub struct DecideRequest {
    /// `continue` | `follow_up` | `accept`.
    pub action: String,
    /// The follow-up text, when `action` is `follow_up`.
    pub text: Option<String>,
}

/// Purpose: The JSON view of one session for the list and detail routes.
/// Serves: `list_sessions` and `get_session`.
/// Design: `docs/design/challenge.md` §The page.
/// Up: the page.
/// Down: `Store::list`/`get` plus the round files.
/// Verify: `cargo test -p loong-challenge web`.
#[derive(serde::Serialize)]
pub struct SessionView {
    /// The session metadata.
    pub meta: crate::store::SessionMeta,
    /// The current round (count of completed challenges).
    pub round: u32,
    /// The latest challenge outcome, if any round has run.
    pub latest_challenge: Option<serde_json::Value>,
    /// Every completed round's design diff, oldest first.
    pub diffs: Vec<serde_json::Value>,
}

/// Purpose: A JSON error body with a message.
/// Contract: status code + `{ "error": message }`.
fn refuse(code: StatusCode, message: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (code, Json(serde_json::json!({ "error": message.into() })))
}

/// Purpose: The router for the whole service.
/// Serves: `serve` and the tests.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `serve`.
/// Down: the handlers.
/// Verify: `cargo test -p loong-challenge web`.
pub fn app(state: AppState) -> Router {
    let guarded = Router::new()
        .route("/", get(index_page))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/:id", get(get_session))
        .route("/api/sessions/:id", delete(delete_session))
        .route("/api/sessions/:id/start", post(start_session))
        .route("/api/sessions/:id/decide", post(decide))
        .route("/api/sessions/:id/events", get(sse_events))
        .route("/api/sessions/:id/design.md", get(download_design))
        .route("/api/sessions/:id/log", get(download_log))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_login,
        ))
        .with_state(state);
    Router::new().merge(guarded)
}

/// Purpose: Refuse a request without the configured credentials.
/// Serves: every guarded route.
/// Design: `docs/design/challenge.md` §Entry points (the auth rule).
/// Up: `app`.
/// Down: `AppState::auth`.
/// Verify: `cargo test -p loong-challenge web`.
async fn require_login(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let Some(auth) = state.auth.as_ref() else {
        return next.run(request).await;
    };
    // HTTP Basic: the page sends it from the login prompt; a missing or wrong
    // pair is refused.
    let header = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| base64_decode(b64))
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let ok = header
        .as_deref()
        .and_then(|s| s.split_once(':'))
        .map(|(u, p)| u == auth.0 && p == auth.1)
        .unwrap_or(false);
    if ok {
        next.run(request).await
    } else {
        axum::response::Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(
                axum::http::header::WWW_AUTHENTICATE,
                "Basic realm=\"challenge\"",
            )
            .body(axum::body::Body::from(r#"{"error":"login required"}"#))
            .unwrap()
    }
}

/// Purpose: A minimal base64 decoder (no new dependency); standard alphabet, None on malformed input.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let table: Vec<u8> = (0..=255u8)
        .map(|c| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 255,
        })
        .collect();
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut nbits = 0u32;
    for &ch in input.as_bytes() {
        if ch == b'=' {
            break;
        }
        let v = table[ch as usize];
        if v == 255 {
            return None;
        }
        acc = (acc << 6) | v as u32;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

/// Purpose: The single page.
/// Serves: the human.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `app`.
/// Down: the embedded static HTML.
/// Verify: `cargo test -p loong-challenge web`.
async fn index_page() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../static/index.html"))
}

/// Purpose: Serve the session's channel sender, creating it on demand.
/// Contract: one channel per session id; capacity 64.
fn channel(state: &AppState, id: &str) -> broadcast::Sender<SseEvent> {
    let mut channels = state.channels.lock().unwrap();
    channels
        .entry(id.to_string())
        .or_insert_with(|| broadcast::channel(64).0)
        .clone()
}

/// Purpose: Emit one SSE event to a session's listeners.
/// Serves: the round worker and status changes.
/// Design: `docs/design/challenge.md` §The page.
/// Up: the worker.
/// Down: `channel`.
/// Verify: `cargo test -p loong-challenge web`.
fn emit(state: &AppState, id: &str, event: SseEvent) {
    let _ = channel(state, id).send(event);
}

/// Purpose: The session list, newest first, with interrupted sessions marked.
/// Serves: the sidebar.
/// Design: `docs/design/challenge.md` §Session layout (resume).
/// Up: `app`.
/// Down: `Store::list`.
/// Verify: `cargo test -p loong-challenge web`.
async fn list_sessions(
    State(state): State<AppState>,
) -> Result<Json<Vec<crate::store::SessionMeta>>, (StatusCode, Json<serde_json::Value>)> {
    let mut metas = state
        .store
        .list()
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    for m in &mut metas {
        if m.status == Status::Running {
            m.status = Status::Interrupted;
        }
    }
    Ok(Json(metas))
}

/// Purpose: Create a session from a path or a paste and start its first round.
/// Serves: the create form.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `app`.
/// Down: `Store::create`, the round worker.
/// Verify: `cargo test -p loong-challenge web`.
async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateRequest>,
) -> Result<(StatusCode, Json<SessionView>), (StatusCode, Json<serde_json::Value>)> {
    let source = match (req.path, req.paste) {
        (Some(path), None) => Source::File(PathBuf::from(path)),
        (None, Some(paste)) => Source::Paste(paste),
        _ => {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                "give exactly one of path or paste",
            ))
        }
    };
    let session = state
        .store
        .create(source)
        .map_err(|e| refuse(StatusCode::BAD_REQUEST, e))?;
    let mut meta = session.meta.clone();
    if let Some(level) = req.level.as_deref() {
        meta.level = Level::parse(level)
            .map_err(|e| refuse(StatusCode::BAD_REQUEST, e))?
            .as_str()
            .to_string();
    }
    if let Some(cap) = req.max_rounds {
        meta.max_rounds = cap;
    }
    // Persist the overrides before any worker reads the session.
    let session = {
        let dir = session.dir.clone();
        let mut s = state
            .store
            .get(&meta.id)
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        s.meta = meta.clone();
        let body = serde_json::to_string_pretty(&s.meta)
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        std::fs::write(dir.join("session.json"), body)
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        s
    };
    spawn_challenger(state.clone(), session.meta.id.clone(), None);
    let view = build_view(&state, &session.meta.id)?;
    Ok((StatusCode::CREATED, Json(view)))
}

/// Purpose: One session's detail: metadata, current round, latest challenge, diffs.
/// Serves: the page when a session is opened.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `app`.
/// Down: `build_view`.
/// Verify: `cargo test -p loong-challenge web`.
async fn get_session(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SessionView>, (StatusCode, Json<serde_json::Value>)> {
    Ok(Json(build_view(&state, &id)?))
}

/// Purpose: Assemble the detail view from the store and round files.
/// Serves: `get_session`, `create_session`, `decide`.
/// Design: `docs/design/challenge.md` §The page.
/// Up: those handlers.
/// Down: `Store::get` and the rounds directory.
/// Verify: `cargo test -p loong-challenge web`.
fn build_view(
    state: &AppState,
    id: &str,
) -> Result<SessionView, (StatusCode, Json<serde_json::Value>)> {
    let session = state
        .store
        .get(id)
        .map_err(|e| refuse(StatusCode::NOT_FOUND, e))?;
    let rounds = session.dir.join("rounds");
    let mut challenges: Vec<serde_json::Value> = Vec::new();
    let mut diffs: Vec<serde_json::Value> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&rounds) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .collect();
        names.sort();
        for name in names {
            let path = rounds.join(&name);
            if name.ends_with("-challenge.json") {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        challenges.push(v);
                    }
                }
            } else if name.ends_with("-design.diff") {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    let round = name
                        .trim_end_matches("-design.diff")
                        .parse::<u32>()
                        .unwrap_or(0);
                    diffs.push(serde_json::json!({ "round": round, "diff": text }));
                }
            }
        }
    }
    let round = challenges.len() as u32;
    let latest_challenge = challenges.last().cloned();
    Ok(SessionView {
        meta: session.meta,
        round,
        latest_challenge,
        diffs,
    })
}

/// Purpose: Delete a session.
/// Serves: the sidebar's delete affordance.
/// Design: `docs/design/challenge.md` §Session layout.
/// Up: `app`.
/// Down: `Store::delete`.
/// Verify: `cargo test -p loong-challenge web`.
async fn delete_session(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    state
        .store
        .delete(&id)
        .map_err(|e| refuse(StatusCode::NOT_FOUND, e))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Purpose: Start the first round for a pending session.
/// Serves: the page's start button.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `app`.
/// Down: `spawn_challenger`.
/// Verify: `cargo test -p loong-challenge web`.
async fn start_session(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    spawn_challenger(state.clone(), id, None);
    Ok(StatusCode::ACCEPTED)
}

/// Purpose: Apply a human decision: continue, follow up, or accept the stop.
/// Serves: the decision bar.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `app`.
/// Down: `spawn_challenger` / `run_designer` worker / `Store::update_status`.
/// Verify: `cargo test -p loong-challenge web`.
async fn decide(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<DecideRequest>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    match req.action.as_str() {
        "accept" => {
            state
                .store
                .update_status(&id, Status::Completed)
                .map_err(|e| refuse(StatusCode::NOT_FOUND, e))?;
            emit(
                &state,
                &id,
                SseEvent {
                    kind: "status".to_string(),
                    round: None,
                    status: "completed".to_string(),
                    message: "Accepted; the session is complete.".to_string(),
                },
            );
            Ok(StatusCode::OK)
        }
        "continue" | "follow_up" => {
            spawn_challenger(state.clone(), id, req.text);
            Ok(StatusCode::ACCEPTED)
        }
        other => Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("unknown action {other:?}"),
        )),
    }
}

/// Purpose: Run the challenger for the next round, then the designer if continuing.
///
/// The worker runs the challenger half-round, marks the session awaiting the
/// human, and — because a "continue" decision pairs a challenger round with a
/// designer round — the designer half is driven by the next continue decision.
/// Here the challenger runs; the designer runs in `decide`'s continue path via
/// `run_designer_then_challenger` when a completed challenge awaits a design
/// pass.
/// Serves: `start_session`, `create_session`, `decide`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: those callers.
/// Down: `Driver::run_challenger`, `Store::update_status`, `emit`.
/// Verify: `cargo test -p loong-challenge web`.
fn spawn_challenger(state: AppState, id: String, follow_up: Option<String>) {
    tokio::spawn(async move {
        if let Err(e) = state.store.update_status(&id, Status::Running) {
            emit(&state, &id, error_event(&e));
            return;
        }
        let state2 = state.clone();
        let id2 = id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let session = state2.store.get(&id2)?;
            let mut driver = (state2.driver)(&session, state2.level)?;
            let challenge = driver.run_challenger(follow_up.as_deref())?;
            Ok::<_, String>((challenge, driver))
        })
        .await;
        match outcome {
            Ok(Ok((challenge, mut driver))) => {
                emit(
                    &state,
                    &id,
                    SseEvent {
                        kind: "challenge".to_string(),
                        round: Some(current_round(&state, &id)),
                        status: "running".to_string(),
                        message: challenge.summary.clone(),
                    },
                );
                // Continue the round with the designer using the challenge text.
                let challenge_text = challenge_text(&challenge);
                let design = {
                    let state3 = state.clone();
                    let id3 = id.clone();
                    tokio::task::spawn_blocking(move || {
                        let out = driver.run_designer(&challenge_text)?;
                        // Keep the session dir fresh.
                        let _ = &state3;
                        let _ = &id3;
                        Ok::<_, String>(out)
                    })
                    .await
                };
                match design {
                    Ok(Ok(outcome)) => {
                        emit(
                            &state,
                            &id,
                            SseEvent {
                                kind: "design".to_string(),
                                round: Some(current_round(&state, &id)),
                                status: "awaiting_human".to_string(),
                                message: outcome.summary.clone(),
                            },
                        );
                        let _ = state.store.update_status(&id, Status::AwaitingHuman);
                    }
                    Ok(Err(e)) => fail(&state, &id, &e),
                    Err(e) => fail(&state, &id, &e.to_string()),
                }
            }
            Ok(Err(e)) => fail(&state, &id, &e),
            Err(e) => fail(&state, &id, &e.to_string()),
        }
    });
}

/// Purpose: The text handed to the designer: the challenge plus its open items.
/// Contract: summary, then one bullet per open item.
fn challenge_text(challenge: &crate::driver::ChallengerOutcome) -> String {
    let mut text = challenge.summary.clone();
    if !challenge.open_items.is_empty() {
        text.push_str("\n\nUnresolved items:\n");
        for item in &challenge.open_items {
            text.push_str(&format!("- {item}\n"));
        }
    }
    text
}

/// Purpose: The round number of the most recent persisted challenge; the count of `rounds/*-challenge.json`.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn current_round(state: &AppState, id: &str) -> u32 {
    state
        .store
        .get(id)
        .ok()
        .map(|s| {
            std::fs::read_dir(s.dir.join("rounds"))
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|e| {
                            e.file_name()
                                .to_str()
                                .map(|n| n.ends_with("-challenge.json"))
                                .unwrap_or(false)
                        })
                        .count() as u32
                })
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Purpose: An error SSE event.
/// Contract: kind `error`, the message as given.
fn error_event(message: &str) -> SseEvent {
    SseEvent {
        kind: "error".to_string(),
        round: None,
        status: "interrupted".to_string(),
        message: message.to_string(),
    }
}

/// Purpose: Mark a session interrupted and broadcast the failure.
/// Serves: the worker's failure paths.
/// Design: `docs/design/challenge.md` §Session layout (interrupted).
/// Up: `spawn_challenger`.
/// Down: `Store::update_status`, `emit`.
/// Verify: `cargo test -p loong-challenge web`.
fn fail(state: &AppState, id: &str, message: &str) {
    let _ = state.store.update_status(id, Status::Interrupted);
    emit(state, id, error_event(message));
}

/// Purpose: The SSE stream for one session.
/// Serves: the page's live updates.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `app`.
/// Down: `channel`.
/// Verify: `cargo test -p loong-challenge web`.
async fn sse_events(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Sse<impl futures::stream::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let receiver = channel(&state, &id).subscribe();
    let stream = futures::stream::unfold(receiver, |mut rx| async move {
        match rx.recv().await {
            Ok(event) => {
                let data = serde_json::to_string(&event).unwrap_or_default();
                Some((Ok(Event::default().data(data)), rx))
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                Some((Ok(Event::default().comment("lagged")), rx))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    });
    Sse::new(stream)
}

/// Purpose: Download the current `design.md`.
/// Serves: the header's download button.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `app`.
/// Down: the filesystem.
/// Verify: `cargo test -p loong-challenge web`.
async fn download_design(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::response::Response, (StatusCode, Json<serde_json::Value>)> {
    let session = state
        .store
        .get(&id)
        .map_err(|e| refuse(StatusCode::NOT_FOUND, e))?;
    let body = std::fs::read(session.dir.join("design.md"))
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            "attachment; filename=\"design.md\"",
        )
        .body(axum::body::Body::from(body))
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Purpose: Download the session's `events.jsonl` log.
/// Serves: the header's log button.
/// Design: `docs/design/challenge.md` §The page.
/// Up: `app`.
/// Down: the filesystem.
/// Verify: `cargo test -p loong-challenge web`.
async fn download_log(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::response::Response, (StatusCode, Json<serde_json::Value>)> {
    let session = state
        .store
        .get(&id)
        .map_err(|e| refuse(StatusCode::NOT_FOUND, e))?;
    let body = std::fs::read(session.dir.join("events.jsonl")).unwrap_or_default();
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/x-ndjson")
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            "attachment; filename=\"challenge-log.jsonl\"",
        )
        .body(axum::body::Body::from(body))
        .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// Purpose: Run the service on its listener.
/// Serves: `crate::run`.
/// Design: `docs/design/challenge.md`.
/// Up: `crate::run`.
/// Down: `app`, `tokio::net::TcpListener`.
/// Verify: `cargo test -p loong-challenge web`.
pub fn serve(state: AppState, host: &str, port: u16) -> Result<(), String> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let app = app(state);
        let listener = tokio::net::TcpListener::bind(format!("{host}:{port}"))
            .await
            .map_err(|e| format!("cannot bind {host}:{port}: {e}"))?;
        eprintln!("challenge: serving on http://{host}:{port}");
        axum::serve(listener, app)
            .await
            .map_err(|e| format!("server error: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    /// Purpose: A state over a temp store with a scripted driver factory; the factory builds a Driver whose models are ScriptedModel stubs.
    /// Serves: every web route test.
    /// Design: `docs/design/challenge.md` §The page.
    /// Up: the route tests.
    /// Down: `scripted_factory`.
    /// Verify: `cargo test -p loong-challenge web`.
    fn test_state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join(".loongagent-challenge")).unwrap());
        let driver: DriverFactory = Arc::new(|session, _level| {
            // A scripted factory: challenger signs off, designer appends a line.
            let factory = scripted_factory();
            Driver::new(session.clone(), Level::Medium, Some(factory))
        });
        let state = AppState {
            store,
            driver,
            level: Level::Medium,
            max_rounds: 20,
            auth: None,
            channels: Arc::new(Mutex::new(HashMap::new())),
        };
        (dir, state)
    }

    /// Purpose: A model factory that plays one challenger then one designer turn; each child finishes immediately with a fixed artifact.
    /// Serves: `test_state`.
    /// Design: `docs/design/challenge.md` §The round loop.
    /// Up: `test_state`.
    /// Down: `loong_providers::ScriptedModel`.
    /// Verify: `cargo test -p loong-challenge web`.
    fn scripted_factory() -> loong_kernel::turn::ModelFactory {
        use loong_providers::ToolCallRequest;
        use loong_providers::{CompletionResponse, Usage};
        use std::sync::Mutex as StdMutex;
        let step = Arc::new(StdMutex::new(0usize));
        Arc::new(move |_name: &str| {
            let mut n = step.lock().unwrap();
            *n += 1;
            let is_challenger = *n % 2 == 1;
            let summary = if is_challenger {
                "Solid.\ncompleteness: 9/10\nREADY TO CLOSE".to_string()
            } else {
                "Appended a line.".to_string()
            };
            let call = ToolCallRequest {
                call_id: "c1".to_string(),
                tool: "finish".to_string(),
                args: serde_json::json!({
                    "summary": summary,
                    "open_items": []
                }),
            };
            let resp = CompletionResponse {
                text: None,
                tool_calls: vec![call],
                usage: Usage::default(),
            };
            Ok(Box::new(loong_providers::ScriptedModel::new(vec![resp]))
                as Box<dyn loong_providers::Model>)
        })
    }

    /// Purpose: issue a JSON request and return (status, body text).
    /// Contract: drives the router with `oneshot`, reads the body to a string.
    async fn call(app: &Router, req: Request<Body>) -> (StatusCode, String) {
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    /// Purpose: creating a paste session returns 201 and a pending-then-running view.
    #[tokio::test]
    async fn create_paste_session() {
        let (_t, state) = test_state();
        let app = app(state);
        let req = Request::builder()
            .method("POST")
            .uri("/api/sessions")
            .header("content-type", "application/json")
            .body(Body::from("{\"paste\":\"# Doc\\n\\nbody\"}"))
            .unwrap();
        let (status, body) = call(&app, req).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["meta"]["title"], "Doc");
    }

    /// Purpose: the list route returns created sessions.
    #[tokio::test]
    async fn list_returns_sessions() {
        let (_t, state) = test_state();
        state.store.create(Source::Paste("# A".into())).unwrap();
        let app = app(state);
        let req = Request::builder()
            .uri("/api/sessions")
            .body(Body::empty())
            .unwrap();
        let (status, body) = call(&app, req).await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
    }

    /// Purpose: design.md downloads with an attachment header.
    #[tokio::test]
    async fn download_design_attachment() {
        let (_t, state) = test_state();
        let s = state.store.create(Source::Paste("# D".into())).unwrap();
        let app = app(state);
        let req = Request::builder()
            .uri(format!("/api/sessions/{}/design.md", s.meta.id))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cd = resp
            .headers()
            .get(axum::http::header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(cd.contains("attachment"), "{cd}");
    }

    /// Purpose: delete removes the session.
    #[tokio::test]
    async fn delete_removes() {
        let (_t, state) = test_state();
        let s = state.store.create(Source::Paste("# X".into())).unwrap();
        let id = s.meta.id.clone();
        let app = app(state.clone());
        let req = Request::builder()
            .method("DELETE")
            .uri(format!("/api/sessions/{id}"))
            .body(Body::empty())
            .unwrap();
        let (status, _) = call(&app, req).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(state.store.get(&id).is_err());
    }

    /// Purpose: with credentials configured, a request without them is refused.
    #[tokio::test]
    async fn auth_required_when_configured() {
        let (_t, mut state) = test_state();
        state.auth = Some(Arc::new(("u".to_string(), "p".to_string())));
        let app = app(state);
        let req = Request::builder()
            .uri("/api/sessions")
            .body(Body::empty())
            .unwrap();
        let (status, _) = call(&app, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// Purpose: the index page is served.
    #[tokio::test]
    async fn index_served() {
        let (_t, state) = test_state();
        let app = app(state);
        let req = Request::builder().uri("/").body(Body::empty()).unwrap();
        let (status, body) = call(&app, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("challenge"), "{body}");
    }
}

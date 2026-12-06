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
use axum::extract::{Path as AxumPath, Query, State, WebSocketUpgrade};
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use tokio::sync::broadcast;

use crate::auth::{Auth, Credentials, COOKIE_NAME};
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
    /// The login guard; `None` = the open local case (spec §8.1).
    pub auth: Option<Arc<Auth>>,
    /// The model panel's backend; empty = the page offers no editing (spec §10).
    pub surface: crate::Surface,
    /// Broadcast channel for SSE events; each session's events are tagged with the session id.
    pub sse_tx: Arc<broadcast::Sender<(String, SseEvent)>>,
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
    // Public: the login page and the two things needed to render it. Everything
    // else waits behind the guard (spec §8.1) — the split is by route, so a new
    // endpoint is private unless someone deliberately puts it here.
    let public = Router::new()
        .route("/login", get(login_page))
        .route("/favicon.ico", get(icon))
        .route(FAVICON_PATH, get(icon));

    // Logging in and out are reachable while logged out by definition. They are
    // separate from `public` because they need the state.
    let entry = Router::new()
        .route("/api/login", axum::routing::post(login))
        .route("/api/logout", axum::routing::post(logout))
        .layer(axum::middleware::from_fn(origin_guard))
        .with_state(state.clone());

    let guarded = Router::new()
        .route("/", get(index_page))
        .route("/api/status", get(status))
        .route("/api/sync", axum::routing::post(sync))
        .route("/api/scan_log", get(scan_log))
        .route("/api/models", get(list_models))
        .route("/api/models/select", axum::routing::post(select_model))
        .route("/api/model/configured", get(model_configured))
        .route("/api/model/providers", get(model_providers))
        .route("/api/model/probe", axum::routing::post(model_probe))
        .route("/api/model/add", axum::routing::post(model_add))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/:id", delete(delete_session))
        .route("/api/sessions/:id/events", get(sse_events))
        .route(
            "/api/sessions/:id/messages",
            axum::routing::post(post_message),
        )
        .route("/api/session/:id/history", get(session_history))
        .route("/api/chunk/:id", get(chunk_preview))
        .route("/api/notes", get(list_notes))
        .route("/api/note", get(read_note).put(save_note))
        .route("/api/note/new", axum::routing::post(new_note))
        .route("/api/note/dir", axum::routing::post(new_dir))
        .route("/api/note/rename", axum::routing::post(rename_note))
        .route("/api/note/order", axum::routing::post(reorder_note))
        .route("/api/note/move", axum::routing::post(move_note))
        .route("/api/note/delete", axum::routing::post(delete_note))
        .route("/api/note/image", axum::routing::post(note_image))
        .route("/api/search", get(search_notes))
        .route("/api/notes/zip", get(notes_zip))
        // A dotted static segment is not matched by this router version; keep
        // attachment checks in the handler and use one catch-all instead.
        .route("/*rel", get(serve_attachment))
        .route("/files/*rel", get(serve_file))
        .route("/vendor/:file", get(serve_vendor))
        .route("/ws/:id", get(ws_chat))
        // Origin first: a foreign page should not even learn whether a cookie
        // would have worked.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_login,
        ))
        .layer(axum::middleware::from_fn(origin_guard))
        .with_state(state);

    public.merge(entry).merge(guarded)
}

/// Purpose: Refuse a request that a page on another site made.
///
/// The browser attaches cookies to a WebSocket handshake and to form posts
/// whatever the origin, so the cookie alone does not prove the request came from
/// the KB's own page (spec §8.1). A missing `Origin` is allowed — `curl` and the
/// tests make no claim about where they came from — but an `Origin` that cannot
/// be matched to a `Host` is refused rather than waved through.
///
/// # Contract
/// - **Serves:** every mutating route and the WebSocket handshake.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `app`.
/// - **Down:** `origin_allowed`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
async fn origin_guard(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let host = request
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    if !origin_allowed(request.headers(), host.as_deref()) {
        return refuse(
            axum::http::StatusCode::FORBIDDEN,
            "cross-origin request refused",
        );
    }
    next.run(request).await
}

/// Purpose: Refuse anything without a live cookie, when a password was configured.
///
/// # Contract
/// - **Serves:** every guarded route (spec §8.1).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `app`.
/// - **Down:** `Auth::valid`, `cookie_value`, `origin_allowed`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
async fn require_login(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let Some(auth) = state.auth.as_ref() else {
        // No password configured: the open local case, unchanged.
        return next.run(request).await;
    };

    let token = cookie_value(request.headers(), COOKIE_NAME);
    match token {
        Some(token) if auth.valid(&token) => next.run(request).await,
        _ => {
            // The page itself redirects to the login form: a bookmark should
            // land on something usable, not an empty shell whose every request
            // then fails.
            if request.uri().path() == "/" {
                return axum::response::Response::builder()
                    .status(axum::http::StatusCode::FOUND)
                    .header(axum::http::header::LOCATION, "/login")
                    .body(axum::body::Body::empty())
                    .unwrap_or_else(|_| refuse(axum::http::StatusCode::UNAUTHORIZED, "login"));
            }
            refuse(axum::http::StatusCode::UNAUTHORIZED, "login required")
        }
    }
}

/// Purpose: Is the request's `Origin` the same site as the `Host` it was sent to?
///
/// A missing `Origin` is allowed: `curl` and the tests make no such claim.
/// Behind nginx the public host is in `X-Forwarded-Host`, so that wins when
/// present. An `Origin` with no `Host` to compare against is refused — the
/// mismatch is the honest reading, and the alternative is a bypass.
///
/// # Contract
/// - **Serves:** `origin_guard`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `origin_guard`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub fn origin_allowed(headers: &axum::http::HeaderMap, host: Option<&str>) -> bool {
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    else {
        return true;
    };
    let forwarded = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let expected = if forwarded.is_empty() {
        host.unwrap_or_default()
    } else {
        forwarded
    };
    if expected.is_empty() {
        return false;
    }
    // Origin is a full origin (`scheme://host[:port]`); compare its authority.
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin);
    authority.eq_ignore_ascii_case(expected)
}

/// Purpose: The value of one cookie from a request's `Cookie` header.
///
/// # Contract
/// - **Serves:** `require_login` and `logout`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `require_login`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn cookie_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';')
                .filter_map(|pair| pair.split_once('='))
                .find(|(k, _)| k.trim() == name)
                .map(|(_, v)| v.trim().to_string())
        })
}

/// Purpose: A minimal refusal body, so every rejection looks the same.
///
/// # Contract
/// - **Serves:** `require_login`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `require_login`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
fn refuse(status: axum::http::StatusCode, why: &str) -> axum::response::Response {
    axum::response::Response::builder()
        .status(status)
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )
        .body(axum::body::Body::from(why.to_string()))
        .unwrap_or_else(|_| axum::response::Response::new(axum::body::Body::empty()))
}

/// Purpose: Serve the login form.
///
/// # Contract
/// - **Serves:** the browser that has not logged in yet.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `app`.
/// - **Down:** `assets/login.html`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
async fn login_page() -> Html<&'static str> {
    Html(include_str!("../assets/login.html"))
}

/// Purpose: `{user, password}` in, `kb_session` cookie out.
///
/// # Contract
/// - **Serves:** the login form's `fetch`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `app`'s `entry` routes.
/// - **Down:** `Auth::login`, `set_cookie`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
async fn login(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(body): Json<LoginBody>,
) -> axum::response::Response {
    let Some(auth) = state.auth.as_ref() else {
        // No lock configured: there is nothing to log in to.
        return refuse(axum::http::StatusCode::NO_CONTENT, "");
    };
    let Some(token) = auth.login(&body.user, &body.password) else {
        // The delay is deliberate: it makes guessing cost time. Cheap, and the
        // only brute-force defence a personal KB needs.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        return refuse(axum::http::StatusCode::UNAUTHORIZED, "bad credentials");
    };
    // Secure only when TLS is really in front of us (nginx says so): marking it
    // Secure on plain http would make the browser drop the cookie and login
    // would silently do nothing.
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|p| p.eq_ignore_ascii_case("https"))
        .unwrap_or(false);
    let cookie = format!(
        "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        crate::auth::SESSION_TTL.as_secs(),
        if secure { "; Secure" } else { "" }
    );
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::SET_COOKIE, cookie)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(r#"{"ok":true}"#))
        .unwrap_or_else(|_| refuse(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "cookie"))
}

/// Purpose: `{user, password}`, the login form's body.
///
/// # Contract
/// - **Serves:** `login`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `login`.
/// - **Down:** `serde`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
#[derive(Deserialize)]
struct LoginBody {
    /// The submitted username.
    user: String,
    /// The submitted password.
    password: String,
}

/// Purpose: Spend the caller's token and clear the cookie.
///
/// # Contract
/// - **Serves:** the page's logout action.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `app`'s `entry` routes.
/// - **Down:** `Auth::logout`.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
async fn logout(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    if let (Some(auth), Some(token)) = (state.auth.as_ref(), cookie_value(&headers, COOKIE_NAME)) {
        auth.logout(&token);
    }
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(
            axum::http::header::SET_COOKIE,
            format!("{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
        )
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(r#"{"ok":true}"#))
        .unwrap_or_else(|_| refuse(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "logout"))
}

/// Purpose: Refuse to bind a reachable port with no password.
///
/// A warning scrolls away; the notes stay on the network. The check runs before
/// the listener is created, so the server never comes up in that state.
///
/// # Contract
/// - **Serves:** `spawn_guarded`, hence `loongagent kb` itself.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `spawn_guarded`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub fn check_exposure(host: &str, auth: Option<Credentials>) -> Result<(), String> {
    if auth.is_some() {
        return Ok(());
    }
    let loopback = matches!(host, "127.0.0.1" | "::1" | "localhost")
        || host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    if loopback {
        return Ok(());
    }
    Err(format!(
        "refusing to serve {host} without a password: it would be reachable from other machines. \
         Add --user NAME and --password (or LOONG_KB_PASSWORD), or bind 127.0.0.1 and put a \
         reverse proxy in front."
    ))
}

/// Purpose: Start the server on 127.0.0.1 with no password; return the port bound.
///
/// # Contract
/// - **Serves:** tests and the open local case.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `web_smoke` tests.
/// - **Down:** `spawn_guarded`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub fn spawn_on(root: &Path, port: u16, models: ModelSet) -> Result<u16, KbError> {
    spawn_guarded(root, "127.0.0.1", port, models, None)
}

/// Purpose: Start the server on `host`, with a login guard when credentials are given.
///
/// `check_exposure` runs first: a reachable host with no password is refused
/// here, before a socket exists, so the server never runs in that state.
///
/// # Contract
/// - **Serves:** `crate::serve` and the auth tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.1.
/// - **Up:** `spawn_on`, `crate::serve`, `auth` tests.
/// - **Down:** `app`, `check_exposure`, tokio.
/// - **Verify:** `cargo test -p loong-kb --test auth`.
pub fn spawn_guarded(
    root: &Path,
    host: &str,
    port: u16,
    models: ModelSet,
    credentials: Option<Credentials>,
) -> Result<u16, KbError> {
    spawn_guarded_with(
        root,
        host,
        port,
        models,
        credentials,
        crate::Surface::default(),
    )
}

/// Purpose: Start the server with a model panel wired, or without one.
///
/// The panel is the only difference from `spawn_guarded`: the four `/api/model/*`
/// endpoints answer from `surface`, and a write reloads this server's model set so the
/// bar and the next turn read the file the panel just wrote (spec §10).
///
/// # Contract
/// - **Serves:** `crate::serve`, which passes the CLI's `LocalModelSetup`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `crate::serve`, `spawn_guarded`.
/// - **Down:** `app`, `check_exposure`, tokio.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub fn spawn_guarded_with(
    root: &Path,
    host: &str,
    port: u16,
    models: ModelSet,
    credentials: Option<Credentials>,
    surface: crate::Surface,
) -> Result<u16, KbError> {
    check_exposure(host, credentials.clone()).map_err(KbError)?;
    let mut index = Index::open(root)?;
    index.sync_scan(root, "startup")?;
    let sessions = SessionStore::new(root)?;
    let state = AppState {
        root: Arc::new(root.to_path_buf()),
        index: Arc::new(Mutex::new(index)),
        sessions: Arc::new(sessions),
        models: Arc::new(Mutex::new(models)),
        auth: credentials.map(|c| Arc::new(Auth::new(c))),
        surface,
        sse_tx: Arc::new(broadcast::channel(100).0),
    };
    let host = host.to_string();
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
            let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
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
        let last_updated = index.last_updated();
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
            // Whether a password is configured: the page only offers "log out"
            // where logging out means something (spec §8.1).
            "guarded": state.auth.is_some(),
            // When any file was last indexed: watcher events and scans both
            // update `documents.indexed_at`, so this catches either.
            "last_updated": last_updated,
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
        let report = match index.sync_scan(&state.root, "manual") {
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

/// Purpose: The scan-history board's data: the most recent scans, newest first.
///
/// # Contract
/// - **Serves:** the page's "Index history" panel (`GET /api/scan_log`).
/// - **Design:** `docs/superpowers/specs/2026-05-24-kb-scan-log.md`.
/// - **Up:** the browser.
/// - **Down:** `Index::scan_log`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn scan_log(State(state): State<AppState>) -> Json<serde_json::Value> {
    let entries = tokio::task::spawn_blocking(move || {
        let index = state.index.lock().expect("index");
        index
            .scan_log(20)
            .into_iter()
            .map(|e| {
                serde_json::json!({
                    "ts": e.ts,
                    "trigger": e.trigger,
                    "added": e.added,
                    "updated": e.updated,
                    "removed": e.removed,
                    "skipped": e.skipped,
                    "touched": e.touched,
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    Json(serde_json::json!({ "entries": entries }))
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

/// Purpose: `GET /api/model/configured` — the models the profile declares now.
///
/// # Contract
/// - **Serves:** the page's model panel (`loong_config::setup::ModelSetup::configured`).
/// - **Design:** `docs/design/web-surface.md` §6 — the semantics are the web page's,
///   deliberately: one panel, two surfaces (spec §10).
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** the CLI's `LocalModelSetup`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn model_configured(State(state): State<AppState>) -> Json<serde_json::Value> {
    match &state.surface.setup {
        Some(setup) => Json(setup.configured()),
        None => Json(serde_json::json!({ "models": [] })),
    }
}

/// Purpose: `GET /api/model/providers` — the providers the panel may offer.
/// Contract: `ModelSetup::providers`; an empty list means the panel has nothing to add.
async fn model_providers(State(state): State<AppState>) -> Json<serde_json::Value> {
    match &state.surface.setup {
        Some(setup) => Json(setup.providers()),
        None => Json(serde_json::json!({ "providers": [] })),
    }
}

/// Purpose: The body of `POST /api/model/probe`.
///
/// # Contract
/// - **Serves:** `model_probe`.
/// - **Design:** `docs/design/web-surface.md` §6 (`model.probe`).
/// - **Up:** the browser's JSON.
/// - **Down:** the surface's `probe`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct ProbeBody {
    /// The provider id from `GET /api/model/providers`.
    provider: String,
    /// The key just pasted; empty when one is already stored.
    #[serde(default)]
    key: String,
}

/// Purpose: `POST /api/model/probe` — what one provider offers, without writing anything.
///
/// # Contract
/// - **Serves:** the panel's "list models" step.
/// - **Design:** `docs/design/web-surface.md` §6 (`model.probe`).
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** the CLI's `LocalModelSetup` and its provider probe.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn model_probe(
    State(state): State<AppState>,
    Json(body): Json<ProbeBody>,
) -> Json<serde_json::Value> {
    let Some(setup) = &state.surface.setup else {
        return Json(serde_json::json!({ "error": "this server has no model panel" }));
    };
    match setup.probe(&body.provider, &body.key) {
        Ok(offered) => Json(offered),
        Err(e) => Json(serde_json::json!({ "error": e })),
    }
}

/// Purpose: The body of `POST /api/model/add`.
///
/// # Contract
/// - **Serves:** `model_add`.
/// - **Design:** `docs/design/web-surface.md` §6 (`model.add`).
/// - **Up:** the browser's JSON.
/// - **Down:** the surface's `adopt`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct AddBody {
    /// The provider id the rows belong to.
    provider: String,
    /// The key just pasted; empty when one is already stored.
    #[serde(default)]
    key: String,
    /// Exactly the models that are to be on; a missing one is one that goes off.
    #[serde(default)]
    models: Vec<AddRow>,
}

/// Purpose: One ticked row of the panel.
///
/// # Contract
/// - **Serves:** `AddBody`.
/// - **Design:** `docs/design/web-surface.md` §6 (`model.add`).
/// - **Up:** the browser's JSON.
/// - **Down:** `ModelSetup::adopt`'s `(name, context_window)` pair.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct AddRow {
    /// The model id the provider offered.
    name: String,
    /// The advertised context size, when the provider published one.
    #[serde(default)]
    context_window: Option<u64>,
}

/// Purpose: `POST /api/model/add` — write a provider's selection, then re-read the profile.
///
/// # Contract
/// - **Serves:** the panel's save button.
/// - **Design:** `docs/design/web-surface.md` §6 (`model.add`); spec §10 for the reload.
/// - **Up:** the browser, `web_smoke`.
/// - **Down:** `ModelSetup::adopt`, then `Surface::reload` and `ModelSet::new`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn model_add(
    State(state): State<AppState>,
    Json(body): Json<AddBody>,
) -> Json<serde_json::Value> {
    let Some(setup) = &state.surface.setup else {
        return Json(serde_json::json!({ "error": "this server has no model panel" }));
    };
    let rows: Vec<(String, Option<u64>)> = body
        .models
        .iter()
        .map(|row| (row.name.clone(), row.context_window))
        .collect();
    let saved = match setup.adopt(&body.provider, &body.key, &rows) {
        Ok(saved) => saved,
        Err(e) => return Json(serde_json::json!({ "error": e })),
    };
    // The file changed under us: rebuild the set so the bar and the next turn read it.
    // The selection survives by name; one that is gone falls back to the first entry.
    if let Some(reload) = &state.surface.reload {
        match reload() {
            Ok(slots) => {
                let previous = state
                    .models
                    .lock()
                    .expect("models")
                    .selected_name()
                    .map(|name| name.to_string());
                let rebuilt = ModelSet::new(slots, previous.as_deref());
                *state.models.lock().expect("models") = rebuilt;
            }
            Err(e) => eprintln!("loongagent kb: re-reading the models after an edit failed ({e})"),
        }
    }
    let models = state.models.lock().expect("models");
    Json(serde_json::json!({
        "saved": saved,
        "models": models.names(),
        "selected": models.selected_name(),
    }))
}

/// Purpose: The session list for the sidebar, narrowed by `?q=` when the filter box has text.
///
/// A filter is a narrowing of the same resource, so it is a parameter on this
/// endpoint rather than a second one; an absent or blank `q` is the plain list.
///
/// # Contract
/// - **Serves:** `GET /api/sessions[?q=…]`, the sidebar's list and its filter.
/// - **Design:** `docs/superpowers/specs/2026-12-03-kb-session-search-design.md`.
/// - **Up:** the page's `loadSessions`.
/// - **Down:** `SessionStore::{list, search}`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn list_sessions(
    State(state): State<AppState>,
    Query(filter): Query<SessionFilter>,
) -> Json<serde_json::Value> {
    let sessions = match filter.q.as_deref().map(str::trim) {
        Some(q) if !q.is_empty() => state.sessions.search(q),
        _ => state.sessions.list(),
    };
    Json(serde_json::json!(sessions.unwrap_or_default()))
}

/// Purpose: The session list's query string: the sidebar's keyword filter.
///
/// # Contract
/// - **Serves:** `list_sessions`.
/// - **Design:** `docs/superpowers/specs/2026-12-03-kb-session-search-design.md`.
/// - **Up:** `list_sessions`.
/// - **Down:** serde.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct SessionFilter {
    /// What the filter box holds; absent means "do not filter".
    q: Option<String>,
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

/// Purpose: One event sent over SSE to the browser.
///
/// # Contract
/// - **Serves:** the SSE endpoint; the browser's `EventSource` receives these.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `sse_events`, `post_message`.
/// - **Down:** `serde_json`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SseEvent {
    /// A stage update: which part of the turn is running.
    Stage {
        /// The stage name.
        stage: String,
    },
    /// A chunk of answer text.
    Chunk {
        /// The text delta.
        delta: String,
    },
    /// The turn completed successfully.
    AnswerDone {
        /// The validated answer.
        answer: String,
        /// Citation numbers used in the answer.
        citations: Vec<usize>,
        /// What each citation points at.
        sources: Vec<serde_json::Value>,
        /// The rewritten query (if any).
        rewritten: Option<String>,
        /// Whether the turn had search hits.
        had_hits: bool,
        /// The hits used.
        hits: Vec<serde_json::Value>,
    },
    /// An error occurred.
    Error {
        /// The error message.
        message: String,
    },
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

/// Purpose: The SSE endpoint: stream events for one session.
///
/// # Contract
/// - **Serves:** the browser's `EventSource`; receives stage/chunk/answer_done events.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `app`.
/// - **Down:** `AppState::sse_tx`, `SseEvent`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn sse_events(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> axum::response::Response {
    let rx = state.sse_tx.subscribe();
    let session_id = id.clone();

    // Create a stream from the broadcast receiver, filtering for this session.
    let stream = futures::stream::unfold(rx, move |mut rx| {
        let session_id = session_id.clone();
        async move {
            loop {
                match rx.recv().await {
                    Ok((sid, event)) if sid == session_id => {
                        let data =
                            serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
                        let event_type = match &event {
                            SseEvent::Stage { .. } => "stage",
                            SseEvent::Chunk { .. } => "chunk",
                            SseEvent::AnswerDone { .. } => "answer_done",
                            SseEvent::Error { .. } => "error",
                        };
                        let evt: Result<_, std::convert::Infallible> =
                            Ok(axum::response::sse::Event::default()
                                .event(event_type)
                                .data(data));
                        return Some((evt, rx));
                    }
                    Ok(_) => continue, // different session, skip
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    });

    axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response()
}

/// Purpose: The body of `POST /api/sessions/:id/messages`.
///
/// # Contract
/// - **Serves:** `post_message`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `post_message`.
/// - **Down:** serde.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Deserialize)]
struct MessageBody {
    /// The user's question.
    content: String,
}

/// Purpose: Start a turn: run the question and stream events via SSE.
///
/// # Contract
/// - **Serves:** the page's send action; the turn runs here, events go out via SSE.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `app`.
/// - **Down:** `chat::run_turn`, `AppState::sse_tx`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn post_message(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<MessageBody>,
) -> Json<serde_json::Value> {
    let state = state.clone();
    let sid = id.clone();
    let question = body.content.clone();
    let sse_tx = state.sse_tx.clone();

    // Run the turn in a blocking task; events are broadcast via SSE.
    tokio::task::spawn_blocking(move || {
        let index = state.index.lock().expect("index").clone_for_turn();
        let model_arc = state.models.lock().expect("models").selected_model();
        let mut guard = model_arc.as_ref().map(|m| m.lock().expect("model"));
        let model_ref: Option<&mut dyn Model> = match guard.as_mut() {
            Some(g) => {
                let boxed: &mut Box<dyn Model> = &mut **g;
                Some(boxed.as_mut())
            }
            None => None,
        };

        let emit = |evt: SseEvent| {
            let _ = sse_tx.send((sid.clone(), evt));
        };

        let result = chat::run_turn(
            &index,
            &state.sessions,
            &sid,
            model_ref,
            &question,
            &mut |stage| {
                emit(SseEvent::Stage {
                    stage: stage.as_str().to_string(),
                })
            },
            &mut |delta| {
                emit(SseEvent::Chunk {
                    delta: delta.to_string(),
                })
            },
        );

        match result {
            Ok(turn) => {
                // Extract data before moving `turn.citations`.
                let citations = turn.citations.clone();
                let sources: Vec<serde_json::Value> = turn
                    .citations
                    .iter()
                    .filter_map(|n| {
                        turn.hits.get(n - 1).map(|h| {
                            serde_json::json!({
                                "n": n,
                                "chunk_id": h.chunk_id,
                                "path": h.path,
                                "heading_path": h.heading_path,
                            })
                        })
                    })
                    .collect();
                let hits: Vec<serde_json::Value> = turn
                    .hits
                    .iter()
                    .map(|h| {
                        serde_json::json!({
                            "chunk_id": h.chunk_id,
                            "path": h.path,
                            "heading_path": h.heading_path,
                            "start_line": h.start_line,
                            "end_line": h.end_line,
                        })
                    })
                    .collect();
                emit(SseEvent::AnswerDone {
                    answer: turn.answer,
                    citations,
                    sources,
                    rewritten: turn.rewritten,
                    had_hits: turn.had_hits,
                    hits,
                });
            }
            Err(e) => {
                emit(SseEvent::Error {
                    message: e.to_string(),
                });
            }
        }
    });

    Json(serde_json::json!({ "ok": true }))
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

// ---------------------------------------------------------------------------
// Note tree, editor, search, export (docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md)
// ---------------------------------------------------------------------------

/// Purpose: A request that names one path under the KB root.
///
/// # Contract
/// - **Serves:** the note handlers.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** axum's `Query` extractor.
/// - **Down:** `notes::safe_path` through the handler.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct PathQuery {
    /// Path relative to the KB root.
    path: String,
}

/// Purpose: A request that names a directory, and optionally a filename.
///
/// # Contract
/// - **Serves:** `/api/note/image` and `/api/notes/zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** axum's `Query` extractor.
/// - **Down:** `notes::save_image`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct DirQuery {
    /// The note's directory, relative to the root; empty means the root.
    #[serde(default)]
    dir: String,
    /// The uploaded file's name; absent for an unnamed clipboard paste.
    #[serde(default)]
    filename: Option<String>,
    /// The blob's MIME type, which supplies an unnamed paste's extension.
    #[serde(default)]
    content_type: String,
}

/// Purpose: The body of a save: the text plus the version it was loaded from.
///
/// # Contract
/// - **Serves:** `PUT /api/note`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** axum's `Json` extractor.
/// - **Down:** `notes::write`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct SaveBody {
    /// Path relative to the KB root.
    path: String,
    /// The full markdown text.
    content: String,
    /// The exact mtime token `GET /api/note` returned; "0" means "no check".
    /// A string because nanosecond timestamps exceed JavaScript's integer range.
    /// Numeric request bodies remain accepted for clients of the original API.
    #[serde(default, deserialize_with = "deserialize_version_token")]
    mtime: String,
    /// Overwrite even when the disk changed — the panel's "覆盖" button.
    #[serde(default)]
    force: bool,
}

/// Purpose: Keep the version token exact in JSON while accepting its old numeric form.
///
/// # Contract
/// - **Serves:** `SaveBody`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** serde's field deserializer.
/// - **Down:** serde's string and integer visitors.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn deserialize_version_token<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    /// Purpose: The visitor that accepts an mtime token in either JSON form.
    ///
    /// # Contract
    /// - **Serves:** `deserialize_version_token`.
    /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
    /// - **Up:** `deserializer.deserialize_any(VersionToken)`.
    /// - **Down:** its three `visit_*` methods.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    struct VersionToken;

    impl serde::de::Visitor<'_> for VersionToken {
        /// Purpose: The token as a decimal string, the only form the handler compares.
        ///
        /// # Contract
        /// - **Serves:** `deserialize_version_token`.
        /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
        /// - **Up:** serde, when it reads `SaveBody::mtime`.
        /// - **Down:** nothing; it is a type alias for `String`.
        /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
        type Value = String;

        /// Purpose: Say what the visitor accepts, for serde's own error message.
        /// Contract: serde, when the JSON is neither a string nor an integer.
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an exact decimal mtime string or integer")
        }

        /// Purpose: Take the string form unchanged, so no digits are lost to a float.
        /// Contract: serde; this is the form the page sends.
        fn visit_str<E>(self, value: &str) -> Result<String, E>
        where
            E: serde::de::Error,
        {
            Ok(value.to_string())
        }

        /// Purpose: Take an integer token from a client of the original API.
        /// Contract: serde; only reached when the JSON number is not negative.
        fn visit_i64<E>(self, value: i64) -> Result<String, E>
        where
            E: serde::de::Error,
        {
            Ok(value.to_string())
        }

        /// Purpose: Take an integer token that does not fit in `i64`.
        /// Contract: serde; a nanosecond mtime past 2262 arrives here.
        fn visit_u64<E>(self, value: u64) -> Result<String, E>
        where
            E: serde::de::Error,
        {
            Ok(value.to_string())
        }
    }

    deserializer.deserialize_any(VersionToken)
}

/// Purpose: The body of a create: which directory, and the new name.
///
/// # Contract
/// - **Serves:** `/api/note/new` and `/api/note/dir`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** axum's `Json` extractor.
/// - **Down:** `notes::create_note`, `notes::create_dir`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct NewBody {
    /// Parent directory, relative to the root; empty means the root.
    #[serde(default)]
    dir: String,
    /// The new entry's name; `.md` is added for a note.
    name: String,
}

/// Purpose: The body of a rename or a move.
///
/// # Contract
/// - **Serves:** `/api/note/rename` and `/api/note/move` (`dir` names the target).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** axum's `Json` extractor.
/// - **Down:** `notes::rename`, `notes::move_to`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct MoveBody {
    /// The entry to move or rename.
    path: String,
    /// The new name (rename) or the target directory (move).
    to: String,
}

/// Purpose: The body of an order or delete request, which names one path.
///
/// # Contract
/// - **Serves:** `/api/note/order` and `/api/note/delete`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** axum's `Json` extractor.
/// - **Down:** `notes::reorder`, `notes::delete`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct PathBody {
    /// Path relative to the KB root.
    path: String,
    /// `up`, `down` or `dedent`; ignored by delete.
    #[serde(default)]
    action: String,
}

/// Purpose: The body of a search, and of a filtered export.
///
/// # Contract
/// - **Serves:** `/api/search` and `/api/notes/zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** axum's `Query` extractor.
/// - **Down:** `retrieve::search`, `notes::zip`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
#[derive(Deserialize)]
struct SearchQuery {
    /// The phrase; empty is refused with a sentence the page can show.
    #[serde(default)]
    q: Option<String>,
}

/// Purpose: An error body the page can print, with the status that says what happened.
///
/// # Contract
/// - **Serves:** every note handler.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Routes.
/// - **Up:** the handlers below.
/// - **Down:** nothing; it is data.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
fn refusal(
    status: axum::http::StatusCode,
    message: impl Into<String>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    (status, Json(serde_json::json!({ "error": message.into() })))
}

/// Purpose: `{tree:[…]}` — the KB root as the page's ordered file tree.
///
/// # Contract
/// - **Serves:** the page's tree column (`GET /api/notes`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::tree`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn list_notes(State(state): State<AppState>) -> Json<serde_json::Value> {
    match crate::notes::tree(&state.root) {
        Ok(tree) => Json(serde_json::json!({ "tree": tree })),
        Err(e) => Json(serde_json::json!({ "error": e.0 })),
    }
}

/// Purpose: `{path,content,mtime,mode}` — one note, for the editor.
///
/// # Contract
/// - **Serves:** a click in the tree (`GET /api/note`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `app`.
/// - **Down:** `notes::read`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn read_note(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::read(&state.root, &query.path) {
        Ok(note) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({
                "path": note.path,
                "content": note.content,
                "mtime": note.mtime.to_string(),
                "mode": note.mode,
            })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Save a note; `409` when the disk moved under the editor.
///
/// # Contract
/// - **Serves:** autosave and `Ctrl+S` in the note panel (`PUT /api/note`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `app`.
/// - **Down:** `notes::write`; the watcher re-indexes the write.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn save_note(
    State(state): State<AppState>,
    Json(body): Json<SaveBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    let expected = match body.mtime.parse::<i64>() {
        Ok(mtime) => mtime,
        Err(_) => {
            return refusal(
                axum::http::StatusCode::BAD_REQUEST,
                "mtime must be the exact decimal token returned by GET /api/note".to_string(),
            );
        }
    };
    match crate::notes::write(&state.root, &body.path, &body.content, expected, body.force) {
        Ok(crate::notes::Saved::Written(mtime) | crate::notes::Saved::Unchanged(mtime)) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "mtime": mtime.to_string() })),
        ),
        Err(crate::notes::WriteFail::Conflict { content, mtime }) => (
            axum::http::StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "the file changed on disk",
                "content": content,
                "mtime": mtime.to_string(),
            })),
        ),
        Err(crate::notes::WriteFail::Refused(message)) => {
            refusal(axum::http::StatusCode::BAD_REQUEST, message)
        }
    }
}

/// Purpose: Create an empty note and answer its path.
///
/// # Contract
/// - **Serves:** `+📄` in the tree (`POST /api/note/new`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::create_note`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn new_note(
    State(state): State<AppState>,
    Json(body): Json<NewBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::create_note(&state.root, &body.dir, &body.name) {
        Ok(path) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "path": path })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Create a directory and answer its path.
///
/// # Contract
/// - **Serves:** `+📁` in the tree (`POST /api/note/dir`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::create_dir`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn new_dir(
    State(state): State<AppState>,
    Json(body): Json<NewBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::create_dir(&state.root, &body.dir, &body.name) {
        Ok(path) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "path": path })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Rename an entry in place.
///
/// # Contract
/// - **Serves:** `✏` in the tree (`POST /api/note/rename`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::rename`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn rename_note(
    State(state): State<AppState>,
    Json(body): Json<MoveBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::rename(&state.root, &body.path, &body.to) {
        Ok(path) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "path": path })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Move an entry up, down, or one level out.
///
/// # Contract
/// - **Serves:** `▲▼↩` in the tree (`POST /api/note/order`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::reorder`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn reorder_note(
    State(state): State<AppState>,
    Json(body): Json<PathBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::reorder(&state.root, &body.path, &body.action) {
        Ok(()) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "ok": true })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Move an entry into another directory.
///
/// # Contract
/// - **Serves:** dragging a row onto a directory (`POST /api/note/move`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `app`.
/// - **Down:** `notes::move_to`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn move_note(
    State(state): State<AppState>,
    Json(body): Json<MoveBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::move_to(&state.root, &body.path, &body.to) {
        Ok(path) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "path": path })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Delete a note or a whole directory. The page asked first.
///
/// # Contract
/// - **Serves:** `×` in the tree (`POST /api/note/delete`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Delete.
/// - **Up:** `app`.
/// - **Down:** `notes::delete`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn delete_note(
    State(state): State<AppState>,
    Json(body): Json<PathBody>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    match crate::notes::delete(&state.root, &body.path) {
        Ok(()) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "deleted": body.path })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: Store a pasted image and answer the URL that shows it.
///
/// # Contract
/// - **Serves:** Toast UI's image hook (`POST /api/note/image?dir=&filename=`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `app`.
/// - **Down:** `notes::save_image`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn note_image(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
    body: axum::body::Bytes,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    if body.is_empty() {
        return refusal(axum::http::StatusCode::BAD_REQUEST, "the image is empty");
    }
    match crate::notes::save_image(
        &state.root,
        &query.dir,
        &body,
        query.filename.as_deref(),
        &query.content_type,
    ) {
        Ok(url) => (
            axum::http::StatusCode::OK,
            Json(serde_json::json!({ "url": url })),
        ),
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: `{hits:[…]}` — ranked chunks for the tree's search box.
///
/// # Contract
/// - **Serves:** Enter in the search box (`GET /api/search?q=`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Search.
/// - **Up:** `app`.
/// - **Down:** `retrieve::search`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn search_notes(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> (axum::http::StatusCode, Json<serde_json::Value>) {
    let text = query.q.unwrap_or_default();
    let found = {
        let index = state.index.lock().expect("index");
        crate::retrieve::search(&index, &text, 20)
    };
    match found {
        Ok(hits) => {
            let rows: Vec<serde_json::Value> = hits
                .into_iter()
                .map(|h| {
                    serde_json::json!({
                        "path": h.path,
                        "heading_path": h.heading_path,
                        "line": h.start_line,
                        "chunk_id": h.chunk_id,
                        "snippet": snippet(&h.text),
                    })
                })
                .collect();
            (
                axum::http::StatusCode::OK,
                Json(serde_json::json!({ "hits": rows })),
            )
        }
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0),
    }
}

/// Purpose: A one-line preview of a chunk, for a search result row.
///
/// # Contract
/// - **Serves:** `search_notes`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Search.
/// - **Up:** `search_notes`.
/// - **Down:** nothing; string handling only.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn snippet(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let flat: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 120 {
        flat
    } else {
        let cut: String = flat.chars().take(117).collect();
        format!("{cut}…")
    }
}

/// Purpose: Stream the KB, or one subtree, as a ZIP download.
///
/// # Contract
/// - **Serves:** the tree's download button (`GET /api/notes/zip?dir=`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `app`.
/// - **Down:** `notes::zip`, `content_disposition`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn notes_zip(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
) -> axum::response::Response {
    let dir = query.dir.trim();
    match crate::notes::zip(&state.root, Some(dir)) {
        Ok(bytes) => {
            let name = if dir.is_empty() {
                state
                    .root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "kb".to_string())
            } else {
                dir.rsplit('/').next().unwrap_or(dir).to_string()
            };
            (
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        "application/zip".to_string(),
                    ),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        content_disposition(&format!("{name}.zip")),
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0).into_response(),
    }
}

/// Purpose: A `Content-Disposition` that survives a Chinese directory name.
///
/// # Contract
/// - **Serves:** `notes_zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `notes_zip`.
/// - **Down:** nothing; RFC 5987 encoding by hand.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn content_disposition(filename: &str) -> String {
    let mut encoded = String::new();
    for byte in filename.as_bytes() {
        let c = *byte as char;
        if c.is_ascii_alphanumeric() || "-_.~".contains(c) {
            encoded.push(c);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    let fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// Purpose: Find the one nested attachment a legacy root-looking link referred to.
///
/// Private state and symlinked directories are skipped, and a name that appears
/// twice returns `None`: guessing would serve the wrong picture.
///
/// # Contract
/// - **Serves:** `resolve_attachment`, for main.py's `/.attachment/{name}` links.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `resolve_attachment`.
/// - **Down:** `fs::read_dir`, `DirEntry::file_type`, `crate::notes::ATTACHMENT_DIR`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke attachment`.
fn unique_nested_attachment(root: &Path, name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return None;
    }
    let mut found = None;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).ok()?.flatten() {
            let file_type = entry.file_type().ok()?;
            if !file_type.is_dir() || file_type.is_symlink() {
                continue;
            }
            let directory_name = entry.file_name();
            let directory_name = directory_name.to_str()?;
            if directory_name.starts_with('.') && directory_name != crate::notes::ATTACHMENT_DIR {
                continue;
            }
            if directory_name == crate::notes::ATTACHMENT_DIR {
                let candidate = entry.path().join(name);
                if candidate.is_file() {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(candidate);
                }
            } else {
                pending.push(entry.path());
            }
        }
    }
    found
}

/// Purpose: Resolve a root-looking attachment link without guessing between duplicate names.
/// Contract: `serve_attachment`; an exact path wins, then exactly one nested match.
fn resolve_attachment(root: &Path, rel: &str) -> Option<std::path::PathBuf> {
    let exact = crate::notes::safe_path(root, rel, crate::notes::Target::Read).ok()?;
    if exact.is_file() {
        return Some(exact);
    }
    let (directory, name) = rel.rsplit_once('/')?;
    if directory != crate::notes::ATTACHMENT_DIR {
        return None;
    }
    unique_nested_attachment(root, name)
}

/// Purpose: Serve an existing note attachment at the root-relative path main.py wrote.
///
/// # Contract
/// - **Serves:** `GET /{note directory}/.attachment/{image}` and main.py's `/.attachment/{image}`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `app`.
/// - **Down:** `resolve_attachment`, `content_type`, `fs::read`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke attachment`.
async fn serve_attachment(
    State(state): State<AppState>,
    AxumPath(rel): AxumPath<String>,
) -> axum::response::Response {
    if !rel
        .split('/')
        .any(|part| part == crate::notes::ATTACHMENT_DIR)
    {
        return refusal(axum::http::StatusCode::NOT_FOUND, "no such file").into_response();
    }
    let Some(path) = resolve_attachment(&state.root, &rel) else {
        return refusal(axum::http::StatusCode::NOT_FOUND, "no such file").into_response();
    };
    match std::fs::read(&path) {
        Ok(bytes) => (
            [(axum::http::header::CONTENT_TYPE, content_type(&rel))],
            bytes,
        )
            .into_response(),
        Err(_) => refusal(axum::http::StatusCode::NOT_FOUND, "no such file").into_response(),
    }
}

/// Purpose: Serve a pasted image so the preview can show it.
///
/// # Contract
/// - **Serves:** `<img>` inside the note preview and Toast UI's preview pane.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `app`.
/// - **Down:** `notes::safe_path`, `content_type`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
async fn serve_file(
    State(state): State<AppState>,
    AxumPath(rel): AxumPath<String>,
) -> axum::response::Response {
    let rel = rel.trim_start_matches('/');
    match crate::notes::safe_path(&state.root, rel, crate::notes::Target::Read) {
        Ok(path) => match std::fs::read(&path) {
            Ok(bytes) => (
                [(axum::http::header::CONTENT_TYPE, content_type(rel))],
                bytes,
            )
                .into_response(),
            Err(_) => refusal(axum::http::StatusCode::NOT_FOUND, "no such file").into_response(),
        },
        Err(e) => refusal(axum::http::StatusCode::BAD_REQUEST, e.0).into_response(),
    }
}

/// Purpose: The MIME type for a file the page can show.
///
/// # Contract
/// - **Serves:** `serve_file`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `serve_file`.
/// - **Down:** nothing; an unknown extension is octet-stream, never guessed HTML.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
fn content_type(rel: &str) -> &'static str {
    let ext = rel.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "md" => "text/markdown; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Purpose: Serve the vendored editor assets from the binary, never a CDN.
///
/// # Contract
/// - **Serves:** the `<script>`/`<link>` tags in `kb.html` (`GET /vendor/:file`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `app`.
/// - **Down:** `include_str!` of `assets/vendor/`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
async fn serve_vendor(AxumPath(file): AxumPath<String>) -> axum::response::Response {
    let (body, mime): (&'static str, &'static str) = match file.as_str() {
        "toastui-editor-all.min.js" => (
            include_str!("../assets/vendor/toastui-editor-all.min.js"),
            "text/javascript; charset=utf-8",
        ),
        "toastui-editor.min.css" => (
            include_str!("../assets/vendor/toastui-editor.min.css"),
            "text/css; charset=utf-8",
        ),
        _ => return refusal(axum::http::StatusCode::NOT_FOUND, "no such asset").into_response(),
    };
    // The name is pinned to a version, so the bytes behind a URL never change.
    (
        [
            (axum::http::header::CONTENT_TYPE, mime.to_string()),
            (
                axum::http::header::CACHE_CONTROL,
                "public, max-age=31536000, immutable".to_string(),
            ),
        ],
        body,
    )
        .into_response()
}

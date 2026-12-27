//! Purpose: Serve the embedded browser page and bridge WebSocket lines to the same JSON-RPC server.
//!
//! # Contract
//! - **Serves:** a browser surface that speaks exactly what the TUI speaks, `loongagent web` guarded by a login cookie (or loopback Origin check), never a URL token; `serve_with` keeps the token handshake for `loongagent reverse` (surfaces.md §4).
//! - **Design:** `docs/design/web-surface.md` (ADR-0009).
//! - **Upstream:** `loongagent web` serves it; a browser opens the page and the socket.
//! - **Downstream:** `Session`, `tungstenite`, the TCP listener and the embedded page.
//! - **Verify:** `cargo test -p loong-web` · `./scripts/check.sh`
//!
//! The web surface (ADR-0009): the same session, in a browser.
//!
//! This layer is deliberately **ignorant of the session protocol**: it carries
//! JSON-RPC lines between a WebSocket and whatever session is behind it, and
//! serves the page. That is what the "one brain, many faces" split buys — the
//! browser speaks exactly what the TUI speaks, the kernel does not know a
//! browser exists, and there is no second implementation of the loop to keep in
//! step. What *is* local to the surface lives in `app`: the workspaces the
//! browser can sit on, and the session catalogue it lists, opens and deletes.

use loong_schema::PermissionMode;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::{accept_hdr, Message};

pub mod app;
mod files;
mod sessions;
mod stats;

/// The page, compiled in: one file, no build step, no CDN.
pub const INDEX: &str = include_str!("index.html");

/// The page's behaviour, compiled in beside it.
pub const APP_JS: &str = include_str!("app.js");

/// The page's styling, compiled in beside it.
pub const STYLE_CSS: &str = include_str!("style.css");

/// Purpose: The site icon, compiled in — one copy for every page this crate serves.
///
/// The chat page and the study tab live on one origin, so both ask for the same path and the
/// browser shows a recognisable tab. It is the same logo the extension ships, copied rather
/// than referenced: the two crates must not depend on each other for an image.
/// Serves: `handle_routed`, for a request to `FAVICON_PATH`.
/// Design: `docs/design/reverse-ui.md` §Layout.
/// Up: `handle_routed`.
/// Down: the file `assets/favicon.png`, compiled in by `include_bytes!`.
/// Verify: `cargo test -p loong-web favicon`.
pub const FAVICON: &[u8] = include_bytes!("../assets/favicon.png");

/// Purpose: The path a page names in `<link rel="icon">`; the browsers' own `/favicon.ico`
/// request answers the same bytes.
/// Contract: `crates/web/src/lib.rs`.
pub const FAVICON_PATH: &str = "/favicon.png";

/// Purpose: Ask a child to turn its permission prompts off or on **now**, while a turn owns
/// its bridge.
///
/// Serves: `permissions.set` arriving mid-turn — the one thing a session cannot answer down
/// its own `exchange`, because a turn holds that bridge from the prompt to the last event.
/// Design: `docs/design/web-surface.md` §4; ADR-0019.
/// Up: `Started::channel`, kept by `Child` beside the pid for the same reason.
/// Down: the private control channel of the child (descriptor 3, out of every tool's reach).
/// Verify: `cargo test -p loong-web` (`yolo_`).
pub type PermissionChannel =
    std::sync::Arc<dyn Fn(PermissionMode) -> Result<(), String> + Send + Sync>;

/// Purpose: Steering text into a running turn over its private control channel (ADR-0023).
///
/// Serves: `Started::steer` and `session.steer` (`web-session-activity.md` §4).
/// Design: `docs/design/web-session-activity.md` §4, §6.
/// Up: `web::make_session` and `session.steer`.
/// Down: `ChildTransport::steer_channel` in `loongagent`.
/// Verify: `cargo test -p loong-web session_steer`.
pub type SteerChannel = std::sync::Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// What one starter hands back for one session.
/// Purpose: Bundle the three things a surface needs about a child it has just started: the
/// bridge, the id, and the way in that the bridge cannot provide.
///
/// Serves: `serve_web`'s starter, read by `ensure_child`.
/// Design: `docs/design/web-surface.md` §3.
/// Up: the starter the process owner passes in.
/// Down: `Child`'s three fields.
/// Verify: `cargo test -p loong-web` (`session_`).
pub struct Started {
    /// Purpose: The bridge every ordinary request goes down.
    pub session: Arc<Mutex<dyn Session>>,
    /// Purpose: The id this session answers to, which the surface keys its children by.
    pub session_id: String,
    /// Purpose: The way in while a turn holds the bridge; `None` when the child has none — a
    /// surface served in-process, or a platform with no control channel.
    pub channel: Option<PermissionChannel>,
    /// Steering closure on the control channel, for steering a running turn.
    pub steer: Option<SteerChannel>,
}

/// What the web layer needs from a session: a line in, lines out.
///
/// The lines are exactly what the stdio server writes — events first, then the
/// response — so a WebSocket message maps one-to-one onto a `handle_line` call.
/// Purpose: What the web layer needs from a session: one line in, answer lines out as they arrive.
///
/// Serves: the browser speaks exactly what the stdio server speaks (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `serve` and `handle` hold one behind a mutex.
/// Down: `exchange`, implemented by the server bridge and by `Echo`.
/// Verify: `cargo test -p loong-web`.
pub trait Session: Send {
    /// Send one line, and hand back each line of the answer **as it arrives**.
    ///
    /// The sink exists for one reason: a model writes its answer over seconds, and
    /// making the browser wait for the last byte would waste the whole point of the
    /// event stream. A session that only produces its lines at the end is still
    /// correct — it simply calls the sink late.
    /// Purpose: Send one line and hand back each answer line as it arrives.
    fn exchange(
        &mut self,
        line: &str,
        sink: &mut dyn FnMut(String) -> Result<(), String>,
    ) -> Result<(), String>;

    /// The process this session talks to, when it talks to one.
    ///
    /// Purpose: Name the child whose turn a Stop button may end.
    ///
    /// Serves: `/api/interrupt` (`app::stop_running_turn`), which must ask the operating
    /// system rather than the session: a running turn holds the session's lock, so a
    /// question asked through `exchange` would be answered only after the turn it was
    /// meant to end had already ended (web-surface.md §4).
    /// Design: `docs/design/web-surface.md` §4.
    /// Up: `app::Child::pid`, read once when the child is created.
    /// Down: `ChildTransport`'s handle in `crates/cli`.
    /// Verify: `cargo test -p loong-web` (`stop_`).
    /// Contract: `None` means "not a process" — a test double, or a session served
    /// in-process. It is not an error, and the route says so in words.
    fn pid(&self) -> Option<u32> {
        None
    }
}

/// The model panel's contract, owned by `loong-config` so that both surfaces that draw the
/// panel — this one and `loongagent kb` — take their answers from one trait and one
/// implementation (knowledge-base-design.md §8).
///
/// Purpose: Re-export `loong_config::setup::ModelSetup` under the name this crate always used.
/// Contract: the taxonomy is web-surface.md §6; the trait itself documents each answer.
pub use loong_config::setup::ModelSetup;

/// Purpose: The transport the web surface speaks to the browser: WebSocket, or SSE plus a
/// POST back-channel (web-cloud-host.md D2).
///
/// Serves: `loongagent web --web-transport=sse` on a cloud host, where SSE clears proxies
/// a WebSocket upgrade can trip on.
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D2.
/// Up: `serve_web_with_full` and `handle_web`.
/// Down: the two route sets.
/// Verify: `cargo test -p loong-web`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebTransport {
    /// WebSocket: one bidirectional connection per tab, the default.
    Websocket,
    /// SSE: server→client push over `GET /events`, client→server over `POST /rpc`.
    Sse,
}

/// The setup a surface without a model panel gets: it lists nothing and adds nothing.
/// Purpose: The empty model setup, for a surface that offers no panel and for tests that do not
/// exercise one.
///
/// Serves: `serve_web`, which wires no panel.
/// Design: `docs/design/web-surface.md` §6.
/// Up: `serve_web`.
/// Down: every `ModelSetup` default.
/// Verify: `cargo test -p loong-web`.
pub struct NoModelSetup;

impl ModelSetup for NoModelSetup {}

/// A token no other page can guess, read from the OS entropy pool.
/// Purpose: Read 16 bytes from the OS entropy pool and return them as hex.
///
/// Serves: the handshake token no other page can guess (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `loongagent web` before it prints the URL.
/// Down: `/dev/urandom` and `format!` per byte.
/// Verify: `cargo test -p loong-web`.
pub fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|e| format!("reading /dev/urandom: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Purpose: Bind the web listener on the requested host and port and report the actual address.
///
/// Serves: loopback by default, with `--bind` as the operator's choice (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `loongagent web`.
/// Down: `TcpListener::bind` and `local_addr`.
/// Verify: `cargo test -p loong-web`.
pub fn bind(host: &str, port: u16) -> Result<(TcpListener, SocketAddr), String> {
    let listener =
        TcpListener::bind((host, port)).map_err(|e| format!("binding {host}:{port}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    Ok((listener, addr))
}

/// A surface mounted inside the portal, answering its own URL prefix.
///
/// The portal is one listener and one token; a study surface like `reverse`
/// registers a `Router` and gets the connections whose path starts with its
/// prefix, while `/` (the chat page) and `/ws` (the socket) stay the portal's.
/// Purpose: A surface mounted inside the portal, answering the connections for one URL prefix.
///
/// Serves: the reverse study tab and any later surface beside it (reverse.md §4).
/// Design: `docs/design/reverse.md` §4 and `docs/design/surfaces.md` §4.
/// Up: `serve_with` asks it first; `loong_reverse_ui` implements it.
/// Down: `handle_routed`.
/// Verify: `cargo test -p loong-web`.
pub trait Router: Send + Sync {
    /// The URL prefix this surface owns, e.g. `/reverse`. The portal keeps `/` and `/ws`.
    /// Purpose: The URL prefix this surface owns.
    fn prefix(&self) -> &str;
    /// Answer one request on the connection; the request head is already read into `head`.
    /// Purpose: Answer one request whose head is already read, or decline it.
    fn answer(&self, head: &str, stream: &mut TcpStream) -> Result<(), String>;
}

/// Accept connections until the process ends. Each connection gets a thread; the
/// session is behind a mutex, so two browsers cannot interleave one request.
/// Purpose: Accept connections until the process ends, one thread each, one session behind a mutex.
///
/// Serves: one request at a time reaches the session while responses stream out (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `loongagent web` after `bind`.
/// Down: `handle` and `std::thread::spawn`.
/// Verify: `cargo test -p loong-web`.
pub fn serve(session: Arc<Mutex<dyn Session>>, listener: TcpListener, token: String) {
    serve_with(session, listener, token, None);
}

/// Accept connections until the process ends, with the browser workspace layer on the socket.
/// Purpose: Accept connections until the process ends, seating every tab on the home workspace.
///
/// Serves: `loongagent web` — the multi-workspace chat surface (web-surface.md §1).
/// Design: `docs/design/web-surface.md` §§1–3.
/// Up: `crates/cli/src/web.rs`.
/// Down: `handle_web` and `std::thread::spawn`.
/// Verify: `cargo test -p loong-web` and `cargo test -p loongagent --test web_surface`.
pub fn serve_web(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
) {
    serve_web_with_models(
        listener,
        token,
        home,
        start_session,
        Arc::new(NoModelSetup),
        // No process was spawned by this call, so there is nothing for Stop to signal:
        // the route says as much instead of pretending (web-surface.md §4).
        Arc::new(|_: u32| {}),
    );
}

/// How the surface stops a running turn: signal the process behind a session.
///
/// It is injected rather than asked of the session for one reason: a running turn holds
/// the session's lock, so the only way to end one is to go around it — to the process
/// itself (`web-surface.md` §4). The CLI wires `loong_tui::interrupt` here, so the
/// browser's Stop and the terminal's esc are literally the same act, and this crate keeps
/// no second copy of the platform code. A surface with no child (`serve_web` in the tests)
/// passes a signal that does nothing.
/// Purpose: Signal the process a session talks to, ending the turn it is running.
///
/// Serves: `/api/interrupt`, the page's Stop button and its esc (web-surface.md §4).
/// Design: `docs/design/web-surface.md` §4.
/// Up: `serve_web_with_models`, which takes one from the surface that spawned the child.
/// Down: `handle_web`'s `interrupt` route.
/// Verify: `cargo test -p loong-web` (`stop_`) and `cargo test -p loongagent --test web_surface`.
pub type StopSignal = Arc<dyn Fn(u32) + Send + Sync>;

/// The same surface, with the model panel wired to a real setup.
///
/// The split exists so a surface with no panel — a test, or a build that cannot reach
/// the config files — says so once, in its call, instead of every call site carrying an
/// `Option` it will never fill.
/// Purpose: Serve the browser surface with the "add a model" panel wired to `models`.
///
/// Serves: `loongagent web`, whose panel adopts a provider into the user's own config
/// (web-surface.md §6).
/// Design: `docs/design/web-surface.md` §6.
/// Up: `crates/cli/src/web.rs`.
/// Down: `handle_web`, which passes `models` to the socket bridge.
/// Verify: `cargo test -p loong-web` (`model_`) and `cargo test -p loongagent --test web_surface`.
pub fn serve_web_with_models(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
) {
    serve_web_with_full(
        listener,
        token,
        home,
        start_session,
        models,
        stop,
        None,
        WebTransport::Websocket,
        DEFAULT_SESSION_TTL_SECONDS,
    );
}

/// Purpose: `serve_web_with_models` plus an optional login-page gate for a public listener.
///
/// Serves: the cloud-host deployment, where `--web-user`/`--web-password` guard routes
/// behind `/login` and its `loong_auth` cookie, with no URL token (surfaces.md §4).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `serve_web`, `crates/cli/src/web.rs`.
/// Down: `handle_web`, which checks the login cookie or the loopback origin.
/// Verify: `cargo test -p loong-web --lib a_server_with_credentials`.
pub fn serve_web_with_auth(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    auth: Option<(String, String)>,
) {
    serve_web_with_full(
        listener,
        token,
        home,
        start_session,
        Arc::new(NoModelSetup),
        Arc::new(|_: u32| {}),
        auth,
        WebTransport::Websocket,
        DEFAULT_SESSION_TTL_SECONDS,
    );
}

/// Purpose: `serve_web_with_models` plus an optional login-page gate for a public listener.
///
/// Serves: `crates/cli/src/web.rs` on a public listener with `--web-user`/`--web-password`.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `crates/cli/src/web.rs`.
/// Down: `serve_web_with_full`.
/// Verify: `cargo test -p loongagent --test web_surface`.
pub fn serve_web_with_models_auth(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
    auth: Option<(String, String)>,
) {
    serve_web_with_full(
        listener,
        token,
        home,
        start_session,
        models,
        stop,
        auth,
        WebTransport::Websocket,
        DEFAULT_SESSION_TTL_SECONDS,
    );
}

/// Purpose: `serve_web_with_models_auth` plus the transport choice: WebSocket or SSE.
///
/// Serves: `loongagent web --web-transport=sse`, the cloud-host deployment where SSE
/// clears proxies a WebSocket upgrade can trip on (web-cloud-host.md D2).
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D2.
/// Up: `crates/cli/src/web.rs`.
/// Down: `serve_web_with_full`.
/// Verify: `cargo test -p loong-web` and `cargo test -p loongagent --test web_surface`.
pub fn serve_web_with_transport(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
    auth: Option<(String, String)>,
    web_transport: WebTransport,
) {
    serve_web_with_session_ttl(
        listener,
        token,
        home,
        start_session,
        models,
        stop,
        auth,
        web_transport,
        DEFAULT_SESSION_TTL_SECONDS,
    );
}

/// Purpose: `serve_web_with_transport` with a configurable login lifetime (`--web-session-hours`).
///
/// Serves: `crates/cli/src/web.rs` when the operator sets session hours (surfaces.md §4).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `crates/cli/src/web.rs`.
/// Down: `serve_web_with_full`.
/// Verify: `cargo test -p loongagent --test web_surface`.
#[allow(clippy::too_many_arguments)]
pub fn serve_web_with_session_ttl(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
    auth: Option<(String, String)>,
    web_transport: WebTransport,
    session_ttl_seconds: u64,
) {
    serve_web_with_full(
        listener,
        token,
        home,
        start_session,
        models,
        stop,
        auth,
        web_transport,
        session_ttl_seconds,
    );
}

/// The one accept loop every `serve_web*` variant funnels into; `auth` is the only
/// knob the narrower entry points do not expose.
/// Purpose: Accept connections until the process ends, gating each on the optional credentials.
///
/// Serves: `serve_web*` variants — one loop behind them all (web-cloud-host.md D3).
/// Design: `docs/design/web-surface.md` §§1–3.
/// Up: `serve_web`, `serve_web_with_models`, `serve_web_with_models_auth`, `serve_web_with_auth`.
/// Down: `handle_web` and `std::thread::spawn`.
/// Verify: `cargo test -p loong-web` and `cargo test -p loongagent --test web_surface`.
fn serve_web_with_full(
    listener: TcpListener,
    token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
    auth: Option<(String, String)>,
    web_transport: WebTransport,
    session_ttl_seconds: u64,
) {
    let state = Arc::new(Mutex::new(app::State::new()));
    let sse_hub = app::SseHub::new();
    let spawn_sse = {
        let state = Arc::clone(&state);
        let home = home.clone();
        let start_session = Arc::clone(&start_session);
        let models = Arc::clone(&models);
        Arc::new(
            move |client: std::sync::Arc<app::SseClient>,
                  inbound: std::sync::mpsc::Receiver<String>| {
                let state = Arc::clone(&state);
                let home = home.clone();
                let start_session = Arc::clone(&start_session);
                let models = Arc::clone(&models);
                std::thread::spawn(move || {
                    let _ = app::run_sse(client, inbound, &state, &home, &*start_session, &*models);
                });
            },
        )
    };
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let state = Arc::clone(&state);
        let token = token.clone();
        let home = home.clone();
        let start_session = Arc::clone(&start_session);
        let models = Arc::clone(&models);
        let stop = Arc::clone(&stop);
        let auth = auth.clone();
        let session_ttl_seconds = session_ttl_seconds;
        let sse_hub = std::sync::Arc::clone(&sse_hub);
        let spawn_sse = std::sync::Arc::clone(&spawn_sse);
        std::thread::spawn(move || {
            if let Err(e) = handle_web(
                stream,
                state,
                token,
                home,
                start_session,
                models,
                stop,
                auth,
                session_ttl_seconds,
                web_transport,
                sse_hub,
                spawn_sse,
            ) {
                eprintln!("[web] {e}");
            }
        });
    }
}

/// Like `serve`, but the connections under the mounted surface's prefix go to it
/// first; the chat page and the socket stay the portal's either way.
/// Purpose: Accept connections, giving a mounted surface the ones under its prefix before the portal.
///
/// Serves: a session that carries a study surface beside the chat tab (reverse.md §4).
/// Design: `docs/design/reverse.md` §4.
/// Up: `loongagent reverse` after `bind`.
/// Down: `handle_routed` and `std::thread::spawn`.
/// Verify: `cargo test -p loong-web`.
pub fn serve_with(
    session: Arc<Mutex<dyn Session>>,
    listener: TcpListener,
    token: String,
    router: Option<Arc<dyn Router>>,
) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let session = Arc::clone(&session);
        let token = token.clone();
        let router = router.clone();
        std::thread::spawn(move || {
            if let Err(e) = handle_routed(stream, session, token, router) {
                eprintln!("[web] {e}");
            }
        });
    }
}

/// Purpose: Decide whether one request may pass the Basic Auth gate.
///
/// `expected` is `Some((user, password))` when the operator passed `--user` and
/// `--password`; `None` means the surface is loopback-only and the gate is open.
/// The auth is cookie-based: a successful login sets a signed cookie, and every
/// request after carries it. The browser's own Basic Auth dialog is not used.
///
/// Serves: `handle_web` on a `--web-user` listener: the `loong_auth` cookie carries
/// `<user>.<expires_unix>.<hmac>` signed with the password, valid for `session_ttl`
/// seconds from login and renewed by `GET /api/session` (surfaces.md §4).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `handle_web`.
/// Down: `session_cookie_value`, constant-time compare, and expiry check.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn check_auth(headers: &[&str], expected: Option<(&str, &str)>, now: u64) -> AuthCheck {
    let Some((user, password)) = expected else {
        return AuthCheck::Allowed;
    };
    let value = cookie_value(headers, "loong_auth");
    let Some(value) = value else {
        return AuthCheck::RedirectToLogin;
    };
    match parse_session_cookie(&value, password, now) {
        Some((name, expires)) if name == user => AuthCheck::Authenticated {
            user: name,
            expires,
        },
        _ => AuthCheck::RedirectToLogin,
    }
}

/// Purpose: Pull one named cookie's raw value out of the request's `Cookie` header(s).
///
/// Serves: `check_auth` and `handle_web`'s `/api/session` branch.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `check_auth`, `handle_web`.
/// Down: header splitting on `Cookie:` and `;`.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn cookie_value(headers: &[&str], wanted: &str) -> Option<String> {
    for line in headers {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("cookie") {
            continue;
        }
        for pair in value.split(';') {
            if let Some((k, v)) = pair.trim().split_once('=') {
                if k.trim() == wanted {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// Purpose: Current unix time in seconds for cookie expiry and renewal decisions.
/// Contract: `now_unix` returns whole seconds since 1970-01-01 UTC; tests pass their own clock.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Purpose: Default login lifetime — 24 hours (`--web-session-hours` overrides it).
const DEFAULT_SESSION_TTL_SECONDS: u64 = 24 * 60 * 60;

/// Purpose: Build the signed cookie value `<user>.<expires>.<hmac>` for one login.
///
/// Serves: `handle_login` (on sign-in) and `session_api_response` (on renewal).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `handle_login`, `session_api_response`, tests.
/// Down: `hmac_sha256_hex` with `password` as the key over `"{user}:{expires}"`.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn session_cookie_value(user: &str, expires: u64, password: &str) -> String {
    format!(
        "{user}.{expires}.{}",
        hmac_sha256_hex(password, &format!("{user}:{expires}"))
    )
}

/// Purpose: Verify and decode `<user>.<expires>.<hmac>`, returning `(user, expires)` while unexpired.
///
/// Serves: `check_auth` and `session_api_response` to reject tampered or expired cookies.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `check_auth`, `session_api_response`.
/// Down: `hmac_sha256_hex` and `constant_time_eq`.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn parse_session_cookie(value: &str, password: &str, now: u64) -> Option<(String, u64)> {
    let (head, sig) = value.rsplit_once('.')?;
    let (user, exp_str) = head.rsplit_once('.')?;
    if user.is_empty() || user.contains(';') || user.contains('\r') || user.contains('\n') {
        return None;
    }
    let expires: u64 = exp_str.parse().ok()?;
    if expires <= now {
        return None;
    }
    let expected = hmac_sha256_hex(password, &format!("{user}:{expires}"));
    if !constant_time_eq(sig.as_bytes(), expected.as_bytes()) {
        return None;
    }
    Some((user.to_string(), expires))
}

/// Purpose: HMAC-SHA256 of `message` keyed by `password`, hex-encoded.
/// Contract: pure deterministic MAC; shared by cookie signing and tests.
fn hmac_sha256_hex(password: &str, message: &str) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(password.as_bytes()).expect("hmac key");
    mac.update(message.as_bytes());
    hex_encode(&mac.finalize().into_bytes())
}

/// Purpose: Build the `200 OK` JSON answer (plus a renewal `Set-Cookie` past half-life) for `/api/session`.
///
/// Serves: `handle_web`'s `/api/session` route.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `handle_web`.
/// Down: `session_cookie_value` when the remaining life is under `ttl_seconds / 2`.
/// Verify: `cargo test -p loong-web --lib session_endpoint_reports_renews_and_logout_clears`.
fn session_api_response(
    auth: Option<(&str, &str)>,
    cookie_raw: &str,
    ttl_seconds: u64,
    now: u64,
) -> String {
    let Some((_u, password)) = auth else {
        return session_api_anonymous_response();
    };
    let Some((user, expires)) = parse_session_cookie(cookie_raw, password, now) else {
        return "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_string();
    };
    let remaining = expires.saturating_sub(now);
    let effective_expires = if remaining.saturating_mul(2) < ttl_seconds {
        now + ttl_seconds
    } else {
        expires
    };
    let body = serde_json::json!({
        "user": user,
        "expires_at": effective_expires,
        "ttl_seconds": ttl_seconds
    })
    .to_string();
    let renew_cookie = if effective_expires != expires {
        Some(format!(
            "loong_auth={}; Path=/; Max-Age={ttl_seconds}; HttpOnly; SameSite=Strict",
            session_cookie_value(&user, effective_expires, password)
        ))
    } else {
        None
    };
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\n"
    );
    if let Some(c) = renew_cookie {
        head.push_str(&format!("Set-Cookie: {c}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    head
}

/// Purpose: `/api/session` answer on a listener without credentials (`{"user":null}`).
/// Contract: pure HTTP response builder returning 200 OK JSON `{"user":null}` with `no-store`.
fn session_api_anonymous_response() -> String {
    let body = r#"{"user":null}"#;
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Purpose: `POST /logout` — clear `loong_auth` in the browser and send it back to `/login`.
/// Contract: pure HTTP response builder returning 303 to `/login` and a `Max-Age=0` cookie.
fn logout_response() -> String {
    "HTTP/1.1 303 See Other\r\nLocation: /login\r\nSet-Cookie: loong_auth=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        .to_string()
}

/// Purpose: Decide whether a request comes from this server's own pages when no login is set.
///
/// Serves: `handle_web` on a loopback listener without `--web-user`, replacing `#token=` with a
/// cross-site check: browsers always attach `Origin` to a WebSocket handshake and cross-origin
/// requests, and modern browsers attach `Sec-Fetch-Site` to fetch, XHR and WebSockets.
/// `Sec-Fetch-Site: same-origin` or `none` passes outright (so a reverse proxy that rewrites the
/// `Host` header cannot break same-origin pages); otherwise `Origin` must match the `Host` header.
/// Requests with neither header (curl, scripts) pass — a cross-site web page never omits both.
/// Contract: `docs/design/surfaces.md` §4 — loopback requests pass a same-origin check.
/// Design: `docs/design/surfaces.md` §4 (ADR-0009).
/// Up: `handle_web`.
/// Down: header parsing only.
/// Verify: `cargo test -p loong-web --lib loopback_without_password_uses_origin_not_token`.
fn origin_is_same(headers: &[&str]) -> bool {
    let header_value = |name: &str| -> Option<&str> {
        headers.iter().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case(name) {
                Some(v.trim())
            } else {
                None
            }
        })
    };
    if let Some(site) = header_value("sec-fetch-site") {
        let site = site.to_ascii_lowercase();
        return site == "same-origin" || site == "none";
    }
    let Some(origin) = header_value("origin") else {
        return true;
    };
    if origin.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or("");
    let Some(host) = header_value("host") else {
        return false;
    };
    authority.eq_ignore_ascii_case(host)
}

/// Purpose: Write an already-formatted HTTP response to a stream after consuming its request.
/// Contract: `handle_web` uses it for `/api/session` and `/logout` plain HTTP replies.
fn write_static_response(mut stream: TcpStream, response: &str) -> Result<(), String> {
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    stream
        .write_all(response.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Refuse a cross-site request on a loopback listener with a 403.
///
/// Serves: `handle_web` when `origin_is_same` fails, on both plain HTTP routes and the
/// WebSocket upgrade (where a non-101 status makes the browser's handshake fail).
/// Design: `docs/design/surfaces.md` §4 (ADR-0009).
/// Up: `handle_web`, `websocket_web`.
/// Down: the 403 write.
/// Verify: `cargo test -p loong-web --lib loopback_without_password_uses_origin_not_token`.
fn refuse_cross_site(mut stream: TcpStream) -> Result<(), String> {
    // Drain the request first: closing a socket with unread bytes makes the kernel
    // answer RST, and the client sees a reset instead of the 403.
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let body = "cross-site request refused";
    let head = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Hex-encode bytes without a dependency.
/// Contract: `hmac_sha256_hex` hex-encodes its HMAC digest; pure byte-to-lowercase-hex conversion.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Purpose: Compare two byte strings without an early exit on the first difference.
///
/// Serves: `check_auth`, so a wrong cookie and a missing cookie are
/// indistinguishable by timing.
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D3.
/// Up: `check_auth`.
/// Down: none.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Purpose: What the login-cookie check decided for one request.
///
/// Serves: `handle_web`'s cookie gate: `Allowed` serves the route, `RedirectToLogin`
/// sends the browser to `/login` (303).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `check_auth` callers in `handle_web`.
/// Down: `redirect_to_login` and the per-route handlers.
/// Verify: `cargo test -p loong-web --lib login_cookie_alone_opens_every_web_route`.
#[derive(Debug, PartialEq)]
enum AuthCheck {
    /// The request is allowed through without credentials configured.
    Allowed,
    /// The request carries a valid login cookie for `user` until `expires`.
    Authenticated {
        /// The signed-in account's name, shown in the banner.
        user: String,
        /// Unix seconds at which the login expires.
        expires: u64,
    },
    /// The request needs to log in first.
    RedirectToLogin,
}

/// Purpose: Refuse a request whose token is missing or wrong.
///
/// Serves: a loopback surface is not authorisation on its own (reverse.md §4.2).
/// Design: `docs/design/reverse.md` §4.2.
/// Up: `handle_routed` for a mounted surface's data route.
/// Down: the 401 write.
/// Verify: `cargo test -p loong-web`.
fn refuse_without_token(mut stream: TcpStream) -> Result<(), String> {
    // Drain the request first: closing a socket with unread bytes makes the
    // kernel answer RST, and the client then sees a reset instead of the 401.
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let body = "missing or wrong token; open the URL printed by loongagent reverse";
    let head = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Redirect a request to the login page.
///
/// Serves: `handle_web`'s auth gate, so a browser without a valid cookie lands on
/// the login form rather than a bare 401.
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D3.
/// Up: `handle_web`.
/// Down: `stream.write_all`.
/// Verify: `cargo test -p loong-web --lib a_server_with_credentials`.
fn redirect_to_login(mut stream: TcpStream) -> Result<(), String> {
    // Read the request head (it was only peeked), then answer. A GET has no body.
    let mut buffer = [0u8; 4096];
    let mut raw: Vec<u8> = Vec::new();
    loop {
        let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if raw.len() > 64 * 1024 {
            break;
        }
    }
    let body = "redirecting to /login";
    let response = format!(
        "HTTP/1.1 303 See Other\r\nLocation: /login\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Handle `POST /login`: check the form and set the cookie, or re-show the form.
///
/// Serves: the cloud-host deployment's sign-in (surfaces.md §4).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `handle_web`'s auth gate.
/// Down: `session_cookie_value`, `login_page_after_read`.
/// Verify: `cargo test -p loong-web --lib a_server_with_credentials`.
fn handle_login(
    mut stream: TcpStream,
    expected: Option<(&str, &str)>,
    ttl_seconds: u64,
) -> Result<(), String> {
    // The head was only peeked; consume it now, then read the body.
    let mut buffer = [0u8; 4096];
    let mut raw: Vec<u8> = Vec::new();
    loop {
        let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            return Err("connection closed".to_string());
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if raw.len() > 64 * 1024 {
            return Err("request too large".to_string());
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let body_start = split + 4;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let want = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let body = if raw.len() - body_start >= want {
        String::from_utf8_lossy(&raw[body_start..body_start + want]).to_string()
    } else {
        let mut body = raw[body_start..].to_vec();
        while body.len() < want {
            let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8_lossy(&body[..want.min(body.len())]).to_string()
    };
    let params: std::collections::HashMap<_, _> = body
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((url_decode(k), url_decode(v)))
        })
        .collect();
    let user = params.get("user").map(|s| s.as_str()).unwrap_or("");
    let password = params.get("password").map(|s| s.as_str()).unwrap_or("");
    if let Some((expected_user, expected_pass)) = expected {
        if constant_time_eq(user.as_bytes(), expected_user.as_bytes())
            & constant_time_eq(password.as_bytes(), expected_pass.as_bytes())
        {
            let value = session_cookie_value(user, now_unix() + ttl_seconds, password);
            let cookie = format!(
                "loong_auth={value}; Path=/; Max-Age={ttl_seconds}; HttpOnly; SameSite=Strict"
            );
            let body = "redirecting to /";
            let head = format!(
                "HTTP/1.1 303 See Other\r\nLocation: /\r\nSet-Cookie: {cookie}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            return stream
                .write_all(head.as_bytes())
                .and_then(|_| stream.flush())
                .map_err(|e| e.to_string());
        }
    }
    // Wrong credentials: show the form again with the error. The request is already
    // consumed, so answer without reading.
    login_page_after_read(stream, Some("用户名或密码错误"), ttl_seconds)
}

/// Purpose: Answer the login page: a form that posts to itself.
///
/// Serves: the cloud-host deployment, where the listener is public and the page
/// must not open to anyone who can reach the port (web-cloud-host.md D3).
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D3.
/// Up: `handle_web` for `GET /login`.
/// Down: the TCP writes.
/// Verify: `cargo test -p loong-web --lib a_server_with_credentials`.
fn login_page(mut stream: TcpStream, error: Option<&str>, ttl_seconds: u64) -> Result<(), String> {
    // Read the request head (it was only peeked), then answer. A GET has no body.
    let mut buffer = [0u8; 4096];
    let mut raw: Vec<u8> = Vec::new();
    loop {
        let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() > 64 * 1024 {
            break;
        }
    }
    login_page_after_read(stream, error, ttl_seconds)
}

/// Purpose: Answer the login page when the request has already been read.
///
/// Serves: `handle_login` for a wrong password, where the body is consumed and the
/// stream only needs the response.
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D3.
/// Up: `handle_login`.
/// Down: the TCP writes.
/// Verify: `cargo test -p loong-web --lib a_server_with_credentials`.
fn login_page_after_read(
    mut stream: TcpStream,
    error: Option<&str>,
    ttl_seconds: u64,
) -> Result<(), String> {
    let error_html = error.map_or(String::new(), |e| format!("<p class=\"error\">{e}</p>"));
    let ttl_hours = ttl_seconds / 3600;
    let body = format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>loongagent — 登录</title>
<style>
  body {{ font-family: system-ui, sans-serif; background: #0a0a0a; color: #e0e0e0;
         display: flex; align-items: center; justify-content: center; min-height: 100vh; margin: 0; }}
  form {{ background: #1a1a1a; padding: 2rem; border-radius: 8px; min-width: 320px; }}
  h1 {{ margin: 0 0 1.5rem; font-size: 1.25rem; font-weight: 500; }}
  label {{ display: block; margin-bottom: 0.5rem; font-size: 0.875rem; color: #888; }}
  input {{ width: 100%; padding: 0.5rem; margin-bottom: 1rem; background: #0a0a0a;
          border: 1px solid #333; border-radius: 4px; color: #e0e0e0; box-sizing: border-box; }}
  button {{ width: 100%; padding: 0.75rem; background: #3b82f6; color: white; border: none;
           border-radius: 4px; cursor: pointer; font-size: 1rem; }}
  button:hover {{ background: #2563eb; }}
  .error {{ color: #ef4444; font-size: 0.875rem; margin-bottom: 1rem; }}
  .hint {{ color: #777; font-size: 0.78rem; margin: 0.9rem 0 0; }}
</style>
</head>
<body>
<form method="post" action="/login">
  <h1>loongagent</h1>
  {error_html}
  <label for="user">用户名</label>
  <input type="text" id="user" name="user" required autofocus>
  <label for="password">密码</label>
  <input type="password" id="password" name="password" required>
  <button type="submit">登录</button>
  <p class="hint">登录有效期 {ttl_hours} 小时，正常使用会自动续期；超时需重新登录。</p>
</form>
</body>
</html>"#
    );
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Decode a URL-encoded form field from `application/x-www-form-urlencoded`.
///
/// Serves: `handle_login` when parsing the posted username and password.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `handle_login`.
/// Down: std string formatting only.
/// Verify: `cargo test -p loong-web --lib auth_`.
fn url_decode(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            let h1 = chars.next().and_then(|c| c.to_digit(16));
            let h2 = chars.next().and_then(|c| c.to_digit(16));
            if let (Some(h1), Some(h2)) = (h1, h2) {
                out.push(char::from_u32(h1 * 16 + h2).unwrap_or(c));
            } else {
                out.push(c);
            }
        } else if c == '+' {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

/// Purpose: Read the token from a request head — `x-loong-token` header or `token` query.
///
/// Serves: the portal gates every mounted surface's data routes (reverse.md §4.2).
/// Design: `docs/design/reverse.md` §4.2.
/// Up: `handle_routed`.
/// Down: the head's lines and its request-line query.
/// Verify: `cargo test -p loong-web`.
fn presented_token(head: &str) -> Option<String> {
    let from_header = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("x-loong-token") {
            Some(value.trim().to_string())
        } else {
            None
        }
    });
    if from_header.is_some() {
        return from_header;
    }
    let target = head.lines().next()?.split_whitespace().nth(1)?;
    let query = target.split_once('?')?.1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .map(|token| token.to_string())
}

/// Purpose: Route one connection on the workspace surface: the page and assets, the icon,
/// the workspace picker's directory listing, or the socket.
/// Serves: `serve_web` for every accepted connection.
/// Design: `docs/design/web-surface.md` §5.
/// Up: `serve_web`.
/// Down: `websocket_web`, `static_page`, `icon`, `asset`, `browse`.
/// Verify: `cargo test -p loong-web` and `cargo test -p loongagent --test web_surface`.
fn handle_web(
    mut stream: TcpStream,
    state: Arc<Mutex<app::State>>,
    _token: String,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
    stop: StopSignal,
    auth: Option<(String, String)>,
    session_ttl_seconds: u64,
    web_transport: WebTransport,
    sse_hub: std::sync::Arc<app::SseHub>,
    spawn_sse: std::sync::Arc<
        dyn Fn(std::sync::Arc<app::SseClient>, std::sync::mpsc::Receiver<String>) + Send + Sync,
    >,
) -> Result<(), String> {
    // Peek (not read): the WebSocket handshake must see the request itself, while
    // a static request is ours to answer.
    let mut peek = [0u8; 4096];
    let peeked = stream.peek(&mut peek).map_err(|e| e.to_string())?;
    let head = String::from_utf8_lossy(&peek[..peeked]).to_string();
    let header_lines: Vec<&str> = head.lines().collect();
    // Two gates, never stacked, and neither asks the URL for a token (`surfaces.md` §4):
    // with `--web-user` the `loong_auth` cookie is the sole credential; without it (loopback
    // default) cross-site browser requests are refused by `Origin`/`Sec-Fetch-Site`.
    let request_line = head.lines().next().unwrap_or_default().to_string();
    let method = request_line.split_whitespace().next().unwrap_or("");
    let path = request_line.split_whitespace().nth(1).unwrap_or("");
    let bare_path = path.split('?').next().unwrap_or(path);
    if bare_path == "/login" && method == "POST" {
        return handle_login(
            stream,
            auth.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            session_ttl_seconds,
        );
    }
    if bare_path == "/login" && method == "GET" {
        return login_page(stream, None, session_ttl_seconds);
    }
    // Logout is a POST from this origin only (CSRF-safe), and clears the cookie.
    if bare_path == "/logout" && method == "POST" {
        if !origin_is_same(&header_lines) {
            return refuse_cross_site(stream);
        }
        return write_static_response(stream, &logout_response());
    }
    if auth.is_some() {
        match check_auth(
            &header_lines,
            auth.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
            now_unix(),
        ) {
            AuthCheck::RedirectToLogin => return redirect_to_login(stream),
            _ => {}
        }
    } else if !origin_is_same(&header_lines) {
        return refuse_cross_site(stream);
    }
    let is_upgrade = head.to_ascii_lowercase().contains("upgrade: websocket");
    if bare_path == "/ws" || is_upgrade {
        return websocket_web(stream, state, home, start_session, models);
    }
    let asked = path;
    let bare = bare_path;
    match bare {
        "/events" if web_transport == WebTransport::Sse => {
            // SSE stream: the client opens this once per tab. Auth already passed above.
            let id = query_value(asked, "id").unwrap_or_default();
            if id.is_empty() {
                return bad_request(stream, "missing ?id=");
            }
            return events_stream(stream, sse_hub, spawn_sse, &id);
        }
        "/rpc" if web_transport == WebTransport::Sse => {
            // The back-channel: the client POSTs one JSON-RPC line here.
            let id = query_value(asked, "id").unwrap_or_default();
            if id.is_empty() {
                return bad_request(stream, "missing ?id=");
            }
            let body = read_request_body(&mut stream)?;
            return rpc_post(stream, sse_hub, spawn_sse, &id, body);
        }
        "/app.js" => return asset(stream, APP_JS, "application/javascript; charset=utf-8"),
        "/style.css" => return asset(stream, STYLE_CSS, "text/css; charset=utf-8"),
        FAVICON_PATH | "/favicon.ico" => return icon(stream),
        "/api/session" => {
            let raw_cookie = cookie_value(&header_lines, "loong_auth").unwrap_or_default();
            let resp = session_api_response(
                auth.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
                &raw_cookie,
                session_ttl_seconds,
                now_unix(),
            );
            return write_static_response(stream, &resp);
        }
        "/api/browse" => {
            // The picker lists directories (web-surface.md §5). Auth passed above.
            return browse(stream, asked, &home);
        }
        "/api/files" => {
            // The composer's `@` picker asks for the workspace's files on every
            // keystroke (web-composer.md §2). Auth passed above.
            return files_under_workspace(stream, asked, &state);
        }
        "/api/interrupt" => {
            // The page's Stop button and its esc (web-composer.md §4). Auth passed above.
            return interrupt(stream, &state, &stop);
        }
        "/web-transport" => {
            // The page asks which transport to open before it opens the socket. Auth above.
            let body = match web_transport {
                WebTransport::Websocket => r#"{"transport":"websocket"}"#,
                WebTransport::Sse => r#"{"transport":"sse"}"#,
            };
            return asset(stream, body, "application/json");
        }
        _ => static_page(stream),
    }
}

/// Purpose: Route one connection to the mounted surface, the socket, or the page.
///
/// Serves: a session with a study surface mounted beside the chat tab (reverse.md §4).
/// Design: `docs/design/reverse.md` §4.
/// Up: `serve` and `serve_with` for every accepted connection.
/// Down: `Router::answer`, `websocket`, `static_page`.
/// Verify: `cargo test -p loong-web`.
fn handle_routed(
    mut stream: TcpStream,
    session: Arc<Mutex<dyn Session>>,
    token: String,
    router: Option<Arc<dyn Router>>,
) -> Result<(), String> {
    // Peek (not read): the WebSocket handshake must see the request itself, while
    // a static request is ours to answer.
    let mut peek = [0u8; 4096];
    let peeked = stream.peek(&mut peek).map_err(|e| e.to_string())?;
    let head = String::from_utf8_lossy(&peek[..peeked]).to_string();
    let request_line = head.lines().next().unwrap_or_default().to_string();
    let is_upgrade = head.to_ascii_lowercase().contains("upgrade: websocket");
    if request_line.contains("/ws") || is_upgrade {
        return websocket(stream, session, token);
    }
    // One icon for every page on this origin, before the router gets a say: the study tab asks
    // for it too, and its own router has no reason to know about images.
    let asked = request_line.split_whitespace().nth(1).unwrap_or("");
    if asked == FAVICON_PATH || asked == "/favicon.ico" {
        return icon(stream);
    }
    if let Some(router) = router {
        let path = request_line.split_whitespace().nth(1).unwrap_or("");
        let prefix = router.prefix();
        if path == prefix || path.starts_with(&format!("{prefix}/")) {
            // The surface's own page carries no secret (like the chat page); its
            // data routes do — one of them lists the filesystem (reverse.md §4.2).
            let bare_path = path.split('?').next().unwrap_or(path);
            let is_page = bare_path == prefix || bare_path == format!("{prefix}/");
            if !is_page && presented_token(&head).as_deref() != Some(token.as_str()) {
                return refuse_without_token(stream);
            }
            // The surface consumes the head itself: peek left it on the wire.
            let mut sink = [0u8; 8192];
            let read = stream.read(&mut sink).map_err(|e| e.to_string())?;
            let request_head = String::from_utf8_lossy(&sink[..read]).to_string();
            return router.answer(&request_head, &mut stream);
        }
    }
    static_page(stream)
}

/// Purpose: Answer a request for the site icon with the compiled-in PNG.
///
/// Serves: the chat page and the study tab, both of which name `/favicon.png`.
/// Design: `docs/design/reverse-ui.md` §Layout.
/// Up: `handle_routed`.
/// Down: `FAVICON` and the TCP writes.
/// Verify: `cargo test -p loong-web favicon`.
fn icon(mut stream: TcpStream) -> Result<(), String> {
    // Drain the request: an unread buffer makes the kernel answer RST instead of our bytes.
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\
         Cache-Control: max-age=86400\r\nConnection: close\r\n\r\n",
        FAVICON.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(FAVICON))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer a plain GET with the embedded page.
///
/// Serves: a demo needs no asset server and no bundler (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `handle` for a non-WebSocket request.
/// Down: `INDEX` and the TCP writes.
/// Verify: `cargo test -p loong-web`.
fn static_page(mut stream: TcpStream) -> Result<(), String> {
    // Consume the request headers; the page does not depend on them.
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let body = INDEX.as_bytes();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer a GET for one compiled-in asset with its content type.
/// Serves: `handle_web` for `/app.js` and `/style.css`.
/// Design: `docs/design/web-surface.md` §5.
/// Up: `handle_web`.
/// Down: the TCP writes.
/// Verify: `cargo test -p loong-web` (`asset_`).
fn asset(mut stream: TcpStream, body: &str, kind: &str) -> Result<(), String> {
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer the workspace picker's directory listing.
/// Serves: `handle_web` for `/api/browse`.
/// Design: `docs/design/web-surface.md` §5 — the picker lists directories only.
/// Up: `handle_web`.
/// Down: `sessions::browse`.
/// Verify: `cargo test -p loong-web` (`browse_`).
fn browse(mut stream: TcpStream, asked: &str, home: &std::path::Path) -> Result<(), String> {
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let (status, body) = match sessions::browse(asked, home) {
        Ok(body) => ("200 OK", body),
        Err(e) => ("400 Bad Request", json!({"error": e.0}).to_string()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: End the turn a session is running: the page's Stop button and its esc.
///
/// Serves: `handle_web` for `/api/interrupt` (web-surface.md §4).
/// Design: `docs/design/web-surface.md` §4.
/// Up: `handle_web`, after the token check.
/// Down: `app::busy_child`, `read_request_body`, the injected `StopSignal`.
/// Verify: `cargo test -p loong-web` (`stop_`).
/// Contract: it answers with `interrupted` and, when false, a `reason` in words — never a
/// bare status — because the page shows that answer in its status line.
fn interrupt(
    mut stream: TcpStream,
    state: &Arc<Mutex<app::State>>,
    stop: &StopSignal,
) -> Result<(), String> {
    // The session id travels in the body, not the query: a signal is not something a
    // stray link or an image tag on another origin can fire at this surface.
    let asked = serde_json::from_str::<Value>(&read_request_body(&mut stream)?)
        .ok()
        .and_then(|body| {
            body.get("session_id")
                .and_then(Value::as_str)
                .map(|id| id.to_string())
        });
    let (status, body) = match app::busy_child(state, asked.as_deref()) {
        Err(e) => (
            "500 Internal Server Error",
            json!({ "interrupted": false, "reason": e }),
        ),
        // Nothing to stop is not an error of the caller's: the turn may have answered
        // between the click and this request.
        Ok(None) => (
            "409 Conflict",
            json!({ "interrupted": false, "reason": "no turn is running" }),
        ),
        Ok(Some((_, None))) => (
            "409 Conflict",
            json!({ "interrupted": false, "reason": "this session has no process to signal" }),
        ),
        Ok(Some((_, Some(pid)))) => {
            stop(pid);
            ("200 OK", json!({ "interrupted": true }))
        }
    };
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer `GET /events` with an SSE stream that stays open and pushes lines as the
/// client's dispatch loop produces them.
///
/// Serves: the browser's `EventSource` on a cloud host, where SSE clears proxies a WebSocket
/// upgrade can trip on (web-cloud-host.md D2).
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D2.
/// Up: `handle_web`.
/// Down: `SseHub::subscribe` and the TCP writes.
/// Verify: `cargo test -p loong-web`.
fn events_stream(
    mut stream: TcpStream,
    hub: std::sync::Arc<app::SseHub>,
    spawn: std::sync::Arc<
        dyn Fn(std::sync::Arc<app::SseClient>, std::sync::mpsc::Receiver<String>) + Send + Sync,
    >,
    id: &str,
) -> Result<(), String> {
    // Drain the request: an unread buffer makes the kernel answer RST instead of our bytes.
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let (sender, receiver) = std::sync::mpsc::channel();
    hub.subscribe(id, &*spawn, sender);
    // `X-Accel-Buffering: no` tells an nginx reverse proxy not to buffer these pushes
    // (web-cloud-host.md D2): with default proxy buffering a `session.tree` reply can sit
    // in nginx's buffer and leave the page's sidebar on "加载中…" forever.
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                Cache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n";
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())?;
    for line in receiver {
        let frame = format!("data: {line}\n\n");
        if stream
            .write_all(frame.as_bytes())
            .and_then(|_| stream.flush())
            .is_err()
        {
            // The client went away; the loop's send to this subscriber will fail and
            // it is dropped from the list.
            break;
        }
    }
    Ok(())
}

/// Purpose: Answer `POST /rpc` by queueing its body as one JSON-RPC line for the client's loop.
///
/// Serves: the browser's back-channel on a cloud host, where the chat box needs only
/// server→client push plus a client POST (web-cloud-host.md D2).
/// Design: `docs/design/web-surface.md` §3 (SSE), `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D2.
/// Up: `handle_web`.
/// Down: `SseHub::post` (no extra socket reads).
/// Verify: `cargo test -p loong-web`.
fn rpc_post(
    mut stream: TcpStream,
    hub: std::sync::Arc<app::SseHub>,
    spawn: std::sync::Arc<
        dyn Fn(std::sync::Arc<app::SseClient>, std::sync::mpsc::Receiver<String>) + Send + Sync,
    >,
    id: &str,
    body: String,
) -> Result<(), String> {
    // The request head and body were already consumed by `read_request_body`. Reading
    // again here blocks forever on a keep-alive connection, where the browser sends no
    // further bytes — this stalled every `/rpc` call and left the workspace on "加载中".
    let (status, body_out) = match hub.post(id, &*spawn, body) {
        Ok(()) => ("200 OK", String::new()),
        Err(reason) => ("400 Bad Request", reason),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body_out.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body_out.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer a malformed request with a 400 and a reason in words.
///
/// Serves: the SSE routes, so a missing `?id=` is a clear error rather than a hang.
/// Design: `docs/superpowers/plans/2026-12-23-web-cloud-host.md` D2.
/// Up: `handle_web`.
/// Down: the TCP writes.
/// Verify: `cargo test -p loong-web`.
fn bad_request(mut stream: TcpStream, reason: &str) -> Result<(), String> {
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let head = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{reason}",
        reason.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Read a request's body, given that its head has only been peeked so far.
///
/// Serves: `interrupt`, the one route on this surface that takes a body.
/// Design: `docs/design/web-surface.md` §5.
/// Up: `interrupt`.
/// Down: the socket reads and the `Content-Length` header.
/// Verify: `cargo test -p loong-web` (`stop_`).
/// Contract: a request with no body answers the empty string, and a body over 64 KiB is
/// refused rather than buffered — this surface takes one field, not a payload.
fn read_request_body(stream: &mut TcpStream) -> Result<String, String> {
    let mut raw: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let split = raw.windows(4).position(|window| window == b"\r\n\r\n");
        let Some(split) = split else {
            let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
            if read == 0 {
                return Ok(String::new());
            }
            raw.extend_from_slice(&buffer[..read]);
            if raw.len() > 64 * 1024 {
                return Err("request too large".to_string());
            }
            continue;
        };
        let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
        let want = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let start = split + 4;
        if raw.len() - start >= want {
            return Ok(String::from_utf8_lossy(&raw[start..start + want]).to_string());
        }
        let read = stream.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            // A client that closed mid-body: answer with what arrived, and let the JSON
            // parse decide whether it was enough.
            return Ok(String::from_utf8_lossy(&raw[start..]).to_string());
        }
        raw.extend_from_slice(&buffer[..read]);
    }
}

/// Purpose: One decoded value from a request's query string, by name.
///
/// Serves: `files_under_workspace` for `q=`, `limit=` and `seat=`.
/// Design: `docs/design/web-composer.md` §2.
/// Up: `files_under_workspace`.
/// Down: `sessions::percent_decode`.
/// Verify: `cargo test -p loong-web` (`files_answer_ranks_the_typed_query`).
/// Contract: a missing name is `None`, not the empty string; the caller decides the default.
fn query_value(asked: &str, name: &str) -> Option<String> {
    let query = asked.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key == name {
            Some(sessions::percent_decode(value))
        } else {
            None
        }
    })
}

/// Purpose: Answer the composer's `@` picker: the seat's workspace files, ranked for the typed query.
///
/// Serves: `handle_web` for `/api/files`.
/// Design: `docs/design/web-composer.md` §2.
/// Up: `handle_web`, after the token check.
/// Down: `files::answer` and the workspace seat in `app::State`.
/// Verify: `cargo test -p loong-web` (`files_answer_`).
fn files_under_workspace(
    mut stream: TcpStream,
    asked: &str,
    state: &Arc<Mutex<app::State>>,
) -> Result<(), String> {
    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
    let query = query_value(asked, "q").unwrap_or_default();
    let limit: usize = query_value(asked, "limit")
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(10);
    // The seat is asked for by index, and resolved to a directory here: a page must
    // not be able to name a directory of its own choosing (web-composer.md §2).
    let dir = query_value(asked, "seat")
        .and_then(|raw| raw.parse::<usize>().ok())
        .and_then(|seat| {
            state
                .lock()
                .ok()
                .and_then(|st| st.workspaces.get(seat).map(|w| w.dir.clone()))
        });
    let (status, body) = match dir {
        Some(dir) => ("200 OK", files::answer(&dir, &query, limit)),
        None => (
            "400 Bad Request",
            json!({"error": "no such workspace seat"}).to_string(),
        ),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Answer a request whose exchange failed, so the page can stop the turn it started.
///
/// Serves: `websocket`, on a failed `Session::exchange`.
/// Design: `docs/design/web-composer.md` §5 — nothing may show a turn running whose
/// only ending was a line that will never arrive.
/// Up: the failure branch in `websocket`.
/// Down: the socket write; `serde_json` for the request's id.
/// Verify: `cargo test -p loong-web` (`a_transport_failure_is_an_event_not_a_hang`).
/// Contract: sends one JSON-RPC error carrying the request's own id. A line with no id
/// (a malformed request) is answered with a null id rather than not answered at all.
fn answer_the_failure(
    socket: &mut tungstenite::WebSocket<TcpStream>,
    request: &str,
    message: &str,
) -> Result<(), String> {
    let id = serde_json::from_str::<serde_json::Value>(request)
        .ok()
        .and_then(|request| request.get("id").cloned())
        .unwrap_or(serde_json::Value::Null);
    let answer = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32603, "message": message}
    })
    .to_string();
    socket
        .send(Message::text(answer))
        .and_then(|_| socket.flush())
        .map_err(|e| e.to_string())
}

/// Purpose: Accept the WebSocket handshake with the token check, then bridge messages to the session.
///
/// Serves: the browser drives the same JSON-RPC session as the TUI (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: `handle` when the request upgrades.
/// Down: `tungstenite::accept_hdr`, `Session::exchange` and the socket writes.
/// Verify: `cargo test -p loong-web`.
fn websocket(
    stream: TcpStream,
    session: Arc<Mutex<dyn Session>>,
    token: String,
) -> Result<(), String> {
    let mut socket = accept_hdr(stream, |request: &Request, response: Response| {
        let presented = request
            .uri()
            .query()
            .unwrap_or_default()
            .split('&')
            .find_map(|pair| pair.strip_prefix("token="));
        if presented == Some(token.as_str()) {
            return Ok(response);
        }
        // Refuse the handshake: a page that cannot present the token never gets a
        // socket, so a stray tab cannot drive the agent.
        Err(ErrorResponse::from(
            tungstenite::http::Response::builder()
                .status(tungstenite::http::StatusCode::UNAUTHORIZED)
                .body(Some(
                    "missing or wrong token; open the URL printed by `loongagent web`".to_string(),
                ))
                .expect("a static response is valid"),
        ))
    })
    .map_err(|e| format!("websocket handshake refused: {e}"))?;

    loop {
        let message = match socket.read() {
            Ok(message) => message,
            Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::Protocol(_)) => {
                return Ok(())
            }
            Err(e) => return Err(format!("reading from the browser: {e}")),
        };
        match message {
            Message::Text(text) => {
                // Held for the whole exchange: one request at a time reaches the
                // session, while each line goes out the moment it exists.
                let mut failure = None;
                {
                    let socket_ref = &mut socket;
                    let outcome = match session.lock() {
                        Ok(mut session) => session.exchange(text.as_str(), &mut |line| {
                            socket_ref
                                .send(Message::text(line))
                                .map_err(|e| format!("sending to the browser: {e}"))
                        }),
                        Err(_) => Err("the session is poisoned".to_string()),
                    };
                    if let Err(e) = outcome {
                        failure = Some(e);
                    }
                }
                match failure {
                    None => {}
                    Some(e) => {
                        // A transport failure is an event like any other, so the turn
                        // carries a line saying why it did not run...
                        let notice = json!({
                            "jsonrpc": "2.0",
                            "method": "event",
                            "params": {
                                "seq": 0, "id": "e-local", "parent_id": null,
                                "kind": "client.error", "ignorable": true,
                                "time_ms": 0, "data": {"message": e}
                            }
                        })
                        .to_string();
                        socket
                            .send(Message::text(notice))
                            .map_err(|e| e.to_string())?;
                        // ...and it is still an answer to the request, because the page
                        // settles that request on the line carrying its id: an event
                        // alone leaves the turn's spinner turning over a turn that
                        // nothing can end (web-composer.md §5).
                        answer_the_failure(&mut socket, text.as_str(), &e)?;
                    }
                }
            }
            Message::Close(_) => return Ok(()),
            Message::Ping(payload) => {
                socket
                    .send(Message::Pong(payload))
                    .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
    }
}

/// Purpose: Accept the WebSocket handshake with the token check, then hand the socket to the
/// workspace bridge.
/// Serves: `handle_web` when the request upgrades.
/// Design: `docs/design/web-surface.md` §3.
/// Up: `handle_web`.
/// Down: `tungstenite::accept_hdr`, `app::handle_ws`.
/// Verify: `cargo test -p loong-web` and `cargo test -p loongagent --test web_surface`.
fn websocket_web(
    stream: TcpStream,
    state: Arc<Mutex<app::State>>,
    home: PathBuf,
    start_session: Arc<
        dyn Fn(&std::path::Path, Option<&str>) -> Result<Started, String> + Send + Sync,
    >,
    models: Arc<dyn ModelSetup>,
) -> Result<(), String> {
    // Authentication already ran in `handle_web` (cookie gate or loopback origin check)
    // on this very socket — `accept_hdr` only completes the handshake.
    let mut socket = accept_hdr(stream, |_request: &Request, response: Response| {
        Ok(response)
    })
    .map_err(|e| format!("websocket handshake refused: {e}"))?;

    app::handle_ws(&mut socket, &state, &home, &*start_session, &*models)
}

/// A session that answers from a script: the web layer's own tests, and a way to
/// demo the page without a model behind it.
/// Purpose: A session that answers from a script, for tests and for a page demo without a model.
///
/// Serves: the web layer's own tests and a model-free demo (surfaces.md §4).
/// Design: `docs/design/surfaces.md` (ADR-0009).
/// Up: the tests in this module; no in-tree demo caller.
/// Down: `Session::exchange` and `serde_json`.
/// Verify: `cargo test -p loong-web`.
pub struct Echo(pub Vec<String>);

impl Session for Echo {
    /// Purpose: Emit the scripted lines, then a generic accepted result for the request id.
    ///
    /// Serves: a deterministic answer without a kernel (surfaces.md §4).
    /// Design: `docs/design/surfaces.md` (ADR-0009).
    /// Up: `websocket` through `Session`.
    /// Down: the scripted lines and the `json!` result.
    /// Verify: `cargo test -p loong-web`.
    fn exchange(
        &mut self,
        line: &str,
        sink: &mut dyn FnMut(String) -> Result<(), String>,
    ) -> Result<(), String> {
        let request: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        for line in self.0.clone() {
            sink(line)?;
        }
        sink(
            json!({"jsonrpc": "2.0", "id": id, "result": {"accepted": true, "turn_id": 1}})
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: the auth gate is a no-op when no credentials are configured.
    #[test]
    fn auth_disabled_allows_everything() {
        assert!(check_auth(&[], None, 1000) == AuthCheck::Allowed);
        let header = "Cookie: loong_auth=anything";
        assert!(check_auth(&[header], None, 1000) == AuthCheck::Allowed);
    }

    /// Purpose: a signed cookie naming the user and an unexpired timestamp is accepted.
    #[test]
    fn auth_accepts_matching_credentials_until_expiry() {
        let value = session_cookie_value("alice", 1000 + 3600, "secret");
        let header = format!("Cookie: loong_auth={value}");
        assert!(
            check_auth(&[header.as_str()], Some(("alice", "secret")), 1000)
                == AuthCheck::Authenticated {
                    user: "alice".to_string(),
                    expires: 1000 + 3600
                }
        );
        // One second past `expires`: refused.
        assert!(
            check_auth(&[header.as_str()], Some(("alice", "secret")), 1000 + 3600)
                == AuthCheck::RedirectToLogin
        );
    }

    /// Purpose: a wrong cookie, tampered expiry/user, or missing cookie is rejected.
    #[test]
    fn auth_rejects_wrong_missing_expired_and_tampered() {
        let expected = Some(("alice", "secret"));
        assert!(
            check_auth(&["Cookie: loong_auth=wrong"], expected, 1000) == AuthCheck::RedirectToLogin
        );
        assert!(check_auth(&[], expected, 1000) == AuthCheck::RedirectToLogin);
        assert!(check_auth(&["Cookie: other=1"], expected, 1000) == AuthCheck::RedirectToLogin);

        let value = session_cookie_value("alice", 5000, "secret");
        // Tampering with the expiry or swapping the user breaks the signature.
        let tampered_exp = value.replacen("5000", "99999", 1);
        assert!(
            check_auth(
                &[&format!("Cookie: loong_auth={tampered_exp}")],
                expected,
                1000
            ) == AuthCheck::RedirectToLogin
        );
        let tampered_user = value.replacen("alice", "bob", 1);
        assert!(
            check_auth(
                &[&format!("Cookie: loong_auth={tampered_user}")],
                expected,
                1000
            ) == AuthCheck::RedirectToLogin
        );
        // Old-format cookie (bare hex MAC without expiry) is refused.
        let old_hex = format!("{:0>64}", "a");
        assert!(
            check_auth(&[&format!("Cookie: loong_auth={old_hex}")], expected, 1000)
                == AuthCheck::RedirectToLogin
        );
        let _ = session_cookie_value("bob", 5000, "secret");
    }

    /// Purpose: `GET /api/session` reports user and expiry, renews past half-life, and `/logout` clears it.
    #[test]
    fn session_endpoint_reports_renews_and_logout_clears() {
        let ttl = 24 * 3600u64;
        let now = 1_700_000_000u64;
        let auth = Some(("alice", "secret"));
        // Early in life: no Set-Cookie renewal, user and expiry reported.
        let early = session_cookie_value("alice", now + ttl - 60, "secret");
        let resp = session_api_response(auth, &early, ttl, now);
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("\"user\":\"alice\""), "{resp}");
        assert!(
            !resp.to_ascii_lowercase().contains("set-cookie:"),
            "no early renewal: {resp}"
        );

        // Past half-life (less than 12h left): Set-Cookie extends expiry to now + ttl.
        let late_exp = now + 3600;
        let late = session_cookie_value("alice", late_exp, "secret");
        let resp = session_api_response(auth, &late, ttl, now);
        assert!(
            resp.contains("set-cookie:") || resp.contains("Set-Cookie:"),
            "renews: {resp}"
        );
        assert!(
            resp.contains(&format!("Max-Age={ttl}")),
            "cookie Max-Age: {resp}"
        );
        assert!(
            resp.contains(&format!("\"expires_at\":{}", now + ttl)),
            "new expiry: {resp}"
        );

        // Without credentials configured: {"user":null}, no login demanded.
        let anon = session_api_anonymous_response();
        assert!(anon.contains("\"user\":null"), "{anon}");
    }

    /// Purpose: The banner ships a session chip (username + logout button) driven by `/api/session`.
    #[test]
    fn page_has_username_and_logout_controls() {
        assert!(
            INDEX.contains("id=\"session-chip\""),
            "index.html has session chip"
        );
        assert!(
            INDEX.contains("id=\"session-user\""),
            "index.html has username label"
        );
        assert!(
            INDEX.contains("id=\"session-expiry\""),
            "index.html has expiry label"
        );
        assert!(
            INDEX.contains("id=\"logout-btn\""),
            "index.html has logout button"
        );
        assert!(
            APP_JS.contains("/api/session"),
            "app.js queries /api/session"
        );
        assert!(APP_JS.contains("/logout"), "app.js posts to /logout");
        assert!(
            STYLE_CSS.contains("#session-chip"),
            "style.css styles the chip"
        );
    }

    /// Purpose: Pins that a server started with credentials redirects to the login page,
    /// accepts a correct login, and serves the page with the cookie.
    ///
    /// Serves: the cloud-host deployment (web-cloud-host.md D3): a public listener
    /// must not open the page to anyone who can reach the port.
    #[test]
    fn a_server_with_credentials_gates_the_page() {
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        let home = std::env::temp_dir();
        std::thread::spawn(move || {
            serve_web_with_auth(
                listener,
                for_server,
                home,
                Arc::new(|_: &std::path::Path, session: Option<&str>| {
                    let id = session.unwrap_or("echo").to_string();
                    Ok(crate::Started {
                        session: Arc::new(Mutex::new(Echo(vec![]))) as Arc<Mutex<dyn Session>>,
                        session_id: id,
                        channel: None,
                        steer: None,
                    })
                }),
                Some(("alice".to_string(), "secret".to_string())),
            )
        });

        /// Purpose: Run one GET with an optional Cookie header and return the response.
        /// Contract: `auth_` tests call this helper; plain HTTP/1.1 round-trip over `TcpStream`.
        fn get(addr: SocketAddr, cookie: Option<&str>) -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            let header = cookie.map_or(String::new(), |c| format!("Cookie: {c}\r\n"));
            let request = format!("GET / HTTP/1.1\r\nHost: x\r\n{header}Connection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        }

        // No cookie: redirected to the login page.
        eprintln!("[test] step 1: no cookie");
        let refused = get(addr, None);
        eprintln!(
            "[test] step 1 done: {}",
            refused.lines().next().unwrap_or("")
        );
        assert!(refused.starts_with("HTTP/1.1 303"), "no cookie: {refused}");
        assert!(
            refused.contains("Location: /login"),
            "the refusal points at the login page: {refused}"
        );

        // Wrong cookie: same redirect.
        eprintln!("[test] step 2: wrong cookie");
        let wrong = get(addr, Some("loong_auth=wrong"));
        eprintln!("[test] step 2 done");
        assert!(wrong.starts_with("HTTP/1.1 303"), "wrong cookie: {wrong}");

        // Correct cookie: the page.
        eprintln!("[test] step 3: correct cookie");
        let value = session_cookie_value("alice", now_unix() + 3600, "secret");
        let page = get(addr, Some(&format!("loong_auth={value}")));
        eprintln!("[test] step 3 done");
        assert!(
            page.starts_with("HTTP/1.1 200 OK"),
            "matching cookie: {page}"
        );
        assert!(page.contains("loongagent"), "{page}");

        // The login page itself is served without a cookie.
        eprintln!("[test] step 4: login page");
        let login = {
            let mut stream = TcpStream::connect(addr).unwrap();
            let request = "GET /login HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        };
        eprintln!("[test] step 4 done");
        assert!(login.starts_with("HTTP/1.1 200 OK"), "login page: {login}");
        assert!(login.contains("<form"), "login page has a form: {login}");

        // A correct login POST sets the cookie and redirects.
        eprintln!("[test] step 5: login post");
        let login_post = {
            let mut stream = TcpStream::connect(addr).unwrap();
            let body = "user=alice&password=secret";
            let request = format!(
                "POST /login HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        };
        eprintln!("[test] step 5 done");
        assert!(
            login_post.starts_with("HTTP/1.1 303"),
            "login post redirects: {login_post}"
        );
        assert!(
            login_post.contains("Set-Cookie: loong_auth="),
            "login post sets a cookie: {login_post}"
        );
        assert!(
            login_post.contains("Location: /"),
            "login post redirects home: {login_post}"
        );

        // A wrong login POST shows the form again with an error.
        eprintln!("[test] step 6: wrong login post");
        let wrong_post = {
            let mut stream = TcpStream::connect(addr).unwrap();
            let body = "user=alice&password=wrong";
            let request = format!(
                "POST /login HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        };
        eprintln!("[test] step 6 done");
        assert!(
            wrong_post.starts_with("HTTP/1.1 200 OK"),
            "wrong login shows the form: {wrong_post}"
        );
        assert!(
            wrong_post.contains("用户名或密码错误"),
            "wrong login shows the error: {wrong_post}"
        );
    }

    use loong_schema::generated as gen;
    use tungstenite::client::IntoClientRequest;

    /// Purpose: Start a server with a fresh token on loopback for a test.
    ///
    /// Contract: `crates/web/src/lib.rs`.
    fn start(session: Arc<Mutex<dyn Session>>) -> (SocketAddr, String) {
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        std::thread::spawn(move || serve(session, listener, for_server));
        (addr, token)
    }

    /// Purpose: Pin that the words that streamed in raw are re-rendered before the turn
    /// closes — the fix for the transcript that showed markdown source: the final
    /// `message.appended` only re-renders while the draft is still open, so a close
    /// that drops the draft without rendering leaves the raw text on screen forever.
    #[test]
    fn a_closing_turn_renders_its_draft() {
        // The close itself renders: nothing may null the draft out from under it.
        let close = APP_JS
            .split("function closeTurn() {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("closeTurn is the one place a turn ends");
        let render = close
            .find("finishDraft(")
            .expect("closeTurn must call finishDraft(), or a turn ends on raw markdown");
        let drop = close
            .find("state.draft = null")
            .expect("closeTurn clears the draft it leaves behind");
        assert!(
            render < drop,
            "the draft must be rendered before it is dropped: {close}"
        );
        // The finish renders what streamed: the streamed text, not the finished
        // message, is the fallback when the final event never arrives.
        let finish = APP_JS
            .split("function finishDraft(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("finishDraft is the one place the draft is rendered");
        assert!(
            finish.contains("state.draftRaw"),
            "the fallback renders what streamed: {finish}"
        );
        assert!(
            finish.contains("renderWords("),
            "the draft is rendered, not left raw: {finish}"
        );
    }

    /// Purpose: Pin that markdown source becomes rendered words — headings, lists,
    /// tables, quotes and rules are elements, not the source a person had to read. The
    /// transcript showed `## 一、…` and `|---|---|` because the renderer only knew fences,
    /// `code` and **bold**; the caller saw markdown, not the reply.
    #[test]
    fn the_words_render_markdown_blocks() {
        // The body of one renderer helper: every top-level function here ends on a line
        // that is exactly `}`.
        let words = |name: &str| {
            APP_JS
                .split(&format!("function {name}("))
                .nth(1)
                .and_then(|rest| rest.split("\n}\n").next())
                .map(|body| body.to_owned())
                .unwrap_or_else(|| panic!("{name} is part of the words renderer"))
        };
        let render = words("renderWords");
        assert!(
            render.contains("wordsFence(") && render.contains("wordsProse("),
            "renderWords hands fences and prose to their renderers: {render}"
        );
        let prose = words("wordsProse");
        for (fragment, why) in [
            (
                "\"h\" + heading[1].length",
                "a heading is a heading element",
            ),
            (
                "wordsIsTable(",
                "a table is recognised before its rows are read",
            ),
            ("wordsTable(", "a table becomes a table"),
            ("\"hr\"", "a rule becomes a rule"),
            ("\"blockquote\"", "a quote becomes a quote"),
            ("wordsList(", "a list becomes a list"),
            ("wordsParagraph(", "plain lines are a paragraph"),
        ] {
            assert!(prose.contains(fragment), "{why}: {prose}");
        }
        let table = words("wordsTable");
        assert!(
            table.contains("\"th\"") && table.contains("\"td\""),
            "a table has its header and body cells: {table}"
        );
        let list = words("wordsList");
        assert!(
            list.contains("\"ol\"") && list.contains("\"ul\""),
            "a list is numbered or bulleted: {list}"
        );
        let inline = words("wordsInline");
        for fragment in ["\"strong\"", "\"em\"", "node(\"code\"", "wordsLink("] {
            assert!(
                inline.contains(fragment),
                "inline markdown is rendered: {inline}"
            );
        }
        // A fence keeps its language, whether or not one was written.
        assert!(
            words("wordsFence").contains("dataset.lang"),
            "a fence keeps its language tag"
        );
    }

    /// Purpose: Pin that the words are built as nodes and never become markup: every
    /// `innerHTML` in the client is an emptied box or a literal the client itself wrote,
    /// and there is no other sink, so a reply carrying `<img onerror=…>` stays text.
    #[test]
    fn the_words_never_become_markup() {
        for (number, line) in APP_JS.lines().enumerate() {
            let Some(at) = line.find("innerHTML") else {
                continue;
            };
            // Prose about innerHTML is not an assignment.
            let Some(value) = line[at + "innerHTML".len()..]
                .trim_start()
                .strip_prefix('=')
            else {
                continue;
            };
            let value = value.trim_start();
            assert!(
                value.starts_with("\"\"") || value.starts_with('\''),
                "line {}: innerHTML only clears a box or takes a literal the client wrote: {line}",
                number + 1
            );
        }
        for sink in ["outerHTML", "insertAdjacentHTML", "document.write"] {
            assert!(
                !APP_JS.contains(sink),
                "the client has no other markup sink: {sink}"
            );
        }
    }

    /// Purpose: Pin that a turn ends when the connection does — the socket's close and
    /// error handlers must fail every request in flight and stop the spinner, because a
    /// request that can never be answered leaves its promise open forever: the page then
    /// keeps a `Working…` spinner turning over a turn that already ended, and only a
    /// reload (which throws that state away) showed the truth.
    #[test]
    fn a_lost_connection_ends_the_turn() {
        let handler = APP_JS
            .split("function linkLost(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("linkLost is the one place a dead wire is answered");
        // The requests first, or the turn's own code never learns its answer is gone.
        // The map is copied before it is emptied, so clearing cannot lose a request and
        // a rejecting handler cannot mutate what is being walked.
        let snapshot = handler
            .find("[...state.pending.values()]")
            .expect("the requests in flight are collected before the map is emptied");
        let clear = handler
            .find("state.pending.clear()")
            .expect("the map is emptied so a second close rejects nothing twice");
        let fail = handler
            .find("request.reject(")
            .expect("every request in flight is failed: their promises can never settle");
        assert!(
            snapshot < clear && clear < fail,
            "collect, then clear, then fail each one: {handler}"
        );
        assert!(
            handler.contains("for (const request of inFlight)"),
            "every collected request is failed, not just the first: {handler}"
        );
        // And the turn's own indicators with it.
        assert!(
            handler.contains("setThinking(false)"),
            "a dead wire stops the spinner: {handler}"
        );
        assert!(
            handler.contains("closeTurn()"),
            "a dead wire closes the turn it leaves open: {handler}"
        );
        // Both ways a socket dies take that path, so neither can be forgotten alone.
        for (event, message) in [
            ("ws.onclose", "服务器关闭了连接"),
            ("ws.onerror", "连不上服务器"),
        ] {
            let body = APP_JS
                .split(&format!("{event} = () => {{"))
                .nth(1)
                .and_then(|rest| rest.split("\n  };").next())
                .unwrap_or_else(|| panic!("{event} is handled"));
            assert!(
                body.contains("linkLost("),
                "{event} must end the turn through linkLost: {body}"
            );
            assert!(
                body.contains(message),
                "{event} still says in words what happened: {body}"
            );
        }
        // The close must not be gated on the very flag it clears: a turn asked to close
        // while `state.running` is still true is this turn ending, not the next starting.
        let close = APP_JS
            .split("function closeTurn() {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("closeTurn is the one place a turn ends");
        assert!(
            !close.contains("state.running"),
            "closeTurn may not refuse to close a running turn: {close}"
        );
    }

    /// Purpose: Pin that the page only switches on event kinds the schema defines, and
    /// only reads fields those events carry — the page once handled `tool.called`,
    /// `decision.made` and `turn.completed`, none of which the protocol ever sends, so
    /// tool calls and policy decisions were silently dropped.
    #[test]
    fn the_page_speaks_the_schemas_event_vocabulary() {
        let kinds: Vec<&str> = gen::EVENT_KINDS.iter().map(|(kind, _)| *kind).collect();
        // The kinds the surface itself puts on the wire, beside the schema's: a bad
        // request is answered as an event so the page can show it in the transcript.
        let surface_local = ["client.error"];
        let handled: Vec<&str> = APP_JS
            .match_indices("case \"")
            .filter_map(|(at, marker)| {
                let rest = &APP_JS[at + marker.len()..];
                rest.find('"').map(|end| &rest[..end])
            })
            .collect();
        assert!(
            !handled.is_empty(),
            "the event switch was not found in app.js"
        );
        for kind in &handled {
            assert!(
                kinds.contains(kind) || surface_local.contains(kind),
                "app.js switches on `{kind}`, which is not an event kind — \
                 the schema's kinds are {kinds:?}"
            );
        }
        // The fields the client reads off each event, by kind. A name here that the
        // schema does not carry is a field the page would read as undefined.
        let fields: &[(&str, &[&str])] = &[
            ("tool.call", &["call_id", "tool", "args", "action_class"]),
            ("tool.result", &["call_id", "ok", "output"]),
            ("policy.decided", &["action_class", "verdict", "rule"]),
            (
                "approval.requested",
                &["request_id", "action_class", "reason"],
            ),
            ("message.appended", &["role", "text"]),
            (
                "compaction.applied",
                &["tokens_before", "tokens_after", "summary"],
            ),
            (
                "skill.invoked",
                &["name", "source", "args", "tokens", "error"],
            ),
            ("cost.recorded", &["tokens_in", "tokens_out", "usd_micros"]),
            ("permissions.relaxed", &["auto_approve"]),
        ];
        for (kind, names) in fields {
            for name in *names {
                assert!(
                    APP_JS.contains(&format!("data.{name}")),
                    "app.js never reads `data.{name}`, which `{kind}` carries"
                );
            }
        }
        // The names the page invented, gone for good: kinds checked as quoted strings,
        // fields as the `data.` reads they would be.
        for wrong in [
            "tool.called",
            "decision.made",
            "decision.synthesized",
            "tool.intercepted",
            "turn.started",
            "turn.completed",
            "model.switched",
            "session.resumed",
        ] {
            assert!(
                !APP_JS.contains(&format!("\"{wrong}\"")),
                "app.js still switches on `{wrong}`, which the protocol does not send"
            );
        }
        for wrong in [
            "data.cached_tokens",
            "data.context_window",
            "data.usd",
            "data.lines",
            "data.status",
            "data.command",
            "data.risk",
        ] {
            // `data.usd` must not match `data.usd_micros`, so the match has to end where
            // the identifier ends.
            let used = APP_JS.match_indices(wrong).any(|(at, found)| {
                !APP_JS[at + found.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            });
            assert!(
                !used,
                "app.js still reads `{wrong}`, which no event carries"
            );
        }
    }

    /// Purpose: Pins that a question is drawn held and only a decision greys it, so a
    /// refresh can neither invent an answer nor lose a live question.
    #[test]
    fn an_approval_goes_grey_by_its_decision() {
        let approval = APP_JS
            .split("function showApproval(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("showApproval is the one place an approval renders");
        let signature = approval.lines().next().unwrap_or("");
        assert_eq!(
            format!("function showApproval({signature}"),
            "function showApproval(data, replayed) {",
            "showApproval takes the replay flag, because a replayed box is drawn held"
        );
        assert!(
            approval.contains("if (replayed) hold(box);")
                && approval.contains("else openBox(box);"),
            "a question out of the log is drawn out of reach; one the stream just delivered is \
             already the kernel's to answer: {approval}"
        );
        assert!(
            approval.contains("box.dataset.request = data.request_id"),
            "the box carries the id its decisions quote, so the transcript can be walked by it: \
             {approval}"
        );
        let decided = APP_JS
            .split("function decideBox(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("decideBox is the one place a decision is drawn");
        assert!(
            decided.contains("answered") && decided.contains("disabled = true"),
            "a decided question is a record and takes its buttons out of reach: {decided}"
        );
        let find = APP_JS
            .split("function decideQuestions(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("decideQuestions is how a decision finds its box");
        assert!(
            find.contains("#chat .approval") && find.contains("box.dataset.request === requestId"),
            "a decision finds its question in the transcript, by the id it answers: {find}"
        );
        let on = APP_JS
            .split("case \"approval.decided\": {")
            .nth(1)
            .and_then(|rest| rest.split("      case ").next())
            .expect("approval.decided is drawn in onEvent");
        assert!(
            on.contains("decideQuestions(data.request_id"),
            "the decision must settle the box it answers: {on}"
        );
        // And the turn holding a live question stays unfolded: a replayed turn folds shut
        // as a record, but folding the one with an answerable question would hide the
        // buttons a refresh has just made reachable.
        let close = APP_JS
            .split("function closeTurn() {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("closeTurn is the one place a turn ends");
        assert!(
            close.contains(".approval:not(.answered):not(.expired)"),
            "a turn holding a live question must not fold shut: {close}"
        );
    }

    /// Purpose: Pins that only the kernel can make a question answerable — one pass after
    /// the log is drawn, `session.attach`'s `pending_approval`, read from the transcript.
    /// Without it the page guesses, and it guessed wrong in both directions: every
    /// replayed question clickable and doomed, then every replayed question greyed and a
    /// live one unanswerable.
    #[test]
    fn a_question_only_the_kernel_holds_can_be_answered() {
        let replay = APP_JS
            .split("async function replay(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("replay is where the log comes back into the page");
        assert!(
            replay.contains("session.attach"),
            "the kernel's word on what it waits for is `session.attach`'s \
             `pending_approval`, and it is a read: {replay}"
        );
        assert!(
            replay.contains("pending_approval"),
            "replay must ask the kernel which question is still live: {replay}"
        );
        assert!(
            replay.contains("if (known) retireQuestions(live);"),
            "no word from the kernel means no question is retired: a held box is already out \
             of reach, and a guess here is the bug: {replay}"
        );
        let ask = APP_JS
            .split("function retireQuestions(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("retireQuestions is what replay calls");
        assert!(
            ask.contains("#chat .approval") && ask.contains("box.dataset.request"),
            "the pass walks the transcript by id, so no second register can drift: {ask}"
        );
        assert!(
            ask.contains("openBox(box)"),
            "the question the kernel still waits for is the one made answerable: {ask}"
        );
        assert!(
            ask.contains("retireBox(box, RETIRED)"),
            "every other open question is put away: {ask}"
        );
        let retire = APP_JS
            .split("function retireBox(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("retireBox is the one place a dead question is put away");
        assert!(
            retire.contains("expired") && retire.contains("disabled"),
            "a retired question is greyed out of reach: {retire}"
        );
        assert!(
            !retire.contains("answered"),
            "nobody answered it, so it must not be drawn answered: {retire}"
        );
        let why = APP_JS
            .split("const RETIRED = ")
            .nth(1)
            .and_then(|rest| rest.split(";\n").next())
            .expect("RETIRED is the one line a dead question carries");
        assert!(
            why.contains("重新发一次提问"),
            "the transcript says what to do instead, like the TUI's repl: {why}"
        );
        // An answer the kernel refuses is the same fact arriving by the other road: the
        // box becomes the record it always was.
        let answer = APP_JS
            .split("const answer = (granted, scope) => {")
            .nth(1)
            .and_then(|rest| rest.split("\n  };").next())
            .expect("answer is where a click leaves the page");
        assert!(
            answer.contains("no approval is pending") && answer.contains("retireBox(box, RETIRED)"),
            "a refused answer must show a record, not a decision that never happened: {answer}"
        );
        assert!(
            answer.contains("openBox(box)"),
            "any other failure leaves the question answerable, so the person can retry: {answer}"
        );
    }

    /// Purpose: Pins that the page is served without a token because the socket is the gated part.
    #[test]
    fn the_page_is_served_without_a_token() {
        // The page itself carries no secret: it is the socket that is gated, so a
        // plain GET is fine over loopback.
        let session = Arc::new(Mutex::new(Echo(vec![])));
        let (addr, _) = start(session);
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        assert!(body.starts_with("HTTP/1.1 200 OK"), "{body}");
        assert!(body.contains("text/html"), "{body}");
        assert!(
            body.contains("loongagent"),
            "the page identifies itself: {body}"
        );
    }

    /// Purpose: Pins the model bar as a row of slots with keys and the YOLO switch as a
    /// control that reads the session's own record — the banner once offered a dropdown,
    /// and a region's shape is what a later refactor silently undoes (web-surface.md §4).
    #[test]
    fn the_banner_offers_every_model_at_once() {
        assert!(
            INDEX.contains("id=\"model-slots\""),
            "the models are slots on one row, not a menu"
        );
        // The model list is a row, not a menu. A `<select>` elsewhere is fine — the
        // add-model panel picks a *provider* from one, which is a catalogue, not a switch.
        let bar = INDEX
            .split("id=\"modelbar\"")
            .nth(1)
            .and_then(|rest| rest.split("</nav>").next())
            .expect("the model bar is in the page");
        assert!(
            !bar.contains("<select"),
            "no dropdown in the bar: every model is on screen (web-surface.md §4)"
        );
        assert!(
            INDEX.contains("id=\"add-model\""),
            "the bar carries the add-model button, and `id=\"add-model-dialog\"` the panel"
        );
        assert!(
            INDEX.contains("id=\"no-models\""),
            "an install with no model gets the warning before it gets anything else (web-surface.md §6)"
        );
        assert!(
            !bar.contains("id=\"model-now\""),
            "the selected model is said once, by its lit slot: a chip repeating the name \
             beside the row says the same thing twice"
        );
        assert!(
            APP_JS.contains("aria-current") && STYLE_CSS.contains(".slot.current"),
            "the lit slot must answer in more than colour — `aria-current` and a bold face"
        );
        assert!(
            INDEX.contains("id=\"yolo\""),
            "the banner carries the session's approval switch"
        );
        assert!(
            INDEX.contains("id=\"god\""),
            "the banner carries the third mode, beside the switch it extends (ADR-0022)"
        );
        assert!(
            APP_JS.contains("mode: mode"),
            "the button speaks the mode spelling, not only the boolean"
        );
        for wanted in [
            "ctrlKey",
            "ArrowRight",
            "ArrowLeft",
            "model.select",
            "model.reorder",
            "permissions.set",
            "permissions.relaxed",
            "model.configured",
            "model.providers",
            "model.add",
        ] {
            assert!(
                APP_JS.contains(wanted),
                "app.js does not carry `{wanted}`, so the bar has no key or the switch no state"
            );
        }
        // The chords the browser leaves alone: the letters on Alt, the arrows on Ctrl.
        // Ctrl+N ("new window") and Ctrl+P ("print") are the browser's, and Alt+←/→ are its
        // back/forward, so a page that binds them either loses the key or steals the action.
        for wanted in ["alt+n", "alt+p", "ctrl+←"] {
            assert!(
                INDEX.contains(wanted),
                "the bar does not print `{wanted}`, so the chord is only discoverable by trying"
            );
        }
        // Two chords, two acts: the letters switch, the arrows move the current model one
        // slot. Getting these mixed up is the bug this pins — Ctrl+arrow is not a switch.
        let action = APP_JS
            .split("function modelActionForKey(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("app.js reads the keys in modelActionForKey");
        let letters = action
            .find("act: \"switch\"")
            .expect("alt+n / alt+p switch");
        let arrows = action.find("act: \"order\"").expect("ctrl+arrows reorder");
        let alt_guard = action.find("if (e.altKey").expect("the letters are on Alt");
        let ctrl_guard = action
            .find("if (e.ctrlKey")
            .expect("the arrows are on Ctrl");
        assert!(
            alt_guard < letters && letters < ctrl_guard,
            "switching belongs to the Alt branch: a letter key inside the Ctrl branch would \
             take ctrl+n/ctrl+p from the browser"
        );
        assert!(
            ctrl_guard < arrows,
            "reordering belongs to the Ctrl branch, not to the letters"
        );
        assert!(
            APP_JS.contains("moveModel("),
            "the arrow chord must reach model.reorder, not stepModel: moving is not switching"
        );
        for wrong in ["ctrl+n", "ctrl+p", "alt+←", "alt+→"] {
            assert!(
                !INDEX.contains(wrong) && !APP_JS.contains(wrong),
                "`{wrong}` is bindable only by taking it from the browser"
            );
        }
        assert!(
            APP_JS.contains("e.altKey") && APP_JS.contains("e.ctrlKey"),
            "modelStepForKey must tell the two families apart, or one steals the other's keys"
        );
    }

    /// Purpose: Pins the GOD button as an ordinary toggle: one press switches it, the
    /// pill only ever reads `开` or `关`, and no amber armed state exists
    /// (web-surface.md §4).
    #[test]
    fn the_god_button_is_a_plain_toggle() {
        let render = APP_JS
            .split("function renderYolo()")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("app.js draws the switches in renderYolo");
        assert!(
            render.contains("god ? \"开\" : \"关\""),
            "the god pill reads only 开 or 关: it is an ordinary toggle (web-surface.md §4)"
        );
        assert!(
            !APP_JS.contains("再按"),
            "no armed state remains: nothing in app.js still says 再按"
        );
        assert!(
            !APP_JS.contains("godArmed"),
            "no armed-state timer remains in app.js"
        );
        assert!(
            !STYLE_CSS.contains("#god.arming"),
            "no armed-state styling remains in style.css"
        );
    }

    /// Purpose: Pins the banner's name and the inscription beside it: the wordmark is set
    /// in capitals, and the saying is the terminal's own — the two surfaces introduce
    /// themselves with the same words (web-surface.md §4, `surfaces.md` §3).
    #[test]
    fn the_banner_says_the_name_and_the_inscription() {
        assert!(
            INDEX.contains("<span class=\"wordmark\">LOONGAGENT</span>"),
            "the wordmark is a wordmark: capitals, not the command's spelling"
        );
        // The same words as `MARK_SUBLINE` in `crates/tui-app/src/lib.rs`: two halves and
        // the diamond between them. The runes are drawn as text, so a font that lacks them
        // shows boxes — but a page that drops them says half the saying.
        for half in ["兴云吐雾", "隐介藏形"] {
            assert!(
                INDEX.contains(half),
                "the inscription is missing `{half}`, so the banner says only one of the two"
            );
        }
        assert!(
            INDEX.contains("class=\"orn sep\">⋄"),
            "the halves are divided by the terminal's diamond"
        );
        assert!(
            STYLE_CSS.contains("#banner .mark .wordmark")
                && STYLE_CSS.contains("#banner .mark .subline"),
            "the name and the inscription are drawn by the banner's own rules"
        );
        assert!(
            STYLE_CSS.contains("#banner .mark .subline .orn"),
            "the runes take the frame's colour, not the text's: they frame the saying"
        );
    }

    /// Purpose: Pins the one thing that left the bar lighting nothing: the current model is
    /// `ModelList.selected`, not a field on each offering.
    /// Serves: the model bar's lit slot (web-surface.md §4).
    /// Design: `docs/design/web-surface.md` §4 and the schema's `ModelList`/`ModelOffering`.
    /// Up: `cargo test -p loong-web`.
    /// Down: `APP_JS`'s `markSelected`, checked against the wire shape the schema generates.
    /// Verify: `cargo test -p loong-web` (`the_model_bar_reads`).
    #[test]
    fn the_model_bar_reads_the_selected_name_the_schema_sends() {
        // The wire shape, built from the generated types rather than from a hand-written
        // object: a page that agrees with this test agrees with the server.
        let list = gen::ModelList {
            models: vec![gen::ModelOffering {
                name: "a".to_string(),
                model: "a-1".to_string(),
                provider: Some("fake".to_string()),
                context_window: Some(1000),
            }],
            selected: "a".to_string(),
        };
        let wire = serde_json::to_value(&list).expect("ModelList serialises");
        assert!(
            wire.get("selected").is_some(),
            "ModelList carries `selected`; the page must read it there"
        );
        let offering = wire["models"][0]
            .as_object()
            .expect("an offering is an object");
        assert!(
            !offering.contains_key("active"),
            "an offering carries no `active`: which one is current is `ModelList.selected`"
        );
        let keys: Vec<&str> = offering.keys().map(String::as_str).collect();

        // The page derives it, from that field, in one place.
        let derive = APP_JS
            .split("function markSelected(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("app.js derives the current model in markSelected");
        assert!(
            derive.contains("list.selected"),
            "markSelected must read `list.selected`, the field the schema sends"
        );
        assert!(
            derive.contains("m.active ="),
            "markSelected must write the derived `active` back onto each offering"
        );

        // And it is the *only* way `state.models` is filled from the wire: a bar that
        // stores the offerings raw has nothing to light, whatever the derivation says.
        let apply = APP_JS
            .split("function applyModelList(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("app.js folds a ModelList in applyModelList");
        assert!(
            apply.contains("markSelected(list)"),
            "applyModelList must go through markSelected, or the row lights nothing"
        );

        // And it reads nothing off an offering that the schema does not send. `active` is
        // the derived flag; everything else has to be a field of `ModelOffering`.
        let bar = APP_JS
            .split("function renderModels(")
            .nth(1)
            .and_then(|rest| rest.split("function stepModel(").next())
            .expect("app.js draws the bar in renderModels");
        let mut reads: Vec<&str> = bar
            .match_indices("m.")
            .filter_map(|(at, found)| {
                // Only a bare `m.` counts, so `dom.`-prefixed handles never match.
                let before = bar[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                    return None;
                }
                let rest = &bar[at + found.len()..];
                let end = rest
                    .find(|c: char| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                (end > 0).then(|| &rest[..end])
            })
            .collect();
        reads.sort_unstable();
        reads.dedup();
        for name in reads {
            assert!(
                keys.contains(&name) || name == "active",
                "the bar reads `m.{name}`, which `ModelOffering` does not carry (it has {keys:?})"
            );
        }
    }

    /// Purpose: Pins that the site icon is served as a PNG, at both paths a browser may ask for,
    /// so the tab is recognisable on the chat page and on the study tab.
    #[test]
    fn favicon_is_served_as_a_png() {
        let session = Arc::new(Mutex::new(Echo(vec![])));
        let (addr, _) = start(session);
        for path in [FAVICON_PATH, "/favicon.ico"] {
            let mut stream = TcpStream::connect(addr).unwrap();
            let request =
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = Vec::new();
            stream.read_to_end(&mut body).unwrap();
            let head = String::from_utf8_lossy(&body).to_string();
            assert!(head.starts_with("HTTP/1.1 200 OK"), "{path}: {head}");
            assert!(head.contains("Content-Type: image/png"), "{path}: {head}");
            assert!(body.ends_with(FAVICON), "{path}: the bytes are the icon");
        }
        // And the page names it, or no browser would ask.
        assert!(
            INDEX.contains("rel=\"icon\"") && INDEX.contains(&format!("href=\"{FAVICON_PATH}\"")),
            "the page points at the icon"
        );
    }

    /// Purpose: Pins that a WebSocket carries a request and gets the event and then the answer.
    #[test]
    fn a_websocket_carries_a_request_and_gets_the_answer_back() {
        let session = Arc::new(Mutex::new(Echo(vec![
            json!({"jsonrpc": "2.0", "method": "event", "params": {"kind": "message.appended", "data": {"role": "assistant", "text": "hello from the brain"}}}).to_string(),
        ])));
        let (addr, token) = start(session);
        let request = format!("ws://{addr}/ws?token={token}")
            .into_client_request()
            .unwrap();
        let (mut socket, _) = tungstenite::connect(request).unwrap();

        socket
            .send(Message::text(
                json!({"jsonrpc": "2.0", "id": 7, "method": "prompt.submit", "params": {"session_id": "s", "text": "hi"}}).to_string(),
            ))
            .unwrap();

        let first = socket.read().unwrap().into_text().unwrap().to_string();
        let second = socket.read().unwrap().into_text().unwrap().to_string();
        assert!(
            first.contains("message.appended"),
            "the event came first: {first}"
        );
        assert!(second.contains("\"id\":7"), "then the response: {second}");
        assert!(second.contains("accepted"), "{second}");
    }

    /// Purpose: Pins that a WebSocket without the token is refused.
    #[test]
    fn a_websocket_without_the_token_is_refused() {
        let session = Arc::new(Mutex::new(Echo(vec![])));
        let (addr, _) = start(session);
        let request = format!("ws://{addr}/ws").into_client_request().unwrap();
        match tungstenite::connect(request) {
            Err(e) => {
                let message = e.to_string();
                assert!(
                    message.contains("401") || message.contains("token"),
                    "{message}"
                );
            }
            Ok(_) => panic!("a connection without the token must not be accepted"),
        }
    }

    /// Purpose: Pins that lines reach the browser as the session produces them and the response comes last.
    #[test]
    fn lines_reach_the_browser_as_the_session_produces_them() {
        /// Purpose: A session that emits two delta lines and then a response, to pin streaming order.
        ///
        /// Serves: `lines_reach_the_browser_as_the_session_produces_them`.
        /// Design: `docs/design/surfaces.md` (ADR-0009).
        /// Up: that test only.
        /// Down: `Session::exchange`.
        /// Verify: `cargo test -p loong-web`.
        struct Scripted;
        impl Session for Scripted {
            /// Purpose: Emit two deltas, then the response, and return — the order is the point.
            ///
            /// Serves: `lines_reach_the_browser_as_the_session_produces_them`.
            /// Design: `docs/design/surfaces.md` (ADR-0009).
            /// Up: that test only.
            /// Down: the sink calls.
            /// Verify: `cargo test -p loong-web`.
            fn exchange(
                &mut self,
                _line: &str,
                sink: &mut dyn FnMut(String) -> Result<(), String>,
            ) -> Result<(), String> {
                sink(
                    json!({"jsonrpc": "2.0", "method": "model.delta", "params": {"text": "he"}})
                        .to_string(),
                )?;
                sink(
                    json!({"jsonrpc": "2.0", "method": "model.delta", "params": {"text": "llo"}})
                        .to_string(),
                )?;
                sink(json!({"jsonrpc": "2.0", "id": 1, "result": {"accepted": true}}).to_string())
            }
        }

        let session = Arc::new(Mutex::new(Scripted));
        let (addr, token) = start(session);
        let request = format!("ws://{addr}/ws?token={token}")
            .into_client_request()
            .unwrap();
        let (mut socket, _) = tungstenite::connect(request).unwrap();
        socket
            .send(Message::text(
                json!({"jsonrpc": "2.0", "id": 1, "method": "prompt.submit", "params": {}})
                    .to_string(),
            ))
            .unwrap();
        let one = socket.read().unwrap().into_text().unwrap().to_string();
        let two = socket.read().unwrap().into_text().unwrap().to_string();
        let three = socket.read().unwrap().into_text().unwrap().to_string();
        assert!(one.contains("\"he\""), "first delta streamed: {one}");
        assert!(two.contains("\"llo\""), "second delta streamed: {two}");
        assert!(three.contains("\"id\":1"), "the response last: {three}");
    }

    /// Purpose: Pins that a broken exchange is surfaced to the page as an event, not a hang,
    /// and that the request still gets an answer: the page's promise settles only on the
    /// answer carrying its id, so an event alone left the turn's spinner turning forever
    /// over a turn nothing could end.
    #[test]
    fn a_transport_failure_is_an_event_not_a_hang() {
        /// Purpose: A session that fails every exchange, to pin the failure notice.
        ///
        /// Serves: `a_transport_failure_is_an_event_not_a_hang`.
        /// Design: `docs/design/surfaces.md` (ADR-0009).
        /// Up: that test only.
        /// Down: `Session::exchange`.
        /// Verify: `cargo test -p loong-web`.
        struct Broken;
        impl Session for Broken {
            /// Purpose: Fail with a message the page can show.
            ///
            /// Serves: `a_transport_failure_is_an_event_not_a_hang`.
            /// Design: `docs/design/surfaces.md` (ADR-0009).
            /// Up: that test only.
            /// Down: nothing; the error is the output.
            /// Verify: `cargo test -p loong-web`.
            fn exchange(
                &mut self,
                _line: &str,
                _sink: &mut dyn FnMut(String) -> Result<(), String>,
            ) -> Result<(), String> {
                Err("the child died".to_string())
            }
        }

        let session = Arc::new(Mutex::new(Broken));
        let (addr, token) = start(session);
        let request = format!("ws://{addr}/ws?token={token}")
            .into_client_request()
            .unwrap();
        let (mut socket, _) = tungstenite::connect(request).unwrap();
        socket
            .send(Message::text(
                json!({"jsonrpc": "2.0", "id": 1, "method": "prompt.submit", "params": {}})
                    .to_string(),
            ))
            .unwrap();
        let line = socket.read().unwrap().into_text().unwrap().to_string();
        assert!(line.contains("client.error"), "{line}");
        assert!(line.contains("the child died"), "{line}");
        // The answer to the request itself: without it the page waits forever.
        let answer = socket.read().unwrap().into_text().unwrap().to_string();
        assert!(
            answer.contains("\"id\":1"),
            "the failure answers the request: {answer}"
        );
        assert!(
            answer.contains("\"error\""),
            "as an error, so the page can stop the turn: {answer}"
        );
        assert!(answer.contains("the child died"), "{answer}");
    }

    /// Purpose: Pins that a mounted surface's data routes are token-gated, and its page is not.
    #[test]
    fn a_mounted_surfaces_data_routes_carry_the_token() {
        /// Purpose: A study-surface stub that answers its own prefix with plain text.
        ///
        /// Serves: `a_mounted_surfaces_data_routes_carry_the_token`.
        /// Design: `docs/design/reverse.md` §4.
        /// Up: that test only.
        /// Down: `Router::answer`.
        /// Verify: `cargo test -p loong-web`.
        struct Stub;
        impl Router for Stub {
            /// Purpose: The stub owns `/study`.
            /// Contract: `crates/web/src/lib.rs`.
            fn prefix(&self) -> &str {
                "/study"
            }
            /// Purpose: Answer with a fixed body, like a study page would.
            /// Contract: `crates/web/src/lib.rs`.
            fn answer(&self, head: &str, stream: &mut TcpStream) -> Result<(), String> {
                let body = format!("stub answered: {}", head.lines().next().unwrap_or(""));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .map_err(|e| e.to_string())
            }
        }

        /// Purpose: Run one GET and return the whole response, for the route assertions.
        ///
        /// Serves: the token-gating test.
        /// Design: `docs/design/reverse.md` §4.
        /// Up: that test only.
        /// Down: the TCP round trip.
        /// Verify: `cargo test -p loong-web`.
        fn get(addr: SocketAddr, request: &str) -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        }

        let session = Arc::new(Mutex::new(Echo(vec![])));
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        std::thread::spawn(move || serve_with(session, listener, for_server, Some(Arc::new(Stub))));

        // The surface's own page is public, like the chat page.
        let body = get(
            addr,
            "GET /study HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(body.starts_with("HTTP/1.1 200 OK"), "the page: {body}");

        // Its data routes are not: without the token, a refusal.
        let body = get(
            addr,
            "GET /study/tree HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(
            body.starts_with("HTTP/1.1 401"),
            "no token, no data: {body}"
        );

        // The token opens them, as a header or as a query parameter.
        let body = get(
            addr,
            &format!("GET /study/tree HTTP/1.1\r\nHost: x\r\nx-loong-token: {token}\r\nConnection: close\r\n\r\n"),
        );
        assert!(body.contains("stub answered"), "with the header: {body}");
        let body = get(
            addr,
            &format!(
                "GET /study/tree?token={token} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(body.contains("stub answered"), "with the query: {body}");

        // A wrong token is refused, not merely ignored.
        let body = get(
            addr,
            "GET /study/tree?token=deadbeef HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(body.starts_with("HTTP/1.1 401"), "wrong token: {body}");
    }

    /// Purpose: A mounted surface answers under its prefix while the portal keeps `/` and `/ws`.
    #[test]
    fn a_mounted_surface_answers_under_its_prefix() {
        /// Purpose: A study-surface stub that answers its own prefix with plain text.
        ///
        /// Serves: `a_mounted_surface_answers_under_its_prefix`.
        /// Design: `docs/design/reverse.md` §4.
        /// Up: that test only.
        /// Down: `Router::answer`.
        /// Verify: `cargo test -p loong-web`.
        struct Stub;
        impl Router for Stub {
            /// Purpose: The stub owns `/study`.
            /// Contract: `crates/web/src/lib.rs`.
            fn prefix(&self) -> &str {
                "/study"
            }
            /// Purpose: Answer with a fixed body, like a study page would.
            /// Contract: `crates/web/src/lib.rs`.
            fn answer(&self, head: &str, stream: &mut TcpStream) -> Result<(), String> {
                let body = format!("stub answered: {}", head.lines().next().unwrap_or(""));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .map_err(|e| e.to_string())
            }
        }

        let session = Arc::new(Mutex::new(Echo(vec![])));
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        std::thread::spawn(move || serve_with(session, listener, for_server, Some(Arc::new(Stub))));

        // The prefix goes to the surface (its data routes carry the token, §4.2).
        let mut stream = TcpStream::connect(addr).unwrap();
        let request = format!(
            "GET /study/tree HTTP/1.1\r\nHost: x\r\nx-loong-token: {token}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        assert!(body.contains("stub answered: GET /study/tree"), "{body}");

        // The chat page stays the portal's.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        assert!(body.contains("loongagent"), "the portal page: {body}");

        // And the socket is still the portal's, token and all.
        let request = format!("ws://{addr}/ws?token={token}")
            .into_client_request()
            .unwrap();
        let (mut socket, _) = tungstenite::connect(request).unwrap();
        socket.send(Message::text("{}")).unwrap();
        let answer = socket.read().unwrap().into_text().unwrap().to_string();
        assert!(answer.contains("accepted"), "{answer}");
    }

    /// Purpose: The workspace surface serves the page, its assets, and refuses the picker without a token.
    #[test]
    fn the_workspace_surface_serves_assets_and_gates_the_picker() {
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        let home = std::env::temp_dir();
        std::thread::spawn(move || {
            serve_web(
                listener,
                for_server,
                home,
                Arc::new(|_: &std::path::Path, session: Option<&str>| {
                    let id = session.unwrap_or("echo").to_string();
                    Ok(crate::Started {
                        session: Arc::new(Mutex::new(Echo(vec![]))) as Arc<Mutex<dyn Session>>,
                        session_id: id,
                        channel: None,
                        steer: None,
                    })
                }),
            )
        });

        /// Purpose: Run one GET and return the whole response.
        ///
        /// Serves: the workspace-surface test's assertions.
        /// Design: `docs/design/web-surface.md` §5.
        /// Up: that test only.
        /// Down: the TCP round trip.
        /// Verify: `cargo test -p loong-web`.
        fn get(addr: SocketAddr, request: &str) -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        }

        let page = get(
            addr,
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(page.starts_with("HTTP/1.1 200 OK"), "the page: {page}");
        assert!(page.contains("loongagent"), "{page}");

        let js = get(
            addr,
            "GET /app.js HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(js.contains("application/javascript"), "{js}");
        let css = get(
            addr,
            "GET /style.css HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(css.contains("text/css"), "{css}");

        let cross_site = get(
            addr,
            "GET /api/browse HTTP/1.1\r\nHost: x\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n",
        );
        assert!(
            cross_site.starts_with("HTTP/1.1 403"),
            "cross site: {cross_site}"
        );
        let listed = get(
            addr,
            "GET /api/browse HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(
            listed.starts_with("HTTP/1.1 200 OK"),
            "loopback needs no token: {listed}"
        );
        assert!(listed.contains("\"dirs\""), "{listed}");
    }

    /// Purpose: Pins the `@` picker's route: token-gated, seat-addressed, ranked, and closed to an unknown seat.
    /// Serves: the composer's file list (`web-composer.md` §2).
    /// Design: `docs/design/web-composer.md` §2.
    /// Up: `cargo test -p loong-web`.
    /// Down: `serve_web`, `handle_web` and `files::answer`.
    /// Verify: `cargo test -p loong-web`.
    #[test]
    fn the_file_route_ranks_the_typed_query_and_refuses_an_unknown_seat() {
        // A workspace of its own: seat 0 is the home directory the surface is opened on.
        let home = std::env::temp_dir().join(format!("loong-web-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("src")).unwrap();
        std::fs::write(home.join("src/main.rs"), b"fn main() {}").unwrap();
        std::fs::write(home.join("docs/notes.md"), b"x").ok();

        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let token = random_token().unwrap();
        let for_server = token.clone();
        let served_dir = home.clone();
        std::thread::spawn(move || {
            serve_web(
                listener,
                for_server,
                served_dir,
                Arc::new(|_: &std::path::Path, session: Option<&str>| {
                    let id = session.unwrap_or("echo").to_string();
                    Ok(crate::Started {
                        session: Arc::new(Mutex::new(Echo(vec![]))) as Arc<Mutex<dyn Session>>,
                        session_id: id,
                        channel: None,
                        steer: None,
                    })
                }),
            )
        });

        /// Purpose: Run one GET and return the whole response.
        /// Contract: the connection is closed by the server, so reading to the end is the body.
        fn get(addr: SocketAddr, request: &str) -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            let mut body = String::new();
            stream.read_to_string(&mut body).unwrap();
            body
        }

        let refused = get(
            addr,
            "GET /api/files?seat=0&q=main HTTP/1.1\r\nHost: x\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n",
        );
        assert!(refused.starts_with("HTTP/1.1 403"), "cross site: {refused}");

        let unknown = get(
            addr,
            "GET /api/files?seat=9&q=main HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(
            unknown.starts_with("HTTP/1.1 400"),
            "a page must not name a directory by seat it does not have: {unknown}"
        );

        // Seat 0 is a workspace the page opened, as the real page does before any
        // session exists: the seat is resolved on the server, never named by the page.
        let request = format!("ws://{addr}/ws?token={token}")
            .into_client_request()
            .unwrap();
        let (mut socket, _) = tungstenite::connect(request).unwrap();
        socket
            .send(Message::text(
                json!({"jsonrpc": "2.0", "id": 1, "method": "workspace.add",
                       "params": {"dir": home.to_string_lossy()}})
                .to_string(),
            ))
            .unwrap();
        loop {
            let line = socket.read().unwrap().into_text().unwrap().to_string();
            let parsed: Value = serde_json::from_str(&line).unwrap();
            if parsed.get("id") == Some(&json!(1)) {
                break;
            }
        }

        let ranked = get(
            addr,
            &format!(
                "GET /api/files?token={token}&seat=0&q=main HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
            ),
        );
        std::fs::remove_dir_all(&home).unwrap();

        assert!(ranked.starts_with("HTTP/1.1 200 OK"), "{ranked}");
        assert!(ranked.contains("\"src/main.rs\""), "{ranked}");
    }

    /// Purpose: Pins the composer's `@` picker: the markup, the route it asks, and the word-boundary rule.
    /// Serves: typing `@` to name a workspace file (`web-composer.md` §2).
    /// Design: `docs/design/web-composer.md` §2.
    /// Up: `cargo test -p loong-web`.
    /// Down: `INDEX`, `APP_JS`, `STYLE_CSS` and `files::answer`'s route.
    /// Verify: `cargo test -p loong-web` (`the_composer_names`).
    #[test]
    fn the_composer_names_workspace_files_with_at() {
        assert!(
            INDEX.contains("id=\"file-picker\""),
            "the composer needs a place to draw the `@` list"
        );
        assert!(
            STYLE_CSS.contains("#file-picker"),
            "the list must be drawn somewhere, and above the input it would cover it"
        );
        assert!(
            APP_JS.contains("`/api/files?seat=${state.seat}`"),
            "the picker asks the route that holds the workspace's files"
        );
        // The seat, not a path: a page must not be able to list a directory of its
        // own choosing through this route.
        assert!(
            APP_JS.contains("seat=${state.seat}"),
            "the picker names the workspace it sits on, and the server resolves it"
        );
        // `@` opens the list only at a word boundary, so `a@b` stays a plain address.
        let rule = APP_JS
            .split("function mentionAtCaret(")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("mentionAtCaret is the one place the mention is read");
        assert!(
            rule.contains("boundary"),
            "a mention begins at a word boundary: {rule}"
        );
        assert!(
            rule.contains("/\\s/"),
            "the word before `@` must be whitespace or the start of the message: {rule}"
        );
        // Choosing a row inserts the path and closes the list; it does not send.
        assert!(
            APP_JS.contains("function takeFile(") && APP_JS.contains("closeFilePicker();"),
            "taking a row leaves `@path ` in the message and closes the list"
        );
    }

    /// Purpose: Pins that the context share moves with the last request and is measured
    /// against a budget, so it cannot freeze on the one estimate `model.selected` carried.
    #[test]
    fn the_context_share_follows_the_last_request() {
        let cost = APP_JS
            .split("function recordCost(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("recordCost is the one place a cost event is folded in");
        assert!(
            cost.contains("u.ctx = data.tokens_in"),
            "the numerator is the prompt the provider itself counted, and every call reports \
             it: {cost}"
        );

        let selected = APP_JS
            .split("\"model.selected\": {")
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .expect("model.selected is handled once");
        assert!(
            !selected.contains("context_tokens"),
            "`context_tokens` is a ledger estimate taken when the model was chosen — once a \
             session — so a share built from it never moves: {selected}"
        );

        assert!(
            APP_JS.contains("sendRequest(\"context.explain\""),
            "the denominator is the budget the kernel compacts against, and `context.explain` \
             is where the page reads it"
        );
        assert!(
            APP_JS.contains("budget_tokens"),
            "the denominator is `ContextExplain.budget_tokens`, not the model window: a window \
             is what the model can hold, never what compaction measures"
        );

        let usage = APP_JS
            .split("function renderUsage(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("renderUsage draws the row");
        assert!(
            usage.contains("u.budget > 0") && usage.contains("Math.min(100,"),
            "a share needs a budget to divide by, and must never read past full: {usage}"
        );
        assert!(
            usage.contains("fmt(u.ctx)"),
            "with no budget the row says tokens rather than a made-up percentage: {usage}"
        );
    }

    /// Purpose: Start a workspace web server for the login-cookie and origin tests.
    ///
    /// Serves: `login_cookie_alone_opens_every_web_route` and `loopback_without_password_uses_origin_not_token`.
    /// Design: `docs/design/surfaces.md` §4.
    /// Up: the two tests below call it to bind an ephemeral port.
    /// Down: `serve_web_with_transport` on a background thread.
    /// Verify: `cargo test -p loong-web --lib`.
    fn start_web_for_auth(
        auth: Option<(&str, &str)>,
        transport: WebTransport,
    ) -> std::net::SocketAddr {
        let (listener, addr) = bind("127.0.0.1", 0).unwrap();
        let home = std::env::temp_dir();
        let auth = auth.map(|(u, p)| (u.to_string(), p.to_string()));
        std::thread::spawn(move || {
            serve_web_with_transport(
                listener,
                "ignored-token".to_string(),
                home,
                Arc::new(|_: &std::path::Path, session: Option<&str>| {
                    Ok(crate::Started {
                        session: Arc::new(Mutex::new(Echo(vec![]))) as Arc<Mutex<dyn Session>>,
                        session_id: session.unwrap_or("s").to_string(),
                        channel: None,
                        steer: None,
                    })
                }),
                Arc::new(NoModelSetup),
                Arc::new(|_: u32| {}),
                auth,
                transport,
            )
        });
        addr
    }

    /// Purpose: Send one raw HTTP request to a test server and return the whole response.
    /// Contract: `login_cookie_alone_opens_every_web_route` calls it for plain HTTP checks.
    fn raw_request(addr: std::net::SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stream, &mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Purpose: A logged-in browser needs only its `loong_auth` cookie, never a `#token=` URL
    /// fragment: every workspace data route and `/ws` accept the cookie alone.
    /// Contract: `docs/design/surfaces.md` §4 — cookie auth replaces URL tokens.
    #[test]
    fn login_cookie_alone_opens_every_web_route() {
        use tungstenite::client::IntoClientRequest;

        let addr = start_web_for_auth(Some(("alice", "secret")), WebTransport::Sse);
        let cookie = format!(
            "loong_auth={}",
            session_cookie_value("alice", now_unix() + 3600, "secret")
        );

        // Without a cookie every web route still bounces to the login page.
        for path in ["/web-transport", "/api/browse", "/api/files", "/ws"] {
            let head = raw_request(
                addr,
                &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
            );
            assert!(
                head.starts_with("HTTP/1.1 303"),
                "no cookie on {path} must redirect, got: {head}"
            );
        }

        // With the login cookie and no token in the URL, the routes answer (no 401 / 303 gate).
        for path in [
            "/web-transport",
            "/api/browse",
            "/api/files?seat=0&q=",
            "/events?id=t1",
        ] {
            let head = raw_request(
                addr,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
                ),
            );
            assert!(
                !head.starts_with("HTTP/1.1 401") && !head.starts_with("HTTP/1.1 303"),
                "cookie alone must pass the auth gate on {path}: {head}"
            );
            if !path.starts_with("/api/files") {
                assert!(
                    head.starts_with("HTTP/1.1 200 OK"),
                    "cookie alone must open {path}: {head}"
                );
            }
            if path.starts_with("/events") {
                assert!(
                    head.to_ascii_lowercase().contains("x-accel-buffering: no"),
                    "SSE must tell nginx not to buffer replies: {head}"
                );
            }
        }

        // WebSocket upgrade with the cookie and no `?token=` succeeds.
        let mut ws_request = format!("ws://{addr}/ws").into_client_request().unwrap();
        ws_request
            .headers_mut()
            .insert("cookie", cookie.parse().unwrap());
        tungstenite::connect(ws_request).expect("cookie alone opens the WebSocket");
    }

    /// Purpose: On loopback without credentials there is no `#token=` requirement either, but a
    /// cross-site page must not be able to drive the socket or the local routes (CSWSH / CSRF).
    /// Contract: `docs/design/surfaces.md` §4 — loopback origin gate.
    #[test]
    fn loopback_without_password_uses_origin_not_token() {
        use tungstenite::client::IntoClientRequest;

        let addr = start_web_for_auth(None, WebTransport::Websocket);
        let host = format!("Host: {addr}");

        // Direct open of http://127.0.0.1:port/ with no fragment.
        let ws = format!("ws://{addr}/ws").into_client_request().unwrap();
        tungstenite::connect(ws).expect("plain loopback /ws without token works");

        // Same-origin browser headers pass.
        for origin in [
            format!("Origin: http://127.0.0.1:{}", addr.port()),
            format!("Sec-Fetch-Site: same-origin"),
        ] {
            let resp = raw_request(
                addr,
                &format!(
                    "GET /api/browse HTTP/1.1\r\n{host}\r\n{origin}\r\nConnection: close\r\n\r\n"
                ),
            );
            assert!(
                resp.starts_with("HTTP/1.1 200 OK"),
                "same origin passes: {resp}"
            );
        }

        // Cross-site browser headers are refused.
        for extra in [
            "Origin: https://evil.example\r\n".to_string(),
            "Origin: null\r\n".to_string(),
            "Sec-Fetch-Site: cross-site\r\n".to_string(),
        ] {
            let resp = raw_request(
                addr,
                &format!("GET /api/browse HTTP/1.1\r\n{host}\r\n{extra}Connection: close\r\n\r\n"),
            );
            assert!(
                resp.starts_with("HTTP/1.1 403"),
                "cross-site must be 403, got: {resp}"
            );

            let mut ws_req = format!("ws://{addr}/ws").into_client_request().unwrap();
            if extra.starts_with("Origin") {
                ws_req.headers_mut().insert(
                    "origin",
                    extra.trim_start_matches("Origin: ").trim().parse().unwrap(),
                );
            } else {
                ws_req
                    .headers_mut()
                    .insert("sec-fetch-site", "cross-site".parse().unwrap());
            }
            assert!(
                tungstenite::connect(ws_req).is_err(),
                "cross-site WebSocket must be refused ({extra})"
            );
        }
    }

    /// Purpose: The page never demands a `#token=` in the address bar: with no fragment it
    /// connects with no token, and only `loongagent reverse`'s chat tab passes a present one.
    /// Contract: `docs/design/surfaces.md` §4.
    #[test]
    fn page_never_demands_a_url_token() {
        assert!(
            !APP_JS.contains("网址里没有 token"),
            "app.js must not refuse to connect when the URL has no token"
        );
        assert!(
            !APP_JS.contains("state.token"),
            "app.js must not store a token from the URL fragment"
        );
        assert!(
            APP_JS.contains("const urlToken = (location.hash.match(")
                && APP_JS.contains("urlToken ? `${sep}token="),
            "a token query is attached only when the URL fragment already supplies one"
        );
        assert!(
            APP_JS.contains("location.host}/ws${tokenQuery"),
            "the chat WebSocket URL carries no token when `urlToken` is empty"
        );
    }

    /// Purpose: On a live listener, GET `/api/session` returns the logged-in username and
    /// POST `/logout` clears the cookie and redirects to `/login`.
    #[test]
    fn live_session_and_logout_routes() {
        let addr = start_web_for_auth(Some(("alice", "secret")), WebTransport::Sse);
        let cookie = format!(
            "loong_auth={}",
            session_cookie_value("alice", now_unix() + 3600, "secret")
        );

        let session_resp = raw_request(
            addr,
            &format!(
                "GET /api/session HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(
            session_resp.starts_with("HTTP/1.1 200 OK"),
            "{session_resp}"
        );
        assert!(
            session_resp.contains("\"user\":\"alice\""),
            "{session_resp}"
        );

        // Anonymous loopback server answers user:null.
        let anon_addr = start_web_for_auth(None, WebTransport::Sse);
        let anon_resp = raw_request(
            anon_addr,
            "GET /api/session HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(anon_resp.starts_with("HTTP/1.1 200 OK"), "{anon_resp}");
        assert!(anon_resp.contains("\"user\":null"), "{anon_resp}");

        // Logout without a cookie still works (idempotent sign-out), clears cookie, 303 -> /login.
        let out = raw_request(
            addr,
            "POST /logout HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert!(out.starts_with("HTTP/1.1 303"), "{out}");
        assert!(out.contains("Location: /login"), "{out}");
        assert!(out.contains("Max-Age=0"), "{out}");

        // Cross-site logout is refused (CSRF).
        let csrf = raw_request(
            addr,
            "POST /logout HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert!(csrf.starts_with("HTTP/1.1 403"), "{csrf}");
    }

    /// Purpose: A browser-like keep-alive `POST /rpc` (no half-close) gets a prompt `200 OK`.
    /// Design: `docs/design/surfaces.md` §4.
    #[test]
    fn sse_rpc_post_over_keep_alive_returns_without_waiting_for_eof() {
        let addr = start_web_for_auth(None, WebTransport::Sse);
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"session.tree","params":{}}"#;
        // Note: NO `Connection: close`, and we do NOT shutdown(SHUT_WR) — exactly what fetch() does.
        let req = format!(
            "POST /rpc?id=keepalive-test HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_millis(800)))
            .unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut buf = [0u8; 2048];
        let n = stream.read(&mut buf).unwrap_or(0);
        let resp = String::from_utf8_lossy(&buf[..n]);
        assert!(
            resp.starts_with("HTTP/1.1 200 OK"),
            "keep-alive POST /rpc must answer 200 promptly, got: {resp:?}"
        );
    }
}

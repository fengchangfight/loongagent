//! Purpose: The browser surface: the same JSON-RPC lines over a WebSocket, guarded by login or origin.
//!
//! # Contract
//! - **Serves:** `loongagent web`, the page a browser drives — locally (loopback origin check)
//!   or, with `--web-user` and `--web-password`, on a public host behind a `/login` cookie
//!   (`loong_auth`). No URL fragment token (surfaces.md §4).
//! - **Design:** `docs/design/surfaces.md` §4; `docs/superpowers/plans/2026-12-23-web-cloud-host.md`.
//! - **Upstream:** `main.rs`'s `web` arm parses the flags and calls `web`.
//! - **Downstream:** `ChildTransport` for the server child, `loong_web::{bind, serve_web_with_session_ttl}` and `Profile::explain_all`.
//! - **Verify:** `cargo test -p loongagent --test web_surface` · `./scripts/check.sh`

use super::*;

use crate::tui::ChildTransport;

/// Purpose: The bridge state: one server child plus the working directory the browser cannot know.
/// Serves: `web` and the `loong_web::Session` impl it installs.
/// Design: `docs/design/surfaces.md` §4.
/// Up: `web` constructs it and hands it to `loong_web::serve`.
/// Down: `ChildTransport` for the exchange and the `cwd` it fills into `session.attach`.
/// Verify: `cargo test -p loongagent --test web_surface`.
/// The browser surface: the same JSON-RPC lines, carried over a WebSocket.
struct WebSession {
    transport: ChildTransport,
    cwd: String,
}

impl loong_web::Session for WebSession {
    /// Purpose: Name the child process, so the page's Stop can end a turn without the lock.
    /// Serves: `loong_web::Session::pid` for `/api/interrupt` (web-surface.md §4).
    /// Design: `docs/design/web-surface.md` §4.
    /// Up: `loong_web::app`, which reads it once when the child is created.
    /// Down: `ChildTransport::pid`.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn pid(&self) -> Option<u32> {
        Some(self.transport.pid())
    }

    /// Purpose: Carry one browser line to the child, fill the attach cwd, and forward every line until this request's response.
    /// Serves: the `loong_web::Session` contract; `web` installs the impl.
    /// Design: `docs/design/surfaces.md` §4 and §7.
    /// Up: `loong_web::serve`, through the `Session` trait object.
    /// Down: `ChildTransport::{send, recv_line}` and the `sink` callback.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn exchange(
        &mut self,
        line: &str,
        sink: &mut dyn FnMut(String) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut request: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("not JSON-RPC: {e}"))?;
        // The browser cannot know the server's working directory, so the surface
        // fills it in. Everything else is passed through untouched.
        if request.get("method").and_then(|m| m.as_str())
            == Some(loong_schema::generated::method::SESSION_ATTACH)
        {
            if let Some(params) = request.get_mut("params") {
                let empty = params
                    .get("cwd")
                    .and_then(|c| c.as_str())
                    .map(|c| c.is_empty())
                    .unwrap_or(true);
                if empty {
                    params["cwd"] = serde_json::json!(self.cwd);
                }
            }
        }
        let id = request.get("id").cloned();
        self.transport.send(&request.to_string())?;

        loop {
            let Some(line) = self.transport.recv_line()? else {
                return Err("the server closed the connection".to_string());
            };
            if line.trim().is_empty() {
                continue;
            }
            let parsed: serde_json::Value =
                serde_json::from_str(&line).unwrap_or(serde_json::Value::Null);
            let is_response = parsed.get("id").is_some() && parsed.get("method").is_none();
            let mine = id.is_some() && parsed.get("id") == id.as_ref();
            // Straight through: a delta written by the model reaches the browser now,
            // not when the turn ends.
            sink(line)?;
            if is_response && mine {
                return Ok(());
            }
        }
    }
}

/// Purpose: Resolve settings, bind a port and serve the workspace surface until the process ends.
/// Serves: `loongagent web`.
/// Design: `docs/design/web-surface.md` §§1–3; `docs/design/surfaces.md` §4.
/// Up: `main.rs`'s `web` arm; no other caller.
/// Down: `Args::settings_with_pack`, `ChildTransport::spawn` (per workspace), `loong_web::{bind, serve_web_with_session_ttl}`.
/// The URL is printed, not opened: on a cloud host there is no local browser to raise
/// (web-cloud-host.md D1).
/// Verify: `cargo test -p loongagent --test web_surface`.
pub(crate) fn web(args: Args) -> Result<(), String> {
    let home = std::fs::canonicalize(&args.cwd).unwrap_or_else(|_| args.cwd.clone());
    let (listener, addr) = loong_web::bind(&args.bind, args.port)?;
    let session_hours = args.web_session_hours.unwrap_or(24);
    // The optional login-page gate for a public listener (surfaces.md §4). A
    // username without a password is refused, like `loongagent kb`; the password may
    // come from `LOONG_WEB_PASSWORD` so it stays out of `ps`.
    let auth = match &args.web_user {
        Some(user) => {
            let password = args
                .web_password
                .clone()
                .or_else(|| std::env::var("LOONG_WEB_PASSWORD").ok())
                .filter(|p| !p.is_empty())
                .ok_or("a web username needs a password: --web-password or LOONG_WEB_PASSWORD")?;
            Some((user.clone(), password))
        }
        None => {
            if args.web_password.is_some() {
                return Err("--web-password needs --web-user".to_string());
            }
            None
        }
    };

    // Echo the home workspace's resolved settings, as the single-workspace surface did.
    let local = args.is_local()?;
    // Read before the factory below takes `args`: whether this run owns `local.toml`.
    let writes_order = local && args.profile.is_none();
    let (settings, pack) = args.settings_with_pack()?;
    if let Some(state) = &pack {
        eprintln!(
            "[control] {} {} — profile: {}",
            state.provenance.issuer,
            state.provenance.version,
            state.summary()
        );
    }
    for row in settings.explain_all() {
        eprintln!(
            "[config] {:<28} {:<9} {}",
            row.key,
            row.value.render(),
            row.source
        );
    }

    // D2: the transport the browser speaks. WebSocket is the default; SSE clears the
    // proxies and middleboxes a WebSocket upgrade can trip on (web-cloud-host.md D2).
    let web_transport = match args.web_transport.as_str() {
        "websocket" | "ws" => loong_web::WebTransport::Websocket,
        "sse" | "eventsource" => loong_web::WebTransport::Sse,
        other => {
            return Err(format!(
                "--web-transport must be websocket or sse, got {other}"
            ))
        }
    };

    // One server child per (workspace, session), started when a tab first needs it:
    // the factory clones the flags into a fresh Args with the workspace's cwd and the
    // session the caller named (or a freshly minted one), so two sessions in one
    // directory run as two children that never see each other's kernel
    // (web-surface.md §3).
    let start_session =
        move |dir: &std::path::Path, session: Option<&str>| -> Result<loong_web::Started, String> {
            let mut workspace_args = args.clone();
            workspace_args.cwd = dir.to_path_buf();
            // Resolve the session to its log path here, on the cli side, so the web crate
            // never learns the id → file rule. `Some(id)` binds the child to an existing
            // session; `None` mints a fresh id (web-surface.md §2). The id is returned so
            // the surface can attach the tab to the child's real session without having
            // to ask the child (web-surface.md §3).
            let (path, id) = match session {
                Some(id) => (crate::session::resolve_session(id, dir)?, id.to_string()),
                None => {
                    let id = crate::session::new_session_id(dir);
                    let path =
                        crate::session::session_file_in(&loong_config::loongagent_home(), dir, &id);
                    (path, id)
                }
            };
            workspace_args.session = Some(path);
            // The path above is already resolved, so the spec/new flags must not make the
            // child re-derive it.
            workspace_args.session_spec = None;
            workspace_args.new_session = false;
            workspace_args.session_source = SessionSource::Named;
            let portal = make_session(&workspace_args)?;
            Ok(loong_web::Started {
                session: portal.session,
                session_id: id,
                channel: portal.channel,
                steer: portal.steer,
            })
        };

    let url = format!("http://{addr}/");
    println!("loongagent web — open this URL:");
    println!();
    println!("  {url}");
    println!();
    if auth.is_some() {
        println!("Sign-in is on: open the address and enter the username and password on");
        println!(
            "the login page (login valid {session_hours} h, auto-renewed while active; `登出` in the top bar)."
        );
        println!("Bound to {addr}.");
    } else {
        println!("No password is set: loopback serves this machine directly, and cross-site");
        println!("browser requests are refused by their Origin. Bound to {addr}.");
    }
    println!("Workspace: {}", home.display());
    // The URL is printed, not opened: on a cloud host there is no local browser to
    // raise, and the operator copies the address into their own (web-cloud-host.md D1).
    // D2: the transport the browser speaks. WebSocket is the default; SSE clears the
    // proxies and middleboxes a WebSocket upgrade can trip on (web-cloud-host.md D2).
    loong_web::serve_web_with_session_ttl(
        listener,
        String::new(),
        home.clone(),
        std::sync::Arc::new(start_session),
        std::sync::Arc::new(LocalModelSetup::new(
            // Local mode's models are `local.toml`'s `[[models]]`, so an arranged order can
            // go back to the source: the next session reads the new order, and the first
            // block becomes its default. A managed run, or a profile named with `--profile`,
            // is not this run's file to rewrite, so the order stays on the bar — the TUI
            // draws exactly the same line (web-surface.md §4).
            writes_order,
            // What the profile declares now, for the page's empty-state warning and for the
            // panel's list of models it can turn off: a new browser has no tab and no child
            // to ask, and both have to be right before the first session exists
            // (web-surface.md §6).
            crate::local::surface_configured(&settings.models),
        )),
        // The browser's Stop is the terminal's esc: the same signal to the same child, so
        // the turn ends in the kernel's own interrupt path rather than in a second
        // implementation of "cancel" (web-surface.md §4).
        std::sync::Arc::new(loong_tui::interrupt),
        auth,
        web_transport,
        session_hours * 3600,
    );
    Ok(())
}

/// Purpose: The "add a model" panel's setup, wired to the same files and probes `local add` uses.
/// Serves: `loong_web::ModelSetup`, which the surface hands to `model.configured`, `model.providers`,
/// `model.probe` and `model.add` (web-surface.md §6).
/// Design: `docs/design/web-surface.md` §6 and `docs/design/config-routing.md` §6.
/// Up: `web` constructs it and passes it to `loong_web::serve_web_with_models`.
/// Down: `crate::local::{add_model_from_surface, surface_probe_models, surface_providers}` and the
/// profile it froze at startup.
/// Verify: `cargo test -p loongagent --test web_surface`.
pub(crate) struct LocalModelSetup {
    /// Purpose: Whether an arranged model order belongs in `local.toml` — true for a local run
    /// with no `--profile`, the same condition the TUI's order writer uses.
    writes_order: bool,
    /// Purpose: The models the profile declared at startup, plus whatever this surface has
    /// adopted since — behind a lock because `configured` is asked on every socket thread and
    /// an add happens on one of them.
    models: std::sync::Mutex<Vec<Value>>,
}

impl LocalModelSetup {
    /// Purpose: Build the panel for one run from the profile rows it starts with.
    ///
    /// Two surfaces build it: `loongagent web` (order writable for a local run) and
    /// `loongagent kb` (KB has no draggable bar, so no order to write). Both read the same
    /// `[[models]]` and both edit them through the same four functions (spec §10).
    ///
    /// # Contract
    /// - **Serves:** `crate::web::run`, `crate::kb::run`.
    /// - **Design:** `docs/design/web-surface.md` §6;
    ///   `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
    /// - **Up:** `run` in both subcommands.
    /// - **Down:** `crate::local::surface_configured`.
    /// - **Verify:** `cargo test -p loongagent --test web_surface`.
    pub(crate) fn new(writes_order: bool, models: Vec<Value>) -> Self {
        Self {
            writes_order,
            models: std::sync::Mutex::new(models),
        }
    }
}

impl loong_web::ModelSetup for LocalModelSetup {
    /// Purpose: Report the models configured now: the profile's, plus any this panel adopted.
    /// Serves: `model.configured`; the page asks it at boot and again after an add, and the
    /// empty-state banner must go away when the add works.
    /// Design: `docs/design/web-surface.md` §6.
    /// Up: `loong_web::dispatch_surface`.
    /// Down: `LocalModelSetup::models`.
    /// Verify: `cargo test -p loongagent --test web_surface` (`the_model_panel_`).
    fn configured(&self) -> Value {
        let models = self.models.lock().map(|m| m.clone()).unwrap_or_default();
        json!({"models": models})
    }

    /// Purpose: Report the provider catalogue, which the panel draws as a list.
    /// Serves: `model.providers`.
    /// Design: `docs/design/web-surface.md` §6.
    /// Up: `loong_web::dispatch_surface`.
    /// Down: `local::surface_providers`.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    fn providers(&self) -> Value {
        crate::local::surface_providers()
    }

    /// Purpose: Write the arranged order back to `local.toml`, when this run owns that file.
    /// Serves: `model.reorder` — ctrl+left / ctrl+right, and the default model of every later
    /// session, because the first `[[models]]` block is what a new turn starts with.
    /// Design: `docs/design/web-surface.md` §4 and `docs/design/config-routing.md` §3.
    /// Up: `loong_web::dispatch_surface`.
    /// Down: `local::reorder_local_models`, which keeps the blocks' own text and refuses a file
    /// that disagrees with the list rather than guessing.
    /// Verify: `cargo test -p loongagent --test web_surface` (`reorder_`).
    fn save_order(&self, names: &[String]) -> Result<bool, String> {
        if !self.writes_order {
            // A managed run, or a profile named with `--profile`: the arrangement is this
            // session's, and saying otherwise would be a promise this surface cannot keep.
            return Ok(false);
        }
        crate::local::reorder_local_models(&loong_config::local_profile_path(), names)?;
        Ok(true)
    }

    /// Purpose: Prove a key and list what that provider offers, writing nothing.
    /// Serves: `model.probe`, the panel's tick-box list.
    /// Design: `docs/design/web-surface.md` §6 and `docs/design/config-routing.md` §8.
    /// Up: `loong_web::dispatch_surface`.
    /// Down: `local::surface_probe_models`.
    /// Verify: `cargo test -p loongagent --test web_surface` (`the_panel_`).
    fn probe(&self, provider: &str, key: &str) -> Result<Value, String> {
        crate::local::surface_probe_models(provider, key)
    }

    /// Purpose: Write a provider's selection, exactly as `loongagent local add` does without a
    /// terminal: prove the key when one was typed, keep it, and write the ticked models.
    /// Serves: `model.add`.
    /// Design: `docs/design/web-surface.md` §6 and `docs/design/config-routing.md` §8.
    /// Up: `loong_web::dispatch_surface`.
    /// Down: `local::add_model_from_surface`.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    /// A write that succeeded also replaces this provider's rows in the list `configured`
    /// answers from: the page re-asks it to redraw the panel and to hide the empty-state
    /// warning, and a list that outlived its own write would be the worst kind of stale — a
    /// model the person just turned off would still look on.
    fn adopt(
        &self,
        provider: &str,
        key: &str,
        models: &[(String, Option<u64>)],
    ) -> Result<Value, String> {
        // The key file lives in the config home the wizard writes to — not the workspace,
        // which is where this surface serves from (`local add` writes here too).
        let written = crate::local::add_model_from_surface(
            &loong_config::loongagent_home(),
            provider,
            key,
            models,
        )?;
        if let Ok(mut list) = self.models.lock() {
            let id = written.get("provider").and_then(Value::as_str);
            // The whole selection replaces this provider's rows, because that is what the
            // file now says: a model that was unticked is not configured any more.
            list.retain(|row| row.get("provider").and_then(Value::as_str) != id);
            if let Some(rows) = written.get("models").and_then(Value::as_array) {
                for row in rows {
                    list.push(json!({
                        "name": row.get("name").cloned().unwrap_or(Value::Null),
                        "provider": id,
                        "context_window": row.get("context_window").cloned().unwrap_or(Value::Null),
                    }));
                }
            }
        }
        Ok(written)
    }
}

/// Purpose: What `make_session` hands back: the socket's view of the session, the settings to
/// echo, and the server child's pid — the id a stop needs, because interrupting a turn is a
/// signal to the child (`surfaces.md` §7), not a request the busy child could read.
/// Serves: `web` and the reverse session's portal.
/// Design: `docs/design/surfaces.md` §4 and §7.
/// Up: `web`, `crate::reverse::run_portal`.
/// Down: nothing; the fields are read by those two callers.
/// Verify: `cargo test -p loongagent` (the `web_surface.rs` integration tests).
pub(crate) struct Portal {
    /// Purpose: The session every browser socket shares, behind the one lock `exchange` takes.
    pub(crate) session: std::sync::Arc<std::sync::Mutex<dyn loong_web::Session>>,
    /// Purpose: The resolved settings, for the caller to print.
    #[allow(dead_code)]
    pub(crate) settings: loong_config::Profile,
    /// Purpose: The server child's process id, for `loong_tui::interrupt`.
    pub(crate) server_pid: u32,
    /// Purpose: The private way into that child while a turn holds its bridge, or `None` where
    /// the platform has no control channel (`loong_web::PermissionChannel`).
    pub(crate) channel: Option<loong_web::PermissionChannel>,
    /// Steering closure on the control channel, for steering a running turn.
    pub(crate) steer: Option<loong_web::SteerChannel>,
}

/// Purpose: Build the kernel-backed `Session` shared by every socket, with the
/// resolved settings for the caller to echo and the child's pid for a stop.
/// Serves: `web` and the reverse session's portal (`crates/cli/src/reverse.rs`).
/// Design: `docs/design/surfaces.md` §4.
/// Up: `web`, `crate::reverse::run_portal`.
/// Down: `ChildTransport::spawn`, `WebSession`.
/// Verify: `cargo test -p loongagent` (the `web_surface.rs` integration tests).
pub(crate) fn make_session(args: &Args) -> Result<Portal, String> {
    args.ensure_parent()?;
    let (settings, pack) = args.settings_with_pack()?;
    if let Some(state) = &pack {
        eprintln!(
            "[control] {} {} — profile: {}",
            state.provenance.issuer,
            state.provenance.version,
            state.summary()
        );
    }
    let (transport, notes, _control, _steer) = ChildTransport::spawn(args, true)?;
    let server_pid = transport.pid();
    if let Some(notes) = notes {
        // The server's own diagnostics go to this terminal, where the operator is.
        std::thread::spawn(move || {
            while let Ok(line) = notes.recv() {
                eprintln!("[server] {line}");
            }
        });
    }
    // Taken before the transport goes into the session: this is the one handle that does not
    // wait for a running turn, and the reason the page's YOLO switch works mid-turn.
    let channel = transport.permission_channel();
    let steer = transport.steer_channel();
    let session: std::sync::Arc<std::sync::Mutex<dyn loong_web::Session>> =
        std::sync::Arc::new(std::sync::Mutex::new(WebSession {
            transport,
            cwd: args.cwd.display().to_string(),
        }));
    Ok(Portal {
        session,
        settings,
        server_pid,
        channel,
        steer,
    })
}

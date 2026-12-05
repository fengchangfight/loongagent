//! Purpose: The lightweight local markdown knowledge base: index, retrieval, cited chat.
//!
//! # Contract
//! - **Serves:** `loongagent kb` — a standalone web surface over a directory of markdown notes.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md`.
//! - **Upstream:** `loong_cli::kb` (the `kb` subcommand); nothing else imports this crate.
//! - **Downstream:** `crate::index`, `crate::models`, `loong-providers`, rusqlite; axum for the web surface; `loong-config` for the model panel's contract.
//! - **Verify:** `cargo test -p loong-kb` plus `cargo test -p loongagent --test kb_cmd`.
//!
//! The markdown files are the only source of truth; everything under
//! `<root>/.loongagent-kb/` is derived state and can be rebuilt. The index never
//! writes user markdown; `crate::notes` writes it only when the page asks
//! (`docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md`).

use std::path::{Path, PathBuf};

pub mod auth;
pub mod chat;
pub mod chunk;
pub mod index;
pub mod models;
pub mod notes;
pub mod retrieve;
pub mod session;
pub mod watch;
pub mod web;

/// Purpose: The settings one `kb` server run was started with.
///
/// # Contract
/// - **Serves:** `serve`; the CLI builds one from its flags and the profile.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 and §10.
/// - **Up:** `crates/cli/src/kb.rs`.
/// - **Down:** `serve`.
/// - **Verify:** `cargo test -p loongagent --test kb_cmd`.
pub struct ServeOptions {
    /// Address to bind; default `127.0.0.1` (nginx is expected on the same host).
    pub host: String,
    /// Port to bind; default 3310, distinct from `loongagent web`'s 3000.
    pub port: u16,
    /// Drop and rebuild the index before serving (`--reindex`).
    pub reindex: bool,
    /// The profile's `[[models]]`, built by the CLI; empty = search-only mode (spec §10).
    pub models: Vec<models::ModelSlot>,
    /// Which model starts selected (`--model`, else the profile's `[router] default`).
    pub selected: Option<String>,
    /// Query-expansion model override (`--expand-model`); parsed but not wired yet (spec §10).
    pub expand_model: Option<String>,
    /// The login account; `None` = open, loopback-only local use (spec §8.1).
    pub auth: Option<auth::Credentials>,
    /// The model panel's backend; empty = the page draws no "add model" button (spec §10).
    pub surface: Surface,
}

/// Purpose: The model panel's backend for one KB run: the same contract and the same
/// implementation `loongagent web` uses, so both pages edit models one way.
///
/// # Contract
/// - **Serves:** `web::spawn_guarded_with` — the four `/api/model/*` endpoints.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10;
///   the semantics of the four answers belong to `docs/design/web-surface.md` §6.
/// - **Up:** `crates/cli/src/kb.rs::run` builds one from the CLI's `LocalModelSetup`.
/// - **Down:** `loong_config::setup::ModelSetup`; `reload` rebuilds `ModelSet` after a write.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Clone)]
pub struct Surface {
    /// What the panel asks: configured models, providers, a probe, an adopt.
    pub setup: Option<std::sync::Arc<dyn loong_config::setup::ModelSetup>>,
    /// Rebuild the server's model set after a write, so the bar and the next turn
    /// read the file that was just changed. A failure is logged and the old set stays.
    pub reload: Option<Reload>,
}

/// Purpose: The callback `Surface` needs to re-read the profile after the panel wrote it.
///
/// # Contract
/// - **Serves:** `Surface::reload`, called by `web::model_add`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `crates/cli/src/kb.rs` closes over its own `load_models`.
/// - **Down:** `crate::models::ModelSlot`.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
pub type Reload = std::sync::Arc<dyn Fn() -> Result<Vec<models::ModelSlot>, String> + Send + Sync>;

impl Default for Surface {
    /// Purpose: No panel: a surface with nothing wired answers "no models" and adds nothing.
    /// Contract: `crates/cli/src/kb.rs` replaces it; tests use it as is.
    fn default() -> Self {
        Self {
            setup: None,
            reload: None,
        }
    }
}

impl Default for ServeOptions {
    /// Purpose: The defaults the spec fixes: loopback, port 3310, no rebuild, no models, no lock.
    /// Contract: `crates/cli/src/kb.rs` fills unset flags from here.
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3310,
            reindex: false,
            models: Vec::new(),
            selected: None,
            expand_model: None,
            auth: None,
            surface: Surface::default(),
        }
    }
}

/// Purpose: Serve the knowledge base rooted at `root` until interrupted.
///
/// # Contract
/// - **Serves:** the whole `loongagent kb` feature.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §3.
/// - **Up:** `crates/cli/src/kb.rs::run`.
/// - **Down:** `index::Index`, `watch::spawn`, `web::spawn_on`.
/// - **Verify:** `cargo test -p loong-kb`.
pub fn serve(root: &Path, opts: ServeOptions) -> Result<(), String> {
    let root: PathBuf = root.to_path_buf();
    // Index first: `--reindex` clears, then a scan brings it current.
    let mut index = index::Index::open(&root).map_err(|e| e.to_string())?;
    // A rebuild empties the tables and the scan re-indexes everything; name that
    // scan `reindex` on the board so the user can tell it from a routine startup.
    let trigger = if opts.reindex { "reindex" } else { "startup" };
    if opts.reindex {
        index.rebuild().map_err(|e| e.to_string())?;
    }
    index.sync_scan(&root, trigger).map_err(|e| e.to_string())?;
    let index = std::sync::Arc::new(std::sync::Mutex::new(index));

    // The watcher keeps the index in step while the server runs. If the OS
    // refuses the watches, keep serving: the scan above is already correct and
    // spec §5 says the warning is enough (edits apply on restart).
    let _watcher = match watch::spawn(root.clone(), index.clone()) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("loongagent kb: file watching unavailable ({e}); edits apply on restart");
            None
        }
    };

    // The periodic backstop: a wedged or event-dropping watcher is silent, so
    // every 30 minutes a full sync_scan reconciles the index with the disk
    // regardless. It shares the index mutex with the watcher and the web
    // handlers, so it never interleaves with a blocking turn. A failure is
    // logged and the next tick still runs.
    {
        let index = index.clone();
        let root = root.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(30 * 60));
            let mut index = index.lock().expect("index mutex");
            match index.sync_scan(&root, "periodic") {
                Ok(report) => {
                    if report != index::ScanReport::default() {
                        eprintln!("loongagent kb: periodic scan applied {report:?}");
                    }
                }
                Err(e) => eprintln!("loongagent kb: periodic scan failed ({e}); will retry"),
            }
        });
    }

    // No model configured is fine: the KB still serves search without synthesis.
    let model_set = models::ModelSet::new(opts.models, opts.selected.as_deref());
    if model_set.is_empty() {
        eprintln!("loongagent kb: no provider model configured; serving search only");
    } else {
        eprintln!(
            "loongagent kb: models {} (selected {})",
            model_set.names().join(", "),
            model_set.selected_name().unwrap_or("-")
        );
    }
    if opts.expand_model.is_some() {
        // Honest about a flag that is parsed but has no effect yet (spec §10).
        eprintln!("loongagent kb: note: --expand-model is not wired yet; it has no effect");
    }

    let port = web::spawn_guarded_with(
        &root,
        &opts.host,
        opts.port,
        model_set,
        opts.auth.clone(),
        opts.surface,
    )
    .map_err(|e| e.to_string())?;
    // Say which door is open: a guarded KB that printed a bare URL would leave
    // the operator guessing whether the password took effect. `0.0.0.0` is not
    // something a browser can open, so the printed link stays usable.
    let lock = if opts.auth.is_some() {
        " (login required)"
    } else {
        ""
    };
    let shown = if opts.host == "0.0.0.0" || opts.host == "::" {
        "127.0.0.1".to_string()
    } else {
        opts.host.clone()
    };
    eprintln!(
        "loongagent kb: serving {} at http://{shown}:{port}{lock}",
        root.display()
    );
    if opts.host != "127.0.0.1" && opts.host != "::1" && opts.host != "localhost" {
        eprintln!(
            "loongagent kb: bound to {}; the login guard is on, but TLS is not — put nginx in front (spec §8.1)",
            opts.host
        );
    } else if opts.auth.is_some() {
        eprintln!(
            "loongagent kb: bound to loopback; put nginx in front to reach it from elsewhere (spec §8.1)"
        );
    }

    // Block until Ctrl-C: the web server runs on its own runtime threads. A
    // signal-handler-free wait is fine for a local dev server — Ctrl-C's default
    // action ends the process, and the derived state is rebuildable.
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

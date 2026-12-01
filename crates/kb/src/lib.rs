//! Purpose: The lightweight local markdown knowledge base: index, retrieval, cited chat.
//!
//! # Contract
//! - **Serves:** `loongagent kb` — a standalone web surface over a directory of markdown notes.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md`.
//! - **Upstream:** `loong_cli::kb` (the `kb` subcommand); nothing else imports this crate.
//! - **Downstream:** `loong-config`, `loong-providers`, rusqlite; later tasks add the index, watcher, retriever, sessions, chat and web modules.
//! - **Verify:** `cargo test -p loong-kb` plus `cargo test -p loongagent --test kb_cmd`.
//!
//! The markdown files are the only source of truth; everything under
//! `<root>/.loongagent-kb/` is derived state and can be rebuilt. The crate never
//! writes to user markdown.

use std::path::{Path, PathBuf};

pub mod chat;
pub mod chunk;
pub mod index;
pub mod retrieve;
pub mod session;
pub mod watch;
pub mod web;

/// Purpose: The settings one `kb` server run was started with.
///
/// # Contract
/// - **Serves:** `serve`; the CLI builds one from its flags.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 and §10.
/// - **Up:** `crates/cli/src/kb.rs`.
/// - **Down:** `serve`.
/// - **Verify:** `cargo test -p loongagent --test kb_cmd`.
pub struct ServeOptions {
    /// Port to bind on 127.0.0.1; default 3310, distinct from `loongagent web`'s 3000.
    pub port: u16,
    /// Drop and rebuild the index before serving (`--reindex`).
    pub reindex: bool,
    /// Answering model override (`--model`); `None` uses the configured provider model.
    pub model: Option<String>,
    /// Query-expansion model override (`--expand-model`); `None` follows `model`.
    pub expand_model: Option<String>,
}

impl Default for ServeOptions {
    /// Purpose: The defaults the spec fixes: port 3310, no rebuild, no overrides.
    /// Contract: `crates/cli/src/kb.rs` fills unset flags from here.
    fn default() -> Self {
        Self {
            port: 3310,
            reindex: false,
            model: None,
            expand_model: None,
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
    if opts.reindex {
        index.rebuild().map_err(|e| e.to_string())?;
    }
    index.sync_scan(&root).map_err(|e| e.to_string())?;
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

    // No model configured is fine: the KB still serves search without synthesis.
    let model = build_model(opts.model.as_deref());
    if model.is_none() {
        eprintln!("loongagent kb: no provider model configured; serving search only");
    }

    let port = web::spawn_on(&root, opts.port, model).map_err(|e| e.to_string())?;
    eprintln!(
        "loongagent kb: serving {} at http://127.0.0.1:{port}",
        root.display()
    );

    // Block until Ctrl-C: the web server runs on its own runtime threads. A
    // signal-handler-free wait is fine for a local dev server — Ctrl-C's default
    // action ends the process, and the derived state is rebuildable.
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Purpose: Build the answering model from config and the `--model` override.
///
/// # Contract
/// - **Serves:** `serve`. `None` means search-only mode (spec §10).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `serve`.
/// - **Down:** `loong_config`, `loong_providers::OpenAiCompat`.
/// - **Verify:** `cargo test -p loong-kb`.
fn build_model(model: Option<&str>) -> Option<Box<dyn loong_providers::Model>> {
    let base = std::env::var("LOONGAGENT_BASE_URL").ok()?;
    let name = model
        .map(|s| s.to_string())
        .or_else(|| std::env::var("LOONGAGENT_MODEL").ok())
        .unwrap_or_else(|| "local".to_string());
    let key = std::env::var("LOONGAGENT_API_KEY").ok();
    Some(Box::new(loong_providers::OpenAiCompat::new(
        base, name, key,
    )))
}

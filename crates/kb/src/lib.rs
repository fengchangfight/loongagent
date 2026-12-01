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
/// - **Down:** this task's placeholder binds the port and waits; Task 8 wires the web surface.
/// - **Verify:** `cargo test -p loong-kb`.
pub fn serve(root: &Path, opts: ServeOptions) -> Result<(), String> {
    let root: PathBuf = root.to_path_buf();
    let listener = std::net::TcpListener::bind(("127.0.0.1", opts.port))
        .map_err(|e| format!("cannot bind 127.0.0.1:{}: {e}", opts.port))?;
    eprintln!(
        "loongagent kb: serving {} at http://127.0.0.1:{} (placeholder — web surface lands in a later task)",
        root.display(),
        opts.port
    );
    drop(listener);
    Ok(())
}

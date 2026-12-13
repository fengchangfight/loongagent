//! Purpose: The debate-driven design-document enhancement service: `loongagent challenge`.
//!
//! # Contract
//! - **Serves:** `loongagent challenge` — the dedicated local web service that
//!   sharpens one markdown design document by pitting a read-only challenger
//!   against a writing designer, round by round, gated by the human.
//! - **Design:** `docs/design/challenge.md`.
//! - **Upstream:** `crates/cli/src/challenge.rs` calls `run`.
//! - **Downstream:** the submodules `store`, `roster`, `driver`, `web`.
//! - **Verify:** `cargo test -p loong-challenge`
//!
//! One command, one port, one page, its own data directory beside the
//! workspace. The original document is never modified: agents work on a copy
//! inside `.loongagent-challenge/<id>/`, and the enhanced document leaves as a
//! download. The rounds are driven by this program over one parent kernel
//! session, never by either model.

/// Purpose: The options a `challenge` run is configured with.
/// Serves: `crates/cli/src/challenge.rs`, which fills it; `run`, which consumes it.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `crates/cli/src/challenge.rs`.
/// Down: `run`.
/// Verify: `cargo test -p loong-challenge`.
pub struct SessionOptions {
    /// `--host ADDR`; default 127.0.0.1.
    pub host: String,
    /// `--port N`; default 3311 (kb uses 3310).
    pub port: u16,
    /// `--max-rounds N`; default 20.
    pub max_rounds: u32,
    /// `--level weak|medium|strong`; default medium.
    pub level: crate::roster::Level,
    /// `--model NAME`: which `[[models]]` entry both agents use; `None` = profile default.
    pub model: Option<String>,
    /// Optional document to open immediately (from `loongagent challenge <doc.md>`).
    pub document: Option<std::path::PathBuf>,
    /// `--user`/`--password` credentials; `None` on 127.0.0.1.
    pub auth: Option<(String, String)>,
}

/// Purpose: Defaults matching the design's entry-point section.
impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3311,
            max_rounds: 20,
            level: crate::roster::Level::Medium,
            model: None,
            document: None,
            auth: None,
        }
    }
}

/// Purpose: Run the challenge service: open the store, build the factory, serve.
/// Serves: `crates/cli/src/challenge.rs::run`.
/// Design: `docs/design/challenge.md`.
/// Up: `crates/cli/src/challenge.rs`.
/// Down: `web::serve` (wired in Task 5).
/// Verify: `cargo test -p loong-challenge`.
pub fn run(_opts: SessionOptions) -> Result<(), String> {
    // Real serving is wired in Task 5/6; this stub proves the CLI path builds.
    eprintln!("challenge: service not yet wired (Task 5)");
    Ok(())
}

pub mod driver;
pub mod roster;
pub mod store;
pub mod web;

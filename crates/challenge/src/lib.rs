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
    /// Builds the model each spawned agent uses, by name; the CLI supplies the
    /// profile's factory so the child uses exactly the endpoint the profile names.
    pub model_factory: Option<loong_kernel::turn::ModelFactory>,
}

/// Purpose: Defaults matching the design's entry-point section.
/// Serves: `crates/cli/src/challenge.rs`, which starts from these.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `crates/cli/src/challenge.rs`.
/// Down: nothing.
/// Verify: `cargo test -p loong-challenge`.
impl Default for SessionOptions {
    /// Purpose: The defaults matching the design's entry-point section.
    /// Contract: port 3311, host 127.0.0.1, 20 rounds, medium level.
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 3311,
            max_rounds: 20,
            level: crate::roster::Level::Medium,
            model: None,
            document: None,
            auth: None,
            model_factory: None,
        }
    }
}

/// Purpose: Run the challenge service: open the store, build the factory, serve.
/// Serves: `crates/cli/src/challenge.rs::run`.
/// Design: `docs/design/challenge.md`.
/// Up: `crates/cli/src/challenge.rs`.
/// Down: `store::Store::open`, `web::serve`.
/// Verify: `cargo test -p loong-challenge`.
pub fn run(opts: SessionOptions) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read the cwd: {e}"))?;
    let store = std::sync::Arc::new(store::Store::open(cwd.join(".loongagent-challenge"))?);

    // A document argument creates (and starts) a session up front, so the page
    // opens on round one already running.
    if let Some(document) = opts.document.as_ref() {
        let session = store.create(store::Source::File(document.clone()))?;
        eprintln!(
            "challenge: opened {} as session {}",
            document.display(),
            session.meta.id
        );
    }

    let factory = opts
        .model_factory
        .ok_or_else(|| "challenge: no model factory was supplied".to_string())?;
    let driver: web::DriverFactory = std::sync::Arc::new(move |session, level| {
        driver::Driver::new(session.clone(), level, Some(factory.clone()))
    });

    let state = web::AppState {
        store,
        driver,
        level: opts.level,
        max_rounds: opts.max_rounds,
        auth: opts.auth.map(std::sync::Arc::new),
        channels: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
    };
    web::serve(state, &opts.host, opts.port)
}

pub mod driver;
pub mod roster;
pub mod store;
pub mod web;

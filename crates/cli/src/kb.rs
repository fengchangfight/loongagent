//! Purpose: The `kb` subcommand: serve the current directory as a knowledge base.
//!
//! # Contract
//! - **Serves:** `loongagent kb` — the lightweight markdown KB chat surface.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md`.
//! - **Upstream:** `run` in `main.rs` (the `"kb"` arm).
//! - **Downstream:** `loong_kb::serve`.
//! - **Verify:** `cargo test -p loongagent --test kb_cmd`.

const KB_USAGE: &str = "\
  loongagent kb  [--port N] [--reindex] [--model NAME] [--expand-model NAME]

  Serve the current directory as a markdown knowledge base: index it, then
  open a minimal chat surface on its own port where answers cite the notes.
  The index lives in .loongagent-kb/; the markdown is never modified.

  --port N            port to bind on 127.0.0.1 (default 3310; web uses 3000)
  --reindex           drop and rebuild the index before serving
  --model NAME        which configured model starts selected; any model can be
                      switched in the page and the choice applies to the whole
                      server. Models come from the profile's [[models]] list —
                      the same list `loongagent web` shows.
  --expand-model NAME parsed but not wired yet: it has no effect
";

/// Purpose: The parsed `kb` command line.
/// Serves: `kb_parse`, which builds one; `run`, which consumes one.
/// Design: `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §3.
/// Up: `kb_parse`.
/// Down: `run`.
/// Verify: `cargo test -p loongagent --test kb_cmd`.
pub(crate) struct KbArgs {
    /// `--port N`; default comes from `loong_kb::ServeOptions` (3310).
    pub(crate) port: Option<u16>,
    /// `--reindex`: drop and rebuild the index before serving.
    pub(crate) reindex: bool,
    /// `--model NAME`: which `[[models]]` entry starts selected (spec §10).
    pub(crate) model: Option<String>,
    /// `--expand-model NAME`: parsed but not wired yet (spec §10 says so plainly).
    pub(crate) expand_model: Option<String>,
}

/// Purpose: Parse the `kb` flags; `--help` prints and exits 0.
/// Serves: `main`'s `"kb"` arm.
/// Design: `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §3.
/// Up: `main`'s dispatch.
/// Down: `run`.
/// Verify: `cargo test -p loongagent --test kb_cmd`.
pub(crate) fn kb_parse(rest: &[String]) -> Result<Option<KbArgs>, String> {
    let mut args = KbArgs {
        port: None,
        reindex: false,
        model: None,
        expand_model: None,
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                println!("{KB_USAGE}");
                return Ok(None);
            }
            "--port" => {
                i += 1;
                args.port = Some(
                    rest.get(i)
                        .ok_or("--port needs a number")?
                        .parse()
                        .map_err(|_| "--port needs a number")?,
                );
            }
            "--reindex" => args.reindex = true,
            "--model" => {
                i += 1;
                args.model = Some(rest.get(i).ok_or("--model needs a name")?.clone());
            }
            "--expand-model" => {
                i += 1;
                args.expand_model = Some(rest.get(i).ok_or("--expand-model needs a name")?.clone());
            }
            other => return Err(format!("kb: unknown flag {other:?}\n{KB_USAGE}")),
        }
        i += 1;
    }
    Ok(Some(args))
}

/// Purpose: Run `loongagent kb`: serve the current directory's markdown over its own port.
/// Serves: `main`'s `"kb"` arm via `kb_parse`.
/// Design: `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §3.
/// Up: `kb_parse`.
/// Down: `loong_kb::serve`.
/// Verify: `cargo test -p loongagent --test kb_cmd`.
pub(crate) fn run(rest: &[String]) -> Result<(), String> {
    let Some(args) = kb_parse(rest)? else {
        return Ok(());
    };
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut opts = loong_kb::ServeOptions::default();
    if let Some(port) = args.port {
        opts.port = port;
    }
    opts.reindex = args.reindex;
    opts.expand_model = args.expand_model;
    // The model list is the profile's `[[models]]` — the same source
    // `loongagent web` draws from (spec §10), so a model configured once shows
    // up in both surfaces. `--model` only chooses which one starts selected.
    let (models, selected) = load_models(&root, args.model)?;
    opts.models = models;
    opts.selected = selected;
    loong_kb::serve(&root, opts)
}

/// Purpose: Build the KB's model set from the profile, honouring `--model`.
///
/// # Contract
/// - **Serves:** `run`; an empty `Vec` means search-only mode (spec §10).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `run`.
/// - **Down:** `loong_config` (layers + profile), `crate::server::build_model_from_spec`.
/// - **Verify:** `cargo test -p loongagent --test kb_cmd`.
fn load_models(
    root: &std::path::Path,
    flag: Option<String>,
) -> Result<(Vec<loong_kb::models::ModelSlot>, Option<String>), String> {
    let layers = loong_config::local_layer_paths(root, None);
    let settings = loong_config::resolve(&layers, root).map_err(|e| e.to_string())?;
    let base = crate::config_dir();
    let mut slots = Vec::new();
    for spec in &settings.models {
        let model = crate::server::build_model_from_spec(spec, &base)?;
        slots.push(loong_kb::models::ModelSlot {
            name: spec.name.clone(),
            model: std::sync::Arc::new(std::sync::Mutex::new(model)),
        });
    }
    if slots.is_empty() {
        // Spec §10: the environment pair is a fallback for a machine with no
        // profile at all, so a script that never wrote one still answers.
        if let Ok(base_url) = std::env::var("LOONGAGENT_BASE_URL") {
            let name = std::env::var("LOONGAGENT_MODEL").unwrap_or_else(|_| "local".to_string());
            let key = std::env::var("LOONGAGENT_API_KEY").ok();
            let adapter = loong_providers::OpenAiCompat::new(base_url, name.clone(), key);
            slots.push(loong_kb::models::ModelSlot {
                name: name.clone(),
                model: std::sync::Arc::new(std::sync::Mutex::new(
                    Box::new(adapter) as Box<dyn loong_providers::Model>
                )),
            });
        }
    }
    // `--model` wins; otherwise the profile's `[router] default`, then the first.
    let selected = flag.or_else(|| settings.router.default.clone());
    if let Some(name) = &selected {
        if !slots.iter().any(|s| &s.name == name) && !slots.is_empty() {
            eprintln!("loongagent kb: no model named {name:?} in the profile; using the first");
        }
    }
    Ok((slots, selected))
}

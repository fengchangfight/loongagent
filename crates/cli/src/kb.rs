//! Purpose: The `kb` subcommand: serve the current directory as a knowledge base.
//!
//! # Contract
//! - **Serves:** `loongagent kb` — the lightweight markdown KB chat surface.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md`.
//! - **Upstream:** `run` in `main.rs` (the `"kb"` arm).
//! - **Downstream:** `loong_kb::serve`.
//! - **Verify:** `cargo test -p loongagent --test kb_cmd`.

const KB_USAGE: &str = "\
  loongagent kb  [--port N] [--host ADDR] [--user NAME --password PASS]
                 [--reindex] [--model NAME] [--expand-model NAME]

  Serve the current directory as a markdown knowledge base: index it, then
  open a minimal chat surface on its own port where answers cite the notes.
  The index lives in .loongagent-kb/; the markdown is never modified.

  --port N            port to bind (default 3310; web uses 3000)
  --host ADDR         address to bind (default 127.0.0.1). Keep the default and
                      put nginx in front to reach it from another machine: nginx
                      terminates TLS and proxies to this port. 0.0.0.0 is for a
                      containerised proxy, and requires a password.
  --user NAME         login name; requires --password
  --password PASS     login password; alternatively set LOONG_KB_PASSWORD, which
                      keeps it out of `ps`. Without both, the KB is open — fine
                      on 127.0.0.1, refused on a reachable address.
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
    /// `--host ADDR`; default comes from `loong_kb::ServeOptions` (127.0.0.1).
    pub(crate) host: Option<String>,
    /// `--port N`; default comes from `loong_kb::ServeOptions` (3310).
    pub(crate) port: Option<u16>,
    /// `--user NAME`; only meaningful with a password (spec §8.1).
    pub(crate) user: Option<String>,
    /// `--password PASS`; `LOONG_KB_PASSWORD` may stand in for it.
    pub(crate) password: Option<String>,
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
        host: None,
        port: None,
        user: None,
        password: None,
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
            "--host" => {
                i += 1;
                args.host = Some(rest.get(i).ok_or("--host needs an address")?.clone());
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
            "--user" => {
                i += 1;
                args.user = Some(rest.get(i).ok_or("--user needs a name")?.clone());
            }
            "--password" => {
                i += 1;
                args.password = Some(rest.get(i).ok_or("--password needs a value")?.clone());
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
    if let Some(host) = args.host {
        opts.host = host;
    }
    if let Some(port) = args.port {
        opts.port = port;
    }
    // `LOONG_KB_PASSWORD` may stand in for `--password`: an argument is readable
    // by every user on the machine through `ps`, the environment is not
    // (spec §8.1). The flag wins when both are given, so an explicit run is not
    // silently overridden by a stale shell variable.
    let password = args
        .password
        .or_else(|| std::env::var("LOONG_KB_PASSWORD").ok());
    opts.auth = match (args.user.as_deref(), password.as_deref()) {
        (None, None) => None,
        (user, password) => Some(
            loong_kb::auth::Credentials::try_new(user.unwrap_or_default(), password)
                .map_err(|e| format!("kb: {e}"))?,
        ),
    };
    opts.reindex = args.reindex;
    opts.expand_model = args.expand_model;
    // Before anything resolves a reference: the profile's `provider = "deepseek/…"`
    // expands to `env:LOONG_DEEPSEEK_KEY`, and that value lives in the env file.
    // Every command that parses an `Args` gets this for free; `kb` parses its own
    // flags, so it must do the same step itself or it builds keyless adapters
    // (measured: 401 from api.deepseek.com).
    prepare_environment(&crate::config_dir(), &root);
    // The model list is the profile's `[[models]]` — the same source
    // `loongagent web` draws from (spec §10), so a model configured once shows
    // up in both surfaces. `--model` only chooses which one starts selected.
    let loaded = load_models(&root, args.model)?;
    opts.models = loaded.slots;
    opts.selected = loaded.selected;
    // The panel is web's, not a second one: the same `LocalModelSetup` the web
    // surface is handed, so "add a model" writes the same file through the same
    // functions and appears in both surfaces (spec §10).
    let setup = std::sync::Arc::new(crate::web::LocalModelSetup::new(false, loaded.configured));
    let reload_root = root.clone();
    opts.surface = loong_kb::Surface {
        setup: Some(setup),
        // After a write the whole server must read the new file: the bar and the
        // next turn both come from this set.
        reload: Some(std::sync::Arc::new(move || {
            load_models(&reload_root, None).map(|loaded| loaded.slots)
        })),
    };
    loong_kb::serve(&root, opts)
}

/// Purpose: Put the env files' variables into this process before any key reference resolves.
///
/// # Contract
/// - **Serves:** `run` — `loongagent kb` builds its own flags instead of going
///   through `Args::parse`, so it must repeat the pre-resolution step itself.
/// - **Design:** `docs/design/config-routing.md` §5;
///   `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `run`.
/// - **Down:** `crate::config_cmd::load_env_files`.
/// - **Verify:** `cargo test -p loongagent env_file_is_loaded_before_references_resolve`.
fn prepare_environment(home: &std::path::Path, workspace: &std::path::Path) {
    crate::config_cmd::load_env_files(home, workspace);
}

/// Purpose: Build the KB's model set from the profile, honouring `--model`.
///
/// # Contract
/// - **Serves:** `run`; an empty `Vec` means search-only mode (spec §10).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `run`, and the panel's reload callback.
/// - **Down:** `loong_config` (layers + profile), `crate::server::build_model_from_spec`,
///   `crate::local::surface_configured`.
/// - **Verify:** `cargo test -p loongagent --test kb_cmd`.
fn load_models(root: &std::path::Path, flag: Option<String>) -> Result<LoadedModels, String> {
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
    Ok(LoadedModels {
        slots,
        selected,
        configured: crate::local::surface_configured(&settings.models),
    })
}

/// Purpose: One profile read: the adapters to serve, which one is selected, and the
/// rows the model panel lists as configured.
///
/// The three travel together because they all come from the same resolved profile;
/// after a panel write the reload callback re-reads it and gets all three again.
///
/// # Contract
/// - **Serves:** `run`, and the `Surface::reload` closure it builds.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `load_models`.
/// - **Down:** `loong_kb::models::ModelSlot`, `serde_json::Value`.
/// - **Verify:** `cargo test -p loongagent --test kb_cmd`.
struct LoadedModels {
    /// The adapters, in profile order.
    slots: Vec<loong_kb::models::ModelSlot>,
    /// The `--model` flag, else the profile's `[router] default`.
    selected: Option<String>,
    /// `model.configured` rows: name, provider id and context window (web-surface.md §6).
    configured: Vec<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: The `env:` references in a profile resolve, because kb reads the env
    /// files every other command reads.
    ///
    /// This is the wiring behind the 401: `provider = "deepseek/…"` expands to the
    /// *reference* `env:LOONG_DEEPSEEK_KEY`, whose value lives in `~/.loongagent/env`.
    /// `Args::parse` loads that file; `loongagent kb` never parsed an `Args`, so it
    /// resolved nothing and built adapters with no key. Measured: 401 from
    /// api.deepseek.com before, a cited answer after.
    #[test]
    fn env_file_is_loaded_before_references_resolve() {
        let home = std::env::temp_dir().join(format!("kb-env-home-{}", std::process::id()));
        let workspace = std::env::temp_dir().join(format!("kb-env-ws-{}", std::process::id()));
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&workspace).expect("workspace");
        // A name no other process or test uses, so this cannot race.
        let probe = "LOONG_KB_ENV_PROBE";
        std::env::remove_var(probe);
        std::fs::write(home.join("env"), format!("{probe}=from-the-env-file\n")).expect("env file");

        prepare_environment(&home, &workspace);

        assert_eq!(
            std::env::var(probe).ok().as_deref(),
            Some("from-the-env-file"),
            "the env file's variable must be in this process before a key reference is resolved"
        );
        std::env::remove_var(probe);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&workspace);
    }
}

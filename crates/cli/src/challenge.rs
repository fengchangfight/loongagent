//! Purpose: The `challenge` subcommand: debate a design document into shape.
//!
//! # Contract
//! - **Serves:** `loongagent challenge` — the dedicated web service that sharpens
//!   one markdown design document with two rostered agents.
//! - **Design:** `docs/design/challenge.md`.
//! - **Upstream:** `run` in `main.rs` (the `"challenge"` arm).
//! - **Downstream:** `loong_challenge::run`.
//! - **Verify:** `cargo test -p loongagent --test challenge_cmd`.

const CHALLENGE_USAGE: &str = "\
  loongagent challenge [<doc.md>]  [--port N] [--host ADDR]
                       [--max-rounds N] [--level weak|medium|strong]
                       [--model NAME] [--user NAME --password PASS]

  Start a dedicated local web service whose single job is to sharpen one
  markdown design document. A read-only challenger attacks the document's
  logical completeness; a designer rewrites it in response. You review after
  every half-round and decide whether to continue, add a follow-up, or accept
  the challenger when it proposes to stop. The original document is never
  modified; the enhanced version is downloaded from the page.

  <doc.md>            open this markdown document immediately; without it the
                      page offers a file picker or a paste box.
  --port N            port to bind (default 3311; kb uses 3310)
  --host ADDR         address to bind (default 127.0.0.1). A reachable address
                      requires --user + --password.
  --max-rounds N      cap on challenge rounds (default 20)
  --level LEVEL       challenger tone: weak, medium (default) or strong
  --model NAME        which configured model both agents use; default is the
                      profile's default model
  --user NAME         login name; requires --password
  --password PASS     login password; alternatively set LOONG_CHALLENGE_PASSWORD
";

/// Purpose: The parsed `challenge` command line.
/// Serves: `challenge_parse`, which builds one; `run`, which consumes one.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `challenge_parse`.
/// Down: `run`.
/// Verify: `cargo test -p loongagent --test challenge_cmd`.
pub(crate) struct ChallengeArgs {
    /// Optional document path from `loongagent challenge <doc.md>`.
    pub(crate) document: Option<std::path::PathBuf>,
    /// `--host ADDR`; default comes from `loong_challenge::SessionOptions`.
    pub(crate) host: Option<String>,
    /// `--port N`; default comes from `loong_challenge::SessionOptions` (3311).
    pub(crate) port: Option<u16>,
    /// `--max-rounds N`; default 20.
    pub(crate) max_rounds: Option<u32>,
    /// `--level weak|medium|strong`; default medium.
    pub(crate) level: Option<loong_challenge::roster::Level>,
    /// `--model NAME`: which `[[models]]` entry both agents use.
    pub(crate) model: Option<String>,
    /// `--user NAME`; only meaningful with a password.
    pub(crate) user: Option<String>,
    /// `--password PASS`; `LOONG_CHALLENGE_PASSWORD` may stand in for it.
    pub(crate) password: Option<String>,
}

/// Purpose: Parse the `challenge` flags and optional document; `--help` prints and exits 0.
/// Serves: `main`'s `"challenge"` arm.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `main`'s dispatch.
/// Down: `run`.
/// Verify: `cargo test -p loongagent --test challenge_cmd`.
pub(crate) fn challenge_parse(rest: &[String]) -> Result<Option<ChallengeArgs>, String> {
    let mut args = ChallengeArgs {
        document: None,
        host: None,
        port: None,
        max_rounds: None,
        level: None,
        model: None,
        user: None,
        password: None,
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-h" | "--help" => {
                println!("{CHALLENGE_USAGE}");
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
            "--max-rounds" => {
                i += 1;
                args.max_rounds = Some(
                    rest.get(i)
                        .ok_or("--max-rounds needs a number")?
                        .parse()
                        .map_err(|_| "--max-rounds needs a number")?,
                );
            }
            "--level" => {
                i += 1;
                let value = rest.get(i).ok_or("--level needs weak|medium|strong")?;
                args.level = Some(loong_challenge::roster::Level::parse(value)?);
            }
            "--model" => {
                i += 1;
                args.model = Some(rest.get(i).ok_or("--model needs a name")?.clone());
            }
            "--user" => {
                i += 1;
                args.user = Some(rest.get(i).ok_or("--user needs a name")?.clone());
            }
            "--password" => {
                i += 1;
                args.password = Some(rest.get(i).ok_or("--password needs a value")?.clone());
            }
            flag if flag.starts_with('-') => {
                return Err(format!(
                    "challenge: unknown flag {flag:?}\n{CHALLENGE_USAGE}"
                ));
            }
            path => {
                if args.document.is_some() {
                    return Err(format!(
                        "challenge: only one document may be given\n{CHALLENGE_USAGE}"
                    ));
                }
                args.document = Some(std::path::PathBuf::from(path));
            }
        }
        i += 1;
    }
    Ok(Some(args))
}

/// Purpose: Validate the document argument and build the session options.
/// Serves: `run`.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `run`.
/// Down: the filesystem (existence + extension check).
/// Verify: `cargo test -p loongagent --test challenge_cmd`.
fn resolve_document(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    if !path.exists() {
        return Err(format!("challenge: no such document: {}", path.display()));
    }
    let is_markdown = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
        .unwrap_or(false);
    if !is_markdown {
        return Err(format!(
            "challenge: the document must be markdown (.md/.markdown): {}",
            path.display()
        ));
    }
    path.canonicalize()
        .map_err(|e| format!("challenge: cannot resolve {}: {e}", path.display()))
}

/// Purpose: Build the model factory both agents use, from the profile.
/// Serves: `run`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `run`.
/// Down: `loong_config::resolve`, `crate::server::build_model_from_spec`.
/// Verify: `cargo test -p loongagent --test challenge_cmd`.
fn build_factory(model: Option<String>) -> Result<loong_kernel::turn::ModelFactory, String> {
    let root = std::env::current_dir().map_err(|e| format!("cannot read the cwd: {e}"))?;
    let layers = loong_config::local_layer_paths(&root, None);
    let settings = loong_config::resolve(&layers, &root).map_err(|e| e.to_string())?;
    let base = crate::config_dir();
    let specs = settings.models.clone();
    let default = settings.router.default.clone();
    let selected = model.or(default);
    Ok(std::sync::Arc::new(move |name: &str| {
        // Both agents are declared `model: <their own name>` so the factory can tell
        // them apart; whichever agent asks, it gets the one model the session runs on:
        // the `--model`/`[router].default` selection, else the profile's first entry.
        let _agent = name;
        let lookup = selected
            .clone()
            .or_else(|| specs.first().map(|s| s.name.clone()));
        let spec = lookup.and_then(|n| specs.iter().find(|s| s.name == n));
        match spec {
            Some(spec) => crate::server::build_model_from_spec(spec, &base),
            None => Err(format!(
                "no model configured for challenge; run `loongagent setup` or pass --model"
            )),
        }
    }))
}

/// Purpose: Run `loongagent challenge`: serve the debate surface on its own port.
/// Serves: `main`'s `"challenge"` arm via `challenge_parse`.
/// Design: `docs/design/challenge.md`.
/// Up: `challenge_parse`.
/// Down: `loong_challenge::run`, `build_factory`.
/// Verify: `cargo test -p loongagent --test challenge_cmd`.
pub(crate) fn run(rest: &[String]) -> Result<(), String> {
    let Some(args) = challenge_parse(rest)? else {
        return Ok(());
    };
    let mut opts = loong_challenge::SessionOptions::default();
    if let Some(host) = args.host {
        opts.host = host;
    }
    if let Some(port) = args.port {
        opts.port = port;
    }
    if let Some(max_rounds) = args.max_rounds {
        opts.max_rounds = max_rounds;
    }
    if let Some(level) = args.level {
        opts.level = level;
    }
    opts.model = args.model;
    if let Some(document) = args.document {
        opts.document = Some(resolve_document(&document)?);
    }
    let password = args
        .password
        .or_else(|| std::env::var("LOONG_CHALLENGE_PASSWORD").ok());
    opts.auth = match (args.user.as_deref(), password.as_deref()) {
        (None, None) => None,
        (user, password) => Some((
            user.unwrap_or_default().to_string(),
            password.unwrap_or_default().to_string(),
        )),
    };
    opts.model_factory = Some(build_factory(opts.model.clone())?);
    loong_challenge::run(opts)
}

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
    /// `--model NAME`: answering model override.
    pub(crate) model: Option<String>,
    /// `--expand-model NAME`: query-expansion model override.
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
                args.expand_model =
                    Some(rest.get(i).ok_or("--expand-model needs a name")?.clone());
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
    opts.model = args.model;
    opts.expand_model = args.expand_model;
    loong_kb::serve(&root, opts)
}

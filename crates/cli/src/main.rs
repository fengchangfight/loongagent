//! Purpose: The `loongagent` binary: parse the command line, resolve the one session and the one configuration, and dispatch.
//!
//! # Contract
//! - **Serves:** every command the binary offers; this file is the composition root that turns flags into one configured server (ADR-0009 §2).
//! - **Design:** `docs/design/surfaces.md` §2; `docs/design/sessions-lineage.md` §5; `docs/design/control-plane.md` §1; `docs/design/instructions.md` §1.
//! - **Upstream:** `std::env::args`; the command modules are its callees and its submodules.
//! - **Downstream:** every command module (`local`, `tui`, `server`, `session`, `control`, `config_cmd`, `context`, `plugin`, `hooks`, `instructions`, `mcp`, `sandbox`, `repl`, `web`, `headless`) and `loong_config` for the layer choice.
//! - **Verify:** `cargo test -p loongagent` · `./scripts/check.sh`
//!
//! loongagent — one binary, many faces (ADR-0009).
//!
//! ```text
//! loongagent                [--session PATH] [--cwd DIR] [--model NAME]
//! loongagent tui            the same screen, named explicitly
//! loongagent server --stdio [--session PATH] [--cwd DIR] [--model NAME]
//! loongagent run "PROMPT"   [--session PATH] [--cwd DIR] [--model NAME]
//! ```
//!
//! `server` owns the session; the full-screen surface (no subcommand, or `tui`) and
//! `run` are thin clients that speak JSON-RPC to it (the TUI spawns its own server
//! child). The `demo-*` models are deterministic provider doubles so the whole slice
//! can be exercised without a network or an API key; they disappear when a real
//! adapter lands.

use loong_kernel::{steps_or_unlimited, Kernel, KernelConfig};
use loong_providers::{
    ChatMessage, CompletionRequest, CompletionResponse, Model, ModelError, OpenAiCompat,
    ScriptedModel, ToolCallRequest, Usage,
};
use loong_schema::generated as gen;
use loong_schema::generated::ApprovalScope;
use loong_server::Server;
use loong_tui::{Client, Transport};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{SystemTime, UNIX_EPOCH};

mod browser;
mod challenge;
mod config_cmd;
mod context;
mod control;
mod headless;
mod hooks;
mod instructions;
mod kb;
mod local;
mod mcp;
mod plugin;
mod repl;
mod reverse;
mod sandbox;
mod server;
mod session;
mod tui;
mod web;

use crate::config_cmd::{config_explain, config_show, load_env_files};
use crate::context::{context_rebuild, context_status, context_verify};
use crate::control::{control, first_line, profiles, setup, sync_pack, use_profile};
use crate::headless::headless;
use crate::hooks::{hooks_list, hooks_trust};
use crate::local::local;
use crate::mcp::{mcp_list, mcp_trust};
use crate::plugin::{plugin_add, plugin_list, plugin_remove, plugin_update, skills_list};
use crate::repl::repl;
use crate::sandbox::sandbox_self_test;
use crate::server::serve;
use crate::session::{
    choose_session, default_session_path, delete, fork, list_sessions, repair, resume,
    session_id_of, SessionSource,
};
use crate::tui::full_screen;
use crate::web::web;

const USAGE: &str = "\
loongagent — a firm-internal coding agent

USAGE:
  loongagent server --stdio [--session PATH] [--cwd DIR] [--model NAME]
  loongagent local          [--cwd DIR]                                    what this install runs
  loongagent local add      [PROVIDER]                                     add models (a wizard)
  loongagent local delete   <slot|model|provider>                          remove them
  loongagent local edit                                                    open the file
  loongagent local memory                                                  the layered memory and its water level
  loongagent setup          [--profile PATH]                                write a profile
  loongagent                [--session ID|PATH] [--cwd DIR] [--new] [--local|--centered]  full-screen (default)
  loongagent tui            the same screen, named explicitly
      with no --session it starts a new session; --session latest or `loongagent resume` continues
      --new says that explicitly and is otherwise unnecessary
      local is the default: no control plane, no pack, no sync, no setup form
      --centered reads the managed profile/control plane instead
      in a session:  alt+1..9 choose a model (or /1../9); alt+r asks the last
                     prompt again of the model chosen now (or /r)
  loongagent resume [ID]    [--cwd DIR]                                    reopen one (default: latest)
  loongagent sessions       [--all] [--limit N] [--cwd DIR]                list them
  loongagent fork [ID]      [--at SEQ] [--cwd DIR]                         a child session
  loongagent delete ID      [--force] [--cwd DIR]                          its whole branch
  loongagent repair [ID|PATH ...] [--all] [--check] [--cwd DIR]   renumber a log two writers broke
  loongagent repl           [--session PATH] [--cwd DIR] [--model NAME]   line mode (any pipe)
  loongagent web            [--session PATH] [--cwd DIR] [--model NAME] [--port N] [--bind IP]
                            [--web-user NAME --web-password PASS] [--web-session-hours N]
                            [--web-transport websocket|sse]
  loongagent kb             [--host ADDR] [--port N] [--user NAME --password PASS]
                            [--reindex] [--model NAME] [--expand-model NAME]
                            serve this directory's markdown as a knowledge base: index it,
                            chat with it on its own port (default 3310), answers cite the notes
  loongagent challenge [<doc.md>] [--host ADDR] [--port N] [--max-rounds N]
                            [--level weak|medium|strong] [--model NAME]
                            [--user NAME --password PASS]
                            debate one markdown design document into shape on its own
                            port (default 3311): a challenger attacks its completeness,
                            a designer rewrites it, you confirm every round
  loongagent reverse        [--cwd DIR] [--port N] [--bind IP]         a reverse-engineering study session:
                            serves the study tab (/reverse) beside the chat tab on one portal;
                            pick the target (a file or folder) at the top of that tab, and the
                            notes land in .reverse/study/<run>/. The conversation it opens is the
                            one in .reverse/projects/<project>/session, and the page replays it,
                            so the history is there tomorrow; the project's other conversations
                            are in the page's picker, and --session/--new names a different one.
                            One launch is one run (run-001, run-002, …). A target argument only
                            prefills it.
  loongagent run \"PROMPT\"   [--session PATH] [--cwd DIR] [--model NAME] [--budget N] [--keep-newest N]
                            [--max-steps N]   a step is one model call; 0 means no limit
                            [--auto]          auto-approve tool calls (yolo), for cron/CI; the
                                              irreversible class still refuses
  --debug-model             append every raw model exchange to <session>.models.jsonl:
                            request, finish_reason, content, tool_calls (why a call did
                            not run is then a grep, not a guess)
  loongagent --version

MODELS (provider doubles, for a first run without keys):
  echo         answers \"echo: <your prompt>\"
  demo-write   calls write_file inside the workspace, then finishes
  demo-escape  tries to write outside the workspace — the PDP will ask
  openai-compat  a real endpoint: set LOONGAGENT_BASE_URL (http://…), and
                 LOONGAGENT_MODEL / LOONGAGENT_API_KEY as needed

  loongagent sandbox self-test [--cwd DIR]   prove the OS boundary actually denies
  loongagent config show       [--cwd DIR] [--profile FILE]   every setting, and which layer set it
  loongagent config explain KEY [--cwd DIR] [--profile FILE]   why that value won
  loongagent skills list       [--cwd DIR]   show the skills and commands available here
  loongagent plugin add <spec> [--name N] [--ref BRANCH] [--project|--user] [--skills DIR]
                               [--bootstrap SKILL] [--force]
                               install a plugin's skills: a known name (`superpowers`),
                               `owner/repo`, a git URL, or a directory holding skills
  loongagent plugin list       [--cwd DIR]   what is installed, and what it adds to context
  loongagent plugin update     <name> [--project|--user]
                                              fetch the plugin's latest commit
  loongagent plugin remove     <name> [--project|--user]
                                              uninstall it (deletes the checkout)
                                              the flag names the copy when the same plugin
                                              is installed both for you and for this project
  loongagent hooks list        [--cwd DIR]   show the effective hook set and its trust
  loongagent hooks trust       [--cwd DIR]   trust the current hook bytes (per repository)
  loongagent mcp list          [--cwd DIR]   show the configured MCP servers and their trust
  loongagent mcp trust         [--cwd DIR]   trust the current mcp.toml (per repository)
";

/// Purpose: Run the command and turn one error into an exit code and one stderr line.
/// Contract: `main.rs` entry point; nothing calls it.
fn main() {
    if let Err(err) = run() {
        eprintln!("loongagent: {err}");
        std::process::exit(1);
    }
}

/// Purpose: Everything the command line said, before any command resolves it.
/// Serves: every command module, which receives one.
/// Design: `docs/design/surfaces.md` §2.
/// Up: `Args::parse` builds it; `run` hands it to the command modules.
/// Down: no further call; it is data.
/// Verify: `cargo test -p loongagent`.
#[derive(Debug, Clone)]
struct Args {
    /// Where the session lives, once it has been worked out. `None` means "the newest
    /// one in this project", so nobody has to pass `--session` to start working.
    session: Option<PathBuf>,
    /// What `--session` was given: a path, an id, or `latest`. Resolved once the whole
    /// command line is known (it needs `--cwd`).
    session_spec: Option<String>,
    /// `--new`: start a session rather than picking one up.
    new_session: bool,
    /// How this run's session was chosen, so the interface can say so instead of leaving
    /// someone to wonder whether they are continuing yesterday's conversation.
    session_source: SessionSource,
    cwd: PathBuf,
    /// `None` means "not given": the layered configuration decides (ADR-0008).
    /// Flags are the **session layer**, the most local one.
    model: Option<String>,
    /// A profile file used as the session layer.
    profile: Option<PathBuf>,
    /// Local mode is the default: no pack, no sync, no setup form.
    ///
    /// `--local` states it explicitly; `--centered` opts into the managed
    /// profile/control-plane stack for this run. The two flags conflict.
    local: bool,
    /// `--centered`: this run reads the managed layers, even if `local.toml`
    /// carries a stale `mode = "local"`.
    centered: bool,
    /// `--local` was typed in this run, not merely the default. Only the
    /// `config show` source label needs the distinction.
    local_explicit: bool,
    /// The web surface's bind address and port (loopback by default: a browser on
    /// this machine, not the network).
    bind: String,
    /// The web surface's optional Basic Auth credentials for a public listener
    /// (web-cloud-host.md D3). `None` means loopback-only, no gate.
    web_user: Option<String>,
    /// `LOONG_WEB_PASSWORD` may stand in for the flag, keeping it out of `ps`.
    web_password: Option<String>,
    /// `--web-transport`: WebSocket (default) or SSE for a cloud host where proxies block
    /// upgrades (web-cloud-host.md D2).
    web_transport: String,
    /// `--web-session-hours`: hours a login cookie stays valid (default 24, surfaces.md §4).
    web_session_hours: Option<u64>,
    /// `setup`: the control plane's address, its pinned public key, and a token
    /// reference. All three can be answered interactively instead.
    control_url: Option<String>,
    control_key: Option<String>,
    control_token: Option<String>,
    /// `setup --system`: write the machine-wide file (needs root) instead of the
    /// user's own.
    control_system: bool,
    port: u16,
    stdio: bool,
    /// The read end of a private control channel the surface opened for this server
    /// (`--control-fd N`). Only a surface that spawns the server passes it; a person
    /// running `server --stdio` by hand does not need one.
    control_fd: Option<i32>,
    /// `--roster PATH`: the declarations this session may delegate to (ADR-0025).
    ///
    /// A path rather than a switch, and a file or a directory rather than a config key,
    /// because a roster is a document a person writes: `docs/design/multi-agent.md` §2.
    roster: Option<PathBuf>,
    /// Context budget in tokens; 0 means unbounded.
    budget: Option<u64>,
    /// Newest context left verbatim when compaction runs.
    keep_newest: Option<u64>,
    /// Model calls one turn may take; 0 means no limit.
    max_steps: Option<usize>,
    /// `--debug-model`: append every raw model exchange to a sidecar next to the
    /// session log, so "did the server send `tool_calls` or prose?" is checkable.
    debug_model: bool,
    /// `plugin add --name N`: the name to install under, when it is not the one the
    /// source implies.
    name: Option<String>,
    /// `plugin add --ref R`: the branch or tag to fetch.
    git_ref: Option<String>,
    /// `plugin add --project`: install for this workspace only, instead of for the
    /// whole user (`~/.loongagent/plugins`).
    project: bool,
    /// `plugin update|remove --user`: the copy that follows this person, when the same
    /// name is installed in both scopes and the bare name would be ambiguous.
    user: bool,
    /// `plugin add --skills DIR`: where the skills live inside the checkout, when
    /// detection cannot tell.
    skills: Option<String>,
    /// `plugin add --bootstrap SKILL`: a skill whose body belongs in the system prompt
    /// of every session. Repeatable.
    bootstrap: Vec<String>,
    /// `plugin add --force`: replace an existing install of the same name.
    force: bool,
    /// `run --auto`: auto-approve tool calls so the turn runs unattended (cron, CI).
    /// Uses the same yolo ruling as `/yolo`: relaxes `ask` verdicts except the
    /// irreversible class, which still refuses (ADR-0020 §2).
    auto: bool,
    /// The reverse run directory this session reads its MCP manifest from (set by
    /// `reverse::run`, never by a flag). It reaches the server child as
    /// `LOONGAGENT_REVERSE_DIR`, so a second reverse process in the same project keeps
    /// its own manifest ([reverse.md](../design/reverse.md) §3).
    reverse_dir: Option<PathBuf>,
    /// The drawer of sessions this server's new/open/list calls work in (set by
    /// `reverse::run`; a person never passes it). A reverse project keeps its
    /// conversations in a folder of its own instead of the workspace's, so its picker
    /// cannot show the TUI's conversations
    /// ([sessions-lineage.md](../design/sessions-lineage.md) §1).
    session_drawer: Option<String>,
    positional: Vec<String>,
}

impl Args {
    /// Purpose: Parse the flags for a command whose default is to continue the newest session.
    /// Serves: every command except `tui`; `run` parses before dispatch.
    /// Design: `docs/design/surfaces.md` §2; `docs/design/config-routing.md` §5.
    /// Up: `run` and every command module that takes an `Args`; `resume` re-enters through it.
    /// Down: `parse_with`.
    /// Verify: `cargo test -p loongagent`.
    fn parse(rest: &[String]) -> Result<Self, String> {
        Self::parse_with(rest, false)
    }

    /// Purpose: Parse the flags for a command whose default with no `--session` is a fresh session.
    /// Serves: `run`'s `tui` arm and its default arm (no subcommand, or only flags).
    /// Design: `docs/design/surfaces.md` §2 and `docs/design/sessions-lineage.md` §5.
    /// Up: those two arms of `run`.
    /// Down: `parse_with`.
    /// Verify: `cargo test -p loongagent`.
    fn parse_fresh(rest: &[String]) -> Result<Self, String> {
        Self::parse_with(rest, true)
    }

    /// Purpose: The one parser: read the flags, load the env files, and settle the session once the whole line is known.
    /// Serves: `parse` and `parse_fresh`.
    /// Design: `docs/design/surfaces.md` §2; `docs/design/config-routing.md` §5.
    /// Up: `parse` and `parse_fresh`; no other caller.
    /// Down: `load_env_files`, `config_dir` and `finish_session`.
    /// Verify: `cargo test -p loongagent`.
    fn parse_with(rest: &[String], fresh_by_default: bool) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let mut args = Args {
            session: None,
            session_spec: None,
            new_session: false,
            session_source: SessionSource::Created,
            cwd: cwd.clone(),
            model: None,
            profile: None,
            local: true,
            centered: false,
            local_explicit: false,
            bind: "127.0.0.1".to_string(),
            web_user: None,
            web_password: None,
            web_transport: "websocket".to_string(),
            web_session_hours: None,
            control_url: None,
            control_key: None,
            control_token: None,
            control_system: false,
            port: 8737,
            stdio: false,
            control_fd: None,
            roster: None,
            budget: None,
            keep_newest: None,
            max_steps: None,
            debug_model: false,
            name: None,
            git_ref: None,
            project: false,
            user: false,
            skills: None,
            bootstrap: Vec::new(),
            force: false,
            auto: false,
            reverse_dir: None,
            session_drawer: None,
            positional: Vec::new(),
        };
        // Before anything resolves a reference: a pack says `env:NAME`, and this is
        // what makes that work without an export in every shell.
        load_env_files(&config_dir(), &cwd);

        let mut saw_local = false;
        let mut saw_centered = false;
        // `--flag=value` is the same as `--flag value`: split before the match so every
        // arm below works with either spelling, the way `--web-user=alice` and
        // `--web-user alice` both do.
        let rest: Vec<String> = rest
            .iter()
            .flat_map(|arg| {
                if arg.starts_with("--") && arg.contains('=') {
                    let mut parts = arg.splitn(2, '=');
                    vec![
                        parts.next().unwrap().to_string(),
                        parts.next().unwrap().to_string(),
                    ]
                } else {
                    vec![arg.clone()]
                }
            })
            .collect();
        let rest = &rest;
        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "--session" => {
                    i += 1;
                    args.session_spec = Some(
                        rest.get(i)
                            .ok_or("--session needs an id or a path")?
                            .clone(),
                    );
                }
                "--new" => args.new_session = true,
                "--session-drawer" => {
                    i += 1;
                    let name = rest.get(i).ok_or("--session-drawer needs a name")?.clone();
                    if name.contains('/') || name.contains("..") || name.is_empty() {
                        return Err(format!("{name:?} is not a drawer name"));
                    }
                    args.session_drawer = Some(name);
                }
                "--cwd" => {
                    i += 1;
                    args.cwd = PathBuf::from(rest.get(i).ok_or("--cwd needs a path")?);
                }
                "--model" => {
                    i += 1;
                    args.model = Some(rest.get(i).ok_or("--model needs a name")?.clone());
                }
                "--profile" => {
                    i += 1;
                    args.profile =
                        Some(PathBuf::from(rest.get(i).ok_or("--profile needs a path")?));
                }
                "--stdio" => args.stdio = true,
                "--control-fd" => {
                    i += 1;
                    args.control_fd = Some(
                        rest.get(i)
                            .ok_or("--control-fd needs a descriptor")?
                            .parse()
                            .map_err(|_| "--control-fd needs a number")?,
                    );
                }
                "--local" => {
                    if saw_centered {
                        return Err(
                            "--local and --centered are different modes; pass only one".to_string()
                        );
                    }
                    saw_local = true;
                    args.local = true;
                    args.local_explicit = true;
                }
                "--centered" => {
                    if saw_local {
                        return Err(
                            "--local and --centered are different modes; pass only one".to_string()
                        );
                    }
                    saw_centered = true;
                    args.local = false;
                    args.centered = true;
                }
                // `setup`: the control plane. Flags exist so a machine can be
                // provisioned without a prompt; without them it asks.
                "--url" => {
                    i += 1;
                    args.control_url = Some(rest.get(i).ok_or("--url needs an address")?.clone());
                }
                "--public-key" => {
                    i += 1;
                    args.control_key = Some(rest.get(i).ok_or("--public-key needs hex")?.clone());
                }
                "--token" => {
                    i += 1;
                    args.control_token = Some(rest.get(i).ok_or("--token needs a value")?.clone());
                }
                "--system" => args.control_system = true,
                "--bind" => {
                    i += 1;
                    args.bind = rest.get(i).ok_or("--bind needs an address")?.clone();
                }
                "--port" => {
                    i += 1;
                    args.port = rest
                        .get(i)
                        .ok_or("--port needs a number")?
                        .parse()
                        .map_err(|_| "--port must be a number".to_string())?;
                }
                "--web-user" => {
                    i += 1;
                    args.web_user = Some(rest.get(i).ok_or("--web-user needs a name")?.clone());
                }
                "--web-password" => {
                    i += 1;
                    args.web_password =
                        Some(rest.get(i).ok_or("--web-password needs a value")?.clone());
                }
                "--web-transport" => {
                    i += 1;
                    args.web_transport = rest
                        .get(i)
                        .ok_or("--web-transport needs websocket|sse")?
                        .clone();
                }
                "--web-session-hours" => {
                    i += 1;
                    let raw = rest
                        .get(i)
                        .ok_or("--web-session-hours needs a positive hour count")?;
                    let hours: u64 = raw.parse().map_err(|_| {
                        "--web-session-hours must be a positive integer".to_string()
                    })?;
                    if hours == 0 || hours > 24 * 365 {
                        return Err("--web-session-hours must be between 1 and 8760".to_string());
                    }
                    args.web_session_hours = Some(hours);
                }
                "--roster" => {
                    i += 1;
                    args.roster = Some(PathBuf::from(
                        rest.get(i)
                            .ok_or("--roster needs a path to a file or a directory")?,
                    ));
                }
                "--budget" => {
                    i += 1;
                    args.budget = Some(
                        rest.get(i)
                            .ok_or("--budget needs a token count")?
                            .parse()
                            .map_err(|_| "--budget must be a number".to_string())?,
                    );
                }
                "--keep-newest" => {
                    i += 1;
                    args.keep_newest = Some(
                        rest.get(i)
                            .ok_or("--keep-newest needs a token count")?
                            .parse()
                            .map_err(|_| "--keep-newest must be a number".to_string())?,
                    );
                }
                // `--max-steps 0` is "no limit", the same shape as `--budget 0`: a step is
                // a model call, so this is the knob a long task turns, not a number anyone
                // should have to discover by hitting it.
                "--max-steps" => {
                    i += 1;
                    args.max_steps = Some(
                        rest.get(i)
                            .ok_or("--max-steps needs a count")?
                            .parse()
                            .map_err(|_| "--max-steps must be a number".to_string())?,
                    );
                }
                "--debug-model" => args.debug_model = true,
                // `plugin add`: the name to install under, the branch or tag, the
                // scope, where the skills live, the skills to seat at session start,
                // and whether to replace what is there.
                "--name" => {
                    i += 1;
                    args.name = Some(rest.get(i).ok_or("--name needs a name")?.clone());
                }
                "--ref" => {
                    i += 1;
                    args.git_ref = Some(rest.get(i).ok_or("--ref needs a branch or tag")?.clone());
                }
                "--project" => args.project = true,
                "--user" => args.user = true,
                "--skills" => {
                    i += 1;
                    args.skills = Some(
                        rest.get(i)
                            .ok_or("--skills needs a path inside the checkout")?
                            .clone(),
                    );
                }
                "--bootstrap" => {
                    i += 1;
                    args.bootstrap
                        .push(rest.get(i).ok_or("--bootstrap needs a skill name")?.clone());
                }
                "--force" => args.force = true,
                "--auto" => args.auto = true,
                other if other.starts_with("--") => {
                    return Err(format!("unknown flag {other:?}\n\n{USAGE}"))
                }
                other => args.positional.push(other.to_string()),
            }
            i += 1;
        }
        args.finish_session(fresh_by_default)?;
        Ok(args)
    }

    /// Purpose: Work out which session this run is about, once, so every command and the interface agree.
    /// Serves: `Args::parse_with`, and so every command.
    /// Design: `docs/design/sessions-lineage.md` §5.
    /// Up: `Args::parse_with`; no other caller.
    /// Down: `choose_session`.
    /// Verify: `cargo test -p loongagent`.
    /// Work out which session this run is about — once, here, so every command and the
    /// interface agree. Three ways to say it: a path (`./x.jsonl`), an id (the file's
    /// own name, or an unambiguous prefix of it), or `latest`. Nothing said means the
    /// newest session in this project, except for the full-screen surface (`tui`, or no
    /// subcommand), whose default is a fresh one.
    /// If there is none, a fresh id is minted now so that the answer is stable for the
    /// rest of the run.
    fn finish_session(&mut self, fresh_by_default: bool) -> Result<(), String> {
        if self.new_session && self.session_spec.is_some() {
            return Err(
                "--new starts a session and --session picks one; pass only one of them".to_string(),
            );
        }
        let fresh = self.new_session || (fresh_by_default && self.session_spec.is_none());
        let (session, source) = choose_session(self.session_spec.as_deref(), &self.cwd, fresh)
            .map_err(|e| match &self.session_spec {
                Some(spec) => format!("--session {spec}: {e}"),
                None => e,
            })?;
        self.session = Some(session);
        self.session_source = source;
        Ok(())
    }

    /// Purpose: The one place local and managed runs diverge: which layer list this run reads.
    /// Serves: `is_local` and `settings_with_pack`.
    /// Design: `docs/design/config-routing.md` §1 and §3.
    /// Up: `is_local` and `settings_with_pack`; no other caller.
    /// Down: `loong_config::{local_layer_paths, layer_paths}`.
    /// Verify: `cargo test -p loongagent --test local_mode`.
    /// The layered configuration for this run (ADR-0008): built-in defaults, then
    /// whatever the org / project / user files say, then `--profile` as the session
    /// layer. Flags are applied on top of the resolved values, and only ever
    /// narrow (the kernel enforces the narrow-only arithmetic).
    /// Resolve the configuration with the control plane's pack in place, if there is
    /// one. The pack is the *verified* layer: nothing reaches the resolver that a user
    /// could have written by hand (ADR-0008 §6).
    /// Which layer list a run reads. **The one place the two modes diverge**, because
    /// everything downstream is resolution: a local run reads `local.toml` and never the
    /// managed profile or the org file, and a managed run reads the other set.
    ///
    /// Keeping this as one function is what makes "local mode is independent" checkable
    /// rather than a property that has to hold in several places at once.
    fn layers(&self, local: bool) -> Vec<(loong_config::Layer, PathBuf)> {
        if local {
            loong_config::local_layer_paths(&self.cwd, self.profile.as_deref())
        } else {
            loong_config::layer_paths(&self.cwd, self.profile.as_deref())
        }
    }

    /// Purpose: Whether this run is local, answered from the flag or from `local.toml` and nothing else.
    /// Serves: `settings_with_pack` and `tui.rs`'s `full_screen`, both before any control-plane work.
    /// Design: `docs/design/config-routing.md` §3.
    /// Up: `settings_with_pack` and `tui.rs`'s `full_screen`; no other caller.
    /// Down: `layers` and `loong_config::resolve`; no network, no pack.
    /// Verify: `cargo test -p loongagent --test local_mode`.
    /// Whether this run is local: the default, `--local`, or `--centered`.
    ///
    /// The flag is a session-layer fact; it does not read a file to be overridden.
    /// A `mode` in `local.toml` no longer selects the stack (the default already is
    /// local); `--centered` is the explicit opt-in to the managed path.
    fn is_local(&self) -> Result<bool, String> {
        Ok(self.local)
    }

    /// Purpose: Resolve the layered configuration with the verified pack in place, or with no control plane at all in local mode.
    /// Serves: every command that reads settings, and `serve`/`full_screen`.
    /// Design: `docs/design/config-routing.md` §1–§4; `docs/design/control-plane.md` §4.
    /// Up: `serve`, `full_screen`, `web`, `local`, `config_show`, `config_explain`, `skills_list`, `plugin_*` and `session_needs_a_model` callers.
    /// Down: `is_local`, `layers`, `loong_config::resolve`, `resolve_with`, `sync_pack` and `PackState`.
    /// Verify: `cargo test -p loongagent --test local_mode`.
    fn settings_with_pack(&self) -> Result<(loong_config::Profile, Option<PackState>), String> {
        // Settled **before** anything control-plane-shaped can happen. This function is
        // the whole severance: `full_screen` and `serve` both get their configuration
        // through it, so nothing downstream has to remember the rule — and there is no
        // second path that could forget it.
        if self.is_local()? {
            let mut resolved =
                loong_config::resolve(&self.layers(true), &self.cwd).map_err(|e| e.to_string())?;
            // The flag is this run's session layer, so the resolved profile says out
            // loud what the run already decided. Set after resolution on purpose: it is
            // a fact about *this run*, not a line in anybody's file — which is exactly
            // the mistake the `mode` guard now prevents.
            if self.local {
                resolved.mode = Some("local".to_string());
            }
            return Ok((resolved, None));
        }

        let layers = self.layers(false);
        // Resolve once **without** the pack before reaching for the network. Two
        // reasons, and the second is the one that bit: it is a handful of file reads, so
        // a broken profile is reported as a broken profile — and a profile that is going
        // to be refused is refused before a request is made about it. Sync-first meant a
        // poisoned `profile.toml` surfaced as "the control plane is unreachable", which
        // sent the reader to the wrong machine entirely.
        loong_config::resolve(&layers, &self.cwd).map_err(|e| e.to_string())?;
        let pack = sync_pack(self)?;
        let resolved = match &pack {
            Some(state) => loong_config::resolve_with(
                &layers,
                &self.cwd,
                Some((
                    format!(
                        "control plane: {} {}",
                        state.provenance.issuer, state.provenance.version
                    ),
                    state.layer.clone(),
                )),
            ),
            None => loong_config::resolve(&layers, &self.cwd),
        }
        .map_err(|e| e.to_string())?;
        let mut resolved = resolved;
        if let Some(state) = &pack {
            resolved.control = Some(state.provenance.clone());
            resolved.control_profile = Some(state.profile.name.clone());
        }
        Ok((resolved, pack))
    }

    /// Purpose: The session file this run will use.
    /// Serves: every command module, which reads it through `Args`.
    /// Design: `docs/design/surfaces.md`.
    /// Up: the command modules.
    /// Down: `default_session_path`.
    /// Verify: `cargo test -p loongagent`.
    /// The session file: explicit if asked, otherwise the per-project default.
    pub(crate) fn session_path(&self) -> PathBuf {
        self.session
            .clone()
            .unwrap_or_else(|| default_session_path(&self.cwd))
    }

    /// Purpose: Where a relative credential path is looked up: beside the profile in use.
    /// Contract: `main.rs` accessor; `server.rs`'s `build_model` and `build_models` are the callers.
    /// Where a relative credential path is looked up: beside the profile in use.
    fn profile_base(&self) -> PathBuf {
        self.profile
            .as_ref()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(config_dir)
    }

    /// Purpose: The id of the session file this run will use.
    /// Contract: `main.rs` accessor; `tui.rs`, `repl.rs`, `headless.rs` and `server.rs` are the callers.
    fn session_id(&self) -> String {
        session_id_of(&self.session_path())
    }

    /// Purpose: Whether the person named the session themselves (`--session …` or `--new`),
    /// rather than a default having picked one — which is what `reverse` needs to know before
    /// it binds a project's conversation (`docs/design/reverse.md` §5).
    /// Serves: `crate::reverse::run`.
    /// Design: `docs/design/sessions-lineage.md` §5.
    /// Up: `crate::reverse::run`; no other caller.
    /// Down: nothing; it reads two fields `parse_with` set.
    /// Verify: `cargo test -p loongagent reverse_session`.
    fn session_was_named(&self) -> bool {
        self.session_spec.is_some() || self.new_session
    }

    /// Purpose: Create the session directory before anything writes the log into it.
    /// Contract: `main.rs` accessor; `serve`, `full_screen`, `repl`, `headless` and `web` call it.
    fn ensure_parent(&self) -> Result<(), String> {
        if let Some(dir) = self.session_path().parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

/// Purpose: The machine's control-plane configuration: address, pinned key and a token reference.
/// Serves: `control.rs`, which merges and validates it, and `tui.rs`'s first-run form.
/// Design: `docs/design/control-plane.md` §1 and §4.
/// Up: `control.rs` reads and writes it; `tui.rs`'s `full_screen` builds one from the form.
/// Down: no further call; it is data.
/// Verify: `cargo test -p loongagent`.
/// The client's side of the control plane: where it is, and the key this install
/// pinned. Deliberately *not* the layered profile config — this is machine
/// configuration, delivered with the binary (ADR-0016 §3).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ControlFile {
    url: String,
    /// Hex, the org's public key. The signature is what makes an org layer an org
    /// layer, so this is the one value that must not be learned from the wire.
    public_key: String,
    /// A reference (`env:NAME`, `file:PATH#KEY`), never a literal token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

/// Purpose: What a session needs to know about the verified pack it is about to run on, and where it came from.
/// Serves: `control.rs`'s `sync_pack`/`cached_pack_state` and every command that reports the pack.
/// Design: `docs/design/control-plane.md` §3 and §4.
/// Up: `control.rs` builds it; `serve`, `full_screen`, `web` and the config commands read it.
/// Down: `summary` and the `loong_config` types it carries.
/// Verify: `cargo test -p loongagent`.
/// What a session needs to know about the pack it is about to run on.
struct PackState {
    provenance: loong_config::ControlProvenance,
    profile: loong_config::NamedProfile,
    layer: Vec<(String, loong_config::Value)>,
    from_cache: bool,
    note: Option<String>,
}

impl PackState {
    /// Purpose: The one-line pack summary the terminal and the TUI intro both print.
    /// Contract: `main.rs` `PackState`; `control.rs`, `tui.rs` and `web.rs` call it.
    fn summary(&self) -> String {
        format!(
            "{} — {}{}",
            self.profile.name,
            first_line(&self.profile.description),
            if self.from_cache {
                " (cached pack)"
            } else {
                ""
            }
        )
    }
}

/// Purpose: The path of the file this process is *running*, for starting another copy of the same
/// build — not the path it was launched as, which a rebuild can replace or delete under it.
/// Serves: `ChildTransport::spawn`, the server's startup sandbox proof and `sandbox self-test`.
/// Design: `docs/design/web-surface.md` §3.
/// Up: `tui.rs`, `server.rs` and `sandbox.rs`.
/// Down: `/proc/self/exe` on Linux; `std::env::current_exe` elsewhere.
/// Verify: `cargo test -p loongagent --test web_surface` (`a_new_session_still_opens`).
/// One binary, many faces (ADR-0009) means every surface starts a child from its own
/// file. `current_exe` answers the path the process was *launched* as, and after a
/// `cargo build` or a `cargo install` that path either names a different build or — when
/// the old file was removed first — answers `<path> (deleted)`, which no `exec` can open.
/// A `loongagent web` runs for hours and starts a child per session, so the next session
/// after a rebuild failed with "spawning the local server: No such file or directory".
/// On Linux `/proc/self/exe` names the open file itself, so it keeps working and keeps
/// both sides of the socket on one build.
pub(crate) fn self_exe() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        let magic = Path::new("/proc/self/exe");
        if magic.exists() {
            return Ok(magic.to_path_buf());
        }
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

/// Purpose: The client's one root, `$LOONGAGENT_HOME` or `~/.loongagent`.
/// Contract: `main.rs` path root; `Args::parse`, `profile_base`, `control.rs`, `local.rs`'s `configure_local` and `session.rs` call it.
/// The client's one root: `$LOONGAGENT_HOME`, else `~/.loongagent` (defined in the
/// config crate, because the user-layer path comes from the same rule).
fn config_dir() -> PathBuf {
    loong_config::loongagent_home()
}

/// Purpose: Dispatch the first word to its command module; no first word is the full-screen surface, otherwise print the usage.
/// Serves: `main`, and every command the binary offers.
/// Design: `docs/design/surfaces.md` §2 (the command table).
/// Up: `main`; no other caller.
/// Down: every command module's entry function, `Args::parse` and `USAGE`.
/// Verify: `cargo test -p loongagent --test local_mode --test tui_surface`.
fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = argv
        .split_first()
        .map(|(c, r)| (c.as_str(), r))
        .unwrap_or(("", &[]));
    match command {
        // No subcommand is the full-screen surface: `loongagent` is what people type,
        // and `tui` stays as the explicit spelling of the same thing.
        "" => full_screen(Args::parse_fresh(rest)?),
        "server" => {
            let args = Args::parse(rest)?;
            if !args.stdio {
                return Err("only `--stdio` is implemented for now".to_string());
            }
            serve(args)
        }
        "sandbox" => match rest.first().map(String::as_str) {
            Some("self-test") => sandbox_self_test(Args::parse(&rest[1..])?),
            Some("probe") => std::process::exit(loong_sandbox::sandbox::probe_main()),
            _ => Err(format!("sandbox self-test | probe\n\n{USAGE}")),
        },
        "config" => match rest.first().map(String::as_str) {
            Some("show") => config_show(Args::parse(&rest[1..])?),
            Some("explain") => config_explain(Args::parse(&rest[1..])?),
            _ => Err(format!("config show | config explain <key>\n\n{USAGE}")),
        },
        "skills" => match rest.first().map(String::as_str) {
            Some("list") => skills_list(Args::parse(&rest[1..])?),
            _ => Err(format!("skills list\n\n{USAGE}")),
        },
        "hooks" => match rest.first().map(String::as_str) {
            Some("list") => hooks_list(Args::parse(&rest[1..])?),
            Some("trust") => hooks_trust(Args::parse(&rest[1..])?),
            _ => Err(format!("hooks list | hooks trust\n\n{USAGE}")),
        },
        "mcp" => match rest.first().map(String::as_str) {
            Some("list") => mcp_list(Args::parse(&rest[1..])?),
            Some("trust") => mcp_trust(Args::parse(&rest[1..])?),
            _ => Err(format!("mcp list | mcp trust\n\n{USAGE}")),
        },
        "plugin" => match rest.first().map(String::as_str) {
            Some("add") => plugin_add(Args::parse(&rest[1..])?),
            Some("list") => plugin_list(Args::parse(&rest[1..])?),
            Some("update") => plugin_update(Args::parse(&rest[1..])?),
            Some("remove") => plugin_remove(Args::parse(&rest[1..])?),
            _ => Err(format!(
                "plugin add <name|owner/repo|URL|DIR> | plugin list | plugin update <name> | \
                 plugin remove <name>\n\n{USAGE}"
            )),
        },
        "context" => match rest.first().map(String::as_str) {
            Some("status") => context_status(Args::parse(&rest[1..])?),
            Some("verify") => context_verify(Args::parse(&rest[1..])?),
            Some("rebuild") => context_rebuild(Args::parse(&rest[1..])?),
            _ => Err(format!(
                "context status | context verify | context rebuild\n\n{USAGE}"
            )),
        },
        "setup" => setup(Args::parse(rest)?),
        "local" => local(Args::parse(rest)?),
        "control" => control(rest),
        "profiles" => profiles(Args::parse(rest)?),
        "use" => use_profile(Args::parse(rest)?, rest),
        "tui" => full_screen(Args::parse_fresh(rest)?),
        "resume" => resume(rest),
        "fork" => fork(rest),
        "delete" => delete(rest),
        "repair" => repair(rest),
        "sessions" => list_sessions(rest),
        "repl" => repl(Args::parse(rest)?),
        "web" => web(Args::parse(rest)?),
        "kb" => crate::kb::run(rest),
        "challenge" => crate::challenge::run(rest),
        "reverse" => {
            // No target on the command line: it is chosen in the study tab
            // (docs/design/reverse.md §4.1). A target given anyway only prefills it.
            // Not `parse_fresh`: the project owns the conversation, and `reverse::run`
            // binds it after reading `projects/<project>/session` — a fresh id here would
            // outrank that binding and lose the history on every start (§5).
            let mut args = Args::parse(rest)?;
            let target = args.positional.first().cloned();
            crate::reverse::run(target.as_deref(), &mut args)
        }
        "run" => {
            let args = Args::parse(rest)?;
            let prompt = args
                .positional
                .first()
                .cloned()
                .ok_or_else(|| format!("run needs a prompt\n\n{USAGE}"))?;
            headless(args, &prompt)
        }
        "--version" | "version" => {
            println!(
                "loongagent {} (schema {}, commit {})",
                env!("CARGO_PKG_VERSION"),
                loong_schema::SCHEMA_VERSION,
                env!("LOONG_COMMIT")
            );
            Ok(())
        }
        "-h" | "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        // A run whose first token is a flag is the same default surface:
        // `loongagent --cwd DIR` should not make someone discover `tui` first.
        flag if flag.starts_with("--") => full_screen(Args::parse_fresh(&argv)?),
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: A scratch working directory so the parse tests touch nothing of the caller's.
    /// Contract: `crates/cli/src/main.rs` test fixtures.
    fn scratch_cwd(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("loongagent-args-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch cwd");
        dir
    }

    #[test]
    /// Purpose: Pin what the `reverse` arm relies on: a bare `reverse` must not be a fresh
    /// session, and a named one must be reported as named — that pair is what lets the project
    /// reopen its recorded conversation across restarts (docs/design/reverse.md §5).
    fn reverse_parses_a_project_session_not_a_fresh_one() {
        let dir = scratch_cwd("reverse-bound");
        let flags = ["--cwd".to_string(), dir.to_string_lossy().to_string()];

        let bare = Args::parse(&flags).expect("reverse's flags");
        assert!(
            !bare.session_was_named(),
            "nothing named means the project's own conversation decides, not the parser"
        );

        let mut named = flags.to_vec();
        named.push("--new".to_string());
        let named = Args::parse(&named).expect("reverse's flags with --new");
        assert!(
            named.session_was_named(),
            "--new is the person opening a second conversation, and it gets recorded"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    /// Purpose: The drawer flag is how a reverse project's server child is told which folder
    /// its conversations live in — an internal name, never a path, so it cannot write outside
    /// `projects/` (docs/design/sessions-lineage.md §1).
    fn the_session_drawer_is_a_name_not_a_path() {
        let dir = scratch_cwd("drawer");
        let base = ["--cwd".to_string(), dir.to_string_lossy().to_string()];

        let mut flags = base.to_vec();
        flags.push("--session-drawer".to_string());
        flags.push("reverse-baidu-3f9a1c22".to_string());
        let parsed = Args::parse(&flags).expect("a drawer name");
        assert_eq!(
            parsed.session_drawer.as_deref(),
            Some("reverse-baidu-3f9a1c22"),
            "the child is told which drawer to work in"
        );

        for bad in ["../../etc", "a/b", ""] {
            let mut flags = base.to_vec();
            flags.push("--session-drawer".to_string());
            flags.push(bad.to_string());
            assert!(
                Args::parse(&flags).is_err(),
                "{bad:?} is not a drawer name: the drawer is one folder under projects/"
            );
        }
        // No flag is the ordinary case: the workspace's own directory.
        assert_eq!(
            Args::parse(&base).expect("no drawer").session_drawer,
            None,
            "the TUI keeps the workspace's session directory"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

//! Purpose: The TUI's composition: the child-process transport and the full-screen surface that owns the terminal.
//!
//! # Contract
//! - **Serves:** `loongagent tui` and `session.rs`'s `resume`, which re-enters through the same surface.
//! - **Design:** `docs/design/surfaces.md` §2 and §3.
//! - **Upstream:** `main.rs`'s `tui` arm and `session.rs`'s `resume` call `full_screen`; `repl`, `headless` and `web` use `ChildTransport`.
//! - **Downstream:** `loong_tui::Client` and `interrupt`, `loong_tui_app::{run, setup_form}`, `control.rs`'s pack cache and `local.rs`'s first-run wizard.
//! - **Verify:** `cargo test -p loongagent --test tui_surface` · `./scripts/check.sh`

use super::*;

use crate::control::{cached_pack_state, connect, load_control};
use crate::local::{configure_local, session_needs_a_model, spawn_model_health};
use crate::session::{history_path, session_intro};
use loong_schema::PermissionMode;

// ---------------------------------------------------------------- the client

/// Purpose: The pipe transport to one server child, plus the handle that lets the interface stop a turn.
/// Serves: `full_screen`, `repl`, `headless` and `web` — every surface that spawns its own server.
/// Design: `docs/design/surfaces.md` §3 and §7.
/// Up: `full_screen`, `repl`, `headless` and `web` construct one.
/// Down: the `std::process::Child`, its stdin/stdout/stderr and the `loong_tui::Transport` impl.
/// Verify: `cargo test -p loongagent --test tui_surface`.
/// The TUI's transport: it spawns the server as a child process and talks to it
/// over pipes. Same binary, different mode (ADR-0009).
pub(crate) struct ChildTransport {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// The write end of the private control channel, kept here as well as in the closure the
    /// screen calls: a surface with no screen (the web page) reaches a running turn through
    /// `permission_channel`, and neither copy can be taken from the other.
    #[cfg(unix)]
    control: Option<std::sync::Arc<std::os::unix::net::UnixStream>>,
}

impl ChildTransport {
    /// Purpose: The child's process id, so the interface can signal a turn without waiting for its blocked read.
    /// Serves: `full_screen` for the TUI's Ctrl+C, `web::make_session` for the page's stop.
    /// Design: `docs/design/surfaces.md` §7.
    /// Up: `full_screen` and `web::make_session`.
    /// Down: nothing; the pid is only carried to `loong_tui::interrupt`.
    /// Verify: `cargo test -p loongagent --test tui_surface`.
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Purpose: Hand out the private way into this child, so a surface with no screen can turn
    /// its permission mode while a turn owns the child's stdin.
    ///
    /// Serves: `web::make_session`, whose page has the YOLO and GOD buttons and no keyboard
    /// to reach the terminal's own `/yolo` or `/god`.
    /// Design: `docs/design/web-surface.md` §4; ADR-0019.
    /// Up: `web::make_session`.
    /// Down: the write end of the control channel, kept beside the closure the TUI calls.
    /// Verify: `cargo test -p loongagent --test web_surface`.
    /// Contract: `None` where the platform has no descriptor inheritance, and the page then
    /// keeps the queued behaviour it had before there was a channel.
    #[cfg(unix)]
    pub(crate) fn permission_channel(&self) -> Option<loong_web::PermissionChannel> {
        let write = std::sync::Arc::clone(self.control.as_ref()?);
        // The ask only asks: `permissions.relaxed` in the session log is what says the turn
        // applied it. A write that fails means the turn that owned the channel is gone.
        Some(std::sync::Arc::new(move |mode: PermissionMode| {
            ask_mode(&write, mode)
        }))
    }

    /// Purpose: Hand out a steering closure that reaches a running turn without its bridge.
    ///
    /// Serves: `web::make_session`, whose page steers a running turn (ADR-0023).
    /// Design: `docs/design/web-session-activity.md` §4, §6.
    /// Up: `web::make_session`.
    /// Down: `ask_steer` on the write end of the control channel.
    /// Verify: `cargo test -p loongagent --bin loongagent steer_channel_`.
    /// Contract: `None` where the platform has no control channel, or the child has none.
    #[cfg(unix)]
    pub(crate) fn steer_channel(&self) -> Option<loong_web::SteerChannel> {
        let write = std::sync::Arc::clone(self.control.as_ref()?);
        Some(std::sync::Arc::new(move |text: &str| {
            ask_steer(&write, text)
        }))
    }

    /// Purpose: The steer hand-out where this platform has no control channel.
    ///
    /// Serves: `web::make_session`, which compiles on non-unix targets too.
    /// Design: `docs/design/web-session-activity.md` §6.
    /// Up: `web::make_session`.
    /// Down: nothing — no control channel descriptor exists.
    /// Verify: `cargo build -p loongagent` on non-unix targets.
    /// Contract: always `None`.
    #[cfg(not(unix))]
    pub(crate) fn steer_channel(&self) -> Option<loong_web::SteerChannel> {
        None
    }

    /// Purpose: The same hand-out on a platform with no control channel: there is none.
    ///
    /// Serves: `web::make_session`, which has to compile here too.
    /// Design: `docs/design/web-surface.md` §4.
    /// Up: `web::make_session`.
    /// Down: nothing — this platform has no descriptor to write on.
    /// Verify: `cargo build --workspace` on Windows.
    /// Contract: always `None`; the caller keeps the queued behaviour it had before.
    #[cfg(not(unix))]
    pub(crate) fn permission_channel(&self) -> Option<loong_web::PermissionChannel> {
        None
    }

    /// Purpose: Start the same binary as `server --stdio`, carrying this run's session layer to it, and optionally pipe its diagnostics.
    /// Serves: `full_screen`, `repl`, `headless` and `web`.
    /// Design: `docs/design/surfaces.md` §3 (each surface spawns its own child).
    /// Up: `full_screen`, `repl`, `headless` and `web`; no other caller.
    /// Down: `std::process::Command`, `crate::self_exe`, `LOONGAGENT_SERVER_BIN` and a reader thread when notes are captured.
    /// Verify: `cargo test -p loongagent --test tui_surface`.
    /// `capture_notes` pipes the server's stderr instead of inheriting it: a
    /// full-screen UI owns the terminal, so diagnostics must be drawn, not dumped.
    pub(crate) fn spawn(
        args: &Args,
        capture_notes: bool,
    ) -> Result<
        (
            Self,
            Option<Receiver<String>>,
            Option<Box<dyn Fn(PermissionMode)>>,
            Option<Box<dyn Fn(&str) -> Result<(), String>>>,
        ),
        String,
    > {
        // Same build by default, from the *image* rather than the launch path: a surface
        // that outlives a rebuild (`loongagent web`) must still start its next child
        // (web-surface.md §3). Overridable so a *test* binary can point at the built
        // server (an integration test's own image is the test harness).
        let exe = match std::env::var_os("LOONGAGENT_SERVER_BIN") {
            Some(path) => PathBuf::from(path),
            None => crate::self_exe()?,
        };
        let mut command = Command::new(&exe);
        // The child *is* this build, but `ps` should still name it the way a person
        // typed it, not `/proc/self/exe`.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            if let Ok(launched_as) = std::env::current_exe() {
                command.arg0(launched_as);
            }
        }
        // Windows: the server leads its own process group, which is how `interrupt()`
        // aims a console control event at it alone (`GenerateConsoleCtrlEvent` takes a
        // group id, and a `CTRL_C_EVENT` could not be limited to one group). Unix needs
        // nothing here — `kill` addresses a single pid directly.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        }
        // The subcommand comes first: flags before it would be read as the command.
        command.arg("server");
        // The session layer travels with the child: a profile file the caller named,
        // and the flags they typed. Everything else the child resolves itself from
        // the same layers, so the two cannot disagree about the configuration.
        if let Some(profile) = &args.profile {
            command.arg("--profile").arg(profile);
        }
        // The child resolves the same layers, so it would usually reach the same
        // answer on its own — but only for the profile's `mode`, not for the flag. A
        // `--local` on the command line exists in no file, so it has to be carried
        // across, or the interface would be local and its own server would not.
        if args.centered {
            command.arg("--centered");
        } else if args.local {
            command.arg("--local");
        }
        if let Some(model) = &args.model {
            command.arg("--model").arg(model);
        }
        if args.debug_model {
            command.arg("--debug-model");
        }
        if let Some(budget) = args.budget {
            command.arg("--budget").arg(budget.to_string());
        }
        if let Some(keep) = args.keep_newest {
            command.arg("--keep-newest").arg(keep.to_string());
        }
        if let Some(steps) = args.max_steps {
            command.arg("--max-steps").arg(steps.to_string());
        }
        // The private control channel: how `/yolo` reaches a turn that owns the
        // connection. A socketpair is made here; the read end is handed to the child as
        // descriptor 3, and the write end never leaves this process — so nothing the
        // agent runs (a shell tool, an MCP server) can reach it and turn the prompts off.
        // Windows has no descriptor inheritance; there the surface keeps the queued
        // behaviour, and `ARGV` below is not passed.
        #[cfg(unix)]
        let (_control_read, control_write) = {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;
            let (write, read) = std::os::unix::net::UnixStream::pair()
                .map_err(|e| format!("the control channel: {e}"))?;
            let read_fd = read.as_raw_fd();
            // Safety: this runs after fork and before exec, and `dup2` allocates nothing
            // and takes no lock.
            unsafe {
                command.pre_exec(move || {
                    if read_fd == 3 {
                        // Already the number the child expects. `dup2` onto itself does
                        // nothing on Linux, and the descriptor still carries `CLOEXEC`,
                        // which would close it at exec — so clear that flag instead.
                        let flags = libc::fcntl(3, libc::F_GETFD);
                        if flags < 0 || libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    } else if libc::dup2(read_fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            command.arg("--control-fd").arg("3");
            (read, write)
        };
        // A reverse session's manifest pair lives in its own run directory, and only the
        // server it starts should read it: the variable rides this one child
        // (docs/design/reverse.md §3). A plain session sets nothing, so it can never
        // pick up reverse tools, even while a reverse session runs in this project.
        if let Some(reverse_dir) = &args.reverse_dir {
            command.env(loong_mcp::REVERSE_DIR_ENV, reverse_dir);
        }
        // A reverse project's conversations live in a drawer of their own, so its picker
        // cannot offer the workspace's TUI conversations. Only this child gets it
        // ([sessions-lineage.md](../design/sessions-lineage.md) §1).
        if let Some(drawer) = &args.session_drawer {
            command.arg("--session-drawer").arg(drawer);
        }
        let mut child = command
            .arg("--stdio")
            .arg("--session")
            .arg(args.session_path())
            .arg("--cwd")
            .arg(&args.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if capture_notes {
                Stdio::piped()
            } else {
                Stdio::inherit()
            })
            .spawn()
            // A path that is gone is the failure worth naming: the error number alone
            // ("os error 2") leaves the person with nothing to do about it.
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => format!(
                    "spawning the local server from {}: {e} — that file is gone; \
                     restart loongagent",
                    exe.display()
                ),
                _ => format!("spawning the local server: {e}"),
            })?;
        let stdin = child.stdin.take().ok_or("no stdin on the server child")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("no stdout on the server child")?);
        let notes = if capture_notes {
            child.stderr.take().map(|stderr| {
                let (sender, receiver) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                });
                receiver
            })
        } else {
            None
        };
        // The closure the screen calls when `/yolo` must reach a running turn. Writing
        // to the pipe cannot fail silently in a way that matters: if it does, the turn
        // that owns the connection is already gone. The `permissions.relaxed` event is
        // the confirmation; the write only asks.
        #[cfg(unix)]
        let control_write = std::sync::Arc::new(control_write);
        #[cfg(unix)]
        let control: Option<Box<dyn Fn(PermissionMode)>> = {
            let write = std::sync::Arc::clone(&control_write);
            Some(Box::new(move |mode: PermissionMode| {
                use std::io::Write;
                let _ = (&*write).write_all(format!("mode {mode}\n").as_bytes());
            }))
        };
        #[cfg(not(unix))]
        let control: Option<Box<dyn Fn(PermissionMode)>> = None;
        // The steer, on the same descriptor: a message handed to a turn that already owns
        // the child's stdin. Its error is reported rather than swallowed — the screen
        // queues the words instead when the channel cannot take them, so nothing is lost.
        #[cfg(unix)]
        let steer: Option<Box<dyn Fn(&str) -> Result<(), String>>> = {
            let write = std::sync::Arc::clone(&control_write);
            Some(Box::new(move |text: &str| ask_steer(&write, text)))
        };
        #[cfg(not(unix))]
        let steer: Option<Box<dyn Fn(&str) -> Result<(), String>>> = None;
        Ok((
            Self {
                child,
                stdin,
                stdout,
                #[cfg(unix)]
                control: Some(control_write),
            },
            notes,
            control,
            steer,
        ))
    }
}

impl Transport for ChildTransport {
    /// Purpose: Write one complete JSON-RPC line to the child and flush it.
    /// Contract: `tui.rs` `Transport` impl, driven by `loong_tui::Client`.
    fn send(&mut self, line: &str) -> Result<(), String> {
        writeln!(self.stdin, "{line}").map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())
    }

    /// Purpose: Read one line back, or `None` when the child closed the pipe.
    /// Contract: `tui.rs` `Transport` impl, driven by `loong_tui::Client`.
    fn recv_line(&mut self) -> Result<Option<String>, String> {
        let mut buf = String::new();
        match self.stdout.read_line(&mut buf) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(buf.trim_end().to_string())),
            Err(e) => Err(e.to_string()),
        }
    }
}

impl Drop for ChildTransport {
    /// Purpose: Kill and reap the child so no server outlives the surface that spawned it.
    /// Contract: `tui.rs` `Drop` impl for the transport.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Purpose: Resolve settings, make sure a model exists, spawn the child and hand the client to `loong_tui_app::run`.
/// Serves: `loongagent` (the default surface), `loongagent tui` and `loongagent resume`.
/// Design: `docs/design/surfaces.md` §2 and §3.
/// Up: `main.rs`'s default and `tui` arms and `session.rs`'s `resume`; no other caller.
/// Down: `Args::{is_local, settings_with_pack, session_id}`, `ChildTransport::{spawn, pid}`, `Client::{attach, submit}` and `loong_tui_app::run`.
/// Verify: `cargo test -p loongagent --test tui_surface`.
/// The full-screen surface: the client here, the screen in `loong-tui-app`.
pub(crate) fn full_screen(args: Args) -> Result<(), String> {
    args.ensure_parent()?;
    // Settled first, because it decides whether a control plane is consulted at all.
    let local = args.is_local()?;
    // Resolved once here and reused by the gate below, so the configuration is read and
    // judged the same way twice rather than twice differently.
    let mut resolved_settings: Option<loong_config::Profile> = None;
    // Before the child exists, not after: the server resolves its models once, at
    // startup, so a key written later would not take effect until the next run — and
    // the run it was written for would look broken.
    //
    // Only when there is nothing to run. A configured install starts straight away;
    // adding a *second* provider is `loongagent local add`, so nobody has to sit through
    // a form they did not ask for every time they open a session.
    if local && args.model.is_none() {
        let (resolved, _) = args.settings_with_pack()?;
        configure_local(&resolved, false, None)?;
        resolved_settings = Some(resolved);
    }
    // A session with no model is a session that cannot answer anything, and its first few
    // minutes are spent discovering that. A local install is the one place the person can
    // do something about it, so it is the one place worth refusing — and the message names
    // the command rather than opening a screen that will fail.
    //
    // A *managed* install keeps the old behaviour on purpose: models arrive in a pack the
    // user cannot edit, so refusing would strand them with no interface and no way to fix
    // it. There the server runs an `UnconfiguredModel` that says so inside a working
    // session, which is what that type exists for.
    if local && args.model.is_none() && resolved_settings.is_none() {
        resolved_settings = Some(args.settings_with_pack()?.0);
    }
    if let Some(profile) = &resolved_settings {
        session_needs_a_model(&args, local, profile)?;
    }
    let (transport, notes, control, steer) = ChildTransport::spawn(&args, true)?;
    // Taken before the transport moves into the client: the interface needs the pid to
    // stop a turn, and the client is blocked on the transport while one runs.
    let server_pid = transport.pid();
    let mut client = Client::new(transport, args.session_id());
    let attached = match client.attach(&args.cwd.to_string_lossy(), "tui") {
        Ok(attached) => attached,
        Err(e) => {
            // The child's own explanation is the useful one (a corrupt log, a bad
            // profile); without this the user sees only "the connection closed".
            if let Some(notes) = &notes {
                let mut tail: Vec<String> = Vec::new();
                while let Ok(line) = notes.try_recv() {
                    tail.push(line);
                }
                for line in tail.iter().rev().take(5).rev() {
                    eprintln!("[server] {line}");
                }
            }
            return Err(e);
        }
    };
    // First run: ask here, in the terminal UI, rather than sending the user off to
    // discover a command. Doing it before the session starts is also why nothing has
    // to be reconfigured mid-session.
    //
    // Local mode never asks this. There is no control plane to name, and offering the
    // form anyway would be the one thing `--local` promises not to do.
    if !local && load_control()?.is_none() && args.model.is_none() {
        // In a pipe the form cannot be drawn: refuse first, in the same words the TUI
        // would use, rather than asking for three fields that cannot be seen.
        loong_tui_app::full_screen_needs_a_terminal()?;
        if let Some((url, public_key, token)) = loong_tui_app::setup_form()? {
            let file = ControlFile {
                url,
                public_key,
                token: if token.trim().is_empty() {
                    None
                } else {
                    Some(token)
                },
            };
            match connect(&file, false) {
                Ok((path, synced, pack)) => eprintln!(
                    "wrote {} — verified {} {} ({} profiles)",
                    path.display(),
                    synced.envelope.issuer,
                    synced.envelope.version,
                    pack.profiles.len()
                ),
                Err(e) => return Err(format!("not connected: {e}")),
            }
        }
    }

    // What a first run needs to see, inside the UI rather than on a stderr that the
    // alternate screen would overwrite: where this session lives, and whether a model
    // is configured at all.
    // The client resolves the same layers the server does, so it can tell the user
    // whether a model exists without asking the server about it.
    let (settings, pack) = args.settings_with_pack()?;
    // Started before the interface opens and finishing whenever it finishes: every model
    // is usable from the first frame, and the check marks fill in behind them.
    let health = spawn_model_health(&settings);
    if let Some(state) = &pack {
        eprintln!(
            "[control] {} {} — profile: {}",
            state.provenance.issuer,
            state.provenance.version,
            state.summary()
        );
    }
    let session_id = args.session_id();
    let mut intro = vec![session_intro(
        args.session_source,
        &session_id,
        attached.existing_events,
    )];
    if attached.existing_events > 0 {
        intro.push(format!(
            "resuming {} events from that session",
            attached.existing_events
        ));
    }
    match cached_pack_state(&args) {
        // In local mode there is no pack to consult, and consulting one anyway would
        // be the dependency `--local` exists to remove — so `cached_pack_state` is not
        // called at all, rather than being called and expected to return nothing.
        _ if local => intro.push(match settings.models.len() {
            0 => "本地模式：还没有配置模型 — 粘贴一个 API key 即可开始（loongagent models add）"
                .to_string(),
            n => format!("本地模式：{n} 个模型已配置（不连接控制平面）"),
        }),
        Ok(Some(state)) => intro.push(format!("profile: {}", state.summary())),
        Ok(None) if args.model.is_none() => intro.push(
            "not connected to a control plane — run `loongagent setup` with the address your \
             firm gave you (or pass --model demo-write to try the loop with no model)"
                .to_string(),
        ),
        Ok(None) => {}
        Err(e) => intro.push(format!("control plane: {e}")),
    }
    // Local mode's models are `local.toml`'s `[[models]]`, so a reorder can go back to
    // the source: the next session reads the new order, and the first block (the model
    // in hand) becomes its default. A managed profile or a profile named with
    // `--profile` is not this run's file to rewrite, so the order stays on the bar.
    let save_order: Option<Box<dyn Fn(&[String]) -> Result<(), String>>> =
        if local && args.profile.is_none() {
            let path = loong_config::local_profile_path();
            Some(Box::new(move |names: &[String]| {
                crate::local::reorder_local_models(&path, names)
            }))
        } else {
            None
        };
    let path = args.session_path();
    let closed = loong_tui_app::run(
        client,
        attached.session_id,
        attached.schema_version,
        history_path(&path),
        save_order,
        notes,
        intro,
        Some(Box::new(move || loong_tui::interrupt(server_pid))),
        control,
        steer,
        health,
    );
    // Leaving the interface — by `/exit`, ctrl-c, or an error — says where the session
    // went, so the way out is not a dead end. It is the session the screen ended on:
    // `/new` moves it, and printing `session_id` here would offer to resume the log the
    // person just left.
    println!("session {}", closed.session);
    println!("reopen:  loongagent resume {}", closed.session);
    closed.outcome
}

/// Purpose: Write the control channel's own line for one YOLO flip — the line the server reads
/// (`crates/server/src/lib.rs`, `the_control_channel_leaves_a_permissions_request_for_the_kernel`).
///
/// Serves: `ChildTransport::permission_channel`, so the web page and the screen say the same
/// words down the same private descriptor (ADR-0019).
/// Design: `docs/design/web-surface.md` §4.
/// Up: `permission_channel`'s closure.
/// Down: the write end of the socketpair the spawning process kept.
/// Verify: `cargo test -p loongagent --bin loongagent a_mode_flip`.
/// Contract: `Err` means the child and its channel are gone; the caller falls back to the
/// request that waits for the turn.
#[cfg(unix)]
fn ask_mode(
    write: &std::os::unix::net::UnixStream,
    mode: loong_schema::PermissionMode,
) -> Result<(), String> {
    use std::io::Write;
    let line = format!("mode {mode}\n");
    // A `&UnixStream` is itself a `Write`, which keeps the channel shared by reference.
    let mut sink = write;
    sink.write_all(line.as_bytes())
        .map_err(|e| format!("the control channel: {e}"))
}

/// Purpose: Write the control channel's own line for one steer — the line the server reads
/// (`crates/server/src/lib.rs`, `the_control_channel_leaves_a_steer_for_the_kernel`).
///
/// Serves: the `steer` closure `run` hands the screen, so `alt+enter` reaches a turn that
/// owns the child's stdin.
/// Design: `docs/design/surfaces.md` §3; `docs/design/sessions-lineage.md` §5.
/// Up: the closure built in `ChildTransport::spawn`.
/// Down: the write end of the socketpair the spawning process kept.
/// Verify: `cargo test -p loongagent --bin loongagent a_steer`.
/// Contract: `Err` means the child and its channel are gone; the caller queues the words
/// instead of dropping them.
#[cfg(unix)]
fn ask_steer(write: &std::os::unix::net::UnixStream, text: &str) -> Result<(), String> {
    use std::io::Write;
    // The payload is a JSON string, not the raw text: the channel is one line per
    // message, and a message may have more than one line. A tab, a quote or a newline
    // would otherwise end the message early or split it in two.
    let quoted = serde_json::to_string(text).map_err(|e| format!("the steer: {e}"))?;
    let line = format!("steer {quoted}\n");
    let mut sink = write;
    sink.write_all(line.as_bytes())
        .map_err(|e| format!("the control channel: {e}"))
}

#[cfg(all(test, unix))]
mod mode_tests {
    use super::*;
    use std::io::Read;

    /// Purpose: prove the web surface's steer channel writes the exact line the server reads.
    #[test]
    fn steer_channel_writes_the_steer_line_the_server_reads() {
        use std::io::BufReader;
        use std::process::{ChildStdin, ChildStdout, Command, Stdio};
        let mut child = Command::new("sleep")
            .arg("5")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin: ChildStdin = child.stdin.take().unwrap();
        let stdout: ChildStdout = child.stdout.take().unwrap();
        let (write, read) = std::os::unix::net::UnixStream::pair().unwrap();
        let transport = ChildTransport {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            control: Some(std::sync::Arc::new(write)),
        };
        let steer = transport
            .steer_channel()
            .expect("a child with a control channel has a steer channel");
        steer("再分两批，先给结论\n第二行").unwrap();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
        assert_eq!(
            line,
            format!(
                "steer {}\n",
                serde_json::to_string("再分两批，先给结论\n第二行").unwrap()
            )
        );
    }

    /// Purpose: prove the CLI writes the exact bytes the server's reader expects.
    #[test]
    fn a_mode_flip_writes_the_lines_the_server_reads() {
        let (write, mut read) = std::os::unix::net::UnixStream::pair().unwrap();
        for mode in [
            loong_schema::PermissionMode::God,
            loong_schema::PermissionMode::Yolo,
            loong_schema::PermissionMode::Ask,
        ] {
            ask_mode(&write, mode).unwrap();
        }
        let wanted = b"mode god\nmode yolo\nmode ask\n";
        let mut heard = Vec::new();
        let mut buf = [0u8; 32];
        while heard.len() < wanted.len() {
            let n = read.read(&mut buf).unwrap();
            assert!(n > 0, "the channel closed before the flip was written");
            heard.extend_from_slice(&buf[..n]);
        }
        assert_eq!(heard, wanted);
    }

    /// Purpose: prove a steer is written as the one JSON-quoted line the server reads, newline and all.
    #[test]
    fn a_steer_writes_one_line_the_server_can_decode() {
        let (write, mut read) = std::os::unix::net::UnixStream::pair().unwrap();
        ask_steer(&write, "first line\nsecond \"line\"").unwrap();
        let mut heard = Vec::new();
        let mut buf = [0u8; 256];
        while !heard.contains(&b'\n') {
            let n = read.read(&mut buf).unwrap();
            assert!(n > 0, "the channel closed before the steer was written");
            heard.extend_from_slice(&buf[..n]);
        }
        let line = String::from_utf8(heard).unwrap();
        assert_eq!(
            line.matches('\n').count(),
            1,
            "one line, one message: {line:?}"
        );
        let payload = line.trim_end().strip_prefix("steer ").unwrap();
        let text: String = serde_json::from_str(payload).unwrap();
        assert_eq!(text, "first line\nsecond \"line\"");
    }
}

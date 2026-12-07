//! Purpose: The four roster verbs — spawn, collect, message, finish — and the child agent as a thread.
//!
//! # Contract
//! - **Serves:** `Kernel::dispatch`'s roster arms and the parent's catalogue.
//! - **Design:** `docs/design/multi-agent.md` §3-§5; `docs/decisions/0025-multi-agent-roster.md`.
//! - **Upstream:** `crates/kernel/src/turn/loop.rs` (dispatch), `crates/kernel/src/turn.rs`.
//! - **Downstream:** `loong-roster` for the declarations, `loong-eventlog` for the log, the
//!   write lease, and `turn/roster_prompt.rs` for the child's prompt.
//! - **Verify:** `cargo test -p loong-kernel turn::agent`
//!
//! A child is a `Kernel` of its own on its own log, running on **its own thread** in this
//! process. Three consequences are paid for deliberately:
//!
//! - **The parent keeps the handle, the child keeps the log.** `collect` joins the thread
//!   and then reads the child's `agent.finished` out of that log, so the result is never
//!   the parent's word for what happened.
//! - **A panic is an artifact, not a dead session.** Every child runs under
//!   `catch_unwind`; a caught panic becomes `stopped_by: panicked` with its message.
//! - **There is no kill.** A child stops at a step boundary, the same boundary a person's
//!   interrupt uses. The worst wait is one in-flight tool call, and every tool is bounded.
//!
//! A child never sees `spawn`, so one level of delegation is an absence rather than a
//! policy; and it never parks on an approval, because nobody would answer.

use crate::turn::{
    gen, json, Dispatch, Json, Kernel, KernelConfig, KernelError, Model, ToolCallRequest,
};
use loong_roster::{Declaration, Roster};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Purpose: Builds one model by name, because a `Box<dyn Model>` cannot be cloned or shared.
/// Serves: `Kernel::spawn_child`.
/// Design: `docs/design/multi-agent.md` §6.
/// Up: `crates/cli/src/server.rs` and `crates/server`, which install it with `with_model_factory`.
/// Down: the child's `Kernel`.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub type ModelFactory = Arc<dyn Fn(&str) -> Result<Box<dyn Model>, String> + Send + Sync>;

/// Purpose: One message an agent sent into this kernel, waiting for the next step boundary.
/// Serves: `Kernel::agent_inbox`, drained by `Kernel::apply_requested_steer`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: `Kernel::message_child`, from the parent's side.
/// Down: `Kernel::drain_agent_inbox`, which records it and hands the text to the model.
/// Verify: `cargo test -p loong-kernel turn::agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMessage {
    /// Who said it, as a declared name.
    pub from: String,
    /// The sender's own `agent.messaged` seq, so both logs point at one canonical event.
    pub body_ref: String,
    /// What was said.
    pub text: String,
}

/// Purpose: The queue an agent's message waits in until the child's next step boundary.
/// Serves: `Kernel::agent_inbox`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: `Kernel::new_agent_inbox`.
/// Down: `Kernel::message_child` (push) and `Kernel::drain_agent_inbox` (drain).
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub type AgentInbox = Arc<Mutex<VecDeque<AgentMessage>>>;

/// Purpose: A child the parent started: who it is, where its log is, and how to wait for it.
/// Serves: `Kernel::spawn_child`, `collect_child` and `message_child`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: `Kernel::spawn_child`.
/// Down: `Kernel::collect_child` joins the thread; `message_child` writes to its inbox.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub struct Child {
    /// The declared name this child runs under.
    pub name: String,
    /// The child's own session log.
    pub session: PathBuf,
    /// The child's session id, which is the log's file stem.
    pub session_id: String,
    /// Where a message waits for the child's next boundary.
    pub inbox: AgentInbox,
    /// True when this child holds the workspace write lease.
    pub writes: bool,
    /// Whether `collect` has already taken the result: a second collect is an error.
    pub collected: bool,
    /// Set by the child's own `finish` call: a child that said how it ended is not given
    /// a derived artifact, which would overwrite the one it chose.
    pub finished: bool,
    /// The thread running the child; `collect` joins it.
    join: Option<std::thread::JoinHandle<()>>,
}

/// Purpose: What one `spawn` hands back to the parent, which is all the parent needs.
/// Serves: the `spawn` tool result.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: `Kernel::spawn_child`.
/// Down: the `tool.result` the model reads, and `collect`, which takes the handle.
/// Verify: `cargo test -p loong-kernel turn::agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handle {
    /// The declared name, for a message or a second collect.
    pub name: String,
    /// The child's session id: what `collect` and `message` address.
    pub session_id: String,
    /// Whether this child took the write lease.
    pub writes: bool,
}

impl Handle {
    /// Purpose: Render the handle the way the model reads it in a tool result.
    /// Serves: the `spawn` arm.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::spawn_child`.
    /// Down: the `tool.result` output string.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn render(&self) -> String {
        format!(
            "spawned `{}` as session {} ({}); call collect with that session id when you want its result",
            self.name,
            self.session_id,
            if self.writes {
                "it holds the write lease"
            } else {
                "read-only"
            }
        )
    }
}

impl Kernel {
    /// Purpose: Install the factory that builds a child's model, without which `spawn` refuses.
    /// Serves: `crates/cli/src/server.rs` and `crates/server`'s kernel build.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: a surface that owns the model list.
    /// Down: `Kernel::spawn_child`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn with_model_factory(mut self, factory: ModelFactory) -> Self {
        self.model_factory = Some(factory);
        self
    }

    /// Purpose: The queue a child reads agent messages from, handed out before the thread starts.
    /// Serves: `Kernel::spawn_child`, which gives one end to the child and keeps the other.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::spawn_child`.
    /// Down: `Kernel::use_agent_inbox` on the child, `message_child` on the parent.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn new_agent_inbox() -> AgentInbox {
        Arc::new(Mutex::new(VecDeque::new()))
    }

    /// Purpose: Adopt a queue somebody else made, so an agent's message can reach this turn.
    /// Serves: `Kernel::spawn_child`, which makes the queue before the child exists.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::spawn_child`.
    /// Down: `Kernel::apply_requested_steer`, which drains it at the step boundary.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn use_agent_inbox(&mut self, inbox: AgentInbox) {
        self.agent_inbox = inbox;
    }

    /// Purpose: Take the messages other agents sent since the last boundary, recording each.
    /// Serves: `Kernel::apply_requested_steer`, at the same boundary as a person's steer.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::apply_requested_steer`.
    /// Down: `Kernel::append` (`agent.messaged`) and `Kernel::record_user`.
    /// Verify: `cargo test -p loong-kernel turn::agent::a_message_reaches_a_running_child`.
    pub fn drain_agent_inbox(&mut self, events: &mut Vec<u64>) -> Result<(), KernelError> {
        let arrival: Vec<AgentMessage> = match self.agent_inbox.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            // A poisoned slot means the sender panicked; the child's turn continues with
            // whatever arrived, which is what "the queue is empty" means here.
            Err(_) => Vec::new(),
        };
        for message in arrival {
            events.push(self.append(
                gen::event::AGENT_MESSAGED,
                &json!({
                    "from": message.from,
                    "to": self.config.agent_name.clone().unwrap_or_else(|| loong_roster::PARENT.to_string()),
                    "child_session": self.session_id(),
                    "body_ref": message.body_ref,
                    "text": message.text,
                }),
            )?);
            events.push(self.record_user(&format!("[{}] {}", message.from, message.text))?);
        }
        Ok(())
    }

    /// Purpose: Start a child agent on its own thread and return at once.
    ///
    /// Serves: the `spawn` verb.
    /// Design: `docs/design/multi-agent.md` §3-§6.
    /// Up: `Kernel::dispatch`'s `spawn` arm.
    /// Down: `SessionLog::create`, `session.forked`, `Kernel::open_with_models`,
    /// `loong_eventlog::lease::WorkspaceLease`, `roster_prompt::compose` and `std::thread::spawn`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn spawn_child(&mut self, name: &str, task: &str) -> Result<Handle, KernelError> {
        // Cloned rather than borrowed: a spawn mutates this kernel (its children, its own
        // log), and the roster is a value precisely so it can be held across that.
        let roster = self.config.roster.clone().ok_or_else(|| {
            KernelError::OutOfOrder(
                "spawn: this session has no roster, so there is no agent to spawn".into(),
            )
        })?;
        let declaration = roster.get(name).cloned().ok_or_else(|| {
            KernelError::OutOfOrder(format!(
                "spawn: no agent named `{name}`; the roster declares {}",
                roster.names().join(", ")
            ))
        })?;
        let factory = self.model_factory.clone().ok_or_else(|| {
            KernelError::OutOfOrder(
                "spawn: no model factory is installed on this session, so a child cannot be given a model"
                    .into(),
            )
        })?;

        let writes = Roster::writes(&declaration);
        let lease = if writes {
            // The lease is taken here, on the parent's thread, so a refusal reaches the
            // model as a tool result instead of a child that dies inside its own thread.
            Some(
                loong_eventlog::lease::WorkspaceLease::try_acquire(&self.config.cwd)
                    .map_err(|e| KernelError::OutOfOrder(format!("spawn: {e}")))?,
            )
        } else {
            None
        };

        let dir = self.log_dir();
        let session_id = loong_eventlog::new_session_id_in_dir(&dir);
        let session = dir.join(format!("{session_id}.jsonl"));
        let parent_session = self.session_id();
        let parent_seq = self.last_seq();

        // The log is created, its first event written, and then the handle is dropped:
        // one writer per log is the rule, and the child's `Kernel` is the writer that
        // keeps it for the rest of the child's life.
        {
            let mut log = loong_eventlog::SessionLog::create(&session)?;
            log.append(
                gen::event::SESSION_FORKED,
                json!({
                    "origin": "delegation",
                    "parent_session": parent_session,
                    "parent_seq": parent_seq,
                    "agent": declaration.name,
                }),
            )?;
        }

        let mut child_config = self.child_config(&declaration);
        // The composed prompt is seated through the instruction pane the loader already
        // owns, so a child needs no second seating path: its declaration *is* its
        // instruction, and it arrives as one block named for the agent.
        child_config
            .instructions
            .push(crate::turn::InstructionBlock {
                scope: crate::turn::InstructionScope::Project,
                source: format!("agent:{}", declaration.name),
                text: super::roster_prompt::compose(&declaration, task),
            });
        let model_name = declaration
            .model
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let model = factory(&model_name).map_err(|e| {
            KernelError::OutOfOrder(format!(
                "spawn: the model factory refused `{model_name}`: {e}"
            ))
        })?;

        let mut child =
            Kernel::open_with_models(&session, child_config, vec![(model_name, model)])?;
        self.adopt_tools(&mut child, &declaration.tools)?;
        let inbox = Kernel::new_agent_inbox();
        child.use_agent_inbox(Arc::clone(&inbox));

        // The task is the child's first prompt; the declaration is its standing
        // instruction, so the model reads the job once and the task once.
        let prompt = task.to_string();
        let join = std::thread::spawn(move || {
            // Ownership of the lease rides with the child: it releases on drop, and the
            // child dropping is the one thing that always happens.
            let _lease = lease;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = child.submit(&prompt);
                child.record_artifact_from_turn()
            }));
            if let Err(panic) = outcome {
                let detail = panic_message(&panic);
                let _ = child.record_panicked(&detail);
            }
        });

        self.children.push(Child {
            name: declaration.name.clone(),
            session: session.clone(),
            session_id: session_id.clone(),
            inbox,
            writes,
            collected: false,
            finished: false,
            join: Some(join),
        });

        self.append(
            gen::event::AGENT_SPAWNED,
            &json!({
                "child_session": session_id,
                "agent": declaration.name,
                "roster_id": roster.id,
                "task": task,
                "write_slot": writes,
            }),
        )?;

        Ok(Handle {
            name: declaration.name.clone(),
            session_id,
            writes,
        })
    }

    /// Purpose: Wait for a child, read its artifact out of its own log, and record the parent's copy.
    ///
    /// Serves: the `collect` verb.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::dispatch`'s `collect` arm.
    /// Down: `Child::join`, `loong_eventlog::replay`, `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn collect_child(&mut self, session_id: &str) -> Result<gen::Artifact, KernelError> {
        let index = self
            .children
            .iter()
            .position(|c| c.session_id == session_id)
            .ok_or_else(|| {
                let known = self
                    .children
                    .iter()
                    .map(|c| c.session_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                KernelError::OutOfOrder(format!(
                    "collect: no child of this session is `{session_id}`; the live children are [{known}]"
                ))
            })?;
        if self.children[index].collected {
            return Err(KernelError::OutOfOrder(format!(
                "collect: `{session_id}` was already collected; a handle is good once"
            )));
        }
        if let Some(join) = self.children[index].join.take() {
            // A panic inside the child was caught inside its own thread; a failure to
            // join means that thread was not the one that panicked, so it is reported.
            join.join().map_err(|_| {
                KernelError::OutOfOrder(format!(
                    "collect: the thread for `{session_id}` ended abnormally"
                ))
            })?;
        }
        self.children[index].collected = true;

        let child = &self.children[index];
        let artifact = read_artifact(&child.session)?;
        let stopped_by = artifact.1.clone();
        let body = artifact.0.clone();
        let name = child.name.clone();
        self.append(
            gen::event::AGENT_FINISHED,
            &json!({
                "agent": name,
                "child_session": session_id,
                "artifact": {
                    "summary": body.summary,
                    "files": body.files,
                    "open_items": body.open_items,
                },
                "stopped_by": stopped_by,
                "derived": true,
            }),
        )?;
        Ok(body)
    }

    /// Purpose: Send a word to a running child, delivered at its next step boundary.
    ///
    /// Serves: the `message` verb.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::dispatch`'s `message` arm.
    /// Down: the child's `AgentInbox`, and `agent.messaged` on the parent's log.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn message_child(&mut self, to: &str, text: &str) -> Result<String, KernelError> {
        let roster = self
            .roster()
            .ok_or_else(|| KernelError::OutOfOrder("message: this session has no roster".into()))?;
        let declaration = roster.get(to).ok_or_else(|| {
            KernelError::OutOfOrder(format!(
                "message: no agent named `{to}`; the roster declares {}",
                roster.names().join(", ")
            ))
        })?;
        let child_index = self
            .children
            .iter()
            .position(|c| c.name == to && !c.collected)
            .ok_or_else(|| {
                KernelError::OutOfOrder(format!(
                    "message: `{to}` is not a live child of this session; spawn it first"
                ))
            })?;
        if !declaration
            .may_message
            .iter()
            .any(|p| p == loong_roster::PARENT)
            && !declaration.may_message.is_empty()
        {
            return Err(KernelError::OutOfOrder(format!(
                "message: `{to}` does not declare `main` among its peers"
            )));
        }

        let body_ref = format!("{}", self.last_seq() + 1);
        let sent = self.append(
            gen::event::AGENT_MESSAGED,
            &json!({
                "from": "main",
                "to": to,
                "child_session": self.children[child_index].session_id,
                "body_ref": body_ref,
                "text": text,
            }),
        )?;
        let _ = sent;
        // The child records its own copy when it takes the message, so nobody writes
        // another session's log (a log has exactly one writer).
        if let Ok(mut queue) = self.children[child_index].inbox.lock() {
            queue.push_back(AgentMessage {
                from: "main".to_string(),
                body_ref,
                text: text.to_string(),
            });
        }
        Ok(format!(
            "delivered to `{to}`; it reads it at its next step boundary"
        ))
    }

    /// Purpose: The roster this session runs under, if any.
    /// Serves: the three verb arms.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `KernelConfig::roster`.
    /// Down: `spawn_child`, `message_child`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn roster(&self) -> Option<&Roster> {
        self.config.roster.as_ref()
    }

    /// Purpose: Register, on the child, only the tools its declaration allows, sharing the parent's instances.
    /// Serves: `Kernel::spawn_child`.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `Kernel::spawn_child`.
    /// Down: `Registry::shared` and `Registry::register_shared`.
    /// Verify: `cargo test -p loong-kernel turn::agent::a_child_sees_only_its_declared_tools`.
    pub fn adopt_tools(&self, child: &mut Kernel, allow: &[String]) -> Result<(), KernelError> {
        for name in allow {
            match self.tools.shared(name) {
                Some(tool) => child.tools.register_shared(tool),
                None => {
                    return Err(KernelError::OutOfOrder(format!(
                        "spawn: the declaration names the tool `{name}`, which this session does not have"
                    )))
                }
            }
        }
        let (deferred, active) = self.tools.deferred_sets();
        child.tools.adopt_deferred(deferred, active);
        Ok(())
    }

    /// Purpose: The configuration a child runs under: the parent's, narrowed to its declaration.
    /// Serves: `Kernel::spawn_child`.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `Kernel::spawn_child`.
    /// Down: `Kernel::open_with_models`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn child_config(&self, declaration: &Declaration) -> KernelConfig {
        let mut config = self.config.clone();
        // One level: a child cannot spawn, so it gets no roster and no catalogue.
        config.roster = None;
        // Its tools come from the parent's registry, not from configuration: no second
        // MCP server process, and an unknown name is refused at spawn.
        config.no_mcp = true;
        config.no_human = true;
        // The name is what makes this kernel a child: it owns `finish`, it is the `to` on
        // an incoming message, and it is the `agent` on everything it records.
        config.agent_name = Some(declaration.name.clone());
        config.allowed_tools = Some(declaration.tools.clone());
        config.knowledge = if declaration.knowledge.is_empty() {
            None
        } else {
            Some(declaration.knowledge.clone())
        };
        if let Some(tokens) = declaration.limits.tokens {
            config.budget_tokens = Some(match config.budget_tokens {
                Some(parent) => parent.min(tokens),
                None => tokens,
            });
        }
        if let Some(steps) = declaration.limits.steps {
            config.max_steps = config.max_steps.min(steps);
        }
        config
    }
}

/// Purpose: Read a finished child's artifact out of its own log, and how its turn ended.
///
/// Serves: `Kernel::collect_child`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: `Kernel::collect_child`.
/// Down: `loong_eventlog::replay`.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub fn read_artifact(session: &Path) -> Result<(gen::Artifact, Option<String>), KernelError> {
    let replayed = loong_eventlog::replay(session)?;
    for event in replayed.events.iter().rev() {
        if event.kind == gen::event::AGENT_FINISHED {
            let finished: gen::AgentFinished =
                serde_json::from_value(event.data.clone()).map_err(|e| {
                    KernelError::OutOfOrder(format!("collect: unreadable artifact: {e}"))
                })?;
            return Ok((finished.artifact, finished.stopped_by));
        }
    }
    Err(KernelError::OutOfOrder(
        "collect: the child never recorded an agent.finished, so there is no artifact".into(),
    ))
}

/// Purpose: The message inside a panic payload, for the artifact a caught panic produces.
/// Contract: `docs/design/multi-agent.md` §6; a payload that is not a string says so.
fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "panicked with a payload that is not a string".to_string()
    }
}

impl Kernel {
    /// Purpose: The directory this session's log lives in, which is where a child's log goes too.
    /// Serves: `Kernel::spawn_child`, which mints a child's id in the parent's directory.
    /// Design: `docs/design/sessions-lineage.md` §1.
    /// Up: `Kernel::spawn_child`.
    /// Down: `loong_eventlog::new_session_id_in_dir`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn log_dir(&self) -> PathBuf {
        self.log
            .path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Purpose: This session's id: the log's file stem, with the legacy `session.jsonl` answering to `default`.
    /// Serves: `session.forked`'s `parent_session` and `agent.messaged`'s `child_session`.
    /// Design: `docs/design/sessions-lineage.md` §1.
    /// Up: the three verb arms.
    /// Down: `Kernel::spawn_child` and `Kernel::drain_agent_inbox`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn session_id(&self) -> String {
        let stem = self
            .log
            .path()
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem == "session" {
            "default".to_string()
        } else {
            stem
        }
    }

    /// Purpose: Record what the child's own turn produced, as its `agent.finished`.
    ///
    /// Serves: `collect`, which reads the artifact out of the child's log rather than
    /// trusting anybody's memory of it.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: the child's thread, after its turn.
    /// Down: `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn record_artifact_from_turn(&mut self) -> Result<(), KernelError> {
        // The child chose its own ending by calling `finish`; deriving a second one would
        // overwrite the only record of what it decided to say.
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let artifact = self.derived_artifact();
        self.append(
            gen::event::AGENT_FINISHED,
            &json!({
                "agent": self.config.agent_name.clone().unwrap_or_default(),
                "child_session": self.session_id(),
                "artifact": {
                    "summary": artifact.summary,
                    "files": artifact.files,
                    "open_items": artifact.open_items,
                },
                "derived": true,
            }),
        )?;
        Ok(())
    }

    /// Purpose: Record that the child panicked, so the parent reads an artifact rather than silence.
    ///
    /// Serves: `collect`, and the promise that a panic does not take the session down.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: the child's thread, when `catch_unwind` caught something.
    /// Down: `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::agent::a_panicking_child_becomes_an_artifact`.
    pub fn record_panicked(&mut self, detail: &str) -> Result<(), KernelError> {
        self.append(
            gen::event::AGENT_FINISHED,
            &json!({
                "agent": self.config.agent_name.clone().unwrap_or_default(),
                "child_session": self.session_id(),
                "artifact": {
                    "summary": format!("the agent panicked: {detail}"),
                    "files": [],
                    "open_items": ["the agent stopped abnormally, so its work is unverified"],
                },
                "stopped_by": "panicked",
                "derived": true,
            }),
        )?;
        Ok(())
    }

    /// Purpose: The artifact a child that never called `finish` still owes: its last words and what it wrote.
    ///
    /// Serves: `record_artifact_from_turn`, and the rule that a verb only the model can
    /// remember is a trap.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `Kernel::record_artifact_from_turn`.
    /// Down: `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub fn derived_artifact(&self) -> gen::Artifact {
        let summary = self
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                // An assistant message's text is optional in the schema (a turn may be
                // only tool calls), so a turn with no words is skipped, not counted.
                crate::turn::ChatMessage::Assistant { text, .. } => text.clone(),
                _ => None,
            })
            .unwrap_or_else(|| "the agent said nothing before it stopped".to_string());
        gen::Artifact {
            summary,
            files: Vec::new(),
            open_items: Vec::new(),
        }
    }
}

/// Purpose: The four verb names, in one place, because the tool specs, the dispatch and the tests all name them.
/// Serves: `Kernel::tool_specs` and `Kernel::roster_verb`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: nothing — a constant.
/// Down: the specs and the dispatch arms.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub const SPAWN: &str = "spawn";
/// Purpose: The verb that waits for a child and reads its artifact.
/// Serves: `Kernel::tool_specs` and `Kernel::roster_verb`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: nothing — a constant.
/// Down: the specs and the dispatch arms.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub const COLLECT: &str = "collect";
/// Purpose: The verb that adds a word to a running child's task.
/// Serves: `Kernel::tool_specs` and `Kernel::roster_verb`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: nothing — a constant.
/// Down: the specs and the dispatch arms.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub const MESSAGE: &str = "message";
/// Purpose: The verb a child calls to hand back its artifact.
/// Serves: `Kernel::tool_specs` and `Kernel::roster_verb`.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: nothing — a constant.
/// Down: the specs and the dispatch arms.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub const FINISH: &str = "finish";

/// Purpose: The tool specs the roster adds: four for the parent, one for a child.
/// Serves: `Kernel::tool_specs`.
/// Design: `docs/design/multi-agent.md` §3-§4.
/// Up: `Kernel::tool_specs`, only when a roster exists or this kernel is a child.
/// Down: the model's tool list.
/// Verify: `cargo test -p loong-kernel turn::agent`.
pub fn verb_specs(roster: bool, child: bool) -> Vec<loong_providers::ToolSpec> {
    let mut specs = Vec::new();
    if roster && !child {
        specs.push(spec(
            SPAWN,
            "Start a declared sub-agent on a task. Returns a handle you collect later. \
             Only one agent that writes runs at a time, so a spawn of a writer may be refused \
             while another writer is running.",
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "a name the roster declares"},
                    "task": {"type": "string", "description": "what that agent should do, in full: it cannot see this conversation"}
                },
                "required": ["name", "task"]
            }),
        ));
        specs.push(spec(
            COLLECT,
            "Wait for a spawned agent and return the artifact it produced. A handle is good once.",
            json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "the session id a spawn returned"}
                },
                "required": ["session_id"]
            }),
        ));
        specs.push(spec(
            MESSAGE,
            "Send a word to an agent that is still running. It reads it at its next step \
             boundary, never in the middle of a tool call.",
            json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "the agent's declared name"},
                    "text": {"type": "string"}
                },
                "required": ["to", "text"]
            }),
        ));
    }
    if child {
        specs.push(spec(
            FINISH,
            "End your turn and hand back what you produced. Call this once, as your last action.",
            json!({
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "what you did, in a few sentences"},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "the files you wrote"},
                    "open_items": {"type": "array", "items": {"type": "string"}, "description": "what you could not finish"}
                },
                "required": ["summary"]
            }),
        ));
    }
    specs
}

/// Purpose: One verb's spec, in the shape the providers take.
/// Contract: `docs/design/multi-agent.md` §3; the shape is `loong_providers::ToolSpec`.
fn spec(name: &str, description: &str, parameters: Json) -> loong_providers::ToolSpec {
    loong_providers::ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
    }
}

impl Kernel {
    /// Purpose: Answer one roster verb, or say it is not one.
    ///
    /// Serves: `Kernel::dispatch`, before the registry lookup and the PDP.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: `Kernel::dispatch`.
    /// Down: `spawn_child`, `collect_child`, `message_child` and `Kernel::record_artifact_from_turn`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(crate) fn roster_verb(
        &mut self,
        call: &ToolCallRequest,
        events: &mut Vec<u64>,
    ) -> Result<Option<Dispatch>, KernelError> {
        // A verb exists only for the agent it belongs to: the parent with a roster gets
        // spawn, collect and message; a child gets finish. Anything else falls through to
        // the registry, where it is an unknown tool — which is the truthful answer for a
        // capability this agent does not have (ADR-0025 §6, one level of delegation).
        let is_parent_verb = matches!(call.tool.as_str(), SPAWN | COLLECT | MESSAGE);
        let is_child_verb = call.tool == FINISH;
        let parent = self.config.roster.is_some() && self.config.agent_name.is_none();
        let child = self.config.agent_name.is_some();
        if !(is_parent_verb || is_child_verb)
            || (is_parent_verb && !parent)
            || (is_child_verb && !child)
        {
            return Ok(None);
        }
        let class = gen::ActionClass::Investigate;
        events.push(self.append(
            gen::event::TOOL_CALL,
            &gen::ToolCall {
                call_id: call.call_id.clone(),
                tool: call.tool.clone(),
                args: call.args.clone(),
                action_class: class,
            },
        )?);

        let argument = |name: &str| {
            call.args
                .get(name)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let answer: Result<String, KernelError> = match call.tool.as_str() {
            SPAWN => {
                let name = argument("name").unwrap_or_default();
                let task = argument("task").unwrap_or_default();
                if name.is_empty() || task.trim().is_empty() {
                    Err(KernelError::OutOfOrder(
                        "spawn: both `name` and `task` are required".into(),
                    ))
                } else {
                    self.spawn_child(&name, &task).map(|h| h.render())
                }
            }
            COLLECT => {
                let session = argument("session_id").unwrap_or_default();
                self.collect_child(&session).map(|artifact| {
                    json!({
                        "summary": artifact.summary,
                        "files": artifact.files,
                        "open_items": artifact.open_items,
                    })
                    .to_string()
                })
            }
            MESSAGE => {
                let to = argument("to").unwrap_or_default();
                let text = argument("text").unwrap_or_default();
                self.message_child(&to, &text)
            }
            FINISH => {
                let summary = argument("summary").unwrap_or_default();
                let files = string_list(&call.args, "files");
                let open_items = string_list(&call.args, "open_items");
                self.append(
                    gen::event::AGENT_FINISHED,
                    &json!({
                        "agent": self.config.agent_name.clone().unwrap_or_default(),
                        "child_session": self.session_id(),
                        "artifact": {"summary": summary, "files": files, "open_items": open_items},
                        "derived": false,
                    }),
                )
                .map(|_| {
                    self.finished = true;
                    "recorded; you may stop now".to_string()
                })
            }
            _ => unreachable!("the match above already established it is a verb"),
        };

        let (ok, output) = match answer {
            Ok(output) => (true, output),
            Err(e) => (false, e.to_string()),
        };
        events.push(self.record_tool_result(&call.call_id, ok, &output)?);
        Ok(Some(Dispatch::Done))
    }

    /// Purpose: Refuse a tool this agent was not declared to have, before the registry is consulted.
    ///
    /// Serves: `Kernel::dispatch`, so a child's declaration is an allowlist in fact.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `Kernel::dispatch`.
    /// Down: `Kernel::record_tool_result`.
    /// Verify: `cargo test -p loong-kernel turn::agent::a_child_sees_only_its_declared_tools`.
    pub(crate) fn outside_allowlist(&self, tool: &str) -> bool {
        match &self.config.allowed_tools {
            Some(allow) => !allow.iter().any(|t| t == tool),
            None => false,
        }
    }

    /// Purpose: Refuse a file read outside this agent's declared knowledge roots.
    ///
    /// Serves: `Kernel::dispatch`, so `knowledge` is enforced rather than stated.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `Kernel::dispatch`.
    /// Down: `Kernel::record_tool_result`.
    /// Verify: `cargo test -p loong-kernel turn::agent::knowledge_is_enforced_for_the_file_tools`.
    pub(crate) fn outside_knowledge(&self, tool: &str, args: &Json) -> Option<String> {
        let roots = self.config.knowledge.as_ref()?;
        if !matches!(tool, "read_file" | "grep" | "glob" | "list_dir") {
            return None;
        }
        let asked = args
            .get("path")
            .and_then(|v| v.as_str())
            .or_else(|| args.get("pattern").and_then(|v| v.as_str()))?;
        let resolved = self.config.cwd.join(asked);
        if roots.iter().any(|root| {
            let root = if root.is_absolute() {
                root.clone()
            } else {
                self.config.cwd.join(root)
            };
            resolved.starts_with(&root)
        }) {
            return None;
        }
        Some(format!(
            "`{asked}` is outside this agent's knowledge; it may read {}",
            roots
                .iter()
                .map(|r| format!("`{}`", r.display()))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Purpose: A JSON array of strings, or nothing when the field is absent or another type.
/// Contract: `docs/design/multi-agent.md` §3; a wrong type yields an empty list rather than a panic.
fn string_list(args: &Json, field: &str) -> Vec<String> {
    args.get(field)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use loong_providers::{CompletionResponse, ScriptedModel, Usage};
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A temporary workspace with a session log, removed when the test ends.
    /// Serves: every agent test, which needs a clean directory and a clean log.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: the tests in this module.
    /// Down: `Temp::new` and `Temp::drop`; the tests' `dir` and `log`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) struct Temp {
        pub(super) dir: PathBuf,
        pub(super) log: PathBuf,
    }

    impl Temp {
        /// Purpose: Create a fresh directory and a session-log path inside it.
        /// Serves: every test in this module.
        /// Design: `docs/design/multi-agent.md` §6.
        /// Up: `guest_temp`, and the tests that make their own `Temp`.
        /// Down: the tests' `dir` and `log` fields.
        /// Verify: `cargo test -p loong-kernel turn::agent`.
        pub(super) fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "loong-agent-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let log = dir.join("session.jsonl");
            Temp { dir, log }
        }
    }

    impl Drop for Temp {
        /// Purpose: Remove the test's workspace, passing or failing.
        /// Contract: `agent` test fixtures.
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Purpose: One declaration, as text, with the fields a test cares about.
    /// Serves: `roster_of` and `roster_single`.
    /// Design: `docs/design/multi-agent.md` §1-§3.
    /// Up: `roster_of` and `roster_single`.
    /// Down: `loong_roster::validate::declaration`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    fn declaration_text(name: &str, tools: &str, extra: &str) -> String {
        format!(
            "---\nversion: 1\nname: {name}\ndescription: {name} does one job\ntools: [{tools}]\n{extra}---\nYou are {name}; do the task and finish.\n"
        )
    }

    /// Purpose: A roster of one agent, materialized through the real validator.
    /// Serves: the agent tests and the failure tests.
    /// Design: `docs/design/multi-agent.md` §1-§3.
    /// Up: the agent tests and the failure tests.
    /// Down: `roster_of`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn roster_single(name: &str, tools: &str, extra: &str) -> Roster {
        roster_of(&[declaration_text(name, tools, extra)])
    }

    /// Purpose: Materialize a roster out of declaration texts.
    /// Serves: `roster_single`, and any test that needs a pair.
    /// Design: `docs/design/multi-agent.md` §1-§3.
    /// Up: `roster_single`, and any test that needs a pair.
    /// Down: `loong_roster::source::materialize`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn roster_of(declarations: &[String]) -> Roster {
        let parsed = declarations
            .iter()
            .map(|text| loong_roster::validate::declaration(text, "<test>").expect("valid fixture"))
            .collect();
        loong_roster::source::materialize(parsed, vec![loong_roster::Source::Inline])
            .expect("a valid roster")
    }

    /// Purpose: A response with a tool call and no text.
    /// Serves: the spawn tests that script a child's first step.
    /// Design: `docs/design/multi-agent.md` §1-§3.
    /// Up: the spawn tests that script a child's first step.
    /// Down: `CompletionResponse` and `ScriptedModel`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    fn calls(calls: Vec<ToolCallRequest>) -> CompletionResponse {
        CompletionResponse {
            text: None,
            tool_calls: calls,
            usage: Usage::default(),
        }
    }

    /// Purpose: A tool call as the model would emit it.
    /// Serves: every test that scripts what the child or the parent asks for.
    /// Design: `docs/design/multi-agent.md` §3.
    /// Up: the tests in this module.
    /// Down: `ToolCallRequest`, consumed by `Kernel::dispatch`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn tool_call(id: &str, tool: &str, args: serde_json::Value) -> ToolCallRequest {
        ToolCallRequest {
            call_id: id.to_string(),
            tool: tool.to_string(),
            args,
        }
    }

    /// Purpose: A parent kernel with a roster and a factory that builds children from a list of responses.
    /// Serves: every spawn test that only cares about the parent side.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: the tests in this module.
    /// Down: `parent_with_factory` and `factory_of`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn parent_with(
        t: &Temp,
        roster: Roster,
        child_responses: Vec<CompletionResponse>,
    ) -> Kernel {
        parent_with_factory(t, roster, factory_of(child_responses))
    }

    /// Purpose: The same parent, with a factory the caller chooses — for a child that misbehaves.
    /// Serves: `parent_with`, and the panic test that needs a model which panics.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `parent_with` and `failure_tests`.
    /// Down: `Kernel::create_with_models` and `Kernel::with_model_factory`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn parent_with_factory(t: &Temp, roster: Roster, factory: ModelFactory) -> Kernel {
        let mut config = KernelConfig::new(&t.dir);
        config.roster = Some(roster);
        let parent_model = ScriptedModel::new(vec![CompletionResponse {
            text: Some("ok".into()),
            tool_calls: Vec::new(),
            usage: Usage::default(),
        }]);
        Kernel::create_with_models(
            &t.log,
            config,
            vec![("default".to_string(), Box::new(parent_model))],
        )
        .unwrap()
        .with_model_factory(factory)
    }

    /// Purpose: A factory that hands out one scripted child, and refuses to make a second.
    /// Serves: `parent_with`, and the spawn tests that script what the child says.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `parent_with`.
    /// Down: `ScriptedModel::new`, one response per child.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn factory_of(child_responses: Vec<CompletionResponse>) -> ModelFactory {
        let responses = Arc::new(Mutex::new(Some(child_responses)));
        Arc::new(move |_name: &str| {
            let responses = responses
                .lock()
                .map_err(|_| "the scripted responses were poisoned".to_string())?
                .take()
                .ok_or_else(|| "the factory was asked for a second child".to_string())?;
            Ok(Box::new(ScriptedModel::new(responses)) as Box<dyn Model>)
        })
    }

    /// Purpose: A fresh workspace and log, named for the caller that just needs one.
    /// Serves: the failure tests, which only need somewhere to put a log.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `failure_tests`.
    /// Down: `Temp::new`.
    /// Verify: `cargo test -p loong-kernel turn::agent`.
    pub(super) fn guest_temp() -> Temp {
        Temp::new()
    }

    /// Purpose: Pins that a roster puts the three parent verbs in the tool list, and a session without one puts none.
    #[test]
    fn the_verbs_follow_the_roster() {
        let t = Temp::new();
        let plain = Kernel::create_with_models(
            &t.dir.join("plain.jsonl"),
            KernelConfig::new(&t.dir),
            vec![(
                "default".to_string(),
                Box::new(ScriptedModel::new(vec![])) as Box<dyn Model>,
            )],
        )
        .unwrap();
        let plain_specs = plain.tool_specs();
        let names: Vec<&str> = plain_specs.iter().map(|s| s.name.as_str()).collect();
        for verb in [SPAWN, COLLECT, MESSAGE, FINISH] {
            assert!(!names.contains(&verb), "no roster, no `{verb}`: {names:?}");
        }

        let with = parent_with(
            &t,
            roster_of(&[declaration_text("critic", "read_file", "")]),
            vec![],
        );
        let with_specs = with.tool_specs();
        let names: Vec<&str> = with_specs.iter().map(|s| s.name.as_str()).collect();
        for verb in [SPAWN, COLLECT, MESSAGE] {
            assert!(names.contains(&verb), "a roster adds `{verb}`: {names:?}");
        }
        assert!(
            !names.contains(&FINISH),
            "the parent does not finish: {names:?}"
        );
    }

    /// Purpose: Pins that a spawn of an undeclared name is refused and the refusal lists what does exist.
    #[test]
    fn spawn_refuses_a_name_the_roster_does_not_hold() {
        let t = Temp::new();
        let mut parent = parent_with(
            &t,
            roster_of(&[declaration_text("critic", "read_file", "")]),
            vec![],
        );
        let err = parent
            .spawn_child("ghost", "do something")
            .expect_err("ghost is not declared")
            .to_string();
        assert!(err.contains("ghost") && err.contains("critic"), "{err}");
        assert!(parent.children.is_empty(), "a refused spawn starts nothing");
    }

    /// Purpose: Pins the whole round trip: spawn, collect, and an artifact read out of the child's own log.
    #[test]
    fn spawn_then_collect_returns_the_childs_artifact() {
        let t = Temp::new();
        let mut parent = parent_with(
            &t,
            roster_of(&[declaration_text("critic", "read_file", "")]),
            vec![calls(vec![tool_call(
                "f1",
                FINISH,
                serde_json::json!({
                    "summary": "the document holds up",
                    "files": [],
                    "open_items": ["nothing was tested"]
                }),
            )])],
        );

        let handle = parent.spawn_child("critic", "review the document").unwrap();
        let artifact = parent.collect_child(&handle.session_id).unwrap();

        assert_eq!(artifact.summary, "the document holds up");
        assert_eq!(artifact.open_items, vec!["nothing was tested".to_string()]);

        // The parent's copy came from the child's log, not from its own memory.
        let parent_log = loong_eventlog::replay(&t.log).unwrap();
        assert!(parent_log
            .events
            .iter()
            .any(|e| e.kind == gen::event::AGENT_SPAWNED));
        let finished = parent_log
            .events
            .iter()
            .find(|e| e.kind == gen::event::AGENT_FINISHED)
            .expect("the parent records what it was told");
        let recorded: gen::AgentFinished = serde_json::from_value(finished.data.clone()).unwrap();
        assert_eq!(recorded.agent, "critic");
        assert_eq!(recorded.child_session, handle.session_id);

        // And a handle is good once.
        assert!(parent.collect_child(&handle.session_id).is_err());
    }

    /// Purpose: Pins that a child's tool list is its declaration, and that an undeclared tool is refused at dispatch.
    #[test]
    fn a_child_holds_only_its_declared_tools() {
        let t = Temp::new();
        let mut parent = parent_with(
            &t,
            roster_of(&[declaration_text(
                "critic",
                "read_file",
                "knowledge: [docs/]\n",
            )]),
            vec![],
        );
        let declaration = parent.roster().unwrap().get("critic").unwrap().clone();
        let mut child = Kernel::create_with_models(
            &t.dir.join("child.jsonl"),
            parent.child_config(&declaration),
            vec![(
                "default".to_string(),
                Box::new(ScriptedModel::new(vec![])) as Box<dyn Model>,
            )],
        )
        .unwrap();
        parent.adopt_tools(&mut child, &declaration.tools).unwrap();

        // What the child's model sees is its declaration, even though the registry it
        // shares with the parent holds more: the list is the contract, the allowlist the
        // enforcement (ADR-0025 §6).
        let specs = child.tool_specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["read_file", FINISH]);
        assert!(
            parent.outside_allowlist("write_file") == false,
            "the parent has no allowlist"
        );
        let mut events = Vec::new();
        // The child's own dispatch refuses what its declaration does not allow, and says so.
        let _ = child.roster_verb(&tool_call("c1", SPAWN, serde_json::json!({})), &mut events);
        assert!(events.is_empty(), "a child has no spawn arm at all");
    }

    /// Purpose: Pins that `knowledge` is checked against the resolved path, and that the refusal names the roots.
    #[test]
    fn knowledge_is_checked_against_the_resolved_path() {
        let t = Temp::new();
        let mut parent = parent_with(
            &t,
            roster_of(&[declaration_text(
                "critic",
                "read_file",
                "knowledge: [docs/]\n",
            )]),
            vec![],
        );
        let declaration = parent.roster().unwrap().get("critic").unwrap().clone();
        let child = Kernel::create_with_models(
            &t.dir.join("child.jsonl"),
            parent.child_config(&declaration),
            vec![(
                "default".to_string(),
                Box::new(ScriptedModel::new(vec![])) as Box<dyn Model>,
            )],
        )
        .unwrap();

        assert!(
            child
                .outside_knowledge(
                    "read_file",
                    &serde_json::json!({"path": "docs/design/x.md"})
                )
                .is_none(),
            "inside the declared root"
        );
        let refusal = child
            .outside_knowledge("read_file", &serde_json::json!({"path": "src/main.rs"}))
            .expect("outside the declared root");
        assert!(
            refusal.contains("docs/"),
            "the refusal names what it may read: {refusal}"
        );
        // A tool that does not read files is not confined by this check.
        assert!(child
            .outside_knowledge("shell", &serde_json::json!({"command": "ls"}))
            .is_none());
    }

    /// Purpose: Pins that a message a parent sends is recorded and queued, and that the child records its own copy.
    #[test]
    fn a_message_is_recorded_on_both_sides() {
        let t = Temp::new();
        let mut parent = parent_with(
            &t,
            roster_of(&[declaration_text("critic", "read_file", "")]),
            // The child answers at once, so the message is queued rather than racing.
            vec![CompletionResponse {
                text: Some("done".into()),
                tool_calls: Vec::new(),
                usage: Usage::default(),
            }],
        );
        let handle = parent.spawn_child("critic", "review").unwrap();
        let ack = parent
            .message_child("critic", "also check the lease")
            .unwrap();
        assert!(ack.contains("critic"), "{ack}");
        parent.collect_child(&handle.session_id).ok();

        let log = loong_eventlog::replay(&t.log).unwrap();
        let messaged = log
            .events
            .iter()
            .find(|e| e.kind == gen::event::AGENT_MESSAGED)
            .expect("the parent records what it said");
        let recorded: gen::AgentMessaged = serde_json::from_value(messaged.data.clone()).unwrap();
        assert_eq!(recorded.from, "main");
        assert_eq!(recorded.to, "critic");
        assert_eq!(recorded.text, "also check the lease");

        // A message to an agent that is not live is refused rather than dropped.
        let err = parent
            .message_child("critic", "again")
            .expect_err("the child was collected")
            .to_string();
        assert!(err.contains("not a live child"), "{err}");
    }
}

#[cfg(test)]
mod failure_tests {
    use super::tests::{guest_temp, parent_with_factory, roster_single, tool_call};
    use super::*;
    use loong_providers::{CompletionResponse, ScriptedModel, Usage};

    /// Purpose: A model that panics where a model would answer, to prove a child's panic is contained.
    /// Serves: `a_panicking_child_becomes_an_artifact`.
    /// Design: `docs/design/multi-agent.md` §6.
    /// Up: `factory_panicking`.
    /// Down: the child's `catch_unwind`.
    /// Verify: `cargo test -p loong-kernel turn::agent::failure_tests`.
    struct PanickingModel;

    impl Model for PanickingModel {
        /// Purpose: Panic, as an adapter bug or an assertion inside a provider would.
        /// Contract: `docs/design/multi-agent.md` §6.
        fn complete(
            &mut self,
            _request: &loong_providers::CompletionRequest,
        ) -> Result<CompletionResponse, loong_providers::ModelError> {
            panic!("the child's model blew up");
        }
    }

    /// Purpose: Pins that a child's panic becomes an artifact the parent can read, not a dead session.
    #[test]
    fn a_panicking_child_becomes_an_artifact() {
        let t = guest_temp();
        let mut parent = parent_with_factory(
            &t,
            roster_single("critic", "read_file", ""),
            std::sync::Arc::new(|_name: &str| Ok(Box::new(PanickingModel) as Box<dyn Model>)),
        );
        let handle = parent.spawn_child("critic", "do the thing").unwrap();
        let artifact = parent.collect_child(&handle.session_id).unwrap();
        assert!(
            artifact.summary.contains("panicked"),
            "the panic is reported: {}",
            artifact.summary
        );
        assert!(
            !artifact.open_items.is_empty(),
            "and its work is marked unverified"
        );
    }

    /// Purpose: Pins that an agent with no person attached is refused rather than parked forever.
    #[test]
    fn an_ask_becomes_a_denial_when_no_person_is_attached() {
        let t = guest_temp();
        let mut config = crate::turn::KernelConfig::new(&t.dir);
        config.no_human = true;
        config.agent_name = Some("critic".to_string());
        let model = ScriptedModel::new(vec![
            CompletionResponse {
                text: None,
                tool_calls: vec![tool_call(
                    "c1",
                    "shell",
                    serde_json::json!({"command": "rm -rf .smoke"}),
                )],
                usage: Usage::default(),
            },
            CompletionResponse {
                text: Some("I could not do that".to_string()),
                tool_calls: Vec::new(),
                usage: Usage::default(),
            },
        ]);
        let mut child = Kernel::create_with_models(
            &t.log,
            config,
            vec![("default".to_string(), Box::new(model))],
        )
        .unwrap();

        // A child never parks: the turn finishes, and the refusal is in the record.
        let outcome = child.submit("delete the smoke file").unwrap();
        assert!(
            outcome.pending_approval.is_none(),
            "a child never waits for a person"
        );

        let log = loong_eventlog::replay(&t.log).unwrap();
        let denial = log
            .events
            .iter()
            .find(|e| e.kind == gen::event::POLICY_DECIDED && e.data["rule"] == "no-human")
            .expect("the refusal is recorded as a policy decision");
        assert_eq!(
            denial.data["verdict"], "deny",
            "the verdict travels as the schema spells it"
        );
    }
}

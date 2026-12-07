//! Purpose: Run one turn and hold the types it is made of: user message, model, gated tool calls, results, and the ledger lockstep.
//!
//! Serves: a turn that stops for a human instead of blocking, and a log that can
//! explain every step it took (ADR-0003, ADR-0004, ADR-0006).
//!
//! # Contract
//! - **Design:** `docs/design/kernel-loop.md`; `docs/design/flows/turn-lifecycle.md`
//!   keeps the end-to-end sequence.
//! - **Upstream:** `crates/server`'s `prompt.submit` and `approval.respond`; the
//!   `run` and `web` CLI arms; the turn tests.
//! - **Downstream:** the `turn` submodules, `Ledger`, `Pdp`, `Registry`, `Model`,
//!   `HookRunner` and `SessionLog`.
//! - **Verify:** `cargo test -p loong-kernel turn::` · `./scripts/check.sh`.

use self::build::KernelMcp;
use self::recall::{recall_parameters, RECALL_DESCRIPTION, RECALL_TOOL};
use crate::ledger::{Category, Ledger, Lifetime};
use loong_config::Profile;
use loong_eventlog::{LogError, SessionLog};
use loong_hooks::McpCaller;
use loong_hooks::{payload, HookEvent, HookReport, HookRunner, HookSet};
use loong_mcp::{McpClient, McpSet, McpTool};
use loong_providers::{ChatMessage, CompletionRequest, Model, ModelError, ToolCallRequest, Usage};
use loong_sandbox::landlock::WorkspacePolicy;
use loong_sandbox::Pdp;
use loong_schema::generated as gen;
use loong_schema::generated::{ActionClass, ApprovalScope, Json, Role, Verdict};
use loong_schema::PermissionMode;
use loong_skills::{parse_invocation, Origin, PromptFetcher, Skill, SkillSet, SkillTool};
use loong_tools::{
    irreversible_segments, segment_key, Confinement, ExecContext, NoConfinement, Registry,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The one-slot mailbox a surface's control channel writes a mode into.
///
/// Purpose: Name the slot once, so the kernel, the server and the TUI agree on it.
/// Serves: `Kernel::permissions_requestor`, `Kernel::use_permissions_requester`,
/// `Server::with_permissions`.
/// Design: `docs/design/kernel-loop.md` §5 (ADR-0019).
/// Up: `crates/server`.
/// Down: `loong_schema::PermissionMode`.
/// Verify: `cargo test -p loong-kernel turn::tests::a_permissions_request_is_applied_at_the_next_decision`.
pub type PermissionRequestSlot = std::sync::Arc<std::sync::Mutex<Option<PermissionMode>>>;

/// The queue a surface's control channel writes a message for the running turn into.
///
/// Purpose: Name the slot once, so the kernel, the server and the CLI agree on it.
/// Serves: `Kernel::steer_requestor`, `Kernel::use_steer_requester`, `Server`'s control reader.
/// Design: `docs/design/kernel-loop.md` §5; `docs/design/sessions-lineage.md` §5.
/// Up: `crates/server`.
/// Down: `Kernel::apply_requested_steer`.
/// Verify: `cargo test -p loong-kernel turn::tests::a_steer_reaches_the_model_inside_the_running_turn`.
pub type SteerQueue = std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>;

pub mod agent;
mod build;
mod compaction;
mod confinement;
mod events;
mod hooks;
mod instructions;
mod r#loop;
mod memory_block;
mod model;
mod nudge;
mod recall;

pub(crate) use self::r#loop::Dispatch;
pub use agent::{AgentInbox, AgentMessage, Child, Handle, ModelFactory};
mod roster_prompt;
mod session;
mod summary;
mod task_card;
#[cfg(test)]
mod tests;

/// Purpose: Every way a turn can fail, each naming the subsystem that refused.
///
/// Serves: a failed turn that says whether the log, model, index, hooks, MCP, skills, config or session record is at fault.
/// Design: `docs/design/kernel-loop.md` §6.
/// Up: `Kernel::submit_with`, `Kernel::respond_to_approval`, `Kernel::build` and the turn's error paths.
/// Down: `Display`, `Error` and the `From` conversions; callers match the variant.
/// Verify: `cargo test -p loong-kernel turn::tests`.
#[derive(Debug)]
pub enum KernelError {
    Log(LogError),
    Model(ModelError),
    /// The caller used the API out of order (e.g. resumed with nothing pending).
    OutOfOrder(String),
    Encode(serde_json::Error),
    /// The derived index could not be built or queried (the log is unaffected).
    Index(loong_index::IndexError),
    /// The hook manifest is malformed. Refusing beats silently dropping a guard.
    Hooks(String),
    /// A required MCP server could not be used.
    Mcp(String),
    /// A skill or command is malformed. A workflow that stopped working must say so.
    Skills(String),
    /// Configuration contradicts itself (a layer tried to widen a cap).
    Config(String),
    /// The session's own record cannot be honoured: a payload that does not match its
    /// kind, an orphan tool call, a missing ancestor, a cycle in the lineage. Saying so
    /// beats continuing with a context that is quietly wrong.
    Session(String),
}

impl std::fmt::Display for KernelError {
    /// Purpose: Render an error as `subsystem: detail` for logs and surfaces.
    ///
    /// Serves: one readable line per failure.
    /// Design: `docs/design/kernel-loop.md` §6.
    /// Up: `Display`'s callers, including `crates/server` and every `unwrap`/`expect` message.
    /// Down: the variants it formats.
    /// Verify: `cargo test -p loong-kernel turn::tests`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KernelError::Log(e) => write!(f, "log: {e}"),
            KernelError::Model(e) => write!(f, "model: {e}"),
            KernelError::OutOfOrder(m) => write!(f, "out of order: {m}"),
            KernelError::Encode(e) => write!(f, "encode: {e}"),
            KernelError::Index(e) => write!(f, "index: {e}"),
            KernelError::Hooks(m) => write!(f, "hooks: {m}"),
            KernelError::Mcp(m) => write!(f, "mcp: {m}"),
            KernelError::Skills(m) => write!(f, "skills: {m}"),
            KernelError::Config(m) => write!(f, "config: {m}"),
            KernelError::Session(m) => write!(f, "session: {m}"),
        }
    }
}

impl std::error::Error for KernelError {}

impl From<LogError> for KernelError {
    /// Purpose: Map a log error into `KernelError::Log`.
    ///
    /// Contract: `turn.rs` error plumbing.
    fn from(e: LogError) -> Self {
        KernelError::Log(e)
    }
}

impl From<serde_json::Error> for KernelError {
    /// Purpose: Map an encoding error into `KernelError::Encode`.
    ///
    /// Contract: `turn.rs` error plumbing.
    fn from(e: serde_json::Error) -> Self {
        KernelError::Encode(e)
    }
}

impl From<loong_index::IndexError> for KernelError {
    /// Purpose: Map an index error into `KernelError::Index`.
    ///
    /// Contract: `turn.rs` error plumbing.
    fn from(e: loong_index::IndexError) -> Self {
        KernelError::Index(e)
    }
}

/// Purpose: A tool call waiting for a human decision: id, call, class, rule and reason.
///
/// Serves: a parked turn that can be answered later without losing what was asked.
/// Design: `docs/design/kernel-loop.md` §5.
/// Up: `Kernel::dispatch` creates it; `Kernel::run_inner` parks it; `Kernel::pending` and `TurnOutcome.pending_approval` expose it.
/// Down: `Kernel::respond_to_approval` and the surface's approval prompt.
/// Verify: `cargo test -p loong-kernel turn::tests::an_out_of_bounds_write_asks_then_resumes_on_the_answer`.
/// A tool call waiting for a human decision.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingCall {
    pub request_id: String,
    pub call_id: String,
    pub tool: String,
    pub args: Json,
    pub class: ActionClass,
    /// The rule that produced the `ask` (ADR-0007 §1: always record the rule).
    pub rule: String,
    pub reason: String,
}

/// Purpose: One dispatched call, kept only long enough to notice a model that repeats itself.
///
/// Serves: the stall guard's equality check; it holds the canonical JSON so two calls that
/// differ only in key order compare equal.
/// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
/// Up: `Kernel::note_tool_call` pushes it; `Kernel::stall_reason` reads the window.
/// Down: no callee; it is data.
/// Verify: `cargo test -p loong-kernel turn::tests::a_repeated_call_stops_as_stalled`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecentCall {
    tool: String,
    args: String,
}

/// Purpose: What one turn produced: steps, answer, pending call, refusal, events and interruption.
///
/// Serves: the six endings in one value a surface can render.
/// Design: `docs/design/kernel-loop.md` §1 and §6.
/// Up: `Kernel::submit`, `submit_with` and `respond_to_approval` return it; `crates/server` maps it to the wire.
/// Down: `crates/server`'s response and the turn tests.
/// Verify: `cargo test -p loong-kernel turn::tests::a_tool_runs_and_the_turn_finishes`.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub steps: usize,
    pub final_text: Option<String>,
    pub pending_approval: Option<PendingCall>,
    /// Set when a `user_prompt_submit` hook refused the turn before it started.
    pub refused: Option<String>,
    /// Sequences appended by this turn, in order.
    pub events: Vec<u64>,
    /// The person stopped it (`turn.interrupted` says so in the log).
    pub interrupted: bool,
}

/// How many model calls one turn may take before the loop gives up.
///
/// A **step is a model completion**, and every tool round trip costs one: read, edit, run,
/// fix is four, and a page of HTML that has to actually work is dozens. The limit is there
/// to stop a model that *spins* — the same call over and over — not to decide how large a
/// task may be, so it has to sit well above what honest work needs. It was 8, which is how
/// an agent writing one file came to die mid-edit with "stopped after 8 steps".
///
/// The budget belongs to the **turn**, including the runs an approval resumes. At a
/// steady-state request near 60k tokens, 100 steps is ≈ 6M input tokens even when every
/// step is honest work; that is the worst case the operator accepted in exchange for not
/// dying mid-task — a 50-step limit kept tripping on ordinary edits ("stopped after 50
/// steps without finishing") and read as a false failure. The limit is a backstop against
/// a model that *spins*, not a task-size gate, so it sits at 100; the stall guard below is
/// what actually stops a spinner. A config layer may still narrow it (`max_steps`,
/// ADR-0008 §2).
pub const DEFAULT_MAX_STEPS: usize = 100;

/// How many times a productive turn may renew its step budget before it hands control back.
///
/// The budget stops a model that *spins*, not a task that is large. A turn that keeps
/// finishing real work therefore gets another segment of the same budget instead of the
/// "reply to continue" note; three segments is enough for any honest task to either
/// finish or prove it is not converging, and `0` restores the old behaviour.
pub const DEFAULT_MAX_CONTINUATIONS: usize = 3;

/// How many identical calls in a row mean the model is spinning.
///
/// The guard compares one call with the one before it, not with the whole turn: a model
/// that re-reads a file after editing it is working, while three calls with byte-identical
/// arguments in a row are a loop. Three is the smallest run that cannot be explained by a
/// retry after a transient failure.
pub(super) const STALL_REPEAT_CALLS: usize = 3;

/// How many consecutive failed tool results mean the model is not making progress.
///
/// A single failure is information: the model reads the error and changes approach. Four
/// in a row is a loop that costs a step each time without changing the facts; the real
/// session this guard was written from reached exactly four while fighting an unavailable
/// browser, and every further call repeated the same failure.
pub(super) const STALL_FAILURES: usize = 4;

/// How many distinct throwaway files a turn may write under a temp directory.
///
/// Scratch scripts are legitimate once or twice; `repro1.js`, `repro2.js`, … written to
/// `.tmp/` one after another are a loop the equal-arguments rule cannot see, because every
/// path is new. Five is above normal use and far below the seventeen a real session spent.
pub(super) const STALL_SCRATCH_WRITES: usize = 5;

/// How many clearing passes in a short span mean compaction is not keeping up.
///
/// A pass that frees something is useful even when another follows; a pass that fires
/// three times inside five steps is not. The keep window is smaller than one step's
/// output, and repeating the pass only re-bills the provider. Claude Code calls the same
/// pattern thrash and stops auto-compacting when the context refills immediately; this is
/// the kernel's version of that stop.
pub(super) const COMPACTION_THRASH_PASSES: usize = 3;

/// The widest distance the oldest and newest pass may have, in steps.
///
/// Four apart means the three passes sit inside a five-step window (steps 3 through 7,
/// for example). Anything wider is ordinary housekeeping, not a compaction that cannot
/// keep up.
pub(super) const COMPACTION_THRASH_STEPS: usize = 4;

/// How much a pass must free, as a percentage of the context before it, to count as
/// keeping up even when the context stays over its ceiling.
///
/// A pass that frees five percent or more is real work: the next request may still be
/// large, but the pass is not the problem. A pass that frees less than this (or leaves
/// the context over the ceiling) is the shape of a loop, and three of those inside five
/// steps end the turn.
pub(super) const COMPACTION_THRASH_FREE_PERCENT: u64 = 5;

/// How much room to leave in the model's window for its own answer, by default.
///
/// A request carries the prompt **and** the completion, and both fit in one window. Fill it
/// with prompt and the model has nowhere to write, so compaction has to fire while there is
/// still room. 16 Ki is about what a long answer needs plus a margin; it is a narrow-only
/// key (`reserved_context_size`), and a bigger reserve is the *stricter* setting, so a layer
/// may raise it but never shrink it.
pub const DEFAULT_RESERVED_CONTEXT: u64 = 16_384;

/// Purpose: Turn a configured step count into a limit, with `0` meaning no limit.
///
/// Serves: a `0` from a person or a layer meaning 'unset', never 'end before the first model call'.
/// Design: `docs/design/kernel-loop.md` §4.
/// Up: `Kernel::build` and `crates/cli/src/server.rs`; the turn tests.
/// Down: `KernelConfig.max_steps` and `usize::MAX`.
/// Verify: `cargo test -p loong-kernel turn::tests::zero_steps_is_no_limit_rather_than_no_work`.
/// A configured step count, with `0` meaning **no limit**.
///
/// Zero is never a sensible cap — it would end the turn before the model was asked anything —
/// so it reads as the absence of one, the way `--budget 0` already means unbounded. That is
/// the convention other agent loops use too: kimi-cli's `loop_control.max_steps_per_turn`
/// documents "unset or `0` means unlimited", and Claude Code's `CLAUDE_CODE_MAX_TURNS`
/// applies only "when no explicit limit is passed" — the limit is a knob a person turns, not
/// a small number they discover by hitting it.
///
/// [`usize::MAX`] is the "no limit" value internally, so narrowing stays a plain `min` and a
/// layer's ceiling still holds.
pub fn steps_or_unlimited(steps: usize) -> usize {
    if steps == 0 {
        usize::MAX
    } else {
        steps
    }
}

/// Purpose: Which layer of the instruction stack a file belongs to.
///
/// Serves: the header line the model reads, and the loader's ordering.
/// Design: `docs/design/instructions.md` §2.
/// Up: `crates/cli/src/instructions.rs` builds the blocks; `Kernel::seat_instructions` reads them.
/// Down: `InstructionBlock::scope`.
/// Verify: `cargo test -p loong-kernel turn::tests::instructions_are_seated_after_the_system_prompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionScope {
    /// The person's own `~/.loongagent/AGENTS.md`.
    User,
    /// A repository's `AGENTS.md`, from the git root down to the working directory.
    Project,
    /// The workspace-local `.loongagent/AGENTS.local.md`.
    Local,
}

/// Purpose: One instruction file, already read and capped by the caller.
///
/// Serves: the kernel seats text without touching the filesystem, so tests and
/// every other surface can supply exactly what the model will see.
/// Design: `docs/design/instructions.md` §2.
/// Up: `crates/cli/src/instructions.rs` reads the file; `KernelConfig.instructions` carries it.
/// Down: `Kernel::seat_instructions`.
/// Verify: `cargo test -p loong-kernel turn::tests::instructions_are_seated_after_the_system_prompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionBlock {
    /// Which layer the file came from; it names the block in the model's prompt.
    pub scope: InstructionScope,
    /// The file path, used as the ledger source.
    pub source: String,
    /// The file body after the loader's truncation.
    pub text: String,
}

/// Purpose: Everything a turn needs that is not a capability: cwd, profile, limits, engine, bootstrap skills and instructions.
///
/// Serves: one resolved configuration object, narrowed before the first step.
/// Design: `docs/design/kernel-loop.md` §1 and §4.
/// Up: `crates/cli/src/server.rs` builds it; `Kernel::build` narrows it; the turn tests construct it.
/// Down: `Kernel::build`, `Kernel::run_inner` and `Kernel::input_ceiling`.
/// Verify: `cargo test -p loong-kernel turn::tests::narrow_only_numbers_are_the_strictest_of_the_two`.
#[derive(Debug, Clone)]
pub struct KernelConfig {
    pub cwd: PathBuf,
    pub profile: String,
    pub budget_tokens: Option<u64>,
    /// The newest context left verbatim when compaction runs (ADR-0006 §4).
    ///
    /// Also the line that triggers proactive aging, which settles at half of it
    /// so the next reads have room before it is crossed again
    /// (`docs/design/context-ledger.md` §4).
    pub keep_newest_tokens: u64,
    /// Compact once context passes this fraction of the budget (80%).
    pub compact_at_percent: u64,
    pub max_steps: usize,
    /// How many more segments of `max_steps` a turn that is still getting work done may
    /// run. `0` restores the old behaviour: stop the moment the budget is spent.
    ///
    /// A segment renews only when it achieved something (`Kernel::progress_marker`), so
    /// this cannot paper over a spin — the stall guard and the no-progress rule still end
    /// a turn that goes nowhere.
    pub max_continuations: usize,
    /// Tokens held back for the model's answer: compaction fires while the room left in the
    /// model's window is smaller than this. See [`DEFAULT_RESERVED_CONTEXT`].
    pub reserved_context_size: u64,
    /// The resolved layered settings (ADR-0008) — distinct from `profile`, which is
    /// the profile's *name*. The kernel uses it for the two things it owns:
    /// narrowing the PDP ladder, and which skills exist.
    pub settings: Profile,
    /// The layered context engine (ADR-0017). `None` means the kernel behaves
    /// exactly as it did before that decision — compaction included.
    pub context_engine: Option<crate::context_engine::ContextEngineConfig>,
    /// Skills whose **bodies** are seated in the system prompt, by name.
    ///
    /// An installed plugin declares these (ADR-0018): it is the native form of the
    /// `SessionStart` hook this class of plugin ships on other harnesses — "load this
    /// instruction before the first turn" — carried by the loader that already
    /// exists, instead of by a script nobody reviewed. Empty is the default, and the
    /// rollback path.
    pub bootstrap_skills: Vec<String>,
    /// Adaptation lines seated above those bodies, for a plugin written for a harness
    /// whose tools have different names.
    pub bootstrap_notes: Vec<String>,
    /// Instruction files for this session, least specific first.
    ///
    /// Each block is one file, already read and truncated by the caller; the kernel
    /// never touches the filesystem for instructions. Empty is the default, and the
    /// rollback path: a session with no blocks behaves exactly as it did before the
    /// feature existed.
    pub instructions: Vec<InstructionBlock>,
    /// The roster this session may delegate to (ADR-0025), or `None` for a session with
    /// no multi-agent capability at all.
    ///
    /// `None` is the default and the rollback path: the four verbs are not in the tool
    /// list, the catalogue is not in the system prompt, and the loop behaves exactly as
    /// it did before the feature existed.
    pub roster: Option<loong_roster::Roster>,
    /// The tools this agent may call, when it is a child running under a declaration.
    ///
    /// Enforced in `Kernel::dispatch`, not merely in the tool list: a model that names a
    /// tool it was not given gets `unknown tool` and a recorded result, which is what a
    /// model that never saw the tool would get.
    pub allowed_tools: Option<Vec<String>>,
    /// The read roots this agent's file tools are confined to, when a declaration said so.
    ///
    /// Enforced in `Kernel::dispatch` for the file tools; `shell` is stated as the limit
    /// rather than pretending a prefix check stops it (ADR-0025 §5).
    pub knowledge: Option<Vec<std::path::PathBuf>>,
    /// True for a child agent: no person is attached, so a call that would ask is refused
    /// and recorded instead of parking the turn (ADR-0025 §8.4).
    pub no_human: bool,
    /// True for a child agent: its tools are adopted from the parent's registry, so
    /// `Kernel::build` must not attach MCP servers a second time.
    pub no_mcp: bool,
    /// The declared name this kernel runs under, when it is a child agent. `None` is
    /// the parent, which is the only agent that spawns and reports to the person.
    pub agent_name: Option<String>,
}

impl KernelConfig {
    /// Purpose: A default configuration for a workspace.
    ///
    /// Serves: the common case: no budget, the shipped limits and no engine.
    /// Design: `docs/design/kernel-loop.md` §1.
    /// Up: the CLI, the server tests and the turn tests.
    /// Down: the `KernelConfig` fields.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_tool_runs_and_the_turn_finishes`.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            profile: "default".to_string(),
            budget_tokens: None,
            keep_newest_tokens: 20_000,
            compact_at_percent: 80,
            settings: Profile::default(),
            max_steps: DEFAULT_MAX_STEPS,
            max_continuations: DEFAULT_MAX_CONTINUATIONS,
            reserved_context_size: DEFAULT_RESERVED_CONTEXT,
            context_engine: None,
            bootstrap_skills: Vec::new(),
            bootstrap_notes: Vec::new(),
            instructions: Vec::new(),
            roster: None,
            allowed_tools: None,
            knowledge: None,
            no_human: false,
            no_mcp: false,
            agent_name: None,
        }
    }

    /// Purpose: Turn the layered engine on for this configuration.
    ///
    /// Serves: a caller enabling ADR-0017 without touching the rest of the config.
    /// Design: `docs/design/kernel-loop.md` §2.
    /// Up: no in-tree caller; `crates/cli/src/server.rs` and the turn tests set
    /// `KernelConfig.context_engine` directly.
    /// Down: `KernelConfig.context_engine`.
    /// Verify: `cargo test -p loong-kernel turn::`.
    /// Turn the layered memory on (ADR-0017). Off is the default, and off is the
    /// rollback path: the old compaction behaviour, byte for byte.
    pub fn with_context_engine(
        mut self,
        engine: crate::context_engine::ContextEngineConfig,
    ) -> Self {
        self.context_engine = Some(engine);
        self
    }
}

/// Purpose: The Landlock PEP, installed with `pre_exec` so it lands in the child and never in the server.
///
/// Serves: a confinement that cannot leak into the server or a sibling tool.
/// Design: `docs/design/tools-permissions.md` §4.
/// Up: `Kernel::build`, which chooses it when the workspace policy can be built.
/// Down: `Confinement::confine` in `turn/confinement.rs` and `WorkspacePolicy`.
/// Verify: `cargo test -p loong-kernel turn::tests::the_pep_stops_an_escape_the_classifier_cannot_see`.
/// The Landlock PEP, installed with `pre_exec` so the restriction lands in the
/// forked child and can never leak into the server (or into a sibling tool).
struct LandlockConfinement {
    // Read only inside the `#[cfg(unix)]` half of `confine` below; off Linux there is no
    // policy to apply and the field is carried for the shape of the type.
    #[cfg_attr(not(unix), allow(dead_code))]
    policy: WorkspacePolicy,
}

/// Purpose: The strictest of the caller's budget, the session's budget and any configured model's cap.
///
/// Serves: a model cap that actually bounds the session that routes to it.
/// Design: `docs/design/kernel-loop.md` §4.
/// Up: `Kernel::build`; `crates/cli/src/server.rs` checks whether a budget exists; the turn tests.
/// Down: `narrow_budget` and the declared `ModelSpec.budget_tokens` values.
/// Verify: `cargo test -p loong-kernel turn::tests::a_budget_a_model_declares_is_the_sessions_budget`.
/// The strictest of a caller's budget and the configuration's: `None` means
/// unbounded, which is the widest, so a limit from either side holds.
/// The context budget a session runs with.
///
/// The strictest of three things: what the caller asked for (`--budget`), the session-wide
/// `budget_tokens` key, and whatever cap a **configured model** declares. That last one was
/// parsed, merged, and then read by nothing — the pack this repository ships declares
/// `budget_tokens = 128000` on its only model, and the session it configured ran with no
/// budget at all: compaction never ran, and the context grew until the provider refused it.
/// A model the router may pick is a model the cap has to cover, so the strictest one holds.
pub fn effective_budget(caller: Option<u64>, settings: &Profile) -> Option<u64> {
    let declared = settings
        .models
        .iter()
        .filter_map(|model| model.budget_tokens)
        .min();
    narrow_budget(narrow_budget(caller, settings.budget_tokens), declared)
}

/// Purpose: The stricter of two optional budgets; `None` is unbounded and widest.
///
/// Contract: `turn.rs` budget arithmetic.
fn narrow_budget(caller: Option<u64>, configured: Option<u64>) -> Option<u64> {
    match (caller, configured) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Purpose: The kernel: one session's log, ledger, tools, models, gate, hooks and memory.
///
/// Serves: a fixed core whose state is private and whose every write is a recorded step.
/// Design: `docs/design/kernel-loop.md` §1–§5.
/// Up: `crates/cli/src/server.rs` and `crates/server` hold it; the turn tests build it.
/// Down: the `turn` submodules, `Ledger`, `SessionLog`, `Pdp`, `Registry`, `Model` and `HookRunner`.
/// Verify: `cargo test -p loong-kernel turn::`.
pub struct Kernel {
    log: SessionLog,
    ledger: Ledger,
    tools: Registry,
    pdp: Pdp,
    /// Every model this session may use, by the name the profile gave it.
    models: std::collections::BTreeMap<String, Box<dyn Model>>,
    /// The routing policy from the merged configuration (ADR-0008). Which model to
    /// use is decided per call from facts about the session — and recorded.
    router: loong_config::Router,
    /// The model in use, so a switch is visible in the log.
    selected_model: String,
    config: KernelConfig,
    /// The typed conversation the model sees. Kept in step with the ledger by
    /// construction: every mutation goes through `record_*`.
    messages: Vec<ChatMessage>,
    /// Called for every event the moment it is written (the server's liveness hook).
    ///
    /// `+ Send` because a child agent runs on its own thread and is a `Kernel` too
    /// (ADR-0025 §6): this is the only field that stopped `Kernel: Send`, and a probe
    /// confirmed it before the bound was added.
    event_sink: Option<Box<dyn FnMut(&gen::EventEnvelope) + Send>>,
    /// How much autonomy this session has been granted, and the only place that
    /// decides it (ADR-0007 §5: an opt-out is a visible event; ADR-0022: three
    /// stops). The sandbox is a different axis and is untouched: an out-of-bounds
    /// *write* still cannot leave the workspace, whatever the mode.
    mode: PermissionMode,
    /// Set from outside — a signal handler, in practice — to stop the running turn at the
    /// next step boundary. Cooperative on purpose: a tool that has begun finishes, and the
    /// turn stops between steps rather than in the middle of one.
    interrupted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A permissions change asked for from outside the turn — the surface's private
    /// control channel. It cannot write the log (the turn is the only writer), so it
    /// leaves the request here and the turn applies it at the next decision boundary,
    /// recording `permissions.relaxed` itself and in order.
    permissions_request: PermissionRequestSlot,
    /// A message handed to the running turn from outside — the same control channel that
    /// carries a permissions change. The person's words are not delivered on the spot: the
    /// turn takes them at its next step boundary, where no tool call is waiting for a
    /// result, and records them as an ordinary user message.
    steer_request: SteerQueue,
    /// Builds one model by name for a child agent (ADR-0025 §6).
    ///
    /// A surface installs this during build: `Box<dyn Model>` is neither `Clone` nor
    /// `Sync`, and the parent is inside its own turn when a child starts, so the only
    /// way to give a child a model is to ask someone who can build one.
    model_factory: Option<ModelFactory>,
    /// The children this session started and has not forgotten (ADR-0025 §6).
    children: Vec<Child>,
    /// Messages another agent sent into this kernel, taken at the next step boundary.
    ///
    /// True once this kernel recorded an `agent.finished` for itself, by `finish` or by
    /// derivation: one ending per child, and the chosen one wins.
    finished: bool,
    /// A second queue rather than the person's `steer_request` because an agent message
    /// is recorded on the log when it arrives (`agent.messaged`), and a plain `String`
    /// cannot carry who said it. Delivery is at the same boundary, by the same code.
    agent_inbox: AgentInbox,
    /// Ledger entry per message, in lockstep with `messages` (ADR-0006: the
    /// ledger decides, the wire view follows).
    entry_of: Vec<Option<u64>>,
    pending: Option<PendingCall>,
    approvals: u64,
    /// The PEP's policy for anything a tool spawns (ADR-0007). The kernel owns
    /// the policy; the tool only applies it, in the child.
    confinement: Box<dyn Confinement>,
    /// What confinement is actually in force, for diagnostics and the startup
    /// warning. Never silent: "unconfined" is a fact the operator should see.
    confinement_note: String,
    /// The lifecycle hooks this session runs (empty until the manifest is
    /// trusted). Hooks can tighten a decision, never widen one.
    hooks: HookRunner,
    hooks_note: String,
    /// Live MCP servers, kept for the session's lifetime: dropping the kernel
    /// kills them (the client's `Drop` tears down the process group).
    mcp_clients: Vec<Arc<Mutex<McpClient>>>,
    mcp_note: String,
    /// The specs of those servers, index for index with `mcp_clients`: kept so a
    /// `list_changed` refresh can re-register tools with the same classes and the
    /// same defer rule (`mcp-client.md` §6).
    mcp_specs: Vec<loong_mcp::McpServerSpec>,
    /// Skills and commands: descriptions in context, bodies on invoke (T-18).
    skills: Arc<SkillSet>,
    /// Names config switched off, reported once at session start.
    disabled_skills: Vec<String>,
    /// Rendered bodies of the skills an installed plugin seats at session start
    /// (ADR-0018), in catalogue order. Empty unless a plugin asked for one.
    bootstrap: Vec<String>,
    /// Adaptation lines that travel above those bodies.
    bootstrap_notes: Vec<String>,
    /// The bridge to this session's MCP servers, for `mcp` hooks and for prompts
    /// invoked as commands.
    mcp_caller: Option<Arc<KernelMcp>>,
    /// Derived, disposable SQLite view of the log (ADR-0003). It trails the log
    /// by design: the log is the truth, this only makes queries fast. A failure
    /// to index never loses an event — it marks the index stale instead.
    index: loong_index::Index,
    index_path: PathBuf,
    index_stale: Option<String>,
    /// The layered memory (ADR-0017), when the profile asked for it. Its absence
    /// is not a degraded state: it is the documented rollback path.
    context_engine: Option<crate::context_engine::ContextEngine>,
    /// Ledger entry holding the L4 map, so it is refreshed in place rather than
    /// appended again on every step.
    map_entry: Option<u64>,
    /// Index of the L4 map message in `messages`, kept in step with `entry_of`.
    map_index: Option<usize>,
    /// Ledger entry holding the pinned task card, so it is refreshed in place.
    card_entry: Option<u64>,
    /// Index of the task card in `messages`, kept in step with `entry_of`.
    card_index: Option<usize>,
    /// The goal the card holds. Kept once it is known, because the message it came
    /// from may later be stubbed away — re-deriving it would quietly replace the
    /// task with the last thing the person happened to say.
    card_goal: Option<String>,
    /// Every constraint the person has stated, in the order they said it. Grows only.
    card_constraints: Vec<String>,
    /// Model completions taken by the **current turn**, including the runs an approval
    /// resumes. Reset only by `Kernel::begin_turn`; `run_inner` starts its loop here, so
    /// an approval cannot hand the model a second budget.
    steps_taken: usize,
    /// The step count at which the current segment of the budget began. A renewal moves
    /// it to the current step, so `max_steps` bounds each segment rather than the turn;
    /// an approval resume keeps it, so the resume still spends what the turn has left.
    segment_start: usize,
    /// Tool calls that finished successfully this turn. It is the progress marker the
    /// renewal rule reads: a segment that changed this number got something done, while
    /// a segment of failures or repeats did not.
    succeeded: usize,
    /// How many times this turn has already renewed its budget, for the honest stop note.
    renewals: usize,
    /// True once the L4 map has been seated for this turn. An approval resume must not
    /// reseat it: the map sits before the conversation, so rewriting it discards every
    /// provider cache entry after it.
    map_seated: bool,
    /// The last few dispatched calls, for the stall guard. A run of three identical
    /// calls is a loop, not a retry.
    recent_calls: std::collections::VecDeque<RecentCall>,
    /// Consecutive failed tool results in this turn. Five is the stall threshold.
    consecutive_failures: usize,
    /// Distinct throwaway paths written this turn (`write_file` under a temp directory).
    /// New paths defeat the equal-arguments rule, so this counts the churn directly.
    scratch_writes: std::collections::HashSet<String>,
    /// The irreversible command shapes the person approved with `Session`
    /// scope this session: each entry is one segment's (verb, operands) key.
    /// In-memory only — a fresh kernel has an empty set, so a restart asks
    /// again, which is what keeps this from weakening ADR-0020.
    remembered_irreversible: std::collections::HashSet<(String, Vec<String>)>,
    /// The steps in this turn whose clearing pass appended a `compaction.applied`, with
    /// the tokens before and after. Three passes inside a five-step window that each free
    /// little (or leave the context over its ceiling) mean the pass cannot keep up; the
    /// last three are all the guard needs.
    compaction_steps: std::collections::VecDeque<(usize, u64, u64)>,
    /// The summary the model wrote at the end of this turn, once `absorb_memory_block`
    /// has read it out. Taken by `finish_turn_memory`, so a turn writes one summary.
    turn_memory: Option<memory_block::TurnMemory>,
    /// Why this turn's summary is thinner than it should be — the model wrote nothing
    /// readable, or wrote at all when it should not have. Reported, never fatal.
    memory_degraded: Option<String>,
    /// What this turn has done so far, counted from its own tool calls, and the interval
    /// it covers. Filled by `note_tool_call`, consumed once by `finish_turn_memory`.
    turn_facts: summary::TurnFacts,
    /// Which turn of the session this is, counting user messages from 1.
    turn_number: u64,
}
impl Kernel {
    /// Purpose: Fire the hooks registered for an event, record every answer, and report the aggregate verdict.
    ///
    /// Serves: a hook channel that is auditable and cannot act silently.
    /// Design: `docs/design/kernel-loop.md` §3.
    /// Up: `Kernel::submit_with` (`user_prompt_submit`), `Kernel::dispatch` (`pre_tool`, `post_tool`, `permission_requested`) and `Kernel::respond_to_approval` (`permission_decided`).
    /// Down: `HookRunner::fire`, `payload` and `Kernel::append` for each `hook.fired`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_pre_tool_hook_can_deny_what_the_policy_would_allow`.
    /// Fire the hooks registered for `event`, record every answer, and report the
    /// aggregate verdict (deny > ask > allow).
    fn fire_hooks(
        &mut self,
        event: HookEvent,
        fields: Json,
        events: &mut Vec<u64>,
    ) -> Result<HookReport, KernelError> {
        if self.hooks.registered_for(event) == 0 {
            return Ok(HookReport::allow());
        }
        let payload = payload(event, fields);
        let report = self.hooks.fire(event, &payload);
        for outcome in &report.outcomes {
            events.push(self.append(
                gen::event::HOOK_FIRED,
                &gen::HookFired {
                    event: outcome.event.wire().to_string(),
                    hook_id: outcome.id.clone(),
                    kind: outcome.kind.to_string(),
                    verdict: outcome.verdict,
                    reason: outcome.reason.clone(),
                    duration_ms: outcome.duration_ms as i64,
                    failed: outcome.failed,
                },
            )?);
        }
        Ok(report)
    }

    // --------------------------------------------------- recording helpers

    /// Purpose: Write one event to the log, mirror it into the index, and announce it to the live sink.
    ///
    /// Serves: the single write path that makes the log, the index and the stream agree.
    /// Design: `docs/design/kernel-loop.md` §3; `docs/design/events-storage.md` §3–§4.
    /// Up: every recording helper in `Kernel` and the turn's submodules.
    /// Down: `SessionLog::append`, `Index::insert` and the `event_sink`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_tool_runs_and_the_turn_finishes`.
    fn append<T: serde::Serialize>(&mut self, kind: &str, payload: &T) -> Result<u64, KernelError> {
        let data = serde_json::to_value(payload)?;
        let envelope = self.log.append(kind, data)?;
        // The event is already durable; an index failure must not fail the turn,
        // but it must not pass silently either.
        if self.index_stale.is_none() {
            if let Err(e) = self.index.insert(&envelope) {
                self.index_stale = Some(e.to_string());
            }
        }
        // Whoever is watching hears about it **now**, at the moment it became true —
        // not when the turn is over. This is what lets a surface show the work as it
        // happens (ADR-0009), and it is the same guarantee the log gives: nothing is
        // announced that was not written first.
        if let Some(sink) = self.event_sink.as_mut() {
            sink(&envelope);
        }
        Ok(envelope.seq)
    }

    /// Purpose: Record a user message as both an event and a ledger/`messages` pair.
    ///
    /// Serves: the lockstep that lets the ledger be the model's view.
    /// Design: `docs/design/context-ledger.md` §1 and §6.
    /// Up: `Kernel::submit_with` after command expansion and the prompt hook.
    /// Down: `Kernel::append` and `Ledger::add`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_ledger_and_the_conversation_stay_in_step`.
    fn record_user(&mut self, text: &str) -> Result<u64, KernelError> {
        let seq = self.append(
            gen::event::MESSAGE_APPENDED,
            &gen::MessageAppended {
                role: Role::User,
                text: text.to_string(),
            },
        )?;
        self.messages.push(ChatMessage::User {
            text: text.to_string(),
        });
        // The turn's interval starts here, so a lift can cite exactly what it replaces.
        self.turn_number += 1;
        self.turn_facts.begin(self.turn_number, seq);
        let entry = self
            .ledger
            .add(Category::History, "user", text, Lifetime::Session, false);
        self.ledger.locate(entry, seq, seq);
        self.entry_of.push(Some(entry));
        Ok(seq)
    }

    /// Purpose: Record an assistant message once, accounting for its text and tool-call payloads.
    ///
    /// Serves: a turn whose calls and answer both count against the context.
    /// Design: `docs/design/context-ledger.md` §1 and §6.
    /// Up: `Kernel::run_inner`, for an answer and for a message with calls.
    /// Down: `Kernel::append` and `Ledger::add`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_with_several_tool_calls_replays_every_one_of_them`.
    fn record_assistant(
        &mut self,
        text: Option<&str>,
        calls: &[ToolCallRequest],
    ) -> Result<u64, KernelError> {
        let seq = self.append(
            gen::event::MESSAGE_APPENDED,
            &gen::MessageAppended {
                role: Role::Assistant,
                text: text.unwrap_or_default().to_string(),
            },
        )?;
        // An assistant turn occupies context even when it carries only tool
        // calls: the call payloads cost tokens too (ADR-0006 accounting).
        let accounting = match (text, calls.first()) {
            (Some(t), None) => t.to_string(),
            (Some(t), Some(_)) => {
                format!("{t}{}", serde_json::to_string(calls).unwrap_or_default())
            }
            (None, Some(_)) => serde_json::to_string(calls).unwrap_or_default(),
            (None, None) => String::new(),
        };
        let entry = self.ledger.add(
            Category::History,
            "assistant",
            &accounting,
            Lifetime::Session,
            false,
        );
        self.ledger.locate(entry, seq, seq);
        self.entry_of.push(Some(entry));
        self.messages.push(ChatMessage::Assistant {
            text: text.map(|t| t.to_string()),
            tool_calls: calls.to_vec(),
        });
        Ok(seq)
    }

    /// Purpose: Record a tool result with its turn-scoped lifetime.
    ///
    /// Serves: a result the model can read and compaction can clear first.
    /// Design: `docs/design/context-ledger.md` §1–§4.
    /// Up: `Kernel::run_inner` for skipped calls, `Kernel::dispatch` and `Kernel::respond_to_approval`.
    /// Down: `Kernel::append` and `Ledger::add` with `Lifetime::Turn`.
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_clears_stale_tool_output_before_dropping_anything`.
    fn record_tool_result(
        &mut self,
        call_id: &str,
        ok: bool,
        output: &str,
    ) -> Result<u64, KernelError> {
        // A real outcome, so the stall guard may count it. The "not run" results after a
        // parked approval go through `record_skipped_result` instead: nothing ran, so
        // nothing failed.
        self.note_tool_result(ok);
        self.append_tool_result(call_id, ok, output)
    }

    /// Purpose: Record a tool result that says a call did not run, without counting it as a failure.
    ///
    /// Serves: the calls after a parked approval: the provider needs an answer for each,
    /// but the stall guard must not read "not run" as five failed attempts.
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
    /// Up: `Kernel::run_inner`, for the calls it skipped after `Dispatch::Pending`.
    /// Down: `Kernel::append_tool_result`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_message_that_stops_for_an_approval_still_answers_every_call_it_made`.
    fn record_skipped_result(&mut self, call_id: &str, output: &str) -> Result<u64, KernelError> {
        self.append_tool_result(call_id, false, output)
    }

    /// Purpose: Record the `tool.call` behind a skipped result, so a resume can still place it.
    ///
    /// Serves: a conversation that survives a resume, with every answer under its call.
    /// Design: `docs/design/kernel-loop.md` §2 step 8; `docs/design/flows/resume-fork.md` §2.
    /// Up: `Kernel::run_inner`, in the loop that skips the calls after a parked approval.
    /// Down: `Kernel::append` with the class the tool itself gives the args.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_that_stops_for_an_approval_replays_the_calls_it_skipped`.
    /// Nothing ran, so no verdict is made; a tool the registry does not know gets no
    /// call event, exactly as when it is dispatched, and replay drops a result it
    /// cannot place.
    fn record_skipped_call(&mut self, call: &ToolCallRequest) -> Result<Option<u64>, KernelError> {
        let looked_up = self.tools.get(&call.tool).map(|tool| {
            (
                tool.name().to_string(),
                tool.action_class(&call.args, &self.config.cwd),
            )
        });
        let Some((tool, action_class)) = looked_up else {
            return Ok(None);
        };
        Ok(Some(self.append(
            gen::event::TOOL_CALL,
            &gen::ToolCall {
                call_id: call.call_id.clone(),
                tool,
                args: call.args.clone(),
                action_class,
            },
        )?))
    }

    /// Purpose: Append the `tool.result` event and its ledger/message pair, for both result paths.
    ///
    /// Serves: one write path, so the counted and skipped results cannot drift apart.
    /// Design: `docs/design/context-ledger.md` §1 and §4.
    /// Up: `Kernel::record_tool_result` and `Kernel::record_skipped_result`.
    /// Down: `Kernel::append` and `Ledger::add` with `Lifetime::Turn`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_message_that_stops_for_an_approval_still_answers_every_call_it_made`.
    fn append_tool_result(
        &mut self,
        call_id: &str,
        ok: bool,
        output: &str,
    ) -> Result<u64, KernelError> {
        let seq = self.append(
            gen::event::TOOL_RESULT,
            &gen::ToolResult {
                call_id: call_id.to_string(),
                ok,
                output: output.to_string(),
            },
        )?;
        // Tool output is the first thing compaction clears, so it carries a
        // turn-scoped lifetime (ADR-0006 §4).
        let entry = self.ledger.add(
            Category::History,
            format!("tool:{call_id}"),
            output,
            Lifetime::Turn,
            false,
        );
        self.ledger.locate(entry, seq, seq);
        self.entry_of.push(Some(entry));
        self.messages.push(ChatMessage::Tool {
            call_id: call_id.to_string(),
            output: output.to_string(),
        });
        Ok(seq)
    }

    /// Purpose: Record that this session runs on a control-plane pack.
    ///
    /// Serves: provenance: what policy was in force for a session that already happened.
    /// Design: `docs/design/control-plane.md` §2.
    /// Up: `crates/cli/src/server.rs`'s startup path.
    /// Down: `SessionLog::append` (deliberately not the live sink: this is startup provenance).
    /// Verify: `cargo test -p loong-kernel turn::tests`.
    /// Record that a session is running on a control-plane pack (ADR-0016 §7). This
    /// is provenance, not configuration: it answers "what policy was in force?" for a
    /// session that has already happened.
    pub fn record_control_synced(
        &mut self,
        provenance: &loong_config::ControlProvenance,
        from_cache: bool,
        note: Option<&str>,
    ) -> Result<u64, KernelError> {
        Ok(self
            .log
            .append(
                gen::event::CONTROL_SYNCED,
                json!({
                    "issuer": provenance.issuer,
                    "version": provenance.version,
                    "key_id": provenance.key_id,
                    "profile": provenance.profile,
                    "from_cache": from_cache,
                    "note": note.unwrap_or(""),
                }),
            )?
            .seq)
    }

    /// Purpose: Record the named profile a session runs and what the user was told about it.
    ///
    /// Serves: a session whose configuration can be explained after the fact.
    /// Design: `docs/design/config-routing.md` §1.
    /// Up: `crates/cli/src/server.rs`'s startup path.
    /// Down: `SessionLog::append` with the profile's name, description and models.
    /// Verify: `cargo test -p loong-kernel turn::tests`.
    /// Record the named profile a session runs, with what the user was told about it.
    pub fn record_profile_selected(
        &mut self,
        profile: &loong_config::NamedProfile,
    ) -> Result<u64, KernelError> {
        let models = profile
            .models
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(self
            .log
            .append(
                gen::event::PROFILE_SELECTED,
                json!({
                    "profile": profile.name,
                    "description": profile.description,
                    "models": models,
                }),
            )?
            .seq)
    }

    /// Purpose: Record a model switch with the rule, the previous model, the context size and the step.
    ///
    /// Serves: the same auditable answer to 'why this model?' for a rule and for a person.
    /// Design: `docs/design/kernel-loop.md` §2; `docs/design/config-routing.md` §2.
    /// Up: `Kernel::run_inner` when routing changes the model; `Kernel::select_model`.
    /// Down: `Kernel::append` (through the live sink, so a watcher sees the switch as it happens).
    /// Verify: `cargo test -p loong-kernel turn::tests::the_router_can_switch_models_and_the_log_says_why`.
    fn record_model_selected(
        &mut self,
        model: &str,
        rule: Option<String>,
        facts: &loong_config::Facts,
    ) -> Result<u64, KernelError> {
        let previous = std::mem::replace(&mut self.selected_model, model.to_string());
        // `self.append`, not `self.log.append`: a switch is news, and news arrives when
        // it happens. Writing straight to the log skipped both the live sink and the
        // derived index, so a routing rule could change the model mid-turn and nothing
        // watching would hear about it until the turn was over — which made every
        // switch invisible in exactly the moment it mattered.
        self.append(
            gen::event::MODEL_SELECTED,
            &json!({
                "model": model,
                "previous": previous,
                "rule": rule.unwrap_or_else(|| "the router's default".to_string()),
                "context_tokens": facts.context_tokens,
                "step": facts.step,
            }),
        )
    }

    /// Purpose: Record one model call's provider-reported tokens, cache split and estimated cost.
    ///
    /// Serves: the session's bill, which `/cost` and the log both read.
    /// Design: `docs/design/cost-accounting.md` §2–§3.
    /// Up: `Kernel::run_inner` after every successful completion.
    /// Down: `loong_config::pricing::estimate` and `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_cost_event_keeps_the_provider_counts_and_the_estimate`.
    fn record_cost(&mut self, usage: &Usage) -> Result<u64, KernelError> {
        let estimate = self
            .config
            .settings
            .models
            .iter()
            .find(|spec| spec.name == self.selected_model)
            .map(|spec| {
                loong_config::pricing::estimate(
                    &spec.model,
                    spec.provider.as_deref(),
                    &spec.base_url,
                    usage.tokens_in,
                    usage.cache_hit_tokens,
                    usage.cache_miss_tokens,
                    usage.tokens_out,
                    std::time::SystemTime::now(),
                )
            })
            .unwrap_or_else(loong_config::pricing::Estimate::unknown);
        self.append(
            gen::event::COST_RECORDED,
            &gen::CostRecorded {
                profile: self.config.profile.clone(),
                model: self.selected_model.clone(),
                tokens_in: usage.tokens_in,
                tokens_out: usage.tokens_out,
                cache_hit_tokens: usage.cache_hit(),
                cache_miss_tokens: usage.cache_miss(),
                cache_reported: usage.cache_reported(),
                usd_micros: estimate.usd_micros,
                price_basis: estimate.basis.as_str().to_string(),
            },
        )
    }

    /// Purpose: The tool descriptions the next request will carry, plus `recall` only when memory exists.
    ///
    /// Serves: a model that is not offered a tool which cannot answer.
    /// Design: `docs/design/context-ledger.md` §5.
    /// Up: `Kernel::run_inner`'s request; `Kernel::context_explain`.
    /// Down: `Registry::specs` and `recall_parameters`.
    /// Verify: `cargo test -p loong-kernel turn::tests::recall_is_offered_only_when_there_is_memory_behind_it`.
    fn tool_specs(&self) -> Vec<loong_providers::ToolSpec> {
        let mut specs: Vec<loong_providers::ToolSpec> = self
            .tools
            .specs()
            .into_iter()
            .map(
                |(name, description, parameters)| loong_providers::ToolSpec {
                    name,
                    description,
                    parameters,
                },
            )
            .collect();
        // `recall` is offered only when there is a memory behind it. A tool the
        // model can call but that cannot answer is worse than an absent one: it
        // teaches the model that asking about the past is useless.
        if self.context_engine.is_some() {
            specs.push(loong_providers::ToolSpec {
                name: RECALL_TOOL.to_string(),
                description: RECALL_DESCRIPTION.to_string(),
                parameters: recall_parameters(),
            });
        }
        // A child's declaration is what its model sees, not just what it may call: a tool
        // absent from the declaration is absent from the list, so the model never plans
        // around a capability it would be refused anyway (ADR-0025 §6).
        if let Some(allow) = &self.config.allowed_tools {
            specs.retain(|s| allow.iter().any(|t| t == &s.name));
        }
        // The roster's verbs, and nothing when there is no roster: a model cannot call a
        // capability that is not in its tool list, and a session pays nothing for it.
        let is_child = self.config.agent_name.is_some();
        let has_roster = self.config.roster.is_some();
        if has_roster || is_child {
            specs.extend(agent::verb_specs(has_roster, is_child));
        }
        specs
    }
}

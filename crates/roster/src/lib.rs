//! Purpose: The roster format — the declarations that say which agents may exist, parsed and validated before any agent does.
//!
//! # Contract
//! - **Serves:** `loong-kernel`'s roster verbs, the CLI's `agents` command, and the roster event the log records.
//! - **Design:** `docs/design/multi-agent.md` §1-§2.
//! - **Upstream:** `crates/kernel/src/turn/agent.rs`, `crates/cli/src/agents.rs`.
//! - **Downstream:** nothing — the format depends on no other crate of ours, so a declaration can be validated without a session.
//! - **Verify:** `cargo test -p loong-roster`
//!
//! A roster is a **value**, not a file (ADR-0025): an ordered set of declarations,
//! a format version and a fingerprint of the normalized content. Where it came from
//! is a loader detail ([`source`]); what it may contain is not.
//!
//! One declaration per markdown file, YAML frontmatter above a prose body — the
//! shape `SKILL.md` established, reusing the idea rather than the reader, because a
//! declaration must refuse an unknown field and the skill reader cannot.
//!
//! Three rules carry the control this crate exists for:
//!
//! - **Unknown is fatal.** An unknown field, a bad name, a zero cap, an asymmetric
//!   edge: each is an error naming the file and the field. A typo that quietly
//!   produces a weaker agent is the worst outcome a format like this can have.
//! - **`main` is not a member.** It cannot be declared; it exists in every session
//!   and is the only agent that spawns.
//! - **Edges are symmetric.** A one-way `may_message` edge lets one agent interrupt
//!   another that cannot answer, which is an unbounded broadcast, not a conversation.

pub mod frontmatter;
pub mod source;
pub mod validate;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

/// Purpose: The declaration format this build knows. A file naming another one is refused.
/// Serves: `validate::declaration` and the fingerprint, so a format change is visible in the log.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: nothing — it is a constant.
/// Down: `validate::declaration` refuses an unknown `version`.
/// Verify: `cargo test -p loong-roster`.
pub const FORMAT_VERSION: u32 = 1;

/// Purpose: The name the parent agent always has, and the one a declaration may not take.
/// Serves: `validate::declaration` and the implicit `may_message` edge every agent has to it.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: nothing — it is a constant.
/// Down: `validate` refuses it as a `name` and expects it in `may_message`.
/// Verify: `cargo test -p loong-roster`.
pub const PARENT: &str = "main";

/// Purpose: Tool names that cannot write, so an agent built from them may share the tree.
/// Serves: `Roster::writes`, which derives isolation instead of asking a declaration for it.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: nothing — it is a constant, kept here because the format decides what it means.
/// Down: `Roster::writes` reads it; anything not listed is treated as a writer.
/// Verify: `cargo test -p loong-roster`.
pub const READ_ONLY_TOOLS: &[&str] = &["read_file", "grep", "glob", "web_fetch", "skill", "recall"];

/// Purpose: Why a declaration or a roster was refused.
/// Serves: every loader and validator in this crate, and the message a person reads.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: `frontmatter::split`, `frontmatter::parse`, `validate::declaration`, `validate::roster`.
/// Down: `Display` renders `source: field: message`; a caller collects them into a `Vec`.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Purpose: Which file or roster the problem is in.
    /// Serves: a person fixing several declarations at once.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: the loader that read the text.
    /// Down: `Display`.
    /// Verify: `cargo test -p loong-roster`.
    pub source: String,
    /// Purpose: The field name, when the problem is one field rather than the whole file.
    /// Serves: a message that points at the line to edit.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: the validator that found it.
    /// Down: `Display`.
    /// Verify: `cargo test -p loong-roster`.
    pub field: Option<String>,
    /// Purpose: What is wrong, in the words a person needs to fix it.
    /// Serves: the operator behind `loongagent agents`.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: the code that refused.
    /// Down: `Display`.
    /// Verify: `cargo test -p loong-roster`.
    pub message: String,
}

impl Error {
    /// Purpose: Build one error naming its file and field.
    /// Serves: every validator in this crate.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `frontmatter`, `validate`, `source`.
    /// Down: the `Vec<Error>` a caller reports.
    /// Verify: `cargo test -p loong-roster`.
    pub fn new(source: &str, field: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            source: source.to_string(),
            field: field.map(str::to_string),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    /// Purpose: Render one refusal as `source: field: message`.
    /// Contract: `docs/design/multi-agent.md` §1.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.field {
            Some(field) => write!(f, "{}: {}: {}", self.source, field, self.message),
            None => write!(f, "{}: {}", self.source, self.message),
        }
    }
}

/// Purpose: The hard caps a declaration puts on one child, all optional.
/// Serves: `Declaration`, the composed system prompt and the kernel's budget.
/// Design: `docs/design/multi-agent.md` §1 and §4.
/// Up: `validate::declaration` reads them from `limits`.
/// Down: `Kernel::spawn` maps them onto `budget_tokens`, `max_steps` and messages.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Limits {
    /// Purpose: Token budget for the child's whole session.
    /// Serves: `KernelConfig.budget_tokens` of the child.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `validate::declaration`.
    /// Down: the child's ledger.
    /// Verify: `cargo test -p loong-roster`.
    pub tokens: Option<u64>,
    /// Purpose: Model steps for the child's whole session.
    /// Serves: `KernelConfig.max_steps` of the child.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `validate::declaration`.
    /// Down: the child's step budget.
    /// Verify: `cargo test -p loong-roster`.
    pub steps: Option<usize>,
    /// Purpose: How many turns the child may be given in total.
    /// Serves: `message`, which is the only verb that can give a child extra turns.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: `agent.messaged` refusals and `stopped_by: messages`.
    /// Verify: `cargo test -p loong-roster`.
    pub messages: Option<usize>,
}

/// Purpose: One agent's declaration: who it is, what it may use, who it may address, what it costs.
/// Serves: `Roster`, the composed system prompt and every spawn.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: `validate::declaration`.
/// Down: `Roster::writes`, `Roster::get` and the kernel's prompt composition.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// Purpose: The format version this file was written against.
    /// Serves: refusing a file this build does not understand.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: nothing after validation.
    /// Verify: `cargo test -p loong-roster`.
    pub version: u32,
    /// Purpose: The name everything else refers to this agent by.
    /// Serves: `spawn`, `message` and the parent's catalogue.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: `Roster::get` and the roster's uniqueness check.
    /// Verify: `cargo test -p loong-roster`.
    pub name: String,
    /// Purpose: The one line that enters the parent's context.
    /// Serves: the catalogue in the parent's system prompt (ADR-0006 disclosure).
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: the kernel's catalogue.
    /// Verify: `cargo test -p loong-roster`.
    pub description: String,
    /// Purpose: The tools this agent may call, as an allowlist.
    /// Serves: the child's `Registry`, and `Roster::writes`.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: the child's tool list.
    /// Verify: `cargo test -p loong-roster`.
    pub tools: Vec<String>,
    /// Purpose: The read roots this agent's file tools are confined to; empty means unconfined.
    /// Serves: the child's confinement.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `validate::declaration`.
    /// Down: the file tools of the child.
    /// Verify: `cargo test -p loong-roster`.
    pub knowledge: Vec<PathBuf>,
    /// Purpose: A model name, or `None` for the session's own.
    /// Serves: the `ModelFactory` call at spawn.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration`.
    /// Down: the child's model.
    /// Verify: `cargo test -p loong-roster`.
    pub model: Option<String>,
    /// Purpose: The caps this child runs under.
    /// Serves: the child's budget and the caps quoted into its prompt.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `validate::declaration`.
    /// Down: `Kernel::spawn`.
    /// Verify: `cargo test -p loong-roster`.
    pub limits: Limits,
    /// Purpose: The agents this one may send a message to; `main` is implicit and always allowed.
    /// Serves: `message`, which refuses an undeclared edge.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `validate::declaration` and `validate::roster` (symmetry).
    /// Down: the `message` arm.
    /// Verify: `cargo test -p loong-roster`.
    pub may_message: Vec<String>,
    /// Purpose: The prose body: role, task, knowledge and what "done" looks like.
    /// Serves: the child's system prompt, alongside its caps.
    /// Design: `docs/design/multi-agent.md` §4.
    /// Up: `validate::declaration`.
    /// Down: `compose` in the kernel.
    /// Verify: `cargo test -p loong-roster`.
    pub body: String,
}

/// Purpose: Where a roster was read from, so the log can say what a run was declared by.
/// Serves: `roster.materialized` and the replacement rule between layers.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: `source`.
/// Down: `Source::label` and the event payload.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A directory in the workspace.
    Workspace(PathBuf),
    /// A user-level directory.
    User(PathBuf),
    /// An organization's mounted directory.
    Extra(PathBuf),
    /// A path named directly.
    Path(PathBuf),
    /// Text given in a prompt.
    Inline,
    /// Text read from standard input or another process.
    Stdin,
    /// Composed by the parent at run time, and approved by the person once.
    Generated,
}

impl Source {
    /// Purpose: A stable label for the event and the log.
    /// Serves: `roster.materialized` and `Source`'s `Display`-less tests.
    /// Design: `docs/design/multi-agent.md` §2.
    /// Up: a loader.
    /// Down: the event payload.
    /// Verify: `cargo test -p loong-roster`.
    pub fn label(&self) -> String {
        match self {
            Source::Workspace(p) => format!("workspace:{}", p.display()),
            Source::User(p) => format!("user:{}", p.display()),
            Source::Extra(p) => format!("extra:{}", p.display()),
            Source::Path(p) => format!("path:{}", p.display()),
            Source::Inline => "inline".to_string(),
            Source::Stdin => "stdin".to_string(),
            Source::Generated => "generated".to_string(),
        }
    }
}

/// Purpose: A materialized roster: its id, its declarations, where they came from and a content fingerprint.
/// Serves: the kernel's four verbs and the `agents` command.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: `source::materialize`.
/// Down: `spawn`, `message` and the parent's catalogue.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Roster {
    /// Purpose: `roster-<fingerprint prefix>`, cited by every spawn.
    /// Serves: `agent.spawned` and the approval memory keyed by roster.
    /// Design: `docs/design/multi-agent.md` §2.
    /// Up: `source::materialize`.
    /// Down: the event payload.
    /// Verify: `cargo test -p loong-roster`.
    pub id: String,
    /// Purpose: The declarations, sorted by name so the fingerprint does not depend on file order.
    /// Serves: `get`, `names` and the catalogue.
    /// Design: `docs/design/multi-agent.md` §2.
    /// Up: `validate::roster` (which sorts).
    /// Down: the verbs.
    /// Verify: `cargo test -p loong-roster`.
    pub declarations: Vec<Declaration>,
    /// Purpose: The layers this roster was assembled from.
    /// Serves: `roster.materialized`.
    /// Design: `docs/design/multi-agent.md` §2.
    /// Up: `source::load_roots`.
    /// Down: the event payload.
    /// Verify: `cargo test -p loong-roster`.
    pub sources: Vec<Source>,
    /// Purpose: A hex digest of the normalized declarations.
    /// Serves: the one-human-nod-per-fingerprint rule and the roster id.
    /// Design: `docs/design/multi-agent.md` §2.
    /// Up: `source::materialize`.
    /// Down: the approval memory.
    /// Verify: `cargo test -p loong-roster`.
    pub fingerprint: String,
}

impl Roster {
    /// Purpose: The declaration for one name, if the roster holds it.
    /// Serves: `spawn` and `message`, which must refuse a name that was not declared.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: a materialized roster.
    /// Down: the verbs.
    /// Verify: `cargo test -p loong-roster`.
    pub fn get(&self, name: &str) -> Option<&Declaration> {
        self.declarations.iter().find(|d| d.name == name)
    }

    /// Purpose: Every declared name, in the roster's order.
    /// Serves: the error that lists what does exist when a spawn names something else.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: a materialized roster.
    /// Down: the `spawn` refusal.
    /// Verify: `cargo test -p loong-roster`.
    pub fn names(&self) -> Vec<&str> {
        self.declarations.iter().map(|d| d.name.as_str()).collect()
    }

    /// Purpose: Whether an agent built from this declaration may write the workspace.
    /// Serves: the write slot and the lease, which are derived rather than declared.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: nothing but the declaration.
    /// Down: `spawn`'s slot decision.
    /// Verify: `cargo test -p loong-roster`.
    pub fn writes(declaration: &Declaration) -> bool {
        declaration
            .tools
            .iter()
            .any(|t| !READ_ONLY_TOOLS.contains(&t.as_str()))
    }
}

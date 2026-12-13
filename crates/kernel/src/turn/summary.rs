//! Purpose: Turn this turn's events into the facts a summary needs, and write the one summary row a turn is allowed.
//!
//! Serves: "the model writes what needs understanding, the program writes what can be
//! counted" — so a summary never claims a file was changed when it was not (ADR-0024).
//!
//! # Contract
//! - **Design:** `docs/context/data-model.md` §5.6;
//!   `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10 and §11.
//! - **Upstream:** `Kernel::finish_turn_memory`, called by `Kernel::run` for every way a
//!   turn can end; `Kernel::note_tool_call` fills the facts as the calls happen.
//! - **Downstream:** `ContextEngine::record_turn_summary`, and the `memory.turn_summarized`
//!   event.
//! - **Verify:** `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.

use super::memory_block::TurnMemory;
use super::Kernel;
use crate::KernelError;
use loong_context::TurnSummary;
use loong_schema::generated as gen;

/// What a turn did, counted from its own events rather than recalled by a model.
///
/// Purpose: Hold the four facts a summary line needs — which interval it covers, which
/// files it touched, which commands and tests it ran — so the model is never asked to
/// remember them. ADR-0017 §4 measured that a small model gets `status` wrong; the answer
/// is not a better prompt but not asking.
///
/// Serves: `Kernel::finish_turn_memory`, which puts them beside the model's words.
/// Design: `docs/context/data-model.md` §5.6.
/// Up: `Kernel::note_tool_call` and `Kernel::begin_turn`.
/// Down: `TurnSummary::files`, `commands`, `tests` and the two sequence ends.
/// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
#[derive(Debug, Default, Clone)]
pub(super) struct TurnFacts {
    /// Which turn of the session this is, counting user messages from 1.
    pub turn: u64,
    /// The `message.appended` seq that opened the turn.
    pub seq_from: u64,
    /// Files the turn wrote or edited, in the order it first touched them.
    pub files: Vec<String>,
    /// Commands it ran.
    pub commands: Vec<String>,
    /// The subset of those commands that were tests.
    pub tests: Vec<String>,
}

impl TurnFacts {
    /// Purpose: Start a fresh turn, at the seq its user message was written on.
    ///
    /// Serves: an interval that covers exactly this turn, so a lift can cite it.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Kernel::record_user`.
    /// Down: the next `finish_turn_memory`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
    pub fn begin(&mut self, turn: u64, seq_from: u64) {
        *self = TurnFacts {
            turn,
            seq_from,
            ..TurnFacts::default()
        };
    }

    /// Purpose: Count one tool call into the facts, if it is the kind of call a summary names.
    ///
    /// Serves: `files`/`commands`/`tests` being a by-product of the turn rather than a
    /// second thing for the model to remember.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Kernel::note_tool_call`, once per call.
    /// Down: `TurnFacts::files`, `commands` and `tests`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
    ///
    /// Contract: `edit_file`/`write_file`/`read_file` contribute the path they name;
    /// `shell` contributes its command, and a command containing `test` also lands in
    /// `tests`; anything else is ignored. Duplicates are dropped, order is first-seen.
    pub fn note(&mut self, tool: &str, args: &serde_json::Value) {
        match tool {
            "edit_file" | "write_file" | "read_file" => {
                if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                    push_once(&mut self.files, path);
                }
            }
            "shell" => {
                if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
                    push_once(&mut self.commands, command);
                    if command.contains("test") {
                        push_once(&mut self.tests, command);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Purpose: Append a value unless it is already there, so a repeated call does not repeat.
///
/// Contract: first occurrence wins; the order is the order the turn did things.
fn push_once(list: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if value.is_empty() || list.iter().any(|seen| seen == value) {
        return;
    }
    list.push(value.to_string());
}

/// How many changed files a skeleton's title names before it stops counting them.
///
/// A skeleton exists for the turn the model did not summarise, so it is only worth
/// writing if it is smaller than the turn it stands in for. Measured on a real session,
/// joining every path a turn had read made one skeleton 79,527 characters — larger than
/// the history it replaced, which is the opposite of a summary. The whole list stays in
/// the sidecar row and the log; the title names a few and counts the rest.
const SKELETON_MAX_FILES: usize = 5;

/// Purpose: Name a turn in one bounded line, for the skeleton of a turn nobody summarised.
///
/// Serves: the fallback L1 — a turn the model did not account for still gets an address,
/// but a small one, so replacing its text is always a net win.
/// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
/// Up: `Kernel::write_skeleton_summary`.
/// Down: the skeleton row's `title`; the whole file list stays in the sidecar and the log.
/// Verify: `cargo test -p loong-kernel turn::tests::a_turn_without_a_memory_block_still_gets_a_skeleton_row`.
///
/// Contract: names at most `SKELETON_MAX_FILES` paths and counts the remainder; an empty
/// file list gives the bare turn number. Never guesses a conclusion.
fn skeleton_title(turn: u64, files: &[String]) -> String {
    if files.is_empty() {
        return format!("第 {turn} 轮");
    }
    let shown: Vec<&str> = files
        .iter()
        .take(SKELETON_MAX_FILES)
        .map(String::as_str)
        .collect();
    let listed = shown.join(" ");
    match files.len() > SKELETON_MAX_FILES {
        true => format!("第 {turn} 轮，动过 {listed} 等 {} 个文件", files.len()),
        false => format!("第 {turn} 轮，动过 {listed}"),
    }
}

impl Kernel {
    /// Purpose: Write this turn's summary — the model's words plus the counted facts — and
    /// announce it.
    ///
    /// Serves: a turn that always leaves one honest line behind, whether or not the model
    /// cooperated, so the memory never silently loses a turn.
    /// Design: `docs/context/data-model.md` §5.6; `docs/context/pipeline.md` §9.
    /// Up: `Kernel::run`, on the way out of every turn.
    /// Down: `Kernel::absorb_memory_block`'s stash, `ContextEngine::record_turn_summary`,
    /// `Kernel::append` with `memory.turn_summarized`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
    ///
    /// Contract: does nothing when the engine is off — that switch is an org saying "this
    /// deployment may not summarise", and it must not be worked around. A model block that
    /// is missing or unreadable yields a skeleton flagged `degraded`; the turn still
    /// succeeds either way, because a thin memory is not a failed turn.
    pub(super) fn finish_turn_memory(&mut self, seq_to: u64) -> Result<Option<u64>, KernelError> {
        match self.take_turn_memory() {
            Some(memory) => self.write_summary(memory, seq_to, false),
            // No block. That is a fallback, not a failure: write the skeleton.
            None => self.write_skeleton_summary(seq_to),
        }
    }

    /// Purpose: Write the summary row for a turn that has no usable model block.
    ///
    /// Serves: the degradation path — the facts still land, so a lift still has a line and
    /// `recall` still has an address.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Kernel::finish_turn_memory`.
    /// Down: `Kernel::write_summary`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_without_a_memory_block_still_gets_a_skeleton_row`.
    ///
    /// Contract: the title names the work and never a conclusion — a skeleton that guessed
    /// would be the model's error with the model's authority removed.
    fn write_skeleton_summary(&mut self, seq_to: u64) -> Result<Option<u64>, KernelError> {
        if self.context_engine.is_none() || self.turn_facts.seq_from == 0 {
            return Ok(None);
        }
        let title = skeleton_title(self.turn_facts.turn, &self.turn_facts.files);
        self.memory_degraded = Some("模型没写轮摘要，已按事件生成骨架".to_string());
        self.write_summary(
            TurnMemory {
                title,
                ..TurnMemory::default()
            },
            seq_to,
            true,
        )
    }

    /// Purpose: Store one summary and announce it.
    ///
    /// Serves: the single write path, so the row and the event cannot disagree.
    /// Design: `docs/context/data-model.md` §5.6; `docs/context/pipeline.md` §9.
    /// Up: `Kernel::finish_turn_memory` and `Kernel::write_skeleton_summary`.
    /// Down: `ContextEngine::record_turn_summary`, `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_turn_summary_is_announced_in_the_log`.
    ///
    /// Contract: a turn that never recorded its user message has no interval to cite and
    /// writes nothing; a store that refuses the row degrades the memory and leaves the
    /// turn's success alone.
    fn write_summary(
        &mut self,
        memory: TurnMemory,
        seq_to: u64,
        degraded: bool,
    ) -> Result<Option<u64>, KernelError> {
        let Some(engine) = self.context_engine.as_mut() else {
            return Ok(None);
        };
        let facts = self.turn_facts.clone();
        if facts.seq_from == 0 {
            return Ok(None);
        }
        let summary = TurnSummary {
            turn: facts.turn,
            seq_from: facts.seq_from,
            seq_to,
            title: memory.title.clone(),
            body: memory.body(),
            clues: memory.clues.clone(),
            files: facts.files.clone(),
            commands: facts.commands.clone(),
            tests: facts.tests.clone(),
            degraded,
        };
        let tokens = match engine.record_turn_summary(&summary) {
            Ok(tokens) => tokens,
            Err(reason) => {
                // The turn already happened; a store that refuses the row must not undo it.
                self.memory_degraded = Some(format!("写入轮摘要失败：{reason}"));
                return Ok(None);
            }
        };
        let seq = self.append(
            gen::event::MEMORY_TURN_SUMMARIZED,
            &gen::MemoryTurnSummarized {
                turn: summary.turn,
                title: summary.title.clone(),
                seq_from: summary.seq_from,
                seq_to: summary.seq_to,
                tokens,
                degraded,
            },
        )?;
        if let Some(reason) = self.memory_degraded.clone() {
            self.append(gen::event::MEMORY_DEGRADED, &gen::MemoryDegraded { reason })?;
        }
        Ok(Some(seq))
    }
}

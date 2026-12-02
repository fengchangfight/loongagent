//! Purpose: Read and strip the `<memory>` block a reply ends with: the turn summary the chat model writes for itself, which never reaches the context.
//!
//! Serves: a memory that costs no extra call and no extra latency, because the model
//! writes it while its own turn is still in front of it (ADR-0024).
//!
//! # Contract
//! - **Design:** `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10;
//!   `docs/context/data-model.md` §5.6 keeps the fields the store receives.
//! - **Upstream:** `Kernel::absorb_memory_block`, called from the two places a model's
//!   reply is recorded (`turn/loop.rs`).
//! - **Downstream:** `TurnMemory`, which the kernel later hands to
//!   `ContextEngine::record_turn_summary`.
//! - **Verify:** `cargo test -p loong-kernel turn::tests::memory_block` ·
//!   `./scripts/check.sh`.

use super::Kernel;

/// The opening tag a reply ends its memory block with.
///
/// Purpose: Name the tag once so the writer (the system prompt) and the reader agree.
/// Serves: `split_memory_block`, and the prompt line that asks the model to write it.
/// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
/// Up: `split_memory_block`.
/// Down: the model's reply text.
/// Verify: `cargo test -p loong-kernel turn::tests::memory_block_is_stripped_from_the_reply`.
const OPEN: &str = "<memory>";

/// The closing tag of the block.
///
/// Purpose: The block's other delimiter, kept beside [`OPEN`] so they cannot drift.
/// Serves: `split_memory_block`.
/// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
/// Up: `split_memory_block`.
/// Down: the model's reply text.
/// Verify: `cargo test -p loong-kernel turn::tests::the_last_memory_block_wins`.
const CLOSE: &str = "</memory>";

/// One turn's summary, as the model wrote it.
///
/// Purpose: Carry the five fields that need understanding, and nothing a program can
/// compute — `files`, `commands` and `tests` are filled from the turn's own events, and
/// `seq` from the log, because a model that is asked to copy a list of facts will get
/// one of them wrong (ADR-0017 §4).
///
/// Serves: `ContextEngine::record_turn_summary`, which renders it into the `level = 1`
/// summary row.
/// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10;
/// `docs/context/data-model.md` §5.6.
/// Up: `Kernel::take_turn_memory`.
/// Down: the sidecar's `summary` row, and the summary line a lift shows.
/// Verify: `cargo test -p loong-kernel turn::tests::memory_block_is_stripped_from_the_reply`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TurnMemory {
    /// What this turn was about, in one line — the headline of the summary ridge.
    pub title: String,
    /// What was done: the edits, the commands, the outcome.
    pub did: String,
    /// What was concluded, stated as a fact rather than a description of the work.
    pub conclusion: String,
    /// The approach that was turned down, and why — the field that stops a repeat.
    pub rejected: String,
    /// What is still open, so the next turn does not have to rediscover it.
    pub open: String,
    /// Extra search words: synonyms, English names, module and tool names.
    pub clues: Vec<String>,
}

impl TurnMemory {
    /// Purpose: True when the model wrote enough for the summary to be worth keeping.
    ///
    /// Serves: `split_memory_block`, which reports a title-less block as a failed attempt.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
    /// Up: `split_memory_block`.
    /// Down: `TurnMemory`, and the `degraded` flag beside it.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_malformed_memory_block_degrades_instead_of_failing`.
    ///
    /// Contract: a block with no `title` is treated as not written.
    pub(super) fn is_usable(&self) -> bool {
        !self.title.trim().is_empty()
    }

    /// Purpose: The body the sidecar stores, in the fixed order the ridge renders.
    ///
    /// Serves: `ContextEngine::record_turn_summary`, which puts it in the `level = 1` row.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Kernel::take_turn_memory`'s callers.
    /// Down: `TurnSummary::body`.
    /// Verify: `cargo test -p loong-kernel turn::tests::memory_block_is_stripped_from_the_reply`.
    ///
    /// Contract: one `field: value` line per non-empty field, and a `clues:` line
    /// joined by spaces; empty fields are left out rather than stored as blanks.
    pub(super) fn body(&self) -> String {
        let mut lines = Vec::new();
        for (name, value) in [
            ("did", &self.did),
            ("conclusion", &self.conclusion),
            ("rejected", &self.rejected),
            ("open", &self.open),
        ] {
            if !value.trim().is_empty() {
                lines.push(format!("{name}: {}", one_line(value)));
            }
        }
        if !self.clues.is_empty() {
            lines.push(format!("clues: {}", self.clues.join(" ")));
        }
        lines.join("\n")
    }
}

/// Purpose: Squash a field onto one line so a stored summary stays one `field:` per line.
///
/// Contract: every run of whitespace becomes one space; the ends are trimmed.
fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Purpose: Read and remove the `<memory>` block at the end of a reply.
///
/// Serves: a reply the person sees as they wrote it, and a summary the kernel keeps.
/// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
/// Up: `Kernel::absorb_memory_block`.
/// Down: `TurnMemory`, and the clean text the caller records.
/// Verify: `cargo test -p loong-kernel turn::tests::memory_block`.
///
/// Contract: the block is the text between the **last** [`OPEN`] and the last [`CLOSE`]
/// after it. Everything else is正文 and is returned unchanged. A block whose fields are
/// all empty returns `None` with `true` in the third slot — the model tried and failed,
/// which is worth reporting but not worth failing the turn over.
pub(super) fn split_memory_block(text: &str) -> (String, Option<TurnMemory>, bool) {
    let Some(open) = text.rfind(OPEN) else {
        return (text.to_string(), None, false);
    };
    let after_open = open + OPEN.len();
    let Some(close_rel) = text[after_open..].find(CLOSE) else {
        // An unclosed tag is a malformed attempt: strip it to the end rather than
        // showing the person the model's scaffolding.
        let clean = text[..open].trim_end().to_string();
        return (clean, None, true);
    };
    let close = after_open + close_rel;
    let block = &text[after_open..close];
    // Catches the earlier blocks too, so only one `<memory>` ever reaches the log.
    let clean = format!("{}{}", &text[..open], &text[close + CLOSE.len()..])
        .trim_end()
        .to_string();

    let mut mem = TurnMemory::default();
    let mut any_field = false;
    for line in block.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        any_field = true;
        match name.trim().to_ascii_lowercase().as_str() {
            "title" => mem.title = one_line(value),
            "did" => mem.did = one_line(value),
            "conclusion" => mem.conclusion = one_line(value),
            "rejected" => mem.rejected = one_line(value),
            "open" | "open_questions" => mem.open = one_line(value),
            "clues" | "alias" | "aliases" => {
                mem.clues = value
                    .split([' ', ',', '，', '、', ';', '；'])
                    .map(str::trim)
                    .filter(|word| !word.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    if !any_field {
        return (clean, None, true);
    }
    if !mem.is_usable() {
        return (clean, None, true);
    }
    (clean, Some(mem), false)
}

impl Kernel {
    /// Purpose: Take the memory block out of a model reply, keeping it only when the reply
    /// ends the turn.
    ///
    /// Serves: one place that decides what counts as this turn's summary, so a block
    /// written mid-tool-loop can never be mistaken for the turn's own account of itself.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §5.
    /// Up: `turn/loop.rs` at the two sites that record a model reply.
    /// Down: `split_memory_block`, and `Kernel::turn_memory`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_user_never_sees_the_memory_block`.
    ///
    /// Contract: with `final_reply` false the block is dropped (the turn has not ended, so
    /// it has no summary yet); with it true the block is stashed for the turn's end. The
    /// returned text is what the caller records and shows.
    pub(super) fn absorb_memory_block(&mut self, text: &str, final_reply: bool) -> String {
        let (clean, mem, degraded) = split_memory_block(text);
        if final_reply {
            if degraded {
                self.memory_degraded = Some("模型写了摘要块但读不出字段".to_string());
            }
            if mem.is_some() {
                self.turn_memory = mem;
            }
        }
        clean
    }

    /// Purpose: Hand over the turn's summary once, so the turn's end records it exactly once.
    ///
    /// Serves: `Kernel::finish_turn_memory`, which must not write the same summary twice.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10.
    /// Up: the turn tests, and `finish_turn_memory`.
    /// Down: `TurnMemory`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_user_never_sees_the_memory_block`.
    pub(crate) fn take_turn_memory(&mut self) -> Option<TurnMemory> {
        self.turn_memory.take()
    }
}

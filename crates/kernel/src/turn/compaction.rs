//! Purpose: Keep the prompt inside its ceiling: clear stale tool output first, drop whole exchanges only with the engine off, and explain what the request will carry.
//!
//! Serves: a long session that keeps working without silently losing the prompt being
//! answered or the map that says where it stands (ADR-0006, ADR-0017).
//!
//! # Contract
//! - **Design:** `docs/design/context-ledger.md` §3–§4, §6.
//! - **Upstream:** `Kernel::run_inner` calls `refresh_memory`、`age_tool_outputs`、`compact_if_needed` and, once per turn, `seat_map`; `crates/server` reads `context_explain`.
//! - **Downstream:** `Ledger::clear_tool_outputs`, `Ledger::forget`,
//!   `ContextEngine::refresh` and `ContextEngine::map_text`.
//! - **Verify:** `cargo test -p loong-kernel turn::tests::compaction_clears_stale_tool_output_before_dropping_anything` · `./scripts/check.sh`.

use super::recall::split_terms;
use super::*;

/// Purpose: The budget a model gets when nobody set one: a quarter of its window, floored at 32k and capped at 100k.
///
/// Serves: `Kernel::effective_budget`, so a million-token window is not a licence to grow to a million.
/// Design: `docs/superpowers/specs/2026-10-28-token-efficiency-design.md` §4.1.
/// Up: `Kernel::effective_budget` and the turn tests.
/// Down: no callee; it returns a number.
/// Verify: `cargo test -p loong-kernel turn::tests::a_default_budget_is_derived_from_the_window`.
pub(super) fn default_budget(window: u64) -> u64 {
    (window / 4).clamp(32_000, 100_000)
}

/// Purpose: How many of the newest tokens compaction keeps verbatim; `None` when no window can reach the ceiling.
///
/// Serves: `Kernel::compact_if_needed`, choosing a window a pass can actually land under.
/// Design: `docs/design/flows/context-compaction.md` §1.
/// Up: `Kernel::compact_if_needed` and the turn tests.
/// Down: no callee; it returns a number.
/// Verify: `cargo test -p loong-kernel turn::tests::the_window_shrinks_to_half_the_room_the_history_leaves`.
///
/// The configured `keep_newest_tokens` is a wish, not a right. A session whose
/// prompt, assistant text and tool-call arguments already fill most of the ceiling
/// has less than that to spend on verbatim tool output, and a window fixed above
/// what is left puts the *floor* of clearing over the ceiling: every pass would
/// clear a sliver, stay over, and the thrash guard would stop the turn three
/// passes later — and a fresh turn starts from the same context. `room` is what
/// the ceiling leaves above the history that cannot be cleared, and half of it is
/// kept so a pass leaves headroom for the steps that follow. When the room is
/// gone, no window fits and the caller must not clear at all.
pub(super) fn keep_window(
    configured: u64,
    ceiling: u64,
    total: u64,
    clearable: u64,
) -> Option<u64> {
    let room = ceiling.saturating_sub(total.saturating_sub(clearable));
    if room < 2 {
        return None;
    }
    Some(configured.min(ceiling / 2).min(room / 2))
}

/// How many words a stub may carry. Enough to search with, few enough that the stub
/// is still a fraction of the exchange it replaces.
pub(super) const STUB_MAX_CLUES: usize = 12;

/// How much of the request a stub keeps as its title.
pub(super) const STUB_TITLE_CHARS: usize = 60;

/// How long one clue may be. `split_terms` splits on whitespace and a few
/// punctuation marks, so a URL, a log line or a base64 blob arrives as one "word";
/// without this a stub can be as large as the exchange it replaced.
pub(super) const STUB_CLUE_CHARS: usize = 24;

/// How many changed files a stub names, newest first.
pub(super) const STUB_MAX_FILES: usize = 4;

/// How many verification commands a stub names.
pub(super) const STUB_MAX_COMMANDS: usize = 2;

/// Purpose: The one marker text both clearing paths write into a cleared tool message.
///
/// Serves: `Kernel::age_tool_outputs` and `Kernel::splice_cleared`, so message and ledger never disagree.
/// Design: `docs/design/context-ledger.md` §4.
/// Up: `Kernel::age_tool_outputs`, `Kernel::splice_cleared` and `Kernel::compact_if_needed`.
/// Down: no callee; it returns the text.
/// Verify: `cargo test -p loong-kernel turn::tests::compaction_clears_stale_tool_output_before_dropping_anything`.
fn marker_for_cleared_output(entry: &crate::ledger::Entry) -> String {
    format!(
        "[output of {} cleared to save context — re-run the command if you need it again]",
        entry.source
    )
}

impl Kernel {
    /// Purpose: The wire view of what the next request will carry, and why.
    ///
    /// Serves: a context panel that answers tokens, categories, entries, tools and memory state without changing anything.
    /// Design: `docs/design/context-ledger.md` §6.
    /// Up: `crates/server`'s `context.explain` handler; the turn tests.
    /// Down: `Ledger::{total_tokens, budget, tokens_by_category, entries}`, `Kernel::tool_specs`, `Index::kinds` and `ContextEngine::memory_status`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_context_view_says_what_the_next_request_will_carry`.
    pub fn context_explain(&self) -> gen::ContextExplain {
        let by_category = self.ledger.tokens_by_category();
        let mut categories: Vec<gen::ContextCategory> = by_category
            .into_iter()
            .map(|(category, tokens)| gen::ContextCategory {
                category: category.to_string(),
                tokens,
            })
            .collect();
        // Largest first: the panel's job is to show where the budget went.
        categories.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.category.cmp(&b.category)));
        // The memory's own state, reported rather than inferred. With no engine the
        // trigger is 0 and every count is 0 — the surface must never have to guess
        // "off" from "the ledger happens to hold no cognitive map yet", because a new
        // session's first turns look exactly like that.
        let (
            memory_degraded,
            memory_layers,
            memory_restructure_at_percent,
            memory_restructure_target_percent,
            memory_ridge_lines,
            memory_verbatim_turns,
        ) = match self.context_engine.as_ref() {
            None => (String::new(), Vec::new(), 0, 0, 0, 0),
            Some(engine) => {
                let status = engine.memory_status();
                (
                    status.degraded,
                    status
                        .layers
                        .into_iter()
                        .map(|layer| gen::ContextLayer {
                            level: layer.level,
                            scope: layer.scope.to_string(),
                            count: layer.count,
                            tokens: layer.tokens,
                        })
                        .collect(),
                    status.restructure_at_percent,
                    status.restructure_target_percent,
                    status.ridge_lines,
                    status.verbatim_turns,
                )
            }
        };
        gen::ContextExplain {
            context_tokens: self.ledger.total_tokens(),
            budget_tokens: self.effective_budget().unwrap_or(0),
            messages: self.messages.len() as u64,
            tools: self.tool_specs().len() as u64,
            // Read from the derived index rather than a counter, so a resumed session
            // reports its whole history.
            compactions: self
                .index
                .kinds()
                .map(|kinds| {
                    kinds
                        .iter()
                        .filter(|k| k.kind == gen::event::COMPACTION_APPLIED)
                        .map(|k| k.count)
                        .sum()
                })
                .unwrap_or(0),
            entries: self
                .ledger
                .entries()
                .iter()
                .map(|entry| gen::ContextEntry {
                    id: entry.id,
                    category: entry.category.as_str().to_string(),
                    source: entry.source.clone(),
                    tokens: entry.tokens,
                    lifetime: match entry.lifetime {
                        Lifetime::Turn => "turn".to_string(),
                        Lifetime::Session => "session".to_string(),
                        Lifetime::Persistent => "persistent".to_string(),
                    },
                    pinned: entry.pinned,
                    cleared: entry.cleared,
                })
                .collect(),
            categories,
            memory_degraded,
            memory_layers,
            memory_restructure_at_percent,
            memory_restructure_target_percent,
            memory_ridge_lines,
            memory_verbatim_turns,
        }
    }

    /// Purpose: Clear tool output older than the keep window before the request grows, not only at the ceiling.
    ///
    /// Serves: a steady-state context instead of one that climbs until compaction fires.
    /// Design: `docs/superpowers/specs/2026-10-28-token-efficiency-design.md` §4.2.
    /// Up: `Kernel::run_inner`, once per step before `compact_if_needed`.
    /// Down: `Ledger::tool_output_tokens`, `Ledger::clear_tool_outputs` and `Kernel::append`.
    /// Verify: `cargo test -p loong-kernel turn::tests::tool_output_ages_before_any_ceiling_is_crossed` · `cargo test -p loong-kernel turn::tests::aging_leaves_headroom_below_the_line_that_triggered_it`.
    pub(super) fn age_tool_outputs(
        &mut self,
        events: &mut Vec<u64>,
    ) -> Result<Option<(u64, u64)>, KernelError> {
        let keep = self.config.keep_newest_tokens;
        if self.ledger.tool_output_tokens() <= keep {
            return Ok(None);
        }
        let before = self.ledger.total_tokens();
        // Clear to half the line that triggered this pass, never to the line
        // itself. A pass that stops at the line leaves no headroom: the next tool
        // result crosses it again, so one pass runs per read. That costs more than
        // the tokens it frees, because a pass rewrites tool messages in the middle
        // of the conversation, and the provider's cache is a prefix matching
        // byte for byte — everything after the first rewritten message is re-read
        // at full price. A recorded session shows the shape: eight passes, most of
        // them clearing one or two outputs, and every request that followed one of
        // them matched only the system prompt. Halving the target gives the next
        // reads room before the line is crossed again, so the same history costs
        // one cache miss per two reads instead of one per read.
        let target = keep / 2;
        let cleared = self
            .ledger
            .clear_tool_outputs(target, marker_for_cleared_output);
        if cleared.cleared.is_empty() {
            return Ok(None);
        }
        self.splice_cleared(&cleared);
        let after = self.ledger.total_tokens();
        events.push(self.append(
            gen::event::COMPACTION_APPLIED,
            &gen::CompactionApplied {
                tokens_before: before,
                tokens_after: after,
                // The window this pass actually left verbatim, which is what a
                // replay must reproduce; it is no longer the line it crossed.
                kept_tokens: target,
                cleared_tool_outputs: cleared.cleared.len() as u64,
                dropped_messages: 0,
                summary: format!(
                    "aged {} tool output(s) older than the newest {target} tokens: {before} -> {after} tokens",
                    cleared.cleared.len()
                ),
            },
        )?);
        Ok(Some((before, after)))
    }

    /// Purpose: Put the cleared markers into the live conversation, matching the ledger's entries by id.
    ///
    /// Serves: both clearing paths, which must leave the same text in the message and the ledger.
    /// Design: `docs/design/context-ledger.md` §4.
    /// Up: `Kernel::compact_if_needed` and `Kernel::age_tool_outputs`.
    /// Down: `Kernel::entry_of` and `ChatMessage::Tool`.
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_clears_stale_tool_output_before_dropping_anything`.
    fn splice_cleared(&mut self, cleared: &crate::ledger::ClearReport) {
        for entry in &cleared.cleared {
            if let Some(index) = self.entry_of.iter().position(|id| *id == Some(entry.id)) {
                let call_id = match &self.messages[index] {
                    ChatMessage::Tool { call_id, .. } => call_id.clone(),
                    _ => continue,
                };
                self.messages[index] = ChatMessage::Tool {
                    call_id,
                    output: marker_for_cleared_output(entry),
                };
            }
        }
    }

    /// Purpose: Refresh the layered memory's deterministic layers; seating the map is `seat_map`'s job.
    ///
    /// Serves: `Kernel::run_inner`, which keeps the memory current without moving the prompt prefix.
    /// Design: `docs/superpowers/specs/2026-10-28-token-efficiency-design.md` §4.3.
    /// Up: `Kernel::run_inner`, once per step and once before the loop.
    /// Down: `ContextEngine::refresh`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_request_prefix_is_append_only_within_a_turn`.
    pub(super) fn refresh_memory(&mut self) {
        if let Some(engine) = self.context_engine.as_mut() {
            engine.refresh();
        }
    }

    /// Purpose: Seat the pinned L4 map once per turn and after a clearing pass, so the request prefix does not move between steps.
    ///
    /// Serves: a stable prefix for the provider's cache without giving up the map.
    /// Design: `docs/superpowers/specs/2026-10-28-token-efficiency-design.md` §4.3.
    /// Up: `Kernel::run_inner`, before the first request and after a clearing pass.
    /// Down: `ContextEngine::map_text`, `Ledger::replace` and `Ledger::add`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_request_prefix_is_append_only_within_a_turn`.
    pub(super) fn seat_map(&mut self) {
        let Some(engine) = self.context_engine.as_mut() else {
            return;
        };
        let Some(text) = engine.map_text() else {
            return;
        };
        match (self.map_entry, self.map_index) {
            (Some(entry), Some(index)) if index < self.messages.len() => {
                // An unchanged map is not rewritten: the block sits before the
                // conversation, so a write with the same text would still discard the
                // provider's cache for no gain.
                if let ChatMessage::System { text: current } = &self.messages[index] {
                    if current == &text {
                        return;
                    }
                }
                self.messages[index] = ChatMessage::System { text: text.clone() };
                self.ledger.replace(entry, &text);
            }
            _ => {
                let entry = self.ledger.add(
                    Category::CognitiveMap,
                    "context-engine:L4",
                    &text,
                    Lifetime::Session,
                    // Pinned: the map is the one block whose value is that it is
                    // always there. An evictable map is a map that disappears
                    // exactly when the context is under pressure, which is when it
                    // is worth the most.
                    true,
                );
                // After all leading system blocks (prompt, instructions), before the
                // conversation.
                let at = self
                    .messages
                    .iter()
                    .take_while(|m| matches!(m, ChatMessage::System { .. }))
                    .count();
                self.messages.insert(at, ChatMessage::System { text });
                self.entry_of.insert(at, Some(entry));
                self.map_entry = Some(entry);
                self.map_index = Some(at);
            }
        }
    }

    /// Purpose: The budget the next request is measured against: the person's, or the window's quarter.
    ///
    /// Serves: `input_ceiling` and `context_explain`, which must agree on one number.
    /// Design: `docs/superpowers/specs/2026-10-28-token-efficiency-design.md` §4.1.
    /// Up: `Kernel::input_ceiling` and `Kernel::context_explain`.
    /// Down: `Ledger::budget`, `Kernel::current_window` and `default_budget`.
    /// Verify: `cargo test -p loong-kernel turn::tests::an_explicit_budget_wins_over_the_derived_one`.
    fn effective_budget(&self) -> Option<u64> {
        self.ledger
            .budget()
            .or_else(|| self.current_window().map(default_budget))
    }

    /// Purpose: How much input one request may carry now: the stricter of the budget and the model window.
    ///
    /// Serves: compaction firing before a provider refuses the prompt.
    /// Design: `docs/design/context-ledger.md` §3.
    /// Up: `Kernel::compact_if_needed`.
    /// Down: `Ledger::budget`, `current_window` and `KernelConfig.compact_at_percent` / `reserved_context_size`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_models_window_bounds_the_context_when_no_budget_does`.
    /// How much input one request may carry, right now.
    ///
    /// Two ceilings, and the stricter wins because either one overflowing ends the same
    /// way. The **budget** is what a person or a pack chose: a cap on the input of **one
    /// request**, which it reaches at `compact_at_percent` of itself. The **window** is what
    /// the model can physically hold, and it is reached when the room left for the answer
    /// drops below the reserve. `None` from both means nothing bounds the context — which is
    /// a thing the CLI says out loud, because it means compaction never runs.
    ///
    /// Neither is a cumulative quota. What is measured is `ledger.total_tokens()`: the size
    /// of the prompt about to be sent, kept history included. Twenty calls in one turn are
    /// twenty measurements of a context, not twenty terms in a sum — a session is free to
    /// spend far more than the ceiling in total, and nothing meters that.
    pub(super) fn input_ceiling(&self) -> Option<u64> {
        let from_budget = self
            .effective_budget()
            .map(|budget| budget.saturating_mul(self.config.compact_at_percent) / 100);
        let from_window = self.current_window().map(|window| {
            // A reserve larger than the window would hold back everything; half the window
            // is as much as it can sensibly keep for the answer.
            let reserve = self.config.reserved_context_size.min(window / 2);
            window.saturating_sub(reserve)
        });
        match (from_budget, from_window) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Purpose: The selected model's context window, or `None` when it declares none.
    ///
    /// Contract: `turn/compaction.rs` ceiling.
    /// The window of the model this session is on. Routing is picked per step and the
    /// selection is recorded before the call, so a switch is picked up on the next step;
    /// the reserve makes one stale step harmless.
    fn current_window(&self) -> Option<u64> {
        self.models
            .get(&self.selected_model)
            .and_then(|model| model.context_window())
    }

    /// Purpose: Clear stale tool output, then drop whole exchanges only when the engine is off.
    ///
    /// Serves: a long session that frees context without losing a tool pair or the prompt being answered.
    /// Design: `docs/design/context-ledger.md` §4.
    /// Up: `Kernel::run_inner` at every step boundary.
    /// Down: `input_ceiling`, `Ledger::clear_tool_outputs`, `drop_oldest_exchange` and `Kernel::append` (`compaction.applied`).
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_clears_stale_tool_output_before_dropping_anything`.
    /// ADR-0006 §4: compaction, in a fixed order, and visible.
    ///
    /// Clearing comes first because stale tool output is the bulk of a long
    /// session's context and the least valuable part of it — the model can re-run
    /// a command, but it cannot re-read a decision. Only then are the oldest whole
    /// exchanges dropped, and never across a tool pair: an assistant's tool call
    /// keeps its answer, because a conversation that splits them is invalid to
    /// every provider.
    pub(super) fn compact_if_needed(
        &mut self,
        events: &mut Vec<u64>,
        forced_ceiling: Option<u64>,
    ) -> Result<Option<(u64, u64)>, KernelError> {
        // Every pass indexes messages and ledger entries together; a mismatch here
        // means some writer forgot its slot, and the slices below would be wrong or
        // out of range rather than merely imprecise.
        // Two ways to free context, and which one runs is the engine switch, not a
        // preference: with layered memory on, the ladder in `restructure` owns the pass,
        // because a rung that lifts a turn has to run before anything is dropped.
        if self.context_engine.is_some() {
            return self.restructure(events, forced_ceiling);
        }
        debug_assert_eq!(self.messages.len(), self.entry_of.len());
        let ceiling = match forced_ceiling {
            Some(ceiling) => ceiling,
            None => match self.input_ceiling() {
                Some(ceiling) => ceiling,
                None => return Ok(None),
            },
        };
        let before = self.ledger.total_tokens();
        if before <= ceiling {
            return Ok(None);
        }
        // Phase 1: clear stale tool output, oldest first, outside the new window.
        // The window has to fit under the ceiling as well as the config: clearing
        // cannot reach a ceiling the history alone already fills, and a pass that
        // rewrote tool bodies to still land over it would cost a full cache miss
        // and free nothing (`docs/design/flows/context-compaction.md` §1). Phase 2
        // is still allowed to try — dropping an exchange is the one lever left.
        let keep = keep_window(
            self.config.keep_newest_tokens,
            ceiling,
            before,
            self.ledger.tool_output_tokens(),
        );
        let cleared = match keep {
            Some(keep) => {
                let cleared = self
                    .ledger
                    .clear_tool_outputs(keep, marker_for_cleared_output);
                self.splice_cleared(&cleared);
                cleared
            }
            None => crate::ledger::ClearReport::default(),
        };

        // Phase 2: only if still over, drop the oldest whole exchanges. The engine-on
        // path never reaches here: `restructure` lifts instead of dropping, because the
        // whole claim of ADR-0017 is that the original stays reachable.
        let mut dropped_messages = 0;
        let may_drop = true;
        while may_drop && self.ledger.total_tokens() > ceiling {
            let removed = self.drop_oldest_exchange();
            if removed == 0 {
                break; // nothing safe left to drop (a single long turn)
            }
            dropped_messages += removed;
        }

        // A compaction that could not free anything (a single long turn, nothing
        // stale) is not an event: `compaction.applied` means the context changed.
        if cleared.cleared.is_empty() && dropped_messages == 0 {
            return Ok(None);
        }

        let after = self.ledger.total_tokens();
        // A pass that cleared nothing records the whole context as its window, so a
        // replay clears nothing either.
        let kept_tokens = keep.unwrap_or(before);
        let summary = match keep {
            Some(keep) => format!(
                "cleared {} tool output(s) older than the newest {keep} tokens and dropped {dropped_messages} oldest message(s): {before} -> {after} tokens",
                cleared.cleared.len()
            ),
            None => format!(
                "cleared no tool output: the history alone fills the ceiling, so all {before} tokens were kept and {dropped_messages} oldest message(s) dropped: {before} -> {after} tokens"
            ),
        };
        events.push(self.append(
            gen::event::COMPACTION_APPLIED,
            &gen::CompactionApplied {
                tokens_before: before,
                tokens_after: after,
                kept_tokens,
                cleared_tool_outputs: cleared.cleared.len() as u64,
                dropped_messages: dropped_messages as u64,
                summary,
            },
        )?);
        Ok(Some((before, after)))
    }

    /// Purpose: How much context a restructure pass measures itself against: the stricter of window and budget.
    ///
    /// Serves: the percentages a `memory.restructured` event reports, and the trigger
    /// and target derived from them.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §13.
    /// Up: `restructure`.
    /// Down: `current_window`, `effective_budget`.
    /// Verify: `cargo test -p loong-kernel turn::tests::one_restructure_takes_the_context_from_ninety_five_percent_to_ten`.
    fn space(&self) -> Option<u64> {
        match (self.current_window(), self.effective_budget()) {
            (Some(window), Some(budget)) => Some(window.min(budget)),
            (window, budget) => window.or(budget),
        }
    }

    /// Purpose: Where a restructure pass starts, as a share of [`Kernel::space`].
    ///
    /// Serves: a session using the room it has, instead of compacting at a quarter of
    /// the window and staying there for its whole life.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §13.
    /// Up: `restructure`.
    /// Down: `space`, `ContextEngineConfig.restructure_at_percent`.
    /// Verify: `cargo test -p loong-kernel turn::tests::one_restructure_takes_the_context_from_ninety_five_percent_to_ten`.
    fn restructure_trigger(&self) -> Option<u64> {
        let percent = self.context_engine.as_ref()?.config.restructure_at_percent;
        self.space()
            .map(|space| space.saturating_mul(percent) / 100)
    }

    /// Purpose: Where a restructure pass drives the context down to, as a share of [`Kernel::space`].
    ///
    /// Serves: one pass buying a long run of turns instead of firing again on the next request.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §13.
    /// Up: `restructure`.
    /// Down: `space`, `ContextEngineConfig.restructure_target_percent`.
    /// Verify: `cargo test -p loong-kernel turn::tests::one_restructure_takes_the_context_from_ninety_five_percent_to_ten`.
    fn restructure_target(&self) -> Option<u64> {
        let percent = self
            .context_engine
            .as_ref()?
            .config
            .restructure_target_percent;
        self.space()
            .map(|space| space.saturating_mul(percent) / 100)
    }

    /// Purpose: Drive the context from the trigger down to the target with one ordered ladder, cheapest rung first.
    ///
    /// Serves: the pass that makes a long session stay usable — the context shrinks, but
    /// nothing is lost, because every rung writes an address that `recall` can expand.
    /// Design: `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §11.
    /// Up: `Kernel::compact_if_needed` with the layered engine on.
    /// Down: `restructure_trigger`, `restructure_target`, `Ledger::clear_tool_outputs`,
    ///   `lift_oldest_turn`, `merge_oldest_pair`, and `Kernel::append`
    ///   (`compaction.applied`, `memory.restructured`).
    /// Verify: `cargo test -p loong-kernel turn::tests::a_pass_returns_the_context_to_a_tenth_of_its_ceiling`.
    ///
    /// The order is the point. Clearing stale tool output is nearly free and frees the
    /// most; lifting a turn to the line it already wrote keeps its meaning; merging two
    /// adjacent stubs costs a little readability; nothing here drops an original, so the
    /// ladder has no lossy rung to fall back to. When no rung can move, the pass stops
    /// short of the target and says so (`exhausted`), which is a fact about the context,
    /// not a failure.
    ///
    /// `keep_verbatim_turns` is where the lift starts, not a floor it cannot pass. A pass
    /// that stops there leaves the context above target whenever the newest turns are
    /// large, which is how a real session sat at four fifths of its ceiling and never came
    /// back down. When the ladder would otherwise stop short, it lowers the window one turn
    /// at a time down to zero completed turns — the pinned layer plus the turn being
    /// answered, which is the design's minimum request. Each step is one turn, so the pass
    /// gives back only what the target needs, and every turn it lifts keeps its address:
    /// going deeper costs words, never the original.
    ///
    /// A pass that changed nothing returns `None`: `memory.restructured` means the
    /// context is different now.
    pub(super) fn restructure(
        &mut self,
        events: &mut Vec<u64>,
        forced_ceiling: Option<u64>,
    ) -> Result<Option<(u64, u64)>, KernelError> {
        debug_assert_eq!(self.messages.len(), self.entry_of.len());
        let ceiling = match forced_ceiling.or_else(|| self.restructure_trigger()) {
            Some(ceiling) => ceiling,
            None => return Ok(None),
        };
        let before = self.ledger.total_tokens();
        if before <= ceiling {
            return Ok(None);
        }
        let target = self.restructure_target().unwrap_or(ceiling).min(ceiling);
        let verbatim = self
            .context_engine
            .as_ref()
            .map(|engine| engine.config.keep_verbatim_turns)
            .unwrap_or(3);

        // R0: stale tool output, oldest first, outside the keep window. It is the only
        // rung that rewrites what a message says, so it goes first: after a lift, a tool
        // message belongs to a stub and the ledger no longer offers it.
        let keep = keep_window(
            self.config.keep_newest_tokens,
            ceiling,
            before,
            self.ledger.tool_output_tokens(),
        );
        let cleared = match keep {
            Some(keep) => {
                let cleared = self
                    .ledger
                    .clear_tool_outputs(keep, marker_for_cleared_output);
                self.splice_cleared(&cleared);
                cleared
            }
            None => crate::ledger::ClearReport::default(),
        };

        let mut rungs: Vec<&'static str> = Vec::new();
        if !cleared.cleared.is_empty() {
            rungs.push("clear");
        }
        let (mut lifted, mut merged, mut forgotten) = (0usize, 0usize, 0usize);
        // `keep_verbatim_turns` is where R1 starts, not a wall. When the ladder would stop
        // above target with rounds still liftable, the pass lowers the floor to the one
        // round it may never lift — the turn being answered — and keeps going. This is the
        // design's "minimal request" (spec §6) reached by addresses rather than by dropping
        // words: the newest turns lose their text but keep `recall seq a-b`, which is the
        // whole reason a lift is safe. Stopping at the configured floor is what left a real
        // session pinned at 81% of its ceiling for the rest of its life.
        let mut floor = verbatim;
        // One rung per iteration, in order of what it costs the reader. `lift` first
        // because it keeps a turn's own words; `merge` only when there is no turn left
        // that may be lifted.
        while self.ledger.total_tokens() > target {
            if self.lift_oldest_turn(floor) > 0 {
                lifted += 1;
                if !rungs.contains(&"lift") {
                    rungs.push("lift");
                }
                continue;
            }
            if floor > 0 {
                // One turn at a time, so the pass gives back only what the target needs:
                // 3 → 2 → 1 → 0 completed turns, with the turn in flight never touched.
                floor -= 1;
                continue;
            }
            if self.merge_oldest_pair() {
                merged += 1;
                if !rungs.contains(&"merge") {
                    rungs.push("merge");
                }
                continue;
            }
            // R3 is the only rung that takes something out of the foreground, so it
            // goes last: everything above it keeps the words in view. It runs only when
            // the stubs together can actually close the gap — shredding the address
            // layer to save 40 tokens still leaves the context over target, and the
            // design's answer for "over target with nothing left" is a minimal request
            // and a `memory.degraded`, not a silent loss of every pointer.
            let overshoot = self.ledger.total_tokens().saturating_sub(target);
            if self.stub_tokens() >= overshoot && self.forget_coldest_ridge(events) {
                forgotten += 1;
                if !rungs.contains(&"forget") {
                    rungs.push("forget");
                }
                continue;
            }
            break;
        }
        let after = self.ledger.total_tokens();
        let exhausted = after > target;
        if cleared.cleared.is_empty() && lifted == 0 && merged == 0 && forgotten == 0 {
            return Ok(None);
        }

        // `compaction.applied` stays the record of what happened to *messages* (the
        // cleared tool outputs a replay re-marks); `memory.restructured` is the record of
        // which rungs ran. Two events because they answer different questions.
        let kept_tokens = keep.unwrap_or(before);
        let ladder = if exhausted {
            "; the ladder ran out of rungs"
        } else {
            ""
        };
        events.push(self.append(
            gen::event::COMPACTION_APPLIED,
            &gen::CompactionApplied {
                tokens_before: before,
                tokens_after: after,
                kept_tokens,
                cleared_tool_outputs: cleared.cleared.len() as u64,
                dropped_messages: 0,
                summary: format!(
                    "restructured {before} -> {after} tokens towards {target}: cleared {} tool output(s), lifted {lifted} turn(s), merged {merged} stub pair(s), forgot {forgotten}{ladder}",
                    cleared.cleared.len()
                ),
            },
        )?);
        let space = self.space().unwrap_or_else(|| before.max(1));
        events.push(self.append(
            gen::event::MEMORY_RESTRUCTURED,
            &gen::MemoryRestructured {
                from_percent: before.saturating_mul(100) / space,
                to_percent: after.saturating_mul(100) / space,
                rungs: rungs.join(","),
                lifted: lifted as u64,
                merged: merged as u64,
                forgotten: forgotten as u64,
                exhausted,
            },
        )?);
        Ok(Some((before, after)))
    }

    /// Purpose: Replace the oldest whole exchanges with one stub that keeps their address and their clues.
    ///
    /// Serves: a foreground that stops growing while the original record stays reachable —
    /// the change that makes a long session end as a degraded answer instead of a
    /// `compaction thrash` stop.
    /// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §4, §6.
    /// Up: `Kernel::shed_to_minimal`, the last rung when the ceiling is still exceeded.
    /// Down: `stub_text`, `Ledger::{forget, add, locate, set_clues}` and the
    ///   `messages`/`entry_of` splices.
    /// Verify: `cargo test -p loong-kernel turn::tests::old_exchanges_become_stubs_with_an_address`.
    ///
    /// Nothing here calls a model: degradation is the moment latency is least affordable,
    /// and every field comes from a message this turn already holds. Deterministic
    /// extraction can be mechanical; inventing is what is not allowed.
    ///
    /// Returns how many messages left the foreground, or `0` when there is nothing safe
    /// to stub. The newest `keep_rounds` exchanges are never touched: that is the turn
    /// being answered, and it is the one thing a stub cannot stand in for.
    pub(super) fn stub_old_exchanges(&mut self, keep_rounds: usize) -> usize {
        debug_assert_eq!(self.messages.len(), self.entry_of.len());
        let start = self
            .messages
            .iter()
            .take_while(|m| matches!(m, ChatMessage::System { .. }))
            .count();
        // A correction is the harness talking, not the person: it rides in a `User` slot
        // only so `messages` and `entry_of` stay aligned, and it owns no event. Cutting a
        // round there gives the stub a title taken from the correction and an address that
        // begins after the person's question, so the range reads back a tool call.
        let rounds: Vec<usize> = (start..self.messages.len())
            .filter(|index| matches!(self.messages[*index], ChatMessage::User { .. }))
            .filter(|index| self.entry_of[*index].is_some())
            .collect();
        if rounds.len() <= keep_rounds {
            return 0;
        }
        let cut = rounds[rounds.len() - keep_rounds];
        if cut <= start {
            return 0;
        }

        let span = self.span_of(start, cut);
        let (text, clues) = stub_text(&self.messages[start..cut], span);
        // The entries the stub stands in for are gone from the ledger: their text is
        // no longer in the prompt, and pretending otherwise would double-count it.
        let ids: Vec<u64> = self.entry_of[start..cut]
            .iter()
            .flatten()
            .copied()
            .collect();
        self.ledger.forget(&ids);
        let entry = self
            .ledger
            .add(Category::Stub, "stub", &text, Lifetime::Session, false);
        if let Some((from, to)) = span {
            self.ledger.locate(entry, from, to);
        }
        self.ledger.set_clues(entry, clues);
        self.messages
            .splice(start..cut, [ChatMessage::System { text }]);
        self.entry_of.splice(start..cut, [Some(entry)]);
        cut - start
    }

    /// Purpose: Replace the oldest completed turn with the summary line it wrote.
    ///
    /// Serves: R1 of the restructure ladder — the rung that makes a long session cheap
    /// without calling a model, inventing a sentence, or losing an original (ADR-0024).
    /// Design: `docs/design/flows/context-compaction.md` §2;
    /// `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §11.
    /// Up: `Kernel::compact_if_needed`.
    /// Down: `format_ridge`, `ContextEngine`'s `turn_summaries_in`, and the
    /// `messages`/`entry_of` vectors.
    /// Verify: `cargo test -p loong-kernel turn::tests::lifting_replaces_a_turn_with_the_line_it_wrote`.
    ///
    /// Contract: one turn per call, so the ladder can stop the moment it is under target.
    /// The newest `keep_verbatim_turns` **completed** turns stay verbatim, and the turn in
    /// flight is never touched. A floor of zero is legal when a round is in flight, because
    /// that round is itself the protection: the design's minimum request is the pinned layer
    /// plus the turn being answered, and a ladder that could not go below one completed turn
    /// would stop above its target whenever the newest turns were large — which is exactly
    /// what pinned a real session at four fifths of its ceiling for the rest of its life.
    /// A session with no round in flight keeps at least one turn verbatim, so reopening a log
    /// never shows its last exchange as a stub. A turn whose summary
    /// is missing becomes an explicit placeholder naming its interval; it never becomes a
    /// truncated title, because a line that looks like a summary and is not one is worse
    /// than a line that says so. Returns `1` when a turn was lifted and `0` when nothing
    /// was safe to lift, so the ladder stops on the first rung that cannot move.
    pub(super) fn lift_oldest_turn(&mut self, keep_verbatim_turns: usize) -> usize {
        debug_assert_eq!(self.messages.len(), self.entry_of.len());
        let start = self
            .messages
            .iter()
            .take_while(|m| matches!(m, ChatMessage::System { .. }))
            .count();
        // A correction is the harness talking, not the person: it rides in a `User` slot
        // only so `messages` and `entry_of` stay aligned, and it owns no event. Cutting a
        // round there gives the stub a title taken from the correction and an address that
        // begins after the person's question, so the range reads back a tool call.
        let rounds: Vec<usize> = (start..self.messages.len())
            .filter(|index| matches!(self.messages[*index], ChatMessage::User { .. }))
            .filter(|index| self.entry_of[*index].is_some())
            .collect();
        // The newest completed turns stay verbatim; the turn in flight is never touched,
        // because it has no summary yet and lifting it would be the pass retrying
        // something it cannot do. A round is completed once an assistant reply follows
        // it, so the last round is the open one only when nothing was answered after it.
        let in_flight = match rounds.last() {
            Some(&last) => !self.messages[last + 1..]
                .iter()
                .any(|m| matches!(m, ChatMessage::Assistant { .. })),
            None => false,
        };
        let completed = if in_flight {
            rounds.len().saturating_sub(1)
        } else {
            rounds.len()
        };
        // The floor protects the turn in flight when there is one, and the last answered
        // turn when there is not — a session reopened from the log must still show its
        // last exchange in full. Zero is therefore legal only with a round in flight,
        // which is the design's minimum: the pinned layer plus the turn being answered.
        let verbatim = if in_flight {
            keep_verbatim_turns
        } else {
            keep_verbatim_turns.max(1)
        };
        if completed <= verbatim || rounds.len() < 2 {
            return 0;
        }
        let oldest = rounds[0];
        let cut = rounds[1];
        if cut <= oldest {
            return 0;
        }

        let span = self.span_of(oldest, cut);
        // A turn with a summary is lifted into the line it already wrote. A turn
        // without one — written before the summary layer existed, or a correction the
        // log never saw — keeps the mechanical stub instead, because that stub carries
        // the clues: the files it touched, the commands it ran, and the veto the person
        // gave. An address with no clues would hand back the events and lose the reason.
        let (text, clues) = match span.and_then(|(from, to)| self.ridge_line(from, to)) {
            Some(line) => (line, Vec::new()),
            None => stub_text(&self.messages[oldest..cut], span),
        };
        let ids: Vec<u64> = self.entry_of[oldest..cut]
            .iter()
            .flatten()
            .copied()
            .collect();
        self.ledger.forget(&ids);
        let entry = self
            .ledger
            .add(Category::Stub, "ridge", &text, Lifetime::Session, false);
        if let Some((from, to)) = span {
            self.ledger.locate(entry, from, to);
        }
        self.ledger.set_clues(entry, clues);
        self.messages
            .splice(oldest..cut, [ChatMessage::System { text }]);
        self.entry_of.splice(oldest..cut, [Some(entry)]);
        1
    }

    /// Purpose: The ridge line for one interval, from the summary that covers it.
    ///
    /// Serves: the rung reading a line that already exists rather than writing a new one.
    /// Design: `docs/design/flows/context-compaction.md` §2.
    /// Up: `Kernel::lift_oldest_turn`.
    /// Down: `ContextEngine`'s `turn_summaries_in`, `format_ridge`.
    /// Verify: `cargo test -p loong-kernel turn::tests::lifting_replaces_a_turn_with_the_line_it_wrote`.
    ///
    /// Contract: the summary must sit inside the interval — a row that merely overlaps
    /// another turn's events would mislabel what is being replaced, and a mislabelled lift
    /// is worse than a placeholder. A `degraded` row does not qualify: its line is a title,
    /// while the mechanical stub keeps the turn's own opening words and the commands it ran.
    fn ridge_line(&self, from: u64, to: u64) -> Option<String> {
        let engine = self.context_engine.as_ref()?;
        engine
            .turn_summaries_in(from, to)
            .into_iter()
            .find(|(row, _)| row.seq_from >= from && row.seq_to <= to)
            .filter(|(row, _)| !row.degraded)
            .map(|(row, _)| format_ridge(&row))
    }

    /// Purpose: Fold the oldest two adjacent stubs into one, so the stub layer is bounded as well.
    ///
    /// Serves: R2 of the restructure ladder — the rung that pays the smallest readability
    /// price for the space it frees, and the one that stops a second pass from leaving a
    /// growing row of stubs in the foreground.
    /// Design: `docs/design/flows/context-compaction.md` §2;
    /// `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §11.
    /// Up: `Kernel::restructure`.
    /// Down: `format_stub`, `Ledger::{replace, set_clues, entries, forget}` and the
    ///   `messages`/`entry_of` vectors.
    /// Verify: `cargo test -p loong-kernel turn::tests::merging_takes_one_pair_at_a_time`.
    ///
    /// Two stubs are adjacent when nothing was kept between them. Their ranges union
    /// and their clues union (capped at [`STUB_MAX_CLUES`]), so the merged stub is one
    /// address that covers both. Contract: **one** pair per call, leftmost first, and
    /// `false` when no pair is left — the ladder owns the loop, so a pass can stop as
    /// soon as it is under target instead of merging everything it can find.
    pub(super) fn merge_oldest_pair(&mut self) -> bool {
        let mut index = 0usize;
        while index + 1 < self.messages.len() {
            if !self.is_stub(index) || !self.is_stub(index + 1) {
                index += 1;
                continue;
            }
            let (left, right) = (self.stub_entry(index), self.stub_entry(index + 1));
            let (Some(left), Some(right)) = (left, right) else {
                index += 1;
                continue;
            };
            let left_clues = self.ledger.clues(left).to_vec();
            let right_clues = self.ledger.clues(right).to_vec();
            let mut clues: Vec<String> = Vec::new();
            for clue in left_clues.iter().chain(right_clues.iter()) {
                if !clues.iter().any(|known: &String| known == clue) {
                    clues.push(clue.clone());
                }
                if clues.len() == STUB_MAX_CLUES {
                    break;
                }
            }
            let span = match (self.entry_seq(left), self.entry_seq(right)) {
                (Some((lf, _)), Some((_, rt))) => Some((lf, rt)),
                (Some(span), None) | (None, Some(span)) => Some(span),
                (None, None) => None,
            };
            // The title is re-extracted from the rendered line, so a merged stub must
            // not carry its own "（并段）" into the next merge — that is how a one-line
            // stub grows one annotation per pass.
            let title = match &self.messages[index] {
                ChatMessage::System { text } => text
                    .lines()
                    .next()
                    .and_then(|line| line.split_once("] ").map(|(_, rest)| rest.to_string()))
                    .map(|rest| {
                        rest.split('（')
                            .next()
                            .unwrap_or(rest.as_str())
                            .trim()
                            .to_string()
                    })
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or_else(|| "earlier work".to_string()),
                _ => "earlier work".to_string(),
            };
            let text = format_stub(span, &title, 0, None, &[], &[], clues.clone(), true);
            self.messages[index] = ChatMessage::System { text: text.clone() };
            self.ledger.replace(left, &text);
            self.ledger.set_clues(left, clues);
            if let Some((from, to)) = span {
                self.ledger.locate(left, from, to);
            }
            // The right-hand stub and its entry leave together, so the lockstep holds.
            self.messages.remove(index + 1);
            self.entry_of.remove(index + 1);
            let _ = self.ledger.forget(&[right]);
            return true;
        }
        false
    }

    /// Purpose: Give every stub whose turn has a summary line the line, in place.
    ///
    /// Serves: the mechanical stub that a pass left while the turn had no account of
    /// itself yet. When the account arrives — the turn ended, or a resumed session
    /// summed up its past — the address keeps its place and its ledger id and gains
    /// what the turn actually concluded.
    /// Design: `docs/design/flows/context-compaction.md` §2.
    /// Up: `Kernel::run`, once a turn's summary has landed.
    /// Down: `stub_entry`, `entry_seq`, `ridge_line`, `Ledger::{replace, set_clues}`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_mechanical_stub_gains_its_line_once_the_summary_lands`.
    ///
    /// A stub that spans several turns is left alone: one turn's line cannot stand in
    /// for a segment that stands for more than one, and splitting it would invent a
    /// boundary the ladder did not draw. The clues are kept — they were read off the
    /// turn's own events, so they are still true after the text changes. Returns how
    /// many stubs were upgraded, which is zero on an ordinary turn.
    pub(super) fn backfill_ridges(&mut self) -> usize {
        let mut candidates = Vec::new();
        {
            let engine = match self.context_engine.as_ref() {
                Some(engine) => engine,
                None => return 0,
            };
            for index in 0..self.messages.len() {
                let Some(id) = self.stub_entry(index) else {
                    continue;
                };
                let Some((from, to)) = self.entry_seq(id) else {
                    continue;
                };
                if engine.turn_summaries_in(from, to).is_empty() {
                    continue;
                }
                candidates.push((index, id, from, to));
            }
        }
        let mut upgraded = 0;
        for (index, id, from, to) in candidates {
            let Some(line) = self.ridge_line(from, to) else {
                continue;
            };
            self.messages[index] = ChatMessage::System { text: line.clone() };
            self.ledger.replace(id, &line);
            upgraded += 1;
        }
        upgraded
    }

    /// Purpose: Drop the oldest stub nobody has recalled, and record the deletion.
    ///
    /// Serves: R3 — the last rung, the only one that takes words out of the foreground.
    /// It runs only when clearing, lifting and merging cannot reach the target, and it
    /// takes the *coldest* segment first so the parts a person actually returned to stay.
    /// Design: `docs/design/flows/context-compaction.md` §2;
    /// `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §11.
    /// Up: `Kernel::restructure`.
    /// Down: `ContextEngine::{heat_of, turn_summaries_in}`, `Ledger::forget` and the
    ///   `messages`/`entry_of` removal; `Kernel::append` (`memory.forgotten`).
    /// Verify: `cargo test -p loong-kernel turn::tests::the_oldest_cold_stub_leaves_before_the_hot_one`.
    ///
    /// Constraints, in order: a stub with heat above zero is never a candidate while any
    /// cold one is left, so "was this used?" decides before "is this old?"; the coldest
    /// candidate is forgotten one per call, which is what lets the ladder stop as soon
    /// as it is under target. The log keeps every original, so this is a presentation
    /// decision — the address stays in the event, and `recall` still reads it.
    pub(super) fn forget_coldest_ridge(&mut self, events: &mut Vec<u64>) -> bool {
        let Some(engine) = self.context_engine.as_ref() else {
            return false;
        };
        let mut coldest: Option<(usize, u64, u64, u64, u64)> = None;
        for index in 0..self.messages.len() {
            let Some(id) = self.stub_entry(index) else {
                continue;
            };
            let Some((from, to)) = self.entry_seq(id) else {
                continue;
            };
            let heat = engine.heat_of(from, to);
            if heat > 0 {
                continue;
            }
            coldest = Some((index, id, from, to, heat));
            break;
        }
        let Some((index, id, from, to, heat)) = coldest else {
            return false;
        };
        let tokens = self
            .ledger
            .entries()
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.tokens)
            .unwrap_or(0);
        // The address in the event is the segment, so a reader can still get the words
        // back: `summary_id` names the turn summary when one covers the interval, and a
        // stub that never got one is named by its ledger id instead of a fiction.
        let summary_id = engine
            .turn_summaries_in(from, to)
            .first()
            .map(|(row, _)| row.id().to_string())
            .unwrap_or_else(|| format!("stub-{id}"));
        self.messages.remove(index);
        self.entry_of.remove(index);
        self.ledger.forget(&[id]);
        let event = self.append(
            gen::event::MEMORY_FORGOTTEN,
            &gen::MemoryForgotten {
                summary_id,
                seq_from: from,
                seq_to: to,
                tokens,
            },
        );
        match event {
            Ok(event) => {
                events.push(event);
                let _ = heat;
                true
            }
            Err(_) => false,
        }
    }

    /// Purpose: What the whole stub layer costs, which is the most R3 can ever free.
    ///
    /// Serves: the guard that stops R3 from shredding the address layer when doing so
    /// cannot bring the context under target.
    /// Design: `docs/design/flows/context-compaction.md` §2.
    /// Up: `Kernel::restructure`.
    /// Down: `Ledger::entries` and `Category::Stub`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_oldest_cold_stub_leaves_before_the_hot_one`.
    fn stub_tokens(&self) -> u64 {
        self.ledger
            .entries()
            .iter()
            .filter(|entry| entry.category == Category::Stub)
            .map(|entry| entry.tokens)
            .sum()
    }

    /// Purpose: Whether the message at one index is a stub, judged by its ledger entry.
    ///
    /// Serves: `Kernel::merge_oldest_pair` without parsing message text.
    /// Contract: `turn/compaction.rs` stub layer.
    fn is_stub(&self, index: usize) -> bool {
        self.stub_entry(index).is_some()
    }

    /// Purpose: The ledger entry id of the stub at one index, if that message is one.
    ///
    /// Contract: `turn/compaction.rs` stub layer.
    fn stub_entry(&self, index: usize) -> Option<u64> {
        let id = self.entry_of.get(index).copied().flatten()?;
        self.ledger
            .entries()
            .iter()
            .find(|entry| entry.id == id)
            .filter(|entry| entry.category == Category::Stub)
            .map(|entry| entry.id)
    }

    /// Purpose: The `seq` interval one ledger entry recorded, if any.
    ///
    /// Contract: `turn/compaction.rs` stub layer.
    fn entry_seq(&self, id: u64) -> Option<(u64, u64)> {
        self.ledger
            .entries()
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.seq)
    }

    /// Purpose: The `seq` interval the messages in one range were recorded from.
    ///
    /// Serves: a stub naming exactly the record it stands in for.
    /// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §6.
    /// Up: `Kernel::lift_oldest_turn`.
    /// Down: `Kernel::entry_seq` and `Ledger::entries`.
    /// Verify: `cargo test -p loong-kernel turn::tests::old_exchanges_become_stubs_with_an_address`.
    /// The low end is the oldest known `seq` and the high end the newest, so events
    /// that recorded no message (a policy decision, a hook) still fall inside the
    /// range a recall over it reads back.
    fn span_of(&self, start: usize, cut: usize) -> Option<(u64, u64)> {
        let mut span: Option<(u64, u64)> = None;
        for entry in self.entry_of[start..cut].iter().flatten() {
            let Some((from, to)) = self.entry_seq(*entry) else {
                continue;
            };
            span = Some(match span {
                Some((lo, hi)) => (lo.min(from), hi.max(to)),
                None => (from, to),
            });
        }
        span
    }

    /// Purpose: Drop the oldest exchange and forget its ledger entries, returning how many messages went.
    ///
    /// Serves: a well-formed conversation after phase 2, with the current prompt kept.
    /// Design: `docs/design/context-ledger.md` §4.
    /// Up: `Kernel::compact_if_needed` and `Kernel::replay_compaction`.
    /// Down: `Ledger::forget` and the `messages`/`entry_of` vectors.
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_drops_the_oldest_exchange_when_clearing_is_not_enough`.
    /// Drop the oldest exchange (a user message and everything up to the next
    /// user message) so the conversation stays well-formed. Returns how many
    /// messages went.
    pub(super) fn drop_oldest_exchange(&mut self) -> usize {
        if self.messages.len() < 2 {
            return 0;
        }
        // Every leading System message is a pinned block, not an exchange: the
        // operator's prompt, the workspace's instructions, and the cognitive map.
        let start = self
            .messages
            .iter()
            .take_while(|m| matches!(m, ChatMessage::System { .. }))
            .count();
        let end = self
            .messages
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, m)| matches!(m, ChatMessage::User { .. }))
            .map(|(index, _)| index)
            .unwrap_or(0);
        // `end == 0` means the whole conversation is one turn: dropping it would
        // throw away the prompt we are answering.
        if end <= start || end >= self.messages.len() {
            return 0;
        }
        self.messages.drain(start..end);
        let ids: Vec<u64> = self.entry_of.drain(start..end).flatten().collect();
        let _ = self.ledger.forget(&ids);
        end - start
    }
}

/// Purpose: Build one stub's text from the messages it replaces, deterministically.
///
/// Serves: an exchange leaving the foreground while its request, its changes, its
/// verification and the words that lead back to it stay behind.
/// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §6.
/// Up: `Kernel::lift_oldest_turn`.
/// Down: `split_terms`, `format_stub` and `ChatMessage`; no model call.
/// Verify: `cargo test -p loong-kernel turn::tests::a_rejected_plan_survives_as_a_stub`.
///
/// Every field is read from a message already in the conversation: the request from
/// the person's own words, the changed files and the commands from the model's calls,
/// the verdict from the matching tool output. Nothing is inferred — a field with no
/// evidence is left out rather than guessed.
pub(super) fn stub_text(
    messages: &[ChatMessage],
    span: Option<(u64, u64)>,
) -> (String, Vec<String>) {
    let mut title = String::new();
    let mut steps = 0usize;
    let mut files: Vec<String> = Vec::new();
    let mut commands: Vec<(String, bool)> = Vec::new();
    let mut clues: Vec<String> = Vec::new();
    let mut outputs: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for message in messages {
        if let ChatMessage::Tool { call_id, output } = message {
            outputs.insert(call_id.clone(), output.clone());
        }
    }
    let mut answered = false;
    for message in messages {
        match message {
            ChatMessage::User { text } => {
                if title.is_empty() {
                    title = text
                        .chars()
                        .take(STUB_TITLE_CHARS)
                        .map(|c| if c == '\n' { ' ' } else { c })
                        .collect();
                }
                for term in split_terms(text) {
                    push_clue(&mut clues, term);
                }
            }
            ChatMessage::Assistant { text, tool_calls } => {
                steps += 1;
                // A turn that ended with prose is a finished exchange; one that ended
                // with a call was interrupted by the budget. Saying which is honest.
                answered = tool_calls.is_empty()
                    && text
                        .as_deref()
                        .map(|text| !text.trim().is_empty())
                        .unwrap_or(false);
                for call in tool_calls {
                    push_clue(&mut clues, call.tool.clone());
                    if matches!(call.tool.as_str(), "edit_file" | "write_file") {
                        if let Some(path) = call.args.get("path").and_then(|v| v.as_str()) {
                            if files.len() < STUB_MAX_FILES && !files.iter().any(|f| f == path) {
                                files.push(path.to_string());
                            }
                        }
                    }
                    if call.tool == "run_command" {
                        if let Some(command) = call.args.get("command").and_then(|v| v.as_str()) {
                            // Only a command whose result actually came back gets a
                            // verdict. A call still pending, skipped after a parked
                            // approval ("not run: …") or denied has no outcome, and
                            // writing "通过" for it would put a false verification in
                            // the one line the model is told to read before redoing
                            // the work.
                            let verdict = outputs.get(&call.call_id).and_then(|output| {
                                let denied = output.starts_with("denied by the user")
                                    || output.starts_with("not run");
                                (!denied).then(|| {
                                    !(output.contains("FAILED")
                                        || output.contains("error[")
                                        || output.contains("error:"))
                                })
                            });
                            if let Some(ok) = verdict {
                                if commands.len() < STUB_MAX_COMMANDS {
                                    commands.push((command.to_string(), ok));
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let status = if answered { "完成" } else { "未完成" };
    let text = format_stub(
        span,
        &title,
        steps,
        Some(status),
        &files,
        &commands,
        clues.clone(),
        false,
    );
    (text, clues)
}

/// Purpose: Render one stub line plus its clues and its address.
///
/// Serves: the fixed shape a model can read at a glance and a person can audit.
/// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §6.
/// Up: `stub_text` and `Kernel::merge_oldest_pair`.
/// Down: no callee; it formats a string.
/// Verify: `cargo test -p loong-kernel turn::tests::old_exchanges_become_stubs_with_an_address`.
///
/// The address is the part that makes forgetting reversible: `recall seq a-b`
/// reads the record back in one call, and `merged` says how many earlier stubs
/// this one now stands for.
fn format_stub(
    span: Option<(u64, u64)>,
    title: &str,
    steps: usize,
    status: Option<&str>,
    files: &[String],
    commands: &[(String, bool)],
    clues: Vec<String>,
    merged: bool,
) -> String {
    let mut out = String::new();
    match span {
        Some((from, to)) => {
            out.push_str(&format!("[stub {from}-{to}] {title}"));
            let mut header: Vec<String> = Vec::new();
            if steps > 0 {
                header.push(format!("{steps} 步"));
            }
            if let Some(status) = status {
                header.push(status.to_string());
            }
            if !header.is_empty() {
                out.push_str(&format!("（{}）", header.join("，")));
            }
            if merged {
                out.push_str("（并段）");
            }
            out.push('\n');
            if !files.is_empty() {
                out.push_str(&format!("  改动: {}\n", files.join(", ")));
            }
            if !commands.is_empty() {
                let said: Vec<String> = commands
                    .iter()
                    .map(|(command, ok)| {
                        if *ok {
                            format!("{command} 通过")
                        } else {
                            format!("{command} 失败")
                        }
                    })
                    .collect();
                out.push_str(&format!("  验证: {}\n", said.join(" | ")));
            }
            if clues.is_empty() {
                out.push_str(&format!("  原文: recall seq {from}-{to}\n"));
            } else {
                out.push_str(&format!(
                    "  线索: {} | 原文: recall seq {from}-{to}\n",
                    clues.join(" ")
                ));
            }
        }
        None => {
            out.push_str(&format!("[stub] {title}"));
            if steps > 0 {
                out.push_str(&format!("（{steps} 步）"));
            }
            out.push('\n');
            if !files.is_empty() {
                out.push_str(&format!("  改动: {}\n", files.join(", ")));
            }
            if !clues.is_empty() {
                out.push_str(&format!("  线索: {}\n", clues.join(" ")));
            }
        }
    }
    out
}

/// Purpose: Add one clue word, keeping the order and the cap.
///
/// Contract: `turn/compaction.rs` stub layer.
fn push_clue(clues: &mut Vec<String>, clue: String) {
    let clue: String = clue.trim().chars().take(STUB_CLUE_CHARS).collect();
    if clue.is_empty() || clues.len() == STUB_MAX_CLUES {
        return;
    }
    if !clues.iter().any(|known| known == &clue) {
        clues.push(clue);
    }
}

/// Purpose: Render one turn's summary as the single line a lift puts in its place.
///
/// Serves: "the memory of what was done" being one line a person and a model can both
/// read, with an address that leads back to the verbatim original.
/// Design: `docs/design/flows/context-compaction.md` §2.
/// Up: `Kernel::lift_oldest_turn`.
/// Down: the `Category::Stub` entry's text.
/// Verify: `cargo test -p loong-kernel turn::tests::a_ridge_line_is_one_line_with_its_address`.
///
/// Contract: `[s<from>] <title> — <gist>; recall seq <from>-<to>`, never more than one line.
/// The gist is the summary's `conclusion` when it has one and its first `did` line
/// otherwise; a summary with neither falls back to the title alone. Both are cut at
/// [`RIDGE_GIST_CHARS`] — the address is not, because an address that does not work is not
/// an address.
pub(super) fn format_ridge(summary: &loong_context::TurnSummary) -> String {
    let head = format!("[s{}] {}", summary.seq_from, summary.title);
    let gist = gist_of(&summary.body);
    let address = format!("recall seq {}-{}", summary.seq_from, summary.seq_to);
    if gist.is_empty() {
        format!("{head}; {address}")
    } else {
        format!("{head} — {gist}; {address}")
    }
}

/// Purpose: How much of a summary's prose a ridge line carries.
///
/// Contract: 80 characters, which is a sentence — long enough to be a memory, short enough
/// that a hundred of them are still cheaper than the turns they replace.
const RIDGE_GIST_CHARS: usize = 80;

/// Purpose: The one clause a ridge line says about a turn: `conclusion:` if present, else the first `did:` line.
///
/// Serves: `format_ridge`, choosing the half of a summary that answers "what came of it".
/// Design: `docs/design/flows/context-compaction.md` §2.
/// Up: `format_ridge`.
/// Down: `cut_to`.
/// Verify: `cargo test -p loong-kernel turn::tests::a_ridge_line_is_one_line_with_its_address`.
///
/// Contract: cut at [`RIDGE_GIST_CHARS`]; empty when the body has neither a `conclusion:`
/// nor a `did:` line.
fn gist_of(body: &str) -> String {
    let mut did = String::new();
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("conclusion: ") {
            return cut_to(rest, RIDGE_GIST_CHARS);
        }
        if did.is_empty() {
            if let Some(rest) = line.strip_prefix("did: ") {
                did = rest.to_string();
            }
        }
    }
    cut_to(&did, RIDGE_GIST_CHARS)
}

/// Purpose: Cut a string at a character count without splitting a multi-byte character.
///
/// Contract: counts `char`s, not bytes; nothing is appended, so the caller decides whether
/// to mark truncation.
fn cut_to(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect::<String>()
}

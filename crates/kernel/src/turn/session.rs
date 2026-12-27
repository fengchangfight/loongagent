//! Purpose: Rebuild a session's conversation and lineage: replay the ancestor prefix and this log's events, and refuse a chain that cannot be honoured.
//!
//! Serves: a resumed session whose model sees the history it had, and a fork whose
//! context is its parent's prefix plus its own events (ADR-0014, ADR-0015).
//!
//! # Contract
//! - **Design:** `docs/design/sessions-lineage.md` §2–§5;
//!   `docs/design/events-storage.md` §5 owns the tree records.
//! - **Upstream:** `Kernel::build` calls `replay_history`; `Kernel::lineage` is the
//!   other half of the same read.
//! - **Downstream:** `loong_eventlog::replay_lenient`, `Ledger`, and the compaction
//!   replay in `Kernel::replay_compaction`.
//! - **Verify:** `cargo test -p loong-kernel turn::tests::a_reopened_session_hands_the_model_its_own_history` · `./scripts/check.sh`.

use super::*;

impl Kernel {
    /// Purpose: Rebuild the conversation from the ancestor prefix and this log's events.
    ///
    /// Serves: a resumed or forked session whose model sees the history it had.
    /// Design: `docs/design/sessions-lineage.md` §2–§5; `docs/design/events-storage.md` §5.
    /// Up: `Kernel::build`.
    /// Down: `Kernel::lineage`, `loong_eventlog::replay_lenient`, `flush_pending` and `replay_compaction`; replay writes no event.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_reopened_session_hands_the_model_its_own_history`.
    /// Rebuild the conversation the log already holds, plus any ancestor prefix.
    ///
    /// The log is the record (ADR-0003), so a kernel that starts with empty `messages`
    /// continues the session *and forgets it*: the model is asked to carry on a
    /// conversation it cannot see. This is the fix, and it is also what ADR-0015's
    /// lineage needs — a child's context is its ancestors' prefix stitched to its own
    /// events, and both are replayed by exactly this code.
    pub(super) fn replay_history(&mut self) -> Result<(), KernelError> {
        let chain = self.lineage()?;
        let depth = chain.len();
        for (index, (path, upto)) in chain.into_iter().enumerate() {
            // History that came from an ancestor says so (ADR-0015): the panel can then
            // answer "where did this come from?" for a session that inherited it.
            let from = (index + 1 < depth).then(|| {
                path.file_stem()
                    .map(|stem| {
                        let stem = stem.to_string_lossy().to_string();
                        if stem == "session" {
                            "default".to_string()
                        } else {
                            stem
                        }
                    })
                    .unwrap_or_else(|| "ancestor".to_string())
            });
            let replay = loong_eventlog::replay_lenient(&path)?;
            // A turn with several tool calls writes **one** assistant message and then
            // each call's events in order (call, verdict, result, call, verdict, result…),
            // so calls and results both accumulate here and are flushed together when the
            // tool phase ends. Flushing at the first result would strand the second call.

            /// Purpose: The assistant turn held back until its tool calls and results are known.
            ///
            /// Serves: a replay that never emits a tool result without its call.
            /// Design: `docs/design/sessions-lineage.md` §2.
            /// Up: `Kernel::replay_history`'s event loop.
            /// Down: `flush_pending` and the three-tuple it carries.
            /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_with_several_tool_calls_replays_every_one_of_them`.
            type Pending = (
                Option<String>,
                Vec<loong_providers::ToolCallRequest>,
                Vec<(String, String, u64)>,
                u64,
            );
            let mut pending: Option<Pending> = None;
            for event in replay.events {
                if event.seq > upto {
                    break;
                }
                match event.kind.as_str() {
                    gen::event::SESSION_FORKED => {}
                    gen::event::MESSAGE_APPENDED => {
                        // The assistant message and its tool calls are recorded as
                        // separate events (the call payloads carry the args), so an
                        // assistant turn is held back until its calls are known — the
                        // alternative is a tool result with no matching call, which is
                        // not a conversation a provider will accept.
                        self.flush_pending(&mut pending)?;
                        let appended: gen::MessageAppended =
                            serde_json::from_value(event.data.clone()).map_err(|e| {
                                KernelError::Session(format!(
                                    "{} at seq {} does not match its kind: {e}",
                                    event.kind, event.seq
                                ))
                            })?;
                        match appended.role {
                            gen::Role::User => {
                                self.messages.push(ChatMessage::User {
                                    text: appended.text.clone(),
                                });
                                let source = match &from {
                                    Some(ancestor) => format!("user from {ancestor}"),
                                    None => "user".to_string(),
                                };
                                let entry = self.ledger.add(
                                    Category::History,
                                    &source,
                                    &appended.text,
                                    Lifetime::Session,
                                    false,
                                );
                                // An ancestor's seq values belong to the ancestor's log,
                                // so only this session's own records get an address.
                                if from.is_none() {
                                    self.ledger.locate(entry, event.seq, event.seq);
                                }
                                self.entry_of.push(Some(entry));
                            }
                            gen::Role::Assistant => {
                                pending = Some((
                                    (!appended.text.is_empty()).then(|| appended.text.clone()),
                                    Vec::new(),
                                    Vec::new(),
                                    event.seq,
                                ));
                            }
                            // The log records only what the conversation holds: a user
                            // turn and an assistant turn. Anything else here is a
                            // schema change this replay has not been taught.
                            other => {
                                return Err(KernelError::Session(format!(
                                    "message.appended at seq {} has role {other:?}, which is \
                                     not part of a conversation",
                                    event.seq
                                )));
                            }
                        }
                    }
                    gen::event::TOOL_CALL => {
                        let call: gen::ToolCall = serde_json::from_value(event.data.clone())
                            .map_err(|e| {
                                KernelError::Session(format!(
                                    "tool.call at seq {} is malformed: {e}",
                                    event.seq
                                ))
                            })?;
                        // Attach it to the assistant turn it belongs to. A call with no
                        // assistant message in front of it still happened — an older
                        // writer, or a hand-edited log — so it gets the turn it needs
                        // rather than making the session unopenable.
                        let slot = pending
                            .get_or_insert_with(|| (None, Vec::new(), Vec::new(), event.seq));
                        // One call, one id. A `/yolo` turn used to write the relaxed call
                        // twice; keeping both would hand the provider a duplicated tool-call
                        // id, which it rejects, so a session written then could never be
                        // resumed. The repeats are the same call, so the first one stands.
                        if slot.1.iter().any(|known| known.call_id == call.call_id) {
                            continue;
                        }
                        slot.1.push(loong_providers::ToolCallRequest {
                            call_id: call.call_id.clone(),
                            tool: call.tool.clone(),
                            args: call.args.clone(),
                        });
                    }
                    gen::event::TOOL_RESULT => {
                        let result: gen::ToolResult = serde_json::from_value(event.data.clone())
                            .map_err(|e| {
                                KernelError::Session(format!(
                                    "{} at seq {} does not match its kind: {e}",
                                    event.kind, event.seq
                                ))
                            })?;
                        // Held back until the tool phase ends: the assistant message
                        // comes first in the conversation, and it must carry every call
                        // this turn made — not just the first.
                        if let Some(slot) = pending.as_mut() {
                            // A result whose call the log never recorded has nowhere to
                            // go in the conversation: the provider rejects a `tool`
                            // message whose `tool_call_id` the assistant turn did not
                            // offer, which is how a session became unopenable. Keep the
                            // answer out rather than the whole session shut.
                            if slot.1.iter().any(|known| known.call_id == result.call_id) {
                                slot.2.push((
                                    result.call_id.clone(),
                                    result.output.clone(),
                                    event.seq,
                                ));
                            }
                        }
                    }
                    gen::event::COMPACTION_APPLIED => {
                        // Compaction clears tool output, so the state it acts on has to be
                        // complete before it is replayed.
                        self.flush_pending(&mut pending)?;
                        let applied: gen::CompactionApplied =
                            serde_json::from_value(event.data.clone()).map_err(|e| {
                                KernelError::Session(format!(
                                    "{} at seq {} does not match its kind: {e}",
                                    event.kind, event.seq
                                ))
                            })?;
                        self.replay_compaction(&applied);
                    }
                    // Provenance, cost, approvals, hooks: records of what happened
                    // around the conversation, not parts of it.
                    _ => {}
                }
            }
            // A call the log never answers — the process died between writing the
            // call and writing its result — would otherwise rebuild an assistant
            // message with `tool_calls` and no tool message, which providers reject
            // with 400. Close it with a result that says the call never answered.
            if let Some(slot) = pending.as_mut() {
                let answered: std::collections::HashSet<&str> =
                    slot.2.iter().map(|(id, _, _)| id.as_str()).collect();
                let unanswered: Vec<String> = slot
                    .1
                    .iter()
                    .filter(|call| !answered.contains(call.call_id.as_str()))
                    .map(|call| call.call_id.clone())
                    .collect();
                for call_id in unanswered {
                    let output = "interrupted: the process exited before this tool answered, so its result was never recorded".to_string();
                    let seq = self.append(
                        gen::event::TOOL_RESULT,
                        &gen::ToolResult {
                            call_id: call_id.clone(),
                            ok: false,
                            output: output.clone(),
                        },
                    )?;
                    slot.2.push((call_id, output, seq));
                }
            }
            self.flush_pending(&mut pending)?;
        }
        Ok(())
    }

    /// Purpose: Push the held assistant turn, then its results, in provider order.
    ///
    /// Serves: a replayed conversation that is valid to every provider.
    /// Design: `docs/design/sessions-lineage.md` §2.
    /// Up: `Kernel::replay_history` at a message boundary, a compaction or the end of a log.
    /// Down: `push_assistant` and `push_tool_result`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_with_several_tool_calls_replays_every_one_of_them`.
    /// Push the assistant turn that was being held, now that its calls are known.
    fn flush_pending(
        &mut self,
        pending: &mut Option<(
            Option<String>,
            Vec<loong_providers::ToolCallRequest>,
            Vec<(String, String, u64)>,
            u64,
        )>,
    ) -> Result<(), KernelError> {
        if let Some((text, calls, results, seq)) = pending.take() {
            // A corrupt or legacy log may hold an assistant turn with neither text nor
            // tool calls (e.g. a reply that was only a `<memory>` block, recorded before
            // the loop guarded against it). Replaying it puts `content: ""`/`null` on the
            // wire and breaks every later request with HTTP 400. Skip only the empty
            // assistant bubble; any recorded tool results below still flush.
            let has_text = text.as_deref().is_some_and(|t| !t.trim().is_empty());
            if has_text || !calls.is_empty() {
                self.push_assistant(None, text, &calls, Some(seq));
            }
            for (call_id, output, seq) in results {
                self.push_tool_result(None, &call_id, &output, Some(seq));
            }
        }
        Ok(())
    }

    /// Purpose: Push a replayed assistant message with the same ledger accounting the live turn uses.
    ///
    /// Serves: a replayed session and a live one that cannot drift.
    /// Design: `docs/design/context-ledger.md` §1 and §6.
    /// Up: `flush_pending`.
    /// Down: `Ledger::add` and the `messages`/`entry_of` vectors.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_reopened_session_hands_the_model_its_own_history`.
    /// The same ledger accounting, message push and index bookkeeping the live turn
    /// does — one implementation, so a replayed session and a live one cannot drift.
    fn push_assistant(
        &mut self,
        from: Option<&str>,
        text: Option<String>,
        calls: &[loong_providers::ToolCallRequest],
        seq: Option<u64>,
    ) {
        let accounting = match (text.as_deref(), calls.first()) {
            (Some(t), None) => t.to_string(),
            (Some(t), Some(_)) => {
                format!("{t}{}", serde_json::to_string(calls).unwrap_or_default())
            }
            (None, Some(_)) => serde_json::to_string(calls).unwrap_or_default(),
            (None, None) => String::new(),
        };
        let source = match from {
            Some(ancestor) => format!("assistant from {ancestor}"),
            None => "assistant".to_string(),
        };
        let entry = self.ledger.add(
            Category::History,
            &source,
            &accounting,
            Lifetime::Session,
            false,
        );
        if let (Some(seq), None) = (seq, from) {
            self.ledger.locate(entry, seq, seq);
        }
        self.entry_of.push(Some(entry));
        self.messages.push(ChatMessage::Assistant {
            text,
            tool_calls: calls.to_vec(),
        });
    }

    /// Purpose: Push a replayed tool result with its turn-scoped entry and per-ancestor source.
    ///
    /// Serves: history that can still say where a result came from.
    /// Design: `docs/design/context-ledger.md` §1–§2.
    /// Up: `flush_pending`.
    /// Down: `Ledger::add` and the `messages`/`entry_of` vectors.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_chain_of_children_is_stitched_oldest_first`.
    fn push_tool_result(
        &mut self,
        from: Option<&str>,
        call_id: &str,
        output: &str,
        seq: Option<u64>,
    ) {
        let source = match from {
            Some(ancestor) => format!("tool:{call_id} from {ancestor}"),
            None => format!("tool:{call_id}"),
        };
        let entry = self
            .ledger
            .add(Category::History, &source, output, Lifetime::Turn, false);
        if let (Some(seq), None) = (seq, from) {
            self.ledger.locate(entry, seq, seq);
        }
        self.entry_of.push(Some(entry));
        self.messages.push(ChatMessage::Tool {
            call_id: call_id.to_string(),
            output: output.to_string(),
        });
    }

    /// Purpose: Reproduce a recorded compaction exactly: clear the same count and drop the same count.
    ///
    /// Serves: a replay that does not guess at a policy which may since have changed.
    /// Design: `docs/design/context-ledger.md` §4 and §7.
    /// Up: `Kernel::replay_history` on a `compaction.applied` event.
    /// Down: `Ledger::clear_tool_outputs` and `drop_oldest_exchange`.
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_drops_the_oldest_exchange_when_clearing_is_not_enough`.
    /// Reproduce a compaction exactly: the event records how many tool outputs were
    /// cleared and how many messages dropped, so a replay does not have to guess at a
    /// policy that may since have changed.
    fn replay_compaction(&mut self, applied: &gen::CompactionApplied) {
        let marker = |entry: &crate::ledger::Entry| {
            format!(
                "[output of {} cleared to save context — re-run the command if you need it again]",
                entry.source
            )
        };
        let cleared = self.ledger.clear_tool_outputs(applied.kept_tokens, marker);
        for entry in cleared
            .cleared
            .iter()
            .take(applied.cleared_tool_outputs as usize)
        {
            if let Some(index) = self.entry_of.iter().position(|id| *id == Some(entry.id)) {
                let call_id = match &self.messages[index] {
                    ChatMessage::Tool { call_id, .. } => call_id.clone(),
                    _ => continue,
                };
                self.messages[index] = ChatMessage::Tool {
                    call_id,
                    output: format!(
                        "[output of {} cleared to save context — re-run the command if you need it again]",
                        entry.source
                    ),
                };
            }
        }
        for _ in 0..applied.dropped_messages {
            if self.drop_oldest_exchange() == 0 {
                break;
            }
        }
    }

    /// Purpose: Walk the session's parent chain, oldest ancestor first, or refuse a missing ancestor or cycle.
    ///
    /// Serves: a child that is either runnable with its prefix or explicitly inoperable.
    /// Design: `docs/design/sessions-lineage.md` §3; `docs/design/events-storage.md` §5.
    /// Up: `Kernel::replay_history`; the lineage tests.
    /// Down: `loong_eventlog::replay_lenient` and `Path::exists`; no other kernel callee.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_child_without_its_parent_says_which_chain_is_broken`.
    /// Where this session came from, oldest ancestor first. A child stores the
    /// reference (ADR-0015), so the chain is read from the child's own first event and
    /// each ancestor's own first event after it. A missing ancestor is fatal and named:
    /// without its prefix the session is not merely unexplained, it is inoperable.
    pub(super) fn lineage(&self) -> Result<Vec<(std::path::PathBuf, u64)>, KernelError> {
        let mut chain: Vec<(std::path::PathBuf, u64)> = Vec::new();
        let mut path = self.log.path().to_path_buf();
        let mut seen: Vec<String> = Vec::new();
        loop {
            let replay = loong_eventlog::replay_lenient(&path)?;
            let first = replay.events.first();
            let Some(first) = first else { break };
            if first.kind != gen::event::SESSION_FORKED {
                break;
            }
            let forked: gen::SessionForked = serde_json::from_value(first.data.clone())
                .map_err(|e| KernelError::Session(format!("session.forked is malformed: {e}")))?;
            if seen.contains(&forked.parent_session) {
                return Err(KernelError::Session(format!(
                    "session lineage is cyclic: {} appears twice",
                    forked.parent_session
                )));
            }
            seen.push(forked.parent_session.clone());
            let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
            // A child lives beside its parent, which is what makes the reference a file
            // name rather than a path that could go stale.
            let parent = if forked.parent_session == "default" {
                dir.join("session.jsonl")
            } else {
                dir.join(format!("{}.jsonl", forked.parent_session))
            };
            if !parent.exists() {
                let mut named: Vec<String> = seen.clone();
                named.reverse();
                return Err(KernelError::Session(format!(
                    "{} is a child of {}, which is not in {}: the chain is {}{} — export the \
                     ancestors with it (ADR-0014)",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    forked.parent_session,
                    dir.display(),
                    named.join(" -> "),
                    format!(
                        " -> {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                )));
            }
            chain.push((parent.clone(), forked.parent_seq));
            path = parent;
        }
        // Oldest first: the prefix has to be in place before what came after it.
        chain.reverse();
        chain.push((self.log.path().to_path_buf(), u64::MAX));
        Ok(chain)
    }
}

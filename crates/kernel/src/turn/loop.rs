//! Purpose: Run one turn: record the prompt, call the model, dispatch tools
//! through the PDP, and stop at an answer, an approval question, a stop, or the
//! step budget.
//!
//! # Contract
//! - **Serves:** a turn a person can follow and audit: every step is an event
//!   (ADR-0003) and every gated registry tool call has a recorded verdict
//!   (ADR-0007).
//! - **Design:** `docs/design/kernel-loop.md`; ADR-0004 fixes this loop, and
//!   ADR-0006 owns the ledger it feeds.
//! - **Upstream:** `Server`'s `prompt.submit` and `approval.respond` handlers, and
//!   `Kernel::submit` for callers that do not stream.
//! - **Downstream:** `Kernel::append`, `Kernel::record_*`, `Ledger`, `Pdp`,
//!   `Registry`, `Model`, `HookRunner`, and the `Kernel::execute` PEP.
//! - **Verify:** `cargo test -p loong-kernel turn::` · `./scripts/check.sh`

use super::*;

use super::hooks::tighten;
use super::nudge::{leaked_tool_call, looks_like_pasted_file};
use super::recall::RECALL_TOOL;
use crate::ledger::estimate_tokens;
use loong_providers::CompletionResponse;

/// Purpose: How many rungs the context ladder may descend before the turn gives up in words.
///
/// Serves: `Kernel::complete_with_ladder`, which must not loop forever on a provider
/// that refuses everything.
/// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §5.
/// Up: `Kernel::complete_with_ladder`.
/// Down: no callee.
/// Verify: `cargo test -p loong-kernel turn::tests::an_overflowing_request_is_compacted_and_retried_instead_of_failing`.
const MAX_LADDER_RUNGS: usize = 2;

/// Purpose: How long to wait before each retry of a transient model failure.
///
/// Serves: `Kernel::complete_with_ladder`, which retries a hiccup before letting the turn
/// unwind.
/// Design: `docs/design/model-faults.md` §2.
/// Up: `Kernel::complete_with_ladder`.
/// Down: no callee; one sleep per retry, shorter than a person's patience.
/// Verify: `cargo test -p loong-kernel turn::tests::a_hiccup_is_retried_and_the_turn_survives`.
///
/// The length is a compromise: a provider that answered 500 usually recovers in well under
/// a second, and a turn that is quietly asleep looks hung, so the schedule stops at 1.2
/// seconds in total. The list's length is the number of retries, so there is one place to
/// read both.
const TRANSIENT_BACKOFF: [std::time::Duration; 2] = [
    std::time::Duration::from_millis(300),
    std::time::Duration::from_millis(900),
];

/// Purpose: Whether a path is a throwaway script location: a `.tmp` component anywhere, or
/// the system temp directory outside the workspace.
///
/// Serves: the scratch trigger of the stall guard, without counting a test workspace or a
/// project that happens to live under `/tmp`.
/// Contract: `turn/loop.rs` stall guard; `Kernel::note_scratch_write` is the only caller.
fn is_scratch_path(path: &str, cwd: &std::path::Path) -> bool {
    let path = std::path::Path::new(path);
    path.components().any(|part| part.as_os_str() == ".tmp")
        || (path.starts_with(std::env::temp_dir()) && !path.starts_with(cwd))
}

/// Purpose: What a dispatched tool call did: finish, or park the turn for a human.
///
/// Serves: one assistant message whose every call gets an answer, either by
/// running it or by saying it did not run.
/// Design: `docs/design/kernel-loop.md` (the approval seam).
/// Up: `Kernel::dispatch` returns it; `Kernel::run_inner` matches it.
/// Down: `PendingCall`, `Kernel::respond_to_approval`.
/// Verify: `cargo test -p loong-kernel turn::tests::an_out_of_bounds_write_asks_then_resumes_on_the_answer`.
pub(crate) enum Dispatch {
    /// The call finished; every sequence it appended is already in `events`.
    Done,
    Pending(PendingCall),
}
impl Kernel {
    /// Purpose: The approval a surface must answer, if the last turn parked one.
    ///
    /// Serves: a caller that needs to know whether the session is waiting on a
    /// human before it may start another turn.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: a surface or status reader (no in-tree caller; `Kernel::submit_with`
    /// checks `self.pending` directly).
    /// Down: `PendingCall`, `Kernel::respond_to_approval`.
    /// Verify: `cargo test -p loong-kernel turn::tests::an_out_of_bounds_write_asks_then_resumes_on_the_answer`.
    pub fn pending(&self) -> Option<&PendingCall> {
        self.pending.as_ref()
    }

    /// Submit a user turn and run the loop until it finishes, asks, or hits the
    /// step limit.
    ///
    /// Purpose: The no-preview entry point: one user turn, run to an ending.
    /// Serves: a caller that has nowhere to stream model deltas to.
    /// Design: `docs/design/kernel-loop.md` §2 and §6.
    /// Up: callers that do not stream (in-tree `turn::tests`); the server's
    /// `prompt.submit` uses `Kernel::submit_with`.
    /// Down: `Kernel::submit_with`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_tool_runs_and_the_turn_finishes`.
    pub fn submit(&mut self, text: &str) -> Result<TurnOutcome, KernelError> {
        self.submit_with(text, &mut |_| {})
    }

    /// As [`Kernel::submit`], but reporting the model's text **as it is written**.
    ///
    /// Deltas are a preview, never the record: they are not logged, not added to the
    /// ledger, and do not change the outcome. The final `message.appended` is the
    /// answer, which is why a client that misses every delta has missed nothing.
    ///
    /// Purpose: Run one user turn, forward preview deltas, and return its ending.
    /// Serves: the interactive surface: it can show the answer forming without
    /// turning a preview into a second source of truth.
    /// Design: `docs/design/kernel-loop.md` §1–§3.
    /// Up: `Server`'s `prompt.submit` handler and `Kernel::submit`.
    /// Down: `Kernel::record_user`, `Kernel::fire_hooks`, `Kernel::run`,
    /// `Kernel::append`, and `Kernel::fetch_mcp_prompt` on the command path.
    /// Verify: `cargo test -p loong-kernel turn::tests::deltas_are_a_preview_and_never_the_record`.
    pub fn submit_with(
        &mut self,
        text: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, KernelError> {
        // A stop belongs to the turn it was asked for: a person who interrupts once and
        // then asks something new has not asked for that to stop too. Cleared here rather
        // than in the loop, because the loop also resumes a turn after an approval — which
        // is the same turn, and its stop still stands.
        self.interrupted
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(p) = &self.pending {
            return Err(KernelError::OutOfOrder(format!(
                "approval {} is still pending — answer it (approve or deny) before \
                 sending another prompt",
                p.request_id
            )));
        }
        // A new turn starts with a fresh budget and fresh stall state. The approval
        // resume path deliberately does not call this: it is the same turn.
        self.begin_turn();
        // `/name args` is an invocation (T-18). A sentence that merely starts with
        // a path (`/etc/hosts is wrong`) is a sentence, and `parse_invocation` is
        // strict about the difference.
        let (prompt, invocation) = match parse_invocation(text) {
            Some((name, args)) => match self.skills.invoke(&name, &args) {
                Some(expansion) => {
                    let source = expansion.source.clone();
                    // An MCP prompt has no local body: fetch it from the server that
                    // owns it, and refuse the turn if that is not possible rather
                    // than sending the model a command name it cannot resolve.
                    let fetched = match expansion.prompt {
                        Some(prompt) => Ok((prompt, expansion.tokens)),
                        None => self.fetch_mcp_prompt(&expansion.name, &args),
                    };
                    match fetched {
                        Ok((prompt, tokens)) => (
                            prompt,
                            Some(gen::SkillInvoked {
                                name: expansion.name,
                                source,
                                args,
                                tokens,
                                error: None,
                            }),
                        ),
                        Err(e) => {
                            let event = self.append(
                                gen::event::SKILL_INVOKED,
                                &gen::SkillInvoked {
                                    name: expansion.name.clone(),
                                    source,
                                    args,
                                    tokens: 0,
                                    error: Some(e.clone()),
                                },
                            )?;
                            return Ok(TurnOutcome {
                                steps: 0,
                                final_text: None,
                                pending_approval: None,
                                refused: Some(format!(
                                    "/{} could not be loaded: {e}",
                                    expansion.name
                                )),
                                events: vec![event],
                                interrupted: false,
                            });
                        }
                    }
                }
                None => {
                    // An unknown command is refused rather than sent to the model as
                    // a prompt: guessing what `/reveiw` meant is not a service.
                    let event = self.append(
                        gen::event::SKILL_INVOKED,
                        &gen::SkillInvoked {
                            name: name.clone(),
                            source: "<none>".to_string(),
                            args,
                            tokens: 0,
                            error: Some(format!(
                                "no skill named {name:?}; /help lists what exists"
                            )),
                        },
                    )?;
                    return Ok(TurnOutcome {
                        steps: 0,
                        final_text: None,
                        pending_approval: None,
                        refused: Some(format!(
                            "unknown command /{name} — /help lists the skills and commands available here"
                        )),
                        events: vec![event],
                        interrupted: false,
                    });
                }
            },
            None => (text.to_string(), None),
        };
        let mut events = Vec::new();
        if let Some(invocation) = invocation {
            events.push(self.append(gen::event::SKILL_INVOKED, &invocation)?);
        }
        // A steer that missed its turn — the person pressed the key as the previous one was
        // ending — is spoken before this prompt, not after it: it was typed first. One
        // guarded drain decides where each text lands, so it is delivered exactly once.
        self.apply_requested_steer(&mut events)?;
        events.push(self.record_user(&prompt)?);
        let report = self.fire_hooks(
            HookEvent::UserPromptSubmit,
            json!({"text": text, "profile": self.config.profile}),
            &mut events,
        )?;
        if report.tightening() {
            // There is no approval seam for a prompt, so "ask" has no answerer
            // here and must not be read as consent (ADR-0007: unanswered asks
            // fail closed).
            let why = report.reason();
            return Ok(TurnOutcome {
                steps: 0,
                final_text: None,
                pending_approval: None,
                refused: Some(format!("refused by hook: {why}")),
                events,
                interrupted: false,
            });
        }
        self.run(events, on_delta)
    }

    /// Start a new turn's bookkeeping: a fresh step budget, a fresh stall window and a map
    /// that must be seated again.
    ///
    /// Purpose: Reset the state that belongs to one turn, and only to one turn.
    /// Serves: a reply after a step-limit or stall note gets a full budget, while an
    /// approval resume keeps spending the current one.
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.1–§4.3.
    /// Up: `Kernel::submit_with`, before command expansion and the prompt hook.
    /// Down: `Kernel.steps_taken`, `Kernel.segment_start`, `Kernel.succeeded`,
    /// `Kernel.renewals`, `Kernel.map_seated`, `Kernel.recent_calls`,
    /// `Kernel.consecutive_failures`, `Kernel.scratch_writes`,
    /// `Kernel.compaction_steps` and `Kernel::refresh_mcp`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_step_budget_survives_an_approval_resume`.
    fn begin_turn(&mut self) {
        self.steps_taken = 0;
        self.segment_start = 0;
        self.succeeded = 0;
        self.renewals = 0;
        self.map_seated = false;
        self.recent_calls.clear();
        self.consecutive_failures = 0;
        self.scratch_writes.clear();
        self.compaction_steps.clear();
        // A server that announced a change since the last turn is re-listed here,
        // before this turn's request is built: the request is the one thing a
        // notification cannot retroactively change (`mcp-client.md` §6).
        self.refresh_mcp();
    }

    /// Answer a pending approval; the decision is an event either way.
    ///
    /// Purpose: Record the human's decision on the parked call and resume the same
    /// turn.
    /// Serves: a turn that stopped instead of blocking, now able to finish after the
    /// person answers.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server`'s `approval.respond` handler; `Kernel::pending` is the state it
    /// consumes.
    /// Down: `Kernel::append` (`approval.decided`), `Kernel::fire_hooks` for
    /// `permission_decided`, `Kernel::execute`, `Kernel::record_tool_result`, and
    /// `Kernel::run`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_granted_approval_still_cannot_escape_the_workspace`.
    pub fn respond_to_approval(
        &mut self,
        request_id: &str,
        granted: bool,
        scope: ApprovalScope,
        reason: Option<&str>,
    ) -> Result<TurnOutcome, KernelError> {
        self.respond_to_approval_with(request_id, granted, scope, reason, &mut |_| {})
    }

    /// Answer a pending approval while narrating the resumed turn to whoever asked.
    ///
    /// Purpose: Record the decision and run the rest of the turn with the model's own
    /// words reachable as they arrive, exactly as `submit_with` does for a new turn.
    /// Serves: a surface that answered the question and must therefore keep watching —
    /// the resumed turn can be long, and a silent one reads as a click that did nothing.
    /// Design: `docs/design/kernel-loop.md` §5, `docs/design/flows/tool-approval.md` §2.
    /// Up: `Server`'s `approval.respond` handler, through `respond_to_approval`.
    /// Down: `Kernel::run` with the caller's sink; the same body as
    /// `respond_to_approval`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_resumed_turn_reaches_the_observer`.
    pub fn respond_to_approval_with(
        &mut self,
        request_id: &str,
        granted: bool,
        scope: ApprovalScope,
        reason: Option<&str>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, KernelError> {
        let Some(pending) = self.pending.take() else {
            return Err(KernelError::OutOfOrder("no approval is pending".into()));
        };
        if pending.request_id != request_id {
            let want = pending.request_id.clone();
            self.pending = Some(pending);
            return Err(KernelError::OutOfOrder(format!(
                "{request_id} is not pending (waiting on {want})"
            )));
        }
        let mut events = vec![self.append(
            gen::event::APPROVAL_DECIDED,
            &gen::ApprovalDecided {
                request_id: request_id.to_string(),
                granted,
                scope,
                reason: reason.map(|r| r.to_string()),
            },
        )?];
        self.fire_hooks(
            HookEvent::PermissionDecided,
            json!({
                "request_id": request_id,
                "tool": pending.tool,
                "granted": granted,
                "scope": scope,
            }),
            &mut events,
        )?;
        if granted {
            // "本会话允许" remembers the command's irreversible shape, so the
            // same shape does not ask again this session. Only `Session` does
            // this; `Once` runs the call and forgets, and the set dies with the
            // kernel, so a restart asks again.
            if scope == ApprovalScope::Session {
                self.remember_irreversible(&pending.args);
            }
            let (ok, output) = self.execute(&pending.tool, &pending.args);
            events.push(self.record_tool_result(&pending.call_id, ok, &output)?);
            let tool_name = pending.tool.clone();
            let call_id = pending.call_id.clone();
            // The same seam as the un-gated path: a tool that ran after an
            // approval is still a tool that ran.
            self.fire_hooks(
                HookEvent::PostTool,
                json!({"tool": tool_name, "call_id": call_id, "ok": ok, "output": output}),
                &mut events,
            )?;
        } else {
            let output = match reason {
                Some(r) => format!("denied by the user: {r}"),
                None => "denied by the user".to_string(),
            };
            events.push(self.record_tool_result(&pending.call_id, false, &output)?);
        }
        // The same observer the prompt had: answering a question does not hand the
        // rest of the turn to nobody. A surface that asked and answered is watching,
        // and the resumed turn's own deltas and events must reach it as they happen —
        // the bug was a click that resumed a whole turn in silence.
        self.run(events, on_delta)
    }

    // ------------------------------------------------------------- the loop

    /// Run one turn, then leave one summary on the ridge for it.
    ///
    /// The turn's own account is written after `run_inner` returns, on every path —
    /// answered, interrupted, failed — because a turn that did not finish still did
    /// something worth keeping. A turn that stops for an approval is the one exception:
    /// it has not ended, so it has no account of itself yet.
    ///
    /// Purpose: Run one turn and settle its ridge line afterwards.
    /// Serves: a summary for every finished turn, with or without a restructure pass.
    /// Design: `docs/design/kernel-loop.md` §2; ADR-0024 §2.
    /// Up: `Kernel::submit_with` and `Kernel::respond_to_approval_with`.
    /// Down: `Kernel::run_inner`, `Kernel::finish_turn_memory`, `Kernel::backfill_ridges`.
    /// Verify: `cargo test -p loong-kernel turn::`.
    fn run(
        &mut self,
        events: Vec<u64>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, KernelError> {
        let result = self.run_inner(events, on_delta);
        // Every way a turn can end leaves one summary: answered, interrupted, or failed.
        // What the turn did is worth keeping even when it did not finish, and the row is
        // where a later lift finds it. A turn that stops for an approval is the one
        // exception: it has not ended, so it has no account of itself yet.
        let pending = self.pending.as_ref().is_some();
        if !pending {
            let seq_to = self.log.last_seq();
            if let Err(e) = self.finish_turn_memory(seq_to) {
                self.memory_degraded = Some(format!("轮摘要未能写入日志：{e}"));
            }
            // The summary that just landed may belong to a turn that a pass had already
            // reduced to a mechanical stub — on a resumed session it always does. Now
            // that the turn has an account, the stub becomes the line it wrote.
            self.backfill_ridges();
        }
        result
    }

    /// Purpose: The step loop: stop check, context preparation, routing, one model
    /// call, and the tool fan-out.
    ///
    /// Serves: one turn that advances only by complete steps, so a stop or an
    /// approval leaves no half-executed state.
    /// Design: `docs/design/kernel-loop.md` §2, §4 and §6.
    /// Up: `Kernel::run`.
    /// Down: `Kernel::interrupted`, `Kernel::refresh_memory`, `Kernel::seat_map`,
    /// `Kernel::compact_if_needed`, `Kernel::tool_specs`, `Router::select`,
    /// `Model::complete_streaming`, `Kernel::record_model_selected`,
    /// `Kernel::record_cost`, `Kernel::record_assistant`, `Kernel::dispatch`,
    /// `leaked_tool_call`, `looks_like_pasted_file`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_step_limit_stops_a_spinning_model`.
    fn run_inner(
        &mut self,
        mut events: Vec<u64>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<TurnOutcome, KernelError> {
        // Which tools have actually run this turn, and whether we have already objected
        // to a reply that only *described* the change. Both exist for one measured
        // failure: a local model asked to write a file pasted the file into the reply
        // instead, and the turn ended as if it had succeeded. The names (not a bool)
        // matter for the *printed call* variant: a model that read a file and then
        // printed `write_file` must still be corrected, while one that wrote the file and
        // then quoted the call in its summary must not be asked to write it again.
        let mut ran: Vec<String> = Vec::new();
        let mut nudged = false;
        // Whether this segment has already pushed back on an empty reply. Unlike the
        // prose nudges this one does not reset on a tool call: an empty answer is a
        // malformed turn ending, not a description of work, so at most one re-ask is
        // allowed per `run_inner` call before failing with a protocol error.
        let mut empty_nudged = false;
        // The budget belongs to the turn, not to this run of the loop: an approval
        // resume re-enters here and must spend what is left, not a second budget.
        // A segment is one run of the step budget. A productive segment renews the
        // budget instead of handing the turn back with "reply to continue": the person
        // asked for the task, not for a fixed number of model calls. Renewal is bounded
        // by `max_continuations` and gated on progress, so a spinner still stops.
        let mut segments = 0usize;
        // The L4 map is seated once, before the first request of the turn. Seating it
        // inside the loop rewrites a block that sits before the conversation, which
        // invalidates every provider cache entry after it (spec §4.3). An approval
        // resume already seated it and starts from the same bytes.
        if !self.map_seated {
            self.refresh_memory();
            self.seat_map();
            // The card follows the map: intent is seated next to the map that says
            // where the work stands, and both stay in front of the conversation.
            self.seat_task_card();
            self.map_seated = true;
        }
        loop {
            let start = self.steps_taken;
            let progress_before = self.progress_marker();
            // Each segment gets the full budget; an approval resume keeps its place and
            // therefore spends only what this segment has left.
            let remaining = self
                .config
                .max_steps
                .saturating_sub(start.saturating_sub(self.segment_start));
            for offset in 1..=remaining {
                let step = start + offset;
                // A permissions change asked for from outside is applied here, before the
                // step's model call and its tool decisions: the question this step would
                // have asked must never be asked after the person already said yes.
                self.apply_requested_permissions()?;
                // A stop asked for between steps stops here: after the last tool finished,
                // before the next model call. Nothing half-done is left behind.
                if self.interrupted() {
                    events.push(self.append(
                        gen::event::TURN_INTERRUPTED,
                        &gen::TurnInterrupted {
                            reason: "interrupted".to_string(),
                        },
                    )?);
                    return Ok(TurnOutcome {
                        steps: step - 1,
                        final_text: None,
                        pending_approval: None,
                        refused: None,
                        events,
                        interrupted: true,
                    });
                }
                // A model that repeats a call, keeps failing, or churns throwaway scripts is
                // not making progress. Stop and ask, rather than spending the rest of the
                // budget on the same loop.
                if let Some(reason) = self.stall_reason() {
                    let note = format!(
                        "stopped after {} steps without progress (stall guard): {reason} — \
                     tell me how you want to proceed",
                        self.steps_taken
                    );
                    events.push(self.record_assistant(Some(&note), &[])?);
                    return Ok(TurnOutcome {
                        steps: self.steps_taken,
                        final_text: Some(note),
                        pending_approval: None,
                        refused: None,
                        events,
                        interrupted: false,
                    });
                }
                // A message the person handed to this turn (steer) lands here and nowhere
                // else: every tool call of the previous step has its result, so the user
                // message sits where every provider expects one. It runs after the stop and
                // stall checks on purpose — a stop and a stall both end the turn, and a
                // message queued for it then belongs to the next one.
                self.apply_requested_steer(&mut events)?;
                self.refresh_memory();
                // Both passes report what they freed. If both fired in one step they are one
                // pass for the thrash window: the earlier `before` and the later `after`.
                let aged = self.age_tool_outputs(&mut events)?;
                let compacted = self.compact_if_needed(&mut events, None)?;
                let pass = match (aged, compacted) {
                    (Some((before, _)), Some((_, after))) => Some((before, after)),
                    (Some(pass), None) | (None, Some(pass)) => Some(pass),
                    (None, None) => None,
                };
                if let Some((before, after)) = pass {
                    // Three passes inside five steps are only thrash when they are not keeping
                    // up: each freed under five percent, or left the context over its ceiling.
                    // Legitimate aging at a busy step must not stop the turn.
                    self.note_compaction(step, before, after);
                    if let Some(reason) = self.compaction_thrash() {
                        let note = format!(
                        "stopped after {} steps without progress (compaction thrash): {reason} — \
                         the session's own history fills its budget; raise `budget_tokens` in the \
                         configuration, or split the task into a fresh session",
                        self.steps_taken
                    );
                        events.push(self.record_assistant(Some(&note), &[])?);
                        return Ok(TurnOutcome {
                            steps: self.steps_taken,
                            final_text: Some(note),
                            pending_approval: None,
                            refused: None,
                            events,
                            interrupted: false,
                        });
                    }
                    self.seat_map();
                }
                let mut request = CompletionRequest {
                    messages: self.messages.clone(),
                    tools: self.tool_specs(),
                };
                // Routing happens here, per call, from facts the session can explain —
                // and a change of model is an event, not a hidden optimisation.
                let facts = loong_config::Facts {
                    context_tokens: self.ledger.total_tokens(),
                    step: step as u64,
                };
                let (chosen, rule) = self.router.select(&facts);
                let chosen = chosen
                    .filter(|name| self.models.contains_key(*name))
                    .unwrap_or(self.selected_model.as_str())
                    .to_string();
                if chosen != self.selected_model {
                    events.push(self.record_model_selected(
                        &chosen,
                        rule.map(|r| r.condition.render()),
                        &facts,
                    )?);
                }
                // The completion this step is about to take belongs to the turn's budget,
                // whatever run of the loop it is in.
                self.steps_taken = step;
                let Some(response) =
                    self.complete_with_ladder(&chosen, &mut request, on_delta, &mut events)?
                else {
                    // The provider refuses even the smallest request we can build. This is
                    // the ladder's last rung and it is not a failure: the log, the plan and
                    // the work so far are all still here, so the next sentence continues.
                    let note = format!(
                        "stopped after {} steps: this turn could not be sent, the context is full \
                     even after shedding what could be shed — the work so far is saved; send a \
                     new message to continue, or raise `budget_tokens` in the configuration",
                        self.steps_taken
                    );
                    events.push(self.record_assistant(Some(&note), &[])?);
                    return Ok(TurnOutcome {
                        steps: self.steps_taken,
                        final_text: Some(note),
                        pending_approval: None,
                        refused: None,
                        events,
                        interrupted: false,
                    });
                };
                events.push(self.record_cost(&response.usage)?);

                if response.tool_calls.is_empty() {
                    // The summary the model wrote for itself comes out before either the
                    // nudge check or the record sees the text: it is the harness's, not
                    // the person's, and leaving it in would show it and bill it twice.
                    let text = self.absorb_memory_block(&response.text.unwrap_or_default(), true);
                    // An empty visible answer with no tool calls (e.g. a reply that was
                    // only a `<memory>` block, or all reasoning with no content) is never
                    // a valid assistant turn: providers reject `{"role":"assistant",
                    // "content":""}` with HTTP 400 on every later request. Nudge once for
                    // real prose; if it still comes back empty, fail without recording it.
                    if text.trim().is_empty() {
                        if empty_nudged {
                            return Err(KernelError::Model(loong_providers::ModelError::Protocol(
                                "the model returned an empty reply (no text and no tool calls) twice in a row"
                                    .to_string(),
                            )));
                        }
                        empty_nudged = true;
                        self.messages.push(ChatMessage::User {
                            text: "Your last reply had no answer text: the reply was empty after removing the <memory> block, or was empty to begin with. Write the actual reply to the user now in plain text before the <memory> block, and do not put the reply inside <memory>.".to_string(),
                        });
                        self.entry_of.push(None);
                        continue;
                    }
                    // A reply that pastes a file, or prints a tool call, and never *calls* a
                    // tool is not a finished task. Object once, in as many words, and give the
                    // model a turn to act; if it does it again, accept the answer and let the
                    // person see what happened rather than looping.
                    if !nudged {
                        // Two shapes of the same failure, and they need different words. A
                        // printed call (measured with `qwen2.5:7b-instruct` on Ollama's
                        // OpenAI shim: `{"name":"write_file",…}` inside `content`) named the
                        // tool it wanted, so the correction can name it too; a pasted file
                        // names nothing and the correction has to say `write_file` itself.
                        let printed = leaked_tool_call(&text).filter(|tool| {
                            // Printing a call for a tool that already ran this turn is a
                            // summary of what happened, not an attempt that failed.
                            !ran.iter().any(|done| done == tool)
                        });
                        // A pasted file is only suspect before anything has run: afterwards a
                        // reply may quote code freely, which is the guard this keeps.
                        let pasted =
                            printed.is_none() && ran.is_empty() && looks_like_pasted_file(&text);
                        if printed.is_some() || pasted {
                            nudged = true;
                            let correction = match &printed {
                                Some(tool) => format!(
                                "You wrote the `{tool}` call as text — a `<tool_call>` block or \
                                 JSON in your reply — instead of emitting a real tool call, so \
                                 nothing ran and the workspace is unchanged. Emit `{tool}` now \
                                 as an actual tool call with the arguments you intended. Do not \
                                 print the call and do not wrap it in `<tool_call>`: printing it \
                                 is what made it do nothing."
                            ),
                                None => {
                                    "You answered with the file's contents in chat and did not \
                                     call a tool, so nothing was written to the workspace. Call \
                                     `write_file` now with the full content in the `content` \
                                     argument, then tell me the path you wrote."
                                        .to_string()
                                }
                            };
                            // The correction is a message the ledger does not account for —
                            // it is the harness talking, not the person — but it still owns a
                            // slot in `entry_of`. Without this slot every later index is off
                            // by one, and a stubbing pass then reads the wrong entry or slices
                            // past the end.
                            self.messages.push(ChatMessage::User { text: correction });
                            self.entry_of.push(None);
                            // Not recorded as a message event: this is the harness
                            // course-correcting, not something the person said. The retry's
                            // assistant message is what the log will show, which is the answer
                            // that actually mattered.
                            continue;
                        }
                    }
                    events.push(self.record_assistant(Some(&text), &[])?);
                    return Ok(TurnOutcome {
                        steps: step,
                        final_text: Some(text),
                        pending_approval: None,
                        refused: None,
                        events,
                        interrupted: false,
                    });
                }

                for call in &response.tool_calls {
                    ran.push(call.tool.clone());
                }
                // A block written on a step that still calls tools is dropped: the turn
                // has not ended, so it has no account of itself yet (ADR-0024).
                let step_text = response
                    .text
                    .as_deref()
                    .map(|text| self.absorb_memory_block(text, false));
                events.push(self.record_assistant(step_text.as_deref(), &response.tool_calls)?);
                for (at, call) in response.tool_calls.iter().enumerate() {
                    match self.dispatch(call, &mut events)? {
                        Dispatch::Done => {}
                        Dispatch::Pending(pending) => {
                            // The rest of this message was never dispatched, and the provider
                            // requires an answer for **every** call it was told about: a request
                            // carrying one assistant message with three calls and one result is
                            // rejected outright, which is how a model that batches its calls — and
                            // asks for permission on the first of them — breaks its own session.
                            // Say they did not run; the model re-issues what it still wants.
                            for skipped in &response.tool_calls[at + 1..] {
                                // The call goes into the log before its answer, so the
                                // answer still has a question after a resume: a `tool`
                                // message the assistant turn never offered is a request
                                // the provider rejects.
                                events.extend(self.record_skipped_call(skipped)?);
                                events.push(self.record_skipped_result(
                                    &skipped.call_id,
                                    &format!(
                                        "not run: the turn stopped to ask about {} first",
                                        pending.request_id
                                    ),
                                )?);
                            }
                            self.pending = Some(pending.clone());
                            return Ok(TurnOutcome {
                                steps: step,
                                final_text: None,
                                pending_approval: Some(pending),
                                refused: None,
                                events,
                                interrupted: false,
                            });
                        }
                    }
                }
            }
            // The segment ran out of budget. Renew only when it got something done: a
            // segment of failures or repeats must not buy itself another segment, which
            // is what would let a spinner outlive the stall guard.
            if self.progress_marker() == progress_before {
                break;
            }
            if segments >= self.config.max_continuations {
                break;
            }
            segments += 1;
            self.renewals += 1;
            self.segment_start = self.steps_taken;
            // A renewal is the moment to restate the goal: the segment that just
            // ended is exactly the material the card lost to stubs.
            self.seat_task_card();
        }
        // The stop says which rule stopped it: a spent budget, or a cap on how often a
        // working turn may extend it. "renewed" is the word that makes the difference
        // visible instead of leaving the person to guess why a productive turn ended.
        let note = if self.renewals == 0 {
            format!(
                "stopped after {} steps without finishing (step limit) — reply to continue, or \
                 raise `max_steps` in the configuration",
                self.config.max_steps
            )
        } else {
            format!(
                "stopped after {} steps without finishing: renewed the step budget {} time(s) \
                 and still did not finish — reply to continue, or raise `max_steps` in the \
                 configuration",
                self.steps_taken, self.renewals
            )
        };
        events.push(self.record_assistant(Some(&note), &[])?);
        Ok(TurnOutcome {
            steps: self.steps_taken,
            final_text: Some(note),
            pending_approval: None,
            refused: None,
            events,
            interrupted: false,
        })
    }

    /// Purpose: Send one request; retry it through a hiccup, and when the provider refuses it as too big, shed and retry inside the turn.
    ///
    /// Serves: `Kernel::run_inner`'s single model call, so a hiccup costs a second
    /// and an oversized request costs a compaction pass, instead of either costing
    /// the whole task. Two reports decide this shape. A long session died with
    /// `Model(Transport("context_length_exceeded"))` on the first call it made after
    /// the history grew, and every later turn died the same way because a new turn
    /// starts from the same context. Later, a turn died with
    /// `model: transport: HTTP 500: {"type":"internal_error"}` in the request that
    /// resumed it — the tool had already run and its approval had already been spent,
    /// and a bad minute on the far side threw the rest of the task away.
    /// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §5, `docs/design/model-faults.md` §1.
    /// Up: `Kernel::run_inner`.
    /// Down: `Model::complete_streaming`, `Kernel::compact_if_needed`,
    /// `Kernel::drop_oldest_exchange`, `ModelError::is_context_overflow`,
    /// `ModelError::is_transient`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_hiccup_is_retried_and_the_turn_survives`.
    ///
    /// Two different failures, two different answers. A **hiccup** (5xx, 429, a socket
    /// that closed) is retried as-is on `TRANSIENT_BACKOFF`: nothing was recorded, so the
    /// same request may simply work. A **size refusal** descends two rungs, then stops
    /// honestly. Rung 1 forces a compaction pass at half the
    /// context, which is stricter than any configured ceiling and therefore frees
    /// real room; rung 2 drops the oldest exchanges, which is the only lever left
    /// when clearing cannot reach the ceiling. Nothing here calls a model: the moment
    /// the context is full is the worst moment to queue another inference behind it.
    ///
    /// `Ok(None)` means "the provider will not take this even at its smallest"; the
    /// caller ends the turn in words the person can act on, and never as `Err`.
    fn complete_with_ladder(
        &mut self,
        chosen: &str,
        request: &mut CompletionRequest,
        on_delta: &mut dyn FnMut(&str),
        events: &mut Vec<u64>,
    ) -> Result<Option<CompletionResponse>, KernelError> {
        let before = self.ledger.total_tokens();
        let mut attempts = 0;
        let mut rung: Option<&'static str> = None;
        let mut rungs = 0;
        let mut retries = 0;
        loop {
            attempts += 1;
            let outcome = {
                let model = self
                    .models
                    .get_mut(chosen)
                    .expect("the chosen model exists");
                model.complete_streaming(request, on_delta)
            };
            match outcome {
                Ok(response) => {
                    if let Some(rung) = rung {
                        events.push(
                            self.append(
                                gen::event::CONTEXT_DEGRADED,
                                &gen::ContextDegraded {
                                    ladder: rung.to_string(),
                                    attempts,
                                    tokens_before: before,
                                    tokens_after: self.ledger.total_tokens(),
                                    note:
                                        "the provider refused the request for size; the turn shed \
                                       context and continued"
                                            .to_string(),
                                },
                            )?,
                        );
                    }
                    return Ok(Some(response));
                }
                Err(error) if !error.is_context_overflow() => {
                    // Not a size problem. A hiccup — a 500, a 429, a socket that closed
                    // before an answer arrived — is not a fault of this request: nothing
                    // was recorded, so asking again is not asking twice. It is retried
                    // here, before the turn unwinds, because the alternative is losing the
                    // whole task to the far side's bad minute, including the tool result
                    // an approval just paid for. A refusal (400, 401, 422) is not retried:
                    // it would be refused again.
                    if error.is_transient() {
                        if let Some(pause) = TRANSIENT_BACKOFF.get(retries) {
                            retries += 1;
                            // A retried call may repeat preview deltas the failed attempt
                            // already sent; the deltas are a preview, never the record, so
                            // the answer that is finally logged is still sent once.
                            eprintln!(
                                "[model] {} is a transient failure ({retries}/{}); retrying",
                                error,
                                TRANSIENT_BACKOFF.len()
                            );
                            std::thread::sleep(*pause);
                            continue;
                        }
                        eprintln!(
                            "[model] {} survived {} retries; the turn fails",
                            error,
                            TRANSIENT_BACKOFF.len()
                        );
                    }
                    // Degrading here would hide the fault behind a compaction pass that
                    // cannot fix it.
                    return Err(KernelError::Model(error));
                }
                Err(_) if rungs >= MAX_LADDER_RUNGS => {
                    events.push(
                        self.append(
                            gen::event::CONTEXT_DEGRADED,
                            &gen::ContextDegraded {
                                ladder: "give-up".to_string(),
                                attempts,
                                tokens_before: before,
                                tokens_after: self.ledger.total_tokens(),
                                note: "the smallest request this turn can build was still refused"
                                    .to_string(),
                            },
                        )?,
                    );
                    return Ok(None);
                }
                Err(_) => {
                    rungs += 1;
                    if rungs == 1 {
                        rung = Some("overflow-retry");
                        // Stricter than any ceiling the configuration asks for, so the
                        // pass cannot decline for being already under it.
                        let desperate = before / 2;
                        self.compact_if_needed(events, Some(desperate))?;
                    } else {
                        rung = Some("minimal");
                        self.shed_to_minimal();
                    }
                    *request = CompletionRequest {
                        messages: self.messages.clone(),
                        tools: self.tool_specs(),
                    };
                }
            }
        }
    }

    /// Purpose: Drop exchanges until only the prompt blocks and the turn being answered are left.
    ///
    /// Serves: the ladder's last rung, when clearing tool output cannot reach the
    /// ceiling. It keeps every leading `System` message — the operator's prompt, the
    /// workspace's instructions, the cognitive map — because losing those changes who
    /// the model is, not what it remembers.
    /// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §5.
    /// Up: `Kernel::complete_with_ladder`.
    /// Down: `Kernel::drop_oldest_exchange` and `Ledger::forget`.
    /// Verify: `cargo test -p loong-kernel turn::tests::an_overflowing_request_is_compacted_and_retried_instead_of_failing`.
    fn shed_to_minimal(&mut self) {
        // With the engine on, the last rung keeps the promise every other rung keeps:
        // an exchange is stubbed, never dropped. Dropping here would delete the only
        // copy of an address at the exact moment the person most needs one — and it
        // would do it silently, with `dropped_messages` still reporting 0.
        if self.context_engine.is_some() {
            while self.stub_old_exchanges(1) > 0 {}
            while self.merge_oldest_pair() {}
            return;
        }
        // Engine off is the rollback path, byte for byte: drop the oldest exchanges.
        // `drop_oldest_exchange` stops by itself at the last exchange, so the prompt
        // being answered is never the thing it drops.
        while self.drop_oldest_exchange() > 0 {}
    }

    /// Purpose: Remember one dispatched call so a run of identical calls is visible.
    ///
    /// Serves: the repeat trigger of the stall guard; the window holds only the last
    /// `STALL_REPEAT_CALLS` calls because the question is "the last few are equal?".
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
    /// Up: `Kernel::dispatch`, before the call runs.
    /// Down: `Kernel.recent_calls` and `RecentCall`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_repeated_call_stops_as_stalled`.
    fn note_tool_call(&mut self, tool: &str, args: &Json) {
        if self.recent_calls.len() == STALL_REPEAT_CALLS {
            self.recent_calls.pop_front();
        }
        self.recent_calls.push_back(RecentCall {
            tool: tool.to_string(),
            args: args.to_string(),
        });
        // The same call is also evidence for this turn's summary: the files it touched
        // and the commands it ran are counted here rather than recalled later (ADR-0024).
        self.turn_facts.note(tool, args);
    }

    /// Purpose: Remember a throwaway script written this turn, because a new path defeats
    /// an equality check.
    ///
    /// Serves: the scratch trigger of the stall guard.
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
    /// Up: `Kernel::dispatch`, for every call; only `write_file` into a temp path counts.
    /// Down: `Kernel.scratch_writes` and `is_scratch_path`.
    /// Verify: `cargo test -p loong-kernel turn::tests::scratch_script_churn_stops_as_stalled`.
    fn note_scratch_write(&mut self, tool: &str, args: &Json) {
        if tool != "write_file" {
            return;
        }
        let Some(path) = args.get("path").and_then(|value| value.as_str()) else {
            return;
        };
        if is_scratch_path(path, &self.config.cwd) {
            self.scratch_writes.insert(path.to_string());
        }
    }

    /// Purpose: Feed one tool outcome to the consecutive-failure counter.
    ///
    /// Serves: a run of failed calls that changes nothing between attempts.
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
    /// Up: `Kernel::record_tool_result`, so only real outcomes count; a "not run"
    /// result uses `Kernel::record_skipped_result` and skips this.
    /// Down: `Kernel.consecutive_failures`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_run_of_failed_calls_stops_as_stalled`.
    pub(super) fn note_tool_result(&mut self, ok: bool) {
        if ok {
            self.consecutive_failures = 0;
            self.succeeded += 1;
        } else {
            self.consecutive_failures += 1;
        }
    }

    /// Purpose: How much this turn has actually achieved, for the budget-renewal rule.
    ///
    /// Serves: the renewal decision, so a segment that got nothing done cannot buy itself
    /// more steps while a segment that finished real work is not cut off mid-task.
    /// Design: `docs/superpowers/specs/2026-11-07-finite-memory-unbounded-conversation-design.md` §5.
    /// Up: `Kernel::run_inner`, at the start and the end of every segment.
    /// Down: `Kernel.succeeded`, which `Kernel::note_tool_result` already keeps.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_with_progress_continues_past_the_step_budget`.
    fn progress_marker(&self) -> usize {
        self.succeeded
    }

    /// Purpose: Why this turn should stop for lack of progress, if it should.
    ///
    /// Serves: the three stall triggers, checked at a step boundary so a running tool
    /// is never cut in half.
    /// Design: `docs/superpowers/specs/2026-11-03-turn-budget-and-stall-guard-design.md` §4.2.
    /// Up: `Kernel::run_inner`, once per step after the interrupt check.
    /// Down: `Kernel.consecutive_failures`, `Kernel.scratch_writes` and
    /// `Kernel.recent_calls`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_repeated_call_stops_as_stalled`.
    fn stall_reason(&self) -> Option<String> {
        if self.consecutive_failures >= STALL_FAILURES {
            return Some(format!(
                "the last {} tool calls failed",
                self.consecutive_failures
            ));
        }
        if self.scratch_writes.len() >= STALL_SCRATCH_WRITES {
            return Some(format!(
                "{} distinct throwaway files were written under a temp directory",
                self.scratch_writes.len()
            ));
        }
        if self.recent_calls.len() == STALL_REPEAT_CALLS {
            let last = self.recent_calls.back()?;
            if self.recent_calls.iter().all(|call| call == last) {
                return Some(format!(
                    "the same {} call ran {} times in a row",
                    last.tool, STALL_REPEAT_CALLS
                ));
            }
        }
        None
    }

    /// Purpose: Remember the step on which a clearing pass fired, keeping only the last few.
    ///
    /// Serves: the compaction-thrash check, which asks whether three passes fell inside a
    /// five-step window.
    /// Contract: `turn/loop.rs` compaction guard.
    fn note_compaction(&mut self, step: usize, before: u64, after: u64) {
        if self.compaction_steps.len() == COMPACTION_THRASH_PASSES {
            self.compaction_steps.pop_front();
        }
        self.compaction_steps.push_back((step, before, after));
    }

    /// Purpose: Why compaction is thrashing, if it is.
    ///
    /// Serves: the stop that keeps a clear-then-refill loop from spending the rest of the
    /// budget. Three passes inside five steps are only thrash when each freed under five
    /// percent of the context or left it over its ceiling; passes that free real room are
    /// ordinary aging at a busy step.
    /// Design: `docs/superpowers/specs/2026-11-03-context-visibility-and-compaction-thrash-design.md` §4.2.
    /// Up: `Kernel::run_inner`, after a clearing pass appended an event.
    /// Down: `Kernel.compaction_steps`, `COMPACTION_THRASH_PASSES`,
    /// `COMPACTION_THRASH_STEPS`, `COMPACTION_THRASH_FREE_PERCENT` and
    /// `Kernel::input_ceiling`.
    /// Verify: `cargo test -p loong-kernel turn::tests::compaction_thrash_stops_the_turn`.
    fn compaction_thrash(&self) -> Option<String> {
        if self.compaction_steps.len() < COMPACTION_THRASH_PASSES {
            return None;
        }
        let first = self.compaction_steps.front()?.0;
        let last = self.compaction_steps.back()?.0;
        if last.saturating_sub(first) > COMPACTION_THRASH_STEPS {
            return None;
        }
        let ceiling = self.input_ceiling();
        let ineffective = |(_, before, after): &(usize, u64, u64)| {
            let freed = before.saturating_sub(*after);
            let little =
                freed.saturating_mul(100) < before.saturating_mul(COMPACTION_THRASH_FREE_PERCENT);
            let still_over = ceiling.map(|ceiling| *after >= ceiling).unwrap_or(false);
            little || still_over
        };
        if !self.compaction_steps.iter().all(ineffective) {
            return None;
        }
        Some(format!(
            "clearing fired {} times within {} steps, and each freed less than {}% or left the context over its ceiling",
            self.compaction_steps.len(),
            last - first + 1,
            COMPACTION_THRASH_FREE_PERCENT
        ))
    }

    /// Purpose: Turn one model tool call into a recorded verdict and, unless it
    /// asks or is denied, an execution.
    ///
    /// Serves: the single tool chokepoint: the PDP decides here, and the decision
    /// plus the rule that produced it become events.
    /// Design: `docs/design/kernel-loop.md` §3; ADR-0007 owns the allow/ask/deny
    /// ladder.
    /// Up: `Kernel::run_inner`, once per call in the assistant message.
    /// Down: `Kernel::recall_tool`, `Pdp::decide`, `tighten`,
    /// `Kernel::fire_hooks`, `Kernel::append`, `Kernel::execute`,
    /// `Kernel::record_tool_result`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_tightened_policy_denies_without_asking`.
    fn dispatch(
        &mut self,
        call: &ToolCallRequest,
        events: &mut Vec<u64>,
    ) -> Result<Dispatch, KernelError> {
        // Every call the model makes is seen by the stall guard before it runs: three
        // identical calls in a row, or five scratch scripts, is a loop rather than work.
        self.note_tool_call(&call.tool, &call.args);
        self.note_scratch_write(&call.tool, &call.args);
        // The last boundary before a verdict: a request that arrived while the model was
        // returning this call applies now, so the call is allowed rather than asked about.
        self.apply_requested_permissions()?;
        // `recall` is answered from this session's derived memory rather than from
        // the filesystem, so it is not in the registry — but it is still a tool the
        // model may call. It bypasses the registry *and* the PDP, on purpose: it is
        // read-only over the session's own record, which is data the model has
        // already been given in full, so there is nothing to gate. Doing this before
        // the registry lookup is what makes the tool exist at all; without it the
        // model would be told the tool is unknown.
        if call.tool == RECALL_TOOL {
            events.push(self.append(
                gen::event::TOOL_CALL,
                &gen::ToolCall {
                    call_id: call.call_id.clone(),
                    tool: RECALL_TOOL.to_string(),
                    args: call.args.clone(),
                    action_class: ActionClass::Investigate,
                },
            )?);
            let reply = self.recall_answer(&call.args);
            // A read is a use, and the log is what a replay re-reads: the store already
            // counted the heat, and `memory.recalled` is how that count survives.
            let tokens = estimate_tokens(&reply.output);
            for (summary_id, heat) in reply.recalled.clone() {
                events.push(self.append(
                    gen::event::MEMORY_RECALLED,
                    &gen::MemoryRecalled {
                        summary_id,
                        heat,
                        tokens,
                    },
                )?);
            }
            events.push(self.record_tool_result(&call.call_id, reply.ok, &reply.output)?);
            return Ok(Dispatch::Done);
        }
        // The roster's verbs are answered here too, beside `recall` and for the same
        // reason: they act on sessions rather than through a `Tool`, and the roster is
        // their authorisation (ADR-0025 §3). Without a roster none of them is a verb.
        if let Some(done) = self.roster_verb(call, events)? {
            return Ok(done);
        }
        // A child's declaration is an allowlist in fact, not a suggestion: a tool it was
        // not given is refused here, before the registry is consulted, so the answer is
        // the same one a model that never saw the tool would get.
        if self.outside_allowlist(&call.tool) {
            events.push(self.record_tool_result(
                &call.call_id,
                false,
                "this agent's declaration does not allow that tool",
            )?);
            return Ok(Dispatch::Done);
        }
        if let Some(refusal) = self.outside_knowledge(&call.tool, &call.args) {
            events.push(self.record_tool_result(&call.call_id, false, &refusal)?);
            return Ok(Dispatch::Done);
        }
        let Some(tool) = self.tools.get(&call.tool) else {
            events.push(self.record_tool_result(
                &call.call_id,
                false,
                &format!("unknown tool {:?}", call.tool),
            )?);
            return Ok(Dispatch::Done);
        };
        let tool_name = tool.name().to_string();
        let class = tool.action_class(&call.args, &self.config.cwd);
        let mut ruling = self.pdp.decide(class, &tool_name);

        // The attempted call, then the hooks' answers, then the verdict, then
        // whatever happened.
        events.push(self.append(
            gen::event::TOOL_CALL,
            &gen::ToolCall {
                call_id: call.call_id.clone(),
                tool: tool_name.clone(),
                args: call.args.clone(),
                action_class: class,
            },
        )?);
        let report = self.fire_hooks(
            HookEvent::PreTool,
            json!({
                "tool": tool_name,
                "call_id": call.call_id,
                "args": call.args,
                "action_class": class,
                "policy_verdict": ruling.verdict,
                "policy_rule": ruling.rule,
            }),
            events,
        )?;
        // Hooks tighten, never widen (ADR-0008): their verdict replaces the
        // policy's only when it is stricter.
        if let Some(tighter) = tighten(&ruling, &report) {
            ruling = tighter;
        }
        // God mode keeps two refusals where it removed the question (ADR-0022 §2,
        // §3). Deciding this *before* the ruling is recorded keeps the log to one
        // decision, and that decision is a deny — not a prompt, because there is
        // nothing a click could add. The model gets a reason it can act on, so a
        // command rewritten inside the gates runs.
        if self.mode == PermissionMode::God
            && ruling.verdict == Verdict::Ask
            && class == gen::ActionClass::Irreversible
        {
            let command = call
                .args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if let Some(refusal) = loong_tools::god_refusal(command, &self.config.cwd) {
                events.push(self.append(
                    gen::event::POLICY_DECIDED,
                    &gen::PolicyDecided {
                        action_class: class,
                        verdict: Verdict::Deny,
                        rule: refusal.rule().to_string(),
                    },
                )?);
                let said = refusal.to_string();
                events.push(self.record_tool_result(&call.call_id, false, &said)?);
                self.fire_hooks(
                    HookEvent::PostTool,
                    json!({"tool": tool_name, "call_id": call.call_id, "ok": false, "output": said}),
                    events,
                )?;
                return Ok(Dispatch::Done);
            }
        }
        events.push(self.append(
            gen::event::POLICY_DECIDED,
            &gen::PolicyDecided {
                action_class: class,
                verdict: ruling.verdict,
                rule: ruling.rule.clone(),
            },
        )?);

        match ruling.verdict {
            Verdict::Allow => {
                let (ok, output) = self.execute(&call.tool, &call.args);
                events.push(self.record_tool_result(&call.call_id, ok, &output)?);
                // Post hooks cannot undo anything; their answers are recorded so
                // the guard's behaviour stays auditable.
                self.fire_hooks(
                    HookEvent::PostTool,
                    json!({"tool": tool_name, "call_id": call.call_id, "ok": ok, "output": output}),
                    events,
                )?;
                Ok(Dispatch::Done)
            }
            // Opted out: the ruling is allowed instead of asking, and the event says the
            // autonomy was relaxed rather than that the policy changed (ADR-0007 §5).
            // YOLO leaves the irreversible class asked, because a deletion or a leak
            // cannot be taken back (ADR-0020 §2). God covers that class too, and keeps
            // two refusals in its place instead of a question (ADR-0022 §2, §3).
            Verdict::Ask if self.relaxes(class) => {
                events.push(self.append(
                    gen::event::POLICY_DECIDED,
                    &json!({
                        "verdict": Verdict::Allow,
                        "rule": self.relaxed_rule(class),
                        "tool": tool_name,
                    }),
                )?);
                // No second `tool.call`: the call was recorded above, and a repeat
                // would hand a resumed session two calls with one id, which strict
                // providers reject as duplicated.
                let (ok, output) = self.execute(&call.tool, &call.args);
                events.push(self.record_tool_result(&call.call_id, ok, &output)?);
                self.fire_hooks(
                    HookEvent::PostTool,
                    json!({"tool": tool_name, "call_id": call.call_id, "ok": ok, "output": output}),
                    events,
                )?;
                Ok(Dispatch::Done)
            }
            Verdict::Ask => {
                // A child agent has no person attached, so an ask is a refusal with a
                // name, recorded as one: parking the turn would hang until the person
                // killed the session (ADR-0025 §5). The parent may widen the declaration
                // and spawn again, which is a decision a person can see.
                if self.config.no_human {
                    events.push(self.append(
                        gen::event::POLICY_DECIDED,
                        &json!({
                            "verdict": Verdict::Deny,
                            "rule": "no-human",
                            "tool": tool_name,
                        }),
                    )?);
                    let output = format!(
                        "refused: no person is attached to this agent, so nothing can be approved \
                         ({}: {})",
                        ruling.rule, ruling.reason
                    );
                    events.push(self.record_tool_result(&call.call_id, false, &output)?);
                    self.fire_hooks(
                        HookEvent::PostTool,
                        json!({"tool": tool_name, "call_id": call.call_id, "ok": false, "output": output}),
                        events,
                    )?;
                    return Ok(Dispatch::Done);
                }
                // A command the person already approved this session, in this
                // exact shape, does not ask again. Only the irreversible class
                // reaches here unrelaxed (YOLO covers the rest above), and only
                // a shell command has a shape to remember: every irreversible
                // segment's key must already be in the set, or the command —
                // including any unapproved sibling segment — still asks.
                if class == gen::ActionClass::Irreversible && self.is_remembered(&call.args) {
                    events.push(self.append(
                        gen::event::POLICY_DECIDED,
                        &json!({
                            "verdict": Verdict::Allow,
                            "rule": "remembered:session",
                            "tool": tool_name,
                        }),
                    )?);
                    let (ok, output) = self.execute(&call.tool, &call.args);
                    events.push(self.record_tool_result(&call.call_id, ok, &output)?);
                    self.fire_hooks(
                        HookEvent::PostTool,
                        json!({"tool": tool_name, "call_id": call.call_id, "ok": ok, "output": output}),
                        events,
                    )?;
                    return Ok(Dispatch::Done);
                }
                let request_id = format!("appr-{}", self.approvals + 1);
                self.approvals += 1;
                self.fire_hooks(
                    HookEvent::PermissionRequested,
                    json!({
                        "request_id": request_id,
                        "tool": tool_name,
                        "action_class": class,
                        "reason": ruling.reason,
                    }),
                    events,
                )?;
                events.push(self.append(
                    gen::event::APPROVAL_REQUESTED,
                    &gen::ApprovalRequested {
                        request_id: request_id.clone(),
                        action_class: class,
                        reason: ruling.reason.clone(),
                    },
                )?);
                Ok(Dispatch::Pending(PendingCall {
                    request_id,
                    call_id: call.call_id.clone(),
                    tool: tool_name,
                    args: call.args.clone(),
                    class,
                    rule: ruling.rule,
                    reason: ruling.reason,
                }))
            }
            Verdict::Deny => {
                let output = format!("denied by policy ({}): {}", ruling.rule, ruling.reason);
                events.push(self.record_tool_result(&call.call_id, false, &output)?);
                Ok(Dispatch::Done)
            }
        }
    }

    /// The PEPs: the tool runner (which refuses to write outside the workspace)
    /// and whatever confinement the kernel was given, applied to each child.
    ///
    /// Purpose: Run a tool through the registry and the confinement policy, and
    /// report success or the tool's error.
    /// Serves: a tool call that has been allowed, or granted after asking, actually
    /// runs with the same PEP on both paths.
    /// Design: `docs/design/kernel-loop.md` §3; ADR-0007 owns enforcement.
    /// Up: `Kernel::dispatch` (allow and `/yolo` arms) and
    /// `Kernel::respond_to_approval` (granted).
    /// Down: `Registry::get`, `Tool::execute`, `ExecContext::new`,
    /// `Kernel::recall_tool`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_granted_approval_still_cannot_escape_the_workspace`.
    fn execute(&self, tool: &str, args: &Json) -> (bool, String) {
        // `recall` is not in the registry: it answers from this session's derived
        // memory rather than from the filesystem, so it needs state the registry
        // deliberately has none of. It is still a tool from the model's side, and it
        // is still reported the same way — as a `tool.result` event.
        //
        // It deliberately does **not** add a `Category::Retrieval` ledger entry: the
        // answer becomes a tool-result message, which the ledger already counts. A
        // second entry for the same bytes would double-count them against the
        // context budget, which is the one number a person uses to decide whether
        // the session is affordable.
        if tool == RECALL_TOOL {
            return self.recall_tool(args);
        }
        match self.tools.get(tool) {
            Some(t) => {
                let ctx = ExecContext::new(&self.config.cwd, self.confinement.as_ref());
                match t.execute(args, &ctx) {
                    Ok(out) => (true, out),
                    Err(e) => (false, e.to_string()),
                }
            }
            None => (false, format!("unknown tool {tool:?}")),
        }
    }

    /// Whether every irreversible segment of a shell command is already
    /// remembered for this session.
    ///
    /// Only a shell command has a shape to remember; any other tool returns
    /// `false`. A command with no irreversible segment returns `false` too (an
    /// empty match must not auto-approve), and a segment with no resolvable
    /// operand is un-keyable and so is never auto-approved. The match is total:
    /// one remembered segment never launders an unapproved sibling, which is
    /// what keeps `rm -rf .smoke && curl evil.com` asking after `rm -rf
    /// .smoke` was approved on its own.
    ///
    /// Whether this mode turns a question into an allow, for this action class.
    ///
    /// Purpose: The one place the three modes are told apart for a ruling.
    /// Serves: `Kernel::dispatch`'s ask arm.
    /// Design: `docs/design/kernel-loop.md` §5; ADR-0020, ADR-0022.
    /// Up: `Kernel::dispatch`.
    /// Down: `loong_schema::PermissionMode`.
    /// Verify: `cargo test -p loong-kernel turn::tests::god_mode_allows_an_irreversible_action_and_says_so`.
    fn relaxes(&self, class: gen::ActionClass) -> bool {
        match self.mode {
            PermissionMode::Ask => false,
            PermissionMode::Yolo => class != gen::ActionClass::Irreversible,
            PermissionMode::God => true,
        }
    }

    /// The rule a relaxed ruling is recorded under.
    ///
    /// Purpose: Say in the log which mode relaxed the ruling, so a replayed session
    /// does not read god as yolo.
    /// Serves: `Kernel::dispatch`'s ask arm.
    /// Design: `docs/design/kernel-loop.md` §5; ADR-0022 §2.
    /// Up: `Kernel::dispatch`.
    /// Down: nothing.
    /// Verify: `cargo test -p loong-kernel turn::tests::god_mode_allows_an_irreversible_action_and_says_so`.
    fn relaxed_rule(&self, class: gen::ActionClass) -> String {
        match (self.mode, class) {
            (PermissionMode::God, gen::ActionClass::Irreversible) => "god:irreversible".to_string(),
            _ => format!("yolo:{class:?}"),
        }
    }

    /// Purpose: Whether a command's every irreversible segment is already remembered.
    /// Serves: `Kernel::dispatch`'s `Verdict::Ask` arm, which skips the question
    /// when the person already approved this exact shape this session.
    /// Design: `docs/superpowers/specs/2026-11-18-session-approval-remembering.md`.
    /// Up: `Kernel::dispatch`.
    /// Down: `loong_tools::irreversible_segments`, `loong_tools::segment_key` and
    /// `Kernel.remembered_irreversible`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_session_approved_command_does_not_ask_again`.
    fn is_remembered(&self, args: &Json) -> bool {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return false;
        };
        let segments = irreversible_segments(command);
        if segments.is_empty() {
            return false;
        }
        segments
            .iter()
            .all(|seg| segment_key(seg).is_some_and(|k| self.remembered_irreversible.contains(&k)))
    }

    /// Remember every irreversible segment of a shell command for the rest of
    /// this session. Called only on a granted approval with `Session` scope, so
    /// the remembered set is built entirely from shapes a human approved —
    /// never from config or YOLO, which is what keeps ADR-0020 intact.
    ///
    /// Purpose: Store this command's irreversible segment keys for the session.
    /// Serves: `Kernel::respond_to_approval`, on a granted `Session` decision.
    /// Design: `docs/superpowers/specs/2026-11-18-session-approval-remembering.md`.
    /// Up: `Kernel::respond_to_approval`.
    /// Down: `loong_tools::irreversible_segments`, `loong_tools::segment_key` and
    /// `Kernel.remembered_irreversible`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_session_approved_command_does_not_ask_again`.
    fn remember_irreversible(&mut self, args: &Json) {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return;
        };
        for seg in irreversible_segments(command) {
            if let Some(key) = segment_key(&seg) {
                self.remembered_irreversible.insert(key);
            }
        }
    }

    /// Record and adopt a permission mode. The record comes first: a session that stops
    /// asking has to say why, and how far, in its own log (ADR-0007 §5, ADR-0022).
    ///
    /// Purpose: Set the session's mode and keep the log honest about it.
    /// Serves: a person who asks for `/god` or `/yolo` and can still see afterwards
    /// how much autonomy the session had.
    /// Design: `docs/design/kernel-loop.md` §5; ADR-0022.
    /// Up: `Server`'s `permissions.set` handler, `Kernel::apply_requested_permissions`.
    /// Down: `Kernel::append` (`permissions.relaxed`), `Kernel::mode`.
    /// Verify: `cargo test -p loong-kernel turn::tests::god_mode_allows_an_irreversible_action_and_says_so`.
    pub fn set_mode(&mut self, mode: PermissionMode) -> Result<(), KernelError> {
        if self.mode == mode {
            return Ok(());
        }
        self.mode = mode;
        self.append(
            gen::event::PERMISSIONS_RELAXED,
            &gen::PermissionsRelaxed {
                auto_approve: mode.skips_prompts(),
                reason: match mode {
                    PermissionMode::Ask => "the person asked for the prompts back".to_string(),
                    PermissionMode::Yolo => "the person asked for it with /yolo".to_string(),
                    PermissionMode::God => "the person asked for it with /god".to_string(),
                },
                mode: Some(mode.as_str().to_string()),
            },
        )?;
        Ok(())
    }

    /// Purpose: The two-mode spelling of `set_mode`, kept so a caller that only knows
    /// on/off keeps one meaning: `true` is `yolo`, never `god`.
    ///
    /// Serves: an older client, and any in-tree caller that only turns prompts on or off.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server`'s legacy `auto_approve` field.
    /// Down: `Kernel::set_mode`.
    /// Verify: `cargo test -p loong-kernel turn::tests::opting_out_of_prompts_allows_the_action_and_says_so_in_the_log`.
    pub fn set_auto_approve(&mut self, on: bool) -> Result<(), KernelError> {
        self.set_mode(if on {
            PermissionMode::Yolo
        } else {
            PermissionMode::Ask
        })
    }

    /// Purpose: The mode the next decision will use.
    ///
    /// Serves: a status surface that must show the session's mode, and the dispatch
    /// arm that reads it.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Kernel::dispatch`, `Server`'s `permissions.set` answer.
    /// Down: `Kernel::set_mode` is the only setter.
    /// Verify: `cargo test -p loong-kernel turn::tests::god_mode_allows_an_irreversible_action_and_says_so`.
    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    /// Purpose: Whether an `ask` ruling is being treated as an allow at all.
    /// Contract: `self.mode().skips_prompts()`, for a caller that only knows on/off.
    /// Serves: an older client reading `permissions.set`'s answer.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server`'s `permissions.set` answer.
    /// Down: `Kernel::mode`.
    /// Verify: `cargo test -p loong-kernel turn::tests::opting_out_of_prompts_allows_the_action_and_says_so_in_the_log`.
    pub fn auto_approve(&self) -> bool {
        self.mode.skips_prompts()
    }

    /// Purpose: Hand out the slot a control channel writes a permissions request into.
    /// Serves: `Server::with_permissions`, whose reader thread receives the surface's
    /// `/yolo` while a turn owns the connection.
    /// Design: `docs/design/kernel-loop.md` §5; `docs/design/flows/tool-approval.md`.
    /// Up: `Server::with_permissions` and the server's `session.new` handler.
    /// Down: `Kernel::permissions_request`, read by `apply_requested_permissions`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_permissions_request_is_applied_at_the_next_decision`.
    pub fn permissions_requestor(&self) -> PermissionRequestSlot {
        std::sync::Arc::clone(&self.permissions_request)
    }

    /// Purpose: Adopt a process-owned permissions request slot, so `/new` does not leave the
    /// session with an unreachable one.
    /// Serves: a server that owns one control channel for every kernel it installs.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server::with_permissions` and the server's `session.new` handler.
    /// Down: `Kernel::permissions_request`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_permissions_request_is_applied_at_the_next_decision`.
    pub fn use_permissions_requester(&mut self, slot: PermissionRequestSlot) {
        self.permissions_request = slot;
    }

    /// Purpose: Apply a permissions request that arrived from outside the turn, at the next
    /// boundary where no work is half-done.
    /// Serves: `/yolo` reaching a running turn instead of waiting for it to end.
    /// Design: `docs/design/kernel-loop.md` §5; `docs/design/flows/tool-approval.md`.
    /// Up: `Kernel::run_inner`, `Kernel::dispatch` and `Server::dispatch`.
    /// Down: `Kernel::set_auto_approve`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_permissions_request_is_applied_at_the_next_decision`.
    pub fn apply_requested_permissions(&mut self) -> Result<(), KernelError> {
        let asked = self
            .permissions_request
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        if let Some(mode) = asked {
            self.set_mode(mode)?;
        }
        Ok(())
    }

    /// Purpose: Hand out the slot a control channel writes a message for the running turn into.
    /// Serves: `Server::with_permissions`, whose reader thread receives the surface's steer
    /// while a turn owns the connection.
    /// Design: `docs/design/kernel-loop.md` §5; `docs/design/sessions-lineage.md` §5.
    /// Up: `Server::with_permissions` and the server's `session.new` handler.
    /// Down: `Kernel::steer_request`, read by `apply_requested_steer`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_steer_reaches_the_model_inside_the_running_turn`.
    pub fn steer_requestor(&self) -> SteerQueue {
        std::sync::Arc::clone(&self.steer_request)
    }

    /// Purpose: Adopt a process-owned steer queue, so `/new` does not leave the session
    /// with an unreachable one.
    /// Serves: a server that owns one control channel for every kernel it installs.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server::with_permissions` and the server's `session.new` handler.
    /// Down: `Kernel::steer_request`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_steer_reaches_the_model_inside_the_running_turn`.
    pub fn use_steer_requester(&mut self, slot: SteerQueue) {
        self.steer_request = slot;
    }

    /// Purpose: Deliver every message handed to the turn since the last boundary, as a user
    /// message the model will see on its next call.
    /// Serves: steering — the person's correction arriving inside the turn instead of after it.
    /// Design: `docs/design/kernel-loop.md` §5; `docs/design/sessions-lineage.md` §5.
    /// Up: `Kernel::run_inner` at the step boundary, and `Kernel::submit_with` before the
    /// new prompt; deliberately **not** from `Kernel::dispatch`, where a user message would
    /// land between an assistant's calls and their results.
    /// Down: `Kernel::fire_hooks` (`user_prompt_submit`), `Kernel::record_user` and
    /// `Kernel::record_assistant` for a text a hook refuses.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_steer_reaches_the_model_inside_the_running_turn`.
    pub fn apply_requested_steer(&mut self, events: &mut Vec<u64>) -> Result<(), KernelError> {
        let said: Vec<String> = match self.steer_request.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            // A poisoned slot is a panic on the writer's side, not a reason to lose the
            // turn: the queue is empty as far as this turn is concerned.
            Err(_) => Vec::new(),
        };
        for text in said {
            // A steer is a prompt submission, so the gate that screens prompts screens it
            // too: one key must not be a way around a hook. "Ask" has no answerer here and
            // fails closed, as it does for a submitted prompt (ADR-0007).
            let report = self.fire_hooks(
                HookEvent::UserPromptSubmit,
                json!({"text": text, "profile": self.config.profile}),
                events,
            )?;
            if report.tightening() {
                let note = format!("steer refused by hook: {}", report.reason());
                events.push(self.record_assistant(Some(&note), &[])?);
                continue;
            }
            events.push(self.record_user(&text)?);
        }
        // An agent's message travels the same boundary as a person's steer, and only
        // that: it can never land inside a tool call (ADR-0025 §6).
        self.drain_agent_inbox(events)?;
        Ok(())
    }

    /// The flag a signal handler sets to stop the running turn. Handing it out is how the
    /// server lets a person interrupt without a protocol message: the process is ours, and
    /// Ctrl-C already means "stop what you are doing".
    ///
    /// Purpose: Hand out the stop flag so a process-wide signal handler can set it.
    /// Serves: Ctrl-C stopping the turn without a protocol message or a second
    /// thread inside the kernel.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server::catch_interrupts`.
    /// Down: `Kernel::interrupted`, `std::sync::atomic::AtomicBool`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_stops_at_the_next_boundary_and_the_log_says_who_stopped_it`.
    pub fn interruptor(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.interrupted)
    }

    /// Use a flag someone else made. The server needs this: a signal handler can only
    /// reach a value that lives for the process, so the process owns it and the kernel
    /// borrows it.
    ///
    /// Purpose: Adopt a process-owned stop flag, so `/new` does not leave the session
    /// with an unreachable one.
    /// Serves: a server that owns one interrupt flag for every kernel it installs.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Server::catch_interrupts` and the server's `session.new` handler.
    /// Down: `Kernel::interrupted`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_stops_at_the_next_boundary_and_the_log_says_who_stopped_it`.
    pub fn use_interruptor(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.interrupted = flag;
    }

    /// Purpose: Whether a stop has been asked for.
    ///
    /// Serves: the loop's only interruption check, at a step boundary.
    /// Design: `docs/design/kernel-loop.md` §5.
    /// Up: `Kernel::run_inner` reads it once per step.
    /// Down: `Kernel.interrupted`, set through `Kernel::interruptor` or
    /// `Kernel::use_interruptor`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_stops_at_the_next_boundary_and_the_log_says_who_stopped_it`.
    pub(super) fn interrupted(&self) -> bool {
        self.interrupted.load(std::sync::atomic::Ordering::SeqCst)
    }
}

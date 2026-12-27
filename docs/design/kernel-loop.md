# Kernel loop: one turn

- **Up:** [design/README.md](README.md) · [04 System overview](../04-system-overview.md)
- **Authority:** [ADR-0004](../decisions/0004-microkernel-extension-model.md) · [ADR-0006](../decisions/0006-context-engine.md) · [ADR-0019](../decisions/0019-mid-turn-permissions.md) · [ADR-0022](../decisions/0022-god-mode-refuses-two-shapes.md)
- **Code:** `crates/kernel/src/turn.rs`, `crates/kernel/src/turn/loop.rs`, `crates/kernel/src/turn/model.rs`
- **Verify:** `cargo test -p loong-kernel` · `./scripts/check.sh`

A **turn** is one `Kernel::submit_with` call. It records the user's message, asks
the model for a completion, runs the tools the model asks for, feeds their output
back, and repeats. It ends when the model answers without a tool call, when a tool
call needs a human decision, when the person stops it, or when the step budget is
spent. Every step and every tool call is an event ([ADR-0003](../decisions/0003-jsonl-truth-sqlite-index.md)).
The ledger is the accounting path for everything the loop records, except the §4 nudge
([ADR-0006](../decisions/0006-context-engine.md)).

## 1. What a turn takes in, and what it leaves behind

`Kernel::submit_with` (`crates/kernel/src/turn/loop.rs`) takes the text the person
typed and an `on_delta` callback. `Kernel::submit` is the same path without the
callback.

| Input | Where it comes from |
|---|---|
| The prompt | Either plain text, or `/name args` expanded by `SkillSet::invoke`; an MCP prompt with no local body is fetched by `Kernel::fetch_mcp_prompt`. |
| Conversation | `Kernel.messages`: the system prompt seated once by `Kernel::seat_system_prompt`, the instruction files seated by `Kernel::seat_instructions`, then the history rebuilt by `Kernel::replay_history`. |
| Limits | `KernelConfig` (`max_steps`, budget, compaction thresholds), narrowed when the kernel is built. |
| Capabilities | `Kernel.tools` (`Registry`), `Kernel.pdp`, `Kernel.models` + `Kernel.router`, `Kernel.hooks`, `Kernel.skills`. |
| Preview stream | `on_delta`; the provider calls it, and it changes no record. |

| Output | Meaning |
|---|---|
| `TurnOutcome.events` | The sequence numbers this turn appended, in order. |
| `TurnOutcome.steps` | Model completions taken. On a stop it is the number *finished*, so an interrupt before the first call reports 0. |
| `TurnOutcome.final_text` | The assistant's answer, the step-limit note, or `None`. |
| `TurnOutcome.pending_approval` | The call parked for a human decision, if any. |
| `TurnOutcome.refused` | Why a hook or an unresolvable command refused the turn before any model call. |
| `TurnOutcome.interrupted` | Whether the stop flag ended the turn. |
| Side effects | Events in the JSONL log and its derived index; ledger entries and `Kernel.messages`; whatever a tool did to the workspace; `on_delta` previews. |

## 2. The step loop

`Kernel::run` is a thin wrapper: it marks the foreground busy on the context
engine (`ContextEngine::set_foreground_busy`), calls `Kernel::run_inner`, and
clears the flag on every return path. `Kernel::run_inner` is the loop itself.

One iteration is **one model completion**. The loop runs in **segments**: a
segment spends up to `max_steps` completions, and a segment that achieved
something (`Kernel::progress_marker`, the count of successful tool results)
renews the budget instead of returning "reply to continue". A segment with no
progress ends the turn, so a spinner still stops, and `max_continuations`
(default 3, `0` = old behaviour) caps renewals. `Kernel.segment_start` moves at
each renewal, so an approval resume still spends what the turn has left:

1. **Stop check.** If `Kernel::interrupted` is set, append `turn.interrupted` and
   return at once. The check is at the step boundary, not inside a tool, so a tool
   that has begun finishes.
2. **Stall check.** `Kernel::stall_reason` reports three patterns — the same call
   three times in a row, five failed tool results in a row, or five distinct
   throwaway files written under a temp directory. When it fires the loop appends
   one assistant note and returns; §4 owns the rule.
3. **Context preparation.** `Kernel::refresh_memory` refreshes the layered
   memory's deterministic layers; `Kernel::age_tool_outputs` clears stale tool
   output, and `Kernel::compact_if_needed` runs the ladder in
   [flows/context-compaction.md](flows/context-compaction.md) §2 — clear, stub,
   merge, and drop only with the engine off. A pass that changed something
   appends `compaction.applied` and reseats the map. Without a pass the map and
   the task card are seated once per turn, before the first request: they sit
   before the conversation, so moving them would invalidate the provider's cache.
4. **Request.** `CompletionRequest { messages: self.messages.clone(), tools:
   self.tool_specs() }`. `Kernel::tool_specs` adds `recall` only when a memory backs it,
   and the four roster verbs only when a roster exists ([multi-agent.md](multi-agent.md) §3).
5. **Route.** `Router::select` receives `Facts { context_tokens:
   self.ledger.total_tokens(), step }`. A rule may choose a model; a name this
   session does not have falls back to `selected_model`. A change appends
   `model.selected` through `Kernel::record_model_selected`.
6. **Model call.** `Kernel::complete_with_ladder` calls
   `Model::complete_streaming(&request, on_delta)`. A size refusal retries inside
   the turn — a forced pass at half the context, then the minimal request, then an
   honest stop with `context.degraded`; a hiccup (a 5xx, a dropped socket) is
   retried as-is; a refusal becomes `KernelError::Model`. All three are
   [model-faults.md](model-faults.md). On success `Kernel::record_cost` appends
   `cost.recorded`; [cost-accounting.md](cost-accounting.md) owns the prices.
7. **No tool calls.** If stripping the `<memory>` block leaves the text empty, the loop
   nudges once and never records that reply; a second empty reply fails with
   `ModelError::Protocol` (the HTTP 400 `"must not be empty"` guard). Otherwise one prose nudge (§4), then `record_assistant` records `message.appended`.
8. **Tool calls.** The loop records the assistant message once, then calls
   `Kernel::dispatch` for each call in order. A dispatch that parks the turn returns
   `Dispatch::Pending`; the remaining calls get a `tool.call` and a `tool.result` saying
   they did not run — a provider requires one result per call, and a resume needs the
   call to place that result. `spawn`, `collect`, `message` and `finish` are answered by
   the kernel before the registry lookup, beside `recall`, because they act on
   sessions rather than through a `Tool`. Each writes `tool.call` then `tool.result`;

If a segment runs out and the turn may not (or cannot usefully) renew, it
appends one assistant `message.appended` with a "stopped after N steps" note and
returns with `steps = steps_taken`. That is the step-limit ending, not a stop.

## 3. Where the four writes happen

| Write | Code | What it does |
|---|---|---|
| **Model call** | `Kernel::run_inner` → `Model::complete_streaming` | Sends `Kernel.messages` plus the tool specs. Streaming deltas are a preview: they are not logged, not ledgered, and do not change the outcome. |
| **Tool call** | `Kernel::dispatch` → `Pdp::decide` → `Kernel::execute` | The PDP returns allow / ask / deny plus the rule. `Kernel::execute` is the PEP: it builds an `ExecContext` from `Kernel.config.cwd` and `Kernel.confinement`, then calls the `Tool` in `Kernel.tools`. |
| **Ledger append** | `Kernel::record_user`, `Kernel::record_assistant`, `Kernel::record_tool_result` | Each adds a `Ledger` entry *and* pushes the matching `ChatMessage`. That lockstep is what makes `Kernel.messages` the ledger's view — with the one exception in §4. The system prompt, the instruction files and the L4 map are seated the same way by `Kernel::seat_system_prompt`, `Kernel::seat_instructions` and `Kernel::seat_map`. `Kernel::compact_if_needed` is the only code that drops messages or clears tool output; the leading system blocks are pinned, and the map is replaced in place. |
| **Event append** | `Kernel::append` | Writes to `SessionLog`, mirrors the event into the derived `Index` (a failure marks `index_stale` rather than failing the turn), and calls the live `event_sink`. Every event the loop emits goes through it. |

Inside one registry tool call the events normally run: `tool.call`, any
`hook.fired` from a `pre_tool` hook, `policy.decided`, then `tool.result` and any
`post_tool` `hook.fired`. The PDP decides before `tool.call`; hooks can tighten a
verdict but never widen one (`tighten` in `turn/hooks.rs`), so `policy.decided` records
the stricter of the two. An ask fires the `permission_requested` hooks and then writes
`approval.requested` in place of the result. A `/yolo` or `/god` ask records the
relaxation as a second `policy.decided` before it executes; it does not write a second
`tool.call`, because one call is one event and a repeat would hand a resumed session
two calls with one id, which strict providers reject.

## 4. The step budget and the nudge

A step is a model completion, not a tool call: read, edit, run, fix is four steps.
`DEFAULT_MAX_STEPS` is 100. `KernelConfig.max_steps` is capped by the
configuration's `max_steps` with a plain `min` when the kernel is built, and
`steps_or_unlimited` maps a configured `0` to `usize::MAX`, meaning no limit. The
budget belongs to the **turn**: `Kernel.steps_taken` is reset by a new `submit`,
not by an approval resume, so a turn that asks twice still spends one budget. The
step limit is a guard against a model that spins; it is not the cost limit —
compaction and the token budget are.

**Renewal.** A productive segment (any successful tool result) gets another
segment, up to `max_continuations`; `Kernel.renewals` is reported in the stop
note ("renewed the step budget N time(s)"), so the person can tell a spent budget
from a cap. Renewal cannot mask a spin: the stall guard is checked at each step
and a segment that produced no successful tool result does not renew.

A clearing pass can loop without repeating a call: it frees a little, the next
step refills it, and the pass fires again. `Kernel.compaction_steps` records the
step and the tokens each pass freed; three passes inside a five-step window **that
each freed under 5% or left the context over its ceiling** end the turn with a
*compaction thrash* note instead of paying for the same clear-then-refill again. A pass
that frees real room is ordinary aging, even three times in a row. The note names
`budget_tokens`, not `keep_newest_tokens`, which cannot help — a larger window keeps more
verbatim and frees less. With the stub rung in place the stop should be rare.

The leading `System` messages — the operator's prompt, the instruction files and
the L4 map — are not exchanges. `Kernel::drop_oldest_exchange` skips every one of
them before it looks for a user turn, so compaction removes history and never the
prompt or its instructions.

The **nudge** exists because a model sometimes answers with a file pasted into
chat, or with a tool call printed as text. In the no-tool-call branch, before
accepting the answer:

- `leaked_tool_call` recognises a printed call and names the tool. `run_inner`
  drops a name that already ran this turn (`ran`): quoting a call you made is a
  summary, not a missed action.
- `looks_like_pasted_file` recognises a fenced whole file. `run_inner` only asks
  it when `ran.is_empty()`: after real work, code quotes are safe.

If either fires, once per turn, the loop pushes a `ChatMessage::User` correction
into `Kernel.messages` and continues. The correction is not a `message.appended`
event (the person did not say it) and adds no ledger entry. It consumes a step,
and a second offence is accepted rather than argued with. Because the correction
is in `Kernel.messages` but not the ledger, the next request carries it while
`ledger.total_tokens()` does not count it: compaction can undercount the prompt
by that message.

## 5. Interruption, approval and resume

**Interruption.** `Kernel.interrupted` is an `AtomicBool`. `Kernel::interruptor` hands it
to the server's signal handler; `Kernel::use_interruptor` lets the server adopt a
process-wide flag again after `/new`. The loop reads it only at a step boundary. `Kernel::submit_with` clears it at the start of every new turn: a stop
asked once belongs to that turn. `Kernel::respond_to_approval` deliberately does *not*
clear it, because an approval resumes the same turn, so a stop asked while the
question was open still stands. A stop appends `turn.interrupted` and returns no answer.

**Approval.** A `Verdict::Ask` parks the call instead of blocking: `dispatch`
appends `approval.requested` with an id (`appr-N`) and returns `Dispatch::Pending`;
`run_inner` stores the `PendingCall` in `self.pending` and puts it in
`TurnOutcome.pending_approval`. The surface asks the human.
`Kernel::respond_to_approval` checks the id, appends `approval.decided`, fires the
`permission_decided` hooks, and then either runs the call and records `tool.result`
(plus the `post_tool` hooks) or records a failed result saying the user denied it.
It then calls `Kernel::run` again with the caller's delta sink
(`respond_to_approval_with`), so the surface that answered watches the rest of the turn.
An id mismatch, or an answer with nothing pending, is
`KernelError::OutOfOrder`. An id is unique in the **log**, not just in the
process: `Kernel::build` seeds `Kernel.approvals` from the index's count of
`approval.requested`, so a resumed session continues at `appr-10` instead of
issuing a second `appr-1`. The resume keeps the turn's `steps_taken` and stall
state, and it does not reseat the L4 map: `Kernel.map_seated` is already true, so
the request starts from the bytes the parked one ended with and the provider's
cache still matches.

**`/yolo` and `/god`.** `Kernel::set_mode` records `permissions.relaxed` and flips `Kernel.mode`.
Under `/yolo` the ask arm executes instead of parking — except an `Irreversible` ruling, which keeps
asking (ADR-0020). Under `/god` that class is allowed too, minus two shapes it denies instead: a
deletion leaving the workspace, and secret egress (`god_refusal`;
[tool-approval.md](flows/tool-approval.md) §3). `Verdict::Deny` is untouched and the sandbox still
applies.

A `/yolo` typed **while the turn is running** arrives through the surface's private
control channel and waits in `Kernel.permissions_request`; `Kernel::apply_requested_permissions`
takes it at the top of every step and at the start of `dispatch`, before `Pdp::decide`, and
the turn remains the only writer of `permissions.relaxed`. A steer waits in
`Kernel.steer_request` and is taken in `run_inner` only, at the step boundary after the
interrupt flag and the stall guard — a stop wins, and any earlier point splits an
assistant's calls from their results; `Kernel::submit_with` drains it first for a steer
that missed its turn ([ADR-0023](../decisions/0023-steer-rides-the-control-channel.md), [spec](../superpowers/specs/2026-11-26-steer-design.md)).

**Session resume is not approval resume.** `Kernel::open` rebuilds the conversation with
`Kernel::replay_history`, so the next turn sees the history it had. The parked `PendingCall` lives
only in memory (`Kernel.pending`), so a restarted process does not resume an unanswered approval;
the person starts a new turn. **A child agent never parks**: it has no human, so an ask
is refused, `policy.decided { verdict: deny, rule: "no-human" }` is recorded, and its
turn continues ([multi-agent.md](multi-agent.md) §5). The end-to-end flow is
[turn-lifecycle.md](flows/turn-lifecycle.md) (this document owns the loop, not the whole
lifecycle).

## 6. How a turn ends

| Ending | What the log shows | `TurnOutcome` |
|---|---|---|
| **Answered** | The final assistant `message.appended` | `final_text`, `steps` = the step that answered |
| **Asked** | `approval.requested`, plus `tool.result` "not run" for the rest of that assistant message | `pending_approval`, no `final_text` |
| **Stopped** | `turn.interrupted` | `interrupted: true`, no `final_text`, `steps` = calls already finished |
| **Stalled** | An assistant `message.appended` with the stall-guard note | `final_text` = the note, `steps` = the calls already taken |
| **Compaction thrash** | An assistant `message.appended` with the thrash note, after three `compaction.applied` events inside five steps | `final_text` = the note, `steps` = the calls already taken |
| **Step limit** | An assistant `message.appended` with the limit note | `final_text` = the note, `steps` = `steps_taken` |
| **Capped by a roster limit** | The same note, and the artifact records `stopped_by` | `final_text` = the note, and `stopped_by` names the cap — a turn stopped by a cap never reads like one that concluded |
| **Refused before the loop** | `skill.invoked` with an `error`, or a tightening `hook.fired` from `user_prompt_submit` | `refused`, `steps` = 0 |
| **Error** | The events written before the failure are still in the log | `Err(KernelError)`: `Model`, `Log`, `Encode`, or `OutOfOrder` |

A tool that fails is not a failed turn: its `tool.result` has `ok: false`, the model reads the
error, and the loop continues. A policy `Deny` is the same shape. `Kernel::append` treats an index
write failure as a stale index, not as a lost event. What ends a turn with an error is the model
transport, a log write, an encoding failure, or a caller using the API out of order.

## 7. One turn, in sequence

The end-to-end sequence is [flows/turn-lifecycle.md](flows/turn-lifecycle.md); §5 keeps the approval-resume conditions.

## 8. Where to read next

- [ADR-0004](../decisions/0004-microkernel-extension-model.md) — why the loop is
  fixed and the edges are not.
- [ADR-0006](../decisions/0006-context-engine.md) — why the ledger, not the
  messages, is the write path to the model.
- [model-faults.md](model-faults.md) — a failed model call, and which ones are retried.
- [04 System overview](../04-system-overview.md) §3 — the four kernel-owned things.
- `crates/kernel/src/turn/tests.rs` — the behaviour pinned here; run
  `cargo test -p loong-kernel`.

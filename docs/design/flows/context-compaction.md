# Flow: context compaction

- **Up:** [context-ledger.md](../context-ledger.md)
- **Authority:** [ADR-0006](../../decisions/0006-context-engine.md) · [ADR-0017](../../decisions/0017-layered-context.md) · [ADR-0024](../../decisions/0024-memory-always-on.md)
- **Code:** `crates/kernel/src/turn/compaction.rs`, `crates/kernel/src/context_engine.rs`, `crates/context/src/`
- **Verify:** `cargo test -p loong-kernel -p loong-context` · `./scripts/check.sh`

`Kernel::compact_if_needed` — the restructure step — is the one path that takes
content out of the model's context. This page keeps the sequence and the event at each hop; the ledger's
categories, budgets and eviction are owned by [context-ledger.md](../context-ledger.md),
and the layered store by `crates/context/src/`.

## 1. Trigger

At every step boundary, after `refresh_memory` and `age_tool_outputs`, `compact_if_needed` compares
`ledger.total_tokens()` with `Kernel::restructure_trigger()`. Both endpoints are
percentages of the *space*: `Kernel::space()` is the model window and an org
`budget_tokens` taken one against the other, whichever is smaller (a window minus
`reserved_context_size`, where a reserve larger than half a window is capped at
half). The trigger is `space × restructure_trigger_percent` (default 95) and the
target it drives to is `space × restructure_target_percent` (default 10). Taking the
smaller of window and budget at both ends is what keeps a 3,000-token budget from
being restructured to 10% of a 128,000-token window. `compact_at_percent` (80) now
belongs to the engine-off path only.
At or under the ceiling it returns without an event. Otherwise the newest window
kept verbatim is `keep = keep_newest_tokens.min(ceiling / 2).min(room / 2)`
(20,000 tokens by default), where `room = ceiling − (total − tool_output_tokens())`
is what the ceiling leaves above the history that cannot be cleared: the prompt,
the assistant messages and the arguments of its tool calls. With no window there is
no ceiling, so the ladder never runs and the CLI says so at startup.

The third term is what keeps a long session working. A window fixed at 20,000
tokens is a wish, not a right: once the running history alone is most of the
ceiling, that window puts the *floor* of clearing above the ceiling, so each pass
clears a sliver, lands over, and the thrash guard stops the turn — and a fresh turn
starts from the same context, so it stops again three passes later. Fitting the
window to the room removes the cause. A session at 67,000 tokens of history under
an 80,000 ceiling leaves 13,000 of room; halved, that is a 6,500-token window with
about three steps of headroom per pass. When `room` is zero the clearing pass is not
made at all: no window can get under the ceiling, so clearing would rewrite the
middle of the conversation, cost a full cache miss and still land over it. The
ladder then goes to R1 (§2), which can still lift whole completed turns; only when
that cannot free anything either is the lever a larger `budget_tokens` or a new
session.

**Aging runs before that, on its own line.** `age_tool_outputs` fires whenever the
uncleared `tool:` entries pass `keep_newest_tokens`, ceiling or not. The line that
**triggers** a pass and the line it **settles to** are different numbers, and the
gap is the point: the trigger is `keep_newest_tokens`, the pass clears down to half
of it, and `compaction.applied.kept_tokens` records the half. Settling at the
trigger line leaves no headroom — the next tool result crosses it again, so one pass
runs per read. That costs far more than the tokens it frees, because a pass rewrites
tool messages *in the middle of* the conversation and a provider's prefix cache is a
byte-for-byte match: every request after that point pays full price for the whole
history again. A recorded session showed the shape — eight passes, most clearing one
or two outputs, each followed by a request that matched only the system prompt.

The gap has a floor: a pass never leaves less than the newest entry, which it must
keep verbatim, so headroom is `keep_newest_tokens` minus that entry. When one output
is a large fraction of the window — 10k against the 20k default is fine, 2.4k against
a 3k window is not — the gap nearly vanishes and aging still fires per read. The
lever there is raising `keep_newest_tokens`, not clearing the newest output.

## 2. The ladder: clear, lift, merge, and drop only without the engine

Trigger and target are percentages of the *space*, not a quarter of the window: the
restructure fires at `space × restructure_trigger_percent` (default 95) and drives
the context to `space × restructure_target_percent` (default 10), where
`Kernel::space()` is the window and an org `budget_tokens` taken one against the
other, whichever is smaller. Taking the smaller at *both* ends is what stops a
3,000-token budget from being restructured to 10% of a 128,000-token window. The
rungs are named R0–R3 so they are not mistaken for the memory layers L1–L4.

**R0 — clear.** `Ledger::clear_tool_outputs(keep, marker)` replaces stale tool
bodies with the re-run marker (the criteria and `Entry.cleared` are
context-ledger §4). Clearing is free and deterministic, so it always goes first.

**R1 — lift.** With the engine on and the context still over the target,
`lift_oldest_turn` replaces the oldest completed whole turn with **the summary
line that turn wrote when it ended** (`[s118] 2026-12-01 修 config 层叠 — …;
recall s118`). The line already exists in the sidecar, so lifting generates
nothing: it moves a pointer one level up. `keep_verbatim_turns` (default 3) says
how many completed turns stay verbatim *at first* — it is where the lift starts,
not a wall. When the ladder would otherwise stop above the target with turns
still liftable, the pass lowers that window one turn at a time, down to zero
completed turns: the pinned layer plus the turn being answered, which is the
design's minimum request. Each step lifts one turn, so the pass gives back only
what the target needs, and every lifted turn keeps its address. Stopping at the
configured window instead is what left a real session at four fifths of its
ceiling for the rest of its life. A turn still in flight is never lifted —
it has no summary yet, and squeezing it is what produced the 80-compaction thrash
the design started from. A stub that was left while its turn had
no summary yet (a skeleton summary, or a resumed session summing up its past) is
upgraded in place by `backfill_ridges` at the next turn end: same ledger id, same
position, better text. A stub spanning several turns is left alone — one turn's
line cannot stand for a segment that stands for more than one.

**R2 — merge.** `merge_oldest_pair` folds the two oldest adjacent segments into
one, re-reading the title off the rendered line first so repeated merges do not
stack `（并段）` markers. One pair at a time, not all at once: merging everything
in one step collapses the whole history into a single line, and then neither
`heat` nor a partial forget has anything to work with. Merging concatenates; it
never re-summarises, so it adds no new assertion and the "no chained summaries"
rule (ADR-0017 §2) still holds.

**R3 — forget, engine on.** `forget_coldest_ridge` removes the oldest segment
whose `heat` is 0, records `memory.forgotten` with its span, and leaves the
sidecar and the log untouched — the original is still one `recall seq a-b` away.
It is the only rung that takes words out of the foreground, so it also waits for
the stubs' total to cover the remaining overshoot: shredding the address layer to
save 40 tokens still leaves the context over target, and the honest answer for
"over target with nothing left" is a minimal request plus `memory.degraded`, not a
silent loss of every pointer.
`heat` counts recalls per restructure cycle and decides **deletion order only**:
a hot segment survives longer, it is never moved. Moving a line would invalidate
every prefix behind it.

**Drop — engine off only.** `may_drop = self.context_engine.is_none()`. With it
off, `drop_oldest_exchange` removes the oldest exchange and `Ledger::forget`s its
entries while still over the ceiling; a single long turn returns 0 and stops.
With it on, nothing is dropped before R3, and R3 drops a summary line, never an
original message.

**Pinned residents** are never selected by any rung: the L4 map and the task
card. The card exists precisely because a constraint does not survive a digest —
it is intent, not a fact that can be recomputed. Its overflow rule (drop
completed detail, then verification, then fold constraints, never the goal) is
context-ledger §4.

**When the provider still refuses** (`ModelError::is_context_overflow`),
`Kernel::complete_with_ladder` retries inside the same turn: rung 1 forces a
compaction at half the context, rung 2 sheds to the minimal request — with the
engine on that *lifts* the older exchanges rather than dropping them, so the
promise holds even here. If the smallest request is refused too, the turn ends in
words the person can act on and a `context.degraded` event — never as an `Err`.
Only a size error takes this path; a 500 or a bad key is reported.

## 3. The engine's digests and map

`refresh_memory` does the deterministic `Store::sync`, `Store::digest_pending` and
`Store::digest_domains`; `seat_map` replaces the L4 map in place (`Ledger::replace`,
no event) once per turn and after a clearing pass. Turn summaries (`level = 1`) are
written by the kernel at turn end, not here: the chat model writes the structured
body in a `<memory>` block that `record_assistant` strips, and the kernel fills
`files`/`commands`/`tests` from the turn's own events. The engine never calls a
model any more — the separate summariser and its idle-window budget are gone
(ADR-0024). With the engine on the original stays reachable through the derived
store and `recall`. The store methods are `crates/context/src/`; the engine-on
rule is [context-ledger.md](../context-ledger.md) §4; the L4 map is §6.

## 4. The event, or no event

`Kernel::append` writes `compaction.applied` only when a body was cleared, a
message was lifted, merged or forgotten, or one was dropped. It carries `tokens_before`,
`tokens_after`, `kept_tokens`, `cleared_tool_outputs`, `dropped_messages` and
`summary`; the ladder's work lives there too (`restructured 2900 -> 780 tokens
towards 200: cleared 3 tool output(s), lifted 5 turn(s), merged 1 stub pair(s)`),
because a lift is not a drop and `dropped_messages` must keep meaning "lost". A restructure
that reaches its target additionally writes `memory.restructured` with
`from_percent`, `to_percent`, which rungs ran, and how many turns were lifted,
segments merged and segments forgotten. A single long turn with nothing stale can
stay over budget without an event.

Lifting the oldest completed turns cannot leave the context over its ceiling, but
it *can* leave it above the target: the turn in flight is untouchable. That case
reports `memory.degraded` naming the in-flight turn's size, and the next request
after that turn ends runs the ladder again — it does not retry inside the same
request. "A restructure freed nothing" is a fact to report, not an action to
repeat three times; the older five-step thrash stop was exactly that repetition.

## 5. What is reversible

Clearing is recoverable from the log's `tool.result` (re-run, or `recall` with
the engine on); a lifted turn is recovered from the summary line's own
`recall seq a-b` or `expand`; a forgotten segment is looked up the same way, one
step further from the answer; a dropped exchange is not restored by reopening,
because `replay_compaction` reproduces the recorded drop. Stubs are derived rather
than recorded, so a resumed session rebuilds them at its next pass — from a log
that still holds every original. Pinned entries are never cleared.
The full reversibility table is context-ledger §7.

## 6. One compaction, in a flowchart

```mermaid
flowchart TD
    A["step boundary: refresh_memory, then compact_if_needed"] --> B{"total_tokens > restructure_trigger()?"}
    B -- no --> Z["nothing happens"]
    B -- yes --> T["target = restructure_target()"]
    T --> C["R0 clear_tool_outputs: free, always first"]
    C --> L{"still over target?"}
    L -- no --> MET["rung: target_met"]
    L -- yes --> R1{"a completed turn outside keep_verbatim_turns?"}
    R1 -- yes --> LIFT["R1 lift_oldest_turn: swap it for the line it already wrote"]
    LIFT --> L
    R1 -- no --> DF{"is the verbatim window above zero completed turns?"}
    DF -- yes --> LOWER["lower it by one turn: R1 may go down to<br/>the pinned layer plus the turn being answered"]
    LOWER --> L
    DF -- no --> R2{"two adjacent segments?"}
    R2 -- yes --> MERGE["R2 merge_oldest_pair: one pair, no model"]
    MERGE --> L
    R2 -- no --> R3{"a segment with heat == 0,<br/>and the stubs cover the overshoot?"}
    R3 -- yes --> FORGET["R3 forget_coldest_ridge: memory.forgotten, log untouched"]
    FORGET --> L
    R3 -- no --> EXH["rung: exhausted — memory.degraded says why"]
    MET --> EV
    EXH --> EV
    EV["compaction.applied + memory.restructured: from/to percent,<br/>turns lifted, segments merged, segments forgotten"]
```

## 7. Where to read next

- [context-ledger.md](../context-ledger.md) §3, §4 and §7 — the budget, the phases
  and the reversibility table.
- [ADR-0006](../../decisions/0006-context-engine.md) — the ledger and compaction rules.
- [ADR-0017](../../decisions/0017-layered-context.md) — why the exchange is never
  dropped with the engine on.
- [ADR-0024](../../decisions/0024-memory-always-on.md) — why the rungs call no model
  and why the trigger is the window's 95%.
- `crates/context/src/lib.rs` — L1 atoms, L2 episodes, L3 domains and the L4 map.
- `crates/kernel/src/turn/tests.rs` —
  `compaction_clears_stale_tool_output_before_dropping_anything`,
  `old_exchanges_become_stubs_with_an_address`,
  `the_foreground_stops_growing_once_stubs_take_over`,
  `an_overflowing_request_is_compacted_and_retried_instead_of_failing`.

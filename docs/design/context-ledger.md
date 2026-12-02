# Context ledger: what the model is shown

- **Up:** [design/README.md](README.md) · [04 System overview](../04-system-overview.md)
- **Authority:** [ADR-0006](../decisions/0006-context-engine.md) · [ADR-0017](../decisions/0017-layered-context.md)
- **Code:** `crates/kernel/src/ledger.rs`, `crates/kernel/src/context_engine.rs`, `crates/kernel/src/turn/compaction.rs`, `crates/kernel/src/turn/recall.rs`, `crates/context/src/`
- **Verify:** `cargo test -p loong-kernel -p loong-context` · `./scripts/check.sh`

The **context ledger** is the kernel's account of what the model is being
shown: one `Entry` per block, each with a category, a source, a token count, a
lifetime and a pin flag. It is not a second copy of the conversation — an
`Entry` carries provenance and cost, not text; the text lives in
`Kernel.messages`. The ledger answers "why is this in my context, and what is it
costing?" from data the kernel owns.

ADR-0006 §1 calls the ledger the *only* write path to the model. In code it is
not an API the proposer calls: every function that pushes a `ChatMessage` —
`record_user`, `record_assistant`, `record_tool_result`, `seat_system_prompt`,
`seat_instructions`, `seat_map`, `seat_task_card` — adds its entry in the same
call, and replay rebuilds the same pairs from the log. §6 names the two blocks
still outside that lockstep.

## 1. Proposal → ledger → model

```mermaid
flowchart LR
    P["record_user · record_assistant · record_tool_result<br/>seat_system_prompt · seat_instructions · seat_map · seat_task_card<br/>stub_old_exchanges · lift_oldest_turn · merge_oldest_pair"]
    P --> ADD["Ledger::add(category, source, text, lifetime, pinned)"]
    ADD --> ENT["Entry: id · category · source · tokens · lifetime · pinned · cleared · seq · clues"]
    ADD --> MSG["Kernel.messages + entry_of"]
    MSG --> REQ["CompletionRequest"] --> MODEL["Model::complete_streaming"]
```

`Kernel.entry_of` is the join: a `Vec<Option<u64>>` parallel to `messages`, so a
pass can find the entry describing the message it is about to change. The lockstep
is by construction in those functions, not by a type that forbids a seventh
writer.

## 2. Entries: category, source, lifetime

| Category | Eviction priority | Written today by | Typical source |
|---|---|---|---|
| `SystemPrompt` | 0 — last to go | `seat_system_prompt` | `system` |
| `Tools` | 30 | nothing yet | — |
| `Rules` | 40 | `seat_instructions`, `seat_task_card`, pinned | `AGENTS.md`, `AGENTS.local.md`, `task-card` |
| `CognitiveMap` | 45 | `seat_map`, after the first `Ledger::add` and then `Ledger::replace` | `context-engine:L4` |
| `Memory` | 50 | nothing yet — turn summaries live in the store, not the ledger | — |
| `McpTools` | 70 | nothing yet | — |
| `Retrieval` | 80 | nothing yet — `Kernel::recall_tool` deliberately does not add one (§5) | — |
| `History` | 100 — first to go | `record_user`, `record_assistant`, `record_tool_result`, replay | `user`, `assistant`, `tool:c1` |
| `Stub` | 90 | `lift_oldest_turn`, `merge_oldest_pair` | `stub` |

Higher priority is evicted first (`Category::eviction_priority`): the order is a
property of the category, so entries with no writer still have a decided place;
`retrieval_is_evicted_before_rules` pins it.

An `Entry` also records where it came from: `seq` is the event interval it was
recorded from (`Ledger::locate`), `clues` are the words that lead back to it
(`Ledger::set_clues`). A segment needs both — an interval to recall and words to
search with. A block without a recorded interval has `seq: None`, and a segment
made from it says so instead of inventing a range.

`Lifetime` (`Turn`, `Session`, `Persistent`) is reported to `context.explain`
but no behaviour depends on it. `estimate_tokens` counts characters at four per
token; every number here is that estimate.

## 3. The budget, and what eviction would do

One request is bounded by two numbers, and the stricter wins
(`Kernel::input_ceiling`):

- **the window** — the selected model's `context_window`, minus
  `reserved_context_size` (default 16 Ki; a reserve larger than half a window is
  capped at half). The restructure fires at 95% of this and drives to 10%.
- **the budget** — `KernelConfig.budget_tokens`, stored as `Ledger::new`'s
  `budget`, an org-level cap that can only tighten the trigger. `None` means the
  window alone decides.

A model with no window and a profile with no budget leave the context unbounded,
and the CLI says so rather than leaving a silent `None`. What is
measured is `ledger.total_tokens()` — the ledger's share of the prompt about to
be sent, not the whole request (§6 names what it does not count). It is not a
cumulative spend: twenty calls in one turn are twenty measurements, not twenty
terms in a sum.

`Ledger::evict_to_budget` drops whole non-pinned entries by that priority and sets
`still_over_budget` when only pinned entries remain; no kernel path calls it —
compaction does (§4).

## 4. Restructure: clear, lift, merge, forget — and drop only without the engine

`Kernel::compact_if_needed` runs at every step boundary, after `refresh_memory`
and `age_tool_outputs`, and does nothing while `ledger.total_tokens()` is under
`Kernel::restructure_trigger()` — the window's 95%, tightened by an org
`budget_tokens`. Once it fires it drives to `Kernel::restructure_target()`, the
same window's 10%, and the currency of the ladder is **the summary the turn
already wrote** (ADR-0024). Rungs are R0–R3 to keep them distinct from the memory
layers L1–L4. The detail is
[flows/context-compaction.md](flows/context-compaction.md) §2.

**Aging, before any phase.** `Kernel::age_tool_outputs` does not wait for the
trigger. Whenever `Ledger::tool_output_tokens()` — uncleared `History` entries
whose source starts `tool:` — passes `keep_newest_tokens`, it clears the older
ones, settling at **half** the line that triggered it so the next reads have room
before it is crossed again.

**R0 — clear stale tool output.** `Ledger::clear_tool_outputs` clears unpinned,
uncleared `tool:` entries outside the newest `keep` tokens, and only when the
marker is shorter than the body. `keep` is the smallest of `keep_newest_tokens`,
half the ceiling and half the room history leaves under it (the third term and
the no-room case are in flows §1). Nothing is removed: the body becomes
`[output of … cleared to save context — re-run the command if you need it again]`
and `Entry.cleared` is set.

**R1 — lift a completed turn into its own summary line.** `lift_oldest_turn`
replaces the oldest completed whole turn with the line that turn wrote when it
ended (`[s118] 2026-12-01 修 config 层叠 — …; recall s118`), read from
`ContextEngine::turn_summary_line`. Whole is the unit: a turn starts at a user
message and ends before the next one. `keep_verbatim_turns` (default 3) is how
many completed turns stay verbatim. **A turn in flight is never lifted** — it has
no summary yet, and squeezing it produced the 80-compaction thrash this replaces.
A turn lifted mid-flight leaves a mechanical stub, which `backfill_turn_ridge`
rewrites in place at turn end (same id, same position), so the prefix changes
once rather than twice. Nothing is inferred and no model is called: the original
stays in the log, so `dropped_messages` stays 0.

**R2 — merge two adjacent segments.** `merge_oldest_pair` folds the two oldest
segments into one: the interval is the union, the clues the deduplicated union
capped at twelve words. One pair per call — merging everything collapses history
into a single line, and then neither `heat` nor a partial forget has anything left
to work with.

**R3 — forget the coldest segment.** `forget_coldest_ridge` removes the oldest
segment whose `heat` is 0 and appends `memory.forgotten` with its span. `heat`
counts `recall` hits within one cycle and orders deletion **only**: a hot segment
survives longer, it is never moved, because moving a line invalidates every prefix
behind it. What is removed is a summary line, never an original message.

**Drop whole exchanges, only with the engine off.** `drop_oldest_exchange` drains
from after the pinned blocks up to (not including) the next user message and calls
`Ledger::forget` on their ids; a single-turn conversation returns 0 and stops. The
condition is one line, `let may_drop = self.context_engine.is_none()`, and it is
ADR-0017's promise: with the engine on an original stays reachable, so it is
lifted, not dropped. `with_the_engine_on_a_long_session_never_drops_an_exchange`
and `with_the_engine_off_compaction_still_drops_exchanges` pin each side.

**The pinned resident tier.** Three blocks are pinned and never selected by any
rung: the system prompt, the L4 map (`Category::CognitiveMap`) and the task card
(`Category::Rules`, source `task-card`). The card holds the goal and the
constraints the person stated, read by `statement_is_a_constraint`'s marker list
and never inferred; it is seated only when there is a constraint to hold, and
rewritten only when its text changes. It holds nothing volatile — "recently done"
and "the last command" changed every turn and sat before the conversation, so
rewriting them broke the provider's prefix cache to restate what the conversation
already says. At `TASK_CARD_MAX_TOKENS` (800) each constraint is capped
(`CONSTRAINT_CHARS`, 400) and the list folds into a reference — the goal is never
cut.

## 5. `recall`: the retrieval tool

`RECALL_TOOL` is the string `recall`, offered only when the engine exists;
`Kernel::recall_tool` answers it:

- `expand: <id>` returns one summary with the original events it cites.
- `seq_from`/`seq_to` read one interval of the raw record: a segment's address.
- Otherwise a `query` selects summaries first; only when none match are raw
  events searched, and only that fallback applies `entity`/`tool`. **Any** term
  may match (`Store::recall_at`), ranked by how many hit — a `title` hit is worth
  two `content` hits — then newest first. One wrong word narrows, never zeroes.
- A summary shows `evidence [seq N]: …fragment…`, the window around the match
  (`excerpt_chars`, 240 default / 800 cap), so one call reads what was said
  instead of two. `RECALL_MAX_CHARS` (4,000) is spent on whole hits; the rest are
  counted, not cut. Zero matches answer `no match for: <words>`.

Enriched summaries also carry a `别名：` line (spec §7.1: synonyms, English
terms, the words the person used). It is stored in `content` so search scans it,
and skipped by `summary_body` when the body is rendered: an index is not a
claim about what happened ([data-model.md](../context/data-model.md) §5.5).

It is read-only: `Kernel::dispatch` answers it before the registry and without a
PDP ruling, recording `tool.call`/`tool.result`. Its answer is an ordinary tool
message, so it can itself be cleared and lifted; that is what makes forgetting
reversible ([recall.md](../context/recall.md) §7).

**Append, never rewrite.** An answer is appended at the end and nothing already
there changes — not the segment asked about, not anything before it. That is what
makes "the memory I just used is the nearest one" true without a reordering pass:
position *is* recency, and moving one line invalidates every prefix behind it. A
hit also bumps its segment's `heat`, which orders R3's deletions and nothing else.
Repeated recalls leave the newest expansion in place; older ones are ordinary tool
output, which R0 turns into a marker on the next pass.

## 6. What the model is actually sent

`CompletionRequest.messages` is `self.messages.clone()`, in this order: the
pinned system prompt (skills catalogue and any bootstrap bodies in the same
entry), the L4 map when the engine has one, then the three tiers of the
conversation: the **verbatim tier** (the newest `keep_verbatim_turns` completed
turns plus the one in flight), the **summary ridge** (one line per lifted turn or
merged segment, oldest first, so position already says "older"), and the
**expansions** (`recall`/`expand` answers, appended last because they are the most
recent thing used). The restructure only moves things between tiers. The map is
its own `ChatMessage::System` rather than folded into the prompt so the operator's
text is never rewritten. `tools` is `Registry::specs` — the built-ins plus the
`skill` tool and any `mcp__<server>__<tool>` tools — plus `recall` when memory is
on.

Two blocks are outside the ledger's accounting when reading a token count:

- **Tool schemas**: sent in `CompletionRequest.tools` and counted by
  `context_explain`, but with no `Category::Tools` entry, so `total_tokens()`
  undercounts by their size.
- **The nudge correction**: pushed in with no event and no entry (`kernel-loop.md` §4).

Everything else the model sees is an entry, and the surface can read it:
`Kernel::context_explain` builds the wire `ContextExplain` with per-entry
category, source, tokens, lifetime, `pinned`, `cleared`, the per-category
totals, the message and tool counts, and the memory's own state.

## 7. What is reversible

| Action | The model's view after it | Where the original is |
|---|---|---|
| Clear a tool output (R0) | a marker naming the source, saying to re-run | the `tool.result` event, and the store `recall` searches |
| Lift a turn (R1) | one `System` line with the summary the turn wrote, plus `recall seq a-b` | the messages are in the log; one call reads them back |
| Merge two segments (R2) | one line over the union of both intervals | same |
| Forget a segment (R3) | the line is gone; the other lines and the log are untouched | the log; `recall seq a-b` still answers because it reads the interval, not the line |
| Drop an exchange (engine off) | the messages are gone and their entries forgotten | the events are in the log; `recall` is unavailable, and reopening replays the compaction |
| Refresh the map or the card | same id, category, lifetime and pin; only the token count changes | the events they were derived from |

`Ledger::replace` cannot reclassify an entry: it can change how large an entry is,
never what it is. Pinned entries are skipped by clearing, lifting and eviction. A
replayed session reproduces a compaction exactly — `replay_compaction` reads
`kept_tokens`, `cleared_tool_outputs` and `dropped_messages` from the event — so
"the log still has it" means recoverable by a person or by `recall`, not restored
to the prompt. Forgetting a segment is one step further from the answer than
recalling a lifted turn; that is the whole intended cost of it.

## 8. Where to read next

- [ADR-0006](../decisions/0006-context-engine.md) — the ledger decision and the
  compaction rules; §4's second half is revised by ADR-0017 and ADR-0024.
- [ADR-0017](../decisions/0017-layered-context.md) — layered, reversible memory,
  and why the exchange is never dropped with it on; [ADR-0024](../decisions/0024-memory-always-on.md)
  — always on, lifting instead of re-summarising, window 95%/10%.
- [06 Context engineering](../06-context-engineering.md) — the memory design's
  entry point (Chinese); per-layer detail is in [docs/context/](../context/README.md).
- `crates/kernel/src/turn/tests.rs` pins it: `old_exchanges_become_stubs_with_an_address`,
  `the_foreground_stops_growing_once_lifted_turns_take_over`,
  `the_turn_in_flight_is_never_lifted`, `restructure_never_calls_the_model`,
  `compaction_never_splits_a_tool_pair`. Flow: [context-compaction.md](flows/context-compaction.md).

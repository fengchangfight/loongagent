# Multi-agent roster — implementation plan

> **For agentic workers:** implement task by task, in order. Each task names the
> files, the contract lines to update, and the test that proves it. Test first.
> `./scripts/check.sh` must be green at the end.

**Date:** 2026-12-06 · **Spec:** [specs/2026-12-06-multi-agent-roster-design.md](../specs/2026-12-06-multi-agent-roster-design.md) · **ADR:** [0025](../../decisions/0025-multi-agent-roster.md) · **Status:** Proposed, awaiting the ADR's signature

The spec owns *what* and *why*. This plan owns *where* and *in what order*, and it
is ordered so each layer is provable before the next is wired to it: a format that
cannot be parsed cannot be validated, a roster that does not validate cannot be
materialized, no verb runs until an event exists to record it, and concurrency
lands only after the sequential path is green.

## What this plan builds, in one table

| Piece | Shape | Why this shape |
|---|---|---|
| a child | a **thread** in the same process | the kernel is synchronous and blocking, so a thread per child is the smallest thing that yields real concurrency; a subprocess would need a launcher, flag surfaces, a second config resolution, and an integration test per guarantee |
| `spawn` | returns a **handle** at once | concurrency is the point; the parent may hold several live children |
| `collect` | joins the **thread**, reads the artifact from the child's **log** | the log is already the only truth; no second result channel |
| `message` | pushes into the child's own **`SteerQueue`** | ADR-0023 already decided how a message reaches a running turn — the same slot a person's steer uses |
| panic | **`catch_unwind` per child**, reported as `stopped_by: panicked` | a thread shares the process, so this is the guarantee a subprocess would have given for free and this one must write |
| write consistency | **one write-capable child at a time** (slot) + a workspace **file lease** | the slot needs no cooperation and covers `shell`; the lease makes other processes queue too |
| approvals in a child | **refused and recorded**, never parked | a child has no human; parking turns a fan-out into a hang |
| a child's prompt | composed from its declaration at spawn | the agent learns its job, its material, its caps as numbers, and how it may end |

## Decisions this plan pins

| Question | Answer | Why |
|---|---|---|
| Where the roster lives | new crate `loong-roster`, no internal dependencies | the format is a document format, not configuration layering; the layering table stays a lattice |
| Frontmatter reader | its own strict reader, not `loong-skills`'s | that one returns `BTreeMap<String, String>` and cannot see a list, cannot reject an unknown key, and would drag `loong-tools` into a format crate |
| How a child gets a model | a `ModelFactory` the surface installs | `Box<dyn Model>` is neither `Clone` nor `Sync`, and the parent is inside its own turn when a child starts; a factory is the only way to build one by name |
| Where the lease lives | `crates/kernel/src/turn/lease.rs`, std only | `std::fs::File::try_lock` is already the primitive `loong-eventlog` uses for one writer per log; no dependency, no layering change |
| What the lease covers | the file tools; **not** `shell` | a shell write is invisible to the kernel — which is exactly why the slot is unconditional and the lease is only the second layer |
| How a child ends | `finish` tool for an explicit artifact; the kernel derives one and says so | a verb that only works if a model remembers to call it is a trap; deriving alone loses the child's own account of what is open |

## Task 1 — Documents first

The behaviour does not exist until the documents that own it say it does.

- `docs/decisions/0025-multi-agent-roster.md`: status **Proposed → Accepted** once
  the person signs. Do not write the signature yourself.
- `docs/design/kernel-loop.md` §2 and §3: the roster verbs are the second family
  answered before the registry lookup (beside `recall`); a child turn is a turn on
  another log, not a step of the parent's. §5 gains "a child never parks on an
  approval — it is refused". §6 gains the honest-stop rule.
- `docs/design/sessions-lineage.md` §3 and §4: `delegation` stops being a value with
  no writer; §4 gains the one-line distinction — `fork` is a person continuing a
  session, `delegation` is an agent created with a task.
- `docs/design/config-routing.md` §2: `agent_dirs` joins the add-only row in the
  precedence table, with the same project-layer rule `skill_dirs` has.
- `docs/design/extension-model.md` §2: one sentence pointing at the roster format as
  the second user of markdown-plus-frontmatter, and why it is not a skill.
- `docs/design/tools-permissions.md` §6: the exception list gains `spawn`, `collect`,
  `message`, `finish` — kernel-answered, refused outright when no roster exists.
- Verify: `python3 scripts/check-docs.py`.

## Task 2 — `loong-roster`: the format

- `crates/roster/Cargo.toml`: package `loong-roster`, no internal dependencies.
- `scripts/layering_rules.py`: `ALLOWED["loong-roster"] = set()` with a comment
  naming ADR-0025 (a declaration is a document, not a setting). Regenerate:
  `python3 scripts/layering_rules.py --emit-map . > docs/crate-map.md`.
- `crates/roster/src/lib.rs`: the module contract, and
  `pub struct Declaration { version, name, description, tools: Vec<String>, knowledge: Vec<PathBuf>, model: Option<String>, limits: Limits, may_message: Vec<String>, body: String }`,
  `pub struct Limits { tokens: Option<u64>, steps: Option<usize>, messages: Option<usize> }`,
  `pub struct Roster { id, declarations: Vec<Declaration>, sources: Vec<Source>, fingerprint }`,
  `pub enum Source { Workspace(PathBuf), User(PathBuf), Extra(PathBuf), Path(PathBuf), Inline, Stdin, Generated }`,
  plus `Roster::writes(&Declaration) -> bool` — the one inference isolation is derived
  from (`tools` contains a writing tool).
- `crates/roster/src/frontmatter.rs`: `split` and `parse` — the strict subset this
  format needs (scalars, inline lists `[a, b]`, quoted values), rejecting an unknown
  key by name and a duplicate key.
- `crates/roster/src/validate.rs`: `validate(&mut Roster) -> Result<(), Vec<Error>>`,
  collecting **every** error rather than the first, because a person fixing a roster
  wants the list. Rules: unknown field; missing `version`/`name`/`description`/body;
  unknown `version`; `name` not `[a-z0-9-]+`; duplicate name; `name == "main"` refused
  with the reason; empty `tools` entry; `may_message` naming an undeclared name or
  itself; an asymmetric edge; a cap of zero.
- `crates/roster/src/source.rs`: loaders for directory sources and named paths,
  `load_in` shaped like `SkillSet::load_in`, with the replacement rule (higher layer
  wins, recorded).
- Tests (in-crate, one `Purpose` line each): a good declaration parses; an unknown key
  is named in the error; a missing description is refused; `name = "main"` is refused;
  two agents with one-way edges are both named; a symmetric pair passes; a zero cap is
  refused; directory loading replaces a lower layer and says so; the fingerprint
  changes when a body changes and does not change when file order changes;
  `writes()` is true exactly when the tool list holds a writing tool.
- Verify: `cargo test -p loong-roster`.

## Task 3 — Configuration names the sources

- `crates/config/src/layer.rs`: `kind_of` gains `"agent_dirs"` in the add-only arm;
  `LayerValues` gains `agent_dirs: Vec<String>`; the project-layer guard keeps its
  rule (relative paths only, inside the workspace) beside the `skill_dirs` guard.
- `crates/config/src/lib.rs`: `Profile::agent_dirs: Vec<PathBuf>`.
- `crates/config/src/merge.rs`: the add-only arm for `agent_dirs`.
- `crates/config/src/tests.rs`: `every_known_key_declares_a_kind` gains the key; a new
  test pins that a project layer's absolute `agent_dirs` is refused for the same reason
  `skill_dirs` is, and that two layers union.
- Verify: `cargo test -p loong-config`.

## Task 4 — Schema: four events and one listing

- `crates/schema/protocol.toml`: types `RosterMaterialized` (`roster_id`, `source`,
  `fingerprint`, `agents`), `RosterAgent` (`name`, `description`, `tools`,
  `may_message`, `model`, `tokens`, `steps`, `messages`), `AgentSpawned` (`roster_id`,
  `agent`, `session_id`, `task`), `AgentMessaged` (`from`, `to`, `body_ref`),
  `AgentFinished` (`agent`, `artifact`, `stopped_by`, `derived`), `Artifact`
  (`summary`, `files`, `open_items`). Events `roster.materialized`, `agent.spawned`,
  `agent.messaged` (ignorable), `agent.finished`.
- One method `agents.list` returning `{ agents, available, reason }`.
- Regenerate: `python3 scripts/gen-schema.py`.
- Verify: `cargo test -p loong-schema && python3 scripts/gen-schema.py --check`.

## Task 5 — Kernel: the child's system prompt

Pure composition first, because it is the part a person will read and argue with.

- `crates/kernel/src/turn/agent_prompt.rs` (new; `mod` in `turn.rs`):
  `pub fn compose(decl: &Declaration, parent: &str, caps: &EffectiveLimits) -> String`
  producing the five labelled parts of spec §6 — who you are, what you do, what you
  know, what you may use, when you stop — with caps as numbers, the lease rule
  ("while you write, no other agent writes; a refusal names the holder"), and a final
  paragraph on how it may end: finish with an artifact; `open_items` is where "still
  unresolved" goes; you cannot create agents; you cannot ask a person, so a request
  that would need approval is refused.
- `crates/kernel/src/turn/agent_prompt.rs`: `pub fn catalogue(roster: &Roster) -> String`
  — one line per agent, `name — description`, which is all the parent's prompt ever
  receives.
- `crates/kernel/src/turn/build.rs` `seat_system_prompt` (line ~728): append the
  catalogue after the skills catalogue, only when a roster exists.
- Tests: every part label appears; the caps appear as the numbers handed in; the lease
  and no-human rules are present; the catalogue is one line per agent with no body; an
  empty roster changes the parent's prompt by nothing (byte-for-byte).
- Verify: `cargo test -p loong-kernel agent_prompt`.

## Task 6 — The write lease, and the slot

Consistency before concurrency: it must hold with one child, and it must be provable
without spawning anything.

- `crates/kernel/src/turn/lease.rs` (new): `pub struct WorkspaceLease` around a
  `File` for `<cwd>/.loongagent/write.lease`; `try_acquire(cwd, holder) ->
  Result<WorkspaceLease, LeaseError>` using `std::fs::File::try_lock` exactly as
  `loong-eventlog`'s `lock_writer` does; on acquire the holder's name, pid and session
  id are written into the file so a refusal can name who holds it; the lock is released
  when the `File` drops and by the OS if the process dies. `LeaseError::Held { holder }`.
- `crates/kernel/src/turn/lease.rs`: `pub fn acquire_blocking(cwd, holder, wait: Duration)
  -> Result<WorkspaceLease, LeaseError>` — the same retry loop shape as
  `lock_writer`'s `LOCK_ATTEMPTS`, with the wait bounded, because an unbounded wait is
  a hang with no message.
- `crates/kernel/src/turn.rs`: the slot is the lease held **on the child's thread**, not
  a second mechanism beside it. A write-capable child's thread takes `acquire_blocking`
  as its first act and holds the `WorkspaceLease` for as long as it may write, so
  "one writer" is the lease itself rather than a cache of who holds it. The only
  in-process part is a `slot: Arc<Mutex<()>>` guarding the attempt, so that two
  children of one session queue in spawn order instead of racing for the file, and a
  refusal names the holder the lease file recorded.
- Tests: two `try_acquire` on one cwd — the second is `Held` and names the first; a
  dropped lease is acquirable; a lease file left by a dead process is acquirable
  (the OS released it); `acquire_blocking` gives up after its wait with `Held`;
  two write-capable children never hold the lease at once (prove it with a counter
  incremented on acquire and asserted `<= 1`); a reader never touches the lease file;
  a child whose write attempt is refused produces a tool result naming the holder.
- Verify: `cargo test -p loong-kernel lease`.

## Task 7 — `spawn`, `collect`, `finish`, on threads

- `crates/kernel/src/turn.rs`: the one `Send` blocker first — `event_sink` becomes
  `Option<Box<dyn FnMut(&gen::EventEnvelope) + Send>>`. Verify with a compile-time
  assertion (`fn assert_send<T: Send>() {}; assert_send::<Kernel>();`) in a unit test,
  because this is the claim the whole task rests on and a probe proved it is the only
  field that stops it today.
- `crates/kernel/src/turn.rs`: `KernelConfig` gains `roster: Option<Roster>`;
  `Kernel` gains `model_factory: Option<ModelFactory>` with
  `pub type ModelFactory = Arc<dyn Fn(&str) -> Result<Box<dyn Model>, String> + Send + Sync>`
  and `pub fn with_model_factory(self, factory: ModelFactory) -> Self`. A child is a
  `Kernel` — built with `Kernel::create_with_models` on the child's own log and a
  narrowed config (same `cwd`, same `settings`, `budget_tokens` and `max_steps` from
  `limits`, `messages` empty, `roster: None` so it cannot spawn, its own `Ledger`).
- `crates/kernel/src/turn/build.rs`: when `config.roster` is `Some`, append
  `roster.materialized` **before** the prompt is seated, so the log's first mention of
  the roster precedes any use of it.
- `crates/kernel/src/turn/agent.rs` (new): `Kernel::spawn_child(&mut self, name, task)
  -> Result<Handle, KernelError>` — an unknown name is an error listing the names that
  exist; no factory is an error saying why; a write-capable child takes the slot
  (Task 6); `agent.spawned` is appended; then `std::thread::spawn` runs the child's
  `submit(task)` under `std::panic::catch_unwind`, and the handle carries the name, the
  child's session path and a `JoinHandle`.
- `crates/kernel/src/turn/agent.rs`: the panic rule, written down because it is a
  guarantee a subprocess would have given for free — a caught panic becomes
  `agent.finished { artifact: { summary: "<child panicked: …>", files: [], open_items: [] },
  stopped_by: "panicked", derived: true }`, and the session carries on.
- `crates/kernel/src/turn/agent.rs`: `Kernel::collect_child(&mut self, handle) ->
  Result<Artifact, KernelError>` — `join()`s the thread, reads the child's log for
  `agent.finished`, returns the artifact, appends the parent's copy with `stopped_by`
  when the child's turn ended in a cap. Collecting a handle twice is an error naming
  the handle, not a second join.
- `crates/kernel/src/turn/agent.rs`: `derive_artifact(child_log, outcome) -> Artifact`
  and the `finish` contract: the child's `finish` call records the artifact verbatim
  and ends its turn; otherwise the artifact is the final assistant text, the files the
  child's own `tool.call` events wrote, and empty `open_items`, with `derived: true`.
- `crates/kernel/src/turn/loop.rs` `dispatch` (line ~1103): `spawn`, `collect` and
  `finish` beside the `RECALL_TOOL` arm, each recording `tool.result` the same way.
- `crates/kernel/src/turn/loop.rs`: the verbs enter the model's tool list only when
  `self.config.roster.is_some()`, so a session without a roster sees exactly today's
  list.
- Tests: `Kernel` is `Send` (compile-time); an unknown name lists the names that exist;
  no factory refuses with the reason; two read-only children run at once — prove it by
  giving each a scripted model that blocks on a `Barrier` until both have started, then
  collect out of spawn order; a child that panics yields `stopped_by: panicked` and the
  parent's session stays usable; the parent's log holds `agent.spawned` then
  `agent.finished` per child; the child's log opens with `session.forked` carrying
  `origin: "delegation"` and the parent's id; a child whose `tools` exclude
  `write_file` gets `unknown tool "write_file"`; a child confined to one directory
  cannot `read_file` outside it; a cap firing yields `stopped_by: steps` and a summary
  that does not claim success; a child that never calls `finish` still yields an
  artifact with `derived: true`; a `finish` call yields `derived: false` and the
  child's own `open_items`; a second `collect` is refused; a child's spend appears in
  its own ledger and never in the parent's.
- Verify: `cargo test -p loong-kernel agent`.

## Task 8 — Surfaces: the factory, the flag, the listing, the nod

- `crates/cli/src/server.rs`: split `build_models` (line ~419) so one model can be
  built by name, and install it as the kernel's `ModelFactory` in the kernel build.
- `crates/server`: install the same factory where it builds a kernel, so a server
  session can spawn too; until it does, `spawn` there refuses with a reason rather
  than panicking.
- `crates/kernel/src/turn/loop.rs`: a child never sees an approval prompt. The
  `Verdict::Ask` arm (line ~1270) gains a "no human" mode — set on a child's config —
  that appends `policy.decided { verdict: deny, rule: "no-human" }`, returns the denial
  as the tool output and continues the turn. A unit test drives a child whose only tool
  needs approval and asserts the denial is recorded and the turn completes.
- `crates/cli/src/main.rs` + `args`: `--roster <path-or-dir>` (repeatable); the
  profile's `agent_dirs` are used when no flag is given.
- `crates/cli/src/agents.rs` (new): `loongagent agents` prints, for each declaration,
  name, description, tools, peers, and whether it is **available** here — a missing
  `knowledge` root or an unknown `model` makes that one unavailable with the reason,
  and never disables the rest.
- `crates/cli/src/agents.rs`: the approval prompt for a `generated` roster — a
  normalized listing plus `[y]es / [e]dit / [n]o`, remembered per fingerprint for the
  session; declining means no roster, which means no verbs.
- Tests: `agents` lists a directory roster in name order; a missing `knowledge` root
  marks one agent unavailable and the rest available; a declined generated roster
  registers nothing; a re-composed identical roster does not ask twice while a changed
  one does; `--roster` works from another directory.
- Verify: `cargo test -p loongagent`.

## Task 9 — `message`, and the symmetric edge

- `crates/kernel/src/turn/agent.rs`: `Kernel::message_child(&mut self, to, text)` —
  refuses when `to` is not a live child of this kernel, when the edge is not declared,
  or when the recipient has spent `limits.messages`; appends `agent.messaged` on
  **both** logs with the same body reference; pushes the text into the child's own
  `SteerQueue` — the same slot ADR-0023's steer uses — so it is delivered at the child's
  next step boundary. No new channel, and no message can land inside a tool call.
- `crates/kernel/src/turn/loop.rs` `dispatch`: the `message` arm.
- Tests: an undeclared edge is refused and names the declared peers; a declared edge
  delivers and both logs hold the event; the fourth message out of three is refused
  with `stopped_by: messages` on the next artifact; a message to a collected handle is
  refused; a message naming an unknown agent never reaches the child because the roster
  validator refused it first; a message delivered while the child is mid-tool does not
  interrupt the tool — it arrives at the next step boundary.
- Verify: `cargo test -p loong-kernel agent`.

## Task 10 — The gates

- Every new `fn`, `struct`, `enum` and `type` carries its contract block; every edited
  document stays inside its class budget; the two generated schema files remain the
  only exemptions and nothing new joins them.
- `cargo fmt --all`, `cargo test --workspace`, `python3 scripts/check-modules.py`,
  `python3 scripts/check-docs.py`, `./scripts/check.sh`.
- One end-to-end proof in `crates/cli/tests/`: a workspace with three declarations —
  two read-only reviewers and one writer — a parent that spawns all three; the log
  shows `roster.materialized`, three `agent.spawned` in the order they were asked for,
  the two readers running at the same time (a `Barrier` in their scripted models proves
  it), the writer holding the lease while it writes, and three `agent.finished`; and
  the same command with no roster configured produces no roster event and no verbs.

## Deferred: parallel writers

Not built here. What it would take, so the next person does not re-derive it:

1. **Worktrees** (ADR-0011 §1): one tree per writer, created before its child starts,
   with a merge step and a conflict report. Coupled to nothing else in this plan —
   the format never mentions it, and isolation stays derived from `tools`.
2. **A finer slot**, if worktrees are not wanted: disjoint write roots per declaration
   (a `writes` field beside `knowledge`), with two writers overlapping only when their
   roots are disjoint. That is a new format field, which is why it is not in this
   version: the format should grow when a real need arrives, not in anticipation.
3. **What does not change:** the four verbs, the four events, the validator, the
   prompt composition. That is the point of building the verbs first.

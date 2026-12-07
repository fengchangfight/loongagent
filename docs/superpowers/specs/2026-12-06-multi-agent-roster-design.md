# Multi-agent as a roster: declarations, four verbs, no scheduler

- **Date:** 2026-12-06
- **Status:** Draft for the human's sign-off; not yet a plan
- **Scope:** the smallest general framework that lets one session run several
  agents under declared, checkable constraints. It adds a **format**, a
  **validator**, **four verbs** and **four events**. It deliberately knows
  nothing about how any particular arrangement is supposed to behave.

## 1. What exists today

There is no multi-agent anything. The tool registry a model sees holds
`read_file`, `write_file`, `edit`, `grep`, `glob`, `shell`, `web_fetch`, the MCP
bridge, skills and `recall`. Nothing spawns, nothing addresses another agent,
and the configuration has no notion of an agent.

The design space is already decided in outline elsewhere: ADR-0011 fixes the
execution model (a subagent is a **child session**, it returns an **artifact**
and not a transcript, a writer gets its **own git worktree**, and there is **one
orchestrator — the parent's visible plan**, never a second scheduler). ADR-0015
fixes the lineage mechanics: the schema already names `delegation` as a child's
origin and has **no writer**. This document fills the gap those two left open:
*what a set of agents is declared as, and what the kernel may do with it.*

## 2. The shape of the answer

Five sentences:

1. A **roster** is a *value*: an ordered set of agent declarations plus a
   version and a fingerprint. It is not a file.
2. A roster is **materialized once** at the start of a multi-agent run, gets an
   id, and is recorded as an event. Every later spawn or message cites that id.
3. The kernel offers exactly **four verbs**: spawn, message, collect, finish.
   It does not decide *what to do next, in what order, or how many times*.
4. The **parent agent's plan** is the only control flow. It is visible, it is in
   the log, and it is the thing a human can steer.
5. Anything a step-graph language could express (loops, branches, retries,
   conditionals) is **out of scope by construction**, because a value that can
   express control flow has become the second decision-maker ADR-0011 forbids.

The word "mode" does not appear in the format. "Debate", "pipeline",
"fan-out", "review" are *arrangements a plan makes out of the same primitives*,
not things the framework implements or names. If a reader can tell which
arrangement is intended only by reading the parent's plan, the framework is
general enough.

"What done looks like" is likewise **not** a framework concept. It is a
sentences-long part of each agent's own body, which `spawn` turns into that
child's system prompt along with the caps it must pace itself against (§6). The
framework's only job there is to make sure the agent is told: its job, its
material, its tools, its peers, and how it is allowed to end.

## 2.1 Who decides what

The general/specific line, stated as a table, so that a future feature request
can be placed before it is built:

| Question | Decided by | Example |
|---|---|---|
| Who may exist, what each one is for, what it can use, who it may address, how much it may spend | the **declaration** (data) | "reviewer may read `docs/design/` and may not edit" |
| When an agent is created, in what order, how many times, what happens on a bad result | the **parent's plan** (visible turns) | "spawn three, collect all, re-spawn the one that came back thin" |
| How a child is isolated, how its prompt is composed, how its caps are enforced, what is recorded | the **kernel** (fixed) | "writing tools imply a worktree; caps are quoted to the agent" |

Only the middle row is dynamic, and it lives in the transcript. A field that
would let the declaration influence the middle row is the thing this design
refuses: the declaration states *constraints that hold at every instant*, never
*steps that happen over time*.

## 3. The declaration format

One declaration per file, markdown with YAML frontmatter — the shape this
repository already uses for `SKILL.md` (`crates/skills/src/lib.rs`), so there is
one frontmatter reader, one set of diagnostics, and nothing new to learn.

```markdown
---
version: 1
name: reviewer
description: Reviews a document and reports what does not hold up
tools: [read_file, grep, glob]
knowledge: [docs/design/, docs/README.md]
model: strong-model
limits: { tokens: 40000, steps: 20, messages: 8 }
---
You review the document named in the task. Report every place where the
argument does not hold up, with the exact quote and why.
```

### 3.1 Fields

| Field | Required | Meaning |
|---|---|---|
| `version` | yes | format version; a reader refuses a version it does not know |
| `name` | yes | unique in the roster; the only way anything refers to this agent |
| `description` | yes | **the only part that enters the parent's context** |
| `tools` | yes | allowlist drawn from the registered tools; may be empty |
| `knowledge` | no | read roots this agent's file tools are confined to |
| `model` | no | a name from the existing model list; absent means the session's pick |
| `limits` | no | `tokens`, `steps`, `messages` — hard caps, §7 |
| `may_message` | no | names this agent may **send to**; `main` is always included |
| body | yes | the agent's role, task, knowledge and **its own stopping condition**, in prose, loaded only on spawn |

Three of these deserve a sentence each.

**`description` versus body.** A roster of ten agents costs ten lines of the
parent's context, not ten pages. The body loads when the agent is created. This
is ADR-0006's progressive disclosure, already implemented for skills; reusing it
is the whole reason the format is markdown-plus-frontmatter rather than TOML.

**`tools` is an allowlist, and `spawn`/`message` are never in it for a
member.** A member cannot create an agent, which is how "one level" is enforced
by construction rather than by asking the model nicely. `main` is the only name
that may spawn.

**`may_message` is symmetric or it is invalid.** If `a` lists `b` and `b` does
not list `a`, validation fails. A one-way edge means one agent can interrupt
another that cannot answer, and an interrupt without an answer is not a
conversation — it is an unbounded broadcast, and unbounded broadcast is exactly
the "uncontrolled agents" this design exists to prevent. `main` is bidirectional
with everyone implicitly, because the parent must be able to stop anything it
started.

### 3.2 The parent is not a member

`main` is not declared, cannot be declared, and is rejected as a `name`. It
exists in every session. It is the only agent that spawns, the only agent that
reports to the human, and the only agent whose plan the human can steer. A
roster describes *who may be created*, never *who is in charge*.

## 4. Where a roster comes from

A roster is a value, so its source is a loader detail — but every source goes
through the same validator, and every materialized roster records its origin
label and a fingerprint of its normalized content.

| Source | Label | Use |
|---|---|---|
| workspace directory (one file per agent) | `workspace:<path>` | the normal case, committed with the repo |
| user or organization directory | `user:<path>`, `extra:<path>` | shipped, shared, or mounted rosters |
| files named on the command line | `path:<path>` | one-off experiments |
| inline in a prompt | `inline` | trying a shape without creating a file |
| generated by the parent agent | `generated` | on-the-fly, §4.2 |
| read from stdin or another process | `stdin` | scripting and tooling |

Directory sources follow the skills precedent (`extra_dirs`): several roots may
be mounted, same-name entries in a higher layer replace lower ones, and the
replacement is recorded rather than silent.

### 4.1 Two ways to locate a roster, one validator

Either a session names its roster sources (a configuration key that carries a
**list of locations**, not the declarations themselves), or a prompt names one
inline. There is no `[[agents]]` table in `local.toml`: declarations live in
their own files or are passed in. A configuration file gains one key —
`agent_roots = [...]` or similar — and nothing else.

### 4.2 A generated roster needs a human nod, once

`generated` is the interesting source: the parent composes declarations at run
time and writes them through the same validator. Before such a roster takes
effect the human is shown the normalized roster — names, descriptions, tools,
edges, caps — and approves, edits or rejects it. **The nod is remembered for
that roster's fingerprint in that session**, so a plan that re-spawns from an
unchanged roster does not nag; a changed roster is a new fingerprint and asks
again.

This is the honest limit of "先有配置，再创 agent": for a generated roster,
"config first" means *validated and recorded before anything exists*, plus one
human gate at the boundary. Without the gate the promise degrades into "you can
audit it afterwards", which is a different and weaker product.

## 5. The four verbs

| Verb | Shape | What it does |
|---|---|---|
| `spawn` | `(name, task) -> handle` | creates a child session from the declaration, records the parent event that named it, returns immediately |
| `collect` | `(handle) -> artifact` | waits for that child and returns its artifact; several handles may be collected in one call |
| `message` | `(to, text) -> ack` | delivers one message to a live child, which runs a turn with it |
| `finish` | `(artifact)` | how a child ends its own turn: a structured artifact, never a transcript |

An **artifact** is `{ summary, files, open_items }`: what it did in prose, which
files it changed (empty for a read-only agent), and what it considers still
unresolved. `open_items` is data, not a stop condition — the parent reads it and
decides. That distinction is the whole reason no `stop_when`-style field exists:
**the framework records what an agent thinks is left; the plan decides what that
means.**

Messages are turns, not transcripts. A message from `a` to `b` runs a turn in
`b`'s session; the parent's context receives the resulting artifact or a one-line
ack, never `b`'s full reasoning. A child session references its parent's prefix
rather than copying it (ADR-0015), so nothing is duplicated.

### 5.1 A child is a thread, and why not a subprocess

A child runs **on its own OS thread inside the same process**. The kernel is
synchronous and blocking — `Model::complete` blocks, `loong_proc` waits for a
child process, a file tool reads — so one thread cannot run several children at
once, and there is no async runtime to borrow. A thread per child is therefore
the smallest thing that yields real concurrency, and it costs three narrow
changes rather than a rewrite:

- **`Kernel` must be `Send`.** Exactly one field stops it today: `event_sink:
  Option<Box<dyn FnMut(&EventEnvelope)>>` (`crates/kernel/src/turn.rs:521`). It
  gains `+ Send`. `Model` already declares `Send`, `Confinement` is `Send + Sync`,
  and `Index` and `McpClient` carry no `!Send` field, so nothing else moves.
- **A model is built per child, by a factory.** `Box<dyn Model>` is neither
  `Clone` nor `Sync`, and the parent is inside its own turn when a child starts.
  The kernel takes `ModelFactory = Arc<dyn Fn(&str) -> Result<Box<dyn Model>, String>
  + Send + Sync>`; a surface installs it during build. Without it `spawn` refuses
  with a reason instead of panicking.
- **A child's panic is an artifact, not a crash.** Each child runs under
  `catch_unwind`; a panic becomes `stopped_by: panicked` with the message, and the
  session survives. This is the one guarantee a subprocess would give for free and
  a thread does not — so it is written deliberately rather than assumed.

**What the thread does not buy: a kill.** A child cannot be killed mid-call; it is
stopped at a step boundary, cooperatively, exactly as a person's interrupt already
stops a turn. The worst wait is one in-flight tool call, and each tool already has a
bound: shell is 120 s with a whole-tree kill, and every model call goes through
`loong-http`'s timeouts. So "stop" means "stop within one bounded tool call", and
the document says that rather than implying a kill switch it does not have.

**Why not a subprocess.** It is not a smaller change, it is a larger one: it needs a
launcher, four new flag surfaces, `--no-spawn`, a second configuration resolution,
and the artifact read back out of a second log — and every guarantee in this design
(no `spawn` in a child's tools, confinement, the write slot, refused approvals) then
needs an integration test against a real process instead of a unit test. Two things
would justify it, and neither holds here: an operator wanting a hard kill, or a child
that must survive the session's own crash. Both are recorded as the reasons the
decision would be revisited, not hidden.

**What is shared, and what that implies.** A child shares the parent's `Registry`,
`SkillSet`, MCP clients, configuration and index — which is why a roster costs no
extra MCP server process. It also means the write slot (§8.1) is in-process state,
and a second `loongagent` on the same repository is kept out by the file lease, not
by the slot.

Three things the shared process changes for the record:

- **`collect`** waits for the thread and reads the child's `agent.finished` from the
  child's own log — the log is still the only truth, so no extra result channel.
- **`message`** enqueues into the child's own `SteerQueue`, the same slot a person's
  steer uses (ADR-0023), so it is delivered at the child's next step boundary.
- **budgets stay separate**: the child has its own `Ledger` from its own log, so its
  spend is its own and is reported to the person per agent. Nothing about a thread
  merges two ledgers.

## 6. What a child agent knows: its system prompt

An agent that does not know its job, its material, or its stopping point behaves
like a stranger handed credentials. So `spawn` composes the child's system prompt
from the declaration, in five labelled parts:

| Part | From | Content |
|---|---|---|
| Who you are | `name`, `description` | one line of identity, and who spawned you |
| What you do | body | the role, the task, and — **required** — what "done" looks like for this agent |
| What you know | `knowledge`, body | the roots it may read, and where to start in them |
| What you may use | `tools`, `may_message` | exactly its allowlist; the others do not exist for it |
| When you stop | `limits`, body | the numeric caps it will hit, and its own completion condition |

Three rules make this more than decoration.

**The caps are quoted into the prompt as numbers.** An agent told "you have 20
steps and 40k tokens" paces itself; an agent cut off at step 20 without warning
produces a truncated answer that reads like a finished one. `stopped_by` (§7) is
only honest if the agent knew the budget before it ran out.

**"What done looks like" is a required part of the body.** Not a field, not a
policy name — prose in the agent's own terms: "stop when every claim in the
document has a citation, or when you have named the three weakest ones". The
prompt is where an agent learns to *stop on purpose*; the caps are where it is
*guaranteed to stop at all*. Neither replaces the other: caps without prose
produce agents that thrash until cut off, prose without caps produce agents that
wander.

**The child is told what it is.** It is a child of `main`, it cannot spawn
anything, it reports by finishing with an artifact — `{summary, files,
open_items}` — and it is told that `open_items` is where "still unresolved" goes.
An agent that does not know how it is allowed to end will end by talking.

`knowledge` therefore has a consequence for enforcement: if the prompt lists the
material it has, the file tools must be confined to those roots, or the sentence
is false and the agent will plan around a rule that does not exist.

### 6.1 How `knowledge` is enforced

Three rules, chosen for the smallest surprise:

- **Absent or empty means unconfined.** A declaration that names no material can
  read the whole workspace, which is exactly what an agent does today. Rosters
  that do not care about confinement stay two lines long.
- **Present means those roots and nothing else.** A root may be a directory or a
  single file. Confinement compares **canonical** paths: a symlink whose target
  lies outside every root is refused, so a link cannot be used as a door.
- **A missing root is a spawn-time error, not a roster-time one.** Structural
  problems — unknown field, unknown tool, duplicate name, asymmetric edge,
  unknown version — fail the whole roster, because those are interlocking facts
  about a set. Whether `docs/design/` exists is a fact about *this* machine at
  *this* moment: that declaration alone refuses to spawn with an error naming the
  field and the path, `loongagent agents` lists it as unavailable, and the rest
  of the roster stays usable. The alternative — one missing directory disables
  every agent — makes a shared roster useless the moment it travels.

The prompt is then truthful: the agent is told the material it has, and the tools
cannot reach past it. Nothing in the format needs a separate "sandbox" flag,
because a declared list of material already is one.

## 7. Limits, and honest stopping

Every cap is a number in `limits`, enforced by the kernel, and every stop is
labelled:

- `tokens`, `steps` — the existing budget and step machinery, per child.
- `messages` — how many turns a child may be given in total; this is the general
  form of "how many rounds", without the framework knowing what a round is.
- a session-wide cap on live children, which is the human review ceiling from
  ADR-0011 (3–5) expressed as a number rather than a policy name.

When a cap fires, the artifact carries `stopped_by: tokens | steps | messages |
cancelled` and the log says so. **A turn stopped by a cap must never read like a
turn that reached a conclusion.** That single honesty rule is worth more than
any convergence heuristic, and it applies to every arrangement.

Conflict resolution is not a new mechanism: the human is already able to steer a
session (`SteerQueue`). A human deciding between two agents' positions is a
steer, recorded like any other. The framework does not need a "judge".

## 8. Concurrency, and one writer at a time

Children run at the same time. `spawn` returns before its child finishes, so the
parent may hold several live children and collect them in any order — the
arrangement a fan-out needs, and also the one a back-and-forth needs, since two
agents that talk are simply two live children with an edge.

Concurrency creates one real hazard and one fake one.

### 8.1 The real hazard: two writers, one tree

Two children editing the same file at the same time lose each other's work, and
neither notices. Two measures, layered, because they cover different populations:

**The slot (unconditional).** At most **one write-capable child per workspace**
holds a turn at a time. A second write-capable child waits — FIFO by spawn order —
until the first finishes. This needs no cooperation from anyone, which is why it
is the measure that holds when the other cannot: a child with `shell` in its
`tools` can write anything anywhere, so the kernel cannot police its writes, and
`shell` is exactly why serializing is the only airtight rule.

**The lease (cooperative).** The slot is also written as a **file lock** on the
workspace, so everything outside one session tree queues behind it too: the
parent's own file tools, a second `loongagent` on the same repository, a TUI
session, a cron job. The file is the same primitive the event log already uses for
one writer per session (`std::fs::File::try_lock` in
`crates/eventlog/src/lib.rs`), so there is no new mechanism and no dependency.
A refused acquisition names the holder and says what to do about it: the tool call
fails with "agent `critic` holds the workspace write lease; `collect` it first".

The lease's honest limit, stated in the prompt and in the design: **it binds the
file tools, not `shell`.** A shell command that writes is invisible to the kernel,
and only the slot covers that inside one session tree. Nothing else claims to.

**One concession the thread model forces.** Because children share one process, the
slot is in-process state, and it can only order children of *this* session. The
lease is what orders everything else — the parent's own tools, a second
`loongagent`, a TUI. Neither layer alone is sufficient and the document says which
one does what.

### 8.2 The fake hazard: two readers

Read-only children never take the lease and never take the slot. Any number may
run at once, which is the common case: reviewers, scanners, summarizers. This is
where concurrency actually pays, and it pays without any consistency machinery.

### 8.3 What this costs, and what it buys

A write-capable child's turn is exclusive, so three writing children take three
writer-turns of wall clock. That is the price of the guarantee, and it is worth
paying rather than building the alternative now: **parallel writes are what
worktrees are for** (ADR-0011 §1), and worktrees bring merge, conflict and review
surface with them. Exclusion keeps the invariant ADR-0011 wanted — no two agents
writing at once — by forbidding the overlap instead of isolating it. Isolation
stays available as a later mechanism behind the same four verbs, and it is only
needed when someone insists on parallel writers.

### 8.4 A child cannot ask a person

A child has no human attached to it. So when a child would need approval it is
**refused, and the refusal is recorded** — `policy.decided { verdict: deny, rule:
"no-human" }` — with the tool result saying what was refused and why. The parent
then decides: widen the bounds in the declaration and spawn again, or do the
action itself with its own human watching. The alternative, letting a child park
on an approval nobody answers, turns a fan-out into a hang.

### 8.5 The risks a thread model brings, named

Three, each with the answer this design gives rather than a promise it cannot keep:

| Risk | Answer |
|---|---|
| A child panics and takes the session down | every child runs under `catch_unwind`; a panic is `stopped_by: panicked` with its message (§5.1) |
| A child runs away and cannot be killed | it is stopped at a step boundary; the worst wait is one tool call, and shell is capped at 120 s with a whole-tree kill |
| A shared `Registry` or `SkillSet` is mutated by two children at once | both are already shared immutably behind `Arc`; the mutable per-turn state (`messages`, `pending`, `ledger`) is per child, because a child is its own `Kernel` |
| A child's spend hides in the parent's ledger | separate `Ledger` per session log; per-agent spend is reported, never merged |

The one thing not answered by the kernel is the workspace itself — that is §8.1's
slot and lease, and it is the only place where two children can hurt each other.

## 9. Recording

Four events, all with the roster id where they apply:

| Event | When |
|---|---|
| `roster.materialized` | a roster passed validation; carries the origin label, fingerprint and normalized declarations |
| `agent.spawned` | a child session was created; carries the name, the roster id, the task and the child session id (lineage origin `delegation`) |
| `agent.messaged` | one message between two agents; carries sender, recipient and a body reference, on **both** sessions |
| `agent.finished` | a child produced its artifact; carries the artifact and any `stopped_by` |

`delegation` gains its first writer, which is the missing piece ADR-0015 names.
Direct messages between children do not create a side channel: each direction is
recorded on the sender's and the recipient's session, so `loongagent` can show
what was said without the parent having relayed it. **Talking directly is a
saved hop, not an exemption from the record** — session truth is unchanged.

## 10. Defaults

- No roster sources configured and no inline roster: the four verbs are **not
  registered**. The model cannot see a capability that does not exist, so the
  default session pays nothing for this feature — not tokens, not a tool slot,
  not a permission decision.
- A roster present does not start anything: nothing runs until `main` spawns.
- Isolation is **derived, not declared**: `tools` that can write put a child in the
  write slot (§8.1), and the lease is taken from that inference, not from a field.
  Nothing in the format says "worktree" or "lock", because where and how an agent
  writes is the kernel's business, not the author's. Parallel writers would need
  worktrees (ADR-0011 §1); serializing them needs nothing, which is why it is what
  this version does.

## 11. Where it lands

| Crate | Work |
|---|---|
| new `crates/roster` | the format: parse, normalize, validate, fingerprint; the source loaders |
| `crates/config` | one key naming roster sources; **no** declarations in configuration files |
| `crates/schema/protocol.toml` | the four events and a roster-list method; regenerate `generated.rs` |
| `crates/kernel` | the four verbs as registry tools, a child as a thread with lineage `delegation`, the `ModelFactory`, `catch_unwind` isolation, the write slot and the lease, caps from `limits`, approvals refused instead of parked |
| `crates/cli` | installing the `ModelFactory`, listing agents, the approval prompt for `generated` rosters, and `--roster` |

`crates/roster` does not reuse `loong-skills`'s frontmatter reader: that one
returns a `BTreeMap<String, String>`, cannot see a list, cannot refuse an unknown
key, and would drag `loong-tools` up into a format crate. This document's plan
pins its own strict reader.

## 12. Anti-goals

- **No mode names.** No `mode = "debate"`, no `kind = "pipeline"`. A name for an
  arrangement is a specification of an arrangement, and a specification of an
  arrangement is a scheduler in waiting.
- **No step graph.** No `on_done`, no `goto`, no `when`, no retry counts. Static
  constraints only.
- **No hidden relay.** No framework component decides who speaks next.
- **No subagent spawning subagents.** Not a policy, an absence of the tool.
- **No transcript hand-off.** Artifacts carry summaries; the record stays in the
  child session.
- **No silent fallback.** A malformed declaration, an unknown field, an unknown
  tool name, an asymmetric edge, a duplicate name, an unknown format version:
  each is an error naming the file and the field. A typo that quietly produces a
  weaker agent is the worst possible outcome of a format like this.

## 13. Risks

| Risk | Why it is real | What the design does about it |
|---|---|---|
| Politeness collapse: two agents agree without substance | the common way multi-agent review fails | artifacts must list `open_items`; the human can read both sides and steer; nothing forces agreement to mean anything |
| Ping-pong: agents undo each other's work | cheap and invisible without a cap | `limits.messages` and `limits.tokens` per child, `stopped_by` honest |
| Cost | a roster makes spending easy | per-child caps, a live-children cap, every spawn a visible decision |
| Two writers, one tree | concurrent children are the point of this design | one write-capable child at a time, enforced by a slot, echoed as a workspace file lease (§8.1) |
| A writer's turn is exclusive | serializing writes is the price of consistency | read-only children stay fully parallel, which is the common case; parallel writers wait for worktrees |
| A child that parks on approval hangs a fan-out | a child has no human | approvals are refused and recorded, never parked (§8.4) |
| The format drifts into a workflow language | the natural thing to ask for next | §12; each request to add a control-flow field is a request to revisit ADR-0011 §3 |

## 14. Decisions this document is asking for

1. The format in §3: one file per agent, markdown plus frontmatter, unknown
   fields fatal.
2. `may_message` symmetric, `main` implicit and bidirectional.
3. Configuration names **sources**, never declarations.
4. A `generated` roster needs one human nod per fingerprint, remembered for the
   session.
5. Four verbs and four events, `open_items` as data, no stop-policy field.
6. Caps as numbers, `stopped_by` always recorded.
7. The child's system prompt is composed from the declaration (§6): its own
   completion condition is required prose, its caps are quoted as numbers, and
   `knowledge` is **enforced** (§6.1) — empty means unconfined, a missing root
   only disables that one agent.
8. Children run **concurrently on threads** (§5.1, §8): `spawn` returns at
   once, `collect` waits for that child, `--roster` decides who may exist.
9. **One write-capable child at a time**, enforced by a slot and echoed as a
   workspace file lease; parallel writers are deferred until worktrees exist
   (§8.1, §8.3).
10. A child **never parks on an approval**; it is refused and recorded (§8.4).

## 15. What this document does not cover

- The arrangement any particular run uses — that is the parent's plan.
- **Worktrees, and therefore parallel writers** (ADR-0011 §1). The invariant is
  kept by exclusion (§8.1); isolation is the mechanism for the day someone needs
  two writers writing at once, and it brings merge, conflict and a review surface.
- Cross-user, scheduled and cloud orchestration: out of scope per ADR-0011 §5.

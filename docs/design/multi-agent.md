# Multi-agent: a roster, four verbs, no scheduler

- **Up:** [design/README.md](README.md) · [04 System overview](../04-system-overview.md)
- **Authority:** [ADR-0025](../decisions/0025-multi-agent-roster.md) · [ADR-0011](../decisions/0011-local-parallelism.md) · [ADR-0015](../decisions/0015-two-tree-levels.md)
- **Code:** `crates/roster/src/lib.rs`, `crates/kernel/src/turn.rs`, `crates/kernel/src/turn/loop.rs`, `crates/schema/protocol.toml`, `crates/config/src/`, `crates/tools/src/lib.rs`
- **Verify:** `cargo test -p loong-kernel` · `./scripts/check.sh`

A session runs several agents only because a **roster** said so. The roster is a
value: an ordered set of agent declarations, a format version and a content
fingerprint, materialized once, recorded as an event, and cited by every spawn.
The kernel offers four verbs — spawn, collect, message, finish — and decides
nothing about order, repetition or convergence; that is the parent's plan, in the
transcript. ADR-0025 decides this; the reasoning and the rejected alternatives are
in its [spec](../superpowers/specs/2026-12-06-multi-agent-roster-design.md).

## 1. The declaration

One agent per markdown file with YAML frontmatter, the shape `SKILL.md` established
(§2 of [extension-model.md](extension-model.md)). Eight fields and a body:

| Field | Required | Meaning |
|---|---|---|
| `version` | yes | format version; an unknown one is refused |
| `name` | yes | unique in the roster; the only way to refer to this agent |
| `description` | yes | the **only** part that enters the parent's context |
| `tools` | yes | allowlist of registered tool names; may be empty |
| `knowledge` | no | read roots the file tools are confined to |
| `model` | no | a name from the configured list; absent means the session's model |
| `limits` | no | `tokens`, `steps`, `messages` — hard caps |
| `may_message` | no | names this agent may send to; `main` is always one of them |
| body | yes | role, task, material, and what "done" looks like, in prose |

Validation collects **every** error and refuses the whole roster on a structural
one: unknown field, missing required field, unknown `version`, a bad `name`, a
duplicate name, `name = "main"`, an empty tool entry, a zero cap, a self-edge, an
edge to an undeclared name, or an **asymmetric** edge. A typo that quietly yields a
weaker agent is the failure mode this refuses to accept.

`main` is not a member and cannot be declared: it exists in every session, it is the
only agent that spawns, and the only one that reports to the person.

## 2. Where a roster comes from

The source is a loader detail; the validator is not. `--roster PATH` names a file or a
directory and wins outright; without it the profile's `agent_dirs` are read in layer order,
and with neither there is no roster. Directory sources follow the skills precedent
(`extra_dirs`): a higher layer replaces a lower one by name, and the replacement is recorded. A roster composed at run time (`generated`) needs one
human approval per fingerprint, remembered for the session, and a declined roster
means no roster. The label and the fingerprint of every materialized roster are in
`roster.materialized`.

## 3. The four verbs

| Verb | Shape | What it does |
|---|---|---|
| `spawn` | `(name, task) -> handle` | creates the child session with lineage `delegation` and returns at once |
| `collect` | `(handle) -> artifact` | joins the child, reads its `agent.finished` from its own log |
| `message` | `(to, text) -> ack` | pushes into the recipient's `SteerQueue`, delivered at its next step boundary |
| `finish` | `(artifact)` | how a child ends : `{summary, files, open_items}`, never a transcript |

A child's tool list never holds `spawn`, so one level is an absence, not a policy.
`spawn`, `collect` and `finish` are answered by the kernel before the registry
lookup, beside `recall` ([kernel-loop.md](kernel-loop.md) §3), and are **not
registered at all** when no roster exists. `open_items` is data the parent reads;
there is no stop policy, no convergence rule and no mode field.

## 4. A child

A child is a `Kernel` of its own on its own log, running on **its own thread** in
the same process: the parent is synchronous and blocking, so a thread is the
smallest thing that yields real concurrency. Three consequences are paid for
explicitly — `Kernel` must be `Send` (the live event sink is the one field that
needs it), a model is built per child by an installed factory (`Box<dyn Model>` is
neither `Clone` nor `Sync`), and a child's panic is caught and reported as
`stopped_by: panicked` rather than ending the session.

Its system prompt is composed from its declaration: who it is, what it does, what
it may read, what it may use, and when it stops. The caps from `limits` are quoted
into that prompt as numbers, so it paces itself instead of meeting a silent wall.
Its `knowledge` is enforced by the file tools, not merely stated.

It ends with an artifact. A `finish` call records one verbatim; a child that never
calls it still yields one derived from its log — final text, the files it wrote,
empty `open_items` — marked `derived: true`, because a verb that only works if the
model remembers it is a trap.

## 5. Concurrency and write consistency

Children run at the same time. Two hazards, two answers:

- **Read-only children** take nothing and run fully in parallel; any number may be
  live at once.
- **Write-capable children** are serialized: one holds the workspace write lease at
  a time. The lease is a file lock (`std::fs::File::try_lock`, the primitive
  `loong-eventlog` already uses for one writer per log) on
  `.loongagent/write.lease`, so the parent's own tools, a second `loongagent` and a
  TUI session all queue behind it. A refusal names the holder. Its limit is stated
  rather than hidden: it binds the **file tools**, not `shell`, which is why the
  in-process slot is the unconditional layer and the lease is the second one.

No two agents write at once — ADR-0011 §1's invariant — held by exclusion instead
of isolation. Parallel writers therefore wait for worktrees, which is a later
mechanism behind the same four verbs.

A child never parks on an approval: it has no human attached, so a call that would
ask is refused, `policy.decided { verdict: deny, rule: "no-human" }` is recorded,
and the parent decides whether to widen the declaration and spawn again.

## 6. Recorded, and off by default

`roster.materialized`, `agent.spawned`, `agent.messaged` (written on **both**
sessions) and `agent.finished`. Talking directly between two children is a saved
hop, not an exemption from the record.

With no roster configured and none named on the command line, none of the four verbs
exists: the model cannot see a capability that does not exist, and a session pays
nothing for this feature — not a tool slot, not a token, not a permission decision.

## 7. Known gaps

- **No kill.** A child stops at a step boundary; the worst wait is one in-flight
  tool call, and every tool is bounded (shell 120 s with a whole-tree kill, model
  calls through `loong-http`'s timeouts).
- **No parallel writers**, and therefore no worktrees yet (§5).
- **No cross-user, scheduled or cloud orchestration** (ADR-0011 §5).

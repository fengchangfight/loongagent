# ADR-0025 — Multi-agent is a roster: declared agents, four verbs, no scheduler

- **Status:** Accepted (signed by the person in session, 2026-12-06)
- **Up:** [../design/README.md](../design/README.md)
- **Date:** 2026-12-06
- **Decides:** How a session may run more than one agent without giving up control
  of who exists, what they may do, or what it costs. Fits inside ADR-0011 (one
  orchestrator — the parent's visible plan; artifacts, not chat; isolated
  writers) and gives ADR-0015's `delegation` origin its first writer.
- **Design docs:** [spec](../superpowers/specs/2026-12-06-multi-agent-roster-design.md) · [design: multi-agent](../design/multi-agent.md) · [plan](../superpowers/plans/2026-12-06-multi-agent-roster.md)

## Context

Nothing in the product spawns or addresses another agent: the tool registry holds
file, shell, web, MCP, skill and memory tools, and configuration has no notion of
an agent. T-17 was closed as "promoted to ADR-0011", so the model was decided
before any code existed — child sessions, isolated writers, artifacts, one
orchestrator. What was never decided is the *interface*: what a set of agents is
declared as, and what the kernel is allowed to do with it.

The pressure comes from users, in two shapes that look different and are not:
several agents each taking a slice of one large job and reporting back; and two
agents going back and forth until a document holds up. The second is where the
obvious designs go wrong, because it invites a framework that decides who speaks
next.

Three temptations, each of which produces the thing the person explicitly did not
want — agents that multiply without a declaration behind them:

1. **Let the model invent agents.** Cheap to build; the roster becomes whatever
   the model felt like, and "what is running and what may it spend" has no answer.
2. **Encode the workflow in configuration** — steps, conditions, retries, or a
   `mode = "debate"` that stands for one. This is the second decision-maker
   ADR-0011 §3 refused: it decides order, retries and spend with nobody watching,
   and it grows a language until the parent's plan is decoration.
3. **A general orchestration service.** Out of scope by ADR-0011 §5, and it would
   put agent state outside the session, where the log is not the truth.

## Decision

**A roster is a value, not a file, and not a scheduler.** It is an ordered set of
agent declarations plus a format version and a content fingerprint. It is
materialized once, recorded as an event with its origin label, and every later
spawn cites it. Sources may be directories in the workspace, user or organization
directories, named files, inline prompt text, stdin, or composition by the parent
at run time; **all of them pass one validator**, and a roster that does not
validate produces no agent.

1. **The declaration is a format, not a configuration table.** One agent per
   markdown file with YAML frontmatter — the shape `SKILL.md` already uses — with
   fields `version`, `name`, `description`, `tools`, `knowledge`, `model`,
   `limits`, `may_message`, and a prose body. Unknown fields, unknown tool names,
   duplicate names, asymmetric `may_message` edges and unknown versions are fatal,
   because a typo that quietly yields a weaker agent is the worst outcome a format
   like this can have. `description` is the only field that enters the parent's
   context (ADR-0006's progressive disclosure); the body loads on spawn.
2. **Configuration names sources, never declarations.** A configuration key
   carries a list of locations or nothing. There is no `[[agents]]` table in any
   profile, and organization or packaged rosters arrive as mounted directories the
   way skills do.
3. **`main` is not a member.** It cannot be declared and is rejected as a name. It
   exists in every session and is the only agent that spawns and the only one that
   reports to the person. A roster says who may be created, never who is in charge.
4. **The kernel offers four verbs and nothing else:** `spawn(name, task)`,
   `collect(handle)`, `message(to, text)`, `finish(artifact)`. It does not decide
   what runs next, in what order, or how many times. A child cannot spawn: `spawn`
   is not in its tool allowlist. `may_message` is symmetric or invalid, and every
   agent is bidirectionally reachable by `main`.
5. **An artifact carries the summary, the files changed and `open_items`.** What
   "still unresolved" means is data the parent reads, never a framework condition:
   there is no stop policy, no convergence heuristic and no `mode` field. Messages
   between agents are turns in the recipient's session, not transcripts; the parent
   receives the artifact or an acknowledgement.
6. **A child is a thread in the same process, and children run concurrently.**
   `spawn` returns a handle at once; `collect` waits for that child and reads its
   artifact out of the child's own session log. A thread, not a subprocess, because
   the kernel is synchronous and blocking, so a thread per child is the smallest
   thing that yields real concurrency: it needs `Kernel: Send` (one field, the event
   sink, gains `+ Send`), a `ModelFactory` the surface installs (a `Box<dyn Model>`
   is neither `Clone` nor `Sync`), and `catch_unwind` per child so a panic becomes an
   artifact (`stopped_by: panicked`) instead of a dead session. `message` uses the
   child's own `SteerQueue`, the same slot a person's steer uses (ADR-0023).
   - **Consequence, stated rather than implied:** there is **no kill**. A child stops
     at a step boundary; the worst wait is one in-flight tool call, and every tool is
     already bounded (shell 120 s with a whole-tree kill, model calls through
     `loong-http`'s timeouts).
   - **What a subprocess would have bought, and why it is not taken:** a hard kill and
     survival of a session crash — bought with a launcher, four flag surfaces, a second
     configuration resolution, and reading the artifact out of a second log, plus
     turning every guarantee here into an integration test against a real process. The
     two reasons that would reopen it are recorded, not hidden.
7. **One write-capable child at a time per workspace, and no two writers in one
   tree.** Two measures, because they cover different populations: a **slot** the
   kernel enforces unconditionally — a second write-capable child waits, FIFO by
   spawn order — and the same slot echoed as a **workspace file lock** so the
   parent's own file tools and any other `loongagent` on that repository queue
   behind it. The lock is the primitive the event log already uses for one writer
   per session, so it adds no dependency and no new mechanism. Its limit is stated
   rather than hidden: it binds the file tools, not `shell`, which is precisely why
   the slot is unconditional. Read-only children take neither and run fully in
   parallel.
8. **Parallel writes are deferred, not forbidden.** ADR-0011 §1's invariant — no two
   agents writing at once — is kept by exclusion instead of isolation. Worktrees
   remain the mechanism for the day two writers must write simultaneously, and they
   bring merge and conflict with them, which is why they are not in the first
   version. The format never learns the difference: isolation stays derived from
   `tools`, and the four verbs do not change.
9. **A child cannot ask a person.** When a child would need approval it is refused
   and the refusal is recorded (`policy.decided { verdict: deny, rule: "no-human" }`).
   The parent then widens the declaration and spawns again, or does the action
   itself with its own human watching. A child that parks on an approval nobody will
   answer turns a fan-out into a hang.
10. **Each child's system prompt is composed from its declaration** — identity, job,
    material, tools and peers, and its own prose completion condition — and the caps
    from `limits` are quoted into it as numbers, so an agent paces itself instead of
    meeting a silent wall.
11. **`knowledge` is enforced.** Empty means unconfined; present means those
    canonical roots and nothing else, with symlinks out of bounds refused. A missing
    root fails that one declaration at spawn and leaves the roster usable, because a
    fact about this machine must not disable a shared roster.
12. **Every stop is labelled.** Caps on tokens, steps and messages per child, and a
    session cap on live children, are numbers; when one fires the artifact records
    `stopped_by`. A turn stopped by a cap must never read like a turn that reached a
    conclusion.
13. **Default off, and free when off.** With no roster configured and none inline the
    four verbs are not registered at all, so the model cannot see a capability that
    does not exist and a default session pays nothing for this feature.
14. **A roster composed at run time needs one human nod per fingerprint,** remembered
    for the session. That is the honest form of "declaration first, agent second"
    for a generated roster: validated and recorded before anything exists, plus one
    gate at the boundary.
15. **Everything is recorded:** `roster.materialized`, `agent.spawned`,
    `agent.messaged` (on both sessions), `agent.finished`. Talking directly between
    children is a saved hop, not an exemption from the record.

## Consequences

What this buys: the count, identity, capabilities, peer graph and spend of every
agent are all declared before the first one exists and all visible afterwards; a
session with no roster is byte-for-byte today's behaviour; children actually run at
the same time, and write consistency is bought with one declared rule rather than a
merge pipeline; and two arrangements that look nothing alike — fan-out and
back-and-forth — are the same four verbs under different data, which is why the
framework needs to know neither.

What it costs: a write-capable child's turn is exclusive, so three writing children
take three writer-turns of wall clock. Judging the trade to go the other way — parallel
writers — means worktrees, merge and conflict handling (ADR-0011 §1), and that is a
later decision with its own cost. The interface is also deliberately narrow, so
anything that wants order, branching or retry must live in the parent's plan as
visible turns. Some users will ask for `mode` and for step graphs; §12 of the spec is
the answer, and each such request is a request to reopen ADR-0011 §3 rather than a
feature.

And one cost this ADR accepts with its eyes open, because the alternative was a
bigger one: a child on a thread cannot be killed, and a child that panics shares the
session's process. The answers — a step-boundary stop, bounded tools, `catch_unwind`
turning a panic into an artifact — make the failure survivable and visible, and they
are weaker than a subprocess would be. That weakness is the price of not rewriting a
synchronous kernel into an async one for a feature the person asked to be off by
default.

The bet: control comes from *validation plus absence* — a closed roster, no
`spawn` in a child's tool list, no verbs registered without a roster — not from
prompt instructions asking the model to behave. Instructions are advisory; a tool
that does not exist is not.

## Alternatives rejected

- **`[[agents]]` inside the layered configuration profile.** Requires a profile
  field for every agent fact, cannot be mounted by an organization, and couples the
  roster's shape to configuration's layering. Declarations get their own files.
- **A JSON/YAML-only format without a body.** Loses the place where an agent is told
  what "done" means in its own terms, and loses the existing frontmatter reader.
- **A `mode` or `kind` field.** A name for an arrangement is a specification of an
  arrangement, and that is a scheduler in waiting.
- **Framework-side stopping conditions (`stop_when`, judge, convergence loop).**
  Moves the decision out of the plan and into code nobody reads. The person steers
  when two agents disagree; that is already how a session is steered.
- **Enforcing `may_message` one-way.** A one-way edge lets one agent interrupt
  another that cannot answer, which is an unbounded broadcast, not a conversation.
- **Subagents that can spawn subagents.** Not a policy to be configured — an absence
  of the tool.
- **Children as subprocesses.** It buys a hard kill and survival of a session crash,
  and costs a launcher, four flag surfaces, `--no-spawn`, a second configuration
  resolution, an artifact read back out of a second log, and an integration test
  against a real process for every guarantee this design makes. Revisit only if an
  operator needs the kill or the survival — the two reasons are stated so they can be
  argued with later, rather than rediscovered.
- **Worktrees in the first version.** They exist to let two writers write at once
  (ADR-0011 §1). Exclusion gives the same invariant — no two agents writing at once —
  without merge, conflict or a review surface, and the four verbs do not change when
  isolation is added later.
- **A lock alone, without the exclusive slot.** The lock binds cooperative file tools;
  a `shell` command writes where no lock can see it. Only "one write-capable child at
  a time" is airtight, so the lock is the second layer, not the guarantee.
- **Letting a child park on an approval.** A child has no human attached; parking
  turns a fan-out into a hang. Denial is recorded and the parent escalates.
- **Relaying every message through the parent's context.** Passive relay pushes every
  message into the orchestrator's context only to copy it back out; the control
  channel is already an authenticated door to a running turn (ADR-0023), so
  agent-to-agent messages ride it.

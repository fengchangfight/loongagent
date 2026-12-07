# Sessions and lineage: one file, one event tree, one parent edge

- **Up:** [design/README.md](README.md) · [04 System overview](../04-system-overview.md)
- **Authority:** [ADR-0003](../decisions/0003-jsonl-truth-sqlite-index.md) · [ADR-0014](../decisions/0014-session-export-import.md) · [ADR-0015](../decisions/0015-two-tree-levels.md)
- **Code:** `crates/server/src/lib.rs`, `crates/kernel/src/turn/session.rs`, `crates/eventlog/src/lib.rs`, `crates/cli/src/tui.rs`, `crates/tui-app/src/lib.rs`, `crates/tui-app/src/surface.rs`
- **Verify:** `cargo test -p loong-server -p loong-kernel -p loong-eventlog` · `./scripts/check.sh`

A **session** is one append-only JSONL file and one unit of work: attach, write token, cost,
permission binding, and listing all belong to it (ADR-0015). Inside the file, events carry
`id` and `parent_id`, which makes an **event tree** possible. Between files, a session may
name a parent, which makes **lineage** (ADR-0015). The code keeps those two levels apart by
building the second and only declaring the first. This document is the lifecycle view; the
record itself is owned by [events-storage.md](events-storage.md).

## 1. A session is its file

The file's name is the session's id. A fresh project mints `<id>.jsonl`; the legacy first
name `session.jsonl` is kept and answers to `default`, and later sessions are `<id>.jsonl`
in `~/.loongagent/projects/<project-slug>/`. A new id is eight characters from a clock and
the process, in an alphabet with the easily confused pairs removed. A project is a directory
and its slug carries a hash, so two checkouts do not share a conversation by accident. The
only other `.jsonl` there is the project's prompt history, `history.jsonl`
([surfaces.md](surfaces.md) §3): it holds prompts, not events, so listing, `resume`, fork,
delete and repair all skip it — one name, not a session.

A surface that is not the workspace may keep its conversations in a **drawer**: one named
folder under `projects/` instead of the workspace's own. The name is the whole mechanism —
`session.new`, `session.open` and `session.list` take the directory they work in, and a drawer
is another directory, so a drawer's list holds exactly the conversations kept there. The
reverse surface uses one drawer per study project, named `reverse-<project>-<hash>`: several
projects can live in one workspace, the workspace's directory is shared with the TUI and every
other surface, and a study's picker must show its own conversations and nothing else
([reverse-conversation.md](reverse-conversation.md) 「A project's sessions」). The drawer name
reaches the server child as `--session-drawer`, an internal flag beside `--control-fd`; a name,
never a path.

The server owns the open log for the session it serves. `session.new` asks the CLI's factory
for a fresh id and a fresh kernel, swaps `Server.kernel`, and resets `last_sent` and `turns`
so the new session's events are not streamed as the old session's past. `session.open` is the
same swap for a session that already exists, through the CLI's opener — the reverse page's
picker is its one caller, and the surface that offers it must have a way to say so; a server
without an opener refuses instead of inventing a session. The old log is kept in both cases.
`session.attach` reports the current id, schema version and `existing_events` (the log's
`last_seq`); `session.replay` reads the log again with `replay_lenient`, so a client that
joins late can render the past. The derived SQLite index is rebuilt from the log when the
kernel opens; it is never the thing the wire replays.

## 2. Inside: the event tree

Level 1 is **declared, validated and indexed, and production writes none of it**: `parent_id`
exists on the envelope and is checked when set, but `Kernel::append` always passes `None`, and
only tests pass a parent. A real session is a flat sequence — no path, no head, no retry
branch. The tree mechanics are owned by [events-storage.md](events-storage.md) §5.

## 3. Between: lineage

A child session references its parent instead of copying it, and `Kernel::lineage` plus
`Kernel::replay_history` stitch the ancestor prefix to the child's own events. The reference,
the replay, and the labels that mark inherited history are owned by
[events-storage.md](events-storage.md) §5. What this document owns is the lifecycle: two kinds of
child exist — `fork`, a person continuing a session, and `delegation`, an agent created with a
task by another agent ([multi-agent.md](multi-agent.md), ADR-0025). The schema's third origin,
`import`, still has no writer. A missing ancestor is fatal — the session names the chain and
refuses to open, because without its prefix it is inoperable (ADR-0014, ADR-0015).

## 4. Fork semantics

**`fork` and `delegation` differ in who continues, not in how the tree is written.** A fork is a
person picking up a session; a delegation is an agent created with a task, and its one event
records the parent, the point and the agent's name. Everything below about the event, the
`create_new` and the prefix applies to both.

`loongagent fork [ID] [--at SEQ]` is a CLI command, not a wire method. With no id it takes the
project's newest session. The fork point defaults to the parent's last event; `--at` accepts
an earlier `seq` and refuses zero or a number past the end. The child is created with
`create_new` in the parent's directory and receives exactly one event recording the parent
and the point. Nothing is copied: the child's effective context is the ancestor prefix plus
its own events, assembled by `replay_history`.

`loongagent delete ID` removes the whole **branch** — the session and every descendant —
because deleting a parent alone would leave children that refuse to open. It prints the
branch first, refuses a multi-session branch without `--force`, and by default refuses while
another process holds a session open (`--force` overrides; the check reads `/proc` and is
Linux-only), since unlinking a file a writer is appending to loses the conversation silently.

`loongagent repair [ID|PATH …] [--all] [--check]` is what a session that no longer opens needs
first. The damage is not a lost event but a lost *order*: a writer that replayed an earlier log
and then appended puts its block after the events it duplicates, and the strict reader refuses
the session from that line on ([events-storage.md](events-storage.md) §3). The repair replays
the lines in file order and gives every out-of-step line the `seq` — and the `e<seq>` id — that
its position asks for, so both blocks survive; a line the file holds twice carries nothing the
first copy did not, so it is dropped. The bytes before the rewrite are kept as
`<log>.broken-bak`, the lock is taken first (so an open session is refused rather than
rewritten underneath), and a log that sets `parent_id` is refused too, since renumbering would
move ids the tree names. The index beside the log needs nothing: it is rebuilt on the next
open. The context store does need dropping — it holds a byte offset into the old bytes — and
`loongagent context rebuild <id>` restores it. `--check` reports without writing, and exits
non-zero when something needs repair; `--all` sweeps the project's sessions — the prompt
history beside them is not one, so it is not swept.

## 5. Resume, retry, steer

| Action | What the code does | Session boundary |
|---|---|---|
| **Resume** | `loongagent resume [ID]` opens the existing log (`Kernel::open`), `replay_history` rebuilds the conversation, attach/replay refill the surface. | Same session. |
| **Retry** | In the TUI, `Alt+R` resends the last prompt to the model selected now. The history is kept: a resend is a new turn, not a rewind. | Same session, no new path. |
| **Steer** | In the TUI, `alt+enter` (or `/steer <text>`) hands the text to the turn that is running; the kernel applies it at its next step boundary. Plain `enter` queues the text instead: it runs as the next turn. | Same session, no new path. |

A bare `loongagent` (or `loongagent tui`) starts a fresh session. `loongagent reverse` does not:
a project opens the conversation bound in `.reverse/projects/<project>/session`, and every start
reopens it ([reverse.md](reverse.md) §5) — one of the several a project may keep on
`.reverse/projects/<project>/sessions`, which is what its page's picker lists
([reverse-conversation.md](reverse-conversation.md)). `loongagent --session ID|latest` or
`loongagent resume [ID]` opens an existing one, and `--session`/`--new` on `reverse` names the
one the project adopts. The other surfaces (`repl`, `run`, `web`,
`server`) still continue this project's newest session when nothing is named.

Leaving the TUI prints the way back — `session <id>` and `reopen:  loongagent resume <id>` — and
that id is the log on screen at that moment. `/new` starts a second log, so the id the process
opened with stops being the live one; the hint must name the session the run moved to, because
resuming the first would reopen a conversation the person had already left. The screen reports it
(`RunOutcome.session`, `crates/tui-app/src/surface.rs`) and `crates/cli/src/tui.rs` prints what it
is told instead of keeping its own copy of the id. `/new` also leaves the permission mode behind:
the next log carries no `permissions.relaxed` and its kernel starts at `ask`
([ADR-0022](../decisions/0022-god-mode-refuses-two-shapes.md) §1), so the `⚡ GOD` or `⚠ 免确认`
mark goes with the old kernel — a mark kept over a kernel that asks again is the one lie the
screen cannot afford — and one note says the relaxation did not follow, leaving `/yolo` or
`/god` one command away.

**Resume** is a disk read, not a process resume. A parked approval lives only in
`Kernel.pending` in memory, so a restarted process does not resume the question; the person
starts a new turn. The screen says that instead of asking: `session.attach` reports the request
its kernel actually holds (`pending_approval`), the client retires any question the log carries
that the kernel does not confirm, and the transcript gets one line naming it — otherwise the
replayed `approval.requested` looked like a question to answer, and answering it failed with
`-32602: out of order: no approval is pending`. `session.replay` is lenient by design, and the
kernel's own replay drives the conversation.

**Retry** keeps history because the evidence about what failed is the useful part. It sends
`PromptSubmit` again in the same session and adds a new user `message.appended`; it does not
create a path, a head, or a child session. ADR-0015's "retry creates a new path in the same
session" is vocabulary the code has not implemented. In the TUI, `Alt+R` refuses while a turn
is running.

**Steer** delivers a message to a turn already running. The worker loop is busy in
`client.submit_with`, so a steer cannot ride the wire: it goes through the same private
control channel `/yolo` uses — `steer "<json string>"` on the socketpair, a reader thread
on the server that only fills `Kernel.steer_request`, and the turn as the single writer of
the log. `Kernel::apply_requested_steer` takes it at a step boundary, after the stop and
stall checks, and records it as a plain user `message.appended`; that boundary is the only
place where no tool call is waiting for its result, and the message order a provider
requires would break anywhere else ([kernel-loop.md](kernel-loop.md) §5). A steer therefore
does not preempt a running tool — it arrives when that tool returns.

Delivery is exactly-once by construction: one mutex-guarded `pop_front` decides where a
text goes. Applied inside the turn, it is this turn's interjection; taken by
`Kernel::submit_with` before the next prompt, it is spoken first and the prompt follows.
Plain `enter` during a turn never refuses either: the text waits in the screen's queue and
runs as the **next turn**. An explicit stop (`Ctrl-C`) clears that queue, because a stop
that is followed by a turn starting itself is not a stop; a steer already handed to the
kernel cannot be recalled. Windows keeps the queued path only, as it does for `/yolo`.
[surfaces.md](surfaces.md) §3 owns the keys; [ADR-0023](../decisions/0023-steer-rides-the-control-channel.md)
decides why the channel carries this second intent, and
[steer-design.md](../superpowers/specs/2026-11-26-steer-design.md) owns the reasoning.

## 6. Export and import: decided, not built

ADR-0014 decides file-based continuity: `loongagent session export <id>` would write one
bundle containing the session's **complete** event tree, its **ancestor sessions** (required,
because a child references its parent's prefix), a manifest (schema version, ids, export
time, source workspace, git revision and dirty state, profiles, the plugin/MCP/skill
inventory), and optionally file-history snapshots. Import would verify the bundle, re-bind
the workspace, report dependency and revision mismatches, and grant nothing: approvals,
policy, credentials and resolved configuration never travel.

None of that exists in the code. `loongagent`'s usage lists no `session export` or
`session import`, the protocol declares no such method, and the fork record's schema names
`import` as an origin but nothing writes it. `docs/04-system-overview.md` names export/import
in its "decided, not yet built" list for the same reason. Copying a JSONL file by hand works
because the format is readable, but it is not the feature: there is no bundle, no checksum,
no manifest, no collision handling, and no import-time warning. The local index is rebuilt
from whatever log is opened, so a copied log remains usable; a copied **child** still needs
its ancestors.

## 7. The shape

```mermaid
flowchart TB
    subgraph A["session a1b2 — one JSONL file"]
        A1["e00000001 message.appended"]
        A2["e00000002 tool.call"]
        A3["e00000003 tool.result"]
        A1 --> A2 --> A3
    end
    subgraph B["session c3d4 — a child file"]
        B1["e00000001 fork record<br/>parent a1b2 · through 3"]
        B2["e00000002 message.appended"]
        B1 --> B2
    end
    L1["level 1 — event tree<br/>parent_id declared and indexed;<br/>production writes null"]
    L2["level 2 — lineage<br/>child references the parent prefix;<br/>nothing is copied"]
    R["replay: ancestor prefix, then the child's own"]
    L1 -.-> A
    L2 -.-> B
    R -.-> B
    A -.->|"reference, not copy"| B1
```

## 8. Known gaps

- **Level 1 has no production writer.** `parent_id` is declared and indexed, but production
  appends `None`; the tree mechanics are [events-storage.md](events-storage.md) §5, and
  paths, heads and retry branches do not exist.
- **Only fork creates a child session.** `delegation` and `import` are named in the
  schema and unused; subagents are not built.
- **Fork is CLI-only.** There is no `session.fork` wire method, so a remote surface cannot
  branch a session.
- **Export/import is a decision.** No command, no bundle format, no checksum, no import
  path; the only continuity today is moving the file by hand.
- **Resume does not restore a parked approval.** `Kernel.pending` is in memory only, so the
  attach result reports no pending question and the client says the old one expired rather than
  offering it.

## 9. Where to read next

- [ADR-0003](../decisions/0003-jsonl-truth-sqlite-index.md) — why the JSONL log is the truth
  and SQLite is derived.
- [ADR-0014](../decisions/0014-session-export-import.md) — the bundle, its required
  ancestors, and why authority never travels.
- [ADR-0015](../decisions/0015-two-tree-levels.md) — the two levels and the vocabulary
  ("path", "head", "branch").
- [events-storage.md](events-storage.md) — the envelope, the append path, the index, and the
  storage-side account of both levels.
- `crates/kernel/src/turn/session.rs` — `lineage` and `replay_history`, the two functions
  that make a child runnable.
- `crates/cli/src/session.rs` — `fork`, `delete`, `resume`, and the branch arithmetic. The flow is [resume-fork.md](flows/resume-fork.md).

# Challenge — debate-driven design document enhancement

- **Up:** [README.md](README.md)
- **Authority:** [ADR-0025](../decisions/0025-multi-agent-roster.md)
- **Code:** `crates/challenge/src/`, `crates/cli/src/challenge.rs`
- **Verify:** `cargo test -p loong-challenge && cargo test -p loongagent --test challenge_cmd`

## Purpose

`loongagent challenge` starts a dedicated local web service whose single job is
to sharpen one markdown design document. Two declared agents — a **challenger**
that attacks the document's logical completeness, and a **designer** that
rewrites it in response — take turns under the driving of the program, not of
either model. The human reviews after every half-round and decides whether to
continue, add a follow-up question, or accept the challenger when it proposes
to stop.

The shape follows `crates/kb`: one command, one port, one page, its own data
directory beside the workspace.

## Why the program, not the model, runs the rounds

ADR-0025 refuses orchestration inside the kernel: a roster is a value, not a
scheduler, and no configuration may encode "debate until done". Challenge keeps
that line. The kernel sees exactly what it already knows — one parent session
with a two-agent roster, four verbs (`spawn`, `collect`), one writer at a time
under the workspace lease. The round loop, the waiting-for-the-human gate, and
the decision to stop live in `crates/challenge`, which is the surface, not the
kernel. Nothing about the kernel changes for this feature.

## Entry points

Two ways in, both ending on the same page:

- `loongagent challenge <doc.md>` — read the file (must exist, must be
  markdown by extension `.md`/`.markdown`), start the service, create a session
  pre-loaded with that document, and run round one's challenger half
  immediately.
- `loongagent challenge` — start the service; the page offers two ways to
  begin: pick a markdown file the server can reach (the page asks for an
  absolute path), or paste markdown into a textarea.

In both cases the original document is **never modified**. On session creation
the content is copied into the session's own directory and only the copy is
ever shown to, or written by, an agent.

Flags: `--port N` (default 3311, kb uses 3310), `--host ADDR` (default
`127.0.0.1`; a reachable address requires `--user` + `--password`, the same
rule as kb's spec §8.1), `--max-rounds N` (default 20), `--model NAME` (model
both agents use; default comes from the profile), `--level
weak|medium|strong` (default `medium`; shapes the challenger's tone exactly as
in the reference project's prompts).

## Session layout

Everything a run produces lives under the workspace's
`.loongagent-challenge/` directory, which is gitignored:

```
.loongagent-challenge/
  sessions/<id>/            # one per challenge session
    session.json            # metadata: title, source path, level, max_rounds,
                            #   status, created/updated timestamps
    original.md             # the document as imported, never written again
    design.md               # the working copy both agents read; designer writes
    rounds/<n>-challenge.json   # challenger artifact of round n
    rounds/<n>-design.diff      # unified diff applied in round n (empty if none)
    events.jsonl            # every half-round event, for the log download
    kernel/
      parent.jsonl              # the parent kernel session log
      children/                 # one log per spawned agent, from spawn_child
  rosters/<id>/             # the materialized roster for the session
    challenger.md
    designer.md
```

`session.json` `status` is one of `pending` (imported, nothing run yet),
`running` (an agent is working), `awaiting_human` (a half-round finished and
the page is waiting), `completed` (human accepted the close-out or the round
cap was reached and the human confirmed), `interrupted` (the service stopped
mid-run; resumable).

**Resume.** On startup the service lists every session directory. A session in
`running` state cannot be running — its worker died with the process — so it is
presented as `interrupted`, and opening it offers "continue from the last
completed half-round". State is reconstructed from `design.md` plus the round
files; kernel logs are evidence, not state.

## The roster

Both agents are generated per session and written to `rosters/<id>/` so the
materialized roster is inspectable and the fingerprint the kernel records
points at real files.

- **challenger**: read-only tools. Task per round: the current `design.md`
  (pasted into the task text), the unresolved items from every previous round,
  and any follow-up the human typed. Its `finish` call carries the verdict:
  `summary` is the prose challenge ending with a score line
  `completeness: N/10`, and `open_items` is the unresolved list. When it judges
  the document complete, `summary` ends with the sign-off phrase
  `READY TO CLOSE` and `open_items` is empty — the page turns this into the
  "challenger proposes to stop" banner. The program never parses semantics
  beyond that one phrase; the human decides.
- **designer**: file tools plus shell, so it can rewrite `design.md`. Task per
  round: the round's challenge (challenger `summary` + `open_items` + human
  follow-up) and an explicit instruction to edit `design.md` in place. The
  kernel's workspace for the whole session is the session directory, so the
  write lease covers exactly that directory and nothing else.

The parent kernel session runs with `no_human` — approvals cannot be answered
from the challenge page, and both agents are shaped to need none: the
challenger only reads inside the workspace, the designer only writes inside it.

## The round loop

The loop is a state machine in `crates/challenge`, one worker task per running
session, broadcasting progress over SSE:

1. Spawn the challenger on the parent kernel (created with the session roster
   and the model factory, the way `crates/cli/src/server.rs` builds any
   kernel), `collect` its artifact, persist `rounds/<n>-challenge.json`, and
   enter `awaiting_human`.
2. The human chooses on the page: **continue**, **add follow-up and continue**,
   or **accept stop** (enabled when the challenger signed off, or always as
   "finish now").
3. On continue: spawn the designer, `collect`, diff `design.md` against its
   previous content into `rounds/<n>-design.diff`, and go to 1 with `n+1` —
   unless `n` reached `--max-rounds`, in which case the session enters
   `awaiting_human` with a "round cap reached" notice instead of spawning the
   next challenger.
4. Accept stop marks the session `completed`. Nothing is written back; the
   latest `design.md` is downloaded from the page.

Stopping the service mid-half-round leaves the session `interrupted`; see
Session layout for resume.

## The page

A single static page, following the reference project's layout: a session
sidebar (list, status chips, delete), a header with the download button for
the current `design.md` and a log-download button for the session's
`events.jsonl`, and a main column.

The main column is the conversation: alternating challenger and designer
messages, each showing its round number. The designer message carries its
diff, rendered inline, collapsible. A system message marks every human
decision (continue, follow-up text, accept, cap reached). While an agent runs,
a thinking bubble shows which agent and round; it is fed by the SSE stream.

Below the conversation, when the session is `awaiting_human`, the decision
bar: the challenger's score and open-items list restated, a follow-up text
box, and the buttons **continue**, **continue with follow-up**, **accept
stop**. When the challenger signed off, a banner says so and the accept button
is emphasised — never automatic.

## What is deliberately not here

- **No Milvus-style knowledge base.** The reference project injects retrieved
  background into both prompts; this version feeds only the document itself
  and prior rounds.
- **No write-back.** The original file is input, never output. The enhanced
  document leaves as a download.
- **No semantic judgement in code.** Scores, open items and the sign-off
  phrase are the challenger's words, displayed; only the human's click moves
  the machine.
- **No kernel changes.** Everything above is `crates/challenge`, one CLI
  module, and the roster files it writes.

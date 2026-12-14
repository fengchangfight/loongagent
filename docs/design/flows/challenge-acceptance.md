# Flow: accepting `loongagent challenge` by hand

- **Up:** [challenge.md](../challenge.md)
- **Authority:** [ADR-0025](../../decisions/0025-multi-agent-roster.md)
- **Code:** `crates/challenge/src/`, `crates/cli/src/challenge.rs`
- **Verify:** `cargo test -p loong-challenge -p loongagent --test challenge_cmd` · `./scripts/check.sh`

This is the manual acceptance walk for the debate surface. The automated gates
prove the plumbing (store, roster, spawn/collect, routes, one scripted round);
they cannot prove a real model challenges well or that the page is comfortable
to drive. Run these steps once against a real endpoint. Each step says what to
do and what good looks like, so a failure is a clear "this step", not a vague
"it didn't work".

## 0. Setup

From the repository root, with a configured profile (`loongagent setup` done,
a working `[[models]]` entry):

```bash
cargo build -p loongagent
# A throwaway document to sharpen; anything with a few real claims works.
cat > /tmp/demo-design.md <<'MD'
# Cache layer

We add an in-memory cache in front of the database to cut latency.
It holds recent query results. Reads hit the cache first.
MD
```

## 1. Start with a document

```bash
./target/debug/loongagent challenge /tmp/demo-design.md
```

Good: it prints `challenge: opened /tmp/demo-design.md as session <id>`, then
`serving on http://127.0.0.1:3311`, and stays running. Open
`http://127.0.0.1:3311` — the sidebar lists the session titled "Cache layer",
status chip `running`, and the main column shows a thinking bubble.

If it instead errors `no model configured`: the profile has no `[[models]]`;
run `loongagent setup` or pass `--model <name>`.

## 2. Watch one round land

Within a minute or two the thinking bubble clears and the conversation shows
two messages: a **challenger** message (the critique, ending in a
`completeness: N/10` line) and a **designer** message (its diff, rendered as
green/red lines, collapsible). The status chip becomes `awaiting human`, and
below the conversation the decision bar appears: the score, the unresolved
count, a follow-up box, and **Continue** / **Accept & finish**.

Good: the critique is specific to the document (it should notice the cache has
no invalidation story), the diff shows `design.md` actually changed, and the
score is a number 0–10.

## 3. Drive a second round with a follow-up

Type in the follow-up box: `How does the cache stay consistent after a write?`
and click **Continue**. The decision bar hides, the thinking bubble returns,
and a second challenger + designer pair lands, marked round 2.

Good: round 2's critique engages your follow-up, the diff renders, and the
round counter in each message advances.

## 4. Accept the stop

Keep clicking **Continue** (or follow up) until the challenger's message ends
with `READY TO CLOSE` — or decide you've seen enough. When `READY TO CLOSE`
appears, a green banner shows above the conversation: *The challenger proposes
to stop*. Click **Accept & finish**.

Good: the chip becomes `completed`, a system message records the accept, and
the decision bar disappears. Nothing else runs — the loop stopped on your
click, not on the model's word.

## 5. Download the result

Click **Download design.md**. The file is the enhanced document — original
sections kept, gaps filled across the rounds. Click **Download log** for the
session's `events.jsonl`.

Good: the downloaded `design.md` differs from `/tmp/demo-design.md` and is
coherent. And the original is untouched:

```bash
diff /tmp/demo-design.md .loongagent-challenge/sessions/<id>/original.md   # no output
```

## 6. Resume after a restart

Stop the service (Ctrl-C) while a session is `awaiting human` or mid-round,
then start it again (`./target/debug/loongagent challenge`). Reopen the
session.

Good: it reappears — a session cut mid-round shows `interrupted` — and offers
to continue from the last completed half-round without re-running work already
done. The round files under `.loongagent-challenge/sessions/<id>/rounds/`
match what the page shows.

## 7. Paste instead of a file

Start bare (`./target/debug/loongagent challenge`), paste markdown into the
sidebar's textarea, click **New challenge**.

Good: a new session starts round one from the pasted text, exactly as the file
path did.

## 8. Clean up

```bash
rm -rf .loongagent-challenge /tmp/demo-design.md
```

The directory is derived state (working copies, round artifacts, kernel logs);
deleting it loses nothing the page hadn't already let you download.

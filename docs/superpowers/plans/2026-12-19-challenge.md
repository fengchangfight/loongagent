# Challenge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `loongagent challenge` — a dedicated local web service that debates one markdown design document into shape with two rostered agents (a read-only challenger and a writing designer), gated by a human decision after every half-round.

**Architecture:** A new `crates/challenge` crate, shaped after `crates/kb`. The CLI parses args and hands the prepared session store plus model factory to `loong_challenge::run`, which serves one axum page on its own port. Rounds are driven by the program over one parent kernel session (`spawn_child`/`collect_child`), never by either model; the human's click is the only thing that advances the loop. The original document is never modified — agents work on a copy inside `.loongagent-challenge/<id>/`.

**Tech Stack:** Rust, tokio, axum 0.8, serde_json, `similar` (diffs), the existing `loong-kernel` `spawn_child`/`collect_child` and `loong-roster` declaration format. No new external services; no Milvus.

**Spec:** [docs/design/challenge.md](../../design/challenge.md)

## Global Constraints

- Every `.rs` file opens with the `//!` module contract (`Purpose`/`Serves`/`Design`/`Upstream`/`Downstream`/`Verify`); `Design` names `` `docs/design/challenge.md` ``. Every item carries its doc block per AGENTS.md. `scripts/check-modules.py` must pass.
- No kernel changes. Everything lives in `crates/challenge`, `crates/cli/src/challenge.rs`, the roster files the service writes, and the CLI gate test.
- Default port **3311** (kb uses 3310), default host `127.0.0.1`, default `--max-rounds 20`, default `--level medium`.
- Data root: `<cwd>/.loongagent-challenge/` — add it to `.gitignore`.
- The original document is read once into `original.md`; only `design.md` (a copy) is ever shown to or written by an agent.
- The program never parses semantics beyond the challenger's sign-off phrase `READY TO CLOSE` and the score line `completeness: N/10`. Stopping is the human's click.
- TDD: write the failing test, watch it fail, implement, watch it pass, commit.

## Review Focus

- A document path that does not exist, is not `.md`, or is unreadable must fail the CLI with a clear message before any server starts (Task 6 test).
- Pasted markdown and a picked file must land in the same `design.md`/`original.md` shape (Task 3 test).
- A session whose service died mid-half-round must reopen as `interrupted` and offer resume from the last completed half-round, never re-running a finished step (Task 5 test).
- The designer's edit that changes nothing must still close the round with an empty diff, not an error (Task 4 test).
- The challenger's `summary` without a `READY TO CLOSE` phrase must never enable the accept banner; the phrase with a non-empty `open_items` still shows them (Task 5 test).

---

### Task 1: Crate scaffold and CLI wiring

**Files:**
- Create: `crates/challenge/Cargo.toml`, `crates/challenge/src/lib.rs`
- Modify: `Cargo.toml` (workspace members + `[workspace.dependencies]`), `crates/cli/Cargo.toml`, `crates/cli/src/main.rs`, `crates/cli/src/challenge.rs`
- Test: `crates/cli/tests/challenge_cmd.rs`

**Interfaces:**
- Consumes: the CLI dispatch pattern in `crates/cli/src/kb.rs`; `crates/cli/src/server.rs`'s model-set assembly.
- Produces: `loong_challenge::SessionOptions` and `loong_challenge::run(opts) -> Result<(), String>` (a stub that prints and exits for now); the `challenge` subcommand in the CLI.

- [ ] **Step 1: Write the failing test**

`crates/cli/tests/challenge_cmd.rs` asserts `cargo run -p loongagent -- challenge --help` exits 0 and prints usage containing `--port`, `--max-rounds`, `--level`, `--model`. (Mirror `crates/cli/tests/kb_cmd.rs`.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loongagent --test challenge_cmd` → FAIL (no such subcommand).

- [ ] **Step 3: Scaffold the crate and subcommand**

`crates/challenge/Cargo.toml`: name `loong-challenge`, deps `tokio` (full), `axum` 0.8, `serde`, `serde_json`, `anyhow`, `async-trait`, `similar` (workspace), `loong-kernel`, `loong-roster`, `loong-config`, `loong-schema`, `loong-providers`, `loong-ledger`. `lib.rs` holds the module contract and a stub `run`. `crates/cli/src/challenge.rs` parses args into `SessionOptions` and calls `loong_challenge::run`, mirroring `kb.rs`. Wire `challenge` into `crates/cli/src/main.rs` help text and dispatch. Register the crate in `Cargo.toml` members and `[workspace.dependencies]`, and in `crates/cli/Cargo.toml`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loongagent --test challenge_cmd` → PASS.

- [ ] **Step 5: Commit**

`feat(challenge): scaffold crate and CLI subcommand`

---

### Task 2: Session store

**Files:**
- Create: `crates/challenge/src/store.rs`
- Test: `crates/challenge/src/store.rs` (`#[cfg(test)]`)

**Interfaces:**
- Consumes: nothing from earlier tasks beyond the crate.
- Produces: `Store { root: PathBuf }` with `create(&self, source: Source) -> Result<Session>`, `list(&self) -> Result<Vec<SessionMeta>>`, `get(&self, id) -> Result<Session>`, `delete(&self, id)`, `update_status(&self, id, Status)`, and `Source::{File(PathBuf), Paste(String)}`. `Session` exposes `meta: SessionMeta` and `dir: PathBuf`; `SessionMeta { id, title, source_path, level, max_rounds, status, created_at, updated_at }`. `Status::{Pending, Running, AwaitingHuman, Completed, Interrupted}`.

- [ ] **Step 1: Write the failing test**

In `store.rs` tests: `create` from `Source::File` writes `original.md` == `design.md` == file bytes and a `session.json` with `status: "pending"`; `create` from `Source::Paste` does the same from the string; `list` returns both; `update_status` flips and bumps `updated_at`; a nonexistent path passed as `Source::File` errors with a message naming the path.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loong-challenge store` → FAIL (no `Store`).

- [ ] **Step 3: Implement `store.rs`**

`Store::open(root)` creates the dir. `create` makes `sessions/<id>/` (id = `YYYYMMDDHHMMSS-<6 random alnum>`), writes `original.md`, copies to `design.md`, writes `session.json`, creates `rounds/` and `kernel/children/`. Status serialized snake_case. Title = first markdown `#` heading else source filename else "untitled".

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loong-challenge store` → PASS.

- [ ] **Step 5: Commit**

`feat(challenge): session store`

---

### Task 3: Roster generation

**Files:**
- Create: `crates/challenge/src/roster.rs`
- Test: `crates/challenge/src/roster.rs` (`#[cfg(test)]`)

**Interfaces:**
- Consumes: `loong_roster::{Declaration, DeclarationTools, ExecutionContext}`.
- Produces: `write_roster(dir, level: Level, cwd_display: &str) -> Result<()>` writing `challenger.md` and `designer.md`; `Level::{Weak, Medium, Strong}` with `as_str()`. The declarations carry the prompt text (below) so later tasks only call `write_roster`.

- [ ] **Step 1: Write the failing test**

`write_roster` writes both files; each parses via `loong_roster::parse_declaration`; challenger declares `file` read-only (`read`/`grep`/`glob`), designer declares `file`+`shell`; the challenger's prompt contains the level's tone line and the instruction to end `finish.summary` with `completeness: N/10` and, only when done, `READY TO CLOSE`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loong-challenge roster` → FAIL.

- [ ] **Step 3: Implement `roster.rs`**

Two `prompt` bodies adapted from the reference project's `agents.py`. Challenger system prompt per level (weak = constructive/gentle, medium = thorough/analytical, strong = relentless/adversarial), plus the completion-assessment block instructing a `/10` score, unresolved items into `open_items`, and `READY TO CLOSE` as the sign-off. Designer prompt: expert design-doc author, rewrite `design.md` in place to resolve the round's challenge without losing sound content, then `finish` with a summary of what changed.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loong-challenge roster` → PASS.

- [ ] **Step 5: Commit**

`feat(challenge): per-session roster generation`

---

### Task 4: Round driver

**Files:**
- Create: `crates/challenge/src/driver.rs`
- Test: `crates/challenge/src/driver.rs` (`#[cfg(test)]`)

**Interfaces:**
- Consumes: `Store`/`Session` (Task 2), `write_roster` (Task 3), `Kernel::child_config`, `Kernel::spawn_child`, `Kernel::collect_child` (kernel).
- Produces: `Driver::run_challenger(&mut self) -> Result<ChallengerOutcome>` and `Driver::run_designer(&mut self, challenge_text: &str) -> Result<DesignerOutcome>`. `ChallengerOutcome { summary, open_items, score: Option<u8>, signed_off: bool }`. `DesignerOutcome { summary, diff: String }`. Also `parse_challenger(summary, open_items) -> ChallengerOutcome` (pure, unit-tested without a kernel).

- [ ] **Step 1: Write the failing test**

`parse_challenger` extracts `score` from a `completeness: 7/10` line and sets `signed_off` only when `READY TO CLOSE` appears; a summary lacking the phrase yields `signed_off == false` even with empty `open_items`. Also a test that an unchanged `design.md` diff is an empty string (designer outcome with no edit is not an error).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loong-challenge driver` → FAIL.

- [ ] **Step 3: Implement `driver.rs`**

`Driver::new(session, models_factory)` builds one parent `Kernel` via `Kernel::child_config`-style construction: cwd = session dir, `no_human`, roster loaded from `rosters/<id>/`, model factory set. `run_challenger` builds the task text (current `design.md`, all prior `open_items`, human follow-up), spawns `challenger`, collects, persists `rounds/<n>-challenge.json`, appends to `events.jsonl`, returns the parsed outcome. `run_designer` snapshots `design.md`, spawns `designer` with the challenge text, collects, computes the unified diff with `similar`, writes `rounds/<n>-design.diff`, appends to `events.jsonl`. Round number = count of existing `*-challenge.json` + 1.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loong-challenge driver` → PASS. (Parsing and diff tests run without a model; the spawn path is exercised in Task 6's integration test with a stubbed factory.)

- [ ] **Step 5: Commit**

`feat(challenge): round driver over spawn/collect`

---

### Task 5: Web service

**Files:**
- Create: `crates/challenge/src/web.rs`
- Test: `crates/challenge/src/web.rs` (`#[cfg(test)]`, using `axum::Router` + `tower::ServiceExt::oneshot`)

**Interfaces:**
- Consumes: `Store` (Task 2), `Driver` (Task 4), `AuthConfig` pattern from `crates/kb/src/web.rs`.
- Produces: `serve(opts) -> Result<()>` binding the listener; routes `GET /` (page), `GET /api/sessions`, `POST /api/sessions` (json `{source: {path}|{paste}, level, max_rounds}`), `GET /api/sessions/{id}`, `POST /api/sessions/{id}/start`, `POST /api/sessions/{id}/decide` (json `{action: continue|follow_up|accept, text?}`), `DELETE /api/sessions/{id}`, `GET /api/sessions/{id}/design.md` (download), `GET /api/sessions/{id}/log`, `GET /api/sessions/{id}/events` (SSE).

- [ ] **Step 1: Write the failing test**

Route tests with a temp store: `POST /api/sessions` with a paste creates a `pending` session; `GET /api/sessions` lists it; `GET .../design.md` returns the pasted content with `Content-Disposition: attachment`; `DELETE` removes it; the auth middleware 401s without credentials when a user is set.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loong-challenge web` → FAIL.

- [ ] **Step 3: Implement `web.rs`**

Follow `crates/kb/src/web.rs`: same `AuthConfig`, same listener/bind/print, same middleware shape. A `SessionManager` holds the `Store` and a map of session-id → broadcast sender for SSE. `start` and `decide` spawn the driver half-rounds on tokio tasks, flip status to `running`, and on completion set `awaiting_human` (or `completed` on accept / cap) and broadcast. A `running` session found on startup is reported as `interrupted`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loong-challenge web` → PASS.

- [ ] **Step 5: Commit**

`feat(challenge): web service and routes`

---

### Task 6: Page and end-to-end

**Files:**
- Create: `crates/challenge/static/index.html`
- Modify: `crates/challenge/src/web.rs` (serve the page), `crates/challenge/src/lib.rs` (real `run`)
- Test: `crates/cli/tests/challenge_cmd.rs` (extend), `crates/challenge/tests/e2e.rs`

**Interfaces:**
- Consumes: every route from Task 5; the reference project's `src/static/index.html` for layout.
- Produces: the working `loongagent challenge [doc.md]` command; an e2e test that drives a full round against a stubbed model factory.

- [ ] **Step 1: Write the failing test**

`crates/challenge/tests/e2e.rs`: with a model factory stub whose challenger returns a fixed `finish` artifact and whose designer appends a line to `design.md`, `POST` a paste session, `start`, then `decide continue`, and assert the session reaches `awaiting_human`, `rounds/1-challenge.json` and `rounds/1-design.diff` exist, and the SSE stream emitted the half-round events. Extend `challenge_cmd.rs`: `challenge missing.md` exits non-zero naming the path; `challenge doc.txt` exits non-zero (not markdown).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p loong-challenge --test e2e` → FAIL.

- [ ] **Step 3: Implement the page and `run`**

Port `index.html` from the reference project: session sidebar with status chips, header with design.md + log download buttons, conversation column (challenger/designer/system messages, inline collapsible diff), decision bar (score, open items, follow-up box, continue / continue-with-follow-up / accept-stop) shown when `awaiting_human`, sign-off banner when the challenger proposed to stop, thinking bubble fed by SSE. `lib.rs::run` opens the store at `<cwd>/.loongagent-challenge`, builds the model factory like `cli/src/server.rs`, optionally pre-creates a session from the doc arg, and serves. Add `.loongagent-challenge/` to `.gitignore`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p loong-challenge --test e2e && cargo test -p loongagent --test challenge_cmd` → PASS.

- [ ] **Step 5: Commit**

`feat(challenge): page and end-to-end round`

---

### Task 7: Contracts, crate map, and the gates

**Files:**
- Modify: `crates/challenge/src/*.rs` (contracts), `crates/challenge/Cargo.toml` (crate Purpose comment), `docs/crate-map.md` (regenerate)
- Test: `crates/cli/tests/challenge_cmd.rs`

**Interfaces:**
- Consumes: all of the above.
- Produces: a green `scripts/check.sh`.

- [ ] **Step 1: Write the failing test**

Confirm `crates/cli/tests/challenge_cmd.rs` is named in the module contracts and its test count matches; run the module checker to see what it flags.

Run: `python3 scripts/check-modules.py` → note failures.

- [ ] **Step 2: Fill contracts**

Add/complete the `//!` module contract on every `crates/challenge` file (`Design: docs/design/challenge.md`, `Verify` naming the real commands) and the item doc blocks. Add the crate's `Purpose:` comment to `Cargo.toml`. Regenerate `docs/crate-map.md`.

- [ ] **Step 3: Run the gates**

Run: `python3 scripts/check-modules.py && python3 scripts/check-docs.py && scripts/check.sh` → all green.

- [ ] **Step 4: Commit**

`chore(challenge): contracts, crate map, gates`

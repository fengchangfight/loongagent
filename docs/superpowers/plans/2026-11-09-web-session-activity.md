# Web session activity (running state, steering, stop) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the web session list, composer spinner/Stop button, mid-turn steering, and Stop action reflect real work in flight (Doubao-style activity), fixing the false green dot and the missing Stop button.

**Architecture:** `docs/design/web-session-activity.md` is the owning design. Each child in `State.workspaces[].children` gains a shared `activity` record (`Arc<Mutex<ChildActivity>>`: `busy`, `approvals`, `steer` closure). The surface broadcasts a surface-local `session.activity` event to every open WebSocket connection when activity changes and includes `busy`/`awaiting_approval` in `session.tree` / `session.open` / `session.attach`. `app.js` treats `session.activity` as authoritative for `busy`, keeps steering on the fd-3 control channel, and renders Doubao-style row spinners plus a solid red Stop button.

**Tech Stack:** Rust (`loong-web`, `loong-cli` / `loongagent`), vanilla JS (`crates/web/src/app.js`, `style.css`, `index.html`), Node (`node crates/web/tests/session_activity_test.js` run from a Rust `#[test]`).

---

### Task 1: `SteerChannel` plumbing (`loong-tui`/`loong-cli` → `Started` → `Child`)

**Files:**
- Modify: `crates/cli/src/tui.rs` (`ChildTransport::steer_channel`)
- Modify: `crates/cli/src/web.rs` (`Portal` gains `steer: Option<SteerChannel>`; `make_session` populates it from `start_child`)
- Modify: `crates/web/src/lib.rs` (`pub type SteerChannel`, `Started` gains `pub steer: Option<SteerChannel>`; test helpers construct `Started` with `steer: None` or test closures)

- [ ] **Step 1: Write the failing test**
  In `crates/cli/src/tui.rs` (or `crates/cli/src/web.rs` tests): create a `ChildTransport` over a pair of `UnixStream`s (or factor `steer_channel` as a method on `ChildTransport` that calls `steer(&self.control, text)`) and assert `steer_channel()( "补充说明" )` writes `{"op":"steer","text":"补充说明"}` (matching the existing `steer` JSON format in `ask_steer`) to the control stream.
- [ ] **Step 2: Run test to verify it fails**
  Run: `cargo test -p loongagent --lib tui::tests::steer_channel`
  Expected: compile failure / `no method named steer_channel found for ChildTransport`.
- [ ] **Step 3: Write minimal implementation**
  In `crates/cli/src/tui.rs` add `pub fn steer_channel(&self) -> Option<SteerFn>` reading `self.control` (only `#[cfg(unix)]` on UnixStream; on non-unix return `None`). Move the closure logic from `spawn` into a shared helper `steer(control: &Option<Arc<Mutex<UnixStream>>>, text: &str)` so `spawn` and `steer_channel` share one implementation.
  In `crates/web/src/lib.rs` define:
  ```rust
  /// Purpose: Send one steering line to a running child's control channel.
  pub type SteerChannel = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
  ```
  Add `pub steer: Option<SteerChannel>` to `Started`. Update `Portal` and `make_session` in `crates/cli/src/web.rs` to carry `steer: portal.steer` into `Started`. Fill `steer: None` in all `Started { ... }` literals in `crates/web/src/lib.rs` and `crates/web/src/app.rs` test modules (unless a test needs a mock steer).
- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p loongagent --lib` and `cargo test -p loong-web --no-run`

---

### Task 2: Per-child `activity` record, `approval.respond` busy tracking, and `session.activity` broadcast

**Files:**
- Modify: `crates/web/src/app.rs`

- [ ] **Step 1: Write the failing tests**
  Add tests in `crates/web/src/app.rs` test module (using existing `TestState` / mock `Session` helpers — inspect them first):
  1. `approval_respond_marks_child_busy_while_resumed_turn_runs`: mock session whose `exchange` for `approval.respond` blocks on a channel; start `forward` for `approval.respond`; assert `session.tree` reports `busy: true` and `session.activity` with `running: true` was written to the outbox/connections; unblock exchange; assert `busy: false` and `session.activity` `running: false`.
  2. `prompt_submit_and_approval_activity_reaches_other_tabs`: two outboxes connected (simulate second tab by draining second connection's socket or exposing `broadcast_activity(state, session_id, busy, awaiting_approval)` taking `&[(socket...)]` — better: store a `hub: Arc<Mutex<Vec<Sender<String>>>>` or write via the existing `State` mechanism used for `stats` broadcasts). First inspect how `app.rs` shares lines across tabs today (`fan-out` mentioned in `web-surface.md`) and reuse that exact fan-out path so `session.activity` reaches every open tab.
  3. `busy_child_finds_approval_respond_child`: `busy_child(state, Some(sid))` finds the child while `activity.busy` is true during `approval.respond`.
- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p loong-web approval_respond_marks_child_busy`
- [ ] **Step 3: Implement `ChildActivity` and broadcast**
  - Define:
    ```rust
    /// Purpose: Live activity state of one session's server child, shared with turn threads.
    pub struct ChildActivity {
        pub busy: bool,
        pub approvals: usize,
        pub steer: Option<SteerChannel>,
    }
    ```
    Put `pub activity: Arc<Mutex<ChildActivity>>` on `Child` (alongside existing fields; remove or keep `busy: Option<String>` only where still used as label — prefer replacing reads of `child.busy.is_some()` in `session.tree` / `busy_child` with `activity.busy`). Keep `set_busy` helpers updated to lock `activity` and emit `session.activity` to all connected sockets (inspect the existing fan-out mechanism in `app.rs`/`lib.rs` and use it).
  - Track `approvals` from `approval.requested` (`params.request_id` or `data.request_id` — check `approval.requested` event shape in `app.js`: `data.request_id`) and `approval.decided` events inside `exchange_turn`'s sink (also forwarded to the tab outbox). Never let `approvals` go below 0.
  - In `forward`, treat `"approval.respond"` like `"prompt.submit"` for setting `busy = true` (label `"approval.respond"`), and clear `busy` when `exchange_turn` returns. In `exchange_turn`, compute `awaiting_approval = activity.approvals > 0` on each notification and include it in `session.activity` (`running: true, awaiting_approval: true`) so sidebars can show the amber dot immediately when an approval pops up, and back to normal spinner when decided.
  - `session.tree`: emit `"running": live.is_some()` (child open) and `"busy": activity.busy`, `"awaiting_approval": activity.busy && activity.approvals > 0`. (Frontend uses `busy` for activity, never `running` for the dot.)
  - `session.open` / `session.attach` responses: include `"busy": activity.busy`, `"awaiting_approval": ...` for the child's session_id (see `session.attach` result — if it currently returns `{}` or a replay, include `busy` where `app.js` reads it; simpler: `session.tree` is always fetched and merged into `s.busy` in `app.js`).
- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p loong-web`

---

### Task 3: `session.steer` surface method

**Files:**
- Modify: `crates/web/src/app.rs`

- [ ] **Step 1: Write the failing tests**
  - `session_steer_writes_to_child_steer_channel_without_locking_bridge`: create a `Child` whose `session` mutex is *already locked* (simulating a running turn) and whose `activity.steer` records the text into an `Arc<Mutex<Vec<String>>>`; call `handle_surface_method` (the entry `handle_line` uses, inspect signature — likely `dispatch_surface(state, tab_id, method, params)`); assert it returns `{ ok: true }` and recorded `["补充一下"]` without touching the bridge lock.
  - `session_steer_without_live_child_errors`: unknown `session_id` → JSON-RPC error, never panics, never locks other sessions.
  - `session_steer_with_no_channel_errors`: `steer: None` → error containing `cannot steer` / clear Chinese reason or English reason mapped in frontend.
- [ ] **Step 2: Run tests to verify they fail**
- [ ] **Step 3: Implement `session.steer`**
  Add `"session.steer"` to `dispatch_surface`'s own-handled methods (alongside `session.tree`, `permissions.set`, etc. — inspect `handle_line` / `handle_rpc` to ensure it is answered on the WebSocket loop thread rather than forwarded to `SurfaceCall::Forward`). Extract `session_id` from `params.session_id` (fallback to tab's attached session if present), `text` from `params.text` (non-empty string). Clone `Arc<Mutex<ChildActivity>>` or the `steer` closure under a short lock on `st.workspaces` (never hold `state` lock while calling user closure? `steer` writes a small line to a UnixStream with its own `Mutex`; brief block is fine, but clone the `SteerChannel` `Arc` out first and drop `state` lock before invoking it). Invoke `steer(text)`, return `{"ok": true}` on `Ok(())`, JSON-RPC error with message on `Err(e)` or `None` (`"this session is not running"` / `"steering is unavailable for this session"`).
- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p loong-web session_steer`

---

### Task 4: Frontend `app.js` + `style.css` — Doubao activity UI, steering, Stop button, tests

**Files:**
- Modify: `crates/web/src/app.js`
- Modify: `crates/web/src/style.css`
- Create: `crates/web/tests/session_activity_test.js`
- Modify: `crates/web/src/lib.rs` (add a `#[test]` that runs `node crates/web/tests/session_activity_test.js` if node is installed; check how other tests invoke external binaries — search `Command::new` in `crates/web/src/lib.rs`)

- [ ] **Step 1: Write the failing Node test first**
  Build `crates/web/tests/session_activity_test.js` as a self-contained Node script:
  - Reads `crates/web/src/app.js` from disk.
  - Creates a lightweight DOM stub (`document.createElement`, `getElementById`, `querySelectorAll`, classList with `add`/`remove`/`toggle`/`contains`, `appendChild`, `replaceChildren`, event listeners, `hidden`, `disabled`, `textContent`, `dataset`, `style`) — check whether `app.js` already has an exported hook or global guard; if `app.js` runs `boot()` at load, stub enough DOM/`fetch`/`WebSocket` or expose pure functions via `globalThis` when running under Node. Simplest robust approach: factor pure state/row-status helpers at the bottom of `app.js` and guard `boot()` with `if (typeof window !== "undefined" && !window.__LOONG_WEB_TEST__) boot();` — verify `boot()` call site first.
  - Asserts:
    1. `sessionRow` for `{ id: "s1", title: "A", running: true, live: true, busy: false }` (idle, child alive) has **no** `live` dot class and **no** `.session-spinner`.
    2. `sessionRow` for `{ id: "s1", title: "A", running: true, busy: true }` renders `.session-spinner` and `.row-stop`, `meta` says `运行中`.
    3. `sessionRow` for `busy: true, awaiting_approval: true` renders `.session-waiting` (amber dot), `meta` says `待审批`, still renders `.row-stop`.
    4. `session.activity` message with `session_id` different from `state.sessionId` updates that session's `busy` in `state.sessions` and re-renders sessions without opening a turn in the current chat (`onLine` must handle `session.activity` *before* the `session_id !== state.sessionId` filter).
    5. `submit()` when `state.running === true` and input has text calls `session.steer` (not `prompt.submit`) and does not lose the input text on error.
    6. `showApproval`'s `finally` (or approval respond flow) does **not** clear `state.running` when the child is still busy — covered via `applyActivity` logic / `session.activity` keeping `state.running = true` for current session.
- [ ] **Step 2: Run Node test to verify it fails**
  Run: `node crates/web/tests/session_activity_test.js`
- [ ] **Step 3: Implement frontend changes in `app.js`**
  - In `onLine` (or `onmessage`): parse line; if `msg.method === "session.activity"` (check exact envelope `method` field used by surface messages — e.g. how `Notification::event` vs surface messages are shaped in `app.rs` `reply_line`/`push` — inspect `app.rs` around line 1705 and how `app.js` distinguishes RPC responses vs notifications: `msg.id !== undefined` = response, else notification with `msg.method` and `msg.params`), call `onSessionActivity(msg.params)` and return (do not feed to chat event handler, do not filter by current session).
    - `onSessionActivity({ session_id, running, awaiting_approval })`: update matching entry in `state.sessions` (`s.busy = running`, `s.awaiting_approval = awaiting_approval`); if `session_id === state.sessionId` set `state.running = running` and call `setThinking(running)` (keeping `awaiting_approval` label if needed), and re-enable `dom.stop.disabled = false` when `!running`; call `renderSessions()`.
  - In `sessionRow`:
    - `row` class gets `active` when selected (keep existing selection class) and `busy` when `s.busy`. **Never** add `live` class based on `s.running`.
    - Title slot: if `s.busy && s.awaiting_approval` → `<span class="session-waiting" title="等待审批"></span>`; else if `s.busy` → `<span class="session-spinner" aria-label="运行中"></span>`; else no dot element.
    - Meta text: `s.busy ? (s.awaiting_approval ? "待审批" : "运行中") : <existing time label>` (keep relative time when idle).
    - Action area: when `s.busy`, render `<button class="row-stop" title="停止任务" aria-label="停止任务">■</button>` (or `icon` helper style) before the delete/copy buttons; on click `e.stopPropagation(); stopSession(s.id);`. Inspect existing `sessionRow` buttons to place it cleanly and avoid class collision with `.session-row.busy` if that class already styles the delete button — use `.is-running` on the row for running styling to avoid clobbering existing `.session-row.busy` rules!
  - Add `async function stopSession(sessionId)`: POST `/api/interrupt` with `{ session_id: sessionId }`, on `!answer.interrupted` show reason via `setStatus(..., "bad")` and `refreshSessions()`, on success keep spinner until `session.activity` arrives. `stopTurn()` calls `stopSession(state.sessionId)` when `state.running`.
  - `openExisting` (around line 1444): after `refreshSessions()` (or from `state.sessions`), seed `state.running` and `setThinking` from `s.busy === true` for `state.sessionId` (not just `openSession`'s `session.open` response). Also ensure `session.tree` merge preserves `busy` and `awaiting_approval` (check how `refreshSessions` merges `state.sessions` — inspect `refreshSessions` body and make sure it doesn't drop `busy` or overwrite local `busy` with stale `live`).
  - `submit()` while `state.running`:
    - Remove `if (!text || state.running) return;` → `if (!text) return;`.
    - If `state.running`: call `sendRequest("session.steer", { session_id: state.sessionId, text })`; on success clear `dom.prompt.value = ""` and reset composer height; on failure set status and keep text in `dom.prompt.value`. Do **not** set `state.running = false` or call `openTurn` (the turn is already open; if no open turn card exists — e.g. after reload into a busy session — steer event `message.appended` will draw it or user sees replay; optionally `openTurn` only if `!state.openTurn`? Check `openTurn` signature: it takes `id` and `prompt`, and `onEvent` `message.appended` for `role: "user"` calls `closeTurn()` then `openTurn`. So `onEvent` handles drawing the steered message! We just must not send `prompt.submit`).
  - Fix `showApproval` / approval respond `finally` (around line 2316 `state.running = false; setThinking(false);`): only clear locally if `!isSessionBusyInList()` — better: do not clear `state.running` in that `finally` at all; let `session.activity` (or `refreshSessions`) drive `state.running`, and call `refreshSessions()` once right after `approval.respond` returns as a fallback in case a surface build didn't broadcast. Actually since backend clears `busy` after `exchange_turn` returns for `approval.respond` and emits `session.activity`, relying on `session.activity` + `refreshSessions()` is clean and race-free. Keep the error branch of `catch` setting status text.
  - Periodic refresh: `setInterval(() => { if (document.visibilityState !== "hidden") refreshSessions(); }, 4000)` started once in `boot()`. Ensure `refreshSessions` updates `s.busy` and `s.awaiting_approval` on `state.sessions` and calls `renderSessions()`, and syncs `state.running`/`setThinking` for `state.sessionId` if changed (avoid clobbering mid-send local optimistic flag when `session.tree` lags: since backend sets `busy` synchronously in `forward` before doing work, `session.tree` will see it immediately).
- [ ] **Step 4: CSS in `style.css`**
  - Remove or neutralize `.session-row.live .title::before` green dot rule (replace `.live` with nothing — idle rows get no dot).
  - Add `.session-spinner` (12px circle border, border-top accent color, `@keyframes spin` rotation, `animation: spin 0.8s linear infinite`, inline-block, vertical-align middle, flex-shrink 0).
  - Add `.session-waiting` (10px amber dot, subtle pulse animation, `background: var(--amber, #d97706)`).
  - Update `#stop` button to a prominent solid red button: `background: #dc2626; color: #fff; border: none; border-radius: 8px; font-weight: 600; padding: 0 14px; display: inline-flex; align-items: center; gap: 6px;` and `#stop::before { content: ""; width: 8px; height: 8px; background: currentColor; border-radius: 1px; }` (or include square in HTML/CSS), `#stop[hidden] { display: none; }` (critical: if `#stop` gets `display: inline-flex`, `[hidden]` must override it — add `#stop[hidden] { display: none !important; }`). Same for `.row-stop` hover/visibility styling (always visible on busy rows or visible on row hover + focus, make it visible enough: light gray/red-tinted square button on busy rows).
  - Check `prefers-reduced-motion: reduce` media query: disable spin animation but keep a static ring.
- [ ] **Step 5: Run Node test and wire into `cargo test -p loong-web`**
  Run: `node crates/web/tests/session_activity_test.js`
  Add Rust test in `crates/web/src/lib.rs` (or `app.rs` tests) invoking `node` via `std::process::Command` (check if `node` is guaranteed — CI runs `check.sh`; check `scripts/check.sh` for node usage first. If CI doesn't guarantee node, still add the Rust test if node exists or check how repo already tests JS).

---

### Task 5: Full verification, module contracts, and docs gate

- [ ] Run `python3 scripts/check-modules.py` and fix any missing `Purpose:` / contract labels on new `pub`/`fn`/`struct` items (`Contract:` for ≤12-line private fns is allowed per AGENTS.md).
- [ ] Run `cargo test -p loong-web` and `cargo test -p loongagent --lib` and full `./scripts/check.sh` (may take a while; run components if full script requires network/tools unavailable — report honestly).
- [ ] Check `README.md` test count consistency (`python3 scripts/check-docs.py` checks test counts).
- [ ] Update `docs/README.md` if test counts require it.

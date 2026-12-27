# Web session activity (running state, steering, stop)

- **Up:** [web-surface.md](web-surface.md)
- **Authority:** [ADR-0009](../decisions/0009-surfaces.md) · [ADR-0023](../decisions/0023-steer-rides-the-control-channel.md)
- **Code:** `crates/web/src/app.rs`, `crates/web/src/app.js`, `crates/web/src/style.css`, `crates/web/src/index.html`, `crates/web/src/lib.rs`, `crates/cli/src/web.rs`, `crates/cli/src/tui.rs`
- **Verify:** `cargo test -p loong-web` · `node crates/web/tests/session_activity_test.js`

How the web page shows whether a session is running, lets a person steer or stop
it, and keeps the left-hand session list honest while a turn runs in the
background. It owns four things: the status dot and spinner in the session list,
the per-session activity record on the surface, mid-turn steering from the
composer, and the stop button. It borrows the Doubao rule: a session row is quiet
when nothing is running, and visibly working whenever work is still in flight —
even if the person can type into it meanwhile.

## 1. Why the old green dot lied

Two different facts used to share one dot.

The green dot came from `.session-row.live`, which `sessionRow` set from `s.running`.
`session.tree` filled `running` from `live.is_some()`, which only asked whether the
session had a live server child process. A child outlives every turn it runs, so
the green dot came on when a child started and stayed on when the turn ended.

The `busy` flag beside it was maintained by hand in `forward` for `prompt.submit`
alone, and cleared whenever a turn's RPC reply came back on the bridge. It knew
nothing about `approval.respond` resuming a turn, and nothing about a turn finishing
in a tab other than the one that started it. `app.js` dropped every streamed event
whose `session_id` was not the tab's current session, and `submit()` refused to send
while `state.running` was true. So the list could show "online" for a finished turn
and "not running" for a resumed one, and Stop vanished whenever `state.running`
fell early.

## 2. One per-child activity record

Every `Child` in `Workspace::children` carries one shared activity record
(`Arc<Mutex<ChildActivity>>`) alongside its bridge, `pid`, and `channel`:

- `busy: bool` — work is in flight on this child right now.
- `approvals: usize` — approvals of the in-flight turn currently unanswered.
  A turn that is waiting on a person's decision is still running, not finished.

The flag is set and cleared in one place per transition, never inferred from
whether a socket is open:

- **Set to `busy = true`** synchronously in `forward` *before* the turn starts
  or resumes, for both `prompt.submit` and `approval.respond` (today only
  `prompt.submit` does this, so answering an approval runs the rest of the turn
  with `busy == false`), and broadcast as `session.activity` so every connected
  tab hears about it.
- **Cleared to `busy = false`** only when the exchange that runs the turn has
  actually finished — `prompt.submit` returning, or `approval.respond` returning
  without leaving another unanswered approval. Answering one approval of several
  in a batch does not clear `busy`. An error or interrupt on the bridge also
  clears it, because the bridge is then free for the next request.
- `approval.requested` adds to `approvals`; `approval.decided` subtracts one (never
  below zero). While `approvals > 0` and the turn is still open, the child reports
  `awaiting_approval = true` so the page can say *waiting for approval* rather than
  *thinking*, though it still counts as running and still shows Stop.

A surface notification with `method: "session.activity"`,
`params: { session_id, busy, running, awaiting_approval }` (where `busy` and
`running` carry `child_is_active`) is broadcast to connected tabs (excluding
the caller's own outbox, whose RPC answer reports the same state) at both
transitions and on approval changes. `app.js` handles `session.activity` in
`onLine` **before** the `session_id !== state.sessionId` filter so background
turns update the left list immediately.

Because a browser can also refresh, disconnect, or open a second tab while a turn
is running, the pull side reports the same record: `session.list` and
`session.tree` answer `busy` from `child_is_active`, `running` and `live` for
"this session has a child process", and `awaiting_approval` from `approvals > 0`.
`session.open` accepts `open` or `session_id` and returns `busy` for the child
the tab is attached to, so `openSession` seeds `state.running` from it (and from
`session.tree`).

A periodic light refresh (`setInterval` calling `refreshSessions()` every 4 s
while `document.visibilityState === "visible"`) keeps rows correct even if a
`session.activity` notice is lost across a reconnect. `session.activity` pushes
make changes immediate; polling only heals drift.

## 3. What the left session list shows

`sessionRow` no longer uses `s.running` (child liveness) for any status dot.

- **Idle session** (`!s.busy`): no dot and no spinner in the title slot. The
  selected session is marked by its highlighted row background and text weight,
  exactly as in Doubao. A child process sitting idle is not a reason to draw a
  green dot.
- **Running session** (`s.busy` and not `s.awaiting_approval`): an animated spinner
  (`.session-spinner`, a CSS rotating arc, `prefers-reduced-motion` aware) before
  the title. Its `meta` line reads `运行中`.
- **Awaiting approval** (`s.busy` and `s.awaiting_approval`): a pulsing amber dot
  (`.session-waiting`) instead of the green one, and `meta` reads `待审批` — still
  work in progress, visibly distinct from autonomous work.
- **Unattended / not attached** is not a third row state: any busy session anywhere
  in the list shows its spinner or amber dot, whether or not it is the open tab.

On `sessionRow`, a busy or approval-parked session shows a compact stop button
(class `row-stop`, text `停止`, visible on hover and on the active row) beside
the meta line. Clicking it calls `stopSession(sessionId)` (`POST /api/interrupt`
with `{ session_id }`, looked up across workspaces by `app::busy_child` — see
§5). It calls `stopPropagation()` and never touches `state.sessionId`, so
clicking stop never opens, switches to, or deletes the row.

## 4. Composer: steering and an unmistakable stop button

`state.running` remains a mirror of the current session's `activity.busy`, never
the authority over whether input is allowed.

- **Sending while idle** (`!state.running`): `submit()` runs the existing
  `prompt.submit` path unchanged.
- **Sending while running** (`state.running` or `busySession(state.sessionId)`):
  `submit()` does **not** return early and does **not** fire a second `prompt.submit`
  at the busy stdin. `steerLiveSession(sessionId, text)` sends JSON-RPC
  `session.steer` with `{ session_id, text }` (handled by `dispatch_surface`
  without taking the child's `session` lock, writing `steer <json>\n` to the
  child's private control channel, ADR-0023). The kernel drains that queue at its
  next step boundary (`apply_requested_steer`) and records it as a user message,
  drawn by the normal `onEvent` path. The composer clears its text box immediately;
  on a steer error the page shows a notice and restores the text into the box.
- **Controls while running**: the input box and `#send` stay enabled, and
  `setThinking(true)` sets the placeholder to a hint that text will steer the
  turn. `#stop` (text `停止`) and the thinking bar are visible whenever the open
  session is active, driven by `setThinking` from `session.activity` for
  `state.sessionId` and by `submit`/`openSession`.
- `Esc` calls `stopTurn()` when `state.running` is true, which now reflects the
  child's real activity, so Esc always works while work is in flight.

## 5. Stopping a named session from anywhere

`POST /api/interrupt` with `{ "session_id": "<id>" }` is already handled on the HTTP
side by `crate::interrupt` calling `app::busy_child(state, Some(id))`, which looks
across every workspace and signals that child's pid through the injected
`StopSignal` (never touching the busy bridge lock). Two small adjustments make it
reliable for both the composer's Stop and the new sidebar stop button:

1. `busy_child` checks the child's shared `activity.busy` flag (§2) rather than
   the old `child.busy` turn label, so an interrupted turn that is currently in
   `approval.respond` is still signalable and stoppable.
2. `stopTurn()` keeps calling `POST /api/interrupt` with
   `{ session_id: state.sessionId }`, and the new `stopSession(sessionId)` in the
   sidebar calls the same endpoint with `{ session_id: sessionId }`. Neither
   call flips `busy` to `false` locally before the turn ends; `busy` clears when
   the interrupted turn's own `prompt.submit` / `approval.respond` returns.
   For responsiveness, `stopTurn()` shows `正在中断…` in the status line and
   disables `#stop` until either `session.activity` reports `running: false` or
   the fetch fails (on failure it re-enables `#stop`).

The old `/api/interrupt` behaviour for an idle session (`interrupted: false`,
`reason: "no turn is running"`) is kept unchanged.

## 6. Session scoping for steering

`session.steer` steers the session named by its params (`session_id`, falling
back to the tab's attached session when omitted). It refuses with a JSON-RPC
error when no child for that session exists in memory (`no live session for …`),
because steering a session whose turn is not running in this process makes no
sense. Callers pass `state.sessionId`. On Windows (or in-process test surfaces
where `channel` is `None` but no steer closure exists), `Started` and `Child`
carry `steer: Option<SteerChannel>` (`Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>`),
separate from `PermissionChannel` so the two closures cannot be confused; when it
is `None`, `session.steer` returns a clear JSON-RPC error (`steering is not
available on this child`) and the composer tells the user to wait for the turn
to finish. `ChildTransport` gets a `steer_channel()` method mirroring
`permission_channel()`, reading and writing the same `Arc<UnixStream>` write end
with `ask_steer` (`steer <json>\n`).

## 7. Tests that pin this down

- `crates/web/src/app.rs` unit tests: `session.tree` / `session.list` report
  `busy` from `child_is_active` and `awaiting_approval` from pending approvals;
  `approval.respond` marks `busy` while the resumed turn runs and keeps it set
  until that exchange returns; `session.steer` reaches a running child without
  the bridge lock (`session_steer_reaches_running_child_without_bridge_lock`);
  `stop_ends_the_running_turn` signals only the named session's pid.
- `crates/web/tests/session_activity_test.js` (`node --test crates/web/tests/session_activity_test.js`):
  loads `app.js` into a minimal DOM harness and proves `sessionRow` draws no dot
  for an idle session, draws `.session-spinner` for a busy one, draws `.session-waiting`
  and `待审批` for `awaiting_approval`, renders `.row-stop` only on busy or waiting
  rows, and routes a send during `state.running` to `session.steer`.

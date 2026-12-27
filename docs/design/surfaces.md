# Surfaces: one server, many thin clients

- **Up:** [design/README.md](README.md) · [04 System overview](../04-system-overview.md)
- **Authority:** [ADR-0001](../decisions/0001-one-binary-client-server.md) · [ADR-0002](../decisions/0002-json-rpc-wire-protocol.md) · [ADR-0009](../decisions/0009-surfaces.md) · [ADR-0019](../decisions/0019-mid-turn-permissions.md)
- **Code:** `crates/cli/src/main.rs`, `crates/server/src/lib.rs`, `crates/tui/src/lib.rs`, `crates/tui-app/src/lib.rs`, `crates/tui-app/src/history.rs`, `crates/tui-app/src/mark.rs`, `crates/tui-app/src/commands.rs`, `crates/web/src/lib.rs`, `crates/web/src/app.rs`, `crates/web/src/sessions.rs`
- **Verify:** `cargo test -p loongagent -p loong-server -p loong-tui -p loong-tui-app -p loong-web` · `./scripts/check.sh`

The architecture is one local agent server and thin clients that render its event stream and send
intents. The implementation is narrower than the decision in two places: the server speaks
**stdio**, not the unix socket ADR-0001 describes, and a surface **spawns its own server child**
instead of attaching to a per-user daemon — so TUI, web, line mode and headless all speak JSON-RPC.

## 1. The server owns the session while it runs

`loongagent server --stdio` is the only implemented server transport. It builds one kernel, reads
one JSON-RPC line at a time, and writes the events a request produced **before** the response.
`Server::run_stdio` is the loop; `loong_protocol` owns the envelopes; the kernel owns the log, the
ledger, the PDP and the tools.

A session is not a resident object the server holds forever: **the session's JSONL log is the
source of truth**, and the server opens it when it starts. A process that ends leaves the log
behind — plus whatever derived index and memory it built — and the next surface reopens them.
That is what makes "reopen a session" work even though there is no long-lived daemon.

The consequence: two surfaces started at once would open the same log, so the log takes a write
lock and the second is refused with `LogError::Locked` (events-storage.md §3). There is no observer
mode and no takeover event, so the safe shape stays one attached surface per session.

## 2. The CLI is the composition root and the command surface

The single `loongagent` binary contains the server and every command. `main.rs` parses the
arguments and dispatches; the command modules are the only place where the run is assembled:

- **Resolve** the layered configuration (`Args::settings_with_pack`) — local mode or the
  managed layers, then the verified pack as the `control` layer.
- **Build** the kernel: models, tools, hooks, MCP clients, skills, plugins, the PDP and the
  sandbox choice (`serve` and `build_kernel` in `crates/cli/src/server.rs`).
- **Run** the chosen surface: spawn the server child (`tui`, `repl`, `run`, `web`) or run the
  server itself (`server --stdio`); bare `loongagent` (or `tui`) starts fresh; `--session` opens an old one.

So the CLI is not "another surface" in the thin-client sense. It is the composition root that
turns a user's files and flags into one configured server. A surface crate below it receives a
connected client; a form may collect a value, but resolving it and writing it is the CLI's job.

The command surface, grouped by what it does:

| Group | Commands | Talks to a server? |
|---|---|---|
| Session | `server`, `tui`, `resume`, `repl`, `web`, `run`, `sessions`, `fork`, `delete`, `repair` | yes, or reads the logs |
| Setup | `setup`, `local`, `local memory`, `profiles`, `use`, `control` | no; writes or shows configuration and the control-plane cache |
| Inspection | `config show`, `config explain`, `context status / verify / rebuild`, `skills list`, `hooks list`, `mcp list`, `plugin list` | some read the logs or the layer files directly |
| Trust | `hooks trust`, `mcp trust`, `plugin add / update / remove` | no; the human decision, recorded on disk |
| Proof | `sandbox self-test`, `sandbox probe` | no |

`loongagent-control` is a separate binary and a different job; [control-plane.md](control-plane.md)
owns it.

## 3. The TUI: two crates, one screen

`loong-tui` is the protocol client and holds **no terminal dependency**. `Client` sends
`session.attach`, `session.replay`, `session.new`, `prompt.submit`, `approval.respond`,
`permissions.set`, `model.list`, `model.select` and `context.explain`, and renders the `event`
and `model.delta` notifications it gets back. `PendingDecision` is assembled from those events,
not from a second source: the approval panel can say which tool and arguments are waiting
because the client already saw the `tool.call` and `approval.requested`. A question is offered only
while the kernel that asked it is alive ([sessions-lineage.md](sessions-lineage.md) §5).

`loong-tui-app` is the ratatui screen over that client. A turn blocks on I/O, so the client
lives on a worker thread and the screen talks to it over channels; the key handler and drawing
are driven from ratatui's `TestBackend` in the tests. It adds only presentation and intents:
the model picker, context panel, folds, `/yolo`, `/god`, `/new`, and interrupt (a signal, not a
protocol method); `Ctrl+←`/`Ctrl+→` reorder the model slots (`/left`, `/right` are the typed fallbacks). Local mode writes the new order back to `local.toml`'s `[[models]]`, so the next session starts with it and its first block is the default; a managed profile keeps the order for the run only. A paste arrives as one block; enter during a turn **queues** the prompt (`待发 N` in the hint bar) and it runs as the next turn, while `alt+enter` — or `/steer <text>` — hands it to the running turn through the control channel and the transcript echoes `↪ 插话：…`; `ctrl-c` stops the turn and clears the queue, because a stop followed by a turn starting itself is not a stop. `/yolo` and `/god` still reach the control channel. The mouse is captured by default: the wheel scrolls, and a left-drag selects the conversation and copies it on release — see [tui-selection.md](tui-selection.md); `/mouse` hands the mouse back for a terminal-native selection, and Shift-drag stays the terminal's. Server stderr becomes notes in the transcript. The page wraps: a line wider than the terminal is drawn on as many rows as it needs, breaking between words first and never inside a CJK glyph, so an answer, a tool call, a note and an open fold are all read in full instead of being cut at the right edge. Scrolling counts those rows, not the lines of the record ([tui-selection.md](tui-selection.md) §2).

The prompt keeps a per-project history: ↑/↓ walk the prompts this project asked
(`~/.loongagent/projects/<slug>/history.jsonl`, newest 200, multi-line intact), ↓ past the
newest restores the draft, and the transcript scrolls with PageUp/PageDown and the wheel. While
the walk is live the `@` picker and command menu stay closed (a recalled `/` or `@` prompt would
take the arrows back), the title says `历史 n/m`, and a read-only home costs history, never a prompt.

The screen's slash commands are offered while they are typed: `/` opens a menu above the
input, narrowed by the prefix, one line each; ↑/↓ walks it, enter runs an exact name and only
*completes* a prefix, esc puts it away. The menu sits above the input so a running turn's
status and the command being typed are both visible — `/yolo` is what someone reaches for
during a turn. Menu and dispatcher read one table (`crates/tui-app/src/commands.rs`), so a
spelling the menu offers is always one the dispatcher knows. Anything else still goes to the
agent, where `/help` and the workspace's skills live, and the menu says so.

Two rules keep the prompt title honest. The turn's status always wins it — working, interrupting,
waiting, finished — with the mode's mark in front, never a replacement: `⚠ 免确认`, and `⚡ GOD` for
god, a mark of its own because under it an `irreversible` call raises no sheet at all and the two
refusals arrive as a failed result. A session that stops asking must still look alive, and must say
how far it stopped. And a question is **paused, not finished**: no `✓ 完成`, and the clock keeps
running because it measures the turn.

`/yolo` and `/god` must not wait for a turn to end: the launcher gives the server a private control channel, so it reaches the running kernel at its next boundary and the screen flips at once (`permissions.relaxed` confirms). The same channel carries a steer — `steer "<json string>"` instead of `mode <word>` — because a steer mid-turn has the same problem: the worker is inside `prompt.submit` and the server is not reading requests. Unix: a socketpair; Windows keeps the queued path, where `alt+enter` falls back to the queue and the screen says so. Two intents on one channel, and the list closed by decision: [ADR-0023](../decisions/0023-steer-rides-the-control-channel.md).

### The TUI's marks and colour

The interface speaks Chinese. Names stay as they are — commands (`/logo`), keys (`enter`),
tools (`read_file`), paths, model output — because a translated name no longer matches what
you type. Everything the screen says in its own voice is Chinese.

The transcript is painted by classification, not by the sender: `classify` reads the line's own
vocabulary (the prefixes `loong-tui` writes) and `style_for` turns that into one palette. It
also accepts the older English vocabulary, so scrolling back into an old session keeps its colour.

| Line | Colour | Why |
|---|---|---|
| `你：…` | the label in cyan, the words plain | where a prompt began when scrolling back; the words themselves stay readable |
| `→ tool …` | teal | the agent is doing something |
| `← 成功 …` | green, dim | a result is evidence, not news |
| `← 失败 …` | red | it did not work |
| `! 需要确认 …` | yellow, bold | the person has to answer |
| `! …` | red, bold | something went wrong |
| `· 规则：…` | violet | a decision about permission, worth finding later |
| `· …` | grey (`#767676`) | bookkeeping: the `[config]` table a session opens on, skills, tokens |
| anything else | default | the model's own answer, left alone |

The palette names colours instead of inventing RGB: a fixed tone is picked for one background and
unreadable on the other, which is why quiet text is never `DarkGray` — bright black *is* the wall on
a dark theme (`MARK_QUIET`). Bookkeeping is the exception, in tone not hue: a neutral mid grey
(`NOTE_INK`, `#767676`, 4.5:1 on white, 4.7:1 on black) has no hue to be wrong about, and dimmed
text read as conversation under a twenty-row table. A menu's unchosen answers are `default`.

The screen is one page above one fixed prompt: status, keys and usage row are the only bars; the
mark and conversation scroll between them while the question, menus, prompt and usage stay put.

    ╔═════════༺ ᛭ ༻═════════╗   ← the mark, scrolled away by the conversation
    ║  ▀█▀▀█▀  ██╗  ██████╗  ║
    ╚═════════༻ ᛭ ༺═════════╝
    ┌ 输入 ─────────────────┐   ← fixed: the page scrolls above it
    └───────────────────────┘
     用量  入 1,053 · 出 5 · 缓存 80% · 上下文 62%

The mark frames the character 龍 — a 16×16 bitmap in half blocks, not a glyph, which at
this size is one square of foreground — and the wordmark: five rows of block letters from
90 columns, the plain word below that. An empty session opens on the favicon instead,
gone with the first line; `/logo` puts both away, and under 52 columns by 26 rows there
is no mark. The character is ANSI red and the frame ANSI magenta — never an absolute RGB.

Scrolling is anchored to the page, not its end: away from the bottom, new output is appended below
the window, so a long block stays selectable and the prompt's caret stays put. While the reader is
away, a dimmed bar on the page's right edge marks where the window sits and how much of the
transcript it holds — its thumb that share, its place the page's place — and a press on it takes the
thumb: a drag walks the page ([tui-selection.md](tui-selection.md) §1). It paints over the margin,
vanishes at the bottom unless a hand is on it, and an open fold has no bar.

## 4. The web: a portal of thin bridges

`loongagent web` opens a portal that serves one embedded page and keeps a per-workspace server
child behind it. The page holds the workspace and session state the old bridge page could not:
a directory picker for workspaces, the sessions of each workspace listed from the on-disk
catalogue, and a panel that renders the event stream — model toolbar, thinking, tool timeline,
approvals, usage footer. `loong-web` owns the routing (`workspace.*`, `session.list/open/delete`);
everything that touches a session is forwarded unchanged to that workspace's server child, so the
bridge stays ignorant of the turn protocol and the surface rule of §6 holds; the shape is
[web-surface.md](web-surface.md)'s. **Login uses a cookie, never a URL token.** `loongagent web` puts no `#token=` in its URL. With
`--web-user`/`--web-password` routes bounce to `/login` until a valid `loong_auth` cookie (`HttpOnly`,
`SameSite=Strict`) arrives and alone authorises every route. It holds `<user>.<expires_unix>.<hmac>` (HMAC key `password` over `user:expires`), default 24 h (`--web-session-hours`); `GET /api/session` returns `{user, expires_at, ttl_seconds}` and renews past
half-life. `POST /logout` clears it and redirects to `/login`. Without a password `/api/session` returns `{"user":null}` and cross-site requests get 403.
SSE (`--web-transport sse`): `GET /events?id=…` (`X-Accel-Buffering: no`) + `POST /rpc?id=…` (`200` once queued, no extra socket reads after
`read_request_body`); `SseTransport::read` times out in 20 ms (`Ok(None)`) so `drain` never starves.

**One portal, several surfaces.** `Router` (`prefix`, `answer`) plus `serve_with` mount a surface
under a prefix with its own token-checked `/ws`: `loongagent reverse` uses this path and keeps its
`#token=` chat link, while `loongagent web` uses `serve_web_with_transport`.
The reverse study surface is the first tenant: `/` is chat, `/reverse` is its tab, one socket for
both — a later mode adds a prefix and a tab, not a port ([reverse.md](reverse.md) §4).

**The page chooses the model and the URL opens itself.** The header lists the session's own
models (`model.list`) and switches with `model.select`, the TUI's choice made with a mouse; `web`
and `reverse` hand their printed URL to the OS opener, keeping it in the terminal when none exists.
The permission buttons are the same two stops: YOLO flips at once, GOD arms for three seconds and
then sends `mode: "god"` ([web-surface.md](web-surface.md) §4).

## 5. ACP: decided, not built

ADR-0002 makes ACP a dialect of this protocol over JSON-RPC; ADR-0009 places the adapter after
the TUI and web. Neither is built: there is no `acp` command, crate or adapter and no
control-plane URL; the only trace is the `"acp"` label `SessionAttachParams.client` allows. The
VS Code panel is a separate Webview client: [vscode-surface.md](vscode-surface.md).

## 6. What a surface may do, and what it may not

| May | Must not |
|---|---|
| Render events (`message.appended`, `tool.call`, `tool.result`, `approval.requested`, `cost.recorded`, …) and show `model.delta` as a preview. | Append an event, write the session log, or edit the ledger. |
| Send the intents the server implements: attach, replay, new session, prompt, approval, permissions, model list/select, context explain. | Decide a permission, route a model, assemble context, or build a prompt. |
| Do presentation work: diffs, highlighting, layout, keybindings, file pickers, fold/expand, an approval or setup form. | Hold agent state that the log does not have, or expose a capability no server implements. |
| Read the session's own log through `session.replay` (a read that records nothing). | Treat a surface-local cache as policy, or let the browser page be the place a rule lives. |

The rule behind the right column is ADR-0009 §3: a capability is implemented once, in the
server. A surface may lag; the gap should be an explicit unsupported marker, not a divergent copy.

## 7. The protocol they share

Every surface speaks newline-delimited **JSON-RPC 2.0** from [`crates/protocol`](../../crates/protocol/src/lib.rs):

- a **request** carries `jsonrpc: "2.0"`, `id`, `method` and `params`; the server answers once with
  `result` or an `error`; an **event** is a server-to-client notification with `method: "event"` and
  one envelope in `params`, written to the log first and announced after, so a surface cannot see a
  decision the record does not have; `model.delta` is the one transient preview, never the record.

The method and event names live in [`crates/schema/protocol.toml`](../../crates/schema/protocol.toml),
the one source for the Rust types, the TypeScript client and the samples. `session.attach` returns
`schema_version`, the event count, the request its kernel holds (`pending_approval`) and whether
prompts are off (`auto_approve`): a surface takes its toggle from that and which mode from the log's
last `permissions.relaxed`, never from a guess. The stream is [events-storage.md](events-storage.md)'s.

```mermaid
flowchart LR
    subgraph thin["thin clients — presentation and intents"]
        TUIAPP["loong-tui-app<br/>ratatui screen"]
        PAGE["browser page"]
        CLICLIENT["tui · repl · run<br/>(the CLI's client)"]
    end
    TUIAPP --> TUICLIENT["loong-tui::Client"]
    CLICLIENT --> TUICLIENT
    PAGE --> WEB["loong-web<br/>page + WebSocket"]
    TUICLIENT -->|"JSON-RPC · stdio"| SERVER["loong-server<br/>one session per process"]
    WEB -->|"bridges WebSocket ↔ stdio"| SERVER
    CLIWEB["loongagent web<br/>spawns the server child"] --> SERVER
    SERVER --> KERNEL["kernel · ledger · PDP · sandbox<br/>session JSONL + derived index"]
```

## 8. Known limits

- **No unix socket and no shared daemon.** ADR-0001's per-user server and ADR-0009's
  multi-surface attach are not implemented; the transport is stdio and each surface starts its own
  child, which the log's write lock refuses when the session is already open in another one.
- **ACP is not built.** §5 carries what exists, which is only the schema's client label.
- **The team web path is not built.** No control-plane relay: the local binary serves the page.
- **Login is a shared password, not user accounts.** `--web-user` has one shared credential;
  HTTPS termination belongs to the reverse proxy in front.
- **The TUI is the widest surface.** Trust and plugin commands are CLI-only; it has no `/plugin`,
  `/hooks` or `/mcp` page. That is a surface gap, not a second implementation.
- **No capability inventory.** The unsupported marker ADR-0009 asks for is a convention, not a
  checked list.
## 9. Where to read next

- [ADR-0001](../decisions/0001-one-binary-client-server.md) — one binary, always client/server.
- [ADR-0002](../decisions/0002-json-rpc-wire-protocol.md) — JSON-RPC 2.0, schema-first, ACP as
  a dialect.
- [ADR-0009](../decisions/0009-surfaces.md) — thin-client rule, build order, one-writer attach.
- [events-storage.md](events-storage.md) — the event stream every surface renders.
- [sessions-lineage.md](sessions-lineage.md) — what attach, replay and fork mean.
- [control-plane.md](control-plane.md) — the other binary and the remote/team story that is not
  built.
- `crates/server/src/lib.rs` — the request loop and the streaming event sink;
  `crates/cli/src/tui.rs` — the child transport and the TUI's composition.

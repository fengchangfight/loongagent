# 05 — Parity and synthesis: matching Claude Code, absorbing the field

- **Up:** [04-system-overview.md](04-system-overview.md)
- **Authority:** [docs/README.md](README.md) — the tree and conventions; each row names its own ADR or topic
- **Code:** `docs/05-parity-and-synthesis.md`, `docs/02-topics.md`
- **Verify:** `./scripts/check.sh`

- **Purpose:** turn two goals into checkable items — **"feature-wise, don't lose
  to Claude Code"** and **"absorb the best of the field (Pi, DeepSeek Harness,
  Codex, OpenCode, Amp, Cursor, Aider, Goose, Kiro)"**.

Legend: ✅ decided (ADR/topic) · ⚠️ partial · ❌ not covered yet · ⛔ deliberate no.
"Where" points at the ADR or topic that owns the item; "next" is the concrete
action.

Sources: [research/claude-code.md](research/claude-code.md) (CC feature
inventory, verified 2026-09-26), [research/dsh-plugin-ecosystem.md](research/dsh-plugin-ecosystem.md)
(DSH model and seams), the other 13 research notes, and the ADRs.

---

## A. Parity vs Claude Code

CC's own extension model — markdown content + shell/HTTP/MCP/LLM/subagent hooks
+ MCP servers + subagent definitions, bundled as "plugins" distributed from git
marketplaces — is **structurally the same shape we chose in ADR-0004**. So the
gap is not architecture; it is the **feature inventory and its polish**. The
rows below are what "not losing" means concretely.

### A1 · Agent loop and tools

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Built-in Read / Write / Edit / Bash / Glob / Grep / WebFetch / WebSearch | ⚠️ | read_file, write_file, **edit, grep, glob, shell** shipped (2026-10-07); **web_fetch** shipped (2026-11-14, [ADR-0021](decisions/0021-web-fetch-is-an-out-of-bounds-read.md)); web search and an LSP-backed code tool still to come | next: web_search (needs a provider — Claude Code's is server-side and US-only, OpenCode's is bring-your-own key), then T-22 LSP |
| **LSP-backed code intelligence** (go-to-def, type errors after edits) | ❌ | — | new **T-22** |
| Agent/Task (subagent spawn), AskUserQuestion, todo tracking | ✅ | ADR-0011, T-17, T-18 | — |
| **Monitor** (background script output surfaced as events) | ❌ | — | new **T-25** |
| Interrupt / mid-run steer / queue-follow-up | ✅ | T-12, ADR-0009 | — |
| Verification loop ("give it a check it can run") | ✅ | ADR-0006 retrieval + tools | make it a first-class pattern in prompts |

### A2 · Context management

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Auto-compaction: **clear old tool outputs first, then summarize**; keep newest ~20k verbatim | ⚠️ | ADR-0006 §4 + ADR-0017 + ADR-0024. 引擎常态开启：清工具输出 → 老轮换成它自己写的摘要行 → 合并相邻段 → 删最冷的段；**不丢任何原文**。逐字保留默认 3 轮，整理触发点 95%、目标 10% | 待 60 轮长会话门禁证明整理后能落回 10% 且第一轮的文件名仍可 `recall` |
| `/compact <focus>`, partial summarization, `/rewind` (summarize from/up to here) | ⚠️ | ADR-0015 + T-12 give the substrate | define the command surface |
| `/context` — what occupies the window | ✅ | ADR-0006 (ledger)；TUI **F2 面板**已渲染账本分类 + 记忆状态（2026-10-14） | CLI 只有 `loong context status`；`/context` 与 `context explain` 仍未定义 |
| **Prompt-cache hit rate** in usage | ⚠️ | the request prefix is append-only inside a turn (`Kernel::seat_map`, 2026-10-28; test `the_request_prefix_is_append_only_within_a_turn`); provider-side cache accounting is not measured live yet | measure `cache_hit_tokens / tokens_in` on a real k3 session |
| **`/btw`** — side question that never enters history | ❌ | — | new **T-25** |
| MCP tool deferral: names eagerly, schemas on demand | ✅ | T-15 | design intent kept; the implementation is eager for now (see A7) |
| System-prompt discipline ("delete scaffolding every model generation") | ✅ | ADR-0004/vision | keep the deletion pass as a ritual |

### A3 · Memory and instructions

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Instruction hierarchy: managed → user → project → local, most-specific last | ⚠️ | ADR-0008; user/project/local implemented in [instructions.md](design/instructions.md) | managed/org layer |
| `@path` imports with depth limit | ❌ | — | small; fold into **T-25** |
| AGENTS.md native (user → project → local) | ✅ | ADR-0008; [instructions.md](design/instructions.md) | — |
| CLAUDE.md compatibility | ❌ | ADR-0008 requires an explicit one-time import | importer |
| **Model-written auto memory** with bounded index + topic files | ⚠️ | ADR-0006 (propose-and-confirm), T-10 | define the bounded-index shape |
| `/init`, `/doctor` (generate / trim instruction files) | ❌ | — | new **T-25** |

### A4 · Permissions and sandbox

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Permission modes (plan / manual / accept-edits / auto-classifier / bypass) | ✅ | ADR-0007 | auto-classifier = our Guardian, deferred to v2 |
| allow / ask / deny rule system + durable "don't ask again" | ✅ | ADR-0007/0008 | ship it |
| **Static analysis of shell commands against rules** | ✅ | ADR-0007 §4 + `tools::classify_command` (implemented 2026-10-07 as an autonomy heuristic) | extend the pattern table as real usage shows gaps |
| OS sandbox: Seatbelt / Bubblewrap (+ network per-domain approval) | ✅ | ADR-0007 | — |
| Org-managed deny rules + managed instruction file | ✅ | ADR-0008 (org layer, signed packs) | — |
| Feedback on a denied approval ("comment on the decision") | ✅ | ADR-0007 (structured reason fed back) | — |

### A5 · Deterministic layer (hooks)

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Lifecycle hook events (session start/end, **user-prompt submit**, pre/post tool use, **permission requested/denied**, subagent start/stop, **pre/post compaction**, file changed, cwd changed) | ⚠️ | ADR-0007 §7 (event set fixed 2026-10-05) | six fire today (`session_start`, `user_prompt_submit`, `pre_tool`, `post_tool`, `permission_requested`, `permission_decided`); the rest arrive with subagents, file watching and a pre-compaction seam |
| **Hook kinds: shell / HTTP / MCP tool** (LLM and subagent kinds deferred to v2) | ✅ | ADR-0007 §7: all three ship (2026-10-08) behind **one verdict contract** — a JSON verdict on stdout / in the response body, or exit 0/2 for a script. An external policy service can gate a built-in tool without the kernel knowing it is external | LLM and subagent kinds are v2 by decision |
| Exit-code-2 blocks and feeds stderr back to the model | ✅ | `loong-hooks::run` — exit 2 denies with stderr as the reason; a JSON verdict on stdout reaches ask; anything else falls back to `on_error` (default **deny**) | — |
| Repo-shipped hooks are untrusted | ✅ | the trust gate (2026-10-07): a per-file change-detection hash, so editing either the manifest or a script re-arms the question | repo hooks stay hash-gated; the pack signature now ships (ADR-0016) and does not cover them |
| Hooks can only tighten | ✅ | `strictest` (deny > ask > allow), applied where the hook verdict meets the PDP's | — |

### A6 · Skills, commands, plugins

| CC feature | Our status | Where | Next |
|---|---|---|---|
| `SKILL.md` + frontmatter, description-only in context, body on invoke | ✅ | `loong-skills` (2026-10-08): the catalogue enters context via the system prompt and the body loads on invoke — verified that the body never leaks into the system message, and that the source file is named | per-skill tool allowlists are parsed and not yet enforced |
| **Commands merged into skills** (one concept) | ✅ | both spellings ship: `.agents/skills/<name>/SKILL.md` and `.loongagent/commands/<name>.md`; `/name args` expands `$ARGUMENTS` and `$1`…`$9`, and arguments are appended if the body uses no placeholder. Invocation is parsed strictly, so `/etc/hosts is wrong` stays a sentence | — |
| Bundled workflow skills (`/code-review`, `/batch` fan-out to worktree agents opening PRs, `/verify`, `/run`) | ⚠️ | ADR-0011 + T-20 + T-17 | define the `/batch`-style workflow explicitly |
| Plugins = bundles of skills + hooks + subagents + MCP servers | ✅ | ADR-0004 + ADR-0008 packs | same shape; content bundles |
| Git-based plugin marketplaces | ⚠️ | ADR-0018 (2026-10-15): `loongagent plugin add superpowers` — a built-in catalogue, `owner/repo`, a git URL or a local directory; `list`/`update`/`remove`. **Skills only**: hooks, subagents and MCP servers are left behind their own trust gates, and a plugin that ships hooks is labelled. A plugin may declare `bootstrap` skills, whose bodies are seated in the system prompt — the native form of a `SessionStart` context injection | a browsable index, per-plugin enable/disable, signatures/trust tiers, subagent definitions |

### A7 · MCP

| CC feature | Our status | Where | Next |
|---|---|---|---|
| stdio + HTTP servers, user/project/local scopes | ⚠️ | `loong-mcp` (2026-10-07): **stdio shipped**, one project scope (`.loongagent/mcp.toml`); HTTP/SSE transport and user/local scopes to come | HTTP transport reuses `loong-http`; scopes need the config layering of ADR-0008 |
| Capability negotiation (`initialize` → tools/prompts) | ✅ | 2026-10-08: we ask only for what the server advertised, so a server without prompts is never sent `prompts/list` | — |
| **Org allow/deny lists for MCP servers** | ⚠️ | T-05/T-15 (approved-server gateway) | make it a first-class org policy key; today the trust gate is per repository |
| MCP prompts surface as slash commands | ✅ | implemented 2026-10-08: a server's prompts join the session's catalogue as `mcp__<server>__<prompt>` with their declared arguments as the hint, and the body is fetched on invoke (`prompts/get`) — never held in context | resources and sampling remain unimplemented |
| Lazy tool loading (names first, schemas on demand) | ❌ | T-15 | we list tools at session start and hand the model every schema; lazy loading is worth it once a server exposes dozens |
| Injection defence on MCP content | ⚠️ | tool output is data, not instructions, and every call is an audited event; but there is no content-level scrubbing yet | T-15 |
| Declared action classes for external tools (default: ask every time) | ✅ | `loong-mcp::config` — per-server `action_class` with per-tool overrides, defaulting to `out_of_bounds` | org-pinnable in T-05 |

### A8 · Subagents and workflow modes

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Subagents defined as markdown, own prompt / tools / model / memory | ✅ | T-17, ADR-0011 (model routing per subagent) | define the markdown format |
| Separate context, summary-only return | ✅ | ADR-0011 | — |
| Built-ins: Explore (read-only, cheap), Plan, general | ✅ | T-17 | — |
| Description token budget warning | ❌ | T-15/T-17 | small; fold in |
| Plan mode | ✅ | ADR-0004 (first-party battery) | — |
| **`/goal`: persistent completion condition + per-turn evaluator + Stop-hook gating (8-block circuit breaker)** | ❌ | — | new **T-23** |

### A9 · Models, SDK, surfaces, sessions

| CC feature | Our status | Where | Next |
|---|---|---|---|
| Streamed responses (text as it is written) | ✅ | Adapter-level SSE (2026-10-08): `model.delta` is a **transient notification**, deliberately not an event — the finished message is the record, so the log never fills with partial states. Tool-call argument fragments are reassembled; a server that ignores `stream` is still understood | tool-call deltas are not rendered live |
| Signed pack distribution from a control plane | ✅ | `loongagent-control` (keygen/sign/serve/publish) + client sync: one envelope in a shared crate (ADR-0016), Ed25519 via `ring`, public key pinned out of band, client/admin tokens separated, operator/reader roles split, verified pack occupies the locked `control` layer, offline fallback to the last verified pack, `control.synced` + `profile.selected` in the log (2026-10-09) | identity/SSO, model gateway, dashboards and the audit uplink are scoped by ADR-0012 but not built yet; no key rotation/revocation yet; transport is poll-on-start, no push |
| Several models + routing policy | ✅ | `[[models]]` + `[router]` with an explicit condition language (`context_tokens`, `step`), first-match-wins; the rule that fired is logged as `model.selected` (2026-10-09). A project layer may not define models, only route among existing ones; a model's budget only narrows across layers | live switch by hand is local mode's design (ADR-0005), not built yet; no cost- or latency-based rules (the facts are not measured yet) |
| Mid-session model switch, effort levels | ⚠️ | ADR-0005/0008: in gateway mode switching stays within the profile's allowed set; in local mode the user picks any configured model. The profile *chooses* the model in gateway mode (`model` + `base_url`, resolved from the layers) and `--model` remains the session override | mid-session switching itself is not implemented |
| Subagent-specific model | ✅ | T-17 + ADR-0005 | — |
| SDK (Python + TypeScript) over the same loop | ✅ | ADR-0002 (JSON-RPC + schema) | generate bindings |
| Headless / print mode / CI | ✅ | `loongagent run "…"` (headless) and `loongagent repl` (line mode, works under a pipe) — the line surface exists *because* CI and scripts need a surface that is not a TTY | — |
| Surfaces: CLI, VS Code/Cursor, JetBrains, Desktop, web, mobile, Slack, GH Actions | ⚠️ | ADR-0009: TUI → web → ACP; desktop/CI dropped; Slack/GH Actions not planned. The **full-screen TUI** shipped 2026-10-08 (`loong-tui-app`, ratatui) and the **web client** shipped 2026-10-08 (`loong-web`: one embedded page, the same JSON-RPC over a WebSocket, token-gated, approvals inline). The **VS Code panel** is its own editor Webview ([vscode-surface.md](design/vscode-surface.md)); it needs no Copilot or VS Code model | ACP buys the other editors; the panel's tabs/history shipped 2026-10-26 |
| Session resume / fork / name; JSONL on disk | ✅ | ADR-0003/0015 | — |
| **Session export/import across machines** | ✅ | ADR-0014 | **CC does not have this** (see C) |

---

## B. Absorption list (博采众长)

| # | Item | From | Our status | Where it lands |
|---|---|---|---|---|
| B1 | Hook kinds **shell / HTTP / MCP tool** + full lifecycle event set (LLM and subagent kinds → v2) | CC | ✅ applied 2026-10-05 | ADR-0007 §7, ADR-0004 |
| B2 | Commands merged into skills | CC | ✅ applied 2026-10-05 | T-18 (T-16 merged in) |
| B3 | Auto-compaction heuristic (clear tool outputs → summarize; keep newest ~20k) | CC, Pi | ⚠️ clearing + dropping implemented 2026-10-08; summarizing still to come | ADR-0006 §4, `Kernel::compact_if_needed` |
| B4 | `/goal` persistent completion + evaluator + turn-end gating | CC | ❌ | **T-23** |
| B5 | LSP code intelligence tools | CC, OpenCode | ❌ | **T-22** |
| B6 | Module declares its config schema; shells render the settings UI | DSH | ❌ | **T-24** |
| B7 | Module hot reload (authoring loop) | DSH, Pi | ❌ | **T-24** |
| B8 | `ignorable` event envelope (unknown event types are safe to ignore) | DSH | ✅ applied 2026-10-05 | ADR-0003 |
| B9 | Capability-seam naming discipline (Service Definition pkg + provider pkgs) | DSH | ✅ concept | ADR-0004 wording |
| B10 | Monotonic denial (`guard`) | DSH, CC | ✅ implemented 2026-10-08: `loong-config` merges per key kind (free-override / narrow-only / add-only / reference), the built-in ladder is the ceiling of permissiveness, and the PDP rule names the layer that narrowed it (`profile:project:write_workspace`) | ADR-0008, `loong-config` |
| B11 | `/btw`, Monitor, cache-hit stats, `/init`, `/doctor`, `@path` imports, description budgets | CC | ❌ | **T-25** |
| B12 | Skills/commands hot reload for skills authors | Pi | ❌ | **T-24** |
| B13 | Multi-kind hooks + deterministic-enforcement framing | CC | ✅ (shell + HTTP shipped 2026-10-07; MCP pending T-15) | ADR-0007 §7, `loong-hooks` |
| B14 | Sandbox self-test before first tool call | Codex | ✅ | ADR-0007 |
| B15 | Capability dial instead of model picker; silent re-route as frontier moves | Amp | ✅ gateway mode | ADR-0005 + ADR-0008 profiles; local mode keeps the picker deliberately |
| B16 | Context ring from ledger data | Cursor | ✅ | ADR-0006 |
| B17 | Capability registry as pure data | Aider | ✅ | ADR-0004 |
| B18 | Uniform tool interface incl. built-ins | Goose | ✅ | ADR-0004 |
| B19 | Spec-first with size-scaled ceremony (never spec-as-source) | Kiro | ✅ | T-20 |
| B20 | Two-phase sandboxed environments (setup with secrets, then locked-down agent phase) | Codex | ⏸ | relevant when/if runners return |
| B21 | `/batch`-style fan-out: N worktree subagents each opening a PR | CC | ⚠️ | ADR-0011 + T-20 |

---

## C. Where we are deliberately stronger

| # | Property | Why CC/DSH structurally can't match it |
|---|---|---|
| C1 | **Cost governance as policy**: profiles, gateway routing where the keys live, hard caps refused at the gateway and `deny`ed locally, escalation as auditable events | CC has subscription windows and `/usage`; DSH leaves budgets to plugins |
| C2 | **Org policy distribution**: signed packs, monotonic layers, org > project > user | CC has managed settings; DSH has none. **The signed envelope ships and is verified** (ADR-0016): a pack is Ed25519-signed under a pinned key and checked on every start before it can occupy the control layer. What is *not* signed is the **local** org file, `/etc/loongagent/profile.toml`, which an administrator owns; that file — not the pack — is the one that must not be called tamper-resistant |
| C3 | **Control plane for aggregate audit/statistics** (opt-in, allow-listed uplink) | CC is per-user; DSH has no control plane |
| C4 | **Model-agnostic by design**: any provider, any local model, no vendor lock | CC is Claude-first; DSH is DeepSeek-first |
| C5 | **Session portability**: export/import bundles with ancestry, approvals never travel (ADR-0014) | CC has local JSONL but no first-class portable bundle |
| C6 | **Self-hosted everything**: managed or on-prem same code, including the control plane | CC is SaaS-bound for org features |

---

## D. Deliberate "no"s (kept together so they don't get re-litigated)

| # | Not doing | Why |
|---|---|---|
| D1 | In-process **third-party** code in v1 | Trust boundary; revisit with a provenance tier when outsiders actually arrive (ADR-0004) |
| D2 | Logic-bearing **client UI plugins** | Thin clients, zero agent logic (ADR-0009). *Our own* declarative panels are in scope — see **T-24** |
| D3 | Multi-user shared live sessions | ADR-0010 |
| D4 | Session **sync** service (backend holds session state) | ADR-0012; file-based export/import instead (ADR-0014) |
| D5 | Cross-user / scheduled orchestration, cloud runners | No use case yet; local worktrees only (ADR-0011) |
| D6 | Scheduler for local agents | One orchestrator: the parent's plan (ADR-0011) |
| D7 | Editor fork; desktop app; CI surface | ADR-0009 |
| D8 | Vector DB in v1 | Structural retrieval first (ADR-0006/T-15) |
| D9 | Marketplace in v1 | Signed internal catalog later; git-URL installs at project/user layers |
| D10 | Server-side live **routing that does not hold the keys** — a routing brain calling providers through a client that owns the credential | Routing follows the keys: whoever holds the credential calls the provider and decides (ADR-0005). Gateway mode's routing *is* server-side because the gateway holds the keys and pays; local mode has no router at all. The 2026-10-02 "server never routes" claim is superseded; what remains rejected is routing authority without the keys |
| D11 | Hidden **context injection** — anything reaching the model that the user cannot see or review | The context ledger is the only write path and there is no side channel to the model: plugins, MCP servers, skills, hooks and subagents may only *propose* entries (ADR-0006) |
| D12 | Session **merge** — reconciling two session logs into one | There is no sync, so there is nothing to merge; import keeps the original id when it is absent locally and records `importedFrom` on collision (ADR-0014 §5) |
| D13 | Automatic cross-session **memory sharing** — one session's memory reaching another without an explicit act | Sessions, their trees and personal memory are the never-auto-shared side of ADR-0010's hard boundary; sharing is an explicit human act and reuse is an explicit import (ADR-0010, ADR-0014) |
| D14 | Session **summaries as training data**, or written to the control plane | Summaries derive from session content, and the uplink is an allow-list with session bodies and transcripts outside the contract, so there is no channel that collects or trains on them (ADR-0012) |
| D15 | Using the **main model** for synthesis — summaries and decision extraction | The understanding layer is the optionally-installable part and the retrieval layer is model-free, so synthesis may not ride on the model the session already has (ADR-0017 §1, *Proposed*) |
| D16 | **Vector retrieval as the main path** — permanently, not only in v1. Keyword and entity retrieval stay the main path; semantic/vector retrieval is only ever an enhancement | The main path must be explainable and verifiable with `grep`-like deterministic behaviour; a vector index answers "can I find it", not "what should the foreground carry". D8 defers a vector DB for v1 alone — this one is permanent (ADR-0017) |

---

## E. Amendments

### Applied

- **E1 · ADR-0006 §4** — ✅ **2026-10-05**: compaction **clears stale tool outputs
  first, then summarizes**, and **keeps the newest window verbatim** (default
  ≈20k tokens; a profile parameter, so the org may cap it and the user may
  tighten it). Compaction stays a visible event.
- **E2 · ADR-0007 §7 / ADR-0004** — ✅ **2026-10-05, narrowed**: hooks now have
  **three v1 kinds** (shell / HTTP / MCP tool) behind one verdict contract, plus
  a fixed lifecycle event set (session start/end, user-prompt submit, pre/post
  tool use, permission requested/denied, subagent start/stop, pre/post
  compaction, file changed, cwd changed). **LLM and subagent hooks are deferred
  to v2** — both spend tokens and the second recurses, so they belong with the
  Guardian reviewer and the goal evaluator (T-23). HTTP hooks are the one
  explicit exception to "nothing leaves the machine": opt-in, org-pinnable, a
  network action class under the PDP.
- **E3 · T-18 (T-16 merged in)** — ✅ **2026-10-05**: a **command is a
  manually-invoked skill** — one loader, one frontmatter contract, one directory
  convention; a legacy `commands/` directory is read as skills.
- **E4 · ADR-0003** — ✅ **2026-10-05**: every event carries a
  **forward-compatibility envelope** with an explicit `ignorable` marker;
  readers skip unknown ignorable types, writers classify every type, and core
  conversation events are **not** ignorable (fail loudly rather than render a
  wrong session). This is what lets our own modules version independently.

---

## F. New topics created from this checklist

| Topic | What |
|---|---|
| **T-22** | LSP-backed code intelligence tools (definitions, type errors, references) |
| **T-23** | Persistent goal: completion condition + per-turn evaluator + turn-end gating with a circuit breaker |
| **T-24** | Module metadata and lifecycle: declared config schema rendered by shells, module hot reload, declarative panels (our own surfaces) |
| **T-25** | Interaction smalls: `/btw`, Monitor, prompt-cache stats, `/init`, `/doctor`, `@path` imports, description token budgets |

---

## How this document gets used

1. **A** is the parity ledger: anything still ❌/⚠️ is either scheduled, or it
   moves to **D** with a reason.
2. **B** is the absorption backlog; items with an **E** reference need an ADR
   amendment first.
3. **C** is what we lead with in positioning and design reviews — the firm-facing
   half that CC and DSH structurally cannot serve.
4. This checklist is *not* the roadmap; it feeds `02-topics.md` and the ADRs.
   Nothing here is "Agreed" until the owner signs off in conversation.

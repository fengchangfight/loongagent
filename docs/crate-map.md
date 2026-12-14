# Crate map

Generated from the `ALLOWED` edges in `scripts/layering_rules.py`, which
`scripts/check-layering.sh` enforces in CI. Regenerate it with:

```
python3 scripts/layering_rules.py --emit-map . > docs/crate-map.md
```

Dependencies may only point **down**: the schema depends on nothing, the
kernel never depends on a surface, and a client never reaches back into the
kernel. The edges below are every internal dependency allowed; anything not
listed is a violation. The middle column is each crate's own `//!` header.

| Crate | What it is | Allowed dependencies |
|---|---|---|
| `loong-challenge` | The debate-driven design-document enhancement service: `loongagent challenge`. | `loong-config`, `loong-kernel`, `loong-providers`, `loong-roster`, `loong-schema` |
| `loong-config` | Configuration and profile layering: one stack, four merge kinds, and a secret path that is a reference (ADR-0008). | `loong-schema` |
| `loong-context` | Layered, reversible context memory: a disposable derived store over the event log. | `loong-eventlog`, `loong-http`, `loong-schema` |
| `loong-control` | The control-plane client and server: fetch and verify a profile pack, cache it, and serve it. | `loong-config`, `loong-http`, `loong-pack` |
| `loong-eventlog` | Write and read the append-only JSONL event log that is one session's source of truth. | `loong-schema` |
| `loong-hooks` | Lifecycle hooks: the deterministic veto channel around the loop, allow / ask / deny only (ADR-0007 §7). | `loong-http`, `loong-manifest`, `loong-proc`, `loong-schema` |
| `loong-http` | Carry one HTTP request — a JSON POST or a page GET — over HTTP/1.1, plain or TLS, with bounded timeouts and a bounded reply. | — |
| `loong-index` | Answer tree, search and count queries from a disposable SQLite copy of the JSONL log. | `loong-eventlog`, `loong-schema` |
| `loong-kb` | The lightweight local markdown knowledge base: index, retrieval, cited chat. | `loong-config`, `loong-providers` |
| `loong-kernel` | The fixed kernel (ADR-0004): the model+tool loop and the context ledger that is its only write path. | `loong-config`, `loong-context`, `loong-eventlog`, `loong-hooks`, `loong-index`, `loong-mcp`, `loong-providers`, `loong-roster`, `loong-sandbox`, `loong-schema`, `loong-skills`, `loong-tools` |
| `loong-manifest` | Gate repository manifests behind a human trust decision and a change-detection hash. | — |
| `loong-mcp` | MCP: external tools behind the same `Tool` interface as the built-ins. | `loong-http`, `loong-manifest`, `loong-protocol`, `loong-schema`, `loong-tools` |
| `loong-pack` | Sign and verify the one envelope every distributed artifact travels in. | — |
| `loong-plugin` | Plugins: install a reviewed checkout's skills by name, and never its hooks, servers or code. | `loong-config`, `loong-skills` |
| `loong-proc` | Run a child process with bounded output, a hard timeout and teardown of its whole tree. | — |
| `loong-protocol` | Define the JSON-RPC 2.0 envelopes and one-line framing that carry schema messages between surfaces and the server. | `loong-schema` |
| `loong-providers` | Model providers behind one `Model` interface, so the kernel never learns which vendor answered (ADR-0004). | `loong-http`, `loong-schema` |
| `loong-reverse-analysis` | The analyzers that turn a parsed target into findings, call graphs and values. | `loong-reverse-disasm`, `loong-reverse-evidence`, `loong-reverse-formats`, `loong-reverse-js` |
| `loong-reverse-disasm` | Instruction decoding and the function-level view over it (x86, ARM, wasm). | `loong-reverse-formats` |
| `loong-reverse-engine` | The reverse-engineering engine: sessions, targets, tools, projects and the tool registry. | `loong-reverse-analysis`, `loong-reverse-disasm`, `loong-reverse-evidence`, `loong-reverse-formats`, `loong-reverse-js`, `loong-reverse-platform` |
| `loong-reverse-evidence` | The evidence record: what a tool observed, in what environment, with what limits. | — |
| `loong-reverse-formats` | Parsers for the container formats a target ships in (ELF, Mach-O, PE, WASM, archives). | — |
| `loong-reverse-js` | JavaScript bundle parsing: modules, sources, and recovery of original files. | — |
| `loong-reverse-mcp` | The MCP server: JSON-RPC over stdio, its tool list, and the `loongagent-reverse` binary. | `loong-reverse-engine`, `loong-reverse-evidence`, `loong-reverse-platform` |
| `loong-reverse-mcp-bin` | `loong-reverse-mcp`: the reverse-engineering MCP stdio server loongagent launches. | `loong-reverse-engine`, `loong-reverse-evidence`, `loong-reverse-mcp`, `loong-reverse-platform` |
| `loong-reverse-platform` | The operating-system layer: starting a program, reading and writing files, sync. | `loong-reverse-evidence` |
| `loong-reverse-testkit` | Fixtures the vendored tests share: built binaries and bundles to analyse. | — |
| `loong-reverse-ui` | Serve the reverse study tab — the project list, the notes, the files and the page. | `loong-web` |
| `loong-roster` | The roster format — the declarations that say which agents may exist, parsed and validated before any agent does. | — |
| `loong-sandbox` | The policy decision point: allow, ask or deny plus the rule that fired, and never a widening. | `loong-schema` |
| `loong-schema` | Own the single source of truth for every message on the wire, generated once for Rust and TypeScript. | — |
| `loong-server` | The local agent server: one session, JSON-RPC over stdio, every event streamed before the response. | `loong-eventlog`, `loong-kernel`, `loong-protocol`, `loong-schema` |
| `loong-skills` | Skills and commands: markdown content loaded by description and expanded only on invoke. | `loong-schema`, `loong-tools` |
| `loong-tools` | Tools behind one interface, with autonomy allocated per action and confinement on children that go through `ExecContext`/`loong_proc` (ADR-0004, ADR-0007). | `loong-http`, `loong-proc`, `loong-schema` |
| `loong-tui` | The terminal client: render the server's event stream and send intents, holding no agent logic. | `loong-protocol`, `loong-schema` |
| `loong-tui-app` | The full-screen terminal surface: the state machine, layout and palette behind ratatui's screen. | `loong-schema`, `loong-tui` |
| `loong-web` | Serve the embedded browser page and bridge WebSocket lines to the same JSON-RPC server. | `loong-config`, `loong-schema` |
| `loongagent` | The `loongagent` binary: parse the command line, resolve the one session and the one configuration, and dispatch. | `loong-challenge`, `loong-config`, `loong-context`, `loong-control`, `loong-eventlog`, `loong-hooks`, `loong-http`, `loong-index`, `loong-kb`, `loong-kernel`, `loong-manifest`, `loong-mcp`, `loong-pack`, `loong-plugin`, `loong-proc`, `loong-protocol`, `loong-providers`, `loong-reverse-ui`, `loong-roster`, `loong-sandbox`, `loong-schema`, `loong-server`, `loong-skills`, `loong-tools`, `loong-tui`, `loong-tui-app`, `loong-web` |

# Knowledge base: `loongagent kb` — lightweight local markdown KB with cited chat

- **Date:** 2026-11-28
- **Status:** Agreed
- **Scope:** new crate `crates/kb`, new CLI subcommand `kb`, new web page; no
  change to existing web, kernel, or session behaviour.

## 1. Problem

The user keeps a personal knowledge base of markdown files (up to ~10,000
files, realistically fewer) and wants to chat with it: ask a question in
natural language, get an answer grounded in the KB, and see the citations
(original document and chunk) with click-to-preview. Existing options either
require an embedding model plus a vector database (heavy, another service to
run), or are full note-taking apps (Obsidian) rather than a chat surface.

The design must stay lightweight: no embedding model, no vector database, no
extra services, and it must never modify the user's markdown files.

## 2. Solution

A new CLI subcommand `loongagent kb` treats the current working directory as
the knowledge-base root and serves a minimal web UI on its own port, separate
from `loongagent web`. The UI is a single page: a session list on the left, a
multi-turn chat on the right. Each assistant answer carries numbered citations;
clicking a citation opens a preview of the source markdown scrolled to the
cited chunk.

Retrieval is a lightweight pipeline in place of embeddings:

1. **Lexical index** — SQLite FTS5 over chunked markdown, with two tokenizers
   to handle mixed Chinese/English content (see §5).
2. **LLM query expansion** — the user's question (plus recent conversation for
   pronoun resolution) is sent to the configured remote provider, which returns
   expanded query variants: synonyms, related terms, possible English/Chinese
   equivalents, hypothetical titles. These drive multiple FTS5 queries whose
   results are fused. On timeout or failure the pipeline falls back to the raw
   keyword query, so the KB stays usable without a model.
3. **Fusion and weighting** — results are fused by reciprocal rank, then
   weighted by metadata (document title match, frontmatter tags, recency).
4. **Cited answering** — the top chunks are sent to the provider with explicit
   citation instructions; the answer must cite by chunk number, and every
   citation is validated against the retrieved set before rendering.

The markdown files are the only source of truth. The index is a derived
artefact under `.loongagent-kb/` in the KB root and can be rebuilt from scratch
at any time; the KB never writes to the user's markdown.

## 3. User flow

- `cd ~/notes && loongagent kb` starts the server. First run creates
  `.loongagent-kb/` and builds the index; a progress line counts files.
- The page opens at `http://127.0.0.1:<port>` (default **3310**, distinct from
  `loongagent web`'s 3000; `--port` overrides).
- The user picks or creates a session, types a question, and watches the answer
  stream in. Citations render as `[1] [2] …`; clicking one opens a side
  preview showing the chunk in context with a link to the file path.
- Multi-turn: follow-ups like "what about the second one?" are rewritten with
  conversation context at the query-expansion step before retrieval.
- The user edits markdown files in any editor; a file watcher re-indexes
  changed files within seconds. A consistency check on startup catches changes
  made while the server was off.

## 4. Architecture

New crate `crates/kb`, plus a thin `crates/cli/src/kb.rs` subcommand module.

```text
loong kb (cli) ──► loong_kb::serve(root, config)
                        │
        ┌───────────────┼────────────────────┐
        ▼               ▼                    ▼
   index (FTS5)    retriever            web (HTTP+WS)
   - chunking      - query expansion    - session list page
   - scan/watch    - fusion+ranking     - chat page (WS)
   - metadata      - citation set       - preview endpoint
        │               │                    │
        └─────── sessions (.loongagent-kb/sessions/*.jsonl)
                        │
                 providers (existing remote provider client)
```

The crate depends on `loong_providers` (remote chat provider config and HTTP
client), `loong_config` (api_key resolution), `rusqlite` (bundled, already in
the workspace), `axum`/`tokio`/`tokio-tungstenite` (already used by
`crates/web`), and `notify` for file watching. It does **not** depend on the
kernel: KB chat is a retrieve-then-answer loop with no tool calls, no approval
flow, and no event tree. This keeps the kernel's semantics untouched and the
KB usable as a standalone tool.

## 5. Index

### Storage

One SQLite database at `.loongagent-kb/index.db`. WAL mode. Tables:

- `documents` — one row per markdown file: path (relative to root), mtime,
  size, content hash, title (first `#` heading or filename), frontmatter tags,
  word count, indexed_at. Unique index on path.
- `chunks` — chunk text, document id, heading path (e.g. `Guide > Install`),
  start/end line numbers, position in document.
- `chunks_fts` — FTS5 virtual table over chunks, content-linked, two columns
  tokenized differently (see below), plus `title` and `tags` columns with
  higher FTS5 column weights.

### Tokenization for mixed Chinese/English

FTS5's default `unicode61` tokenizer splits on whitespace and punctuation,
which works for English but treats a whole Chinese paragraph as one token.
The plan covers both languages with two indexed columns of the same text:

- `text_trigram` — the built-in `trigram` tokenizer. Any 3-character substring
  matches, so Chinese words and phrases are retrievable without a dictionary;
  it also gives substring/prefix tolerance for English. Trigram requires FTS5
  ≥ SQLite 3.34, which bundled rusqlite satisfies.
- `text_stem` — `porter unicode61`, giving English stemming (`running` ≈
  `run`). Queries containing CJK characters skip this column; ASCII queries
  hit both.

Both query variants from the expansion step run against both columns; fusion
handles duplicates.

### Chunking

Markdown is split on ATX headings (`#`…`######`). A chunk is the text under a
heading until the next heading of same-or-higher level. Chunks longer than
~1200 characters are split at paragraph boundaries with one paragraph of
overlap; chunks under ~200 characters are merged with the previous chunk in
the same section. Paragraph boundaries win over the cap: when a window holds a
single paragraph the next chunk starts at the following paragraph (there is
nothing to overlap), and one paragraph longer than the cap is kept whole rather
than cut mid-paragraph. Each chunk records: document path, heading path, start and
end line numbers (1-based), and its ordinal position. Frontmatter (YAML
`---` block) is parsed only for `title` and `tags`; the frontmatter body is
not indexed as content.

### Consistency and watching

- **Startup scan**: walk `*.md` (excluding `.loongagent-kb/` and common
  non-content dirs like `.git`, `node_modules`), compare mtime+size against
  `documents`, and re-index new/changed/deleted files. At ≤10k files this is
  a few seconds of stat calls plus parsing only what changed.
- **Watcher**: `notify` watches the root shallowly and every content directory
  below it recursively, using the same exclusions as the scan (`.git`,
  `.loongagent-kb`, `node_modules`, `target`). Watching `target/` recursively is
  what makes the OS refuse the watches when the KB is started at a repository
  root, so it is never watched; a directory created at the root while the
  server runs is watched from then on. Create/modify events debounce 500 ms per
  path and re-index that file; delete events remove its chunks. Debounced
  batches cap at one re-index transaction per second. If the OS still refuses a
  watch, the server warns and keeps serving: the startup scan is correct, and
  edits are picked up on restart.
- **Full rebuild**: `loongagent kb --reindex` drops and rebuilds the index.
  Since the index is derived, corruption is recoverable by deleting
  `.loongagent-kb/index.db`.

Indexing is atomic per file: parse → chunk → replace the file's rows in one
transaction. A crash mid-file leaves the previous version indexed, never a
half-indexed file.

## 6. Retrieval

Per user question:

1. **Query expansion** — one chat completion to the configured provider with a
   short system prompt: given the question and the last few turns, output (a)
   a rewritten self-contained question (resolving "it", "that one", etc.),
   (b) up to 6 query variants including synonyms and cross-language
   equivalents, (c) up to 3 hypothetical document titles. Response is JSON;
   parse failure or a 3-second timeout yields the raw question as the only
   variant. Expansion runs with `max_tokens` capped small (≤ 300) to keep
   latency down.
2. **Multi-query FTS5** — each variant runs `MATCH` against `chunks_fts`
   (both tokenized columns), collecting top-20 per variant with BM25 scores.
3. **Fusion** — reciprocal rank fusion (k=60) across variants, then
   multiplicative boosts: title column hit ×1.5, tag hit ×1.3, document
   modified within 30 days ×1.1. Cap: top 8 chunks, at most 3 per document
   (diversity), skipping chunks that are near-duplicates of an already-chosen
   chunk (same document and overlapping line range).
4. **Citation set** — the chosen chunks become the numbered citation set
   `[1..N]` with their metadata. This set is stored in the turn record so the
   preview endpoint can serve it later.

## 7. Answering and citations

The answering prompt carries: the system instruction (answer from the
provided chunks; cite with `[n]` after each claim that comes from a chunk; if
the chunks don't contain the answer, say so and answer from general knowledge
without citations; never invent a citation number), the numbered chunk texts
with their source labels (path + heading), and the conversation history
(compacted: last ~10 turns verbatim, older turns summarized if present).

General-knowledge fallback is allowed but must never pass as KB content, and
the user must always be able to tell which is which:

- **Prompt level** — when the answer draws on anything outside the provided
  chunks, the model must say so in plain words (e.g. "this part is not from
  your knowledge base; it is my general knowledge") and must not attach
  citation markers to that content.
- **UI level** — an assistant message with zero citations renders a visible
  banner ("this answer cites nothing from the knowledge base — it comes from
  the model's general knowledge"), so even if the model forgets to
  self-declare, the user still sees the distinction.

After the stream completes, citations are **validated**: every `[n]` must be
in `1..=N`. Out-of-range citations are stripped from the rendered answer and
logged. Answers render citation markers as clickable chips.

The citation chip opens a preview: `GET /api/chunk/{id}` returns the raw
markdown lines of the chunk plus surrounding context (10 lines before/after),
rendered as formatted markdown in a side panel with the file path, heading
path, and line range. The preview reads the file from disk, so edits between
indexing and preview show current content; if the file vanished, the stored
chunk text from the index is shown with a "file removed" note.

## 8. Web surface

Single self-contained page embedded in the binary via `include_str!`, same
pattern as `crates/web`, served by an independent axum server. Two views:

- **Session list** — sessions from `.loongagent-kb/sessions/`, titled by the
  first user message, sorted by last activity. "New session" button; delete
  button per session.
- **Chat** — message list (user/assistant), streaming assistant output, a
  collapsible "retrieved chunks" strip under each assistant message (chunk
  number, title, path), clickable citations, citation side-preview panel, and
  a status line showing KB root, file count, and index state
  (`indexing 42/…` / `ready`).

### Header: where the knowledge base is

A knowledge base is a directory, so the page always says which one. The
header shows the absolute KB root with the middle elided when the line is
narrow (the first and last segments always stay readable), the full path in a
tooltip, and a click that copies it. The path comes from `root` in
`GET /api/status`; nothing new is stored.

### Header: model selection

Chat needs a model, so the page offers every model the profile defines —
the same `[[models]]` list `loongagent web` shows, not a separate KB list.
The bar renders one slot per model, all on screen, the current one lit; a
click switches, and `alt+n` / `alt+p` cycle. It deliberately omits
`loongagent web`'s "add a model" panel: that edits the profile and is not a
knowledge-base concern (spec §13).

Selection is **server-wide**, not per session or per tab: there is one KB
process, one selected model, and every tab shows the same one (a reload
re-reads it). Two flags shape it: `--model NAME` picks the model selected at
startup, and without it the profile's `[router] default` wins, falling back to
the first `[[models]]` entry.

`GET /api/models` returns `{models:[{name}], selected}`, and
`POST /api/models/select` `{name}` switches and echoes `{selected}`; an
unknown name is a 400-style `{error}` and changes nothing. When the profile
defines no model the page shows the §10 search-only banner and the bar is
hidden.

Transport: one WebSocket per chat for the turn stream, mirroring the web
crate's bridge pattern but with a far smaller message vocabulary
(`user_message`, `chunk`, `answer_done{citations}`, `error`). HTTP endpoints:
`GET /api/sessions`, `POST /api/sessions`, `DELETE /api/sessions/{id}`,
`GET /api/session/{id}/history`, `GET /api/chunk/{id}`, `GET /api/status`,
`GET /api/models`, `POST /api/models/select`.
The server binds `127.0.0.1` only; `--port` selects the port; the CLI prints
the URL and tries to open the browser, like `loongagent web`.

## 9. Sessions

KB sessions are deliberately not kernel sessions. Each is a JSONL file
`.loongagent-kb/sessions/<ulid>.jsonl` with one record per message:

```json
{"role":"user","content":"...","ts":...}
{"role":"assistant","content":"...","citations":[chunk_ids],"ts":...}
```

A turn record additionally stores the rewritten query and the retrieved set
for reproducibility. No event tree, no undo, no approval states. Deleting a
session is deleting the file.

## 10. Provider configuration

A KB needs a chat-completions-compatible endpoint for expansion and answering.
It reads **the same model list as `loongagent web`**: the `[[models]]` entries
in the config tree (`~/.loongagent/local.toml` locally, or a `--profile` file),
each with its name, provider kind, endpoint and api_key reference. The key
reference is resolved by the same code path and with the same env-first rules
as the main agent, so there is one place to configure a model, not two. That
includes loading the env files (`~/.loongagent/env`, then the workspace's
`.env`) *before* any reference is resolved: a `provider = "deepseek/…"` line
expands to `env:LOONG_DEEPSEEK_KEY`, and with the file unloaded the adapter is
built with no key and the provider answers 401. The other commands get this
step from `Args::parse`; `kb` parses its own flags, so it performs the step
itself. The `LOONGAGENT_BASE_URL` / `LOONGAGENT_MODEL` / `LOONGAGENT_API_KEY`
environment pair is read only as a fallback when the profile defines no model
at all, so a script that never wrote a profile still answers.

The KB picks one model per turn from that list (spec §8: the choice is
server-wide). `--model NAME` selects the startup model; otherwise `[router]
default` wins, then the first entry.

When no provider is configured, the server still starts: retrieval works with
raw keyword queries and the UI shows retrieved chunks with a clear "no model
configured — showing search results only" banner instead of synthesized
answers. This keeps the KB useful as a pure search interface.

Expansion and answering use the selected model. `--expand-model` is parsed but
not wired yet: it has no effect, and the CLI says so at startup rather than
silently ignoring it.

## 11. Failure modes

- **No provider / provider down** — keyword-only retrieval, banner in UI, no
  synthesis. Citations still clickable.
- **Expansion timeout or bad JSON** — fall back to the raw question; log a
  warning; the answer is still produced.
- **Empty retrieval** — the answering prompt tells the model to say nothing
  was found and avoid fabricating citations; it may still answer from general
  knowledge per §7 (self-declared, uncited, banner in the UI); UI shows "no
  matching chunks".
- **File changed between index and preview** — preview reads live content;
  heading-path mismatch is possible but harmless (context lines still render).
- **Index database corrupt** — detect on open, rename to `index.db.corrupt`,
  rebuild from scratch.
- **Huge files** — files over 1 MiB are indexed (chunked) but capped at 200
  chunks each to keep index size sane; noted in status.
- **Binary / non-UTF8** — skipped with a warning in status, never crashes.

## 12. Scale assumptions

Target: ≤ ~10,000 markdown files, ≤ a few hundred MB total, on a local
filesystem, single user, single machine. SQLite FTS5 handles this with
sub-second queries and a single-file index. No sharding, no background
service, no daemon: indexing happens in the `kb` process. Design choices that
would change past ~100k files (chunk caps, fusion breadth) are constants in
one place, not architecture.

## 13. Non-goals

- No embedding models, no vector database, no GPU.
- No note editing in the UI — the KB is read-only over markdown; editing
  happens in the user's editor.
- No wiki-link graph (`[[links]]`) traversal or backlink panel in v1; the
  schema does not preclude adding it later.
- No multi-user, auth, or network exposure beyond localhost.
- No kernel integration (no tools, no agent loop) — the KB chat is retrieval
  plus answering only.
- No PDF/Word/code indexing — markdown only.

## 14. Verification

- `cargo test -p loong-kb` — chunking (heading splits, long-chunk split,
  merge), tokenizer behaviour on Chinese and English strings, fusion math,
  citation validation, session JSONL roundtrip, watcher debounce logic, FTS5
  schema migration on open.
- `cargo test -p loong-cli` — `kb` subcommand arg parsing.
- `scripts/check.sh` — full gate including module contracts and docs checks.
- Manual smoke: point at a directory of mixed-language notes, run
  `loongagent kb`, ask a question in Chinese and in English, click a citation.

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
extra services, and the index must never modify the user's markdown files. The
page may — on the user's explicit request, through the note routes of
`2026-12-05-kb-note-tree-editor.md` — but retrieval never does.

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
at any time; the index never writes to the user's markdown. The page does write
it, but only what the user typed or asked for, under the separate rules of
`2026-12-05-kb-note-tree-editor.md`.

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
- The same page is also where notes get written: a tree of the root sits left
  of the session list, and a click opens the note in a panel over the chat that
  autosaves and can be docked back to a bar
  (`2026-12-05-kb-note-tree-editor.md`). Chat and writing share one page, so a
  question about a note can follow the edit that changed it.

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
  size, title (first `#` heading or filename), frontmatter tags, indexed_at.
  Unique index on path. mtime+size is what decides "indexed" versus "changed"
  (§8, Status), so they are part of the row rather than a separate hash.
- `skipped` — one row per file that could not be indexed: path, reason, and the
  mtime+size it failed at. The failed pass writes it, a later success clears it.
  It exists so a file that *cannot* be indexed is distinguishable from one that
  has not been got to yet — otherwise the status line would warn forever about
  a problem no scan can fix.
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
  non-content dirs like `.git`, `node_modules`), compare the fingerprint
  (mtime+size, refined by the content hash below) against `documents`, and
  re-index new/changed/deleted files. At ≤10k files this is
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
- **Periodic backstop**: a wedged or event-dropping watcher is silent, so every
  30 minutes the server runs a full `sync_scan` regardless, under the same
  index mutex. It is what catches the failure the watcher cannot report. A
  watcher that already kept up makes the periodic scan a cheap all-in-sync
  no-op, so the two do not fight; a failed periodic scan logs and retries on
  the next tick.
- **Full rebuild**: `loongagent kb --reindex` drops and rebuilds the index.
  Since the index is derived, corruption is recoverable by deleting
  `.loongagent-kb/index.db`.

**Fingerprint**: a file is identified by its relative path; whether it changed
is decided by a hybrid check. The scan first compares mtime+size (cheap
`stat`); only when either moved does it read the file and compare its SHA-256
against the stored `content_hash`. A matching hash is a `touch` — mtime/size
are refreshed and the chunks are left alone; a differing hash re-indexes. This
makes change detection exact without paying full I/O on every scan.

Indexing is atomic per file: parse → chunk → replace the file's rows in one
transaction. A crash mid-file leaves the previous version indexed, never a
half-indexed file. A file that fails to index is recorded in `skipped` with the
reason, so the failure is visible (§8, Status) instead of silently absent.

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
pattern as `crates/web`, served by an independent axum server — self-contained
in the sense that matters: one binary, no build step, and no CDN at runtime.
The one third-party bundle, the markdown editor, is vendored under
`crates/kb/assets/vendor/` at a pinned version and served from the same origin
(`2026-12-05-kb-note-tree-editor.md`). Three columns — the note tree, the
session list, the chat — plus a note panel that opens over the chat:

- **Note tree** — the KB root as a directory tree, ordered by
  `.loongagent-kb/order.json` rather than alphabetically, with per-node move,
  rename, delete and create; a filter box for names, a search box over the
  existing index, and a ZIP download of the whole set or one subtree. Clicking a
  note opens the **note panel**: a source/WYSIWYG/preview markdown editor that
  autosaves, docks to a one-line bar and closes without losing text. It writes
  markdown, so it is the one part of the page that is not read-only. Ordering
  rules, operations, saving, conflicts, search and export are owned by
  `2026-12-05-kb-note-tree-editor.md`; the routes are listed there.

The page carries the loongagent icon twice, as the same bytes: `favicon.png`
in the tab (`<link rel="icon">`) and small in the header beside the title. The
`kb` server is its own origin, so it cannot borrow the chat page's icon from
`crates/web` — it keeps its own copy under `crates/kb/assets/`. `/favicon.png`
and the browsers' unprompted `/favicon.ico` request both answer with it, so the
tab shows the icon without the page having to be believed about the path.

- **Session list** — sessions from `.loongagent-kb/sessions/`, titled by the
  first user message, sorted by last activity. "New session" button; delete
  button per session.
- **Chat** — message list (user/assistant), streaming assistant output, a
  collapsible "retrieved chunks" strip under each assistant message (chunk
  number, title, path), clickable citations, citation side-preview panel, and
  a status line showing KB root, how much of the knowledge base is indexed
  (`128/130 files`), and the model state.

  Streaming is a promise the server must keep, not a decoration. The page shows
  a "thinking" bubble **the moment the question is sent** — never a silent gap:
  - `{type:"stage",stage}` frames report progress before any answer text:
    `retrieving` (the search, including the query-expansion model round-trip it
    performs) and `answering` (the answer model is now being called). The first
    frame of a turn is a `stage`, so feedback is immediate.
  - `{type:"chunk",delta}` frames carry answer text as the model writes it,
    forwarded while the model is still running — not collected and replayed
    when the turn is over.
  - `{type:"answer_done",answer,citations,sources,hits,rewritten}` closes the
    turn. It carries the **validated** final answer, and the page replaces the
    streamed preview with it: streaming is a preview (the provider contract says
    so), so citation markers stripped during validation must not survive on
    screen. `sources` — one `{n,chunk_id,path,heading_path}` per citation — is
    what the chips are labelled from, and the same array is what history returns
    (§9), so a reloaded conversation renders exactly like a live one.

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
click switches, and `alt+n` / `alt+p` cycle. Beside the slots a `＋ model`
button opens **the same panel `loongagent web` opens**: pick a provider, paste
its key, list its models, tick what this machine should offer, save. It is not
a second editor with its own rules — the four answers the panel needs
(`model.configured`, `model.providers`, `model.probe`, `model.add`) come from
the same `loong_web::ModelSetup` implementation the web surface is handed, and
that implementation writes `local.toml` and `~/.loongagent/env` the way
`loongagent local add` does (web-surface.md §6). One binary, one editor: a
model added in the KB page is a model `loongagent web` shows, and the reverse.

After a write the server re-reads the profile and rebuilds its model set, so
the bar and the next turn see the new models without a restart; a selected
model that is no longer in the file falls back to the first entry. Unticking
and saving is how a model is turned off — the key stays in `env`, so ticking it
again brings it back without asking for it again.

Selection is **server-wide**, not per session or per tab: there is one KB
process, one selected model, and every tab shows the same one (a reload
re-reads it). Two flags shape it: `--model NAME` picks the model selected at
startup, and without it the profile's `[router] default` wins, falling back to
the first `[[models]]` entry.

`GET /api/models` returns `{models:[{name}], selected}`, and
`POST /api/models/select` `{name}` switches and echoes `{selected}`; an
unknown name is a `{error}` and changes nothing. The panel's four answers are
`GET /api/model/configured`, `GET /api/model/providers`,
`POST /api/model/probe` and `POST /api/model/add`; a write they perform lands
in the same files `loongagent web` writes. When the profile defines no model
the page shows the §10 search-only banner and the bar shows only the
`＋ model` button.

Transport: one SSE stream per chat for the turn stream —
`GET /api/sessions/{id}/events`, frames tagged `stage`, `chunk`,
`answer_done{answer,sources}`, `error`. HTTP endpoints:
`GET /api/sessions`, `POST /api/sessions`, `DELETE /api/sessions/{id}`,
`GET /api/session/{id}/history`, `GET /api/chunk/{id}`, `GET /api/status`,
`POST /api/sync`, `GET /api/scan_log`, `GET /api/models`,
`POST /api/models/select`.
`--port` selects the port; the CLI prints the URL and tries to open the browser,
like `loongagent web`. Where it binds, and who may in, is §8.1.

### 8.1 Reaching the KB from another machine: login behind a reverse proxy

The knowledge base is meant to end up on a cloud server and be reached from a
phone or a laptop, through nginx on the same host. That shapes the design far
more than the flags do:

- **The app keeps binding loopback.** nginx runs beside it, so
  `proxy_pass http://127.0.0.1:3310;` is enough. Nothing has to be exposed by
  the app itself; the only public door is nginx, which is where TLS lives. TLS
  is *not* in this program: a hand-rolled TLS or a bundled certificate store is
  a far larger thing than the whole KB, and nginx already does it better.
- **`--host` exists but defaults to `127.0.0.1`.** It is for the case where
  nginx lives in a container and cannot reach the host's loopback
  (`--host 0.0.0.0`). It is not the normal path.
- **A reachable port with no password is refused, not warned about.** Starting
  with a non-loopback `--host` and no credentials exits with an error. A
  warning scrolls away; a person who meant to add a password later would end up
  serving their notes to the network.

Access control is one username and one password, given at startup:

```
loongagent kb --user feng --password "$KB_PASS"
```

- Both flags are required together: one without the other is an error, because
  a half-configured lock reads as a lock and is not one.
- `LOONG_KB_PASSWORD` is accepted instead of `--password`. Command-line
  arguments are world-readable through `ps` on the same machine, so the
  environment variable is the better habit; the flag stays for a one-off run.
- With no credentials the KB behaves exactly as before: everything open,
  loopback only. Personal use on one's own machine does not have to log in.

**What "logged in" means.** The password is not what subsequent requests carry.
`POST /api/login` checks it and, on success, answers with a random 256-bit token
in a `kb_session` cookie — `HttpOnly` (script cannot read it), `SameSite=Lax`
(another site's form cannot ride on it), `Path=/`, and `Secure` when the request
arrived over TLS, which behind nginx means `X-Forwarded-Proto: https`. The token
is held in memory with an expiry; the process ends, the sessions are gone. The
password itself is never written to disk, and no session survives a restart.

Every route except the login page, the login POST, and the icon requires that
cookie. `GET /` without one answers `302` to `/login` rather than the page, so a
bookmark to a private KB shows a login form, not an empty shell.

**The hole a password alone leaves, and the fix.** Cookies are attached to
WebSocket handshakes by the browser and the socket keeps running afterwards; a
page on any other site can therefore open `ws://your-host/ws/<id>` and read the
stream. The server checks the handshake's `Origin` against the request's
`Host` (or `X-Forwarded-Host` when nginx sets it) and refuses a mismatch, with
or without credentials. The check also covers the mutating `POST`/`DELETE`
routes. Requests with no `Origin` at all — `curl`, tests — are allowed: the
header is the browser's statement about where the code came from, and its
absence is not a claim that it came from somewhere hostile.

**nginx, minimally.** The two things that break a copy-pasted proxy config for
this app are the WebSocket upgrade and the idle timeout during a long answer:

```nginx
location / {
    proxy_pass http://127.0.0.1:3310;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $connection_upgrade;   # map "" close / default upgrade
    proxy_read_timeout 3600s;                          # answers can be slow
}
```

`X-Forwarded-Proto` decides the cookie's `Secure` flag; `X-Forwarded-Host` is
what the origin check compares against. Without the former the cookie travels
over plain HTTP; without the latter every origin check fails behind the proxy.

### Header: where the knowledge base is

### Status: how complete the index is

The index is derived, so the only honest claim about it is a comparison with
the files on disk. `GET /api/status` therefore walks the markdown — the same
walk and the same exclusions as the startup scan — stats each file, and
compares mtime+size against what `documents` recorded:

- `on_disk` — markdown files the walk found.
- `in_sync` — files indexed with the mtime+size they have right now.
- `pending` — on disk, not indexed: a file the startup scan or the watcher has
  not caught up with. `pending_paths` names up to 20 of them.
- `skipped` — files that *cannot* be indexed, each with a reason, recorded in a
  `skipped` table by the same pass that failed on it. This distinction is the
  point: a non-UTF8 file is not a file waiting to be indexed, and without the
  table it would sit in `pending` forever — a warning of a problem that does
  not exist. `skipped_files` carries `{path, reason}`.
- `orphaned` — documents in the index whose file is gone; the next scan removes
  them. `orphaned_paths` names up to 20.

`complete` is true when `pending` and `orphaned` are both zero. `skipped` is
deliberately excluded: a skipped file is a known, benign, un-indexable state
(non-UTF8 etc.), not work still to do, so it must not hold completeness below
100% forever. The skipped files still appear on the page with their reasons.
The page renders `128/130 files` and, when that is not complete, appends
`· 2 pending` (`· 1 skipped`, `· 1 orphaned`) as a button: clicking it opens
the list of paths with their reasons, and offers **sync now**
(`POST /api/sync`, which runs one scan and answers with the fresh numbers).
A warning without an action would just be a permanent worry.

The walk costs one `stat` per markdown file — at the §12 ceiling of 10k files
a few tens of milliseconds on a cold cache — and runs only when status is
asked for, never per turn.

## 9. Sessions

KB sessions are deliberately not kernel sessions. Each is a JSONL file
`.loongagent-kb/sessions/<ulid>.jsonl` with one record per message:

```json
{"role":"user","content":"...","ts":...}
{"role":"assistant","content":"...","sources":[...],"retrieved":[chunk_ids],"ts":...}
```

A turn record additionally stores the rewritten query and the retrieved set
for reproducibility. No event tree, no undo, no approval states. Deleting a
session is deleting the file.

A citation is stored as a whole source, not a bare chunk id:

```json
{"n":1,"chunk_id":42,"path":"notes/rust.md","heading_path":"Rust"}
```

Both halves are needed. `n` is the number the answer text shows (`[1]`), and
`chunk_id` is not that number — storing only chunk ids made a reloaded page
print `[42]` where the live page had shown `[1] notes/rust.md`. `path` is what
the chip displays, so history is readable without asking the index, and still
readable after a reindex moved that chunk. Records written before this field
existed load with no sources: the page shows the answer text without chips
rather than inventing labels.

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

The list is not read-only: the page's `＋ model` button adds and removes
entries (§8). It does so through the same `loong_web::ModelSetup` the web
surface implements — provider catalogue, key probe, key file, `[[models]]`
blocks — so a model is configured one way for both surfaces, and `local.toml`
keeps one writer rather than growing a second one inside the KB crate. After a
write the KB re-reads this profile and rebuilds its model set, which is why
`--model` and `[router] default` are re-evaluated at that moment.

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
- **Binary / non-UTF8** — skipped, never crashes; the reason is kept in the
  `skipped` table and shown in status (§8), so it is never mistaken for a file
  that is merely waiting to be indexed. Being a known benign state, it does not
  hold completeness below 100%.
- **Wedged or event-dropping watcher** — the watcher cannot report its own
  failure, so the periodic 30-minute scan (§5) is the backstop that reconciles
  the index with the disk. The next tick re-indexes whatever the watcher
  missed; a failed periodic scan logs and retries.

## 12. Scale assumptions

Target: ≤ ~10,000 markdown files, ≤ a few hundred MB total, on a local
filesystem, single user, single machine. SQLite FTS5 handles this with
sub-second queries and a single-file index. No sharding, no background
service, no daemon: indexing happens in the `kb` process. Design choices that
would change past ~100k files (chunk caps, fusion breadth) are constants in
one place, not architecture.

## 13. Non-goals

- No embedding models, no vector database, no GPU.
- No note editing outside the page's own note panel: the index never writes
  markdown, and the tree/editor is the only writer the KB ships
  (`2026-12-05-kb-note-tree-editor.md`).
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
  schema migration on open, and the login guard (§8.1): a stranger gets 401,
  a wrong password buys no cookie, the right one opens the KB, a forged token
  does not, logout spends only its own token, the proxy's TLS header marks the
  cookie Secure, a cross-site `Origin` is refused, and a reachable host without
  a password never starts.
- `cargo test -p loong-cli` — `kb` subcommand arg parsing, including the refusal
  of a half-configured lock and of a public bind with no password.
- `cargo test -p loong-kb --test notes` — the tree, order file, editor save,
  conflict, trash and path-safety behaviour listed in
  `2026-12-05-kb-note-tree-editor.md` §Tests.
- `scripts/check.sh` — full gate including module contracts and docs checks.
- Manual smoke: point at a directory of mixed-language notes, run
  `loongagent kb`, ask a question in Chinese and in English, click a citation.
  Then with `--user`/`--password`: a bookmark shows the login form, the wrong
  password is refused, and logging out makes the next request a 401 again.

# Knowledge Base (`loongagent kb`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `loongagent kb` serves a minimal web UI over the current directory's markdown files: multi-turn chat with retrieval, clickable citations with preview, no embedding model or vector database.

**Architecture:** New crate `crates/kb` with four modules — `index` (chunking + SQLite FTS5 with trigram and porter columns), `retrieve` (LLM query expansion + reciprocal-rank fusion), `chat` (cited answering + JSONL sessions), `web` (self-contained axum page + WS). A thin `crates/cli/src/kb.rs` wires config → crate. No kernel dependency.

**Tech Stack:** rusqlite (bundled, FTS5), axum + tokio-tungstenite (existing), notify (new dependency), `loong_providers::OpenAiCompat` for the model.

**Spec:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md`

## Global Constraints

- KB root = current working directory; state lives in `<root>/.loongagent-kb/`; **never write outside it**.
- Markdown files are read-only to the KB — no edit, rename, or delete of user content, ever.
- Bind `127.0.0.1` only; default port **3310**; `--port` overrides.
- Every `.rs` file carries the `//!` module contract; every item carries its doc block per `AGENTS.md`.
- No kernel dependency in `crates/kb`. Deps allowed: `loong-config`, `loong-providers`, `rusqlite`, `axum`, `tokio`, `tokio-tungstenite`, `notify`, `serde`, `serde_json`, `anyhow`/`thiserror` per workspace habit.
- Chunk rules: split on ATX headings; > 1200 chars split at paragraph boundary with one-paragraph overlap; < 200 chars merge with previous chunk in same section.
- Retrieval constants: top-20 per variant, RRF k=60, final top 8 chunks, ≤ 3 per document, title ×1.5, tag ×1.3, modified ≤30d ×1.1.
- Expansion: timeout 3 s, `max_tokens` ≤ 300, JSON parse failure → raw question as sole variant.
- Zero-citation assistant messages render the general-knowledge banner.
- Verify everything with `scripts/check.sh` before finishing.

## Review Focus

Inputs the spec implies but no test pins yet — each gets a test in the owning task:

1. **A file that shrinks** (watcher re-index must remove now-orphaned chunks, not just add new ones) → Task 4.
2. **A heading with no body** (`## Empty` followed by another heading) must not produce a crash or an empty-paragraph panic → Task 2.
3. **A question that is 100% CJK** must skip the porter column without an FTS5 syntax error (CJK chars are not valid FTS5 barewords for `porter unicode61`) → Task 5.
4. **A citation number appearing in the model's text but out of range** (e.g. `[9]` with 3 chunks) must be stripped, not rendered → Task 7.
5. **`.loongagent-kb/` itself containing `.md` files** (it will, if the user peeks) must not be indexed → Task 3.

---

### Task 1: Crate scaffold + `kb` subcommand skeleton

**Files:**
- Create: `crates/kb/Cargo.toml`, `crates/kb/src/lib.rs`
- Modify: `Cargo.toml` (workspace members + deps), `crates/cli/Cargo.toml`, `crates/cli/src/main.rs` (add `Kb` variant to `Cmd`), `crates/cli/src/kb.rs`
- Test: `crates/cli/tests/kb_cmd.rs`

**Interfaces:**
- Produces: `loong_kb::serve(root: &Path, opts: ServeOptions) -> impl Future<Output = Result<(), String>>`; `ServeOptions { port: u16, reindex: bool, model: Option<String>, expand_model: Option<String> }`. CLI parses `loongagent kb [--port N] [--reindex] [--model M] [--expand-model M]`.

- [ ] **Step 1: Write the failing test** — `crates/cli/tests/kb_cmd.rs`: spawn `loongagent kb --help` via the built binary path used by existing cli tests; assert exit 0 and output contains `--port` and `--reindex`.
- [ ] **Step 2: Run test, expect FAIL** (subcommand unknown).
- [ ] **Step 3: Implement** — `crates/kb` lib with `pub async fn serve` that for now binds the port, prints the URL, and returns on Ctrl-C. `crates/cli/src/kb.rs` `pub(crate) fn run(args: &crate::KbArgs) -> Result<(), String>` resolving root = `std::env::current_dir()`, building a tokio runtime, calling `loong_kb::serve`. Follow `web.rs` patterns for module contract headers.
- [ ] **Step 4: Run test, expect PASS.**
- [ ] **Step 5: `cargo build` clean, commit** `feat(kb): crate scaffold and kb subcommand`.

### Task 2: Chunking (`crates/kb/src/chunk.rs`)

**Files:**
- Create: `crates/kb/src/chunk.rs`
- Test: unit tests in the same file.

**Interfaces:**
- Produces:
  ```rust
  pub struct Chunk { pub heading_path: String, pub text: String, pub start_line: u32, pub end_line: u32, pub ordinal: u32 }
  pub struct DocMeta { pub title: String, pub tags: Vec<String> }
  pub fn split(path: &str, content: &str) -> (DocMeta, Vec<Chunk>)
  ```
  Line numbers 1-based, inclusive. `title` = first `# ` heading else file stem; `tags` from YAML frontmatter `tags:` (inline list or dash list), else empty. Frontmatter lines excluded from chunks but counted in line numbers.

- [ ] **Step 1: Failing tests** — (a) two headings → two chunks with correct line ranges; (b) 3000-char section → multiple chunks ≤ 1200+overlap, contiguous ordinals; (c) two tiny sections < 200 chars merge into one chunk; (d) Review Focus #2: `## Empty\n\n## Next\nbody` → the empty heading yields no chunk and no panic; (e) frontmatter with tags parsed, body starts at correct line.
- [ ] **Step 2: Run, FAIL.**
- [ ] **Step 3: Implement** `split`. Parse frontmatter by hand (no yaml dep: only `title:` and `tags:` keys, `tags: [a, b]` or dash lines). Split on `^#{1,6} `; track heading stack for `heading_path`.
- [ ] **Step 4: Run, PASS.**
- [ ] **Step 5: Commit** `feat(kb): markdown chunking with frontmatter meta`.

### Task 3: Index schema + scan (`crates/kb/src/index.rs`)

**Files:**
- Create: `crates/kb/src/index.rs`
- Test: unit tests (tempdir).

**Interfaces:**
- Consumes: Task 2 `split`.
- Produces:
  ```rust
  pub struct Index { /* rusqlite::Connection */ }
  impl Index {
    pub fn open(root: &Path) -> Result<Self, KbError>;       // creates .loongagent-kb/index.db, WAL, migrates
    pub fn rebuild(&mut self) -> Result<(), KbError>;        // drops content tables
    pub fn sync_scan(&mut self, root: &Path) -> Result<ScanReport, KbError>; // new/changed/deleted by mtime+size
    pub fn index_file(&mut self, root: &Path, rel: &str) -> Result<(), KbError>; // parse→chunk→replace in ONE txn
    pub fn remove_file(&mut self, rel: &str) -> Result<(), KbError>;
    pub fn stats(&self) -> IndexStats { files, chunks, indexed_at }
  }
  pub struct ScanReport { pub added: usize, pub updated: usize, pub removed: usize, pub skipped: usize }
  ```
  Schema: `documents(path PK, mtime, size, hash, title, tags, indexed_at)`, `chunks(doc_id, heading_path, text, start_line, end_line, ordinal)`, `chunks_fts` FTS5 external-content over `chunks` with columns `text_trigram(tokenize='trigram'), text_stem(tokenize='porter unicode61'), title, tags`, `fts5vocab` untouched. Column weights set at query time, not schema.

- [ ] **Step 1: Failing tests** — (a) open on fresh tempdir creates db + tables, `stats()` zero; (b) scan with 3 md files indexes 3, `ScanReport{added:3,..}`; (c) modify one file's mtime → `updated:1`; (d) delete → `removed:1`; (e) Review Focus #5: create `.loongagent-kb/note.md`, scan → `skipped` counts it, `stats().files` unchanged; (f) non-UTF8 `.md` → skipped, no error.
- [ ] **Step 2: Run, FAIL.**
- [ ] **Step 3: Implement.** `open` runs `PRAGMA journal_mode=WAL` + `CREATE TABLE IF NOT EXISTS`; a `meta(schema_version)` row guards future migrations. Walk with `walkdir` or hand-rolled recursion (check workspace for existing preference — `crates/config` walks dirs; match it). Skip dirs: `.git`, `.loongagent-kb`, `node_modules`, `target`. Files > 1 MiB: chunk but truncate at 200 chunks.
- [ ] **Step 4: Run, PASS.**
- [ ] **Step 5: Commit** `feat(kb): sqlite fts5 index with sync scan`.

### Task 4: File watcher (`crates/kb/src/watch.rs`)

**Files:**
- Create: `crates/kb/src/watch.rs`
- Test: unit tests with tempdir + `notify` on a short debounce.

**Interfaces:**
- Consumes: Task 3 `Index::{index_file, remove_file}`.
- Produces: `pub fn spawn(root: PathBuf, index: Arc<Mutex<Index>>) -> Result<WatcherHandle, KbError>` — background thread; 500 ms per-path debounce; batches applied ≤ 1 txn/sec; returns a handle whose `Drop` stops the thread.

- [ ] **Step 1: Failing test** — index 3 files; spawn watcher with 100 ms debounce (test-only parameter or feature-flag); rewrite file A to half its length, delete file B; wait 1 s; assert `stats().files == 2` and (Review Focus #1) no chunk in `chunks` references file B or line ranges beyond A's new length.
- [ ] **Step 2: Run, FAIL.**
- [ ] **Step 3: Implement** with `notify::recommended_watcher`, channel, debounce map, coalesced transaction.
- [ ] **Step 4: Run, PASS.**
- [ ] **Step 5: Commit** `feat(kb): fs watcher with debounced re-index`.

### Task 5: Retrieval (`crates/kb/src/retrieve.rs`)

**Files:**
- Create: `crates/kb/src/retrieve.rs`
- Test: unit tests (tempdir index with seeded docs; `ScriptedModel` for expansion).

**Interfaces:**
- Consumes: Task 3 `Index`; `loong_providers::Model` (`complete` with `CompletionRequest`).
- Produces:
  ```rust
  pub struct Hit { pub chunk_id: i64, pub path: String, pub heading_path: String, pub text: String, pub start_line: u32, pub end_line: u32, pub score: f64 }
  pub async fn retrieve(index: &Index, model: Option<&dyn Model>, question: &str, history: &[ChatMessage]) -> Result<Vec<Hit>, KbError>
  ```
  With `model: Some`: expansion call (3 s timeout, max_tokens 300, JSON `{rewritten, variants[≤6], titles[≤3]}`; parse failure → raw question). Each variant MATCHes `chunks_fts`; column weights `text_trigram 1.0, text_stem 1.0, title 1.5, tags 1.3` via `bm25(chunks_fts, …)`. RRF k=60 over variants, then boosts (§6 of spec), cap top 8 / ≤3 per doc / skip overlapping line ranges in same doc. With `model: None`: single raw-question query.

- [ ] **Step 1: Failing tests** — (a) seeded 5 docs, English question, `ScriptedModel` returning expansion JSON → correct top hit; (b) expansion returns garbage → falls back to raw query, still returns hits; (c) Review Focus #3: 100%-CJK question → no FTS5 error, CJK doc found via trigram; (d) two variants finding same chunk → fused once, ranked above either alone; (e) >3 hits from one doc → capped at 3.
- [ ] **Step 2: Run, FAIL.**
- [ ] **Step 3: Implement.** Sanitize MATCH input per variant: if it contains any CJK char, query only `text_trigram`; else query `text_stem OR text_trigram`. Quote/escape double-quotes in user text.
- [ ] **Step 4: Run, PASS.**
- [ ] **Step 5: Commit** `feat(kb): query expansion + rrf fusion retrieval`.

### Task 6: Sessions (`crates/kb/src/session.rs`)

**Files:**
- Create: `crates/kb/src/session.rs`
- Test: unit tests (tempdir).

**Interfaces:**
- Produces:
  ```rust
  pub struct SessionStore { dir: PathBuf }                  // <root>/.loongagent-kb/sessions/
  impl SessionStore {
    pub fn new(root: &Path) -> Self;
    pub fn create(&self) -> Result<SessionMeta, KbError>;   // ulid filename
    pub fn list(&self) -> Result<Vec<SessionMeta>, KbError>; // sorted by last activity desc
    pub fn append(&self, id: &str, rec: &Record) -> Result<(), KbError>;
    pub fn history(&self, id: &str) -> Result<Vec<Record>, KbError>;
    pub fn delete(&self, id: &str) -> Result<(), KbError>;
  }
  pub struct SessionMeta { pub id: String, pub title: String, pub updated_at: u64 }
  #[serde(tag="role")] pub enum Record { User{content,ts}, Assistant{content,citations:Vec<i64>,retrieved:Vec<i64>,rewritten:Option<String>,ts} }
  ```
  Title = first user message, truncated 40 chars. ULID: if `ulid` crate is already in the workspace use it, else timestamp+counter hex — check `Cargo.toml` first and match.

- [ ] **Step 1: Failing tests** — create → append user+assistant → history roundtrip; list ordering; delete removes file; corrupt line in JSONL is skipped with the rest intact.
- [ ] **Step 2–5:** standard TDD cycle. Commit `feat(kb): jsonl session store`.

### Task 7: Answering + citation validation (`crates/kb/src/chat.rs`)

**Files:**
- Create: `crates/kb/src/chat.rs`
- Test: unit tests with `ScriptedModel`.

**Interfaces:**
- Consumes: Task 5 `retrieve`, Task 6 `SessionStore`.
- Produces:
  ```rust
  pub struct Turn { pub answer: String, pub hits: Vec<Hit>, pub citations: Vec<usize>, pub rewritten: Option<String>, pub had_hits: bool }
  pub async fn run_turn(index: &Index, store: &SessionStore, session_id: &str, model: Option<&dyn Model>, question: &str, on_delta: &mut dyn FnMut(&str)) -> Result<Turn, KbError>
  ```
  History for context: last 10 Records verbatim. System prompt per spec §7 including the general-knowledge self-declaration rule. Streaming via `on_delta`. Post-stream: extract `[n]` markers, validate 1..=N, strip invalid ones (Review Focus #4), map to chunk ids, append both Records to the session.

- [ ] **Step 1: Failing tests** — (a) `ScriptedModel::saying("Rust is fast [1]. Also [9]!")` with 2 hits → `citations == [1]`, answer text has `[9]` stripped; (b) model with no hits available → `had_hits == false`, no citations; (c) session file gains exactly 2 records.
- [ ] **Step 2–5:** TDD cycle. Commit `feat(kb): cited answering with validation`.

### Task 8: Web server + page (`crates/kb/src/web.rs`, `crates/kb/assets/kb.html`)

**Files:**
- Create: `crates/kb/src/web.rs`, `crates/kb/assets/kb.html`
- Modify: `crates/kb/src/lib.rs` (wire `serve` to web), `crates/cli/src/kb.rs` (print URL, try open browser like `web.rs` does)
- Test: `crates/kb/tests/web_smoke.rs` (axum on ephemeral port).

**Interfaces:**
- Consumes: everything above.
- Produces endpoints (spec §8): `GET /` (page), `GET /api/sessions`, `POST /api/sessions`, `DELETE /api/sessions/{id}`, `GET /api/session/{id}/history`, `GET /api/chunk/{id}?session={sid}` (reads live file, falls back to indexed text with `"stale": true`), `GET /api/status` (`{root, files, chunks, indexing, model_configured}`), `WS /ws/{session_id}` with messages `{type:"user_message",content}` → `{type:"chunk",delta}`* → `{type:"answer_done",citations,hits,rewritten}` | `{type:"error",message}`.
- Page: session sidebar, chat view, streaming, collapsible retrieved-chunks strip, citation chips opening a side preview panel (rendered markdown — hand-rolled minimal renderer: headings/bold/italic/code/lists/links; no JS dependency), status bar, zero-citation banner (Global Constraints). All vanilla JS in one HTML file via `include_str!`.

- [ ] **Step 1: Failing smoke test** — start server on port 0 over a tempdir with 2 md files and `ScriptedModel`; `GET /api/status` returns `files:2`; `POST /api/sessions` then WS send a question → receive `chunk`(s) + `answer_done` with citations; `GET /api/chunk/{id}` returns markdown lines.
- [ ] **Step 2: Run, FAIL.**
- [ ] **Step 3: Implement** web.rs (axum routes + WS loop calling `run_turn`) and the HTML page. `loong_kb::serve` now: open index → sync_scan → spawn watcher → build model from resolved config (`None` if unconfigured) → axum serve.
- [ ] **Step 4: Run, PASS.**
- [ ] **Step 5: Manual smoke** — `cargo run -- kb` in a real notes dir, ask one Chinese and one English question, click a citation, confirm preview and banner behaviour.
- [ ] **Step 6: Commit** `feat(kb): web surface with chat, citations, preview`.

### Task 9: CLI wiring polish + docs

**Files:**
- Modify: `crates/cli/src/kb.rs` (`--reindex` calls `Index::rebuild` before serve; `--model`/`--expand-model` override provider model), `README.md` (add `kb` to feature list/commands), `docs/README.md` index row for the spec if the table lists specs (check convention; specs are linked from the `superpowers/` row — add only if missing).
- Test: extend `crates/cli/tests/kb_cmd.rs`: `--port` parsing, invalid port error, `--reindex` flag accepted.

- [ ] **Step 1:** failing CLI arg tests → implement → pass.
- [ ] **Step 2:** `scripts/check.sh` green (module contracts on all new files, docs checks).
- [ ] **Step 3: Commit** `feat(kb): cli flags, docs, gate green`.

---

## Self-review notes

- **Spec coverage:** §3 flow → Tasks 1,8,9; §4 architecture → Task 1; §5 index → Tasks 2,3,4; §6 retrieval → Task 5; §7 answering → Task 7; §8 web → Task 8; §9 sessions → Task 6; §10 provider config → Tasks 1,8,9; §11 failure modes → tests in 3,5,7,8 (corrupt-index rebuild: `open` detects and renames — pinned in Task 3 `open`); §12 scale → constants in Tasks 2,3,5; §14 verification → per-task tests + Task 9 gate.
- **Type consistency:** `Hit`, `Record`, `SessionMeta`, `Index` method names checked across tasks 3→5→7→8.
- **Proportion:** 9 tasks for ~15 spec sections; code blocks limited to signatures and test assertions.

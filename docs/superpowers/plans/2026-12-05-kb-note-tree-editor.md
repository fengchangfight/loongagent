# KB note tree and in-page editor — implementation plan

> **For agentic workers:** use `superpowers:executing-plans`. Steps use
> checkbox syntax; work top to bottom, one task at a time, running the task's
> verify command before moving on.

**Goal:** merge `~/test/tmp/main.py` into the KB: a note tree left of the
session list, a Toast UI markdown panel over the chat that autosaves, search
over the existing index, ZIP export, and delete-with-confirmation.

**Architecture:** one new module `crates/kb/src/notes.rs` owns every filesystem
operation (path checking, order file, tree, CRUD, image, ZIP bytes);
`crates/kb/src/web.rs` only parses requests and calls it. The page gains a tree
column and a panel built on a vendored Toast UI bundle served from `/vendor/`.
Retrieval is untouched: the watcher already re-indexes writes, and search calls
the existing `Index::fts_query`.

**Spec:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md`

**Tech Stack:** Rust 2021 workspace (`crates/kb`), axum 0.7, rusqlite FTS5,
hand-written HTML/CSS/JS embedded with `include_str!`, `flate2` + `crc32fast`
(both already in `Cargo.lock`) for ZIP.

## Global Constraints

- Every path from a request is relative to the KB root and passes
  `notes::safe_path` before any filesystem call; `.loongagent-kb/` is never a
  target.
- Only `*.md` is written or created. Request bodies cap at 2 MiB.
- A save writes a temp file in the same directory, then renames.
- Content identical to what was loaded is never written.
- No CDN at runtime: the editor bundle is in `crates/kb/assets/vendor/` and is
  served by the KB's own origin.
- Contracts: every item carries a doc block per `AGENTS.md`; the module contract
  names this plan's spec as `Design` and `cargo test -p loong-kb notes` as
  `Verify`.
- `scripts/check.sh` must be green before any commit.

---

## Task 1: Vendor the editor bundle

**Files:** `crates/kb/assets/vendor/toastui-editor-all.min.js`,
`crates/kb/assets/vendor/toastui-editor.min.css`,
`crates/kb/assets/vendor/toastui-editor-plugin-code-syntax-highlight.min.js`,
`crates/kb/assets/vendor/ATTRIBUTION.txt`

- [x] Fetch the three pinned `@toast-ui/editor` 3.2.3 files from `uicdn.toast.com`.
- [x] Write `ATTRIBUTION.txt`: package, version, licence (MIT), upstream URL,
      SHA-256 and byte count per file, and one line saying why it is vendored.
- [x] `sha256sum` the three files and check them against `ATTRIBUTION.txt`.

**Verify:** sizes are 534490 / 165438 bytes and the hashes match. The
code-syntax-highlight plugin was dropped: it needs Prism, a second bundle.

## Task 2: `notes.rs` — paths, order, tree

**Files:** `crates/kb/src/notes.rs` (new), `crates/kb/tests/notes.rs` (new),
`crates/kb/src/lib.rs` (`pub mod notes;`)

- [x] `safe_path(root, rel) -> Result<PathBuf, KbError>`: reject empty, absolute,
      `..`, any component into `.loongagent-kb/`, and a symlink that resolves
      outside the root; only `*.md` for the write kinds.
- [x] `Order` type: read `order.json` (missing = empty), write atomically; prune
      names that no longer exist on read; import `.mdeditor_order.json` once when
      `order.json` is absent.
- [x] `tree(root)`: directories and `*.md` only, hidden and skipped dirs
      excluded, ordered by `Order` then directory-first then case-insensitive
      name.
- [x] Tests: order decides order, unlisted names follow, stale name pruned,
      legacy import happens once, `.loongagent-kb/` never listed.

**Verify:** `cargo test -p loong-kb notes`

## Task 3: `notes.rs` — read, write, create, rename, move, delete

**Files:** `crates/kb/src/notes.rs`, `crates/kb/tests/notes.rs`

- [x] `read(root, rel) -> {content, mtime, mode}`; non-UTF-8 is an error, never
      lossy.
- [x] `write(root, rel, content, mtime, force)`: no-op when content matches;
      `409`-shaped `Conflict { content, mtime }` when the disk mtime differs and
      `force` is false; temp file + rename otherwise.
- [x] `create_note`, `create_dir`, `rename`, `move_to`, `dedent`: refuse empty,
      collision, a path separator in a name; keep the order array consistent
      (rename swaps in place, move/dedent re-append).
- [x] `delete(root, rel)`: remove the file or the whole subtree.
- [x] Tests: round-trip, non-UTF-8 error, stale mtime conflict, force overwrite,
      no-op leaves mtime alone, rename keeps position, refusals.

**Verify:** `cargo test -p loong-kb notes`

## Task 4: `notes.rs` — images and ZIP

**Files:** `crates/kb/src/notes.rs`, `crates/kb/tests/notes.rs`,
`crates/kb/Cargo.toml` (`flate2`, `crc32fast`)

- [x] `save_image(root, dir, bytes, filename) -> url`: writes into
      `<dir>/.attachment/`, sanitises the name, `-1`/`-2` on collision, returns
      `/files/<rel>`.
- [x] `zip(root, dir?) -> Vec<u8>`: every note and attachment under the
      directory at its relative path, skipping `.loongagent-kb/`, `.git/`,
      `node_modules/`, `target/`, hidden entries; deflate via `flate2`, CRC via
      `crc32fast`, local headers + central directory + EOCD.
- [x] Tests: image lands in `.attachment/` with a suffix on collision; the ZIP
      inflates back to the same bytes, contains the expected paths, excludes
      `.loongagent-kb/`, and `dir=` narrows it.

**Verify:** `cargo test -p loong-kb notes`

## Task 5: Routes

**Files:** `crates/kb/src/web.rs`, `crates/kb/src/retrieve.rs` (a public
`search` helper reusing `fts_query_string` + `fuse`)

- [x] `/api/notes`, `/api/note` (GET, PUT), `/api/note/{new,dir,rename,order,
      move,delete,image}`, `/api/search`, `/api/notes/zip`, `/files/{*rel}`,
      `/vendor/{file}`.
- [x] `/vendor/` answers the embedded bundle with a MIME type and an immutable
      cache header; `/files/` is read-only and traversal-guarded.
- [x] Every route stays behind the existing auth and `Origin` check.
- [x] `web_smoke`: served HTML carries the tree, the panel and the vendor script
      tag; `/vendor/…` serves bytes with the cache header; `/files/…` refuses a
      traversal.

**Verify:** `cargo test -p loong-kb --test web_smoke`

## Task 6: The page

**Files:** `crates/kb/assets/kb.html`

- [x] Third column `#tree` left of `#sidebar`, collapsible; toolbar (expand all,
      collapse all, filter, search, download); rows with ▲▼↩✏× and +📄/+📁,
      drag onto a directory.
- [x] Search: typing filters names, Enter lists ranked hits; a click opens the
      note at its line.
- [x] Note panel: Toast UI in `markdown`/`wysiwyg` plus a preview mode, open /
      docked / closed, `Esc` docks, `×` saves then closes, autosave 1.5 s,
      `Ctrl+S`, state in the title, 409 offers reload/overwrite, delete asks once.
- [x] Vendored `<script>`/`<link>` tags; no other external URL.

**Verify:** `cargo test -p loong-kb --test web_smoke`, then a manual smoke on a
real notes directory.

## Task 7: Gate

- [x] `scripts/check.sh` green (code contracts, docs, tests).
- [x] `docs/human-written/` untouched.

**Verify:** `scripts/check.sh`

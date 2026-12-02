# KB scan log (history board) — design

Date: 2026-05-24. Status: Draft (pending approval). Authority: this spec owns the scan-log board; it amends `2026-11-28-knowledge-base-design.md` §8 (Status).

Code: `crates/kb/src/index.rs`, `crates/kb/src/web.rs`, `crates/kb/src/lib.rs`, `crates/kb/assets/kb.html`.
Verify: `cargo test -p loong-kb index`; `cargo test -p loong-kb --test web_smoke`.

## Problem

The user wants to see when reindex happened and how many files were affected. Today `sync_scan` runs silently: the watcher, the 30-minute timer, the manual "Sync" button, and startup all call it, but nothing records when or what changed. There is no way to answer "did the index just update?" or "how many files were added in the last scan?".

## Decisions (confirmed with the user)

- **Store**: a new `scan_log` table in `index.db` (same lifecycle as the index: rebuilt together, derived, recoverable).
- **Columns**: `id`, `ts` (unix seconds), `trigger` (text), `added`, `updated`, `removed`, `skipped`, `touched`.
- **Trigger values**: `startup`, `periodic`, `manual`, `reindex`. The watcher is **not** a trigger: it applies per-file `index_file`/`unindex_file` updates (the live path), never a full `sync_scan`, so it has no scan to log. The board answers "when did a scan run and how much did it move", which is a scan-level question — per-file watcher events would flood it. This requires adding a `trigger: &str` parameter to `sync_scan` and threading it through all call sites.
- **Retention**: keep all rows in the table; the UI shows the most recent 20.
- **UI**: a collapsible "board" panel in kb.html, showing the last 20 scans as a small table (time, trigger, counts). No live refresh — the board is loaded on page load and after a manual sync.
  - *Closing (2026-11-30 fix).* "Collapsible" means it closes as well as opens. The page shipped open-only: the `history` button added the `open` class and nothing ever removed it, so the column stayed and the only way back was a reload. The panel head now carries one `×`, `history` toggles the board off on a second click, and `Escape` closes any panel in the column. All three panels that share the column (history, index status, chunk preview) go through the same `openPanel`/`closePanel` pair, so no future panel can be a one-way door. Verified by `page_can_close_the_panel_it_opens` in `crates/kb/tests/web_smoke.rs`.

## Changes

### index.rs — scan_log table + trigger parameter

- New table `scan_log(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, trigger TEXT NOT NULL, added INTEGER NOT NULL, updated INTEGER NOT NULL, removed INTEGER NOT NULL, skipped INTEGER NOT NULL, touched INTEGER NOT NULL)` in `migrate()`.
- `sync_scan(&mut self, root: &Path, trigger: &str)` — insert one row into `scan_log` after the scan completes (success or skip-counted failure; fatal errors still bubble up and do not log).
- `fn scan_log(&self, limit: usize) -> Vec<ScanLogEntry>` — read the most recent `limit` rows, newest first.
- `ScanLogEntry` struct: `ts`, `trigger`, `added`, `updated`, `removed`, `skipped`, `touched`.

### lib.rs / web.rs — call sites

- `serve()` startup scan (`lib.rs`): `sync_scan(&root, "startup")`.
- `web.rs`'s `spawn_guarded` startup scan: `sync_scan(&root, "startup")`.
- Periodic timer (`lib.rs`): `sync_scan(&root, "periodic")`.
- Manual "Sync" button (`web.rs` `/api/sync`): `sync_scan(&root, "manual")`.
- `rebuild()`: after the full rebuild, insert one `reindex` row with the rebuild's counts.
- All test call sites use a `"test"` trigger.

### web.rs — API + UI

- New route `GET /api/scan_log` returning `{entries: [...]}` (last 20).
- `kb.html`: add a collapsible "Index history" panel. Load on page load and after a successful manual sync. Show a compact table: time (local), trigger, added/updated/removed/skipped/touched. No auto-refresh.

## Scope

In scope: scan_log table, trigger parameter, API, UI panel.
Out of scope: model add/remove (separate spec, pending impact analysis); no pagination; no filtering by trigger; no live SSE refresh of the board.

## Tests

- `sync_scan` with each trigger inserts a row with the correct trigger string.
- `scan_log(20)` returns at most 20 rows, newest first.
- A scan with no changes still logs (counts all zero).
- `rebuild()` logs a `reindex` row.
- API returns the entries in the expected shape.

# KB index freshness — design

Date: 2026-05-24. Status: Draft (pending approval). Authority: this spec owns the freshness mechanism; it amends `2026-11-28-knowledge-base-design.md` §5 (Consistency), §8 (Status), §11 (Failure modes).

Code: `crates/kb/src/index.rs`, `crates/kb/src/web.rs`, `crates/kb/Cargo.toml`.
Verify: `cargo test -p loong-kb index`; `cargo test -p loong-kb --test web_smoke`.

## Problem

The KB index can silently fall out of date. Freshness currently rests on three triggers: the startup `sync_scan`, a `notify`-based file watcher (`watch.rs`, 500 ms debounce, mounted in `lib.rs::serve`), and the manual `/api/sync` button. The watcher is the fragile link: OSes drop events, recursive watches on large trees get refused, and a wedged watcher fails **silently** — nothing notices for the rest of the process's life. There is no periodic backstop, so a watcher failure is invisible until the user restarts or happens to press "sync now". The user asked for a mechanism that strictly guarantees the index is up to date.

The mechanism keeps the watcher (it gives second-level freshness) and adds a periodic rescan as the backstop, plus a content-hash fingerprint so change detection is exact rather than `mtime`-only.

## Decisions (confirmed with the user)

1. **Identity = relative path; change evidence = content hash (hybrid).** A file is identified by its relative path from the KB root (already true). Whether it *changed* is decided by a content hash, but only computed lazily: the scan first compares `mtime + size` (cheap `stat`); only when either differs does it read the file and compute the hash. If the hash matches the stored one (a `touch`, or an mtime/size bump with identical content), the scan updates the stored `mtime/size` and does **not** re-chunk/re-embed. If the hash differs, the file is re-indexed. This gives hash-strict change detection without paying full I/O on every scan.
2. **Triggers = startup + watcher + periodic + manual.** Keep the startup `sync_scan`, the `notify` watcher (second-level freshness), and the manual `/api/sync`. **Add a periodic timer in `lib.rs::serve`** — a `std::thread` spawned after the watcher, looping `sleep(30 min); sync_scan` under the same `Arc<Mutex<Index>>`. Hard-coded 30 minutes (the user chose simplicity over configurability). A failed periodic scan only logs; it does not affect the next tick. The timer shares the `Index` mutex with the watcher and the web handlers, so it cannot interleave with a blocking turn. A watcher that already refreshed the files makes the periodic scan a cheap all-in-sync no-op, so the two do not fight.
3. **`completeness` stays a cheap `stat`-based check** (`mtime + size`), so the page's status line and `/api/status` stay fast. The hash is applied during `sync_scan` to refine a touch-mistaken-for-change; completeness itself does not read file contents. (User chose the "fast judge" option over "strict hash judge".)
4. **`skipped` no longer blocks 100%.** `complete()` becomes `pending == 0 && orphaned == 0` (was `&& skipped == 0`). A skipped file is a known, benign, un-indexable state (non-UTF-8 etc.), not "work still to do", so it should not hold completeness below 100% forever. The skipped files remain visible on the KB page with their reason (see §UI), capped at the existing `LIST_CAP` (20).

## Changes

### index.rs — hybrid hash fingerprint

- `documents` table gains a nullable `content_hash TEXT` column. `migrate()` performs an idempotent `ALTER TABLE documents ADD COLUMN content_hash TEXT` guarded by `PRAGMA table_info` (existing DBs upgrade in place; fresh DBs get it from `CREATE TABLE`).
- New helper `content_hash(path) -> String` computes **SHA-256** of the file bytes, hex-encoded (`sha2`, already a workspace dependency, so no new crates.io fetch). The algorithm is not load-bearing — any content hash works — but `sha2` is already vendored locally, which matters because this environment cannot download new crates.
- `index_file_inner` computes and stores the hash on every successful index (upsert sets `content_hash`).
- `sync_scan`'s per-file branch changes from the current two-arm match to:
  - `Some((m, s, h))` where `m==mtime && s==size` → in sync, do nothing.
  - `Some((_, _, Some(h)))` where `mtime/size` differ → compute the file's hash. If it equals `h`, refresh `mtime/size` only (a touch; count as neither added/updated/removed — a new no-op outcome). If it differs, `index_file` (counts `updated`). On `index_file` error, count `skipped`.
  - `Some((_, _, None))` (legacy row without hash) → re-index once to backfill the hash (counts `updated`).
  - `None` → `index_file` (counts `added`; error → `skipped`).
- `ScanReport` gains a `touched: usize` field for the "mtime/size refreshed, content unchanged" outcome so tests can assert it and the serve log line can report it.
- `completeness()` is unchanged in mechanism (still `mtime + size`); its `in_sync` semantics are unchanged.
- Fix the drifted doc-comments: `index.rs`'s contracts reference `crate::watch` for the "cheap" paths, which is accurate (the watcher exists); leave those, but the design doc §5 still describes the watcher as the sole consistency mechanism — that narrative moves to "watcher + periodic + manual" (see design-doc amendments below).

### index.rs — completeness / skipped semantics

- `Completeness::complete()` → `self.pending == 0 && self.orphaned == 0`.
- Update the test `completeness_counts_a_non_utf8_file_as_skipped_not_pending`: it now asserts `c.complete()` is true (skipped no longer blocks) while `c.skipped == 1` is still reported. Adjust `completeness_after_a_scan_is_complete` documentation accordingly. The "one scan repairs drift" test (`a_scan_repairs_every_kind_of_drift`) is unaffected because it has no skipped files.

### lib.rs — periodic timer

- In `serve()`, after `watch::spawn`, spawn a `std::thread` that loops `std::thread::sleep(Duration::from_secs(30 * 60))` then runs `sync_scan` under the same `Arc<Mutex<Index>>`. Log failures and continue. This mirrors the watcher's threading model (an independent OS thread, no tokio dependency) and does not tie the timer to the web runtime's lifetime.

### web.rs — UI (skipped visibility)

No code change needed. `assets/kb.html` already renders the completeness line, lists skipped files with their reasons under "cannot be indexed (N)", and lights the "Sync now" button whenever `!complete()`. With the new `complete()` semantics, the warning/button now triggers only on real drift (pending/orphaned); skipped files remain listed but no longer hold completeness below 100%.

### design doc amendments

- `2026-11-28-knowledge-base-design.md` §5 (Consistency): add the periodic 30-minute backstop to the watcher narrative ("watcher + startup scan + periodic scan + manual sync"), and document the hybrid hash fingerprint. §8 (Status): document that `complete()` ignores `skipped`, and that the page shows skipped files with reasons. §11 (Failure modes): note that a wedged/dropped watcher is caught by the next periodic scan, and that a skipped file is a recorded, non-fatal, non-blocking state.

## Scope

In scope: hybrid hash fingerprint, periodic 30-min timer (watcher kept), `complete()` semantics, skipped-file UI hint, design-doc amendments.
Out of scope: the watcher is kept as-is (not removed, not changed); no configurability of the interval; no changes to retrieval (`retrieve.rs`), chunking (`chunk.rs`), or the embedding provider.

## Tests

- Hash: unchanged content + changed mtime → `sync_scan` reports `touched == 1`, `updated == 0`, and `complete()` stays true. Changed content (same size, e.g. a same-length edit) → hash differs → `updated == 1`.
- Schema: opening an existing DB (created without `content_hash`) upgrades it; `PRAGMA table_info` shows the column; a full scan backfills hashes.
- Completeness: a non-UTF-8 file yields `skipped == 1` **and** `complete() == true`.
- Timer: unit-testable pieces are the loop body (a single `sync_scan`); the 30-minute cadence is exercised by a short-interval test only if practical, otherwise covered by the serve smoke test's presence of the spawned task.

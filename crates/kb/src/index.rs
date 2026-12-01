//! Purpose: The derived SQLite index over the knowledge base's markdown files.
//!
//! # Contract
//! - **Serves:** retrieval (`crate::retrieve`) and the web layer's status/preview.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5
//!   and, for `completeness`, §8 (Status).
//! - **Upstream:** `crate::web` (serve), `crate::watch`, `crate::retrieve`.
//! - **Downstream:** `crate::chunk::split`, rusqlite with bundled SQLite (FTS5).
//! - **Verify:** `cargo test -p loong-kb index`.
//!
//! The index lives at `<root>/.loongagent-kb/index.db`, is fully rebuildable
//! from the markdown, and never outranks the files: a corrupt database is
//! renamed aside and rebuilt (spec §11).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use crate::chunk::{self, Chunk};

/// Purpose: The error type every fallible index operation returns.
///
/// # Contract
/// - **Serves:** the crate's callers, which turn it into a `String` at the CLI edge.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §11.
/// - **Up:** every method on `Index`.
/// - **Down:** `std::io::Error`, `rusqlite::Error`.
/// - **Verify:** `cargo test -p loong-kb`.
#[derive(Debug)]
pub struct KbError(pub String);

impl std::fmt::Display for KbError {
    /// Purpose: Render the message.
    /// Contract: `Display` is how the CLI prints it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KbError {}

impl From<std::io::Error> for KbError {
    /// Purpose: io failures become KbError with context.
    /// Contract: `?` in index methods.
    fn from(e: std::io::Error) -> Self {
        KbError(e.to_string())
    }
}

impl From<rusqlite::Error> for KbError {
    /// Purpose: sqlite failures become KbError with context.
    /// Contract: `?` in index methods.
    fn from(e: rusqlite::Error) -> Self {
        KbError(e.to_string())
    }
}

/// Purpose: What one `sync_scan` did.
///
/// # Contract
/// - **Serves:** the serve path's progress line and tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Consistency).
/// - **Up:** `Index::sync_scan`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb index`.
#[derive(Debug, Default, PartialEq)]
pub struct ScanReport {
    /// Files seen for the first time.
    pub added: usize,
    /// Files whose mtime+size changed since indexing.
    pub updated: usize,
    /// Indexed files that no longer exist.
    pub removed: usize,
    /// Files skipped: non-UTF8, excluded directories, oversized.
    pub skipped: usize,
}

/// Purpose: One file the index could not take, with the reason it could not.
///
/// # Contract
/// - **Serves:** `Completeness`, and through it the page's status line.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** `Index::completeness`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb index`.
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedFile {
    /// Path relative to the KB root.
    pub path: String,
    /// Why it could not be indexed, e.g. `not UTF-8`.
    pub reason: String,
}

/// Purpose: How far the index has got compared with the files on disk.
///
/// The index is derived, so "how many documents are indexed" is only meaningful
/// as a comparison against the disk. Counts are always exact; the path lists are
/// capped at `LIST_CAP` because the page shows a short list, not an inventory —
/// at the §12 ceiling of 10k files a full list would be noise.
///
/// # Contract
/// - **Serves:** `GET /api/status`, so the page can say `128/130 files`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** `Index::completeness`, `crate::web::status`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb index`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Completeness {
    /// Markdown files the walk found.
    pub on_disk: usize,
    /// Files indexed with the mtime+size they still have.
    pub in_sync: usize,
    /// Files on disk that are neither indexed nor skipped, counted exactly.
    pub pending: usize,
    /// Up to `LIST_CAP` of those paths, sorted.
    pub pending_paths: Vec<String>,
    /// Files that cannot be indexed, counted exactly.
    pub skipped: usize,
    /// Up to `LIST_CAP` of those, sorted by path.
    pub skipped_files: Vec<SkippedFile>,
    /// Indexed documents whose file is gone, counted exactly.
    pub orphaned: usize,
    /// Up to `LIST_CAP` of those paths, sorted.
    pub orphaned_paths: Vec<String>,
}

impl Completeness {
    /// Purpose: True when every file on disk is indexed or honestly skipped.
    ///
    /// # Contract
    /// - **Serves:** the page's status line and its "sync now" button.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
    /// - **Up:** `crate::web::status`.
    /// - **Down:** its own fields.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn complete(&self) -> bool {
        self.pending == 0 && self.skipped == 0 && self.orphaned == 0
    }
}

/// Purpose: How many paths `Completeness` lists before it stops.
///
/// # Contract
/// - **Serves:** `Index::completeness`; keeps a big drift from bloating the JSON.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** `Index::completeness`.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb index`.
const LIST_CAP: usize = 20;

/// Purpose: Index size, for the status endpoint.
///
/// # Contract
/// - **Serves:** `GET /api/status` and the CLI progress line.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `Index::stats`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb index`.
#[derive(Debug, Default, PartialEq)]
pub struct IndexStats {
    /// Indexed documents.
    pub files: usize,
    /// Indexed chunks.
    pub chunks: usize,
}

/// Purpose: One row back from an FTS query, before fusion.
///
/// # Contract
/// - **Serves:** `crate::retrieve`, which fuses these across query variants.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `Index::fts_query`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
#[derive(Debug, Clone)]
pub struct RawHit {
    /// `chunks.id`, also the FTS rowid.
    pub chunk_id: i64,
    /// Document path relative to the KB root.
    pub path: String,
    /// `Guide > Install`-style path.
    pub heading_path: String,
    /// The chunk body.
    pub text: String,
    /// 1-based source lines.
    pub start_line: u32,
    /// Inclusive.
    pub end_line: u32,
    /// BM25 score (lower is better in FTS5; retrieve negates).
    pub rank: f64,
}

/// Purpose: One open index database.
///
/// # Contract
/// - **Serves:** every index reader/writer in the crate.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Storage).
/// - **Up:** `crate::web::serve` opens one and shares it.
/// - **Down:** `rusqlite::Connection`.
/// - **Verify:** `cargo test -p loong-kb index`.
pub struct Index {
    conn: Connection,
}

impl Index {
    /// Purpose: Open (creating if needed) the index under `<root>/.loongagent-kb/`.
    ///
    /// # Contract
    /// - **Serves:** the serve path and tests.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 and §11
    ///   (a corrupt database is renamed aside and rebuilt).
    /// - **Up:** `crate::web::serve`.
    /// - **Down:** `rusqlite::Connection::open`, `migrate`.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn open(root: &Path) -> Result<Self, KbError> {
        let dir = root.join(".loongagent-kb");
        fs::create_dir_all(&dir)?;
        let db = dir.join("index.db");
        let conn = match Connection::open(&db) {
            Ok(conn) => conn,
            Err(_) => {
                fs::rename(&db, dir.join("index.db.corrupt"))?;
                Connection::open(&db)?
            }
        };
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let index = Index { conn };
        if let Err(e) = index.migrate() {
            // Corrupt content: move the database aside and start empty (spec §11).
            drop(index);
            fs::rename(&db, dir.join("index.db.corrupt"))?;
            let conn = Connection::open(&db)?;
            conn.pragma_update(None, "journal_mode", "WAL")?;
            let index = Index { conn };
            index
                .migrate()
                .map_err(|e2| KbError(format!("{e}; then {e2}")))?;
            return Ok(index);
        }
        Ok(index)
    }

    /// Purpose: Create the schema when absent.
    ///
    /// # Contract
    /// - **Serves:** `open`; idempotent.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Storage).
    /// - **Up:** `open`.
    /// - **Down:** rusqlite `execute_batch`.
    /// - **Verify:** `cargo test -p loong-kb index`.
    fn migrate(&self) -> Result<(), KbError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents(
                path TEXT PRIMARY KEY,
                mtime INTEGER NOT NULL,
                size INTEGER NOT NULL,
                title TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                indexed_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS skipped(
                path TEXT PRIMARY KEY,
                reason TEXT NOT NULL,
                mtime INTEGER NOT NULL,
                size INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chunks(
                id INTEGER PRIMARY KEY,
                doc TEXT NOT NULL REFERENCES documents(path) ON DELETE CASCADE,
                heading_path TEXT NOT NULL,
                text TEXT NOT NULL,
                start_line INTEGER NOT NULL,
                end_line INTEGER NOT NULL,
                ordinal INTEGER NOT NULL
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
                text_trigram, text_stem, title, tags,
                content='',
                tokenize='trigram'
            );",
        )?;
        Ok(())
    }

    /// Purpose: Drop all indexed content (the schema stays).
    ///
    /// # Contract
    /// - **Serves:** `kb --reindex`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `crate::web::serve` when `ServeOptions::reindex`.
    /// - **Down:** `rusqlite` deletes.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn rebuild(&mut self) -> Result<(), KbError> {
        self.conn.execute_batch(
            "INSERT INTO chunks_fts(chunks_fts) VALUES('delete-all');
             DELETE FROM chunks; DELETE FROM documents; DELETE FROM skipped;",
        )?;
        Ok(())
    }

    /// Purpose: Bring the index in line with the files on disk.
    ///
    /// # Contract
    /// - **Serves:** server startup (spec §5: mtime+size consistency check).
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `crate::web::serve`.
    /// - **Down:** `walk_markdown`, `index_file`, `remove_file`.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn sync_scan(&mut self, root: &Path) -> Result<ScanReport, KbError> {
        let mut report = ScanReport::default();
        let on_disk = walk_markdown(root)?;
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for rel_path in &on_disk {
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            seen.insert(rel.clone());
            let abs = root.join(rel_path);
            let meta = fs::metadata(&abs)?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let size = meta.len() as i64;
            let known: Option<(i64, i64)> = self
                .conn
                .query_row(
                    "SELECT mtime, size FROM documents WHERE path = ?1",
                    params![rel],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .ok();
            match known {
                Some((m, s)) if m == mtime && s == size => {}
                Some(_) => match self.index_file(root, &rel) {
                    Ok(()) => report.updated += 1,
                    Err(_) => report.skipped += 1,
                },
                None => match self.index_file(root, &rel) {
                    Ok(()) => report.added += 1,
                    Err(_) => report.skipped += 1,
                },
            }
        }
        // Anything indexed but no longer on disk leaves the index.
        let mut stmt = self.conn.prepare("SELECT path FROM documents")?;
        let indexed: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for path in indexed {
            if !seen.contains(&path) {
                self.remove_file(&path)?;
                report.removed += 1;
            }
        }
        Ok(report)
    }

    /// Purpose: Index every markdown file under one directory, relative to the KB root.
    ///
    /// # Contract
    /// - **Serves:** `crate::watch` — a directory created while serving is watched
    ///   from then on, but files written into it before the watch attaches would be
    ///   missed, so the watcher indexes the subtree once.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `crate::watch::spawn_with_debounce`.
    /// - **Down:** `walk_markdown`, `index_file`.
    /// - **Verify:** `cargo test -p loong-kb watch`.
    pub fn sync_dir(&mut self, root: &Path, rel_dir: &str) -> Result<(), KbError> {
        let sub = root.join(rel_dir);
        for rel_path in walk_markdown(&sub)? {
            let rel = format!(
                "{rel_dir}/{}",
                rel_path.to_string_lossy().replace('\\', "/")
            );
            self.index_file(root, &rel)?;
        }
        Ok(())
    }

    /// Purpose: Parse, chunk, and replace one file's rows in a single transaction.
    ///
    /// # Contract
    /// - **Serves:** `sync_scan` and the watcher.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5
    ///   (atomic per file; files over 1 MiB cap at 200 chunks).
    /// - **Up:** `sync_scan`, `crate::watch`.
    /// - **Down:** `crate::chunk::split`, rusqlite transaction.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn index_file(&mut self, root: &Path, rel: &str) -> Result<(), KbError> {
        match self.index_file_inner(root, rel) {
            Ok(()) => {
                // A file that indexes now is not skipped any more.
                self.clear_skip(rel)?;
                Ok(())
            }
            Err(e) => {
                // Remember why: a file that cannot be indexed must not be
                // mistaken for one that is merely waiting (spec §8, Status).
                let (mtime, size) = stat_or_zero(root, rel);
                self.set_skip(rel, &e.0, mtime, size)?;
                Err(e)
            }
        }
    }

    /// Purpose: The actual work of `index_file`, so failures can be recorded around it.
    ///
    /// # Contract
    /// - **Serves:** `index_file`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `index_file`.
    /// - **Down:** `crate::chunk::split`, rusqlite transaction.
    /// - **Verify:** `cargo test -p loong-kb index`.
    fn index_file_inner(&mut self, root: &Path, rel: &str) -> Result<(), KbError> {
        let abs = root.join(rel);
        let meta = fs::metadata(&abs)?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let size = meta.len() as i64;
        // Non-UTF8 markdown is skipped, never fatal (spec §11).
        let content = fs::read_to_string(&abs).map_err(|e| KbError(format!("{rel}: {e}")))?;
        let (doc_meta, chunks) = chunk::split(rel, &content);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let tx = self.conn.transaction()?;
        // Old rows leave both tables before the new ones arrive.
        let old_ids: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT id FROM chunks WHERE doc = ?1")?;
            let ids = stmt
                .query_map(params![rel], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            ids
        };
        tx.execute("DELETE FROM chunks WHERE doc = ?1", params![rel])?;
        for id in &old_ids {
            // Contentless tables delete through the 'delete' command only.
            tx.execute(
                "INSERT INTO chunks_fts(chunks_fts, rowid) VALUES('delete', ?1)",
                params![id],
            )?;
        }
        tx.execute(
            "INSERT INTO documents(path, mtime, size, title, tags, indexed_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(path) DO UPDATE SET
               mtime=excluded.mtime, size=excluded.size, title=excluded.title,
               tags=excluded.tags, indexed_at=excluded.indexed_at",
            params![
                rel,
                mtime,
                size,
                doc_meta.title,
                doc_meta.tags.join(" "),
                now
            ],
        )?;
        let capped: &[Chunk] = if chunks.len() > 200 {
            &chunks[..200]
        } else {
            &chunks
        };
        for c in capped {
            tx.execute(
                "INSERT INTO chunks(doc, heading_path, text, start_line, end_line, ordinal)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    rel,
                    c.heading_path,
                    c.text,
                    c.start_line,
                    c.end_line,
                    c.ordinal
                ],
            )?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO chunks_fts(rowid, text_trigram, text_stem, title, tags)
                 VALUES(?1, ?2, ?2, ?3, ?4)",
                params![id, c.text, doc_meta.title, doc_meta.tags.join(" ")],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Purpose: Drop one file's document row, chunks, and FTS entries.
    ///
    /// # Contract
    /// - **Serves:** `sync_scan` and the watcher, for deleted files.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `sync_scan`, `crate::watch`.
    /// - **Down:** rusqlite deletes.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn remove_file(&mut self, rel: &str) -> Result<(), KbError> {
        let tx = self.conn.transaction()?;
        let old_ids: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT id FROM chunks WHERE doc = ?1")?;
            let ids = stmt
                .query_map(params![rel], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            ids
        };
        tx.execute("DELETE FROM chunks WHERE doc = ?1", params![rel])?;
        for id in &old_ids {
            // Contentless tables delete through the 'delete' command only.
            tx.execute(
                "INSERT INTO chunks_fts(chunks_fts, rowid) VALUES('delete', ?1)",
                params![id],
            )?;
        }
        tx.execute("DELETE FROM documents WHERE path = ?1", params![rel])?;
        tx.execute("DELETE FROM skipped WHERE path = ?1", params![rel])?;
        tx.commit()?;
        Ok(())
    }

    /// Purpose: Remember that one file could not be indexed, and why.
    ///
    /// # Contract
    /// - **Serves:** `index_file`'s failure path.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
    /// - **Up:** `index_file`.
    /// - **Down:** rusqlite upsert.
    /// - **Verify:** `cargo test -p loong-kb index`.
    fn set_skip(&self, rel: &str, reason: &str, mtime: i64, size: i64) -> Result<(), KbError> {
        self.conn.execute(
            "INSERT INTO skipped(path, reason, mtime, size) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
               reason=excluded.reason, mtime=excluded.mtime, size=excluded.size",
            params![rel, reason, mtime, size],
        )?;
        Ok(())
    }

    /// Purpose: Forget a skip once the file indexes cleanly.
    ///
    /// # Contract
    /// - **Serves:** `index_file`'s success path; a fixed file must leave the list.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
    /// - **Up:** `index_file`.
    /// - **Down:** rusqlite delete.
    /// - **Verify:** `cargo test -p loong-kb index`.
    fn clear_skip(&self, rel: &str) -> Result<(), KbError> {
        self.conn
            .execute("DELETE FROM skipped WHERE path = ?1", params![rel])?;
        Ok(())
    }

    /// Purpose: How far the index has got compared with the files on disk.
    ///
    /// Walks the markdown with the same exclusions as `sync_scan` and compares
    /// each file's mtime+size against `documents` and `skipped`. One `stat` per
    /// file: at the §12 ceiling of 10k files that is a few tens of milliseconds,
    /// which is why this is computed on demand rather than cached.
    ///
    /// # Contract
    /// - **Serves:** `GET /api/status` and the page's status line.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
    /// - **Up:** `crate::web::status`.
    /// - **Down:** `walk_markdown`, rusqlite queries.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn completeness(&self, root: &Path) -> Result<Completeness, KbError> {
        let indexed: std::collections::HashMap<String, (i64, i64)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT path, mtime, size FROM documents")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?)))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        let skips: std::collections::HashMap<String, (String, i64, i64)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT path, reason, mtime, size FROM skipped")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get(1)?, row.get(2)?, row.get(3)?),
                ))
            })?;
            rows.collect::<Result<_, _>>()?
        };

        let mut out = Completeness::default();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for rel_path in walk_markdown(root)? {
            let rel = rel_path.to_string_lossy().replace('\\', "/");
            // A file that vanished between the walk and the stat is simply gone.
            let Ok((mtime, size)) = stat_or_zero_checked(root, &rel_path) else {
                continue;
            };
            seen.insert(rel.clone());
            out.on_disk += 1;
            match indexed.get(&rel) {
                Some(&(m, s)) if m == mtime && s == size => out.in_sync += 1,
                // Skipped at the same mtime+size: it cannot be indexed, which is
                // a different fact from not having got to it yet.
                _ => match skips.get(&rel) {
                    Some((reason, sm, ss)) if *sm == mtime && *ss == size => {
                        out.skipped += 1;
                        out.skipped_files.push(SkippedFile {
                            path: rel.clone(),
                            reason: reason.clone(),
                        });
                    }
                    _ => {
                        out.pending += 1;
                        out.pending_paths.push(rel.clone());
                    }
                },
            }
        }
        // Indexed, but the file is gone: the next scan removes the rows.
        for path in indexed.keys() {
            if !seen.contains(path) {
                out.orphaned += 1;
                out.orphaned_paths.push(path.clone());
            }
        }
        out.pending_paths.sort();
        out.pending_paths.truncate(LIST_CAP);
        out.skipped_files.sort_by(|a, b| a.path.cmp(&b.path));
        out.skipped_files.truncate(LIST_CAP);
        out.orphaned_paths.sort();
        out.orphaned_paths.truncate(LIST_CAP);
        Ok(out)
    }

    /// Purpose: The title column of the document row, for fusion weighting.
    ///
    /// # Contract
    /// - **Serves:** `crate::retrieve`'s title/tag/recency boosts.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
    /// - **Up:** `crate::retrieve`.
    /// - **Down:** rusqlite query.
    /// - **Verify:** `cargo test -p loong-kb retrieve`.
    pub fn document(&self, rel: &str) -> Option<(String, String, i64)> {
        self.conn
            .query_row(
                "SELECT title, tags, mtime FROM documents WHERE path = ?1",
                params![rel],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .ok()
    }

    /// Purpose: Run one FTS5 MATCH and return matching chunk rows with BM25 rank.
    ///
    /// # Contract
    /// - **Serves:** `crate::retrieve`'s multi-query fan-out.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6
    ///   (the caller builds the query string; CJK vs ASCII column choice is there).
    /// - **Up:** `crate::retrieve`.
    /// - **Down:** rusqlite FTS5 query.
    /// - **Verify:** `cargo test -p loong-kb retrieve`.
    pub fn fts_query(&self, query: &str, limit: usize) -> Result<Vec<RawHit>, KbError> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.doc, c.heading_path, c.text, c.start_line, c.end_line,
                    bm25(chunks_fts, 1.0, 1.0, 1.5, 1.3) AS rank
             FROM chunks_fts f JOIN chunks c ON c.id = f.rowid
             WHERE chunks_fts MATCH ?1
             ORDER BY rank
             LIMIT ?2",
        )?;
        let hits = stmt
            .query_map(params![query, limit as i64], |row| {
                Ok(RawHit {
                    chunk_id: row.get(0)?,
                    path: row.get(1)?,
                    heading_path: row.get(2)?,
                    text: row.get(3)?,
                    start_line: row.get(4)?,
                    end_line: row.get(5)?,
                    rank: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(hits)
    }

    /// Purpose: One chunk by id, with its source location, for the preview endpoint.
    ///
    /// # Contract
    /// - **Serves:** `crate::web`'s `/api/chunk/{id}`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web::chunk_preview`.
    /// - **Down:** rusqlite query.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    pub fn chunk_by_id(&self, id: i64) -> Option<RawHit> {
        self.conn
            .query_row(
                "SELECT id, doc, heading_path, text, start_line, end_line FROM chunks WHERE id = ?1",
                params![id],
                |row| {
                    Ok(RawHit {
                        chunk_id: row.get(0)?,
                        path: row.get(1)?,
                        heading_path: row.get(2)?,
                        text: row.get(3)?,
                        start_line: row.get(4)?,
                        end_line: row.get(5)?,
                        rank: 0.0,
                    })
                },
            )
            .ok()
    }

    /// Purpose: A second handle on the same database file, for a blocking turn.
    ///
    /// # Contract
    /// - **Serves:** `crate::web`'s `spawn_blocking` turn, which cannot hold the
    ///   async thread's mutex across a blocking model call.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web::chat_loop`.
    /// - **Down:** `rusqlite::Connection::open` on the same file.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    pub fn clone_for_turn(&self) -> Index {
        let path: Option<PathBuf> = self.conn.path().map(PathBuf::from);
        match path.and_then(|p| Connection::open(p).ok()) {
            Some(conn) => Index { conn },
            None => Index {
                conn: Connection::open_in_memory().expect("memory fallback"),
            },
        }
    }

    /// Purpose: Count indexed documents and chunks.
    ///
    /// # Contract
    /// - **Serves:** the status endpoint and tests.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web`.
    /// - **Down:** rusqlite queries.
    /// - **Verify:** `cargo test -p loong-kb index`.
    pub fn stats(&self) -> IndexStats {
        let files = self
            .conn
            .query_row("SELECT COUNT(*) FROM documents", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_or(0) as usize;
        let chunks = self
            .conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_or(0) as usize;
        IndexStats { files, chunks }
    }

    /// Purpose: One document's chunks with their line spans, for consistency checks.
    ///
    /// # Contract
    /// - **Serves:** the watcher test (orphan detection) and diagnostics.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** tests.
    /// - **Down:** rusqlite query.
    /// - **Verify:** `cargo test -p loong-kb watch`.
    pub fn chunk_lines(&self, rel: &str) -> Vec<(u32, u32)> {
        let mut stmt = match self
            .conn
            .prepare("SELECT start_line, end_line FROM chunks WHERE doc = ?1 ORDER BY ordinal")
        {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params![rel], |row| Ok((row.get(0)?, row.get(1)?)))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }
}

/// Purpose: Directories that never hold content, skipped by the scan and the watcher alike.
///
/// # Contract
/// - **Serves:** `walk_markdown` (scan) and `crate::watch` (live re-index).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** no caller passes it in; both readers take it as a constant.
/// - **Down:** `std::path` comparisons only.
/// - **Verify:** `cargo test -p loong-kb index`.
pub(crate) const SKIP_DIRS: [&str; 4] = [".git", ".loongagent-kb", "node_modules", "target"];

/// Purpose: An absolute path's (mtime, size) in the index's units, or a refusal.
///
/// # Contract
/// - **Serves:** `Index::completeness`, which must tell a vanished file from a present one.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** `Index::completeness`.
/// - **Down:** `std::fs::metadata`.
/// - **Verify:** `cargo test -p loong-kb index`.
fn stat_or_zero_checked(root: &Path, rel: &Path) -> Result<(i64, i64), ()> {
    let meta = fs::metadata(root.join(rel)).map_err(|_| ())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok((mtime, meta.len() as i64))
}

/// Purpose: (mtime, size) for a skip record, or (0, 0) when the file cannot be read.
///
/// # Contract
/// - **Serves:** `Index::index_file`'s failure path.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 (Status).
/// - **Up:** `Index::index_file`.
/// - **Down:** `std::fs::metadata`.
/// - **Verify:** `cargo test -p loong-kb index`.
fn stat_or_zero(root: &Path, rel: &str) -> (i64, i64) {
    stat_or_zero_checked(root, Path::new(rel)).unwrap_or((0, 0))
}

/// Purpose: List every indexable markdown path under root, relative, skipping
/// excluded directories (`.git`, `.loongagent-kb`, `node_modules`, `target`).
///
/// # Contract
/// - **Serves:** `sync_scan`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `Index::sync_scan`.
/// - **Down:** `std::fs::read_dir`.
/// - **Verify:** `cargo test -p loong-kb index`.
fn walk_markdown(root: &Path) -> Result<Vec<PathBuf>, KbError> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&dir)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
            } else if name.ends_with(".md") {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_path_buf());
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh tempdir root per test.
    /// Contract: every test in this module; cleaned by the OS, unique per call.
    fn root() -> PathBuf {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("loong-kb-index-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tempdir");
        dir
    }

    /// Purpose: Write one markdown file under the root.
    /// Contract: this module's fixtures.
    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("dirs");
        }
        fs::write(path, content).expect("write");
    }

    /// Purpose: A fresh index on an empty root opens with zero files.
    #[test]
    fn open_on_empty_root_is_empty() {
        let root = root();
        let index = Index::open(&root).expect("open");
        assert_eq!(
            index.stats(),
            IndexStats {
                files: 0,
                chunks: 0
            }
        );
        assert!(root.join(".loongagent-kb/index.db").exists());
    }

    /// Purpose: A scan indexes every markdown file it finds.
    #[test]
    fn scan_indexes_new_files() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        write(&root, "sub/b.md", "# B\n\nbeta body text here\n");
        write(&root, "c.md", "# C\n\ngamma body text here\n");
        let mut index = Index::open(&root).expect("open");
        let report = index.sync_scan(&root).expect("scan");
        assert_eq!(report.added, 3, "{report:?}");
        assert_eq!(index.stats().files, 3);
        assert!(index.stats().chunks >= 3);
    }

    /// Purpose: A changed file re-indexes; an untouched one does not.
    #[test]
    fn scan_detects_changes_by_mtime_and_size() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        let mut index = Index::open(&root).expect("open");
        let report = index.sync_scan(&root).expect("scan");
        assert_eq!(report.added, 1);
        // Unchanged: nothing to do.
        let report = index.sync_scan(&root).expect("rescan");
        assert_eq!(report, ScanReport::default(), "{report:?}");
        // Changed content (different size): re-indexed.
        write(&root, "a.md", "# A\n\nalpha body text here, now longer\n");
        let report = index.sync_scan(&root).expect("third scan");
        assert_eq!(report.updated, 1, "{report:?}");
        assert_eq!(index.stats().files, 1);
    }

    /// Purpose: A deleted file leaves the index.
    #[test]
    fn scan_removes_deleted_files() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        write(&root, "b.md", "# B\n\nbeta body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        fs::remove_file(root.join("b.md")).expect("remove");
        let report = index.sync_scan(&root).expect("rescan");
        assert_eq!(report.removed, 1, "{report:?}");
        assert_eq!(index.stats().files, 1);
    }

    /// Purpose: The KB's own state directory is never indexed (review focus #5).
    #[test]
    fn scan_skips_the_state_directory() {
        let root = root();
        write(&root, "real.md", "# Real\n\nreal body text here\n");
        let mut index = Index::open(&root).expect("open");
        write(
            &root,
            ".loongagent-kb/note.md",
            "# Fake\n\nmust not be indexed\n",
        );
        let report = index.sync_scan(&root).expect("scan");
        assert_eq!(report.added, 1, "{report:?}");
        assert_eq!(index.stats().files, 1);
    }

    /// Purpose: Non-UTF8 markdown is skipped, not an error (spec §11).
    #[test]
    fn non_utf8_files_are_skipped() {
        let root = root();
        write(&root, "ok.md", "# Ok\n\nfine body text here\n");
        fs::write(root.join("bad.md"), [0xff, 0xfe, 0x00, 0x01]).expect("write bad");
        let mut index = Index::open(&root).expect("open");
        let report = index.sync_scan(&root).expect("scan");
        assert_eq!(report.added, 1, "{report:?}");
        assert_eq!(report.skipped, 1, "{report:?}");
    }

    /// Purpose: `--reindex` empties the index for a full rebuild.
    #[test]
    fn rebuild_empties_the_index() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        assert_eq!(index.stats().files, 1);
        index.rebuild().expect("rebuild");
        assert_eq!(index.stats(), IndexStats::default());
    }

    /// Purpose: A scan makes the index complete: nothing pending, nothing skipped.
    ///
    /// This is the baseline the status line rests on: after the startup scan the
    /// page must be able to say the whole knowledge base is indexed.
    #[test]
    fn completeness_after_a_scan_is_complete() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        write(&root, "sub/b.md", "# B\n\nbeta body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.on_disk, 2, "{c:?}");
        assert_eq!(c.in_sync, 2, "{c:?}");
        assert_eq!(c.pending, 0, "{c:?}");
        assert_eq!(c.skipped, 0, "{c:?}");
        assert_eq!(c.orphaned, 0, "{c:?}");
        assert!(c.complete(), "{c:?}");
    }

    /// Purpose: A file written after the scan, and not yet indexed, is reported pending.
    ///
    /// This is the case the user asked about: "how many documents are indexed?"
    /// only has an answer if the index is compared against the files on disk.
    #[test]
    fn completeness_reports_a_file_on_disk_that_is_not_indexed() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        // Written behind the index's back, as a missed watcher event would.
        write(&root, "b.md", "# B\n\nbeta body text here\n");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.on_disk, 2, "{c:?}");
        assert_eq!(c.in_sync, 1, "{c:?}");
        assert_eq!(c.pending, 1, "{c:?}");
        assert_eq!(c.pending_paths, vec!["b.md".to_string()], "{c:?}");
        assert!(!c.complete(), "{c:?}");
    }

    /// Purpose: A changed file is pending until it is re-indexed.
    #[test]
    fn completeness_reports_a_changed_file_as_pending() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        write(&root, "a.md", "# A\n\nalpha body text here, now longer\n");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.on_disk, 1, "{c:?}");
        assert_eq!(c.in_sync, 0, "{c:?}");
        assert_eq!(c.pending_paths, vec!["a.md".to_string()], "{c:?}");
    }

    /// Purpose: A file that cannot be indexed is `skipped` with a reason, not `pending`.
    ///
    /// The distinction is the whole point: a non-UTF8 file will never be indexed,
    /// so counting it as pending would warn about a problem that cannot be fixed
    /// and would keep the status line permanently incomplete.
    #[test]
    fn completeness_counts_a_non_utf8_file_as_skipped_not_pending() {
        let root = root();
        write(&root, "ok.md", "# Ok\n\nfine body text here\n");
        fs::write(root.join("bad.md"), [0xff, 0xfe, 0x00, 0x01]).expect("write bad");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.on_disk, 2, "{c:?}");
        assert_eq!(c.in_sync, 1, "{c:?}");
        assert_eq!(c.pending, 0, "a skipped file is not pending: {c:?}");
        assert_eq!(c.skipped, 1, "{c:?}");
        assert_eq!(c.skipped_files[0].path, "bad.md", "{c:?}");
        assert!(
            !c.skipped_files[0].reason.is_empty(),
            "the reason is what makes it actionable: {c:?}"
        );
        assert!(!c.complete(), "{c:?}");
    }

    /// Purpose: A skipped file that becomes readable leaves the skipped list.
    ///
    /// Otherwise the reason would outlive its cause and the line would stay wrong.
    #[test]
    fn a_file_that_becomes_indexable_leaves_the_skipped_list() {
        let root = root();
        fs::write(root.join("bad.md"), [0xff, 0xfe, 0x00, 0x01]).expect("write bad");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        assert_eq!(index.completeness(&root).expect("first").skipped, 1);
        write(&root, "bad.md", "# Fixed\n\nnow readable text\n");
        index.sync_scan(&root).expect("rescan");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.skipped, 0, "{c:?}");
        assert_eq!(c.in_sync, 1, "{c:?}");
        assert!(c.complete(), "{c:?}");
    }

    /// Purpose: An indexed document whose file is gone is reported orphaned.
    #[test]
    fn completeness_reports_documents_whose_file_is_gone() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        write(&root, "b.md", "# B\n\nbeta body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        fs::remove_file(root.join("b.md")).expect("remove");
        let c = index.completeness(&root).expect("completeness");
        assert_eq!(c.on_disk, 1, "{c:?}");
        assert_eq!(c.in_sync, 1, "{c:?}");
        assert_eq!(c.orphaned, 1, "{c:?}");
        assert_eq!(c.orphaned_paths, vec!["b.md".to_string()], "{c:?}");
        assert!(!c.complete(), "{c:?}");
    }

    /// Purpose: One scan is all it takes to make a drifted index complete again.
    ///
    /// This is what the page's "sync now" button does (spec §8).
    #[test]
    fn a_scan_repairs_every_kind_of_drift() {
        let root = root();
        write(&root, "a.md", "# A\n\nalpha body text here\n");
        write(&root, "b.md", "# B\n\nbeta body text here\n");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root).expect("scan");
        write(&root, "c.md", "# C\n\ngamma body text here\n");
        write(&root, "a.md", "# A\n\nalpha body text here, now longer\n");
        fs::remove_file(root.join("b.md")).expect("remove");
        assert!(!index.completeness(&root).expect("drifted").complete());
        index.sync_scan(&root).expect("repair");
        let c = index.completeness(&root).expect("completeness");
        assert!(c.complete(), "{c:?}");
        assert_eq!(c.on_disk, 2, "{c:?}");
        assert_eq!(c.in_sync, 2, "{c:?}");
    }

    /// Purpose: Hidden and build directories are never walked.
    #[test]
    fn excluded_directories_are_not_walked() {
        let root = root();
        write(&root, "real.md", "# Real\n\nreal body text here\n");
        write(&root, ".git/notes.md", "# Git\n\nno\n");
        write(&root, "node_modules/x.md", "# Nm\n\nno\n");
        write(&root, "target/y.md", "# T\n\nno\n");
        let mut index = Index::open(&root).expect("open");
        let report = index.sync_scan(&root).expect("scan");
        assert_eq!(report.added, 1, "{report:?}");
    }
}

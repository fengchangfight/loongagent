//! Purpose: L2/L3/L4 summaries: the derived comprehension layer, written in one place and always tied to citations and lineage.
//!
//! Serves: a summary that is re-derived from its children, never from its own previous version, and that a reader can always expand to the evidence.
//!
//! # Contract
//! - **Design:** `docs/context/data-model.md` §5.2 and `docs/context/pipeline.md` §6.2–§6.4; `docs/design/context-ledger.md`.
//! - **Upstream:** The kernel's `ContextEngine` and enrichment worker, `crate::worker` and `crate::synthesis` call its `Store` methods; `Store::digest*` calls `crate::digest` to build the L2 rows.
//! - **Downstream:** `loong-kernel`'s `turn/recall.rs` and `context_explain`, and `loongagent context status/verify`.
//! - **Verify:** `cargo test -p loong-context` · `./scripts/check.sh`.

use crate::materialize::EntityKind;
use crate::store::{SearchQuery, Store, StoreError};
use rusqlite::{params, params_from_iter};

/// Bumped when the digest's shape changes, so a stale summary is recognisable
/// rather than silently mixed with a new one.
pub const SUMMARY_SCHEMA_VERSION: u32 = 1;

/// Purpose: One stored summary at one level, with citations and lineage.
/// Serves: the single shape every summary reader sees, so the four tables cannot disagree at the boundary.
/// Design: `docs/context/data-model.md` §5.2.
/// Up: `Store::summary`, `Store::summaries_at` and `Store::recall_at`; `crate::synthesis` builds rows.
/// Down: `loong-kernel`'s `turn/recall.rs`, `crate::synthesis::domains_of` and the tests.
/// Verify: `cargo test -p loong-context --test summaries a_summary_records_its_lineage`.
/// One derived summary at one level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub id: String,
    /// 2 = episode, 3 = domain/module, 4 = global map.
    pub level: u32,
    /// `episode:<id>` | `domain:<module>` | `global`.
    pub scope: String,
    pub title: String,
    pub content: String,
    /// Computed from evidence, never generated (see ADR-0017 §4).
    pub status: String,
    /// `deterministic` | `digest+model:<name>`.
    pub producer: String,
    pub schema_ver: u32,
    pub seq_from: u64,
    pub seq_to: u64,
    /// Set when a later conclusion replaced this one. Superseded, never deleted:
    /// "we used to think X" is itself a fact worth keeping.
    pub superseded_by: Option<String>,
    /// The L3 domain this summary rolls up into (`src/kernel`, `crates/context`).
    /// Stored rather than re-derived from the text, because a map built by
    /// re-parsing prose is a map that breaks the first time the prose changes.
    pub domain: Option<String>,
    pub tokens: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub citations: Vec<(u64, u64)>,
    pub inputs: Vec<SummaryInput>,
}

/// Purpose: Where one summary came from: a child summary or a raw event range.
/// Serves: the "never summarise a summary's own previous version" rule being checkable after the fact.
/// Design: `docs/context/data-model.md` §5.2; `docs/context/pipeline.md` §6.4.
/// Up: `crate::summaries::tail_summary`, `crate::synthesis::l3_summary` and the tests.
/// Down: `Store::put_summary` and `Store::inputs_of`.
/// Verify: `cargo test -p loong-context --test summaries a_summary_records_its_lineage`.
/// Where a summary came from: a child summary, or a range of raw events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryInput {
    /// `None` means the input is the raw event range in `seq_from`/`seq_to`.
    pub summary_id: Option<String>,
    pub seq_from: Option<u64>,
    pub seq_to: Option<u64>,
}

/// Purpose: A summary plus the raw evidence it cites.
/// Serves: the only shape handed to a model, so a summary is never mistaken for the record.
/// Design: `docs/context/recall.md` §7.2.
/// Up: `Store::expand` and `loong-kernel`'s `turn/recall.rs`.
/// Down: `render_expansion` in `turn/recall.rs`; the tests read its fields.
/// Verify: `cargo test -p loong-context --test summaries expand_returns_the_summary`.
/// A summary together with the raw evidence it cites — the only shape a caller
/// should hand to a model, because it cannot then mistake the summary for the
/// record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expansion {
    pub summary: Summary,
    pub evidence: Vec<AtomView>,
}

/// Purpose: The narrow atom view the digest is allowed to depend on.
/// Serves: a rebuild reproducing the summaries, because the digest cannot read anything the store did not record.
/// Design: `docs/context/data-model.md` §5.2.
/// Up: `Store::atom_views` fills it; `crate::digest::build` and `DigestInput` read it.
/// Down: `crate::digest::build`.
/// Verify: `cargo test -p loong-context --test summaries a_digest_is_deterministic`.
/// The part of an atom the digest needs.
///
/// A deliberately narrow view rather than the whole `Atom`: the digest must not
/// be able to depend on anything the store did not record, or a rebuild would
/// stop reproducing the summaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomView {
    pub seq: u64,
    pub kind: String,
    pub role: String,
    pub tool: String,
    pub ok: Option<bool>,
    pub text: String,
    pub entities: Vec<(EntityKind, String)>,
    /// Whether this atom's call changed a file (recorded, not re-derived).
    pub is_write: bool,
    /// The tool-call id, tying a result back to the call it answers.
    pub call_id: Option<String>,
    /// What a write attempt was, in a few words.
    pub write_attempt: Option<String>,
    /// Names of tests this atom's output mentions.
    pub tests: Vec<String>,
}

impl Store {
    /// Purpose: Load the narrow atom views for a `seq` range.
    /// Serves: one query shape for the digest, the full rebuild and the window.
    /// Design: `docs/context/data-model.md` §5.2.
    /// Up: `Store::digest`, `Store::digest_pending`, `Store::synthesize_window` and `Store::expand`.
    /// Down: `Store::entities_of`, `entity_kind_from_str` and SQL over `atom`.
    /// Verify: `cargo test -p loong-context --test summaries a_digest_is_deterministic`.
    /// Load the narrow view the digest needs, for a span of `seq`.
    pub fn atom_views(&self, seq_from: u64, seq_to: u64) -> Result<Vec<AtomView>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT seq, kind, IFNULL(role,''), IFNULL(tool,''), ok, text, is_write, call_id,
                    write_attempt
             FROM atom WHERE seq >= ?1 AND seq <= ?2 ORDER BY seq",
        )?;
        // Collected before the per-atom entity lookups start. `entities_of` runs
        // its own query on this connection, and rusqlite steps the inner
        // statement while the outer one is still open: SQLite answers that with
        // "database disk image is malformed", which reads like corruption and is
        // not. Draining first also matches what `search` already does.
        let rows: Vec<_> = stmt
            .query_map(params![seq_from as i64, seq_to as i64], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i64>>(4)?.map(|v| v != 0),
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)? != 0,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut views = Vec::new();
        for row in rows {
            let (seq, kind, role, tool, ok, text, is_write, call_id, write_attempt) = row;
            let mut entities = Vec::new();
            let mut tests = Vec::new();
            for (kind_name, name) in self.entities_of(seq)? {
                if let Some(kind) = entity_kind_from_str(&kind_name) {
                    if kind == EntityKind::Test {
                        tests.push(name.clone());
                    }
                    entities.push((kind, name));
                }
            }
            views.push(AtomView {
                seq,
                kind,
                role,
                tool,
                ok,
                text,
                entities,
                is_write,
                call_id,
                write_attempt,
                tests,
            });
        }
        Ok(views)
    }
}

/// Purpose: Turn a stored entity kind back into `EntityKind`.
/// Serves: the atom view carrying typed entities rather than strings.
/// Design: `docs/context/data-model.md` §5.4.
/// Up: `Store::atom_views`.
/// Down: `EntityKind::as_str`; no other callee.
/// Verify: `cargo test -p loong-context --test summaries a_summary_can_be_looked_up`.
fn entity_kind_from_str(value: &str) -> Option<EntityKind> {
    [
        EntityKind::Path,
        EntityKind::Module,
        EntityKind::Symbol,
        EntityKind::Tool,
        EntityKind::Command,
        EntityKind::Test,
        EntityKind::Error,
    ]
    .into_iter()
    .find(|k| k.as_str() == value)
}

impl Store {
    /// Purpose: Insert or replace a summary and all four derived representations.
    /// Serves: citations, entity links and lineage never disagreeing with the summary row.
    /// Design: `docs/context/data-model.md` §5.2.
    /// Up: `Store::digest`, `Store::digest_pending`, `crate::synthesis::digest_domains` and the tests.
    /// Down: `Store::entity_ids_for_range` and the transaction's SQL.
    /// Verify: `cargo test -p loong-context --test summaries superseding_a_conclusion_keeps_the_old_one`.
    /// Insert or replace a summary and its derived rows: citations, entity links
    /// and lineage. One function, so the four representations can never
    /// disagree.
    pub fn put_summary(&mut self, summary: &Summary) -> Result<(), StoreError> {
        let entity_ids = self.entity_ids_for_range(summary.seq_from, summary.seq_to)?;
        let conn = self.conn_mut();
        let tx = conn.transaction()?;
        let label = |what: &str, e: rusqlite::Error| {
            StoreError::Inconsistent(format!("writing summary {} ({what}): {e}", summary.id))
        };
        tx.execute(
            "INSERT OR REPLACE INTO summary
               (id, level, scope, title, content, status, producer, schema_ver,
                seq_from, seq_to, superseded_by, domain, tokens, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                summary.id,
                summary.level as i64,
                summary.scope,
                summary.title,
                summary.content,
                summary.status,
                summary.producer,
                summary.schema_ver as i64,
                summary.seq_from as i64,
                summary.seq_to as i64,
                summary.superseded_by,
                summary.domain,
                summary.tokens as i64,
                summary.created_at,
                summary.updated_at,
            ],
        )
        .map_err(|e| label("summary row", e))?;
        tx.execute(
            "DELETE FROM citation WHERE summary_id = ?1",
            params![summary.id],
        )
        .map_err(|e| label("clear citations", e))?;
        for (from, to) in &summary.citations {
            tx.execute(
                "INSERT OR IGNORE INTO citation (summary_id, seq_from, seq_to) VALUES (?1,?2,?3)",
                params![summary.id, *from as i64, *to as i64],
            )
            .map_err(|e| label("citation", e))?;
        }
        tx.execute(
            "DELETE FROM summary_entity WHERE summary_id = ?1",
            params![summary.id],
        )
        .map_err(|e| label("clear entity links", e))?;
        for entity_id in &entity_ids {
            tx.execute(
                "INSERT OR IGNORE INTO summary_entity (summary_id, entity_id) VALUES (?1,?2)",
                params![summary.id, entity_id],
            )
            .map_err(|e| label("entity link", e))?;
        }
        tx.execute(
            "DELETE FROM summary_inputs WHERE summary_id = ?1",
            params![summary.id],
        )
        .map_err(|e| label("clear lineage", e))?;
        for input in &summary.inputs {
            tx.execute(
                "INSERT INTO summary_inputs (summary_id, input_id, seq_from, seq_to)
                 VALUES (?1,?2,?3,?4)",
                params![
                    summary.id,
                    input.summary_id,
                    input.seq_from.map(|s| s as i64),
                    input.seq_to.map(|s| s as i64),
                ],
            )
            .map_err(|e| label("lineage", e))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Purpose: The entity ids referenced by a `seq` range.
    /// Serves: linking a summary to the entities its evidence mentions.
    /// Design: `docs/context/data-model.md` §5.4.
    /// Up: `Store::put_summary`.
    /// Down: SQL over `atom_entity`; no other callee.
    /// Verify: `cargo test -p loong-context --test summaries a_summary_can_be_looked_up_by_a_module`.
    fn entity_ids_for_range(&self, seq_from: u64, seq_to: u64) -> Result<Vec<i64>, StoreError> {
        let mut stmt = self
            .conn_ref()
            .prepare("SELECT DISTINCT entity_id FROM atom_entity WHERE seq >= ?1 AND seq <= ?2")?;
        let rows = stmt.query_map(params![seq_from as i64, seq_to as i64], |r| r.get(0))?;
        Ok(rows.collect::<Result<Vec<i64>, _>>()?)
    }

    /// Purpose: Build the L2 digests for every episode in one pass.
    /// Serves: the deterministic baseline a rebuild and an incremental resume are compared against.
    /// Design: `docs/context/pipeline.md` §6.2.
    /// Up: `loongagent context rebuild`; the tests.
    /// Down: `crate::digest::segment`, `Store::atom_views`, `crate::digest::build`, `tail_summary` and `Store::put_summary`.
    /// Verify: `cargo test -p loong-context --test summaries a_digest_is_deterministic`.
    /// Build the L2 digests for every episode from the atoms. Deterministic and
    /// idempotent: running it twice replaces summaries with identical rows.
    pub fn digest(&mut self) -> Result<u64, StoreError> {
        let index = self.atom_index()?;
        let segments = crate::digest::segment(&index);
        let mut written = 0;
        let mut highest = 0u64;
        for segment in segments {
            let views = self.atom_views(segment.seq_from, segment.seq_to)?;
            let end = segment.seq_to;
            let digest = crate::digest::build(segment, &views);
            self.put_summary(&tail_summary(&digest))?;
            highest = highest.max(end);
            written += 1;
        }
        self.set_meta("digested_through", &highest.to_string())?;
        Ok(written)
    }

    /// Purpose: Derive every episode that is behind, oldest first, up to a bound.
    /// Serves: catching up a backlog without re-deriving closed episodes or spinning on an unchanged tail.
    /// Design: `docs/context/pipeline.md` §6.2.
    /// Up: `crate::worker::step` and the kernel's `ContextEngine::refresh`.
    /// Down: `crate::digest::segment`, `Store::atom_views`, `crate::digest::build`, `Store::summary`, `Store::replace_overlapping` and `Store::put_summary`.
    /// Verify: `cargo test -p loong-context --test synthesis an_idle_synthesis_pass_writes_nothing`.
    /// Derive every summary that is behind, oldest first, up to `max_episodes`.
    ///
    /// Not just the tail: a store that has never been digested has a whole backlog
    /// to catch up on, and a worker that only ever looks at the newest episode
    /// would leave episode 1 underived forever. The watermark makes this
    /// incremental *and* complete — [`Store::digest`] does the same work in one
    /// pass, and the two are asserted to agree.
    ///
    /// Only the last episode can change once it exists: a closed episode is a
    /// finished span of `seq`, and nothing appended later alters what is inside it.
    /// So re-deriving is bounded by what is actually out of date.
    ///
    /// Returns how many summaries were written.
    pub fn digest_pending(&mut self, max_episodes: usize) -> Result<u64, StoreError> {
        let index = self.atom_index()?;
        if index.is_empty() {
            return Ok(0);
        }
        let segments = crate::digest::segment(&index);
        let digested_through = self.digested_through()?;
        let last = segments.len().saturating_sub(1);
        let pending: Vec<_> = segments
            .into_iter()
            .enumerate()
            .filter(|(position, segment)| *position == last || segment.seq_to > digested_through)
            .map(|(_, segment)| segment)
            .take(max_episodes.max(1))
            .collect();
        if pending.is_empty() {
            return Ok(0);
        }

        let mut written = 0u64;
        let mut highest = digested_through;
        for segment in pending {
            let views = self.atom_views(segment.seq_from, segment.seq_to)?;
            let end = segment.seq_to;
            let digest = crate::digest::build(segment, &views);
            let candidate = tail_summary(&digest);
            // The last episode is always a candidate, but it is usually already
            // derived and unchanged. Writing it again would be harmless to the
            // data and fatal to the steady state: the worker would never idle.
            let unchanged = self
                .summary(&candidate.id)?
                .map(|existing| same_summary(&existing, &candidate))
                .unwrap_or(false);
            if unchanged {
                highest = highest.max(end);
                continue;
            }
            self.replace_overlapping(&digest)?;
            self.put_summary(&candidate)?;
            highest = highest.max(end);
            written += 1;
        }
        // Advanced only to what was actually written, so an interrupted backlog
        // resumes instead of being skipped.
        self.set_meta("digested_through", &highest.to_string())?;
        Ok(written)
    }

    /// Purpose: The `seq` through which episodes have been derived.
    /// Serves: resuming an interrupted backlog instead of skipping it.
    /// Design: `docs/context/pipeline.md` §6.2.
    /// Up: `Store::digest_pending`.
    /// Down: `Store::meta`; no other callee.
    /// Verify: `cargo test -p loong-context --test synthesis the_worker_keeps_the_maps_current`.
    /// The `seq` through which episodes have been derived.
    fn digested_through(&self) -> Result<u64, StoreError> {
        Ok(self
            .meta("digested_through")?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// Purpose: Remove summaries whose citations overlap a newly derived digest.
    /// Serves: bounded cleanup instead of a scan over every summary in the session.
    /// Design: `docs/context/pipeline.md` §6.2.
    /// Up: `Store::digest_pending`.
    /// Down: `Store::citations_of` and SQL over `summary`/`citation`.
    /// Verify: `cargo test -p loong-context --test synthesis the_worker_keeps_the_maps_current`.
    /// Remove stored summaries whose citations fall inside the digest being
    /// written — bounded, not a scan of every summary in the session.
    ///
    /// An earlier version loaded *all* summaries and filtered them in Rust, which
    /// made one appended task cost time proportional to the session's whole
    /// history: exactly the scaling this design exists to avoid. The candidate set
    /// is found in SQL by span overlap (an index exists on
    /// `summary(seq_from, seq_to)`), which leaves only the handful that can
    /// possibly intersect. Citations are still checked exactly, because a citation
    /// is the proven link to the raw events and leaving one dangling is the failure
    /// `verify` exists to catch.
    fn replace_overlapping(&mut self, digest: &crate::digest::Digest) -> Result<(), StoreError> {
        let (from, to) = (digest.segment.seq_from, digest.segment.seq_to);
        let candidates: Vec<String> = {
            let mut stmt = self.conn_ref().prepare(
                "SELECT id FROM summary
                 WHERE id != ?1 AND seq_from <= ?3 AND seq_to >= ?2
                 ORDER BY seq_to DESC",
            )?;
            let rows = stmt.query_map(params![digest.episode_id, from as i64, to as i64], |r| {
                r.get(0)
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let covered: std::collections::BTreeSet<u64> =
            digest.contributors.iter().copied().collect();
        let mut stale: Vec<String> = Vec::new();
        for id in candidates {
            let citations = self.citations_of(&id)?;
            if citations
                .iter()
                .any(|(a, b)| (*a..=*b).any(|seq| covered.contains(&seq)))
            {
                stale.push(id);
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        let conn = self.conn_mut();
        let tx = conn.transaction()?;
        for id in &stale {
            tx.execute("DELETE FROM citation WHERE summary_id = ?1", params![id])?;
            tx.execute(
                "DELETE FROM summary_entity WHERE summary_id = ?1",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM summary_inputs WHERE summary_id = ?1",
                params![id],
            )?;
            tx.execute("DELETE FROM summary WHERE id = ?1", params![id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Purpose: `(count, tokens)` for one layer, so the honesty surface can report every layer.
    /// Serves: the honesty surface reporting every layer, with an absent layer as `(0, 0)`.
    /// Design: `docs/context/status.md` §11.1.
    /// Up: The kernel's `context_explain`; no context test calls it.
    /// Down: SQL over `summary`; no other callee, and no test covers it.
    /// Verify: `cargo test -p loong-context` (module target; no test covers it).
    ///
    /// `(count, tokens)` for one layer, for the honesty surface. A layer the store has no
    /// rows for is `(0, 0)` rather than an error: "this layer holds nothing" is an
    /// answer, not a failure.
    pub fn layer_stats(&self, level: u32) -> Result<(u64, u64), StoreError> {
        let (count, tokens): (i64, Option<i64>) = self.conn_ref().query_row(
            "SELECT COUNT(*), SUM(tokens) FROM summary WHERE level = ?1",
            params![level as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((count as u64, tokens.unwrap_or(0).max(0) as u64))
    }

    /// Purpose: Discard every derived summary and rebuild the L2 rows.
    /// Serves: proving that summaries are derived, not archived.
    /// Design: `docs/context/pipeline.md` §6.2.
    /// Up: `crate::summaries` tests; no caller in `crates/kernel` or `crates/cli`.
    /// Down: `Store::digest`.
    /// Verify: `cargo test -p loong-context --test summaries a_digest_is_deterministic`.
    /// Discard every derived summary and rebuild it from the atoms.
    pub fn rebuild_summaries(&mut self) -> Result<u64, StoreError> {
        {
            let conn = self.conn_mut();
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM summary_inputs", [])?;
            tx.execute("DELETE FROM citation", [])?;
            tx.execute("DELETE FROM summary_entity", [])?;
            tx.execute("DELETE FROM summary", [])?;
            tx.execute("DELETE FROM meta WHERE key = 'digested_through'", [])?;
            tx.commit()?;
        }
        self.digest()
    }

    /// Purpose: Load one summary with its citations and lineage.
    /// Serves: the one lookup that returns a complete `Summary`.
    /// Design: `docs/context/data-model.md` §5.2.
    /// Up: `Store::digest_pending`, `Store::synthesize_window`, `Store::expand` and the tests.
    /// Down: `row_to_summary`, `Store::citations_of` and `Store::inputs_of`.
    /// Verify: `cargo test -p loong-context --test summaries a_summary_records_its_lineage`.
    pub fn summary(&self, id: &str) -> Result<Option<Summary>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT id, level, scope, title, content, status, producer, schema_ver,
                    seq_from, seq_to, superseded_by, domain, tokens, created_at, updated_at
             FROM summary WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let mut summary = row_to_summary(row)?;
        drop(rows);
        summary.citations = self.citations_of(&summary.id)?;
        summary.inputs = self.inputs_of(&summary.id)?;
        Ok(Some(summary))
    }

    /// Purpose: The citation ranges of one summary.
    /// Serves: overlap cleanup and the evidence `expand` returns.
    /// Design: `docs/context/recall.md` §7.2.
    /// Up: `Store::replace_overlapping`, `Store::summary`, `Store::summaries_at` and `Store::recall_at`.
    /// Down: SQL over `citation`; no other callee.
    /// Verify: `cargo test -p loong-context --test summaries every_citation_resolves`.
    fn citations_of(&self, id: &str) -> Result<Vec<(u64, u64)>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT seq_from, seq_to FROM citation WHERE summary_id = ?1 ORDER BY seq_from",
        )?;
        let rows = stmt.query_map(params![id], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Purpose: The lineage inputs of one summary.
    /// Serves: the "derived from children, never itself" rule being readable.
    /// Design: `docs/context/data-model.md` §5.2.
    /// Up: `Store::summary`, `Store::summaries_at` and `Store::recall_at`.
    /// Down: SQL over `summary_inputs`; no other callee.
    /// Verify: `cargo test -p loong-context --test summaries a_summary_records_its_lineage`.
    fn inputs_of(&self, id: &str) -> Result<Vec<SummaryInput>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT input_id, seq_from, seq_to FROM summary_inputs WHERE summary_id = ?1",
        )?;
        let rows = stmt.query_map(params![id], |r| {
            Ok(SummaryInput {
                summary_id: r.get(0)?,
                seq_from: r.get::<_, Option<i64>>(1)?.map(|v| v as u64),
                seq_to: r.get::<_, Option<i64>>(2)?.map(|v| v as u64),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Purpose: Summaries at one level, newest first.
    /// Serves: the foreground and the honesty surface reading an ordered layer.
    /// Design: `docs/context/data-model.md` §5.2.
    /// Up: `crate::synthesis::digest_domains`, `Store::global_map`, `loongagent context status` and the tests.
    /// Down: `row_to_summary`, `Store::citations_of` and `Store::inputs_of`.
    /// Verify: `cargo test -p loong-context --test summaries recall_can_be_restricted_to_a_level`.
    /// Summaries at one level, newest first.
    pub fn summaries_at(&self, level: u32, limit: usize) -> Result<Vec<Summary>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT id, level, scope, title, content, status, producer, schema_ver,
                    seq_from, seq_to, superseded_by, domain, tokens, created_at, updated_at
             FROM summary WHERE level = ?1 ORDER BY seq_to DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![level as i64, limit as i64], row_to_summary)?;
        let mut summaries = rows.collect::<Result<Vec<_>, _>>()?;
        for summary in &mut summaries {
            summary.citations = self.citations_of(&summary.id)?;
            summary.inputs = self.inputs_of(&summary.id)?;
        }
        Ok(summaries)
    }

    /// Purpose: How many summaries exist at one level.
    /// Serves: a status line that does not load every row to count them.
    /// Design: `docs/context/status.md` §11.1.
    /// Up: `loongagent context status` and the tests.
    /// Down: SQL over `summary`; no other callee.
    /// Verify: `cargo test -p loong-context --test summaries recall_can_be_restricted_to_a_level`.
    pub fn summary_count(&self, level: u32) -> Result<u64, StoreError> {
        let n: i64 = self.conn_ref().query_row(
            "SELECT COUNT(*) FROM summary WHERE level = ?1",
            params![level as i64],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// Purpose: Search summaries by keyword across all levels.
    /// Serves: the summary-first half of `recall`.
    /// Design: `docs/context/recall.md` §7.2.
    /// Up: The summaries tests; the kernel calls `recall_at` directly.
    /// Down: `Store::recall_at`.
    /// Verify: `cargo test -p loong-context --test summaries a_two_character_chinese_word_is_findable_in_summaries`.
    /// Search summaries by keyword.
    ///
    /// Every term is its own `LIKE` and all of them must match. The same rule as
    /// the atoms, for the same reason: a term shorter than the trigram width (the
    /// common Chinese two-character word) makes an entire FTS5 `MATCH` query
    /// return nothing, silently. Measured at 5,000 summaries a scan costs 1-2 ms,
    /// which is why there is no full-text table here at all — the reasoning and
    /// the numbers are in `crates/context/src/store.rs` and `tests/search_cost.rs`.
    pub fn recall(&self, query: &SearchQuery) -> Result<Vec<Summary>, StoreError> {
        self.recall_at(None, query)
    }

    /// Purpose: Search summaries restricted to one level, ranked by how many query words the title and content carry.
    /// Serves: `recall`'s `level` argument and the tests that pin it.
    /// Design: `docs/context/recall.md` §7.2.
    /// Up: `loong-kernel`'s `turn/recall.rs` and `Store::recall`.
    /// Down: `row_to_summary`, `Store::citations_of` and `Store::inputs_of`.
    /// Verify: `cargo test -p loong-context --test summaries an_unknown_word_does_not_zero_a_summary_query`.
    pub fn recall_at(
        &self,
        level: Option<u32>,
        query: &SearchQuery,
    ) -> Result<Vec<Summary>, StoreError> {
        let mut where_parts: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let mut score_parts: Vec<String> = Vec::new();
        for term in &query.terms {
            let term = term.trim();
            if term.is_empty() {
                continue;
            }
            let n = values.len() + 1;
            // The title is the subject and the content is the detail: a word in the
            // title says more about what the episode was than the same word buried
            // in its body.
            score_parts.push(format!(
                "(CASE WHEN s.title LIKE ?{n} THEN 2 ELSE 0 END \
                 + CASE WHEN s.content LIKE ?{n} THEN 1 ELSE 0 END)"
            ));
            values.push(rusqlite::types::Value::Text(format!("%{term}%")));
        }
        if let Some(level) = level {
            where_parts.push(format!("s.level = ?{}", values.len() + 1));
            values.push(rusqlite::types::Value::Integer(level as i64));
        }
        // No words and no level is not a request for every summary; a level alone
        // still means "list that layer", which the map needs.
        if score_parts.is_empty() && where_parts.is_empty() {
            return Ok(Vec::new());
        }
        let score = if score_parts.is_empty() {
            "0".to_string()
        } else {
            score_parts.join(" + ")
        };
        if !score_parts.is_empty() {
            where_parts.push(format!("({score}) > 0"));
        }
        values.push(rusqlite::types::Value::Integer(query.limit.max(1) as i64));
        let order = if score_parts.is_empty() {
            "s.seq_to DESC".to_string()
        } else {
            format!("({score}) DESC, s.seq_to DESC")
        };
        let sql = format!(
            "SELECT s.id, s.level, s.scope, s.title, s.content, s.status, s.producer, s.schema_ver,
                    s.seq_from, s.seq_to, s.superseded_by, s.domain, s.tokens, s.created_at, s.updated_at
             FROM summary s {where_clause} ORDER BY {order} LIMIT ?{limit}",
            where_clause = if where_parts.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", where_parts.join(" AND "))
            },
            limit = values.len(),
        );
        let mut stmt = self.conn_ref().prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values), row_to_summary)?;
        let mut summaries = rows.collect::<Result<Vec<_>, _>>()?;
        for summary in &mut summaries {
            summary.citations = self.citations_of(&summary.id)?;
            summary.inputs = self.inputs_of(&summary.id)?;
        }
        Ok(summaries)
    }

    /// Purpose: Expand one summary into its text plus the evidence it cites.
    /// Serves: a derived index never being mistaken for the record.
    /// Design: `docs/context/recall.md` §7.2.
    /// Up: `loong-kernel`'s `turn/recall.rs`.
    /// Down: `Store::summary` and `Store::atom_views`.
    /// Verify: `cargo test -p loong-context --test summaries expand_returns_the_summary`.
    /// Expand a summary: its full text **plus the original evidence it cites**.
    ///
    /// Returning the raw evidence is not a convenience — it is the mechanism that
    /// stops a summary from being read as the truth. The caller always sees the
    /// events the summary claims to rest on, in the same response.
    pub fn expand(&self, id: &str, max_atoms: usize) -> Result<Option<Expansion>, StoreError> {
        let Some(summary) = self.summary(id)? else {
            return Ok(None);
        };
        let mut evidence = Vec::new();
        for (from, to) in &summary.citations {
            if evidence.len() >= max_atoms {
                break;
            }
            for atom in self.atom_views(*from, *to)? {
                if evidence.len() >= max_atoms {
                    break;
                }
                evidence.push(atom);
            }
        }
        Ok(Some(Expansion { summary, evidence }))
    }
}

/// Purpose: Whether two stored summaries are the same, timestamps excluded.
/// Serves: an unchanged episode staying unchanged when the worker looks again.
/// Design: `docs/context/pipeline.md` §6.2.
/// Up: `Store::digest_pending`.
/// Down: Compares the fields; no other callee.
/// Verify: `cargo test -p loong-context --test synthesis an_idle_synthesis_pass_writes_nothing`.
/// Whether two stored summaries say the same thing. Timestamps are excluded on
/// purpose: they are derived from the evidence, and an episode whose events have
/// not changed must not look changed because a worker looked at it again.
fn same_summary(a: &Summary, b: &Summary) -> bool {
    a.title == b.title
        && a.content == b.content
        && a.status == b.status
        && a.seq_from == b.seq_from
        && a.seq_to == b.seq_to
        && a.citations == b.citations
        && a.superseded_by == b.superseded_by
}

/// Purpose: The L2 row for a digest.
/// Serves: the incremental and full paths producing the same summary for the same episode.
/// Design: `docs/context/pipeline.md` §6.2.
/// Up: `Store::digest` and `Store::digest_pending`.
/// Down: `crate::synthesis::domain_of` and `SummaryInput`.
/// Verify: `cargo test -p loong-context --test summaries a_digest_is_deterministic`.
/// The L2 row for a digest. One constructor, so the incremental and the full path
/// cannot produce different summaries for the same episode.
fn tail_summary(digest: &crate::digest::Digest) -> Summary {
    Summary {
        id: digest.episode_id.clone(),
        level: 2,
        scope: format!("episode:{}", digest.episode_id),
        title: digest.title.clone(),
        content: digest.content.clone(),
        status: digest.status.clone(),
        producer: "deterministic".to_string(),
        schema_ver: SUMMARY_SCHEMA_VERSION,
        seq_from: digest.segment.seq_from,
        seq_to: digest.segment.seq_to,
        superseded_by: None,
        // The domain comes from the file the episode actually changed. Using the
        // `module` entities instead would let an arbitrary token in prose decide
        // which subsystem an episode belongs to — which is how `src/kernel` once
        // came out as `2：src/kernel`.
        domain: digest
            .touched_files
            .first()
            .map(|file| crate::synthesis::domain_of(file))
            .or_else(|| {
                digest
                    .modules
                    .first()
                    .map(|m| crate::synthesis::domain_of(m))
            }),
        tokens: digest.tokens,
        // From the evidence, not the clock: a digest of the same events must be
        // the same digest, timestamps included.
        created_at: digest.segment.last_time_ms,
        updated_at: digest.segment.last_time_ms,
        citations: digest.citations.clone(),
        inputs: vec![SummaryInput {
            summary_id: None,
            seq_from: Some(digest.segment.seq_from),
            seq_to: Some(digest.segment.seq_to),
        }],
    }
}

/// Purpose: Read a SQL row into a `Summary`.
/// Serves: one column order shared by every summary query.
/// Design: `docs/context/data-model.md` §5.2.
/// Up: `Store::summary`, `Store::summaries_at` and `Store::recall_at`.
/// Down: Maps the columns; no other callee.
/// Verify: `cargo test -p loong-context --test summaries`.
fn row_to_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Summary> {
    Ok(Summary {
        id: row.get(0)?,
        level: row.get::<_, i64>(1)? as u32,
        scope: row.get(2)?,
        title: row.get(3)?,
        content: row.get(4)?,
        status: row.get(5)?,
        producer: row.get(6)?,
        schema_ver: row.get::<_, i64>(7)? as u32,
        seq_from: row.get::<_, i64>(8)? as u64,
        seq_to: row.get::<_, i64>(9)? as u64,
        superseded_by: row.get(10)?,
        domain: row.get(11)?,
        tokens: row.get::<_, i64>(12)? as u64,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        citations: Vec::new(),
        inputs: Vec::new(),
    })
}

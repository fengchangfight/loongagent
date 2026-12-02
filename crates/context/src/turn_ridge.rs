//! Purpose: The turn ridge — one summary row per turn, plus the access counter that orders which segments get forgotten first.
//!
//! Serves: the memory a restructure lifts (R1) and forgets (R3): a line per turn, written
//! when the turn ends, read back only when the ladder needs it (ADR-0024).
//!
//! # Contract
//! - **Design:** `docs/context/data-model.md` §5.6;
//!   `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §10 and §12.
//! - **Upstream:** `loong_kernel::ContextEngine::record_turn_summary` writes, and
//!   `turn/compaction.rs` reads through `heat_in` and `turn_summary_line`.
//! - **Downstream:** the `summary` table's `level = 1` rows and their `heat`,
//!   `last_access_seq` and `turn` columns.
//! - **Verify:** `cargo test -p loong-context --test schema`.

use crate::store::{Store, StoreError};
use rusqlite::params;

/// One turn's summary, as the kernel hands it over.
///
/// Purpose: Carry the five model-written fields beside the facts the kernel computed, so
/// the store never has to guess which is which.
///
/// Serves: `Store::insert_turn_summary`; the line R1 renders; the evidence R3 drops.
/// Design: `docs/context/data-model.md` §5.6.
/// Up: `loong_kernel::ContextEngine::record_turn_summary`.
/// Down: the `summary` row with `level = 1`.
/// Verify: `cargo test -p loong-context --test schema turn_summaries_round_trip_and_count_heat`.
#[derive(Debug, Clone)]
pub struct TurnSummary {
    /// Which turn of the session this is, counting user messages from 1.
    pub turn: u64,
    /// The first event sequence number this turn covered.
    pub seq_from: u64,
    /// The last one.
    pub seq_to: u64,
    /// What the turn was about, in one line.
    pub title: String,
    /// The model's `field: value` lines, in the order [`crate::TurnSummary::body`] set them.
    pub body: String,
    /// Search words that lead back here.
    pub clues: Vec<String>,
    /// Files the turn touched, computed from its own events rather than recalled.
    pub files: Vec<String>,
    /// Commands it ran, same.
    pub commands: Vec<String>,
    /// The subset of `commands` that were tests, same.
    pub tests: Vec<String>,
    /// True when the model wrote nothing usable and a program-shaped skeleton stood in.
    pub degraded: bool,
}

impl TurnSummary {
    /// Purpose: The row's id, derived from the turn number so one turn has exactly one row.
    ///
    /// Serves: `Store::insert_turn_summary`'s upsert key, and `note_summary_access`'s.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Store::insert_turn_summary`.
    /// Down: the `summary.id` primary key.
    /// Verify: `cargo test -p loong-context --test schema a_turn_summary_is_written_once_per_turn`.
    ///
    /// Contract: `turn-<n>`; stable across a rewrite of the same turn.
    pub fn id(&self) -> String {
        format!("turn-{}", self.turn)
    }

    /// Purpose: What the row is scoped to, in the store's `level:name` convention.
    ///
    /// Serves: `Store::insert_turn_summary`, and the `context status` view by scope.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Store::insert_turn_summary`.
    /// Down: `summary.scope`.
    /// Verify: `cargo test -p loong-context --test schema turn_summaries_round_trip_and_count_heat`.
    ///
    /// Contract: `turn:<n>`.
    pub fn scope(&self) -> String {
        format!("turn:{}", self.turn)
    }

    /// Purpose: The content one row stores: the model's lines, then the computed facts.
    ///
    /// Serves: the ridge line being read by a person as well as by a model.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Store::insert_turn_summary`.
    /// Down: `summary.content`.
    /// Verify: `cargo test -p loong-context --test schema`.
    ///
    /// Contract: `body` first, then `files:` / `commands:` / `tests:` lines only when
    /// they are non-empty. A row never stores a blank list.
    pub fn content(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        if !self.body.trim().is_empty() {
            lines.push(self.body.trim().to_string());
        }
        for (name, values) in [
            ("files", &self.files),
            ("commands", &self.commands),
            ("tests", &self.tests),
        ] {
            if !values.is_empty() {
                lines.push(format!("{name}: {}", values.join(" ")));
            }
        }
        lines.join("\n")
    }
}

impl Store {
    /// Purpose: Write one turn's summary, replacing whatever that turn wrote before.
    ///
    /// Serves: a resumed turn that ends twice leaving one ridge line, not two.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `loong_kernel::ContextEngine::record_turn_summary`.
    /// Down: `INSERT OR REPLACE` into `summary`, keyed by `turn`.
    /// Verify: `cargo test -p loong-context --test schema a_turn_summary_is_written_once_per_turn`.
    pub fn insert_turn_summary(&self, summary: &TurnSummary) -> Result<(), StoreError> {
        let now = now_secs();
        self.conn_ref()
            .execute(
                "INSERT INTO summary
                   (id, level, scope, title, content, status, producer, schema_ver,
                    seq_from, seq_to, superseded_by, domain, tokens, turn, heat,
                    last_access_seq, created_at, updated_at)
                 VALUES (?1,1,?2,?3,?4,?5,?6,?7,?8,?9,NULL,NULL,?10,?11,0,NULL,?12,?12)
                 ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    content = excluded.content,
                    status = excluded.status,
                    seq_from = excluded.seq_from,
                    seq_to = excluded.seq_to,
                    tokens = excluded.tokens,
                    updated_at = excluded.updated_at",
                params![
                    summary.id(),
                    summary.scope(),
                    summary.title,
                    summary.content(),
                    if summary.degraded { "degraded" } else { "open" },
                    if summary.degraded { "skeleton" } else { "chat" },
                    crate::store::SCHEMA_VERSION as i64,
                    summary.seq_from as i64,
                    summary.seq_to as i64,
                    crate::estimate_tokens(&summary.content()) as i64,
                    summary.turn as i64,
                    now,
                ],
            )
            .map(|_| ())
            .map_err(StoreError::from)
    }

    /// Purpose: Every turn summary whose interval overlaps the one asked about, with its heat.
    ///
    /// Serves: R1 rendering a lifted turn's line, and the older L2/L3 aggregation.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `loong_kernel::ContextEngine::turn_summary_line`.
    /// Down: `SELECT` over `summary` where `level = 1`.
    /// Verify: `cargo test -p loong-context --test schema turn_summaries_round_trip_and_count_heat`.
    ///
    /// Contract: ordered by `seq_from` ascending; overlap is inclusive on both ends,
    /// because a turn's first and last events belong to it.
    pub fn turn_summaries_in(
        &self,
        seq_from: u64,
        seq_to: u64,
    ) -> Result<Vec<(TurnSummary, u64)>, StoreError> {
        let mut stmt = self.conn_ref().prepare(
            "SELECT turn, seq_from, seq_to, title, content, heat
               FROM summary
              WHERE level = 1 AND turn IS NOT NULL
                AND seq_from <= ?2 AND seq_to >= ?1
              ORDER BY seq_from, turn",
        )?;
        let rows = stmt.query_map(params![seq_from as i64, seq_to as i64], |row| {
            Ok((
                TurnSummary {
                    turn: row.get::<_, i64>(0)? as u64,
                    seq_from: row.get::<_, i64>(1)? as u64,
                    seq_to: row.get::<_, i64>(2)? as u64,
                    title: row.get(3)?,
                    body: row.get(4)?,
                    clues: Vec::new(),
                    files: Vec::new(),
                    commands: Vec::new(),
                    tests: Vec::new(),
                    degraded: false,
                },
                row.get::<_, i64>(5)? as u64,
            ))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Purpose: Record that a recall hit a segment, so R3 keeps the used one longer.
    ///
    /// Serves: "heat orders deletion, nothing else" — it never moves a line.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `loong_kernel`'s `turn/recall.rs` after a hit.
    /// Down: `heat` and `last_access_seq` on the `level = 1` rows of that interval.
    /// Verify: `cargo test -p loong-context --test schema turn_summaries_round_trip_and_count_heat`.
    ///
    /// Contract: bumps every `level = 1` row overlapping the interval given as `seq_from`;
    /// an interval with no row is a no-op, not an error.
    pub fn note_summary_access(&self, id: &str) -> Result<(), StoreError> {
        self.conn_ref()
            .execute(
                "UPDATE summary
                    SET heat = heat + 1,
                        last_access_seq = (SELECT COALESCE(MAX(seq), 0) FROM atom)
                  WHERE id = ?1",
                params![id],
            )
            .map(|_| ())
            .map_err(StoreError::from)
    }

    /// Purpose: The total heat over an interval, which is what R3 orders deletions by.
    ///
    /// Serves: `forget_coldest_ridge` deciding that a segment nobody asked about goes first.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `loong_kernel::ContextEngine::heat_of`.
    /// Down: `SUM(heat)` over the overlapping `level = 1` rows.
    /// Verify: `cargo test -p loong-context --test schema turn_summaries_round_trip_and_count_heat`.
    pub fn heat_in(&self, seq_from: u64, seq_to: u64) -> Result<u64, StoreError> {
        let total: i64 = self.conn_ref().query_row(
            "SELECT COALESCE(SUM(heat), 0) FROM summary
              WHERE level = 1 AND seq_from <= ?2 AND seq_to >= ?1",
            params![seq_from as i64, seq_to as i64],
            |row| row.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    /// Purpose: How many lines the ridge shows, for the status view.
    ///
    /// Serves: `MemoryStatus::ridge_lines`, the number the F2 panel reports.
    /// Design: `docs/context/config.md` §11.
    /// Up: `loong_kernel::ContextEngine::memory_status`.
    /// Down: `COUNT(*)` over `level = 1`.
    /// Verify: `cargo test -p loong-kernel turn::tests::`.
    pub fn turn_summary_count(&self) -> Result<u64, StoreError> {
        let n: i64 = self.conn_ref().query_row(
            "SELECT COUNT(*) FROM summary WHERE level = 1",
            [],
            |row| row.get(0),
        )?;
        Ok(n.max(0) as u64)
    }
}

/// Purpose: Seconds since the epoch, for the two timestamp columns.
///
/// Contract: a clock that cannot be read yields 0 rather than failing a write.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

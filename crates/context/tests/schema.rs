//! Purpose: Pin the sidecar's reaction to a structure change and its turn-summary table: a version bump rebuilds instead of refusing, and heat is a count that R3 can order deletions by.
//!
//! Serves: ADR-0024's promise that a disposable cache never becomes the reason a
//! session loses its memory, and the three columns the restructure ladder reads.
//!
//! # Contract
//! - **Design:** `docs/context/data-model.md` §5.2 and §5.6;
//!   `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md` §12.
//! - **Upstream:** `loong_context::{Store, TurnSummary}` and `loong_eventlog`.
//! - **Downstream:** `loong_kernel`'s `ContextEngine::record_turn_summary` and
//!   `turn/compaction.rs`'s `heat_in`.
//! - **Verify:** `cargo test -p loong-context --test schema`.

use loong_context::{Store, TurnSummary};
use loong_eventlog::SessionLog;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static N: AtomicU64 = AtomicU64::new(0);

/// Purpose: A temporary session log removed when the test ends.
///
/// Serves: every test starting from a clean log and leaving nothing behind.
/// Design: `docs/context/data-model.md` §5.2.
/// Up: the schema tests.
/// Down: `TempLog::new`, `TempLog::path` and `TempLog::drop`.
/// Verify: `cargo test -p loong-context --test schema`.
struct TempLog(PathBuf);

impl TempLog {
    /// Purpose: Create a fresh temp log path and remove any stale file.
    ///
    /// Contract: `schema.rs` fixtures.
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "loong-context-schema-{}-{}.jsonl",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_file(&p);
        TempLog(p)
    }

    /// Purpose: The session log's path.
    ///
    /// Contract: `schema.rs` fixtures.
    fn path(&self) -> &PathBuf {
        &self.0
    }

    /// Purpose: Where the sidecar for this log lives.
    ///
    /// Contract: `schema.rs` fixtures; the same naming `ContextEngine` uses.
    fn db(&self) -> PathBuf {
        self.0.with_extension("jsonl.context.db")
    }
}

impl Drop for TempLog {
    /// Purpose: Remove the session log and its sidecar.
    ///
    /// Contract: `schema.rs` fixtures.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("jsonl.context.db"));
    }
}

/// Purpose: Write one user message and one tool result so there is something to derive.
///
/// Serves: a log with a real interval in it, which is what a rebuild has to reproduce.
/// Design: `docs/context/data-model.md` §5.1.
/// Up: the schema tests.
/// Down: `loong_eventlog::SessionLog`; no other callee.
/// Verify: `cargo test -p loong-context --test schema`.
fn seed(log: &PathBuf) {
    let mut session = SessionLog::create(log).unwrap();
    session
        .append(
            "message.appended",
            json!({"role": "user", "text": "修一下 config 层叠"}),
        )
        .unwrap();
    session
        .append(
            "tool.result",
            json!({"call_id": "c1", "ok": true, "output": "layered config merged"}),
        )
        .unwrap();
}

/// Purpose: A store written by an older schema is rebuilt from the log, not refused.
///
/// Serves: ADR-0024 §5 — "structure changed" must not mean "this session lost its memory".
/// Design: `docs/context/data-model.md` §5.2.
/// Up: `ContextEngine::open` in the kernel.
/// Down: `Store::open_rebuilding` and `Store::rebuild`.
/// Verify: `cargo test -p loong-context --test schema`.
#[test]
fn a_version_mismatch_rebuilds_instead_of_losing_the_session() {
    let tmp = TempLog::new();
    seed(tmp.path());
    {
        let mut store = Store::open(tmp.db()).unwrap();
        store.ingest(tmp.path()).unwrap();
        assert_eq!(store.atom_count().unwrap(), 2, "两条事件先被派生一次");
    }
    {
        let conn = rusqlite::Connection::open(tmp.db()).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', '5')",
            [],
        )
        .unwrap();
    }

    let (store, rebuilt) = Store::open_rebuilding(tmp.db(), tmp.path()).unwrap();
    assert!(rebuilt, "旧版本应触发重建");
    assert_eq!(
        store.atom_count().unwrap(),
        2,
        "重建之后两条事件还在：会话没有失忆"
    );
}

/// Purpose: A store at the current version is opened as-is, not rebuilt.
///
/// Serves: the common path staying cheap — no O(log) pass on every launch.
/// Design: `docs/context/data-model.md` §5.2.
/// Up: `ContextEngine::open`.
/// Down: `Store::open_rebuilding`.
/// Verify: `cargo test -p loong-context --test schema`.
#[test]
fn a_current_store_is_opened_without_a_rebuild() {
    let tmp = TempLog::new();
    seed(tmp.path());
    {
        let mut store = Store::open(tmp.db()).unwrap();
        store.ingest(tmp.path()).unwrap();
    }
    let (store, rebuilt) = Store::open_rebuilding(tmp.db(), tmp.path()).unwrap();
    assert!(!rebuilt);
    assert_eq!(store.atom_count().unwrap(), 2);
}

/// Purpose: Turn summaries round-trip, and heat counts accesses inside one span.
///
/// Serves: the ridge line R1 renders, and the ordering R3 deletes by.
/// Design: `docs/context/data-model.md` §5.6.
/// Up: `ContextEngine::record_turn_summary`, `turn/compaction.rs`.
/// Down: `Store::insert_turn_summary`, `turn_summaries_in`, `note_summary_access`, `heat_in`.
/// Verify: `cargo test -p loong-context --test schema`.
#[test]
fn turn_summaries_round_trip_and_count_heat() {
    let tmp = TempLog::new();
    seed(tmp.path());
    let store = Store::open(tmp.db()).unwrap();

    for (turn, from, to, title) in [(1u64, 10u64, 20u64, "修层叠"), (2, 21, 30, "补测试")] {
        store
            .insert_turn_summary(&TurnSummary {
                turn,
                seq_from: from,
                seq_to: to,
                title: title.to_string(),
                body: "did: 改 merge.rs".to_string(),
                clues: vec!["层叠".into()],
                files: vec!["src/merge.rs".into()],
                commands: vec!["cargo test".into()],
                tests: vec!["cargo test -p loong-config".into()],
                degraded: false,
            })
            .unwrap();
    }

    let hits = store.turn_summaries_in(15, 25).unwrap();
    assert_eq!(hits.len(), 2, "与区间相交的两条都要回来");
    assert_eq!(hits[0].0.turn, 1);
    assert_eq!(hits[0].1, 0, "新写入的 heat 是 0");
    assert_eq!(hits[0].0.body, "did: 改 merge.rs", "正文不含程序算的字段");
    assert_eq!(hits[0].0.files, vec!["src/merge.rs".to_string()]);
    assert_eq!(hits[0].0.commands, vec!["cargo test".to_string()]);
    assert_eq!(
        hits[0].0.tests,
        vec!["cargo test -p loong-config".to_string()]
    );
    assert_eq!(hits[0].0.clues, vec!["层叠".to_string()]);
    assert_eq!(store.heat_in(10, 20).unwrap(), 0);

    let id = hits[0].0.id();
    store.note_summary_access(&id).unwrap();
    store.note_summary_access(&id).unwrap();
    assert_eq!(store.heat_in(10, 20).unwrap(), 2);
    assert_eq!(store.heat_in(21, 30).unwrap(), 0, "heat 只记在被访问的那段");
}

/// Purpose: Writing the same turn twice replaces the row instead of doubling the ridge.
///
/// Serves: a resumed turn that ends twice leaving one line, not two.
/// Design: `docs/context/data-model.md` §5.6.
/// Up: `ContextEngine::record_turn_summary`.
/// Down: `Store::insert_turn_summary`.
/// Verify: `cargo test -p loong-context --test schema`.
#[test]
fn a_turn_summary_is_written_once_per_turn() {
    let tmp = TempLog::new();
    seed(tmp.path());
    let store = Store::open(tmp.db()).unwrap();
    let summary = TurnSummary {
        turn: 7,
        seq_from: 40,
        seq_to: 44,
        title: "第一次".to_string(),
        body: String::new(),
        clues: Vec::new(),
        files: Vec::new(),
        commands: Vec::new(),
        tests: Vec::new(),
        degraded: false,
    };
    store.insert_turn_summary(&summary).unwrap();
    let mut again = summary.clone();
    again.title = "第二次".to_string();
    store.insert_turn_summary(&again).unwrap();

    let hits = store.turn_summaries_in(40, 44).unwrap();
    assert_eq!(hits.len(), 1, "同一轮只有一行");
    assert_eq!(hits[0].0.title, "第二次");
}

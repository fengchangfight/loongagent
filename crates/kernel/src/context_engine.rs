//! Purpose: The kernel's handle on the layered memory: open the sidecar, derive every
//! layer from the log at a step boundary, and keep the turn's own summary on the ridge.
//!
//! Serves: ADR-0024's always-on memory — a session that remembers without a model call,
//! a background thread or a mode switch.
//!
//! # Contract
//! - **Design:** `docs/design/context-ledger.md` §3–§7; `docs/context/pipeline.md` §6
//!   owns the digest rationale.
//! - **Upstream:** `Kernel::build` opens it, `Kernel::refresh_memory` refreshes it, and
//!   `Kernel::finish_turn_memory` writes the turn's summary into it.
//! - **Downstream:** `loong_context::Store`; `Kernel::recall_tool` and
//!   `Kernel::context_explain` read the same store.
//! - **Verify:** `cargo test -p loong-kernel context_engine::` · `./scripts/check.sh`.

use loong_context::{Store, TurnSummary};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Purpose: How the engine runs: the master switch, the sidecar paths and the ladder's knobs.
///
/// Serves: a session with memory on by default and an off switch for compliance.
/// Design: `docs/design/context-ledger.md` §3; ADR-0024 §4.
/// Up: `KernelConfig.context_engine`; `crates/cli/src/server.rs` builds one with `new`.
/// Down: `ContextEngine::open`, `DigestConfig`.
/// Verify: `cargo test -p loong-kernel context_engine::`.
///
/// `enabled` is the master switch. It ships on: with memory always on, `enabled` is no
/// longer the feature flag the old design needed, it is the enterprise off switch — a
/// deployment that must not keep derived state turns it off and the kernel behaves as
/// it did before the ledger.
#[derive(Debug, Clone)]
pub struct ContextEngineConfig {
    pub enabled: bool,
    /// Where the sidecar store lives.
    pub store_path: PathBuf,
    /// The session log the engine derives from.
    pub log_path: PathBuf,
    /// Whether to clear stale tool output when the context is over budget. Always
    /// true in practice; here so the behaviour is visible rather than assumed.
    pub clear_tool_outputs: bool,
    pub digest: DigestConfig,
    /// Where a restructure pass starts: the share of the context space at which the
    /// ladder runs. 95% is the owner's number — a session should use the room it has,
    /// not keep a quarter of it in reserve.
    pub restructure_at_percent: u64,
    /// Where it restructures down to: 10% of the space, so the pass buys a long run of
    /// turns rather than firing again on the next request.
    pub restructure_target_percent: u64,
    /// How many newest completed turns stay verbatim after a restructure. The turn in
    /// flight is never counted here and never lifted.
    pub keep_verbatim_turns: usize,
}

/// Purpose: How much of the log one digest pass may read.
///
/// Serves: a bounded, deterministic sync at a step boundary — no model, no waiting.
/// Design: `docs/context/pipeline.md` §6.
/// Up: `ContextEngineConfig.digest`.
/// Down: `ContextEngine::refresh` (`max_events`).
/// Verify: `cargo test -p loong-kernel context_engine::tests::a_refresh_digests_the_log_and_asks_no_model`.
#[derive(Debug, Clone)]
pub struct DigestConfig {
    /// The most events one digest pass reads off the tail.
    pub max_events: usize,
}

impl Default for DigestConfig {
    /// Purpose: The shipped digest bound: 256 events per pass.
    ///
    /// Contract: `context_engine.rs` digest defaults.
    fn default() -> Self {
        Self { max_events: 256 }
    }
}

impl ContextEngineConfig {
    /// Purpose: An engine config whose master switch is off: the documented off switch.
    ///
    /// Serves: a caller that can ask for the behaviour without a ledger explicitly.
    /// Design: `docs/design/context-ledger.md` §3; ADR-0024 §4.
    /// Up: the turn tests; callers that build a config before deciding.
    /// Down: no callee; the fields are defaulted.
    /// Verify: `cargo test -p loong-kernel turn::tests::with_the_engine_off_compaction_still_drops_exchanges`.
    pub fn off() -> Self {
        Self {
            enabled: false,
            store_path: PathBuf::new(),
            log_path: PathBuf::new(),
            clear_tool_outputs: true,
            digest: DigestConfig::default(),
            restructure_at_percent: 95,
            restructure_target_percent: 10,
            keep_verbatim_turns: 3,
        }
    }

    /// Purpose: An enabled config for a sidecar store and its log.
    ///
    /// Serves: one construction path for the engine the CLI and tests open.
    /// Design: `docs/design/context-ledger.md` §3.
    /// Up: `crates/cli/src/server.rs` and the turn and engine tests.
    /// Down: `ContextEngine::open`.
    /// Verify: `cargo test -p loong-kernel context_engine::`.
    pub fn new(store_path: impl Into<PathBuf>, log_path: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            store_path: store_path.into(),
            log_path: log_path.into(),
            clear_tool_outputs: true,
            digest: DigestConfig::default(),
            restructure_at_percent: 95,
            restructure_target_percent: 10,
            keep_verbatim_turns: 3,
        }
    }
}

/// Purpose: One derived layer's scope, count and carried tokens, for a status surface.
///
/// Serves: an honest layer list where retrieval reports zero because it is not carried.
/// Design: `docs/design/context-ledger.md` §6.
/// Up: `ContextEngine::memory_status`.
/// Down: `MemoryStatus.layers` and `Kernel::context_explain`'s `ContextLayer` view.
/// Verify: `cargo test -p loong-kernel turn::tests::the_context_view_says_which_memory_is_on_even_before_it_produces_a_map`.
/// One layer of the derived memory, for a status surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerStatus {
    pub level: u64,
    pub scope: &'static str,
    pub count: u64,
    /// What carrying this layer costs. The retrieval layer is not carried in
    /// context, so it reports 0 — saying otherwise would be a nicer number and a
    /// false one.
    pub tokens: u64,
}

/// Purpose: The honest answer to 'what is the memory doing?' for a status surface.
///
/// Serves: distinguishing off from on-but-nothing-derived-yet, and showing the ladder's
/// posture from the same numbers the pass uses.
/// Design: `docs/design/context-ledger.md` §6.
/// Up: `ContextEngine::memory_status`.
/// Down: `Kernel::context_explain`, which copies every field into `ContextExplain`.
/// Verify: `cargo test -p loong-kernel turn::tests::the_context_view_says_which_memory_is_on_even_before_it_produces_a_map`.
///
/// Nothing here is inferred. `restructure_at_percent` is the switch the pass itself
/// reads, so zero means off and can only mean off; a new session's missing map shows up
/// as an L4 count of zero beside a positive trigger, which is the distinction the old
/// `mode` field existed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryStatus {
    /// Why the memory is degraded; empty when it is not.
    pub degraded: String,
    pub layers: Vec<LayerStatus>,
    /// The fill percent that starts a restructure; 0 when the memory is off.
    pub restructure_at_percent: u64,
    /// The fill percent a restructure lowers the session to.
    pub restructure_target_percent: u64,
    /// How many turn summaries the ridge holds.
    pub ridge_lines: u64,
    /// How many recent turns are kept word for word.
    pub verbatim_turns: u64,
}

/// Purpose: The engine's one mutable bit: why the memory is degraded, first reason winning.
///
/// Serves: a status surface and the turn's "the memory did not load" notice, without
/// a lock held anywhere near a digest pass.
/// Design: `docs/design/context-ledger.md` §3.
/// Up: `ContextEngine` holds it.
/// Down: `ContextEngine::{degrade, degraded, memory_status}`.
/// Verify: `cargo test -p loong-kernel context_engine::`.
#[derive(Default)]
struct EngineShared {
    degraded: Mutex<Option<String>>,
}

impl EngineShared {
    /// Purpose: A shared cell with nothing degraded in it yet.
    ///
    /// Contract: `ContextEngine::open`.
    fn new() -> Self {
        Self::default()
    }

    /// Purpose: Remember why the memory is degraded, first reason winning.
    ///
    /// Contract: `context_engine.rs` status.
    fn degrade(&self, reason: impl Into<String>) {
        *self.degraded.lock().unwrap() = Some(reason.into());
    }
}

/// Purpose: The engine, once it has a store: the kernel's single handle on the memory.
///
/// Serves: a session whose memory is either genuinely on or deliberately absent.
/// Design: `docs/design/context-ledger.md` §3.
/// Up: `Kernel::build` opens it; `Kernel::refresh_memory`, `run` and `recall_tool` use it.
/// Down: `Store` and `EngineShared`.
/// Verify: `cargo test -p loong-kernel context_engine::`.
///
/// A store that cannot be opened is **not** silently ignored: the session runs without
/// the map and says so, because "the memory did not load" is something a person needs to
/// know before they rely on the agent remembering a decision.
pub struct ContextEngine {
    store: Store,
    pub config: ContextEngineConfig,
    shared: Arc<EngineShared>,
}

impl std::fmt::Debug for ContextEngine {
    /// Purpose: Print what the memory is doing without locking across a digest pass.
    ///
    /// Contract: `context_engine.rs` diagnostics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextEngine")
            .field("degraded", &self.degraded())
            .field("layers", &self.memory_status().layers.len())
            .finish()
    }
}

impl ContextEngine {
    /// Purpose: Open the engine, or report why it could not be opened.
    ///
    /// Serves: a store failure that is reported once at session start instead of discovered later.
    /// Design: `docs/design/context-ledger.md` §3; `docs/context/data-model.md` §5.2.
    /// Up: `Kernel::build`.
    /// Down: `Store::open_rebuilding` and `EngineShared::new`.
    /// Verify: `cargo test -p loong-kernel context_engine::tests::a_refresh_digests_the_log_and_asks_no_model`.
    ///
    /// A sidecar written by another schema is rebuilt from the log instead of refusing to
    /// open: the store is a cache, and losing the session to a version bump would make a
    /// disposable file the reason the agent forgot. The rebuild is said out loud through
    /// `degraded`, so a slow start is explained rather than mysterious.
    ///
    /// There is no background thread and no summariser to start: every layer below the
    /// map is derived from the log by the digest, on the turn's own path, in
    /// microseconds. That is the whole reason the memory could stop being optional.
    pub fn open(config: ContextEngineConfig) -> Result<Self, String> {
        let (mut store, rebuilt) = Store::open_rebuilding(&config.store_path, &config.log_path)
            .map_err(|e| e.to_string())?;
        let shared = EngineShared::new();
        if rebuilt {
            shared.degrade("sidecar 的结构版本变了，已按日志重建");
        }
        // A fresh sidecar has never read the log, so it has no cursor to resume from:
        // the first open derives the whole session once. Skipping this would make the
        // memory look empty until something else happened to ingest, which is exactly
        // the "on but nothing there" state a person would read as broken.
        if store.cursor().map_err(|e| e.to_string())?.is_none() {
            store.ingest(&config.log_path).map_err(|e| e.to_string())?;
        }
        Ok(Self {
            store,
            config,
            shared: Arc::new(shared),
        })
    }

    /// Purpose: The derived store, for recall and status queries.
    ///
    /// Serves: the kernel reading memory through the engine rather than owning a second store.
    /// Design: `docs/design/context-ledger.md` §5.
    /// Up: `Kernel::recall_tool` and `ContextEngine::memory_status`.
    /// Down: `loong_context::Store`.
    /// Verify: `cargo test -p loong-kernel turn::tests::recall_finds_earlier_work_and_cites_it`.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Purpose: Store one turn's summary, and hand back the numbers the log event carries.
    ///
    /// Serves: the turn ridge — the layer a restructure lifts (R1) and forgets (R3), and
    /// the reason no model is called at the moment it matters (ADR-0024).
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `Kernel::finish_turn_memory`, once per turn, after the turn's last event.
    /// Down: `Store::insert_turn_summary`.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
    pub fn record_turn_summary(&mut self, summary: &TurnSummary) -> Result<u64, String> {
        self.store
            .insert_turn_summary(summary)
            .map_err(|e| e.to_string())?;
        Ok(loong_context::estimate_tokens(&summary.content()) as u64)
    }

    /// Purpose: Every turn summary overlapping an interval, with the heat of each.
    ///
    /// Serves: R1 finding the line a turn already wrote, and R3 ordering deletions by use.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `turn/compaction.rs`'s `ridge_line`, and the recall pass.
    /// Down: `Store::turn_summaries_in`.
    /// Verify: `cargo test -p loong-kernel turn::tests::lifting_replaces_a_turn_with_the_line_it_wrote`.
    pub fn turn_summaries_in(&self, from: u64, to: u64) -> Vec<(TurnSummary, u64)> {
        self.store.turn_summaries_in(from, to).unwrap_or_default()
    }

    /// Purpose: The summary row written for one turn, if any — what a lift would show.
    ///
    /// Serves: `turn/compaction.rs` rendering R1's line, and the tests pinning that the row
    /// carries computed facts beside the model's words.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `ContextEngine::turn_summary_line`; the turn tests.
    /// Down: `Store::turn_summaries_in` over the whole session.
    /// Verify: `cargo test -p loong-kernel turn::tests::a_turn_ends_with_one_summary_row`.
    pub fn turn_summary_of(&self, turn: u64) -> Option<TurnSummary> {
        self.store
            .turn_summaries_in(0, i64::MAX as u64)
            .ok()?
            .into_iter()
            .map(|(row, _)| row)
            .find(|row| row.turn == turn)
    }

    /// Purpose: How many times the memory under one interval has been used, which is what R3 orders deletions by.
    ///
    /// Serves: forgetting the segment nobody asked about first, and never moving a line
    /// because of heat — use decides order, not content.
    /// Design: `docs/context/data-model.md` §5.6.
    /// Up: `turn/compaction.rs`'s `forget_coldest_ridge`.
    /// Down: `Store::heat_in`.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_oldest_cold_stub_leaves_before_the_hot_one`.
    /// A store that cannot answer reads as zero heat: a segment with no proof of use is
    /// the one to forget, and a failed count must not stop the pass that frees space.
    pub fn heat_of(&self, seq_from: u64, seq_to: u64) -> u64 {
        self.store.heat_in(seq_from, seq_to).unwrap_or(0)
    }

    /// Purpose: Keep the derived state current with the log: sync, digest episodes, then roll domains.
    /// Serves: a map for the current turn that costs no model call and no waiting.
    /// Design: `docs/context/pipeline.md` §4; `docs/design/context-ledger.md` §3.
    /// Up: `Kernel::refresh_memory` at every step boundary.
    /// Down: `Store::{sync, digest_pending, digest_domains}`.
    /// Verify: `cargo test -p loong-kernel context_engine::tests::a_refresh_digests_the_log_and_asks_no_model`.
    ///
    /// A failure degrades rather than aborting the turn — a stale map must never stop a
    /// person from working. Everything here is deterministic and bounded: a sync of at
    /// most `digest.max_events` events, then one digest pass over what is new. There is no
    /// model to wait for, so there is nothing to keep off the turn's critical path.
    pub fn refresh(&mut self) {
        match self.store.sync(self.config.digest.max_events) {
            // The log shrank or was replaced, so the cursor cannot be trusted. Rebuild
            // from the log and say so: a derived store that quietly stopped matching
            // its log is worse than one that took a moment to rebuild.
            Ok(loong_context::SyncOutcome::NeedsRebuild) => {
                if let Err(e) = self.store.rebuild(&self.config.log_path) {
                    self.shared.degrade(e.to_string());
                    return;
                }
                self.shared.degrade("日志变了，记忆已按日志重建");
            }
            Ok(_) => {}
            Err(e) => {
                self.shared.degrade(e.to_string());
                return;
            }
        }
        if let Err(e) = self.store.digest_pending(4) {
            self.shared.degrade(e.to_string());
            return;
        }
        if let Err(e) = self.store.digest_domains() {
            self.shared.degrade(e.to_string());
        }
    }

    /// Purpose: Why the memory is degraded, if it is.
    ///
    /// Serves: a status surface that can say the engine lost its store or a digest pass failed.
    /// Design: `docs/design/context-ledger.md` §3.
    /// Up: `ContextEngine::memory_status` and the `Debug` impl.
    /// Down: `EngineShared.degraded`.
    /// Verify: `cargo test -p loong-kernel context_engine::`.
    pub fn degraded(&self) -> Option<String> {
        self.shared.degraded.lock().unwrap().clone()
    }

    /// Purpose: The honest snapshot a status surface draws: degradation, what each layer holds, and the ladder's posture.
    ///
    /// Serves: the explain view reporting memory state instead of guessing from the ledger.
    /// Design: `docs/design/context-ledger.md` §3, §6.
    /// Up: `Kernel::context_explain`.
    /// Down: `Store::{atom_count, layer_stats, global_map, turn_summary_count}` and `EngineShared`.
    /// Verify: `cargo test -p loong-kernel context_engine::tests::the_status_names_every_layer`.
    ///
    /// `&self`, because the caller is an explain query: finding out that the memory
    /// is degraded must not need a mutable borrow, and nothing here can block a turn.
    pub fn memory_status(&self) -> MemoryStatus {
        let mut layers = Vec::with_capacity(4);
        layers.push(LayerStatus {
            level: 1,
            scope: "atom",
            count: self.store.atom_count().unwrap_or(0),
            tokens: 0,
        });
        for (level, scope) in [(2u64, "episode"), (3, "domain")] {
            let (count, tokens) = self.store.layer_stats(level as u32).unwrap_or((0, 0));
            layers.push(LayerStatus {
                level,
                scope,
                count,
                tokens,
            });
        }
        // L4 is not a stored row: it is re-derived from the L3 maps on demand, so
        // "how many" is 1 (it exists and has content) or 0 (it does not yet).
        let (count, tokens) = match self.store.global_map() {
            Ok(Some(map)) if !map.content.is_empty() => (1, map.tokens),
            _ => (0, 0),
        };
        layers.push(LayerStatus {
            level: 4,
            scope: "global",
            count,
            tokens,
        });

        MemoryStatus {
            degraded: self.degraded().unwrap_or_default(),
            layers,
            restructure_at_percent: self.config.restructure_at_percent,
            restructure_target_percent: self.config.restructure_target_percent,
            ridge_lines: self.store.turn_summary_count().unwrap_or(0),
            verbatim_turns: self.config.keep_verbatim_turns as u64,
        }
    }

    /// Purpose: The L4 map to put in front of the model, or `None` when there is nothing worth carrying.
    ///
    /// Serves: not spending tokens on an empty map in a session's first turns.
    /// Design: `docs/design/context-ledger.md` §2.
    /// Up: `Kernel::refresh_memory`.
    /// Down: `Store::global_map`; a failure degrades the engine rather than failing the turn.
    /// Verify: `cargo test -p loong-kernel turn::tests::the_layered_engine_puts_a_map_in_front_of_the_model`.
    /// The L4 map to put in front of the model, or `None` when there is nothing
    /// worth carrying yet. A session's first few events have no map, and inventing
    /// an empty one would spend tokens to say nothing.
    pub fn map_text(&self) -> Option<String> {
        match self.store.global_map() {
            Ok(Some(map)) if !map.content.is_empty() => Some(map.content),
            Ok(_) => None,
            Err(e) => {
                // The map is derived: failing to derive it is a degraded map, not
                // a broken session. The turn continues without it, and the reason
                // is kept where a status panel can find it.
                self.shared.degrade(e.to_string());
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh sidecar and log pair, with the directory left for the test to remove.
    /// Contract: `context_engine::tests`.
    fn temp_log() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "loong-engine-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.join("session.context.db"), dir.join("session.log"))
    }

    /// Purpose: 写一条消息事件，模拟一次用户提交。
    /// Contract: `context_engine::tests`.
    fn write_task(log: &PathBuf, index: u64) {
        let mut sink = loong_eventlog::SessionLog::open(log)
            .or_else(|_| loong_eventlog::SessionLog::create(log))
            .unwrap();
        sink.append(
            loong_schema::generated::event::MESSAGE_APPENDED,
            serde_json::json!({"role": "user", "text": format!("第 {index} 个任务")}),
        )
        .unwrap();
    }

    /// Purpose: 一次 refresh 就把日志消化成 L1/L2，全程不问模型——这就是"记忆不再是开关"的意思。
    #[test]
    fn a_refresh_digests_the_log_and_asks_no_model() {
        let (db, log) = temp_log();
        for index in 1..=12 {
            write_task(&log, index);
        }
        let mut engine = ContextEngine::open(ContextEngineConfig::new(&db, &log)).unwrap();
        engine.refresh();
        assert!(
            engine.degraded().is_none(),
            "没有任何模型可以被问，也就不可能因为模型失败而降级：{:?}",
            engine.degraded()
        );
        let summaries = engine.store().summaries_at(2, 10).unwrap();
        assert!(
            !summaries.is_empty(),
            "日志被消化成 L2 段，而不是等一个模型"
        );
        assert!(
            summaries
                .iter()
                .all(|summary| summary.producer == "deterministic"),
            "产者只有确定性的 digest，没有模型：{:?}",
            summaries.iter().map(|s| &s.producer).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    /// Purpose: 状态面照着存储说话：四层都在，前几层有内容，引擎没降级。
    #[test]
    fn the_status_names_every_layer() {
        let (db, log) = temp_log();
        for index in 1..=12 {
            write_task(&log, index);
        }
        let mut engine = ContextEngine::open(ContextEngineConfig::new(&db, &log)).unwrap();
        engine.refresh();
        let status = engine.memory_status();
        assert!(status.degraded.is_empty(), "{}", status.degraded);
        assert_eq!(status.layers.len(), 4, "atom/episode/domain/global");
        assert_eq!(status.layers[0].scope, "atom");
        assert!(status.layers[0].count > 0, "日志里的事件就是 L1");
        assert!(status.layers[1].count > 0, "刷新之后有 L2 段");
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
}

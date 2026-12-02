//! Purpose: The long-session gate: sixty turns of a real ledger never thrash, every
//! restructure really shrinks the context, and turn one's work stays findable afterwards.
//!
//! Serves: the claim ADR-0024 rests on — memory that is always on a long session must
//! make the session cheaper to continue, not just more thorough. A design that only
//! looked right in a ten-turn test could still thrash at turn fifty.
//!
//! # Contract
//! - **Design:** `docs/design/context-ledger.md` §4; `docs/context/status.md` §11.1.
//! - **Upstream:** no caller; `cargo test` runs it.
//! - **Downstream:** `Kernel`, `ContextEngine` and `loong_context::Store`, through the
//!   public API only — the same surface a caller has.
//! - **Verify:** `cargo test -p loong-kernel --test long_session`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use loong_context::{SearchQuery, Store};
use loong_kernel::{estimate_tokens, ContextEngineConfig, Kernel, KernelConfig};
use loong_providers::{
    ChatMessage, CompletionRequest, CompletionResponse, Model, ModelError, ToolCallRequest, Usage,
};

/// The budget the session is given: 40k. The enforced ceiling is 80% of it (32k, the
/// shipped `compact_at_percent`), and the memory's own 95% trigger (38k) sits above that,
/// so the ceiling is what fires and the trigger only binds when a pack raises it. The 10%
/// target is 4k. Both are small enough for sixty turns to cross several times, so the
/// ladder is exercised for real rather than only at the end.
const BUDGET: u64 = 40_000;

/// How much padding each reply carries, in characters: about 2k tokens, so a restructure
/// fires roughly every nineteen turns once the session is warm.
const PADDING_CHARS: usize = 8_000;

/// Purpose: A model that answers every turn the same way and remembers how big each request was.
///
/// Serves: the gate's three measurements, from the only place that sees the request.
/// Design: `docs/design/context-ledger.md` §4.
/// Up: `Kernel::submit`.
/// Down: `CompletionResponse`; the shared request sizes.
/// Verify: `cargo test -p loong-kernel --test long_session`.
struct LongModel {
    /// The estimated tokens of every request, in order, so a restructure's effect is
    /// visible as the step from one number to the next.
    sizes: Arc<Mutex<Vec<u64>>>,
    /// How many turns have been answered.
    turns: u64,
}

impl Model for LongModel {
    /// Purpose: Answer turn N with a memory block naming this turn's file, after recording the request size.
    /// Serves: the only place that sees the request, so the only place that can measure it.
    /// Design: `docs/design/context-ledger.md` §4.
    /// Up: `Kernel::submit`.
    /// Down: `CompletionResponse`; the shared request sizes.
    /// Verify: `cargo test -p loong-kernel --test long_session`.
    fn complete(&mut self, request: &CompletionRequest) -> Result<CompletionResponse, ModelError> {
        let size: u64 = request
            .messages
            .iter()
            .map(|message| match message {
                ChatMessage::System { text } | ChatMessage::User { text } => estimate_tokens(text),
                ChatMessage::Assistant { text, .. } => {
                    text.as_deref().map(estimate_tokens).unwrap_or(0)
                }
                ChatMessage::Tool { output, .. } => estimate_tokens(output),
            })
            .sum();
        self.sizes.lock().unwrap().push(size);
        self.turns += 1;
        let turn = self.turns;
        let file = if turn == 1 {
            "alpha.rs".to_string()
        } else {
            format!("turn{turn}.rs")
        };
        // A reply as long as a real one, with the summary the prompt asks for at the end.
        let padding = "一个真实回复会在这里展开：读了哪些文件、为什么这样改、跑过什么测试。"
            .repeat(PADDING_CHARS / 30);
        let text = format!(
            "第 {turn} 轮：我把 {file} 里的解析顺序改了，测试通过。{padding}\n\
             <memory>\n\
             title: 第 {turn} 轮 改 {file} 的解析顺序\n\
             did: 修改 src/{file}，跑了 cargo test\n\
             conclusion: 第 {turn} 轮 的改动已验证\n\
             open: 还没有覆盖 Windows 路径\n\
             clues: {file} 解析 parser\n\
             </memory>"
        );
        Ok(CompletionResponse {
            text: Some(text),
            tool_calls: Vec::<ToolCallRequest>::new(),
            usage: Usage::default(),
        })
    }
}

/// Purpose: A workspace and log path under the system temp directory, removed when dropped.
///
/// Serves: a test that needs a real file path without a temp-dir crate.
/// Design: `docs/context/status.md` §11.1.
/// Up: `the_long_session`.
/// Down: nothing; the `Drop` impl deletes the directory.
/// Verify: `cargo test -p loong-kernel --test long_session`.
struct Temp {
    /// The workspace directory, which also holds the log and the sidecar.
    dir: PathBuf,
    /// The session log.
    log: PathBuf,
}

impl Temp {
    /// Purpose: A fresh directory and log path for one test.
    /// Contract: `long_session.rs` fixtures.
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("loong-long-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temp workspace");
        let log = dir.join("session.jsonl");
        Self { dir, log }
    }

    /// Purpose: The sidecar the engine will use for this log.
    /// Contract: `long_session.rs` fixtures.
    fn store(&self) -> PathBuf {
        self.log.with_extension("context.db")
    }
}

impl Drop for Temp {
    /// Purpose: Delete the directory, so a failing run leaves nothing behind.
    /// Contract: `long_session.rs` fixtures.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Purpose: Open a kernel whose memory is on, with the long-session model wired to its probe.
/// Contract: `long_session.rs` fixtures.
fn kernel(t: &Temp) -> (Kernel, Arc<Mutex<Vec<u64>>>) {
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let model = LongModel {
        sizes: Arc::clone(&sizes),
        turns: 0,
    };
    let mut config = KernelConfig::new(&t.dir);
    config.budget_tokens = Some(BUDGET);
    config.context_engine = Some(ContextEngineConfig::new(t.store(), t.log.clone()));
    let k = Kernel::create(&t.log, config, Box::new(model)).expect("a kernel");
    (k, sizes)
}

/// Purpose: The `memory.restructured` events in a finished session's log, with the sizes around each.
/// Contract: `long_session.rs` fixtures.
fn restructure_seqs(log: &Path) -> Vec<u64> {
    loong_eventlog::replay(log)
        .expect("the log replays")
        .events
        .into_iter()
        .filter(|event| event.kind == loong_schema::generated::event::MEMORY_RESTRUCTURED)
        .map(|event| event.seq)
        .collect()
}

/// Purpose: Sixty turns must restructure, but never more than four times, and the session must not thrash.
#[test]
fn sixty_turns_restructure_a_few_times_and_never_thrash() {
    // The failure this guards against is subtle: a pass that does not reach its target
    // fires again on the next request, and the session spends its life compacting. Four
    // is the ceiling because sixty turns at 2k each fit in one 40k budget fewer than four
    // times; more than that means a pass did not hold.
    let t = Temp::new("thrash");
    let (mut k, _sizes) = kernel(&t);
    for turn in 1..=60 {
        k.submit(&format!("第 {turn} 轮：继续"))
            .unwrap_or_else(|e| panic!("turn {turn} failed: {e:?}"));
    }

    let restructures = restructure_seqs(&t.log);
    assert!(
        !restructures.is_empty(),
        "sixty turns at 2k each must cross a 38k trigger at least once"
    );
    assert!(
        restructures.len() <= 4,
        "a restructure that misses its target fires again and again: {} passes",
        restructures.len()
    );
    assert!(
        restructures.len() >= 2,
        "sixty turns cross the ceiling more than once: {} passes",
        restructures.len()
    );

    let explained = k.context_explain();
    assert!(
        explained.context_tokens < BUDGET * 95 / 100,
        "the session ends below the trigger, not on it: {} tokens",
        explained.context_tokens
    );
    assert_eq!(
        explained.memory_restructure_at_percent, 95,
        "memory stayed on for the whole session"
    );
    assert!(
        explained.memory_degraded.is_empty(),
        "no degradation in sixty ordinary turns: {}",
        explained.memory_degraded
    );
    assert!(
        explained.memory_ridge_lines >= 50,
        "every finished turn left a line on the ridge: {}",
        explained.memory_ridge_lines
    );
}

/// Purpose: Every request after a restructure must be smaller than the one that triggered it.
#[test]
fn every_restructure_really_shrinks_the_next_request() {
    // "The context shrank" is a claim about the next request, not about the ledger: a
    // pass could rewrite entries and leave the prompt the same size. So this measures
    // what the model was actually handed.
    let t = Temp::new("shrink");
    let (mut k, sizes) = kernel(&t);
    for turn in 1..=60 {
        k.submit(&format!("第 {turn} 轮：继续"))
            .unwrap_or_else(|e| panic!("turn {turn} failed: {e:?}"));
    }

    let sizes = sizes.lock().unwrap().clone();
    let restructures = restructure_seqs(&t.log);
    assert!(!restructures.is_empty(), "the session must restructure");

    // A restructure happens between two turns, so the first request of the next turn is
    // the smaller one. Comparing each turn's largest request with the next turn's first
    // is what a person would feel as "the session got lighter".
    let mut shrank = 0;
    for window in sizes.windows(2) {
        let (before, after) = (window[0], window[1]);
        if after < before / 2 {
            shrank += 1;
        }
    }
    assert!(
        shrank >= restructures.len(),
        "at least one visible halving per restructure: {shrank} halvings, {} passes, sizes {sizes:?}",
        restructures.len()
    );
    assert!(
        *sizes.last().unwrap() < BUDGET * 95 / 100,
        "the last request is below the trigger: {:?}",
        sizes.last()
    );
}

/// Purpose: After sixty turns, the file turn one worked on is still findable by name.
#[test]
fn turn_one_is_still_findable_by_the_file_it_touched() {
    // The whole point of the ridge: turn one's original text is long gone from the
    // context, but its line is not, and `recall` reads the same store the tool reads.
    let t = Temp::new("recall");
    let (mut k, _sizes) = kernel(&t);
    for turn in 1..=60 {
        k.submit(&format!("第 {turn} 轮：继续"))
            .unwrap_or_else(|e| panic!("turn {turn} failed: {e:?}"));
    }

    let store = Store::open(t.store()).expect("the sidecar opens");
    let hits = store
        .recall(&SearchQuery {
            terms: vec!["alpha".to_string()],
            entity: None,
            tool: None,
            kind: None,
            role: None,
            seq_from: None,
            seq_to: None,
            limit: 5,
        })
        .expect("the ridge is searchable");
    assert!(
        !hits.is_empty(),
        "turn one's line must still be in the ridge after sixty turns"
    );
    assert!(
        hits.iter()
            .any(|hit| format!("{hit:?}").contains("alpha.rs")),
        "and it must name the file: {hits:?}"
    );

    // The memory is still on, and the map was never lost along the way.
    let explained = k.context_explain();
    assert_eq!(explained.memory_restructure_at_percent, 95);
    assert!(
        explained
            .memory_layers
            .iter()
            .any(|layer| layer.level == 1 && layer.count >= 50),
        "L1 carries the session's own record: {:?}",
        explained.memory_layers
    );
}

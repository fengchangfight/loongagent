# 分层记忆永远开启 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把上下文整理从"到阈值做一次有损压缩"改成"沿已有摘要层级抬一级"，让 95% 的窗口在不调用模型的情况下回到 10% 以下，并删掉 `record` 模式与独立的摘要模型。

**Architecture:** 每轮末聊天模型顺手写一条 L1 轮摘要（sidecar，不进上下文）。95% 时内核对模型零调用，只按 R0→R1→R2→R3 阶梯把逐字历史换成早已写好的摘要行，直到低于目标水位；重建复用现有的 `Ledger` 存根层（`Category::Stub` + `ChatMessage::System`），因此抬级与合并不引入新数据结构。

**Tech Stack:** Rust 2021 workspace（`crates/kernel`、`crates/context`、`crates/config`、`crates/cli`、`crates/schema`）、SQLite sidecar（`rusqlite`）、codegen 生成的 `gen` 类型（`scripts/gen-schema.py`）。

**Spec:** `docs/superpowers/specs/2026-12-02-layered-memory-always-on-design.md`

## Global Constraints

- 触发水位 `restructure_at_percent = 95`，目标水位 `restructure_target_percent = 10`，两者都按 `current_window() - reserved_context_size`（`reserved` 上限 `window/2`）计算，再与企业 `budget_tokens` 取小。
- 抬级后逐字层保留 `keep_verbatim_turns = 3` 轮，**当前未完成的轮不计入、永不抬级**。
- 整理阶梯 R0→R3 全程**不调用任何模型**；R2 一次只合并一对相邻段，直到达标才停。
- 钉住层（系统提示、任务卡、认知地图）永不被 R0–R3 选中。
- 原文消息永不出 JSONL；R3 只删摘要行（`Ledger` 存根），sidecar 与日志不动。
- `recall` / `expand` 只追加到消息末尾，已有消息的字节不变。
- 每个 `.rs` 文件与每个条目都要有 `//!`/`///` 契约（`Purpose` + 五个标签），文案用简体中文、短句、说人话。
- `./scripts/check.sh` 每个任务结束时都是绿的；`docs/human-written/` 一个字都不许动。
- 阈值相关的常量只从 `ContextEngineConfig` 读，实现里不出现字面量 `95`、`10`、`3`。

## Review Focus

1. **模型不写 `<memory>` 块**（只聊天、只调工具、或写坏了）。期望：轮次正常结束，用程序抽的骨架产出一条标记 `degraded` 的 L1，记忆机制照常工作。测试放在 Task 4。
2. **单轮就超过目标水位**（当前轮 50k、目标 18k）。期望：只许 R0 清旧工具输出，正在进行的轮一个字都不抬，轮末再把它抬掉。测试放在 Task 6。
3. **sidecar 版本不匹配或中途崩溃**。期望：从 JSONL 自动重建，会话不失忆，并记一条 `memory.degraded` 说明原因。测试放在 Task 3。
4. **resume 到窗口更小的模型**。期望：按新窗口算触发点与目标，一次整理到位，不逐步试探、不出现"压一点发一次"。测试放在 Task 10。
5. **`recall` 取回一大段证据**（整段工具输出）。期望：追加的展开块按 `expand_budget` 截断尾部，绝不把刚整理干净的窗口再撑爆。测试放在 Task 8。

---

### Task 1: ADR-0018 与上位文档改写

**Files:**
- Create: `docs/decisions/0018-memory-always-on.md`
- Modify: `docs/decisions/0006-turn-roles.md`（§4 压缩顺序）、`docs/decisions/0017-layered-context.md`（§5 两个模式）、`docs/design/context-ledger.md`、`docs/design/flows/context-compaction.md`、`docs/context/config.md`、`docs/context/recall.md`、`docs/context/pipeline.md`、`docs/context/data-model.md`、`docs/README.md`（ADR 索引）

**Interfaces:**
- Consumes: 设计稿 `2026-12-02-layered-memory-always-on-design.md` 全文。
- Produces: `ADR-0018` 路径，后续每个 `.rs` 契约的 `Design:` 字段指向它或它指向的设计稿。

- [ ] **Step 1: 写 ADR-0018**，只记决策不重复设计：①语义记忆永远开启，`record` 删除，摘要与聊天共用一个模型；②整理是"抬级"不是"重新总结"，因此整理时刻零模型调用；③阈值改窗口 95%/10%；④sidecar 版本不匹配自动重建；⑤保留 `[context_engine] enabled` 作为企业强制关闭位。每条给一句被否决的替代方案与理由。

- [ ] **Step 2: 改 `docs/decisions/0017-layered-context.md` §5**：把"两个模式"改为"一个模式"，删掉 `record` 的描述，并在开头 `Up:`/`Authority` 处加一行"§5 已由 ADR-0018 取代"。

- [ ] **Step 3: 改 `docs/decisions/0006-turn-roles.md` §4**：把压缩顺序 R0–R4 换成设计稿 §6 的 R0–R3 表，并写明"引擎开启时走阶梯，关闭时走原有丢最老交换"。

- [ ] **Step 4: 改四份 context 文档**：`context-compaction.md` 写阶梯与目标水位；`context-ledger.md` 写三档驻留与摘要脊；`recall.md` 写"只追加不重排 + `heat` 决定删除顺序"；`config.md` 删 `mode`/`[summarizer]` 段、加三个新键；`pipeline.md` 与 `data-model.md` 把 L1 粒度从"段"改成"轮"。

- [ ] **Step 5: 跑门禁并提交**

Run: `./scripts/check.sh`
Expected: 全绿（含 `check-docs.py` 的链接、头部字段、字符预算、`Up` 链）

```bash
git add docs/ && git commit -m "docs: ADR-0018 分层记忆永远开启，改写上位文档"
```

---

### Task 2: `<memory>` 块的解析与剥离

**Files:**
- Create: `crates/kernel/src/turn/memory_block.rs`
- Modify: `crates/kernel/src/turn.rs`（`mod` 声明、`record_assistant` 调用处、`Kernel` 字段 `turn_memory`）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: 现有 `record_assistant(&mut self, text: Option<&str>, calls: &[ToolCallRequest]) -> Result<u64, KernelError>`（`crates/kernel/src/turn.rs:752`）。
- Produces:
  ```rust
  pub(super) struct TurnMemory {
      pub title: String,
      pub did: String,
      pub conclusion: String,
      pub rejected: String,
      pub open: String,
      pub clues: Vec<String>,
  }
  /// 返回 (干净正文, 解析结果, 是否降级)
  pub(super) fn split_memory_block(text: &str) -> (String, Option<TurnMemory>, bool);
  ```
  以及 `Kernel::take_turn_memory(&mut self) -> Option<TurnMemory>`。

**解析规则（写进函数文档）：** 块位于最后一个 `<memory>` 与 `</memory>` 之间；每行 `键: 值`，键取 `title/did/conclusion/rejected/open/clues`，其余忽略；`clues` 按空白与 `,`、`、` 切词；`title` 为空视为没写。有开标签但一条字段都没解析出来 → 返回 `None` 且 `degraded = true`。

- [ ] **Step 1: 写失败测试**（`turn/tests.rs`，四个用例）

```rust
#[test]
fn memory_block_is_stripped_from_the_reply() {
    let (clean, mem, degraded) = split_memory_block(
        "改好了。\n<memory>\ntitle: 修层叠\ndid: 改 merge.rs\nconclusion: 全绿\n</memory>",
    );
    assert_eq!(clean, "改好了。\n");
    assert!(!degraded);
    let mem = mem.expect("应当解析出摘要");
    assert_eq!(mem.title, "修层叠");
    assert_eq!(mem.did, "改 merge.rs");
}

#[test]
fn the_last_memory_block_wins() {
    let (_, mem, _) = split_memory_block(
        "<memory>\ntitle: 第一个\n</memory>\n正文\n<memory>\ntitle: 第二个\n</memory>",
    );
    assert_eq!(mem.unwrap().title, "第二个");
}

#[test]
fn a_malformed_memory_block_degrades_instead_of_failing() {
    let (clean, mem, degraded) = split_memory_block("正文<memory>\n随便写点什么\n</memory>");
    assert_eq!(clean, "正文");
    assert!(mem.is_none());
    assert!(degraded);
}

#[test]
fn a_memory_block_inside_a_tool_step_is_dropped() {
    // 带工具调用的那一步的 assistant 文本里写了 <memory>：剥掉、丢弃、不产生 L1，
    // 只有"无工具调用的最终回复"里的块才算数
}

#[test]
fn a_reply_without_a_memory_block_is_left_alone() {
    let (clean, mem, degraded) = split_memory_block("就是聊两句");
    assert_eq!(clean, "就是聊两句");
    assert!(mem.is_none() && !degraded);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::memory_block_is_stripped_from_the_reply`
Expected: FAIL（`cannot find function split_memory_block`）

- [ ] **Step 3: 实现 `split_memory_block`**，并在 `record_assistant` 里只对"无工具调用的最终回复"调用它：用干净正文写 `MessageAppended` 事件与 `Ledger` 记账，解析结果存进 `self.turn_memory`（新字段，类型 `Option<(TurnMemory, bool)>`）。`TurnOutcome.final_text` 必须用干净正文。

- [ ] **Step 4: 加一条端到端断言**并跑

```rust
#[test]
fn the_user_never_sees_the_memory_block() {
    // FakeModel 回复带 <memory> 块的文本；跑完一轮后：
    // 1) outcome.final_text 不含 "<memory>"
    // 2) 日志里 message.appended 的 assistant 文本不含 "<memory>"
    // 3) kernel.take_turn_memory() 拿到 title
}
```

Run: `cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn.rs crates/kernel/src/turn/memory_block.rs crates/kernel/src/turn/tests.rs
git commit -m "feat(kernel): 解析并剥掉回复末尾的 memory 摘要块"
```

---

### Task 3: sidecar schema v6 与自动重建

**Files:**
- Modify: `crates/context/src/store.rs`（`SCHEMA_VERSION`、`summary` 建表、`open`、新增两个方法）
- Modify: `crates/kernel/src/context_engine.rs`（`open` 里接住版本不匹配）
- Test: `crates/context/tests/faithfulness.rs`（或在同目录新建 `schema.rs`）

**Interfaces:**
- Consumes: 现有 `Store::open`、`Store::rebuild(&self, log_path)`、`StoreError::SchemaVersion`。
- Produces:
  ```rust
  pub const SCHEMA_VERSION: u32 = 6;

  /// 版本不匹配时清空并重建，而不是拒绝打开。返回 (store, 是否重建过)。
  pub fn open_rebuilding(path: &Path, log: &Path) -> Result<(Self, bool), StoreError>;

  pub struct TurnSummary {
      pub turn: u64,
      pub seq_from: u64,
      pub seq_to: u64,
      pub title: String,
      pub body: String,
      pub clues: Vec<String>,
      pub files: Vec<String>,
      pub commands: Vec<String>,
      pub tests: Vec<String>,
      pub degraded: bool,
  }
  impl Store {
      pub fn insert_turn_summary(&self, s: &TurnSummary) -> Result<String, StoreError>;
      /// 所有与 [seq_from, seq_to] 相交的轮摘要，按 seq 升序。
      pub fn turn_summaries_in(&self, seq_from: u64, seq_to: u64) -> Result<Vec<(TurnSummary, u64)>, StoreError>; // 末位是 heat
      pub fn note_summary_access(&self, id: &str) -> Result<(), StoreError>; // heat += 1, last_access_seq = 当前最大 seq
      pub fn heat_in(&self, seq_from: u64, seq_to: u64) -> Result<u64, StoreError>;
  }
  ```

**`summary` 表新增三列**：`heat INTEGER NOT NULL DEFAULT 0`、`last_access_seq INTEGER`、`turn INTEGER`。因为版本不匹配即重建，不需要 `ALTER TABLE`，直接改建表语句。

- [ ] **Step 1: 写失败测试 `crates/context/tests/schema.rs`**

```rust
#[test]
fn a_version_mismatch_rebuilds_instead_of_losing_the_session() {
    // 建库、写一条 atom、把 meta.schema_version 改成 5；
    // 用 open_rebuilding 打开：返回 rebuilt == true，且 atom 表里仍有同样的内容（从日志重放）
}

#[test]
fn turnover_summaries_round_trip_and_count_heat() {
    // insert_turn_summary 两条（seq 10-20、21-30）；
    // turn_summaries_in(15, 25) 返回两条；heat_in(10, 20) == 0；
    // note_summary_access 两次后 heat_in(10, 20) == 2
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-context --test schema`
Expected: FAIL（`open_rebuilding` 不存在）

- [ ] **Step 3: 实现**：把 `rebuild` 里"清表"的那一段抽成 `fn wipe(&self)` 复用；`open_rebuilding` 先 `open`，遇到 `SchemaVersion` 就 `wipe` + 重新 `init` + `rebuild(log)`；`ContextEngine::open` 改调 `open_rebuilding`，重建过时把 `degraded` 记成 `"sidecar 已按新结构重建"` 并追加 `memory.degraded` 事件。

- [ ] **Step 4: 跑测试与既有上下文测试**

Run: `cargo test -p loong-context && cargo test -p loong-kernel context_engine::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/context/ crates/kernel/src/context_engine.rs
git commit -m "feat(context): sidecar schema v6，版本不匹配自动重建，轮摘要入库"
```

---

### Task 4: 轮末写 L1（程序抽事实 + 骨架兜底）

**Files:**
- Create: `crates/kernel/src/turn/facts.rs`
- Modify: `crates/kernel/src/turn.rs`（`Kernel` 字段 `turn_facts`、`Kernel::run` 末尾）
- Modify: `crates/kernel/src/turn/loop.rs:359` 与未走审批的同一条 `execute` 之后（两处 `self.turn_facts.observe(...)`）
- Modify: `crates/kernel/src/context_engine.rs`（`record_turn_summary`）
- Modify: `crates/schema/protocol.toml` + 重新生成（`memory.turn_summarized`、`memory.degraded`）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 2 的 `Kernel::take_turn_memory()`；Task 3 的 `Store::insert_turn_summary`。
- Produces:
  ```rust
  #[derive(Default, Clone)]
  pub(super) struct TurnFacts {
      pub files: Vec<String>,
      pub commands: Vec<String>,
      pub tests: Vec<String>,
  }
  impl TurnFacts {
      pub(super) fn observe(&mut self, tool: &str, args: &Json, output: &str);
      pub(super) fn clear(&mut self);
  }
  // crates/kernel/src/context_engine.rs
  impl ContextEngine {
      pub fn record_turn_summary(&mut self, s: &loong_context::TurnSummary) -> Option<String>;
  }
  ```

**`observe` 的规则：** 工具名属于 `read_file|edit_file|write_file` → `args["path"]` 进 `files`（去重，上限 12）；`shell` → `args["command"]` 首行进 `commands`（上限 8），命令里出现 `cargo test`/`pytest`/`npm test`/`go test` 时同时进 `tests`，并按输出里有无 `test result: ok`/`FAILED`/`failures:` 记成败。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn a_turn_summary_is_written_with_program_facts() {
    // FakeModel: 第 1 步调 edit_file(path=src/a.rs) 与 shell(cargo test -p loong-x)，
    // 第 2 步回复带 <memory> 块；
    // 断言：sidecar 有一条 level=1 摘要，seq 区间覆盖这两步，
    //       files 含 src/a.rs，tests 含 "cargo test -p loong-x"，degraded == false
}

#[test]
fn a_turn_without_a_memory_block_still_writes_a_skeleton() {
    // 回复里没有 <memory>；断言：仍写了一条 level=1 摘要，degraded == true，
    //       files/tests 仍来自程序，title 是程序生成的短句（含工具名或文件名）
}

#[test]
fn no_summary_is_written_for_a_turn_that_did_nothing() {
    // 纯问答一轮、无工具、无 <memory> 块：不写摘要（避免给对话灌水）
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::a_turn_summary_is_written_with_program_facts`
Expected: FAIL

- [ ] **Step 3: 实现 `TurnFacts`、两处 `observe` 调用、`Kernel::run` 末尾的 `finish_turn_memory`**（turn 号 = 本会话 `Category::History` 里 user 消息计数；`seq_from/seq_to` 取本轮第一条与最后一条事件的 seq）。在 `protocol.toml` 加两个事件并跑 `python3 scripts/gen-schema.py`。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests:: && ./scripts/check.sh`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/ && git commit -m "feat(kernel): 轮末写 L1 摘要，事实字段由程序抽取"
```

---

### Task 5: R1 抬级——用已写好的 L1 顶替逐字历史

**Files:**
- Modify: `crates/kernel/src/turn/compaction.rs`（新增 `lift_old_turns`，复用 `span_of` / `stub_text` / `format_stub`）
- Modify: `crates/kernel/src/context_engine.rs`（`turn_summary_line`）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 3 的 `Store::turn_summaries_in`；现有 `stub_old_exchanges(keep_rounds: usize) -> usize`（`compaction.rs:560` 起）与 `Category::Stub` 存根层。
- Produces:
  ```rust
  // crates/kernel/src/context_engine.rs
  pub fn turn_summary_line(&self, seq_from: u64, seq_to: u64) -> Option<String>;

  // crates/kernel/src/turn/compaction.rs
  /// 把最老的一整轮（一轮 = 一条 user 及其后续）换成它的 L1 摘要行。
  /// 没有 L1 时退回 `stub_text` 的机械摘要。返回是否换了一轮。
  pub(super) fn lift_oldest_turn(&mut self) -> bool;
  ```

**行格式（`format_stub` 之外新增 `format_ridge`，写进函数文档）：**

```
[s118] 2026-12-01 修 config 层叠 — 改 merge.rs/layer.rs，loong-config 全绿；否决 env 覆盖；线索：层叠 优先级；recall s118
```

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn lifting_replaces_one_turn_with_its_own_summary_line() {
    // 3 轮历史 + 每轮一条 L1（tests 里直接 insert_turn_summary）；
    // lift_oldest_turn() 之后：messages 少了一条 user 与其 tool 结果，
    // 第一块 System 文本以 "[s" 开头且含 L1 的 title，且含 "recall s"
}

#[test]
fn lifting_still_works_when_no_summary_exists() {
    // 没有 L1：抬级退回机械摘要，行里仍有 seq 地址，不 panic
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::lifting_replaces_one_turn_with_its_own_summary_line`
Expected: FAIL

- [ ] **Step 3: 实现**：`lift_oldest_turn` 找到最老的一轮边界（第一条非 `System` 的 `User`），取 `span_of`，先用 `engine.turn_summary_line(from, to)`，无则 `stub_text`；然后完全照 `stub_old_exchanges` 的写法 `ledger.forget` + `ledger.add(Category::Stub, "ridge", ...)` + `locate` + `set_clues` + 两处 `splice`。**不要**改动 `stub_old_exchanges` 本身。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn/compaction.rs crates/kernel/src/context_engine.rs crates/kernel/src/turn/tests.rs
git commit -m "feat(kernel): R1 抬级——把最老一轮换成它自己的 L1 摘要行"
```

---

### Task 6: 阶梯与目标水位（R0→R1→R2→R3）

**Files:**
- Modify: `crates/kernel/src/turn/compaction.rs`（`restructure_to_target`，`compact_if_needed` 分叉）
- Modify: `crates/kernel/src/config`（`ContextEngineConfig` 三个新字段，见 Task 10 的最终形状；本任务先用常量默认值 95/10/3 存进结构体）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 5 的 `lift_oldest_turn`；现有 `age_tool_outputs`/`clear_tool_outputs`、`merge_adjacent_stubs`、`ledger.entries()`。
- Produces:
  ```rust
  pub(super) struct RestructureReport {
      pub before: u64,
      pub after: u64,
      pub lifted: usize,
      pub merged: usize,
      pub forgotten: usize,
      pub rung: &'static str, // "target_met" | "exhausted"
  }
  pub(super) fn restructure_to_target(&mut self, target: u64) -> RestructureReport;
  fn restructure_trigger(&self) -> Option<u64>;  // 窗口×95% 与 budget 取小
  fn restructure_target(&self) -> Option<u64>;   // 窗口×10%
  ```

**阶梯（写进文档注释）：** 先做一次 R0（清旧工具输出）；然后循环 `while total > target`：还有超出 `keep_verbatim_turns` 的已完成轮 → R1；否则还有相邻两段存根 → R2；否则还有 `heat == 0` 的存根 → R3；否则 `rung = "exhausted"` 并跳出。**当前未完成的轮不参与**：`lift_oldest_turn` 的边界扫描以"最后一条 user 之后的消息是当前轮"为界。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn one_restructure_takes_ninety_five_percent_down_to_ten() {
    // 造 40 轮、每轮约 3k token 的历史，塞满到估算 > 95% 触发点；
    // 断言 restructure_to_target 之后 estimate_tokens <= target，rung == "target_met"
}

#[test]
fn restructure_never_calls_the_model() {
    // 用计数的 FakeModel：整理前后 call 次数不变，且 restructure_to_target(1) 仍返回 target_met/exhausted
}

#[test]
fn the_turn_in_flight_is_never_lifted() {
    // 当前轮 50k、目标 18k：R1 一次都不发生（lifted == 0），rung == "exhausted"，
    // 且最后一条 user 之后的消息原样保留
}

#[test]
fn the_pinned_layer_is_never_selected() {
    // 系统提示 / 任务卡 / 地图三块在整理后仍在原位、字节不变
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::restructure_never_calls_the_model`
Expected: FAIL

- [ ] **Step 3: 实现**：`compact_if_needed` 改为——引擎开启走 `restructure_to_target(self.restructure_target())` 并追加 `memory.restructured` 事件（`from_percent`、`to_percent`、`rung`、`lifted`/`merged`/`forgotten`）；引擎关闭保持原有 drop 路径。释放为 0 时保留 thrash 守卫，语义改为"报告一次，不重试"。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn/compaction.rs crates/kernel/src/turn/tests.rs
git commit -m "feat(kernel): 整理阶梯 R0-R3 与目标水位，整理过程零模型调用"
```

---

### Task 7: R2 有界合并——一次只并一对

**Files:**
- Modify: `crates/kernel/src/turn/compaction.rs`（`merge_oldest_pair`，`merge_adjacent_stubs` 改为循环调用）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: 现有 `merge_adjacent_stubs`（`compaction.rs:600` 起，含 title 重解析与 `format_stub(..., merged=true)`）。
- Produces:
  ```rust
  /// 只合并最老的一对相邻存根；返回是否合并了一次。
  pub(super) fn merge_oldest_pair(&mut self) -> bool;
  ```

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn merging_takes_one_pair_at_a_time() {
    // 造 4 段相邻存根：merge_oldest_pair() 调一次 → 剩 3 段；
    // 合并出的段 seq 是前两段的并集，行里有 "（并段）" 且只有一个
}

#[test]
fn merging_reuses_the_existing_title_extraction() {
    // 连续合并两次，行标题里不出现四个"（并段）"——沿用现有"合并前从渲染行重解析标题"的写法
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::merging_takes_one_pair_at_a_time`
Expected: FAIL

- [ ] **Step 3: 实现**：把现有 `merge_adjacent_stubs` 的函数体改名为 `merge_oldest_pair`（只处理最老的一对，`while index + 1 < len` 的第一对命中就返回 `true`），再让 `merge_adjacent_stubs(&mut self) -> usize` 变成 `let mut n = 0; while self.merge_oldest_pair() { n += 1 } n` —— 旧调用点（`compact_if_needed`）行为不变。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests:: && cargo test -p loong-kernel --lib`
Expected: PASS（含 `the_foreground_stops_growing_once_stubs_take_over`）

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn/compaction.rs crates/kernel/src/turn/tests.rs
git commit -m "feat(kernel): R2 合并一次只并一对相邻段，粒度逐级退化"
```

---

### Task 8: R3 冷段删除与 `heat` 记账

**Files:**
- Modify: `crates/kernel/src/turn/compaction.rs`（`forget_coldest_ridge`）
- Modify: `crates/kernel/src/turn/recall.rs`（`recall_tool` 里记 `note_summary_access` 与 `memory.recalled`；展开块按 `expand_budget` 截断）
- Modify: `crates/kernel/src/context_engine.rs`（`heat_of`、`expand_budget`）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 3 的 `Store::{heat_in, note_summary_access}`；现有 `recall_tool(&self, args: &Json) -> (bool, String)`、`render_expansion`。
- Produces:
  ```rust
  pub(super) fn forget_coldest_ridge(&mut self) -> bool;   // 删最老的 heat==0 存根
  // context_engine.rs
  pub fn heat_of(&self, seq_from: u64, seq_to: u64) -> u64;
  pub fn expand_budget(&self) -> u64;  // ceiling × 5%
  ```

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn a_hot_ridge_survives_while_a_cold_one_is_forgotten() {
    // 两条同龄存根，左边被 recall 过 3 次（heat=3），右边 heat=0；
    // 循环 forget_coldest_ridge() 直到返回 false：右边消失、左边还在
}

#[test]
fn a_big_recollection_is_truncated_to_the_expand_budget() {
    // recall 取回的内容超过 expand_budget：追加的 tool 结果尾部被截断并带"已被截断"标记
}

#[test]
fn forgetting_records_the_span_it_dropped() {
    // 删除时追加 memory.forgotten，事件里 seq_from/seq_to 与存根区间一致
}

#[test]
fn a_forgotten_span_is_still_reachable_by_recall() {
    // 删掉一段之后 recall seq a-b 仍取回原文（它查 sidecar 与日志，不查存根）
}

#[test]
fn recalling_never_rewrites_what_is_already_there() {
    // 记录 recall 前后 messages[..n] 的渲染字节：完全一致，只有尾部多了一条 tool 结果
}

#[test]
fn an_old_recollection_becomes_a_marker_on_the_next_restructure() {
    // 上一轮的 recall 结果在下次整理时被 R0 换成"已清除"的一行标记，行数不增长
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::a_hot_ridge_survives_while_a_cold_one_is_forgotten`
Expected: FAIL

- [ ] **Step 3: 实现**：`forget_coldest_ridge` 在存根里按 seq 升序找第一条 `heat_of == 0` 的，`ledger.forget` + 两处 `remove`，并 append `memory.forgotten`；`recall_tool` 命中后对每条摘要 `note_summary_access`，append `memory.recalled`，返回文本按 `expand_budget` 截断（`render_recall`/`render_expansion` 各加一个 `budget: u64` 参数）。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn/ && git commit -m "feat(kernel): R3 删冷段保留热段，recall 记账并按预算截断"
```

---

### Task 9: 轮内机械存根的回填

**Files:**
- Modify: `crates/kernel/src/turn/compaction.rs`（`backfill_turn_ridge`）
- Modify: `crates/kernel/src/turn.rs`（`finish_turn_memory` 里调用回填）
- Test: `crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 4 的 `finish_turn_memory`、Task 5 的 `format_ridge`、现有 `Ledger::replace(id, text)` 与 `Kernel::{entry_of, messages, ledger}`。
- Produces:
  ```rust
  /// 把本轮内产生的机械存根换成本轮的真 L1 行。同 id、同位置、行数不变。返回替换了几个。
  pub(super) fn backfill_turn_ridge(&mut self, seq_from: u64, seq_to: u64, line: &str) -> usize;
  ```

**为什么需要它：** 一轮可能在第 30 步就被 R1 抬级，那时还没有 L1。机械存根的 `seq` 地址是对的、可读性是差的。轮末 L1 写出来后，把这条存根原地换成真摘要——位置不变，所以前缀只在一个点上变一次，而不是整理一次、回填又一次。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn the_mechanical_stub_is_replaced_by_the_real_summary_at_turn_end() {
    // 把触发点压到很小，让第 1 步之后就抬级；轮末写 L1 之后：
    // 1) messages.len() 不变
    // 2) 那条 System 文本以 "[s" 开头且含 L1 的 title
    // 3) 它的 ledger entry id 不变（同 id 同位置）
}

#[test]
fn backfill_does_nothing_when_no_stub_was_made() {
    // 一轮没有触发整理：backfill_turn_ridge 返回 0，消息一字不变
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::the_mechanical_stub_is_replaced_by_the_real_summary_at_turn_end`
Expected: FAIL

- [ ] **Step 3: 实现**：遍历 `entry_of` 找 `Category::Stub` 且 `ledger` 记录的 `seq` 区间与 `[seq_from, seq_to]` 相交的条目；对每条 `ledger.replace(id, line)` 与 `messages[index] = ChatMessage::System { text: line }`；`set_clues` 用 L1 的线索。只要最新的一条（同一轮内的多次抬级已经合并过）。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/kernel/src/turn/ && git commit -m "feat(kernel): 轮末用真 L1 回填轮内产生的机械存根"
```

---

### Task 10: 配置与阈值（窗口 95/10，删 `mode`）

**Files:**
- Modify: `crates/config/src/layer.rs`（`RawContextEngine` 删 `mode`，加三个键）
- Modify: `crates/config/src/profile.rs`（`ContextEngineSettings`、`Profile::context_engine`）
- Modify: `crates/kernel/src/context_engine.rs`（`ContextEngineConfig` 新字段与默认值）
- Modify: `crates/cli/src/server.rs:289`（构造处）
- Test: `crates/config/src/profile.rs` 的 `#[cfg(test)]` 段、`crates/kernel/src/turn/tests.rs`

**Interfaces:**
- Consumes: Task 6 的 `restructure_trigger`/`restructure_target`。
- Produces:
  ```rust
  pub struct ContextEngineConfig {
      pub enabled: bool,
      pub restructure_at_percent: u64,      // 默认 95
      pub restructure_target_percent: u64,  // 默认 10
      pub keep_verbatim_turns: u64,         // 默认 3
      // 其余字段不变
  }
  // profile.rs
  pub struct ContextEngineSettings {
      pub episode_events: u64,
      pub l4_max_tokens: u64,
      pub restructure_at_percent: u64,
      pub restructure_target_percent: u64,
      pub keep_verbatim_turns: u64,
  }
  ```

**分层规则：** 三个键都是 `Kind::NarrowOverride`（上层只能更严格：`restructure_at_percent`、`keep_verbatim_turns` 只能调小，`restructure_target_percent` 也只能调小）。`Profile::context_engine()` 在 `enabled == Some(false)` 时返回 `None`，否则总是 `Some`——这就是"永远 on"。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn the_engine_is_on_unless_a_layer_says_otherwise() {
    // 空 profile：context_engine() 是 Some，三个默认值 95/10/3
}

#[test]
fn a_smaller_window_restructures_sooner_and_further() {
    // 同一份历史、两个窗口（200k 与 32k）：触发点与目标都按新窗口算，
    // 32k 下触发点 < 200k 下触发点，且一次整理后 <= 目标
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-config the_engine_is_on_unless_a_layer_says_otherwise`
Expected: FAIL

- [ ] **Step 3: 实现**：改 `input_ceiling` 的调用方——`restructure_trigger()` = `min(窗口-预留, budget_tokens)` 再乘 `restructure_at_percent`；`restructure_target()` = `(窗口-预留) × restructure_target_percent`。`compact_at_percent` 只留给引擎关闭的路径。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-config && cargo test -p loong-kernel turn::tests::`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/ && git commit -m "feat(config): 阈值改窗口 95%/10%，引擎默认开启，删除 mode 键"
```

---

### Task 11: 视图与 CLI——`local memory`，去掉"模式"字样

**Files:**
- Modify: `crates/kernel/src/context_engine.rs`（`MemoryStatus` 删 `mode`/`summarizer`，加 `restructure_at_percent`、`ridge_lines`、`verbatim_turns`）
- Modify: `crates/schema/protocol.toml`（`ContextExplain` 删 `memory_mode`/`memory_summarizer`，加 `memory_ridge_lines`/`memory_verbatim_turns`）+ 重新生成
- Modify: `crates/cli/src/local.rs`（`local_semantic` → `local_memory`）、`crates/cli/src/main.rs`（子命令）、`crates/cli/src/tui`/状态栏
- Test: `crates/kernel/src/turn/tests.rs`、`crates/cli/tests/`（若已有 CLI 快照测试则同步改）

**Interfaces:**
- Consumes: Task 10 的 `ContextEngineSettings`；现有 `ContextEngine::memory_status(&self) -> MemoryStatus`。
- Produces: `MemoryStatus { degraded, layers, worker, restructure_at_percent, ridge_lines, verbatim_turns }`；`loongagent local memory` 只读，无参数时打印水位与各层条数。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn the_context_view_reports_the_water_level_not_a_mode() {
    // explain 里没有 memory_mode 字段；memory_status 有 restructure_at_percent == 95、
    // ridge_lines、verbatim_turns；新会话下 degraded 为空
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-kernel turn::tests::the_context_view_reports_the_water_level_not_a_mode`
Expected: FAIL

- [ ] **Step 3: 实现**：改 `MemoryStatus`、`context_explain` 的填充、`protocol.toml` 与 codegen、CLI 子命令与帮助文本（`local semantic [on|off|模型]` 换成 `local memory`，旧子命令保留一个版本并打印"已改为 local memory"）。

- [ ] **Step 4: 跑测试**

Run: `cargo test -p loong-kernel && cargo test -p loong-cli && ./scripts/check.sh`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add crates/ && git commit -m "feat(cli): local memory 只读视图，去掉模式与摘要模型字段"
```

---

### Task 12: 删除 `record` 模式与独立摘要模型

**Files:**
- Delete: `crates/context/src/summarizer.rs`、`crates/context/tests/semantic.rs`（改写成 `always_on.rs` 或并入既有测试）
- Modify: `crates/context/src/lib.rs`、`crates/context/src/worker.rs`（删模型分支，只留物化与索引）、`crates/context/src/synthesis.rs`（episode 摘要不再调模型，保留确定性物化）
- Modify: `crates/kernel/src/context_engine.rs`（删 `SummarizerChoice`、`with_summarizer`、`summarizer_name`、`memory_mode`）
- Modify: `crates/config/src/layer.rs`（删 `[summarizer]` 段与其键、`model_fast`）、`docs/context/config.md`
- Test: 整个 workspace

**Interfaces:**
- Consumes: Task 10/11 的新配置与视图。
- Produces: 没有 `record`、没有 `Summarizer` trait、没有 Ollama 客户端；`ContextEngineConfig` 不再有 `summarizer` 字段。

- [ ] **Step 1: 先写一条"开关不存在了"的测试**（放在 `crates/config` 与 `crates/cli` 各一条）

```rust
#[test]
fn the_old_mode_and_summarizer_keys_are_rejected_by_name() {
    // 配置里写 [context_engine] mode = "record"：报错信息含 "mode 已删除，语义记忆永远开启"
    // 并且指向 docs/context/config.md
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p loong-config the_old_mode_and_summarizer_keys_are_rejected_by_name`
Expected: FAIL

- [ ] **Step 3: 实施删除**：按 Files 清单逐个删；`crates/context/src/lib.rs` 的 `ContextEngine` 构造函数去掉 `summarizer` 参数；`worker.rs` 只保留 `digest` 与派生物化，模型相关的 `WorkerConfig` 字段一并删除；`synthesis.rs` 里 L2/L3 的模型调用改为"由 L1 机械聚合"（这是本任务最实质的一段，先把 `l2_from_l1` 的测试写在实现前）。

- [ ] **Step 4: 全量验证**

Run: `cargo test --workspace && ./scripts/check.sh`
Expected: PASS

- [ ] **Step 5: 提交**

```bash
git add -A crates/ docs/ && git commit -m "refactor(context): 删除 record 模式与独立摘要模型，语义记忆永远开启"
```

---

### Task 13: 长会话门禁与诚实度收尾

**Files:**
- Create: `crates/kernel/tests/long_session.rs`
- Modify: `docs/context/status.md`、`docs/README.md`（模块地图与测试计数若变动）

**Interfaces:**
- Consumes: 全部前置任务的产物。
- Produces: 一条能反复跑的门禁，证明"无限聊天"不是口号。

- [ ] **Step 1: 写集成测试**

```rust
#[test]
fn sixty_turns_never_thrash_and_never_exceed_ten_percent_after_a_restructure() {
    // 60 轮、每轮约 3k token、窗口 200k、预留 16k：
    // 1) 没有任何 memory.degraded 之外的失败事件，compaction thrash 一次都没有
    // 2) 每次 memory.restructured 之后的第一个请求 estimate_tokens <= target
    // 3) 至少发生一次整理，且整理次数 <= 4
    // 4) recall 能取回第一轮改过的文件名
}
```

- [ ] **Step 2: 跑测试确认当前失败或通过**

Run: `cargo test -p loong-kernel --test long_session`
Expected: PASS（若 FAIL，按失败点回到对应任务，不在本任务里打补丁）

- [ ] **Step 3: 更新状态文档**：`docs/context/status.md` 写清"已实现：三档驻留、R0–R3、L1 轮摘要、heat 删除顺序、自动重建；未实现：跨会话共享、embedding 检索、L2/L3 的模型聚合"。

- [ ] **Step 4: 全量门禁**

Run: `./scripts/check.sh`
Expected: 全绿

- [ ] **Step 5: 提交**

```bash
git add -A && git commit -m "test(kernel): 60 轮长会话门禁，整理后水位与可恢复性"
```

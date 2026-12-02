# Limits and landed pieces — 已落地与仍缺

Language: zh

- **Up:** [README.md](README.md)
- **Authority:** [ADR-0006](../decisions/0006-context-engine.md) · [ADR-0017](../decisions/0017-layered-context.md) · [ADR-0024](../decisions/0024-memory-always-on.md)
- **Code:** `crates/context/src/store.rs`, `crates/context/src/turn_ridge.rs`, `crates/kernel/src/context_engine.rs`
- **Verify:** `cargo test -p loong-context -p loong-kernel` · `./scripts/check.sh`

## 11.1 缺口清单与已落地（2026-12-02 更新）

诚实清单，避免"文档说完成了"被读成"都能用了"。

### 已落地

| 能力 | 落法 | 证据 |
|---|---|---|
| **记忆默认开着，可在策略层关掉** | `[context_engine] enabled` 默认 true；关掉走 ADR-0006 的旧压缩（丢旧对话）。没有"模式"要选，也没有第二个模型要配 | `crates/config/src/tests.rs` · `turn::tests::with_the_engine_off_compaction_still_drops_exchanges` |
| **三档驻留 + R0–R3 抬级** | 原文 / 脊线（一轮一行）/ 合成行；整理从空间的 95% 出发，先清旧工具输出（R0），再抬最老的完成轮（R1），再并相邻脊线（R2），最后按 heat 忘最冷一段（R3），一次压到 10% | `turn::tests::one_restructure_takes_the_context_from_ninety_five_percent_to_ten` |
| **L1 轮摘要在轮末落下** | 会话模型在回复末尾写 `<memory>` 块，内核剥掉它、写进 sidecar 的一行。没写 → 落 `degraded` 的机械行，线索关键词照留 | `crates/context/src/turn_ridge.rs` · `turn::tests::a_mechanical_stub_gains_its_line_once_the_summary_lands` |
| **原文永远可能找回** | 抬级只换文本，`seq` 区间进条目；`recall seq a-b` / `expand` 回到原文。删除顺序按 `heat`（被读过的不先删） | `turn::tests::reading_a_summary_warms_it_and_the_cold_one_goes_first` |
| **L2/L3/L4 由确定性代码派生** | digest 切段 → L2；某模块满 3 条 L2 → L3；L4 每次 `refresh` 从当前 L2 现算。零模型调用，毫秒级 | `crates/context/src/digest.rs` · `synthesis.rs` |
| **sidecar 坏了自动重建** | 结构版本变了就从日志重建，并把"重建过"写进 `memory.degraded`；日志变了（变短/被替换）同样重建 | `Store::open_rebuilding` · `ContextEngine::open` |
| **`memory.*` 事件五类都写** | `memory.turn_summarized` / `restructured` / `forgotten` / `recalled` / `degraded` 都在 `protocol.toml` 里，由内核在对应时刻写 | [pipeline.md](pipeline.md) §9 |
| **TUI 说真话** | F2 面板显示开/关（判据是整理触发百分比，不是"账本里有没有 L4"）、L1–L4 条数与 token、脊线行数、逐字轮数、降级原因 | `crates/tui-app/src/lib.rs` · `the_panel_shows_the_layers_and_the_ladder` |
| **CLI 看水位** | `loongagent local memory` 只读；`loong context status/verify/rebuild` 看库、查引用、重建 | `crates/cli/src/context.rs` |

### 仍缺

| 缺口 | 状态 | 备注 |
|---|---|---|
| **跨会话共享记忆** | 不做 | 记忆属于会话，随会话日志一起删除。ADR-0024 明确把它留在门外 |
| **embedding / 语义检索** | 不做 | `recall` 是关键词 OR + 命中数排序，没有向量。换词查不到只是排序靠后，不会清零（[recall.md](recall.md)） |
| **L2/L3 的模型聚合** | 不做 | L2 从 L1 机械聚合，L3 从 L2 机械合流。想要"L3 一句话说清这个模块的现状"，得等会话模型自己在轮末写进 `<memory>` |
| **Web 面** | 仍缺 | `ContextExplain` 的字段已在协议里，Web 侧暂不渲染 |
| **`episode_events` / `l4_max_tokens` 解析了但没人读** | 仍缺 | 合并进 `ContextEngineSettings`，但切段仍是 `SEGMENT_MIN_EVENTS = 4`、L4 上限仍是常量 `L4_MAX_TOKENS = 400`。一个"接受但无效"的键比一个报错的键更危险，所以单列 |
| **`superseded_by` 从未被写过** | 已知取舍 | 列与读取路径都在，但重叠摘要走的是删除后重派生。ADR-0017 §6 的"旧摘要标 superseded_by"没有兑现；现在靠"轮摘要不可变、抬级不覆盖历史行"避开这个问题 |
| **L3 脏集合 / 上行最小间隔** | 仍缺 | `digest_domains()` 每轮遍历所有 domain 比较内容，L4 每轮从全部 L2 现算（毫秒级，但不是 O(增量)） |
| **状态行没有降级档位** | 仍缺 | `context_explain` 能报 `stub` 分类的 token，但 `ctx 92% ↓stub` 这种文字要动 `crates/tui-app/src/surface.rs` |
| **`context build` / `context explain` 子命令、TUI `/context`** | 仍缺 | 现在只有 `status`/`verify`/`rebuild` 与 F2 面板 |
| **一批草案键没接线** | 已知取舍 | `store` / `episode_gap_secs` / `domain_rollup_episodes` / `recall_limit` / `recall_max_tokens` / `think` / `timeout_ms` / `on_error`：`deny_unknown_fields` 下写入即报错（[config.md](config.md) §11） |

### 确定性派生的实测成本

前台在步边界做的只有 `sync` / `digest_pending` / `digest_domains`。一次 `rebuild` +
`digest` 在 debug 构建下是 **7–10 ms**；24 个任务下 6 次步边界共 **17.2–18.5 ms**。
同一个模型调用若在关键路径上，单次就要 **301 ms** —— 这是 ADR-0024 把模型移出引擎的
理由，也是"记忆永远开着"在成本上成立的理由。

门禁是结构性的，不依赖机器速度：`crates/context` 与 `ContextEngine` 里没有任何
模型客户端，"步边界只派生、不调模型"由类型保证，而不是靠一次测量。

### 两件曾经有过、现在没有的事

- **后台富化线程**（空闲窗口 + 第二个 `Store` + 前台忙闲信号）随 ADR-0024 整条删除：
  它换来的是"只在有空时才工作的记忆"和一个用户得先判断信不信的小模型。
- **双连接写同一个 sidecar 的调参**（5 s `busy_timeout`、`WHERE content = 底稿` 的条件
  写入）也一起没了：现在只有内核一个写者，串行由进程内互斥保证。
  历史细节留在 [rollout.md](rollout.md)，那是记录，不是现状。

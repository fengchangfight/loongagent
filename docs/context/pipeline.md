# 流水线

Language: zh

- **Up:** [README.md](README.md)
- **Authority:** [ADR-0006](../decisions/0006-context-engine.md) · [ADR-0017](../decisions/0017-layered-context.md)
- **Code:** `crates/context/src/digest.rs`, `crates/context/src/synthesis.rs`, `crates/context/src/turn_ridge.rs`
- **Verify:** `cargo test -p loong-context` · `./scripts/check.sh`

## 6. 流水线

### 6.1 统一形状

```
新增事件 → L1 物化 → 索引 → 〔切段〕 → L2 归纳 → 归入模块 → L3 → L4
                                  ↑                 ↑
                            确定性（digest）    确定性（机械聚合）
                                           轮摘要由聊天模型在轮末写进 L1
```

### 6.2 L2 的两段式：digest（确定性）与 synthesis（模型）

- **digest（确定性，永远在）**：把一个区间的记录压成结构化事实清单 —— 改动的文件、
  运行的命令与结果、错误码、状态变化。零模型，纯模板。它已是强索引，也是每轮摘要
  里 `files`/`commands`/`tests` 三个字段的来源。
- **轮摘要（模型写，永远在）**：每轮结束时模型在回复末尾写一段 `<memory>` 块
  （结论、被否决方案、未决问题），内核剥掉它、只存进 sidecar。这是它唯一写摘要的
  时机 —— 此刻上下文最新、质量最高，而且是**顺手写**，不额外调用、不额外延迟。
  它不进上下文：原文就在里面，再放一份就是同一段历史算两次账。
- 两者**共存**于同一条 `summary`（`level = 1`，`producer` 区分），模型那半缺失或写坏时
  digest 仍在，标 `degraded`，轮次照常结束。

**一条 2026-10-14 修正：`rejected` 由程序算，不再问模型。**

实测（7B，同一份 digest）：
- 提示写"哪些方案被放弃了"→ 模型答 `[]`（它不敢判断）；
- 改成"照抄随后验证失败的那次尝试"→ 有时答对（如 `改 src/cache/mod.rs【只清一层缓存】 → 随后验证失败`），
  有时**编造**一个从未失败过的测试（`测试 pool_swap：failed`）。

而"哪次尝试随后验证失败"**本来就是 harness 手里的事实**（新增的 `Edit` 序列：每次写入 + 紧随其后的验证结果）。
让模型去抄一份它已经能读到的清单，只会引入失败模式。因此：
- digest 里新增 `经过（按顺序，含每次尝试后的验证结果）` 与**由程序算出的** `被否决（随后验证失败）：…`；
- 模型只回答 `why` / `open_questions` / `conclusion` —— schema 里**没有** `rejected` 字段。
  **一个模型能填错的字段，迟早会被填错。**

这也顺带修正了一个更早的诊断：我之前说"0.6B/3B 不够好、建议换 7B"，
其中"3B 编造被否决方案"有一部分是**我的输入没有记录尝试序列**逼出来的。
现在工具链修好了，换模型这个结论需要重新测。

**L2 的字段与形态（digest 与 synthesis 合成之后）**：

```jsonc
{
  "id": "ep-00000118-00000143",  "level": 2,   "scope": "episode:ep-00000118-00000143",
  "title": "修复 config 层叠失效",                 // 程序（取自首个 user 消息），模型不改标题
  "status": "done",                                 // 程序：测试通过 + 有 commit
  "touched_files": ["src/config/merge.rs"],         // 程序：L1 实体
  "commands": ["cargo test layer_merge"],           // 程序
  "tests": [{"name":"layer_merge","result":"failed→ok"}],  // 程序（保留"先失败后通过"）
  "rejected": ["改 src/config/merge.rs（深拷贝后再合并）"],  // ★程序：由 Edit 序列算出
  "open_questions": [],                             // ★模型
  "why": ["层叠顺序不能依赖调用序"],                 // ★模型
  "conclusion": "改为按层号排序后合并，测试通过",     // ★模型
  "citations": [[118,143]],                         // 程序：子层区间
  "producer": "digest+model:qwen2.5:7b-instruct"    // 逐字段来源可查
}
```

**关于上面这张图与实现的差别**（2026-10-14，2026-12-02 按 ADR-0024 更新）：

- **没有单独的 `degraded` 字段。** 实际存储只有 `producer`：模型失败时它写成
  `digest+model:<name> (failed: <reason>)`，而 `ContextExplain.memory_degraded` 与
  `Store::degraded_synthesis()` 从这串文字把"N 段退回 digest"读出来。字段少一个，
  "这条摘要被模型碰过没有、碰成功了没有"就只有一处真相。
- **`title` 不由模型改写**；digest 与轮摘要的字段归属见 [principles.md](principles.md) §4.4。
  `producer` 记的是这一行的来源：`chat`（会话自己的模型在轮末写了记忆块）或
  `skeleton`（模型没写，内核退到机械行）。没有第二个模型名可写 —— 引擎不调模型
  （ADR-0024）。`why`/`open_questions`/`conclusion` 三个 `★模型` 字段现在由会话模型
  在 `<memory>` 块里给出，L2 只是把它们从 L1 的轮摘要机械地聚合上来。

**`tests` 保留"失败→通过"这个转变**，而不是只留最终结论 —— 因为"先失败后通过"正是
"这个修复是被验证过的"的唯一证据。

**本机实测（历史记录：曾想用一个小模型在后台做 synthesis）**：
- 直接把**原始事件清单**丢给 `qwen3:0.6b`：它会整段复述到 `rejected[]` 里，并且把
  `status` 猜成 `done`/`open` 乱来 —— **完全不可用**。
- 把输入改成**已归纳的事实句**（"做法一：先深拷贝再合并 → 测试仍然失败，已放弃"），
  只问它"哪个做法被否决了、为什么"：`qwen3:0.6b` 一次就答对了
  （`rejected":["做法一：先深拷贝再合并"]`，理由"测试仍然失败，已放弃"，35 token）。
- 结论：**0.6B 不是不能用，是不能让它做"从原始记录里找结构"这件事** —— 这正是
  digest 该干的活。**给模型的输入质量比模型大小更决定成败**，这也是 [principles.md](principles.md) §4.4 的机制价值。
- 这条实测最终没有变成产品：ADR-0024 让会话自己的模型顺手写，后台小模型整条删除。
  留下它是因为"原始记录喂小模型会失败"这个结论仍然成立，而它正是 digest 存在的理由。

### 6.3 切段（episode 边界，确定性）

候选边界：①一条新 user 消息且上一段已有终局结论 ②任务终态事件
（测试全绿 / commit / turn 结束且无 pending）③积压事件数达阈值 ④时间间隔超过阈值。

**实现状态（2026-10-14）**：切段只有两条判据落地（`crates/context/src/digest.rs` 的
`segment()`）：新 user 消息且上一段已有 `SEGMENT_MIN_EVENTS = 4` 条事件，或距上一段
起点超过 `SEGMENT_GAP_MS = 10 min`。②④的"阈值进配置"**没有落地** ——
`[context_engine] episode_events` 虽被解析，但还没有被任何一段代码读取（[status.md](status.md) §11.1）。
可重放这一条有测试保证（同输入必得同边界）。

### 6.4 上行触发

**实现状态（2026-10-14）**：

- **L3**：某模块的 L2 数达到 `DOMAIN_ROLLUP_EPISODES = 3`（**不是草案里的 8**，
  见 `crates/context/src/synthesis.rs`）时派生该模块的 L3；内容未变则不写库。
- **L4**：`Store::global_map()` 每次**从当前全部 L2 现算**（不落库、不做增量判脏）。
  这比"任一 L3 变化才重算"更简单，也总是反映此刻；代价是每次 `refresh()` 都要扫一遍
  L2 摘要——实测在 4 000 条量级仍是毫秒级（[rollout.md](rollout.md) §14 未决项 4）。
- "最小重算间隔 / 必须重算"两类条件与"脏集合按实体归模块"**尚未实现**：当前
  `digest_domains()` 遍历所有 domain 判断内容是否变化，没有显式脏集合。

### 6.5 走一遍（同一个 bug 的三次压缩）

假设一个 20 步的会话：用户报"配置层叠失效"→ 读 6 个文件 → 试方案 A → 测试失败 →
改方案 B → 测试通过 → commit。

| 层 | 产物（示意） | 谁生成 | 体积 |
|---|---|---|---|
| Raw | 60 条事件（含 6 次 `read_file` 的完整输出、2 次 `cargo test` 全文） | — | ≈28k token |
| L1 | 60 条 `atom`（`tool=read_file path=…`、`test:layer_merge FAILED/ok`、`commit:…`） | 确定性 | ≈9k token |
| L2 | `episode:配置层叠失效` — 结论：深拷贝导致的层叠丢失，方案 B 修复<br>`rejected[]`：方案 A（只改 merge 顺序）— 原因：测试仍失败<br>`status: done`，`citations: [[118,143]]` | digest 确定性 | ≈120 token |
| L3 | `domain:src/config` — 8 条 episode 的合流；本次新增"合并顺序不可依赖调用序"这条不变量 | 机械聚合 | ≈400 token |
| L4 | 全局地图新增/更新一行：`src/config` — 分层解析已稳定；不变量 3 条；最近变更：深拷贝修复 | 机械现算 | 全局 ≈380 token |

三次压缩之后：前台从 28k + 全局地图，降到"工作集 + 380 token"。
而"方案 A 为什么被否决"仍然一步可达：`recall(query="层叠失效")` → L2 摘要（120 token，
已含 `rejected[]`）→ 需要时 `expand` → 事件 118–143 的原文摘录。

**这个例子同时说明为什么 digest 也必须存在**：模型那一轮没写记忆块时（漏写、
被截断、工具轮里写错位置），L2 退化成"改了哪些文件、跑了什么、结果如何"的事实
清单 —— 它给不出"为什么"，但它仍然把 28k 压到几百 token，并且每一条都还能回到
原文。这不是一个模式，是同一套记忆在模型缺席时的样子：没有理解，但检索完整。

### 6.6 内核侧的把手（kernel-side handle）

`crates/kernel/src/context_engine.rs` 是内核这一侧的把手；`crates/context` 不知道
会话生命周期。它只做三件事：开 sidecar、在步边界做确定性派生、在轮末把这一轮的
摘要放到脊线上。

**"开"改变什么。** 前台在每次模型调用前带上 L4 全局地图；整理走抬级阶梯
（[flows/context-compaction.md](../design/flows/context-compaction.md) §2），不丢原文。
关掉只有一条路：企业策略把 `enabled` 设成 false，此时回到 ADR-0006 的旧行为。
默认是开 —— 记忆不是用户要选的模式（ADR-0024）。

**引擎不再调模型。** 原先有一条后台路径（worker 线程 + 空闲窗口 + Ollama 上另一个
小模型）写 L2 synthesis。它带来三样东西：一条只在有空闲时才工作的记忆、一个用户必须先
判断"信不信"的模型选择、以及一份和前台压缩决策互不相认的摘要。ADR-0024 把它整条删掉：
摘要由聊天用的同一个模型在轮末顺手写，引擎只做确定性的 `sync` / `digest_pending` /
`digest_domains` / `seat_map`，全部在关键路径上，全部零调用。

**因此没有 worker，也没有第二个连接。** 曾经为"前台永不等待模型"设计的双 `Store` +
`Arc<Mutex<>>` 权衡、前台忙闲信号、空闲窗口粒度，都随模型调用一起消失。剩下的
`ContextEngine` 只持有打开的 sidecar 和配置。

**归谁。** 引擎属于 `Kernel`，因此属于会话：`Kernel::build` 打开它，`session.new` 换掉
整个 kernel。它不属于 server 或 CLI —— 两者都走同一个工厂
（`crates/cli/src/server.rs` 的 `build_kernel`），放在任一表层另一边就会忘记打开。

---

## 9. 事件种类

摘要与整理都必须是**可见事件**，否则 ADR-0006 的"没有隐藏的注入"就破了。
（`crates/schema/protocol.toml` → `scripts/gen-schema.py` 生成。）

> **实现状态（2026-12-02）：`memory.*` 事件随 ADR-0024 一起落地 —— `memory.turn_summarized`、
> `memory.restructured`、`memory.forgotten`、`memory.recalled`、`memory.degraded`，五类都在
> `crates/schema/protocol.toml` 里，由内核在对应时刻写。**
> 更早那版计划里的 `memory.summary.updated` / `memory.superseded` / `memory.worker.state`
> 不再实现：轮摘要取代了"摘要会被更新"，抬级从不覆盖历史行所以没有"被取代"，
> worker 已经不存在。
> `materialize.rs` 仍然认得 `memory.summary.updated` / `memory.superseded` 两个旧 kind
> （万一读到旧日志，按可检索事件物化），那只是向后兼容的读取路径，没有人在写它们。

| 事件 | 字段（要点） | 为什么必须是事件 |
|---|---|---|
| `memory.turn_summarized` | `id`, `seq_from`, `seq_to`, `tokens`, `degraded` | 这一轮的摘要存在，而且指向这个区间；`degraded` 说明模型那半缺失 |
| `memory.restructured` | `from_percent`, `to_percent`, `rung`, `lifted`, `merged`, `forgotten` | 上下文为什么突然变小了、走了哪几格、有没有走到头 |
| `memory.forgotten` | `id`, `seq_from`, `seq_to`, `reason` | 一段摘要从上下文消失是**历史事实**，不能静默（[principles.md](principles.md) §4.1）|
| `memory.recalled` | `id`, `heat` | 哪段记忆被用过、几次；`heat` 决定删谁 |
| `memory.degraded` | `reason` | 模型没写摘要 / 整理走到头 / sidecar 重建过，都必须说出来 |

约定：这几类都 `ignorable = false`（核心事件）—— 一个读不懂摘要事件的读者，
不该假装自己理解了这次会话的上下文是怎么被组织的。摘要**正文**不进事件，
只进 `summary` 表：日志是真相，但真相是"摘要存在且指向这些区间"，不是摘要文本
（全文进日志会让日志体积翻倍，而它对重建没有增量价值）。

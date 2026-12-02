# 配置与模型行为

Language: zh

- **Up:** [README.md](README.md)
- **Authority:** [ADR-0006](../decisions/0006-context-engine.md) · [ADR-0017](../decisions/0017-layered-context.md) · [ADR-0008](../decisions/0008-configuration-layering.md)
- **Code:** `crates/config/src/layer.rs`, `crates/tui-app/src/mention.rs`, `crates/kernel/src/turn.rs`
- **Verify:** `cargo test -p loong-config -p loong-context -p loong-kernel` · `./scripts/check.sh`

## 11. 配置（已接线部分 + 仍在草案部分）

**没有摘要模型可配了。** ADR-0024 删掉了独立的摘要后端（Ollama 小模型、`[summarizer]`
整段、`mode` 键）：摘要由聊天用的同一个模型在轮末顺手写，因此不需要第二个模型、
不需要第二个端点、也不需要用户先判断"信不信本地小模型"。曾经为此写的那些坑
（`/v1` 忽略 `think:false`、`num_predict` 截断、0.6B 只会复述）随之失效 ——
它们还是好记录，但已不属于配置面。

**真正被解析的键**（`crates/config/src/layer.rs`）：只有下面这些。`RawContextEngine`
是 `deny_unknown_fields`，所以写了未列出的键会**报错**，不会被静默忽略 ——
旧的 `mode = "record"` 或 `[summarizer]` 段照抄进来会直接启动失败，报错信息指向本节。

```toml
[context_engine]
enabled = true                    # narrow-only。唯一开关；false = 整个引擎不打开
restructure_at_percent = 95       # narrow-only，取最小。窗口的 95% 触发整理
restructure_target_percent = 10   # narrow-only，取最小。整理一次要打到窗口的 10% 以下
keep_verbatim_turns = 3           # narrow-only，取最小。抬级后逐字保留几轮（当前轮不计）
episode_events = 32               # ← 被解析，但**当前无人读取**（切段仍用常量，§6.3）
l4_max_tokens = 400               # ← 被解析，但**当前无人读取**（L4 上限仍是常量，§7.1）
```

三个百分比/轮数都是 ADR-0008 的 narrow-only 键，**取最小值**：企业层可以更早触发、
压得更狠、保留更少逐字历史（省钱、减少外发），用户层不能放宽。

**缺省即开**：没有任何一层说过 `context_engine.enabled`，引擎就是开的。写成 `false`
只有一个含义 —— 这个部署不允许把对话送进任何摘要流程（ADR-0008 的合规手段）。

**仍要显式设 `budget_tokens` 时才生效**：它是企业的绝对上限，只收紧触发点，不替代
窗口的 95%。不设时窗口自己决定。

CLI/TUI 面：

```
loongagent local memory            # 已实现：只读。水位、各层条数、摘要脊行数、是否降级
loongagent local semantic …        # 已删除：报错并指向 local memory
loong context status               # 已实现：水位、实体、各层条数、producer 分布
loong context verify               # 已实现：引用完整性校验（§4.1）
loong context rebuild              # 已实现：丢弃并重建派生库
F2 面板                            # 已实现：账本分类 + 记忆状态（见 §11.1）
```

`local memory` 不接受参数：没有"打开/关闭"，也没有模型可选。它读的是
`ContextEngine::memory_status()`，与 F2 面板同一个来源。

`ContextExplain` 的字段（**2026-12-02 改**）：删掉 `memory_mode` 与 `memory_summarizer`
（"模式"这个词已经没有指称对象），保留 `memory_degraded`（降级原因，空=健康）、
`memory_layers[]`（L1–L4 的条数与 token；L4 是"有地图=1 / 还没有=0"），新增
`memory_ridge_lines`（摘要脊行数）与 `memory_verbatim_turns`（逐字层轮数）。
`memory_worker` 随 worker 一起删除。TUI 在 F2 面板渲染它们，并在降级时于状态栏常驻
`mem ⚠ degraded`。前台"为什么这句话在这里"的能力保持。

`rebuild` / `verify` 仍在，因为它们兑现的是"不丢原文"，不是可选装饰：sidecar 结构一变
（版本不匹配）就自动重建，而不是让会话失忆 —— 一次 O(日志) 的代价换回记忆，
并写 `memory.degraded` 说明重建过。

---

## 11.0 TUI：`@` 文件引用（2026-10-14）

输入框里打 `@` 会列出工作区文件，`↑/↓`（或 `Tab`/`Shift-Tab`）选择，`enter` 插入，
`esc` 取消。它插入的是**路径文本**（`@src/main.rs`），**不读文件内容**。

两条理由，第二条是决定性的：

1. 模型本来就有 `read_file` 工具，路径正是它需要的；贴内容会把它能自己取、能改、
   能引用的东西复制进对话。
2. **上下文是这套设计里最稀缺的资源**。一个自动附带文件内容的补全，会花掉用户
   从未选择花的 token，而且账本里说不出它们去了哪。**路径是引用，内容是预算决策。**

至于 *agent* 是否应该把 `@path` 也展开成一次读取 —— 那是内核的问题，不是键位的问题，
本模块不作决定。

实现要点（`crates/tui-app/src/mention.rs`）：

- 文件清单来自 `git ls-files --cached --others --exclude-standard`，所以 `target/`、
  `node_modules/` 以及项目自己 ignore 的东西**天然不会出现**；没有 git 时退化为有界遍历。
  索引**只读一次**：每次按键都遍历目录会让打字本身变慢。
- 排序按**匹配位置**（basename 前缀 > basename 出现 > 路径出现 > 子序列），
  不是模糊打分：`main` 要能把 `src/main.rs` 排在 `src/vendor/main_helper.rs` 前面，
  这个判断够了；没人能预测的打分函数比可预测的更糟。
- picker 是**从文本推导出来的**，没有独立的开关；`esc` 用一个"已忽略"标记覆盖它，
  否则下一次按键会把它推导回来（**这是测试抓到的真 bug**）。
- 键位**排在所有 Escape/方向键分支之前** —— 否则 catch-all 的 `Esc`（退出程序）
  会把它吞掉（**这也是测试抓到的真 bug**）。

---

## 11.2 模型不写文件、只在聊天里贴代码（2026-10-14 修）


**症状**：用本地模型让它写一个单页 HTML 游戏，它把整个文件贴在回复里、让你自己保存；
有时又说"我会创建 typing.html"却什么都没做。写诗到 txt 反而成功率高。

**根因（有证据，不是猜的）**：

1. **从你自己的会话日志里确认**：`~/.loongagent/projects/…/77bahbba.jsonl` —— 6 条
   assistant 消息、**0 次 tool.call**。回复里明确写着「请按照以下步骤操作：1. 打开文本
   编辑器 2. 复制粘贴 3. 保存为 typing.html」，后来又写「请允许我进行操作：```
   write_file typing.html - …```」——**它把工具调用当散文写了出来**。
2. **我们的系统提示里从来没有提过"用工具改文件"**。它只说了 `skill` 工具怎么用，
   连工具名字都没列。小模型是按提示里怎么写的工作方式去做的；一个从不提工具的提示，
   得到的就是散文而不是动作。
3. **测试 Ollama 的 `/v1` 证明它有能力**：三个模型在部分请求里都正确发出了
   `tool_calls: write_file`，参数也对。所以这不是"模型不支持工具调用"，
   而是**不稳定**。
4. **为什么短内容成功率高**：写诗/txt 的目标内容短，工具参数的 JSON 短，模型更容易
   一次性写对；单页游戏是长文件，工具参数很长，模型更容易退回"贴出来"。

**修法（两层）**：

- **把工作方式写进系统提示**（`seat_system_prompt`）：列出工具名，并明确禁止
  "把文件内容贴进回复让人自己保存"，要求"声称创建了文件就必须是真的"。
- **一轮纠偏**（`run` 里）：如果这一轮**没有调用过任何工具**、回复又像"贴了整个文件"
  （带文件名或语言的代码块、或散文形式的 `write_file …`），就插入一条指令让它
  **真的调用 `write_file`** 再试一次；**只纠偏一次**，第二次仍贴就直接接受并让用户
  看到结果 —— 一个和模型无限争论的 harness 比一个让用户看见它拒绝的更糟。
  这条纠偏**不写进事件日志当作用户消息**：那是 harness 在纠偏，不是用户说的话。

**我没有证明的**：系统提示改动的效果。做了一次 A/B（各 1 次采样）：7B 前后都调用工具、
3B 从"不调用"变成"调用"、0.6B 从"调用"变成"不调用"。**单次采样说明不了任何事**，
要下结论得跑多次。真正确定的是机制和上面两层修复。

**第二个形状：把工具调用**打印**成文本（2026-10-14 补）**

修完"贴文件"之后又实测到同一失败的另一副面孔。日志
`…/customcodingagentbench/47x75pvh.jsonl` seq 76–78：同一个任务，上一轮用
`qwen3.7-flash` 走的是正常路径（`read_file` → `write_file` → 落盘 2364 字节）；
换成 `qwen2.5:7b-instruct` 后，它把调用写进了 **`content`**：

```
portun
{"name": "write_file", "arguments": {"content":"# 《2026年Q3…》报告摘要…", "path":"…/markdown.md"}}
</tool_call>
```

于是**一条 `tool.call` 事件都没有**，turn 正常结束、回复读起来像成功了，工作区却
没变。三点值得记：

1. **它不是"贴文件"**：旧检测器只认带语言/文件名的代码块和 `write_file …` 散文，
   这条内容两者都不匹配，所以**没有触发纠偏** —— 机制在，形状没想到。
2. **内容甚至从词中间开始（`portun`，是 `Counterpoint` 的尾巴）**。那是 provider
   返回的 `content` 本身如此（我们的 SSE 读取按整行缓冲，且 chunked 截断的修复已在
   `loong-http` 里，见 `BodyReader` 的注释）。**所以检测不能"从头解析 JSON"，只能扫描**：
   文本可能两头都被切掉。
3. **同一个模型并不是不会调用**：本机对 Ollama `/v1` 的三次短上下文采样都是干净的
   `tool_calls` delta、`content` 为空。这是 §11.2 开头那条结论的又一例 —— **不稳定**。

**原始样本（真实抓取，`--debug-model`）** —— 差别就在通道，不在措辞：

```jsonc
// ✅ deepseek-flash：调用走 tool_calls 字段（服务端也这么认为）
{"finish_reason": "tool_calls",
 "content": "report.txt has one finding. Writing the summary.",
 "tool_calls": [{"name": "write_file",
                 "arguments": {"path": "out.md", "content": "# report.txt 总结…"}}]}

// ✅ qwen2.5:7b-instruct（短上下文，同一个模型）：同样走 tool_calls
{"finish_reason": "tool_calls",
 "content": "I'll start by checking the workspace…",
 "tool_calls": [{"name": "shell", "arguments": {"command": "ls -la"}}]}

// ❌ qwen2.5:7b-instruct（长历史复现）：调用被"打印"进 content，tool_calls 为空
{"finish_reason": "stop",
 "content": "ington\n{\"name\": \"write_file\", \"arguments\": {\"path\": \"markdown.md\", \"content\": \"…\"}}",
 "tool_calls": []}

// ❌ 同一模型的另一种退化：直接声称做完，连打印的调用都没有
{"finish_reason": "stop",
 "content": "…最新报告总结已写入 `markdown.md`，内容如下：…",
 "tool_calls": []}
```

判据是 `finish_reason`：`tool_calls` = 服务端认为这是调用；`stop` + content 里出现 JSON =
模型把调用打印成了文本。**注意两个 ✅ 与两个 ❌ 用的是同一个 harness、同一个请求形状** ——
harness 没变，变的是模型在压力下的输出通道。长历史复现时连"词中间开始"（`ington`，
`Counterpoint` 的尾巴）都一模一样地重现了，所以那不是 SSE 读串了。

**补的修法**（同样只纠偏一次）：
- `leaked_tool_call()`：窄匹配 `"name"` + `"arguments"` 且名字是已知工具，或显式的
  `<tool_call>` 标记；**在文本任意位置扫描**，不要求它是合法 JSON、也不要求从头开始。
  它返回工具名，纠偏就说"你把 `write_file` 调用写成了文本…现在真的发出这个调用"，
  而不是不管模型想调什么都让它 `write_file`。
- **守卫按工具、不按轮次**：旧守卫是"这一轮调用过任何工具就不纠偏"。读取文件算调用过，
  但**不是**模型随后打印的那个工具 —— 那种情况下文件一样不会写。现在记录本轮真正跑过
  的工具名：打印的调用若指向**没跑过**的工具就纠偏；若指向跑过的（模型事后复述调用），
  就不纠偏，避免重复写一遍。
- 系统提示相应加一句：不要输出 `<tool_call>` 标签或 `{"name": …}` 形式的 JSON 文本。

测试：`a_printed_tool_call_is_recognised_and_prose_is_not`（含"讨论工具"的负例）、
`a_model_that_prints_a_tool_call_gets_one_chance_to_emit_it`（用日志里的原文形状）、
`a_read_then_printed_write_is_still_corrected`、`printing_a_call_for_a_tool_that_already_ran_is_not_corrected`。
去掉 `leaked_tool_call` 即可看到第二个测试失败 —— 纠偏不是摆设。

**怎么自查"模型到底发了什么"**：`--debug-model`（或 `LOONGAGENT_DEBUG_MODEL=<文件>`）
把每次交互按行写成 JSON 到 `<session>.models.jsonl`，字段有 `finish_reason`、完整
`content`、解析出的 `tool_calls`、用量，以及产生它的 request。判据是 `finish_reason`：
`tool_calls` = 服务端认为这是调用；`stop` + content 里是 JSON = 模型把调用打印成了文本。
它**不进事件日志** —— 日志是记录（ADR-0003），原始 provider 体是诊断数据。这是本节两个
失败形状与"模型能力"之间的区别第一次可以**直接看**，而不是靠猜。

---

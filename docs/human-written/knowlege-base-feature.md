# Lightweight Personal Knowledge Base — Implementation Brief

## 1. Goal

在现有 Rust Coding Agent 中集成一个独立的 **Knowledge Mode**。

它是一个轻量级个人知识库，主要管理 Markdown 文件，支持：

- 自动发现和索引 Markdown 文件的新增、修改和删除。
- 快速检索个人知识库中的内容。
- 支持自然语言提问和多轮对话。
- 回答提供可靠的引用，可以追溯到原始文件和具体内容。
- 提供简单的 Web UI，支持多个独立的聊天 Session。

不需要构建一个完整的 Obsidian，也不需要做成通用企业级知识管理系统。

## 2. Core Principles

### Principle 1: Markdown is the Source of Truth

- 原始 Markdown 文件始终是唯一可信的数据源。
- 索引、缓存和其他结构化数据都是可重新生成的。
- 不修改用户的原始知识文件。
- 尽可能保留 Markdown 中的链接、图片引用和文档结构。

### Principle 2: Lightweight, No Local AI Inference

**不要在本地运行 Embedding Model 或其他 AI 模型。**

原因是个人知识库不值得长期消耗本地 CPU/GPU 资源。

采用以下方式实现检索：

- 本地全文检索（Lexical Search）。
- 利用现有 Remote LLM Provider，按需扩展用户查询中的关键词和相关技术术语。
- 利用文档标题、标签、术语别名和文档链接改善检索。
- 结合不同检索结果进行排序和融合。

不引入独立 Vector Database，也不依赖本地向量模型。

需要明确：这是一种低资源的语义感知检索方案，不要求实现真正的向量语义相似度搜索。

### Principle 3: Incremental and Event-driven

- 文件变化时自动触发索引更新。
- 只处理发生变化的文件，不要每次重新扫描和索引全部知识库。
- 文件删除时同步清理对应索引。
- 系统启动时能够检查并修复索引与实际文件之间的不一致。

索引更新应该尽可能快，并且不应该阻塞正常的 Coding Agent 工作。

### Principle 4: Retrieval and Answer Generation Are Separate

将知识检索和最终回答分成两个逻辑阶段：

1. Retrieval：负责从知识库中找到最相关的原始内容。
2. Answer Generation：将检索结果交给现有 LLM Provider，生成回答。

不要把整个知识库直接塞进 Prompt。

每轮提问都应该根据当前问题重新检索，而不是无限累积之前轮次的检索结果。

### Principle 5: Trustworthy Citations

这是非常重要的要求。

- 回答中的引用必须来自真实检索结果。
- 每条引用都应该能够定位到原始 Markdown 文件。
- 尽可能提供 Heading、行号或具体内容片段。
- 不允许模型自行编造文件路径、引用或来源。
- 用户应该能够从回答直接跳转到原始资料。

### Principle 6: Reuse Existing Infrastructure

这是对现有 Coding Agent 的功能扩展，不是重新开发一个 Agent。

- 复用现有 LLM Provider。
- 复用现有配置、Session 和基础设施（如果合适）。
- Knowledge Mode 与现有 Coding Mode 保持逻辑隔离。
- 尽量减少对现有核心架构的修改。
- 不要为了这个功能引入不必要的复杂度。

## 3. Overall Workflow

### A. Knowledge Indexing

```text
Markdown Directory
       |
       v
File Watcher
       |
       v
Detect Added / Modified / Deleted Files
       |
       v
Parse Markdown
       |
       v
Extract Text, Headings, Links, Metadata
       |
       v
Split into Searchable Chunks
       |
       v
Update Local Search Index
```

索引应当增量更新，并支持启动时的一致性检查。

### B. Knowledge Retrieval

```text
User Question
       |
       v
Query Understanding / Expansion
       |
       v
Lexical Search + Concept Search
       |
       v
Combine and Rank Results
       |
       v
Retrieve Relevant Content
       |
       v
Return Sources and References
```

Query Expansion 可以调用现有 Remote LLM Provider，但必须支持超时、失败回退，不能让检索完全依赖远程模型。

### C. Knowledge QA

```text
User Question
       |
       v
Knowledge Retrieval
       |
       v
Relevant Chunks + Source Metadata
       |
       v
LLM Answer Generation
       |
       v
Citation Validation
       |
       v
Answer + Clickable Citations
```

多轮对话需要保留 Session 历史，但每轮仍然应该根据当前问题动态检索知识库。

### D. User Interface

提供一个简单的 Web UI：

- 多个独立 Chat Sessions。
- 支持多轮知识问答。
- 展示回答和引用来源。
- 点击引用可以查看原始 Markdown 内容。
- 不需要复杂的知识图谱、笔记编辑器或可视化管理功能。

## 4. Implementation Workflow

建议按照以下顺序实施：

1. **Inspect Existing Project**：先理解现有 Rust Agent 的架构、Provider、Session 和配置机制。
2. **Build Indexing**：实现 Markdown 文件扫描、解析、增量索引和删除同步。
3. **Build Retrieval**：实现本地全文检索、Query Expansion、结果排序和引用定位。
4. **Build Knowledge QA**：将检索结果接入现有 LLM Provider，实现多轮问答和可靠引用。
5. **Build Web UI**：最后实现简单的多 Session 聊天界面。
6. **Evaluate and Improve**：使用真实个人知识库测试检索质量、响应速度和引用准确性。

每个阶段都应该有独立、可验证的结果，不要一次性开发全部功能。

## 5. Non-goals

明确不做：

- 本地 Embedding Model。
- 本地 LLM Inference。
- GPU 推理任务。
- 独立 Vector Database。
- 企业级分布式架构。
- 复杂知识图谱。
- 完整的 Obsidian 替代品。
- 复杂的 Multi-Agent Orchestration。

## 6. Final Acceptance Criteria

最终系统应该满足：

1. 指定一个 Markdown 文件夹，就能自动建立知识索引。
2. 新增、修改、删除文件后，索引能够自动增量同步。
3. 用户可以用自然语言搜索知识库，而不仅仅是精确关键词匹配。
4. 不运行任何本地 AI 模型。
5. 可以通过现有 Remote LLM Provider 对检索结果进行问答。
6. 支持多个独立聊天 Session 和多轮对话。
7. 回答中的引用真实、准确，并且能够定位到原始 Markdown。
8. 整个系统保持轻量，能够作为现有 Rust Coding Agent 的独立 Knowledge Mode 运行。

**Implementation Instruction:** Treat this document as the product requirements and architectural principles, not a rigid technical design. Inspect the existing codebase first. Make reasonable engineering decisions independently, prefer the simplest maintainable solution, and explain significant architectural choices before introducing unnecessary complexity.
# MCP 工具版本化策略（MCP Versioning）

本文定义 `strandcut mcp` 工具面的兼容承诺与变更流程，
与 [docs/mcp.md](mcp.md) 的现状描述配套：mcp.md 写
「现在是什么样」，本文写「将来怎么改才不破坏客户端」。
应用版本策略见 [docs/release.md](release.md)。

现状基线（2026-12-28）：31 个工具（同日批次2 新增 4 个 marker 工具，现 35 个）（`<领域>_<动词>` 命名），
双时代协议——现代 2026-07-28（无握手、`_meta` 元数据、
`server/discover`）+ 旧版握手（2025-11-25 / 2025-06-18 /
2025-03-26 / 2024-11-05），自写薄协议层
（[ADR-0004](adr/0004-mcp-thin-protocol-layer.md)）。

## 兼容承诺

### 工具名稳定

- 已发布的工具名**不改名、不删除**。功能演进优先在原工具
  上扩展；确需替代时新增工具、旧工具保留并在 `description`
  中标注 deprecated，至少保留到下一个 major（1.0 前为
  下一个 minor）并在发布说明中声明移除计划后才可移除。
- 0.x 阶段允许在 minor 中做破坏性工具变更（与 release.md
  的 0.x 规则一致），但必须走下文流程并显式声明；
  patch 版不做破坏性工具变更。1.0 后破坏性变更只进 major。

### 参数只增不改

- 新增参数必须是**可选**且有合理默认值，旧客户端不传时
  行为与之前一致。
- 已有参数不改名、不改类型、不收紧取值范围、不改变默认值
  语义。枚举新增取值视为兼容扩展；删除/改名枚举取值视为
  破坏性变更。
- 未知参数键报错（`-32602`）的现状保持：这使拼写错误
  显式失败，也意味着客户端不能预传未来参数——新增参数
  必须等 server 支持后客户端才能使用。
- 返回结构：`structuredContent` 字段只增不删、不改类型；
  `content` 文本为同一对象的 JSON，字段增删遵循同一规则。
  错误分层保持：协议错误 `-32602` vs 工具执行失败
  `isError: true`，不互换。

### 语义稳定

- 副作用语义不悄悄改变：覆盖保护（`overwrite: true`）、
  脏项目保护（`discard_changes: true`）、绝不自动下载模型、
  一步撤销粒度、时间单位秒、轨道 index 0 为最上层、
  id 稳定性（`clip_id`/`track_id`/`media_id` 项目内稳定）
  均属兼容面。改变任一项按破坏性变更处理。
- annotations（`readOnlyHint` / `destructiveHint` 等）
  与 `description` 的副作用说明随行为同步更新；
  只读工具变有副作用视为破坏性变更。

## 破坏性变更流程

1. **提案**：在 PR/Issue 中写明变更、受影响工具与客户端
   迁移方式；涉及工具面整体调整时新增 ADR。
2. **弃用期**：先发布带 deprecated 标注的版本（工具
   `description` 明示替代方式），至少跨一个 minor
   （1.0 后跨一个 major 前的 minor 周期）再移除/改变。
   0.x 早期若确需加速，须在发布说明「破坏性变更」中
   显式列出并说明理由，不许静默。
3. **声明**：CHANGELOG 对应版本条目 + 发布说明同步声明；
   [docs/mcp.md](mcp.md) 工具表同 PR 更新。
4. **测试**：协议与工具的端到端测试覆盖新旧形状；
   旧形状在弃用期内必须仍可调用。

## 协议双时代策略

- **现代时代跟随 MCP 修订版**：新修订版发布后评估接入，
  `server/discover` 的 `supportedVersions` 如实上报；
  不支持的版本按现状回 `-32022` 并带 `{supported, requested}`。
- **旧版握手保留**：2025-11-25 及更早的 `initialize`
  握手路径继续支持，直到主流客户端普遍迁移且经 ADR
  决策移除；移除旧时代视为破坏性变更，走上文流程。
- 新能力（resources/prompts/sampling/elicitation 等）
  现状未实现；引入时以新增为主，不改变现有四方法
  （discover/initialize/ping/tools）的语义，并更新
  mcp.md 的能力声明。
- `serverInfo.version` 应取自应用版本单一来源
  （`workspace.package.version`，见 release.md），
  不硬编码。

## 与应用版本的关系

- 工具面新增（新工具、新可选参数）→ minor。
- 工具面破坏性变更 → 0.x 阶段 minor（显式声明），
  1.0 后 major。
- 仅修复工具实现 bug、语义不变 → patch。
- 项目文件格式变更若影响工具读写行为，按
  [docs/release.md](release.md) 的格式策略同步声明。

# 项目文件格式版本化与迁移策略

项目文件是单个 JSON 文档（扩展名 `.strandcut.json`），顶层
`format_version` 整数标识格式版本，当前为 **1**
（`strandcut-core` 的 `PROJECT_FORMAT_VERSION`）。

## 版本规则

- **增量变更不升版**：新增可选字段必须带 serde default（缺失时
  语义与旧文件一致），旧文件直接可读。已实践：`text_style`、
  `opacity`、`export_settings`、P1 状态、时间线 `markers`
  （序列标记，2026-12-28 批次2；空数组保存时省略）、轨道
  `locked`/`sync_lock`（2026-12-28 批次5；false 保存时
  省略）、效果 `params`/`curve`/`lut_path` 与关键帧
  `bezier` 手柄、轨道 `gain`/`pan`/`solo`（2026-12-28
  批次6；中性/默认值保存时省略，`value` 仍为参数 0
  保持旧文件语义）等均按此加入。
- **破坏性变更才升版**：字段改名/删除/语义改变、枚举值移除等。
  升版时必须在 `project_io::migrate_project` 增加一步迁移
  （vN → vN+1），并保留旧文件样本的兼容测试。
- **版本 0 = 前版本化文件**（无 `format_version` 字段）：加载时
  迁移到 1，并修复 `next_id`（抬升到现有最大 id 之后，防 id 碰撞）。
- **未来版本明确拒绝**：`format_version` 大于当前构建支持值时
  加载报错（`UnsupportedVersion`），绝不静默丢字段或改写文件。
  用户用旧版打开新版项目会看到明确错误，而不是损坏的项目。
- **保存总是写当前版本**；打开旧文件不自动改写原文件，用户保存
  时才升级（自动保存恢复文件同理）。

## 兼容承诺

- 同一主版本线内：新构建必须能打开所有旧格式文件（迁移链完整）。
- 降级打开（旧构建读新文件）不保证，但必须明确报错而非损坏数据。
- 迁移函数是纯函数（`migrate_project`），有单测覆盖每条路径；
  新增迁移步骤必须配旧样本测试。

## 与产品版本的关系

产品语义化版本见 [release.md](release.md)；格式版本独立递增，
只在破坏性格式变更时 +1。MCP 工具版本化见
[mcp-versioning.md](mcp-versioning.md)。

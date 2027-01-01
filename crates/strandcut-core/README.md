# strandcut-core

文档模型、类型化编辑命令（先校验、后应用、自带逆命令）、
撤销/重做、项目读写与命令注册表。整个 workspace 的分层底座：
**零 FFmpeg、零 UI 依赖**，所有编辑操作（GUI 与 MCP）必须经此层。

- 命令与撤销：`command.rs`、`registry.rs`（命令表，含快捷键）
- 模型与项目格式：`model.rs`、`project_io.rs`、`subtitle.rs`
- 质量守卫在本 crate 的集成测试里跑全 workspace 检查：
  `tests/workspace_guards.rs`（源文件行数棘轮 + 依赖数棘轮）、
  `tests/api_snapshot.rs`（7 crate 公开 API 快照）
- 相关文档：[docs/project-format.md](../../docs/project-format.md)、
  [docs/command-registry.md](../../docs/command-registry.md)、
  [docs/quality.md](../../docs/quality.md)

# 0004. MCP 自写薄协议层、双时代兼容

- 状态：accepted
- 日期：2026-12-28（回填；决策随 MCP 接口落地于 2026-12-28）

## 背景（Context）

要让 AI 客户端（Claude Code、Cursor 等）经 MCP 驱动
Strandcut 编辑。核实于 2026-12-28：MCP 当前修订版为
2026-07-28，相对旧版有结构性变化——取消 `initialize`
握手，改为每请求在 `params._meta` 携带协议元数据，
并要求实现 `server/discover`；旧版客户端
（2025-11-25 / 2025-06-18 / 2025-03-26 / 2024-11-05）
仍走传统握手。只支持一端都会把另一端客户端挡在门外。

实现选型：官方 Rust SDK `rmcp` vs 自写薄层。rmcp 基于
Tokio 异步运行时，而 Strandcut 会话是单项目、串行处理、
同步阻塞导出/AI 的模型，编辑状态本来不可并行改；
rmcp 许可处于 MIT → Apache-2.0 过渡期且 2026 年内大版本
迭代快。本项目实际需要的协议面只有
discover/initialize/ping/tools 四个方法。

## 决策（Decision）

- **自写薄协议层**（`crates/strandcut-mcp`），仅依赖
  workspace 已有的 serde/serde_json，零新增第三方依赖，
  不引入异步运行时。入口为子命令 `strandcut mcp`，
  stdio JSON-RPC 2.0，stdout 只走协议、日志走 stderr。
- **双时代兼容**：现代请求（带 `_meta` 协议版本）无握手、
  结果带 `resultType` 与缓存提示；旧版首请求 `initialize`
  走传统握手。错误码语义（`-32602`/`-32022`/`-32600` 等）
  与工具错误分层见 docs/mcp.md。
- 会话语义：单项目、串行处理、全部编辑走 core 命令层
  可撤销；覆盖保护与脏项目保护需显式确认参数；
  **绝不自动下载模型**（与 ADR-0003 一致）。
- 不实现 resources/prompts/sampling/elicitation 等本项目
  用不到的能力；工具表静态，不发 `listChanged` 通知。
- 工具面兼容承诺（工具名稳定、参数只增不改、破坏性变更
  流程）见 docs/mcp-versioning.md。

## 后果（Consequences）

- 正面：协议版本语义完全自控，升级只改一处；无异步运行时
  体积与复杂度；双时代客户端都能接入；零新增依赖使
  许可面不变。
- 代价：协议演进要自己跟（新修订版评估、错误语义对齐）；
  将来真需要 resources/prompts 等能力时要再评估引入 SDK
  或自写扩展，届时以新 ADR 记录。
- 安全面：无沙箱，客户端以操作者权限读写文件——在
  docs/mcp.md 与 SECURITY.md 如实声明，不假装隔离。
- 未验证：Windows 真机上的 MCP 客户端联调未做（Linux
  子进程端到端已覆盖协议与编辑全流程）。

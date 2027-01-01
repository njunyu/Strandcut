# strandcut-mcp

MCP server 薄协议层：把 strandcut-core 的命令层暴露为 MCP 工具，
AI 客户端（如 Claude）可驱动完整剪辑流程。与 GUI 共用同一命令
入口（单入口原则）。HTTP 传输内嵌于应用（`libav` 构建同 flavor）。

- 版本化/弃用流程：[docs/mcp-versioning.md](../../docs/mcp-versioning.md)
- 工具与用法：[docs/mcp.md](../../docs/mcp.md)

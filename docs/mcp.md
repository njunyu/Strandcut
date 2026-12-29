# MCP 接口（Model Context Protocol server）

`strandcut mcp` 在 stdio 上跑一个 MCP server，让 AI 客户端
（Claude Code、Cursor 等支持 MCP 的工具）直接驱动 Strandcut
编辑：建项目、导入素材、排时间线、加标题/字幕、跑本地 AI、
导出 MP4。工具命名与结构是 Strandcut 自己的设计
（`<领域>_<动词>`），所有编辑走 `strandcut-core` 命令层，
与 GUI 同一入口、可撤销。

```sh
strandcut mcp                        # 空会话，客户端用 project_new/project_open
strandcut mcp demo.strandcut.json    # 启动即打开已有项目
```

入口选子命令 `mcp` 而不是 `--mcp` 标志：与现有 CLI 子命令
（`new` / `export` / `models` …）一致，且可选的项目路径参数
位置自然。启动参数打开失败（文件不存在/损坏）时进程直接
以非零码退出、原因写 stderr，不会留半开会话。stdout 只走
协议消息，日志一律 stderr。

## HTTP 传输（GUI 内嵌，设置 > 自动化）

GUI 里另有一个内嵌 HTTP 服务器（设置全页面批 3），与
stdio 同一协议层、同一工具面、同一单项目串行会话语义，
但会话与屏幕上打开的项目完全隔离——经此服务器工作不会
动 GUI 里的项目。**默认关闭**，在「设置 > 自动化」手动
开启；开启状态持久化（`mcp_enabled=`），之后每次启动
自动监听，关开关即停（断开已有连接、在跑的工具收到
取消）。

- 端点：`POST http://127.0.0.1:7420/mcp`。只绑
  `127.0.0.1`，地址不可改（不提供局域网共享）；端口
  可在设置页改（1024–65535，默认 7420，应用后重启
  监听，端口被占明确报错、不自动换端口）。
- 鉴权：每请求必须带 `Authorization: Bearer <令牌>`。
  令牌首次开启时由 OS 随机源生成（32 字节 hex），在
  设置页掩码显示、可显隐/复制/重新生成（旧令牌立即
  失效）；明文存配置目录 `preferences.txt` 的
  `mcp_token=`（见 docs/privacy.md）。无/错令牌 → `401`。
- 防 DNS rebinding/CSRF：`Host` 头只接受
  `127.0.0.1`/`localhost`（带端口时须与监听端口一致），
  否则 `403`；带非空 `Origin` 头（浏览器请求）一律
  `403`。
- 请求形状：`Content-Type: application/json` +
  `Content-Length`（不支持 chunked），一请求一
  JSON-RPC 消息（批量数组与 stdio 一样回 `-32600`）。
  响应为单个 JSON-RPC 响应（`200`）；通知回 `202`
  无体。无状态：不发 `Mcp-Session-Id`，会话状态就是
  服务器进程内的那一个项目会话，跨连接延续（先
  `initialize`、后 `tools/call` 可走不同连接）。
- 与 stdio 的差异（如实降级）：不提供 SSE 流
  （`GET /mcp` → `405`），长工具（导出/AI）的
  progress 通知不下发，只回最终响应；取消靠客户端
  断开连接（或关开关），在工具的进度检查点协作取消，
  与 stdio 的 `notifications/cancelled` 同语义。
- 设置页实时显示运行状态与已连接数；启动/改端口失败
  （如端口被占）时开关保持开启意图、失败原因在设置页
  与状态栏明说，不静默关闭。

```sh
# 先在设置 > 自动化开启并复制令牌
curl -s http://127.0.0.1:7420/mcp \
  -H "Authorization: Bearer <令牌>" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"curl","version":"0"}}}'
```

支持 HTTP MCP 的客户端按其文档填 URL + 上述
`Authorization` 头即可（各客户端字段名不同，此处不
冒充某一家的确切配置格式）。

## 协议版本：双时代（dual-era）

核实于 2026-12-28：MCP 当前修订版为 **2026-07-28**，它相对
旧版有结构性变化——取消了 `initialize` 握手，改为每个请求在
`params._meta` 里携带协议元数据，并要求 server 实现
`server/discover`。本 server 双时代兼容：

| 客户端 | 识别方式 | 行为 |
|---|---|---|
| 现代（2026-07-28） | 请求带 `params._meta["io.modelcontextprotocol/protocolVersion"]` | 无握手；结果带 `resultType: "complete"`；`server/discover` 返回 `supportedVersions` / `capabilities` / `instructions` / 缓存提示（`ttlMs`、`cacheScope`）；`tools/list` 同样带缓存提示 |
| 旧版（2025-11-25 / 2025-06-18 / 2025-03-26 / 2024-11-05） | 首个请求是 `initialize` | 传统握手：版本在支持列表内则回显，否则回答最新旧版 2025-11-25 由客户端决定是否继续；随后 `notifications/initialized`（无响应） |

细节语义：

- 现代请求缺 `io.modelcontextprotocol/clientCapabilities`
  → JSON-RPC 错误 `-32602`；协议版本不支持 → `-32022`，
  `data` 带 `{supported, requested}`。
- `ping` 两时代都答（现代结果带 `resultType`）。
  `server/discover` 在任何阶段都答，便于客户端探测；
  但已进入现代时代后发 `initialize` 会报错并指引改用
  `server/discover`。
- 未初始化（既无握手也无 `_meta`）就发 `tools/*`
  → `-32600` 并说明两种接入方式。宽容点：现代时代确定后，
  个别不带 `_meta` 的请求仍按旧形状处理，不中断会话。
- 畸形 JSON → `-32700`（`id: null`）；JSON-RPC 批量数组
  → `-32600`（MCP 已取消批量）；未知方法 → `-32601`；
  未知通知忽略、通知永不回复；`id` 必须是字符串或整数。
  畸形输入不崩溃，单条工具内部 panic 也被捕获为 `-32603`，
  会话保留。
- `tools/call` 错误分两层（MCP 语义）：工具名不存在、参数
  形状错误（含未知参数键、枚举值非法）是协议错误 `-32602`；
  工具执行失败（文件不存在、片段重叠、模型未下载等）返回
  成功响应 + `isError: true`，`content` 与
  `structuredContent.error` 带可行动的错误信息。
- 成功结果同时给 `structuredContent`（结构化对象）与
  `content` 文本（同一对象的 JSON），兼容只读文本的客户端。
- 进度：客户端在 `params._meta.progressToken` 给 token 时，
  长任务（导出、AI）发 `notifications/progress`
  （`progress` 0..1 单调递增、`total: 1`、`message`）。
  默认构建的 ffmpeg 子进程导出只有开始/完成两个进度点；
  libav 构建逐帧导出与 AI 管线有真实中间进度。
- 取消：`notifications/cancelled` 在长任务的进度检查点被
  拾取并转成协作取消（导出/AI 管线均支持取消标志）。
  限制：取消是尽力而为——两次检查点之间（例如单次模型
  推理内部）不会中断；取消期间到达的其他请求排队，
  当前请求结束后按序处理。客户端直接关闭 stdin 时，
  长任务同样收到取消信号。

### 选型：自写薄协议层 vs rmcp SDK

选了自写薄层（`crates/strandcut-mcp`，仅依赖 workspace 已有
的 serde/serde_json，零新增第三方依赖）。理由：

- 官方 Rust SDK `rmcp` 基于 Tokio 异步运行时。Strandcut 的
  会话是单项目、串行处理、同步阻塞导出/AI 的模型，引入
  异步运行时只增加体积与复杂度，换不来并发收益（编辑状态
  本来就不可并行改）。
- rmcp 许可正处于 MIT → Apache-2.0 过渡期（新贡献
  Apache-2.0、部分旧贡献仍 MIT），且 2026 年内大版本
  迭代很快；薄层把协议面收敛到本项目实际需要的
  discover/initialize/ping/tools 四个方法，版本语义完全
  自控，升级时只改一处。
- 代价：不实现 resources/prompts/sampling/elicitation 等
  本项目用不到的 MCP 能力；将来真需要时再评估引入 SDK。

## 会话与并发语义

- **单项目会话**：一个 server 进程同时只开一个项目。
  `project_new` / `project_open` 替换当前项目；当前项目有
  未保存变更时必须显式传 `discard_changes: true`，否则
  报错拒绝——AI 不会悄悄丢掉未保存编辑。
- **串行处理**：请求逐个执行，长任务（导出/AI）期间后续
  请求排队。无重入、无并发改状态。
- **可撤销**：片段/标题/字幕/画布/变速/不透明度及 AI 落轨
  全部走 core 命令层，`history_undo` / `history_redo`
  暴露；字幕批量导入、自动字幕落轨算一步撤销。与 GUI
  一致的已知限制：轨道创建与素材库条目本身不进撤销栈
  （`track_add`、导入的库条目撤销不掉，片段可以）。
- **未保存状态可查**：`project_info.dirty`；每个编辑工具
  的返回也带 `dirty`。保存走原子写（临时文件 + 替换）。
- 时间单位一律秒（浮点）；轨道 index 0 为最上层；
  `clip_id` / `track_id` / `media_id` 是项目内稳定 id，
  从 `timeline_snapshot` / `media_list` 取得后引用。
- 标题只能落在 Titles 轨、字幕只能落在 Subtitles 轨、
  素材片段不能落这两轨（首次添加标题/字幕时自动建轨，
  与 GUI 同语义）；重叠一律报错且项目不变，不做静默
  推移/覆盖。

## 安全边界

- **没有沙箱**：MCP 客户端以操作者本人的文件权限运行，
  工具能读写的路径范围就是该用户能读写的范围。把
  `strandcut mcp` 配给某个 AI 客户端，等于授权它以你的
  身份读写文件——只在你信任该客户端时配置。HTTP 传输
  同理：令牌即授权，能读到 `preferences.txt` 里
  `mcp_token=` 并访问本机回环接口者即可驱动会话；
  怀疑泄露时在设置页生成新令牌（旧的立即失效）。
- **覆盖保护**：`project_save` 写到非当前项目文件的已
  存在路径、`export_video`、`subtitles_export` 覆盖已
  存在文件，都必须显式传 `overwrite: true`，默认拒绝
  并在错误里说明。保存回当前项目路径本身不算覆盖。
- AI 生成文件（配音、降噪、抠图、超分、稳定的产物）写到
  项目旁的 `<项目名>.strandcut-media/`（未保存项目则写
  每用户数据目录 `generated/`），原素材文件永不改动，
  换源操作可撤销。
- **绝不自动下载模型**：AI 工具在模型未下载/损坏、引擎
  缺失时返回明确错误，指引去 GUI 的 AI 面板或
  `strandcut models download <id>`。先调
  `ai_models_status` 可查全部模型与引擎就绪状态。
- 每个工具的 `description` 写明副作用，并带 MCP
  annotations（`readOnlyHint` / `destructiveHint` 等），
  供客户端做确认策略。

## 工具清单（36 个）

| 工具 | 作用 | 副作用/备注 |
|---|---|---|
| `project_new` | 新建空项目（1920×1080@30） | 替换会话项目；脏项目需 `discard_changes` |
| `project_open` | 打开 `.strandcut.json` | 同上 |
| `project_save` | 原子保存（可另存） | 覆盖已有文件需 `overwrite` |
| `project_info` | 项目摘要：dirty/undo/画布/时长/导出设置 | 只读 |
| `media_import` | probe 并入素材库，默认同时上轨 | 库条目不可撤销，片段可 |
| `media_list` | 素材库列表（稳定 media_id） | 只读 |
| `media_add_clip` | 把库素材放上时间线 | 可撤销；重叠报错 |
| `timeline_snapshot` | 轨道/片段结构化快照 | 只读；id 在此取得 |
| `track_add` | 新增轨道 | 不可撤销（同 GUI） |
| `timeline_set_canvas` | 设画布宽高/fps | 可撤销 |
| `clip_move` | 移动片段（可跨轨） | 可撤销；轨道类型约束 |
| `clip_trim` | 裁剪（start/duration/source_in 任填） | 可撤销 |
| `clip_split` | 在时间点分割，返回左右两半 | 可撤销 |
| `clip_delete` | 删除；`ripple: true` 同轨波纹删除 | 可撤销 |
| `clip_set_opacity` | 不透明度 0..1 | 可撤销 |
| `clip_set_speed` | 恒定变速 0.25..4，保源跨度、保音调 | 可撤销 |
| `title_add` | 加标题（Titles 轨，默认 3s） | 可撤销 |
| `subtitle_add` | 加单条字幕（默认 2s） | 可撤销 |
| `text_update` | 改标题/字幕文本与样式（部分合并） | 一步撤销 |
| `subtitles_import` | 导入 SRT/WebVTT | 一步撤销；重叠条目跳过计数 |
| `subtitles_export` | 导出 SRT/WebVTT | 覆盖需 `overwrite` |
| `export_video` | 同步导出 MP4 并返回产物路径/尺寸 | 参数同导出面板；见下 |
| `marker_add` | 加序列标记（时间/时长/名称/颜色） | 可撤销；不影响导出 |
| `marker_list` | 标记列表（按时间，稳定 marker_id） | 只读 |
| `marker_update` | 改标记字段（部分更新） | 一步撤销 |
| `marker_delete` | 删标记 | 可撤销 |
| `history_undo` / `history_redo` | 撤销/重做一步 | — |
| `ai_models_status` | 模型与引擎就绪状态 | 只读 |
| `ai_auto_captions` | whisper.cpp 自动字幕落 Subtitles 轨 | 一步撤销；需模型+whisper-cli |
| `ai_tts_voiceover` | Kokoro 配音落 Voiceover 轨 | 一步撤销；需模型+sherpa-onnx |
| `ai_denoise_clip` | DPDFNet 降噪换源 | 一步撤销；原文件保留 |
| `ai_separate_clip` | 人声/伴奏分离落 Vocals/Accompaniment 两轨 | 一步撤销；`tier` spleeter（快）/uvr（高质量慢）；原片段默认静音保留 |
| `ai_remove_background` | MODNet 抠图（图→alpha PNG，视频→alpha WebM） | 一步撤销；CPU 慢 |
| `ai_upscale_clip` | Real-ESRGAN 2x/4x 超分换源 | 一步撤销；CPU 很慢，短片段 |
| `ai_stabilize_clip` | vidstab 两遍稳定换源 | 一步撤销；需带 libvidstab 的 FFmpeg |

`export_video` 参数与 GUI 导出面板同源：`resolution`
（canvas/720p/1080p/4k，短边档位、从不放大）、`fps`、
`crf`（12..32，AV1 自动 +12）、`encoder`
（software/nvenc/qsv/amf，硬件需 libav 构建+GPU）、
`codec`（h264/hevc/av1）、`subtitles`
（burn/embed/both/none）、`audio_bitrate_kbps`、
`include_audio`（默认按源音轨自动判定）、
`persist_preferences`（把本次参数存回项目导出设置，
会标脏）。不传的参数取项目已存的导出设置。默认构建
走 ffmpeg 子进程单轨导出，遇到关键帧/转场/特效/变速
曲线明确报错拒绝（不静默丢效果）；libav 构建多轨
逐帧渲染。导出同步等待完成才返回。

AI 工具前置条件与 GUI/CLI 完全相同（引擎发现、模型
目录、SHA-256 校验过的用户下载模型），见
[docs/ai.md](ai.md)。

## 客户端配置示例

通用 `mcpServers` JSON（Claude Code / Cursor 等同形；
路径换成你的构建产物与项目）：

```json
{
  "mcpServers": {
    "strandcut": {
      "command": "C:\\path\\to\\strandcut.exe",
      "args": ["mcp", "D:\\videos\\demo.strandcut.json"]
    }
  }
}
```

不带项目参数时去掉第二个 arg，客户端会话里用
`project_new` / `project_open` 开项目。libav 构建的
二进制同样以 `mcp` 子命令启动，导出为多轨逐帧渲染。

## 完整会话示例（旧版握手）

`→` 客户端发，`←` server 回（通知无 id）：

```jsonc
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"example","version":"1.0"}}}
← {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"strandcut","title":"Strandcut","version":"0.1.1"},"instructions":"Strandcut video editor. …"}}
→ {"jsonrpc":"2.0","method":"notifications/initialized"}
→ {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"project_new","arguments":{"name":"Demo"}}}
← {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{…}"}],"structuredContent":{"name":"Demo","dirty":false,…},"isError":false}}
→ {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"media_import","arguments":{"path":"D:\\videos\\clip.mp4"}}}
← {"jsonrpc":"2.0","id":3,"result":{"structuredContent":{"media":{"media_id":3,…},"probe":{"kind":"video","duration_secs":12.0,…},"clip":{"clip_id":4,"start_secs":0.0,…}},"isError":false,…}}
→ {"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"title_add","arguments":{"text":"开场","start_secs":0.5,"duration_secs":2.0}}}
← {"jsonrpc":"2.0","id":4,"result":{"structuredContent":{"clip_id":6,"kind":"title",…},"isError":false,…}}
→ {"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"clip_split","arguments":{"clip_id":4,"at_secs":6.0}}}
← {"jsonrpc":"2.0","id":5,"result":{"structuredContent":{"left":{…},"right":{…},"dirty":true},"isError":false,…}}
→ {"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"export_video","arguments":{"path":"D:\\videos\\out.mp4"},"_meta":{"progressToken":"exp-1"}}}
← {"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"exp-1","progress":0.0,"total":1.0,"message":"exporting"}}
← {"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":"exp-1","progress":1.0,"total":1.0,"message":"export complete"}}
← {"jsonrpc":"2.0","id":6,"result":{"structuredContent":{"path":"D:\\videos\\out.mp4","width":1920,"height":1080,…},"isError":false,…}}
→ {"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"project_save","arguments":{"path":"D:\\videos\\demo.strandcut.json"}}}
← {"jsonrpc":"2.0","id":7,"result":{"structuredContent":{"path":"D:\\videos\\demo.strandcut.json","dirty":false,…},"isError":false,…}}
```

现代客户端（2026-07-28）省去握手，每请求带 `_meta`：

```jsonc
→ {"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"example","version":"1.0"}}}}
← {"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","supportedVersions":["2026-07-28","2025-11-25","2025-06-18","2025-03-26","2024-11-05"],"capabilities":{"tools":{"listChanged":false}},"instructions":"…","ttlMs":3600000,"cacheScope":"public","_meta":{"io.modelcontextprotocol/serverInfo":{"name":"strandcut","title":"Strandcut","version":"0.1.1"}}}}
→ {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"project_info","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}
← {"jsonrpc":"2.0","id":2,"result":{"resultType":"complete","structuredContent":{…},"isError":false,…}}
```

## 未做 / 后续

- resources / prompts / sampling / elicitation 等 MCP
  能力未实现（编辑场景用不到）；`tools/listChanged`
  通知不发（工具表静态）。
- 关键帧/转场/特效/变速曲线的 MCP 编辑工具未做：
  `timeline_snapshot` 会带出片段已有的 P1 状态（只读），
  但不能经 MCP 修改；默认构建导出含这些效果的项目会
  明确报错（libav 构建可正常导出）。
- 多时间线切换、轨道可见/静音、片段改名等工具未做；
  操作对象恒为项目的活动时间线。
- 取消为协作式尽力而为（见上）；无请求超时与并发
  执行——这是单会话编辑器的有意语义，不是缺陷。
- HTTP 传输不做 SSE/progress 流、地址不可改出回环
  接口、请求体上限 16 MiB；Windows 真机上的 MCP
  客户端联调（含 HTTP 令牌生成走 BCryptGenRandom）
  未验证（本机 Linux 已覆盖协议、编辑与 HTTP 安全
  拒绝全流程）。

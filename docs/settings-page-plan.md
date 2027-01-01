# 设置全页面方案（Settings Page Plan）

状态：批 1、批 2、批 3、批 4 已实现（2026-12-29，批 1 与组件库
批 1 合并）：page==2 全页面、进出/返回页、左分类 9 项、
通用/外观/快捷键/关于迁移、删弹窗、首页设置入口、
视觉基线 settings-zh/en。批 2：模型三分类卡片
（ModelCardView、双语描述、转录器 RadioGroup 单选 +
`caption_model=` 持久化 + 字幕面板双向联动、页脚
已安装/磁盘汇总、引擎缺失提示、增强页 vidstab 脚注、
视觉基线 settings-models-zh/en）；8 模型一个不落
（转录器 4/语音 1/增强 3，降噪归增强）。批 3：自动化
MCP HTTP（strandcut-mcp `http` 模块：std TcpListener
只绑 127.0.0.1、POST /mcp、Bearer 令牌常数时间校验、
Host/Origin 校验、连接计数、默认端口 7420；app 开关/
端口/令牌掩码显隐复制重生成 UI + `mcp_enabled/port/
token=` 偏好、启动自动监听、失败明说不关开关；
mcp.md/privacy.md 同步；安全测试单列；视觉基线
settings-automation-zh/en）。批 4：版本手动检查更新
（strandcut-ai `net` 模块归口唯一出站 HTTP：GET GitHub
releases/latest、User-Agent、10s 超时、403/404/离线/
畸形响应明说、release URL 限定本仓库；版本数值段比较
纯函数单测，已最新/有新版/当前更新/标签不可识别四态，
有新版只给「打开下载页」，不下载不安装不切换；上次
检查时间真实 UTC 时间戳，不缓存）+ 关于系统信息全项
（应用/构建 profile+目标三元组/渲染器 Slint/FFmpeg
探活版本/libav 开关/OS/处理器线程数/项目格式版本/
rustc 工具链 build.rs 注入，缺项明说未找到或整行省略；
复制系统信息走 TextInput copy() 英文 diag 风格文本；
GitHub/文档/报告问题链接，日志/配置目录按钮仅目录
存在时出现；FFmpeg 每会话探一次并明说）；privacy.md
先行增补手动检查更新一项；视觉基线
settings-version/about-zh/en（about 的 FFmpeg 版本与
线程数为机器事实，跨机差异在 0.5% 容差内，不放宽）。
与计划的两处如实偏差：
JSON-RPC 批量数组与 stdio 一致回 -32600（MCP 已取消
批量，不单独支持）；令牌复制走 Slint TextInput 内置
copy()，无新依赖。待拍板项按默认决策
执行：增强分类名用「增强」、自动化端口 7420（批 3）、
检查更新只手动、设置分类跨重启记忆
（`settings_category=`）。页面结构按 Strandcut 自身功能与
组件规范设计，不照搬其他产品的模型/渠道/文案。

> 注：本文 §1「现状」记录的是改造前状态（设置弹窗
> `settings-panel.slint`）；当前实现为设置全页（`page == 2`），
> 布局与入口见 [ui-layout.md](ui-layout.md)。

## 1. 现状（源码核实）

- 设置是编辑器内弹窗：`crates/strandcut-app/ui/panes/settings-panel.slint`
  （760×540 居中 Rectangle + scrim，点外/Esc 关闭），在
  `crates/strandcut-app/ui/app.slint` 末尾以
  `if root.page == 1 && root.settings-visible` 挂载——首页（page 0）进不了设置。
- 顶层已有 page 机制（首页项目列表落地中）：`app.slint:109-114`
  `page: 0 = home, 1 = editor`，会话状态在 Rust 侧，切页不丢编辑状态。
  设置改全页面 = 新增 `page == 2`，与首页同构，不需要新窗口。
- 现分类 5 个（`settings-panel.slint` category 0..4）：通用 / 外观 /
  快捷键 / 模型下载 / 关于。全部真实功能：
  - 通用：语言、时间线吸附、点击片段移动播放头、大素材预览代理、
    日志级别、自动保存间隔/版本数（崩溃 journal）。
  - 外观：强调色蓝/绿/紫（深色唯一，明说）。
  - 快捷键：命令注册表驱动的编辑器（点击捕获、冲突检查、持久化、重置），
    入口 `app.settings` 默认 Ctrl+,（`crates/strandcut-core/src/registry.rs:284`）。
  - 模型下载：8 个模型一列平铺（见 §3），下载/删除/取消真实，
    进度走 `model_events` 通道（`main.rs` on_download_model / poll_model_download）。
  - 关于：Strandcut + 版本（`env!("CARGO_PKG_VERSION")`，main.rs:509）+ AGPL。
- 偏好持久化：配置目录 `preferences.txt` key=value
  （`crates/strandcut-app/src/i18n.rs:206,261-420` AppPrefs + save_pref /
  save_pref_block）。新增偏好沿用此文件，不引入新格式。
- 模型目录是唯一事实源：`crates/strandcut-ai/src/catalog.rs`
  `SPEECH_MODELS[4]`（whisper q5）+ `AI_MODELS[4]`（Kokoro/DPDFNet/
  MODNet/Real-ESRGAN），全部钉大小 + SHA-256、官方源、永不随包分发；
  下载/校验/删除在 `crates/strandcut-ai/src/models.rs`
  （download_model / download_ai_model / delete_* / *_status）。
  设置页行数据由 `main.rs:1232 refresh_model_rows` 现场拼
  `ModelRowView{name, detail, state}`（`ui/types.slint:133`），
  下标 0..3 = whisper、4..7 = AI_MODELS，下载回调按下标分发。
- 字幕模型选用现状：AI 字幕面板里选（`ai-model-index` 默认 1 = base，
  `app.slint:250`），**不持久化**，重启回 base；目录默认
  `DEFAULT_MODEL_ID = "base"`（catalog.rs:88）。TTS 音色同理
  （`ai-voice-index` 默认 3，不持久化）。
- MCP 现状：只有 stdio 进程模式 `strandcut mcp [project]`
  （`crates/strandcut-cli/src/lib.rs:116-123` →
  `crates/strandcut-mcp/src/lib.rs:555 serve_stdio`）。
  协议层与传输已解耦：`Server::handle_line(&mut self, line, emit, …)`
  （lib.rs:139）吃一行 JSON-RPC、吐若干消息；`McpState`
  （state.rs:35）自带一个项目会话，与 GUI 会话完全隔离，
  串行处理请求。app crate 目前**不依赖** strandcut-mcp
  （`crates/strandcut-app/Cargo.toml` 无此依赖；workspace 已声明
  strandcut-mcp 路径依赖，根 Cargo.toml:26）。
- 网络现状：全仓仅一处出站 HTTP——模型下载 ureq
  （`crates/strandcut-ai/Cargo.toml:13`，rustls + 平台证书校验，
  models.rs:376）。`docs/privacy.md` 明文：仅用户显式确认的模型下载
  一项网络访问，新增自动网络访问视为违反隐私说明，须先改文档。
- 系统信息可得项：版本（CARGO_PKG_VERSION）、OS/ARCH
  （std::env::consts）、项目格式版本、日志尾——已有
  `crates/strandcut-core/src/diag.rs:251 diagnostics_report`；
  线程数 `available_parallelism`（engines.rs:350 已用）；
  ffmpeg 版本可跑 `ffmpeg -version` 探（多处已有此模式）；
  打开外链已有 `open_url`（main.rs:3996-4008，含 GitHub 链接表）。

## 2. 页面形态

- `page == 2` 全页面，替换弹窗：删除 scrim/居中框，
  `settings-panel.slint` 改名为 `settings-page.slint`（或原地改造），
  布局照截图：顶部细栏（居中「⚙ 设置」+ 右上 ×），下方左分类栏
  （图标 + 文字，选中灰底）+ 右内容区（最大宽约 1080px 居中，
  窄窗时自适应收缩，滚动条隐藏沿用现规矩）。
- 进入/退出：
  - 入口：编辑器顶栏齿轮（现有）、首页加齿轮入口（首页现在没有，
    home-pane.slint 无 settings）、Ctrl+,（注册表 app.settings，
    语义从「开弹窗」改「进/出设置页」，快捷键编辑器里仍可改绑）。
  - 退出：× / Esc / 再按 Ctrl+,，回到进入前的页
    （记 `settings-return-page`，0 首页或 1 编辑器）。
  - 编辑器播放中进设置：暂停播放（与现弹窗 Esc 逻辑一致处理，
    app.slint FocusScope 现对 settings-visible 做按键拦截，
    改为 page==2 时拦截编辑快捷键、放行捕获/关闭键）。
  - 分类记忆：本次运行内记住上次分类（不持久化，或持久化
    `settings_category=`，二选一，实现时定；倾向不持久化，少一个键）。
- 分类（左栏顺序照截图 + 一处增补，理由见 §3）：
  通用 / 外观 / 快捷键 / 转录器 / 语音 / 增强 / 自动化 / 版本 / 关于。
  图标用现有 Lucide vendored 集（sliders-horizontal / 太阳类 /
  keyboard / audio-lines / music / sparkles 类 / lock / tag /
  帮助类），缺的按现流程补 SVG 并登记 NOTICE，不用 emoji。

## 3. 模型分类映射（现有 8 个，一个不落）

| 分类 | 模型 | 目录 id | 大小 | 选用语义 |
|---|---|---|---|---|
| 转录器 | Whisper Tiny (39M) | tiny | 32 MB | 单选 |
| 转录器 | Whisper Base (74M) | base | 60 MB | 单选，默认 |
| 转录器 | Whisper Small (244M) | small | 190 MB | 单选，中文推荐 |
| 转录器 | Whisper Large v3 Turbo (809M) | large-v3-turbo | 574 MB | 单选 |
| 语音 | Kokoro TTS (zh/en) | kokoro-int8-multi-lang-v1_1 | 176 MB | 唯一，无单选 |
| 增强 | DPDFNet denoise (48 kHz) | dpdfnet-48k | 11 MB | 唯一 |
| 增强 | MODNet background removal | modnet | 7 MB | 唯一 |
| 增强 | Real-ESRGAN upscale (4x) | realesr-general-x4v3 | 5 MB | 唯一 |

- 截图只有转录器/语音两类，因为对方只有这两类模型；
  我们多出的降噪/抠图/超分 3 个必须有归属，故增「增强」一类
  （备选：降噪并入语音、抠图/超分另设「图像」——多一类且每类更空，
  不推荐）。稳定化（vidstab）无模型，在增强页脚注真实状态：
  「稳定化使用内置 FFmpeg vidstab，无需下载模型」+ 可用性探活结果
  （`vidstab_available()` 已有，main.rs AI 工具面板在用）。
- 卡片（照截图）：单选圈（仅转录器）+ 名称 + 一行描述 +
  速度档位条（可选，见下）+ 大小 + 下载/删除按钮；
  已下载且被选中的转录器卡片高亮 + 「使用中」徽标；
  损坏状态（state=2）明说「文件损坏，重新下载」，不装正常。
- 描述文案必须真实，不抄截图的速度承诺：
  - 四个 whisper 均为多语言 q5 量化版（catalog.rs 头注），
    **没有** English-only 变体，不做假分档；
  - 已实测：tiny 约 6× 实时、base 约 1.9× 实时（本机合成音频）；
    small/large 速度未实测，文案只写相对档位（更快/更准）不写倍数；
  - 中文推荐 small（catalog.rs:85 注释依据），base 为默认平衡档；
  - Kokoro：zh/en、103 音色（现 AI 面板音色表为准）；
    不做截图的 Studio voice / 克隆音色（无此模型，不放假卡片）。
- 单选落点（新真实功能）：选中转录器写偏好 `caption_model=<id>`，
  AI 字幕面板打开时读它初始化 `ai-model-index`，面板内改选同步回写；
  未下载的模型也可预选（生成时走现有「下载并生成」确认流，
  不静默下载）。删除正在使用的模型：允许，徽标随状态消失，
  下次生成明确提示需下载——不自动改选别的模型冒充。
- 页脚汇总（照截图，真实计算）：「已安装 N 个 · 占用磁盘 X MB」
  （ready 模型大小求和）+「✓ 在本地运行」。
- 下载机制不变：点击即确认（大小在卡片上）、.part + SHA-256 +
  原子改名、可取消、单飞（model-busy-index 现逻辑保留）；
  行下标协议可保留（0..7 全局下标，分类只是分组渲染），
  `ModelRowView` 扩字段：description / selected / size-label 分开，
  或新增 `ModelCardView`；refresh_model_rows 拆成按分类刷新。
- 引擎缺失提示保留：whisper-cli / sherpa / onnxruntime 不在时
  卡片区顶部明说（现 refresh_ai_panel / refresh_ai_tool_panel
  已有判定，设置页复用同一判定函数，避免两处口径漂移）。

## 4. 各分类内容

### 通用 / 外观 / 快捷键
原样迁移现弹窗三页内容与回调（set-language / set-pref-bool /
set-log-level / set-autosave-pref / set-accent / 快捷键捕获全套），
只换容器与排版。外观仍只有强调色 + 「深色主题」明说，
不放浅色假开关。

### 自动化（MCP HTTP）——可行，需新做传输层
- 可行性：协议层已传输无关（handle_line 吃行吐消息），
  McpState 与 GUI 会话隔离——内嵌服务器天然满足截图语义
  「经此服务器工作，不会动屏幕上打开的项目」。
  app crate 新增依赖 strandcut-mcp（workspace 内路径依赖，
  无新第三方包）；HTTP 用 std TcpListener 手写最小实现
  （只收 POST /mcp、Content-Length、JSON-RPC 单请求/批处理），
  与现手写协议层风格一致，**不引入** axum/hyper 等新依赖
  （钉版与供应链规矩）。流式/SSE 通知一期不做：
  长工具（导出/AI）的 progress 通知在 HTTP 下降级为
  仅最终响应，明说；取消走客户端断开连接 → 置取消标志。
- 安全（硬规矩，逐条落地）：
  - 默认关；开关打开才监听，关即停（线程 join/连接断开）。
  - 只绑 127.0.0.1，地址不可改成 0.0.0.0（一期地址只读展示，
    端口可改，默认 7420，改端口需重启监听并明说结果；
    端口被占明确报错，不自动换端口冒充成功）。
  - 令牌：首次开启时生成（OS 随机源，≥32 字节 hex/base64），
    存 preferences.txt `mcp_token=`（明文存本机配置，与截图一致；
    文件权限沿用配置目录现状，文档明说）；请求必须带
    `Authorization: Bearer <token>`，无/错令牌 401；
    UI 掩码显示 + 眼睛显隐 + 复制 + 「生成新令牌」（旧令牌立即失效）。
  - 防 DNS rebinding/CSRF：校验 Host 头为 127.0.0.1/localhost、
    拒绝带 Origin 的浏览器请求（或 Origin 非空即拒），
    这是本地 MCP 服务器的已知攻击面，必须做并写测试。
  - 已连接计数：当前活跃连接数真实计数展示（截图「已连接 0 个」）。
  - 工具面与 stdio 完全一致（同一 Server），AI 工具仍不自动下载模型。
  - 偏好：`mcp_enabled=0/1`、`mcp_port=`、`mcp_token=`；
    启动时若 enabled 则自动监听（失败在设置页与状态栏明说，
    不静默关掉开关）。
- 文档：docs/mcp.md 增 HTTP 传输一节（端点、鉴权、客户端配置示例）；
  docs/privacy.md 先行更新（本地监听端口 + 令牌存储），再合代码。

### 版本（检查更新）——可做，只查不自动装
- 「检查更新」按钮手动触发（**不**启动自动查，守 privacy.md
  「无自动网络访问」）：后台线程 GET
  `https://api.github.com/repos/njunyu/Strandcut/releases/latest`
  （ureq 已在 ai crate；app 侧复用需把 ureq 提升为 workspace 依赖
  或在 ai crate 暴露一个只读查询函数——倾向后者，不扩 app 依赖面；
  带 User-Agent，超时 10s）。
- 解析 tag_name 与当前 CARGO_PKG_VERSION 比较（版本规矩
  0.1.x patch 递增、满 100 进 minor，比较按数值段）：
  已最新 / 有新版 vX.Y.Z / 查询失败（离线/限流，明说原因），
  三态真实展示；有新版给「打开下载页」按钮跳 release 页
  （open_url 现成），**不做**应用内下载安装/版本切换
  （截图的「切换版本+安装」依赖对方的安装器体系；
  我们是便携 zip、无签名安装器，做假按钮违反规矩——
  待签名/安装器决策落地后再议，页面上不出现该控件）。
- 结果不缓存冒充实时：每次点按真查；上次检查时间可展示（真实时间戳）。
- docs/privacy.md 先行增补这一项手动网络访问。

### 关于（系统信息）
照截图两栏键值，全部真实可得，缺项不编：
- 应用程序：Strandcut <版本>；构建：release/debug + 目标三元组
  （编译期 cfg 拼装，如 x86_64-pc-windows-msvc / x86_64-unknown-linux-gnu）；
- 渲染器：Slint（后端名如实写，不写 Skia/GPU 型号码称）；
- 引擎：FFmpeg <ffmpeg -version 首行解析，探不到明说未找到> +
  libav 构建开/关；
- 操作系统：OS + ARCH（std 常量；Windows 详细版本号需 Win32 API，
  一期只写 windows x86_64，不编造 build 号）；
- 处理器：ARCH + 线程数（available_parallelism）；
- 工具链：rustc 版本需 build.rs 注入（现无此机制，
  可加 `env!("STRANDCUT_RUSTC")` 由 build script 采集；不做则整行不显示）。
- 附：AGPL 许可行、GitHub/文档/报告问题链接（open_url 现表）、
  「复制系统信息」按钮（拼 diag::diagnostics_report 同源文本，
  剪贴板走 Slint 现有能力则做，否则不放假按钮）、
  打开日志/配置目录（路径真实存在才给按钮）。

## 5. 不做清单（防假功能）

- English-only whisper 分档、Studio voice/音色克隆卡片、
  「快速 25 种语言」类不存在的模型——不放。
- 应用内安装/切换版本——不放（见版本节）。
- 浅色主题开关、遥测开关——无此功能，不放。
- 自动化地址改 0.0.0.0 / 局域网共享——一期不做，不留假输入框
  （地址只读展示，端口可改）。
- Discord/论坛/推广卡——无此渠道，不放（与首页方案一致）。

## 6. 实现批次（建议）

1. 页面骨架：page==2、进出/返回页、左分类 9 项、
   通用/外观/快捷键/关于（基础版）迁移，删弹窗；
   首页加设置入口。视觉基线加设置页 zh/en。
2. 模型三分类卡片：ModelCardView、描述文案（双语 i18n 新键）、
   转录器单选 + caption_model 持久化 + 字幕面板联动、
   页脚汇总、引擎缺失提示。
3. 自动化：strandcut-mcp 加 http 传输模块（TcpListener + 鉴权 +
   Host/Origin 校验 + 连接计数）、app 侧开关/令牌 UI 与偏好、
   mcp.md/privacy.md 同步。安全测试单列（无令牌、错令牌、
   坏 Host、带 Origin、端口占用、关开关后连接拒绝）。
4. 版本 + 关于增强：检查更新（手动）、系统信息全项、复制按钮。

每批：双构建测试、clippy -D warnings、fmt、UI token 检查、
覆盖率 ≥95%（新纯函数：版本比较、令牌生成/校验、HTTP 请求解析、
模型分组/汇总、系统信息拼装，均可无头单测）、视觉基线更新。

## 7. 待拍板

1. 增强分类命名（增强 / AI 工具 / 图像与音频）与降噪归属。
2. 自动化默认端口（7420 照截图 / 另选）与令牌存储明文是否接受。
3. 检查更新是否只手动（推荐）——自动查需改 privacy 立场。
4. 设置分类是否跨重启记忆。

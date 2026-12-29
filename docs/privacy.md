# 隐私说明（Privacy）

Strandcut 是本地优先的桌面剪辑器：无账号、无云端协作。
本文如实记录当前实现的数据与网络行为；行为变更必须先
更新本文，再合并代码。

## 遥测：默认关（现状：无遥测）

- **现状：没有任何遥测**——不收集使用统计、崩溃报告、
  设备标识，也不向任何服务器回传数据。没有「默认开、
  可关闭」的开关，因为根本没有采集代码。
- 若将来引入可选遥测/崩溃上报，必须：默认关闭、首次
  启用前显式征求同意、本文先行更新说明采集字段与去向，
  并提供随时关闭与删除已上报数据的路径。在此之前，
  任何新增的自动网络访问都视为违反本文。

## 本地数据位置（Local Data）

所有数据都在本机用户目录或项目旁，不上传：

| 数据 | 位置 | 说明 |
|---|---|---|
| 项目文件 | 用户选择的位置，`.strandcut.json` | JSON 可读可 diff；保存走临时文件 + 原子替换 |
| 崩溃 journal + 自动保存镜像 | journal 在用户数据目录 `journal/<槽>/`（快照版本环 + `session.lock` + `journal.txt`）；镜像为项目旁 `<项目>.strandcut.json.autosave` 或数据目录 `untitled.strandcut.json.autosave` | 编辑后静默约 1 秒（可调）由 worker 线程写入，保留最新 N 份（默认 5）；手动保存/正常退出清除，崩溃后下次启动横幅提示恢复/放弃，见 docs/recovery.md |
| 语言偏好等配置 | 用户配置目录 `preferences.txt`（Windows `%APPDATA%\Strandcut`、macOS `~/Library/Application Support/Strandcut`、Linux `$XDG_CONFIG_HOME/strandcut` 或 `~/.config/strandcut`） | 简单 `key=value`（语言、吸附、日志级别、自动保存间隔/份数等）；自动化服务器的开关/端口/访问令牌（`mcp_enabled`/`mcp_port`/`mcp_token`）也在此文件，**令牌明文存放**（见下「本地监听」） |
| AI 模型 | 用户数据目录 `models/`（Windows `%APPDATA%\Strandcut\models`、macOS `~/Library/Application Support/Strandcut/models`、Linux `$XDG_DATA_HOME/strandcut/models` 或 `~/.local/share/strandcut/models`；`STRANDCUT_MODELS_DIR` 可覆盖） | 用户确认后下载、SHA-256 校验、可随时删除；不随包分发 |
| 代理缓存 | 每用户缓存目录（Windows `%LOCALAPPDATA%\Strandcut\proxies`、macOS `~/Library/Caches/Strandcut/proxies`、Linux `$XDG_CACHE_HOME/strandcut/proxies`） | 可丢弃缓存，10GiB 上限 LRU 清理，界面可手动清理；导出永远用原素材 |
| AI 生成素材 | 项目旁 `<项目名>.strandcut-media/`；未保存项目为用户数据目录 `generated/` | 配音/降噪/抠图/超分/稳定产物；原素材文件永不改动 |
| 日志与诊断 | 现状：日志写 stderr / 状态栏，无持久化日志文件与诊断包功能 | 若将来加结构化日志/诊断包，须遵守下节约束并先更新本文 |

素材原文件只读引用（路径记录在项目文件中），编辑与 AI
处理都不改动原文件；换源操作可撤销。

## 网络访问清单（Network Access）

**出站两项**：用户显式确认后的 AI 模型下载，以及
用户手动点击的检查更新（见下）。另有
**本地监听一项**（默认关，见本节末）：自动化 MCP HTTP
服务器，只绑本机回环接口，不出站。

- 触发方式：GUI AI 面板点「下载并生成/运行」、或 CLI 显式
  `--download` / `strandcut models download <id>`。
  MCP 工具绝不自动下载模型，缺模型时明确报错。
- 去向：各模型官方源（Hugging Face 官方托管、
  sherpa-onnx 官方 release 等），逐模型登记于 NOTICE 与
  [docs/ai.md](ai.md)；下载前界面明示大小与来源。
- 校验：逐文件大小 + SHA-256（目录钉死），失败清理残留。
- TLS 走操作系统证书库（rustls-platform-verifier）；
  代理读环境变量。下载请求不携带素材内容、项目信息或
  用户标识（除标准 HTTPS 请求本身）。
- 模型下好后推理全本地、离线可用；自动字幕/TTS/降噪/
  抠图/超分/稳定均不上传音频或画面。

### 手动检查更新（设置 > 版本）

- 触发方式：仅用户在设置 > 版本点击「检查更新」时，
  每次点击真实查询一次；**不**启动自动查、不定时查、
  结果不缓存冒充实时（页面显示真实的上次检查时间）。
- 去向：`GET https://api.github.com/repos/njunyu/Strandcut/releases/latest`，
  带 `User-Agent: Strandcut/<版本>` 与 GitHub JSON
  Accept 头，10 秒超时，TLS/代理口径与模型下载一致。
  请求不携带素材、项目信息或用户标识（除标准 HTTPS
  请求本身与上述 User-Agent 版本号）。
- 只查不装：仅比较最新发布标签与当前版本并展示结果
  （已最新/有新版/查询失败原因）；有新版时「打开下载页」
  在系统浏览器打开该 release 页（URL 限定本仓库
  releases 路径）。应用内不下载、不安装、不切换版本。

除此之外，应用不发起任何网络请求：无账号
登录、无素材云同步。新增网络访问须先更新本清单。

### 本地监听：自动化 MCP HTTP 服务器（默认关）

- 触发方式：设置 > 自动化里手动打开开关（偏好
  `mcp_enabled=1` 后，每次启动自动监听；关开关即停）。
  默认关闭，从未开启时不监听任何端口。
- 监听范围：只绑 `127.0.0.1`（地址不可改，端口可改，
  默认 7420），局域网与外网不可达。端点 `POST /mcp`，
  工具面与 stdio `strandcut mcp` 完全一致，使用独立
  项目会话，不动屏幕上打开的项目。
- 鉴权：每个请求必须带 `Authorization: Bearer <令牌>`；
  令牌首次开启时由操作系统随机源生成（32 字节），
  **明文存放在配置目录 `preferences.txt` 的
  `mcp_token=`**，与其它偏好同文件权限。能读到该文件
  并能访问本机回环接口的人即可驱动自动化会话（以你的
  文件权限运行，无沙箱，见 docs/mcp.md 安全边界）；
  设置页可随时生成新令牌，旧令牌立即失效。
- 防浏览器攻击：校验 `Host` 头只接受
  `127.0.0.1`/`localhost`，带 `Origin` 头的请求一律
  拒绝（防 DNS rebinding/CSRF）。
- 服务器不主动外连、不上报任何数据；请求内容只在本机
  进程内处理。

## 诊断包约束（若将来实现）

- 诊断包**不含素材内容**：不打包视频/音频/图片、字幕与
  标题文本、项目文件内容；至多含版本、平台、构建类型、
  错误码与脱敏后的日志（路径中的用户名等个人信息须脱敏）。
- 生成与发送都必须由用户显式操作；不自动上传。
- 本文更新并列明字段清单后，诊断包功能才可合并。

## 第三方组件

FFmpeg、whisper-cli、sherpa-onnx、ONNX Runtime 等本地
引擎以子进程/动态库形式在本机运行，不改变上述网络口径；
其许可与来源见 [NOTICE](../NOTICE)。用户自行配置的 MCP
客户端以操作者本人权限运行（无沙箱），见
[docs/mcp.md](mcp.md) 安全边界——把 Strandcut 配给某
客户端前，请确认信任该客户端。

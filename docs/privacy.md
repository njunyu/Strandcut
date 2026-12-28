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
| 语言偏好等配置 | 用户配置目录 `preferences.txt`（Windows `%APPDATA%\Strandcut`、macOS `~/Library/Application Support/Strandcut`、Linux `$XDG_CONFIG_HOME/strandcut` 或 `~/.config/strandcut`） | 简单 `key=value`（语言、吸附、日志级别、自动保存间隔/份数等） |
| AI 模型 | 用户数据目录 `models/`（Windows `%APPDATA%\Strandcut\models`、macOS `~/Library/Application Support/Strandcut/models`、Linux `$XDG_DATA_HOME/strandcut/models` 或 `~/.local/share/strandcut/models`；`STRANDCUT_MODELS_DIR` 可覆盖） | 用户确认后下载、SHA-256 校验、可随时删除；不随包分发 |
| 代理缓存 | 每用户缓存目录（Windows `%LOCALAPPDATA%\Strandcut\proxies`、macOS `~/Library/Caches/Strandcut/proxies`、Linux `$XDG_CACHE_HOME/strandcut/proxies`） | 可丢弃缓存，10GiB 上限 LRU 清理，界面可手动清理；导出永远用原素材 |
| AI 生成素材 | 项目旁 `<项目名>.strandcut-media/`；未保存项目为用户数据目录 `generated/` | 配音/降噪/抠图/超分/稳定产物；原素材文件永不改动 |
| 日志与诊断 | 现状：日志写 stderr / 状态栏，无持久化日志文件与诊断包功能 | 若将来加结构化日志/诊断包，须遵守下节约束并先更新本文 |

素材原文件只读引用（路径记录在项目文件中），编辑与 AI
处理都不改动原文件；换源操作可撤销。

## 网络访问清单（Network Access）

**仅一项**：用户显式确认后的 AI 模型下载。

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

除此之外，应用不发起任何网络请求：无更新检查、无账号
登录、无素材云同步。新增网络访问须先更新本清单。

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

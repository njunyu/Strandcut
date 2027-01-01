# Strandcut Agent Guidelines

本文件是面向 AI 编程代理的精简工程约束与索引。完整背景与人类贡献流程见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [docs/](docs/)。

> **仓库状态**：当前工作区 `E:\Strandcut` 为源码快照（无 `.git` 目录），`Cargo.toml` 版本为 `0.1.11`，Rust 工具链在 `rust-toolchain.toml` 中固定为 `1.101.0`（license: `AGPL-3.0-or-later`，务必保留 [NOTICE](NOTICE)）。

## 1. 架构与分层约束

Workspace 包含 7 个 crate，依赖严格单向向下：

| Crate | 职责 |
| :--- | :--- |
| `crates/strandcut-core` | 文档模型、类型化编辑命令（先校验、后应用、自带逆命令）、撤销/重做、项目读写。**零 FFmpeg、零 UI 依赖** |
| `crates/strandcut-media` | 媒体探测、解码、代理；默认子进程，`libav` feature 切换为链接式 libav* |
| `crates/strandcut-export` | MP4 导出；默认子进程拼接，`libav` 构建多轨逐帧合成 + libav 编码 |
| `crates/strandcut-ai` | 本地 AI 模型管理与管线（见 [docs/ai.md](docs/ai.md)） |
| `crates/strandcut-mcp` | MCP server 薄协议层（见 [docs/mcp.md](docs/mcp.md)） |
| `crates/strandcut-cli` | 命令行入口（`strandcut`） |
| `crates/strandcut-app` | Slint 桌面 GUI 壳层（`strandcut-app`） |

所有编辑操作必须走 `strandcut-core` 命令入口；GUI 与 MCP 共用同一层。

## 2. 开发环境与构建命令（Windows）

工具链与依赖安装在 `D:` 盘（用户环境变量已持久化，但新开的 PowerShell 子进程可能未继承 `FFMPEG_DIR` / `LIBCLANG_PATH`）：

- Rust：`D:\Rust\.rustup`、`D:\Rust\.cargo`（`1.101.0-x86_64-pc-windows-msvc`）
- FFmpeg shared dev：`D:\Tools\ffmpeg\ffmpeg-master-latest-win64-gpl-shared`
- LLVM / libclang：`D:\Tools\LLVM\LLVM\bin`
- AI 引擎：`D:\Tools\whisper-cpp\Release\whisper-cli.exe`、`D:\Tools\onnxruntime\onnxruntime-win-x64-1.32.0\lib\onnxruntime.dll`、`D:\Tools\sherpa-onnx\sherpa-onnx-v2.0.4-win-x64-shared-MT-Release\bin`

在 PowerShell 中运行 `--features libav` 相关命令前，需显式注入环境变量：

```powershell
$env:FFMPEG_DIR = "D:\Tools\ffmpeg\ffmpeg-master-latest-win64-gpl-shared"
$env:LIBCLANG_PATH = "D:\Tools\LLVM\LLVM\bin"
$env:PATH = "$env:FFMPEG_DIR\bin;$env:LIBCLANG_PATH;$env:PATH"
```

常用运行命令：

```powershell
cargo run -p strandcut-app --features libav
```

## 3. 必跑验证门禁

遵循默认构建与 `libav` 双构建原则（[ADR-0002](docs/adr/0002-libav-feature-dual-build.md)）。改动后按范围运行对应检查：

| 改动范围 | 必跑命令 |
| :--- | :--- |
| 任意 `.slint` / UI 改动 | `cargo test -p strandcut-app --test component_guard`、`cargo test -p strandcut-app --test single_entry_guard`、`cargo test -p strandcut-app --test ui_contract` |
| 基础组件契约 / token / 画廊改动 | `cargo test -p strandcut-app --test ui_contract`、`cargo test -p strandcut-app --test component_behavior`、`cargo check -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery`、`cargo test -p strandcut-app --features ui-gallery --test gallery_snapshots`（或 `scripts/gallery-regression.sh`） |
| `strandcut-app` 逻辑 / 布局改动 | `cargo test -p strandcut-app --lib` |
| 涉及媒体 / 导出 / `libav` / 应用编译 | 设置上方 env 后跑 `cargo check -p strandcut-app --features libav --bin strandcut-app` |
| 涉及 `strandcut-core` 等其他 crate | `cargo test -p <crate>`，必要时 `cargo fmt --all --check` |

若环境缺失外部二进制（如 `ffmpeg`），集成测试应按现有模式跳过，严禁假装通过。

## 4. UI / UX 与组件工程规范

- **唯一视觉 Token 源**：`crates/strandcut-app/ui/tokens.json`（每枚颜色带 role/usage/对比度配对）。`ui/theme.slint` 与 `docs/design-tokens.md` 由 `tests/ui_contract.rs` 严格生成并逐字节校验，禁止手改；所有颜色字面量仍只允许出现在 `theme.slint`（`component_guard` + `scripts/check-ui-tokens.sh` 强制，扫描根含 app.slint / gallery.slint / test-harness.slint）。保持暗黑单色系（Obsidian Monochrome），**不要引入蓝色强调色或大面积白色背景**。`text` role token 必须在 bg-window/bg-pane/bg-panel/bg-row/bg-button 全部 ≥ 4.5:1，`graphic` role 在声明的 `on` 表面 ≥ 3:1，门禁内建于 `cargo test`。
- **组件契约**：`crates/strandcut-app/ui/components/manifest.json` 是导出的基础件的机器可读契约（props 类型/方向/默认值、callbacks 参数、states、无障碍 role/attributes、stability），与 `ui/components/*.slint` 双向校验。改基础件必须同步 manifest：
  ```powershell
  $env:STRANDCUT_UPDATE_UI_CONTRACT = "1"
  cargo test -p strandcut-app --test ui_contract
  ```
  该命令同时重写 `theme.slint`、`docs/design-tokens.md`、`docs/components.md`、`ui/components/component-api.snapshot`。快照 diff 即 API 变更：新增型变更随改动重生成；删除/改名/类型默认值变更属破坏性变更，须在 `CHANGELOG.md` 记录（流程见 docs/ui-components.md）。新基础件必须进 manifest、`ui/gallery.slint`、无障碍声明与状态矩阵。
- **组件行为测试与画廊**：`tests/component_behavior.rs` 用 headless Slint 测试后端驱动 `ui/test-harness.slint` 包装件（属性/回调/指针/键盘/无障碍树）；状态画廊是独立 dev-only 二进制 `strandcut-ui-gallery`（`--features ui-gallery`，不进发布包）：
  ```powershell
  cargo run -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery
  ```
  像素基线（rest/hover/pressed/focus）由 `tests/gallery_snapshots.rs` 用软件渲染器离屏渲染 `ui/gallery-snapshot.slint` + 内置 Vera 字体（`ui/fonts/Vera.ttf.b64`）比对 `docs/gallery-baseline/`，`scripts/gallery-regression.sh --update` 重录。
- **组件复用与无障碍**：优先复用 `ui/components/widgets.slint` 中的基础组件（如 `KeyframeToggle`）与 `OverlayTextBox`。带 `TouchArea` 的自定义可交互组件必须声明 `accessible-role` 与 `accessible-label`（缺默认动作的按钮类控件要补 `accessible-action-default`）。
- **生成文档与索引**：生成物 `docs/design-tokens.md`、`docs/components.md` 勿手工编辑；组件工程记录见 `docs/component-engineering.md`，方案与拍板见 `docs/component-engineering-plan.md`。
- **单入口原则**：每项功能只保留一个主要 UI 归属地，新增/修改回调绑定需通过 `single_entry_guard`（见 [docs/command-registry.md](docs/command-registry.md)）。

## 5. 当前设计基线与禁止回退项

以下结构与交互为已定稿基线，**禁止擅自恢复**：

- **已移除的冗余模块**：`source-monitor.slint`（单监视器模式）、`marker-panel.slint`（标记面板）、旧 `settings-panel.slint`（已拆分为 `settings-cards.slint` / `settings-models.slint`）。
- **无边框单行顶栏**：`no-frame: true`，40px 单行 `TitleBar`（左 Logo + 首页/新建/打开/保存，右设置/导出/窗口控制），8 向边缘拖拽缩放由 Win32 `WM_NCLBUTTONDOWN` 实现。
- **统一删除交互**：已移除剪辑栏独立「波纹删除」按钮与 `Shift+Delete/Backspace` 快捷键；全局统一使用单个删除按钮（选中关键帧时删关键帧，否则删片段）。
- **关键帧交互**：使用面性实心菱形（`ui/icons/diamond.svg`），直接渲染在时间轴轨道上（位于 `140px` 左侧轨道头遮罩右侧），支持点击选中、横向拖拽移动（磁吸播放头）、`[` / `]` 步进、`Esc` 逐级取消选择（关键帧 → 片段）。
- **属性面板**：无顶部「属性」标题、无常驻分组标签页、无内层小标题；默认折叠（`inspector_section = -1`），点击功能后展开对应参数区。

## 6. 预览与导出 1:1 一致性规则

- 预览画面中的标题/字幕叠层（`OverlayTextBox`）必须挂载在按 `canvas-width / canvas-height` 等比适配的 `canvas-rect` 内（开启 `clip: true`），字号按 `canvas-rect.height / canvas-height` 缩放，拖拽偏移量以 `canvas-rect` 宽高归一化并叠加至 `clip.evaluated_at(playhead)`。
- 标题与字幕**默认无背景**（`box_background: false`, `background_color: None`），支持自定义背景色；`crates/strandcut-export/src/lib.rs` 中 `drawtext_filter` 必须同步应用 `offset_x` / `offset_y` 与 `background_color`（`libav_export.rs` 的 `prerender_title` 保持 `0.0`，避免与逐帧 `composite()` 重复叠加偏移）。

## 7. 工程红线与双语要求

- **明确报错**：不支持或某构建缺失的功能必须明确提示用户，严禁静默丢弃效果、静默替换或保留无效果的假按钮。
- **双语（i18n）**：所有新增 UI 文案与状态提示均需同时支持中英文，术语对齐 [docs/i18n-glossary.md](docs/i18n-glossary.md)。
- **覆盖率**：业务代码目标行覆盖率 ≥ 95%，只允许排除 Slint 生成代码、`main` 薄入口及平台胶水（见 [CONTRIBUTING.md](CONTRIBUTING.md)）。

## 8. 文档索引

- 文档总索引（当前参考 / 历史方案 / 生成物）：[docs/README.md](docs/README.md)
- 当前 UI 布局与交互基线：[docs/ui-layout.md](docs/ui-layout.md)
- 贡献流程与覆盖率：[CONTRIBUTING.md](CONTRIBUTING.md)
- 组件工程规范：[docs/component-engineering.md](docs/component-engineering.md)
- 组件工程 2.0 方案与执行记录：[docs/component-engineering-plan.md](docs/component-engineering-plan.md)
- 组件 API 参考（生成）：[docs/components.md](docs/components.md)
- 设计 Token 与对比度（生成）：[docs/design-tokens.md](docs/design-tokens.md)
- 入口归属与命令注册表：[docs/command-registry.md](docs/command-registry.md)
- UI 组件与 Token 规范：[docs/ui-components.md](docs/ui-components.md)
- 质量与测试口径：[docs/quality.md](docs/quality.md)
- 架构决策记录：[docs/adr/README.md](docs/adr/README.md)

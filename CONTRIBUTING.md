# 贡献指南（Contributing）

感谢关注 Strandcut——本地优先、无水印、无账号的开源视频剪辑器，
AGPL-3.0-or-later（见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)）。
本文是开发与提交的工程规范；发布流程见
[docs/release.md](docs/release.md)，隐私口径见
[docs/privacy.md](docs/privacy.md)，架构决策记录见
[docs/adr/](docs/adr/README.md)。

> **仓库状态（如实说明）**：截至 2026-12-28，本项目尚无远程仓库、
> 未公开发布。下文涉及 GitHub 的流程（Issue、PR、CODEOWNERS、
> Dependabot、分支保护）均为**待建仓**后生效的预置配置，建仓前
> 请勿假设这些渠道已可用。版本号为 `0.1.0` 且未发布
> （见 [CHANGELOG.md](CHANGELOG.md)）。

## 仓库结构

Rust workspace，7 个 crate，依赖单向向下：

| Crate | 职责 |
|---|---|
| `crates/strandcut-core` | 文档模型、编辑命令与撤销/重做、项目文件读写。零 FFmpeg、零 UI 依赖 |
| `crates/strandcut-media` | 媒体探测、解码、代理；默认子进程实现，`libav` feature 切链接式 libav* |
| `crates/strandcut-export` | MP4 导出；默认子进程拼接，`libav` 构建多轨逐帧合成 + libav 编码 |
| `crates/strandcut-ai` | 本地 AI：模型目录/下载管理与六个本地管线（见 [docs/ai.md](docs/ai.md)） |
| `crates/strandcut-mcp` | MCP server 薄协议层（见 [docs/mcp.md](docs/mcp.md)） |
| `crates/strandcut-cli` | 命令行入口，二进制名 `strandcut` |
| `crates/strandcut-app` | Slint GUI 壳层，二进制名 `strandcut-app` |

所有编辑走 `strandcut-core` 的类型化命令（先校验、后应用、自带
逆命令），GUI 与 MCP 共用同一入口。新功能先想清楚它属于哪一层：
核心层不得引入 FFmpeg 或窗口依赖。

## 开发环境

- **Rust**：`rust-toolchain.toml` 固定 `stable` 通道（含 rustfmt、
  clippy 组件），workspace 声明 `rust-version = "1.93"`。
  Windows 目标为 MSVC 版（`x86_64-pc-windows-msvc`）+ Visual Studio
  C++ 构建工具；骨架代码跨平台，Linux 上可构建测试（目标平台为
  Windows x86_64 桌面，macOS/Linux/Android 后置）。
- **FFmpeg（运行时）**：默认构建调用系统 `ffmpeg` / `ffprobe`
  子进程做探测、抽帧、代理与导出，需 FFmpeg 7+ 在 `PATH` 中
  （Windows 可放 exe 同目录）。缺失时相关测试自动跳过，功能明确
  报错——不许静默降级。
- **libav 可选依赖（仅 `--features libav` 构建）**：FFmpeg 开发库
  + libclang（bindgen）。Ubuntu：
  `libavcodec-dev libavformat-dev libavutil-dev libswscale-dev
  libswresample-dev libclang-dev pkg-config libasound2-dev`
  （24.04 为 FFmpeg 6.1）；Windows 用 BtbN `win64-gpl-shared`
  共享构建并设置 `FFMPEG_DIR` 指向含 `include`/`lib`/`bin` 的
  根目录，另需 LLVM/libclang。详见 README「媒体层两种实现」与
  「Windows 构建说明」。注意：Windows/BtbN 路径目前只有 CI 配置，
  尚未实机验证（CI 亦未实跑），贡献涉及该路径的改动请在 PR 中
  明说验证到哪一步。

## 构建与测试命令

两种 feature 组合都要过——这是本项目的硬规矩（双构建，
见 [ADR-0002](docs/adr/0002-libav-feature-dual-build.md)）：

```sh
# 默认构建（ffmpeg 子进程，无 FFmpeg 开发库依赖）
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# libav 构建（进程内 libav 解码/合成/编码，需开发库，见上）
cargo test --workspace --features libav
cargo clippy --workspace --all-targets --features libav -- -D warnings

# 格式与 UI token 门
cargo fmt --all --check
scripts/check-ui-tokens.sh
```

- 改了 UI（`.slint` 文件）必须跑 `scripts/check-ui-tokens.sh`：
  颜色字面量只许出现在 `ui/theme.slint`（规范见
  [docs/ui-components.md](docs/ui-components.md)）。
- 新增 GUI 入口先查 docs/command-registry.md 入口归属表：
  每项功能只有一个归属地，同动作不再加第二个按钮；
  改了 UI 绑定跑 `scripts/check-single-entry.sh`（同一
  回调在 ui/ 多处绑定即报错，Rust 守卫测试同规则随
  `cargo test` 在 CI 跑）。
- 测试数以本地 `cargo test` / CI 输出为准，本文不写死数字，
  避免过期。
- 新功能要带测试：core 命令、几何/约束计算等纯函数优先无头单测；
  涉及 ffmpeg 的集成测试在 ffmpeg 缺失时跳过（沿用现有模式），
  不许因为环境缺失而假装通过。
- 功能做不到或某构建不支持时**明确报错**，绝不静默丢效果、静默
  替换或放假按钮（例如默认构建导出含关键帧/转场/特效的项目时
  报错提示改用 libav 构建）。这是既有产品规矩，贡献同样适用。

## 覆盖率规范（Coverage）

- **目标**：单元测试行覆盖率 **≥ 95%**，工具为
  [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov)。
- **当前基线**：**96.09%**（2026-12-28 实测，默认构建，
  `scripts/coverage.sh`；首次基线 61.16% 全量 / 73.4% 排除
  入口后，同日补测提升，94.04% 后再补错误/边界路径达标）。
  分 crate：ai 92.3%、app（除 main）98.4%、cli 95.5%、
  core 98.7%、export 98.2%、mcp 97.0%、media 98.4%。
  门禁下限（ratchet floor）现为 95%，只升不降。剩余缺口
  主要是需真实模型+ONNX Runtime 的 matte/upscale 推理
  成功路径（环境门控 e2e 覆盖）与平台 cfg 分支。
- **门禁只升不降**：每次提高基线后不得回退；新代码原则上应把
  覆盖率维持在 95% 以上。达不到时在 PR 中说明原因与补测计划，
  由维护者决定是否接受，不得私自调低门禁。
- **排除清单原则**：只许排除以下三类，且**逐条写明理由**：
  1. Slint 生成代码（`slint-build` 产物）；
  2. `main` 入口（`crates/*/src/main.rs` 的薄入口部分）；
  3. 平台胶水（窗口/设备/系统调用的薄封装，无法无头测试的部分）。
  **业务代码不许排除**：命令层、几何/约束、合成/混音、解析器、
  协议层等一律计入。新增排除项必须在 PR 中单独列出路径与理由，
  并同步更新本文或覆盖率配置中的排除清单注释。
- 本地：`scripts/coverage.sh`（libav 口径加
  `STRANDCUT_COVERAGE_LIBAV=1`，需 libav 环境）；CI 有 coverage
  job（配置状态，待建仓实跑）。排除清单与逐条理由见脚本头注释。

## 提交规范（Commits）

采用 Conventional Commits 风格：

```
<type>(<scope>): <简述>

<正文：为什么改、影响面、验证方式>
```

- `type`：`feat` / `fix` / `docs` / `refactor` / `test` / `chore` /
  `ci` / `perf` 等；`scope` 用 crate 或领域名（如 `core`、`app`、
  `mcp`、`ai`、`export`）。
- 简述用祈使句、说清做了什么；正文写验证方式与未验证项
  （如「Windows 未实机验证」），不要只写「修复问题」。
- 一个提交做一件事；改行为与改格式分开提交。

### 贡献许可：CLA vs DCO（待决策）

> **待决策**：外部贡献采用 CLA（贡献者许可协议）还是 DCO
> （Developer Certificate of Origin）尚未定案，README 亦如此
> 标注。本文流程先按 **DCO 草案**书写，定案后可切换。

| | DCO | CLA |
|---|---|---|
| 形式 | 每提交加 `Signed-off-by: 姓名 <邮箱>`，声明有权按项目许可贡献 | 贡献者签署协议（通常经机器人/表单），授予项目更宽的权利 |
| 摩擦 | 低：`git commit -s` 即可 | 高：首次贡献多一道签署流程 |
| 权利面 | 贡献按 AGPL-3.0-or-later 进入项目，项目无额外权利 | 可约定再许可、双许可等额外权利（视协议文本） |
| 适用 | 纯社区 AGPL 项目常见选择 | 需要保留商业双许可等选项时考虑 |

DCO 草案流程（当前按此执行，定案后更新本文）：

```sh
git commit -s -m "feat(core): ..."
# 自动追加：Signed-off-by: Your Name <you@example.com>
```

签署即表示你确认 [DCO 1.1](https://developercertificate.org/)
全文：该贡献是你原创或有权按项目许可提交。姓名/邮箱须为真实
可联系的身份（可用常用笔名，但须能对应到你本人）。
若最终改采 CLA，已按 DCO 提交的贡献处理方式将在定案时一并说明。

## 双语要求（i18n）

- 界面支持简体中文与英文。**新 UI 文案必须中英同步**：文案表在
  `crates/strandcut-app/src/i18n.rs`，每 key 中英同行、占位符
  `{0}`/`{1}` 一致，有单测守完整性，缺译文回退英文只是兜底，
  不是允许只写一种语言。
- 术语译法以 [docs/i18n-glossary.md](docs/i18n-glossary.md) 为准；
  新术语先在术语表登记再进文案表。
- 纯图标按钮的 tooltip 同样双语（名称 + 快捷键），且同一文本为
  无障碍标签。
- 未覆盖范围（如实）：CLI 输出、ffmpeg/libav/操作系统原始错误
  文本保留原文；用户自命名的轨道/片段/项目名不翻译。新增文案
  若落在未覆盖面，PR 中说明。

## 图标、模型与第三方许可登记

- **先核实许可再用**：任何第三方件（crate、图标、字体、引擎、
  模型权重）引入前核实开源许可与 AGPL-3.0-or-later 的兼容性，
  并在 [NOTICE](NOTICE) 登记：名称、来源 URL、许可、用途、
  分发方式。`deny.toml` 的许可白名单与 NOTICE 对照维护，
  新增许可种类须同步两处并说明来源。
- **图标**：只用开源图标（现为 Lucide，ISC，个别源自 Feather
  为 MIT），仅 vendor 实际用到的 SVG 到
  `crates/strandcut-app/ui/icons/` 并保留其 LICENSE；
  不复制 Concat 或其他产品的图标/品牌素材。
- **AI 模型**：权重**不进仓库、不随包分发**，用户确认后从官方源
  下载、SHA-256 校验（见 [docs/ai.md](docs/ai.md) 与
  [ADR-0003](docs/adr/0003-ai-models-user-downloaded.md)）。
  新增模型须在模型目录钉死官方源、大小与 SHA-256，并在 NOTICE
  登记权重许可；下载前必须经用户确认，不许自动下载。
- **品牌边界**：Strandcut 自有名称与品牌；参考 Concat 源码写规格
  的路线与边界见 [ADR-0001](docs/adr/0001-agpl-own-code-route.md)，
  不照抄代码、不 fork、不碰其名称/logo/图标素材。

## PR 流程（待建仓）

> 以下流程在远程仓库建立后生效；建仓前以本文规范准备提交即可。

1. 从 `main` 切分支，分支名建议 `<type>/<简述>`。
2. 自查：两种构建的 test + clippy、fmt、token 脚本（见上）；
   新文案双语、新第三方件登记 NOTICE、覆盖率不低于基线。
3. 开 PR 时填模板（[.github/PULL_REQUEST_TEMPLATE.md](.github/PULL_REQUEST_TEMPLATE.md)）：
   变更说明、验证方式、未验证项、许可/登记影响。
4. CI 必须全绿（默认 + libav 两构建；Windows 腿待建仓后实跑）。
5. 维护者审查；涉及许可、模型、协议兼容、项目文件格式的改动
   需在 PR 中显式讨论，必要时新增 ADR（见
   [docs/adr/README.md](docs/adr/README.md)）。
6. 合并方式与分支保护规则待建仓时定案并回填本文。

## 行为准则与安全报告

- 社区行为准则见 [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)
  （联系方式待决策占位）。
- 安全漏洞不要开公开 Issue，按 [SECURITY.md](SECURITY.md) 报告
  （报告渠道待决策占位）。

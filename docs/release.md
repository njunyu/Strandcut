# 发布工程（Release Engineering）

本文定义 Strandcut 的版本、产物与发布流程。现状（如实）：
`0.1.11` 已于 2026-12-29 发布（0.1.1 同日首个正式版，0.1.0 为开发里程碑）；远程仓库 njunyu/Strandcut，
CI（Windows+Ubuntu）全绿；Linux tarball 已本机跑通，
Windows zip 打包脚本与 release workflow 已备（见
[packaging-windows.md](packaging-windows.md)），签名方案
未定，占位符集中列在文末。

## 版本规则（Versioning，用户 2026-12-28 定）

**保持 0.1.0 起步，末位每发一版 +1，到 100 进中间位**：
0.1.0 → 0.1.1 → … → 0.1.99 → 0.2.0 → 0.2.1 …，中间位
同理到 100 进首位（0.99.99 → 1.0.0）。每发一版（含修复版）
末位必 +1，不跳号、不复用；破坏性变更在发布说明中显式
列出（不靠版本号区分）。

兼容性口径参考 [Semantic Versioning 2.0.0](https://semver.org/lang/zh-CN/)
的 0.x 约定：

| 阶段 | minor（0.**X**.0） | patch（0.x.**Y**） |
|---|---|---|
| 0.x（当前） | 可含破坏性变更（功能、CLI、项目文件格式、MCP 工具面），必须在发布说明中显式列出 | 仅修复与不破坏兼容的改进 |
| 1.0 起 | 仅新增向后兼容功能 | 仅修复 |
| 1.0 起的 major | 破坏性变更才升 major | — |

- 预发布后缀用 `-alpha.N` / `-beta.N` / `-rc.N`；预发布版
  不承诺任何兼容性。
- **版本号单一来源**：根 `Cargo.toml` 的
  `[workspace.package] version`，各 crate 以
  `version.workspace = true` 引用。发版只改这一处，
  并同步 [CHANGELOG.md](../CHANGELOG.md) 的版本条目与日期；
  禁止在代码/文档里另写一份版本号（MCP `serverInfo.version`
  等运行时上报应取自 crate 版本，而非硬编码字符串——
  如发现硬编码，按缺陷处理）。
- git tag 形式 `v<version>`（如 `v0.1.0`），tag 打在发布提交上。

### 另有版本策略的两个面

- **项目文件格式**（`.strandcut.json`）：与应用版本解耦。
  现状为 serde 字段 + `serde default` 向后兼容旧文件
  （新字段缺省填充、默认值不写出）。正式的格式版本号字段、
  迁移策略与「新版打开旧文件 / 旧版打开新文件」的承诺，
  待专门文档定案：`docs/project-format.md`（占位，待写）。
  在此之前，破坏旧项目文件可读性的变更必须在 CHANGELOG
  与发布说明中显式声明，并提供迁移路径或明确说明无迁移。
- **MCP 工具面**：工具名稳定、参数只增不改等策略见
  [docs/mcp-versioning.md](mcp-versioning.md)；破坏性变更
  按该文流程走，并与应用 minor 版本对齐声明。

## 产物命名规范（Artifacts）

目标平台 Windows x86_64 桌面优先；Linux 包为后续。
命名统一小写、连字符分隔：

```
strandcut-<version>-windows-x86_64-setup.exe      # Windows 安装程序（MVP）
strandcut-<version>-windows-x86_64.zip            # Windows 便携包（当前交付形式）
strandcut-<version>-linux-x86_64.tar.gz           # Linux 包（后置）
strandcut-<version>-SHA256SUMS.txt                # 校验和清单
strandcut-<version>-sbom.spdx.json                # SBOM（见下）
```

- 包内 GUI 可执行文件发布名为 `strandcut.exe`
  （开发期为 `strandcut-app`，与 CLI 的 `strandcut` 区分；
  安装包阶段改名，见 README）。CLI 与 GUI 同名冲突的
  最终布局（子命令合并或并列二进制）在首个安装包定案时
  写回本文。
- 随包组件（FFmpeg DLL/二进制、whisper-cli、sherpa-onnx、
  ONNX Runtime 等）逐项附许可声明；FFmpeg GPL 构建须满足
  GPL 义务（对应源码获取方式 + 声明，见 NOTICE）。
  **AI 模型权重永不随包**（用户确认后下载，见 docs/ai.md）。
- `.msi` 安装包随 P1 补齐（README 路线），届时命名
  `strandcut-<version>-windows-x86_64.msi`。

## 发布说明模板（Release Notes Template）

```markdown
# Strandcut <version>（<YYYY-MM-DD>）

## 亮点
- <一句话一条，本版最重要的 3–5 项>

## 新增 / 变更 / 修复
- <按 CHANGELOG 对应版本条目展开>

## 破坏性变更（0.x minor 如有）
- <项目文件格式 / CLI / MCP 工具面的不兼容变更与迁移方式>

## 已知限制
- <如实列：未验证平台、引擎打包状态、AI 质量边界等>

## 下载与校验
| 文件 | SHA-256 |
|---|---|
| strandcut-<version>-windows-x86_64-setup.exe | <hash> |

校验：下载 SHA256SUMS.txt 后比对（PowerShell:
`Get-FileHash <文件> -Algorithm SHA256`）。
未签名包会被 SmartScreen 拦截，处理步骤见下（签名定案后更新）。

## 许可
AGPL-3.0-or-later；第三方声明见包内 NOTICE。
```

## 校验和与签名（Checksums & Signing）

- **SHA-256 校验和**：每个发布产物计算 SHA-256，汇总到
  `strandcut-<version>-SHA256SUMS.txt` 随产物一同发布，
  发布说明中同步列出。校验和生成应由发布脚本自动完成，
  不许手抄。
- **Windows 代码签名 / SmartScreen**（待决策）：未签名包会被
  SmartScreen 拦截（开启 Smart App Control 时直接拒绝）。
  候选方案：
  | 方案 | 说明 |
  |---|---|
  | OV 代码签名证书 | 需企业/个人验证，SmartScreen 信誉随下载量积累 |
  | EV 代码签名证书 | 硬件令牌保管，SmartScreen 信誉建立更快，成本更高 |
  | Azure Trusted Signing | 微软云签名服务，按订阅计费，资格与区域限制需核实 |
  | 暂不签名 | 仅校验和 + 发布说明写明拦截处理步骤；不适合面向普通用户公开发布 |
  占位符：`WINDOWS_SIGNING_DECISION`（首次公开发布前定案，
  README 亦如此承诺）。定案前发布说明必须写明未签名与
  校验和核对步骤。
- **Linux 包签名**（后置）：若发布 `.deb`/`.rpm`/AppImage，
  采用对应生态的签名方式（仓库 GPG 签名 / AppImage 签名），
  密钥保管与轮换策略在首个 Linux 包发布前定案：
  `LINUX_SIGNING_DECISION`（占位）。

## SBOM（软件物料清单）

- 每个发布版附 SBOM，覆盖 Rust 依赖（Cargo.lock）与随包
  第三方二进制（FFmpeg、whisper-cli、sherpa-onnx、
  ONNX Runtime 等，含版本与许可）。
- 生成脚本由协调者提供：`scripts/sbom.sh`（本文只引用，
  不在此定义其实现）；产物命名见上
  `strandcut-<version>-sbom.spdx.json`。
- SBOM 与 `deny.toml`（cargo-deny 许可/漏洞门禁）、NOTICE
  三者口径一致：新增依赖/组件时三处同步更新。

## 发布流程（草案，待建仓后固化为 CI）

1. 确认主线两种构建（默认 + libav）test/clippy/fmt/token
   脚本全绿；覆盖率不低于基线（见 CONTRIBUTING）。
2. 更新 `workspace.package.version` 与 CHANGELOG（版本条目
   补日期、Unreleased 清空归档）。
3. 复核 NOTICE：第三方版本、FFmpeg 构建配置与 GPL 义务、
   模型目录哈希未被无意改动。
4. 构建发布产物（release profile：fat LTO + strip），
   在干净环境（Windows 干净虚拟机）做安装/启动/主线冒烟；
   未做到的验证如实写进发布说明「已知限制」。
5. 生成 SHA256SUMS 与 SBOM；按签名决策签名（定案后）。
6. 打 tag `v<version>`，发布产物与发布说明。
7. 发布后验证下载链接与校验和可复现。

## 回滚策略（Rollback）

- **坏版本下架**：发现严重问题（数据损坏、安全漏洞、
  无法启动）时，先在发布页标注该版本撤回并说明原因，
  保留校验和记录以便已下载用户核对；不静默替换同名产物
  （同版本号产物内容永不变更，修复一律发新 patch 版）。
- **用户回退**：发布说明给出上一可用版本链接；项目文件
  格式如在坏版本中被迁移，须说明回退后旧版能否打开
  （格式策略见上占位文档定案前，逐版说明）。
- **安全修复**：按 [SECURITY.md](../SECURITY.md) 流程，
  0.x 仅最新版修复；回滚不替代安全补丁版。

## 待决策占位汇总

| 占位符 | 事项 |
|---|---|
| `docs/project-format.md` | 项目文件格式版本号与迁移策略（待写） |
| `WINDOWS_SIGNING_DECISION` | Windows 代码签名方案（首次公开发布前） |
| `LINUX_SIGNING_DECISION` | Linux 包签名方案（首个 Linux 包前） |
| （建仓） | 发布渠道、CI 发布流水线、分支保护（待建仓） |

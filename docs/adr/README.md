# 架构决策记录（Architecture Decision Records）

本目录记录 Strandcut 的重要架构与路线决策：为什么这样选、
放弃了什么、代价是什么。目的是让后来者（包括未来的自己）
不必从代码里反推意图，也避免无意中推翻已权衡过的决定。

## 索引

| 编号 | 标题 | 状态 | 日期 |
|---|---|---|---|
| [0001](0001-agpl-own-code-route.md) | AGPL 自有代码路线：参考 Concat 源码写规格，非 fork，品牌独立 | accepted | 2026-12-28 |
| [0002](0002-libav-feature-dual-build.md) | libav feature 门控双构建 | accepted | 2026-12-28 |
| [0003](0003-ai-models-user-downloaded.md) | AI 模型不打包：用户确认后下载 + SHA-256 校验 | accepted | 2026-12-28 |
| [0004](0004-mcp-thin-protocol-layer.md) | MCP 自写薄协议层、双时代兼容 | accepted | 2026-12-28 |
| [0005](0005-ui-components-theme-tokens-icons.md) | UI 组件化 + theme token + 纯图标工具栏 | accepted | 2026-12-28 |

注：0001–0005 为 2026-12-28 回填的历史决策（决策本身作出于
2026-12-27 的开发过程中），日期记回填日，背景中注明。

## 流程

1. **何时写 ADR**：影响多个 crate 的结构决策、许可/分发路线、
   协议与格式兼容承诺、引入或拒绝重要第三方件、推翻既有 ADR。
   日常实现细节不写。
2. **编号**：四位递增（`NNNN-英文短横线标题.md`），不复用、
   不删除；被推翻的 ADR 状态改为 `superseded by NNNN` 并保留。
3. **状态**：`proposed`（提案讨论中）→ `accepted`（已采纳）；
   `rejected`（已否决，保留理由）；`superseded by NNNN`。
4. **评审**：ADR 随实现 PR 一同提交或先于实现单独提交；
   维护者确认后状态置 `accepted` 并更新本索引。
5. **不可变**：已 accepted 的 ADR 正文不改写历史；决策变化
   写新 ADR 并互相链接。仅错别字/链接修复可直接改。

## 模板

```markdown
# NNNN. <标题>

- 状态：proposed | accepted | rejected | superseded by NNNN
- 日期：YYYY-MM-DD

## 背景（Context）

<问题、约束、候选方案及各自代价。写清当时知道什么、
不知道什么；涉及许可/第三方时注明核实日期与来源。>

## 决策（Decision）

<选了什么，边界在哪，明确不做什么。>

## 后果（Consequences）

<正面后果、负面代价、后续义务与未验证项。如实写，
不把配置写好说成已实测。>
```

# 文档索引（docs）

最近整理：2027-01-02。`docs/` 下文档按用途分为「当前规范/参考」
与「历史方案记录」；生成物禁止手改。修改代码时先读对应当前参考，
历史方案仅用于理解决策背景。

## 当前规范与参考

| 文档 | 内容 |
| --- | --- |
| [ui-layout.md](ui-layout.md) | 当前窗口/页面/工作区布局、交互基线与已移除模块 |
| [ui-components.md](ui-components.md) | UI 组件与 token 规范、组件治理（stability/破坏性变更/弃用）、std-widgets 用法 |
| [components.md](components.md)（生成） | 基础组件 API 参考（由 `ui/components/manifest.json` 生成） |
| [design-tokens.md](design-tokens.md)（生成） | 设计 token 表与对比度审计（由 `ui/tokens.json` 生成） |
| [component-engineering.md](component-engineering.md) | 组件工程化验收报告、守卫、量测与剩余缺口 |
| [component-engineering-plan.md](component-engineering-plan.md) | 组件工程 2.0 方案与执行记录 |
| [accessibility.md](accessibility.md) | 键盘操作、无障碍语义、对比度口径与缺口 |
| [command-registry.md](command-registry.md) | 命令注册表、快捷键编辑器、入口归属表 |
| [i18n-glossary.md](i18n-glossary.md) | 中英术语表（与 `src/i18n.rs` 对齐） |
| [editing.md](editing.md) | 标记、穿梭、波纹编辑、History 等编辑手感与语义 |
| [color-audio.md](color-audio.md) | 调色/示波器/混音/响度/效果浏览器 |
| [timeline-media.md](timeline-media.md) | 时间线媒体管线（缩略图/波形/代理/帧调度） |
| [ai.md](ai.md) | 本地 AI：模型目录、许可、各功能管线与前置条件 |
| [mcp.md](mcp.md) / [mcp-versioning.md](mcp-versioning.md) | MCP 接口与版本兼容策略 |
| [project-format.md](project-format.md) | 项目文件格式与兼容规则 |
| [recovery.md](recovery.md) | 自动保存与崩溃恢复 journal |
| [privacy.md](privacy.md) | 本地优先与数据出站边界 |
| [performance.md](performance.md) | 性能预算与基准命令 |
| [pinned-versions.md](pinned-versions.md) | 依赖/工具/引擎钉版策略 |
| [packaging-windows.md](packaging-windows.md) / [packaging-linux.md](packaging-linux.md) / [release.md](release.md) | 打包与发布流程 |
| [quality.md](quality.md) | 属性测试、模糊测试口径与质量门禁补充 |
| [adr/README.md](adr/README.md) | 架构决策记录索引（ADR-0001..0005） |

## 历史方案与审计记录（已落地或部分过时）

以下文档记录当时的方案、裁决与实测数据，保留作决策依据；
其中的旧文件名/旧交互（如 `source-monitor`、`marker-panel`、
`settings-panel`、独立波纹删除按钮）不再是当前基线，当前状态
以 [ui-layout.md](ui-layout.md) 与 [AGENTS.md](../AGENTS.md) 为准。

| 文档 | 状态 |
| --- | --- |
| [home-project-list-plan.md](home-project-list-plan.md) | 已实现（2026-12-29） |
| [settings-page-plan.md](settings-page-plan.md) | 批 1–4 已实现（2026-12-29），当前为设置全页 |
| [single-entry-plan.md](single-entry-plan.md) | 批 1–4 已实现（2026-12-29），入口归属表以 command-registry.md 为准 |
| [component-library-plan.md](component-library-plan.md) | 批 1/2/3 完成，slint-kit 试点关闭 |
| [audio-separation-plan.md](audio-separation-plan.md) | 已实现（2026-12-29） |
| [filmcraft-study.md](filmcraft-study.md) | 研读记录（借鉴设计，自有实现） |
| [filmcraft-adaptation.md](filmcraft-adaptation.md) | 适配方案；多数已落地，布局相关以 ui-layout.md 为准 |
| [feature-audit.md](feature-audit.md) | 2026-12-28 审计原文 + 后续复核注记 |

## 目录

- [visual-baseline](visual-baseline/)：应用级 Xvfb 像素基线（16 张
  场景的 `.png.b64`，由 `scripts/visual-regression.sh` 比对/重录）。
- [gallery-baseline](gallery-baseline/)：组件状态板像素基线
  （`gallery-{rest,hover,pressed,focus}.png.b64`，由
  `tests/gallery_snapshots.rs` / `scripts/gallery-regression.sh` 比对/重录）。

# 0005. UI 组件化 + theme token + 纯图标工具栏

- 状态：accepted
- 日期：2026-12-28（回填；决策随 UI 组件化落地于 2026-12-27）

## 背景（Context）

Slint GUI 初期是单文件布局；工作区结构落定（固定三栏 +
时间线工具条 + 覆盖面板 + 双语 tooltip）后，界面规模继续
增长：颜色字面量散落、控件重复实现、改一处漏一处。
工具栏形态上，带文字按钮占宽且与专业剪辑器的纯图标形态
不一致；但纯图标若无 tooltip 与无障碍标签，可发现性差。
图标素材必须开源且许可可再分发（ADR-0001 边界）。

## 决策（Decision）

- **组件化拆分**（规范见 docs/ui-components.md）：
  `app.slint` 只做装配（窗口、Rust 侧 property/callback
  API、键盘、pane 接线）；布局在 `ui/panes/`，可复用控件
  在 `ui/components/`，视图模型在 `ui/types.slint`。
  接口约定 properties in、callbacks out，名称与
  MainWindow API 逐字一致。
- **theme token**：颜色/间距/圆角/字号/图标尺寸全部进
  `ui/theme.slint` 的 `Theme` global；**颜色字面量只许
  出现在 theme.slint**（`transparent` 除外），由
  `scripts/check-ui-tokens.sh` 守门。需要新视觉值先加
  token，不复用语义不同的旧 token。
- **纯图标工具栏**：标题栏与剪辑工具栏（及传输条）纯图标，
  导出以主按钮色区分；每个图标按钮带双语 tooltip
  （名称 + 快捷键），同一文本为无障碍标签；素材库/检查器
  行保留图标+文字（内容列表与属性编辑器，不是工具栏）。
- **图标来源**：Lucide（ISC，个别源自 Feather 为 MIT），
  仅 vendor 实际用到的 SVG 到 `ui/icons/` 并附 LICENSE、
  登记 NOTICE，渲染时 `Image.colorize` 按 token 着色；
  不复制其他产品图标资产。
- 文案全部走 i18n 表（`t-*` 属性），术语见
  docs/i18n-glossary.md；UI 改动以 Xvfb 截图（中英双语）
  验证。

## 后果（Consequences）

- 正面：视觉决策单点维护、换肤/调色只改 token；pane 与
  组件可独立演进；纯图标形态与工作区布局一致且 tooltip
  兼顾可发现性与无障碍；图标许可干净。
- 代价：`app.slint` 的扁平 property/callback 声明清单
  天然很长（装配例外）；新增控件要先想 token 与组件归属，
  短期比随手写慢。
- 义务：改 UI 必跑 token 脚本；新图标只在按钮实际使用时
  vendor 并登记；新文案双语同步（CONTRIBUTING）。

## 后续实现更新（2027-01-02）

本 ADR 的决策不变；以下实现细节已被后续批次更新，当前口径
以所引文档为准：

- **设计 token 单源化**：`ui/tokens.json` 成为唯一数据源，
  `ui/theme.slint` 与 `docs/design-tokens.md` 由
  `tests/ui_contract.rs` 严格生成并逐字节校验，对比度门禁
  （文字 4.5:1 / 图形 3:1）内建于 `cargo test`；颜色字面量
  仍只允许出现在 `theme.slint`，由 `component_guard` 与
  `scripts/check-ui-tokens.sh` 强制。详见
  [component-engineering.md](../component-engineering.md) §8。
- **组件契约化**：新增 `ui/components/manifest.json`、生成
  API 文档 `docs/components.md`、API 快照
  `ui/components/component-api.snapshot`，基础件行为测试
  （`tests/component_behavior.rs`）与 dev-only 组件状态画廊
  `strandcut-ui-gallery`（`--features ui-gallery`）。
- **tooltip 实现**：已改用 Slint 1.19 内置 `Tooltip` 元素
  （指针输入透传、无悬停闪烁）；早期自绘 `PopupWindow`
  tooltip 已移除，不要再引入。详见
  [ui-components.md](../ui-components.md)「Icon-only toolbars」。
- **布局**：固定工作区骨架（非可停靠树），当前页面与面板
  结构见 [ui-layout.md](../ui-layout.md)。

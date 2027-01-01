# UI 布局参考（当前基线）

本文描述 Strandcut 桌面端（`crates/strandcut-app`，Slint）当前
的窗口与工作区结构。交互与视觉基线以
[AGENTS.md](../AGENTS.md) §5、[ui-components.md](ui-components.md)
和实际 UI 源码为准；历史模块已移除，不要恢复（见文末）。

## 顶层页面

`MainWindow.page` 三种状态，切页不丢编辑状态：

| page | 页面 | 说明 |
| --- | --- | --- |
| 0 | 首页 `panes/home-pane.slint` | 左栏新建/打开 + 底部真实链接；右栏最近项目卡片网格（封面/时长/名称/相对时间/分辨率）；恢复横幅在首页与编辑器共用同一组件 |
| 1 | 编辑器 | 见下文 |
| 2 | 设置全页 `panes/settings-page.slint` | 九分类：通用 / 外观 / 快捷键 / 转录器 / 语音 / 增强 / 自动化 / 版本 / 关于；从首页左栏、编辑器顶栏齿轮或 `Ctrl+,` 进入，`Esc`/`×`/`Ctrl+,` 返回来源页，分类跨重启记忆（`settings_category=`） |

## 无边框单行顶栏（40px）

`no-frame: true`，`panes/title-bar.slint` 高度 40px，背景与窗口同
token（`Theme.bg-window`），Windows 下由 Win32 `WM_NCLBUTTONDOWN`
处理 8 向边缘拖拽缩放与 DWM 标题色融合：

- 左：Strandcut logo + 品牌名、分隔线、首页 / 新建 / 打开 / 保存
  （纯图标 ToolButton，tooltip 来自命令注册表，含生效快捷键）。
- 中：可拖拽标题区（双标题栏）：仅当工程名不同于品牌时显示
  `window-title`；双击最大化/还原。
- 右：导出中取消按钮（条件显示）、设置、主色导出按钮、分隔线、
  最小化 / 最大化 / 关闭（自绘窗口按钮）。

## 编辑器工作区

固定结构，不是可停靠面板树：

- **左面板卡片**：顶部横向滚动导航条（媒体 / 音频 / 文字 / 效果 /
  调色 / 调音）——前四项切左栏分类（`LibraryPane` 的素材/分类视图），
  调色切 `ScopesPane`（示波器 + 曲线等调色面板），调音切
  `MixerPane`（混音条 + 响度读数）。左宽可拖拽（`Splitter`，
  取值区间与持久化见 `layout.rs`）。
- **中间监视器** `panes/preview-pane.slint`：单监视器模式（节目
  监视器），标题行含源/节目相关控制、画布与缩放入口；底部传输栏
  （时间码、传输按钮、缩放/Fit）。源监视器独立面板已移除。
- **右面板** `panes/inspector-pane.slint`：属性检查器；默认折叠
  （`inspector-section = -1`），由左栏添加动作、编辑条、片段上下文
  菜单等按需展开对应参数区（基本/变速/关键帧/转场/效果/文本）。
  宽度可拖拽（`Splitter`）。
- **底部**：剪辑工具条 `panes/timeline-tray.slint`（撤销/重做、
  分割、统一删除、工具组、磁铁、缩放等，纯图标）+ 时间线
  `panes/timeline-pane.slint`（标尺、轨道头、片段、关键帧菱形、
  序列标记、缩略图/波形、右侧电平表列、滚动条）+ 状态栏
  `panes/status-bar.slint`。
- **覆盖面板**：画布设置 `canvas-panel.slint`、导出设置
  `export-panel.slint`、AI 字幕 `ai-captions-panel.slint`、AI 工具
  `ai-tool-panel.slint`；恢复横幅 `recovery-banner.slint`。
- **调色 / 音频专用面板**：`color-pane.slint`（六段调色 + 曲线编辑
  等）、`scopes-pane.slint`、`mixer-pane.slint`、`meters-pane.slint`
  已落地，不是占位。

## 当前交互基线（禁止回退）

- **统一删除**：全局单个删除按钮（选中关键帧时删关键帧，否则删
  片段）；编辑条独立「波纹删除」按钮与 `Shift+Delete/Backspace`
  快捷键已移除；`edit.ripple_delete` 命令保留但无默认绑定，可在
  设置 > 快捷键改绑。
- **关键帧**：面性实心菱形（`ui/icons/diamond.svg`）直接渲染在
  时间轴轨道上，支持点击选中、横向拖拽（磁吸播放头）、`[` / `]`
  步进、`Esc` 逐级取消选择（关键帧 → 片段）。
- **纯图标工具栏**：顶栏、剪辑工具条、传输条纯图标，tooltip 使用
  Slint 1.19 内置 `Tooltip` 元素；每个按钮都有双语 tooltip 与
  `accessible-label`；选中态用主色/强高亮，禁用态 0.45 不透明度。
- **属性面板**：无“属性”标题、无常驻分组标签页、无内层小标题。
- **页面/面板装配**：`ui/app.slint` 只装配与转发 Rust API；
  Rust 侧状态与命令在 `src/session.rs` 及 `strandcut-core`。

## 已移除模块（不要恢复）

`source-monitor.slint`（单监视器模式）、`marker-panel.slint`（标记
面板；序列标记改为时间线标尺上渲染）、旧 `settings-panel.slint`
（已拆为 `settings-page.slint` / `settings-cards.slint` /
`settings-models.slint` / `settings-system.slint`）。

## 组件与 token

- 基础件与契约：`ui/components/manifest.json` → 生成
  [components.md](components.md)。
- Token：`ui/tokens.json` → 生成 `ui/theme.slint` 与
  [design-tokens.md](design-tokens.md)；对比度门禁内建 `cargo test`。
- 组件工程化验收、守卫与状态画廊：见
  [component-engineering.md](component-engineering.md)。

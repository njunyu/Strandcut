# 组件库方案：成熟开源组件库评估（2026-12-29）

状态：批 1/2/3 全部完成（2026-12-29）。批 2 素材库
ListView 虚拟化已落地量测（5000 条首帧 6.66s→0.94s，
RSS 不再随素材数增长）；批 3 slint-kit 隔离试点已量测，
判定不引入、记录关闭（主题双色源 + 全 UI 钉 edition
1.18 + 当前无消费者；重开条件见报告）。验收报告：
docs/component-engineering.md。批 1 已实现（与设置
全页面批 1 合并）：
Switch（设置三开关）/ProgressIndicator（模型下载确定
进度、AI/导出不确定态）/RadioGroup（外观强调色；转录器
单选随设置批 2 的 caption_model 落地）/StandardButton
（画布/导出/AI/标记/历史/快捷键重置的确认类按钮，中文
文案走 bundled translation .po）；build.rs 显式钉
fluent-dark。实测修正：Palette 颜色属性在 fluent 样式
下是只读 `out`，Theme token 无法映射进去、accent 不
同步 std 控件（见 docs/ui-components.md）。结论先行：
**已经在用官方组件库，社区没有成熟大库可整套换；
走混合路线——扩大官方 std-widgets 用法 + 保留领域自研件 + 单点试点评估 slint-kit。**

## 1. 现状（源码核实）

- Slint 1.19.1（`Cargo.lock`），`crates/strandcut-app/Cargo.toml:34,42` 钉 `1.19`；
  `build.rs` 用 `slint_build::compile`，未显式选 widget style（默认 fluent，
  1.16 起全平台默认）；`ui/app.slint:47` 强制 `Palette.color-scheme = dark`。
- 官方 std-widgets 已在用（全仓引用行数）：Button 37、ComboBox 37、ScrollView 17、
  LineEdit 16、Slider 15、CheckBox 9、SpinBox 3，另 Palette、内置 Tooltip 元素。
  即表单类控件没有重复造轮子。
- 自研基础件只有 `ui/components/widgets.slint` 192 行 7 个：
  IconButton/ToolButton（图标+tooltip+checked 态）、Panel、Separator、
  SliderRow（标签+std Slider）、Dropdown（std ComboBox 薄包装）、Splitter。
- 其余 21 个 pane 文件（约 5,400 行）是领域组件：时间线、监视器、混音台、
  调色、示波器、电平表、首页卡片等，任何通用组件库都没有对应件。
  pane 内小件：WorkspaceTab/CategoryTab/CategoryRow（页签行）、
  ToggleButton（mixer M/S）、MeterBar/LevelBar、ChannelChip/BrowserChip、
  ProjectCard、LinkRow、ShortcutRow。
- 约束：Theme token 唯一颜色源（`scripts/check-ui-tokens.sh` 守卫）、
  视觉回归基线 zh/en 0.5% 容差、覆盖率 95%、依赖全钉最新稳定版、
  AGPL-3.0-or-later + Slint GPL 选举（NOTICE）、cargo-deny 许可白名单。

## 2. 上游调研（2026-12-29 核实）

官方文档 Third Party Libraries 页列出的组件集只有：Material、SurrealismUI、
Vivi、Sleek-ui、slintcn（releases.slint.dev/1.18.0/docs/.../third-party-libraries）。
逐个核实：

| 库 | 来源 | 许可 | 活跃度 | Slint 兼容 | 判定 |
|---|---|---|---|---|---|
| std-widgets（官方） | slint-ui/slint 内置 | 随 Slint 三选一（本项目 GPL 档） | 官方维护，25k stars | 与 1.19 同版 | **主力，扩大用法** |
| Material 3 组件集（官方） | slint-ui/slint `ui-libraries/material` | MIT（模板内 material-1.0） | 官方维护，1.1 版 | 要求 Slint ≥1.18 ✓ | 不整套换（见下） |
| slint-kit | damione1/slint-kit | GPL-3.0-or-later | 2026-10 建仓，16 stars，361 commits，12 releases，PR 暂停至 1.0 | 0.10.0 明确要求 Slint 1.19、Rust 1.95 ✓ | **单点试点候选** |
| sleek-ui | uAtomicBoolean/sleek-ui | MIT | 2025-07 建仓，63 stars，228 commits，27 releases，最新 2.0.1（2026-12-08） | README 未声明 Slint 版本 ✗未核实 | 不引入 |
| slintcn | zero-sq/slintcn | 未核实 | 61 stars，56 组件 | 未核实 | 不引入（copy-paste 本质仍是自维护） |
| SurrealismUI | Surrealism-All | MIT | 389 stars 但最后推送 2024-12-29，停更 2 年 | 停在旧版 | 排除 |
| heng30/slint-template | heng30 | MIT | 94 stars，2026-12 仍更新 | 模板非库 | 排除（80+ 组件在模板内，抄=自维护） |
| Vivi | Radicle 托管 | 未核实 | 无法核实 | 未核实 | 排除（不可核实不引入） |

关键事实：

- **没有 Ant Design / shadcn 量级的成熟 Slint 组件库。** 社区库 stars 全部
  <100（SurrealismUI 除外但已停更），生态公认「third-party widget libraries
  are scarce」。整套换任何一家都是把维护风险从自己手里换到单人项目手里。
- slint-kit 是唯一工程化达标的：139 组件、类型化表单、虚拟化表格/列表、
  明暗主题、Lucide 图标、token lint、CI 矩阵、crates.io 发布、GPL 与本项目
  AGPL 兼容。但 pre-1.0 明说 breaking changes、构建用 Slint 实验性 module
  compilation、面向 business app（表单/数据表），不是创作工具；
  16 stars、单作者、PR 暂停。
- sleek-ui 是 Ant Design 风格纯 .slint 库，安装方式是下载 release 压缩包
  vendor 进仓库 + library path——等于把上游代码变成自己的维护负担，
  且不声明 Slint 版本兼容，升级 Slint 时先坏它。
- 官方 Material 3：MIT、官方维护、兼容 1.19，但设计语言是触摸/Android
  向（大圆角、Roboto、导航抽屉），与本项目高密度深色编辑器冲突；
  分发方式同样是 vendor 拷贝（material-1.0 目录 + build.rs library path）。
  换它等于全 UI 换皮 + 视觉基线全重录，收益只是少写几个已写好的控件。

## 3. 逐组件裁决

### 换/扩大官方 std-widgets（真·不造轮子）

| 现状 | 裁决 | 理由 |
|---|---|---|
| Button/ComboBox/LineEdit/SpinBox/Slider/CheckBox/ScrollView | 保留已用 | 已是官方件 |
| 设置页/自动化开关（现 CheckBox 或自绘） | **换 Switch** | 官方件，截图参考的开关形态 |
| 模型下载/导出进度（自绘条） | **换 ProgressIndicator** | 官方件，含不确定态 |
| 模型单选（转录器卡片） | **换 RadioGroup/RadioButton**（1.17+） | 官方件，键盘导航免费 |
| 长列表（素材库/历史/标记） | **评估 ListView 虚拟化** | 现 ScrollView+for 全量实例化；素材多时卡。ListView 只实例化可见行 |
| 确认对话框按钮 | **换 StandardButton** | 本地化文案免费（OK/Cancel 中英） |
| 多行文本（字幕编辑等） | **换 TextEdit** | 官方件；注意其快捷键支持有限（上游 issue #474） |
| widget style | **显式钉 fluent-dark** | 现靠默认+Palette 强制 dark；build.rs `compile_with_config` 显式选，防上游改默认（1.16 已改过一次） |
| Palette/StyleMetrics | **混合：Theme token 映射 Palette** | 让 std 控件与自研件同色源，减少双色板漂移；accent 切换同步写 Palette |

### 保留自研（库里没有或不合身）

| 组件 | 理由 |
|---|---|
| IconButton/ToolButton | 无背景、选中才高亮、32px 命中、双语 tooltip+快捷键——编辑器规范，通用库的 Button 是带背景文字按钮；tooltip 已用官方内置元素 |
| Splitter | std-widgets 无分隔条拖拽件；slint-kit 有 layout 件但为此引整库不值 |
| SliderRow/Dropdown | std 件的薄包装（标签+值/ picked 回调），删了反而多写 |
| Panel/Separator | 3 行级件，引库成本高于本体 |
| WorkspaceTab/CategoryTab/CategoryRow | 可评估 std TabWidget，但现形态（顶栏融合、左分类）与 TabWidget 的页签+内容绑定模型不合；保留，统一成一个共享件（与入口去重批次合并） |
| ToggleButton（M/S）/MeterBar/LevelBar | 混音台领域件 |
| 全部 pane（时间线/监视器/调色/示波器/混音/首页卡片） | 领域组件，无库可换 |
| Lucide 图标 vendor | 已是成熟开源件（ISC），按需 vendored 是正确用法；slint-kit 也用 Lucide，无需换 |
| rfd 原生文件对话框 | 已是成熟 crate，不自研 |

### 试点评估（不承诺引入）

- **slint-kit 试点范围**：仅设置页表单校验 + 未来数据表/虚拟列表需求。
  试点标准：隔离分支接入 0.10.0，跑通双构建/clippy/视觉基线，
  量编译时间与包体积增量，验证主题能否对齐 Theme token、
  实验性 module compilation 与现有 build.rs（含 Windows 图标嵌入）共存。
  达标才进一批次；不达标记录结论关闭。
  风险：pre-1.0 breaking、单作者、GPL 传染面（与 AGPL 兼容但 NOTICE 要登记）、
  cargo-deny/SBOM 新增依赖面、与「全钉最新稳定版」冲突时以其 Slint 钉版为准
  （它钉 1.19，与本项目同版，短期无冲突；Slint 升 1.20 时它可能滞后）。

## 4. 迁移批次

1. **批 1（官方件补齐）**：Switch/ProgressIndicator/RadioGroup/StandardButton
   替换对应自绘/CheckBox 形态；build.rs 显式 fluent-dark；Palette 映射。
   与设置全页面批次合并做，避免同一页面改两遍。视觉基线重录。
2. **批 2（ListView 虚拟化）**：素材库先行，量测大素材量滚动帧率；
   历史/标记列表随后。注意与拖拽/选中模型的交互回归。
3. **批 3（slint-kit 试点）**：隔离评估，产出量测报告再拍板引入与否。
4. 每批：双构建测试、clippy -D warnings、token 守卫、视觉基线、
   Windows 真机复测清单更新。

## 5. 风险与不做

- 不整套换 Material/sleek-ui/slintcn：换皮成本 + vendor 自维护 + 版本兼容
  不可控，收益为负。
- 不引 SurrealismUI/Vivi/heng30 组件：停更或不可核实或非库形态。
- std-widgets 样式随 Slint 升级可能变样：显式钉 style + 视觉基线守卫兜底。
- ListView 虚拟化与现有 for 循环选中/拖拽逻辑耦合，批 2 单独做不混批。

## 6. 待拍板

1. slint-kit 试点做不做（建议做，隔离评估不承诺引入）。
2. ListView 虚拟化优先级（素材量大时才痛，可后置）。
3. accent 切换同步 Palette 后，std 控件跟随 accent 是否接受。

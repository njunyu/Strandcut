# 组件工程化验收报告（2026-12-29）

结论先行：**批 2（ListView 虚拟化）已落地并量测达标；
批 3（slint-kit 试点）已隔离量测，判定不引入、记录关闭；
组件工程化对齐大厂的八项验收（目录/命名/token/状态
矩阵/无障碍/视觉基线/文档与示例/守卫测试）逐项核查，
缺口已补齐，剩余缺口如实列在 §6。**

2027-01-01 组件工程 2.0（审阅通过的三项拍板：对比度统一
4.5:1 并重录基线、tokens.json 严格生成 theme.slint、
独立 ui-gallery 二进制 + feature 门控）已执行：token 管线、
组件契约 manifest/API 快照/生成文档、组件行为测试、状态画廊、
治理文档落地；详见 §8，剩余缺口（视觉基线重录、画廊像素
基线录制、屏幕阅读器真机）仍如实列在 §6。

方案背景见 docs/component-library-plan.md（批 1 官方
std-widgets 补齐已于同日落地）；组件约定见
docs/ui-components.md；无障碍细则见 docs/accessibility.md。

## 1. 批 2：素材库 ListView 虚拟化

### 做法

- 素材/音频类目：行列表由 ScrollView + `for` 全量实例化
  改为官方 `ListView`（只实例化可见行）。行抽为
  `AssetRow`（固定 42px = 38px 卡 + 4px 间隔，高度估计
  精确）；导入按钮与提示/proxy/AI 页脚固定在列表外
  （大素材库下始终可见）；空态时列表不 stretch，页脚
  仍紧贴空态文案，视觉基线不变。
- 音频类目原来靠 0 高度行隐藏非音频素材，ListView 的
  高度估计无法处理；改为 Rust 侧过滤模型
  `audio-assets`，每行带库内 `index`（AssetView 新增
  字段），点击回调仍传库内索引。`audio-count` 属性
  删除（空态由 `audio-assets.length` 判定）。
- 文本/字幕/特效类目保留 ScrollView：行数由构造有界
  （特效浏览器为定义表全集，量级数十）。历史/标记
  面板同理后置（行数受历史深度/标记数约束），列入
  §6 跟进项，不在本批混改。

### 量测（debug 构建，Xvfb 1280×800，合成项目）

方法：项目 JSON 注入 N 条素材（每 5 条 1 条音频），
启动到首帧非黑的时间 + 稳定后 RSS；改前二进制为本批
改动前的构建。滚动帧率在无头环境不可靠量测，改以
首帧/RSS 随 N 的斜率判定虚拟化是否生效，并以 XTest
真实输入验证滚动与点击（见下）。

| 素材数 | 改前首帧 | 改后首帧 | 改前 RSS | 改后 RSS |
|---|---|---|---|---|
| 500 | 1.45s | 1.23s | 203MB | 199MB |
| 2000 | 3.07s | 0.91s | 224MB | 198MB |
| 5000 | 6.66s | 0.94s | 267MB | 199MB |

改前首帧与 RSS 随素材数线性增长（约 1.3ms/行、
13MB/千行）；改后与素材数无关（5000 条首帧快 7 倍）。
交互回归（XTest 真实滚轮/点击，2000 条）：滚轮 30 齿
滚到第 86 行、滚动条出现；点击该行正确载入源监视器
（索引映射无误）；音频类目只显示音频行（00004、
00009…）且 AI 页脚固定。未验证：Windows 真机滚动
手感（列入真机复测清单）。

## 2. 批 3：slint-kit 隔离试点量测与判定

试点在仓库外隔离工程完成（未进仓库）：同功能小 UI
（按钮/开关/输入框/StandardButton），基线版用官方
std-widgets，试点版换 KitButton/KitSwitch 并走
`slint_kit_build::compile_with_config(config()
.with_style("fluent-dark").with_bundled_translations(..))`
+ `slint_kit::install(&window)`，即按本项目 build.rs
的真实约束（fluent-dark 钉版 + StandardButton 中文
翻译）测共存。版本 slint-kit/-build/-core/-slint
0.10.1（方案时为 0.10.0），Slint 1.19.1、Rust
1.101.0，与本项目同版；slint feature 集用本项目实际
的默认集（kit 自身只强制 std+compat-1-18+accessibility）。

| 判据 | 基线 | 试点 | 增量 |
|---|---|---|---|
| 干净构建（debug） | 4m40s | 4m57s | +17s（+6%） |
| 增量重编（touch ui） | 12.5s | 15.3s | +2.8s（+22%，小 UI） |
| 二进制（debug strip 后） | 56.9MB | 66.1MB | +9.2MB（+16%，仅用 2 个组件） |
| 依赖（cargo tree 去重） | 480 | 501 | +21 行，新增约 17 crate |
| clippy -D warnings | — | 通过 | — |
| 共存（fluent-dark+翻译+std 件混排） | — | 编译运行通过 | — |

新增依赖含 chrono/chrono-tz、rust_decimal、num-*、
url、mime 等（其日历/金额/表单领域件的传递依赖，
本项目用不上）；另随包带 1.9MB 字体与图标集。
许可 GPL-3.0-or-later 与本项目 AGPL 兼容，cargo-deny
面需新增登记（未实测 deny，本批未引入故不登记）。

不达标项（判定依据）：

1. **主题不对齐且双色源**：KitThemeContext 默认浅色，
   实测深色底上 KitSwitch 标签近乎不可见、KitButton
   白底。改深色需构造完整 KitTheme（约 50 个颜色字段
   + shape/typography/spacing/motion 等子结构）并与
   Theme token、accent 切换双向同步——直接违反
   「Theme token 唯一颜色源」；palette 映射在批 1 已
   证明官方件都做不到，kit 只会再加一层。
2. **全 UI 被钉 edition 1.18**：kit 的 config 强制
   应用 UI 以 Slint edition 1.18 编译（库自身 1.19），
   并经 wrapper 全局注入 8 个服务全局；SLINT_LIVE_PREVIEW
   明确不支持。Slint 升级时 kit 的钉版决定本项目
   能否升级（pre-1.0 明说 breaking changes，单作者，
   16 stars 量级）。
3. **收益为零（当前）**：试点原定范围是设置页表单
   校验 + 未来数据表/虚拟列表。设置页已用官方件
   完成（批 1–4），无未满足的校验需求；虚拟列表
   已由批 2 官方 ListView 解决。没有消费者时引入
   等于纯付成本与风险。

**判定：不引入，试点关闭。** 重开条件（任一满足再
评估）：kit 发布 1.0 且主题可由外部 token 单源驱动；
出现真实的数据表/复杂表单校验需求且官方件不够；
Slint 升级后 kit 同步跟进有实证。量测工程与截图
为一次性产物，未进仓库；本节数字即完整记录。

## 3. 组件目录与命名

目录（不变，已达标）：`ui/app.slint` 只装配、
`ui/theme.slint` token、`ui/types.slint` 视图模型、
`ui/components/widgets.slint` 基础件、`ui/panes/`
领域 pane、`ui/icons/` Lucide 按需 vendor。命名：
组件 PascalCase、文件 kebab-case、属性/回调与
MainWindow API 同名——本批由守卫测试机械强制（§7）。

文件行数（目标 ≤~600）：inspector-pane 由 643 降到
614（SectionTab 抽共享件）；settings-page 1215 行
仍超目标（九分类一页），守卫以 1250 上限棘轮锁定
只许变小，按分类拆分列 §6。app.slint 为 Rust API
面，构造性豁免。

本批去重：WorkspaceTab/SectionTab/BrowserChip/
ChannelChip 四份 pane 内复制实现合并为共享
`TabButton`（方案 §3 预定的统一共享件）；CategoryTab
（图标在上）/CategoryRow（图标+行）形态不同保留
本地，但补齐状态矩阵。

## 4. 基础组件目录（契约 + 生成文档）

接口约定：属性进、回调出；颜色/尺寸只用 Theme
token；文案走 i18n 表（t-* 属性）。

- **机器可读契约**：`crates/strandcut-app/ui/components/manifest.json`
  登记 `ui/components/*.slint` 的全部导出件：属性（类型/方向/
  默认值）、回调及参数类型、状态清单、无障碍角色与属性、
  stability；`tests/ui_contract.rs` 做 manifest ↔ 源码双向校验
  （源码多声明 prop/callback、manifest 漏登记或类型不符即红）。
- **生成 API 文档**：[docs/components.md](components.md)（逐件
  props/callbacks 表、状态、无障碍），由 manifest 生成，
  守卫逐字节校验；本节不再手工维护表格。
- **API 快照**：`ui/components/component-api.snapshot`，由
  manifest 生成；快照 diff 即 API 变更，破坏性变更须显式
  重新生成并在 `CHANGELOG.md` 记录（流程见 docs/ui-components.md）。
- **生成命令**：`STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test
  -p strandcut-app --test ui_contract` 同时重写
  `theme.slint`、`docs/design-tokens.md`、`docs/components.md`
  与 API 快照。

组件清单（详情与示例见 [docs/components.md](components.md)）：
`IconButton`、`ToolButton`、`TabButton`、`Panel`、`Separator`、
`SliderRow`、`Dropdown`、`Splitter`、`HSplitter`、`KeyframeToggle`、
`ColorPalettePicker`。

示例（与真实调用同形）：

```slint
ToolButton {
    icon: @image-url("../icons/magnet.svg");
    tooltip: root.t-snap;          // 名称+快捷键，双语
    checked: root.snap-enabled;
    toggle: true;                  // 无障碍报 checkable
    clicked => { root.toggle-snap(); }
}
TabButton {
    height: 24px; horizontal-stretch: 1;
    radius: Theme.radius-s;
    rest-background: Theme.bg-button;
    font-size: Theme.font-caption;
    label: root.t-basic;
    selected: root.section == 0;
    clicked => { root.select-section(0); }
}
```

领域件（pane 内小件与整 pane：时间线/监视器/混音/
调色/示波器/首页卡片等）无通用库对应，保留自研，
清单见 docs/component-library-plan.md §3。

## 5. Token、状态矩阵、无障碍

### Token

**单一数据源**：`crates/strandcut-app/ui/tokens.json`（54 色 +
17 个尺寸 token），`ui/theme.slint` 与
[docs/design-tokens.md](design-tokens.md) 由 `tests/ui_contract.rs`
严格生成/逐字节校验（禁止手改）。每个颜色 token 带 role
（surface/accent/border/text/graphic/domain）与 usage；`text`
role 自动对 `text_surfaces`（bg-window/bg-pane/bg-panel/bg-row/
bg-button）全部做对比度审计，`graphic` role 对声明的 `on` 表面
审计，阈值存于同文件（文字 4.5:1、图形 3:1），任一不达标测试
直接失败。`scripts/check-ui-tokens.sh` 继续守「颜色字面量只在
theme.slint」，扫描根含 app.slint、gallery.slint、test-harness.slint。

2027-01-01 对比度修复：obsidian 深色调色板落地后手工审计表与
token 已漂移，实测 `text-muted`(#7a7a7a)/`text-faint`(#6b6b6b)
在 bg-pane 上仅 4.36:1 / 3.52:1（bg-button 上 3.71 / 2.99），
未达 WCAG AA 小字标准。text ramp 抬升为 text-dim #9c9c9c /
text-muted #949494 / text-faint #8c8c8c（层次不变），所有 text
token 在全部 5 个表面 ≥ 4.5:1（最低 text-faint on bg-button
4.73:1）。旧手工表移除，改为生成到 docs/design-tokens.md。

颜色字面量禁令原由 `scripts/check-ui-tokens.sh` 守卫；本批补齐字号/圆角：
68 处与 token 等值的硬编码（font-size 11/12/13/17px、
border-radius 4/6/8px）全部换 token；残留 17 处为
无 token 的展示/微几何值（时间码 14/16px、首页
22/24px、标尺 10px、覆盖层默认 22/28px、行卡 5px、
微几何 2/3/10px），逐项白名单登记理由并由守卫
锁定（新增硬编码即红）。间距/几何尺寸中与 Rust
常量耦合者（轨道行高/标尺/槽宽）按既有约定保持
字面量并注释，不 token 化。

### 状态矩阵

交互件必须齐备：hover / pressed / 键盘 focus /
disabled（不适用时注明）/ selected（切换类）。
本批补齐前缺口：四份页签复制件、CategoryTab、
CategoryRow、ToggleButton（混音 M/S）、LinkRow、
ProjectCard、ShortcutRow、素材/特效/历史/标记行
均无 pressed；全部自研件无键盘 focus。

| 组件类 | hover | pressed | focus | disabled | selected |
|---|---|---|---|---|---|
| IconButton/ToolButton | ✓ | ✓ | ✓ 焦点环 | ✓ 0.45 不透明+禁用输入 | ✓ checked 主色底 |
| TabButton | ✓ | ✓ | ✓ | ✓ | ✓ |
| CategoryTab/CategoryRow | ✓ | ✓（本批） | ✓（本批） | 不适用（恒可用） | ✓ |
| ToggleButton（M/S） | ✓（本批） | ✓（本批） | ✓（本批） | 不适用 | ✓ on 色 |
| LinkRow/ProjectCard | ✓ | ✓（本批） | LinkRow ✓；卡片仅 pressed | 缺失文件灰显（卡片） | — |
| 列表行（素材/特效/历史/标记） | ✓ | ✓（本批） | 未做（§6） | — | 历史/标记当前行主色 |
| Splitter | ✓ | ✓ | 指针拖拽；无障碍增减步进 | — | — |
| `HSplitter` | ✓ | ✓ | 指针拖拽；无障碍增减步进 | — | — |
| `KeyframeToggle` | ✓ | ✓ | ✓ 焦点环 | — | ✓ active 高亮 |
| `ColorPalettePicker` | ✓ | ✓ | ✓ 按钮/滑块无障碍语义 | — | ✓ expanded/is-none |
| SliderRow/Dropdown/std 件 | 官方件自带全状态 | | | | |

键盘 focus 设计（编辑器约束）：FocusScope 宽度 0
（官方 Button 同款），鼠标点击不抢焦点——空格=
播放/暂停快捷键在点击任意工具按钮后仍成立；
Tab 可达，Space/Return 激活，其余按键 reject
冒泡到窗口快捷键处理。焦点环为 accent-light
1px 边框。

### 无障碍

- 子组件级：凡 TouchArea 取指针输入的子组件必须
  声明 accessible-role + label（守卫强制）；本批
  历史/标记行此前两者皆无，已补（含
  item-selected + action-default）。
- 语义补全：IconButton 的 toggle/checked/enabled/
  action-default；TabButton/CategoryTab/CategoryRow
  用 tab 角色 + item-selected；ToggleButton
  checkable/checked；Splitter 用 slider 角色 +
  value/min/max/step + increment/decrement 动作
  （8px 步进并持久化布局），标签双语走 i18n 新增
  ResizeLibraryPane/ResizeInspectorPane 两键；
  SliderRow 把行标签转发为 Slider 的 accessible-label；
  ListView 自带 list 角色。
- 对比度：docs/accessibility.md 已实测达标，本批
  未改颜色 token。屏幕阅读器真机（Narrator/NVDA）
  仍未验证，如实保留在缺口清单。

## 6. 视觉基线与剩余缺口

视觉基线：16 场景（编辑器/首页/设置五类目/人声分离面板 × zh/en，
1280×800，0.5% 容差，存于 `docs/visual-baseline/`）为组件级
回归网；本批改动（页签共享件、状态补齐、token 等值替换、空态
布局保持）以不改变静息外观为约束，基线对比结果见 §7。

组件状态画廊（2027-01-01 落地，见 §8）：独立开发版二进制
`strandcut-ui-gallery`（`--features ui-gallery`，不进发布包）
+ `ui/gallery.slint`，覆盖 manifest 全部基础件的 resting/
disabled/selected/expanded 静态矩阵（zh/en 双语），守卫要求
每个 base 组件必须被实例化。

画廊像素基线（2027-01-02 补齐）：`ui/gallery-snapshot.slint` 是
960×600、仅 ASCII 的确定性状态板（覆盖全部 11 个基础件）；
`tests/gallery_snapshots.rs`（feature `ui-gallery`）用 Slint 软件
渲染器离屏渲染（`Window::take_snapshot`），文本固定为内置的
Bitstream Vera（`ui/fonts/Vera.ttf.b64`，经 fontique 在平台初始化
前设为唯一字体，ASCII 场景由它覆盖），依次驱动并比对 4 个状态：
rest / hover / pressed / focus（Tab 聚焦首个 IconButton；点击不抢
焦）。基线存 `docs/gallery-baseline/gallery-*.png.b64`（每像素
通道阈值 2、容差 0.5%，与视觉回归同容差但更严阈值——pressed
底色 #161616 与窗口底 #0a0a0a 仅差 12）；同一软件栅格器 + 同一
字体字节使 Windows/Linux 结果一致，无需 Xvfb/ffmpeg/Python。
`scripts/gallery-regression.sh` 只是该测试的薄包装（`--update`
录制），已接入 CI `gallery` 作业。

剩余缺口（按优先级）：

1. 对比度 token 抬升后重录视觉基线 16 场景（16 份 `.b64`）
   （Linux Xvfb，`scripts/visual-regression.sh --update`）。
   本次只改了三枚弱文字色（对大面积控件影响小），但按门禁
   必须重录后才算通过。
2. 画廊全量 zh/en 页面没有像素基线（状态板 ASCII 化是为了跨平台
   字体确定性；中文界面仍靠人工/局部复测）；状态板仅用
   IconButton 作为 hover/pressed/focus 代表件，其余组件的
   状态由行为测试覆盖。
3. settings-page 1215 行按分类拆分（棘轮已锁上限；当前已降到
   562 行，本批未再动）。
4. 列表行键盘导航（素材/历史/标记行 focus 与方向键；
   ListView 的 accessible delegate 需配合模型索引设计）。
5. Tab 焦点顺序全 pane 设计与实测（accessibility.md
   既有缺口；本批只保证单件可达与焦点环可见；
   行为测试已验证 Tab→Space/Return 激活单件）。
6. 历史/标记列表虚拟化（行数有界，痛时再做；
   做法同批 2）。
7. 屏幕阅读器真机验证（Narrator/NVDA）、高对比度/浅色主题、
   动效减弱（accessibility.md 既有清单）。
8. Windows 真机复测本批交互（ListView 滚动、焦点环、
   Splitter 无障碍步进）与画廊窗口实机观感。

## 7. 守卫测试与本批验证

新增 `crates/strandcut-app/tests/component_guard.rs`
（随 cargo test 在 CI 双平台运行，无需改 workflow）：
命名（PascalCase/kebab-case）、文件行数目标+棘轮
白名单、TouchArea 子组件无障碍声明、token 字面量
（颜色+字号+圆角，白名单逐项登记且过期即红）、
基础件状态矩阵源码齐备、基础件目录文档覆盖
（本文件 §4）、素材列表保持 ListView 虚拟化。
既有守卫不变：check-ui-tokens.sh、check-single-entry.sh
+ single_entry_guard、check-layers.sh、i18n 完整性、
视觉回归、覆盖率 95% 棘轮。

本批验证结果（2026-12-29 本地实测）：默认构建
622 测试、libav 构建 635 测试全过（新增
component_guard 7 项）；clippy -D warnings 双构建
零警告；cargo fmt --check 通过；token/单入口/分层
脚本守卫通过；视觉基线当时 14 场景全过（编辑器 zh/en
差异 0.032%/0.034%，其余 0%，容差 0.5%，未重录
基线；后续新增 ai-separate 两场景，现行为 16 场景）；
行覆盖率 95.58%（门禁 95%）。CI 结果见
提交后流水线。

（§7 的「目录文档覆盖（本文件 §4）」自 2027-01-01 起改为
校验生成文档 `docs/components.md`，见 §8。）

## 8. 组件工程 2.0 落地（2027-01-01）

审阅拍板：对比度统一 4.5:1 并接受观感变化 + 重录基线；
`tokens.json` 严格生成 `theme.slint`；状态画廊做成独立
`ui-gallery` 二进制 + feature 门控、不进发布包。方案原文
`docs/component-engineering-plan.md`。

### 8.1 批 A：Token 管线与对比度门禁

- `ui/tokens.json` 成为唯一数据源（54 色 + 17 尺寸，每枚带
  role/usage/对比度配对），`tests/ui_contract.rs` 严格生成
  `ui/theme.slint` 与 `docs/design-tokens.md` 并逐字节校验。
- 对比度门禁在 `cargo test` 内计算（WCAG 相对亮度）：`text`
  role 跑 5 个文字表面，`graphic` role 跑声明的 `on` 表面；
  阈值 4.5 / 3.0 写在 tokens.json，共 63 对（全 pass）。不依赖
  Python/外部工具，Windows 与 Linux 行为一致。
- 修复实测不达标：text-dim/muted/faint 改为 #9c9c9c / #949494
  / #8c8c8c（见 §5）；`docs/accessibility.md` 的手工对比度表
  删除并指向生成文档。
- 生成命令：`STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test
  -p strandcut-app --test ui_contract`。

### 8.2 批 B：组件契约与文档、API 快照

- `ui/components/manifest.json`：11 个导出基础件，prop 类型/
  方向/默认值、callback 参数、状态清单、无障碍角色/属性、
  stability；`component_manifest_matches_source` 与源码双向
  比对（多声明/漏登记/类型不符均失败）。
- `docs/components.md` 生成 API 参考；`component_guard` 的
  文档覆盖检查改指该文件。
- `ui/components/component-api.snapshot`：API 变更快照；
  diff 必须有意重生成，破坏性变更写 CHANGELOG（流程见
  docs/ui-components.md）。
- `ColorPalettePicker` 的无背景开关补
  `accessible-action-default`（行为测试发现其缺少默认动作）。

### 8.3 批 C：行为测试与状态画廊

- `tests/component_behavior.rs`（7 项）：headless Slint 测试
  后端（`i-slint-backend-testing` 默认 feature，dev-only）+
  `ui/test-harness.slint` 包装件（build.rs 编译到 OUT_DIR，
  单独开启 debug info 供无障碍树查询，不进 app 二进制）。
  覆盖：IconButton 语义/默认动作/禁用忽略点击与动作/指针点击/
  Tab→Space/Return 键盘激活且点击不抢焦；TabButton
  tab 角色 + item-selected；KeyframeToggle checkable/checked；
  Splitter 无障碍 slider 值/范围/步进 + 指针拖拽夹紧与 resized；
  ColorPalettePicker 头部展开切换、无背景开关与 hex 文案。
- 状态画廊：`ui/gallery.slint` + `src/bin/ui_gallery.rs`，
  `[[bin]] strandcut-ui-gallery` 由 `--features ui-gallery`
  门控；build.rs 仅在启用 feature 时编译 gallery（先于
  app.slint，保持 `SLINT_INCLUDE_GENERATED` 仍指向 app）。
  静态覆盖 11 个基础件的 resting/disabled/selected/expanded
  与 zh/en；`gallery_covers_base_components` 守卫要求 manifest
  每个 base 组件都被实例化。`cargo run -p strandcut-app
  --features ui-gallery --bin strandcut-ui-gallery`，
  `STRANDCUT_GALLERY_LANG=en` 切英文。
- 画廊像素基线（2027-01-02 补齐）：`ui/gallery-snapshot.slint`
  （960×600 ASCII 状态板）+ `tests/gallery_snapshots.rs`
  （feature `ui-gallery`）用 Slint 软件渲染器 + `i-slint-backend-testing`
  离屏 `take_snapshot`，字体经 `slint::fontique_012` 固定为内置
  Bitstream Vera（`ui/fonts/Vera.ttf.b64`，文本形式；许可
  `ui/fonts/LICENSE-Vera.txt`，NOTICE 已登记）。4 张基线
  `docs/gallery-baseline/gallery-{rest,hover,pressed,focus}.png.b64`：
  rest 板含 disabled/selected/expanded 全组件矩阵，hover/pressed
  指针作用于首个 IconButton（固定坐标 (107,87)），focus 用 Tab
  聚焦首个 FocusScope（点击不抢焦点）。每像素通道阈值 2、容差
  0.5%，并自检“状态画面必须与 rest 有像素差”。测试同时输出
  `target/gallery-snapshots/*.png` 便于人工复核。
  `scripts/gallery-regression.sh` / `--update` 是它的薄包装；
  CI 新增 `gallery` 作业（ubuntu，构建画廊 bin + 运行基线测试）。
  相比原 Xvfb 方案无需 Xvfb/ffmpeg/Python，Windows 与 Linux 共用
  同一路径；中文全量画廊页面仍无像素基线（见 §6）。

### 8.4 批 D：治理

- 新增组件决策树 / stability / 弃用 / 破坏性变更流程写入
  docs/ui-components.md；AGENTS.md §4 与验证门禁表更新。
- 守卫清单新增：`tests/ui_contract.rs`（5 项）、
  `tests/component_behavior.rs`（7 项）；component_guard 扫描根
  扩到 gallery.slint / test-harness.slint；check-ui-tokens.sh
  同步扩大扫描根。
- CI：supply-chain 作业跑 check-ui-tokens.sh（扫描根含 gallery /
  gallery-snapshot / test-harness）；visual-regression 作业保留
  `cargo check --features ui-gallery --bin strandcut-ui-gallery`
  编译检查；新增 `gallery` 作业（ubuntu）构建画廊 bin 并运行
  `scripts/gallery-regression.sh`（软件渲染器像素基线，无 Xvfb）。
- 既有问题清理（2027-01-02）：`cargo fmt --all --check` 全仓恢复
  通过（layout.rs / main.rs / palette.rs / session.rs /
  strandcut-core lib.rs / strandcut-export lib.rs 由 rustfmt 统一）；
  `tests/coverage_app.rs` 的 `ExportPreferences` 构造补
  `..Default::default()`（缺 container/pixel_format 字段导致编译
  失败），并把 codec 越界钳制断言从旧尾项 Av1 改为当前尾项
  Mpeg4（表尾新增了 Mpeg4 之后测试未同步）；`cargo test
  --workspace` 恢复可编译可运行。

### 8.5 本批验证结果（2027-01-01 初验，2027-01-02 补齐复验）

- `cargo test -p strandcut-app --test ui_contract`：5 项通过
  （token 同步、63 对对比度全部 pass、manifest 双向、快照、
  文档、画廊覆盖两文件）。
- `cargo test -p strandcut-app --test component_behavior`：7 项通过。
- `cargo test -p strandcut-app --test component_guard`（7 项）、
  `--test single_entry_guard`（3 项）、`cargo test -p strandcut-app
  --lib`（132 项）通过。
- 画廊像素基线（2027-01-02）：`cargo test -p strandcut-app
  --features ui-gallery --test gallery_snapshots` 通过；4 张基线
  已录制（`docs/gallery-baseline/gallery-{rest,hover,pressed,focus}.png.b64`，
  共约 200KB），自检确认 hover/pressed/focus 与 rest 分别有
  4376 / 4317 / 372 个像素差（阈值 2）；`scripts/gallery-regression.sh`
  比对通过；CI 新增 `gallery` 作业（ubuntu，构建画廊 bin + 运行
  该测试）。
- `cargo check -p strandcut-app --features ui-gallery
  --bin strandcut-ui-gallery` 通过；`cargo clippy` 对默认全目标
  与画廊/快照目标均零警告。
- `cargo test --workspace` **全绿**（修复 3 处既有陈旧测试后）：
  `tests/coverage_app.rs` 的 `ExportPreferences` 缺
  container/pixel_format 字段（补 `..Default::default()`）与被测
  表尾改为 Mpeg4 后的 codec 钳制断言；`crates/strandcut-export/
  tests/coverage_edges.rs` 的 `ExportTitle` 缺 offset_x/offset_y
  字段，以及字幕默认无背景后的 `box_background` 断言（改为
  `!box_background`，对齐 AGENTS §6）。
- `cargo fmt --all --check` 全仓通过（2027-01-02 将既有未格式化
  文件 layout.rs / main.rs / palette.rs / session.rs /
  strandcut-core lib.rs / strandcut-export lib.rs 统一 rustfmt）。
- `scripts/check-ui-tokens.sh`（含 gallery / gallery-snapshot /
  test-harness 扫描根）通过；该脚本的 Windows 路径分隔符比较已
  修复（`os.path.normpath`）。
- `cargo check -p strandcut-app --features libav --bin
  strandcut-app` 复验通过（注入 FFmpeg/LLVM 环境后；`main.rs`
  `source_thread` dead_code 为既有 libav 构建警告，非本批引入）。
- 未完成（如实记录）：视觉基线 16 场景未重录（Windows 无 Xvfb，
  需 Linux 运行 `scripts/visual-regression.sh --update`）；中文
  全量画廊页面无像素基线（跨平台确定性状态板为 ASCII 英文）；
  Narrator/NVDA 真机未复测。

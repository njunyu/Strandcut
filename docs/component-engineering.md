# 组件工程化验收报告（2026-12-29）

结论先行：**批 2（ListView 虚拟化）已落地并量测达标；
批 3（slint-kit 试点）已隔离量测，判定不引入、记录关闭；
组件工程化对齐大厂的八项验收（目录/命名/token/状态
矩阵/无障碍/视觉基线/文档与示例/守卫测试）逐项核查，
缺口已补齐，剩余缺口如实列在 §6。**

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

## 4. 基础组件目录（文档与示例）

接口约定：属性进、回调出；颜色/尺寸只用 Theme
token；文案走 i18n 表（t-* 属性）。

| 组件 | 用途 | 关键属性 | 回调 |
|---|---|---|---|
| `IconButton` | 图标（+可选文字）按钮 | icon/label/tooltip/enabled/primary/checked/toggle/btn-width | clicked |
| `ToolButton` | 纯图标工具按钮（IconButton 特化） | icon/tooltip/checked/toggle | clicked |
| `TabButton` | 文字页签/芯片（工作区/分区/类目/通道） | label/selected/enabled/font-size/font-weight/rest-background/text-color/radius | clicked |
| `Panel` | pane 表面 | — | — |
| `Separator` | 分组分隔线 | vertical | — |
| `SliderRow` | 标签+官方 Slider 行 | label/value-label/minimum/maximum/value | changed(float) |
| `Dropdown` | 官方 ComboBox 薄包装 | model/current-index（std） | picked(int) |
| `Splitter` | 可拖拽 pane 分隔条 | target-width/min-target/max-target/invert/label | resized |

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

Theme 共 70 个 token（颜色/间距/圆角/字号/图标/
控件尺寸）。颜色字面量禁令原由
scripts/check-ui-tokens.sh 守卫；本批补齐字号/圆角：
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

视觉基线：14 场景（编辑器/首页/设置五类目 × zh/en，
1280×800，0.5% 容差）为组件级回归网；本批改动
（页签共享件、状态补齐、token 等值替换、空态
布局保持）以不改变静息外观为约束，基线对比结果
见 §7。组件状态画廊（storybook 式全状态场景）未建：
状态靠守卫测试查源码齐备 + 基线查静息外观，
hover/pressed/focus 态无像素基线——列为缺口，
建画廊需新增 QA 场景入口，收益与维护成本待拍板。

剩余缺口（按优先级）：

1. settings-page 1215 行按分类拆分（棘轮已锁上限）。
2. 列表行键盘导航（素材/历史/标记行 focus 与方向键；
   ListView 的 accessible delegate 需配合模型索引设计）。
3. Tab 焦点顺序全 pane 设计与实测（accessibility.md
   既有缺口；本批只保证单件可达与焦点环可见）。
4. 历史/标记列表虚拟化（行数有界，痛时再做；
   做法同批 2）。
5. 组件状态画廊视觉基线（见上）。
6. 屏幕阅读器真机验证、高对比度/浅色主题、
   动效减弱（accessibility.md 既有清单）。
7. Windows 真机复测本批交互（ListView 滚动、
   焦点环、Splitter 无障碍步进）。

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
脚本守卫通过；视觉基线 14 场景全过（编辑器 zh/en
差异 0.032%/0.034%，其余 0%，容差 0.5%，未重录
基线）；行覆盖率 95.58%（门禁 95%）。CI 结果见
提交后流水线。

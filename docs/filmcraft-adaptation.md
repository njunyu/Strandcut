# FilmCraft 功能与整体布局适配方案（源码实读）

> 对象：storytold/filmcraft main `ac0624e`（MIT OR Apache-2.0，浅克隆实读）。
> 本文每项标注源码路径为依据；与 `docs/filmcraft-study.md` 的关系：study 定三档借鉴，
> 本文定**整体布局适配 + 功能适配清单**。用户已确认可抄代码适配（MIT/Apache，保留声明+NOTICE 登记）。
> Strandcut 现状（2027-01-02 复核）：方案中的命令注册表、布局骨架、
> 调色/示波器/混音/效果浏览器等一二档功能均已落地；当前 UI 结构与
> 模块名以 [ui-layout.md](ui-layout.md) 与源码为准（本文件保留为方案
> 记录，文中旧 pane 名如 `source-monitor` 已在后续基线中移除）。

## 1. FilmCraft 布局系统实读

### 1.1 工作区：11 个内置，布局是数据不是代码
- `crates/ui-egui/src/dock.rs:184-185` `WORKSPACES`：Editing / Assembly / Color / Effects /
  Audio / Captions and Graphics / Lined Script / Vertical / Learning / Review / All Panels。
- 每个工作区 = 一棵分割树：`workspace_root()`（dock.rs:822 起）用 `hsplit/vsplit(Ratio|FixedFirst|FixedSecond, tabs(&[面板…], active), …)`
  声明。例 Editing（默认，dock.rs:930 起）：上半 Source组|Program|Properties组，
  下半 Project组|Tools(40px固定)|Timeline|AudioMeters(116px固定)。
- Color：左上示波器组+Program、左下 Project组+时间线、右列 LumetriColor/Effects（21% 宽）。
  Audio：左上 AudioTrackMixer组+Program、右列 EssentialSound/TextToSpeech。
  Vertical：Program 全高右列（9:16）。Assembly：Project 组占左 46%，Source 与 Program 并排。
- 停靠引擎不在本仓库：`craft::behavior::dock`（craft-ui 外部 crate），dock.rs 只命名面板+建内置布局；
  `dock_ui.rs`（786 行）绘制。用户布局存 `workspaces.json`（`WorkspacePrefs`，dock.rs:202），
  含 saved/overrides/current/last（关窗时布局下次恢复）、Reset/Save/Edit 命令。
- 顶栏切换器：`header.rs:168` `WorkspaceSwitcher`，命令 `window.workspace.*`。

### 1.2 面板清单：29 个 PanelKind
`dock.rs:13-47` `PanelKind::ALL`（29 个）：Project/MediaBrowser/Libraries/Info/Effects/Markers/
History/Source/EffectControls/AudioClipMixer/Metadata/Program/Timeline/Tools/AudioMeters/
AudioTrackMixer/LumetriColor/LumetriScopes/EssentialGraphics/EssentialSound/TextToSpeech/
Properties/Text/Script/Events/Progress/ReferenceMonitor/Timecode/ProjectNotes（+动态 Bin）。
面板实现在 `crates/ui-egui/src/panels/`（约 80 个文件，project.rs 1701 行最大）。

### 1.3 监视器：Source/Program 同一组件两实例
`panels/monitor.rs`（851 行）：`Which::{Source,Program}`，运行时状态 `UiState::monitors[0/1]`；
帧来自后台 FrameServer（`frames.rs` 2601 行），按 min(播放分辨率, 屏上分辨率) 取帧；
播放预取、scrub 先显最近缓存帧防黑闪。传输/视图/时间码拆 `monitor_transport.rs`/
`monitor_view.rs`/`monitor_time.rs`/`monitor_controls.rs`。

### 1.4 时间线结构
- 面板宿主 `panels/timeline.rs`：框架 Timeline 组件 + 本仓映射层；子模块
  `panels/timeline/{clips,drops,edits,menus,model,preview,probe,toolbar,waveforms}.rs`。
- 轨道模型 `crates/project/src/track.rs:305-310`：locked / sync_lock / muted（视频为 eye）/ solo。
- 底部行恒为 Tools|Timeline|AudioMeters（dock.rs `bottom_editing()`），所有工作区共用。

## 2. FilmCraft 功能实读（与布局相关部分）

| 功能 | 源码依据 | 实读要点 |
|---|---|---|
| 三点编辑 | `crates/edit/src/lib.rs:349 overwrite / 367 insert / 432 lift / 444 extract` | placements=(TrackId,TrackItem) 列表；Source 入出点+patch/target 轨道决定落点；lift 留空、extract 闭合 |
| 修剪工具组 | `crates/ui-egui/src/state.rs:9-28` Tool 17 个；`crates/edit/src/lib.rs:83 TrimMode{Ripple,Regular}`、1287 roll、1319 slip、1340 slide | Selection/TrackSelect±/Ripple/Rolling/RateStretch/Remix/Razor/Slip/Slide/Pen/Rectangle/Ellipse/Hand/Zoom/Type/VerticalType；工具栏分组飞出（`panels/tools.rs` ToolRail） |
| 调色面板 | `panels/lumetri.rs`；`crates/color/src/{grade,lut,spaces,transform,log}.rs` | Basic Correction/Creative/Curves(RGB+hue)/Color Wheels/HSL Secondary/Vignette 六段可折叠；编辑选中片段的 lumetri 效果实例，走 engine 命令 |
| 示波器 | `crates/scopes/src/{lib,paint,summary}.rs`；`panels/scopes.rs` 926 行 | 波形/矢量/直方图计数网格，后台 scope_worker |
| 效果浏览器 | `panels/effects.rs`（可搜索文件夹/效果/转场/预设）；`crates/project/src/effect.rs:1132 effect_defs()`，测试断言 >90 个（effect.rs:1234） | 效果定义即数据（参数 schema），面板/控件/agent 文档同源生成 |
| 音频混音台 | `panels/mixer.rs` 939 行 + `panels/mixer/show_hide.rs`；`crates/project/src/mixer.rs` | 每轨 strip：效果/发送槽、pan、自动化模式、M/S/R、dB 推子、电平表；拖动走 mixer.touch/release 命令，Latch/Touch/Write 录自动化；Clip Mixer 同构 |
| 命令系统 | `crates/engine/src/commands.rs`；header/menus 消费 | 稳定 id+标签+快捷键+enabled 原因；菜单/顶栏/快捷键/MCP 同源（study §1 已述） |

## 3. 布局适配方案（Slint 落点）

原则：**借工作区概念与面板组合，不借停靠引擎**（craft-ui 是 egui 生态，Slint 无对应物；
任意停靠/浮动窗在 Slint 自研成本 L 且收益低，study §3 已定）。适配形态 = 固定骨架 +
工作区页签切换左右面板组合 + 分隔条拖拽调宽 + 布局记忆。

### 3.1 骨架（对照 Editing 默认布局 dock.rs:930）
```
顶栏：品牌 | 文件操作 | 项目名        工作区页签（剪辑/调色/效果/音频/字幕）| 设置 | 导出
┌──────────┬──────────────────────┬──────────┐
│ 左面板    │  Source | Program    │ 右面板    │  ← 按工作区切换内容
│ (分类/    │  双监视器             │ (属性/    │
│  效果/    │                      │  调色/    │
│  混音)    │                      │  混音)    │
├──────────┴──────────────────────┴──────────┤
│ 剪辑栏 | 时间线（缩略图+波形+markers）| 电平表 │
└────────────────────────────────────────────┘
状态栏
```
与现状差异：现状单监视器、左分类固定、右属性固定、无电平表列。骨架三区+底行与现状同构，
改造是增量不是重写：`ui/app.slint` 布局层加工作区状态，panes 按状态显隐。

### 3.2 工作区定义（5 个，对照 FilmCraft 11 个裁剪）
| Strandcut 工作区 | 左面板 | 中 | 右面板 | 对照 FilmCraft |
|---|---|---|---|---|
| 剪辑 | 分类页签（媒体/音频/文本/字幕/转场/效果） | Source\|Program | 上下文属性 | Editing |
| 组装 | 素材库大网格 | Source\|Program | 基本属性 | Assembly |
| 调色 | 示波器 | Program（单） | 调色六段 | Color |
| 效果 | 效果浏览器 | Source\|Program | 效果控件（关键帧） | Effects |
| 音频 | 混音台 | Program（单） | AI 配音/降噪 | Audio |
| 字幕 | 字幕列表/自动字幕 | Program（单） | 字幕样式 | Captions and Graphics |

不做：Lined Script（剧本对齐，偏离用户群）、Learning/Review/All Panels（停靠系统产物）、
Vertical 独立工作区（竖屏靠画布预设+Program 自适应，已有）。

### 3.3 落点文件
- `ui/app.slint`：工作区状态属性+三区显隐切换；顶栏页签进 `panes/title-bar.slint`。
- 新增 panes：`source-monitor`（复用 preview-pane 组件参数化）、`color-pane`、`scopes-pane`、
  `effects-browser-pane`、`mixer-pane`、`meters-pane`；现有 library/inspector/timeline 复用。
- 分隔条：Slint TouchArea 拖拽改宽度属性，存 preferences（与语言/强调色同文件）；
  工作区选择+各区宽度记忆（对照 WorkspacePrefs 的 current/last，只做这两项，不做用户自定义工作区）。
- 双监视器帧源：Source 走现有 decode_thread 单帧请求通道（选中素材预览），Program 走播放合成；
  两路优先级进帧调度队列（一二档执行中）。

## 4. 功能适配清单（抄算法 / 借鉴重写 / 不做）

口径：抄算法=适配 FilmCraft 代码块并登记 NOTICE（MIT/Apache）；借鉴重写=按其设计自写；
工作量 S≤1天 M=2–4天 L=1–2周。

| # | 功能 | 方式 | 依据/落点 | 量 |
|---|---|---|---|---|
| 1 | 工作区页签+面板组合切换+布局记忆 | 借鉴重写 | dock.rs workspace_root 组合表 → app.slint 状态 | M |
| 2 | Source 监视器（素材预览/入出点） | 借鉴重写 | monitor.rs Which 双实例 → preview 组件参数化 | M |
| 3 | 三点编辑 insert/overwrite/lift/extract | 借鉴重写 | edit/lib.rs:349/367/432/444 语义 → core 新命令（逆操作） | M |
| 4 | 修剪：roll/slip/slide/rate-stretch | 借鉴重写 | edit/lib.rs:1287/1319/1340 → core 命令+时间线拖拽模式 | M |
| 5 | 工具栏分组飞出（同类工具一槽） | 借鉴重写 | panels/tools.rs ToolRail → 剪辑栏组件 | S |
| 6 | 调色六段面板结构 | 借鉴重写 | lumetri.rs 分段 → color-pane；像素算法见 #7 | M |
| 7 | 调色像素变换（曝光/曲线/色轮/HSL/暗角） | **抄算法** | crates/color/src/grade.rs 等 → media compose，NOTICE 登记 | M |
| 8 | 示波器计数网格 | **抄算法** | crates/scopes/src → media scopes | S–M |
| 9 | 效果浏览器（搜索/分类/点选应用） | 借鉴重写 | panels/effects.rs → effects-browser-pane；效果定义表驱动（一二档内） | M |
| 10 | 混音台 strip（推子/pan/M/S/电平） | 借鉴重写 | panels/mixer.rs → mixer-pane；core 轨道增 pan/solo 字段 | M |
| 11 | 响度 BS.1770 计算 | **抄算法** | crates/audio-dsp（study 二档） | S–M |
| 12 | 关键帧贝塞尔求值 | **抄算法** | crates/project/src/keyframe.rs 插值数学 | S |
| 13 | 轨道 locked/sync_lock | 借鉴重写 | track.rs:305-306 → core Track 增字段+命令（补审计缺口） | S |
| 14 | 电平表列（时间线右侧） | 借鉴重写 | dock.rs bottom_editing Meters 116px → meters-pane | S |
| 不做 | 任意停靠/浮动面板/用户自定义工作区 | — | craft-ui egui 生态，Slint 自研 L 成本 | — |
| 不做 | Pen/Rectangle/Ellipse/Type 图形工具、Remix、多机位、5.1、自动化录制 | — | 偏离短视频/AI 用户群（study §3） | — |
| 不做 | 自研编解码、整数 tick、快照撤销 | — | study §3 已定 | — |

## 5. 实施顺序

前置：一二档执行中（帧调度/缩略图/波形/markers/journal/命令注册表/调色基础/示波器/响度/贝塞尔），
本文与其重叠项（#7/#8/#11/#12）以一二档为准，不重复立项。

1. ~~**布局骨架**（#1+#14）~~ **已落地 2026-12-28**（批次4）：6 工作区页签（剪辑/组装/调色/效果/音频/字幕，现有真实面板组装）+三区切换+分隔条拖拽+布局记忆+时间线右侧电平表列（真实混音峰值，无信号明说）；顶栏与窗口标题去重融合（品牌/项目名只出现一次，Windows caption 同色待真机验证）。见 docs/command-registry.md。
2. ~~**双监视器+三点编辑**（#2+#3）~~ **已落地 2026-12-28**（批次5）：Source|Program 双显（剪辑/组装/效果，余单 Program）、Source 播放/scrub/I/O、patch/target、帧调度优先级（Program screen > Source prefetch）、insert/overwrite/lift/extract core 逆操作命令+快捷键（F9/F10/;/'）。见 docs/editing.md。
3. ~~**修剪工具组**（#4+#5+#13）~~ **已落地 2026-12-28**（批次5）：roll/slip/slide/rate-stretch core 命令+时间线拖拽模式、剪辑栏工具飞出分组（一槽五工具）、轨道 locked/sync_lock 模型+命令+轨道头图标（锁定拒绝编辑）。
4. ~~**调色/效果/音频工作区面板**（#6+#9+#10）~~ **已落地 2026-12-28**（批次6）：调色=示波器左+六段右，效果=浏览器左+关键帧/效果链右，音频=混音台+响度左+基础右。见 docs/color-audio.md。注：#7/#8/#11/#12 原定抄算法，实际以标准公式自有实现（未抄 FilmCraft 代码，NOTICE 如实登记），设计借鉴不变。

每步验收口径同既有纪律：双构建测试、覆盖率≥95%、视觉基线重录、双语、token 规范、
Windows 重打包真机复测；抄算法项逐项登记 NOTICE 并保留原版权声明。

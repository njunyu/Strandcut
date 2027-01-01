# 命令注册表 + 快捷键编辑器 + 工作区布局骨架

FilmCraft 研读第二档 #9/#15 + 布局适配 §3/#1/#14（见
docs/filmcraft-study.md、docs/filmcraft-adaptation.md）。
设计借鉴 FilmCraft（MIT OR Apache-2.0），实现为 Strandcut
自有代码，未复制其代码/素材/文案（见 NOTICE）。

## 命令注册表（#9）

`crates/strandcut-core/src/registry.rs` 是命令元数据的
单一事实源，每行包含：稳定 id（`area.action`，发布后不
改名，持久化键位以它为键）、双语标签/描述、菜单分类
（双语）、默认快捷键 + 可选别名、启用条件
（`Requirement`）与双语禁用原因、对应的 MCP 工具名、
是否可由 GUI 键盘分发/改绑。当前 85 条命令（批次5 新增三点编辑/源监视器/工具/轨道锁 21 条，首页批次2 新增 file.home），其中
GUI 可绑定的在设置页列出。

消费方（同源，不再各写一份）：

- **顶栏/剪辑工具栏/传输栏 tooltip**：标签 + 当前生效
  快捷键 + 禁用原因（如「撤销 (Ctrl+Z) — 没有可撤销的
  操作」），随撤销栈/选中/标记/导出状态刷新。
- **键盘分发**：Slint 只把规范化键名+修饰键交给 Rust，
  `Keymap::lookup` 查命令 id 后调用与按钮相同的回调；
  禁用命令按键会在状态栏给出原因，不静默无反应。
- **设置 > 快捷键**：注册表行直接生成编辑列表。
- **MCP 工具**：36 个工具的 title 与描述首句来自注册表
  （英文标签/描述），工具定义处只补 MCP 特有细节
  （参数/失败模式）；测试断言每个工具都有注册表行、
  每个注册表 MCP 行都是真实工具。

执行本身仍在各界面（GUI 回调 / MCP 分发到 core 命令），
注册表只管元数据：新增命令 = 注册表加一行 + 写 handler，
各界面自动获得标签/快捷键/描述。

默认快捷键（全部可在设置 > 快捷键改绑/解绑/恢复默认；当前
注册表 85 条命令）：文件/应用 Ctrl+N/O/S/I/E、Ctrl+0 首页、
Ctrl+, 设置；编辑 Ctrl+Z / Ctrl+Y（别名 Ctrl+Shift+Z）、S 分割、
Delete/Backspace 删除、Esc 取消、Q/W 波纹修剪、, / . 逐帧微调、
F9/F10 插入/覆盖、; / ' Lift/Extract、Shift+I/O 节目入出点、
Ctrl+Shift+O 清除、I/O/Shift+I 等源入出点命令 id 保留（单监视器
下作用于节目监视器）；播放 Space、J/K/L 穿梭、Home/End、Shift+Space；
工具 V/N/Y/U/R；标记 M、Shift+M、Ctrl+Shift+M；视图 Ctrl+= /
Ctrl+- / Shift+Z、Ctrl+1..6 工作区。原 `Shift+Delete` 波纹删除
快捷键已按统一删除基线移除，`edit.ripple_delete` 默认无绑定
（可在快捷键编辑器改绑）。Backspace 与 Ctrl+Shift+Z 为不可编辑
别名（改绑主绑定后别名失效）。

## 快捷键编辑器（#15）

设置 > 快捷键为真实编辑器（不再是只读列表）：

- 点击某行的按键按钮进入捕获态，按下新组合键即改绑，
  立即生效；Esc 取消捕获；只按修饰键不结束捕获。
- **冲突检测**：与其它命令的生效绑定（默认/已改绑/
  别名）冲突时拒绝并明说占用者（双语），保持捕获态可
  立即换一个键，原绑定不变。
- **解绑**：每行「解绑」按钮；**恢复默认**：一键清全部
  覆盖。改回默认值自动清除该行覆盖（行内高亮消失）。
- **持久化**：覆盖写入 preferences.txt 的
  `shortcut.<id>=<组合键|none>` 行；手改文件中的未知
  id/不可绑命令/非法值/冲突行在启动时忽略，不阻塞启动。
- 固定操作（拖拽 Alt 关吸附、Esc 关面板）在页脚明说，
  不做假可绑行。预设导入导出未做（后续批次评估）。

## 工作区布局骨架（当前）

工作区由顶栏/左栏导航切换（`workspace` 0..5，Ctrl+1..6 亦可），
骨架为固定三区（左侧面板 | 预览监视器 | 右侧属性）+ 底行
（剪辑条 | 时间线 | 状态栏/电平表），工作区是数据不是停靠树。
左栏顶部横向导航条当前为：媒体 / 音频 / 文字 / 效果（切左栏分类）
+ 调色 / 调音（切专用面板），当前三级面板均已落地、无占位页签：

| 工作区入口 | 左栏内容 | 右侧内容 |
|---|---|---|
| 媒体 / 音频 / 文字 / 效果 | 素材库对应分类（导入、素材列表、标题/字幕、效果浏览器、AI 入口） | 属性检查器（默认折叠，按功能展开分区） |
| 调色（Ctrl+3） | 示波器/曲线等 `ScopesPane` | 六段调色 + 曲线编辑等（`color-pane` / 调色面板） |
| 调音（Ctrl+5） | 混音台 `MixerPane` + BS.1770 响度读数 | 属性检查器 |
| 字幕等其余工作区 | 对应左栏分类/面板 | 按上下文展开的检查器分区 |

左右分隔条可拖拽调宽（绝对坐标跟踪，松手持久化）；布局持久化
为 preferences.txt 的 `workspace=` + `layout.<n>=左宽,右宽,分类,分区`
行，非法值钳制/回退默认。任意停靠/浮动/自定义工作区不做。
调色/示波器/混音/电平表/效果浏览器均已实现，详见
[color-audio.md](color-audio.md) 与 [ui-layout.md](ui-layout.md)。

## 电平表列（适配 #14）

时间线右侧电平表列显示 libav 播放器混音总线的真实左右峰值
（软限幅后采样，`player::bus_peaks`），显示带衰减。无数据时
（默认构建无音频、暂停、无声卡）衰减到空并显示「无信号」，
不假装有电平。响度（BS.1770）读数已落地（见
[color-audio.md](color-audio.md)）。

## 无边框单行顶栏（当前）

`no-frame: true`，40px 单行 `TitleBar`：左侧 logo + 品牌名 +
首页/新建/打开/保存（纯图标 ToolButton，tooltip 来自注册表）；
中间可拖拽标题区仅在工程名不同于品牌时显示项目名；右侧取消
导出（条件）/设置/主色导出/分隔线 + 自绘最小化/最大化/关闭；
Windows 上 8 向边缘拖拽缩放由 Win32 `WM_NCLBUTTONDOWN` 实现。
详见 [ui-layout.md](ui-layout.md)。

## 入口归属表（单一入口，2026-12-29 批4 落表）

每条命令只有一个规范归属地（canonical home），方案与
裁决见 docs/single-entry-plan.md。快捷键是系统层入口、
MCP 是独立界面，均不计入 GUI 入口数；下表「唯一 GUI
入口」只列按钮/控件所在处。「键盘」= 无按钮、只有
快捷键；「无 GUI」= 只有 MCP（或列表呈现本身）。
新增 GUI 入口先查本表：同动作已有归属地的，不再加
第二个按钮。守卫：`scripts/check-single-entry.sh` 与
`crates/strandcut-app/tests/single_entry_guard.rs`（CI
随 cargo test 跑）——同一回调在 ui/ 多个文件绑定即
报错，白名单仅 app.slint 转发层与表中注明的不同
页面/不同对象/导航预置；本表覆盖全部注册表命令 id
亦由该测试断言，注册表加命令必须同步加行。

| 命令 | 唯一 GUI 入口 |
|---|---|
| `file.new` | 编辑器顶栏新建；首页左栏新建（不同页面） |
| `file.open` | 编辑器顶栏打开；首页左栏打开（不同页面） |
| `file.save` | 顶栏保存 |
| `file.home` | 顶栏首页图标 |
| `file.import_media` | 左栏媒体/音频分类导入按钮（分类感知，同一归属地） |
| `file.export_video` | 顶栏导出（开导出面板，参数与确认在面板内） |
| `file.canvas` | 顶栏画布设置（项目属性；导出分辨率在导出面板，含「跟随画布」） |
| `app.settings` | 编辑器顶栏设置；首页左栏设置（不同页面） |
| `app.language` | 设置 > 通用（顶栏语言菜单已删） |
| `edit.undo` | 编辑条撤销 |
| `edit.redo` | 编辑条重做 |
| `edit.split` | 编辑条分割 |
| `edit.delete` | 编辑条统一删除（选中关键帧删关键帧，否则删片段；片段右键菜单同动作） |
| `edit.ripple_delete` | 无按钮/无默认快捷键（统一删除后移除独立入口；可在设置 > 快捷键改绑，当前分发与 `edit.delete` 同实现） |
| `edit.add_title` | 左栏文本分类 |
| `edit.add_subtitle` | 左栏字幕分类 |
| `edit.import_subtitles` | 左栏字幕分类 |
| `edit.export_subtitles` | 左栏字幕分类 |
| `edit.cancel` | 键盘 Esc（关面板/取消拖拽，系统层） |
| `edit.ripple_trim_head` | 键盘 Q |
| `edit.ripple_trim_tail` | 键盘 W |
| `edit.nudge_left` | 键盘 , |
| `edit.nudge_right` | 键盘 . |
| `edit.insert` | 键盘 F9（单监视器后无源监视器按钮） |
| `edit.overwrite` | 键盘 F10（单监视器后无源监视器按钮） |
| `edit.lift` | 键盘 ; |
| `edit.extract` | 键盘 ' |
| `edit.mark_in` | 键盘 Shift+I（节目入点，无按钮） |
| `edit.mark_out` | 键盘 Shift+O（节目出点，无按钮） |
| `edit.clear_marks` | 键盘 Ctrl+Shift+O |
| `source.mark_in` | 键盘 I（单监视器：作用于节目监视器，无独立源监视器按钮） |
| `source.mark_out` | 键盘 O（同上） |
| `source.clear_marks` | 键盘 Ctrl+Shift+I（同上） |
| `source.play_pause` | 键盘 Shift+Space（并入播放/暂停） |
| `source.append` | 无 GUI（单监视器后保留注册表命令，无按钮/快捷键） |
| `source.patch_video` | 无 GUI（同上） |
| `source.patch_audio` | 无 GUI（同上） |
| `tool.selection` | 编辑条工具组 |
| `tool.roll` | 编辑条工具组 |
| `tool.slip` | 编辑条工具组 |
| `tool.slide` | 编辑条工具组 |
| `tool.rate_stretch` | 编辑条工具组 |
| `track.toggle_lock` | 轨道头锁定 |
| `track.toggle_sync_lock` | 轨道头 sync-lock |
| `playback.play_pause` | 节目监视器播放（tooltip「节目播放 (Space)」） |
| `playback.shuttle_reverse` | 键盘 J |
| `playback.shuttle_stop` | 键盘 K |
| `playback.shuttle_forward` | 键盘 L |
| `playback.jump_start` | 节目监视器跳首 |
| `playback.jump_end` | 节目监视器跳尾 |
| `marker.add` | 键盘 M（标记显示在时间线标尺；旧标记面板已移除） |
| `marker.next` | 键盘 Shift+M |
| `marker.prev` | 键盘 Ctrl+Shift+M |
| `marker.list` | 无 GUI 按钮（标记面板已移除；命令保留） |
| `marker.update` | 无 GUI 按钮（同上） |
| `marker.delete` | 无 GUI 按钮（同上） |
| `history.panel` | 编辑条历史图标 |
| `view.toggle_snap` | 编辑条磁铁（设置页吸附行已删） |
| `view.zoom_in` | 编辑条右端缩放组 |
| `view.zoom_out` | 编辑条右端缩放组 |
| `view.fit` | 编辑条右端缩放组 |
| `workspace.editing` | 顶栏工作区页签 |
| `workspace.assembly` | 顶栏工作区页签 |
| `workspace.color` | 顶栏工作区页签 |
| `workspace.effects` | 顶栏工作区页签 |
| `workspace.audio` | 顶栏工作区页签 |
| `workspace.subtitles` | 顶栏工作区页签 |
| `project.info` | 无 GUI（MCP） |
| `media.list` | 无 GUI 按钮（左栏素材列表即呈现；MCP 查询） |
| `media.add_clip` | 左栏素材行添加 |
| `timeline.snapshot` | 无 GUI（MCP） |
| `track.add` | 无 GUI 按钮（MCP） |
| `clip.move` | 时间线拖拽片段 |
| `clip.trim` | 时间线拖拽片段边缘（工具组决定模式） |
| `clip.set_opacity` | 属性基本分区不透明度 |
| `clip.set_speed` | 属性变速分区 |
| `text.update` | 属性文本分区（标题/字幕文本与样式） |
| `ai.models_status` | 设置模型分类卡片状态（下载/删除同处） |
| `ai.auto_captions` | 左栏字幕分类自动字幕（开 AI 面板执行） |
| `ai.tts_voiceover` | 左栏音频分类 AI 配音 |
| `ai.denoise_clip` | 左栏音频分类 AI 降噪 |
| `ai.separate_clip` | 左栏音频分类人声/伴奏分离 |
| `ai.remove_background` | 左栏效果分类 AI 抠图 |
| `ai.upscale_clip` | 左栏效果分类 AI 超分 |
| `ai.stabilize_clip` | 左栏效果分类视频稳定 |

注册表外的 GUI 功能同样只有一个归属地：

| 功能 | 唯一 GUI 入口 |
|---|---|
| 代理开关/缓存占用/清理 | 设置 > 通用（左栏媒体分类只读「代理：开/关」状态行） |
| AI 模型下载/删除 | 设置模型分类卡片（AI 面板只给「去设置下载」导航） |
| 转场类型/时长 | 属性转场分区（左栏转场分类已删） |
| 效果添加 | 左栏效果浏览器（应用） |
| 效果调参/启停/删除 | 属性效果链（调参，与添加分工） |
| 基础调色 | 调色工作区六段（效果浏览器不再提供重叠的基础校正） |
| 轨道静音/独奏/增益/声像 | 混音台（轨道头只留可见/锁定/sync-lock + 只读静音指示；推子标注「轨道增益」，与属性「片段音量」区分作用域） |
| 属性分区切换 | 属性面板分区头（基本/变速/关键帧/转场/效果/文本文字页签；左栏添加动作只预置分区作导航） |
| 左栏分类切换 | 左栏分类页签（媒体/音频/文本/字幕/效果） |
| 源监视器开关 | 节目监视器标题行眼睛（源监视器 × 已删） |
| 导出参数 | 导出面板（分辨率/帧率含「跟随画布」） |
| 快捷键编辑 | 设置 > 快捷键 |
| MCP HTTP 服务器 | 设置 > 自动化 |
| 崩溃恢复 | 恢复横幅（首页/编辑器同一组件，当前页显示） |

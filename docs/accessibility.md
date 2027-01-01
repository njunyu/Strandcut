# 无障碍核查（Accessibility）

核查日期 2026-12-28；最近复核 2027-01-02（组件工程 2.0 落地后）。
对象为当前 Slint GUI。结论分级如实记录，不假装全达标；缺口按
优先级排在文末。

## 键盘操作

已实现（`ui/app.slint` FocusScope + Rust 侧处理，默认键位来自
`crates/strandcut-core/src/registry.rs`，全部可在 设置 > 快捷键
改绑/解绑/恢复默认，冲突检测见
[command-registry.md](command-registry.md)）：

| 快捷键 | 动作 |
|---|---|
| Space | 播放/暂停（节目监视器） |
| S | 在播放头分割选中片段 |
| Delete / Backspace | 删除选中片段 / 选中关键帧（统一删除） |
| Ctrl+Z / Ctrl+Y（别名 Ctrl+Shift+Z） | 撤销 / 重做 |
| Ctrl+S | 保存 |
| Home / End | 跳到开头 / 结尾 |
| Esc | 取消拖动 / 关闭面板 |
| Alt（拖动时） | 临时禁用吸附 |
| Ctrl+N / Ctrl+O / Ctrl+I / Ctrl+E | 新建 / 打开 / 导入素材 / 导出 |
| Ctrl+, | 设置全页进出 |
| Ctrl+0 | 返回首页 |
| Ctrl+1..6 | 切换工作区（剪辑/组装/调色/效果/音频/字幕） |
| Ctrl+= / Ctrl+- / Shift+Z | 时间线放大 / 缩小 / Fit |
| Q / W | 波纹修剪头 / 尾到播放头 |
| , / . | 片段逐帧左/右微调 |
| I / O、Shift+I/O、Ctrl+Shift+I/O | 入/出点标记与清除（单监视器模式下均作用于节目监视器；`source.*` 命令 id 保留兼容） |
| F9 / F10 | 插入 / 覆盖编辑（单监视器后无独立源监视器按钮） |
| ; / ' | Lift / Extract |
| V / N / Y / U / R | 选择 / 滚动 / 滑移 / 滑动 / 速率伸缩工具 |
| J / K / L | 倒放 / 停 / 正向穿梭 |
| M、Shift+M、Ctrl+Shift+M | 在播放头添加标记 / 下一个 / 上一个标记 |
| Shift+Space | 播放/暂停（`source.play_pause` 命令，单监视器下并入播放控制） |
| `[` / `]` | 选中关键帧左右步进（直接渲染在轨道上的菱形） |

`Shift+Delete` / `Shift+Backspace` 波纹删除快捷键与独立波纹删除按钮
已按统一删除基线移除（`edit.ripple_delete` 命令保留，可在设置 >
快捷键改绑）。

2026-12-29 组件工程化批补齐：自研交互件（IconButton / TabButton /
KeyframeToggle / 类目页签 / 混音 M/S 等）全部 Tab 可达 + 可见
焦点环 + Space/Return 激活（鼠标点击不抢焦点，空格播放快捷键不受
影响），toggle/tab/slider 无障碍语义补全（Splitter 可增减步进），
历史/标记行补 accessible 声明。详见
[component-engineering.md](component-engineering.md) §5。

2027-01-01 组件工程 2.0：`tests/component_behavior.rs` 用 headless
Slint 测试后端验证 IconButton / TabButton / KeyframeToggle /
Splitter / ColorPalettePicker 的可访问角色、标签、enabled/checked/
selected 状态、默认动作、Tab→Space/Return 键盘激活与指针拖拽；
`ColorPalettePicker` 无背景开关补 `accessible-action-default`。

缺口：Tab 焦点顺序未做系统设计（焦点链未逐项实测），列表行
（素材/历史/标记）无键盘导航，时间线片段无键盘选择/微调
（方向键 nudge 是指令化快捷键而非片段焦点导航）。纯键盘完成
完整剪辑流程目前**不成立**。

## 纯图标按钮

顶部栏与剪辑工具栏为纯 SVG 图标（见 [ui-layout.md](ui-layout.md)、
[ui-components.md](ui-components.md)）：每个按钮有双语 tooltip
（名称+快捷键），同一文本作 `accessible-label`，
`accessible-role: button`。悬停/按下/禁用/选中四态齐全。
tooltip 使用 Slint 1.19 内置 `Tooltip` 元素（指针输入透传、
无悬停闪烁），早期自绘 `PopupWindow` 实现已移除。

## 对比度（WCAG 2.x 相对亮度比）

对比度不再是手工表：token 值与配对规则在
`crates/strandcut-app/ui/tokens.json`，逐对实测比值生成到
[design-tokens.md](design-tokens.md#contrast-audit)，由
`tests/ui_contract.rs` 机械门禁（文字 4.5:1、图形 3:1；
`text` role 对 bg-window/bg-pane/bg-panel/bg-row/bg-button
五个表面逐一审计，`graphic` role 对声明的 `on` 表面审计）。

2027-01-01 修复：obsidian 深色调色板落地后手工审计表已与 token
漂移——实测 `text-muted`(#7a7a7a) 与 `text-faint`(#6b6b6b)
在 bg-pane 上仅 4.36:1 / 3.52:1（bg-button 上 3.71 / 2.99），
未达小字 AA。已将 text ramp 抬升为 text-dim #9c9c9c /
text-muted #949494 / text-faint #8c8c8c，全部 text token 在全部
五个表面 ≥ 4.5:1（最低 text-faint on bg-button 4.73:1）；
图形 token（playhead、meter、curve、solo/mute、accent-light
focus ring）均 ≥ 3:1。观感变化需在 Linux 重录视觉基线。

## 缺口清单（优先级）

1. Tab 焦点顺序与可见焦点环：需逐 pane 设计并实测（组件级
   单件可达与激活已有行为测试，跨 pane 焦点链未验）。
2. 时间线键盘选择与方向键微调片段位置/入出点。
3. 列表行键盘导航（素材/历史/标记行 focus 与方向键）。
4. 屏幕阅读器实测（Windows Narrator / NVDA，未验证）。
5. 高对比度/浅色主题（token 已单点化且可生成，未做）。
6. 动效减弱（prefers-reduced-motion 等价设置）未做。
7. 中文全量画廊/状态板的屏幕阅读器朗读与真机复核未做。

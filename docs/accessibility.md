# 无障碍核查（Accessibility）

核查日期 2026-12-28，对象为当前 Slint GUI。结论分级如实记录，
不假装全达标；缺口按优先级排在文末。

## 键盘操作

已实现（`ui/app.slint` FocusScope + Rust 侧处理）：

| 快捷键 | 动作 |
|---|---|
| Space | 播放/暂停 |
| S | 在播放头分割 |
| Delete / Backspace | 删除选中片段 |
| Shift+Delete | 波纹删除 |
| Ctrl+Z / Ctrl+Y | 撤销/重做 |
| Ctrl+S | 保存 |
| Home / End | 跳到开头/结尾 |
| Esc | 取消拖动/关闭面板 |
| Alt（拖动时） | 临时禁用吸附 |
| Ctrl+N/O/I/E | 新建/打开/导入/导出 |
| Ctrl+1..6 | 切换工作区 |
| Ctrl+= / Ctrl+- / Shift+Z | 时间线缩放 / Fit；Ctrl+0 返回首页 |
| I / O | 源入/出点（Shift+I/O 节目入/出点） |
| F9 / F10 | 插入 / 覆盖编辑 |
| ; / ' | Lift / Extract |
| V / N / Y / U / R | 选择/滚动/滑移/滑动/速率伸缩工具 |
| Shift+Space | 源监视器播放/暂停 |

全部快捷键可在设置 > 快捷键改绑/解绑/恢复默认（冲突
检测，见 docs/command-registry.md）；上表为默认值。

2026-12-29 组件工程化批补齐：自研交互件（IconButton/
TabButton/类目页签/混音 M/S/链接行等）全部 Tab 可达 +
可见焦点环 + Space/Return 激活（鼠标点击不抢焦点，
空格播放快捷键不受影响），toggle/tab/slider 无障碍
语义补全（Splitter 可增减步进），历史/标记行补
accessible 声明。详见 docs/component-engineering.md §5。

缺口：Tab 焦点顺序未做系统设计（焦点链未逐项实测），
列表行（素材/历史/标记）无键盘导航，时间线片段无键盘
选择/微调（方向键 nudge）。纯键盘完成完整剪辑流程目前**不成立**。

## 纯图标按钮

顶部栏与剪辑工具栏为纯 SVG 图标（见 docs/ui-components.md）：
每个按钮有双语 tooltip（名称+快捷键），同一文本作
`accessible-label`，`accessible-role: button`。悬停/按下/禁用/
选中四态齐全。tooltip 无延迟显示。

## 对比度（WCAG 2.x 相对亮度比，theme.slint token 实测计算）

| 前景 | on bg-pane #1e1e1e | on bg-window #191919 | 判定（小字 ≥4.5） |
|---|---|---|---|
| text-secondary #cccccc | 10.38 | 10.95 | ✓ |
| text-status #bbbbbb | 8.68 | 9.16 | ✓ |
| text-track #aaaaaa | 7.18 | 7.57 | ✓ |
| text-dim #999999 | 5.85 | 6.17 | ✓ |
| text-muted #969696 | 5.64 | 5.94 | ✓（2026-12-28 由 #888888 提升） |
| text-faint #8a8a8a | 4.83 | 5.09 | ✓（2026-12-28 由 #777777=3.72 不达标修复） |
| accent-warn #ffd97a | 12.27 | 12.94 | ✓ |
| accent-light #9ec7ee | 9.41 | 9.93 | ✓ |
| error #ff8888 | 7.25 | 7.64 | ✓ |
| 白字 on primary #3a6ea5 | 5.31 | — | ✓ |
| playhead #e33b3b | 3.93 | 4.15 | 非文字图形元素，≥3:1 ✓ |

修复前 text-faint 在素材库/检查器的辅助文字上为 3.72:1，不达
小字标准，已提升 token 并保持层级（muted 同步提升）。

## 缺口清单（优先级）

1. Tab 焦点顺序与可见焦点环：需逐 pane 设计并实测。
2. 时间线键盘选择与方向键微调片段位置/入出点。
3. 滑杆键盘增减（方向键）与数值输入框替代。
4. 屏幕阅读器实测（Windows Narrator / NVDA，未验证）。
5. 高对比度/浅色主题（theme token 已单点化，具备条件，未做）。
6. 动效减弱（prefers-reduced-motion 等价设置）未做。

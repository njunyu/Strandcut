# 组件工程 2.0 方案与执行记录（2027-01-01）

状态：审阅通过并执行。三项拍板：对比度统一 4.5:1（接受观感
变化、重录基线）、`tokens.json` 严格生成 `theme.slint`、状态画廊
为独立 `ui-gallery` 二进制 + feature 门控（不进发布包）。
执行结果与量测见 [component-engineering.md](component-engineering.md) §8。

## 0. 起点判定

组件工程 1.0（2026-12-29）已完成八项验收（目录/命名/token/状态
矩阵/无障碍/视觉基线/文档/守卫），但对照大厂设计系统仍缺四层：
token 管线数据化、组件契约机器可读、组件行为可测、状态可视觉
验收，以及换取流程治理。

起案时实测到的实证缺口：`docs/accessibility.md` 的手工对比度表
与 `theme.slint` 色值已漂移，当前 `text-muted`(#7a7a7a) /
`text-faint`(#6b6b6b) 在 bg-pane 上仅 4.36:1 / 3.52:1，不达
WCAG AA 小字标准（文档仍记录旧色值 5.64 / 4.83）。

## 1. 批 A：Token 管线 + 对比度自动门禁（已完成）

- `crates/strandcut-app/ui/tokens.json` 为唯一源：54 色 + 17 尺寸，
  每枚颜色带 role（surface/accent/border/text/graphic/domain）、
  usage；对比度规则（`text_surfaces`、阈值 text 4.5 / graphic 3.0、
  额外配对）同文件声明。
- 严格生成：`ui/theme.slint` 与 `docs/design-tokens.md` 由
  `tests/ui_contract.rs` 生成并逐字节校验；`theme.slint` 仍是唯一
  允许颜色字面量的文件。
- 对比度门禁：`cargo test` 内用 WCAG 相对亮度计算全部配对
  （63 对），任一不达标即失败；不依赖 Python 或外部工具。
- 修复：text-dim/muted/faint 抬升为 #9c9c9c / #949494 / #8c8c8c，
  所有 text token 在 5 个表面 ≥ 4.5:1（最低 4.73:1）。
- 生成命令：`STRANDCUT_UPDATE_UI_CONTRACT=1 cargo test
  -p strandcut-app --test ui_contract`。
- 不做：不引入 Style Dictionary / Node 工具链。

## 2. 批 B：组件契约 manifest + API 快照 + 生成文档（已完成）

- `ui/components/manifest.json`：11 个导出基础件的 props（类型/
  方向/默认值）、callbacks（参数）、states、a11y role/attributes、
  stability、summary；与源码双向校验（多声明/漏登记/类型/默认值
  不符均失败）。
- `docs/components.md` 由 manifest 生成（替代 component-engineering
  §4 手工表）；`component_guard` 文档覆盖检查改指该文件。
- `ui/components/component-api.snapshot`：API 快照，diff 即 API
  变更；破坏性变更须显式重生成并在 CHANGELOG 记录（流程写入
  docs/ui-components.md）。
- 顺手修复：`ColorPalettePicker` 无背景开关补
  `accessible-action-default`（行为测试暴露缺失）。

## 3. 批 C：组件行为测试 + 状态画廊（已完成；像素基线待录制）

- `crates/strandcut-app/tests/component_behavior.rs`（7 项）+ dev
  依赖 `i-slint-backend-testing`（默认 feature；`internal` feature
  在发布包中缺字体无法编译，已避开，改用
  `slint::Window::dispatch_event` 注入指针/键盘）+ 测试包装件
  `ui/test-harness.slint`（build.rs 编译到 OUT_DIR，单独开启
  debug info，不进 app）。
- 覆盖：IconButton 语义/默认动作/禁用/指针点击/Tab→Space/Return
  （点击不抢焦点）；TabButton tab 角色与 item-selected；
  KeyframeToggle checkable/checked；Splitter slider 无障碍值/
  范围/步进 + 拖拽夹紧/resized；ColorPalettePicker 展开切换与
  无背景开关。
- 状态画廊：`ui/gallery.slint` + `src/bin/ui_gallery.rs`，
  `[[bin]] strandcut-ui-gallery` required-features `ui-gallery`；
  build.rs 仅在 feature 开启时编译 gallery（先于 app.slint）。
  守卫 `gallery_covers_base_components` 要求 manifest 每个 base
  组件被实例化。运行：
  `cargo run -p strandcut-app --features ui-gallery --bin strandcut-ui-gallery`，
  `STRANDCUT_GALLERY_LANG=en` 切英文。
- 画廊像素基线（2027-01-02 补齐）：`ui/gallery-snapshot.slint`
  960×600 ASCII 状态板 + `tests/gallery_snapshots.rs` 用 Slint 软件
  渲染器离屏渲染 + 内置 Bitstream Vera 字体（`ui/fonts/Vera.ttf.b64`，
  经 fontique 固定）录制并比对 rest/hover/pressed/focus 四张基线
  （`docs/gallery-baseline/*.png.b64`，通道阈值 2、容差 0.5%）；
  `scripts/gallery-regression.sh` 为其包装（`--update` 录制），
  CI 新增 `gallery` 作业。中文全量页面无像素基线（ASCII 化是为了
  跨平台字体确定性）。

## 4. 批 D：治理（已完成）

- 组件决策树、stability、破坏性变更与弃用流程写入
  docs/ui-components.md；AGENTS.md §4/§3 更新。
- 守卫扫描根扩到 gallery.slint / test-harness.slint
  （component_guard + scripts/check-ui-tokens.sh）。
- CI：visual-regression 作业增加画廊编译检查；supply-chain 作业
  的 token 脚本自动覆盖 gallery。

## 5. 剩余项

1. Linux 重录 16 场景视觉基线（token 抬升影响；必需）。
2. 中文全量画廊页面的像素基线（状态板为 ASCII 化跨平台确定性
   仅英文；中文界面靠人工/局部复测）。
3. 屏幕阅读器真机、Tab 全 pane 焦点顺序、高对比度/减少动效
   （既有清单，见 docs/accessibility.md）。

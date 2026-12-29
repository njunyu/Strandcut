# 首页项目列表页方案（已实现，2026-12-29）

目标：启动进入项目列表首页（参考截图结构，不抄 Concat 品牌/素材）：左栏
「新建项目 / 打开项目」+ 底部链接，右栏「欢迎回来」+ 项目卡片网格
（封面缩略图、时长角标、名称、相对时间、分辨率）。点卡片进编辑器，
编辑器可返回首页。

> **实现状态**：三批落地——批次 1 数据层（`recent.rs` + 封面选取 +
> `cover-` 缩略图缓存）、批次 2 UI 与接线（`home-pane.slint`、页面切换、
> dirty 确认、恢复横幅、file.home Ctrl+0）、批次 3 收尾（首页 zh/en
> 视觉回归基线 `docs/visual-baseline/home-{zh,en}.png`，经
> `STRANDCUT_HOME_FIXTURE` 注入假 recent；覆盖率门禁实测）。
> 与方案的偏差：封面未新增 `Job::Cover`，复用 Thumb job +
> `ThumbKey::cover`（480px）；卡片网格用宽度推导列数的 GridLayout
> （Slint 1.19 无 FlowLayout）；返回首页后 session 释放为空占位
> （§5.4 推荐方案），首页键盘门控只放行 file.new/file.open。
> 未验证：Windows 真机（启动进首页、rundll32 链接、dirty 对话框、
> 文件关联直达编辑器）。

## 1. 现状（源码核实，2026-12-29）

| 能力 | 现状 | 位置 |
|---|---|---|
| 启动流程 | 无首页：直接建空项目进编辑器；argv[1] 有路径则打开该项目，失败静默退回空项目 | `crates/strandcut-app/src/main.rs:340` `main()`，`:370` argv 处理 |
| 窗口结构 | 单 `MainWindow`（1520 行），编辑器即全部；`workspace: int` 切 6 工作区，无「页面」概念 | `crates/strandcut-app/ui/app.slint:34,107` |
| 新建/打开 | 回调已存在：`on_new_project` / `on_open_project`（rfd 文件对话框），替换 session 前 `shutdown_clean()`；**dirty 时无确认直接丢弃**（只有窗口关闭有确认 `main.rs:498`） | `main.rs:3964,3980` |
| 项目存储 | 单 JSON `.strandcut.json`，原子写（临时文件+rename），旧 `.scrubline.json` 可开 | `crates/strandcut-core/src/project_io.rs:88,118` |
| 项目元数据 | `Project{name, media, timelines, active_timeline_id, export_settings}`，**无创建时间/修改时间字段**；画布在 `Timeline{width,height,fps}`；时长可算 `Timeline::duration_secs()`（全轨道 clip 末端最大值） | `model.rs:935,538,616` |
| 最近项目 | **不存在**（全仓 grep `recent` 无相关代码） | — |
| 偏好持久化 | `preferences.txt`（key=value 行，`save_pref_block` 按前缀整块替换，保无关行）；配置目录 Win `%APPDATA%\Strandcut` / Linux `$XDG_CONFIG_HOME/strandcut` | `crates/strandcut-app/src/i18n.rs:166,206,356,365` |
| 用户数据目录 | `user_data_dir()`（日志/模型/journal），含改名前旧目录回退 | `crates/strandcut-core/src/diag.rs:60,118` |
| 缩略图 | 已有完整管线：ffmpeg 抽一帧 JPEG（`-ss` 前置快速 seek）、磁盘缓存（指纹键、mtime LRU、512MB 上限）、内存 LRU、占位块不闪烁、>1080p 只用代理抽帧；宽度参数化 `build_thumb_args(source,time,width_px)`，时间线用 160px | `crates/strandcut-media/src/thumbs.rs:44,225,253,311` |
| 后台任务 | `TimelineMediaManager`：优先级队列、去重、取消、事件回 GUI（Thumb/Peaks 两类 Job） | `crates/strandcut-app/src/timeline_media.rs:146,223,299` |
| 媒体路径 | 项目内可存相对路径，按项目目录解析 `resolve_media_path(media_base(), path)` | `session.rs:775,1246` |
| 崩溃恢复 | journal + autosave 版本环，`pending_recovery` 在编辑器横幅提示 | `session.rs:338,392`，`ui/panes/recovery-banner.slint` |
| 命令注册表 | `file.new` / `file.open` 已注册（tooltip/快捷键/MCP 同源，83 条） | `crates/strandcut-core/src/registry.rs:186,200` |
| i18n | 双语字符串表宏，一行双语、缺译编译不过 | `i18n.rs` `string_table!` |
| 视觉回归 | Xvfb 截图 zh/en 对基线，容差 0.5%；环境变量钩子先例 `STRANDCUT_SELECT_FIRST_CLIP` | `scripts/visual-regression.sh`，`main.rs:383` |

结论：缺的只有三件——最近项目数据、首页 UI/页面切换、卡片封面选取。
其余（打开/新建/缩略图/缓存/后台队列/恢复）全部复用。

## 2. 数据模型：最近项目

新文件 `crates/strandcut-app/src/recent.rs`（纯逻辑+IO，可单测；
不进 core——core 不感知「最近」这种 UI 概念，分层门禁
`scripts/check-layers.sh` 不受影响）。

存储：配置目录下独立 `recent-projects.json`（与 `preferences.txt`
同目录，`i18n::user_config_dir()`），不用 preferences 行格式——
路径含任意字符，JSON 免转义坑。原子写复用
`save_project_atomic` 的临时文件+rename 模式（在 recent.rs 内
同法实现，不改 core API）。

```json
{ "version": 1, "entries": [
  { "path": "D:\\...\\demo.strandcut.json",
    "name": "demo",
    "last_opened_unix": 1798000000,
    "canvas_width": 1920, "canvas_height": 1080,
    "duration_secs": 46.2,
    "cover": { "media_path": "...", "source_time_secs": 1.0 } }
] }
```

- 上限 24 条，超出丢最旧；同路径去重并置顶（路径规范化：
  Windows 大小写不敏感比较、统一分隔符）。
- 元数据是**缓存**不是真相：打开/保存成功时刷新
  （name 取 `Project.name`，画布取 active timeline，
  时长取 `duration_secs()`，cover 见 §3）。首页渲染不读
  项目文件、不探媒体——启动零阻塞。文件被外部改过导致
  元数据过期可接受，下次打开自愈。
- 相对时间（「4 天前」）由 `last_opened_unix` 现算，
  双语格式化纯函数（刚刚/N 分钟前/N 小时前/N 天前/日期）。
- 条目失效（文件不存在/不可读）：卡片灰显 + 「文件不存在」
  标记，点击报错并提供「从列表移除」；不自动删（移动硬盘
  拔了不该丢记录）。右键/角标菜单：打开、从列表移除、
  在文件夹中显示（后者可选，二期）。
- 写入时机：打开成功、另存为成功、普通保存成功（刷新
  时长/封面）。新建未保存项目不入列表（无路径）。
- 损坏/版本不符的 recent 文件：忽略并重建，不报错阻塞启动
  （与 preferences 读取容错一致 `i18n.rs:356`）。

## 3. 卡片封面缩略图

- 选取规则（纯函数，单测）：active timeline 中按显示顺序
  （视频轨在上，`session::display_track_order`）找第一个
  可见轨道上的 Video/Image clip，取
  `source_time = clip.source_in_secs + min(1.0, duration/2)`
  避开黑场首帧；无视频/图片 clip（纯音频/标题项目）→
  占位图（胶片图标 + 深色底，同截图第三张卡）。
- 生成：复用 `thumbs::extract_thumbnail`，宽度 480px
  （卡片约 270px 宽，HiDPI 需 2x；时间线 160px 不够）。
  缓存键需区分宽度：`ThumbKey` 现为指纹+时间，文件名
  `thumb-…`；方案给封面单独前缀 `cover-` 同目录存放，
  `prune_thumb_cache` 的过滤条件同步扩展，否则封面
  永不回收。>1080p 源沿用代理规则（`thumb_source_decision`），
  代理未就绪先占位、就绪后补——但首页不在编辑会话内，
  代理状态无从查；简化：封面抽帧允许直抽原片一帧
  （单帧 `-ss` seek 成本低，不同于时间线批量抽帧），
  在文档明说此例外。
- 调度：复用 `TimelineMediaManager` 新增 `Job::Cover`
  （或泛化 Thumb job 带宽度/前缀参数），优先级低于
  前台帧；首页打开时批量请求、事件回来逐张点亮，
  占位几何固定不重排（沿用 ThumbView ready 模式）。
- 封面信息（media 绝对路径+时间）随 recent 条目缓存，
  首页无需打开项目即可抽帧；媒体文件丢失 → 占位图，
  不报错。

## 4. UI 与页面切换

- `ui/panes/home-pane.slint` 新面板 + `types.slint` 加
  `ProjectCardView{ name, meta-label, duration-label,
  image, has-image, missing }`；`app.slint` 加
  `page: int`（0=首页，1=编辑器），编辑器整树
  `if page == 1`、首页 `if page == 0`。Slint 条件实例化
  会销毁/重建编辑器子树——切回编辑器时模型由 Rust 侧
  `after_edit` 全量重推（现有机制），播放状态本就不跨页。
  需实测切换耗时与状态恢复（滚动位置、选中 clip 在
  AppState/Session 里，不在 UI 树，预期无损）。
- 左栏：新建项目（主按钮）、打开项目；底部链接：
  文档 / 键盘快捷键 / GitHub / 报告问题——只放真实
  目标（仓库 README、快捷键设置页、GitHub 仓库、
  GitHub Issues），用系统浏览器打开；无 Discord 等
  不存在渠道，不放假链接。截图的「Concat Hub」推广卡
  不做（无对应服务），位置留空或放版本/更新说明入口。
- 右栏：标题「欢迎回来」+ 卡片网格（FlowLayout 或
  定列 GridLayout + ScrollView 隐藏滚动条，沿用现
  滚动条规范）；空列表时空状态文案 + 新建/打开按钮。
- 主题/i18n：全部走 theme token（`check-ui-tokens.sh`
  门禁），新字符串进双语表；深色控件规范沿用。
- 返回首页入口：编辑器顶栏加首页图标按钮（命令注册表
  新增 `file.home`，快捷键可选 Ctrl+0），与
  `file.new/open` 同源 tooltip。首页时隐藏工作区页签/
  导出等编辑器顶栏元素，标题栏只留 Strandcut
  （与「移除未命名」要求一致）。

## 5. 启动与切换流程

1. 无 argv：进首页（不再自动建空项目）。有 argv 项目路径：
   直接进编辑器打开（文件关联行为不变），失败时进首页
   并在状态区报错（修现状静默退回空项目 `main.rs:372`）。
2. 首页新建 → 现 `on_new_project` 逻辑 + 切 page=1；
   打开/点卡片 → 现 `on_open_project` 的 session 替换
   逻辑抽成 `open_path(path)` 共用，成功后写 recent、
   切 page=1、恢复横幅照常。
3. 编辑器返回首页：dirty 时弹确认（保存/不保存/取消，
   复用关闭确认的 rfd 对话框模式 `main.rs:498`）；
   顺带把新建/打开的 dirty 无确认丢弃一并修掉
   （同一确认函数三处共用）。
4. 返回首页后 session 保留还是释放：**释放**
   （`shutdown_clean()` 后回到无会话状态，AppState
   session 改 `Option<Session>` 或保留空项目占位）。
   影响面：AppState 全部回调假设 session 存在——
   占位空项目方案改动小（首页时回调不可达，
   顶栏/快捷键按 page 门控），推荐占位方案，
   但须防首页快捷键误触编辑命令（page 门控统一拦截）。
5. 崩溃恢复：未命名项目 journal 恢复提示目前在编辑器；
   首页启动时若有 pending recovery，首页顶部横幅提示
   「恢复未保存项目」点进编辑器。已保存项目的恢复仍在
   打开后提示，不变。

## 6. 测试与门禁

- `recent.rs` 单测：去重/置顶/上限/路径规范化（Win
  大小写）、损坏文件容错、相对时间格式化双语、
  原子写往返。覆盖率门禁 95% 不降（逻辑放 lib 侧，
  main.rs 只接线）。
- 封面选取纯函数单测：多轨顺序、隐藏轨跳过、纯音频
  占位、source_in 偏移。
- 视觉回归：新增首页 zh/en 基线（空列表 + 注入假
  recent 的环境变量钩子，如 `STRANDCUT_HOME_FIXTURE`，
  沿用 `STRANDCUT_SELECT_FIRST_CLIP` 先例）；编辑器
  基线因 page 条件化需确认 0.0000% 不变。
- clippy 双构建 / fmt / token 检查 / 分层检查照常。
- Windows 真机复测：启动进首页、卡片封面、返回首页
  dirty 确认、文件关联直达编辑器。

## 7. 工作量与分期

- 一期（本方案）：recent 数据 + 首页 UI + 封面 +
  切换/dirty 确认 + 恢复横幅 + 测试/基线。
  估 2–3 批提交（数据层 / UI / 接线收尾）。
- 二期可选：卡片右键菜单（重命名项目、在文件夹中
  显示、删除项目文件需强确认）、搜索/排序、列表视图、
  新建项目模板（分辨率预设）。

## 8. 拍板结果（已按此实现）

1. 左栏底部链接：文档（仓库 README）/ GitHub 仓库 / 报告问题
   （GitHub Issues），系统浏览器打开；无快捷键链接、无推广卡。
2. 首页不保留「最近」之外的入口（无模板/示例项目）。
3. 返回首页快捷键 Ctrl+0（命令 `file.home`）；原 Ctrl+0 的
   适应时间线宽度（view.fit）改 Shift+Z 消冲突。

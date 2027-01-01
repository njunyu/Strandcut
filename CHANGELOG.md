# 变更日志（Changelog）

本文件记录 Strandcut 的重要变更，格式遵循
[Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [docs/release.md](docs/release.md) 的版本规则（0.1.0 起步，末位每发一版 +1，到 100 进中间位）。

> **发布状态（如实说明）**：`0.1.11` 于 2026-12-29 发布
> （含首页/设置全页面/入口去重/组件工程化/人声伴奏分离；
> `0.1.1` 同日为首个正式版本，`0.1.0` 为未单独发布的
> 开发里程碑，条目按 git 历史回填，开发始于 2026-12-27）。

## [Unreleased] - 2027-01-01

### 修复（Fixed）

- **PCM 音频的 mov 黑屏无声**（尼康/单反 DSC_*.MOV 等）：这类流
  不带声道布局掩码（UNSPEC order），libav 解码线程在创建 swr
  重采样器时于 ffmpeg 绑定内部 panic（`mask().unwrap()`），随后
  swr 又以 `AVERROR_INPUT_CHANGED` 拒帧——解码线程崩溃导致监视器
  黑屏无声。修复：布局无掩码时回退标准布局并规范化帧布局标记；
  新增回归测试 `libav_decodes_mov_with_unmasked_pcm_audio`（合成
  pcm_s16le mov 全程解码）。实测 46.6s/2331 帧 1080p50 素材完整
  解码，音频块正常产出。

- **播放无声音（音频时钟与解码背压死锁）**：即使视频正常播放、设备
  打开成功，音频也可能长时间静音。根因有三层：`AudioOutput` 只接受
  `F32` 设备格式；音频时钟把欠载补零也计入播放进度，导致播放头越过
  尚未解码的音频块，`fill_audio` 将其当作过期块丢弃；`fill_audio`
  还会在等待音频时向环形缓冲注入未来静音，且视频 `sync_channel` 的
  背压会阻塞同一解码线程，使音频块永远追不上播放头。修复：cpal 回调
  支持 F32/I16/U16/I32/U32/F64/U8 并区分真实样本与欠载样本；欠载时
  音频时钟暂停、`fill_audio` 不再注入未来静音并周期性重锚混音游标；
  `decode_step` 先转发音频、视频满则丢弃预览帧，预卷音频块及时清理。
  实测 `DSC_2918.MOV` 混音峰值恢复至 -13 dB（与源文件一致），
  新增回归测试 `fill_cpal_output_converts_samples_and_counts_underrun`
  与 `playback_delivers_real_audio_without_starvation`。

- **50Mbps/50fps MOV 播放卡顿、拖动窗口与点击失效**：debug 下原片解码
  仅 49.5fps 且 GUI 线程每 tick 白做合成 + 每采样关键帧求值 + 音频混音
  阻塞输入，50ms 定时器长期超载，Win32 模态移动/缩放循环又与定时器
  抢同一线程。修复（P1-1..5）：仅在 `dirty` 或活跃集变化时提交合成；
  音频混音按音频帧计算增益并线性过渡（消除每采样 `evaluated_at`）；
  预览合成与效果链移入 `composite_worker` 后台线程（GUI 仅非阻塞取
  最新成品帧，带 generation 过滤与不阻塞的 drop 关闭）；代理判定加入
  码率（>20Mbps）与帧率（>30fps）重载条件，使 1080p50 也生成
  960×540 代理；窗口原生拖动/缩放期间 `native_move_active` 告知 50ms
  tick 跳过负载。新增 `composite_worker` 与音频混音回归测试。

- 可诊断性（批 1）：libav 播放致命解码错误现在同时显示在监视器
  画面上（不只状态栏）；默认构建开始播放时明确提示"播放无音频，
  音频需 libav 构建"（双语，Key::DefaultBuildNoAudio）；FFmpeg/
  libav 自检此前已在设置 > 系统信息中呈现（版本行未找到时显示
  not found）。

### 变更（Changed）

- `strandcut-ai` 的 `ort` 动态库加载/推理胶水集中到
  `src/ort_glue.rs`（公开 re-export 与 `UpscaleEngine` /
  `MatteEngine` 使用方式不变，API 快照已同步刷新）；该模块
  属平台胶水，CI 无模型与 ONNX Runtime 库，按既有口径排除
  行覆盖率统计。补 upscale/matte/stabilize/separate 错误与
  校验分支测试，coverage ratchet 恢复 95%。

### 新增（Added）

- 组件工程 2.0（docs/component-engineering-plan.md，执行记录
  docs/component-engineering.md §8）：
  - Token 管线：`ui/tokens.json` 成为唯一数据源（54 色 + 17
    尺寸，带 role/usage/对比度配对），`ui/theme.slint` 与
    `docs/design-tokens.md` 由 `tests/ui_contract.rs` 严格生成；
    对比度门禁内建 `cargo test`（text 4.5:1 × 5 表面，graphic
    3:1，63 对）。
  - 组件契约：`ui/components/manifest.json`、生成文档
    `docs/components.md`、API 快照
    `ui/components/component-api.snapshot`，manifest ↔ 源码
    双向校验。
  - 组件行为测试：`tests/component_behavior.rs`（7 项，headless
    Slint 测试后端 + `ui/test-harness.slint`）。
  - 状态画廊：dev-only `strandcut-ui-gallery`（`--features
    ui-gallery`，不进发布包）+ `ui/gallery.slint`，覆盖全部 11
    个基础件；`scripts/gallery-regression.sh` 基线比对脚本。
  - 画廊像素基线（2027-01-02）：`ui/gallery-snapshot.slint`
    960×600 ASCII 状态板 + `tests/gallery_snapshots.rs`（Slint 软件
    渲染器离屏渲染、内置 Bitstream Vera 字体固定字形，rest /
    hover / pressed / focus 四张基线 `docs/gallery-baseline/
    gallery-*.png.b64`）；无需 Xvfb/ffmpeg/Python，CI 新增
    `gallery` 作业。
- 无障碍：`ColorPalettePicker` 无背景开关补
  `accessible-action-default`。

### 修复（Fixed）

- `tests/coverage_app.rs`：`ExportPreferences` 构造补
  `..Default::default()`（缺 container / pixel_format 字段导致
  `cargo test --workspace` 编译失败）；codec 越界钳制断言从旧表尾
  Av1 改为当前表尾 Mpeg4。
- `cargo fmt --all --check` 全仓恢复通过（layout.rs / main.rs /
  palette.rs / session.rs / strandcut-core / strandcut-export
  既有未格式化文件统一 rustfmt；本批新增文件均已格式化）。
- `scripts/check-ui-tokens.sh` 在 Windows 上修复路径分隔符比较
  （theme.slint 被误报为外部颜色字面量）。

### 变更（Changed）

- 文字 token 抬升至 WCAG AA（bg-window/bg-pane/bg-panel/bg-row/
  bg-button 全部 ≥ 4.5:1）：`text-dim` #8a8a8a→#9c9c9c、
  `text-muted` #7a7a7a→#949494、`text-faint` #6b6b6b→#8c8c8c
  （原先在 bg-pane 上 4.36:1 / 3.52:1 不达标，手工审计表已过期）。
- `docs/accessibility.md` 手工对比度表移除，改指生成的
  `docs/design-tokens.md`。
- `component_guard` 文档覆盖改查 `docs/components.md`；扫描根
  增加 `gallery.slint` / `gallery-snapshot.slint` /
  `test-harness.slint`（同步到 `scripts/check-ui-tokens.sh`）。

### 待办（已知缺口，如实记录）

- 视觉基线 16 场景需在 Linux 重录（本批执行环境为 Windows）。
- 中文全量画廊页面无像素基线（跨平台确定性状态板为 ASCII 英文，
  中文界面靠人工/局部复测）。

## [Unreleased]

### 新增（Added）

- 批 A（工程化）：全 workspace 巨石拆分（main.rs 9162→972、
  session.rs 5492→7 文件、mcp state.rs 2107→6 文件；export/ai 内嵌
  测试移至同级文件），新增 `strandcut-core` 行数棘轮守卫
  （产品码 1500 行 / 测试 2000 行，command.rs、registry.rs、i18n.rs
  豁免并附理由）；single_entry_guard 扫描扩展到 bin 全部源文件。
- 批 D（工程化）：7 个 crate 各补 README（分层职责与守卫索引）；
  依赖棘轮（Cargo.lock 包数基线 617，新增依赖需显式
  `STRANDCUT_UPDATE_DEP_BASELINE=1` 上调基线）。
- 批 C（工程化）：perf 预算门禁生效——`scripts/perf-bench.sh`
  解析 compose_bench 数值并对 docs/performance.md 预算强制退出码；
  CI perf job 改为 push/PR 阻断（原仅定时/手动）。
- 批 B（工程化）：7 个 crate 公开 API 快照（docs/api-snapshot/，
  共 1265 项，含函数签名行）；`api_snapshot` 守卫测试比对，
  `STRANDCUT_UPDATE_API_SNAPSHOT=1` 重生成；删除/改名/签名变更须
  更新快照并记 CHANGELOG。

## [0.1.11] - 2026-12-29

### 新增（Added）

- 人声/伴奏分离双档（Spleeter 快速 39MB / UVR MDX-Net
  高质量 67MB，sherpa-onnx 子进程，模型用户确认下载
  钉大小+SHA-256 不打包）：左栏音频分类唯一入口，
  档位选择+分离后静音原片段开关（默认开）；产物落
  Vocals/Accompaniment 两轨对齐原片段（继承变速/音量），
  一步撤销；设置增强分类新增两张模型卡；CLI
  `strandcut separate` 与 MCP `ai_separate_clip`
  （工具增至 36 个）；长音频分块分离防内存爆（UVR
  实测约 230MB/s，分块后 26s 中文歌峰值 2.5GB）。
  修复 CI #78：component_guard 与 token 脚本改只扫
  app.slint import 可达文件（远程残留已删
  settings-panel.slint 误报，同单入口守卫规则）。
- 设置全页面（page 2，替代原设置弹窗）：左分类 9 项
  （通用/外观/快捷键/转录器/语音/增强/自动化/版本/
  关于）+ 右内容，首页左栏新增设置入口，编辑器顶栏
  齿轮与 Ctrl+, 进出、Esc/× 返回进入前的页面（播放
  自动暂停），分类跨重启记忆。通用/外观/快捷键/关于
  原样迁移；模型下载按转录器/语音/增强分组保留；
  自动化/版本当时如实说明现状，无假控件（批3/批4
  已落地为真实功能，见下）。设置批2：模型三分类
  卡片（转录器 4/语音 1/增强 3，降噪归增强）+ 双语
  描述 + 转录器单选持久化（`caption_model=`，与自动
  字幕面板双向联动，未下载可预选、删除在用模型不
  自动改选）+ 已安装/磁盘页脚汇总 + 引擎缺失提示 +
  增强页 vidstab 脚注。组件库批1：官方
  std-widgets 的 Switch/ProgressIndicator/RadioGroup/
  StandardButton 补齐替换对应自研/CheckBox 形态，
  build.rs 显式钉 fluent-dark，StandardButton 中文
  文案走 bundled translation。设置批3：自动化 MCP
  HTTP 服务器（默认关，只绑 127.0.0.1:7420 可改端口，
  Bearer 令牌鉴权 + Host/Origin 防浏览器攻击，独立
  项目会话，连接计数，令牌掩码/显隐/复制/重生成；
  std 手写传输零新依赖，progress 降级为仅最终响应，
  断开即取消；docs/mcp.md、docs/privacy.md 同步）。
  设置批4：版本手动检查更新（点击才查 GitHub
  releases/latest，只查不自动装，失败明说原因，有新版
  打开下载页）+ 关于系统信息全项（构建/目标三元组/
  FFmpeg 探活/libav/OS/线程数/项目格式/rustc 工具链，
  复制系统信息、真实链接、日志/配置目录按钮按存在
  显示；docs/privacy.md 同步手动网络访问一项）。

- 首页项目列表页：启动（无文件参数）进入首页，左栏
  新建/打开项目 + 文档/GitHub/报告问题真实链接（系统
  浏览器打开），右栏「欢迎回来」+ 最近项目卡片网格
  （封面后台抽帧、时长、相对时间、分辨率；文件缺失
  灰显可移除，空列表有空状态）。打开/保存自动记录
  最近项目；编辑器顶栏新增返回首页按钮（file.home，
  Ctrl+0，原 Ctrl+0 的适应时间线宽度改 Shift+Z）；
  返回首页/新建/打开在有未保存更改时弹
  保存/不保存/取消确认；带项目文件参数启动直达
  编辑器，打开失败进首页报错；崩溃恢复提示在首页
  横幅显示。
- 组件库批2+批3+组件工程化验收
  （docs/component-engineering.md）：素材库行列表改
  官方 ListView 虚拟化（音频类目走 Rust 过滤模型），
  5000 条素材首帧 6.66s→0.94s、内存不再随素材数
  增长，导入与页脚固定；slint-kit 隔离试点量测后
  判定不引入并记录关闭（主题双色源、全 UI 钉
  edition 1.18、当前无消费者）；四份页签/芯片复制
  实现合并为共享 TabButton，自研交互件补齐
  hover/pressed/键盘焦点环/disabled/selected 状态
  矩阵与无障碍语义（点击不抢焦点，空格播放不受
  影响），字号/圆角硬编码清零入 token，新增
  component_guard 守卫测试（命名/行数/token/
  无障碍/状态矩阵/文档目录/虚拟化）。

### 变更（Changed）

- 入口去重批1（单一入口方案纯删除批）：每项功能只留
  一个 GUI 入口——导入素材只在左栏（删顶栏图标）、
  添加标题/字幕只在左栏文本/字幕分类（删编辑条图标）、
  界面语言只在设置页（删顶栏语言菜单）、时间线
  缩放/Fit 只在编辑条（删节目监视器传输栏三图标）、
  吸附开关只在编辑条磁铁（删设置页吸附行，偏好
  持久化不变）、源监视器开关只在节目行眼睛（删源
  监视器 ×）、首页新建/打开只在左栏（空状态只留
  文案）。命令注册表与全部快捷键不变。
- 入口去重批2（迁移批）：属性分区切换从编辑条五图标
  迁入属性面板顶部文字页签（基本/变速/关键帧/转场/
  特效/文本，两行三列），编辑条只留编辑动作，菱形
  图标只剩标记一处；左栏删「转场」分类（6→5，效果
  编号 5→4），转场类型+时长只在属性转场分区调，旧
  偏好 category=4（转场）/5（效果）加载时映射到效果
  分类，旧项目转场参数仍可在属性分区调整；轨道头删
  静音按钮，静音切换只在混音台 M，轨道头仅在静音时
  显示只读静音指示图标。
- 入口去重批3（管理归一）：代理开关+清理+缓存占用
  只在设置页通用（左栏媒体分类只留只读代理状态行）；
  模型删除只在设置页模型卡片，AI 面板删「删除模型」
  按钮，未下载时给「去设置下载」跳转到对应模型分类
  （字幕→转录器、配音→语音、降噪/抠图/超分→增强，
  稳定无模型不显示），面板只留模型状态（「下载并
  生成/运行」确认流不变）；效果浏览器移除 7 条
  Color 条目（亮度/对比度/饱和度/基础校正/曲线/
  色轮/HSL 二级，归调色工作区六段），只留 LUT/
  暗角/模糊，分类 chips 改全部/创意/模糊，旧项目
  已有 Color 效果仍可在属性效果链调参/启停/删除。
- 入口去重批4（归属表 + 守卫，收尾）：入口归属表落
  docs/command-registry.md（85 条注册表命令逐条标注（含 ai.separate_clip）
  唯一 GUI 入口，含键盘-only 与无 GUI 的 MCP 命令，
  外加注册表外功能归属）；新增守卫
  `scripts/check-single-entry.sh` 与 Rust 测试
  `single_entry_guard`（CI 随 cargo test 跑）：同一
  回调在 ui/ 多个文件绑定即报错，白名单仅 app.slint
  转发层与不同页面/不同对象/导航预置，归属表覆盖
  全部命令 id、app.slint 全部 callback 在 main.rs
  有接线亦由该测试断言。标签写清对象：节目播放
  (Space) / 源播放 (Shift+Space) 各带生效快捷键
  （源监视器此前误显 Space）、属性音量改「片段
  音量」、混音台推子标注「轨道增益」。

### 修复（Fixed）

- tooltip 悬停频闪根治：自绘 PopupWindow 显示时会抢
  指针输入，hover 掉线→关闭→hover 回来→再显示，无限
  循环（450ms 延迟只是放慢频闪）。改用 Slint 1.19
  内置 Tooltip 元素，运行时标记为 input-transparent
  覆盖层，永不抢 hover/点击，循环不可能发生；样式
  仍走 Theme token。`tooltip-align-right` 属性随之
  移除（内置定位锚定指针并自动钳制）。

## [0.1.1] - 2026-12-29

### 变更（Changed）

- CI/Release 全量固定确切版本（不用 latest/stable
  浮动）：runner windows-2025/ubuntu-24.04、checkout
  v7.0.1/upload-artifact v7.0.2（SHA 钉）、Rust
  1.101.0、cargo-llvm-cov 0.9.4/cargo-deny 0.22.3、
  LLVM 18.1.8（修 runner clang 20.1.8 崩 ffmpeg-sys
  bindgen，叠加跳 immintrin.h、重试兜底保留）；
  清单与更新策略见 docs/pinned-versions.md。workflow
  待用户粘贴生效。
- 依赖升级（Dependabot 手动适配）：cpal 0.16 → 0.18.2
  （`sample_rate` 改 u32、`build_output_stream` 按值传
  config）、ort 2.0.0-rc.10 → rc.15（显式 Environment：
  `init_from().build()` + `Session::builder(&env)`；动态
  加载最低运行时 API 17，即 ONNX Runtime ≥ 1.17，
  比 rc.10 的 1.22 更宽，旧 sherpa-onnx 包内
  libonnxruntime 仍可用）。

- 项目改名为 **Strandcut**（曾用名 Scrubline，2026-12-28 定名）：
  crate/二进制/项目扩展名（`.strandcut.json`）/环境变量
  （`STRANDCUT_*`）/用户目录全套更名。兼容：旧
  `.scrubline.json` 项目可打开、保存转新名；旧 `SCRUBLINE_*`
  环境变量回退生效；仅旧用户目录存在时继续使用它（已下载
  模型与偏好不失效）。

### 新增（Added）

- **调色 / 示波器 / 混音台 / 响度 / 贝塞尔 / 效果浏览器**
  （FilmCraft 第二档 #10–#14、#16、#18 + 适配 #6–#12，
  批次6，见 docs/color-audio.md）：效果定义表（10 效果）
  驱动 inspector 生成行、调色六段与效果浏览器（搜索/
  分类/点选）；基础校正（曝光/对比/高光/阴影/白/黑/
  色温/色调/饱和）+ RGB 曲线（单调三次，拖拽编辑）+
  `.cube` LUT（1D/3D/domain，坏文件明确报错）+ 色轮
  lift/gamma/gain 滑杆 + HSL 二级 + 暗角，预览/导出同
  评估，子进程构建明确拒绝；直方图+波形示波器（计数
  网格后台计算，调色左面板）；音频混音台 strip（推子
  -60..+12 dB/pan/M/S/电平，core 轨道 gain/pan/solo +
  命令，播放与 libav 导出真实生效，子进程拒绝混音
  状态）；BS.1770 momentary/integrated/true-peak 简化
  读数（ffmpeg ebur128 交叉验证）；关键帧 Hold/贝塞尔
  easing + 选择器 + 手柄拖拽；分层依赖校验脚本 +
  golden 帧对拍（CI 步骤待 workflow 粘贴）；Windows
  libav clippy 的 ffmpeg-sys build script 崩溃
  （0xc0000409）加定向重试（同上待粘贴）。

- **双监视器 + 三点编辑 + 修剪工具组 + 轨道锁定**
  （FilmCraft 布局适配 #2/#3/#4/#5/#13，见
  docs/editing.md）：剪辑/组装/效果工作区 Source|Program
  双显（调色/音频/字幕单 Program），素材库点击载入
  Source（静音播放/scrub/I/O 入出点/V·A patch 目标轨），
  帧源走调度优先级（Program screen > Source prefetch >
  后台）；insert（F9）/overwrite（F10）/lift（;）/
  extract（'）core 可撤销命令（逆操作、失败不落栈、
  sync-lock 跟随）；roll/slip/slide/rate-stretch 修剪组
  + 剪辑栏工具飞出（一槽五工具，V/N/Y/U/R）+ 时间线
  拖拽模式；轨道 locked/sync_lock 模型+命令+轨道头
  图标，锁定后编辑明确拒绝报错。注册表 62→83 条。

- **命令注册表 + 快捷键编辑器 + 工作区布局骨架**
  （FilmCraft 研读第二档 #9/#15 + 布局适配 #1/#14，见
  docs/command-registry.md）：core 注册表 62 条命令
  （稳定 id/双语标签/默认快捷键/enabled 原因/MCP 映射）
  单一事实源，顶栏与工具栏 tooltip、键盘分发、设置 >
  快捷键、MCP 工具描述同源消费；快捷键可改绑（捕获按键、
  冲突检测明说占用者、解绑、恢复默认、持久化，立即
  生效）；顶栏 6 工作区页签（剪辑/组装/调色/效果/音频/
  字幕，现有真实面板组装，Ctrl+1..6），三区面板按工作区
  切换、分隔条拖拽调宽、工作区与宽度/分类/分区持久化
  记忆；时间线右侧电平表列（libav 混音总线真实峰值，
  无数据时显示「无信号」不假装）；顶栏融合——品牌名与
  项目名只在窗口标题出现一次，顶栏去重复文本、与窗口
  背景同色，Windows caption 经 DWM 染同色（真机未验证）。
- **崩溃 journal + autosave 版本环**（FilmCraft 研读第一档
  #4，见 docs/recovery.md）：编辑后静默约 1 秒（设置 >
  通用可调间隔 1–60 秒、保留份数 1–20，双语持久化），
  worker 线程写快照到用户数据目录 `journal/<槽>/` 版本环
  并镜像旧版 `.autosave` 恢复文件（旧构建双向兼容）；
  OS 文件锁判活——正常退出清 journal 删锁、未决恢复提示
  保留，崩溃/kill -9 后启动横幅提示恢复/丢弃，另一活
  会话占用时明确报错不竞写；写入失败状态栏报错 + 有界
  重试。kill -9 真实子进程集成测试实测恢复。

- **Markers + J/K/L 穿梭 + Q/W 波纹裁剪 + History 面板**
  （FilmCraft 研读第一档 #3/#5/#6/#7，见 docs/editing.md）：
  序列标记（时间/时长/名称/颜色，旧项目兼容）+标尺渲染+
  `M`/`Shift+M`/`Ctrl+Shift+M`+标记面板+MCP
  `marker_add/list/update/delete`（工具 31→35）；穿梭
  `L` 1/2/4x、`J` -1/-2/-4x、`K` 停——仅前进 1x 出声，
  其余速率静音抽帧、倒放为反向抽帧（状态栏明说，不假装
  流畅/保调）；`Q`/`W` 波纹裁剪选中片段到播放头、`,`/`.`
  逐帧微调；History 面板标签列表点选跳任意步（失败不落栈、
  跳转失败不丢步）。

- **时间线缩略图条 + 音频波形 + 帧调度优先级**（FilmCraft
  研读第一档 #8/#1/#2，见 docs/timeline-media.md）：三级调度
  （屏幕帧 > 播放预取 > 缩略图/波形后台，字节预算、迟到
  取消/丢弃、可见集取消、前台门让行）；缩略图按缩放档位
  源时间网格后台抽帧（代理优先、>FHD 只抽代理、未就绪占位
  不闪烁），内存+磁盘指纹 LRU 缓存；波形 min/max 峰值后台
  扫描+指纹缓存，裁剪/变速（含速度曲线）映射正确，视频
  片段底部波形带、音频片段居中波形带。双构建一致
  （ffmpeg 子进程），失败显式报状态栏（双语）。
- Windows 便携包打包：`scripts/package-windows.ps1` +
  release workflow（手动/tag 触发）产出
  `strandcut-<version>-windows-x86_64.zip`（libav 构建、
  BtbN FFmpeg 8.1 DLL 与 ffmpeg/ffprobe、whisper.cpp b5907、
  sherpa-onnx v2.0.4 + ONNX Runtime 随包，引擎归档固定
  SHA-256 校验，模型不打包），见 docs/packaging-windows.md；
  未签名、干净 Windows 环境未实机验证。
- 工程规范文档与配置：贡献指南、安全策略、行为准则、发布与
  隐私文档、ADR 决策记录、Issue/PR 模板、Dependabot 与
  cargo-deny 配置（远程仓库相关项待建仓生效）。
- Linux 发布包：`scripts/package-linux.sh` 产出
  `strandcut-<version>-linux-x86_64.tar.gz`（libav 构建、
  FFmpeg 库闭包与 AI 引擎随包、模型不打包、桌面集成文件、
  SHA-256 校验和与 SBOM），干净环境跑通记录见
  docs/packaging-linux.md；AppImage 后置（打包机无 FUSE）。

## [0.1.0] - 未发布（Unreleased，里程碑回填）

首个开发里程碑汇总，按提交顺序归纳（2026-12-27 起）：

### 新增（Added）

- **P0 骨架**：Rust workspace（core/media/export/cli 起步），
  文档模型、类型化编辑命令与撤销/重做、媒体探测、ffmpeg
  子进程拼接导出、CLI（`new`/`info`/`probe`/`export`）。
  项目文件为 JSON（`.strandcut.json`，原子保存）。
- **GUI 壳层**：Slint 应用（工具栏、预览、时间线
  scrub/选中/分割/删除、播放、导出接线）。
- **P0 编辑面**：波纹删除（同轨补齐、一步撤销）、标题
  （预览叠加 + drawtext 烧录，CJK 字体自动发现）、
  自动保存与崩溃恢复横幅。
- **libav 真预览与音频**（`--features libav` 门控，默认关）：
  进程内 libav 解码、帧精确取帧、cpal 音频输出、音频主时钟；
  默认构建保留 ffmpeg 子进程过渡方案（双构建）。
- **时间线横向滚动与拖动编辑**：拖动移动/跨轨、边缘裁剪、
  吸附（播放头/片段首尾/0 点）、碰撞钳制、Esc 取消。
- **解码线程 + 有界帧队列 + 代理**：解码移出 UI tick，
  长边 >1920 素材后台生成代理、LRU 缓存、导出永远用原素材。
- **多轨合成/混音 + libav 逐帧导出**：contain 适配、
  alpha-over 合成、48kHz 混音软限幅、逐帧渲染编码 MP4
  （进度/取消、硬件编码器探测框架、绝不静默替换）。
- **画布与导出设置面板**：画布预设/自定义（偶数校验）、
  导出分辨率档/CRF/编码器/音频码率，设置持久化进项目文件。
- **P1 关键帧/转场/特效**：六条属性轨（归一化分数坐标、
  线性+缓动插值）、交叉淡化/淡入淡出转场（重叠式占时）、
  亮度/对比度/饱和度/模糊特效链；默认构建遇 P1 效果明确报错。
- **中英文界面切换**：跟随系统默认、手动切换即时生效并持久化，
  文案表双语同行 + 完整性单测。
- **UI 布局结构重排**：素材库/预览/属性三栏 +
  时间线工具条，保留 Strandcut 品牌，图标用开源 Lucide。
- **字幕轨、变速、HEVC/AV1 导出**：SRT/WebVTT 导入导出
  （容错解析、样式剥离、重叠跳过计数）、烧录/内嵌 mov_text/
  两者/不包含；恒定变速 0.25x–4x + 速度曲线、保调时间伸缩；
  H.264/HEVC（`hvc1`）/AV1 编码格式选择。
- **P2 本地 AI 自动字幕**：whisper.cpp 子进程、模型档位
  tiny/base/small/large-v3-turbo，用户确认后官方源下载 +
  SHA-256 校验、不打包；整时间线混音或选中片段识别，
  字幕一步撤销。CLI `captions` / `models` 同管线。
- **P2 本地 AI 配音/降噪/抠图**：Kokoro-82M v1.1-zh TTS
  （sherpa-onnx，中英音色）、DPDFNet 降噪、MODNet 人像抠图
  （ONNX Runtime 动态加载，alpha PNG/WebM），产物落轨/换源
  一步撤销、原文件保留。
- **P2 本地 AI 超分/视频稳定**：Real-ESRGAN general-x4v3
  2x/4x 超分（分块羽化拼接）、FFmpeg vidstab 两遍稳定
  （需 GPL 构建，缺失明确报错）。
- **MCP 接口**：`strandcut mcp`（stdio JSON-RPC 2.0，
  双时代协议 2026-07-28 + 旧版握手，自写薄协议层），
  31 个工具覆盖项目/素材/时间线/导出/撤销/本地 AI；
  单项目会话、串行处理、覆盖保护、绝不自动下载模型。
- **UI 组件化与纯图标工具栏**：theme token / components /
  panes 拆分，颜色字面量只许在 theme.slint
  （`scripts/check-ui-tokens.sh` 守门），纯图标按钮双语
  tooltip 兼无障碍标签。

### 说明（Notes）

- 目标平台 Windows x86_64 桌面；Windows 构建、CI 实跑、
  真机与声卡行为、引擎二进制随包打包均**未验证**。
- AI 模型权重不进仓库、不随包分发；中文自动字幕识别
  未实测（中文 TTS 可懂度已用 whisper 回识别验证）。
- 许可 AGPL-3.0-or-later；Slint 选 GPL-3.0-only 一档；
  详见 [NOTICE](NOTICE)。

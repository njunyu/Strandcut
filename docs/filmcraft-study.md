# FilmCraft 源码研读与 Strandcut 优化方案

> 对象：storytold/filmcraft（MIT OR Apache-2.0，浅克隆 main，版本 0.21.1，约 47 万行 Rust / 29 crates）。
> Strandcut 约 5.5 万行 / 7 crates。本文只借鉴设计思想与接口形态，不抄代码、素材、文案；Strandcut 保持自有代码路线。
> 结论先行：FilmCraft 是对标 Premiere 的专业 NLE（自研编解码+GPU 合成+调色），体量是我们的 8 倍以上。
> 不拼编解码与效果数量；借它的**交互手感、命令注册表、恢复 journal、帧调度**四类工程设计。

## 1. 架构对照表

| 维度 | FilmCraft | Strandcut | 差距性质 |
|---|---|---|---|
| 分层 | L0–L6 严格分层，xtask 校验依赖方向；engine 无头，UI/CLI/MCP 都是客户端 | core/media/export/ai/mcp/cli/app，靠约定分层 | 可借：依赖方向校验脚本 |
| 时间 | 整数 tick（254016000000/s，整除所有广播帧率与采样率），编辑数学无 f64 | f64 秒（文档/API 层），帧对齐靠 fps 换算 | 长期项：29.97 漂移风险低（我们画布 fps 整数为主） |
| 命令 | 注册表：稳定 id+标签+菜单路径+快捷键+参数文档+enabled() 带原因+run()；菜单/快捷键/CLI/MCP 同一入口；约 200+ 命令 | core typed command+逆操作；GUI/MCP 各自接线，35 个 MCP 工具（批次2 后） | **核心借鉴**：命令元数据单一事实源 |
| 撤销 | Arc<Project> 快照栈（200 条，结构共享），edit 闭包失败不落栈；History 面板 | 逆操作栈，批量原子回滚 | 快照更简单但项目大时内存贵；我们逆操作已验证，不换；借 History 面板 |
| 关键帧 | 媒体时间坐标（裁剪/分割不移动关键帧）；Linear/Hold/Bezier/Auto/Continuous/EaseIn/Out；值+速度图 | 时长分数坐标；linear/ease cubic；无曲线编辑器 | 借：插值类型扩充+easing 选择器；坐标系不换（已测透） |
| 效果 | 定义即数据：参数 schema 生成面板/控件/agent 文档；90+ 效果 16 类、约 30 转场 | 4 效果+2 转场，硬编码 UI 行 | 借：效果定义表驱动 UI（扩效果时再上） |
| 合成 | 线性光 f32 CPU 参考实现 + wgpu GPU 路径对拍测试；27 混合模式 | CPU RGBA8 alpha-over；无 wgpu | 第三档；借 CPU oracle 对拍纪律 |
| 播放 | 帧调度池：屏幕帧>预取>缩略图优先级、迟到帧丢弃/跳非参考帧、preroll 等首帧、音频主时钟、J/K/L 变速穿梭（WSOLA 保调） | 解码线程+有界队列+迟到丢帧+音频主时钟；无穿梭 | 借：优先级队列、preroll、J/K/L |
| 时间线 UI | 片段缩略图条+音频波形峰值（后台扫描、身份键缓存、relink 失效）；markers（颜色/名称/时长/类型）；多工作区可停靠面板 | 纯色块片段；无 markers；固定布局 | **第一档主攻**：缩略图+波形+markers |
| 调色 | 完整调色面板（基础校正/曲线/色轮/HSL 二级/暗角）+示波器（波形/矢量/直方图计数网格） | 亮度/对比/饱和/模糊 | 第二档：基础校正+曲线+直方图起步 |
| 音频 | BS.1770/R128 响度表、调音台（插入/发送/子混音/自动化 Latch/Touch/Write）、5.1、配音录制 | 48k 立体声软限幅混音；无表 | 第二档：峰值表+响度读数；调音台不做 |
| 恢复 | autosave 版本环（间隔/最大版本数）+崩溃 journal：改动后约 1s 防抖写快照、OS 文件锁判活、启动提示恢复；worker 线程 IO | autosave+恢复横幅 | **第一档**：journal+文件锁判活 |
| 快捷键 | 命令 id 绑定、预设（自有/Premiere/Resolve 风格）、冲突检测、导入导出、绘制键盘编辑器 | 固定快捷键表+只读列表 | 第二档：可编辑+冲突检测（依赖命令注册表） |
| Agent 接口 | MCP 三模式：live（驱动打开的窗口，连接文件+令牌握手）/headless/bridge；command_run 直达全部命令 | MCP 单项目会话 31 工具 | 借：live 模式思路（远期）；先补 P1 编辑工具 |
| 编解码 | 纯 Rust 自研 H.264/HEVC/VP9/AV1/ProRes/AAC+容器，ffmpeg 仅作测试 oracle；硬件解码注册表回退 | libav 链接/子进程 ffmpeg | **不借**：见 §3 |
| 互换 | EDL/FCPXML/OTIO/AAF/.prproj 导入导出 | SRT/VTT | 远期：OTIO 导出性价比最高 |
| 测试 | golden 图像、GPU vs CPU 对拍、codec conformance、xtask layers/wasm 检查 | 463/474 测试、覆盖率 96%、视觉回归、fuzz/property | 借：分层校验、golden 帧对拍 |

## 2. 可借鉴点（价值/工作量/落点）

工作量口径：S≤1 天，M=2–4 天，L=1–2 周（单人+agent 协作的粗估，非承诺）。

| # | 借鉴点 | 价值 | 量 | 落点 |
|---|---|---|---|---|
| 1 | 时间线缩略图条：后台抽帧、字节预算 LRU、可见区优先、占位色块先行 | 高（手感差距最大） | M | strandcut-media 新增 thumbs 模块；app decode_thread 复用队列；ui/panes 时间线片段渲染 |
| 2 | 音频波形峰值：导入时后台扫描 min/max 峰值、按素材指纹缓存、片段内按源区间映射 | 高 | M | strandcut-media peaks；缓存目录复用 proxy 指纹机制；时间线音频轨/视频轨底部波形带 |
| 3 | Markers：序列级标记（时间/时长/名称/颜色）、标尺渲染、跳转上/下、命令+MCP 工具 | 高 | S–M | strandcut-core model+command；app 标尺与快捷键；mcp 增工具 |
| 4 | 崩溃恢复 journal：改动防抖 1s 写快照到用户数据目录、会话文件锁、启动检测未释放锁→提示恢复；autosave 版本环（保留 N 份） | 高（丢活防护） | M | strandcut-app autosave.rs 重构为 worker 线程；settings 增间隔/份数 |
| 5 | J/K/L 穿梭：L 多按加速（1/2/4x）、J 倒放、K 停；音频 WSOLA 保调（已有 timestretch） | 中高 | M | app playback/player；倒放需解码策略（关键帧缓存或反向抽帧，降级明说） |
| 6 | Q/W 波纹裁剪到播放头、,/. 逐帧微调选中边 | 中 | S | core command 复用 trim/ripple；app 快捷键 |
| 7 | History 面板：撤销栈标签列表、点击跳到任意步 | 中 | S | core Editor 暴露栈标签；ui 面板 |
| 8 | 帧调度优先级：屏幕帧>播放预取>缩略图/波形，迟到任务取消 | 中（1/2 的地基） | M | app frame_queue/decode_thread 改造 |
| 9 | 命令注册表元数据：id/标签（双语）/快捷键/enabled 原因，菜单、工具栏 tooltip、快捷键页、MCP 描述同源生成 | 高（工程杠杆） | L | strandcut-core 新增 registry；app/mcp 改为消费注册表 |
| 10 | 调色基础校正：曝光/对比/高光/阴影/白/黑/色温/色调/饱和，作为效果链一环，预览与导出同评估 | 中高 | M | core p1 效果扩充；media compose 像素管线；export 同步；子进程构建明确报错口径不变 |
| 11 | RGB 曲线编辑器（单调三次插值防过冲）+LUT 输入（.cube） | 中 | M | core 效果参数 Curve 类型；ui 曲线控件 |
| 12 | 直方图+波形示波器（计数网格、降采样上限、后台计算） | 中 | M | strandcut-media scopes；ui 面板 |
| 13 | 音频峰值表+BS.1770 响度读数（momentary/integrated/true-peak 简化版） | 中 | M | media 混音输出 tap；ui 传输栏旁表头 |
| 14 | 关键帧 easing 选择器+贝塞尔手柄（值图） | 中 | M | core p1 Interpolation 扩 Bezier；ui 关键帧行 |
| 15 | 快捷键可编辑+冲突检测+预设导入导出（依赖 #9） | 中 | M | app settings 快捷键页升级 |
| 16 | 效果定义表驱动 UI（参数 schema 生成属性行） | 中（扩效果前置） | M | core effect defs；app inspector 生成式渲染 |
| 17 | OTIO 导出（时间线互换） | 中 | M | strandcut-export 新增 otio 写出；CLI/MCP 入口 |
| 18 | 分层依赖校验脚本（cargo metadata 查 crate 依赖方向）+golden 帧对拍（合成/效果固定帧哈希） | 中（防腐） | S | scripts/；CI supply-chain job 并入 |
| 19 | MCP live 模式：驱动已打开 GUI（连接文件+令牌、设置开关默认关） | 中（差异化） | L | strandcut-mcp+app 本地 socket 通道；安全模型先行评审 |
| 20 | wgpu GPU 合成（CPU 参考对拍、效果子集上 GPU、其余 CPU 预渲染回退） | 中高（性能） | L | strandcut-media gpu 模块 feature 门控；无 GPU 明确回退 CPU |

## 3. 不借鉴项及原因

- **自研编解码/容器**：数十万行+conformance 体系，与 libav 路线冲突；我们的格式覆盖靠 FFmpeg 更广。专利与维护成本都不划算。
- **整数 tick 全面改造**：收益在 29.97/drop-frame 精确性；我们画布与素材以整数 fps 为主，f64 秒已测透。只借「边界一次换算」纪律：帧对齐操作在命令层统一取整。
- **快照式撤销**：逆操作栈已验证且内存省；只借 History 面板与「失败不落栈」语义（已有）。
- **可停靠面板/多工作区**：Slint 实现成本高、收益低；固定布局+上下文属性栏够用。
- **调音台/5.1/自动化录制、Essential Sound、Remix、多机位、蒙版跟踪、HDR 色彩管理、Web 版**：专业纵深，偏离当前用户群（短视频/字幕/AI 流水线）；AI 六项是我们的差异化，继续投入那边。
- **Premiere 快捷键预设与 .kys 兼容**：借预设机制即可，不追对标兼容。
- **egui 技术栈**：已选 Slint 组件化，不迁移。

## 4. 三档实施顺序（可执行任务）

### 第一档：手感与防丢活（建议先做）
1. ~~帧调度优先级队列（#8）~~ **已落地 2026-12-28**（见 docs/timeline-media.md）。
2. ~~时间线缩略图条（#1）~~ **已落地 2026-12-28**：抽帧间隔按缩放档位、LRU 字节预算、代理优先（>FHD 只抽代理）、占位不闪烁。
3. ~~音频波形（#2）~~ **已落地 2026-12-28**：峰值扫描后台任务、指纹缓存、变速/裁剪映射正确性测试。
4. ~~Markers（#3）~~ **已落地 2026-12-28**（批次2）：模型+命令（增/删/改/跳转）+标尺渲染+MCP 工具+双语，见 docs/editing.md。
5. ~~崩溃 journal+autosave 版本环（#4）~~ **已落地 2026-12-28**（批次3）：worker 线程、约 1s 防抖（可调）、OS 文件锁判活、恢复横幅、间隔/份数设置项、旧恢复文件镜像兼容；kill -9 子进程实测，见 docs/recovery.md。
6. ~~J/K/L 穿梭（#5）+Q/W（#6）~~ **已落地 2026-12-28**（批次2）：1x 走播放器出声，其余速率静音抽帧（倒放=反向抽帧，明说降级）；Q/W 波纹裁剪、,/. 逐帧微调。
7. ~~History 面板（#7）~~ **已落地 2026-12-28**（批次2）：标签栈+点击跳任意步。

验收口径：default+libav 测试全过、覆盖率≥95% 门不跌、视觉基线重录、Windows 重打包真机复测缩略图/波形/journal。

### 第二档：专业感
1. ~~命令注册表（#9）~~ **已落地 2026-12-28**（批次4）：62 条命令元数据单一事实源，tooltip/键盘分发/快捷键页/MCP 描述同源，见 docs/command-registry.md。
2. ~~调色基础校正（#10）+曲线/LUT（#11）~~ **已落地 2026-12-28**（批次6）：六段真实面板（基础/创意 LUT/RGB 曲线单调三次/色轮滑杆/HSL 二级/暗角），预览/导出同评估，子进程明确拒绝，见 docs/color-audio.md。
3. ~~直方图/波形示波器（#12）、音频表+响度（#13）~~ **已落地 2026-12-28**（批次6）：计数网格后台计算；BS.1770 momentary/integrated/true-peak 简化读数（ffmpeg ebur128 交叉验证）+混音台 strip（推子/pan/M/S/电平，混音真实生效）。
4. ~~关键帧贝塞尔+easing 选择器（#14）~~ **已落地 2026-12-28**（批次6）：Hold/Bezier 求值（Newton+二分，y 过冲）+选择器+手柄拖拽。
5. ~~快捷键编辑器（#15，依赖注册表）~~ **已落地 2026-12-28**（批次4）：改绑+冲突检测+解绑+恢复默认+持久化（预设导入导出未做）。
6. ~~效果定义表（#16）~~ **已落地 2026-12-28**（批次6）：10 效果定义表驱动 inspector 生成行/调色段/效果浏览器（搜索/分类/点选）。
7. ~~分层校验+golden 对拍（#18）~~ **已落地 2026-12-28**（批次6）：scripts/check-layers.sh + media golden 帧哈希对拍；CI 步骤待 workflow 粘贴。

### 第三档：大工程（逐项立项，不打包）
1. wgpu GPU 合成（#20）：先 CPU/GPU 对拍框架，再效果子集。
2. MCP live 模式（#19）：先安全评审（令牌、默认关、审计日志）。
3. OTIO 导出（#17）；嵌套序列、三点编辑 Source 监视器（模型层评估后立项）。
4. 硬件解码（libav hwaccel 显式开关，失败明确回退软件并提示，不静默）。

## 5. 风险与纪律

- 缩略图/波形是后台 IO+解码大户：必须走优先级队列与字节预算，否则拖垮播放；4K 素材只抽代理。
- journal 写快照频率与 SSD 写入量：防抖 1s+仅 dirty 时写；大项目序列化在 worker 线程。
- 注册表改造触面大（app/mcp/cli）：分步迁移，先元数据后接线，保持每步测试全绿。
- 所有新功能延续既有纪律：无假按钮、未验证明说、双构建测试、覆盖率门、双语、模型不打包。

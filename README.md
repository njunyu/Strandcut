# Strandcut

本地优先、无水印、无账号的开源视频剪辑器。全部代码为原创实现
（非 fork，见 [ADR-0001](docs/adr/0001-agpl-own-code-route.md)），
使用自有名称与品牌；许可与署名见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。
（曾用名 Scrubline，2026-12-28 改名；旧项目文件/环境变量/用户目录兼容策略见 CHANGELOG。）

**状态：P0 骨架 + GUI 壳层 + 标题编辑/自动保存 + libav 真预览与音频（feature 门控）+ 时间线横向滚动与拖动移动/裁剪 + 解码线程/帧队列与代理 + 时间线缩略图条/音频波形/帧调度优先级（[docs/timeline-media.md](docs/timeline-media.md)）+ 多轨合成/混音与 libav 逐帧导出（libav 构建）+ 画布与导出设置面板 + P1 关键帧/转场/特效/字幕轨/变速/HEVC·AV1 导出 + 中英文界面切换 + P2 本地 AI 自动字幕/TTS 配音/降噪/人声伴奏分离/抠图/超分/视频稳定（模型用户确认后下载） + 首页项目列表与设置全页 + 组件工程化（token 单源/组件契约/行为测试/状态画廊，见 [docs/ui-layout.md](docs/ui-layout.md) 与 [docs/component-engineering.md](docs/component-engineering.md)，Lucide 图标）+ MCP 接口（`strandcut mcp`，AI 客户端驱动编辑，见 [docs/mcp.md](docs/mcp.md)）+ 调色六段/示波器/混音台/BS.1770 响度/关键帧贝塞尔/效果浏览器（[docs/color-audio.md](docs/color-audio.md)）。** 尚在 0.1.x 迭代：
已有文档模型、命令层与撤销、媒体探测、导出（可烧录标题），
以及 Slint 图形界面（统一删除/标题添加与编辑/播放/导出/
自动保存与崩溃恢复）。
预览/导出有两种实现（见下）：默认构建为 ffmpeg 子进程过渡方案
（单轨预览无音频、单轨拼接导出），`--features libav` 构建为进程内
libav 解码真预览 + 多轨合成/混音播放 + 逐帧渲染 libav 编码导出。
目标平台为 **Windows x86_64 桌面**（MVP 只做 Windows，macOS /
Android / Windows ARM 后置）；**Linux 包已先行落地并本机跑通**
（见下「Linux 安装」），Windows 构建+测试已由 CI 验证（全绿），真机未验证。

## 仓库结构

Rust workspace，依赖单向向下，核心层不知道 FFmpeg 与窗口的存在：

| Crate | 职责 |
|---|---|
| `crates/strandcut-core` | 文档模型（Project / Timeline / Track / Clip）、编辑命令与撤销/重做、项目文件读写。零 FFmpeg、零 UI 依赖 |
| `crates/strandcut-media` | 媒体探测（时长、分辨率、帧率、音轨）、解码（帧精确取帧 RGBA、音频重采样）、代理生成/缓存、帧调度优先级队列、时间线缩略图抽帧与波形峰值扫描；默认子进程实现，`libav` feature 切链接式 libav* |
| `crates/strandcut-export` | MP4 导出（H.264/HEVC/AV1 + AAC，可选字幕烧录/内嵌 mov_text）：默认构建单轨扁平化 + ffmpeg 子进程拼接；`libav` 构建多轨逐帧合成 + libav 编码器（硬件编码器探测框架） |
| `crates/strandcut-ai` | 本地 AI：模型目录（官方源+钉死 SHA-256）、下载管理、whisper.cpp 自动字幕、Kokoro TTS 配音、DPDFNet 降噪、Spleeter/UVR 人声伴奏分离（sherpa-onnx 子进程）、MODNet 抠图、Real-ESRGAN 超分（ONNX Runtime 动态加载）、vidstab 视频稳定。模型不进仓库不随包 |
| `crates/strandcut-mcp` | MCP server（stdio JSON-RPC 2.0，双时代协议 2026-07-28 + 旧版握手）：36 个工具覆盖项目/素材/时间线/标记/导出/撤销/本地 AI，单项目会话、串行处理、覆盖保护、绝不自动下载模型。见 [docs/mcp.md](docs/mcp.md) |
| `crates/strandcut-cli` | 命令行入口，二进制名 `strandcut`（`new` / `info` / `probe` / `export` / `captions` / `tts` / `denoise` / `matte` / `upscale` / `stabilize` / `models` / `mcp`） |
| `crates/strandcut-app` | Slint GUI 壳层，二进制名 `strandcut-app`（P0 阶段与 CLI 区分；发布时 GUI 改名 `strandcut.exe`）。窗口只是视图：几何换算、预览抽帧、会话接线都在其 lib 里，可无头单测 |

所有编辑都走 `strandcut-core` 的类型化命令（先校验、后应用、自带逆命令），
批量命令算一步撤销；GUI 与 MCP 共用同一入口。

项目文件为 JSON，扩展名 `.strandcut.json`：内容可读、可 diff，
`.strandcut` 前缀便于 Windows 注册文件关联。保存采用
“写临时文件 + 原子替换”，避免同步客户端/杀毒软件锁文件时损坏项目。

## GUI 壳层（P0 第一刀）

![Strandcut GUI P0](docs/gui-p0.png)

![Strandcut 标题与恢复横幅](docs/gui-p0-titles.png)

![Strandcut libav 真预览](docs/gui-libav.png)

![Strandcut 时间线滚动与拖动](docs/gui-timeline-drag.png)

![Strandcut 代理就绪](docs/gui-proxy.png)

![Strandcut 多轨合成](docs/gui-multitrack.png)

![Strandcut 画布设置](docs/gui-canvas-settings.png)

![Strandcut 导出设置](docs/gui-export-settings.png)

![Strandcut P1 关键帧/转场/特效](docs/gui-p1.png)

![Strandcut 中文界面](docs/gui-i18n-zh.png)

![Strandcut English UI](docs/gui-i18n-en.png)

![Strandcut 布局对齐（中文）](docs/gui-layout-zh.png)

![Strandcut layout alignment (English)](docs/gui-layout-en.png)

![Strandcut 纯图标工具栏（中文，导出 tooltip）](docs/gui-icon-toolbar-zh.png)

![Strandcut icon-only toolbar (English, Split tooltip)](docs/gui-icon-toolbar-en.png)

![Strandcut 字幕轨与变速](docs/gui-subtitle-speed.png)

![Strandcut 导出编码格式与字幕模式](docs/gui-export-codec.png)

![Strandcut 自动字幕（本地 AI）](docs/gui-ai-captions.png)

![Strandcut AI 配音（Kokoro）](docs/gui-ai-tts.png)

![Strandcut AI 降噪（DPDFNet）](docs/gui-ai-denoise.png)

![Strandcut AI 超分（Real-ESRGAN）](docs/gui-ai-upscale.png)

![Strandcut 视频稳定（vidstab）](docs/gui-ai-stabilize.png)

界面布局与交互基线见 [docs/ui-layout.md](docs/ui-layout.md)，UI 已组件化
（tokens.json 单源生成 theme.slint + components/manifest.json 契约 +
panes 拆分，规范见 [docs/ui-components.md](docs/ui-components.md)，
颜色字面量只许出现在 theme.slint，`scripts/check-ui-tokens.sh` 与
`tests/ui_contract.rs` 守门）：无边框 40px 单行标题栏纯图标
（左：logo + 首页/新建/打开/保存；中：可拖拽标题区仅显示工程名；
右：设置/导出（主按钮色）/窗口控制），
中部三栏——左侧素材库（顶部横向导航条：媒体/音频/文字/效果与
调色/调音面板入口；素材列表点击追加到时间线、标题/字幕、代理
状态）、中间预览监视器（节目监视器，含画布与缩放入口；下方
传输条：时间码在左、传输按钮居中、时长与缩放/Fit 在右）、
右侧属性检查器（默认折叠，按需展开基本/变速/关键帧/转场/效果/
文本分区，纵向滚动）；时间线上方剪辑工具栏纯图标（撤销/重做、
分割/统一删除、工具组、吸附开关/缩放/适应），其下时间线与状态栏。
纯图标按钮悬停显示中英双语 tooltip（Slint 内置 `Tooltip` 元素，
名称+快捷键），同一文本为无障碍标签；素材库/检查器行保留图标+文字。
界面图标为开源 Lucide（ISC，个别源自 Feather 为 MIT），仅 vendor
实际用到的 SVG 于 `crates/strandcut-app/ui/icons/` 并附 LICENSE，
登记见 NOTICE。颜色经 Slint `Image.colorize` 按 theme token 着色。
窗口最小尺寸 1024×560，三栏中预览区吸收缩放余量，素材库/检查器
宽度可拖拽并持久化。

（截图为 Linux Xvfb 下实跑画面，素材为 ffmpeg 合成测试图；第二张含
标题叠加、Titles 轨与崩溃恢复横幅；第三张为
`--features libav` 构建的进程内解码预览帧；第四张为横向滚动后
拖动 clip-B、尾部吸附到 clip-C 起点的拖动态，含吸附线与状态栏
实时位置，合成指针事件驱动；第五张为 4K 素材代理就绪态：片段
右上角 `proxy` 徽标、传输条 Proxy 开关与 Clear proxies、状态栏
就绪提示，预览帧由代理解码；第六张为 libav 构建多轨合成：下层
纯蓝、上层纯红 50% 不透明度叠出紫色，标题叠加，传输条含选中
片段的 Opacity 滑杆；第七、八张为画布设置与导出设置面板
（XTest 合成点击打开，导出面板显示项目文件里持久化的
720p/24fps/CRF22/128kbps 与默认构建的编码器禁用说明）；第九张为
P1：选中 red 片段后 Keyframes 行（属性选择、播放头加/删关键帧、
Scale/X/Y/Volume 滑杆、Transition Crossfade 1.5s）与 Effects 行
（saturation/blur 已启用），时间线 red 片段头部黄色带为转场区、
底部 ◆ 为关键帧标记，Opacity 滑杆显示播放头处求值 30%；第十、
十一张为同一场景的中文/英文界面对照，工具栏右侧语言下拉显示
当前选择，选中 blue 片段后关键帧/转场/特效行与状态栏均随语言
切换；第十二张为字幕轨（绿色字幕片段、预览底部居中深色底衬
字幕叠加）与选中 2x 片段后的变速检查器（滑杆 + 0.5/1/2x 预设）；
第十三张为导出面板的编码格式（HEVC）与字幕模式（烧录+内嵌）
选择，软件编码器标签随编码格式显示 libx265。）

```sh
cargo run -p strandcut-app -- [project.strandcut.json]
```

已接线：新建/打开/保存 `.strandcut.json` 项目（原生文件对话框，
Windows 上为系统对话框）、导入素材（ffprobe 探测后加入素材库并在首个
非标题轨末尾生成片段，可撤销）、时间线片段按时长比例绘制与点击选中、
播放头拖动 scrub（标尺/空白区；点片段只选中不动播放头）、播放/暂停
（播放头按真实时间推进）、在播放头处分割、统一删除（选中关键帧
删关键帧，否则删片段并留空隙；波纹删除命令保留但默认无按钮/快捷键，
可在设置 > 快捷键改绑）、撤销/重做、缩放/Fit、导出 MP4
（后台线程，状态栏反馈；libav 构建有进度百分比与取消按钮，默认
构建子进程导出为不确定状态）。快捷键：
空格播放/暂停、S 分割、Delete/Backspace 删除、Ctrl+Z/Y 撤销/重做、
Ctrl+S 保存、Home/End 跳首尾、Esc 取消拖动、Ctrl+0 首页、Ctrl+, 设置、
Ctrl+1..6 切换工作区；全部
快捷键可在设置 > 快捷键改绑（命令注册表同源，见
docs/command-registry.md）。
所有编辑走 core 命令层。

**时间线滚动与拖动编辑**：横向滚动偏移以秒存储，底部滚动条拖动、
Shift+滚轮/触控板横向滚动、普通滚轮缩放（以播放头为锚点，播放头
不在视口内时不跳视图）、Fit 重置偏移；播放时播放头出视口自动跟随
分页（播放中手动滚动则暂停跟随，下次按 Play 恢复）；视口外片段不
渲染。拖动片段主体移动（含跨轨）：4px 阈值区分点击选中与拖动，拖动
中幽灵预览、模型不动，松手提交一条 Move 命令一步撤销，Esc 取消；
首尾吸附播放头/其他片段首尾/0 点（8px 阈值、黄色吸附线，按住 Alt
临时关吸附）；与目标轨片段碰撞时贴边钳制到最近合法位，不重叠、不
为负。跨轨规则：标题片段只能在 Titles 轨、字幕片段只能在 Subtitles
轨、媒体片段不能进这两轨，
非法行回弹到上一合法行（session 层同样强制）。拖动片段左右边缘
（7px 热区，悬停变 ew-resize 光标）裁剪：左边缘同步改 start 与
source_in（媒体不越素材头；变速片段按速度积分/平均速度换算，
见下）、右边缘改时长（媒体不越素材尾；标题/字幕/图片无源限制），最小时长 0.1s，与相邻片段碰撞钳制，拖动中状态栏
显示起止/时长，松手一条 Trim 命令。拖动期间停播；松手提交后才标脏
并启动自动保存防抖。约束计算在 `strandcut-app::drag` 纯函数模块，
无头单测覆盖。

**标题**：工具栏 Add title 在播放头处生成 3 秒标题片段（自动建置顶
Titles 轨）；选中标题后编辑行可改文本、字号、颜色（预设色板）、
垂直位置（上/中/下），一次 Apply 一步撤销。播放头落在标题时段时
预览区叠加显示标题（Slint 文字，字号按预览比例近似缩放）；导出时用
ffmpeg drawtext 烧录，文本经临时文件 `textfile=` 传入，冒号/引号/
百分号/括号/换行/中文均原样通过。字体自动发现系统 CJK 字体
（Windows 微软雅黑/黑体、macOS 苹方、Linux Noto Sans CJK），可用
`STRANDCUT_FONT` 环境变量指定；找不到字体时导出明确报错，绝不静默
丢标题。预览与导出字体渲染可能有细微差异（过渡方案）。默认构建导出时标题
时间按空隙压缩后的时间映射，纯空隙上方的标题不出现；libav 构建
逐帧导出不压缩空隙，标题按时间线原位烧录、空隙上方也显示。

**字幕轨**：专用 Subtitles 轨（位于 Titles 轨下方、媒体轨上方，
绿色片段），与标题轨区分：字幕默认底部居中、白字、40px、3px
描边 + 半透明深色底衬，预览叠加与导出烧录同位置/同风格族
（字体沿用标题的 CJK 发现逻辑与 `STRANDCUT_FONT`）。素材库有
「添加字幕 / 导入字幕… / 导出字幕…」入口（Lucide captions
图标，中英双语）：添加在播放头生成 2 秒字幕；导入 SRT/WebVTT
（容错解析：BOM、可选序号/标识、`,`/`.` 毫秒、可选小时、VTT
cue settings 忽略、NOTE/STYLE/REGION 块跳过；内联样式标签
`<i>`/`<font>`/ASS `{\\an8}` 等**剥离不保留**，实体解码，
多行保留；无法解析或与已有字幕重叠的 cue 跳过并在状态栏计数，
不静默改时序）；导出 SRT/VTT 文件（按扩展名选格式）。字幕
片段复用拖动/裁剪/分割/删除，选中后在检查器编辑
文本/字号/颜色/位置（与标题共用编辑行，标题切换为「字幕」），
全部走命令可撤销（导入整批一步撤销；轨道创建本身仍非命令，
同 Titles 轨已知限制）。导出视频时字幕模式可选**烧录 / 内嵌
mov_text 字幕流 / 两者 / 不包含**，默认烧录（绝不静默丢字幕）：
libav 构建烧录走标题同款预渲染叠加、内嵌直接写 mov_text 包
（时间线原位、语言 und）；默认构建烧录走 drawtext、内嵌经
临时 SRT 输入映射 mov_text，两者时间均按空隙压缩映射（纯空隙
上方字幕不出现，与标题一致）。

**自动字幕（本地 AI，P2）**：素材库「自动字幕（AI）…」面板
（Lucide sparkles 图标，中英双语）选模型档位（tiny/base/small/
large-v3-turbo，量化 q5，32–574 MB）、语音语言（自动/中文/英文）
与范围（整条时间线混音识别 / 选中片段），生成字幕进字幕轨、
一步撤销、重叠 cue 跳过计数。引擎为 whisper.cpp（MIT）子进程
`whisper-cli`（可执行文件旁 / PATH / `STRANDCUT_WHISPER_CLI`），
权重为 OpenAI Whisper（MIT）ggml 转换版：**不进仓库、不随包
分发**，首次使用确认后从官方 Hugging Face 托管下载到用户数据
目录，SHA-256 校验、失败清理、可删除；下好后完全离线。
变速/音量在提取时应用，识别时间即时间线时间；过长段按标点
切分。CLI 同管线：`strandcut captions <project> [--model …]
[--language auto|zh|en] [--clip <id>] [--download] [--srt <out>]`，
`strandcut models [list|download|delete]`。本机实测（4 核 VM、
whisper.cpp 官方 jfk.wav 11s 英文）：tiny 约 6.0 倍实时、base
约 1.9 倍实时，转写正确；**中文识别未实测**（无中文样本），
中文推荐 small 以上。Windows 随包分发 whisper-cli.exe 与真机
验证未做。选型/许可/语义/后续 AI 路线见 [docs/ai.md](docs/ai.md)。

**AI 配音 / 降噪 / 抠图（本地 AI，P2）**：素材库三个入口
（Lucide mic/audio-lines/scan-face 图标，中英双语），共用模型
下载管理（确认后官方源下载、逐文件 SHA-256、可删除、离线运行）。
配音为 Kokoro-82M v1.1-zh（Apache-2.0，176 MB int8 包，中英
103 音色，面板选英文女/中文女/中文男、语速 0.5–2x，文本可从
选中字幕预填），经 sherpa-onnx 子进程合成，产物落 Voiceover 轨
一步撤销；whisper 回识别闭环验证中英文可懂。降噪为 DPDFNet
48kHz（Apache-2.0，11 MB），强度 0–100 映射衰减上限，整段源
音频降噪后替换素材源（视频 mux 回、视频流 copy；原文件保留、
一步撤销），实测纯噪声段降 56.6 dB、语音段保留。抠图为
MODNet 人像模型（Apache-2.0，6.6 MB 量化版，ONNX Runtime
动态加载），图片出 alpha PNG、视频片段出 VP9 alpha WebM
（长边上限 1280）替换素材源参与多轨合成，质量三档
（256/384/512 推理短边，CPU 约 0.2–0.6 秒/帧，建议短片段）。
CLI 同管线：`strandcut tts|denoise|matte … [--download]`。
引擎二进制（sherpa-onnx、libonnxruntime）按可执行文件旁/PATH/
环境变量发现，Windows 随包打包与真机验证未做。选型对比
（Piper/DeepFilterNet/RVM 许可）、语义与实测见
[docs/ai.md](docs/ai.md)。

**AI 超分 / 视频稳定（本地 AI，P2）**：素材库两个入口
（Lucide scaling/activity 图标，中英双语）。超分为
Real-ESRGAN general-x4v3（BSD-3-Clause 权重，4.87 MB ONNX
转换版用户确认后下载校验，ONNX Runtime 动态加载同抠图）：
选中图片/视频片段 2x/4x（网络原生 4x，2x 为降采样），
256px 分块羽化拼接，产物（PNG / MP4 保留音频）替换素材源
一步撤销；视频输出长边上限 3840px 超限明确报错，透明
通道压黑底（面板明示）。CPU 实测 256×192 约 1.75 秒/帧、
640×360 约 6.4 秒/帧（release），仅建议短片段；细节梯度
能量比双线性更接近真值，合成图案 PSNR 略低于双线性
（如实记录于 docs/ai.md）。稳定为 FFmpeg vidstab 两遍
（libvidstab GPL-2.0-or-later，需 GPL 构建如 BtbN
win64-gpl，缺失明确报错）：平滑强度 0–100、裁剪放大/黑边
二选一，无需下载模型，产物 MP4 保留音频替换素材源一步
撤销；合成正弦抖动实测帧间位移方差 21.88 → 0.67 px²。
CLI 同管线：`strandcut upscale|stabilize …`。

**人声/伴奏分离（本地 AI）**：左栏音频分类唯一入口
（Lucide split 图标），双档模型用户确认后下载校验：
快速档 Spleeter 2stems fp16（39 MB，中文歌 26s 实测
RTF 0.058）/ 高质量档 UVR-MDX-NET-Voc_FT（67 MB，
CPU 约实时或更慢、内存随时长涨故长片段分块分离）。
产物落 Vocals/Accompaniment 两轨与选中片段对齐
（继承变速/音量），原片段默认静音保留，整批一步撤销；
设置增强分类有两张模型卡管下载/删除。CLI
`strandcut separate <input> <vocals.wav> <accompaniment.wav> [--tier spleeter|uvr] [--download]`，
MCP `ai_separate_clip`。分离质量未经真人听测（无声卡），
选型/许可/实测见 [docs/ai.md](docs/ai.md) 与
[docs/audio-separation-plan.md](docs/audio-separation-plan.md)。

**变速**：片段恒定变速 0.25x–4x + 速度曲线（第六条关键帧轨，
与其它属性同为时长分数坐标）。语义：`duration_secs` 恒为
时间线时长，源素材跨度 = 速度对时间的积分；检查器变速滑杆/
0.5·1·2x 预设设恒定速度时**保持源跨度、时长按比例缩放**
（2x 时长减半）并清除曲线，变慢会与下一片段重叠时明确报错
（不隐式波纹推移）；曲线编辑（关键帧属性选「速度」后在播放头
加关键帧）保持时间线时长、改变源跨度。裁剪保留分数（曲线随
新时长拉伸）：左裁剪 `source_in` 按被裁分数的速度积分推进
（向左扩展按起始速度外推并受素材头限制），右裁剪按平均速度
受素材尾限制；分割按左半源跨度推进右半 `source_in` 并钉住
接缝速度；转场 ghost 按末端速度外推。音频**保调**时间伸缩
（不变调）：libav 路径为自写 WSOLA（`strandcut-media::
timestretch`，预览播放与导出共用），默认构建导出映射 ffmpeg
`setpts` + `atempo` 链。生效范围：libav 构建 scrub/播放/导出
恒定与曲线全一致；默认构建预览抽帧按变速映射源时间（无音频），
子进程导出支持恒定变速，**速度曲线明确报错**提示改用 libav
构建，绝不静默丢弃。GUI 降级说明：曲线无专用曲线编辑器，
经关键帧属性选择 + 播放头加/删关键帧编辑（与其它属性一致），
无缓动选择器（模型支持）。

**自动保存/崩溃恢复**（[docs/recovery.md](docs/recovery.md)）：
编辑后静默约 1 秒（设置可调间隔/保留份数），worker 线程把快照
写入用户数据目录的崩溃 journal 版本环（默认保留 5 份），并镜像
旧版恢复文件（项目旁 `<项目>.strandcut.json.autosave` / 未保存
项目的 `untitled.strandcut.json.autosave`，旧构建兼容）。会话
持有 OS 文件锁判活：正常退出清 journal 并删锁，崩溃/kill -9 后
下次启动经横幅提示恢复/放弃（已保存项目要求快照较新）；另一
活会话占用时明确报错不竞写。恢复后标记未保存；未保存状态在
状态栏项目路径与窗口标题以 `*` 标记；关闭窗口时有未保存修改
会弹保存/放弃/取消确认。

**预览与播放（两种构建）**：默认构建为过渡方案——播放头处帧图由系统
`ffmpeg` 抽帧为 PNG 显示，源时间按 100ms 网格量化并缓存、拖动时防抖
限频，因此预览约 10fps、无音频，播放头按墙钟推进。
`--features libav` 构建为真预览：进程内 libav 解码（ffmpeg-the-third
绑定），scrub 时 seek 后解码丢弃到目标 PTS 实现帧精确取帧，swscale 转
RGBA 显示（宽上限 960）；播放时解码视频帧与音频（swresample 重采样
到设备采样率/声道，cpal 输出，Windows WASAPI / Linux ALSA），**音频
时钟为主时钟**（以设备实际播放采样数推导时间线位置，视频帧对齐
音频），无声卡/设备不可用时自动回退墙钟并在状态栏说明；片段切换
重开/定位解码器，空隙与无音频素材补静音。默认构建为单轨预览/播放
（取最上层可见媒体轨）；libav 构建为多轨合成/混音（见下节）。

**解码线程 + 帧队列（libav 构建）**：解码不再跑在 UI tick 上。
播放与 scrub 静帧各有一个解码工作线程（`decode_thread`），经 channel
接收命令（播放片段/seek 静帧/暂停/关闭）；视频帧走容量 12 的有界
channel 进 UI 侧帧队列（`frame_queue`，帧已缩放到 ≤960 宽，单帧约
2MB，队列上限约 25MB；满时工作线程阻塞在发送上形成背压，不无限
堆内存），音频块走容量 64 的有界 channel。UI tick 只排空 channel、
填音频环缓冲、按音频时钟取应显示的最新帧；迟到帧（更新的帧已到期）
丢弃并计数，seek/暂停/切段时清空队列并递增代际号，旧代际帧永不
上屏。解码错误经事件回报状态栏；关窗/切项目时发送 Shutdown、排空
channel 解阻塞后 join，不挂死。队列/丢帧/代际逻辑为纯函数单测
（假帧源），工作线程有合成素材端到端测试。

**代理（proxy，两种构建都可用）**：长边超过 1920 的素材在导入/打开
项目时后台生成代理（规格 4.6：四分之一尺寸、长边不小于 960，4K→
960x540；H.264 veryfast CRF24、GOP 30、保留原帧率与 AAC 音频），
生成走 `ffmpeg` 子进程单工作线程串行执行——默认构建本就依赖
ffmpeg，libav 构建标题预渲染也仍用 `ffmpeg` 子进程，故代理不另做
libav 编码。
缓存目录为每用户缓存目录（Windows `%LOCALAPPDATA%\Strandcut\proxies`、
macOS `~/Library/Caches/Strandcut/proxies`、Linux
`$XDG_CACHE_HOME/strandcut/proxies`）；代理是可丢弃的本机缓存，
不应随项目进 OneDrive 同步。
文件名含源文件指纹（规范路径+大小+mtime 的 FNV-1a 哈希），源文件
变更自动失效重建，孤儿文件由 10GiB 上限的 LRU 清理回收（按 mtime，
命中时 touch）；传输条有 Proxy 开/关与 Clear proxies 手动清理。
预览/scrub/播放优先解码就绪代理（片段徽标 `proxy…`/`proxy`/
`proxy failed`，就绪时静帧无缝切换、播放下次 Play 生效），生成中/
失败回退原素材不阻塞编辑，**导出永远使用原素材**。硬件解码
（NVDEC/QSV/VAAPI）尚未接入，当前为软件解码，后续再做。

**多轨合成/混音（libav 构建）**：画布来自时间线模型
`width/height/fps`（新项目默认 1920x1080@30，旧项目文件兼容；
导入首个素材不自动匹配画布，画布设置 UI 待做，`Session::set_canvas`
已备）。片段适配为 **contain**：等比缩放完整显示、居中、黑边
（letterbox/pillarbox），不裁剪不拉伸——竖屏 1080x1920 在
1920x1080 画布上渲染为 608x1080 居中。轨道叠放：轨道列表
index 0 为最上层（与 Titles 置顶一致），合成自下而上 alpha-over；
`visible=false` 轨不参与合成，`muted` 轨不参与混音（画面仍合成）。
片段有 `opacity`（默认 1.0，旧文件兼容），选中片段后传输条出现
Opacity 滑杆，拖动实时预览、整段拖动一步撤销；带 alpha 的 PNG
图片片段参与合成。合成器为 CPU RGBA8 非预乘 alpha-over
（有效 alpha = 源 alpha x opacity，画布以不透明黑为底），纯函数
在 `strandcut-media::compose`，wgpu 合成不在本次范围。
scrub 静帧：同一时刻所有可见轨片段各取一帧（每层一个解码线程，
最多 4 层）在预览画布尺寸（宽上限 960）合成上屏，单层失败合成
其余层并在状态栏说明；标题仍走 Slint 叠加（遵循 opacity），与
导出烧录的字体渲染可能有细微差异。播放：每活跃片段一路解码
线程（上限 4 路，超限只合成最上层 4 路并在状态栏提示，低层
丢弃）；各轨音频重采样到 48kHz 立体声求和混音，muted 排除、
空隙静音，软限幅（0.9 以下线性、以上指数膝部渐近 1.0）防削波；
仍以音频主时钟对齐逐帧合成。

**libav 逐帧导出（libav 构建）**：按画布帧率逐帧全分辨率合成
（帧数 = ceil(时长 x fps)，空隙黑帧+静音，总时长与时间线一致）
→ swscale RGBA 转 YUV420P → 所选编码器（H.264 libx264 / HEVC
libx265 打 `hvc1` tag / AV1 libsvtav1 preset 8；CRF 由导出设置，
默认 18，见下映射）+ AAC（码率由导出设置，默认 160kbps）立体声
48kHz 混音 → MP4
mux。导出永远用原素材不用代理。状态栏显示进度百分比，工具栏
Cancel export 可取消，取消/出错删除半成品文件。标题方案：每个
标题片段预渲染为一张全画布透明 PNG（ffmpeg 子进程 drawtext，
复用现有字体发现与 `textfile=` 传入，中文/冒号/百分号/引号/
换行行为与默认构建一致），libav 解码后按轨道位置与 opacity
逐帧 alpha 合成；因此 libav 构建有标题时仍需要系统 `ffmpeg`
二进制，缺失时明确报错不静默丢标题。硬件编码（NVENC/QSV/AMF）
只做探测+显式选择框架：`ExportSettings.encoder` 选硬件时按名
（按编码格式拼 `h264_/hevc_/av1_nvenc|qsv|amf`）查找并打开
编码器，不可用明确报错提示回退 Software，绝不静默替换；
软件编码器（libx264/libx265/libsvtav1）同样按名探测，缺失
明确报错不换编码。GUI 导出面板已提供编码器选择（默认软件
编码，默认构建禁用该选择）。画布宽高为奇数时明确报错
（yuv420p 要求
偶数），画布面板在编辑期就阻止奇数。

**画布与导出设置**：工具栏 Canvas 按钮（显示当前画布）打开画布
面板：预设 1920x1080 / 1280x720 / 3840x2160 / 1080x1920 竖屏 /
1080x1080 方形、自定义宽高、帧率预设 24/25/30/50/60 或自定义；
宽高必须为偶数（H.264 yuv420p，奇数面板内报错阻止应用，不静默
取偶）、16–7680、fps 1–240；应用走 core `SetCanvas` 命令一步
撤销并标脏触发自动保存，预览画布比例即时更新（contain 不拉伸）；
「Match first media」按素材库首个视频的分辨率/帧率匹配（奇数源
向下取偶）。标题位置/字号为画布相对语义，改画布不改变其含义，
导出按新画布。点 Export MP4 先开导出设置面板：分辨率档（跟随
画布 / 720p / 1080p / 4K，档位指短边、保持画布比例、偶数、不
放大）、**编码格式（H.264 / HEVC / AV1）**、帧率（跟随画布或
24/25/30/50/60）、CRF 滑杆 12–32（低=高质量大文件；滑杆为
H.264 尺度，x265 同尺度，SVT-AV1 自动映射 +12，默认 18→30）、
编码器（Software/NVENC/QuickSync/AMF，软件标签随编码格式显示
libx264/libx265/libsvtav1）、音频码率 96–320kbps、**字幕模式
（烧录/内嵌/两者/不包含，默认烧录）**，并显示输出尺寸与
**粗估**文件大小（CRF 是质量目标非码率，面板已标注粗估；
HEVC/AV1 按 0.55/0.45 系数缩小估算）。容器恒 MP4，HEVC 打
`hvc1` tag（Apple/QuickTime 兼容，ffmpeg 默认 hev1 会被拒）。设置存**项目文件**
`export_settings`（serde default 兼容旧项目、默认值不写出），
重开项目恢复；改动标脏随保存/自动保存持久化，但不进撤销栈
（设置非时间线内容）。生效范围：libav 构建全部生效（逐帧合成
直接在输出尺寸进行）；默认构建子进程导出映射编码格式/字幕
模式/恒定变速/分辨率缩放/fps/CRF/音频码率到 ffmpeg 参数，
硬件编码器选择在面板禁用并注明原因，项目里若存有硬件编码器
（libav 构建写入）子进程导出明确报错提示回退 Software，
绝不静默替换。导出进行中面板 Export
按钮禁用、工具栏入口提示已在导出，进度/取消行为不变。CLI
`export` 共用同一偏好结构：以项目存储值为底，`--resolution /
--fps / --crf / --encoder / --codec h264|hevc|av1 /
--subtitles burn|embed|both|none / --audio-bitrate` 覆盖。

**P1 关键帧 / 转场 / 特效**（模型在 `strandcut-core::p1`，serde
default 兼容旧项目，未用 P1 的片段序列化不变）：

- **关键帧**：片段级六条属性轨——不透明度 opacity（0–1）、缩放
  scale（0.05–8）、位置偏移 offset x/y（-1–1，画布宽/高比例）、
  音量 volume（0–2 线性增益）、速度 speed（0.25–4，语义见上
  「变速」；标题片段至少 opacity）。位置为片段
  时长**归一化分数 0–1**（规格口径）：裁剪保留分数，动画随新时长
  拉伸/压缩；分割按分割点分数重映射到两半并在接缝两侧钉住求值
  值，曲线连续不跳变。插值线性 + 缓动（ease-in/out/in-out 三次
  曲线，存于起始关键帧）；首尾之外保持端值；无关键帧时与静态值
  行为完全一致。求值为纯函数（`Clip::evaluated_at`），scrub 预览/
  播放/libav 导出共用。合成器在 contain 几何上按 scale（绕中心）+
  偏移变换、双线性采样；混音逐帧乘 volume。GUI：选中片段出现
  Keyframes 行（属性选择 + 在播放头加/删关键帧 ◆，滑杆显示并编辑
  播放头处求值，scale/x/y/volume 滑杆无关键帧时在播放头自动建
  关键帧），时间线片段底部 ◆ 标记关键帧位置；全部走命令可撤销，
  滑杆拖动合并一步。缓动曲线选择 GUI 暂未提供（模型与求值已支持，
  可经项目文件设置）。
- **转场**：存于入画片段 `transition_in`，同轨相邻（前一片段恰好
  在入画起点结束）才生效，否则模型保留但渲染忽略；类型交叉淡化
  crossfade 与淡入淡出 dip-to-black，时长 0.05–10s 且不超过入画
  片段时长。**重叠式占时**：窗口为入画片段前 `duration` 秒，
  时间线总时长不变；出画片段在窗口内继续从其素材余量（handle）
  解码，余量不足时冻结最后一帧、音频静音。视频权重：crossfade
  为入画 alpha=p 叠在全不透明出画之上（alpha-over 得线性混合，
  中点 50/50），dip-to-black 前半出画淡到黑、后半入画自黑淡入
  （中点全黑）；音频权重 crossfade 为 (1-p, p) 同步交叉淡化。
  转场区双路解码，占用 2 路播放解码上限（共 4 路，超限仍只合成
  最上层 4 路并提示）。GUI：Keyframes 行右侧 Transition 选择 +
  时长滑杆（非相邻/时长超限明确报错），时间线入画片段头部黄色
  半透明带标记转场区，可撤销。
- **特效**：片段级有序特效链（可叠加、顺序有意义、可开关）：
  亮度 brightness（-1–1，0 中性，加性）、对比度 contrast（0–2，
  1 中性）、饱和度 saturation（0–2，1 中性，0 灰度，Rec.601
  亮度）、模糊 blur（0–20，0 中性，半径为 1080p 参考高度像素、
  按帧高缩放使预览/导出观感一致，可分离盒式模糊，只动 RGB 保
  alpha）。CPU 在合成前对层帧应用；全中性/禁用时借用直通零拷贝。
  GUI：Effects 行添加/开关/参数滑杆/删除，拖动合并一步撤销。
- **两种构建生效范围**：libav 构建 scrub/播放/导出全生效且一致；
  默认构建预览为子进程单帧（不应用关键帧/转场/特效，变速源时间
  映射与字幕叠加除外；选中片段的滑杆仍可编辑模型），子进程导出
  遇到关键帧（速度曲线单独命名）/转场/非中性特效/片段音量时
  **明确报错**并提示改用 libav 构建，绝不静默丢弃效果出片
  （中性/禁用特效、恒定变速、字幕烧录/内嵌不拦截）。

**性能实测（本机，勿外推）**：合成 4K 素材（testsrc2 3840x2160
30fps 3 秒，libx264 veryfast CRF26 + AAC，4.6MB），本机 4 核
AMD EPYC、无 GPU 硬解、release 构建，`decode_bench` example 两次
运行结果一致：原素材顺序解码约 55fps（18ms/帧，含缩放至 960 宽
RGBA），帧精确 seek 取帧平均约 840ms（长 GOP 需从关键帧解码
前进）；代理（960x540）顺序解码约 1350fps（0.7ms/帧），seek 平均
约 13ms；代理生成约 2.0 秒（约 1.5 倍实时）。即顺序播放解码本身
在本机够 30fps，但改造前同步解码把每帧 18ms 与 seek 的近秒级
耗时压在 UI tick 上；解码线程把这部分移出 tick，代理把 scrub
seek 降到帧间隔量级。复现：
`cargo run --release -p strandcut-media --features libav --example decode_bench -- <4K素材>`。
多轨合成实测（同机 release）：两层 960x540 RGBA alpha-over 合成
约 6.5ms/帧（约 153fps，1:1 快路径；双线性缩放路径更慢）；三特效
叠加（亮度+饱和度+模糊半径 4）960x540 约 17.9ms/帧（约 56fps，
模糊占大头），复现
`cargo run --release -p strandcut-media --example compose_bench`。
AV1 编码小样本（同机 debug 构建集成测试）：1 秒 320x240@30
libsvtav1 preset 8 导出全程约 0.60 秒（约 1.7 倍实时，含合成/
音频/封装；小分辨率勿外推到 1080p/4K）。已知限制：默认构建
单轨预览/拼接导出、libav 播放同时活跃片段超过
4 路时只合成最上层 4 路、播放中代理就绪不中途
切换（下次 Play 生效）、片段边界处解码器重开可能短暂冻帧、软件
解码（无硬件解码）、拖动到视口边缘不自动
滚动（先滚动/缩放再拖）、素材库条目与 Titles 轨创建本身尚不是命令
（撤销导入/加标题只删片段）、默认无独立波纹删除入口（统一删除交互）、
标题/字幕无字体选择与逐词样式（描边/底衬在模型中，GUI 未
暴露编辑）、标题/字幕编辑为单行输入（多行文本可经导入/项目
文件写入，导出与预览均支持换行）、字幕导入剥离内联样式、
速度曲线无专用曲线编辑器（经关键帧编辑）、
关键帧缓动曲线 GUI 未提供选择（模型支持）、标题片段 scale/偏移
在 Slint 预览叠加层未应用（libav 导出与合成预览的 opacity 已
求值）、转场仅同轨相邻且窗口在入画片段头部（无居中/扩展式）、
默认构建预览不应用关键帧/转场/特效且含此类 P1 的项目子进程
导出明确报错（恒定变速与字幕除外，见上）。

界面语言支持简体中文与英文：默认跟随系统语言（zh 开头为中文，
其余英文；Windows 取用户区域设置，Unix 取 LC_ALL/LC_MESSAGES/
LANG/LANGUAGE），工具栏右侧下拉可手动选跟随系统/中文/English，
即时生效不重启，选择持久化到用户配置目录的
`preferences.txt`（Windows `%APPDATA%\Strandcut`、macOS
`~/Library/Application Support/Strandcut`、Linux
`$XDG_CONFIG_HOME/strandcut` 或 `~/.config/strandcut`）。
覆盖工具栏、传输条、标题/字幕/变速/关键帧/转场/特效行、
画布与导出面板、
恢复横幅、状态栏消息、原生文件对话框标题与关窗保存提示；
session/core/settings 的已知错误文案有映射。未覆盖：CLI 输出、
ffmpeg/libav/操作系统原始错误文本（保留原文，不隐藏）、用户自命名
的轨道/片段/项目名。文案表在 `crates/strandcut-app/src/i18n.rs`
（自维护 Rust 字符串表注入 UI 属性，非 gettext .po；每 key 中英
同行、占位符一致性有单测，缺译文回退英文）。

编码器许可/专利现状（一句如实提示，非法律意见）：x264/x265
为 GPL-2.0-or-later（随 GPL 版 FFmpeg 分发时须满足 GPL），
SVT-AV1 为 BSD-3-Clause-Clear + AOM 专利许可；H.264/HEVC
格式本身另有专利池授权问题，AV1 由 AOM 专利许可覆盖，
公开发布/商用前需单独评估（见 NOTICE 末行）。

GUI 框架 Slint 为三选一许可（GPL-3.0-only / royalty-free / 商业），
本项目选择 **GPL-3.0-only** 一档，与 AGPL-3.0-or-later 一并分发，
详见 [NOTICE](NOTICE)。文件对话框用 rfd（MIT）。

## 媒体层两种实现（feature 门控）

`strandcut-media` 有两种实现，由 Cargo feature `libav` 切换（定义在
media 并透传到 app/cli，默认关）：

- **默认（关）**：调用系统 `ffprobe` / `ffmpeg` 子进程做探测与抽帧，
  构建不依赖 FFmpeg 开发库，行为与骨架阶段一致。
- **`libav`（开）**：进程内链接 libavformat/libavcodec/libswscale/
  libswresample（绑定 ffmpeg-the-third 6，支持 FFmpeg 5.1–9.0；
  只启用 format/software-scaling/software-resampling 最小集）。
  probe、预览取帧、多轨合成/混音播放都走链接式实现；**导出切
  libav 编码器**（多轨逐帧合成 + libx264/AAC，见上节），标题预渲染
  与代理生成仍用 ffmpeg 子进程。特效、转场是后续工作。

选型说明：ffmpeg-the-third 是 ffmpeg-next 的活跃维护分支（原项目
已转维护模式），版本线 `6.0.0+ffmpeg-9.0` 覆盖 FFmpeg 9.x，绑定
本身 WTFPL 许可；自写最小 FFI 维护成本与不安全面都更大，不采用。
音频输出用 cpal 0.18（Apache-2.0，WASAPI/ALSA/CoreAudio 跨平台）。

构建 libav 版需要 FFmpeg 开发库 + libclang（bindgen）：
Ubuntu 装 `libavcodec-dev libavformat-dev libavutil-dev
libswscale-dev libswresample-dev libclang-dev pkg-config
libasound2-dev`（24.04 为 FFmpeg 6.1）；Windows 用 BtbN
`win64-gpl-shared` 共享构建并设置 `FFMPEG_DIR`（见下）。
本机 Linux 已实测链接系统 FFmpeg 6.1 开发库跑通全部测试；
Windows/BtbN 8.1 路径已由 GitHub Actions CI 实跑验证
（test 与 test-libav 全绿）。

## Linux 安装

```sh
tar -xzf strandcut-<version>-linux-x86_64.tar.gz
sudo apt install ffmpeg   # 系统依赖（代理/标题预渲染/稳定/AI 抽音频）
./strandcut-<version>-linux-x86_64/bin/strandcut-app   # GUI
./strandcut-<version>-linux-x86_64/bin/strandcut --help # CLI / MCP
```

包内含 libav 构建（真预览/多轨导出）、FFmpeg 6.1 库闭包与
AI 引擎（whisper-cli、sherpa-onnx、ONNX Runtime）；AI 模型
权重不随包，首次使用时确认下载。系统需 glibc ≥ 2.39
（Ubuntu 24.04+）、X11/xcb、fontconfig、ALSA 与 CJK 字体。
依赖矩阵、打包命令与干净环境跑通记录见
[docs/packaging-linux.md](docs/packaging-linux.md)。

## 构建与测试

前置：Rust 1.93+（`rust-toolchain.toml` 固定 stable 通道）、
FFmpeg 7+（`ffmpeg` / `ffprobe` 在 PATH 中，仅运行 probe/export 时需要）。

```sh
cargo test --workspace          # 默认构建测试（含无头 GUI 会话集成测试，需 ffmpeg，缺失时自动跳过）
cargo test --workspace --features libav   # libav 构建测试（需 FFmpeg 开发库，见上）
cargo run -p strandcut-app --features libav   # 真预览 + 音频的 GUI
cargo run --release -p strandcut-media --features libav --example decode_bench -- <4K素材>  # 原素材 vs 代理解码基准
cargo run -p strandcut-cli -- --help
cargo run -p strandcut-cli -- new demo.strandcut.json "Demo"
cargo run -p strandcut-cli -- probe some-video.mp4
cargo run -p strandcut-cli -- export demo.strandcut.json out.mp4
```

质量门（与 CI 一致）：`cargo fmt --all --check`、两种 feature 组合的
`cargo clippy --workspace --all-targets [--features libav] -- -D warnings`
与 `cargo test --workspace [--features libav]`。GitHub Actions 在
`windows-latest` 与 `ubuntu-latest` 上跑默认与 libav 两套检查
（libav 的 Windows 腿下载 BtbN 并设 `FFMPEG_DIR`）；CI 已在
njunyu/Strandcut 实跑全绿。

## Windows 安装

便携包 `strandcut-<version>-windows-x86_64.zip`：解压后
双击 `strandcut-app.exe`（GUI）或运行 `strandcut.exe`
（CLI/MCP）。包内含 libav 构建、BtbN FFmpeg 8.1 DLL 与
ffmpeg/ffprobe、AI 引擎（whisper-cli、sherpa-onnx、
ONNX Runtime）；AI 模型权重不随包，首次使用时确认下载。
包未签名，SmartScreen 提示时选「更多信息 → 仍要运行」，
并核对 SHA-256 校验和。依赖矩阵、打包命令与验证状态见
[docs/packaging-windows.md](docs/packaging-windows.md)。

## Windows 构建说明

- 工具链：MSVC 版 Rust（`x86_64-pc-windows-msvc`）+ Visual Studio
  C++ 构建工具；libav 构建另需 LLVM/libclang（bindgen 生成绑定）。
- FFmpeg（libav 构建）：下载 BtbN `win64-gpl-shared` 构建，解包后
  设置环境变量 `FFMPEG_DIR` 指向该目录（含 `include`/`lib`/`bin`
  的根目录），`cargo build --release -p strandcut-app --features
  libav`；发布时把所需 libav* DLL（avcodec/avformat/avutil/
  swscale/swresample 及传递依赖）与 `strandcut.exe` 同目录打包，
  并在干净虚拟机验证。libav 导出编码不依赖 `ffmpeg.exe`，但标题
  预渲染与代理生成仍调用它，需一并随包或在 PATH。默认构建只需 `ffmpeg.exe` / `ffprobe.exe` 在 PATH 或 exe
  同目录。Windows 构建+测试已由 CI 验证，真机运行未验证。
- 发布构建：`cargo build --release -p strandcut-cli`
  （workspace 已配置 fat LTO + strip）。GUI：`cargo build --release
  -p strandcut-app`（真预览加 `--features libav`），Slint 在 Windows
  上用系统窗口/字体，无额外系统库。
- 安装包与签名：MVP 至少交付 setup 安装程序，.msi 随 P1 补齐；
  未签名包会被 SmartScreen 拦截（开启 Smart App Control 时直接拒绝），
  发布说明须写明校验和与处理步骤，代码签名在首次公开发布前定案。
- 路径注意：长路径（>260 字符）、中文与空格路径、UNC、OneDrive
  同步目录都要覆盖；项目路径保持相对化以便跨机器移植。

## 路线图（按规格分期）

- **P0**：Windows 桌面主线——项目与素材导入、多轨时间线
  （分割/裁剪/波纹/移动）、标题、预览与代理、H.264 导出、
  命令层与撤销、自动保存。完成定义：干净 Windows 环境安装后主线跑通。
- **P1**：关键帧与曲线、转场、基础特效、字幕轨、变速（恒定+
  曲线）、HEVC/AV1 导出已落地（见上节）；余音频混音增强与
  语音清理、JSON-RPC API。
- **P2**：本地 AI 自动字幕、TTS 配音、降噪、背景移除、超分、
  视频稳定已落地（见 docs/ai.md）；MCP 服务器已落地
  （见 docs/mcp.md）；余 macOS / Linux / Android 等后置平台。

明确不做：云端协作与账号、专业调色节点、多机位、360°/HDR、
首期插件市场与内置素材库。

## 工程规范

覆盖率目标 ≥95% 行覆盖（cargo-llvm-cov，棘轮门禁）、属性/模糊
测试、性能预算、视觉回归、无障碍、供应链（cargo-deny + SBOM）、
发布与版本策略、隐私（无遥测、本地日志与诊断包）等规范见
[CONTRIBUTING.md](CONTRIBUTING.md)、[docs/quality.md](docs/quality.md)、
[docs/performance.md](docs/performance.md)、
[docs/accessibility.md](docs/accessibility.md)、
[docs/release.md](docs/release.md)、[docs/privacy.md](docs/privacy.md)、
[docs/project-format.md](docs/project-format.md)、
[docs/mcp-versioning.md](docs/mcp-versioning.md)、
[docs/adr/](docs/adr/README.md) 与 [SECURITY.md](SECURITY.md)。

## 许可证

AGPL-3.0-or-later，见 [LICENSE](LICENSE)。第三方许可与出处声明见
[NOTICE](NOTICE)。外部贡献采用 CLA 还是 DCO，
留待项目公开时决定。

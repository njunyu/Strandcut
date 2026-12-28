# 0002. libav feature 门控双构建

- 状态：accepted
- 日期：2026-12-28（回填；决策随 P0 媒体层落地于 2026-12-27）

## 背景（Context）

媒体层有两种实现需求互相拉扯：

- **可构建性**：骨架与 CI 需要在任何装了 Rust 的机器上
  构建测试，不应被 FFmpeg 开发库、libclang、平台音频库
  卡住；Windows 目标机上配齐 libav 开发环境成本高。
- **真预览/真导出**：帧精确取帧、多轨合成/混音播放、
  逐帧渲染导出必须进程内链接 libav*（子进程抽帧只有
  约 10fps、无音频、单轨）。

绑定选型：ffmpeg-the-third（ffmpeg-next 的活跃维护分支，
支持 FFmpeg 5.1–9.0，WTFPL）vs 自写最小 FFI——后者维护
成本与不安全面都更大。音频输出选 cpal 0.16（Apache-2.0，
WASAPI/ALSA/CoreAudio）。FFmpeg 本身的许可随构建配置
为 LGPL/GPL，Windows 分发用 BtbN win64-gpl-shared
（GPL 构建，义务见 NOTICE）。

## 决策（Decision）

- `strandcut-media` 以 Cargo feature `libav`（**默认关**）
  切换两种实现，并透传到 export/app/cli/mcp：
  - 默认（关）：系统 `ffmpeg`/`ffprobe` 子进程探测、抽帧、
    代理、单轨拼接导出；构建零 FFmpeg 开发库依赖。
  - `libav`（开）：进程内链接 libavformat/libavcodec/
    libswscale/libswresample（ffmpeg-the-third 最小组件集
    format/software-scaling/software-resampling），真预览、
    多轨合成/混音、逐帧 libav 编码导出；标题预渲染与代理
    生成仍用 ffmpeg 子进程。
- **双构建都是正式构建**：test/clippy 两种组合都要过
  （见 CONTRIBUTING）；CI 在 Windows/Linux 两平台跑两套。
- **不静默降级**：默认构建不支持的能力（关键帧/转场/特效/
  速度曲线导出、硬件编码器选择等）明确报错并提示改用
  libav 构建；硬件编码器不可用明确报错，不静默换软件编码。

## 后果（Consequences）

- 正面：骨架与核心逻辑在任何环境可构建测试；真预览/导出
  能力不被可构建性拖住；feature 边界即依赖边界，
  core 层始终零 FFmpeg。
- 代价：每个媒体相关功能要考虑两种构建的生效范围并如实
  记录（README 已逐项标注）；测试矩阵翻倍；两条导出路径
  的行为差异（空隙压缩、标题/字幕时间映射等）需长期维护
  说明。
- 未验证：Windows/BtbN libav 路径只有 CI 配置，尚未实机
  验证；CI 本身因无远程仓库未实跑。Linux 已实测链接系统
  FFmpeg 6.1 开发库跑通测试。
- 后续：若将来默认构建过渡方案退役，须以新 ADR 推翻本条，
  并评估对构建门槛与分发许可的影响。

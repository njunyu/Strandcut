# Windows 打包（Packaging）

首个 Windows 产物：`strandcut-<version>-windows-x86_64.zip`
（便携包，解压即用；命名遵循 [release.md](release.md)，
当前版本 0.1.11）。附
`strandcut-<version>-SHA256SUMS-windows.txt` 与
`strandcut-<version>-sbom.cdx.json`（CycloneDX，由
`scripts/sbom.sh` 从 Cargo.lock 生成）。

## 决策记录

- **zip 便携包先行，installer 后置**：安装包（setup/.msi）
  需要先定签名方案与文件关联注册方式（见 release.md
  待决策）；zip 可由 CI 完整产出并验证结构。zip 内平铺
  布局（exe 与 DLL 同目录）与未来 installer 的安装目录
  布局一致，不用改结构。
- **release 启用 `libav` feature**，fat LTO + strip，
  与 Linux tarball 同口径：真预览、多轨合成/混音、逐帧导出。
- **ffmpeg.exe / ffprobe.exe 随包**：代理生成、标题/字幕
  预渲染、视频稳定、AI 抽音频走子进程。两个 exe 本体很小
  （约 0.8MB，代码在已随包的共享 DLL 里），随包免去用户
  自行安装并配 PATH。GPL 义务同 DLL（见下）。
- **AI 引擎随包、模型不打包**：whisper-cli（whisper.cpp
  b5907 官方 CPU 构建，MIT，许可证随包）、sherpa-onnx
  v2.0.4 win-x64 shared MT 两个二进制 + onnxruntime.dll
  （Apache-2.0 / MIT，见 NOTICE）。引擎归档由打包脚本从
  官方 GitHub release 下载并按固定 SHA-256 校验。
  模型权重永不随包：用户确认后下载、SHA-256 校验，
  存 `%APPDATA%\Strandcut\models`。
- **VC++ 运行时 app-local 随包**：`vcruntime140.dll`、
  `vcruntime140_1.dll`、`msvcp140.dll` 从构建机 VS redist
  拷入包内，免装 VC++ redistributable（sherpa MT 构建本身
  静态 CRT，不依赖它；strandcut 与 whisper-cli 依赖）。

## 包结构与依赖矩阵

平铺单目录 `strandcut-<version>-windows-x86_64/`：

| 组件 | 来源 / 版本 | 说明 |
|---|---|---|
| strandcut-app.exe（GUI）、strandcut.exe（CLI+MCP） | 本仓 release 构建 | libav feature，fat LTO + strip |
| avcodec-62 / avformat-62 / avfilter-11 / avutil-60 / swscale-9 / swresample-6 / avdevice-62 DLL | BtbN win64-gpl-shared，FFmpeg 8.1 | 与链接时 ABI 一致；合计约 200MB（avcodec 约 118MB），是包体积主体 |
| ffmpeg.exe、ffprobe.exe | 同上 BtbN 包 | 子进程路径；与 DLL 同目录 |
| whisper-cli.exe、whisper.dll、ggml*.dll | whisper.cpp b5907 `whisper-bin-x64.zip`（SHA-256 固定于脚本） | 只取 cli 与其加载的 DLL，不带其余示例/test exe；ggml-cpu-* 为多微架构变体，运行时自选 |
| sherpa-onnx-offline-tts.exe、sherpa-onnx-offline-denoiser.exe | sherpa-onnx v2.0.4 win-x64 shared MT（SHA-256 固定于脚本） | TTS / 降噪子进程 |
| onnxruntime.dll、onnxruntime_providers_shared.dll | 同上 sherpa 归档 | 进程内抠图/超分（ort load-dynamic）与 sherpa 共用 |
| vcruntime140*.dll、msvcp140.dll | 构建机 VS redist | app-local 部署 |
| LICENSE、NOTICE、README.md、CHANGELOG.md、LICENSE-ffmpeg.txt、LICENSE-whisper.cpp | 本仓 / BtbN / whisper.cpp | GPL/MIT 声明随包 |
| AI 模型权重 | 用户下载 | 确认 + SHA-256，永不随包 |
| CJK 字体 | 系统 | 微软雅黑/黑体自动发现；`STRANDCUT_FONT` 覆盖，缺失明确报错 |

已核实（2026-12-28，下载 BtbN 8.1 包查 DLL 内构建配置与
符号）：`--enable-libvidstab`（vidstabdetect/transform 滤镜
存在，视频稳定可用）、`--enable-libvpx` 且 `libvpx-vp9`
解码器存在（抠图 alpha WebM 不丢 alpha）、libx264/libx265/
libsvtav1 编码器存在。引擎归档结构与 SHA-256 同日实测：
whisper-bin-x64.zip（b5907）8.8MB、sherpa MT 归档 33MB。

体积预估：zip 约 110–130MB、解压约 260MB（FFmpeg DLL
约 200MB + onnxruntime 17MB + 其余引擎与本体）。以 CI
产物实测为准。

## GPL 义务（FFmpeg）

BtbN win64-gpl-shared 是 GPL 构建（含 libx264/libx265/
libvidstab 等 GPL 组件）。分发本 zip 时须履行 GPL：
随包附 GPL 文本（LICENSE-ffmpeg.txt）与 NOTICE 中的
声明，并提供对应 FFmpeg 源码获取方式——BtbN 构建脚本与
所用源码版本公开于
<https://github.com/FFmpeg-Builds/FFmpeg-Builds>（原 BtbN/FFmpeg-Builds；CI 固定 autobuild-2026-12-26-12-40，`latest` 已下架 8.1 资产），FFmpeg 源码于
<https://ffmpeg.org/download.html>；正式发布时应在发布页
同步给出源码链接或源码包。Strandcut 本体 AGPL-3.0-or-later，
与 GPL 组件组合分发兼容。

## 构建与打包

CI（推荐）：`.github/workflows/release.yml`，
`workflow_dispatch` 手动触发或推送 `v*` tag，windows-latest
上下载 BtbN 8.1、跑 `scripts/package-windows.ps1`、生成
SBOM、上传 artifact。发布到 GitHub Releases 暂不自动化
（签名未定），下载 artifact 后手动挂载。

本地（Windows + MSVC Rust + LLVM/libclang）：

```powershell
# FFMPEG_DIR 指向解包的 BtbN win64-gpl-shared 根目录
$env:FFMPEG_DIR = "C:\ffmpeg-n8.1.4-49-gaa9f7a5289-win64-gpl-shared-8.1"
.\scripts\package-windows.ps1
# 产物：dist\strandcut-<version>-windows-x86_64.zip + SHA256SUMS
```

引擎归档下载到 `dist\engine-cache\` 并校验 SHA-256
（`STRANDCUT_ENGINE_CACHE` 可指定缓存目录）；
`-SkipBuild` 复用已有 release 二进制。`dist/` 不入仓。

## 安装（用户）

解压 zip 到任意目录，双击 `strandcut-app.exe`。
`.strandcut.json` 项目文件关联暂不自动注册（zip 无安装
步骤）：右键项目文件 → 打开方式 → 选择 strandcut-app.exe
并勾选始终使用，即可双击打开；installer 阶段自动注册。

**SmartScreen**：包未签名，首次运行 Windows 可能提示
「Windows 已保护你的电脑」→「更多信息」→「仍要运行」。
开启 Smart App Control 的机器会直接拒绝未签名程序。
签名方案（OV/EV 证书、Azure Trusted Signing 等）在首次
公开发布前定案（见 release.md）；在此之前只提供
SHA-256 校验和核对完整性。

## 验证状态（如实）

- 已验证：CI #24 Windows test / test-libav 全绿（构建+
  测试，BtbN 8.1 链接与运行）；BtbN 包内 vidstab/libvpx/
  编码器存在性（查 DLL）；引擎归档官方源、结构、SHA-256；
  打包脚本逻辑审查（路径、固定哈希、文件清单）。
- 未验证：打包脚本与 release workflow 的首次 CI 实跑
  （待用户粘贴 workflow 后触发）；产物 zip 结构实测；
  干净 Windows 环境解压运行（无真机：GUI、声卡/WASAPI、
  文件对话框中文标题、CJK 字体回退、OneDrive/文件锁
  自动保存、SmartScreen 实际提示均未实测）。

## 已知限制

- 无 installer、无自动文件关联、无签名（见上）。
- 包体积主要来自 FFmpeg 全功能 DLL；裁剪构建（去掉
  未用编解码/滤镜）可显著减小，列为后续优化，需自建
  FFmpeg 构建流水线并重新验证。
- Windows ARM64 未打包。

# Linux 打包（Packaging）

首个 Linux 产物：`strandcut-<version>-linux-x86_64.tar.gz`
（命名遵循 [release.md](release.md)），附
`strandcut-<version>-SHA256SUMS.txt` 与
`strandcut-<version>-sbom.cdx.json`（CycloneDX，由
`scripts/sbom.sh` 从 Cargo.lock 生成）。

## 决策记录

- **tarball 为主，AppImage 后置**：打包机无 `/dev/fuse`，
  AppImage 的真实挂载路径无法在本机验证；tarball 可完整
  解包跑通。包内布局保持 AppDir 兼容（bin/libexec/lib/share），
  后续做 AppImage 不用改结构。AppImage 工具链
  （appimagetool/linuxdeploy）网络可达、未安装。
- **release 启用 `libav` feature**：真预览、多轨合成/混音、
  逐帧导出。默认子进程构建是源码构建的降级路径，不进包。
- **AI 引擎随包、模型不打包**：whisper-cli（whisper.cpp
  v1.9.6 源码构建，MIT，许可证随包）、sherpa-onnx 两个
  二进制 + libonnxruntime.so（Apache-2.0 / MIT，见 NOTICE）。
  模型权重永不随包：用户确认后下载、SHA-256 校验，
  存 `~/.local/share/strandcut/models`
  （`STRANDCUT_MODELS_DIR` 可覆盖）。
- **ffmpeg/ffprobe 不随包**：系统包的 ffmpeg 闭包拖入
  pulse/systemd/dbus 等桌面栈，不适合捆绑；且子进程路径
  （代理生成、标题/字幕预渲染、视频稳定、AI 抽音频）
  只需要 PATH 上的 ffmpeg。缺失时各功能明确报错，
  不静默降级。视频稳定需要带 libvidstab 的 GPL 构建
  （Ubuntu 的 ffmpeg 满足）。

## 依赖矩阵

| 组件 | 随包 / 系统 | 说明 |
|---|---|---|
| strandcut（CLI+MCP）、strandcut-app（GUI） | 随包 libexec/ | release：fat LTO + strip；GUI 30MB、CLI 5.7MB |
| libavcodec60/libavformat60/libavutil58/libswscale7/libswresample4（FFmpeg 6.1） | 随包 lib/ | 与链接时 ABI 一致；GPL 构建，义务见 NOTICE |
| libav 传递闭包（x264/x265/vpx/aom/SVT-AV1/dav1d/rav1e/jxl/webp/opus/vorbis/theora/lame/openjp2/glib/cairo/pango/icu 等 120 个 .so） | 随包 lib/ | `scripts/package-linux.sh` 由 ldd 闭包自动收集 |
| whisper-cli、sherpa-onnx-offline-tts/denoiser | 随包 libexec/ | exe 同目录发现（见 docs/ai.md） |
| libonnxruntime.so | 随包 lib/ | 经 sherpa 二进制 `../lib` 发现 |
| glibc ≥ 2.39、libstdc++、libgcc_s | 系统 | 二进制最高 GLIBC 符号 2.39（Ubuntu 24.04 构建） |
| X11/xcb、fontconfig、freetype、ALSA（libasound） | 系统 | 桌面基础栈（ldd 直接链接） |
| libxkbcommon、Wayland 客户端库、xdg-desktop-portal | 系统 | winit/rfd 运行时 dlopen/门户服务，不在 ldd 里；真机未验证 |
| OpenGL 驱动栈 | 系统 | Slint femtovg 运行时 dlopen |
| ffmpeg / ffprobe | 系统 | `sudo apt install ffmpeg`；代理/标题预渲染/稳定/AI 抽音频需要 |
| CJK 字体 | 系统 | 标题/字幕烧录自动发现（如 fonts-noto-cjk）；`STRANDCUT_FONT` 覆盖，缺失明确报错 |
| AI 模型权重 | 用户下载 | 确认 + SHA-256，永不随包 |

启动器 `bin/strandcut`、`bin/strandcut-app` 设置
`LD_LIBRARY_PATH=../lib` 后 exec libexec 真二进制
（引擎的 exe 同目录发现因此落在 libexec/）。

## 构建与打包

```sh
# 前置：Rust 1.93+、FFmpeg 6.1 开发库（libav*-dev）、libclang、ALSA 头
STRANDCUT_WHISPER_CLI_SRC=/path/to/whisper-cli \
STRANDCUT_WHISPER_LICENSE=/path/to/whisper.cpp/LICENSE \
STRANDCUT_SHERPA_SRC=/path/to/sherpa-onnx-...-shared \
  ./scripts/package-linux.sh
# 产物：dist/strandcut-<version>-linux-x86_64.tar.gz + SHA256SUMS + SBOM
```

引擎路径不给时脚本警告并继续（运行时明确报错）；
`STRANDCUT_SKIP_BUILD=1` 复用已有 release 二进制。
`dist/` 不入仓（.gitignore）。

## 安装（用户）

```sh
tar -xzf strandcut-<version>-linux-x86_64.tar.gz
sudo apt install ffmpeg   # 系统依赖，见依赖矩阵
./strandcut-<version>-linux-x86_64/bin/strandcut-app
# 桌面集成（可选）：把 share/ 下 desktop/icons/mime 拷到
# ~/.local/share/ 对应目录，Exec 需指向 bin/strandcut-app
```

## 本机跑通验证（2026-12-28，Ubuntu 24.04 VM）

干净环境（`env -i`、全新 HOME、PATH 仅 /usr/bin:/bin，
解包到隔离目录）逐项实测：

- CLI `--help` / `new` / `probe`（合成 640×360 素材）✓
- `models list`：模型未下载状态 + 包内引擎全部发现
  （whisper/sherpa/onnxruntime/vidstab）✓
- `diagnostics`（libav: on）✓，冷启动约 0.03s
- MCP 子进程驱动：initialize → project_new → media_import
  → title_add（中文标题）→ export_video（进度通知）→
  project_save；产物 ffprobe：h264 1920×1080 + aac，4.01s ✓
- 自动字幕缺模型：明确报错并给出下载指引与存储路径，
  不自动下载 ✓
- TTS 真推理（包内 sherpa + 已有模型目录）：合成 2.23s ✓
- 自动字幕真推理（包内 whisper-cli + tiny 模型）：
  识别与合成文本逐字一致，SRT 时间轴正确 ✓
- GUI 启动（Xvfb，中文界面，打开 MCP 建的项目，
  预览帧与标题轨正常渲染）✓
  ![Linux 包 GUI](gui-linux-package.png)

靠本机系统而非包自带的部分（不算包内跑通）：
ffmpeg/ffprobe、glibc/libstdc++/X11/fontconfig/ALSA、
CJK 字体、OpenGL 栈——均已列入依赖矩阵。

## 已知限制 / 未验证

- 真机桌面（Wayland 原生、HiDPI、文件对话框门户）、
  声卡播放与音画同步、其他发行版（glibc < 2.39 不可运行）
  未验证。
- 包体积：tar.gz 88MB、解包 225MB（lib/ 182MB，
  主要是 FFmpeg 闭包与 ONNX Runtime 26MB）。
- 签名方案未定（见 release.md 待决策）；当前只有
  SHA-256 校验和。
- `.desktop` 的 StartupWMClass 按二进制名填写，
  真机核对前可能影响任务栏图标关联。
- 视频稳定的缺失报错文案已与发现逻辑对齐：ffmpeg 只查
  PATH/`STRANDCUT_FFMPEG`，放 exe 旁不会被发现。

# 本地 AI：选型、许可与路线

P2：AI 基础设施（模型目录 / 下载管理 / 引擎发现）+ 自动字幕 +
TTS 配音 + 语音降噪 + 背景移除（抠图）+ AI 超分 + 视频稳定，
六件均端到端真实可用，不放假按钮。

## 硬规则（所有 AI 功能）

- **模型权重不进仓库、不随包分发、默认关闭**。首次使用时用户确认后
  从官方源下载到用户数据目录（Windows `%APPDATA%\Strandcut\models`、
  macOS `~/Library/Application Support/Strandcut/models`、Linux
  `$XDG_DATA_HOME/strandcut/models` 或 `~/.local/share/strandcut/models`；
  `STRANDCUT_MODELS_DIR` 可覆盖），下载带大小提示与进度，完成后
  SHA-256 校验（目录中钉死的官方哈希），失败/取消清理 `.part` 残留，
  可随时删除（GUI 面板 / `strandcut models delete <id>`）。
- **推理全本地**，模型下好后离线可用；不上传音频、不需要账号。
- 引擎/模型缺失、离线下载失败都**明确报错**，绝不静默降级或假装成功。
- 不读取、不导入其他应用下载或缓存的模型文件；每个引擎与每份权重
  逐个核实许可（下表，2026-12-27 核实）。

## 语音识别选型

| 候选 | 引擎许可 | 模型权重许可 | 中文 | Windows 部署 | 备注 |
|---|---|---|---|---|---|
| **whisper.cpp**（选定） | MIT（ggml-org） | OpenAI Whisper 权重 MIT；ggml 转换文件由 whisper.cpp 项目托管于 Hugging Face `ggerganov/whisper.cpp` | 多语言模型含中文；tiny/base 中文较弱，small 起可用，large-v3-turbo 最好 | 单个 `whisper-cli.exe`（可静态链接）随包放在 `strandcut.exe` 旁，与 FFmpeg DLL 同一模式；也可 PATH / `STRANDCUT_WHISPER_CLI` | 零依赖 C/C++，CPU 友好，量化模型小；子进程隔离崩溃 |
| sherpa-onnx | Apache-2.0（k2-fsa），ONNX Runtime MIT | 逐模型不同：Paraformer-zh Apache-2.0、SenseVoice 为 FunASR Model License（有限制）、Parakeet CC-BY-4.0 | Paraformer/SenseVoice 中文强 | 需带 ONNX Runtime DLL + 多文件模型包 | 中文质量好但模型许可逐个审查成本高、包体大；留作中文增强的备选引擎 |
| NVIDIA Parakeet TDT | NeMo / sherpa-onnx 运行时 | CC-BY-4.0（需署名） | v3 为 25 种欧洲语言，**不含中文** | 经 sherpa-onnx | 英文快而准，但无中文，不适合默认 |
| faster-whisper | MIT（CTranslate2） | Whisper 权重 MIT | 同 Whisper | Python 生态，打包进 Windows 桌面应用重 | 排除 |

选 whisper.cpp 的理由：引擎与权重双 MIT（与 AGPL 分发无摩擦）、
多语言含中文、量化模型下载小（32–574 MB）、单文件子进程部署
与现有 FFmpeg 子进程模式一致、崩溃隔离。中文准确度短板靠模型
档位弥补（默认 Base，中文推荐 Small 以上；选中档位在
设置 > 转录器单选或自动字幕面板里改，持久化为
preferences.txt 的 `caption_model=<id>`，两处双向联动）。

### 模型档位（量化 q5，官方文件钉死大小与 SHA-256）

来源：Hugging Face `ggerganov/whisper.cpp`（whisper.cpp README 与
`models/download-ggml-model.sh` 指向的官方托管），大小与 SHA-256
（LFS object id）于 2026-12-27 从其文件列表 API 读取，钉在
`crates/strandcut-ai/src/catalog.rs`。

| 档位 | 文件 | 大小 | 参数 | 定位 |
|---|---|---|---|---|
| tiny | ggml-tiny-q5_1.bin | 32 MB | 39M | 快速预览；英文可懂，中文弱 |
| base（默认） | ggml-base-q5_1.bin | 60 MB | 74M | 日常英文/简单中文 |
| small | ggml-small-q5_1.bin | 190 MB | 244M | **中文推荐起步** |
| large-v3-turbo | ggml-large-v3-turbo-q5_0.bin | 574 MB | 809M | 最佳准确度，CPU 较慢 |

量化 q5 与 f16 原版准确度接近、体积约三分之一，故目录只提供
量化版。TLS 校验走操作系统证书库（rustls-platform-verifier），
企业/代理 CA 场景与浏览器行为一致；代理设置读环境变量。

### 本机实测（4 核 Linux VM，无 GPU，whisper.cpp v1.9.6 源码构建）

样本：whisper.cpp 官方 `samples/jfk.wav`（11.0s 英文演讲）。

- tiny：全管线（提取+识别）1.84s，约 **6.0 倍实时**；转写三句全对
  （"And so, my fellow Americans, ask not what your country can do
  for you, ask what you can do for your country."），时间戳合理。
- base：全管线 5.87s，约 **1.9 倍实时**；转写同样正确。
- 模型下载实测：tiny 32 MB 约 16s（本机网络），SHA-256 校验通过。
- **中文识别未实测**：本机无中文语音样本（公开样本获取成本过高），
  不假装验过。预期：tiny/base 中文错误率明显偏高，small 可用、
  large-v3-turbo 最好；有中文样本后应补集成测试再宣称支持质量。
- 数字只代表本机（4 核、软解、debug 版 Strandcut + release 版
  whisper-cli），勿外推到 Windows 真机。

## 自动字幕语义

入口：素材库「自动字幕（AI）…」面板（模型档位 / 语音语言
自动·中文·英文 / 范围），CLI `strandcut captions` 同一管线。

- **范围**：整条时间线 = 所有可听片段（可见且未静音轨的视频/音频
  片段）按时间线位置混音后识别，与播放/导出可听性一致；选中片段
  = 只识别该片段（即使轨道静音/隐藏，显式选择优先），按其时间线
  起点放置，字幕时间天然对齐。
- **变速/音量**：提取时应用片段变速（恒定精确；曲线按 ≤2s 分段
  atempo 近似）与音量（静态+关键帧分段采样），识别出的时间即
  时间线时间。音量淡到静音的片段不产生字幕，与观众听到的
  一致。转场交叉淡化不应用于识别混音（重叠区双边可听，
  仅识别简化，导出不受影响）。
- **结果落轨**：生成字幕片段进字幕轨，**一步撤销**；与已有字幕
  重叠的 cue 跳过并计数上报（与字幕导入同一规则），不静默改时序。
- **分段策略**：whisper 原始段过长（>7s 或显示宽 >42，中文按
  双宽计）时切分，优先句末标点、其次逗号、空格、硬切，时间按
  显示宽比例分配；切分结果连续无间隙。
- **后台执行**：下载与识别都在工作线程，状态栏+面板进度，
  可取消（取消杀子进程、清 `.part`），UI 不阻塞。
- 引擎发现顺序：`STRANDCUT_WHISPER_CLI` → 可执行文件旁
  `whisper-cli[.exe]` → PATH。找不到时面板明示、生成明确报错。
  Windows 随包分发 `whisper-cli.exe` 的打包与真机验证未做
  （CI 仍未实跑），当前需用户自备引擎或等打包阶段。

CLI：`strandcut captions <project> [--model …] [--language auto|zh|en]
[--clip <id>] [--download] [--srt <out>] [--srt-only]`；
`strandcut models [list|download <id>|delete <id>]`。无 `--download`
时模型缺失明确报错（带大小与官方 URL），不偷偷联网。

## TTS 配音（Kokoro）

| 候选 | 引擎许可 | 权重/音色许可 | 中文 | 结论 |
|---|---|---|---|---|
| **Kokoro-82M v1.1-zh（选定）** | sherpa-onnx Apache-2.0（子进程 `sherpa-onnx-offline-tts`） | 权重 Apache-2.0（hexgrad）；sherpa-onnx int8 ONNX 打包 Apache-2.0，音色嵌入在包内 | 103 音色：英文女声 3、中文女声 55、中文男声 45 | 许可干净、中英同包、CPU 可跑 |
| Piper | 引擎现为 GPL-3.0-or-later（OHF-Voice/piper1-gpl），依赖 espeak-ng GPL-3.0 | 项目对音色**不作许可授予**，逐音色看训练数据链（如 lessac 为非商用语料） | 有中文音色 | 许可审查成本高，排除 |

模型：`kokoro-int8-multi-lang-v1_1` 8 个文件共 176 MB（model.int8.onnx
114 MB + voices.bin 54 MB + 中英 lexicon + 中文 rule FST），从官方
Hugging Face `csukuangfj/kokoro-int8-multi-lang-v1_1` 逐文件下载、
逐文件钉大小+SHA-256（2026-12-27 核实，LFS 哈希与本地实测一致）。
espeak-ng-data/dict 不需要（sherpa-onnx v2 用 lexicon），不下载。

语义：素材库「AI 配音…」面板输入文本（选中字幕/标题时预填）、选
音色（英文女 1/2/3、中文女、中文男；CLI 可用任意 sid 0–102）、语速
0.5–2x；后台合成可取消；产物 wav 写入生成素材目录（项目旁
`<stem>.strandcut-media/`，未保存项目为用户数据目录 `generated/`），
作为音频片段落到 Voiceover 轨播放头处（选中字幕时对齐其起点），
一步撤销；与已有配音重叠明确报错不挪位。CLI：
`strandcut tts "<text>" <out.wav> [--voice sid] [--speed x] [--download]`。

实测（4 核 VM）：英文句 sid0 合成 3.34s 音频、中文句 sid3 合成
2.45s 音频；用已落地 whisper base 回识别，英文除专名 Strandcut
外全对，中文「你好，这是本地配音测试」全对（闭环验证）。含引擎
加载单句约 4–6s（release 二进制），debug 构建集成测试更慢；
长文本按句合成体验未实测。中文音色自然度未经真人听测（无声卡），
只验证了可懂度（回识别）。

## 语音降噪（DPDFNet）

| 候选 | 引擎许可 | 权重许可 | 结论 |
|---|---|---|---|
| **DPDFNet（选定）** | sherpa-onnx Apache-2.0（子进程 `sherpa-onnx-offline-denoiser`） | Apache-2.0（Ceva-IP，HF 模型卡核实） | 与 TTS 同引擎；48kHz 全频；有 attenuation-limit 强度参数 |
| DeepFilterNet | 代码+权重 MIT/Apache-2.0 双许可 | 同左 | 许可同样干净；但需再带一个 `deep-filter` 二进制且模型内嵌，与「模型确认后下载」模式不一致，作备选 |

模型：`dpdfnet2_48khz_hr.onnx` 11 MB，sherpa-onnx 官方 release
`speech-enhancement-models` 下载，钉 SHA-256。

语义：选中片段「AI 降噪…」，强度 0–100 映射 attenuation limit
（100 = 不限最强，0 = 上限 30dB，线性）。整段源音频提取 48kHz
单声道降噪后：音频片段直接替换素材源；视频片段把降噪音频 mux
回（视频流 copy 不重编码）生成新 mp4 替换素材源。原文件保留、
一步撤销；位置/时长/变速/P1 不变，预览与导出自然一致（产物即
普通素材）。生成文件在生成素材目录。CLI：
`strandcut denoise <input> <output.wav> [--strength 0..100] [--download]`。

实测：jfk.wav 加白噪声（纯噪声段 RMS 0.046）：强度 100 后纯噪声
段 RMS 0.00007，**降噪 56.6 dB**，语音段 RMS 0.150→0.142 基本
保留；强度 60（12dB 上限）实测降噪恰 12.0 dB，映射准确。
13s 音频处理约 2s（RTF 约 0.15，单线程）。音乐/音效降噪效果
未实测（模型为语音增强）。

## 背景移除 / 抠图（MODNet）

| 候选 | 许可 | 结论 |
|---|---|---|
| **MODNet（选定）** | 代码+模型+demo Apache-2.0（官方 README 核实）；Xenova ONNX 导出 Apache-2.0 | 人像抠图、发丝级 alpha、量化模型仅 6.6 MB |
| RVM | GPL-3.0（与 AGPL 兼容但组合义务更重） | 视频时序一致性好，作备选 |
| IS-Net / SlimSAM | 权重许可需逐个复核 | 通用分割非人像专长，未选 |

运行时：`ort`（MIT OR Apache-2.0）load-dynamic 加载 ONNX Runtime
（MIT）共享库——库文件放可执行文件旁或取自 sherpa-onnx 安装的
`lib/`，`STRANDCUT_ONNXRUNTIME` 可指定；构建期不下载任何二进制。
纯 Rust tract 实测不支持 MODNet 的 Resize(pytorch_half_pixel)，
已排除。模型 `modnet_quantized.onnx` 6.6 MB，HF `Xenova/modnet`
官方导出下载，钉 SHA-256。

语义：选中视频/图片片段「AI 抠图…」，质量三档（推理短边
256/384/512）。图片生成带 alpha 的 PNG；视频只处理片段源跨度、
逐帧抠图生成 VP9 alpha WebM（yuva420p，含原音频 opus），输出
长边上限 1280。产物替换片段素材源（原文件保留、一步撤销、
source_in 归零、变速映射不变），参与多轨 alpha 合成（libav
预览/导出完整；默认构建单轨导出在黑底上合成）。中间格式选
WebM VP9 alpha：体积远小于 PNG 序列、ffmpeg/libav 原生解码带
alpha；ProRes 4444 体积大且 Windows 编码支持差，未选。进度按
帧回调、可取消（杀子进程删半成品）。CLI：
`strandcut matte <input> <out.png|out.webm> [--quality …] [--download]`。

实测（4 核 VM）：512² 推理约 0.6s/帧、256² 约 0.19s/帧
（release 探针）；640×564 人像图 alpha 四角均值 ≤0.0012、
中心 0.985；5 帧视频 WebM alpha 角落 0.000、中心 0.994，
音频 opus 保留。CPU 逐帧抠图慢：建议短片段或快速档，长视频
等 GPU/硬件加速（未做）。非人像主体（物体/宠物）效果未实测，
MODNet 为人像模型。

## AI 超分（Real-ESRGAN）

| 候选 | 许可 | 结论 |
|---|---|---|
| **Real-ESRGAN general-x4v3（选定）** | 代码+权重 BSD-3-Clause（xinntao/Real-ESRGAN，Copyright (c) 2021 Xintao Wang） | SRVGGNetCompact 轻量（1.21M 参数）、通用照片/截图、CPU 可跑 |
| RealESRGAN_x4plus | BSD-3-Clause | RRDBNet 23 块、67 MB，CPU 逐帧太慢，未选 |
| Qualcomm AI Hub 导出 | BSD-3-Clause | 官方感强但固定 128×128 输入 + zip 打包，不适合动态分块，未选 |

ONNX 来源如实说明：上游只发布 PyTorch 权重（.pth），无官方
ONNX。本项目用 Heliosoph 在 Hugging Face 再托管的单文件
动态形状 ONNX 转换（`Heliosoph/realesrgan-onnx`，BSD-3-Clause，
IO 规格有文档：输入 `input` [1,3,H,W] f32 RGB [0,1]，输出 4x），
与 MODNet 的 Xenova 转换同一模式；4.87 MB，大小与 SHA-256
2026-12-28 钉死并经真实下载校验。运行时同抠图：`ort`
load-dynamic 加载 ONNX Runtime。

语义：选中图片/视频片段「AI 超分…」，2x / 4x。网络原生 4x，
2x 为 4x 结果双线性降采样（比直接双线性 2x 更锐，且不另带
模型）。图片出 PNG（输出长边上限 8192px）；视频只处理片段
源跨度、逐帧超分出 MP4（libx264 CRF18 + AAC 保留音频），
输出长边上限 3840px，超限明确报错不静默缩小。产物替换
片段素材源（原文件保留、一步撤销、source_in 归零）。大帧
分块推理：256px 核心 + 16px 重叠羽化拼接，内存有界。
Alpha 不进网络：RGB 模型放大、alpha 双线性同步放大；但
视频产物为 yuv420p，透明通道压黑底（面板明示，抠图片段
慎用）。进度按帧、可取消删半成品。CLI：
`strandcut upscale <input> <out.png|out.mp4> [--scale 2|4] [--download]`。

实测（4 核 VM，release）：256×192 单帧约 1.75s、640×360
约 6.4s——**CPU 超分很慢**，720p 逐帧约数十秒级，仅建议
短片段/低清素材，面板明示。细节验证（testsrc2 512×384
降采样到 128×96 再 4x 回）：模型梯度能量 2.61（真值 3.38）
明显比双线性 1.83 更接近真值；PSNR 模型 22.94 dB 略低于
双线性 23.23 dB（合成图案上模型补的细节与真值不完全重合，
如实记录，不宣称 PSNR 占优）。真实照片效果未做主观评测。

## 视频稳定（FFmpeg vidstab）

| 候选 | 许可 | 结论 |
|---|---|---|
| **FFmpeg vidstab 两遍（选定）** | libvidstab 1.1.x GPL-2.0-or-later（上游 master 已改 LGPL-2.1-or-later）；FFmpeg 需 `--enable-gpl --enable-libvidstab` | 成熟、零模型、子进程隔离；与已用的 GPL FFmpeg（x264/x265）同一分发口径，GPL-2.0+ 与 AGPL-3.0+ 兼容 |
| OpenCV videostab / 自研光流 | OpenCV Apache-2.0 | 要新带 OpenCV 或自研估计+平滑+变换，成本高，留作轨迹关键帧路线 |

引擎可用性：本机 ffmpeg 9.1 含 vidstabdetect/transform
（实测）；BtbN win64-gpl 构建配置含 `--enable-libvidstab`
（其构建日志核实），gyan.dev full 同样含。缺失时面板明示、
运行明确报错并指引换 GPL 构建，绝不静默输出未稳视频。
注意：vidstab 检测不到足够特征时本身会输出近乎未稳的
结果（细噪声/纯色场景），这是引擎行为，未做额外提示。

语义：选中视频片段「视频稳定…」，平滑强度 0–100 映射
vidstabtransform smoothing 1–30 帧；边缘处理二选一：裁剪
放大（optzoom=1，无黑边，默认）/ 保留画幅黑边（optzoom=0）。
两遍同帧率同尺寸（奇数边向下取偶），只处理片段源跨度，
产物 MP4（libx264 CRF18 + AAC 保留音频）替换素材源
（原文件保留、一步撤销、source_in 归零）。进度两遍各占
一半、可取消删半成品与 .trf。无需下载模型。CLI：
`strandcut stabilize <input> <out.mp4> [--strength 0..100] [--mode crop|black]`。

实测：合成抖动视频（静态图案正弦位移 x 幅 12px/1.7Hz、
y 幅 9px/2.3Hz，320×240 3s 30fps，强度 80 裁剪模式），
模板匹配估帧间位移方差 **21.88 → 0.67 px²（降约 97%）**，
音频保留。子任务独立样本（粗色块场景）强度 50 方差
7.02 → 1.11、强度 100 → 0.000。真实手持 footage 未实测。


## 人声/伴奏分离（Spleeter + UVR 双档）

方案与选型调研见 docs/audio-separation-plan.md（用户
2026-12-29 拍板双档一起上、默认静音原片段、输出两轨）。
引擎同为 sherpa-onnx 子进程
`sherpa-onnx-offline-source-separation`（Apache-2.0，
打包脚本已加第三个引擎）。

| 档 | 模型 | 许可 | 体积 | 实测（本机 1.5 CPU 配额 VM） |
|---|---|---|---|---|
| 快速（默认） | Spleeter 2stems fp16（Deezer） | 代码 MIT；权重 MIT（JOSS 论文声明，README 措辞有歧义） | 39 MB（2 文件，HF `csukuangfj/sherpa-onnx-spleeter-2stems-fp16` 逐文件直下钉 SHA） | 中文歌 26.1s（sherpa 官方样本 qi-feng-le-zh）引擎 RTF 0.058 单线程；CLI 全程 3.6s |
| 高质量 | UVR-MDX-NET-Voc_FT（UVR 团队 Anjok07/aufr33） | UVR README 声明 MIT；MDX-Net 架构 kuielab MIT | 67 MB（单文件，sherpa `source-separation-models` release 资产钉 SHA；与 TRvlvr 原版大小/哈希略不同，钉的是 sherpa 资产） | 同歌 10s 单线程 RTF 1.15；内存随时长涨约 230MB/s（5s 峰值 1.4GB、10s 2.5GB、16s 3.7GB，26s 整段在 6GB 容器 OOM） |

不用 Demucs（权重许可受限）与 Kim_Vocal_2（许可仅
issue 发言），理由见方案文档。以上为公开信息整理，
非法律意见。

管线（crates/strandcut-ai/src/separate.rs）：输入须
44.1kHz 立体声 16-bit WAV（调用方 ffmpeg 抽取/重采样，
单声道复制双声道）；长音频分块分离防内存爆（Spleeter
30s/块、UVR 8s/块，1s 线性交叉淡化 overlap-add），
短音频单次直跑。分块后 UVR 跑完整 26.1s 中文歌：
44.9s、峰值 RSS 2.5GB、输出时长与原曲一致（26.102s）；
两档人声轨 mean -16.5/-16.4dB、伴奏轨 -17.7dB（原曲
-13.7dB）。合成验证：纯音双正弦混合人声轨 -49.1dB
（近静音，正确）；中文 TTS 人声+和弦垫混合，两档人声
轨 -24.4/-24.0dB、伴奏轨 -26.6/-28.2dB，人声主要落
人声轨。**真人听测分离质量未做**（无声卡），中文歌曲
实际效果需用户真机听测，不预先承诺。

语义：选中音频/视频片段分离其源跨度，产物两 wav 进
生成素材目录，落 Vocals（上）/Accompaniment（下）两条
新音频轨，与原片段同起点同时长，继承原片段变速与
音量（静态+关键帧，变速片段保持对齐）；原片段按开关
静音（默认开，音量 0 并清音量关键帧，不删除）；整批
一步撤销；茎轨同区间已有片段明确报错不挪位。CLI：
`strandcut separate <input> <vocals.wav> <accompaniment.wav> [--tier spleeter|uvr] [--download]`；
MCP：`ai_separate_clip`（不自动下载模型）。

## 引擎部署现状（如实）

whisper-cli、sherpa-onnx 三个二进制（tts/denoiser/
source-separation）、libonnxruntime（抠图与
超分共用）均按
「可执行文件旁 / PATH / 环境变量」发现，**Windows 随包打包与
真机验证仍未做**（CI 未实跑）。模型下载机制七件共用（稳定无模型）：确认后
官方源下载、逐文件 SHA-256、失败清理、可删除（面板或
`strandcut models delete <id>`）。

## 后续 AI 路线（调研结论，未实现）

| 功能 | 候选引擎/模型 | 许可要点 | 接入点 |
|---|---|---|---|
| 超分 GPU 加速 | Real-ESRGAN ncnn Vulkan / ONNX Runtime DirectML | BSD-3-Clause | 同现有超分管线换执行后端；CPU 版已落地但慢 |
| 稳定轨迹关键帧 | 自研光流/特征点估计 | — | 估计轨迹后写变换关键帧，可手动微调；vidstab 版已落地 |
| 中文识别增强 | sherpa-onnx + Paraformer-zh | 引擎 Apache-2.0，Paraformer-zh 权重 Apache-2.0 | 作为第二识别引擎并入目录，面板选引擎 |
| 抠图时序一致 | RVM | GPL-3.0（AGPL 兼容） | 同 MODNet 管线换模型 |

每项落地前都要重做当时的许可核实（上表为 2026-12-27 的调研
结论，不是长期保证），并按自动字幕的标准做真实样本验证。

# 音频分离（人声/伴奏）方案

状态：已实现（2026-12-29，用户拍板 Spleeter+UVR 双档一起上、
默认静音原片段、输出两轨，并确认下载模型实测）。实测数字与
语义见 docs/ai.md「人声/伴奏分离」；UVR 内存随时长涨约
230MB/s，管线分块（UVR 8s/块）后 26s 中文歌峰值 2.5GB。
原方案如下。模型下载需用户明确确认后才下载（沿用现有规矩：
权重不进仓库、不随包分发、钉大小+SHA-256、用户数据目录、可删）。

## 现状（源码核实，2026-12-29）

- 无音频分离功能：全仓无 spleeter/demucs/vocals 相关代码。
- AI 管线现成可复用：
  - `crates/strandcut-ai/src/catalog.rs`：`AiModel` 多文件模型目录，
    每文件钉官方 URL+精确大小+SHA-256（现有 4 个：Kokoro/DPDFNet/
    MODNet/Real-ESRGAN），`AI_MODELS` 数组加一项即扩展。
  - `crates/strandcut-ai/src/models.rs:272` `download_ai_model`：
    逐文件 `.part` 下载+大小/SHA 校验+原子改名；**不支持压缩包解压**，
    模型必须是可逐文件直下的裸文件。
  - `crates/strandcut-ai/src/denoise.rs`：sherpa-onnx 子进程管线范式
    （`find_sherpa_binary` 发现引擎、模型状态检查、取消杀子进程、
    进度回调、采样率不符明报错）。分离照此写 `separate.rs`。
  - `crates/strandcut-ai/src/engines.rs:48` `find_sherpa_binary(name)`
    按名发现，新增引擎名零改动。
  - ort 2.0.0-rc.15 load-dynamic 已在用（matte/upscale），但本方案
    不需要：sherpa 子进程路线不写 STFT/iSTFT。
- 打包现只带两个 sherpa 引擎：`scripts/package-linux.sh:70-71`、
  `scripts/package-windows.ps1:111-112`（tts+denoiser），需加第三个。
- AI 工具落轨机制：`crates/strandcut-app/src/main.rs` `AiToolOutcome`
  （Voiceover 落新轨 / ReplaceSource 换源），分离需新增一种 outcome；
  core 有可撤销 `AddClip`/`InsertClip`（command.rs:54,241），批量
  undo 原子性已有。

## 模型调研（2026-12-29 核实）

| 模型 | 许可 | ONNX | 体积 | CPU 速度 | 质量 |
|---|---|---|---|---|---|
| Spleeter 2stems（Deezer） | 代码 MIT；权重 JOSS 论文声明 MIT（README 只写代码，措辞有歧义，issue#898 未答复） | sherpa-onnx 官方转换 fp16/int8/fp32 | fp16 两文件各 19MB，共 ~38MB | RTF 0.072–0.079（单线程，sherpa 官方实测，含中文歌 qi-feng-le-zh 26s） | 2019 年模型，明显弱于新模型，串音较多 |
| UVR MDX-Net Voc_FT | UVR README 声明 MIT（Anjok07/aufr33 训练）；架构 kuielab MIT | 原生 ONNX，sherpa 直接支持 | 63.7MB 单文件 | 小模型 9482（28.3MB）RTF 0.732 单线程；Voc_FT 更大更慢，未实测 | 人声分离质量显著好于 Spleeter |
| Kim_Vocal_2（MDX-Net） | 无许可文件；作者 2026-10-02 issue 声明可任意使用含商业 | 原生 ONNX 64MB，fp16 32MB | ~64MB | 同 MDX 量级 | 好；但许可依据是 issue 发言，弱于正式许可 |
| HT-Demucs（Meta） | 代码 MIT；**权重维护者明说不在 MIT 内、仅科学用途**，训练集 MUSDB18-HQ 非商业 | 第三方转换 fp16 166MB/fp32 316MB | 166–316MB | RTF ~0.3–0.45（多线程，含 overlap 修正）；内存峰值高 | 最好（vocals SDR ~8.8–9.19dB） |

来源：sherpa-onnx 官方文档 source-separation/models（模型清单、
RTF 实测、中文测试歌）；deezer/spleeter 仓库与 JOSS 论文；
UVR 模型仓与 aaatmy 镜像的出处核实表；Demucs 权重许可见
facebookresearch/demucs#327 维护者发言及 charon-audio MODELS.md
汇总。以上为公开信息整理，非法律意见。

中文人声：分离是音乐源分离，不依赖语言；sherpa 官方测试含中文歌。
但中文歌曲实际效果我们未实测，实现后需用户真机听测，不预先承诺。

## 选型裁决

**一期：Spleeter 2stems fp16，经 sherpa-onnx 子进程。**
理由：许可最干净（权重 MIT 有论文依据、训练数据为 Deezer 自有
授权数据，无 MUSDB 非商业上游）、体积最小（38MB）、CPU 最快
（RTF ~0.08，3 分钟歌单线程约 15 秒量级）、sherpa 官方支持且
引擎与现有 TTS/降噪同源。代价：质量是四者最弱，明说。

**二期可选：UVR-MDX-NET-Voc_FT（63.7MB）作「高质量」档。**
同一 sherpa 引擎 `--uvr-model` 参数即可，管线零改动只加目录项
与档位选择。许可依据（UVR README MIT 声明）弱于 Spleeter，
上不上由用户拍板。

**不用 Demucs**：权重许可明确受限，与 AGPL 开源分发冲突风险高；
体积/内存也最大。**不用 Kim_Vocal_2**：许可只有 issue 发言。

## 集成路径

1. catalog 加 `spleeter-2stems-fp16`（2 文件：vocals.fp16.onnx、
   accompaniment.fp16.onnx）。sherpa 官方发布是 tar.bz2 包，
   现下载器不解压——实现时从 k2-fsa 官方 HF 仓
   （csukuangfj/sherpa-onnx-spleeter-2stems-fp16）逐文件直下，
   钉大小+SHA-256 并实下载验证；若该仓文件与 release 包不一致，
   退路是给下载器加 tar.bz2 解压（新依赖，需另行拍板）。
2. `crates/strandcut-ai/src/separate.rs` 照 denoise.rs 范式：
   输入 44.1kHz 立体声 WAV（sherpa 只吃 wav；app 层 ffmpeg 抽取
   选中片段音频段并重采样，单声道复制双声道），调
   `sherpa-onnx-offline-source-separation --spleeter-vocals=...
   --spleeter-accompaniment=...`，输出 vocals/accompaniment 两 wav。
   取消/进度/模型缺失/引擎缺失全部明报错，不静默降级。
3. 打包脚本加 `sherpa-onnx-offline-source-separation` 引擎
   （Linux/Windows 两脚本 + docs/ai.md、NOTICE 登记 Spleeter MIT）。
4. CLI/MCP：`strandcut ai separate` 与 MCP 工具各加一个，
   与现有 AI 工具同规矩（不自动下载模型）。

## UI 入口（唯一归属）

- 功能入口唯一：左栏「音频」分类 AI 工具区加「人声/伴奏分离」
  （与 TTS/降噪同处，符合入口去重方案）；不在编辑条、属性、
  工作区重复放。
- 模型下载管理归设置页「增强」分类加一张卡（与降噪/抠图/超分
  同类），只管下载/删除，不做第二个功能入口。
- 面板：选中音频/视频片段后可用；选项仅「分离后静音原片段」
  开关（默认开）；未下载模型时显示大小与下载按钮（点击确认才下）。

## 输出轨道

- 新增 `AiToolOutcome::Separated { vocals, accompaniment, at_secs }`：
  生成两 wav 进 generated 目录，落两条新音频轨（人声轨在上、
  伴奏轨在下，命名「<片段名> 人声」「<片段名> 伴奏」），
  与原片段同起点同时长对齐；原片段按开关静音（不删除，
  可随时恢复对比）。整批一个 undo 步。
- 片段有变速/关键帧音量时：按源时间段抽取分离，落轨片段
  继承原片段速度与音量曲线需评估；一期若继承复杂，明说
  「分离结果为源速、需手动对齐变速片段」并在面板提示，
  不静默错位。

## 测试

- catalog 钉版测试（官方前缀、SHA 格式、双文件）；
  separate.rs 假引擎脚本测试（参数组装、取消、模型缺失报错、
  采样率校验）；落轨 undo/redo 与静音开关测试；覆盖率守 95%。
- 真模型实测（下载需用户确认后）：合成人声+伴奏混合信号验
  分离后两轨能量分布；中文歌真机听测由用户做，报告明说未验证项。

## 批次估算

2 批：批 1 catalog+separate.rs+打包+CLI/MCP；批 2 GUI 入口+
落轨+设置卡+视觉基线。二期 UVR 档 1 批（目录+档位 UI）。

## 待拍板

1. 一期只上 Spleeter，还是 Spleeter+UVR 高质量档一起上？
2. 分离后默认静音原片段，还是默认保留原声叠加？
3. 输出两轨，还是只出人声/只出伴奏可选？
